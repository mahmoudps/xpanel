//! The files of an account's containers in its backups. A database container writes them as one of
//! the account's sub-ids, which only the account's own user namespace can read or give back.

use std::path::Path;
use std::time::Duration;

use xpanel_core::{ErrorCode, Result};

use crate::account_runtime::PODMAN;
use crate::error::xpanel_err;
use crate::executor::LinuxHostExecutor;
use crate::ports::AccountRecord;

const STORAGE: &str = ".local/share/containers/storage";

/// The parts of rootless Podman storage a backup leaves out: layers of both storage drivers an
/// account can have, container state and caches.
const REBUILT: [&str; 12] = [
    "overlay",
    "overlay-containers",
    "overlay-images",
    "overlay-layers",
    "vfs",
    "vfs-containers",
    "vfs-images",
    "vfs-layers",
    "libpod",
    "db.sql",
    "cache",
    "tmp",
];

/// Where containers keep data, below the home: the folders of stacks and the named volumes.
pub(crate) const FOLDERS: [&str; 2] = ["containers", ".local/share/containers/storage/volumes"];

/// What Podman builds again from the image, below `home`. Its overlay work folders are unreadable
/// even to the account.
pub(crate) fn rebuilt(home: &str) -> impl Iterator<Item = String> {
    REBUILT
        .iter()
        .map(move |part| format!("{home}/{STORAGE}/{part}"))
}

/// Whether the archive member `path` is data of a container.
pub(crate) fn holds(path: &str) -> bool {
    let path = path.strip_prefix("./").unwrap_or(path);
    FOLDERS.iter().any(|folder| {
        path.strip_prefix(folder)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

/// Whether the home holds containers: Podman's own database of them names their storage by its full
/// path, so they do not start under another home.
pub(crate) fn has_containers(home: &str) -> bool {
    let storage = Path::new(home).join(STORAGE);
    ["db.sql", "libpod/bolt_state.db"]
        .iter()
        .any(|database| storage.join(database).exists())
}

fn has_storage(home: &str) -> bool {
    Path::new(PODMAN).exists() && Path::new(home).join(STORAGE).is_dir()
}

/// `argv` as the account, and the user the executor runs it as. An account with containers runs it
/// in its own user namespace, which Podman enters for it.
pub(crate) fn as_account(
    account: &AccountRecord,
    argv: Vec<String>,
    limit: Duration,
) -> Result<(Vec<String>, Option<&str>)> {
    if has_storage(&account.account.home) {
        return Ok((
            crate::ctr_workspace::in_namespace(account, &argv, limit)?,
            None,
        ));
    }
    Ok((argv, Some(&account.account.username)))
}

/// Whether the files of containers in `archive` can take their owners back: it was read in the
/// user namespace, where the home belongs to id 0, and this account has one.
pub(crate) async fn keeps_owners(
    executor: &LinuxHostExecutor,
    account: &AccountRecord,
    archive: &Path,
    flag: &str,
) -> Result<bool> {
    if !has_storage(&account.account.home) {
        return Ok(false);
    }
    let argv = [
        "/usr/bin/tar",
        "--list",
        "--verbose",
        "--numeric-owner",
        flag,
        &format!("--file={}", archive.display()),
        "--occurrence=1",
        "--no-recursion",
        "./",
    ]
    .map(str::to_owned);
    let listed = executor.run_command(&argv).await?;
    Ok(listed.ok && home_is_id_zero(&listed.stdout))
}

fn home_is_id_zero(listing: &str) -> bool {
    listing
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .is_some_and(|owner| owner.starts_with("0/"))
}

/// Runs `work` while the account's containers are stopped, so no database writes the files a
/// restore replaces; those that ran start again after it, also when it failed.
pub(crate) async fn while_stopped<T>(
    executor: &LinuxHostExecutor,
    account: &AccountRecord,
    work: impl Future<Output = Result<T>>,
) -> Result<T> {
    if !has_storage(&account.account.home) {
        return work.await;
    }
    // A username holds letters and digits only, so the pattern matches no other account's units.
    let pattern = crate::account_runtime::container_unit(&account.account.username, "*");
    let systemctl = |options: &[&str], units: &[String]| {
        let options = options.iter().map(|o| (*o).to_owned());
        ["/usr/bin/systemctl".to_owned()]
            .into_iter()
            .chain(options)
            .chain(["--".to_owned()])
            .chain(units.iter().cloned())
            .collect::<Vec<_>>()
    };
    let listed = executor
        .run_command(&systemctl(
            &[
                "list-units",
                "--plain",
                "--no-legend",
                "--full",
                "--state=active,activating,reloading",
            ],
            &[pattern],
        ))
        .await?;
    let failed = |message| xpanel_err(ErrorCode::ServiceUnavailable, message);
    if !listed.ok {
        return Err(failed("the containers of the account could not be read"));
    }
    let running: Vec<String> = listed
        .stdout
        .lines()
        .filter_map(|line| line.split_whitespace().next().map(str::to_owned))
        .collect();
    if running.is_empty() {
        return work.await;
    }
    let patient = executor.for_unit_job();
    let stopped = patient.run_command(&systemctl(&["stop"], &running)).await;
    let done = match stopped {
        Ok(r) if r.ok => work.await,
        _ => Err(failed("the containers of the account did not stop")),
    };
    // systemd counts each start: after a few restores in ten minutes it would refuse this one.
    let _ = executor
        .run_command(&systemctl(&["reset-failed"], &running))
        .await;
    let started = patient.run_command(&systemctl(&["start"], &running)).await;
    let done = done?;
    match started {
        Ok(r) if r.ok => Ok(done),
        _ => Err(failed("the containers of the account did not start again")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_of_containers_is_told_from_other_files() {
        for path in [
            "./containers/shop/db/ibdata1",
            "containers/",
            "./.local/share/containers/storage/volumes/cache/_data/x",
        ] {
            assert!(holds(path), "{path}");
        }
        for path in [
            "./containers.txt",
            "./public_html/containers/a",
            "./.local/share/containers/storage/networks",
        ] {
            assert!(!holds(path), "{path}");
        }
    }

    #[test]
    fn an_archive_read_in_the_namespace_shows_the_home_as_id_zero() {
        assert!(home_is_id_zero("drwx--x--x 0/0 0 2026-12-26 02:00 ./\n"));
        assert!(!home_is_id_zero(
            "drwx--x--x 20003/20003 0 2026-12-26 02:00 ./\n"
        ));
        assert!(!home_is_id_zero(""));
    }
}
