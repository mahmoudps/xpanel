//! Snapshots of one database, kept in the root-only backup store under
//! `<root>/<user>/database/<database id>/<id>/`: its dump and a manifest. The folder is named after
//! the database's id, so a rename keeps them. A snapshot is taken by hand, by the schedule saved in
//! the database's own record, or before an import; it shares the account's one backup slot, and is
//! listed only once its manifest exists.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;
use xpanel_core::{AccountStatus, AuditOutcome, ErrorCode, Limit, Result};
use xpanel_db::NewAuditEntry;
use xpanel_state::validate::MAX_SCHEDULED_SNAPSHOTS;
use xpanel_state::{MutationOptions, SnapshotInterval, SnapshotSchedule, saved_time};

use crate::backup_restore::{dump_engine, valid_db_name};
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::LinuxHostExecutor;
use crate::job_progress;
use crate::mariadb_ops;
use crate::peer_auth::AgentCallerIdentity;
use crate::ports::{AccountRecord, DatabaseRecord, now_iso_utc};
use crate::recovery::{self, Loaded, dump_file};
use crate::routes::{AgentAppState, account_disk_limit, account_job};
use crate::website_backups::{
    DumpRecord, cat_argv, check_room, free_bytes, hold, is_stamp, remaining, running, stamp,
};

pub const INTERVAL_SECS: u64 = 3600;
const MAX_MANUAL: usize = 10;
const KEEP_IMPORT: usize = 3;
const MAX_LABEL_CHARS: usize = 80;
const DIR: &str = "database";
const MANIFEST: &str = "manifest.json";
/// Beside the snapshots: why the schedule's last run took none.
const FAILURE: &str = "failure.json";
/// A scheduled run that failed is tried again after this, not at every pass.
const RETRY: time::Duration = time::Duration::hours(6);
/// The steps of a job, as its meter names them.
const COPY: &str = "database-copy";
const LOAD: &str = "database-load";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Reason {
    Manual,
    Schedule,
    Import,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub id: String,
    pub created_at: String,
    pub account_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub reason: Reason,
    /// The dump, under the name the database had then.
    pub dump: DumpRecord,
    pub bytes: u64,
    /// The import this was taken before came to its end.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub imported: bool,
}

/// A scheduled run that took no snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Failure {
    at: String,
    message: String,
}

fn unchanged(code: ErrorCode, message: &str) -> xpanel_core::XpanelError {
    xpanel_err_detail(code, message, &[("stateChanged", json!(false))])
}

fn bad(message: &str) -> xpanel_core::XpanelError {
    unchanged(ErrorCode::Validation, message)
}

fn store_dir(root: &Path, user: &str, database_id: &str) -> PathBuf {
    root.join(user).join(DIR).join(database_id)
}

/// The finished snapshots of one database, newest first. A later account of the same name has none.
fn list(root: &Path, acc: &AccountRecord, database_id: &str) -> Vec<Manifest> {
    let mut found: Vec<Manifest> =
        std::fs::read_dir(store_dir(root, &acc.account.username, database_id))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let raw = std::fs::read(e.path().join(MANIFEST)).ok()?;
                let m: Manifest = serde_json::from_slice(&raw).ok()?;
                (is_stamp(&m.id) && e.file_name().to_str() == Some(&m.id)).then_some(m)
            })
            .filter(|m| m.account_id == acc.account.id)
            .collect();
    found.sort_by(|a, b| b.id.cmp(&a.id));
    found
}

fn private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

fn last_failure(dir: &Path) -> Option<Failure> {
    serde_json::from_slice(&std::fs::read(dir.join(FAILURE)).ok()?).ok()
}

/// Whether the schedule asks for a snapshot now: the newest one it took is older than its interval,
/// and its last run did not fail a moment ago. Half a pass is let off, so that a run does not move
/// on by an hour each time.
fn due(
    snapshots: &[Manifest],
    failed: Option<&Failure>,
    every: SnapshotInterval,
    now: OffsetDateTime,
) -> bool {
    let interval = match every {
        SnapshotInterval::Daily => time::Duration::days(1),
        SnapshotInterval::Weekly => time::Duration::weeks(1),
    };
    let slack = time::Duration::seconds(INTERVAL_SECS as i64 / 2);
    let past = |at: Option<OffsetDateTime>, wait: time::Duration| {
        at.is_none_or(|at| now - at >= wait - slack)
    };
    let taken = snapshots
        .iter()
        .filter(|m| m.reason == Reason::Schedule)
        .filter_map(|m| saved_time(Some(&m.created_at), now))
        .max();
    let failed = failed.and_then(|f| saved_time(Some(&f.at), now));
    past(taken, interval) && past(failed, RETRY)
}

/// The snapshots of one reason that are no longer kept: those beyond the newest `keep`. Of the
/// imports that broke off since the last whole one, the snapshot before the first stays too: it is
/// the database as it was before any of them.
fn surplus(snapshots: &[Manifest], reason: Reason, keep: usize) -> Vec<&str> {
    let held: Vec<&Manifest> = snapshots.iter().filter(|m| m.reason == reason).collect();
    let broken = held
        .iter()
        .take_while(|m| reason == Reason::Import && !m.imported)
        .count();
    held.iter()
        .enumerate()
        .skip(keep)
        .filter(|(at, _)| at + 1 != broken)
        .map(|(_, m)| m.id.as_str())
        .collect()
}

/// Removes the snapshots a stopped agent had not finished, of every account.
pub fn discard_unfinished(root: &Path) {
    let folders = |dir: PathBuf| std::fs::read_dir(dir).into_iter().flatten().flatten();
    for user in folders(root.to_owned()) {
        for database in folders(user.path().join(DIR)) {
            recovery::discard_unfinished(&database.path());
        }
    }
}

/// Removes every snapshot of databases that are deleted for good.
pub fn forget(root: &Path, acc: &AccountRecord, databases: &[DatabaseRecord], names: &[String]) {
    for db in databases.iter().filter(|d| names.contains(&d.name)) {
        let dir = store_dir(root, &acc.account.username, &db.id);
        if dir.exists() {
            recovery::discard(&dir);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Request {
    Create { label: Option<String> },
    Restore { id: String },
    Delete { ids: Vec<String> },
    Schedule(Option<SnapshotSchedule>),
}

/// `{op, databaseId, ...}`; the database and the ids are looked up afterwards.
fn parse_request(body: &Value) -> Result<(String, Request)> {
    let text = |key: &str| body.get(key).and_then(Value::as_str);
    let database = text("databaseId")
        .filter(|id| !id.is_empty())
        .ok_or_else(|| bad("choose a database"))?;
    let request = match text("op") {
        Some("create") => {
            let label = match body.get("label") {
                None | Some(Value::Null) => "",
                Some(Value::String(label)) => label.trim(),
                Some(_) => return Err(bad("the name of a snapshot must be text")),
            };
            if label.chars().count() > MAX_LABEL_CHARS || label.chars().any(char::is_control) {
                return Err(bad(
                    "the name of a snapshot has at most 80 characters and no control characters",
                ));
            }
            Request::Create {
                label: (!label.is_empty()).then(|| label.to_owned()),
            }
        }
        Some("restore") => Request::Restore {
            id: text("id")
                .ok_or_else(|| bad("choose a snapshot"))?
                .to_owned(),
        },
        Some("delete") => Request::Delete {
            ids: body
                .get("ids")
                .and_then(Value::as_array)
                .filter(|ids| !ids.is_empty())
                .and_then(|ids| {
                    ids.iter()
                        .map(|id| id.as_str().map(str::to_owned))
                        .collect()
                })
                .ok_or_else(|| bad("choose the snapshots to delete"))?,
        },
        Some("schedule") => {
            let every = match text("every") {
                Some("off") => None,
                Some("daily") => Some(SnapshotInterval::Daily),
                Some("weekly") => Some(SnapshotInterval::Weekly),
                _ => return Err(bad("every must be off, daily or weekly")),
            };
            Request::Schedule(match every {
                None => None,
                Some(every) => Some(SnapshotSchedule {
                    every,
                    keep: body
                        .get("keep")
                        .and_then(Value::as_u64)
                        .and_then(|keep| u8::try_from(keep).ok())
                        .filter(|keep| (1..=MAX_SCHEDULED_SNAPSHOTS).contains(keep))
                        .ok_or_else(|| bad("keep 1 to 10 scheduled snapshots"))?,
                }),
            })
        }
        _ => return Err(bad("unknown snapshot operation")),
    };
    Ok((database.to_owned(), request))
}

/// A database of an account, as the saved state has it.
struct Target {
    state: Arc<AgentAppState>,
    executor: LinuxHostExecutor,
    acc: AccountRecord,
    disk: Limit,
    /// The account's databases: a load looks its own up among them.
    databases: Vec<DatabaseRecord>,
    database: DatabaseRecord,
    engine: &'static str,
}

impl Target {
    fn find(
        state: Arc<AgentAppState>,
        acc: AccountRecord,
        disk: Limit,
        database_id: &str,
    ) -> Result<Self> {
        let databases = state.store.list_databases(&acc.account.id)?;
        let (database, engine) = databases
            .iter()
            .find(|d| d.id == database_id && d.account_id == acc.account.id)
            .filter(|d| valid_db_name(&d.name))
            .and_then(|d| Some((d.clone(), dump_engine(&d.engine)?)))
            .ok_or_else(|| unchanged(ErrorCode::NotFound, "database not found"))?;
        Ok(Self {
            // A dump takes as long as its data needs; no request waits for it.
            executor: state.executor.for_account_data(),
            state,
            acc,
            disk,
            databases,
            database,
            engine,
        })
    }

    fn dir(&self) -> PathBuf {
        store_dir(
            &self.state.backup_root,
            &self.acc.account.username,
            &self.database.id,
        )
    }

    fn snapshots(&self) -> Vec<Manifest> {
        list(&self.state.backup_root, &self.acc, &self.database.id)
    }

    /// The rules of a site backup: what the plan has left, and the free space of the store.
    async fn check_room(&self) -> Result<()> {
        check_room(
            recovery::database_bytes(&self.executor, &self.database.name, self.engine).await,
            remaining(&self.executor, &self.acc, self.disk).await,
            free_bytes(&self.state.backup_root),
        )
    }

    /// Takes a snapshot. The caller holds the account's slot.
    async fn take(&self, label: Option<String>, reason: Reason) -> Result<Manifest> {
        let name = &self.database.name;
        let failed = || {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("database {name} could not be dumped"),
            )
        };
        job_progress::phase(COPY);
        job_progress::item(Some(name));
        let id = stamp();
        let target = self.dir().join(&id);
        private_dir(&target).map_err(|_| failed())?;
        let made = async {
            let file = dump_file(&target, name);
            let dump = recovery::dump(&self.executor, name, self.engine, &file);
            // The dump's size so far is the bytes of this step; it has no known total.
            let sha256 = job_progress::watch_size(&file, None, dump).await?;
            let manifest = Manifest {
                id,
                created_at: now_iso_utc(),
                account_id: self.acc.account.id.clone(),
                label,
                reason,
                dump: DumpRecord {
                    name: name.clone(),
                    engine: self.engine.to_owned(),
                    sha256,
                },
                bytes: job_progress::file_size(&file).ok_or_else(failed)?,
                imported: false,
            };
            crate::state_store::atomic_write_json(&target.join(MANIFEST), &manifest, 0o600)?;
            Ok(manifest)
        }
        .await;
        if made.is_err() {
            recovery::discard(&target);
        }
        made
    }

    /// Removes the snapshots of this reason that are no longer kept.
    fn prune(&self, reason: Reason) {
        let keep = match reason {
            Reason::Manual => None,
            Reason::Import => Some(KEEP_IMPORT),
            Reason::Schedule => self.database.snapshot_schedule.map(|s| s.keep.into()),
        };
        if let Some(keep) = keep {
            for old in surplus(&self.snapshots(), reason, keep) {
                recovery::discard(&self.dir().join(old));
            }
        }
    }

    fn mark_imported(&self, before: &Manifest) {
        let done = Manifest {
            imported: true,
            ..before.clone()
        };
        let file = self.dir().join(&before.id).join(MANIFEST);
        if let Err(e) = crate::state_store::atomic_write_json(&file, &done, 0o600) {
            tracing::warn!(error = %e.message, "the end of a database import was not recorded");
        }
    }

    /// Records how a scheduled run ended, for the page and for the next run.
    fn note_run(&self, failure: Option<&str>) {
        let file = self.dir().join(FAILURE);
        let Some(message) = failure else {
            let _ = std::fs::remove_file(file);
            return;
        };
        let failure = Failure {
            at: now_iso_utc(),
            message: message.to_owned(),
        };
        let _ = private_dir(&self.dir());
        if let Err(e) = crate::state_store::atomic_write_json(&file, &failure, 0o600) {
            tracing::warn!(error = %e.message, "a failed database snapshot was not recorded");
        }
    }

    /// Makes the database what it was in the snapshot. What it holds now is copied first, and put
    /// back when the snapshot does not load.
    async fn restore(&self, snapshot: &Manifest) -> Result<Value> {
        let names = [self.database.name.clone()];
        let name = names[0].as_str();
        let dir = self.dir().join(&snapshot.id);
        job_progress::phase(COPY);
        job_progress::item(Some(name));
        recovery::check_dumps(&dir, std::slice::from_ref(&snapshot.dump)).await?;
        let (kept, copy) = recovery::make(
            &self.executor,
            &self.state.backup_root,
            &self.acc,
            None,
            &[(name.to_owned(), self.engine.to_owned())],
        )
        .await?;
        job_progress::phase(LOAD);
        let load = async |dump: PathBuf| {
            let reader = cat_argv(&dump);
            recovery::replace(
                &self.executor,
                &self.acc,
                &self.databases,
                name,
                self.engine,
                &reader,
            )
            .await
        };
        let loaded = recovery::load_or_put_back(
            load(dump_file(&dir, &snapshot.dump.name)),
            load(dump_file(&kept, name)),
        )
        .await;
        let copy_id = copy.id.clone();
        let (failed, broken): (&[String], &[String]) = match loaded {
            Loaded::New => (&[], &[]),
            Loaded::PutBack => (&names, &[]),
            Loaded::Broken => (&names, &names),
        };
        if broken.is_empty() {
            recovery::discard(&kept);
        } else {
            recovery::keep_only(&kept, copy, false, broken);
        }
        match recovery::databases_failed(&[], failed, broken, Some(&copy_id)) {
            Some(why) => Err(xpanel_err(ErrorCode::PreconditionFailed, why)),
            None => Ok(json!({ "restored": name, "id": snapshot.id })),
        }
    }

    /// Runs `work` on this database and records in the audit log how it ended.
    async fn audited(
        &self,
        action: &str,
        (actor, principal_id): (String, Option<String>),
        work: impl Future<Output = Result<Value>>,
    ) -> Result<Value> {
        let result = work.await;
        let mut detail =
            BTreeMap::from([("database".to_owned(), json!(self.database.name.clone()))]);
        match &result {
            Ok(v) => detail.insert("result".to_owned(), v.clone()),
            Err(e) => detail.insert("code".to_owned(), json!(e.code)),
        };
        let _ = self
            .state
            .db
            .append_audit(NewAuditEntry {
                actor,
                action: action.to_owned(),
                target: format!("account:{}", self.acc.account.username),
                detail,
                outcome: if result.is_ok() {
                    AuditOutcome::Ok
                } else {
                    AuditOutcome::Failed
                },
                principal_id,
                ip: None,
            })
            .await;
        result
    }
}

/// `GET /accounts/{u}/database-snapshots?databaseId=`: the schedule and the snapshots of one
/// database, and whether other backup work of the account runs.
pub fn view(state: &AgentAppState, acc: &AccountRecord, database_id: &str) -> Result<Value> {
    let databases = state.store.list_databases(&acc.account.id)?;
    let db = databases
        .iter()
        .find(|d| d.id == database_id && d.account_id == acc.account.id)
        .ok_or_else(|| unchanged(ErrorCode::NotFound, "database not found"))?;
    let dir = store_dir(&state.backup_root, &acc.account.username, &db.id);
    let snapshots: Vec<Value> = list(&state.backup_root, acc, &db.id)
        .into_iter()
        .map(|m| {
            json!({
                "id": m.id,
                "createdAt": m.created_at,
                "label": m.label,
                "reason": m.reason,
                "bytes": m.bytes,
            })
        })
        .collect();
    Ok(json!({
        "databaseId": db.id,
        "name": db.name,
        "schedule": db.snapshot_schedule,
        "lastFailure": db.snapshot_schedule.and_then(|_| last_failure(&dir)),
        "maxManual": MAX_MANUAL,
        "busy": running(&acc.account.username).is_some(),
        "snapshots": snapshots,
    }))
}

/// `POST /accounts/{u}/database-snapshots`. A snapshot and a restore run as jobs (202); a deletion
/// and a schedule answer at once.
pub async fn mutate(
    state: Arc<AgentAppState>,
    acc: AccountRecord,
    caller: AgentCallerIdentity,
    disk: Limit,
    body: &Value,
) -> Result<(u16, Value)> {
    let (database_id, request) = parse_request(body)?;
    let target = Target::find(state, acc, disk, &database_id)?;
    if target.database.trashed_at.is_some() && !matches!(request, Request::Delete { .. }) {
        return Err(unchanged(
            ErrorCode::Conflict,
            "restore the database from the trash first",
        ));
    }
    let who = (caller.actor.clone(), Some(caller.principal_id));
    if let Request::Schedule(schedule) = request {
        let save = async {
            crate::autossl::open_store(&target.state).set_snapshot_schedule(
                &target.database.id,
                schedule,
                &MutationOptions::default(),
            )?;
            target.note_run(None);
            Ok(json!({ "schedule": schedule }))
        };
        let saved = target
            .audited("account.database-snapshot.schedule", who, save)
            .await?;
        return Ok((200, saved));
    }
    // Nothing else of the account's backups moves from here on.
    let slot = hold(&target.acc.account.username)?;
    let snapshots = target.snapshots();
    let known = |id: &str| {
        snapshots
            .iter()
            .find(|m| m.id == id)
            .cloned()
            .ok_or_else(|| unchanged(ErrorCode::NotFound, "snapshot not found"))
    };
    let tracked = target.state.backups.tracked();
    let job = match request {
        Request::Create { label } => {
            let taken = snapshots.iter().filter(|m| m.reason == Reason::Manual);
            if taken.count() >= MAX_MANUAL {
                return Err(unchanged(
                    ErrorCode::LimitExceeded,
                    "this database already has 10 snapshots taken by hand; delete one of them first",
                ));
            }
            target.check_room().await?;
            let spec = account_job(
                "backup.database",
                &target.acc,
                &caller.actor,
                "Take a database snapshot of",
                &[COPY],
                false,
            );
            let work = async move {
                let _slot = slot;
                let take = async {
                    let taken = target.take(label, Reason::Manual).await?;
                    Ok(json!({ "id": taken.id }))
                };
                target
                    .audited("account.database-snapshot.create", who, take)
                    .await
            };
            tracked.start(spec, work).await?
        }
        Request::Restore { id } => {
            let snapshot = known(&id)?;
            let spec = account_job(
                "restore.database",
                &target.acc,
                &caller.actor,
                "Restore a database snapshot of",
                &[COPY, LOAD],
                false,
            );
            let work = async move {
                let _slot = slot;
                target
                    .audited(
                        "account.database-snapshot.restore",
                        who,
                        target.restore(&snapshot),
                    )
                    .await
            };
            tracked.start(spec, work).await?
        }
        Request::Delete { ids } => {
            for id in &ids {
                known(id)?;
            }
            let delete = async {
                for id in &ids {
                    recovery::discard(&target.dir().join(id));
                }
                Ok(json!({ "deleted": ids.len() }))
            };
            let deleted = target
                .audited("account.database-snapshot.delete", who, delete)
                .await?;
            return Ok((200, deleted));
        }
        Request::Schedule(_) => unreachable!("a schedule is saved above"),
    };
    Ok((202, json!({ "job": job })))
}

/// Loads a dump only once the snapshot before it is there.
async fn after_snapshot(
    snapshot: impl Future<Output = Result<()>>,
    load: impl Future<Output = Result<Value>>,
) -> Result<Value> {
    snapshot.await.map_err(|mut e| {
        e.message = format!(
            "the snapshot before the import could not be taken, so nothing was imported: {}",
            e.message
        );
        e
    })?;
    load.await
}

/// `POST /accounts/{u}/databases/import`: loads a dump of the account's home into one of its
/// MariaDB databases as a job, after a snapshot of a database that holds something, unless
/// `snapshot` is `false`.
pub async fn import(
    state: Arc<AgentAppState>,
    acc: AccountRecord,
    caller: AgentCallerIdentity,
    disk: Limit,
    body: &Value,
) -> Result<(u16, Value)> {
    let text = |key: &str| body.get(key).and_then(Value::as_str).unwrap_or_default();
    let path = text("path").to_owned();
    let with_snapshot = body.get("snapshot").and_then(Value::as_bool) != Some(false);
    let target = Target::find(state, acc, disk, text("databaseId"))?;
    let user = target.acc.account.username.clone();
    mariadb_ops::owned_database(&target.acc, &target.databases, &target.database.name)?;
    let (file, _) = mariadb_ops::dump_path(&target.acc.account.home, &path)?;
    let readable = ["/usr/bin/test", "-r", &file].map(str::to_owned);
    let read = target.executor.run_command_as(&readable, Some(&user)).await;
    if !read.is_ok_and(|r| r.ok) {
        return Err(unchanged(
            ErrorCode::NotFound,
            "the dump file is not in the home directory, or the account cannot read it",
        ));
    }
    let slot = hold(&user)?;
    let steps: &'static [&'static str] = if with_snapshot {
        &[COPY, LOAD]
    } else {
        &[LOAD]
    };
    let spec = account_job(
        "restore.database-import",
        &target.acc,
        &caller.actor,
        "Import into a database of",
        steps,
        false,
    );
    let tracked = target.state.backups.tracked();
    let who = (caller.actor, Some(caller.principal_id));
    let work = async move {
        let _slot = slot;
        let name = target.database.name.as_str();
        let taken = std::sync::OnceLock::new();
        let snapshot = async {
            if with_snapshot && !mariadb_ops::is_empty(&target.executor, name).await {
                target.check_room().await?;
                let _ = taken.set(target.take(None, Reason::Import).await?);
            }
            Ok(())
        };
        let load = async {
            job_progress::phase(LOAD);
            job_progress::item(Some(name));
            let loaded = mariadb_ops::import_dump(
                &target.executor,
                &target.acc,
                &target.databases,
                name,
                &path,
            )
            .await;
            if let (Ok(_), Some(before)) = (&loaded, taken.get()) {
                target.mark_imported(before);
            }
            target.prune(Reason::Import);
            loaded
        };
        target
            .audited(
                "account.database-import",
                who,
                after_snapshot(snapshot, load),
            )
            .await
    };
    let job = tracked.start(spec, work).await?;
    Ok((202, json!({ "job": job })))
}

/// Takes the snapshots that are due, one database after another. A database whose account is
/// suspended, in the Trash or busy with other backup work waits for a later pass.
pub async fn tick(state: Arc<AgentAppState>) -> Result<String> {
    const ACTOR: &str = "system:database-snapshots";
    let saved = state.store.live().read_snapshot()?;
    let (mut taken, mut failed, mut waiting) = (0, 0, 0);
    for db in saved.databases.iter().filter(|d| d.trashed_at.is_none()) {
        let Some(schedule) = db.snapshot_schedule else {
            continue;
        };
        let Some(acc) = saved
            .accounts
            .iter()
            .find(|a| a.account.id == db.account_id)
            .filter(|a| a.account.status == AccountStatus::Active)
        else {
            continue;
        };
        // An upgrade that is waiting goes first.
        if state.fenced.load(Ordering::SeqCst) || state.lifecycle.is_fenced() {
            break;
        }
        let held = list(&state.backup_root, acc, &db.id);
        let dir = store_dir(&state.backup_root, &acc.account.username, &db.id);
        let failed_run = last_failure(&dir);
        let now = OffsetDateTime::now_utc();
        if !due(&held, failed_run.as_ref(), schedule.every, now) {
            continue;
        }
        let Ok(slot) = hold(&acc.account.username) else {
            waiting += 1;
            continue;
        };
        let disk = account_disk_limit(&state, acc);
        // Read again: earlier snapshots of this pass may have taken hours.
        let Ok(target) = Target::find(state.clone(), acc.clone(), disk, &db.id) else {
            continue;
        };
        let spec = account_job(
            "backup.database",
            acc,
            ACTOR,
            "Take a database snapshot of",
            &[COPY],
            false,
        );
        let work = async move {
            let _slot = slot;
            let take = async {
                target.check_room().await?;
                let taken = target.take(None, Reason::Schedule).await?;
                target.prune(Reason::Schedule);
                Ok(json!({ "id": taken.id }))
            };
            let who = (ACTOR.to_owned(), None);
            let ended = target
                .audited("account.database-snapshot.create", who, take)
                .await;
            target.note_run(ended.as_ref().err().map(|e| e.message.as_str()));
            ended
        };
        match state.backups.tracked().run(spec, work).await {
            Ok(_) => taken += 1,
            Err(_) => failed += 1,
        }
    }
    Ok(format!(
        "{taken} taken, {failed} failed, {waiting} waiting for other backup work"
    ))
}

#[cfg(test)]
mod tests {
    use time::format_description::well_known::Rfc3339;

    use super::*;

    fn snapshot(id: &str, at: &str, reason: Reason) -> Manifest {
        Manifest {
            id: id.to_owned(),
            created_at: at.to_owned(),
            account_id: crate::staging::tests::account().account.id,
            label: None,
            reason,
            dump: DumpRecord {
                name: "alice_shop".to_owned(),
                engine: "mariadb".to_owned(),
                sha256: "0".repeat(64),
            },
            bytes: 10,
            imported: false,
        }
    }

    #[test]
    fn requests_name_a_database_and_stay_within_their_bounds() {
        let parse = |mut body: Value| {
            body["databaseId"] = json!("db1");
            parse_request(&body).map(|(id, request)| {
                assert_eq!(id, "db1");
                request
            })
        };
        let label = |label: &str| parse(json!({ "op": "create", "label": label }));
        assert_eq!(
            label("  before the update "),
            Ok(Request::Create {
                label: Some("before the update".to_owned())
            })
        );
        assert_eq!(label(" "), Ok(Request::Create { label: None }));
        assert!(label(&"\u{639}".repeat(80)).is_ok());
        assert!(label(&"\u{639}".repeat(81)).is_err());
        assert_eq!(
            parse(json!({ "op": "schedule", "every": "weekly", "keep": 10 })),
            Ok(Request::Schedule(Some(SnapshotSchedule {
                every: SnapshotInterval::Weekly,
                keep: 10
            })))
        );
        assert_eq!(
            parse(json!({ "op": "schedule", "every": "off" })),
            Ok(Request::Schedule(None))
        );
        for refused in [
            json!({ "op": "create", "label": "a\nb" }),
            json!({ "op": "create", "label": 1 }),
            json!({ "op": "restore" }),
            json!({ "op": "delete", "ids": [] }),
            json!({ "op": "delete", "ids": [1] }),
            json!({ "op": "schedule", "every": "hourly", "keep": 1 }),
            json!({ "op": "schedule", "every": "daily" }),
            json!({ "op": "schedule", "every": "daily", "keep": 0 }),
            json!({ "op": "schedule", "every": "daily", "keep": 11 }),
            json!({ "op": "schedule", "every": "daily", "keep": 257 }),
            json!({ "op": "wipe" }),
        ] {
            assert!(parse(refused.clone()).is_err(), "{refused}");
        }
        assert!(parse_request(&json!({ "op": "create" })).is_err());
    }

    #[test]
    fn a_schedule_is_due_once_its_own_newest_snapshot_is_old_enough() {
        let now = OffsetDateTime::parse("2026-12-16T02:00:00Z", &Rfc3339).unwrap();
        let taken = |at: &str, reason| [snapshot("20261215T000000Z-00000001", at, reason)];
        for (at, daily, weekly) in [
            ("2026-12-16T01:00:00Z", false, false),
            // A pass that started a moment earlier than the last one is still a day later.
            ("2026-12-15T02:00:10Z", true, false),
            ("2026-12-15T02:45:00Z", false, false),
            ("2026-12-09T02:00:10Z", true, true),
        ] {
            let held = taken(at, Reason::Schedule);
            assert_eq!(
                due(&held, None, SnapshotInterval::Daily, now),
                daily,
                "{at}"
            );
            assert_eq!(
                due(&held, None, SnapshotInterval::Weekly, now),
                weekly,
                "{at}"
            );
        }
        assert!(due(&[], None, SnapshotInterval::Weekly, now));
        let others = taken("2026-12-16T01:00:00Z", Reason::Manual);
        assert!(due(&others, None, SnapshotInterval::Daily, now));
        // One dated ahead was taken while the clock was wrong: the schedule does not wait for it.
        let ahead = snapshot(
            "20270101T000000Z-00000009",
            "2027-01-01T00:00:00Z",
            Reason::Schedule,
        );
        let mut held = vec![ahead];
        assert!(due(&held, None, SnapshotInterval::Daily, now));
        held.extend(taken("2026-12-16T01:00:00Z", Reason::Schedule));
        assert!(!due(&held, None, SnapshotInterval::Daily, now));
    }

    #[test]
    fn a_failed_run_is_tried_again_after_some_hours() {
        let now = OffsetDateTime::parse("2026-12-16T12:00:00Z", &Rfc3339).unwrap();
        for (at, again) in [
            ("2026-12-16T11:00:00Z", false),
            ("2026-12-16T07:00:00Z", false),
            ("2026-12-16T06:00:00Z", true),
            ("2027-01-01T00:00:00Z", true),
        ] {
            let failed = Failure {
                at: at.to_owned(),
                message: "no room".to_owned(),
            };
            let due = due(&[], Some(&failed), SnapshotInterval::Weekly, now);
            assert_eq!(due, again, "{at}");
        }
    }

    #[test]
    fn only_the_oldest_of_the_same_reason_give_way() {
        let at = "2026-12-16T02:00:00Z";
        let held = [
            snapshot("5", at, Reason::Schedule),
            snapshot("4", at, Reason::Import),
            snapshot("3", at, Reason::Schedule),
            snapshot("2", at, Reason::Manual),
            snapshot("1", at, Reason::Schedule),
        ];
        let gone = |reason, keep| surplus(&held, reason, keep);
        assert_eq!(gone(Reason::Schedule, 1), ["3", "1"]);
        assert_eq!(gone(Reason::Schedule, 3), [""; 0]);
        assert_eq!(gone(Reason::Import, KEEP_IMPORT), [""; 0]);
    }

    #[test]
    fn imports_that_broke_off_keep_the_snapshot_before_the_first_of_them() {
        let import = |id: &str, imported| Manifest {
            imported,
            ..snapshot(id, "2026-12-16T02:00:00Z", Reason::Import)
        };
        let mut held = vec![import("2", false), import("1", true)];
        for id in ["3", "4", "5", "6", "7"] {
            held.insert(0, import(id, false));
            for gone in surplus(&held, Reason::Import, 3)
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<_>>()
            {
                held.retain(|m| m.id != gone);
            }
            assert!(held.iter().any(|m| m.id == "2") && held.len() <= 4, "{id}");
        }
        held[0].imported = true;
        assert_eq!(surplus(&held, Reason::Import, 3), ["2"]);
    }

    #[test]
    fn finished_snapshots_of_the_account_are_listed_and_go_with_their_database() {
        let root = crate::test_dir::TestDir::new("xpanel-ds");
        let acc = crate::staging::tests::account();
        let dir = store_dir(&root, "alice", "db1");
        let write = |folder: &str, m: &Manifest| {
            std::fs::create_dir_all(dir.join(folder)).unwrap();
            let text = serde_json::to_vec(m).unwrap();
            std::fs::write(dir.join(folder).join(MANIFEST), text).unwrap();
        };
        let at = "2026-12-16T02:00:00Z";
        let (old, new) = ("20261215T020000Z-00000001", "20261216T020000Z-00000002");
        write(old, &snapshot(old, at, Reason::Manual));
        write(new, &snapshot(new, at, Reason::Schedule));
        let other = "20261216T030000Z-00000003";
        let mut of_other = snapshot(other, at, Reason::Manual);
        of_other.account_id = "someone-else".to_owned();
        write(other, &of_other);
        write(
            "20261216T040000Z-00000004",
            &snapshot(new, at, Reason::Manual),
        );
        std::fs::create_dir_all(dir.join("20261216T050000Z-00000005")).unwrap();
        let ids =
            |id: &str| -> Vec<String> { list(&root, &acc, id).into_iter().map(|m| m.id).collect() };
        assert_eq!(ids("db1"), [new, old]);
        discard_unfinished(&root);
        assert!(!dir.join("20261216T050000Z-00000005").exists());
        assert_eq!(ids("db1"), [new, old]);
        assert!(ids("db2").is_empty());

        let db = |id: &str, name: &str| DatabaseRecord {
            id: id.to_owned(),
            account_id: acc.account.id.clone(),
            name: name.to_owned(),
            engine: "mariadb".to_owned(),
            trashed_at: None,
            snapshot_schedule: None,
        };
        let databases = [db("db1", "alice_shop"), db("db2", "alice_blog")];
        forget(&root, &acc, &databases, &["alice_blog".to_owned()]);
        assert!(dir.exists());
        forget(&root, &acc, &databases, &["alice_shop".to_owned()]);
        assert!(!dir.exists());
    }

    #[tokio::test]
    async fn an_import_loads_nothing_without_the_snapshot_it_asked_for() {
        let loaded = std::cell::Cell::new(false);
        let load = || async {
            loaded.set(true);
            Ok(json!({}))
        };
        let no_room = async { Err(xpanel_err(ErrorCode::LimitExceeded, "no room")) };
        let e = after_snapshot(no_room, load()).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::LimitExceeded);
        assert!(
            e.message.contains("nothing was imported: no room"),
            "{}",
            e.message
        );
        assert!(!loaded.get());
        after_snapshot(async { Ok(()) }, load()).await.unwrap();
        assert!(loaded.get());
    }
}
