//! The slow pages of one site (`GET /accounts/{username}/php/slow-log`): what the account's PHP-FPM
//! master wrote about pages that ran past the site's limit, or that it stopped. The log is the
//! account's own, one for all its sites on one PHP version; only the site's own scripts are shown.

use std::path::Path;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Value, json};
use time::OffsetDateTime;
use xpanel_core::{ErrorCode, PhpHandler, Result};
use xpanel_os::account_logs::fpm_error_log;

use crate::error::xpanel_err;
use crate::log_security::read_tail;
use crate::ports::{AccountRecord, now_iso_millis_utc};
use crate::routes::AgentAppState;

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
const MAX_ROWS: usize = 200;

/// `[31-Dec-2026 16:51:40]`, the server's own time, as UTC.
fn utc(at: &str) -> Option<String> {
    // SAFETY: `struct tm` is plain numbers and a pointer, for which all zeroes is valid.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let at = std::ffi::CString::new(at).ok()?;
    // SAFETY: both strings end in NUL and `tm` is a valid `struct tm` for the whole call.
    let end = unsafe { libc::strptime(at.as_ptr(), c"%d-%b-%Y %H:%M:%S".as_ptr(), &raw mut tm) };
    if end.is_null() {
        return None;
    }
    tm.tm_isdst = -1;
    // SAFETY: `mktime` reads and normalises only `tm`.
    let seconds = unsafe { libc::mktime(&raw mut tm) };
    let at = OffsetDateTime::from_unix_timestamp(seconds).ok()?;
    Some(crate::server_health::iso_millis(at))
}

fn below<'a>(path: &'a str, folder: &str) -> Option<&'a str> {
    path.strip_prefix(folder.trim_end_matches('/'))?
        .strip_prefix('/')
}

/// The slow pages below `folder`, the newest first, without those of the sites in `others`, whose
/// folders can lie inside it.
fn slow_pages(log: &str, folder: &str, others: &[&str]) -> Vec<Value> {
    static LINE: OnceLock<Regex> = OnceLock::new();
    let line = LINE.get_or_init(|| {
        Regex::new(
            r#"^\[([^\]]+)\] WARNING: \[pool [^\]]+\] child \d+, script '([^']*)' \(request: "(\S+) ([^"]*)"\) (executing too slow|execution timed out) \((\d+\.\d+) sec\)"#,
        )
        .expect("the slow page pattern compiles")
    });
    log.lines()
        .rev()
        .filter_map(|l| line.captures(l))
        .filter_map(|c| {
            let script = below(&c[2], folder)?;
            if others.iter().any(|o| below(&c[2], o).is_some()) {
                return None;
            }
            // What follows the question mark can carry a key or a token.
            let path = c[4].split('?').next().unwrap_or_default();
            Some(json!({
                "at": utc(&c[1]), "script": script, "method": &c[3], "path": path,
                "seconds": c[6].parse::<f64>().ok()?, "stopped": &c[5] == "execution timed out",
            }))
        })
        .take(MAX_ROWS)
        .collect()
}

pub fn view(state: &AgentAppState, acc: &AccountRecord, domain_id: Option<&str>) -> Result<Value> {
    let sites = state.store.list_domains(Some(&acc.account.id))?;
    let site = sites
        .iter()
        .find(|d| Some(d.id.as_str()) == domain_id)
        .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "domain not found"))?;
    let Some(php) = site.php.as_ref().filter(|p| p.handler == PhpHandler::Fpm) else {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "only a site that runs through PHP-FPM has a slow log",
        ));
    };
    let path = fpm_error_log(&acc.account.username, &php.version)?;
    let inside: Vec<&str> = sites
        .iter()
        .map(|d| d.doc_root.as_str())
        .filter(|root| below(root, &site.doc_root).is_some())
        .collect();
    let tail = read_tail(Path::new(&path), &site.name, MAX_LOG_BYTES)?;
    Ok(json!({
        "domainId": site.id, "seconds": php.slow_log_seconds,
        "pages": slow_pages(&tail.text, &site.doc_root, &inside),
        "observedAt": now_iso_millis_utc(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What PHP-FPM 8.5 wrote with tracing refused, as on every server of the panel.
    const LOG: &str = r#"[31-Dec-2026 16:51:36] NOTICE: ready to handle connections
[31-Dec-2026 16:51:40] ERROR: failed to ptrace(ATTACH) child 7: Operation not permitted (1)
[31-Dec-2026 16:51:40] WARNING: [pool alice] child 7, script '/home/alice/public_html/shop/slow.php' (request: "GET /shop/slow.php?token=abc") executing too slow (1.313864 sec), logging
[31-Dec-2026 16:51:41] WARNING: [pool alice] child 8, script '/home/alice/public_html2/other.php' (request: "GET /other.php") executing too slow (1.313864 sec), logging
[31-Dec-2026 16:51:47] WARNING: [pool alice] child 7, script '/home/alice/public_html/stuck.php' (request: "POST /stuck.php") execution timed out (5.309253 sec), terminating
[31-Dec-2026 16:51:47] WARNING: [pool alice] child 7 exited on signal 15 (SIGTERM) after 8.316009 seconds from start
"#;

    #[test]
    fn the_slow_pages_of_one_site_are_read_newest_first_without_their_query() {
        let rows = slow_pages(LOG, "/home/alice/public_html/", &[]);
        let brief: Vec<_> = rows
            .iter()
            .map(|r| {
                (
                    r["script"].as_str().unwrap(),
                    r["path"].as_str().unwrap(),
                    r["stopped"] == true,
                )
            })
            .collect();
        assert_eq!(
            brief,
            [
                ("stuck.php", "/stuck.php", true),
                ("shop/slow.php", "/shop/slow.php", false)
            ],
            "another site of the pool stays out"
        );
        let shop = ["/home/alice/public_html/shop"];
        assert_eq!(slow_pages(LOG, "/home/alice/public_html", &shop).len(), 1);
        assert!(!json!(rows).to_string().contains("token"));
        assert_eq!(rows[1]["seconds"], json!(1.313864));
        assert!(rows[0]["at"].as_str().unwrap().ends_with('Z'));
    }

    #[test]
    fn a_time_that_is_none_stays_empty() {
        assert_eq!(utc("yesterday"), None);
    }
}
