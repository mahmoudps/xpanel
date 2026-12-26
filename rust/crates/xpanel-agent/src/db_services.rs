//! Settings of the server database daemons (xWHM database service panel): validated values go
//! to a file xPanel manages, the daemon's own check runs, the service restarts or reloads, the
//! running daemon is verified, and any failure puts the previous file back and activates it again.

use std::net::IpAddr;
use std::path::Path;
use std::time::Duration;

use serde_json::{Map, Value, json};
use xpanel_core::{ErrorCode, OsFamily, Result, XpanelError};

use crate::crypto_util::sha256_hex;
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::{CommandResult, LinuxHostExecutor};
use crate::routes::AgentAppState;

pub const MYSQL_DROPIN_DEBIAN: &str = "/etc/mysql/mariadb.conf.d/90-xpanel-mysql.cnf";
pub const MYSQL_DROPIN_RHEL: &str = "/etc/my.cnf.d/90-xpanel-mysql.cnf";
const MAX_TEXT: usize = 256 * 1024;
pub(crate) const REDIS_CONFIGS: &[&str] = &[
    "/etc/valkey/valkey.conf",
    "/etc/redis/redis.conf",
    "/etc/redis.conf",
];
pub(crate) const REDIS_UNITS: &[&str] = &[
    "redis-server.service",
    "valkey-server.service",
    "redis.service",
    "valkey.service",
];
const MONGOD_CONF: &str = "/etc/mongod.conf";
const REDIS_POLICIES: &[&str] = &[
    "noeviction",
    "allkeys-lru",
    "allkeys-lfu",
    "allkeys-random",
    "volatile-lru",
    "volatile-lfu",
    "volatile-random",
    "volatile-ttl",
];
const PG_SETTINGS: &[(&str, &str)] = &[
    ("maxConnections", "max_connections"),
    ("sharedBuffers", "shared_buffers"),
    ("workMem", "work_mem"),
    ("maintenanceWorkMem", "maintenance_work_mem"),
    ("effectiveCacheSize", "effective_cache_size"),
    ("logMinDurationMs", "log_min_duration_statement"),
];

/// The host a change touches; tests script it.
pub trait ServiceHost: Sync {
    fn run(&self, argv: Vec<String>) -> impl Future<Output = CommandResult> + Send;
    fn read(&self, path: &str) -> impl Future<Output = Option<String>> + Send;
    /// `(uid, gid, mode)` of an existing file.
    fn stat(&self, path: &str) -> Option<(u32, u32, u32)>;
    /// Writes `content` with the given ownership, or removes the file for `None`.
    fn write(
        &self,
        path: &str,
        content: Option<&str>,
        owner: (u32, u32, u32),
    ) -> impl Future<Output = Result<()>> + Send;
    fn pause(&self) -> impl Future<Output = ()> + Send;
}

impl ServiceHost for LinuxHostExecutor {
    async fn run(&self, argv: Vec<String>) -> CommandResult {
        self.for_unit_job()
            .run_command(&argv)
            .await
            .unwrap_or_else(|e| CommandResult {
                ok: false,
                code: -1,
                stdout: String::new(),
                stderr: e.message,
            })
    }

    async fn read(&self, path: &str) -> Option<String> {
        self.read_file(path).await.ok().flatten()
    }

    fn stat(&self, path: &str) -> Option<(u32, u32, u32)> {
        use std::os::unix::fs::MetadataExt;
        let m = std::fs::symlink_metadata(path)
            .ok()
            .filter(|m| m.is_file())?;
        Some((m.uid(), m.gid(), m.mode() & 0o7777))
    }

    async fn write(&self, path: &str, content: Option<&str>, owner: (u32, u32, u32)) -> Result<()> {
        match content {
            Some(text) => {
                self.write_file(
                    path,
                    text,
                    owner.2,
                    &owner.0.to_string(),
                    &owner.1.to_string(),
                )
                .await
            }
            None => self.remove_path(path).await,
        }
    }

    async fn pause(&self) {
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|p| (*p).to_owned()).collect()
}

pub(crate) fn systemctl(verb: &str, unit: &str) -> Vec<String> {
    argv(&["/usr/bin/systemctl", verb, "--", unit])
}

/// One change, proven on the running daemon. `check` is the daemon's own test of the new file;
/// `activate` the service steps; `verify` asks the running daemon. A refusal puts the previous
/// file back and activates it again, so a daemon never stays down on a rejected value.
pub struct Change<'a> {
    pub path: &'a str,
    pub candidate: &'a str,
    pub owner: (u32, u32, u32),
    pub check: Option<Vec<String>>,
    pub activate: Vec<Vec<String>>,
    pub reason: &'a str,
}

async fn activate(host: &impl ServiceHost, steps: &[Vec<String>]) -> Option<String> {
    for step in steps {
        let out = host.run(step.clone()).await;
        if !out.ok {
            return Some(format!(
                "the service manager refused to {}: {}",
                step[1],
                out.stderr.lines().next().unwrap_or("").trim()
            ));
        }
    }
    None
}

/// `verify` and `verify_restored` are lazy: each runs only when its step is reached.
pub async fn apply_with_rollback(
    host: &impl ServiceHost,
    change: Change<'_>,
    verify: impl Future<Output = bool>,
    verify_restored: impl Future<Output = bool>,
) -> Result<()> {
    let previous = host.read(change.path).await;
    let owner = host.stat(change.path).unwrap_or(change.owner);
    host.write(change.path, Some(change.candidate), owner)
        .await?;
    let refusal = match &change.check {
        Some(check) => {
            let out = host.run(check.clone()).await;
            (!out.ok).then(|| {
                let first: String = out
                    .stderr
                    .lines()
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(200)
                    .collect();
                if first.is_empty() {
                    "the daemon refused the configuration".to_owned()
                } else {
                    first
                }
            })
        }
        None => None,
    };
    let refusal = match refusal {
        Some(r) => Some(r),
        None => match activate(host, &change.activate).await {
            Some(r) => Some(r),
            None if verify.await => return Ok(()),
            None => Some("the service did not answer with the new settings".to_owned()),
        },
    };
    let restored = host
        .write(change.path, previous.as_deref(), owner)
        .await
        .is_ok()
        && activate(host, &change.activate).await.is_none()
        && verify_restored.await;
    let mut detail = std::collections::BTreeMap::new();
    detail.insert(
        "reason".to_owned(),
        json!(format!(
            "{}_{}",
            change.reason,
            if restored {
                "rejected"
            } else {
                "restore_failed"
            }
        )),
    );
    detail.insert("restored".to_owned(), json!(restored));
    detail.insert("stateChanged".to_owned(), json!(!restored));
    if !restored {
        detail.insert("verificationRequired".to_owned(), json!(true));
    }
    Err(XpanelError::with_detail(
        ErrorCode::ConfigTestFailed,
        refusal.unwrap_or_default(),
        detail,
    ))
}

pub(crate) fn exact<'a>(body: &'a Value, keys: &[&str]) -> Result<&'a Map<String, Value>> {
    body.as_object()
        .filter(|o| o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k)))
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::Validation,
                format!("exactly {} are required", keys.join(", ")),
            )
        })
}

fn bounded(value: &Value, min: i64, max: i64, label: &str) -> Result<i64> {
    value
        .as_i64()
        .filter(|n| (min..=max).contains(n))
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::Validation,
                format!("{label} must be from {min} to {max}"),
            )
        })
}

fn port(value: &Value) -> Result<i64> {
    bounded(value, 1024, 65535, "port")
}

pub(crate) fn precondition(message: &str, reason: &str) -> XpanelError {
    xpanel_err_detail(
        ErrorCode::PreconditionFailed,
        message,
        &[("stateChanged", json!(false)), ("reason", json!(reason))],
    )
}

/// `POST /host/databases/services/<engine>/<op>`: the writes of the database service pages.
/// Each is boxed, so the future the request path holds stays small.
pub async fn save(
    state: &AgentAppState,
    actor: &str,
    method: &str,
    path: &str,
    body: &Value,
) -> Result<Value> {
    match (method, path) {
        ("POST", "postgresql/config") => {
            Box::pin(save_file(state, "postgresql", "config", body)).await
        }
        ("POST", "postgresql/hba") => Box::pin(save_file(state, "postgresql", "hba", body)).await,
        ("POST", "redis/config") => Box::pin(save_file(state, "redis", "config", body)).await,
        ("POST", "mongodb/config") => Box::pin(save_file(state, "mongodb", "config", body)).await,
        ("POST", "redis/password") => Box::pin(crate::db_redis::set_password(state, body)).await,
        ("POST", "redis/keys") => Box::pin(crate::db_redis::list_keys(state, body)).await,
        ("POST", "redis/key") => Box::pin(crate::db_redis::set_key(state, body)).await,
        ("POST", "redis/key-delete") => Box::pin(crate::db_redis::delete_key(state, body)).await,
        ("POST", "redis/flush") => Box::pin(crate::db_redis::flush(state, body)).await,
        ("POST", "redis/backup") => Box::pin(crate::db_redis::backup(state, body)).await,
        ("POST", "redis/restore") => Box::pin(crate::db_redis::restore(state, body)).await,
        ("POST", "redis/backup-delete") => crate::db_redis::delete_backup(state, body).await,
        ("POST", "mongodb/backup") => Box::pin(crate::db_mongodb::backup(state, actor, body)).await,
        ("POST", "mongodb/restore") => {
            Box::pin(crate::db_mongodb::restore(state, actor, body)).await
        }
        ("POST", "mongodb/backup-delete") => crate::db_mongodb::delete_backup(state, body).await,
        ("POST", "mongodb/import") => Box::pin(crate::db_mongodb::import(state, body)).await,
        ("POST", "mysql/settings" | "mariadb/settings") => {
            Box::pin(mysql_save_settings(state, body)).await
        }
        ("POST", "mysql/config" | "mariadb/config") => {
            Box::pin(mysql_save_config(state, body)).await
        }
        ("POST", "mysql/preview" | "mariadb/preview") => Box::pin(mysql_preview(state, body)).await,
        ("POST", "postgresql/settings") => Box::pin(pg_save_settings(state, body)).await,
        ("POST", "redis/settings") => Box::pin(redis_save_settings(state, body)).await,
        ("POST", "redis/memory") => Box::pin(crate::db_redis::set_memory(state, body)).await,
        ("POST", "mongodb/settings") => Box::pin(mongodb_save_settings(state, body)).await,
        ("POST", "redis/version") => {
            Box::pin(crate::db_switch::redis_version(state, actor, body)).await
        }
        ("POST", "postgresql/version") => {
            Box::pin(crate::db_switch::postgresql_version(state, actor, body)).await
        }
        ("POST", "postgresql/data-directory") => {
            Box::pin(crate::db_switch::postgresql_data_directory(
                state, actor, body,
            ))
            .await
        }
        ("POST", "mongodb/auth") => Box::pin(crate::db_mongodb::set_auth(state, body)).await,
        ("POST", "mongodb/database") => {
            Box::pin(crate::db_mongodb::create_database(state, body)).await
        }
        ("POST", "mongodb/database-delete") => {
            Box::pin(crate::db_mongodb::delete_databases(state, body)).await
        }
        ("POST", "mongodb/user-password") => {
            Box::pin(crate::db_mongodb::set_user_password(state, body)).await
        }
        _ => Err(xpanel_err(
            ErrorCode::NotFound,
            format!("database service route {method} {path} not found"),
        )),
    }
}

// ---- configuration files -------------------------------------------------------------------

const HIDDEN: &str = "<hidden by xPanel>";

/// The start of a line that holds a credential, per engine.
fn secret_line(engine: &str) -> &'static regex::Regex {
    use std::sync::OnceLock;
    static REDIS: OnceLock<regex::Regex> = OnceLock::new();
    static MONGODB: OnceLock<regex::Regex> = OnceLock::new();
    static POSTGRESQL: OnceLock<regex::Regex> = OnceLock::new();
    let (cell, pattern) = match engine {
        "redis" => (
            &REDIS,
            r"(?i)^\s*(?:requirepass|masterauth|masteruser|user|tls-key-file-pass|tls-client-key-file-pass)\s",
        ),
        "mongodb" => (&MONGODB, r"^\s*[A-Za-z]*[Pp]assword:"),
        _ => (
            &POSTGRESQL,
            r"^\s*(?:primary_conninfo|ssl_passphrase_command)\b",
        ),
    };
    cell.get_or_init(|| regex::Regex::new(pattern).expect("valid secret pattern"))
}

/// The editor never holds a credential: each secret line becomes a placeholder.
pub fn hide_secrets(engine: &str, text: &str) -> String {
    let pattern = secret_line(engine);
    text.split('\n')
        .map(|line| match pattern.find(line) {
            Some(m) => format!("{} {HIDDEN}", m.as_str().trim_end()),
            None => line.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Puts the current secret lines back in place of their placeholders, which must survive the
/// edit unchanged and in the same number.
pub fn restore_secrets(engine: &str, edited: &str, current: &str) -> Result<String> {
    let pattern = secret_line(engine);
    let secrets: Vec<&str> = current
        .split('\n')
        .filter(|l| pattern.is_match(l))
        .collect();
    let found: Vec<&str> = edited.split('\n').filter(|l| pattern.is_match(l)).collect();
    if found.len() != secrets.len() || found.iter().any(|l| !l.ends_with(&format!(" {HIDDEN}"))) {
        return Err(xpanel_err_detail(
            ErrorCode::Validation,
            "secret lines stay as they are here; use the password form",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("secret_line_changed")),
            ],
        ));
    }
    let mut next = secrets.into_iter();
    Ok(edited
        .split('\n')
        .map(|l| {
            if pattern.is_match(l) {
                next.next().unwrap_or(l)
            } else {
                l
            }
        })
        .collect::<Vec<_>>()
        .join("\n"))
}

/// The revision the editor names: the hash of the text it was shown.
pub fn file_revision(engine: &str, text: &str) -> String {
    sha256_hex(hide_secrets(engine, text).as_bytes())
}

fn edited_text(body: &Value) -> Result<(&str, &str)> {
    let o = exact(body, &["text", "expectedRevision"])?;
    let text = o["text"]
        .as_str()
        .filter(|t| !t.is_empty() && t.len() <= MAX_TEXT && !t.contains('\0'))
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::Validation,
                "the configuration text is not accepted",
            )
        })?;
    let revision = o["expectedRevision"]
        .as_str()
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "expectedRevision is required"))?;
    Ok((text, revision))
}

/// PostgreSQL's own files: the Debian /etc tree, or a file directly in the EL data directory.
pub fn pg_file_path_ok(path: &str) -> bool {
    let debian = path.strip_prefix("/etc/postgresql/").and_then(|r| {
        let (major, rest) = r.split_once('/')?;
        (major.len() == 2 && major.bytes().all(|b| b.is_ascii_digit())).then_some(rest)
    });
    matches!(debian, Some("main/postgresql.conf" | "main/pg_hba.conf"))
        || matches!(
            path,
            "/var/lib/pgsql/data/postgresql.conf" | "/var/lib/pgsql/data/pg_hba.conf"
        )
}

/// The rule xPanel itself signs in with (peer over the socket) must stay.
pub fn hba_keeps_admin_rule(text: &str) -> bool {
    text.lines().any(|line| {
        let w: Vec<&str> = line.split_whitespace().collect();
        let names_postgres = |field: &str| {
            field == "all"
                || field
                    .split(',')
                    .any(|n| n.trim_matches(['"', '+']) == "postgres")
        };
        w.len() >= 4
            && w[0] == "local"
            && names_postgres(w[1])
            && names_postgres(w[2])
            && matches!(w[3], "peer" | "trust")
    })
}

const PG_HBA_CHECK: &str = "DO $$DECLARE r record; BEGIN SELECT line_number, error INTO r FROM pg_catalog.pg_hba_file_rules WHERE error IS NOT NULL ORDER BY line_number LIMIT 1; IF FOUND THEN RAISE EXCEPTION 'pg_hba.conf line %: %', r.line_number, r.error; END IF; END$$;";

/// The daemon's own test of an edited file: `postgres -C` reads the whole configuration and
/// exits beside a running server; the hba view parses the file on disk.
pub fn pg_check_argv(kind: &str, binary: &str, data: &str, path: &str) -> Vec<String> {
    let mut out = argv(&["/usr/sbin/runuser", "-u", "postgres", "--"]);
    if kind == "hba" {
        out.extend(argv(&[
            "/usr/bin/psql",
            "-X",
            "-q",
            "-v",
            "ON_ERROR_STOP=1",
            "-d",
            "postgres",
            "-c",
            PG_HBA_CHECK,
        ]));
    } else {
        out.extend([
            binary.to_owned(),
            "-D".to_owned(),
            data.to_owned(),
            "-c".to_owned(),
            format!("config_file={path}"),
            "-C".to_owned(),
            "port".to_owned(),
        ]);
    }
    out
}

/// The PostgreSQL server binary of a running cluster.
pub fn pg_binary(family: OsFamily, version_num: &str) -> Option<String> {
    let major = version_num.parse::<u32>().ok()? / 10000;
    Some(if family == OsFamily::Rhel {
        "/usr/bin/postgres".to_owned()
    } else {
        format!("/usr/lib/postgresql/{major}/bin/postgres")
    })
}

fn redis_config_path() -> Result<&'static str> {
    REDIS_CONFIGS
        .iter()
        .copied()
        .find(|p| Path::new(p).is_file())
        .ok_or_else(|| {
            precondition(
                "Redis is not installed on this server",
                "redis_not_installed",
            )
        })
}

async fn unit_of(state: &AgentAppState, units: &[&str], engine: &str) -> Result<String> {
    crate::host_databases::systemd_unit_state(state, units)
        .await
        .map(|(u, _, _)| u)
        .ok_or_else(|| {
            precondition(
                "the service unit could not be observed",
                &format!("{engine}_service_unread"),
            )
        })
}

/// `POST services/<engine>/config|hba`: the edited file, checked against the revision it was
/// read at, with its secret lines put back, tested by the daemon, activated and verified.
async fn save_file(state: &AgentAppState, engine: &str, kind: &str, body: &Value) -> Result<Value> {
    let (text, expected) = edited_text(body)?;
    if kind == "hba" && !hba_keeps_admin_rule(text) {
        return Err(xpanel_err_detail(
            ErrorCode::Validation,
            "keep a local peer rule for the postgres user: xPanel signs in with it",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("postgresql_admin_rule_required")),
            ],
        ));
    }
    let (path, check, activate) = match engine {
        "postgresql" => {
            let unit = unit_of(state, &["postgresql.service"], engine).await?;
            let (Some(path), Some(data), Some(version)) = (
                pg_scalar(
                    state,
                    if kind == "hba" {
                        "SHOW hba_file;"
                    } else {
                        "SHOW config_file;"
                    },
                )
                .await,
                pg_scalar(state, "SHOW data_directory;").await,
                pg_scalar(state, "SHOW server_version_num;").await,
            ) else {
                return Err(precondition(
                    "PostgreSQL must be running for this",
                    "postgresql_not_running",
                ));
            };
            if !pg_file_path_ok(&path) {
                return Err(precondition(
                    "the PostgreSQL files are outside the reviewed paths",
                    "postgresql_paths_unsupported",
                ));
            }
            let binary = pg_binary(state.os.family, &version).unwrap_or_default();
            let check = pg_check_argv(kind, &binary, data.trim_end_matches('/'), &path);
            (path, Some(check), systemctl("reload", &unit))
        }
        "redis" => {
            let unit = unit_of(state, REDIS_UNITS, engine).await?;
            (
                redis_config_path()?.to_owned(),
                None,
                systemctl("restart", &unit),
            )
        }
        _ => {
            let unit = unit_of(state, &["mongod.service"], engine).await?;
            (MONGOD_CONF.to_owned(), None, systemctl("restart", &unit))
        }
    };
    let current = state.executor.read_file(&path).await?.ok_or_else(|| {
        precondition(
            "the configuration file could not be read; nothing was changed",
            &format!("{engine}_config_unread"),
        )
    })?;
    let owner = ServiceHost::stat(state.executor.as_ref(), &path).ok_or_else(|| {
        precondition(
            "the configuration file could not be read; nothing was changed",
            &format!("{engine}_config_unread"),
        )
    })?;
    if expected != file_revision(engine, &current) {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            "the file changed since it was read",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("config_changed")),
            ],
        ));
    }
    let mut candidate = restore_secrets(engine, text, &current)?;
    if !candidate.ends_with('\n') {
        candidate.push('\n');
    }
    let reason = format!("{engine}_{kind}");
    let change = Change {
        path: &path,
        candidate: &candidate,
        owner,
        check,
        activate: vec![activate],
        reason: &reason,
    };
    match engine {
        "postgresql" => {
            apply_with_rollback(
                state.executor.as_ref(),
                change,
                pg_answers(state),
                pg_answers(state),
            )
            .await?
        }
        "redis" => {
            apply_with_rollback(
                state.executor.as_ref(),
                change,
                crate::db_redis::answers(
                    state,
                    &crate::db_redis::target(&candidate),
                    redis_password(&candidate).as_deref(),
                ),
                crate::db_redis::answers(
                    state,
                    &crate::db_redis::target(&current),
                    redis_password(&current).as_deref(),
                ),
            )
            .await?
        }
        _ => {
            let port_of = |t: &str| {
                crate::host_databases::config_value(t, Some("net"), "port")
                    .and_then(|p| p.parse().ok())
                    .unwrap_or(27017)
            };
            apply_with_rollback(
                state.executor.as_ref(),
                change,
                tcp_answers(state, port_of(&candidate)),
                tcp_answers(state, port_of(&current)),
            )
            .await?
        }
    }
    Ok(json!({ "saved": true, "path": path, "revision": file_revision(engine, &candidate) }))
}

// ---- MariaDB / MySQL ----------------------------------------------------------------------

pub fn mysql_dropin(family: OsFamily) -> &'static str {
    if family == OsFamily::Rhel {
        MYSQL_DROPIN_RHEL
    } else {
        MYSQL_DROPIN_DEBIAN
    }
}

fn mysql_bind(value: &str) -> Result<String> {
    let v = value.trim();
    if matches!(v, "*" | "localhost" | "0.0.0.0" | "::") || v.parse::<IpAddr>().is_ok() {
        Ok(v.to_owned())
    } else {
        Err(xpanel_err(
            ErrorCode::Validation,
            "bindAddress must be an IPv4 or IPv6 address, localhost or *",
        ))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MysqlSettings {
    pub port: i64,
    pub bind_address: String,
    pub skip_networking: bool,
}

/// Network settings only: `max_connections` belongs to Database Tuning, whose
/// `95-xpanel-tuning.cnf` is read last and would win over this file.
pub fn mysql_settings(body: &Value) -> Result<MysqlSettings> {
    let o = exact(body, &["port", "bindAddress", "skipNetworking"])?;
    Ok(MysqlSettings {
        port: port(&o["port"])?,
        bind_address: mysql_bind(o["bindAddress"].as_str().unwrap_or("-"))?,
        skip_networking: o["skipNetworking"]
            .as_bool()
            .ok_or_else(|| xpanel_err(ErrorCode::Validation, "skipNetworking must be a boolean"))?,
    })
}

pub fn render_mysql_dropin(s: &MysqlSettings) -> String {
    format!(
        "# Managed by xPanel MySQL service (90-xpanel-mysql.cnf).\n[mysqld]\nport = {}\nbind_address = {}\nskip_networking = {}\n",
        s.port,
        s.bind_address,
        u8::from(s.skip_networking)
    )
}

/// A hand-edited drop-in: `[mysqld]`-style sections and `key = value` lines, without the
/// client sections or the directives that load code or files.
pub fn mysql_dropin_text(text: &Value) -> Result<String> {
    let bad = |m: &str| xpanel_err(ErrorCode::Validation, m.to_owned());
    let text = text
        .as_str()
        .filter(|t| !t.is_empty() && t.len() <= MAX_TEXT)
        .filter(|t| {
            !t.chars()
                .any(|c| c.is_control() && c != '\n' && c != '\r' && c != '\t')
        })
        .ok_or_else(|| bad("the MySQL configuration text is not accepted"))?;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if let Some(section) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let section = section.to_ascii_lowercase();
            if matches!(
                section.as_str(),
                "client" | "mysql" | "mariadb-client" | "mysqldump" | "mysqladmin"
            ) || section.is_empty()
                || !section
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
            {
                return Err(bad("this section is not editable here"));
            }
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .map_or((line, ""), |(k, v)| (k.trim(), v.trim()));
        let key = key.to_ascii_lowercase().replace('-', "_");
        if key.is_empty()
            || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || !key.as_bytes()[0].is_ascii_alphabetic()
        {
            return Err(bad("invalid MySQL configuration directive syntax"));
        }
        if matches!(
            key.as_str(),
            "init_file"
                | "plugin_load"
                | "plugin_load_add"
                | "local_infile"
                | "secure_file_priv"
                | "chroot"
        ) {
            return Err(bad("this directive is not permitted in this drop-in"));
        }
        match key.as_str() {
            "port" => {
                port(&json!(value.parse::<i64>().unwrap_or(0)))?;
            }
            "bind_address" => {
                mysql_bind(value)?;
            }
            "max_connections" => {
                bounded(
                    &json!(value.parse::<i64>().unwrap_or(0)),
                    10,
                    10_000,
                    "max_connections",
                )?;
            }
            _ => {}
        }
    }
    Ok(if text.ends_with('\n') {
        text.to_owned()
    } else {
        format!("{text}\n")
    })
}

pub fn diff_lines(current: Option<&str>, proposed: &str) -> (String, bool) {
    if current.unwrap_or_default() == proposed {
        return (String::new(), false);
    }
    let before: Vec<&str> = current.map(|c| c.lines().collect()).unwrap_or_default();
    let after: Vec<&str> = proposed.lines().collect();
    let mut out = vec![
        "--- current/90-xpanel-mysql.cnf".to_owned(),
        "+++ proposed/90-xpanel-mysql.cnf".to_owned(),
    ];
    out.extend(
        before
            .iter()
            .filter(|l| !after.contains(l))
            .map(|l| format!("- {l}")),
    );
    out.extend(
        after
            .iter()
            .filter(|l| !before.contains(l))
            .map(|l| format!("+ {l}")),
    );
    (out.join("\n"), true)
}

async fn mysql_unit(state: &AgentAppState) -> Result<String> {
    crate::host_databases::systemd_unit_state(state, &["mariadb.service", "mysql.service"])
        .await
        .map(|(u, _, _)| u)
        .ok_or_else(|| {
            precondition(
                "MariaDB/MySQL is not installed on this server",
                "mysql_not_installed",
            )
        })
}

async fn mysql_answers(state: &AgentAppState, expected: Option<&MysqlSettings>) -> bool {
    for _ in 0..24 {
        if state
            .executor
            .run_mariadb("SELECT 1;")
            .await
            .is_ok_and(|o| o.trim() == "1")
        {
            let Some(s) = expected else { return true };
            let Ok(out) = state
                .executor
                .run_mariadb("SHOW GLOBAL VARIABLES WHERE Variable_name IN ('port', 'bind_address', 'skip_networking');")
                .await
            else {
                return false;
            };
            let get = |k: &str| {
                out.lines()
                    .find_map(|l| l.strip_prefix(&format!("{k}\t")))
                    .map(str::trim)
            };
            return get("port") == Some(&s.port.to_string())
                && get("bind_address") == Some(s.bind_address.as_str())
                && get("skip_networking") == Some(if s.skip_networking { "ON" } else { "OFF" });
        }
        state.executor.pause().await;
    }
    false
}

fn mysql_check() -> Option<Vec<String>> {
    let binary = crate::compiler::MARIADB_SERVER_BINARY;
    Path::new(binary)
        .exists()
        .then(|| argv(&[binary, "--verbose", "--help"]))
}

async fn mysql_apply(
    state: &AgentAppState,
    candidate: &str,
    expected: Option<&MysqlSettings>,
    reason: &str,
) -> Result<()> {
    let unit = mysql_unit(state).await?;
    let path = mysql_dropin(state.os.family);
    apply_with_rollback(
        state.executor.as_ref(),
        Change {
            path,
            candidate,
            owner: (0, 0, 0o644),
            check: mysql_check(),
            activate: vec![systemctl("restart", &unit)],
            reason,
        },
        mysql_answers(state, expected),
        mysql_answers(state, None),
    )
    .await
}

pub async fn mysql_config(state: &AgentAppState) -> Result<Value> {
    mysql_unit(state).await?;
    let path = mysql_dropin(state.os.family);
    let raw = state.executor.read_file(path).await?;
    Ok(json!({
        "path": path,
        "text": raw.clone().unwrap_or_else(|| "# Managed by xPanel MySQL service (90-xpanel-mysql.cnf).\n[mysqld]\n".to_owned()),
        "revision": sha256_hex(raw.as_deref().unwrap_or_default().as_bytes()),
        "present": raw.is_some(),
    }))
}

async fn mysql_preview(state: &AgentAppState, body: &Value) -> Result<Value> {
    mysql_unit(state).await?;
    let proposed = match body.as_object() {
        Some(o) if o.len() == 1 && o.contains_key("text") => mysql_dropin_text(&o["text"])?,
        _ => render_mysql_dropin(&mysql_settings(body)?),
    };
    let path = mysql_dropin(state.os.family);
    let current = state.executor.read_file(path).await?;
    let (diff, changed) = diff_lines(current.as_deref(), &proposed);
    Ok(json!({
        "path": path,
        "currentRevision": sha256_hex(current.as_deref().unwrap_or_default().as_bytes()),
        "currentText": current,
        "proposedText": proposed,
        "diff": diff,
        "changed": changed,
    }))
}

async fn mysql_save_config(state: &AgentAppState, body: &Value) -> Result<Value> {
    let o = exact(body, &["text", "expectedRevision"])?;
    let candidate = mysql_dropin_text(&o["text"])?;
    let path = mysql_dropin(state.os.family);
    let current = state.executor.read_file(path).await?;
    if o["expectedRevision"].as_str()
        != Some(sha256_hex(current.as_deref().unwrap_or_default().as_bytes()).as_str())
    {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            "the file changed since it was read",
        ));
    }
    mysql_apply(state, &candidate, None, "mysql_config").await?;
    Ok(json!({ "saved": true, "path": path, "revision": sha256_hex(candidate.as_bytes()) }))
}

async fn mysql_save_settings(state: &AgentAppState, body: &Value) -> Result<Value> {
    let settings = mysql_settings(body)?;
    let candidate = render_mysql_dropin(&settings);
    mysql_apply(state, &candidate, Some(&settings), "mysql_settings").await?;
    Ok(
        json!({ "saved": true, "restarted": true, "path": mysql_dropin(state.os.family), "revision": sha256_hex(candidate.as_bytes()) }),
    )
}

// ---- PostgreSQL ----------------------------------------------------------------------------

fn pg_size(value: &Value) -> Result<String> {
    value
        .as_str()
        .filter(|v| {
            let digits = v.trim_end_matches(char::is_alphabetic);
            ["kB", "MB", "GB"].contains(&&v[digits.len()..])
                && (1..=7).contains(&digits.len())
                && !digits.starts_with('0')
                && digits.bytes().all(|b| b.is_ascii_digit())
        })
        .map(str::to_owned)
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "use a size such as 128MB"))
}

/// `ALTER SYSTEM` statements for the settings form; `current_port` is the port the panel's own
/// client uses, which a save keeps.
pub fn pg_statements(body: &Value, current_port: &str) -> Result<Vec<String>> {
    let mut keys: Vec<&str> = PG_SETTINGS.iter().map(|(k, _)| *k).collect();
    keys.push("port");
    let o = exact(body, &keys)?;
    if port(&o["port"])?.to_string() != current_port {
        return Err(xpanel_err_detail(
            ErrorCode::Validation,
            format!(
                "the PostgreSQL port stays {current_port}: xPanel and the accounts reach the server on it"
            ),
            &[("reason", json!("postgresql_port_fixed"))],
        ));
    }
    PG_SETTINGS
        .iter()
        .map(|(key, name)| {
            let value = match *key {
                "maxConnections" => bounded(&o[*key], 5, 10_000, "maxConnections")?.to_string(),
                "logMinDurationMs" => {
                    bounded(&o[*key], -1, 3_600_000, "logMinDurationMs")?.to_string()
                }
                _ => format!("'{}'", pg_size(&o[*key])?),
            };
            Ok(format!("ALTER SYSTEM SET {name} = {value};"))
        })
        .collect()
}

async fn pg_scalar(state: &AgentAppState, sql: &str) -> Option<String> {
    crate::postgres::psql(&state.executor, sql)
        .await
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

async fn pg_answers(state: &AgentAppState) -> bool {
    for _ in 0..40 {
        if pg_scalar(state, "SELECT 1;").await.as_deref() == Some("1") {
            return true;
        }
        state.executor.pause().await;
    }
    false
}

async fn pg_restart_needed(state: &AgentAppState) -> bool {
    pg_scalar(
        state,
        "SELECT count(*) FROM pg_settings WHERE pending_restart;",
    )
    .await
    .is_some_and(|n| n != "0")
}

async fn pg_save_settings(state: &AgentAppState, body: &Value) -> Result<Value> {
    let unit = crate::host_databases::systemd_unit_state(state, &["postgresql.service"])
        .await
        .map(|(u, _, _)| u)
        .ok_or_else(|| {
            precondition(
                "PostgreSQL is not installed on this server",
                "postgresql_not_installed",
            )
        })?;
    let (Some(data), Some(current_port)) = (
        pg_scalar(state, "SHOW data_directory;").await,
        pg_scalar(state, "SHOW port;").await,
    ) else {
        return Err(precondition(
            "PostgreSQL must be running for this",
            "postgresql_not_running",
        ));
    };
    let statements = pg_statements(body, &current_port)?;
    let auto = format!("{}/postgresql.auto.conf", data.trim_end_matches('/'));
    let previous = state.executor.read_file(&auto).await?;
    let owner = ServiceHost::stat(state.executor.as_ref(), &auto).ok_or_else(|| {
        precondition(
            "postgresql.auto.conf could not be read; nothing was changed",
            "postgresql_config_unread",
        )
    })?;
    // ALTER SYSTEM writes postgresql.auto.conf, PostgreSQL's own managed settings file; the
    // candidate is what it wrote, and a refusal puts the previous file back.
    let wrote = crate::postgres::psql(&state.executor, &statements.join("\n")).await;
    let candidate = state.executor.read_file(&auto).await;
    if wrote.is_err() || candidate.is_err() {
        let _ = state
            .executor
            .write(&auto, previous.as_deref(), owner)
            .await;
    }
    if let Err(e) = wrote {
        return Err(xpanel_err_detail(
            ErrorCode::Validation,
            format!("PostgreSQL refused the settings: {}", e.message),
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("postgresql_settings_rejected")),
            ],
        ));
    }
    let candidate = candidate?.unwrap_or_default();
    // ALTER SYSTEM was the check; the previous file goes back so the one rollback path below
    // starts from it. Values of postmaster context need a restart, the others a reload.
    state
        .executor
        .write(&auto, previous.as_deref(), owner)
        .await?;
    let line = |text: &str, name: &str| {
        text.lines()
            .find(|l| l.starts_with(&format!("{name} = ")))
            .map(str::to_owned)
    };
    let restarted = ["max_connections", "shared_buffers"]
        .iter()
        .any(|n| line(&candidate, n) != line(previous.as_deref().unwrap_or_default(), n));
    let activate = vec![systemctl(
        if restarted { "restart" } else { "reload" },
        &unit,
    )];
    apply_with_rollback(
        state.executor.as_ref(),
        Change {
            path: &auto,
            candidate: &candidate,
            owner,
            check: None,
            activate,
            reason: "postgresql_settings",
        },
        async { pg_answers(state).await && !pg_restart_needed(state).await },
        pg_answers(state),
    )
    .await?;
    Ok(json!({ "saved": true, "restarted": restarted }))
}

/// PostgreSQL majors the product names to ask the repositories about.
const PG_MAJORS: &[u32] = &[13, 14, 15, 16, 17, 18];

/// dnf(8) `module list postgresql`: the stream numbers.
pub fn parse_dnf_streams(stdout: &str) -> Vec<u32> {
    let mut found: Vec<u32> = stdout
        .lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            (w.next() == Some("postgresql")).then(|| w.next()?.parse().ok())?
        })
        .collect();
    found.sort_unstable();
    found.dedup();
    found
}

/// `GET services/postgresql/versions`: the newer majors the repositories offer.
pub async fn postgresql_versions(state: &AgentAppState) -> Result<Value> {
    let current = pg_scalar(state, "SHOW server_version_num;")
        .await
        .and_then(|v| v.parse::<u32>().ok())
        .map(|v| v / 10000)
        .ok_or_else(|| {
            precondition(
                "PostgreSQL must be running for this",
                "postgresql_not_running",
            )
        })?;
    let rhel = state.os.family == OsFamily::Rhel;
    let names: Vec<String> = PG_MAJORS
        .iter()
        .map(|m| format!("postgresql-{m}"))
        .collect();
    let argv: Vec<String> = if rhel {
        argv(&["/usr/bin/dnf", "-q", "module", "list", "postgresql"])
    } else {
        let mut a = argv(&["/usr/bin/apt-cache", "policy"]);
        a.extend(names.iter().cloned());
        a
    };
    let out = state.executor.run_command(&argv).await?;
    let offered: Vec<u32> = match (out.ok, rhel) {
        (false, _) => Vec::new(),
        (true, true) => parse_dnf_streams(&out.stdout),
        (true, false) => PG_MAJORS
            .iter()
            .zip(&names)
            .filter(|(_, n)| !crate::db_redis::parse_apt_versions(&out.stdout, n).is_empty())
            .map(|(m, _)| *m)
            .collect(),
    };
    Ok(json!({
        "engine": "postgresql",
        "current": current.to_string(),
        "available": offered
            .into_iter()
            .filter(|m| *m > current)
            .map(|m| m.to_string())
            .collect::<Vec<_>>(),
    }))
}

// ---- Redis / Valkey ------------------------------------------------------------------------

/// The words of one redis.conf line, with double-quoted arguments kept whole.
fn redis_words(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    for c in line.trim().chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !word.is_empty() {
                    out.push(std::mem::take(&mut word));
                }
            }
            c => word.push(c),
        }
    }
    if !word.is_empty() {
        out.push(word);
    }
    out
}

pub fn redis_password(text: &str) -> Option<String> {
    text.lines()
        .filter_map(|l| {
            let w = redis_words(l);
            (w.first().map(|k| k.to_ascii_lowercase()).as_deref() == Some("requirepass"))
                .then(|| w.get(1).cloned().filter(|p| !p.is_empty()))
        })
        .next_back()
        .flatten()
}

/// redis.conf: a later line wins, so the saved values replace every active line of their
/// keyword at the end of the file; comments and other lines stay.
pub fn set_redis_directives(text: &str, values: &[(&str, Vec<String>)]) -> String {
    let mut keep: Vec<&str> = text
        .lines()
        .filter(|l| {
            let word = redis_words(l).first().map(|w| w.to_ascii_lowercase());
            word.is_none_or(|w| w.starts_with('#') || !values.iter().any(|(k, _)| *k == w))
        })
        .collect();
    while keep.last() == Some(&"") {
        keep.pop();
    }
    let mut out: Vec<String> = keep.into_iter().map(str::to_owned).collect();
    for (key, lines) in values {
        out.extend(lines.iter().map(|l| format!("{key} {l}")));
    }
    out.join("\n") + "\n"
}

pub fn redis_candidate(text: &str, body: &Value) -> Result<String> {
    let o = exact(
        body,
        &[
            "port",
            "maxmemoryMb",
            "maxclients",
            "maxmemoryPolicy",
            "persistence",
            "remoteAccess",
        ],
    )?;
    let port = port(&o["port"])?;
    let memory = bounded(&o["maxmemoryMb"], 0, 1_048_576, "maxmemoryMb")?;
    let clients = bounded(&o["maxclients"], 1, 100_000, "maxclients")?;
    let policy = o["maxmemoryPolicy"]
        .as_str()
        .filter(|p| REDIS_POLICIES.contains(p));
    let persistence = o["persistence"]
        .as_str()
        .filter(|p| ["none", "rdb", "aof"].contains(p));
    let (Some(policy), Some(persistence), Some(remote)) =
        (policy, persistence, o["remoteAccess"].as_bool())
    else {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "the Redis settings are not accepted",
        ));
    };
    if remote && redis_password(text).is_none() {
        return Err(precondition(
            "set a password before opening Redis to remote clients",
            "redis_remote_requires_password",
        ));
    }
    let one = |v: String| vec![v];
    let candidate = set_redis_directives(
        text,
        &[
            ("port", one(port.to_string())),
            (
                "bind",
                one(if remote {
                    "0.0.0.0".into()
                } else {
                    "127.0.0.1 ::1".into()
                }),
            ),
            ("protected-mode", one("yes".into())),
            ("maxmemory", one(format!("{memory}mb"))),
            ("maxclients", one(clients.to_string())),
            ("maxmemory-policy", one(policy.into())),
            (
                "appendonly",
                one(if persistence == "aof" {
                    "yes".into()
                } else {
                    "no".into()
                }),
            ),
            (
                "save",
                if persistence == "none" {
                    one("\"\"".into())
                } else {
                    ["3600 1", "300 100", "60 10000"]
                        .map(str::to_owned)
                        .to_vec()
                },
            ),
        ],
    );
    Ok(candidate)
}

/// The configuration with only its memory limit changed.
pub(crate) fn redis_memory_candidate(text: &str, bytes: u64) -> String {
    set_redis_directives(text, &[("maxmemory", vec![bytes.to_string()])])
}

async fn redis_save_settings(state: &AgentAppState, body: &Value) -> Result<Value> {
    let path = REDIS_CONFIGS
        .iter()
        .find(|p| Path::new(p).is_file())
        .ok_or_else(|| {
            precondition(
                "Redis is not installed on this server",
                "redis_not_installed",
            )
        })?;
    let unit = crate::host_databases::systemd_unit_state(state, REDIS_UNITS)
        .await
        .map(|(u, _, _)| u)
        .ok_or_else(|| {
            precondition(
                "the Redis service could not be observed",
                "redis_service_unread",
            )
        })?;
    let text = state.executor.read_file(path).await?.ok_or_else(|| {
        precondition(
            "the Redis configuration file could not be read",
            "redis_config_unread",
        )
    })?;
    let candidate = redis_candidate(&text, body)?;
    let password = redis_password(&text);
    apply_with_rollback(
        state.executor.as_ref(),
        Change {
            path,
            candidate: &candidate,
            owner: (0, 0, 0o640),
            check: None,
            activate: vec![systemctl("restart", &unit)],
            reason: "redis_settings",
        },
        crate::db_redis::answers(
            state,
            &crate::db_redis::target(&candidate),
            password.as_deref(),
        ),
        crate::db_redis::answers(state, &crate::db_redis::target(&text), password.as_deref()),
    )
    .await?;
    Ok(json!({ "saved": true }))
}

// ---- MongoDB -------------------------------------------------------------------------------

/// mongod.conf: one scalar in a two-level block mapping, leaving every comment and other key.
pub fn set_mongod_value(text: &str, section: &str, key: &str, value: &str) -> String {
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    let header = format!("{section}:");
    let Some(head) = lines
        .iter()
        .position(|l| l.split(" #").next().unwrap_or("").trim_end() == header)
    else {
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        lines.push(header);
        lines.push(format!("  {key}: {value}"));
        return lines.join("\n") + "\n";
    };
    let mut end = head + 1;
    while end < lines.len()
        && (lines[end].is_empty()
            || lines[end].starts_with(char::is_whitespace)
            || lines[end].starts_with('#'))
    {
        end += 1;
    }
    let indent = lines[head + 1..end]
        .iter()
        .find(|l| {
            l.starts_with(char::is_whitespace) && !l.trim().is_empty() && !l.trim().starts_with('#')
        })
        .map(|l| l[..l.len() - l.trim_start().len()].to_owned())
        .unwrap_or_else(|| "  ".to_owned());
    let entry = format!("{indent}{key}: {value}");
    match lines[head + 1..end]
        .iter()
        .position(|l| l.starts_with(&format!("{indent}{key}:")))
    {
        Some(at) => lines[head + 1 + at] = entry,
        None => lines.insert(head + 1, entry),
    }
    lines.join("\n") + "\n"
}

pub fn mongod_candidate(text: &str, body: &Value) -> Result<(String, u16)> {
    let o = exact(body, &["port", "bindIp"])?;
    let port = port(&o["port"])?;
    let bind = o["bindIp"]
        .as_str()
        .map(str::trim)
        .filter(|b| {
            let parts: Vec<&str> = b.split(',').map(str::trim).collect();
            (1..=16).contains(&parts.len())
                && parts
                    .iter()
                    .all(|p| *p == "localhost" || p.parse::<IpAddr>().is_ok())
        })
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::Validation,
                "bindIp is a comma-separated list of IP addresses or localhost",
            )
        })?;
    let text = set_mongod_value(text, "net", "port", &port.to_string());
    Ok((set_mongod_value(&text, "net", "bindIp", bind), port as u16))
}

async fn tcp_answers(state: &AgentAppState, port: u16) -> bool {
    for _ in 0..40 {
        let connect = tokio::net::TcpStream::connect(("127.0.0.1", port));
        if tokio::time::timeout(Duration::from_secs(2), connect)
            .await
            .is_ok_and(|c| c.is_ok())
        {
            return true;
        }
        state.executor.pause().await;
    }
    false
}

async fn mongodb_save_settings(state: &AgentAppState, body: &Value) -> Result<Value> {
    let unit = crate::host_databases::systemd_unit_state(state, &["mongod.service"])
        .await
        .map(|(u, _, _)| u)
        .ok_or_else(|| {
            precondition(
                "MongoDB is not installed on this server",
                "mongodb_not_installed",
            )
        })?;
    let text = state
        .executor
        .read_file(MONGOD_CONF)
        .await?
        .ok_or_else(|| {
            precondition(
                "the MongoDB configuration file could not be read",
                "mongodb_config_unread",
            )
        })?;
    let (candidate, new_port) = mongod_candidate(&text, body)?;
    let old_port = crate::host_databases::config_value(&text, Some("net"), "port")
        .and_then(|p| p.parse().ok())
        .unwrap_or(27017);
    apply_with_rollback(
        state.executor.as_ref(),
        Change {
            path: MONGOD_CONF,
            candidate: &candidate,
            owner: (0, 0, 0o644),
            check: None,
            activate: vec![systemctl("restart", &unit)],
            reason: "mongodb_settings",
        },
        tcp_answers(state, new_port),
        tcp_answers(state, old_port),
    )
    .await?;
    Ok(json!({ "saved": true }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Fake {
        files: Mutex<BTreeMap<String, String>>,
        calls: Mutex<Vec<String>>,
        refuse: Vec<String>,
    }

    impl ServiceHost for Fake {
        async fn run(&self, argv: Vec<String>) -> CommandResult {
            let cmd = argv.join(" ");
            self.calls.lock().unwrap().push(cmd.clone());
            let ok = !self.refuse.contains(&cmd);
            CommandResult {
                ok,
                code: i32::from(!ok),
                stdout: String::new(),
                stderr: if ok {
                    String::new()
                } else {
                    "unknown variable 'bogus'".into()
                },
            }
        }
        async fn read(&self, path: &str) -> Option<String> {
            self.files.lock().unwrap().get(path).cloned()
        }
        fn stat(&self, path: &str) -> Option<(u32, u32, u32)> {
            self.files
                .lock()
                .unwrap()
                .contains_key(path)
                .then_some((0, 0, 0o644))
        }
        async fn write(&self, path: &str, content: Option<&str>, _: (u32, u32, u32)) -> Result<()> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("write {path} {}", content.is_some()));
            let mut files = self.files.lock().unwrap();
            match content {
                Some(c) => files.insert(path.to_owned(), c.to_owned()),
                None => files.remove(path),
            };
            Ok(())
        }
        async fn pause(&self) {}
    }

    fn change<'a>(candidate: &'a str) -> Change<'a> {
        Change {
            path: MYSQL_DROPIN_DEBIAN,
            candidate,
            owner: (0, 0, 0o644),
            check: Some(argv(&["/usr/sbin/mariadbd", "--verbose", "--help"])),
            activate: vec![systemctl("restart", "mariadb.service")],
            reason: "mysql_settings",
        }
    }

    #[test]
    fn mysql_settings_render_a_bounded_dropin() {
        let s = mysql_settings(
            &json!({ "port": 3307, "bindAddress": "127.0.0.1", "skipNetworking": false }),
        )
        .unwrap();
        assert_eq!(
            render_mysql_dropin(&s),
            "# Managed by xPanel MySQL service (90-xpanel-mysql.cnf).\n[mysqld]\nport = 3307\nbind_address = 127.0.0.1\nskip_networking = 0\n"
        );
        assert!(
            mysql_settings(
                &json!({ "port": 80, "bindAddress": "127.0.0.1", "skipNetworking": false })
            )
            .is_err()
        );
        assert!(
            mysql_settings(
                &json!({ "port": 3307, "bindAddress": "evil;", "skipNetworking": false })
            )
            .is_err()
        );
        // Tuning owns max_connections: the service settings refuse it.
        assert!(mysql_settings(&json!({ "port": 3307, "bindAddress": "127.0.0.1", "maxConnections": 200, "skipNetworking": false })).is_err());
        assert!(mysql_dropin_text(&json!("[mysqld]\ninit_file = /tmp/x.sql\n")).is_err());
        assert!(mysql_dropin_text(&json!("[client]\npassword = x\n")).is_err());
        assert_eq!(
            mysql_dropin_text(&json!("[mysqld]\nmax_connections = 50")).unwrap(),
            "[mysqld]\nmax_connections = 50\n"
        );
        assert_eq!(
            diff_lines(Some("a\nb\n"), "a\nc\n")
                .0
                .lines()
                .skip(2)
                .collect::<Vec<_>>(),
            ["- b", "+ c"]
        );
    }

    #[tokio::test]
    async fn an_accepted_change_writes_checks_restarts_and_verifies() {
        let fake = Fake::default();
        apply_with_rollback(
            &fake,
            change("[mysqld]\nport = 3307\n"),
            async { true },
            async { true },
        )
        .await
        .unwrap();
        assert_eq!(
            fake.calls.lock().unwrap().clone(),
            [
                format!("write {MYSQL_DROPIN_DEBIAN} true"),
                "/usr/sbin/mariadbd --verbose --help".to_owned(),
                "/usr/bin/systemctl restart -- mariadb.service".to_owned(),
            ]
        );
        assert_eq!(
            fake.files.lock().unwrap()[MYSQL_DROPIN_DEBIAN],
            "[mysqld]\nport = 3307\n"
        );
    }

    #[tokio::test]
    async fn a_failed_config_test_restores_the_previous_file_and_restarts_it() {
        let fake = Fake {
            refuse: vec!["/usr/sbin/mariadbd --verbose --help".into()],
            ..Fake::default()
        };
        fake.files
            .lock()
            .unwrap()
            .insert(MYSQL_DROPIN_DEBIAN.into(), "[mysqld]\nport = 3306\n".into());
        let err = apply_with_rollback(
            &fake,
            change("[mysqld]\nbogus = 1\n"),
            async { true },
            async { true },
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::ConfigTestFailed);
        assert_eq!(err.message, "unknown variable 'bogus'");
        assert_eq!(err.detail["restored"], json!(true));
        assert_eq!(err.detail["stateChanged"], json!(false));
        assert_eq!(
            fake.files.lock().unwrap()[MYSQL_DROPIN_DEBIAN],
            "[mysqld]\nport = 3306\n"
        );
        let calls = fake.calls.lock().unwrap().clone();
        assert_eq!(
            calls.last().unwrap(),
            "/usr/bin/systemctl restart -- mariadb.service"
        );
        // The refused file never reached a restart.
        assert_eq!(calls.iter().filter(|c| c.contains("restart")).count(), 1);
    }

    #[tokio::test]
    async fn an_unverified_change_without_a_previous_file_removes_it_and_reports_restore_failure() {
        let fake = Fake::default();
        let err = apply_with_rollback(&fake, change("[mysqld]\n"), async { false }, async {
            false
        })
        .await
        .unwrap_err();
        assert!(!fake.files.lock().unwrap().contains_key(MYSQL_DROPIN_DEBIAN));
        assert_eq!(err.detail["restored"], json!(false));
        assert_eq!(err.detail["verificationRequired"], json!(true));
        assert_eq!(err.detail["reason"], json!("mysql_settings_restore_failed"));
    }

    #[test]
    fn a_memory_limit_replaces_only_its_own_line() {
        let conf = "port 6379\n# maxmemory <bytes>\nMaxMemory 1gb\nrequirepass Very-Secret-1\n";
        assert_eq!(
            redis_memory_candidate(conf, 67_108_864),
            "port 6379\n# maxmemory <bytes>\nrequirepass Very-Secret-1\nmaxmemory 67108864\n"
        );
    }

    #[test]
    fn the_editor_never_holds_a_secret_and_a_save_puts_it_back() {
        let conf = "port 6379\nrequirepass Very-Secret-1\n  MasterAuth other\nmaxmemory 1gb";
        let shown = hide_secrets("redis", conf);
        assert_eq!(
            shown,
            "port 6379\nrequirepass <hidden by xPanel>\n  MasterAuth <hidden by xPanel>\nmaxmemory 1gb"
        );
        assert!(!shown.contains("Very-Secret-1"));
        assert_eq!(file_revision("redis", conf), sha256_hex(shown.as_bytes()));
        let edited = shown.replace("maxmemory 1gb", "maxmemory 2gb");
        assert_eq!(
            restore_secrets("redis", &edited, conf).unwrap(),
            conf.replace("maxmemory 1gb", "maxmemory 2gb")
        );
        // A changed or removed secret line is refused: the password form owns it.
        let typed = shown.replace("requirepass <hidden by xPanel>", "requirepass guess");
        let err = restore_secrets("redis", &typed, conf).unwrap_err();
        assert_eq!(err.detail["reason"], json!("secret_line_changed"));
        let dropped = shown.replace("requirepass <hidden by xPanel>\n", "");
        assert!(restore_secrets("redis", &dropped, conf).is_err());
        assert_eq!(
            hide_secrets("mongodb", "security:\n  keyFilePassword: x\n"),
            "security:\n  keyFilePassword: <hidden by xPanel>\n"
        );
        assert_eq!(
            hide_secrets("postgresql", "primary_conninfo = 'password=x'\nport = 5432"),
            "primary_conninfo <hidden by xPanel>\nport = 5432"
        );
    }

    #[test]
    fn postgresql_files_are_reviewed_and_tested_by_the_daemon() {
        assert!(pg_file_path_ok("/etc/postgresql/16/main/pg_hba.conf"));
        assert!(pg_file_path_ok("/var/lib/pgsql/data/postgresql.conf"));
        assert!(!pg_file_path_ok("/etc/postgresql/16/other/pg_hba.conf"));
        assert!(!pg_file_path_ok(
            "/etc/postgresql/../shadow/main/pg_hba.conf"
        ));
        assert!(!pg_file_path_ok("/tmp/pg_hba.conf"));
        assert!(hba_keeps_admin_rule(
            "local   all   postgres   peer\nhost all all 0.0.0.0/0 scram-sha-256\n"
        ));
        assert!(hba_keeps_admin_rule("local all all trust\n"));
        assert!(!hba_keeps_admin_rule(
            "# local all postgres peer\nlocal all postgres md5\n"
        ));
        assert_eq!(
            pg_check_argv(
                "config",
                "/usr/lib/postgresql/16/bin/postgres",
                "/var/lib/postgresql/16/main",
                "/etc/postgresql/16/main/postgresql.conf"
            ),
            [
                "/usr/sbin/runuser",
                "-u",
                "postgres",
                "--",
                "/usr/lib/postgresql/16/bin/postgres",
                "-D",
                "/var/lib/postgresql/16/main",
                "-c",
                "config_file=/etc/postgresql/16/main/postgresql.conf",
                "-C",
                "port"
            ]
        );
        let hba = pg_check_argv("hba", "", "", "");
        assert_eq!(hba[4], "/usr/bin/psql");
        assert!(hba.last().unwrap().contains("pg_hba_file_rules"));
        assert_eq!(
            pg_binary(OsFamily::Debian, "160004").as_deref(),
            Some("/usr/lib/postgresql/16/bin/postgres")
        );
        assert_eq!(
            pg_binary(OsFamily::Rhel, "150010").as_deref(),
            Some("/usr/bin/postgres")
        );
        assert_eq!(
            parse_dnf_streams(
                "Name Stream Profiles Summary\npostgresql 15 client, server\npostgresql 16 client\n"
            ),
            [15, 16]
        );
    }

    #[tokio::test]
    async fn a_refused_hba_file_is_put_back_and_reloaded() {
        let path = "/etc/postgresql/16/main/pg_hba.conf";
        let check = pg_check_argv("hba", "", "", path);
        let fake = Fake {
            refuse: vec![check.join(" ")],
            ..Fake::default()
        };
        fake.files
            .lock()
            .unwrap()
            .insert(path.into(), "local all postgres peer\n".into());
        let err = apply_with_rollback(
            &fake,
            Change {
                path,
                candidate: "local all postgres peer\nhost all all bogus\n",
                owner: (0, 0, 0o640),
                check: Some(check),
                activate: vec![systemctl("reload", "postgresql.service")],
                reason: "postgresql_hba",
            },
            async { true },
            async { true },
        )
        .await
        .unwrap_err();
        assert_eq!(err.detail["reason"], json!("postgresql_hba_rejected"));
        assert_eq!(
            fake.files.lock().unwrap()[path],
            "local all postgres peer\n"
        );
        let calls = fake.calls.lock().unwrap().clone();
        assert_eq!(
            calls.last().unwrap(),
            "/usr/bin/systemctl reload -- postgresql.service"
        );
    }

    #[test]
    fn postgresql_settings_keep_the_port_and_quote_sizes() {
        let body = json!({ "port": 5432, "maxConnections": 100, "sharedBuffers": "128MB", "workMem": "4MB", "maintenanceWorkMem": "64MB", "effectiveCacheSize": "4GB", "logMinDurationMs": -1 });
        let sql = pg_statements(&body, "5432").unwrap();
        assert_eq!(sql[0], "ALTER SYSTEM SET max_connections = 100;");
        assert_eq!(sql[1], "ALTER SYSTEM SET shared_buffers = '128MB';");
        assert_eq!(sql[5], "ALTER SYSTEM SET log_min_duration_statement = -1;");
        assert!(pg_statements(&body, "5433").is_err());
        let mut bad = body.clone();
        bad["workMem"] = json!("4MB'; DROP");
        assert!(pg_statements(&bad, "5432").is_err());
    }

    #[test]
    fn redis_settings_replace_their_directives_at_the_end() {
        let conf = "# comment\nport 6379\nbind 127.0.0.1\nsave 900 1\nrequirepass \"s3cret pass\"\ndaemonize no\n";
        assert_eq!(redis_password(conf).as_deref(), Some("s3cret pass"));
        let body = json!({ "port": 6380, "maxmemoryMb": 256, "maxclients": 1000, "maxmemoryPolicy": "allkeys-lru", "persistence": "none", "remoteAccess": false });
        let out = redis_candidate(conf, &body).unwrap();
        assert_eq!(
            out,
            "# comment\nrequirepass \"s3cret pass\"\ndaemonize no\nport 6380\nbind 127.0.0.1 ::1\nprotected-mode yes\nmaxmemory 256mb\nmaxclients 1000\nmaxmemory-policy allkeys-lru\nappendonly no\nsave \"\"\n"
        );
        let open = json!({ "port": 6380, "maxmemoryMb": 0, "maxclients": 10, "maxmemoryPolicy": "noeviction", "persistence": "rdb", "remoteAccess": true });
        assert!(redis_candidate("port 6379\n", &open).is_err());
    }

    #[test]
    fn mongod_settings_edit_the_net_block_only() {
        let conf = "storage:\n  dbPath: /var/lib/mongodb\n# network interfaces\nnet:\n  port: 27017\n  bindIp: 127.0.0.1\n\nprocessManagement:\n  timeZoneInfo: /usr/share/zoneinfo\n";
        let (out, port) =
            mongod_candidate(conf, &json!({ "port": 27018, "bindIp": "127.0.0.1, ::1" })).unwrap();
        assert_eq!(port, 27018);
        assert_eq!(
            out,
            conf.replace("port: 27017", "port: 27018")
                .replace("bindIp: 127.0.0.1\n", "bindIp: 127.0.0.1, ::1\n")
        );
        assert!(
            mongod_candidate(conf, &json!({ "port": 27018, "bindIp": "0.0.0.0; rm" })).is_err()
        );
        assert_eq!(
            set_mongod_value("storage:\n  dbPath: /x\n", "net", "port", "1"),
            "storage:\n  dbPath: /x\nnet:\n  port: 1\n"
        );
    }
}
