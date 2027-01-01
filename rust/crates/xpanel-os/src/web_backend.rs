//! Backend web & PHP configuration renderers: Apache (`mpm_itk`), OpenLiteSpeed (`lsphp`),
//! PHP-FPM per-account pools/masters, `.user.ini`, and `.htaccess` isolation/translation.

use regex::Regex;
use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use std::sync::OnceLock;
use xpanel_core::telemetry::BYTES_PER_MB;
use xpanel_core::{
    Account, ApacheMpm, Engine, ErrorCode, FpmMode, Limit, OsFamily, PhpHandler, Result, SiteType,
    XpanelError,
};

use crate::types::{
    ConfigTest, Domain, DomainRedirect, HostAction, PhpSettings, ServerSettings, WafSitePolicy,
    XpanelOsProfile, served_folder,
};
use crate::validate::{
    DANGEROUS_FUNCTIONS, FORBIDDEN_PHP_DIRECTIVES, PHP_FROM_SOURCE, PhpIniScope,
    XPANEL_FPM_SOCKET_DIR, apache_quote, assert_account, assert_backend_port,
    assert_disabled_functions, assert_domain_name, assert_function_names, assert_handler_available,
    assert_php_version, assert_safe_abs_path, assert_served_name, assert_system_user,
    assert_web_directives, include_lines, ini_value, invalid, of_site, ols_value,
    php_function_switch, php_ini_scope, refuse_prefork, sanitize_php_ini, validate_apache_workers,
    validate_domain_index_files, validate_fpm, validate_username, validation_err,
};
use crate::web::{
    ACCOUNT_PAGE_ALIAS, AccountPageKind, SiteGroup, SiteMode, XP_APACHE_LOG_DIR,
    XP_DEFAULT_SITE_DIR, account_page_dir, group_sites, site_mode, system_php_lib_dir,
};
use crate::{RenderedFile, account_config, account_logs};

/// Makes a request nginx received over HTTPS one of HTTPS to Apache (`xpanel-apache-https`).
const HTTPS_MODULE: &str = "/opt/xpanel/current/rust/bin/mod_xpanel_https.so";

const FPM_UNIT_PREFIX: &str = "xpanel-php-fpm-";
pub const FPM_BACKLOG: u32 = 511;
/// How long a stop or a reload of a pool waits for the pages that run; then they are cut.
pub const FPM_PAGE_GRACE_SECS: u32 = 10;
pub const FPM_PING_PATH: &str = "/xpanel-fpm-ping";
pub const APACHE_AUTH_LOG: &str = "/var/log/xpanel/apache/auth.log";
const WILDCARD_ORDER_BASE: usize = 200;
const ALIASES_PER_LINE: usize = 16;

// ---- FPM paths ----------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FpmPaths {
    pub unit: String,
    /// systemd holds the socket, so visitors wait in its queue while the pool restarts.
    pub socket_unit: String,
    pub config: String,
    pub pool: String,
    pub socket_dir: String,
    pub socket: String,
    pub logs_directory: String,
    pub log_dir: String,
}

pub fn fpm_unit_name(username: &str, version: &str) -> String {
    format!("{FPM_UNIT_PREFIX}{username}-{version}.service")
}

/// The folder of the socket a pool's socket unit holds; `None` for any other unit.
pub fn fpm_socket_dir_of(unit: &str) -> Option<String> {
    let pool = unit
        .strip_prefix(FPM_UNIT_PREFIX)?
        .strip_suffix(".socket")?;
    let (user, version) = pool.split_once('-')?;
    Some(fpm_paths(user, version).ok()?.socket_dir)
}

pub fn fpm_paths(username: &str, version: &str) -> Result<FpmPaths> {
    let user = validate_username(username)?;
    let v = assert_php_version(version)?;
    let log_dir = account_logs::part_dir(&user, account_logs::Part::PhpFpm);
    let socket_dir = format!("{XPANEL_FPM_SOCKET_DIR}/{user}-{v}");
    Ok(FpmPaths {
        unit: fpm_unit_name(&user, v),
        socket_unit: format!("{FPM_UNIT_PREFIX}{user}-{v}.socket"),
        config: account_config::fpm_config(&user, v),
        pool: account_config::fpm_pool(&user, v),
        socket: format!("{socket_dir}/php-fpm.sock"),
        socket_dir,
        logs_directory: log_dir
            .strip_prefix("/var/log/")
            .unwrap_or(&log_dir)
            .to_string(),
        log_dir,
    })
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
    /// The server has Postfix: [`SITE_SENDMAIL`] hands its mail to it. Elsewhere PHP keeps the
    /// server's own sendmail, such as a relay client.
    pub postfix: bool,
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

/// The program that sends the mail of whatever runs as an account
/// (`xpanel-host-programs`, `site_mail`). PHP names it itself: a mount over the server's sendmail
/// goes when an update of the mail server replaces that file.
pub const SITE_SENDMAIL: &str = "/opt/xpanel/current/rust/bin/xpanel-sendmail";

/// `folder` is the one PHP may open beside the temporary folder: the home, or a site's own.
pub fn php_isolation(
    account: &Account,
    folder: &str,
    os: &XpanelOsProfile,
    php: &PhpSettings,
    opts: &PhpIsolationOptions,
) -> Result<PhpIsolation> {
    let version = php.version.as_str();
    let tmp_dir = format!("{}/tmp", account.home);
    let mut dirs = vec![folder.to_owned(), tmp_dir.clone()];
    if opts.include_system_php_lib {
        dirs.push(system_php_lib_dir(os).to_string());
    }
    let pear = opts
        .pear_versions
        .contains(version)
        .then(|| pear_library(version));
    dirs.extend(pear.clone());
    let open_basedir = dirs.join(":");
    assert_function_names(&opts.allowed_functions)?;
    assert_function_names(&php.disabled_functions)?;
    let global = opts.global_disabled_functions.as_deref();
    assert_disabled_functions(global.unwrap_or_default())?;
    let named = |names: &[String], f: &str| names.iter().any(|n| n == f);
    let mut list: Vec<&str> = DANGEROUS_FUNCTIONS
        .iter()
        .copied()
        .filter(|f| php_function_switch(f).is_none_or(|s| global.is_none_or(|g| named(g, s))))
        .collect();
    for f in &php.disabled_functions {
        if !list.contains(&f.as_str()) {
            list.push(f);
        }
    }
    // One of the list without a switch stays off, whatever an exception names.
    list.retain(|f| match php_function_switch(f) {
        Some(switch) => !named(&opts.allowed_functions, switch),
        None => DANGEROUS_FUNCTIONS.contains(f) || !named(&opts.allowed_functions, f),
    });
    let disable_functions = list.join(",");
    let mut admin = vec![
        ("open_basedir".to_string(), open_basedir.clone()),
        ("disable_functions".to_string(), disable_functions.clone()),
        ("upload_tmp_dir".to_string(), tmp_dir.clone()),
        ("sys_temp_dir".to_string(), tmp_dir.clone()),
        ("allow_url_include".to_string(), "Off".to_string()),
        ("expose_php".to_string(), "Off".to_string()),
    ];
    if opts.postfix {
        let program = format!("{SITE_SENDMAIL} -t -i");
        admin.push(("sendmail_path".to_string(), program));
    }
    // PHP 5.5 added this one; 5.4 takes the folder from TMPDIR and logs an error for each worker.
    admin.retain(|(k, _)| k != "sys_temp_dir" || version != PHP_FROM_SOURCE);
    Ok(PhpIsolation {
        tmp_dir,
        open_basedir,
        disable_functions,
        admin,
        include_path: pear.map(|library| format!(".:{library}")),
    })
}

// ---- PHP-FPM Pool & Master ----------------------------------------------------------------------

/// The seconds after which a pool ends a page, where nothing else is said.
pub const REQUEST_SECONDS: u32 = 300;

/// PHP stops a page at [`REQUEST_SECONDS`], so a longer limit would name none.
pub fn assert_slow_log_seconds(seconds: u32) -> Result<()> {
    if (1..REQUEST_SECONDS).contains(&seconds) {
        return Ok(());
    }
    Err(validation_err(
        "the slow log limit is from 1 to 299 seconds",
    ))
}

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
    pub worker_cap: Option<Limit>,
    pub request_terminate_timeout_sec: Option<u32>,
    pub apache_mpm: Option<ApacheMpm>,
    pub ini_defaults: Vec<FpmIniDefault>,
    /// The sites of this pool with the `open_basedir` limit. PHP runs a script it has cached
    /// without that check, so the pool restarts when a site takes the limit: its file names them.
    pub limited_sites: Vec<String>,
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
    let terminate = opts
        .request_terminate_timeout_sec
        .unwrap_or(REQUEST_SECONDS);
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
    let iso = php_isolation(account, &account.home, os, domain_php, &opts.isolation)?;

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

    let limited = match opts.limited_sites.as_slice() {
        [] => String::new(),
        sites => format!("; open_basedir is narrower for {}", sites.join(", ")),
    };

    // The master names a slow page in its error log. The trace it would add to the slow log file
    // needs `ptrace`, which the kernel refuses here to every program without that capability.
    let slow_log = match domain_php.slow_log_seconds {
        None => String::new(),
        Some(seconds) => {
            assert_slow_log_seconds(seconds)?;
            format!("request_slowlog_timeout = {seconds}s\nslowlog = /dev/null")
        }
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
        format!("listen.backlog = {FPM_BACKLOG}"),
        limited,
        format!("pm = {mode_str}"),
        format!("pm.max_children = {}", w.max_children),
        format!("pm.start_servers = {}", w.start_servers),
        format!("pm.min_spare_servers = {}", w.min_spare_servers),
        format!("pm.max_spare_servers = {}", w.max_spare_servers),
        format!("pm.max_requests = {}", w.max_requests),
        format!("ping.path = {FPM_PING_PATH}"),
        format!("pm.process_idle_timeout = {}s", w.process_idle_timeout_sec),
        format!("request_terminate_timeout = {terminate}s"),
        slow_log,
        String::new(),
        format!("chdir = {}", account.home),
        "catch_workers_output = yes".to_string(),
        "clear_env = yes".to_string(),
        "security.limit_extensions = .php .phtml".to_string(),
        "env[PATH] = /usr/local/bin:/usr/bin:/bin".to_string(),
        format!("env[TMPDIR] = {}", iso.tmp_dir),
        format!("env[TMP] = {}", iso.tmp_dir),
        format!("env[TEMP] = {}", iso.tmp_dir),
        String::new(),
    ];

    for (k, v) in &iso.admin {
        lines.push(fpm_admin_line(k, v)?);
    }
    lines.push("php_admin_flag[log_errors] = on".to_string());
    lines.push("php_value[session.gc_probability] = 1".to_string());
    // A program may keep its sessions elsewhere: `open_basedir` holds for the folder it names.
    lines.push(format!(
        "php_value[session.save_path] = {}",
        ini_value(&iso.tmp_dir, "session folder")?
    ));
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
    let err = account_logs::fpm_error_log(user, v)?;
    let lines = [
        format!(
            "; Managed by xPanel: PHP {v} FPM master for {user}; runs as {user} in xpanel-{}.slice",
            account.uid
        ),
        "[global]".to_string(),
        format!("error_log = {err}"),
        "log_level = notice".to_string(),
        "daemonize = no".to_string(),
        "emergency_restart_threshold = 10".to_string(),
        "emergency_restart_interval = 1m".to_string(),
        format!("process_control_timeout = {FPM_PAGE_GRACE_SECS}s"),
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
    let mut dirs = account_config::dirs(user, account_config::Part::PhpFpm);
    // Root's before the pool restarts: in a folder of the account PHP-FPM removes the socket when
    // it stops, and systemd keeps listening on a name that is gone. The folder of all pools comes
    // first: made as a missing parent it takes the agent's umask, and no site reaches its pool.
    for path in [
        XPANEL_FPM_SOCKET_DIR.to_string(),
        fpm_paths(user, version)?.socket_dir,
    ] {
        dirs.push(HostAction::EnsureDir {
            path,
            mode: 0o755,
            owner: "root".to_string(),
            group: "root".to_string(),
        });
    }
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
        // Apache refuses more than 1 GiB on its own.
        format!("LimitRequestBody {}", w.client_max_body_mb * BYTES_PER_MB),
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
        // Another release changes this line, so Apache reloads and takes the module of that release.
        format!("# Release {}", crate::panel_release::version()),
        // `%{HTTPS}` in a site's rewrite rules; a release from before the module has no such file.
        format!("<IfFile \"{HTTPS_MODULE}\">"),
        "    <IfModule !xpanel_https_module>".to_string(),
        format!("        LoadModule xpanel_https_module {HTTPS_MODULE}"),
        "    </IfModule>".to_string(),
        "</IfFile>".to_string(),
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
    // A name no site can have: an account may host the server's own name.
    let mut default_vhost = vec![
        "ServerName default.invalid".to_string(),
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
        argv: vec![ctl.to_string(), "-t".to_string()],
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
    pub isolation: PhpIsolationOptions,
}

/// What names the site of a wildcard, before the domain's name. The wildcard covers this name
/// itself, so a visitor who sends it reaches nothing else.
pub const WILDCARD_SITE: &str = "_wildcard_.";

/// One site of the web server behind Nginx.
struct BackendSite {
    group: SiteGroup,
    /// Its name in OpenLiteSpeed; without [`WILDCARD_SITE`], also the name of its Apache file.
    name: String,
    /// Apache's `ServerName`, which its logs carry: the site whose folder is served.
    server_name: String,
    /// The site's whole folder: a run directory, which alone is served, is inside it.
    folder: String,
}

impl BackendSite {
    /// The folder PHP may open for this site.
    fn php_folder<'a>(&'a self, account: &'a Account) -> &'a str {
        let site = self.group.main.site.as_ref();
        if site.and_then(|s| s.open_basedir) == Some(true) {
            &self.folder
        } else {
            &account.home
        }
    }
}

/// A group is one site, unless a wildcard of it has a folder of its own: then its exact names are
/// one site and each of its wildcards another, which differs from the first in its folder only.
fn backend_sites(groups: Vec<SiteGroup>) -> Vec<BackendSite> {
    let mut out = Vec::with_capacity(groups.len());
    for mut group in groups {
        let folder = group.main.doc_root.clone();
        group.main.doc_root = served_folder(&folder, group.main.site.as_ref());
        let name = group.main.name.clone();
        let owners: Vec<Domain> = std::iter::once(&group.main)
            .chain(&group.aliases)
            .filter(|d| d.wildcard)
            .cloned()
            .collect();
        let mut wildcards = Vec::new();
        if owners.iter().any(|d| d.wildcard_doc_root.is_some()) {
            group.wildcards.clear();
            for d in owners {
                let site = format!("{WILDCARD_SITE}{}", d.name);
                let mut own = group.clone();
                own.names.clear();
                own.wildcards = vec![format!("*.{}", d.name)];
                let (server_name, folder) = match d.wildcard_doc_root {
                    Some(root) => {
                        own.main.doc_root = root.clone();
                        (site.clone(), root)
                    }
                    None => (name.clone(), folder.clone()),
                };
                wildcards.push(BackendSite {
                    group: own,
                    name: site,
                    server_name,
                    folder,
                });
            }
        }
        out.push(BackendSite {
            group,
            server_name: name.clone(),
            name,
            folder,
        });
        out.extend(wildcards);
    }
    out
}

fn apache_vhost_file_name(site: &BackendSite) -> String {
    let g = &site.group;
    let name = site.name.strip_prefix(WILDCARD_SITE).unwrap_or(&site.name);
    if g.wildcards.is_empty() {
        format!("site-{name}.conf")
    } else {
        let depth = g
            .wildcards
            .iter()
            .map(|w| w.split('.').count())
            .max()
            .unwrap_or(0);
        format!(
            "wild-{:03}-{name}.conf",
            WILDCARD_ORDER_BASE.saturating_sub(depth)
        )
    }
}

/// Every name of the site after its first one: a wildcard's own site has no exact name.
fn other_names(g: &SiteGroup) -> Vec<&str> {
    let exact = g.names.iter().skip(1);
    exact.chain(&g.wildcards).map(String::as_str).collect()
}

fn server_name_lines(site: &BackendSite) -> Vec<String> {
    let alias = other_names(&site.group);
    let mut lines = vec![format!("ServerName {}", site.server_name)];
    for chunk in alias.chunks(ALIASES_PER_LINE) {
        lines.push(format!("ServerAlias {}", chunk.join(" ")));
    }
    lines
}

/// What Apache serves of a site. The files are opened, and `.htaccess` is read, from the account's
/// home down, as on the panels sites come from; the site's own folder adds only how it is shown.
/// Apache lets the innermost `Require` decide: on the site's folder it would take back the password
/// and the refused addresses that an `.htaccess` in a folder above it asks for. No other file of the
/// home gets an address by this: one is served through the document root alone.
fn site_directories(
    account: &Account,
    doc_root: &str,
    index_files: Option<&[String]>,
) -> Result<Vec<String>> {
    let home = account.home.trim_end_matches('/');
    let below = doc_root
        .strip_prefix(home)
        .is_some_and(|rest| rest.starts_with('/'));
    let open = if below && !home.is_empty() {
        home
    } else {
        doc_root
    };
    let directory = |path: &str, body: &[String]| -> Result<Vec<String>> {
        let path = apache_quote(path, "Apache value")?;
        Ok(apache_section(
            &format!("Directory {path}"),
            "Directory",
            body,
        ))
    };
    let mut shown = vec!["Options -Indexes +SymLinksIfOwnerMatch".to_string()];
    if let Some(idx) = index_files {
        shown.push("DirectoryIndex disabled".to_string());
        shown.push(format!("DirectoryIndex {}", idx.join(" ")));
    }
    let mut out = directory(
        open,
        &[
            "AllowOverride All".to_string(),
            "Require all granted".to_string(),
        ],
    )?;
    out.extend(directory(doc_root, &shown)?);
    Ok(out)
}

/// The section of the files PHP runs, as the PHP packages of Debian and of cPanel have it: sent as
/// text, a `.phtml` file would show its code.
const PHP_FILES: &str = "FilesMatch \"\\.ph(p|tml)$\"";

/// The rewrite rule of a redirect that keeps the path. nginx in front says which scheme the visitor
/// came with, for a target that has none.
fn whole_redirect_rule(redir: &DomainRedirect) -> String {
    let scheme = if redir.to.starts_with("//") {
        "%{HTTP:X-Forwarded-Proto}:"
    } else {
        ""
    };
    let to = redir.to.trim_end_matches('/');
    format!("RewriteRule ^/?(.*)$ {scheme}{to}/$1 [R={},L]", redir.code)
}

fn apache_vhost_body(
    account: &Account,
    site: &BackendSite,
    os: &XpanelOsProfile,
    mpm: ApacheMpm,
    settings: &ServerSettings,
    opts: &ApacheVhostOptions,
) -> Result<Vec<String>> {
    let d = &site.group.main;
    let user = &account.username;
    let names = server_name_lines(site);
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
        // nginx answers with this page itself; until it is reloaded a visitor gets it here, at
        // the address asked for.
        out.push("ErrorDocument 503 /index.html".to_string());
        out.push("RedirectMatch 503 \"^/(?!index\\.html$)\"".to_string());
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

    let slash = d.site.as_ref().and_then(|s| s.doc_root_slash) == Some(true);
    let mut head = names;
    head.push(format!(
        "DocumentRoot {}",
        apache_quote(
            &format!("{}{}", d.doc_root, if slash { "/" } else { "" }),
            "Apache value"
        )?
    ));
    head.extend(identity);
    head.extend(modsec_block);
    head.extend(page_lines);

    if mode == SiteMode::Redirect
        && let Some(redir) = &d.redirect
    {
        // `Redirect` adds what follows `/`, and the query, to its target; `RedirectMatch "^/"`
        // sends every request to the target itself. Neither takes a target without a scheme.
        let line = if redir.to.starts_with("//") {
            head.push("RewriteEngine On".to_string());
            whole_redirect_rule(redir)
        } else if redir.keep_path {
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
        };
        head.push(line);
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
        head.extend(site_directories(account, &d.doc_root, dir_idx)?);
        head.extend(apache_section(
            "FilesMatch \"\\.(php|phtml|phar|phps)$\"",
            "FilesMatch",
            &["Require all denied".to_string()],
        ));
        return Ok(head);
    }

    head.extend(site_directories(
        account,
        &d.doc_root,
        page_index.as_deref(),
    )?);
    let sock = fpm_paths(user, &d.php.version)?.socket;
    head.extend(apache_section(
        PHP_FILES,
        "FilesMatch",
        &[format!(
            "SetHandler {}",
            apache_quote(
                &format!("proxy:unix:{sock}|fcgi://localhost"),
                "Apache value"
            )?
        )],
    ));
    // PHP-FPM keeps a request's value for the next one of the same worker, whatever its site:
    // each site sends its own, also the one with the pool's.
    let folder = site.php_folder(account);
    let php = php_isolation(account, folder, os, &d.php, &opts.isolation)?;
    head.push(format!(
        "ProxyFCGISetEnvIf \"true\" PHP_ADMIN_VALUE {}",
        apache_quote(
            &format!(
                "open_basedir={}",
                ini_value(&php.open_basedir, "open_basedir")?
            ),
            "Apache value"
        )?
    ));
    Ok(head)
}

fn render_group_vhost(
    account: &Account,
    site: &BackendSite,
    settings: &ServerSettings,
    os: &XpanelOsProfile,
    opts: &ApacheVhostOptions,
) -> Result<RenderedFile> {
    assert_apache_engine(settings)?;
    let addr = format!("127.0.0.1:{}", assert_backend_port(settings)?);
    let body = apache_vhost_body(account, site, os, settings.apache_mpm, settings, opts)?;
    let mut lines = vec![format!(
        "# Managed by xPanel: {} (account {})",
        site.group.main.name, account.username
    )];
    lines.extend(apache_section(
        &format!("VirtualHost {addr}"),
        "VirtualHost",
        &body,
    ));
    let dir = account_config::part_dir(&account.username, account_config::Part::Apache);
    Ok(RenderedFile {
        path: format!("{dir}/{}", apache_vhost_file_name(site)),
        content: format!("{}\n", lines.join("\n")),
        mode: 0o644,
    })
}

pub fn render_apache_vhosts(
    account: &Account,
    domains: &[Domain],
    settings: &ServerSettings,
    os: &XpanelOsProfile,
    opts: &ApacheVhostOptions,
) -> Result<Vec<RenderedFile>> {
    assert_apache_engine(settings)?;
    backend_sites(group_sites(account, domains)?)
        .iter()
        .map(|site| {
            render_group_vhost(account, site, settings, os, opts)
                .map_err(|e| of_site(&site.group.main.name, e))
        })
        .collect()
}

// ---- .htaccess isolation & PHP directive translation --------------------------------------------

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

/// Adds a site to the PHP pools of its account, one for each PHP version: a pool has the values of
/// its first site and the processes of the one that asks for the most.
pub fn share_php_pool(pools: &mut BTreeMap<String, PhpSettings>, site: PhpSettings) {
    match pools.entry(site.version.clone()) {
        Entry::Vacant(pool) => {
            pool.insert(site);
        }
        Entry::Occupied(mut pool) => {
            let pool = pool.get_mut();
            // PHP-FPM keeps one limit for a whole pool: the shortest names the pages of all.
            pool.slow_log_seconds = pool
                .slow_log_seconds
                .into_iter()
                .chain(site.slow_log_seconds)
                .min();
            if site.fpm.max_children > pool.fpm.max_children {
                pool.fpm = site.fpm;
            }
        }
    }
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
    let iso = php_isolation(account, &account.home, os, php, &opts.isolation)?;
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
    site: &BackendSite,
    os: &XpanelOsProfile,
    opts: &OlsPhpOptions,
) -> Result<OlsVhost> {
    let (g, name) = (&site.group, &site.name);
    assert_safe_abs_path(&os.paths.ols_root, "OpenLiteSpeed root")?;
    let conf_path = ols_vhconf_path(os, name);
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
    let mut names_kv = vec![ols_kv("vhDomain", name)?];
    let aliases = other_names(g);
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
        vh_body.extend(ols_block("errorpage 503", &[ols_kv("url", "/index.html")?]));
        vh_body.extend(ols_block(
            "rewrite",
            &[
                ols_kv("enable", "1")?,
                ols_kv("autoLoadHtaccess", "0")?,
                "rules                   <<<END_rules".to_string(),
                "RewriteRule ^(?!index\\.html$) /index.html [R=503,L]".to_string(),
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
                whole_redirect_rule(redir),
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
        let index = match (&d.index_files, mode == SiteMode::Upstream) {
            (Some(idx), false) => validate_domain_index_files(idx)?,
            _ => ["index.php", "index.html", "index.htm"]
                .map(str::to_string)
                .to_vec(),
        };
        vh_body.extend(ols_block(
            "index",
            &[
                ols_kv("useServer", "0")?,
                ols_kv("indexFiles", &index.join(", "))?,
            ],
        ));
        let mut rewrite = vec![ols_kv("enable", "1")?, ols_kv("autoLoadHtaccess", "1")?];
        if let Some(scope) = opts.page_scope.as_deref()
            && mode != SiteMode::Upstream
        {
            let page = account_page_dir(AccountPageKind::Default, Some(scope))?;
            vh_body.extend(ols_block(
                &format!("context {ACCOUNT_PAGE_ALIAS}/"),
                &[
                    ols_kv("location", &format!("{page}/"))?,
                    ols_kv("allowBrowse", "1")?,
                ],
            ));
            // A site with nothing to show yet has the account's default page, as on Apache. The
            // engine takes no path in its index list. An `.htaccess` may lead elsewhere.
            rewrite.push("rules                   <<<END_rules".to_string());
            for name in std::iter::once(".htaccess").chain(index.iter().map(String::as_str)) {
                rewrite.push(format!("RewriteCond %{{DOCUMENT_ROOT}}/{name} !-f"));
            }
            rewrite.push(format!(
                "RewriteRule ^/$ {ACCOUNT_PAGE_ALIAS}/index.html [L]"
            ));
            rewrite.push("END_rules".to_string());
        }
        vh_body.extend(ols_block("rewrite", &rewrite));
        if mode == SiteMode::Upstream || d.site_type != SiteType::Php {
            vh_body.push(format!("# {:?} site: no PHP handler", d.site_type));
        } else {
            assert_handler_available(
                d.php.handler,
                Engine::Openlitespeed,
                ApacheMpm::Prefork,
                false,
            )?;
            let app = lsphp_app_name(&account.username, &d.php.version)?;
            vh_body.extend(ols_block(
                "scripthandler",
                &[
                    ols_kv("add", &format!("lsapi:{app} php"))?,
                    ols_kv("add", &format!("lsapi:{app} phtml"))?,
                ],
            ));
            let iso = php_isolation(
                account,
                site.php_folder(account),
                os,
                &d.php,
                &opts.isolation,
            )?;
            let ini = ini_entries(&d.php.ini, None)?;
            let mut php_ov = Vec::new();
            for (k, v) in iso.admin.into_iter().chain(ini.pool) {
                php_ov.push(format!("php_admin_value {k} {}", ols_quoted_ini(&k, &v)?));
            }
            php_ov.push(format!(
                "php_value session.save_path {}",
                ols_quoted_ini("session.save_path", &iso.tmp_dir)?
            ));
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

/// The first line of each account's part of `httpd_config.conf`, before its username.
const OLS_ACCOUNT_MARKER: &str = "# Managed by xPanel: account ";

pub fn ols_server_config_path(os: &XpanelOsProfile) -> String {
    format!("{}/conf/httpd_config.conf", os.paths.ols_root)
}

pub fn ols_vhconf_path(os: &XpanelOsProfile, vhost: &str) -> String {
    format!("{}/conf/vhosts/{vhost}/vhconf.conf", os.paths.ols_root)
}

/// The part one account had in the last `httpd_config.conf`, for a generation in which its sites
/// do not render. The other accounts' `served` names are left out: each name has one virtual host.
pub fn kept_ols_account(
    last: &str,
    username: &str,
    served: &BTreeSet<&str>,
) -> Option<OlsAccountRender> {
    let marker = format!("{OLS_ACCOUNT_MARKER}{username}");
    let mut maps = Vec::new();
    let mut server = Vec::new();
    let (mut own, mut skipped) = (false, false);
    for line in last.lines() {
        if line.starts_with(OLS_ACCOUNT_MARKER) {
            own = line == marker;
        }
        if !own {
            continue;
        }
        if let Some(vhost) = line
            .strip_prefix("virtualhost ")
            .and_then(|l| l.strip_suffix(" {"))
        {
            let map = last.lines().find_map(|l| {
                let (name, names) = l.trim().strip_prefix("map ")?.trim().split_once(' ')?;
                (name == vhost).then(|| names.split(", ").map(str::to_owned).collect::<Vec<_>>())
            });
            let mut names = map.unwrap_or_default();
            names.retain(|n| !served.contains(n.as_str()));
            skipped = names.is_empty();
            if !skipped {
                maps.push(OlsListenerMap {
                    vhost: vhost.to_owned(),
                    names,
                });
            }
        }
        if !skipped {
            server.push(line);
        }
        skipped &= line != "}";
    }
    (!maps.is_empty()).then(|| OlsAccountRender {
        server: server.join("\n").trim_end().to_owned(),
        vhconfs: Vec::new(),
        maps,
    })
}

pub fn render_ols_account(
    account: &Account,
    domains: &[Domain],
    settings: &ServerSettings,
    os: &XpanelOsProfile,
    opts: &OlsPhpOptions,
) -> Result<OlsAccountRender> {
    assert_ols_engine(settings)?;
    let sites = backend_sites(group_sites(account, domains)?);
    let mut vhosts = Vec::with_capacity(sites.len());
    let mut apps: BTreeMap<String, PhpSettings> = BTreeMap::new();
    for site in &sites {
        let d = &site.group.main;
        vhosts.push(ols_render_group(account, site, os, opts).map_err(|e| of_site(&d.name, e))?);
        if d.site_type == SiteType::Php && site_mode(account, d, opts.now_ms) == SiteMode::Backend {
            share_php_pool(&mut apps, d.php.clone());
        }
    }
    let mut procs = Vec::with_capacity(apps.len());
    for php in apps.values() {
        procs.push(render_ols_ext_processor(account, php, settings, os, opts)?);
    }
    let mut server_parts = vec![format!("{OLS_ACCOUNT_MARKER}{}", account.username)];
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
        let vhost = m.vhost.clone();
        let base = vhost.strip_prefix(WILDCARD_SITE).unwrap_or(&vhost);
        assert_domain_name(base, "OpenLiteSpeed vhost name")?;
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

/// Whom the OpenLiteSpeed packages run their workers as: it reads the files of every site.
pub const OLS_USER: &str = "nobody";

fn ols_group(family: OsFamily) -> &'static str {
    match family {
        OsFamily::Debian => "nogroup",
        OsFamily::Rhel => "nobody",
    }
}

/// The folder in memory of a running engine. It is gone after a restart of the server, and the
/// configuration test does not make it: it counts the missing folder as an error of its own.
pub fn ols_memory_dir(os: &XpanelOsProfile) -> HostAction {
    HostAction::EnsureDir {
        path: "/dev/shm/ols".to_string(),
        mode: 0o750,
        owner: OLS_USER.to_string(),
        group: ols_group(os.family).to_string(),
    }
}

pub fn render_ols_server_base(settings: &ServerSettings, os: &XpanelOsProfile) -> Result<String> {
    assert_ols_engine(settings)?;
    let group = ols_group(os.family);
    let mut lines = vec![
        "# Managed by xPanel: OpenLiteSpeed behind the Nginx edge".to_string(),
        ols_kv("user", OLS_USER)?,
        ols_kv("group", group)?,
        ols_kv("useIpInProxyHeader", "2")?,
        // OpenLiteSpeed ends with a fatal error when its MIME file or its error log is not named.
        ols_kv("mime", "conf/mime.properties")?,
    ];
    lines.extend(ols_block(
        "errorlog logs/error.log",
        &[ols_kv("logLevel", "ERROR")?, ols_kv("rollingSize", "10M")?],
    ));
    // Since 1.9 it refuses a configuration without an access log.
    lines.extend(ols_block(
        "accesslog logs/access.log",
        &[ols_kv("rollingSize", "10M")?, ols_kv("keepDays", "1")?],
    ));
    // Without this block it starts no PHP as the account.
    lines.extend(ols_block(
        "CGIRLimit",
        &[
            ols_kv("maxCGIInstances", "20")?,
            ols_kv("minUID", "11")?,
            ols_kv("minGID", "10")?,
        ],
    ));
    lines.extend(ols_block(
        "accessControl",
        &[ols_kv("allow", "ALL, 127.0.0.1T, ::1T")?],
    ));
    // By default it refuses a file that others may not read, such as one with mode 640. The access
    // list of each document root already says what it may read.
    lines.extend(ols_block(
        "fileAccessControl",
        &[ols_kv("requiredPermissionMask", "000")?],
    ));
    // OpenLiteSpeed refuses more than 2047 MiB on its own.
    let upload_mb = assert_web_directives(settings)?.client_max_body_mb;
    lines.extend(ols_block(
        "tuning",
        &[ols_kv("maxReqBodySize", &format!("{upload_mb}M"))?],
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
    assert_safe_abs_path(&os.paths.ols_root, "OpenLiteSpeed root")?;
    let maps: Vec<OlsListenerMap> = accounts.iter().flat_map(|a| a.maps.clone()).collect();
    let mut parts = vec![render_ols_server_base(settings, os)?.trim_end().to_string()];
    if !maps.is_empty() {
        parts.push(render_ols_listener(settings, &maps)?.trim_end().to_string());
    }
    parts.extend(accounts.iter().map(|a| a.server.trim_end().to_string()));
    Ok(RenderedFile {
        path: ols_server_config_path(os),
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

#[cfg(test)]
mod ols_tests {
    use super::*;
    use crate::types::{
        AccountRenderExt, Certificate, CertificateSource, DomainRedirect, FpmSettings,
    };
    use crate::validate::PHP_EXCEPTION_FUNCTIONS;
    use crate::{InstallOptions, SupportedOs, SupportedOsId, profile_for_supported_os};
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
    fn nginx_gets_the_open_files_the_logs_of_its_sites_need() {
        let mut n = settings(Engine::Apache).nginx;
        n.worker_connections = 1024;
        n.worker_rlimit_nofile = 4096;
        let files = |sites| crate::web::nginx_open_files(&n, sites);
        // 1024 connections with two files each, four log files a site, 256 of its own.
        assert_eq!((files(0), files(448)), (4096, 4096));
        assert_eq!((files(449), files(1472), files(1473)), (8192, 8192, 16384));
        assert_eq!(files(usize::MAX), crate::validate::NOFILE_MAX);
        // What root saved stays when it is more.
        n.worker_rlimit_nofile = 50_000;
        assert_eq!(crate::web::nginx_open_files(&n, 1000), 50_000);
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
    fn the_functions_an_old_server_kept_from_a_site_stay_off_until_the_account_may_call_them() {
        let os = debian();
        let mut php = domain(
            "d1",
            "example.com",
            DomainKind::Primary,
            "/home/alice",
            "8.3",
        )
        .php;
        php.disabled_functions = vec!["exec".to_owned(), "show_source".to_owned()];
        let off = |php: &PhpSettings, global: Option<&[&str]>, allowed: &[&str]| -> Vec<String> {
            let words = |l: &[&str]| l.iter().map(|f| (*f).to_owned()).collect::<Vec<_>>();
            let opts = PhpIsolationOptions {
                global_disabled_functions: global.map(words),
                allowed_functions: words(allowed),
                ..Default::default()
            };
            let iso = php_isolation(&alice(), "/home/alice", &os, php, &opts).unwrap();
            iso.disable_functions
                .split(',')
                .map(str::to_owned)
                .collect()
        };
        let has = |list: &[String], f: &str| list.iter().filter(|x| *x == f).count();
        let all = off(&php, None, &[]);
        assert_eq!((has(&all, "exec"), has(&all, "show_source")), (1, 1));
        // The server lets every site run programs; the old one did not let this site.
        let freed = off(&php, Some(&[]), &[]);
        assert_eq!((has(&freed, "exec"), has(&freed, "system")), (1, 0));
        assert_eq!((has(&freed, "putenv"), has(&freed, "show_source")), (0, 1));
        let allowed = off(&php, Some(&[]), &["exec", "show_source"]);
        assert_eq!(
            (has(&allowed, "exec"), has(&allowed, "show_source")),
            (0, 0)
        );
        // `proc_open` frees what belongs to it, and nothing frees `pcntl_fork`.
        php.disabled_functions = vec!["proc_close".to_owned()];
        assert_eq!(has(&off(&php, Some(&[]), &[]), "proc_close"), 1);
        let allowed = off(&php, Some(&[]), &["proc_open", "pcntl_fork"]);
        assert_eq!(
            (has(&allowed, "proc_close"), has(&allowed, "pcntl_fork")),
            (0, 1)
        );
        php.disabled_functions = vec!["exec\nx".to_owned()];
        let opts = PhpIsolationOptions::default();
        assert!(php_isolation(&alice(), "/home/alice", &os, &php, &opts).is_err());
    }

    #[test]
    fn a_pool_names_its_slow_pages_after_the_shortest_limit_of_its_sites() {
        let site = |seconds: Option<u32>| {
            let mut php = domain(
                "d1",
                "example.com",
                DomainKind::Primary,
                "/home/alice",
                "8.3",
            )
            .php;
            php.handler = PhpHandler::Fpm;
            php.slow_log_seconds = seconds;
            php
        };
        let pool = |limits: &[Option<u32>]| {
            let mut pools = BTreeMap::new();
            for limit in limits {
                share_php_pool(&mut pools, site(*limit));
            }
            render_fpm_pool(
                &alice(),
                &pools["8.3"],
                &debian(),
                &FpmPoolOptions::default(),
            )
            .map(|f| f.content)
        };
        assert!(!pool(&[None, None]).unwrap().contains("slowlog"));
        let shared = pool(&[None, Some(10), Some(3)]).unwrap();
        assert!(shared.contains("\nrequest_slowlog_timeout = 3s\nslowlog = /dev/null\n"));
        assert!(pool(&[Some(0)]).is_err() && pool(&[Some(REQUEST_SECONDS)]).is_err());
    }

    #[test]
    fn a_pools_socket_unit_names_its_folder_and_no_other_unit_does() {
        let paths = fpm_paths("alice", "8.3").unwrap();
        assert_eq!(paths.socket_unit, "xpanel-php-fpm-alice-8.3.socket");
        assert_eq!(paths.socket, "/run/xpanel-fpm/alice-8.3/php-fpm.sock");
        let dir = fpm_socket_dir_of(&paths.socket_unit);
        assert_eq!(dir.as_deref(), Some("/run/xpanel-fpm/alice-8.3"));
        for other in [
            paths.unit.as_str(),
            "xpanel-caldav-alice.socket",
            "xpanel-php-fpm-alice.socket",
            "xpanel-php-fpm-../x-8.3.socket",
        ] {
            assert_eq!(fpm_socket_dir_of(other), None, "{other}");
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
        let root = |path: &str| {
            let made = (path.to_string(), 0o755, "root".to_string());
            dirs.iter().position(|d| *d == made).expect(path)
        };
        assert!(root("/run/xpanel-fpm") < root("/run/xpanel-fpm/alice-8.3"));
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
                disabled_functions: Vec::new(),
                slow_log_seconds: None,
            },
            wildcard: false,
            wildcard_doc_root: None,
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

    /// example.com answers every other name from a folder of its own; shop.example.com is declared;
    /// the alias has a wildcard without a folder.
    fn wildcard_domains() -> [Domain; 3] {
        let site = |id, name, kind, root| domain(id, name, kind, root, "8.3");
        let root = "/home/alice/public_html";
        [
            Domain {
                wildcard: true,
                wildcard_doc_root: Some("/home/alice/wild".to_string()),
                ..site("d1", "example.com", DomainKind::Primary, root)
            },
            Domain {
                parent_id: Some("d1".to_string()),
                ..site(
                    "d2",
                    "shop.example.com",
                    DomainKind::Subdomain,
                    "/home/alice/shop",
                )
            },
            Domain {
                parent_id: Some("d1".to_string()),
                wildcard: true,
                ..site("d3", "example.net", DomainKind::Alias, root)
            },
        ]
    }

    fn apache_files(account: &Account, domains: &[Domain]) -> BTreeMap<String, String> {
        let mut domains = domains.to_vec();
        for d in &mut domains {
            d.php.handler = PhpHandler::Fpm;
        }
        render_apache_vhosts(
            account,
            &domains,
            &settings(Engine::Apache),
            &debian(),
            &ApacheVhostOptions::default(),
        )
        .unwrap()
        .into_iter()
        .map(|f| (f.path.rsplit('/').next().unwrap().to_string(), f.content))
        .collect()
    }

    #[test]
    fn apache_serves_a_wildcard_from_its_own_folder_after_every_exact_name() {
        let files = apache_files(&alice(), &wildcard_domains());
        // Apache takes the first site that has the name, and reads the files in this order.
        assert_eq!(
            files.keys().collect::<Vec<_>>(),
            [
                "site-example.com.conf",
                "site-shop.example.com.conf",
                "wild-197-example.com.conf",
                "wild-197-example.net.conf",
            ]
        );
        let has = |file: &str, line: &str| {
            assert!(
                files[file].contains(line),
                "{file}: {line}\n{}",
                files[file]
            );
        };
        let exact = "site-example.com.conf";
        has(exact, "ServerName example.com\n");
        has(
            exact,
            "ServerAlias www.example.com example.net www.example.net\n",
        );
        has(exact, "DocumentRoot \"/home/alice/public_html\"\n");
        assert!(!files[exact].contains("*."));
        let own = "wild-197-example.com.conf";
        has(own, "ServerName _wildcard_.example.com\n");
        has(own, "ServerAlias *.example.com\n");
        has(own, "DocumentRoot \"/home/alice/wild\"\n");
        has(own, "<Directory \"/home/alice/wild\">");
        has(own, "AssignUserId alice alice\n");
        has(own, "8.3");
        assert!(!files[own].contains("public_html"));
        // Without a folder it still serves the site's, under the site's name.
        let shared = "wild-197-example.net.conf";
        has(shared, "ServerName example.com\n");
        has(shared, "ServerAlias *.example.net\n");
        has(shared, "DocumentRoot \"/home/alice/public_html\"\n");

        let mut off = wildcard_domains();
        off[0].suspended = true;
        let files = apache_files(&alice(), &off);
        assert!(!files[own].contains("/home/alice/wild"), "{}", files[own]);
        assert!(files[own].contains("suspended"));
    }

    #[test]
    fn a_sites_own_folder_takes_nothing_back_that_a_folder_above_it_asks_for() {
        let mut domains = wildcard_domains();
        domains[1].doc_root = "/home/alice/public_html/partner/shop".to_string();
        let mut plain = domains[1].clone();
        plain.site_type = SiteType::Static;
        for shop in [domains[1].clone(), plain] {
            domains[1] = shop;
            for (file, conf) in apache_files(&alice(), &domains) {
                let mut open = Vec::new();
                let mut folder = "";
                for line in conf.lines().map(str::trim) {
                    match line.strip_prefix("<Directory ") {
                        Some(path) => folder = path.trim_end_matches('>'),
                        None if line.starts_with("Require all granted") => open.push(folder),
                        None => {}
                    }
                }
                assert_eq!(open, ["\"/home/alice\""], "{file}: {conf}");
            }
        }
    }

    #[test]
    fn a_wildcard_without_a_folder_stays_in_its_sites_file() {
        let mut domains = wildcard_domains();
        domains[0].wildcard_doc_root = None;
        let files = apache_files(&alice(), &domains);
        assert_eq!(
            files.keys().collect::<Vec<_>>(),
            ["site-shop.example.com.conf", "wild-197-example.com.conf"]
        );
        assert!(files["wild-197-example.com.conf"].contains(
            "ServerAlias www.example.com example.net www.example.net *.example.com *.example.net\n"
        ));
    }

    /// PHP-FPM keeps a value one request brings for the next request of the same worker: a site
    /// without the limit must send the whole home.
    #[test]
    fn each_site_sends_php_its_own_open_basedir() {
        let mut domains = wildcard_domains();
        domains[0].site = Some(crate::SiteOptions {
            run_directory: Some("public".to_string()),
            open_basedir: Some(true),
            ..Default::default()
        });
        let tmp = "/home/alice/tmp";
        let expected = [
            // The outer folder of the run directory, where the site's program is.
            ("example.com", "/home/alice/public_html"),
            ("_wildcard_.example.com", "/home/alice/wild"),
            ("shop.example.com", "/home/alice"),
        ];
        let files = apache_files(&alice(), &domains);
        for (site, folder) in expected {
            let file = match site.strip_prefix(WILDCARD_SITE) {
                Some(name) => format!("wild-197-{name}.conf"),
                None => format!("site-{site}.conf"),
            };
            let line = format!(
                "ProxyFCGISetEnvIf \"true\" PHP_ADMIN_VALUE \"open_basedir={folder}:{tmp}\"\n"
            );
            assert!(files[&file].contains(&line), "{line}\n{}", files[&file]);
            assert!(files[&file].contains("<FilesMatch \"\\.ph(p|tml)$\">"));
        }
        let (os, server) = (debian(), settings(Engine::Openlitespeed));
        let render =
            render_ols_account(&alice(), &domains, &server, &os, &OlsPhpOptions::default())
                .unwrap();
        for (site, folder) in expected {
            let path = format!("/usr/local/lsws/conf/vhosts/{site}/vhconf.conf");
            let conf = render.vhconfs.iter().find(|f| f.path == path).unwrap();
            let line = format!("php_admin_value open_basedir \"{folder}:{tmp}\"\n");
            assert!(conf.content.contains(&line), "{line}\n{}", conf.content);
        }
    }

    /// The names in the `disable_functions` line that a PHP pool and a virtual host carry.
    #[test]
    fn a_freed_function_leaves_the_rendered_list_with_the_ones_it_needs() {
        let os = debian();
        let site = domain(
            "d1",
            "example.com",
            DomainKind::Primary,
            "/home/alice/public_html",
            "8.3",
        );
        let words = |l: &[&str]| l.iter().map(|f| (*f).to_owned()).collect::<Vec<_>>();
        let off = |global: Option<&[&str]>, allowed: &[&str]| {
            let isolation = PhpIsolationOptions {
                global_disabled_functions: global.map(words),
                allowed_functions: words(allowed),
                ..Default::default()
            };
            let mut php = site.php.clone();
            php.handler = PhpHandler::Fpm;
            let fpm = FpmPoolOptions {
                isolation: isolation.clone(),
                ..Default::default()
            };
            let pool = render_fpm_pool(&alice(), &php, &os, &fpm).unwrap().content;
            let server = settings(Engine::Openlitespeed);
            let ols = OlsPhpOptions {
                isolation,
                ..Default::default()
            };
            let sites = [site.clone()];
            let vhost = render_ols_account(&alice(), &sites, &server, &os, &ols).unwrap();
            let list = |text: &str| -> BTreeSet<String> {
                let line = text.lines().find(|l| l.contains("disable_functions"));
                let words = line
                    .unwrap()
                    .split(|c: char| !c.is_alphanumeric() && c != '_');
                let known = |w: &&str| DANGEROUS_FUNCTIONS.contains(w);
                words.filter(known).map(str::to_owned).collect()
            };
            let (pool, vhost) = (list(&pool), list(&vhost.vhconfs[0].content));
            assert_eq!(pool, vhost, "both servers get the same list");
            pool
        };
        let all: BTreeSet<String> = words(DANGEROUS_FUNCTIONS).into_iter().collect();
        let freed = |list: BTreeSet<String>| -> Vec<String> {
            assert!(list.is_subset(&all));
            all.difference(&list).cloned().collect()
        };
        assert_eq!(freed(off(None, &[])), words(&[]));
        assert_eq!(freed(off(Some(PHP_EXCEPTION_FUNCTIONS), &[])), words(&[]));
        let process = [
            "proc_close",
            "proc_get_status",
            "proc_nice",
            "proc_open",
            "proc_terminate",
        ];
        assert_eq!(freed(off(None, &["proc_open"])), process);
        assert_eq!(freed(off(None, &["putenv"])), ["putenv"]);
        assert_eq!(freed(off(None, &["link", "symlink"])), ["link", "symlink"]);
        // Freed for the server: everything with a switch, and nothing beside it.
        let mut switched = words(PHP_EXCEPTION_FUNCTIONS);
        switched.extend(words(&process).into_iter().filter(|f| f != "proc_open"));
        switched.sort();
        assert_eq!(freed(off(Some(&[]), &[])), switched);
        // A name without a switch frees nothing.
        assert_eq!(freed(off(None, &["pcntl_fork", "proc_close"])), words(&[]));
    }

    #[test]
    fn the_pool_file_changes_with_the_sites_that_are_limited() {
        let mut php = wildcard_domains()[0].php.clone();
        php.handler = PhpHandler::Fpm;
        let pool = |sites: &[&str]| {
            let opts = FpmPoolOptions {
                limited_sites: sites.iter().map(|s| (*s).to_owned()).collect(),
                ..Default::default()
            };
            render_fpm_pool(&alice(), &php, &debian(), &opts)
                .unwrap()
                .content
        };
        assert_ne!(pool(&[]), pool(&["example.com"]));
        assert!(!pool(&[]).contains("narrower"));
        for sites in [&[][..], &["example.com"]] {
            let line = "php_admin_value[open_basedir] = /home/alice:/home/alice/tmp\n";
            assert!(pool(sites).contains(line), "the pool keeps the home");
        }
    }

    /// Apache hands PHP the document root as it is written there; the folders keep their names.
    #[test]
    fn a_site_that_had_a_slash_after_its_document_root_keeps_it() {
        let mut domains = wildcard_domains();
        domains[0].site = Some(crate::SiteOptions {
            run_directory: Some("public".to_string()),
            doc_root_slash: Some(true),
            ..Default::default()
        });
        let files = apache_files(&alice(), &domains);
        let own = &files["site-example.com.conf"];
        assert!(own.contains("DocumentRoot \"/home/alice/public_html/public/\"\n"));
        assert!(own.contains("<Directory \"/home/alice/public_html/public\">"));
        assert!(
            files["site-shop.example.com.conf"].contains("DocumentRoot \"/home/alice/shop\"\n")
        );
    }

    #[test]
    fn php_sends_mail_with_the_panels_program_beside_postfix_and_no_site_names_another() {
        let mut php = wildcard_domains()[0].php.clone();
        php.handler = PhpHandler::Fpm;
        let pool = |php: &PhpSettings, postfix| {
            let isolation = PhpIsolationOptions {
                postfix,
                ..Default::default()
            };
            let opts = FpmPoolOptions {
                isolation,
                ..Default::default()
            };
            render_fpm_pool(&alice(), php, &debian(), &opts)
        };
        let line = format!("php_admin_value[sendmail_path] = \"{SITE_SENDMAIL} -t -i\"\n");
        assert!(pool(&php, true).unwrap().content.contains(&line));
        let relay = pool(&php, false).unwrap().content;
        assert!(!relay.contains("sendmail_path"), "{relay}");
        php.ini.insert(
            "sendmail_path".into(),
            "/usr/sbin/sendmail -t -i -f admin@example.com".into(),
        );
        assert!(pool(&php, true).is_err() && pool(&php, false).is_err());
    }

    /// The run directory is inside the domain's document root: its aliases follow it, a wildcard
    /// with a folder of its own does not, and the program outside it stays in PHP's reach.
    #[test]
    fn a_site_with_a_run_directory_serves_only_that_folder() {
        let mut domains = wildcard_domains();
        domains[0].site = Some(crate::SiteOptions {
            run_directory: Some("public".to_string()),
            ..Default::default()
        });
        let files = apache_files(&alice(), &domains);
        let root = |file: &str| {
            let lines = files[file].lines().map(str::trim);
            lines
                .filter_map(|l| l.strip_prefix("DocumentRoot "))
                .collect::<Vec<_>>()
                .join(",")
        };
        let exact = "site-example.com.conf";
        assert_eq!(root(exact), "\"/home/alice/public_html/public\"");
        assert!(files[exact].contains("<Directory \"/home/alice/public_html/public\">"));
        assert!(!files[exact].contains("\"/home/alice/public_html\""));
        assert_eq!(
            root("wild-197-example.net.conf"),
            "\"/home/alice/public_html/public\""
        );
        assert_eq!(root("wild-197-example.com.conf"), "\"/home/alice/wild\"");
        let (os, server) = (debian(), settings(Engine::Openlitespeed));
        let render =
            render_ols_account(&alice(), &domains, &server, &os, &OlsPhpOptions::default())
                .unwrap();
        let root = |name: &str| {
            let path = format!("/usr/local/lsws/conf/vhosts/{name}/vhconf.conf");
            let conf = render.vhconfs.iter().find(|f| f.path == path).unwrap();
            let mut lines = conf.content.lines().map(str::trim);
            lines
                .find_map(|l| l.strip_prefix("docRoot"))
                .unwrap()
                .trim()
                .to_owned()
        };
        assert_eq!(root("example.com"), "/home/alice/public_html/public");
        assert_eq!(
            root("_wildcard_.example.net"),
            "/home/alice/public_html/public"
        );
        assert_eq!(root("_wildcard_.example.com"), "/home/alice/wild");
        let php = php_isolation(
            &alice(),
            "/home/alice",
            &os,
            &domain(
                "d1",
                "example.com",
                DomainKind::Primary,
                "/home/alice",
                "8.3",
            )
            .php,
            &PhpIsolationOptions::default(),
        )
        .unwrap();
        assert!(php.open_basedir.split(':').any(|d| d == "/home/alice"));
    }

    #[test]
    fn a_suspended_site_answers_with_its_page_at_the_address_asked_for() {
        let mut account = alice();
        account.status = xpanel_core::AccountStatus::Suspended;
        let mut d = domain(
            "d1",
            "example.com",
            DomainKind::Primary,
            "/home/alice/public_html",
            "8.3",
        );
        let ols = render_ols_account(
            &account,
            &[d.clone()],
            &settings(Engine::Openlitespeed),
            &debian(),
            &OlsPhpOptions::default(),
        )
        .unwrap();
        d.php.handler = PhpHandler::Fpm;
        let apache = render_apache_vhosts(
            &account,
            &[d],
            &settings(Engine::Apache),
            &debian(),
            &ApacheVhostOptions::default(),
        )
        .unwrap();
        for (conf, lines) in [
            (
                &apache[0].content,
                [
                    "ErrorDocument 503 /index.html",
                    r#"RedirectMatch 503 "^/(?!index\.html$)""#,
                ],
            ),
            (
                &ols.vhconfs[0].content,
                [
                    "errorpage 503 {",
                    r"RewriteRule ^(?!index\.html$) /index.html [R=503,L]",
                ],
            ),
        ] {
            for line in lines {
                assert!(conf.lines().any(|l| l.trim() == line), "{line}\n{conf}");
            }
            assert!(!conf.contains("302"), "{conf}");
        }
    }

    #[test]
    fn openlitespeed_maps_a_wildcard_with_a_folder_to_a_site_of_its_own() {
        let (os, server) = (debian(), settings(Engine::Openlitespeed));
        let render = render_ols_account(
            &alice(),
            &wildcard_domains(),
            &server,
            &os,
            &OlsPhpOptions::default(),
        )
        .unwrap();
        let conf = |name: &str| {
            let path = format!("/usr/local/lsws/conf/vhosts/{name}/vhconf.conf");
            let found = render.vhconfs.iter().find(|f| f.path == path);
            found.unwrap_or_else(|| panic!("{path}")).content.clone()
        };
        let own = conf("_wildcard_.example.com");
        assert!(own.contains("/home/alice/wild\n"), "{own}");
        assert!(own.contains("*.example.com"), "{own}");
        assert!(own.contains("lsapi:lsphp-alice-83 php"), "{own}");
        assert!(conf("example.com").contains("/home/alice/public_html\n"));
        assert!(conf("_wildcard_.example.net").contains("/home/alice/public_html\n"));
        let file = render_ols_server_config(&server, &os, &[render]).unwrap();
        let maps: Vec<String> = file
            .content
            .lines()
            .filter_map(|l| l.trim().strip_prefix("map "))
            .map(|l| l.trim().to_string())
            .collect();
        assert_eq!(
            maps,
            [
                "example.com example.com, www.example.com, example.net, www.example.net",
                "_wildcard_.example.com *.example.com",
                "_wildcard_.example.net *.example.net",
                "shop.example.com shop.example.com, www.shop.example.com",
            ]
        );
    }

    #[test]
    fn nginx_answers_no_hidden_file_of_a_site_but_the_well_known_ones() {
        let conf = crate::web::render_nginx_site(
            &AccountRenderExt {
                account: alice(),
                bandwidth_limited_month: None,
                extra_ips: Vec::new(),
            },
            &wildcard_domains(),
            &settings(Engine::Apache),
            &[],
            &crate::web::NginxSiteOptions::default(),
        )
        .unwrap();
        let refusal = "location ~ /\\.(?!well-known(?:/|$)) { return 404; }";
        // Once in each server block that hands a site's files out.
        assert!(conf.contains(refusal), "{conf}");
        assert_eq!(
            conf.matches(refusal).count(),
            conf.matches("location / {").count(),
            "{conf}"
        );
    }

    #[test]
    fn a_php_site_hands_one_exact_address_to_the_panel_without_the_visitors_cookies() {
        let nginx = |site_type: SiteType| {
            let mut domains = wildcard_domains();
            domains.iter_mut().for_each(|d| d.site_type = site_type);
            crate::web::render_nginx_site(
                &AccountRenderExt {
                    account: alice(),
                    bandwidth_limited_month: None,
                    extra_ips: Vec::new(),
                },
                &domains,
                &settings(Engine::Apache),
                &[],
                &crate::web::NginxSiteOptions::default(),
            )
            .unwrap()
        };
        let address = format!("location = {} {{", crate::web::SITE_SIGN_IN_PATH);
        let conf = nginx(SiteType::Php);
        let (_, block) = conf.split_once(&address).expect(&conf);
        let (block, _) = block.split_once('}').unwrap();
        for line in [
            "limit_req zone=xpanel_site_sign_in",
            "proxy_set_header Cookie \"\";",
            "proxy_set_header Authorization \"\";",
        ] {
            assert!(block.contains(line), "{line}: {block}");
        }
        assert!(block.contains(crate::web::SITE_SIGN_IN_ROUTE), "{block}");
        assert!(!nginx(SiteType::Static).contains(&address));
    }

    /// Certificates, logs, traffic, suspension and limits stay the parent's: nginx knows no folder.
    #[test]
    fn nginx_answers_a_wildcard_as_its_site_whatever_folder_it_has() {
        let nginx = |domains: &[Domain]| {
            crate::web::render_nginx_site(
                &AccountRenderExt {
                    account: alice(),
                    bandwidth_limited_month: None,
                    extra_ips: Vec::new(),
                },
                domains,
                &settings(Engine::Apache),
                &[],
                &crate::web::NginxSiteOptions::default(),
            )
            .unwrap()
        };
        let own = wildcard_domains();
        let mut shared = wildcard_domains();
        shared[0].wildcard_doc_root = None;
        assert!(nginx(&own).contains("*.example.com"));
        assert_eq!(nginx(&own), nginx(&shared));
    }

    /// `example.net` is another name of the site, `shop.example.com` a site with documents of its
    /// own.
    #[test]
    fn mail_programs_find_their_servers_at_the_domains_with_settings_only() {
        use crate::web::MailAutoconfig;
        let settings_of = |name: &str| MailAutoconfig {
            hostname: "mail.example.com".into(),
            names: vec![
                (format!("autoconfig.{name}"), None),
                (
                    format!("autodiscover.{name}"),
                    Some(crate::mail::MailTls {
                        cert_file: "/m/cert.pem".into(),
                        key_file: "/m/key.pem".into(),
                    }),
                ),
            ],
        };
        let nginx = |domains: &[&str]| {
            let options = crate::web::NginxSiteOptions {
                mail_autoconfig: domains
                    .iter()
                    .map(|d| (d.to_string(), settings_of(d)))
                    .collect(),
                own_mail_documents: ["shop.example.com".to_owned()].into(),
                ..Default::default()
            };
            crate::web::render_nginx_site(
                &AccountRenderExt {
                    account: alice(),
                    bandwidth_limited_month: None,
                    extra_ips: Vec::new(),
                },
                &wildcard_domains(),
                &settings(Engine::Apache),
                &[],
                &options,
            )
            .unwrap()
        };
        assert!(!nginx(&[]).contains("autoconfig"));

        let conf = nginx(&["example.com"]);
        let count = |line: &str| conf.lines().filter(|l| l.trim() == line).count();
        let site = conf.split("# site ").find(|p| p.starts_with("example.com"));
        let servers = site.unwrap().matches("\nserver {").count();
        assert_eq!(
            count("location = /.well-known/autoconfig/mail/config-v1.1.xml {"),
            servers
        );
        assert!(conf.contains("<hostname>mail.example.com</hostname><port>993</port>"));
        assert!(!conf.contains("if ($host = \"example.net\")"), "{conf}");
        // Thunderbird takes the settings over HTTP; Outlook needs the certificate.
        assert_eq!(count("server_name autoconfig.example.com;"), 1);
        assert_eq!(count("server_name autodiscover.example.com;"), 2);
        assert_eq!(count("ssl_certificate /m/cert.pem;"), 1);

        let conf = nginx(&["shop.example.com"]);
        assert!(!conf.contains("/.well-known/autoconfig/"), "{conf}");
        assert!(conf.contains("server_name autoconfig.shop.example.com;"));

        // nginx reads no longer value than this.
        let long = [["a".repeat(61).as_str(); 4].join("."), "test".into()].join(".");
        let xml = crate::web::render_autoconfig_xml(&long, &long).unwrap();
        assert!(xml.len() < 4000, "{}", xml.len());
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
            &OlsPhpOptions {
                isolation: PhpIsolationOptions {
                    postfix: true,
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .unwrap()
    }

    #[test]
    fn an_accounts_part_is_taken_from_the_last_server_config_as_it_was() {
        let os = debian();
        let on = settings(Engine::Openlitespeed);
        let own = account_render();
        let mut bob = alice();
        bob.username = "bob".to_string();
        bob.home = "/home/bob".to_string();
        let mut site = domain(
            "d3",
            "bob.example",
            DomainKind::Primary,
            "/home/bob/public_html",
            "8.3",
        );
        site.account_id = bob.id.clone();
        let other = render_ols_account(&bob, &[site], &on, &os, &OlsPhpOptions::default()).unwrap();
        let config = |accounts: &[OlsAccountRender]| {
            render_ols_server_config(&on, &os, accounts)
                .unwrap()
                .content
        };
        let last = config(&[own, other.clone()]);
        let kept = kept_ols_account(&last, "alice", &BTreeSet::new()).unwrap();
        assert!(kept.vhconfs.is_empty(), "their files stay as they are");
        assert_eq!(config(&[kept, other.clone()]), last);

        // Another account has one of its names since: its virtual host answers it.
        let served = BTreeSet::from(["old.example", "www.old.example"]);
        let kept = kept_ols_account(&last, "alice", &served).unwrap();
        let config = config(&[kept, other]);
        assert!(!config.contains("virtualhost old.example {"), "{config}");
        assert!(config.contains("virtualhost example.com {"), "{config}");
        assert!(kept_ols_account(&last, "carol", &BTreeSet::new()).is_none());
    }

    #[test]
    fn the_server_config_maps_each_site_on_loopback_and_runs_lsphp_as_the_account() {
        let os = debian();
        let file =
            render_ols_server_config(&settings(Engine::Openlitespeed), &os, &[account_render()])
                .unwrap();
        assert_eq!(file.path, "/usr/local/lsws/conf/httpd_config.conf");
        assert_eq!(file.mode, 0o644);
        // Neither engine keeps a limit of its own below the one nginx holds.
        let mut large = settings(Engine::Openlitespeed);
        large.web = Some(crate::types::ServerWebSettings {
            client_max_body_mb: 4096,
            ..Default::default()
        });
        let ols = render_ols_server_base(&large, &os).unwrap();
        assert!(ols.contains("maxReqBodySize          4096M\n"), "{ols}");
        large.engine = Engine::Apache;
        let apache = render_apache_base(&large, &os).unwrap().content;
        assert!(
            apache.contains("\nLimitRequestBody 4294967296\n"),
            "{apache}"
        );
        // A site's `%{HTTPS}` is right only with the module, and Apache starts without it.
        assert!(
            apache.contains(&format!("<IfFile \"{HTTPS_MODULE}\">\n")),
            "{apache}"
        );
        // The first virtual host leaves the server's own name to an account that hosts it.
        let (server, first) = apache.split_once("<VirtualHost ").unwrap();
        assert!(
            server.contains("\nServerName srv.example.test\n"),
            "{server}"
        );
        assert!(
            first.contains("ServerName default.invalid\n") && !first.contains("srv.example.test"),
            "{first}"
        );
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
mime                    conf/mime.properties
errorlog logs/error.log {{
  logLevel                ERROR
  rollingSize             10M
}}
accesslog logs/access.log {{
  rollingSize             10M
  keepDays                1
}}
CGIRLimit {{
  maxCGIInstances         20
  minUID                  11
  minGID                  10
}}
accessControl {{
  allow                   ALL, 127.0.0.1T, ::1T
}}
fileAccessControl {{
  requiredPermissionMask  000
}}
tuning {{
  maxReqBodySize          128M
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
        let site = |to: &str, keep_path| {
            let mut d = domain(
                "d1",
                "old.example",
                DomainKind::Primary,
                "/home/alice/public_html",
                "8.3",
            );
            d.redirect = Some(DomainRedirect {
                to: to.to_string(),
                code: 301,
                keep_path,
            });
            d
        };
        let new = "https://new.example/";
        // Apache and nginx serve PHP through FPM; lsphp is OpenLiteSpeed's.
        let fpm = |to: &str, keep_path| {
            let mut d = site(to, keep_path);
            d.php.handler = PhpHandler::Fpm;
            d
        };
        let apache = |to: &str, keep_path| {
            render_apache_vhosts(
                &alice(),
                &[fpm(to, keep_path)],
                &settings(Engine::Apache),
                &debian(),
                &ApacheVhostOptions::default(),
            )
            .unwrap()[0]
                .content
                .clone()
        };
        let ols = |to: &str, keep_path| {
            render_ols_account(
                &alice(),
                &[site(to, keep_path)],
                &settings(Engine::Openlitespeed),
                &debian(),
                &OlsPhpOptions::default(),
            )
            .unwrap()
            .vhconfs[0]
                .content
                .clone()
        };
        let nginx = |to: &str, keep_path| {
            crate::web::render_nginx_site(
                &AccountRenderExt {
                    account: alice(),
                    bandwidth_limited_month: None,
                    extra_ips: Vec::new(),
                },
                &[fpm(to, keep_path)],
                &settings(Engine::Apache),
                &[],
                &crate::web::NginxSiteOptions::default(),
            )
            .unwrap()
        };
        let has = |text: &str, line: &str| text.lines().any(|l| l.trim() == line);
        assert!(has(
            &apache(new, true),
            r#"Redirect 301 "/" "https://new.example/""#
        ));
        assert!(has(
            &apache(new, false),
            r#"RedirectMatch 301 "^/" "https://new.example/""#
        ));
        assert!(has(
            &ols(new, true),
            "RewriteRule ^/?(.*)$ https://new.example/$1 [R=301,L]"
        ));
        assert!(!ols(new, true).contains("context /"));
        assert!(has(
            &ols(new, false),
            "location                https://new.example/"
        ));
        assert!(has(
            &nginx(new, true),
            r#"return 301 "https://new.example$request_uri";"#
        ));
        assert!(has(
            &nginx(new, false),
            r#"return 301 "https://new.example/";"#
        ));
        // Without a scheme the target is asked for with the visitor's own.
        let rule = "RewriteRule ^/?(.*)$ %{HTTP:X-Forwarded-Proto}://new.example/$1 [R=301,L]";
        assert!(has(&apache("//new.example/", true), "RewriteEngine On"));
        assert!(has(&apache("//new.example/", true), rule));
        assert!(has(&ols("//new.example/", true), rule));
        assert!(has(
            &nginx("//new.example/", true),
            r#"return 301 "$scheme://new.example$request_uri";"#
        ));
        // A target with a query cannot take the path after it, and one without a scheme always does.
        for (to, keep_path) in [
            ("https://new.example/?from=old", true),
            ("//new.example/?from=old", true),
            ("//new.example/", false),
            ("///new.example/", true),
            ("//", true),
        ] {
            let bad = site(to, keep_path);
            assert!(
                crate::validate::assert_domain_belongs(&alice(), &bad).is_err(),
                "{to}"
            );
        }
    }

    #[test]
    fn a_site_without_a_certificate_answers_https_and_redirects_to_it_only_once_it_has_one() {
        let render = |certs: &[Certificate], refuse_https| {
            let mut d = domain(
                "d1",
                "example.com",
                DomainKind::Primary,
                "/home/alice/public_html",
                "8.3",
            );
            d.php.handler = PhpHandler::Fpm;
            d.force_https = Some(true);
            d.certificate_id = certs.first().map(|c| c.id.clone());
            let mut s = settings(Engine::Apache);
            s.default_site = Some(crate::types::DefaultSitePolicy {
                response: crate::types::DefaultSiteResponse::Reject,
                redirect_to: None,
                site: None,
                refuse_https,
            });
            crate::web::render_nginx_site(
                &AccountRenderExt {
                    account: alice(),
                    bandwidth_limited_month: None,
                    extra_ips: Vec::new(),
                },
                &[d],
                &s,
                certs,
                &crate::web::NginxSiteOptions::default(),
            )
            .unwrap()
        };
        let own = format!("ssl_certificate {};", crate::web::DEFAULT_TLS_CERT);
        let to_https = "return 301 https://$host$request_uri;";
        let bare = render(&[], false);
        assert!(bare.contains(&own), "{bare}");
        assert!(!bare.contains(to_https), "{bare}");
        // The names of one site share one server, with its folder.
        assert_eq!(bare.matches("listen 443 ").count(), 1, "{bare}");
        let backend = "proxy_pass http://127.0.0.1:8080;";
        assert_eq!(bare.matches(backend).count(), 2, "{bare}");
        // A server set to refuse HTTPS for a name without a certificate still does.
        assert!(!render(&[], true).contains("listen 443 "));
        let cert = Certificate {
            id: "11111111-1111-4111-8111-111111111111".to_string(),
            account_id: Some("acc_1".to_string()),
            names: vec!["example.com".to_string(), "www.example.com".to_string()],
            source: CertificateSource::Acme,
            challenge: None,
            not_after: "2027-03-01T00:00:00.000Z".to_string(),
            auto_renew: true,
        };
        let covered = render(&[cert], false);
        assert!(!covered.contains(&own), "{covered}");
        assert!(covered.contains(to_https), "{covered}");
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
            "  add                     lsapi:lsphp-alice-83 phtml",
            "  php_admin_value open_basedir \"/home/alice:/home/alice/tmp\"",
            "  php_admin_value sendmail_path \"/opt/xpanel/current/rust/bin/xpanel-sendmail -t -i\"",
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
    fn a_site_without_an_index_has_the_default_page_on_openlitespeed_too() {
        let render = |scope: Option<&str>, index: Option<&[&str]>| {
            let opts = OlsPhpOptions {
                page_scope: scope.map(str::to_owned),
                ..OlsPhpOptions::default()
            };
            let mut site = domain(
                "d1",
                "example.com",
                DomainKind::Primary,
                "/home/alice/public_html",
                "8.3",
            );
            site.index_files = index.map(|names| names.iter().map(|n| (*n).to_owned()).collect());
            let server = settings(Engine::Openlitespeed);
            let r = render_ols_account(&alice(), &[site], &server, &debian(), &opts).unwrap();
            r.vhconfs[0].content.clone()
        };
        let page = render(Some("root"), Some(&["home.html", "main.php"]));
        let folder = account_page_dir(AccountPageKind::Default, Some("root")).unwrap();
        let expected = format!(
            "context /.xpanel-page/ {{
  location                {folder}/
  allowBrowse             1
}}
rewrite {{
  enable                  1
  autoLoadHtaccess        1
  rules                   <<<END_rules
  RewriteCond %{{DOCUMENT_ROOT}}/.htaccess !-f
  RewriteCond %{{DOCUMENT_ROOT}}/home.html !-f
  RewriteCond %{{DOCUMENT_ROOT}}/main.php !-f
  RewriteRule ^/$ /.xpanel-page/index.html [L]
  END_rules
}}
"
        );
        assert!(page.contains(&expected), "{page}");
        assert!(!render(None, None).contains("RewriteRule"));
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
            // A program that names a folder of its own for its sessions keeps it.
            "php_value session.save_path \"/home/alice/tmp\"".to_owned(),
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
        assert!(
            pool.contains("php_value[session.save_path] = /home/alice/tmp\n"),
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
        for version in ["5.4", "5.6", "7.0", "7.4", "8.5", "8.6"] {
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
            assert!(pool.contains("env[TMPDIR] = /home/alice/tmp"), "{pool}");
            assert_eq!(pool.contains("sys_temp_dir"), version != "5.4", "{pool}");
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
        let err = crate::profiles::install_configuration(&debian(), &opts, None).unwrap_err();
        assert_eq!(err.code, ErrorCode::EngineUnavailable);
        assert_eq!(err.detail["reason"], "host_gated");
        assert!(err.message.contains("LiteSpeed repository"));
    }
}
