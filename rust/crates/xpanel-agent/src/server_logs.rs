//! The web servers' own logs and how long site logs are kept. All of it is read-only, and every
//! path comes from the host, never from the caller.

use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::sync::LazyLock;

use axum::Router;
use axum::response::Response;
use regex::Regex;
use serde_json::{Value, json};
use time::OffsetDateTime;
use xpanel_core::{AccountStatus, ErrorCode, Result};

use crate::host_call::{self as call, HostCall, refused};
use crate::log_rotation::{
    HOLD_DAYS, HOLD_MAX_BYTES, RotationPaths, RotationState, held_pending, list_held,
    server_log_defaults,
};
use crate::ports::now_iso_millis_utc;
use crate::routes::AgentAppState;
use crate::state_store::read_json_if_exists;

/// A larger log is refused rather than cut: an operator reads it on the host.
const RAW_LOG_MAX_BYTES: u64 = 1024 * 1024 * 1024;
const RAW_LOGS_LISTED: usize = 200;

/// `access.log` and `error.log` (`access_log`, `error_log` on Enterprise Linux) with the number
/// or the date logrotate adds.
static RAW_LOG_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:access|error)[._]log(?:\.[1-9][0-9]?|-[0-9]{8})?(?:\.gz)?$").expect("log name")
});

pub(crate) fn routes() -> Router<std::sync::Arc<AgentAppState>> {
    Router::new()
        .route("/host/logs/raw/{server}", call::get(raw_list))
        .route("/host/logs/raw/{server}/{file}", call::get(raw_download))
        .route("/host/logs/retention", call::get(retention))
}

fn raw_directory(state: &AgentAppState, server: &str) -> Result<String> {
    let paths = xpanel_os::profiles::profile_for_supported_os(&state.os)?.paths;
    match server {
        "nginx" => Ok(paths.nginx_log_dir),
        "apache" => Ok(paths.apache_log_dir),
        _ => Err(refused(
            ErrorCode::NotFound,
            "log_unknown",
            "log file not found",
        )),
    }
}

/// Every component is a real directory, and root owns all above the last: the web server user may
/// own its own log directory.
fn is_real_directory(path: &Path) -> bool {
    path.ancestors()
        .take_while(|at| *at != Path::new("/"))
        .all(|at| {
            fs::symlink_metadata(at).is_ok_and(|m| m.is_dir() && (at == path || m.uid() == 0))
        })
}

fn modified(m: &fs::Metadata) -> String {
    crate::schedulers::iso(
        OffsetDateTime::from_unix_timestamp(m.mtime()).unwrap_or(OffsetDateTime::UNIX_EPOCH),
    )
}

/// The current and rotated access and error logs in one directory, the newest first.
fn list_raw_logs(directory: &Path) -> Vec<Value> {
    let mut files: Vec<(String, fs::Metadata)> = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let info = fs::symlink_metadata(entry.path()).ok()?;
            (RAW_LOG_NAME.is_match(&name) && info.is_file() && info.nlink() == 1)
                .then_some((name, info))
        })
        .collect();
    files.sort_by(|a, b| b.1.mtime().cmp(&a.1.mtime()).then_with(|| a.0.cmp(&b.0)));
    files.truncate(RAW_LOGS_LISTED);
    files
        .into_iter()
        .map(|(name, info)| {
            json!({
                "sizeBytes": info.len(),
                "mtime": modified(&info),
                "compressed": name.ends_with(".gz"),
                "downloadable": info.len() > 0 && info.len() <= RAW_LOG_MAX_BYTES,
                "name": name,
            })
        })
        .collect()
}

/// Opens one regular file without following a link; the open file must still be the named one.
fn open_regular(path: &Path) -> std::io::Result<Option<(File, fs::Metadata)>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let (info, named) = (file.metadata()?, fs::symlink_metadata(path)?);
    let same = info.is_file()
        && info.nlink() == 1
        && (info.ino(), info.dev()) == (named.ino(), named.dev());
    Ok(same.then_some((file, info)))
}

async fn raw_list(op: HostCall) -> Result<Value> {
    let server = op.param("server");
    let directory = raw_directory(&op.state, server)?;
    let readable = is_real_directory(Path::new(&directory));
    Ok(json!({
        "server": server,
        "directory": directory,
        "state": if readable { "read" } else { "unavailable" },
        "files": if readable { list_raw_logs(Path::new(&directory)) } else { Vec::new() },
        "maxBytes": RAW_LOG_MAX_BYTES,
        "observedAt": now_iso_millis_utc(),
    }))
}

async fn raw_download(op: HostCall) -> Result<Response> {
    let (server, name) = (op.param("server"), op.param("file"));
    let directory = raw_directory(&op.state, server)?;
    let missing = || refused(ErrorCode::NotFound, "log_unknown", "log file not found");
    if !RAW_LOG_NAME.is_match(name) || !is_real_directory(Path::new(&directory)) {
        return Err(missing());
    }
    let (file, info) = open_regular(&Path::new(&directory).join(name))
        .ok()
        .flatten()
        .ok_or_else(missing)?;
    match info.len() {
        0 => Err(refused(
            ErrorCode::NotFound,
            "log_empty",
            "the log file is empty",
        )),
        size if size > RAW_LOG_MAX_BYTES => Err(refused(
            ErrorCode::LimitExceeded,
            "log_too_large",
            "the log file is larger than the download limit; read it on the server",
        )),
        size => {
            let media = if name.ends_with(".gz") {
                "application/gzip"
            } else {
                "application/octet-stream"
            };
            // The web server may still write: the download ends at the size it had.
            crate::routes::stream_file(file, size, media, &format!("{server}-{name}"))
        }
    }
}

/// How long each account's site logs are kept and what the last rotation did.
async fn retention(op: HostCall) -> Result<Value> {
    let paths = RotationPaths::host(op.state.store.root_dir());
    let defaults = server_log_defaults(&paths.state_root);
    // No file means no run yet; a file that does not parse means the status is not known.
    let rotation = match read_json_if_exists::<RotationState>(&paths.state) {
        Ok(saved) => {
            let saved = saved.unwrap_or_default();
            let users: std::collections::BTreeSet<String> = list_held(&paths.logs)
                .into_iter()
                .map(|held| held.username)
                .collect();
            json!({
                "state": "read",
                "lastRun": saved.last_run,
                "failures": saved.failures,
                "pending": users
                    .iter()
                    .filter_map(|user| held_pending(&paths, user))
                    .collect::<Vec<_>>(),
                "hold": { "days": HOLD_DAYS, "maxBytes": HOLD_MAX_BYTES },
            })
        }
        Err(_) => json!({ "state": "unavailable" }),
    };
    let accounts: Vec<Value> = op
        .state
        .store
        .list_account_records()?
        .into_iter()
        .filter(|acc| acc.account.status != AccountStatus::Terminating)
        .map(|acc| {
            json!({
                "accountId": acc.account.id,
                "username": acc.account.username,
                "domain": acc.account.primary_domain,
                "settings": acc.extra.logs.as_ref().unwrap_or(&defaults),
                "source": if acc.extra.logs.is_some() { "account" } else { "server" },
            })
        })
        .collect();
    Ok(json!({
        "serverDefaults": defaults,
        "rotation": rotation,
        "accounts": accounts,
        "observedAt": now_iso_millis_utc(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_web_server_logs_are_listed_and_opened() {
        let dir = crate::test_dir::TestDir::new("raw-logs");
        for name in [
            "access.log",
            "error.log.2.gz",
            "access_log-20261201",
            "error_log",
            "xpanel-dav.access.log",
            "access.log.bak",
        ] {
            fs::write(dir.join(name), "line\n").unwrap();
        }
        std::os::unix::fs::symlink("/etc/passwd", dir.join("error.log")).unwrap();
        fs::hard_link(dir.join("access.log.bak"), dir.join("access.log.9")).unwrap();
        let mut names: Vec<String> = list_raw_logs(&dir)
            .iter()
            .map(|file| file["name"].as_str().unwrap().to_owned())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "access.log",
                "access_log-20261201",
                "error.log.2.gz",
                "error_log"
            ]
        );
        assert!(open_regular(&dir.join("error.log")).is_err());
        assert!(open_regular(&dir.join("access.log.9")).unwrap().is_none());
        assert!(open_regular(&dir.join("absent")).unwrap().is_none());
        assert!(open_regular(&dir.join("access.log")).unwrap().is_some());
        assert!(!RAW_LOG_NAME.is_match("../access.log"));
        // The test directory belongs to this user, so a directory under it is not trusted.
        fs::create_dir(dir.join("logs")).unwrap();
        assert!(!is_real_directory(&dir.join("logs")) || dir.metadata().unwrap().uid() == 0);
    }
}
