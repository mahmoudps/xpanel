//! Security analysis of one site's nginx access log: the last 4 MiB is scanned for SQL
//! injection, cross-site scripting, path traversal, remote file inclusion, command injection,
//! webshell probes and scanner user agents. The path is the site's own edge log, never one the
//! caller names; a log that does not exist is reported as such, never as a clean site.

use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};

use crate::error::xpanel_err;
use crate::ports::{StateSnapshot, is_valid_uuid, now_iso_millis_utc};

/// About 12000 requests, enough for a day of a busy small site.
pub const MAX_SCAN_BYTES: u64 = 4 * 1024 * 1024;
const SAMPLES: usize = 5;
const TOP_CLIENTS: usize = 10;
const TEXT_MAX: usize = 300;
const TYPES: [&str; 7] = [
    "sql-injection",
    "cross-site-scripting",
    "path-traversal",
    "remote-file-inclusion",
    "command-injection",
    "webshell-probe",
    "vulnerability-scanner",
];

fn set(patterns: &[&str]) -> Vec<Regex> {
    patterns
        .iter()
        .map(|p| Regex::new(p).expect("reviewed pattern"))
        .collect()
}

/// Each pattern reads a decoded, lower-cased request target; a request counts once per type.
static TARGET: LazyLock<[(&str, Vec<Regex>); 5]> = LazyLock::new(|| {
    [
        (
            "sql-injection",
            set(&[
                r"\bunion\b[\s/*+]+(?:all[\s/*+]+)?select\b",
                r"\bselect\b[\s/*+(].{0,80}\bfrom\b[\s/*+]",
                r"\binformation_schema\b",
                r#"['"`)]\s*(?:or|and)\s+['"`(]?\w{0,8}['"`]?\s*(?:=|like|>|<)"#,
                r"\b(?:or|and)\s+\d+\s*=\s*\d+",
                r"\b(?:sleep|benchmark|pg_sleep|waitfor\s+delay)\s*\(",
            ]),
        ),
        (
            "cross-site-scripting",
            set(&[
                r"<\s*script\b",
                r"<\s*(?:img|svg|iframe|body)\b[^>]*\bon[a-z]+\s*=",
                r"\bjavascript\s*:",
                r"\bdocument\.(?:cookie|location)\b",
                r#"\bon(?:error|load|mouseover|focus)\s*=\s*['"]?[a-z(]"#,
            ]),
        ),
        (
            "path-traversal",
            set(&[
                r"(?:\.\.[/\\]){2,}",
                r"/etc/(?:passwd|shadow|hosts)\b",
                r"/proc/self/(?:environ|cmdline|fd)\b",
                r"\bwin(?:dows|nt)[/\\]win\.ini\b",
            ]),
        ),
        (
            "remote-file-inclusion",
            set(&[
                r"[?&][^=&]{1,64}=(?:https?|ftp)://[^&]*\.(?:txt|php|sh|jpg)\b",
                r"[?&][^=&]{1,64}=(?:php|phar|expect|zip|data):",
            ]),
        ),
        (
            "command-injection",
            set(&[
                r"[;|`&]\s*(?:cat|ls|id|uname|whoami|wget|curl|nc|bash|sh|python|perl|chmod)\b[\s+%/-]",
                r"\$\(\s*(?:cat|ls|id|uname|whoami|wget|curl)\b",
                r"/bin/(?:ba)?sh\b",
                r"\bcmd\.exe\b",
            ]),
        ),
    ]
});
static WEBSHELL_PATH: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    set(&[
        r"/(?:c99|r57|wso|b374k|alfa|indoxploit|webshell|shell|cmd|phpspy|filesman)[0-9]*\.php\b",
        r"/wp-content/uploads/[^?]*\.php\b",
        r"/\.(?:env|git/config|aws/credentials|htpasswd|ssh/id_rsa)\b",
        r"/(?:phpinfo|info|test)\.php\b[^?]*$",
    ])
});
static SCANNER_AGENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:sqlmap|nikto|nmap|masscan|acunetix|nessus|wpscan|dirbuster|gobuster|feroxbuster|nuclei|havij|zgrab|openvas)\b")
        .expect("reviewed pattern")
});

fn clip(text: &str) -> String {
    let value: String = text
        .chars()
        .map(|c| {
            if c.is_control()
                || ('\u{202a}'..='\u{202e}').contains(&c)
                || ('\u{2066}'..='\u{2069}').contains(&c)
            {
                '?'
            } else {
                c
            }
        })
        .collect();
    if value.chars().count() > TEXT_MAX {
        format!(
            "{}...",
            value.chars().take(TEXT_MAX - 3).collect::<String>()
        )
    } else {
        value
    }
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Attackers encode twice to pass filters, so two passes; a malformed escape stops decoding.
fn decoded(uri: &str) -> String {
    let mut value = uri.replace('+', " ");
    for _ in 0..2 {
        match percent_decode(&value) {
            Some(next) => value = next,
            None => break,
        }
    }
    value.to_lowercase()
}

pub fn classify(uri: &str, agent: &str) -> Vec<&'static str> {
    let target = decoded(uri);
    let path = target.split('?').next().unwrap_or_default();
    let mut found: Vec<&'static str> = TARGET
        .iter()
        .filter(|(_, patterns)| patterns.iter().any(|p| p.is_match(&target)))
        .map(|(t, _)| *t)
        .collect();
    if WEBSHELL_PATH.iter().any(|p| p.is_match(path)) {
        found.push("webshell-probe");
    }
    if SCANNER_AGENT.is_match(&agent.to_lowercase()) {
        found.push("vulnerability-scanner");
    }
    found
}

/// One JSON line of the xPanel nginx access log format.
fn entry(line: &str) -> Option<(String, String, String, String, i64, String)> {
    let v: Value = serde_json::from_str(line).ok()?;
    let text = |k: &str| v[k].as_str().map(str::to_owned);
    let status = v["status"].as_i64().filter(|s| (100..=599).contains(s))?;
    v["body_bytes"].as_u64()?;
    Some((
        text("time")?,
        text("ip")?,
        text("method")?,
        text("uri")?,
        status,
        text("agent")?,
    ))
}

/// The findings by type, the flagged clients and the counters of one scanned tail.
pub fn analyze(lines: &[&str]) -> Value {
    let mut groups: std::collections::BTreeMap<
        &str,
        (u64, std::collections::BTreeSet<String>, Vec<Value>),
    > = Default::default();
    let mut clients: std::collections::BTreeMap<String, u64> = Default::default();
    let (mut requests, mut unparsed, mut flagged) = (0u64, 0u64, 0u64);
    for line in lines {
        let Some((time, ip, method, uri, status, agent)) = entry(line) else {
            if !line.trim().is_empty() {
                unparsed += 1;
            }
            continue;
        };
        requests += 1;
        let types = classify(&uri, &agent);
        if types.is_empty() {
            continue;
        }
        flagged += 1;
        *clients.entry(ip.clone()).or_default() += 1;
        for t in types {
            let g = groups.entry(t).or_default();
            g.0 += 1;
            g.1.insert(ip.clone());
            if g.2.len() < SAMPLES {
                g.2.push(json!({ "time": clip(&time), "ip": clip(&ip), "method": clip(&method), "uri": clip(&uri), "status": status }));
            }
        }
    }
    let findings: Vec<Value> = TYPES
        .iter()
        .filter_map(|t| {
            groups
                .get(t)
                .map(|g| json!({ "type": t, "count": g.0, "clients": g.1.len(), "samples": g.2 }))
        })
        .collect();
    let mut top: Vec<(String, u64)> = clients.into_iter().collect();
    top.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let top: Vec<Value> = top
        .into_iter()
        .take(TOP_CLIENTS)
        .map(|(ip, n)| json!({ "ip": clip(&ip), "requests": n }))
        .collect();
    json!({ "findings": findings, "topClients": top, "requests": requests, "unparsed": unparsed, "flagged": flagged })
}

/// The log of one kind of the site serving `domain_id`: its path, the site's main name and the
/// owning account's username.
pub struct SiteLog {
    pub path: String,
    pub site: String,
    pub username: String,
}

/// The access (`error == false`) or error log of the site serving `domain_id`.
pub fn site_log(snapshot: &StateSnapshot, domain_id: &str, error: bool) -> Result<SiteLog> {
    if !is_valid_uuid(domain_id) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "choose one site by its domain id",
        ));
    }
    let domain = snapshot
        .domains
        .iter()
        .find(|d| d.id == domain_id)
        .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "domain not found"))?;
    let account = snapshot
        .accounts
        .iter()
        .find(|a| a.account.id == domain.account_id)
        .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "domain not found"))?;
    let domains: Vec<xpanel_os::Domain> = snapshot
        .domains
        .iter()
        .filter(|d| d.account_id == account.account.id)
        .map(crate::compiler::to_os_domain)
        .collect();
    let groups = xpanel_os::web::group_sites(&account.account, &domains).map_err(|_| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "the saved site configuration requires review",
        )
    })?;
    let group = groups
        .iter()
        .find(|g| g.main.id == domain_id || g.aliases.iter().any(|a| a.id == domain_id))
        .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "domain is not served by a site"))?;
    let username = &account.account.username;
    let site = &group.main.name;
    let path = if error {
        xpanel_os::account_logs::nginx_error_log(username, site)
    } else {
        xpanel_os::account_logs::nginx_access_log(username, site)
    }
    .map_err(|e| xpanel_err(ErrorCode::PreconditionFailed, e.message))?;
    Ok(SiteLog {
        path,
        site: site.clone(),
        username: username.clone(),
    })
}

/// The last bytes of a site log, read without following a link; a cut first line is dropped.
pub struct LogTail {
    pub exists: bool,
    pub size: u64,
    /// The file's last change, ISO 8601 UTC.
    pub mtime: Option<String>,
    pub text: String,
    /// The whole file was read.
    pub complete: bool,
}

/// Reads the last `max` bytes of the site log `path` of `site`.
pub fn read_tail(path: &Path, site: &str, max: u64) -> Result<LogTail> {
    let unreadable = |e: std::io::Error| {
        xpanel_err(
            ErrorCode::ServiceUnavailable,
            format!("the log of {site} could not be read: {e}"),
        )
    };
    let not_regular = || {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("the log of {site} is not a regular file"),
        )
    };
    // The account can write in the folder of its PHP logs: a link there is never followed.
    let mut file = match std::fs::File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(LogTail {
                exists: false,
                size: 0,
                mtime: None,
                text: String::new(),
                complete: true,
            });
        }
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => return Err(not_regular()),
        Err(e) => return Err(unreadable(e)),
        Ok(file) => file,
    };
    let m = file.metadata().map_err(unreadable)?;
    if !m.is_file() {
        return Err(not_regular());
    }
    let start = m.len().saturating_sub(max);
    file.seek(SeekFrom::Start(start)).map_err(unreadable)?;
    let mut bytes = Vec::new();
    file.take(max).read_to_end(&mut bytes).map_err(unreadable)?;
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if start > 0 {
        text = text
            .split_once('\n')
            .map(|(_, rest)| rest.to_string())
            .unwrap_or_default();
    }
    let mtime = m
        .modified()
        .ok()
        .map(|t| crate::server_health::iso_millis(t.into()));
    Ok(LogTail {
        exists: true,
        size: m.len(),
        mtime,
        text,
        complete: start == 0,
    })
}

/// Scans the last `MAX_SCAN_BYTES` of `path`.
pub fn report(path: &Path, site: &str) -> Result<Value> {
    let tail = read_tail(path, site, MAX_SCAN_BYTES)?;
    let lines: Vec<&str> = tail.text.split('\n').collect();
    let a = analyze(&lines);
    Ok(json!({
        "site": site,
        "observedAt": now_iso_millis_utc(),
        "scan": {
            "fileExists": tail.exists,
            "sizeBytes": tail.size,
            "scannedBytes": tail.text.len(),
            "complete": tail.complete,
            "requests": a["requests"],
            "unparsed": a["unparsed"],
            "flagged": a["flagged"],
        },
        "findings": a["findings"],
        "topClients": a["topClients"],
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_log_tail_starts_at_a_whole_line_and_says_when_it_was_cut() {
        let dir = crate::test_dir::TestDir::new("xpanel-tail");
        let path = dir.join("a.test.error.log");
        assert!(!read_tail(&path, "a.test", 16).unwrap().exists);
        std::fs::write(&path, "first line\nsecond\nthird\n").unwrap();
        let whole = read_tail(&path, "a.test", 1024).unwrap();
        assert!(whole.complete);
        assert_eq!(whole.text, "first line\nsecond\nthird\n");
        let cut = read_tail(&path, "a.test", 10).unwrap();
        assert!(!cut.complete);
        assert_eq!((cut.size, cut.text.as_str()), (24, "third\n"));
        let link = dir.join("link.log");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(read_tail(&link, "a.test", 1024).is_err());
    }

    fn line(ip: &str, uri: &str, agent: &str) -> String {
        json!({ "time": "2026-12-16T10:00:00+00:00", "host": "a.test", "ip": ip, "method": "GET", "uri": uri, "status": 200, "body_bytes": 10, "referer": "-", "agent": agent }).to_string()
    }

    #[test]
    fn requests_are_classified_from_the_decoded_target() {
        assert_eq!(
            classify("/?id=1%2520UNION%2520SELECT%2520pass", "x"),
            ["sql-injection"]
        );
        assert_eq!(
            classify("/?q=%3Cscript%3Ealert(1)", "x"),
            ["cross-site-scripting"]
        );
        assert_eq!(classify("/../../../etc/passwd", "x"), ["path-traversal"]);
        assert_eq!(
            classify("/wp-content/uploads/x.php", "x"),
            ["webshell-probe"]
        );
        assert_eq!(classify("/", "sqlmap/1.7"), ["vulnerability-scanner"]);
        assert!(classify("/blog/select-a-theme", "Mozilla").is_empty());
    }

    #[test]
    fn a_scan_counts_requests_findings_and_clients() {
        let lines = [
            line("198.51.100.7", "/?id=1 or 1=1", "x"),
            line("198.51.100.7", "/.env", "x"),
            line("203.0.113.9", "/index.html", "Mozilla"),
            "not json".to_owned(),
        ];
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let a = analyze(&refs);
        assert_eq!(
            (
                a["requests"].as_u64(),
                a["unparsed"].as_u64(),
                a["flagged"].as_u64()
            ),
            (Some(3), Some(1), Some(2))
        );
        assert_eq!(a["findings"][0]["type"], "sql-injection");
        assert_eq!(a["findings"][1]["type"], "webshell-probe");
        assert_eq!(
            a["topClients"],
            json!([{ "ip": "198.51.100.7", "requests": 2 }])
        );
    }

    #[test]
    fn a_missing_log_is_reported_not_clean() {
        let dir = crate::test_dir::TestDir::new("xpanel-ls");
        let path = dir.join("access.log");
        let r = report(&path, "a.test").unwrap();
        assert_eq!(r["scan"]["fileExists"], false);
        std::fs::write(
            &path,
            format!("{}\n", line("198.51.100.7", "/?a=<script>", "x")),
        )
        .unwrap();
        let r = report(&path, "a.test").unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            (
                r["scan"]["fileExists"].as_bool(),
                r["scan"]["flagged"].as_u64()
            ),
            (Some(true), Some(1))
        );
        assert_eq!(r["findings"][0]["type"], "cross-site-scripting");
    }
}
