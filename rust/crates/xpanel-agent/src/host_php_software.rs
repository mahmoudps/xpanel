//! Host PHP and software handlers for `/host/php/*` and `/host/software/*`.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::Path;

use crate::host_jobs::job_summary;
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, StoredMessage};

use crate::crypto_util::sha256_hex;
use crate::error::{host_gated, xpanel_err, xpanel_err_detail};
use crate::executor::{HostAction, LinuxHostExecutor};
use crate::ports::{DurableJobRecord, now_iso_millis_utc, now_iso_utc};
use crate::routes::AgentAppState;

fn first_bin(candidates: &[&str]) -> Option<String> {
    candidates
        .iter()
        .find(|p| Path::new(p).exists())
        .map(|p| (*p).to_owned())
}

fn parse_query_map(query: Option<&str>) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Some(q) = query else { return out };
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let mut parts = pair.splitn(2, '=');
        let k = parts.next().unwrap_or("");
        let v = parts.next().unwrap_or("");
        if !k.is_empty() {
            out.insert(k.to_owned(), v.to_owned());
        }
    }
    out
}

fn rev_of(tag: &str, val: &Value) -> String {
    sha256_hex(format!("{tag}:{val}").as_bytes())
}

async fn systemd_status(
    state: &AgentAppState,
    unit: &str,
) -> Option<(String, String, String, String)> {
    let ctl = first_bin(&["/usr/bin/systemctl", "/bin/systemctl"])?;
    let res = state
        .executor
        .run_command(&[
            ctl,
            "show".to_owned(),
            unit.to_owned(),
            "--property=LoadState,ActiveState,SubState,UnitFileState".to_owned(),
        ])
        .await
        .ok()?;
    if !res.ok {
        return None;
    }
    let mut map = HashMap::new();
    for line in res.stdout.lines() {
        if let Some((k, v)) = line.split_once('=') {
            map.insert(k.trim().to_owned(), v.trim().to_owned());
        }
    }
    Some((
        map.remove("LoadState")
            .unwrap_or_else(|| "not-found".to_owned()),
        map.remove("ActiveState")
            .unwrap_or_else(|| "inactive".to_owned()),
        map.remove("SubState").unwrap_or_else(|| "dead".to_owned()),
        map.remove("UnitFileState")
            .unwrap_or_else(|| "disabled".to_owned()),
    ))
}

/// Host PHP observation. The default version, assignments, php.ini values, pool defaults and
/// function exceptions are desired state the panel saves and the compiler renders into the pools.
pub async fn dispatch_php(
    state: &AgentAppState,
    actor: &str,
    method: &str,
    subpath: &str,
    _query: Option<&str>,
    body: &Value,
) -> Result<Value> {
    match (method, subpath) {
        ("GET", "inventory") => handle_php_inventory(state).await,
        ("GET", "manage") => crate::host_packages::php_manage_view(state).await,
        ("POST", "manage/preview") => crate::host_packages::php_preview(state, body).await,
        ("POST", "manage/apply") => crate::host_packages::php_apply(state, body, actor).await,
        _ => Err(xpanel_err(
            ErrorCode::NotFound,
            format!("PHP route /host/php/{subpath} not found"),
        )),
    }
}

async fn handle_php_inventory(state: &AgentAppState) -> Result<Value> {
    let profile = crate::host_packages::profile(state)?;
    let mut versions = Vec::new();
    for v in xpanel_os::validate::SUPPORTED_PHP_VERSIONS {
        let cli = profile.php_binary(v)?;
        let fpm_installed = Path::new(&profile.php_fpm_binary(v)?).exists();
        let cli_installed = Path::new(&cli).exists();
        if !fpm_installed && !cli_installed {
            continue;
        }
        let listed = if cli_installed {
            let argv = [cli, "-m".to_owned()];
            state.executor.run_command(&argv).await.ok()
        } else {
            None
        };
        let modules: Vec<&str> = listed
            .iter()
            .filter(|r| r.ok)
            .flat_map(|r| r.stdout.lines())
            .filter(|l| !l.is_empty() && !l.starts_with('['))
            .map(str::trim)
            .collect();
        versions.push(json!({
            "version": v,
            "installed": true,
            "fpmInstalled": fpm_installed,
            "modules": modules,
        }));
    }
    Ok(json!({
        "state": "read",
        "source": match profile.package_manager {
            xpanel_os::PackageManager::Apt => "dpkg",
            xpanel_os::PackageManager::Dnf => "rpm",
        },
        "observedAt": now_iso_millis_utc(),
        "versions": versions,
    }))
}

pub async fn dispatch_software(
    state: &AgentAppState,
    actor: &str,
    method: &str,
    subpath: &str,
    query: Option<&str>,
    body: &Value,
) -> Result<Value> {
    let q = parse_query_map(query);
    match subpath {
        "addon-services" => handle_addon_services(state).await,
        "addon-services/config" if matches!(method, "POST" | "PUT") => {
            apply_addon_config(state, body).await
        }
        "addon-services/config" => Ok(handle_addon_config()),
        "addon-services/action" if method == "POST" => handle_addon_action(state, body).await,
        "containers" => Ok(crate::ctr_workspace::host_view(state).await),
        "containers/engine" => Ok(crate::ctr_workspace::engine_view(state).await),
        "containers/accounts" => crate::ctr_workspace::accounts_view(state).await,
        "containers/scope" => {
            crate::ctr_workspace::scope_view(state, q.get("account").map(String::as_str)).await
        }
        "containers/detail" => crate::ctr_workspace::detail_view(state, &q).await,
        "containers/stack-logs" => crate::ctr_workspace::stack_logs(state, &q).await,
        "containers/search" => crate::ctr_workspace::search_view(state, &q).await,
        "containers/policy" if method == "POST" => {
            crate::ctr_workspace::policy_save(state, actor, body).await
        }
        "containers/policy" => crate::ctr_workspace::policy_view(state),
        "containers/catalog" if method == "POST" => {
            crate::ctr_workspace::catalog_import(state, body).await
        }
        "containers/action" if method == "POST" => {
            crate::ctr_workspace::host_action(state, actor, body).await
        }
        "containers/op" if method == "POST" => crate::ctr_workspace::op(state, actor, body).await,
        "deployments" => handle_deployments(state, q.get("account").map(String::as_str)),
        "deployments/inspect" if method == "POST" => handle_deployment_inspect(state, body).await,
        "deployments/pull" if method == "POST" => handle_deployment_pull(state, body).await,
        "distro-packages" => {
            crate::host_packages::center_view(state, q.get("page").map(String::as_str)).await
        }
        "distro-packages/preview" if method == "POST" => {
            crate::host_packages::center_preview(state, body).await
        }
        "distro-packages/apply" if method == "POST" => {
            crate::host_packages::center_apply(state, body, actor).await
        }
        "one-click" => handle_one_click(state, &q).await,
        _ => Err(xpanel_err(
            ErrorCode::NotFound,
            format!("software route /host/software/{subpath} not found"),
        )),
    }
}

/// The add-on services xPanel observes and controls, by id and systemd unit.
const ADDON_SERVICES: [(&str, &str); 4] = [
    ("memcached", "memcached.service"),
    ("rabbitmq", "rabbitmq-server.service"),
    ("elasticsearch", "elasticsearch.service"),
    ("opensearch", "opensearch.service"),
];

fn addon_revision(unit: &str, status: &(String, String, String, String)) -> String {
    rev_of(
        "addon-service",
        &json!([unit, status.0, status.1, status.2, status.3]),
    )
}

/// `systemctl <action> <unit>` for one of [`ADDON_SERVICES`], bound to the observed state.
fn addon_action_argv(ctl: &str, action: &str, unit: &str) -> Option<Vec<String>> {
    matches!(action, "start" | "stop" | "restart" | "enable" | "disable").then(|| {
        vec![
            ctl.to_owned(),
            action.to_owned(),
            "--".to_owned(),
            unit.to_owned(),
        ]
    })
}

async fn handle_addon_action(state: &AgentAppState, body: &Value) -> Result<Value> {
    let id = body.get("serviceId").and_then(Value::as_str).unwrap_or("");
    let action = body.get("action").and_then(Value::as_str).unwrap_or("");
    let Some((_, unit)) = ADDON_SERVICES.iter().find(|(sid, _)| *sid == id) else {
        return Err(xpanel_err(ErrorCode::NotFound, "add-on service not found"));
    };
    let ctl = first_bin(&["/usr/bin/systemctl", "/bin/systemctl"])
        .ok_or_else(|| host_gated("systemctl is not installed on this host"))?;
    let argv = addon_action_argv(&ctl, action, unit).ok_or_else(|| {
        xpanel_err(
            ErrorCode::Validation,
            "action must be start, stop, restart, enable or disable",
        )
    })?;
    let status = systemd_status(state, unit)
        .await
        .ok_or_else(|| host_gated("systemd did not report the service state"))?;
    if status.0 == "not-found" {
        return Err(host_gated(format!("{unit} is not installed on this host")));
    }
    if body.get("expectedRevision").and_then(Value::as_str)
        != Some(addon_revision(unit, &status).as_str())
    {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            "the service changed since it was loaded; reload and try again",
        ));
    }
    let (summary, detail) = job_summary(
        &StoredMessage::new(
            "{action, select, start {Start {unit}} stop {Stop {unit}} restart {Restart {unit}} enable {Start {unit} at boot} other {Stop starting {unit} at boot}}",
            json!({ "action": action, "unit": unit }),
        ),
        json!({ "serviceId": id, "unit": unit, "action": action }),
    );
    let mut job = DurableJobRecord {
        id: uuid::Uuid::new_v4().to_string(),
        kind: format!("software.addon.{action}"),
        reference_code: None,
        status: "running".to_owned(),
        actor: "root".to_owned(),
        account_id: None,
        attempt: 1,
        max_attempts: 1,
        idempotency_key: None,
        request_fingerprint: None,
        summary,
        detail,
        checkpoint: None,
        fencing_token: None,
        lease_owner: Some("xpanel-agent".to_owned()),
        lease_expires_at: None,
        needs_attention: false,
        cancel_requested: false,
        error: None,
        failure_class: None,
        created_at: now_iso_utc(),
        updated_at: now_iso_utc(),
    };
    (job, _) = state.db.enqueue_durable_job(job).await?;
    let ran = state.executor.run_command(&argv).await;
    match &ran {
        Ok(r) if r.ok => job.status = "succeeded".to_owned(),
        Ok(r) => {
            job.status = "failed".to_owned();
            job.error = Some(r.stderr.trim().to_owned());
        }
        Err(e) => {
            job.status = "failed".to_owned();
            job.error = Some(e.message.clone());
        }
    }
    job.updated_at = now_iso_utc();
    let _ = state.db.update_durable_job(job.clone()).await;
    if job.status != "succeeded" {
        return Err(xpanel_err(
            ErrorCode::ServiceUnavailable,
            format!(
                "systemctl {action} {unit} failed: {}",
                job.error.clone().unwrap_or_default()
            ),
        ));
    }
    Ok(json!({ "job": { "id": job.id, "state": job.status } }))
}

async fn handle_addon_services(state: &AgentAppState) -> Result<Value> {
    let observed_at = now_iso_millis_utc();
    let mut services = Vec::new();
    for (id, unit) in ADDON_SERVICES {
        if let Some(status) = systemd_status(state, unit).await {
            let revision = addon_revision(unit, &status);
            let (load, active, sub, boot) = status;
            let is_present = load != "not-found";
            services.push(json!({
                "id": id,
                "unit": unit,
                "componentId": id,
                "state": if is_present { "read" } else { "unavailable" },
                "load": load,
                "active": active,
                "sub": sub,
                "boot": boot,
                "revision": if is_present { json!(revision) } else { Value::Null },
            }));
        } else {
            services.push(json!({
                "id": id,
                "unit": unit,
                "componentId": id,
                "state": "unavailable",
                "load": Value::Null,
                "active": Value::Null,
                "sub": Value::Null,
                "boot": Value::Null,
                "revision": Value::Null,
            }));
        }
    }
    Ok(json!({
        "state": "read",
        "observedAt": observed_at,
        "services": services,
        "actions": { "control": true },
    }))
}

/// `MemoryMax=` of the panel's drop-in, in MiB; `None` when no drop-in sets one.
fn drop_in_memory_mb(text: &str) -> Option<u64> {
    let raw = text
        .lines()
        .rev()
        .find_map(|l| l.trim().strip_prefix("MemoryMax="))?
        .trim();
    let (num, unit) = raw.split_at(raw.find(|c: char| !c.is_ascii_digit()).unwrap_or(raw.len()));
    let n: u64 = num.parse().ok()?;
    match unit {
        "K" => Some(n / 1024),
        "M" => Some(n),
        "G" => Some(n * 1024),
        "" => Some(n / (1024 * 1024)),
        _ => None,
    }
}

fn addon_drop_in_path(unit: &str) -> String {
    format!("/etc/systemd/system/{unit}.d/90-xpanel.conf")
}

/// The listen address and connection limit the panel's drop-in sets.
fn addon_drop_in_listen(text: &str) -> (Option<String>, Option<u64>) {
    let (mut bind, mut conns) = (None, None);
    for line in text.lines().map(str::trim) {
        if let Some(v) = line.strip_prefix("Environment=\"RABBITMQ_NODE_IP_ADDRESS=") {
            bind = Some(v.trim_end_matches('"').to_owned());
        } else if let Some(v) = line.strip_prefix("IPAddressAllow=") {
            bind = bind.or_else(|| {
                Some(
                    if v.starts_with("::1") {
                        "::1"
                    } else {
                        "127.0.0.1"
                    }
                    .to_owned(),
                )
            });
        } else if let Some(cmd) = line.strip_prefix("ExecStart=") {
            let mut words = cmd.split_whitespace();
            while let Some(w) = words.next() {
                match w {
                    "-l" => bind = words.next().map(str::to_owned),
                    "-c" => conns = words.next().and_then(|c| c.parse().ok()),
                    _ => {}
                }
            }
        }
    }
    (bind, conns)
}

/// The panel's drop-in for one add-on service: a memory cap, a loopback-only address filter
/// when it listens on loopback, and the listen address where the service reads it from systemd.
fn render_addon_drop_in(
    id: &str,
    memory_mb: u64,
    bind: &str,
    max_connections: Option<u64>,
    memcached_user: &str,
) -> std::result::Result<String, &'static str> {
    if !(64..=65536).contains(&memory_mb) {
        return Err("memoryLimitMb must be an integer from 64 to 65536");
    }
    if !matches!(bind, "127.0.0.1" | "::1" | "0.0.0.0") {
        return Err("bindAddress must be 127.0.0.1, ::1 or 0.0.0.0");
    }
    if max_connections.is_some_and(|c| id != "memcached" || !(16..=65535).contains(&c)) {
        return Err("maxConnections is a memcached setting from 16 to 65535");
    }
    if matches!(id, "elasticsearch" | "opensearch") && bind == "0.0.0.0" {
        return Err(
            "search services keep a loopback bind address here; set network.host in their own file",
        );
    }
    let mut lines = vec![
        "# Generated by xPanel. Manual edits are overwritten.".to_owned(),
        "[Service]".to_owned(),
        format!("MemoryMax={memory_mb}M"),
    ];
    if bind != "0.0.0.0" {
        lines.push("IPAddressDeny=any".to_owned());
        lines.push(format!(
            "IPAddressAllow={}",
            if bind == "::1" {
                "::1/128"
            } else {
                "127.0.0.1/32"
            }
        ));
    }
    match id {
        "memcached" => {
            lines.push("ExecStart=".to_owned());
            lines.push(format!(
                "ExecStart=/usr/bin/memcached -p 11211 -u {memcached_user} -m {memory_mb} -l {bind} -c {}",
                max_connections.unwrap_or(1024)
            ));
        }
        "rabbitmq" => lines.push(format!("Environment=\"RABBITMQ_NODE_IP_ADDRESS={bind}\"")),
        _ => {}
    }
    Ok(lines.join("\n") + "\n")
}

const RABBITMQ_ENV: &str = "/etc/rabbitmq/rabbitmq-env.conf";
const RABBITMQ_INETRC: &str = "/etc/rabbitmq/xpanel-inetrc";
const RABBITMQ_DATA: &str = "/var/lib/rabbitmq/mnesia";
const RABBITMQ_BEGIN: &str = "# xPanel: RabbitMQ answers on this server only";
const RABBITMQ_END: &str = "# xPanel: end";
const EPMD_DROP_IN: (&str, &str) = (
    "/etc/systemd/system/epmd.socket.d/90-xpanel.conf",
    "[Socket]\nListenStream=\nListenStream=127.0.0.1:4369\n",
);

/// The name a line of RabbitMQ's environment file sets, without the prefix both forms may have.
fn rabbitmq_key(line: &str) -> Option<&str> {
    let line = line.trim_start();
    let line = line.strip_prefix("export ").unwrap_or(line);
    let key = line.split_once('=')?.0.trim();
    Some(key.strip_prefix("RABBITMQ_").unwrap_or(key))
}

/// RabbitMQ's environment file with the lines that keep it on the loopback address in place of the
/// address it had, and every other line of the administrator as it is. A node keeps its name,
/// since its data is stored under it: the administrator's, else that of the `data` it left.
fn rabbitmq_env(current: &str, data: Option<&str>) -> String {
    let mut ours = false;
    let mut lines: Vec<&str> = current
        .lines()
        .filter(|line| {
            ours |= *line == RABBITMQ_BEGIN;
            let keep = !ours && rabbitmq_key(line) != Some("NODE_IP_ADDRESS");
            ours &= *line != RABBITMQ_END;
            keep
        })
        .collect();
    let name = format!("NODENAME={}", data.unwrap_or("rabbit@localhost"));
    let named = lines.iter().any(|l| rabbitmq_key(l) == Some("NODENAME"));
    lines.push(RABBITMQ_BEGIN);
    if !named {
        lines.push(&name);
    }
    let args = |key: &str, more: &str| {
        format!(
            "RABBITMQ_{key}=\"${{RABBITMQ_{key}:-${key}}} {more}-kernel inetrc '{RABBITMQ_INETRC}'\""
        )
    };
    let server = args(
        "SERVER_ADDITIONAL_ERL_ARGS",
        "-kernel inet_dist_use_interface {127,0,0,1} ",
    );
    let ctl = args("CTL_ERL_ARGS", "");
    lines.extend(["NODE_IP_ADDRESS=127.0.0.1", &server, &ctl, RABBITMQ_END]);
    lines.join("\n") + "\n"
}

/// Erlang's own host table: the names a node of this server may carry lead to the loopback
/// address, which is where it listens, whatever the resolver says.
fn rabbitmq_inetrc(env: &str, hostname: &str) -> String {
    let named = env
        .lines()
        .filter(|l| rabbitmq_key(l) == Some("NODENAME"))
        .filter_map(|l| l.rsplit_once('@'))
        .map(|(_, host)| host.trim_matches(|c: char| c == '"' || c == '\'' || c.is_whitespace()));
    let short = hostname.split('.').next().unwrap_or_default();
    let hosts: BTreeSet<String> = named
        .chain([hostname, short])
        .filter(|h| {
            !h.is_empty()
                && h.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
        })
        .map(|h| format!("\"{h}\""))
        .collect();
    let hosts: Vec<String> = hosts.into_iter().collect();
    format!(
        "{{lookup, [file, native]}}.\n{{host, {{127,0,0,1}}, [{}]}}.\n",
        hosts.join(", ")
    )
}

/// The node whose data is in `dir`, the one used last when there are several.
fn rabbitmq_data_node(dir: &Path) -> Option<String> {
    fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.file_name())))
        .filter_map(|(at, name)| Some((at, name.into_string().ok()?)))
        .filter(|(_, name)| {
            let (node, host) = name.split_once('@').unwrap_or_default();
            let plain = |s: &str| {
                !s.is_empty()
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            };
            plain(node) && plain(host) && !name.ends_with("-plugins-expand")
        })
        .max()
        .map(|(_, name)| name)
}

/// Before RabbitMQ is installed: the packages start it and its name service on every address of
/// the server, and it answers on this server only from its first start. What an earlier
/// installation left, its settings and its data, stays in use.
pub(crate) async fn keep_rabbitmq_local(ex: &LinuxHostExecutor) -> Result<()> {
    let current = ex.read_file(RABBITMQ_ENV).await?.unwrap_or_default();
    let env = rabbitmq_env(
        &current,
        rabbitmq_data_node(Path::new(RABBITMQ_DATA)).as_deref(),
    );
    let hostname = fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    let inetrc = rabbitmq_inetrc(&env, hostname.trim());
    for (path, content) in [
        (RABBITMQ_INETRC, inetrc.as_str()),
        (RABBITMQ_ENV, env.as_str()),
        EPMD_DROP_IN,
    ] {
        let dir = Path::new(path).parent().unwrap_or(Path::new("/"));
        ex.run_action(&HostAction::EnsureDir {
            path: dir.to_string_lossy().into_owned(),
            mode: 0o755,
            owner: "root".to_owned(),
            group: "root".to_owned(),
        })
        .await?;
        ex.write_file(path, content, 0o644, "root", "root").await?;
    }
    // The name service an earlier removal left behind still holds the port on every address.
    let systemctl = async |args: &[&str]| {
        let argv: Vec<String> = std::iter::once(&"/usr/bin/systemctl")
            .chain(args)
            .map(|a| (*a).to_owned())
            .collect();
        ex.run_command(&argv).await.is_ok_and(|r| r.ok)
    };
    ex.run_action(&HostAction::SystemdDaemonReload).await?;
    if systemctl(&["is-active", "--quiet", "epmd.socket"]).await {
        systemctl(&["stop", "--", "epmd.socket", "epmd.service"]).await;
        systemctl(&["start", "--", "epmd.socket"]).await;
    }
    Ok(())
}

/// The config test: systemd must report the cap and address filter the drop-in sets.
fn addon_show_matches(stdout: &str, memory_mb: u64, bind: &str, active: bool) -> bool {
    let prop = |k: &str| {
        stdout
            .lines()
            .filter_map(|l| l.strip_prefix(k).and_then(|v| v.strip_prefix('=')))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let memory_ok = prop("MemoryMax") == (memory_mb * 1024 * 1024).to_string();
    let deny = prop("IPAddressDeny");
    let filter_ok =
        bind == "0.0.0.0" || deny == "any" || (deny.contains("0.0.0.0/0") && deny.contains("::/0"));
    memory_ok && filter_ok && (!active || prop("ActiveState") == "active")
}

/// `{mode: preview|apply, serviceId, memoryLimitMb, bindAddress, maxConnections,
/// expectedRevision}`: renders the drop-in, and on apply writes it, reloads systemd, restarts an
/// active service and checks what systemd reports, restoring the previous file on any failure.
async fn apply_addon_config(state: &AgentAppState, body: &Value) -> Result<Value> {
    let invalid =
        |m: &str| xpanel_err_detail(ErrorCode::Validation, m, &[("stateChanged", json!(false))]);
    let id = body.get("serviceId").and_then(Value::as_str).unwrap_or("");
    let Some((_, unit)) = ADDON_SERVICES.iter().find(|(sid, _)| *sid == id) else {
        return Err(invalid("serviceId must be a listed add-on service"));
    };
    let mode = body.get("mode").and_then(Value::as_str).unwrap_or("");
    if !matches!(mode, "preview" | "apply") {
        return Err(invalid("mode must be preview or apply"));
    }
    let memory_mb = body
        .get("memoryLimitMb")
        .and_then(Value::as_u64)
        .ok_or_else(|| invalid("memoryLimitMb must be an integer from 64 to 65536"))?;
    let bind = body
        .get("bindAddress")
        .and_then(Value::as_str)
        .unwrap_or("");
    let max_connections = match body.get("maxConnections") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_u64()
                .ok_or_else(|| invalid("maxConnections must be a number"))?,
        ),
    };
    let memcached_user = if Path::new("/etc/redhat-release").exists() {
        "memcached"
    } else {
        "memcache"
    };
    let text = render_addon_drop_in(id, memory_mb, bind, max_connections, memcached_user)
        .map_err(invalid)?;
    let path = addon_drop_in_path(unit);
    if mode == "preview" {
        return Ok(json!({
            "mode": "preview", "serviceId": id, "unit": unit, "dropInPath": path,
            "previewText": text, "stateChanged": false,
        }));
    }
    let current = handle_addon_config();
    if body.get("expectedRevision") != current.get("revision") {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            "the configuration changed; reload before saving",
            &[("stateChanged", json!(false))],
        ));
    }
    let ctl = first_bin(&["/usr/bin/systemctl", "/bin/systemctl"])
        .ok_or_else(|| host_gated("systemctl is not installed on this host"))?;
    let active = systemd_status(state, unit)
        .await
        .is_some_and(|s| s.1 == "active");
    let previous = fs::read_to_string(&path).ok();
    let write = |content: String| HostAction::WriteFile {
        path: path.clone(),
        content,
        mode: 0o644,
        owner: "root".to_owned(),
        group: "root".to_owned(),
    };
    let ex = &state.executor;
    let dir = Path::new(&path)
        .parent()
        .map(|d| d.to_string_lossy().into_owned())
        .unwrap_or_default();
    ex.run_action(&HostAction::EnsureDir {
        path: dir,
        mode: 0o755,
        owner: "root".to_owned(),
        group: "root".to_owned(),
    })
    .await?;
    ex.run_action(&write(text.clone())).await?;
    let restart = [
        ctl.clone(),
        "restart".to_owned(),
        "--".to_owned(),
        (*unit).to_owned(),
    ];
    let show = [
        ctl.clone(),
        "show".to_owned(),
        "--no-pager".to_owned(),
        "--property=ActiveState,MemoryMax,IPAddressDeny".to_owned(),
        "--".to_owned(),
        (*unit).to_owned(),
    ];
    let mut passed = ex
        .run_action(&HostAction::SystemdDaemonReload)
        .await
        .is_ok();
    if passed && active {
        passed = ex.run_command(&restart).await.is_ok_and(|r| r.ok);
    }
    if passed {
        passed = ex
            .run_command(&show)
            .await
            .is_ok_and(|r| r.ok && addon_show_matches(&r.stdout, memory_mb, bind, active));
    }
    if !passed {
        let restored = async {
            match &previous {
                Some(old) => ex.run_action(&write(old.clone())).await?,
                None => {
                    ex.run_action(&HostAction::RemovePath { path: path.clone() })
                        .await?
                }
            }
            ex.run_action(&HostAction::SystemdDaemonReload).await?;
            if active && !ex.run_command(&restart).await?.ok {
                return Err(host_gated("restart failed"));
            }
            Ok(())
        }
        .await
        .is_ok();
        let mut detail = vec![
            ("stateChanged", json!(!restored)),
            ("restored", json!(restored)),
        ];
        if !restored {
            detail.push(("verificationRequired", json!(true)));
        }
        return Err(xpanel_err_detail(
            ErrorCode::ConfigTestFailed,
            format!(
                "{unit} did not take the new limits; {}",
                if restored {
                    "the previous drop-in is back"
                } else {
                    "restoring the previous drop-in failed"
                }
            ),
            &detail,
        ));
    }
    Ok(json!({
        "mode": "apply", "serviceId": id, "unit": unit, "dropInPath": path,
        "previewText": text, "stateChanged": true, "restarted": active,
    }))
}

/// Memcached's own options: `-m` cache MiB, `-l` listen address, `-c` connection limit, from
/// Debian's /etc/memcached.conf lines or the RHEL /etc/sysconfig/memcached variables.
fn memcached_options(text: &str) -> (Option<u64>, Option<String>, Option<u64>) {
    let (mut mem, mut bind, mut conns) = (None, None, None);
    for line in text.lines().map(str::trim) {
        let unquoted = |v: &str| v.trim().trim_matches('"').to_owned();
        if let Some(v) = line.strip_prefix("CACHESIZE=") {
            mem = unquoted(v).parse().ok();
        } else if let Some(v) = line.strip_prefix("MAXCONN=") {
            conns = unquoted(v).parse().ok();
        } else if let Some(v) = line.strip_prefix("OPTIONS=") {
            let v = unquoted(v);
            let mut words = v.split_whitespace();
            while let Some(w) = words.next() {
                if w == "-l" {
                    bind = words
                        .next()
                        .map(|a| a.split(',').next().unwrap_or(a).to_owned());
                }
            }
        } else if let Some((flag, value)) = line.split_once(char::is_whitespace) {
            let value = value.trim();
            match flag {
                "-m" => mem = value.parse().ok(),
                "-l" => bind = Some(value.split(',').next().unwrap_or(value).to_owned()),
                "-c" => conns = value.parse().ok(),
                _ => {}
            }
        }
    }
    (mem, bind, conns)
}

/// The add-on services' current limits, read from their files on this host. A value the
/// files do not set is null, never a default.
fn handle_addon_config() -> Value {
    let services: Vec<Value> = ADDON_SERVICES
        .iter()
        .filter(|(_, unit)| {
            [
                "/lib/systemd/system",
                "/usr/lib/systemd/system",
                "/etc/systemd/system",
            ]
            .iter()
            .any(|d| Path::new(&format!("{d}/{unit}")).exists())
        })
        .map(|(id, unit)| {
            let drop_in = addon_drop_in_path(unit);
            let drop_text = fs::read_to_string(&drop_in).ok();
            let mut memory = drop_text.as_deref().and_then(drop_in_memory_mb);
            let (mut bind, mut conns) = drop_text
                .as_deref()
                .map(addon_drop_in_listen)
                .unwrap_or_default();
            if *id == "memcached" && bind.is_none() {
                let conf = ["/etc/memcached.conf", "/etc/sysconfig/memcached"]
                    .iter()
                    .find_map(|p| fs::read_to_string(p).ok());
                if let Some(conf) = conf {
                    let (m, b, c) = memcached_options(&conf);
                    memory = memory.or(m);
                    bind = b;
                    conns = c;
                }
            }
            json!({
                "serviceId": id,
                "name": match *id {
                    "memcached" => "Memcached",
                    "rabbitmq" => "RabbitMQ",
                    "elasticsearch" => "Elasticsearch",
                    _ => "OpenSearch",
                },
                "unit": unit,
                "memoryLimitMb": memory,
                "bindAddress": bind,
                "maxConnections": conns,
                "dropInPath": drop_in,
                "previewText": drop_text.unwrap_or_default(),
            })
        })
        .collect();
    json!({
        "state": "read",
        "revision": rev_of("addon-config", &Value::Array(services.clone())),
        "services": services,
    })
}

/// Git working trees the account owns: its home and the folders directly under it.
fn account_repositories(home: &str) -> Vec<String> {
    let mut repos = Vec::new();
    let home_path = Path::new(home);
    if home_path.join(".git").exists() {
        repos.push(home.to_owned());
    }
    if let Ok(entries) = fs::read_dir(home_path) {
        for entry in entries.flatten().take(32) {
            let p = entry.path();
            let real_dir = fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir());
            if real_dir && p.join(".git").exists() {
                repos.push(p.to_string_lossy().into_owned());
            }
        }
    }
    repos
}

fn git_argv(git: &str, path: &str, args: &[&str]) -> Vec<String> {
    let mut argv = vec![git.to_owned(), "-C".to_owned(), path.to_owned()];
    argv.extend(args.iter().map(|a| (*a).to_owned()));
    argv
}

/// Fast-forwards one of the account's working trees, as the account user only.
async fn handle_deployment_pull(state: &AgentAppState, body: &Value) -> Result<Value> {
    let username = body.get("account").and_then(Value::as_str).unwrap_or("");
    let path = body.get("path").and_then(Value::as_str).unwrap_or("");
    let acc = state
        .store
        .live()
        .list_account_records()?
        .into_iter()
        .find(|a| a.account.username == username)
        .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "account not found"))?;
    let repos = account_repositories(&acc.account.home);
    if body.get("expectedRevision").and_then(Value::as_str)
        != Some(rev_of("deploy", &json!(repos)).as_str())
    {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            "the repositories changed since they were loaded; reload and try again",
        ));
    }
    if !repos.iter().any(|r| r == path) {
        return Err(xpanel_err(
            ErrorCode::NotFound,
            "repository not found in this account",
        ));
    }
    let git = first_bin(&["/usr/bin/git", "/bin/git"])
        .ok_or_else(|| host_gated("git is not installed on this host"))?;
    let user = Some(acc.account.username.as_str());
    let head = state
        .executor
        .run_command_as(&git_argv(&git, path, &["rev-parse", "HEAD"]), user)
        .await?;
    if !head.ok {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "the repository HEAD could not be read",
        ));
    }
    let before = head.stdout.trim().to_owned();
    if body.get("expectedHead").and_then(Value::as_str) != Some(before.as_str()) {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            "the repository moved since it was loaded; reload and try again",
        ));
    }
    let pulled = state
        .executor
        .run_command_as(
            &git_argv(&git, path, &["pull", "--ff-only", "--quiet"]),
            user,
        )
        .await?;
    if !pulled.ok {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("git pull failed: {}", pulled.stderr.trim()),
        ));
    }
    let after = state
        .executor
        .run_command_as(&git_argv(&git, path, &["rev-parse", "HEAD"]), user)
        .await?
        .stdout
        .trim()
        .to_owned();
    let mut view = handle_deployments(state, Some(username))?;
    view["pull"] = json!({ "path": path, "before": before, "after": after });
    Ok(view)
}

/// A remote URL without the user information, so a token kept in it never leaves the host.
fn public_remote(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
            let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
            format!("{scheme}://{host}{path}")
        }
        None => url.to_owned(),
    }
}

/// `git log --format=%H%x09%cI%x09%s` lines as `{ hash, at, subject }`.
fn parse_commits(out: &str) -> Vec<Value> {
    out.lines()
        .filter_map(|line| {
            let mut cols = line.splitn(3, '\t');
            let (hash, at) = (cols.next()?, cols.next()?);
            Some(json!({ "hash": hash, "at": at, "subject": cols.next().unwrap_or_default() }))
        })
        .collect()
}

/// One of the account's working trees, read as the account user: branch, HEAD, changed files,
/// remote and the latest commits.
async fn handle_deployment_inspect(state: &AgentAppState, body: &Value) -> Result<Value> {
    let username = body.get("account").and_then(Value::as_str).unwrap_or("");
    let path = body.get("path").and_then(Value::as_str).unwrap_or("");
    let acc = state
        .store
        .live()
        .list_account_records()?
        .into_iter()
        .find(|a| a.account.username == username)
        .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "account not found"))?;
    if !account_repositories(&acc.account.home)
        .iter()
        .any(|r| r == path)
    {
        return Err(xpanel_err(
            ErrorCode::NotFound,
            "repository not found in this account",
        ));
    }
    let git = first_bin(&["/usr/bin/git", "/bin/git"])
        .ok_or_else(|| host_gated("git is not installed on this host"))?;
    let user = Some(acc.account.username.as_str());
    let run = |args: &'static [&'static str]| {
        let argv = git_argv(&git, path, args);
        async move {
            state
                .executor
                .run_command_as(&argv, user)
                .await
                .ok()
                .filter(|r| r.ok)
                .map(|r| r.stdout)
        }
    };
    let branch = run(&["rev-parse", "--abbrev-ref", "HEAD"])
        .await
        .map(|s| s.trim().to_owned())
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                "the repository could not be read",
            )
        })?;
    let head = run(&["rev-parse", "--verify", "--quiet", "HEAD"])
        .await
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let changed = run(&["status", "--porcelain"])
        .await
        .map_or(0, |s| s.lines().filter(|l| !l.trim().is_empty()).count());
    let remote = run(&["remote", "get-url", "origin"])
        .await
        .map(|s| public_remote(s.trim()))
        .filter(|s| !s.is_empty());
    let commits = if head.is_some() {
        run(&["log", "-n", "10", "--format=%H%x09%cI%x09%s"])
            .await
            .map(|s| parse_commits(&s))
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let mut view = handle_deployments(state, Some(username))?;
    view["selected"]["selected"] = json!({
        "path": path,
        "branch": branch,
        "head": head,
        "dirty": changed > 0,
        "changedFiles": changed,
        "remote": remote,
        "commits": commits,
    });
    Ok(view)
}

fn handle_deployments(state: &AgentAppState, account_opt: Option<&str>) -> Result<Value> {
    let accounts_raw = state.store.live().list_account_records()?;
    let accounts: Vec<Value> = accounts_raw
        .iter()
        .map(|a| json!({ "username": a.account.username, "gitAllowed": true }))
        .collect();
    let selected = account_opt.and_then(|uname| {
        accounts_raw
            .iter()
            .find(|a| a.account.username == uname)
            .map(|acc| {
                let repos = account_repositories(&acc.account.home);
                json!({
                    "context": { "username": acc.account.username },
                    "revision": rev_of("deploy", &json!(repos)),
                    "repositories": repos,
                    "selected": Value::Null,
                })
            })
    });
    Ok(json!({
        "scope": "account-git-deployments",
        "filesAvailable": true,
        "nativeAvailable": first_bin(&["/usr/bin/git", "/bin/git"]).is_some(),
        "accounts": accounts,
        "selected": selected,
    }))
}

/// The one-click install targets (every site), whether installs can run, and, for a selected
/// `domainId` and optional `path`, that site's application target. The install itself is
/// `POST /host/site-software/jobs`, which the API reaches after it prepared any database.
async fn handle_one_click(state: &AgentAppState, q: &HashMap<String, String>) -> Result<Value> {
    use crate::site_applications as apps;
    let store = state.store.live();
    let accounts = store.list_account_records()?;
    let mut acc_map = HashMap::new();
    for a in &accounts {
        acc_map.insert(a.account.id.clone(), a.account.username.clone());
    }
    let domains = store.list_domains(None)?;
    let targets: Vec<Value> = domains
        .iter()
        .filter(|d| !d.suspended)
        .map(|d| {
            let uname = acc_map.get(&d.account_id).cloned().unwrap_or_default();
            json!({
                "accountId": d.account_id,
                "username": uname,
                "domainId": d.id,
                "domain": d.name,
                "docRoot": d.served_folder(),
            })
        })
        .collect();
    let paths = crate::site_software::CatalogPaths::default();
    let catalog_read = {
        let paths = paths.clone();
        tokio::task::spawn_blocking(move || crate::site_software::stored_catalog(&paths).is_ok())
            .await
            .unwrap_or(false)
    };
    let mut out = json!({
        "state": "read",
        "targets": targets,
        "actions": { "deploy": catalog_read && apps::worker_available() },
    });
    if let Some(id) = q.get("domainId") {
        let path = apps::read_path(q.get("path").map(String::as_str))?;
        let domain = domains
            .iter()
            .find(|d| &d.id == id)
            .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "the domain is not an account site"))?;
        let acc = accounts
            .iter()
            .find(|a| a.account.id == domain.account_id)
            .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "the domain is not an account site"))?;
        out["target"] = apps::target_view(
            &apps::Runner::Account(Box::new(acc.clone())),
            &paths,
            acc,
            domain,
            &path,
        )
        .await;
    }
    Ok(out)
}

#[cfg(test)]
mod software_tests {
    use super::{addon_action_argv, git_argv};

    #[test]
    fn git_pull_runs_inside_the_chosen_tree() {
        assert_eq!(
            git_argv(
                "/usr/bin/git",
                "/home/alice/site",
                &["pull", "--ff-only", "--quiet"]
            ),
            [
                "/usr/bin/git",
                "-C",
                "/home/alice/site",
                "pull",
                "--ff-only",
                "--quiet"
            ]
        );
    }

    #[test]
    fn addon_config_reads_real_memcached_and_drop_in_values() {
        assert_eq!(
            super::memcached_options("# comment\n-m 128\n-l 127.0.0.1,::1\n-c 2048\n"),
            (Some(128), Some("127.0.0.1".to_owned()), Some(2048))
        );
        assert_eq!(
            super::memcached_options(
                "CACHESIZE=\"64\"\nMAXCONN=\"1024\"\nOPTIONS=\"-l 127.0.0.1,::1\"\n"
            ),
            (Some(64), Some("127.0.0.1".to_owned()), Some(1024))
        );
        assert_eq!(
            super::drop_in_memory_mb("[Service]\nMemoryMax=512M\n"),
            Some(512)
        );
        assert_eq!(
            super::drop_in_memory_mb("[Service]\nMemoryMax=1G\n"),
            Some(1024)
        );
        assert_eq!(super::drop_in_memory_mb("[Service]\n"), None);
    }

    #[test]
    fn addon_control_accepts_only_the_unit_verbs() {
        assert_eq!(
            addon_action_argv("/usr/bin/systemctl", "restart", "memcached.service").unwrap(),
            ["/usr/bin/systemctl", "restart", "--", "memcached.service"]
        );
        for bad in ["mask", "kill", "", "restart;id"] {
            assert!(addon_action_argv("/usr/bin/systemctl", bad, "memcached.service").is_none());
        }
    }
}

#[cfg(test)]
mod addon_config_tests {
    use super::{
        addon_drop_in_listen, addon_show_matches, drop_in_memory_mb, rabbitmq_data_node,
        rabbitmq_env, rabbitmq_inetrc, render_addon_drop_in,
    };
    use std::fs;

    #[test]
    fn rabbitmq_becomes_local_and_keeps_the_administrators_lines_and_its_data() {
        let fresh = rabbitmq_env("", None);
        assert!(fresh.contains("\nNODENAME=rabbit@localhost\nNODE_IP_ADDRESS=127.0.0.1\n"));
        assert!(fresh.contains("inet_dist_use_interface {127,0,0,1}"));

        let admin = "# mine\n#NODENAME=rabbit\nLOG_BASE=/srv/log\nRABBITMQ_NODE_IP_ADDRESS=0.0.0.0\nSERVER_ADDITIONAL_ERL_ARGS=\"+P 1048576\"\n";
        let env = rabbitmq_env(admin, Some("rabbit@svc"));
        assert!(env.starts_with(
            "# mine\n#NODENAME=rabbit\nLOG_BASE=/srv/log\nSERVER_ADDITIONAL_ERL_ARGS=\"+P 1048576\"\n"
        ));
        assert!(!env.contains("0.0.0.0"));
        assert!(env.contains("\nNODENAME=rabbit@svc\n"));
        assert!(env.contains("ERL_ARGS:-$SERVER_ADDITIONAL_ERL_ARGS}"));
        assert_eq!(rabbitmq_env(&env, Some("rabbit@svc")), env, "a second time");
        assert_eq!(
            rabbitmq_inetrc(&env, "svc.example.test"),
            "{lookup, [file, native]}.\n{host, {127,0,0,1}, [\"svc\", \"svc.example.test\"]}.\n"
        );

        let named = rabbitmq_env("NODENAME=\"bunny@mq1\"\n", Some("rabbit@svc"));
        assert_eq!(named.matches("NODENAME").count(), 1);
        assert!(rabbitmq_inetrc(&named, "svc").contains("[\"mq1\", \"svc\"]"));
    }

    #[test]
    fn the_data_of_a_rabbitmq_node_names_it() {
        let dir = crate::test_dir::TestDir::new("xpanel-rabbitmq");
        assert_eq!(rabbitmq_data_node(&dir.join("absent")), None);
        for name in ["rabbit@svc", "rabbit@svc-plugins-expand", "other"] {
            fs::create_dir_all(dir.join(name)).unwrap();
        }
        fs::write(dir.join("rabbit@svc.pid"), "1").unwrap();
        assert_eq!(rabbitmq_data_node(&dir).as_deref(), Some("rabbit@svc"));
    }

    #[test]
    fn memcached_drop_in_caps_memory_and_keeps_loopback() {
        let text =
            render_addon_drop_in("memcached", 256, "127.0.0.1", Some(2048), "memcache").unwrap();
        assert!(text.contains("\nMemoryMax=256M\nIPAddressDeny=any\nIPAddressAllow=127.0.0.1/32\nExecStart=\nExecStart=/usr/bin/memcached -p 11211 -u memcache -m 256 -l 127.0.0.1 -c 2048\n"));
        // What is written reads back as the saved values.
        assert_eq!(drop_in_memory_mb(&text), Some(256));
        assert_eq!(
            addon_drop_in_listen(&text),
            (Some("127.0.0.1".into()), Some(2048))
        );
        let rabbit = render_addon_drop_in("rabbitmq", 512, "::1", None, "x").unwrap();
        assert!(
            rabbit.contains("IPAddressAllow=::1/128")
                && rabbit.contains("RABBITMQ_NODE_IP_ADDRESS=::1")
        );
        assert_eq!(addon_drop_in_listen(&rabbit).0.as_deref(), Some("::1"));
        for bad in [
            render_addon_drop_in("opensearch", 512, "0.0.0.0", None, "x"),
            render_addon_drop_in("rabbitmq", 512, "127.0.0.1", Some(100), "x"),
            render_addon_drop_in("memcached", 8, "127.0.0.1", None, "x"),
            render_addon_drop_in("memcached", 256, "10.0.0.1 -X", None, "x"),
        ] {
            assert!(bad.is_err());
        }
    }

    #[test]
    fn the_config_test_reads_what_systemd_applied() {
        let show = "ActiveState=active\nMemoryMax=268435456\nIPAddressDeny=0.0.0.0/0 ::/0\n";
        assert!(addon_show_matches(show, 256, "127.0.0.1", true));
        assert!(!addon_show_matches(show, 512, "127.0.0.1", true));
        assert!(!addon_show_matches(
            "ActiveState=failed\nMemoryMax=268435456\nIPAddressDeny=any\n",
            256,
            "127.0.0.1",
            true
        ));
    }
}

#[cfg(test)]
mod deployment_tests {
    use super::{parse_commits, public_remote};
    use serde_json::json;

    #[test]
    fn a_remote_never_carries_its_user_information() {
        assert_eq!(
            public_remote("https://deploy:secret@git.example.com/team/site.git"),
            "https://git.example.com/team/site.git"
        );
        assert_eq!(
            public_remote("git@github.com:team/site.git"),
            "git@github.com:team/site.git"
        );
        assert_eq!(public_remote("https://host"), "https://host");
    }

    #[test]
    fn log_lines_become_commit_rows() {
        let rows = parse_commits("abc\t2026-12-16T10:00:00+00:00\tFix: a\tb\nbad\n");
        assert_eq!(
            rows,
            vec![
                json!({ "hash": "abc", "at": "2026-12-16T10:00:00+00:00", "subject": "Fix: a\tb" })
            ]
        );
    }
}
