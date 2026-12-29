//! phpMyAdmin access and single sign-on.
//!
//! Access: one nginx server on its own ports in front of one on-demand PHP-FPM pool, rendered
//! into every generation of a host with the package. Nothing runs until an operator installs
//! phpMyAdmin; idle, only the FPM master stays.
//!
//! Sign-on (phpMyAdmin's "signon" authentication): the agent creates a short-lived MariaDB user
//! scoped to the caller, writes a single-use ticket into a root-owned directory, and the reviewed
//! PHP bridge exchanges the ticket for the signon session once. No password is ever sent to the
//! browser; the browser receives only the 256-bit ticket.

use std::collections::BTreeSet;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;
use xpanel_core::{ErrorCode, OsFamily, Result};
use xpanel_os::mail::MailTls;
use xpanel_os::types::XpanelOsProfile;
use xpanel_os::validate::PANEL_TOOL_PHP_VERSIONS;

use crate::crypto_util::{base64url_encode, hex_encode, sha256_hex};
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::{HostAction, LinuxHostExecutor};
use crate::ports::StateSnapshot;
use crate::reconciler::RenderedConfigFile;
use crate::server_health::iso_millis;

/// Saved access settings, relative to the state root.
pub const ACCESS_STATE: &str = "server/panel/phpmyadmin-access.json";
pub const UNIT: &str = "xpanel-phpmyadmin-fpm.service";
pub const SIGNON_CONFIG_PATH: &str = "/etc/xpanel/database-web-clients.json";
pub const TICKET_DIR: &str = "/var/lib/xpanel-phpmyadmin";
pub const HTPASSWD: &str = "/etc/nginx/xpanel-phpmyadmin.htpasswd";
pub const TICKET_SECONDS: i64 = 60;
pub const SESSION_SECONDS: i64 = 1800;
const SESSION_NAME: &str = "xPanelSignon";
const FPM_CONF: &str = "/etc/xpanel/phpmyadmin-fpm.conf";
const RUN_DIR: &str = "/run/xpanel-phpmyadmin";
const MAX_SSO_USERS: usize = 1000;
/// 8008 and 8009 already carry `http_port_t` on EL, so SELinux lets nginx bind them; other
/// ports stay refused there.
pub const EL_PORTS: &[u16] = &[81, 488, 8008, 8009, 9000];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BasicAuth {
    pub user: String,
    pub hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Access {
    pub public_access: bool,
    pub http_port: Option<u16>,
    pub https_port: u16,
    pub php_version: Option<String>,
    pub basic_auth: Option<BasicAuth>,
}

impl Default for Access {
    fn default() -> Self {
        Self {
            public_access: false,
            http_port: Some(8008),
            https_port: 8009,
            php_version: None,
            basic_auth: None,
        }
    }
}

pub fn valid_auth_user(user: &str) -> bool {
    (1..=32).contains(&user.len())
        && user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// The saved file as written by the panel; anything else keeps the private defaults.
pub fn parse_access(raw: &Value) -> Option<Access> {
    let access: Access = serde_json::from_value(raw.clone()).ok()?;
    let ports_ok = access.https_port != 0
        && access.http_port != Some(0)
        && access.http_port != Some(access.https_port);
    let php_ok = access
        .php_version
        .as_deref()
        .is_none_or(|v| PANEL_TOOL_PHP_VERSIONS.contains(&v));
    let auth_ok = access.basic_auth.as_ref().is_none_or(|a| {
        valid_auth_user(&a.user)
            && a.hash.starts_with("$6$")
            && (23..=123).contains(&a.hash.len())
            && a.hash[3..]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'/' | b'$' | b'='))
    });
    (ports_ok && php_ok && auth_ok).then_some(access)
}

pub fn read_access(state_root: &Path) -> Access {
    std::fs::read_to_string(state_root.join(ACCESS_STATE))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| parse_access(&v))
        .unwrap_or_default()
}

pub fn root_dir(family: OsFamily) -> &'static str {
    if family == OsFamily::Rhel {
        "/usr/share/phpMyAdmin"
    } else {
        "/usr/share/phpmyadmin"
    }
}

fn config_path(family: OsFamily) -> &'static str {
    if family == OsFamily::Rhel {
        "/etc/phpMyAdmin/config.inc.php"
    } else {
        "/etc/phpmyadmin/conf.d/90-xpanel-signon.php"
    }
}

pub fn installed(family: OsFamily) -> bool {
    Path::new(&format!("{}/index.php", root_dir(family))).is_file()
}

/// The lowest PHP the packaged phpMyAdmin starts on, as its own first page states it (`80200`). A
/// package that shares the system's PHP libraries asks for a newer one than the release does.
fn least_php(first_page: &str) -> Option<u32> {
    let after = first_page.split_once("PHP_VERSION_ID < ")?.1;
    let end = after.find(|c: char| !c.is_ascii_digit())?;
    after[..end].parse().ok()
}

fn reaches(version: &str, least: u32) -> bool {
    let id = version
        .split_once('.')
        .and_then(|(major, minor)| Some((major.parse::<u32>().ok()?, minor.parse::<u32>().ok()?)));
    id.is_some_and(|(major, minor)| major * 10_000 + minor * 100 >= least)
}

/// The PHP versions the installed phpMyAdmin runs on, newest last. A site may run an older or newer
/// PHP; phpMyAdmin stays inside the range it supports.
fn supported_php(profile: &XpanelOsProfile) -> Vec<&'static str> {
    let least = std::fs::read_to_string(format!("{}/index.php", root_dir(profile.family)))
        .ok()
        .and_then(|page| least_php(&page))
        .unwrap_or(0);
    PANEL_TOOL_PHP_VERSIONS
        .iter()
        .copied()
        .filter(|v| reaches(v, least))
        .collect()
}

/// Those of [`supported_php`] that have an FPM binary on this host.
pub fn php_versions(profile: &XpanelOsProfile) -> Vec<String> {
    supported_php(profile)
        .into_iter()
        .filter(|v| {
            profile
                .php_fpm_binary(v)
                .is_ok_and(|b| Path::new(&b).is_file())
        })
        .map(str::to_owned)
        .collect()
}

/// The saved version, or the newest offered: a server may have saved one its package does not start
/// on, or have lost it since.
fn serving(saved: Option<&str>, mut offered: Vec<String>) -> Option<String> {
    match saved.and_then(|v| offered.iter().position(|o| o == v)) {
        Some(at) => Some(offered.swap_remove(at)),
        None => offered.pop(),
    }
}

/// What the compiler renders for this host: the package, the chosen PHP-FPM and the panel
/// address the sign-on returns to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostView {
    pub access: Access,
    pub root: String,
    pub binary: String,
    pub hostname: Option<String>,
    pub panel_port: Option<u16>,
    pub tls: MailTls,
}

/// The certificate of the name a browser opens phpMyAdmin under, or the server's self-signed one.
pub fn certificate(snapshot: &StateSnapshot, name: &str) -> MailTls {
    crate::mail_certificate::covering(snapshot, name).unwrap_or_else(|| MailTls {
        cert_file: xpanel_os::web::DEFAULT_TLS_CERT.to_owned(),
        key_file: xpanel_os::web::DEFAULT_TLS_KEY.to_owned(),
    })
}

/// The pair the written site names, where there is one.
pub fn served_certificate(profile: &XpanelOsProfile) -> Option<MailTls> {
    let site = std::fs::read_to_string(site_path(profile)).ok()?;
    let named = |directive: &str| {
        let mut lines = site.lines().map(str::trim);
        let value = lines.find_map(|l| l.strip_prefix(directive)?.strip_suffix(';'));
        value.map(str::to_owned)
    };
    Some(MailTls {
        cert_file: named("ssl_certificate ")?,
        key_file: named("ssl_certificate_key ")?,
    })
}

fn site_path(profile: &XpanelOsProfile) -> String {
    format!("{}/xpanel-phpmyadmin.conf", profile.paths.nginx_vhost_dir)
}

/// `None` without the package or a PHP-FPM it runs on.
pub fn observe(
    profile: &XpanelOsProfile,
    state_root: &Path,
    server: Option<(&str, u16)>,
    tls: MailTls,
) -> Option<HostView> {
    if !installed(profile.family) {
        return None;
    }
    let access = read_access(state_root);
    let version = serving(access.php_version.as_deref(), php_versions(profile))?;
    let binary = profile.php_fpm_binary(&version).ok()?;
    Some(HostView {
        access: Access {
            php_version: Some(version),
            ..access
        },
        root: root_dir(profile.family).to_owned(),
        binary,
        hostname: server.map(|s| s.0.to_owned()),
        panel_port: server.map(|s| s.1),
        tls,
    })
}

pub fn render_nginx(view: &HostView) -> String {
    let access = &view.access;
    let mut lines = vec![
        "# Managed by xPanel: phpMyAdmin access".to_owned(),
        "server {".to_owned(),
    ];
    if let Some(p) = access.http_port {
        lines.push(format!("    listen {p};"));
        lines.push(format!("    listen [::]:{p};"));
    }
    lines.push(format!("    listen {} ssl;", access.https_port));
    lines.push(format!("    listen [::]:{} ssl;", access.https_port));
    lines.extend([
        "    server_name _;".to_owned(),
        format!("    ssl_certificate {};", view.tls.cert_file),
        format!("    ssl_certificate_key {};", view.tls.key_file),
        format!("    root {};", view.root),
        "    index index.php;".to_owned(),
    ]);
    if !access.public_access {
        lines
            .extend(["    allow 127.0.0.1;", "    allow ::1;", "    deny all;"].map(str::to_owned));
    }
    if access.basic_auth.is_some() {
        lines.push("    auth_basic \"phpMyAdmin\";".to_owned());
        lines.push(format!("    auth_basic_user_file {HTPASSWD};"));
    }
    lines.extend(
        [
            "    location ~ ^/(?:setup|libraries|templates|sql|vendor|config)(?:/|$) { return 404; }",
            "    location ~ \\.php$ {",
            "        try_files $uri =404;",
            "        include fastcgi_params;",
            "        fastcgi_param SCRIPT_FILENAME $document_root$fastcgi_script_name;",
            "        fastcgi_param HTTPS $https if_not_empty;",
        ]
        .map(str::to_owned),
    );
    lines.push(format!("        fastcgi_pass unix:{RUN_DIR}/fpm.sock;"));
    lines.extend(["    }", "}", ""].map(str::to_owned));
    lines.join("\n")
}

/// An import takes files as large as a site may upload.
pub fn render_fpm(profile: &XpanelOsProfile, upload_mb: u64) -> String {
    let web = &profile.paths.apache_user;
    let nginx = &profile.paths.nginx_user;
    [
        "; Managed by xPanel: phpMyAdmin PHP-FPM".to_owned(),
        "[global]".to_owned(),
        format!("pid = {RUN_DIR}/fpm.pid"),
        "error_log = syslog".to_owned(),
        "syslog.ident = xpanel-phpmyadmin".to_owned(),
        "daemonize = no".to_owned(),
        "[phpmyadmin]".to_owned(),
        format!("user = {web}"),
        format!("group = {web}"),
        format!("listen = {RUN_DIR}/fpm.sock"),
        format!("listen.owner = {nginx}"),
        format!("listen.group = {nginx}"),
        "listen.mode = 0600".to_owned(),
        // ondemand: no worker while nobody uses the client, which keeps the 1 GB budget.
        "pm = ondemand".to_owned(),
        "pm.max_children = 3".to_owned(),
        "pm.process_idle_timeout = 30s".to_owned(),
        "pm.max_requests = 200".to_owned(),
        "security.limit_extensions = .php".to_owned(),
        "php_admin_value[memory_limit] = 128M".to_owned(),
        format!("php_admin_value[post_max_size] = {upload_mb}M"),
        format!("php_admin_value[upload_max_filesize] = {upload_mb}M"),
        "php_admin_flag[expose_php] = off".to_owned(),
        String::new(),
    ]
    .join("\n")
}

pub fn render_unit(binary: &str) -> String {
    format!(
        "[Unit]\nDescription=xPanel phpMyAdmin PHP-FPM\nAfter=network.target\n\n[Service]\n\
ExecStart={binary} --nodaemonize --fpm-config {FPM_CONF}\nExecReload=/bin/kill -USR2 $MAINPID\n\
RuntimeDirectory=xpanel-phpmyadmin\nRuntimeDirectoryMode=0755\nRestart=on-failure\n\n\
[Install]\nWantedBy=multi-user.target\n"
    )
}

/// The installer-written sign-on configuration the agent trusts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SignonConfig {
    pub signon_url: String,
    pub return_url: String,
    pub ticket_directory: String,
    pub ticket_group: String,
    pub bridge_path: String,
    pub config_path: String,
}

/// Sign-on is rendered only while a browser can reach the client: with public access off the
/// panel button reports not configured.
pub fn signon_config(profile: &XpanelOsProfile, view: &HostView) -> Option<SignonConfig> {
    if !view.access.public_access {
        return None;
    }
    let host = view.hostname.as_deref()?;
    let panel_port = view.panel_port?;
    Some(SignonConfig {
        signon_url: format!(
            "https://{host}:{}/xpanel-signon.php",
            view.access.https_port
        ),
        return_url: format!("https://{host}:{panel_port}/"),
        ticket_directory: TICKET_DIR.to_owned(),
        ticket_group: profile.paths.apache_user.clone(),
        bridge_path: format!("{}/xpanel-signon.php", view.root),
        config_path: config_path(profile.family).to_owned(),
    })
}

pub(crate) fn safe_https_url(value: &str, query: bool) -> bool {
    let Some(rest) = value.strip_prefix("https://") else {
        return false;
    };
    value.len() <= 512
        && !rest.contains(['@', '#', '\\', ' ', '\'', '"'])
        && (query || !rest.contains('?'))
        && rest.split('/').next().is_some_and(|h| {
            !h.is_empty()
                && h.bytes().all(|b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']')
                })
        })
        && rest.bytes().all(|b| b.is_ascii_graphic())
}

pub(crate) fn safe_php_path(value: &str) -> bool {
    value.starts_with('/')
        && value.ends_with(".php")
        && value.len() <= 256
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'))
        && !value.split('/').any(|p| p == ".." || p == ".")
}

/// Anything unexpected keeps sign-on unavailable.
pub fn parse_signon_config(text: &str) -> Option<SignonConfig> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct File {
        phpmyadmin: SignonConfig,
    }
    let c = serde_json::from_str::<File>(text).ok()?.phpmyadmin;
    let dir_ok = c.ticket_directory == TICKET_DIR;
    let group_ok = c.ticket_group != "root"
        && (1..=32).contains(&c.ticket_group.len())
        && c.ticket_group
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'));
    (dir_ok
        && group_ok
        && safe_https_url(&c.signon_url, false)
        && safe_https_url(&c.return_url, true)
        && safe_php_path(&c.bridge_path)
        && safe_php_path(&c.config_path))
    .then_some(c)
}

pub(crate) fn php_string(value: &str) -> String {
    format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
}

/// The reviewed bridge. rename(2) claims a ticket atomically, so only one request can ever use it.
pub fn render_bridge(config: &SignonConfig) -> String {
    let head = r#"<?php
// xPanel phpMyAdmin single sign-on bridge. Installed verbatim; the xPanel agent verifies its SHA-256.
declare(strict_types=1);
header('Cache-Control: no-store');
header('Referrer-Policy: no-referrer');
header('X-Content-Type-Options: nosniff');
$deny = static function (): void { http_response_code(403); header('Content-Type: text/plain; charset=utf-8'); echo "This sign-on link is invalid, expired or already used.\n"; exit; };
if (($_SERVER['REQUEST_METHOD'] ?? '') !== 'POST') { $deny(); }
$ticket = $_POST['ticket'] ?? '';
if (!is_string($ticket) || preg_match('/\A[A-Za-z0-9_-]{43}\z/', $ticket) !== 1) { $deny(); }
"#;
    let tail = r#"$claimed = $path . '.claimed.' . bin2hex(random_bytes(8));
if (!@rename($path, $claimed)) { $deny(); }
$raw = @file_get_contents($claimed, false, null, 0, 4096);
@unlink($claimed);
$data = is_string($raw) ? json_decode($raw, true, 4) : null;
if (!is_array($data) || !is_string($data['user'] ?? null) || !is_string($data['password'] ?? null) || !is_int($data['expiresAt'] ?? null)
  || preg_match('/\Axpsso-[0-9]{10}-[0-9a-f]{12}\z/', $data['user']) !== 1 || preg_match('/\A[A-Za-z0-9_-]{32}\z/', $data['password']) !== 1 || $data['expiresAt'] < time()) { $deny(); }
session_set_cookie_params(['lifetime' => 0, 'path' => '/', 'secure' => true, 'httponly' => true, 'samesite' => 'Lax']);
"#;
    format!(
        "{head}$path = {} . '/' . hash('sha256', $ticket);\n{tail}session_name({});\nsession_start();\nsession_regenerate_id(true);\n\
$_SESSION['PMA_single_signon_user'] = $data['user'];\n$_SESSION['PMA_single_signon_password'] = $data['password'];\n\
session_write_close();\nheader('Location: ./index.php', true, 303);\n",
        php_string(&config.ticket_directory),
        php_string(SESSION_NAME),
    )
}

/// phpMyAdmin server configuration for the signon method; SignonCookieParams match the bridge.
pub fn render_pma_config(config: &SignonConfig) -> String {
    let temp = if config.config_path == "/etc/phpMyAdmin/config.inc.php" {
        "$cfg['TempDir'] = '/var/lib/phpMyAdmin/temp';\n"
    } else {
        ""
    };
    format!(
        "<?php\n// xPanel single sign-on for phpMyAdmin. Installed verbatim; the xPanel agent verifies its SHA-256.\n\
$cfg['Servers'][1]['auth_type'] = 'signon';\n$cfg['Servers'][1]['host'] = 'localhost';\n\
$cfg['Servers'][1]['SignonSession'] = {};\n\
$cfg['Servers'][1]['SignonCookieParams'] = ['lifetime' => 0, 'path' => '/', 'domain' => '', 'secure' => true, 'httponly' => true, 'samesite' => 'Lax'];\n\
$cfg['Servers'][1]['SignonURL'] = {};\n$cfg['Servers'][1]['LogoutURL'] = {};\n{temp}",
        php_string(SESSION_NAME),
        php_string(&config.return_url),
        php_string(&config.return_url),
    )
}

fn root_file(
    path: impl Into<String>,
    content: String,
    mode: u32,
    group: &str,
) -> RenderedConfigFile {
    RenderedConfigFile {
        path: path.into(),
        content,
        mode,
        owner: "root".to_owned(),
        group: group.to_owned(),
    }
}

/// The files, directories and service steps of one generation.
pub fn compile(
    profile: &XpanelOsProfile,
    view: &HostView,
    upload_mb: u64,
) -> (Vec<RenderedConfigFile>, Vec<HostAction>, Vec<HostAction>) {
    let unit_path = format!("{}/{UNIT}", profile.paths.systemd_dir);
    let mut files = vec![
        root_file(site_path(profile), render_nginx(view), 0o644, "root"),
        root_file(FPM_CONF, render_fpm(profile, upload_mb), 0o644, "root"),
        root_file(unit_path.clone(), render_unit(&view.binary), 0o644, "root"),
    ];
    if let Some(auth) = &view.access.basic_auth {
        files.push(root_file(
            HTPASSWD,
            format!("{}:{}\n", auth.user, auth.hash),
            0o640,
            &profile.paths.nginx_user,
        ));
    }
    if let Some(signon) = signon_config(profile, view) {
        let json =
            serde_json::to_string_pretty(&json!({ "phpmyadmin": signon })).unwrap_or_default();
        files.push(root_file(SIGNON_CONFIG_PATH, json + "\n", 0o644, "root"));
        files.push(root_file(
            signon.bridge_path.clone(),
            render_bridge(&signon),
            0o644,
            "root",
        ));
        files.push(root_file(
            signon.config_path.clone(),
            render_pma_config(&signon),
            0o644,
            "root",
        ));
    }
    let pre = vec![HostAction::EnsureDir {
        path: TICKET_DIR.to_owned(),
        mode: 0o730,
        owner: "root".to_owned(),
        group: profile.paths.apache_user.clone(),
    }];
    let systemd = |verb: &str| HostAction::Systemd {
        verb: verb.to_owned(),
        unit: UNIT.to_owned(),
    };
    let post = vec![
        HostAction::Exec {
            argv: vec![
                view.binary.clone(),
                "--test".to_owned(),
                "--fpm-config".to_owned(),
                FPM_CONF.to_owned(),
            ],
            run_as_user: None,
        },
        HostAction::SystemdDaemonReload,
        systemd("enable"),
        // Another PHP version is another binary in the unit, and a reload keeps the one that runs.
        HostAction::RestartOnChange {
            unit: UNIT.to_owned(),
            inputs: vec![unit_path],
        },
        // A running pool picks up a changed pool file gracefully (USR2).
        systemd("try-reload-or-restart"),
    ];
    (files, pre, post)
}

/// The ports the firewall must pass: a closed port could never answer the 403 that public
/// access off promises.
pub fn ports(view: &HostView) -> BTreeSet<u16> {
    view.access
        .http_port
        .into_iter()
        .chain([view.access.https_port])
        .collect()
}

// ---- sign-on ------------------------------------------------------------------------------

/// The host the sign-on reads and writes; tests script it.
pub trait SignonHost: Sync {
    fn sql(&self, sql: &str) -> impl Future<Output = Result<String>> + Send;
    fn read(&self, path: &str) -> Option<String>;
    /// `(uid, gid, mode & 0o7777, is_dir)` without following a symlink; `None` for a link.
    fn dir(&self, path: &str) -> Option<(u32, u32, u32, bool)>;
    fn write_ticket(&self, dir: &str, name: &str, content: &str, gid: u32) -> Result<()>;
    /// Entry names with their modification time in seconds.
    fn tickets(&self, dir: &str) -> Vec<(String, i64)>;
    fn remove_ticket(&self, dir: &str, name: &str);
}

pub struct LiveHost<'a>(pub &'a LinuxHostExecutor);

impl SignonHost for LiveHost<'_> {
    async fn sql(&self, sql: &str) -> Result<String> {
        self.0.run_mariadb(sql).await
    }

    fn read(&self, path: &str) -> Option<String> {
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.len() > 256 * 1024 {
            return None;
        }
        let mut text = String::new();
        file.read_to_string(&mut text).ok()?;
        Some(text)
    }

    fn dir(&self, path: &str) -> Option<(u32, u32, u32, bool)> {
        let meta = std::fs::symlink_metadata(path).ok()?;
        (!meta.file_type().is_symlink()).then(|| {
            (
                meta.uid(),
                meta.gid(),
                meta.permissions().mode() & 0o7777,
                meta.is_dir(),
            )
        })
    }

    fn write_ticket(&self, dir: &str, name: &str, content: &str, gid: u32) -> Result<()> {
        use std::io::Write;
        let failed = |_| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                "the sign-on ticket could not be written",
            )
        };
        let temporary = format!("{dir}/.{name}.tmp");
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&temporary)
            .map_err(failed)?;
        let written = file
            .write_all(content.as_bytes())
            .and_then(|()| std::os::unix::fs::fchown(&file, Some(0), Some(gid)))
            .and_then(|()| file.set_permissions(std::fs::Permissions::from_mode(0o640)))
            .and_then(|()| file.sync_all())
            .and_then(|()| std::fs::rename(&temporary, format!("{dir}/{name}")))
            .and_then(|()| std::fs::File::open(dir)?.sync_all());
        if let Err(e) = written {
            let _ = std::fs::remove_file(&temporary);
            return Err(failed(e));
        }
        Ok(())
    }

    fn tickets(&self, dir: &str) -> Vec<(String, i64)> {
        std::fs::read_dir(dir)
            .map(|entries| {
                entries
                    .flatten()
                    .take(5000)
                    .filter_map(|e| {
                        let mtime = e.metadata().ok()?.mtime();
                        Some((e.file_name().to_string_lossy().into_owned(), mtime))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn remove_ticket(&self, dir: &str, name: &str) {
        if !name.contains('/') {
            let _ = std::fs::remove_file(format!("{dir}/{name}"));
        }
    }
}

/// `ready`, or why sign-on is off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Ready {
        config: SignonConfig,
        gid: u32,
    },
    Off {
        state: &'static str,
        reason: &'static str,
    },
}

impl Status {
    pub fn public(&self) -> Value {
        match self {
            Status::Ready { .. } => json!({ "state": "ready", "reason": Value::Null }),
            Status::Off { state, reason } => json!({ "state": state, "reason": reason }),
        }
    }
}

/// /etc/group(5): `name:password:GID:members`.
pub fn group_gid(group_file: &str, name: &str) -> Option<u32> {
    group_file.lines().find_map(|line| {
        let mut cols = line.split(':');
        (cols.next() == Some(name))
            .then(|| cols.nth(1).and_then(|g| g.parse().ok()))
            .flatten()
    })
}

pub async fn status(host: &impl SignonHost, installed: bool) -> Status {
    let off = |state, reason| Status::Off { state, reason };
    if !installed {
        return off("not-installed", "package-missing");
    }
    let Some(text) = host.read(SIGNON_CONFIG_PATH) else {
        // Saved access renders the pool; without public access it renders no sign-on, since
        // a browser elsewhere cannot reach a client that answers only locally.
        return if host.read(FPM_CONF).is_some() {
            off("not-configured", "local-only")
        } else {
            off("not-configured", "config-missing")
        };
    };
    let Some(config) = parse_signon_config(&text) else {
        return off("not-configured", "config-invalid");
    };
    for (path, expected, missing, modified) in [
        (
            &config.bridge_path,
            render_bridge(&config),
            "bridge-missing",
            "bridge-modified",
        ),
        (
            &config.config_path,
            render_pma_config(&config),
            "phpmyadmin-config-missing",
            "phpmyadmin-config-modified",
        ),
    ] {
        match host.read(path) {
            None => return off("not-configured", missing),
            Some(t) if sha256_hex(t.as_bytes()) != sha256_hex(expected.as_bytes()) => {
                return off("not-configured", modified);
            }
            Some(_) => {}
        }
    }
    let gid = host
        .read("/etc/group")
        .and_then(|g| group_gid(&g, &config.ticket_group))
        .filter(|g| *g != 0);
    // 0730: the web group may create, rename and remove entries but cannot list tickets; no
    // sticky bit, since the bridge renames root-owned files.
    let Some(gid) =
        gid.filter(|g| host.dir(&config.ticket_directory) == Some((0, *g, 0o730, true)))
    else {
        return off("not-configured", "ticket-directory-unsafe");
    };
    if !host.sql("SELECT 1;").await.is_ok_and(|o| o.trim() == "1") {
        return off("unavailable", "database-admin-unavailable");
    }
    Status::Ready { config, gid }
}

fn sso_user(name: &str) -> Option<i64> {
    let rest = name.strip_prefix("xpsso-")?;
    let (expiry, suffix) = rest.split_once('-')?;
    let ok = expiry.len() == 10
        && expiry.bytes().all(|b| b.is_ascii_digit())
        && suffix.len() == 12
        && suffix
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    ok.then(|| expiry.parse().ok()).flatten()
}

/// Session users carry their expiry in the name, so no other host user is ever matched.
fn sql_user(name: &str) -> String {
    format!("'{name}'@'localhost'")
}

/// Drops expired session users and removes stale tickets.
pub async fn reap(host: &impl SignonHost, dir: &str, now: i64) -> Result<(usize, usize)> {
    let out = host
        .sql(&format!(
            "SELECT User FROM mysql.user WHERE User LIKE 'xpsso-%' AND Host = 'localhost' ORDER BY User LIMIT {};",
            MAX_SSO_USERS + 1
        ))
        .await?;
    let users: Vec<&str> = out.lines().map(str::trim).collect();
    if users.len() > MAX_SSO_USERS {
        return Err(xpanel_err(
            ErrorCode::LimitExceeded,
            "too many phpMyAdmin session users are pending removal",
        ));
    }
    let expired: Vec<&str> = users
        .into_iter()
        .filter(|u| sso_user(u).is_some_and(|e| e <= now))
        .collect();
    for user in &expired {
        host.sql(&format!("DROP USER IF EXISTS {};", sql_user(user)))
            .await?;
    }
    Ok((expired.len(), reap_tickets(host, dir, now)))
}

/// Removes tickets past their expiry, and entries that are not tickets once a ticket's lifetime
/// has passed since they were written.
pub fn reap_tickets(host: &impl SignonHost, dir: &str, now: i64) -> usize {
    let mut tickets = 0;
    for (name, mtime) in host.tickets(dir) {
        let expires = (name.len() == 64
            && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .then(|| host.read(&format!("{dir}/{name}")))
        .flatten()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v["expiresAt"].as_i64());
        let stale = expires.map_or(mtime + TICKET_SECONDS < now, |e| e < now);
        if stale {
            host.remove_ticket(dir, &name);
            tickets += 1;
        }
    }
    tickets
}

/// Who the session user may act for: one account's databases, or the whole server for root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// The databases the saved state gives the account, whatever their names.
    Account {
        databases: Vec<String>,
    },
    Root,
}

/// The session user's grants, proven by reading them back: exactly the account's databases with
/// the panel privileges, or all privileges for root, and never a grant option.
fn grants_proven(scope: &Scope, show_grants: &str, patterns: &BTreeSet<String>) -> bool {
    match scope {
        Scope::Root => {
            let lines: Vec<&str> = show_grants
                .lines()
                .filter(|l| !l.trim().is_empty())
                .collect();
            lines.len() == 1
                && lines[0].starts_with("GRANT ALL PRIVILEGES ON *.* TO ")
                && !lines[0].contains("WITH GRANT OPTION")
        }
        Scope::Account { .. } => {
            crate::mariadb_grants::database_grants_of(show_grants).is_some_and(|held| {
                held.keys().cloned().collect::<BTreeSet<_>>() == *patterns
                    && held
                        .values()
                        .all(|p| p.len() == xpanel_os::db::MARIADB_PRIVILEGES.len())
            }) && !show_grants.contains("WITH GRANT OPTION")
        }
    }
}

/// Creates the session user, proves its exact grants, then writes the single-use ticket.
/// `random` holds 6 bytes of user suffix, 24 of password and 32 of ticket.
pub async fn issue(
    host: &impl SignonHost,
    scope: &Scope,
    config: &SignonConfig,
    gid: u32,
    now: i64,
    random: &[u8; 62],
) -> Result<Value> {
    let session_expires = now + SESSION_SECONDS;
    let ticket_expires = now + TICKET_SECONDS;
    let user = format!("xpsso-{session_expires:010}-{}", hex_encode(&random[..6]));
    let password = base64url_encode(&random[6..30]);
    let ticket = base64url_encode(&random[30..]);
    let mut patterns = BTreeSet::new();
    let grants: Vec<String> = match scope {
        Scope::Root => vec![format!(
            "GRANT ALL PRIVILEGES ON *.* TO {};",
            sql_user(&user)
        )],
        Scope::Account { databases } => {
            let privileges = xpanel_os::db::MARIADB_PRIVILEGES.join(", ");
            let mut out = Vec::new();
            for name in databases.iter().collect::<BTreeSet<_>>() {
                let pattern = xpanel_os::validate::db_grant_pattern(name)?;
                out.push(format!(
                    "GRANT {privileges} ON {}.* TO {};",
                    xpanel_os::db::quote_ident(&pattern)?,
                    sql_user(&user)
                ));
                patterns.insert(pattern);
            }
            out
        }
    };
    let hash = xpanel_os::db::mysql_native_password_hash(&password)?;
    let create = format!(
        "CREATE USER {} IDENTIFIED BY PASSWORD '{hash}' WITH MAX_USER_CONNECTIONS 10;\n{}",
        sql_user(&user),
        grants.join("\n")
    );
    let unavailable = || {
        xpanel_err_detail(
            ErrorCode::ServiceUnavailable,
            "the phpMyAdmin session could not be prepared",
            &[("stateChanged", json!(false))],
        )
    };
    if host.sql(&create).await.is_err() {
        let _ = host
            .sql(&format!("DROP USER IF EXISTS {};", sql_user(&user)))
            .await;
        return Err(unavailable());
    }
    let proven = host
        .sql(&format!("SHOW GRANTS FOR {};", sql_user(&user)))
        .await
        .is_ok_and(|g| grants_proven(scope, &g, &patterns));
    let content =
        json!({ "user": user, "password": password, "expiresAt": ticket_expires }).to_string();
    let name = sha256_hex(ticket.as_bytes());
    if !proven
        || host
            .write_ticket(&config.ticket_directory, &name, &content, gid)
            .is_err()
    {
        // A session user without a ticket has a password nobody holds; the reaper drops it too.
        let _ = host
            .sql(&format!("DROP USER IF EXISTS {};", sql_user(&user)))
            .await;
        return Err(unavailable());
    }
    let at = |s: i64| {
        OffsetDateTime::from_unix_timestamp(s)
            .map(iso_millis)
            .unwrap_or_default()
    };
    Ok(json!({
        "client": "phpmyadmin",
        "action": config.signon_url,
        "ticket": ticket,
        "expiresAt": at(ticket_expires),
        "sessionExpiresAt": at(session_expires),
    }))
}

pub fn random_bytes() -> Result<[u8; 62]> {
    let mut bytes = [0u8; 62];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|_| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                "secure random values are unavailable",
            )
        })?;
    Ok(bytes)
}

/// Issues a sign-on for `scope` after reaping expired users and tickets; refuses with the
/// readiness reason when the host is not ready.
pub async fn sign_on(host: &impl SignonHost, family: OsFamily, scope: &Scope) -> Result<Value> {
    let (config, gid) = match status(host, installed(family)).await {
        Status::Ready { config, gid } => (config, gid),
        Status::Off { reason, .. } => {
            return Err(xpanel_err_detail(
                ErrorCode::PreconditionFailed,
                if reason == "package-missing" {
                    "phpMyAdmin is not installed; install it from the Software center, then publish it on the phpMyAdmin page. Nothing was created"
                } else {
                    "phpMyAdmin sign-on is not available on this server; nothing was created"
                },
                &[("stateChanged", json!(false)), ("reason", json!(reason))],
            ));
        }
    };
    let now = OffsetDateTime::now_utc().unix_timestamp();
    // Expired users are retried on the next sign-on.
    let _ = reap(host, &config.ticket_directory, now).await;
    issue(host, scope, &config, gid, now, &random_bytes()?).await
}

// ---- routes --------------------------------------------------------------------------------

/// Sign-on takes an empty JSON object, and nothing else.
pub(crate) fn empty_body(body: &Value) -> Result<()> {
    if body.is_null() || body.as_object().is_some_and(serde_json::Map::is_empty) {
        Ok(())
    } else {
        Err(xpanel_err(
            ErrorCode::Validation,
            "sign-on takes an empty JSON object",
        ))
    }
}

/// `GET /host/databases/web-clients`: the server-wide readiness.
pub async fn root_view(state: &crate::routes::AgentAppState) -> Result<Value> {
    let installed = installed(state.os.family);
    let status = status(&LiveHost(&state.executor), installed).await;
    Ok(json!({
        "client": "phpmyadmin",
        "installed": installed,
        "signon": status.public(),
        "ticketSeconds": TICKET_SECONDS,
        "sessionSeconds": SESSION_SECONDS,
        "phppgadmin": crate::phppgadmin::installed(state.os.family),
    }))
}

/// `POST /host/databases/web-clients/phpmyadmin/sign-on`: a server-wide session for root.
pub async fn root_sign_on(state: &crate::routes::AgentAppState, body: &Value) -> Result<Value> {
    empty_body(body)?;
    sign_on(&LiveHost(&state.executor), state.os.family, &Scope::Root).await
}

/// `GET /host/databases/phpmyadmin-access`: what the access page may offer on this host.
pub fn host_facts(state: &crate::routes::AgentAppState) -> Result<Value> {
    let profile = xpanel_os::profiles::profile_for_supported_os(&state.os)?;
    Ok(json!({
        "installed": installed(state.os.family),
        "phpVersions": php_versions(&profile),
        "supportedPhp": supported_php(&profile),
        "allowedPorts": (state.os.family == OsFamily::Rhel).then_some(EL_PORTS),
    }))
}

/// The account's live MariaDB databases, as saved.
fn account_databases(
    state: &crate::routes::AgentAppState,
    acc: &crate::ports::AccountRecord,
) -> Result<Vec<String>> {
    Ok(state
        .store
        .list_databases(&acc.account.id)?
        .into_iter()
        .filter(|d| {
            d.trashed_at.is_none() && d.engine != "postgresql" && d.account_id == acc.account.id
        })
        .map(|d| d.name)
        .collect())
}

/// `GET /accounts/{username}/database-engines/phpmyadmin`.
pub async fn account_view(
    state: &crate::routes::AgentAppState,
    acc: &crate::ports::AccountRecord,
) -> Result<Value> {
    let installed = installed(state.os.family);
    let status = status(&LiveHost(&state.executor), installed).await;
    Ok(json!({
        "context": { "accountId": acc.account.id, "username": acc.account.username },
        "client": "phpmyadmin",
        "installed": installed,
        "signon": status.public(),
        "databases": account_databases(state, acc)?.len(),
        "ticketSeconds": TICKET_SECONDS,
        "sessionSeconds": SESSION_SECONDS,
    }))
}

/// `POST /accounts/{username}/database-engines/phpmyadmin/sign-on`: a session limited to the
/// account's own databases.
pub async fn account_sign_on(
    state: &crate::routes::AgentAppState,
    acc: &crate::ports::AccountRecord,
    body: &Value,
) -> Result<Value> {
    empty_body(body)?;
    let scope = Scope::Account {
        databases: account_databases(state, acc)?,
    };
    sign_on(&LiveHost(&state.executor), state.os.family, &scope).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Fake {
        files: Mutex<BTreeMap<String, String>>,
        sql: Mutex<Vec<String>>,
        grants: String,
        dir: Option<(u32, u32, u32, bool)>,
        users: String,
        tickets: Mutex<Vec<(String, i64)>>,
    }

    impl SignonHost for Fake {
        async fn sql(&self, sql: &str) -> Result<String> {
            self.sql.lock().unwrap().push(sql.to_owned());
            Ok(if sql.starts_with("SHOW GRANTS") {
                self.grants.clone()
            } else if sql.starts_with("SELECT User") {
                self.users.clone()
            } else if sql == "SELECT 1;" {
                "1\n".to_owned()
            } else {
                String::new()
            })
        }
        fn read(&self, path: &str) -> Option<String> {
            self.files.lock().unwrap().get(path).cloned()
        }
        fn dir(&self, _: &str) -> Option<(u32, u32, u32, bool)> {
            self.dir
        }
        fn write_ticket(&self, dir: &str, name: &str, content: &str, gid: u32) -> Result<()> {
            assert_eq!(gid, 33);
            self.files
                .lock()
                .unwrap()
                .insert(format!("{dir}/{name}"), content.to_owned());
            Ok(())
        }
        fn tickets(&self, _: &str) -> Vec<(String, i64)> {
            self.tickets.lock().unwrap().clone()
        }
        fn remove_ticket(&self, dir: &str, name: &str) {
            self.files.lock().unwrap().remove(&format!("{dir}/{name}"));
            self.tickets.lock().unwrap().retain(|t| t.0 != name);
        }
    }

    fn config() -> SignonConfig {
        SignonConfig {
            signon_url: "https://host.example:8009/xpanel-signon.php".into(),
            return_url: "https://host.example:2083/".into(),
            ticket_directory: TICKET_DIR.into(),
            ticket_group: "www-data".into(),
            bridge_path: "/usr/share/phpmyadmin/xpanel-signon.php".into(),
            config_path: "/etc/phpmyadmin/conf.d/90-xpanel-signon.php".into(),
        }
    }

    fn ready_fake() -> Fake {
        let c = config();
        let fake = Fake {
            dir: Some((0, 33, 0o730, true)),
            ..Fake::default()
        };
        let mut files = fake.files.lock().unwrap();
        files.insert(
            SIGNON_CONFIG_PATH.into(),
            serde_json::to_string(&json!({ "phpmyadmin": c })).unwrap(),
        );
        files.insert(c.bridge_path.clone(), render_bridge(&c));
        files.insert(c.config_path.clone(), render_pma_config(&c));
        files.insert("/etc/group".into(), "root:x:0:\nwww-data:x:33:\n".into());
        drop(files);
        fake
    }

    const GRANTS: &str = "GRANT USAGE ON *.* TO `xpsso-0000001800-0a0a0a0a0a0a`@`localhost` IDENTIFIED BY PASSWORD '*AB'\n\
GRANT SELECT, INSERT, UPDATE, DELETE, CREATE, DROP, INDEX, ALTER, CREATE TEMPORARY TABLES, LOCK TABLES, EXECUTE, CREATE VIEW, SHOW VIEW, CREATE ROUTINE, ALTER ROUTINE, EVENT, TRIGGER, REFERENCES ON `alice\\_shop`.* TO `xpsso-0000001800-0a0a0a0a0a0a`@`localhost`\n";

    fn account_scope() -> Scope {
        Scope::Account {
            databases: vec!["alice_shop".into()],
        }
    }

    #[tokio::test]
    async fn private_access_reports_local_only_not_a_missing_config() {
        let fake = Fake::default();
        assert_eq!(
            status(&fake, true).await.public(),
            json!({ "state": "not-configured", "reason": "config-missing" })
        );
        fake.files
            .lock()
            .unwrap()
            .insert(FPM_CONF.into(), "[pool]\n".into());
        assert_eq!(
            status(&fake, true).await.public(),
            json!({ "state": "not-configured", "reason": "local-only" })
        );
    }

    #[tokio::test]
    async fn status_reports_each_missing_piece_and_ready_last() {
        let fake = ready_fake();
        assert_eq!(
            status(&fake, false).await.public(),
            json!({ "state": "not-installed", "reason": "package-missing" })
        );
        let c = config();
        assert!(matches!(
            status(&fake, true).await,
            Status::Ready { gid: 33, .. }
        ));
        fake.files
            .lock()
            .unwrap()
            .insert(c.bridge_path.clone(), "<?php echo 1;".into());
        assert_eq!(
            status(&fake, true).await,
            Status::Off {
                state: "not-configured",
                reason: "bridge-modified"
            }
        );
        let unsafe_dir = Fake {
            dir: Some((0, 33, 0o777, true)),
            ..ready_fake()
        };
        assert_eq!(
            status(&unsafe_dir, true).await,
            Status::Off {
                state: "not-configured",
                reason: "ticket-directory-unsafe"
            }
        );
    }

    #[tokio::test]
    async fn account_sign_on_grants_only_the_account_databases_and_writes_one_ticket() {
        let fake = Fake {
            grants: GRANTS.into(),
            ..ready_fake()
        };
        let mut random = [10u8; 62];
        random[30..].fill(20);
        let issued = issue(&fake, &account_scope(), &config(), 33, 0, &random)
            .await
            .unwrap();
        let ticket = issued["ticket"].as_str().unwrap();
        assert_eq!(ticket.len(), 43);
        assert_eq!(
            issued["action"],
            "https://host.example:8009/xpanel-signon.php"
        );
        assert_eq!(issued["expiresAt"], "1970-01-01T00:01:00.000Z");
        assert_eq!(issued["sessionExpiresAt"], "1970-01-01T00:30:00.000Z");
        let sql = fake.sql.lock().unwrap().clone();
        assert!(sql[0].starts_with(
            "CREATE USER 'xpsso-0000001800-0a0a0a0a0a0a'@'localhost' IDENTIFIED BY PASSWORD '*"
        ));
        assert!(
            sql[0].contains("ON `alice\\_shop`.* TO 'xpsso-0000001800-0a0a0a0a0a0a'@'localhost';")
        );
        assert!(!sql[0].contains("*.* TO"));
        // The password never reaches SQL in clear: only its hash does.
        let password = base64url_encode(&random[6..30]);
        assert!(sql.iter().all(|s| !s.contains(&password)));
        let path = format!("{TICKET_DIR}/{}", sha256_hex(ticket.as_bytes()));
        let saved: Value = serde_json::from_str(&fake.read(&path).unwrap()).unwrap();
        assert_eq!(saved["password"], password);
        assert_eq!(saved["expiresAt"], 60);
        assert!(!issued.to_string().contains(&password));
    }

    #[tokio::test]
    async fn a_kept_name_is_granted_and_a_system_schema_is_refused_before_any_user_exists() {
        let fake = ready_fake();
        for refused in ["mysql", "shop..db"] {
            let scope = Scope::Account {
                databases: vec![refused.into()],
            };
            assert!(
                issue(&fake, &scope, &config(), 33, 0, &[1; 62])
                    .await
                    .is_err(),
                "{refused}"
            );
            assert!(fake.sql.lock().unwrap().is_empty());
        }
        // A database that came with an import has no account prefix; the state names its owner.
        let kept = Scope::Account {
            databases: vec!["psrc1_shop".into()],
        };
        let _ = issue(&fake, &kept, &config(), 33, 0, &[1; 62]).await;
        assert!(fake.sql.lock().unwrap()[0].contains("ON `psrc1\\_shop`.* TO 'xpsso-"));
    }

    #[tokio::test]
    async fn unproven_grants_drop_the_user_and_write_no_ticket() {
        let wider = GRANTS.replace(
            "TO `xpsso-0000001800-0a0a0a0a0a0a`@`localhost`\n",
            "TO `xpsso-0000001800-0a0a0a0a0a0a`@`localhost` WITH GRANT OPTION\n",
        );
        let fake = Fake {
            grants: wider,
            ..ready_fake()
        };
        let err = issue(&fake, &account_scope(), &config(), 33, 0, &[10; 62])
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::ServiceUnavailable);
        let sql = fake.sql.lock().unwrap().clone();
        assert_eq!(
            sql.last().unwrap(),
            "DROP USER IF EXISTS 'xpsso-0000001800-0a0a0a0a0a0a'@'localhost';"
        );
        assert!(
            !fake
                .files
                .lock()
                .unwrap()
                .keys()
                .any(|k| k.starts_with(TICKET_DIR))
        );
    }

    #[tokio::test]
    async fn root_sign_on_holds_all_privileges_without_grant_option() {
        let fake = Fake {
            grants: "GRANT ALL PRIVILEGES ON *.* TO `xpsso-0000001800-0a0a0a0a0a0a`@`localhost` IDENTIFIED BY PASSWORD '*AB'\n".into(),
            ..ready_fake()
        };
        issue(&fake, &Scope::Root, &config(), 33, 0, &[10; 62])
            .await
            .unwrap();
        assert!(fake.sql.lock().unwrap()[0].contains("GRANT ALL PRIVILEGES ON *.* TO 'xpsso-"));
    }

    #[tokio::test]
    async fn reaper_drops_expired_users_and_tickets_only() {
        let fresh = "b".repeat(64);
        let old = "a".repeat(64);
        let fake = Fake {
            users: "xpsso-0000000100-0a0a0a0a0a0a\nxpsso-0000009999-0b0b0b0b0b0b\nxpsso-bad\n"
                .into(),
            tickets: Mutex::new(vec![
                (old.clone(), 0),
                (fresh.clone(), 0),
                (".x.tmp".into(), 10),
            ]),
            ..ready_fake()
        };
        fake.files
            .lock()
            .unwrap()
            .insert(format!("{TICKET_DIR}/{old}"), r#"{"expiresAt":100}"#.into());
        fake.files.lock().unwrap().insert(
            format!("{TICKET_DIR}/{fresh}"),
            r#"{"expiresAt":500}"#.into(),
        );
        assert_eq!(reap(&fake, TICKET_DIR, 200).await.unwrap(), (1, 2));
        assert!(fake.sql.lock().unwrap().contains(
            &"DROP USER IF EXISTS 'xpsso-0000000100-0a0a0a0a0a0a'@'localhost';".to_owned()
        ));
        assert_eq!(fake.tickets.lock().unwrap().clone(), vec![(fresh, 0)]);
    }

    #[test]
    fn bridge_claims_each_ticket_once_by_rename_and_refuses_expired_ones() {
        let bridge = render_bridge(&config());
        assert!(
            bridge
                .contains("$path = '/var/lib/xpanel-phpmyadmin' . '/' . hash('sha256', $ticket);")
        );
        assert!(bridge.contains("if (!@rename($path, $claimed)) { $deny(); }"));
        assert!(bridge.contains("@unlink($claimed);"));
        assert!(bridge.contains("$data['expiresAt'] < time()"));
        assert!(bridge.contains("preg_match('/\\A[A-Za-z0-9_-]{43}\\z/', $ticket)"));
        assert!(
            render_pma_config(&config()).contains("$cfg['Servers'][1]['auth_type'] = 'signon';")
        );
    }

    #[test]
    fn a_package_names_the_lowest_php_it_starts_on() {
        let page = "if (PHP_VERSION_ID < 80200) {\n    die('PHP 8.2.0+ is required');\n}\n";
        let least = least_php(page).unwrap();
        let offered = |least| -> Vec<&str> {
            let all = PANEL_TOOL_PHP_VERSIONS.iter().copied();
            all.filter(|v| reaches(v, least)).collect()
        };
        assert_eq!(offered(least), ["8.2", "8.3", "8.4"]);
        assert_eq!(offered(70205), PANEL_TOOL_PHP_VERSIONS);
        let served = |saved, on: &[&str]| serving(saved, on.iter().map(|v| (*v).into()).collect());
        assert_eq!(served(Some("8.2"), &["8.2", "8.3"]).unwrap(), "8.2");
        assert_eq!(served(Some("7.4"), &["8.2", "8.3"]).unwrap(), "8.3");
        assert_eq!(served(None, &["8.2", "8.3"]).unwrap(), "8.3");
        assert_eq!(served(Some("7.4"), &[]), None);
        assert_eq!(least_php("<?php require 'x.php';"), None);
    }

    #[test]
    fn access_validation_and_rendering() {
        assert_eq!(parse_access(&json!({})), None);
        let saved = json!({ "publicAccess": true, "httpPort": null, "httpsPort": 8009, "phpVersion": "8.3", "basicAuth": null });
        let access = parse_access(&saved).unwrap();
        assert_eq!(
            parse_access(
                &json!({ "publicAccess": true, "httpPort": 8009, "httpsPort": 8009, "phpVersion": null, "basicAuth": null })
            ),
            None
        );
        assert_eq!(
            parse_access(
                &json!({ "publicAccess": true, "httpPort": null, "httpsPort": 8009, "phpVersion": "5.6", "basicAuth": null })
            ),
            None
        );
        let profile = xpanel_os::profiles::profile_for_supported_os(&xpanel_os::SupportedOs {
            family: OsFamily::Debian,
            id: xpanel_os::SupportedOsId::Ubuntu,
            version_id: "24.04".to_owned(),
            major: 24,
            codename: "noble".to_owned(),
        })
        .unwrap();
        let view = HostView {
            access: Access {
                basic_auth: Some(BasicAuth {
                    user: "ops".into(),
                    hash: format!("$6${}", "a".repeat(40)),
                }),
                ..access
            },
            root: "/usr/share/phpmyadmin".into(),
            binary: "/usr/sbin/php-fpm8.3".into(),
            hostname: Some("host.example".into()),
            panel_port: Some(2083),
            tls: MailTls {
                cert_file: "/c/fullchain.pem".into(),
                key_file: "/c/privkey.pem".into(),
            },
        };
        let nginx = render_nginx(&view);
        assert!(nginx.contains("    listen 8009 ssl;\n"));
        assert!(nginx.contains(
            "    ssl_certificate /c/fullchain.pem;\n    ssl_certificate_key /c/privkey.pem;\n"
        ));
        assert!(!nginx.contains("deny all;"));
        assert!(nginx.contains(&format!("auth_basic_user_file {HTPASSWD};")));
        assert!(
            !nginx.contains("client_max_body_size"),
            "the http block's applies"
        );
        let (files, pre, post) = compile(&profile, &view, 256);
        let pool = &files.iter().find(|f| f.path == FPM_CONF).unwrap().content;
        assert!(pool.contains("php_admin_value[post_max_size] = 256M\n"));
        assert!(pool.contains("php_admin_value[upload_max_filesize] = 256M\n"));
        let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
        assert!(paths.contains(&SIGNON_CONFIG_PATH));
        assert!(paths.contains(&"/usr/share/phpmyadmin/xpanel-signon.php"));
        assert!(paths.contains(&HTPASSWD));
        let signon = files.iter().find(|f| f.path == SIGNON_CONFIG_PATH).unwrap();
        assert_eq!(
            parse_signon_config(&signon.content).unwrap().return_url,
            "https://host.example:2083/"
        );
        assert!(
            matches!(&pre[0], HostAction::EnsureDir { mode: 0o730, path, .. } if path == TICKET_DIR)
        );
        assert!(matches!(&post[0], HostAction::Exec { argv, .. } if argv[1] == "--test"));
        // Another PHP version changes the unit, and a changed unit restarts.
        let unit = |v: &HostView| {
            let files = compile(&profile, v, 256).0;
            files.into_iter().find(|f| f.path.ends_with(UNIT)).unwrap()
        };
        let other = HostView {
            binary: "/usr/sbin/php-fpm7.4".into(),
            ..view.clone()
        };
        assert_ne!(unit(&view).content, unit(&other).content);
        assert!(post.contains(&HostAction::RestartOnChange {
            unit: UNIT.into(),
            inputs: vec![unit(&view).path],
        }));
        assert_eq!(ports(&view), BTreeSet::from([8009]));
        // Public access off: the client answers only locally and renders no sign-on.
        let private = HostView {
            access: Access::default(),
            ..view
        };
        assert!(render_nginx(&private).contains("    deny all;\n"));
        assert!(
            compile(&profile, &private, 256)
                .0
                .iter()
                .all(|f| f.path != SIGNON_CONFIG_PATH)
        );
    }
}
