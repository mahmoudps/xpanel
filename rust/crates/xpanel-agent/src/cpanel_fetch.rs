//! Fetch a reviewed account over pinned SSH. A full account archive, an archive with a
//! separately streamed home, and a bare site with selected SQL dumps share one reader.
//! Source export work runs at the lowest CPU and I/O priority.
//!
//! The connection uses the dedicated transfer key (`/root/.ssh/xpanel_transfer_ed25519`, created
//! on first use; root adds its public half to the source) and a host key root confirmed: the
//! scan shows the source's fingerprints, the fetch accepts only the pinned one. The pinned key
//! lives in a 0600 known-hosts file that is removed after the fetch. No secret is ever passed as
//! an argument, and remote output is parsed, never handed to a shell.

use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt as _;
use tokio::process::Command;
use xpanel_core::validation::{is_cpanel_user, is_host_key_fingerprint, is_source_host};
use xpanel_core::{ErrorCode, Result};

use crate::cpanel_import::{IMPORT_STAGING_DIR, MAX_TOTAL_BYTES, room, sha256_of, source_php};
use crate::error::xpanel_err;
use crate::executor::{HostAction, LinuxHostExecutor};
use crate::job_progress;

pub const TRANSFER_SSH_KEY: &str = "/root/.ssh/xpanel_transfer_ed25519";
const SSH: &str = "/usr/bin/ssh";
const KEYSCAN: &str = "/usr/bin/ssh-keyscan";
const KEYGEN: &str = "/usr/bin/ssh-keygen";
const PKGACCT: &str = "/usr/local/cpanel/scripts/pkgacct";
const NICE: &str = "/usr/bin/nice";
const IONICE: &str = "/usr/bin/ionice";
const TAR: &str = "/usr/bin/tar";
const GETENT: &str = "/usr/bin/getent";
const WHMAPI1: &str = "/usr/local/cpanel/bin/whmapi1";
const CAT: &str = "/usr/bin/cat";
const FIND: &str = "/usr/bin/find";
const TAIL: &str = "/usr/bin/tail";
const CPANEL_CONFIG: &str = "/var/cpanel/cpanel.config";
const WWWACCT_CONF: &str = "/etc/wwwacct.conf";
/// Where a cPanel administrator adds Apache lines to one account's or one site's configuration:
/// `<std|ssl>/<Apache version>/<account>/[<domain>/]<name>.conf`.
const WEB_USERDATA_DIR: &str = "/etc/apache2/conf.d/userdata";
/// Where EasyApache keeps its PHP versions.
const EA_PHP_DIR: &str = "/opt/cpanel";
const FEATURES_DIR: &str = "/var/cpanel/features";
const LIST_TIMEOUT_MS: u64 = 120_000;
/// The most accounts a listing returns; a transfer session holds at most this many.
const MAX_LISTED_ACCOUNTS: usize = 5000;
/// pkgacct of a large account and its copy may take long; each SSH command has this bound.
const STEP_TIMEOUT: Duration = crate::executor::ACCOUNT_DATA_TIMEOUT;
const KEYSCAN_TIMEOUT_MS: u64 = 30_000;
/// Host keys a scan may report; more means the answer is not an SSH server's.
const MAX_HOST_KEYS: usize = 16;

/// Where the source is reached: validated host, port and cPanel user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub host: String,
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostKey {
    pub key_type: String,
    pub fingerprint: String,
    /// The scanned `host type base64` line, kept for the pinned known-hosts file.
    pub line: String,
}

fn invalid(message: &str) -> xpanel_core::XpanelError {
    xpanel_err(ErrorCode::Validation, message)
}

pub fn parse_source(body: &Value) -> Result<Source> {
    let host = body["host"]
        .as_str()
        .filter(|h| is_source_host(h))
        .ok_or_else(|| invalid("the source host must be a DNS name or an IPv4 address"))?;
    let port = body["port"]
        .as_u64()
        .and_then(|p| u16::try_from(p).ok())
        .filter(|p| *p > 0)
        .ok_or_else(|| invalid("the SSH port must be 1 to 65535"))?;
    Ok(Source {
        host: host.to_ascii_lowercase(),
        port,
    })
}

/// The keys of `ssh-keyscan` output, each with its SHA-256 fingerprint.
/// The keys in `ssh-keyscan` output. Each known-hosts line is rebuilt from the parsed key and the
/// host this server asked for, so nothing the source sent is written as is.
pub fn parse_keyscan(source: &Source, stdout: &str) -> Vec<HostKey> {
    let pattern = if source.port == 22 {
        source.host.clone()
    } else {
        format!("[{}]:{}", source.host, source.port)
    };
    stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let (_, key) = l.split_once(' ')?;
            let parsed = crate::root_ssh_keys::parse_public_key(key).ok()?;
            let blob = parsed.canonical_line.split(' ').nth(1)?;
            Some(HostKey {
                line: format!("{pattern} {} {blob}", parsed.key_type),
                key_type: parsed.key_type,
                fingerprint: parsed.fingerprint,
            })
        })
        .take(MAX_HOST_KEYS)
        .collect()
}

pub fn keyscan_argv(source: &Source) -> Vec<String> {
    [
        KEYSCAN,
        "-T",
        "10",
        "-p",
        &source.port.to_string(),
        "-t",
        "ed25519,ecdsa,rsa",
        "--",
        &source.host,
    ]
    .map(str::to_owned)
    .to_vec()
}

/// `ssh` with the transfer key and only the pinned host key; `remote` is a fixed command of
/// validated words, so the remote shell that joins them sees nothing it could expand.
pub fn ssh_argv(source: &Source, known_hosts: &Path, remote: &[&str]) -> Vec<String> {
    let mut argv: Vec<String> = [
        SSH,
        "-F",
        "/dev/null",
        "-i",
        TRANSFER_SSH_KEY,
        "-o",
        "BatchMode=yes",
        "-o",
        "IdentitiesOnly=yes",
        "-o",
        "StrictHostKeyChecking=yes",
        "-o",
        "UpdateHostKeys=no",
        "-o",
        "GlobalKnownHostsFile=/dev/null",
        "-o",
    ]
    .map(str::to_owned)
    .to_vec();
    argv.push(format!("UserKnownHostsFile={}", known_hosts.display()));
    argv.extend(["-o", "ConnectTimeout=20", "-p"].map(str::to_owned));
    argv.push(source.port.to_string());
    argv.push("--".to_owned());
    argv.push(format!("root@{}", source.host));
    argv.extend(remote.iter().map(|s| (*s).to_owned()));
    argv
}

/// The first word of `sha256sum` output when it is a digest.
pub fn parse_remote_digest(stdout: &str) -> Option<String> {
    let first = stdout.split_whitespace().next()?;
    (first.len() == 64
        && first
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
    .then(|| first.to_owned())
}

/// The scanned host keys, for root to compare with the source before confirming one.
pub async fn host_keys(body: &Value) -> Result<Value> {
    let source = parse_source(body)?;
    let keys = scan(&source).await?;
    Ok(json!({
        "host": source.host,
        "port": source.port,
        "hostKeys": keys.iter().map(|k| json!({ "type": k.key_type, "fingerprint": k.fingerprint })).collect::<Vec<_>>(),
    }))
}

async fn scan(source: &Source) -> Result<Vec<HostKey>> {
    let out = LinuxHostExecutor::with_limits(KEYSCAN_TIMEOUT_MS, 256 * 1024)
        .run_command(&keyscan_argv(source))
        .await?;
    let keys = parse_keyscan(source, &out.stdout);
    if keys.is_empty() {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "the source did not present an SSH host key; check the host and port",
        ));
    }
    Ok(keys)
}

/// The transfer public key and its fingerprint; the key pair is created on first use and the
/// private half never leaves this server.
pub async fn transfer_key(executor: &LinuxHostExecutor) -> Result<Value> {
    if !Path::new(TRANSFER_SSH_KEY).exists() {
        executor
            .run_action(&HostAction::EnsureDir {
                path: "/root/.ssh".to_owned(),
                mode: 0o700,
                owner: "root".to_owned(),
                group: "root".to_owned(),
            })
            .await?;
        let made = executor
            .run_command(
                &[
                    KEYGEN,
                    "-q",
                    "-t",
                    "ed25519",
                    "-N",
                    "",
                    "-C",
                    "xpanel-transfer",
                    "-f",
                    TRANSFER_SSH_KEY,
                ]
                .map(str::to_owned),
            )
            .await?;
        if !made.ok {
            return Err(xpanel_err(
                ErrorCode::ServiceUnavailable,
                "the transfer key could not be created",
            ));
        }
    }
    let public = executor
        .read_file(&format!("{TRANSFER_SSH_KEY}.pub"))
        .await?
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                "the transfer public key is missing",
            )
        })?;
    let key = crate::root_ssh_keys::parse_public_key(public.trim())?;
    Ok(json!({ "publicKey": key.canonical_line, "fingerprint": key.fingerprint }))
}

/// A 0600 known-hosts file holding only the host key root confirmed, removed when the guard
/// drops. Fails when the transfer key is missing or the source now presents another key.
async fn pin(
    executor: &LinuxHostExecutor,
    source: &Source,
    pinned: &str,
    name: &str,
) -> Result<(PathBuf, Removed)> {
    if !Path::new(TRANSFER_SSH_KEY).exists() {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "the transfer key does not exist yet; open the transfer key, add it to the source and try again",
        ));
    }
    let keys = scan(source).await?;
    let lines: Vec<&str> = keys
        .iter()
        .filter(|k| k.fingerprint == pinned)
        .map(|k| k.line.as_str())
        .collect();
    if lines.is_empty() {
        return Err(xpanel_err(
            ErrorCode::Forbidden,
            "the source SSH host key does not match the confirmed fingerprint",
        ));
    }
    executor
        .run_action(&HostAction::EnsureDir {
            path: IMPORT_STAGING_DIR.to_owned(),
            mode: 0o711,
            owner: "root".to_owned(),
            group: "root".to_owned(),
        })
        .await?;
    let known_hosts = PathBuf::from(IMPORT_STAGING_DIR).join(format!("{name}.known_hosts"));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&known_hosts)
        .map_err(io_err)?;
    let guard = Removed(known_hosts.clone());
    f.write_all(format!("{}\n", lines.join("\n")).as_bytes())
        .map_err(io_err)?;
    Ok((known_hosts, guard))
}

/// One account of a cPanel source as `whmapi1 listaccts` reports it.
pub fn parse_accounts(stdout: &str) -> Result<Vec<Value>> {
    let doc: Value = serde_json::from_str(stdout)
        .map_err(|_| fetch_failed("listing the accounts", "the answer is not whmapi1 JSON"))?;
    if doc["metadata"]["result"] != 1 {
        let reason = doc["metadata"]["reason"].as_str().unwrap_or("refused");
        return Err(fetch_failed("listing the accounts", reason));
    }
    let accounts = doc["data"]["acct"].as_array().ok_or_else(|| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "the source inventory is incomplete",
        )
    })?;
    Ok(accounts
        .iter()
        .filter_map(|a| {
            let user = a["user"].as_str().filter(|u| is_cpanel_user(u))?;
            Some(json!({
                "user": user,
                "domain": a["domain"].as_str().unwrap_or_default(),
                "plan": a["plan"].as_str().unwrap_or_default(),
                "diskBytes": disk_bytes(a["diskused"].as_str().unwrap_or_default()),
                "suspended": a["suspended"] == 1 || a["suspended"] == "1",
            }))
        })
        .take(MAX_LISTED_ACCOUNTS)
        .collect())
}

/// WHM reports rounded usage such as `512M` or `1.5G`. Neither `none` nor
/// a rounded zero establishes that an account archive will be empty.
fn disk_bytes(text: &str) -> Option<u64> {
    let t = text.trim();
    let (num, unit) = t.split_at(t.find(|c: char| c.is_ascii_alphabetic())?);
    let n: f64 = num
        .parse()
        .ok()
        .filter(|n: &f64| n.is_finite() && *n >= 0.0)?;
    let scale: u64 = match unit.to_ascii_uppercase().as_str() {
        "K" => 1 << 10,
        "M" => 1 << 20,
        "G" => 1 << 30,
        "T" => 1 << 40,
        _ => return None,
    };
    let bytes = (n * scale as f64) as u64;
    (bytes > 0).then_some(bytes)
}

pub mod account;
mod export;
pub mod inbox;
mod inventory;
use export::Method;

/// The script that writes one account of a HestiaCP, Plesk or CyberPanel server to its output as
/// a single gzip tar, as a transfer runs it on a source server. The in-place converter runs the
/// same one on the server it converts (`xpanel-agent panel-stream-script`): with this on its
/// input, `/bin/bash -s -- <panel> <account> <private folder> 0`.
pub fn panel_stream_script() -> &'static str {
    export::PANEL_STREAM
}

/// A read-only probe of this pinned source and the destination's staging capacity.
pub async fn accounts(body: &Value, state_root: &Path) -> Result<Value> {
    inventory::discover(body, state_root).await
}

/// The packages defined on a cPanel server, with the limits each sets, read the same way.
pub async fn packages(body: &Value) -> Result<Value> {
    let out = Remote::open(body, "list")
        .await?
        .whmapi(&["listpkgs"], "listing the packages")
        .await?;
    Ok(json!({ "packages": parse_packages(&out)? }))
}

/// A pinned connection to the source for read-only commands; the known-hosts file goes with it.
struct Remote {
    executor: LinuxHostExecutor,
    source: Source,
    known_hosts: PathBuf,
    _known: Removed,
}

impl Remote {
    async fn open(body: &Value, purpose: &str) -> Result<Self> {
        let source = parse_source(body)?;
        let pinned = body["hostKeyFingerprint"]
            .as_str()
            .filter(|f| is_host_key_fingerprint(f))
            .ok_or_else(|| invalid("a confirmed SHA256 host key fingerprint is required"))?;
        let executor = LinuxHostExecutor::with_limits(LIST_TIMEOUT_MS, 16 * 1024 * 1024);
        let name = format!("{purpose}-{}", uuid::Uuid::new_v4());
        let (known_hosts, known) = pin(&executor, &source, pinned, &name).await?;
        Ok(Self {
            executor,
            source,
            known_hosts,
            _known: known,
        })
    }

    async fn run(&self, remote: &[&str], what: &str) -> Result<String> {
        let out = self
            .executor
            .run_command(&ssh_argv(&self.source, &self.known_hosts, remote))
            .await?;
        if !out.ok {
            return Err(fetch_failed(what, &out.stderr));
        }
        Ok(out.stdout)
    }

    async fn whmapi(&self, call: &[&str], what: &str) -> Result<String> {
        let mut argv = vec![WHMAPI1, "--output=json"];
        argv.extend_from_slice(call);
        self.run(&argv, what).await
    }
}

/// The source server's own settings as its files hold them: Tweak Settings
/// (`cpanel.config`), the basic setup (`wwwacct.conf`), every feature list and the system PHP
/// version. Read only; what each maps to here is decided by the API.
pub async fn server_settings(body: &Value) -> Result<Value> {
    let remote = Remote::open(body, "settings").await?;
    let tweak = remote
        .run(&[CAT, "--", CPANEL_CONFIG], "reading Tweak Settings")
        .await?;
    let basic = remote
        .run(&[CAT, "--", WWWACCT_CONF], "reading the basic setup")
        .await?;
    let features = remote
        .run(
            &[
                FIND,
                FEATURES_DIR,
                "-maxdepth",
                "1",
                "-type",
                "f",
                "-exec",
                TAIL,
                "-v",
                "-n",
                "+1",
                "--",
                "{}",
                "+",
            ],
            "reading the feature lists",
        )
        .await?;
    let php = remote
        .whmapi(
            &["php_get_system_default_version"],
            "reading the PHP version",
        )
        .await?;
    let ini = remote
        .run(
            &[
                FIND,
                EA_PHP_DIR,
                "-mindepth",
                "4",
                "-maxdepth",
                "4",
                "-type",
                "f",
                "-path",
                "'*/root/etc/php.ini'",
                "-exec",
                TAIL,
                "-v",
                "-n",
                "+1",
                "--",
                "{}",
                "+",
            ],
            "reading the PHP settings",
        )
        .await?;
    Ok(json!({
        "tweakSettings": parse_cpanel_config(&tweak),
        "basicSetup": parse_wwwacct(&basic),
        "featureLists": parse_feature_lists(&features),
        "phpDefault": parse_php_default(&php),
        "phpIni": parse_php_inis(&ini),
    }))
}

/// Keys and values the settings readers keep; anything longer is not a setting of these files.
const MAX_SETTINGS: usize = 2000;
const MAX_KEY: usize = 128;
const MAX_VALUE: usize = 512;
const MAX_FEATURE_LISTS: usize = 200;
const MAX_FEATURES: usize = 1024;

fn is_setting_key(key: &str) -> bool {
    (1..=MAX_KEY).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

fn setting_value(value: &str) -> Option<String> {
    let v = value.trim();
    (v.len() <= MAX_VALUE && !v.chars().any(char::is_control)).then(|| v.to_owned())
}

/// `cpanel.config`: one `key=value` per line.
pub fn parse_cpanel_config(text: &str) -> serde_json::Map<String, Value> {
    text.lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .filter(|(k, _)| is_setting_key(k.trim()))
        .filter_map(|(k, v)| Some((k.trim().to_owned(), Value::String(setting_value(v)?))))
        .take(MAX_SETTINGS)
        .collect()
}

/// `wwwacct.conf`: one `KEY value` per line, the value possibly empty.
pub fn parse_wwwacct(text: &str) -> serde_json::Map<String, Value> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let (k, v) = l.split_once(char::is_whitespace).unwrap_or((l, ""));
            is_setting_key(k).then_some((k.to_owned(), Value::String(setting_value(v)?)))
        })
        .take(MAX_SETTINGS)
        .collect()
}

/// `tail -v` of the `php.ini` of each EasyApache version: the settings this server can keep for
/// a PHP version, by version. The upload sizes follow the web server's own limit here.
pub fn parse_php_inis(text: &str) -> serde_json::Map<String, Value> {
    let prefix = format!("==> {EA_PHP_DIR}/ea-php");
    let mut out = serde_json::Map::new();
    let mut version = None;
    for line in text.lines() {
        if line.starts_with("==> ") {
            version = line
                .strip_prefix(prefix.as_str())
                .and_then(|r| r.strip_suffix("/root/etc/php.ini <=="))
                .filter(|v| v.len() >= 2 && v.bytes().all(|b| b.is_ascii_digit()))
                .map(|v| format!("{}.{}", &v[..1], &v[1..]));
            continue;
        }
        let (Some(version), Some((key, value))) = (&version, line.split_once('=')) else {
            continue;
        };
        let key = key.trim();
        if xpanel_os::validate::php_ini_scope(key).is_none()
            || xpanel_core::validation::UPLOAD_SIZE_DIRECTIVES.contains(&key)
        {
            continue;
        }
        let value = value.split(';').next().unwrap_or_default().trim();
        if let Some(value) = setting_value(value.trim_matches('"')).filter(|v| !v.is_empty()) {
            out.entry(version.clone())
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .expect("made an object above")
                .insert(key.to_owned(), Value::String(value));
        }
    }
    out
}

/// `tail -v` of each file in `/var/cpanel/features`: a `==> path <==` header, then `feature=0`
/// or `feature=1` lines. Each list keeps the features it turns off and on.
pub fn parse_feature_lists(text: &str) -> Vec<Value> {
    let prefix = format!("==> {FEATURES_DIR}/");
    let mut lists: Vec<(String, Vec<String>, Vec<String>)> = Vec::new();
    for line in text.lines() {
        if let Some(name) = line
            .strip_prefix(prefix.as_str())
            .and_then(|r| r.strip_suffix(" <=="))
        {
            if lists.len() >= MAX_FEATURE_LISTS {
                break;
            }
            lists.push((name.to_owned(), Vec::new(), Vec::new()));
            continue;
        }
        let (Some(list), Some((k, v))) = (lists.last_mut(), line.trim().split_once('=')) else {
            continue;
        };
        if !is_setting_key(k) || list.1.len() + list.2.len() >= MAX_FEATURES {
            continue;
        }
        match v.trim() {
            "0" => list.1.push(k.to_owned()),
            "1" => list.2.push(k.to_owned()),
            _ => {}
        }
    }
    lists
        .into_iter()
        .filter(|(name, ..)| (1..=64).contains(&name.len()) && !name.chars().any(char::is_control))
        .map(|(name, off, on)| json!({ "name": name, "disabled": off, "enabled": on }))
        .collect()
}

/// `whmapi1 php_get_system_default_version` as `ea-php81`; anything else is unknown.
pub fn parse_php_default(stdout: &str) -> Option<String> {
    let doc: Value = serde_json::from_str(stdout).ok()?;
    doc["data"]["version"]
        .as_str()
        .filter(|v| v.len() <= 32 && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        .map(str::to_owned)
}

/// `whmapi1 listpkgs` as plans: the name, disk and bandwidth in MB and the counts. A value the
/// package does not state, or states in a form not read here, is left out.
pub fn parse_packages(stdout: &str) -> Result<Vec<Value>> {
    let doc: Value = serde_json::from_str(stdout)
        .map_err(|_| fetch_failed("listing the packages", "the answer is not whmapi1 JSON"))?;
    if doc["metadata"]["result"] != 1 {
        let reason = doc["metadata"]["reason"].as_str().unwrap_or("refused");
        return Err(fetch_failed("listing the packages", reason));
    }
    let text = |v: &Value| match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    };
    let mb = |v: &Value| {
        crate::cpanel_import::limit_of(text(v).as_deref())
            .map(|l| if l == json!(0) { json!("unlimited") } else { l })
    };
    Ok(doc["data"]["pkg"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|p| {
            let name = p["name"]
                .as_str()
                .filter(|n| crate::cpanel_import::is_plan_name(n))?;
            let mut caps = serde_json::Map::new();
            for (key, cap) in crate::cpanel_import::CAPS {
                if let Some(l) = crate::cpanel_import::limit_of(text(&p[*key]).as_deref()) {
                    caps.insert((*cap).to_owned(), l);
                }
            }
            Some(json!({
                "name": name,
                "diskQuotaMb": mb(&p["QUOTA"]),
                "bandwidthMbMonth": mb(&p["BWLIMIT"]),
                "caps": caps,
                "featureList": p["FEATURELIST"].as_str(),
            }))
        })
        .take(MAX_LISTED_ACCOUNTS)
        .collect())
}

/// Removes a file when dropped, so a temporary known-hosts file never outlives the fetch.
struct Removed(PathBuf);

impl Drop for Removed {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn io_err(e: std::io::Error) -> xpanel_core::XpanelError {
    xpanel_err(
        ErrorCode::ServiceUnavailable,
        format!("the archive could not be stored: {e}"),
    )
}

/// Copies at most `expected` bytes from `reader` into a new 0640 file; more bytes than the
/// source reported, or a different digest, fail and remove the file.
pub async fn store_stream<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    target: &Path,
    expected: u64,
    digest: &str,
) -> Result<u64> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o640)
        .custom_flags(libc::O_NOFOLLOW)
        .open(target)
        .map_err(io_err)?;
    let guard = Removed(target.to_path_buf());
    let mut hash = Sha256::new();
    let mut total = 0u64;
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = reader.read(&mut buf).await.map_err(io_err)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > expected {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                "the source sent more bytes than its archive holds",
            ));
        }
        hash.update(&buf[..n]);
        file.write_all(&buf[..n]).map_err(io_err)?;
        job_progress::bytes(total, Some(expected));
    }
    file.sync_all().map_err(io_err)?;
    if total != expected || crate::crypto_util::hex_encode(&hash.finalize()) != digest {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "the copied cPanel archive does not match the source digest",
        ));
    }
    std::mem::forget(guard);
    Ok(total)
}

fn fetch_failed(step: &str, stderr: &str) -> xpanel_core::XpanelError {
    let detail: String = stderr
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(300)
        .collect();
    xpanel_err(
        ErrorCode::PreconditionFailed,
        format!("{step} failed on the source: {}", detail.trim()),
    )
}

/// The steps of a fetch job (`restore.cpanel-import.fetch`), in the order [`fetch`] enters them.
/// A source that streams the whole account has no export of its own, and only an archive joined
/// here from two parts is read back.
pub const FETCH_STEPS: &[&str] = &["exporting", "copying", "home", "check-archive"];

/// Exports the reviewed account on the source over the pinned connection and stores its
/// archive as `<state>/server/transfers/cpanel/<id>.tar.gz`. Runs as a job, which it tells each
/// step of [`FETCH_STEPS`]. A stop asked of an SSH fetch is taken once the source's own export
/// tool has ended, so that nothing keeps working there; the source's folder and what was copied
/// here are removed.
pub async fn fetch(state_root: &Path, id: &str, body: &Value) -> Result<Value> {
    if uuid::Uuid::parse_str(id).map(|u| u.hyphenated().to_string()) != Ok(id.to_owned()) {
        return Err(invalid("invalid archive reference"));
    }
    if body["method"] == "inbox" {
        // Hashing a large archive takes a while: off the async workers.
        let (root, id, body) = (state_root.to_path_buf(), id.to_owned(), body.clone());
        job_progress::phase("check-archive");
        return job_progress::blocking(move || inbox::claim(&root, &id, &body))
            .await
            .map_err(|_| {
                xpanel_err(ErrorCode::ServiceUnavailable, "the inbox file was not read")
            })?;
    }
    if body["method"] == "account" {
        return account::fetch(state_root, id, body).await;
    }
    let source = parse_source(body)?;
    let user = body["cpanelUser"]
        .as_str()
        .filter(|u| is_cpanel_user(u))
        .ok_or_else(|| invalid("the cPanel username is invalid"))?;
    let pinned = body["hostKeyFingerprint"]
        .as_str()
        .filter(|f| is_host_key_fingerprint(f))
        .ok_or_else(|| invalid("a confirmed SHA256 host key fingerprint is required"))?;
    // A sync before the cut-over takes only the home files changed since the last fetch.
    let changed_since = match &body["changedSince"] {
        Value::Null => None,
        v => Some(
            v.as_u64()
                .filter(|s| (1..=4_102_444_800).contains(s))
                .ok_or_else(|| invalid("changedSince is a time in seconds since the epoch"))?,
        ),
    };
    let method = Method::parse(user, body, changed_since.is_some())?;
    job_progress::phase("exporting");
    job_progress::item(Some(user));
    let executor = LinuxHostExecutor::with_limits(STEP_TIMEOUT.as_millis() as u64, 64 * 1024);
    let (known_hosts, _known) = pin(&executor, &source, pinned, id).await?;

    // A new scratch directory per attempt, which goes when this attempt ends, however it ends.
    let remote_dir = format!("/root/xpanel-transfer-{}", uuid::Uuid::new_v4());
    let folder = ExportFolder::open(&source, &known_hosts, &remote_dir).await?;
    // Only a whole cPanel account needs them: its archive does not carry the server's defaults.
    let (php, web_files) = if changed_since.is_none()
        && !matches!(method, Method::Site { .. })
        && !matches!(method, Method::Panel { .. } | Method::PanelStream { .. })
    {
        let files = executor
            .run_command(&ssh_argv(
                &source,
                &known_hosts,
                &[
                    "/usr/bin/cat",
                    "/etc/cpanel/ea4/php.conf",
                    "/etc/cl.selector/defaults.cfg",
                ],
            ))
            .await?;
        // An administrator's own Apache lines for a site live outside the account, so its archive
        // has none of them. A server without the folder answers with nothing.
        let web = executor
            .run_command(&ssh_argv(
                &source,
                &known_hosts,
                &[
                    FIND,
                    WEB_USERDATA_DIR,
                    "-type",
                    "f",
                    "-path",
                    &format!("'*/{user}/*.conf'"),
                ],
            ))
            .await?;
        // A server without CloudLinux has no second file; what was read still counts.
        (
            source_php::server_versions(&files.stdout),
            json!(own_web_files(&web.stdout, user)),
        )
    } else {
        (Value::Null, Value::Null)
    };
    let remote_file = format!("{remote_dir}/cpmove-{user}.tar.gz");
    let target_dir = state_root.join("server/transfers/cpanel");
    let exported = std::sync::atomic::AtomicBool::new(false);
    let outcome = or_stopped(
        &exported,
        copy_archive(
            &executor,
            &source,
            &known_hosts,
            user,
            &remote_dir,
            &remote_file,
            &target_dir,
            id,
            changed_since,
            &method,
            &exported,
        ),
    )
    .await;
    folder.remove().await;
    let (bytes, sha256, started) = outcome?;
    Ok(
        json!({ "archive": id, "bytes": bytes, "sha256": sha256, "sourceStartedAt": started, "sourcePhp": php, "sourceWebFiles": web_files }),
    )
}

/// `copy`, or the stop asked of the job once `exported` says that only streams are left, which
/// end on the source as soon as their connection does.
pub(crate) async fn or_stopped<T>(
    exported: &std::sync::atomic::AtomicBool,
    copy: impl Future<Output = Result<T>>,
) -> Result<T> {
    let stopped = async {
        job_progress::stop_asked().await;
        while !exported.load(std::sync::atomic::Ordering::Acquire) {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    };
    tokio::select! {
        done = copy => done,
        () = stopped => crate::backups::stop_point("stopped as asked; nothing of it was kept")
            .map(|()| unreachable!("a stop asked of a job is not taken back while it works")),
    }
}

#[allow(clippy::too_many_arguments)]
async fn copy_archive(
    executor: &LinuxHostExecutor,
    source: &Source,
    known_hosts: &Path,
    user: &str,
    remote_dir: &str,
    remote_file: &str,
    target_dir: &Path,
    id: &str,
    changed_since: Option<u64>,
    method: &Method<'_>,
    exported: &std::sync::atomic::AtomicBool,
) -> Result<(u64, String, u64)> {
    let streams_only = || exported.store(true, std::sync::atomic::Ordering::Release);
    let run = |remote: Vec<&str>, step: &'static str| {
        let argv = ssh_argv(source, known_hosts, &remote);
        async move {
            let out = executor.run_command(&argv).await?;
            if out.ok {
                Ok(out.stdout)
            } else {
                Err(fetch_failed(step, &out.stderr))
            }
        }
    };
    // The source's own clock, so the next sync's "changed since" needs no clock agreement.
    let started: u64 = run(vec!["/usr/bin/date", "+%s"], "reading the source clock")
        .await?
        .trim()
        .parse()
        .map_err(|_| fetch_failed("reading the source clock", "unexpected answer"))?;
    let stream = |panel: (&str, &str)| {
        streams_only();
        let since = changed_since.unwrap_or(0).to_string();
        let words: Vec<String> = export::stream_command(panel.0, panel.1, remote_dir, &since)
            .map(str::to_owned)
            .to_vec();
        async move {
            let words: Vec<&str> = words.iter().map(String::as_str).collect();
            let log = format!("{remote_dir}/log");
            let part = target_dir.join(format!("{id}.part"));
            let _guard = Removed(part.clone());
            let (bytes, digest) =
                store_script_output(executor, source, known_hosts, user, &words, &log, &part)
                    .await?;
            std::fs::rename(&part, target_dir.join(format!("{id}.tar.gz"))).map_err(io_err)?;
            Ok::<_, xpanel_core::XpanelError>((bytes, digest, started))
        }
    };
    if let Method::PanelStream { panel, account } = method {
        return stream((panel, account)).await;
    }
    let home = if matches!(method, Method::Panel { .. }) {
        String::new()
    } else {
        passwd_home(
            &run(
                vec![GETENT, "passwd", "--", user],
                "reading the account home",
            )
            .await?,
            user,
        )
        .ok_or_else(|| fetch_failed("reading the account home", "unexpected answer"))?
    };
    if let Method::Panel { panel, account } = method {
        let words = [
            NICE,
            "-n",
            "19",
            IONICE,
            "-c",
            "3",
            "/bin/sh",
            "-s",
            "--",
            *panel,
            *account,
            remote_dir,
            remote_file,
        ];
        let out = executor
            .run_command_input(
                &ssh_argv(source, known_hosts, &words),
                None,
                Some(export::PANEL_EXPORT.as_bytes()),
            )
            .await?;
        if !out.ok {
            let mut failed = fetch_failed("the source panel's account backup", &out.stderr);
            // A panel that cannot pack the account (its backup limit reached since the review, a
            // tool that fails) still lets root read it: the account comes as a stream where
            // there is one.
            if !export::STREAM_PANELS.contains(panel) {
                return Err(failed);
            }
            return stream((panel, account)).await.map_err(|e| {
                failed.message = format!("{}; then {}", failed.message, e.message);
                failed
            });
        }
    } else if let Method::Site {
        uid,
        domain,
        databases,
    } = method
    {
        if home != format!("/home/{user}") {
            return Err(invalid("the source site owner is invalid"));
        }
        let owner = uid.to_string();
        let mut words = vec![
            NICE, "-n", "19", IONICE, "-c", "3", "/bin/sh", "-s", "--", user, &owner, *domain,
            remote_dir,
        ];
        words.extend(databases.iter().copied());
        let out = executor
            .run_command_input(
                &ssh_argv(source, known_hosts, &words),
                None,
                Some(export::SITE_EXPORT.as_bytes()),
            )
            .await?;
        if !out.ok {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                "the site or database export failed on the source",
            ));
        }
    } else {
        run(
            export::package_command(user, remote_dir).to_vec(),
            "cPanel pkgacct",
        )
        .await?;
    }
    streams_only();
    let size = run(
        vec!["/usr/bin/stat", "-c", "%s", "--", remote_file],
        "reading the archive size",
    )
    .await?;
    let bytes: u64 = size
        .trim()
        .parse()
        .map_err(|_| fetch_failed("reading the archive size", "unexpected answer"))?;
    if bytes == 0 {
        return Err(fetch_failed(
            "reading the archive size",
            "the archive is empty",
        ));
    }
    let room = room(target_dir);
    if bytes > room {
        return Err(no_room(room));
    }
    let digest = parse_remote_digest(
        &run(
            vec!["/usr/bin/sha256sum", "--", remote_file],
            "digesting the archive",
        )
        .await?,
    )
    .ok_or_else(|| fetch_failed("digesting the archive", "unexpected answer"))?;

    let part = target_dir.join(format!("{id}.part"));
    let _guard = Removed(part.clone());
    job_progress::phase("copying");
    let (mut child, stdout, said) = spawn_stream(
        &ssh_argv(source, known_hosts, &["/usr/bin/cat", "--", remote_file]),
        false,
        None,
    )?;
    let copied = tokio::time::timeout(STEP_TIMEOUT, async {
        let stored = store_stream(stdout, &part, bytes, &digest).await;
        (stored, child.wait().await)
    })
    .await
    .map_err(|_| {
        xpanel_err(
            ErrorCode::ServiceUnavailable,
            "copying the cPanel archive did not finish in time",
        )
    })?;
    copied.0?;
    if !copied.1.is_ok_and(|s| s.success()) {
        return Err(fetch_failed(
            "copying the archive",
            &said.await.unwrap_or_default(),
        ));
    }

    if matches!(method, Method::Panel { .. }) {
        std::fs::rename(&part, target_dir.join(format!("{id}.tar.gz"))).map_err(io_err)?;
        return Ok((bytes, digest, started));
    }
    // A second gzip part always names the files the way the account reader expects.
    job_progress::phase("home");
    let argv = export::home_command(method, source, known_hosts, &home, user, changed_since);
    let base = argv.last().map(|base| format!("{base}/"));
    let (mut child, stdout, said) = spawn_stream(&argv, false, base)?;
    let streamed = tokio::time::timeout(STEP_TIMEOUT, async {
        let added = append_stream(stdout, &part, crate::cpanel_import::room(&part)).await;
        (added, child.wait().await)
    })
    .await
    .map_err(|_| {
        xpanel_err(
            ErrorCode::ServiceUnavailable,
            "copying the account home did not finish in time",
        )
    })?;
    let said = said.await.unwrap_or_default();
    job_progress::item(Some(user));
    let added = streamed.0?;
    // tar exits 1 when a file changed while it was read: the copy is still whole.
    if !streamed.1.is_ok_and(|s| s.success() || s.code() == Some(1)) || added == 0 {
        return Err(fetch_failed("copying the account home", &said));
    }
    let (bytes, whole) = read_back(&part).await?;
    std::fs::rename(&part, target_dir.join(format!("{id}.tar.gz"))).map_err(io_err)?;
    Ok((bytes, whole, started))
}

/// Runs [`export::PANEL_STREAM`] on the source with `words` and stores the one gzip tar it
/// writes as `part`. Nothing but its exit tells that the tar is whole; `log` on the source
/// names the cause when it is not.
async fn store_script_output(
    executor: &LinuxHostExecutor,
    source: &Source,
    known_hosts: &Path,
    user: &str,
    words: &[&str],
    log: &str,
    part: &Path,
) -> Result<(u64, String)> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o640)
        .custom_flags(libc::O_NOFOLLOW)
        .open(part)
        .map_err(io_err)?;
    job_progress::phase("copying");
    let every = Some(String::new());
    let (mut child, stdout, said) =
        spawn_stream(&ssh_argv(source, known_hosts, words), true, every)?;
    let streamed = tokio::time::timeout(STEP_TIMEOUT, async {
        if let Some(mut input) = child.stdin.take() {
            use tokio::io::AsyncWriteExt as _;
            if let Err(e) = input.write_all(export::PANEL_STREAM.as_bytes()).await {
                return (Err(io_err(e)), child.wait().await);
            }
        }
        let stored = append_stream(stdout, part, room(part)).await;
        (stored, child.wait().await)
    })
    .await
    .map_err(|_| {
        xpanel_err(
            ErrorCode::ServiceUnavailable,
            "copying the account did not finish in time",
        )
    })?;
    // The last file is told before the job goes on with the whole archive.
    let _ = said.await;
    job_progress::item(Some(user));
    let bytes = streamed.0?;
    if !streamed.1.is_ok_and(|s| s.success()) || bytes == 0 {
        let said = executor
            .run_command(&ssh_argv(
                source,
                known_hosts,
                &[TAIL, "-c", "300", "--", log],
            ))
            .await;
        return Err(fetch_failed(
            "reading the account from the source panel",
            said.as_ref().map_or("", |out| out.stdout.as_str()),
        ));
    }
    read_back(part).await
}

/// The `<domain>/<name>.conf` files of [`WEB_USERDATA_DIR`] for `user`, each named once. WP Toolkit
/// writes the same protections for every site, which are not the administrator's.
fn own_web_files(found: &str, user: &str) -> Vec<String> {
    let mut names: Vec<String> = found
        .lines()
        .filter_map(|l| l.strip_prefix(WEB_USERDATA_DIR))
        .filter_map(|l| l.splitn(5, '/').collect::<Vec<_>>().try_into().ok())
        .filter(|[_, _, _, account, _]: &[&str; 5]| *account == user)
        .map(|[_, _, _, _, name]| name.to_owned())
        .filter(|n| !n.ends_with("wp-toolkit.conf") && !n.chars().any(char::is_control))
        .collect();
    names.sort();
    names.dedup();
    names.truncate(50);
    names
}

/// The folder on the source that holds the packed settings and databases. One connection makes it
/// and stays open; the source removes the folder when that connection ends, so nothing of the
/// account stays there when this agent stops or the network fails in the middle of a fetch.
struct ExportFolder {
    child: tokio::process::Child,
}

/// The source's part. A tool that still writes makes `rm` fail for a while, hence the tries.
fn export_folder_script(dir: &str) -> String {
    format!(
        "'umask 077; mkdir -- {dir} && echo ready && cat >/dev/null; \
         for try in 1 2 3 4 5 6 7 8 9; do rm -rf -- {dir} && break; sleep 5; done'"
    )
}

impl ExportFolder {
    async fn open(source: &Source, known_hosts: &Path, dir: &str) -> Result<Self> {
        let script = export_folder_script(dir);
        let mut argv = ssh_argv(source, known_hosts, &["/bin/sh", "-c", &script]);
        // The connection says nothing for hours: a firewall on the way must not forget it.
        argv.splice(1..1, ["-o", "ServerAliveInterval=30"].map(str::to_owned));
        let (child, mut stdout, _) = spawn_stream(&argv, true, None)?;
        let mut ready = [0u8; 6];
        let answered = tokio::time::timeout(
            Duration::from_millis(LIST_TIMEOUT_MS),
            stdout.read_exact(&mut ready),
        )
        .await;
        if !matches!(answered, Ok(Ok(_))) || &ready != b"ready\n" {
            return Err(fetch_failed("preparing the export folder", ""));
        }
        Ok(Self { child })
    }

    /// Ends the connection and waits for the source to remove the folder.
    async fn remove(mut self) {
        drop(self.child.stdin.take());
        let _ = tokio::time::timeout(Duration::from_secs(60), self.child.wait()).await;
    }
}

/// The command, its output, and the end of what it says about itself once it is over.
type Stream = (
    tokio::process::Child,
    tokio::process::ChildStdout,
    tokio::task::JoinHandle<String>,
);

/// With `names`, the lines that begin so are the files it packs: the job tells them as they pass.
fn spawn_stream(argv: &[String], script: bool, names: Option<String>) -> Result<Stream> {
    LinuxHostExecutor::validate_argv(argv)?;
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LC_ALL", "C")
        .stdin(if script {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| xpanel_err(ErrorCode::ServiceUnavailable, e.to_string()))?;
    let (Some(stdout), Some(stderr)) = (child.stdout.take(), child.stderr.take()) else {
        return Err(xpanel_err(
            ErrorCode::ServiceUnavailable,
            "ssh has no output",
        ));
    };
    Ok((
        child,
        stdout,
        job_progress::spawn(last_words(stderr, names)),
    ))
}

/// The last 300 bytes of `from`, which is read to its end so that the writer never waits. A line
/// that begins with `names` is a file `tar --verbose` packs now: it is counted and shown instead.
async fn last_words(mut from: impl tokio::io::AsyncRead + Unpin, names: Option<String>) -> String {
    let (mut kept, mut line, mut buf) = (Vec::new(), Vec::new(), [0u8; 16 * 1024]);
    let mut files = Files::default();
    // Thousands of small files pass in a second; the last one stands for them, and a large one
    // is named while it is still on its way.
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    loop {
        let n = tokio::select! {
            read = from.read(&mut buf) => match read {
                Ok(n @ 1..) => n,
                _ => break,
            },
            _ = tick.tick() => {
                files.report();
                continue;
            }
        };
        for part in buf[..n].split_inclusive(|b| *b == b'\n') {
            // The longest path is 4096 bytes, each of them at most four characters here.
            if line.len() < 16 * 1024 {
                line.extend_from_slice(part);
            }
            if part.ends_with(b"\n") {
                let name = names.as_ref().filter(|n| line.starts_with(n.as_bytes()));
                if name.is_some() {
                    files.passed(&line);
                } else {
                    kept.extend_from_slice(&line);
                    kept.drain(..kept.len().saturating_sub(300));
                }
                line.clear();
            }
        }
    }
    files.report();
    kept.extend_from_slice(&line);
    kept.drain(..kept.len().saturating_sub(300));
    String::from_utf8_lossy(&kept).into_owned()
}

/// The files a stream has named so far; `last` is one not told yet.
#[derive(Default)]
struct Files {
    count: u64,
    last: Option<String>,
}

impl Files {
    fn passed(&mut self, line: &[u8]) {
        let name = line.strip_suffix(b"\n").unwrap_or(line);
        // A folder is no file of its own.
        if !name.is_empty() && !name.ends_with(b"/") {
            self.count += 1;
            self.last = Some(String::from_utf8_lossy(name).into_owned());
        }
    }

    fn report(&mut self) {
        if let Some(name) = self.last.take() {
            let path = crate::cpanel_import::tar_unquote(&name);
            job_progress::units(self.count, None, "files");
            job_progress::item(Some(&path.to_string_lossy()));
        }
    }
}

/// The home folder in a `getent passwd` line, when it is a plain absolute path. Its parts go
/// into the remote command, so only letters, digits, `.`, `_` and `-` are taken.
fn passwd_home(line: &str, user: &str) -> Option<String> {
    let f: Vec<&str> = line.trim_end().split(':').collect();
    let home = *f.get(5).filter(|_| f.len() == 7 && f[0] == user)?;
    let plain = xpanel_core::validation::is_account_home(home, user)
        && home.len() <= 255
        && home.starts_with('/')
        && home[1..].split('/').all(|s| {
            !s.is_empty()
                && s != "."
                && s != ".."
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        });
    plain.then(|| home.to_owned())
}

fn no_room(room: u64) -> xpanel_core::XpanelError {
    xpanel_err(
        ErrorCode::LimitExceeded,
        format!(
            "the account needs more than the {} MB that can be used for it on this server's disk",
            room >> 20
        ),
    )
}

/// Adds `reader` to the end of `target`, refusing more than `max` bytes.
async fn append_stream<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    target: &Path,
    max: u64,
) -> Result<u64> {
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(target)
        .map_err(io_err)?;
    let mut total = 0u64;
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = reader.read(&mut buf).await.map_err(io_err)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > max {
            return Err(no_room(max));
        }
        file.write_all(&buf[..n]).map_err(io_err)?;
        // How much the source still sends is not known.
        job_progress::bytes(total, None);
    }
    file.sync_all().map_err(io_err)?;
    Ok(total)
}

/// Reads the stored archive back: its size and digest.
async fn read_back(path: &Path) -> Result<(u64, String)> {
    job_progress::phase("check-archive");
    let path = path.to_path_buf();
    job_progress::blocking(move || sha256_of(&mut std::fs::File::open(path).map_err(io_err)?))
        .await
        .map_err(|_| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                "digesting the copied account stopped",
            )
        })?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    const ED: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAINi03cct7ntdqNGe/O18ZWujAesm5ZQBrCU82YgVyCWo";
    const ED_FP: &str = "SHA256:11/Y0rGkg3DxIaiSvr2vuLO+y2rprJXAIs7ZJ7qC3hc";

    #[tokio::test]
    async fn the_files_of_a_home_reach_the_job_and_tar_s_own_words_the_error() {
        let dir = std::env::temp_dir().join(format!("xpanel-names-{}", uuid::Uuid::new_v4()));
        let db: std::sync::Arc<dyn crate::ports::AgentDbPort> = std::sync::Arc::new(
            crate::state_store::LocalAgentDb::new(Path::new(":memory:"), &dir),
        );
        let spec = job_progress::JobSpec {
            kind: "restore.cpanel-import.fetch",
            account_id: None,
            actor: "root".to_owned(),
            summary: "Fetch an account archive".to_owned(),
            steps: FETCH_STEPS,
            cancellable: false,
        };
        let heard = async {
            let lines = "alice/\nalice/a.txt\ntar: alice/b: Permission denied\n\
                         alice/public_html/\\330\\265 1.jpg\nalice/public_html/\ntar: failed";
            let said = job_progress::spawn(last_words(lines.as_bytes(), Some("alice/".to_owned())));
            Ok(json!(said.await.unwrap()))
        };
        let said = job_progress::TrackedJobs::new(db.clone())
            .run(spec, heard)
            .await
            .unwrap();
        assert_eq!(said, "tar: alice/b: Permission denied\ntar: failed");
        let jobs = db.list_durable_jobs(None, None, 1).await.unwrap();
        let meter = &jobs[0].detail["meter"];
        assert_eq!(meter["item"], "alice/public_html/ص 1.jpg");
        assert_eq!(
            (&meter["done"], &meter["unit"]),
            (&json!(2), &json!("files"))
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_a_plain_home_path_reaches_the_remote_command() {
        let ok = "bob:x:1001:1001::/home2/bob:/bin/bash\n";
        assert_eq!(passwd_home(ok, "bob").as_deref(), Some("/home2/bob"));
        for bad in [
            "bob:x:1:1::/home/../etc:/bin/sh",
            "bob:x:1:1::/home/b ob:/bin/sh",
            "bob:x:1:1::/home/$(id):/bin/sh",
            "bob:x:1:1::home/bob:/bin/sh",
            "alice:x:1:1::/home/alice:/bin/sh",
            "bob:x:1:1:/home/bob",
            "",
        ] {
            assert!(passwd_home(bad, "bob").is_none(), "{bad}");
        }
    }

    #[tokio::test]
    async fn the_home_part_is_appended_within_its_limit() {
        let dir = std::env::temp_dir().join(format!("xpanel-append-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.part");
        std::fs::write(&path, b"head").unwrap();
        assert_eq!(append_stream(&b"tail"[..], &path, 4).await.unwrap(), 4);
        assert_eq!(std::fs::read(&path).unwrap(), b"headtail");
        assert!(append_stream(&b"12345"[..], &path, 4).await.is_err());
        assert_eq!(
            read_back(&path).await.unwrap(),
            (8, crate::crypto_util::sha256_hex(b"headtail"))
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn keyscan_output_yields_each_key_with_its_fingerprint() {
        let out = format!(
            "# cp.example.com:2222 SSH-2.0-OpenSSH_9.6\n[cp.example.com]:2222 {ED}\n\n[cp.example.com]:2222 not-a-key AAAA\n"
        );
        let source = Source {
            host: "cp.example.com".to_owned(),
            port: 2222,
        };
        let keys = parse_keyscan(&source, &out);
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].key_type, "ssh-ed25519");
        assert_eq!(keys[0].fingerprint, ED_FP);
        assert_eq!(keys[0].line, format!("[cp.example.com]:2222 {ED}"));
        assert!(parse_keyscan(&source, "garbage\n# only a comment\n").is_empty());
    }

    #[test]
    fn source_fields_are_checked_before_anything_runs() {
        let ok = json!({ "host": "CP.Example.com", "port": 22 });
        assert_eq!(
            parse_source(&ok).unwrap(),
            Source {
                host: "cp.example.com".into(),
                port: 22
            }
        );
        assert!(parse_source(&json!({ "host": "203.0.113.7", "port": 2222 })).is_ok());
        for bad in [
            json!({ "host": "-oProxyCommand=x", "port": 22 }),
            json!({ "host": "a b.example.com", "port": 22 }),
            json!({ "host": "localhost", "port": 22 }),
            json!({ "host": "cp.example.com", "port": 0 }),
            json!({ "host": "cp.example.com", "port": 70000 }),
        ] {
            assert!(parse_source(&bad).is_err(), "{bad}");
        }
        assert!(is_host_key_fingerprint(ED_FP));
        assert!(!is_host_key_fingerprint("SHA256:short"));
        assert!(!is_host_key_fingerprint("MD5:aa:bb"));
        assert!(is_cpanel_user("bob2"));
        assert!(!is_cpanel_user("Bob"));
        assert!(!is_cpanel_user("bob;rm"));
    }

    #[test]
    fn ssh_uses_the_transfer_key_and_only_the_pinned_host_key() {
        let source = Source {
            host: "cp.example.com".into(),
            port: 2222,
        };
        let argv = ssh_argv(
            &source,
            Path::new("/var/lib/xpanel-import-staging/x.known_hosts"),
            &[
                "/usr/bin/sha256sum",
                "--",
                "/root/xpanel-transfer-x/cpmove-bob.tar.gz",
            ],
        );
        let joined = argv.join(" ");
        assert_eq!(argv[0], "/usr/bin/ssh");
        for part in [
            "-i /root/.ssh/xpanel_transfer_ed25519",
            "-o BatchMode=yes",
            "-o StrictHostKeyChecking=yes",
            "-o UserKnownHostsFile=/var/lib/xpanel-import-staging/x.known_hosts",
            "-o GlobalKnownHostsFile=/dev/null",
            "-p 2222 -- root@cp.example.com /usr/bin/sha256sum -- /root/xpanel-transfer-x/cpmove-bob.tar.gz",
        ] {
            assert!(joined.contains(part), "{joined}");
        }
        assert!(LinuxHostExecutor::validate_argv(&argv).is_ok());
        assert_eq!(
            keyscan_argv(&source).join(" "),
            "/usr/bin/ssh-keyscan -T 10 -p 2222 -t ed25519,ecdsa,rsa -- cp.example.com"
        );
    }

    /// The real shell runs the source's part: the folder is private while the connection lasts,
    /// and goes with everything in it when the connection ends without a word.
    #[test]
    fn the_export_folder_goes_when_the_connection_ends() {
        use std::io::BufRead as _;
        let dir = std::env::temp_dir().join(format!("xpanel-transfer-{}", uuid::Uuid::new_v4()));
        let script = export_folder_script(dir.to_str().unwrap());
        // sshd hands the words to the login shell as one line.
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", &format!("/bin/sh -c {script}")])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line, "ready\n");
        assert_eq!(
            std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        std::fs::write(dir.join("cpmove-bob.tar.gz"), b"databases").unwrap();
        drop(child.stdin.take());
        assert!(child.wait().unwrap().success());
        assert!(!dir.exists());
    }

    #[test]
    fn an_administrators_apache_files_are_named_once_for_their_account() {
        let found = "/etc/apache2/conf.d/userdata/std/2_4/bob/bob.example/app-proxy.conf\n\
                     /etc/apache2/conf.d/userdata/ssl/2_4/bob/bob.example/app-proxy.conf\n\
                     /etc/apache2/conf.d/userdata/ssl/2_4/bob/bob.example/wp-toolkit.conf\n\
                     /etc/apache2/conf.d/userdata/std/2_4/alice/bob/x.conf\n\
                     /etc/apache2/conf.d/userdata/std/2_4/bob/limits.conf\n";
        assert_eq!(
            own_web_files(found, "bob"),
            ["bob.example/app-proxy.conf", "limits.conf"]
        );
    }

    #[test]
    fn php_settings_of_the_server_are_read_by_version() {
        let text = "==> /opt/cpanel/ea-php74/root/etc/php.ini <==\n; short_open_tag = Off\n\
                    short_open_tag = On ; as before\nupload_max_filesize = 512M\n\
                    disable_functions = exec\nerror_reporting = E_ALL & ~E_NOTICE\n\
                    default_charset = \"UTF-8\"\noutput_buffering =\n\n\
                    ==> /opt/cpanel/ea-php82/root/etc/php.ini <==\nmemory_limit = 256M\n\
                    ==> /opt/other/php.ini <==\nmemory_limit = 1M\n";
        assert_eq!(
            Value::Object(parse_php_inis(text)),
            json!({
                "7.4": {
                    "short_open_tag": "On",
                    "error_reporting": "E_ALL & ~E_NOTICE",
                    "default_charset": "UTF-8",
                },
                "8.2": { "memory_limit": "256M" },
            })
        );
    }

    #[test]
    fn tweak_settings_are_read_as_key_and_value() {
        let text = "# comment\nmaxemailsperhour=200\nmycnf_auto_adjust_innodb_buffer_pool=1\n\
                    empty=\nbad key=1\nno separator\n";
        let t = parse_cpanel_config(text);
        assert_eq!(t["maxemailsperhour"], json!("200"));
        assert_eq!(t["mycnf_auto_adjust_innodb_buffer_pool"], json!("1"));
        assert_eq!(t["empty"], json!(""));
        assert_eq!(t.len(), 3, "{t:?}");
    }

    #[test]
    fn the_basic_setup_is_read_as_key_and_value() {
        let text = "ADDR 192.0.2.10\nCONTACTEMAIL admin@example.test\nNS ns1.example.test\n\
                    NS3\nTTL 14400\n# HOST old\n";
        let b = parse_wwwacct(text);
        assert_eq!(b["CONTACTEMAIL"], json!("admin@example.test"));
        assert_eq!(b["NS"], json!("ns1.example.test"));
        assert_eq!(b["NS3"], json!(""), "a key without a value is empty");
        assert_eq!(b["TTL"], json!("14400"));
        assert!(!b.contains_key("HOST"), "a comment is not a setting");
    }

    #[test]
    fn each_feature_list_keeps_what_it_turns_off_and_on() {
        let text = "==> /var/cpanel/features/default <==\nfilemanager=0\nbackup=1\n\n\
                    ==> /var/cpanel/features/Mail Only <==\nmysql=0\nftpaccts=0\nodd=yes\n\
                    ==> /etc/passwd <==\nroot=0\n";
        let lists = parse_feature_lists(text);
        assert_eq!(lists.len(), 2, "{lists:?}");
        assert_eq!(
            lists[0],
            json!({ "name": "default", "disabled": ["filemanager"], "enabled": ["backup"] })
        );
        assert_eq!(lists[1]["name"], json!("Mail Only"));
        assert_eq!(
            lists[1]["disabled"],
            json!(["mysql", "ftpaccts", "root"]),
            "a header outside the folder starts no list"
        );
    }

    #[test]
    fn the_system_php_version_is_taken_only_as_a_package_name() {
        let ok = r#"{"metadata":{"result":1},"data":{"version":"ea-php81"}}"#;
        assert_eq!(parse_php_default(ok).as_deref(), Some("ea-php81"));
        assert_eq!(
            parse_php_default(r#"{"data":{"version":"ea php; rm"}}"#),
            None
        );
        assert_eq!(parse_php_default("not json"), None);
    }

    #[test]
    fn a_package_listing_keeps_valid_packages_with_their_limits() {
        let out = r#"{"metadata":{"result":1},"data":{"pkg":[
            {"name":"basic","QUOTA":"1024","BWLIMIT":"unlimited","MAXSQL":3,"MAXPOP":"unlimited","FEATURELIST":"default"},
            {"name":"free","QUOTA":"0","BWLIMIT":"5000","MAXSUB":"x"},
            {"name":"../bad"}]}}"#;
        let p = parse_packages(out).unwrap();
        assert_eq!(p.len(), 2);
        assert_eq!(p[0]["diskQuotaMb"], json!(1024));
        assert_eq!(p[0]["bandwidthMbMonth"], json!("unlimited"));
        assert_eq!(
            p[0]["caps"],
            json!({ "databases": 3, "mailboxes": "unlimited" })
        );
        assert_eq!(
            p[1]["diskQuotaMb"],
            json!("unlimited"),
            "0 is unlimited in cPanel"
        );
        assert_eq!(p[1]["caps"], json!({}), "an unreadable count is left out");
        assert!(parse_packages(r#"{"metadata":{"result":0,"reason":"no"}}"#).is_err());
    }

    #[test]
    fn a_listing_keeps_valid_accounts_with_their_disk_in_bytes() {
        let out = r#"{"metadata":{"result":1,"reason":"OK"},"data":{"acct":[
            {"user":"alice","domain":"alice.test","plan":"gold","diskused":"1.5G","suspended":0},
            {"user":"Bad User","domain":"x.test","plan":"p","diskused":"1M","suspended":0},
            {"user":"bob","domain":"bob.test","plan":"default","diskused":"none","suspended":1},
            {"user":"carol","domain":"carol.test","plan":"p","diskused":"lots","suspended":"0"}]}}"#;
        let got = parse_accounts(out).unwrap();
        assert_eq!(got.len(), 3);
        assert_eq!(got[0]["diskBytes"], 1_610_612_736u64);
        assert_eq!(
            (got[1]["diskBytes"].clone(), got[1]["suspended"].clone()),
            (Value::Null, json!(true))
        );
        assert_eq!(got[2]["diskBytes"], Value::Null);
        assert_eq!(disk_bytes("0M"), None);
        assert_eq!(disk_bytes("0.0G"), None);
        let refused = parse_accounts(r#"{"metadata":{"result":0,"reason":"Permission denied"}}"#);
        assert!(
            refused
                .unwrap_err()
                .to_string()
                .contains("Permission denied")
        );
        assert!(parse_accounts("not json").is_err());
        assert!(parse_accounts(r#"{"metadata":{"result":1}}"#).is_err());
    }

    #[test]
    fn remote_digest_is_taken_only_when_it_is_one() {
        let d = "a".repeat(64);
        assert_eq!(
            parse_remote_digest(&format!("{d}  /root/x/cpmove-bob.tar.gz\n")),
            Some(d)
        );
        assert_eq!(parse_remote_digest("sha256sum: no such file\n"), None);
        assert_eq!(parse_remote_digest(&"A".repeat(64)), None);
    }

    #[tokio::test]
    async fn a_copy_is_kept_only_with_the_announced_size_and_digest() {
        let dir = crate::test_dir::TestDir::new("xpanel-fetch");
        let data = b"cpmove archive bytes".to_vec();
        let digest = crate::crypto_util::sha256_hex(&data);
        let good = dir.join("good.part");
        assert_eq!(
            store_stream(&data[..], &good, data.len() as u64, &digest)
                .await
                .unwrap(),
            data.len() as u64
        );
        assert_eq!(std::fs::read(&good).unwrap(), data);
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::metadata(&good).unwrap().permissions().mode() & 0o777,
            0o640
        );
        // More bytes than announced, a different digest, or an existing file: nothing is kept.
        let long = dir.join("long.part");
        assert!(store_stream(&data[..], &long, 4, &digest).await.is_err());
        assert!(!long.exists());
        let wrong = dir.join("wrong.part");
        assert!(
            store_stream(&data[..], &wrong, data.len() as u64, &"0".repeat(64))
                .await
                .is_err()
        );
        assert!(!wrong.exists());
        assert!(
            store_stream(&data[..], &good, data.len() as u64, &digest)
                .await
                .is_err()
        );
        assert_eq!(std::fs::read(&good).unwrap(), data);
    }
}
