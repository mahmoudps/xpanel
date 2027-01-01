//! The copy a restore makes of what it is about to replace: the files of a site, databases, or
//! both, under the root-only `<backup root>/<user>/recovery/<id>/`. The restore removes it once it
//! succeeded or everything was put back. Whatever could not be put back stays in it, as all of it
//! does when the agent is killed, and `recover` puts it back later.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::backup_restore::{mariadb_dump_argv, postgres_dump_argv, root_writer_argv};
use crate::backups::file_sha256;
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::LinuxHostExecutor;
use crate::ports::{AccountRecord, DatabaseRecord, now_iso_utc};
use crate::transfer_tasks::with_open_folders;
use crate::website_backups::{
    DumpRecord, STORE_MARGIN_BYTES, TAR, cat_argv, create_argv, dd_argv, extract_argv, free_bytes,
    is_stamp, stamp,
};

const DIR: &str = "recovery";
const FILES: &str = "files.tar.gz";
const MANIFEST: &str = "manifest.json";
const TIMEOUT: Duration = Duration::from_secs(12 * 3600);
const ROOM_CHECK: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecoveryCopy {
    pub id: String,
    pub created_at: String,
    pub account_id: String,
    /// The folders whose files it holds, relative to the home.
    pub folders: Vec<String>,
    /// Folders of other sites inside them, which the restore left as they were.
    pub spared: Vec<String>,
    pub databases: Vec<DumpRecord>,
}

/// The folders of one site in the home of its account. Every command on them runs as the account;
/// a test has no `user` and runs them as itself.
#[derive(Clone, Copy)]
pub struct SiteFiles<'a> {
    pub home: &'a str,
    pub user: Option<&'a str>,
    pub uid: u32,
    pub folders: &'a [String],
    /// Folders of other sites inside this one: never emptied, copied or written.
    pub spared: &'a [String],
}

/// An error given before anything was changed.
fn unchanged(code: ErrorCode, message: impl Into<String>) -> XpanelError {
    xpanel_err_detail(code, message, &[("stateChanged", json!(false))])
}

/// `path` as a literal pattern of `find -path`.
fn literal(path: &str) -> String {
    path.chars().fold(String::new(), |mut out, c| {
        if matches!(c, '*' | '?' | '[' | ']' | '\\') {
            out.push('\\');
        }
        out.push(c);
        out
    })
}

impl SiteFiles<'_> {
    /// `argv` of tar without the folders of other sites.
    fn without_spared(&self, mut argv: Vec<String>) -> Vec<String> {
        if !self.spared.is_empty() {
            let mut skip = ["--anchored", "--no-wildcards"].map(str::to_owned).to_vec();
            skip.extend(self.spared.iter().map(|s| format!("--exclude={s}")));
            argv.splice(1..1, skip);
        }
        argv
    }

    /// `find` over the site's folders, not entering those of other sites.
    fn find(&self, test: &[&str]) -> Vec<String> {
        let mut argv = vec!["/usr/bin/find".to_owned()];
        argv.extend(self.folders.iter().map(|f| format!("{}/{f}", self.home)));
        for spared in self.spared {
            let path = literal(&format!("{}/{spared}", self.home));
            argv.extend(["-path", &path, "-prune", "-o"].map(str::to_owned));
        }
        argv.extend(test.iter().map(|s| (*s).to_owned()));
        argv
    }

    /// Whether the site's folders hold no file; folders without one do not count, since the panel
    /// itself makes the one a site serves.
    pub async fn hold_nothing(&self, executor: &LinuxHostExecutor) -> Result<bool> {
        let argv = self.find(&["!", "-type", "d", "-print", "-quit"]);
        let found = executor.run_command_as(&argv, self.user).await?;
        Ok(found.ok && found.stdout.is_empty())
    }

    /// Refuses a site with a folder the account can neither empty nor open for itself.
    pub async fn check_can_empty(&self, executor: &LinuxHostExecutor) -> Result<()> {
        let uid = self.uid.to_string();
        let argv = self.find(&[
            "-type",
            "d",
            "!",
            "-uid",
            &uid,
            "!",
            "-writable",
            "!",
            "-empty",
            "-print",
            "-quit",
        ]);
        let found = executor.run_command_as(&argv, self.user).await?;
        match found.stdout.lines().next() {
            Some(folder) => Err(unchanged(
                ErrorCode::PreconditionFailed,
                format!(
                    "the account cannot empty the folder {folder}, which another user owns; nothing was changed"
                ),
            )),
            None => Ok(()),
        }
    }

    /// Removes everything in the site's folders. A folder the account closed to itself, as some
    /// applications do with their settings, is opened first: its mode comes back with its files.
    pub async fn empty(&self, executor: &LinuxHostExecutor) -> Result<()> {
        let open = self.find(&[
            "-type",
            "d",
            "!",
            "-perm",
            "-u=rwx",
            "-exec",
            "/usr/bin/chmod",
            "u+rwx",
            "{}",
            ";",
        ]);
        let _ = executor.run_command_as(&open, self.user).await;
        let mut empty = vec!["/usr/bin/find".to_owned()];
        empty.extend(self.folders.iter().map(|f| format!("{}/{f}", self.home)));
        empty.extend(["-mindepth", "1"].map(str::to_owned));
        for spared in self.spared {
            // The folder, what is in it, and the folders that lead to it.
            let inside = format!("{}/*", literal(&format!("{}/{spared}", self.home)));
            empty.extend(["!", "-path", &inside].map(str::to_owned));
            for folder in Path::new(spared).ancestors() {
                let folder = literal(&format!("{}/{}", self.home, folder.display()));
                empty.extend(["!", "-path", &folder].map(str::to_owned));
            }
        }
        empty.push("-delete".to_owned());
        match executor.run_command_as(&empty, self.user).await {
            Ok(done) if done.ok => Ok(()),
            _ => Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                "the site folder could not be emptied",
            )),
        }
    }

    /// Before a merge: removes each link that stands where the backup has one of its `folders` (as
    /// [`check_whole`] answers them) and answers their names. tar would write through such a link,
    /// out of the site, or skip what is below it; what the link leads to stays as it is. The
    /// site's own folder may be a link, and so may one that leads to another site inside this one.
    pub async fn remove_links_at(
        &self,
        executor: &LinuxHostExecutor,
        folders: &str,
    ) -> Result<Vec<String>> {
        use std::os::unix::ffi::OsStrExt;
        let mut names = Vec::new();
        for folder in folders.lines() {
            let name = crate::cpanel_import::tar_unquote(folder.trim_end_matches('/'));
            let path = Path::new(&name);
            let of_the_site = self.folders.iter().any(|f| Path::new(f) == path);
            let of_others = |s: &String| path.starts_with(s) || Path::new(s).starts_with(path);
            if !of_the_site && !self.spared.iter().any(of_others) {
                names.extend(name.as_bytes());
                names.push(0);
            }
        }
        // In the archive's order, a folder before what is in it: nothing is reached through a link.
        let remove = [
            "/usr/bin/xargs",
            "-0",
            "/bin/sh",
            "-c",
            r#"cd "$0" || exit 255; for f do [ ! -L "$f" ] || { rm -- "$f" && printf '%s\0' "$f"; } || exit 255; done"#,
            self.home,
        ]
        .map(str::to_owned)
        .to_vec();
        let removed = executor
            .for_file_listing()
            .run_command_input(
                &with_open_folders(self.home, remove),
                self.user,
                Some(&names),
            )
            .await?;
        if !removed.ok {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                "links that lie where the archive has folders could not be removed",
            ));
        }
        Ok(removed
            .stdout
            .split_terminator('\0')
            .map(str::to_owned)
            .collect())
    }

    /// Puts the files of `archive` into the home, over an emptied site or merged into it; answers
    /// what tar printed.
    pub async fn put(
        &self,
        executor: &LinuxHostExecutor,
        archive: &Path,
        clean: bool,
    ) -> Result<String> {
        let mut extract = self.without_spared(extract_argv(self.home, !clean));
        if clean {
            self.empty(executor).await?;
        } else {
            extract = with_open_folders(self.home, extract);
        }
        executor
            .pipeline(
                &cat_argv(archive),
                None,
                &[0],
                &extract,
                self.user,
                Some(&["/usr/bin/cat".to_owned()]),
                TIMEOUT,
            )
            .await
            .map(|(printed, _)| printed)
    }
}

/// Reads an archive to its end, so a restore never starts from one that is cut or damaged.
/// Answers the names of its folders as tar prints them, one a line.
pub async fn check_whole(executor: &LinuxHostExecutor, archive: &Path) -> Result<String> {
    let list = [TAR, "--list", "--gzip", "--file=-"].map(str::to_owned);
    let folders = ["/usr/bin/sed", "-n", r"/\/$/p"].map(str::to_owned);
    executor
        .pipeline(
            &cat_argv(archive),
            None,
            &[0],
            &list,
            None,
            Some(&folders),
            TIMEOUT,
        )
        .await
        .map(|(folders, _)| folders)
        .map_err(|_| {
            unchanged(
                ErrorCode::PreconditionFailed,
                "the archive of this backup is damaged; nothing was changed",
            )
        })
}

/// Refuses dumps that are not the ones the backup made.
pub async fn check_dumps(dir: &Path, dumps: &[DumpRecord]) -> Result<()> {
    for d in dumps {
        let sha256 = file_sha256(&dump_file(dir, &d.name)).await;
        if sha256.ok().as_ref() != Some(&d.sha256) {
            return Err(unchanged(
                ErrorCode::PreconditionFailed,
                format!(
                    "the dump of the database {} is damaged; nothing was changed",
                    d.name
                ),
            ));
        }
    }
    Ok(())
}

pub fn dump_file(dir: &Path, database: &str) -> PathBuf {
    dir.join(format!("{database}.sql"))
}

/// Runs `work`, which writes `file` into the store, and stops it when no more than the margin is
/// left there: a dump can be larger than its database, whose size is all that is known before.
async fn within_room<T>(
    free: impl Fn() -> Option<u64>,
    work: impl Future<Output = Result<T>>,
) -> Result<T> {
    let mut work = std::pin::pin!(work);
    loop {
        if let Ok(done) = tokio::time::timeout(ROOM_CHECK, &mut work).await {
            return done;
        }
        if free().is_some_and(|free| free < STORE_MARGIN_BYTES) {
            return Err(unchanged(
                ErrorCode::LimitExceeded,
                "the backup store does not have enough free disk space",
            ));
        }
    }
}

pub async fn dump(
    executor: &LinuxHostExecutor,
    name: &str,
    engine: &str,
    file: &Path,
) -> Result<String> {
    let file_s = file.to_string_lossy().into_owned();
    let free = || free_bytes(file);
    if engine == "mariadb" {
        let argv = mariadb_dump_argv(crate::mariadb_ops::dump_args()?, name, Some(&file_s));
        let r = within_room(free, executor.run_command(&argv)).await?;
        if !r.ok {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("database {name} could not be dumped"),
            ));
        }
    } else {
        let (reader, writer) = (postgres_dump_argv(name), root_writer_argv(&file_s));
        let dumped = executor.run_pipeline(&reader, None, &writer, None, TIMEOUT);
        within_room(free, dumped).await?;
    }
    fs::set_permissions(file, fs::Permissions::from_mode(0o600)).map_err(|_| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("database {name} could not be dumped"),
        )
    })?;
    file_sha256(file).await
}

/// Loads what `reader` prints into a database of the account.
pub async fn load(
    executor: &LinuxHostExecutor,
    acc: &AccountRecord,
    databases: &[DatabaseRecord],
    name: &str,
    engine: &str,
    reader: &[String],
) -> Result<()> {
    if engine == "postgresql" {
        crate::postgres::load_into_database(executor, acc, databases, name, reader).await
    } else {
        crate::mariadb_ops::load_into_database(executor, acc, databases, name, name, reader, None)
            .await
            .map(|_| ())
    }
}

/// Makes a database of the account what `reader` prints and nothing else. A PostgreSQL load empties
/// the database itself; MariaDB would keep the tables the dump does not name.
pub async fn replace(
    executor: &LinuxHostExecutor,
    acc: &AccountRecord,
    databases: &[DatabaseRecord],
    name: &str,
    engine: &str,
    reader: &[String],
) -> Result<()> {
    if engine == "mariadb" {
        crate::mariadb_ops::empty(executor, acc, databases, name).await?;
    }
    load(executor, acc, databases, name, engine, reader).await
}

/// The bytes a database holds, or `None` when its server does not say.
pub async fn database_bytes(executor: &LinuxHostExecutor, name: &str, engine: &str) -> Option<u64> {
    let name = crate::postgres::lit(name);
    let said = if engine == "postgresql" {
        let sql = format!("SELECT pg_catalog.pg_database_size({name});");
        crate::postgres::psql(executor, &sql).await
    } else {
        let sql = format!(
            "SELECT COALESCE(SUM(DATA_LENGTH), 0) FROM information_schema.TABLES WHERE TABLE_SCHEMA = {name};"
        );
        executor.run_mariadb(&sql).await
    };
    said.ok()?.trim().parse().ok()
}

fn copies_dir(root: &Path, user: &str) -> PathBuf {
    root.join(user).join(DIR)
}

/// Copies the site's files, when there are any to replace, and the `databases` (name and engine).
/// Nothing is listed until all of it is written; `site_bytes` is the size of the files.
pub async fn make(
    executor: &LinuxHostExecutor,
    root: &Path,
    acc: &AccountRecord,
    site: Option<(SiteFiles<'_>, u64)>,
    databases: &[(String, String)],
) -> Result<(PathBuf, RecoveryCopy)> {
    use std::os::unix::fs::DirBuilderExt;
    let failed = || {
        unchanged(
            ErrorCode::PreconditionFailed,
            "a copy to go back to could not be made; nothing was changed",
        )
    };
    let mut need = site.map_or(0, |(_, bytes)| bytes);
    for (name, engine) in databases {
        need += database_bytes(executor, name, engine)
            .await
            .ok_or_else(failed)?;
    }
    if free_bytes(root).is_none_or(|free| free < need.saturating_add(STORE_MARGIN_BYTES)) {
        return Err(unchanged(
            ErrorCode::LimitExceeded,
            "the backup disk has no room for a copy to go back to; nothing was changed",
        ));
    }
    let id = stamp();
    let dir = copies_dir(root, &acc.account.username).join(&id);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .map_err(|_| failed())?;
    let made = async {
        if let Some((site, _)) = site {
            executor
                // GNU tar exits 1 when a file of a live site changed while it was read.
                .run_pipeline_accepting(
                    &site.without_spared(create_argv(site.home, site.folders)),
                    site.user,
                    &[0, 1],
                    &dd_argv(&dir.join(FILES)),
                    None,
                    TIMEOUT,
                )
                .await?;
        }
        let mut dumps = Vec::new();
        for (name, engine) in databases {
            let sha256 = dump(executor, name, engine, &dump_file(&dir, name)).await?;
            dumps.push(DumpRecord {
                name: name.clone(),
                engine: engine.clone(),
                sha256,
            });
        }
        let copy = RecoveryCopy {
            id,
            created_at: now_iso_utc(),
            account_id: acc.account.id.clone(),
            folders: site.map_or_else(Vec::new, |(s, _)| s.folders.to_vec()),
            spared: site.map_or_else(Vec::new, |(s, _)| s.spared.to_vec()),
            databases: dumps,
        };
        save(&dir, &copy)?;
        Ok::<_, XpanelError>(copy)
    }
    .await;
    match made {
        Ok(copy) => Ok((dir, copy)),
        Err(_) => {
            discard(&dir);
            Err(failed())
        }
    }
}

fn save(dir: &Path, copy: &RecoveryCopy) -> Result<()> {
    crate::state_store::atomic_write_json(&dir.join(MANIFEST), copy, 0o600)
}

/// Keeps in the copy only what is still needed from it: the files or not, and these databases.
pub fn keep_only(dir: &Path, mut copy: RecoveryCopy, files: bool, databases: &[String]) {
    if !files {
        copy.folders.clear();
        copy.spared.clear();
    }
    let gone: Vec<_> = copy
        .databases
        .extract_if(.., |d| !databases.contains(&d.name))
        .collect();
    // A manifest that could not be written still names all of it, so all of it stays.
    if save(dir, &copy).is_ok() {
        if !files {
            let _ = fs::remove_file(dir.join(FILES));
        }
        for d in gone {
            let _ = fs::remove_file(dump_file(dir, &d.name));
        }
    }
}

/// Removes a copy; its manifest first, so a part of one is never offered.
pub fn discard(dir: &Path) {
    let _ = fs::remove_file(dir.join(MANIFEST));
    if let Err(e) = fs::remove_dir_all(dir) {
        tracing::warn!(copy = %dir.display(), error = %e, "a copy in the backup store was not removed");
    }
}

fn read(dir: &Path) -> Option<RecoveryCopy> {
    let copy: RecoveryCopy = serde_json::from_slice(&fs::read(dir.join(MANIFEST)).ok()?).ok()?;
    (is_stamp(&copy.id) && dir.file_name()?.to_str()? == copy.id).then_some(copy)
}

fn copies_in(dir: &Path) -> Vec<(PathBuf, RecoveryCopy)> {
    let mut out: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Some((e.path(), read(&e.path())?)))
        .collect();
    out.sort_by(|a, b| b.1.created_at.cmp(&a.1.created_at));
    out
}

/// The copies kept for this account, newest first. A later account of the same name has none.
pub fn list(root: &Path, acc: &AccountRecord) -> Vec<(PathBuf, RecoveryCopy)> {
    let mut copies = copies_in(&copies_dir(root, &acc.account.username));
    copies.retain(|(_, c)| c.account_id == acc.account.id);
    copies
}

pub fn view(root: &Path, acc: &AccountRecord) -> Vec<Value> {
    list(root, acc)
        .into_iter()
        .map(|(dir, copy)| {
            let bytes: u64 = fs::read_dir(&dir)
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|e| e.metadata().ok())
                .map(|m| m.len())
                .sum();
            json!({
                "id": copy.id,
                "createdAt": copy.created_at,
                "bytes": bytes,
                "folders": copy.folders,
                "databases": copy.databases.iter().map(|d| &d.name).collect::<Vec<_>>(),
            })
        })
        .collect()
}

/// Removes the copies in `dir` that a stopped agent had not finished: they have no manifest.
pub fn discard_unfinished(dir: &Path) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let named = entry.file_name().to_str().is_some_and(is_stamp);
        if named && !entry.path().join(MANIFEST).exists() {
            discard(&entry.path());
        }
    }
}

/// The copies a stopped agent left, of every account. What it had not finished copying had not
/// been replaced yet, and is removed. Called before any restore runs.
pub fn left_behind(root: &Path) -> Vec<RecoveryCopy> {
    let mut left = Vec::new();
    for user in fs::read_dir(root).into_iter().flatten().flatten() {
        let dir = user.path().join(DIR);
        discard_unfinished(&dir);
        left.extend(copies_in(&dir).into_iter().map(|(_, copy)| copy));
    }
    left
}

/// What became of one database of a restore.
#[derive(Debug, PartialEq, Eq)]
pub enum Loaded {
    New,
    /// The load failed, and the database is as it was before.
    PutBack,
    /// The load failed, and so did putting the database back.
    Broken,
}

/// Loads a database; when that fails, loads its copy back.
pub async fn load_or_put_back(
    load: impl Future<Output = Result<()>>,
    put_back: impl Future<Output = Result<()>>,
) -> Loaded {
    let Err(e) = load.await else {
        return Loaded::New;
    };
    tracing::warn!(error = %e.message, "a database was not restored");
    match put_back.await {
        Ok(()) => Loaded::PutBack,
        Err(e) => {
            tracing::warn!(error = %e.message, "a database was not put back");
            Loaded::Broken
        }
    }
}

/// Why a restore whose databases did not all come back is not a success, with what became of each.
pub fn databases_failed(
    restored: &[String],
    failed: &[String],
    broken: &[String],
    id: Option<&str>,
) -> Option<String> {
    if failed.is_empty() {
        return None;
    }
    let done = if restored.is_empty() {
        String::new()
    } else {
        format!("databases restored: {}; ", restored.join(", "))
    };
    let names = failed.join(", ");
    Some(match id {
        Some(id) if !broken.is_empty() => format!(
            "{done}databases that did not come back: {names}; not put back as they were: {}, whose data from before the restore is kept in the recovery copy {id}",
            broken.join(", ")
        ),
        _ => format!(
            "{done}databases that did not come back: {names}; they are as they were before the restore"
        ),
    })
}

/// Puts everything of a kept copy back, and removes the copy once all of it is there.
pub async fn recover(
    executor: &LinuxHostExecutor,
    acc: &AccountRecord,
    user: Option<&str>,
    databases: &[DatabaseRecord],
    dir: &Path,
    copy: RecoveryCopy,
) -> Result<Value> {
    let archive = dir.join(FILES);
    let site = SiteFiles {
        home: &acc.account.home,
        user,
        uid: acc.account.uid,
        folders: &copy.folders,
        spared: &copy.spared,
    };
    check_dumps(dir, &copy.databases).await?;
    if !copy.folders.is_empty() {
        check_whole(executor, &archive).await?;
        site.check_can_empty(executor).await?;
        crate::job_progress::phase("files");
        site.put(executor, &archive, true).await.map_err(|_| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!(
                    "the site could not be put back whole; the recovery copy {} is kept",
                    copy.id
                ),
            )
        })?;
    }
    let names: Vec<String> = copy.databases.iter().map(|d| d.name.clone()).collect();
    let mut failed = Vec::new();
    if !names.is_empty() {
        crate::job_progress::phase("databases");
    }
    for d in &copy.databases {
        crate::job_progress::item(Some(&d.name));
        let reader = cat_argv(&dump_file(dir, &d.name));
        if replace(executor, acc, databases, &d.name, &d.engine, &reader)
            .await
            .is_err()
        {
            failed.push(d.name.clone());
        }
    }
    if !failed.is_empty() {
        let message = format!(
            "databases that could not be put back: {}; they are kept in the recovery copy {}",
            failed.join(", "),
            copy.id
        );
        keep_only(dir, copy, false, &failed);
        return Err(xpanel_err(ErrorCode::PreconditionFailed, message));
    }
    discard(dir);
    Ok(json!({ "folders": copy.folders, "restored": names }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_dump_stops_when_only_the_reserve_is_left() {
        let hour = async || {
            tokio::time::sleep(Duration::from_secs(3600)).await;
            Ok(())
        };
        let gib = 1 << 30;
        assert!(within_room(|| Some(gib), hour()).await.is_ok());
        assert!(within_room(|| None, hour()).await.is_ok());
        let left = std::cell::Cell::new(gib);
        let shrinking = || {
            left.set(left.get() - (100 << 20));
            Some(left.get())
        };
        let e = within_room(shrinking, hour()).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::LimitExceeded);
        assert!(left.get() > 100 << 20);
    }

    #[tokio::test]
    async fn a_database_that_did_not_come_back_is_never_a_success() {
        let ok = async || Ok(());
        let no = async || Err(xpanel_err(ErrorCode::PreconditionFailed, "loading failed"));
        assert_eq!(load_or_put_back(ok(), no()).await, Loaded::New);
        assert_eq!(load_or_put_back(no(), ok()).await, Loaded::PutBack);
        assert_eq!(load_or_put_back(no(), no()).await, Loaded::Broken);

        let (one, two) = ("alice_a".to_owned(), "alice_b".to_owned());
        let id = "20261216T000000Z-00000002";
        let failed = [one, two.clone()];
        assert_eq!(databases_failed(&[], &[], &[], Some(id)), None);
        let arabic = xpanel_core::translator(xpanel_core::Locale::Ar);
        for restored in [vec![], vec!["alice_c".to_owned()]] {
            for (broken, named) in [(vec![], false), (vec![two.clone()], true)] {
                let why = databases_failed(&restored, &failed, &broken, Some(id)).unwrap();
                let said = arabic.translation(&why).expect("it has its Arabic");
                assert!(!said.contains("databases"), "{said}");
                for text in [&why, &said] {
                    assert!(text.contains("alice_a, alice_b"), "{text}");
                    assert_eq!(text.contains("alice_c"), !restored.is_empty(), "{text}");
                    assert_eq!(text.contains(id), named, "{text}");
                }
            }
        }
    }
}
