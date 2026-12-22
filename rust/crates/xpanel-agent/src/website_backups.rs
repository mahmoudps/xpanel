//! Website backups: one site's document root plus chosen databases, kept in the root-only backup
//! store under `<root>/<user>/website/<domainId>/<id>/`. Files are read and written by `tar` as the
//! account, so a planted symlink reaches only what the account itself can reach, and root never
//! writes inside the home. One backup, restore or extract runs per account at a time, and a backup
//! is listed only once its manifest exists.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{AuditOutcome, ErrorCode, Limit, Result};
use xpanel_db::NewAuditEntry;

use crate::backup_restore::{dump_engine, mariadb_dump_argv, postgres_dump_argv, valid_db_name};
use crate::backups::sha256_file_hex;
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::{DEFAULT_MAX_OUTPUT_BYTES, HostAction, LinuxHostExecutor};
use crate::job_progress;
use crate::peer_auth::{AgentCallerIdentity, CallerRole};
use crate::ports::{AccountRecord, DatabaseRecord, ServiceUserRecord, now_iso_utc};
use crate::routes::AgentAppState;

pub const MAX_SITE_BACKUPS: usize = 10;
const JOB_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const ARCHIVE: &str = "files.tar.gz";
const MANIFEST: &str = "manifest.json";
const TAR: &str = "/usr/bin/tar";
/// Free space a new backup must leave on the store's file system beyond the site's size; the
/// store sits outside every account quota, so this keeps repeated backups from filling the host.
const STORE_MARGIN_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DumpRecord {
    pub name: String,
    pub engine: String,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub id: String,
    pub created_at: String,
    /// The document root relative to the home; archive members start with it.
    pub path: String,
    /// Archive size.
    pub bytes: u64,
    /// The site's size on disk when it was archived, for the quota check of an extract.
    pub site_bytes: Option<u64>,
    pub databases: Vec<DumpRecord>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub id: String,
    pub kind: &'static str,
    pub domain_id: String,
}

/// Process-wide: at most one website job per account; a restart ends it with the process.
static RUNNING: LazyLock<Mutex<HashMap<String, Job>>> = LazyLock::new(Default::default);

fn running(user: &str) -> Option<Job> {
    RUNNING.lock().ok()?.get(user).cloned()
}

/// Takes the account's one job slot, or refuses while another job of the account runs.
fn claim(user: &str, job: &Job) -> Result<()> {
    let mut jobs = RUNNING
        .lock()
        .map_err(|_| xpanel_err(ErrorCode::ServiceUnavailable, "job table unavailable"))?;
    if jobs.contains_key(user) {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            "a website backup or restore is already running for this account",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("OPERATION_IN_PROGRESS")),
            ],
        ));
    }
    jobs.insert(user.to_owned(), job.clone());
    Ok(())
}

fn release(user: &str) {
    if let Ok(mut jobs) = RUNNING.lock() {
        jobs.remove(user);
    }
}

/// `20261216T020000Z-0123abcd`: the creation time and a random suffix.
pub fn is_stamp(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 25
        && b[..8].iter().all(u8::is_ascii_digit)
        && b[8] == b'T'
        && b[9..15].iter().all(u8::is_ascii_digit)
        && b[15] == b'Z'
        && b[16] == b'-'
        && b[17..]
            .iter()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c))
}

fn stamp() -> String {
    let now = time::OffsetDateTime::now_utc();
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}Z-{}",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second(),
        &suffix[..8]
    )
}

fn site_dir(root: &Path, user: &str, domain_id: &str) -> PathBuf {
    root.join(user).join("website").join(domain_id)
}

/// Finished backups of one site, newest first; a folder without its manifest is unfinished.
pub fn list(root: &Path, user: &str, domain_id: &str) -> Vec<Manifest> {
    let dir = site_dir(root, user, domain_id);
    let mut out: Vec<Manifest> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| is_stamp(name))
        .filter_map(|id| {
            let raw = std::fs::read(dir.join(&id).join(MANIFEST)).ok()?;
            serde_json::from_slice::<Manifest>(&raw)
                .ok()
                .filter(|m| m.id == id)
        })
        .collect();
    out.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    out
}

/// `tar` writing the site folder (relative to the home) to stdout; run as the account.
pub fn create_argv(home: &str, path: &str) -> Vec<String> {
    vec![
        TAR.to_owned(),
        "--create".to_owned(),
        "--gzip".to_owned(),
        "--file=-".to_owned(),
        format!("--directory={home}"),
        "--".to_owned(),
        path.to_owned(),
    ]
}

/// `tar` reading an archive from stdin into `directory`; run as the account. A merge keeps files
/// newer than their archived copy.
pub fn extract_argv(directory: &str, keep_newer: bool) -> Vec<String> {
    let mut argv = vec![
        TAR.to_owned(),
        "--extract".to_owned(),
        "--gzip".to_owned(),
        "--file=-".to_owned(),
        format!("--directory={directory}"),
        "--no-same-owner".to_owned(),
    ];
    if keep_newer {
        argv.push("--keep-newer-files".to_owned());
    }
    argv
}

fn cat_argv(path: &Path) -> Vec<String> {
    vec![
        "/usr/bin/cat".to_owned(),
        "--".to_owned(),
        path.to_string_lossy().into_owned(),
    ]
}

/// `dd` run by root writing a root-only file of the store.
fn dd_argv(path: &Path) -> Vec<String> {
    vec![
        "/usr/bin/dd".to_owned(),
        format!("of={}", path.display()),
        "status=none".to_owned(),
    ]
}

/// The fixed notice text names the site only, so this route never carries a caller's message.
pub fn notice(site: &str, finished: bool, at: &str) -> (String, String) {
    let when = format!("{} UTC", at.get(..16).unwrap_or(at).replace('T', " "));
    if finished {
        (
            format!("Website backup finished: {site}"),
            format!(
                "The backup of {site} finished at {when}.\nIt is listed under Website backups in your control panel.\n"
            ),
        )
    } else {
        (
            format!("Website backup failed: {site}"),
            format!(
                "The backup of {site} failed at {when}. Nothing was kept.\nOpen Website backups in your control panel to run it again.\n"
            ),
        )
    }
}

fn unchanged(code: ErrorCode, message: &str) -> xpanel_core::XpanelError {
    xpanel_err_detail(code, message, &[("stateChanged", json!(false))])
}

async fn ensure_store_dir(executor: &LinuxHostExecutor, path: &Path) -> Result<()> {
    executor
        .run_action(&HostAction::EnsureDir {
            path: path.to_string_lossy().into_owned(),
            mode: 0o700,
            owner: "root".to_owned(),
            group: "root".to_owned(),
        })
        .await
}

async fn remove(executor: &LinuxHostExecutor, path: &Path) {
    let _ = executor
        .run_action(&HostAction::RemovePath {
            path: path.to_string_lossy().into_owned(),
        })
        .await;
}

/// `du` as the account, so an unreadable or planted path never makes root walk elsewhere.
async fn bytes_of(executor: &LinuxHostExecutor, user: &str, path: &str) -> Option<u64> {
    let argv = [
        "/usr/bin/du".to_owned(),
        "-sb".to_owned(),
        "--".to_owned(),
        path.to_owned(),
    ];
    let r = executor.run_command_as(&argv, Some(user)).await.ok()?;
    r.ok.then(|| r.stdout.split_whitespace().next()?.parse().ok())?
}

/// Bytes left under the plan's disk quota; `None` when unlimited or the home cannot be measured.
pub(crate) async fn remaining(
    executor: &LinuxHostExecutor,
    acc: &AccountRecord,
    disk: Limit,
) -> Option<i64> {
    let Limit::Bounded(mb) = disk else {
        return None;
    };
    let used = home_bytes(executor, &acc.account.home).await?;
    Some(i64::try_from(mb.saturating_mul(1024 * 1024)).unwrap_or(i64::MAX) - used as i64)
}

/// The bytes a home holds, measured by root as the usage page does: the account cannot read every
/// folder of its own home (rootless Podman makes its overlay work folders unreadable), so a
/// measurement as the account fails. The panel sets the home path; `du` follows no symlink in it.
async fn home_bytes(executor: &LinuxHostExecutor, home: &str) -> Option<u64> {
    let argv = [
        "/usr/bin/du".to_owned(),
        "-sb".to_owned(),
        "--".to_owned(),
        home.to_owned(),
    ];
    let r = executor.run_command(&argv).await.ok()?;
    r.ok.then(|| r.stdout.split_whitespace().next()?.parse().ok())?
}

/// A domain the account serves files from, with its document root relative to the home.
fn site(state: &AgentAppState, acc: &AccountRecord, domain_id: &str) -> Result<String> {
    let domains = state.store.list_domains(Some(&acc.account.id))?;
    crate::site_publisher::target(acc, domain_id, &domains)
        .map(|t| t.path)
        .map_err(|_| {
            unchanged(
                ErrorCode::NotFound,
                "the domain is not an active site of this account",
            )
        })
}

/// Free bytes of the file system that holds `path`, measured at its nearest existing folder.
pub(crate) fn free_bytes(path: &Path) -> Option<u64> {
    path.ancestors()
        .find_map(|p| nix::sys::statvfs::statvfs(p).ok())
        .map(|s| s.blocks_available() * s.fragment_size())
}

/// A new backup must fit what the plan has left and leave the margin free on the store.
fn check_room(estimate: Option<u64>, left: Option<i64>, free: Option<u64>) -> Result<()> {
    let refuse = |code, message: &str, reason: &str| {
        xpanel_err_detail(
            code,
            message,
            &[
                ("stateChanged", json!(false)),
                ("reason", json!(reason)),
                ("estimateBytes", json!(estimate)),
                ("remainingBytes", json!(left)),
                ("freeBytes", json!(free)),
            ],
        )
    };
    let Some(need) = estimate else {
        return Err(refuse(
            ErrorCode::PreconditionFailed,
            "the site size could not be measured, so no backup was started",
            "site_unmeasured",
        ));
    };
    if left.is_some_and(|l| i64::try_from(need).unwrap_or(i64::MAX) > l) {
        return Err(refuse(
            ErrorCode::LimitExceeded,
            "the backup would exceed the account plan disk quota",
            "quota_exceeded",
        ));
    }
    if free.is_none_or(|f| f < need.saturating_add(STORE_MARGIN_BYTES)) {
        return Err(refuse(
            ErrorCode::LimitExceeded,
            "the backup store does not have enough free disk space",
            "store_space_short",
        ));
    }
    Ok(())
}

/// A notice goes only to the account's contact address or one of its own mailboxes.
fn notify_allowed(to: &str, acc: &AccountRecord, users: &[ServiceUserRecord]) -> bool {
    to.eq_ignore_ascii_case(&acc.account.contact_email)
        || users.iter().any(|u| {
            u.account_id == acc.account.id && u.services.email && u.login.eq_ignore_ascii_case(to)
        })
}

fn own_databases(databases: &[DatabaseRecord], acc: &AccountRecord) -> Vec<(String, String)> {
    databases
        .iter()
        .filter(|d| d.account_id == acc.account.id && d.trashed_at.is_none())
        .filter_map(|d| dump_engine(&d.engine).map(|e| (d.name.clone(), e.to_owned())))
        .filter(|(n, _)| valid_db_name(n))
        .collect()
}

/// `GET /accounts/{u}/website-backups[?domainId=]`: the sites, databases, running job and, for
/// the chosen site, its backups and whether it fits the remaining quota.
pub async fn view(
    state: &AgentAppState,
    acc: &AccountRecord,
    disk: Limit,
    domain_id: Option<&str>,
) -> Result<Value> {
    let user = &acc.account.username;
    let domains = state.store.list_domains(Some(&acc.account.id))?;
    let sites: Vec<Value> = domains
        .iter()
        .filter(|d| crate::site_publisher::target(acc, &d.id, &domains).is_ok())
        .map(|d| json!({ "id": d.id, "name": d.name }))
        .collect();
    let databases: Vec<String> = own_databases(&state.store.list_databases(&acc.account.id)?, acc)
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    let tar = Path::new(TAR).is_file();
    let selected = match domain_id {
        None => Value::Null,
        Some(id) => {
            let path = site(state, acc, id)?;
            let estimate = if tar {
                bytes_of(
                    &state.executor,
                    user,
                    &format!("{}/{path}", acc.account.home),
                )
                .await
            } else {
                None
            };
            let left = if tar {
                remaining(&state.executor, acc, disk).await
            } else {
                None
            };
            let backups: Vec<Value> = list(&state.backup_root, user, id)
                .into_iter()
                .map(|m| {
                    json!({
                        "id": m.id,
                        "createdAt": m.created_at,
                        "bytes": m.bytes,
                        "databases": m.databases.iter().map(|d| &d.name).collect::<Vec<_>>(),
                    })
                })
                .collect();
            json!({
                "domainId": id,
                "estimateBytes": estimate,
                "remainingBytes": left,
                "fits": estimate.zip(left).map(|(e, l)| (e as i64) <= l),
                "backups": backups,
            })
        }
    };
    Ok(json!({
        "context": { "accountId": acc.account.id },
        "domains": sites,
        "databases": databases,
        "contactEmail": acc.account.contact_email,
        "job": running(user),
        "available": tar,
        "reason": (!tar).then_some("tar is not installed on this server"),
        "selected": selected,
    }))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Create {
        databases: Vec<String>,
        notify: Option<String>,
    },
    Restore {
        id: String,
        clean: bool,
        databases: bool,
    },
    Extract {
        id: String,
    },
    Delete {
        ids: Vec<String>,
    },
}

impl Request {
    fn kind(&self) -> &'static str {
        match self {
            Self::Create { .. } => "create",
            Self::Restore { .. } => "restore",
            Self::Extract { .. } => "extract",
            Self::Delete { .. } => "delete",
        }
    }
}

fn bad(message: &str) -> xpanel_core::XpanelError {
    unchanged(ErrorCode::Validation, message)
}

/// `{op, domainId, ...}`; the domain and databases are checked against the account afterwards.
pub fn parse_request(body: &Value) -> Result<(String, Request)> {
    let obj = body
        .as_object()
        .ok_or_else(|| bad("request body must be JSON"))?;
    let domain = obj
        .get("domainId")
        .and_then(Value::as_str)
        .filter(|d| !d.is_empty())
        .ok_or_else(|| bad("choose a site"))?;
    let id = || {
        obj.get("id")
            .and_then(Value::as_str)
            .filter(|i| is_stamp(i))
            .map(str::to_owned)
            .ok_or_else(|| unchanged(ErrorCode::NotFound, "backup not found"))
    };
    let req = match obj.get("op").and_then(Value::as_str) {
        Some("create") => {
            let databases = match obj.get("databases") {
                None | Some(Value::Null) => Vec::new(),
                Some(Value::Array(list)) => list
                    .iter()
                    .map(|v| v.as_str().map(str::to_owned))
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(|| bad("choose databases of this account"))?,
                Some(_) => return Err(bad("choose databases of this account")),
            };
            let notify = match obj.get("notify") {
                None | Some(Value::Null) => None,
                Some(Value::String(a))
                    if xpanel_core::validation::assert_email(a, "notify").is_ok() =>
                {
                    Some(a.clone())
                }
                Some(_) => {
                    return Err(xpanel_err_detail(
                        ErrorCode::Validation,
                        "enter a valid email address",
                        &[
                            ("stateChanged", json!(false)),
                            ("reason", json!("invalid_email")),
                        ],
                    ));
                }
            };
            Request::Create { databases, notify }
        }
        Some("restore") => Request::Restore {
            id: id()?,
            clean: match obj.get("mode").and_then(Value::as_str) {
                Some("merge") => false,
                Some("clean") => true,
                _ => return Err(bad("mode must be merge or clean")),
            },
            databases: obj.get("databases").and_then(Value::as_bool) != Some(false),
        },
        Some("extract") => Request::Extract { id: id()? },
        Some("delete") => {
            let ids = obj
                .get("ids")
                .and_then(Value::as_array)
                .filter(|l| (1..=MAX_SITE_BACKUPS).contains(&l.len()))
                .and_then(|l| {
                    l.iter()
                        .map(|v| v.as_str().filter(|s| is_stamp(s)).map(str::to_owned))
                        .collect::<Option<Vec<_>>>()
                })
                .ok_or_else(|| bad("choose the backups to delete"))?;
            Request::Delete { ids }
        }
        _ => return Err(bad("unknown website backup operation")),
    };
    Ok((domain.to_owned(), req))
}

/// `POST /accounts/{u}/website-backups`. Delete answers at once; create, restore and extract
/// start in the background (202) and are audited when they end. Root, arriving through the
/// bulk site backup, may only create.
pub async fn mutate(
    state: Arc<AgentAppState>,
    acc: AccountRecord,
    caller: AgentCallerIdentity,
    disk: Limit,
    body: &Value,
) -> Result<(u16, Value)> {
    if !Path::new(TAR).is_file() {
        return Err(unchanged(
            ErrorCode::PreconditionFailed,
            "tar is not installed on this server",
        ));
    }
    let (domain_id, req) = parse_request(body)?;
    if caller.role == CallerRole::Root && !matches!(req, Request::Create { .. }) {
        return Err(bad("unknown website backup operation"));
    }
    let path = site(&state, &acc, &domain_id)?;
    let user = acc.account.username.clone();
    let dir = site_dir(&state.backup_root, &user, &domain_id);
    let known = |id: &str| {
        list(&state.backup_root, &user, &domain_id)
            .into_iter()
            .find(|m| m.id == id)
            .ok_or_else(|| unchanged(ErrorCode::NotFound, "backup not found"))
    };
    let job = Job {
        id: uuid::Uuid::new_v4().to_string(),
        kind: req.kind(),
        domain_id: domain_id.clone(),
    };
    let manifest = match &req {
        Request::Delete { ids } => {
            // Never under a running restore or extract that reads these folders; spawned, so the
            // slot is released even when the caller goes away mid-way.
            claim(&user, &job)?;
            let (state, user, dir, ids) = (state.clone(), user.clone(), dir.clone(), ids.clone());
            let deleted = ids.len();
            let _ = tokio::spawn(async move {
                for id in &ids {
                    remove(&state.executor, &dir.join(id)).await;
                }
                release(&user);
            })
            .await;
            return Ok((200, json!({ "deleted": deleted })));
        }
        Request::Create { databases, notify } => {
            let own = own_databases(&state.store.list_databases(&acc.account.id)?, &acc);
            if databases.iter().any(|d| !own.iter().any(|(n, _)| n == d)) {
                return Err(xpanel_err_detail(
                    ErrorCode::Validation,
                    "choose databases of this account",
                    &[
                        ("stateChanged", json!(false)),
                        ("reason", json!("foreign_database")),
                    ],
                ));
            }
            if let Some(to) = notify
                && !notify_allowed(to, &acc, &state.store.list_service_users(&acc.account.id)?)
            {
                return Err(xpanel_err_detail(
                    ErrorCode::Validation,
                    "send the notice to the account contact address or one of its mailboxes",
                    &[
                        ("stateChanged", json!(false)),
                        ("reason", json!("notify_recipient")),
                    ],
                ));
            }
            let estimate = bytes_of(
                &state.executor,
                &user,
                &format!("{}/{path}", acc.account.home),
            )
            .await;
            let left = remaining(&state.executor, &acc, disk).await;
            check_room(estimate, left, free_bytes(&state.backup_root))?;
            None
        }
        Request::Restore { id, .. } => Some(known(id)?),
        Request::Extract { id } => {
            let m = known(id)?;
            // The copy lands in the home: it must fit what the plan has left.
            let need = m.site_bytes.unwrap_or(m.bytes);
            if let Some(left) = remaining(&state.executor, &acc, disk).await
                && need as i64 > left
            {
                return Err(xpanel_err_detail(
                    ErrorCode::LimitExceeded,
                    "the extracted site would exceed the account plan disk quota",
                    &[
                        ("stateChanged", json!(false)),
                        ("neededBytes", json!(need)),
                        ("remainingBytes", json!(left)),
                    ],
                ));
            }
            Some(m)
        }
    };
    let (kind, steps): (&'static str, &'static [&'static str]) = match &req {
        Request::Create { .. } => ("backup.website", &["archive", "databases"]),
        Request::Restore { .. } => ("restore.website", &["recovery", "files", "databases"]),
        _ => ("restore.website-extract", &["files"]),
    };
    let spec = job_progress::JobSpec {
        kind,
        account_id: Some(acc.account.id.clone()),
        actor: caller.actor.clone(),
        summary: format!("Website {} of {domain_id} for {user}", req.kind()),
        steps,
        cancellable: false,
    };
    claim(&user, &job)?;
    let slot = user.clone();
    let tracked = state.backups.tracked();
    let work = async move {
        let long = LinuxHostExecutor::with_limits(
            JOB_TIMEOUT.as_millis() as u64,
            DEFAULT_MAX_OUTPUT_BYTES,
        );
        let result = match (&req, manifest) {
            (Request::Create { databases, .. }, _) => {
                create(&state, &long, &acc, &domain_id, &path, databases)
                    .await
                    .map(|m| json!({ "id": m.id }))
            }
            (
                Request::Restore {
                    clean, databases, ..
                },
                Some(m),
            ) => {
                restore(
                    &state,
                    &long,
                    &acc,
                    &dir.join(&m.id),
                    &m,
                    *clean,
                    *databases,
                )
                .await
            }
            (Request::Extract { .. }, Some(m)) => extract(&long, &acc, &dir.join(&m.id), &m)
                .await
                .map(|folder| json!({ "folder": folder })),
            _ => Err(xpanel_err(ErrorCode::Validation, "unknown operation")),
        };
        let mut detail =
            std::collections::BTreeMap::from([("domainId".to_owned(), json!(domain_id))]);
        match &result {
            Ok(v) => detail.insert("result".to_owned(), v.clone()),
            Err(e) => detail.insert("code".to_owned(), json!(e.code)),
        };
        if let Request::Create {
            notify: Some(to), ..
        } = &req
        {
            let name = state
                .store
                .list_domains(Some(&acc.account.id))
                .ok()
                .and_then(|d| d.into_iter().find(|d| d.id == domain_id))
                .map_or_else(|| domain_id.clone(), |d| d.name);
            let (subject, text) = notice(&name, result.is_ok(), &now_iso_utc());
            let (subject, text) = crate::alerts::in_panel_language(
                &state.store.root_dir().join(xpanel_state::paths::SERVER_DIR),
                &subject,
                &text,
            );
            let sender = format!("xpanel@{}", crate::alerts::server_name(&state));
            let sent =
                crate::schedulers::send_alert(&state.executor, &sender, to, &subject, &text).await;
            detail.insert("emailed".to_owned(), json!(sent.is_ok()));
        }
        let _ = state
            .db
            .append_audit(NewAuditEntry {
                actor: caller.actor.clone(),
                action: format!("account.website-backup.{}", req.kind()),
                target: format!("account:{}", acc.account.username),
                detail,
                outcome: if result.is_ok() {
                    AuditOutcome::Ok
                } else {
                    AuditOutcome::Failed
                },
                principal_id: Some(caller.principal_id.clone()),
                ip: None,
            })
            .await;
        release(&acc.account.username);
        result
    };
    match tracked.start(spec, work).await {
        Ok(started) => {
            // The account's slot names the job row, so a reader that reloads can follow it.
            if let Ok(mut jobs) = RUNNING.lock()
                && let Some(slot) = jobs.get_mut(&slot)
            {
                slot.id.clone_from(&started.id);
            }
            Ok((202, json!({ "job": started })))
        }
        Err(e) => {
            release(&slot);
            Err(e)
        }
    }
}

async fn dump(
    executor: &LinuxHostExecutor,
    name: &str,
    engine: &str,
    file: &Path,
) -> Result<String> {
    let file_s = file.to_string_lossy().into_owned();
    if engine == "mariadb" {
        let base = crate::mariadb_ops::admin_args(crate::mariadb_ops::client_bin(&[
            "/usr/bin/mariadb-dump",
            "/usr/bin/mysqldump",
        ])?);
        let r = executor
            .run_command(&mariadb_dump_argv(base, name, &file_s))
            .await?;
        if !r.ok {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("database {name} could not be dumped"),
            ));
        }
    } else {
        let (reader, writer) = postgres_dump_argv(name, &file_s);
        executor
            .run_pipeline(&reader, None, &writer, None, JOB_TIMEOUT)
            .await?;
    }
    sha256_file_hex(file)
}

async fn load(
    state: &AgentAppState,
    executor: &LinuxHostExecutor,
    acc: &AccountRecord,
    name: &str,
    engine: &str,
    file: &Path,
) -> Result<()> {
    let databases = state.store.list_databases(&acc.account.id)?;
    let reader = cat_argv(file);
    if engine == "postgresql" {
        crate::postgres::load_into_database(executor, acc, &databases, name, &reader).await
    } else {
        crate::mariadb_ops::load_into_database(executor, acc, &databases, name, &reader, None)
            .await
            .map(|_| ())
    }
}

async fn create(
    state: &AgentAppState,
    executor: &LinuxHostExecutor,
    acc: &AccountRecord,
    domain_id: &str,
    path: &str,
    databases: &[String],
) -> Result<Manifest> {
    let user = &acc.account.username;
    let dir = site_dir(&state.backup_root, user, domain_id);
    let id = stamp();
    let target = dir.join(&id);
    for d in [
        state.backup_root.join(user),
        state.backup_root.join(user).join("website"),
        dir.clone(),
        target.clone(),
    ] {
        ensure_store_dir(executor, &d).await?;
    }
    let made: Result<Manifest> = async {
        let site_bytes = bytes_of(executor, user, &format!("{}/{path}", acc.account.home)).await;
        let archive = target.join(ARCHIVE);
        job_progress::phase("archive");
        // The archive is compressed: its size has no known total, so it shows bytes and rate.
        job_progress::watch_size(
            &archive,
            None,
            executor
                // GNU tar exits 1 when a file of a live site changed while it was read.
                .run_pipeline_accepting(
                    &create_argv(&acc.account.home, path),
                    Some(user),
                    &[0, 1],
                    &dd_argv(&archive),
                    None,
                    JOB_TIMEOUT,
                ),
        )
        .await
        .map_err(|_| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                "the site files could not be archived",
            )
        })?;
        let own = own_databases(&state.store.list_databases(&acc.account.id)?, acc);
        let mut dumps = Vec::new();
        if !databases.is_empty() {
            job_progress::phase("databases");
        }
        for (done, name) in databases.iter().enumerate() {
            job_progress::units(done as u64, Some(databases.len() as u64), "databases");
            job_progress::item(Some(name));
            let (_, engine) = own
                .iter()
                .find(|(n, _)| n == name)
                .ok_or_else(|| bad("choose databases of this account"))?;
            let sha256 = dump(executor, name, engine, &target.join(format!("{name}.sql"))).await?;
            dumps.push(DumpRecord {
                name: name.clone(),
                engine: engine.clone(),
                sha256,
            });
        }
        job_progress::item(None);
        let manifest = Manifest {
            id: id.clone(),
            created_at: now_iso_utc(),
            path: path.to_owned(),
            bytes: std::fs::metadata(&archive).map(|m| m.len()).map_err(|_| {
                xpanel_err(
                    ErrorCode::ServiceUnavailable,
                    "the site archive could not be measured after it was written",
                )
            })?,
            site_bytes,
            databases: dumps,
        };
        executor
            .write_file(
                &target.join(MANIFEST).to_string_lossy(),
                &serde_json::to_string(&manifest).map_err(|_| {
                    xpanel_err(
                        ErrorCode::ServiceUnavailable,
                        "the backup manifest could not be written",
                    )
                })?,
                0o600,
                "root",
                "root",
            )
            .await?;
        Ok(manifest)
    }
    .await;
    match made {
        Ok(m) => {
            for old in list(&state.backup_root, user, domain_id)
                .iter()
                .skip(MAX_SITE_BACKUPS)
            {
                remove(executor, &dir.join(&old.id)).await;
            }
            Ok(m)
        }
        Err(e) => {
            remove(executor, &target).await;
            Err(e)
        }
    }
}

/// A merge overwrites and adds but keeps newer files; a clean restore first empties the site,
/// with a rollback archive of what was there that is extracted back when the restore fails.
/// Each database is dumped first and loaded back when its restore fails.
async fn restore(
    state: &AgentAppState,
    executor: &LinuxHostExecutor,
    acc: &AccountRecord,
    target: &Path,
    m: &Manifest,
    clean: bool,
    with_databases: bool,
) -> Result<Value> {
    let user = acc.account.username.as_str();
    let home = &acc.account.home;
    let archive = target.join(ARCHIVE);
    let rollback = target.join(format!(
        ".rollback-{}.tar.gz",
        uuid::Uuid::new_v4().simple()
    ));
    let files: Result<()> = async {
        if clean {
            job_progress::phase("recovery");
            executor
                .run_pipeline(
                    &create_argv(home, &m.path),
                    Some(user),
                    &dd_argv(&rollback),
                    None,
                    JOB_TIMEOUT,
                )
                .await
                .map_err(|_| {
                    unchanged(
                        ErrorCode::PreconditionFailed,
                        "the rollback archive could not be made; nothing was changed",
                    )
                })?;
            let emptied = executor
                .run_command_as(
                    &[
                        "/usr/bin/find".to_owned(),
                        format!("{home}/{}", m.path),
                        "-mindepth".to_owned(),
                        "1".to_owned(),
                        "-delete".to_owned(),
                    ],
                    Some(user),
                )
                .await;
            if !matches!(emptied, Ok(r) if r.ok) {
                return Err(xpanel_err(
                    ErrorCode::PreconditionFailed,
                    "the site folder could not be emptied",
                ));
            }
        }
        job_progress::phase("files");
        let put = executor
            .run_pipeline(
                &cat_argv(&archive),
                None,
                &extract_argv(home, !clean),
                Some(user),
                JOB_TIMEOUT,
            )
            .await;
        if put.is_err() && clean {
            let _ = executor
                .run_pipeline(
                    &cat_argv(&rollback),
                    None,
                    &extract_argv(home, false),
                    Some(user),
                    JOB_TIMEOUT,
                )
                .await;
        }
        put.map_err(|_| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                "the site files could not be restored",
            )
        })
    }
    .await;
    remove(executor, &rollback).await;
    files?;
    let (mut restored, mut failed) = (Vec::new(), Vec::new());
    if with_databases && !m.databases.is_empty() {
        job_progress::phase("databases");
        for (done, d) in m.databases.iter().enumerate() {
            job_progress::units(done as u64, Some(m.databases.len() as u64), "databases");
            job_progress::item(Some(&d.name));
            let dump_file = target.join(format!("{}.sql", d.name));
            let before = target.join(format!(".rollback-{}.sql", d.name));
            let ok = async {
                if sha256_file_hex(&dump_file)? != d.sha256 {
                    return Err(xpanel_err(ErrorCode::Conflict, "dump changed"));
                }
                dump(executor, &d.name, &d.engine, &before).await?;
                if let Err(e) = load(state, executor, acc, &d.name, &d.engine, &dump_file).await {
                    let _ = load(state, executor, acc, &d.name, &d.engine, &before).await;
                    return Err(e);
                }
                Ok(())
            }
            .await;
            remove(executor, &before).await;
            if ok.is_ok() {
                restored.push(d.name.clone());
            } else {
                failed.push(d.name.clone());
            }
        }
    }
    Ok(json!({ "restored": restored, "failed": failed }))
}

/// Into a new folder of the home, as the account; the live site is not touched.
async fn extract(
    executor: &LinuxHostExecutor,
    acc: &AccountRecord,
    target: &Path,
    m: &Manifest,
) -> Result<String> {
    let user = acc.account.username.as_str();
    let folder = format!("website-restore-{}", m.id);
    let into = format!("{}/{folder}", acc.account.home);
    let made = executor
        .run_command_as(
            &[
                "/usr/bin/mkdir".to_owned(),
                "-m".to_owned(),
                "0750".to_owned(),
                "--".to_owned(),
                into.clone(),
            ],
            Some(user),
        )
        .await;
    if !matches!(made, Ok(r) if r.ok) {
        return Err(unchanged(
            ErrorCode::Conflict,
            "the restore folder already exists",
        ));
    }
    job_progress::phase("files");
    executor
        .run_pipeline(
            &cat_argv(&target.join(ARCHIVE)),
            None,
            &extract_argv(&into, false),
            Some(user),
            JOB_TIMEOUT,
        )
        .await
        .map_err(|_| {
            xpanel_err_detail(
                ErrorCode::PreconditionFailed,
                "the backup could not be extracted",
                &[("stateChanged", json!(true))],
            )
        })?;
    Ok(folder)
}

/// The archive of one finished backup, opened for a streamed download.
pub fn open_archive(
    state: &AgentAppState,
    acc: &AccountRecord,
    domain_id: &str,
    id: &str,
) -> Result<(std::fs::File, u64, String)> {
    let name = state
        .store
        .list_domains(Some(&acc.account.id))?
        .into_iter()
        .find(|d| d.id == domain_id)
        .map(|d| d.name)
        .ok_or_else(|| unchanged(ErrorCode::NotFound, "backup not found"))?;
    if !is_stamp(id)
        || !list(&state.backup_root, &acc.account.username, domain_id)
            .iter()
            .any(|m| m.id == id)
    {
        return Err(unchanged(ErrorCode::NotFound, "backup not found"));
    }
    let path = site_dir(&state.backup_root, &acc.account.username, domain_id)
        .join(id)
        .join(ARCHIVE);
    let file = crate::peer_auth::open_nofollow_readonly(&path)?;
    let len = file
        .metadata()
        .ok()
        .filter(std::fs::Metadata::is_file)
        .map(|m| m.len())
        .ok_or_else(|| unchanged(ErrorCode::NotFound, "backup not found"))?;
    Ok((file, len, format!("website-{name}-{id}.tar.gz")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps_are_strict() {
        assert!(is_stamp("20261216T020000Z-0123abcd"));
        assert!(is_stamp(&stamp()));
        for bad in [
            "20261216T020000Z-0123ABCD",
            "20261216T020000Z-0123abc",
            "../20261216T020000Z-0123ab",
            "2026121xT020000Z-0123abcd",
        ] {
            assert!(!is_stamp(bad), "{bad}");
        }
    }

    #[test]
    fn archives_are_read_and_written_by_tar_as_the_account() {
        assert_eq!(
            create_argv("/home/alice", "public_html"),
            [
                "/usr/bin/tar",
                "--create",
                "--gzip",
                "--file=-",
                "--directory=/home/alice",
                "--",
                "public_html"
            ]
        );
        assert_eq!(
            extract_argv("/home/alice/website-restore-x", false),
            [
                "/usr/bin/tar",
                "--extract",
                "--gzip",
                "--file=-",
                "--directory=/home/alice/website-restore-x",
                "--no-same-owner"
            ]
        );
        assert_eq!(
            extract_argv("/home/alice", true).last().unwrap(),
            "--keep-newer-files"
        );
        assert_eq!(
            dd_argv(Path::new(
                "/var/backups/xpanel/alice/website/d/i/files.tar.gz"
            )),
            [
                "/usr/bin/dd",
                "of=/var/backups/xpanel/alice/website/d/i/files.tar.gz",
                "status=none"
            ]
        );
    }

    #[test]
    fn only_finished_backups_are_listed_newest_first() {
        let root = crate::test_dir::TestDir::new("xpanel-wb");
        let dir = site_dir(&root, "alice", "d1");
        for (id, at, manifest) in [
            ("20261215T000000Z-00000001", "2026-12-15T00:00:00Z", true),
            ("20261216T000000Z-00000002", "2026-12-16T00:00:00Z", true),
            ("20261217T000000Z-00000003", "2026-12-17T00:00:00Z", false),
        ] {
            std::fs::create_dir_all(dir.join(id)).unwrap();
            if manifest {
                let m = Manifest {
                    id: id.to_owned(),
                    created_at: at.to_owned(),
                    path: "public_html".to_owned(),
                    bytes: 10,
                    site_bytes: Some(20),
                    databases: vec![],
                };
                std::fs::write(dir.join(id).join(MANIFEST), serde_json::to_vec(&m).unwrap())
                    .unwrap();
            }
        }
        std::fs::create_dir_all(dir.join("not-a-stamp")).unwrap();
        let ids: Vec<String> = list(&root, "alice", "d1")
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(
            ids,
            ["20261216T000000Z-00000002", "20261215T000000Z-00000001"]
        );
        assert!(list(&root, "alice", "nope").is_empty());
    }

    #[test]
    fn a_backup_is_refused_past_the_remaining_quota_or_the_store_free_space() {
        let gib = 1024 * 1024 * 1024;
        assert!(check_room(Some(100), Some(100), Some(gib)).is_ok());
        assert!(
            check_room(Some(100), None, Some(gib)).is_ok(),
            "unlimited plan"
        );
        for (estimate, left, free, code, reason) in [
            (
                Some(101),
                Some(100),
                Some(gib),
                ErrorCode::LimitExceeded,
                "quota_exceeded",
            ),
            (
                Some(1),
                Some(-5),
                Some(gib),
                ErrorCode::LimitExceeded,
                "quota_exceeded",
            ),
            (
                Some(100),
                None,
                Some(STORE_MARGIN_BYTES + 99),
                ErrorCode::LimitExceeded,
                "store_space_short",
            ),
            (
                Some(100),
                None,
                None,
                ErrorCode::LimitExceeded,
                "store_space_short",
            ),
            (
                None,
                None,
                Some(gib),
                ErrorCode::PreconditionFailed,
                "site_unmeasured",
            ),
        ] {
            let e = check_room(estimate, left, free).unwrap_err();
            assert_eq!((e.code, &e.detail["reason"]), (code, &json!(reason)));
            assert_eq!(e.detail["stateChanged"], json!(false));
        }
        assert!(free_bytes(&std::env::temp_dir().join("not/made/yet")).is_some());
    }

    #[test]
    fn a_running_job_holds_the_account_slot_against_a_delete() {
        let job = |kind| Job {
            id: uuid::Uuid::new_v4().to_string(),
            kind,
            domain_id: "d1".to_owned(),
        };
        let user = format!("wb{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
        claim(&user, &job("restore")).unwrap();
        let e = claim(&user, &job("delete")).unwrap_err();
        assert_eq!(e.code, ErrorCode::Conflict);
        assert_eq!(e.detail["reason"], json!("OPERATION_IN_PROGRESS"));
        release(&user);
        claim(&user, &job("delete")).unwrap();
        release(&user);
        assert!(running(&user).is_none());
    }

    #[test]
    fn a_notice_goes_only_to_the_account_contact_or_its_own_mailboxes() {
        let acc = crate::staging::tests::account();
        let mailbox = |account_id: &str, login: &str, email: bool| ServiceUserRecord {
            id: uuid::Uuid::new_v4().to_string(),
            account_id: account_id.to_owned(),
            login: login.to_owned(),
            local_part: None,
            domain_id: None,
            services: crate::ports::ServiceCapabilities {
                email,
                ..Default::default()
            },
            mail_quota_mb: None,
            ftp_dir: None,
            webdisk_read_only: None,
            password_hash: None,
        };
        let users = [
            mailbox(&acc.account.id, "info@alice.example.test", true),
            mailbox(&acc.account.id, "ftp@alice.example.test", false),
            mailbox("someone-else", "boss@other.example.test", true),
        ];
        let contact = acc.account.contact_email.to_ascii_uppercase();
        assert!(notify_allowed(&contact, &acc, &users));
        assert!(notify_allowed("Info@alice.example.test", &acc, &users));
        for other in [
            "ftp@alice.example.test",
            "boss@other.example.test",
            "victim@example.org",
        ] {
            assert!(!notify_allowed(other, &acc, &users), "{other}");
        }
    }

    #[test]
    fn requests_are_strict_and_notices_carry_no_caller_text() {
        let (d, r) = parse_request(&json!({ "op": "create", "domainId": "d1", "databases": ["alice_wp"], "notify": "a@example.test" })).unwrap();
        assert_eq!(d, "d1");
        assert_eq!(
            r,
            Request::Create {
                databases: vec!["alice_wp".to_owned()],
                notify: Some("a@example.test".to_owned())
            }
        );
        let e = parse_request(&json!({ "op": "create", "domainId": "d1", "notify": "x\nBcc: y" }))
            .unwrap_err();
        assert_eq!(e.detail["reason"], json!("invalid_email"));
        assert_eq!(
            parse_request(&json!({ "op": "restore", "domainId": "d1", "id": "20261216T020000Z-0123abcd", "mode": "clean" })).unwrap().1,
            Request::Restore { id: "20261216T020000Z-0123abcd".to_owned(), clean: true, databases: true }
        );
        for bad in [
            json!({ "op": "restore", "domainId": "d1", "id": "20261216T020000Z-0123abcd", "mode": "x" }),
            json!({ "op": "extract", "domainId": "d1", "id": "../x" }),
            json!({ "op": "delete", "domainId": "d1", "ids": [] }),
            json!({ "op": "delete", "domainId": "d1", "ids": ["../../etc"] }),
            json!({ "op": "wipe", "domainId": "d1" }),
            json!({ "op": "create" }),
        ] {
            assert!(parse_request(&bad).is_err(), "{bad}");
        }
        let (subject, text) = notice("alice.example.test", true, "2026-12-16T02:00:00Z");
        assert_eq!(subject, "Website backup finished: alice.example.test");
        assert!(
            text.starts_with("The backup of alice.example.test finished at 2026-12-16 02:00 UTC.")
        );
    }
}
