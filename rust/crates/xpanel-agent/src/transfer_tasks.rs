//! Server-to-server account transfer host work, one task at a time at the lowest CPU and IO
//! priority, with the outcome kept in a root-only ledger (`tasks.json`).
//!
//! - `package` (source): the account archive (home with mail, and a dump of each MariaDB
//!   database under `.xpanel-backup-data/`), made by the account backup itself, then kept as
//!   `source/<id>/account.tar.gz` with its size and SHA-256 for the source API to sign and stream. The
//!   certificate each site serves goes beside it with its key, as `certificates.json`.
//! - `fetch` (destination): each signed artifact downloaded from the source into
//!   `incoming/<id>/`; a file whose size or SHA-256 is not the signed one is removed.
//! - `restore` (destination): the fetched archive extracted as the new account user (mail
//!   included, the dump folder left out), compared with the archive, then each dump loaded into
//!   its renamed database by a MariaDB user confined to that database. The certificates are
//!   checked against their sites and written under new ids, which the API records and binds.
//!
//! A live transfer packages twice. The first package (`live`) archives the home against an empty
//! GNU tar level file and keeps that file beside the archive; the final one (`live` with `base`,
//! taken while the source account is frozen) archives what changed since, with the names that
//! remain, so its `incremental` restore deletes what the source deleted. Databases are dumped
//! again and replace the copy's tables. `home-changes` counts what the home gained since a time,
//! which a revert of the cutover would drop, and `database-changes` the tables written since.
//!
//! The API orchestrates the desired state; these tasks move and restore the bytes. A task that was
//! queued or running when the agent stopped reads back as interrupted.

use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, file_names};
use xpanel_lifecycle::account_calendars::is_entry;
use xpanel_state::{CertificateSource, StateStore};

use crate::cpanel_import::proof;
use crate::crypto_util::{Sha256, hex_encode};
use crate::error::xpanel_err;
use crate::executor::{HostAction, LinuxHostExecutor};
use crate::ports::{AccountRecord, DatabaseRecord};

pub const DEFAULT_ROOT: &str = "/var/lib/xpanel/transfers";
/// The one artifact of a package: the account archive.
pub const ARCHIVE: &str = "account.tar.gz";
/// The certificates the account's sites serve, each with its key; absent when there are none.
pub const CERTIFICATES: &str = "certificates.json";
/// A live package's GNU tar level file, kept in its root-only folder for the next level.
const LEVEL: &str = "level.snar";
pub const MAX_ARTIFACT_BYTES: u64 = 1024 * 1024 * 1024 * 1024;
/// One certificate chain or key; far above any real one.
const MAX_PEM_BYTES: u64 = 256 * 1024;
const MAX_TASKS: usize = 200;

/// This process: a queued or running task another process recorded did not survive it.
static OWNER: LazyLock<String> = LazyLock::new(|| uuid::Uuid::new_v4().to_string());
/// Serializes the ledger's read-modify-write.
static LEDGER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
/// One task that writes here (restore, package, home changes) runs at a time on this host.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
/// One download runs at a time, beside the writing queue, so the next account copies while
/// the one before it is restored.
static FETCH_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn lane(kind: &str) -> &'static tokio::sync::Mutex<()> {
    if kind == "fetch" {
        &FETCH_SERIAL
    } else {
        &SERIAL
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub id: String,
    pub kind: String,
    pub username: String,
    pub state: String,
    pub created_at: String,
    pub updated_at: String,
    pub owner: String,
    pub result: Value,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    pub name: String,
    pub bytes: u64,
    pub sha256: String,
}

pub fn default_root() -> PathBuf {
    match std::env::var("XPANEL_TRANSFER_DIR") {
        Ok(v) if !v.trim().is_empty() => PathBuf::from(v.trim()),
        _ => PathBuf::from(DEFAULT_ROOT),
    }
}

fn invalid(message: impl Into<String>) -> xpanel_core::XpanelError {
    xpanel_err(ErrorCode::Validation, message)
}

fn io_err(e: std::io::Error) -> xpanel_core::XpanelError {
    xpanel_err(ErrorCode::ServiceUnavailable, e.to_string())
}

pub fn is_artifact_name(name: &str) -> bool {
    matches!(name, ARCHIVE | CERTIFICATES)
}

fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A root-only folder (0700), created with its parents.
fn private_dir(path: &Path) -> Result<()> {
    std::fs::create_dir_all(path).map_err(io_err)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).map_err(io_err)
}

// ---- Ledger -----------------------------------------------------------------------------------

fn ledger_path(root: &Path) -> PathBuf {
    root.join("tasks.json")
}

fn load(root: &Path) -> Result<Vec<Task>> {
    let mut tasks: Vec<Task> =
        crate::state_store::read_json_if_exists(&ledger_path(root))?.unwrap_or_default();
    for t in &mut tasks {
        if matches!(t.state.as_str(), "queued" | "running") && t.owner != *OWNER {
            t.state = "interrupted".to_owned();
            t.error = Some("the agent restarted during this task; nothing more ran".to_owned());
        }
    }
    Ok(tasks)
}

fn save(root: &Path, tasks: &mut Vec<Task>) -> Result<()> {
    private_dir(root)?;
    // A package whose level file the next one follows stays until it is discarded.
    let kept = |t: &Task| t.result["kept"] == true;
    let mut extra = tasks
        .iter()
        .filter(|t| !kept(t))
        .count()
        .saturating_sub(MAX_TASKS);
    tasks.retain(|t| {
        let goes = extra > 0 && !kept(t);
        extra -= usize::from(goes);
        !goes
    });
    crate::state_store::atomic_write_json(&ledger_path(root), tasks, 0o600)
}

async fn update(root: &Path, id: &str, change: impl FnOnce(&mut Task)) -> Result<()> {
    let _guard = LEDGER.lock().await;
    let mut tasks = load(root)?;
    if let Some(t) = tasks.iter_mut().find(|t| t.id == id) {
        change(t);
        t.updated_at = crate::ports::now_iso_utc();
    }
    save(root, &mut tasks)
}

pub async fn get(root: &Path, id: &str) -> Result<Task> {
    let _guard = LEDGER.lock().await;
    load(root)?
        .into_iter()
        .find(|t| t.id == id)
        .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "transfer task not found"))
}

async fn succeeded(root: &Path, id: &str, kind: &str) -> Result<Task> {
    let task = get(root, id).await?;
    if task.kind != kind || task.state != "succeeded" {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("the {kind} task has not succeeded"),
        ));
    }
    Ok(task)
}

/// Records a queued task and runs `work` after every earlier task; returns the queued record.
pub async fn submit<F, Fut>(root: &Path, kind: &str, username: &str, work: F) -> Result<Task>
where
    F: FnOnce(String) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<Value>> + Send + 'static,
{
    let now = crate::ports::now_iso_utc();
    let task = Task {
        id: uuid::Uuid::new_v4().to_string(),
        kind: kind.to_owned(),
        username: username.to_owned(),
        state: "queued".to_owned(),
        created_at: now.clone(),
        updated_at: now,
        owner: OWNER.clone(),
        result: Value::Null,
        error: None,
    };
    {
        let _guard = LEDGER.lock().await;
        let mut tasks = load(root)?;
        tasks.push(task.clone());
        save(root, &mut tasks)?;
    }
    let (root, id, lane) = (root.to_path_buf(), task.id.clone(), lane(kind));
    tokio::spawn(async move {
        let _serial = lane.lock().await;
        let _ = update(&root, &id, |t| t.state = "running".to_owned()).await;
        let outcome = work(id.clone()).await;
        let _ = update(&root, &id, |t| match outcome {
            Ok(result) => {
                t.state = "succeeded".to_owned();
                t.result = result;
            }
            Err(e) => {
                t.state = "failed".to_owned();
                t.error = Some(
                    e.message
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(500)
                        .collect(),
                );
            }
        })
        .await;
    });
    Ok(task)
}

/// Removes a finished task's package or incoming files once the orchestrator no longer needs them.
pub async fn discard(root: &Path, id: &str) -> Result<()> {
    let task = get(root, id).await?;
    if matches!(task.state.as_str(), "queued" | "running") {
        return Err(xpanel_err(ErrorCode::Conflict, "the task is still running"));
    }
    for dir in ["source", "incoming"] {
        match std::fs::remove_dir_all(root.join(dir).join(&task.id)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(io_err(e)),
            _ => {}
        }
    }
    if task.result["kept"] == true {
        update(root, id, |t| t.result["kept"] = json!(false)).await?;
    }
    Ok(())
}

// ---- Certificates ----------------------------------------------------------------------------

/// The certificate each site of the account serves, with its key. One whose files cannot be read
/// is left out: the destination then has none for the site, as before.
fn served_certificates(store: &StateStore, account_id: &str) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    for domain in store.list_domains(Some(account_id))? {
        let Some(id) = &domain.certificate_id else {
            continue;
        };
        let Some(cert) = store.get_certificate(id)? else {
            continue;
        };
        let read = |path: &str| -> Option<String> {
            let mut text = String::new();
            crate::peer_auth::open_nofollow_readonly(Path::new(path))
                .ok()?
                .take(MAX_PEM_BYTES)
                .read_to_string(&mut text)
                .ok()?;
            Some(text)
        };
        let (Some(chain), Some(key)) = (read(&cert.cert_path), read(&cert.key_path)) else {
            continue;
        };
        out.push(json!({
            "domain": domain.name,
            "acme": cert.source == CertificateSource::Acme,
            "fullchainPem": chain,
            "privateKeyPem": key,
        }));
    }
    Ok(out)
}

/// Writes the served certificates into the package and names the file in its artifact list.
fn package_certificates(
    store: &StateStore,
    account_id: &str,
    dir: &Path,
) -> Result<Option<Artifact>> {
    let served = served_certificates(store, account_id)?;
    if served.is_empty() {
        return Ok(None);
    }
    let bytes = serde_json::to_vec(&served).map_err(|e| invalid(e.to_string()))?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dir.join(CERTIFICATES))
        .map_err(io_err)?;
    file.write_all(&bytes).map_err(io_err)?;
    Ok(Some(Artifact {
        name: CERTIFICATES.to_owned(),
        bytes: bytes.len() as u64,
        sha256: crate::crypto_util::sha256_hex(&bytes),
    }))
}

/// Checks each carried certificate against its site here and writes it under a new id; the panel
/// then records and binds them. One the store refuses is named with its reason: the site moves
/// without it.
fn install_certificates(
    store: &StateStore,
    ssl_dir: &Path,
    account_id: &str,
    file: &Path,
) -> Result<(Vec<Value>, Vec<Value>)> {
    let text = std::fs::read_to_string(file).map_err(io_err)?;
    let carried: Vec<Value> = serde_json::from_str(&text)
        .map_err(|_| invalid("the package's certificate list cannot be read"))?;
    let (mut installed, mut left) = (Vec::new(), Vec::new());
    for c in &carried {
        let body = json!({
            "domain": c["domain"],
            "fullchainPem": c["fullchainPem"],
            "privateKeyPem": c["privateKeyPem"],
        });
        match crate::ssl_store::prepare_domain_certificate(store, ssl_dir, account_id, &body, true)
        {
            Ok(ack) => installed.push(json!({
                "domain": c["domain"], "acme": c["acme"] == true, "certificate": ack["certificate"],
            })),
            Err(e) => left.push(json!({ "domain": c["domain"], "reason": e.message })),
        }
    }
    Ok((installed, left))
}

// ---- Source: package --------------------------------------------------------------------------

/// A level file the account's tar can rewrite in place, holding `base`'s level (or nothing, for
/// a level 0).
async fn stage_level(
    executor: &LinuxHostExecutor,
    root: &Path,
    user: &str,
    base: Option<&str>,
) -> Result<PathBuf> {
    let from = match base {
        Some(base) => {
            let task = succeeded(root, base, "package").await?;
            if task.username != user || task.result["level"] != json!(true) {
                return Err(invalid(
                    "the base package is not a live package of this account",
                ));
            }
            Some(root.join("source").join(base).join(LEVEL))
        }
        None => None,
    };
    crate::backups::stage_level(executor, user, from.as_deref()).await
}

/// The account archive of a package, with its size and SHA-256. A `live` package also keeps the
/// level file its archive was made against; `base` names the live package it follows, whose
/// certificates are at the destination already: only another set goes with this one.
#[allow(clippy::too_many_arguments)]
pub async fn package(
    executor: &LinuxHostExecutor,
    store: StateStore,
    root: &Path,
    account: &AccountRecord,
    databases: &[DatabaseRecord],
    id: &str,
    live: bool,
    base: Option<&str>,
) -> Result<Value> {
    let dir = root.join("source").join(id);
    private_dir(&dir)?;
    let level = match live {
        true => Some(stage_level(executor, root, &account.account.username, base).await?),
        false => None,
    };
    let made = async {
        let made = crate::backups::create_account_backup(
            executor,
            &dir,
            account,
            false,
            databases,
            &crate::backups::ArchiveContent {
                level: level.as_ref().map(|l| l.to_string_lossy().into_owned()),
                ..Default::default()
            },
        )
        .await?;
        if let Some(level) = &level {
            crate::backups::keep_level(level, &dir.join(LEVEL))?;
        }
        Ok::<_, xpanel_core::XpanelError>(made)
    }
    .await;
    if let Some(level) = level {
        let _ = executor
            .run_action(&HostAction::RemovePath {
                path: level.to_string_lossy().into_owned(),
            })
            .await;
    }
    let made = made?;
    let made_dir = dir.join(&account.account.username);
    let archive = dir.join(ARCHIVE);
    std::fs::rename(made_dir.join(&made.file), &archive).map_err(io_err)?;
    let _ = std::fs::remove_dir(&made_dir);
    let sha256 = crate::backups::file_sha256(&archive).await?;
    let mut names: Vec<&str> = databases
        .iter()
        .filter(|d| d.account_id == account.account.id && d.trashed_at.is_none())
        .map(|d| d.name.as_str())
        .collect();
    names.sort_unstable();
    let mut artifacts = vec![Artifact {
        name: ARCHIVE.to_owned(),
        bytes: made.bytes,
        sha256,
    }];
    // The destination has those of the base; a renewed one goes with what else changed.
    let had = match base {
        Some(base) => succeeded(root, base, "package").await?.result["certificates"].clone(),
        None => Value::Null,
    };
    let served = package_certificates(&store, &account.account.id, &dir)?;
    let certificates = json!(served.as_ref().map(|a| &a.sha256));
    if certificates == had {
        let _ = std::fs::remove_file(dir.join(CERTIFICATES));
    } else {
        artifacts.extend(served);
    }
    Ok(json!({
        "artifacts": artifacts,
        "certificates": certificates,
        "databases": names,
        "level": live,
    }))
}

/// A packaged artifact for the source API to stream: only a name the package task listed, at
/// its listed size.
pub async fn open_artifact(root: &Path, id: &str, name: &str) -> Result<(std::fs::File, u64)> {
    let task = succeeded(root, id, "package").await?;
    let listed: Vec<Artifact> =
        serde_json::from_value(task.result["artifacts"].clone()).unwrap_or_default();
    let artifact = listed
        .into_iter()
        .find(|a| a.name == name && is_artifact_name(name))
        .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "artifact not found"))?;
    let file = crate::peer_auth::open_nofollow_readonly(&root.join("source").join(id).join(name))?;
    let meta = file.metadata().map_err(io_err)?;
    if !meta.is_file() || meta.len() != artifact.bytes {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "the packaged artifact changed",
        ));
    }
    Ok((file, artifact.bytes))
}

/// Removes the archive of a package its destination holds, and keeps the level file the next
/// package of the account is made against.
pub async fn drop_archive(root: &Path, id: &str) -> Result<()> {
    succeeded(root, id, "package").await?;
    match std::fs::remove_file(root.join("source").join(id).join(ARCHIVE)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(io_err(e)),
        _ => {}
    }
    update(root, id, |t| t.result["kept"] = json!(true)).await
}

// ---- Destination: fetch -----------------------------------------------------------------------

/// The signed artifact list: known names, bounded sizes, lowercase SHA-256, no duplicates.
pub fn parse_artifacts(raw: &Value) -> Result<Vec<Artifact>> {
    let list: Vec<Artifact> =
        serde_json::from_value(raw.clone()).map_err(|_| invalid("invalid artifact list"))?;
    let ok = !list.is_empty()
        && list.len() <= 16
        && list.iter().all(|a| {
            is_artifact_name(&a.name) && a.bytes <= MAX_ARTIFACT_BYTES && is_sha256(&a.sha256)
        })
        && list
            .iter()
            .map(|a| &a.name)
            .collect::<std::collections::BTreeSet<_>>()
            .len()
            == list.len();
    if !ok {
        return Err(invalid("invalid artifact list"));
    }
    Ok(list)
}

/// Reads a downloaded file once: its size and SHA-256 must be exactly the signed ones, or the
/// file is removed.
pub fn verify_artifact(path: &Path, expected: &Artifact) -> Result<()> {
    let check = || -> Result<()> {
        let mut f = crate::peer_auth::open_nofollow_readonly(path)?;
        let mut hash = Sha256::new();
        let mut buf = vec![0u8; 256 * 1024];
        let mut total = 0u64;
        loop {
            let n = f.read(&mut buf).map_err(io_err)?;
            if n == 0 {
                break;
            }
            total += n as u64;
            if total > expected.bytes {
                return Err(xpanel_err(
                    ErrorCode::PreconditionFailed,
                    format!("{} is larger than its signed size", expected.name),
                ));
            }
            hash.update(&buf[..n]);
        }
        if total != expected.bytes || hex_encode(&hash.finalize()) != expected.sha256 {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                format!(
                    "{} does not match its signed size and SHA-256",
                    expected.name
                ),
            ));
        }
        Ok(())
    };
    let outcome = check();
    if outcome.is_err() {
        let _ = std::fs::remove_file(path);
    }
    outcome
}

/// Downloads every signed artifact of source package `package` into `incoming/<id>/`.
/// The bytes a running fetch task has written so far, read from its incoming folder.
pub fn received(root: &Path, id: &str) -> u64 {
    std::fs::read_dir(root.join("incoming").join(id))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .filter(std::fs::Metadata::is_file)
        .map(|m| m.len())
        .sum()
}

pub async fn fetch(
    root: &Path,
    id: &str,
    req: &crate::transfer_source::SourceRequest,
    source_username: &str,
    package: &str,
    artifacts: &[Artifact],
) -> Result<Value> {
    let dir = root.join("incoming").join(id);
    private_dir(&dir)?;
    for a in artifacts {
        let part = dir.join(format!("{}.part", a.name));
        let path = format!(
            "/api/transfers/source/accounts/{source_username}/package/{package}/{}",
            a.name
        );
        crate::transfer_source::download(req, &path, &part.to_string_lossy(), a.bytes).await?;
        verify_artifact(&part, a)?;
        std::fs::rename(&part, dir.join(&a.name)).map_err(io_err)?;
    }
    Ok(json!({
        "artifacts": artifacts,
        "bytes": artifacts.iter().map(|a| a.bytes).sum::<u64>(),
    }))
}

// ---- Destination: restore ---------------------------------------------------------------------

/// The account user extracts the archive into its home: the maildirs included, the dump folder
/// and `etc` (mail settings this server writes from the account's state) left out. An
/// `incremental` archive also removes what the source removed since the level it follows.
pub fn extract_argv(staged: &str, home: &str, incremental: bool) -> Vec<String> {
    let mut argv = extract_base_argv(staged, home);
    if incremental {
        argv.insert(3, "--incremental".to_owned());
    }
    argv
}

/// `argv`, which changes what lies in `home` as its account, with the folders there that are closed
/// to their owner open for as long as it runs: tar cannot replace a file in one, nor add one. Each
/// has its own mode again at the end, however that came.
pub(crate) fn with_open_folders(home: &str, argv: Vec<String>) -> Vec<String> {
    const SCRIPT: &str = r#"
mapfile -d '' -t shut < <(find "$0" -xdev -type d -uid "$EUID" ! -perm -0700 -printf '%m %p\0' -exec chmod u+rwx {} \;)
trap 'for ((i = ${#shut[@]}; i--; )); do
  folder=${shut[i]#* }
  [[ -L $folder || ! -d $folder ]] || chmod "${shut[i]%% *}" "$folder"
done' EXIT
"$@"
"#;
    let mut whole = ["/bin/bash", "-c", SCRIPT, home]
        .map(str::to_owned)
        .to_vec();
    whole.extend(argv);
    whole
}

/// Removes from the first copy what the source removed before it gave the name to a renamed
/// folder, as the account; tar then has a free name to rename to.
async fn clear_replaced(
    executor: &LinuxHostExecutor,
    archive: &Path,
    home: &str,
    user: Option<&str>,
) -> Result<()> {
    let records = crate::backup_restore::read_dumpdirs(executor, archive, ARCHIVE).await?;
    let mut paths = Vec::new();
    for place in &records.replaced {
        let Some(place) = place.strip_prefix("./").filter(|p| !p.is_empty()) else {
            continue;
        };
        // What the restore leaves out stays.
        if matches!(
            place.split('/').next(),
            Some("etc" | crate::backup_restore::BACKUP_DATA_DIR)
        ) {
            continue;
        }
        paths.extend_from_slice(home.as_bytes());
        paths.push(b'/');
        paths.extend_from_slice(file_names::on_disk(place).as_os_str().as_bytes());
        paths.push(0);
    }
    if paths.is_empty() {
        return Ok(());
    }
    let argv = ["/usr/bin/xargs", "-0", "/usr/bin/rm", "-rf", "--"].map(str::to_owned);
    let removed = executor
        .for_account_data()
        .run_command_input(&with_open_folders(home, argv.to_vec()), user, Some(&paths))
        .await?;
    if removed.ok {
        return Ok(());
    }
    Err(xpanel_err(
        ErrorCode::PreconditionFailed,
        "a folder the source replaced could not be removed from the first copy",
    ))
}

fn extract_base_argv(staged: &str, home: &str) -> Vec<String> {
    vec![
        "/usr/bin/tar".to_owned(),
        "--extract".to_owned(),
        "--gzip".to_owned(),
        format!("--file={staged}"),
        format!("--directory={home}"),
        "--no-same-owner".to_owned(),
        "--no-overwrite-dir".to_owned(),
        "--preserve-permissions".to_owned(),
        "--anchored".to_owned(),
        format!("--exclude=./{}", crate::backup_restore::BACKUP_DATA_DIR),
        format!("--exclude={}", crate::backup_restore::BACKUP_DATA_DIR),
        "--exclude=./etc".to_owned(),
        "--exclude=etc".to_owned(),
        // The PHP service here makes this folder as root, maybe before the home arrives.
        format!("--exclude={}", xpanel_os::web::account_probe_target(".")),
        // The sockets of the caches that run here: a source that closed its own lists them as gone.
        format!("--exclude=./{}", crate::account_runtime::CACHE_FOLDER),
    ]
}

/// GNU tar compares the restored home with the archive (content, size, type, links).
pub fn compare_argv(staged: &str, home: &str) -> Vec<String> {
    let mut argv = extract_base_argv(staged, home);
    argv[1] = "--compare".to_owned();
    argv.retain(|a| {
        ![
            "--no-same-owner",
            "--no-overwrite-dir",
            "--preserve-permissions",
        ]
        .contains(&a.as_str())
    });
    argv
}

/// Root reads one database dump out of the root-only archive, for the confined loader.
pub fn dump_reader_argv(archive: &str, engine: &str, source_database: &str) -> Vec<String> {
    vec![
        "/usr/bin/tar".to_owned(),
        "--extract".to_owned(),
        "--to-stdout".to_owned(),
        "--gzip".to_owned(),
        format!("--file={archive}"),
        "--".to_owned(),
        crate::backup_restore::dump_member(engine, source_database),
    ]
}

/// `[{ source, target }]` in names a database can have. Whose a target is comes from the saved
/// state: the restore loads only into a database of its account (`load_into_database`).
pub fn parse_database_map(raw: &Value) -> Result<Vec<(String, String)>> {
    let list = match raw {
        Value::Null => return Ok(Vec::new()),
        Value::Array(a) if a.len() <= 1000 => a,
        _ => return Err(invalid("databases must be a bounded list")),
    };
    list.iter()
        .map(|item| {
            let source = item["source"]
                .as_str()
                .filter(|s| crate::backup_restore::valid_db_name(s));
            let target = item["target"]
                .as_str()
                .and_then(|t| xpanel_os::db::assert_database_name(t).ok());
            match (source, target) {
                (Some(s), Some(t)) => Ok((s.to_owned(), t)),
                _ => Err(invalid("invalid database mapping")),
            }
        })
        .collect()
}

/// The engine of each target of a database map, every one a saved database of `account`. Asked
/// before the restore writes or empties anything: an incremental restore empties its targets.
fn target_engines(
    account: &AccountRecord,
    databases: &[DatabaseRecord],
    map: &[(String, String)],
) -> Result<Vec<&'static str>> {
    map.iter()
        .map(|(_, target)| {
            databases
                .iter()
                .find(|d| {
                    d.name == *target
                        && d.account_id == account.account.id
                        && d.trashed_at.is_none()
                })
                .and_then(|d| crate::backup_restore::dump_engine(&d.engine))
                .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "database not found"))
        })
        .collect()
}

async fn exec(executor: &LinuxHostExecutor, argv: Vec<String>, user: Option<&str>) -> Result<()> {
    executor
        .run_action(&HostAction::Exec {
            argv,
            run_as_user: user.map(str::to_owned),
        })
        .await
}

/// What `tar --compare` found wrong with a restored home. A level archive lists each folder's
/// names at the source, so a folder that also holds files this server wrote differs by design;
/// its files are still compared one by one.
pub fn compare_problems(
    stdout: &str,
    members: &[crate::backup_restore::ArchiveMember],
) -> Vec<String> {
    let folders: Vec<&str> = members
        .iter()
        .filter(|m| !m.regular && m.path.ends_with('/'))
        .map(|m| m.path.trim_end_matches('/'))
        .map(|p| if p.is_empty() { "." } else { p })
        .collect();
    stdout
        .lines()
        .flat_map(crate::cpanel_import::tar_compare_problems)
        .filter(|line| {
            line.strip_suffix(": Contents differ").is_none_or(|name| {
                let name = crate::cpanel_import::tar_unquote(name);
                !folders.contains(&&*file_names::text(name.as_bytes()))
            })
        })
        .take(20)
        .collect()
}

/// The member a `tar --compare` line names as differing in mode.
pub fn mode_differs(line: &str) -> Option<&str> {
    line.trim().strip_suffix(": Mode differs")
}

/// The folders, of those `named`, that this server made before the restore and the archive
/// gives another mode: a document root or the folder of an FTP login exists when tar extracts,
/// and `--no-overwrite-dir` leaves it as made. The home and the folders this server keeps at its
/// own mode stay out.
pub fn folders_to_settle(home: &Path, named: &[String]) -> String {
    const OWN: [&str; 5] = ["", "public_html", "tmp", "logs", "mail"];
    named
        .iter()
        .filter(|n| {
            let rel = n.strip_prefix("./").unwrap_or(n).trim_end_matches('/');
            let rel = if rel == "." { "" } else { rel };
            // Metadata only, without following a link: the tree is the tenant's.
            !OWN.contains(&rel)
                && std::fs::symlink_metadata(home.join(crate::cpanel_import::tar_unquote(rel)))
                    .is_ok_and(|m| m.file_type().is_dir())
        })
        .map(|n| format!("{n}\n"))
        .collect()
}

/// Gives the folders `list` names (one tar member a line, as `--compare` wrote it) the mode and
/// time the archive holds, and nothing below them.
pub async fn settle_folders(
    executor: &LinuxHostExecutor,
    staged: &str,
    home: &str,
    user: &str,
    list: &str,
) -> Result<()> {
    if list.is_empty() {
        return Ok(());
    }
    let done = executor
        .run_command_input(
            &settle_argv(staged, home),
            Some(user),
            Some(list.as_bytes()),
        )
        .await?;
    if !done.ok {
        let said: String = done
            .stderr
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(200)
            .collect();
        return Err(xpanel_err(
            ErrorCode::ConfigTestFailed,
            format!("the restored folders could not take their archived modes: {said}"),
        ));
    }
    Ok(())
}

/// tar, reading the members to settle from its input: each one alone, as the archive holds it.
fn settle_argv(staged: &str, home: &str) -> Vec<String> {
    [
        "/usr/bin/tar",
        "--extract",
        "--gzip",
        &format!("--file={staged}"),
        &format!("--directory={home}"),
        "--no-same-owner",
        "--overwrite-dir",
        "--preserve-permissions",
        "--no-recursion",
        "--files-from=-",
    ]
    .map(str::to_owned)
    .to_vec()
}

/// The statements that empty database `db` of what `listing` names (one `name<TAB>type` line
/// each), so a reloaded dump leaves nothing the source dropped.
pub fn empty_database_sql(db: &str, listing: &str) -> Result<String> {
    let mut sql = vec!["SET FOREIGN_KEY_CHECKS=0;".to_owned()];
    for line in listing.lines().filter(|l| !l.is_empty()) {
        let (name, kind) = line
            .split_once('\t')
            .ok_or_else(|| xpanel_err(ErrorCode::Validation, "the table listing is unreadable"))?;
        let target = format!(
            "{}.{}",
            xpanel_os::db::quote_ident(db)?,
            xpanel_os::db::quote_ident(name)?
        );
        let kind = match kind {
            "VIEW" | "PROCEDURE" | "FUNCTION" | "EVENT" => kind,
            _ => "TABLE",
        };
        sql.push(format!("DROP {kind} IF EXISTS {target};"));
    }
    Ok(sql.join("\n"))
}

async fn empty_database(executor: &LinuxHostExecutor, db: &str) -> Result<()> {
    let listing = executor
        .run_mariadb(&format!(
            "SELECT TABLE_NAME, TABLE_TYPE FROM information_schema.TABLES WHERE TABLE_SCHEMA = {db}\n\
             UNION ALL SELECT ROUTINE_NAME, ROUTINE_TYPE FROM information_schema.ROUTINES \
             WHERE ROUTINE_SCHEMA = {db} AND ROUTINE_TYPE IN ('PROCEDURE', 'FUNCTION')\n\
             UNION ALL SELECT EVENT_NAME, 'EVENT' FROM information_schema.EVENTS WHERE EVENT_SCHEMA = {db};",
            db = xpanel_os::db::quote_string(db)?
        ))
        .await?;
    executor
        .run_mariadb(&empty_database_sql(db, &listing)?)
        .await?;
    Ok(())
}

/// Restores fetched archive `fetch_id` into `account`, then removes the fetched files. An
/// `incremental` archive (a live transfer's final sync) is applied over the first copy and its
/// databases replace the copy's.
#[allow(clippy::too_many_arguments)]
pub async fn restore(
    executor: &LinuxHostExecutor,
    store: StateStore,
    root: &Path,
    account: &AccountRecord,
    databases: &[DatabaseRecord],
    fetch_id: &str,
    map: &[(String, String)],
    incremental: bool,
) -> Result<Value> {
    crate::backups::assert_backup_account_target(account)?;
    let engines = target_engines(account, databases, map)?;
    let fetched = succeeded(root, fetch_id, "fetch").await?;
    if fetched.username != account.account.username {
        return Err(invalid("the fetched package belongs to another account"));
    }
    let listed: Vec<Artifact> =
        serde_json::from_value(fetched.result["artifacts"].clone()).unwrap_or_default();
    let Some(signed) = listed.iter().find(|a| a.name == ARCHIVE) else {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "the transfer package has no account archive",
        ));
    };
    let dir = root.join("incoming").join(fetch_id);
    let archive = dir.join(ARCHIVE);
    // The bytes are checked again: nothing but this task wrote them, but they are about to load.
    verify_artifact(&archive, signed)?;
    let members = crate::backup_restore::list_members(executor, &archive, ARCHIVE).await?;
    let archived = crate::backup_restore::archived_databases(&members);
    for ((source, _), wanted) in map.iter().zip(&engines) {
        if !archived
            .iter()
            .any(|(engine, name, _)| engine == wanted && name == source)
        {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("the archive holds no dump of {source}"),
            ));
        }
    }
    let acc = &account.account;
    let user = acc.username.as_str();
    let stage_dir = PathBuf::from(crate::backups::RESTORE_STAGING_DIR).join(user);
    let staged = stage_dir
        .join(format!("{}.tar.gz", uuid::Uuid::new_v4()))
        .to_string_lossy()
        .into_owned();
    executor
        .run_action(&HostAction::EnsureDir {
            path: crate::backups::RESTORE_STAGING_DIR.to_owned(),
            mode: 0o711,
            owner: "root".to_owned(),
            group: "root".to_owned(),
        })
        .await?;
    executor
        .run_action(&HostAction::EnsureDir {
            path: stage_dir.to_string_lossy().into_owned(),
            mode: 0o710,
            owner: "root".to_owned(),
            group: user.to_owned(),
        })
        .await?;
    let archive_s = archive.to_string_lossy().into_owned();
    let home = async {
        exec(
            executor,
            vec![
                "/usr/bin/cp".into(),
                "--".into(),
                archive_s.clone(),
                staged.clone(),
            ],
            None,
        )
        .await?;
        exec(
            executor,
            vec![
                "/bin/chown".into(),
                format!("root:{user}"),
                "--".into(),
                staged.clone(),
            ],
            None,
        )
        .await?;
        exec(
            executor,
            vec![
                "/bin/chmod".into(),
                "0640".into(),
                "--".into(),
                staged.clone(),
            ],
            None,
        )
        .await?;
        if incremental {
            clear_replaced(executor, &archive, &acc.home, Some(user)).await?;
        }
        exec(
            executor,
            with_open_folders(&acc.home, extract_argv(&staged, &acc.home, incremental)),
            Some(user),
        )
        .await?;
        // A final archive covers only the changed members. Compare those too, before
        // releasing the archive, without claiming that the whole home was read again.
        // tar names every file whose owner is not the archive's: only the lines that tell of
        // another file are kept.
        let (mut named, mut differing, mut modes) = (false, String::new(), Vec::new());
        let compared = executor
            .run_command_lines_as(&compare_argv(&staged, &acc.home), Some(user), &mut |line| {
                named |= !line.trim().is_empty();
                if !crate::cpanel_import::tar_compare_problems(line).is_empty() {
                    differing.push_str(line);
                    differing.push('\n');
                }
                if let Some(member) = mode_differs(line).filter(|_| modes.len() < 10_000) {
                    modes.push(member.to_owned());
                }
            })
            .await?;
        let refusal = crate::cpanel_import::tar_compare_refusal(&compared, Path::new(&acc.home))
            .or_else(|| {
                let said = compared.stderr.trim().lines().next()?;
                (compared.code < 2).then(|| said.chars().take(200).collect())
            })
            .or_else(|| {
                (compared.code == 1 && !named)
                    .then(|| "tar found differences and named none".to_owned())
            });
        if let Some(reason) = refusal {
            return Err(xpanel_err(
                ErrorCode::ConfigTestFailed,
                format!("the restored home could not be compared with the archive: {reason}"),
            ));
        }
        let problems = compare_problems(&differing, &members);
        if !problems.is_empty() {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                format!(
                    "the restored home differs from the archive: {}",
                    problems.join("; ").chars().take(300).collect::<String>()
                ),
            ));
        }
        let settle = folders_to_settle(Path::new(&acc.home), &modes);
        settle_folders(executor, &staged, &acc.home, user, &settle).await?;
        crate::selinux::relabel_home(executor, &acc.username, &acc.home).await;
        Ok(())
    }
    .await;
    let _ = executor
        .run_action(&HostAction::RemovePath { path: staged })
        .await;
    home?;
    let dumps = map.iter().zip(&engines);
    let dumps =
        dumps.map(|((source, _), engine)| crate::backup_restore::dump_member(engine, source));
    let dumps = proof::read_archived_dumps(&archive, dumps.collect()).await?;
    let (mut loaded, mut database_checks) = (Vec::new(), Vec::new());
    for ((source, target), engine) in map.iter().zip(engines) {
        let reader = dump_reader_argv(&archive_s, engine, source);
        if engine == "postgresql" {
            // This load replaces what the database holds.
            crate::postgres::load_into_database(executor, account, databases, target, &reader)
                .await?;
        } else {
            if incremental {
                empty_database(executor, target).await?;
            }
            crate::mariadb_ops::load_into_database(
                executor, account, databases, source, target, &reader, None,
            )
            .await?;
        }
        let dump = dumps
            .get(&crate::backup_restore::dump_member(engine, source))
            .ok_or_else(|| {
                xpanel_err(
                    ErrorCode::PreconditionFailed,
                    format!("the archive holds no dump of {source}"),
                )
            })?;
        database_checks.push(proof::database(executor, account, engine, dump, target).await);
        loaded.push(json!({ "name": target }));
    }
    let mailboxes: Vec<String> = store
        .list_service_users(Some(&acc.id))?
        .into_iter()
        .filter(|user| user.services.email)
        .map(|user| user.login)
        .collect();
    let mailbox_checks = proof::mailboxes(executor, account, &mailboxes).await?;
    let (certificates, certificates_left) = match listed.iter().find(|a| a.name == CERTIFICATES) {
        Some(signed) => {
            let file = dir.join(CERTIFICATES);
            verify_artifact(&file, signed)?;
            let account_id = acc.id.clone();
            tokio::task::spawn_blocking(move || {
                let ssl_dir = Path::new(xpanel_os::web::XP_SSL_DIR);
                install_certificates(&store, ssl_dir, &account_id, &file)
            })
            .await
            .map_err(|_| {
                xpanel_err(
                    ErrorCode::ServiceUnavailable,
                    "the certificate check stopped",
                )
            })??
        }
        None => Default::default(),
    };
    std::fs::remove_dir_all(&dir).map_err(io_err)?;
    Ok(json!({
        "home": { "bytes": signed.bytes, "compared": true, "incremental": incremental },
        "databases": loaded,
        "databaseChecks": database_checks,
        "mailboxChecks": mailbox_checks,
        "certificates": certificates,
        "certificatesLeft": certificates_left,
    }))
}

// ---- Destination: what a revert would drop ---------------------------------------------------

/// Folders of the home that do not count as written content: logs, temporary files, caches and the
/// panel's own mount point.
pub(crate) const NOT_CONTENT: [&str; 5] = [
    "logs",
    "tmp",
    ".cache",
    ".trash",
    xpanel_os::web::ACCOUNT_PROBE_FOLDER,
];

/// `find` as the account: every regular file of the home modified after `since` (seconds since
/// the epoch), relative to the home, leaving out logs, temporary files, caches and what Podman
/// builds again.
pub fn home_changes_argv(home: &str, since: u64) -> Vec<String> {
    let mut argv: Vec<String> = [
        "/usr/bin/nice",
        "-n",
        "19",
        "/usr/bin/ionice",
        "-c3",
        "/usr/bin/find",
        home,
        "-xdev",
        "(",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    let left_out = NOT_CONTENT.iter().map(|dir| format!("{home}/{dir}"));
    for (i, path) in left_out
        .chain(crate::container_data::rebuilt(home))
        .enumerate()
    {
        if i > 0 {
            argv.push("-o".to_owned());
        }
        argv.extend(["-path".to_owned(), path]);
    }
    argv.extend(
        [
            ")",
            "-prune",
            "-o",
            "-type",
            "f",
            "-newermt",
            &format!("@{since}"),
            "-printf",
            "%P\\n",
        ]
        .map(str::to_owned),
    );
    argv
}

/// Counts what `find` listed: messages per mailbox (`mail/<domain>/<local>/...`, Dovecot's own
/// index and size files and maildir `tmp` left out) and every other file but what the calendar server
/// keeps for itself, which a phone that only reads its calendar changes too.
pub fn count_home_changes(listing: &str) -> Value {
    let mut mail: std::collections::BTreeMap<String, u64> = std::collections::BTreeMap::new();
    let mut files = 0u64;
    for path in listing.lines().filter(|l| !l.is_empty()) {
        let parts: Vec<&str> = path.split('/').collect();
        let name = parts.last().copied().unwrap_or_default();
        if parts.first() == Some(&".caldav") && !parts[1..].iter().all(|name| is_entry(name)) {
            continue;
        }
        if parts.first() == Some(&"mail") {
            let in_store = parts.len() >= 5 && matches!(parts[parts.len() - 2], "cur" | "new");
            if name.starts_with("dovecot") || name == "maildirsize" || parts.contains(&"tmp") {
                continue;
            }
            if in_store {
                *mail
                    .entry(format!("{}@{}", parts[2], parts[1]))
                    .or_default() += 1;
                continue;
            }
        }
        files += 1;
    }
    json!({
        "files": files,
        "mail": mail.into_iter().map(|(mailbox, messages)| json!({ "mailbox": mailbox, "messages": messages })).collect::<Vec<_>>(),
    })
}

/// What the home of `account` gained since `since`, read as the account.
pub async fn home_changes(
    executor: &LinuxHostExecutor,
    account: &AccountRecord,
    since: u64,
) -> Result<Value> {
    let argv = home_changes_argv(&account.account.home, since);
    let (argv, user) = crate::container_data::as_account(account, argv, executor.timeout)?;
    let out = executor.run_command_as(&argv, user).await?;
    if !out.ok {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "the home could not be read in full",
        ));
    }
    Ok(count_home_changes(&out.stdout))
}

/// How many tables of the account's MariaDB `databases` were written since `since`, and `at`, the
/// time up to which that is so: every write until then is in the file of its table.
pub async fn database_changes(
    executor: &LinuxHostExecutor,
    databases: &[DatabaseRecord],
    since: u64,
) -> Result<Value> {
    let names: Vec<String> = databases
        .iter()
        .filter(|db| crate::backup_restore::dump_engine(&db.engine) == Some("mariadb"))
        .map(|db| db.name.clone())
        .collect();
    let tables = crate::table_files::written_since(executor, &names, since).await?;
    let at = time::OffsetDateTime::now_utc().unix_timestamp();
    Ok(json!({ "tables": tables.len(), "at": at }))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_fetch_counts_the_bytes_written_into_its_folder() {
        let root = std::env::temp_dir().join(format!("xpanel-received-{}", uuid::Uuid::new_v4()));
        assert_eq!(super::received(&root, "t1"), 0);
        let dir = root.join("incoming/t1");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("account.tar.gz.part"), [0u8; 300]).unwrap();
        std::fs::write(dir.join("done.bin"), [0u8; 20]).unwrap();
        assert_eq!(super::received(&root, "t1"), 320);
        std::fs::remove_dir_all(&root).unwrap();
    }

    use super::*;

    #[tokio::test]
    async fn a_package_the_destination_holds_loses_its_archive_and_keeps_its_level() {
        let root = crate::test_dir::TestDir::new("xpanel-package-kept");
        let task = |id: &str, state: &str| Task {
            id: id.to_owned(),
            kind: "package".to_owned(),
            username: "alice".to_owned(),
            state: state.to_owned(),
            created_at: String::new(),
            updated_at: String::new(),
            owner: String::new(),
            result: json!({ "level": true }),
            error: None,
        };
        let mut tasks = vec![task("kept", "succeeded"), task("failed", "failed")];
        save(&root, &mut tasks).unwrap();
        let dir = root.join("source/kept");
        std::fs::create_dir_all(&dir).unwrap();
        for name in [ARCHIVE, LEVEL] {
            std::fs::write(dir.join(name), name).unwrap();
        }
        assert!(drop_archive(&root, "failed").await.is_err());
        for _ in 0..2 {
            drop_archive(&root, "kept").await.unwrap();
            assert!(!dir.join(ARCHIVE).exists() && dir.join(LEVEL).exists());
        }
        // It outlives the tasks that came after it.
        let mut tasks = load(&root).unwrap();
        tasks.extend((0..=MAX_TASKS).map(|n| task(&n.to_string(), "succeeded")));
        save(&root, &mut tasks).unwrap();
        assert_eq!(tasks[0].id, "kept");
        assert_eq!(tasks.len(), MAX_TASKS + 1);
    }

    #[test]
    fn folders_this_server_made_take_the_mode_the_archive_holds() {
        use std::os::unix::fs::PermissionsExt;
        use std::process::{Command, Stdio};
        let dir = std::env::temp_dir().join(format!("xpanel-settle-{}", uuid::Uuid::new_v4()));
        let (src, home) = (dir.join("src"), dir.join("home"));
        let mode =
            |p: &Path, m| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        let mode_of = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o7777;
        for d in [
            "httpdocs/media/inner",
            "public_html",
            "ünï cod",
            ".xpanel-probe",
        ] {
            std::fs::create_dir_all(src.join(d)).unwrap();
        }
        std::fs::write(src.join("httpdocs/media/a.txt"), "x").unwrap();
        for (d, m) in [
            ("httpdocs", 0o750),
            ("httpdocs/media", 0o755),
            ("httpdocs/media/inner", 0o700),
            ("public_html", 0o755),
            ("ünï cod", 0o755),
        ] {
            mode(&src.join(d), m);
        }
        let staged = dir.join("home.tar.gz");
        assert!(
            Command::new("/usr/bin/tar")
                .args(["-czf"])
                .arg(&staged)
                .arg("-C")
                .arg(&src)
                .arg(".")
                .status()
                .unwrap()
                .success()
        );
        // This server made these before the restore, at its own mode.
        for d in ["httpdocs/media", "public_html", "ünï cod"] {
            std::fs::create_dir_all(home.join(d)).unwrap();
            mode(&home.join(d), 0o750);
        }
        mode(&home.join("httpdocs"), 0o750);
        let (staged_s, home_s) = (
            staged.to_string_lossy().into_owned(),
            home.to_string_lossy().into_owned(),
        );
        assert!(
            Command::new("/usr/bin/tar")
                .args(&extract_argv(&staged_s, &home_s, false)[1..])
                .status()
                .unwrap()
                .success()
        );
        // The folder the PHP service makes as root is this server's own.
        assert!(!home.join(".xpanel-probe").exists());
        let out = Command::new("/usr/bin/tar")
            .args(&compare_argv(&staged_s, &home_s)[1..])
            .env("LC_ALL", "C")
            .output()
            .unwrap();
        let named: Vec<String> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(mode_differs)
            .map(str::to_owned)
            .collect();
        assert_eq!(named.len(), 3, "{named:?}");
        let list = folders_to_settle(&home, &named);
        assert!(!list.contains("public_html"), "{list}");
        let mut tar = Command::new("/usr/bin/tar")
            .args(&settle_argv(&staged_s, &home_s)[1..])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        std::io::Write::write_all(tar.stdin.as_mut().unwrap(), list.as_bytes()).unwrap();
        assert!(tar.wait().unwrap().success());
        assert_eq!(mode_of(&home.join("httpdocs/media")), 0o755);
        assert_eq!(mode_of(&home.join("ünï cod")), 0o755);
        assert_eq!(mode_of(&home.join("httpdocs/media/inner")), 0o700);
        // The folder this server keeps at its own mode stays at it.
        assert_eq!(mode_of(&home.join("public_html")), 0o750);
        assert_eq!(
            std::fs::read_to_string(home.join("httpdocs/media/a.txt")).unwrap(),
            "x"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_site_takes_its_certificate_along_and_a_refused_one_is_named() {
        let (dir, store, acc) = crate::dynamic_dns::tests::account_store();
        let site = store.list_domains(Some(&acc.id)).unwrap().remove(0);
        let made = |name: &str| {
            let (leaf, ca, key) = crate::ssl_store::tests::issued_chain(&dir, "Root", name);
            (format!("{leaf}{ca}"), key)
        };
        assert!(
            package_certificates(&store, &acc.id, &dir)
                .unwrap()
                .is_none()
        );

        let (chain, key) = made(&site.name);
        let (cert_path, key_path) = (dir.join("chain.pem"), dir.join("key.pem"));
        std::fs::write(&cert_path, &chain).unwrap();
        std::fs::write(&key_path, &key).unwrap();
        let opts = xpanel_state::MutationOptions::default();
        let cert = store
            .upsert_certificate(
                &serde_json::from_value(json!({
                    "accountId": acc.id, "names": [site.name], "source": "acme",
                    "challenge": "http-01", "notBefore": null,
                    "notAfter": "2027-01-01T00:00:00.000Z", "autoRenew": true,
                    "certPath": cert_path, "keyPath": key_path, "chainPath": null,
                    "fingerprintSha256": null,
                }))
                .unwrap(),
                &opts,
            )
            .unwrap();
        let patch = xpanel_state::DomainPatch {
            certificate_id: Some(Some(cert.id.clone())),
            ..Default::default()
        };
        store.update_domain(&site.id, &patch, &opts).unwrap();

        let packed = package_certificates(&store, &acc.id, &dir)
            .unwrap()
            .unwrap();
        let file = dir.join(CERTIFICATES);
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        verify_artifact(&file, &packed).unwrap();
        let mut carried: Vec<Value> =
            serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        let (other, other_key) = made("other.example.com");
        carried.push(json!({ "domain": site.name, "acme": false,
                             "fullchainPem": other, "privateKeyPem": other_key }));
        std::fs::write(&file, json!(carried).to_string()).unwrap();

        let ssl_dir = dir.join("ssl");
        let (installed, left) = install_certificates(&store, &ssl_dir, &acc.id, &file).unwrap();
        assert_eq!((installed.len(), left.len()), (1, 1), "{left:?}");
        assert_eq!(installed[0]["acme"], true);
        assert!(!json!([installed, left]).to_string().contains("PRIVATE KEY"));
        let id = installed[0]["certificate"]["id"].as_str().unwrap();
        assert_ne!(id, cert.id);
        let served = std::fs::read_to_string(ssl_dir.join(id).join("fullchain.pem")).unwrap();
        assert_eq!(served.trim(), chain.trim());
    }

    fn artifact(data: &[u8]) -> Artifact {
        Artifact {
            name: ARCHIVE.to_owned(),
            bytes: data.len() as u64,
            sha256: crate::crypto_util::sha256_hex(data),
        }
    }

    #[test]
    fn a_download_is_kept_only_at_its_signed_size_and_digest() {
        let dir = crate::test_dir::TestDir::new("xpanel-artifact");
        let path = dir.join("account.tar.gz.part");
        let data = b"archive bytes".to_vec();
        std::fs::write(&path, &data).unwrap();
        verify_artifact(&path, &artifact(&data)).unwrap();
        assert!(path.exists());

        let mut other = artifact(&data);
        other.sha256 = "0".repeat(64);
        let err = verify_artifact(&path, &other).unwrap_err();
        assert!(err.message.contains("SHA-256"), "{}", err.message);
        assert!(!path.exists(), "a refused download is removed");

        std::fs::write(&path, &data).unwrap();
        let mut short = artifact(&data);
        short.bytes -= 1;
        let err = verify_artifact(&path, &short).unwrap_err();
        assert!(
            err.message.contains("larger than its signed size"),
            "{}",
            err.message
        );
        assert!(!path.exists());

        std::fs::write(&path, &data).unwrap();
        let mut long = artifact(&data);
        long.bytes += 1;
        assert!(verify_artifact(&path, &long).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn artifact_lists_are_bounded_and_named() {
        let good = json!([{ "name": ARCHIVE, "bytes": 3, "sha256": "a".repeat(64) }]);
        assert_eq!(parse_artifacts(&good).unwrap().len(), 1);
        for bad in [
            json!([]),
            json!([{ "name": "../x", "bytes": 3, "sha256": "a".repeat(64) }]),
            json!([{ "name": ARCHIVE, "bytes": MAX_ARTIFACT_BYTES + 1, "sha256": "a".repeat(64) }]),
            json!([{ "name": ARCHIVE, "bytes": 3, "sha256": "A".repeat(64) }]),
            json!([{ "name": ARCHIVE, "bytes": 3, "sha256": "a".repeat(64) }, { "name": ARCHIVE, "bytes": 3, "sha256": "a".repeat(64) }]),
            json!([{ "name": ARCHIVE, "bytes": 3, "sha256": "a".repeat(64), "extra": 1 }]),
        ] {
            assert!(parse_artifacts(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_home_is_extracted_and_compared_as_the_account_without_the_dumps() {
        let argv = extract_argv(
            "/var/lib/xpanel-account-restores/carol2/x.tar.gz",
            "/home/carol2",
            false,
        );
        assert_eq!(
            argv,
            [
                "/usr/bin/tar",
                "--extract",
                "--gzip",
                "--file=/var/lib/xpanel-account-restores/carol2/x.tar.gz",
                "--directory=/home/carol2",
                "--no-same-owner",
                "--no-overwrite-dir",
                "--preserve-permissions",
                "--anchored",
                "--exclude=./.xpanel-backup-data",
                "--exclude=.xpanel-backup-data",
                "--exclude=./etc",
                "--exclude=etc",
                "--exclude=./.xpanel-probe",
                "--exclude=./.xpanel-cache",
            ]
        );
        assert!(!argv.iter().any(|a| a.contains("mail")), "mail is restored");
        let compare = compare_argv("/s.tar.gz", "/home/carol2");
        assert_eq!(compare[1], "--compare");
        assert!(compare.contains(&"--exclude=./.xpanel-backup-data".to_owned()));
        assert!(!compare.contains(&"--no-same-owner".to_owned()));
        assert!(!compare.contains(&"--preserve-permissions".to_owned()));
        assert_eq!(
            dump_reader_argv(
                "/var/lib/xpanel/transfers/incoming/i/account.tar.gz",
                "mariadb",
                "carol_shop"
            ),
            [
                "/usr/bin/tar",
                "--extract",
                "--to-stdout",
                "--gzip",
                "--file=/var/lib/xpanel/transfers/incoming/i/account.tar.gz",
                "--",
                ".xpanel-backup-data/databases/mariadb/carol_shop.sql",
            ]
        );
    }

    #[test]
    fn a_final_sync_extracts_incrementally_and_reports_only_real_differences() {
        let argv = extract_argv("/s.tar.gz", "/home/carol2", true);
        assert_eq!(
            &argv[..4],
            ["/usr/bin/tar", "--extract", "--gzip", "--incremental"]
        );
        assert!(argv.contains(&"--exclude=./etc".to_owned()));
        let members = [
            ("./", false),
            ("./public_html/", false),
            (&file_names::text(b"./\xe3\xe1\xdd\t/"), false),
            ("./public_html/index.php", true),
        ]
        .map(|(path, regular)| crate::backup_restore::ArchiveMember {
            path: path.to_owned(),
            bytes: 0,
            regular,
            link: None,
        });
        // A directory that holds files the archive does not list is not a difference.
        let out = ".: Contents differ\n./\\343\\341\\335\\t: Contents differ\n".repeat(12)
            + "./public_html/index.php: Contents differ\n";
        assert_eq!(
            compare_problems(&out, &members),
            ["./public_html/index.php: Contents differ"]
        );
    }

    /// The real tar over a first copy, with the renames a site owner makes.
    #[tokio::test]
    async fn a_final_sync_renames_a_folder_to_the_name_of_a_removed_one() {
        let dir = crate::test_dir::TestDir::new("xpanel-renamed");
        let sh = |script: &str| {
            let out = std::process::Command::new("/bin/bash")
                .args(["-ec", script])
                .current_dir(&dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
        };
        sh(
            "mkdir -p src/{new,old,'ملف قديم',next,left,right,etc,shut,.xpanel-cache} src/top/{sub,gone} home
            mkdir src/$'\\xe3\\xe1\\xdd\\t' src/third; echo 5 >src/$'\\xe3\\xe1\\xdd\\t'/k; echo 6 >src/third/l
            echo 9 >src/shut/i; chmod 555 src/shut
            echo 1 >src/new/a; echo 2 >src/old/b; echo 3 >'src/ملف قديم/c'; echo 4 >src/next/d
            echo 5 >src/left/e; echo 6 >src/right/f; echo 7 >src/top/sub/g; echo 8 >src/top/gone/h
            tar -czf first.tar.gz --listed-incremental=level -C src .
            tar -xpzf first.tar.gz --incremental -C home
            echo here >home/.xpanel-cache/redis.sock
            cd src; echo gone >.xpanel-cache/redis.sock; rm .xpanel-cache/redis.sock; rm -r old 'ملف قديم'; mv new old; mv next 'ملف قديم'
            rm -r $'\\xe3\\xe1\\xdd\\t'; mv third $'\\xe3\\xe1\\xdd\\t'
            mv left x; mv right left; mv x right
            mv top moved; rm -r moved/gone; mv moved/sub moved/gone
            chmod 755 shut; echo nine >shut/i; echo 10 >shut/j; chmod 555 shut
            cd ..; tar -czf account.tar.gz --listed-incremental=level -C src . 2>/dev/null",
        );
        let (archive, home) = (dir.join("account.tar.gz"), dir.join("home"));
        let (archive_s, home_s) = (archive.to_string_lossy(), home.to_string_lossy());
        let executor = LinuxHostExecutor::default();
        clear_replaced(&executor, &archive, &home_s, None)
            .await
            .unwrap();
        // A folder that only changed its place is never removed first.
        assert!(home.join("left/e").exists() && home.join("top/sub/g").exists());
        let out = executor
            .run_command(&with_open_folders(
                &home_s,
                extract_argv(&archive_s, &home_s, true),
            ))
            .await
            .unwrap();
        assert!(out.ok, "{}", out.stderr);
        // A folder closed to its owner has what changed in it, and is closed again.
        // What the caches of this server left in their folder stays.
        sh(
            "rm home/.xpanel-cache/redis.sock; diff -r src home; [ \"$(stat -c %a home/shut)\" = 555 ]; chmod u+w {src,home}/shut",
        );
    }

    #[test]
    fn a_final_sync_empties_each_database_before_it_loads_again() {
        assert_eq!(
            empty_database_sql(
                "carol2_shop",
                "orders\tBASE TABLE\nlatest\tVIEW\ntotal\tPROCEDURE\ntwice\tFUNCTION\ntidy\tEVENT\n"
            )
            .unwrap(),
            "SET FOREIGN_KEY_CHECKS=0;\nDROP TABLE IF EXISTS `carol2_shop`.`orders`;\nDROP VIEW IF EXISTS `carol2_shop`.`latest`;\nDROP PROCEDURE IF EXISTS `carol2_shop`.`total`;\nDROP FUNCTION IF EXISTS `carol2_shop`.`twice`;\nDROP EVENT IF EXISTS `carol2_shop`.`tidy`;"
        );
        assert!(empty_database_sql("carol2_shop", "orders\n").is_err());
    }

    #[test]
    fn what_a_revert_drops_is_counted_per_mailbox_and_file() {
        let argv = home_changes_argv("/home/carol2", 1_797_000_000);
        assert_eq!(
            &argv[..7],
            [
                "/usr/bin/nice",
                "-n",
                "19",
                "/usr/bin/ionice",
                "-c3",
                "/usr/bin/find",
                "/home/carol2"
            ]
        );
        assert!(argv.contains(&"@1797000000".to_owned()));
        assert!(argv.contains(&"/home/carol2/logs".to_owned()));
        let listing = "mail/carol.example.org/info/cur/1.M1\nmail/carol.example.org/info/new/2.M2\nmail/carol.example.org/info/dovecot.index\nmail/carol.example.org/info/tmp/3\nmail/carol.example.org/info/maildirsize\npublic_html/upload.jpg\n.caldav/.Radicale.lock\n.caldav/collection-root/u1/calendar/a.ics\n.caldav/collection-root/u1/calendar/.Radicale.cache/item/a.ics\n.caldav/collection-root/u1/calendar/.Radicale.props\n";
        assert_eq!(
            count_home_changes(listing),
            json!({ "files": 2, "mail": [{ "mailbox": "info@carol.example.org", "messages": 2 }] })
        );
    }

    #[test]
    fn a_restore_takes_only_targets_its_account_s_state_holds() {
        let account = crate::account_software::tests::account();
        let db = |account: &str, name: &str, engine: &str, trashed: bool| DatabaseRecord {
            id: name.to_owned(),
            account_id: account.to_owned(),
            name: name.to_owned(),
            engine: engine.to_owned(),
            trashed_at: trashed.then(|| "2026-01-01T00:00:00Z".to_owned()),
            snapshot_schedule: None,
        };
        let saved = [
            db("acc-1", "alice_shop", "mariadb", false),
            db("acc-1", "wordpress", "", false),
            db("acc-1", "alice_old", "mariadb", true),
            db("acc-1", "alice_pg", "postgresql", false),
            db("acc-2", "bob_shop", "mariadb", false),
        ];
        let map = |targets: &[&str]| -> Vec<(String, String)> {
            targets
                .iter()
                .map(|t| ("src".to_owned(), (*t).to_owned()))
                .collect()
        };
        assert_eq!(
            target_engines(
                &account,
                &saved,
                &map(&["alice_shop", "wordpress", "alice_pg"])
            )
            .unwrap(),
            ["mariadb", "mariadb", "postgresql"]
        );
        assert!(target_engines(&account, &saved, &[]).unwrap().is_empty());
        for other in ["bob_shop", "alice_old", "alice_unsaved", "mysql"] {
            assert!(
                target_engines(&account, &saved, &map(&["alice_shop", other])).is_err(),
                "{other}"
            );
        }
    }

    #[test]
    fn a_database_map_holds_names_a_database_can_have() {
        let map = parse_database_map(&json!([
            { "source": "carol_shop", "target": "carol2_shop" },
            { "source": "wordpress", "target": "wordpress" },
        ]))
        .unwrap();
        assert_eq!(
            map,
            [
                ("carol_shop".to_owned(), "carol2_shop".to_owned()),
                ("wordpress".to_owned(), "wordpress".to_owned())
            ]
        );
        for bad in [
            json!([{ "source": "carol_shop", "target": "mysql" }]),
            json!([{ "source": "carol_shop", "target": "shop`x" }]),
            json!([{ "source": "../x", "target": "carol2_shop" }]),
            json!([{ "source": "carol_shop" }]),
            json!({ "source": "carol_shop" }),
        ] {
            assert!(parse_database_map(&bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn a_download_runs_while_a_restore_holds_the_writing_queue() {
        let dir = std::env::temp_dir().join(format!("xpanel-lanes-{}", uuid::Uuid::new_v4()));
        let root = dir.as_path();
        let (release, held) = tokio::sync::oneshot::channel::<()>();
        let restore = submit(root, "restore", "carol2", |_| async move {
            let _ = held.await;
            Ok(json!({}))
        })
        .await
        .unwrap();
        let fetch = submit(root, "fetch", "dave2", |_| async { Ok(json!({})) })
            .await
            .unwrap();
        let mut seen = get(root, &fetch.id).await.unwrap();
        for _ in 0..200 {
            if seen.state == "succeeded" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            seen = get(root, &fetch.id).await.unwrap();
        }
        assert_eq!(
            seen.state, "succeeded",
            "the download did not wait for the restore"
        );
        assert_eq!(get(root, &restore.id).await.unwrap().state, "running");
        release.send(()).unwrap();
        assert!(std::ptr::eq(lane("package"), lane("restore")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn tasks_run_in_order_and_a_stale_task_reads_back_interrupted() {
        let dir = crate::test_dir::TestDir::new("xpanel-tasks");
        let root = &*dir;
        let task = submit(root, "fetch", "carol2", |id| async move {
            Ok(json!({ "id": id }))
        })
        .await
        .unwrap();
        assert_eq!(task.state, "queued");
        let mut done = get(root, &task.id).await.unwrap();
        for _ in 0..100 {
            if done.state == "succeeded" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            done = get(root, &task.id).await.unwrap();
        }
        assert_eq!(done.state, "succeeded");
        assert_eq!(done.result["id"], json!(task.id));
        let failed = submit(root, "fetch", "carol2", |_| async {
            Err(xpanel_err(ErrorCode::PreconditionFailed, "refused\nhere"))
        })
        .await
        .unwrap();
        let mut seen = get(root, &failed.id).await.unwrap();
        for _ in 0..100 {
            if seen.state == "failed" {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            seen = get(root, &failed.id).await.unwrap();
        }
        assert_eq!(seen.error.as_deref(), Some("refusedhere"));
        let mut tasks = load(root).unwrap();
        tasks[0].state = "running".to_owned();
        tasks[0].owner = "another-process".to_owned();
        save(root, &mut tasks).unwrap();
        let stale = get(root, &tasks[0].id).await.unwrap();
        assert_eq!(stale.state, "interrupted");
        assert_eq!(
            std::fs::metadata(root.join("tasks.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        std::fs::create_dir_all(root.join("incoming").join(&task.id)).unwrap();
        discard(root, &task.id).await.unwrap();
        assert!(!root.join("incoming").join(&task.id).exists());
    }
}
