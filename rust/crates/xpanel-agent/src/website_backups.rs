//! Website backups: one site's document root plus chosen databases, kept in the root-only backup
//! store under `<root>/<user>/website/<domainId>/<id>/`. Files are read and written by `tar` as the
//! account, so a planted symlink reaches only what the account itself can reach, and root never
//! writes inside the home. One backup, restore or extract runs per account at a time, and a backup
//! is listed only once its manifest exists.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{AuditOutcome, ErrorCode, Limit, Result};
use xpanel_db::NewAuditEntry;

use crate::backup_restore::{dump_engine, merged_bytes, valid_db_name};
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::{
    DEFAULT_MAX_OUTPUT_BYTES, HostAction, LinuxHostExecutor, MAX_FILE_LISTING_BYTES,
};
use crate::job_progress;
use crate::peer_auth::{AgentCallerIdentity, CallerRole};
use crate::ports::{AccountRecord, DatabaseRecord, DomainRecord, ServiceUserRecord, now_iso_utc};
use crate::recovery::{self, Loaded, SiteFiles, dump, dump_file, load};
use crate::routes::AgentAppState;

pub const MAX_SITE_BACKUPS: usize = 10;
const JOB_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const ARCHIVE: &str = "files.tar.gz";
const MANIFEST: &str = "manifest.json";
pub(crate) const TAR: &str = "/usr/bin/tar";
/// Free space a new backup must leave on the store's file system beyond the site's size; the
/// store sits outside every account quota, so this keeps repeated backups from filling the host.
pub(crate) const STORE_MARGIN_BYTES: u64 = 256 * 1024 * 1024;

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
    /// The folder the site's wildcard has of its own, archived beside it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wildcard_path: Option<String>,
    /// The folders outside the site its applications keep data in.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub data_paths: Vec<String>,
    /// Archive size.
    pub bytes: u64,
    /// The site's size on disk when it was archived, for the quota check of an extract.
    pub site_bytes: Option<u64>,
    pub databases: Vec<DumpRecord>,
}

impl Manifest {
    fn folders(&self) -> Vec<String> {
        std::iter::once(&self.path)
            .chain(&self.wildcard_path)
            .chain(&self.data_paths)
            .cloned()
            .collect()
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub id: String,
    pub kind: &'static str,
    /// `None` for work on the account's databases or its recovery copies.
    pub domain_id: Option<String>,
}

/// Process-wide: at most one backup or restore per account; a restart ends it with the process.
static RUNNING: LazyLock<Mutex<HashMap<String, Job>>> = LazyLock::new(Default::default);

pub(crate) fn running(user: &str) -> Option<Job> {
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
            "a backup or restore is already running for this account",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("OPERATION_IN_PROGRESS")),
            ],
        ));
    }
    jobs.insert(user.to_owned(), job.clone());
    Ok(())
}

/// The account's job slot, held until this is dropped.
pub(crate) struct Slot(String);

impl Drop for Slot {
    fn drop(&mut self) {
        release(&self.0);
    }
}

/// Keeps website jobs and recovery copies of the account still while work on its databases runs.
pub(crate) fn hold(user: &str) -> Result<Slot> {
    let job = Job {
        id: uuid::Uuid::new_v4().to_string(),
        kind: "restore",
        domain_id: None,
    };
    claim(user, &job).map(|()| Slot(user.to_owned()))
}

/// [`hold`], once other work on the account's backups has ended; `until` bounds the wait.
pub(crate) async fn hold_when_free(user: &str, until: Instant) -> Result<Slot> {
    loop {
        match hold(user) {
            Err(e)
                if e.code == ErrorCode::Conflict
                    && Instant::now() < until
                    && !job_progress::cancel_requested() =>
            {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            held => return held,
        }
    }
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

pub(crate) fn stamp() -> String {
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

/// `tar` writing the site's folders (relative to the home) to stdout; run as the account.
pub fn create_argv(home: &str, folders: &[String]) -> Vec<String> {
    let mut argv = vec![
        TAR.to_owned(),
        "--create".to_owned(),
        "--gzip".to_owned(),
        "--file=-".to_owned(),
        format!("--directory={home}"),
        "--".to_owned(),
    ];
    argv.extend_from_slice(folders);
    argv
}

/// `tar` reading an archive from stdin into `directory`; run as the account. A merge keeps files
/// newer than their archived copy. GNU tar 1.35 then fails on every folder that exists unless
/// `--keep-directory-symlink` is given too. With it tar writes through a link to a folder, so
/// `SiteFiles::remove_links_at` goes first and this must never run as root.
pub fn extract_argv(directory: &str, keep_newer: bool) -> Vec<String> {
    let mut argv = vec![
        TAR.to_owned(),
        "--extract".to_owned(),
        "--gzip".to_owned(),
        "--file=-".to_owned(),
        format!("--directory={directory}"),
        "--no-same-owner".to_owned(),
        "--preserve-permissions".to_owned(),
    ];
    if keep_newer {
        // The names it prints are what `missing_files` looks for once it has ended.
        argv.extend(
            [
                "--keep-newer-files",
                "--keep-directory-symlink",
                "--verbose",
            ]
            .map(str::to_owned),
        );
    }
    argv
}

/// The files among `listed`, the names GNU tar printed while it merged, that the site does not
/// have now. tar ends well although it skips what is below a file that took a folder's name. Only
/// names are looked up, as the account.
async fn missing_files(
    executor: &LinuxHostExecutor,
    home: &str,
    user: Option<&str>,
    listed: &str,
) -> Result<Vec<String>> {
    use std::os::unix::ffi::OsStringExt;
    let mut paths = Vec::with_capacity(listed.len());
    for name in listed.lines().filter(|n| !n.ends_with('/')) {
        paths.extend(crate::cpanel_import::tar_unquote(name).into_vec());
        paths.push(0);
    }
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let look = [
        "/usr/bin/xargs",
        "-0",
        "/bin/sh",
        "-c",
        r#"cd "$0" || exit 1; for f do [ -e "$f" ] || [ -L "$f" ] || printf '%s\0' "$f"; done"#,
        home,
    ]
    .map(str::to_owned);
    let looked = executor
        .for_file_listing()
        .run_command_input(&look, user, Some(&paths))
        .await?;
    if !looked.ok || looked.stdout.len() >= *MAX_FILE_LISTING_BYTES {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "the restored files could not be checked",
        ));
    }
    Ok(looked
        .stdout
        .split_terminator('\0')
        .map(str::to_owned)
        .collect())
}

/// The result of a restore, with the files it could not bring back when there are any.
fn restored_result(
    restored: &[String],
    failed: &[String],
    spared: &[String],
    links: &[String],
    missing: &[String],
) -> Value {
    let mut result = json!({ "restored": restored, "failed": failed });
    if !spared.is_empty() {
        result["leftAsTheyWere"] = json!(spared);
        result["message"] = json!(format!(
            "the folders of other sites inside this one were left as they were: {}",
            spared.join(", ")
        ));
    }
    if !links.is_empty() {
        result["linksReplaced"] = json!(links);
        result["message"] = json!(format!(
            "links replaced by the folders of the backup: {}",
            links.join(", ")
        ));
    }
    if let Some(first) = missing.first() {
        result["missing"] = json!(missing.len());
        result["firstMissing"] = json!(first);
        result["message"] = json!(format!(
            "files of the backup that did not come back: {}; the first is {first}",
            missing.len()
        ));
    }
    result
}

pub(crate) fn cat_argv(path: &Path) -> Vec<String> {
    vec![
        "/usr/bin/cat".to_owned(),
        "--".to_owned(),
        path.to_string_lossy().into_owned(),
    ]
}

/// `dd` run by root writing a root-only file of the store.
pub(crate) fn dd_argv(path: &Path) -> Vec<String> {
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

/// Read as the account, so an unreadable or planted path never makes root walk elsewhere.
pub(crate) async fn bytes_of(
    executor: &LinuxHostExecutor,
    home: &str,
    user: Option<&str>,
    folders: &[String],
) -> Option<u64> {
    if folders.is_empty() {
        return Some(0);
    }
    let folders: Vec<String> = folders.iter().map(|f| format!("{home}/{f}")).collect();
    executor.file_bytes(&folders, user).await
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
    // Read by root as the usage page does: the account cannot read every folder of its own home
    // (rootless Podman makes its overlay work folders unreadable). The panel sets the home path,
    // and no symlink in it is followed.
    let home = [acc.account.home.clone()];
    let used = executor.file_bytes(&home, None).await?;
    Some(i64::try_from(mb.saturating_mul(1024 * 1024)).unwrap_or(i64::MAX) - used as i64)
}

fn site(state: &AgentAppState, acc: &AccountRecord, domain_id: &str) -> Result<Vec<String>> {
    folders(
        acc,
        domain_id,
        &state.store.list_domains(Some(&acc.account.id))?,
    )
}

/// The folders of a domain the account serves files from, relative to the home: its document root,
/// then the one its wildcard has of its own, unless that lies in the first.
fn folders(acc: &AccountRecord, domain_id: &str, domains: &[DomainRecord]) -> Result<Vec<String>> {
    let path = crate::site_publisher::target(acc, domain_id, domains)
        .map(|t| t.path)
        .map_err(|_| {
            unchanged(
                ErrorCode::NotFound,
                "the domain is not an active site of this account",
            )
        })?;
    let wildcard = domains
        .iter()
        .find(|d| d.id == domain_id)
        .and_then(|d| d.wildcard_doc_root.as_deref())
        .and_then(|root| root.strip_prefix(&format!("{}/", acc.account.home)))
        .filter(|rel| !format!("{rel}/").starts_with(&format!("{path}/")))
        .map(str::to_owned);
    Ok(std::iter::once(path).chain(wildcard).collect())
}

/// The document roots of the account's other domains that lie inside `folders`, relative to the
/// home: a restore of this site leaves them alone.
pub(crate) fn inner_sites(
    acc: &AccountRecord,
    domain_id: &str,
    folders: &[String],
    domains: &[DomainRecord],
) -> Vec<String> {
    let home = format!("{}/", acc.account.home);
    let mut inner: Vec<String> = domains
        .iter()
        .filter(|d| d.id != domain_id)
        .flat_map(|d| [Some(d.doc_root.as_str()), d.wildcard_doc_root.as_deref()])
        .flatten()
        .filter_map(|root| root.strip_prefix(&home))
        .map(|rel| rel.trim_end_matches('/').to_owned())
        .filter(|rel| folders.iter().any(|f| rel.starts_with(&format!("{f}/"))))
        .collect();
    inner.sort();
    inner.dedup();
    inner
}

/// Free bytes of the file system that holds `path`, measured at its nearest existing folder.
pub(crate) fn free_bytes(path: &Path) -> Option<u64> {
    path.ancestors()
        .find_map(|p| nix::sys::statvfs::statvfs(p).ok())
        .map(|s| s.blocks_available() * s.fragment_size())
}

/// A new backup must fit what the plan has left and leave the margin free on the store.
pub(crate) fn check_room(
    estimate: Option<u64>,
    left: Option<i64>,
    free: Option<u64>,
) -> Result<()> {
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
            "the size could not be measured, so no backup was started",
            "size_unmeasured",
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

pub(crate) fn own_databases(
    databases: &[DatabaseRecord],
    acc: &AccountRecord,
) -> Vec<(String, String)> {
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
            let folders = site(state, acc, id)?;
            let estimate = if tar {
                bytes_of(&state.executor, &acc.account.home, Some(user), &folders).await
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
        "recoveries": recovery::view(&state.backup_root, acc),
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
    /// Puts back what a restore replaced and could not put back itself.
    Recover {
        id: String,
    },
    /// Deletes such a copy.
    Discard {
        id: String,
    },
}

impl Request {
    fn kind(&self) -> &'static str {
        match self {
            Self::Create { .. } => "create",
            Self::Restore { .. } => "restore",
            Self::Extract { .. } => "extract",
            Self::Delete { .. } => "delete",
            Self::Recover { .. } => "recover",
            Self::Discard { .. } => "discard",
        }
    }
}

fn bad(message: &str) -> xpanel_core::XpanelError {
    unchanged(ErrorCode::Validation, message)
}

/// `{op, domainId, ...}`; the domain and databases are checked against the account afterwards. The
/// operations on a recovery copy name no domain: its id says what it holds.
pub fn parse_request(body: &Value) -> Result<(Option<String>, Request)> {
    let obj = body
        .as_object()
        .ok_or_else(|| bad("request body must be JSON"))?;
    let op = obj.get("op").and_then(Value::as_str);
    let domain = obj
        .get("domainId")
        .and_then(Value::as_str)
        .filter(|d| !d.is_empty());
    if domain.is_none() && !matches!(op, Some("recover" | "discard")) {
        return Err(bad("choose a site"));
    }
    let id = || {
        obj.get("id")
            .and_then(Value::as_str)
            .filter(|i| is_stamp(i))
            .map(str::to_owned)
            .ok_or_else(|| unchanged(ErrorCode::NotFound, "backup not found"))
    };
    let req = match op {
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
        Some("recover") => Request::Recover { id: id()? },
        Some("discard") => Request::Discard { id: id()? },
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
    Ok((domain.map(str::to_owned), req))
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
    let user = acc.account.username.clone();
    let copy = match &req {
        Request::Recover { id } | Request::Discard { id } => Some(
            recovery::list(&state.backup_root, &acc)
                .into_iter()
                .find(|(_, copy)| copy.id == *id)
                .ok_or_else(|| unchanged(ErrorCode::NotFound, "recovery copy not found"))?,
        ),
        _ => None,
    };
    let folders = match &domain_id {
        Some(id) if copy.is_none() => site(&state, &acc, id)?,
        _ => Vec::new(),
    };
    let data = match &domain_id {
        Some(id) => crate::site_applications::data_folders(state.store.root_dir(), &acc, id),
        None => Vec::new(),
    };
    let all = [folders.as_slice(), &data].concat();
    let site_id = domain_id.clone().unwrap_or_default();
    let dir = site_dir(&state.backup_root, &user, &site_id);
    let known = |id: &str| {
        list(&state.backup_root, &user, &site_id)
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
            let estimate = bytes_of(&state.executor, &acc.account.home, Some(&user), &all).await;
            let left = remaining(&state.executor, &acc, disk).await;
            check_room(estimate, left, free_bytes(&state.backup_root))?;
            None
        }
        Request::Discard { .. } => {
            claim(&user, &job)?;
            if let Some((dir, _)) = &copy {
                recovery::discard(dir);
            }
            release(&user);
            return Ok((200, json!({ "deleted": 1 })));
        }
        Request::Recover { .. } => None,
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
    let (kind, summary, steps): (&'static str, &'static str, &'static [&'static str]) = match &req {
        Request::Create { .. } => (
            "backup.website",
            "Back up a website of",
            &["archive", "databases"],
        ),
        Request::Restore { .. } => (
            "restore.website",
            "Restore a website of",
            &["recovery", "files", "databases"],
        ),
        Request::Recover { .. } => (
            "restore.website",
            "Put back what a restore replaced for",
            &["files", "databases"],
        ),
        _ => (
            "restore.website-extract",
            "Extract a website backup of",
            &["files"],
        ),
    };
    let spec = job_progress::JobSpec {
        kind,
        account_id: Some(acc.account.id.clone()),
        actor: caller.actor.clone(),
        summary: format!("{summary} {user}"),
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
                create(&state, &long, &acc, &site_id, (&folders, &data), databases)
                    .await
                    .map(|m| json!({ "id": m.id }))
            }
            (
                Request::Restore {
                    clean, databases, ..
                },
                Some(m),
            ) => {
                async {
                    let domains = state.store.list_domains(Some(&acc.account.id))?;
                    let owned = state.store.list_databases(&acc.account.id)?;
                    let folders = m.folders();
                    let spared = inner_sites(&acc, &site_id, &folders, &domains);
                    let site = SiteFiles {
                        home: &acc.account.home,
                        user: Some(&acc.account.username),
                        uid: acc.account.uid,
                        folders: &folders,
                        spared: &spared,
                    };
                    let backup = (dir.join(&m.id), &m);
                    let what = (*clean, *databases);
                    restore(
                        &long,
                        &state.backup_root,
                        &acc,
                        disk,
                        &owned,
                        site,
                        backup,
                        what,
                    )
                    .await
                }
                .await
            }
            (Request::Recover { .. }, _) => {
                async {
                    let (dir, copy) = copy
                        .ok_or_else(|| unchanged(ErrorCode::NotFound, "recovery copy not found"))?;
                    let owned = state.store.list_databases(&acc.account.id)?;
                    let user = Some(acc.account.username.as_str());
                    recovery::recover(&long, &acc, user, &owned, &dir, copy).await
                }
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
                .and_then(|d| d.into_iter().find(|d| d.id == site_id))
                .map_or_else(|| site_id.clone(), |d| d.name);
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
                outcome: if result.as_ref().is_ok_and(all_came_back) {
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

async fn create(
    state: &AgentAppState,
    executor: &LinuxHostExecutor,
    acc: &AccountRecord,
    domain_id: &str,
    (site_folders, data): (&[String], &[String]),
    databases: &[String],
) -> Result<Manifest> {
    let folders = &[site_folders, data].concat();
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
        let site_bytes = bytes_of(executor, &acc.account.home, Some(user), folders).await;
        let archive = target.join(ARCHIVE);
        job_progress::phase("archive");
        // The archive is compressed: its size has no known total, so it shows bytes and rate.
        job_progress::watch_size(
            &archive,
            None,
            executor
                // GNU tar exits 1 when a file of a live site changed while it was read.
                .run_pipeline_accepting(
                    &create_argv(&acc.account.home, folders),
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
            let sha256 = dump(executor, name, engine, &dump_file(&target, name)).await?;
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
            path: site_folders[0].clone(),
            wildcard_path: site_folders.get(1).cloned(),
            data_paths: data.to_vec(),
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

/// Whether a restore brought every file and every database back.
fn all_came_back(result: &Value) -> bool {
    result["missing"].is_null() && result["failed"].as_array().is_none_or(Vec::is_empty)
}

/// Refuses a restore the plan or the disk of the home has no room for. An emptied site gives its
/// `current` bytes back to the plan; the disk may be the one its copy goes to.
fn check_restore_room(need: u64, current: u64, left: Option<i64>, free: Option<u64>) -> Result<()> {
    let signed = |bytes: u64| i64::try_from(bytes).unwrap_or(i64::MAX);
    let message = if left.is_some_and(|l| signed(need) > l.saturating_add(signed(current))) {
        "the restored site would exceed the account plan disk quota; nothing was changed"
    } else if free.is_none_or(|f| f < need.saturating_add(STORE_MARGIN_BYTES)) {
        "the disk of the home has no room for the restored site; nothing was changed"
    } else {
        return Ok(());
    };
    Err(unchanged(ErrorCode::LimitExceeded, message))
}

/// A merge overwrites and adds but keeps newer files, and a link in the place of a folder gives
/// way to it; a clean restore first empties the site.
/// Before anything changes, the backup is read whole, the room is checked, and what will be
/// replaced is copied: the site's files for a clean restore, and each database. The copy is
/// removed once the restore succeeded or everything was put back; otherwise it stays, named in
/// the answer, for [`recovery::recover`].
#[allow(clippy::too_many_arguments)]
async fn restore(
    executor: &LinuxHostExecutor,
    root: &Path,
    acc: &AccountRecord,
    disk: Limit,
    owned: &[DatabaseRecord],
    site: SiteFiles<'_>,
    (dir, m): (PathBuf, &Manifest),
    (clean, with_databases): (bool, bool),
) -> Result<Value> {
    let archive = dir.join(ARCHIVE);
    let dumps: &[DumpRecord] = if with_databases { &m.databases } else { &[] };
    job_progress::phase("recovery");
    let archived_folders = recovery::check_whole(executor, &archive).await?;
    recovery::check_dumps(&dir, dumps).await?;
    let files = if clean {
        site.check_can_empty(executor).await?;
        let all = bytes_of(executor, site.home, site.user, site.folders).await;
        let spared = bytes_of(executor, site.home, site.user, site.spared).await;
        let current = all
            .map(|all| all.saturating_sub(spared.unwrap_or(0)))
            .ok_or_else(|| {
                unchanged(
                    ErrorCode::PreconditionFailed,
                    "the site size could not be measured; nothing was changed",
                )
            })?;
        check_restore_room(
            m.site_bytes.unwrap_or(m.bytes),
            current,
            remaining(executor, acc, disk).await,
            free_bytes(Path::new(site.home)),
        )?;
        Some((site, current))
    } else {
        let left = remaining(executor, acc, disk).await;
        let free = free_bytes(Path::new(site.home));
        let whole = m.site_bytes.unwrap_or(m.bytes);
        // What is there already takes no more room, which is looked at only when it matters.
        if check_restore_room(whole, 0, left, free).is_err() {
            let added = merged_bytes(executor, &archive, ARCHIVE, site.home, site.user).await;
            check_restore_room(added.unwrap_or(whole), 0, left, free)?;
        }
        None
    };
    // A database that is gone now has nothing to go back to, and nothing to be loaded into.
    let mut here = own_databases(owned, acc);
    here.retain(|(name, engine)| dumps.iter().any(|d| d.name == *name && d.engine == *engine));
    let copy = if clean || !here.is_empty() {
        Some(recovery::make(executor, root, acc, files, &here).await?)
    } else {
        None
    };

    job_progress::phase("files");
    let put = async {
        let links = if clean {
            Vec::new()
        } else {
            site.remove_links_at(executor, &archived_folders).await?
        };
        let listed = site.put(executor, &archive, clean).await?;
        Ok::<_, xpanel_core::XpanelError>((links, listed))
    };
    let (links, listed) = match put.await {
        Ok(done) => done,
        Err(stopped) => {
            let why = stopped.message;
            let mut message = format!("the site files could not be restored: {why}");
            if let Some((dir, copy)) = copy {
                let files = dir.join(ARCHIVE);
                if !clean {
                    recovery::discard(&dir);
                } else if site.put(executor, &files, true).await.is_ok() {
                    recovery::discard(&dir);
                    message = format!(
                        "the site files could not be restored: {why}; the site was put back as it was"
                    );
                } else {
                    message = format!(
                        "the site files could not be restored: {why}, and the site could not be put back whole; its files from before the restore are kept in the recovery copy {}",
                        copy.id
                    );
                    recovery::keep_only(&dir, copy, true, &[]);
                }
            }
            return Err(xpanel_err(ErrorCode::PreconditionFailed, message));
        }
    };
    // A check that could not run is an error, given once the databases are back too.
    let missing = missing_files(executor, site.home, site.user, &listed).await;
    let (mut restored, mut failed, mut broken) = (Vec::new(), Vec::new(), Vec::new());
    if !dumps.is_empty() {
        job_progress::phase("databases");
    }
    for (done, d) in dumps.iter().enumerate() {
        job_progress::units(done as u64, Some(dumps.len() as u64), "databases");
        job_progress::item(Some(&d.name));
        let new = cat_argv(&dump_file(&dir, &d.name));
        let new = load(executor, acc, owned, &d.name, &d.engine, &new);
        let kept = copy
            .as_ref()
            .filter(|_| here.iter().any(|(name, _)| *name == d.name));
        let loaded = match kept {
            Some((before, _)) => {
                let before = cat_argv(&dump_file(before, &d.name));
                let old = recovery::replace(executor, acc, owned, &d.name, &d.engine, &before);
                recovery::load_or_put_back(new, old).await
            }
            None => Loaded::PutBack,
        };
        match loaded {
            Loaded::New => restored.push(d.name.clone()),
            Loaded::PutBack => failed.push(d.name.clone()),
            Loaded::Broken => {
                failed.push(d.name.clone());
                broken.push(d.name.clone());
            }
        }
    }
    let kept = copy.map(|(dir, copy)| {
        let id = copy.id.clone();
        if broken.is_empty() {
            recovery::discard(&dir);
        } else {
            recovery::keep_only(&dir, copy, false, &broken);
        }
        id
    });
    if let Some(why) = recovery::databases_failed(&restored, &failed, &broken, kept.as_deref()) {
        job_progress::fail_with(why);
    }
    let result = restored_result(&restored, &failed, site.spared, &links, &missing?);
    if failed.is_empty()
        && !all_came_back(&result)
        && let Some(why) = result["message"].as_str()
    {
        job_progress::fail_with(why);
    }
    Ok(result)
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
            create_argv(
                "/home/alice",
                &["public_html".to_owned(), "wild".to_owned()]
            ),
            [
                "/usr/bin/tar",
                "--create",
                "--gzip",
                "--file=-",
                "--directory=/home/alice",
                "--",
                "public_html",
                "wild"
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
                "--no-same-owner",
                "--preserve-permissions"
            ]
        );
        assert_eq!(
            extract_argv("/home/alice", true)[7..],
            [
                "--keep-newer-files",
                "--keep-directory-symlink",
                "--verbose"
            ]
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

    /// The site folder is always there when a merge starts. GNU tar 1.35 fails on such a folder when
    /// it only keeps newer files, and the databases after the files are then never restored.
    #[test]
    fn a_merge_goes_into_folders_that_exist_and_keeps_newer_files() {
        use std::os::unix::fs::PermissionsExt;
        use std::process::{Command, Stdio};
        let root = crate::test_dir::TestDir::new("xpanel-wb-merge");
        let (from, home) = (root.join("from"), root.join("home"));
        let archive = root.join("files.tar.gz");
        let put = |file: PathBuf, text: &str, year: &str| {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, text).unwrap();
            let mut set = Command::new("touch");
            assert!(
                set.arg("-d")
                    .arg(year)
                    .arg(&file)
                    .status()
                    .unwrap()
                    .success()
            );
        };
        for file in ["older", "newer", "img/a", "gone/b"] {
            put(from.join("site").join(file), "archived", "2025-06-01");
        }
        let packed = Command::new(TAR)
            .args(&create_argv(from.to_str().unwrap(), &["site".to_owned()])[1..])
            .stdout(std::fs::File::create(&archive).unwrap())
            .status()
            .unwrap();
        assert!(packed.success());
        put(home.join("site/older"), "mine", "2025-01-01");
        put(home.join("site/newer"), "mine", "2025-12-01");
        let img = home.join("site/img");
        std::fs::create_dir_all(&img).unwrap();
        std::fs::set_permissions(&img, std::fs::Permissions::from_mode(0o700)).unwrap();
        let done = Command::new(TAR)
            .args(&extract_argv(home.to_str().unwrap(), true)[1..])
            .stdin(Stdio::from(std::fs::File::open(&archive).unwrap()))
            .output()
            .unwrap();
        assert!(
            done.status.success(),
            "{}",
            String::from_utf8_lossy(&done.stderr)
        );
        for (file, text) in [
            ("older", "archived"),
            ("newer", "mine"),
            ("img/a", "archived"),
            ("gone/b", "archived"),
        ] {
            let now = std::fs::read_to_string(home.join("site").join(file)).unwrap();
            assert_eq!(now, text, "{file}");
        }
        let mode = std::fs::metadata(&img).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700, "a folder that exists keeps its mode");
    }

    /// GNU tar ends with 0 when a file took the name of an archived folder, and skips what was in it.
    #[tokio::test]
    async fn a_merge_names_the_files_it_could_not_bring_back() {
        use std::process::{Command, Stdio};
        let root = crate::test_dir::TestDir::new("xpanel-wb-missing");
        let (from, home) = (root.join("from"), root.join("home"));
        let archive = root.join("files.tar.gz");
        for file in [
            "site/taken/a",
            "site/taken/\u{635}\u{648}\u{631}\u{629} 1\n2",
            "site/newer",
            "site/back",
        ] {
            let file = from.join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "archived").unwrap();
        }
        std::os::unix::fs::symlink("nowhere", from.join("site/link")).unwrap();
        let packed = Command::new(TAR)
            .args(&create_argv(from.to_str().unwrap(), &["site".to_owned()])[1..])
            .stdout(std::fs::File::create(&archive).unwrap())
            .status()
            .unwrap();
        assert!(packed.success());
        std::fs::create_dir_all(home.join("site")).unwrap();
        for own in ["site/taken", "site/newer"] {
            std::fs::write(home.join(own), "mine").unwrap();
        }
        let done = Command::new(TAR)
            .args(&extract_argv(home.to_str().unwrap(), true)[1..])
            .env("LC_ALL", "C")
            .stdin(Stdio::from(std::fs::File::open(&archive).unwrap()))
            .output()
            .unwrap();
        assert!(done.status.success(), "tar itself says nothing");
        let listed = String::from_utf8(done.stdout).unwrap();
        let executor = LinuxHostExecutor::default();
        let home = home.to_str().unwrap();
        let mut missing = missing_files(&executor, home, None, &listed).await.unwrap();
        missing.sort();
        assert_eq!(
            missing,
            [
                "site/taken/a",
                "site/taken/\u{635}\u{648}\u{631}\u{629} 1\n2"
            ]
        );
        let result = restored_result(&[], &[], &[], &[], &missing);
        assert_eq!(
            (&result["missing"], &result["firstMissing"]),
            (&json!(2), &json!("site/taken/a"))
        );
        assert!(!all_came_back(&result), "this is no success");
        let arabic = xpanel_core::translator(xpanel_core::Locale::Ar)
            .translation(result["message"].as_str().unwrap())
            .expect("the message has its Arabic");
        assert!(arabic.contains("site/taken/a"), "{arabic}");
        assert_eq!(
            restored_result(&[], &[], &[], &[], &[]),
            json!({ "restored": [], "failed": [] })
        );
        assert!(
            missing_files(&executor, "/nonexistent", None, &listed)
                .await
                .is_err()
        );
    }

    /// A folder the owner moved away and linked comes back as a folder of the site. GNU tar 1.35
    /// wrote its files through the link, 1.34 skipped them below a link that leaves the site.
    #[tokio::test]
    async fn a_merge_puts_a_folder_back_where_a_link_took_its_place() {
        use std::os::unix::fs::symlink;
        let root = crate::test_dir::TestDir::new("xpanel-wb-linked");
        let (home, backup) = (root.join("home"), root.join("backup"));
        let write = |file: &str, text: &str| {
            let path = home.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        let held = |file: &str| std::fs::read_to_string(home.join(file)).ok();
        let names = ["out/deep/a", "in side/b", "shop/own", "real/c"];
        for file in names {
            write(&format!("site/{file}"), "archived");
        }
        symlink("real", home.join("site/link")).unwrap();
        std::fs::create_dir_all(&backup).unwrap();
        let packed = std::process::Command::new(TAR)
            .args(&create_argv(home.to_str().unwrap(), &["site".to_owned()])[1..])
            .stdout(std::fs::File::create(backup.join(ARCHIVE)).unwrap())
            .status()
            .unwrap();
        assert!(packed.success());

        // The site moved behind a link itself; `deep` leads on from the folder outside.
        std::fs::rename(home.join("site"), home.join("app")).unwrap();
        symlink("app", home.join("site")).unwrap();
        for (folder, to) in [
            ("out", root.join("outside")),
            ("in side", "real".into()),
            ("shop", root.join("shop")),
        ] {
            std::fs::remove_dir_all(home.join("app").join(folder)).unwrap();
            symlink(to, home.join("app").join(folder)).unwrap();
        }
        for folder in ["outside", "further", "shop"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        symlink(root.join("further"), root.join("outside/deep")).unwrap();

        let mut acc = crate::staging::tests::account();
        acc.account.home = home.to_str().unwrap().to_owned();
        let m = Manifest {
            id: "20261216T000000Z-00000004".to_owned(),
            created_at: "2026-12-16T00:00:00Z".to_owned(),
            path: "site".to_owned(),
            wildcard_path: None,
            data_paths: Vec::new(),
            bytes: 1,
            site_bytes: Some(1),
            databases: Vec::new(),
        };
        let (folders, spared) = (m.folders(), ["site/shop".to_owned()]);
        let site = SiteFiles {
            home: home.to_str().unwrap(),
            user: None,
            uid: acc.account.uid,
            folders: &folders,
            spared: &spared,
        };
        let done = restore(
            &LinuxHostExecutor::default(),
            &root.join("store"),
            &acc,
            Limit::Unlimited,
            &[],
            site,
            (backup, &m),
            (false, true),
        )
        .await
        .unwrap();

        for file in ["out/deep/a", "in side/b", "real/c"] {
            let file = format!("site/{file}");
            assert_eq!(held(&file).as_deref(), Some("archived"), "{file}: {done}");
        }
        let is_link = |file: &str| home.join(file).is_symlink();
        assert!(!is_link("site/out") && !is_link("site/in side"));
        assert!(is_link("site") && is_link("site/link") && is_link("site/shop"));
        let count = |dir: PathBuf| std::fs::read_dir(dir).unwrap().count();
        assert!(root.join("outside/deep").is_symlink());
        let outside = ["further", "shop"].map(|dir| count(root.join(dir)));
        assert_eq!((outside, count(home.join("app/real"))), ([0, 0], 1));
        let mut replaced: Vec<&str> = done["linksReplaced"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        replaced.sort_unstable();
        assert_eq!(replaced, ["site/in side", "site/out"]);
        assert!(all_came_back(&done), "{done}");
        assert!(
            xpanel_core::translator(xpanel_core::Locale::Ar)
                .translation(done["message"].as_str().unwrap())
                .is_some_and(|arabic| arabic.contains("site/in side"))
        );
    }

    /// Folders the owner closed even to itself, one above the site and one in it: the files come back
    /// and each folder is as closed as before, also after a merge that failed.
    #[tokio::test]
    async fn a_merge_writes_into_folders_closed_to_their_owner() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let root = crate::test_dir::TestDir::new("xpanel-wb-closed");
        let (home, backup) = (root.join("home"), root.join("backup"));
        let write = |file: &str, text: &str| {
            let path = home.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        let held = |file: &str| std::fs::read_to_string(home.join(file)).ok();
        let set = |folder: &str, mode: u32| {
            let mode = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(home.join(folder), mode).unwrap();
        };
        let mode = |folder: &str| {
            let there = std::fs::metadata(home.join(folder)).unwrap();
            there.permissions().mode() & 0o777
        };
        let (above, site, shut) = ("web/one", "web/one/site", "web/one/site/shut");
        let files = ["old", "gone", "linked/a", "taken"].map(|name| format!("{shut}/{name}"));
        for file in &files {
            write(file, "archived");
        }
        std::fs::create_dir_all(&backup).unwrap();
        let packed = std::process::Command::new(TAR)
            .args(&create_argv(home.to_str().unwrap(), &[site.to_owned()])[1..])
            .stdout(std::fs::File::create(backup.join(ARCHIVE)).unwrap())
            .status()
            .unwrap();
        assert!(packed.success());

        let m = Manifest {
            id: "20261216T000000Z-00000006".to_owned(),
            created_at: "2026-12-16T00:00:00Z".to_owned(),
            path: site.to_owned(),
            wildcard_path: None,
            data_paths: Vec::new(),
            bytes: 1,
            site_bytes: Some(1),
            databases: Vec::new(),
        };
        let mut acc = crate::staging::tests::account();
        acc.account.home = home.to_str().unwrap().to_owned();
        let (folders, executor) = (m.folders(), LinuxHostExecutor::default());
        let merge = || {
            restore(
                &executor,
                &root,
                &acc,
                Limit::Unlimited,
                &[],
                SiteFiles {
                    home: home.to_str().unwrap(),
                    user: None,
                    uid: acc.account.uid,
                    folders: &folders,
                    spared: &[],
                },
                (backup.clone(), &m),
                (false, true),
            )
        };

        let old = std::fs::File::create(home.join(&files[0])).unwrap();
        old.set_modified(std::time::UNIX_EPOCH).unwrap();
        std::fs::remove_file(home.join(&files[1])).unwrap();
        std::fs::remove_dir_all(home.join(shut).join("linked")).unwrap();
        symlink("/nonexistent", home.join(shut).join("linked")).unwrap();
        set(shut, 0o555);
        set(above, 0o551);
        let done = merge().await.unwrap();
        assert!(all_came_back(&done), "{done}");
        for file in &files {
            assert_eq!(held(file).as_deref(), Some("archived"), "{file}: {done}");
        }
        assert_eq!((mode(above), mode(shut)), (0o551, 0o555));

        // The site is gone, and with it what lies in the closed folder above it.
        for folder in [above, shut] {
            set(folder, 0o755);
        }
        std::fs::remove_dir_all(home.join(site)).unwrap();
        set(above, 0o551);
        merge().await.unwrap();
        assert_eq!(held(&files[1]).as_deref(), Some("archived"));

        // A folder with something in it stands where the backup has a file.
        std::fs::remove_file(home.join(&files[3])).unwrap();
        write(&format!("{}/inside", files[3]), "now");
        set(shut, 0o555);
        merge().await.unwrap_err();
        assert_eq!((mode(above), mode(shut)), (0o551, 0o555));

        for folder in [above, shut] {
            set(folder, 0o755);
        }
    }

    #[tokio::test]
    async fn a_merge_is_refused_only_for_what_it_adds() {
        let root = crate::test_dir::TestDir::new("xpanel-wb-room");
        let (home, backup) = (root.join("home"), root.join("backup"));
        let site_dir = home.join("site");
        std::fs::create_dir_all(&site_dir).unwrap();
        std::fs::create_dir_all(&backup).unwrap();
        let write = |file: &str, mib: usize| {
            std::fs::write(site_dir.join(file), vec![0u8; mib << 20]).unwrap();
        };
        write("big", 3);
        write("small", 1);
        let packed = std::process::Command::new(TAR)
            .args(&create_argv(home.to_str().unwrap(), &["site".to_owned()])[1..])
            .stdout(std::fs::File::create(backup.join(ARCHIVE)).unwrap())
            .status()
            .unwrap();
        assert!(packed.success());
        let mut acc = crate::staging::tests::account();
        acc.account.home = home.to_str().unwrap().to_owned();
        let m = Manifest {
            id: "20261216T000000Z-00000005".to_owned(),
            created_at: "2026-12-16T00:00:00Z".to_owned(),
            path: "site".to_owned(),
            wildcard_path: None,
            data_paths: Vec::new(),
            bytes: 1,
            site_bytes: Some(4 << 20),
            databases: Vec::new(),
        };
        let folders = m.folders();
        let executor = LinuxHostExecutor::default();
        let merge = |limit| {
            restore(
                &executor,
                &root,
                &acc,
                Limit::Bounded(limit),
                &[],
                SiteFiles {
                    home: home.to_str().unwrap(),
                    user: None,
                    uid: acc.account.uid,
                    folders: &folders,
                    spared: &[],
                },
                (backup.clone(), &m),
                (false, true),
            )
        };
        // Everything is there: nothing more is needed under a limit the archive alone would pass.
        merge(5).await.unwrap();
        std::fs::remove_file(site_dir.join("big")).unwrap();
        let before = state_of(&site_dir);
        let refused = merge(3).await.unwrap_err();
        assert_eq!(refused.code, ErrorCode::LimitExceeded);
        assert_eq!(state_of(&site_dir), before);
        merge(4).await.unwrap();
        assert_eq!(
            std::fs::metadata(site_dir.join("big")).unwrap().len(),
            3 << 20
        );
    }

    /// Every name below `dir` with its mode and what it holds.
    fn state_of(dir: &Path) -> Vec<(String, u32, Vec<u8>)> {
        use std::os::unix::fs::PermissionsExt;
        let mut out = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            let held = if path.is_dir() {
                out.extend(state_of(&path));
                Vec::new()
            } else {
                std::fs::read(&path).unwrap()
            };
            out.push((path.to_str().unwrap().to_owned(), mode, held));
        }
        out.sort();
        out
    }

    #[tokio::test]
    async fn a_clean_restore_brings_the_backup_back_or_leaves_the_site_as_it_was() {
        use std::os::unix::fs::PermissionsExt;
        let root = crate::test_dir::TestDir::new("xpanel-wb-clean");
        let (home, store, backup) = (root.join("home"), root.join("store"), root.join("backup"));
        let write = |file: &str, text: &str| {
            let path = home.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        let mode = |folder: &str, mode: u32| {
            let mode = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(home.join(folder), mode).unwrap();
        };
        let pack = |members: &[&str]| {
            std::fs::create_dir_all(&backup).unwrap();
            let members: Vec<String> = members.iter().map(|m| (*m).to_owned()).collect();
            let packed = std::process::Command::new(TAR)
                .args(&create_argv(home.to_str().unwrap(), &members)[1..])
                .stdout(std::fs::File::create(backup.join(ARCHIVE)).unwrap())
                .status()
                .unwrap();
            assert!(packed.success());
        };
        let mut acc = crate::staging::tests::account();
        acc.account.home = home.to_str().unwrap().to_owned();
        acc.account.uid = nix::unistd::getuid().as_raw();
        let m = Manifest {
            id: "20261216T000000Z-00000002".to_owned(),
            created_at: "2026-12-16T00:00:00Z".to_owned(),
            path: "site".to_owned(),
            wildcard_path: None,
            data_paths: Vec::new(),
            bytes: 1,
            site_bytes: Some(1),
            databases: Vec::new(),
        };
        let (folders, spared) = (m.folders(), ["site/shop[1]".to_owned()]);
        let site = SiteFiles {
            home: home.to_str().unwrap(),
            user: None,
            uid: acc.account.uid,
            folders: &folders,
            spared: &spared,
        };
        let executor = LinuxHostExecutor::default();
        let restored = || {
            let what = (true, true);
            let backup = (backup.clone(), &m);
            restore(
                &executor,
                &store,
                &acc,
                Limit::Unlimited,
                &[],
                site,
                backup,
                what,
            )
        };

        for file in ["site/a", "site/shut/b", "site/shop[1]/own"] {
            write(file, "archived");
        }
        mode("site/shut", 0o555);
        write("closed/c", "archived");
        pack(&["site"]);
        let whole = std::fs::read(backup.join(ARCHIVE)).unwrap();
        mode("site/shut", 0o755);
        for file in [
            "site/a",
            "site/shut/b",
            "site/shop[1]/own",
            "site/shut/added",
        ] {
            write(file, "now");
        }
        mode("site/shut", 0o555);
        let now = state_of(&home);

        // An archive that is cut: nothing starts.
        std::fs::write(backup.join(ARCHIVE), &whole[..whole.len() / 2]).unwrap();
        let err = restored().await.unwrap_err();
        assert!(err.message.contains("damaged"), "{}", err.message);
        assert_eq!(state_of(&home), now);

        // An archive with a file that cannot be written: the emptied site is put back.
        pack(&["site", "closed"]);
        mode("closed", 0o555);
        let before = state_of(&home.join("site"));
        let err = restored().await.unwrap_err();
        assert!(
            err.message.contains("put back as it was"),
            "{}",
            err.message
        );
        assert_eq!(state_of(&home.join("site")), before);
        assert!(recovery::list(&store, &acc).is_empty());

        // A folder the application closed is no obstacle, and the site inside is left alone.
        std::fs::write(backup.join(ARCHIVE), &whole).unwrap();
        let done = restored().await.unwrap();
        assert_eq!(done["leftAsTheyWere"], json!(spared), "{done}");
        let held = |file: &str| std::fs::read_to_string(home.join(file)).unwrap();
        assert_eq!(
            (held("site/a"), held("site/shut/b")),
            ("archived".into(), "archived".into())
        );
        assert_eq!(held("site/shop[1]/own"), "now");
        assert!(!home.join("site/shut/added").exists());
        let shut = std::fs::metadata(home.join("site/shut")).unwrap();
        assert_eq!(shut.permissions().mode() & 0o777, 0o555);
        assert!(recovery::list(&store, &acc).is_empty());

        // The agent is killed while the site is half empty: the copy is found and puts it back.
        let before = state_of(&home.join("site"));
        recovery::make(&executor, &store, &acc, Some((site, 1)), &[])
            .await
            .unwrap();
        let unfinished = store.join("alice/recovery/20261216T000000Z-00000003");
        std::fs::create_dir_all(&unfinished).unwrap();
        std::fs::remove_file(home.join("site/a")).unwrap();
        write("site/half", "new");
        let left = recovery::left_behind(&store);
        assert_eq!((left.len(), unfinished.exists()), (1, false));
        let (dir, copy) = recovery::list(&store, &acc).remove(0);
        assert_eq!(recovery::view(&store, &acc)[0]["id"], json!(left[0].id));
        recovery::recover(&executor, &acc, None, &[], &dir, copy)
            .await
            .unwrap();
        assert_eq!(state_of(&home.join("site")), before);
        assert!(recovery::list(&store, &acc).is_empty());

        mode("site/shut", 0o755);
        mode("closed", 0o755);
    }

    #[test]
    fn a_clean_restore_needs_the_room_the_emptied_site_does_not_give() {
        let mib = 1 << 20;
        let ok = |need: u64, current: u64, left, free: u64| {
            check_restore_room(need * mib, current * mib, left, Some(free * mib)).is_ok()
        };
        let left = Some(10 * mib as i64);
        assert!(ok(200, 190, left, 1000));
        assert!(!ok(201, 190, left, 1000), "the plan");
        assert!(ok(200, 0, None, 456));
        assert!(!ok(200, 0, None, 455), "the disk");
    }

    #[test]
    fn a_site_knows_the_folders_of_other_sites_inside_it() {
        let acc = crate::staging::tests::account();
        let domain = |id: &str, root: &str| {
            crate::staging::tests::domain(id, "a.example", "addon", &format!("/home/alice/{root}"))
        };
        let mut shop = domain("d2", "public_html/shop");
        shop.wildcard_doc_root = Some("/home/alice/public_html/wild".to_owned());
        let domains = [
            domain("d1", "public_html"),
            shop,
            domain("d3", "public_html"),
            domain("d4", "public_html2/x"),
        ];
        let inner = |id: &str| inner_sites(&acc, id, &["public_html".to_owned()], &domains);
        assert_eq!(inner("d1"), ["public_html/shop", "public_html/wild"]);
    }

    #[test]
    fn a_backup_takes_the_folder_of_the_sites_wildcard_too() {
        let acc = crate::staging::tests::account();
        let mut site =
            crate::staging::tests::domain("d1", "a.example", "primary", "/home/alice/public_html");
        let of = |d: &DomainRecord| folders(&acc, "d1", std::slice::from_ref(d)).unwrap();
        assert_eq!(of(&site), ["public_html"]);
        for (root, taken) in [
            ("/home/alice/wild", vec!["public_html", "wild"]),
            (
                "/home/alice/public_html_wild",
                vec!["public_html", "public_html_wild"],
            ),
            ("/home/alice/public_html/wild", vec!["public_html"]),
            ("/home/alice/public_html", vec!["public_html"]),
        ] {
            site.wildcard_doc_root = Some(root.to_owned());
            assert_eq!(of(&site), taken, "{root}");
        }
        // The manifest of a backup made before a site could have one is still read.
        let old = json!({
            "id": "20261216T000000Z-00000002", "createdAt": "2026-12-16T00:00:00Z",
            "path": "public_html", "bytes": 1, "siteBytes": 2, "databases": [],
        });
        let mut old: Manifest = serde_json::from_value(old).unwrap();
        assert_eq!(old.folders(), ["public_html"]);
        // What an application keeps outside the site comes back with it.
        old.data_paths = vec!["application-data/a1/data".to_owned()];
        assert_eq!(old.folders(), ["public_html", "application-data/a1/data"]);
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
                    wildcard_path: None,
                    data_paths: Vec::new(),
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
                "size_unmeasured",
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
            domain_id: Some("d1".to_owned()),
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
            mail_access: Default::default(),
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
            ftp_login: None,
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

    #[tokio::test(start_paused = true)]
    async fn work_that_waits_gets_the_slot_once_it_is_free_or_gives_up_in_time() {
        let user = "waits-for-the-slot";
        let soon = || Instant::now() + Duration::from_secs(3600);
        let held = hold(user).unwrap();
        assert!(hold(user).is_err());
        let past = Instant::now();
        assert!(hold_when_free(user, past).await.is_err());
        let (waited, ()) = tokio::join!(hold_when_free(user, soon()), async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            drop(held);
        });
        assert!(running(user).is_some());
        drop(waited.unwrap());
        assert!(running(user).is_none());
    }

    #[test]
    fn requests_are_strict_and_notices_carry_no_caller_text() {
        let (d, r) = parse_request(&json!({ "op": "create", "domainId": "d1", "databases": ["alice_wp"], "notify": "a@example.test" })).unwrap();
        assert_eq!(d.as_deref(), Some("d1"));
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
            json!({ "op": "recover", "id": "../x" }),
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
