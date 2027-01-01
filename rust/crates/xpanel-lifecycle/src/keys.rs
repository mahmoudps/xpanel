//! `xpanel-ctl keys change`: new values for the three keys the panel's own programs share. The
//! secret before the change stays as `server.secret.old` until the API has started with the new
//! one and sealed again what the old one sealed, so a change that was cut is finished by the next
//! run of the command.

use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

use rand::RngExt;
use serde_json::json;

use crate::error::{LifecycleError, Result};
use crate::transition::{
    LifecycleOutcome, LifecyclePaths, acquire_exclusive_writer_lock, is_lower_hex_64,
    refuse_broken_nginx, refuse_running_jobs, running_release, settled_head, start_participants,
    stop_participants,
};

const SERVER: &str = "server.secret";
const OLD: &str = "server.secret.old";
const SHARED: [&str; 2] = ["agent.token", "ingress.secret"];

/// The credential and the owner, group and mode every new one gets.
fn read(path: &Path) -> Result<(String, fs::Metadata)> {
    let failed = |e| LifecycleError::io(format!("read {}", path.display()), e);
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(failed)?;
    let meta = file.metadata().map_err(failed)?;
    let mut text = String::new();
    file.read_to_string(&mut text).map_err(failed)?;
    if !meta.is_file() || meta.mode() & 0o027 != 0 || !is_lower_hex_64(text.trim()) {
        return Err(LifecycleError::prerequisite(
            "KEY_FILE_INVALID",
            format!(
                "{} is not a key file as the installer makes it",
                path.display()
            ),
        ));
    }
    Ok((text.trim().to_owned(), meta))
}

/// Puts `key` in `path` in one step, with the owner and mode of `like`.
fn put(path: &Path, key: &str, like: &fs::Metadata) -> Result<()> {
    let part = path.with_extension("new");
    let write = || -> std::io::Result<()> {
        match fs::remove_file(&part) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&part)?;
        writeln!(file, "{key}")?;
        std::os::unix::fs::fchown(&file, Some(like.uid()), Some(like.gid()))?;
        file.set_permissions(fs::Permissions::from_mode(like.mode() & 0o7777))?;
        file.sync_all()?;
        fs::rename(&part, path)?;
        fs::File::open(path.parent().unwrap_or(Path::new("/")))?.sync_all()
    };
    write().map_err(|e| LifecycleError::io(format!("write {}", path.display()), e))
}

fn new_key() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill(&mut bytes);
    hex::encode(bytes)
}

pub fn change(paths: &LifecyclePaths, apply: bool) -> Result<LifecycleOutcome> {
    settled_head(paths)?;
    let (_, release) = running_release(paths)?;
    let etc = &paths.etc_dir;
    let (server, like) = read(&etc.join(SERVER))?;
    for name in SHARED {
        read(&etc.join(name))?;
    }
    let old = etc.join(OLD);
    let unfinished = is_unfinished(&old, &server)?;
    let details = json!({
        "keys": [SERVER, SHARED[0], SHARED[1]],
        "finishesEarlierChange": unfinished,
        "effects": [
            "the panel is away for some seconds; websites and mail go on",
            "everybody is signed out of the panel",
            "API tokens of mailboxes stop working; every other API token goes on",
            "two-factor codes, linked servers, saved transfer credentials and the assistant's key go on",
        ],
    });
    if !apply {
        return Ok(LifecycleOutcome::ok("KEYS_CHANGE_PLAN", "planned", details));
    }
    refuse_running_jobs(paths)?;
    refuse_broken_nginx(paths)?;
    stop_participants(paths)?;
    let written = write_new(paths, unfinished, &server, &like);
    // The agent gives nginx the new ingress secret at its start, before the API answers.
    let started = start_participants(paths, &release, true);
    written?;
    started.map_err(|e| {
        LifecycleError::attention(
            "KEYS_CHANGE_UNFINISHED",
            format!("the keys are changed but the panel did not start; run the command again once this is repaired: {e}"),
        )
    })?;
    fs::remove_file(&old).map_err(|e| LifecycleError::io("remove the old server secret", e))?;
    Ok(LifecycleOutcome::ok("KEYS_CHANGED", "committed", details))
}

/// Whether an earlier change put a new secret in place that the API has not taken over yet.
fn is_unfinished(old: &Path, server: &str) -> Result<bool> {
    let left = old
        .try_exists()
        .map_err(|e| LifecycleError::io("look for an unfinished change of the keys", e))?;
    Ok(left && read(old)?.0 != server)
}

fn write_new(
    paths: &LifecyclePaths,
    unfinished: bool,
    server: &str,
    like: &fs::Metadata,
) -> Result<()> {
    let _lock = acquire_exclusive_writer_lock(&paths.writer_lock_path())?;
    let etc = &paths.etc_dir;
    if !unfinished {
        put(&etc.join(OLD), server, like)?;
        put(&etc.join(SERVER), &new_key(), like)?;
    }
    for name in SHARED {
        put(&etc.join(name), &new_key(), like)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_that_was_cut_keeps_the_secret_the_panel_must_still_open() {
        let dir = crate::test_dir::TestDir::new("xpanel-keys");
        let paths = LifecyclePaths {
            etc_dir: dir.to_path_buf(),
            lifecycle_root: dir.join("lifecycle"),
            execute_host_commands: false,
            ..Default::default()
        };
        let key = |name: &str| read(&dir.join(name)).unwrap();
        for name in [SERVER, SHARED[0], SHARED[1]] {
            fs::write(dir.join(name), format!("{}\n", new_key())).unwrap();
            fs::set_permissions(dir.join(name), fs::Permissions::from_mode(0o640)).unwrap();
        }
        let before = [key(SERVER), key(SHARED[0]), key(SHARED[1])];
        let old = dir.join(OLD);
        assert!(!is_unfinished(&old, &before[0].0).unwrap());

        write_new(&paths, false, &before[0].0, &before[0].1).unwrap();
        let after = [key(SERVER), key(SHARED[0]), key(SHARED[1])];
        for (b, a) in before.iter().zip(&after) {
            assert_ne!(b.0, a.0);
            assert_eq!(a.1.mode() & 0o7777, 0o640);
        }
        assert_eq!(key(OLD).0, before[0].0);

        // Run again before the API took it over: the secret stays, the shared ones are free.
        assert!(is_unfinished(&old, &after[0].0).unwrap());
        write_new(&paths, true, &after[0].0, &after[0].1).unwrap();
        assert_eq!(key(SERVER).0, after[0].0);
        assert_eq!(key(OLD).0, before[0].0);

        // Cut before the new secret was in place: nothing to take over.
        assert!(!is_unfinished(&old, &before[0].0).unwrap());
        fs::set_permissions(dir.join(SERVER), fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read(&dir.join(SERVER)).is_err());
    }
}
