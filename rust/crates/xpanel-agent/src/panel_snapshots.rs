//! Snapshots of the panel itself, `_control/xpanel-control-<stamp>.tar.*`: the state files as they
//! stand between two changes, a copy of the control database taken right after them, and the
//! release that made it. A snapshot gets its name only when it is whole, and its state files come
//! back as one change or not at all.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use xpanel_core::{ErrorCode, Result};
use xpanel_state::paths::AccountSetting;
use xpanel_state::{StateFile, StateStore, paths, read_copy};

use crate::backup_transport::RemoteArchive;
use crate::backups::{
    AccountBackupArchive, ArchiveContent, ArchiveLink, PANEL_BACKUP_SUBDIR, Retention,
    archive_room, is_valid_control_snapshot_name, list_panel_backups, plan_retention,
    publish_archive, tar_compression_flag, write_archive,
};
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::LinuxHostExecutor;
use crate::ports::{AgentDbPort, now_iso_utc};
use crate::reconciler::HostReconciler;

/// The copy of the control database in a snapshot. The panel never restores it by itself: it
/// holds the sign-ins, which only the server's own `server.secret` can read.
pub const DATABASE_MEMBER: &str = "control.db";
const MANIFEST_MEMBER: &str = "snapshot.json";
/// Unfinished work; no listing shows it.
const PART_PREFIX: &str = ".xpanel-tmp-";
const ABANDONED: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SnapshotManifest {
    release: String,
    created_at: String,
}

fn failed(what: &str, e: impl std::fmt::Display) -> xpanel_core::XpanelError {
    xpanel_err(ErrorCode::PreconditionFailed, format!("{what}: {e}"))
}

/// A private folder in the snapshot folder, removed with what it holds.
struct Stage(PathBuf);

impl Stage {
    fn new(dir: &Path) -> Result<Self> {
        let path = part_path(dir);
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|e| failed("failed creating the snapshot's working folder", e))?;
        Ok(Self(path))
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn part_path(dir: &Path) -> PathBuf {
    dir.join(format!("{PART_PREFIX}{}", uuid::Uuid::new_v4()))
}

/// The private snapshot folder, without what a killed run left there.
fn snapshot_dir(root: &Path) -> Result<PathBuf> {
    let dir = root.join(PANEL_BACKUP_SUBDIR);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .and_then(|()| fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)))
        .map_err(|e| failed("failed creating the snapshot folder", e))?;
    for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > ABANDONED));
        if old && entry.file_name().to_string_lossy().starts_with(PART_PREFIX) {
            let _ = fs::remove_dir_all(entry.path());
            let _ = fs::remove_file(entry.path());
        }
    }
    Ok(dir)
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| failed("the snapshot stopped", e))?
}

/// Makes a snapshot of the state files under `state_dir` and of the control database.
pub async fn create_panel_backup(
    executor: &LinuxHostExecutor,
    db: &dyn AgentDbPort,
    root: &Path,
    state_dir: &Path,
) -> Result<AccountBackupArchive> {
    let executor = &executor.for_account_data();
    let dir = snapshot_dir(root)?;
    archive_room(&dir)?;
    let stage = Stage::new(&dir)?;
    let (store, copy) = (StateStore::from_root(state_dir), stage.0.clone());
    blocking(move || store.copy_files(&copy)).await?;
    db.copy_database(stage.0.join(DATABASE_MEMBER)).await?;
    crate::state_store::atomic_write_json(
        &stage.0.join(MANIFEST_MEMBER),
        &SnapshotManifest {
            release: xpanel_os::panel_release::version(),
            created_at: now_iso_utc(),
        },
        0o600,
    )?;

    let file = format!(
        "xpanel-control-{}.tar.gz",
        crate::ports::now_compact_stamp()
    );
    let part = part_path(&dir);
    let reader = [
        "/usr/bin/tar".to_owned(),
        "--create".to_owned(),
        "--gzip".to_owned(),
        "--file=-".to_owned(),
        format!("--directory={}", stage.0.display()),
        "--".to_owned(),
        ".".to_owned(),
    ];
    let made: Result<u64> = async {
        let content = ArchiveContent::default();
        write_archive(executor, &content, &reader, None, &[0], &part, false).await?;
        let bytes = fs::symlink_metadata(&part)
            .map_err(|e| failed("the snapshot could not be read", e))?
            .len();
        publish_archive(&part, &dir.join(&file))?;
        Ok(bytes)
    }
    .await;
    let _ = fs::remove_file(&part);
    Ok(AccountBackupArchive {
        file,
        bytes: made?,
        kind: ArchiveLink::Standalone.kind().to_owned(),
        base: None,
        problem: None,
        changed_files: Vec::new(),
    })
}

/// Applies the schedule's keep counts to the snapshots on this server.
pub(crate) fn prune(root: &Path, keep: Retention) {
    let listed: Vec<RemoteArchive> = list_panel_backups(root)
        .unwrap_or_default()
        .into_iter()
        .map(|row| RemoteArchive {
            folder: PANEL_BACKUP_SUBDIR.to_owned(),
            file: row.file,
            bytes: row.bytes,
        })
        .collect();
    let none = BTreeSet::new();
    let now = time::OffsetDateTime::now_utc();
    let (rows, _) = plan_retention(&listed, 0, keep, &none, &none, now);
    for row in rows.iter().filter(|row| row.action == "delete") {
        if let Err(e) = fs::remove_file(root.join(&row.name)) {
            tracing::warn!(error = %e, snapshot = %row.name, "an old panel snapshot was not removed");
        }
    }
}

fn unchanged(code: ErrorCode, message: impl Into<String>) -> xpanel_core::XpanelError {
    xpanel_err_detail(code, message, &[("stateChanged", serde_json::json!(false))])
}

/// A newer release may write records this one would drop, so its snapshot waits for the update.
fn check_release(stage: &Path, running: &str) -> Result<()> {
    let manifest = stage.join(MANIFEST_MEMBER);
    // A snapshot without the record holds state files only.
    let Some(made): Option<SnapshotManifest> = crate::state_store::read_json_if_exists(&manifest)?
    else {
        return Ok(());
    };
    let version = xpanel_state::update_policy::version;
    if version(&made.release) > version(running) {
        return Err(unchanged(
            ErrorCode::PreconditionFailed,
            format!(
                "the snapshot was made by xPanel {}; update this server to that release first",
                made.release
            ),
        ));
    }
    Ok(())
}

/// Marks each account `restore` brings back: its home is empty until its files are restored, and
/// its scheduled tasks must not run on an empty home. The mark of a live transfer that ran when the
/// snapshot was made stays out. Answers whether there is an account to mark.
fn hold_tasks(root: &Path, restore: &mut Vec<StateFile>) -> bool {
    let mark = |name: &str| paths::account_setting(name, AccountSetting::AwaitsFiles);
    let arriving = |name: &str| paths::account_setting(name, AccountSetting::EdgeArriving);
    restore.retain(|f| {
        paths::account_of(&f.rel).is_none_or(|name| f.rel != mark(name) && f.rel != arriving(name))
    });
    let back: Vec<StateFile> = restore
        .iter()
        .filter_map(|f| {
            let name = paths::account_of(&f.rel)?;
            (f.rel == paths::account_file(name) && !root.join(&f.rel).exists()).then(|| StateFile {
                rel: mark(name),
                bytes: b"{}\n".to_vec(),
                mode: 0o600,
            })
        })
        .collect();
    let any = !back.is_empty();
    restore.extend(back);
    any
}

/// Turns the backup schedule off when accounts come back without files: a scheduled archive of an
/// empty home would push the good ones out of the schedule's keep counts. Answers whether it turned
/// one off.
fn hold_schedule(root: &Path, restore: &mut Vec<StateFile>) -> Result<bool> {
    let rel = paths::server_file(paths::BACKUP_SCHEDULE_FILE);
    let at = restore.iter().position(|f| f.rel == rel);
    let saved = match at {
        Some(at) => serde_json::from_slice(&restore[at].bytes).ok(),
        None => crate::state_store::read_json_if_exists(&root.join(&rel))?,
    };
    let Some(mut schedule): Option<serde_json::Value> = saved else {
        return Ok(false);
    };
    if schedule["enabled"] != true {
        return Ok(false);
    }
    schedule["enabled"] = false.into();
    let bytes = format!("{schedule:#}\n").into_bytes();
    match at {
        Some(at) => restore[at].bytes = bytes,
        None => restore.push(StateFile {
            rel,
            bytes,
            mode: 0o600,
        }),
    }
    Ok(true)
}

/// Puts the state files of a snapshot back and applies them. Without `overwrite` only the files
/// that are missing now come back.
pub async fn restore_panel_snapshot(
    executor: &LinuxHostExecutor,
    state_dir: &Path,
    reconciler: &HostReconciler,
    root: &Path,
    file: &str,
    overwrite: bool,
    actor: &str,
) -> Result<serde_json::Value> {
    if !is_valid_control_snapshot_name(file) {
        return Err(unchanged(ErrorCode::Validation, "invalid snapshot name"));
    }
    let dir = snapshot_dir(root)?;
    let archive = dir.join(file);
    if !archive.is_file() {
        return Err(unchanged(
            ErrorCode::NotFound,
            "the snapshot is not on this server",
        ));
    }
    archive_room(&dir)?;
    let stage = Stage::new(&dir)?;
    let extracted = executor
        .for_account_data()
        .run_command(&[
            "/usr/bin/tar".to_owned(),
            "--extract".to_owned(),
            tar_compression_flag(file).to_owned(),
            format!("--file={}", archive.display()),
            format!("--directory={}", stage.0.display()),
            "--preserve-permissions".to_owned(),
            "--no-same-owner".to_owned(),
            format!("--exclude=./{DATABASE_MEMBER}"),
            format!("--exclude={DATABASE_MEMBER}"),
            format!("--exclude={}/*/*", xpanel_state::paths::TRANSFERS_DIR),
        ])
        .await
        .is_ok_and(|r| r.ok);
    if !extracted {
        return Err(unchanged(
            ErrorCode::PreconditionFailed,
            "the snapshot could not be extracted",
        ));
    }
    check_release(&stage.0, &xpanel_os::panel_release::version())?;
    fs::remove_file(stage.0.join(MANIFEST_MEMBER)).ok();

    let (store, copy) = (StateStore::from_root(state_dir), stage.0.clone());
    let (total, restored, skipped, without_files, schedule_off) = blocking(move || {
        let files = read_copy(&copy)?;
        let total = files.len();
        let (skipped, mut restore): (Vec<_>, Vec<_>) = files
            .into_iter()
            .partition(|f| !overwrite && store.root().join(&f.rel).exists());
        let restored = restore.len();
        let without_files = hold_tasks(store.root(), &mut restore);
        let schedule_off = without_files && hold_schedule(store.root(), &mut restore)?;
        store.restore_files(restore)?;
        let skipped: Vec<String> = skipped.into_iter().map(|f| f.rel).collect();
        Ok((total, restored, skipped, without_files, schedule_off))
    })
    .await?;
    drop(stage);

    let applied = reconciler
        .reconcile_async(false, actor, Default::default())
        .await;
    let (reconcile, message) = match applied {
        Ok(o) => (o.status, None),
        Err(e) => ("failed".to_owned(), Some(e.message)),
    };
    Ok(serde_json::json!({
        "restored": restored,
        "skipped": skipped.len(),
        "skippedItems": &skipped[..skipped.len().min(200)],
        "total": total,
        "overwrite": overwrite,
        "reconcile": reconcile,
        "message": message,
        "tasksWait": without_files,
        "backupScheduleOff": schedule_off,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db_adapter::SqliteAgentDb;
    use crate::state_store::FileDesiredStateStore;
    use crate::test_dir::TestDir;
    use std::os::unix::fs::MetadataExt;
    use std::sync::Arc;

    struct Host {
        dir: TestDir,
        state: PathBuf,
        db: Arc<SqliteAgentDb>,
        executor: Arc<LinuxHostExecutor>,
    }

    impl Host {
        fn new() -> Self {
            let dir = TestDir::new("xpanel-panel-snapshot");
            let state = dir.join("state");
            fs::create_dir_all(&state).unwrap();
            let db = Arc::new(SqliteAgentDb::open(&dir.join("live.db"), &state).unwrap());
            Self {
                dir,
                state,
                db,
                executor: Arc::new(LinuxHostExecutor::default()),
            }
        }

        fn write(&self, rel: &str, text: &str) {
            let path = self.state.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        async fn create(&self) -> Result<AccountBackupArchive> {
            create_panel_backup(&self.executor, &*self.db, &self.dir, &self.state).await
        }

        /// Restores `file`; an open journal stops the apply after it, so no host is touched.
        async fn restore(&self, file: &str) -> Result<serde_json::Value> {
            self.write("generations/journal/active-journal.json", "{");
            let store = Arc::new(FileDesiredStateStore::new(&self.state));
            let reconciler = HostReconciler::new(
                store,
                self.db.clone(),
                self.executor.clone(),
                xpanel_os::SupportedOs {
                    family: xpanel_core::OsFamily::Debian,
                    id: xpanel_os::SupportedOsId::Ubuntu,
                    version_id: "24.04".to_owned(),
                    major: 24,
                    codename: "noble".to_owned(),
                },
            );
            restore_panel_snapshot(
                &self.executor,
                &self.state,
                &reconciler,
                &self.dir,
                file,
                true,
                "root",
            )
            .await
        }

        fn archive(&self, file: &str) -> PathBuf {
            self.dir.join(PANEL_BACKUP_SUBDIR).join(file)
        }
    }

    fn tar(args: &[&str]) -> String {
        let out = std::process::Command::new("/usr/bin/tar")
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    #[tokio::test]
    async fn a_snapshot_holds_the_state_and_the_control_database_and_restores_the_state() {
        let host = Host::new();
        let resolvers = paths::server_file(paths::RESOLVERS_FILE);
        host.write(&resolvers, "{}");
        host.write("generations/1.json", "{}");
        host.write(paths::REMOVED_ACCOUNTS_FILE, "[]");
        let made = host.create().await.unwrap();
        let archive = host.archive(&made.file);
        assert_eq!(fs::metadata(&archive).unwrap().mode() & 0o777, 0o600);
        assert_eq!(
            fs::metadata(archive.parent().unwrap()).unwrap().mode() & 0o777,
            0o700
        );
        let listed = tar(&["-tzf", archive.to_str().unwrap()]);
        for member in [resolvers.as_str(), DATABASE_MEMBER, MANIFEST_MEMBER] {
            assert!(listed.contains(member), "{listed}");
        }
        assert!(!listed.contains("generations"), "{listed}");
        let copy = host.dir.join("copy");
        fs::create_dir(&copy).unwrap();
        tar(&[
            "-xzf",
            archive.to_str().unwrap(),
            "-C",
            copy.to_str().unwrap(),
        ]);
        SqliteAgentDb::open(&copy.join(DATABASE_MEMBER), &copy).unwrap();
        assert_eq!(
            fs::read_dir(archive.parent().unwrap()).unwrap().count(),
            1,
            "no unfinished work is left beside the snapshot"
        );

        fs::remove_file(host.state.join(&resolvers)).unwrap();
        host.write(paths::REMOVED_ACCOUNTS_FILE, r#"["alice"]"#);
        let done = host.restore(&made.file).await.unwrap();
        assert_eq!(
            (&done["restored"], &done["reconcile"]),
            (&1.into(), &"failed".into())
        );
        assert!(host.state.join(&resolvers).is_file());
        assert!(
            xpanel_state::removed_accounts(&host.state)
                .unwrap()
                .contains("alice")
        );
    }

    #[tokio::test]
    async fn accounts_that_come_back_without_files_turn_the_schedule_off() {
        let host = Host::new();
        let account = paths::account_file("alice");
        let schedule = paths::server_file(paths::BACKUP_SCHEDULE_FILE);
        let mut record = crate::staging::tests::account();
        (record.account.uid, record.account.gid) = (20_001, 20_001);
        record.account.plan_id = record.account.id.clone();
        host.write(&account, &serde_json::to_string(&record).unwrap());
        host.write(&schedule, r#"{"enabled":true,"frequency":"daily"}"#);
        let waits = (host.state).join(paths::account_setting("alice", AccountSetting::AwaitsFiles));
        host.write(
            &paths::account_setting("alice", AccountSetting::AwaitsFiles),
            "{}",
        );
        let arriving = paths::account_setting("alice", AccountSetting::EdgeArriving);
        host.write(&arriving, "{}");
        let made = host.create().await.unwrap();
        fs::remove_file(&waits).unwrap();
        fs::remove_file(host.state.join(&arriving)).unwrap();
        let saved = || -> serde_json::Value {
            serde_json::from_slice(&fs::read(host.state.join(&schedule)).unwrap()).unwrap()
        };

        let done = host.restore(&made.file).await.unwrap();
        assert_eq!(done["backupScheduleOff"], false, "the account was here");
        assert_eq!(done["tasksWait"], false);
        assert!(!waits.exists() && !host.state.join(&arriving).exists());
        assert_eq!(saved()["enabled"], true);

        fs::remove_file(host.state.join(&account)).unwrap();
        fs::remove_file(host.state.join(&schedule)).unwrap();
        let done = host.restore(&made.file).await.unwrap();
        assert_eq!(done["backupScheduleOff"], true);
        assert_eq!(done["tasksWait"], true);
        assert!(waits.exists());
        assert!(done["message"].is_string(), "{done}");
        assert_eq!(saved()["enabled"], false);
        assert_eq!(saved()["frequency"], "daily");
    }

    #[tokio::test]
    async fn the_archives_of_imports_stay_out_of_a_snapshot_and_in_place_after_its_restore() {
        let host = Host::new();
        let records = format!("{}/cpanel-imports.json", paths::TRANSFERS_DIR);
        let import = format!("{}/cpanel/1.tar.gz", paths::TRANSFERS_DIR);
        host.write(&records, r#"{"imports":[]}"#);
        host.write(&import, "");
        let archive = fs::File::options()
            .write(true)
            .open(host.state.join(&import))
            .unwrap();
        archive.set_len(3 << 30).unwrap();
        // An unpacked tree and an inbox on another disk are none of the state either.
        host.write(&format!("{}/unpacked/home/a.txt", paths::TRANSFERS_DIR), "");
        let inbox = host.state.join(paths::TRANSFERS_DIR).join("inbox");
        std::os::unix::fs::symlink("/srv", inbox).unwrap();

        let made = host.create().await.unwrap();
        let snapshot = host.archive(&made.file);
        let snapshot = snapshot.to_str().unwrap();
        let listed = tar(&["-tzf", snapshot]);
        let held: Vec<&str> = listed
            .lines()
            .filter(|l| l.contains(paths::TRANSFERS_DIR) && !l.ends_with('/'))
            .collect();
        assert_eq!(held, [format!("./{records}")]);

        // One that holds an archive all the same gives back the records and leaves the archive.
        let copy = host.dir.join("copy");
        let packed = copy.join(&import);
        fs::create_dir_all(packed.parent().unwrap()).unwrap();
        tar(&["-xzf", snapshot, "-C", copy.to_str().unwrap()]);
        fs::write(&packed, "an older archive").unwrap();
        tar(&["-czf", snapshot, "-C", copy.to_str().unwrap(), "."]);
        fs::remove_file(host.state.join(&records)).unwrap();
        let done = host.restore(&made.file).await.unwrap();
        assert_eq!((&done["restored"], &done["total"]), (&1.into(), &1.into()));
        assert!(host.state.join(&records).is_file());
        assert_eq!(archive.metadata().unwrap().len(), 3 << 30);
        assert_eq!(
            fs::metadata(host.state.join(&import)).unwrap().ino(),
            archive.metadata().unwrap().ino()
        );
    }

    #[tokio::test]
    async fn a_snapshot_that_cannot_be_finished_is_not_listed() {
        let host = Host::new();
        host.write(&paths::server_file(paths::RESOLVERS_FILE), "{}");
        // The control database went away: the snapshot cannot hold what it promises.
        fs::remove_file(host.dir.join("live.db")).unwrap();
        host.create().await.unwrap_err();
        assert_eq!(list_panel_backups(&host.dir).unwrap().len(), 0);
        assert_eq!(
            fs::read_dir(host.dir.join(PANEL_BACKUP_SUBDIR))
                .unwrap()
                .count(),
            0
        );
    }

    #[tokio::test]
    async fn a_snapshot_that_cannot_be_read_whole_or_is_newer_changes_nothing() {
        let host = Host::new();
        let resolvers = paths::server_file(paths::RESOLVERS_FILE);
        host.write(&resolvers, "{}");
        let made = host.create().await.unwrap();
        host.write(&resolvers, r#"{"now":true}"#);
        let archive = host.archive(&made.file);
        let whole = fs::read(&archive).unwrap();

        fs::write(&archive, &whole[..whole.len() / 2]).unwrap();
        host.restore(&made.file).await.unwrap_err();

        let copy = host.dir.join("copy");
        let repack = |rel: &str, text: &str| {
            let _ = fs::remove_dir_all(&copy);
            fs::create_dir(&copy).unwrap();
            fs::write(&archive, &whole).unwrap();
            let (archive, copy) = (archive.to_str().unwrap(), copy.to_str().unwrap());
            tar(&["-xzf", archive, "-C", copy]);
            fs::write(Path::new(copy).join(rel), text).unwrap();
            tar(&["-czf", archive, "-C", copy, "."]);
        };
        repack("unknown.json", "{}");
        let err = host.restore(&made.file).await.unwrap_err().message;
        assert!(err.contains("unknown.json"), "{err}");

        repack(
            MANIFEST_MEMBER,
            r#"{"release":"999.0.0","createdAt":"2026-12-25T00:00:00.000Z"}"#,
        );
        let err = host.restore(&made.file).await.unwrap_err().message;
        assert!(err.contains("999.0.0"), "{err}");
        assert_eq!(
            fs::read_to_string(host.state.join(&resolvers)).unwrap(),
            r#"{"now":true}"#
        );
    }

    #[test]
    fn the_keep_counts_hold_for_the_snapshots_too() {
        let dir = TestDir::new("xpanel-panel-snapshot-keep");
        let control = dir.join(PANEL_BACKUP_SUBDIR);
        fs::create_dir_all(&control).unwrap();
        for day in 10..20 {
            let name = format!("xpanel-control-202612{day}T000000Z.tar.gz");
            fs::write(control.join(name), "x").unwrap();
        }
        let keep = Retention {
            daily: 3,
            weekly: 0,
            monthly: 0,
        };
        prune(&dir, keep);
        let left: Vec<String> = list_panel_backups(&dir)
            .unwrap()
            .into_iter()
            .map(|row| row.file)
            .collect();
        assert_eq!(left.len(), 3, "{left:?}");
        assert!(left[0].contains("20261219"), "{left:?}");
    }
}
