//! Systemd unit & cgroup v2 slice renderers, per-account isolation, Cron systemd timers,
//! WebDisk/CalDAV units, Pure-FTPd passwd, SSHD hardening & fail2ban decisions, nftables firewall,
//! and account provisioning/termination/host-config actions.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;
use xpanel_core::{Account, Limit, OsFamily, ResourceLimits, Result, ShellAccess};

use crate::RenderedFile;
use crate::crypto::{hex_lower, sha256};
use crate::types::{
    AccountRef, ConfigTest, FirewallProtocol, FirewallRule, FirewallRuleKind, HostAction,
    SystemdVerb,
};
use crate::validate::{
    DAV_PUBLIC_PORTS, assert_abs_path, assert_account, assert_account_id, assert_account_ref,
    assert_id, assert_line, assert_no_control, assert_str_max, canonical_ipv4, canonical_ipv6,
    format_cidr, format_ip, invalid, normalize_hostname, parse_cidr_strict, parse_forward_target,
    parse_ip, parse_port_spec, sh_quote, to_systemd_io_device, validate_home, validate_username,
    validation_err,
};
use crate::web::{XP_FPM_LOG_DIR, XP_FPM_RUN_DIR, cert_paths};
use crate::web_backend::{fpm_conf_dir, fpm_unit_name};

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

pub fn slice_body_lines(limits: &ResourceLimits, io_device: Option<&str>) -> Result<Vec<String>> {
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

pub fn slice_properties(limits: &ResourceLimits, io_device: Option<&str>) -> Result<Vec<String>> {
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

pub fn isolation(username: &str, opts: &UnitIsolationOptions) -> Result<Vec<String>> {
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

pub fn cache_paths(account: &Account, engine: &str, unit_dir: Option<&str>) -> Result<CachePaths> {
    assert_account(account)?;
    if !matches!(engine, "redis" | "valkey" | "memcached") {
        return Err(invalid(
            "cache engine",
            engine,
            "must be redis, valkey, or memcached",
        ));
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
        return Err(invalid(
            "memory_mb",
            &memory_mb.to_string(),
            "must be in 16..=65536",
        ));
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
            });
        }
        "@daily" | "@midnight" => {
            return Ok(CronSchedule {
                minute: "0".into(),
                hour: "0".into(),
                dom: "*".into(),
                month: "*".into(),
                dow: "*".into(),
            });
        }
        "@weekly" => {
            return Ok(CronSchedule {
                minute: "0".into(),
                hour: "0".into(),
                dom: "*".into(),
                month: "*".into(),
                dow: "0".into(),
            });
        }
        "@monthly" => {
            return Ok(CronSchedule {
                minute: "0".into(),
                hour: "0".into(),
                dom: "1".into(),
                month: "*".into(),
                dow: "*".into(),
            });
        }
        "@yearly" | "@annually" => {
            return Ok(CronSchedule {
                minute: "0".into(),
                hour: "0".into(),
                dom: "1".into(),
                month: "1".into(),
                dow: "*".into(),
            });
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

pub fn web_disk_paths(account: &Account, domain: &str, unit_dir: Option<&str>) -> Result<DavPaths> {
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

pub fn account_provision_actions(
    account: &Account,
    os_family: OsFamily,
) -> Result<Vec<HostAction>> {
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
            argv: vec!["/usr/sbin/groupdel".to_string(), account.username.clone()],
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
        argv: vec!["/usr/sbin/sshd".to_string(), "-t".to_string()],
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
        if let Some(cap) = re.captures(line)
            && let Some(m) = cap.get(1)
        {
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
                        input_lines.push(format!(
                            "    {src_clause}tcp dport {port_expr} {verdict}{comment}"
                        ));
                    }
                    FirewallProtocol::Udp => {
                        input_lines.push(format!(
                            "    {src_clause}udp dport {port_expr} {verdict}{comment}"
                        ));
                    }
                    FirewallProtocol::Both => {
                        input_lines.push(format!(
                            "    {src_clause}tcp dport {port_expr} {verdict}{comment}"
                        ));
                        input_lines.push(format!(
                            "    {src_clause}udp dport {port_expr} {verdict}{comment}"
                        ));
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
                input_lines.push(format!(
                    "    {fam} saddr {} {verdict}{comment}",
                    format_cidr(cidr)
                ));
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
            "/usr/sbin/nft".to_string(),
            "-c".to_string(),
            "-f".to_string(),
            path.unwrap_or(NFTABLES_CONF_PATH).to_string(),
        ],
    }
}

pub fn nft_apply_actions(path: Option<&str>) -> Vec<HostAction> {
    vec![HostAction::Exec {
        argv: vec![
            "/usr/sbin/nft".to_string(),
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
        argv: vec![
            "/usr/bin/hostnamectl".to_string(),
            "set-hostname".to_string(),
            h,
        ],
        run_as_user: None,
        creates: None,
    }])
}

pub fn render_quota_init_actions(mount_point: &str) -> Result<Vec<HostAction>> {
    let mnt = assert_abs_path("mount_point", mount_point)?;
    Ok(vec![
        HostAction::Exec {
            argv: vec![
                "/usr/sbin/quotacheck".to_string(),
                "-cugm".to_string(),
                mnt.to_string(),
            ],
            run_as_user: None,
            creates: None,
        },
        HostAction::Exec {
            argv: vec!["/usr/sbin/quotaon".to_string(), mnt.to_string()],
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
    let htpasswd_path = format!(
        "{}/.htpasswds/{}.passwd",
        account.home,
        hex_lower(&sha256(dir.as_bytes()))
    );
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
        return Err(validation_err(
            "hotlink protection requires at least one extension",
        ));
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

// =================================================================================================
// Scheduled host tasks, scripts, hooks & systemd units (packages/render/src/system/host-tools.ts)
// =================================================================================================

pub const HOST_TASK_DIR: &str = "/etc/xpanel/tasks";
pub const HOST_TASK_LOG_DIR: &str = "/var/log/xpanel-tasks";
pub const HOST_TASK_PROGRAM: &str = "/usr/local/sbin/xpanel-host-task";
pub const HOST_TASK_BACKUP_DIR: &str = "/var/lib/xpanel/task-backups";

const TIMER_WEEKDAYS: &[&str] = &["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

pub fn is_host_tool_id(id: &str) -> bool {
    id.len() == 12
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

fn assert_host_tool_id<'a>(id: &'a str, what: &str) -> Result<&'a str> {
    if is_host_tool_id(id) {
        Ok(id)
    } else {
        Err(invalid(what, id, "must be 12 lowercase letters or digits"))
    }
}

pub fn host_task_unit(id: &str) -> Result<String> {
    let clean = assert_host_tool_id(id, "host task id")?;
    Ok(format!("xpanel-task-{clean}.service"))
}

pub fn host_task_timer(id: &str) -> Result<String> {
    let clean = assert_host_tool_id(id, "host task id")?;
    Ok(format!("xpanel-task-{clean}.timer"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HostTaskType {
    Command,
    Script,
    SiteBackup,
    DatabaseBackup,
    DirectoryBackup,
    LogRotation,
    TimeSync,
    MemoryRelease,
    Url,
}

impl HostTaskType {
    pub const fn is_backup(self) -> bool {
        matches!(
            self,
            Self::SiteBackup | Self::DatabaseBackup | Self::DirectoryBackup
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HostTaskCycle {
    Manual,
    Seconds,
    Minutes,
    Hourly,
    Hours,
    Daily,
    Days,
    Weekly,
    Monthly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HostScriptLanguage {
    Bash,
    Python,
}

impl HostScriptLanguage {
    pub const fn interpreter(self) -> &'static str {
        match self {
            Self::Bash => "/bin/bash",
            Self::Python => "/usr/bin/python3",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HostScriptReturn {
    String,
    Integer,
    Float,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HostTriggerMatch {
    Include,
    Exclude,
    Equal,
    NotEqual,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostTask {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub task_type: HostTaskType,
    pub cycle: HostTaskCycle,
    pub every: u32,
    pub minute: u8,
    pub hour: u8,
    pub weekday: u8,
    pub day: u8,
    pub enabled: bool,
    pub chained: bool,
    pub alert: bool,
    #[serde(default)]
    pub remark: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub script_id: String,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub keep: u32,
    #[serde(default)]
    pub exclude: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostScript {
    pub id: String,
    pub name: String,
    pub language: HostScriptLanguage,
    pub returns: HostScriptReturn,
    #[serde(default)]
    pub args: String,
    #[serde(default)]
    pub remark: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostTrigger {
    pub id: String,
    pub name: String,
    pub task_id: String,
    #[serde(rename = "match")]
    pub match_kind: HostTriggerMatch,
    pub value: String,
    pub target_id: String,
    #[serde(default)]
    pub remark: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostHook {
    pub id: String,
    pub name: String,
    pub script_id: String,
    pub key_hash: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostScheduler {
    #[serde(default)]
    pub tasks: Vec<HostTask>,
    #[serde(default)]
    pub scripts: Vec<HostScript>,
    #[serde(default)]
    pub triggers: Vec<HostTrigger>,
    #[serde(default)]
    pub hooks: Vec<HostHook>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostTaskStep {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argv: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostTaskRetention {
    pub dir: String,
    pub keep: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostTaskTriggerSpec {
    pub id: String,
    pub name: String,
    #[serde(rename = "match")]
    pub match_kind: HostTriggerMatch,
    pub value: String,
    pub target: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostTaskSpec {
    pub id: String,
    pub name: String,
    pub steps: Vec<HostTaskStep>,
    pub stamped: bool,
    pub returns: HostScriptReturn,
    pub alert: bool,
    pub retention: Option<HostTaskRetention>,
    pub triggers: Vec<HostTaskTriggerSpec>,
    pub refuse: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostTasksRenderInput {
    pub program: String,
    pub family: OsFamily,
    pub domains: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostTasksRenderBundle {
    pub files: Vec<RenderedFile>,
    pub pre_actions: Vec<HostAction>,
    pub post_actions: Vec<HostAction>,
}

fn assert_host_command_argv(command: &str) -> Result<Vec<String>> {
    let lines: Vec<String> = command
        .split('\n')
        .map(|line| line.trim_end_matches('\r').trim().to_string())
        .filter(|line| !line.is_empty())
        .collect();
    if lines.is_empty() || lines.len() > 64 {
        return Err(validation_err(
            "task command must contain 1 to 64 lines (binary path followed by arguments)",
        ));
    }
    for line in &lines {
        assert_line("host task command line", line, 1024)?;
    }
    assert_abs_path("host task command binary", &lines[0])?;
    Ok(lines)
}

fn assert_task_directory_path(path: &str) -> Result<String> {
    let p = assert_abs_path("host task target directory", path)?;
    let first = p[1..].split('/').next().unwrap_or("");
    if matches!(first, "proc" | "sys" | "dev" | "run") {
        return Err(validation_err(
            "host task target directory must be outside /proc, /sys, /dev and /run",
        ));
    }
    Ok(p.to_string())
}

fn assert_task_http_url(url: &str) -> Result<String> {
    assert_line("host task url", url, 2000)?;
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(validation_err("an http or https URL is required"));
    }
    let after_scheme = url.split_once("://").map(|(_, rest)| rest).unwrap_or("");
    let authority = after_scheme.split('/').next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return Err(validation_err(
            "an http or https URL without credentials is required",
        ));
    }
    Ok(url.to_string())
}

pub fn host_task_schedule(task: &HostTask) -> Result<Vec<String>> {
    if task.minute > 59 {
        return Err(invalid(
            "minute",
            &task.minute.to_string(),
            "must be 0..=59",
        ));
    }
    if task.hour > 23 {
        return Err(invalid("hour", &task.hour.to_string(), "must be 0..=23"));
    }
    if task.weekday > 6 {
        return Err(invalid(
            "weekday",
            &task.weekday.to_string(),
            "must be 0..=6",
        ));
    }
    let clock = format!("{:02}:{:02}:00 UTC", task.hour, task.minute);
    Ok(match task.cycle {
        HostTaskCycle::Manual => Vec::new(),
        HostTaskCycle::Seconds => {
            if !(10..=3600).contains(&task.every) {
                return Err(invalid(
                    "every",
                    &task.every.to_string(),
                    "must be 10..=3600",
                ));
            }
            vec![
                format!("OnActiveSec={}s", task.every),
                format!("OnUnitActiveSec={}s", task.every),
            ]
        }
        HostTaskCycle::Minutes => {
            if !(1..=59).contains(&task.every) {
                return Err(invalid("every", &task.every.to_string(), "must be 1..=59"));
            }
            vec![format!("OnCalendar=*-*-* *:00/{}:00 UTC", task.every)]
        }
        HostTaskCycle::Hourly => {
            vec![format!("OnCalendar=*-*-* *:{:02}:00 UTC", task.minute)]
        }
        HostTaskCycle::Hours => {
            if !(1..=23).contains(&task.every) {
                return Err(invalid("every", &task.every.to_string(), "must be 1..=23"));
            }
            vec![format!(
                "OnCalendar=*-*-* 00/{}:{:02}:00 UTC",
                task.every, task.minute
            )]
        }
        HostTaskCycle::Daily => vec![format!("OnCalendar=*-*-* {clock}")],
        HostTaskCycle::Days => {
            if !(2..=30).contains(&task.every) {
                return Err(invalid("every", &task.every.to_string(), "must be 2..=30"));
            }
            vec![format!("OnCalendar=*-*-01/{} {clock}", task.every)]
        }
        HostTaskCycle::Weekly => vec![format!(
            "OnCalendar={} *-*-* {clock}",
            TIMER_WEEKDAYS[task.weekday as usize]
        )],
        HostTaskCycle::Monthly => {
            if !(1..=31).contains(&task.day) {
                return Err(invalid("day", &task.day.to_string(), "must be 1..=31"));
            }
            vec![format!("OnCalendar=*-*-{:02} {clock}", task.day)]
        }
    })
}

pub fn render_host_task_spec_file(spec: &HostTaskSpec) -> Result<RenderedFile> {
    let id = assert_host_tool_id(&spec.id, "host task id")?;
    let json = serde_json::to_string(spec)
        .map_err(|e| validation_err(format!("failed serializing host task spec: {e}")))?;
    Ok(RenderedFile {
        path: format!("{HOST_TASK_DIR}/{id}.json"),
        content: format!("{json}\n"),
        mode: 0o600,
    })
}

pub fn render_host_task_service(id: &str, unit_dir: Option<&str>) -> Result<RenderedFile> {
    let clean = assert_host_tool_id(id, "host task id")?;
    let dir = assert_abs_path("unit_dir", unit_dir.unwrap_or(UNIT_DIR))?;
    let unit = host_task_unit(clean)?;
    let content = format!(
        "# Managed by xPanel — host task {clean}\n\
[Unit]\n\
Description=xPanel host task {clean}\n\n\
[Service]\n\
Type=oneshot\n\
ExecStart={HOST_TASK_PROGRAM} {clean}\n\
StandardInput=null\n\
Nice=10\n\
CPUWeight=50\n\
IOSchedulingClass=best-effort\n\
IOSchedulingPriority=7\n\
TimeoutStartSec=6h\n"
    );
    Ok(RenderedFile {
        path: format!("{dir}/{unit}"),
        content,
        mode: 0o644,
    })
}

pub fn render_host_task_timer(task: &HostTask, unit_dir: Option<&str>) -> Result<RenderedFile> {
    let clean = assert_host_tool_id(&task.id, "host task id")?;
    if task.cycle == HostTaskCycle::Manual {
        return Err(validation_err("manual host task does not use a timer unit"));
    }
    let dir = assert_abs_path("unit_dir", unit_dir.unwrap_or(UNIT_DIR))?;
    let timer = host_task_timer(clean)?;
    let unit = host_task_unit(clean)?;
    let sched = host_task_schedule(task)?;
    let content = format!(
        "# Managed by xPanel — host task schedule {clean}\n\
[Unit]\n\
Description=xPanel host task schedule {clean}\n\n\
[Timer]\n\
{}\n\
AccuracySec=1s\n\
Persistent=false\n\
Unit={unit}\n\n\
[Install]\n\
WantedBy=timers.target\n",
        sched.join("\n")
    );
    Ok(RenderedFile {
        path: format!("{dir}/{timer}"),
        content,
        mode: 0o644,
    })
}

fn task_tar_steps(task: &HostTask, directory: &str, backup_dir: &str) -> Result<Vec<HostTaskStep>> {
    let mut argv = vec![
        "/usr/bin/tar".to_string(),
        "--create".to_string(),
        "--zstd".to_string(),
        format!("--file={backup_dir}/{{stamp}}.tar.zst"),
    ];
    for line in task.exclude.split('\n').filter(|l| !l.trim().is_empty()) {
        assert_line("host task exclude", line, 256)?;
        argv.push(format!("--exclude={line}"));
    }
    argv.push(format!("--directory={directory}"));
    argv.push("--".to_string());
    argv.push(".".to_string());
    Ok(vec![HostTaskStep {
        argv: Some(argv),
        url: None,
    }])
}

fn build_task_steps(
    task: &HostTask,
    input: &HostTasksRenderInput,
    script_argvs: &BTreeMap<String, Vec<String>>,
) -> Result<(Vec<HostTaskStep>, Option<String>)> {
    let backup_dir = format!("{HOST_TASK_BACKUP_DIR}/{}", task.id);
    match task.task_type {
        HostTaskType::Command => Ok((
            vec![HostTaskStep {
                argv: Some(assert_host_command_argv(&task.command)?),
                url: None,
            }],
            None,
        )),
        HostTaskType::Script => {
            let argv = script_argvs.get(&task.script_id).ok_or_else(|| {
                validation_err(format!("referenced script {} not found", task.script_id))
            })?;
            Ok((
                vec![HostTaskStep {
                    argv: Some(argv.clone()),
                    url: None,
                }],
                None,
            ))
        }
        HostTaskType::Url => Ok((
            vec![HostTaskStep {
                argv: None,
                url: Some(assert_task_http_url(&task.target)?),
            }],
            None,
        )),
        HostTaskType::LogRotation => Ok((
            vec![HostTaskStep {
                argv: Some(vec![
                    "/usr/sbin/logrotate".to_string(),
                    "--force".to_string(),
                    "/etc/logrotate.d/xpanel".to_string(),
                ]),
                url: None,
            }],
            None,
        )),
        HostTaskType::MemoryRelease => Ok((
            vec![
                HostTaskStep {
                    argv: Some(vec!["/usr/bin/sync".to_string()]),
                    url: None,
                },
                HostTaskStep {
                    argv: Some(vec![
                        "/usr/sbin/sysctl".to_string(),
                        "-w".to_string(),
                        "vm.drop_caches=3".to_string(),
                    ]),
                    url: None,
                },
            ],
            None,
        )),
        HostTaskType::TimeSync => {
            let argv = if input.family == OsFamily::Rhel {
                vec!["/usr/bin/chronyc".to_string(), "makestep".to_string()]
            } else {
                vec![
                    "/usr/bin/systemctl".to_string(),
                    "restart".to_string(),
                    "systemd-timesyncd.service".to_string(),
                ]
            };
            Ok((
                vec![HostTaskStep {
                    argv: Some(argv),
                    url: None,
                }],
                None,
            ))
        }
        HostTaskType::DirectoryBackup => {
            let dir = assert_task_directory_path(&task.target)?;
            Ok((task_tar_steps(task, &dir, &backup_dir)?, None))
        }
        HostTaskType::SiteBackup => match input.domains.get(&task.target) {
            Some(root) => {
                let clean_root = assert_abs_path("site doc root", root)?;
                Ok((task_tar_steps(task, clean_root, &backup_dir)?, None))
            }
            None => Ok((Vec::new(), Some("site_not_found".to_string()))),
        },
        HostTaskType::DatabaseBackup => {
            if task.target.is_empty()
                || task.target.len() > 64
                || !task
                    .target
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'-'))
            {
                return Err(validation_err("a database name is required"));
            }
            Ok((
                vec![
                    HostTaskStep {
                        argv: Some(vec![
                            "/usr/bin/mariadb-dump".to_string(),
                            "--single-transaction".to_string(),
                            "--quick".to_string(),
                            format!("--result-file={backup_dir}/{{stamp}}.sql"),
                            "--databases".to_string(),
                            task.target.clone(),
                        ]),
                        url: None,
                    },
                    HostTaskStep {
                        argv: Some(vec![
                            "/usr/bin/zstd".to_string(),
                            "--rm".to_string(),
                            "--quiet".to_string(),
                            format!("{backup_dir}/{{stamp}}.sql"),
                        ]),
                        url: None,
                    },
                ],
                None,
            ))
        }
    }
}

pub fn render_host_tasks(
    scheduler: &HostScheduler,
    input: &HostTasksRenderInput,
) -> Result<HostTasksRenderBundle> {
    let total_units = scheduler.tasks.len() + scheduler.scripts.len() + scheduler.hooks.len();
    if total_units == 0 {
        return Ok(HostTasksRenderBundle::default());
    }
    if input.program.is_empty() {
        return Err(validation_err("host task program is required"));
    }

    let mut files = vec![RenderedFile {
        path: HOST_TASK_PROGRAM.to_string(),
        content: input.program.clone(),
        mode: 0o755,
    }];
    let mut post_actions = vec![HostAction::SystemdDaemonReload];

    let mut scripts_by_id: BTreeMap<String, &HostScript> = BTreeMap::new();
    let mut script_argvs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for item in &scheduler.scripts {
        let id = assert_host_tool_id(&item.id, "script id")?;
        assert_line("script name", &item.name, 80)?;
        let script_path = format!("{HOST_TASK_DIR}/{id}.script");
        let normalized_content = if item.content.ends_with('\n') {
            item.content.clone()
        } else {
            format!("{}\n", item.content)
        };
        let mut argv = vec![item.language.interpreter().to_string(), script_path.clone()];
        for arg in item
            .args
            .split('\n')
            .map(|l| l.trim_end_matches('\r').trim())
            .filter(|l| !l.is_empty())
        {
            assert_line("script arg", arg, 1024)?;
            argv.push(arg.to_string());
        }
        scripts_by_id.insert(id.to_string(), item);
        script_argvs.insert(id.to_string(), argv.clone());

        files.push(RenderedFile {
            path: script_path,
            content: normalized_content,
            mode: 0o700,
        });
        files.push(render_host_task_spec_file(&HostTaskSpec {
            id: id.to_string(),
            name: item.name.clone(),
            steps: vec![HostTaskStep {
                argv: Some(argv),
                url: None,
            }],
            stamped: false,
            returns: item.returns,
            alert: false,
            retention: None,
            triggers: Vec::new(),
            refuse: None,
        })?);
        files.push(render_host_task_service(id, None)?);
    }

    for hook in &scheduler.hooks {
        let id = assert_host_tool_id(&hook.id, "hook id")?;
        assert_line("hook name", &hook.name, 80)?;
        let script = scripts_by_id.get(&hook.script_id).ok_or_else(|| {
            validation_err(format!("hook references missing script {}", hook.script_id))
        })?;
        let argv = script_argvs
            .get(&hook.script_id)
            .ok_or_else(|| validation_err("hook script argv missing"))?
            .clone();
        files.push(render_host_task_spec_file(&HostTaskSpec {
            id: id.to_string(),
            name: hook.name.clone(),
            steps: vec![HostTaskStep {
                argv: Some(argv),
                url: None,
            }],
            stamped: false,
            returns: script.returns,
            alert: false,
            retention: None,
            triggers: Vec::new(),
            refuse: None,
        })?);
        files.push(render_host_task_service(id, None)?);
    }

    for task in &scheduler.tasks {
        let id = assert_host_tool_id(&task.id, "task id")?;
        assert_line("task name", &task.name, 80)?;
        let (steps, refuse) = build_task_steps(task, input, &script_argvs)?;
        let backup = task.task_type.is_backup();
        let returns = if task.task_type == HostTaskType::Script {
            scripts_by_id
                .get(&task.script_id)
                .map(|s| s.returns)
                .unwrap_or(HostScriptReturn::String)
        } else {
            HostScriptReturn::String
        };
        let mut triggers = Vec::new();
        for trig in scheduler.triggers.iter().filter(|t| t.task_id == id) {
            let tid = assert_host_tool_id(&trig.id, "trigger id")?;
            assert_line("trigger name", &trig.name, 80)?;
            triggers.push(HostTaskTriggerSpec {
                id: tid.to_string(),
                name: trig.name.clone(),
                match_kind: trig.match_kind,
                value: trig.value.clone(),
                target: host_task_unit(&trig.target_id)?,
            });
        }
        files.push(render_host_task_spec_file(&HostTaskSpec {
            id: id.to_string(),
            name: task.name.clone(),
            steps,
            stamped: backup,
            returns,
            alert: task.alert,
            retention: if backup {
                Some(HostTaskRetention {
                    dir: format!("{HOST_TASK_BACKUP_DIR}/{id}"),
                    keep: task.keep,
                })
            } else {
                None
            },
            triggers,
            refuse,
        })?);
        files.push(render_host_task_service(id, None)?);

        if task.cycle != HostTaskCycle::Manual {
            let timer = host_task_timer(id)?;
            files.push(render_host_task_timer(task, None)?);
            if task.enabled {
                post_actions.push(HostAction::Systemd {
                    verb: SystemdVerb::Enable,
                    unit: timer.clone(),
                });
                post_actions.push(HostAction::Systemd {
                    verb: SystemdVerb::Start,
                    unit: timer,
                });
            } else {
                post_actions.push(HostAction::Systemd {
                    verb: SystemdVerb::Stop,
                    unit: timer.clone(),
                });
                post_actions.push(HostAction::Systemd {
                    verb: SystemdVerb::Disable,
                    unit: timer,
                });
            }
        }
    }

    Ok(HostTasksRenderBundle {
        files,
        pre_actions: vec![HostAction::EnsureDir {
            path: HOST_TASK_DIR.to_string(),
            mode: 0o700,
            owner: "root".to_string(),
            group: "root".to_string(),
        }],
        post_actions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_command_task(id: &str, cycle: HostTaskCycle, enabled: bool) -> HostTask {
        HostTask {
            id: id.to_string(),
            name: "Daily cleanup".to_string(),
            task_type: HostTaskType::Command,
            cycle,
            every: if cycle == HostTaskCycle::Minutes {
                15
            } else {
                0
            },
            minute: 30,
            hour: 2,
            weekday: 1,
            day: 5,
            enabled,
            chained: false,
            alert: true,
            remark: String::new(),
            command: "/usr/bin/true\n--verbose".to_string(),
            script_id: String::new(),
            target: String::new(),
            keep: 0,
            exclude: String::new(),
        }
    }

    #[test]
    fn render_host_tasks_emits_task_spec_service_and_timer() {
        let mut domains = BTreeMap::new();
        domains.insert(
            "example.com".to_string(),
            "/home/alice/public_html".to_string(),
        );
        let scheduler = HostScheduler {
            tasks: vec![
                sample_command_task("task00000001", HostTaskCycle::Daily, true),
                HostTask {
                    id: "task00000002".to_string(),
                    name: "Missing site backup".to_string(),
                    task_type: HostTaskType::SiteBackup,
                    cycle: HostTaskCycle::Manual,
                    every: 0,
                    minute: 0,
                    hour: 0,
                    weekday: 0,
                    day: 1,
                    enabled: false,
                    chained: false,
                    alert: false,
                    remark: String::new(),
                    command: String::new(),
                    script_id: String::new(),
                    target: "gone.example".to_string(),
                    keep: 7,
                    exclude: String::new(),
                },
            ],
            scripts: Vec::new(),
            triggers: Vec::new(),
            hooks: Vec::new(),
        };

        let bundle = render_host_tasks(
            &scheduler,
            &HostTasksRenderInput {
                program: "#!/bin/sh\nexit 0\n".to_string(),
                family: OsFamily::Debian,
                domains,
            },
        )
        .unwrap();

        let spec = bundle
            .files
            .iter()
            .find(|f| f.path == "/etc/xpanel/tasks/task00000001.json")
            .unwrap();
        assert_eq!(spec.mode, 0o600);
        let spec_json: serde_json::Value = serde_json::from_str(spec.content.trim()).unwrap();
        assert_eq!(
            spec_json["steps"][0]["argv"],
            serde_json::json!(["/usr/bin/true", "--verbose"])
        );

        let svc = bundle
            .files
            .iter()
            .find(|f| f.path == "/etc/systemd/system/xpanel-task-task00000001.service")
            .unwrap();
        assert_eq!(svc.mode, 0o644);
        assert!(svc.content.contains("Type=oneshot"));
        assert!(
            svc.content
                .contains("ExecStart=/usr/local/sbin/xpanel-host-task task00000001")
        );

        let timer = bundle
            .files
            .iter()
            .find(|f| f.path == "/etc/systemd/system/xpanel-task-task00000001.timer")
            .unwrap();
        assert!(timer.content.contains("OnCalendar=*-*-* 02:30:00 UTC"));
        assert!(
            timer
                .content
                .contains("Unit=xpanel-task-task00000001.service")
        );

        // Manual task has no timer
        assert!(
            !bundle
                .files
                .iter()
                .any(|f| f.path == "/etc/systemd/system/xpanel-task-task00000002.timer")
        );
        let missing_spec = bundle
            .files
            .iter()
            .find(|f| f.path == "/etc/xpanel/tasks/task00000002.json")
            .unwrap();
        let missing_json: serde_json::Value =
            serde_json::from_str(missing_spec.content.trim()).unwrap();
        assert_eq!(missing_json["refuse"], serde_json::json!("site_not_found"));
    }

    #[test]
    fn host_task_rejects_bad_id_and_relative_binary() {
        let bad_id = sample_command_task("../evil", HostTaskCycle::Manual, true);
        assert!(render_host_task_service(&bad_id.id, None).is_err());

        let mut bad_cmd = sample_command_task("task00000003", HostTaskCycle::Manual, true);
        bad_cmd.command = "rm -rf /".to_string();
        let res = render_host_tasks(
            &HostScheduler {
                tasks: vec![bad_cmd],
                ..HostScheduler::default()
            },
            &HostTasksRenderInput {
                program: "#!/bin/sh\nexit 0\n".to_string(),
                family: OsFamily::Debian,
                domains: BTreeMap::new(),
            },
        );
        assert!(res.is_err());
    }
}
