//! WHM containers: the host engines and every account's rootless Podman store.
//!
//! The host engines (Docker and Podman as root) are read, and one observed container can be
//! started, stopped or restarted. An account's store is reached only as that account: each Podman
//! command runs through `systemd-run` with the account's uid, gid and slice, the runtime
//! directory its container units use, and its home as the only visible home, so nothing here can
//! reach another account's store. Engine changes run as host jobs that verify by reading the
//! engine again; stacks are saved state that the compiler turns into units. Every request is
//! root's (the agent's `/host/software/*` gate) and is checked against the revision it observed.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value, json};
use xpanel_core::{AccountStatus, ErrorCode, Limit, Result, StoredMessage, XpanelError};

use crate::account_runtime::{
    CONTAINER_START_SECS, CONTAINERS_FEATURE, PODMAN, RegistryLogin, RuntimeRegistry, WRITES,
    clear_unit, container_image_host, container_runtime_dir, container_unit, feature_disabled,
    is_login_name, is_name, is_registry_host, parse_unit_states, read_podman_facts, read_registry,
    read_unit_states, reset_failed, state_name, systemctl, used_ports, write_registry,
};
use crate::crypto_util::sha256_hex;
use crate::ctr_compose::{
    MAX_NETWORKS, MAX_NOTES, MAX_STACKS, MAX_YAML, Restart, StackLimits, StackRecord,
    parse_compose_services, parse_stack_env, service_container, stack_folder, stack_images,
    stack_ports, stack_units, stack_volumes,
};
use crate::ctr_policy::{
    CtrPolicy, REGISTRIES_CONF, assert_trusted_image, is_trusted_image, parse_policy,
    policy_revision, read_policy, write_policy,
};
use crate::dns_host::HostRun;
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::{CommandResult, LinuxHostExecutor};
use crate::host_jobs::{JobPlan, JobStep, Verify};
use crate::ports::{AccountRecord, LiveEventScope, StateSnapshot, now_iso_millis_utc, now_iso_utc};
use crate::routes::AgentAppState;

pub const DOCKER: &str = "/usr/bin/docker";
const SYSTEMD_RUN: &str = "/usr/bin/systemd-run";
const SYSTEMCTL: &str = "/usr/bin/systemctl";
const JOURNALCTL: &str = "/usr/bin/journalctl";
const MAX_OUTPUT: usize = 2 * 1024 * 1024;
const STOP_SECONDS: &str = "30";
const JOURNAL_TAIL: [&str; 5] = [
    "--lines=400",
    "--no-pager",
    "--output=short-iso",
    "--utc",
    "--quiet",
];

static ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9a-f]{64}$").unwrap());
static NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$").unwrap());
static IMAGE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._/:@-]{0,254}$").unwrap());
static STATUS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9 ():.,+-]{1,80}$").unwrap());
static PORT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:[0-9A-Fa-f.:\[\]]{0,45}:)?(?:[0-9]{1,5}(?:-[0-9]{1,5})?->)?[0-9]{1,5}(?:-[0-9]{1,5})?/(?:tcp|udp|sctp)$").unwrap()
});
static WORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._/:@+-]*$").unwrap());
static VERSION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[0-9]+\.[0-9]+(?:\.[0-9]+)?(?:[-+~][A-Za-z0-9.+~-]{1,40})?$").unwrap()
});
static STAT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9 .,/%:+()-]{1,64}$").unwrap());
static COMMIT_TAG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^localhost/[a-z0-9]+(?:[._-][a-z0-9]+)*:[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}$")
        .unwrap()
});
static HOME_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[A-Za-z0-9_][A-Za-z0-9._+-]{0,127}(?:/[A-Za-z0-9_][A-Za-z0-9._+-]{0,127}){0,7}$")
        .unwrap()
});
static VOLUME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9_.-]{0,127}$").unwrap());
static LABEL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9._-]{0,62}=[A-Za-z0-9 ._:/-]{0,128}$").unwrap());
/// tmpfs volumes only: a `device=` option would bind a host path into the store.
static VOLUME_OPTION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:type=tmpfs|o=(?:size=[0-9]{1,6}[kmg]?|mode=[0-7]{3,4}|uid=[0-9]{1,7}|gid=[0-9]{1,7})(?:,(?:size=[0-9]{1,6}[kmg]?|mode=[0-7]{3,4}|uid=[0-9]{1,7}|gid=[0-9]{1,7})){0,3})$").unwrap()
});
static SEARCH_TERM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9._/-]{0,127}$").unwrap());

fn unchanged(code: ErrorCode, message: impl Into<String>, reason: Option<&str>) -> XpanelError {
    let mut pairs = vec![("stateChanged", json!(false))];
    if let Some(r) = reason {
        pairs.push(("reason", json!(r)));
    }
    xpanel_err_detail(code, message, &pairs)
}

fn sha(v: &Value) -> String {
    sha256_hex(v.to_string().as_bytes())
}

/// Log text as lines: the last 400, each at most 2000 chars, control characters blanked.
fn log_lines(text: &str) -> Vec<String> {
    let lines: Vec<&str> = text.split('\n').filter(|l| !l.is_empty()).collect();
    lines[lines.len().saturating_sub(400)..]
        .iter()
        .map(|l| {
            l.chars()
                .take(2000)
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect()
        })
        .collect()
}

// ---------------------------------------------------------------- engine grammar and output

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    Podman,
    Docker,
}

impl Engine {
    const ALL: [Engine; 2] = [Engine::Podman, Engine::Docker];

    pub fn name(self) -> &'static str {
        match self {
            Self::Podman => "podman",
            Self::Docker => "docker",
        }
    }

    fn binary(self) -> &'static str {
        match self {
            Self::Podman => PODMAN,
            Self::Docker => DOCKER,
        }
    }

    fn parse(v: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|e| e.name() == v)
    }
}

/// podman(1) documents `--format json`; docker(1) one `{{json .}}` value per line.
fn read_args(engine: Engine, read: &str) -> &'static [&'static str] {
    const J: &str = "{{json .}}";
    match (engine, read) {
        (Engine::Podman, "version") => &["version", "--format", "json"],
        (Engine::Podman, "containers") => &["ps", "--all", "--format", "json"],
        (Engine::Podman, "images") => &["images", "--format", "json"],
        (Engine::Podman, "networks") => &["network", "ls", "--format", "json"],
        (Engine::Podman, "volumes") => &["volume", "ls", "--format", "json"],
        (Engine::Podman, "info") => &["info", "--format", "json"],
        (Engine::Podman, "stats") => &["stats", "--all", "--no-stream", "--format", "json"],
        (Engine::Podman, "dangling") => &[
            "volume",
            "ls",
            "--filter",
            "dangling=true",
            "--format",
            "json",
        ],
        (Engine::Docker, "version") => &["version", "--format", J],
        (Engine::Docker, "containers") => &["ps", "--all", "--no-trunc", "--format", J],
        (Engine::Docker, "images") => &["images", "--no-trunc", "--format", J],
        (Engine::Docker, "networks") => &["network", "ls", "--no-trunc", "--format", J],
        (Engine::Docker, "volumes") => &["volume", "ls", "--format", J],
        (Engine::Docker, "info") => &["info", "--format", J],
        (Engine::Docker, "stats") => &["stats", "--all", "--no-stream", "--format", J],
        _ => &[],
    }
}

fn strings(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

/// A root read of a host engine.
pub fn engine_read_argv(engine: Engine, read: &str) -> Vec<String> {
    let mut argv = vec![engine.binary().to_owned()];
    argv.extend(strings(read_args(engine, read)));
    argv
}

/// `start`, `stop` or `restart` of one observed full container id; a stop waits 30 s.
pub fn engine_action_argv(engine: Engine, action: &str, id: &str) -> Option<Vec<String>> {
    if !matches!(action, "start" | "stop" | "restart") || !ID.is_match(id) {
        return None;
    }
    let mut argv = vec![engine.binary().to_owned(), action.to_owned()];
    if action != "start" {
        argv.extend(["--time".to_owned(), STOP_SECONDS.to_owned()]);
    }
    argv.extend(["--".to_owned(), id.to_owned()]);
    Some(argv)
}

fn documents(engine: Engine, stdout: &str, limit: usize) -> Option<Vec<Map<String, Value>>> {
    if stdout.len() > MAX_OUTPUT || stdout.contains('\0') {
        return None;
    }
    let rows: Vec<Value> = match engine {
        Engine::Podman if stdout.trim().is_empty() => Vec::new(),
        Engine::Podman => serde_json::from_str(stdout).ok()?,
        Engine::Docker => stdout
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(serde_json::from_str)
            .collect::<std::result::Result<_, _>>()
            .ok()?,
    };
    if rows.len() > limit {
        return None;
    }
    rows.into_iter()
        .map(|r| match r {
            Value::Object(o) => Some(o),
            _ => None,
        })
        .collect()
}

fn single(engine: Engine, stdout: &str) -> Option<Map<String, Value>> {
    match engine {
        Engine::Podman => serde_json::from_str::<Value>(stdout)
            .ok()
            .filter(|_| stdout.len() <= MAX_OUTPUT)?
            .as_object()
            .cloned(),
        Engine::Docker => documents(engine, stdout, 1)?.into_iter().next(),
    }
}

fn word(v: &Value, max: usize) -> Option<String> {
    v.as_str()
        .filter(|s| !s.is_empty() && s.len() <= max && WORD.is_match(s))
        .map(str::to_owned)
}

pub fn parse_version(engine: Engine, stdout: &str) -> Option<String> {
    let v = single(engine, stdout)?;
    // docker-version(1): no Server section means the daemon is unreachable; podman is daemonless.
    let source = if engine == Engine::Docker {
        v.get("Server")?
    } else {
        v.get("Client")?
    };
    source["Version"]
        .as_str()
        .filter(|s| VERSION.is_match(s))
        .map(str::to_owned)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerRow {
    pub id: String,
    pub name: String,
    pub image: String,
    pub state: String,
    pub status: String,
    pub ports: Vec<String>,
}

impl ContainerRow {
    fn view(&self) -> Value {
        json!({ "id": self.id, "name": self.name, "image": self.image, "state": self.state, "status": self.status, "ports": self.ports })
    }
}

fn podman_ports(raw: Option<&Value>) -> Option<Vec<String>> {
    let list = match raw {
        None | Some(Value::Null) => return Some(Vec::new()),
        Some(Value::Array(a)) if a.len() <= 64 => a,
        _ => return None,
    };
    list.iter()
        .map(|p| {
            // Podman 3 names the keys of a port in another way.
            let get = |key: &str, podman3: &str| p.get(key).or_else(|| p.get(podman3));
            let host = match get("host_ip", "hostIP").and_then(Value::as_str) {
                None | Some("") => "0.0.0.0",
                Some(h) => h,
            };
            let port = |v: Option<&Value>| v.and_then(Value::as_u64).filter(|n| *n <= 65535);
            let range = match p.get("range") {
                None => 1,
                Some(r) => r.as_u64().filter(|r| (1..=65535).contains(r))?,
            };
            let protocol = p.get("protocol").and_then(Value::as_str)?;
            if !matches!(protocol, "tcp" | "udp" | "sctp")
                || host.len() > 45
                || !host
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() || matches!(b, b'.' | b':'))
            {
                return None;
            }
            let span = |start: u64| {
                if range == 1 {
                    start.to_string()
                } else {
                    format!("{start}-{}", start + range - 1)
                }
            };
            let host_port = port(get("host_port", "hostPort"))?;
            let container_port = port(get("container_port", "containerPort"))?;
            let host_text = if host.contains(':') {
                format!("[{host}]")
            } else {
                host.to_owned()
            };
            let text = if host_port > 0 {
                format!(
                    "{host_text}:{}->{}/{protocol}",
                    span(host_port),
                    span(container_port)
                )
            } else {
                format!("{}/{protocol}", span(container_port))
            };
            PORT.is_match(&text).then_some(text)
        })
        .collect()
}

fn docker_ports(raw: Option<&Value>) -> Option<Vec<String>> {
    match raw {
        None => Some(Vec::new()),
        Some(Value::String(s)) if s.is_empty() => Some(Vec::new()),
        Some(Value::String(s)) if s.len() <= 4096 => {
            let list: Vec<String> = s.split(", ").map(str::to_owned).collect();
            (list.len() <= 64 && list.iter().all(|p| PORT.is_match(p))).then_some(list)
        }
        _ => None,
    }
}

pub fn parse_containers(engine: Engine, stdout: &str) -> Option<Vec<ContainerRow>> {
    const STATES: [&str; 12] = [
        "created",
        "configured",
        "initialized",
        "running",
        "paused",
        "restarting",
        "stopping",
        "stopped",
        "exited",
        "removing",
        "dead",
        "unknown",
    ];
    let mut ids = BTreeSet::new();
    let mut rows = documents(engine, stdout, 500)?
        .into_iter()
        .map(|r| {
            let id = r
                .get(if engine == Engine::Podman { "Id" } else { "ID" })?
                .as_str()?;
            let name = match engine {
                Engine::Podman => r.get("Names")?.as_array()?.first()?.as_str()?.to_owned(),
                Engine::Docker => r.get("Names")?.as_str()?.split(',').next()?.to_owned(),
            };
            let state = r.get("State")?.as_str()?.to_ascii_lowercase();
            let image = r.get("Image")?.as_str()?;
            let status = r.get("Status")?.as_str()?;
            if !ID.is_match(id)
                || !ids.insert(id.to_owned())
                || !NAME.is_match(&name)
                || !IMAGE.is_match(image)
                || !STATES.contains(&state.as_str())
                || !STATUS.is_match(status)
            {
                return None;
            }
            let ports = match engine {
                Engine::Podman => podman_ports(r.get("Ports"))?,
                Engine::Docker => docker_ports(r.get("Ports"))?,
            };
            Some(ContainerRow {
                id: id.to_owned(),
                name,
                image: image.to_owned(),
                state,
                status: status.to_owned(),
                ports,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    rows.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    Some(rows)
}

/// `{id, tags, size}` per image, tagged images first.
pub fn parse_images(engine: Engine, stdout: &str) -> Option<Vec<Value>> {
    let mut out: Vec<(String, Vec<String>, Option<String>)> = Vec::new();
    for r in documents(engine, stdout, 1000)? {
        let raw = r
            .get(if engine == Engine::Podman { "Id" } else { "ID" })?
            .as_str()?;
        let id = raw.strip_prefix("sha256:").unwrap_or(raw).to_owned();
        if !ID.is_match(&id) {
            return None;
        }
        let (tags, size) = match engine {
            Engine::Podman => {
                if out.iter().any(|x| x.0 == id) {
                    return None;
                }
                // Podman 3 has the names of an image in `Names` alone.
                let tags = match r
                    .get("RepoTags")
                    .filter(|t| !t.is_null())
                    .or(r.get("Names"))
                {
                    None | Some(Value::Null) => Vec::new(),
                    Some(Value::Array(a)) => {
                        a.iter().map(|t| word(t, 255)).collect::<Option<Vec<_>>>()?
                    }
                    _ => return None,
                };
                let size = r
                    .get("Size")
                    .and_then(Value::as_u64)
                    .map(|b| format!("{:.1} MB", b as f64 / 1e6));
                (tags, size)
            }
            Engine::Docker => {
                let repo = r.get("Repository").and_then(Value::as_str).unwrap_or("");
                let tag = r.get("Tag").and_then(Value::as_str).unwrap_or("");
                // docker-images(1): an untagged image reports <none>.
                let tags = if repo == "<none>" || tag == "<none>" {
                    Vec::new()
                } else {
                    vec![word(&json!(format!("{repo}:{tag}")), 255)?]
                };
                let size = r
                    .get("Size")
                    .and_then(Value::as_str)
                    .filter(|s| s.len() <= 32 && STAT.is_match(s))
                    .map(str::to_owned);
                (tags, size)
            }
        };
        match out.iter_mut().find(|x| x.0 == id) {
            Some(row) => {
                for t in tags {
                    if !row.1.contains(&t) {
                        row.1.push(t);
                    }
                }
                if row.1.len() > 32 {
                    return None;
                }
            }
            None => out.push((id, tags, size)),
        }
    }
    out.sort_by(|a, b| {
        a.1.is_empty()
            .cmp(&b.1.is_empty())
            .then(a.1.first().cmp(&b.1.first()))
            .then(a.0.cmp(&b.0))
    });
    Some(
        out.into_iter()
            .map(|(id, tags, size)| json!({ "id": id, "tags": tags, "size": size }))
            .collect(),
    )
}

/// The host engines' `{id, name, driver}` networks.
pub fn parse_host_networks(engine: Engine, stdout: &str) -> Option<Vec<Value>> {
    let mut ids = BTreeSet::new();
    let mut rows = documents(engine, stdout, 200)?
        .into_iter()
        .map(|r| {
            let (id, name, driver) = match engine {
                Engine::Podman => (r.get("id")?, r.get("name")?, r.get("driver")?),
                Engine::Docker => (r.get("ID")?, r.get("Name")?, r.get("Driver")?),
            };
            let id = id.as_str()?;
            let ok = (12..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit());
            if !ok || !ids.insert(id.to_owned()) {
                return None;
            }
            Some((
                word(name, 128)?,
                json!({ "id": id, "name": word(name, 128)?, "driver": word(driver, 64)? }),
            ))
        })
        .collect::<Option<Vec<_>>>()?;
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    Some(rows.into_iter().map(|r| r.1).collect())
}

/// An account store's `{name, driver, subnets}` networks; CNI and netavark share only these.
pub fn parse_scope_networks(stdout: &str) -> Option<Vec<Value>> {
    let mut rows = documents(Engine::Podman, stdout, 200)?
        .into_iter()
        .map(|r| {
            let name = r
                .get("name")
                .or_else(|| r.get("Name"))?
                .as_str()
                .filter(|n| !n.is_empty() && n.len() <= 128)?
                .to_owned();
            let subnets: Vec<String> = r
                .get("subnets")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|s| s.get("subnet").and_then(Value::as_str))
                        .take(8)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            let driver = r
                .get("driver")
                .and_then(Value::as_str)
                .map(|d| d.chars().take(64).collect::<String>());
            Some(json!({ "name": name, "driver": driver, "subnets": subnets }))
        })
        .collect::<Option<Vec<_>>>()?;
    rows.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Some(rows)
}

pub fn parse_volumes(engine: Engine, stdout: &str) -> Option<Vec<Value>> {
    let mut names = BTreeSet::new();
    let mut rows = documents(engine, stdout, 1000)?
        .into_iter()
        .map(|r| {
            let name = word(r.get("Name")?, 255)?;
            let driver = word(r.get("Driver")?, 64)?;
            names
                .insert(name.clone())
                .then(|| json!({ "name": name, "driver": driver }))
        })
        .collect::<Option<Vec<_>>>()?;
    rows.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Some(rows)
}

pub fn parse_info(engine: Engine, stdout: &str) -> Option<Value> {
    let v = single(engine, stdout)?;
    let optional = |x: Option<&Value>| match x {
        None | Some(Value::Null) => Some(Value::Null),
        Some(Value::String(s)) if s.is_empty() => Some(Value::Null),
        Some(x) => word(x, 64).map(Value::String),
    };
    let words = |a: &[Value]| -> Option<Vec<String>> {
        (a.len() <= 32)
            .then(|| a.iter().map(|x| word(x, 253)).collect())
            .flatten()
    };
    match engine {
        Engine::Podman => {
            let host = v.get("host")?.as_object()?;
            let store = v.get("store")?.as_object()?;
            let cgroup = match host.get("cgroupVersion").and_then(Value::as_str) {
                Some("v2") => json!("2"),
                Some("v1") => json!("1"),
                _ => Value::Null,
            };
            let search = v
                .get("registries")
                .and_then(|r| r.get("search"))
                .and_then(Value::as_array)
                .map(|a| words(a))
                .unwrap_or(Some(Vec::new()))?;
            Some(json!({
                "runtime": optional(host.get("ociRuntime").and_then(|r| r.get("name")))?,
                "storageDriver": optional(store.get("graphDriverName"))?,
                "cgroupVersion": cgroup,
                "rootless": host.get("security").and_then(|s| s.get("rootless")).and_then(Value::as_bool),
                "registries": search,
            }))
        }
        Engine::Docker => {
            let security = v
                .get("SecurityOptions")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let indexes: Vec<Value> = v
                .get("RegistryConfig")
                .and_then(|r| r.get("IndexConfigs"))
                .and_then(Value::as_object)
                .map(|o| o.keys().map(|k| json!(k)).collect())
                .unwrap_or_default();
            if security.len() > 32 {
                return None;
            }
            let cgroup = match v.get("CgroupVersion").and_then(Value::as_str) {
                Some("2") => json!("2"),
                Some("1") => json!("1"),
                _ => Value::Null,
            };
            Some(json!({
                "runtime": optional(v.get("DefaultRuntime"))?,
                "storageDriver": optional(v.get("Driver"))?,
                "cgroupVersion": cgroup,
                "rootless": security.iter().any(|s| s == "name=rootless"),
                "registries": words(&indexes)?,
            }))
        }
    }
}

/// podman-stats(1) / docker-stats(1); a stopped container reports zero use, never its last sample.
pub fn parse_stats(
    engine: Engine,
    stdout: &str,
    containers: &[ContainerRow],
) -> Option<Vec<Value>> {
    let rows = documents(engine, stdout, 1000)?;
    let text = |r: Option<&Map<String, Value>>, keys: [&str; 2], zero: &str| -> String {
        r.and_then(|r| keys.iter().find_map(|k| r.get(*k)?.as_str()))
            .filter(|s| STAT.is_match(s) && !s.trim().trim_matches(['-', ' ', '/']).is_empty())
            .unwrap_or(zero)
            .to_owned()
    };
    Some(
        containers
            .iter()
            .map(|c| {
                let row = (c.state == "running")
                    .then(|| {
                        rows.iter().find(|r| {
                            ["name", "Name"]
                                .iter()
                                .any(|k| r.get(*k).and_then(Value::as_str) == Some(c.name.as_str()))
                        })
                    })
                    .flatten();
                json!({ "name": c.name, "engine": engine.name(), "state": c.state, "id": c.id,
                    "cpu": text(row, ["cpu_percent", "CPUPerc"], "0.00%"),
                    "memory": text(row, ["mem_usage", "MemUsage"], "0B"),
                    "network": text(row, ["net_io", "NetIO"], "0B / 0B") })
            })
            .collect(),
    )
}

fn idle_stats(engine: Engine, containers: &[ContainerRow]) -> Vec<Value> {
    containers
        .iter()
        .map(|c| {
            let running = c.state == "running";
            let or = |idle: &str| if running { "Not read" } else { idle }.to_owned();
            json!({ "name": c.name, "engine": engine.name(), "state": c.state, "id": c.id,
                "cpu": or("0.00%"), "memory": or("0B"), "network": or("0B / 0B") })
        })
        .collect()
}

/// The facts of one `inspect` object; the environment is never read, it can hold secrets.
pub fn parse_inspect(stdout: &str) -> Option<Value> {
    let v: Value = serde_json::from_str(stdout).ok()?;
    let c = v
        .as_array()
        .filter(|a| a.len() == 1)?
        .first()?
        .as_object()?;
    let state = c.get("State")?.as_object()?;
    let id = c.get("Id")?.as_str().filter(|i| ID.is_match(i))?;
    let empty = Map::new();
    let net = c
        .get("NetworkSettings")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let networks = net.get("Networks").and_then(Value::as_object);
    let mut ports = Vec::new();
    if let Some(map) = net.get("Ports").and_then(Value::as_object) {
        for (inner, bindings) in map {
            match bindings.as_array().filter(|b| !b.is_empty()) {
                Some(list) => ports.extend(list.iter().filter_map(Value::as_object).map(|b| {
                    let ip = b
                        .get("HostIp")
                        .or_else(|| b.get("HostIP"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("0.0.0.0");
                    let port = b.get("HostPort").and_then(Value::as_str).unwrap_or("");
                    format!("{ip}:{port}->{inner}")
                })),
                None => ports.push(inner.clone()),
            }
        }
    }
    let mut ips: Vec<String> = Vec::new();
    for ip in std::iter::once(net.get("IPAddress"))
        .chain(
            networks
                .into_iter()
                .flat_map(|n| n.values().map(|x| x.get("IPAddress"))),
        )
        .flatten()
        .filter_map(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        if !ips.iter().any(|x| x == ip) {
            ips.push(ip.to_owned());
        }
    }
    let cut = |s: &str, n: usize| s.chars().take(n).collect::<String>();
    let mounts: Vec<Value> = c
        .get("Mounts")
        .and_then(Value::as_array)
        .map(|m| {
            m.iter()
                .filter_map(Value::as_object)
                .take(64)
                .map(|m| {
                    let s = |k: &str| m.get(k).and_then(Value::as_str);
                    json!({ "type": cut(s("Type").unwrap_or("bind"), 32),
                        "source": cut(s("Name").or_else(|| s("Source")).unwrap_or(""), 1024),
                        "target": cut(s("Destination").unwrap_or(""), 1024),
                        "readOnly": m.get("RW") == Some(&json!(false)) })
                })
                .collect()
        })
        .unwrap_or_default();
    let image = c
        .get("ImageName")
        .or_else(|| c.get("Config").and_then(|x| x.get("Image")))
        .or_else(|| c.get("Image"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let restart = c
        .get("HostConfig")
        .and_then(|h| h.get("RestartPolicy"))
        .and_then(|r| r.get("Name"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    Some(json!({
        "id": id,
        "name": cut(c.get("Name").and_then(Value::as_str).unwrap_or("").trim_start_matches('/'), 128),
        "image": cut(image, 255),
        "state": cut(state.get("Status").and_then(Value::as_str).unwrap_or("unknown"), 32),
        "startedAt": state.get("StartedAt").and_then(Value::as_str).filter(|s| !s.starts_with("0001-")).map(|s| cut(s, 64)),
        "exitCode": state.get("ExitCode").and_then(Value::as_i64),
        "ips": ips.into_iter().take(16).collect::<Vec<_>>(),
        "ports": ports.into_iter().take(64).map(|p| cut(&p, 64)).collect::<Vec<_>>(),
        "networks": networks.map(|n| n.keys().take(16).map(|k| cut(k, 128)).collect::<Vec<_>>()).unwrap_or_default(),
        "restart": restart.map(|r| cut(r, 32)),
        "mounts": mounts,
    }))
}

/// podman-search(1); only names the trust policy admits reach the operator.
pub fn parse_search(stdout: &str, trusted: impl Fn(&str) -> bool) -> Option<Vec<Value>> {
    Some(
        documents(Engine::Podman, stdout, 100)?
            .into_iter()
            .filter_map(|r| {
                let name: String = r.get("Name")?.as_str()?.chars().take(255).collect();
                (!name.is_empty() && trusted(&name)).then(|| {
                    let description: String = r
                        .get("Description")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .chars()
                        .take(512)
                        .collect();
                    json!({ "name": name, "description": description,
                        "stars": r.get("Stars").and_then(Value::as_u64).unwrap_or(0),
                        "official": r.get("Official").and_then(Value::as_str) == Some("[OK]") })
                })
            })
            .take(25)
            .collect(),
    )
}

/// Ports held on any address, from a `/proc/net` table; the fourth field is the socket state.
pub fn listening_ports(text: &str, listen_state: &str) -> BTreeSet<u16> {
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            let local = f.get(1)?.rsplit(':').next()?;
            (f.get(3) == Some(&listen_state))
                .then(|| u16::from_str_radix(local, 16).ok())
                .flatten()
        })
        .collect()
}

fn ip_value(ip: &str) -> Option<(bool, u128)> {
    match ip.parse::<std::net::IpAddr>().ok()? {
        std::net::IpAddr::V4(a) => Some((false, u32::from(a) as u128)),
        std::net::IpAddr::V6(a) => Some((true, u128::from(a))),
    }
}

/// `address/bits` with 8 to 30 bits (IPv4) or 8 to 126 (IPv6).
pub fn is_cidr(v: &str, v6: bool) -> bool {
    let Some((ip, bits)) = v.split_once('/') else {
        return false;
    };
    let max = if v6 { 126 } else { 30 };
    ip_value(ip).is_some_and(|(six, _)| six == v6)
        && bits.len() <= 3
        && bits.parse::<u32>().is_ok_and(|b| (8..=max).contains(&b))
}

/// Two networks overlap when one prefix contains the other.
pub fn subnets_overlap(a: &str, b: &str) -> bool {
    let parse = |s: &str| {
        let (ip, bits) = s.split_once('/')?;
        let (six, value) = ip_value(ip)?;
        Some((six, value, bits.parse::<u32>().ok()?))
    };
    let (Some((sa, va, ba)), Some((sb, vb, bb))) = (parse(a), parse(b)) else {
        return false;
    };
    if sa != sb {
        return false;
    }
    let width = if sa { 128 } else { 32 };
    let shift = width - ba.min(bb).min(width);
    shift >= 128 || va >> shift == vb >> shift
}

// ---------------------------------------------------------------- account sandbox

/// One reviewed Podman command as the account: its uid, gid and slice, the runtime directory of
/// its container units and its home as the only visible home. Output returns through `--pipe`.
pub fn podman_argv(acc: &AccountRecord, tail: &[String]) -> Result<Vec<String>> {
    let slice = format!("Slice=xpanel-{}.slice", acc.account.uid);
    podman_unit(acc, 3600, slice, tail)
}

/// `argv` in the user namespace of the account, for at most `limit`. It is work of the server, as
/// a backup is, so the limits of the account's slice do not hold it.
pub(crate) fn in_namespace(
    acc: &AccountRecord,
    argv: &[String],
    limit: std::time::Duration,
) -> Result<Vec<String>> {
    let mut tail = strings(&["unshare", "/usr/bin/env", "LC_ALL=C"]);
    tail.extend_from_slice(argv);
    podman_unit(acc, limit.as_secs(), "UMask=0027".to_owned(), &tail)
}

fn podman_unit(
    acc: &AccountRecord,
    seconds: u64,
    property: String,
    tail: &[String],
) -> Result<Vec<String>> {
    let a = &acc.account;
    let user = xpanel_core::validation::validate_username(&a.username)?;
    let home = xpanel_core::validation::validate_home(&a.home, Some(&user))?;
    if a.uid < 1000 || a.gid < 1000 {
        return Err(unchanged(
            ErrorCode::Validation,
            "invalid container command",
            None,
        ));
    }
    let runtime = container_runtime_dir(&user);
    let mut argv = strings(&[SYSTEMD_RUN, "--pipe", "--wait", "--collect", "--quiet"]);
    argv.push(format!("--working-directory={home}"));
    for p in [
        format!("RuntimeMaxSec={seconds}s"),
        format!("User={}", a.uid),
        format!("Group={}", a.gid),
        property,
        format!("RuntimeDirectory={runtime}"),
        "RuntimeDirectoryMode=0700".to_owned(),
        "RuntimeDirectoryPreserve=yes".to_owned(),
        "PrivateTmp=yes".to_owned(),
        "ProtectHome=tmpfs".to_owned(),
        format!("BindPaths={home}"),
    ] {
        argv.push("--property".to_owned());
        argv.push(p);
    }
    argv.extend([
        format!("--setenv=HOME={home}"),
        format!("--setenv=XDG_RUNTIME_DIR=/run/{runtime}"),
        "--".to_owned(),
        PODMAN.to_owned(),
        "--cgroup-manager=cgroupfs".to_owned(),
    ]);
    argv.extend(tail.iter().cloned());
    Ok(argv)
}

fn podman(acc: &AccountRecord, tail: &[&str]) -> Result<Vec<String>> {
    podman_argv(acc, &strings(tail))
}

/// Downloads the images the account's store lacks, before the change that needs them: applying it
/// holds every other change of the server, and a download can take minutes.
pub(crate) async fn pull_missing(
    state: &AgentAppState,
    acc: &AccountRecord,
    images: &[String],
) -> Result<()> {
    let patient = LinuxHostExecutor::with_limits(CONTAINER_START_SECS * 1000, MAX_OUTPUT);
    for image in images {
        if run_ok(state, &podman(acc, &["image", "exists", image])?)
            .await
            .is_some()
        {
            continue;
        }
        let failed = match patient
            .run_command(&podman(acc, &["image", "pull", "--quiet", image])?)
            .await
        {
            Ok(r) if r.ok => continue,
            Ok(r) => r.stderr,
            Err(e) => e.message,
        };
        let reason = pull_refusal(&failed);
        return Err(unchanged(
            ErrorCode::ServiceUnavailable,
            format!("the image {image} could not be downloaded: {reason}"),
            None,
        ));
    }
    Ok(())
}

/// Why Podman did not download an image: its last `Error:`, as warnings can follow it. The answers
/// of a registry that gives several stand on the lines after `errors:`.
fn pull_refusal(stderr: &str) -> String {
    let lines: Vec<&str> = stderr.trim().lines().collect();
    let reason = match lines.iter().rposition(|line| line.starts_with("Error: ")) {
        Some(at) => {
            let first = lines[at].trim_start_matches("Error: ").trim_end();
            let answers: Vec<&str> = lines[at + 1..]
                .iter()
                .map(|line| line.trim())
                .take_while(|line| {
                    first.ends_with(':') && !line.is_empty() && !line.starts_with("time=")
                })
                .collect();
            format!("{first} {}", answers.join("; "))
        }
        None => lines.last().copied().unwrap_or_default().to_owned(),
    };
    reason.trim_end().chars().take(300).collect()
}

/// Removes the folder of a stack as the account, in its own user namespace: a database container
/// leaves files there that belong to one of the account's sub-ids.
fn remove_folder_argv(acc: &AccountRecord, stack: &str) -> Result<Vec<String>> {
    let folder = stack_folder(&acc.account.home, stack);
    podman(acc, &["unshare", "/usr/bin/rm", "-rf", "--", &folder])
}

fn read_tail(read: &str) -> Vec<String> {
    strings(read_args(Engine::Podman, read))
}

fn journal_argv(units: &[String]) -> Vec<String> {
    let mut argv = vec![JOURNALCTL.to_owned()];
    argv.extend(units.iter().map(|u| format!("--unit={u}")));
    argv.extend(strings(&JOURNAL_TAIL));
    argv
}

fn auth_file(acc: &AccountRecord) -> String {
    format!("{}/.config/containers/auth.json", acc.account.home)
}

/// Podman, a Go program, aborts with this when the account's cgroup refuses it a thread.
fn hit_task_limit(stderr: &str) -> bool {
    stderr.contains("pthread_create failed") || stderr.contains("Resource temporarily unavailable")
}

async fn run_ok(state: &AgentAppState, argv: &[String]) -> Option<String> {
    match state.executor.run_command(argv).await {
        Ok(r) if r.ok => Some(r.stdout),
        _ => None,
    }
}

// ---------------------------------------------------------------- host engines

struct EngineRead {
    engine: Engine,
    state: &'static str,
    reason: Option<&'static str>,
    version: Option<String>,
    revision: Option<String>,
    containers: Vec<ContainerRow>,
}

fn engine_revision(engine: Engine, rows: &[ContainerRow]) -> String {
    sha(&json!([
        engine.name(),
        rows.iter()
            .map(|r| json!([r.id, r.name, r.image, r.state]))
            .collect::<Vec<_>>()
    ]))
}

async fn read_engine(state: &AgentAppState, engine: Engine) -> EngineRead {
    let mut out = EngineRead {
        engine,
        state: "absent",
        reason: Some("engine-absent"),
        version: None,
        revision: None,
        containers: Vec::new(),
    };
    if !Path::new(engine.binary()).exists() {
        return out;
    }
    let version = run_ok(state, &engine_read_argv(engine, "version")).await;
    let list = run_ok(state, &engine_read_argv(engine, "containers")).await;
    (out.state, out.reason) = ("unavailable", Some("engine-unreachable"));
    let (Some(version), Some(list)) = (version, list) else {
        return out;
    };
    match (
        parse_version(engine, &version),
        parse_containers(engine, &list),
    ) {
        (Some(v), Some(rows)) => {
            out.revision = Some(engine_revision(engine, &rows));
            (out.state, out.reason, out.version, out.containers) = ("read", None, Some(v), rows);
        }
        _ => out.reason = Some("invalid-engine-output"),
    }
    out
}

fn overall(
    engines: &[(&'static str, Option<&'static str>)],
) -> (&'static str, Option<&'static str>) {
    if engines.iter().any(|e| e.0 == "read") {
        ("read", None)
    } else if engines.iter().all(|e| e.0 == "absent") {
        ("unavailable", Some("no-engine"))
    } else {
        ("unavailable", Some("engine-unavailable"))
    }
}

/// `GET /host/software/containers`: the containers of each host engine with its revision.
pub async fn host_view(state: &AgentAppState) -> Value {
    let mut engines = Vec::new();
    for e in Engine::ALL {
        engines.push(read_engine(state, e).await);
    }
    let (st, reason) = overall(
        &engines
            .iter()
            .map(|e| (e.state, e.reason))
            .collect::<Vec<_>>(),
    );
    json!({
        "scope": "host-engines",
        "state": st,
        "reason": reason,
        "observedAt": now_iso_millis_utc(),
        "engines": engines.iter().map(|e| json!({ "engine": e.engine.name(), "state": e.state, "reason": e.reason,
            "version": e.version, "revision": e.revision,
            "containers": e.containers.iter().map(ContainerRow::view).collect::<Vec<_>>() })).collect::<Vec<_>>(),
        "actions": { "lifecycle": st == "read" },
    })
}

/// `GET /host/software/containers/engine`: each host engine's facts, images, networks, volumes.
pub async fn engine_view(state: &AgentAppState) -> Value {
    let mut rows = Vec::new();
    let mut states = Vec::new();
    for engine in Engine::ALL {
        let empty = |st: &'static str, reason: &'static str| {
            json!({ "engine": engine.name(), "state": st, "reason": reason, "version": null,
                "facts": null, "images": [], "networks": [], "volumes": [] })
        };
        if !Path::new(engine.binary()).exists() {
            states.push(("absent", Some("engine-absent")));
            rows.push(empty("absent", "engine-absent"));
            continue;
        }
        let read = |what: &'static str| async move {
            run_ok(state, &engine_read_argv(engine, what)).await
        };
        let (Some(v), Some(i), Some(im), Some(n), Some(vo)) = tokio::join!(
            read("version"),
            read("info"),
            read("images"),
            read("networks"),
            read("volumes"),
        ) else {
            states.push(("unavailable", Some("engine-unreachable")));
            rows.push(empty("unavailable", "engine-unreachable"));
            continue;
        };
        let parsed = (|| {
            Some(
                json!({ "engine": engine.name(), "state": "read", "reason": null,
                "version": parse_version(engine, &v)?, "facts": parse_info(engine, &i)?,
                "images": parse_images(engine, &im)?, "networks": parse_host_networks(engine, &n)?,
                "volumes": parse_volumes(engine, &vo)? }),
            )
        })();
        match parsed {
            Some(row) => {
                states.push(("read", None));
                rows.push(row);
            }
            None => {
                states.push(("unavailable", Some("invalid-engine-output")));
                rows.push(empty("unavailable", "invalid-engine-output"));
            }
        }
    }
    let (st, reason) = overall(&states);
    json!({
        "scope": "host-engines",
        "state": st,
        "reason": reason,
        "observedAt": now_iso_millis_utc(),
        "engines": rows,
        "actions": { "pull": false, "registryWrite": false, "daemonWrite": false, "networkWrite": false, "volumeWrite": false },
    })
}

fn exact(o: &Map<String, Value>, keys: &[&str]) -> bool {
    o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k))
}

/// `POST /host/software/containers/action`: start, stop or restart one observed host container
/// as a job that checks the container again before the step and verifies the state after it.
pub async fn host_action(state: &AgentAppState, actor: &str, body: &Value) -> Result<Value> {
    let o = body
        .as_object()
        .filter(|o| exact(o, &["action", "containerId", "engine", "expectedRevision"]))
        .ok_or_else(|| unchanged(ErrorCode::Validation, "an engine, one observed full container id, start/stop/restart and the observed revision are required", None))?;
    let s = |k: &str| o[k].as_str().unwrap_or("");
    let (engine, id, action) = (
        Engine::parse(s("engine")),
        s("containerId").to_owned(),
        s("action").to_owned(),
    );
    let (Some(engine), Some(argv)) = (
        engine,
        engine.and_then(|e| engine_action_argv(e, &action, &id)),
    ) else {
        return Err(unchanged(
            ErrorCode::Validation,
            "an engine, one observed full container id, start/stop/restart and the observed revision are required",
            None,
        ));
    };
    let read = read_engine(state, engine).await;
    if read.state != "read" {
        return Err(unchanged(
            ErrorCode::PreconditionFailed,
            format!("the {} engine could not be observed", engine.name()),
            read.reason,
        ));
    }
    if read.revision.as_deref() != Some(s("expectedRevision")) {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            "containers changed since they were read",
            &[
                ("stateChanged", json!(false)),
                ("currentRevision", json!(read.revision)),
            ],
        ));
    }
    let container = read
        .containers
        .iter()
        .find(|c| c.id == id)
        .cloned()
        .ok_or_else(|| {
            unchanged(
                ErrorCode::NotFound,
                "the container is not in the observed list",
                None,
            )
        })?;
    if (action == "start" && container.state == "running")
        || (action == "stop" && container.state != "running")
    {
        return Err(unchanged(
            ErrorCode::PreconditionFailed,
            "the container is already in the requested state",
            None,
        ));
    }
    let exec = state.executor.clone();
    let list = engine_read_argv(engine, "containers");
    let (want_id, want_action) = (container.id.clone(), action.clone());
    let verify: Verify = Box::new(move || {
        Box::pin(async move {
            let out = exec
                .run_command(&list)
                .await
                .ok()
                .filter(|r| r.ok)
                .ok_or("the engine could not be read after the change")?;
            let after = parse_containers(engine, &out.stdout)
                .ok_or("the engine output could not be read")?
                .into_iter()
                .find(|c| c.id == want_id);
            let observed = after.as_ref().map_or("missing", |c| c.state.as_str());
            let ok = match want_action.as_str() {
                "stop" => matches!(observed, "exited" | "stopped" | "created" | "configured"),
                _ => observed == "running",
            };
            if ok {
                Ok(json!({ "observedState": observed }))
            } else {
                Err(format!("the container is {observed} after the change"))
            }
        })
    });
    let plan = JobPlan {
        kind: format!("software.container.{action}"),
        summary: StoredMessage::new(
            "{action, select, start {Start the {engine} container {container}} stop {Stop the {engine} container {container}} other {Restart the {engine} container {container}}}",
            json!({ "action": action, "engine": engine.name(), "container": container.name }),
        ),
        account_id: None,
        detail: json!({ "engine": engine.name(), "container": container.name, "image": container.image,
            "containerId": container.id, "action": action, "expectedRevision": s("expectedRevision"),
            "stopSeconds": if action == "start" { Value::Null } else { json!(30) } }),
        steps: vec![JobStep::new(
            &format!("container-{action}"),
            StoredMessage::new(
                "{action, select, start {Start container {container}} stop {Stop container {container}} other {Restart container {container}}}",
                json!({ "action": action, "container": container.name }),
            ),
            argv,
            90,
        )],
        on_failure: Vec::new(),
        verify: Some(verify),
    };
    let job = state.jobs.submit(plan, actor).await?;
    Ok(json!({ "job": job }))
}

// ---------------------------------------------------------------- account scope

fn account_of<'a>(snapshot: &'a StateSnapshot, username: &str) -> Result<&'a AccountRecord> {
    let acc = snapshot
        .accounts
        .iter()
        .find(|a| a.account.username == username)
        .ok_or_else(|| unchanged(ErrorCode::NotFound, "account not found", None))?;
    if acc.account.status != AccountStatus::Active {
        return Err(unchanged(
            ErrorCode::PreconditionFailed,
            "containers run only under an active account",
            Some("account_not_active"),
        ));
    }
    Ok(acc)
}

struct Scope {
    view: Value,
    readable: bool,
    revision: String,
    containers: Vec<ContainerRow>,
    used_image_ids: BTreeSet<String>,
    images: Vec<Value>,
    networks: Vec<Value>,
    volumes: Vec<Value>,
    dangling: Vec<String>,
    registry: RuntimeRegistry,
}

fn stack_rows(
    acc: &AccountRecord,
    reg: &RuntimeRegistry,
    states: &std::collections::BTreeMap<String, crate::account_runtime::UnitState>,
) -> Vec<Value> {
    let user = &acc.account.username;
    reg.stacks
        .iter()
        .map(|st| {
            let svcs = parse_compose_services(&st.name, &st.yaml, &st.env).unwrap_or_default();
            let ports: Vec<String> = svcs
                .iter()
                .flat_map(|s| &s.ports)
                .map(|p| format!("{}:{}->{}/{}", p.bind, p.host, p.container, p.protocol))
                .collect();
            let services: Vec<Value> = svcs
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    let unit = container_unit(user, &service_container(&st.name, &s.name));
                    json!({ "name": s.name, "image": s.image, "state": state_name(states.get(&unit)), "unit": unit,
                        "ports": if i == 0 { ports.clone() } else { Vec::new() },
                        "restart": st.restart.get(&s.name).copied().unwrap_or(s.restart).as_str() })
                })
                .collect();
            json!({ "name": st.name, "app": st.app, "appVersion": crate::ctr_apps::version_of(st),
                "enabled": st.enabled, "yaml": st.yaml,
                "envKeys": parse_stack_env(&st.env).map(|e| e.into_keys().collect::<Vec<_>>()).unwrap_or_default(),
                "notes": st.notes, "folder": stack_folder(&acc.account.home, &st.name), "networks": st.networks,
                "updatedAt": st.updated_at, "services": services })
        })
        .collect()
}

fn stale_pause(result: &CommandResult) -> bool {
    const MESSAGE: &str = r#"invalid internal status, try resetting the pause process with "podman system migrate": could not find any running process: no such process"#;
    let message = result.stderr.trim();
    !result.ok
        && result.code > 0
        && result.stdout.trim().is_empty()
        && message.strip_prefix("Error: ").unwrap_or(message) == MESSAGE
}

/// Migration stops running containers. Refuse even a single account process (including an
/// unmanaged conmon), a partial process list or any managed workload due to start.
async fn repair_idle_store<R: HostRun>(
    run: &R,
    acc: &AccountRecord,
    registry: &RuntimeRegistry,
) -> Result<Option<CommandResult>> {
    if registry.containers.iter().any(|c| c.enabled) || registry.stacks.iter().any(|s| s.enabled) {
        return Ok(None);
    }
    let processes = run.run(strings(&["/usr/bin/ps", "-e", "-o", "uid="])).await;
    if !processes.ok
        || !processes.stderr.is_empty()
        || processes.stdout.len() >= crate::executor::DEFAULT_MAX_OUTPUT_BYTES
        || !processes.stdout.ends_with('\n')
        || !processes.stdout.lines().any(|line| line.trim() == "0")
        || !processes.stdout.lines().all(|line| {
            line.trim()
                .parse::<u32>()
                .is_ok_and(|uid| uid != acc.account.uid)
        })
    {
        return Ok(None);
    }
    let repair = run.run(podman(acc, &["system", "migrate"])?).await;
    tracing::info!(
        uid = acc.account.uid,
        ok = repair.ok,
        "Podman stale pause recovery"
    );
    if !repair.ok {
        return Ok(None);
    }
    Ok(Some(
        run.run(podman_argv(acc, &read_tail("containers"))?).await,
    ))
}

/// Only the first store read can trigger maintenance. Take the normal lifecycle admission
/// and recheck under the runtime write lock. An operation already holding it cannot recurse.
async fn retry_stale_pause(
    state: &AgentAppState,
    acc: &AccountRecord,
    registry: &RuntimeRegistry,
) -> Result<Option<CommandResult>> {
    let Ok(_guard) = WRITES.try_lock() else {
        return Ok(None);
    };
    let Ok(_writer) = crate::routes::acquire_writer_admission(state).await else {
        return Ok(None);
    };
    let user = &acc.account.username;
    let snapshot = state.store.read_snapshot()?;
    if !state.jobs.is_idle()
        || account_of(&snapshot, user)? != acc
        || feature_disabled(&snapshot, acc, CONTAINERS_FEATURE)
        || read_registry(state.store.root_dir(), user)? != *registry
    {
        return Ok(None);
    }
    repair_idle_store(state.executor.as_ref(), acc, registry).await
}

async fn read_scope(state: &AgentAppState, acc: &AccountRecord) -> Result<Scope> {
    let registry = read_registry(state.store.root_dir(), &acc.account.username)?;
    let runtime_revision = crate::account_runtime::revision(&registry);
    let user = &acc.account.username;
    let units: Vec<String> = registry
        .stacks
        .iter()
        .flat_map(|s| stack_units(user, s))
        .collect();
    let states = read_unit_states(state, &units).await;
    let (available, version, reason) = read_podman_facts(state).await.account(acc);
    let mut scope = Scope {
        view: json!({ "scope": "account", "account": user, "observedAt": now_iso_millis_utc(),
            "stacks": stack_rows(acc, &registry, &states), "version": version,
            "logins": registry.logins.iter().map(|l| json!({ "host": l.host, "username": l.username })).collect::<Vec<_>>(),
            "stats": [], "images": [], "networks": [], "volumes": [],
            "state": "unavailable", "reason": reason,
            "revision": sha(&json!([runtime_revision])), "actions": { "write": false, "jobs": false } }),
        readable: false,
        revision: sha(&json!([runtime_revision])),
        containers: Vec::new(),
        used_image_ids: BTreeSet::new(),
        images: Vec::new(),
        networks: Vec::new(),
        volumes: Vec::new(),
        dangling: Vec::new(),
        registry,
    };
    if !available {
        return Ok(scope);
    }
    // One at a time: each read starts a Podman process on a 1 vCPU host.
    let mut out = Vec::new();
    let mut failure = "engine-unreachable";
    for read in [
        "containers",
        "images",
        "networks",
        "volumes",
        "stats",
        "dangling",
    ] {
        let query = podman_argv(acc, &read_tail(read))?;
        let mut result = state.executor.run(query).await;
        if read == "containers"
            && stale_pause(&result)
            && let Some(retry) = retry_stale_pause(state, acc, &scope.registry).await?
        {
            result = retry;
        }
        if result.ok {
            out.push(Some(result.stdout));
            continue;
        }
        // The account's own processes can fill its task limit, so Podman cannot start its threads.
        let reason = if stale_pause(&result) {
            "stale-pause"
        } else if hit_task_limit(&result.stderr) {
            "account-task-limit"
        } else {
            "engine-unreachable"
        };
        if failure == "engine-unreachable" {
            failure = reason;
        }
        tracing::warn!(
            uid = acc.account.uid,
            read,
            reason,
            code = result.code,
            "a Podman read failed"
        );
        if read != "stats" {
            break;
        }
        out.push(None);
    }
    let [list, images, networks, volumes, stats, dangling] =
        <[Option<String>; 6]>::try_from(out).unwrap_or_default();
    let (Some(list), Some(images), Some(networks), Some(volumes), Some(dangling)) =
        (list, images, networks, volumes, dangling)
    else {
        scope.view["reason"] = json!(failure);
        return Ok(scope);
    };
    let parsed = (|| {
        let containers = parse_containers(Engine::Podman, &list)?;
        let used: BTreeSet<String> = documents(Engine::Podman, &list, 500)?
            .iter()
            .filter_map(|r| r.get("ImageID").and_then(Value::as_str).map(str::to_owned))
            .collect();
        Some((
            containers,
            used,
            parse_images(Engine::Podman, &images)?,
            parse_scope_networks(&networks)?,
            parse_volumes(Engine::Podman, &volumes)?,
            parse_volumes(Engine::Podman, &dangling)?,
        ))
    })();
    let Some((containers, used, images, networks, volumes, dangling)) = parsed else {
        scope.view["reason"] = json!("invalid-engine-output");
        return Ok(scope);
    };
    let stats = stats
        .and_then(|s| parse_stats(Engine::Podman, &s, &containers))
        .unwrap_or_else(|| idle_stats(Engine::Podman, &containers));
    scope.revision = sha(&json!([
        runtime_revision,
        containers
            .iter()
            .map(|c| json!([c.id, c.name, c.image]))
            .collect::<Vec<_>>(),
        images
            .iter()
            .map(|i| json!([i["id"], i["tags"]]))
            .collect::<Vec<_>>(),
        networks,
        volumes,
    ]));
    for (k, v) in [
        ("state", json!("read")),
        ("reason", Value::Null),
        ("revision", json!(scope.revision)),
        ("stats", json!(stats)),
        ("images", json!(images)),
        ("networks", json!(networks)),
        ("volumes", json!(volumes)),
        ("actions", json!({ "write": true, "jobs": true })),
    ] {
        scope.view[k] = v;
    }
    scope.readable = true;
    scope.containers = containers;
    scope.used_image_ids = used;
    scope.images = images;
    scope.networks = networks;
    scope.volumes = volumes;
    scope.dangling = dangling
        .iter()
        .filter_map(|v| v["name"].as_str().map(str::to_owned))
        .collect();
    Ok(scope)
}

/// `GET /host/software/containers/accounts`: each active account's stacks and running services.
pub async fn accounts_view(state: &AgentAppState) -> Result<Value> {
    let snapshot = state.store.read_snapshot()?;
    let mut accounts: Vec<&AccountRecord> = snapshot
        .accounts
        .iter()
        .filter(|a| a.account.status == AccountStatus::Active)
        .collect();
    accounts.sort_by(|a, b| a.account.username.cmp(&b.account.username));
    let mut registries = Vec::new();
    for a in &accounts {
        registries.push(read_registry(state.store.root_dir(), &a.account.username)?);
    }
    let units: Vec<String> = accounts
        .iter()
        .zip(&registries)
        .flat_map(|(a, r)| {
            r.stacks
                .iter()
                .flat_map(|s| stack_units(&a.account.username, s))
        })
        .collect();
    let states = read_unit_states(state, &units).await;
    let facts = read_podman_facts(state).await;
    let rows: Vec<Value> = accounts
        .iter()
        .zip(&registries)
        .map(|(a, r)| {
            let (available, _, reason) = facts.account(a);
            let mine: Vec<String> = r
                .stacks
                .iter()
                .flat_map(|s| stack_units(&a.account.username, s))
                .collect();
            let running = mine
                .iter()
                .filter(|u| state_name(states.get(*u)) == "running")
                .count();
            json!({ "username": a.account.username, "available": available, "reason": reason,
                "stacks": r.stacks.len(), "services": mine.len(), "running": running })
        })
        .collect();
    Ok(
        json!({ "state": "read", "reason": null, "observedAt": now_iso_millis_utc(),
        "version": facts.version, "accounts": rows }),
    )
}

/// `GET /host/software/containers/scope[?account=]`: one account's store, or the host engines'
/// resource use without an account.
pub async fn scope_view(state: &AgentAppState, account: Option<&str>) -> Result<Value> {
    if let Some(user) = account.filter(|a| !a.is_empty()) {
        let snapshot = state.store.read_snapshot()?;
        let acc = account_of(&snapshot, user)?;
        return Ok(read_scope(state, acc).await?.view);
    }
    let mut engines = Vec::new();
    let mut stats = Vec::new();
    for e in Engine::ALL {
        let read = read_engine(state, e).await;
        if read.state == "read" {
            let rows = match run_ok(state, &engine_read_argv(e, "stats")).await {
                Some(out) => parse_stats(e, &out, &read.containers),
                None => None,
            };
            stats.extend(rows.unwrap_or_else(|| idle_stats(e, &read.containers)));
        }
        engines.push(read);
    }
    let (st, reason) = overall(
        &engines
            .iter()
            .map(|e| (e.state, e.reason))
            .collect::<Vec<_>>(),
    );
    Ok(
        json!({ "scope": "host", "account": null, "state": st, "reason": reason, "observedAt": now_iso_millis_utc(),
        "revision": sha(&json!(engines.iter().map(|e| e.revision.clone()).collect::<Vec<_>>())),
        "version": engines.iter().find_map(|e| e.version.clone()),
        "stats": stats, "images": [], "networks": [], "volumes": [], "stacks": [], "logins": [],
        "actions": { "write": false, "jobs": false } }),
    )
}

fn query_id(q: &std::collections::HashMap<String, String>) -> Result<String> {
    q.get("id")
        .filter(|i| ID.is_match(i))
        .cloned()
        .ok_or_else(|| {
            unchanged(
                ErrorCode::Validation,
                "one observed full container id is required",
                None,
            )
        })
}

/// `GET /host/software/containers/detail?account=|engine=&id=`: one container's facts and its
/// last log lines; a stack service logs to its unit's journal.
pub async fn detail_view(
    state: &AgentAppState,
    q: &std::collections::HashMap<String, String>,
) -> Result<Value> {
    let id = query_id(q)?;
    let engine = q.get("engine").map(String::as_str);
    let account = q
        .get("account")
        .map(String::as_str)
        .filter(|a| !a.is_empty());
    let not_found = || {
        unchanged(
            ErrorCode::NotFound,
            "the container could not be inspected",
            None,
        )
    };
    let Some(user) = account else {
        let engine = engine.and_then(Engine::parse).ok_or_else(|| {
            unchanged(
                ErrorCode::Validation,
                "one observed container and one scope are required",
                None,
            )
        })?;
        if !Path::new(engine.binary()).exists() {
            return Err(crate::error::host_gated(format!(
                "{} is not installed on this server",
                engine.name()
            )));
        }
        let mut inspect = strings(&[engine.binary(), "inspect", "--type", "container"]);
        if engine == Engine::Podman {
            inspect.extend(strings(&["--format", "json"]));
        }
        inspect.push(id.clone());
        let facts = run_ok(state, &inspect)
            .await
            .and_then(|o| parse_inspect(&o))
            .ok_or_else(not_found)?;
        let logs = state
            .executor
            .run_command(&strings(&[
                engine.binary(),
                "logs",
                "--tail",
                "200",
                "--timestamps",
                &id,
            ]))
            .await
            .map(|r| log_lines(&format!("{}{}", r.stdout, r.stderr)))
            .unwrap_or_default();
        let mut v = facts;
        for (k, x) in [
            ("scope", json!("host")),
            ("account", Value::Null),
            ("managed", Value::Null),
            ("logs", json!(logs)),
        ] {
            v[k] = x;
        }
        return Ok(v);
    };
    if engine.is_some_and(|e| e != "podman") {
        return Err(unchanged(
            ErrorCode::Validation,
            "an account's containers run under rootless Podman",
            None,
        ));
    }
    let snapshot = state.store.read_snapshot()?;
    let acc = account_of(&snapshot, user)?;
    let inspect = podman(
        acc,
        &["inspect", "--type", "container", "--format", "json", &id],
    )?;
    let mut v = run_ok(state, &inspect)
        .await
        .and_then(|o| parse_inspect(&o))
        .ok_or_else(not_found)?;
    let reg = read_registry(state.store.root_dir(), &acc.account.username)?;
    let name = v["name"].as_str().unwrap_or("").to_owned();
    let managed = reg.stacks.iter().find_map(|st| {
        let svcs = parse_compose_services(&st.name, &st.yaml, &st.env).ok()?;
        svcs.iter().enumerate().find_map(|(i, s)| {
            (service_container(&st.name, &s.name) == name).then(|| {
                let restart = st.restart.get(&s.name).copied().unwrap_or(s.restart);
                json!({ "stack": st.name, "service": s.name, "primary": i == 0, "restart": restart.as_str() })
            })
        })
    });
    let logs_argv = if managed.is_some() {
        journal_argv(&[container_unit(&acc.account.username, &name)])
    } else {
        podman(acc, &["logs", "--tail", "200", "--timestamps", &id])?
    };
    let logs = state
        .executor
        .run_command(&logs_argv)
        .await
        .map(|r| log_lines(&format!("{}{}", r.stdout, r.stderr)))
        .unwrap_or_default();
    if let Some(m) = &managed {
        v["restart"] = m["restart"].clone();
    }
    for (k, x) in [
        ("scope", json!("account")),
        ("account", json!(user)),
        ("managed", managed.unwrap_or(Value::Null)),
        ("logs", json!(logs)),
    ] {
        v[k] = x;
    }
    Ok(v)
}

/// `GET /host/software/containers/stack-logs?account=&stack=`: the journal of a stack's units.
pub async fn stack_logs(
    state: &AgentAppState,
    q: &std::collections::HashMap<String, String>,
) -> Result<Value> {
    let snapshot = state.store.read_snapshot()?;
    let acc = account_of(&snapshot, q.get("account").map_or("", String::as_str))?;
    let reg = read_registry(state.store.root_dir(), &acc.account.username)?;
    let stack = stack_of(&reg, q.get("stack").map_or("", String::as_str))?;
    let r = state
        .executor
        .run_command(&journal_argv(&stack_units(&acc.account.username, stack)))
        .await?;
    if !r.ok {
        return Err(unchanged(
            ErrorCode::PreconditionFailed,
            "the stack log could not be read",
            None,
        ));
    }
    Ok(
        json!({ "account": acc.account.username, "stack": stack.name, "lines": log_lines(&r.stdout) }),
    )
}

/// `GET /host/software/containers/search?account=&registry=&term=`: a trusted registry's search,
/// run as the account; only trusted names come back.
pub async fn search_view(
    state: &AgentAppState,
    q: &std::collections::HashMap<String, String>,
) -> Result<Value> {
    let snapshot = state.store.read_snapshot()?;
    let acc = account_of(&snapshot, q.get("account").map_or("", String::as_str))?;
    let policy = read_policy(state.store.root_dir())?;
    let registry = q.get("registry").map_or("", String::as_str);
    let term = q.get("term").map_or("", String::as_str);
    if !SEARCH_TERM.is_match(term) || !policy.registries.iter().any(|r| r.host == registry) {
        return Err(unchanged(
            ErrorCode::Validation,
            "choose a trusted registry and a search term",
            None,
        ));
    }
    let target = format!("{registry}/{term}");
    let argv = podman(
        acc,
        &["search", "--limit", "25", "--format", "json", &target],
    )?;
    let results = run_ok(state, &argv)
        .await
        .and_then(|o| parse_search(&o, |n| is_trusted_image(&policy, &format!("{n}:latest"))))
        .ok_or_else(|| {
            unchanged(
                ErrorCode::ServiceUnavailable,
                "this registry did not answer the search",
                Some("registry_search_unavailable"),
            )
        })?;
    Ok(json!({ "registry": registry, "results": results }))
}

// ---------------------------------------------------------------- policy

/// `GET /host/software/containers/policy`.
pub async fn policy_view(state: &AgentAppState) -> Result<Value> {
    let policy = read_policy(state.store.root_dir())?;
    let index = crate::app_index::read().await;
    Ok(json!({
        "revision": policy_revision(&policy),
        "registries": policy.registries,
        "templates": policy.templates,
        "apps": index.iter().flat_map(|i| &i.applications)
            .filter(|a| matches!(a.kind, crate::app_index::Kind::Container(_)))
            .map(crate::app_index::Application::view).collect::<Vec<_>>(),
        "indexRead": index.is_some(),
        "publicPorts": policy.public_ports,
        "configPath": REGISTRIES_CONF,
        "stackPath": "~/containers/<stack>",
        "actions": { "save": true },
    }))
}

async fn reconcile_ok(state: &AgentAppState, actor: &str, account_id: Option<&str>) -> bool {
    let scope = LiveEventScope {
        account_id: account_id.map(str::to_owned),
        reseller_id: None,
    };
    state
        .reconciler
        .reconcile_async(false, actor, scope)
        .await
        .is_ok()
}

/// A change that was put back, with Podman's `reason` when a container could not start.
pub(crate) fn undone(clean: bool, reason: Option<String>) -> XpanelError {
    let mut pairs = vec![("stateChanged", json!(!clean))];
    if !clean {
        pairs.push(("verificationRequired", json!(true)));
    }
    let message = "the change did not pass the server configuration tests and was undone";
    xpanel_err_detail(
        ErrorCode::ConfigTestFailed,
        match reason {
            Some(reason) => format!("{message}: {reason}"),
            None => message.to_owned(),
        },
        &pairs,
    )
}

/// Podman's own last error in the containers of `user` since the Unix time `since`. The log page
/// cannot show it: the container goes when the change is put back.
pub(crate) async fn podman_error(state: &AgentAppState, user: &str, since: i64) -> Option<String> {
    let log = state
        .executor
        .run_command(&[
            JOURNALCTL.to_owned(),
            format!(
                "--unit={}",
                crate::account_runtime::container_unit(user, "*")
            ),
            format!("--since=@{since}"),
            "--reverse".to_owned(),
            "--lines=50".to_owned(),
            "--output=cat".to_owned(),
            "--no-pager".to_owned(),
            "--quiet".to_owned(),
        ])
        .await
        .ok()?;
    latest_error(&log.stdout)
}

/// The first `Error:` of a log that starts with its newest line.
fn latest_error(log: &str) -> Option<String> {
    log.lines()
        .find_map(|line| line.strip_prefix("Error: "))
        .map(|error| error.chars().take(300).collect())
}

/// `POST /host/software/containers/policy` `{expectedRevision, policy}`: save, apply, and put
/// the previous policy back when the apply is rolled back.
pub async fn policy_save(state: &AgentAppState, actor: &str, body: &Value) -> Result<Value> {
    let o = body
        .as_object()
        .filter(|o| exact(o, &["expectedRevision", "policy"]))
        .ok_or_else(|| {
            unchanged(
                ErrorCode::Validation,
                "the observed revision and a policy are required",
                None,
            )
        })?;
    let root = state.store.root_dir().to_path_buf();
    let _guard = WRITES.lock().await;
    let current = read_policy(&root)?;
    if o["expectedRevision"].as_str() != Some(policy_revision(&current).as_str()) {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            "the container policy changed since it was read",
            &[
                ("stateChanged", json!(false)),
                ("currentRevision", json!(policy_revision(&current))),
            ],
        ));
    }
    let next = parse_policy(&o["policy"], current.public_ports)?;
    if next != current {
        let held = state.reconciler.hold_applies().await;
        write_policy(&root, &next)?;
        let applied = state
            .reconciler
            .reconcile_held(&held, actor, LiveEventScope::default())
            .await;
        if applied.is_err() {
            write_policy(&root, &current)?;
            drop(held);
            return Err(undone(reconcile_ok(state, actor, None).await, None));
        }
    }
    policy_view(state).await
}

// ---------------------------------------------------------------- operations

fn text(v: &Value, max: usize) -> Option<&str> {
    v.as_str().filter(|s| {
        s.len() <= max
            && !s
                .chars()
                .any(|c| (c.is_control() && !matches!(c, '\t' | '\n' | '\r')) || c == '\u{7f}')
    })
}

fn texts(v: &Value) -> Option<Vec<String>> {
    v.as_array()
        .filter(|a| a.len() <= 16)?
        .iter()
        .map(|x| text(x, 256).map(str::to_owned))
        .collect()
}

/// The strict shape of `{account, expectedRevision, action}`; meaning is checked per operation.
fn op_request(body: &Value) -> Result<(String, String, Map<String, Value>)> {
    let bad = || {
        unchanged(
            ErrorCode::Validation,
            "the container operation is invalid",
            None,
        )
    };
    let o = body
        .as_object()
        .filter(|o| exact(o, &["account", "expectedRevision", "action"]))
        .ok_or_else(bad)?;
    let account = o["account"]
        .as_str()
        .filter(|a| xpanel_core::validation::validate_username(a).is_ok())
        .ok_or_else(bad)?;
    let expected = o["expectedRevision"]
        .as_str()
        .filter(|r| ID.is_match(r))
        .ok_or_else(bad)?;
    let a = o["action"].as_object().ok_or_else(bad)?;
    let shape = |keys: &[&str], ok: bool| {
        ok && a.len() == keys.len() + 1 && keys.iter().all(|k| a.contains_key(*k))
    };
    let id = a
        .get("id")
        .and_then(Value::as_str)
        .is_some_and(|i| ID.is_match(i));
    let name = |k: &str| a.get(k).and_then(Value::as_str).is_some_and(is_name);
    let t = |k: &str, max: usize| a.get(k).and_then(|v| text(v, max)).is_some();
    let nullable = |k: &str, max: usize| {
        a.get(k)
            .is_some_and(|v| v.is_null() || text(v, max).is_some())
    };
    let limit = |k: &str, max: u64| {
        a.get(k)
            .is_some_and(|v| v.is_null() || v.as_u64().is_some_and(|n| (1..=max).contains(&n)))
    };
    let ok = match a.get("op").and_then(Value::as_str).unwrap_or("") {
        "image.pull" => shape(&["image"], t("image", 255)),
        "image.remove" => shape(&["id"], id),
        "image.prune" | "network.prune" | "volume.prune" | "engine.repair" => shape(&[], true),
        "image.push" => shape(&["id", "destination"], id && t("destination", 255)),
        "image.export" => shape(&["id", "path"], id && t("path", 512)),
        "image.import" => shape(&["path"], t("path", 512)),
        "image.build" => shape(
            &["tag", "context", "containerfile"],
            t("tag", 255) && t("context", 512) && nullable("containerfile", 70_000),
        ),
        "network.create" => shape(
            &["name", "subnet", "gateway", "range", "ipv6Subnet", "labels"],
            name("name")
                && ["subnet", "gateway", "range", "ipv6Subnet"]
                    .iter()
                    .all(|k| nullable(k, 64))
                && a.get("labels").and_then(texts).is_some(),
        ),
        "network.remove" => shape(&["name"], name("name")),
        "volume.create" => shape(
            &["name", "options", "labels"],
            t("name", 128)
                && a.get("options").and_then(texts).is_some()
                && a.get("labels").and_then(texts).is_some(),
        ),
        "volume.remove" => shape(&["name"], t("name", 128)),
        "registry.login" => shape(
            &["host", "username", "password"],
            t("host", 255)
                && t("username", 128)
                && a.get("password")
                    .and_then(|p| text(p, 4096))
                    .is_some_and(|p| !p.is_empty()),
        ),
        "registry.logout" => shape(&["host"], t("host", 255)),
        "stack.save" => shape(
            &["name", "yaml", "env", "notes", "template"],
            name("name")
                && t("yaml", 70_000)
                && nullable("env", 17_000)
                && t("notes", 512)
                && nullable("template", 512),
        ),
        "stack.start" | "stack.stop" | "stack.restart" | "stack.update" | "stack.remove" => {
            shape(&["name"], name("name"))
        }
        "stack.restart-policy" => shape(
            &["name", "service", "restart"],
            name("name")
                && name("service")
                && a.get("restart")
                    .and_then(Value::as_str)
                    .and_then(Restart::parse)
                    .is_some(),
        ),
        "stack.network" => shape(
            &["name", "network", "connected"],
            name("name") && name("network") && a.get("connected").is_some_and(Value::is_boolean),
        ),
        "app.install" => shape(
            &[
                "app",
                "name",
                "version",
                "bind",
                "port",
                "url",
                "memoryMb",
                "cpuPercent",
            ],
            name("app")
                && name("name")
                && t("version", 128)
                && a.get("bind")
                    .and_then(Value::as_str)
                    .is_some_and(|b| b == "127.0.0.1" || b == "0.0.0.0")
                && a.get("port")
                    .and_then(Value::as_u64)
                    .is_some_and(|p| (1024..=65535).contains(&p))
                && nullable("url", 255)
                && limit("memoryMb", 1_048_576)
                && limit("cpuPercent", 100_000),
        ),
        "app.update" | "app.secrets" => shape(&["name"], name("name")),
        "container.commit" => shape(&["id", "tag"], id && t("tag", 255)),
        _ => false,
    };
    if !ok {
        return Err(bad());
    }
    Ok((account.to_owned(), expected.to_owned(), a.clone()))
}

fn stack_of<'a>(reg: &'a RuntimeRegistry, name: &str) -> Result<&'a StackRecord> {
    reg.stacks
        .iter()
        .find(|s| s.name == name)
        .ok_or_else(|| unchanged(ErrorCode::NotFound, "stack not found", None))
}

fn in_use(message: &str) -> XpanelError {
    unchanged(ErrorCode::Conflict, message, Some("IN_USE"))
}

/// Saves the account's registry, applies it, and restores the previous file when the apply is
/// rolled back, so one bad stack never blocks every later apply. The caller holds [`WRITES`].
async fn save_runtime(
    state: &AgentAppState,
    actor: &str,
    acc: &AccountRecord,
    change: impl FnOnce(&RuntimeRegistry) -> Result<RuntimeRegistry>,
) -> Result<RuntimeRegistry> {
    let root = state.store.root_dir();
    let id = &acc.account.id;
    let username = &acc.account.username;
    let before = read_registry(root, username)?;
    let next = change(&before)?;
    if next == before {
        return Ok(next);
    }
    let held = state.reconciler.hold_applies().await;
    let since = time::OffsetDateTime::now_utc().unix_timestamp();
    write_registry(root, username, &next)?;
    let scope = LiveEventScope {
        account_id: Some(id.clone()),
        reseller_id: None,
    };
    let applied = state.reconciler.reconcile_held(&held, actor, scope).await;
    if applied.is_err() {
        let reason = podman_error(state, username, since).await;
        write_registry(root, username, &before)?;
        drop(held);
        return Err(undone(reconcile_ok(state, actor, Some(id)).await, reason));
    }
    Ok(next)
}

/// Refuses a host port another stack, runtime or live socket holds; a port this stack already
/// publishes stays its own.
fn assert_ports_free(
    root: &Path,
    snapshot: &StateSnapshot,
    acc: &AccountRecord,
    reg: &RuntimeRegistry,
    stack: &str,
    ports: &[crate::ctr_compose::StackPort],
) -> Result<()> {
    if ports.is_empty() {
        return Ok(());
    }
    let mut saved = used_ports(root, snapshot, &acc.account.id)?;
    saved.extend(
        reg.apps
            .iter()
            .filter_map(|a| a.project.as_ref().map(|p| p.port)),
    );
    saved.extend(
        reg.containers
            .iter()
            .filter_map(|c| c.publish.as_ref().map(|p| p.port)),
    );
    saved.extend(
        reg.stacks
            .iter()
            .filter(|s| s.name != stack)
            .flat_map(stack_ports)
            .map(|p| p.host),
    );
    let own: BTreeSet<(u16, &str)> = reg
        .stacks
        .iter()
        .filter(|s| s.name == stack)
        .flat_map(stack_ports)
        .map(|p| (p.host, p.protocol))
        .collect();
    let table = |files: [&str; 2], listen: &str| {
        files
            .iter()
            .flat_map(|f| listening_ports(&std::fs::read_to_string(f).unwrap_or_default(), listen))
            .collect::<BTreeSet<u16>>()
    };
    let tcp = table(["/proc/net/tcp", "/proc/net/tcp6"], "0A");
    let udp = table(["/proc/net/udp", "/proc/net/udp6"], "07");
    for p in ports {
        let live = if p.protocol == "tcp" { &tcp } else { &udp };
        if saved.contains(&p.host)
            || (!own.contains(&(p.host, p.protocol)) && live.contains(&p.host))
        {
            return Err(xpanel_err_detail(
                ErrorCode::Conflict,
                format!("host port {} is already in use", p.host),
                &[
                    ("stateChanged", json!(false)),
                    ("reason", json!("PORT_IN_USE")),
                    ("port", json!(p.host)),
                ],
            ));
        }
    }
    Ok(())
}

struct StackInput {
    name: String,
    yaml: String,
    env: Option<String>,
    notes: String,
    app: Option<String>,
    limits: Option<StackLimits>,
}

/// Validates a stack against the trust policy, the published-port rule and the ports in use,
/// then saves and applies it. Returns whether it existed before.
async fn save_stack(
    state: &AgentAppState,
    actor: &str,
    snapshot: &StateSnapshot,
    acc: &AccountRecord,
    policy: &CtrPolicy,
    input: StackInput,
) -> Result<bool> {
    let root = state.store.root_dir();
    let reg = read_registry(root, &acc.account.username)?;
    let current = reg.stacks.iter().find(|s| s.name == input.name).cloned();
    if input.yaml.len() > MAX_YAML || input.notes.len() > MAX_NOTES {
        return Err(unchanged(
            ErrorCode::Validation,
            "the stack is too large",
            None,
        ));
    }
    let env = input
        .env
        .or_else(|| current.as_ref().map(|c| c.env.clone()))
        .unwrap_or_default();
    let services = parse_compose_services(&input.name, &input.yaml, &env)?;
    crate::ctr_compose::refuse_host_variables(&services)?;
    for s in &services {
        assert_trusted_image(policy, &s.image)?;
        let unit_name = service_container(&input.name, &s.name);
        if reg.containers.iter().any(|c| c.name == unit_name) {
            return Err(unchanged(
                ErrorCode::Conflict,
                format!("the account already runs a container named {unit_name}"),
                Some("name_in_use"),
            ));
        }
    }
    let ports: Vec<_> = services.iter().flat_map(|s| s.ports.clone()).collect();
    if !policy.public_ports && ports.iter().any(|p| p.bind != "127.0.0.1") {
        return Err(unchanged(
            ErrorCode::PreconditionFailed,
            "the container policy publishes stack ports on 127.0.0.1 only",
            Some("public_ports_disabled"),
        ));
    }
    assert_ports_free(root, snapshot, acc, &reg, &input.name, &ports)?;
    if current.is_none() && reg.stacks.len() >= MAX_STACKS {
        return Err(unchanged(
            ErrorCode::LimitExceeded,
            "the stack limit is reached",
            None,
        ));
    }
    let yaml = input.yaml;
    let record = StackRecord {
        name: input.name.clone(),
        yaml: yaml.clone(),
        env,
        notes: input.notes,
        // With a compose file changed by hand the stack is the person's own, not an application.
        app: input.app.or_else(|| {
            let of = current.as_ref().filter(|c| c.yaml == yaml)?;
            of.app.clone()
        }),
        enabled: current.as_ref().is_none_or(|c| c.enabled),
        updated_at: now_iso_utc(),
        restart: current
            .as_ref()
            .map(|c| {
                c.restart
                    .iter()
                    .filter(|(k, _)| services.iter().any(|s| &s.name == *k))
                    .map(|(k, v)| (k.clone(), *v))
                    .collect()
            })
            .unwrap_or_default(),
        networks: current
            .as_ref()
            .map(|c| c.networks.clone())
            .unwrap_or_default(),
        limits: input
            .limits
            .or_else(|| current.as_ref().map(|c| c.limits))
            .unwrap_or_default(),
    };
    if record.enabled {
        let images: Vec<String> = services.iter().map(|s| s.image.clone()).collect();
        pull_missing(state, acc, &images).await?;
    }
    let units = stack_units(&acc.account.username, &record);
    let folder = stack_folder(&acc.account.home, &record.name);
    let no_folder =
        std::fs::symlink_metadata(&folder).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
    let saved = save_runtime(state, actor, acc, |r| {
        let mut next = r.clone();
        match next.stacks.iter_mut().find(|s| s.name == record.name) {
            Some(s) => *s = record,
            None => next.stacks.push(record),
        }
        Ok(next)
    })
    .await;
    // A new stack that was undone leaves nothing: a half-made database folder fails the next try.
    if saved.is_err() && current.is_none() {
        for unit in &units {
            clear_unit(state, unit).await;
        }
        if no_folder {
            let removed = match remove_folder_argv(acc, &input.name) {
                Ok(argv) => run_ok(state, &argv).await.is_some(),
                Err(_) => false,
            };
            if !removed {
                tracing::warn!(folder, "the folder of an undone stack was not removed");
            }
        }
    }
    saved?;
    Ok(current.is_some())
}

/// `http://` or `https://` and a host, with nothing the environment of a stack would read otherwise.
fn is_address(url: &str) -> bool {
    let rest = (url.strip_prefix("https://")).or_else(|| url.strip_prefix("http://"));
    rest.is_some_and(|rest| {
        rest.starts_with(|c: char| c.is_ascii_alphanumeric())
            && (rest.bytes()).all(|b| b.is_ascii_alphanumeric() || b".-:/_~".contains(&b))
    })
}

/// Runs `argv` on the files of the account's containers, whose owners only its namespace knows.
async fn in_store(acc: &AccountRecord, argv: &[&str]) -> bool {
    let limit = std::time::Duration::from_secs(CONTAINER_START_SECS);
    let patient = LinuxHostExecutor::with_limits(CONTAINER_START_SECS * 1000, MAX_OUTPUT);
    match in_namespace(acc, &strings(argv), limit) {
        Ok(argv) => matches!(patient.run_command(&argv).await, Ok(done) if done.ok),
        Err(_) => false,
    }
}

/// The data of a removed application stays, and a new installation makes passwords of its own that
/// do not open it.
fn free_of_data(folder: &str) -> Result<()> {
    let empty = match std::fs::read_dir(folder) {
        Ok(mut inside) => inside.next().is_none(),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    };
    if empty {
        return Ok(());
    }
    Err(unchanged(
        ErrorCode::Conflict,
        format!(
            "{folder} holds the data of an earlier application; choose another name, or move or remove that folder first"
        ),
        Some("application_data_left"),
    ))
}

/// Moves an application to the newest release of the index. Its folder is copied while it stands
/// still; when it does not answer afterwards, the folder and the stack are put back.
async fn update_app(
    state: &AgentAppState,
    actor: &str,
    snapshot: &StateSnapshot,
    acc: &AccountRecord,
    policy: &CtrPolicy,
    st: &StackRecord,
) -> Result<()> {
    let id = st.app.as_deref().unwrap_or_default();
    let (about, app) = crate::ctr_apps::find(id).await?;
    let release = crate::ctr_apps::update_of(&app, st)?;
    let env =
        crate::ctr_apps::environment(&app, release, parse_stack_env(&st.env)?, || random_hex(18))?;
    let images: Vec<String> = release.images.values().cloned().collect();
    for image in &images {
        assert_trusted_image(policy, image)?;
    }
    if !st.enabled {
        return Err(unchanged(
            ErrorCode::PreconditionFailed,
            "start the application first, so that the update can be checked",
            Some("application_stopped"),
        ));
    }
    let folder = stack_folder(&acc.account.home, &st.name);
    let copy = stack_folder(&acc.account.home, &format!(".{}-before-update", st.name));
    if std::fs::symlink_metadata(&copy).is_ok() {
        return Err(unchanged(
            ErrorCode::Conflict,
            format!(
                "an interrupted update left the data of the application in {copy}; look at it and remove it first"
            ),
            Some("application_copy_left"),
        ));
    }
    pull_missing(state, acc, &images).await?;
    let units = stack_units(&acc.account.username, st);
    let stop = || async {
        for unit in units.iter().rev() {
            systemctl(state, "stop", unit).await?;
        }
        Ok::<_, XpanelError>(())
    };
    let start = || async {
        for unit in &units {
            systemctl(state, "start", unit).await?;
        }
        Ok::<_, XpanelError>(())
    };
    // An application that keeps nothing has no folder.
    let keeps = std::fs::symlink_metadata(&folder).is_ok();
    let copied = stop().await.is_ok()
        && (!keeps
            || in_store(
                acc,
                &["/usr/bin/cp", "-a", "--reflink=auto", "--", &folder, &copy],
            )
            .await);
    if !copied {
        in_store(acc, &["/usr/bin/rm", "-rf", "--", &copy]).await;
        start().await?;
        return Err(unchanged(
            ErrorCode::PreconditionFailed,
            "the data of the application could not be copied, so nothing was changed; look at the room left in the account",
            Some("application_not_copied"),
        ));
    }
    let input = StackInput {
        name: st.name.clone(),
        yaml: app.compose.clone(),
        env: Some(env),
        notes: st.notes.clone(),
        app: st.app.clone(),
        limits: None,
    };
    let port = stack_ports(st).first().map(|p| p.host);
    let done = async {
        save_stack(state, actor, snapshot, acc, policy, input).await?;
        start().await?;
        match port {
            Some(port) if !crate::ctr_apps::answers(&acc.account.username, &about, port).await => {
                Err(xpanel_err(
                    ErrorCode::PreconditionFailed,
                    "the application does not answer after its update",
                ))
            }
            _ => Ok(()),
        }
    }
    .await;
    let Err(failed) = done else {
        in_store(acc, &["/usr/bin/rm", "-rf", "--", &copy]).await;
        return Ok(());
    };
    let before = st.clone();
    let back = async {
        stop().await.ok()?;
        let moved = !keeps
            || in_store(acc, &["/usr/bin/rm", "-rf", "--", &folder]).await
                && in_store(acc, &["/usr/bin/mv", "-T", "--", &copy, &folder]).await;
        moved.then_some(())?;
        save_runtime(state, actor, acc, |r| {
            let mut next = r.clone();
            if let Some(s) = next.stacks.iter_mut().find(|s| s.name == before.name) {
                *s = before;
            }
            Ok(next)
        })
        .await
        .ok()?;
        start().await.ok()
    }
    .await;
    Err(match back {
        Some(()) => unchanged(
            failed.code,
            format!(
                "{} was not updated: {}; it is as it was before",
                about.name, failed.message
            ),
            Some("application_put_back"),
        ),
        None => xpanel_err_detail(
            failed.code,
            format!(
                "{} was not updated: {}; its data from before is in {copy} or {folder}",
                about.name, failed.message
            ),
            &[
                ("stateChanged", json!(true)),
                ("reason", json!("application_not_put_back")),
            ],
        ),
    })
}

/// What one container needs of the plan's processes: a web server under load, Podman's own threads
/// while it starts, and the account's sites beside them.
const PROCESSES_PER_CONTAINER: u64 = 64;

/// Refuses an app whose containers the plan cannot hold: the kernel would end them in a loop.
fn assert_process_room(containers: usize, plan: Limit) -> Result<()> {
    let need = PROCESSES_PER_CONTAINER * containers as u64;
    match plan {
        Limit::Bounded(max) if max < need => Err(unchanged(
            ErrorCode::LimitExceeded,
            format!(
                "this app runs {containers} containers and needs a plan of at least {need} processes; this plan allows {max}"
            ),
            Some("process_limit"),
        )),
        _ => Ok(()),
    }
}

fn random_hex(bytes: usize) -> Result<String> {
    use std::io::Read;
    let mut buf = vec![0u8; bytes];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .map_err(|_| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                "no random source is available",
            )
        })?;
    Ok(hex::encode(buf))
}

/// A job's check: the read after the steps must show the change.
fn verify_read(
    state: &AgentAppState,
    argv: Vec<String>,
    check: impl FnOnce(&str) -> bool + Send + 'static,
) -> Verify {
    let exec = state.executor.clone();
    Box::new(move || {
        Box::pin(async move {
            match exec.run_command(&argv).await {
                Ok(r) if r.ok && check(&r.stdout) => Ok(json!({ "verified": true })),
                Ok(r) if r.ok => Err("the engine does not show the change".to_owned()),
                _ => Err("the engine could not be read after the change".to_owned()),
            }
        })
    })
}

struct OpJob {
    kind: &'static str,
    summary: StoredMessage,
    steps: Vec<JobStep>,
    verify: Option<Verify>,
}

async fn submit(
    state: &AgentAppState,
    actor: &str,
    acc: &AccountRecord,
    op: &str,
    job: OpJob,
) -> Result<Value> {
    if job.steps.is_empty() {
        return Ok(json!({ "op": op, "changed": false }));
    }
    let plan = JobPlan {
        kind: format!("software.container.{}", job.kind),
        summary: job.summary,
        account_id: None,
        detail: json!({ "account": acc.account.username }),
        steps: job.steps,
        on_failure: Vec::new(),
        verify: job.verify,
    };
    let record = state.jobs.submit(plan, actor).await?;
    Ok(json!({ "job": record }))
}

fn tags_contain(stdout: &str, tag: &str) -> bool {
    parse_images(Engine::Podman, stdout).is_some_and(|rows| {
        rows.iter().any(|r| {
            r["tags"]
                .as_array()
                .is_some_and(|t| t.iter().any(|x| x == tag))
        })
    })
}

/// `POST /host/software/containers/op` `{account, expectedRevision, action}`: one change in an
/// account's store or stacks, refused when the store changed since the operator read it.
pub async fn op(state: &AgentAppState, actor: &str, body: &Value) -> Result<Value> {
    let (account, expected, a) = op_request(body)?;
    let op = a["op"].as_str().unwrap_or("").to_owned();
    let s = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
    let snapshot = state.store.read_snapshot()?;
    let acc = account_of(&snapshot, &account)?;
    if feature_disabled(&snapshot, acc, CONTAINERS_FEATURE) {
        return Err(unchanged(
            ErrorCode::Forbidden,
            "the account plan does not allow containers",
            None,
        ));
    }
    let root = state.store.root_dir().to_path_buf();
    let _guard = WRITES.lock().await;
    let scope = read_scope(state, acc).await?;
    if scope.revision != expected {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            "containers changed since they were read",
            &[
                ("stateChanged", json!(false)),
                ("currentRevision", json!(scope.revision)),
            ],
        ));
    }
    if !scope.readable
        && !matches!(
            op.as_str(),
            "stack.stop" | "stack.remove" | "registry.logout"
        )
    {
        return Err(unchanged(
            ErrorCode::PreconditionFailed,
            "rootless containers are not available for this account on this server",
            scope.view["reason"].as_str(),
        ));
    }
    let policy = read_policy(&root)?;
    let user = acc.account.username.clone();
    let home = acc.account.home.clone();
    let reg = &scope.registry;
    let images_read = || podman(acc, &["images", "--format", "json"]);
    let info_check = |state: &AgentAppState| -> Result<Verify> {
        Ok(verify_read(
            state,
            podman(acc, &["info", "--format", "json"])?,
            |_| true,
        ))
    };
    let step = |id: &str, title: StoredMessage, argv: Vec<String>, secs: u64| {
        JobStep::new(id, title, argv, secs)
    };
    let observed_image = |id: &str| {
        scope
            .images
            .iter()
            .find(|i| i["id"] == id)
            .cloned()
            .ok_or_else(|| {
                unchanged(
                    ErrorCode::NotFound,
                    "the image is not in the observed store",
                    None,
                )
            })
    };
    let job = match op.as_str() {
        "image.pull" => {
            let image = s("image");
            if container_image_host(&image).is_none() {
                return Err(unchanged(
                    ErrorCode::Validation,
                    "an image needs a registry, a name and a tag or digest",
                    None,
                ));
            }
            assert_trusted_image(&policy, &image)?;
            let want = image.clone();
            OpJob {
                kind: "image.pull",
                summary: StoredMessage::new(
                    "Pull the image {image} for {user}",
                    json!({ "image": image, "user": user }),
                ),
                steps: vec![step(
                    "pull",
                    StoredMessage::new("Pull the image {image}", json!({ "image": image })),
                    podman(acc, &["image", "pull", &image])?,
                    900,
                )],
                verify: Some(verify_read(state, images_read()?, move |out| {
                    tags_contain(out, &want)
                })),
            }
        }
        "image.remove" => {
            let image = observed_image(&s("id"))?;
            let id = s("id");
            let wanted: BTreeSet<String> = reg
                .stacks
                .iter()
                .flat_map(stack_images)
                .chain(reg.containers.iter().map(|c| c.image.clone()))
                .chain(scope.containers.iter().map(|c| c.image.clone()))
                .collect();
            let tags: Vec<String> = image["tags"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| t.as_str().map(str::to_owned))
                .collect();
            if scope.used_image_ids.contains(&id) || tags.iter().any(|t| wanted.contains(t)) {
                return Err(in_use("a container uses this image"));
            }
            let gone = id.clone();
            OpJob {
                kind: "image.remove",
                summary: StoredMessage::new(
                    "Remove the image {image} of {user}",
                    json!({ "image": &id[..12], "user": user }),
                ),
                steps: vec![step(
                    "remove",
                    StoredMessage::new(
                        "Remove the image {image}",
                        json!({ "image": tags.first().cloned().unwrap_or_else(|| id[..12].to_owned()) }),
                    ),
                    podman(acc, &["image", "rm", &id])?,
                    120,
                )],
                verify: Some(verify_read(state, images_read()?, move |out| {
                    parse_images(Engine::Podman, out)
                        .is_some_and(|rows| !rows.iter().any(|r| r["id"] == gone.as_str()))
                })),
            }
        }
        "image.prune" => OpJob {
            kind: "image.prune",
            summary: StoredMessage::new(
                "Remove the unused images of {user}",
                json!({ "user": user }),
            ),
            steps: vec![step(
                "prune",
                StoredMessage::new("Remove unused images", json!({})),
                podman(acc, &["image", "prune", "--all", "--force"])?,
                600,
            )],
            verify: Some(info_check(state)?),
        },
        "image.push" => {
            let id = s("id");
            observed_image(&id)?;
            let destination = s("destination");
            if container_image_host(&destination).is_none() {
                return Err(unchanged(
                    ErrorCode::Validation,
                    "a destination needs a registry, a name and a tag or digest",
                    None,
                ));
            }
            assert_trusted_image(&policy, &destination)?;
            OpJob {
                kind: "image.push",
                summary: StoredMessage::new(
                    "Push the image {image} of {user} to {destination}",
                    json!({ "image": &id[..12], "user": user, "destination": destination }),
                ),
                steps: vec![step(
                    "push",
                    StoredMessage::new(
                        "Push the image to {destination}",
                        json!({ "destination": destination }),
                    ),
                    podman(acc, &["image", "push", &id, &destination])?,
                    900,
                )],
                verify: Some(info_check(state)?),
            }
        }
        "image.export" | "image.import" => {
            let path = s("path");
            if !HOME_PATH.is_match(&path) || !path.ends_with(".tar") {
                return Err(unchanged(
                    ErrorCode::Validation,
                    "the archive must be a .tar path inside the account home",
                    None,
                ));
            }
            let file = format!("{home}/{path}");
            if op == "image.export" {
                let id = s("id");
                observed_image(&id)?;
                OpJob {
                    kind: "image.export",
                    summary: StoredMessage::new(
                        "Export the image {image} of {user}",
                        json!({ "image": &id[..12], "user": user }),
                    ),
                    steps: vec![step(
                        "export",
                        StoredMessage::new("Export the image to {path}", json!({ "path": path })),
                        podman(acc, &["image", "save", "--output", &file, &id])?,
                        900,
                    )],
                    verify: Some(info_check(state)?),
                }
            } else {
                OpJob {
                    kind: "image.import",
                    summary: StoredMessage::new(
                        "Import images for {user}",
                        json!({ "user": user }),
                    ),
                    steps: vec![step(
                        "import",
                        StoredMessage::new("Import images from {path}", json!({ "path": path })),
                        podman(acc, &["image", "load", "--input", &file])?,
                        900,
                    )],
                    verify: Some(info_check(state)?),
                }
            }
        }
        "image.build" => {
            let (tag, context) = (s("tag"), s("context"));
            if !COMMIT_TAG.is_match(&tag) || !HOME_PATH.is_match(&context) {
                return Err(unchanged(
                    ErrorCode::Validation,
                    "a build needs localhost/<name>:<tag> and a folder inside the account home",
                    None,
                ));
            }
            let pasted = a["containerfile"]
                .as_str()
                .filter(|c| !c.trim().is_empty())
                .map(str::to_owned);
            if pasted.as_ref().is_some_and(|c| c.len() > MAX_YAML) {
                return Err(unchanged(
                    ErrorCode::Validation,
                    "the build file is too large",
                    None,
                ));
            }
            let dir = format!("{home}/{context}");
            // --pull=never: base images reach the store only through a pull the trust policy admitted.
            let mut tail = vec!["build", "--pull=never", "--tag", &tag];
            if pasted.is_some() {
                tail.extend(["--file", "-"]);
            }
            tail.push(&dir);
            let mut build = step(
                "build",
                StoredMessage::new("Build the image {tag}", json!({ "tag": tag })),
                podman(acc, &tail)?,
                1800,
            );
            if let Some(file) = pasted {
                build = build.with_stdin(file.into_bytes());
            }
            let want = tag.clone();
            OpJob {
                kind: "image.build",
                summary: StoredMessage::new(
                    "Build the image {tag} for {user}",
                    json!({ "tag": tag, "user": user }),
                ),
                steps: vec![build],
                verify: Some(verify_read(state, images_read()?, move |out| {
                    tags_contain(out, &want)
                })),
            }
        }
        "container.commit" => {
            let (id, tag) = (s("id"), s("tag"));
            let c = scope
                .containers
                .iter()
                .find(|c| c.id == id)
                .ok_or_else(|| {
                    unchanged(
                        ErrorCode::NotFound,
                        "the container is not in the observed list",
                        None,
                    )
                })?;
            if !COMMIT_TAG.is_match(&tag) {
                return Err(unchanged(
                    ErrorCode::Validation,
                    "the image name must be localhost/<name>:<tag>",
                    None,
                ));
            }
            let want = tag.clone();
            OpJob {
                kind: "container.commit",
                summary: StoredMessage::new(
                    "Save the container {container} as the image {tag}",
                    json!({ "container": c.name, "tag": tag }),
                ),
                steps: vec![step(
                    "commit",
                    StoredMessage::new(
                        "Save the container {container} as an image",
                        json!({ "container": c.name }),
                    ),
                    podman(acc, &["commit", &id, &tag])?,
                    600,
                )],
                verify: Some(verify_read(state, images_read()?, move |out| {
                    tags_contain(out, &want)
                })),
            }
        }
        "network.create" => {
            let name = s("name");
            let opt = |k: &str| a.get(k).and_then(Value::as_str).map(str::to_owned);
            let (subnet, gateway, range, v6) = (
                opt("subnet"),
                opt("gateway"),
                opt("range"),
                opt("ipv6Subnet"),
            );
            let labels = a.get("labels").and_then(texts).unwrap_or_default();
            let valid = name.len() <= 32
                && subnet.as_deref().is_none_or(|x| is_cidr(x, false))
                && range.as_deref().is_none_or(|x| is_cidr(x, false))
                && v6.as_deref().is_none_or(|x| is_cidr(x, true))
                && gateway
                    .as_deref()
                    .is_none_or(|g| g.parse::<std::net::Ipv4Addr>().is_ok())
                && labels.iter().all(|l| LABEL.is_match(l));
            if !valid {
                return Err(unchanged(
                    ErrorCode::Validation,
                    "the network name, subnets or labels are invalid",
                    None,
                ));
            }
            if scope.networks.iter().any(|n| n["name"] == name.as_str()) {
                return Err(unchanged(
                    ErrorCode::Conflict,
                    "a network with this name exists",
                    None,
                ));
            }
            for sn in [&subnet, &v6].into_iter().flatten() {
                if scope
                    .networks
                    .iter()
                    .flat_map(|n| n["subnets"].as_array().cloned().unwrap_or_default())
                    .any(|x| x.as_str().is_some_and(|x| subnets_overlap(x, sn)))
                {
                    return Err(unchanged(
                        ErrorCode::Conflict,
                        "this subnet overlaps an existing network",
                        Some("subnet_overlap"),
                    ));
                }
            }
            let mut tail: Vec<String> = strings(&["network", "create", "--driver", "bridge"]);
            for (flag, v) in [
                ("--subnet", &subnet),
                ("--gateway", &gateway),
                ("--ip-range", &range),
            ] {
                if let Some(v) = v {
                    tail.extend([flag.to_owned(), v.clone()]);
                }
            }
            if let Some(v) = &v6 {
                tail.extend(["--ipv6".to_owned(), "--subnet".to_owned(), v.clone()]);
            }
            for l in &labels {
                tail.extend(["--label".to_owned(), l.clone()]);
            }
            tail.push(name.clone());
            let want = name.clone();
            OpJob {
                kind: "network.create",
                summary: StoredMessage::new(
                    "Create the network {name} of {user}",
                    json!({ "name": name, "user": user }),
                ),
                steps: vec![step(
                    "create",
                    StoredMessage::new("Create the network {name}", json!({ "name": name })),
                    podman_argv(acc, &tail)?,
                    120,
                )],
                verify: Some(verify_read(
                    state,
                    podman(acc, &["network", "ls", "--format", "json"])?,
                    move |out| {
                        parse_scope_networks(out)
                            .is_some_and(|rows| rows.iter().any(|r| r["name"] == want.as_str()))
                    },
                )),
            }
        }
        "network.remove" => {
            let name = s("name");
            if name == "podman" || !scope.networks.iter().any(|n| n["name"] == name.as_str()) {
                return Err(unchanged(
                    ErrorCode::NotFound,
                    "the network is not in the observed store",
                    None,
                ));
            }
            if reg.stacks.iter().any(|st| st.networks.contains(&name)) {
                return Err(in_use("a stack uses this network"));
            }
            let gone = name.clone();
            OpJob {
                kind: "network.remove",
                summary: StoredMessage::new(
                    "Remove the network {name} of {user}",
                    json!({ "name": name, "user": user }),
                ),
                steps: vec![step(
                    "remove",
                    StoredMessage::new("Remove the network {name}", json!({ "name": name })),
                    podman(acc, &["network", "rm", &name])?,
                    120,
                )],
                verify: Some(verify_read(
                    state,
                    podman(acc, &["network", "ls", "--format", "json"])?,
                    move |out| {
                        parse_scope_networks(out)
                            .is_some_and(|rows| !rows.iter().any(|r| r["name"] == gone.as_str()))
                    },
                )),
            }
        }
        "network.prune" => {
            // A stopped stack has no container holding its network, so the engine would count it unused.
            if reg
                .stacks
                .iter()
                .any(|st| !st.enabled && !st.networks.is_empty())
            {
                return Err(in_use("a stopped stack still uses a network"));
            }
            OpJob {
                kind: "network.prune",
                summary: StoredMessage::new(
                    "Remove the unused networks of {user}",
                    json!({ "user": user }),
                ),
                steps: vec![step(
                    "prune",
                    StoredMessage::new("Remove unused networks", json!({})),
                    podman(acc, &["network", "prune", "--force"])?,
                    120,
                )],
                verify: Some(info_check(state)?),
            }
        }
        "volume.create" => {
            let name = s("name");
            let options = a.get("options").and_then(texts).unwrap_or_default();
            let labels = a.get("labels").and_then(texts).unwrap_or_default();
            if !VOLUME.is_match(&name)
                || !options.iter().all(|o| VOLUME_OPTION.is_match(o))
                || !labels.iter().all(|l| LABEL.is_match(l))
            {
                return Err(unchanged(
                    ErrorCode::Validation,
                    "the volume name, options or labels are invalid",
                    None,
                ));
            }
            if scope.volumes.iter().any(|v| v["name"] == name.as_str()) {
                return Err(unchanged(
                    ErrorCode::Conflict,
                    "a volume with this name exists",
                    None,
                ));
            }
            let mut tail = strings(&["volume", "create"]);
            for o in &options {
                tail.extend(["--opt".to_owned(), o.clone()]);
            }
            for l in &labels {
                tail.extend(["--label".to_owned(), l.clone()]);
            }
            tail.push(name.clone());
            let want = name.clone();
            OpJob {
                kind: "volume.create",
                summary: StoredMessage::new(
                    "Create the volume {name} of {user}",
                    json!({ "name": name, "user": user }),
                ),
                steps: vec![step(
                    "create",
                    StoredMessage::new("Create the volume {name}", json!({ "name": name })),
                    podman_argv(acc, &tail)?,
                    120,
                )],
                verify: Some(verify_read(
                    state,
                    podman(acc, &["volume", "ls", "--format", "json"])?,
                    move |out| {
                        parse_volumes(Engine::Podman, out)
                            .is_some_and(|rows| rows.iter().any(|r| r["name"] == want.as_str()))
                    },
                )),
            }
        }
        "volume.remove" => {
            let name = s("name");
            if !VOLUME.is_match(&name) || !scope.volumes.iter().any(|v| v["name"] == name.as_str())
            {
                return Err(unchanged(
                    ErrorCode::NotFound,
                    "the volume is not in the observed store",
                    None,
                ));
            }
            if reg.stacks.iter().flat_map(stack_volumes).any(|v| v == name) {
                return Err(in_use("a stack uses this volume"));
            }
            let gone = name.clone();
            OpJob {
                kind: "volume.remove",
                summary: StoredMessage::new(
                    "Remove the volume {name} of {user}",
                    json!({ "name": name, "user": user }),
                ),
                steps: vec![step(
                    "remove",
                    StoredMessage::new("Remove the volume {name}", json!({ "name": name })),
                    podman(acc, &["volume", "rm", &name])?,
                    120,
                )],
                verify: Some(verify_read(
                    state,
                    podman(acc, &["volume", "ls", "--format", "json"])?,
                    move |out| {
                        parse_volumes(Engine::Podman, out)
                            .is_some_and(|rows| !rows.iter().any(|r| r["name"] == gone.as_str()))
                    },
                )),
            }
        }
        "volume.prune" => {
            // Stack volumes outlive their stopped containers; podman would count them unused and destroy the data.
            let saved: BTreeSet<String> = reg.stacks.iter().flat_map(stack_volumes).collect();
            let targets: Vec<String> = scope
                .dangling
                .iter()
                .filter(|v| !saved.contains(*v))
                .take(32)
                .cloned()
                .collect();
            let mut steps = Vec::new();
            for (i, v) in targets.iter().enumerate() {
                steps.push(step(
                    &format!("remove-{i}"),
                    StoredMessage::new("Remove the volume {name}", json!({ "name": v })),
                    podman(acc, &["volume", "rm", v])?,
                    120,
                ));
            }
            OpJob {
                kind: "volume.prune",
                summary: StoredMessage::new(
                    "Remove the unused volumes of {user}",
                    json!({ "user": user }),
                ),
                steps,
                verify: Some(verify_read(
                    state,
                    podman(acc, &["volume", "ls", "--format", "json"])?,
                    move |out| {
                        parse_volumes(Engine::Podman, out).is_some_and(|rows| {
                            !rows
                                .iter()
                                .any(|r| targets.iter().any(|t| r["name"] == t.as_str()))
                        })
                    },
                )),
            }
        }
        "engine.repair" => OpJob {
            kind: "engine.repair",
            summary: StoredMessage::new(
                "Repair the container storage of {user}",
                json!({ "user": user }),
            ),
            steps: vec![step(
                "repair",
                StoredMessage::new("Repair container storage", json!({})),
                podman(acc, &["system", "migrate"])?,
                300,
            )],
            verify: Some(info_check(state)?),
        },
        "stack.update" => {
            let st = stack_of(reg, &s("name"))?;
            let images: Vec<String> = stack_images(st)
                .into_iter()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .take(16)
                .collect();
            for i in &images {
                assert_trusted_image(&policy, i)?;
            }
            let units = stack_units(&user, st);
            reset_failed(state, &units).await;
            let mut steps = Vec::new();
            for (i, image) in images.iter().enumerate() {
                steps.push(step(
                    &format!("pull-{i}"),
                    StoredMessage::new("Pull the image {image}", json!({ "image": image })),
                    podman(acc, &["image", "pull", image])?,
                    900,
                ));
            }
            if st.enabled {
                steps.push(step(
                    "restart",
                    StoredMessage::new("Restart the stack {name}", json!({ "name": st.name })),
                    strings(&[SYSTEMCTL, "restart", "--", &units[0]]),
                    300,
                ));
            }
            let (exec, enabled) = (state.executor.clone(), st.enabled);
            let verify: Verify = Box::new(move || {
                Box::pin(async move {
                    if !enabled {
                        return Ok(json!({ "verified": true }));
                    }
                    let mut argv = strings(&[
                        SYSTEMCTL,
                        "show",
                        "-p",
                        "Id",
                        "-p",
                        "LoadState",
                        "-p",
                        "ActiveState",
                        "--",
                    ]);
                    argv.extend(units.iter().cloned());
                    let out = exec
                        .run_command(&argv)
                        .await
                        .ok()
                        .filter(|r| r.ok)
                        .ok_or("systemd did not report the stack units")?;
                    let states = parse_unit_states(&out.stdout, &units);
                    let down: Vec<&String> = units
                        .iter()
                        .filter(|u| !matches!(state_name(states.get(*u)), "running" | "starting"))
                        .collect();
                    if down.is_empty() {
                        Ok(json!({ "verified": true }))
                    } else {
                        Err(format!(
                            "not running after the update: {}",
                            down.iter()
                                .map(|u| u.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        ))
                    }
                })
            });
            OpJob {
                kind: "stack.update",
                summary: StoredMessage::new(
                    "Update the images of {stack} for {user}",
                    json!({ "stack": st.name, "user": user }),
                ),
                steps,
                verify: Some(verify),
            }
        }
        _ => return direct_op(state, actor, &snapshot, acc, &scope, &policy, &op, &a).await,
    };
    submit(state, actor, acc, &op, job).await
}

/// The operations that change saved state or sign in to a registry, answered in the request.
#[allow(clippy::too_many_arguments)]
async fn direct_op(
    state: &AgentAppState,
    actor: &str,
    snapshot: &StateSnapshot,
    acc: &AccountRecord,
    scope: &Scope,
    policy: &CtrPolicy,
    op: &str,
    a: &Map<String, Value>,
) -> Result<Value> {
    let s = |k: &str| a.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
    let user = acc.account.username.clone();
    let reg = &scope.registry;
    let done = json!({ "op": op, "changed": true });
    match op {
        "registry.login" => {
            let (host, username) = (s("host"), s("username"));
            if !is_registry_host(&host) || !is_login_name(&username) {
                return Err(unchanged(
                    ErrorCode::Validation,
                    "a registry host and a user name are required",
                    None,
                ));
            }
            if !policy.registries.iter().any(|r| r.host == host) {
                return Err(unchanged(
                    ErrorCode::PreconditionFailed,
                    "add this registry to the trust policy first",
                    Some("untrusted_registry"),
                ));
            }
            let auth = auth_file(acc);
            let argv = podman(
                acc,
                &[
                    "login",
                    "--username",
                    &username,
                    "--password-stdin",
                    "--authfile",
                    &auth,
                    &host,
                ],
            )?;
            // The password reaches podman on stdin only: never in argv, a file or a log.
            let password = s("password");
            let r = state
                .executor
                .run_command_input(&argv, None, Some(password.as_bytes()))
                .await?;
            if !r.ok {
                let said = format!("{}{}", r.stdout, r.stderr).to_ascii_lowercase();
                if [
                    "unauthorized",
                    "denied",
                    "incorrect",
                    "invalid username",
                    "401",
                    "403",
                ]
                .iter()
                .any(|w| said.contains(w))
                {
                    return Err(unchanged(
                        ErrorCode::PreconditionFailed,
                        "the registry refused these credentials",
                        Some("AUTH_FAILED"),
                    ));
                }
                return Err(unchanged(
                    ErrorCode::ServiceUnavailable,
                    "the registry could not be reached",
                    Some("registry_unreachable"),
                ));
            }
            let login = RegistryLogin {
                host: host.clone(),
                username,
            };
            save_runtime(state, actor, acc, |r| {
                let mut next = r.clone();
                next.logins.retain(|l| l.host != host);
                next.logins.push(login);
                Ok(next)
            })
            .await?;
            Ok(done)
        }
        "registry.logout" => {
            let host = s("host");
            if !is_registry_host(&host) {
                return Err(unchanged(
                    ErrorCode::Validation,
                    "a registry host is required",
                    None,
                ));
            }
            if !reg.logins.iter().any(|l| l.host == host) {
                return Err(unchanged(
                    ErrorCode::NotFound,
                    "no login is saved for this registry",
                    None,
                ));
            }
            // Without the engine the auth file stays; it is the account's own file and no saved pull uses it.
            let _ = state
                .executor
                .run_command(&podman(
                    acc,
                    &["logout", "--authfile", &auth_file(acc), &host],
                )?)
                .await;
            save_runtime(state, actor, acc, |r| {
                let mut next = r.clone();
                next.logins.retain(|l| l.host != host);
                Ok(next)
            })
            .await?;
            Ok(done)
        }
        "stack.save" => {
            let name = s("name");
            if let Some(t) = a["template"].as_str()
                && !policy.templates.iter().any(|x| x.name == t)
            {
                return Err(unchanged(
                    ErrorCode::NotFound,
                    "this template is not in the container policy",
                    None,
                ));
            }
            let input = StackInput {
                name: name.clone(),
                yaml: s("yaml"),
                env: a["env"].as_str().map(str::to_owned),
                notes: s("notes"),
                app: None,
                limits: None,
            };
            let existed = save_stack(state, actor, snapshot, acc, policy, input).await?;
            let saved = read_registry(state.store.root_dir(), &acc.account.username)?;
            let st = stack_of(&saved, &name)?;
            if existed && st.enabled {
                systemctl(state, "restart", &stack_units(&user, st)[0]).await?;
            }
            Ok(done)
        }
        "app.install" => {
            let (_, app) = crate::ctr_apps::find(&s("app")).await?;
            let version = s("version");
            let release = app
                .releases
                .iter()
                .find(|r| r.version == version)
                .ok_or_else(|| {
                    unchanged(
                        ErrorCode::NotFound,
                        "this version is not in the index of this server",
                        Some("application_version_unknown"),
                    )
                })?;
            let name = s("name");
            if reg.stacks.iter().any(|x| x.name == name) {
                return Err(unchanged(
                    ErrorCode::Conflict,
                    "a stack with this name exists",
                    None,
                ));
            }
            free_of_data(&stack_folder(&acc.account.home, &name))?;
            let (bind, port) = (s("bind"), a["port"].to_string());
            let url = match a["url"].as_str().map(|url| url.trim_end_matches('/')) {
                None | Some("") if bind == "127.0.0.1" => format!("http://127.0.0.1:{port}"),
                None | Some("") => format!("http://{}:{port}", acc.account.primary_domain),
                Some(url) if is_address(url) => url.to_owned(),
                Some(_) => {
                    return Err(unchanged(
                        ErrorCode::Validation,
                        "the address must start with http:// or https:// and name a host",
                        None,
                    ));
                }
            };
            let place = [("BIND", bind), ("HOST_PORT", port), ("URL", url)]
                .map(|(k, v)| (k.to_owned(), v))
                .into();
            let input = StackInput {
                name,
                yaml: app.compose.clone(),
                env: Some(crate::ctr_apps::environment(&app, release, place, || {
                    random_hex(18)
                })?),
                notes: String::new(),
                app: Some(s("app")),
                limits: Some(StackLimits {
                    memory_mb: a["memoryMb"].as_u64(),
                    cpu_percent: a["cpuPercent"].as_u64(),
                }),
            };
            if let Some(plan) = snapshot.plans.iter().find(|p| p.id == acc.account.plan_id) {
                let services = parse_compose_services(
                    &input.name,
                    &input.yaml,
                    input.env.as_deref().unwrap_or_default(),
                )?;
                assert_process_room(services.len(), acc.effective_resources(plan).max_processes)?;
            }
            let secrets = crate::ctr_apps::secrets(&app, input.env.as_deref().unwrap_or_default())?;
            save_stack(state, actor, snapshot, acc, policy, input).await?;
            Ok(json!({ "op": op, "changed": true, "secrets": secrets }))
        }
        "app.secrets" => {
            let st = stack_of(reg, &s("name"))?;
            let id = st.app.as_deref().unwrap_or_default();
            let (_, app) = crate::ctr_apps::find(id).await?;
            let secrets = crate::ctr_apps::secrets(&app, &st.env)?;
            Ok(json!({ "op": op, "changed": false, "secrets": secrets }))
        }
        "app.update" => {
            let st = stack_of(reg, &s("name"))?;
            update_app(state, actor, snapshot, acc, policy, st).await?;
            Ok(done)
        }
        "stack.start" | "stack.stop" => {
            let name = s("name");
            let st = stack_of(reg, &name)?;
            let enabled = op == "stack.start";
            let units = stack_units(&user, st);
            if enabled {
                reset_failed(state, &units).await;
            }
            save_runtime(state, actor, acc, |r| {
                let mut next = r.clone();
                if let Some(st) = next.stacks.iter_mut().find(|x| x.name == name)
                    && st.enabled != enabled
                {
                    st.enabled = enabled;
                    st.updated_at = now_iso_utc();
                }
                Ok(next)
            })
            .await?;
            if enabled && st.enabled {
                for unit in &units {
                    systemctl(state, "start", unit).await?;
                }
            }
            Ok(done)
        }
        "stack.remove" => {
            let name = s("name");
            stack_of(reg, &name)?;
            save_runtime(state, actor, acc, |r| {
                let mut next = r.clone();
                next.stacks.retain(|x| x.name != name);
                Ok(next)
            })
            .await?;
            Ok(done)
        }
        "stack.restart" => {
            let st = stack_of(reg, &s("name"))?;
            if !st.enabled {
                return Err(unchanged(
                    ErrorCode::PreconditionFailed,
                    "start the stack first",
                    None,
                ));
            }
            // A service joined to the first one restarts with it through BindsTo=, unless it had
            // stopped for good.
            let units = stack_units(&user, st);
            systemctl(state, "restart", &units[0]).await?;
            for unit in &units[1..] {
                systemctl(state, "start", unit).await?;
            }
            Ok(done)
        }
        "stack.restart-policy" => {
            let (name, service) = (s("name"), s("service"));
            let st = stack_of(reg, &name)?;
            let restart = Restart::parse(&s("restart")).unwrap_or(Restart::OnFailure);
            if !parse_compose_services(&st.name, &st.yaml, &st.env)?
                .iter()
                .any(|x| x.name == service)
            {
                return Err(unchanged(ErrorCode::NotFound, "service not found", None));
            }
            save_runtime(state, actor, acc, |r| {
                let mut next = r.clone();
                if let Some(st) = next.stacks.iter_mut().find(|x| x.name == name) {
                    st.restart.insert(service, restart);
                    st.updated_at = now_iso_utc();
                }
                Ok(next)
            })
            .await?;
            Ok(done)
        }
        "stack.network" => {
            let (name, network) = (s("name"), s("network"));
            let connected = a["connected"].as_bool().unwrap_or(false);
            let st = stack_of(reg, &name)?;
            if connected && !scope.networks.iter().any(|n| n["name"] == network.as_str()) {
                return Err(unchanged(
                    ErrorCode::NotFound,
                    "the network is not in the observed store",
                    None,
                ));
            }
            let mut networks: Vec<String> = st
                .networks
                .iter()
                .filter(|n| **n != network)
                .cloned()
                .collect();
            if connected {
                networks.push(network);
            }
            if networks.len() > MAX_NETWORKS {
                return Err(unchanged(
                    ErrorCode::LimitExceeded,
                    "a stack joins at most 4 networks",
                    None,
                ));
            }
            let next = save_runtime(state, actor, acc, |r| {
                let mut next = r.clone();
                if let Some(st) = next.stacks.iter_mut().find(|x| x.name == name) {
                    st.networks = networks;
                    st.updated_at = now_iso_utc();
                }
                Ok(next)
            })
            .await?;
            let st = stack_of(&next, &name)?;
            if st.enabled {
                systemctl(state, "restart", &stack_units(&user, st)[0]).await?;
            }
            Ok(done)
        }
        _ => Err(unchanged(
            ErrorCode::Validation,
            "the container operation is invalid",
            None,
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_application_is_not_installed_over_the_data_of_an_earlier_one() {
        let home = crate::test_dir::TestDir::new("xpanel-app-data");
        let folder = home.join("ghost");
        let asked = || free_of_data(folder.to_str().unwrap());
        assert!(asked().is_ok());
        std::fs::create_dir(&folder).unwrap();
        assert!(asked().is_ok());
        std::fs::create_dir(folder.join("database")).unwrap();
        assert_eq!(
            asked().unwrap_err().detail["reason"],
            json!("application_data_left")
        );
    }

    #[test]
    fn a_refused_container_says_what_podman_said() {
        // Newest line first, as the journal is read.
        let log = "exit code: 127\nError: unable to start container \"web\": no such image\nError: older\n";
        let reason = latest_error(log);
        assert_eq!(
            undone(true, reason).message,
            "the change did not pass the server configuration tests and was undone: unable to start container \"web\": no such image"
        );
        let plain = undone(true, latest_error("web: ready\n"));
        assert!(plain.message.ends_with("was undone"), "{}", plain.message);
    }

    #[test]
    fn a_refused_download_says_what_the_registry_said() {
        let refused = "Error: initializing source: manifest unknown\ntime=\"x\" level=warning msg=\"no dbus-launch\"\n";
        assert_eq!(
            pull_refusal(refused),
            "initializing source: manifest unknown"
        );
        let several = "Error: reading manifest 1: errors:\ndenied: access is denied\nunauthorized: authentication required\n\ntime=\"x\" level=warning\n";
        assert_eq!(
            pull_refusal(several),
            "reading manifest 1: errors: denied: access is denied; unauthorized: authentication required"
        );
        assert_eq!(pull_refusal("a\nno route\n"), "no route");
        assert_eq!(pull_refusal(""), "");
    }

    #[test]
    fn a_read_refused_a_thread_names_the_account_task_limit() {
        assert!(hit_task_limit(
            "runtime/cgo: pthread_create failed: Resource temporarily unavailable\nSIGABRT: abort"
        ));
        assert!(!hit_task_limit("Error: cannot connect to Podman socket"));
    }
    use crate::account_runtime::tests::account;

    fn command(ok: bool, output: &str) -> CommandResult {
        CommandResult {
            ok,
            code: if ok { 0 } else { 125 },
            stdout: if ok { output.to_owned() } else { String::new() },
            stderr: if ok { String::new() } else { output.to_owned() },
        }
    }

    #[test]
    fn an_undone_stack_is_removed_as_the_account_in_its_user_namespace() {
        let argv = remove_folder_argv(&account(), "shop").unwrap();
        let at = argv.iter().position(|a| a == PODMAN).unwrap();
        assert_eq!(
            argv[at..],
            [
                PODMAN,
                "--cgroup-manager=cgroupfs",
                "unshare",
                "/usr/bin/rm",
                "-rf",
                "--",
                "/home/alice/containers/shop"
            ]
        );
        assert!(argv[..at].iter().any(|a| a.starts_with("User=")));
    }

    #[test]
    fn an_app_is_refused_in_a_plan_that_cannot_hold_its_containers() {
        let refused = assert_process_room(2, Limit::Bounded(64)).unwrap_err();
        assert_eq!(refused.code, ErrorCode::LimitExceeded);
        assert!(
            refused
                .message
                .contains("at least 128 processes; this plan allows 64")
        );
        assert!(assert_process_room(2, Limit::Bounded(128)).is_ok());
        assert!(assert_process_room(2, Limit::Unlimited).is_ok());
        assert!(assert_process_room(1, Limit::Bounded(64)).is_ok());
    }

    #[test]
    fn the_address_of_an_application_is_a_web_address() {
        for good in [
            "https://notes.example",
            "http://10.0.0.5:20080",
            "https://a.example/notes",
        ] {
            assert!(is_address(good), "{good}");
        }
        for bad in [
            "notes.example",
            "https://",
            "ftp://a.example",
            "https://a b",
            "https://a\nB=1",
            "https://$x",
        ] {
            assert!(!is_address(bad), "{bad}");
        }
    }

    #[test]
    fn only_a_missing_rootless_pause_process_permits_recovery() {
        let missing = r#"Error: invalid internal status, try resetting the pause process with "podman system migrate": could not find any running process: no such process"#;
        assert!(stale_pause(&command(false, &format!("{missing}\n"))));
        for other in [
            missing.replace("no such process", "permission denied"),
            format!("warning\n{missing}"),
            format!("{missing}\npthread_create failed"),
            "Error: try podman system migrate".to_owned(),
        ] {
            assert!(!stale_pause(&command(false, &other)));
        }
        let mut partial = command(false, missing);
        partial.stdout = "[]".into();
        assert!(!stale_pause(&partial));
        let mut timeout = command(false, missing);
        timeout.code = -1;
        assert!(!stale_pause(&timeout));
    }

    struct PodmanHost {
        answers: std::sync::Mutex<std::vec::IntoIter<CommandResult>>,
        calls: std::sync::Mutex<Vec<Vec<String>>>,
    }

    impl PodmanHost {
        fn new(answers: Vec<CommandResult>) -> Self {
            Self {
                answers: std::sync::Mutex::new(answers.into_iter()),
                calls: Default::default(),
            }
        }
    }

    impl HostRun for PodmanHost {
        async fn run(&self, argv: Vec<String>) -> CommandResult {
            self.calls.lock().unwrap().push(argv);
            self.answers
                .lock()
                .unwrap()
                .next()
                .expect("unexpected command")
        }

        async fn read(&self, _: &str) -> Option<String> {
            panic!("unexpected file read")
        }
    }

    #[tokio::test]
    async fn stale_pause_migrates_only_in_the_idle_account_and_retries_once() {
        let acc = account();
        let registry = RuntimeRegistry::default();
        for success in [true, false] {
            let retry = command(success, if success { "[]" } else { "still unavailable" });
            let host = PodmanHost::new(vec![
                command(true, "    0\n 1200\n"),
                command(true, ""),
                retry.clone(),
            ]);
            assert_eq!(
                repair_idle_store(&host, &acc, &registry).await.unwrap(),
                Some(retry)
            );
            assert_eq!(
                *host.calls.lock().unwrap(),
                vec![
                    strings(&["/usr/bin/ps", "-e", "-o", "uid="]),
                    podman(&acc, &["system", "migrate"]).unwrap(),
                    podman(&acc, &["ps", "--all", "--format", "json"]).unwrap(),
                ]
            );
        }
        let failed = PodmanHost::new(vec![command(true, "0\n"), command(false, "failed")]);
        assert!(
            repair_idle_store(&failed, &acc, &registry)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn stale_pause_never_migrates_a_busy_or_unverified_store() {
        let acc = account();
        let mut registry = RuntimeRegistry::default();
        for result in [
            command(true, "0\n 1001\n"),
            command(true, ""),
            command(true, "0\n 10"),
            command(true, "0\nunknown\n"),
            command(false, "process table unavailable"),
        ] {
            let host = PodmanHost::new(vec![result]);
            assert!(
                repair_idle_store(&host, &acc, &registry)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        let host = PodmanHost::new(Vec::new());
        registry
            .containers
            .push(crate::account_runtime::ContainerRecord {
                name: "app".into(),
                image: "app".into(),
                env: Default::default(),
                publish: None,
                mounts: Vec::new(),
                enabled: true,
                updated_at: String::new(),
            });
        assert!(
            repair_idle_store(&host, &acc, &registry)
                .await
                .unwrap()
                .is_none()
        );
        registry.containers.clear();
        registry.stacks.push(StackRecord {
            name: "stack".into(),
            yaml: String::new(),
            env: String::new(),
            notes: String::new(),
            app: None,
            enabled: true,
            updated_at: String::new(),
            restart: Default::default(),
            networks: Vec::new(),
            limits: StackLimits::default(),
        });
        assert!(
            repair_idle_store(&host, &acc, &registry)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn account_podman_runs_as_the_account_in_its_sandbox() {
        let argv = podman(
            &account(),
            &["image", "pull", "docker.io/library/nginx:1.27"],
        )
        .unwrap();
        assert_eq!(
            argv,
            [
                "/usr/bin/systemd-run",
                "--pipe",
                "--wait",
                "--collect",
                "--quiet",
                "--working-directory=/home/alice",
                "--property",
                "RuntimeMaxSec=3600s",
                "--property",
                "User=1001",
                "--property",
                "Group=1001",
                "--property",
                "Slice=xpanel-1001.slice",
                "--property",
                "RuntimeDirectory=xpanel-ctr/alice",
                "--property",
                "RuntimeDirectoryMode=0700",
                "--property",
                "RuntimeDirectoryPreserve=yes",
                "--property",
                "PrivateTmp=yes",
                "--property",
                "ProtectHome=tmpfs",
                "--property",
                "BindPaths=/home/alice",
                "--setenv=HOME=/home/alice",
                "--setenv=XDG_RUNTIME_DIR=/run/xpanel-ctr/alice",
                "--",
                "/usr/bin/podman",
                "--cgroup-manager=cgroupfs",
                "image",
                "pull",
                "docker.io/library/nginx:1.27",
            ]
        );
        let mut system = account();
        system.account.uid = 0;
        assert!(
            podman(&system, &["ps"]).is_err(),
            "a system uid never reaches a store"
        );
    }

    #[test]
    fn host_actions_take_one_full_id_and_stop_waits() {
        let id = "a".repeat(64);
        assert_eq!(
            engine_action_argv(Engine::Docker, "stop", &id).unwrap(),
            ["/usr/bin/docker", "stop", "--time", "30", "--", id.as_str()]
        );
        assert_eq!(
            engine_action_argv(Engine::Podman, "start", &id).unwrap(),
            ["/usr/bin/podman", "start", "--", id.as_str()]
        );
        assert!(engine_action_argv(Engine::Podman, "rm", &id).is_none());
        assert!(engine_action_argv(Engine::Podman, "stop", "abc").is_none());
        assert!(
            engine_action_argv(Engine::Podman, "stop", &format!("--all{}", "a".repeat(59)))
                .is_none()
        );
    }

    #[test]
    fn engine_output_is_parsed_strictly() {
        let id = "b".repeat(64);
        let ps = json!([{ "Id": id, "Names": ["web"], "Image": "docker.io/library/nginx:1", "State": "running",
            "Status": "Up 2 hours", "ImageID": "c".repeat(64),
            "Ports": [{ "host_ip": "127.0.0.1", "container_port": 80, "host_port": 8080, "range": 1, "protocol": "tcp" }] }])
        .to_string();
        let rows = parse_containers(Engine::Podman, &ps).unwrap();
        assert_eq!(rows[0].ports, ["127.0.0.1:8080->80/tcp"]);
        // As Podman 3.4 on Ubuntu 22.04 answers.
        let podman3 = json!([{ "Id": id, "Names": ["web"], "Image": "docker.io/library/nginx:1", "State": "running",
            "Status": "Up 2 minutes ago (starting)", "Networks": null,
            "Ports": [{ "hostPort": 20000, "containerPort": 80, "protocol": "tcp", "hostIP": "127.0.0.1" }] }])
        .to_string();
        let rows3 = parse_containers(Engine::Podman, &podman3).unwrap();
        assert_eq!(rows3[0].ports, ["127.0.0.1:20000->80/tcp"]);
        let docker = format!(
            "{{\"ID\":\"{id}\",\"Names\":\"db,alias\",\"Image\":\"mariadb:11\",\"State\":\"exited\",\"Status\":\"Exited (0) 3 minutes ago\",\"Ports\":\"\"}}\n"
        );
        assert_eq!(
            parse_containers(Engine::Docker, &docker).unwrap()[0].name,
            "db"
        );
        assert!(parse_containers(Engine::Podman, &ps.replace("web", "../x")).is_none());
        let stats = json!([{ "name": "web", "cpu_percent": "1.50%", "mem_usage": "12MB / 1GB", "net_io": "1kB / 2kB" }]).to_string();
        assert_eq!(
            parse_stats(Engine::Podman, &stats, &rows).unwrap()[0]["cpu"],
            "1.50%"
        );
        let images = json!([{ "Id": "c".repeat(64), "RepoTags": ["docker.io/library/nginx:1"], "Size": 2_500_000 }]).to_string();
        assert_eq!(
            parse_images(Engine::Podman, &images).unwrap()[0]["size"],
            "2.5 MB"
        );
        let podman3 = json!([{ "Id": "c".repeat(64), "RepoTags": null, "Names": ["docker.io/library/nginx:1"] }]);
        assert_eq!(
            parse_images(Engine::Podman, &podman3.to_string()).unwrap()[0]["tags"],
            json!(["docker.io/library/nginx:1"])
        );
        let search = json!([{ "Name": "docker.io/library/nginx", "Description": "web  server", "Stars": 5, "Official": "[OK]" },
            { "Name": "evil.example.com/x", "Description": "", "Stars": 1, "Official": "" }]).to_string();
        let found = parse_search(&search, |n| n.starts_with("docker.io/")).unwrap();
        assert_eq!(
            found,
            [
                json!({ "name": "docker.io/library/nginx", "description": "web server", "stars": 5, "official": true })
            ]
        );
        let inspect = json!([{ "Id": id, "Name": "/web", "State": { "Status": "running", "StartedAt": "2026-12-01T00:00:00Z", "ExitCode": 0 },
            "Config": { "Image": "nginx:1", "Env": ["SECRET=x"] }, "NetworkSettings": { "Ports": { "80/tcp": [{ "HostIp": "127.0.0.1", "HostPort": "8080" }] } },
            "Mounts": [{ "Type": "volume", "Name": "shop_data", "Destination": "/data", "RW": false }] }]).to_string();
        let facts = parse_inspect(&inspect).unwrap();
        assert_eq!(facts["ports"], json!(["127.0.0.1:8080->80/tcp"]));
        assert_eq!(facts["mounts"][0]["readOnly"], true);
        assert!(
            !facts.to_string().contains("SECRET"),
            "the environment is never read"
        );
    }

    #[test]
    fn op_requests_have_one_exact_shape_per_operation() {
        let rev = "d".repeat(64);
        let req = |action: Value| json!({ "account": "alice", "expectedRevision": rev, "action": action });
        assert!(
            op_request(&req(
                json!({ "op": "image.pull", "image": "docker.io/library/nginx:1" })
            ))
            .is_ok()
        );
        assert!(
            op_request(&req(
                json!({ "op": "image.pull", "image": "x", "extra": 1 })
            ))
            .is_err()
        );
        assert!(op_request(&req(json!({ "op": "registry.login", "host": "ghcr.io", "username": "u", "password": "" }))).is_err());
        assert!(op_request(&req(json!({ "op": "app.install", "app": "gitea", "name": "git", "version": "1.22", "bind": "10.0.0.1", "port": 3000, "url": null, "memoryMb": null, "cpuPercent": null }))).is_err());
        assert!(op_request(&req(json!({ "op": "container.run", "image": "x" }))).is_err());
        assert!(op_request(&json!({ "account": "alice", "expectedRevision": "x", "action": { "op": "image.prune" } })).is_err());
        for (opt, ok) in [
            ("type=tmpfs", true),
            ("o=size=64m,mode=700", true),
            ("device=/etc", false),
            ("o=bind", false),
        ] {
            assert_eq!(VOLUME_OPTION.is_match(opt), ok, "{opt}");
        }
    }

    #[test]
    fn network_helpers_find_overlaps_and_listening_ports() {
        assert!(subnets_overlap("10.88.0.0/16", "10.88.4.0/24"));
        assert!(!subnets_overlap("10.88.0.0/16", "10.89.0.0/16"));
        assert!(subnets_overlap("fd00::/64", "fd00::/48"));
        assert!(
            is_cidr("10.1.0.0/24", false)
                && !is_cidr("10.1.0.0/31", false)
                && !is_cidr("fd00::/64", false)
        );
        let tcp = "  sl  local_address rem_address   st\n   0: 00000000:1F90 00000000:0000 0A 0\n   1: 0100007F:0050 00000000:0000 01 0\n";
        assert_eq!(listening_ports(tcp, "0A"), BTreeSet::from([8080]));
    }
}
