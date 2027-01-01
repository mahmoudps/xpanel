//! cPanel account import: the saved import records, the chunked archive upload, and the account
//! a reviewed plan builds. The agent fetches an archive (`/transfers/cpanel-imports/{id}/fetch`),
//! reads it (`/inspect`) and, once the account is saved and applied, restores its home, databases
//! and certificates (`/restore`); `/sync` brings an imported account up to its source. Each runs
//! as a job of the agent, whose end this module records. A failed import removes only the account
//! it created.

mod applications;
mod carry;
mod cleanup;
mod mail;
mod report;
mod switch;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use axum::http::Method;
use base64::Engine as _;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use xpanel_core::domain_names::{NameClash, name_clash};
use xpanel_core::progress::Outcome;
use xpanel_core::{Account, DomainKind, ErrorCode, Limit, SiteType, XpanelError, msgid};
use xpanel_db::repos::jobs::{self, JobStatus};
use xpanel_state::validate::panel_config_revision;
use xpanel_state::{
    DatabaseGrant, DnsRecord, DnsZoneState, DomainPatch, DomainRedirect, MutationOptions,
    NewAccount, NewDatabaseUser, NewDomain, NewServiceUser, ServiceUserServices, StateStore,
    StoredServiceUser,
};

pub(crate) use report::{has_mailboxes, report};
pub(crate) use switch::{plan as switch_plan, switch};

use crate::routes::{ApiError, CallerContext};
use crate::{AppState, default_php_settings, parse_mail_auth_options, provision_default_zone};

const DOC: &str = "transfers/cpanel-imports.json";
const UPLOAD_DIR: &str = "transfers/cpanel";
pub(crate) const CHUNK_BYTES: u64 = 4 * 1024 * 1024;
pub(crate) const UPLOAD_MAX_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_IMPORTS: usize = 500;
/// The most accounts one SSH fetch queues: as many as there is a record for.
const MAX_BATCH: usize = MAX_IMPORTS;
const SYNC_REVIEW: &str = "the sync may have changed the account; verify it stopped and undo any partial changes before retrying";
const SWITCHED: &str = "the account runs on this server now: a sync would put the old server's files and databases in place of what was written here; switch it back first";
const JOB_INTERRUPTED: &str = "the panel restarted before this import ended; its import record says what was left and what to do";
const UNSAVED: &str = "the import record could not be saved; review the account before you go on";
const CRON_COMMENT: &str = "Imported from the old server; review before enabling";

/// Serializes every read-modify-write of the import records in this process.
static DOC_LOCK: Mutex<()> = Mutex::new(());
/// Imports whose archive read or restore runs in this process now.
static RUNNING: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

fn invalid(message: impl Into<String>) -> XpanelError {
    XpanelError::new(ErrorCode::Validation, message)
}

fn unchanged(code: ErrorCode, message: impl Into<String>) -> XpanelError {
    XpanelError::with_detail(
        code,
        message,
        [("stateChanged".to_owned(), json!(false))].into(),
    )
}

/// An item this server does not take, as the reason to name it by: the import leaves it out and goes
/// on. A failure of the server itself is an error still.
fn taken<T>(made: xpanel_core::Result<T>) -> xpanel_core::Result<Result<T, String>> {
    match made {
        Ok(made) => Ok(Ok(made)),
        Err(e)
            if matches!(
                e.code,
                ErrorCode::Validation
                    | ErrorCode::Conflict
                    | ErrorCode::LimitExceeded
                    | ErrorCode::NotFound
            ) =>
        {
            Ok(Err(e.message))
        }
        Err(e) => Err(e),
    }
}

/// Makes a moved login with the name it signed in with by FTP at its source, or without that name
/// and with the reason when it is not free here.
pub(crate) fn create_moved_login(
    store: &StateStore,
    new: NewServiceUser,
    opts: &MutationOptions,
) -> xpanel_core::Result<(StoredServiceUser, Option<String>)> {
    match store.create_service_user(&new, opts) {
        Err(e) if e.detail.get("field").is_some_and(|f| f == "ftpLogin") => {
            let unnamed = NewServiceUser {
                ftp_login: None,
                ..new
            };
            Ok((store.create_service_user(&unnamed, opts)?, Some(e.message)))
        }
        made => made.map(|made| (made, None)),
    }
}

fn running(id: &str) -> bool {
    RUNNING.lock().is_ok_and(|r| r.contains(id))
}

/// Forgets a run this request started but that never reached its background task.
pub(crate) fn stop(id: &str) {
    set_running(id, false);
}

fn set_running(id: &str, on: bool) {
    if let Ok(mut r) = RUNNING.lock() {
        if on {
            r.insert(id.to_owned());
        } else {
            r.remove(id);
        }
    }
}

fn read_all(store: &StateStore) -> xpanel_core::Result<Vec<Value>> {
    let doc: Value = store
        .server_settings()
        .read_or_default(DOC, json!({ "imports": [] }))?;
    Ok(doc["imports"].as_array().cloned().unwrap_or_default())
}

/// Hold the import document lock through the account write so a sync cannot
/// begin after the check. Neither the record nor the archive is removed.
pub(crate) fn with_idle_account<T>(
    store: &StateStore,
    aid: &str,
    change: impl FnOnce() -> xpanel_core::Result<T>,
) -> xpanel_core::Result<T> {
    let _guard = DOC_LOCK
        .lock()
        .map_err(|_| unchanged(ErrorCode::ServiceUnavailable, "the import records are busy"))?;
    for rec in read_all(store)?
        .iter()
        .filter(|r| r["createdAccountId"] == aid)
    {
        if rec["state"] != "imported"
            || rec["syncReviewRequired"] == true
            || rec["id"].as_str().is_none_or(running)
        {
            return Err(unchanged(
                ErrorCode::Conflict,
                "the account import needs review",
            ));
        }
    }
    change()
}

fn retained_import_counts(
    store: &StateStore,
    imports: &[Value],
) -> xpanel_core::Result<std::collections::BTreeMap<String, usize>> {
    let mut kept = std::collections::BTreeMap::new();
    if !imports.is_empty() {
        for account in store
            .list_stored_accounts(None)?
            .into_iter()
            .filter(|a| a.trash.is_some())
        {
            let count = imports
                .iter()
                .filter(|r| r["createdAccountId"] == account.id)
                .count();
            if count > 0 {
                kept.insert(account.id, count);
            }
        }
    }
    Ok(kept)
}

pub(crate) fn retained(
    store: &StateStore,
) -> xpanel_core::Result<std::collections::BTreeMap<String, usize>> {
    retained_import_counts(store, &read_all(store)?)
}

fn ensure_available(store: &StateStore, rec: &Value) -> xpanel_core::Result<()> {
    if let Some(id) = rec["createdAccountId"].as_str()
        && store
            .get_account_by_id(id)?
            .is_some_and(|a| a.trash.is_some())
    {
        return Err(unchanged(
            ErrorCode::Conflict,
            "restore the account from the trash first",
        ));
    }
    Ok(())
}

fn write_all(store: &StateStore, imports: &[Value]) -> xpanel_core::Result<()> {
    store
        .server_settings()
        .write_json(DOC, &json!({ "version": 1, "imports": imports }))
}

/// Runs `f` on the record `id` under the record lock and saves what it returns.
fn update<T>(
    store: &StateStore,
    id: &str,
    f: impl FnOnce(&mut Value) -> xpanel_core::Result<T>,
) -> xpanel_core::Result<T> {
    let _guard = DOC_LOCK.lock().map_err(|_| {
        XpanelError::new(ErrorCode::ServiceUnavailable, "the import records are busy")
    })?;
    let mut imports = read_all(store)?;
    let rec = imports
        .iter_mut()
        .find(|r| r["id"] == id)
        .ok_or_else(|| unchanged(ErrorCode::NotFound, "cPanel import not found"))?;
    let out = f(rec)?;
    rec["updatedAt"] = json!(crate::session::now_iso_utc());
    let settled = match rec["state"].as_str() {
        // The run of an account that is moved goes on from its review to its import.
        Some("review") => rec["importWith"].is_null(),
        Some("failed" | "imported") => true,
        _ => false,
    };
    if settled && rec["seconds"].is_null() {
        rec["seconds"] = json!(rec["startedAt"].as_str().and_then(seconds_since));
    }
    write_all(store, &imports)?;
    // A run ends with the record that settles it, under the same lock, so a reader that sees the
    // settled state never finds the run still marked as running.
    if settled {
        set_running(id, false);
    }
    Ok(out)
}

fn seconds_since(at: &str) -> Option<i64> {
    let began = OffsetDateTime::parse(at, &Rfc3339).ok()?;
    Some((OffsetDateTime::now_utc() - began).whole_seconds().max(0))
}

/// Refuses `more` records past the limit. An in-place migration's records are its run's and take
/// no place.
fn has_place(imports: &[Value], more: usize) -> xpanel_core::Result<()> {
    let kept = imports
        .iter()
        .filter(|r| r["origin"] != inplace::ORIGIN)
        .count();
    if kept + more <= MAX_IMPORTS {
        return Ok(());
    }
    Err(XpanelError::new(
        ErrorCode::LimitExceeded,
        format!("at most {MAX_IMPORTS} cPanel imports are kept; discard old ones first"),
    ))
}

fn revision(rec: &Value) -> String {
    panel_config_revision("cpanel-import", rec)
}

fn project(rec: &Value) -> Value {
    let mut out = rec.clone();
    if let Some(result) = out.get_mut("result").and_then(Value::as_object_mut) {
        result.remove("_mainInbox");
    }
    // A record of an earlier release can hold web server lines of the source with a secret in them.
    if let Some(rec) = out.as_object_mut() {
        rec.remove("sourceFacts");
    }
    // A password hash stays in the record for the build and never reaches a page. A record not
    // inspected yet keeps its plan as it is (`null`).
    if let Some(plan) = out.get_mut("plan").and_then(Value::as_object_mut) {
        plan.remove("siteLines");
        // The values of an application's variables can be secrets; their names are shown.
        let apps = plan.get_mut("applications").and_then(Value::as_array_mut);
        for app in apps.into_iter().flatten().filter_map(Value::as_object_mut) {
            app.remove("env");
        }
        for list in ["dbUsers", "mailboxes", "ftpAccounts"] {
            for user in plan
                .get_mut(list)
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
            {
                if let Some(u) = user.as_object_mut() {
                    u.remove("authString");
                }
            }
        }
        if let Some(a) = plan.get_mut("account").and_then(Value::as_object_mut) {
            a.remove("authString");
        }
    }
    if out["domain"].is_null() {
        out["domain"] = rec["plan"]["account"]["primaryDomain"].clone();
    }
    let notices = out.get_mut("unmapped").and_then(Value::as_array_mut);
    report::name_missing(notices.into_iter().flatten());
    out["revision"] = json!(revision(rec));
    out["running"] = json!(rec["id"].as_str().is_some_and(running));
    out
}

/// A finished import as the workspace lists it. Its plan was carried out and its mapping belongs to
/// the report: with hundreds of accounts they would be most of the page's answer.
fn listed(rec: &Value) -> Value {
    let mut out = project(rec);
    if rec["state"] != "imported" {
        return out;
    }
    if let Some(plan) = out.get_mut("plan").and_then(Value::as_object_mut) {
        plan.retain(|k, _| matches!(k.as_str(), "format" | "cleanup" | "mail" | "mailboxes"));
    }
    if let Some(result) = out.get_mut("result").and_then(Value::as_object_mut) {
        result.remove("mapping");
        result.remove("checks");
        result.insert("notArrived".to_owned(), json!(report::failed(rec)));
    }
    if let Some(sync) = out.get_mut("lastSync").and_then(Value::as_object_mut) {
        sync.remove("checks");
    }
    out
}

/// The records for the transfer workspace, newest first. An archive read or restore that no
/// longer runs in this process (the API restarted) is recorded as failed, never left pending. An
/// in-place migration's records are its run's: the run goes on with them and shows them.
pub(crate) fn list(store: &StateStore) -> xpanel_core::Result<Vec<Value>> {
    let _guard = DOC_LOCK.lock().map_err(|_| {
        XpanelError::new(ErrorCode::ServiceUnavailable, "the import records are busy")
    })?;
    let mut imports = read_all(store)?;
    let mut changed = false;
    for rec in imports
        .iter_mut()
        .filter(|r| r["origin"] != inplace::ORIGIN)
    {
        // After dispatch a lost response cannot tell us whether extraction started.
        if rec["state"] == "syncing" && !rec["id"].as_str().is_some_and(running) {
            rec["state"] = json!("imported");
            rec["syncReviewRequired"] = json!(true);
            rec["syncError"] = json!(SYNC_REVIEW);
            changed = true;
            continue;
        }
        let pending = matches!(
            rec["state"].as_str(),
            Some("queued" | "fetching" | "inspecting" | "importing")
        );
        if pending && !rec["id"].as_str().is_some_and(running) {
            let was = rec["state"].as_str().unwrap_or_default().to_owned();
            rec["state"] = json!("failed");
            rec["error"] = json!(if was == "queued" && rec["plan"].is_object() {
                msgid("the import had not started when the panel restarted; start it again")
            } else if was == "queued" {
                msgid("the panel restarted before its turn; fetch it again")
            } else if was == "importing" {
                msgid(
                    "the import stopped when the panel restarted and left the account unfinished; delete that account here, then move it again",
                )
            } else if was == "fetching" {
                msgid("fetching the archive stopped when the panel restarted; fetch it again")
            } else {
                msgid(
                    "reading the archive stopped when the panel restarted; discard it and upload it again",
                )
            });
            rec["updatedAt"] = json!(crate::session::now_iso_utc());
            changed = true;
        }
    }
    if changed {
        write_all(store, &imports)?;
    }
    let accounts = if imports.is_empty() {
        Vec::new()
    } else {
        store.list_stored_accounts(None)?
    };
    let in_trash = |rec: &Value| {
        accounts
            .iter()
            .any(|a| a.trash.is_some() && rec["createdAccountId"] == a.id)
    };
    let mut out: Vec<Value> = imports
        .iter()
        .filter(|rec| rec["origin"] != inplace::ORIGIN && !in_trash(rec))
        .map(|rec| {
            let mut out = listed(rec);
            // A finished import names the account it made while that one is here.
            if server_move::is_done(rec) && server_move::created(rec, &accounts).is_none() {
                out["createdAccountId"] = Value::Null;
            }
            out
        })
        .collect();
    out.sort_by(|a, b| b["createdAt"].as_str().cmp(&a["createdAt"].as_str()));
    Ok(out)
}

fn part_rel(id: &str) -> String {
    format!("{UPLOAD_DIR}/{id}.part")
}

fn archive_rel(id: &str) -> String {
    format!("{UPLOAD_DIR}/{id}.tar.gz")
}

/// What the host keeps beside the archive: the source server's words of the account, what the last restore or sync did,
/// and the contacts of the source's webmail.
fn beside_rel(id: &str) -> [String; 3] {
    ["facts", "done", "webmail"].map(|what| format!("{UPLOAD_DIR}/{id}.{what}.json"))
}

fn io_err(e: std::io::Error) -> XpanelError {
    XpanelError::new(
        ErrorCode::ServiceUnavailable,
        format!("the upload could not be stored: {e}"),
    )
}

fn only_keys(body: &Value, allowed: &[&str]) -> xpanel_core::Result<()> {
    let obj = body
        .as_object()
        .ok_or_else(|| invalid("a JSON object is required"))?;
    match obj.keys().find(|k| !allowed.contains(&k.as_str())) {
        Some(k) => Err(invalid(format!("unsupported field {k}"))),
        None => Ok(()),
    }
}

fn target_username(body: &Value) -> xpanel_core::Result<Option<String>> {
    match body.get("targetUsername") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.trim().is_empty() => Ok(None),
        Some(Value::String(s)) => xpanel_os::validate::validate_username(s.trim()).map(Some),
        Some(_) => Err(invalid("targetUsername must be a string")),
    }
}

/// `transfers.cpanel_imports.create`: a record waiting for its archive. With `inbox`, the archive
/// is a file root already placed in the server's inbox folder, and the host takes it from there.
pub(crate) fn create(
    store: &StateStore,
    caller: &CallerContext,
    body: &Value,
) -> xpanel_core::Result<Value> {
    only_keys(body, &["filename", "bytes", "targetUsername", "inbox"])?;
    let inbox = match &body["inbox"] {
        Value::Null => false,
        Value::Bool(b) => *b,
        _ => return Err(invalid("inbox is true or false")),
    };
    let filename = body["filename"]
        .as_str()
        .map(str::trim)
        .filter(|f| {
            (1..=255).contains(&f.len())
                && !f.contains('/')
                && !f.chars().any(char::is_control)
                && [".tar", ".tar.gz", ".tgz", ".tar.zst", ".tzst"]
                    .iter()
                    .any(|x| f.ends_with(x))
        })
        .ok_or_else(|| {
            invalid("filename must be a .tar, .tar.gz, .tgz, .tar.zst or .tzst file name")
        })?
        .to_owned();
    // An inbox file is measured by the host that takes it; an upload announces its size.
    let bytes = match (inbox, &body["bytes"]) {
        (true, Value::Null) => None,
        (true, _) => return Err(invalid("an inbox file is sent without bytes")),
        (false, b) => Some(
            b.as_u64()
                .filter(|b| (1..=UPLOAD_MAX_BYTES).contains(b))
                .ok_or_else(|| {
                    XpanelError::new(
                        ErrorCode::LimitExceeded,
                        format!("the archive must be 1 to {UPLOAD_MAX_BYTES} bytes"),
                    )
                })?,
        ),
    };
    let target = target_username(body)?;
    let id = Uuid::new_v4().to_string();
    let now = crate::session::now_iso_utc();
    let rec = json!({
        "id": id, "origin": if inbox { "inbox" } else { "upload" }, "filename": filename, "source": null,
        "actor": caller.username(), "createdAt": now, "updatedAt": now,
        "state": if inbox { "fetching" } else { "uploading" },
        "targetUsername": target, "bytes": bytes, "received": 0, "sha256": null, "plan": null,
        "conflicts": [], "unmapped": [], "result": null, "error": null, "createdAccountId": null,
    });
    let _guard = DOC_LOCK.lock().map_err(|_| {
        XpanelError::new(ErrorCode::ServiceUnavailable, "the import records are busy")
    })?;
    let mut imports = read_all(store)?;
    has_place(&imports, 1)?;
    let part = store.server_settings().resolve_rel(&part_rel(&id))?;
    if let Some(dir) = part.parent() {
        xpanel_state::atomic::ensure_state_dir(dir, store.state_gid())?;
    }
    if !inbox {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o640)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&part)
            .map_err(io_err)?;
    }
    imports.push(rec.clone());
    write_all(store, &imports)?;
    if inbox {
        set_running(&id, true);
    }
    Ok(
        json!({ "cpanelImport": project(&rec), "chunkBytes": CHUNK_BYTES, "capabilities": crate::transfer_sessions::capabilities() }),
    )
}

pub(crate) mod inplace;
pub(crate) mod server_move;
pub(crate) mod source_plan;

/// The cPanel users one SSH fetch takes: `cpanelUser` with an optional `targetUsername`, or a
/// list `cpanelUsers` whose accounts keep their names here.
fn fetch_users(body: &Value) -> xpanel_core::Result<Vec<Value>> {
    let Some(list) = body.get("cpanelUsers") else {
        return Ok(vec![body["cpanelUser"].clone()]);
    };
    let list = list
        .as_array()
        .filter(|l| (1..=MAX_BATCH).contains(&l.len()))
        .filter(|_| body.get("cpanelUser").is_none() && body.get("targetUsername").is_none())
        .ok_or_else(|| {
            invalid(format!(
                "cpanelUsers is a list of 1 to {MAX_BATCH} cPanel users, sent without cpanelUser or targetUsername"
            ))
        })?;
    if list
        .iter()
        .map(Value::to_string)
        .collect::<BTreeSet<_>>()
        .len()
        != list.len()
    {
        return Err(invalid("each cPanel user is listed once"));
    }
    Ok(list.clone())
}

/// `transfers.cpanel_imports.fetch`: a record for each archive the host fetches over SSH. The
/// first group is fetched now and the others wait their turn as `queued`.
pub(crate) fn fetch_create(
    store: &StateStore,
    caller: &CallerContext,
    body: &Value,
) -> xpanel_core::Result<Value> {
    // This is the server-computed queue, never the caller's selection.
    let sources = body["sources"]
        .as_array()
        .filter(|v| (1..=MAX_BATCH).contains(&v.len()))
        .ok_or_else(|| invalid("the source inventory is incomplete"))?;
    let workers = body["parallelism"]
        .as_u64()
        .filter(|w| (1..=2).contains(w))
        .ok_or_else(|| invalid("the source inventory is incomplete"))? as usize;
    let target = target_username(body)?;
    let import = &body["importWith"];
    if import.is_object() {
        store.assert_accounts_can_be_created()?;
    }
    let now = crate::session::now_iso_utc();
    let queue = json!(Uuid::new_v4().to_string());
    let _guard = DOC_LOCK.lock().map_err(|_| {
        XpanelError::new(ErrorCode::ServiceUnavailable, "the import records are busy")
    })?;
    let mut imports = read_all(store)?;
    let mut records = Vec::new();
    // What each record is fetched from; nothing for one whose archive is here.
    let mut fetches = Vec::new();
    for (n, source) in sources.iter().enumerate() {
        if import.is_object()
            && let Some(rec) = server_move::requeue(&mut imports, source, import, &queue, &now)?
        {
            records.push(rec);
            fetches.push(Value::Null);
            continue;
        }
        let jobs = server_move::clear_failed(store, &mut imports, source)?;
        let rec = json!({
            "id": Uuid::new_v4().to_string(), "origin": "ssh",
            // Another panel's backup is that panel's own archive, not a cPanel one.
            "filename": match (source["panel"].as_str(), source["cpanelUser"].as_str().unwrap_or_default()) {
                (Some(panel), user) => format!("{panel}-{user}.tar"),
                (None, user) => format!("cpmove-{user}.tar.gz"),
            },
            "domain": body["domains"][n], "queue": queue,
            "source": source["host"], "hostKeyFingerprint": source["hostKeyFingerprint"],
            // Kept so the account can be synced again before the cut-over.
            "ssh": source, "sourceFetchedAt": null, "lastSync": null, "syncError": null,
            "actor": caller.username(), "createdAt": now, "updatedAt": now,
            "state": if n < workers { "fetching" } else { "queued" },
            // Another panel's account name may not be one this server takes.
            "targetUsername": target.clone().or_else(|| source["panel"].is_string()
                .then(|| source["cpanelUser"].as_str().unwrap_or_default().to_owned())),
            "bytes": null, "sha256": null, "plan": null,
            "conflicts": [], "unmapped": [], "result": null, "error": null, "createdAccountId": null,
            "importWith": import, "jobIds": jobs,
        });
        imports.push(rec.clone());
        records.push(rec);
        fetches.push(source.clone());
    }
    has_place(&imports, 0)?;
    let dir = store.server_settings().resolve_rel(UPLOAD_DIR)?;
    xpanel_state::atomic::ensure_state_dir(&dir, store.state_gid())?;
    write_all(store, &imports)?;
    for rec in &records {
        set_running(rec["id"].as_str().unwrap_or_default(), true);
    }
    Ok(json!({
        "cpanelImports": records.iter().map(project).collect::<Vec<_>>(),
        "sources": fetches,
        "capabilities": crate::transfer_sessions::capabilities(),
    }))
}

/// `transfers.cpanel_imports.account`: a record for the archive the host fetches from a cPanel
/// account with that account's own sign-in. The sign-in is never part of `body` or of the record:
/// it goes to the host with the request that needs it, and a sync asks for it again.
pub(crate) fn account_create(
    store: &StateStore,
    caller: &CallerContext,
    body: &Value,
) -> xpanel_core::Result<Value> {
    only_keys(
        body,
        &[
            "host",
            "port",
            "cpanelUser",
            "tlsFingerprint",
            "mode",
            "targetUsername",
        ],
    )?;
    let host = body["host"]
        .as_str()
        .filter(|h| xpanel_core::validation::is_source_host(h))
        .ok_or_else(|| invalid("the source host must be a DNS name or an IPv4 address"))?
        .to_ascii_lowercase();
    let port = match &body["port"] {
        Value::Null => 2083,
        p => p
            .as_u64()
            .filter(|p| (1..=65535).contains(p))
            .ok_or_else(|| invalid("the cPanel port must be 1 to 65535"))?,
    };
    let user = body["cpanelUser"]
        .as_str()
        .filter(|u| xpanel_core::validation::is_cpanel_user(u))
        .ok_or_else(|| invalid(SOURCE_ACCOUNT_INVALID))?;
    let pin = body["tlsFingerprint"]
        .as_str()
        .filter(|p| p.len() == 95 && p.bytes().all(|b| b == b':' || b.is_ascii_hexdigit()))
        .ok_or_else(|| invalid("a confirmed SHA-256 certificate fingerprint is required"))?;
    let mode = body["mode"]
        .as_str()
        .filter(|m| ["backup", "stream"].contains(m))
        .ok_or_else(|| invalid("mode is backup or stream"))?;
    // A cPanel name may not be one this server takes: the review asks for another then.
    let target = target_username(body)?;
    let id = Uuid::new_v4().to_string();
    let now = crate::session::now_iso_utc();
    let rec = json!({
        "id": id, "origin": "account", "filename": format!("backup-{user}.tar.gz"),
        "source": host,
        // Kept so the account can be synced again before the cut-over.
        "account": { "host": host, "port": port, "cpanelUser": user, "tlsFingerprint": pin, "mode": mode },
        "sourceFetchedAt": null, "lastSync": null, "syncError": null,
        "actor": caller.username(), "createdAt": now, "updatedAt": now, "state": "fetching",
        "targetUsername": target, "bytes": null, "sha256": null, "plan": null,
        "conflicts": [], "unmapped": [], "result": null, "error": null, "createdAccountId": null,
    });
    let _guard = DOC_LOCK.lock().map_err(|_| {
        XpanelError::new(ErrorCode::ServiceUnavailable, "the import records are busy")
    })?;
    let mut imports = read_all(store)?;
    has_place(&imports, 1)?;
    let dir = store.server_settings().resolve_rel(UPLOAD_DIR)?;
    xpanel_state::atomic::ensure_state_dir(&dir, store.state_gid())?;
    imports.push(rec.clone());
    write_all(store, &imports)?;
    set_running(&id, true);
    Ok(json!({
        "cpanelImport": project(&rec),
        "capabilities": crate::transfer_sessions::capabilities(),
    }))
}

/// What the host is asked to fetch for an account-origin record: the saved source and the
/// sign-in of this request.
pub(crate) fn account_source(rec: &Value, sign_in: &Value) -> Value {
    let mut source = rec["account"].clone();
    source["method"] = json!("account");
    for key in ["password", "token"] {
        if let Some(v) = sign_in.get(key) {
            source[key] = v.clone();
        }
    }
    source
}

/// Fill each reviewed slot in order. A discarded record never reaches the host. An account that is
/// moved is imported in its slot, so its archive is gone before the next one comes.
pub(crate) async fn fetch_queue(
    state: AppState,
    caller: CallerContext,
    records: &Value,
    sources: Vec<Value>,
    workers: usize,
) {
    use futures::{StreamExt, stream};
    let queue = &records[0]["queue"];
    let ids = list_ref(records).filter_map(|r| r["id"].as_str().map(str::to_owned));
    let failures = &AtomicUsize::new(0);
    stream::iter(ids.zip(sources))
        .for_each_concurrent(workers, |(id, source)| {
            let state = state.clone();
            let caller = caller.clone();
            let queue = queue.clone();
            async move {
                let stopped = failures.load(Ordering::Relaxed) >= server_move::FAILURES_IN_A_ROW;
                let fetches = source.is_object();
                let turn = change(&state, &id, move |rec| {
                    let waits = matches!(rec["state"].as_str(), Some("queued" | "fetching"));
                    // Taken out of this queue, and perhaps put into a later one.
                    if !waits || rec["queue"] != queue {
                        return Ok(false);
                    }
                    if stopped {
                        rec["error"] = json!(server_move::NOT_STARTED);
                    } else {
                        rec["startedAt"] = json!(crate::session::now_iso_utc());
                    }
                    let next = if fetches { "fetching" } else { "review" };
                    rec["state"] = json!(if stopped { "failed" } else { next });
                    Ok(!stopped)
                });
                match turn.await {
                    Some(true) => {}
                    Some(false) => return,
                    None => return set_running(&id, false),
                }
                if fetches && let Ok(started) = start_fetch(&state, &caller, &id, source).await {
                    fetched(state.clone(), caller.clone(), id.clone(), started).await;
                }
                import_read(&state, &caller, &id).await;
                match saved_record(&state, &id) {
                    Ok(rec) if rec["state"] == "failed" => {
                        failures.fetch_add(1, Ordering::Relaxed);
                    }
                    Ok(_) => failures.store(0, Ordering::Relaxed),
                    Err(_) => {}
                }
            }
        })
        .await;
}

/// Imports the account `id` when it was read and is to be imported at once: the PHP versions its
/// sites need come first, and a database that another account of the source brings stays there.
async fn import_read(state: &AppState, caller: &CallerContext, id: &str) {
    // One account at a time takes its names, so each sees what the one before it brought.
    static STARTING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let ready = || {
        let rec = saved_record(state, id).ok()?;
        (rec["state"] == "review" && rec["importWith"].is_object()).then_some(rec)
    };
    let Some(rec) = ready() else {
        return;
    };
    let wanted: BTreeSet<String> = list_ref(&rec["plan"]["phpInstallable"])
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    let extensions = &rec["plan"]["phpExtensions"];
    let php_asked = !wanted.is_empty() || extensions.as_object().is_some_and(|e| !e.is_empty());
    let php =
        crate::transfer_runs::install_php_versions(state, caller, &wanted, extensions, Some(id))
            .await;
    let mut read_again = false;
    let turn = loop {
        let turn = STARTING.lock().await;
        let Some(rec) = ready() else {
            return;
        };
        match server_move::shared_with(&state.store, &rec) {
            Ok(Some(server_move::Holder::AtWork)) => {
                drop(turn);
                tokio::time::sleep(crate::routes::JOB_POLL).await;
            }
            // Read before that account was here: now the review leaves the database there.
            Ok(Some(server_move::Holder::Here)) if !read_again => {
                drop(turn);
                read_again = true;
                change(state, id, |rec| {
                    rec["state"] = json!("inspecting");
                    Ok(())
                })
                .await;
                if let Ok(started) = start_inspect(state, caller, id).await {
                    inspected(state.clone(), caller.clone(), id.to_owned(), started).await;
                }
            }
            _ => break turn,
        }
    };
    if php_asked {
        change(state, id, move |rec| {
            php_installed(rec, &php);
            Ok(())
        })
        .await;
    }
    let Some(rec) = ready() else {
        return;
    };
    let started = start_import(state, caller, id, server_move::import_request(&rec)).await;
    drop(turn);
    match started {
        Ok((_, started)) => {
            restore(state.clone(), caller.clone(), id.to_owned(), started).await;
        }
        Err(e) => {
            change(state, id, move |rec| {
                // An import that got further settled the record with its own reason.
                if rec["state"] == "review" {
                    rec["state"] = json!("failed");
                    rec["error"] = json!(e.message);
                }
                Ok(())
            })
            .await;
        }
    }
}

/// Builds the account of a read import and starts its restore: the reply of the change and the
/// host's, with its job. An account the host does not take is removed again.
pub(crate) async fn start_import(
    state: &AppState,
    caller: &CallerContext,
    id: &str,
    params: Value,
) -> std::result::Result<(Value, Value), ApiError> {
    let saved = state
        .store_mutate(caller, "transfers.cpanel_imports.import", params)
        .await;
    let mut err = match saved {
        Ok(res) => match start_restore(state, caller, id).await {
            Ok(started) => return Ok((res, started)),
            Err(err) => err,
        },
        Err(err) if err.detail.get("stateChanged") == Some(&Value::Bool(true)) => err,
        Err(err) => return Err(err),
    };
    // The account was saved but the host did not apply it or refused its restore: remove it, then
    // say so.
    if !rollback(state, caller, id, err.message.clone()).await {
        stop(id);
    }
    err.message = format!(
        "{}; see the import record for whether the partial account was removed",
        err.message
    );
    err.detail
        .insert("verificationRequired".to_owned(), Value::Bool(true));
    Err(err)
}

/// The received archive can change even if the account never accepts its contents.
fn record_archive(rec: &mut Value, got: &Value) {
    rec["bytes"] = got["bytes"].clone();
    rec["sha256"] = got["sha256"].clone();
    rec["archiveSourceStartedAt"] = got["sourceStartedAt"].clone();
    // A backup the source would not remove after its download, named for the review.
    rec["sourceLeftover"] = got.get("sourceLeftover").cloned().unwrap_or(Value::Null);
}

/// How long one of the host's jobs on an archive may run. The host itself ends a step that stands
/// still; to give up here while a large account still arrives would remove it under the restore.
const HOST_LIMIT: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 3600);

/// Asks the host to run `step` of an import: `fetch`, `inspect`, `restore` or `sync`. What the
/// host can refuse it refuses at once; the step runs as a job, which the reply names.
async fn host_start(
    state: &AppState,
    caller: &CallerContext,
    id: &str,
    step: &str,
    request: Value,
) -> std::result::Result<Value, ApiError> {
    let started = state
        .forward_agent_json(
            Some(caller),
            Method::POST,
            &format!("/transfers/cpanel-imports/{id}/{step}"),
            Some(request),
        )
        .await?;
    if let Some(job) = started.pointer("/job/id").cloned() {
        add_job(state, id, job).await;
    }
    Ok(started)
}

/// The record names its jobs, the current one last: who opens it later follows that one, and
/// together they are the log of the account's move.
pub(crate) async fn add_job(state: &AppState, id: &str, job: Value) {
    change(state, id, |rec| {
        match rec["jobIds"].as_array_mut() {
            Some(jobs) => jobs.push(job),
            None => rec["jobIds"] = json!([job]),
        }
        Ok(())
    })
    .await;
}

/// [`update`] away from the async threads; nothing when the record is gone or was not saved.
async fn change<T: Send + 'static>(
    state: &AppState,
    id: &str,
    f: impl FnOnce(&mut Value) -> xpanel_core::Result<T> + Send + 'static,
) -> Option<T> {
    let (store, id) = (state.store.clone(), id.to_owned());
    let changed = tokio::task::spawn_blocking(move || update(&store, &id, f)).await;
    changed.ok()?.ok()
}

/// Starts a fetch or a read, which leave a failed record behind when the host refuses them.
async fn start_or_fail(
    state: &AppState,
    caller: &CallerContext,
    id: &str,
    step: &str,
    request: Value,
) -> std::result::Result<Value, ApiError> {
    let started = host_start(state, caller, id, step, request).await;
    if let Err(e) = &started
        && !record_failure(&state.store, id, &e.message)
    {
        stop(id);
    }
    started
}

/// The kinds of the host's import jobs. This process ends their rows, because an import ends with
/// its record: the host's part leaves the row running with `detail.ended`.
const JOB_KINDS: &str = "restore.cpanel-import";

/// Ends the job `started` as the record of import `id` settled, for the pages and commands that
/// follow it: failed with the record's own reason, or done. A record still in a state of `working`
/// was not settled; in any other it may have gone on already, such as from its review to an import.
/// `code` is what the reason answers when the host's part of the job had already succeeded.
async fn end_job(
    state: &AppState,
    started: &Value,
    id: &str,
    working: &[&str],
    code: Option<ErrorCode>,
) {
    let Some(job) = started.pointer("/job/id").and_then(Value::as_str) else {
        return;
    };
    let ended = match saved_record(state, id) {
        Ok(rec) => {
            let now = rec["state"].as_str().unwrap_or_default();
            if working.contains(&now) {
                Err(UNSAVED.to_owned())
            } else if let Some(why) = rec[if now == "failed" {
                "error"
            } else {
                "syncError"
            }]
            .as_str()
            {
                Err(why.to_owned())
            } else {
                Ok(rec["state"].clone())
            }
        }
        Err(e) => Err(e.message),
    };
    close_job(state, job, ended, code).await;
}

/// Ends the row of job `id` once the host's part of it has ended.
async fn close_job(
    state: &AppState,
    id: &str,
    ended: std::result::Result<Value, String>,
    code: Option<ErrorCode>,
) {
    let Some(db) = state.db.as_deref() else {
        return;
    };
    let detail = loop {
        match jobs::get_job(db, id) {
            Ok(Some(row)) if !matches!(row.status, JobStatus::Queued | JobStatus::Running) => {
                return;
            }
            Ok(Some(row)) if row.detail.contains_key("ended") => break row.detail,
            Ok(None) => return,
            // The host still works on it, or the table is busy.
            _ => tokio::time::sleep(crate::routes::JOB_POLL).await,
        }
    };
    let (outcome, why, extra) = match ended {
        _ if detail["ended"] == "cancelled" => (Outcome::Cancelled, None, vec![]),
        Ok(record) => {
            let mut result = detail.get("result").cloned().unwrap_or_else(|| json!({}));
            // Over the start reply's own view of the record, which was still at work.
            result["cpanelImport"] = json!({ "state": record });
            (Outcome::Succeeded, None, vec![("result", result)])
        }
        Err(why) => {
            let own = code.map(|c| json!({ "code": c, "status": c.http_status() }));
            let failure = detail.get("failure").cloned().or(own).map(|mut failure| {
                failure["message"] = json!(why);
                ("failure", failure)
            });
            (Outcome::Failed, Some(why), failure.into_iter().collect())
        }
    };
    if let Err(e) = crate::transfer_runs::end_job(db, id, None, outcome, why.as_deref(), &extra) {
        tracing::warn!(job = %id, "an import's job was not ended: {}", e.message);
    }
}

/// Ends the import jobs a restart of the panel left open: nothing finishes them, whatever the
/// host's part of them still does.
pub(crate) fn settle_jobs(state: &AppState) {
    let Some(db) = state.db.as_deref() else {
        return;
    };
    let open = jobs::JobQuery {
        status: Some(JobStatus::Running),
        kind_prefix: Some(JOB_KINDS.to_owned()),
        limit: Some(500),
        ..jobs::JobQuery::default()
    };
    match jobs::list_jobs(db, &open) {
        Ok(rows) => {
            for row in rows {
                let state = state.clone();
                tokio::spawn(async move {
                    close_job(&state, &row.id, Err(JOB_INTERRUPTED.to_owned()), None).await;
                });
            }
        }
        Err(e) => tracing::warn!("the interrupted import jobs were not read: {}", e.message),
    }
}

/// Has the host fetch the archive over the pinned SSH connection; [`fetched`] finishes the job.
pub(crate) async fn start_fetch(
    state: &AppState,
    caller: &CallerContext,
    id: &str,
    source: Value,
) -> std::result::Result<Value, ApiError> {
    start_or_fail(state, caller, id, "fetch", source).await
}

/// Waits for the fetch job `started`, then reads the archive exactly like an uploaded one.
pub(crate) async fn fetched(state: AppState, caller: CallerContext, id: String, started: Value) {
    let answer = crate::routes::job_outcome(&state, &caller, &started, HOST_LIMIT).await;
    let store = state.store.clone();
    let id_c = id.clone();
    let stored = tokio::task::spawn_blocking(move || match answer {
        Ok(got) => update(&store, &id_c, |rec| {
            record_archive(rec, &got);
            rec["state"] = json!("inspecting");
            Ok(())
        })
        .is_ok(),
        Err(e) => {
            record_failure(&store, &id_c, &e.message);
            false
        }
    })
    .await
    .unwrap_or(false);
    let mut unread = None;
    if !stored {
        set_running(&id, false);
    } else {
        unread = match start_inspect(&state, &caller, &id).await {
            Ok(read) => inspected(state.clone(), caller, id.clone(), read).await,
            Err(e) => Some(e),
        };
    }
    // The archive came whole, so a reader that refuses it speaks of the file, not of the request.
    let code = unread.map(|e| {
        if e.status.is_server_error() {
            ErrorCode::ServiceUnavailable
        } else {
            ErrorCode::PreconditionFailed
        }
    });
    end_job(&state, &started, &id, &["fetching", "inspecting"], code).await;
}

fn sha256_file(path: &std::path::Path) -> xpanel_core::Result<String> {
    let mut f = std::fs::File::open(path).map_err(io_err)?;
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(io_err)?;
        if n == 0 {
            return Ok(hex::encode(hash.finalize()));
        }
        hash.update(&buf[..n]);
    }
}

/// `transfers.cpanel_imports.put`: appends one chunk at its exact offset. The last chunk seals
/// the archive and starts its read (`complete: true`).
pub(crate) fn put(store: &StateStore, params: &Value) -> xpanel_core::Result<Value> {
    let id = params["id"].as_str().unwrap_or_default().to_owned();
    let body = &params["body"];
    only_keys(body, &["offset", "data"])?;
    let offset = body["offset"]
        .as_u64()
        .ok_or_else(|| invalid("offset is required"))?;
    let encoded = body["data"]
        .as_str()
        .filter(|d| !d.is_empty() && d.len() as u64 <= CHUNK_BYTES.div_ceil(3) * 4)
        .ok_or_else(|| invalid("data must be one base64 chunk of at most 4 MiB"))?;
    let data = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| invalid("data is not base64"))?;
    let part = store.server_settings().resolve_rel(&part_rel(&id))?;
    let (complete, rec) = update(store, &id, |rec| {
        if rec["state"] != "uploading" {
            return Err(unchanged(
                ErrorCode::Conflict,
                "this import is not waiting for archive data",
            ));
        }
        let total = rec["bytes"].as_u64().unwrap_or(0);
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&part)
            .map_err(io_err)?;
        let size = f.metadata().map_err(io_err)?.len();
        if size != offset {
            let mut e = unchanged(
                ErrorCode::Conflict,
                format!("the upload continues at byte {size}"),
            );
            e.detail.insert("received".to_owned(), json!(size));
            return Err(e);
        }
        if size + data.len() as u64 > total {
            return Err(unchanged(
                ErrorCode::Validation,
                "the chunk runs past the announced archive size",
            ));
        }
        f.write_all(&data).map_err(io_err)?;
        f.sync_data().map_err(io_err)?;
        let received = size + data.len() as u64;
        rec["received"] = json!(received);
        if received < total {
            return Ok((false, rec.clone()));
        }
        rec["sha256"] = json!(sha256_file(&part)?);
        std::fs::rename(
            &part,
            store.server_settings().resolve_rel(&archive_rel(&id))?,
        )
        .map_err(io_err)?;
        rec["state"] = json!("inspecting");
        set_running(&id, true);
        Ok((true, rec.clone()))
    })?;
    Ok(json!({
        "received": rec["received"],
        "complete": complete,
        "cpanelImport": project(&rec),
        "capabilities": crate::transfer_sessions::capabilities(),
    }))
}

/// Who already uses the archive's account name, one of its domains or one of its database names
/// here; an import read before `id` and not built yet holds its names too.
pub(crate) fn conflicts(
    store: &StateStore,
    id: &str,
    plan: &Value,
) -> xpanel_core::Result<Vec<Value>> {
    let mut out = Vec::new();
    let username = plan["account"]["username"].as_str().unwrap_or_default();
    if store.get_account(username)?.is_some() {
        out.push(json!({ "kind": "username", "value": username }));
    } else if let Some((_, name)) = store.mariadb_name_under(username, None)? {
        out.push(json!({ "kind": "username", "value": username, "heldBy": name }));
    }
    let existing = store.list_domains(None)?;
    for name in list_ref(&plan["domains"]).filter_map(|d| d["name"].as_str()) {
        let taken = existing.iter().any(|d| {
            matches!(
                name_clash(name, &d.name),
                Some(NameClash::Same | NameClash::Www)
            )
        });
        if taken {
            out.push(json!({ "kind": "domain", "value": name }));
        }
    }
    let earlier: Vec<Value> = read_all(store)?
        .into_iter()
        .take_while(|r| r["id"] != id)
        .filter(|r| matches!(r["state"].as_str(), Some("review" | "importing")))
        .map(|r| r["plan"].clone())
        .collect();
    out.extend(crate::server_databases::plan_name_conflicts(
        store, plan, &earlier,
    )?);
    Ok(out)
}

/// Settles a record as failed; false when the record could not be written.
fn record_failure(store: &StateStore, id: &str, message: &str) -> bool {
    update(store, id, |rec| {
        rec["state"] = json!("failed");
        rec["error"] = json!(message.chars().take(500).collect::<String>());
        Ok(())
    })
    .is_ok()
}

/// Has the host read the sealed archive; [`inspected`] saves its plan for review.
pub(crate) async fn start_inspect(
    state: &AppState,
    caller: &CallerContext,
    id: &str,
) -> std::result::Result<Value, ApiError> {
    let rec = saved_record(state, id).unwrap_or_default();
    let mut request = json!({ "targetUsername": rec["targetUsername"] });
    let store = state.store.clone();
    let moved = tokio::task::spawn_blocking(move || server_move::moved_databases(&store, &rec));
    if let Ok(Ok(moved)) = moved.await
        && !moved.is_empty()
    {
        request["movedDatabases"] = json!(moved);
    }
    start_or_fail(state, caller, id, "inspect", request).await
}

/// Waits for the read job `started` and saves the archive's plan for review, or answers why the
/// host did not read it.
pub(crate) async fn inspected(
    state: AppState,
    caller: CallerContext,
    id: String,
    started: Value,
) -> Option<ApiError> {
    let answer = async {
        crate::routes::job_outcome(&state, &caller, &started, HOST_LIMIT).await?;
        let path = format!("/transfers/cpanel-imports/{id}/inspect");
        state
            .forward_agent_json(Some(&caller), Method::GET, &path, None)
            .await
    }
    .await;
    let unread = answer.as_ref().err().cloned();
    // An unknown PHP state leaves the review without PHP warnings rather than guessing.
    let observed = match &answer {
        Ok(_) => state
            .forward_agent_json(Some(&caller), Method::GET, "/host/php/manage", None)
            .await
            .unwrap_or(Value::Null),
        Err(_) => Value::Null,
    };
    let store = state.store.clone();
    let id_c = id.clone();
    // A settled record ends the run under the records' lock (see `update`); clearing the mark
    // after that could end a run started since, such as an import begun as the review appears.
    let settled = tokio::task::spawn_blocking(move || match answer {
        Ok(mut read) => {
            let default = default_php_settings(&store).version;
            php_warnings(&mut read, &observed, &default);
            let found = conflicts(&store, &id_c, &read["plan"])
                .and_then(|found| name_warnings(&store, &mut read).map(|()| found))
                .and_then(|found| limits_warning(&store, &mut read).map(|()| found))
                .and_then(|found| password_warning(&store, &mut read).map(|()| found));
            let saved = update(&store, &id_c, |rec| {
                if read["sha256"] != rec["sha256"] || read["bytes"] != rec["bytes"] {
                    rec["state"] = json!("failed");
                    rec["error"] = json!("the archive on the server differs from the upload");
                    return Ok(());
                }
                rec["plan"] = read["plan"].clone();
                rec["unmapped"] = read["unmapped"].clone();
                rec["source"] = read["plan"]["sourceUsername"].clone();
                rec["targetUsername"] = read["plan"]["account"]["username"].clone();
                match &found {
                    Ok(c) => {
                        rec["conflicts"] = json!(c);
                        rec["state"] = json!("review");
                    }
                    Err(e) => {
                        rec["state"] = json!("failed");
                        rec["error"] = json!(e.message);
                    }
                }
                Ok(())
            });
            if let Err(e) = &saved {
                tracing::error!(error = ?e, "saving the cPanel archive review failed");
            }
            saved.is_ok()
        }
        Err(e) => record_failure(&store, &id_c, &e.message),
    })
    .await
    .unwrap_or(false);
    if !settled {
        set_running(&id, false);
    }
    end_job(&state, &started, &id, &["inspecting"], None).await;
    unread
}

/// `transfers.cpanel_imports.discard`: removes a record that is not running, and its archive.
pub(crate) fn discard(store: &StateStore, params: &Value) -> xpanel_core::Result<Value> {
    let id = params["id"].as_str().unwrap_or_default();
    let _guard = DOC_LOCK.lock().map_err(|_| {
        XpanelError::new(ErrorCode::ServiceUnavailable, "the import records are busy")
    })?;
    let mut imports = read_all(store)?;
    let at = imports
        .iter()
        .position(|r| r["id"] == id)
        .ok_or_else(|| unchanged(ErrorCode::NotFound, "cPanel import not found"))?;
    check_revision(&imports[at], &params["body"])?;
    ensure_available(store, &imports[at])?;
    // A queued fetch has not started: removing it takes it out of the queue, which skips it.
    let queued = imports[at]["state"] == "queued";
    if running(id) && !queued {
        return Err(unchanged(
            ErrorCode::Conflict,
            "this import is running; wait for it to finish",
        ));
    }
    imports.remove(at);
    set_running(id, false);
    remove_archive(store, id)?;
    write_all(store, &imports)?;
    Ok(json!({ "discarded": true, "capabilities": crate::transfer_sessions::capabilities() }))
}

/// Removes the archive of each import whose account was read back whole. The record stays with its
/// result, and a sync fetches an archive of its own. Any other import keeps its archive.
pub(crate) async fn release_archives(store: &StateStore) {
    let store = store.clone();
    let released = tokio::task::spawn_blocking(move || release(&store)).await;
    if let Ok(Err(e)) = released {
        tracing::warn!(
            "the archives of finished imports were not removed: {}",
            e.message
        );
    }
}

fn release(store: &StateStore) -> xpanel_core::Result<()> {
    let _guard = DOC_LOCK.lock().map_err(|_| {
        XpanelError::new(ErrorCode::ServiceUnavailable, "the import records are busy")
    })?;
    for rec in read_all(store)? {
        let id = rec["id"].as_str().unwrap_or_default();
        if rec["state"] == "imported"
            && rec["syncReviewRequired"] != true
            && !running(id)
            && report::arrived(&rec)
        {
            remove_archive(store, id)?;
        }
    }
    Ok(())
}

/// An archive is no setting: the store's own removal would first copy all of it into memory.
fn remove_archive(store: &StateStore, id: &str) -> xpanel_core::Result<()> {
    let archive = [part_rel(id), archive_rel(id)];
    for rel in archive.into_iter().chain(beside_rel(id)) {
        match std::fs::remove_file(store.server_settings().resolve_rel(&rel)?) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(XpanelError::new(
                    ErrorCode::ServiceUnavailable,
                    format!("the archive could not be removed: {e}"),
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

fn check_revision(rec: &Value, body: &Value) -> xpanel_core::Result<()> {
    if body["expectedRevision"].as_str() != Some(revision(rec).as_str()) {
        return Err(unchanged(
            ErrorCode::Conflict,
            "the import changed since it was loaded; reload and try again",
        ));
    }
    Ok(())
}

fn limit_of(v: &Value) -> Limit {
    serde_json::from_value(v.clone()).unwrap_or(Limit::Unlimited)
}

/// A mailbox's quota: `quotaMb`, else `quotaBytes` in whole MiB up, else no limit.
fn mailbox_quota(m: &Value) -> Limit {
    match (m.get("quotaMb"), m["quotaBytes"].as_u64()) {
        (Some(mb), _) if !mb.is_null() => limit_of(mb),
        (_, Some(bytes)) => Limit::Bounded(bytes.div_ceil(1024 * 1024).max(1)),
        _ => Limit::Unlimited,
    }
}

/// What an import made beside the account, removed again when the import does not happen.
#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Made {
    pub(crate) plan: Option<String>,
    pub(crate) feature_list: Option<String>,
    reseller: Option<String>,
}

impl Made {
    pub(crate) fn undo(&self, store: &StateStore, opts: &MutationOptions) {
        if let Some(p) = &self.plan {
            let _ = store.delete_plan(p, opts);
        }
        if let Some(f) = &self.feature_list {
            let _ = store.delete_feature_list(f, opts);
        }
        if let Some(r) = &self.reseller {
            let _ = store.delete_reseller(r, opts);
        }
    }

    /// [`Made::undo`] of what the record of a failed import names, once its account is gone. A plan
    /// or a reseller that another account has by now stays; no import begins meanwhile.
    pub(crate) fn take_back(store: &StateStore, made: &Value) {
        let _guard = DOC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        serde_json::from_value::<Self>(made.clone())
            .unwrap_or_default()
            .undo(store, &MutationOptions::by_administrator());
    }
}

/// Parents before children; an alias or subdomain names its parent domain.
pub(crate) fn parents_first(domains: Vec<Value>, primary: &str) -> xpanel_core::Result<Vec<Value>> {
    let mut placed = BTreeSet::from([primary.to_owned()]);
    let (mut out, mut rest) = (Vec::new(), domains);
    while !rest.is_empty() {
        let at = rest
            .iter()
            .position(|d| d["parent"].as_str().is_none_or(|p| placed.contains(p)))
            .ok_or_else(|| {
                unchanged(
                    ErrorCode::PreconditionFailed,
                    "a domain in the archive refers to a parent that is not imported",
                )
            })?;
        let d = rest.remove(at);
        placed.insert(d["name"].as_str().unwrap_or_default().to_owned());
        out.push(d);
    }
    Ok(out)
}

/// The account model stores every privilege as ALL PRIVILEGES and has no DELETE HISTORY.
fn grant_privileges(list: &[String]) -> Vec<String> {
    if xpanel_os::db::MARIADB_PRIVILEGES
        .iter()
        .all(|p| list.iter().any(|l| l == p))
    {
        return vec!["ALL PRIVILEGES".to_owned()];
    }
    list.iter()
        .filter(|p| *p != "DELETE HISTORY")
        .cloned()
        .collect()
}

/// A `mysql_native_password` hash as MySQL stores it: `*` and 40 uppercase hex digits.
fn is_native_hash(h: &str) -> bool {
    h.len() == 41
        && h.starts_with('*')
        && h[1..]
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'A'..=b'F'))
}

fn unknown_native_hash() -> xpanel_core::Result<String> {
    xpanel_os::db::mysql_native_password_hash(&crate::auth::random_token_b64url(32))
}

pub(crate) const SOURCE_ACCOUNT_INVALID: &str =
    "the source account name is invalid; give the user name its account list shows";

/// The plan an import names, or `None` for the one its source had.
fn chosen_plan(body: &Value) -> xpanel_core::Result<Option<&str>> {
    let from_source = body.get("planFromSource") == Some(&json!(true));
    let chosen = body["planId"].as_str();
    if from_source == chosen.is_some() {
        return Err(invalid(
            "give planId, or planFromSource true to use the plan the archive names",
        ));
    }
    Ok(chosen)
}

/// Whether the account was read and can be imported: an import that failed after its review kept
/// its archive and starts again from it.
fn is_ready(rec: &Value) -> bool {
    rec["state"] == "review"
        || rec["state"] == "failed" && rec["plan"].is_object() && rec["origin"] != inplace::ORIGIN
}

/// `transfers.cpanel_imports.import`: saves the reviewed account. Nothing is kept when a step
/// fails; the host applies the account after this returns, then the agent restores the archive.
/// An account an in-place migration adopted ([`inplace`]) keeps the uid and home base its record
/// names, and its databases are the ones already on this server.
pub(crate) fn import(store: &StateStore, params: &Value) -> xpanel_core::Result<Value> {
    let id = params["id"].as_str().unwrap_or_default().to_owned();
    let body = &params["body"];
    only_keys(
        body,
        &[
            "expectedRevision",
            "action",
            "planId",
            "planFromSource",
            "cleanup",
            "importMailRouting",
        ],
    )?;
    let chosen = chosen_plan(body)?;
    let from_source = chosen.is_none();
    if let Some(p) = chosen
        && store.get_plan(p)?.is_none()
    {
        return Err(unchanged(ErrorCode::NotFound, "plan not found"));
    }
    let _guard = DOC_LOCK.lock().map_err(|_| {
        XpanelError::new(ErrorCode::ServiceUnavailable, "the import records are busy")
    })?;
    let mut imports = read_all(store)?;
    let rec = imports
        .iter_mut()
        .find(|r| r["id"] == id.as_str())
        .ok_or_else(|| unchanged(ErrorCode::NotFound, "cPanel import not found"))?;
    check_revision(rec, body)?;
    if rec["state"] == "imported" {
        return Err(unchanged(
            ErrorCode::Conflict,
            "this import is done: the account is here",
        ));
    }
    // The queue of a move imports what it has just read, in the same run.
    if !is_ready(rec) || running(&id) && rec["importWith"].is_null() {
        return Err(unchanged(
            ErrorCode::Conflict,
            "only a reviewed import that is not running can be imported",
        ));
    }
    cleanup::select(&mut rec["plan"], body)?;
    mail::select(&mut rec["plan"], body)?;
    let plan = rec["plan"].clone();
    let adopted = inplace::adopted(rec)?;
    if let Some(c) = conflicts(store, &id, &plan)?.first() {
        let kind = c["kind"].as_str().unwrap_or_default();
        let value = c["value"].as_str().unwrap_or_default();
        let message = if let Some(name) = c["heldBy"].as_str() {
            format!(
                "{name}, a MariaDB name another account holds, starts with \"{value}\"; choose another username"
            )
        } else if c["pending"] == true {
            format!(
                "{kind} {value} is in another reviewed backup too; import or remove that one first"
            )
        } else {
            format!("{kind} {value} already exists here")
        };
        return Err(unchanged(ErrorCode::PreconditionFailed, message));
    }
    let acc = &plan["account"];
    let username = acc["username"].as_str().unwrap_or_default().to_owned();
    let primary = acc["primaryDomain"].as_str().unwrap_or_default().to_owned();
    let source_name = plan["sourceUsername"]
        .as_str()
        .unwrap_or(username.as_str())
        .to_owned();
    let opts = MutationOptions::by_administrator();
    let mut report = carry::Report::new(&username);
    let (plan_id, mut created) = match chosen {
        Some(p) => (p.to_owned(), Made::default()),
        // Some sources give an account no plan. A conversion then makes one named after it, and so
        // does a source that states the account's features: another account's plan has its own.
        None => {
            let own = adopted.is_some() || carry::disabled_features(acc).is_some();
            match acc["sourcePlan"].as_str() {
                Some(name) => plan_named(store, name, acc, &opts)?,
                None if own => plan_named(store, &username, acc, &opts)?,
                // Others share this one: the limits of a single source are its account's alone.
                None => plan_named(store, "default", &json!({ "shell": acc["shell"] }), &opts)?,
            }
        }
    };
    let plan_id = plan_id.as_str();
    // What was made for this import goes again when the import does not happen.
    let owner =
        carry::owner(store, acc, &mut report, &opts).inspect_err(|_| created.undo(store, &opts))?;
    if owner.created {
        created.reseller = owner.id.clone();
    }
    let drop_created = || created.undo(store, &opts);
    let chosen_plan = store
        .get_plan(plan_id)?
        .ok_or_else(|| unchanged(ErrorCode::NotFound, "plan not found"))?;
    // A plan of the archive's name that was here already keeps its values; the account keeps
    // its own where they differ.
    let mut limits = if from_source {
        carry::stated_limits(&plan, chosen_plan.caps.php_workers)
    } else {
        BTreeMap::new()
    };
    if from_source {
        let unstated =
            carry::unstated(&chosen_plan.resources, &chosen_plan.caps, &limits).to_string();
        if !unstated.is_empty() {
            let note = format!(
                "limits-not-stated: the old server states no value for these limits; they are those of the plan {}",
                chosen_plan.name
            );
            report.converted("limit", "default", None, &unstated, &note);
        }
    }
    let mut effective = chosen_plan.clone();
    carry::set_limits(
        &mut effective.resources,
        &mut effective.caps,
        &mut effective.default_mailbox_quota_mb,
        &limits,
    );
    if from_source {
        // What the account holds on its source comes along, past its old limits too, which then
        // rise to it.
        let held = shortfalls(&effective.caps, &plan)
            .into_iter()
            .map(|(cap, needed, _)| (cap, needed));
        let used = plan["home"]["usedMb"].as_u64().unwrap_or_default();
        let disk = match effective.resources.disk_mb {
            Limit::Bounded(mb) if used > mb => {
                let room = plan["home"]["roomMb"].as_u64().unwrap_or(used);
                report.converted(
                    "limit",
                    "disk",
                    None,
                    &room.to_string(),
                    &format!("disk-limit-raised: the files take {used} MB, more than the {mb} MB of the plan {}", chosen_plan.name),
                );
                Some(("diskMb", room))
            }
            _ => None,
        };
        limits.extend(held.chain(disk).map(|(key, n)| (key, Limit::Bounded(n))));
    } else if let Some(e) = plan_shortfall(&chosen_plan.name, &effective.caps, &plan) {
        drop_created();
        return Err(e);
    }
    let shell = carry::shell(acc, &source_name, chosen_plan.shell, &mut report);
    let own_limits = carry::overrides(&chosen_plan, &limits);
    let new_account = NewAccount {
        username: username.clone(),
        primary_domain: primary.clone(),
        plan_id: plan_id.to_owned(),
        owner_id: owner.id.clone(),
        contact_email: acc["contactEmail"]
            .as_str()
            .map_or_else(|| format!("{username}@{primary}"), str::to_owned),
        ipv4: crate::resolve_create_ipv4(store, &json!({}), None, plan_id)?,
        ipv6: None,
        extra_ips: None,
        shell,
        home_base: adopted.as_ref().map(|a| a.home_base.clone()),
        php: php_for(
            store,
            &params["_observedPhp"],
            list_ref(&plan["domains"])
                .find(|d| d["name"] == primary.as_str())
                .and_then(|d| d["phpVersion"].as_str()),
        ),
    };
    let made = match &adopted {
        Some(a) => store.create_account_with_uid(&new_account, a.uid, &opts),
        None => store.create_account(&new_account, &opts),
    };
    let (account, _) = made.inspect_err(|_| drop_created())?;
    if source_name == username {
        report.same("account", &source_name, Some(&source_name), &username);
    } else {
        report.converted(
            "account",
            &source_name,
            Some(&source_name),
            &username,
            "account-renamed: this server gives the account another name",
        );
    }
    let built = build(
        store,
        &account,
        &plan,
        params,
        own_limits,
        report,
        adopted.is_some(),
    );
    let summary = match built {
        Ok(s) => s,
        Err(mut e) => {
            // Nothing reached the host yet: taking the saved account back undoes the import.
            if store.delete_account(&account.id, &opts).is_err() {
                e.message = format!(
                    "{}; the partly saved account {username} could not be taken back, review it before retrying",
                    e.message
                );
                e.detail
                    .insert("verificationRequired".to_owned(), json!(true));
                e.detail.insert("stateChanged".to_owned(), json!(true));
            } else {
                drop_created();
                e.detail.insert("stateChanged".to_owned(), json!(false));
            }
            return Err(e);
        }
    };
    rec["state"] = json!("importing");
    rec["createdAccountId"] = json!(account.id);
    rec["made"] = json!(created);
    rec["result"] = summary;
    rec["error"] = Value::Null;
    rec["updatedAt"] = json!(crate::session::now_iso_utc());
    set_running(&id, true);
    let projected = project(rec);
    write_all(store, &imports)?;
    // The account keeps its source password when the archive holds a hash this server reads: the
    // login checks it beside a password nobody knows, and the first login stores it as argon2id.
    let kept = kept_password(&plan["account"]);
    Ok(json!({
        "account": Account::from(&account),
        "cpanelImport": projected,
        "_forcePasswordChange": kept.is_none(),
        "_initialPasswordHash": params["_initialPasswordHash"],
        "_movedPasswordHash": kept,
    }))
}

/// The source password's hash of a planned account or FTP login, when this server reads it.
fn kept_password(item: &Value) -> Option<String> {
    item["authString"]
        .as_str()
        .filter(|h| xpanel_os::service_password::movable(h))
        .map(str::to_owned)
}

/// As [`kept_password`], for a planned mailbox.
fn kept_mail_password(mailbox: &Value) -> Option<String> {
    mailbox["authString"]
        .as_str()
        .filter(|h| xpanel_os::service_password::movable_for_mail(h))
        .map(str::to_owned)
}

/// Where the source sent every request of a planned domain; the state checks the address and
/// the status as it saves the domain.
fn planned_redirect(domain: &Value) -> Option<DomainRedirect> {
    let r = &domain["redirect"];
    Some(DomainRedirect {
        to: r["to"].as_str()?.to_owned(),
        code: u16::try_from(r["code"].as_u64()?).ok()?,
        keep_path: r["keepPath"] == true,
    })
}

/// Each cap the import would pass, with the count it needs and the one allowed.
fn shortfalls(caps: &xpanel_core::PlanCaps, plan: &Value) -> Vec<(&'static str, u64, u64)> {
    let domains = |kind: &str| {
        list_ref(&plan["domains"])
            .filter(|d| d["kind"] == kind)
            .count()
    };
    let mailboxes = list_ref(&plan["mailboxes"]).count();
    // A mailbox that keeps an FTP folder is an FTP login too; the account's own login is none of
    // those the plan counts.
    let own = &plan["sourceUsername"];
    let ftp = list_ref(&plan["ftpAccounts"])
        .chain(list_ref(&plan["mailboxes"]).filter(|m| m["ftpDir"].is_string()))
        .filter(|f| f["sourceLogin"].is_null() || f["sourceLogin"] != *own)
        .count();
    [
        ("addonDomains", caps.addon_domains, domains("addon")),
        ("aliasDomains", caps.alias_domains, domains("alias")),
        ("subdomains", caps.subdomains, domains("subdomain")),
        ("mailboxes", caps.mailboxes, mailboxes),
        ("ftpAccounts", caps.ftp_accounts, ftp),
        (
            "databases",
            caps.databases,
            list_ref(&plan["databases"]).count(),
        ),
    ]
    .into_iter()
    .filter_map(|(key, cap, needed)| match cap {
        Limit::Bounded(allowed) if needed as u64 > allowed => Some((key, needed as u64, allowed)),
        _ => None,
    })
    .collect()
}

/// What the import would make past the caps of plan `name`, as a refusal before anything is
/// saved: the store refuses only the record that crosses a cap, once those before it are saved,
/// and names no more than its own count.
fn plan_shortfall(name: &str, caps: &xpanel_core::PlanCaps, plan: &Value) -> Option<XpanelError> {
    let short = shortfalls(caps, plan);
    if short.is_empty() {
        return None;
    }
    let needs = short
        .iter()
        .map(|(key, needed, allowed)| format!("{key} {needed} > {allowed}"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut e = unchanged(
        ErrorCode::LimitExceeded,
        format!(
            "plan {name} cannot hold this account: {needs}; choose a plan with room or raise its limits"
        ),
    );
    e.detail.insert(
        "planShortfall".to_owned(),
        short
            .iter()
            .map(|(cap, needed, allowed)| json!({ "cap": cap, "needed": needed, "allowed": allowed }))
            .collect(),
    );
    Some(e)
}

/// The global feature list a new plan takes: the one called `named` when there is one, else the
/// first. A server with none, as a fresh install is, gets a `default` list with every feature on,
/// made now. Returns its id and whether it was made now, so a failed import takes it back.
pub(crate) fn feature_list_for_new_plan(
    store: &StateStore,
    named: Option<&str>,
    opts: &MutationOptions,
) -> xpanel_core::Result<(String, bool)> {
    let mut lists = store.list_feature_lists(Some(None))?;
    if lists.is_empty() {
        let made = store.create_feature_list(
            &xpanel_state::NewFeatureList {
                name: "default".to_owned(),
                owner_id: None,
                disabled: Vec::new(),
            },
            opts,
        )?;
        return Ok((made.id, true));
    }
    let at = named
        .and_then(|n| lists.iter().position(|f| f.name.eq_ignore_ascii_case(n)))
        .unwrap_or(0);
    Ok((lists.swap_remove(at).id, false))
}

/// The global plan called `name`, whatever its capitals (the store keeps no two), or a new one with the limits, shell and features `limits`
/// states over this server's defaults. Returns its id and what was made now.
fn plan_named(
    store: &StateStore,
    name: &str,
    limits: &Value,
    opts: &MutationOptions,
) -> xpanel_core::Result<(String, Made)> {
    if let Some(p) = store
        .list_plans(Some(None))?
        .into_iter()
        .find(|p| p.name.eq_ignore_ascii_case(name))
    {
        return Ok((p.id, Made::default()));
    }
    let acc = limits;
    let mut made = Made::default();
    // The features the source switched off, in a list of their own; without them the feature
    // list the package names when one of that name is here, else the first one.
    let feature_list_id = match carry::disabled_features(acc) {
        Some(disabled) => {
            let list_name = acc["featureList"].as_str().unwrap_or(name);
            let (id, new) = carry::feature_list(store, list_name, &disabled, opts)?;
            if new {
                made.feature_list = Some(id.clone());
            }
            id
        }
        None => {
            let (id, new) = feature_list_for_new_plan(store, acc["featureList"].as_str(), opts)?;
            if new {
                made.feature_list = Some(id.clone());
            }
            id
        }
    };
    // A value the archive does not state, or states in a form not read here, keeps the default.
    let mut resources = crate::default_resource_limits();
    let mut caps = crate::default_plan_caps();
    let mut mailbox_quota = Limit::Bounded(1024);
    carry::set_limits(
        &mut resources,
        &mut caps,
        &mut mailbox_quota,
        &carry::source_limits(acc),
    );
    let plan = store
        .create_plan(
            &xpanel_state::NewPlan {
                name: name.to_owned(),
                owner_id: None,
                feature_list_id,
                resources,
                caps,
                dedicated_ip: false,
                shell: acc["shell"]
                    .as_str()
                    .and_then(carry::shell_of)
                    .unwrap_or(xpanel_core::ShellAccess::None),
                default_mailbox_quota_mb: mailbox_quota,
                enforce_bandwidth: None,
                updated_at: Some(crate::session::now_iso_utc()),
                updated_by: Some("cpanel-import".to_owned()),
            },
            opts,
        )
        .inspect_err(|_| made.undo(store, opts))?;
    made.plan = Some(plan.id.clone());
    Ok((plan.id, made))
}

/// Makes a global plan for each cPanel package read from the source; a package whose name a
/// plan here already has is left as that plan.
pub(crate) fn import_packages(store: &StateStore, params: &Value) -> xpanel_core::Result<Value> {
    let opts = MutationOptions::default();
    let mut created = Vec::new();
    let mut existing = Vec::new();
    for package in params["packages"].as_array().into_iter().flatten() {
        let name = package["name"]
            .as_str()
            .ok_or_else(|| unchanged(ErrorCode::Validation, "every package needs a name"))?;
        match plan_named(store, name, package, &opts)? {
            (_, Made { plan: Some(_), .. }) => created.push(name.to_owned()),
            _ => existing.push(name.to_owned()),
        }
    }
    Ok(json!({
        "created": created,
        "existing": existing,
        "stateChanged": !created.is_empty(),
    }))
}

fn list_ref(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

/// The settings of a domain whose source ran `wanted`: that version when this host has
/// PHP-FPM for it, else the nearest installed one; the server default only when the source
/// names no version.
fn php_for(
    store: &StateStore,
    observed: &Value,
    wanted: Option<&str>,
) -> xpanel_state::PhpSettings {
    let php = default_php_settings(store);
    match wanted {
        Some(v) => crate::server_php::settle_version(php, observed, v),
        None => php,
    }
}

/// Each PHP version the archive's domains use that this host does not run, with its domains.
fn php_missing(domains: &Value, observed: &Value) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for d in list_ref(domains) {
        if let (Some(v), Some(name)) = (d["phpVersion"].as_str(), d["name"].as_str())
            && !crate::server_php::fpm_installed(observed, v)
        {
            out.entry(v.to_owned()).or_default().push(name.to_owned());
        }
    }
    out
}

/// Review lines for the PHP version each site would run on when it is not the one its source
/// ran, and `plan.phpInstallable`: the missing versions this system can install, which the move of
/// a server installs before its accounts. A source that names no version, a host that could
/// not be read and a version missing here are three different lines.
fn php_warnings(read: &mut Value, observed: &Value, default: &str) {
    let host_read = observed["state"] == "read";
    let mut unnamed = Vec::new();
    let mut unchecked = Vec::new();
    for d in list_ref(&read["plan"]["domains"]) {
        let Some(name) = d["name"].as_str() else {
            continue;
        };
        match d["phpVersion"].as_str() {
            // An alias serves its parent's site; a redirect, or a name without a site, runs no PHP.
            None if d["kind"] != "alias" && d["redirect"].is_null() && d["withoutSite"] != true => {
                unnamed.push(name);
            }
            Some(_) if !host_read => unchecked.push(name),
            _ => {}
        }
    }
    let mut lines = Vec::new();
    if !unnamed.is_empty() {
        lines.push((
            "php-version-unknown",
            format!(
                "the source names no PHP version for {}: each would run on PHP {default}, the default here",
                unnamed.join(", ")
            ),
        ));
    }
    if !unchecked.is_empty() {
        lines.push((
            "php-versions-unread",
            format!(
                "the installed PHP versions could not be read, so {} would run on PHP {default}, the default here",
                unchecked.join(", ")
            ),
        ));
    }
    let mut other = None;
    let ended: Vec<&str> = list_ref(&read["plan"]["domains"])
        .filter(|_| host_read)
        .filter_map(|d| {
            other = Some(crate::server_php::other_choice(
                observed,
                d["phpVersion"].as_str()?,
            )?);
            d["name"].as_str()
        })
        .collect();
    if let Some(other) = other {
        lines.push((
            "php-version-ended",
            format!(
                "PHP {} gets no more fixes from its makers and is meant for {}; the other choice is PHP {other}, which you can set for a site after the import",
                xpanel_os::validate::PHP_FROM_SOURCE,
                ended.join(", ")
            ),
        ));
    }
    let mut installable: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let missing = if host_read {
        php_missing(&read["plan"]["domains"], observed)
    } else {
        BTreeMap::new()
    };
    for (v, names) in missing {
        if crate::server_php::installable(observed, &v) {
            installable.entry(v).or_default().extend(names);
            continue;
        }
        let on = crate::server_php::could_run_on(observed, &v).unwrap_or(default);
        let to_install = crate::server_php::installable(observed, on);
        lines.push((
            "php-version-not-built",
            format!(
                "PHP {v} is not built for this system, so {} would run on PHP {on}, the nearest version {}",
                names.join(", "),
                if to_install { "this system can install" } else { "installed here" }
            ),
        ));
        if to_install {
            installable.entry(on.to_owned()).or_default().extend(names);
        }
    }
    for (v, names) in &installable {
        let on = crate::server_php::runs_on(observed, v).unwrap_or(default);
        lines.push((
            "php-version-installable",
            format!(
                "PHP {v} is not installed here and this system can install it: moving a server installs it before the account; to import this account alone, install it under Software, PHP first, or {} would run on PHP {on}",
                names.join(", ")
            ),
        ));
    }
    if host_read {
        lines.extend(extensions_lacking(&read["plan"]["phpExtensions"], observed));
    }
    review_lines(read, lines);
    read["plan"]["phpInstallable"] = json!(installable.keys().collect::<Vec<_>>());
}

/// A line for each PHP version of the source whose extensions (`plan.phpExtensions`) the version its
/// sites would run on here does not have.
fn extensions_lacking(extensions: &Value, observed: &Value) -> Vec<(&'static str, String)> {
    let mut lines = Vec::new();
    for (version, modules) in extensions.as_object().into_iter().flatten() {
        let Some(on) = crate::server_php::could_run_on(observed, version) else {
            continue;
        };
        let row = list_ref(&observed["versions"]).find(|r| r["version"] == on);
        let here = |module: &str| {
            xpanel_os::validate::php_module_standard(on, module)
                || row.is_some_and(|r| {
                    list_ref(&r["extensions"])
                        .any(|e| e["module"] == module && e["installed"] == true)
                })
        };
        let lacking: Vec<&str> = list_ref(modules)
            .filter_map(Value::as_str)
            .filter(|m| !here(m))
            .collect();
        if !lacking.is_empty() {
            lines.push((
                crate::transfer_runs::PHP_EXTENSIONS,
                format!(
                    "PHP {version} of the old server has the extensions {}, which PHP {on} here lacks: moving the server, or this account with import server --account, installs those that this system has a package for",
                    lacking.join(", ")
                ),
            ));
        }
    }
    lines
}

/// Settles the lines of [`php_warnings`] on what was to be installed before the account `rec`: a
/// version or an extension that is here now needs no line, and any other says why it is not.
fn php_installed(rec: &mut Value, outcomes: &[crate::transfer_runs::PhpInstall]) {
    use crate::transfer_runs::{PHP_EXTENSIONS, PHP_VERSION};
    let kept = |note: &mut Value| {
        if note["code"] != PHP_VERSION && note["code"] != PHP_EXTENSIONS {
            return true;
        }
        let message = note["message"].as_str().unwrap_or_default().to_owned();
        // One version can have two: the ionCube Loader is installed apart from the other extensions.
        let failed = outcomes.iter().filter(|o| {
            let own = |v: &String| message.starts_with(&format!("PHP {v} "));
            note["code"] == o.code && o.missing.is_some() && o.version.as_ref().is_none_or(own)
        });
        let lines: Vec<&str> = failed.map(|o| o.line.as_str()).collect();
        let left = !lines.is_empty();
        if left {
            note["message"] = json!(lines.join(". "));
        }
        left
    };
    for list in ["/plan/warnings", "/unmapped"] {
        if let Some(notes) = rec.pointer_mut(list).and_then(Value::as_array_mut) {
            notes.retain_mut(kept);
        }
    }
}

pub(crate) fn review_lines(read: &mut Value, lines: Vec<(&str, String)>) {
    for (code, message) in lines {
        review_line(read, code, &message, None);
    }
}

/// A line of the review, with the command or settings it speaks of.
fn review_line(read: &mut Value, code: &str, message: &str, snippet: Option<&str>) {
    let mut notice = json!({ "code": code, "message": message });
    if let Some(snippet) = snippet {
        notice["snippet"] = json!(snippet);
    }
    if let Some(a) = read["plan"]["warnings"].as_array_mut() {
        a.push(notice.clone());
    }
    if let Some(a) = read["unmapped"].as_array_mut() {
        notice["tag"] = json!("partial");
        a.push(notice);
    }
}

/// Review lines for the sites that would stand above or below a domain of an account here: the
/// administrator who imports the account decides whether its owner should hold such a name.
fn name_warnings(store: &StateStore, read: &mut Value) -> xpanel_core::Result<()> {
    let existing = store.list_domains(None)?;
    let mut lines = Vec::new();
    for name in list_ref(&read["plan"]["domains"]).filter_map(|d| d["name"].as_str()) {
        let held = existing.iter().find(|d| {
            matches!(
                name_clash(name, &d.name),
                Some(NameClash::Above | NameClash::Below)
            )
        });
        if let Some(held) = held {
            lines.push((
                "domain-overlap",
                format!(
                    "{name} is above or below {}, a domain of another account here: import it only when its owner should hold that name",
                    held.name
                ),
            ));
        }
    }
    review_lines(read, lines);
    Ok(())
}

/// A review line for the limits the source says nothing of: they are those of the plan the account
/// takes, which is made with this server's defaults when it is not here yet.
fn limits_warning(store: &StateStore, read: &mut Value) -> xpanel_core::Result<()> {
    let acc = &read["plan"]["account"];
    let user = acc["username"].as_str().unwrap_or_default();
    let own = carry::disabled_features(acc).map(|_| user);
    let name = acc["sourcePlan"].as_str().or(own).unwrap_or("default");
    let here = store
        .list_plans(Some(None))?
        .into_iter()
        .find(|p| p.name.eq_ignore_ascii_case(name));
    let (resources, caps) = here.map_or_else(
        || (crate::default_resource_limits(), crate::default_plan_caps()),
        |p| (p.resources, p.caps),
    );
    let stated = carry::stated_limits(&read["plan"], caps.php_workers);
    let unstated = carry::unstated(&resources, &caps, &stated).arguments();
    if unstated.is_empty() {
        return Ok(());
    }
    let line = format!(
        "the old server states no value for some limits, so they are those of the plan {name} here; change them in the plan, or for this account alone with this command:"
    );
    let command = format!("xwhmapi account set-limits {user} {unstated}");
    review_line(read, "limits-not-stated", &line, Some(&command));
    Ok(())
}

/// A review line for the folders that ask for a password by their `.htaccess`, on a server whose
/// OpenLiteSpeed takes only rewrite rules from one.
pub(crate) fn password_warning(store: &StateStore, read: &mut Value) -> xpanel_core::Result<()> {
    let engine = store.get_server_settings()?.map(|s| s.settings.engine);
    let folders: Vec<&str> = list_ref(&read["plan"]["passwordFolders"])
        .filter_map(Value::as_str)
        .map(|folder| {
            if folder.is_empty() {
                "the home"
            } else {
                folder
            }
        })
        .collect();
    if engine != Some(xpanel_core::Engine::Openlitespeed) || folders.is_empty() {
        return Ok(());
    }
    let named: String = folders.join(", ").chars().take(1000).collect();
    let line = format!(
        "OpenLiteSpeed, the web server here, asks for no password in {named}: it reads only the rewrite rules of an .htaccess; run the sites on Apache, or close these folders in another way"
    );
    review_lines(read, vec![("protected-directory-open", line)]);
    Ok(())
}

/// The new account with the limits of its own, which stand over its plan's.
pub(crate) fn with_own_limits(
    store: &StateStore,
    account: &xpanel_state::StoredAccount,
    own_limits: Option<xpanel_state::AccountLimits>,
    opts: &MutationOptions,
) -> xpanel_core::Result<xpanel_state::StoredAccount> {
    let mut account = account.clone();
    if let Some(limits) = own_limits {
        let limits = xpanel_state::validate::validate_account_limits(&limits)?;
        store.assert_reseller_account_quota_for_change(
            &account,
            account.owner_id.as_deref(),
            &account.plan_id,
            limits.as_ref(),
        )?;
        account.limits = limits;
        store.write_json(
            &xpanel_state::paths::account_file(&account.username),
            &account,
            0o600,
            opts,
        )?;
    }
    Ok(account)
}

/// `adopted`: the account's databases and their users are the ones on this server already, so
/// their names are not checked as free.
fn build(
    store: &StateStore,
    account: &xpanel_state::StoredAccount,
    plan: &Value,
    params: &Value,
    own_limits: Option<xpanel_state::AccountLimits>,
    mut report: carry::Report,
    adopted: bool,
) -> xpanel_core::Result<Value> {
    let opts = MutationOptions::by_administrator();
    let account = &with_own_limits(store, account, own_limits, &opts)?;
    let package = store
        .get_plan(&account.plan_id)?
        .ok_or_else(|| unchanged(ErrorCode::NotFound, "plan not found"))?;
    let effective = xpanel_state::validate::effective_plan(&package, account);
    carry::limit_rows(&plan["account"], &effective, &mut report);
    let disabled = store
        .list_feature_lists(None)?
        .into_iter()
        .find(|f| f.id == package.feature_list_id)
        .map(|f| f.disabled)
        .unwrap_or_default();
    carry::feature_rows(&plan["account"], &disabled, &mut report);
    let aid = account.id.clone();
    let home = account.home.clone();
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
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
    let observed = &params["_observedPhp"];
    let doc_root = |d: &Value| -> xpanel_core::Result<String> {
        let rel = d["docRoot"].as_str().unwrap_or_default();
        xpanel_os::validate::validate_doc_root(&home, rel)
    };
    let wildcard_doc_root = |d: &Value| {
        d["wildcardDocRoot"]
            .as_str()
            .map(|rel| xpanel_os::validate::validate_doc_root(&home, rel))
            .transpose()
    };
    let site = |d: &Value| {
        (d["docRootSlash"] == true).then(|| xpanel_os::SiteOptions {
            doc_root_slash: Some(true),
            ..Default::default()
        })
    };
    let mut domains: HashMap<String, (String, String)> = store
        .list_domains(Some(&aid))?
        .into_iter()
        .map(|d| (d.name.clone(), (d.id, d.doc_root)))
        .collect();
    let planned = list(&plan["domains"]);
    let primary = account.primary_domain.clone();
    let upload_mb = crate::server_settings::largest_upload_mb(store)?;
    let memory = effective.resources.memory_mb;
    if let Some(p) = planned.iter().find(|d| d["name"] == primary.as_str()) {
        let root = doc_root(p)?;
        let (pid, _) = domains[&primary].clone();
        report.same("domain", &primary, Some("primary"), "primary");
        let php = (p["phpIni"].is_object() || p["phpWorkers"].is_u64())
            .then(|| -> xpanel_core::Result<_> {
                let mut php = store
                    .get_domain_by_id(&pid)?
                    .ok_or_else(|| unchanged(ErrorCode::NotFound, "domain not found"))?
                    .php;
                carry::php_ini(&mut php, p, upload_mb, memory, &mut report);
                carry::php_workers(&mut php, p, effective.caps.php_workers, &mut report);
                Ok(php)
            })
            .transpose()?;
        store.update_domain(
            &pid,
            &DomainPatch {
                doc_root: Some(root.clone()),
                wildcard: Some(p["wildcard"] == true),
                wildcard_doc_root: Some(wildcard_doc_root(p)?),
                redirect: planned_redirect(p).map(Some),
                suspended: (p["suspended"] == true).then_some(true),
                force_https: (p["forceHttps"] == true).then_some(Some(true)),
                site: site(p).map(Some),
                php,
                ..DomainPatch::default()
            },
            &opts,
        )?;
        domains.insert(primary.clone(), (pid, root));
    }
    let others: Vec<Value> = planned
        .into_iter()
        .filter(|d| d["name"] != primary.as_str())
        .collect();
    for d in parents_first(others, &primary)? {
        let name = d["name"].as_str().unwrap_or_default().to_owned();
        let kind: DomainKind = serde_json::from_value(d["kind"].clone())
            .map_err(|_| invalid(format!("{name} has an unknown domain kind")))?;
        let parent = d["parent"].as_str().and_then(|p| domains.get(p)).cloned();
        let root = match (&kind, &parent) {
            (DomainKind::Alias, Some((_, parent_root))) => parent_root.clone(),
            _ => doc_root(&d)?,
        };
        let kind_name = d["kind"].as_str().unwrap_or_default();
        report.same("domain", &name, Some(kind_name), kind_name);
        // An alias runs its parent's site, so it shares that site's PHP settings.
        let of_parent = match (&kind, &parent) {
            (DomainKind::Alias, Some((id, _))) => store.get_domain_by_id(id)?.map(|p| p.php),
            _ => None,
        };
        let mut php =
            of_parent.unwrap_or_else(|| php_for(store, observed, d["phpVersion"].as_str()));
        carry::php_ini(&mut php, &d, upload_mb, memory, &mut report);
        carry::php_workers(&mut php, &d, effective.caps.php_workers, &mut report);
        let created = store.create_domain(
            &NewDomain {
                account_id: aid.clone(),
                name: name.clone(),
                kind,
                parent_id: parent.map(|(id, _)| id),
                doc_root: root,
                site_type: SiteType::Php,
                upstream: None,
                redirect: planned_redirect(&d),
                php,
                wildcard: d["wildcard"] == true,
                wildcard_doc_root: wildcard_doc_root(&d)?,
                certificate_id: None,
                suspended: d["suspended"] == true,
                expires_at: None,
                path_quota_mb: Limit::Unlimited,
                index_files: None,
                ipv4: None,
                ipv6: None,
                proxy: None,
                force_https: (d["forceHttps"] == true).then_some(true),
                site: site(&d),
            },
            &opts,
        )?;
        domains.insert(name, (created.id, created.doc_root));
    }
    // Each name the review settled is checked once more against the server.
    let held = &params["_mariadbNames"];
    let free = |held: &Value, kind: &str, name: &str| {
        if adopted {
            Ok(())
        } else {
            crate::server_databases::assert_kept_name_free(held, kind, name)
        }
    };
    let mut databases = BTreeMap::new();
    for db in list(&plan["databases"]) {
        let name = db["name"].as_str().unwrap_or_default();
        free(held, "databases", name)?;
        databases.insert(name.to_owned(), store.keep_database(&aid, name, &opts)?.id);
        let source = db["sourceName"].as_str().unwrap_or(name);
        if source == name {
            report.same("database", source, Some(source), name);
        } else {
            report.converted(
                "database",
                source,
                Some(source),
                name,
                "database-renamed: the old name could not be kept here",
            );
        }
    }
    let users = list(&plan["dbUsers"]);
    for user in &users {
        let name = user["name"].as_str().unwrap_or_default();
        free(held, "users", name)?;
        let created = store.keep_database_user(
            &NewDatabaseUser {
                account_id: aid.clone(),
                name: name.to_owned(),
                auth_string: match user["authString"].as_str().filter(|h| is_native_hash(h)) {
                    Some(hash) => hash.to_owned(),
                    None => unknown_native_hash()?,
                },
                auth_plugin: Some("mysql_native_password".to_owned()),
                initial_grant: None,
            },
            &opts,
        )?;
        let source = user["sourceName"].as_str().unwrap_or(name);
        if source == name {
            report.same("database-user", source, Some(source), name);
        } else {
            report.converted(
                "database-user",
                source,
                Some(source),
                name,
                "database-user-renamed: the old name could not be kept here",
            );
        }
        let mut grants: Vec<DatabaseGrant> = Vec::new();
        for g in list(&user["grants"]) {
            let database = g["database"].as_str().unwrap_or_default();
            let subject = format!("{name} on {database}");
            let privileges: Vec<String> =
                serde_json::from_value(g["privileges"].clone()).unwrap_or_default();
            let source = privileges.join(", ");
            let Some(id) = databases.get(database) else {
                report.not_carried(
                    "grant",
                    &subject,
                    Some(&source),
                    "grant-not-carried: the database is not imported",
                );
                continue;
            };
            let here = grant_privileges(&privileges);
            if here.is_empty() {
                report.not_carried(
                    "grant",
                    &subject,
                    Some(&source),
                    "grant-not-carried: no privilege of it is granted here",
                );
                continue;
            }
            if here == privileges {
                report.same("grant", &subject, Some(&source), &source);
            } else {
                let granted = here.join(", ");
                report.converted(
                    "grant",
                    &subject,
                    Some(&source),
                    &granted,
                    &format!("grant-converted: {granted}"),
                );
            }
            grants.push(DatabaseGrant {
                database_id: id.clone(),
                privileges: here,
            });
        }
        if !grants.is_empty() {
            store.set_database_user_grants(&created.id, grants, &opts)?;
        }
    }
    let remote = carry::remote_hosts(plan, &account.ipv4, &mut report);
    if !remote.is_empty() {
        let hosts: Vec<String> = remote.iter().map(|e| e.host.clone()).collect();
        if let Err(why) = taken(store.set_database_remote_access(&aid, remote, &opts))? {
            for host in hosts {
                report.not_carried(
                    "remote-access",
                    &host,
                    Some(&host),
                    &format!("remote-mysql-not-imported: {why}"),
                );
            }
        }
    }
    let mailbox_hash = params["_servicePasswordHash"]
        .as_str()
        .ok_or_else(|| {
            XpanelError::new(
                ErrorCode::ServiceUnavailable,
                "the mailbox password was not prepared",
            )
        })?
        .to_owned();
    // A mailbox or FTP login keeps its source password when the archive holds a hash this server
    // reads.
    let mailboxes = list(&plan["mailboxes"]);
    let mut main_inbox = Value::Null;
    for m in &mailboxes {
        let main = m["mainInbox"] == true;
        let ftp_dir = m["ftpDir"].as_str();
        let quota = if main {
            let quota = store
                .get_plan(&account.plan_id)?
                .ok_or_else(|| unchanged(ErrorCode::NotFound, "plan not found"))?
                .default_mailbox_quota_mb;
            let bytes = m["mailboxBytes"]
                .as_u64()
                .ok_or_else(|| invalid("the main inbox does not match the reviewed mailbox"))?;
            let held = bytes.div_ceil(1024 * 1024);
            if quota.fits(0, held) {
                quota
            } else {
                Limit::Bounded(held)
            }
        } else {
            // The source let a mailbox have more than its whole account; here the disk is the most.
            match (mailbox_quota(m), effective.resources.disk_mb) {
                (Limit::Bounded(quota), Limit::Bounded(disk)) => Limit::Bounded(quota.min(disk)),
                (quota, _) => quota,
            }
        };
        let address = m["address"].as_str().unwrap_or_default();
        report.same("mailbox", address, Some(address), address);
        let source_quota = match m["quotaBytes"].as_u64() {
            Some(bytes) => format!("{} bytes", bytes),
            None => m["quotaMb"]
                .as_u64()
                .map_or_else(|| "unlimited".to_owned(), |mb| format!("{mb} MB")),
        };
        let here_quota = match quota {
            Limit::Unlimited => "unlimited".to_owned(),
            Limit::Bounded(mb) => format!("{mb} MB"),
        };
        if main {
            report.converted(
                "quota",
                address,
                None,
                &here_quota,
                "main-inbox: the account's own inbox is a mailbox here with the plan's default quota, or with what it holds when that is more",
            );
        } else if source_quota == here_quota {
            report.same("quota", address, Some(&source_quota), &here_quota);
        } else {
            report.converted(
                "quota",
                address,
                Some(&source_quota),
                &here_quota,
                "quota-converted: in whole MB, and never above the account's disk",
            );
        }
        let (mailbox, refused) = create_moved_login(
            store,
            NewServiceUser {
                id: None,
                account_id: aid.clone(),
                login: m["address"].as_str().unwrap_or_default().to_owned(),
                password_hash: kept_mail_password(m).unwrap_or_else(|| mailbox_hash.clone()),
                services: ServiceUserServices {
                    email: true,
                    ftp: ftp_dir.is_some(),
                    webdisk: false,
                },
                mailbox_quota_mb: quota,
                ftp_dir: ftp_dir.unwrap_or_default().to_owned(),
                webdisk_read_only: None,
                ftp_login: m["ftpLogin"].as_str().map(str::to_owned),
            },
            &opts,
        )?;
        if let (Some(why), Some(name)) = (refused, m["ftpLogin"].as_str()) {
            let note = format!("ftp-account-renamed: {why}");
            report.converted("ftp", name, Some(name), address, &note);
        }
        if main {
            main_inbox = json!({"address":mailbox.login,"id":mailbox.id});
        }
    }
    let ftp_accounts = list(&plan["ftpAccounts"]);
    for f in &ftp_accounts {
        let login = f["login"].as_str().unwrap_or_default();
        let source = f["sourceLogin"].as_str().unwrap_or(login);
        let made = create_moved_login(
            store,
            NewServiceUser {
                id: None,
                account_id: aid.clone(),
                login: login.to_owned(),
                password_hash: kept_password(f).unwrap_or_else(|| mailbox_hash.clone()),
                services: ServiceUserServices {
                    email: false,
                    ftp: true,
                    webdisk: false,
                },
                // The panel's default; it limits nothing without mail.
                mailbox_quota_mb: Limit::Bounded(512),
                ftp_dir: f["ftpDir"].as_str().unwrap_or_default().to_owned(),
                webdisk_read_only: None,
                ftp_login: f["ftpLogin"].as_str().map(str::to_owned),
            },
            &opts,
        );
        match taken(made)? {
            Ok((made, _)) if source == login || made.ftp_login.is_some() => {
                report.same("ftp", source, Some(source), source);
            }
            Ok((_, refused)) => {
                let why = refused.unwrap_or("an FTP login here ends in its domain".to_owned());
                let note = format!("ftp-account-renamed: {why}");
                report.converted("ftp", source, Some(source), login, &note);
            }
            Err(why) => report.not_carried(
                "ftp",
                source,
                Some(source),
                &format!("ftp-not-imported: {why}"),
            ),
        }
    }
    let (zones, skipped) = import_zones(store, account, plan, &domains)?;
    for zone in &zones {
        report.same("zone", zone, Some(zone), zone);
    }
    for r in &skipped {
        report.not_carried(
            "zone",
            &format!(
                "{} {} {}",
                r["zone"].as_str().unwrap_or_default(),
                r["name"].as_str().unwrap_or_default(),
                r["type"].as_str().unwrap_or_default()
            ),
            r["content"].as_str(),
            &format!(
                "dns-record-skipped: {}",
                r["reason"].as_str().unwrap_or_default()
            ),
        );
    }
    let mut cron_paused = 0;
    for job in list_ref(&plan["cronJobs"]) {
        let line = format!(
            "{} {}",
            job["schedule"].as_str().unwrap_or_default(),
            job["command"].as_str().unwrap_or_default()
        );
        let made = store.create_cron_job(
            &aid,
            job["schedule"].as_str().unwrap_or_default(),
            job["command"].as_str().unwrap_or_default(),
            CRON_COMMENT,
            false,
            None,
            &opts,
        );
        match taken(made)? {
            Ok(_) if runs_with_account(plan, job) => report.converted(
                "cron",
                &line,
                Some(&line),
                &line,
                "cron-with-account: it runs again once the account is unsuspended",
            ),
            Ok(_) => {
                cron_paused += 1;
                report.converted(
                    "cron",
                    &line,
                    Some(&line),
                    &line,
                    "cron-paused: imported jobs start paused; review each before enabling",
                );
            }
            Err(why) => report.not_carried(
                "cron",
                &line,
                Some(&line),
                &format!("cron-not-imported: {why}"),
            ),
        }
    }
    let leech = list(&plan["leechProtection"]);
    if !leech.is_empty() {
        store.write_setting_json(
            &xpanel_state::paths::account_setting(
                &account.username,
                xpanel_state::paths::AccountSetting::EdgeLeech,
            ),
            &json!({ "version": 1, "folders": leech, "updatedAt": crate::session::now_iso_utc() }),
            0o600,
        )?;
    }
    let routed = mail::apply(store, account, plan, &opts)?;
    for row in list(&plan["mail"]) {
        let domain = row["domain"].as_str().unwrap_or_default();
        let default = &row["defaultAddress"];
        let whole = row["forwardDomain"].as_str().map(|to| {
            let name = mail::route_name(None, &json!("domain"), domain);
            (name, json!([format!("*@{to}")]))
        });
        let routes = list(&row["forwarders"])
            .into_iter()
            .map(|f| {
                let name = mail::route_name(Some(&f["local"]), &Value::Null, domain);
                (name, f["to"].clone())
            })
            .chain(default["kind"].is_string().then(|| {
                let name = mail::route_name(None, &default["kind"], domain);
                (name, default["to"].clone())
            }))
            .chain(whole);
        for (address, to) in routes {
            let to = to
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            if let Some(why) = routed.refused.get(&address) {
                report.not_carried(
                    "forwarder",
                    &address,
                    Some(&to),
                    &format!("mail-route-not-imported: {why}"),
                );
            } else if plan["importMailRouting"] == true {
                report.same("forwarder", &address, Some(&to), &to);
            } else {
                report.not_carried(
                    "forwarder",
                    &address,
                    Some(&to),
                    "mail-routing-not-imported: the review left mail routing out",
                );
            }
        }
    }
    let elsewhere = list(&plan["mailRoutes"]);
    crate::account_mailx::route_elsewhere(store, "import", &elsewhere, &opts)?;
    for row in &elsewhere {
        let (domain, mode) = (
            row["domain"].as_str().unwrap_or_default(),
            row["mode"].as_str().unwrap_or_default(),
        );
        report.converted(
            "mail-routing",
            domain,
            Some(mode),
            mode,
            "mail-elsewhere: another server keeps the mail of this domain, as on the old server; change it in Mail Routing when it moves here",
        );
    }
    let planned_responders = list(&plan["autoresponders"]);
    let (autoresponders, autoresponders_refused) =
        crate::mail_responders::import(store, &aid, &planned_responders, &opts)?;
    for r in &planned_responders {
        let address = r["address"].as_str().unwrap_or_default();
        match autoresponders_refused
            .iter()
            .find(|x| x["address"].as_str() == Some(address))
        {
            None => report.same("autoresponder", address, Some(address), address),
            Some(x) => report.not_carried(
                "autoresponder",
                address,
                Some(address),
                &format!(
                    "autoresponder-not-imported: {}",
                    x["reason"]
                        .as_str()
                        .or(x["message"].as_str())
                        .unwrap_or_default()
                ),
            ),
        }
    }
    carry::spam(store, &aid, plan, &mut report, &opts)?;
    carry::cron_mailto(store, &aid, plan, &mut report)?;
    let filters_kept = carry::mail_filters(store, &aid, plan, &mut report)?;
    carry::mailing_lists(store, &aid, plan, &mut report, &opts)?;
    carry::git_repositories(store, &aid, plan, &mut report, &opts);
    carry::not_carried(plan, &mut report);
    let mut names: Vec<&String> = domains.keys().collect();
    names.sort();
    let mut result = json!({
        "username": account.username,
        "domains": names,
        "databases": databases.keys().collect::<Vec<_>>(),
        "databaseUsers": users.len(),
        "mailboxes": mailboxes.len(),
        "_mainInbox": main_inbox,
        "forwarders": routed.forwarders,
        "defaultAddresses": routed.default_addresses,
        "autoresponders": autoresponders,
        "autorespondersNotImported": autoresponders_refused,
        "zones": zones,
        "cronJobsPaused": cron_paused,
        "phpFallback": php_missing(&plan["domains"], observed),
        "leechProtection": leech.len(),
        "certificates": null,
        "home": null,
        "passwordResetRequired": kept_password(&plan["account"]).is_none(),
        "mailFiltersNotImported": filters_kept,
    });
    report.append_to(&mut result);
    Ok(result)
}

/// The archive's zones with this server's name servers at the apex; A records that named the
/// old server's address name the account's address. Each record is checked and written as the
/// zone editor writes it; one this server cannot serve is left out and returned with why.
pub(crate) fn import_zones(
    store: &StateStore,
    account: &xpanel_state::StoredAccount,
    plan: &Value,
    domains: &HashMap<String, (String, String)>,
) -> xpanel_core::Result<(Vec<String>, Vec<Value>)> {
    let nameservers = store
        .get_server_settings()?
        .map(|s| s.settings.nameservers)
        .unwrap_or_default();
    let source_ips: BTreeSet<&str> = plan["account"]["sourceIps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let skip = cleanup::skipped_records(plan)?;
    let mut out = Vec::new();
    let mut skipped = Vec::new();
    for zone in plan["dnsZones"].as_array().into_iter().flatten() {
        let name = zone["zone"].as_str().unwrap_or_default().to_owned();
        if !domains.contains_key(&name) {
            continue;
        }
        let existing = store.get_zone(&name)?;
        if existing
            .as_ref()
            .is_some_and(|z| z.account_id.as_deref() != Some(account.id.as_str()))
        {
            return Err(unchanged(
                ErrorCode::PreconditionFailed,
                format!("the DNS zone {name} belongs to another account here"),
            ));
        }
        let mut records = Vec::new();
        for (index, r) in zone["records"].as_array().into_iter().flatten().enumerate() {
            if skip.contains(&(name.as_str(), index)) {
                continue;
            }
            let kind = r["type"].as_str().unwrap_or_default();
            if kind == "NS" && r["name"] == "@" && !nameservers.is_empty() {
                continue;
            }
            let content = match (kind, r["content"].as_str()) {
                ("A", Some(c)) if source_ips.contains(c) => account.ipv4.clone(),
                ("TXT", Some(c)) => xpanel_state::account_moves::sender_policy_moved(c, |ip| {
                    let own = source_ips.contains(ip) && !ip.contains(':');
                    if own {
                        account.ipv4.clone()
                    } else {
                        ip.to_owned()
                    }
                }),
                (_, c) => c.unwrap_or_default().to_owned(),
            };
            let owner = r["name"].as_str().unwrap_or("@");
            let checked = xpanel_os::dns::validate_record(&xpanel_os::RecordInput {
                zone: name.clone(),
                name: owner.to_owned(),
                record_type: kind.to_owned(),
                ttl: r["ttl"]
                    .as_u64()
                    .and_then(|t| u32::try_from(t).ok())
                    .unwrap_or(3600),
                content: content.clone(),
                priority: r["priority"].as_u64().and_then(|p| u16::try_from(p).ok()),
            })
            .and_then(|rec| {
                let saved_type = serde_json::from_value(json!(rec.record_type.as_str()))
                    .map_err(|_| invalid(format!("{kind} records are not saved here")))?;
                Ok((rec, saved_type))
            });
            match checked {
                Ok((rec, saved_type)) => records.push(DnsRecord {
                    id: Uuid::new_v4().to_string(),
                    zone: name.clone(),
                    name: rec.name,
                    r#type: saved_type,
                    ttl: rec.ttl,
                    content: rec.content,
                    priority: rec.priority,
                }),
                Err(e) => skipped.push(json!({
                    "zone": name, "name": owner, "type": kind, "content": content, "reason": e.message,
                })),
            }
        }
        for ns in &nameservers {
            records.push(DnsRecord {
                id: Uuid::new_v4().to_string(),
                zone: name.clone(),
                name: "@".to_owned(),
                r#type: serde_json::from_value(json!("NS"))
                    .map_err(|_| invalid("NS records are not supported"))?,
                ttl: 86_400,
                content: format!("{}.", ns.trim_end_matches('.')),
                priority: None,
            });
        }
        let serial = existing.as_ref().map_or(0, |z| z.serial).saturating_add(1);
        store.upsert_zone(
            &DnsZoneState {
                id: existing.map_or_else(|| Uuid::new_v4().to_string(), |z| z.id),
                account_id: Some(account.id.clone()),
                name: name.clone(),
                serial,
                records,
                replica: None,
            },
            &MutationOptions::default(),
        )?;
        out.push(name);
    }
    Ok((out, skipped))
}

/// The account an import in `importing` created.
fn restoring(store: &StateStore, id: &str) -> xpanel_core::Result<String> {
    let rec = read_all(store)?
        .into_iter()
        .find(|r| r["id"] == id)
        .ok_or_else(|| unchanged(ErrorCode::NotFound, "cPanel import not found"))?;
    rec["createdAccountId"]
        .as_str()
        .filter(|_| rec["state"] == "importing")
        .map(str::to_owned)
        .ok_or_else(|| unchanged(ErrorCode::Conflict, "this import is not restoring"))
}

/// `transfers.cpanel_imports.certificates`: binds the restored certificates to their domains. The
/// host applies them before this answers, so an import is never `imported` while its sites still
/// answer without them.
pub(crate) fn certificates(store: &StateStore, params: &Value) -> xpanel_core::Result<Value> {
    let id = params["id"].as_str().unwrap_or_default().to_owned();
    let aid = restoring(store, &id)?;
    let plan = read_all(store)?
        .into_iter()
        .find(|r| r["id"] == id.as_str())
        .map(|r| r["plan"].clone())
        .unwrap_or_default();
    let opts = MutationOptions::default();
    let mut report = carry::Report::new(plan["account"]["username"].as_str().unwrap_or_default());
    let mut bound = 0;
    let installed: BTreeSet<&str> = params["certificates"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["domain"].as_str())
        .collect();
    for c in plan["certificates"].as_array().into_iter().flatten() {
        let domain = c["domain"].as_str().unwrap_or_default();
        if !installed.contains(domain) {
            report.not_carried(
                "certificate",
                domain,
                c["notAfter"].as_str(),
                if c["hasKey"] == true {
                    "certificate-not-installed: the certificate was not installed; AutoSSL issues one"
                } else {
                    "certificate-key-missing: the archive holds no key for it; AutoSSL issues one"
                },
            );
        }
    }
    for c in params["certificates"].as_array().into_iter().flatten() {
        let name = c["domain"].as_str().unwrap_or_default();
        // An ACME issuer at the source (Let's Encrypt, Sectigo's AutoSSL) renews here too.
        let acme =
            list_ref(&plan["certificates"]).any(|p| p["domain"] == name && p["acme"] == true);
        let saved = crate::bind_certificate(store, &aid, name, c, acme, &opts)?;
        let note = certificate_note(&saved.not_after, acme, &crate::session::now_iso_utc());
        if let Some(note) = note {
            report.converted(
                "certificate",
                name,
                Some(&saved.not_after),
                &saved.not_after,
                note,
            );
        } else {
            report.same(
                "certificate",
                name,
                Some(&saved.not_after),
                &saved.not_after,
            );
        }
        bound += 1;
    }
    let rec = update(store, &id, |rec| {
        rec["result"]["certificates"] = json!(bound);
        report.append_to(&mut rec["result"]);
        Ok(rec.clone())
    })?;
    Ok(json!({ "cpanelImport": project(&rec), "_accountId": aid }))
}

/// What the report says of a certificate that ended before `now`, or that renews here.
fn certificate_note(not_after: &str, acme: bool, now: &str) -> Option<&'static str> {
    if not_after <= now {
        Some(
            "certificate-expired: it had expired at the source and is served as it was; renew it with AutoSSL",
        )
    } else if acme {
        Some("certificate-renews: issued by ACME at the source, renewed by AutoSSL here")
    } else {
        None
    }
}

/// Whether a task that ran at the source belongs to a closed account: nothing runs in one, so the
/// task is switched on here and starts when the account is unsuspended.
fn runs_with_account(plan: &Value, job: &Value) -> bool {
    plan["account"]["suspended"] == true && job["held"].is_null()
}

/// Switches on the tasks that wait for their account. Only once it is suspended here: the account
/// is open while its files come.
fn resume_with_account(store: &StateStore, aid: &str, plan: &Value) -> xpanel_core::Result<()> {
    let ran: BTreeSet<(&str, &str)> = list_ref(&plan["cronJobs"])
        .filter(|job| runs_with_account(plan, job))
        .filter_map(|job| Some((job["schedule"].as_str()?, job["command"].as_str()?)))
        .collect();
    if ran.is_empty() {
        return Ok(());
    }
    let opts = MutationOptions::default();
    for job in store.list_cron_jobs(Some(aid))? {
        if ran.contains(&(job.schedule.as_str(), job.command.as_str())) {
            store.update_cron_job(&job.id, None, None, None, Some(true), None, &opts)?;
        }
    }
    Ok(())
}

/// `transfers.cpanel_imports.complete`: records the result of a restore whose host work is done.
/// Nothing of it reaches the host.
pub(crate) fn complete(store: &StateStore, params: &Value) -> xpanel_core::Result<Value> {
    let id = params["id"].as_str().unwrap_or_default().to_owned();
    let restored = &params["restore"];
    let aid = restoring(store, &id)?;
    if let Some(rec) = read_all(store)?.into_iter().find(|r| r["id"] == id) {
        resume_with_account(store, &aid, &rec["plan"])?;
    }
    let rec = update(store, &id, |rec| {
        rec["state"] = json!("imported");
        // Without a source clock there is no sync: an upload has none.
        rec["sourceFetchedAt"] = rec["archiveSourceStartedAt"].clone();
        rec["copiedAt"] = params["copiedAt"].clone();
        if rec["result"]["certificates"].is_null() {
            rec["result"]["certificates"] = json!(0);
        }
        rec["result"]["home"] = restored["home"].clone();
        rec["result"]["checks"] = restored["checks"].clone();
        rec["result"]["cleanupTrashId"] = restored["cleanupTrashId"].clone();
        rec["result"]["dkimKept"] = match &restored["dkimKept"] {
            Value::Array(a) => json!(a),
            _ => json!([]),
        };
        rec["result"]["leechProtectionApplied"] = params["leechApplied"].clone();
        let rows = params["mapping"].as_array().cloned().unwrap_or_default();
        if let Some(mapping) = rec["result"]["mapping"].as_array_mut() {
            mapping.extend(rows);
        } else {
            rec["result"]["mapping"] = json!(rows);
        }
        Ok(rec.clone())
    })?;
    Ok(json!({ "cpanelImport": project(&rec) }))
}

/// The archive certificates the restore installs: each with its key, on the domain of the
/// account the reader found it to serve.
fn certificate_choices(plan: &Value) -> Vec<Value> {
    let domains: BTreeSet<&str> = plan["domains"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| d["name"].as_str())
        .collect();
    let mut out = Vec::new();
    for (index, cert) in plan["certificates"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        if cert["hasKey"] == true
            && let Some(domain) = cert["domain"].as_str().filter(|d| domains.contains(d))
        {
            out.push(json!({ "index": index, "domain": domain }));
        }
    }
    out
}

/// Only the saved import supplies the account and mailbox identities, on every restore.
fn restore_request(rec: &Value, request: Value, delta: bool) -> Value {
    let mut request = cleanup::restore(&rec["plan"], request, delta);
    request["accountId"] = rec["createdAccountId"].clone();
    if let Some(lines) = rec["plan"].get("siteLines").filter(|v| v.is_array()) {
        request["siteLines"] = lines.clone();
    }
    if let Some(inbox) = rec["result"].get("_mainInbox").filter(|v| v.is_object()) {
        request["mainInbox"] = inbox.clone();
    }
    // A sync's archive holds only what changed: what is not in it is not missing at the source.
    if delta {
        request["delta"] = json!(true);
        // One copy of what it sets aside stays in the account's trash: the last run's takes it.
        if let Some(id) = [&rec["lastSync"], &rec["result"]]
            .map(|run| &run["cleanupTrashId"])
            .into_iter()
            .find(|id| id.is_string())
        {
            request["cleanupTrashId"] = id.clone();
        }
    }
    request
}

fn planned_databases(plan: &Value) -> Vec<Value> {
    plan["databases"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|d| json!({ "sourceName": d["sourceName"], "target": d["name"] }))
        .collect()
}

fn saved_record(state: &AppState, id: &str) -> std::result::Result<Value, ApiError> {
    read_all(&state.store)
        .map_err(ApiError::from_xpanel)?
        .into_iter()
        .find(|r| r["id"] == id)
        .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "cPanel import not found"))
}

/// Starts the restore of the archive into the account the import created; answers the host's
/// reply with its job.
pub(crate) async fn start_restore(
    state: &AppState,
    caller: &CallerContext,
    id: &str,
) -> std::result::Result<Value, ApiError> {
    let rec = saved_record(state, id)?;
    let plan = &rec["plan"];
    let request = restore_request(
        &rec,
        json!({
            "username": plan["account"]["username"],
            "sha256": rec["sha256"],
            "databases": planned_databases(plan),
            "certificates": certificate_choices(plan),
        }),
        false,
    );
    host_start(state, caller, id, "restore", request).await
}

/// Waits for the restore or sync job `started` of import `id` and answers all it did. The row of a
/// job is cut where it is long, so it proves neither that an account arrived nor that it did not.
async fn host_done(
    state: &AppState,
    caller: &CallerContext,
    id: &str,
    started: &Value,
    limit: std::time::Duration,
) -> std::result::Result<Value, ApiError> {
    crate::routes::job_outcome(state, caller, started, limit).await?;
    let path = format!("/transfers/cpanel-imports/{id}/restore");
    state
        .forward_agent_json(Some(caller), Method::GET, &path, None)
        .await
}

/// Waits for the restore job `started`, then finishes the import and records the result. Any
/// failure removes the account the import created, so a retry starts clean.
pub(crate) async fn restore(state: AppState, caller: CallerContext, id: String, started: Value) {
    let outcome = async {
        let restored = host_done(&state, &caller, &id, &started, HOST_LIMIT).await?;
        restore_steps(&state, &caller, &id, &restored).await
    }
    .await;
    // A completed restore settled its record, which ended the run; a later sync may run already.
    if let Err(e) = outcome
        && !rollback(&state, &caller, &id, e.message).await
    {
        set_running(&id, false);
    }
    release_archives(&state.store).await;
    end_job(&state, &started, &id, &["importing"], None).await;
}

async fn restore_steps(
    state: &AppState,
    caller: &CallerContext,
    id: &str,
    restored: &Value,
) -> std::result::Result<(), ApiError> {
    let rec = saved_record(state, id)?;
    let plan = &rec["plan"];
    let username = plan["account"]["username"].as_str().unwrap_or_default();
    if plan["cleanup"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|r| r["selected"] == true)
        && !restored["cleanupTrashId"]
            .as_str()
            .is_some_and(|id| Uuid::parse_str(id).is_ok())
    {
        return Err(ApiError::unchanged(
            ErrorCode::PreconditionFailed,
            "the account trash receipt is missing",
        ));
    }
    let mut applied = 0;
    for folder in plan["leechProtection"].as_array().into_iter().flatten() {
        state
            .forward_agent_json(
                Some(caller),
                Method::POST,
                &format!("/accounts/{username}/leech-protection"),
                Some(json!({ "op": "apply", "path": folder["path"] })),
            )
            .await?;
        applied += 1;
    }
    if restored["certificates"]
        .as_array()
        .is_some_and(|list| !list.is_empty())
    {
        state
            .store_mutate(
                caller,
                "transfers.cpanel_imports.certificates",
                json!({ "id": id, "certificates": restored["certificates"] }),
            )
            .await?;
    }
    // Webmail data goes through the mail store, which needs the restored mailboxes; what it
    // cannot take is named and the import goes on.
    let mut report = carry::Report::new(username);
    carry::webmail(state, &rec, &mut report).await;
    carry::error_pages(state, caller, &rec, &mut report).await;
    let from = match rec["importWith"].is_object() {
        true => applications::From::Server,
        false => applications::From::Upload,
    };
    applications::register(state, caller, &rec, from, &mut report).await;
    let mut mapping = json!({});
    report.append_to(&mut mapping);
    let mut restored = restored.clone();
    add_sites(state, caller, &rec, &mut restored).await;
    // Suspended last: the restore ran as the account, which a suspended account cannot.
    if plan["account"]["suspended"] == true {
        state
            .store_mutate(
                caller,
                "accounts.suspend",
                json!({
                    "caller": caller,
                    "accountId": rec["createdAccountId"],
                    "body": { "reason": "suspended at the source server" },
                    "moved": true,
                }),
            )
            .await?;
    }
    state
        .store_mutate(
            caller,
            "transfers.cpanel_imports.complete",
            json!({
                "id": id,
                "restore": restored,
                "leechApplied": applied,
                "mapping": mapping["mapping"],
                "copiedAt": copy_ended(state, caller, &rec).await,
            }),
        )
        .await?;
    Ok(())
}

/// The time up to which what was written into the account came from the source: what is written
/// later is its own. `None` when the host cannot tell, and then a sync asks before it replaces.
async fn copy_ended(state: &AppState, caller: &CallerContext, rec: &Value) -> Option<u64> {
    rec["archiveSourceStartedAt"].as_u64()?; // without a source clock there is no sync
    let asked = json!({
        "kind": "database-changes",
        "username": rec["plan"]["account"]["username"],
        "since": OffsetDateTime::now_utc().unix_timestamp(),
    });
    let read = crate::transfer_runs::host_task(state, caller, asked).await;
    read.ok()?.1["at"].as_u64()
}

/// Adds the check of the account's sites to what the restore checked.
async fn add_sites(state: &AppState, caller: &CallerContext, rec: &Value, done: &mut Value) {
    let sites = report::sites(state, caller, rec).await;
    if let Some(checks) = done["checks"].as_array_mut() {
        checks.extend(sites);
    }
}

/// `transfers.cpanel_imports.sync`: marks an account imported over SSH for a sync of what
/// changed on the source since its last successful restore ([`start_sync`]). The record asks for
/// a review from here on: a crash or a lost end of the job must not allow another extraction into
/// a mailbox under new Maildir names. Only an end that names no restore takes that back.
pub(crate) fn sync_start(store: &StateStore, params: &Value) -> xpanel_core::Result<Value> {
    let id = params["id"].as_str().unwrap_or_default().to_owned();
    only_keys(
        &params["body"],
        &[
            "expectedRevision",
            "action",
            "reviewedPartial",
            "replaceChanges",
        ],
    )?;
    let _guard = DOC_LOCK.lock().map_err(|_| {
        XpanelError::new(ErrorCode::ServiceUnavailable, "the import records are busy")
    })?;
    let mut imports = read_all(store)?;
    let rec = imports
        .iter_mut()
        .find(|r| r["id"] == id.as_str())
        .ok_or_else(|| unchanged(ErrorCode::NotFound, "cPanel import not found"))?;
    check_revision(rec, &params["body"])?;
    ensure_available(store, rec)?;
    if rec["state"] != "imported" || running(&id) {
        return Err(unchanged(
            ErrorCode::Conflict,
            "only an imported account that is not running can be synced",
        ));
    }
    if rec["switched"].is_object() {
        return Err(unchanged(ErrorCode::Conflict, SWITCHED));
    }
    if !rec["sourceFetchedAt"].is_u64() {
        return Err(unchanged(
            ErrorCode::PreconditionFailed,
            "only an account fetched from its source server can be synced",
        ));
    }
    let review = params["body"].get("reviewedPartial");
    if rec["syncReviewRequired"] == true {
        if review != Some(&Value::Bool(true)) {
            return Err(unchanged(ErrorCode::PreconditionFailed, SYNC_REVIEW));
        }
    } else if review.is_some() {
        return Err(unchanged(
            ErrorCode::Conflict,
            "only an imported account that is not running can be synced",
        ));
    }
    rec["state"] = json!("syncing");
    rec["syncReviewBefore"] = json!(rec["syncReviewRequired"] == true);
    rec["syncReviewRequired"] = json!(true);
    rec["syncError"] = Value::Null;
    rec["syncReplaces"] = Value::Null;
    rec["updatedAt"] = json!(crate::session::now_iso_utc());
    let out = project(rec);
    write_all(store, &imports)?;
    set_running(&id, true);
    Ok(json!({ "cpanelImport": out }))
}

/// Has the host fetch what changed on the source of `rec` and restore it over the account, as one
/// job; [`synced`] records its end. What was written here since the last copy stops it, unless root
/// said that the source's may `replace` it.
pub(crate) async fn start_sync(
    state: &AppState,
    caller: &CallerContext,
    id: &str,
    sign_in: &Value,
    replace: bool,
) -> std::result::Result<Value, ApiError> {
    let started = async {
        let rec = saved_record(state, id)?;
        let mut source = if rec["ssh"].is_object() {
            rec["ssh"].clone()
        } else {
            account_source(&rec, sign_in)
        };
        source["changedSince"] = rec["sourceFetchedAt"].clone();
        let plan = &rec["plan"];
        // Certificates were placed by the import; a sync moves only files and data.
        let mut restore = restore_request(
            &rec,
            json!({
                "username": plan["account"]["username"],
                "databases": planned_databases(plan),
                "certificates": [],
            }),
            true,
        );
        restore["copiedAt"] = rec["copiedAt"].clone();
        restore["replaceChanges"] = json!(replace);
        let request = json!({ "source": source, "restore": restore });
        host_start(state, caller, id, "sync", request).await
    }
    .await;
    if let Err(e) = &started {
        let mut e = e.clone();
        // A host that answers a refusal started nothing; without its answer nobody knows.
        if e.status.is_client_error() {
            e.detail.insert("restoreStarted".to_owned(), json!(false));
        }
        settle_sync(state, id, Err(e)).await;
    }
    started
}

/// Waits for the sync job `started` and records its end.
pub(crate) async fn synced(state: AppState, caller: CallerContext, id: String, started: Value) {
    // The job fetches, then restores: each may take as long as the archive is large.
    let outcome = async {
        let done = host_done(&state, &caller, &id, &started, 2 * HOST_LIMIT).await?;
        let rec = saved_record(&state, &id)?;
        let mut done = verified_sync(&rec, done)?;
        // A site's `.htaccess` that changed at the source came without its Error Pages.
        carry::error_pages(&state, &caller, &rec, &mut carry::Report::new("")).await;
        // Contacts that were written there since the last fetch; what the report says of them starts anew.
        let mut report = carry::Report::new(
            rec["plan"]["account"]["username"]
                .as_str()
                .unwrap_or_default(),
        );
        carry::webmail(&state, &rec, &mut report).await;
        applications::synced(&state, &caller, &rec, &mut report).await;
        report.append_to(&mut done);
        add_sites(&state, &caller, &rec, &mut done).await;
        done["copiedAt"] = json!(copy_ended(&state, &caller, &rec).await);
        Ok(done)
    }
    .await;
    settle_sync(&state, &id, outcome).await;
    release_archives(&state.store).await;
    end_job(&state, &started, &id, &["syncing"], None).await;
}

/// A sync that restored the home and every planned database whole.
fn verified_sync(rec: &Value, done: Value) -> std::result::Result<Value, ApiError> {
    let databases = planned_databases(&rec["plan"]);
    if done["home"]["compared"] == true
        && done["databases"].as_array().is_some_and(|loaded| {
            loaded.len() == databases.len()
                && loaded
                    .iter()
                    .zip(&databases)
                    .all(|(db, requested)| db["name"] == requested["target"])
        })
    {
        return Ok(done);
    }
    let mut e = ApiError::new(
        ErrorCode::ServiceUnavailable,
        "protected host response could not be verified",
    );
    e.detail
        .insert("archive".to_owned(), done["archive"].clone());
    Err(e)
}

/// Only a verified restore advances the source clock, in the same write as its receipt.
/// Extraction can precede a later database failure, so an uncertain result needs review.
async fn settle_sync(state: &AppState, id: &str, outcome: std::result::Result<Value, ApiError>) {
    let store = state.store.clone();
    let id_c = id.to_owned();
    let settled = tokio::task::spawn_blocking(move || {
        update(&store, &id_c, |rec| {
            rec["state"] = json!("imported");
            let archive = match &outcome {
                Ok(done) => done.get("archive"),
                Err(e) => e.detail.get("archive"),
            };
            if let Some(got) = archive.filter(|got| got.is_object()) {
                record_archive(rec, got);
            }
            match outcome {
                Ok(done) => {
                    rec["lastSync"] = json!({
                        "at": crate::session::now_iso_utc(),
                        "changedSince": rec["sourceFetchedAt"],
                        "home": done["home"],
                        "cleanupTrashId": done["cleanupTrashId"],
                        "databases": done["databases"],
                        "checks": done["checks"],
                    });
                    if let Some(rows) = rec["result"]["mapping"].as_array_mut()
                        && let Some(new) = done["mapping"].as_array()
                    {
                        let told = |row: &Value| {
                            new.iter()
                                .any(|n| n["kind"] == "app" && n["subject"] == row["subject"])
                        };
                        rows.retain(|row| {
                            row["kind"] != "webmail"
                                && row["kind"] != "webmail-details"
                                && !(row["kind"] == "app" && told(row))
                        });
                        rows.extend_from_slice(new);
                    }
                    rec["sourceFetchedAt"] = rec["archiveSourceStartedAt"].clone();
                    rec["copiedAt"] = done["copiedAt"].clone();
                    rec["syncReviewRequired"] = json!(false);
                }
                Err(e) => {
                    // Nothing was restored: the account is as whole or as partial as before.
                    if e.detail.get("restoreStarted") == Some(&Value::Bool(false)) {
                        rec["syncReviewRequired"] = json!(rec["syncReviewBefore"] == true);
                    }
                    rec["syncReplaces"] = json!(e.detail.get("replaces"));
                    rec["syncError"] = json!(e.message.chars().take(500).collect::<String>());
                }
            }
            Ok(())
        })
    })
    .await;
    if !matches!(settled, Ok(Ok(()))) {
        set_running(id, false);
    }
}

/// Removes the account an import created (by id) and records the failure honestly.
pub(crate) async fn rollback(
    state: &AppState,
    caller: &CallerContext,
    id: &str,
    cause: String,
) -> bool {
    let rec = read_all(&state.store)
        .ok()
        .and_then(|all| all.into_iter().find(|r| r["id"] == id))
        .unwrap_or_default();
    let account = rec["createdAccountId"]
        .as_str()
        .and_then(|aid| state.store.get_account_by_id(aid).ok().flatten());
    let message = match account {
        None => cause,
        Some(acc) => {
            let made = rec["made"].clone();
            let account = Account::from(&acc);
            match crate::routes::xwhm::take_back_account(state, caller, &account, made).await {
                Ok(_) => format!("{cause}; the partial account was removed"),
                Err(e) => format!(
                    "{cause}; the partial account could not be removed ({}), review it before retrying",
                    e.message
                ),
            }
        }
    };
    record_failure(&state.store, id, &message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_plan_on_a_server_without_a_feature_list_gets_a_default_one_an_undo_takes_back() {
        let dir = crate::test_dir::TestDir::new("xpanel-import-feature-list");
        let store = StateStore::new(xpanel_state::StateStoreConfig {
            root: dir.to_path_buf(),
            state_gid: None,
        });
        let opts = MutationOptions::default();
        let (plan, made) = plan_named(&store, "gold", &json!({}), &opts).unwrap();
        let lists = store.list_feature_lists(Some(None)).unwrap();
        assert_eq!(lists.len(), 1);
        assert_eq!(
            (lists[0].name.as_str(), lists[0].disabled.len()),
            ("default", 0)
        );
        assert_eq!(made.feature_list.as_deref(), Some(lists[0].id.as_str()));
        assert_eq!(
            store.get_plan(&plan).unwrap().unwrap().feature_list_id,
            lists[0].id
        );
        made.undo(&store, &opts);
        assert!(store.list_plans(None).unwrap().is_empty());
        assert!(store.list_feature_lists(Some(None)).unwrap().is_empty());
        // Once the server has a list, a new plan takes it and makes none.
        let (_, first) = plan_named(&store, "gold", &json!({}), &opts).unwrap();
        let (_, second) = plan_named(&store, "silver", &json!({}), &opts).unwrap();
        assert!(first.feature_list.is_some() && second.feature_list.is_none());
        assert_eq!(store.list_feature_lists(Some(None)).unwrap().len(), 1);
        // A source writes its plan as it likes: names here differ by more than capitals.
        let gold = &store.list_plans(None).unwrap()[..];
        let gold = gold.iter().find(|p| p.name == "gold").unwrap();
        let (same, made) = plan_named(&store, "Gold", &json!({}), &opts).unwrap();
        assert_eq!(same, gold.id);
        assert!(made.plan.is_none() && made.feature_list.is_none());
    }

    #[test]
    fn the_host_is_told_of_every_sync_that_its_archive_holds_only_what_changed() {
        // Neither a leftover of the old panel nor an inbox of its own: nothing else says it.
        let rec = json!({"plan":{"cleanup":[]}, "result":{}, "createdAccountId":"a"});
        assert_eq!(restore_request(&rec, json!({}), true)["delta"], true);
        assert!(restore_request(&rec, json!({}), false)["delta"].is_null());
    }

    #[test]
    fn a_sync_names_the_trash_item_of_the_run_before_it() {
        let mut rec = json!({"plan":{}, "result":{"cleanupTrashId":"moved"}});
        let named =
            |rec: &Value, delta| restore_request(rec, json!({}), delta)["cleanupTrashId"].clone();
        assert_eq!(named(&rec, true), "moved");
        assert!(named(&rec, false).is_null());
        rec["lastSync"] = json!({"cleanupTrashId":null});
        assert_eq!(named(&rec, true), "moved");
        // The first item was purged since, and the last sync made another.
        rec["lastSync"]["cleanupTrashId"] = json!("synced");
        assert_eq!(named(&rec, true), "synced");
    }

    #[test]
    fn an_import_is_recorded_imported_only_after_the_host_applied_its_certificates() {
        // The certificates reach the host; the record of the result does not need it.
        assert!(crate::mutation_applies_to_host(
            "transfers.cpanel_imports.certificates"
        ));
        assert!(!crate::mutation_applies_to_host(
            "transfers.cpanel_imports.complete"
        ));
        let dir = crate::test_dir::TestDir::new("xpanel-import-complete");
        let store = StateStore::new(xpanel_state::StateStoreConfig {
            root: dir.to_path_buf(),
            state_gid: None,
        });
        let aid = "55555555-5555-4555-8555-555555555555";
        write_all(
            &store,
            &[json!({ "id": "i1", "state": "importing", "createdAccountId": aid, "result": {} })],
        )
        .unwrap();
        let bound = certificates(&store, &json!({ "id": "i1", "certificates": [] })).unwrap();
        assert_eq!(bound["_accountId"], aid);
        let rec = read_all(&store).unwrap().remove(0);
        assert_eq!(
            (rec["state"].as_str(), &rec["result"]["certificates"]),
            (Some("importing"), &json!(0))
        );

        complete(
            &store,
            &json!({ "id": "i1", "restore": { "home": "x" }, "leechApplied": 0 }),
        )
        .unwrap();
        let rec = read_all(&store).unwrap().remove(0);
        assert_eq!(
            (rec["state"].as_str(), &rec["result"]["home"]),
            (Some("imported"), &json!("x"))
        );
        // Neither step runs twice: the import is no longer restoring.
        for again in [
            certificates(&store, &json!({ "id": "i1", "certificates": [] })),
            complete(&store, &json!({ "id": "i1", "restore": {} })),
        ] {
            assert_eq!(again.unwrap_err().code, ErrorCode::Conflict);
        }
    }

    #[test]
    fn only_an_import_read_back_whole_gives_up_its_archive() {
        let dir = crate::test_dir::TestDir::new("xpanel-import-archives");
        let store = StateStore::from_root(&*dir);
        let row = |kind: &str, state: &str| json!({ "kind": kind, "state": state });
        let whole = json!([
            row("files", "passed"),
            row("files", "differs"),
            row("database", "passed"),
            row("site", "failed"),
        ]);
        let record = |id: &str, state: &str, checks: Value| json!({ "id": id, "state": state, "unmapped": [], "result": { "checks": checks } });
        let lost = json!([row("files", "passed"), row("mailbox", "failed")]);
        let unread = json!([row("files", "passed"), row("database", "unverified")]);
        let mut records = vec![
            record("done", "imported", whole.clone()),
            record("lost", "imported", lost),
            record("unread", "imported", unread.clone()),
            record("unchecked", "imported", Value::Null),
            record("failed", "failed", whole.clone()),
            record("syncing", "syncing", whole.clone()),
            record("partial", "imported", whole.clone()),
            record("skipped", "imported", whole.clone()),
            record("synced", "imported", unread),
        ];
        records[6]["syncReviewRequired"] = json!(true);
        records[7]["unmapped"] = json!([{ "code": "database-skipped" }]);
        records[8]["lastSync"] = json!({ "checks": whole });
        write_all(&store, &records).unwrap();
        let archive = |r: &Value| {
            let rel = archive_rel(r["id"].as_str().unwrap());
            store.server_settings().resolve_rel(&rel).unwrap()
        };
        std::fs::create_dir_all(archive(&records[0]).parent().unwrap()).unwrap();
        for r in &records {
            std::fs::write(archive(r), "archive").unwrap();
        }

        release(&store).unwrap();
        let kept: Vec<_> = records
            .iter()
            .filter(|r| archive(r).exists())
            .map(|r| r["id"].as_str().unwrap())
            .collect();
        let expected = [
            "lost",
            "unread",
            "unchecked",
            "failed",
            "syncing",
            "partial",
            "skipped",
        ];
        assert_eq!(kept, expected);
        // The records keep what the report and a later look read.
        assert_eq!(read_all(&store).unwrap(), records);
        let again = json!({ "expectedRevision": revision(&records[0]), "action": "import", "planFromSource": true });
        let said = import(&store, &json!({ "id": "done", "body": again })).unwrap_err();
        assert_eq!(said.message, "this import is done: the account is here");
    }

    #[test]
    fn a_restart_settles_every_step_whose_job_nobody_follows_any_more() {
        let dir = crate::test_dir::TestDir::new("xpanel-import-restart");
        let store = StateStore::from_root(&*dir);
        let states = [
            "fetching",
            "inspecting",
            "importing",
            "syncing",
            "review",
            "queued",
        ];
        let records = states.map(|s| json!({ "id": s, "state": s, "syncReviewRequired": false }));
        write_all(&store, &records).unwrap();
        list(&store).unwrap();
        let rows = read_all(&store).unwrap();
        let after: Vec<_> = rows.iter().map(|r| r["state"].as_str().unwrap()).collect();
        assert_eq!(
            after,
            ["failed", "failed", "failed", "imported", "review", "failed"]
        );
        for (rec, said) in rows.iter().zip(["fetching", "reading", "import"]) {
            assert!(rec["error"].as_str().unwrap().contains(said), "{rec}");
        }
        assert!(
            rows[5]["error"]
                .as_str()
                .unwrap()
                .contains("before its turn")
        );
        // The host may still be at the sync, or have ended it halfway.
        assert_eq!(rows[3]["syncError"], SYNC_REVIEW);
        assert_eq!(rows[3]["syncReviewRequired"], true);
    }

    #[test]
    fn a_certificate_goes_to_its_domain() {
        let plan = json!({
            "domains": [{ "name": "shop.example" }],
            "certificates": [
                { "names": ["shop.example", "www.shop.example", "mail.shop.example"], "hasKey": true, "domain": "shop.example" },
                { "names": ["shop.example"], "hasKey": false, "domain": "shop.example" },
                { "names": ["www.shop.example"], "hasKey": true, "domain": null },
                { "names": ["gone.example"], "hasKey": true, "domain": "gone.example" },
            ],
        });
        assert_eq!(
            certificate_choices(&plan),
            [json!({ "index": 0, "domain": "shop.example" })]
        );
        let note = |end: &str, acme| certificate_note(end, acme, "2026-12-23T00:00:00.000Z");
        for acme in [true, false] {
            let expired = note("2025-12-01T00:00:00.000Z", acme).unwrap();
            assert!(expired.starts_with("certificate-expired: "));
        }
        let later = "2027-12-01T00:00:00.000Z";
        assert!(
            note(later, true)
                .unwrap()
                .starts_with("certificate-renews: ")
        );
        assert_eq!(note(later, false), None);
    }

    #[test]
    fn a_planned_redirect_is_the_address_and_status_the_reader_wrote() {
        let to = planned_redirect(&json!({
            "name": "go.example", "redirect": { "to": "https://a.example/x", "code": 302 },
        }))
        .unwrap();
        assert_eq!((to.to.as_str(), to.code), ("https://a.example/x", 302));
        for domain in [
            json!({ "name": "a.example" }),
            json!({ "name": "a.example", "redirect": null }),
            json!({ "name": "a.example", "redirect": { "to": "https://a.example", "code": 70000 } }),
            json!({ "name": "a.example", "redirect": { "code": 301 } }),
        ] {
            assert!(planned_redirect(&domain).is_none(), "{domain}");
        }
    }

    #[test]
    fn a_plan_too_small_for_the_account_is_refused_with_every_count_it_lacks() {
        let mut caps = crate::default_plan_caps();
        caps.addon_domains = Limit::Bounded(5);
        caps.databases = Limit::Bounded(2);
        caps.ftp_accounts = Limit::Bounded(1);
        caps.subdomains = Limit::Unlimited;
        let domain = |kind: &str| json!({ "kind": kind });
        let mut plan = json!({
            "domains": [domain("primary")],
            "databases": [{}, {}],
            "mailboxes": [{ "ftpDir": "public_html" }, {}],
            // The account's own login, which no plan counts.
            "sourceUsername": "bob", "ftpAccounts": [{ "sourceLogin": "bob" }],
        });
        assert!(plan_shortfall("default", &caps, &plan).is_none());
        for _ in 0..8 {
            plan["domains"]
                .as_array_mut()
                .unwrap()
                .push(domain("addon"));
        }
        plan["domains"]
            .as_array_mut()
            .unwrap()
            .push(domain("subdomain"));
        plan["ftpAccounts"] = json!([{}]);
        let e = plan_shortfall("default", &caps, &plan).unwrap();
        assert_eq!(e.code, ErrorCode::LimitExceeded);
        assert_eq!(
            e.message,
            "plan default cannot hold this account: addonDomains 8 > 5, ftpAccounts 2 > 1; \
             choose a plan with room or raise its limits"
        );
        assert_eq!(e.detail["stateChanged"], false);
        assert_eq!(
            e.detail["planShortfall"][0],
            json!({ "cap": "addonDomains", "needed": 8, "allowed": 5 })
        );
    }

    #[test]
    fn two_archives_that_name_one_database_conflict_at_review() {
        let dir = crate::test_dir::TestDir::new("xpanel-import-names");
        let store = StateStore::from_root(&*dir);
        let plan = |user: &str, database: &str| {
            json!({
                "account": { "username": user }, "domains": [],
                "databases": [{ "name": database }], "dbUsers": [{ "name": "shopuser" }],
            })
        };
        let rec =
            |id: &str, state: &str, plan: Value| json!({ "id": id, "state": state, "plan": plan });
        write_all(
            &store,
            &[
                rec("a", "review", plan("first", "shop")),
                rec("b", "failed", plan("second", "blog")),
                rec("c", "inspecting", Value::Null),
                rec("d", "review", plan("fourth", "blog")),
            ],
        )
        .unwrap();
        // The archive read first keeps a name; a failed import holds none, and neither does
        // one read later.
        assert_eq!(
            conflicts(&store, "c", &plan("third", "Shop")).unwrap(),
            [
                json!({ "kind": "database", "value": "Shop", "pending": true }),
                json!({ "kind": "database-user", "value": "shopuser", "pending": true }),
            ]
        );
        assert!(
            conflicts(&store, "a", &plan("first", "shop"))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            conflicts(&store, "c", &plan("third", "blog")).unwrap(),
            [json!({ "kind": "database-user", "value": "shopuser", "pending": true })]
        );
    }

    #[test]
    fn a_page_sees_the_plan_without_password_hashes_and_no_plan_before_inspection() {
        let waiting = project(&json!({ "id": "x", "plan": null, "result": null }));
        assert_eq!(waiting["plan"], Value::Null);
        assert_eq!(waiting["result"], Value::Null);
        assert!(project(&json!({ "id": "x" })).get("plan").is_none());
        let read = project(&json!({ "id": "x", "plan": {
            "account": { "user": "bob", "authString": "$6$a" },
            "mailboxes": [{ "address": "a@b.test", "authString": "$6$b" }],
            "applications": [{ "name": "shop", "variables": ["API_KEY"], "env": { "API_KEY": "word1" } }],
            "dbUsers": [], "ftpAccounts": null, "siteLines": [{ "folder": "", "lines": "SetEnv KEY x" }] },
            "sourceFacts": { "webFiles": [{ "path": "/x", "text": "SetEnv KEY x" }] },
            "unmapped": [{ "code": "database-skipped", "message": "old" }, { "code": "cron-paused", "message": "3" }] }));
        assert!(!read.to_string().contains("SetEnv"));
        assert_eq!(read["unmapped"][0]["missing"], true);
        assert!(read["unmapped"][1].get("missing").is_none());
        assert_eq!(
            read["plan"]["applications"],
            json!([{ "name": "shop", "variables": ["API_KEY"] }])
        );
        assert!(read["plan"]["account"].get("authString").is_none());
        assert!(read["plan"]["mailboxes"][0].get("authString").is_none());
        assert_eq!(read["plan"]["mailboxes"][0]["address"], "a@b.test");
        assert_eq!(read["plan"]["ftpAccounts"], Value::Null);
    }

    #[test]
    fn a_move_is_refused_before_it_copies_when_no_account_could_be_made() {
        let dir = crate::test_dir::TestDir::new("xpanel-move-refused");
        let store = StateStore::from_root(&*dir);
        let caller: CallerContext = serde_json::from_value(json!({
            "principal": { "kind": "root", "id": "r", "username": "root" }, "team": null, "sessionId": null,
            "apiTokenId": null, "scopes": ["*"], "tokenAccounts": [], "tokenDomains": [], "mailboxUserId": null,
            "mfaVerified": true, "forcePasswordChange": false, "totpEnabled": false, "isMailbox": false,
            "mailbox": null, "impersonator": null, "cliPeer": true,
        }))
        .unwrap();
        let ask = |with: Value| {
            let body = json!({ "sources": [{}], "parallelism": 1, "importWith": with });
            fetch_create(&store, &caller, &body).map_err(|e| e.message)
        };
        let refused = ask(json!({ "planId": "p" })).unwrap_err();
        assert!(
            refused.contains("server settings are not saved"),
            "{refused}"
        );
    }

    #[test]
    fn a_restore_and_a_sync_bring_the_lines_of_the_old_web_server() {
        let lines = json!([{ "folder": "shop", "lines": "Header set X 1\n" }]);
        let rec = json!({ "createdAccountId": "a1", "plan": { "siteLines": lines }, "result": {} });
        for delta in [false, true] {
            assert_eq!(restore_request(&rec, json!({}), delta)["siteLines"], lines);
        }
        let none = json!({ "createdAccountId": "a1", "plan": {}, "result": {} });
        assert!(
            restore_request(&none, json!({}), false)
                .get("siteLines")
                .is_none()
        );
    }

    #[test]
    fn an_extension_the_old_php_had_and_this_one_lacks_is_named_until_it_is_installed() {
        use crate::transfer_runs::{PHP_EXTENSIONS, PhpInstall};
        let observed = json!({ "state": "read", "installable": ["7.4"], "versions": [
            { "version": "5.6", "fpmInstalled": true, "extensions": [{ "module": "imagick", "installed": true }] },
            { "version": "8.3", "fpmInstalled": true, "extensions": [{ "module": "redis", "installed": false }] } ] });
        let mut read = json!({ "unmapped": [], "plan": { "warnings": [], "domains": [], "phpExtensions": {
            "5.4": ["imagick", "mcrypt", "mysql"], "8.3": ["redis"] } } });
        php_warnings(&mut read, &observed, "8.3");
        let lines = |rec: &Value| -> Vec<String> {
            list_ref(&rec["plan"]["warnings"])
                .map(|w| {
                    assert_eq!(w["code"], PHP_EXTENSIONS);
                    w["message"].as_str().unwrap().to_owned()
                })
                .collect()
        };
        let said = lines(&read);
        assert_eq!(said.len(), 2, "{said:?}");
        // PHP 5.6 still has mysql in its database package.
        assert!(said[0].starts_with(
            "PHP 5.4 of the old server has the extensions mcrypt, which PHP 5.6 here lacks"
        ));
        assert!(said[1].starts_with("PHP 8.3 of the old server has the extensions redis,"));
        // After the installation only what no package source offers is left.
        php_installed(
            &mut read,
            &["no package has it", "ionCube did not answer"].map(|line| PhpInstall {
                code: PHP_EXTENSIONS,
                version: Some("8.3".to_owned()),
                line: line.to_owned(),
                missing: Some(line.to_owned()),
            }),
        );
        assert_eq!(lines(&read), ["no package has it. ionCube did not answer"]);
    }

    #[test]
    fn a_php_version_this_host_does_not_run_is_named_in_the_review() {
        let observed = json!({ "state": "read", "installable": ["7.2", "8.1", "8.4"], "versions": [
            { "version": "7.4", "fpmInstalled": true },
            { "version": "8.1", "fpmInstalled": false }, { "version": "8.3", "fpmInstalled": true } ] });
        let mut read = json!({ "unmapped": [], "plan": { "warnings": [], "domains": [
            { "name": "a.example", "phpVersion": "8.1" }, { "name": "b.example", "phpVersion": "8.1" },
            { "name": "c.example", "phpVersion": "8.3" }, { "name": "d.example" },
            { "name": "old.example", "phpVersion": "5.6" }, { "name": "new.example", "phpVersion": "8.6" } ] } });
        php_warnings(&mut read, &observed, "8.3");
        assert_eq!(read["unmapped"][0]["tag"], "partial");
        let plan = &read["plan"];
        // what a server transfer installs before its accounts
        assert_eq!(plan["phpInstallable"], json!(["7.2", "8.1", "8.4"]));
        let w = plan["warnings"].as_array().unwrap();
        let line = |version: &str| {
            w.iter()
                .find(|x| {
                    x["message"]
                        .as_str()
                        .is_some_and(|m| m.starts_with(&format!("PHP {version} ")))
                })
                .unwrap_or_else(|| panic!("{version}: {w:?}"))
        };
        assert_eq!(w.len(), 6, "{w:?}");
        assert_eq!(line("8.1")["code"], "php-version-installable");
        assert!(
            line("8.1")["message"]
                .as_str()
                .unwrap()
                .ends_with("or a.example, b.example would run on PHP 8.3")
        );
        // not built here: the nearest version above, else the highest below, never the default;
        // one that has to be installed first is asked for like any other
        assert_eq!(line("5.6")["code"], "php-version-not-built");
        assert_eq!(
            line("5.6")["message"],
            "PHP 5.6 is not built for this system, so old.example would run on PHP 7.2, the nearest version this system can install"
        );
        assert!(
            line("7.2")["message"]
                .as_str()
                .unwrap()
                .ends_with("or old.example would run on PHP 7.4")
        );
        assert!(
            line("8.6")["message"]
                .as_str()
                .unwrap()
                .contains("new.example would run on PHP 8.4")
        );
        assert_eq!(php_missing(&plan["domains"], &json!(null)).len(), 4);
        // Nothing to install: the site runs on what is here.
        let mut observed = observed.clone();
        observed["installable"] = json!([]);
        let mut read = json!({ "unmapped": [], "plan": { "warnings": [],
            "domains": [{ "name": "old.example", "phpVersion": "5.4" }] } });
        php_warnings(&mut read, &observed, "8.3");
        assert_eq!(
            read["plan"]["warnings"][0]["message"],
            "PHP 5.4 is not built for this system, so old.example would run on PHP 7.4, the nearest version installed here"
        );
        assert_eq!(read["plan"]["phpInstallable"], json!([]));
    }

    #[test]
    fn a_site_older_than_every_packaged_version_goes_to_the_one_built_from_source() {
        let review = |installable: Value, installed: &[&str]| {
            let versions: Vec<Value> = installed
                .iter()
                .map(|v| json!({ "version": v, "fpmInstalled": true }))
                .collect();
            let host = json!({ "state": "read", "installable": installable, "versions": versions });
            let mut read = json!({ "unmapped": [], "plan": { "warnings": [], "domains": [
                { "name": "old.example", "phpVersion": "5.3" },
                { "name": "less.example", "phpVersion": "5.4" },
                { "name": "none.example", "phpVersion": "5.5" } ] } });
            php_warnings(&mut read, &host, "8.3");
            read["plan"].clone()
        };
        let messages = |plan: &Value| -> Vec<String> {
            list_ref(&plan["warnings"])
                .map(|w| w["message"].as_str().unwrap().to_owned())
                .collect()
        };
        let plan = review(json!(["8.4", "5.4"]), &["5.6", "8.3"]);
        assert_eq!(plan["phpInstallable"], json!(["5.4"]));
        let mut lines = messages(&plan);
        assert_eq!(
            lines.remove(0),
            "PHP 5.4 gets no more fixes from its makers and is meant for old.example, less.example; the other choice is PHP 5.6, which you can set for a site after the import"
        );
        assert_eq!(
            lines[0],
            "PHP 5.3 is not built for this system, so old.example would run on PHP 5.4, the nearest version this system can install"
        );
        assert!(lines[1].contains("none.example would run on PHP 5.6, the nearest"));
        assert!(
            lines[2].starts_with("PHP 5.4 is not installed here and this system can install it")
                && lines[2].ends_with("or old.example, less.example would run on PHP 5.6")
        );

        let plan = review(json!(["8.4"]), &["5.4", "5.6", "8.3"]);
        assert_eq!(plan["phpInstallable"], json!([]));
        let lines = messages(&plan);
        assert_eq!(lines.len(), 3);
        assert!(lines[0].contains("the other choice is PHP 5.6"));
        assert!(lines[1].contains("old.example would run on PHP 5.4, the nearest"));
        assert!(lines[2].contains("none.example would run on PHP 5.6, the nearest"));
    }

    #[test]
    fn a_source_that_names_no_php_version_is_told_apart_from_a_version_missing_here() {
        // The lab case: every site of the source runs PHP 8.5 and this host has 8.3 only.
        let host = json!({ "state": "read", "installable": ["8.4", "8.5"], "versions": [
            { "version": "8.3", "fpmInstalled": true } ] });
        let domains = json!([
            { "name": "named.example", "kind": "primary", "phpVersion": "8.5" },
            { "name": "unnamed.example", "kind": "addon", "redirect": null },
            { "name": "mail.example", "kind": "addon", "redirect": null, "withoutSite": true },
            { "name": "gone.example", "kind": "addon", "redirect": { "to": "https://named.example" } },
            { "name": "www.unnamed.example", "kind": "alias" } ]);
        let review = |observed: &Value| {
            let mut read =
                json!({ "unmapped": [], "plan": { "warnings": [], "domains": domains } });
            php_warnings(&mut read, observed, "8.3");
            read
        };
        let read = review(&host);
        let w = read["plan"]["warnings"].as_array().unwrap();
        assert_eq!(w.len(), 2, "{w:?}");
        assert_eq!(w[0]["code"], "php-version-unknown");
        assert_eq!(
            w[0]["message"],
            "the source names no PHP version for unnamed.example: each would run on PHP 8.3, the default here"
        );
        assert_eq!(w[1]["code"], "php-version-installable");
        assert!(
            w[1]["message"]
                .as_str()
                .unwrap()
                .ends_with("or named.example would run on PHP 8.3")
        );
        assert_eq!(read["plan"]["phpInstallable"], json!(["8.5"]));
        assert_eq!(read["unmapped"].as_array().unwrap().len(), 2);
        // What a move then installs: the version that came needs no line, a failure says why.
        let outcome =
            |version: Option<&str>, missing: Option<&str>| crate::transfer_runs::PhpInstall {
                code: crate::transfer_runs::PHP_VERSION,
                version: version.map(str::to_owned),
                line: "what became of it".to_owned(),
                missing: missing.map(str::to_owned),
            };
        for (outcomes, left) in [
            (vec![], None),
            (vec![outcome(Some("8.5"), None)], None),
            (vec![outcome(Some("8.4"), Some("why"))], None),
            (
                vec![outcome(Some("8.5"), Some("why"))],
                Some("what became of it"),
            ),
            (vec![outcome(None, Some("why"))], Some("what became of it")),
        ] {
            let mut rec = read.clone();
            php_installed(&mut rec, &outcomes);
            for list in [&rec["plan"]["warnings"], &rec["unmapped"]] {
                assert_eq!(list[0]["code"], "php-version-unknown");
                assert_eq!(list[1]["message"].as_str(), left);
            }
        }
        // An unread host is said as such: no version is called missing or installable.
        let read = review(&json!(null));
        let codes: Vec<&str> = read["plan"]["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|x| x["code"].as_str())
            .collect();
        assert_eq!(codes, ["php-version-unknown", "php-versions-unread"]);
        assert_eq!(read["plan"]["phpInstallable"], json!([]));
    }
}
