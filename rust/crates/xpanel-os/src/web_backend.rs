//! Backend web & PHP configuration renderers: Apache (`mpm_itk`), OpenLiteSpeed (`lsphp`),
//! PHP-FPM per-account pools/masters, `.user.ini`, and `.htaccess` isolation/translation.

use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;
use xpanel_core::{
    Account, ApacheMpm, Engine, ErrorCode, FpmMode, Limit, OsFamily, PhpHandler, Result, SiteType,
    XpanelError,
};

use crate::profiles::{install_files, profile_for_supported_os};
use crate::types::{
    ConfigTest, Domain, HostAction, PhpSettings, ServerSettings, WafSitePolicy, XpanelOsProfile,
};
use crate::validate::{
    DANGEROUS_FUNCTIONS, FORBIDDEN_PHP_DIRECTIVES, PHP_EXCEPTION_FUNCTIONS, PhpIniScope,
    apache_quote, assert_account, assert_backend_port, assert_domain_name,
    assert_handler_available, assert_php_version, assert_safe_abs_path, assert_served_name,
    assert_system_user, assert_web_directives, disabled_functions, include_lines, ini_value,
    invalid, ols_value, php_ini_scope, refuse_prefork, sanitize_php_ini, sh_quote,
    validate_apache_workers, validate_domain_index_files, validate_fpm, validate_username,
};
use crate::web::{
    ACCOUNT_PAGE_ALIAS, AccountPageKind, SiteGroup, SiteMode, XP_APACHE_LOG_DIR,
    XP_DEFAULT_SITE_DIR, account_page_dir, group_sites, site_mode, system_php_lib_dir,
};
use crate::{InstallOptions, RenderedFile, SupportedOs, account_config, account_logs};

pub const FPM_PING_PATH: &str = "/xpanel-fpm-ping";
pub const APACHE_AUTH_LOG: &str = "/var/log/xpanel/apache/auth.log";
pub const ACTION_PREFIX: &str = "/.xpanel-php/";
const WILDCARD_ORDER_BASE: usize = 200;
const ALIASES_PER_LINE: usize = 16;

// ---- Shared FPM & CGI paths ---------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FpmPaths {
    pub unit: String,
    pub config: String,
    pub pool: String,
    pub runtime_directory: String,
    pub socket_dir: String,
    pub socket: String,
    pub logs_directory: String,
    pub log_dir: String,
}

pub fn fpm_unit_name(username: &str, version: &str) -> String {
    format!("xpanel-php-fpm-{username}-{version}.service")
}

pub fn fpm_paths(username: &str, version: &str) -> Result<FpmPaths> {
    let user = validate_username(username)?;
    let v = assert_php_version(version)?;
    let runtime_directory = format!("xpanel-fpm/{user}-{v}");
    let log_dir = account_logs::part_dir(&user, account_logs::Part::PhpFpm);
    let socket_dir = format!("/run/{runtime_directory}");
    Ok(FpmPaths {
        unit: fpm_unit_name(&user, v),
        config: account_config::fpm_config(&user, v),
        pool: account_config::fpm_pool(&user, v),
        runtime_directory,
        socket_dir: socket_dir.clone(),
        socket: format!("{socket_dir}/php-fpm.sock"),
        logs_directory: log_dir
            .strip_prefix("/var/log/")
            .unwrap_or(&log_dir)
            .to_string(),
        log_dir,
    })
}

pub fn fpm_pid_path(user: &str, version: &str) -> Result<String> {
    Ok(format!(
        "{}/php-fpm.pid",
        fpm_paths(user, version)?.socket_dir
    ))
}

pub fn cgi_wrapper_root(os: &XpanelOsProfile) -> Result<String> {
    Ok(format!(
        "{}/xpanel-cgi",
        assert_safe_abs_path(&os.paths.suexec_docroot, "suexec docroot")?
    ))
}

pub fn cgi_wrapper_dir(user: &str, os: &XpanelOsProfile) -> Result<String> {
    Ok(format!(
        "{}/{}",
        cgi_wrapper_root(os)?,
        validate_username(user)?
    ))
}

pub fn cgi_wrapper_name(version: &str, kind: &str) -> Result<String> {
    let v = assert_php_version(version)?;
    let ext = if kind == "fcgi" { "fcgi" } else { "cgi" };
    Ok(format!("php{v}.{ext}"))
}

pub fn cgi_wrapper_path(
    user: &str,
    version: &str,
    kind: &str,
    os: &XpanelOsProfile,
) -> Result<String> {
    Ok(format!(
        "{}/{}",
        cgi_wrapper_dir(user, os)?,
        cgi_wrapper_name(version, kind)?
    ))
}

// ---- PHP Isolation & INI entries ----------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct PhpIniEntries {
    pub user: Vec<(String, String)>,
    pub pool: Vec<(String, String)>,
}

pub fn ini_entries(
    ini: &BTreeMap<String, String>,
    max_memory_mb: Option<Limit>,
) -> Result<PhpIniEntries> {
    let mut out = PhpIniEntries::default();
    let clean = sanitize_php_ini(ini, max_memory_mb)?;
    for (k, v) in clean {
        let quoted = ini_value(&v, &format!("PHP setting {k}"))?;
        match php_ini_scope(&k) {
            Some(PhpIniScope::Pool) => out.pool.push((k, quoted)),
            _ => out.user.push((k, quoted)),
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, Default)]
pub struct PhpIsolationOptions {
    pub global_disabled_functions: Option<Vec<String>>,
    pub allowed_functions: Vec<String>,
    pub include_system_php_lib: bool,
    /// The PHP versions with server PEAR packages; a site of one reads them.
    pub pear_versions: BTreeSet<String>,
}

/// The server's PEAR packages of one PHP version.
pub fn pear_library(version: &str) -> String {
    format!("/usr/share/xpanel/pear/{version}/php")
}

#[derive(Debug, Clone)]
pub struct PhpIsolation {
    pub tmp_dir: String,
    pub open_basedir: String,
    pub disable_functions: String,
    pub admin: Vec<(String, String)>,
    /// Set when the server has PEAR packages for this version.
    pub include_path: Option<String>,
}

pub fn php_isolation(
    account: &Account,
    os: &XpanelOsProfile,
    version: &str,
    opts: &PhpIsolationOptions,
) -> Result<PhpIsolation> {
    let tmp_dir = format!("{}/tmp", account.home);
    let mut dirs = vec![account.home.clone(), tmp_dir.clone()];
    if opts.include_system_php_lib {
        dirs.push(system_php_lib_dir(os).to_string());
    }
    let pear = opts
        .pear_versions
        .contains(version)
        .then(|| pear_library(version));
    dirs.extend(pear.clone());
    let open_basedir = dirs.join(":");
    let mut list = disabled_functions(&opts.allowed_functions)?;
    if let Some(global) = &opts.global_disabled_functions {
        let mut selected = BTreeSet::new();
        for f in global {
            if !DANGEROUS_FUNCTIONS.contains(&f.as_str()) {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    format!("Unsupported global disabled PHP function: {f}"),
                ));
            }
            selected.insert(f.as_str());
        }
        let allowed: BTreeSet<&str> = opts.allowed_functions.iter().map(String::as_str).collect();
        let mandatory: BTreeSet<&str> = DANGEROUS_FUNCTIONS
            .iter()
            .copied()
            .filter(|f| !PHP_EXCEPTION_FUNCTIONS.contains(f))
            .collect();
        list = DANGEROUS_FUNCTIONS
            .iter()
            .copied()
            .filter(|f| (mandatory.contains(f) || selected.contains(f)) && !allowed.contains(f))
            .collect();
    }
    let disable_functions = list.join(",");
    let admin = vec![
        ("open_basedir".to_string(), open_basedir.clone()),
        ("disable_functions".to_string(), disable_functions.clone()),
        ("upload_tmp_dir".to_string(), tmp_dir.clone()),
        ("session.save_path".to_string(), tmp_dir.clone()),
        ("sys_temp_dir".to_string(), tmp_dir.clone()),
        ("allow_url_include".to_string(), "Off".to_string()),
        ("expose_php".to_string(), "Off".to_string()),
    ];
    Ok(PhpIsolation {
        tmp_dir,
        open_basedir,
        disable_functions,
        admin,
        include_path: pear.map(|library| format!(".:{library}")),
    })
}

// ---- PHP-FPM Pool & Master ----------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct FpmIniDefault {
    pub key: String,
    pub value: String,
    pub locked: bool,
}

#[derive(Debug, Clone, Default)]
pub struct FpmPoolOptions {
    pub isolation: PhpIsolationOptions,
    pub max_memory_mb: Option<Limit>,
    pub narrowable_basedir: bool,
    pub worker_cap: Option<Limit>,
    pub request_terminate_timeout_sec: Option<u32>,
    pub apache_mpm: Option<ApacheMpm>,
    pub ini_defaults: Vec<FpmIniDefault>,
}

fn fpm_admin_line(k: &str, v: &str) -> Result<String> {
    if v.eq_ignore_ascii_case("on") || v.eq_ignore_ascii_case("off") {
        Ok(format!("php_admin_flag[{k}] = {}", v.to_ascii_lowercase()))
    } else {
        Ok(format!("php_admin_value[{k}] = {}", ini_value(v, k)?))
    }
}

pub fn render_fpm_pool(
    account: &Account,
    domain_php: &PhpSettings,
    os: &XpanelOsProfile,
    opts: &FpmPoolOptions,
) -> Result<RenderedFile> {
    assert_account(account)?;
    let version = assert_php_version(&domain_php.version)?;
    if domain_php.handler != PhpHandler::Fpm {
        return Err(invalid(
            "PHP handler",
            &format!("{:?}", domain_php.handler),
            "a pool is rendered only for PHP-FPM",
        ));
    }
    let w = validate_fpm(&domain_php.fpm, opts.worker_cap.unwrap_or(Limit::Unlimited))?;
    let terminate = opts.request_terminate_timeout_sec.unwrap_or(300);
    if terminate > 86_400 {
        return Err(invalid(
            "request_terminate_timeout",
            &terminate.to_string(),
            "must be within 0..86400",
        ));
    }
    let mpm = opts.apache_mpm.unwrap_or(ApacheMpm::Itk);
    if mpm == ApacheMpm::Prefork {
        return Err(refuse_prefork());
    }
    let user = &account.username;
    let iso = php_isolation(account, os, &domain_php.version, &opts.isolation)?;

    let locked: BTreeSet<&str> = opts
        .ini_defaults
        .iter()
        .filter(|d| d.locked)
        .map(|d| d.key.as_str())
        .collect();
    let unlocked_ini: BTreeMap<String, String> = domain_php
        .ini
        .iter()
        .filter(|(k, _)| !locked.contains(k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let ini = ini_entries(&unlocked_ini, opts.max_memory_mb)?;

    let mut inherited_lines = Vec::new();
    for item in &opts.ini_defaults {
        if item.locked || !domain_php.ini.contains_key(&item.key) {
            let mut single = BTreeMap::new();
            single.insert(item.key.clone(), item.value.clone());
            let clean_map = sanitize_php_ini(&single, None)?;
            let clean_val = clean_map.get(&item.key).unwrap();
            let quoted = ini_value(clean_val, &format!("PHP setting {}", item.key))?;
            if item.locked || php_ini_scope(&item.key) == Some(PhpIniScope::Pool) {
                inherited_lines.push(fpm_admin_line(&item.key, &quoted)?);
            } else {
                inherited_lines.push(format!("php_value[{}] = {quoted}", item.key));
            }
        }
    }

    let paths = fpm_paths(user, version)?;
    let mode_str = match w.mode {
        FpmMode::Ondemand => "ondemand",
        FpmMode::Dynamic => "dynamic",
        FpmMode::Static => "static",
    };

    let mut lines = vec![
        format!("; Managed by xPanel: PHP {version} pool for {user}"),
        format!("[{user}]"),
        format!("user = {user}"),
        format!("group = {user}"),
        format!("listen = {}", paths.socket),
        format!("listen.owner = {user}"),
        format!("listen.group = {user}"),
        "listen.mode = 0660".to_string(),
        "listen.backlog = 511".to_string(),
        String::new(),
        format!("pm = {mode_str}"),
        format!("pm.max_children = {}", w.max_children),
        format!("pm.start_servers = {}", w.start_servers),
        format!("pm.min_spare_servers = {}", w.min_spare_servers),
        format!("pm.max_spare_servers = {}", w.max_spare_servers),
        format!("pm.max_requests = {}", w.max_requests),
        format!("ping.path = {FPM_PING_PATH}"),
        format!("pm.process_idle_timeout = {}s", w.process_idle_timeout_sec),
        format!("request_terminate_timeout = {terminate}s"),
        String::new(),
        format!("chdir = {}", account.home),
        "catch_workers_output = yes".to_string(),
        "clear_env = yes".to_string(),
        "security.limit_extensions = .php".to_string(),
        "env[PATH] = /usr/local/bin:/usr/bin:/bin".to_string(),
        format!("env[TMPDIR] = {}", iso.tmp_dir),
        format!("env[TMP] = {}", iso.tmp_dir),
        format!("env[TEMP] = {}", iso.tmp_dir),
        String::new(),
    ];

    for (k, v) in &iso.admin {
        if opts.narrowable_basedir && k == "open_basedir" {
            lines.push(format!(
                "php_value[open_basedir] = {}",
                ini_value(v, "open_basedir")?
            ));
        } else {
            lines.push(fpm_admin_line(k, v)?);
        }
    }
    lines.push("php_admin_flag[log_errors] = on".to_string());
    lines.push("php_value[session.gc_probability] = 1".to_string());
    for (k, v) in &ini.pool {
        lines.push(fpm_admin_line(k, v)?);
    }
    for (k, v) in &ini.user {
        lines.push(format!("php_value[{k}] = {v}"));
    }
    lines.extend(inherited_lines);
    if let Some(path) = &iso.include_path {
        lines.push(format!(
            "php_value[include_path] = {}",
            ini_value(path, "PEAR library")?
        ));
    }

    Ok(RenderedFile {
        path: paths.pool,
        content: format!("{}\n", lines.join("\n")),
        mode: 0o640,
    })
}

pub fn render_fpm_master(
    account: &Account,
    version: &str,
    os: &XpanelOsProfile,
) -> Result<RenderedFile> {
    assert_account(account)?;
    let v = assert_php_version(version)?;
    let user = &account.username;
    let _ = os.php_fpm_binary(v)?;
    let paths = fpm_paths(user, v)?;
    let pid = fpm_pid_path(user, v)?;
    let err = account_logs::fpm_error_log(user, v)?;
    let lines = [
        format!(
            "; Managed by xPanel: PHP {v} FPM master for {user}; runs as {user} in xpanel-{}.slice",
            account.uid
        ),
        "[global]".to_string(),
        format!("pid = {pid}"),
        format!("error_log = {err}"),
        "log_level = notice".to_string(),
        "daemonize = no".to_string(),
        "emergency_restart_threshold = 10".to_string(),
        "emergency_restart_interval = 1m".to_string(),
        "process_control_timeout = 10s".to_string(),
        format!("include = {}", paths.pool),
    ];
    Ok(RenderedFile {
        path: paths.config,
        content: format!("{}\n", lines.join("\n")),
        mode: 0o640,
    })
}

pub fn fpm_instance_dirs(account: &Account, version: &str) -> Result<Vec<HostAction>> {
    assert_account(account)?;
    let user = &account.username;
    assert_php_version(version)?;
    let mut dirs = account_config::dirs(user, account_config::Part::PhpFpm);
    dirs.extend(account_logs::fpm_dirs(user));
    dirs.push(HostAction::EnsureDir {
        path: format!("{}/tmp", account.home),
        mode: 0o700,
        owner: user.clone(),
        group: user.clone(),
    });
    Ok(dirs)
}

pub fn fpm_config_test(
    account: &Account,
    version: &str,
    os: &XpanelOsProfile,
) -> Result<ConfigTest> {
    assert_account(account)?;
    let v = assert_php_version(version)?;
    let user = &account.username;
    let bin = os.php_fpm_binary(v)?;
    let paths = fpm_paths(user, v)?;
    Ok(ConfigTest {
        name: format!("php-fpm {user}-{v}"),
        argv: vec![
            "/usr/sbin/runuser".to_string(),
            "-u".to_string(),
            user.clone(),
            "--".to_string(),
            bin,
            "--test".to_string(),
            "--fpm-config".to_string(),
            paths.config,
        ],
    })
}

pub fn render_user_ini(
    ini: &BTreeMap<String, String>,
    max_memory_mb: Option<Limit>,
) -> Result<String> {
    let entries = ini_entries(ini, max_memory_mb)?;
    if !entries.pool.is_empty() {
        let keys: Vec<&str> = entries.pool.iter().map(|(k, _)| k.as_str()).collect();
        return Err(invalid(
            "PHP setting",
            &keys.join(", "),
            "is read only at PHP startup; set it on the pool, not in .user.ini",
        ));
    }
    let mut lines = vec!["; Managed by xPanel: PHP settings for this directory".to_string()];
    for (k, v) in entries.user {
        lines.push(format!("{k} = {v}"));
    }
    Ok(format!("{}\n", lines.join("\n")))
}

// ---- Apache (`mpm_itk`) -------------------------------------------------------------------------

fn apache_indent(lines: &[String], n: usize) -> Vec<String> {
    let pad = "    ".repeat(n);
    lines
        .iter()
        .map(|l| {
            if l.is_empty() {
                l.clone()
            } else {
                format!("{pad}{l}")
            }
        })
        .collect()
}

fn apache_section(open: &str, close: &str, body: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(body.len() + 2);
    out.push(format!("<{open}>"));
    out.extend(apache_indent(body, 1));
    out.push(format!("</{close}>"));
    out
}

pub fn assert_apache_engine(settings: &ServerSettings) -> Result<()> {
    if settings.engine != Engine::Apache {
        return Err(XpanelError::new(
            ErrorCode::EngineUnavailable,
            "Apache configuration requested while OpenLiteSpeed is the engine",
        ));
    }
    if settings.apache_mpm == ApacheMpm::Prefork {
        return Err(refuse_prefork());
    }
    Ok(())
}

#[derive(Debug, Clone, Default)]
pub struct ApacheMpmOptions {
    pub uid_range: Option<(u32, u32)>,
    pub gid_range: Option<(u32, u32)>,
    pub max_clients_vhost: Option<u32>,
}

pub fn render_apache_mpm(settings: &ServerSettings, opts: &ApacheMpmOptions) -> Result<String> {
    assert_apache_engine(settings)?;
    let a = validate_apache_workers(&settings.apache)?;
    let mut lines = vec!["# Managed by xPanel: Apache MPM (mpm_itk on prefork)".to_string()];
    lines.extend(apache_section(
        "IfModule !mpm_prefork_module",
        "IfModule",
        &[
            "Error \"xPanel: the prefork MPM must be loaded (mpm_itk runs on top of it)\""
                .to_string(),
        ],
    ));
    lines.extend(apache_section(
        "IfModule !mpm_itk_module",
        "IfModule",
        &["Error \"xPanel: mpm_itk is selected but not loaded; refusing to serve accounts as the shared Apache user\"".to_string()],
    ));
    lines.extend([
        format!("StartServers {}", a.start_servers),
        format!("MinSpareServers {}", a.min_spare_servers),
        format!("MaxSpareServers {}", a.max_spare_servers),
        format!("ServerLimit {}", a.server_limit),
        format!("MaxRequestWorkers {}", a.max_request_workers),
        format!("MaxConnectionsPerChild {}", a.max_connections_per_child),
    ]);
    if let Some((lo, hi)) = opts.uid_range {
        if lo == 0 || hi < lo || hi == u32::MAX {
            return Err(invalid(
                "LimitUIDRange",
                &format!("{lo}..{hi}"),
                "invalid UID range",
            ));
        }
        lines.push(format!("LimitUIDRange {lo} {hi}"));
    }
    if let Some((lo, hi)) = opts.gid_range {
        if lo == 0 || hi < lo || hi == u32::MAX {
            return Err(invalid(
                "LimitGIDRange",
                &format!("{lo}..{hi}"),
                "invalid GID range",
            ));
        }
        lines.push(format!("LimitGIDRange {lo} {hi}"));
    }
    if let Some(mcv) = opts.max_clients_vhost {
        if mcv == 0 || mcv > a.max_request_workers {
            return Err(invalid(
                "MaxClientsVHost",
                &mcv.to_string(),
                &format!("must be within 1..{}", a.max_request_workers),
            ));
        }
        lines.push(format!("MaxClientsVHost {mcv}"));
    }
    Ok(format!("{}\n", lines.join("\n")))
}

pub fn apache_mpm_file(
    settings: &ServerSettings,
    os: &XpanelOsProfile,
    opts: &ApacheMpmOptions,
) -> Result<RenderedFile> {
    let dir = assert_safe_abs_path(&os.paths.apache_vhost_dir, "Apache vhost dir")?;
    Ok(RenderedFile {
        path: format!("{dir}/000-xpanel-mpm.conf"),
        content: render_apache_mpm(settings, opts)?,
        mode: 0o644,
    })
}

pub fn render_apache_base(settings: &ServerSettings, os: &XpanelOsProfile) -> Result<RenderedFile> {
    assert_apache_engine(settings)?;
    let port = assert_backend_port(settings)?;
    let hostname = assert_domain_name(&settings.hostname, "hostname")?;
    assert_system_user(&os.paths.apache_user, "Apache user")?;
    let addr = format!("127.0.0.1:{port}");
    let w = assert_web_directives(settings)?;
    let dir = assert_safe_abs_path(&os.paths.apache_vhost_dir, "Apache vhost dir")?;

    let mut lines = vec!["# Managed by xPanel: Apache behind the Nginx edge".to_string()];
    lines.extend(include_lines("pre-main", &w.includes.apache_pre_main));
    lines.extend([
        format!("Listen {addr}"),
        format!("ServerName {hostname}"),
        "ServerTokens Prod".to_string(),
        "ServerSignature Off".to_string(),
        "TraceEnable Off".to_string(),
        "HostnameLookups Off".to_string(),
        "KeepAlive Off".to_string(),
        format!("Timeout {}", w.timeout_sec),
    ]);
    if let Some(mem_mb) = w.rlimit_mem_mb {
        lines.push(format!("RLimitMEM {}", mem_mb * 1_048_576));
    }
    if let Some(cpu_sec) = w.rlimit_cpu_sec {
        lines.push(format!("RLimitCPU {cpu_sec}"));
    }
    lines.extend([
        String::new(),
        "RemoteIPHeader X-Real-IP".to_string(),
        "RemoteIPInternalProxy 127.0.0.1 ::1".to_string(),
        "SetEnvIf X-Forwarded-Proto \"^https$\" HTTPS=on".to_string(),
        "LogFormat \"%a %v %l %u %t \\\"%r\\\" %>s %O %D \\\"%{Referer}i\\\" \\\"%{User-Agent}i\\\"\" xpanel_vhost".to_string(),
        format!(
            "CustomLog {} xpanel_vhost",
            apache_quote(&format!("{XP_APACHE_LOG_DIR}/access.log"), "Apache value")?
        ),
        "LogFormat \"%{sec}t\\t%v\\t%a\\t%>s\\t%u\\t%U\" xpanel_auth".to_string(),
        format!(
            "CustomLog {} xpanel_auth \"expr=-n %{{REMOTE_USER}}\"",
            apache_quote(APACHE_AUTH_LOG, "Apache value")?
        ),
        format!(
            "ErrorLog {}",
            apache_quote(&format!("{XP_APACHE_LOG_DIR}/error.log"), "Apache value")?
        ),
        String::new(),
        "DirectoryIndex disabled".to_string(),
        format!("DirectoryIndex {}", w.directory_index.join(" ")),
    ]);
    lines.extend(apache_section(
        "FilesMatch \"^(\\.ht.*|\\.user\\.ini|php\\.ini)$\"",
        "FilesMatch",
        &["Require all denied".to_string()],
    ));
    lines.extend(apache_section(
        "IfModule mod_userdir.c",
        "IfModule",
        &["UserDir disabled".to_string()],
    ));
    lines.extend(apache_section(
        "IfModule proxy_fcgi_module",
        "IfModule",
        &[
            "ProxyFCGISetEnvIf \"true\" !PHP_VALUE".to_string(),
            "ProxyFCGISetEnvIf \"true\" !PHP_ADMIN_VALUE".to_string(),
        ],
    ));
    lines.push(String::new());
    lines.extend(include_lines("pre-vhost", &w.includes.apache_pre_vhost));
    lines.push(
        "# first vhost on the address: answers Host headers no account has bound".to_string(),
    );
    let mut default_dir_body = apache_section(
        &format!(
            "Directory {}",
            apache_quote(XP_DEFAULT_SITE_DIR, "Apache value")?
        ),
        "Directory",
        &[
            "AllowOverride None".to_string(),
            "Options None".to_string(),
            "Require all granted".to_string(),
        ],
    );
    let mut default_vhost = vec![
        format!("ServerName {hostname}"),
        format!(
            "DocumentRoot {}",
            apache_quote(XP_DEFAULT_SITE_DIR, "Apache value")?
        ),
    ];
    default_vhost.append(&mut default_dir_body);
    lines.extend(apache_section(
        &format!("VirtualHost {addr}"),
        "VirtualHost",
        &default_vhost,
    ));

    Ok(RenderedFile {
        path: format!("{dir}/000-xpanel-base.conf"),
        content: format!("{}\n", lines.join("\n")),
        mode: 0o644,
    })
}

pub fn render_apache_post_vhost_include(
    settings: &ServerSettings,
    os: &XpanelOsProfile,
) -> Result<Option<RenderedFile>> {
    let w = assert_web_directives(settings)?;
    let lines = include_lines("post-vhost", &w.includes.apache_post_vhost);
    if lines.is_empty() {
        return Ok(None);
    }
    let dir = assert_safe_abs_path(&os.paths.apache_vhost_dir, "Apache vhost dir")?;
    let mut out = vec!["# Managed by xPanel: Include Editor post-vhost text".to_string()];
    out.extend(lines);
    Ok(Some(RenderedFile {
        path: format!("{dir}/zzz-xpanel-post-vhost.conf"),
        content: out.join("\n"),
        mode: 0o644,
    }))
}

/// The one file that loads every account's virtual hosts. It sorts after `000-xpanel-base.conf`,
/// whose default host stays the first on the backend address and answers unbound names.
pub fn apache_accounts_include_file(os: &XpanelOsProfile) -> Result<RenderedFile> {
    let dir = assert_safe_abs_path(&os.paths.apache_vhost_dir, "Apache vhost dir")?;
    let mut lines = vec!["# Managed by xPanel: the virtual hosts of every account".to_string()];
    lines.extend(
        account_config::APACHE_INCLUDES
            .iter()
            .map(|glob| format!("IncludeOptional {glob}")),
    );
    Ok(RenderedFile {
        path: format!("{dir}/xpanel-accounts.conf"),
        content: format!("{}\n", lines.join("\n")),
        mode: 0o644,
    })
}

pub fn apache_config_test(os: &XpanelOsProfile) -> Result<ConfigTest> {
    let ctl = assert_safe_abs_path(&os.paths.apache_ctl, "apachectl")?;
    Ok(ConfigTest {
        name: "apache".to_string(),
        argv: vec![ctl.to_string(), "configtest".to_string()],
    })
}

pub fn apache_log_dirs() -> Vec<HostAction> {
    vec![HostAction::EnsureDir {
        path: XP_APACHE_LOG_DIR.to_string(),
        mode: 0o750,
        owner: "root".to_string(),
        group: "root".to_string(),
    }]
}

#[derive(Debug, Clone, Default)]
pub struct ApacheVhostOptions {
    pub aliases: Vec<Domain>,
    pub now_ms: Option<i64>,
    pub max_clients_vhost: Option<u32>,
    pub page_scope: Option<String>,
    pub waf: BTreeMap<String, WafSitePolicy>,
    pub modsecurity_rule_engine: Option<String>,
}

pub fn apache_vhost_file_name(g: &SiteGroup) -> String {
    if g.wildcards.is_empty() {
        format!("site-{}.conf", g.main.name)
    } else {
        let depth = g
            .wildcards
            .iter()
            .map(|w| w.split('.').count())
            .max()
            .unwrap_or(0);
        format!(
            "wild-{:03}-{}.conf",
            WILDCARD_ORDER_BASE.saturating_sub(depth),
            g.main.name
        )
    }
}

fn server_name_lines(g: &SiteGroup) -> Vec<String> {
    let mut alias: Vec<&str> = g.names[1..].iter().map(String::as_str).collect();
    alias.extend(g.wildcards.iter().map(String::as_str));
    let mut lines = vec![format!("ServerName {}", g.main.name)];
    for chunk in alias.chunks(ALIASES_PER_LINE) {
        lines.push(format!("ServerAlias {}", chunk.join(" ")));
    }
    lines
}

/// The account's home takes `.htaccess` in every folder, as Apache does on the panels sites come
/// from. A site whose folder lies in another site's folder then keeps what the outer folder's
/// file sets for it: its password, its refused addresses, its headers. It grants nothing the
/// site's own file could not ask for.
fn home_overrides(account: &Account, doc_root: &str) -> Result<Vec<String>> {
    let home = account.home.trim_end_matches('/');
    let below = doc_root
        .strip_prefix(home)
        .is_some_and(|rest| rest.starts_with('/'));
    if home.is_empty() || !below {
        return Ok(Vec::new());
    }
    Ok(apache_section(
        &format!("Directory {}", apache_quote(home, "Apache value")?),
        "Directory",
        &["AllowOverride All".to_string()],
    ))
}

fn doc_directory(
    doc_root: &str,
    extra: &[String],
    exec_cgi: bool,
    index_files: Option<&[String]>,
) -> Result<Vec<String>> {
    let mut body = vec![
        "AllowOverride All".to_string(),
        format!(
            "Options -Indexes +SymLinksIfOwnerMatch{}",
            if exec_cgi { " +ExecCGI" } else { "" }
        ),
        "Require all granted".to_string(),
    ];
    if let Some(idx) = index_files {
        body.push("DirectoryIndex disabled".to_string());
        body.push(format!("DirectoryIndex {}", idx.join(" ")));
    }
    body.extend(extra.iter().cloned());
    Ok(apache_section(
        &format!("Directory {}", apache_quote(doc_root, "Apache value")?),
        "Directory",
        &body,
    ))
}

fn action_block(account: &Account, version: &str, os: &XpanelOsProfile) -> Result<Vec<String>> {
    let dir = cgi_wrapper_dir(&account.username, os)?;
    let handler = format!("xpanel-php{}", version.replace('.', ""));
    let wrapper_name = cgi_wrapper_name(version, "cgi")?;
    let mut out = vec![format!(
        "ScriptAlias {ACTION_PREFIX} {}",
        apache_quote(&format!("{dir}/"), "Apache value")?
    )];
    out.extend(apache_section(
        &format!("Directory {}", apache_quote(&dir, "Apache value")?),
        "Directory",
        &[
            "AllowOverride None".to_string(),
            "Options +ExecCGI -Indexes".to_string(),
            "Require all granted".to_string(),
        ],
    ));
    out.extend(apache_section(
        &format!("Location {}", apache_quote(ACTION_PREFIX, "Apache value")?),
        "Location",
        &["Require env REDIRECT_STATUS".to_string()],
    ));
    out.push(format!("Action {handler} {ACTION_PREFIX}{wrapper_name}"));
    out.extend(apache_section(
        "FilesMatch \"\\.php$\"",
        "FilesMatch",
        &[format!("SetHandler {handler}")],
    ));
    Ok(out)
}

fn apache_vhost_body(
    account: &Account,
    g: &SiteGroup,
    os: &XpanelOsProfile,
    mpm: ApacheMpm,
    settings: &ServerSettings,
    opts: &ApacheVhostOptions,
) -> Result<Vec<String>> {
    let d = &g.main;
    let user = &account.username;
    let names = server_name_lines(g);
    let mut identity = vec![format!("AssignUserId {user} {user}")];
    if let Some(mcv) = opts.max_clients_vhost {
        let a = validate_apache_workers(&settings.apache)?;
        if mcv == 0 || mcv > a.max_request_workers {
            return Err(invalid(
                "MaxClientsVHost",
                &mcv.to_string(),
                &format!("must be within 1..{}", a.max_request_workers),
            ));
        }
        identity.push(format!("MaxClientsVHost {mcv}"));
    }

    let site_modsec: Option<&str> =
        if opts.waf.get(&d.name).and_then(|w| w.modsecurity) == Some(false) {
            Some("Off")
        } else {
            opts.modsecurity_rule_engine.as_deref()
        };
    let modsec_block = if let Some(engine_mode) = site_modsec {
        let mut inner = vec![format!("SecRuleEngine {engine_mode}")];
        if engine_mode == "On" {
            inner.push("SecRuleRemoveById 950130".to_string());
        }
        apache_section("IfModule mod_security2.c", "IfModule", &inner)
    } else {
        Vec::new()
    };

    if d.site_type == SiteType::Php {
        assert_handler_available(d.php.handler, Engine::Apache, mpm, true)?;
    }
    let mode = site_mode(account, d, opts.now_ms);
    if mode == SiteMode::Suspended {
        let susp_dir = account_page_dir(AccountPageKind::Suspended, opts.page_scope.as_deref())?;
        let mut out = names;
        out.push(format!(
            "DocumentRoot {}",
            apache_quote(&susp_dir, "Apache value")?
        ));
        out.extend(identity);
        out.extend(modsec_block);
        out.extend(apache_section(
            &format!("Directory {}", apache_quote(&susp_dir, "Apache value")?),
            "Directory",
            &[
                "AllowOverride None".to_string(),
                "Options None".to_string(),
                "Require all granted".to_string(),
            ],
        ));
        out.push("RedirectMatch 302 \"^/(?!index\\.html$)\" \"/index.html\"".to_string());
        return Ok(out);
    }

    let (page_lines, page_index) = match &opts.page_scope {
        None => {
            let idx = match &d.index_files {
                Some(f) => Some(validate_domain_index_files(f)?),
                None => None,
            };
            (Vec::new(), idx)
        }
        Some(scope) => {
            let def_dir = account_page_dir(AccountPageKind::Default, Some(scope))?;
            let pl = vec![format!(
                "Alias {ACCOUNT_PAGE_ALIAS} {}",
                apache_quote(&def_dir, "Apache value")?
            )];
            let mut full = pl;
            full.extend(apache_section(
                &format!("Directory {}", apache_quote(&def_dir, "Apache value")?),
                "Directory",
                &[
                    "AllowOverride None".to_string(),
                    "Options None".to_string(),
                    "Require all granted".to_string(),
                ],
            ));
            let base_idx = match &d.index_files {
                Some(f) => validate_domain_index_files(f)?,
                None => assert_web_directives(settings)?.directory_index,
            };
            let mut idx = base_idx;
            idx.push(format!("{}/index.html", &ACCOUNT_PAGE_ALIAS[1..]));
            (full, Some(idx))
        }
    };

    let mut head = names;
    head.push(format!(
        "DocumentRoot {}",
        apache_quote(&d.doc_root, "Apache value")?
    ));
    head.extend(identity);
    head.extend(modsec_block);
    head.extend(page_lines);

    if mode == SiteMode::Redirect
        && let Some(redir) = &d.redirect
    {
        // `Redirect` adds what follows `/`, and the query, to its target; `RedirectMatch "^/"`
        // sends every request to the target itself.
        head.push(if redir.keep_path {
            format!(
                "Redirect {} \"/\" {}",
                redir.code,
                apache_quote(
                    &format!("{}/", redir.to.trim_end_matches('/')),
                    "Apache value"
                )?
            )
        } else {
            format!(
                "RedirectMatch {} \"^/\" {}",
                redir.code,
                apache_quote(&redir.to, "Apache value")?
            )
        });
        return Ok(head);
    }

    if mode == SiteMode::Upstream || d.site_type != SiteType::Php {
        if mode == SiteMode::Upstream {
            head.push(format!(
                "# {:?} site: Nginx proxies it to its app upstream directly",
                d.site_type
            ));
        }
        let dir_idx = if mode == SiteMode::Upstream {
            None
        } else {
            page_index.as_deref()
        };
        head.extend(home_overrides(account, &d.doc_root)?);
        head.extend(doc_directory(&d.doc_root, &[], false, dir_idx)?);
        head.extend(apache_section(
            "FilesMatch \"\\.(php|phtml|phar|phps)$\"",
            "FilesMatch",
            &["Require all denied".to_string()],
        ));
        return Ok(head);
    }

    head.extend(home_overrides(account, &d.doc_root)?);
    head.extend(doc_directory(
        &d.doc_root,
        &[],
        false,
        page_index.as_deref(),
    )?);
    if d.php.handler == PhpHandler::Fpm {
        let sock = fpm_paths(user, &d.php.version)?.socket;
        head.extend(apache_section(
            "FilesMatch \"\\.php$\"",
            "FilesMatch",
            &[format!(
                "SetHandler {}",
                apache_quote(
                    &format!("proxy:unix:{sock}|fcgi://localhost"),
                    "Apache value"
                )?
            )],
        ));
    } else {
        head.extend(action_block(account, &d.php.version, os)?);
    }
    Ok(head)
}

fn render_group_vhost(
    account: &Account,
    g: &SiteGroup,
    settings: &ServerSettings,
    os: &XpanelOsProfile,
    opts: &ApacheVhostOptions,
) -> Result<RenderedFile> {
    assert_apache_engine(settings)?;
    let addr = format!("127.0.0.1:{}", assert_backend_port(settings)?);
    let body = apache_vhost_body(account, g, os, settings.apache_mpm, settings, opts)?;
    let mut lines = vec![format!(
        "# Managed by xPanel: {} (account {})",
        g.main.name, account.username
    )];
    lines.extend(apache_section(
        &format!("VirtualHost {addr}"),
        "VirtualHost",
        &body,
    ));
    let dir = account_config::part_dir(&account.username, account_config::Part::Apache);
    Ok(RenderedFile {
        path: format!("{dir}/{}", apache_vhost_file_name(g)),
        content: format!("{}\n", lines.join("\n")),
        mode: 0o644,
    })
}

pub fn render_apache_vhost(
    account: &Account,
    domain: &Domain,
    settings: &ServerSettings,
    os: &XpanelOsProfile,
    opts: &ApacheVhostOptions,
) -> Result<RenderedFile> {
    assert_apache_engine(settings)?;
    let mut all = vec![domain.clone()];
    all.extend(opts.aliases.iter().cloned());
    let groups = group_sites(account, &all)?;
    if groups.len() != 1 || groups[0].main.id != domain.id {
        return Err(invalid(
            "aliases",
            &domain.name,
            &format!("must all be plain aliases of {}", domain.name),
        ));
    }
    render_group_vhost(account, &groups[0], settings, os, opts)
}

pub fn render_apache_vhosts(
    account: &Account,
    domains: &[Domain],
    settings: &ServerSettings,
    os: &XpanelOsProfile,
    opts: &ApacheVhostOptions,
) -> Result<Vec<RenderedFile>> {
    assert_apache_engine(settings)?;
    group_sites(account, domains)?
        .iter()
        .map(|g| render_group_vhost(account, g, settings, os, opts))
        .collect()
}

pub fn render_php_cgi_wrapper(
    account: &Account,
    domain: &Domain,
    settings: &ServerSettings,
    os: &XpanelOsProfile,
    opts: &PhpIsolationOptions,
) -> Result<RenderedFile> {
    assert_apache_engine(settings)?;
    let groups = group_sites(account, std::slice::from_ref(domain))?;
    if groups.is_empty() {
        return Err(invalid("domain", &domain.name, "is required"));
    }
    assert_handler_available(
        domain.php.handler,
        Engine::Apache,
        settings.apache_mpm,
        true,
    )?;
    if domain.php.handler == PhpHandler::Fpm {
        return Err(invalid(
            "PHP handler",
            "fpm",
            "PHP-FPM does not use a CGI wrapper",
        ));
    }
    let version = assert_php_version(&domain.php.version)?;
    let iso = php_isolation(account, os, version, opts)?;
    let bin = os.php_cgi_binary(version)?;
    let ini = ini_entries(&domain.php.ini, None)?;

    let mut pairs = Vec::new();
    pairs.extend(ini.user);
    pairs.extend(ini.pool);
    for (k, v) in iso.admin {
        let quoted = ini_value(&v, &k)?;
        pairs.push((k, quoted));
    }
    if let Some(path) = &iso.include_path {
        let quoted = ini_value(path, "PEAR library")?;
        pairs.push(("include_path".to_string(), quoted));
    }
    pairs.push(("cgi.force_redirect".to_string(), "1".to_string()));

    let mut args = Vec::with_capacity(pairs.len());
    for (i, (k, v)) in pairs.iter().enumerate() {
        let suffix = if i + 1 < pairs.len() { " \\" } else { "" };
        args.push(format!(
            "    -d {}{suffix}",
            sh_quote(&format!("{k}={v}"), "shell word")?
        ));
    }
    let mut lines = vec![
        "#!/bin/sh".to_string(),
        format!(
            "# Managed by xPanel: PHP {version} (cgi-action) for {}. Regenerated on every config generation.",
            account.username
        ),
        format!("export TMPDIR={}", sh_quote(&iso.tmp_dir, "shell word")?),
        format!("exec {} \\", sh_quote(&bin, "shell word")?),
    ];
    lines.extend(args);
    Ok(RenderedFile {
        path: cgi_wrapper_path(&account.username, version, "cgi", os)?,
        content: format!("{}\n", lines.join("\n")),
        mode: 0o755,
    })
}

pub fn cgi_wrapper_dirs(
    account: &Account,
    settings: &ServerSettings,
    os: &XpanelOsProfile,
) -> Result<Vec<HostAction>> {
    assert_apache_engine(settings)?;
    Ok(vec![
        HostAction::EnsureDir {
            path: cgi_wrapper_root(os)?,
            mode: 0o755,
            owner: "root".to_string(),
            group: "root".to_string(),
        },
        HostAction::EnsureDir {
            path: cgi_wrapper_dir(&account.username, os)?,
            mode: 0o755,
            owner: "root".to_string(),
            group: "root".to_string(),
        },
    ])
}

pub fn required_apache_modules(
    settings: &ServerSettings,
    domains: &[Domain],
) -> Result<Vec<String>> {
    assert_apache_engine(settings)?;
    let mut mods: BTreeSet<&'static str> = [
        "mpm_prefork",
        "remoteip",
        "setenvif",
        "alias",
        "dir",
        "mime",
        "authz_core",
        "authz_host",
        "rewrite",
        "headers",
        "auth_basic",
        "authn_core",
        "authn_file",
        "authz_user",
        "status",
        "mpm_itk",
    ]
    .into_iter()
    .collect();
    for d in domains {
        if d.site_type != SiteType::Php {
            continue;
        }
        assert_handler_available(d.php.handler, Engine::Apache, settings.apache_mpm, true)?;
        if d.php.handler == PhpHandler::Fpm {
            mods.insert("proxy");
            mods.insert("proxy_fcgi");
        } else {
            mods.insert("actions");
            mods.insert("cgi");
        }
    }
    Ok(mods.into_iter().map(|s| s.to_string()).collect())
}

// ---- .htaccess isolation & PHP directive translation --------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HtaccessIsolationViolation {
    pub line: usize,
    pub directive: String,
    pub reason: String,
}

fn join_apache_logical_lines(content: &str) -> Vec<(usize, usize, String)> {
    let raw: Vec<&str> = content
        .split('\n')
        .map(|s| s.trim_end_matches('\r'))
        .collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < raw.len() {
        let start = i;
        let mut text = raw[i].to_string();
        while text.ends_with('\\') && i + 1 < raw.len() {
            text.pop();
            i += 1;
            text.push_str(raw[i]);
        }
        out.push((start, i, text.trim().to_string()));
        i += 1;
    }
    out
}

pub fn inspect_htaccess_isolation(
    account: &Account,
    htaccess_content: &str,
) -> Result<Vec<HtaccessIsolationViolation>> {
    assert_account(account)?;
    if htaccess_content.contains('\0') {
        return Err(invalid(
            ".htaccess",
            &htaccess_content.chars().take(64).collect::<String>(),
            "contains NUL bytes",
        ));
    }
    static ID_RE: OnceLock<Regex> = OnceLock::new();
    static PROXY_RE: OnceLock<Regex> = OnceLock::new();
    static REWRITE_P_RE: OnceLock<Regex> = OnceLock::new();
    static FORCED_DIR_RE: OnceLock<Regex> = OnceLock::new();

    let id_re = ID_RE.get_or_init(|| {
        Regex::new(
            r"(?i)^\s*(AssignUserId|SuexecUserGroup|MaxClientsVHost|LimitUIDRange|LimitGIDRange)\b",
        )
        .unwrap()
    });
    let proxy_re = PROXY_RE.get_or_init(|| {
        Regex::new(r"(?i)^\s*(SetHandler|AddHandler|AddType|ForceType|Action|ProxyPass|ProxyPassMatch|FcgidWrapper|ScriptAlias)\b(.*)$").unwrap()
    });
    let rw_re = REWRITE_P_RE
        .get_or_init(|| Regex::new(r"(?i)^\s*RewriteRule\b.*\s\[[^\]]*\bP\b[^\]]*\]").unwrap());
    let forced_re = FORCED_DIR_RE.get_or_init(|| {
        Regex::new(r"(?i)^(?:ProxyPass|ProxyPassMatch|FcgidWrapper|ScriptAlias|Action)$").unwrap()
    });

    let mut violations = Vec::new();
    let user = &account.username;
    let user_lower = user.to_ascii_lowercase();

    for (start_idx, _, text) in join_apache_logical_lines(htaccess_content) {
        let line = start_idx + 1;
        if text.is_empty() || text.starts_with('#') {
            continue;
        }
        if let Some(caps) = id_re.captures(&text) {
            let dir = caps[1].to_string();
            violations.push(HtaccessIsolationViolation {
                line,
                directive: dir.clone(),
                reason: format!("identity/MPM directive {dir} is forbidden in tenant .htaccess"),
            });
            continue;
        }
        if rw_re.is_match(&text) {
            violations.push(HtaccessIsolationViolation {
                line,
                directive: "RewriteRule [P]".to_string(),
                reason: "RewriteRule proxy flag [P] is forbidden in tenant .htaccess to prevent backend/socket bypass".to_string(),
            });
            continue;
        }
        if let Some(caps) = proxy_re.captures(&text) {
            let directive = &caps[1];
            let args = caps[2].trim();
            let lower_args = args.to_ascii_lowercase();
            if forced_re.is_match(directive)
                || lower_args.contains("proxy:")
                || lower_args.contains("fcgi://")
                || lower_args.contains("unix:")
                || lower_args.contains(".sock")
                || lower_args.contains("/run/")
            {
                let foreign = lower_args.contains("/run/xpanel-fpm/")
                    && !lower_args.contains(&format!("/run/xpanel-fpm/{user_lower}-"));
                violations.push(HtaccessIsolationViolation {
                    line,
                    directive: format!("{directive} {args}").trim().to_string(),
                    reason: if foreign {
                        format!(
                            "cross-tenant PHP-FPM socket reference in {directive} is forbidden (account {user})"
                        )
                    } else {
                        format!(
                            "custom proxy/socket/handler binding via {directive} is forbidden in tenant .htaccess"
                        )
                    },
                });
            }
        }
    }
    Ok(violations)
}

pub fn assert_htaccess_isolation<'a>(
    account: &Account,
    htaccess_content: &'a str,
) -> Result<&'a str> {
    let violations = inspect_htaccess_isolation(account, htaccess_content)?;
    if let Some(first) = violations.first() {
        return Err(invalid(
            ".htaccess",
            &first.directive,
            &format!("{} (line {})", first.reason, first.line),
        ));
    }
    Ok(htaccess_content)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DroppedLine {
    pub line: usize,
    pub text: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhpDirectiveTranslation {
    pub cleaned_htaccess: String,
    pub user_ini: BTreeMap<String, String>,
    pub moved: Vec<String>,
    pub dropped: Vec<DroppedLine>,
}

pub fn translate_php_directives(htaccess: &str) -> Result<PhpDirectiveTranslation> {
    if htaccess.len() > 1024 * 1024 {
        return Err(invalid(".htaccess", "", "is larger than 1 MiB"));
    }
    if htaccess.contains('\0') {
        return Err(invalid(".htaccess", "", "contains NUL bytes"));
    }
    let eol = if htaccess.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let physical: Vec<String> = htaccess
        .split('\n')
        .map(|s| s.trim_end_matches('\r').to_string())
        .collect();
    let mut kept: Vec<Option<String>> = physical.iter().cloned().map(Some).collect();
    let mut user_ini = BTreeMap::new();
    let mut moved = Vec::new();
    let mut dropped = Vec::new();

    static DIR_RE: OnceLock<Regex> = OnceLock::new();
    static HANDLER_RE: OnceLock<Regex> = OnceLock::new();
    static SUPHP_RE: OnceLock<Regex> = OnceLock::new();
    let dir_re = DIR_RE.get_or_init(|| {
        Regex::new(
            r"(?i)^\s*(php_value|php_flag|php_admin_value|php_admin_flag)\s+(\S+)(?:\s+(.*?))?\s*$",
        )
        .unwrap()
    });
    let handler_re = HANDLER_RE.get_or_init(|| {
        Regex::new(r"(?i)^\s*(?:AddHandler|AddType|SetHandler|ForceType)\s+(?:application/x-httpd-(?:ea-)?php|x-httpd-php|php\d*-script)").unwrap()
    });
    let suphp_re = SUPHP_RE.get_or_init(|| Regex::new(r"(?i)^\s*suPHP_\w+").unwrap());

    for (start, end, text) in join_apache_logical_lines(htaccess) {
        if let Some(caps) = dir_re.captures(&text) {
            let directive = caps[1].to_ascii_lowercase();
            let key = caps[2].to_string();
            let raw_val = caps.get(3).map(|m| m.as_str()).unwrap_or("");
            if directive.starts_with("php_admin") {
                for item in kept[start..=end].iter_mut() {
                    *item = None;
                }
                dropped.push(DroppedLine {
                    line: start + 1,
                    text: text.trim().to_string(),
                    reason: "php_admin_* is not allowed in .htaccess".to_string(),
                });
                continue;
            }
            let reason = if FORBIDDEN_PHP_DIRECTIVES.contains(&key.as_str())
                || key.starts_with("cgi.")
                || key.starts_with("fastcgi.")
            {
                Some(format!(
                    "{key} is managed by the server and cannot be set per site"
                ))
            } else {
                match php_ini_scope(&key) {
                    None => Some(format!("{key} is not a setting an account may change")),
                    Some(PhpIniScope::Pool) => Some(format!(
                        "{key} is read only at PHP startup; set it in the PHP settings of the domain"
                    )),
                    Some(PhpIniScope::User) => {
                        let trimmed = raw_val.trim();
                        let unquoted = if (trimmed.starts_with('"')
                            && trimmed.ends_with('"')
                            && trimmed.len() >= 2)
                            || (trimmed.starts_with('\'')
                                && trimmed.ends_with('\'')
                                && trimmed.len() >= 2)
                        {
                            &trimmed[1..trimmed.len() - 1]
                        } else {
                            trimmed
                        };
                        let normalized = if directive == "php_flag" {
                            match unquoted.to_ascii_lowercase().as_str() {
                                "on" | "1" | "true" | "yes" => Ok("On".to_string()),
                                "off" | "0" | "false" | "no" => Ok("Off".to_string()),
                                _ => Err(format!("php_flag {key} needs on/off")),
                            }
                        } else {
                            Ok(unquoted.to_string())
                        };
                        match normalized {
                            Err(msg) => Some(msg),
                            Ok(val_str) => {
                                let mut m = BTreeMap::new();
                                m.insert(key.clone(), val_str);
                                match sanitize_php_ini(&m, None) {
                                    Ok(clean) => {
                                        if let Some(cval) = clean.get(&key) {
                                            for item in kept[start..=end].iter_mut() {
                                                *item = None;
                                            }
                                            user_ini.insert(key.clone(), cval.clone());
                                            if !moved.contains(&key) {
                                                moved.push(key.clone());
                                            }
                                            None
                                        } else {
                                            Some(format!("{key} has no value"))
                                        }
                                    }
                                    Err(e) => Some(e.message),
                                }
                            }
                        }
                    }
                }
            };
            if let Some(r) = reason {
                for item in kept[start..=end].iter_mut() {
                    *item = None;
                }
                dropped.push(DroppedLine {
                    line: start + 1,
                    text: text.trim().to_string(),
                    reason: r,
                });
            }
            continue;
        }
        if handler_re.is_match(&text) {
            for item in kept[start..=end].iter_mut() {
                *item = None;
            }
            dropped.push(DroppedLine {
                line: start + 1,
                text: text.trim().to_string(),
                reason: "PHP handler mapping; the PHP version is chosen in xPanel".to_string(),
            });
        } else if suphp_re.is_match(&text) {
            for item in kept[start..=end].iter_mut() {
                *item = None;
            }
            dropped.push(DroppedLine {
                line: start + 1,
                text: text.trim().to_string(),
                reason: "mod_suphp is not loaded; suPHP rules are enforced by xPanel".to_string(),
            });
        }
    }

    // Collapse empty <IfModule>, <FilesMatch>, <Files> blocks
    static OPEN_RE: OnceLock<Regex> = OnceLock::new();
    static CLOSE_RE: OnceLock<Regex> = OnceLock::new();
    let open_re = OPEN_RE
        .get_or_init(|| Regex::new(r"(?i)^\s*<(IfModule|FilesMatch|Files)\b[^>]*>\s*$").unwrap());
    let close_re = CLOSE_RE
        .get_or_init(|| Regex::new(r"(?i)^\s*</(IfModule|FilesMatch|Files)\s*>\s*$").unwrap());
    loop {
        let mut changed = false;
        let idx: Vec<usize> = kept
            .iter()
            .enumerate()
            .filter_map(|(i, v)| v.as_ref().map(|_| i))
            .collect();
        for k in 0..idx.len() {
            let i = idx[k];
            if let Some(oc) = open_re.captures(kept[i].as_deref().unwrap()) {
                let mut j = k + 1;
                while j < idx.len() && kept[idx[j]].as_deref().unwrap().trim().is_empty() {
                    j += 1;
                }
                if j < idx.len()
                    && let Some(cc) = close_re.captures(kept[idx[j]].as_deref().unwrap())
                    && cc[1].eq_ignore_ascii_case(&oc[1])
                {
                    for &pos in &idx[k..=j] {
                        kept[pos] = None;
                    }
                    changed = true;
                    break;
                }
            }
        }
        if !changed {
            break;
        }
    }

    let cleaned: Vec<String> = kept.into_iter().flatten().collect();
    Ok(PhpDirectiveTranslation {
        cleaned_htaccess: cleaned.join(eol),
        user_ini,
        moved,
        dropped,
    })
}

// ---- OpenLiteSpeed ------------------------------------------------------------------------------

pub fn assert_ols_engine(settings: &ServerSettings) -> Result<()> {
    if settings.engine != Engine::Openlitespeed {
        return Err(XpanelError::new(
            ErrorCode::EngineUnavailable,
            "OpenLiteSpeed configuration requested while Apache is the engine",
        ));
    }
    Ok(())
}

fn ols_kv(k: &str, v: &str) -> Result<String> {
    let val = ols_value(v, k)?;
    Ok(format!("{k:<24}{val}"))
}

fn ols_block(head: &str, body: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(body.len() + 2);
    out.push(format!("{head} {{"));
    for l in body {
        if l.is_empty() {
            out.push(String::new());
        } else {
            out.push(format!("  {l}"));
        }
    }
    out.push("}".to_string());
    out
}

pub fn lsphp_app_name(user: &str, version: &str) -> Result<String> {
    let u = validate_username(user)?;
    let tag = assert_php_version(version)?.replace('.', "");
    Ok(format!("lsphp-{u}-{tag}"))
}

pub fn lsphp_socket(user: &str, version: &str) -> Result<String> {
    let u = validate_username(user)?;
    let tag = assert_php_version(version)?.replace('.', "");
    Ok(format!("uds://tmp/lshttpd/xpanel-{u}-{tag}.sock"))
}

pub fn error_level_value(expr: &str) -> Result<String> {
    static INT_RE: OnceLock<Regex> = OnceLock::new();
    if INT_RE
        .get_or_init(|| Regex::new(r"^-?\d+$").unwrap())
        .is_match(expr)
    {
        return Ok(expr.to_string());
    }
    let lookup = |name: &str| -> Option<i64> {
        match name {
            "E_ERROR" => Some(1),
            "E_WARNING" => Some(2),
            "E_PARSE" => Some(4),
            "E_NOTICE" => Some(8),
            "E_CORE_ERROR" => Some(16),
            "E_CORE_WARNING" => Some(32),
            "E_COMPILE_ERROR" => Some(64),
            "E_COMPILE_WARNING" => Some(128),
            "E_USER_ERROR" => Some(256),
            "E_USER_WARNING" => Some(512),
            "E_USER_NOTICE" => Some(1024),
            "E_STRICT" => Some(2048),
            "E_RECOVERABLE_ERROR" => Some(4096),
            "E_DEPRECATED" => Some(8192),
            "E_USER_DEPRECATED" => Some(16384),
            "E_ALL" => Some(32767),
            _ => None,
        }
    };
    let eval_term = |t: &str| -> Result<i64> {
        let t = t.trim();
        let (neg, name) = match t.strip_prefix('~') {
            Some(r) => (true, r.trim()),
            None => (false, t),
        };
        let n = if !name.is_empty() && name.bytes().all(|b| b.is_ascii_digit()) {
            name.parse::<i64>().ok()
        } else {
            lookup(name)
        }
        .ok_or_else(|| invalid("error_reporting", expr, &format!("unknown constant {name}")))?;
        Ok(if neg { !n } else { n })
    };

    let mut ops = Vec::new();
    let mut terms = Vec::new();
    let mut start = 0usize;
    for (idx, ch) in expr.char_indices() {
        if matches!(ch, '&' | '|' | '^') {
            terms.push(&expr[start..idx]);
            ops.push(ch);
            start = idx + 1;
        }
    }
    terms.push(&expr[start..]);
    let mut acc = eval_term(terms[0])?;
    for (i, op) in ops.iter().enumerate() {
        let n = eval_term(terms[i + 1])?;
        acc = match op {
            '&' => acc & n,
            '|' => acc | n,
            _ => acc ^ n,
        };
    }
    Ok(acc.to_string())
}

#[derive(Debug, Clone, Default)]
pub struct OlsPhpOptions {
    pub isolation: PhpIsolationOptions,
    pub worker_cap: Option<Limit>,
    pub now_ms: Option<i64>,
    pub page_scope: Option<String>,
}

pub fn render_ols_ext_processor(
    account: &Account,
    php: &PhpSettings,
    settings: &ServerSettings,
    os: &XpanelOsProfile,
    opts: &OlsPhpOptions,
) -> Result<String> {
    assert_ols_engine(settings)?;
    assert_account(account)?;
    assert_handler_available(
        php.handler,
        Engine::Openlitespeed,
        ApacheMpm::Prefork,
        false,
    )?;
    let w = validate_fpm(&php.fpm, opts.worker_cap.unwrap_or(Limit::Unlimited))?;
    let user = &account.username;
    let iso = php_isolation(account, os, &php.version, &opts.isolation)?;
    let lsphp_bin = os.lsphp_binary(&php.version)?;
    let max_req = if w.max_requests == 0 {
        10_000
    } else {
        w.max_requests
    };

    let body = vec![
        ols_kv("type", "lsapi")?,
        ols_kv("address", &lsphp_socket(user, &php.version)?)?,
        ols_kv("maxConns", &w.max_children.to_string())?,
        ols_kv("env", &format!("PHP_LSAPI_CHILDREN={}", w.max_children))?,
        ols_kv("env", &format!("PHP_LSAPI_MAX_REQUESTS={max_req}"))?,
        ols_kv(
            "env",
            &format!("LSAPI_MAX_IDLE={}", w.process_idle_timeout_sec),
        )?,
        ols_kv("env", &format!("TMPDIR={}", iso.tmp_dir))?,
        ols_kv("initTimeout", "60")?,
        ols_kv("retryTimeout", "0")?,
        ols_kv("persistConn", "1")?,
        ols_kv("respBuffer", "0")?,
        ols_kv("autoStart", "2")?,
        ols_kv("path", &lsphp_bin)?,
        ols_kv("backlog", "100")?,
        ols_kv("instances", "1")?,
        ols_kv("extUser", user)?,
        ols_kv("extGroup", user)?,
        ols_kv("priority", "0")?,
    ];
    let head = format!("extprocessor {}", lsphp_app_name(user, &php.version)?);
    Ok(format!("{}\n", ols_block(&head, &body).join("\n")))
}

#[derive(Debug, Clone)]
pub struct OlsListenerMap {
    pub vhost: String,
    pub names: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct OlsVhost {
    pub server: String,
    pub vhconf: RenderedFile,
    pub map: OlsListenerMap,
}

#[derive(Debug, Clone)]
pub struct OlsAccountRender {
    pub server: String,
    pub vhconfs: Vec<RenderedFile>,
    pub maps: Vec<OlsListenerMap>,
}

fn ols_quoted_ini(k: &str, v: &str) -> Result<String> {
    let raw = if v.starts_with('"') && v.ends_with('"') && v.len() >= 2 {
        &v[1..v.len() - 1]
    } else {
        v
    };
    let val = if k == "error_reporting" {
        error_level_value(raw)?
    } else {
        raw.to_string()
    };
    Ok(format!("\"{}\"", ols_value(&val, k)?))
}

fn ols_render_group(
    account: &Account,
    g: &SiteGroup,
    os: &XpanelOsProfile,
    opts: &OlsPhpOptions,
) -> Result<OlsVhost> {
    let name = &g.main.name;
    let ols_root = assert_safe_abs_path(&os.paths.ols_root, "OpenLiteSpeed root")?;
    let conf_path = format!("{ols_root}/conf/vhosts/{name}/vhconf.conf");
    let suspended = site_mode(account, &g.main, opts.now_ms) == SiteMode::Suspended;
    let vh_root = if suspended {
        account_page_dir(AccountPageKind::Suspended, opts.page_scope.as_deref())?
    } else {
        account.home.clone()
    };
    let server = ols_block(
        &format!("virtualhost {name}"),
        &[
            ols_kv("vhRoot", &vh_root)?,
            ols_kv("configFile", &conf_path)?,
            ols_kv("allowSymbolLink", "2")?,
            ols_kv("enableScript", "1")?,
            ols_kv("restrained", "1")?,
            ols_kv("setUIDMode", "2")?,
        ],
    );

    let d = &g.main;
    let mode = site_mode(account, d, opts.now_ms);
    let mut names_kv = vec![ols_kv("vhDomain", &d.name)?];
    let mut aliases: Vec<&str> = g.names[1..].iter().map(String::as_str).collect();
    aliases.extend(g.wildcards.iter().map(String::as_str));
    if !aliases.is_empty() {
        names_kv.push(ols_kv("vhAliases", &aliases.join(", "))?);
    }

    let mut vh_body = Vec::new();
    if mode == SiteMode::Suspended {
        vh_body.push(ols_kv(
            "docRoot",
            &account_page_dir(AccountPageKind::Suspended, opts.page_scope.as_deref())?,
        )?);
        vh_body.extend(names_kv);
        vh_body.extend(ols_block(
            "rewrite",
            &[
                ols_kv("enable", "1")?,
                ols_kv("autoLoadHtaccess", "0")?,
                "rules                   <<<END_rules".to_string(),
                "RewriteRule ^(?!index\\.html$) /index.html [R=302,L]".to_string(),
                "END_rules".to_string(),
            ],
        ));
    } else if mode == SiteMode::Redirect
        && let Some(redir) = d.redirect.as_ref().filter(|r| r.keep_path)
    {
        vh_body.push(ols_kv("docRoot", &d.doc_root)?);
        vh_body.extend(names_kv);
        // The target holds no space, `$` or `%` (validated), so it is read as written.
        vh_body.extend(ols_block(
            "rewrite",
            &[
                ols_kv("enable", "1")?,
                ols_kv("autoLoadHtaccess", "0")?,
                "rules                   <<<END_rules".to_string(),
                format!(
                    "RewriteRule ^/?(.*)$ {}/$1 [R={},L]",
                    redir.to.trim_end_matches('/'),
                    redir.code
                ),
                "END_rules".to_string(),
            ],
        ));
    } else if mode == SiteMode::Redirect
        && let Some(redir) = d.redirect.as_ref()
    {
        vh_body.push(ols_kv("docRoot", &d.doc_root)?);
        vh_body.extend(names_kv);
        vh_body.extend(ols_block(
            "context /",
            &[
                ols_kv("type", "redirect")?,
                ols_kv("uri", "/")?,
                ols_kv("externalRedirect", "1")?,
                ols_kv("statusCode", &redir.code.to_string())?,
                ols_kv("location", &redir.to)?,
            ],
        ));
    } else {
        vh_body.push(ols_kv("docRoot", &d.doc_root)?);
        vh_body.extend(names_kv);
        vh_body.push(ols_kv("enableGzip", "1")?);
        let idx_str = match (&d.index_files, mode == SiteMode::Upstream) {
            (Some(idx), false) => validate_domain_index_files(idx)?.join(", "),
            _ => "index.php, index.html, index.htm".to_string(),
        };
        vh_body.extend(ols_block(
            "index",
            &[ols_kv("useServer", "0")?, ols_kv("indexFiles", &idx_str)?],
        ));
        vh_body.extend(ols_block(
            "rewrite",
            &[ols_kv("enable", "1")?, ols_kv("autoLoadHtaccess", "1")?],
        ));
        if mode == SiteMode::Upstream || d.site_type != SiteType::Php {
            vh_body.push(format!("# {:?} site: no PHP handler", d.site_type));
        } else {
            assert_handler_available(
                d.php.handler,
                Engine::Openlitespeed,
                ApacheMpm::Prefork,
                false,
            )?;
            vh_body.extend(ols_block(
                "scripthandler",
                &[ols_kv(
                    "add",
                    &format!(
                        "lsapi:{} php",
                        lsphp_app_name(&account.username, &d.php.version)?
                    ),
                )?],
            ));
            let iso = php_isolation(account, os, &d.php.version, &opts.isolation)?;
            let ini = ini_entries(&d.php.ini, None)?;
            let mut php_ov = Vec::new();
            for (k, v) in iso.admin.into_iter().chain(ini.pool) {
                php_ov.push(format!("php_admin_value {k} {}", ols_quoted_ini(&k, &v)?));
            }
            for (k, v) in ini.user {
                php_ov.push(format!("php_value {k} {}", ols_quoted_ini(&k, &v)?));
            }
            if let Some(path) = &iso.include_path {
                php_ov.push(format!(
                    "php_value include_path {}",
                    ols_quoted_ini("include_path", path)?
                ));
            }
            vh_body.extend(ols_block("phpIniOverride", &php_ov));
        }
    }

    let mut vh_lines = vec![format!(
        "# Managed by xPanel: {name} (account {})",
        account.username
    )];
    vh_lines.extend(vh_body);
    let mut map_names = g.names.clone();
    map_names.extend(g.wildcards.iter().cloned());
    Ok(OlsVhost {
        server: format!("{}\n", server.join("\n")),
        vhconf: RenderedFile {
            path: conf_path,
            content: format!("{}\n", vh_lines.join("\n")),
            mode: 0o644,
        },
        map: OlsListenerMap {
            vhost: name.clone(),
            names: map_names,
        },
    })
}

pub fn render_ols_vhost(
    account: &Account,
    domain: &Domain,
    aliases: &[Domain],
    settings: &ServerSettings,
    os: &XpanelOsProfile,
    opts: &OlsPhpOptions,
) -> Result<OlsVhost> {
    assert_ols_engine(settings)?;
    let mut all = vec![domain.clone()];
    all.extend(aliases.iter().cloned());
    let groups = group_sites(account, &all)?;
    if groups.len() != 1 || groups[0].main.id != domain.id {
        return Err(XpanelError::new(
            ErrorCode::Validation,
            format!("aliases must all be plain aliases of {}", domain.name),
        ));
    }
    ols_render_group(account, &groups[0], os, opts)
}

pub fn render_ols_account(
    account: &Account,
    domains: &[Domain],
    settings: &ServerSettings,
    os: &XpanelOsProfile,
    opts: &OlsPhpOptions,
) -> Result<OlsAccountRender> {
    assert_ols_engine(settings)?;
    let groups = group_sites(account, domains)?;
    let mut vhosts = Vec::with_capacity(groups.len());
    let mut apps: BTreeMap<String, &PhpSettings> = BTreeMap::new();
    for g in &groups {
        vhosts.push(ols_render_group(account, g, os, opts)?);
        let d = &g.main;
        if d.site_type == SiteType::Php
            && site_mode(account, d, opts.now_ms) == SiteMode::Backend
            && !apps.contains_key(&d.php.version)
        {
            apps.insert(d.php.version.clone(), &d.php);
        }
    }
    let mut procs = Vec::with_capacity(apps.len());
    for php in apps.values() {
        procs.push(render_ols_ext_processor(account, php, settings, os, opts)?);
    }
    let mut server_parts = vec![format!("# Managed by xPanel: account {}", account.username)];
    server_parts.extend(procs);
    server_parts.extend(vhosts.iter().map(|v| v.server.clone()));
    Ok(OlsAccountRender {
        server: server_parts.join("\n"),
        vhconfs: vhosts.iter().map(|v| v.vhconf.clone()).collect(),
        maps: vhosts.into_iter().map(|v| v.map).collect(),
    })
}

pub fn render_ols_listener(settings: &ServerSettings, maps: &[OlsListenerMap]) -> Result<String> {
    assert_ols_engine(settings)?;
    let port = assert_backend_port(settings)?;
    let mut vhosts = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let mut lines = vec![
        ols_kv("address", &format!("127.0.0.1:{port}"))?,
        ols_kv("secure", "0")?,
    ];
    for m in maps {
        let vhost = assert_domain_name(&m.vhost, "OpenLiteSpeed vhost name")?;
        if !vhosts.insert(vhost.clone()) {
            return Err(invalid(
                "OpenLiteSpeed vhost name",
                &vhost,
                "is declared twice",
            ));
        }
        if m.names.is_empty() {
            return Err(invalid("listener map", &vhost, "needs at least one name"));
        }
        let mut clean_names = Vec::with_capacity(m.names.len());
        for raw in &m.names {
            let n = assert_served_name(raw, "server name")?;
            if !seen.insert(n.clone()) {
                return Err(invalid(
                    "server name",
                    &n,
                    "is mapped to more than one vhost",
                ));
            }
            clean_names.push(n);
        }
        lines.push(ols_kv(
            "map",
            &format!("{vhost} {}", clean_names.join(", ")),
        )?);
    }
    Ok(format!(
        "{}\n",
        ols_block("listener xpanel-backend", &lines).join("\n")
    ))
}

pub fn render_ols_server_base(settings: &ServerSettings, os: &XpanelOsProfile) -> Result<String> {
    assert_ols_engine(settings)?;
    // The unprivileged identity the OpenLiteSpeed packages run their workers as.
    let group = match os.family {
        OsFamily::Debian => "nogroup",
        OsFamily::Rhel => "nobody",
    };
    let mut lines = vec![
        "# Managed by xPanel: OpenLiteSpeed behind the Nginx edge".to_string(),
        ols_kv("user", "nobody")?,
        ols_kv("group", group)?,
        ols_kv("useIpInProxyHeader", "2")?,
    ];
    lines.extend(ols_block(
        "accessControl",
        &[ols_kv("allow", "ALL, 127.0.0.1T, ::1T")?],
    ));
    Ok(format!("{}\n", lines.join("\n")))
}

/// `httpd_config.conf`: the server base, the loopback listener mapping every account site, and
/// each account's lsphp processors and virtual hosts. It replaces the packaged file, so the
/// sample listener and vhost of the package never serve.
pub fn render_ols_server_config(
    settings: &ServerSettings,
    os: &XpanelOsProfile,
    accounts: &[OlsAccountRender],
) -> Result<RenderedFile> {
    let ols_root = assert_safe_abs_path(&os.paths.ols_root, "OpenLiteSpeed root")?;
    let maps: Vec<OlsListenerMap> = accounts.iter().flat_map(|a| a.maps.clone()).collect();
    let mut parts = vec![render_ols_server_base(settings, os)?.trim_end().to_string()];
    if !maps.is_empty() {
        parts.push(render_ols_listener(settings, &maps)?.trim_end().to_string());
    }
    parts.extend(accounts.iter().map(|a| a.server.trim_end().to_string()));
    Ok(RenderedFile {
        path: format!("{ols_root}/conf/httpd_config.conf"),
        content: format!("{}\n", parts.join("\n\n")),
        mode: 0o644,
    })
}

/// `lshttpd -t` loads the whole server configuration and exits non-zero on any error.
pub fn ols_config_test(os: &XpanelOsProfile) -> Result<ConfigTest> {
    let ols_root = assert_safe_abs_path(&os.paths.ols_root, "OpenLiteSpeed root")?;
    Ok(ConfigTest {
        name: "openlitespeed".to_string(),
        argv: vec![format!("{ols_root}/bin/lshttpd"), "-t".to_string()],
    })
}

// ---- Concrete `ServiceConfigRenderer` -----------------------------------------------------------

#[derive(Debug, Clone, Copy, Default)]
pub struct XpanelServiceConfigRenderer;

impl crate::ServiceConfigRenderer for XpanelServiceConfigRenderer {
    fn render_web_config(
        &self,
        os: &SupportedOs,
        opts: &InstallOptions,
    ) -> Result<Vec<RenderedFile>> {
        let profile = profile_for_supported_os(os)?;
        install_files(&profile, opts, None)
    }
}

#[cfg(test)]
mod ols_tests {
    use super::*;
    use crate::SupportedOsId;
    use crate::types::{AccountRenderExt, DomainRedirect, FpmSettings};
    use xpanel_core::{AccountStatus, DomainKind, ShellAccess};

    fn debian() -> XpanelOsProfile {
        profile_for_supported_os(&SupportedOs {
            family: OsFamily::Debian,
            id: SupportedOsId::Ubuntu,
            version_id: "24.04".to_string(),
            major: 24,
            codename: "noble".to_string(),
        })
        .unwrap()
    }

    #[test]
    fn nginx_starts_with_the_open_file_limit_it_asks_for() {
        let mut s = settings(Engine::Apache);
        s.nginx.worker_rlimit_nofile = 16384;
        let f = crate::web::nginx_limits_dropin(&s).unwrap();
        assert_eq!(
            f.path,
            "/etc/systemd/system/nginx.service.d/90-xpanel-limits.conf"
        );
        assert!(
            f.content.contains("[Service]\nLimitNOFILE=16384\n"),
            "{}",
            f.content
        );
    }

    #[test]
    fn the_stock_awstats_jobs_are_emptied_on_each_family() {
        let rocky = profile_for_supported_os(&SupportedOs {
            family: OsFamily::Rhel,
            id: SupportedOsId::Rocky,
            version_id: "9.5".to_string(),
            major: 9,
            codename: String::new(),
        })
        .unwrap();
        for (profile, paths) in [
            (
                debian(),
                [
                    "/etc/cron.d/awstats",
                    "/etc/logrotate.d/httpd-prerotate/awstats",
                ],
            ),
            (
                rocky,
                ["/etc/httpd/conf.d/awstats.conf", "/etc/cron.hourly/awstats"],
            ),
        ] {
            let files = crate::profiles::stock_awstats_files(&profile).unwrap();
            let got: Vec<_> = files.iter().map(|f| f.path.as_str()).collect();
            assert_eq!(got, paths);
            for f in &files {
                assert!(
                    !f.content.contains("update.sh") && !f.content.contains("awstats_updateall")
                );
                if f.content.starts_with("#!") {
                    assert_eq!(f.mode, 0o755);
                    assert!(f.content.ends_with("exit 0\n"));
                }
            }
        }
    }

    fn settings(engine: Engine) -> ServerSettings {
        ServerSettings {
            hostname: "srv.example.test".to_string(),
            nameservers: vec!["ns1.example.test".to_string()],
            admin_email: "ops@example.test".to_string(),
            engine,
            apache_mpm: ApacheMpm::Itk,
            panel_port: 2087,
            ssh_port: 22,
            nginx: Default::default(),
            apache: Default::default(),
            backend_port: 8080,
            backend_tls_port: 8443,
            default_site: None,
            default_php_version: None,
            php_function_exceptions: None,
            php_ini: None,
            php_pool_defaults: None,
            web: None,
            ftp: None,
            ssh: None,
            default_ttl: None,
            host_tuning: None,
        }
    }

    fn alice() -> Account {
        Account {
            id: "acc_1".to_string(),
            username: "alice".to_string(),
            uid: 1001,
            gid: 1001,
            home: "/home/alice".to_string(),
            primary_domain: "example.com".to_string(),
            plan_id: "plan_1".to_string(),
            owner_id: None,
            status: AccountStatus::Active,
            suspend_reason: None,
            contact_email: "alice@example.com".to_string(),
            ipv4: "192.0.2.10".to_string(),
            ipv6: None,
            shell: ShellAccess::None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn the_fpm_master_logs_into_the_accounts_own_log_folder() {
        let master = render_fpm_master(&alice(), "8.3", &debian()).unwrap();
        assert!(
            master
                .content
                .contains("\nerror_log = /var/log/xpanel/accounts/alice/php-fpm/8.3.error.log\n")
        );
        let dirs: Vec<(String, u32, String)> = fpm_instance_dirs(&alice(), "8.3")
            .unwrap()
            .into_iter()
            .filter_map(|a| match a {
                HostAction::EnsureDir {
                    path, mode, owner, ..
                } => Some((path, mode, owner)),
                _ => None,
            })
            .collect();
        assert!(dirs.contains(&(
            "/var/log/xpanel/accounts/alice/php-fpm".to_string(),
            0o750,
            "alice".to_string()
        )));
        assert!(
            !dirs
                .iter()
                .any(|d| d.0.starts_with("/var/log/xpanel/php-fpm"))
        );
    }

    fn domain(id: &str, name: &str, kind: DomainKind, root: &str, version: &str) -> Domain {
        Domain {
            id: id.to_string(),
            account_id: "acc_1".to_string(),
            name: name.to_string(),
            kind,
            parent_id: None,
            doc_root: root.to_string(),
            site_type: SiteType::Php,
            upstream: None,
            redirect: None,
            php: PhpSettings {
                version: version.to_string(),
                handler: PhpHandler::Lsphp,
                fpm: FpmSettings {
                    max_children: 4,
                    ..Default::default()
                },
                ini: BTreeMap::from([("memory_limit".to_string(), "256M".to_string())]),
            },
            wildcard: false,
            certificate_id: None,
            suspended: false,
            expires_at: None,
            path_quota_mb: Limit::Unlimited,
            index_files: None,
            ipv4: None,
            ipv6: None,
            proxy: None,
            force_https: None,
            site: None,
        }
    }

    fn account_render() -> OlsAccountRender {
        let domains = [
            domain(
                "d1",
                "example.com",
                DomainKind::Primary,
                "/home/alice/public_html",
                "8.3",
            ),
            domain(
                "d2",
                "old.example",
                DomainKind::Addon,
                "/home/alice/old",
                "7.4",
            ),
        ];
        render_ols_account(
            &alice(),
            &domains,
            &settings(Engine::Openlitespeed),
            &debian(),
            &OlsPhpOptions::default(),
        )
        .unwrap()
    }

    #[test]
    fn the_server_config_maps_each_site_on_loopback_and_runs_lsphp_as_the_account() {
        let os = debian();
        let file =
            render_ols_server_config(&settings(Engine::Openlitespeed), &os, &[account_render()])
                .unwrap();
        assert_eq!(file.path, "/usr/local/lsws/conf/httpd_config.conf");
        assert_eq!(file.mode, 0o644);
        let processor = |tag: &str| {
            format!(
                "extprocessor lsphp-alice-{tag} {{
  type                    lsapi
  address                 uds://tmp/lshttpd/xpanel-alice-{tag}.sock
  maxConns                4
  env                     PHP_LSAPI_CHILDREN=4
  env                     PHP_LSAPI_MAX_REQUESTS=500
  env                     LSAPI_MAX_IDLE=10
  env                     TMPDIR=/home/alice/tmp
  initTimeout             60
  retryTimeout            0
  persistConn             1
  respBuffer              0
  autoStart               2
  path                    /usr/local/lsws/lsphp{tag}/bin/lsphp
  backlog                 100
  instances               1
  extUser                 alice
  extGroup                alice
  priority                0
}}
"
            )
        };
        let vhost = |name: &str| {
            format!(
                "virtualhost {name} {{
  vhRoot                  /home/alice
  configFile              /usr/local/lsws/conf/vhosts/{name}/vhconf.conf
  allowSymbolLink         2
  enableScript            1
  restrained              1
  setUIDMode              2
}}
"
            )
        };
        let expected = format!(
            "# Managed by xPanel: OpenLiteSpeed behind the Nginx edge
user                    nobody
group                   nogroup
useIpInProxyHeader      2
accessControl {{
  allow                   ALL, 127.0.0.1T, ::1T
}}

listener xpanel-backend {{
  address                 127.0.0.1:8080
  secure                  0
  map                     example.com example.com, www.example.com
  map                     old.example old.example, www.old.example
}}

# Managed by xPanel: account alice
{}
{}
{}
{}",
            processor("74"),
            processor("83"),
            vhost("example.com"),
            vhost("old.example"),
        );
        assert_eq!(file.content, expected);
        // A server without sites keeps the base and no listener.
        let empty = render_ols_server_config(&settings(Engine::Openlitespeed), &os, &[]).unwrap();
        assert!(!empty.content.contains("listener"));
        assert_eq!(
            ols_config_test(&os).unwrap().argv,
            ["/usr/local/lsws/bin/lshttpd", "-t"]
        );
    }

    #[test]
    fn a_redirect_that_keeps_the_path_adds_it_on_every_web_server() {
        let site = |keep_path| {
            let mut d = domain(
                "d1",
                "old.example",
                DomainKind::Primary,
                "/home/alice/public_html",
                "8.3",
            );
            d.redirect = Some(DomainRedirect {
                to: "https://new.example/".to_string(),
                code: 301,
                keep_path,
            });
            d
        };
        // Apache and nginx serve PHP through FPM; lsphp is OpenLiteSpeed's.
        let fpm = |keep_path| {
            let mut d = site(keep_path);
            d.php.handler = PhpHandler::Fpm;
            d
        };
        let apache = |keep_path| {
            render_apache_vhosts(
                &alice(),
                &[fpm(keep_path)],
                &settings(Engine::Apache),
                &debian(),
                &ApacheVhostOptions::default(),
            )
            .unwrap()[0]
                .content
                .clone()
        };
        let ols = |keep_path| {
            render_ols_account(
                &alice(),
                &[site(keep_path)],
                &settings(Engine::Openlitespeed),
                &debian(),
                &OlsPhpOptions::default(),
            )
            .unwrap()
            .vhconfs[0]
                .content
                .clone()
        };
        let nginx = |keep_path| {
            crate::web::render_nginx_site(
                &AccountRenderExt {
                    account: alice(),
                    bandwidth_limited_month: None,
                    extra_ips: Vec::new(),
                },
                &[fpm(keep_path)],
                &settings(Engine::Apache),
                &[],
                &crate::web::NginxSiteOptions::default(),
            )
            .unwrap()
        };
        let has = |text: &str, line: &str| text.lines().any(|l| l.trim() == line);
        assert!(has(
            &apache(true),
            r#"Redirect 301 "/" "https://new.example/""#
        ));
        assert!(has(
            &apache(false),
            r#"RedirectMatch 301 "^/" "https://new.example/""#
        ));
        assert!(has(
            &ols(true),
            "RewriteRule ^/?(.*)$ https://new.example/$1 [R=301,L]"
        ));
        assert!(!ols(true).contains("context /"));
        assert!(has(
            &ols(false),
            "location                https://new.example/"
        ));
        assert!(has(
            &nginx(true),
            r#"return 301 "https://new.example$request_uri";"#
        ));
        assert!(has(&nginx(false), r#"return 301 "https://new.example/";"#));
        // A target with a query cannot take the path after it.
        let mut bad = site(true);
        bad.redirect.as_mut().unwrap().to = "https://new.example/?from=old".to_string();
        assert!(crate::validate::assert_domain_belongs(&alice(), &bad).is_err());
    }

    #[test]
    fn each_vhconf_serves_the_docroot_through_the_account_lsphp_processor() {
        let r = account_render();
        let main = &r.vhconfs[0];
        assert_eq!(
            main.path,
            "/usr/local/lsws/conf/vhosts/example.com/vhconf.conf"
        );
        let c = &main.content;
        assert!(c.starts_with("# Managed by xPanel: example.com (account alice)\n"));
        for line in [
            "docRoot                 /home/alice/public_html",
            "vhDomain                example.com",
            "vhAliases               www.example.com",
            "  add                     lsapi:lsphp-alice-83 php",
            "  php_admin_value open_basedir \"/home/alice:/home/alice/tmp\"",
            "  php_value memory_limit \"256M\"",
            "  autoLoadHtaccess        1",
        ] {
            assert!(c.lines().any(|l| l == line), "{line} missing in\n{c}");
        }
        assert!(
            r.vhconfs[1]
                .content
                .contains("add                     lsapi:lsphp-alice-74 php")
        );
    }

    #[test]
    fn only_the_sites_of_a_php_version_with_pear_packages_read_them() {
        let opts = OlsPhpOptions {
            isolation: PhpIsolationOptions {
                pear_versions: BTreeSet::from(["8.3".to_owned()]),
                ..PhpIsolationOptions::default()
            },
            ..OlsPhpOptions::default()
        };
        let domains = [
            domain(
                "d1",
                "example.com",
                DomainKind::Primary,
                "/home/alice/public_html",
                "8.3",
            ),
            domain(
                "d2",
                "old.example",
                DomainKind::Addon,
                "/home/alice/old.example",
                "7.4",
            ),
        ];
        let server = settings(Engine::Openlitespeed);
        let r = render_ols_account(&alice(), &domains, &server, &debian(), &opts).unwrap();
        let library = "/usr/share/xpanel/pear/8.3/php";
        for line in [
            format!("php_admin_value open_basedir \"/home/alice:/home/alice/tmp:{library}\""),
            format!("php_value include_path \".:{library}\""),
        ] {
            assert!(
                r.vhconfs[0].content.contains(&line),
                "{}",
                r.vhconfs[0].content
            );
        }
        assert!(!r.vhconfs[1].content.contains("/pear/"));
        assert!(!r.vhconfs[1].content.contains("include_path"));

        let mut php = domains[0].php.clone();
        php.handler = PhpHandler::Fpm;
        let fpm = FpmPoolOptions {
            isolation: opts.isolation,
            ..FpmPoolOptions::default()
        };
        let pool = render_fpm_pool(&alice(), &php, &debian(), &fpm);
        let pool = pool.unwrap().content;
        assert!(
            pool.contains(&format!("php_value[include_path] = .:{library}\n")),
            "{pool}"
        );
    }

    #[test]
    fn fpm_files_render_for_the_oldest_and_newest_php_with_directives_each_one_knows() {
        // Each of these stops an older php-fpm at start: 7.3 added the first, 8.x the rest.
        let newer_only = [
            "decorate_workers_output",
            "log_limit",
            "log_buffering",
            "process.dumpable",
            "pm.max_spawn_rate",
            "pm.status_listen",
        ];
        for version in ["5.6", "7.0", "7.4", "8.5", "8.6"] {
            let mut php = domain(
                "d1",
                "example.com",
                DomainKind::Primary,
                "/home/alice/x",
                version,
            )
            .php;
            php.handler = PhpHandler::Fpm;
            let pool = render_fpm_pool(&alice(), &php, &debian(), &FpmPoolOptions::default())
                .unwrap()
                .content;
            let master = render_fpm_master(&alice(), version, &debian())
                .unwrap()
                .content;
            assert!(pool.contains(&format!("PHP {version} pool")), "{pool}");
            for directive in newer_only {
                assert!(!pool.contains(directive), "{version}: {directive}");
                assert!(!master.contains(directive), "{version}: {directive}");
            }
            // opcache is built in from 8.5 and a package before; no rendered file loads it.
            assert!(!pool.contains("zend_extension"), "{version}");
            assert!(!master.contains("zend_extension"), "{version}");
        }
        assert!(render_fpm_master(&alice(), "9.0", &debian()).is_err());
    }

    #[test]
    fn the_renderers_refuse_the_apache_engine_and_apache_handlers() {
        let os = debian();
        let apache = settings(Engine::Apache);
        assert_eq!(
            render_ols_server_config(&apache, &os, &[])
                .unwrap_err()
                .code,
            ErrorCode::EngineUnavailable
        );
        let mut fpm = domain(
            "d1",
            "example.com",
            DomainKind::Primary,
            "/home/alice/public_html",
            "8.3",
        );
        fpm.php.handler = PhpHandler::Fpm;
        let err = render_ols_account(
            &alice(),
            &[fpm],
            &settings(Engine::Openlitespeed),
            &os,
            &OlsPhpOptions::default(),
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::EngineUnavailable);
        // A name that would close the block is refused before it reaches the listener.
        let bad = OlsListenerMap {
            vhost: "a.example".to_string(),
            names: vec!["a.example, evil.example".to_string()],
        };
        assert_eq!(
            render_ols_listener(&settings(Engine::Openlitespeed), &[bad])
                .unwrap_err()
                .code,
            ErrorCode::Validation
        );
    }

    #[test]
    fn the_installer_names_the_missing_litespeed_repository() {
        let opts = InstallOptions {
            engine: Engine::Openlitespeed,
            php_versions: vec!["8.3".to_string()],
            with_mail: false,
            with_dns: false,
            with_ftp: false,
            apache_mpm: None,
            with_mod_security: None,
        };
        let err = crate::profiles::install_plan(&debian(), &opts, None).unwrap_err();
        assert_eq!(err.code, ErrorCode::EngineUnavailable);
        assert_eq!(err.detail["reason"], "host_gated");
        assert!(err.message.contains("LiteSpeed repository"));
    }
}
