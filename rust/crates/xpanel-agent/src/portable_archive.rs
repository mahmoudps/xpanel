//! Archives that leave or reach this server as a file: a download is encrypted with the recovery
//! key while it is sent, and a file brought to a server that has the same key takes its place among
//! the archives there.

use std::fs::File;
use std::io::{self, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::response::Response;
use bytes::Bytes;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use xpanel_core::{AuditOutcome, ErrorCode, Result, XpanelError};
use xpanel_db::NewAuditEntry;

use crate::backups::{
    PANEL_BACKUP_SUBDIR, assert_backup_account_target, is_valid_account_backup_name,
    is_valid_control_snapshot_name,
};
use crate::error::xpanel_err_detail;
use crate::host_call::{self as call, HostCall};
use crate::job_progress::{self, JobSpec};
use crate::recovery_key::{KeyStore, RecoveryKey, SUFFIX};
use crate::routes::AgentAppState;

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    Router::new()
        .route(
            "/host/backup-archives/{folder}/{file}/download",
            call::get(download),
        )
        .route("/host/backup-archives/open", call::post(open))
}

fn refused(code: ErrorCode, reason: &str, message: &str) -> XpanelError {
    xpanel_err_detail(
        code,
        message,
        &[("reason", json!(reason)), ("stateChanged", json!(false))],
    )
}

/// The writer of an encryption that runs in its own thread; a reader that went away stops it.
struct Sent(mpsc::Sender<io::Result<Bytes>>);

impl Write for Sent {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .blocking_send(Ok(Bytes::copy_from_slice(bytes)))
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// `file` encrypted, in pieces. A read that fails ends the stream with its error, so that a cut
/// download is never taken for a whole one.
fn encrypted(key: RecoveryKey, mut file: File) -> mpsc::Receiver<io::Result<Bytes>> {
    let (sender, receiver) = mpsc::channel(4);
    std::thread::spawn(move || {
        let out = io::BufWriter::with_capacity(256 * 1024, Sent(sender.clone()));
        let done = key
            .encrypt_to(&mut file, out)
            .and_then(|mut out| out.flush());
        if let Err(e) = done {
            let _ = sender.blocking_send(Err(e));
        }
    });
    receiver
}

/// `GET /host/backup-archives/{folder}/{file}/download`: an archive of an account, or a panel
/// snapshot (`_control`), encrypted.
async fn download(op: HostCall) -> Result<Response> {
    let (folder, file) = (op.param("folder"), op.param("file"));
    let known = if folder == PANEL_BACKUP_SUBDIR {
        is_valid_control_snapshot_name(file)
    } else {
        crate::ports::is_valid_username(folder) && is_valid_account_backup_name(folder, file)
    };
    let missing = || {
        refused(
            ErrorCode::NotFound,
            "archive_missing",
            "backup archive not found",
        )
    };
    if !known {
        return Err(missing());
    }
    let key = KeyStore::host().saved()?;
    let path = op.state.backup_root.join(folder).join(file);
    let archive = crate::peer_auth::open_nofollow_readonly(&path).map_err(|_| missing())?;
    let pieces = futures::stream::unfold(encrypted(key, archive), |mut from| async move {
        from.recv().await.map(|piece| (piece, from))
    });
    Response::builder()
        .header(axum::http::header::CONTENT_TYPE, "application/octet-stream")
        .header(
            axum::http::header::CONTENT_DISPOSITION,
            crate::share_links::attachment(&format!("{file}{SUFFIX}")),
        )
        .header(axum::http::header::CACHE_CONTROL, "no-store")
        .body(axum::body::Body::from_stream(pieces))
        .map_err(|e| XpanelError::new(ErrorCode::ServiceUnavailable, e.to_string()))
}

/// The archive a file is, by its name: the folder it belongs in, and its name there.
fn named<'a>(name: &str, accounts: impl IntoIterator<Item = &'a str>) -> Option<(String, String)> {
    let file = name.strip_suffix(SUFFIX).unwrap_or(name);
    let folder = if is_valid_control_snapshot_name(file) {
        PANEL_BACKUP_SUBDIR
    } else {
        accounts
            .into_iter()
            .find(|username| is_valid_account_backup_name(username, file))?
    };
    Some((folder.to_owned(), file.to_owned()))
}

/// The file at `path`, which only root may have written: a panel snapshot in it becomes the
/// settings of this server.
fn root_file(path: &Path) -> Result<(File, u64)> {
    let refused = |message| refused(ErrorCode::Validation, "archive_file", message);
    let file = crate::peer_auth::open_nofollow_readonly(path)
        .map_err(|_| refused("give the full path of an archive file on this server"))?;
    let of = file
        .metadata()
        .ok()
        .filter(|of| of.is_file())
        .ok_or_else(|| refused("give the full path of an archive file on this server"))?;
    if of.uid() != nix::unistd::geteuid().as_raw() || of.mode() & 0o022 != 0 {
        return Err(refused(
            "the archive file must belong to root, and nobody else may write to it",
        ));
    }
    Ok((file, of.len()))
}

/// `POST /host/backup-archives/open` `{path}`: starts a `backup.open` job that puts an archive file
/// among the archives of its account, or a panel snapshot among the snapshots. The file at `path`
/// stays.
async fn open(op: HostCall) -> Result<Value> {
    let path = PathBuf::from(op.body["path"].as_str().unwrap_or_default());
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|_| path.is_absolute())
        .unwrap_or_default()
        .to_owned();
    let snapshot = op.state.store.live().read_snapshot()?;
    let accounts = snapshot.accounts.iter();
    let (folder, file) = named(&name, accounts.map(|a| a.account.username.as_str())).ok_or_else(
        || {
            refused(
                ErrorCode::Validation,
                "archive_name",
                "the file name is not of an archive of xPanel, or this server has no account of that name; keep the name the download gave it, and create the account first",
            )
        },
    )?;
    let account = snapshot
        .accounts
        .iter()
        .find(|a| a.account.username == folder);
    if let Some(account) = account {
        assert_backup_account_target(account)?;
    }
    let (from, bytes) = root_file(&path)?;
    let key = if name.ends_with(SUFFIX) {
        Some(KeyStore::host().read()?.ok_or_else(|| {
            refused(
                ErrorCode::PreconditionFailed,
                "recovery_key_missing",
                "this server has no recovery key; put the key of the recovery sheet here first",
            )
        })?)
    } else {
        None
    };
    let backups = op.state.backups.clone();
    let spec = JobSpec {
        kind: "backup.open",
        account_id: account.map(|a| a.account.id.clone()),
        actor: op.caller.actor.clone(),
        summary: format!("Open the archive file {name}"),
        steps: &["copy", "checksum"],
        cancellable: true,
    };
    let (state, actor) = (op.state.clone(), op.caller.actor.clone());
    let work = async move {
        let _lease = state.backups.wait_for_lock().await;
        let dir = state.backup_root.join(&folder);
        let opened = place(&state.executor, key, (from, bytes), &dir, &file).await;
        let _ = state
            .db
            .append_audit(NewAuditEntry {
                actor,
                action: "backups.archive.opened".to_owned(),
                target: format!("backup:{folder}"),
                detail: [("archive".to_owned(), json!(file))].into(),
                outcome: match opened {
                    Ok(()) => AuditOutcome::Ok,
                    Err(_) => AuditOutcome::Failed,
                },
                principal_id: None,
                ip: None,
            })
            .await;
        match opened {
            Err(e) if crate::backups::is_stopped(&e) => Ok(json!({ "archive": null })),
            Err(e) => Err(e),
            Ok(()) => Ok(json!({ "archive": format!("{folder}/{file}"), "bytes": bytes })),
        }
    };
    let job = backups.tracked().start(spec, work).await?;
    Ok(json!({ "job": job }))
}

/// Writes the archive `from` under `file` in `dir`, decrypted, once it can be read to its end.
async fn place(
    executor: &crate::executor::LinuxHostExecutor,
    key: Option<RecoveryKey>,
    (mut from, bytes): (File, u64),
    dir: &Path,
    file: &str,
) -> Result<()> {
    crate::backup_transport::ensure_dir(dir)?;
    let here = dir.join(file);
    if std::fs::symlink_metadata(&here).is_ok() {
        return Err(refused(
            ErrorCode::Conflict,
            "archive_here",
            "the archive is already on this server",
        ));
    }
    crate::backups::check_headroom(dir, bytes).map_err(|_| crate::backups::no_archive_room())?;
    let part = crate::backups::new_part(dir)?;
    let into = part.0.clone();
    job_progress::phase("copy");
    let work = job_progress::blocking(move || match key {
        Some(key) => key.decrypt(from, &into),
        None => {
            let mut out = std::fs::OpenOptions::new().write(true).open(into)?;
            crate::recovery_key::copy_until_stopped(&mut from, &mut out)
        }
    });
    let copied = job_progress::watch_size(&part.0, Some(bytes), work).await;
    crate::backups::stop_point("stopped as asked; nothing of it was kept")?;
    copied
        .map_err(|e| e.to_string())
        .and_then(|done| done.map_err(|e| e.to_string()))
        .map_err(|_| {
            refused(
                ErrorCode::PreconditionFailed,
                "archive_unreadable",
                "the archive file is damaged, or it was encrypted with another recovery key",
            )
        })?;
    job_progress::phase("checksum");
    if !crate::backups::reads_to_its_end(executor, &part.0, file).await? {
        return Err(refused(
            ErrorCode::PreconditionFailed,
            "archive_unreadable",
            "the archive file is damaged: it cannot be read to its end",
        ));
    }
    job_progress::finished_before_stop();
    crate::backups::publish_archive(&part.0, &here)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::executor::LinuxHostExecutor;

    const FILE: &str = "xpanel-backup-alice-20261216T020000Z.tar.gz";

    #[test]
    fn a_file_name_says_whose_archive_it_is() {
        let of = |name: &str| named(name, ["al", "alice"]);
        let alice = Some(("alice".to_owned(), FILE.to_owned()));
        assert_eq!(of(FILE), alice);
        assert_eq!(of(&format!("{FILE}{SUFFIX}")), alice);
        assert_eq!(of("xpanel-backup-bob-20261216T020000Z.tar.gz"), None);
        assert_eq!(of("../xpanel-backup-alice-20261216T020000Z.tar.gz"), None);
        let control = "xpanel-control-20261216T020000Z.tar.gz";
        assert_eq!(
            of(&format!("{control}{SUFFIX}")),
            Some((PANEL_BACKUP_SUBDIR.to_owned(), control.to_owned()))
        );
    }

    #[tokio::test]
    async fn a_download_opens_on_a_server_with_the_same_key_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::test_dir::TestDir::new("xpanel-recovery-key");
        let archive = dir.join(FILE);
        let made = std::process::Command::new("/usr/bin/tar")
            .args(["-czf", archive.to_str().unwrap(), "-C", "/etc", "hostname"])
            .status();
        assert!(made.unwrap().success());
        let key = crate::recovery_key::tests::saved_store(&dir);
        let key = key.saved().unwrap();

        let mut pieces = encrypted(key.clone(), File::open(&archive).unwrap());
        let mut sent = Vec::new();
        while let Some(piece) = pieces.recv().await {
            sent.extend_from_slice(&piece.unwrap());
        }
        let plain = std::fs::read(&archive).unwrap();
        assert!(sent.starts_with(b"age-encryption.org/v1\n"));
        assert!(!sent.windows(16).any(|w| w == &plain[..16]));
        let file = dir.join(format!("{FILE}{SUFFIX}"));
        std::fs::write(&file, &sent).unwrap();

        let set = |mode| std::fs::set_permissions(&file, PermissionsExt::from_mode(mode)).unwrap();
        set(0o666);
        assert!(root_file(&file).is_err(), "anyone may have written it");
        set(0o600);
        let executor = LinuxHostExecutor::default();
        let folder = dir.join("alice");
        let bring = |key| {
            let from = root_file(&file).unwrap();
            place(&executor, Some(key), from, &folder, FILE)
        };
        let other = crate::test_dir::TestDir::new("xpanel-recovery-key");
        let other = crate::recovery_key::tests::saved_store(&other);
        let refused = bring(other.saved().unwrap()).await.unwrap_err();
        assert_eq!(refused.detail["reason"], "archive_unreadable");
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);

        bring(key.clone()).await.unwrap();
        assert_eq!(std::fs::read(folder.join(FILE)).unwrap(), plain);
        let again = bring(key).await.unwrap_err();
        assert_eq!(again.detail["reason"], "archive_here");
    }
}
