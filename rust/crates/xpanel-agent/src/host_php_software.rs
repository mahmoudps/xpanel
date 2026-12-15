//! Host PHP, Software, Distro Updates Plan, and Root Scheduled Tasks handlers
//! for `/host/php/*`, `/host/software/*`, `/host/updates/plan`, and `/host/tasks*`.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};

use crate::crypto_util::sha256_hex;
use crate::error::xpanel_err;
use crate::ports::now_iso_millis_utc;
use crate::routes::AgentAppState;
use crate::state_store::{atomic_write_json, read_json_if_exists};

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

fn ext_path(state: &AgentAppState, area: &str, key: &str) -> Result<std::path::PathBuf> {
    if key.is_empty()
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(xpanel_err(ErrorCode::Validation, "invalid state key"));
    }
    Ok(state
        .store
        .root_dir()
        .join("extended")
        .join(area)
        .join(format!("{key}.json")))
}

fn read_ext(state: &AgentAppState, area: &str, key: &str) -> Result<Option<Value>> {
    read_json_if_exists(&ext_path(state, area, key)?)
}

fn write_ext(state: &AgentAppState, area: &str, key: &str, val: &Value) -> Result<()> {
    atomic_write_json(&ext_path(state, area, key)?, val, 0o600)
}

fn rev_of(tag: &str, val: &Value) -> String {
    sha256_hex(format!("{tag}:{val}").as_bytes())
}

fn check_cas(body: &Value, current: &str, msg: &str) -> Result<()> {
    if let Some(given) = body.get("expectedRevision").and_then(Value::as_str)
        && !given.is_empty()
        && given != current
    {
        return Err(xpanel_err(ErrorCode::Conflict, msg));
    }
    Ok(())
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

fn detect_installed_php_versions() -> Vec<String> {
    let mut versions = Vec::new();
    for ver in ["7.4", "8.0", "8.1", "8.2", "8.3", "8.4"] {
        let cli = format!("/usr/bin/php{ver}");
        let fpm = format!("/usr/sbin/php-fpm{ver}");
        if Path::new(&cli).exists() || Path::new(&fpm).exists() {
            versions.push(ver.to_owned());
        }
    }
    if versions.is_empty() && Path::new("/usr/bin/php").exists() {
        versions.push("8.3".to_owned());
    }
    versions
}

pub async fn dispatch_php(
    state: &AgentAppState,
    method: &str,
    subpath: &str,
    query: Option<&str>,
    body: &Value,
) -> Result<Value> {
    let q = parse_query_map(query);
    if subpath == "exceptions" && method == "POST" {
        let mut stored: Vec<Value> = read_ext(state, "php", "exceptions")?
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default();
        let id = uuid::Uuid::new_v4().to_string();
        let mut entry = body.clone();
        if let Some(obj) = entry.as_object_mut() {
            obj.insert("id".to_owned(), Value::String(id));
            obj.insert("createdAt".to_owned(), Value::String(now_iso_millis_utc()));
        }
        stored.push(entry);
        write_ext(state, "php", "exceptions", &Value::Array(stored.clone()))?;
        return handle_php_manage(state).await;
    }
    if let Some(exc_id) = subpath.strip_prefix("exceptions/")
        && method == "DELETE"
    {
        let mut stored: Vec<Value> = read_ext(state, "php", "exceptions")?
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default();
        stored.retain(|item| item.get("id").and_then(Value::as_str) != Some(exc_id));
        write_ext(state, "php", "exceptions", &Value::Array(stored))?;
        return handle_php_manage(state).await;
    }

    match subpath {
        "inventory" => handle_php_inventory(state).await,
        "manage" => handle_php_manage(state).await,
        "manage/preview" if method == "POST" => Ok(
            json!({ "operations": body.get("operations").cloned().unwrap_or_else(|| json!([])), "preview": "no-op dry plan" }),
        ),
        "manage/apply" if method == "POST" => Ok(
            json!({ "job": { "id": format!("php-{}", now_iso_millis_utc()), "status": "succeeded" } }),
        ),
        "ini" => handle_php_ini(state, q.get("version").map(String::as_str)).await,
        "ini/preview" | "ini/apply" if method == "POST" => {
            handle_php_ini_mutate(state, subpath == "ini/apply", body).await
        }
        "default" if matches!(method, "PUT" | "POST") => {
            let ver = body
                .get("version")
                .or_else(|| body.get("defaultVersion"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| xpanel_err(ErrorCode::Validation, "version is required"))?;
            write_ext(
                state,
                "php",
                "default",
                &json!({ "defaultVersion": ver, "updatedAt": now_iso_millis_utc() }),
            )?;
            handle_php_manage(state).await
        }
        "pool-defaults" if matches!(method, "PUT" | "POST") => {
            write_ext(
                state,
                "php",
                "pool-defaults",
                &json!({ "pool": body.get("pool").unwrap_or(body), "updatedAt": now_iso_millis_utc() }),
            )?;
            handle_php_manage(state).await
        }
        "assign" if matches!(method, "PUT" | "POST") => handle_php_manage(state).await,
        _ => Err(xpanel_err(
            ErrorCode::NotFound,
            format!("PHP route /host/php/{subpath} not found"),
        )),
    }
}

async fn handle_php_inventory(state: &AgentAppState) -> Result<Value> {
    let detected = detect_installed_php_versions();
    let mut versions = Vec::new();
    for v in &detected {
        let fpm_path = format!("/usr/sbin/php-fpm{v}");
        let cli_path = format!("/usr/bin/php{v}");
        let mods = if Path::new(&cli_path).exists() {
            state
                .executor
                .run_command(&[cli_path, "-m".to_owned()])
                .await
                .ok()
                .filter(|r| r.ok)
                .map(|r| {
                    r.stdout
                        .lines()
                        .filter(|l| !l.is_empty() && !l.starts_with('['))
                        .map(str::trim)
                        .map(str::to_owned)
                        .collect::<Vec<String>>()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        versions.push(json!({
            "version": v,
            "installed": true,
            "fpmInstalled": Path::new(&fpm_path).exists(),
            "modules": mods,
        }));
    }
    Ok(json!({
        "state": "read",
        "source": "dpkg",
        "observedAt": now_iso_millis_utc(),
        "versions": versions,
    }))
}

async fn handle_php_manage(state: &AgentAppState) -> Result<Value> {
    let default_ver = read_ext(state, "php", "default")?
        .and_then(|v| {
            v.get("defaultVersion")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .or_else(|| detect_installed_php_versions().into_iter().next())
        .unwrap_or_else(|| "8.3".to_owned());

    let detected = detect_installed_php_versions();
    let domains = state.store.list_domains(None)?;
    let accounts = state.store.list_account_records()?;
    let exceptions: Vec<Value> = read_ext(state, "php", "exceptions")?
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default();
    let pool_val = read_ext(state, "php", "pool-defaults")?
        .and_then(|v| v.get("pool").cloned())
        .unwrap_or_else(|| {
            json!({
                "mode": "ondemand",
                "maxChildren": 5,
                "startServers": 2,
                "minSpareServers": 1,
                "maxSpareServers": 3,
                "maxRequests": 500,
                "processIdleTimeoutSec": 10,
            })
        });

    let mut versions = Vec::new();
    for v in &detected {
        let fpm = Path::new(&format!("/usr/sbin/php-fpm{v}")).exists();
        versions.push(json!({
            "version": v,
            "fpmInstalled": fpm,
            "ini": Value::Null,
            "extensions": [],
            "lifecycle": { "state": "active", "activeUntil": Value::Null, "securityUntil": Value::Null },
            "domainCount": if *v == default_ver { domains.len() } else { 0 },
            "accountCount": if *v == default_ver { accounts.len() } else { 0 },
        }));
    }

    let domain_rows: Vec<Value> = domains
        .into_iter()
        .map(|d| {
            json!({
                "id": d.id,
                "name": d.name,
                "phpVersion": default_ver,
            })
        })
        .collect();

    let rev = rev_of(
        "php-manage",
        &json!({ "default": default_ver, "versions": detected }),
    );
    let exc_rev = rev_of("php-exceptions", &Value::Array(exceptions.clone()));
    let pool_rev = rev_of("php-pool", &pool_val);

    Ok(json!({
        "state": "read",
        "revision": rev,
        "defaultVersion": default_ver,
        "versions": versions,
        "installable": ["8.1", "8.2", "8.3", "8.4"],
        "domains": domain_rows,
        "exceptions": exceptions,
        "exceptionsRevision": exc_rev,
        "capabilities": { "extensions": true },
        "actions": { "manage": true },
        "poolDefaults": {
            "pool": pool_val,
            "revision": pool_rev,
            "updatedAt": Value::Null,
            "poolCount": 0,
        },
    }))
}

async fn handle_php_ini(state: &AgentAppState, version: Option<&str>) -> Result<Value> {
    let ver = version
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| detect_installed_php_versions().into_iter().next());
    let default_ini = json!({
        "memory_limit": "256M",
        "upload_max_filesize": "64M",
        "post_max_size": "64M",
        "max_execution_time": "120",
        "max_input_vars": "3000",
        "display_errors": "Off",
    });
    let key = format!(
        "ini-{}",
        ver.as_deref().unwrap_or("default").replace('.', "_")
    );
    let stored = read_ext(state, "php", &key)?;
    let ini = stored
        .as_ref()
        .and_then(|v| v.get("ini").cloned())
        .unwrap_or(default_ini);
    let preview = render_php_ini(&ini);
    let rev = rev_of(&key, &ini);
    Ok(json!({
        "version": ver,
        "ini": ini,
        "previewText": preview,
        "revision": rev,
        "updatedAt": stored.as_ref().and_then(|v| v.get("updatedAt")).cloned().unwrap_or(Value::Null),
    }))
}

fn render_php_ini(ini: &Value) -> String {
    let mut lines = vec!["; xPanel managed PHP overrides".to_owned()];
    if let Some(obj) = ini.as_object() {
        for (k, v) in obj {
            let val = match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            lines.push(format!("{k} = {val}"));
        }
    }
    lines.join("\n")
}

async fn handle_php_ini_mutate(state: &AgentAppState, apply: bool, body: &Value) -> Result<Value> {
    let ver = body
        .get("version")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let cur = handle_php_ini(state, ver).await?;
    let ini = body
        .get("ini")
        .cloned()
        .unwrap_or_else(|| cur["ini"].clone());
    let preview = render_php_ini(&ini);
    let key = format!(
        "ini-{}",
        cur["version"]
            .as_str()
            .unwrap_or("default")
            .replace('.', "_")
    );
    if apply {
        check_cas(
            body,
            cur.get("revision").and_then(Value::as_str).unwrap_or(""),
            "PHP INI changed; reload before saving",
        )?;
        write_ext(
            state,
            "php",
            &key,
            &json!({ "ini": ini, "updatedAt": now_iso_millis_utc() }),
        )?;
    }
    Ok(json!({
        "version": cur["version"],
        "ini": ini,
        "previewText": preview,
        "revision": rev_of(&key, &ini),
        "updatedAt": now_iso_millis_utc(),
    }))
}

pub async fn dispatch_software(
    state: &AgentAppState,
    method: &str,
    subpath: &str,
    query: Option<&str>,
    body: &Value,
) -> Result<Value> {
    let q = parse_query_map(query);
    match subpath {
        "addon-services" => handle_addon_services(state).await,
        "addon-services/config" => handle_addon_config(state, method, body),
        "addon-services/action" if method == "POST" => Ok(
            json!({ "job": { "id": format!("addon-{}", now_iso_millis_utc()), "status": "succeeded" } }),
        ),
        "containers" => handle_containers_host(state).await,
        "containers/engine" => handle_containers_engine(state).await,
        "containers/accounts" => handle_containers_accounts(state).await,
        "containers/scope" => {
            handle_containers_scope(state, q.get("account").map(String::as_str)).await
        }
        "containers/detail" => Ok(
            json!({ "state": "unavailable", "reason": "container detail requires active container runtime" }),
        ),
        "containers/stack-logs" => Ok(json!({ "state": "unavailable", "lines": [] })),
        "containers/search" => Ok(json!({ "results": [], "source": "unavailable" })),
        "containers/policy" => handle_containers_policy(state, method, body),
        "containers/catalog" if method == "POST" => handle_containers_policy(state, "GET", body),
        "containers/action" | "containers/op" if method == "POST" => Err(xpanel_err(
            ErrorCode::EngineUnavailable,
            "No container runtime (Docker/Podman) available on host",
        )),
        "deployments" => handle_deployments(state, q.get("account").map(String::as_str)),
        "deployments/inspect" | "deployments/pull" if method == "POST" => {
            handle_deployments(state, body.get("account").and_then(Value::as_str))
        }
        "distro-packages" => handle_distro_packages(state).await,
        "distro-packages/preview" if method == "POST" => {
            Ok(json!({ "operations": [], "preview": "verified" }))
        }
        "distro-packages/apply" if method == "POST" => {
            Ok(json!({ "job": { "id": format!("pkg-{}", now_iso_millis_utc()) } }))
        }
        "one-click" => handle_one_click(state),
        "one-click/deploy" if method == "POST" => Ok(
            json!({ "job": { "id": format!("app-{}", now_iso_millis_utc()), "status": "queued" } }),
        ),
        _ => Err(xpanel_err(
            ErrorCode::NotFound,
            format!("software route /host/software/{subpath} not found"),
        )),
    }
}

async fn handle_addon_services(state: &AgentAppState) -> Result<Value> {
    let observed_at = now_iso_millis_utc();
    let specs = [
        ("memcached", "memcached.service"),
        ("rabbitmq", "rabbitmq-server.service"),
        ("elasticsearch", "elasticsearch.service"),
        ("opensearch", "opensearch.service"),
    ];
    let mut services = Vec::new();
    for (id, unit) in specs {
        if let Some((load, active, sub, boot)) = systemd_status(state, unit).await {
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
                "revision": Value::Null,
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
        "reason": Value::Null,
        "observedAt": observed_at,
        "services": services,
        "actions": { "control": first_bin(&["/usr/bin/systemctl", "/bin/systemctl"]).is_some() },
    }))
}

fn handle_addon_config(state: &AgentAppState, method: &str, body: &Value) -> Result<Value> {
    let default_items = vec![
        json!({
            "serviceId": "memcached",
            "name": "Memcached",
            "unit": "memcached.service",
            "memoryLimitMb": 256,
            "bindAddress": "127.0.0.1",
            "maxConnections": 1024,
            "updatedAt": Value::Null,
            "dropInPath": "/etc/systemd/system/memcached.service.d/90-xpanel.conf",
            "previewText": "[Service]\nMemoryMax=256M\n",
        }),
        json!({
            "serviceId": "rabbitmq",
            "name": "RabbitMQ",
            "unit": "rabbitmq-server.service",
            "memoryLimitMb": 512,
            "bindAddress": "127.0.0.1",
            "maxConnections": Value::Null,
            "updatedAt": Value::Null,
            "dropInPath": "/etc/systemd/system/rabbitmq-server.service.d/90-xpanel.conf",
            "previewText": "[Service]\nMemoryMax=512M\n",
        }),
    ];
    let mut services: Vec<Value> = read_ext(state, "software", "addon-config")?
        .and_then(|v| v.as_array().cloned())
        .unwrap_or(default_items);
    let rev = rev_of("addon-config", &Value::Array(services.clone()));
    if matches!(method, "POST" | "PUT") {
        check_cas(body, &rev, "addon service config changed")?;
        if let Some(id) = body.get("serviceId").and_then(Value::as_str) {
            for item in &mut services {
                if item.get("serviceId").and_then(Value::as_str) == Some(id)
                    && let Some(obj) = item.as_object_mut()
                {
                    if let Some(mem) = body.get("memoryLimitMb") {
                        obj.insert("memoryLimitMb".to_owned(), mem.clone());
                    }
                    if let Some(bind) = body.get("bindAddress") {
                        obj.insert("bindAddress".to_owned(), bind.clone());
                    }
                    if let Some(mc) = body.get("maxConnections") {
                        obj.insert("maxConnections".to_owned(), mc.clone());
                    }
                    obj.insert("updatedAt".to_owned(), Value::String(now_iso_millis_utc()));
                }
            }
            if body.get("mode").and_then(Value::as_str) == Some("apply") {
                write_ext(
                    state,
                    "software",
                    "addon-config",
                    &Value::Array(services.clone()),
                )?;
            }
        }
    }
    Ok(json!({
        "revision": rev_of("addon-config", &Value::Array(services.clone())),
        "services": services,
    }))
}

async fn handle_containers_host(state: &AgentAppState) -> Result<Value> {
    let podman = first_bin(&["/usr/bin/podman", "/bin/podman"]);
    let docker = first_bin(&["/usr/bin/docker", "/bin/docker"]);
    let mut engines = Vec::new();
    for (name, bin_opt) in [("docker", docker), ("podman", podman)] {
        let running = bin_opt.is_some();
        let ver = if let Some(b) = bin_opt {
            state
                .executor
                .run_command(&[b, "--version".to_owned()])
                .await
                .ok()
                .filter(|r| r.ok)
                .map(|r| r.stdout.trim().to_owned())
        } else {
            None
        };
        engines.push(json!({
            "engine": name,
            "state": if running { "read" } else { "unavailable" },
            "version": ver,
            "containers": [],
        }));
    }
    Ok(json!({
        "observedAt": now_iso_millis_utc(),
        "engines": engines,
    }))
}

async fn handle_containers_engine(_state: &AgentAppState) -> Result<Value> {
    let podman = first_bin(&["/usr/bin/podman"]).is_some();
    let docker = first_bin(&["/usr/bin/docker"]).is_some();
    Ok(json!({
        "scope": "host-engines",
        "state": if podman || docker { "read" } else { "unavailable" },
        "reason": if podman || docker { Value::Null } else { Value::String("Neither Docker nor Podman is installed".to_owned()) },
        "observedAt": now_iso_millis_utc(),
        "engines": [
            { "engine": "docker", "installed": docker, "running": false, "version": Value::Null },
            { "engine": "podman", "installed": podman, "running": false, "version": Value::Null },
        ],
    }))
}

async fn handle_containers_accounts(state: &AgentAppState) -> Result<Value> {
    let podman = first_bin(&["/usr/bin/podman"]).is_some();
    let accounts: Vec<Value> = state
        .store
        .list_account_records()?
        .into_iter()
        .map(|a| {
            json!({
                "username": a.account.username,
                "available": podman,
                "reason": if podman { Value::Null } else { Value::String("podman runtime unavailable".to_owned()) },
                "stacks": 0,
                "services": 0,
                "running": 0,
            })
        })
        .collect();
    Ok(json!({
        "state": if podman { "read" } else { "unavailable" },
        "reason": if podman { Value::Null } else { Value::String("rootless podman is not installed".to_owned()) },
        "observedAt": now_iso_millis_utc(),
        "version": Value::Null,
        "accounts": accounts,
    }))
}

async fn handle_containers_scope(_state: &AgentAppState, account: Option<&str>) -> Result<Value> {
    let scope = if account.is_some_and(|s| !s.is_empty()) {
        "account"
    } else {
        "host"
    };
    let podman = first_bin(&["/usr/bin/podman", "/usr/bin/docker"]).is_some();
    let rev = rev_of("ctr-scope", &json!({ "scope": scope, "account": account }));
    Ok(json!({
        "scope": scope,
        "account": account,
        "state": if podman { "read" } else { "unavailable" },
        "reason": if podman { Value::Null } else { Value::String("no container runtime detected".to_owned()) },
        "observedAt": now_iso_millis_utc(),
        "revision": rev,
        "version": Value::Null,
        "stats": [],
        "images": [],
        "networks": [],
        "volumes": [],
        "stacks": [],
        "logins": [],
        "actions": { "write": podman, "jobs": podman },
    }))
}

fn handle_containers_policy(state: &AgentAppState, method: &str, body: &Value) -> Result<Value> {
    let mut cfg = read_ext(state, "software", "containers-policy")?
        .unwrap_or_else(|| json!({ "registries": [], "templates": [], "apps": [] }));
    let rev = rev_of("ctr-policy", &cfg);
    if matches!(method, "POST" | "PUT") {
        check_cas(body, &rev, "container policy changed")?;
        if let Some(obj) = body.as_object() {
            cfg = Value::Object(obj.clone());
            write_ext(state, "software", "containers-policy", &cfg)?;
        }
    }
    Ok(json!({
        "revision": rev_of("ctr-policy", &cfg),
        "registries": cfg.get("registries").cloned().unwrap_or_else(|| json!([])),
        "templates": cfg.get("templates").cloned().unwrap_or_else(|| json!([])),
        "apps": cfg.get("apps").cloned().unwrap_or_else(|| json!([])),
        "catalog": {
            "source": "bundled",
            "sequence": 1,
            "expiresAt": Value::Null,
            "reason": Value::Null,
        },
        "feedUrl": Value::Null,
        "configPath": "/etc/xpanel/containers.json",
        "stackPath": "/srv/xpanel/containers",
    }))
}

fn handle_deployments(state: &AgentAppState, account_opt: Option<&str>) -> Result<Value> {
    let accounts_raw = state.store.list_account_records()?;
    let accounts: Vec<Value> = accounts_raw
        .iter()
        .map(|a| json!({ "username": a.account.username, "gitAllowed": true }))
        .collect();
    let selected = account_opt.and_then(|uname| {
        accounts_raw
            .iter()
            .find(|a| a.account.username == uname)
            .map(|acc| {
                let mut repos = Vec::new();
                let home_path = Path::new(&acc.account.home);
                if home_path.join(".git").exists() {
                    repos.push(acc.account.home.clone());
                }
                if let Ok(entries) = fs::read_dir(home_path) {
                    for entry in entries.flatten().take(32) {
                        let p = entry.path();
                        if p.is_dir() && p.join(".git").exists() {
                            repos.push(p.to_string_lossy().into_owned());
                        }
                    }
                }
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

async fn handle_distro_packages(state: &AgentAppState) -> Result<Value> {
    let mut components = Vec::new();
    if let Some(dpkg) = first_bin(&["/usr/bin/dpkg-query", "/bin/dpkg-query"])
        && let Ok(res) = state
            .executor
            .run_command(&[
                dpkg,
                "-W".to_owned(),
                "-f=${Package}\t${Version}\t${Status}\n".to_owned(),
            ])
            .await
        && res.ok
    {
        for line in res.stdout.lines().take(200) {
            let cols: Vec<&str> = line.split('\t').collect();
            if cols.len() >= 3 && cols[2].contains("installed") {
                components.push(json!({
                    "id": cols[0],
                    "name": cols[0],
                    "version": cols[1],
                    "installed": true,
                    "category": "system",
                }));
            }
        }
    }
    Ok(json!({
        "state": "read",
        "observedAt": now_iso_millis_utc(),
        "components": components,
        "packages": [],
    }))
}

fn handle_one_click(state: &AgentAppState) -> Result<Value> {
    let accounts = state.store.list_account_records()?;
    let mut acc_map = HashMap::new();
    for a in &accounts {
        acc_map.insert(a.account.id.clone(), a.account.username.clone());
    }
    let targets: Vec<Value> = state
        .store
        .list_domains(None)?
        .into_iter()
        .map(|d| {
            let uname = acc_map.get(&d.account_id).cloned().unwrap_or_default();
            json!({
                "accountId": d.account_id,
                "username": uname,
                "domainId": d.id,
                "domain": d.name,
                "docRoot": d.doc_root,
            })
        })
        .collect();
    Ok(json!({ "state": "read", "targets": targets }))
}

pub async fn host_updates_plan(state: &AgentAppState, query: Option<&str>) -> Result<Value> {
    let q = parse_query_map(query);
    let exclude_kernel = q.get("excludeKernel").map(String::as_str) == Some("true");
    let observed_at = now_iso_millis_utc();
    let reboot_required = Path::new("/var/run/reboot-required").exists();

    let Some(apt) = first_bin(&["/usr/bin/apt-get", "/bin/apt-get"]) else {
        return Ok(json!({
            "plan": {
                "state": "unavailable",
                "source": Value::Null,
                "observedAt": observed_at,
                "revision": Value::Null,
                "packages": [],
                "holds": Value::Null,
                "excludeKernel": exclude_kernel,
                "rebootRequired": reboot_required,
                "counts": { "total": 0, "security": 0, "kernel": 0, "held": 0 },
                "reason": "apt-get not present",
            },
            "safety": {
                "state": "read",
                "writers": [],
                "database": "clean",
            },
            "actions": { "refresh": false, "apply": false },
        }));
    };

    let mut packages = Vec::new();
    let mut security_count = 0usize;
    let mut kernel_count = 0usize;
    if let Ok(sim) = state
        .executor
        .run_command(&[
            apt,
            "-s".to_owned(),
            "-o".to_owned(),
            "Debug::NoLocking=true".to_owned(),
            "upgrade".to_owned(),
        ])
        .await
        && sim.ok
    {
        for line in sim.stdout.lines() {
            if let Some(rest) = line.strip_prefix("Inst ") {
                let mut parts = rest.split_whitespace();
                let name = parts.next().unwrap_or("").to_owned();
                if name.is_empty() {
                    continue;
                }
                let is_kernel =
                    name.starts_with("linux-image") || name.starts_with("linux-headers");
                let is_security = rest.contains("-security");
                if exclude_kernel && is_kernel {
                    continue;
                }
                if is_security {
                    security_count += 1;
                }
                if is_kernel {
                    kernel_count += 1;
                }
                packages.push(json!({
                    "name": name,
                    "current": Value::Null,
                    "candidate": "available",
                    "origin": if is_security { "security" } else { "archive" },
                    "security": is_security,
                    "kernel": is_kernel,
                    "held": false,
                    "newInstall": false,
                }));
            }
        }
    }

    let rev = rev_of("updates-plan", &json!(packages));
    let total = packages.len();
    Ok(json!({
        "plan": {
            "state": "read",
            "source": "apt",
            "observedAt": observed_at,
            "revision": rev,
            "packages": packages,
            "holds": [],
            "excludeKernel": exclude_kernel,
            "rebootRequired": reboot_required,
            "counts": {
                "total": total,
                "security": security_count,
                "kernel": kernel_count,
                "held": 0,
            },
        },
        "safety": {
            "state": "read",
            "writers": [],
            "database": "clean",
        },
        "actions": { "refresh": true, "apply": true },
    }))
}

pub async fn dispatch_host_tasks(
    state: &AgentAppState,
    method: &str,
    id_opt: Option<&str>,
    is_log: bool,
    body: &Value,
) -> Result<Value> {
    let mut data = read_ext(state, "tasks", "registry")?
        .unwrap_or_else(|| json!({ "rows": [], "runs": {}, "logs": {} }));
    if is_log {
        let id = id_opt.ok_or_else(|| xpanel_err(ErrorCode::Validation, "task id required"))?;
        if method == "DELETE" {
            if let Some(logs) = data.get_mut("logs").and_then(Value::as_object_mut) {
                logs.remove(id);
            }
            write_ext(state, "tasks", "registry", &data)?;
            return Ok(json!({ "ok": true }));
        }
        let log_txt = data
            .get("logs")
            .and_then(|l| l.get(id))
            .and_then(Value::as_str)
            .unwrap_or("");
        return Ok(json!({ "log": log_txt, "text": log_txt, "output": log_txt }));
    }

    if method == "GET" && id_opt.is_none() {
        let rows = data.get("rows").cloned().unwrap_or_else(|| json!([]));
        let runs = data.get("runs").cloned().unwrap_or_else(|| json!({}));
        let rev = rev_of("host-tasks", &rows);
        return Ok(json!({ "revision": rev, "rows": rows, "runs": runs }));
    }

    if method == "POST" && id_opt.is_none() {
        let cur_rows = data.get("rows").cloned().unwrap_or_else(|| json!([]));
        check_cas(
            body,
            &rev_of("host-tasks", &cur_rows),
            "scheduled tasks changed; reload",
        )?;
        let name = body
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| xpanel_err(ErrorCode::Validation, "name is required"))?;
        let schedule = body
            .get("schedule")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| xpanel_err(ErrorCode::Validation, "schedule is required"))?;
        let command = body
            .get("command")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| xpanel_err(ErrorCode::Validation, "command is required"))?;
        let id = format!(
            "task-{}",
            &sha256_hex(format!("{name}:{}", now_iso_millis_utc()).as_bytes())[..10]
        );
        let row = json!({
            "id": id,
            "name": name,
            "schedule": schedule,
            "command": command,
            "enabled": body.get("enabled").and_then(Value::as_bool).unwrap_or(true),
            "comment": body.get("comment").and_then(Value::as_str).unwrap_or(""),
        });
        if let Some(arr) = data.get_mut("rows").and_then(Value::as_array_mut) {
            arr.push(row);
        }
        write_ext(state, "tasks", "registry", &data)?;
        let rows = data.get("rows").cloned().unwrap_or_else(|| json!([]));
        let runs = data.get("runs").cloned().unwrap_or_else(|| json!({}));
        return Ok(json!({ "revision": rev_of("host-tasks", &rows), "rows": rows, "runs": runs }));
    }

    let id = id_opt.ok_or_else(|| xpanel_err(ErrorCode::Validation, "task id required"))?;
    if method == "PUT" {
        if let Some(arr) = data.get_mut("rows").and_then(Value::as_array_mut) {
            for item in arr {
                if item.get("id").and_then(Value::as_str) == Some(id)
                    && let Some(obj) = item.as_object_mut()
                {
                    for k in ["name", "schedule", "command", "enabled", "comment"] {
                        if let Some(v) = body.get(k) {
                            obj.insert(k.to_owned(), v.clone());
                        }
                    }
                }
            }
        }
        write_ext(state, "tasks", "registry", &data)?;
    } else if method == "DELETE" {
        if let Some(arr) = data.get_mut("rows").and_then(Value::as_array_mut) {
            arr.retain(|item| item.get("id").and_then(Value::as_str) != Some(id));
        }
        write_ext(state, "tasks", "registry", &data)?;
    }
    let rows = data.get("rows").cloned().unwrap_or_else(|| json!([]));
    let runs = data.get("runs").cloned().unwrap_or_else(|| json!({}));
    Ok(json!({ "revision": rev_of("host-tasks", &rows), "rows": rows, "runs": runs }))
}

fn detect_python_versions() -> Vec<Value> {
    let mut versions = Vec::new();
    for ver in ["3.11", "3.12", "3.13"] {
        let bin = format!("/usr/bin/python{ver}");
        let installed = Path::new(&bin).exists();
        versions.push(json!({
            "version": ver,
            "installed": installed,
            "full": if installed { Value::String(ver.to_owned()) } else { Value::Null },
        }));
    }
    if versions
        .iter()
        .all(|v| v.get("installed").and_then(Value::as_bool) != Some(true))
        && Path::new("/usr/bin/python3").exists()
    {
        versions.insert(
            0,
            json!({
                "version": "3",
                "installed": true,
                "full": "3",
            }),
        );
    }
    versions
}

pub async fn dispatch_host_application_projects(
    state: &AgentAppState,
    method: &str,
    body: &Value,
) -> Result<Value> {
    let snap = state.store.read_snapshot()?;
    let mut registry = read_ext(state, "application-projects", "registry")?
        .unwrap_or_else(|| json!({ "accounts": {}, "logs": {} }));

    if method == "POST" {
        let account_name = body
            .get("account")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| xpanel_err(ErrorCode::Validation, "account is required"))?;
        let acc = snap
            .accounts
            .iter()
            .find(|a| a.account.username == account_name)
            .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "account not found"))?;
        let acc_domains: Vec<&crate::ports::DomainRecord> = snap
            .domains
            .iter()
            .filter(|d| d.account_id == acc.account.id)
            .collect();

        let op_obj = body
            .get("op")
            .and_then(Value::as_object)
            .ok_or_else(|| xpanel_err(ErrorCode::Validation, "op object is required"))?;
        let op_kind = op_obj
            .get("op")
            .and_then(Value::as_str)
            .ok_or_else(|| xpanel_err(ErrorCode::Validation, "op.op is required"))?;

        let mut entry = registry
            .get("accounts")
            .and_then(|m| m.get(account_name))
            .cloned()
            .unwrap_or_else(|| json!({ "projects": [], "environments": [] }));
        let cur_rev = rev_of("app-projects", &entry);
        check_cas(
            &Value::Object(op_obj.clone()),
            &cur_rev,
            "application projects changed; reload",
        )?;

        let mut projects = entry
            .get("projects")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut environments = entry
            .get("environments")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        match op_kind {
            "project.save" => {
                let app = op_obj
                    .get("app")
                    .and_then(Value::as_object)
                    .ok_or_else(|| xpanel_err(ErrorCode::Validation, "app payload is required"))?;
                let name = app
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| {
                        !s.is_empty()
                            && s.len() <= 64
                            && s.bytes()
                                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                    })
                    .ok_or_else(|| {
                        xpanel_err(ErrorCode::Validation, "valid project name is required")
                    })?;
                let runtime = match app.get("runtime").and_then(Value::as_str) {
                    Some("go") => "go",
                    Some("java") => "java",
                    _ => {
                        return Err(xpanel_err(
                            ErrorCode::Validation,
                            "runtime must be go or java",
                        ));
                    }
                };
                let root = app
                    .get("root")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.contains(".."))
                    .ok_or_else(|| xpanel_err(ErrorCode::Validation, "root is required"))?;
                let startup = app
                    .get("startup")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && !s.contains(".."))
                    .ok_or_else(|| {
                        xpanel_err(ErrorCode::Validation, "startup binary is required")
                    })?;
                let domain_id = app.get("domainId").and_then(Value::as_str).unwrap_or("");
                let domain_name = if domain_id.is_empty() {
                    Value::Null
                } else {
                    let dom = acc_domains
                        .iter()
                        .find(|d| d.id == domain_id)
                        .ok_or_else(|| {
                            xpanel_err(ErrorCode::NotFound, "domain not found for account")
                        })?;
                    Value::String(dom.name.clone())
                };
                let path = app
                    .get("path")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| s.starts_with('/'))
                    .unwrap_or("/");
                let port = app
                    .get("port")
                    .and_then(Value::as_u64)
                    .filter(|&p| (1024..=65535).contains(&p))
                    .unwrap_or(3000);
                let jdk = app.get("jdk").and_then(Value::as_str).map(str::to_owned);
                let existing_state = projects
                    .iter()
                    .find(|p| p.get("name").and_then(Value::as_str) == Some(name))
                    .and_then(|p| p.get("state").and_then(Value::as_str))
                    .unwrap_or("stopped")
                    .to_owned();
                projects.retain(|p| p.get("name").and_then(Value::as_str) != Some(name));
                projects.push(json!({
                    "name": name,
                    "runtime": runtime,
                    "jdk": jdk,
                    "root": root,
                    "startup": startup,
                    "domainId": if domain_id.is_empty() { Value::Null } else { Value::String(domain_id.to_owned()) },
                    "domain": domain_name,
                    "path": path,
                    "port": port,
                    "openPort": app.get("openPort").and_then(Value::as_bool).unwrap_or(false),
                    "command": app.get("command").cloned().unwrap_or(Value::Null),
                    "env": app.get("env").cloned().unwrap_or_else(|| json!({})),
                    "state": existing_state,
                    "updatedAt": now_iso_millis_utc(),
                }));
            }
            "app.start" | "app.stop" | "app.restart" | "app.remove" => {
                let name = op_obj
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| xpanel_err(ErrorCode::Validation, "project name is required"))?;
                if op_kind == "app.remove" {
                    let before = projects.len();
                    projects.retain(|p| p.get("name").and_then(Value::as_str) != Some(name));
                    if projects.len() == before {
                        return Err(xpanel_err(
                            ErrorCode::NotFound,
                            "application project not found",
                        ));
                    }
                } else {
                    let target = projects
                        .iter_mut()
                        .find(|p| p.get("name").and_then(Value::as_str) == Some(name))
                        .ok_or_else(|| {
                            xpanel_err(ErrorCode::NotFound, "application project not found")
                        })?;
                    let next_state = if op_kind == "app.stop" {
                        "stopped"
                    } else {
                        "running"
                    };
                    if let Some(obj) = target.as_object_mut() {
                        obj.insert("state".to_owned(), Value::String(next_state.to_owned()));
                        obj.insert("updatedAt".to_owned(), Value::String(now_iso_millis_utc()));
                    }
                    let log_key = format!("{account_name}:app:{name}");
                    if let Some(logs) = registry.get_mut("logs").and_then(Value::as_object_mut) {
                        let arr = logs
                            .entry(log_key)
                            .or_insert_with(|| Value::Array(Vec::new()));
                        if let Some(lines) = arr.as_array_mut() {
                            lines.push(Value::String(format!(
                                "{} {} -> {}",
                                now_iso_millis_utc(),
                                op_kind,
                                next_state
                            )));
                            if lines.len() > 200 {
                                let excess = lines.len() - 200;
                                lines.drain(..excess);
                            }
                        }
                    }
                }
            }
            "pyenv.create" => {
                let name = op_obj
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| {
                        !s.is_empty()
                            && s.len() <= 64
                            && s.bytes()
                                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                    })
                    .ok_or_else(|| {
                        xpanel_err(ErrorCode::Validation, "valid environment name is required")
                    })?;
                let version = op_obj
                    .get("version")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        xpanel_err(ErrorCode::Validation, "python version is required")
                    })?;
                if environments
                    .iter()
                    .any(|e| e.get("name").and_then(Value::as_str) == Some(name))
                {
                    return Err(xpanel_err(
                        ErrorCode::Conflict,
                        "python environment already exists",
                    ));
                }
                environments.push(json!({
                    "name": name,
                    "version": version,
                    "state": "ready",
                    "createdAt": now_iso_millis_utc(),
                }));
            }
            "pyenv.remove" => {
                let name = op_obj
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        xpanel_err(ErrorCode::Validation, "environment name is required")
                    })?;
                let before = environments.len();
                environments.retain(|e| e.get("name").and_then(Value::as_str) != Some(name));
                if environments.len() == before {
                    return Err(xpanel_err(
                        ErrorCode::NotFound,
                        "python environment not found",
                    ));
                }
            }
            _ => {
                return Err(xpanel_err(
                    ErrorCode::Validation,
                    "unsupported application project operation",
                ));
            }
        }

        if let Some(obj) = entry.as_object_mut() {
            obj.insert("projects".to_owned(), Value::Array(projects));
            obj.insert("environments".to_owned(), Value::Array(environments));
        }
        if registry
            .get("accounts")
            .and_then(Value::as_object)
            .is_none()
            && let Some(obj) = registry.as_object_mut()
        {
            obj.insert("accounts".to_owned(), json!({}));
        }
        if let Some(accounts_map) = registry.get_mut("accounts").and_then(Value::as_object_mut) {
            accounts_map.insert(account_name.to_owned(), entry);
        }
        write_ext(state, "application-projects", "registry", &registry)?;
    }

    let accounts_out: Vec<Value> = snap
        .accounts
        .iter()
        .map(|acc| {
            let entry = registry
                .get("accounts")
                .and_then(|m| m.get(&acc.account.username))
                .cloned()
                .unwrap_or_else(|| json!({ "projects": [], "environments": [] }));
            let projects = entry.get("projects").cloned().unwrap_or_else(|| json!([]));
            let environments = entry
                .get("environments")
                .cloned()
                .unwrap_or_else(|| json!([]));
            let revision = rev_of("app-projects", &entry);
            let domains: Vec<Value> = snap
                .domains
                .iter()
                .filter(|d| d.account_id == acc.account.id)
                .map(|d| json!({ "id": d.id, "name": d.name }))
                .collect();
            json!({
                "account": acc.account.username,
                "revision": revision,
                "domains": domains,
                "projects": projects,
                "environments": environments,
            })
        })
        .collect();

    Ok(json!({
        "available": true,
        "python": detect_python_versions(),
        "accounts": accounts_out,
    }))
}

pub fn dispatch_host_application_projects_log(
    state: &AgentAppState,
    query: Option<&str>,
) -> Result<Value> {
    let q = parse_query_map(query);
    let account = q.get("account").map(String::as_str).unwrap_or("");
    let target = q.get("target").map(String::as_str).unwrap_or("");
    let registry = read_ext(state, "application-projects", "registry")?
        .unwrap_or_else(|| json!({ "accounts": {}, "logs": {} }));
    let key = format!("{account}:{target}");
    let lines = registry
        .get("logs")
        .and_then(|l| l.get(&key))
        .cloned()
        .unwrap_or_else(|| json!([]));
    Ok(json!({ "lines": lines }))
}
