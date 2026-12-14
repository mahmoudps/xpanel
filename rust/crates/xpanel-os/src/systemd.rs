//! Systemd unit & cgroup v2 slice renderers, per-account isolation, Cron systemd timers,
//! WebDisk/CalDAV units, Pure-FTPd passwd, SSHD hardening & fail2ban decisions, nftables firewall,
//! and account provisioning/termination/host-config actions.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;
use xpanel_core::{Account, Limit, OsFamily, ResourceLimits, Result, ShellAccess};

use crate::crypto::{hex_lower, sha256};
use crate::types::{
    AccountRef, ConfigTest, FirewallProtocol, FirewallRule, FirewallRuleKind, HostAction,
    SystemdVerb,
};
use crate::validate::{
    assert_abs_path, assert_account, assert_account_id, assert_account_ref, assert_id,
    assert_line, assert_no_control, assert_str_max, canonical_ipv4, canonical_ipv6, format_cidr,
    format_ip, invalid, normalize_hostname, parse_cidr_strict, parse_forward_target, parse_ip,
    parse_port_spec, sh_quote, to_systemd_io_device, validate_home, validate_username,
    validation_err, DAV_PUBLIC_PORTS,
};
use crate::web::{cert_paths, XP_FPM_LOG_DIR, XP_FPM_RUN_DIR};
use crate::web_backend::{fpm_conf_dir, fpm_unit_name};
use crate::RenderedFile;

pub const ACCOUNT_SLICE_PREFIX: &str = "xpanel-";
pub const UNIT_DIR: &str = "/etc/systemd/system";
pub const DAV_NGINX_DIR: &str = "/etc/nginx/xpanel-dav";
pub const PURE_FTPD_PASSWD_PATH: &str = "/etc/pure-ftpd/pureftpd.passwd";
pub const SSHD_DROPIN_PATH: &str = "/etc/ssh/sshd_config.d/00-xpanel.conf";
pub const NFTABLES_CONF_PATH: &str = "/etc/nftables.d/xpanel.nft";
pub const CONTAINER_GUARD_PATH: &str = "/etc/nftables.d/xpanel-container-guard.nft";
pub const FORWARDING_SYSCTL_PATH: &str = "/etc/sysctl.d/99-xpanel-forwarding.conf";

pub const ALLOWED_NOLOGIN_SHELLS: &[&str] = &["/usr/sbin/nologin", "/sbin/nologin"];

// =================================================================================================
// Cgroup v2 account slices (packages/render/src/system/slice.ts)
// =================================================================================================

pub fn account_slice_name(username: &str) -> Result<String> {
    let u = validate_username(username)?;
    Ok(format!("{ACCOUNT_SLICE_PREFIX}{u}.slice"))
}

pub fn account_slice_cgroup_path(username: &str) -> Result<String> {
    let slice = account_slice_name(username)?;
    Ok(format!("/sys/fs/cgroup/{slice}"))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SliceIoDeviceInput {
    pub device: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub io_weight: Option<u16>,
}

pub fn slice_control_dirs(
    limits: &ResourceLimits,
    io_device: Option<&str>,
) -> Result<Vec<(String, String)>> {
    let mut dirs = Vec::new();
    match limits.cpu_percent {
        Limit::Bounded(pct) => {
            if pct == 0 || pct > 6400 {
                return Err(invalid(
                    "cpuPercent",
                    &pct.to_string(),
                    "must be in 1..=6400",
                ));
            }
            dirs.push(("CPUQuota".to_string(), format!("{pct}%")));
        }
        Limit::Unlimited => {}
    }
    match limits.memory_mb {
        Limit::Bounded(mb) => {
            if mb == 0 {
                return Err(invalid("memoryMb", "0", "must be > 0"));
            }
            let high_mb = (mb.saturating_mul(90) / 100).max(1);
            dirs.push(("MemoryHigh".to_string(), format!("{high_mb}M")));
            dirs.push(("MemoryMax".to_string(), format!("{mb}M")));
            dirs.push(("MemorySwapMax".to_string(), "0".to_string()));
        }
        Limit::Unlimited => {}
    }
    match limits.max_processes {
        Limit::Bounded(tasks) => {
            if tasks == 0 || tasks > 1_000_000 {
                return Err(invalid(
                    "maxProcesses",
                    &tasks.to_string(),
                    "must be in 1..=1000000",
                ));
            }
            dirs.push(("TasksMax".to_string(), tasks.to_string()));
        }
        Limit::Unlimited => {}
    }

    let has_io_bps = matches!(limits.io_read_bps, Limit::Bounded(_))
        || matches!(limits.io_write_bps, Limit::Bounded(_))
        || matches!(limits.io_read_iops, Limit::Bounded(_))
        || matches!(limits.io_write_iops, Limit::Bounded(_));

    if has_io_bps {
        dirs.push(("IOAccounting".to_string(), "yes".to_string()));
        if let Some(dev_raw) = io_device.map(str::trim).filter(|s| !s.is_empty()) {
            let dev = to_systemd_io_device(dev_raw)?;
            if let Limit::Bounded(v) = limits.io_read_bps {
                dirs.push(("IOReadBandwidthMax".to_string(), format!("{dev} {v}")));
            }
            if let Limit::Bounded(v) = limits.io_write_bps {
                dirs.push(("IOWriteBandwidthMax".to_string(), format!("{dev} {v}")));
            }
            if let Limit::Bounded(v) = limits.io_read_iops {
                dirs.push(("IOReadIOPSMax".to_string(), format!("{dev} {v}")));
            }
            if let Limit::Bounded(v) = limits.io_write_iops {
                dirs.push(("IOWriteIOPSMax".to_string(), format!("{dev} {v}")));
            }
        }
    }
    dirs.push(("CPUAccounting".to_string(), "yes".to_string()));
    dirs.push(("MemoryAccounting".to_string(), "yes".to_string()));
    dirs.push(("TasksAccounting".to_string(), "yes".to_string()));
    Ok(dirs)
}

pub fn slice_body_lines(
    limits: &ResourceLimits,
    io_device: Option<&str>,
) -> Result<Vec<String>> {
    Ok(slice_control_dirs(limits, io_device)?
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect())
}

pub fn render_account_slice(
    account: &Account,
    limits: &ResourceLimits,
    io_device: Option<&str>,
    unit_dir: Option<&str>,
) -> Result<RenderedFile> {
    assert_account(account)?;
    let slice = account_slice_name(&account.username)?;
    let dir = assert_abs_path("unit_dir", unit_dir.unwrap_or(UNIT_DIR))?;
    let body = slice_body_lines(limits, io_device)?;
    let content = format!(
        "# Managed by xPanel — cgroup v2 resource boundary for {}\n\
[Unit]\n\
Description=xPanel resource slice for account {}\n\
Before=slices.target\n\n\
[Slice]\n\
{}\n",
        account.username,
        account.username,
        body.join("\n")
    );
    Ok(RenderedFile {
        path: format!("{dir}/{slice}"),
        content,
        mode: 0o644,
    })
}

pub fn slice_properties(
    limits: &ResourceLimits,
    io_device: Option<&str>,
) -> Result<Vec<String>> {
    slice_body_lines(limits, io_device)
}

pub fn slice_update_actions(
    account: &Account,
    limits: &ResourceLimits,
    io_device: Option<&str>,
) -> Result<Vec<HostAction>> {
    assert_account(account)?;
    let slice = account_slice_name(&account.username)?;
    let mut properties = BTreeMap::new();
    for (k, v) in slice_control_dirs(limits, io_device)? {
        properties.insert(k, v);
    }
    Ok(vec![
        HostAction::SystemdDaemonReload,
        HostAction::SystemdSetProperty {
            unit: slice,
            properties,
        },
    ])
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SliceEnforcementResult {
    pub unified_cgroup_v2: bool,
    pub controllers: Vec<String>,
    pub missing_controllers: Vec<String>,
    pub enforced: bool,
}

pub fn parse_cgroup_controllers(raw: &str) -> Vec<String> {
    raw.split_whitespace()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

pub fn slice_enforcement(
    is_cgroup_v2: bool,
    controllers_raw: &str,
    limits: &ResourceLimits,
) -> SliceEnforcementResult {
    let available: BTreeSet<String> = parse_cgroup_controllers(controllers_raw)
        .into_iter()
        .collect();
    let mut needed = Vec::new();
    if matches!(limits.cpu_percent, Limit::Bounded(_)) {
        needed.push("cpu");
    }
    if matches!(limits.memory_mb, Limit::Bounded(_)) {
        needed.push("memory");
    }
    if matches!(limits.max_processes, Limit::Bounded(_)) {
        needed.push("pids");
    }
    if matches!(limits.io_read_bps, Limit::Bounded(_))
        || matches!(limits.io_write_bps, Limit::Bounded(_))
        || matches!(limits.io_read_iops, Limit::Bounded(_))
        || matches!(limits.io_write_iops, Limit::Bounded(_))
    {
        needed.push("io");
    }
    let missing: Vec<String> = needed
        .into_iter()
        .filter(|c| !available.contains(*c))
        .map(ToString::to_string)
        .collect();
    SliceEnforcementResult {
        unified_cgroup_v2: is_cgroup_v2,
        controllers: available.into_iter().collect(),
        enforced: is_cgroup_v2 && missing.is_empty(),
        missing_controllers: missing,
    }
}

pub fn describe_workload_cgroup_contract(account: &Account) -> Result<Vec<String>> {
    assert_account(account)?;
    let slice = account_slice_name(&account.username)?;
    Ok(vec![
        format!("Slice={slice}"),
        "ManagedBy=systemd".to_string(),
        format!("User={}", account.username),
        format!("Group={}", account.username),
    ])
}

// =================================================================================================
// Per-account isolation helper & systemd unit renderers (packages/render/src/system/units.ts)
// =================================================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitIsolationOptions {
    pub home: String,
    pub writable_paths: Vec<String>,
    pub read_only_paths: Vec<String>,
    pub protect_home_tmpfs: bool,
    pub allow_execmem: bool,
}

pub fn isolation(
    username: &str,
    opts: &UnitIsolationOptions,
) -> Result<Vec<String>> {
    let user = validate_username(username)?;
    let home = validate_home(&opts.home, Some(&user))?;
    let slice = account_slice_name(&user)?;
    let mut lines = vec![
        format!("User={user}"),
        format!("Group={user}"),
        format!("Slice={slice}"),
        "PrivateTmp=yes".to_string(),
        "ProtectSystem=strict".to_string(),
        format!(
            "ProtectHome={}",
            if opts.protect_home_tmpfs {
                "tmpfs"
            } else {
                "read-only"
            }
        ),
        format!("BindPaths={home}"),
        "NoNewPrivileges=yes".to_string(),
        "RestrictSUIDSGID=yes".to_string(),
        "ProtectControlGroups=yes".to_string(),
        "ProtectKernelTunables=yes".to_string(),
        "ProtectKernelModules=yes".to_string(),
        "ProtectKernelLogs=yes".to_string(),
        "LockPersonality=yes".to_string(),
        "RestrictNamespaces=yes".to_string(),
        "RestrictRealtime=yes".to_string(),
        "SystemCallArchitectures=native".to_string(),
        "CapabilityBoundingSet=".to_string(),
        "AmbientCapabilities=".to_string(),
        "UMask=0027".to_string(),
    ];
    if !opts.allow_execmem {
        lines.push("MemoryDenyWriteExecute=yes".to_string());
    }
    if !opts.writable_paths.is_empty() {
        let mut clean = Vec::new();
        for p in &opts.writable_paths {
            clean.push(assert_abs_path("ReadWritePaths", p)?.to_string());
        }
        lines.push(format!("ReadWritePaths={}", clean.join(" ")));
    }
    if !opts.read_only_paths.is_empty() {
        let mut clean = Vec::new();
        for p in &opts.read_only_paths {
            clean.push(assert_abs_path("ReadOnlyPaths", p)?.to_string());
        }
        lines.push(format!("ReadOnlyPaths={}", clean.join(" ")));
    }
    Ok(lines)
}

pub fn render_fpm_unit(
    account: &Account,
    php_version: &str,
    fpm_binary: &str,
    unit_dir: Option<&str>,
) -> Result<RenderedFile> {
    assert_account(account)?;
    let ver = crate::validate::assert_php_version(php_version)?;
    let bin = assert_abs_path("fpm_binary", fpm_binary)?;
    let dir = assert_abs_path("unit_dir", unit_dir.unwrap_or(UNIT_DIR))?;
    let unit = fpm_unit_name(&account.username, ver);
    let conf = format!("{}/php-fpm.conf", fpm_conf_dir(ver)?);
    let sock_dir = XP_FPM_RUN_DIR;
    let log_dir = format!("{XP_FPM_LOG_DIR}/{}", account.username);
    let iso = isolation(
        &account.username,
        &UnitIsolationOptions {
            home: account.home.clone(),
            writable_paths: vec![sock_dir.to_string(), log_dir],
            read_only_paths: vec![fpm_conf_dir(ver)?],
            protect_home_tmpfs: true,
            allow_execmem: true,
        },
    )?;
    let content = format!(
        "# Managed by xPanel — isolated PHP-FPM {ver} master for {}\n\
[Unit]\n\
Description=xPanel PHP {ver} FPM instance for {}\n\
After=network-online.target\n\n\
[Service]\n\
Type=simple\n\
ExecStart={bin} --nodaemonize --fpm-config {conf}\n\
ExecReload=/bin/kill -USR2 $MAINPID\n\
Restart=on-failure\n\
RestartSec=3\n\
RuntimeDirectory=xpanel-fpm\n\
RuntimeDirectoryPreserve=yes\n\
{}\n\n\
[Install]\n\
WantedBy=multi-user.target\n",
        account.username,
        account.username,
        iso.join("\n")
    );
    Ok(RenderedFile {
        path: format!("{dir}/{unit}"),
        content,
        mode: 0o644,
    })
}

pub fn verify_fpm_unit_isolation(unit_content: &str, username: &str) -> Result<Vec<String>> {
    let u = validate_username(username)?;
    let slice = account_slice_name(&u)?;
    let mut issues = Vec::new();
    for required in [
        format!("User={u}"),
        format!("Group={u}"),
        format!("Slice={slice}"),
        "PrivateTmp=yes".to_string(),
        "ProtectSystem=strict".to_string(),
        "NoNewPrivileges=yes".to_string(),
    ] {
        if !unit_content.contains(&required) {
            issues.push(format!("missing required directive: {required}"));
        }
    }
    Ok(issues)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppPaths {
    pub unit_name: String,
    pub unit_path: String,
    pub socket_path: String,
    pub log_dir: String,
}

pub fn app_paths(account: &Account, app_id: &str, unit_dir: Option<&str>) -> Result<AppPaths> {
    assert_account(account)?;
    let id = assert_id(app_id, "app id")?;
    let dir = assert_abs_path("unit_dir", unit_dir.unwrap_or(UNIT_DIR))?;
    let unit_name = format!("xpanel-app-{}-{id}.service", account.username);
    Ok(AppPaths {
        unit_path: format!("{dir}/{unit_name}"),
        unit_name,
        socket_path: format!("/run/xpanel-apps/{}-{id}.sock", account.username),
        log_dir: format!("{}/logs/apps/{id}", account.home),
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppUnitSpec {
    pub id: String,
    pub runtime: String,
    pub working_dir: String,
    pub entry_command: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

pub fn render_app_units(
    account: &Account,
    spec: &AppUnitSpec,
    unit_dir: Option<&str>,
) -> Result<Vec<RenderedFile>> {
    let paths = app_paths(account, &spec.id, unit_dir)?;
    let workdir = validate_home(&spec.working_dir, Some(&account.username))?;
    if spec.entry_command.is_empty() {
        return Err(validation_err("app entryCommand cannot be empty"));
    }
    let mut quoted_cmd = Vec::with_capacity(spec.entry_command.len());
    for arg in &spec.entry_command {
        quoted_cmd.push(sh_quote(arg, "app entryCommand arg")?);
    }
    let mut env_lines = Vec::new();
    for (k, v) in &spec.env {
        assert_line("env var name", k, 64)?;
        if !k
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        {
            return Err(invalid("env var name", k, "must match [A-Z0-9_]+"));
        }
        assert_line("env var value", v, 1024)?;
        env_lines.push(format!("Environment={}={}", k, sh_quote(v, "env val")?));
    }
    if let Some(p) = spec.port {
        if p < 1024 {
            return Err(invalid(
                "app port",
                &p.to_string(),
                "unprivileged account apps must bind >= 1024",
            ));
        }
        env_lines.push(format!("Environment=PORT={p}"));
    }
    let iso = isolation(
        &account.username,
        &UnitIsolationOptions {
            home: account.home.clone(),
            writable_paths: vec![workdir.clone(), paths.log_dir.clone()],
            read_only_paths: Vec::new(),
            protect_home_tmpfs: true,
            allow_execmem: true,
        },
    )?;
    let env_block = if env_lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", env_lines.join("\n"))
    };
    let unit_content = format!(
        "# Managed by xPanel — isolated {} runtime {}\n\
[Unit]\n\
Description=xPanel {} app {} ({})\n\
After=network-online.target\n\n\
[Service]\n\
Type=simple\n\
WorkingDirectory={workdir}\n\
ExecStart={}\n\
Restart=on-failure\n\
RestartSec=3\n\
{env_block}{}\n\n\
[Install]\n\
WantedBy=multi-user.target\n",
        spec.runtime,
        spec.id,
        spec.runtime,
        spec.id,
        account.username,
        quoted_cmd.join(" "),
        iso.join("\n")
    );
    Ok(vec![RenderedFile {
        path: paths.unit_path,
        content: unit_content,
        mode: 0o644,
    }])
}

pub fn render_wsgi_launcher(
    account: &Account,
    app_id: &str,
    wsgi_module: &str,
    venv_python: &str,
) -> Result<RenderedFile> {
    assert_account(account)?;
    let id = assert_id(app_id, "app id")?;
    assert_line("wsgi_module", wsgi_module, 128)?;
    let py = assert_abs_path("venv_python", venv_python)?;
    let content = format!(
        "#!/bin/sh\n\
# Managed by xPanel — WSGI launcher for {}\n\
exec {} -m gunicorn --workers 2 --bind unix:/run/xpanel-apps/{}-{id}.sock {}\n",
        account.username,
        sh_quote(py, "python")?,
        account.username,
        sh_quote(wsgi_module, "wsgi_module")?
    );
    Ok(RenderedFile {
        path: format!("{}/apps/{id}/wsgi-start.sh", account.home),
        content,
        mode: 0o750,
    })
}

pub fn render_static_wsgi(account: &Account, app_id: &str) -> Result<RenderedFile> {
    assert_account(account)?;
    let id = assert_id(app_id, "app id")?;
    let content = format!(
        "# Managed by xPanel — placeholder WSGI entrypoint for {}/{id}\n\
def application(environ, start_response):\n\
    start_response('200 OK', [('Content-Type', 'text/plain; charset=utf-8')])\n\
    return [b'xPanel Python runtime ready']\n",
        account.username
    );
    Ok(RenderedFile {
        path: format!("{}/apps/{id}/passenger_wsgi.py", account.home),
        content,
        mode: 0o644,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachePaths {
    pub unit_name: String,
    pub unit_path: String,
    pub socket_path: String,
    pub conf_path: String,
    pub data_dir: String,
}

pub fn cache_paths(
    account: &Account,
    engine: &str,
    unit_dir: Option<&str>,
) -> Result<CachePaths> {
    assert_account(account)?;
    if !matches!(engine, "redis" | "valkey" | "memcached") {
        return Err(invalid("cache engine", engine, "must be redis, valkey, or memcached"));
    }
    let dir = assert_abs_path("unit_dir", unit_dir.unwrap_or(UNIT_DIR))?;
    let unit_name = format!("xpanel-{engine}-{}.service", account.username);
    Ok(CachePaths {
        unit_path: format!("{dir}/{unit_name}"),
        unit_name,
        socket_path: format!("/run/xpanel-{engine}/{}.sock", account.username),
        conf_path: format!("/etc/xpanel-{engine}/{}.conf", account.username),
        data_dir: format!("{}/.xpanel-{engine}", account.home),
    })
}

pub fn render_cache_unit(
    account: &Account,
    engine: &str,
    memory_mb: u32,
    unit_dir: Option<&str>,
) -> Result<Vec<RenderedFile>> {
    let paths = cache_paths(account, engine, unit_dir)?;
    if !(16..=65_536).contains(&memory_mb) {
        return Err(invalid("memory_mb", &memory_mb.to_string(), "must be in 16..=65536"));
    }
    let iso = isolation(
        &account.username,
        &UnitIsolationOptions {
            home: account.home.clone(),
            writable_paths: vec![paths.data_dir.clone()],
            read_only_paths: Vec::new(),
            protect_home_tmpfs: true,
            allow_execmem: false,
        },
    )?;

    let mut files = Vec::new();
    let exec_start = if engine == "memcached" {
        format!(
            "/usr/bin/memcached -m {memory_mb} -s {} -a 0660",
            paths.socket_path
        )
    } else {
        let bin = if engine == "valkey" {
            "/usr/bin/valkey-server"
        } else {
            "/usr/bin/redis-server"
        };
        let conf = format!(
            "# Managed by xPanel — isolated {engine} for {}\n\
port 0\n\
unixsocket {}\n\
unixsocketperm 660\n\
maxmemory {}mb\n\
maxmemory-policy allkeys-lru\n\
dir {}\n",
            account.username, paths.socket_path, memory_mb, paths.data_dir
        );
        files.push(RenderedFile {
            path: paths.conf_path.clone(),
            content: conf,
            mode: 0o640,
        });
        format!("{bin} {}", paths.conf_path)
    };

    let unit = format!(
        "# Managed by xPanel — per-account {engine} daemon for {}\n\
[Unit]\n\
Description=xPanel {engine} instance for {}\n\
After=network-online.target\n\n\
[Service]\n\
Type=simple\n\
ExecStart={exec_start}\n\
Restart=on-failure\n\
RestartSec=3\n\
{}\n\n\
[Install]\n\
WantedBy=multi-user.target\n",
        account.username,
        account.username,
        iso.join("\n")
    );
    files.push(RenderedFile {
        path: paths.unit_path,
        content: unit,
        mode: 0o644,
    });
    Ok(files)
}

pub fn render_account_redis_instance(
    account: &Account,
    memory_mb: u32,
) -> Result<Vec<RenderedFile>> {
    render_cache_unit(account, "redis", memory_mb, None)
}

pub fn render_account_memcached_unit(
    account: &Account,
    memory_mb: u32,
) -> Result<Vec<RenderedFile>> {
    render_cache_unit(account, "memcached", memory_mb, None)
}

pub fn render_container_unit(
    account: &Account,
    container_id: &str,
    image: &str,
    unit_dir: Option<&str>,
) -> Result<RenderedFile> {
    assert_account(account)?;
    let id = assert_id(container_id, "container_id")?;
    assert_line("image", image, 256)?;
    let dir = assert_abs_path("unit_dir", unit_dir.unwrap_or(UNIT_DIR))?;
    let slice = account_slice_name(&account.username)?;
    let unit_name = format!("xpanel-ctr-{}-{id}.service", account.username);
    let q_img = sh_quote(image, "container image")?;
    let content = format!(
        "# Managed by xPanel — isolated container unit for {}\n\
[Unit]\n\
Description=xPanel container {id} for {}\n\
After=network-online.target\n\n\
[Service]\n\
Type=simple\n\
User={}\n\
Group={}\n\
Slice={slice}\n\
ExecStart=/usr/bin/podman run --rm --name xpanel-{}-{id} --cgroups=no-conmon {q_img}\n\
ExecStop=/usr/bin/podman stop -t 10 xpanel-{}-{id}\n\
Restart=on-failure\n\
RestartSec=5\n\n\
[Install]\n\
WantedBy=multi-user.target\n",
        account.username,
        account.username,
        account.username,
        account.username,
        account.username,
        account.username
    );
    Ok(RenderedFile {
        path: format!("{dir}/{unit_name}"),
        content,
        mode: 0o644,
    })
}

pub fn render_login_slice_dropin(account: &Account) -> Result<RenderedFile> {
    assert_account(account)?;
    let slice = account_slice_name(&account.username)?;
    let uid = assert_account_id("uid", account.uid)?;
    let content = format!(
        "# Managed by xPanel — bind SSH/login sessions into account cgroup slice\n\
[Slice]\n\
Slice={slice}\n"
    );
    Ok(RenderedFile {
        path: format!("{UNIT_DIR}/user-{uid}.slice.d/50-xpanel-account.conf"),
        content,
        mode: 0o644,
    })
}

// =================================================================================================
// Cron systemd timer/service units (packages/render/src/system/cron.ts)
// =================================================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CronSchedule {
    pub minute: String,
    pub hour: String,
    pub dom: String,
    pub month: String,
    pub dow: String,
}

pub fn parse_cron_schedule(expr: &str) -> Result<CronSchedule> {
    let trimmed = expr.trim();
    match trimmed {
        "@hourly" => {
            return Ok(CronSchedule {
                minute: "0".into(),
                hour: "*".into(),
                dom: "*".into(),
                month: "*".into(),
                dow: "*".into(),
            })
        }
        "@daily" | "@midnight" => {
            return Ok(CronSchedule {
                minute: "0".into(),
                hour: "0".into(),
                dom: "*".into(),
                month: "*".into(),
                dow: "*".into(),
            })
        }
        "@weekly" => {
            return Ok(CronSchedule {
                minute: "0".into(),
                hour: "0".into(),
                dom: "*".into(),
                month: "*".into(),
                dow: "0".into(),
            })
        }
        "@monthly" => {
            return Ok(CronSchedule {
                minute: "0".into(),
                hour: "0".into(),
                dom: "1".into(),
                month: "*".into(),
                dow: "*".into(),
            })
        }
        "@yearly" | "@annually" => {
            return Ok(CronSchedule {
                minute: "0".into(),
                hour: "0".into(),
                dom: "1".into(),
                month: "1".into(),
                dow: "*".into(),
            })
        }
        _ => {}
    }
    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    if parts.len() != 5 {
        return Err(invalid(
            "cron schedule",
            expr,
            "expected 5-field cron expression or @macro",
        ));
    }
    for f in &parts {
        if f.is_empty()
            || !f
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'*' | b'/' | b'-' | b','))
        {
            return Err(invalid("cron field", f, "invalid cron field characters"));
        }
    }
    Ok(CronSchedule {
        minute: parts[0].to_string(),
        hour: parts[1].to_string(),
        dom: parts[2].to_string(),
        month: parts[3].to_string(),
        dow: parts[4].to_string(),
    })
}

fn cron_field_to_calendar(f: &str) -> String {
    if f == "*" {
        return "*".to_string();
    }
    if let Some(step) = f.strip_prefix("*/") {
        return format!("0/{step}");
    }
    f.to_string()
}

fn cron_dow_to_calendar(dow: &str) -> Result<Option<String>> {
    if dow == "*" {
        return Ok(None);
    }
    let map_day = |t: &str| -> Result<&'static str> {
        match t {
            "0" | "7" => Ok("Sun"),
            "1" => Ok("Mon"),
            "2" => Ok("Tue"),
            "3" => Ok("Wed"),
            "4" => Ok("Thu"),
            "5" => Ok("Fri"),
            "6" => Ok("Sat"),
            _ => Err(invalid("cron day-of-week", t, "expected 0..=7")),
        }
    };
    let mut parts = Vec::new();
    for item in dow.split(',') {
        if let Some((a, b)) = item.split_once('-') {
            parts.push(format!("{}..{}", map_day(a)?, map_day(b)?));
        } else {
            parts.push(map_day(item)?.to_string());
        }
    }
    Ok(Some(parts.join(",")))
}

pub fn cron_to_on_calendar(expr: &str) -> Result<String> {
    let s = parse_cron_schedule(expr)?;
    let month = cron_field_to_calendar(&s.month);
    let dom = cron_field_to_calendar(&s.dom);
    let hour = cron_field_to_calendar(&s.hour);
    let minute = cron_field_to_calendar(&s.minute);
    let prefix = match cron_dow_to_calendar(&s.dow)? {
        Some(dow) => format!("{dow} "),
        None => String::new(),
    };
    Ok(format!("{prefix}*-{month}-{dom} {hour}:{minute}:00"))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CronUnitNames {
    pub service: String,
    pub timer: String,
}

pub fn cron_unit_names(username: &str, job_id: &str) -> Result<CronUnitNames> {
    let u = validate_username(username)?;
    let id = assert_id(job_id, "cron job id")?;
    Ok(CronUnitNames {
        service: format!("xpanel-cron-{u}-{id}.service"),
        timer: format!("xpanel-cron-{u}-{id}.timer"),
    })
}

pub fn render_cron_notify_template(unit_dir: Option<&str>) -> Result<RenderedFile> {
    let dir = assert_abs_path("unit_dir", unit_dir.unwrap_or(UNIT_DIR))?;
    let content = "# Managed by xPanel — cron failure notification template\n\
[Unit]\n\
Description=xPanel cron failure mailer for %i\n\n\
[Service]\n\
Type=oneshot\n\
ExecStart=/usr/local/libexec/xpanel/cron-notify.sh %i\n"
        .to_string();
    Ok(RenderedFile {
        path: format!("{dir}/xpanel-cron-notify@.service"),
        content,
        mode: 0o644,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CronJobInput {
    pub id: String,
    pub schedule: String,
    pub command: String,
    #[serde(default = "default_cron_enabled")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

fn default_cron_enabled() -> bool {
    true
}

pub fn render_cron_units(
    account: &Account,
    job: &CronJobInput,
    unit_dir: Option<&str>,
) -> Result<Vec<RenderedFile>> {
    assert_account(account)?;
    let names = cron_unit_names(&account.username, &job.id)?;
    let cal = cron_to_on_calendar(&job.schedule)?;
    assert_line("cron command", &job.command, 4096)?;
    let dir = assert_abs_path("unit_dir", unit_dir.unwrap_or(UNIT_DIR))?;
    let iso = isolation(
        &account.username,
        &UnitIsolationOptions {
            home: account.home.clone(),
            writable_paths: vec![account.home.clone()],
            read_only_paths: Vec::new(),
            protect_home_tmpfs: false,
            allow_execmem: true,
        },
    )?;
    let q_cmd = sh_quote(&job.command, "cron command")?;
    let service = format!(
        "# Managed by xPanel — isolated cron service for {}\n\
[Unit]\n\
Description=xPanel cron {} ({})\n\
OnFailure=xpanel-cron-notify@%N.service\n\n\
[Service]\n\
Type=oneshot\n\
WorkingDirectory={}\n\
ExecStart=/bin/sh -lc {q_cmd}\n\
{}\n",
        account.username,
        job.id,
        account.username,
        account.home,
        iso.join("\n")
    );
    let timer = format!(
        "# Managed by xPanel — cron timer for {}\n\
[Unit]\n\
Description=xPanel cron timer {} ({})\n\n\
[Timer]\n\
OnCalendar={cal}\n\
Persistent=true\n\
AccuracySec=1s\n\n\
[Install]\n\
WantedBy=timers.target\n",
        account.username, job.id, account.username
    );
    Ok(vec![
        RenderedFile {
            path: format!("{dir}/{}", names.service),
            content: service,
            mode: 0o644,
        },
        RenderedFile {
            path: format!("{dir}/{}", names.timer),
            content: timer,
            mode: 0o644,
        },
    ])
}

// =================================================================================================
// WebDisk & CalDAV (packages/render/src/system/dav.ts)
// =================================================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DavPaths {
    pub unit_name: String,
    pub unit_path: String,
    pub socket_path: String,
    pub nginx_conf_path: String,
}

pub fn web_disk_instance(username: &str, domain: &str) -> Result<String> {
    let u = validate_username(username)?;
    let d = normalize_hostname(domain, "webdisk domain")?;
    let mut h = hex_lower(&sha256(format!("{u}:{d}").as_bytes()));
    h.truncate(8);
    Ok(format!("{u}-{h}"))
}

pub fn web_disk_paths(
    account: &Account,
    domain: &str,
    unit_dir: Option<&str>,
) -> Result<DavPaths> {
    assert_account(account)?;
    let inst = web_disk_instance(&account.username, domain)?;
    let dir = assert_abs_path("unit_dir", unit_dir.unwrap_or(UNIT_DIR))?;
    let unit_name = format!("xpanel-webdisk-{inst}.service");
    Ok(DavPaths {
        unit_path: format!("{dir}/{unit_name}"),
        unit_name,
        socket_path: format!("/run/xpanel-dav/webdisk-{inst}.sock"),
        nginx_conf_path: format!("{DAV_NGINX_DIR}/webdisk-{inst}.conf"),
    })
}

pub fn render_web_disk_units(
    account: &Account,
    domain: &str,
    root_dir: &str,
    unit_dir: Option<&str>,
) -> Result<Vec<RenderedFile>> {
    let paths = web_disk_paths(account, domain, unit_dir)?;
    let root = validate_home(root_dir, Some(&account.username))?;
    let iso = isolation(
        &account.username,
        &UnitIsolationOptions {
            home: account.home.clone(),
            writable_paths: vec![root.clone()],
            read_only_paths: Vec::new(),
            protect_home_tmpfs: true,
            allow_execmem: false,
        },
    )?;
    let content = format!(
        "# Managed by xPanel — isolated WebDAV (WebDisk) server for {}\n\
[Unit]\n\
Description=xPanel WebDisk for {} ({domain})\n\
After=network-online.target\n\n\
[Service]\n\
Type=simple\n\
ExecStart=/usr/local/libexec/xpanel/dav-launcher.sh webdisk {} {}\n\
Restart=on-failure\n\
RestartSec=3\n\
{}\n\n\
[Install]\n\
WantedBy=multi-user.target\n",
        account.username,
        account.username,
        sh_quote(&root, "webdisk root")?,
        sh_quote(&paths.socket_path, "webdisk socket")?,
        iso.join("\n")
    );
    Ok(vec![RenderedFile {
        path: paths.unit_path,
        content,
        mode: 0o644,
    }])
}

pub fn cal_dav_paths(account: &Account, unit_dir: Option<&str>) -> Result<DavPaths> {
    assert_account(account)?;
    let dir = assert_abs_path("unit_dir", unit_dir.unwrap_or(UNIT_DIR))?;
    let unit_name = format!("xpanel-caldav-{}.service", account.username);
    Ok(DavPaths {
        unit_path: format!("{dir}/{unit_name}"),
        unit_name,
        socket_path: format!("/run/xpanel-dav/caldav-{}.sock", account.username),
        nginx_conf_path: format!("{DAV_NGINX_DIR}/caldav-{}.conf", account.username),
    })
}

pub fn render_cal_dav_units(
    account: &Account,
    unit_dir: Option<&str>,
) -> Result<Vec<RenderedFile>> {
    let paths = cal_dav_paths(account, unit_dir)?;
    let store = format!("{}/.xpanel-dav", account.home);
    let iso = isolation(
        &account.username,
        &UnitIsolationOptions {
            home: account.home.clone(),
            writable_paths: vec![store.clone()],
            read_only_paths: Vec::new(),
            protect_home_tmpfs: true,
            allow_execmem: false,
        },
    )?;
    let content = format!(
        "# Managed by xPanel — isolated CalDAV/CardDAV server for {}\n\
[Unit]\n\
Description=xPanel CalDAV/CardDAV for {}\n\
After=network-online.target\n\n\
[Service]\n\
Type=simple\n\
ExecStart=/usr/local/libexec/xpanel/dav-launcher.sh caldav {} {}\n\
Restart=on-failure\n\
RestartSec=3\n\
{}\n\n\
[Install]\n\
WantedBy=multi-user.target\n",
        account.username,
        account.username,
        sh_quote(&store, "caldav store")?,
        sh_quote(&paths.socket_path, "caldav socket")?,
        iso.join("\n")
    );
    Ok(vec![RenderedFile {
        path: paths.unit_path,
        content,
        mode: 0o644,
    }])
}

pub fn render_dav_launcher(path: Option<&str>) -> Result<RenderedFile> {
    let p = assert_abs_path(
        "dav_launcher_path",
        path.unwrap_or("/usr/local/libexec/xpanel/dav-launcher.sh"),
    )?;
    let content = "#!/bin/sh\n\
set -eu\n\
MODE=\"$1\"\n\
ROOT=\"$2\"\n\
SOCK=\"$3\"\n\
exec /usr/bin/rclone serve webdav \"$ROOT\" --addr \"unix://$SOCK\" --no-modtime\n"
        .to_string();
    Ok(RenderedFile {
        path: p.to_string(),
        content,
        mode: 0o755,
    })
}

pub fn render_dav_nginx(
    domain: &str,
    cert_id: &str,
    upstream_socket: &str,
) -> Result<RenderedFile> {
    let host = normalize_hostname(domain, "dav domain")?;
    let paths = cert_paths(cert_id)?;
    let sock = assert_abs_path("upstream_socket", upstream_socket)?;
    let content = format!(
        "# Managed by xPanel — WebDisk & CalDAV TLS edge on ports {}/{}\n\
server {{\n\
  listen 2078 ssl;\n\
  listen [::]:2078 ssl;\n\
  server_name {host};\n\
  ssl_certificate {};\n\
  ssl_certificate_key {};\n\
  location / {{\n\
    proxy_pass http://unix:{sock}:/;\n\
    proxy_set_header Host $host;\n\
  }}\n\
}}\n",
        DAV_PUBLIC_PORTS[0], DAV_PUBLIC_PORTS[1], paths.0, paths.1
    );
    Ok(RenderedFile {
        path: format!("{DAV_NGINX_DIR}/{host}.conf"),
        content,
        mode: 0o644,
    })
}

pub fn render_dav_nginx_default() -> RenderedFile {
    let content = format!(
        "# Managed by xPanel — reject unknown WebDisk/CalDAV hosts on ports {}/{}\n\
server {{\n\
  listen {} default_server ssl;\n\
  listen [::]:{} default_server ssl;\n\
  ssl_reject_handshake on;\n\
}}\n\
server {{\n\
  listen {} default_server;\n\
  listen [::]:{} default_server;\n\
  return 444;\n\
}}\n",
        DAV_PUBLIC_PORTS[0],
        DAV_PUBLIC_PORTS[1],
        DAV_PUBLIC_PORTS[0],
        DAV_PUBLIC_PORTS[0],
        DAV_PUBLIC_PORTS[1],
        DAV_PUBLIC_PORTS[1]
    );
    RenderedFile {
        path: format!("{DAV_NGINX_DIR}/00-default.conf"),
        content,
        mode: 0o644,
    }
}

// =================================================================================================
// Account provisioning/termination, FTP, SSHD, nftables (system/{account,ftp,ssh,nftables}.ts)
// =================================================================================================

pub fn account_provision_actions(account: &Account, os_family: OsFamily) -> Result<Vec<HostAction>> {
    assert_account(account)?;
    let shell_bin = match account.shell {
        ShellAccess::None => match os_family {
            OsFamily::Debian => "/usr/sbin/nologin",
            OsFamily::Rhel => "/sbin/nologin",
        },
        ShellAccess::Jailed => "/bin/bash",
    };
    let pub_html = format!("{}/public_html", account.home);
    let logs = format!("{}/logs", account.home);
    let tmp = format!("{}/tmp", account.home);
    Ok(vec![
        HostAction::EnsureGroup {
            name: account.username.clone(),
            gid: account.gid,
        },
        HostAction::EnsureUser {
            name: account.username.clone(),
            uid: account.uid,
            gid: account.gid,
            home: account.home.clone(),
            shell: shell_bin.to_string(),
        },
        HostAction::EnsureDir {
            path: account.home.clone(),
            mode: 0o711,
            owner: account.username.clone(),
            group: account.username.clone(),
        },
        HostAction::EnsureDir {
            path: pub_html,
            mode: 0o750,
            owner: account.username.clone(),
            group: account.username.clone(),
        },
        HostAction::EnsureDir {
            path: logs,
            mode: 0o750,
            owner: account.username.clone(),
            group: account.username.clone(),
        },
        HostAction::EnsureDir {
            path: tmp,
            mode: 0o700,
            owner: account.username.clone(),
            group: account.username.clone(),
        },
    ])
}

pub fn account_terminate_actions(account: &Account) -> Result<Vec<HostAction>> {
    assert_account(account)?;
    let slice = account_slice_name(&account.username)?;
    Ok(vec![
        HostAction::Systemd {
            verb: SystemdVerb::Stop,
            unit: slice,
        },
        HostAction::DeleteUser {
            name: account.username.clone(),
        },
        HostAction::Exec {
            argv: vec!["groupdel".to_string(), account.username.clone()],
            run_as_user: None,
            creates: None,
        },
    ])
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FtpAccountInput {
    pub login: String,
    pub password_hash: String,
    pub account: AccountRef,
    pub directory: String,
    #[serde(default)]
    pub suspended: bool,
}

pub fn render_ftp_passwd(entries: &[FtpAccountInput]) -> Result<RenderedFile> {
    let mut lines = Vec::new();
    let mut seen = BTreeSet::new();
    for e in entries {
        assert_account_ref(&e.account)?;
        assert_line("ftp login", &e.login, 64)?;
        if e.login.contains(':') {
            return Err(invalid("ftp login", &e.login, "cannot contain ':'"));
        }
        if !seen.insert(e.login.clone()) {
            return Err(invalid("ftp login", &e.login, "duplicate FTP login"));
        }
        if e.password_hash.contains(':') || e.password_hash.contains('\n') {
            return Err(invalid(
                "ftp password_hash",
                "[redacted]",
                "cannot contain ':' or newline",
            ));
        }
        let dir = validate_home(&e.directory, Some(&e.account.username))?;
        let hash = if e.suspended {
            "*".to_string()
        } else {
            e.password_hash.clone()
        };
        lines.push(format!(
            "{}:{hash}:{}:{}::{dir}::::::::::::",
            e.login, e.account.uid, e.account.gid
        ));
    }
    let content = if lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", lines.join("\n"))
    };
    Ok(RenderedFile {
        path: PURE_FTPD_PASSWD_PATH.to_string(),
        content,
        mode: 0o600,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshdHardeningOptions {
    pub port: u16,
    pub password_auth: bool,
    pub permit_root_login: String,
    #[serde(default)]
    pub allow_users: Vec<String>,
}

pub fn render_sshd_dropin(opts: &SshdHardeningOptions) -> Result<RenderedFile> {
    if opts.port == 0 {
        return Err(invalid("sshd port", "0", "port must be 1..=65535"));
    }
    if !matches!(
        opts.permit_root_login.as_str(),
        "no" | "prohibit-password" | "without-password" | "yes"
    ) {
        return Err(invalid(
            "PermitRootLogin",
            &opts.permit_root_login,
            "invalid SSH PermitRootLogin value",
        ));
    }
    let mut lines = vec![
        "# Managed by xPanel — SSH daemon hardening drop-in".to_string(),
        format!("Port {}", opts.port),
        format!("PermitRootLogin {}", opts.permit_root_login),
        format!(
            "PasswordAuthentication {}",
            if opts.password_auth { "yes" } else { "no" }
        ),
        "KbdInteractiveAuthentication no".to_string(),
        "PubkeyAuthentication yes".to_string(),
        "X11Forwarding no".to_string(),
        "MaxAuthTries 4".to_string(),
        "LoginGraceTime 30".to_string(),
    ];
    if !opts.allow_users.is_empty() {
        let mut users = Vec::new();
        for u in &opts.allow_users {
            assert_line("allow_users entry", u, 64)?;
            users.push(u.trim().to_string());
        }
        lines.push(format!("AllowUsers {}", users.join(" ")));
    }
    Ok(RenderedFile {
        path: SSHD_DROPIN_PATH.to_string(),
        content: format!("{}\n", lines.join("\n")),
        mode: 0o644,
    })
}

pub fn sshd_config_test() -> ConfigTest {
    ConfigTest {
        name: "sshd-test".to_string(),
        argv: vec!["sshd".to_string(), "-t".to_string()],
    }
}

pub fn sshd_apply_actions(service_name: Option<&str>) -> Vec<HostAction> {
    vec![HostAction::Systemd {
        verb: SystemdVerb::Reload,
        unit: service_name.unwrap_or("sshd").to_string(),
    }]
}

pub fn verify_sshd_effective(effective: &str, opts: &SshdHardeningOptions) -> Vec<String> {
    let mut issues = Vec::new();
    let lower = effective.to_ascii_lowercase();
    let want_port = format!("port {}", opts.port);
    if !lower.lines().any(|l| l.trim() == want_port) {
        issues.push(format!("effective config missing {want_port}"));
    }
    let want_pw = format!(
        "passwordauthentication {}",
        if opts.password_auth { "yes" } else { "no" }
    );
    if !lower.lines().any(|l| l.trim() == want_pw) {
        issues.push(format!("effective config missing {want_pw}"));
    }
    let want_root = format!(
        "permitrootlogin {}",
        opts.permit_root_login.to_ascii_lowercase()
    );
    if !lower.lines().any(|l| l.trim() == want_root) {
        issues.push(format!("effective config missing {want_root}"));
    }
    issues
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthFailureEvent {
    pub ip: String,
    pub service: String,
}

pub fn parse_auth_failures(log_text: &str) -> Vec<AuthFailureEvent> {
    static IP_RE: OnceLock<Regex> = OnceLock::new();
    let re = IP_RE.get_or_init(|| {
        Regex::new(r"(?:from|rhost=|client=)([0-9a-fA-F:.]+)").expect("valid ip regex")
    });
    let mut events = Vec::new();
    for line in log_text.lines() {
        let is_fail = line.contains("Failed password")
            || line.contains("Invalid user")
            || line.contains("authentication failure")
            || line.contains("auth failed");
        if !is_fail {
            continue;
        }
        if let Some(cap) = re.captures(line) {
            if let Some(m) = cap.get(1) {
                let raw = m.as_str();
                if let Some(parsed) = parse_ip(raw) {
                    let svc = if line.contains("sshd") {
                        "sshd"
                    } else if line.contains("dovecot") {
                        "dovecot"
                    } else if line.contains("postfix") {
                        "postfix"
                    } else {
                        "auth"
                    };
                    events.push(AuthFailureEvent {
                        ip: format_ip(parsed),
                        service: svc.to_string(),
                    });
                }
            }
        }
    }
    events
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BanDecision {
    pub ip: String,
    pub failures: usize,
    pub reason: String,
}

pub fn ban_decisions(
    events: &[AuthFailureEvent],
    threshold: usize,
    allowlist: &[String],
) -> Result<Vec<BanDecision>> {
    let mut allow = Vec::new();
    for raw in allowlist {
        allow.push(parse_cidr_strict(raw, "ban allowlist")?);
    }
    let mut counts = BTreeMap::<String, usize>::new();
    for ev in events {
        let Some(ip_val) = parse_ip(&ev.ip) else {
            continue;
        };
        if crate::validate::is_loopback(ip_val)
            || allow
                .iter()
                .any(|c| crate::validate::cidr_contains(*c, ip_val))
        {
            continue;
        }
        *counts.entry(format_ip(ip_val)).or_insert(0) += 1;
    }
    let limit = threshold.max(1);
    let mut out = Vec::new();
    for (ip, n) in counts {
        if n >= limit {
            out.push(BanDecision {
                ip,
                failures: n,
                reason: format!("exceeded {limit} authentication failures"),
            });
        }
    }
    Ok(out)
}

pub fn render_nftables(
    rules: &[FirewallRule],
    banned_ips: &[String],
    ssh_port: u16,
) -> Result<RenderedFile> {
    let mut v4_bans = BTreeSet::new();
    let mut v6_bans = BTreeSet::new();
    for raw in banned_ips {
        if let Ok(v4) = canonical_ipv4(raw, "banned IPv4") {
            v4_bans.insert(v4);
        } else if let Ok(v6) = canonical_ipv6(raw, "banned IPv6") {
            v6_bans.insert(v6);
        } else {
            return Err(invalid("banned IP", raw, "invalid IPv4/IPv6 address"));
        }
    }

    let mut input_lines = vec![
        "    iif lo accept".to_string(),
        "    ct state established,related accept".to_string(),
        "    ct state invalid drop".to_string(),
        "    ip saddr @xpanel_banned_v4 drop".to_string(),
        "    ip6 saddr @xpanel_banned_v6 drop".to_string(),
        format!("    tcp dport {ssh_port} accept"),
    ];
    let mut prerouting_lines = Vec::new();

    for rule in rules {
        if !rule.enabled {
            continue;
        }
        let verdict = rule.action.as_str();
        let comment = if rule.comment.trim().is_empty() {
            String::new()
        } else {
            assert_line("firewall rule comment", &rule.comment, 128)?;
            format!(" comment \"{}\"", rule.comment.replace('"', "'"))
        };

        match rule.kind {
            FirewallRuleKind::Port => {
                let port_raw = rule
                    .port
                    .as_deref()
                    .ok_or_else(|| validation_err("port rule requires port"))?;
                let (lo, hi) = parse_port_spec(port_raw)
                    .ok_or_else(|| invalid("firewall port", port_raw, "invalid port or range"))?;
                let port_expr = if lo == hi {
                    lo.to_string()
                } else {
                    format!("{lo}-{hi}")
                };
                let src_clause = if let Some(s) = &rule.source {
                    let cidr = parse_cidr_strict(s, "rule source")?;
                    let fam = match cidr.version {
                        crate::validate::IpVersion::V4 => "ip",
                        crate::validate::IpVersion::V6 => "ip6",
                    };
                    format!("{fam} saddr {} ", format_cidr(cidr))
                } else {
                    String::new()
                };
                match rule.protocol.unwrap_or(FirewallProtocol::Tcp) {
                    FirewallProtocol::Tcp => {
                        input_lines.push(format!("    {src_clause}tcp dport {port_expr} {verdict}{comment}"));
                    }
                    FirewallProtocol::Udp => {
                        input_lines.push(format!("    {src_clause}udp dport {port_expr} {verdict}{comment}"));
                    }
                    FirewallProtocol::Both => {
                        input_lines.push(format!("    {src_clause}tcp dport {port_expr} {verdict}{comment}"));
                        input_lines.push(format!("    {src_clause}udp dport {port_expr} {verdict}{comment}"));
                    }
                }
            }
            FirewallRuleKind::Ip => {
                let src = rule
                    .source
                    .as_deref()
                    .ok_or_else(|| validation_err("ip rule requires source"))?;
                let cidr = parse_cidr_strict(src, "ip rule source")?;
                let fam = match cidr.version {
                    crate::validate::IpVersion::V4 => "ip",
                    crate::validate::IpVersion::V6 => "ip6",
                };
                input_lines.push(format!("    {fam} saddr {} {verdict}{comment}", format_cidr(cidr)));
            }
            FirewallRuleKind::Icmp => {
                input_lines.push(format!("    ip protocol icmp {verdict}{comment}"));
                input_lines.push(format!("    ip6 nexthdr ipv6-icmp {verdict}{comment}"));
            }
            FirewallRuleKind::Forward => {
                let port_raw = rule
                    .port
                    .as_deref()
                    .ok_or_else(|| validation_err("forward rule requires port"))?;
                let (lo, hi) = parse_port_spec(port_raw)
                    .ok_or_else(|| invalid("forward port", port_raw, "invalid port"))?;
                if lo != hi {
                    return Err(invalid("forward port", port_raw, "single port required"));
                }
                let target_raw = rule
                    .forward_to
                    .as_deref()
                    .ok_or_else(|| validation_err("forward rule requires forwardTo"))?;
                let (ip_val, dst_port) = parse_forward_target(target_raw)
                    .ok_or_else(|| invalid("forwardTo", target_raw, "expected ip:port"))?;
                let proto = match rule.protocol.unwrap_or(FirewallProtocol::Tcp) {
                    FirewallProtocol::Udp => "udp",
                    _ => "tcp",
                };
                prerouting_lines.push(format!(
                    "    {proto} dport {lo} dnat to {}:{dst_port}{comment}",
                    format_ip(ip_val)
                ));
            }
            FirewallRuleKind::PrefixList => {}
        }
    }

    let v4_elems = if v4_bans.is_empty() {
        String::new()
    } else {
        format!(
            "    elements = {{ {} }}\n",
            v4_bans.into_iter().collect::<Vec<_>>().join(", ")
        )
    };
    let v6_elems = if v6_bans.is_empty() {
        String::new()
    } else {
        format!(
            "    elements = {{ {} }}\n",
            v6_bans.into_iter().collect::<Vec<_>>().join(", ")
        )
    };
    let nat_block = if prerouting_lines.is_empty() {
        String::new()
    } else {
        format!(
            "\n  chain prerouting {{\n    type nat hook prerouting priority dstnat; policy accept;\n{}\n  }}\n",
            prerouting_lines.join("\n")
        )
    };

    let content = format!(
        "# Managed by xPanel — nftables firewall policy\n\
table inet xpanel {{\n\
  set xpanel_banned_v4 {{\n\
    type ipv4_addr\n\
    flags interval\n\
{v4_elems}  }}\n\
  set xpanel_banned_v6 {{\n\
    type ipv6_addr\n\
    flags interval\n\
{v6_elems}  }}\n\
  chain input {{\n\
    type filter hook input priority filter; policy drop;\n\
{}\n\
  }}{nat_block}\n\
}}\n",
        input_lines.join("\n")
    );
    Ok(RenderedFile {
        path: NFTABLES_CONF_PATH.to_string(),
        content,
        mode: 0o600,
    })
}

pub fn nft_config_test(path: Option<&str>) -> ConfigTest {
    ConfigTest {
        name: "nft-check".to_string(),
        argv: vec![
            "nft".to_string(),
            "-c".to_string(),
            "-f".to_string(),
            path.unwrap_or(NFTABLES_CONF_PATH).to_string(),
        ],
    }
}

pub fn nft_apply_actions(path: Option<&str>) -> Vec<HostAction> {
    vec![HostAction::Exec {
        argv: vec![
            "nft".to_string(),
            "-f".to_string(),
            path.unwrap_or(NFTABLES_CONF_PATH).to_string(),
        ],
        run_as_user: None,
        creates: None,
    }]
}

pub fn render_container_guard(bridge_iface: &str) -> Result<RenderedFile> {
    if bridge_iface.is_empty()
        || bridge_iface.len() > 15
        || bridge_iface == "."
        || bridge_iface == ".."
        || !bridge_iface
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(invalid(
            "bridge_iface",
            bridge_iface,
            "must match Linux IFNAMSIZ safe syntax ^[a-zA-Z0-9._-]{1,15}$",
        ));
    }
    let content = format!(
        "# Managed by xPanel — isolate container bridge traffic\n\
table inet xpanel_container_guard {{\n\
  chain forward {{\n\
    type filter hook forward priority filter; policy accept;\n\
    iifname \"{bridge_iface}\" oifname \"{bridge_iface}\" drop\n\
  }}\n\
}}\n"
    );
    Ok(RenderedFile {
        path: CONTAINER_GUARD_PATH.to_string(),
        content,
        mode: 0o644,
    })
}

pub fn render_forwarding_sysctl(enabled: bool) -> RenderedFile {
    let v = if enabled { "1" } else { "0" };
    RenderedFile {
        path: FORWARDING_SYSCTL_PATH.to_string(),
        content: format!(
            "# Managed by xPanel — IPv4/IPv6 forwarding\n\
net.ipv4.ip_forward = {v}\n\
net.ipv6.conf.all.forwarding = {v}\n"
        ),
        mode: 0o644,
    }
}

// =================================================================================================
// Host & extended utility renderers (extended/index.ts)
// =================================================================================================

pub fn render_hostname_change(hostname: &str) -> Result<Vec<HostAction>> {
    let h = normalize_hostname(hostname, "hostname")?;
    Ok(vec![HostAction::Exec {
        argv: vec!["hostnamectl".to_string(), "set-hostname".to_string(), h],
        run_as_user: None,
        creates: None,
    }])
}

pub fn render_quota_init_actions(mount_point: &str) -> Result<Vec<HostAction>> {
    let mnt = assert_abs_path("mount_point", mount_point)?;
    Ok(vec![
        HostAction::Exec {
            argv: vec!["quotacheck".to_string(), "-cugm".to_string(), mnt.to_string()],
            run_as_user: None,
            creates: None,
        },
        HostAction::Exec {
            argv: vec!["quotaon".to_string(), mnt.to_string()],
            run_as_user: None,
            creates: None,
        },
    ])
}

pub fn render_logrotate_config(
    name: &str,
    log_glob: &str,
    rotate_days: u16,
) -> Result<RenderedFile> {
    let id = assert_id(name, "logrotate name")?;
    let glob = assert_abs_path("log_glob", log_glob)?;
    let days = rotate_days.clamp(1, 3650);
    let content = format!(
        "# Managed by xPanel — logrotate policy {id}\n\
{glob} {{\n\
  daily\n\
  missingok\n\
  rotate {days}\n\
  compress\n\
  delaycompress\n\
  notifempty\n\
  sharedscripts\n\
}}\n"
    );
    Ok(RenderedFile {
        path: format!("/etc/logrotate.d/xpanel-{id}"),
        content,
        mode: 0o644,
    })
}

pub fn render_git_post_receive_hook(
    account: &Account,
    repo_name: &str,
    deploy_dir: &str,
    branch: Option<&str>,
) -> Result<RenderedFile> {
    assert_account(account)?;
    let repo = assert_id(repo_name, "repo_name")?;
    let dst = validate_home(deploy_dir, Some(&account.username))?;
    let br = branch.unwrap_or("main");
    assert_line("git branch", br, 64)?;
    let q_dst = sh_quote(&dst, "deploy_dir")?;
    let q_br = sh_quote(br, "branch")?;
    let content = format!(
        "#!/bin/sh\n\
# Managed by xPanel — Git post-receive deploy hook for {}\n\
set -eu\n\
TARGET_DIR={q_dst}\n\
TARGET_BRANCH={q_br}\n\
while read -r oldrev newrev refname; do\n\
  if [ \"$refname\" = \"refs/heads/$TARGET_BRANCH\" ]; then\n\
    git --work-tree=\"$TARGET_DIR\" checkout -f \"$TARGET_BRANCH\"\n\
  fi\n\
done\n",
        account.username
    );
    Ok(RenderedFile {
        path: format!("{}/repos/{repo}.git/hooks/post-receive", account.home),
        content,
        mode: 0o750,
    })
}

pub fn render_directory_privacy_files(
    account: &Account,
    protected_dir: &str,
    realm: &str,
    htpasswd_lines: &[String],
) -> Result<Vec<RenderedFile>> {
    assert_account(account)?;
    let dir = validate_home(protected_dir, Some(&account.username))?;
    assert_str_max("realm", realm, 128)?;
    assert_no_control("realm", realm, 128)?;
    let htpasswd_path = format!("{}/.htpasswds/{}.passwd", account.home, hex_lower(&sha256(dir.as_bytes())));
    let mut clean_lines = Vec::with_capacity(htpasswd_lines.len());
    for l in htpasswd_lines {
        assert_line("htpasswd line", l, 256)?;
        clean_lines.push(l.to_string());
    }
    let htaccess = format!(
        "# BEGIN xPanel Directory Privacy\n\
AuthType Basic\n\
AuthName \"{}\"\n\
AuthUserFile \"{}\"\n\
Require valid-user\n\
# END xPanel Directory Privacy\n",
        realm.replace('"', "'"),
        htpasswd_path
    );
    Ok(vec![
        RenderedFile {
            path: htpasswd_path,
            content: if clean_lines.is_empty() {
                String::new()
            } else {
                format!("{}\n", clean_lines.join("\n"))
            },
            mode: 0o640,
        },
        RenderedFile {
            path: format!("{dir}/.htaccess"),
            content: htaccess,
            mode: 0o644,
        },
    ])
}

pub fn render_hotlink_protection_directives(
    allowed_domains: &[String],
    extensions: &[String],
    allow_direct: bool,
) -> Result<String> {
    if extensions.is_empty() {
        return Err(validation_err("hotlink protection requires at least one extension"));
    }
    let mut clean_exts = Vec::with_capacity(extensions.len());
    for ext in extensions {
        let e = ext.trim().trim_start_matches('.').to_ascii_lowercase();
        if e.is_empty() || !e.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err(invalid("extension", ext, "expected alphanumeric extension"));
        }
        clean_exts.push(e);
    }
    let mut lines = vec![
        "# BEGIN xPanel Hotlink Protection".to_string(),
        "RewriteEngine On".to_string(),
    ];
    if allow_direct {
        lines.push("RewriteCond %{HTTP_REFERER} !^$".to_string());
    }
    for d in allowed_domains {
        let host = normalize_hostname(d, "allowed_domain")?;
        lines.push(format!(
            "RewriteCond %{{HTTP_REFERER}} !^https?://(www\\.)?{} [NC]",
            host.replace('.', "\\.")
        ));
    }
    lines.push(format!(
        "RewriteRule \\.({})$ - [F,NC,L]",
        clean_exts.join("|")
    ));
    lines.push("# END xPanel Hotlink Protection".to_string());
    Ok(format!("{}\n", lines.join("\n")))
}
