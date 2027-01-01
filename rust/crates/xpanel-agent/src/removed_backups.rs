//! The archives of accounts that were deleted for good. They wait in a folder of their own, so a
//! later account of the same name neither lists nor continues them, until an administrator gives
//! them to the account that has the name now.

use std::fs;
use std::io;
use std::path::Path;

use serde::Serialize;
use xpanel_core::{ErrorCode, Result};

use crate::error::{xpanel_err, xpanel_err_detail};

/// Beside the folders of the accounts; no account can have this name.
const REMOVED_DIR: &str = "_removed";

/// The archives one removed account left.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemovedBackups {
    /// `<username>-<when they were set aside>`.
    pub folder: String,
    pub username: String,
    pub removed_at: String,
    pub archives: usize,
    pub bytes: u64,
}

/// Takes the archives of a removed account out of its name. An account without any is no failure.
pub fn set_aside(root: &Path, username: &str) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let from = root.join(username);
    if !from.try_exists()? {
        return Ok(());
    }
    let dir = root.join(REMOVED_DIR);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    fs::rename(
        from,
        dir.join(format!("{username}-{}", crate::ports::now_compact_stamp())),
    )
}

/// Sets aside the archives under each name `has_account` does not know: those of an account whose
/// removal did not get that far. Answers the names.
pub fn set_aside_unowned(root: &Path, has_account: impl Fn(&str) -> bool) -> Vec<String> {
    fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| crate::ports::is_valid_username(name) && !has_account(name))
        .filter(|name| match set_aside(root, name) {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!(username = name, error = %e, "archives without an account stay under its name");
                false
            }
        })
        .collect()
}

/// The archives that wait, the newest removal first.
pub fn list(root: &Path) -> Vec<RemovedBackups> {
    let mut found: Vec<RemovedBackups> = fs::read_dir(root.join(REMOVED_DIR))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let folder = entry.file_name().into_string().ok()?;
            let (username, _) = folder.split_once('-')?;
            let sizes: Vec<u64> = fs::read_dir(entry.path())
                .ok()?
                .flatten()
                .filter(|file| {
                    file.file_name().to_str().is_some_and(|name| {
                        crate::backups::is_valid_account_backup_name(username, name)
                    })
                })
                .filter_map(|file| Some(file.metadata().ok()?.len()))
                .collect();
            Some(RemovedBackups {
                username: username.to_owned(),
                removed_at: crate::backup_restore::archive_created_at(&folder)?,
                archives: sizes.len(),
                bytes: sizes.iter().sum(),
                folder,
            })
        })
        .collect();
    found.sort_by(|a, b| b.removed_at.cmp(&a.removed_at));
    found
}

/// Gives the archives in `folder` to the account that has their name now. An archive that account
/// already has under the same name stays its own, and the other one stays where it waits.
pub fn give_back(
    root: &Path,
    folder: &str,
    has_account: impl Fn(&str) -> bool,
) -> Result<RemovedBackups> {
    let found = list(root)
        .into_iter()
        .find(|waiting| waiting.folder == folder)
        .ok_or_else(|| {
            xpanel_err_detail(
                ErrorCode::NotFound,
                "no archives of a removed account wait under this name",
                &[("stateChanged", serde_json::json!(false))],
            )
        })?;
    if !has_account(&found.username) {
        return Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            format!(
                "create the account {} first; its archives go to the account of that name",
                found.username
            ),
            &[("stateChanged", serde_json::json!(false))],
        ));
    }
    merge(
        &root.join(REMOVED_DIR).join(folder),
        &root.join(&found.username),
    )
    .map_err(|e| {
        xpanel_err(
            ErrorCode::ServiceUnavailable,
            format!("the archives were only partly given back: {e}"),
        )
    })?;
    Ok(found)
}

/// Moves what `from` holds into `to`, entry by entry where `to` is there already.
pub(crate) fn merge(from: &Path, to: &Path) -> io::Result<()> {
    if !to.try_exists()? {
        return fs::rename(from, to);
    }
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let (held, into) = (entry.path(), to.join(entry.file_name()));
        if !into.try_exists()? || (held.is_dir() && into.is_dir()) {
            merge(&held, &into)?;
        }
    }
    match fs::remove_dir(from) {
        Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty => Ok(()),
        done => done,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARCHIVE: &str = "xpanel-backup-alice-20261213T020000Z-full.tar.gz";

    #[test]
    fn a_new_account_sees_the_archives_of_a_removed_one_only_when_they_are_given_to_it() {
        let root = crate::test_dir::TestDir::new("xpanel-removed-backups");
        let mut account = crate::staging::tests::account();
        account.account.uid = 20_003;
        let listed = || {
            crate::backups::list_account_backups(&root, &account)
                .unwrap()
                .len()
        };
        let own = root.join("alice");
        fs::create_dir_all(own.join("website/d1")).unwrap();
        fs::write(own.join(ARCHIVE), "old").unwrap();
        assert_eq!(listed(), 1);

        set_aside(&root, "alice").unwrap();
        set_aside(&root, "alice").unwrap();
        assert_eq!(listed(), 0);
        let waiting = list(&root);
        assert_eq!(waiting.len(), 1);
        assert_eq!((waiting[0].archives, waiting[0].bytes), (1, 3));
        assert_eq!(waiting[0].username, "alice");

        // The new account has archives of its own by the time the administrator asks.
        fs::create_dir_all(own.join("website/d2")).unwrap();
        fs::write(
            own.join("xpanel-backup-alice-20261220T020000Z.tar.gz"),
            "new",
        )
        .unwrap();
        let folder = &waiting[0].folder;
        let err = give_back(&root, folder, |_| false).unwrap_err();
        assert_eq!(err.code, ErrorCode::PreconditionFailed);
        assert_eq!(listed(), 1);
        give_back(&root, folder, |name| name == "alice").unwrap();
        assert_eq!(listed(), 2);
        assert!(own.join("website/d1").is_dir() && own.join("website/d2").is_dir());
        assert_eq!(list(&root), []);
        let gone = give_back(&root, "../alice", |_| true).unwrap_err();
        assert_eq!(gone.code, ErrorCode::NotFound);
    }

    #[test]
    fn archives_under_a_name_without_an_account_are_set_aside() {
        let root = crate::test_dir::TestDir::new("xpanel-unowned-backups");
        for folder in ["alice", "bob", crate::backups::PANEL_BACKUP_SUBDIR] {
            fs::create_dir(root.join(folder)).unwrap();
        }
        assert_eq!(set_aside_unowned(&root, |name| name == "alice"), ["bob"]);
        assert!(root.join("alice").is_dir());
        assert!(root.join(crate::backups::PANEL_BACKUP_SUBDIR).is_dir());
        assert!(!root.join("bob").exists());
    }
}
