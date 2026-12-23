//! A backup that is already on this server. Root copies it into the inbox folder (scp, rsync, a
//! mounted disk) and the import takes it from there with a rename, so a large archive is neither
//! uploaded through a browser nor stored twice.

use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};
use xpanel_state::atomic::{claim_state_ownership, ensure_state_dir};

use crate::error::xpanel_err;

const TRANSFERS_REL: &str = "server/transfers";
/// Below the state root, on the filesystem of the import store.
pub const INBOX_REL: &str = "server/transfers/inbox";
const MAX_LISTED: usize = 200;
/// The archive kinds an upload accepts.
const EXTENSIONS: [&str; 5] = [".tar", ".tar.gz", ".tgz", ".tar.zst", ".tzst"];

/// The agent's own user: root on a server.
fn owner() -> u32 {
    nix::unistd::geteuid().as_raw()
}

fn invalid(message: &str) -> xpanel_core::XpanelError {
    xpanel_err(ErrorCode::Validation, message)
}

fn io_err(e: std::io::Error) -> xpanel_core::XpanelError {
    xpanel_err(
        ErrorCode::ServiceUnavailable,
        format!("the inbox folder could not be read: {e}"),
    )
}

pub fn is_archive_name(name: &str) -> bool {
    (1..=255).contains(&name.len())
        && !name.starts_with('.')
        && !name.contains('/')
        && !name.chars().any(char::is_control)
        && EXTENSIONS.iter().any(|x| name.ends_with(x))
}

/// A folder the panel keeps its own transfer records in. The agent may be the first to need it, and
/// a folder left as root's alone would close every move to the panel, so it is handed over each time.
fn panel_dir(dir: &Path) -> Result<()> {
    ensure_state_dir(dir, None)?;
    std::fs::set_permissions(dir, PermissionsExt::from_mode(0o750)).map_err(io_err)?;
    claim_state_ownership(dir, None)
}

/// The inbox, made on first use: root's alone, so nobody else can place or swap a file in it.
fn inbox(state_root: &Path) -> Result<PathBuf> {
    let dir = state_root.join(INBOX_REL);
    panel_dir(&state_root.join(TRANSFERS_REL))?;
    if std::fs::symlink_metadata(&dir).is_err() {
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .map_err(io_err)?;
    }
    let meta = std::fs::symlink_metadata(&dir).map_err(io_err)?;
    if !meta.is_dir() || meta.uid() != owner() || meta.mode() & 0o022 != 0 {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "the inbox folder is not a folder only root can change",
        ));
    }
    Ok(dir)
}

/// A file an import may take: a regular file of root's with one name, never a link.
fn candidate(path: &Path) -> Option<std::fs::Metadata> {
    std::fs::symlink_metadata(path)
        .ok()
        .filter(|m| m.is_file() && m.uid() == owner() && m.nlink() == 1 && m.len() > 0)
}

/// `{ folder, files: [{ name, bytes, modifiedAt }] }`, newest first.
pub fn list(state_root: &Path) -> Result<Value> {
    let dir = inbox(state_root)?;
    let mut files: Vec<(i64, String, u64)> = std::fs::read_dir(&dir)
        .map_err(io_err)?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let meta = candidate(&e.path()).filter(|_| is_archive_name(&name))?;
            Some((meta.mtime(), name, meta.len()))
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    files.truncate(MAX_LISTED);
    Ok(json!({
        "folder": dir,
        "files": files
            .into_iter()
            .map(|(mtime, name, bytes)| json!({ "name": name, "bytes": bytes, "modifiedAt": mtime }))
            .collect::<Vec<_>>(),
    }))
}

/// Moves the named inbox file into the import store as `<id>.tar.gz` and answers its size and
/// digest. The file is opened without following a link and checked through that handle, so the
/// file that was checked is the file that is read.
pub fn claim(state_root: &Path, id: &str, body: &Value) -> Result<Value> {
    let name = body["filename"]
        .as_str()
        .filter(|n| is_archive_name(n))
        .ok_or_else(|| invalid("the inbox file name is invalid"))?;
    let from = inbox(state_root)?.join(name);
    let missing = || {
        xpanel_err(
            ErrorCode::NotFound,
            "the inbox has no such archive; copy it there as root first",
        )
    };
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&from)
        .map_err(|_| missing())?;
    let meta = file.metadata().map_err(io_err)?;
    if !(meta.is_file() && meta.uid() == owner() && meta.nlink() == 1 && meta.len() > 0) {
        return Err(missing());
    }
    let target_dir = state_root.join(TRANSFERS_REL).join("cpanel");
    panel_dir(&target_dir)?;
    let target = target_dir.join(format!("{id}.tar.gz"));
    if std::fs::symlink_metadata(&target).is_ok() {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            "this import already has an archive",
        ));
    }
    let (_, sha256) = super::sha256_of(&mut file)?;
    // The same filesystem: a rename, not a copy. Another filesystem is refused by the kernel.
    std::fs::rename(&from, &target).map_err(|e| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("the archive could not be moved into the import store: {e}"),
        )
    })?;
    let moved = std::fs::symlink_metadata(&target).map_err(io_err)?;
    if moved.ino() != meta.ino() || moved.len() != meta.len() {
        let _ = std::fs::remove_file(&target);
        return Err(xpanel_err(
            ErrorCode::Conflict,
            "the inbox file changed while it was read; copy it again",
        ));
    }
    std::fs::set_permissions(&target, PermissionsExt::from_mode(0o640)).map_err(io_err)?;
    Ok(json!({ "archive": id, "bytes": meta.len(), "sha256": sha256, "sourceStartedAt": null }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_archive_names_are_taken() {
        for good in [
            "cpmove-bob.tar.gz",
            "bob.2026-12-21.tar",
            "backup.tzst",
            "a.tar.zst",
            "x.tgz",
        ] {
            assert!(is_archive_name(good), "{good}");
        }
        for bad in [
            "",
            "a/b.tar",
            ".hidden.tar",
            "notes.txt",
            "x.tar\n",
            "x.zip",
        ] {
            assert!(!is_archive_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn a_first_look_leaves_the_transfer_folder_to_the_panel() {
        let root = std::env::temp_dir().join(format!("xpanel-inbox-{}", uuid::Uuid::new_v4()));
        let mode = |rel: &str| {
            let meta = std::fs::metadata(root.join(rel)).unwrap();
            meta.mode() & 0o777
        };
        list(&root).unwrap();
        assert_eq!((mode(TRANSFERS_REL), mode(INBOX_REL)), (0o750, 0o700));
        // A server whose first look closed the folder gets it back at the next one.
        std::fs::set_permissions(root.join(TRANSFERS_REL), PermissionsExt::from_mode(0o700))
            .unwrap();
        list(&root).unwrap();
        assert_eq!((mode(TRANSFERS_REL), mode(INBOX_REL)), (0o750, 0o700));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_claimed_file_is_moved_once_and_a_link_is_never_followed() {
        let root = std::env::temp_dir().join(format!("xpanel-inbox-{}", uuid::Uuid::new_v4()));
        let dir = inbox(&root).unwrap();
        std::fs::write(dir.join("cpmove-bob.tar.gz"), b"archive").unwrap();
        std::fs::write(dir.join("notes.txt"), b"no").unwrap();
        std::os::unix::fs::symlink("/etc/shadow", dir.join("link.tar")).unwrap();
        let listed = list(&root).unwrap();
        assert_eq!(listed["files"].as_array().unwrap().len(), 1);
        assert_eq!(listed["files"][0]["name"], "cpmove-bob.tar.gz");

        let id = "0b0e6f7e-58a4-4d3c-9d55-0d1f6a1d2b11";
        let got = claim(&root, id, &json!({ "filename": "cpmove-bob.tar.gz" })).unwrap();
        assert_eq!(got["bytes"], 7);
        assert_eq!(got["sourceStartedAt"], Value::Null);
        assert!(!dir.join("cpmove-bob.tar.gz").exists());
        let stored = root.join(format!("server/transfers/cpanel/{id}.tar.gz"));
        assert_eq!(std::fs::read(&stored).unwrap(), b"archive");

        for name in ["link.tar", "cpmove-bob.tar.gz", "../x.tar"] {
            assert!(
                claim(
                    &root,
                    "1b0e6f7e-58a4-4d3c-9d55-0d1f6a1d2b11",
                    &json!({ "filename": name })
                )
                .is_err()
            );
        }
        std::fs::remove_dir_all(&root).unwrap();
    }
}
