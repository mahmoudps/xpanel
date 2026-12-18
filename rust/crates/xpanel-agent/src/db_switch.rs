//! Version switches of Redis and PostgreSQL, and the PostgreSQL data move. Each one backs up and
//! checks the backup, changes the host and proves the result on the running server (the version
//! it reports and the data it still serves). A failed step or a failed proof runs the plan's
//! recovery, which undoes only what was attempted. They run as host jobs: one worker, so a
//! 1 vCPU host never runs two package transactions at once.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use time::OffsetDateTime;
use xpanel_core::{ErrorCode, OsFamily, Result, StoredMessage};

use crate::db_redis::{
    BACKUP_DIR as REDIS_BACKUP_DIR, Client as RedisClient, Target, copy_argv, stamp,
};
use crate::db_services::{REDIS_UNITS, exact, precondition, redis_password, systemctl};
use crate::error::{host_gated, xpanel_err_detail};
use crate::executor::LinuxHostExecutor;
use crate::host_jobs::{JobPlan, JobStep, PACKAGE_ENV, Verify};
use crate::routes::AgentAppState;

pub const PG_BACKUP_DIR: &str = "/var/backups/xpanel/postgresql";
const SHORT: u64 = 300;
const LONG: u64 = 3600;
const DATABASES_SQL: &str =
    "SELECT datname FROM pg_catalog.pg_database WHERE NOT datistemplate ORDER BY 1;";
const CONF_OPTIONS: [&str; 4] = [
    "-o",
    "Dpkg::Options::=--force-confdef",
    "-o",
    "Dpkg::Options::=--force-confold",
];

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|p| (*p).to_owned()).collect()
}

fn rejected(message: &str, reason: &str) -> xpanel_core::XpanelError {
    xpanel_err_detail(
        ErrorCode::Validation,
        message,
        &[("stateChanged", json!(false)), ("reason", json!(reason))],
    )
}

fn job_reply(job: &crate::ports::DurableJobRecord) -> Value {
    json!({ "job": { "id": job.id, "status": job.status, "kind": job.kind } })
}

pub fn version_ok(v: &str) -> bool {
    (1..=128).contains(&v.len())
        && v.as_bytes()[0].is_ascii_alphanumeric()
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".+~:_-".contains(&b))
}

/// apt-get(8) `--allow-downgrades` takes one exact version in either direction; dnf(8) install
/// does that for a full version.
pub fn install_argv(rhel: bool, specs: &[String]) -> Vec<String> {
    let mut out = if rhel {
        argv(&["/usr/bin/dnf", "-y", "-q", "install", "--"])
    } else {
        let mut a = argv(&[
            "/usr/bin/apt-get",
            "install",
            "-y",
            "-q",
            "--allow-downgrades",
            "--no-install-recommends",
        ]);
        a.extend(argv(&CONF_OPTIONS));
        a.push("--".to_owned());
        a
    };
    out.extend(specs.iter().cloned());
    out
}

/// Both versions are on disk before anything changes, so a rollback needs no network.
pub fn fetch_argv(rhel: bool, specs: &[String], installed: bool) -> Vec<String> {
    let mut out = if rhel {
        argv(&[
            "/usr/bin/dnf",
            "-y",
            "-q",
            "--downloadonly",
            if installed { "reinstall" } else { "install" },
            "--",
        ])
    } else {
        let mut a = argv(&["/usr/bin/apt-get", "install", "-y", "-q", "-d"]);
        if installed {
            a.push("--reinstall".to_owned());
        }
        a.extend(argv(&[
            "--allow-downgrades",
            "--no-install-recommends",
            "--",
        ]));
        a
    };
    out.extend(specs.iter().cloned());
    out
}

fn specs(rhel: bool, names: &[String], version: &str) -> Vec<String> {
    names
        .iter()
        .map(|n| {
            if rhel {
                format!("{n}-{version}")
            } else {
                format!("{n}={version}")
            }
        })
        .collect()
}

async fn package_version(exec: &LinuxHostExecutor, rhel: bool, name: &str) -> Option<String> {
    let query = if rhel {
        argv(&["/usr/bin/rpm", "-q", "--qf", "%{VERSION}-%{RELEASE}", name])
    } else {
        argv(&["/usr/bin/dpkg-query", "-W", "-f=${Version}", name])
    };
    let out = exec.run_command(&query).await.ok().filter(|o| o.ok)?;
    Some(out.stdout.trim().to_owned()).filter(|v| !v.is_empty())
}

/// Keys and keys with an expiry across every database of `INFO keyspace`.
pub fn key_counts(info: &str) -> (u64, u64) {
    info.lines()
        .filter_map(|l| l.strip_prefix("db")?.split_once(':'))
        .fold((0, 0), |(k, e), (_, rest)| {
            let get = |name: &str| {
                rest.split(',')
                    .find_map(|p| p.strip_prefix(name)?.strip_prefix('='))
                    .and_then(|n| n.trim().parse::<u64>().ok())
                    .unwrap_or(0)
            };
            (k + get("keys"), e + get("expires"))
        })
}

async fn redis_keys(target: &Target, password: Option<&str>) -> Option<u64> {
    for _ in 0..40 {
        if let Ok(mut c) = RedisClient::connect(target, password).await {
            let info = c.command(&[b"INFO", b"keyspace"]).await.ok()?.text()?;
            return Some(key_counts(&info).0);
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    None
}

/// `POST services/redis/version` `{ version }`: one of the versions the repositories offer.
pub async fn redis_version(state: &AgentAppState, actor: &str, body: &Value) -> Result<Value> {
    let o = exact(body, &["version"])?;
    let offered = crate::db_redis::versions(state).await?;
    let current = offered["current"].as_str().unwrap_or_default().to_owned();
    let package = offered["package"].as_str().unwrap_or_default().to_owned();
    let version = o["version"]
        .as_str()
        .filter(|v| {
            version_ok(v)
                && *v != current
                && offered["available"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|x| x == v))
        })
        .ok_or_else(|| {
            rejected(
                "the repositories do not offer this version",
                "redis_version_not_offered",
            )
        })?
        .to_owned();
    if offered["rollback"] != true || !version_ok(&current) {
        return Err(precondition(
            "the installed version is no longer in a repository, so a failed switch could not be undone",
            "redis_rollback_unavailable",
        ));
    }
    let (_, text) = crate::db_redis::config(state).await?;
    if crate::host_databases::config_value(&text, None, "appendonly").as_deref() == Some("yes") {
        return Err(precondition(
            "switch persistence to snapshots first: an append-only file may not load in the other version",
            "redis_switch_requires_rdb",
        ));
    }
    let (mut redis, _) = crate::db_redis::open(state).await?;
    let source = crate::db_redis::data_file(&mut redis).await?;
    // The stop writes the final snapshot only when save points are set.
    let save = match redis.ok(&[b"CONFIG", b"GET", b"save"]).await? {
        crate::db_redis::Resp::Array(Some(v)) => v
            .get(1)
            .and_then(crate::db_redis::Resp::text)
            .unwrap_or_default(),
        _ => String::new(),
    };
    if save.trim().is_empty() {
        return Err(precondition(
            "turn on snapshots first: Redis writes its final data on stop only with save points",
            "redis_switch_requires_rdb",
        ));
    }
    let info = redis
        .ok(&[b"INFO", b"keyspace"])
        .await?
        .text()
        .unwrap_or_default();
    let (keys, expires) = key_counts(&info);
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
    let backup = crate::db_redis::backup(state, &json!({})).await?;
    let backup_name = backup["name"].as_str().unwrap_or_default().to_owned();
    let rhel = state.os.family == OsFamily::Rhel;
    let valkey = package.starts_with("valkey");
    let names: Vec<String> = match (rhel, valkey) {
        (true, _) => vec![package.clone()],
        (false, true) => vec!["valkey-server".into(), "valkey-tools".into()],
        (false, false) => vec!["redis-server".into(), "redis-tools".into()],
    };
    let checker = if valkey {
        "/usr/bin/valkey-check-rdb"
    } else {
        "/usr/bin/redis-check-rdb"
    };
    let owner = if source.starts_with("/var/lib/valkey/") {
        "valkey"
    } else {
        "redis"
    };
    let final_path = format!(
        "{REDIS_BACKUP_DIR}/redis-{}.rdb",
        stamp(OffsetDateTime::now_utc() + time::Duration::seconds(1))
    );
    let env: &'static [(&str, &str)] = if rhel { &[] } else { PACKAGE_ENV };
    let plan = JobPlan {
        kind: "database.redis.version".to_owned(),
        summary: StoredMessage::new(
            "Switch Redis from {from} to {to}",
            json!({ "from": current, "to": version }),
        ),
        account_id: None,
        detail: json!({ "from": current, "to": version, "backup": backup_name }),
        steps: vec![
            JobStep::new(
                "check-backup",
                StoredMessage::new("Check the backup file", json!({})),
                argv(&[checker, &format!("{REDIS_BACKUP_DIR}/{backup_name}")]),
                SHORT,
            ),
            JobStep::new(
                "fetch-target",
                StoredMessage::new("Download the new version", json!({})),
                fetch_argv(rhel, &specs(rhel, &names, &version), false),
                LONG,
            )
            .with_env(env),
            JobStep::new(
                "fetch-rollback",
                StoredMessage::new("Download the current version for a rollback", json!({})),
                fetch_argv(rhel, &specs(rhel, &names, &current), true),
                LONG,
            )
            .with_env(env),
            JobStep::new(
                "stop",
                StoredMessage::new("Stop the service", json!({})),
                systemctl("stop", &unit),
                SHORT,
            ),
            JobStep::new(
                "keep-data",
                StoredMessage::new("Keep the final data file", json!({})),
                copy_argv("0600", "root", &source, &final_path),
                SHORT,
            ),
            JobStep::new(
                "check-data",
                StoredMessage::new("Check the final data file", json!({})),
                argv(&[checker, &final_path]),
                SHORT,
            ),
            JobStep::new(
                "install",
                StoredMessage::new("Install the new version", json!({})),
                install_argv(rhel, &specs(rhel, &names, &version)),
                LONG,
            )
            .with_env(env),
            JobStep::new(
                "start",
                StoredMessage::new("Start the service", json!({})),
                systemctl("start", &unit),
                SHORT,
            ),
        ],
        on_failure: vec![
            JobStep::new(
                "rollback-stop",
                StoredMessage::new("Stop the service", json!({})),
                systemctl("stop", &unit),
                SHORT,
            )
            .after("install"),
            JobStep::new(
                "rollback-install",
                StoredMessage::new("Install the previous version", json!({})),
                install_argv(rhel, &specs(rhel, &names, &current)),
                LONG,
            )
            .with_env(env)
            .after("install"),
            JobStep::new(
                "rollback-data",
                StoredMessage::new("Put the final data file back", json!({})),
                copy_argv("0640", owner, &final_path, &source),
                SHORT,
            )
            .after("install"),
            JobStep::new(
                "rollback-start",
                StoredMessage::new("Start the service", json!({})),
                systemctl("start", &unit),
                SHORT,
            )
            .after("stop"),
        ],
        verify: Some(redis_proof(
            state.executor.clone(),
            rhel,
            names[0].clone(),
            version.clone(),
            crate::db_redis::target(&text),
            redis_password(&text),
            keys.saturating_sub(expires),
        )),
    };
    Ok(job_reply(&state.jobs.submit(plan, actor).await?))
}

/// The new package is installed, the server answers, and it holds at least the keys that had
/// no expiry before the switch.
fn redis_proof(
    exec: Arc<LinuxHostExecutor>,
    rhel: bool,
    package: String,
    version: String,
    target: Target,
    password: Option<String>,
    floor: u64,
) -> Verify {
    Box::new(move || {
        Box::pin(async move {
            let now = package_version(&exec, rhel, &package).await;
            if now.as_deref() != Some(version.as_str()) {
                return Err(format!(
                    "{package} is at {} instead of {version}",
                    now.as_deref().unwrap_or("an unknown version")
                ));
            }
            match redis_keys(&target, password.as_deref()).await {
                None => Err("Redis did not answer after the switch".to_owned()),
                Some(keys) if keys < floor => Err(format!(
                    "Redis answered with {keys} keys where at least {floor} were expected"
                )),
                Some(keys) => Ok(json!({ "version": version, "keys": keys })),
            }
        })
    })
}

// ---- PostgreSQL ----------------------------------------------------------------------------

/// The data directory of a cluster: a distribution default, or a move target xPanel accepts.
pub fn data_path_ok(path: &str) -> bool {
    if path == "/var/lib/pgsql/data"
        || path
            .strip_prefix("/var/lib/postgresql/")
            .and_then(|r| r.strip_suffix("/main"))
            .is_some_and(|m| m.len() == 2 && m.bytes().all(|b| b.is_ascii_digit()))
    {
        return true;
    }
    let Some(rest) = ["/srv/", "/data/", "/mnt/", "/opt/", "/var/lib/"]
        .iter()
        .find_map(|p| path.strip_prefix(p))
    else {
        return false;
    };
    let parts: Vec<&str> = rest.split('/').collect();
    !rest.starts_with("xpanel")
        && (1..=7).contains(&parts.len())
        && parts.iter().all(|p| {
            (1..=64).contains(&p.len())
                && !p.starts_with('.')
                && p.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
        })
}

struct Cluster {
    data: String,
    port: u16,
    major: u32,
    databases: Vec<String>,
}

async fn pg_lines(exec: &LinuxHostExecutor, sql: &str) -> Option<Vec<String>> {
    let out = crate::postgres::psql(exec, sql).await.ok()?;
    Some(
        out.lines()
            .map(|l| l.trim().to_owned())
            .filter(|l| !l.is_empty())
            .collect(),
    )
}

async fn cluster(exec: &LinuxHostExecutor) -> Option<Cluster> {
    let row = pg_lines(
        exec,
        "SELECT current_setting('data_directory'), current_setting('port'), current_setting('server_version_num');",
    )
    .await?;
    let cols: Vec<&str> = row.first()?.split('\t').collect();
    let [data, port, num] = cols[..] else {
        return None;
    };
    Some(Cluster {
        data: data.to_owned(),
        port: port.parse().ok()?,
        major: num.parse::<u32>().ok()? / 10000,
        databases: pg_lines(exec, DATABASES_SQL).await?,
    })
}

async fn running_cluster(state: &AgentAppState) -> Result<Cluster> {
    let c = cluster(&state.executor).await.ok_or_else(|| {
        precondition(
            "PostgreSQL must be running for this",
            "postgresql_not_running",
        )
    })?;
    if !data_path_ok(&c.data) {
        return Err(precondition(
            "the PostgreSQL data directory is outside the reviewed paths",
            "postgresql_data_path_unsupported",
        ));
    }
    Ok(c)
}

async fn size_kb(state: &AgentAppState, data: &str) -> Result<u64> {
    let out = state
        .executor
        .run_command(&argv(&["/usr/bin/du", "-sk", "--", data]))
        .await?;
    out.stdout
        .split_whitespace()
        .next()
        .and_then(|n| n.parse().ok())
        .filter(|n| out.ok && *n > 0)
        .ok_or_else(|| {
            precondition(
                "the size of the data directory could not be read",
                "postgresql_size_unread",
            )
        })
}

fn assert_room(dir: &str, need_kb: u64) -> Result<()> {
    let free = nix::sys::statvfs::statvfs(dir)
        .ok()
        .map(|s| s.blocks_available() * s.fragment_size() / 1024);
    if free.is_some_and(|f| f >= need_kb) {
        return Ok(());
    }
    Err(xpanel_err_detail(
        ErrorCode::PreconditionFailed,
        "there is not enough free disk space",
        &[
            ("stateChanged", json!(false)),
            ("reason", json!("postgresql_space_short")),
            ("needKb", json!(need_kb)),
            ("freeKb", json!(free)),
        ],
    ))
}

/// `dir` and each folder above it are real directories owned by root that no group or other user
/// can write, so nobody else can swap a link into the path the data is copied to.
fn root_owned_chain(dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    dir.is_absolute()
        && dir.ancestors().all(|d| {
            std::fs::symlink_metadata(d)
                .is_ok_and(|m| m.is_dir() && m.uid() == 0 && m.mode() & 0o022 == 0)
        })
}

fn parent(path: &str) -> &str {
    Path::new(path)
        .parent()
        .and_then(Path::to_str)
        .filter(|p| !p.is_empty())
        .unwrap_or("/")
}

/// The cluster answers in `major` from `data`, with every database it served before.
fn pg_proof(
    exec: Arc<LinuxHostExecutor>,
    major: u32,
    data: Option<String>,
    before: Vec<String>,
) -> Verify {
    Box::new(move || {
        Box::pin(async move {
            for _ in 0..40 {
                if let Some(now) = cluster(&exec).await {
                    if now.major != major || data.as_ref().is_some_and(|d| *d != now.data) {
                        return Err(format!(
                            "PostgreSQL {} answers from {}",
                            now.major, now.data
                        ));
                    }
                    let missing: Vec<&String> = before
                        .iter()
                        .filter(|d| !now.databases.contains(d))
                        .collect();
                    if !missing.is_empty() {
                        return Err(format!("databases are missing: {missing:?}"));
                    }
                    return Ok(
                        json!({ "major": now.major, "dataDirectory": now.data, "databases": now.databases.len() }),
                    );
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            Err("PostgreSQL did not answer".to_owned())
        })
    })
}

fn confirmation(o: &serde_json::Map<String, Value>, expected: &str) -> Result<()> {
    if o["confirmation"] == expected {
        Ok(())
    } else {
        Err(rejected(
            "the confirmation does not match",
            "confirmation_required",
        ))
    }
}

/// `POST services/postgresql/version` `{ major, confirmation }`: `pg_upgradecluster` to a newer
/// major after a verified `pg_dumpall`.
pub async fn postgresql_version(state: &AgentAppState, actor: &str, body: &Value) -> Result<Value> {
    let o = exact(body, &["major", "confirmation"])?;
    if state.os.family == OsFamily::Rhel {
        // postgresql-setup --upgrade renames the data directory only partway through, so a fixed
        // plan cannot tell whether a failed upgrade needs the old directory put back.
        return Err(host_gated(
            "on Enterprise Linux xPanel does not run postgresql-setup --upgrade: a failed upgrade there cannot be rolled back by a fixed plan; upgrade the major version on the server",
        ));
    }
    let offered = crate::db_services::postgresql_versions(state).await?;
    let major = o["major"]
        .as_u64()
        .and_then(|m| u32::try_from(m).ok())
        .filter(|m| {
            offered["available"].as_array().is_some_and(|a| {
                a.iter()
                    .any(|x| x.as_str().and_then(|v| v.parse().ok()) == Some(*m))
            })
        })
        .ok_or_else(|| {
            rejected(
                "the repositories do not offer this major version",
                "postgresql_version_not_offered",
            )
        })?;
    confirmation(o, &major.to_string())?;
    let c = running_cluster(state).await?;
    let old = c.major;
    let size = size_kb(state, &c.data).await?;
    // The dump and a second cluster each need about the size of the first.
    assert_room(parent(&c.data), size * 22 / 10 + 1)?;
    let at = stamp(OffsetDateTime::now_utc());
    let dump = format!("{PG_BACKUP_DIR}/pre-version-{at}.sql");
    let conf = format!("/etc/postgresql/{old}/main");
    let kept = |name: &str| format!("{PG_BACKUP_DIR}/pre-version-{at}.{name}");
    let packages = vec![
        format!("postgresql-{major}"),
        format!("postgresql-client-{major}"),
    ];
    let (n, o_major) = (major.to_string(), old.to_string());
    let drop_new = || argv(&["/usr/bin/pg_dropcluster", "--stop", &n, "main"]);
    let copy = |from: &str, to: &str| argv(&["/usr/bin/cp", "-a", "--", from, to]);
    let mut remove = argv(&["/usr/bin/apt-get", "remove", "-y", "-q", "--"]);
    remove.extend(packages.iter().cloned());
    let plan = JobPlan {
        kind: "database.postgresql.version".to_owned(),
        summary: StoredMessage::new(
            "Upgrade PostgreSQL from {from} to {to}",
            json!({ "from": old, "to": major }),
        ),
        account_id: None,
        detail: json!({ "from": old, "to": major, "backup": dump }),
        steps: vec![
            JobStep::new(
                "prepare-backup",
                StoredMessage::new("Prepare the protected backup directory", json!({})),
                argv(&[
                    "/usr/bin/install",
                    "-d",
                    "-m",
                    "0700",
                    "-o",
                    "postgres",
                    "-g",
                    "postgres",
                    "--",
                    PG_BACKUP_DIR,
                ]),
                SHORT,
            ),
            JobStep::new(
                "backup",
                StoredMessage::new("Back up all databases", json!({})),
                argv(&[
                    "/usr/sbin/runuser",
                    "-u",
                    "postgres",
                    "--",
                    "/usr/bin/pg_dumpall",
                    &format!("--port={}", c.port),
                    &format!("--file={dump}"),
                ]),
                LONG,
            ),
            JobStep::new(
                "check-backup",
                StoredMessage::new("Check the backup file", json!({})),
                argv(&[
                    "/usr/bin/grep",
                    "-qF",
                    "--",
                    "PostgreSQL database cluster dump complete",
                    &dump,
                ]),
                LONG,
            ),
            // pg_upgradecluster moves the old cluster to another port and to manual start;
            // these copies take that back on a rollback.
            JobStep::new(
                "keep-config",
                StoredMessage::new("Keep the server settings", json!({})),
                copy(&format!("{conf}/postgresql.conf"), &kept("postgresql.conf")),
                SHORT,
            ),
            JobStep::new(
                "keep-start",
                StoredMessage::new("Keep the start setting", json!({})),
                copy(&format!("{conf}/start.conf"), &kept("start.conf")),
                SHORT,
            ),
            JobStep::new(
                "install",
                StoredMessage::new("Install the new version", json!({})),
                install_argv(false, &packages),
                LONG,
            )
            .with_env(PACKAGE_ENV),
            // The package creates an empty cluster that pg_upgradecluster must not find; a host
            // set not to create one exits 1 here.
            JobStep::new(
                "drop-empty",
                StoredMessage::new("Remove the empty new cluster", json!({})),
                drop_new(),
                SHORT,
            )
            .with_ok_codes(&[0, 1]),
            JobStep::new(
                "upgrade",
                StoredMessage::new("Upgrade the cluster", json!({})),
                argv(&["/usr/bin/pg_upgradecluster", "-v", &n, &o_major, "main"]),
                LONG,
            ),
            JobStep::new(
                "start",
                StoredMessage::new("Start the service", json!({})),
                systemctl("start", &format!("postgresql@{major}-main.service")),
                SHORT,
            ),
        ],
        on_failure: vec![
            JobStep::new(
                "rollback-drop",
                StoredMessage::new("Remove the new cluster", json!({})),
                drop_new(),
                SHORT,
            )
            .with_ok_codes(&[0, 1])
            .after("install"),
            JobStep::new(
                "rollback-config",
                StoredMessage::new("Put the server settings back", json!({})),
                copy(&kept("postgresql.conf"), &format!("{conf}/postgresql.conf")),
                SHORT,
            )
            .after("upgrade"),
            JobStep::new(
                "rollback-start-conf",
                StoredMessage::new("Put the start setting back", json!({})),
                copy(&kept("start.conf"), &format!("{conf}/start.conf")),
                SHORT,
            )
            .after("upgrade"),
            JobStep::new(
                "rollback-remove",
                StoredMessage::new("Remove the new version", json!({})),
                remove,
                LONG,
            )
            .with_env(PACKAGE_ENV)
            .after("install"),
            JobStep::new(
                "rollback-reload",
                StoredMessage::new("Reload the service manager", json!({})),
                argv(&["/usr/bin/systemctl", "daemon-reload"]),
                SHORT,
            )
            .after("install"),
            JobStep::new(
                "rollback-start",
                StoredMessage::new("Start the service", json!({})),
                systemctl("start", &format!("postgresql@{old}-main.service")),
                SHORT,
            )
            .after("install"),
        ],
        verify: Some(pg_proof(state.executor.clone(), major, None, c.databases)),
    };
    Ok(job_reply(&state.jobs.submit(plan, actor).await?))
}

const DROP_IN_DIR: &str = "/etc/systemd/system/postgresql.service.d";
const DROP_IN: &str = "/etc/systemd/system/postgresql.service.d/90-xpanel-data.conf";

pub fn drop_in(data: &str) -> String {
    format!(
        "# Managed by xPanel: PostgreSQL data directory\n[Service]\nEnvironment=PGDATA={data}\n"
    )
}

/// The steps that point the server at `data`: `pg_conftool` on Debian, a unit drop-in on EL.
fn point(rhel: bool, major: u32, data: &str, prefix: &str) -> Vec<JobStep> {
    let id = |s: &str| -> &'static str {
        match (prefix, s) {
            ("", "point") => "point",
            ("", "point-dir") => "point-dir",
            ("", "point-reload") => "point-reload",
            (_, "point") => "rollback-point",
            (_, "point-dir") => "rollback-point-dir",
            _ => "rollback-point-reload",
        }
    };
    if !rhel {
        return vec![JobStep::new(
            id("point"),
            StoredMessage::new("Point the server at the data directory", json!({})),
            argv(&[
                "/usr/bin/pg_conftool",
                &major.to_string(),
                "main",
                "set",
                "data_directory",
                data,
            ]),
            SHORT,
        )];
    }
    vec![
        JobStep::new(
            id("point-dir"),
            StoredMessage::new("Prepare the service setting", json!({})),
            argv(&["/usr/bin/install", "-d", "-m", "0755", "--", DROP_IN_DIR]),
            SHORT,
        ),
        JobStep::new(
            id("point"),
            StoredMessage::new("Point the server at the data directory", json!({})),
            argv(&["/usr/bin/tee", "--", DROP_IN]),
            SHORT,
        )
        .with_stdin(drop_in(data).into_bytes()),
        JobStep::new(
            id("point-reload"),
            StoredMessage::new("Reload the service manager", json!({})),
            argv(&["/usr/bin/systemctl", "daemon-reload"]),
            SHORT,
        ),
    ]
}

/// `POST services/postgresql/data-directory` `{ target, confirmation }`: the cluster stops, its
/// directory is copied and compared file by file, and it starts from the copy. The original
/// stays until an operator removes it.
pub async fn postgresql_data_directory(
    state: &AgentAppState,
    actor: &str,
    body: &Value,
) -> Result<Value> {
    let o = exact(body, &["target", "confirmation"])?;
    let c = running_cluster(state).await?;
    let data = c.data.clone();
    let target = o["target"]
        .as_str()
        .filter(|t| {
            data_path_ok(t)
                && *t != data
                && !t.starts_with(&format!("{data}/"))
                && !data.starts_with(&format!("{t}/"))
        })
        .ok_or_else(|| {
            rejected(
                "choose an absolute path outside the current data directory",
                "postgresql_target_rejected",
            )
        })?
        .to_owned();
    confirmation(o, &target)?;
    if std::fs::symlink_metadata(&target).is_ok() {
        return Err(precondition(
            "the target already exists",
            "postgresql_target_exists",
        ));
    }
    use std::os::unix::fs::PermissionsExt;
    if !std::fs::metadata(parent(&target))
        .is_ok_and(|m| m.is_dir() && m.permissions().mode() & 0o001 != 0)
    {
        return Err(precondition(
            "the parent directory must exist and let the postgres user through",
            "postgresql_target_parent_closed",
        ));
    }
    if !root_owned_chain(Path::new(parent(&target))) {
        return Err(precondition(
            "every folder above the target must belong to root and be writable by root only",
            "postgresql_target_parent_unsafe",
        ));
    }
    let size = size_kb(state, &data).await?;
    assert_room(parent(&target), size * 11 / 10 + 1)?;
    let rhel = state.os.family == OsFamily::Rhel;
    let unit = if rhel {
        "postgresql.service".to_owned()
    } else {
        format!("postgresql@{}-main.service", c.major)
    };
    let mut steps = vec![
        JobStep::new(
            "stop",
            StoredMessage::new("Stop the service", json!({})),
            systemctl("stop", &unit),
            SHORT,
        ),
        JobStep::new(
            "copy",
            StoredMessage::new("Copy the data directory", json!({})),
            argv(&["/usr/bin/cp", "-a", "--", &data, &target]),
            LONG,
        ),
        JobStep::new(
            "compare",
            StoredMessage::new("Compare every file", json!({})),
            argv(&[
                "/usr/bin/diff",
                "-r",
                "--no-dereference",
                "--",
                &data,
                &target,
            ]),
            LONG,
        ),
    ];
    if rhel && Path::new("/sys/fs/selinux/enforce").exists() {
        steps.push(
            JobStep::new(
                "context-rule",
                StoredMessage::new("Label the new data directory", json!({})),
                argv(&[
                    "/usr/sbin/semanage",
                    "fcontext",
                    "-a",
                    "-t",
                    "postgresql_db_t",
                    &format!("{target}(/.*)?"),
                ]),
                SHORT,
            )
            .with_ok_codes(&[0, 1]),
        );
        steps.push(JobStep::new(
            "context",
            StoredMessage::new("Label the new data directory", json!({})),
            argv(&["/usr/sbin/restorecon", "-R", "--", &target]),
            LONG,
        ));
    }
    steps.extend(point(rhel, c.major, &target, ""));
    steps.push(JobStep::new(
        "start",
        StoredMessage::new("Start the service", json!({})),
        systemctl("start", &unit),
        SHORT,
    ));
    let mut on_failure = vec![
        JobStep::new(
            "rollback-stop",
            StoredMessage::new("Stop the service", json!({})),
            systemctl("stop", &unit),
            SHORT,
        )
        .after("point"),
    ];
    on_failure.extend(
        point(rhel, c.major, &data, "rollback")
            .into_iter()
            .map(|s| s.after("point")),
    );
    on_failure.push(
        JobStep::new(
            "rollback-start",
            StoredMessage::new("Start the service", json!({})),
            systemctl("start", &unit),
            SHORT,
        )
        .after("stop"),
    );
    // The copy goes only once the original runs again: recovery stops at its first failure.
    on_failure.push(
        JobStep::new(
            "rollback-discard",
            StoredMessage::new("Remove the failed copy", json!({})),
            argv(&["/usr/bin/rm", "-rf", "--", &target]),
            LONG,
        )
        .after("copy"),
    );
    let plan = JobPlan {
        kind: "database.postgresql.data_directory".to_owned(),
        summary: StoredMessage::new(
            "Move the PostgreSQL data directory to {path}",
            json!({ "path": target }),
        ),
        account_id: None,
        detail: json!({ "from": data, "to": target }),
        steps,
        on_failure,
        verify: Some(pg_proof(
            state.executor.clone(),
            c.major,
            Some(target.clone()),
            c.databases,
        )),
    };
    Ok(job_reply(&state.jobs.submit(plan, actor).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_argv_pin_exact_versions() {
        let names = vec!["redis-server".to_owned(), "redis-tools".to_owned()];
        assert_eq!(
            install_argv(false, &specs(false, &names, "5:7.0.15-1")),
            [
                "/usr/bin/apt-get",
                "install",
                "-y",
                "-q",
                "--allow-downgrades",
                "--no-install-recommends",
                "-o",
                "Dpkg::Options::=--force-confdef",
                "-o",
                "Dpkg::Options::=--force-confold",
                "--",
                "redis-server=5:7.0.15-1",
                "redis-tools=5:7.0.15-1"
            ]
        );
        assert_eq!(
            fetch_argv(
                true,
                &specs(true, &["redis".to_owned()], "7.2.4-1.el9"),
                true
            ),
            [
                "/usr/bin/dnf",
                "-y",
                "-q",
                "--downloadonly",
                "reinstall",
                "--",
                "redis-7.2.4-1.el9"
            ]
        );
        assert!(version_ok("5:7.0.15-1~deb12u1"));
        assert!(!version_ok("-o"));
        assert!(!version_ok("7.0 x"));
    }

    #[test]
    fn data_paths_are_reviewed() {
        for ok in [
            "/var/lib/postgresql/16/main",
            "/var/lib/pgsql/data",
            "/srv/postgresql",
            "/data/pg/main-2",
        ] {
            assert!(data_path_ok(ok), "{ok}");
        }
        for bad in [
            "/srv",
            "/srv/../etc",
            "/srv/.hidden",
            "/var/lib/xpanel/pg",
            "/etc/pg",
            "/srv/Pg",
            "srv/pg",
            "/srv/a b",
        ] {
            assert!(!data_path_ok(bad), "{bad}");
        }
        assert_eq!(parent("/srv/postgresql"), "/srv");
        assert_eq!(
            key_counts("# Keyspace\r\ndb0:keys=5,expires=2,avg_ttl=0\r\ndb3:keys=1,expires=0\r\n"),
            (6, 2)
        );
        assert!(drop_in("/srv/pg").ends_with("Environment=PGDATA=/srv/pg\n"));
    }

    #[test]
    fn a_move_target_sits_under_root_owned_folders_only() {
        assert!(root_owned_chain(Path::new("/")));
        assert!(root_owned_chain(Path::new("/usr/lib")));
        // World-writable (sticky) /tmp, and a folder of the test user under it.
        assert!(!root_owned_chain(Path::new("/tmp")));
        assert!(!root_owned_chain(&std::env::temp_dir().join("x")));
        assert!(!root_owned_chain(Path::new("/srv/../tmp")));
        assert!(!root_owned_chain(Path::new("relative")));
    }

    #[test]
    fn el_moves_point_through_a_drop_in_and_debian_through_pg_conftool() {
        let debian = point(false, 16, "/srv/pg", "");
        assert_eq!(debian.len(), 1);
        assert_eq!(
            debian[0].argv,
            [
                "/usr/bin/pg_conftool",
                "16",
                "main",
                "set",
                "data_directory",
                "/srv/pg"
            ]
        );
        let el = point(true, 16, "/var/lib/pgsql/data", "rollback");
        let ids: Vec<&str> = el.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "rollback-point-dir",
                "rollback-point",
                "rollback-point-reload"
            ]
        );
        assert_eq!(el[1].argv, ["/usr/bin/tee", "--", DROP_IN]);
        assert_eq!(
            el[1].stdin.as_deref(),
            Some(drop_in("/var/lib/pgsql/data").as_bytes())
        );
    }
}
