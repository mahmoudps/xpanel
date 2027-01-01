//! Snapshots of the panel itself, `_control/xpanel-control-<stamp>.tar.*`: the state files as they
//! stand between two changes, a copy of the control database taken right after them, and the
//! release that made it. A snapshot gets its name only when it is whole, and its state files come
//! back as one change or not at all.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use xpanel_core::{ErrorCode, Result};
use xpanel_state::paths::AccountSetting;
use xpanel_state::{StateFile, StateStore, paths, read_copy};

use crate::backup_transport::{RemoteArchive, Stored};
use crate::backups::{
    AccountBackupArchive, ArchiveContent, ArchiveLink, PANEL_BACKUP_SUBDIR, Retention,
    archive_room, is_valid_control_snapshot_name, list_panel_backups, plan_retention,
    publish_archive, tar_compression_flag, write_archive,
};
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::LinuxHostExecutor;
use crate::ports::{AgentDbPort, now_iso_utc};
use crate::reconciler::HostReconciler;
use crate::recovery_key::KeyStore;

/// The copy of the control database in a snapshot. The panel never restores it by itself: it
/// holds the sign-ins, which only the server's own `server.secret` can read.
pub const DATABASE_MEMBER: &str = "control.db";
const MANIFEST_MEMBER: &str = "snapshot.json";
/// The files of [`CARRIED`], encrypted with the recovery key. A server without a saved key makes
/// its snapshots without this part.
const SEALED_MEMBER: &str = "server.tar.age";
/// Its name while it is open.
const SERVER_TAR: &str = "server.tar";
/// The sha256 of every other file of the snapshot, within the encrypted part: whoever can write to
/// the destination can neither change the state files nor put others in their place.
const DIGESTS_MEMBER: &str = "snapshot.sha256";
/// Where the changes of user names are kept, which tell whose an old archive is.
const RENAMES: &str = "var/lib/xpanel/account-renames.json";
/// What a replacement server needs beside the state files: the secret that opens the stored
/// sign-ins, the certificates, the keys that sign mail, those of the backup destinations and the
/// earlier names of the accounts. The agent's token, the panel's own certificate and the database
/// administrator belong to a machine and stay with it.
const CARRIED: [&str; 8] = [
    "etc/xpanel/server.secret",
    "etc/xpanel/ssl",
    "etc/xpanel/acme/sites",
    "etc/xpanel/backup-credentials.json",
    "etc/xpanel/backup-keys",
    "etc/opendkim/keys",
    "var/lib/xpanel/backup-known-hosts",
    RENAMES,
];
/// Those of [`CARRIED`] the new server has some of its own of.
const DESTINATION_FILES: [&str; 3] = [
    "etc/xpanel/backup-credentials.json",
    "etc/xpanel/backup-keys",
    "var/lib/xpanel/backup-known-hosts",
];
/// The certificate of the machine itself.
const OWN_CERTIFICATE: &str = "etc/xpanel/ssl/default";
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

/// Where the files beside the state are.
#[derive(Debug, Clone)]
pub struct ServerFiles {
    pub root: PathBuf,
    pub keys: KeyStore,
}

impl ServerFiles {
    pub fn host() -> Self {
        Self {
            root: "/".into(),
            keys: KeyStore::host(),
        }
    }

    /// Encrypts the carried files into the snapshot in `stage`.
    async fn seal(&self, executor: &LinuxHostExecutor, stage: &Path) -> Result<()> {
        let key = match self.keys.saved() {
            Ok(key) => key,
            Err(e) => {
                tracing::info!(why = %e.message, "the panel snapshot holds no server files");
                return Ok(());
            }
        };
        let from = stage.to_owned();
        let sums = blocking(move || digests(&from)).await?;
        crate::state_store::atomic_write_json(&stage.join(DIGESTS_MEMBER), &sums, 0o600)?;
        let there = |rel: &&str| self.root.join(rel).exists();
        let (plain, sealed) = (stage.join(SERVER_TAR), stage.join(SEALED_MEMBER));
        let argv = [
            "/usr/bin/tar".to_owned(),
            "--create".to_owned(),
            format!("--file={}", plain.display()),
            format!("--directory={}", self.root.display()),
            format!("--exclude={OWN_CERTIFICATE}"),
        ];
        let carried = CARRIED.iter().copied().filter(there).map(str::to_owned);
        let argv = argv.into_iter().chain(carried).chain([
            format!("--directory={}", stage.display()),
            DIGESTS_MEMBER.to_owned(),
        ]);
        if !executor.run_command(&argv.collect::<Vec<_>>()).await?.ok {
            return Err(failed("failed reading the server files", "tar"));
        }
        fs::remove_file(stage.join(DIGESTS_MEMBER))
            .map_err(|e| failed("failed encrypting the server files", e))?;
        blocking(move || {
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&sealed)
                .and_then(|_| key.encrypt(&plain, &sealed))
                .and_then(|()| fs::remove_file(&plain))
                .map_err(|e| failed("failed encrypting the server files", e))
        })
        .await
    }
}

/// The sha256 of each file of the snapshot in `stage` but the encrypted part. Anything that is
/// neither a file nor a folder has no place in one.
fn digests(stage: &Path) -> Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    let mut dirs = vec![stage.to_owned()];
    while let Some(dir) = dirs.pop() {
        let entries = fs::read_dir(&dir).map_err(|e| failed("failed reading the snapshot", e))?;
        for entry in entries {
            let entry = entry.map_err(|e| failed("failed reading the snapshot", e))?;
            let path = entry.path();
            let rel = path.strip_prefix(stage).unwrap_or(&path);
            let rel = rel.to_string_lossy().into_owned();
            let kind = entry.file_type().ok();
            // What a transfer left is not unpacked again.
            let transfer = rel.strip_prefix(paths::TRANSFERS_DIR);
            if [SEALED_MEMBER, SERVER_TAR].contains(&rel.as_str())
                || transfer.is_some_and(|rest| rest.matches('/').count() > 1)
            {
                continue;
            }
            if kind.is_some_and(|k| k.is_dir()) {
                dirs.push(path);
            } else if kind.is_some_and(|k| k.is_file()) {
                let mut file =
                    fs::File::open(&path).map_err(|e| failed("failed reading the snapshot", e))?;
                out.insert(rel, crate::cpanel_import::sha256_of(&mut file)?.1);
            } else {
                return Err(changed_there(&rel));
            }
        }
    }
    Ok(out)
}

fn changed_there(what: &str) -> xpanel_core::XpanelError {
    unchanged(
        ErrorCode::PreconditionFailed,
        format!("the snapshot is not as this panel made it: {what} was changed after it was made"),
    )
}

/// A snapshot, unpacked. Its folder goes with it.
pub(crate) struct Unpacked {
    stage: Stage,
    /// The release that made it, and when; a snapshot of an early release does not say.
    pub release: Option<String>,
    pub created_at: Option<String>,
}

impl Unpacked {
    pub fn store(&self) -> StateStore {
        StateStore::from_root(&self.stage.0)
    }

    pub fn database(&self) -> PathBuf {
        self.stage.0.join(DATABASE_MEMBER)
    }

    pub fn holds_server_files(&self) -> bool {
        self.stage.0.join(SEALED_MEMBER).is_file()
    }

    /// Decrypts the server files beside the state files, and proves with them that every file of
    /// the snapshot is the one that was made with them.
    async fn open_server_files(
        &self,
        executor: &LinuxHostExecutor,
        keys: &KeyStore,
    ) -> Result<PathBuf> {
        let (sealed, plain) = (
            self.stage.0.join(SEALED_MEMBER),
            self.stage.0.join(SERVER_TAR),
        );
        let key = keys.saved()?;
        let into = plain.clone();
        blocking(move || {
            let made = fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&into);
            made.and_then(|_| key.decrypt(fs::File::open(&sealed)?, &into))
                .map_err(|_| {
                    unchanged(
                        ErrorCode::PreconditionFailed,
                        "the recovery key of this server does not open the snapshot; it was made with another key",
                    )
                })
        })
        .await?;
        let argv = ["/usr/bin/tar", "--list", "--quoting-style=literal"].map(str::to_owned);
        let argv = argv
            .into_iter()
            .chain([format!("--file={}", plain.display())]);
        // A server of many accounts has more names than a command may answer with otherwise.
        let executor = &executor.for_file_listing();
        let listed = executor.run_command(&argv.collect::<Vec<_>>()).await?;
        if !listed.ok {
            return Err(failed("failed reading the server files", "tar"));
        }
        if let Some(stranger) = listed.stdout.lines().find(|name| !is_carried(name)) {
            return Err(changed_there(stranger));
        }
        let sums = member(executor, &plain, DIGESTS_MEMBER).await?;
        let made: BTreeMap<String, String> = sums
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .ok_or_else(|| changed_there(DIGESTS_MEMBER))?;
        let stage = self.stage.0.clone();
        let here = blocking(move || digests(&stage)).await?;
        let mut names = made.keys().chain(here.keys());
        match names.find(|name| made.get(*name) != here.get(*name)) {
            Some(name) => Err(changed_there(name)),
            None => Ok(plain),
        }
    }

    /// Proves that the recovery key opens the server files and that the snapshot is the one made
    /// with them. Answers the changes of user names on that server.
    pub async fn check_server_files(
        &self,
        executor: &LinuxHostExecutor,
        keys: &KeyStore,
    ) -> Result<Option<Vec<u8>>> {
        let plain = self.open_server_files(executor, keys).await?;
        let renames = member(executor, &plain, RENAMES).await;
        fs::remove_file(plain).map_err(|e| failed("failed removing the opened server files", e))?;
        renames
    }

    /// Puts the server files in place under `files.root`, but for those of the destinations: this
    /// server has some of its own, so they stay under the folder this answers.
    pub async fn put_server_files(
        &self,
        executor: &LinuxHostExecutor,
        files: &ServerFiles,
    ) -> Result<PathBuf> {
        let plain = self.open_server_files(executor, &files.keys).await?;
        let apart = self.stage.0.join("credentials");
        fs::create_dir_all(&apart).map_err(|e| failed("failed opening the server files", e))?;
        let run = |into: &Path, chosen: Vec<String>| {
            let mut argv = vec![
                "/usr/bin/tar".to_owned(),
                "--extract".to_owned(),
                format!("--file={}", plain.display()),
                format!("--directory={}", into.display()),
                "--preserve-permissions".to_owned(),
            ];
            argv.extend(chosen);
            async move { executor.run_command(&argv).await }
        };
        let but = DESTINATION_FILES.iter().chain(&[DIGESTS_MEMBER]);
        let but = but.map(|rel| format!("--exclude={rel}")).collect();
        let all = run(&files.root, but).await?;
        // A server without destinations has none of these, which tar reports as an error.
        let mut only = vec!["--".to_owned()];
        only.extend(DESTINATION_FILES.map(str::to_owned));
        let _ = run(&apart, only).await?;
        let _ = fs::remove_file(&plain);
        if !all.ok {
            return Err(failed("failed putting the server files in place", "tar"));
        }
        Ok(apart)
    }
}

/// Whether the encrypted part may hold a file of this name.
fn is_carried(name: &str) -> bool {
    let of = |rel: &&str| {
        name.strip_prefix(rel)
            .is_some_and(|r| r.is_empty() || r.starts_with('/'))
    };
    name == DIGESTS_MEMBER || CARRIED.iter().any(of) && !name.split('/').any(|p| p == "..")
}

/// What the archive `tar` holds as `name`.
async fn member(executor: &LinuxHostExecutor, tar: &Path, name: &str) -> Result<Option<Vec<u8>>> {
    let file = format!("--file={}", tar.display());
    let argv = [
        "/usr/bin/tar",
        "--extract",
        "--to-stdout",
        &file,
        "--",
        name,
    ];
    executor
        .run_command_bytes(&argv.map(str::to_owned), None)
        .await
}

/// Which files a restore writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// Those that are missing now.
    Missing,
    /// All of them.
    All,
    /// All of them, on a server that takes the place of the one the snapshot is of. An account that
    /// was in the Trash there stays out.
    Server,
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
    server: &ServerFiles,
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
    server.seal(executor, &stage.0).await?;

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
        write_archive(executor, &content, &reader, None, &[0], &part).await?;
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
            stored: Stored::Plain,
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
fn check_release(made: Option<&str>, running: &str) -> Result<()> {
    let version = xpanel_state::update_policy::version;
    match made {
        Some(made) if version(made) > version(running) => Err(unchanged(
            ErrorCode::PreconditionFailed,
            format!(
                "the snapshot was made by xPanel {made}; update this server to that release first"
            ),
        )),
        _ => Ok(()),
    }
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

/// Whether `file` is the plan or feature list `id`.
fn is_of(file: &StateFile, id: &str) -> bool {
    file.rel.ends_with(&format!("/{id}.json"))
}

/// Takes away the plans and feature lists this server came with, which the lost one did not have:
/// a plan of the same name would make the two sets one that no part of the panel accepts.
fn end_own_catalogue(store: &StateStore, restore: &[StateFile]) -> Result<()> {
    let opts = Default::default();
    let own = |id: &str| !restore.iter().any(|f| is_of(f, id));
    for plan in store.list_plans(None)?.iter().filter(|p| own(&p.id)) {
        store.delete_plan(&plan.id, &opts)?;
    }
    let kept: BTreeSet<String> = (store.list_plans(None)?.into_iter())
        .map(|p| p.feature_list_id)
        .collect();
    for list in store.list_feature_lists(None)? {
        if own(&list.id) && !kept.contains(&list.id) {
            store.delete_feature_list(&list.id, &opts)?;
        }
    }
    Ok(())
}

/// Gives a plan that comes back another name where a plan made since then has its own.
fn name_plans_apart(store: &StateStore, restore: &mut [StateFile]) -> Result<()> {
    let here = store.list_plans(None)?;
    let mut taken: BTreeSet<String> = (here.iter())
        .filter(|p| !restore.iter().any(|f| is_of(f, &p.id)))
        .map(|p| p.name.to_ascii_lowercase())
        .collect();
    for file in restore.iter_mut().filter(|f| f.rel.contains("/plans/")) {
        let Ok(mut plan) = serde_json::from_slice::<serde_json::Value>(&file.bytes) else {
            continue;
        };
        let Some(name) = plan["name"].as_str().map(str::to_owned) else {
            continue;
        };
        let free = std::iter::once(name.clone())
            .chain((2..).map(|n| format!("{} {n}", name.chars().take(58).collect::<String>())))
            .find(|n| !taken.contains(&n.to_ascii_lowercase()))
            .expect("one number is free");
        taken.insert(free.to_ascii_lowercase());
        if free != name {
            plan["name"] = free.into();
            file.bytes = format!("{plan:#}\n").into_bytes();
        }
    }
    Ok(())
}

/// Unpacks the snapshot `file`, once it is known that this release can read it.
pub(crate) async fn unpack(
    executor: &LinuxHostExecutor,
    root: &Path,
    file: &str,
) -> Result<Unpacked> {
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
    let manifest = stage.0.join(MANIFEST_MEMBER);
    // A snapshot without the record holds state files only.
    let made: Option<SnapshotManifest> = crate::state_store::read_json_if_exists(&manifest)?;
    let (release, created_at) = made.map(|m| (m.release, m.created_at)).unzip();
    check_release(release.as_deref(), &xpanel_os::panel_release::version())?;
    Ok(Unpacked {
        stage,
        release,
        created_at,
    })
}

/// Puts the state files of a snapshot back and applies them. The copy of the database and the
/// server files in it stay where they are.
pub async fn restore_panel_snapshot(
    executor: &LinuxHostExecutor,
    state_dir: &Path,
    reconciler: &HostReconciler,
    root: &Path,
    file: &str,
    scope: Scope,
    actor: &str,
) -> Result<serde_json::Value> {
    let unpacked = unpack(executor, root, file).await?;
    for apart in [DATABASE_MEMBER, SEALED_MEMBER, MANIFEST_MEMBER] {
        fs::remove_file(unpacked.stage.0.join(apart)).ok();
    }
    let overwrite = scope != Scope::Missing;
    let (store, copy) = (StateStore::from_root(state_dir), unpacked.stage.0.clone());
    let (total, restored, skipped, without_files, schedule_off) = blocking(move || {
        let mut files = read_copy(&copy)?;
        if scope == Scope::Server {
            let there = StateStore::from_root(&copy).list_stored_accounts(None)?;
            let trashed: BTreeSet<String> = there
                .into_iter()
                .filter(|a| a.trash.is_some())
                .map(|a| a.username)
                .collect();
            files.retain(|f| paths::account_of(&f.rel).is_none_or(|name| !trashed.contains(name)));
        }
        let total = files.len();
        let (skipped, mut restore): (Vec<_>, Vec<_>) = files
            .into_iter()
            .partition(|f| !overwrite && store.root().join(&f.rel).exists());
        let restored = restore.len();
        let without_files = hold_tasks(store.root(), &mut restore);
        let schedule_off = without_files && hold_schedule(store.root(), &mut restore)?;
        if scope == Scope::Server {
            end_own_catalogue(&store, &restore)?;
        } else {
            name_plans_apart(&store, &mut restore)?;
        }
        store.restore_files(restore)?;
        let skipped: Vec<String> = skipped.into_iter().map(|f| f.rel).collect();
        Ok((total, restored, skipped, without_files, schedule_off))
    })
    .await?;
    drop(unpacked);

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
            create_panel_backup(
                &self.executor,
                &*self.db,
                &self.dir,
                &self.state,
                &self.files(),
            )
            .await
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
                Scope::All,
                "root",
            )
            .await
        }

        /// The rest of the server, as folders of the test.
        fn files(&self) -> ServerFiles {
            ServerFiles {
                root: self.dir.join("host"),
                keys: KeyStore::at(&self.dir.join("host/etc/xpanel")),
            }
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
    async fn the_server_files_leave_only_encrypted_and_come_back_with_the_key() {
        let host = Host::new();
        let files = host.files();
        let (secret, own, profiles) = (
            "etc/xpanel/server.secret",
            "etc/xpanel/ssl/default/key.pem",
            "etc/xpanel/backup-credentials.json",
        );
        for rel in [secret, own, profiles, "etc/xpanel/agent.token"] {
            let path = files.root.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, format!("of {rel}")).unwrap();
        }
        let members = |file: &str| tar(&["-tzf", host.archive(file).to_str().unwrap()]);
        let before = host.create().await.unwrap();
        assert!(!members(&before.file).contains("server.tar"), "no key yet");
        // The next one may be made in the same second, under the same name.
        fs::remove_file(host.archive(&before.file)).unwrap();

        let keys = crate::recovery_key::tests::saved_store(&files.root.join("etc/xpanel"));
        let made = host.create().await.unwrap();
        let listed = members(&made.file);
        assert!(listed.contains(SEALED_MEMBER), "{listed}");
        assert!(!listed.contains("server.tar\n") && !listed.contains("etc/"));

        let open = unpack(&host.executor, &host.dir, &made.file).await.unwrap();
        assert!(open.holds_server_files());
        let elsewhere = host.dir.join("another");
        fs::create_dir(&elsewhere).unwrap();
        let stranger = crate::recovery_key::tests::saved_store(&elsewhere);
        let executor = &host.executor;
        assert!(open.check_server_files(executor, &stranger).await.is_err());
        open.check_server_files(executor, &keys).await.unwrap();

        // Whoever holds the destination cannot change, add or leave out a file.
        let stage = open.stage.0.clone();
        let settings = stage.join("server/planted.json");
        let refused = async || {
            open.check_server_files(executor, &keys)
                .await
                .unwrap_err()
                .message
        };
        fs::create_dir_all(settings.parent().unwrap()).unwrap();
        fs::write(&settings, "{}").unwrap();
        assert!(refused().await.contains("server/planted.json"));
        fs::remove_file(&settings).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", &settings).unwrap();
        assert!(refused().await.contains("server/planted.json"));
        fs::remove_file(&settings).unwrap();
        let database = fs::read(stage.join(DATABASE_MEMBER)).unwrap();
        fs::write(stage.join(DATABASE_MEMBER), "of another").unwrap();
        assert!(refused().await.contains(DATABASE_MEMBER));
        fs::remove_file(stage.join(DATABASE_MEMBER)).unwrap();
        assert!(refused().await.contains(DATABASE_MEMBER));
        fs::write(stage.join(DATABASE_MEMBER), database).unwrap();
        open.check_server_files(executor, &keys).await.unwrap();
        assert!(is_carried("etc/xpanel/ssl/a.pem") && is_carried(RENAMES));
        assert!(!is_carried("etc/xpanel/sslx") && !is_carried("etc/xpanel/ssl/../../passwd"));

        let root = host.dir.join("new");
        fs::create_dir(&root).unwrap();
        let there = ServerFiles {
            root: root.clone(),
            keys,
        };
        let apart = open.put_server_files(&host.executor, &there).await.unwrap();
        let text = |p: PathBuf| fs::read_to_string(p).unwrap();
        assert_eq!(text(root.join(secret)), format!("of {secret}"));
        assert_eq!(text(apart.join(profiles)), format!("of {profiles}"));
        for stays in [own, profiles, "etc/xpanel/agent.token"] {
            assert!(!root.join(stays).exists(), "{stays}");
        }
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
    fn a_plan_that_comes_back_never_shares_a_name_with_another() {
        let opts = Default::default();
        let catalogue = |dir: &Path| {
            let store = StateStore::from_root(dir);
            let list = serde_json::json!({ "name": "All", "ownerId": null, "disabled": [] });
            let list =
                (store.create_feature_list(&serde_json::from_value(list).unwrap(), &opts)).unwrap();
            let plan = serde_json::json!({
                "name": "Trial", "ownerId": null, "featureListId": list.id, "shell": "none",
                "dedicatedIp": false, "defaultMailboxQuotaMb": "unlimited",
                "resources": {
                    "diskMb": "unlimited", "bandwidthMbMonth": "unlimited", "ioReadBps": "unlimited",
                    "ioWriteBps": "unlimited", "ioReadIops": "unlimited", "ioWriteIops": "unlimited",
                    "memoryMb": "unlimited", "maxProcesses": "unlimited", "cpuPercent": "unlimited",
                },
                "caps": {
                    "addonDomains": 1, "aliasDomains": 1, "subdomains": 1, "mailboxes": 1, "forwarders": 1,
                    "mailingLists": 1, "ftpAccounts": 1, "databases": 1, "phpWorkers": 1,
                },
            });
            let plan = store.create_plan(&serde_json::from_value(plan).unwrap(), &opts);
            (store, plan.unwrap().id)
        };
        let dir = TestDir::new("xpanel-panel-snapshot-plans");
        for side in ["lost", "here", "new"] {
            fs::create_dir_all(dir.join(side)).unwrap();
        }
        let (_, lost) = catalogue(&dir.join("lost"));
        let brought = || {
            let mut files = read_copy(&dir.join("lost")).unwrap();
            files.retain(|f| f.rel.contains("/plans/") || f.rel.contains("/feature-lists/"));
            assert_eq!(files.len(), 2);
            files
        };
        let names = |store: &StateStore| -> Vec<(String, bool)> {
            let plans = store.list_plans(None).unwrap();
            plans.into_iter().map(|p| (p.name, p.id == lost)).collect()
        };

        // A server that goes on: both plans stay, twice in a row.
        let (here, _) = catalogue(&dir.join("here"));
        for _ in 0..2 {
            let mut files = brought();
            name_plans_apart(&here, &mut files).unwrap();
            here.restore_files(files).unwrap();
            assert_eq!(
                names(&here),
                [("Trial".to_owned(), false), ("Trial 2".to_owned(), true)]
            );
        }
        // A server in the place of the lost one: its own go.
        let (new, _) = catalogue(&dir.join("new"));
        for _ in 0..2 {
            end_own_catalogue(&new, &brought()).unwrap();
            new.restore_files(brought()).unwrap();
            assert_eq!(names(&new), [("Trial".to_owned(), true)]);
            assert_eq!(new.list_feature_lists(None).unwrap().len(), 1);
        }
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
