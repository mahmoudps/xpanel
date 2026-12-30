//! A cPanel account reached with its own sign-in over HTTPS (port 2083), without root or reseller
//! access: cPanel's API is the access the account has, so nothing is installed on the source.
//!
//! Root confirms the certificate the source presents and every request pins its key, as an SSH
//! host key is pinned. The password or API token travels only in a curl configuration on
//! standard input, never as an argument, and is not kept after the request.
//!
//! `backup` has cPanel make its own full backup in the account's home, downloads it and removes
//! it from the source. `stream` is for an account without room for that: the backup is made
//! without the home, and the home is streamed and written here as the archive's second part,
//! so the reader sees the archive the SSH low-space method produces.

use std::collections::BTreeSet;
use std::io::{BufReader, Read, Write};
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use std::time::Duration;

use flate2::Compression;
use flate2::read::MultiGzDecoder;
use flate2::write::GzEncoder;
use serde_json::{Value, json};
use xpanel_core::validation::{is_cpanel_user, is_source_host};
use xpanel_core::{ErrorCode, Result};
use xpanel_os::crypto::base64_encode;

use super::{Removed, STEP_TIMEOUT, invalid, io_err, read_back, room};
use crate::cpanel_import::home_list::{Home, Listed};
use crate::error::xpanel_err;
use crate::executor::LinuxHostExecutor;
use crate::job_progress;
use crate::transfer_source::{self, CURL, OPENSSL, STATUS_MARK};

/// An API reply is a listing or a status, never a file.
const MAX_REPLY_BYTES: usize = 8 * 1024 * 1024;
const CALL_TIMEOUT_SECS: u64 = 120;
const POLL_EVERY: Duration = Duration::from_secs(10);
const MAX_LISTED: usize = 500;

#[derive(Clone)]
struct Account {
    host: String,
    port: u16,
    user: String,
    /// The `Authorization` header value.
    auth: String,
    pin: String,
}

fn refused(message: impl Into<String>) -> xpanel_core::XpanelError {
    xpanel_err(ErrorCode::PreconditionFailed, message)
}

fn host_port(body: &Value) -> Result<(String, u16)> {
    let host = body["host"]
        .as_str()
        .filter(|h| is_source_host(h))
        .ok_or_else(|| invalid("the source host must be a DNS name or an IPv4 address"))?;
    let port = match &body["port"] {
        Value::Null => 2083,
        p => p
            .as_u64()
            .and_then(|p| u16::try_from(p).ok())
            .filter(|p| *p > 0)
            .ok_or_else(|| invalid("the cPanel port must be 1 to 65535"))?,
    };
    Ok((host.to_ascii_lowercase(), port))
}

/// A cPanel API token: letters and digits, as cPanel issues them.
fn is_api_token(value: &str) -> bool {
    (16..=128).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn parse_account(body: &Value) -> Result<Account> {
    let (host, port) = host_port(body)?;
    let user = body["cpanelUser"]
        .as_str()
        .filter(|u| is_cpanel_user(u))
        .ok_or_else(|| invalid("the cPanel username is invalid"))?;
    let pin = body["tlsFingerprint"]
        .as_str()
        .filter(|p| transfer_source::is_tls_pin(p))
        .ok_or_else(|| invalid("a confirmed SHA-256 certificate fingerprint is required"))?;
    let auth = match (&body["password"], &body["token"]) {
        (Value::String(p), Value::Null)
            if (1..=512).contains(&p.len()) && !p.chars().any(char::is_control) =>
        {
            format!("Basic {}", base64_encode(format!("{user}:{p}").as_bytes()))
        }
        (Value::Null, Value::String(t)) if is_api_token(t) => format!("cpanel {user}:{t}"),
        _ => {
            return Err(invalid(
                "send the account's password or one of its API tokens",
            ));
        }
    };
    Ok(Account {
        host,
        port,
        user: user.to_owned(),
        auth,
        pin: pin.to_owned(),
    })
}

/// A query value, percent-encoded.
fn q(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect()
}

/// The curl configuration of one request. It carries the sign-in, so it goes on standard input.
/// `path` is built here from fixed text and percent-encoded values.
fn curl_config(acc: &Account, spki: &str, path: &str, more: &[String]) -> String {
    let mut lines = vec![
        format!("url = \"https://{}:{}{path}\"", acc.host, acc.port),
        format!("header = \"Authorization: {}\"", acc.auth),
        "proto = \"=https\"".to_owned(),
        "connect-timeout = 15".to_owned(),
        "silent".to_owned(),
        "show-error".to_owned(),
        // The pinned key decides: cPanel's own certificate is usually self-signed.
        format!("pinnedpubkey = \"sha256//{spki}\""),
        "insecure".to_owned(),
    ];
    lines.extend(more.iter().cloned());
    lines.join("\n") + "\n"
}

/// One JSON reply of the source, as that account.
async fn reply(acc: &Account, spki: &str, path: &str) -> Result<Value> {
    let executor =
        LinuxHostExecutor::with_limits((CALL_TIMEOUT_SECS + 5) * 1000, MAX_REPLY_BYTES + 4096);
    let config = curl_config(
        acc,
        spki,
        path,
        &[
            format!("max-filesize = {MAX_REPLY_BYTES}"),
            format!("max-time = {CALL_TIMEOUT_SECS}"),
            format!(
                "write-out = \"{}%{{http_code}} %{{content_type}}\"",
                STATUS_MARK.replace('\n', "\\n")
            ),
        ],
    );
    let out = executor
        .run_command_input(
            &[CURL, "-q", "--config", "-"].map(str::to_owned),
            None,
            Some(config.as_bytes()),
        )
        .await
        .map_err(|_| refused("the source did not answer over the confirmed HTTPS channel"))?;
    let (status, _, text) = transfer_source::parse_reply(&out.stdout)
        .filter(|_| out.ok)
        .ok_or_else(|| refused("the source did not answer over the confirmed HTTPS channel"))?;
    match status {
        200 => serde_json::from_str(&text)
            .map_err(|_| refused("the source answered something that is not cPanel's API")),
        401 | 403 => Err(xpanel_err(
            ErrorCode::Forbidden,
            "the source refused the sign-in: check the username and password; an account with \
             two-factor sign-in needs one of its API tokens",
        )),
        other => Err(refused(format!("the source answered HTTP {other}"))),
    }
}

/// The first error text of an API reply, without control characters.
fn api_error(errors: &Value) -> String {
    let text = match errors {
        Value::Array(list) => list.first().and_then(Value::as_str).unwrap_or(""),
        Value::String(s) => s,
        _ => "",
    };
    let clean: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(300)
        .collect();
    if clean.trim().is_empty() {
        "no reason given".to_owned()
    } else {
        clean.trim().to_owned()
    }
}

/// `data` of a UAPI call.
async fn uapi(
    acc: &Account,
    spki: &str,
    module: &str,
    function: &str,
    query: &str,
) -> Result<Value> {
    let path = format!("/execute/{module}/{function}?{query}");
    let mut got = reply(acc, spki, &path).await?;
    if got["status"] != 1 {
        return Err(refused(format!(
            "cPanel refused {module}::{function}: {}",
            api_error(&got["errors"])
        )));
    }
    Ok(got["data"].take())
}

/// `data` of a cPanel API 2 call, for the two things UAPI does not offer: the state of a full
/// backup and removing a file.
async fn api2(
    acc: &Account,
    spki: &str,
    module: &str,
    function: &str,
    query: &str,
) -> Result<Value> {
    let path = format!(
        "/json-api/cpanel?cpanel_jsonapi_apiversion=2&cpanel_jsonapi_module={module}&cpanel_jsonapi_func={function}&{query}"
    );
    let mut got = reply(acc, spki, &path).await?;
    let result = &got["cpanelresult"];
    if !result["error"].is_null() || !result["data"].is_array() {
        return Err(refused(format!(
            "cPanel refused {module}::{function}: {}",
            api_error(&result["error"])
        )));
    }
    Ok(got["cpanelresult"]["data"].take())
}

/// What the source presents, for root to compare and confirm. Nothing is sent to it.
pub async fn certificate(body: &Value) -> Result<Value> {
    let (host, port) = host_port(body)?;
    let executor = LinuxHostExecutor::with_limits(30_000, 256 * 1024);
    let leaf = transfer_source::presented_leaf(&host, &host, port).await?;
    let pem = format!(
        "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
        base64_encode(&leaf)
    );
    let shown = executor
        .run_command_input(
            &[
                OPENSSL, "x509", "-noout", "-subject", "-issuer", "-enddate", "-nameopt", "RFC2253",
            ]
            .map(str::to_owned),
            None,
            Some(pem.as_bytes()),
        )
        .await?;
    let field = |name: &str| {
        shown
            .stdout
            .lines()
            .find_map(|l| l.strip_prefix(name))
            .map(|v| {
                v.trim()
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(300)
                    .collect::<String>()
            })
    };
    Ok(json!({
        "certificate": {
            "host": host,
            "port": port,
            "fingerprint": transfer_source::cert_fingerprint(&leaf),
            "subject": field("subject="),
            "issuer": field("issuer="),
            "notAfter": field("notAfter="),
        },
    }))
}

fn megabytes(v: &Value) -> Option<u64> {
    let n = v.as_f64().or_else(|| v.as_str()?.trim().parse().ok())?;
    (n.is_finite() && n >= 0.0).then_some((n * 1024.0 * 1024.0) as u64)
}

fn names(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| d.as_str())
        .filter(|d| crate::ports::is_valid_domain_name(d).is_ok())
        .take(MAX_LISTED)
        .map(str::to_ascii_lowercase)
        .collect()
}

/// The method an account can use: its own full backup when the quota has room for it, the
/// stream when it has not.
fn method_for(used: Option<u64>, free: Option<u64>) -> (&'static str, &'static str) {
    match (used, free) {
        (Some(used), Some(free)) if free < used => (
            "stream",
            "the account has no room for a backup of its home; the home is streamed",
        ),
        _ => ("backup", "the account has room for its own full backup"),
    }
}

/// What the account holds, read as that account, and the method it can use.
pub async fn inventory(body: &Value) -> Result<Value> {
    let acc = parse_account(body)?;
    let executor = LinuxHostExecutor::with_limits(30_000, 256 * 1024);
    let spki = transfer_source::spki_pin(&executor, &acc.host, acc.port, &acc.pin).await?;
    let domains = uapi(&acc, &spki, "DomainInfo", "list_domains", "").await?;
    let quota = uapi(&acc, &spki, "Quota", "get_quota_info", "").await?;
    let databases = uapi(&acc, &spki, "Mysql", "list_databases", "").await?;
    let mailboxes = uapi(&acc, &spki, "Email", "list_pops", "").await?;
    let used = megabytes(&quota["megabytes_used"]);
    // A limit of 0 is no limit.
    let free = megabytes(&quota["megabyte_limit"])
        .filter(|limit| *limit > 0)
        .and_then(|_| megabytes(&quota["megabytes_remain"]));
    let (method, reason) = method_for(used, free);
    Ok(json!({
        "account": {
            "cpanelUser": acc.user,
            "mainDomain": domains["main_domain"].as_str().map(str::to_ascii_lowercase),
            "addonDomains": names(&domains["addon_domains"]),
            "subDomains": names(&domains["sub_domains"]),
            "parkedDomains": names(&domains["parked_domains"]),
            "databases": databases.as_array().into_iter().flatten().take(MAX_LISTED).filter_map(|d| {
                Some(json!({ "name": d["database"].as_str()?, "bytes": d["disk_usage"].as_u64() }))
            }).collect::<Vec<_>>(),
            "mailboxes": mailboxes.as_array().map(Vec::len),
            "diskUsedBytes": used,
            "quotaFreeBytes": free,
        },
        "method": method,
        "reason": reason,
    }))
}

/// The full backups in the account's home: `(file, complete, started)`.
async fn full_backups(acc: &Account, spki: &str) -> Result<Vec<(String, bool, Option<u64>)>> {
    let listed = api2(acc, spki, "Backups", "listfullbackups", "").await?;
    Ok(listed
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| {
            let file = b["file"]
                .as_str()
                .filter(|f| is_backup_name(f, &acc.user))?;
            Some((
                file.to_owned(),
                b["status"] == "complete",
                b["time"]
                    .as_u64()
                    .or_else(|| b["time"].as_str()?.parse().ok()),
            ))
        })
        .collect())
}

/// `backup-<date>_<time>_<user>.tar.gz`, the only name cPanel gives a full backup.
fn is_backup_name(name: &str, user: &str) -> bool {
    name.strip_prefix("backup-")
        .and_then(|rest| rest.strip_suffix(&format!("_{user}.tar.gz")))
        .is_some_and(|stamp| {
            (8..=40).contains(&stamp.len())
                && stamp
                    .bytes()
                    .all(|b| b.is_ascii_digit() || b".-_".contains(&b))
        })
}

/// Has cPanel make a full backup (with or without the home) and answers its name and the time
/// it started by the source's clock, once the source lists it as complete.
async fn make_backup(acc: &Account, spki: &str, with_home: bool) -> Result<(String, u64)> {
    let before: BTreeSet<String> = full_backups(acc, spki)
        .await?
        .into_iter()
        .map(|(file, ..)| file)
        .collect();
    let home = if with_home { "include" } else { "skip" };
    uapi(
        acc,
        spki,
        "Backup",
        "fullbackup_to_homedir",
        &format!("homedir={home}"),
    )
    .await?;
    let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
    loop {
        tokio::time::sleep(POLL_EVERY).await;
        let done = full_backups(acc, spki)
            .await?
            .into_iter()
            .filter(|(file, complete, _)| *complete && !before.contains(file))
            .max_by_key(|(_, _, started)| *started);
        if let Some((file, _, started)) = done {
            let started = started
                .filter(|s| (1..=4_102_444_800).contains(s))
                .ok_or_else(|| refused("the source did not say when its backup started"))?;
            return Ok((file, started));
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(refused("the source did not finish its backup in time"));
        }
    }
}

/// Downloads `file` of the account's home into `target` (new, 0640).
async fn download(acc: &Account, spki: &str, file: &str, target: &Path) -> Result<()> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o640)
        .custom_flags(libc::O_NOFOLLOW)
        .open(target)
        .map_err(io_err)?;
    let executor = LinuxHostExecutor::with_limits(STEP_TIMEOUT.as_millis() as u64, 64 * 1024);
    let config = curl_config(
        acc,
        spki,
        &format!("/download?skipencode=1&file={}", q(file)),
        &[
            format!("output = \"{}\"", target.display()),
            format!("max-filesize = {}", room(target)),
            format!("max-time = {}", STEP_TIMEOUT.as_secs()),
            "fail".to_owned(),
        ],
    );
    job_progress::phase("copying");
    // cPanel names no size for the backup it made.
    let out = job_progress::watch_size(
        target,
        None,
        executor.run_command_input(
            &[CURL, "-q", "--config", "-"].map(str::to_owned),
            None,
            Some(config.as_bytes()),
        ),
    )
    .await?;
    if !out.ok {
        return Err(super::fetch_failed("downloading the backup", &out.stderr));
    }
    Ok(())
}

/// The folder every entry of the archive is under.
fn archive_top(archive: &Path) -> Result<String> {
    let file = std::fs::File::open(archive).map_err(io_err)?;
    let mut tar = tar::Archive::new(MultiGzDecoder::new(BufReader::new(file)));
    let unreadable = || refused("the source's backup is not a cPanel account backup");
    let first = tar
        .entries()
        .map_err(|_| unreadable())?
        .next()
        .ok_or_else(unreadable)?
        .map_err(|_| unreadable())?;
    let path = String::from_utf8_lossy(&first.path_bytes()).into_owned();
    path.trim_start_matches("./")
        .split('/')
        .next()
        .filter(|top| !top.is_empty() && *top != ".." && !top.chars().any(char::is_control))
        .map(str::to_owned)
        .ok_or_else(unreadable)
}

/// Stops a stream that grows past the import limit, and tells the job how much it wrote.
struct Capped<W> {
    inner: W,
    written: u64,
    max: u64,
}

impl<W: Write> Write for Capped<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.written + buf.len() as u64 > self.max {
            return Err(std::io::Error::other(
                "the home is larger than the import limit",
            ));
        }
        let n = self.inner.write(buf)?;
        self.written += n as u64;
        job_progress::bytes(self.written, None);
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Reads cPanel's home stream (a gzip tar rooted at the home) and adds it to `out` as a gzip
/// part whose entries are `<top>/homedir/<path>`: the archive form of a home fetched apart.
/// With `home`, only what it lacks or holds otherwise is added.
fn reroot_home(
    stream: impl Read,
    out: impl Write,
    top: &str,
    mut home: Option<&mut Home>,
) -> std::io::Result<()> {
    let mut source = tar::Archive::new(MultiGzDecoder::new(stream));
    let mut part = tar::Builder::new(GzEncoder::new(out, Compression::fast()));
    let rooted = |raw: &[u8]| {
        let mut rel = raw;
        while let Some(rest) = rel.strip_prefix(b"./") {
            rel = rest;
        }
        let rel = rel.strip_suffix(b"/").unwrap_or(rel);
        (!rel.is_empty() && rel != b".")
            .then(|| [format!("{top}/homedir/").as_bytes(), rel].concat())
    };
    for entry in source.entries()? {
        let mut entry = entry?;
        let Some(name) = rooted(&entry.path_bytes()) else {
            continue;
        };
        let mut header = entry.header().clone();
        let kind = header.entry_type();
        let target = entry
            .link_name_bytes()
            .map(|t| t.into_owned())
            .unwrap_or_default();
        // A hard link names another entry of the same stream.
        let target = if kind.is_hard_link() {
            rooted(&target).unwrap_or(target)
        } else {
            target
        };
        if let Some(home) = home.as_deref_mut() {
            let wanted = Listed::of(&header, entry.size(), &name, &target)
                .map(|item| home.wants_entry(&item))
                .transpose()
                .map_err(|e| std::io::Error::other(e.message))?;
            if wanted != Some(true) {
                continue;
            }
        }
        let name = Path::new(std::ffi::OsStr::from_bytes(&name));
        if kind.is_symlink() || kind.is_hard_link() {
            part.append_link(
                &mut header,
                name,
                Path::new(std::ffi::OsStr::from_bytes(&target)),
            )?;
        } else {
            part.append_data(&mut header, name, &mut entry)?;
        }
    }
    part.into_inner()?.finish()?.flush()
}

/// Streams the account's home from the source into the end of `archive`.
fn append_home(config: &str, archive: &Path, top: &str, home: Option<&mut Home>) -> Result<()> {
    use std::process::Stdio;
    let failed = |what: &str| refused(format!("the home could not be streamed: {what}"));
    let room = room(archive);
    let out = std::fs::OpenOptions::new()
        .append(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(archive)
        .map_err(io_err)?;
    let mut child = crate::executor::host_program(CURL)
        .args(["-q", "--config", "-"])
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(io_err)?;
    // curl reads its whole configuration before it sends anything.
    let sent = child
        .stdin
        .take()
        .map(|mut stdin| stdin.write_all(config.as_bytes()))
        .unwrap_or(Ok(()));
    let stream = child.stdout.take();
    let copied = match (sent, stream) {
        (Ok(()), Some(stream)) => reroot_home(
            BufReader::new(stream),
            Capped {
                inner: &out,
                written: 0,
                max: room,
            },
            top,
            home,
        ),
        _ => Err(std::io::Error::other("curl did not start")),
    };
    if copied.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().map_err(io_err)?;
    copied.map_err(|e| failed(&e.to_string()))?;
    if !status.success() {
        return Err(failed("the source closed the connection"));
    }
    out.sync_all().map_err(io_err)
}

/// Fetches the account's archive as `<state>/server/transfers/cpanel/<id>.tar.gz`. A sync
/// always streams: fresh dumps and settings, and what `home` lacks or holds otherwise.
pub(super) async fn fetch(
    state_root: &Path,
    id: &str,
    body: &Value,
    mut home: Option<Home>,
) -> Result<(Value, Option<Home>)> {
    let acc = parse_account(body)?;
    let with_home = match body["mode"].as_str() {
        Some("backup") => home.is_none(),
        Some("stream") => false,
        _ => return Err(invalid("mode is backup or stream")),
    };
    job_progress::phase("exporting");
    job_progress::item(Some(&acc.user));
    let executor = LinuxHostExecutor::with_limits(30_000, 256 * 1024);
    let spki = transfer_source::spki_pin(&executor, &acc.host, acc.port, &acc.pin).await?;

    let target_dir = state_root.join("server/transfers/cpanel");
    let part = target_dir.join(format!("{id}.tar.gz.part"));
    let _ = std::fs::remove_file(&part);
    let guard = Removed(part.clone());

    let (file, started) = make_backup(&acc, &spki, with_home).await?;
    let downloaded = download(&acc, &spki, &file, &part).await;
    // The backup is this fetch's own file: it leaves the source whether or not it arrived.
    let removed = api2(
        &acc,
        &spki,
        "Fileman",
        "fileop",
        &format!("op=unlink&doubledecode=0&sourcefiles={}", q(&file)),
    )
    .await;
    downloaded?;
    if !with_home {
        let config = curl_config(
            &acc,
            &spki,
            "/getbackup/backup-home.tar.gz",
            &[
                format!("max-time = {}", STEP_TIMEOUT.as_secs()),
                "fail".to_owned(),
            ],
        );
        let archive = part.clone();
        job_progress::phase("home");
        home = job_progress::blocking(move || {
            let top = archive_top(&archive)?;
            append_home(&config, &archive, &top, home.as_mut())?;
            Ok::<_, xpanel_core::XpanelError>(home)
        })
        .await
        .map_err(|_| refused("the home stream stopped"))??;
    }
    let (bytes, sha256) = read_back(&part).await?;
    std::fs::rename(&part, target_dir.join(format!("{id}.tar.gz"))).map_err(io_err)?;
    std::mem::forget(guard);
    let fetched = json!({
        "archive": id,
        "bytes": bytes,
        "sha256": sha256,
        "sourceStartedAt": started,
        // Named for the review when the source kept the file.
        "sourceLeftover": removed.is_err().then_some(file),
    });
    Ok((fetched, home))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(extra: Value) -> Value {
        let pin = ["AB"; 32].join(":");
        let mut b =
            json!({ "host": "CP.Example.Test", "cpanelUser": "bob", "tlsFingerprint": pin });
        b.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        b
    }

    #[test]
    fn the_sign_in_is_a_password_or_a_token_and_never_reaches_the_url() {
        let acc = parse_account(&body(json!({ "password": "p\"a\\ss wörd" }))).unwrap();
        assert_eq!((acc.host.as_str(), acc.port), ("cp.example.test", 2083));
        let config = curl_config(&acc, "PIN=", "/execute/Quota/get_quota_info?", &[]);
        assert!(
            config.starts_with(
                "url = \"https://cp.example.test:2083/execute/Quota/get_quota_info?\"\n"
            )
        );
        assert!(config.contains(&format!(
            "header = \"Authorization: Basic {}\"",
            base64_encode("bob:p\"a\\ss wörd".as_bytes())
        )));
        assert!(
            config.contains("pinnedpubkey = \"sha256//PIN=\"")
                && config.contains("proto = \"=https\"")
        );
        assert!(!config.contains("wörd"));

        let token = parse_account(&body(
            json!({ "token": "ABCDEFGHIJKLMNOP1234", "port": 2443 }),
        ))
        .unwrap();
        assert_eq!(token.auth, "cpanel bob:ABCDEFGHIJKLMNOP1234");
        assert_eq!(token.port, 2443);

        for bad in [
            json!({}),
            json!({ "password": "a", "token": "ABCDEFGHIJKLMNOP1234" }),
            json!({ "password": "line\nbreak" }),
            json!({ "token": "short" }),
            json!({ "token": "has\"quote-ABCDEFGHIJKL" }),
            json!({ "password": "x", "tlsFingerprint": "AB:CD" }),
            json!({ "password": "x", "cpanelUser": "../root" }),
            json!({ "password": "x", "host": "bad host" }),
            json!({ "password": "x", "port": 0 }),
        ] {
            assert!(parse_account(&body(bad.clone())).is_err(), "{bad}");
        }
    }

    #[test]
    fn query_values_are_encoded_and_only_cpanel_backup_names_are_taken() {
        assert_eq!(
            q("backup-1.2.2026_03-04-05_bob.tar.gz"),
            "backup-1.2.2026_03-04-05_bob.tar.gz"
        );
        assert_eq!(q("a b&c=/"), "a%20b%26c%3D%2F");
        assert!(is_backup_name(
            "backup-12.21.2026_09-30-00_bob.tar.gz",
            "bob"
        ));
        for bad in [
            "backup-12.21.2026_09-30-00_alice.tar.gz",
            "backup-../../etc/passwd_bob.tar.gz",
            "backup-_bob.tar.gz",
            "notes_bob.tar.gz",
        ] {
            assert!(!is_backup_name(bad, "bob"), "{bad}");
        }
    }

    #[test]
    fn an_account_without_room_for_its_home_is_streamed() {
        assert_eq!(method_for(Some(900), Some(100)).0, "stream");
        assert_eq!(method_for(Some(100), Some(900)).0, "backup");
        // No limit, or a source that does not say: cPanel's own backup.
        assert_eq!(method_for(Some(900), None).0, "backup");
        assert_eq!(method_for(None, None).0, "backup");
        assert_eq!(megabytes(&json!("1.5")), Some(1_572_864));
        assert_eq!(megabytes(&json!(2)), Some(2 * 1024 * 1024));
        assert_eq!(megabytes(&json!("-1")), None);
    }

    fn home_stream() -> Vec<u8> {
        let mut b = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        let mut add =
            |kind: tar::EntryType, path: &str, mtime: u64, data: &[u8], link: Option<&str>| {
                let mut h = tar::Header::new_gnu();
                h.set_entry_type(kind);
                h.set_mode(0o644);
                h.set_mtime(mtime);
                h.set_size(data.len() as u64);
                match link {
                    Some(t) => b.append_link(&mut h, path, t).unwrap(),
                    None => b.append_data(&mut h, path, data).unwrap(),
                }
            };
        add(tar::EntryType::Directory, "./", 10, b"", None);
        add(tar::EntryType::Directory, "./public_html/", 10, b"", None);
        add(
            tar::EntryType::Regular,
            "./public_html/old.php",
            10,
            b"old",
            None,
        );
        add(
            tar::EntryType::Regular,
            "./public_html/new.php",
            50,
            b"new!",
            None,
        );
        add(
            tar::EntryType::Symlink,
            "./www",
            50,
            b"",
            Some("public_html"),
        );
        add(
            tar::EntryType::Link,
            "./public_html/same.php",
            50,
            b"",
            Some("./public_html/new.php"),
        );
        drop(add);
        b.into_inner().unwrap().finish().unwrap()
    }

    fn entries(part: &[u8]) -> Vec<(String, String, Vec<u8>)> {
        let mut tar = tar::Archive::new(MultiGzDecoder::new(part));
        tar.entries()
            .unwrap()
            .map(|e| {
                let mut e = e.unwrap();
                let mut data = Vec::new();
                e.read_to_end(&mut data).unwrap();
                (
                    String::from_utf8_lossy(&e.path_bytes()).into_owned(),
                    e.link_name_bytes()
                        .map(|l| String::from_utf8_lossy(&l).into_owned())
                        .unwrap_or_default(),
                    data,
                )
            })
            .collect()
    }

    #[test]
    fn the_home_stream_becomes_the_archives_home_part() {
        let mut out = Vec::new();
        reroot_home(
            home_stream().as_slice(),
            &mut out,
            "backup-1.2.2026_03-04-05_bob",
            None,
        )
        .unwrap();
        let all = entries(&out);
        let top = "backup-1.2.2026_03-04-05_bob/homedir";
        assert_eq!(
            all.iter().map(|(p, ..)| p.as_str()).collect::<Vec<_>>(),
            [
                &format!("{top}/public_html"),
                &format!("{top}/public_html/old.php"),
                &format!("{top}/public_html/new.php"),
                &format!("{top}/www"),
                &format!("{top}/public_html/same.php"),
            ]
        );
        assert_eq!(all[2].2, b"new!");
        // A symlink keeps its target; a hard link follows its entry into the new root.
        assert_eq!(all[3].1, "public_html");
        assert_eq!(all[4].1, format!("{top}/public_html/new.php"));
    }

    #[tokio::test]
    async fn a_sync_keeps_of_the_home_stream_what_this_home_lacks_whatever_its_date() {
        let dir = crate::test_dir::TestDir::new("xpanel-reroot");
        std::fs::create_dir_all(dir.join("public_html")).unwrap();
        let sync = async || {
            // The last copy was made after everything in the stream was written.
            let mut home = Home::of_folder(&dir, 1000).await;
            let mut delta = Vec::new();
            let top = "backup-1.2.2026_03-04-05_bob";
            reroot_home(home_stream().as_slice(), &mut delta, top, Some(&mut home)).unwrap();
            let kept: Vec<String> = entries(&delta)
                .into_iter()
                .filter_map(|(path, ..)| Some(path.split_once("/homedir/")?.1.to_owned()))
                .collect();
            kept
        };
        let whole = [
            "public_html",
            "public_html/old.php",
            "public_html/new.php",
            "www",
            "public_html/same.php",
        ];
        assert_eq!(sync().await, whole);
        for (name, text) in [("old.php", "old"), ("new.php", "new?")] {
            let path = dir.join("public_html").join(name);
            std::fs::write(&path, text).unwrap();
            let time = std::time::UNIX_EPOCH + Duration::from_secs(10);
            std::fs::File::open(path)
                .unwrap()
                .set_modified(time)
                .unwrap();
        }
        std::os::unix::fs::symlink("public_html", dir.join("www")).unwrap();
        assert_eq!(
            sync().await,
            ["public_html", "public_html/new.php", "public_html/same.php"]
        );
    }

    #[test]
    fn a_home_past_the_import_limit_stops_the_stream() {
        let mut small = Capped {
            inner: Vec::new(),
            written: 0,
            max: 16,
        };
        let stopped = reroot_home(
            home_stream().as_slice(),
            &mut small,
            "backup-1.2.2026_03-04-05_bob",
            None,
        );
        assert!(stopped.is_err());
    }
}
