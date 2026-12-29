//! Dovecot mailbox maintenance for the server administrator: a read of one mailbox's quota and
//! folders, and durable jobs that recalculate quota, rebuild indexes or update the search index.
//! Every doveadm argv is fixed and names exactly one saved mailbox login after `-u`.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt as _;
use time::OffsetDateTime;
use tokio::time::Instant;
use xpanel_core::progress::{Outcome, Tracker};

use crate::host_jobs::job_summary;
use serde_json::{Value, json};
use xpanel_core::{AccountStatus, ErrorCode, Result, StoredMessage};

use crate::error::xpanel_err_detail;
use crate::executor::LinuxHostExecutor;
use crate::ports::{AgentDbPort, DurableJobRecord, now_iso_millis_utc, now_iso_utc};
use crate::state_store::FileDesiredStateStore;

const DOVEADM: &str = "/usr/bin/doveadm";
const DOVECONF: &str = "/usr/bin/doveconf";
const MAILBOX_LIST_MAX: usize = 1000;
pub const JOB_MAILBOXES_MAX: usize = 32;
/// How many mailboxes of an account are read side by side for its list, and for how long in all.
const USAGE_AT_ONCE: usize = 4;
const USAGE_LIMIT: Duration = Duration::from_secs(8);

fn refuse(code: ErrorCode, msg: &str) -> xpanel_core::XpanelError {
    xpanel_err_detail(code, msg, &[("stateChanged", json!(false))])
}

/// A saved login doveadm can never read as an option or a user mask.
pub fn maintenance_login(v: &str) -> bool {
    let Some((local, domain)) = v.split_once('@') else {
        return false;
    };
    v.len() <= 254
        && local
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && local
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
        && domain.split('.').count() >= 2
        && domain.split('.').all(|l| {
            !l.is_empty()
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|p| (*p).to_owned()).collect()
}

pub fn quota_argv(m: &str) -> Vec<String> {
    argv(&[DOVEADM, "-f", "json", "quota", "get", "-u", m])
}

pub fn folders_argv(m: &str) -> Vec<String> {
    argv(&[
        DOVEADM,
        "-f",
        "json",
        "mailbox",
        "status",
        "-u",
        m,
        "messages vsize",
        "*",
    ])
}

/// The doveadm runs of one job step for one mailbox.
pub fn job_argv(operation: &str, m: &str) -> Option<Vec<Vec<String>>> {
    Some(match operation {
        "quota-recalc" => vec![argv(&[DOVEADM, "quota", "recalc", "-u", m])],
        "resync" => vec![argv(&[DOVEADM, "force-resync", "-u", m, "*"])],
        // doveadm-index(1): new INBOX messages reach the index and, with FTS on, the search index
        "index" => vec![argv(&[DOVEADM, "index", "-u", m, "INBOX"])],
        // doveadm-fts(1): rescan drops what the search index holds, then every folder is indexed again
        "search-rebuild" => vec![
            argv(&[DOVEADM, "fts", "rescan", "-u", m]),
            argv(&[DOVEADM, "index", "-u", m, "*"]),
        ],
        _ => return None,
    })
}

const ADMIN_OPERATIONS: [&str; 3] = ["quota-recalc", "resync", "index"];

async fn fts_state(executor: &LinuxHostExecutor) -> &'static str {
    match output(executor, &argv(&[DOVECONF, "-h", "mail_plugins"])).await {
        Some(p) if p.split_whitespace().any(|x| x == "fts") => "configured",
        Some(_) => "not_configured",
        None => "unavailable",
    }
}

// doveadm -f json prints every value as a JSON string
fn num(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str()?.parse().ok())
}

pub fn parse_quota(out: Option<&str>) -> Value {
    let Some(rows) = out.and_then(|o| serde_json::from_str::<Vec<Value>>(o).ok()) else {
        return json!({ "state": "unavailable", "reason": "doveadm_failed", "resources": [] });
    };
    let resources: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "root": r["root"].as_str().unwrap_or_default(),
                "type": r["type"].as_str().unwrap_or_default(),
                "value": num(&r["value"]).unwrap_or(0.0),
                "limit": num(&r["limit"]).unwrap_or(0.0),
                "percent": num(&r["percent"]),
            })
        })
        .collect();
    json!({ "state": "read", "resources": resources })
}

pub fn parse_folders(out: Option<&str>) -> Value {
    let Some(rows) = out.and_then(|o| serde_json::from_str::<Vec<Value>>(o).ok()) else {
        return json!({ "state": "unavailable", "reason": "doveadm_failed", "folders": [],
            "truncated": false, "totalMessages": 0, "totalVsizeBytes": 0 });
    };
    let folders: Vec<Value> = rows
        .iter()
        .take(500)
        .map(|r| {
            json!({
                "name": r["mailbox"].as_str().unwrap_or_default(),
                "messages": num(&r["messages"]).unwrap_or(0.0) as u64,
                "vsizeBytes": num(&r["vsize"]).unwrap_or(0.0) as u64,
            })
        })
        .collect();
    let sum = |k: &str| {
        rows.iter()
            .map(|r| num(&r[k]).unwrap_or(0.0) as u64)
            .sum::<u64>()
    };
    json!({ "state": "read", "folders": folders, "truncated": rows.len() > 500,
        "totalMessages": sum("messages"), "totalVsizeBytes": sum("vsize") })
}

/// The saved mailboxes of active accounts: login, account name and saved quota.
fn mailboxes(store: &FileDesiredStateStore) -> Result<Vec<Value>> {
    let snapshot = store.read_snapshot()?;
    let mut out: Vec<Value> = snapshot
        .service_users
        .iter()
        .filter(|su| su.services.email)
        .filter_map(|su| {
            let account = snapshot
                .accounts
                .iter()
                .find(|a| a.account.id == su.account_id && a.account.status == AccountStatus::Active)?;
            let login = su.login.to_ascii_lowercase();
            maintenance_login(&login).then(|| {
                json!({
                    "login": login,
                    "account": account.account.username,
                    "savedQuotaMb": serde_json::to_value(su.mail_quota_mb).ok().filter(Value::is_u64),
                })
            })
        })
        .collect();
    out.sort_by(|a, b| a["login"].as_str().cmp(&b["login"].as_str()));
    Ok(out)
}

async fn output(executor: &LinuxHostExecutor, argv: &[String]) -> Option<String> {
    executor
        .run_command(argv)
        .await
        .ok()
        .filter(|r| r.ok)
        .map(|r| r.stdout)
}

/// The maintenance page: FTS state, the mailbox picker and, when one is named, its report.
pub async fn read(
    executor: &LinuxHostExecutor,
    store: &FileDesiredStateStore,
    mailbox: Option<&str>,
) -> Result<Value> {
    let fts = fts_state(executor).await;
    let all = mailboxes(store)?;
    let (list, truncated, report) = match mailbox {
        Some(m) => {
            let wanted = m.trim().to_ascii_lowercase();
            let row = all
                .into_iter()
                .find(|r| r["login"] == wanted.as_str())
                .ok_or_else(|| refuse(ErrorCode::NotFound, "mailbox not found"))?;
            let report = json!({
                "mailbox": row["login"], "account": row["account"], "savedQuotaMb": row["savedQuotaMb"],
                "quota": parse_quota(output(executor, &quota_argv(&wanted)).await.as_deref()),
                "folders": parse_folders(output(executor, &folders_argv(&wanted)).await.as_deref()),
            });
            (vec![row], false, report)
        }
        None => {
            let truncated = all.len() > MAILBOX_LIST_MAX;
            (
                all.into_iter().take(MAILBOX_LIST_MAX).collect(),
                truncated,
                Value::Null,
            )
        }
    };
    Ok(json!({
        "observedAt": now_iso_millis_utc(),
        "fts": fts,
        "jobsAvailable": std::path::Path::new(DOVEADM).exists(),
        "mailboxes": list,
        "mailboxesTruncated": truncated,
        "report": report,
    }))
}

/// Starts one durable job for 1..=32 saved mailboxes: one doveadm run per mailbox, then a fresh
/// read of each proves the result.
pub async fn start_job(
    executor: Arc<LinuxHostExecutor>,
    db: Arc<dyn AgentDbPort>,
    store: &FileDesiredStateStore,
    actor: &str,
    body: &Value,
) -> Result<Value> {
    let operation = body["operation"].as_str().unwrap_or_default();
    if !ADMIN_OPERATIONS.contains(&operation) {
        return Err(refuse(
            ErrorCode::Validation,
            "operation must be quota-recalc, resync, or index",
        ));
    }
    let wanted: Vec<String> = body["mailboxes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| m.as_str().unwrap_or_default().trim().to_ascii_lowercase())
        .collect();
    let saved = mailboxes(store)?;
    let mut seen = std::collections::BTreeSet::new();
    if wanted.is_empty()
        || wanted.len() > JOB_MAILBOXES_MAX
        || !wanted.iter().all(|m| seen.insert(m.clone()))
        || !wanted
            .iter()
            .all(|m| saved.iter().any(|r| r["login"] == m.as_str()))
    {
        return Err(refuse(
            ErrorCode::Validation,
            "select 1..32 distinct saved mailboxes",
        ));
    }
    let job = spawn(executor, db, actor, operation, wanted).await?;
    Ok(json!({ "job": { "id": job.id, "kind": job.kind, "status": job.status } }))
}

async fn spawn(
    executor: Arc<LinuxHostExecutor>,
    db: Arc<dyn AgentDbPort>,
    actor: &str,
    operation: &str,
    wanted: Vec<String>,
) -> Result<DurableJobRecord> {
    if !std::path::Path::new(DOVEADM).exists() {
        return Err(xpanel_err_detail(
            ErrorCode::EngineUnavailable,
            "Dovecot's doveadm is not installed on this server",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("dovecot_unavailable")),
            ],
        ));
    }
    let now = now_iso_utc();
    let (summary, detail) = job_summary(
        &StoredMessage::new(
            "{operation, select, quota-recalc {{count, plural, one {Recalculate the quota of # mailbox} other {Recalculate the quotas of # mailboxes}}} resync {{count, plural, one {Resynchronize # mailbox} other {Resynchronize # mailboxes}}} other {{count, plural, one {Rebuild the search index of # mailbox} other {Rebuild the search indexes of # mailboxes}}}}",
            json!({ "operation": operation, "count": wanted.len() }),
        ),
        json!({ "operation": operation, "mailboxes": wanted }),
    );
    let job = DurableJobRecord {
        id: uuid::Uuid::new_v4().to_string(),
        kind: format!("mail.maintenance.{operation}"),
        reference_code: None,
        status: "running".to_owned(),
        actor: actor.to_owned(),
        account_id: None,
        attempt: 1,
        max_attempts: 1,
        idempotency_key: None,
        request_fingerprint: None,
        summary,
        detail,
        checkpoint: None,
        fencing_token: None,
        lease_owner: Some("xpanel-agent".to_owned()),
        lease_expires_at: None,
        needs_attention: false,
        cancel_requested: false,
        error: None,
        failure_class: None,
        created_at: now.clone(),
        updated_at: now,
    };
    let (job, _) = db.enqueue_durable_job(job).await?;
    let mut running = job.clone();
    let operation = operation.to_owned();
    tokio::spawn(async move {
        let mut results = Vec::new();
        let mut meter = Tracker::new(&[], OffsetDateTime::now_utc());
        let count = wanted.len() as u64;
        for (index, m) in wanted.iter().enumerate() {
            // One save a mailbox: at most 32, each a doveadm run of its own.
            meter.units(
                index as u64,
                Some(count),
                "mailboxes",
                OffsetDateTime::now_utc(),
            );
            meter.item(Some(m), OffsetDateTime::now_utc());
            running.detail["meter"] = json!(meter.progress());
            running.updated_at = now_iso_utc();
            let _ = db.update_durable_job(running.clone()).await;
            let mut ran = true;
            for step in job_argv(&operation, m).unwrap_or_default() {
                ran = ran && output(&executor, &step).await.is_some();
            }
            let check = if operation == "quota-recalc" {
                parse_quota(output(&executor, &quota_argv(m)).await.as_deref())
            } else {
                parse_folders(output(&executor, &folders_argv(m)).await.as_deref())
            };
            results.push(json!({ "mailbox": m, "ok": ran && check["state"] == "read" }));
        }
        let ok = results.iter().all(|r| r["ok"] == true);
        let now = OffsetDateTime::now_utc();
        meter.units(count, Some(count), "mailboxes", now);
        meter.item(None, now);
        meter.finish(
            if ok {
                Outcome::Succeeded
            } else {
                Outcome::Failed
            },
            now,
        );
        running.detail["meter"] = json!(meter.progress());
        running.status = if ok { "succeeded" } else { "failed" }.to_owned();
        running.error = (!ok).then(|| "doveadm did not finish for every mailbox".to_owned());
        running.checkpoint = Some(json!({ "checked": results.len(), "results": results }));
        running.updated_at = now_iso_utc();
        let _ = db.update_durable_job(running).await;
    });
    Ok(job)
}

/// The signed-in mailbox's search index: its state and the latest rebuild, or a new rebuild.
pub async fn search_index(
    executor: Arc<LinuxHostExecutor>,
    db: Arc<dyn AgentDbPort>,
    store: &FileDesiredStateStore,
    op: &str,
    payload: &Value,
) -> Result<Value> {
    let ctx = crate::mail_ops::resolve_mailbox_context(store, payload, None, None)?;
    let mailbox = ctx.email.to_ascii_lowercase();
    if !mailboxes(store)?
        .iter()
        .any(|r| r["login"] == mailbox.as_str())
    {
        return Err(refuse(ErrorCode::NotFound, "mailbox not found"));
    }
    let fts = fts_state(&executor).await;
    let latest = db
        .list_durable_jobs(Some("mail.maintenance.search-rebuild"), None, 200)
        .await?
        .into_iter()
        .filter(|j| j.detail["mailboxes"] == json!([mailbox]))
        .max_by(|a, b| a.created_at.cmp(&b.created_at));
    if op == "webmail.search_index.rebuild" {
        if fts != "configured" {
            return Err(xpanel_err_detail(
                ErrorCode::EngineUnavailable,
                "Full text search is not configured on this server",
                &[
                    ("stateChanged", json!(false)),
                    ("reason", json!("fts_not_configured")),
                ],
            ));
        }
        if latest.as_ref().is_some_and(|j| j.status == "running") {
            return Err(refuse(ErrorCode::Conflict, "a rebuild is already running"));
        }
        let job = spawn(
            executor,
            db,
            &mailbox,
            "search-rebuild",
            vec![mailbox.clone()],
        )
        .await?;
        return Ok(json!({ "fts": fts, "jobsAvailable": true,
            "job": { "id": job.id, "status": job.status, "finishedAt": null } }));
    }
    Ok(json!({
        "fts": fts,
        "jobsAvailable": fts == "configured" && std::path::Path::new(DOVEADM).exists(),
        "job": latest.map(|j| json!({
            "id": j.id,
            "status": j.status,
            "finishedAt": (j.status != "running").then_some(j.updated_at),
        })),
    }))
}

// ---- Email Disk Usage: the account owner's view and cleanup of one of its mailboxes ----------

/// The folders a preset may clean, in preference order, and its doveadm-search-query(7) terms.
fn cleanup_preset(preset: &str) -> Option<(&'static [&'static str], &'static [&'static str])> {
    const TRASH: &[&str] = &["Trash"];
    const SPAM: &[&str] = &["Junk", "Spam"];
    Some(match preset {
        "trash_30d" => (TRASH, &["BEFORE", "30d"]),
        "spam_30d" => (SPAM, &["BEFORE", "30d"]),
        "trash_all" => (TRASH, &["ALL"]),
        "spam_all" => (SPAM, &["ALL"]),
        _ => return None,
    })
}

/// doveadm-expunge(1) on one literal folder of one literal mailbox; never `-A` or a mask.
pub fn expunge_argv(m: &str, folder: &str, terms: &[&str]) -> Vec<String> {
    let mut v = argv(&[DOVEADM, "expunge", "-u", m, "mailbox", folder]);
    v.extend(terms.iter().map(|t| (*t).to_owned()));
    v
}

/// doveadm-search(1) with the same selection, so a cleanup is proven by an empty search after it.
pub fn search_argv(m: &str, folder: &str, terms: &[&str]) -> Vec<String> {
    let mut v = argv(&[DOVEADM, "search", "-u", m, "mailbox", folder]);
    v.extend(terms.iter().map(|t| (*t).to_owned()));
    v
}

/// One mailbox's folders as the Email Disk Usage page reads them, or an error when doveadm failed.
fn usage_view(mailbox: &str, out: Option<&str>) -> Result<Value> {
    let read = parse_folders(out);
    if read["state"] != "read" {
        return Err(xpanel_err_detail(
            ErrorCode::ServiceUnavailable,
            "the mailbox folders could not be read",
            &[
                ("stateChanged", json!(false)),
                ("reason", read["reason"].clone()),
            ],
        ));
    }
    let folders: Vec<Value> = read["folders"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|f| json!({ "name": f["name"], "messages": f["messages"], "bytes": f["vsizeBytes"] }))
        .collect();
    Ok(json!({
        "mailbox": mailbox,
        "observedAt": now_iso_millis_utc(),
        "totalBytes": read["totalVsizeBytes"],
        "totalMessages": read["totalMessages"],
        "folders": folders,
        "truncated": read["truncated"],
    }))
}

fn folder_row<'a>(view: &'a Value, name: &str) -> Option<&'a Value> {
    view["folders"]
        .as_array()?
        .iter()
        .find(|f| f["name"].as_str() == Some(name))
}

/// The mailbox, lowercased, when it is an email login of this active account.
pub fn owned_mailbox(store: &FileDesiredStateStore, username: &str, raw: &str) -> Result<String> {
    let wanted = raw.trim().to_ascii_lowercase();
    mailboxes(store)?
        .into_iter()
        .find(|r| r["login"] == wanted.as_str() && r["account"] == username)
        .map(|_| wanted)
        .ok_or_else(|| refuse(ErrorCode::NotFound, "mailbox not found"))
}

fn doveadm_ready() -> Result<()> {
    if std::path::Path::new(DOVEADM).exists() {
        return Ok(());
    }
    Err(crate::error::host_gated(
        "Dovecot's doveadm is not installed, so mailbox storage cannot be read on this server",
    ))
}

/// Folder usage of one mailbox; `run` returns a command's output, or None when it failed.
pub async fn disk_usage<R, F>(run: R, mailbox: &str) -> Result<Value>
where
    R: Fn(Vec<String>) -> F,
    F: std::future::Future<Output = Option<String>>,
{
    usage_view(mailbox, run(folders_argv(mailbox)).await.as_deref())
}

/// The used space of an account's mailboxes in one pass. `totalBytes` is null for a mailbox that
/// could not be read, or not before `until`.
pub async fn disk_usage_list<R, F>(run: R, mailboxes: &[String], until: Instant) -> Value
where
    R: Fn(Vec<String>) -> F,
    F: std::future::Future<Output = Option<String>>,
{
    let run = &run;
    let reads = mailboxes.iter().map(|mailbox| async move {
        let mut total = Value::Null;
        if Instant::now() < until
            && let Ok(Ok(view)) = tokio::time::timeout_at(until, disk_usage(run, mailbox)).await
        {
            total = view["totalBytes"].clone();
        }
        json!({ "mailbox": mailbox, "totalBytes": total })
    });
    // Made first, so the stream holds no closure.
    let reads: Vec<_> = reads.collect();
    let rows: Vec<Value> = futures::stream::iter(reads)
        .buffered(USAGE_AT_ONCE)
        .collect()
        .await;
    json!({ "observedAt": now_iso_millis_utc(), "mailboxes": rows })
}

/// Clears one folder of one mailbox by a preset, then proves it: the folder's fresh read and an
/// empty search with the same selection. Nothing outside that folder and mailbox is named.
pub async fn disk_cleanup<R, F>(run: R, mailbox: &str, preset: &str) -> Result<Value>
where
    R: Fn(Vec<String>) -> F,
    F: std::future::Future<Output = Option<String>>,
{
    let (candidates, terms) = cleanup_preset(preset)
        .ok_or_else(|| refuse(ErrorCode::Validation, "unknown cleanup preset"))?;
    let before = disk_usage(&run, mailbox).await?;
    let folder = candidates
        .iter()
        .find_map(|c| {
            before["folders"].as_array()?.iter().find_map(|f| {
                f["name"]
                    .as_str()
                    .filter(|n| n.eq_ignore_ascii_case(c))
                    .map(str::to_owned)
            })
        })
        .ok_or_else(|| {
            refuse(
                ErrorCode::NotFound,
                "this mailbox has no folder for that cleanup",
            )
        })?;
    let unknown = |msg: &str| {
        xpanel_err_detail(
            ErrorCode::ServiceUnavailable,
            msg,
            &[
                ("stateChanged", json!(true)),
                ("unknownOutcome", json!(true)),
                ("verificationRequired", json!(true)),
            ],
        )
    };
    if run(expunge_argv(mailbox, &folder, terms)).await.is_none() {
        return Err(unknown(
            "the cleanup could not be confirmed; read the mailbox before retrying",
        ));
    }
    let left = run(search_argv(mailbox, &folder, terms)).await;
    if left.as_deref().is_none_or(|s| !s.trim().is_empty()) {
        return Err(unknown("the cleanup left matching messages in the folder"));
    }
    let mut after = disk_usage(&run, mailbox)
        .await
        .map_err(|_| unknown("the mailbox could not be read after the cleanup"))?;
    let count = |v: &Value, k: &str| {
        folder_row(v, &folder)
            .and_then(|f| f[k].as_u64())
            .unwrap_or(0)
    };
    after["preset"] = json!(preset);
    after["folder"] = json!(folder);
    after["removedMessages"] =
        json!(count(&before, "messages").saturating_sub(count(&after, "messages")));
    after["freedBytes"] = json!(count(&before, "bytes").saturating_sub(count(&after, "bytes")));
    Ok(after)
}

/// The Email Disk Usage routes: a read when `cleanup` is None, else the cleanup body. A read
/// without a mailbox gives the used space of every mailbox of the account.
pub async fn account_disk_usage(
    executor: &LinuxHostExecutor,
    store: &FileDesiredStateStore,
    username: &str,
    mailbox: Option<&str>,
    cleanup: Option<&Value>,
) -> Result<Value> {
    let (raw, preset) = match cleanup {
        Some(body) => {
            let keys: Vec<&String> = body
                .as_object()
                .map(|o| o.keys().collect())
                .unwrap_or_default();
            if keys.len() != 2 || !body["mailbox"].is_string() || !body["preset"].is_string() {
                return Err(refuse(
                    ErrorCode::Validation,
                    "a cleanup names exactly one mailbox and one preset",
                ));
            }
            (body["mailbox"].as_str(), body["preset"].as_str())
        }
        None if mailbox.is_none() => {
            let own: Vec<String> = mailboxes(store)?
                .into_iter()
                .filter(|r| r["account"] == username)
                .filter_map(|r| r["login"].as_str().map(str::to_owned))
                .take(MAILBOX_LIST_MAX)
                .collect();
            doveadm_ready()?;
            let run = |a: Vec<String>| async move { output(executor, &a).await };
            return Ok(disk_usage_list(run, &own, Instant::now() + USAGE_LIMIT).await);
        }
        None => (mailbox, None),
    };
    let mailbox = owned_mailbox(
        store,
        username,
        raw.ok_or_else(|| refuse(ErrorCode::Validation, "choose one mailbox"))?,
    )?;
    doveadm_ready()?;
    let run = |a: Vec<String>| async move { output(executor, &a).await };
    match preset {
        Some(p) => disk_cleanup(run, &mailbox, p).await,
        None => disk_usage(run, &mailbox).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_argv_names_one_literal_saved_login() {
        assert!(maintenance_login("info@a.example.test"));
        for bad in [
            "-a@b.test",
            "*@b.test",
            "a@b",
            "a@-b.test",
            "A@b.test",
            "a b@b.test",
            "a@b@c.test",
        ] {
            assert!(!maintenance_login(bad), "{bad}");
        }
        assert_eq!(
            job_argv("resync", "info@a.test").unwrap(),
            [["/usr/bin/doveadm", "force-resync", "-u", "info@a.test", "*"]]
        );
        assert_eq!(
            job_argv("search-rebuild", "info@a.test").unwrap(),
            [
                ["/usr/bin/doveadm", "fts", "rescan", "-u", "info@a.test"],
                ["/usr/bin/doveadm", "index", "-u", "info@a.test", "*"]
            ]
        );
        assert!(job_argv("purge", "info@a.test").is_none());
    }

    #[test]
    fn doveadm_rows_become_the_report() {
        let q = parse_quota(Some(
            r#"[{"root":"User quota","type":"STORAGE","value":"10","limit":"-","percent":"0"}]"#,
        ));
        assert_eq!(q["state"], "read");
        assert_eq!(q["resources"][0]["value"], 10.0);
        assert_eq!(q["resources"][0]["limit"], 0.0);
        let f = parse_folders(Some(
            r#"[{"mailbox":"INBOX","messages":"3","vsize":"1200"},{"mailbox":"Junk","messages":"1","vsize":"100"}]"#,
        ));
        assert_eq!(
            (f["totalMessages"].as_u64(), f["totalVsizeBytes"].as_u64()),
            (Some(4), Some(1300))
        );
        assert_eq!(parse_folders(None)["state"], "unavailable");
    }

    type Store = std::collections::BTreeMap<(String, String), Vec<(u64, u64)>>;

    /// A doveadm stand-in over saved (age in days, size) messages that logs every argv.
    fn fake_doveadm(
        store: &std::cell::RefCell<Store>,
        log: &std::cell::RefCell<Vec<Vec<String>>>,
        a: &[String],
    ) -> Option<String> {
        log.borrow_mut().push(a.to_vec());
        let matches = |terms: &[String], age: u64| match terms {
            [all] if all == "ALL" => true,
            [b, d] if b == "BEFORE" && d == "30d" => age > 30,
            _ => panic!("unexpected terms {terms:?}"),
        };
        let mut s = store.borrow_mut();
        match a[1].as_str() {
            "-f" => {
                let rows: Vec<Value> = s
                    .iter()
                    .filter(|((m, _), _)| *m == a[6])
                    .map(|((_, f), msgs)| {
                        json!({ "mailbox": f, "messages": msgs.len().to_string(),
                        "vsize": msgs.iter().map(|x| x.1).sum::<u64>().to_string() })
                    })
                    .collect();
                Some(Value::from(rows).to_string())
            }
            "expunge" => {
                s.get_mut(&(a[3].clone(), a[5].clone()))?
                    .retain(|(age, _)| !matches(&a[6..], *age));
                Some(String::new())
            }
            "search" => Some(
                s.get(&(a[3].clone(), a[5].clone()))?
                    .iter()
                    .filter(|(age, _)| matches(&a[6..], *age))
                    .map(|_| "guid 1\n")
                    .collect(),
            ),
            _ => None,
        }
    }

    #[tokio::test]
    async fn cleanup_clears_only_the_named_folder_of_the_named_mailbox() {
        let store = std::cell::RefCell::new(Store::from([
            (("info@a.test".into(), "INBOX".into()), vec![(90, 10)]),
            (
                ("info@a.test".into(), "Trash".into()),
                vec![(40, 100), (10, 7)],
            ),
            (("info@a.test".into(), "Junk".into()), vec![(50, 5)]),
            (("other@a.test".into(), "Trash".into()), vec![(90, 1000)]),
            (
                ("other@a.test".into(), "Spam".into()),
                vec![(1, 3), (60, 4)],
            ),
        ]));
        let log = std::cell::RefCell::new(Vec::new());
        let run = |a: Vec<String>| {
            let out = fake_doveadm(&store, &log, &a);
            async move { out }
        };

        let view = disk_cleanup(&run, "info@a.test", "trash_30d")
            .await
            .unwrap();
        assert_eq!(view["folder"], "Trash");
        assert_eq!(
            (
                view["removedMessages"].as_u64(),
                view["freedBytes"].as_u64()
            ),
            (Some(1), Some(100))
        );
        assert_eq!(view["totalBytes"], 22);
        let s = store.borrow().clone();
        assert_eq!(s[&("info@a.test".into(), "Trash".into())], [(10, 7)]);
        assert_eq!(s[&("info@a.test".into(), "Junk".into())], [(50, 5)]);
        assert_eq!(s[&("info@a.test".into(), "INBOX".into())], [(90, 10)]);
        assert_eq!(s[&("other@a.test".into(), "Trash".into())], [(90, 1000)]);
        assert!(
            log.borrow()
                .contains(&expunge_argv("info@a.test", "Trash", &["BEFORE", "30d"]))
        );
        assert!(log.borrow().iter().all(|a| {
            let u = a.iter().position(|x| x == "-u").unwrap();
            a[u + 1] == "info@a.test" && !a.contains(&"-A".to_owned())
        }));

        // A Spam folder serves the spam presets; the other mailbox's folders stay as they were.
        disk_cleanup(&run, "other@a.test", "spam_all")
            .await
            .unwrap();
        let s = store.borrow().clone();
        assert!(s[&("other@a.test".into(), "Spam".into())].is_empty());
        assert_eq!(s[&("other@a.test".into(), "Trash".into())], [(90, 1000)]);
        assert_eq!(s[&("info@a.test".into(), "Trash".into())], [(10, 7)]);

        assert!(
            disk_cleanup(&run, "info@a.test", "inbox_all")
                .await
                .is_err()
        );
        let missing = disk_cleanup(&run, "other@a.test", "spam_30d");
        assert!(
            missing.await.is_ok(),
            "an empty Spam folder is still a folder"
        );
        store
            .borrow_mut()
            .remove(&("info@a.test".into(), "Junk".into()));
        let err = disk_cleanup(&run, "info@a.test", "spam_all")
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::NotFound);
    }

    #[tokio::test]
    async fn the_list_reads_every_mailbox_and_leaves_out_what_it_cannot_measure() {
        let reads = std::cell::Cell::new(0);
        let run = |a: Vec<String>| {
            reads.set(reads.get() + 1);
            let user = a[a.iter().position(|x| x == "-u").unwrap() + 1].clone();
            async move {
                match user.as_str() {
                    "broken@a.test" => None,
                    "slow@a.test" => std::future::pending().await,
                    "empty@a.test" => Some("[]".to_owned()),
                    _ => Some(r#"[{"mailbox":"INBOX","messages":"1","vsize":"7"},{"mailbox":"Junk","messages":"1","vsize":"5"}]"#.to_owned()),
                }
            }
        };
        let names = ["broken", "empty", "info", "slow", "x1", "x2"].map(|n| format!("{n}@a.test"));
        let until = Instant::now() + Duration::from_millis(50);
        let view = disk_usage_list(&run, &names, until).await;
        let rows = view["mailboxes"].as_array().unwrap();
        let of = |k: &str| rows.iter().map(|r| r[k].clone()).collect::<Vec<_>>();
        assert_eq!(json!(of("mailbox")), json!(names));
        assert_eq!(json!(of("totalBytes")), json!([null, 0, 12, null, 12, 12]));
        // Past its time it starts no more programs.
        assert_eq!(reads.replace(0), 6);
        let view = disk_usage_list(&run, &names, until).await;
        assert_eq!(view["mailboxes"][2]["totalBytes"], Value::Null);
        assert_eq!(reads.get(), 0);
    }

    #[tokio::test]
    async fn a_failed_expunge_or_a_leftover_match_is_never_reported_as_done() {
        let store = std::cell::RefCell::new(Store::from([(
            ("info@a.test".into(), "Trash".into()),
            vec![(40, 100)],
        )]));
        let log = std::cell::RefCell::new(Vec::new());
        let failing = |a: Vec<String>| {
            let out = if a[1] == "expunge" {
                None
            } else {
                fake_doveadm(&store, &log, &a)
            };
            async move { out }
        };
        let err = disk_cleanup(&failing, "info@a.test", "trash_all")
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::ServiceUnavailable);
        let ignored = |a: Vec<String>| {
            let out = if a[1] == "expunge" {
                Some(String::new())
            } else {
                fake_doveadm(&store, &log, &a)
            };
            async move { out }
        };
        let err = disk_cleanup(&ignored, "info@a.test", "trash_all")
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::ServiceUnavailable);
        assert_eq!(err.detail["unknownOutcome"], true);
    }
}
