//! The server-wide Redis or Valkey daemon: its key browser, password, RDB backups and the
//! versions the repositories offer. The agent speaks RESP on the daemon's own socket, so neither
//! a password nor a key or value reaches argv or a log.

use std::path::Path;
use std::pin::Pin;
use std::time::Duration;

use serde_json::{Value, json};
use time::OffsetDateTime;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use xpanel_core::{ErrorCode, OsFamily, Result};

use crate::db_services::{
    Change, REDIS_CONFIGS, REDIS_UNITS, apply_with_rollback, exact, precondition, redis_password,
    set_redis_directives, systemctl,
};
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::routes::AgentAppState;
use crate::server_health::iso_millis;

pub const BACKUP_DIR: &str = "/var/backups/xpanel/redis";
const KEY_PAGE: usize = 100;
const MAX_VALUE: i64 = 512 * 1024;
const PREVIEW: usize = 256;
const MAX_BULK: usize = 8 * 1024 * 1024;
const MAX_ARRAY: usize = 100_000;

/// One RESP reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resp {
    Simple(String),
    Error(String),
    Int(i64),
    Bulk(Option<Vec<u8>>),
    Array(Option<Vec<Resp>>),
}

impl Resp {
    pub(crate) fn text(&self) -> Option<String> {
        match self {
            Resp::Simple(s) => Some(s.clone()),
            Resp::Bulk(Some(b)) => String::from_utf8(b.clone()).ok(),
            Resp::Int(n) => Some(n.to_string()),
            _ => None,
        }
    }
    fn int(&self) -> Option<i64> {
        match self {
            Resp::Int(n) => Some(*n),
            other => other.text()?.parse().ok(),
        }
    }
}

trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

/// Where the daemon listens, from its configuration: TCP on loopback, or its Unix socket when
/// TCP is off (`port 0`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Tcp(u16),
    Socket(String),
}

pub fn target(text: &str) -> Target {
    let port = crate::host_databases::config_value(text, None, "port")
        .and_then(|p| p.parse().ok())
        .unwrap_or(6379);
    match crate::host_databases::config_value(text, None, "unixsocket") {
        Some(socket) if port == 0 => Target::Socket(socket),
        _ => Target::Tcp(port),
    }
}

pub fn encode(args: &[&[u8]]) -> Vec<u8> {
    let mut out = format!("*{}\r\n", args.len()).into_bytes();
    for a in args {
        out.extend_from_slice(format!("${}\r\n", a.len()).as_bytes());
        out.extend_from_slice(a);
        out.extend_from_slice(b"\r\n");
    }
    out
}

fn broken() -> xpanel_core::XpanelError {
    xpanel_err(
        ErrorCode::ServiceUnavailable,
        "Redis sent a reply this page does not read",
    )
}

type ReadFuture<'a> = Pin<Box<dyn Future<Output = Result<Resp>> + Send + 'a>>;

/// Reads one reply; arrays recurse.
pub fn read_reply<'a, R: AsyncBufReadExt + Unpin + Send>(io: &'a mut R) -> ReadFuture<'a> {
    Box::pin(async move {
        let mut line = Vec::new();
        io.read_until(b'\n', &mut line)
            .await
            .map_err(|_| broken())?;
        let line = line
            .strip_suffix(b"\r\n")
            .ok_or_else(broken)
            .map(|l| String::from_utf8_lossy(l).into_owned())?;
        let (kind, rest) = line.split_at_checked(1).ok_or_else(broken)?;
        let size = || rest.parse::<i64>().map_err(|_| broken());
        Ok(match kind {
            "+" => Resp::Simple(rest.to_owned()),
            "-" => Resp::Error(rest.to_owned()),
            ":" => Resp::Int(size()?),
            "$" => match usize::try_from(size()?) {
                Err(_) => Resp::Bulk(None),
                Ok(n) if n > MAX_BULK => return Err(broken()),
                Ok(n) => {
                    let mut buf = vec![0u8; n + 2];
                    io.read_exact(&mut buf).await.map_err(|_| broken())?;
                    buf.truncate(n);
                    Resp::Bulk(Some(buf))
                }
            },
            "*" => match usize::try_from(size()?) {
                Err(_) => Resp::Array(None),
                Ok(n) if n > MAX_ARRAY => return Err(broken()),
                Ok(n) => {
                    let mut items = Vec::with_capacity(n.min(1024));
                    for _ in 0..n {
                        items.push(read_reply(io).await?);
                    }
                    Resp::Array(Some(items))
                }
            },
            _ => return Err(broken()),
        })
    })
}

pub struct Client {
    io: BufReader<Box<dyn Stream>>,
}

/// Why a connection was not usable.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    Unreachable,
    AuthRefused,
}

impl Client {
    pub async fn connect(
        target: &Target,
        password: Option<&str>,
    ) -> std::result::Result<Self, Refusal> {
        let open = async {
            let stream: Box<dyn Stream> = match target {
                Target::Tcp(port) => Box::new(
                    tokio::net::TcpStream::connect(("127.0.0.1", *port))
                        .await
                        .ok()?,
                ),
                Target::Socket(path) => Box::new(tokio::net::UnixStream::connect(path).await.ok()?),
            };
            Some(stream)
        };
        let stream = tokio::time::timeout(Duration::from_secs(3), open)
            .await
            .ok()
            .flatten()
            .ok_or(Refusal::Unreachable)?;
        let mut client = Client {
            io: BufReader::new(stream),
        };
        if let Some(p) = password {
            match client.command(&[b"AUTH", p.as_bytes()]).await {
                Ok(Resp::Simple(_)) => {}
                Ok(_) => return Err(Refusal::AuthRefused),
                Err(_) => return Err(Refusal::Unreachable),
            }
        }
        Ok(client)
    }

    /// One command and its reply; an error reply is returned as `Resp::Error`.
    pub async fn command(&mut self, args: &[&[u8]]) -> Result<Resp> {
        let io = &mut self.io;
        let ask = async {
            io.get_mut()
                .write_all(&encode(args))
                .await
                .map_err(|_| broken())?;
            read_reply(io).await
        };
        tokio::time::timeout(Duration::from_secs(10), ask)
            .await
            .map_err(|_| {
                xpanel_err(
                    ErrorCode::ServiceUnavailable,
                    "Redis did not answer in time",
                )
            })?
    }

    /// A command whose error reply is a refusal of the request.
    pub async fn ok(&mut self, args: &[&[u8]]) -> Result<Resp> {
        match self.command(args).await? {
            Resp::Error(_) => Err(precondition(
                "Redis refused the command",
                "redis_command_refused",
            )),
            reply => Ok(reply),
        }
    }
}

/// `PING` answered with `PONG`.
pub async fn pong(target: &Target, password: Option<&str>) -> bool {
    match Client::connect(target, password).await {
        Ok(mut c) => matches!(c.command(&[b"PING"]).await, Ok(Resp::Simple(s)) if s == "PONG"),
        Err(_) => false,
    }
}

/// Where the running server-wide daemon answers every account of the server: it takes a command
/// without a password on its port, or on a socket every user may open.
pub(crate) async fn open_to_accounts(state: &AgentAppState) -> Option<String> {
    let (_, text) = config(state).await.ok()?;
    let target = target(&text);
    let address = match &target {
        Target::Tcp(port) => format!("127.0.0.1:{port}"),
        Target::Socket(path) => {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(path).ok()?.permissions().mode();
            (mode & 0o002 != 0).then(|| path.clone())?
        }
    };
    pong(&target, None).await.then_some(address)
}

/// Retries `PING` while a restarted daemon comes up.
pub async fn answers(state: &AgentAppState, target: &Target, password: Option<&str>) -> bool {
    for _ in 0..20 {
        if pong(target, password).await {
            return true;
        }
        crate::db_services::ServiceHost::pause(state.executor.as_ref()).await;
    }
    false
}

/// The memory limit and policy of the running daemon, for the server tuning profile.
pub(crate) async fn memory(state: &AgentAppState) -> Option<Value> {
    let (_, text) = config(state).await.ok()?;
    let (_, runtime, _) = view(Some(&text), true).await;
    runtime["maxMemory"].is_u64().then(|| {
        json!({
            "maxMemoryBytes": runtime["maxMemory"],
            "usedMemoryBytes": runtime["usedMemory"],
            "policy": runtime["maxMemoryPolicy"],
        })
    })
}

async fn set_live_memory(target: &Target, password: Option<&str>, bytes: u64) -> bool {
    let value = bytes.to_string();
    let Ok(mut c) = Client::connect(target, password).await else {
        return false;
    };
    let set = c
        .command(&[b"CONFIG", b"SET", b"maxmemory", value.as_bytes()])
        .await;
    matches!(set, Ok(r) if r.text().as_deref() == Some("OK"))
}

/// `POST services/redis/memory`: only the memory limit, exactly `{maxMemoryBytes, expectedBytes}`.
/// The running daemon takes it at once and the file keeps it: a restart would empty a cache that
/// is not saved to disk.
pub async fn set_memory(state: &AgentAppState, body: &Value) -> Result<Value> {
    let o = exact(body, &["maxMemoryBytes", "expectedBytes"])?;
    let wanted = o["maxMemoryBytes"]
        .as_u64()
        .filter(|bytes| *bytes <= 1 << 40)
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::Validation,
                "maxMemoryBytes must be from 0 to 1 TiB",
            )
        })?;
    let now = memory(state).await.ok_or_else(|| {
        precondition(
            "the Redis memory limit could not be read",
            "redis_service_unread",
        )
    })?;
    if now["maxMemoryBytes"] != o["expectedBytes"] {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            "the Redis memory limit changed since it was read",
        ));
    }
    let before = now["maxMemoryBytes"].as_u64().unwrap_or(0);
    let (path, text) = config(state).await?;
    let candidate = crate::db_services::redis_memory_candidate(&text, wanted);
    let (target, password) = (target(&text), redis_password(&text));
    apply_with_rollback(
        state.executor.as_ref(),
        Change {
            path,
            candidate: &candidate,
            owner: (0, 0, 0o640),
            check: None,
            activate: Vec::new(),
            reason: "redis_memory",
        },
        set_live_memory(&target, password.as_deref(), wanted),
        set_live_memory(&target, password.as_deref(), before),
    )
    .await?;
    Ok(json!({ "saved": true, "maxMemoryBytes": wanted }))
}

/// The configuration file and its text.
pub(crate) async fn config(state: &AgentAppState) -> Result<(&'static str, String)> {
    let path = REDIS_CONFIGS
        .iter()
        .copied()
        .find(|p| Path::new(p).is_file())
        .ok_or_else(|| {
            precondition(
                "Redis is not installed on this server",
                "redis_not_installed",
            )
        })?;
    let text = state.executor.read_file(path).await?.ok_or_else(|| {
        precondition(
            "the Redis configuration file could not be read",
            "redis_config_unread",
        )
    })?;
    Ok((path, text))
}

pub(crate) async fn open(state: &AgentAppState) -> Result<(Client, String)> {
    let (_, text) = config(state).await?;
    match Client::connect(&target(&text), redis_password(&text).as_deref()).await {
        Ok(c) => Ok((c, text)),
        Err(Refusal::AuthRefused) => Err(precondition(
            "Redis refused the saved password",
            "redis_auth_refused",
        )),
        Err(Refusal::Unreachable) => Err(precondition(
            "Redis must be running for this",
            "redis_not_running",
        )),
    }
}

fn database(value: &Value) -> Result<String> {
    value
        .as_i64()
        .filter(|n| (0..=255).contains(n))
        .map(|n| n.to_string())
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "the database number is not accepted"))
}

fn key_name(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|k| (1..=1024).contains(&k.len()) && !k.contains('\0'))
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "the key name is not accepted"))
}

fn length_command(kind: &str) -> Option<&'static [u8]> {
    Some(match kind {
        "string" => b"STRLEN",
        "list" => b"LLEN",
        "set" => b"SCARD",
        "zset" => b"ZCARD",
        "hash" => b"HLEN",
        "stream" => b"XLEN",
        _ => return None,
    })
}

/// `POST services/redis/keys`: one SCAN page of a database, with each key's type, length, time
/// to live and a short preview of a string value.
pub async fn list_keys(state: &AgentAppState, body: &Value) -> Result<Value> {
    let o = exact(body, &["db", "cursor", "match"])?;
    let db = database(&o["db"])?;
    let cursor = o["cursor"]
        .as_str()
        .filter(|c| (1..=20).contains(&c.len()) && c.bytes().all(|b| b.is_ascii_digit()));
    let pattern = o["match"]
        .as_str()
        .filter(|m| m.len() <= 256 && !m.contains('\0'));
    let (Some(cursor), Some(pattern)) = (cursor, pattern) else {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "the key filter is not accepted",
        ));
    };
    let (mut redis, _) = open(state).await?;
    redis.ok(&[b"SELECT", db.as_bytes()]).await?;
    let page = KEY_PAGE.to_string();
    let mut scan: Vec<&[u8]> = vec![b"SCAN", cursor.as_bytes(), b"COUNT", page.as_bytes()];
    if !pattern.is_empty() {
        scan.extend([b"MATCH".as_slice(), pattern.as_bytes()]);
    }
    let Resp::Array(Some(reply)) = redis.ok(&scan).await? else {
        return Err(broken());
    };
    let (next, names) = match reply.as_slice() {
        [next, Resp::Array(Some(names))] => (next.text().ok_or_else(broken)?, names.clone()),
        _ => return Err(broken()),
    };
    let mut keys = Vec::new();
    for name in names.iter().take(KEY_PAGE) {
        // A key that is not UTF-8 text is listed as binary and reached only by clearing its
        // database.
        let Some(key) = name.text() else {
            keys.push(json!({ "key": Value::Null, "type": "binary", "length": Value::Null, "ttlSeconds": Value::Null, "value": Value::Null, "truncated": false }));
            continue;
        };
        let kind = redis
            .ok(&[b"TYPE", key.as_bytes()])
            .await?
            .text()
            .unwrap_or_default();
        let ttl = redis.ok(&[b"TTL", key.as_bytes()]).await?.int();
        let length = match length_command(&kind) {
            Some(cmd) => redis.ok(&[cmd, key.as_bytes()]).await?.int(),
            None => None,
        };
        let value = if kind == "string" && length.unwrap_or(0) <= MAX_VALUE {
            redis.ok(&[b"GET", key.as_bytes()]).await?.text()
        } else {
            None
        };
        let preview: Option<String> = value.as_ref().map(|v| v.chars().take(PREVIEW).collect());
        keys.push(json!({
            "key": key,
            "type": kind,
            "length": length,
            "ttlSeconds": ttl.filter(|t| *t >= 0),
            "truncated": value.as_ref().is_some_and(|v| v.chars().count() > PREVIEW),
            "value": preview,
        }));
    }
    Ok(json!({ "db": o["db"], "cursor": next, "keys": keys }))
}

/// `POST services/redis/key`: sets one string key, with an optional time to live.
pub async fn set_key(state: &AgentAppState, body: &Value) -> Result<Value> {
    let o = exact(body, &["db", "key", "value", "ttlSeconds"])?;
    let db = database(&o["db"])?;
    let key = key_name(&o["key"])?;
    let value = o["value"]
        .as_str()
        .filter(|v| v.len() as i64 <= MAX_VALUE && !v.contains('\0'));
    let ttl = match &o["ttlSeconds"] {
        Value::Null => Some(None),
        v => v
            .as_i64()
            .filter(|t| (1..=315_360_000).contains(t))
            .map(|t| Some(t.to_string())),
    };
    let (Some(value), Some(ttl)) = (value, ttl) else {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "the key value or time to live is not accepted",
        ));
    };
    let (mut redis, _) = open(state).await?;
    redis.ok(&[b"SELECT", db.as_bytes()]).await?;
    let mut set: Vec<&[u8]> = vec![b"SET", key.as_bytes(), value.as_bytes()];
    if let Some(t) = &ttl {
        set.extend([b"EX".as_slice(), t.as_bytes()]);
    }
    redis.ok(&set).await?;
    Ok(json!({ "db": o["db"], "key": key, "saved": true }))
}

/// `POST services/redis/key-delete`.
pub async fn delete_key(state: &AgentAppState, body: &Value) -> Result<Value> {
    let o = exact(body, &["db", "key"])?;
    let db = database(&o["db"])?;
    let key = key_name(&o["key"])?;
    let (mut redis, _) = open(state).await?;
    redis.ok(&[b"SELECT", db.as_bytes()]).await?;
    let removed = redis.ok(&[b"DEL", key.as_bytes()]).await?.int();
    Ok(json!({ "db": o["db"], "key": key, "removed": removed }))
}

/// `POST services/redis/flush`: one database, or all when `db` is null.
pub async fn flush(state: &AgentAppState, body: &Value) -> Result<Value> {
    let o = exact(body, &["db"])?;
    let db = match &o["db"] {
        Value::Null => None,
        v => Some(database(v)?),
    };
    let (mut redis, _) = open(state).await?;
    match &db {
        None => {
            redis.ok(&[b"FLUSHALL"]).await?;
        }
        Some(n) => {
            redis.ok(&[b"SELECT", n.as_bytes()]).await?;
            redis.ok(&[b"FLUSHDB"]).await?;
        }
    }
    Ok(json!({ "flushed": o["db"] }))
}

/// A password redis.conf holds unquoted: 12 to 128 letters, digits or symbols, without spaces,
/// quotes or backslashes.
pub fn password_ok(p: &str) -> bool {
    (12..=128).contains(&p.len())
        && p.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&()*+,./:;<=>?@[]^_{}~-".contains(&b))
}

fn remote_bind(text: &str) -> bool {
    crate::host_databases::config_value(text, None, "bind").is_some_and(|b| {
        b.split_whitespace()
            .any(|a| !matches!(a.trim_start_matches('-'), "127.0.0.1" | "::1"))
    })
}

/// `POST services/redis/password`: sets or removes `requirepass`, restarts, and proves that a
/// client without the password is refused.
pub async fn set_password(state: &AgentAppState, body: &Value) -> Result<Value> {
    let o = exact(body, &["password"])?;
    let password = match &o["password"] {
        Value::Null => None,
        Value::String(p) if password_ok(p) => Some(p.as_str()),
        _ => {
            return Err(xpanel_err_detail(
                ErrorCode::Validation,
                "use 12 to 128 letters, digits or symbols, without spaces, quotes or backslashes",
                &[
                    ("stateChanged", json!(false)),
                    ("reason", json!("redis_password_rejected")),
                ],
            ));
        }
    };
    let (path, text) = config(state).await?;
    if password.is_none() && remote_bind(&text) {
        return Err(precondition(
            "close remote access before removing the password",
            "redis_remote_requires_password",
        ));
    }
    let unit = crate::host_databases::systemd_unit_state(state, REDIS_UNITS)
        .await
        .map(|(u, _, _)| u)
        .ok_or_else(|| {
            precondition(
                "the Redis service could not be observed",
                "redis_service_unread",
            )
        })?;
    let candidate = set_redis_directives(
        &text,
        &[(
            "requirepass",
            password.map(|p| vec![p.to_owned()]).unwrap_or_default(),
        )],
    );
    let at = target(&text);
    apply_with_rollback(
        state.executor.as_ref(),
        Change {
            path,
            candidate: &candidate,
            owner: (0, 0, 0o640),
            check: None,
            activate: vec![systemctl("restart", &unit)],
            reason: "redis_password",
        },
        answers(state, &at, password),
        answers(state, &at, redis_password(&text).as_deref()),
    )
    .await?;
    // The acceptance of the tool: a fresh connection without the password is refused.
    if password.is_some() {
        let refused = match Client::connect(&at, None).await {
            Ok(mut c) => matches!(
                c.command(&[b"GET", b"xpanel:probe"]).await,
                Ok(Resp::Error(_))
            ),
            Err(_) => false,
        };
        if !refused {
            return Err(xpanel_err_detail(
                ErrorCode::ServiceUnavailable,
                "the server still answers without the password",
                &[
                    ("stateChanged", json!(true)),
                    ("verificationRequired", json!(true)),
                    ("reason", json!("redis_password_not_enforced")),
                ],
            ));
        }
    }
    Ok(json!({ "saved": true, "passwordConfigured": password.is_some() }))
}

// ---- backups -------------------------------------------------------------------------------

pub fn backup_name_ok(name: &str) -> bool {
    let Some(stamp) = name
        .strip_prefix("redis-")
        .and_then(|n| n.strip_suffix(".rdb"))
    else {
        return false;
    };
    let b = stamp.as_bytes();
    b.len() == 16
        && b[8] == b'T'
        && b[15] == b'Z'
        && b[..8].iter().chain(&b[9..15]).all(|c| c.is_ascii_digit())
}

/// The data file Redis reports must be its own, under /var/lib/redis or /var/lib/valkey.
pub fn data_file_ok(path: &str) -> bool {
    let Some(rest) = path
        .strip_prefix("/var/lib/redis/")
        .or_else(|| path.strip_prefix("/var/lib/valkey/"))
    else {
        return false;
    };
    let part = |p: &str, len: usize| {
        (1..=len).contains(&p.len())
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    };
    let parts: Vec<&str> = rest.split('/').collect();
    let file = parts.last().and_then(|f| f.strip_suffix(".rdb"));
    file.is_some_and(|f| part(f, 64))
        && match parts.len() {
            1 => true,
            2 => part(parts[0], 64) && parts[0].bytes().all(|b| !b.is_ascii_uppercase()),
            _ => false,
        }
}

pub fn stamp(at: OffsetDateTime) -> String {
    at.to_offset(time::UtcOffset::UTC)
        .format(time::macros::format_description!(
            "[year][month][day]T[hour][minute][second]Z"
        ))
        .unwrap_or_default()
}

/// The backup files of a directory, newest first.
pub fn list_backups(dir: &str, valid: fn(&str) -> bool) -> Vec<Value> {
    let mut rows: Vec<(String, u64, OffsetDateTime)> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .take(500)
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    let meta = e.metadata().ok().filter(|m| m.is_file())?;
                    valid(&name).then(|| {
                        (
                            name,
                            meta.len(),
                            meta.modified()
                                .map(OffsetDateTime::from)
                                .unwrap_or(OffsetDateTime::UNIX_EPOCH),
                        )
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    rows.sort_by(|a, b| b.2.cmp(&a.2).then(a.0.cmp(&b.0)));
    rows.into_iter()
        .map(|(name, size, at)| json!({ "name": name, "sizeBytes": size, "modifiedAt": iso_millis(at) }))
        .collect()
}

pub fn backup_dir_argv(dir: &str) -> Vec<String> {
    [
        "/usr/bin/install",
        "-d",
        "-m",
        "0700",
        "-o",
        "root",
        "-g",
        "root",
        "--",
        dir,
    ]
    .map(str::to_owned)
    .to_vec()
}

pub fn copy_argv(mode: &str, owner: &str, from: &str, to: &str) -> Vec<String> {
    [
        "/usr/bin/install",
        "-m",
        mode,
        "-o",
        owner,
        "-g",
        owner,
        "--",
        from,
        to,
    ]
    .map(str::to_owned)
    .to_vec()
}

pub fn remove_argv(path: &str) -> Vec<String> {
    ["/usr/bin/rm", "-f", "--", path]
        .map(str::to_owned)
        .to_vec()
}

async fn run(state: &AgentAppState, argv: Vec<String>, reason: &str) -> Result<()> {
    let out = state.executor.run_command(&argv).await?;
    if out.ok {
        Ok(())
    } else {
        Err(xpanel_err_detail(
            ErrorCode::ConfigTestFailed,
            "the host refused the backup step",
            &[("stateChanged", json!(false)), ("reason", json!(reason))],
        ))
    }
}

pub(crate) async fn data_file(redis: &mut Client) -> Result<String> {
    let mut get = async |name: &[u8]| match redis.ok(&[b"CONFIG", b"GET", name]).await {
        Ok(Resp::Array(Some(v))) => v.get(1).and_then(Resp::text),
        _ => None,
    };
    let dir = get(b"dir").await;
    let file = get(b"dbfilename").await;
    let path = format!("{}/{}", dir.unwrap_or_default(), file.unwrap_or_default());
    if data_file_ok(&path) {
        Ok(path)
    } else {
        Err(precondition(
            "the Redis data file is outside the reviewed paths",
            "redis_data_path_unsupported",
        ))
    }
}

/// `POST services/redis/backup`: a fresh snapshot (`BGSAVE`), copied root-only into the backup
/// directory.
pub async fn backup(state: &AgentAppState, body: &Value) -> Result<Value> {
    exact(body, &[])?;
    let (mut redis, _) = open(state).await?;
    let source = data_file(&mut redis).await?;
    let before = redis.ok(&[b"LASTSAVE"]).await?.int();
    redis.ok(&[b"BGSAVE"]).await?;
    let mut saved = false;
    for _ in 0..40 {
        if redis.ok(&[b"LASTSAVE"]).await?.int() != before {
            saved = true;
            break;
        }
        crate::db_services::ServiceHost::pause(state.executor.as_ref()).await;
    }
    if !saved {
        return Err(xpanel_err_detail(
            ErrorCode::ServiceUnavailable,
            "the background save did not finish in time",
            &[
                ("stateChanged", json!(true)),
                ("verificationRequired", json!(true)),
                ("reason", json!("redis_backup_timeout")),
            ],
        ));
    }
    let name = format!("redis-{}.rdb", stamp(OffsetDateTime::now_utc()));
    run(
        state,
        backup_dir_argv(BACKUP_DIR),
        "database_backup_step_failed",
    )
    .await?;
    run(
        state,
        copy_argv("0600", "root", &source, &format!("{BACKUP_DIR}/{name}")),
        "database_backup_step_failed",
    )
    .await?;
    list_backups(BACKUP_DIR, backup_name_ok)
        .into_iter()
        .find(|r| r["name"] == name.as_str())
        .ok_or_else(|| {
            xpanel_err_detail(
                ErrorCode::ServiceUnavailable,
                "the backup file could not be confirmed",
                &[
                    ("stateChanged", json!(true)),
                    ("verificationRequired", json!(true)),
                    ("reason", json!("redis_backup_unverified")),
                ],
            )
        })
}

fn backup_name(body: &Value) -> Result<String> {
    let o = exact(body, &["name"])?;
    o["name"]
        .as_str()
        .filter(|n| backup_name_ok(n))
        .map(str::to_owned)
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "the backup name is not accepted"))
}

/// `POST services/redis/restore`: stops the daemon, puts the snapshot in place of its data file
/// and starts it again.
pub async fn restore(state: &AgentAppState, body: &Value) -> Result<Value> {
    let name = backup_name(body)?;
    if !Path::new(&format!("{BACKUP_DIR}/{name}")).is_file() {
        return Err(xpanel_err_detail(
            ErrorCode::NotFound,
            "this backup is not on the server",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("database_backup_missing")),
            ],
        ));
    }
    let (mut redis, text) = open(state).await?;
    if crate::host_databases::config_value(&text, None, "appendonly").as_deref() == Some("yes") {
        return Err(precondition(
            "Redis loads the append-only file first; switch persistence to snapshots before restoring",
            "redis_restore_requires_rdb",
        ));
    }
    let target_file = data_file(&mut redis).await?;
    drop(redis);
    let unit = crate::host_databases::systemd_unit_state(state, REDIS_UNITS)
        .await
        .map(|(u, _, _)| u)
        .ok_or_else(|| {
            precondition(
                "the Redis service could not be observed",
                "redis_service_unread",
            )
        })?;
    let owner = if target_file.starts_with("/var/lib/valkey/") {
        "valkey"
    } else {
        "redis"
    };
    let service = |verb: &str| systemctl(verb, &unit);
    let patient = state.executor.for_unit_job();
    if !patient.run_command(&service("stop")).await?.ok {
        return Err(precondition(
            "the service manager refused to stop Redis; nothing was restored",
            "database_service_control_failed",
        ));
    }
    let copied = state
        .executor
        .run_command(&copy_argv(
            "0640",
            owner,
            &format!("{BACKUP_DIR}/{name}"),
            &target_file,
        ))
        .await
        .is_ok_and(|o| o.ok);
    let started = patient
        .run_command(&service("start"))
        .await
        .is_ok_and(|o| o.ok);
    if !copied {
        return Err(xpanel_err_detail(
            ErrorCode::ConfigTestFailed,
            "the backup could not be copied; Redis started with its previous data",
            &[
                ("stateChanged", json!(!started)),
                ("reason", json!("redis_restore_copy_failed")),
            ],
        ));
    }
    if !started || !answers(state, &target(&text), redis_password(&text).as_deref()).await {
        return Err(xpanel_err_detail(
            ErrorCode::ServiceUnavailable,
            "Redis did not answer after the restore",
            &[
                ("stateChanged", json!(true)),
                ("verificationRequired", json!(true)),
                ("reason", json!("redis_restore_unverified")),
            ],
        ));
    }
    Ok(json!({ "restored": name }))
}

/// `POST services/redis/backup-delete`.
pub async fn delete_backup(state: &AgentAppState, body: &Value) -> Result<Value> {
    let name = backup_name(body)?;
    run(
        state,
        remove_argv(&format!("{BACKUP_DIR}/{name}")),
        "database_backup_step_failed",
    )
    .await?;
    Ok(json!({ "removed": name }))
}

// ---- view and versions ---------------------------------------------------------------------

/// The page's live facts: whether a password is set, the daemon's INFO, and the backups.
pub async fn view(text: Option<&str>, running: bool) -> (Option<bool>, Value, Vec<Value>) {
    let backups = list_backups(BACKUP_DIR, backup_name_ok);
    let Some(text) = text else {
        return (None, json!({ "state": "not-read" }), backups);
    };
    let password = redis_password(text);
    if !running {
        return (
            Some(password.is_some()),
            json!({ "state": "not-read" }),
            backups,
        );
    }
    let runtime = match Client::connect(&target(text), password.as_deref()).await {
        Err(Refusal::AuthRefused) => json!({ "state": "auth-refused" }),
        Err(Refusal::Unreachable) => json!({ "state": "unreachable" }),
        Ok(mut c) => {
            let info = c
                .command(&[b"INFO"])
                .await
                .ok()
                .and_then(|r| r.text())
                .unwrap_or_default();
            let mut setting = async |name: &[u8]| match c.command(&[b"CONFIG", b"GET", name]).await
            {
                Ok(Resp::Array(Some(v))) => v.get(1).and_then(Resp::text),
                _ => None,
            };
            let databases = setting(b"databases").await;
            let maxclients = setting(b"maxclients").await;
            let save = setting(b"save").await;
            runtime_of(&info, databases, maxclients, save)
        }
    };
    (Some(password.is_some()), runtime, backups)
}

pub fn runtime_of(
    info: &str,
    databases: Option<String>,
    maxclients: Option<String>,
    save: Option<String>,
) -> Value {
    let field = |key: &str| {
        info.lines()
            .find_map(|l| l.strip_prefix(&format!("{key}:")))
            .map(|v| v.trim().to_owned())
    };
    let keyspace: Vec<Value> = info
        .lines()
        .filter_map(|l| {
            let (db, rest) = l.strip_prefix("db")?.split_once(':')?;
            let get = |k: &str| {
                rest.split(',')
                    .find_map(|p| p.strip_prefix(&format!("{k}=")))
                    .and_then(|n| n.trim().parse::<u64>().ok())
            };
            Some(json!({ "db": db.parse::<u32>().ok()?, "keys": get("keys")?, "expires": get("expires")? }))
        })
        .collect();
    json!({
        "state": "read",
        "version": field("redis_version").or_else(|| field("valkey_version")),
        "usedMemory": field("used_memory").and_then(|v| v.parse::<u64>().ok()),
        "maxMemory": field("maxmemory").and_then(|v| v.parse::<u64>().ok()),
        "maxMemoryPolicy": field("maxmemory_policy"),
        "connectedClients": field("connected_clients").and_then(|v| v.parse::<u64>().ok()),
        "databases": databases.and_then(|v| v.parse::<u32>().ok()).unwrap_or(16),
        "maxclients": maxclients.and_then(|v| v.parse::<u64>().ok()),
        "snapshots": save.is_some_and(|s| !s.is_empty()),
        "keyspace": keyspace,
    })
}

/// apt-cache(8) policy: a version under "Version table:" counts when a line below it names a
/// repository, not only the dpkg status file.
pub fn parse_apt_versions(stdout: &str, package: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut inside = false;
    let mut version: Option<String> = None;
    for line in stdout.lines() {
        if !line.starts_with(' ') && line.ends_with(':') {
            let name = line.trim_end_matches(':');
            inside = name.split(':').next() == Some(package);
            version = None;
            continue;
        }
        if !inside {
            continue;
        }
        let words: Vec<&str> = line.split_whitespace().collect();
        let row = line
            .strip_prefix(" *** ")
            .or_else(|| line.strip_prefix("     "));
        if let Some(r) = row
            && !r.starts_with(' ')
            && words.len() >= 2
            && words
                .last()
                .is_some_and(|w| w.bytes().all(|b| b.is_ascii_digit()))
            && !line.contains("://")
        {
            version = r.split_whitespace().next().map(str::to_owned);
            continue;
        }
        if line.starts_with("        ")
            && words.len() >= 2
            && words[0].bytes().all(|b| b.is_ascii_digit())
            && words[1] != "/var/lib/dpkg/status"
            && let Some(v) = &version
            && !found.contains(v)
        {
            found.push(v.clone());
        }
    }
    found
}

/// dnf(8) list: `name.arch  version  repository`.
pub fn parse_dnf_versions(stdout: &str, package: &str) -> Vec<String> {
    let mut found = Vec::new();
    for line in stdout.lines() {
        let w: Vec<&str> = line.split_whitespace().collect();
        if w.len() == 3
            && w[0].rsplit_once('.').map(|(n, _)| n) == Some(package)
            && !found.contains(&w[1].to_owned())
        {
            found.push(w[1].to_owned());
        }
    }
    found
}

/// The installed package of the daemon and its version.
async fn installed_package(state: &AgentAppState) -> Option<(String, String)> {
    let names = ["redis-server", "valkey-server", "redis", "valkey"];
    if state.os.family != OsFamily::Rhel {
        return crate::host_databases::dpkg_version(state, &names[..2]).await;
    }
    for name in &names[2..] {
        let out = state
            .executor
            .run_command(&[
                "/usr/bin/rpm".to_owned(),
                "-q".to_owned(),
                "--qf".to_owned(),
                "%{VERSION}-%{RELEASE}".to_owned(),
                (*name).to_owned(),
            ])
            .await
            .ok()?;
        if out.ok {
            return Some(((*name).to_owned(), out.stdout.trim().to_owned()));
        }
    }
    None
}

/// `GET services/redis/versions`: the versions of the installed package the repositories offer.
pub async fn versions(state: &AgentAppState) -> Result<Value> {
    let (package, current) = installed_package(state).await.ok_or_else(|| {
        precondition(
            "Redis is not installed on this server",
            "redis_not_installed",
        )
    })?;
    let rhel = state.os.family == OsFamily::Rhel;
    let argv: Vec<String> = if rhel {
        [
            "/usr/bin/dnf",
            "-q",
            "list",
            "--showduplicates",
            "--available",
            &package,
        ]
        .map(str::to_owned)
        .to_vec()
    } else {
        ["/usr/bin/apt-cache", "policy", &package]
            .map(str::to_owned)
            .to_vec()
    };
    let out = state.executor.run_command(&argv).await?;
    let available = match (out.ok, rhel) {
        (false, _) => Vec::new(),
        (true, true) => parse_dnf_versions(&out.stdout, &package),
        (true, false) => parse_apt_versions(&out.stdout, &package),
    };
    Ok(json!({
        "engine": "redis",
        "package": package,
        "rollback": available.contains(&current),
        "current": current,
        "available": available,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn parse(bytes: &[u8]) -> Result<Resp> {
        let mut io = BufReader::new(bytes);
        read_reply(&mut io).await
    }

    #[tokio::test]
    async fn resp_replies_parse_and_commands_encode() {
        assert_eq!(
            encode(&[b"SET", b"k", b"a b"]),
            b"*3\r\n$3\r\nSET\r\n$1\r\nk\r\n$3\r\na b\r\n"
        );
        assert_eq!(parse(b"+OK\r\n").await.unwrap(), Resp::Simple("OK".into()));
        assert_eq!(
            parse(b"-NOAUTH Authentication required.\r\n")
                .await
                .unwrap(),
            Resp::Error("NOAUTH Authentication required.".into())
        );
        assert_eq!(parse(b"$-1\r\n").await.unwrap(), Resp::Bulk(None));
        assert_eq!(
            parse(b"*2\r\n$1\r\n0\r\n*2\r\n$1\r\na\r\n$1\r\nb\r\n")
                .await
                .unwrap(),
            Resp::Array(Some(vec![
                Resp::Bulk(Some(b"0".to_vec())),
                Resp::Array(Some(vec![
                    Resp::Bulk(Some(b"a".to_vec())),
                    Resp::Bulk(Some(b"b".to_vec()))
                ]))
            ]))
        );
        assert!(parse(b"$5\r\nab").await.is_err());
        assert!(parse(b"?\r\n").await.is_err());
    }

    #[tokio::test]
    async fn the_client_authenticates_and_scans_against_a_live_socket() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 1024];
            let mut seen = Vec::new();
            for reply in [&b"+OK\r\n"[..], b"*2\r\n$1\r\n0\r\n*1\r\n$3\r\nfoo\r\n"] {
                let n = s.read(&mut buf).await.unwrap();
                seen.extend_from_slice(&buf[..n]);
                s.write_all(reply).await.unwrap();
            }
            seen
        });
        let mut c = Client::connect(&Target::Tcp(port), Some("Secret-Pass-123"))
            .await
            .unwrap();
        let reply = c.ok(&[b"SCAN", b"0"]).await.unwrap();
        assert!(matches!(reply, Resp::Array(Some(ref v)) if v.len() == 2));
        let seen = server.await.unwrap();
        assert!(seen.starts_with(b"*2\r\n$4\r\nAUTH\r\n$15\r\nSecret-Pass-123\r\n"));
    }

    #[test]
    fn names_paths_and_passwords_are_reviewed() {
        assert!(backup_name_ok("redis-20261216T010203Z.rdb"));
        assert!(!backup_name_ok("redis-20261216T010203Z.rdb/../x"));
        assert!(!backup_name_ok("../redis-20261216T010203Z.rdb"));
        assert!(data_file_ok("/var/lib/redis/dump.rdb"));
        assert!(data_file_ok("/var/lib/valkey/main/dump.rdb"));
        assert!(!data_file_ok("/var/lib/redis/../../etc/shadow.rdb"));
        assert!(!data_file_ok("/etc/dump.rdb"));
        assert!(password_ok("Strong-Pass_2026!"));
        assert!(!password_ok("has space in it!"));
        assert!(!password_ok("short"));
        assert!(!password_ok("quote\"inside-long"));
        assert_eq!(
            copy_argv(
                "0640",
                "redis",
                "/var/backups/xpanel/redis/redis-20261216T010203Z.rdb",
                "/var/lib/redis/dump.rdb"
            ),
            [
                "/usr/bin/install",
                "-m",
                "0640",
                "-o",
                "redis",
                "-g",
                "redis",
                "--",
                "/var/backups/xpanel/redis/redis-20261216T010203Z.rdb",
                "/var/lib/redis/dump.rdb"
            ]
        );
        assert_eq!(
            stamp(OffsetDateTime::from_unix_timestamp(1_781_571_723).unwrap()),
            "20260616T010203Z"
        );
        assert!(remote_bind("bind 0.0.0.0\n"));
        assert!(!remote_bind("bind 127.0.0.1 -::1\n"));
        assert_eq!(
            target("port 0\nunixsocket /run/redis/redis.sock\n"),
            Target::Socket("/run/redis/redis.sock".into())
        );
        assert_eq!(target("port 6380\n"), Target::Tcp(6380));
    }

    #[test]
    fn repository_versions_parse() {
        let apt = "redis-server:\n  Installed: 5:7.0.15-1build2\n  Candidate: 5:7.0.15-1build2\n  Version table:\n *** 5:7.0.15-1build2 500\n        500 http://archive.ubuntu.com/ubuntu noble/universe amd64 Packages\n        100 /var/lib/dpkg/status\n     6:7.2.4-1rl1~noble1 500\n        500 https://packages.redis.io/deb noble/main amd64 Packages\n     5:6.0.0-1 100\n        100 /var/lib/dpkg/status\n";
        assert_eq!(
            parse_apt_versions(apt, "redis-server"),
            ["5:7.0.15-1build2", "6:7.2.4-1rl1~noble1"]
        );
        let dnf = "Available Packages\nredis.x86_64    7.2.6-1.el9    appstream\nredis.x86_64    6.2.14-1.el9   appstream\nvalkey.x86_64   8.0.1-1.el9    epel\n";
        assert_eq!(
            parse_dnf_versions(dnf, "redis"),
            ["7.2.6-1.el9", "6.2.14-1.el9"]
        );
        let runtime = runtime_of(
            "# Server\r\nredis_version:7.0.15\r\nused_memory:1024\r\nmaxmemory:67108864\r\nmaxmemory_policy:noeviction\r\nconnected_clients:2\r\n# Keyspace\r\ndb0:keys=3,expires=1,avg_ttl=0\r\n",
            Some("16".into()),
            Some("10000".into()),
            Some(String::new()),
        );
        assert_eq!(runtime["version"], "7.0.15");
        assert_eq!(runtime["maxMemory"], json!(67_108_864));
        assert_eq!(runtime["maxMemoryPolicy"], "noeviction");
        assert_eq!(
            runtime["keyspace"],
            json!([{ "db": 0, "keys": 3, "expires": 1 }])
        );
        assert_eq!(runtime["snapshots"], json!(false));
    }
}
