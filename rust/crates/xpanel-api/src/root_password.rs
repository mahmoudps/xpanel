//! A root password handed over by the host. The installer writes one for the first sign-in, and a root operator
//! writes one to recover a lost password. The API reads it once at start, deletes the file, saves the password
//! hash and asks for a new password at the next sign-in.

use std::collections::BTreeMap;
use std::io::{ErrorKind, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use xpanel_core::{AuditOutcome, ErrorCode, Result, XpanelError};
use xpanel_db::repos::audit::{AuditWriteOptions, append_audit};
use xpanel_db::repos::identity_factors::replace_security_questions;
use xpanel_db::repos::principals::{
    create_root_principal, find_principal_by_username, set_password_hash,
};
use xpanel_db::{Db, NewAuditEntry};

/// The request file, beside `control.db`: `/var/lib/xpanel/root-password.request`.
pub fn request_path(db_path: &Path) -> PathBuf {
    db_path.with_file_name("root-password.request")
}

fn refuse(message: String) -> XpanelError {
    XpanelError::new(ErrorCode::PreconditionFailed, message)
}

fn read_request(path: &Path) -> Result<Option<String>> {
    let mut file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(refuse(format!(
                "the root password request is unreadable: {err}"
            )));
        }
    };
    // Removed before it is checked, so a refused request is never taken on a later start.
    std::fs::remove_file(path).map_err(|err| {
        refuse(format!(
            "the root password request cannot be removed: {err}"
        ))
    })?;
    let meta = file
        .metadata()
        .map_err(|err| refuse(format!("the root password request is unreadable: {err}")))?;
    if !meta.file_type().is_file()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.mode() & 0o077 != 0
        || meta.len() > 4096
    {
        return Err(refuse(
            "the root password request must be a regular file of the API user, mode 0600, at most 4 KiB"
                .to_string(),
        ));
    }
    let mut raw = String::new();
    file.read_to_string(&mut raw).map_err(|err| {
        refuse(format!(
            "the root password request is not UTF-8 text: {err}"
        ))
    })?;
    Ok(Some(raw.strip_suffix('\n').unwrap_or(&raw).to_string()))
}

/// Takes a waiting request. Returns `Ok(false)` when there is none.
pub async fn take_request(db: &Db, path: &Path) -> Result<bool> {
    let Some(password) = read_request(path)? else {
        return Ok(false);
    };
    let hash = crate::auth::hash_password_argon2id(&password)
        .await
        .map_err(|err| {
            refuse(format!(
                "the root password request was refused: {}",
                err.message
            ))
        })?;
    let existing = find_principal_by_username(db, "root")?;
    let audit = NewAuditEntry {
        actor: "host".to_string(),
        action: if existing.is_some() {
            "server.root_password.reset_from_host"
        } else {
            "server.root_password.created_from_host"
        }
        .to_string(),
        target: "root".to_string(),
        detail: BTreeMap::new(),
        outcome: AuditOutcome::Ok,
        principal_id: existing.as_ref().map(|p| p.id.clone()),
        ip: None,
    };
    match existing {
        // Every session and API token of root ends; a lockout of the name is cleared.
        // Its security questions go too: the operator at the host may have lost those answers.
        Some(root) => {
            set_password_hash(db, &root.id, &hash, true, true, Some(&audit))?;
            replace_security_questions(db, &root.id, &[], None)?;
        }
        None => {
            create_root_principal(db, None, "root", &hash, Some(true))?;
            append_audit(db, &audit, &AuditWriteOptions::default())?;
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn fixture() -> (crate::test_dir::TestDir, Db) {
        let dir = crate::test_dir::TestDir::new("xpanel-root-password");
        let db = Db::open_path(dir.join("control.db")).unwrap();
        db.migrate().unwrap();
        (dir, db)
    }

    fn write_request(path: &Path, text: &str, mode: u32) {
        std::fs::write(path, text).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[tokio::test]
    async fn a_request_creates_root_then_resets_it_and_is_taken_once() {
        let (dir, db) = fixture();
        let path = request_path(&dir.join("control.db"));
        assert!(!take_request(&db, &path).await.unwrap());

        write_request(&path, "first-pass\n", 0o600);
        assert!(take_request(&db, &path).await.unwrap());
        assert!(!path.exists());
        let root = find_principal_by_username(&db, "root").unwrap().unwrap();
        assert!(root.force_password_change);
        assert!(
            crate::auth::verify_password_argon2id("first-pass", &root.password_hash)
                .await
                .unwrap()
        );
        assert!(!take_request(&db, &path).await.unwrap());

        write_request(&path, "second-pass", 0o600);
        assert!(take_request(&db, &path).await.unwrap());
        let again = find_principal_by_username(&db, "root").unwrap().unwrap();
        assert_eq!(again.id, root.id);
        assert!(
            crate::auth::verify_password_argon2id("second-pass", &again.password_hash)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn a_request_others_can_read_is_removed_and_refused() {
        let (dir, db) = fixture();
        let path = request_path(&dir.join("control.db"));
        write_request(&path, "readable", 0o644);
        assert!(take_request(&db, &path).await.is_err());
        assert!(!path.exists());
        assert!(find_principal_by_username(&db, "root").unwrap().is_none());

        std::os::unix::fs::symlink(dir.join("control.db"), &path).unwrap();
        assert!(take_request(&db, &path).await.is_err());
    }
}
