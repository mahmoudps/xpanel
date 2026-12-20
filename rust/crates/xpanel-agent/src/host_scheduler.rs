//! Scheduled tasks of the server owner with their library scripts, the triggers that start one
//! task after another, the inbound webhooks that start a script, and the saved terminal commands.
//! Each runs as a systemd unit the reconciler writes; `xpanel-host-task` keeps its log and the
//! record of its runs. Times are UTC.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{Extension, Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::Response;
use axum::routing::post;
use bytes::Bytes;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{AuditOutcome, ErrorCode, Result, XpanelError};
use xpanel_db::NewAuditEntry;
use xpanel_os::systemd::{
    HOST_TASK_LOG_DIR, HostHook, HostScheduler, HostScript, HostTask, HostTaskCycle, HostTaskType,
    HostTasksRenderInput, HostTrigger, host_task_unit, render_host_tasks,
};

use crate::crypto_util::sha256_hex;
use crate::error::{json_no_store, xpanel_err, xpanel_err_detail};
use crate::host_call::{self as call, HostCall, invalid, new_id, refused, revision, save, saved};
use crate::peer_auth::VerifiedRequestPeer;
use crate::ports::now_iso_millis_utc;
use crate::routes::{
    AgentAppState, RouteError, acquire_inflight, parse_json_value, verify_service,
};
use crate::state_store::{atomic_write_json, read_json_if_exists};

const FILE: &str = "host-scheduler.json";
const COMMANDS_FILE: &str = "saved-commands.json";
const TASKS_MAX: usize = 100;
const SCRIPTS_MAX: usize = 100;
const TRIGGERS_MAX: usize = 200;
const HOOKS_MAX: usize = 50;
const COMMANDS_MAX: usize = 200;
const SCRIPT_MAX_BYTES: usize = 65_536;
const COMMAND_MAX_CHARS: usize = 4000;
const LOG_SHOWN_BYTES: u64 = 64 * 1024;
const CALLS_PATH: &str = "/var/lib/xpanel/svc/hook-calls.json";
const CALLS_KEPT: usize = 100;
const CALLS_PER_MINUTE: usize = 30;

/// The times of the last minute's calls of each saved webhook.
static RECENT_CALLS: Mutex<BTreeMap<String, Vec<Instant>>> = Mutex::new(BTreeMap::new());

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct SavedCommand {
    id: String,
    name: String,
    content: String,
}

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    Router::new()
        .route(
            "/host/tasks",
            call::get(tasks_view).merge(call::post(task_save)),
        )
        .route(
            "/host/tasks/{id}",
            call::put(task_save).merge(call::delete(task_remove)),
        )
        .route(
            "/host/scripts",
            call::get(scripts_view).merge(call::post(script_save)),
        )
        .route(
            "/host/scripts/{id}",
            call::put(script_save).merge(call::delete(script_remove)),
        )
        .route(
            "/host/triggers",
            call::get(triggers_view).merge(call::post(trigger_save)),
        )
        .route(
            "/host/triggers/{id}",
            call::put(trigger_save).merge(call::delete(trigger_remove)),
        )
        .route(
            "/host/hooks",
            call::get(hooks_view).merge(call::post(hook_add)),
        )
        .route("/host/hooks/{id}", call::delete(hook_remove))
        .route("/host/hooks/{id}/rotate", call::post(hook_rotate))
        .route("/host/hooks/{id}/call", post(hook_call))
        .route(
            "/host/saved-commands",
            call::get(commands_view).merge(call::post(command_save)),
        )
        .route(
            "/host/saved-commands/{id}",
            call::put(command_save).merge(call::delete(command_remove)),
        )
        .route("/host/tasks/{id}/run", call::post(run_now))
        .route("/host/scripts/{id}/run", call::post(run_now))
        .route(
            "/host/tasks/{id}/log",
            call::get(log_view).merge(call::delete(log_clear)),
        )
        .route(
            "/host/scripts/{id}/log",
            call::get(log_view).merge(call::delete(log_clear)),
        )
        .route("/host/triggers/{id}/log", call::get(log_view))
        .route("/host/hooks/{id}/log", call::get(log_view))
}

fn load(op: &HostCall) -> Result<HostScheduler> {
    Ok(saved(&op.state, FILE)?.unwrap_or_default())
}

fn unknown() -> XpanelError {
    refused(
        ErrorCode::NotFound,
        "entry_unknown",
        "this entry no longer exists",
    )
}

/// One row of a form: the fields it sent over the neutral values of a row.
fn row<T: DeserializeOwned>(op: &HostCall, id: &str, neutral: Value) -> Result<T> {
    let mut fields = neutral;
    if let (Some(fields), Some(sent)) = (fields.as_object_mut(), op.body.as_object()) {
        fields.extend(sent.clone());
        fields.insert("id".to_owned(), json!(id));
    }
    serde_json::from_value(fields).map_err(|_| {
        invalid(
            "settings_invalid",
            "these settings are not complete or not valid",
        )
    })
}

/// The id a save is about: the one in its path, or a new one.
fn target(op: &HostCall) -> String {
    match op.param("id") {
        "" => new_id(),
        id => id.to_owned(),
    }
}

/// Replaces the row with the same id, or adds it when the path named none.
fn put<T>(op: &HostCall, rows: &mut Vec<T>, next: T, id_of: fn(&T) -> &str) -> Result<()> {
    match rows.iter_mut().find(|r| id_of(r) == id_of(&next)) {
        Some(row) => *row = next,
        None if op.param("id").is_empty() => rows.push(next),
        None => return Err(unknown()),
    }
    Ok(())
}

fn take<T>(rows: &mut Vec<T>, id: &str, id_of: fn(&T) -> &str) -> Result<()> {
    let before = rows.len();
    rows.retain(|r| id_of(r) != id);
    if rows.len() == before {
        return Err(unknown());
    }
    Ok(())
}

/// Rules across rows, and everything the units need. Triggers start a task with nobody watching,
/// so they never form a loop.
fn check(next: &HostScheduler, domains: BTreeMap<String, String>, op: &HostCall) -> Result<()> {
    let full = next.tasks.len() > TASKS_MAX
        || next.scripts.len() > SCRIPTS_MAX
        || next.triggers.len() > TRIGGERS_MAX
        || next.hooks.len() > HOOKS_MAX;
    if full {
        return Err(refused(
            ErrorCode::Conflict,
            "list_full",
            "the list is full",
        ));
    }
    check_rows(next)?;
    let input = HostTasksRenderInput {
        family: op.state.os.family,
        domains,
    };
    render_host_tasks(next, &input).map(|_| ())
}

fn check_rows(next: &HostScheduler) -> Result<()> {
    let names = next
        .tasks
        .iter()
        .map(|t| (&t.name, &t.remark))
        .chain(next.scripts.iter().map(|s| (&s.name, &s.remark)))
        .chain(next.triggers.iter().map(|t| (&t.name, &t.remark)));
    for (name, remark) in names {
        if name.trim().is_empty() || remark.chars().count() > 200 {
            return Err(invalid(
                "name_required",
                "a name is required, and a remark has up to 200 characters",
            ));
        }
    }
    if next.hooks.iter().any(|h| h.name.trim().is_empty()) {
        return Err(invalid("name_required", "a name is required"));
    }
    if next.scripts.iter().any(|s| {
        s.content.trim().is_empty()
            || s.content.len() > SCRIPT_MAX_BYTES
            || s.content.contains('\0')
    }) {
        return Err(invalid(
            "script_content",
            "a script has text of up to 64 KB",
        ));
    }
    for task in &next.tasks {
        if task.task_type.is_backup() && !(1..=365).contains(&task.keep) {
            return Err(invalid("task_keep", "keep from 1 to 365 copies"));
        }
        if task.task_type.is_backup() && task.cycle == HostTaskCycle::Seconds {
            return Err(invalid(
                "task_cycle",
                "a backup cannot run on a cycle of seconds",
            ));
        }
    }
    let scripts: BTreeSet<&str> = next.scripts.iter().map(|s| s.id.as_str()).collect();
    let script_missing = next
        .tasks
        .iter()
        .filter(|t| t.task_type == HostTaskType::Script)
        .map(|t| &t.script_id)
        .chain(next.hooks.iter().map(|h| &h.script_id))
        .any(|id| !scripts.contains(id.as_str()));
    if script_missing {
        return Err(invalid(
            "script_in_use",
            "a task or webhook needs a script from the library; change it before removing the script",
        ));
    }
    let tasks: BTreeSet<&str> = next.tasks.iter().map(|t| t.id.as_str()).collect();
    let mut after: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for trigger in &next.triggers {
        let (from, to) = (trigger.task_id.as_str(), trigger.target_id.as_str());
        if !tasks.contains(from) || !tasks.contains(to) {
            return Err(invalid(
                "task_in_use",
                "a trigger needs both of its tasks; remove the trigger before the task",
            ));
        }
        if trigger.value.is_empty() || trigger.value.chars().count() > 1024 {
            return Err(invalid(
                "trigger_value",
                "the text to compare has 1 to 1024 characters",
            ));
        }
        after.entry(from).or_default().push(to);
    }
    // Taking away every task that starts no other one leaves only the loops.
    loop {
        let before = after.len();
        let starts: BTreeSet<&str> = after.keys().copied().collect();
        after.retain(|_, to| to.iter().any(|t| starts.contains(t)));
        if after.is_empty() {
            return Ok(());
        }
        if after.len() == before {
            return Err(invalid("trigger_loop", "triggers cannot form a loop"));
        }
    }
}

async fn change(
    op: &HostCall,
    edit: impl FnOnce(&mut HostScheduler) -> Result<()>,
) -> Result<String> {
    let previous = load(op)?;
    op.require_revision(&revision(&previous))?;
    let mut next = previous.clone();
    edit(&mut next)?;
    let domains = op.state.store.list_domains(None)?.into_iter();
    check(&next, domains.map(|d| (d.name, d.doc_root)).collect(), op)?;
    op.save_and_apply(FILE, &previous, &next).await?;
    Ok(revision(&next))
}

// Views

fn names<T>(rows: &[T], of: fn(&T) -> (&str, &str)) -> Value {
    rows.iter()
        .map(of)
        .map(|(id, name)| json!({ "id": id, "name": name }))
        .collect()
}

fn view(op: &HostCall, rows: impl FnOnce(&HostScheduler) -> (Value, Vec<String>)) -> Result<Value> {
    let all = load(op)?;
    let (rows, ids) = rows(&all);
    let runs: BTreeMap<String, Value> = ids
        .into_iter()
        .filter_map(|id| Some((id.clone(), read_runs(&id).pop()?)))
        .collect();
    Ok(json!({
        "revision": revision(&all),
        "rows": rows,
        "runs": runs,
        "tasks": names(&all.tasks, |t| (&t.id, &t.name)),
        "scripts": names(&all.scripts, |s| (&s.id, &s.name)),
        "observedAt": now_iso_millis_utc(),
    }))
}

async fn tasks_view(op: HostCall) -> Result<Value> {
    view(&op, |all| {
        let ids = all.tasks.iter().map(|t| t.id.clone()).collect();
        (json!(all.tasks), ids)
    })
}

async fn scripts_view(op: HostCall) -> Result<Value> {
    view(&op, |all| {
        let ids = all.scripts.iter().map(|s| s.id.clone()).collect();
        (json!(all.scripts), ids)
    })
}

async fn triggers_view(op: HostCall) -> Result<Value> {
    view(&op, |all| (json!(all.triggers), Vec::new()))
}

/// The digest of a webhook key stays here.
async fn hooks_view(op: HostCall) -> Result<Value> {
    view(&op, |all| {
        let rows = all.hooks.iter().map(|h| {
            json!({
                "id": h.id, "name": h.name, "scriptId": h.script_id, "createdAt": h.created_at,
            })
        });
        let ids = all.hooks.iter().map(|h| h.id.clone()).collect();
        (rows.collect(), ids)
    })
}

// Tasks, scripts and triggers

async fn task_save(op: HostCall) -> Result<Value> {
    let id = target(&op);
    let neutral = json!({
        "every": 0, "minute": 0, "hour": 0, "weekday": 0, "day": 1, "keep": 7,
        "enabled": true, "chained": false, "alert": false,
    });
    let mut task: HostTask = row(&op, &id, neutral)?;
    task.name = task.name.trim().to_owned();
    let revision = change(&op, |all| put(&op, &mut all.tasks, task, |t| &t.id)).await?;
    Ok(json!({ "id": id, "revision": revision }))
}

async fn task_remove(op: HostCall) -> Result<Value> {
    let id = op.param("id").to_owned();
    let revision = change(&op, |all| take(&mut all.tasks, &id, |t| &t.id)).await?;
    Ok(json!({ "id": id, "revision": revision }))
}

async fn script_save(op: HostCall) -> Result<Value> {
    let id = target(&op);
    let mut script: HostScript = row(&op, &id, json!({ "returns": "string" }))?;
    script.name = script.name.trim().to_owned();
    script.content = script.content.replace("\r\n", "\n");
    let revision = change(&op, |all| put(&op, &mut all.scripts, script, |s| &s.id)).await?;
    Ok(json!({ "id": id, "revision": revision }))
}

async fn script_remove(op: HostCall) -> Result<Value> {
    let id = op.param("id").to_owned();
    let revision = change(&op, |all| take(&mut all.scripts, &id, |s| &s.id)).await?;
    Ok(json!({ "id": id, "revision": revision }))
}

async fn trigger_save(op: HostCall) -> Result<Value> {
    let id = target(&op);
    let trigger: HostTrigger = row(&op, &id, json!({}))?;
    let revision = change(&op, |all| put(&op, &mut all.triggers, trigger, |t| &t.id)).await?;
    Ok(json!({ "id": id, "revision": revision }))
}

async fn trigger_remove(op: HostCall) -> Result<Value> {
    let id = op.param("id").to_owned();
    let revision = change(&op, |all| take(&mut all.triggers, &id, |t| &t.id)).await?;
    Ok(json!({ "id": id, "revision": revision }))
}

// Inbound webhooks

/// 244 random bits, shown once; only the digest is saved.
fn new_key() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

/// The answer that shows a key once, with the address the webhook is called at.
fn issued(id: &str, revision: &impl serde::Serialize, key: &str, address: Value) -> Value {
    let mut view = address;
    view["id"] = json!(id);
    view["revision"] = json!(revision);
    view["key"] = json!(key);
    view
}

async fn hook_add(op: HostCall) -> Result<Value> {
    let (id, key) = (new_id(), new_key());
    // A request never brings its own digest or date.
    let hook = HostHook {
        id: id.clone(),
        name: call::plain_text(&op.body, "name", 80)?,
        script_id: op.body["scriptId"].as_str().unwrap_or("").to_owned(),
        key_hash: sha256_hex(key.as_bytes()),
        created_at: now_iso_millis_utc(),
    };
    let address = crate::panel_binding::account_panel_address()?;
    let revision = change(&op, |all| {
        all.hooks.push(hook);
        Ok(())
    })
    .await?;
    Ok(issued(&id, &revision, &key, address))
}

async fn hook_rotate(op: HostCall) -> Result<Value> {
    let (id, key) = (op.param("id").to_owned(), new_key());
    let address = crate::panel_binding::account_panel_address()?;
    let revision = change(&op, |all| {
        let hook = all.hooks.iter_mut().find(|h| h.id == id);
        hook.ok_or_else(unknown)?.key_hash = sha256_hex(key.as_bytes());
        Ok(())
    })
    .await?;
    Ok(issued(&id, &revision, &key, address))
}

async fn hook_remove(op: HostCall) -> Result<Value> {
    let id = op.param("id").to_owned();
    let revision = change(&op, |all| take(&mut all.hooks, &id, |h| &h.id)).await?;
    Ok(json!({ "id": id, "revision": revision }))
}

type Calls = BTreeMap<String, Vec<Value>>;

fn record_call(id: &str, ip: &Value, outcome: &str) -> Result<()> {
    let path = Path::new(CALLS_PATH);
    let mut calls: Calls = read_json_if_exists(path).ok().flatten().unwrap_or_default();
    let rows = calls.entry(id.to_owned()).or_default();
    rows.insert(
        0,
        json!({ "at": now_iso_millis_utc(), "ip": ip, "outcome": outcome }),
    );
    rows.truncate(CALLS_KEPT);
    atomic_write_json(path, &calls, 0o600)
}

/// Whether one more call fits the minute of this webhook.
fn within_rate(recent: &mut Vec<Instant>, now: Instant) -> bool {
    recent.retain(|at| now.duration_since(*at) < Duration::from_secs(60));
    if recent.len() >= CALLS_PER_MINUTE {
        return false;
    }
    recent.push(now);
    true
}

/// One inbound call, which the panel API passes on with the key it was given. Nothing of the
/// request reaches the script, and a call that cannot be recorded does not run.
async fn receive(state: &AgentAppState, id: &str, body: &Value) -> Result<StatusCode> {
    let all: HostScheduler = saved(state, FILE)?.unwrap_or_default();
    // Only saved webhooks reach the limiter, so a scan of made-up ids never grows it.
    let Some(hook) = all.hooks.iter().find(|h| h.id == id) else {
        return Ok(StatusCode::FORBIDDEN);
    };
    let fits = {
        let mut recent = RECENT_CALLS.lock().unwrap_or_else(|p| p.into_inner());
        within_rate(recent.entry(id.to_owned()).or_default(), Instant::now())
    };
    if !fits {
        return Ok(StatusCode::TOO_MANY_REQUESTS);
    }
    let key = body["key"].as_str().unwrap_or("");
    let known = crate::crypto_util::constant_time_eq(
        sha256_hex(key.as_bytes()).as_bytes(),
        hook.key_hash.as_bytes(),
    );
    state
        .db
        .append_audit(NewAuditEntry {
            actor: "anonymous".to_owned(),
            action: "server.hook.called".to_owned(),
            target: format!("hook:{id}"),
            detail: BTreeMap::from([("ip".to_owned(), body["ip"].clone())]),
            outcome: if known {
                AuditOutcome::Ok
            } else {
                AuditOutcome::Denied
            },
            principal_id: None,
            ip: None,
        })
        .await?;
    if !known {
        record_call(id, &body["ip"], "refused")?;
        return Ok(StatusCode::FORBIDDEN);
    }
    let started = start(state, id).await;
    record_call(
        id,
        &body["ip"],
        if started.is_ok() { "ran" } else { "failed" },
    )?;
    started.map(|()| StatusCode::ACCEPTED)
}

async fn hook_call(
    State(state): State<Arc<AgentAppState>>,
    UrlPath(id): UrlPath<String>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> std::result::Result<Response, RouteError> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = verify_service(&state, peer.as_deref(), &headers, &uri).await?;
    let status = receive(&state, &id, &parse_json_value(&body, &uri)?)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(
        StatusCode::OK,
        &json!({ "status": status.as_u16() }),
    ))
}

// Runs and logs

fn log_file(id: &str, kind: &str) -> PathBuf {
    Path::new(HOST_TASK_LOG_DIR).join(format!("{id}.{kind}"))
}

/// The records `xpanel-host-task` keeps, one JSON object per line, the newest last.
fn read_runs(id: &str) -> Vec<Value> {
    fs::read_to_string(log_file(id, "runs"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// The end of a log that can be large, from a whole line.
fn read_tail(path: &Path) -> std::io::Result<(String, bool)> {
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((String::new(), false)),
        Err(e) => return Err(e),
    };
    let size = file.metadata()?.len();
    let cut = size > LOG_SHOWN_BYTES;
    if cut {
        file.seek(SeekFrom::Start(size - LOG_SHOWN_BYTES))?;
    }
    let mut bytes = Vec::new();
    file.take(LOG_SHOWN_BYTES).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let text = match text.split_once('\n') {
        Some((_, rest)) if cut => rest.to_owned(),
        _ => text,
    };
    Ok((text, cut))
}

/// A trigger has no unit of its own: its log is the one of the task it watches.
fn runnable(op: &HostCall) -> Result<String> {
    let (all, id) = (load(op)?, op.param("id"));
    if let Some(trigger) = all.triggers.iter().find(|t| t.id == id) {
        return Ok(trigger.task_id.clone());
    }
    let known = all.tasks.iter().any(|t| t.id == id)
        || all.scripts.iter().any(|s| s.id == id)
        || all.hooks.iter().any(|h| h.id == id);
    if known {
        Ok(id.to_owned())
    } else {
        Err(unknown())
    }
}

async fn log_view(op: HostCall) -> Result<Value> {
    let id = runnable(&op)?;
    let (log, truncated) = read_tail(&log_file(&id, "log")).map_err(|e| {
        xpanel_err(
            ErrorCode::ServiceUnavailable,
            format!("the log could not be read: {e}"),
        )
    })?;
    let runs: Vec<Value> = read_runs(&id).into_iter().rev().collect();
    let mut calls: Calls = read_json_if_exists(Path::new(CALLS_PATH))?.unwrap_or_default();
    Ok(json!({
        "id": id,
        "log": log,
        "truncated": truncated,
        "runs": runs,
        "calls": calls.remove(&id).unwrap_or_default(),
    }))
}

async fn log_clear(op: HostCall) -> Result<Value> {
    let id = runnable(&op)?;
    for kind in ["log", "runs"] {
        match fs::remove_file(log_file(&id, kind)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(xpanel_err(
                    ErrorCode::ServiceUnavailable,
                    format!("the log could not be cleared: {e}"),
                ));
            }
            _ => {}
        }
    }
    Ok(json!({ "id": id }))
}

async fn start(state: &AgentAppState, id: &str) -> Result<()> {
    let unit = host_task_unit(id)?;
    let argv = ["/usr/bin/systemctl", "start", "--no-block", &unit].map(str::to_owned);
    let done = state.executor.run_command(&argv).await?;
    if !done.ok {
        return Err(xpanel_err_detail(
            ErrorCode::ServiceUnavailable,
            "the task could not be started",
            &[("output", json!(done.stderr.trim()))],
        ));
    }
    Ok(())
}

async fn run_now(op: HostCall) -> Result<Value> {
    let id = runnable(&op)?;
    start(&op.state, &id).await?;
    Ok(json!({ "id": id, "state": "requested" }))
}

// Saved terminal commands

async fn commands_view(op: HostCall) -> Result<Value> {
    let rows: Vec<SavedCommand> = saved(&op.state, COMMANDS_FILE)?.unwrap_or_default();
    Ok(json!({ "revision": revision(&rows), "rows": rows }))
}

async fn change_commands(
    op: &HostCall,
    edit: impl FnOnce(&mut Vec<SavedCommand>) -> Result<()>,
) -> Result<String> {
    let mut rows: Vec<SavedCommand> = saved(&op.state, COMMANDS_FILE)?.unwrap_or_default();
    op.require_revision(&revision(&rows))?;
    edit(&mut rows)?;
    if rows.len() > COMMANDS_MAX {
        return Err(refused(
            ErrorCode::Conflict,
            "list_full",
            "the list is full",
        ));
    }
    save(&op.state, COMMANDS_FILE, &rows)?;
    Ok(revision(&rows))
}

async fn command_save(op: HostCall) -> Result<Value> {
    let id = target(&op);
    let mut command: SavedCommand = row(&op, &id, json!({}))?;
    command.name = call::plain_text(&op.body, "name", 80)?;
    command.content = command.content.replace("\r\n", "\n");
    let plain = !command
        .content
        .contains(|c: char| c.is_control() && !matches!(c, '\n' | '\t'));
    if command.name.is_empty()
        || command.content.trim().is_empty()
        || command.content.chars().count() > COMMAND_MAX_CHARS
        || !plain
    {
        return Err(invalid(
            "command_content",
            "a saved command has a name and text of up to 4000 characters",
        ));
    }
    let revision = change_commands(&op, |rows| put(&op, rows, command, |c| &c.id)).await?;
    Ok(json!({ "id": id, "revision": revision }))
}

async fn command_remove(op: HostCall) -> Result<Value> {
    let id = op.param("id").to_owned();
    let revision = change_commands(&op, |rows| take(rows, &id, |c| &c.id)).await?;
    Ok(json!({ "id": id, "revision": revision }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scheduler(value: Value) -> HostScheduler {
        serde_json::from_value(value).unwrap()
    }

    fn task(id: &str) -> Value {
        json!({
            "id": id, "name": id, "type": "command", "command": "/usr/bin/true", "cycle": "manual",
            "every": 0, "minute": 0, "hour": 0, "weekday": 0, "day": 1,
            "enabled": true, "chained": false, "alert": false,
        })
    }

    fn trigger(id: &str, from: &str, to: &str) -> Value {
        json!({ "id": id, "name": id, "taskId": from, "targetId": to, "match": "include", "value": "x" })
    }

    fn reason(next: Value) -> String {
        let refused = check_rows(&scheduler(next)).unwrap_err();
        refused.detail["reason"].as_str().unwrap().to_owned()
    }

    #[test]
    fn triggers_start_tasks_in_a_chain_but_never_in_a_loop() {
        let (a, b, c) = ("aaaaaaaaaaaa", "bbbbbbbbbbbb", "cccccccccccc");
        let tasks = json!([task(a), task(b), task(c)]);
        let chain = json!([
            trigger("tttttttttttt", a, b),
            trigger("uuuuuuuuuuuu", b, c),
            trigger("vvvvvvvvvvvv", a, c)
        ]);
        check_rows(&scheduler(json!({ "tasks": tasks, "triggers": chain }))).unwrap();
        let round = json!([trigger("tttttttttttt", a, b), trigger("uuuuuuuuuuuu", b, a)]);
        assert_eq!(
            reason(json!({ "tasks": tasks, "triggers": round })),
            "trigger_loop"
        );
        let own = json!([trigger("tttttttttttt", a, a)]);
        assert_eq!(
            reason(json!({ "tasks": tasks, "triggers": own })),
            "trigger_loop"
        );
        let gone = json!([trigger("tttttttttttt", a, "zzzzzzzzzzzz")]);
        assert_eq!(
            reason(json!({ "tasks": tasks, "triggers": gone })),
            "task_in_use"
        );
    }

    #[test]
    fn a_script_in_use_stays_in_the_library() {
        let mut user = task("aaaaaaaaaaaa");
        user["type"] = json!("script");
        user["scriptId"] = json!("ssssssssssss");
        assert_eq!(reason(json!({ "tasks": [user] })), "script_in_use");
        let hook = json!({ "id": "hhhhhhhhhhhh", "name": "deploy", "scriptId": "ssssssssssss", "keyHash": "", "createdAt": "" });
        assert_eq!(reason(json!({ "hooks": [hook] })), "script_in_use");
    }

    #[test]
    fn a_webhook_runs_at_most_thirty_times_a_minute() {
        let (mut recent, now) = (Vec::new(), Instant::now());
        assert!((0..CALLS_PER_MINUTE).all(|_| within_rate(&mut recent, now)));
        assert!(!within_rate(&mut recent, now));
        assert!(within_rate(&mut recent, now + Duration::from_secs(60)));
    }

    #[test]
    fn a_long_log_shows_its_end_from_a_whole_line() {
        let dir = crate::test_dir::TestDir::new("task-log");
        let file = dir.join("a.log");
        assert_eq!(read_tail(&file).unwrap(), (String::new(), false));
        fs::write(&file, "first\nlast\n").unwrap();
        assert_eq!(
            read_tail(&file).unwrap(),
            ("first\nlast\n".to_owned(), false)
        );
        fs::write(&file, "0123456\n".repeat(20_000)).unwrap();
        let (text, cut) = read_tail(&file).unwrap();
        assert!(cut && text.starts_with("0123456\n") && text.len() <= LOG_SHOWN_BYTES as usize);
    }
}
