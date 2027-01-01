//! Applications of the signed index in the sites of accounts (`/api/account/applications`,
//! `/api/server/applications`). The agent holds the index, says what an account can install and
//! does the work as that account, one job for each change. What an application needs beside its
//! files is desired state and is saved here before the job starts: its record, its database with
//! a user of its own, and the folder its site serves. When the job has ended [`settle`] gives an
//! installation its scheduled job, takes back what a failed one had been given, and retires what
//! belonged to a removed one.
//!
//! The administrator can withhold applications from the accounts (`applications.json`).

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::http::Method;
use serde_json::{Value, json};
use xpanel_core::{Account, ErrorCode, Result, XpanelError};
use xpanel_db::repos::jobs::{JobRecord, JobStatus, get_job};
use xpanel_state::paths::AccountSetting;
use xpanel_state::server_settings::revision_of;
use xpanel_state::site_applications::{ApplicationDatabase, SiteApplication};
use xpanel_state::{
    DatabaseGrant, DomainPatch, MutationOptions, NewDatabaseUser, StateStore, now_iso_utc,
};

use crate::AppState;
use crate::routes::{ApiError, CallerContext};

const FILE: &str = "applications.json";
const MAX_WITHHELD: usize = 200;
const MAX_INSTALLED: usize = 200;
/// How often the job of a change is read until it ends, and how many times at most: a job may
/// wait behind others, and a large site takes hours.
const JOB_READ_INTERVAL: Duration = Duration::from_secs(2);
const JOB_READS: u32 = 13 * 1800;

type Answer<T> = std::result::Result<T, ApiError>;

fn unchanged(code: ErrorCode, message: &str, reason: &str) -> XpanelError {
    let mut err = XpanelError::new(code, message);
    err.detail.insert("stateChanged".to_owned(), json!(false));
    err.detail.insert("reason".to_owned(), json!(reason));
    err
}

fn text<'a>(params: &'a Value, key: &str) -> Result<&'a str> {
    params[key]
        .as_str()
        .ok_or_else(|| XpanelError::new(ErrorCode::Validation, format!("{key} is required")))
}

// ---------------------------------------------------------------- what the administrator withholds

fn is_application_id(id: &str) -> bool {
    id.len() <= 64
        && id.starts_with(|c: char| c.is_ascii_lowercase())
        && (id.bytes()).all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// `server.applications.get`: the applications accounts do not see, and the revision of the list.
pub(crate) fn withheld(store: &StateStore) -> Result<Value> {
    let saved = store.server_settings().read_value_if_exists(FILE)?;
    let ids = saved.as_ref().map_or(json!([]), |s| s["withheld"].clone());
    Ok(json!({ "withheld": ids, "revision": revision_of(saved.as_ref().unwrap_or(&Value::Null)) }))
}

/// `server.applications.put`: exactly `withheld` and the revision that was read.
pub(crate) fn withhold(store: &StateStore, body: &Value) -> Result<Value> {
    let ids: Option<std::collections::BTreeSet<String>> = body["withheld"]
        .as_array()
        .filter(|l| l.len() <= MAX_WITHHELD)
        .and_then(|l| {
            l.iter()
                .map(|v| v.as_str().filter(|id| is_application_id(id)))
                .map(|id| id.map(str::to_owned))
                .collect()
        });
    let (Some(ids), Some(expected)) = (ids, body["expectedRevision"].as_str()) else {
        return Err(XpanelError::new(
            ErrorCode::Validation,
            "the withheld applications and the revision that was read are required",
        ));
    };
    if withheld(store)?["revision"] != expected {
        return Err(unchanged(
            ErrorCode::Conflict,
            "the withheld applications changed since they were read; reload before saving",
            "applications_changed",
        ));
    }
    (store.server_settings()).write_json(
        FILE,
        &json!({ "withheld": ids, "updatedAt": now_iso_utc() }),
    )?;
    withheld(store)
}

// ---------------------------------------------------------------- the records

/// The applications of the account whose sites still exist.
fn load(store: &StateStore, aid: &str) -> Result<Vec<SiteApplication>> {
    let saved: Vec<Value> = store
        .read_account_setting(aid, AccountSetting::WebApps)?
        .unwrap_or_default();
    let domains = store.list_domains(Some(aid))?;
    Ok(saved
        .into_iter()
        .filter_map(|raw| serde_json::from_value::<SiteApplication>(raw).ok())
        .filter(|a| domains.iter().any(|d| d.id == a.domain_id))
        .collect())
}

/// `applications.list`.
pub(crate) fn list(store: &StateStore, aid: &str) -> Result<Value> {
    Ok(json!({ "applications": load(store, aid)? }))
}

/// Each change reads the whole list and writes it back: two at once would undo one of them.
fn one_at_a_time() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

fn save(store: &StateStore, aid: &str, all: &[SiteApplication]) -> Result<()> {
    store.write_account_setting(aid, AccountSetting::WebApps, &all)
}

/// A folder of a site as it is written in an address: up to three plain names.
fn is_path(path: &str) -> bool {
    let plain = |part: &str| {
        (1..=64).contains(&part.len())
            && part.starts_with(|c: char| c.is_ascii_alphanumeric())
            && (part.bytes()).all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    };
    path.is_empty() || (path.split('/').count() <= 3 && path.split('/').all(plain))
}

/// Points the site at the folder an application serves, or back at its own.
fn serve(
    store: &StateStore,
    domain_id: &str,
    folder: Option<&str>,
    opts: &MutationOptions,
) -> Result<()> {
    let domain = store
        .get_domain_by_id(domain_id)?
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "domain not found"))?;
    let mut site = domain.site.unwrap_or_default();
    if site.run_directory.as_deref() == folder {
        return Ok(());
    }
    site.run_directory = folder.map(str::to_owned);
    let patch = DomainPatch {
        site: Some(Some(site)),
        ..DomainPatch::default()
    };
    store.update_domain(domain_id, &patch, opts).map(drop)
}

/// `applications.add`: the record of a new installation, with its database and the folder its site
/// serves. All of it is saved, or none.
pub(crate) fn add(
    store: &StateStore,
    actor: &str,
    params: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    let _one = one_at_a_time();
    let aid = text(params, "accountId")?;
    let (id, path) = (text(params, "id")?, text(params, "path")?);
    let domain_id = text(params, "domainId")?;
    let account = store
        .get_account_by_id(aid)?
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
    let domain = (store.list_domains(Some(aid))?.into_iter())
        .find(|d| d.id == domain_id)
        .ok_or_else(|| {
            unchanged(
                ErrorCode::NotFound,
                "the domain is not an active site of this account",
                "site_not_found",
            )
        })?;
    let wrong = |message, reason| Err(unchanged(ErrorCode::Validation, message, reason));
    if !is_path(path) {
        return wrong(
            "name the folder with English letters, digits, dots, dashes or underscores",
            "application_path",
        );
    }
    let serves = params["servedFolder"].as_str();
    if serves.is_some() && !path.is_empty() {
        return wrong(
            "this application needs a site of its own, not a folder in one",
            "application_whole_site",
        );
    }
    let root = if serves.is_some() {
        domain.doc_root.clone()
    } else {
        xpanel_os::types::served_folder(&domain.doc_root, domain.site.as_ref())
    };
    let inside = root
        .trim_end_matches('/')
        .strip_prefix(&format!("{}/", account.home));
    let Some(inside) = inside else {
        return wrong(
            "the folder of this site is not in the home of its account",
            "application_folder",
        );
    };
    let folder = if path.is_empty() {
        inside.to_owned()
    } else {
        format!("{inside}/{path}")
    };
    let mut all = load(store, aid)?;
    if all.iter().any(|a| a.folder == folder) {
        return Err(unchanged(
            ErrorCode::Conflict,
            "an application is installed in this folder already",
            "application_exists",
        ));
    }
    if all.len() >= MAX_INSTALLED {
        return Err(unchanged(
            ErrorCode::LimitExceeded,
            "the account has too many installed applications",
            "too_many_applications",
        ));
    }
    let application = text(params, "application")?;
    let database = match params["authString"].as_str() {
        None => None,
        Some(auth) => {
            let short = &id[..id.len().min(6)];
            let name = format!("{}_{short}", account.username);
            let db = store.create_database(aid, &name, opts)?;
            let user = NewDatabaseUser {
                account_id: aid.to_owned(),
                name: name.clone(),
                auth_string: auth.to_owned(),
                auth_plugin: Some("mysql_native_password".to_owned()),
                initial_grant: Some(DatabaseGrant {
                    database_id: db.id.clone(),
                    privileges: vec!["ALL PRIVILEGES".to_owned()],
                }),
            };
            if let Err(e) = store.create_database_user(&user, opts) {
                store.delete_database(&db.id, opts)?;
                return Err(e);
            }
            Some(ApplicationDatabase {
                user: name.clone(),
                name,
            })
        }
    };
    let record = SiteApplication {
        id: id.to_owned(),
        application: application.to_owned(),
        domain_id: domain_id.to_owned(),
        path: path.to_owned(),
        folder,
        served_folder: serves.map(str::to_owned),
        version: text(params, "version")?.to_owned(),
        secret: text(params, "secret")?.to_owned(),
        database,
        cron_job_id: None,
        created_at: now_iso_utc(),
        created_by: actor.to_owned(),
        job_id: None,
    };
    let served = match serves {
        Some(folder) => serve(store, domain_id, Some(folder), opts),
        None => Ok(()),
    };
    all.push(record.clone());
    if let Err(e) = served.and_then(|()| save(store, aid, &all)) {
        drop_state(store, aid, &record, true, opts)?;
        return Err(e);
    }
    Ok(json!({ "application": record }))
}

/// What belongs to an application beside its files: purged after an installation that did not
/// happen, else its database goes to the trash.
fn drop_state(
    store: &StateStore,
    aid: &str,
    record: &SiteApplication,
    purge: bool,
    opts: &MutationOptions,
) -> Result<()> {
    if let Some(named) = &record.database {
        let of_account = store.list_databases(Some(aid))?;
        if let Some(db) = of_account.iter().find(|d| d.name == named.name) {
            if purge {
                store.delete_database(&db.id, opts)?;
            } else if db.trashed_at.is_none() {
                store.set_database_trashed(&db.id, Some(now_iso_utc()), opts)?;
            }
        }
        let users = store.list_database_users(Some(aid))?;
        if let Some(user) = users.iter().find(|u| u.name == named.user) {
            store.delete_database_user(&user.id, opts)?;
        }
    }
    if let Some(cron) = &record.cron_job_id
        && let Some(job) = store.get_cron_job(cron)?
        && job.account_id == aid
    {
        store.delete_cron_job(cron, opts)?;
    }
    if record.served_folder.is_some() {
        serve(store, &record.domain_id, None, opts)?;
    }
    Ok(())
}

/// `applications.job`: the job that works on an application now.
pub(crate) fn job(store: &StateStore, params: &Value) -> Result<Value> {
    let _one = one_at_a_time();
    let (aid, id) = (text(params, "accountId")?, text(params, "id")?);
    let mut all = load(store, aid)?;
    if let Some(a) = all.iter_mut().find(|a| a.id == id) {
        a.job_id = params["jobId"].as_str().map(str::to_owned);
    }
    save(store, aid, &all)?;
    Ok(json!({ "saved": true }))
}

/// `applications.settle`: finishes what depends on how `jobId` ended, once. `ending` is `installed`
/// (with the scheduled job to make), `undone`, `removed` or `kept`.
pub(crate) fn settled(store: &StateStore, params: &Value, opts: &MutationOptions) -> Result<Value> {
    let _one = one_at_a_time();
    let (aid, id) = (text(params, "accountId")?, text(params, "id")?);
    let mut all = load(store, aid)?;
    let waits =
        |a: &&mut SiteApplication| a.id == id && a.job_id.as_deref() == params["jobId"].as_str();
    let Some(record) = all.iter_mut().find(waits) else {
        return Ok(json!({ "settled": false }));
    };
    let ending = text(params, "ending")?;
    if matches!(ending, "undone" | "removed") {
        let gone = record.clone();
        drop_state(store, aid, &gone, ending == "undone", opts)?;
        all.retain(|a| a.id != id);
        save(store, aid, &all)?;
        return Ok(json!({ "settled": true }));
    }
    record.job_id = None;
    let cron = &params["cron"];
    if let (Some(schedule), Some(command)) = (cron["schedule"].as_str(), cron["command"].as_str())
        && record.cron_job_id.is_none()
    {
        let comment = format!("{} ({id})", record.application);
        let made = store.create_cron_job(aid, schedule, command, &comment, true, None, opts)?;
        record.cron_job_id = Some(made.id);
    }
    save(store, aid, &all)?;
    Ok(json!({ "settled": true }))
}

// ---------------------------------------------------------------- the changes

/// The row of a job once it ended; `None` when it cannot be read or did not end in time.
pub(crate) async fn ended_job(state: &AppState, job: &str) -> Option<JobRecord> {
    for _ in 0..JOB_READS {
        let row = read_job(state, job).await?;
        if !matches!(row.status, JobStatus::Queued | JobStatus::Running) {
            return Some(row);
        }
        tokio::time::sleep(JOB_READ_INTERVAL).await;
    }
    tracing::warn!(job = %job, "a job did not end; what waited for it stays as it is");
    None
}

pub(crate) async fn read_job(state: &AppState, job: &str) -> Option<JobRecord> {
    let (db, id) = (state.db.clone()?, job.to_owned());
    let row = tokio::task::spawn_blocking(move || get_job(&db, &id)).await;
    row.ok()?.ok()?
}

/// Takes back what a start saved before the server refused to apply it, with the change `op`, and
/// answers the error it then ends with.
pub(crate) async fn taken_back(
    state: &AppState,
    caller: &CallerContext,
    op: &str,
    undo: Value,
    mut e: ApiError,
) -> ApiError {
    let saved = |e: &ApiError| e.detail.get("stateChanged") == Some(&json!(true));
    if saved(&e) {
        // It is taken back also where the server does not apply that either.
        let undone = state.store_mutate(caller, op, undo).await;
        if undone.is_ok() || undone.is_err_and(|e| saved(&e)) {
            e.detail.insert("stateChanged".to_owned(), json!(false));
            e.message = e.message.replacen(
                "The change was saved but applying it to the server failed",
                "Applying the change to the server failed, so it was not saved",
                1,
            );
        }
    }
    e
}

/// Drops on the server what a change made there for itself, while the saved state still says whose
/// it is. A failure is only told: the change has ended either way.
pub(crate) async fn drop_made(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
    databases: &[String],
    users: &[String],
) {
    if databases.is_empty() && users.is_empty() {
        return;
    }
    let path = format!("/accounts/{}/databases/drop", account.username);
    let names = json!({ "databases": databases, "users": users });
    if let Err(e) = state
        .forward_agent_json(Some(caller), Method::POST, &path, Some(names))
        .await
    {
        tracing::warn!(account = %account.username, error = %e.message, "a database of a change that ended stays on the server");
    }
}

/// Drops the database user of an application that goes, and the database of one that never came.
/// The record must still wait for `job`: `applications.settle` leaves any other alone too.
async fn drop_own(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
    (id, job): (&str, Option<&str>),
    ending: &str,
) {
    if !matches!(ending, "undone" | "removed") {
        return;
    }
    let of = json!({ "accountId": account.id });
    let Ok(saved) = state.store_read("applications.list", of).await else {
        return;
    };
    let all: Vec<SiteApplication> =
        serde_json::from_value(saved["applications"].clone()).unwrap_or_default();
    let record = (all.into_iter()).find(|a| a.id == id && a.job_id.as_deref() == job);
    if let Some(own) = record.and_then(|a| a.database) {
        let databases: Vec<String> = (ending == "undone")
            .then_some(own.name)
            .into_iter()
            .collect();
        drop_made(state, caller, account, &databases, &[own.user]).await;
    }
}

/// Finishes a change whose job has ended.
async fn settle(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
    id: &str,
    row: &JobRecord,
) {
    let unchanged = row
        .detail
        .get("failure")
        .is_some_and(|f| f["detail"]["stateChanged"] == false);
    let ending = match (row.kind.as_str(), &row.status) {
        ("application.install", JobStatus::Succeeded) => "installed",
        ("application.install", _) if unchanged => "undone",
        ("application.remove", JobStatus::Succeeded) => "removed",
        _ => "kept",
    };
    let cron = match row.detail.get("result") {
        Some(result) if ending == "installed" => result["cron"].clone(),
        _ => Value::Null,
    };
    drop_own(state, caller, account, (id, Some(&row.id)), ending).await;
    let params = json!({ "accountId": account.id, "id": id, "jobId": row.id, "ending": ending,
        "cron": cron });
    if let Err(e) = state
        .store_mutate(caller, "applications.settle", params)
        .await
    {
        tracing::warn!(job = %row.id, error = %e.message, "a change of an application was not settled");
    }
}

fn agent_path(account: &Account) -> String {
    format!("/accounts/{}/applications", account.username)
}

/// What the account can install and has installed. A change whose job ended while the panel was
/// not running is settled first.
pub(crate) async fn view(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
) -> Answer<Value> {
    let path = agent_path(account);
    let read = || state.forward_agent_json(Some(caller), Method::GET, &path, None);
    let mut view = read().await?;
    let mut late = false;
    for a in view["installed"].as_array().into_iter().flatten() {
        let (Some(id), Some(job)) = (a["id"].as_str(), a["jobId"].as_str()) else {
            continue;
        };
        if let Some(row) = read_job(state, job).await
            && !matches!(row.status, JobStatus::Queued | JobStatus::Running)
        {
            settle(state, caller, account, id, &row).await;
            late = true;
        }
    }
    if late {
        view = read().await?;
    }
    let held = state
        .store_read("server.applications.get", json!({}))
        .await?;
    let held = held["withheld"].as_array().cloned().unwrap_or_default();
    if let Some(offered) = view["applications"].as_array_mut() {
        offered.retain(|a| a["kind"] == "site" && !held.contains(&a["id"]));
    }
    Ok(view)
}

fn random(bytes: usize) -> String {
    let mut raw = vec![0u8; bytes];
    rand::RngExt::fill(&mut rand::rng(), raw.as_mut_slice());
    hex::encode(raw)
}

/// Installs, updates or removes an application in a site of the account; answers the job.
pub(crate) async fn change(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
    body: &Value,
) -> Answer<Value> {
    let refuse = |code, message: &str, reason: &str| {
        Err(ApiError::from_xpanel(unchanged(code, message, reason)))
    };
    let view = view(state, caller, account).await?;
    let action = body["action"].as_str().unwrap_or_default();
    let (id, request) = match action {
        "install" => {
            let of = |key: &str| body[key].as_str().unwrap_or_default();
            let offered = view["applications"].as_array().into_iter().flatten();
            let Some(app) = offered.into_iter().find(|a| a["id"] == of("application")) else {
                return refuse(
                    ErrorCode::NotFound,
                    "the application is not offered on this server",
                    "application_not_offered",
                );
            };
            let newest = app["versions"][0].clone();
            let version = body
                .get("version")
                .filter(|v| !v.is_null())
                .unwrap_or(&newest);
            let (id, password) = (random(8), random(16));
            let mut params = json!({
                "accountId": account.id, "id": id, "application": app["id"],
                "domainId": of("domainId"), "path": of("path"), "version": version,
                "secret": random(32), "servedFolder": app["servedFolder"],
            });
            let mut request = json!({ "action": "install", "id": id, "title": of("title"),
                "adminName": of("adminName"), "adminEmail": of("adminEmail"),
                "adminPassword": of("adminPassword") });
            if app["database"] == true {
                let hash = xpanel_os::db::mysql_native_password_hash(&password)?;
                params["authString"] = json!(hash);
                request["databasePassword"] = json!(password);
            }
            if let Err(e) = state.store_mutate(caller, "applications.add", params).await {
                let undo = json!({ "accountId": account.id, "id": id, "ending": "undone" });
                drop_own(state, caller, account, (&id, None), "undone").await;
                return Err(taken_back(state, caller, "applications.settle", undo, e).await);
            }
            (id, request)
        }
        "update" | "remove" => {
            let id = body["id"].as_str().unwrap_or_default();
            let installed = view["installed"].as_array().into_iter().flatten();
            let Some(found) = installed.into_iter().find(|a| a["id"] == id) else {
                return refuse(
                    ErrorCode::NotFound,
                    "this application is not in the sites of the account",
                    "application_not_found",
                );
            };
            if found["jobId"].is_string() {
                return refuse(
                    ErrorCode::Conflict,
                    "a change of this application is already running",
                    "application_change_running",
                );
            }
            (id.to_owned(), json!({ "action": action, "id": id }))
        }
        _ => {
            return refuse(
                ErrorCode::Validation,
                "choose what to do with the application",
                "application_action",
            );
        }
    };
    let path = format!("{}/jobs", agent_path(account));
    let sent = state
        .forward_agent_json(Some(caller), Method::POST, &path, Some(request))
        .await;
    let of = json!({ "accountId": account.id, "id": id });
    let with = |more: Value| {
        let mut all = of.clone();
        if let (Some(all), Value::Object(more)) = (all.as_object_mut(), more) {
            all.extend(more);
        }
        all
    };
    let reply = match sent {
        Ok(reply) => reply,
        Err(e) => {
            // An answer that never came may still have started the work: what it has stays.
            if action == "install" && e.detail.get("stateChanged") == Some(&json!(false)) {
                let undo = with(json!({ "ending": "undone" }));
                let op = "applications.settle";
                drop_own(state, caller, account, (&id, None), "undone").await;
                if let Err(e) = state.store_mutate(caller, op, undo).await {
                    tracing::warn!(id, error = %e.message, "an application that did not start was not taken back");
                }
            }
            return Err(e);
        }
    };
    let job = reply["job"]["id"].as_str().unwrap_or_default().to_owned();
    state
        .store_mutate(caller, "applications.job", with(json!({ "jobId": job })))
        .await?;
    let (state, caller, account) = (state.clone(), caller.clone(), account.clone());
    tokio::spawn(async move {
        if let Some(row) = ended_job(&state, &job).await {
            settle(&state, &caller, &account, &id, &row).await;
        }
    });
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_of_two_applications_at_once_are_both_kept() {
        use crate::transfer_runs::tests::{ready_for_accounts, scratch, source_plan};
        let (_dir, store, _db) = scratch();
        ready_for_accounts(&store);
        let made = crate::transfer_runs::import_account(
            &store,
            &json!({ "source": "shop", "target": "shop", "plan": "moved", "createPlan": true,
                "dedicatedIpv4": false, "droppedDomains": [], "bundle": {
                    "account": { "home": "/home/shop", "primaryDomain": "shop.example.test" },
                    "plan": source_plan(),
                    "domains": [{ "name": "shop.example.test", "docRoot": "/home/shop/public_html",
                        "kind": "primary" }] } }),
        );
        let aid = made.unwrap()["account"]["id"].as_str().unwrap().to_owned();
        let site = store.list_domains(Some(&aid)).unwrap()[0].id.clone();
        let app = |id: &str| SiteApplication {
            id: id.to_owned(),
            application: "joomla".to_owned(),
            domain_id: site.clone(),
            path: id.to_owned(),
            folder: format!("public_html/{id}"),
            served_folder: None,
            version: "1".to_owned(),
            secret: String::new(),
            database: None,
            cron_job_id: None,
            created_at: now_iso_utc(),
            created_by: "root".to_owned(),
            job_id: None,
        };
        save(&store, &aid, &[app("a"), app("b")]).unwrap();
        std::thread::scope(|threads| {
            for id in ["a", "b"] {
                let (store, aid) = (&store, &aid);
                threads.spawn(move || {
                    for n in 0..50 {
                        let of = json!({ "accountId": aid, "id": id, "jobId": n.to_string() });
                        job(store, &of).unwrap();
                        let all = load(store, aid).unwrap();
                        let own = all.iter().find(|a| a.id == id).unwrap();
                        assert_eq!(own.job_id, Some(n.to_string()));
                    }
                });
            }
        });
    }

    #[test]
    fn a_folder_of_an_application_is_up_to_three_plain_names() {
        for good in ["", "blog", "shop/new", "a/b/c", "v1.2_x-y"] {
            assert!(is_path(good), "{good}");
        }
        for bad in [
            "/",
            "blog/",
            "../x",
            ".hidden",
            "a//b",
            "a/b/c/d",
            "مدونة",
            "a b",
            "-x",
        ] {
            assert!(!is_path(bad), "{bad}");
        }
    }
}
