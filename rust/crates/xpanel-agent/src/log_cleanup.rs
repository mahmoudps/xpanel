//! Log cleanup: the space old logs take, and their removal by category. Only rotated files of
//! fixed directories are removed; a live site error log is emptied in place, so the web server
//! keeps its open file. Site access logs stay: the bandwidth meter counts them, then the rotation
//! archives them. The host is read again at the moment of removal.

use std::fs;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use serde::Serialize;
use serde_json::{Value, json};
use xpanel_core::Result;
use xpanel_os::account_logs::{ACCOUNTS_ROOT, Part, part_dir_in};
use xpanel_os::web::{XP_APACHE_LOG_DIR, XP_NGINX_LOG_DIR};

use crate::host_call::{self as call, HostCall, invalid};
use crate::ports::now_iso_millis_utc;
use crate::routes::AgentAppState;

const FILES_MAX: usize = 5000;
const FILES_SHOWN: usize = 100;
const JOURNALCTL: &str = "/usr/bin/journalctl";
const JOURNAL_KEPT: &str = "--vacuum-size=64M";
const CATEGORIES: [&str; 5] = ["web", "mail", "system", "site", "journal"];
const WEB_DIRS: [&str; 5] = [
    XP_NGINX_LOG_DIR,
    XP_APACHE_LOG_DIR,
    "/var/log/nginx",
    "/var/log/apache2",
    "/var/log/httpd",
];
const MAIL_NAMES: [&str; 4] = ["mail", "maillog", "mail.err", "mail.warn"];
const SYSTEM_NAMES: [&str; 11] = [
    "syslog",
    "messages",
    "kern",
    "auth",
    "secure",
    "cron",
    "dpkg",
    "daemon",
    "user",
    "alternatives",
    "bootstrap",
];

#[derive(Debug, PartialEq, Serialize)]
struct LogFile {
    path: PathBuf,
    bytes: u64,
}

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    Router::new().route(
        "/host/log-cleanup",
        call::get(view).merge(call::post(clean)),
    )
}

/// `access.log.1`, `.gz`, `.old` or the `-20260102` of EL; never the file a service still writes.
fn is_rotated(name: &str) -> bool {
    let name = name
        .strip_suffix(".gz")
        .or_else(|| name.strip_suffix(".xz"))
        .or_else(|| name.strip_suffix(".zst"))
        .map_or(name, |_| "x.old");
    let number = |tail: &str, max: usize| {
        !tail.is_empty() && tail.len() <= max && tail.bytes().all(|b| b.is_ascii_digit())
    };
    name.ends_with(".old")
        || name
            .rsplit_once('.')
            .is_some_and(|(_, tail)| number(tail, 2))
        || name
            .rsplit_once('-')
            .is_some_and(|(_, tail)| tail.len() == 8 && number(tail, 8))
}

fn is_site_error_log(name: &str) -> bool {
    name.ends_with(".error.log")
}

/// Plain files with one name; the bytes are what the filesystem gets back.
fn list(dir: &Path, take: impl Fn(&str) -> bool, out: &mut Vec<LogFile>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= FILES_MAX {
            return;
        }
        if entry.file_name().to_str().is_some_and(&take)
            && let Ok(facts) = fs::symlink_metadata(entry.path())
            && facts.is_file()
            && facts.nlink() == 1
        {
            out.push(LogFile {
                path: entry.path(),
                bytes: facts.blocks() * 512,
            });
        }
    }
}

/// `accounts` holds one log folder per account.
fn scan(category: &str, accounts: &Path) -> Vec<LogFile> {
    let mut files = Vec::new();
    let named = |names: &'static [&'static str]| {
        move |name: &str| is_rotated(name) && names.iter().any(|n| name.starts_with(n))
    };
    let logs = Path::new("/var/log");
    match category {
        "web" => {
            for dir in WEB_DIRS {
                list(Path::new(dir), is_rotated, &mut files);
            }
        }
        "mail" => list(logs, named(&MAIL_NAMES), &mut files),
        "system" => list(logs, named(&SYSTEM_NAMES), &mut files),
        "site" => {
            for account in fs::read_dir(accounts).into_iter().flatten().flatten() {
                let Some(user) = account.file_name().into_string().ok() else {
                    continue;
                };
                let dir = part_dir_in(accounts, &user, Part::Nginx);
                list(&dir, is_site_error_log, &mut files);
            }
            files.retain(|f| f.bytes > 0);
        }
        _ => {}
    }
    files.sort_by(|a, b| b.bytes.cmp(&a.bytes).then(a.path.cmp(&b.path)));
    files
}

/// "Archived and active journals take up 16.0M in the file system."
fn parse_journal_usage(text: &str) -> Option<u64> {
    let size = text.split("take up ").nth(1)?.split_whitespace().next()?;
    let (number, unit) = size.split_at(size.find(|c: char| c.is_ascii_alphabetic())?);
    let scale = match unit {
        "B" => 1.0,
        "K" => 1024.0,
        "M" => 1024.0 * 1024.0,
        "G" => 1024.0 * 1024.0 * 1024.0,
        "T" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    Some((number.parse::<f64>().ok()? * scale) as u64)
}

async fn journal_bytes(op: &HostCall) -> Option<u64> {
    let argv = [JOURNALCTL, "--disk-usage"].map(str::to_owned);
    let done = op.state.executor.run_command(&argv).await.ok()?;
    parse_journal_usage(&format!("{}{}", done.stdout, done.stderr))
}

pub(crate) async fn rows(op: &HostCall) -> Result<Vec<Value>> {
    let mut rows: Vec<Value> = tokio::task::spawn_blocking(|| {
        CATEGORIES[..4]
            .iter()
            .map(|id| {
                let files = scan(id, Path::new(ACCOUNTS_ROOT));
                json!({
                    "id": id,
                    "files": files.len(),
                    "bytes": files.iter().map(|f| f.bytes).sum::<u64>(),
                    "largest": &files[..files.len().min(FILES_SHOWN)],
                })
            })
            .collect()
    })
    .await
    .unwrap_or_default();
    // The journal has no file list; `bytes` is null when the host does not say.
    rows.push(json!({
        "id": "journal", "files": null, "bytes": journal_bytes(op).await, "largest": [],
    }));
    Ok(rows)
}

async fn view(op: HostCall) -> Result<Value> {
    Ok(json!({ "categories": rows(&op).await?, "observedAt": now_iso_millis_utc() }))
}

fn empty_in_place(path: &Path) -> std::io::Result<()> {
    fs::OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?
        .set_len(0)
}

pub(crate) async fn clean(op: HostCall) -> Result<Value> {
    let chosen: Vec<String> = op.body["categories"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|id| id.as_str().map(str::to_owned))
        .collect();
    if chosen.is_empty() || chosen.iter().any(|id| !CATEGORIES.contains(&id.as_str())) {
        return Err(invalid("log_category", "choose at least one log category"));
    }
    let files_of = chosen.clone();
    let (mut freed, removed, mut failed) = tokio::task::spawn_blocking(move || {
        let (mut freed, mut removed, mut failed) = (0u64, 0u64, 0u64);
        for id in &files_of {
            for file in scan(id, Path::new(ACCOUNTS_ROOT)) {
                let done = if id == "site" {
                    empty_in_place(&file.path)
                } else {
                    fs::remove_file(&file.path)
                };
                if done.is_ok() {
                    freed += file.bytes;
                    removed += 1;
                } else {
                    failed += 1;
                }
            }
        }
        (freed, removed, failed)
    })
    .await
    .unwrap_or((0, 0, 1));
    if chosen.iter().any(|id| id == "journal") {
        let before = journal_bytes(&op).await;
        let argv = [JOURNALCTL, JOURNAL_KEPT].map(str::to_owned);
        let done = op.state.executor.run_command(&argv).await;
        match (before, journal_bytes(&op).await) {
            (Some(was), Some(now)) if done.is_ok_and(|d| d.ok) => {
                freed += was.saturating_sub(now);
            }
            _ => failed += 1,
        }
    }
    Ok(json!({
        "freedBytes": freed,
        "removed": removed,
        "failed": failed,
        "categories": rows(&op).await?,
        "observedAt": now_iso_millis_utc(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_rotated_files_are_removed_and_live_site_logs_are_emptied() {
        for name in [
            "access.log.1",
            "syslog.2.gz",
            "messages-20260102",
            "maillog-20260102.gz",
            "a.old",
        ] {
            assert!(is_rotated(name), "{name}");
        }
        for name in [
            "access.log",
            "syslog",
            "messages",
            "mail.err",
            "site-1.access.log",
            "php8.4-fpm.log",
        ] {
            assert!(!is_rotated(name), "{name}");
        }
        let dir = crate::test_dir::TestDir::new("log-cleanup");
        let logs = part_dir_in(&dir, "alice", Part::Nginx);
        fs::create_dir_all(&logs).unwrap();
        fs::write(logs.join("a.test.error.log"), vec![b'x'; 5000]).unwrap();
        fs::write(logs.join("a.test.error.log.1"), "old").unwrap();
        // The bandwidth meter has not counted this one yet.
        fs::write(logs.join("a.test.access.log"), "GET /").unwrap();
        std::os::unix::fs::symlink("/etc/hosts", logs.join("b.test.error.log")).unwrap();
        let found = scan("site", &dir);
        assert_eq!(found.len(), 1);
        empty_in_place(&found[0].path).unwrap();
        assert!(scan("site", &dir).is_empty());
        assert!(empty_in_place(&logs.join("b.test.error.log")).is_err());
    }

    #[test]
    fn the_journal_size_is_read_from_its_own_sentence() {
        let text = "Archived and active journals take up 1.5G in the file system.";
        assert_eq!(parse_journal_usage(text), Some(1_610_612_736));
        assert_eq!(parse_journal_usage("No journal files were found."), None);
    }
}
