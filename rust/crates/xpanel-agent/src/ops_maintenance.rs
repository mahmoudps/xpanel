//! Fixed maintenance targets. Requests never carry a filesystem path, command,
//! hostname, account name or certificate contents.
use crate::{
    crypto_util::sha256_hex, error::xpanel_err, ports::is_valid_username, routes::AgentAppState,
};
use nix::{
    dir::Dir,
    fcntl::{AtFlags, OFlag, RenameFlags, renameat2},
    sys::stat::{Mode, fstat, fstatat},
};
use serde_json::{Value, json};
use std::path::{Component, Path};
use xpanel_core::{ErrorCode, Result, XpanelError};

pub(crate) static TLS_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
fn unavailable() -> XpanelError {
    xpanel_err(ErrorCode::PreconditionFailed, "operation unavailable")
}
fn stale() -> XpanelError {
    xpanel_err(ErrorCode::Conflict, "review the operation again")
}

fn renewal(view: &Value, at: i64) -> Result<Value> {
    let panel = view["endpoints"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["id"] == "panel"))
        .ok_or_else(unavailable)?;
    let cert = &panel["certificate"];
    let expires = cert["notAfter"]
        .as_str()
        .and_then(xpanel_state::autossl::parse_iso_ms)
        .ok_or_else(unavailable)?
        / 1000;
    let ports = panel["ports"].as_array().ok_or_else(unavailable)?;
    if panel["state"] != "observed"
        || panel["keyPresent"] != true
        || cert["coversHostname"] != true
        || !cert["fingerprint256"].is_string()
        || expires <= 0
        || expires > at + 14 * 86400
        || ![2083, 2087, 2096].iter().all(|p| ports.contains(&json!(p)))
    {
        return Err(unavailable());
    }
    Ok(json!({"revision":sha256_hex(panel.to_string().as_bytes()),"expiresAt":expires}))
}

fn missing(path: impl AsRef<Path>) -> bool {
    matches!(std::fs::symlink_metadata(path),Err(e) if e.kind()==std::io::ErrorKind::NotFound)
}

/// The existing renewal unit performs its own lifecycle checks and TLS verification.
/// Starting it is not proof of issuance. A binding trial uses that same unit.
pub(crate) async fn renew(state: &AgentAppState, expected: Option<&str>) -> Result<Value> {
    use crate::panel_binding::{BindingHost, START_REBIND, parse_access};
    use xpanel_lifecycle::tls::{
        PATH_ACCESS, PATH_ACCESS_NEXT, PATH_CONFIG, validate_management_tls_config,
    };
    let _guard = TLS_LOCK.lock().await;
    if !missing(PATH_ACCESS_NEXT) {
        return Err(unavailable());
    }
    let access = state
        .executor
        .read_file(PATH_ACCESS)
        .await
        .map_err(|_| unavailable())?;
    if parse_access(access.as_deref())?.trial.is_some() {
        return Err(unavailable());
    }
    let raw = state
        .executor
        .read_file(PATH_CONFIG)
        .await
        .map_err(|_| unavailable())?
        .ok_or_else(unavailable)?;
    let config =
        validate_management_tls_config(&serde_json::from_str(&raw).map_err(|_| unavailable())?)
            .map_err(|_| unavailable())?;
    if !config.accept_acme_terms {
        return Err(unavailable());
    }
    let view = crate::service_detail::certificates(Some(&config.hostname));
    let mut plan = renewal(&view, time::OffsetDateTime::now_utc().unix_timestamp())?;
    plan["revision"] = json!(sha256_hex(
        json!([plan["revision"], config.hostname, config.addresses, access])
            .to_string()
            .as_bytes()
    ));
    let Some(scope) = expected else {
        return Ok(plan);
    };
    if plan["revision"] != scope {
        return Err(stale());
    }
    let started = state.run(START_REBIND.map(str::to_owned).to_vec()).await;
    if !started.ok {
        return Err(unavailable());
    }
    Ok(json!({"submitted":true}))
}

const AGE: i64 = 7 * 86400;
const PREFIX: &str = ".xpanel-tmp-";
const TRASH: &str = ".xpanel-trash-";

fn private(dir: &Dir, owner: u32) -> Result<()> {
    let s = fstat(dir).map_err(|_| unavailable())?;
    if s.st_uid != owner || s.st_mode & 0o077 != 0 {
        return Err(unavailable());
    }
    Ok(())
}
fn staged(name: &str, restore: bool) -> Option<uuid::Uuid> {
    let id = name.strip_prefix(if restore { TRASH } else { PREFIX })?;
    let parsed = uuid::Uuid::parse_str(id).ok()?;
    (parsed.get_version_num() == 4 && parsed.to_string() == id).then_some(parsed)
}

/// Move a single abandoned private staging file within its own protected directory.
/// The same-volume trash makes recovery possible and does not reclaim disk space.
fn move_file(
    root: &Path,
    owner: u32,
    at: i64,
    restore: Option<&str>,
    expected: Option<&str>,
) -> Result<Value> {
    let flags = OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC;
    if !root.is_absolute() || root == Path::new("/") {
        return Err(unavailable());
    }
    let mut base = Dir::open("/", flags, Mode::empty()).map_err(|_| unavailable())?;
    for p in root.components().skip(1) {
        let Component::Normal(name) = p else {
            return Err(unavailable());
        };
        base = Dir::openat(&base, name, flags, Mode::empty()).map_err(|_| unavailable())?;
    }
    private(&base, owner)?;
    let mut users = Dir::openat(&base, ".", flags, Mode::empty()).map_err(|_| unavailable())?;
    let mut budget = 4096_usize;
    for user in users.iter() {
        budget = budget.checked_sub(1).ok_or_else(unavailable)?;
        let user = user.map_err(|_| unavailable())?;
        let Ok(name) = user.file_name().to_str() else {
            continue;
        };
        if !is_valid_username(name) {
            continue;
        }
        let dir = Dir::openat(&base, name, flags, Mode::empty()).map_err(|_| unavailable())?;
        private(&dir, owner)?;
        let mut files = Dir::openat(&dir, ".", flags, Mode::empty()).map_err(|_| unavailable())?;
        for file in files.iter() {
            budget = budget.checked_sub(1).ok_or_else(unavailable)?;
            let file = file.map_err(|_| unavailable())?;
            let Ok(source) = file.file_name().to_str() else {
                continue;
            };
            let Some(id) = staged(source, restore.is_some()) else {
                continue;
            };
            let stat =
                fstatat(&dir, source, AtFlags::AT_SYMLINK_NOFOLLOW).map_err(|_| unavailable())?;
            if stat.st_mode & libc::S_IFMT != libc::S_IFREG
                || stat.st_mode & 0o077 != 0
                || stat.st_uid != owner
                || stat.st_nlink != 1
                || stat.st_mtime <= 0
                || stat.st_mtime > at - AGE
            {
                continue;
            }
            let scope = sha256_hex(
                json!([
                    name,
                    id,
                    stat.st_dev,
                    stat.st_ino,
                    stat.st_size,
                    stat.st_mtime,
                    stat.st_mtime_nsec
                ])
                .to_string()
                .as_bytes(),
            );
            if restore.is_some_and(|s| s != scope) || expected.is_some_and(|s| s != scope) {
                continue;
            }
            let target = format!("{}{id}", if restore.is_some() { PREFIX } else { TRASH });
            if !matches!(
                fstatat(&dir, target.as_str(), AtFlags::AT_SYMLINK_NOFOLLOW),
                Err(nix::errno::Errno::ENOENT)
            ) {
                return Err(stale());
            }
            if expected.is_some() {
                renameat2(
                    &dir,
                    source,
                    &dir,
                    target.as_str(),
                    RenameFlags::RENAME_NOREPLACE,
                )
                .map_err(|_| stale())?;
                nix::unistd::fsync(&dir).map_err(|_| unavailable())?;
            }
            return Ok(
                json!({"revision":scope,"bytes":stat.st_size,"ageDays":(at-stat.st_mtime)/86400,"moved":expected.is_some()}),
            );
        }
    }
    Err(unavailable())
}
pub(crate) async fn quarantine(
    state: &AgentAppState,
    restore: Option<String>,
    expected: Option<String>,
) -> Result<Value> {
    let root = state.backup_root.clone();
    tokio::task::spawn_blocking(move || {
        move_file(
            &root,
            0,
            time::OffsetDateTime::now_utc().unix_timestamp(),
            restore.as_deref(),
            expected.as_deref(),
        )
    })
    .await
    .map_err(|_| unavailable())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{MetadataExt, PermissionsExt},
    };
    #[test]
    fn only_a_due_and_matching_management_pair_is_eligible() {
        let mut view = json!({"endpoints":[{"id":"panel","keyPresent":true,"ports":[2083,2087,2096],
            "state":"observed","certificate":{"coversHostname":true,"fingerprint256":"example","notAfter":"2027-01-15T00:00:00.000Z"}}]});
        let at = xpanel_state::autossl::parse_iso_ms("2027-01-01T00:00:00.000Z").unwrap() / 1000;
        assert!(renewal(&view, at).is_ok());
        assert!(renewal(&view, at - 1).is_err());
        view["endpoints"][0]["keyPresent"] = json!(false);
        assert!(renewal(&view, at).is_err());
    }
    #[test]
    fn quarantine_is_confined_reversible_and_never_replaces_files() {
        let root = std::env::temp_dir().join(format!("ops-test-{}", uuid::Uuid::new_v4()));
        let dir = root.join("example");
        fs::create_dir_all(&dir).unwrap();
        for path in [&dir, &root] {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap()
        }
        let owner = fs::metadata(&dir).unwrap().uid();
        let source = dir.join(format!("{PREFIX}{}", uuid::Uuid::new_v4()));
        fs::write(&source, b"fixture").unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o600)).unwrap();
        let now = fs::metadata(&source).unwrap().mtime();
        let run = |restore: Option<&str>, expected: Option<&str>| {
            move_file(&root, owner, now + AGE, restore, expected)
        };
        assert!(move_file(&root, owner, now, None, None).is_err());
        let plan = run(None, None).unwrap();
        let scope = plan["revision"].as_str().unwrap();
        assert!(run(None, Some("wrong")).is_err());
        assert_eq!(run(None, Some(scope)).unwrap()["moved"], true);
        assert!(!source.exists());
        fs::write(&source, b"replacement").unwrap();
        assert!(run(Some(scope), Some(scope)).is_err());
        assert_eq!(fs::read(&source).unwrap(), b"replacement");
        fs::rename(&source, dir.join("other")).unwrap();
        run(Some(scope), Some(scope)).unwrap();
        assert_eq!(fs::read(&source).unwrap(), b"fixture");
        assert!(staged(".xpanel-tmp-../bad", false).is_none());
        let access = dir.join("access");
        assert!(missing(&access));
        std::os::unix::fs::symlink(dir.join("absent"), &access).unwrap();
        assert!(!missing(&access));
        fs::remove_dir_all(&root).unwrap();
    }
}
