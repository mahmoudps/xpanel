//! Running a reviewed server-to-server transfer, and the source side it reads.
//!
//! Source: `POST /api/transfers/source/accounts/<user>/package` has the host package the account
//! (its archive: home with mail and a dump of each MariaDB database); `GET …/package/<id>` answers
//! the signed manifest once it is ready: the artifacts with their size and SHA-256, and the
//! account's desired state (`bundle`). The signature is HMAC-SHA256 under the root API token the
//! destination called with, over the manifest's JSON text. `GET …/package/<id>/<artifact>`
//! streams an artifact; `DELETE …/package/<id>` removes the files.
//!
//! Destination: the accounts of the review run one at a time in the background. For each, the
//! source packages it, the manifest is verified, the host downloads every artifact and checks its
//! signed size and digest, the account is rebuilt here from the bundle under the review's
//! resolutions (new name, plan, dropped domains, a fresh uid), the host restores the home and
//! loads each database. A failed copy is retained if a live switch is uncertain. A stop request
//! ends the run after the current account. A live session adds the freeze, final sync and cutover
//! of `live_transfer` after the first copy.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::time::Duration;

use axum::http::Method;
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Map, Value, json};
use sha2::Sha256;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use xpanel_core::progress::{self, Outcome, Tracker};
use xpanel_core::rules::{DB_NAME_MAX, DB_USER_MAX};
use xpanel_core::{Account, ErrorCode, Locale, StoredMessage, XpanelError};
use xpanel_db::Db;
use xpanel_db::repos::jobs::{self, JobStatus};
use xpanel_state::{
    DatabaseGrant, DomainPatch, MailRoutingState, MutationOptions, NewAccount, NewDatabaseUser,
    NewDomain, NewPlan, NewServiceUser, PhpSettings, StateStore,
};

use crate::routes::{ApiError, CallerContext};
use crate::transfer_sessions::{self as sessions, Progress, ReviewAccount, Session};
use crate::{AppState, default_php_settings, parse_mail_auth_options, provision_default_zone};

const ARCHIVE: &str = "account.tar.gz";
/// The files of a package, in the order its manifest names them. The second is there when a site
/// of the account serves a certificate.
pub(crate) const ARTIFACTS: [&str; 2] = [ARCHIVE, "certificates.json"];
const MAX_ARTIFACT_BYTES: u64 = 1024 * 1024 * 1024 * 1024;
const POLL: Duration = Duration::from_secs(3);
/// How long the source may take to package a large home.
const PACKAGE_TIMEOUT: Duration = Duration::from_secs(6 * 60 * 60);
/// A program installs in minutes; past this the move goes on without it.
const INSTALL_TIMEOUT: Duration = Duration::from_secs(150 * 60);

/// Sessions whose run this process drives now.
static RUNNING: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

type Result<T> = xpanel_core::Result<T>;

fn fail(code: ErrorCode, message: impl Into<String>) -> XpanelError {
    XpanelError::with_detail(
        code,
        message,
        [("stateChanged".to_owned(), json!(false))].into(),
    )
}

fn precondition(message: impl Into<String>) -> XpanelError {
    fail(ErrorCode::PreconditionFailed, message)
}

pub(crate) fn is_running(id: &str) -> bool {
    RUNNING.lock().map(|r| r.contains(id)).unwrap_or(false)
}

pub(crate) fn set_running(id: &str, on: bool) -> bool {
    let Ok(mut r) = RUNNING.lock() else {
        return false;
    };
    if on {
        r.is_empty() && r.insert(id.to_owned())
    } else {
        r.remove(id)
    }
}

// ---- The run's job ----------------------------------------------------------------------------
//
// A run keeps a row in the shared jobs table, which `/api/jobs/{id}`, the jobs list and the CLI
// follow. Its meter is read from the session the run saves, never measured twice: the meter of
// the account that moved last and how many of the run's accounts are moved. This process runs
// the work, so a stop of the job is the run's own stop, and this process settles a row that a
// restart left running.

/// The kind of a run's job row.
pub(crate) const JOB_KIND: &str = "transfer.run";

/// The run's progress as its job shows it, read from session `s`; `started_at` is the job's start.
fn job_meter(s: &Session, started_at: &str) -> progress::Progress {
    let now = OffsetDateTime::now_utc();
    let newest = s
        .progress
        .iter()
        .filter(|(_, p)| !matches!(p.phase.as_str(), "pending" | "done" | "failed"))
        .filter_map(|(name, p)| Some((name, p.meter.as_ref()?)))
        .max_by_key(|(_, m)| OffsetDateTime::parse(&m.updated_at, &Rfc3339).ok());
    let mut tracker = match newest {
        Some((name, m)) => {
            let mut t = Tracker::resume(m.clone());
            t.item(Some(name), now);
            t
        }
        None => Tracker::new(&[], now),
    };
    let moved = s.progress.values().filter(|p| p.phase == "done").count();
    tracker.units(moved as u64, Some(s.progress.len() as u64), "accounts", now);
    let mut out = tracker.progress().clone();
    started_at.clone_into(&mut out.started_at);
    out
}

/// Saves the run of session `s`, started by `actor`, as a running job and answers its id.
fn open_job(db: &Db, actor: &str, s: &Session) -> Result<String> {
    let id = uuid::Uuid::new_v4().to_string();
    let source: String = s.auth.url.chars().take(400).collect();
    let summary = StoredMessage::new("Server transfer from {source}", json!({ "source": source }));
    let started = crate::session::now_iso_utc();
    jobs::enqueue_durable_job(
        db,
        &jobs::EnqueueDurableJobInput {
            id: Some(id.clone()),
            kind: JOB_KIND.to_owned(),
            actor: actor.to_owned(),
            summary: Some(summary.render(Locale::En)),
            detail: BTreeMap::from([
                (jobs::SUMMARY_MESSAGE_KEY.to_owned(), json!(summary)),
                ("session".to_owned(), json!(s.id)),
                ("meter".to_owned(), json!(job_meter(s, &started))),
                ("progress".to_owned(), json!(0)),
                // The run stops between two accounts, never inside one.
                ("cancellable".to_owned(), json!(true)),
                ("cancelRequested".to_owned(), json!(false)),
            ]),
            max_attempts: Some(1),
            ..Default::default()
        },
    )?;
    jobs::update_job_progress(db, &id, 0, None)?;
    Ok(id)
}

/// Saves the job meter of run `id` from its session, while the job runs.
fn save_meter(db: &Db, store: &StateStore, id: &str) -> Result<()> {
    let s = sessions::get(store, id)?;
    let Some(row) = s
        .job
        .as_deref()
        .map(|j| jobs::get_job(db, j))
        .transpose()?
        .flatten()
    else {
        return Ok(());
    };
    if !matches!(row.status, JobStatus::Queued | JobStatus::Running) {
        return Ok(());
    }
    let meter = job_meter(&s, row.started_at.as_deref().unwrap_or(&row.created_at));
    let percent = meter.percent.unwrap_or(0);
    let mut detail = row.detail;
    detail.insert("meter".to_owned(), json!(meter));
    detail.insert("progress".to_owned(), json!(percent));
    detail.insert(
        "cancelRequested".to_owned(),
        json!(s.stop_requested_at.is_some()),
    );
    jobs::update_job_progress(db, &row.id, i64::from(percent.min(99)), None)?;
    jobs::update_job_detail(db, &row.id, &detail)
}

fn save_job(state: &AppState, id: &str) {
    if let Some(db) = state.db.as_deref()
        && let Err(e) = save_meter(db, &state.store, id)
    {
        tracing::warn!(session = %id, "the transfer's job progress was not saved: {}", e.message);
    }
}

/// Tells every open page that run `id` moved, and saves its job meter.
fn progressed(state: &AppState, caller: &CallerContext, id: &str) {
    state.publish_state_change(caller, "transfers.sessions.progress", &[]);
    save_job(state, id);
}

/// Ends job row `job` with `outcome`: its last meter is `last` (the saved one when `None`), and
/// `extra` goes into its detail.
pub(crate) fn end_job(
    db: &Db,
    job: &str,
    last: Option<progress::Progress>,
    outcome: Outcome,
    error: Option<&str>,
    extra: &[(&str, Value)],
) -> Result<()> {
    let Some(row) = jobs::get_job(db, job)? else {
        return Ok(());
    };
    let mut detail = row.detail;
    let last = last
        .or_else(|| serde_json::from_value(detail.get("meter")?.clone()).ok())
        .unwrap_or_default();
    let mut tracker = Tracker::resume(last);
    tracker.finish(outcome, OffsetDateTime::now_utc());
    detail.insert("meter".to_owned(), json!(tracker.progress()));
    for (key, value) in extra {
        detail.insert((*key).to_owned(), value.clone());
    }
    let status = match outcome {
        Outcome::Succeeded => JobStatus::Succeeded,
        Outcome::Failed => JobStatus::Failed,
        Outcome::Cancelled => JobStatus::Cancelled,
    };
    jobs::finish_job(db, job, status, error, None, Some(&detail))?;
    Ok(())
}

/// Ends the job of finished run `s` as the run ended, with what it moved.
fn finish_run_job(db: &Db, s: &Session) -> Result<()> {
    let Some(job) = s.job.as_deref() else {
        return Ok(());
    };
    let Some(row) = jobs::get_job(db, job)? else {
        return Ok(());
    };
    let outcome = match s.state.as_str() {
        "completed" => Outcome::Succeeded,
        "cancelled" => Outcome::Cancelled,
        _ => Outcome::Failed,
    };
    let count = |phase: &str| s.progress.values().filter(|p| p.phase == phase).count();
    let result = json!({
        "state": s.state,
        "moved": count("done"),
        "failed": count("failed"),
        "accounts": s.progress.len(),
        // Over the start reply's own view, which was read when nothing had moved yet.
        "session": { "state": s.state },
        "summary": { "state": s.state },
    });
    let meter = job_meter(s, row.started_at.as_deref().unwrap_or(&row.created_at));
    let error =
        (outcome == Outcome::Failed).then(|| s.error.as_deref().unwrap_or("the transfer failed"));
    let mut detail = vec![
        ("result", result),
        ("cancelRequested", json!(s.stop_requested_at.is_some())),
    ];
    if error.is_some() {
        let why: BTreeMap<&str, &str> = s
            .progress
            .iter()
            .filter_map(|(name, p)| Some((name.as_str(), p.error.as_deref()?)))
            .collect();
        detail.push((
            "failure",
            json!({ "code": ErrorCode::PreconditionFailed, "message": error, "detail": { "accounts": why } }),
        ));
    }
    end_job(db, job, Some(meter), outcome, error, &detail)
}

/// A job of a run this process does not drive was left running by a restart: it ends failed with
/// an unknown outcome and the reason its session gives.
fn settle_jobs(db: &Db, store: &StateStore) {
    let running = jobs::JobQuery {
        status: Some(JobStatus::Running),
        kind_prefix: Some(JOB_KIND.to_owned()),
        limit: Some(500),
        ..jobs::JobQuery::default()
    };
    let rows = match jobs::list_jobs(db, &running) {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!("the interrupted transfer jobs were not read: {}", e.message);
            return;
        }
    };
    for row in rows.iter().filter(|r| r.kind == JOB_KIND) {
        let session = row.detail.get("session").and_then(Value::as_str);
        if session.is_some_and(is_running) {
            continue;
        }
        let why = session
            .and_then(|id| sessions::get(store, id).ok())
            .and_then(|s| s.error)
            .unwrap_or_else(|| sessions::INTERRUPTED.to_owned());
        let extra = [("failureClass", json!("unknown_outcome"))];
        if let Err(e) = end_job(db, &row.id, None, Outcome::Failed, Some(&why), &extra) {
            tracing::warn!(job = %row.id, "an interrupted transfer job was not settled: {}", e.message);
        }
    }
}

/// A stop of job `id`: `Ok(false)` when it is no run's job, else the run's stop after its current
/// account.
pub(crate) async fn stop_job(
    state: &AppState,
    caller: &CallerContext,
    id: &str,
) -> std::result::Result<bool, ApiError> {
    let Some(db) = state.db.as_deref() else {
        return Ok(false);
    };
    let Some(row) = jobs::get_job(db, id)
        .map_err(api)?
        .filter(|r| r.kind == JOB_KIND)
    else {
        return Ok(false);
    };
    // A finished job's session may run again under another job.
    let session = row.detail.get("session").and_then(Value::as_str);
    let (Some(session), JobStatus::Queued | JobStatus::Running) = (session, row.status) else {
        return Err(api(fail(
            ErrorCode::Conflict,
            "only a running transfer can be stopped",
        )));
    };
    request_stop(state, caller, session, None).await?;
    Ok(true)
}

// ---- Source -----------------------------------------------------------------------------------

fn without(mut v: Value, keys: &[&str]) -> Value {
    if let Some(o) = v.as_object_mut() {
        for k in keys {
            o.remove(*k);
        }
    }
    v
}

/// The account's desired state as this server holds it. Password material travels as the stored
/// hashes only (mailbox scheme hashes, MariaDB authentication strings), so sites and mail keep
/// working after the move; it is sent once over the pinned channel and never saved in a session.
pub(crate) fn source_bundle(store: &StateStore, username: &str) -> Result<Value> {
    let snap = store.read_snapshot()?;
    let acc = snap
        .accounts
        .iter()
        .find(|a| a.username == username && sessions::source_available(a))
        .ok_or_else(|| fail(ErrorCode::NotFound, "account not found"))?;
    let plan = snap
        .plans
        .iter()
        .find(|p| p.id == acc.plan_id)
        .ok_or_else(|| precondition("the account plan is not saved here"))?;
    let own = |id: &str| id == acc.id;
    let names: std::collections::HashMap<&str, &str> = snap
        .domains
        .iter()
        .filter(|d| own(&d.account_id))
        .map(|d| (d.id.as_str(), d.name.as_str()))
        .collect();
    let domains: Vec<Value> = snap
        .domains
        .iter()
        .filter(|d| own(&d.account_id))
        .map(|d| {
            let mut v = without(
                json!(d),
                &[
                    "id",
                    "accountId",
                    "parentId",
                    "certificateId",
                    "ipv4",
                    "ipv6",
                ],
            );
            v["parent"] = json!(d.parent_id.as_deref().and_then(|p| names.get(p)));
            v
        })
        .collect();
    let databases: Vec<&xpanel_state::Database> = snap
        .databases
        .iter()
        .filter(|d| {
            own(&d.account_id) && d.trashed_at.is_none() && json!(d.engine) == json!("mariadb")
        })
        .collect();
    let db_name = |id: &str| {
        databases
            .iter()
            .find(|d| d.id == id)
            .map(|d| d.name.clone())
    };
    let users: Vec<Value> = snap
        .database_users
        .iter()
        .filter(|u| own(&u.account_id))
        .map(|u| {
            let grants: Vec<Value> = u
                .grants
                .iter()
                .filter_map(|g| Some(json!({ "database": db_name(&g.database_id)?, "privileges": g.privileges })))
                .collect();
            json!({ "name": u.name, "authPlugin": u.auth_plugin, "authString": u.auth_string, "grants": grants })
        })
        .collect();
    // A role and its databases travel with the verifier and the owner the source saved.
    let postgresql_users: Vec<Value> = snap
        .postgresql_users
        .iter()
        .flatten()
        .filter(|u| own(&u.account_id))
        .map(|u| json!({ "name": u.name, "authString": u.auth_string }))
        .collect();
    let postgresql_databases: Vec<Value> = snap
        .postgresql_databases
        .iter()
        .flatten()
        .filter(|d| own(&d.account_id) && d.trashed_at.is_none())
        .map(|d| json!({ "name": d.name, "owner": d.owner }))
        .collect();
    let mailboxes: Vec<Value> = snap
        .service_users
        .iter()
        .filter(|m| own(&m.account_id))
        .map(|m| {
            json!({ "login": m.login, "passwordHash": m.password_hash, "services": m.services,
                    "mailboxQuotaMb": m.mailbox_quota_mb, "ftpDir": m.ftp_dir, "ftpLogin": m.ftp_login,
                    "mailAccess": m.mail_access })
        })
        .collect();
    let zones: Vec<Value> = snap
        .zones
        .iter()
        .filter(|z| z.account_id.as_deref() == Some(acc.id.as_str()))
        .map(|z| {
            let records: Vec<Value> = z
                .records
                .iter()
                .map(|r| json!({ "name": r.name, "type": r.r#type, "ttl": r.ttl, "content": r.content, "priority": r.priority }))
                .collect();
            json!({ "name": z.name, "records": records })
        })
        .collect();
    let cron: Vec<Value> = snap
        .cron_jobs
        .iter()
        .filter(|j| own(&j.account_id))
        .map(|j| json!({ "id": j.id, "schedule": j.schedule, "command": j.command, "comment": j.comment, "enabled": j.enabled, "maxRuntimeSec": j.max_runtime_sec }))
        .collect();
    let mut routing = snap.mail_routing.clone().unwrap_or_default();
    keep_mail(&mut routing, |record, domain| {
        // What was saved for an earlier mailbox of the same address stays behind.
        let holder = record["ownerAuthority"]["serviceUserId"].as_str();
        if holder.is_some_and(|id| !snap.service_users.iter().any(|m| m.id == id)) {
            return false;
        }
        match record["accountId"].as_str() {
            Some(id) => own(id),
            None => domain.is_some_and(|d| names.values().any(|n| *n == d)),
        }
    })?;
    let runtime = store
        .read_json_value(&xpanel_state::paths::account_runtime(username))?
        .unwrap_or_default();
    let caches: serde_json::Map<String, Value> = runtime["cache"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, c)| c["enabled"] == true)
        .map(|(service, c)| (service.clone(), c["memoryMb"].clone()))
        .collect();
    let php = (snap.domains.iter().filter(|d| own(&d.account_id)))
        .map(|d| d.php.version.as_str())
        .collect();
    let left_behind = sessions::left_behind(store, &snap, acc, &php)?;
    Ok(json!({
        "caches": caches,
        "account": { "username": acc.username, "home": acc.home, "primaryDomain": acc.primary_domain,
                     "contactEmail": acc.contact_email, "ipv4": acc.ipv4, "limits": acc.limits, "leftBehind": left_behind,
                     "suspended": acc.status == xpanel_core::AccountStatus::Suspended },
        "mailRouting": routing,
        "plan": without(json!(plan), &["id", "ownerId", "featureListId"]),
        "domains": domains,
        "databases": databases.iter().map(|d| json!({ "name": d.name })).collect::<Vec<_>>(),
        "databaseUsers": users,
        "postgresqlDatabases": postgresql_databases,
        "postgresqlUsers": postgresql_users,
        "mailboxes": mailboxes,
        "zones": zones,
        "cron": cron,
    }))
}

/// Keeps the mail records `wanted` takes, each asked with the domain it belongs to.
fn keep_mail(
    routing: &mut MailRoutingState,
    wanted: impl Fn(&Value, Option<&str>) -> bool,
) -> Result<()> {
    for rows in routing.lists_mut() {
        let mut kept = Vec::with_capacity(rows.len());
        for record in rows.drain(..) {
            let domain = xpanel_state::account_mail::record_domain(&record)?;
            if record.is_object() && wanted(&record, domain.as_deref()) {
                kept.push(record);
            }
        }
        *rows = kept;
    }
    Ok(())
}

/// The owner's panel sign-in as this server stores it: the hash of the password, the one an earlier
/// move left beside it, and whether a new one is due. The secret of a second step stays here.
pub(crate) fn source_login(
    store: &StateStore,
    db: &xpanel_db::Db,
    username: &str,
) -> Result<Value> {
    use xpanel_db::repos::principals;
    let account = store
        .get_account(username)?
        .ok_or_else(|| fail(ErrorCode::NotFound, "account not found"))?;
    let Some(owner) = principals::find_principal_by_account_id(db, &account.id)? else {
        return Ok(Value::Null);
    };
    Ok(json!({
        "passwordHash": owner.password_hash,
        "movedPasswordHash": principals::moved_password_hash(db, &owner.id)?,
        "forcePasswordChange": owner.force_password_change,
        "twoFactor": owner.totp_enabled,
    }))
}

/// The manifest of a finished package task (`task` as the host answered it) and the owner's sign-in
/// ([`source_login`]).
pub(crate) fn source_manifest(
    store: &StateStore,
    username: &str,
    package: &str,
    task: &Value,
    login: Value,
) -> Result<Value> {
    let source = store
        .get_server_settings()?
        .map(|s| s.settings.hostname)
        .filter(|h| !h.is_empty())
        .ok_or_else(|| {
            precondition("this server has no saved hostname; finish server setup first")
        })?;
    let mut bundle = source_bundle(store, username)?;
    bundle["account"]["login"] = login;
    Ok(json!({
        "source": source,
        "username": username,
        "package": package,
        "createdAt": task["updatedAt"],
        "artifacts": task["result"]["artifacts"],
        "bundle": bundle,
    }))
}

fn mac(token: &str, manifest: &Value) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(token.as_bytes()).expect("hmac accepts any key");
    mac.update(manifest.to_string().as_bytes());
    mac
}

/// HMAC-SHA256 under the API token both servers hold, over the manifest's JSON text.
pub(crate) fn sign_manifest(token: &str, manifest: &Value) -> String {
    hex::encode(mac(token, manifest).finalize().into_bytes())
}

fn keys_are(v: &Value, keys: &[&str]) -> bool {
    v.as_object()
        .is_some_and(|o| o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k)))
}

fn bounded(v: &Value, max: usize) -> bool {
    v.as_array().is_some_and(|a| a.len() <= max)
}

/// The destination's check of a source reply: the exact envelope, the expected source, account
/// and package, a matching signature, and artifacts this server will accept. The store rules
/// check the rest when the account is built.
pub(crate) fn verify_manifest(
    raw: &Value,
    token: &str,
    source: &str,
    username: &str,
    package: &str,
) -> Result<Value> {
    let bad = || precondition("the source returned an invalid or unsigned package manifest");
    if !keys_are(raw, &["manifest", "signature", "state"]) || raw["state"] != "ready" {
        return Err(bad());
    }
    let signature = raw["signature"]
        .as_str()
        .filter(|s| s.len() == 64)
        .and_then(|s| hex::decode(s).ok())
        .ok_or_else(bad)?;
    let m = &raw["manifest"];
    mac(token, m).verify_slice(&signature).map_err(|_| bad())?;
    let ok = keys_are(
        m,
        &[
            "artifacts",
            "bundle",
            "createdAt",
            "package",
            "source",
            "username",
        ],
    ) && m["source"] == source
        && m["username"] == username
        && m["package"] == package
        && m["createdAt"].as_str().is_some_and(|c| c.len() <= 40);
    let artifacts = m["artifacts"].as_array().ok_or_else(bad)?;
    let artifacts_ok = matches!(artifacts.len(), 1 | 2)
        && artifacts.iter().zip(ARTIFACTS).all(|(a, name)| {
            keys_are(a, &["bytes", "name", "sha256"])
                && a["name"] == name
                && a["bytes"].as_u64().is_some_and(|b| b <= MAX_ARTIFACT_BYTES)
                && a["sha256"].as_str().is_some_and(|h| {
                    h.len() == 64 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                })
        });
    let b = &m["bundle"];
    let bundle_ok = b["account"]["username"] == username
        && b["account"]["home"].as_str().is_some()
        && b["plan"].is_object()
        && bounded(&b["domains"], 5000)
        && bounded(&b["databases"], 10_000)
        && bounded(&b["databaseUsers"], 10_000)
        // A source of an earlier version does not name them.
        && ["postgresqlDatabases", "postgresqlUsers"]
            .iter()
            .all(|k| b[*k].is_null() || bounded(&b[*k], 10_000))
        && bounded(&b["mailboxes"], 100_000)
        && bounded(&b["zones"], 5000)
        && bounded(&b["cron"], 1000);
    if !(ok && artifacts_ok && bundle_ok) {
        return Err(bad());
    }
    Ok(m.clone())
}

// ---- Destination: the account built from a bundle -------------------------------------------

/// `source_x` -> `target_x` for databases and database users when the account is renamed. It is
/// renamed only when `source` is another account's name here or a reserved one, so no name under
/// it has room; the review lists the new names. A name outside that prefix stays as it is.
pub(crate) fn rename_prefixed(
    name: &str,
    source: &str,
    target: &str,
    max: usize,
) -> Result<String> {
    let Some(rest) = name.strip_prefix(source).filter(|r| r.starts_with('_')) else {
        return Ok(name.to_owned());
    };
    let renamed = format!("{target}{rest}");
    if renamed.len() > max {
        return Err(precondition(format!(
            "{renamed} would exceed the database name limit; rename the account to a shorter name"
        )));
    }
    Ok(renamed)
}

/// A source path inside the source home, as a path relative to the home.
pub(crate) fn relative_to_home(path: &str, home: &str) -> Result<String> {
    if path == home {
        return Ok(String::new());
    }
    path.strip_prefix(home)
        .and_then(|r| r.strip_prefix('/'))
        .map(str::to_owned)
        .ok_or_else(|| precondition("a path is outside the source account home"))
}

fn list(v: &Value) -> Vec<Value> {
    v.as_array().cloned().unwrap_or_default()
}

/// `transfers.accounts.import`: saves the account a bundle describes under the review's
/// resolutions. Nothing is kept when a step fails; the host applies the account after this returns.
pub(crate) fn import_account(store: &StateStore, params: &Value) -> Result<Value> {
    let b = &params["bundle"];
    let (source, target) = (
        params["source"].as_str().unwrap_or_default(),
        params["target"].as_str().unwrap_or_default(),
    );
    let dropped: BTreeSet<String> =
        serde_json::from_value(params["droppedDomains"].clone()).unwrap_or_default();
    if store.get_account(target)?.is_some() {
        return Err(precondition(format!(
            "this server already has an account named {target}; nothing was changed"
        )));
    }
    let primary = b["account"]["primaryDomain"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    if dropped.contains(&primary) {
        return Err(precondition(format!(
            "the primary domain of {source} is dropped; it cannot be transferred"
        )));
    }
    let plan_name = params["plan"].as_str().unwrap_or_default();
    let opts = MutationOptions::by_administrator();
    // The plan and feature list made here, taken back when the account is not saved.
    let mut made = crate::cpanel_imports::Made::default();
    let plan_id = match store
        .list_plans(None)?
        .into_iter()
        .find(|p| p.name == plan_name)
    {
        Some(p) => p.id,
        None if params["createPlan"] == true => {
            let (features, new) =
                crate::cpanel_imports::feature_list_for_new_plan(store, None, &opts)?;
            if new {
                made.feature_list = Some(features.clone());
            }
            let mut raw = b["plan"].clone();
            raw["name"] = json!(plan_name);
            raw["ownerId"] = Value::Null;
            raw["featureListId"] = json!(features);
            let plan = serde_json::from_value::<NewPlan>(raw)
                .map_err(|_| precondition("the source plan cannot be created here"))
                .and_then(|new| store.create_plan(&new, &opts))
                .inspect_err(|_| made.undo(store, &opts))?;
            made.plan = Some(plan.id.clone());
            plan.id
        }
        None => {
            return Err(precondition(format!(
                "plan {plan_name} does not exist on this server"
            )));
        }
    };
    let ipv4 = crate::resolve_create_ipv4(
        store,
        &if params["dedicatedIpv4"] == true {
            json!({"ipAssignment":"dedicated:auto"})
        } else {
            json!({})
        },
        None,
        &plan_id,
    )
    .inspect_err(|_| made.undo(store, &opts))?;
    let (account, _) = store
        .create_account(
            &NewAccount {
                username: target.to_owned(),
                primary_domain: primary.clone(),
                plan_id: plan_id.clone(),
                owner_id: None,
                contact_email: b["account"]["contactEmail"]
                    .as_str()
                    .map_or_else(|| format!("{target}@{primary}"), str::to_owned),
                ipv4,
                ipv6: None,
                extra_ips: None,
                shell: xpanel_core::ShellAccess::None,
                home_base: None,
                php: default_php_settings(store),
            },
            &opts,
        )
        .inspect_err(|_| made.undo(store, &opts))?;
    let summary = match build(store, &account, params, source, &dropped) {
        Ok(s) => s,
        Err(mut e) => {
            // Nothing reached the host yet: taking the saved account back, and what was made for
            // it, undoes the import.
            if store.delete_account(&account.id, &opts).is_err() {
                e.message = format!(
                    "{}; the partly saved account {target} could not be taken back, review it before retrying",
                    e.message
                );
                e.detail
                    .insert("verificationRequired".to_owned(), json!(true));
                e.detail.insert("stateChanged".to_owned(), json!(true));
            } else {
                made.undo(store, &opts);
            }
            return Err(e);
        }
    };
    // The owner signs in here with the password of the source. A source before 0.1.281 sends none.
    let login = &b["account"]["login"];
    let kept = login["passwordHash"]
        .as_str()
        .filter(|h| crate::auth::is_panel_password_hash(h));
    let moved = login["movedPasswordHash"]
        .as_str()
        .filter(|h| kept.is_some() && xpanel_db::validation::assert_moved_password_hash(h).is_ok());
    let mut summary = summary;
    summary["passwordResetRequired"] = json!(kept.is_none());
    summary["twoFactorLeft"] = json!(login["twoFactor"] == true);
    Ok(json!({
        "account": Account::from(&account),
        "result": summary,
        "_initialPasswordHash": kept.map_or_else(|| params["_initialPasswordHash"].clone(), |h| json!(h)),
        "_forcePasswordChange": kept.is_none() || login["forcePasswordChange"] == true,
        "_movedPasswordHash": moved,
    }))
}

/// The password the owner set on the source while the account was copied is the one that opens it
/// here. One set here since the import stays.
pub(crate) fn follow_password(
    db: &xpanel_db::Db,
    account_id: &str,
    first: &Value,
    last: &Value,
) -> Result<()> {
    use xpanel_db::repos::principals;
    let (Some(before), Some(now)) = (
        first["passwordHash"].as_str(),
        last["passwordHash"].as_str(),
    ) else {
        return Ok(());
    };
    if before == now {
        return Ok(());
    }
    match principals::find_principal_by_account_id(db, account_id)? {
        Some(owner) if owner.password_hash == before => {
            let due = last["forcePasswordChange"] == true;
            principals::set_password_hash(db, &owner.id, now, due, false, None)
        }
        _ => Ok(()),
    }
}

/// `transfers.accounts.certificates`: each site serves the certificate it served on its source,
/// from before the DNS change on. One issued through ACME there renews here.
pub(crate) fn bind_certificates(store: &StateStore, params: &Value) -> Result<Value> {
    let aid = params["accountId"].as_str().unwrap_or_default();
    for c in list(&params["certificates"]) {
        let name = c["domain"].as_str().unwrap_or_default();
        crate::bind_certificate(
            store,
            aid,
            name,
            &c,
            c["acme"] == true,
            &MutationOptions::default(),
        )?;
    }
    Ok(json!({ "_accountId": aid }))
}

/// `transfers.accounts.tasks`: the named scheduled tasks of a live copy run here, or no longer.
pub(crate) fn switch_tasks(
    store: &StateStore,
    params: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    let enabled = params["enabled"] == json!(true);
    for id in params["jobs"].as_array().into_iter().flatten() {
        let id = id.as_str().unwrap_or_default();
        store.update_cron_job(id, None, None, None, Some(enabled), None, opts)?;
    }
    Ok(json!({ "_accountId": params["accountId"] }))
}

/// A moved site's PHP settings: its own on the version it ran, or on the nearest installed
/// one when this host lacks that version. Settings that do not parse, or a version nothing
/// here can stand in for, give the server default.
fn moved_php(source: &Value, observed_php: &Value, fallback: &PhpSettings) -> PhpSettings {
    let Ok(own) = serde_json::from_value::<PhpSettings>(source.clone()) else {
        return fallback.clone();
    };
    let wanted = own.version.clone();
    let settled = crate::server_php::settle_version(own, observed_php, &wanted);
    if xpanel_os::validate::is_php_version(&settled.version) {
        settled
    } else {
        fallback.clone()
    }
}

fn build(
    store: &StateStore,
    account: &xpanel_state::StoredAccount,
    params: &Value,
    source: &str,
    dropped: &BTreeSet<String>,
) -> Result<Value> {
    let (b, observed_php, held) = (
        &params["bundle"],
        &params["_observedPhp"],
        &params["_mariadbNames"],
    );
    let live = params["live"] == true;
    if live {
        crate::live_transfer::hold_copy(store, &account.id)?;
    }
    let opts = MutationOptions::by_administrator();
    let own_limits = serde_json::from_value(b["account"]["limits"].clone())
        .map_err(|_| precondition("the source account limits cannot be read here"))?;
    let account = &crate::cpanel_imports::with_own_limits(store, account, own_limits, &opts)?;
    let (aid, home, target) = (
        account.id.clone(),
        account.home.clone(),
        account.username.clone(),
    );
    let source_home = b["account"]["home"].as_str().unwrap_or_default();
    // A standby server leaves the zones to its primary until it takes over.
    let primary_host = params["standby"].as_str();
    if let Some(host) = primary_host {
        let at = b["account"]["ipv4"].as_str();
        crate::live_transfer::write_moved(store, &account.id, at, host)?;
    } else {
        let template = crate::account_templates::records_for_new_account(
            store,
            &account.plan_id,
            &account.primary_domain,
        )?;
        provision_default_zone(
            store,
            account,
            parse_mail_auth_options(&json!({}))?,
            template.as_deref(),
        )?;
    }
    let fallback = default_php_settings(store);
    let php = |v: &Value| -> PhpSettings { moved_php(v, observed_php, &fallback) };
    let rebased = |root: &str| -> Result<String> {
        xpanel_os::validate::validate_doc_root(&home, &relative_to_home(root, source_home)?)
    };
    let doc_root = |d: &Value| rebased(d["docRoot"].as_str().unwrap_or_default());
    let wildcard_doc_root = |d: &Value| d["wildcardDocRoot"].as_str().map(rebased).transpose();
    let mut domains: std::collections::HashMap<String, (String, String)> = store
        .list_domains(Some(&aid))?
        .into_iter()
        .map(|d| (d.name.clone(), (d.id, d.doc_root)))
        .collect();
    let wanted: Vec<Value> = list(&b["domains"])
        .into_iter()
        .filter(|d| !d["name"].as_str().is_some_and(|n| dropped.contains(n)))
        .collect();
    let primary = account.primary_domain.clone();
    let mut versions = BTreeSet::new();
    if let Some(p) = wanted.iter().find(|d| d["name"] == primary.as_str()) {
        let root = doc_root(p)?;
        let settings = php(&p["php"]);
        versions.insert(settings.version.clone());
        let (pid, _) = domains[&primary].clone();
        let invalid = || precondition(format!("the domain {primary} cannot be created here"));
        store.update_domain(
            &pid,
            &DomainPatch {
                doc_root: Some(root.clone()),
                suspended: p
                    .get("suspended")
                    .map(|v| serde_json::from_value(v.clone()))
                    .transpose()
                    .map_err(|_| invalid())?,
                expires_at: p
                    .get("expiresAt")
                    .map(|v| serde_json::from_value(v.clone()))
                    .transpose()
                    .map_err(|_| invalid())?,
                site_type: serde_json::from_value(p["siteType"].clone()).ok(),
                upstream: Some(p["upstream"].as_str().map(str::to_owned)),
                redirect: Some(serde_json::from_value(p["redirect"].clone()).ok().flatten()),
                php: Some(settings),
                wildcard: Some(p["wildcard"] == true),
                wildcard_doc_root: Some(wildcard_doc_root(p)?),
                index_files: Some(
                    serde_json::from_value(p["indexFiles"].clone())
                        .ok()
                        .flatten(),
                ),
                path_quota_mb: serde_json::from_value(p["pathQuotaMb"].clone()).ok(),
                proxy: Some(serde_json::from_value(p["proxy"].clone()).ok().flatten()),
                force_https: Some(p["forceHttps"].as_bool()),
                site: Some(serde_json::from_value(p["site"].clone()).ok().flatten()),
                ..DomainPatch::default()
            },
            &opts,
        )?;
        domains.insert(primary.clone(), (pid, root));
    }
    let others: Vec<Value> = wanted
        .into_iter()
        .filter(|d| d["name"] != primary.as_str())
        .collect();
    for d in crate::cpanel_imports::parents_first(others, &primary)? {
        let name = d["name"].as_str().unwrap_or_default().to_owned();
        let settings = php(&d["php"]);
        versions.insert(settings.version.clone());
        let mut raw: Map<String, Value> = d.as_object().cloned().unwrap_or_default();
        raw.remove("parent");
        raw.insert("accountId".into(), json!(aid));
        raw.insert(
            "parentId".into(),
            json!(
                d["parent"]
                    .as_str()
                    .and_then(|p| domains.get(p))
                    .map(|(id, _)| id)
            ),
        );
        raw.insert("docRoot".into(), json!(doc_root(&d)?));
        raw.insert("wildcardDocRoot".into(), json!(wildcard_doc_root(&d)?));
        raw.insert("php".into(), json!(settings));
        raw.insert("certificateId".into(), Value::Null);
        raw.entry("suspended").or_insert(json!(false));
        let new: NewDomain = serde_json::from_value(Value::Object(raw))
            .map_err(|_| precondition(format!("the domain {name} cannot be created here")))?;
        let created = store.create_domain(&new, &opts)?;
        domains.insert(name, (created.id, created.doc_root));
    }
    let free = crate::server_databases::assert_kept_name_free;
    let mut databases = std::collections::BTreeMap::new();
    for db in list(&b["databases"]) {
        let name = db["name"].as_str().unwrap_or_default();
        let renamed = rename_prefixed(name, source, &target, DB_NAME_MAX)?;
        free(held, "databases", &renamed)?;
        databases.insert(
            name.to_owned(),
            (
                renamed.clone(),
                store.keep_database(&aid, &renamed, &opts)?.id,
            ),
        );
    }
    let users = list(&b["databaseUsers"]);
    for u in &users {
        let name = u["name"].as_str().unwrap_or_default();
        let renamed = if name == source {
            target.clone()
        } else {
            rename_prefixed(name, source, &target, DB_USER_MAX)?
        };
        free(held, "users", &renamed)?;
        let created = store.keep_database_user(
            &NewDatabaseUser {
                account_id: aid.clone(),
                name: renamed,
                auth_string: u["authString"].as_str().unwrap_or_default().to_owned(),
                auth_plugin: u["authPlugin"].as_str().map(str::to_owned),
                initial_grant: None,
            },
            &opts,
        )?;
        let grants: Vec<DatabaseGrant> = list(&u["grants"])
            .iter()
            .filter_map(|g| {
                Some(DatabaseGrant {
                    database_id: databases.get(g["database"].as_str()?)?.1.clone(),
                    privileges: serde_json::from_value(g["privileges"].clone()).ok()?,
                })
            })
            .collect();
        if !grants.is_empty() {
            store.set_database_user_grants(&created.id, grants, &opts)?;
        }
    }
    let roles = list(&b["postgresqlUsers"]);
    for role in &roles {
        store.create_postgresql_user(
            &aid,
            &rename_prefixed(
                role["name"].as_str().unwrap_or_default(),
                source,
                &target,
                DB_USER_MAX,
            )?,
            role["authString"].as_str().unwrap_or_default(),
            &opts,
        )?;
    }
    let mut names_here: Vec<String> = databases.into_values().map(|(name, _)| name).collect();
    for db in list(&b["postgresqlDatabases"]) {
        let owner = rename_prefixed(
            db["owner"].as_str().unwrap_or_default(),
            source,
            &target,
            DB_USER_MAX,
        )?;
        let name = rename_prefixed(
            db["name"].as_str().unwrap_or_default(),
            source,
            &target,
            DB_NAME_MAX,
        )?;
        names_here.push(
            store
                .create_postgresql_database(&aid, &name, Some(&owner), &opts)?
                .name,
        );
    }
    names_here.sort();
    let mailboxes: Vec<Value> = list(&b["mailboxes"])
        .into_iter()
        .filter(|m| {
            m["login"]
                .as_str()
                .and_then(|l| l.split_once('@'))
                .is_some_and(|(_, d)| domains.contains_key(d))
        })
        .collect();
    let mut mailbox_ids = BTreeMap::new();
    let mut names_left = Vec::new();
    for m in &mailboxes {
        let name = m["ftpLogin"].as_str();
        // The account's own name goes with the account, unless that has another one here.
        let kept = name.filter(|n| *n != source || source == target);
        let (made, _) = crate::cpanel_imports::create_moved_login(
            store,
            NewServiceUser {
                id: None,
                account_id: aid.clone(),
                login: m["login"].as_str().unwrap_or_default().to_owned(),
                password_hash: m["passwordHash"].as_str().unwrap_or_default().to_owned(),
                services: serde_json::from_value(m["services"].clone())
                    .map_err(|_| precondition("a mailbox has unknown services"))?,
                mailbox_quota_mb: serde_json::from_value(m["mailboxQuotaMb"].clone())
                    .unwrap_or(xpanel_core::Limit::Unlimited),
                ftp_dir: m["ftpDir"].as_str().unwrap_or_default().to_owned(),
                webdisk_read_only: None,
                ftp_login: kept.map(str::to_owned),
            },
            &opts,
        )?;
        if let (Some(name), None) = (name, &made.ftp_login) {
            names_left.push(json!({ "name": name, "login": made.login }));
        }
        mailbox_ids.insert(made.login.to_ascii_lowercase(), made.id);
    }
    // Shares name the other mailboxes, so they come once all are here. A source of an earlier
    // version has neither shares nor device passwords.
    for m in mailboxes.iter().filter(|m| m["mailAccess"].is_object()) {
        let login = m["login"].as_str().unwrap_or_default().to_ascii_lowercase();
        let Some(id) = mailbox_ids.get(&login) else {
            continue;
        };
        let mut access: xpanel_state::MailAccess = serde_json::from_value(m["mailAccess"].clone())
            .map_err(|_| precondition("the access of a mailbox cannot be read here"))?;
        access.shares.retain(|s| mailbox_ids.contains_key(&s.with));
        if !access.is_empty() {
            store.change_mail_access(id, &opts, |held| {
                *held = access;
                Ok(())
            })?;
        }
    }
    // Forwarders, default addresses, filters, replies, lists and spam settings of what moved. A
    // source of an earlier version does not name them.
    let mut routing: MailRoutingState =
        serde_json::from_value::<Option<_>>(b["mailRouting"].clone())
            .map_err(|_| precondition("the source mail routing cannot be read here"))?
            .unwrap_or_default();
    let mailbox_of = |record: &Value| {
        let mailbox = record["mailbox"].as_str().unwrap_or_default();
        mailbox_ids.get(&mailbox.to_ascii_lowercase())
    };
    keep_mail(&mut routing, |record, domain| {
        domain.is_none_or(|d| domains.contains_key(d))
            && (record.get("ownerAuthority").is_none() || mailbox_of(record).is_some())
    })?;
    let mut mail_rules = 0;
    for record in routing.lists_mut().flatten() {
        if record.get("ownerAuthority").is_some() {
            // The reply and the spam preferences of a mailbox belong to the mailbox made here.
            record["ownerAuthority"] =
                json!({ "accountId": aid, "serviceUserId": mailbox_of(record) });
        }
        if record.get("accountId").is_some() {
            record["accountId"] = json!(aid);
        }
        mail_rules += 1;
    }
    if mail_rules > 0 {
        let ctx = crate::mail_routing::context(store)?;
        store.update_mail_routing(&opts, |here| {
            let before = here.clone();
            here.append(routing);
            xpanel_os::mail_routing::check_change(
                &ctx,
                &crate::mail_routing::records(&before),
                &crate::mail_routing::records(here),
            )
        })?;
    }
    // The zone import of the cPanel path: this server's name servers at the apex, A records that
    // named the source address name the account's address here.
    let shaped = json!({
        "account": { "sourceIps": [b["account"]["ipv4"]] },
        "dnsZones": list(&b["zones"]).iter().filter(|_| primary_host.is_none()).map(|z| json!({ "zone": z["name"], "records": z["records"] })).collect::<Vec<_>>(),
    });
    let (zones, skipped) = crate::cpanel_imports::import_zones(store, account, &shaped, &domains)?;
    // Both servers hold the same record types: a record this one refuses stops the move.
    if let Some(r) = skipped.first() {
        return Err(XpanelError::new(
            ErrorCode::PreconditionFailed,
            format!(
                "the {} record {} of {} is refused here: {}",
                r["type"].as_str().unwrap_or_default(),
                r["name"].as_str().unwrap_or_default(),
                r["zone"].as_str().unwrap_or_default(),
                r["reason"].as_str().unwrap_or_default()
            ),
        ));
    }
    let cron = list(&b["cron"]);
    // Until the switch the source runs them; a task running on both servers does its work twice.
    let mut waiting = Vec::new();
    for job in &cron {
        let command = job["command"]
            .as_str()
            .unwrap_or_default()
            .replace(&format!("{source_home}/"), &format!("{home}/"));
        let enabled = job["enabled"] == true;
        let saved = store.create_cron_job(
            &aid,
            job["schedule"].as_str().unwrap_or_default(),
            &command,
            job["comment"].as_str().unwrap_or_default(),
            enabled && !live,
            job["maxRuntimeSec"]
                .as_u64()
                .and_then(|s| u32::try_from(s).ok()),
            &opts,
        )?;
        if enabled && live {
            waiting.push(json!({ "id": saved.id, "source": job["id"] }));
        }
    }
    let mut names: Vec<&String> = domains.keys().collect();
    names.sort();
    Ok(json!({
        "domains": names,
        "droppedDomains": dropped,
        "databases": names_here,
        "databaseUsers": users.len() + roles.len(),
        "mailboxes": mailboxes.iter().filter(|m| m["services"]["email"] == true).count(),
        "mailRules": mail_rules,
        "zones": zones,
        "cronJobs": cron.len(),
        "cronWaiting": waiting,
        "ftpNamesLeft": names_left,
        "php": versions,
    }))
}

// ---- Destination: the run ---------------------------------------------------------------------

fn api(e: XpanelError) -> ApiError {
    ApiError::from_xpanel(e)
}

fn only_keys(body: &Value, keys: &[&str]) -> Result<()> {
    match body
        .as_object()
        .and_then(|o| o.keys().find(|k| !keys.contains(&k.as_str())))
    {
        Some(k) => Err(fail(
            ErrorCode::Validation,
            format!(
                "unsupported field {}",
                k.chars().take(40).collect::<String>()
            ),
        )),
        None => Ok(()),
    }
}

/// Changes session `id` under the session lock and returns it as the page reads it.
fn change(
    store: &StateStore,
    id: &str,
    step: impl FnOnce(&mut Session) -> Result<()>,
) -> Result<Value> {
    let _guard = sessions::lock()?;
    let mut all = sessions::read_all(store)?;
    let s = all
        .iter_mut()
        .find(|s| s.id == id)
        .ok_or_else(|| fail(ErrorCode::NotFound, "transfer session not found"))?;
    step(s)?;
    s.updated_at = crate::session::now_iso_utc();
    let out = sessions::project(s);
    sessions::write_all(store, &all)?;
    Ok(out)
}

fn log(s: &mut Session, event: &str, detail: impl Into<String>) {
    s.log.push(sessions::LogEntry {
        at: crate::session::now_iso_utc(),
        event: event.to_owned(),
        detail: detail.into(),
    });
}

/// `run`: a current reviewed transfer starts in the background; 202 with the applying session and
/// the run's job. `retry` runs a failed or stopped transfer again for the accounts it did not
/// move; the moved ones stay as they are.
pub(crate) async fn start(
    state: &AppState,
    caller: &CallerContext,
    id: &str,
    body: &Value,
) -> std::result::Result<Value, ApiError> {
    only_keys(body, &["expectedRevision", "action", "digest"]).map_err(api)?;
    let expected = sessions::expected_revision(body).map_err(api)?.to_owned();
    let local = sessions::local_inventory(&state.store).map_err(api)?;
    let retry = body["action"] == "retry";
    // The pre-flight runs again at the start: a problem found since the review stops the run.
    let session = sessions::get(&state.store, id).map_err(api)?;
    if retry && sessions::requires_recovery(&session) {
        return Err(api(fail(ErrorCode::Conflict, sessions::LIVE_REVIEW)));
    }
    let preflight = crate::transfer_preflight::check(state, caller, &session).await;
    if let Some(first) = preflight["blocking"].as_array().and_then(|b| b.first()) {
        return Err(api(precondition(format!(
            "the pre-flight found a blocking problem: {}",
            first["message"].as_str().unwrap_or_default()
        ))));
    }
    let store = state.store.clone();
    let mut claimed = false;
    let mut opened = None;
    let mut out = change(&store, id, |s| {
        if sessions::revision(s) != expected {
            return Err(fail(
                ErrorCode::Conflict,
                "transfer session changed; read it again",
            ));
        }
        let review = sessions::build_review(s);
        let digest = sessions::review_digest(&review);
        if retry
            && (!matches!(s.state.as_str(), "failed" | "cancelled")
                || !s.progress.values().any(|p| p.phase != "done"))
        {
            return Err(fail(
                ErrorCode::Conflict,
                "only a failed or stopped transfer with accounts left to move can be retried",
            ));
        }
        if (!retry && s.state != "reviewed")
            || s.review_digest.as_deref() != Some(digest.as_str())
            || body["digest"].as_str() != Some(digest.as_str())
        {
            return Err(fail(
                ErrorCode::Conflict,
                "a current reviewed transfer is required",
            ));
        }
        // A retry runs after accounts were moved here, so the inventory reviewed has changed.
        if !retry && s.local.as_ref() != Some(&local) {
            return Err(fail(
                ErrorCode::Conflict,
                "local inventory changed; select and review again",
            ));
        }
        if sessions::sealed_token(&store, &s.auth.token_id)?.is_none() {
            return Err(precondition(
                "the stored source credential no longer exists",
            ));
        }
        claimed = set_running(id, true);
        if !claimed {
            return Err(fail(
                ErrorCode::Conflict,
                "another transfer is running; wait for it to finish",
            ));
        }
        let done: BTreeSet<String> = s
            .progress
            .iter()
            .filter(|(_, p)| retry && p.phase == "done")
            .map(|(k, _)| k.clone())
            .collect();
        s.state = "applying".to_owned();
        s.error = None;
        s.stop_requested_at = None;
        // A live copy that may have served traffic can never become a retry's leftover.
        for (k, r) in std::mem::take(&mut s.results) {
            if done.contains(&k) {
                s.results.insert(k, r);
            } else if let Some(left) = r["createdAccountId"]
                .as_str()
                .filter(|_| r["rolledBack"] != true)
            {
                s.results.insert(k, json!({ "leftoverAccountId": left }));
            }
        }
        for a in &review.accounts {
            if !done.contains(&a.source) {
                let history = s
                    .progress
                    .remove(&a.source)
                    .map(|p| p.history)
                    .unwrap_or_default();
                s.progress.insert(
                    a.source.clone(),
                    Progress {
                        target_username: a.target.clone(),
                        phase: "pending".to_owned(),
                        history,
                        ..Progress::default()
                    },
                );
            }
        }
        let db = state.db.as_deref().ok_or_else(|| {
            XpanelError::new(
                ErrorCode::ServiceUnavailable,
                "operational database is unavailable",
            )
        })?;
        let job = open_job(db, caller.username(), s)?;
        s.job = Some(job.clone());
        opened = Some(job);
        log(s, if retry { "retry" } else { "confirm" }, digest);
        Ok(())
    })
    .map_err(|e| {
        // The run slot was taken but the session was not saved: nothing starts.
        if claimed {
            set_running(id, false);
        }
        if let (Some(db), Some(job)) = (state.db.as_deref(), &opened) {
            let _ = end_job(db, job, None, Outcome::Failed, Some(&e.message), &[]);
        }
        api(e)
    })?;
    out["job"] = json!({ "id": opened });
    let accounts = out["summary"]["readyCount"].clone();
    audit(
        state.clone(),
        caller.clone(),
        format!("transfer.run.{}", if retry { "retried" } else { "started" }),
        format!("transfer:{id}"),
        json!({ "session": id, "accounts": accounts }),
        true,
    )
    .await;
    progressed(state, caller, id);
    let (state, caller, id) = (state.clone(), caller.clone(), id.to_owned());
    tokio::spawn(async move {
        run(&state, &caller, &id).await;
        set_running(&id, false);
    });
    Ok(out)
}

/// Goes on with a run that an API restart interrupted: the moved accounts stay, and what the
/// interrupted account left is removed before it moves again.
pub(crate) async fn resume_interrupted(state: AppState) {
    let store = &state.store;
    let Ok(ids) = sessions::settle_interrupted(store) else {
        return;
    };
    if let Some(db) = state.db.as_deref() {
        settle_jobs(db, store);
    }
    for id in ids {
        let Ok(session) = sessions::get(store, &id) else {
            continue;
        };
        // Its sites are closed at the source, whoever started the move.
        if sessions::requires_recovery(&session) {
            tokio::spawn(reopen_at_source(state.clone(), session));
            continue;
        }
        if !sessions::resumable(&session) {
            continue;
        }
        let Some(caller) = crate::token_access::root_caller(&state, &session.actor).await else {
            continue;
        };
        let digest = session.review_digest.clone();
        let logged = change(store, &id, |s| {
            log(s, "resume", "after a restart");
            Ok(())
        });
        let Ok(view) = logged else { continue };
        let body =
            json!({ "action": "retry", "digest": digest, "expectedRevision": view["revision"] });
        // The host agent and the network may come up after this process.
        for _ in 0..RESUME_TRIES {
            match start(&state, &caller, &id, &body).await {
                Err(e) if e.status == axum::http::StatusCode::SERVICE_UNAVAILABLE => {
                    tokio::time::sleep(std::time::Duration::from_secs(6)).await;
                }
                Err(e) => {
                    tracing::warn!(session = %id, "the interrupted transfer did not go on: {}", e.message);
                    break;
                }
                Ok(_) => break,
            }
        }
    }
}

const RESUME_TRIES: usize = 10;

/// The sites of an account whose move a restart ended before its switch stay closed at the source
/// until it hears so: this asks as a failure of the run itself does.
async fn reopen_at_source(state: AppState, session: sessions::Session) {
    let Ok(node) = crate::live_transfer::source_node(&state.store, &session.auth.url) else {
        return;
    };
    for source in sessions::stopped_before_switch(&session) {
        if crate::live_transfer::take_back(&state, &node, source, &session.id)
            .await
            .is_none()
        {
            continue;
        }
        let _ = change(&state.store, &session.id, |s| {
            sessions::returned(s, source);
            log(s, "returned", format!("The source opened {source} again"));
            Ok(())
        });
    }
}

/// `stop`: the running transfer ends after its current account.
pub(crate) async fn stop(
    state: &AppState,
    caller: &CallerContext,
    id: &str,
    body: &Value,
) -> std::result::Result<Value, ApiError> {
    only_keys(body, &["expectedRevision", "action"]).map_err(api)?;
    let expected = sessions::expected_revision(body).map_err(api)?;
    request_stop(state, caller, id, Some(expected)).await
}

/// Asks the running transfer `id` to end after its current account; `expected` is the revision
/// the page read, and a stop of the run's job has none.
async fn request_stop(
    state: &AppState,
    caller: &CallerContext,
    id: &str,
    expected: Option<&str>,
) -> std::result::Result<Value, ApiError> {
    let out = change(&state.store, id, |s| {
        if expected.is_some_and(|e| sessions::revision(s) != e) {
            return Err(fail(
                ErrorCode::Conflict,
                "transfer session changed; read it again",
            ));
        }
        if s.state != "applying" {
            return Err(fail(
                ErrorCode::Conflict,
                "only a running transfer can be stopped",
            ));
        }
        s.stop_requested_at = Some(crate::session::now_iso_utc());
        log(s, "stop", "requested");
        Ok(())
    })
    .map_err(api)?;
    audit(
        state.clone(),
        caller.clone(),
        "transfer.run.stop_requested".to_owned(),
        format!("transfer:{id}"),
        json!({ "session": id }),
        true,
    )
    .await;
    progressed(state, caller, id);
    Ok(out)
}

/// Claim or finish a reviewed revert under the session lock. A second confirmation
/// cannot reach the source while the first one has an unresolved outcome.
pub(crate) fn save_result(
    store: &StateStore,
    id: &str,
    account: &str,
    expected: &Value,
    result: Value,
) -> Result<Value> {
    change(store, id, |s| {
        if s.state == "applying" || is_running(id) || s.results.get(account) != Some(expected) {
            return Err(fail(
                ErrorCode::Conflict,
                "transfer session changed; read it again",
            ));
        }
        let event = if result["recoveryRequired"] == true {
            "revert-requested"
        } else {
            "revert"
        };
        s.results.insert(account.to_owned(), result);
        log(s, event, account);
        Ok(())
    })
}

pub(crate) struct Source {
    pub(crate) url: String,
    pub(crate) token: String,
    pub(crate) tls: Option<String>,
    pub(crate) hostname: String,
}

pub(crate) async fn source_call(
    state: &AppState,
    caller: &CallerContext,
    src: &Source,
    method: &str,
    path: &str,
    payload: Option<&Value>,
) -> std::result::Result<(u64, Value), ApiError> {
    let mut call = json!({ "url": src.url, "token": src.token, "tlsFingerprint": src.tls, "method": method, "path": path });
    if let Some(p) = payload {
        call["payload"] = p.clone();
    }
    let reply = state
        .forward_agent_json(
            Some(caller),
            Method::POST,
            "/transfers/source-call",
            Some(call),
        )
        .await?;
    let status = reply["status"].as_u64().unwrap_or(0);
    let json_type = reply["contentType"]
        .as_str()
        .and_then(|t| t.split(';').next())
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("application/json"));
    if !matches!(status, 200 | 202) || !json_type {
        return Err(api(precondition(format!(
            "the source refused the package request ({status})"
        ))));
    }
    let body = serde_json::from_str(reply["body"].as_str().unwrap_or_default())
        .map_err(|_| api(precondition("the source reply was not JSON")))?;
    Ok((status, body))
}

/// Starts a host task and waits for its outcome; a failed or interrupted task fails with its own message.
pub(crate) async fn host_task(
    state: &AppState,
    caller: &CallerContext,
    body: Value,
) -> std::result::Result<(String, Value), ApiError> {
    host_task_watched(state, caller, body, |_| {}).await
}

/// [`host_task`], handing each read of the running task to `watch`.
async fn host_task_watched(
    state: &AppState,
    caller: &CallerContext,
    body: Value,
    mut watch: impl FnMut(&Value),
) -> std::result::Result<(String, Value), ApiError> {
    let started = state
        .forward_agent_json(Some(caller), Method::POST, "/transfers/tasks", Some(body))
        .await?;
    let id = started["task"]["id"]
        .as_str()
        .ok_or_else(|| api(precondition("the host did not return a task")))?
        .to_owned();
    loop {
        let read = state
            .forward_agent_json(
                Some(caller),
                Method::GET,
                &format!("/transfers/tasks/{id}"),
                None,
            )
            .await?;
        let task = &read["task"];
        match task["state"].as_str() {
            Some("succeeded") => return Ok((id, task["result"].clone())),
            Some("failed" | "interrupted") => {
                return Err(api(precondition(
                    task["error"]
                        .as_str()
                        .unwrap_or("the host task failed")
                        .to_owned(),
                )));
            }
            // The host ends a step that stands still; a large home may take many hours.
            _ => {
                watch(task);
                tokio::time::sleep(POLL).await;
            }
        }
    }
}

/// What became of one wanted PHP version, or of the extensions a version had at the source: the line
/// for the caller's log, and why something this system could have is still missing.
pub(crate) struct PhpInstall {
    /// The review's code for it: [`PHP_VERSION`] or [`PHP_EXTENSIONS`].
    pub(crate) code: &'static str,
    /// `None` where the host could not be read, which holds for every version.
    pub(crate) version: Option<String>,
    pub(crate) line: String,
    pub(crate) missing: Option<String>,
}

/// Applies a change of the Software, PHP page.
const PHP_APPLY: &str = "/host/php/manage/apply";
pub(crate) const PHP_VERSION: &str = "php-version-installable";
pub(crate) const PHP_EXTENSIONS: &str = "php-extensions-lacking";

/// One install of an import at a time: accounts moved side by side want the same programs.
pub(crate) static INSTALLING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Asks the host at `path` for a change and waits for its job, which joins the log of the import
/// record `import`.
pub(crate) async fn host_job(
    state: &AppState,
    caller: &CallerContext,
    path: &str,
    change: &Value,
    import: Option<&str>,
) -> std::result::Result<(), ApiError> {
    let started = state
        .forward_agent_json(Some(caller), Method::POST, path, Some(change.clone()))
        .await?;
    let id = started["job"]["id"]
        .as_str()
        .ok_or_else(|| api(precondition("the host did not return an install job")))?
        .to_owned();
    if let Some(import) = import {
        crate::cpanel_imports::add_job(state, import, json!(id)).await;
    }
    let deadline = tokio::time::Instant::now() + INSTALL_TIMEOUT;
    loop {
        let read = state
            .db_op(Some(caller), "jobs.get", json!({ "id": id }))
            .await?;
        match read["job"]["status"].as_str() {
            Some("succeeded") => return Ok(()),
            Some("failed" | "cancelled") => {
                return Err(api(precondition(format!("install job {id} failed"))));
            }
            _ if tokio::time::Instant::now() > deadline => {
                return Err(api(precondition(format!(
                    "install job {id} did not finish in time"
                ))));
            }
            _ => tokio::time::sleep(POLL).await,
        }
    }
}

/// Installs each wanted PHP version this host lacks and this system builds, through the change
/// the Software, PHP page applies, and then the extensions each version had at the source
/// (`plan.phpExtensions` of an import) for the version its sites run on here. It returns one outcome
/// per version it did not find installed and per version whose extensions are not all here. No
/// outcome is an error: a site whose version did not arrive runs on the nearest installed one, and
/// the line says so. The install jobs join the log of the import record `import`.
pub(crate) async fn install_php_versions(
    state: &AppState,
    caller: &CallerContext,
    wanted: &BTreeSet<String>,
    extensions: &Value,
    import: Option<&str>,
) -> Vec<PhpInstall> {
    let _turn = INSTALLING.lock().await;
    let mut lines = Vec::new();
    // Read again for each change: an install changes the revision the next one is bound to.
    let observe = || async {
        state
            .forward_agent_json(Some(caller), Method::GET, "/host/php/manage", None)
            .await
            .unwrap_or(Value::Null)
    };
    for version in wanted {
        let observed = observe().await;
        if observed["state"] != "read" {
            lines.push(PhpInstall {
                code: PHP_VERSION,
                version: None,
                line: "the installed PHP versions could not be read, so none was installed; each site runs on the nearest installed version".to_owned(),
                missing: Some("the installed PHP versions could not be read".to_owned()),
            });
            break;
        }
        if crate::server_php::fpm_installed(&observed, version) {
            continue;
        }
        let on = crate::server_php::runs_on(&observed, version);
        if !crate::server_php::installable(&observed, version) {
            lines.push(PhpInstall {
                code: PHP_VERSION,
                version: Some(version.clone()),
                line: match on {
                    Some(on) => format!(
                        "PHP {version} is not built for this system; its sites run on PHP {on}"
                    ),
                    None => format!(
                        "PHP {version} is not built for this system and no PHP-FPM is installed here for its sites"
                    ),
                },
                missing: None,
            });
            continue;
        }
        let change = json!({
            "expectedRevision": observed["revision"],
            "version": version,
            "operation": "install-version",
        });
        let installed = host_job(state, caller, PHP_APPLY, &change, import).await;
        lines.push(match (installed, on) {
            (Ok(()), _) => PhpInstall {
                code: PHP_VERSION,
                version: Some(version.clone()),
                line: format!("PHP {version} was installed for the sites that use it"),
                missing: None,
            },
            (Err(e), on) => {
                let why: String = e.message.chars().take(200).collect();
                PhpInstall {
                    code: PHP_VERSION,
                    version: Some(version.clone()),
                    line: match on {
                        Some(on) => format!(
                            "PHP {version} could not be installed ({why}); its sites run on PHP {on}"
                        ),
                        None => format!(
                            "PHP {version} could not be installed ({why}) and no PHP-FPM is installed here for its sites"
                        ),
                    },
                    missing: Some(format!("PHP {version} could not be installed ({why})")),
                }
            }
        });
    }
    // ionCube's loader comes from its maker's own address, so it goes alone: when that does not
    // answer, the other extensions are still installed.
    let lots = extensions.as_object().into_iter().flatten();
    let lots = lots.flat_map(|(version, modules)| {
        let modules = modules.as_array().into_iter().flatten().cloned();
        let (loader, others): (Vec<_>, Vec<_>) =
            modules.partition(|m| *m == xpanel_os::validate::IONCUBE_LOADER);
        [others, loader].map(|lot| (version, lot))
    });
    for (version, modules) in lots.filter(|(_, lot)| !lot.is_empty()) {
        let modules = &json!(modules);
        let observed = observe().await;
        let Some(on) = crate::server_php::runs_on(&observed, version) else {
            continue; // the version's own line says that no PHP is here or was read
        };
        let change = json!({
            "expectedRevision": observed["revision"],
            "version": on,
            "operation": "install-extensions",
            "extensions": modules,
        });
        let preview = state
            .forward_agent_json(
                Some(caller),
                Method::POST,
                "/host/php/manage/preview",
                Some(change.clone()),
            )
            .await
            .map(|answer| answer["preview"].clone())
            .map_err(|e| e.message);
        let done = match &preview {
            Ok(view) if view["state"] == "ready" => {
                host_job(state, caller, PHP_APPLY, &change, import)
                    .await
                    .map_err(|e| e.message)
            }
            Ok(view) if view["reason"] == "nothing-to-do" => Ok(()),
            Ok(view) => Err(view["reason"].as_str().unwrap_or_default().to_owned()),
            Err(why) => Err(why.clone()),
        };
        let names = |list: &Value| {
            let names = list.as_array().into_iter().flatten();
            names
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        };
        let lacking = preview.map(|v| names(&v["missing"])).unwrap_or_default();
        let line = match done {
            Ok(()) if lacking.is_empty() => continue,
            Ok(()) => format!(
                "PHP {version} of the old server has the extensions {lacking}, and no package source of this server offers them for PHP {on}: a page that needs one of them fails here"
            ),
            Err(why) => format!(
                "PHP {version} of the old server has extensions that could not be installed here for PHP {on} ({}): {}",
                why.chars().take(200).collect::<String>(),
                names(modules)
            ),
        };
        lines.push(PhpInstall {
            code: PHP_EXTENSIONS,
            version: Some(version.clone()),
            line: line.clone(),
            missing: Some(line),
        });
    }
    lines
}

pub(crate) fn package_path(username: &str, id: Option<&str>) -> String {
    let base = format!("/api/transfers/source/accounts/{username}/package");
    id.map_or(base.clone(), |id| format!("{base}/{id}"))
}

/// Starts a package on the source (its id goes to `started` at once, for the cleanup) and waits
/// for its signed manifest. A live transfer asks for a live package, and for its final one, what
/// changed since the first (`base`).
pub(crate) async fn package_on_source(
    state: &AppState,
    caller: &CallerContext,
    src: &Source,
    username: &str,
    request: Option<&Value>,
    started: &mut Option<String>,
) -> std::result::Result<Value, ApiError> {
    let (_, reply) = source_call(
        state,
        caller,
        src,
        "POST",
        &package_path(username, None),
        request,
    )
    .await?;
    let id = reply["package"]
        .as_str()
        .filter(|p| uuid::Uuid::parse_str(p).is_ok_and(|u| u.hyphenated().to_string() == *p))
        .ok_or_else(|| api(precondition("the source did not start a package")))?
        .to_owned();
    *started = Some(id.clone());
    let deadline = tokio::time::Instant::now() + PACKAGE_TIMEOUT;
    loop {
        let (_, polled) = source_call(
            state,
            caller,
            src,
            "GET",
            &package_path(username, Some(&id)),
            None,
        )
        .await?;
        match polled["state"].as_str() {
            Some("ready") => {
                return verify_manifest(&polled, &src.token, &src.hostname, username, &id)
                    .map_err(api);
            }
            Some("failed") => {
                return Err(api(precondition(format!(
                    "the source could not package the account: {}",
                    polled["error"]
                        .as_str()
                        .unwrap_or_default()
                        .chars()
                        .take(200)
                        .collect::<String>()
                ))));
            }
            _ if tokio::time::Instant::now() > deadline => {
                return Err(api(precondition(
                    "the source did not finish packaging in time",
                )));
            }
            _ => tokio::time::sleep(POLL).await,
        }
    }
}

/// Saves one account's phase and tells every open page, so a run is followed as it moves.
async fn set_phase(
    state: &AppState,
    caller: &CallerContext,
    id: &str,
    source: &str,
    phase: &str,
    error: Option<String>,
    result: Option<Value>,
) -> Result<()> {
    change(&state.store, id, |s| {
        let live = s.live;
        let p = s.progress.get_mut(source).ok_or_else(|| {
            fail(
                ErrorCode::NotFound,
                "the account is not part of this transfer",
            )
        })?;
        p.enter(phase, error.clone(), live);
        if let Some(r) = result {
            s.results.insert(source.to_owned(), r);
        }
        log(s, "progress", format!("{source} {phase}"));
        Ok(())
    })?;
    progressed(state, caller, id);
    if matches!(phase, "done" | "failed") {
        let target = format!("transfer:{id}:{source}");
        let detail = json!({ "session": id, "account": source, "error": error });
        audit(
            state.clone(),
            caller.clone(),
            format!("transfer.account.{phase}"),
            target,
            detail,
            phase == "done",
        )
        .await;
    }
    Ok(())
}

pub(crate) async fn audit(
    state: AppState,
    caller: CallerContext,
    action: String,
    target: String,
    detail: Value,
    ok: bool,
) {
    let _ = state
        .emit_audit(
            xpanel_db::NewAuditEntry {
                actor: caller.username().to_owned(),
                action,
                target,
                detail: detail
                    .as_object()
                    .map(|o| o.clone().into_iter().collect())
                    .unwrap_or_default(),
                outcome: if ok {
                    xpanel_core::AuditOutcome::Ok
                } else {
                    xpanel_core::AuditOutcome::Failed
                },
                principal_id: Some(caller.principal_id().to_owned()),
                ip: caller.ip.clone(),
            },
            None,
        )
        .await;
}

/// The host of the source's panel address, asked directly when a moved site is compared.
fn source_host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let authority = rest.split('/').next().unwrap_or_default();
    match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default().to_owned(),
        None => authority.split(':').next().unwrap_or_default().to_owned(),
    }
}

/// Accounts in flight at once in one run.
const PIPELINE_DEPTH: usize = 2;

async fn run(state: &AppState, caller: &CallerContext, id: &str) {
    let store = &state.store;
    let outcome: std::result::Result<(), ApiError> = async {
        let session = sessions::get(store, id).map_err(api)?;
        let sealed = sessions::sealed_token(store, &session.auth.token_id)
            .map_err(api)?
            .ok_or_else(|| {
                api(precondition(
                    "the stored source credential no longer exists",
                ))
            })?;
        let src = Source {
            url: session.auth.url.clone(),
            token: crate::session::unseal_transfer_token(&sealed, state.server_secret())?,
            tls: session.auth.tls_fingerprint.clone(),
            hostname: session
                .source
                .as_ref()
                .map(|s| s.hostname.clone())
                .ok_or_else(|| api(precondition("the transfer source is not connected")))?,
        };
        let review = sessions::build_review(&session);
        // The PHP versions the accounts still to move use arrive before the first account.
        let wanted: BTreeSet<String> = session
            .inventory
            .iter()
            .flat_map(|i| &i.accounts)
            .filter(|a| {
                review.accounts.iter().any(|r| r.source == a.username)
                    && session
                        .progress
                        .get(&a.username)
                        .is_none_or(|p| p.phase != "done")
            })
            .flat_map(|a| a.php_versions.iter().cloned())
            .collect();
        for outcome in install_php_versions(state, caller, &wanted, &Value::Null, None).await {
            let _ = change(store, id, |s| {
                log(s, "php", outcome.line);
                Ok(())
            });
        }
        // Two accounts at a time: the next one is packaged and copied while one is built here.
        // Building, restoring and cutting over stay one at a time, behind `build`.
        let build = tokio::sync::Mutex::new(());
        let stopped = std::sync::atomic::AtomicBool::new(false);
        futures::StreamExt::for_each_concurrent(
            futures::stream::iter(&review.accounts),
            PIPELINE_DEPTH,
            |account| {
                let (src, review, build, stopped) = (&src, &review, &build, &stopped);
                async move {
                    let Ok(now) = sessions::get(store, id) else {
                        return;
                    };
                    if now.stop_requested_at.is_some()
                        || stopped.load(std::sync::atomic::Ordering::Relaxed)
                    {
                        stopped.store(true, std::sync::atomic::Ordering::Relaxed);
                        return;
                    }
                    if now
                        .progress
                        .get(&account.source)
                        .is_some_and(|p| p.phase == "done")
                    {
                        return;
                    }
                    run_account(state, caller, id, src, review, account, build).await;
                }
            },
        )
        .await;
        Ok(())
    }
    .await;
    let _ = change(store, id, |s| {
        // A failed terminal write must not turn a partially recorded run into a success.
        sessions::fail_unfinished(s);
        let failed = s
            .progress
            .values()
            .filter(|p| {
                p.phase == "failed" || (p.phase == "pending" && s.stop_requested_at.is_none())
            })
            .count();
        match &outcome {
            _ if sessions::requires_recovery(s) => {
                s.state = "failed".to_owned();
                s.error = Some(sessions::review_text(s).to_owned());
            }
            Ok(()) if failed > 0 => {
                s.state = "failed".to_owned();
                s.error = Some(format!(
                    "{failed} of {} accounts were not moved; each one names why",
                    s.progress.len()
                ));
            }
            Ok(()) if s.stop_requested_at.is_some() => s.state = "cancelled".to_owned(),
            Ok(()) => s.state = "completed".to_owned(),
            Err(e) => {
                s.state = "failed".to_owned();
                s.error = Some(e.message.chars().take(300).collect());
            }
        }
        let state = s.state.clone();
        log(s, &state, "run finished");
        Ok(())
    });
    if let Ok(s) = sessions::get(store, id) {
        let moved = s.progress.values().filter(|p| p.phase == "done").count();
        audit(
            state.clone(),
            caller.clone(),
            "transfer.run.finished".to_owned(),
            format!("transfer:{id}"),
            json!({ "session": id, "state": s.state, "moved": moved, "accounts": s.progress.len() }),
            s.state == "completed",
        )
        .await;
        if let Some(db) = state.db.as_deref()
            && let Err(e) = finish_run_job(db, &s)
        {
            tracing::warn!(session = %id, "the transfer's job was not ended: {}", e.message);
        }
    }
    state.publish_state_change(caller, "transfers.sessions.progress", &[]);
}

fn require_applied(outcome: &Value) -> Result<()> {
    if matches!(outcome["status"].as_str(), Some("applied" | "noop"))
        && outcome["verificationRequired"] != true
        && outcome["rolledBack"] != true
    {
        return Ok(());
    }
    Err(precondition(
        "the destination did not confirm the final transfer configuration",
    ))
}

fn require_verified(checks: &Value) -> Result<()> {
    let coverage = &checks["webCoverage"];
    if checks["state"] == "passed"
        && coverage["total"].as_u64().is_some_and(|n| n > 0)
        && coverage["probed"] == coverage["total"]
        && coverage["passed"] == coverage["total"]
        && checks["checks"]
            .as_array()
            .is_some_and(|items| !items.is_empty() && items.iter().all(|c| c["state"] == "passed"))
    {
        return Ok(());
    }
    let reasons: Vec<_> = checks["checks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["state"] != "passed")
        .filter_map(|c| c["detail"].as_str())
        .collect();
    Err(precondition(format!(
        "the checks after the copy failed, so the source was not switched over: {}",
        reasons.join("; ")
    )))
}

/// One account: package, verify, copy, build here, restore; a live transfer then freezes the
/// source, copies what changed since and cuts it over. The destination can receive writes as
/// soon as cutover is requested, even if the request times out. Never discard such a copy.
#[allow(clippy::too_many_arguments)]
async fn run_account(
    state: &AppState,
    caller: &CallerContext,
    id: &str,
    src: &Source,
    review: &sessions::Review,
    account: &ReviewAccount,
    build: &tokio::sync::Mutex<()>,
) {
    let store = &state.store;
    let source = account.source.as_str();
    let mut turn = None;
    let mut packages: [Option<String>; 2] = [None, None];
    let mut fetches: Vec<String> = Vec::new();
    let mut created: Option<xpanel_state::StoredAccount> = None;
    let mut frozen: Option<Value> = None;
    let mut cutover_requested = false;
    let steps: std::result::Result<Value, ApiError> = async {
        if let Some(existing) = store.get_account(&account.target).map_err(api)? {
            turn = Some(build.lock().await);
            let left = sessions::get(store, id).map_err(api)?.results.get(source).and_then(|r| r["leftoverAccountId"].as_str().map(str::to_owned));
            if left.as_deref() != Some(existing.id.as_str()) {
                return Err(api(precondition(format!(
                    "this server already has an account named {}; nothing was changed",
                    account.target
                ))));
            }
            // What an interrupted move left of this account goes before it is moved again.
            crate::routes::xwhm::take_back_account(
                state,
                caller,
                &Account::from(&existing),
                json!({}),
            )
            .await
            .map_err(|_| {
                api(precondition(format!(
                    "what the stopped move left of {} could not be removed; review it before retrying",
                    account.target
                )))
            })?;
        }
        let node = match review.live {
            true => Some(crate::live_transfer::source_node(store, &src.url).map_err(api)?),
            false => None,
        };
        set_phase(state, caller, id, source, "exporting", None, None).await.map_err(api)?;
        let live = json!({ "live": true });
        let manifest = package_on_source(
            state,
            caller,
            src,
            source,
            review.live.then_some(&live),
            &mut packages[0],
        )
        .await?;
        let pid = manifest["package"].as_str().unwrap_or_default().to_owned();
        let bytes: u64 = manifest["artifacts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| a["bytes"].as_u64())
            .sum();
        let _ = change(&state.store, id, |s| {
            if let Some(p) = s.progress.get_mut(source) {
                p.bytes = Some(bytes);
            }
            Ok(())
        });
        set_phase(state, caller, id, source, "copying", None, None).await.map_err(api)?;
        let fid = fetch_package(state, caller, id, src, account, &manifest, &mut fetches).await?;
        if turn.is_none() {
            turn = Some(build.lock().await);
        }
        set_phase(state, caller, id, source, "importing", None, None).await.map_err(api)?;
        let create_plan = review.plans.iter().any(|p| p.target == account.plan && p.action != "map");
        let imported = state
            .store_mutate(
                caller,
                "transfers.accounts.import",
                json!({ "source": source, "target": account.target, "plan": account.plan, "createPlan": create_plan,
                        "dedicatedIpv4": account.dedicated_ipv4,
                        "droppedDomains": account.dropped_domains, "live": review.live, "bundle": manifest["bundle"] }),
            )
            .await;
        // A refused host apply may leave the saved account behind: it is this run's to remove.
        created = store.get_account(&account.target).map_err(api)?;
        let imported = imported?;
        if let Some(acc) = &created {
            set_phase(state, caller, id, source, "reconciling", None, Some(json!({ "createdAccountId": acc.id }))).await.map_err(api)?;
        }
        let map: Vec<Value> = ["databases", "postgresqlDatabases"]
            .iter()
            .flat_map(|engine| list(&manifest["bundle"][*engine]))
            .filter_map(|d| d["name"].as_str().map(str::to_owned))
            .map(|n| {
                rename_prefixed(&n, source, &account.target, DB_NAME_MAX)
                    .map(|t| json!({ "source": n, "target": t }))
            })
            .collect::<Result<_>>()
            .map_err(api)?;
        let (_, restored) = host_task(
            state,
            caller,
            json!({ "kind": "restore", "username": account.target, "fetch": fid, "databases": map }),
        )
        .await?;
        fetches.clear();
        if let Some(acc) = &created {
            bind_carried(state, caller, &acc.id, &restored).await?;
        }
        let mut result = imported["result"].clone();
        let waiting = result.as_object_mut().and_then(|r| r.remove("cronWaiting"));
        let names = result.as_object_mut().and_then(|r| r.remove("ftpNamesLeft"));
        let left = list(&restored["certificatesLeft"]);
        let two_factor = result.as_object_mut().and_then(|r| r.remove("twoFactorLeft"));
        let caches = start_caches(state, caller, &account.target, &manifest["bundle"]).await;
        let _ = change(store, id, |s| {
            for (service, why) in &caches {
                log(s, "cache", format!("{service} of {source} does not run here: {why}"));
            }
            if result["passwordResetRequired"] == true {
                log(s, "login", format!(
                    "The panel password of {source} did not move; set a new one with: \
                     xwhmapi account set-password {} password=@-",
                    account.target
                ));
            }
            if two_factor == Some(json!(true)) {
                log(s, "login", format!(
                    "Two-factor sign-in of {source} did not move; its owner turns it on again here"
                ));
            }
            for n in names.as_ref().and_then(Value::as_array).into_iter().flatten() {
                log(s, "ftp", format!(
                    "FTP account {} signs in as {} here",
                    n["name"].as_str().unwrap_or_default(),
                    n["login"].as_str().unwrap_or_default()
                ));
            }
            for c in &left {
                log(s, "certificate", format!(
                    "The certificate of {} did not move ({}); AutoSSL issues one here",
                    c["domain"].as_str().unwrap_or_default(),
                    c["reason"].as_str().unwrap_or_default()
                ));
            }
            Ok(())
        });
        result["home"] = restored["home"].clone();
        result["plan"] = json!(account.plan);
        result["createdAccountId"] = json!(created.as_ref().map(|a| &a.id));
        result["rolledBack"] = json!(false);
        let acc = created.as_ref().ok_or_else(|| {
            api(precondition("the imported account could not be read for verification"))
        })?;
        let mut pages = crate::transfer_verify::SourcePages::default();
        set_phase(state, caller, id, source, "verifying", None, None).await.map_err(api)?;
        result["verification"] = pages.verify(
            state, caller, acc, &imported["result"], &restored, &manifest["bundle"], Some(&source_host(&src.url)),
        ).await;
        let Some(node) = node else {
            // Last: the restore ran as the account, which a suspended account cannot. A live
            // transfer takes active accounts only.
            if manifest["bundle"]["account"]["suspended"] == true {
                state
                    .store_mutate(
                        caller,
                        "accounts.suspend",
                        json!({ "caller": caller, "accountId": acc.id,
                                "body": { "reason": "suspended at the source server" }, "moved": true }),
                    )
                    .await?;
            }
            return Ok(result);
        };
        require_verified(&result["verification"]).map_err(api)?;
        // Persist the recovery guard before any request can change the source. It survives
        // a restart or failure to write the final result, including after a successful switch.
        set_phase(state, caller, id, source, "freezing", None,
            Some(json!({"createdAccountId":acc.id, "recoveryRequired":true}))).await.map_err(api)?;
        // From this request on the source may be frozen. A failure requests a reversal.
        frozen = Some(node.clone());
        let closed =
            crate::live_transfer::step(state, &node, source, "freeze", json!({ "session": id }))
                .await?;
        set_phase(state, caller, id, source, "syncing", None, None).await.map_err(api)?;
        let delta = json!({ "live": true, "base": pid });
        let last = package_on_source(state, caller, src, source, Some(&delta), &mut packages[1]).await?;
        if crate::live_transfer::state_digest(&last["bundle"])
            != crate::live_transfer::state_digest(&manifest["bundle"])
        {
            return Err(api(precondition(
                "the account changed on the source during the copy; run the transfer again",
            )));
        }
        let fid = fetch_package(state, caller, id, src, account, &last, &mut fetches).await?;
        let (_, synced) = host_task(
            state,
            caller,
            json!({ "kind": "restore", "username": account.target, "fetch": fid, "databases": map, "incremental": true }),
        )
        .await?;
        fetches.clear();
        bind_carried(state, caller, &acc.id, &synced).await?;
        // Nothing overwrites the copy from here on, so it opens with the same apply.
        crate::live_transfer::open_copy(store, &acc.id).map_err(api)?;
        // The final sync set the home to the source's: what this server keeps in it comes back.
        let outcome = state
            .forward_agent_json(Some(caller), Method::POST, "/state/apply", Some(json!({})))
            .await?;
        require_applied(&outcome).map_err(api)?;
        set_phase(state, caller, id, source, "verifying", None, None).await.map_err(api)?;
        let checks = pages.verify(
            state, caller, acc, &imported["result"], &synced, &last["bundle"], None,
        ).await;
        require_verified(&checks).map_err(api)?;
        result["initialVerification"] = result["verification"].take();
        result["verification"] = checks;
        result["syncedHome"] = synced["home"].clone();
        if let Some(db) = state.db.clone() {
            let login = |m: &Value| m["bundle"]["account"]["login"].clone();
            let (aid, first, last) = (acc.id.clone(), login(&manifest), login(&last));
            tokio::task::spawn_blocking(move || follow_password(&db, &aid, &first, &last))
                .await
                .map_err(|_| api(precondition("the account's panel login was not saved")))?
                .map_err(api)?;
        }
        let serials: serde_json::Map<String, Value> = store
            .list_zones(Some(&acc.id))
            .map_err(api)?
            .into_iter()
            .map(|z| (z.name, json!(z.serial)))
            .collect();
        set_phase(state, caller, id, source, "cutting-over", None, None).await.map_err(api)?;
        cutover_requested = true;
        // From here on what arrives may arrive on this server: the return counts it.
        let cutover_at = crate::session::now_iso_utc();
        let cut = crate::live_transfer::step(
            state,
            &node,
            source,
            "cutover",
            json!({ "session": id, "ipv4": acc.ipv4 }),
        )
        .await?;
        result["live"] = json!({
            "cutoverAt": cutover_at,
            "zones": cut["zones"],
            "revertedAt": null,
            "zoneSerials": serials,
        });
        let waiting = waiting.unwrap_or_default();
        let tasks: Vec<(&str, &str)> = waiting
            .as_array()
            .into_iter()
            .flatten()
            .map(|t| (t["id"].as_str().unwrap_or_default(), t["source"].as_str().unwrap_or_default()))
            .collect();
        let ran = &closed["tasksRan"];
        if ran.is_object() {
            result["live"]["tasks"] = tasks.iter().copied().collect();
        }
        let switched = async {
            if tasks.is_empty() {
                return Ok(());
            }
            if ran.is_object() {
                let here = crate::live_transfer::times_there(ran, tasks.iter().map(|(h, s)| (*s, *h)));
                crate::live_transfer::save_task_times(state, caller, &acc.username, here).await?;
            }
            let jobs: Vec<&str> = tasks.iter().map(|(here, _)| *here).collect();
            let named = json!({ "accountId": acc.id, "jobs": jobs, "enabled": true });
            state
                .store_mutate(caller, "transfers.accounts.tasks", named)
                .await
                .map(|_| ())
        };
        if let Err(e) = switched.await {
            // The switch is done: nothing after it may ask the source to take the account back.
            let _ = change(store, id, |s| {
                log(s, "tasks", format!(
                    "The scheduled tasks of {} could not be switched on here: {}. Switch them on in its scheduled tasks",
                    account.target, e.message
                ));
                Ok(())
            });
        }
        Ok(result)
    }
    .await;
    let _ = match steps {
        Ok(result) => set_phase(state, caller, id, source, "done", None, Some(result)).await,
        Err(e) => {
            let why: String = e.message.chars().take(300).collect();
            let reverted = match &frozen {
                None => None,
                Some(node) => crate::live_transfer::take_back(state, node, source, id).await,
            };
            let preserve = frozen.is_some()
                && (cutover_requested || reverted.as_ref().is_none_or(|r| r["stage"] != "frozen"));
            let released = if reverted.is_some() {
                " The source confirmed the reversal."
            } else {
                ""
            };
            let (message, rolled_back, rollback_failed) = match &created {
                Some(_) if preserve => (
                    format!(
                        "{why}. {}",
                        match reverted {
                            Some(_) => sessions::LIVE_RETURNED,
                            None => sessions::LIVE_REVIEW,
                        }
                    ),
                    false,
                    false,
                ),
                None => (
                    format!("{why}. Nothing was changed here.{released}"),
                    false,
                    false,
                ),
                Some(acc) => {
                    match crate::routes::xwhm::take_back_account(
                        state,
                        caller,
                        &Account::from(acc),
                        json!({}),
                    )
                    .await
                    {
                        Ok(_) => (
                            format!(
                                "{why}. The partial account was removed; nothing of it remains here.{released}"
                            ),
                            true,
                            false,
                        ),
                        Err(_) => (
                            format!(
                                "{why}. The partial account could not be removed; review {} before retrying.{released}",
                                account.target
                            ),
                            false,
                            true,
                        ),
                    }
                }
            };
            let mut result = json!({ "rolledBack": rolled_back, "rollbackFailed": rollback_failed,
                "createdAccountId": created.as_ref().filter(|_| rollback_failed || preserve).map(|a| &a.id) });
            if preserve {
                result["recoveryRequired"] = json!(true);
                result["sourceRevertConfirmed"] = json!(reverted.is_some());
            }
            set_phase(
                state,
                caller,
                id,
                source,
                "failed",
                Some(message),
                Some(result),
            )
            .await
        }
    };
    for fid in fetches {
        let _ = state
            .forward_agent_json(
                Some(caller),
                Method::DELETE,
                &format!("/transfers/tasks/{fid}"),
                None,
            )
            .await;
    }
    for pid in packages.into_iter().flatten() {
        let _ = source_call(
            state,
            caller,
            src,
            "DELETE",
            &package_path(source, Some(&pid)),
            None,
        )
        .await;
    }
}

/// The sites of the account serve the certificates its package `restored` here, if any came.
pub(crate) async fn bind_carried(
    state: &AppState,
    caller: &CallerContext,
    account: &str,
    restored: &Value,
) -> std::result::Result<(), ApiError> {
    if restored["certificates"]
        .as_array()
        .is_none_or(Vec::is_empty)
    {
        return Ok(());
    }
    let carried = json!({ "accountId": account, "certificates": restored["certificates"] });
    state
        .store_mutate(caller, "transfers.accounts.certificates", carried)
        .await
        .map(|_| ())
}

/// Starts the Redis and Memcached the account has at the source: a site whose settings name one
/// answers with an error without it. Answers why each other one does not run here.
pub(crate) async fn start_caches(
    state: &AppState,
    caller: &CallerContext,
    username: &str,
    bundle: &Value,
) -> Vec<(String, String)> {
    let path = format!("/accounts/{username}/runtime");
    let mut left = Vec::new();
    for (service, memory) in bundle["caches"].as_object().into_iter().flatten() {
        let started = async {
            let ask = |method, body| state.forward_agent_json(Some(caller), method, &path, body);
            let view = ask(Method::GET, None).await?;
            let save = json!({ "op": "cache.save", "expectedRevision": view["revision"],
                               "service": service, "enabled": true, "memoryMb": memory });
            ask(Method::POST, Some(save)).await
        };
        if let Err(e) = started.await {
            left.push((service.clone(), e.message));
        }
    }
    left
}

/// Copies a verified package here; its fetch id is kept in `fetches` for the cleanup.
async fn fetch_package(
    state: &AppState,
    caller: &CallerContext,
    run: &str,
    src: &Source,
    account: &ReviewAccount,
    manifest: &Value,
    fetches: &mut Vec<String>,
) -> std::result::Result<String, ApiError> {
    let mut last = None;
    // The copy's own meter, so its rate spans the whole copy.
    let mut copy: Option<Tracker> = None;
    let (fid, _) = host_task_watched(
        state,
        caller,
        json!({ "kind": "fetch", "username": account.target, "url": src.url, "token": src.token,
                "tlsFingerprint": src.tls, "source": account.source, "package": manifest["package"],
                "artifacts": manifest["artifacts"] }),
        |task| {
            let Some(received) = task["received"].as_u64() else {
                return;
            };
            if last == Some(received) {
                return;
            }
            last = Some(received);
            let saved = change(&state.store, run, |s| {
                if let Some(p) = s.progress.get_mut(&account.source) {
                    p.copied = Some(received);
                    let meter = copy.get_or_insert_with(|| {
                        Tracker::resume(p.meter.clone().unwrap_or_default())
                    });
                    meter.bytes(received, p.bytes, OffsetDateTime::now_utc());
                    p.meter = Some(meter.progress().clone());
                }
                Ok(())
            });
            // The bytes reach the pages through the run's job; the session view has no use for them.
            if saved.is_ok() {
                save_job(state, run);
            }
        },
    )
    .await?;
    fetches.push(fid.clone());
    Ok(fid)
}

#[cfg(test)]
pub(crate) mod tests {
    #[test]
    fn the_source_host_is_read_from_its_panel_address() {
        assert_eq!(
            super::source_host("https://old.example.net:2087"),
            "old.example.net"
        );
        assert_eq!(
            super::source_host("https://[2001:db8::5]:2087/x"),
            "2001:db8::5"
        );
        assert_eq!(super::source_host("https://192.0.2.5"), "192.0.2.5");
    }

    use super::*;

    #[test]
    fn a_moved_site_keeps_its_php_settings_on_its_version_or_the_nearest_installed() {
        let fallback = PhpSettings {
            version: "8.3".to_owned(),
            handler: xpanel_core::PhpHandler::Fpm,
            fpm: crate::server_php::built_in_pool(),
            ini: std::collections::BTreeMap::new(),
            disabled_functions: Vec::new(),
            slow_log_seconds: None,
        };
        let host = json!({ "state": "read", "installable": [], "versions": [
            { "version": "7.4", "fpmInstalled": true }, { "version": "8.3", "fpmInstalled": true } ] });
        let source = |version: &str| {
            let mut own = fallback.clone();
            own.version = version.to_owned();
            own.ini.insert("memory_limit".to_owned(), "512M".to_owned());
            serde_json::to_value(own).unwrap()
        };
        let moved = moved_php(&source("5.6"), &host, &fallback);
        assert_eq!(moved.version, "7.4");
        assert_eq!(moved.ini["memory_limit"], "512M");
        assert_eq!(moved_php(&source("7.4"), &host, &fallback).version, "7.4");
        assert_eq!(moved_php(&source("8.6"), &host, &fallback).version, "8.3");
        // A version no system builds still lands on an installed one.
        assert_eq!(moved_php(&source("5.3"), &host, &fallback).version, "7.4");
        // Unread host: the source's own version when the product knows it, else the default.
        assert_eq!(
            moved_php(&source("8.1"), &json!(null), &fallback).version,
            "8.1"
        );
        assert_eq!(moved_php(&source("5.3"), &json!(null), &fallback), fallback);
        // Settings that do not parse give the default.
        assert_eq!(
            moved_php(&json!({ "version": "8.1" }), &host, &fallback),
            fallback
        );
    }

    const TOKEN: &str = "xp_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const PKG: &str = "0b0e6f53-2f7e-4c5e-9a43-9e1c7c2b1f00";

    fn manifest() -> Value {
        json!({
            "source": "old.example.net", "username": "carol", "package": PKG,
            "createdAt": "2026-12-16T00:00:00.000Z",
            "artifacts": [{ "name": ARCHIVE, "bytes": 10, "sha256": "a".repeat(64) }],
            "bundle": { "account": { "username": "carol", "home": "/home/carol" }, "plan": {},
                        "domains": [], "databases": [], "databaseUsers": [], "mailboxes": [], "zones": [], "cron": [] },
        })
    }

    fn signed(m: &Value, token: &str) -> Value {
        json!({ "state": "ready", "manifest": m, "signature": sign_manifest(token, m) })
    }

    #[test]
    fn live_transfer_requires_the_destination_to_confirm_the_final_apply() {
        for outcome in [
            Value::Null,
            json!({"status":"unknown"}),
            json!({"status":"noop","verificationRequired":true}),
            json!({"status":"applied","rolledBack":true}),
        ] {
            assert!(require_applied(&outcome).is_err());
        }
        for status in ["applied", "noop"] {
            assert!(require_applied(&json!({"status":status})).is_ok());
        }
    }

    #[test]
    fn both_live_checks_must_pass_before_cutover() {
        for state in ["failed", "unverified", "differs", ""] {
            assert!(require_verified(&json!({"state": state})).is_err());
        }
        assert!(require_verified(&Value::Null).is_err());
        assert!(require_verified(&json!({"state":"passed"})).is_err());
        let mut result = json!({"state":"passed","checks":[{"state":"passed"}]});
        assert!(require_verified(&result).is_err());
        result["webCoverage"] = json!({"total":11,"probed":10,"passed":10});
        assert!(require_verified(&result).is_err());
        result["webCoverage"]["probed"] = json!(11);
        assert!(require_verified(&result).is_err());
        result["webCoverage"]["passed"] = json!(11);
        assert!(require_verified(&result).is_ok());
    }

    #[test]
    fn a_manifest_is_accepted_only_with_its_signature_and_identity() {
        let m = manifest();
        let ok = verify_manifest(&signed(&m, TOKEN), TOKEN, "old.example.net", "carol", PKG);
        assert_eq!(ok.unwrap(), m);
        // The JSON text round-trips: what the source signed is what the destination reads.
        let reparsed: Value = serde_json::from_str(&signed(&m, TOKEN).to_string()).unwrap();
        assert!(verify_manifest(&reparsed, TOKEN, "old.example.net", "carol", PKG).is_ok());
        let other = "xp_BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";
        assert!(
            verify_manifest(&signed(&m, other), TOKEN, "old.example.net", "carol", PKG).is_err()
        );
        let mut tampered = signed(&m, TOKEN);
        tampered["manifest"]["artifacts"][0]["bytes"] = json!(11);
        assert!(verify_manifest(&tampered, TOKEN, "old.example.net", "carol", PKG).is_err());
        assert!(
            verify_manifest(&signed(&m, TOKEN), TOKEN, "evil.example.net", "carol", PKG).is_err()
        );
        assert!(
            verify_manifest(&signed(&m, TOKEN), TOKEN, "old.example.net", "dave", PKG).is_err()
        );
        let mut extra = signed(&m, TOKEN);
        extra["note"] = json!(1);
        assert!(verify_manifest(&extra, TOKEN, "old.example.net", "carol", PKG).is_err());
        for (key, bad) in [
            ("name", json!("../etc/passwd")),
            ("bytes", json!(MAX_ARTIFACT_BYTES + 1)),
            ("sha256", json!("A".repeat(64))),
        ] {
            let mut m = manifest();
            m["artifacts"][0][key] = bad;
            assert!(
                verify_manifest(&signed(&m, TOKEN), TOKEN, "old.example.net", "carol", PKG)
                    .is_err(),
                "{key}"
            );
        }
        // The certificates come second, and nothing else comes at all.
        for (name, times, accepted) in [
            (ARTIFACTS[1], 1, true),
            (ARCHIVE, 1, false),
            ("other.json", 1, false),
            (ARTIFACTS[1], 2, false),
        ] {
            let mut m = manifest();
            for _ in 0..times {
                m["artifacts"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({ "name": name, "bytes": 10, "sha256": "b".repeat(64) }));
            }
            let read = verify_manifest(&signed(&m, TOKEN), TOKEN, "old.example.net", "carol", PKG);
            assert_eq!(read.is_ok(), accepted, "{name} {times}");
        }
        let mut m = manifest();
        m["bundle"]["account"]["username"] = json!("dave");
        assert!(
            verify_manifest(&signed(&m, TOKEN), TOKEN, "old.example.net", "carol", PKG).is_err()
        );
    }

    /// A run of two accounts as the worker saved it: dave moved, carol halfway through her copy.
    fn running_session(store: &StateStore) -> Session {
        let now = OffsetDateTime::now_utc();
        let mut carol = Progress {
            target_username: "carol".to_owned(),
            phase: "pending".to_owned(),
            ..Progress::default()
        };
        carol.enter("exporting", None, false);
        carol.enter("copying", None, false);
        let mut copy = Tracker::resume(carol.meter.clone().unwrap());
        copy.bytes(0, Some(2048), now - time::Duration::seconds(4));
        copy.bytes(1024, Some(2048), now);
        carol.meter = Some(copy.progress().clone());
        let mut dave = Progress {
            target_username: "dave".to_owned(),
            phase: "pending".to_owned(),
            ..Progress::default()
        };
        for phase in [
            "exporting",
            "copying",
            "importing",
            "reconciling",
            "verifying",
            "done",
        ] {
            dave.enter(phase, None, false);
        }
        let s: Session = serde_json::from_value(json!({
            "id": uuid::Uuid::new_v4().to_string(), "actor": "root",
            "createdAt": "2026-12-22T00:00:00.000Z", "updatedAt": "2026-12-22T00:00:00.000Z",
            "state": "applying",
            "auth": { "kind": "api-token", "url": "https://old.example.net:2087",
                      "tokenId": uuid::Uuid::new_v4().to_string(), "tlsFingerprint": null },
            "source": null, "inventory": null, "local": null,
            "selection": { "accounts": ["carol", "dave"], "plans": [] },
            "conflicts": [], "resolutions": {}, "reviewDigest": null, "log": [], "error": null,
            "progress": { "carol": carol, "dave": dave },
        }))
        .unwrap();
        save(store, &s);
        s
    }

    fn save(store: &StateStore, s: &Session) {
        sessions::write_all(store, std::slice::from_ref(s)).unwrap();
    }

    pub(crate) fn scratch() -> (crate::test_dir::TestDir, StateStore, Db) {
        let dir = crate::test_dir::TestDir::new("xpanel-transfer-job");
        let store = StateStore::new(xpanel_state::StateStoreConfig {
            root: dir.to_path_buf(),
            state_gid: None,
        });
        (dir, store, Db::open_test().unwrap())
    }

    pub(crate) fn ready_for_accounts(store: &StateStore) {
        let opts = MutationOptions::default();
        store
            .save_server_settings(
                &crate::cpanel_imports::inplace::rehearsal_settings(),
                None,
                &opts,
            )
            .unwrap();
        store
            .save_ip_pool(
                &[xpanel_state::ServerIpEntry {
                    id: uuid::Uuid::new_v4().to_string(),
                    address: "192.0.2.10".to_owned(),
                    version: 4,
                    prefix_length: 24,
                    interface_name: "eth0".to_owned(),
                    role: xpanel_state::IpRole::Shared,
                    owner_kind: xpanel_state::IpOwnerKind::Root,
                    owner_id: None,
                    ptr_hostname: None,
                    is_primary: true,
                    notes: String::new(),
                    reserved: None,
                    public_address: None,
                    releasing: None,
                }],
                &opts,
            )
            .unwrap();
    }

    pub(crate) fn add_account(store: &StateStore, user: &str) -> String {
        let made = import_account(store, &json!({
            "source": user, "target": user, "plan": "moved", "createPlan": true,
            "bundle": { "account": { "primaryDomain": format!("{user}.example.test") }, "plan": source_plan() }
        })).unwrap();
        made["account"]["id"].as_str().unwrap().to_owned()
    }

    #[test]
    fn the_tasks_of_a_live_copy_wait_for_the_switch() {
        let (_dir, store, _db) = scratch();
        ready_for_accounts(&store);
        let job = |command: &str, enabled: bool| json!({ "id": command, "schedule": "*/5 * * * *", "command": command, "comment": "", "enabled": enabled });
        let runs = |user: &str, live: bool| {
            let made = import_account(
                &store,
                &json!({ "source": user, "target": user, "plan": "moved", "createPlan": true, "dedicatedIpv4": false,
                         "live": live, "bundle": { "account": { "primaryDomain": format!("{user}.example.test") },
                         "plan": source_plan(), "cron": [job("queue", true), job("off", false)] } }),
            )
            .unwrap();
            let aid = made["account"]["id"].as_str().unwrap().to_owned();
            let enabled = || {
                let jobs = store.list_cron_jobs(Some(&aid)).unwrap();
                ["queue", "off"].map(|c| jobs.iter().any(|j| j.command == c && j.enabled))
            };
            let before = enabled();
            let waiting = made["result"]["cronWaiting"].as_array().unwrap();
            assert!(waiting.iter().all(|t| t["source"] == "queue"));
            let jobs: Vec<&Value> = waiting.iter().map(|t| &t["id"]).collect();
            let start = json!({ "accountId": aid, "jobs": jobs, "enabled": true });
            switch_tasks(&store, &start, &MutationOptions::default()).unwrap();
            (before, enabled())
        };
        assert_eq!(runs("wp1", true), ([false, false], [true, false]));
        assert_eq!(runs("wp2", false), ([true, false], [true, false]));
    }

    #[test]
    fn a_kept_database_name_stops_a_later_account_of_that_name_at_its_review() {
        let (_dir, store, _db) = scratch();
        ready_for_accounts(&store);
        let made = import_account(
            &store,
            &json!({ "source": "wp1", "target": "wp1", "plan": "moved", "createPlan": true, "dedicatedIpv4": false,
                     "_mariadbNames": { "databases": [], "users": [] },
                     "bundle": { "account": { "primaryDomain": "one.example.test" }, "plan": source_plan(),
                                 "databases": [{ "name": "pwp1_wp" }] } }),
        )
        .unwrap();
        assert_eq!(made["result"]["databases"], json!(["pwp1_wp"]));
        let conflicts = |user: &str| {
            let plan = json!({ "account": { "username": user }, "domains": [] });
            crate::cpanel_imports::conflicts(&store, "x", &plan).unwrap()
        };
        assert_eq!(
            conflicts("pwp1"),
            [json!({ "kind": "username", "value": "pwp1", "heldBy": "pwp1_wp" })]
        );
        assert!(conflicts("pwp2").is_empty());
    }

    pub(crate) fn source_plan() -> Value {
        serde_json::to_value(NewPlan {
            name: String::new(),
            owner_id: None,
            feature_list_id: String::new(),
            resources: crate::default_resource_limits(),
            caps: crate::default_plan_caps(),
            dedicated_ip: false,
            shell: xpanel_core::ShellAccess::None,
            default_mailbox_quota_mb: xpanel_core::Limit::Bounded(1024),
            enforce_bandwidth: None,
            updated_at: None,
            updated_by: None,
        })
        .unwrap()
    }

    #[test]
    fn a_moved_site_serves_the_certificate_it_came_with() {
        let (_dir, store, _db) = scratch();
        assert!(store.assert_accounts_can_be_created().is_err());
        ready_for_accounts(&store);
        store.assert_accounts_can_be_created().unwrap();
        let made = import_account(
            &store,
            &json!({ "source": "shop", "target": "shop", "plan": "moved", "createPlan": true, "dedicatedIpv4": false,
                     "bundle": { "account": { "primaryDomain": "shop.example.test" }, "plan": source_plan() } }),
        )
        .unwrap();
        let aid = made["account"]["id"].as_str().unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let certificate = json!({ "id": id, "names": ["shop.example.test"], "notAfter": "2027-01-01T00:00:00.000Z" });
        let params = |domain: &str| json!({ "accountId": aid, "certificates": [{ "domain": domain, "acme": true, "certificate": certificate }] });
        assert!(bind_certificates(&store, &params("other.example.test")).is_err());
        bind_certificates(&store, &params("shop.example.test")).unwrap();
        let site = store.list_domains(Some(aid)).unwrap().remove(0);
        assert_eq!(site.certificate_id.as_deref(), Some(id.as_str()));
        assert!(store.get_certificate(&id).unwrap().unwrap().auto_renew);
    }

    #[test]
    fn the_owners_panel_password_moves_with_the_account() {
        let hash = "$argon2id$v=19$m=65536,t=3,p=4$c2FsdHNhbHRzYWx0c2FsdA$aGFzaGhhc2hoYXNoaGFzaGhhc2hoYXNoaGFzaGhhc2g";
        let earlier = format!("{{SHA512-CRYPT}}$6$salt${}", "a".repeat(86));
        let import = |login: Value| {
            let (_dir, new, _db) = scratch();
            ready_for_accounts(&new);
            let out = import_account(
                &new,
                &json!({ "source": "shop", "target": "shop", "plan": "moved", "createPlan": true,
                         "dedicatedIpv4": false, "_initialPasswordHash": "unknown",
                         "bundle": { "account": { "primaryDomain": "shop.example.test", "login": login },
                                     "plan": source_plan() } }),
            )
            .unwrap();
            (
                out["_initialPasswordHash"].clone(),
                out["_forcePasswordChange"].clone(),
                out["_movedPasswordHash"].clone(),
                out["result"]["passwordResetRequired"].clone(),
            )
        };
        let login = |hash: &str, due: bool| json!({ "passwordHash": hash, "movedPasswordHash": earlier, "forcePasswordChange": due, "twoFactor": false });
        assert_eq!(
            import(login(hash, false)),
            (json!(hash), json!(false), json!(earlier), json!(false))
        );
        // A change that was due at the source is due here.
        assert_eq!(import(login(hash, true)).1, json!(true));
        // A hash sign-in does not check here, and a source before this version: a new one is set.
        let unknown = (json!("unknown"), json!(true), Value::Null, json!(true));
        assert_eq!(
            import(login("$argon2id$v=19$m=8,t=1,p=1$c2FsdA$aGFzaA", false)),
            unknown
        );
        assert_eq!(import(Value::Null), unknown);
    }

    #[test]
    fn a_password_changed_during_the_copy_signs_in_here_and_one_set_here_stays() {
        use xpanel_db::repos::principals;
        let hash = |salt: &str| {
            format!(
                "$argon2id$v=19$m=65536,t=3,p=4${salt}$aGFzaGhhc2hoYXNoaGFzaGhhc2hoYXNoaGFzaGhhc2g"
            )
        };
        let (first, changed, own) = (
            hash("Zmlyc3RmaXJzdA"),
            hash("Y2hhbmdlZGNoYW5n"),
            hash("b3dub3dub3dub3du"),
        );
        let (_dir, _store, db) = scratch();
        let aid = "6f1f0c0e-5b7a-4c1e-9a55-3d2f8b0a7c11";
        let id =
            principals::create_user_principal(&db, None, "shop", &first, aid, Some(false), false)
                .unwrap()
                .id;
        let stored = || principals::get_principal(&db, &id).unwrap().unwrap();
        let login = |h: &str| json!({ "passwordHash": h, "forcePasswordChange": true });
        follow_password(&db, aid, &login(&first), &login(&first)).unwrap();
        assert_eq!(
            (stored().password_hash, stored().force_password_change),
            (first.clone(), false)
        );
        follow_password(&db, aid, &login(&first), &login(&changed)).unwrap();
        assert_eq!(
            (stored().password_hash, stored().force_password_change),
            (changed.clone(), true)
        );
        principals::set_password_hash(&db, &id, &own, false, false, None).unwrap();
        follow_password(&db, aid, &login(&first), &login(&changed)).unwrap();
        assert_eq!(stored().password_hash, own);
        // A source before this version sends no sign-in.
        follow_password(&db, aid, &Value::Null, &Value::Null).unwrap();
    }

    #[test]
    fn postgresql_databases_and_their_roles_move_with_the_account() {
        let opts = MutationOptions::default();
        let moved = |target: &str, bundle: &Value| {
            json!({ "source": "shop", "target": target, "plan": "moved", "createPlan": true,
                    "dedicatedIpv4": false, "bundle": bundle })
        };
        let (_dir, old, _db) = scratch();
        ready_for_accounts(&old);
        let made = import_account(
            &old,
            &moved("shop", &json!({ "account": { "primaryDomain": "shop.example.test" }, "plan": source_plan() })),
        )
        .unwrap();
        let aid = made["account"]["id"].as_str().unwrap();
        let verifier = format!(
            "SCRAM-SHA-256$4096:{}==${key}=:{key}=",
            "A".repeat(22),
            key = "B".repeat(43)
        );
        old.create_postgresql_user(aid, "shop_app", &verifier, &opts)
            .unwrap();
        old.create_postgresql_database(aid, "shop_orders", Some("shop_app"), &opts)
            .unwrap();
        let trashed = old
            .create_postgresql_database(aid, "shop_gone", Some("shop_app"), &opts)
            .unwrap();
        old.set_postgresql_database_trashed(
            &trashed.id,
            Some(crate::session::now_iso_utc()),
            &opts,
        )
        .unwrap();
        let bundle = source_bundle(&old, "shop").unwrap();
        assert_eq!(bundle["caches"], json!({}));
        old.write_setting_json(
            &xpanel_state::paths::account_runtime("shop"),
            &json!({ "cache": { "redis": { "enabled": true, "memoryMb": 64 },
                                "memcached": { "enabled": false, "memoryMb": 32 } } }),
            0o600,
        )
        .unwrap();
        let bundle = source_bundle(&old, "shop").unwrap();
        assert_eq!(bundle["caches"], json!({ "redis": 64 }));

        // An address this server has itself leads nowhere.
        let here = old.get_account_by_id(aid).unwrap().unwrap().ipv4;
        for (to, kept) in [
            (here.as_str(), Value::Null),
            ("198.51.100.9", json!("198.51.100.9")),
        ] {
            crate::live_transfer::write_moved(&old, aid, Some(to), "b.example.test").unwrap();
            let saved = old
                .read_account_setting::<Value>(aid, xpanel_state::paths::AccountSetting::EdgeMoved);
            assert_eq!(saved.unwrap().unwrap()["ipv4"], kept);
        }

        let (_dir, new, _db) = scratch();
        ready_for_accounts(&new);
        let out = import_account(&new, &moved("shop2", &bundle)).unwrap();
        assert_eq!(out["result"]["databases"], json!(["shop2_orders"]));
        assert_eq!(out["result"]["databaseUsers"], 1);
        let roles = new.list_stored_postgresql_users(None).unwrap();
        assert_eq!(
            (roles[0].name.as_str(), &roles[0].auth_string),
            ("shop2_app", &verifier)
        );
        let databases = new.list_postgresql_databases(None).unwrap();
        assert_eq!(databases.len(), 1);
        assert_eq!(databases[0].owner.as_deref(), Some("shop2_app"));

        // A source of an earlier version names neither: the account still moves.
        let mut earlier = bundle;
        for key in ["postgresqlDatabases", "postgresqlUsers"] {
            earlier.as_object_mut().unwrap().remove(key);
        }
        let (_dir, new, _db) = scratch();
        ready_for_accounts(&new);
        let out = import_account(&new, &moved("shop", &earlier)).unwrap();
        assert_eq!(out["result"]["databases"], json!([]));
    }

    #[test]
    fn an_ftp_name_moves_with_its_login_and_the_accounts_own_only_with_that_account() {
        let moved = |target: &str, bundle: &Value| {
            json!({ "source": "shop", "target": target, "plan": "moved", "createPlan": true,
                    "dedicatedIpv4": false, "droppedDomains": [], "bundle": bundle })
        };
        let (_dir, old, _db) = scratch();
        ready_for_accounts(&old);
        let made = import_account(
            &old,
            &moved(
                "shop",
                &json!({
                    "account": { "home": "/home/shop", "primaryDomain": "shop.example.test" },
                    "plan": source_plan(),
                    "domains": [{ "name": "shop.example.test", "docRoot": "/home/shop/public_html", "kind": "primary" }],
                }),
            ),
        );
        let aid = made.unwrap()["account"]["id"].as_str().unwrap().to_owned();
        for name in ["shop", "shop_up"] {
            old.create_service_user(
                &NewServiceUser {
                    id: None,
                    account_id: aid.clone(),
                    login: format!("{name}@shop.example.test"),
                    password_hash: format!("{{SHA512-CRYPT}}$6$salt${}", "a".repeat(86)),
                    services: serde_json::from_value(
                        json!({ "email": false, "ftp": true, "webdisk": false }),
                    )
                    .unwrap(),
                    mailbox_quota_mb: xpanel_core::Limit::Unlimited,
                    ftp_dir: String::new(),
                    webdisk_read_only: None,
                    ftp_login: Some(name.to_owned()),
                },
                &MutationOptions::default(),
            )
            .unwrap();
        }
        let bundle = source_bundle(&old, "shop").unwrap();
        for (target, own, left) in [
            ("shop", Some("shop"), json!([])),
            (
                "shop2",
                None,
                json!([{ "name": "shop", "login": "shop@shop.example.test" }]),
            ),
        ] {
            let (_dir, new, _db) = scratch();
            ready_for_accounts(&new);
            let out = import_account(&new, &moved(target, &bundle)).unwrap();
            assert_eq!(out["result"]["ftpNamesLeft"], left);
            for (login, name) in [("shop", own), ("shop_up", Some("shop_up"))] {
                let login = format!("{login}@shop.example.test");
                let held = new.get_service_user_by_login(&login).unwrap().unwrap();
                assert_eq!(held.ftp_login.as_deref(), name, "{target} {login}");
            }
        }
    }

    #[test]
    fn a_move_keeps_domain_suspension_and_expiry_independent_of_the_account() {
        let expiry = "2026-01-01T00:00:00.000Z";
        let mut params = json!({
            "source": "shop", "target": "shop", "plan": "moved", "createPlan": true,
            "dedicatedIpv4": false, "droppedDomains": [],
            "bundle": {
                "account": { "home": "/home/shop", "primaryDomain": "shop.example.test" },
                "plan": source_plan(),
                "domains": [
                    { "name": "shop.example.test", "docRoot": "/home/shop/public_html", "kind": "primary",
                      "suspended": true, "expiresAt": expiry },
                    { "name": "alias.example.test", "docRoot": "/home/shop/public_html", "kind": "alias",
                      "parent": "shop.example.test", "siteType": "php", "wildcard": false,
                      "pathQuotaMb": xpanel_core::Limit::Unlimited, "suspended": true, "expiresAt": expiry }
                ]
            }
        });
        let (_dir, old, _db) = scratch();
        ready_for_accounts(&old);
        import_account(&old, &params).unwrap();
        params["bundle"] = source_bundle(&old, "shop").unwrap();
        params["target"] = json!("shop2");
        let (_dir, new, _db) = scratch();
        ready_for_accounts(&new);
        import_account(&new, &params).unwrap();
        let site = new.get_domain("shop.example.test").unwrap().unwrap();
        let alias = new.get_domain("alias.example.test").unwrap().unwrap();
        assert_eq!(alias.parent_id.as_ref(), Some(&site.id));
        for domain in [site, alias] {
            assert!(domain.suspended, "{}", domain.name);
            assert_eq!(domain.expires_at.as_deref(), Some(expiry));
        }
    }

    #[test]
    fn malformed_domain_restrictions_leave_no_imported_account() {
        for (field, invalid) in [("suspended", json!("false")), ("expiresAt", json!(1))] {
            let (_dir, store, _db) = scratch();
            ready_for_accounts(&store);
            let mut domain = json!({ "name": "shop.example.test", "docRoot": "/home/shop/public_html", "kind": "primary" });
            domain[field] = invalid;
            let params = json!({
                "source": "shop", "target": "shop", "plan": "moved", "createPlan": true,
                "bundle": { "account": { "home": "/home/shop", "primaryDomain": "shop.example.test" },
                    "plan": source_plan(), "domains": [domain] }
            });
            assert!(import_account(&store, &params).is_err());
            assert!(store.get_account("shop").unwrap().is_none());
        }
    }

    #[test]
    fn own_limits_and_mail_rules_move_and_the_rest_is_named_before() {
        let opts = MutationOptions::default();
        let moved = |target: &str, dropped: &[&str], bundle: &Value| {
            json!({ "source": "shop", "target": target, "plan": "moved", "createPlan": true,
                    "dedicatedIpv4": false, "droppedDomains": dropped, "bundle": bundle })
        };
        let (_dir, old, _db) = scratch();
        ready_for_accounts(&old);
        let made = import_account(
            &old,
            &moved(
                "shop",
                &[],
                &json!({
                    "account": { "home": "/home/shop", "primaryDomain": "shop.example.test", "limits": { "caps": { "addonDomains": 2 } } },
                    "plan": source_plan(),
                    "domains": [
                        { "name": "shop.example.test", "docRoot": "/home/shop/public_html", "kind": "primary",
                          "wildcard": true, "wildcardDocRoot": "/home/shop/wild", "forceHttps": true,
                          "pathQuotaMb": 500, "site": { "runDirectory": "public", "docRootSlash": true } },
                        { "name": "more.example.test", "docRoot": "/home/shop/more", "kind": "addon", "siteType": "php",
                          "wildcard": false, "pathQuotaMb": xpanel_core::Limit::Unlimited },
                    ],
                }),
            ),
        );
        let aid = made.unwrap()["account"]["id"].as_str().unwrap().to_owned();
        old.update_mail_routing(&opts, |routing| {
            for domain in ["shop.example.test", "more.example.test"] {
                routing.forwarders.push(json!({
                    "id": domain, "accountId": aid, "sourceAddress": format!("info@{domain}"),
                    "action": "forward", "destinations": ["owner@example.net"],
                }));
            }
            routing.autoresponders = Some(vec![json!({
                "accountId": aid, "address": "info@shop.example.test", "enabled": true, "body": "Away",
            })]);
            Ok(())
        })
        .unwrap();
        let mailbox = |login: &str| {
            let made = old.create_service_user(
                &NewServiceUser {
                    id: None,
                    account_id: aid.clone(),
                    login: login.to_owned(),
                    password_hash: format!("{{SHA512-CRYPT}}$6$salt${}", "a".repeat(86)),
                    services: serde_json::from_value(
                        json!({ "email": true, "ftp": false, "webdisk": false }),
                    )
                    .unwrap(),
                    mailbox_quota_mb: xpanel_core::Limit::Unlimited,
                    ftp_dir: String::new(),
                    webdisk_read_only: None,
                    ftp_login: None,
                },
                &opts,
            );
            made.unwrap().id
        };
        let (desk, away) = (
            mailbox("desk@shop.example.test"),
            mailbox("away@more.example.test"),
        );
        // The last reply was saved for a mailbox that was deleted since.
        old.update_mail_routing(&opts, |routing| {
            for (login, id) in [
                ("desk@shop.example.test", desk.as_str()),
                ("away@more.example.test", away.as_str()),
                (
                    "left@shop.example.test",
                    "11111111-1111-4111-8111-111111111111",
                ),
            ] {
                routing.vacations.push(json!({
                    "mailbox": login, "enabled": true, "body": "Away",
                    "ownerAuthority": { "accountId": aid, "serviceUserId": id },
                }));
            }
            routing.spam_policies = Some(vec![json!({
                "scope": "mailbox", "mailbox": "desk@shop.example.test",
                "ownerAuthority": { "accountId": aid, "serviceUserId": desk },
                "updatedAt": "2026-12-26T10:00:00.000Z", "inherit": false, "enabled": true,
                "addHeaderScore": 6, "spamBoxEnabled": true, "autoDeleteScore": null,
                "allowlist": [], "blocklist": ["bad@example.org"],
            })]);
            Ok(())
        })
        .unwrap();
        old.write_account_setting(
            &aid,
            xpanel_state::paths::AccountSetting::Team,
            &json!({ "members": [{ "name": "sam" }] }),
        )
        .unwrap();
        old.write_account_setting(
            &aid,
            xpanel_state::paths::AccountSetting::Git,
            &json!({ "revision": 3, "repositories": [] }),
        )
        .unwrap();
        let disk = json!({ "accounts": { "state": "read", "items": [{ "username": "shop", "usedBytes": 1 }] } });
        let settings = xpanel_state::ServerSettings {
            hostname: "old.example.test".to_owned(),
            nameservers: vec!["ns1.example.test".to_owned(), "ns2.example.test".to_owned()],
            admin_email: "root@example.test".to_owned(),
            ..crate::default_server_settings()
        };
        old.save_server_settings(&settings, None, &opts).unwrap();
        let inventory = sessions::source_inventory(&old, &disk).unwrap();
        assert_eq!(inventory["accounts"][0]["leftBehind"], json!(["team"]));
        let bundle = source_bundle(&old, "shop").unwrap();
        assert_eq!(bundle["account"]["leftBehind"], json!(["team"]));

        let (_dir, new, _db) = scratch();
        ready_for_accounts(&new);
        let out = import_account(&new, &moved("shop2", &["more.example.test"], &bundle)).unwrap();
        assert_eq!(out["result"]["mailRules"], 4);
        let here = new.get_account("shop2").unwrap().unwrap();
        let site = new.get_domain("shop.example.test").unwrap().unwrap();
        let wild = site.wildcard_doc_root.as_deref();
        assert_eq!(wild, Some("/home/shop2/wild"));
        let kept = json!([site.force_https, site.path_quota_mb, site.site]);
        assert_eq!(
            kept,
            json!([true, 500, { "runDirectory": "public", "docRootSlash": true }])
        );
        assert_eq!(json!(here.limits), json!({ "caps": { "addonDomains": 2 } }));
        let routing = new.get_mail_routing().unwrap().unwrap();
        assert_eq!(routing.forwarders.len(), 1);
        assert_eq!(routing.forwarders[0]["accountId"], json!(here.id));
        assert_eq!(
            routing.autoresponders.unwrap()[0]["address"],
            "info@shop.example.test"
        );
        // The reply and the spam preferences of a mailbox belong to the mailbox made here.
        let moved = new.list_service_users(Some(&here.id)).unwrap();
        assert_eq!(moved.len(), 1);
        let owner = json!({ "accountId": here.id, "serviceUserId": moved[0].id });
        assert_ne!(moved[0].id, desk);
        assert_eq!(routing.vacations.len(), 1);
        assert_eq!(routing.vacations[0]["ownerAuthority"], owner);
        assert_eq!(routing.spam_policies.unwrap()[0]["ownerAuthority"], owner);
    }

    #[test]
    fn a_transfer_makes_the_first_feature_list_and_takes_it_back_on_failure() {
        let (_dir, store, _db) = scratch();
        ready_for_accounts(&store);
        let plan = source_plan();
        let params = |dedicated: bool| {
            json!({
                "source": "shop", "target": "shop", "plan": "moved", "createPlan": true,
                "dedicatedIpv4": dedicated,
                "bundle": { "account": { "primaryDomain": "shop.example.test" }, "plan": plan },
            })
        };
        // No dedicated address here: the account is refused, and the plan and list made for it go.
        assert!(import_account(&store, &params(true)).is_err());
        assert!(store.list_plans(None).unwrap().is_empty());
        assert!(store.list_feature_lists(Some(None)).unwrap().is_empty());
        import_account(&store, &params(false)).unwrap();
        let lists = store.list_feature_lists(Some(None)).unwrap();
        assert_eq!(
            (lists.len(), lists[0].name.as_str(), lists[0].disabled.len()),
            (1, "default", 0)
        );
        let plan = store.list_plans(None).unwrap().remove(0);
        assert_eq!(
            (plan.name.as_str(), plan.feature_list_id.as_str()),
            ("moved", lists[0].id.as_str())
        );
    }

    #[test]
    fn the_run_job_carries_the_worker_meter_and_ends_as_the_run_ended() {
        let (_dir, store, db) = scratch();
        let mut s = running_session(&store);
        s.job = Some(open_job(&db, "root", &s).unwrap());
        save(&store, &s);
        let id = s.job.clone().unwrap();
        save_meter(&db, &store, &s.id).unwrap();
        let row = jobs::get_job(&db, &id).unwrap().unwrap();
        assert_eq!(
            (row.kind.as_str(), row.status),
            (JOB_KIND, JobStatus::Running)
        );
        assert_eq!(row.detail["cancellable"], json!(true));
        assert_eq!(row.detail["session"], json!(s.id));
        assert_eq!(
            row.summary_in(Locale::Ar).0,
            "نقل الحسابات من https://old.example.net:2087"
        );
        // The account copying now leads the meter with its own bytes, rate and steps, beside the
        // run's count; the elapsed time is the run's.
        let carol = s.progress["carol"].meter.clone().unwrap();
        let meter: progress::Progress =
            serde_json::from_value(row.detail["meter"].clone()).unwrap();
        assert_eq!(meter.item.as_deref(), Some("carol"));
        assert_eq!(meter.phase.as_deref(), Some("copying"));
        assert_eq!((meter.bytes, meter.bytes_total), (Some(1024), Some(2048)));
        assert_eq!(
            (meter.rate, meter.eta_seconds),
            (carol.rate, carol.eta_seconds)
        );
        assert!(carol.rate.is_some());
        assert_eq!(meter.steps, carol.steps);
        assert_eq!(
            (meter.done, meter.total, meter.unit.as_deref()),
            (Some(1), Some(2), Some("accounts"))
        );
        assert_eq!((meter.percent, row.progress), (Some(50), 50));
        assert_eq!(Some(meter.started_at.as_str()), row.started_at.as_deref());
        assert_eq!(row.detail["cancelRequested"], json!(false));

        s.stop_requested_at = Some(crate::session::now_iso_utc());
        save(&store, &s);
        save_meter(&db, &store, &s.id).unwrap();
        let row = jobs::get_job(&db, &id).unwrap().unwrap();
        assert_eq!(row.detail["cancelRequested"], json!(true));

        // The job ends with the run's own state and reason, and with what was moved.
        for (state, error, status) in [
            ("completed", None, JobStatus::Succeeded),
            ("cancelled", None, JobStatus::Cancelled),
            (
                "failed",
                Some("1 of 2 accounts were not moved; each one names why"),
                JobStatus::Failed,
            ),
        ] {
            let mut ended = s.clone();
            ended.job = Some(open_job(&db, "root", &ended).unwrap());
            ended
                .progress
                .get_mut("carol")
                .unwrap()
                .enter("failed", None, false);
            ended.progress.get_mut("carol").unwrap().error = Some("no space left".to_owned());
            ended.state = state.to_owned();
            ended.error = error.map(str::to_owned);
            save(&store, &ended);
            finish_run_job(&db, &ended).unwrap();
            // A late save leaves a finished job as it ended.
            save_meter(&db, &store, &ended.id).unwrap();
            let row = jobs::get_job(&db, ended.job.as_deref().unwrap())
                .unwrap()
                .unwrap();
            assert_eq!(row.status, status, "{state}");
            assert_eq!(row.error.as_deref(), error, "{state}");
            let why = error.map(|_| "no space left");
            assert_eq!(
                json!(row.detail.get("failure"))["detail"]["accounts"]["carol"],
                json!(why)
            );
            assert_eq!(
                row.detail["result"],
                json!({ "state": state, "moved": 1, "failed": 1, "accounts": 2,
                        "session": { "state": state }, "summary": { "state": state } })
            );
            let meter: progress::Progress =
                serde_json::from_value(row.detail["meter"].clone()).unwrap();
            assert_eq!(
                (meter.done, meter.total, meter.item),
                (Some(1), Some(2), None)
            );
        }
        // The first job saw the stop and keeps it.
        finish_run_job(&db, &{
            let mut c = s.clone();
            c.state = "cancelled".into();
            c
        })
        .unwrap();
        let row = jobs::get_job(&db, &id).unwrap().unwrap();
        assert_eq!(
            (row.status, &row.detail["cancelRequested"]),
            (JobStatus::Cancelled, &json!(true))
        );
    }

    #[test]
    fn a_restart_settles_the_jobs_of_runs_it_stopped_and_leaves_a_running_one() {
        let (_dir, store, db) = scratch();
        let mut stopped = running_session(&store);
        stopped.job = Some(open_job(&db, "root", &stopped).unwrap());
        stopped.state = "failed".to_owned();
        stopped.error = Some(sessions::INTERRUPTED.to_owned());
        let mut running = running_session(&store);
        running.job = Some(open_job(&db, "root", &running).unwrap());
        sessions::write_all(&store, &[stopped.clone(), running.clone()]).unwrap();
        assert!(set_running(&running.id, true));
        settle_jobs(&db, &store);
        set_running(&running.id, false);
        let settled = jobs::get_job(&db, stopped.job.as_deref().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(settled.status, JobStatus::Failed);
        assert_eq!(settled.error.as_deref(), Some(sessions::INTERRUPTED));
        assert_eq!(settled.detail["failureClass"], json!("unknown_outcome"));
        let meter: progress::Progress =
            serde_json::from_value(settled.detail["meter"].clone()).unwrap();
        assert!(
            meter
                .steps
                .iter()
                .all(|s| s.state != progress::StepState::Running)
        );
        let kept = jobs::get_job(&db, running.job.as_deref().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(kept.status, JobStatus::Running);
    }

    #[test]
    fn renamed_accounts_carry_their_database_prefix_and_home_paths() {
        assert_eq!(
            rename_prefixed("carol_shop", "carol", "carol2", 64).unwrap(),
            "carol2_shop"
        );
        // A name outside the account's prefix was kept from another panel: it stays as it is.
        for kept in ["carolshop", "dave_shop", "wordpress"] {
            assert_eq!(rename_prefixed(kept, "carol", "carol2", 64).unwrap(), kept);
        }
        assert!(
            rename_prefixed(&format!("carol_{}", "x".repeat(58)), "carol", "carol22", 64).is_err()
        );
        assert_eq!(
            relative_to_home("/home/carol/public_html", "/home/carol").unwrap(),
            "public_html"
        );
        assert_eq!(relative_to_home("/home/carol", "/home/carol").unwrap(), "");
        assert!(relative_to_home("/home/carolx/public_html", "/home/carol").is_err());
        assert!(relative_to_home("/etc", "/home/carol").is_err());
    }
}
