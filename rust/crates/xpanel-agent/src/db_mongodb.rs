//! MongoDB access control, databases and users over the wire protocol (`mongo_wire`), and
//! backups: `mongodump` archives in a root-only directory, their restore with
//! `mongorestore --drop`, and the upload of an archive made elsewhere. A dump can outlast a
//! request, so dumps and restores run as host jobs. Turning access control on creates xPanel's
//! administrator; its password lives only in two root-only files, the agent's own and the YAML
//! the tools read through `--config`, so it never reaches argv.

use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

use serde_json::{Value, json};
use time::OffsetDateTime;
use xpanel_core::{ErrorCode, Result, StoredMessage, XpanelError};

use crate::account_runtime::is_login_name;
use crate::db_redis::{backup_dir_argv, list_backups, remove_argv, stamp};
use crate::db_services::{
    Change, apply_with_rollback, exact, precondition, set_mongod_value, systemctl,
};
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::HostAction;
use crate::host_jobs::{JobPlan, JobStep};
use crate::mongo_wire::{Bson, Client, Credential, Doc, MongoError};
use crate::routes::AgentAppState;

pub const BACKUP_DIR: &str = "/var/backups/xpanel/mongodb";
pub const ADMIN_FILE: &str = "/etc/xpanel/mongodb-admin.json";
/// mongodump(1) `--config`: a YAML file whose `password` keeps the secret out of argv.
pub const TOOLS_CONFIG: &str = "/etc/xpanel/mongodb-tools.yaml";
pub const ADMIN_USER: &str = "xpanel-admin";
pub const MONGODUMP: &str = "/usr/bin/mongodump";
pub const MONGORESTORE: &str = "/usr/bin/mongorestore";
/// Where the API keeps a finished upload, relative to the state root.
pub const UPLOAD_DIR: &str = "server/transfers/mongodb";
const CONFIG_PATH: &str = "/etc/mongod.conf";
const RESERVED: &[&str] = &["admin", "local", "config"];
/// mongodump `--archive` starts with this magic number, little endian (archive/prelude.go).
const ARCHIVE_MAGIC: [u8; 4] = [0x6d, 0xe2, 0x99, 0x81];

pub fn backup_name_ok(name: &str) -> bool {
    name.strip_suffix(".archive.gz").is_some_and(|stem| {
        (1..=121).contains(&stem.len())
            && stem.as_bytes()[0].is_ascii_alphanumeric()
            && stem
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            && !stem.contains("..")
    })
}

pub fn database_ok(name: &str) -> bool {
    (1..=63).contains(&name.len())
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        && !RESERVED.contains(&name)
}

/// How the tools reach the server: the port, and the administrator when access control is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    pub port: u16,
    pub authenticated: bool,
}

impl Connection {
    fn args(&self) -> Vec<String> {
        let mut out = vec![
            "--host=127.0.0.1".to_owned(),
            format!("--port={}", self.port),
        ];
        if self.authenticated {
            out.extend([
                format!("--config={TOOLS_CONFIG}"),
                format!("--username={ADMIN_USER}"),
                "--authenticationDatabase=admin".to_owned(),
            ]);
        }
        out
    }
}

pub fn dump_argv(conn: &Connection, name: &str, database: Option<&str>) -> Vec<String> {
    let mut out = vec![MONGODUMP.to_owned()];
    out.extend(conn.args());
    out.push(format!("--archive={BACKUP_DIR}/{name}"));
    out.push("--gzip".to_owned());
    if let Some(db) = database {
        out.push(format!("--db={db}"));
    }
    out
}

pub fn restore_argv(conn: &Connection, name: &str) -> Vec<String> {
    let mut out = vec![MONGORESTORE.to_owned()];
    out.extend(conn.args());
    out.extend([
        format!("--archive={BACKUP_DIR}/{name}"),
        "--gzip".to_owned(),
        "--drop".to_owned(),
    ]);
    out
}

/// A root-owned, root-only regular file.
fn root_only(path: &str) -> bool {
    std::fs::symlink_metadata(path)
        .is_ok_and(|m| m.is_file() && m.uid() == 0 && m.mode() & 0o077 == 0)
}

/// The password of the administrator xPanel created, when both root-only files are in place.
fn admin_password() -> Option<String> {
    if !(root_only(ADMIN_FILE) && root_only(TOOLS_CONFIG)) {
        return None;
    }
    let v: Value = serde_json::from_str(&std::fs::read_to_string(ADMIN_FILE).ok()?).ok()?;
    if v["user"] != ADMIN_USER {
        return None;
    }
    v["password"].as_str().map(str::to_owned)
}

pub fn admin_present() -> bool {
    admin_password().is_some()
}

// ---- access control, databases and users ---------------------------------------------------

const UNAUTHORIZED: i32 = 13;
const USER_NOT_FOUND: i32 = 11;
const USER_EXISTS: i32 = 51003;
const PASSWORD_SYMBOLS: &str = "!#$%&()*+,./:;<=>?@[]^_{}~-";

pub fn user_ok(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Printable ASCII without spaces, quotes or backslashes: SASLprep keeps it as is.
pub fn password_ok(password: &str) -> bool {
    (12..=128).contains(&password.len())
        && password
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || PASSWORD_SYMBOLS.contains(c))
}

fn port_of(text: &str) -> u16 {
    crate::host_databases::config_value(text, Some("net"), "port")
        .and_then(|p| p.parse().ok())
        .unwrap_or(27017)
}

fn nonce() -> Result<String> {
    Ok(crate::crypto_util::base64_encode(
        &crate::phpmyadmin::random_bytes()?[..24],
    ))
}

fn admin(password: &str) -> Credential<'_> {
    Credential {
        user: ADMIN_USER,
        password,
        source: "admin",
    }
}

fn unverified(message: &str, reason: &str) -> XpanelError {
    xpanel_err_detail(
        ErrorCode::ServiceUnavailable,
        message,
        &[
            ("stateChanged", json!(true)),
            ("verificationRequired", json!(true)),
            ("reason", json!(reason)),
        ],
    )
}

fn refused(e: MongoError) -> XpanelError {
    match e.code() {
        Some(UNAUTHORIZED) => precondition(
            "MongoDB access control is on and xPanel holds no administrator",
            "mongodb_admin_missing",
        ),
        Some(USER_NOT_FOUND) => xpanel_err_detail(
            ErrorCode::NotFound,
            "this MongoDB user does not exist",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("mongodb_user_missing")),
            ],
        ),
        Some(_) => precondition("MongoDB refused the command", "mongodb_command_refused"),
        None => unverified("MongoDB stopped answering", "mongodb_unreachable"),
    }
}

/// Signs in as the saved administrator, or anonymously when xPanel holds none.
pub async fn open(port: u16, admin_password: Option<&str>) -> Result<Client> {
    let credential = admin_password.map(admin);
    Client::connect(port, credential.as_ref(), &nonce()?)
        .await
        .map_err(|e| match e {
            MongoError::Refused { .. } => precondition(
                "MongoDB refused the saved administrator",
                "mongodb_admin_refused",
            ),
            MongoError::Unreachable => {
                precondition("MongoDB must be running for this", "mongodb_not_running")
            }
        })
}

fn roles(role: &str, db: &str) -> Bson {
    vec![Bson::Doc(Doc::new().with("role", role).with("db", db))].into()
}

async fn database_names(c: &mut Client) -> Result<Vec<String>> {
    let reply = c
        .command(
            "admin",
            Doc::new().with("listDatabases", 1).with("nameOnly", true),
        )
        .await
        .map_err(refused)?;
    Ok(reply
        .array("databases")
        .iter()
        .filter_map(|d| d.as_doc()?.str("name").map(str::to_owned))
        .collect())
}

async fn user_count(c: &mut Client, db: &str, user: Option<&str>) -> Result<usize> {
    let which = user.map_or(Bson::Int32(1), Bson::from);
    let reply = c
        .command(db, Doc::new().with("usersInfo", which))
        .await
        .map_err(refused)?;
    Ok(reply.array("users").len())
}

/// Creates xPanel's administrator through the localhost exception (or updates it while the
/// exception still allows it) and returns its password.
pub async fn create_admin(c: &mut Client) -> Result<String> {
    let password = crate::crypto_util::base64url_encode(&crate::phpmyadmin::random_bytes()?[..32]);
    let user = |verb: &str| {
        Doc::new()
            .with(verb, ADMIN_USER)
            .with("pwd", password.as_str())
            .with("roles", roles("root", "admin"))
    };
    let made = match c.command("admin", user("createUser")).await {
        Err(e) if e.code() == Some(USER_EXISTS) => c.command("admin", user("updateUser")).await,
        other => other,
    };
    made.map_err(|e| match e.code() {
        Some(_) => precondition(
            "MongoDB access control is already on; xPanel cannot create its administrator",
            "mongodb_admin_missing",
        ),
        None => refused(e),
    })?;
    Ok(password)
}

pub fn tools_yaml(password: &str) -> String {
    format!(
        "# Managed by xPanel. Read by mongodump and mongorestore through --config.\npassword: \"{password}\"\n"
    )
}

const MONGOD_UNIT: &str = "mongod.service";
const MONGOD: &str = "/usr/bin/mongod";
/// The administrator is created on a one-off mongod whose only listener is this socket; its folder
/// belongs to mongod's user with mode 0700, so no account can reach it.
const BOOTSTRAP_DIR: &str = "/run/xpanel-mongodb";
pub const BOOTSTRAP_SOCKET: &str = "/run/xpanel-mongodb/bootstrap.sock";
const BOOTSTRAP_UNIT: &str = "xpanel-mongodb-bootstrap.service";

/// The one-off mongod: mongod.service's configuration and user, authorization enforced, and the
/// socket as its only `bindIp`, so no TCP port is opened. The command line overrides the file.
pub fn bootstrap_argv(user: &str, group: &str) -> Vec<String> {
    [
        "/usr/bin/systemd-run",
        "--quiet",
        "--collect",
        &format!("--unit={BOOTSTRAP_UNIT}"),
        &format!("--uid={user}"),
        &format!("--gid={group}"),
        "--",
        MONGOD,
        &format!("--config={CONFIG_PATH}"),
        "--auth",
        &format!("--bind_ip={BOOTSTRAP_SOCKET}"),
        // The default /tmp/mongodb-<port>.sock would be a second way in; the bound socket suffices.
        "--nounixsocket",
        "--filePermissions=0700",
        // mongod.service's runtime folder for its PID file is gone while the unit is stopped.
        &format!("--pidfilepath={BOOTSTRAP_DIR}/mongod.pid"),
    ]
    .map(str::to_owned)
    .to_vec()
}

/// One property of `systemctl show --property=...`.
fn show_value<'a>(show: &'a str, key: &str) -> Option<&'a str> {
    show.lines()
        .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
}

/// `(ActiveState, MainPID)` of `systemctl show --property=ActiveState --property=MainPID`.
fn unit_main_pid(show: &str) -> Option<(&str, u32)> {
    Some((
        show_value(show, "ActiveState")?,
        show_value(show, "MainPID")?.parse().ok()?,
    ))
}

/// The inodes of every TCP LISTEN socket in `/proc/net/tcp{,6}`, on any address and port.
fn tcp_listen_inodes(tables: &[&str]) -> std::collections::BTreeSet<u64> {
    tables
        .iter()
        .flat_map(|t| t.lines().skip(1))
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            (f.get(3) == Some(&"0A")).then_some(())?;
            f.get(9)?.parse().ok()
        })
        .collect()
}

async fn unit_show(state: &AgentAppState, unit: &str, properties: &[&str]) -> Result<String> {
    let mut argv = vec!["/usr/bin/systemctl".to_owned(), "show".to_owned()];
    argv.extend(properties.iter().map(|p| format!("--property={p}")));
    argv.extend(["--".to_owned(), unit.to_owned()]);
    Ok(state.executor.run_command(&argv).await?.stdout)
}

fn bootstrap_refused(message: &str, reason: &str) -> XpanelError {
    precondition(
        &format!("{message}, so no MongoDB administrator was created"),
        reason,
    )
}

/// The one-off mongod is up, answers on its socket and holds no TCP listener.
async fn bootstrap_client(state: &AgentAppState) -> Result<Client> {
    use crate::db_services::ServiceHost;
    let mut client = None;
    for _ in 0..80 {
        match Client::connect_socket(BOOTSTRAP_SOCKET, None, &nonce()?).await {
            Ok(c) => {
                client = Some(c);
                break;
            }
            Err(_) => state.executor.pause().await,
        }
    }
    let client = client.ok_or_else(|| {
        bootstrap_refused(
            "the bootstrap mongod did not answer",
            "mongodb_bootstrap_failed",
        )
    })?;
    let show = unit_show(state, BOOTSTRAP_UNIT, &["ActiveState", "MainPID"]).await?;
    let Some(("active", pid)) = unit_main_pid(&show).filter(|(_, p)| *p > 0) else {
        return Err(bootstrap_refused(
            "the bootstrap mongod is not running",
            "mongodb_bootstrap_failed",
        ));
    };
    let sockets: std::collections::BTreeSet<u64> = std::fs::read_dir(format!("/proc/{pid}/fd"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|fd| {
            let link = std::fs::read_link(fd.path()).ok()?;
            link.to_str()?
                .strip_prefix("socket:[")?
                .strip_suffix(']')?
                .parse()
                .ok()
        })
        .collect();
    let tables: Vec<String> = ["/proc/net/tcp", "/proc/net/tcp6"]
        .iter()
        .map(|t| std::fs::read_to_string(t).unwrap_or_default())
        .collect();
    let listening = tcp_listen_inodes(&tables.iter().map(String::as_str).collect::<Vec<_>>());
    if !sockets.is_disjoint(&listening) {
        return Err(bootstrap_refused(
            "the bootstrap mongod opened a TCP port",
            "mongodb_bootstrap_tcp",
        ));
    }
    Ok(client)
}

/// Creates the administrator so that mongod never listens without authorization: mongod.service
/// stops, and a one-off mongod with authorization on listens only on `BOOTSTRAP_SOCKET`, where
/// the localhost exception lets root create the first user. On a failure mongod.service starts
/// again as it was.
async fn bootstrap_admin(state: &AgentAppState) -> Result<String> {
    let show = unit_show(state, MONGOD_UNIT, &["User", "Group"]).await?;
    let service_user = |key| show_value(&show, key).filter(|n| *n != "root" && is_login_name(n));
    let (Some(user), Some(group)) = (service_user("User"), service_user("Group")) else {
        return Err(bootstrap_refused(
            "mongod.service runs as no unprivileged User= and Group=",
            "mongodb_service_user_unknown",
        ));
    };
    let stopped = state
        .executor
        .run_command(&systemctl("stop", MONGOD_UNIT))
        .await?;
    if !stopped.ok {
        return Err(bootstrap_refused(
            "mongod.service did not stop",
            "mongodb_bootstrap_failed",
        ));
    }
    let created = async {
        state.executor.remove_path(BOOTSTRAP_DIR).await?;
        state
            .executor
            .run_action(&HostAction::EnsureDir {
                path: BOOTSTRAP_DIR.to_owned(),
                mode: 0o700,
                owner: user.to_owned(),
                group: group.to_owned(),
            })
            .await?;
        // A failed earlier run keeps its unit name until it is reset.
        let _ = state
            .executor
            .run_command(&systemctl("reset-failed", BOOTSTRAP_UNIT))
            .await;
        if !state
            .executor
            .run_command(&bootstrap_argv(user, group))
            .await?
            .ok
        {
            return Err(bootstrap_refused(
                "the bootstrap mongod could not be started",
                "mongodb_bootstrap_failed",
            ));
        }
        let mut c = bootstrap_client(state).await?;
        let password = create_admin(&mut c).await?;
        Client::connect_socket(BOOTSTRAP_SOCKET, Some(&admin(&password)), &nonce()?)
            .await
            .map_err(|_| {
                unverified(
                    "the new MongoDB administrator could not sign in",
                    "mongodb_admin_unverified",
                )
            })?;
        Ok(password)
    }
    .await;
    let _ = state
        .executor
        .run_command(&systemctl("stop", BOOTSTRAP_UNIT))
        .await;
    let _ = state.executor.remove_path(BOOTSTRAP_DIR).await;
    if created.is_err() {
        let _ = state
            .executor
            .run_command(&systemctl("start", MONGOD_UNIT))
            .await;
    }
    created
}

/// The saved administrator, created first when xPanel holds none.
async fn ensure_admin(state: &AgentAppState, port: u16) -> Result<String> {
    if let Some(password) = admin_password() {
        open(port, Some(&password)).await?;
        return Ok(password);
    }
    let password = bootstrap_admin(state).await?;
    let record = json!({ "user": ADMIN_USER, "password": password }).to_string() + "\n";
    for (path, text) in [(ADMIN_FILE, record), (TOOLS_CONFIG, tools_yaml(&password))] {
        state
            .executor
            .write_file(path, &text, 0o600, "root", "root")
            .await?;
    }
    Ok(password)
}

/// Retries while a restarted daemon comes up; a refused sign-in is final.
async fn answers(state: &AgentAppState, port: u16, password: Option<&str>) -> bool {
    use crate::db_services::ServiceHost;
    let credential = password.map(admin);
    for _ in 0..80 {
        let Ok(n) = nonce() else { return false };
        match Client::connect(port, credential.as_ref(), &n).await {
            Ok(mut c) => return c.command("admin", Doc::new().with("ping", 1)).await.is_ok(),
            Err(MongoError::Refused { .. }) => return false,
            Err(MongoError::Unreachable) => state.executor.pause().await,
        }
    }
    false
}

/// The acceptance of access control: a client without a sign-in can no longer list databases.
async fn anonymous_locked_out(port: u16) -> bool {
    let Ok(mut c) = open(port, None).await else {
        return false;
    };
    c.command("admin", Doc::new().with("listDatabases", 1))
        .await
        .is_err_and(|e| e.code() == Some(UNAUTHORIZED))
}

async fn mongod(state: &AgentAppState) -> Result<(String, String)> {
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
        .read_file(CONFIG_PATH)
        .await?
        .ok_or_else(|| {
            precondition(
                "the MongoDB configuration file could not be read",
                "mongodb_config_unread",
            )
        })?;
    Ok((unit, text))
}

/// `POST services/mongodb/auth` `{ enabled }`: turning it on creates the administrator first;
/// mongod restarts on the new file and the change is proven, or the previous file comes back.
pub async fn set_auth(state: &AgentAppState, body: &Value) -> Result<Value> {
    let o = exact(body, &["enabled"])?;
    let enabled = o["enabled"]
        .as_bool()
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "enabled must be true or false"))?;
    let (unit, text) = mongod(state).await?;
    let port = port_of(&text);
    let bind = crate::host_databases::config_value(&text, Some("net"), "bindIp");
    if !enabled && bind.as_deref().is_some_and(|b| b != "127.0.0.1") {
        return Err(precondition(
            "limit MongoDB to 127.0.0.1 before turning access control off",
            "mongodb_remote_requires_auth",
        ));
    }
    let password = if enabled {
        Some(ensure_admin(state, port).await?)
    } else {
        admin_password()
    };
    let candidate = set_mongod_value(
        &text,
        "security",
        "authorization",
        if enabled { "enabled" } else { "disabled" },
    );
    apply_with_rollback(
        state.executor.as_ref(),
        Change {
            path: CONFIG_PATH,
            candidate: &candidate,
            owner: (0, 0, 0o644),
            check: None,
            activate: vec![systemctl("restart", &unit)],
            reason: "mongodb_auth",
        },
        async {
            answers(state, port, password.as_deref()).await
                && (!enabled || anonymous_locked_out(port).await)
        },
        answers(state, port, password.as_deref()),
    )
    .await?;
    Ok(json!({ "saved": true, "enabled": enabled }))
}

fn database_name(value: &Value) -> Result<&str> {
    value.as_str().filter(|n| database_ok(n)).ok_or_else(|| {
        xpanel_err_detail(
            ErrorCode::Validation,
            "use a lowercase name; admin, local and config are reserved",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("mongodb_name_rejected")),
            ],
        )
    })
}

fn user_name(value: &Value) -> Result<&str> {
    value.as_str().filter(|u| user_ok(u)).ok_or_else(|| {
        xpanel_err_detail(
            ErrorCode::Validation,
            "the user name is not accepted",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("mongodb_name_rejected")),
            ],
        )
    })
}

fn secret(value: &Value) -> Result<&str> {
    value.as_str().filter(|p| password_ok(p)).ok_or_else(|| {
        xpanel_err_detail(
            ErrorCode::Validation,
            "use 12 to 128 letters, digits or symbols, without spaces, quotes or backslashes",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("mongodb_password_rejected")),
            ],
        )
    })
}

async fn local(state: &AgentAppState) -> Result<Client> {
    let (_, text) = mongod(state).await?;
    open(port_of(&text), admin_password().as_deref()).await
}

/// A database with its owner user, proven by listing both back.
pub async fn create_database_on(
    c: &mut Client,
    name: &str,
    user: &str,
    password: &str,
) -> Result<Value> {
    if database_names(c).await?.iter().any(|n| n == name) {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            "this database already exists",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("mongodb_database_exists")),
            ],
        ));
    }
    c.command(
        name,
        Doc::new()
            .with("createUser", user)
            .with("pwd", password)
            .with("roles", roles("dbOwner", name)),
    )
    .await
    .map_err(refused)?;
    // A database exists for MongoDB once it holds a collection.
    if let Err(e) = c
        .command(name, Doc::new().with("create", "xpanel_init"))
        .await
    {
        let _ = c.command(name, Doc::new().with("dropUser", user)).await;
        return Err(refused(e));
    }
    let listed = database_names(c).await?.iter().any(|n| n == name);
    if !listed || user_count(c, name, Some(user)).await? != 1 {
        return Err(unverified(
            "the database or its user could not be read back",
            "mongodb_database_unverified",
        ));
    }
    Ok(json!({ "name": name, "user": user }))
}

/// `POST services/mongodb/database` `{ name, user, password, server }`.
pub async fn create_database(state: &AgentAppState, body: &Value) -> Result<Value> {
    let o = exact(body, &["name", "user", "password", "server"])?;
    let (name, user, password) = (
        database_name(&o["name"])?,
        user_name(&o["user"])?,
        secret(&o["password"])?,
    );
    if o["server"] != "local" {
        return Err(precondition(
            "remote MongoDB servers need a registered server profile",
            "database_server_profiles_deferred",
        ));
    }
    create_database_on(&mut local(state).await?, name, user, password).await
}

/// Drops each database with its users, proven by listing them back.
pub async fn drop_databases_on(c: &mut Client, names: &[&str]) -> Result<Value> {
    for name in names {
        c.command(name, Doc::new().with("dropAllUsersFromDatabase", 1))
            .await
            .map_err(refused)?;
        c.command(name, Doc::new().with("dropDatabase", 1))
            .await
            .map_err(refused)?;
    }
    let left = database_names(c).await?;
    for name in names {
        if left.iter().any(|n| n == name) || user_count(c, name, None).await? != 0 {
            return Err(unverified(
                "a dropped database could still be read back",
                "mongodb_drop_unverified",
            ));
        }
    }
    Ok(json!({ "removed": names }))
}

/// `POST services/mongodb/database-delete` `{ names, confirmation }`.
pub async fn delete_databases(state: &AgentAppState, body: &Value) -> Result<Value> {
    let o = exact(body, &["names", "confirmation"])?;
    let list = o["names"].as_array().map(Vec::as_slice).unwrap_or_default();
    let names: Vec<&str> = list.iter().map(database_name).collect::<Result<_>>()?;
    let unique: std::collections::BTreeSet<&&str> = names.iter().collect();
    if names.is_empty() || names.len() > 50 || unique.len() != names.len() {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "between 1 and 50 databases are required",
        ));
    }
    if o["confirmation"] != names.join(",").as_str() {
        return Err(xpanel_err_detail(
            ErrorCode::Validation,
            "the confirmation does not match",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("confirmation_required")),
            ],
        ));
    }
    drop_databases_on(&mut local(state).await?, &names).await
}

/// A new password for a database user, proven by signing in with it.
pub async fn set_user_password_on(
    c: &mut Client,
    port: u16,
    database: &str,
    user: &str,
    password: &str,
) -> Result<Value> {
    c.command(
        database,
        Doc::new().with("updateUser", user).with("pwd", password),
    )
    .await
    .map_err(refused)?;
    let credential = Credential {
        user,
        password,
        source: database,
    };
    Client::connect(port, Some(&credential), &nonce()?)
        .await
        .map_err(|_| {
            unverified(
                "the user could not sign in with the new password",
                "mongodb_password_unverified",
            )
        })?;
    Ok(json!({ "database": database, "user": user, "saved": true }))
}

/// `POST services/mongodb/user-password` `{ database, user, password }`.
pub async fn set_user_password(state: &AgentAppState, body: &Value) -> Result<Value> {
    let o = exact(body, &["database", "user", "password"])?;
    let (database, user, password) = (
        database_name(&o["database"])?,
        user_name(&o["user"])?,
        secret(&o["password"])?,
    );
    let (_, text) = mongod(state).await?;
    let port = port_of(&text);
    let mut c = open(port, admin_password().as_deref()).await?;
    set_user_password_on(&mut c, port, database, user, password).await
}

/// The running server as the page lists it: its version and databases with their users.
pub async fn runtime_on(port: u16, admin_password: Option<&str>) -> Value {
    let unreachable = json!({ "state": "unreachable", "databases": [] });
    let Ok(mut c) = open(port, admin_password).await else {
        return unreachable;
    };
    let Ok(info) = c.command("admin", Doc::new().with("buildInfo", 1)).await else {
        return unreachable;
    };
    let version = info.str("version").unwrap_or_default().to_owned();
    let list = match c
        .command("admin", Doc::new().with("listDatabases", 1))
        .await
    {
        Ok(list) => list,
        Err(e) if e.code() == Some(UNAUTHORIZED) => {
            return json!({ "state": "locked", "version": version, "databases": [] });
        }
        Err(_) => return unreachable,
    };
    let users = c
        .command(
            "admin",
            Doc::new().with("usersInfo", Doc::new().with("forAllDBs", true)),
        )
        .await
        .unwrap_or_default();
    let owners = |db: &str| -> Vec<&str> {
        users
            .array("users")
            .iter()
            .filter_map(Bson::as_doc)
            .filter(|u| u.str("db") == Some(db))
            .filter_map(|u| u.str("user"))
            .collect()
    };
    let databases: Vec<Value> = list
        .array("databases")
        .iter()
        .filter_map(Bson::as_doc)
        .filter_map(|d| {
            let name = d.str("name")?;
            Some(json!({ "name": name, "sizeBytes": d.num("sizeOnDisk").unwrap_or(0.0) as u64, "users": owners(name) }))
        })
        .collect();
    json!({ "state": "read", "version": version, "databases": databases })
}

/// The page's live view of a running mongod.
pub async fn runtime() -> Value {
    let text = std::fs::read_to_string(CONFIG_PATH).unwrap_or_default();
    runtime_on(port_of(&text), admin_password().as_deref()).await
}

pub fn connection_of(text: &str, admin: bool) -> Result<Connection> {
    let port = crate::host_databases::config_value(text, Some("net"), "port")
        .and_then(|p| p.parse().ok())
        .unwrap_or(27017);
    let auth = crate::host_databases::config_value(text, Some("security"), "authorization")
        .as_deref()
        == Some("enabled");
    if auth && !admin {
        return Err(precondition(
            "MongoDB access control is on and xPanel holds no administrator; back it up on the server",
            "mongodb_admin_missing",
        ));
    }
    Ok(Connection {
        port,
        authenticated: auth,
    })
}

async fn connection(state: &AgentAppState, tool: &str) -> Result<Connection> {
    let text = state
        .executor
        .read_file(CONFIG_PATH)
        .await?
        .ok_or_else(|| {
            precondition(
                "MongoDB is not installed on this server",
                "mongodb_not_installed",
            )
        })?;
    if !Path::new(tool).is_file() {
        return Err(precondition(
            "install mongodb-database-tools from the MongoDB repository first",
            "mongodb_tools_missing",
        ));
    }
    connection_of(&text, admin_present())
}

fn row(name: &str) -> Option<Value> {
    list_backups(BACKUP_DIR, backup_name_ok)
        .into_iter()
        .find(|r| r["name"] == name)
}

fn job_reply(job: &crate::ports::DurableJobRecord) -> Value {
    json!({ "job": { "id": job.id, "status": job.status, "kind": job.kind } })
}

/// `POST services/mongodb/backup`: one database, or all for `null`, dumped by a host job.
pub async fn backup(state: &AgentAppState, actor: &str, body: &Value) -> Result<Value> {
    let o = exact(body, &["database"])?;
    let database = match &o["database"] {
        Value::Null => None,
        Value::String(d) if database_ok(d) => Some(d.as_str()),
        _ => {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "use a lowercase name; admin, local and config are reserved",
            ));
        }
    };
    let conn = connection(state, MONGODUMP).await?;
    let name = format!(
        "mongodb-{}{}.archive.gz",
        stamp(OffsetDateTime::now_utc()),
        database.map(|d| format!("-{d}")).unwrap_or_default()
    );
    let verified = name.clone();
    let plan = JobPlan {
        kind: "database.mongodb.backup".to_owned(),
        summary: StoredMessage::new(
            "{scope, select, one {Back up the MongoDB database {database}} other {Back up all MongoDB databases}}",
            json!({ "scope": if database.is_some() { "one" } else { "all" }, "database": database.unwrap_or_default() }),
        ),
        account_id: None,
        detail: json!({ "archive": name, "database": database }),
        steps: vec![
            JobStep::new(
                "prepare-backup",
                StoredMessage::new("Prepare the protected backup directory", json!({})),
                backup_dir_argv(BACKUP_DIR),
                30,
            ),
            JobStep::new(
                "backup",
                StoredMessage::new("Back up MongoDB", json!({})),
                dump_argv(&conn, &name, database),
                3600,
            ),
        ],
        on_failure: vec![JobStep::new(
            "remove-partial",
            StoredMessage::new("Remove the unfinished archive", json!({})),
            remove_argv(&format!("{BACKUP_DIR}/{name}")),
            30,
        )],
        verify: Some(Box::new(move || {
            Box::pin(async move {
                match row(&verified) {
                    Some(r) if r["sizeBytes"].as_u64() > Some(0) => Ok(r),
                    _ => Err("the archive is missing or empty".to_owned()),
                }
            })
        })),
    };
    Ok(job_reply(&state.jobs.submit(plan, actor).await?))
}

fn backup_name(body: &Value) -> Result<String> {
    let o = exact(body, &["name"])?;
    o["name"]
        .as_str()
        .filter(|n| backup_name_ok(n))
        .map(str::to_owned)
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "the backup name is not accepted"))
}

/// `POST services/mongodb/restore`: replaces every collection the archive holds, by a host job.
pub async fn restore(state: &AgentAppState, actor: &str, body: &Value) -> Result<Value> {
    let name = backup_name(body)?;
    let conn = connection(state, MONGORESTORE).await?;
    if row(&name).is_none() {
        return Err(xpanel_err_detail(
            ErrorCode::NotFound,
            "this backup is not on the server",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("database_backup_missing")),
            ],
        ));
    }
    let plan = JobPlan {
        kind: "database.mongodb.restore".to_owned(),
        summary: StoredMessage::new("Restore MongoDB from {archive}", json!({ "archive": name })),
        account_id: None,
        detail: json!({ "archive": name }),
        steps: vec![JobStep::new(
            "restore",
            StoredMessage::new("Restore MongoDB", json!({})),
            restore_argv(&conn, &name),
            3600,
        )],
        on_failure: Vec::new(),
        verify: None,
    };
    Ok(job_reply(&state.jobs.submit(plan, actor).await?))
}

/// `POST services/mongodb/backup-delete`.
pub async fn delete_backup(state: &AgentAppState, body: &Value) -> Result<Value> {
    let name = backup_name(body)?;
    let out = state
        .executor
        .run_command(&remove_argv(&format!("{BACKUP_DIR}/{name}")))
        .await?;
    if !out.ok {
        return Err(xpanel_err_detail(
            ErrorCode::ConfigTestFailed,
            "the backup could not be removed",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("database_backup_step_failed")),
            ],
        ));
    }
    Ok(json!({ "removed": name }))
}

/// The archive name of an upload: the browser's file name, reduced to safe characters.
pub fn upload_name(filename: &str, at: OffsetDateTime) -> String {
    let stem = filename.strip_suffix(".archive.gz").unwrap_or(filename);
    let mut safe = String::new();
    for c in stem.chars() {
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            safe.push(c);
        } else if !safe.ends_with('-') {
            safe.push('-');
        }
    }
    let safe: String = safe.trim_matches('-').chars().take(64).collect();
    let safe = safe.trim_end_matches('-');
    format!(
        "upload-{}-{}.archive.gz",
        stamp(at),
        if safe.is_empty() { "archive" } else { safe }
    )
}

/// The first bytes after gunzip are the mongodump archive magic.
pub fn is_archive(reader: impl Read) -> bool {
    let mut head = [0u8; 4];
    flate2::read::GzDecoder::new(reader)
        .read_exact(&mut head)
        .is_ok()
        && head == ARCHIVE_MAGIC
}

fn rejected(message: &str, reason: &str) -> xpanel_core::XpanelError {
    xpanel_err_detail(
        ErrorCode::Validation,
        message,
        &[("stateChanged", json!(false)), ("reason", json!(reason))],
    )
}

/// Copies `file` from its start (the archive check moved its offset) and proves every byte of
/// it arrived.
fn copy_whole(
    mut file: &std::fs::File,
    out: &mut impl std::io::Write,
    len: u64,
) -> std::io::Result<()> {
    use std::io::Seek;
    file.seek(std::io::SeekFrom::Start(0))?;
    let copied = std::io::copy(&mut file, out)?;
    if copied != len {
        return Err(std::io::Error::other(format!(
            "copied {copied} of {len} bytes"
        )));
    }
    Ok(())
}

/// Takes one finished upload into the root-only backup directory after proving what it is. The
/// upload folder belongs to the API, so the file is checked through the descriptor that is then
/// re-owned: a path swapped in between is never adopted.
pub fn adopt(source: &Path, dir: &Path, name: &str) -> Result<()> {
    let io = |_| {
        xpanel_err_detail(
            ErrorCode::ServiceUnavailable,
            "the upload could not be taken into the backup directory",
            &[("stateChanged", json!(false))],
        )
    };
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(source)
        .map_err(|_| {
            rejected(
                "this upload is no longer on the server",
                "mongodb_import_expired",
            )
        })?;
    let meta = file.metadata().map_err(io)?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(rejected(
            "the upload is not accepted",
            "mongodb_archive_rejected",
        ));
    }
    if !is_archive(&file) {
        let _ = std::fs::remove_file(source);
        return Err(rejected(
            "this file is not a gzipped mongodump archive",
            "mongodb_archive_rejected",
        ));
    }
    let target = dir.join(name);
    match std::fs::rename(source, &target) {
        Ok(()) => {
            let moved = std::fs::symlink_metadata(&target).map_err(io)?;
            if (moved.dev(), moved.ino()) != (meta.dev(), meta.ino()) {
                let _ = std::fs::remove_file(&target);
                return Err(rejected(
                    "the upload changed while it was checked",
                    "mongodb_archive_rejected",
                ));
            }
        }
        // Across file systems the copy runs inside the request, so a very large upload there can
        // outlast the agent route timeout; the state and backup folders share / by default.
        Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
            let part = dir.join(format!("{name}.part"));
            let mut out = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&part)
                .map_err(io)?;
            let copied = copy_whole(&file, &mut out, meta.len())
                .and_then(|()| out.sync_all())
                .and_then(|()| std::fs::rename(&part, &target));
            if let Err(e) = copied {
                let _ = std::fs::remove_file(&part);
                return Err(io(e));
            }
            let _ = std::fs::remove_file(source);
            return Ok(());
        }
        Err(e) => return Err(io(e)),
    }
    std::os::unix::fs::fchown(&file, Some(0), Some(0)).map_err(io)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))
        .map_err(io)?;
    std::fs::File::open(dir)
        .and_then(|d| d.sync_all())
        .map_err(io)
}

/// `POST services/mongodb/import`: the API's finished upload `{ id, filename }`.
pub async fn import(state: &AgentAppState, body: &Value) -> Result<Value> {
    let o = exact(body, &["id", "filename"])?;
    let id = o["id"]
        .as_str()
        .filter(|i| uuid::Uuid::try_parse(i).is_ok_and(|u| u.hyphenated().to_string() == *i));
    let (Some(id), Some(filename)) = (id, o["filename"].as_str()) else {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "the upload is not accepted",
        ));
    };
    if !Path::new(CONFIG_PATH).is_file() {
        return Err(precondition(
            "MongoDB is not installed on this server",
            "mongodb_not_installed",
        ));
    }
    let out = state
        .executor
        .run_command(&backup_dir_argv(BACKUP_DIR))
        .await?;
    if !out.ok {
        return Err(xpanel_err_detail(
            ErrorCode::ConfigTestFailed,
            "the backup directory could not be prepared",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("database_backup_step_failed")),
            ],
        ));
    }
    let name = upload_name(filename, OffsetDateTime::now_utc());
    let source = state
        .store
        .root_dir()
        .join(UPLOAD_DIR)
        .join(format!("{id}.archive.gz"));
    adopt(&source, Path::new(BACKUP_DIR), &name)?;
    row(&name).ok_or_else(|| {
        xpanel_err_detail(
            ErrorCode::ServiceUnavailable,
            "the upload could not be confirmed",
            &[
                ("stateChanged", json!(true)),
                ("verificationRequired", json!(true)),
                ("reason", json!("mongodb_import_unverified")),
            ],
        )
    })
}

/// The archives on the page, newest first.
pub fn backups() -> Vec<Value> {
    list_backups(BACKUP_DIR, backup_name_ok)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn gz(bytes: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        e.write_all(bytes).unwrap();
        e.finish().unwrap()
    }

    #[test]
    fn tools_argv_keep_the_password_in_the_root_only_file() {
        let open = Connection {
            port: 27017,
            authenticated: false,
        };
        assert_eq!(
            dump_argv(
                &open,
                "mongodb-20261216T010203Z-shop.archive.gz",
                Some("shop")
            ),
            [
                "/usr/bin/mongodump",
                "--host=127.0.0.1",
                "--port=27017",
                "--archive=/var/backups/xpanel/mongodb/mongodb-20261216T010203Z-shop.archive.gz",
                "--gzip",
                "--db=shop"
            ]
        );
        let closed = Connection {
            port: 27018,
            authenticated: true,
        };
        let restore = restore_argv(&closed, "x.archive.gz");
        assert!(restore.contains(&"--config=/etc/xpanel/mongodb-tools.yaml".to_owned()));
        assert!(restore.contains(&"--username=xpanel-admin".to_owned()));
        assert_eq!(restore.last().unwrap(), "--drop");
        assert!(restore.iter().all(|a| !a.contains("password")));
        let conf = "net:\n  port: 27018\nsecurity:\n  authorization: enabled\n";
        assert_eq!(connection_of(conf, true).unwrap(), closed);
        assert_eq!(
            connection_of(conf, false).unwrap_err().detail["reason"],
            json!("mongodb_admin_missing")
        );
    }

    use crate::mongo_wire::tests::{Answer, Users, fake_mongod, refusal};
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct World {
        dbs: Vec<String>,
        owner: HashMap<String, String>,
        auth: bool,
    }

    /// A mongod with users, databases and access control, enough to read every change back.
    async fn mongod() -> (
        u16,
        tokio::sync::mpsc::UnboundedReceiver<Doc>,
        Users,
        Arc<Mutex<World>>,
    ) {
        let users = Users::default();
        let world = Arc::new(Mutex::new(World::default()));
        let (u, w) = (users.clone(), world.clone());
        let answer: Answer = Arc::new(move |doc: &Doc, authed: bool| {
            let db = doc.str("$db").unwrap_or_default().to_owned();
            let (mut users, mut w) = (u.lock().unwrap(), w.lock().unwrap());
            let ok = |d: Doc| d.with("ok", Bson::Double(1.0));
            let name = doc.0[0].0.as_str();
            if w.auth && !authed && name != "ping" && name != "buildInfo" {
                return refusal(13, "Unauthorized");
            }
            match name {
                "createUser" | "updateUser" => {
                    let user = doc.str(name).unwrap().to_owned();
                    match (name, users.contains_key(&user)) {
                        ("createUser", true) => return refusal(51003, "Location51003"),
                        ("updateUser", false) => return refusal(11, "UserNotFound"),
                        _ => {}
                    }
                    users.insert(user.clone(), doc.str("pwd").unwrap().to_owned());
                    w.owner.insert(user, db);
                    ok(Doc::new())
                }
                "listDatabases" => ok(Doc::new().with(
                    "databases",
                    w.dbs
                        .iter()
                        .map(|d| {
                            Bson::Doc(
                                Doc::new()
                                    .with("name", d.as_str())
                                    .with("sizeOnDisk", Bson::Int64(8192)),
                            )
                        })
                        .collect::<Vec<_>>(),
                )),
                "create" => {
                    w.dbs.push(db);
                    ok(Doc::new())
                }
                "usersInfo" => {
                    let all = doc.get("usersInfo").and_then(Bson::as_doc).is_some();
                    let only = doc.str("usersInfo");
                    let rows: Vec<Bson> = w
                        .owner
                        .iter()
                        .filter(|(u, d)| (all || **d == db) && only.is_none_or(|o| o == u.as_str()))
                        .map(|(u, d)| {
                            Bson::Doc(Doc::new().with("user", u.as_str()).with("db", d.as_str()))
                        })
                        .collect();
                    ok(Doc::new().with("users", rows))
                }
                "dropAllUsersFromDatabase" => {
                    let gone: Vec<String> = w
                        .owner
                        .iter()
                        .filter(|(_, d)| **d == db)
                        .map(|(u, _)| u.clone())
                        .collect();
                    for g in gone {
                        w.owner.remove(&g);
                        users.remove(&g);
                    }
                    ok(Doc::new())
                }
                "dropDatabase" => {
                    w.dbs.retain(|d| *d != db);
                    ok(Doc::new())
                }
                "buildInfo" => ok(Doc::new().with("version", "8.0.4")),
                _ => ok(Doc::new()),
            }
        });
        let (port, seen) = fake_mongod(users.clone(), answer).await;
        (port, seen, users, world)
    }

    /// The next request whose command is `name`.
    async fn next(seen: &mut tokio::sync::mpsc::UnboundedReceiver<Doc>, name: &str) -> Doc {
        loop {
            let doc = seen.recv().await.unwrap();
            if doc.0[0].0 == name {
                return doc;
            }
        }
    }

    #[tokio::test]
    async fn access_control_databases_and_passwords_are_read_back_from_the_server() {
        let (port, mut seen, users, world) = mongod().await;
        let mut anonymous = open(port, None).await.unwrap();
        let password = create_admin(&mut anonymous).await.unwrap();
        assert_eq!(password.len(), 43);
        assert_eq!(users.lock().unwrap()["xpanel-admin"], password);
        let made = next(&mut seen, "createUser").await;
        assert_eq!(
            made,
            Doc::new()
                .with("createUser", ADMIN_USER)
                .with("pwd", password.as_str())
                .with("roles", roles("root", "admin"))
                .with("$db", "admin")
        );
        assert_eq!(
            tools_yaml(&password),
            format!(
                "# Managed by xPanel. Read by mongodump and mongorestore through --config.\npassword: \"{password}\"\n"
            )
        );
        // A second run finds the user and gives it a new password.
        let again = create_admin(&mut anonymous).await.unwrap();
        assert_eq!(users.lock().unwrap()["xpanel-admin"], again);
        assert_eq!(
            next(&mut seen, "updateUser").await.str("pwd"),
            Some(again.as_str())
        );
        world.lock().unwrap().auth = true;
        assert!(open(port, None).await.is_ok(), "ping needs no sign-in");
        let mut admin = open(port, Some(&again)).await.unwrap();
        assert_eq!(
            open(port, Some("stale")).await.err().unwrap().detail["reason"],
            json!("mongodb_admin_refused")
        );

        let made = create_database_on(&mut admin, "shop", "shop_owner", "Strong-Pass_2026!")
            .await
            .unwrap();
        assert_eq!(made, json!({ "name": "shop", "user": "shop_owner" }));
        assert_eq!(
            next(&mut seen, "createUser").await,
            Doc::new()
                .with("createUser", "shop_owner")
                .with("pwd", "Strong-Pass_2026!")
                .with("roles", roles("dbOwner", "shop"))
                .with("$db", "shop")
        );
        assert_eq!(
            next(&mut seen, "create").await,
            Doc::new().with("create", "xpanel_init").with("$db", "shop")
        );
        let twice = create_database_on(&mut admin, "shop", "other", "Strong-Pass_2026!")
            .await
            .unwrap_err();
        assert_eq!(twice.detail["reason"], json!("mongodb_database_exists"));

        set_user_password_on(&mut admin, port, "shop", "shop_owner", "Another-Pass_2027!")
            .await
            .unwrap();
        assert_eq!(users.lock().unwrap()["shop_owner"], "Another-Pass_2027!");
        let missing =
            set_user_password_on(&mut admin, port, "shop", "nobody", "Another-Pass_2027!")
                .await
                .unwrap_err();
        assert_eq!(missing.detail["reason"], json!("mongodb_user_missing"));

        let view = runtime_on(port, Some(&again)).await;
        assert_eq!(
            view,
            json!({ "state": "read", "version": "8.0.4", "databases": [
                { "name": "shop", "sizeBytes": 8192, "users": ["shop_owner"] }
            ] })
        );
        assert_eq!(runtime_on(port, None).await["state"], "locked");

        assert_eq!(
            drop_databases_on(&mut admin, &["shop"]).await.unwrap(),
            json!({ "removed": ["shop"] })
        );
        assert!(world.lock().unwrap().dbs.is_empty());
        assert!(!users.lock().unwrap().contains_key("shop_owner"));
        // Without the administrator, a locked server refuses the command honestly.
        let mut locked = open(port, None).await.unwrap();
        let refused = create_database_on(&mut locked, "x", "y", "Strong-Pass_2026!")
            .await
            .unwrap_err();
        assert_eq!(refused.detail["reason"], json!("mongodb_admin_missing"));
    }

    #[test]
    fn users_and_passwords_are_reviewed() {
        assert!(user_ok("shop_owner"));
        assert!(!user_ok("xpanel-admin"));
        assert!(!user_ok("Shop"));
        assert!(password_ok("Strong-Pass_2026!"));
        assert!(!password_ok("short"));
        assert!(!password_ok("has space in it!!"));
        assert!(!password_ok("quote\"inside-it"));
    }

    #[test]
    fn names_are_reviewed() {
        assert!(backup_name_ok("mongodb-20261216T010203Z.archive.gz"));
        assert!(!backup_name_ok("../x.archive.gz"));
        assert!(!backup_name_ok("x.tar.gz"));
        assert!(database_ok("shop_1"));
        assert!(!database_ok("admin"));
        assert!(!database_ok("Shop"));
        let at = OffsetDateTime::from_unix_timestamp(1_781_571_723).unwrap();
        assert_eq!(
            upload_name("../../My Dump (1).archive.gz", at),
            "upload-20260616T010203Z-My-Dump-1.archive.gz"
        );
        assert_eq!(
            upload_name("...", at),
            "upload-20260616T010203Z-archive.archive.gz"
        );
    }

    #[test]
    fn a_copied_upload_starts_at_its_first_byte_and_is_complete() {
        let tmp = std::env::temp_dir().join(format!("xpanel-mongo-copy-{}", uuid::Uuid::new_v4()));
        let mut body = ARCHIVE_MAGIC.to_vec();
        body.extend_from_slice(&[7u8; 100_000]);
        std::fs::write(&tmp, gz(&body)).unwrap();
        let file = std::fs::File::open(&tmp).unwrap();
        let len = file.metadata().unwrap().len();
        assert!(is_archive(&file));
        let mut out = Vec::new();
        copy_whole(&file, &mut out, len).unwrap();
        assert_eq!(
            out,
            std::fs::read(&tmp).unwrap(),
            "the copy starts at byte 0"
        );
        let err = copy_whole(&file, &mut Vec::new(), len + 1).unwrap_err();
        assert!(err.to_string().contains("copied"), "{err}");
        std::fs::remove_file(&tmp).unwrap();
    }

    #[test]
    fn the_administrator_is_created_on_a_mongod_with_authorization_and_only_a_root_socket() {
        assert_eq!(
            bootstrap_argv("mongodb", "mongodb"),
            [
                "/usr/bin/systemd-run",
                "--quiet",
                "--collect",
                "--unit=xpanel-mongodb-bootstrap.service",
                "--uid=mongodb",
                "--gid=mongodb",
                "--",
                "/usr/bin/mongod",
                "--config=/etc/mongod.conf",
                "--auth",
                "--bind_ip=/run/xpanel-mongodb/bootstrap.sock",
                "--nounixsocket",
                "--filePermissions=0700",
                "--pidfilepath=/run/xpanel-mongodb/mongod.pid",
            ]
        );
        assert!(BOOTSTRAP_SOCKET.starts_with(&format!("{BOOTSTRAP_DIR}/")));
        let tcp = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:6989 00000000:0000 0A 00000000:00000000 00:00000000 00000000   112        0 4242 1 0 100 0 0 10 0
   1: 0100007F:6989 0100007F:9C40 01 00000000:00000000 00:00000000 00000000   112        0 4343 1 0 100 0 0 10 0
   2: 00000000:0016 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 99 1 0 100 0 0 10 0
";
        let tcp6 = "  sl  local_address remote_address st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000000000000000000000000000:6989 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 777 1 0 100 0 0 10 0
";
        // Every LISTEN socket on any port counts; an established connection does not.
        assert_eq!(
            tcp_listen_inodes(&[tcp, tcp6])
                .into_iter()
                .collect::<Vec<_>>(),
            [99, 777, 4242]
        );
        assert_eq!(
            unit_main_pid("ActiveState=active\nMainPID=812\n"),
            Some(("active", 812))
        );
        assert_eq!(
            unit_main_pid("MainPID=0\nActiveState=inactive\n"),
            Some(("inactive", 0))
        );
        assert_eq!(unit_main_pid("MainPID=x\nActiveState=active\n"), None);
        let show = "User=mongodb\nGroup=\n";
        assert_eq!(show_value(show, "User"), Some("mongodb"));
        assert_eq!(show_value(show, "Group"), Some(""));
        assert_eq!(show_value(show, "MainPID"), None);
    }

    #[test]
    fn an_upload_is_adopted_only_when_it_is_a_mongodump_archive() {
        let tmp = std::env::temp_dir().join(format!("xpanel-mongo-adopt-{}", std::process::id()));
        let (up, dir) = (tmp.join("up"), tmp.join("backups"));
        std::fs::create_dir_all(&up).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let bad = up.join("bad.archive.gz");
        std::fs::write(&bad, gz(b"PK\x03\x04 not a dump")).unwrap();
        let err = adopt(&bad, &dir, "upload-x.archive.gz").unwrap_err();
        assert_eq!(err.detail["reason"], json!("mongodb_archive_rejected"));
        assert!(!bad.exists(), "a rejected upload is removed");
        let good = up.join("good.archive.gz");
        let mut body = ARCHIVE_MAGIC.to_vec();
        body.extend_from_slice(b"rest of the archive");
        std::fs::write(&good, gz(&body)).unwrap();
        // The test runs unprivileged: the final chown to root is refused, after the move.
        let adopted = adopt(&good, &dir, "upload-y.archive.gz");
        assert!(!good.exists());
        assert!(dir.join("upload-y.archive.gz").is_file());
        if nix::unistd::geteuid().is_root() {
            adopted.unwrap();
            let mode = std::fs::metadata(dir.join("upload-y.archive.gz"))
                .unwrap()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // A hard link is never adopted.
        let linked = up.join("linked.archive.gz");
        std::fs::write(&linked, gz(&body)).unwrap();
        std::fs::hard_link(&linked, up.join("second")).unwrap();
        assert!(adopt(&linked, &dir, "upload-z.archive.gz").is_err());
        assert!(!dir.join("upload-z.archive.gz").exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
