//! Full Linux host configuration compiler for `xpanel-agent` reconciliation.
//! Compiles desired state (`StateSnapshot`) into atomic host config files, config tests,
//! pre-actions, and post-actions using `xpanel-os` renderers and canonical system templates.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use xpanel_core::i18n::Locale;
use xpanel_core::telemetry::BYTES_PER_MB;
use xpanel_core::{
    Account, AccountStatus, Engine, ErrorCode, Limit, OsFamily, PhpHandler, ResourceLimits, Result,
    ShellAccess, SiteType, XpanelError,
};
use xpanel_os::dns::{published_zone_records, render_bind_zone};
use xpanel_os::mail;
use xpanel_os::profiles::profile_for_supported_os;
use xpanel_os::systemd::{
    CRON_MAIL_FILE, CronJobInput, CronMail, cron_unit_names, render_cron_notify, render_cron_units,
};
use xpanel_os::types::{
    AccountRenderExt, Certificate, CertificateSource, Domain, HostAction as OsHostAction,
    ServerSettings, XpanelOsProfile,
};
use xpanel_os::validate::{MANAGEMENT_BACKEND_PORTS, assert_web_directives, limit_upload_sizes};
use xpanel_os::web::{
    MANAGEMENT_INGRESS_INCLUDE, NGINX_DEFAULT_ACCESS_LOG, NGINX_ERROR_LOG, NGINX_LIMITS_DROPIN,
    NGINX_PANEL_ACCESS_LOG, NGINX_REFUSED_LOG, NginxSiteOptions, PanelRedirect, PanelTlsPolicy,
    VISITOR_CHECK_DIR, account_probe_paths, default_site_file, nginx_accounts_include_file,
    nginx_config_test, nginx_edge_dirs, nginx_limits_dropin, nginx_site_file, render_fronts,
    render_modsecurity_custom_rules, render_modsecurity_main, render_nginx_main,
    render_visitor_check, resolve_domain_effective_ips, restart_dropin, validate_panel_tls_policy,
};
use xpanel_os::web_backend::{
    ApacheMpmOptions, ApacheVhostOptions, FPM_BACKLOG, FPM_PAGE_GRACE_SECS, FpmIniDefault,
    FpmPoolOptions, OlsAccountRender, OlsPhpOptions, PhpIsolationOptions, SITE_SENDMAIL,
    apache_accounts_include_file, apache_config_test, apache_log_dirs, apache_mpm_file,
    fpm_config_test, fpm_instance_dirs, fpm_paths, ols_config_test, ols_memory_dir,
    ols_server_config_path, ols_vhconf_path, render_apache_base, render_apache_post_vhost_include,
    render_apache_vhosts, render_fpm_master, render_fpm_pool, render_ols_account,
    render_ols_server_config, share_php_pool,
};
use xpanel_os::{SupportedOs, ZoneRecord, ZoneRecordType, db as os_db};
use xpanel_state::paths::AccountSetting;
use xpanel_state::types::{
    FirewallAction, FirewallProtocol, FirewallRule, FirewallRuleKind, MailIpConfig,
    MailOutboundMode, StoredFirewallState,
};
use xpanel_state::validate::{
    FirewallPorts, ParsedCidr, ParsedIp, format_cidr, format_ip, parse_cidr_str,
    parse_forward_target, validate_firewall_rule_set, validate_stored_firewall_state,
};

use crate::account_parts::PartFailures;
use crate::executor::{ConfigTestSpec, HostAction};
use crate::firewall_plan::{PanelPorts, Passage, Plan, banned_ports, ssh_ports};
use crate::ports::{
    AccountRecord, DnsZoneRecord, DomainRecord, IpPoolEntry, ServerSettingsRecord,
    ServiceUserRecord, StateSnapshot,
};
use crate::reconciler::{CompiledGeneration, RenderedConfigFile};
use crate::state_store::read_json_if_exists;
use crate::traffic_limits::TRUSTED_SETS;
use xpanel_os::account_config::{self, Part};
use xpanel_os::account_logs::{self, NGINX_SITE_ERROR_LOGS};

/// Every login shell reads this folder. bash asks the commands themselves what may follow.
const COMPLETION_PATH: &str = "/etc/profile.d/xpanel.sh";
const COMPLETION: &str = "\
# Managed by xPanel: Tab completes its commands in bash.
if [ -n \"${BASH_VERSION-}\" ]; then
  complete -o nospace -C /usr/local/bin/xwhmapi xwhmapi
  complete -o nospace -C /usr/local/bin/xuapi xuapi
  complete -o nospace -o default -C /usr/local/bin/xpanel-ctl xpanel-ctl
fi
";
const SYMLINK_SYSCTL_PATH: &str = "/etc/sysctl.d/90-xpanel-symlink-protection.conf";
const ACCOUNT_PROBE_ASSET_DIR: &str = "/etc/xpanel/account-probe";
const ACCOUNT_PROBE_ASSET: &str = "/etc/xpanel/account-probe/probe.php";
const ACCOUNT_PROBE_RUNTIME: &str = "/run/xpanel-account-probe";
/// Makes [`ACCOUNT_PROBE_RUNTIME`] and the accounts' folders in it again at each start of the
/// server: `/run` is empty then, and a PHP-FPM unit does not start without its account's folder.
const ACCOUNT_PROBE_TMPFILES: &str = "/etc/tmpfiles.d/xpanel-account-probe.conf";
const RUNTIME_SCRIPT_DIR: &str = "/etc/xpanel/runtime";
const DAV_LAUNCHER_PATH: &str = "/etc/xpanel/runtime/dav-radicale.py";
const WEBDISK_SOCKET_DIR: &str = "/run/xpanel-webdisk";
const WEBDISK_BACKEND_DIR: &str = "/run/xpanel-webdiskd";
const CALDAV_SOCKET_DIR: &str = "/run/xpanel-caldav";
const DAV_ACCESS_LOG: &str = "/var/log/nginx/xpanel-dav.access.log";
const API_ENV_PATH: &str = "/etc/xpanel/api.env";
const PURE_FTPD_PASSWD_FILE: &str = "/etc/pure-ftpd/pureftpd.passwd";
const PURE_FTPD_PDB_FILE: &str = "/etc/pure-ftpd/pureftpd.pdb";
pub const PURE_FTPD_CONF_DIR: &str = "/etc/pure-ftpd/conf";
pub const PURE_FTPD_CONF_FILE: &str = "/etc/pure-ftpd/pure-ftpd.conf";
pub(crate) const MARIADB_SERVER_BINARY: &str = "/usr/sbin/mariadbd";

// Runs in every account pool, so it keeps to the syntax PHP 5.6 reads: no strict-types
// declaration, return type or `??`.
const ACCOUNT_PROBE_PHP: &str = r#"<?php
function unverified() { http_response_code(503); echo "unverified\n"; exit; }
function server_text($key) { return isset($_SERVER[$key]) ? $_SERVER[$key] : ''; }
$challenge = server_text('XPANEL_PROBE_CHALLENGE');
$binding = server_text('XPANEL_PROBE_BINDING');
if (!is_string($challenge) || !is_string($binding) || !preg_match('/\A[a-f0-9]{64}\z/D', $challenge) || !preg_match('/\A[a-f0-9]{64}\z/D', $binding)) unverified();
if (server_text('SCRIPT_FILENAME') !== __FILE__ || server_text('DOCUMENT_ROOT') !== __DIR__) unverified();
// No tenant prepend/append or per-directory configuration is accepted for this request.
if ((string)ini_get('auto_prepend_file') !== '' || (string)ini_get('auto_append_file') !== '' || (string)ini_get('user_ini.filename') !== '' || filter_var(ini_get('opcache.enable'), FILTER_VALIDATE_BOOLEAN)) unverified();
$stream = @stream_socket_client('unix://' . __DIR__ . '/runtime/callback.sock', $errno, $error, 2.0, STREAM_CLIENT_CONNECT);
if (!is_resource($stream)) unverified();
try {
    stream_set_timeout($stream, 45);
    $line = json_encode(['schemaVersion' => 1, 'challenge' => $challenge, 'binding' => $binding], JSON_UNESCAPED_SLASHES);
    if (!is_string($line) || strlen($line) > 256) unverified();
    $line .= "\n"; $offset = 0;
    while ($offset < strlen($line)) {
        $written = @fwrite($stream, substr($line, $offset));
        if (!is_int($written) || $written < 1) unverified();
        $offset += $written;
    }
    $prefix = 'XPANEL-PROBE/1 ' . $challenge . "\n";
    http_response_code(200);
    header('Content-Type: text/plain'); header('Cache-Control: no-store');
    header('X-XPanel-Probe-Challenge: ' . $challenge);
    header('Content-Length: ' . (string)(strlen($prefix) + 5));
    echo $prefix; flush();
    $release = @fgets($stream, 16);
    if ($release !== "release\n") exit;
    echo "done\n"; flush();
} finally { fclose($stream); }
"#;

#[cfg(test)]
mod unit_config_tests {
    use xpanel_os::{SupportedOs, SupportedOsId, profile_for_supported_os};

    fn lines(major: u16) -> (String, String) {
        let os = SupportedOs {
            family: xpanel_core::OsFamily::Rhel,
            id: SupportedOsId::Rocky,
            version_id: major.to_string(),
            major,
            codename: String::new(),
        };
        let os_prof = profile_for_supported_os(&os).unwrap();
        super::unit_config(
            &os_prof,
            "caldav-alice",
            "caldav.conf",
            "/etc/xpanel/c.conf",
        )
    }

    #[test]
    fn a_systemd_without_credentials_gets_a_private_copy_of_the_file() {
        assert_eq!(
            lines(9),
            (
                "LoadCredential=caldav.conf:/etc/xpanel/c.conf".to_owned(),
                "${CREDENTIALS_DIRECTORY}/caldav.conf".to_owned()
            )
        );
        let path = "/run/xpanel-unit-config/caldav-alice/caldav.conf";
        assert_eq!(
            lines(8),
            (
                format!(
                    "RuntimeDirectory=xpanel-unit-config/caldav-alice\nRuntimeDirectoryMode=0700\n\
                     ExecStartPre=+/usr/bin/install -T -m 0444 /etc/xpanel/c.conf {path}"
                ),
                path.to_owned()
            )
        );
    }
}

#[cfg(test)]
mod account_probe_tests {
    #[test]
    fn the_probe_script_keeps_to_syntax_php_5_6_reads() {
        // Each of these is a parse error on PHP 5.6 or 7.0, the oldest pools a host may run.
        for newer in [
            "declare(strict_types",
            "??",
            "): void",
            "?->",
            "fn(",
            "match (",
            "<=>",
        ] {
            assert!(!super::ACCOUNT_PROBE_PHP.contains(newer), "{newer}");
        }
    }
}

const DAV_LAUNCHER_SCRIPT: &str = r#"# Generated by xPanel. Manual edits are overwritten.
# Radicale on its systemd socket: one process per account that exits when idle; systemd starts it again on demand.
import os, sys


def prune(folder, keep):
    # Runs as the account, so a planted link reaches nothing the account could not delete itself.
    import shutil
    root = os.path.join(folder, 'collection-root')
    try:
        names = os.listdir(root)
    except (FileNotFoundError, NotADirectoryError):
        return
    for name in names:
        path = os.path.join(root, name)
        if name in keep or name.startswith('.'):
            continue
        if os.path.isdir(path) and not os.path.islink(path):
            shutil.rmtree(path)
        else:
            os.unlink(path)


if sys.argv[1] == '--prune':
    prune(sys.argv[2], set(sys.argv[3:]))
    sys.exit(0)
if sys.argv[1] == '--webdisk-dirs':
    # A path that cannot be made (a file there, a full quota) leaves that one login unavailable, not the reconcile.
    for path in sys.argv[3:]:
        try:
            os.makedirs(os.path.join(sys.argv[2], path), exist_ok=True)
        except OSError as error:
            print('web disk directory not created:', path, error, file=sys.stderr)
    sys.exit(0)

import json, re, socket, socketserver, stat, threading, time
from wsgiref.simple_server import WSGIRequestHandler, WSGIServer

config, folder, idle = sys.argv[1], sys.argv[2], int(sys.argv[3])
os.environ['RADICALE_CONFIG'] = config

PRINCIPAL = re.compile(r'^(?:main|[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})$')
DEFAULTS = (('calendar', {'tag': 'VCALENDAR', 'D:displayname': 'Calendar', 'C:supported-calendar-component-set': 'VEVENT,VTODO,VJOURNAL'}),
            ('addressbook', {'tag': 'VADDRESSBOOK', 'D:displayname': 'Contacts'}))
GRANTEES = '{urn:xpanel:dav}grantees'
MAX_ITEM = 16 * 1024 * 1024
MAX_PROPS = 256 * 1024
MAX_PAGE = 6 * 1024 * 1024
AFTER = re.compile(r'^after=([0-9a-f]+)$')
PHOTO = re.compile(r'^(?:[^:\r\n]*\.)?PHOTO[;:].*(?:\r?\n[ \t].*)*\r?\n?', re.I | re.M)
radicale_application = None
loading = threading.Lock()


def ensure_defaults(principal):
    # The default calendar and address book exist from the first sign-in, as on cPanel.
    for name, props in DEFAULTS:
        path = os.path.join(folder, 'collection-root', principal, name)
        target = os.path.join(path, '.Radicale.props')
        if os.path.exists(target):
            continue
        os.makedirs(path, mode=0o700, exist_ok=True)
        temporary = '%s.%d.tmp' % (target, threading.get_ident())
        with open(temporary, 'w') as handle:
            json.dump(props, handle)
        os.replace(temporary, target)


def forward(environ, start_response):
    global radicale_application
    with loading:
        if radicale_application is None:
            import radicale
            radicale_application = radicale.application
    return radicale_application(environ, start_response)


def read_text(path, limit):
    # A pipe or a huge file in the account's store must neither hold a request nor fill the memory.
    with open(os.open(path, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW), encoding='utf-8', errors='replace', newline='') as handle:
        found = os.fstat(handle.fileno())
        if not stat.S_ISREG(found.st_mode) or found.st_size > limit:
            return None
        return handle.read(limit)


def read_item(entry):
    text = read_text(entry.path, MAX_ITEM)
    if text is None:
        return None, 0
    if entry.name.endswith('.vcf'):
        text = PHOTO.sub('', text)
    size = len(json.dumps(text, ensure_ascii=False).encode('utf-8', 'replace'))
    return (text, size) if size <= MAX_PAGE else (None, 0)


def cursor(*parts):
    return '/'.join(parts).encode('utf-8', 'surrogateescape').hex()


def store_page(principal, after):
    root = os.path.join(folder, 'collection-root')
    collections, omitted, room = [], 0, MAX_PAGE
    page = lambda following: {'collections': collections, 'omitted': omitted, 'next': following}
    for owner in sorted(os.listdir(root)):
        if not PRINCIPAL.match(owner) or owner < after[0]:
            continue
        try:
            names = sorted(os.listdir(os.path.join(root, owner)))
        except OSError:
            continue
        for name in names:
            path = os.path.join(root, owner, name)
            if name.startswith('.') or not os.path.isdir(path) or os.path.islink(path) or (owner, name) < (after[0], after[1]):
                continue
            try:
                props = json.loads(read_text(os.path.join(path, '.Radicale.props'), MAX_PROPS) or 'null')
            except (OSError, ValueError, RecursionError):
                continue
            if not isinstance(props, dict) or owner != principal and principal not in str(props.get(GRANTEES, '')).split(','):
                continue
            # Radicale keeps text only.
            props = {key: value for key, value in props.items() if isinstance(value, str)}
            if room <= 0:
                return page(cursor(owner, name, ''))
            room -= len(json.dumps(props, ensure_ascii=False).encode('utf-8', 'replace'))
            done, items = after[2] if (owner, name) == (after[0], after[1]) else '', []
            collections.append({'owner': owner, 'name': name, 'props': props, 'items': items})
            with os.scandir(path) as entries:
                for entry in sorted(entries, key=lambda item: item.name):
                    if entry.name.startswith('.') or not entry.is_file(follow_symlinks=False) or entry.name <= done:
                        continue
                    text, size = read_item(entry)
                    if text is None:
                        omitted += 1
                    elif size > room:
                        return page(cursor(owner, name, done))
                    else:
                        room -= size
                        done = entry.name
                        items.append({'href': entry.name, 'text': text})
    return page(None)


def refuse(start_response, status, text):
    start_response(status, [('Content-Type', 'text/plain; charset=utf-8')])
    return [text.encode()]


def application(environ, start_response):
    principal = environ.get('HTTP_X_REMOTE_USER', '')
    if not PRINCIPAL.match(principal):
        return refuse(start_response, '403 Forbidden', 'Forbidden\n')
    path = environ.get('PATH_INFO', '/').rstrip('/')
    if environ.get('REQUEST_METHOD') in ('DELETE', 'MOVE') and path in ('/%s/calendar' % principal, '/%s/addressbook' % principal):
        return refuse(start_response, '403 Forbidden', 'The default calendar and address book cannot be deleted.\n')
    ensure_defaults(principal)
    if environ.get('REQUEST_METHOD') == 'GET' and environ.get('PATH_INFO') == '/.xpanel/store':
        query = environ.get('QUERY_STRING', '')
        match = AFTER.match(query)
        after = bytes.fromhex(match.group(1)).decode('utf-8', 'surrogateescape').split('/', 2) if match else ['', '', '']
        if query and not match or len(after) != 3:
            return refuse(start_response, '400 Bad Request', 'Bad page\n')
        body = json.dumps(store_page(principal, after), ensure_ascii=False).encode('utf-8', 'replace')
        start_response('200 OK', [('Content-Type', 'application/json'), ('Content-Length', str(len(body)))])
        return [body]
    return forward(environ, start_response)


class Handler(WSGIRequestHandler):
    def setup(self):
        self.client_address = ('127.0.0.1', 0)
        super().setup()

    def log_message(self, *args):
        pass


class Server(socketserver.ThreadingMixIn, WSGIServer):
    daemon_threads = True

    def __init__(self, sock):
        socketserver.BaseServer.__init__(self, None, Handler)
        self.socket = sock
        self.server_name, self.server_port = 'localhost', 80
        self.setup_environ()
        self.last = time.monotonic()

    def process_request(self, request, client_address):
        self.last = time.monotonic()
        super().process_request(request, client_address)


if os.environ.get('LISTEN_PID') != str(os.getpid()) or os.environ.get('LISTEN_FDS') != '1':
    sys.exit('expected exactly one socket from systemd')
server = Server(socket.socket(fileno=3))
server.set_app(application)
server.timeout = min(30, idle)
while time.monotonic() - server.last < idle or threading.active_count() > 1:
    server.handle_request()
"#;

fn root_file(path: impl Into<String>, content: impl Into<String>, mode: u32) -> RenderedConfigFile {
    RenderedConfigFile {
        path: path.into(),
        content: content.into(),
        mode,
        owner: "root".to_string(),
        group: "root".to_string(),
    }
}

/// Ensures, each once, the root-owned folders of one part of the account's configuration tree.
pub(crate) fn ensure_account_dirs(pre_actions: &mut Vec<HostAction>, user: &str, part: Part) {
    ensure_dirs(pre_actions, account_config::dirs(user, part));
}

/// Adds each folder once: an account's parts share their parent folders.
fn ensure_dirs(pre_actions: &mut Vec<HostAction>, dirs: Vec<OsHostAction>) {
    for dir in dirs.into_iter().filter_map(convert_host_action) {
        let HostAction::EnsureDir { path, .. } = &dir else {
            continue;
        };
        if !pre_actions
            .iter()
            .any(|a| matches!(a, HostAction::EnsureDir { path: p, .. } if p == path))
        {
            pre_actions.push(dir);
        }
    }
}

fn push_rendered(
    files: &mut Vec<RenderedConfigFile>,
    rf: xpanel_os::RenderedFile,
    owner: &str,
    group: &str,
) {
    files.push(RenderedConfigFile {
        path: rf.path,
        content: rf.content,
        mode: rf.mode,
        owner: owner.to_string(),
        group: group.to_string(),
    });
}

fn convert_host_action(a: OsHostAction) -> Option<HostAction> {
    match a {
        OsHostAction::EnsureDir {
            path,
            mode,
            owner,
            group,
        } => Some(HostAction::EnsureDir {
            path,
            mode,
            owner,
            group,
        }),
        OsHostAction::RemovePath { path } => Some(HostAction::RemovePath { path }),
        OsHostAction::SystemdDaemonReload => Some(HostAction::SystemdDaemonReload),
        OsHostAction::Systemd { verb, unit } => {
            let v = match verb {
                xpanel_os::SystemdVerb::Start => "start",
                xpanel_os::SystemdVerb::Stop => "stop",
                xpanel_os::SystemdVerb::Restart => "restart",
                xpanel_os::SystemdVerb::Reload => "reload",
                xpanel_os::SystemdVerb::Enable => "enable",
                xpanel_os::SystemdVerb::Disable => "disable",
                xpanel_os::SystemdVerb::ResetFailed => "reset-failed",
            };
            Some(HostAction::Systemd {
                verb: v.to_string(),
                unit,
            })
        }
        OsHostAction::Exec {
            argv,
            run_as_user,
            creates: _,
        } => Some(HostAction::Exec { argv, run_as_user }),
        _ => None,
    }
}

pub(crate) fn to_os_server_settings(srv: &ServerSettingsRecord) -> ServerSettings {
    let host = if srv.hostname.trim().is_empty() {
        "localhost.localdomain".to_string()
    } else {
        srv.hostname.clone()
    };
    let nameservers = if srv.nameservers.is_empty() {
        vec![format!("ns1.{host}"), format!("ns2.{host}")]
    } else {
        srv.nameservers.clone()
    };
    let admin_email = srv
        .admin_email
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("hostmaster@{host}"));
    let php_exceptions = srv
        .php_function_exceptions
        .iter()
        .map(|ex| xpanel_os::PhpFunctionException {
            account: ex.account.clone(),
            functions: ex.functions.clone(),
            reason: String::new(),
            granted_at: String::new(),
            granted_by: String::new(),
        })
        .collect();
    let ftp: Option<xpanel_os::ServerFtpSettings> = srv
        .ftp
        .as_ref()
        .and_then(|v| serde_json::from_value(v.clone()).ok());
    let ssh: Option<xpanel_os::ServerSshSettings> = srv
        .ssh
        .as_ref()
        .and_then(|v| serde_json::from_value(v.clone()).ok());
    ServerSettings {
        hostname: host,
        nameservers,
        admin_email,
        engine: srv.engine,
        apache_mpm: srv.apache_mpm,
        panel_port: srv.panel_port,
        ssh_port: srv.ssh_port,
        nginx: srv.nginx.clone().unwrap_or_default(),
        apache: srv.apache.clone().unwrap_or_default(),
        backend_port: srv.backend_port,
        backend_tls_port: srv.backend_tls_port,
        default_site: srv.default_site.clone(),
        default_php_version: srv.default_php_version.clone(),
        php_function_exceptions: Some(php_exceptions),
        php_ini: Some(srv.php_ini.clone()),
        php_pool_defaults: srv.php_pool_defaults.clone(),
        web: srv.web.clone(),
        ftp,
        ssh,
        default_ttl: srv.default_ttl,
        host_tuning: srv.host_tuning.clone(),
    }
}

/// The PHP settings a pool runs with: a domain that keeps the built-in process settings takes
/// the server's pool defaults, held within the account's limits.
fn pool_php_settings(
    domain_php: &xpanel_os::PhpSettings,
    settings: &ServerSettings,
    worker_cap: Option<Limit>,
    memory_mb: Limit,
) -> xpanel_os::PhpSettings {
    let mut php = domain_php.clone();
    if let Some(defaults) = &settings.php_pool_defaults
        && php.fpm == xpanel_os::FpmSettings::default()
    {
        php.fpm = defaults.clone();
    }
    hold_in_limits(&mut php, worker_cap, memory_mb);
    php
}

/// The functions no site of one pool may call: PHP keeps one list for a whole pool.
pub(crate) fn pool_disabled_functions<'a>(
    sites: impl Iterator<Item = &'a xpanel_os::PhpSettings>,
) -> Vec<String> {
    let all: BTreeSet<&String> = sites.flat_map(|p| &p.disabled_functions).collect();
    all.into_iter().cloned().collect()
}

/// The account's limits can be smaller than when a site's workers and `memory_limit` were saved.
fn hold_in_limits(php: &mut xpanel_os::PhpSettings, worker_cap: Option<Limit>, memory_mb: Limit) {
    if let Some(Limit::Bounded(cap)) = worker_cap {
        let fpm = &mut php.fpm;
        fpm.max_children = fpm.max_children.min(u32::try_from(cap).unwrap_or(u32::MAX));
        fpm.max_spare_servers = fpm.max_spare_servers.min(fpm.max_children);
        fpm.start_servers = fpm.start_servers.min(fpm.max_spare_servers);
        fpm.min_spare_servers = fpm.min_spare_servers.min(fpm.start_servers);
    }
    if let (Limit::Bounded(mb), Some(memory)) = (memory_mb, php.ini.get_mut("memory_limit"))
        && xpanel_os::validate::parse_ini_size(memory).is_some_and(|b| b > mb * BYTES_PER_MB)
    {
        *memory = format!("{mb}M");
    }
}

/// The server php.ini values for one PHP version, inherited where a domain sets no value.
fn server_php_ini_defaults(settings: &ServerSettings, version: &str) -> Vec<FpmIniDefault> {
    settings
        .php_ini
        .as_ref()
        .and_then(|by_version| by_version.get(version))
        .map(|ini| {
            ini.iter()
                .map(|(key, value)| FpmIniDefault {
                    key: key.clone(),
                    value: value.clone(),
                    locked: false,
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn to_os_domain(dom: &DomainRecord) -> Domain {
    let php = dom
        .php
        .as_ref()
        .map(|p| xpanel_os::PhpSettings {
            version: p.version.clone(),
            handler: p.handler,
            fpm: p.fpm.clone(),
            ini: p.ini.clone(),
            disabled_functions: p.disabled_functions.clone(),
            slow_log_seconds: p.slow_log_seconds,
        })
        .unwrap_or_else(|| xpanel_os::PhpSettings {
            version: "8.3".to_string(),
            handler: xpanel_core::PhpHandler::Fpm,
            fpm: xpanel_os::FpmSettings::default(),
            ini: BTreeMap::new(),
            disabled_functions: Vec::new(),
            slow_log_seconds: None,
        });
    Domain {
        id: dom.id.clone(),
        account_id: dom.account_id.clone(),
        name: dom.name.clone(),
        kind: dom.kind,
        parent_id: dom.parent_id.clone(),
        doc_root: dom.doc_root.clone(),
        site_type: dom.site_type,
        upstream: dom.upstream.clone(),
        redirect: dom.redirect.clone(),
        php,
        wildcard: dom.wildcard,
        wildcard_doc_root: dom.wildcard_doc_root.clone(),
        certificate_id: dom.certificate_id.clone(),
        suspended: dom.suspended,
        expires_at: dom.expires_at.clone(),
        path_quota_mb: dom.path_quota_mb.unwrap_or(Limit::Unlimited),
        index_files: dom.index_files.clone(),
        ipv4: dom.ipv4.clone(),
        ipv6: dom.ipv6.clone(),
        proxy: dom.proxy.clone(),
        force_https: dom.force_https,
        site: dom.site.clone(),
    }
}

pub(crate) fn to_os_certificates(certs: &[crate::ports::CertificateRecord]) -> Vec<Certificate> {
    certs
        .iter()
        .map(|c| Certificate {
            id: c.id.clone(),
            account_id: c.account_id.clone(),
            names: c.names.clone(),
            source: c.source.unwrap_or(CertificateSource::SelfSigned),
            challenge: c.challenge,
            not_after: c.not_after.clone(),
            auto_renew: c.auto_renew.unwrap_or(false),
        })
        .collect()
}

pub(crate) fn parse_api_env_origins() -> Result<(Vec<PanelRedirect>, Vec<String>, Option<String>)> {
    let mut env_map = BTreeMap::new();
    let raw = match fs::read_to_string(API_ENV_PATH) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!("read {API_ENV_PATH}: {e}"),
            ));
        }
        raw => raw.unwrap_or_default(),
    };
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            env_map.insert(k.trim().to_string(), v.trim().trim_matches('"').to_string());
        }
    }
    for key in [
        "XPANEL_PANEL_PUBLIC_ORIGIN",
        "XPANEL_WHM_PUBLIC_ORIGIN",
        "XPANEL_MAIL_PUBLIC_ORIGIN",
    ] {
        if let Ok(val) = std::env::var(key)
            && !val.trim().is_empty()
        {
            env_map.insert(key.to_string(), val.trim().to_string());
        }
    }

    let mut redirects = Vec::new();
    let mut names = BTreeSet::new();
    let mut panel_host = None;
    for (key, paths) in [
        ("XPANEL_WHM_PUBLIC_ORIGIN", &["/whm"][..]),
        ("XPANEL_PANEL_PUBLIC_ORIGIN", &["/xpanel", "/cpanel"]),
        ("XPANEL_MAIL_PUBLIC_ORIGIN", &["/webmail"]),
    ] {
        let Some(origin) = env_map.get(key) else {
            continue;
        };
        let host = origin.strip_prefix("https://").unwrap_or_default();
        let host = host.split('/').next().unwrap_or_default().trim();
        if host.is_empty() {
            continue;
        }
        if key == "XPANEL_PANEL_PUBLIC_ORIGIN" {
            panel_host = Some(host.to_owned());
        }
        let name = host.split(':').next().unwrap_or(host);
        names.extend(xpanel_os::web::panel_names(name));
        redirects.extend(paths.iter().map(|path| PanelRedirect {
            path: (*path).to_owned(),
            origin: origin.trim_end_matches('/').to_owned(),
        }));
    }
    let excluded_hosts = names.into_iter().collect();
    Ok((redirects, excluded_hosts, panel_host))
}

/// The name and port browsers open xPanel at: the panel's own address, which need not be the
/// server's host name, or that name on a server without one.
pub(crate) fn panel_address(hostname: &str, port: u16) -> Result<(String, u16)> {
    let (_, _, panel_host) = parse_api_env_origins()?;
    Ok(panel_host.map_or_else(
        || (hostname.to_owned(), port),
        |at| match at.split_once(':') {
            Some((name, port)) => (name.to_owned(), port.parse().unwrap_or(443)),
            None => (at, 443),
        },
    ))
}

/// The server's own names: its host name, the panel's addresses and the domain forwards.
pub(crate) fn server_names(
    hostname: Option<&String>,
    state_root: Option<&Path>,
) -> Result<Vec<String>> {
    let forwards = read_domain_forwards(state_root)?;
    let (_, panel_hosts, _) = parse_api_env_origins()?;
    Ok(hostname
        .cloned()
        .into_iter()
        .chain(panel_hosts)
        .chain(forwards.into_iter().map(|f| f.domain))
        .collect())
}

fn escape_html_text(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub(crate) const PHP_COMMAND: &str = "/usr/local/bin/php";
const PHP_COMMAND_HEAD: &str = "#!/bin/sh\n# Managed by xPanel: the server's default PHP version\n";

/// Whether the program at `at` is one someone else put there. xPanel makes no link: one is someone
/// else's, wherever it leads.
pub(crate) fn php_command_taken(at: &Path) -> bool {
    fs::symlink_metadata(at).is_ok_and(|m| !m.is_file())
        || fs::read(at).is_ok_and(|b| !b.starts_with(PHP_COMMAND_HEAD.as_bytes()))
}

/// `php` for tasks and shells. Enterprise Linux's packages install `php83` and the like alone, and
/// Debian's give the plain name to the highest version. A program someone else put there stays.
fn php_command(
    os: &XpanelOsProfile,
    version: Option<&str>,
    at: &Path,
) -> Option<RenderedConfigFile> {
    let binary = os.php_binary(version?).ok()?;
    (!php_command_taken(at)).then(|| {
        root_file(
            PHP_COMMAND.to_string(),
            format!("{PHP_COMMAND_HEAD}exec {binary} \"$@\"\n"),
            0o755,
        )
    })
}

/// Pages saved by the Web Template Editor (`server/accounts/web-templates/<scope>.json`).
fn saved_account_pages(root: Option<&Path>, scope: &str) -> BTreeMap<&'static str, String> {
    let Some(raw) = root.and_then(|r| {
        crate::state_store::read_json_if_exists::<serde_json::Value>(
            &r.join(format!("server/accounts/web-templates/{scope}.json")),
        )
        .ok()
        .flatten()
    }) else {
        return BTreeMap::new();
    };
    ["default", "suspended"]
        .into_iter()
        .filter_map(|kind| {
            raw.pointer(&format!("/{kind}/html"))
                .and_then(serde_json::Value::as_str)
                .filter(|h| h.len() <= xpanel_os::web::ACCOUNT_PAGE_MAX_BYTES)
                .map(|h| (kind, h.to_owned()))
        })
        .collect()
}

/// Account templates (`server/account-templates.json`): each one's id, plans and pages.
fn saved_account_templates(root: Option<&Path>) -> Vec<serde_json::Value> {
    root.and_then(|r| {
        crate::state_store::read_json_if_exists::<serde_json::Value>(
            &r.join("server/account-templates.json"),
        )
        .ok()
        .flatten()
    })
    .and_then(|raw| raw.get("templates").and_then(|t| t.as_array().cloned()))
    .unwrap_or_default()
    .into_iter()
    .filter(|t| {
        t["id"]
            .as_str()
            .is_some_and(|id| uuid::Uuid::parse_str(id).is_ok())
            && t["planIds"].is_array()
            && ["defaultPage", "suspendedPage"]
                .iter()
                .all(|k| t[*k]["title"].is_string() && t[*k]["body"].is_string())
    })
    .collect()
}

/// The account page sets: the server's own (scope `""`), one `r-<reseller>` set per reseller
/// that saved pages, and one `t-<template>[-<reseller>]` set per plan template in use. A plan
/// template's text wins, then the reseller's page, then root's, then the shipped one.
fn account_pages(
    snapshot: &StateSnapshot,
    state_root: Option<&Path>,
    admin_email: &str,
) -> (
    Vec<RenderedConfigFile>,
    Vec<HostAction>,
    BTreeMap<String, String>,
) {
    let root_pages = saved_account_pages(state_root, "root");
    let templates = saved_account_templates(state_root);
    let render = |owned: &BTreeMap<&'static str, String>,
                  template: Option<&serde_json::Value>,
                  contact: &str,
                  scope: &str| {
        ["default", "suspended"]
            .into_iter()
            .filter_map(|kind| {
                let page_kind = if kind == "default" {
                    xpanel_os::web::AccountPageKind::Default
                } else {
                    xpanel_os::web::AccountPageKind::Suspended
                };
                let text = template
                    .map(|t| {
                        &t[if kind == "default" {
                            "defaultPage"
                        } else {
                            "suspendedPage"
                        }]
                    })
                    .map(|p| {
                        (
                            p["title"].as_str().unwrap_or_default(),
                            p["body"].as_str().unwrap_or_default(),
                        )
                    })
                    .filter(|(title, body)| !title.is_empty() || !body.is_empty());
                let page = match text {
                    Some((title, body)) => xpanel_os::web::text_account_page(title, body),
                    None => owned
                        .get(kind)
                        .or_else(|| root_pages.get(kind))
                        .cloned()
                        .unwrap_or_else(|| xpanel_os::web::shipped_account_page(page_kind))
                        .replace("%contact%", &escape_html_text(contact)),
                };
                let dir = xpanel_os::web::account_page_dir(page_kind, Some(scope)).ok()?;
                Some((
                    dir.clone(),
                    root_file(format!("{dir}/index.html"), page, 0o644),
                ))
            })
            .collect::<Vec<_>>()
    };
    let mut files: Vec<RenderedConfigFile> = render(&BTreeMap::new(), None, admin_email, "")
        .into_iter()
        .map(|(_, f)| f)
        .collect();
    let mut dirs = Vec::new();
    let mut scope_of = BTreeMap::new();
    let mut rendered = BTreeSet::new();
    if let Ok(dir) = xpanel_os::web::account_page_dir(
        xpanel_os::web::AccountPageKind::Suspended,
        Some(xpanel_os::web::MOVING_PAGE_SCOPE),
    ) {
        files.push(root_file(
            format!("{dir}/index.html"),
            xpanel_os::web::moving_page(),
            0o644,
        ));
        dirs.push(HostAction::EnsureDir {
            path: dir,
            mode: 0o755,
            owner: "root".to_string(),
            group: "root".to_string(),
        });
    }
    let reseller_pages: BTreeMap<&str, BTreeMap<&'static str, String>> = snapshot
        .resellers
        .iter()
        .map(|r| (r.id.as_str(), saved_account_pages(state_root, &r.id)))
        .filter(|(_, pages)| !pages.is_empty())
        .collect();
    for acc in &snapshot.accounts {
        // The source of a live transfer is closed for the minute its last changes take.
        if acc.account.status == AccountStatus::Suspended
            && matches!(account_moved(state_root, &acc.account), Ok(Some(None)))
        {
            let scope = xpanel_os::web::MOVING_PAGE_SCOPE.to_string();
            scope_of.insert(acc.account.id.clone(), scope);
            continue;
        }
        let owner = acc
            .account
            .owner_id
            .as_deref()
            .filter(|o| reseller_pages.contains_key(o));
        let template = templates.iter().find(|t| {
            t["planIds"]
                .as_array()
                .is_some_and(|p| p.iter().any(|id| id == acc.account.plan_id.as_str()))
        });
        let scope = match (template, owner) {
            (Some(t), Some(o)) => format!("t-{}-{o}", t["id"].as_str().unwrap_or_default()),
            (Some(t), None) => format!("t-{}", t["id"].as_str().unwrap_or_default()),
            (None, Some(o)) => format!("r-{o}"),
            (None, None) => continue,
        };
        if rendered.insert(scope.clone()) {
            let contact = owner
                .and_then(|o| snapshot.resellers.iter().find(|r| r.id == o))
                .and_then(|r| r.contact_email.as_deref())
                .filter(|c| !c.is_empty())
                .unwrap_or(admin_email);
            let empty = BTreeMap::new();
            let owned = owner.and_then(|o| reseller_pages.get(o)).unwrap_or(&empty);
            for (dir, file) in render(owned, template, contact, &scope) {
                dirs.push(HostAction::EnsureDir {
                    path: dir,
                    mode: 0o755,
                    owner: "root".to_string(),
                    group: "root".to_string(),
                });
                files.push(file);
            }
        }
        scope_of.insert(acc.account.id.clone(), scope);
    }
    (files, dirs, scope_of)
}

/// mpm-itk's seccomp filter limits every `setuid`/`setgid`, and each prefork child first drops to
/// Apache's own `User`/`Group` (`www-data` 33 on Debian, `apache` 48 on EL) before it switches to an
/// account, so the range spans that run id and every account id; it never reaches root. Without
/// the run user Apache cannot start at all, so no range is set.
fn itk_mpm_options(run_ids: Option<(u32, u32)>) -> ApacheMpmOptions {
    use xpanel_state::validate::{MAX_ACCOUNT_UID, MIN_ACCOUNT_UID};
    let span = |id: u32| (id.min(MIN_ACCOUNT_UID), id.max(MAX_ACCOUNT_UID));
    ApacheMpmOptions {
        uid_range: run_ids.map(|(uid, _)| span(uid)),
        gid_range: run_ids.map(|(_, gid)| span(gid)),
        max_clients_vhost: None,
    }
}

/// `apache_unit` is the OS profile's Apache service: `apache2` on Debian and Ubuntu, `httpd` on EL.
fn render_logrotate_file(
    engine: Engine,
    apache_unit: &str,
    accounts: &[&AccountRecord],
) -> RenderedConfigFile {
    let apache_line = if engine == Engine::Apache {
        format!(
            "/var/log/xpanel/apache/*.log {{\n\
  daily\n\
  rotate 14\n\
  maxsize 100M\n\
  missingok\n\
  notifempty\n\
  compress\n\
  delaycompress\n\
  sharedscripts\n\
  postrotate\n\
    /usr/bin/systemctl reload {apache_unit}.service >/dev/null 2>&1 || true\n\
  endscript\n\
}}\n"
        )
    } else {
        String::new()
    };
    let mut fpm_blocks = String::new();
    for acc in accounts {
        let u = &acc.account.username;
        let logs = account_logs::fpm_logs(u);
        fpm_blocks.push_str(&format!(
            "{logs} {{\n\
  su {u} {u}\n\
  daily\n\
  rotate 14\n\
  maxsize 100M\n\
  missingok\n\
  notifempty\n\
  compress\n\
  delaycompress\n\
  copytruncate\n\
}}\n"
        ));
    }
    let content = format!(
        "# Managed by xPanel; site access logs are rotated by the xPanel agent after their traffic is counted.\n\
{NGINX_SITE_ERROR_LOGS} {NGINX_ERROR_LOG} {NGINX_PANEL_ACCESS_LOG} {NGINX_DEFAULT_ACCESS_LOG} {{\n\
  daily\n\
  rotate 14\n\
  maxsize 100M\n\
  missingok\n\
  notifempty\n\
  compress\n\
  delaycompress\n\
  sharedscripts\n\
  postrotate\n\
    /usr/bin/systemctl kill --kill-who=main --signal=USR1 nginx.service >/dev/null 2>&1 || true\n\
  endscript\n\
}}\n\
/var/log/xpanel/nginx/modsec_audit.log {NGINX_REFUSED_LOG} {{\n\
  daily\n\
  rotate 14\n\
  maxsize 100M\n\
  missingok\n\
  notifempty\n\
  compress\n\
  delaycompress\n\
  copytruncate\n\
}}\n\
{apache_line}{fpm_blocks}"
    );
    root_file("/etc/logrotate.d/xpanel", content, 0o644)
}

/// The server's own line of the hosts file: its primary address, its name and the short name.
fn hosts_line(hostname: &str, ip_pool: &[IpPoolEntry]) -> String {
    let primary_ipv4 = ip_pool
        .iter()
        .find(|e| e.version == 4 && e.is_primary)
        .map(|e| e.address.as_str())
        .unwrap_or("127.0.1.1");
    let short = hostname.split('.').next().unwrap_or(hostname);
    format!("{primary_ipv4} {hostname} {short}")
}

/// A hosts file whose line of ours still names an address that was the server's primary one, with
/// `line` in its place.
fn hosts_line_moved(text: &str, line: &str, ip_pool: &[IpPoolEntry]) -> String {
    let (primary, names) = line.split_once(' ').unwrap_or((line, ""));
    let earlier = |l: &str| {
        l.trim().split_once(' ').is_some_and(|(ip, rest)| {
            rest == names && ip != primary && ip_pool.iter().any(|e| e.address == ip)
        })
    };
    (text.split_inclusive('\n'))
        .map(|l| {
            if earlier(l) {
                format!("{line}\n")
            } else {
                l.to_owned()
            }
        })
        .collect()
}

/// A hosts file with the server's line: kept as it is when a line already names the server.
fn with_hosts_line(existing: &str, hostname: &str, line: &str) -> String {
    let has_entry = existing.lines().any(|l| {
        let t = l.trim();
        !t.starts_with('#') && t.split_whitespace().any(|tok| tok == hostname)
    });
    if has_entry {
        return existing.to_owned();
    }
    format!("{}\n{line}\n", existing.trim_end())
}

/// The PHP servers of the package source of Debian and Ubuntu look this name up at every start and every test of their
/// settings, and wait 20 seconds for it where no name server answers. The line answers at once: there is no such address.
fn with_php_lookup_answered(hosts: &str, family: OsFamily) -> String {
    match family {
        OsFamily::Debian => {
            with_hosts_line(hosts, "telemetry.sury.org", "0.0.0.0 telemetry.sury.org")
        }
        OsFamily::Rhel => hosts.to_owned(),
    }
}

fn render_hosts_content(existing: Option<&str>, hostname: &str, line: &str) -> String {
    match existing {
        Some(existing) => with_hosts_line(existing, hostname, line),
        None => format!(
            "# Managed by xPanel\n\
127.0.0.1 localhost\n\
::1 localhost ip6-localhost ip6-loopback\n\
{line}\n"
        ),
    }
}

/// The template with the server's line, when the hosts file has that line. Where cloud-init
/// already names the server in a line of its own, the file has no such line and neither does
/// the template, so the file a reboot writes is the file as it is now.
fn hosts_template_content(template: &str, hosts: &str, hostname: &str, line: &str) -> String {
    if hosts.lines().any(|l| l.trim() == line) {
        with_hosts_line(template, hostname, line)
    } else {
        template.to_owned()
    }
}

pub(crate) const CLOUD_INIT_TEMPLATES: &str = "/etc/cloud/templates/";

/// Where cloud-init manages the hosts file it writes it again from a template at every boot,
/// and says so in the file's first comment lines, naming the template. The server's line goes
/// into that template too, or a reboot drops it.
fn cloud_init_hosts_template(hosts: &str) -> Option<&str> {
    hosts
        .lines()
        .take_while(|l| l.starts_with('#'))
        .flat_map(str::split_whitespace)
        .find(|t| {
            t.strip_prefix(CLOUD_INIT_TEMPLATES)
                .and_then(|name| name.strip_suffix(".tmpl"))
                .and_then(|name| name.strip_prefix("hosts."))
                .is_some_and(|variant| {
                    !variant.is_empty() && variant.bytes().all(|b| b.is_ascii_alphanumeric())
                })
        })
}

/// A changed drop-in takes effect only when sshd reads it again. A socket-activated sshd
/// (Ubuntu 24.04 `ssh.socket`) takes its listening ports from the socket unit, which a
/// daemon-reload regenerates from sshd_config. The `try-` verbs leave a daemon the operator
/// stopped stopped. Open sessions stay connected either way.
pub(crate) fn sshd_apply_actions(os_prof: &XpanelOsProfile) -> Vec<HostAction> {
    let unit = os_prof
        .service_unit(xpanel_os::types::ServiceRole::Sshd)
        .to_string();
    match &os_prof.ssh_socket_unit {
        Some(socket) => vec![
            HostAction::SystemdDaemonReload,
            HostAction::Systemd {
                verb: "try-restart".to_string(),
                unit: socket.clone(),
            },
            HostAction::Systemd {
                verb: "try-restart".to_string(),
                unit,
            },
        ],
        None => vec![HostAction::Systemd {
            verb: "try-reload-or-restart".to_string(),
            unit,
        }],
    }
}

pub(crate) fn render_sshd_dropin_file(
    settings: &ServerSettings,
    os_prof: &XpanelOsProfile,
) -> RenderedConfigFile {
    let (pw_auth, pubkey_auth, root_login) = match &settings.ssh {
        Some(ssh) => (
            if ssh.password_auth { "yes" } else { "no" },
            if ssh.pubkey_auth { "yes" } else { "no" },
            ssh.root_login.as_str(),
        ),
        None => ("no", "yes", "prohibit-password"),
    };
    // `Port` accumulates: during a port move sshd listens on the old port too until the new
    // one has answered.
    let ports = ssh_ports(settings)
        .iter()
        .map(|p| format!("Port {p}\n"))
        .collect::<String>();
    let content = format!(
        "# Generated by xPanel. Manual edits are overwritten.\n\
# Named 00-xpanel.conf so it is read before distro drop-ins: sshd keeps the first value per keyword.\n\
{ports}\
PubkeyAuthentication {pubkey_auth}\n\
PasswordAuthentication {pw_auth}\n\
KbdInteractiveAuthentication no\n\
PermitRootLogin {root_login}\n"
    );
    root_file(
        format!("{}/00-xpanel.conf", os_prof.paths.sshd_config_dir),
        content,
        0o600,
    )
}

/// An account's saved setting (`AccountSetting`), read from its account folder.
fn account_setting(
    state_root: Option<&Path>,
    account: &Account,
    setting: AccountSetting,
) -> Result<Option<serde_json::Value>> {
    match state_root {
        Some(root) => crate::state_store::read_json_if_exists(&root.join(
            xpanel_state::paths::account_setting(&account.username, setting),
        )),
        None => Ok(None),
    }
}

/// The account's saved proxy projects. A record the renderer cannot trust refuses the
/// generation rather than dropping the projects.
fn account_proxy_projects(
    state_root: Option<&Path>,
    account: &Account,
) -> Result<Vec<xpanel_os::proxy_projects::ProxyProject>> {
    let account_id = &account.id;
    let Some(raw) = account_setting(state_root, account, AccountSetting::EdgeProxyProjects)? else {
        return Ok(Vec::new());
    };
    let file = xpanel_os::proxy_projects::parse_file(&raw).ok_or_else(|| {
        XpanelError::new(
            ErrorCode::Validation,
            format!("saved proxy projects of account {account_id} are invalid"),
        )
    })?;
    Ok(file
        .projects
        .into_iter()
        .filter(|p| p.account_id == *account_id)
        .collect())
}

/// NGINX cache control saved by the account: whether its sites cache responses (none saved: on)
/// and the cache key epoch a purge moved them to.
fn account_edge_cache(
    state_root: Option<&Path>,
    account: &Account,
) -> Result<(Option<bool>, Option<String>)> {
    let account_id = &account.id;
    let Some(saved) = account_setting(state_root, account, AccountSetting::EdgeCache)? else {
        return Ok((None, None));
    };
    let enabled = saved.get("enabled").and_then(serde_json::Value::as_bool);
    let epoch = saved.get("epoch").and_then(serde_json::Value::as_str);
    match (enabled, epoch) {
        (Some(on), epoch)
            if epoch.is_none_or(|e| {
                (1..=16).contains(&e.len())
                    && e.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            }) =>
        {
            Ok((Some(on), epoch.map(str::to_owned)))
        }
        _ => Err(XpanelError::new(
            ErrorCode::Validation,
            format!("saved cache settings of account {account_id} are invalid"),
        )),
    }
}

/// A live transfer's mark on its source: `Some(None)` while the account is frozen (its mail
/// waits), `Some(Some(ipv4))` once it is cut over to that address. Only a suspended account
/// honours it. A malformed mark fails the account's nginx file.
pub(crate) fn account_moved(
    state_root: Option<&Path>,
    account: &Account,
) -> Result<Option<Option<String>>> {
    let account_id = &account.id;
    let Some(saved) = account_setting(state_root, account, AccountSetting::EdgeMoved)? else {
        return Ok(None);
    };
    parse_moved(&saved).map(Some).ok_or_else(|| {
        XpanelError::new(
            ErrorCode::Validation,
            format!("the live transfer mark of account {account_id} is invalid"),
        )
    })
}

/// Whether the account is the copy a live transfer makes: until the switch it is closed to visitors,
/// mail and sign-ins, because the last sync undoes what they write.
fn account_arriving(state_root: Option<&Path>, account: &Account) -> Result<bool> {
    Ok(account_setting(state_root, account, AccountSetting::EdgeArriving)?.is_some())
}

/// `{ version: 1, ipv4: null | "a.b.c.d", hostname, movedAt }`, exactly.
pub(crate) fn parse_moved(saved: &serde_json::Value) -> Option<Option<String>> {
    let o = saved.as_object()?;
    let mut keys: Vec<&str> = o.keys().map(String::as_str).collect();
    keys.sort_unstable();
    if keys != ["hostname", "ipv4", "movedAt", "version"]
        || o["version"] != 1
        || !o["hostname"].is_string()
        || !o["movedAt"].is_string()
    {
        return None;
    }
    match &o["ipv4"] {
        serde_json::Value::Null => Some(None),
        serde_json::Value::String(ip) => ip
            .parse::<std::net::Ipv4Addr>()
            .ok()
            .filter(|a| !a.is_unspecified() && !a.is_loopback())
            .map(|a| Some(a.to_string())),
        _ => None,
    }
}

/// The account's IP Blocker entries, refused by every site of the account at the nginx edge. A
/// malformed entry fails the account's nginx file rather than being dropped.
fn account_ip_blocks(state_root: Option<&Path>, account: &Account) -> Result<Option<Vec<String>>> {
    let account_id = &account.id;
    let Some(extras) = account_setting(state_root, account, AccountSetting::WebExtras)? else {
        return Ok(None);
    };
    let mut deny = Vec::new();
    for entry in extras
        .get("ipBlocker")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
    {
        let cidr = entry
            .as_str()
            .and_then(xpanel_os::validate::parse_cidr)
            .filter(|c| {
                // The edge reaches the backend over loopback: never deny it.
                !xpanel_os::validate::is_loopback_cidr(*c)
                    && ["127.0.0.1", "::1"].iter().all(|lo| {
                        xpanel_os::validate::parse_ip(lo)
                            .is_some_and(|ip| !xpanel_os::validate::cidr_contains(*c, ip))
                    })
            })
            .ok_or_else(|| {
                XpanelError::new(
                    ErrorCode::Validation,
                    format!("IP Blocker entry {entry} of account {account_id} is invalid"),
                )
            })?;
        deny.push(xpanel_os::validate::format_cidr(cidr));
    }
    Ok((!deny.is_empty()).then_some(deny))
}

/// What the account saved for the nginx blocks of all its sites.
struct AccountEdge {
    proxy_projects: Vec<xpanel_os::proxy_projects::ProxyProject>,
    policy: Option<xpanel_os::types::AccountEdgePolicyExt>,
    cache: Option<bool>,
}

/// The account's part of the OpenLiteSpeed configuration on the host, less the names other
/// accounts have since.
fn kept_ols_account(
    snapshot: &StateSnapshot,
    account: &Account,
    os: &XpanelOsProfile,
) -> Option<OlsAccountRender> {
    let last = fs::read_to_string(ols_server_config_path(os)).ok()?;
    let others = snapshot
        .domains
        .iter()
        .filter(|d| d.account_id != account.id);
    let served: Vec<String> = others
        .flat_map(|d| ["", "www.", "*."].map(|label| format!("{label}{}", d.name)))
        .collect();
    let served = served.iter().map(String::as_str).collect();
    xpanel_os::web_backend::kept_ols_account(&last, &account.username, &served)
}

fn saved_account_edge(state_root: Option<&Path>, account: &Account) -> Result<AccountEdge> {
    let deny = account_ip_blocks(state_root, account)?;
    let (cache, cache_epoch) = account_edge_cache(state_root, account)?;
    let moved_to = match account.status {
        AccountStatus::Suspended => account_moved(state_root, account)?.flatten(),
        _ => None,
    };
    let arriving = account_arriving(state_root, account)?;
    let any = deny.is_some() || cache_epoch.is_some() || moved_to.is_some() || arriving;
    Ok(AccountEdge {
        proxy_projects: account_proxy_projects(state_root, account)?,
        policy: any.then(|| xpanel_os::types::AccountEdgePolicyExt {
            deny: deny.unwrap_or_default(),
            cache_epoch,
            moved_to,
            arriving,
        }),
        cache,
    })
}

/// The account's NGINX Reverse Proxy Manager rules by site; a record that does not read as a
/// canonical one renders no rule (the xWHM page shows it as invalid).
fn account_proxy_rules(
    state_root: Option<&Path>,
    account: &Account,
) -> BTreeMap<String, Vec<xpanel_os::web::ProxyRule>> {
    account_setting(state_root, account, AccountSetting::EdgeProxyRules)
        .ok()
        .flatten()
        .and_then(|raw| xpanel_os::web::ProxyRulesRecord::parse(&raw))
        .map(|r| r.by_domain())
        .unwrap_or_default()
}

/// WHM Domain Forwarding list; a saved list that is not canonical refuses the generation.
pub(crate) fn read_domain_forwards(
    state_root: Option<&Path>,
) -> Result<Vec<xpanel_state::domain_forwards::DomainForward>> {
    let Some(root) = state_root else {
        return Ok(Vec::new());
    };
    let raw = crate::state_store::read_json_if_exists::<serde_json::Value>(
        &root
            .join(xpanel_state::paths::SERVER_DIR)
            .join(xpanel_state::domain_forwards::DOMAIN_FORWARDS_FILE),
    )?;
    xpanel_state::domain_forwards::parse_forwards(raw.as_ref())
}

/// One nginx server per forward on its own pool address: the ACME challenge, then a 301. A
/// certificate no account owns that names the domain adds the same 301 on 443.
fn render_domain_forwards(
    forwards: &[xpanel_state::domain_forwards::DomainForward],
    certificates: &[crate::ports::CertificateRecord],
    vhost_dir: &str,
) -> Result<RenderedConfigFile> {
    let mut out = String::from("# Managed by xPanel: WHM Domain Forwarding\n");
    for f in forwards {
        // Checked again here: the URL is written inside a quoted nginx return directive.
        let url = xpanel_state::domain_forwards::validate_forward_url(&f.url)?;
        out.push_str(&format!(
            "server {{\n    listen {ip}:80;\n    server_name {d};\n    access_log off;\n    location ^~ /.well-known/acme-challenge/ {{\n        alias {acme}/;\n        default_type text/plain;\n    }}\n    location / {{\n        return 301 \"{url}\";\n    }}\n}}\n",
            ip = f.ip,
            d = f.domain,
            acme = xpanel_os::web::XP_ACME_DIR,
        ));
        if let Some(c) = certificates
            .iter()
            .find(|c| c.account_id.is_none() && c.names.iter().any(|n| n == &f.domain))
        {
            let (cert, key) = xpanel_os::web::cert_paths(&c.id)?;
            out.push_str(&format!(
                "server {{\n    listen {ip}:443 ssl;\n    server_name {d};\n    ssl_certificate {cert};\n    ssl_certificate_key {key};\n    access_log off;\n    return 301 \"{url}\";\n}}\n",
                ip = f.ip,
                d = f.domain,
            ));
        }
    }
    Ok(root_file(
        format!("{vhost_dir}/001-xpanel-domain-forwards.conf"),
        out,
        0o644,
    ))
}

/// The kernel's own part of the flood limits.
const FLOOD_SYSCTL_PATH: &str = "/etc/sysctl.d/90-xpanel-flood.conf";
const FLOOD_SYSCTL: &str = "# Generated by xPanel: half-open connections do not fill the queue of the server.\n\
net.ipv4.tcp_syncookies = 1\n\
net.ipv4.tcp_max_syn_backlog = 8192\n\
net.ipv4.tcp_synack_retries = 3\n";
/// Path of the sysctl drop-in that turns routing on for port forwarding rules.
pub const FORWARDING_SYSCTL_PATH: &str = "/etc/sysctl.d/90-xpanel-forward.conf";

fn nft_family(version: u8) -> &'static str {
    if version == 4 { "ip" } else { "ip6" }
}

fn nft_words(parts: &[&str]) -> String {
    parts
        .iter()
        .filter(|p| !p.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(" ")
}

/// One L4 match per protocol: `tcp dport 8000-8100`, or `meta l4proto udp` with no port.
fn nft_l4_matches(rule: &FirewallRule) -> Vec<String> {
    let protocols: &[&str] = match rule.protocol {
        None => return vec![String::new()],
        Some(FirewallProtocol::Tcp) => &["tcp"],
        Some(FirewallProtocol::Udp) => &["udp"],
        Some(FirewallProtocol::Both) => &["tcp", "udp"],
    };
    protocols
        .iter()
        .map(|p| match rule.port.as_deref() {
            Some(port) => format!("{p} dport {port}"),
            None => format!("meta l4proto {p}"),
        })
        .collect()
}

fn nft_source(rule: &FirewallRule) -> String {
    rule.source
        .as_deref()
        .and_then(parse_cidr_str)
        .map(|c| format!("{} saddr {}", nft_family(c.version), format_cidr(c)))
        .unwrap_or_default()
}

fn nft_comment(comment: &str) -> String {
    if comment.is_empty() {
        String::new()
    } else {
        format!("comment \"{comment}\"")
    }
}

fn nft_action(action: FirewallAction) -> &'static str {
    match action {
        FirewallAction::Accept => "accept",
        FirewallAction::Drop => "goto refuse_blocked",
        FirewallAction::Reject => "goto reject_blocked",
    }
}

fn prefix_set_name(list: &str, version: u8) -> String {
    format!("pl_{list}_v{version}")
}

/// A rule about every port of an address: what it refuses goes no further, and what it accepts
/// is left to the rest of the firewall.
fn nft_gate_lines(
    rule: &FirewallRule,
    lists: &BTreeMap<String, [Vec<ParsedCidr>; 2]>,
) -> Vec<String> {
    let verdict = match rule.action {
        FirewallAction::Accept => "return",
        refused => nft_action(refused),
    };
    let Some(sets) = rule.list.as_deref().map(|name| (name, lists.get(name))) else {
        return vec![nft_words(&[&nft_source(rule), verdict])];
    };
    let (name, Some(sets)) = sets else {
        return Vec::new();
    };
    [4, 6]
        .into_iter()
        .zip(sets)
        .filter(|(_, entries)| !entries.is_empty())
        .map(|(version, _)| {
            let set = prefix_set_name(name, version);
            format!("{} saddr @{set} {verdict}", nft_family(version))
        })
        .collect()
}

/// The input-chain lines of one enabled operator rule, matched top-down after the guards.
fn nft_input_lines(
    rule: &FirewallRule,
    lists: &BTreeMap<String, [Vec<ParsedCidr>; 2]>,
) -> Vec<String> {
    let comment = nft_comment(&rule.comment);
    let tail = nft_words(&[nft_action(rule.action), &comment]);
    match rule.kind {
        FirewallRuleKind::Port | FirewallRuleKind::Ip => {
            let src = nft_source(rule);
            nft_l4_matches(rule)
                .iter()
                .map(|m| nft_words(&[&src, m, &tail]))
                .collect()
        }
        FirewallRuleKind::PrefixList => {
            let Some(name) = rule.list.as_deref() else {
                return Vec::new();
            };
            let Some(sets) = lists.get(name) else {
                return Vec::new();
            };
            let mut out = Vec::new();
            for (version, entries) in [(4u8, &sets[0]), (6u8, &sets[1])] {
                if entries.is_empty() {
                    continue;
                }
                let set = format!(
                    "{} saddr @{}",
                    nft_family(version),
                    prefix_set_name(name, version)
                );
                for m in nft_l4_matches(rule) {
                    out.push(nft_words(&[&set, &m, &tail]));
                }
            }
            out
        }
        FirewallRuleKind::Icmp => {
            // An icmp rule governs ping; error messages and neighbour discovery are base-chain accepts.
            let source = rule.source.as_deref().and_then(parse_cidr_str);
            let src = nft_source(rule);
            let mut out = Vec::new();
            if source.is_none_or(|c| c.version == 4) {
                out.push(nft_words(&[&src, "icmp type echo-request", &tail]));
            }
            if source.is_none_or(|c| c.version == 6) {
                out.push(nft_words(&[&src, "icmpv6 type echo-request", &tail]));
            }
            out
        }
        FirewallRuleKind::Forward => Vec::new(),
    }
}

fn nft_set_block(name: &str, kind: &str, entries: &[String]) -> String {
    let elements = if entries.is_empty() {
        String::new()
    } else {
        format!("    elements = {{ {} }}\n", entries.join(", "))
    };
    format!(
        "  set {name} {{\n    type {kind}\n    flags interval\n    auto-merge\n{elements}  }}\n"
    )
}

/// `decl` hooks the chain into the kernel; a chain without one is only jumped to.
pub(crate) fn nft_chain(name: &str, decl: &str, body: &[String]) -> String {
    let mut out = format!("  chain {name} {{\n");
    if !decl.is_empty() {
        out.push_str(&format!("    {decl}\n"));
    }
    for line in body {
        out.push_str("    ");
        out.push_str(line);
        out.push('\n');
    }
    out.push_str("  }\n");
    out
}

/// The ports outside the doors that the rendered rules open, for the address test.
pub(crate) fn passages(
    snapshot: &StateSnapshot,
    state_root: Option<&Path>,
) -> Result<Vec<Passage>> {
    let cidrs = |raw: &[String]| {
        raw.iter()
            .filter_map(|s| parse_cidr_str(s))
            .collect::<Vec<_>>()
    };
    let hosts: Vec<String> = snapshot
        .accounts
        .iter()
        .filter(|a| a.account.status == AccountStatus::Active)
        .filter_map(|a| a.extra.database_remote_access.as_ref())
        .flatten()
        .map(|h| h.host.trim().to_owned())
        .collect();
    let mut out = vec![Passage {
        port: 3306,
        udp: false,
        sources: Some(cidrs(&hosts)),
        reason: "database",
    }];
    let clients = applied_nfs_clients(state_root)?;
    if !clients.is_empty() {
        out.push(Passage {
            port: 2049,
            udp: false,
            sources: (!clients.iter().any(|c| c == "*")).then(|| cidrs(&clients)),
            reason: "shared_folders",
        });
    }
    let programs = crate::account_runtime::running_private_ports(snapshot);
    out.extend(
        programs
            .iter()
            .filter(|(_, _, open, _)| *open)
            .map(|(port, _, _, protocol)| Passage {
                port: *port,
                udp: *protocol == "udp",
                sources: None,
                reason: "program",
            }),
    );
    Ok(out)
}

/// The saved firewall, validated again before it reaches the kernel; a bad file refuses the generation.
pub(crate) fn stored_firewall(
    snapshot: &StateSnapshot,
    settings: &ServerSettings,
) -> Result<StoredFirewallState> {
    let Some(raw) = snapshot.firewall.as_ref() else {
        return Ok(StoredFirewallState::default());
    };
    let stored: StoredFirewallState = serde_json::from_value(raw.clone()).map_err(|e| {
        XpanelError::new(ErrorCode::Validation, format!("invalid firewall.json: {e}"))
    })?;
    let valid = validate_stored_firewall_state(&stored)?;
    validate_firewall_rule_set(
        &valid.rules,
        &FirewallPorts {
            ssh_port: settings.ssh_port,
            panel_port: settings.panel_port,
            backend_ports: vec![settings.backend_port, settings.backend_tls_port],
        },
    )?;
    Ok(valid)
}

/// Clients of the applied NFS exports the firewall can name: IPv4 addresses or CIDRs, or `*`.
/// Host names and wildcard names stay out; without a client TCP/2049 stays closed.
fn applied_nfs_clients(state_root: Option<&Path>) -> Result<Vec<String>> {
    let Some(raw) = state_root
        .map(|r| {
            crate::state_store::read_json_if_exists::<serde_json::Value>(
                &r.join("server/file-sharing/applied.json"),
            )
        })
        .transpose()?
        .flatten()
    else {
        return Ok(Vec::new());
    };
    let config = xpanel_os::nfs::parse_share_config(&raw)?;
    let mut clients = BTreeSet::new();
    for client in config.shares.iter().flat_map(|s| &s.clients) {
        if client.host == "*" {
            clients.insert("*".to_string());
        } else if let Some(c) = parse_cidr_str(&client.host).filter(|c| c.version == 4) {
            clients.insert(format_cidr(c));
        }
    }
    Ok(clients.into_iter().collect())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_nftables_file(
    snapshot: &StateSnapshot,
    settings: &ServerSettings,
    os_prof: &XpanelOsProfile,
    nfs_clients: &[String],
    panels: &PanelPorts,
    flood: &xpanel_state::types::SecFloodPolicy,
    fronts: &[String],
    refused: crate::host_access::Refused,
    outgoing: &crate::outgoing::Rules,
    bad_addresses: &crate::bad_addresses::Chosen,
) -> Result<(RenderedConfigFile, bool)> {
    let plan = Plan::new(
        &stored_firewall(snapshot, settings)?,
        settings,
        panels,
        Path::new(xpanel_os::geoip::GEOIP_DATABASE),
    )?;
    if plan
        .countries
        .as_ref()
        .is_some_and(|c| c.networks.is_none())
    {
        tracing::warn!("the country database is missing: the firewall refuses nobody by country");
    }

    let mut db_v4 = BTreeSet::new();
    let mut db_v6 = BTreeSet::new();
    for acc in &snapshot.accounts {
        if acc.account.status != AccountStatus::Active {
            continue;
        }
        if let Some(hosts) = &acc.extra.database_remote_access {
            for h in hosts {
                let s = h.host.trim();
                if s.is_empty() {
                    continue;
                }
                if s.contains(':') {
                    db_v6.insert(s.to_string());
                } else {
                    db_v4.insert(s.to_string());
                }
            }
        }
    }

    let banned_list = banned_ports(settings, panels)
        .iter()
        .map(u16::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    let operator_ports = plan.operator_ports();
    let limits = crate::traffic_limits::TrafficLimits::render(
        flood,
        &operator_ports,
        plan.block_ping,
        "goto refuse_flood",
    );
    let bad = bad_addresses.rules(&operator_ports);
    let gate: Vec<String> = plan
        .rules
        .iter()
        .filter(|r| plan.is_gate_rule(r))
        .flat_map(|r| nft_gate_lines(r, &plan.lists))
        .collect();

    let mut input_lines = vec![
        "iif \"lo\" accept".to_string(),
        "ct state invalid drop".to_string(),
        "ct state new meta pkttype host counter name \"xpc_seen\"".to_string(),
    ];
    if !gate.is_empty() {
        input_lines.push("jump gate".to_string());
    }
    let (hand_sets, by_hand) = crate::traffic_limits::by_hand("goto refuse_blocked");
    input_lines.extend(by_hand);
    input_lines.extend([
        format!("ip saddr @xpanel_banned tcp dport {{ {banned_list} }} goto refuse_blocked"),
        format!("ip6 saddr @xpanel_banned6 tcp dport {{ {banned_list} }} goto refuse_blocked"),
    ]);
    if !limits.packets.is_empty() {
        input_lines.push("jump packets".to_string());
    }
    input_lines.extend([
        "ct state established,related accept".to_string(),
        // OpenLiteSpeed's console and sample site, 7080 and 8088, listen on every address from the
        // moment its package is installed, whichever engine serves the sites.
        format!(
            "tcp dport {{ {}, {}, 12083, 12087, 12096, 7080, 8088 }} drop comment \"xpanel: backend is loopback-only\"",
            settings.backend_port, settings.backend_tls_port
        ),
        "icmp type { destination-unreachable, time-exceeded, parameter-problem } accept".to_string(),
        "icmpv6 type { destination-unreachable, packet-too-big, time-exceeded, parameter-problem } accept".to_string(),
        "icmpv6 type { nd-router-solicit, nd-router-advert, nd-neighbor-solicit, nd-neighbor-advert } ip6 hoplimit 255 accept".to_string(),
        "icmpv6 type { mld-listener-query, mld-listener-report, mld-listener-done, mld2-listener-report } ip6 saddr fe80::/10 accept".to_string(),
        "ip6 daddr fe80::/64 udp dport 546 accept comment \"xpanel: dhcpv6 client\"".to_string(),
    ]);
    input_lines.extend(bad.jump);
    if !limits.connections.is_empty() {
        input_lines.push("jump connections".to_string());
    }
    if plan.block_ping {
        input_lines
            .push("icmp type echo-request drop comment \"xpanel: ping blocked\"".to_string());
        input_lines
            .push("icmpv6 type echo-request drop comment \"xpanel: ping blocked\"".to_string());
    }
    if plan.enabled {
        // Rules from before they held on every port come after the websites and the sign-in ports.
        if !plan.every_port {
            input_lines.extend(plan.door_lines(crate::firewall_plan::first_doors));
        }
        for rule in &plan.rules {
            input_lines.extend(nft_input_lines(rule, &plan.lists));
        }
        if !plan.block_ping {
            input_lines.push("icmp type echo-request accept comment \"xpanel: ping\"".to_string());
            input_lines
                .push("icmpv6 type echo-request accept comment \"xpanel: ping\"".to_string());
        }
        input_lines.extend(plan.country_lines());
        input_lines
            .extend(plan.door_lines(|d| plan.every_port || !crate::firewall_plan::first_doors(d)));
        input_lines.push("udp dport 53 accept comment \"xpanel: dns\"".to_string());
    }
    input_lines.push(
        "ip saddr @xpanel_dbremote4 tcp dport 3306 accept comment \"xpanel: remote database access\""
            .to_string(),
    );
    input_lines.push(
        "ip6 saddr @xpanel_dbremote6 tcp dport 3306 accept comment \"xpanel: remote database access\""
            .to_string(),
    );
    if !plan.enabled {
        input_lines
            .push("tcp dport 3306 drop comment \"xpanel: remote database access\"".to_string());
    }
    if nfs_clients.iter().any(|c| c == "*") {
        input_lines.push("tcp dport 2049 accept comment \"xpanel: nfs clients\"".to_string());
    } else if !nfs_clients.is_empty() {
        input_lines.push(format!(
            "ip saddr {{ {} }} tcp dport 2049 accept comment \"xpanel: nfs clients\"",
            nfs_clients.join(", ")
        ));
    }

    // Project and published container ports: open projects are reachable from outside; on
    // loopback only the owner may connect to or answer from such a port.
    let app_ports = crate::account_runtime::running_private_ports(snapshot);
    for (port, _, open, protocol) in &app_ports {
        if *open {
            input_lines.push(format!(
                "{protocol} dport {port} accept comment \"xpanel: app port\""
            ));
        }
    }
    if plan.enabled {
        input_lines.push("ct state new meta pkttype host goto refuse_closed".to_string());
    }
    // The web server behind nginx takes the visitor address from the connection's sender, so only
    // nginx and the server's own checks connect to it.
    // An account's process on the port of a stopped service gets no answer out, so no request
    // ever reaches it. The sub-ids of rootless containers count as the account.
    let ports = [
        &[settings.backend_port, settings.backend_tls_port][..],
        MANAGEMENT_BACKEND_PORTS,
    ]
    .concat()
    .iter()
    .map(u16::to_string)
    .collect::<Vec<_>>()
    .join(", ");
    let mut rules = vec![
        format!(
            "oif \"lo\" tcp dport {} meta skuid != {{ \"root\", \"{}\" }} reject with tcp reset comment \"xpanel: web backend\"",
            settings.backend_port, os_prof.paths.nginx_user
        ),
        format!(
            "oif \"lo\" tcp sport {{ {ports} }} meta skuid {{ 1000-60000, 100000-4294967294 }} drop comment \"xpanel: port of a service\""
        ),
    ];
    rules.extend(app_ports.iter().flat_map(|(port, uid, _, protocol)| {
            let refuse = if *protocol == "tcp" { "reject with tcp reset" } else { "drop" };
            [
                format!("oif \"lo\" {protocol} dport {port} meta skuid != {uid} {refuse} comment \"xpanel: app port\""),
                format!("oif \"lo\" {protocol} sport {port} meta skuid != {uid} drop comment \"xpanel: app port\""),
            ]
        }));
    rules.extend(refused.rules(os_prof));
    rules.extend(outgoing.jump.clone());
    let output = format!(
        "\n{}",
        nft_chain(
            "output",
            "type filter hook output priority filter; policy accept;",
            &rules
        )
    );
    let forwards: Vec<(&FirewallRule, (ParsedIp, u16))> = plan
        .rules
        .iter()
        .filter(|r| r.kind == FirewallRuleKind::Forward)
        .filter_map(|r| {
            r.forward_to
                .as_deref()
                .and_then(parse_forward_target)
                .map(|t| (r, t))
        })
        .collect();
    let target_text = |ip: ParsedIp, port: u16| {
        if ip.version == 4 {
            format!("{}:{port}", format_ip(ip))
        } else {
            format!("[{}]:{port}", format_ip(ip))
        }
    };
    let forward_matches = |verdict: &str| -> Vec<String> {
        let mut out = Vec::new();
        for (rule, (ip, port)) in &forwards {
            for m in nft_l4_matches(rule) {
                let proto = m.split(' ').next().unwrap_or("tcp");
                out.push(format!(
                    "{} daddr {} {proto} dport {port} ct status dnat {verdict}",
                    nft_family(ip.version),
                    format_ip(*ip)
                ));
            }
        }
        out
    };
    let mut forward_body = Vec::new();
    if !gate.is_empty() {
        forward_body.push("jump gate".to_string());
    }
    forward_body.push("ct state established,related accept".to_string());
    forward_body.extend(forward_matches("accept"));
    let mut nat = String::new();
    if !forwards.is_empty() {
        let mut pre = Vec::new();
        for (rule, (ip, port)) in &forwards {
            let scope = match rule.source.as_deref().and_then(parse_cidr_str) {
                Some(_) => nft_source(rule),
                None => format!(
                    "meta nfproto {}",
                    if ip.version == 4 { "ipv4" } else { "ipv6" }
                ),
            };
            let dnat = format!(
                "dnat {} to {}",
                nft_family(ip.version),
                target_text(*ip, *port)
            );
            let comment = nft_comment(&rule.comment);
            for m in nft_l4_matches(rule) {
                pre.push(nft_words(&[&scope, &m, &dnat, &comment]));
            }
        }
        nat.push('\n');
        nat.push_str(&nft_chain(
            "prerouting",
            "type nat hook prerouting priority dstnat; policy accept;",
            &pre,
        ));
        nat.push('\n');
        nat.push_str(&nft_chain(
            "postrouting",
            "type nat hook postrouting priority srcnat; policy accept;",
            &forward_matches("masquerade"),
        ));
    }

    let db4: Vec<String> = db_v4.into_iter().collect();
    let db6: Vec<String> = db_v6.into_iter().collect();
    let mut sets = String::from(
        "  set xpanel_banned {\n    type ipv4_addr\n    flags timeout\n    timeout 3600s\n    size 65536\n  }\n  set xpanel_banned6 {\n    type ipv6_addr\n    flags timeout\n    timeout 3600s\n    size 65536\n  }\n",
    );
    sets.push_str(&hand_sets);
    sets.push_str(&limits.sets);
    sets.push_str(&nft_set_block("xpanel_dbremote4", "ipv4_addr", &db4));
    sets.push_str(&nft_set_block("xpanel_dbremote6", "ipv6_addr", &db6));
    let mut trusted: [Vec<String>; 2] = Default::default();
    for cidr in fronts
        .iter()
        .filter_map(|f| parse_cidr_str(f))
        .chain(plan.trusted.iter().copied())
    {
        trusted[usize::from(cidr.version == 6)].push(format_cidr(cidr));
    }
    let kinds = ["ipv4_addr", "ipv6_addr"];
    for (index, kind) in kinds.iter().enumerate() {
        sets.push_str(&nft_set_block(TRUSTED_SETS[index], kind, &trusted[index]));
    }
    if plan.countries.is_some() {
        for (index, networks) in plan.country_sets().iter().enumerate() {
            sets.push_str(&nft_set_block(
                crate::firewall_plan::COUNTRY_SETS[index],
                kinds[index],
                networks,
            ));
        }
    }
    for (name, version, entries) in plan.door_sets() {
        sets.push_str(&nft_set_block(
            &name,
            kinds[usize::from(version == 6)],
            &entries,
        ));
    }
    for (name, lists) in &plan.lists {
        for (index, kind) in kinds.iter().enumerate() {
            let entries: Vec<String> = lists[index].iter().map(|c| format_cidr(*c)).collect();
            if !entries.is_empty() {
                let version = if index == 0 { 4 } else { 6 };
                sets.push_str(&nft_set_block(
                    &prefix_set_name(name, version),
                    kind,
                    &entries,
                ));
            }
        }
    }
    sets.push_str(&crate::firewall_hits::sets());
    sets.push_str(&outgoing.sets);
    sets.push_str(&bad.sets);

    let mut chains = crate::firewall_hits::refuse_chains();
    chains.push_str(&outgoing.chains);
    chains.push_str(&bad.chains);
    if !gate.is_empty() {
        chains.push_str(&nft_chain("gate", "", &gate));
    }
    let spared = ["ip", "ip6"]
        .iter()
        .enumerate()
        .map(|(index, family)| format!("{family} saddr @{} return", TRUSTED_SETS[index]));
    for (name, rules) in [
        ("packets", limits.packets),
        ("connections", limits.connections),
    ] {
        if !rules.is_empty() {
            chains.push_str(&nft_chain(
                name,
                "",
                &spared.clone().chain(rules).collect::<Vec<_>>(),
            ));
        }
    }
    // Before the kernel keeps a record of the connection, so a flood fills no table.
    if flood.enabled && flood.network_reviewed {
        let ports = operator_ports
            .iter()
            .map(u16::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        let mut early = vec![
            "iif \"lo\" accept".to_string(),
            "tcp flags & (fin | syn | rst | psh | ack | urg) == 0x0 drop".to_string(),
            "tcp flags & (fin | syn) == fin | syn drop".to_string(),
            "tcp flags & (syn | rst) == syn | rst drop".to_string(),
            format!("tcp dport {{ {ports} }} accept"),
        ];
        early.extend(limits.held);
        chains.push_str(&nft_chain(
            "early",
            "type filter hook prerouting priority raw; policy accept;",
            &early,
        ));
    }

    let policy = if plan.enabled { "drop" } else { "accept" };
    let content = format!(
        "#!/usr/sbin/nft -f\n\
# Generated by xPanel. Manual edits are overwritten on the next firewall save.\n\
# Only table inet xpanel is managed here; tables of other tools are left alone.\n\n\
table inet xpanel\n\
delete table inet xpanel\n\n\
table inet xpanel {{\n\
{sets}\n{chains}{input}\n{forward}{output}{nat}}}\n",
        input = nft_chain(
            "input",
            &format!("type filter hook input priority filter; policy {policy};"),
            &input_lines
        ),
        forward = nft_chain(
            "forward",
            "type filter hook forward priority filter; policy drop;",
            &forward_body
        ),
    );
    Ok((
        root_file(os_prof.paths.nftables_conf.clone(), content, 0o600),
        !forwards.is_empty(),
    ))
}

/// Routing for port forwards: the families of the enabled forward targets.
fn render_forwarding_sysctl(snapshot: &StateSnapshot) -> Option<RenderedConfigFile> {
    let fw: StoredFirewallState = snapshot
        .firewall
        .as_ref()
        .and_then(|v| serde_json::from_value(v.clone()).ok())?;
    if !fw.enabled.unwrap_or(!fw.rules.is_empty()) {
        return None;
    }
    let families: BTreeSet<u8> = fw
        .rules
        .iter()
        .filter(|r| r.enabled && r.kind == FirewallRuleKind::Forward)
        .filter_map(|r| r.forward_to.as_deref().and_then(parse_forward_target))
        .map(|(ip, _)| ip.version)
        .collect();
    if families.is_empty() {
        return None;
    }
    let mut content = String::from("# Generated by xPanel: port forwarding rules need routing.\n");
    if families.contains(&4) {
        content.push_str("net.ipv4.ip_forward = 1\n");
    }
    if families.contains(&6) {
        content.push_str("net.ipv6.conf.all.forwarding = 1\n");
    }
    Some(root_file(FORWARDING_SYSCTL_PATH, content, 0o644))
}

fn render_mariadb_dropin(os: &SupportedOs, state_root: Option<&Path>) -> RenderedConfigFile {
    let path = if os.family == OsFamily::Rhel {
        "/etc/my.cnf.d/90-xpanel.cnf"
    } else {
        "/etc/mysql/mariadb.conf.d/90-xpanel.cnf"
    };
    let slow_log = if os.family == OsFamily::Rhel {
        "/var/log/mariadb/mariadb-slow.log"
    } else {
        "/var/log/mysql/mariadb-slow.log"
    };

    let tweaks: Option<serde_json::Value> = state_root.and_then(|r| {
        read_json_if_exists(&r.join("server/tweak-settings.json"))
            .ok()
            .flatten()
    });
    let val_bool = |key: &str, default: bool| -> bool {
        tweaks
            .as_ref()
            .and_then(|t| t.get(key))
            .and_then(|v| v.as_bool())
            .unwrap_or(default)
    };

    let mut lines = vec![
        "# Managed by xPanel Tweak Settings (SQL). Changes here are replaced on the next generation.".to_string(),
        "[mysqld]".to_string(),
    ];
    if val_bool(
        os_db::TWEAK_AUTOTUNE_LIMITS.0,
        os_db::TWEAK_AUTOTUNE_LIMITS.1,
    ) {
        lines.push("open_files_limit = 16384".to_string());
        lines.push("max_allowed_packet = 256M".to_string());
    }
    if val_bool(os_db::TWEAK_INNODB_BY_RAM.0, os_db::TWEAK_INNODB_BY_RAM.1)
        && let Ok(meminfo) = fs::read_to_string("/proc/meminfo")
        && let Some(kb_line) = meminfo.lines().find(|l| l.starts_with("MemTotal:"))
        && let Some(kb) = kb_line
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse::<u64>().ok())
    {
        let pool_mb = ((kb / 1024) / 4 / 128 * 128).max(128);
        lines.push(format!("innodb_buffer_pool_size = {pool_mb}M"));
    }
    for key in [os_db::TWEAK_DEFAULT_COLLATION, os_db::TWEAK_DEFAULT_MODE] {
        let saved = tweaks.as_ref().and_then(|t| t.get(key)?.as_str());
        let options = os_db::default_options(key, saved.unwrap_or_default());
        lines.extend(options.iter().map(|(name, v)| format!("{name} = {v}")));
    }
    if val_bool("sql.slowQueryLog", false) {
        let long_time = tweaks
            .as_ref()
            .and_then(|t| t.get("sql.longQueryTime"))
            .and_then(|v| v.as_f64())
            .unwrap_or(2.0);
        lines.push("slow_query_log = 1".to_string());
        lines.push(format!("long_query_time = {long_time}"));
        lines.push(format!("slow_query_log_file = {slow_log}"));
    }
    root_file(path, format!("{}\n", lines.join("\n")), 0o644)
}

/// The folder of the slow log, where the package of the server does not bring it: without it the
/// server says once that it cannot open the log and records nothing.
fn missing_log_folder(dropin: &str, os: &SupportedOs) -> Option<HostAction> {
    let mut options = dropin.lines().filter_map(|l| l.split_once(" = "));
    let (_, log) = options.find(|(name, _)| *name == "slow_query_log_file")?;
    let folder = Path::new(log).parent().filter(|f| !f.exists())?;
    let group = if os.family == OsFamily::Rhel {
        "mysql"
    } else {
        "adm"
    };
    Some(HostAction::EnsureDir {
        path: folder.display().to_string(),
        mode: 0o2750,
        owner: "mysql".to_owned(),
        group: group.to_owned(),
    })
}

fn render_account_slice_file(
    acc: &AccountRecord,
    res: &ResourceLimits,
    io_device: Option<&str>,
) -> RenderedConfigFile {
    let uid = acc.account.uid;
    let user = &acc.account.username;
    let mut lines = vec![
        format!(
            "# Generated by xPanel for account {user} (uid {uid}). Manual edits are overwritten."
        ),
        "[Unit]".to_string(),
        format!("Description=xPanel account {user}"),
        "Documentation=man:systemd.resource-control(5)".to_string(),
        "Before=slices.target".to_string(),
        String::new(),
        "[Slice]".to_string(),
        "MemoryAccounting=yes".to_string(),
    ];
    if let Limit::Bounded(mem) = res.memory_mb {
        let high = (mem * 9 / 10).max(1);
        lines.push(format!("MemoryHigh={high}M"));
        lines.push(format!("MemoryMax={mem}M"));
        lines.push("MemorySwapMax=0".to_string());
    } else {
        lines.push("MemoryMax=infinity".to_string());
    }
    lines.push("TasksAccounting=yes".to_string());
    match res.max_processes {
        Limit::Bounded(n) => lines.push(format!("TasksMax={n}")),
        Limit::Unlimited => lines.push("TasksMax=infinity".to_string()),
    }
    lines.push("CPUAccounting=yes".to_string());
    match res.cpu_percent {
        Limit::Bounded(p) => lines.push(format!("CPUQuota={p}%")),
        Limit::Unlimited => lines.push("CPUQuota=infinity".to_string()),
    }
    lines.push("IOAccounting=yes".to_string());
    if let Some(dev) = io_device {
        if let Limit::Bounded(b) = res.io_read_bps {
            lines.push(format!("IOReadBandwidthMax={dev} {b}"));
        }
        if let Limit::Bounded(b) = res.io_write_bps {
            lines.push(format!("IOWriteBandwidthMax={dev} {b}"));
        }
        if let Limit::Bounded(i) = res.io_read_iops {
            lines.push(format!("IOReadIOPSMax={dev} {i}"));
        }
        if let Limit::Bounded(i) = res.io_write_iops {
            lines.push(format!("IOWriteIOPSMax={dev} {i}"));
        }
    }
    root_file(
        format!("/etc/systemd/system/xpanel-{uid}.slice"),
        format!("{}\n", lines.join("\n")),
        0o644,
    )
}

fn render_login_slice_dropin_file(
    acc: &AccountRecord,
    res: &ResourceLimits,
    io_device: Option<&str>,
) -> RenderedConfigFile {
    let uid = acc.account.uid;
    let user = &acc.account.username;
    let mut lines = vec![
        format!("# Generated by xPanel (login sessions of {user}). Manual edits are overwritten."),
        format!(
            "# Mirrors the limits of xpanel-{uid}.slice for logind sessions (SSH). Separate budget, same caps."
        ),
        "[Slice]".to_string(),
        "MemoryAccounting=yes".to_string(),
    ];
    if let Limit::Bounded(mem) = res.memory_mb {
        let high = (mem * 9 / 10).max(1);
        lines.push(format!("MemoryHigh={high}M"));
        lines.push(format!("MemoryMax={mem}M"));
        lines.push("MemorySwapMax=0".to_string());
    } else {
        lines.push("MemoryMax=infinity".to_string());
    }
    lines.push("TasksAccounting=yes".to_string());
    match res.max_processes {
        Limit::Bounded(n) => lines.push(format!("TasksMax={n}")),
        Limit::Unlimited => lines.push("TasksMax=infinity".to_string()),
    }
    lines.push("CPUAccounting=yes".to_string());
    match res.cpu_percent {
        Limit::Bounded(p) => lines.push(format!("CPUQuota={p}%")),
        Limit::Unlimited => lines.push("CPUQuota=infinity".to_string()),
    }
    lines.push("IOAccounting=yes".to_string());
    if let Some(dev) = io_device {
        if let Limit::Bounded(b) = res.io_read_bps {
            lines.push(format!("IOReadBandwidthMax={dev} {b}"));
        }
        if let Limit::Bounded(b) = res.io_write_bps {
            lines.push(format!("IOWriteBandwidthMax={dev} {b}"));
        }
        if let Limit::Bounded(i) = res.io_read_iops {
            lines.push(format!("IOReadIOPSMax={dev} {i}"));
        }
        if let Limit::Bounded(i) = res.io_write_iops {
            lines.push(format!("IOWriteIOPSMax={dev} {i}"));
        }
    }
    root_file(
        format!("/etc/systemd/system/user-{uid}.slice.d/50-xpanel.conf"),
        format!("{}\n", lines.join("\n")),
        0o644,
    )
}

/// Every folder that holds homes, but `/home`, which `ProtectHome=` empties.
fn home_roots(accounts: &[&AccountRecord]) -> BTreeSet<String> {
    accounts
        .iter()
        .filter_map(|a| a.account.home.rsplit_once('/'))
        .map(|(root, _)| root.to_owned())
        .filter(|root| root != "/home")
        .collect()
}

/// Opens the socket of a pool again when its file is gone.
pub(crate) fn open_fpm_socket(paths: &xpanel_os::web_backend::FpmPaths) -> HostAction {
    HostAction::OpenSocket {
        socket: paths.socket_unit.clone(),
        service: paths.unit.clone(),
        path: paths.socket.clone(),
    }
}

/// The socket of a pool, with the owner and mode its settings name. It stays open while the pool
/// restarts, so visitors wait instead of getting an error.
fn render_fpm_socket_unit(acc: &AccountRecord, version: &str) -> Option<RenderedConfigFile> {
    let user = &acc.account.username;
    let paths = fpm_paths(user, version).ok()?;
    Some(root_file(
        format!("/etc/systemd/system/{}", paths.socket_unit),
        format!(
            "# Generated by xPanel (socket of PHP {version} FPM for {user}). Manual edits are overwritten.\n\
[Unit]\n\
Description=xPanel socket of PHP-FPM {version} for {user}\n\n\
[Socket]\n\
ListenStream={}\n\
SocketUser={user}\n\
SocketGroup={user}\n\
SocketMode=0660\n\
DirectoryMode=0755\n\
Backlog={FPM_BACKLOG}\n",
            paths.socket
        ),
        0o644,
    ))
}

fn render_fpm_service_unit(
    acc: &AccountRecord,
    version: &str,
    os_prof: &XpanelOsProfile,
    tuning: &xpanel_os::HostTuning,
    home_roots: &BTreeSet<String>,
) -> Option<RenderedConfigFile> {
    let bin = os_prof.php_fpm_binary(version).ok()?;
    let opcache = xpanel_os::host_tuning::opcache_options(tuning);
    let paths = fpm_paths(&acc.account.username, version).ok()?;
    let user = &acc.account.username;
    let uid = acc.account.uid;
    let home = &acc.account.home;
    // The panel's own folders are empty to PHP but for the pool's settings and log folder, and so
    // is every folder of homes but for this home. The folders above a part are named too: systemd
    // 239 makes a missing one under the unit's umask, and the pool could not enter it.
    let hidden: String = [
        "/etc/xpanel",
        account_config::ACCOUNTS_ROOT,
        &account_config::account_dir(user),
        "/var/lib/xpanel",
        "/var/log/xpanel",
        account_logs::ACCOUNTS_ROOT,
        &account_logs::account_dir(user),
    ]
    .into_iter()
    .chain(home_roots.iter().map(String::as_str))
    .map(|folder| format!("TemporaryFileSystem={folder}:ro\n"))
    .collect();
    let settings = account_config::part_dir(user, Part::PhpFpm);
    // The pool listens on a unix socket; PHP code may bind no TCP port.
    let guard = bind_guard(None).join(" ");
    let sendmail = sendmail_bind();
    let content = format!(
        "# Generated by xPanel (PHP {version} FPM for {user}). Manual edits are overwritten.\n\
[Unit]\n\
Description=xPanel PHP-FPM {version} for {user}\n\
Wants={socket_unit}\n\
After=network.target {socket_unit}\n\
StartLimitIntervalSec=0\n\n\
[Service]\n\
Type=notify\n\
ExecStart={guard} {bin}{opcache} --nodaemonize --fpm-config {}\n\
ExecReload=/bin/kill -USR2 $MAINPID\n\
Environment=FPM_SOCKETS={socket}=3\n\
KillMode=mixed\n\
KillSignal=SIGQUIT\n\
TimeoutStopSec={stop_secs}s\n\
Restart=on-failure\n\
RestartSec=2s\n\
LogsDirectory={}\n\
LogsDirectoryMode=0750\n\
LimitNOFILE=65536\n\
SocketBindAllow=udp\n\
SocketBindDeny=any\n\
User={user}\n\
Group={user}\n\
Slice=xpanel-{uid}.slice\n\
UMask=0027\n\
PrivateTmp=yes\n\
PrivateDevices=yes\n\
ProtectSystem=strict\n\
ProtectHome=tmpfs\n\
{hidden}\
BindPaths={home}\n\
BindPaths={log_dir}\n\
BindReadOnlyPaths={settings}\n\
{sendmail}\
ReadWritePaths={home} {log_dir}\n\
ProtectProc=invisible\n\
ProtectKernelTunables=yes\n\
ProtectKernelModules=yes\n\
ProtectKernelLogs=yes\n\
ProtectControlGroups=yes\n\
ProtectClock=yes\n\
ProtectHostname=yes\n\
NoNewPrivileges=yes\n\
RestrictSUIDSGID=yes\n\
RestrictNamespaces=yes\n\
RestrictRealtime=yes\n\
LockPersonality=yes\n\
RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6\n\
SystemCallArchitectures=native\n\
CapabilityBoundingSet=\n\
AmbientCapabilities=\n\n\
[Install]\n\
WantedBy=multi-user.target\n",
        paths.config,
        paths.logs_directory,
        log_dir = paths.log_dir,
        socket = paths.socket,
        socket_unit = paths.socket_unit,
        // PHP-FPM ends the pages itself first.
        stop_secs = FPM_PAGE_GRACE_SECS + 5,
    );
    Some(root_file(
        format!("/etc/systemd/system/{}", paths.unit),
        content,
        0o644,
    ))
}

const SITE_MAIL_SOCKET: &str = "xpanel-sendmail.socket";
/// A small program beside Postfix, see [`postfix_service_units`].
struct PostfixService {
    unit: &'static str,
    what: &'static str,
    /// Below the queue folder.
    socket: &'static str,
    option: &'static str,
    memory: &'static str,
}

const FOOTER_SERVICE: PostfixService = PostfixService {
    unit: "xpanel-mail-footers",
    what: "footers of outgoing mail",
    socket: "xpanel/footers.sock",
    option: "--footers",
    memory: "512M",
};
const MAIL_TLS_SERVICE: PostfixService = PostfixService {
    unit: "xpanel-mail-tls",
    what: "answers to Postfix about the encryption other mail domains ask for",
    socket: xpanel_os::mta_sts::SOCKET,
    option: "--mail-tls",
    memory: "128M",
};

/// Whether an action starts a socket in the queue folder of Postfix.
pub(crate) fn starts_mail_socket(action: &HostAction) -> bool {
    matches!(action, HostAction::Systemd { verb, unit } if verb == "start"
        && [FOOTER_SERVICE, MAIL_TLS_SERVICE]
            .iter()
            .any(|s| unit.strip_suffix(".socket") == Some(s.unit)))
}

/// The guard of the running release: it ships with the agent that writes units naming it, so an
/// upgrade driven by an older installer cannot leave units pointing at a file not yet installed.
pub(crate) const BIND_GUARD: &str = "/opt/xpanel/current/rust/bin/xpanel-bind-guard";

/// The command prefix of every process that runs as an account under
/// [`account_isolation_lines`]: it may bind TCP only on `port` (none: no TCP port at all).
/// `SocketBindDeny=` needs a systemd built with BPF; this Landlock guard holds without it.
pub(crate) fn bind_guard(port: Option<u16>) -> Vec<String> {
    let mut argv = vec![BIND_GUARD.to_owned()];
    if let Some(port) = port {
        argv.extend(["--allow-tcp".to_owned(), port.to_string()]);
    }
    argv.push("--".to_owned());
    argv
}

/// The property that puts [`SITE_SENDMAIL`] in the place of the server's sendmail for a program
/// that runs as an account, on a server with Postfix: elsewhere systemd would make an empty file
/// there. A release without the program is skipped, so a unit starts after a rollback.
fn sendmail_property(postfix: bool) -> Option<String> {
    postfix.then(|| format!("BindReadOnlyPaths=-{SITE_SENDMAIL}:/usr/sbin/sendmail"))
}

pub(crate) fn sendmail_bind_property() -> Option<String> {
    sendmail_property(has_postfix())
}

fn sendmail_bind() -> String {
    sendmail_bind_property().map_or_else(String::new, |line| line + "\n")
}

fn has_postfix() -> bool {
    Path::new("/usr/sbin/postfix").exists()
}

/// Whether the live settings are those of a server with Postfix when it is installed, and only then.
pub(crate) fn follows_postfix() -> bool {
    let socket = format!("/etc/systemd/system/{SITE_MAIL_SOCKET}");
    has_postfix() == Path::new(&socket).exists()
}

/// The service that sends the accounts' mail and the socket that starts it. It becomes the account
/// of each message, and Postfix's sendmail then takes the mail server's group: so it holds two
/// capabilities and leaves new privileges allowed. A start limit would stop the mail of every
/// account; the socket has one of its own.
fn site_mail_units() -> [RenderedConfigFile; 2] {
    let head = "# Generated by xPanel. Manual edits are overwritten.\n\
[Unit]\n\
Description=xPanel mail of the accounts' programs\n";
    [
        root_file(
            format!("/etc/systemd/system/{SITE_MAIL_SOCKET}"),
            format!(
                "{head}\n\
[Socket]\n\
ListenSequentialPacket=/run/xpanel-fpm/sendmail.sock\n\
SocketMode=0666\n\
DirectoryMode=0755\n\n\
[Install]\n\
WantedBy=sockets.target\n"
            ),
            0o644,
        ),
        root_file(
            "/etc/systemd/system/xpanel-sendmail.service".to_owned(),
            format!(
                "{head}\
StartLimitIntervalSec=0\n\n\
[Service]\n\
ExecStart={SITE_SENDMAIL} --serve\n\
LimitNOFILE=4096\n\
CapabilityBoundingSet=CAP_SETUID CAP_SETGID\n\
ProtectSystem=strict\n\
ReadWritePaths=-/var/spool/postfix\n\
ProtectHome=yes\n\
PrivateTmp=yes\n\
PrivateDevices=yes\n\
ProtectKernelTunables=yes\n\
ProtectKernelModules=yes\n\
ProtectKernelLogs=yes\n\
ProtectControlGroups=yes\n\
ProtectClock=yes\n\
ProtectHostname=yes\n\
RestrictNamespaces=yes\n\
RestrictRealtime=yes\n\
LockPersonality=yes\n\
RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK\n\
SystemCallArchitectures=native\n"
            ),
            0o644,
        ),
    ]
}

/// A service Postfix's own programs ask inside their queue folder, and the socket that starts it.
/// It has no rights of its own, reads what the group of Postfix may read, and writes nothing.
/// It requires its socket: systemd refuses to start that again while the service runs.
fn postfix_service_units(service: &PostfixService) -> [RenderedConfigFile; 2] {
    let PostfixService {
        unit,
        what,
        socket,
        option,
        memory,
    } = service;
    let head = format!(
        "# Generated by xPanel. Manual edits are overwritten.\n\
[Unit]\n\
Description=xPanel {what}\n"
    );
    [
        root_file(
            format!("/etc/systemd/system/{unit}.socket"),
            format!(
                "{head}\n\
[Socket]\n\
ListenStream={}/{socket}\n\
SocketUser=postfix\n\
SocketGroup=postfix\n\
SocketMode=0660\n\
DirectoryMode=0755\n\n\
[Install]\n\
WantedBy=sockets.target\n",
                xpanel_os::mta_sts::QUEUE
            ),
            0o644,
        ),
        root_file(
            format!("/etc/systemd/system/{unit}.service"),
            format!(
                "{head}\
Requires={unit}.socket\n\
After={unit}.socket\n\
StartLimitIntervalSec=0\n\n\
[Service]\n\
ExecStart={SITE_SENDMAIL} {option}\n\
DynamicUser=yes\n\
SupplementaryGroups=postfix\n\
MemoryMax={memory}\n\
CapabilityBoundingSet=\n\
NoNewPrivileges=yes\n\
ProtectSystem=strict\n\
ProtectHome=yes\n\
PrivateTmp=yes\n\
PrivateDevices=yes\n\
PrivateNetwork=yes\n\
ProtectKernelTunables=yes\n\
ProtectKernelModules=yes\n\
ProtectKernelLogs=yes\n\
ProtectControlGroups=yes\n\
ProtectClock=yes\n\
ProtectHostname=yes\n\
RestrictNamespaces=yes\n\
RestrictRealtime=yes\n\
RestrictSUIDSGID=yes\n\
LockPersonality=yes\n\
MemoryDenyWriteExecute=yes\n\
RestrictAddressFamilies=AF_UNIX\n\
SystemCallArchitectures=native\n"
            ),
            0o644,
        ),
    ]
}

/// How a unit that runs as an account or a dynamic user reads its root-only file `source`: the lines of
/// its `[Service]` part, and the path its program opens. Without `LoadCredential=` root copies the
/// file at each start into a folder of the unit's own, which only the unit's user enters.
pub(crate) fn unit_config(
    os_prof: &XpanelOsProfile,
    unit: &str,
    name: &str,
    source: &str,
) -> (String, String) {
    if os_prof.systemd_is_current() {
        return (
            format!("LoadCredential={name}:{source}"),
            format!("${{CREDENTIALS_DIRECTORY}}/{name}"),
        );
    }
    let folder = format!("xpanel-unit-config/{unit}");
    let path = format!("/run/{folder}/{name}");
    (
        format!(
            "RuntimeDirectory={folder}\n\
RuntimeDirectoryMode=0700\n\
ExecStartPre=+/usr/bin/install -T -m 0444 {source} {path}"
        ),
        path,
    )
}

pub(crate) fn account_isolation_lines(
    user: &str,
    uid: u32,
    bind_root: &str,
    writable: &str,
    read_only_home: bool,
) -> String {
    let bind_directive = if read_only_home {
        format!("BindReadOnlyPaths={bind_root}")
    } else {
        format!("BindPaths={bind_root}")
    };
    let rw_directive = if writable.is_empty() {
        format!("ReadWritePaths={bind_root}")
    } else if read_only_home {
        format!("ReadWritePaths={writable}")
    } else {
        format!("ReadWritePaths={bind_root} {writable}")
    };
    let sendmail = sendmail_bind();
    format!(
        "SocketBindAllow=udp\n\
SocketBindDeny=any\n\
User={user}\n\
Group={user}\n\
Slice=xpanel-{uid}.slice\n\
UMask=0027\n\
PrivateTmp=yes\n\
PrivateDevices=yes\n\
ProtectSystem=strict\n\
ProtectHome=tmpfs\n\
{bind_directive}\n\
{sendmail}\
{rw_directive}\n\
ProtectProc=invisible\n\
ProtectKernelTunables=yes\n\
ProtectKernelModules=yes\n\
ProtectKernelLogs=yes\n\
ProtectControlGroups=yes\n\
ProtectClock=yes\n\
ProtectHostname=yes\n\
NoNewPrivileges=yes\n\
RestrictSUIDSGID=yes\n\
RestrictNamespaces=yes\n\
RestrictRealtime=yes\n\
LockPersonality=yes\n\
RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6\n\
SystemCallArchitectures=native\n\
CapabilityBoundingSet=\n\
AmbientCapabilities="
    )
}

fn cert_covers_host(cert: &Certificate, host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    cert.names.iter().any(|n| {
        let pat = n.to_ascii_lowercase();
        if pat == h {
            return true;
        }
        if let Some(suffix) = pat.strip_prefix("*.")
            && let Some((_, rest)) = h.split_once('.')
        {
            return rest == suffix;
        }
        false
    })
}

fn dav_enabled(disabled_features: &[String]) -> bool {
    !disabled_features
        .iter()
        .any(|k| k == "calendars-contacts-config")
}

/// The account's active domains grouped by the certificate that covers them; a domain no
/// certificate covers is not served over TLS.
fn dav_cert_groups<'c>(
    account_id: &str,
    account_domains: &[Domain],
    certs: &'c [Certificate],
) -> Vec<(&'c Certificate, Vec<String>)> {
    let own_certs: Vec<&Certificate> = certs
        .iter()
        .filter(|c| c.account_id.is_none() || c.account_id.as_deref() == Some(account_id))
        .collect();
    let mut cert_groups: Vec<(&Certificate, Vec<String>)> = Vec::new();
    for dom in account_domains {
        if dom.suspended {
            continue;
        }
        let assigned = dom
            .certificate_id
            .as_deref()
            .and_then(|cid| own_certs.iter().copied().find(|c| c.id == cid))
            .filter(|c| cert_covers_host(c, &dom.name));
        let cert = assigned.or_else(|| {
            own_certs
                .iter()
                .copied()
                .find(|c| cert_covers_host(c, &dom.name))
        });
        let Some(cert) = cert else {
            continue;
        };
        if let Some((_, names)) = cert_groups.iter_mut().find(|(c, _)| c.id == cert.id) {
            names.push(dom.name.clone());
        } else {
            cert_groups.push((cert, vec![dom.name.clone()]));
        }
    }
    cert_groups
}

/// The names that serve one account's calendars and contacts on port 2080, as the compiler
/// renders them.
pub(crate) fn account_dav_names(
    snapshot: &crate::ports::StateSnapshot,
    acc: &AccountRecord,
) -> Vec<String> {
    let disabled: &[String] = snapshot
        .plans
        .iter()
        .find(|p| p.id == acc.account.plan_id)
        .and_then(|p| {
            snapshot
                .feature_lists
                .iter()
                .find(|f| f.id == p.feature_list_id)
        })
        .map(|f| f.disabled.as_slice())
        .unwrap_or(&[]);
    let on_panel = parse_api_env_origins().is_ok_and(|(_, _, host)| host.is_some());
    if snapshot.server.is_none() || !on_panel || !dav_enabled(disabled) {
        return Vec::new();
    }
    let domains: Vec<Domain> = snapshot
        .domains
        .iter()
        .filter(|d| d.account_id == acc.account.id)
        .map(to_os_domain)
        .collect();
    let certs = to_os_certificates(&snapshot.certificates);
    dav_cert_groups(&acc.account.id, &domains, &certs)
        .into_iter()
        .flat_map(|(_, names)| names)
        .collect()
}

/// The TLS policy of Web Disk and calendars and contacts (ports 2078 and 2080), and whether it is
/// the `saved` one or the `default`. The listeners keep the default while the saved one is
/// `invalid`, so it never blocks every other change on the host.
pub(crate) fn dav_tls_policy(root: Option<&Path>) -> Result<(PanelTlsPolicy, &'static str)> {
    let rel = xpanel_state::paths::server_file("security-tools/webdisk-tls.json");
    let saved = match root {
        Some(root) => read_json_if_exists::<serde_json::Value>(&root.join(rel))?,
        None => None,
    };
    let state = if saved.is_some() {
        "invalid"
    } else {
        "default"
    };
    Ok(saved
        .and_then(|v| serde_json::from_value(v).ok())
        .and_then(|p| validate_panel_tls_policy(&p).ok())
        .map_or_else(
            || {
                let default = PanelTlsPolicy {
                    ciphers: "ECDHE+AESGCM:ECDHE+CHACHA20".to_string(),
                    ..PanelTlsPolicy::default()
                };
                (default, state)
            },
            |policy| (policy, "saved"),
        ))
}

/// The two directives of every Web Disk and calendar listener.
pub(crate) fn dav_tls_lines(policy: &PanelTlsPolicy) -> String {
    format!(
        "    ssl_protocols {};\n    ssl_ciphers {};\n",
        policy.protocols.join(" "),
        policy.ciphers
    )
}

fn ensure_runtime_script_dir(pre_actions: &mut Vec<HostAction>) {
    if !pre_actions
        .iter()
        .any(|a| matches!(a, HostAction::EnsureDir { path, .. } if path == RUNTIME_SCRIPT_DIR))
    {
        pre_actions.push(HostAction::EnsureDir {
            path: RUNTIME_SCRIPT_DIR.to_string(),
            mode: 0o711,
            owner: "root".to_string(),
            group: "root".to_string(),
        });
    }
}

/// The saved DNS resolvers, which nginx asks for the address of a named proxy target.
fn saved_resolvers(root: &Path) -> Result<Option<Vec<String>>> {
    let rel = xpanel_state::paths::server_file(xpanel_state::paths::RESOLVERS_FILE);
    let saved = read_json_if_exists::<serde_json::Value>(&root.join(rel))?.unwrap_or_default();
    Ok(serde_json::from_value(saved["resolvers"].clone()).unwrap_or_default())
}

/// Where the account asked for the output of its cron jobs and when; `None` sends nothing.
fn saved_cron_mail(root: Option<&Path>, account_id: &str) -> Result<Option<(String, CronMail)>> {
    let rel = xpanel_state::paths::server_file(&format!("cron/mailto/{account_id}.json"));
    let Some(saved) = root
        .map(|r| read_json_if_exists::<serde_json::Value>(&r.join(rel)))
        .transpose()?
        .flatten()
    else {
        return Ok(None);
    };
    let when = match saved["mode"].as_str() {
        Some("failures") => CronMail::Failures,
        Some("always") => CronMail::Always,
        _ => return Ok(None),
    };
    // The address becomes a mail header and a sendmail argument.
    let address = saved["mailto"]
        .as_str()
        .filter(|m| !m.chars().any(|c| c.is_whitespace() || c.is_control()));
    Ok(address.map(|m| (m.to_owned(), when)))
}

#[allow(clippy::too_many_arguments)]
fn compile_account_dav(
    acc: &AccountRecord,
    account_domains: &[Domain],
    account_users: &[&ServiceUserRecord],
    certs: &[Certificate],
    os_prof: &XpanelOsProfile,
    panel_host: Option<&str>,
    disabled_features: &[String],
    tls: &PanelTlsPolicy,
    files: &mut Vec<RenderedConfigFile>,
    pre_actions: &mut Vec<HostAction>,
    post_actions: &mut Vec<HostAction>,
) -> Vec<String> {
    let tls = dav_tls_lines(tls);
    let pages = xpanel_os::pages::nginx_page_server("/opt/xpanel/current/apps/ui/dist");
    let user = &acc.account.username;
    let uid = acc.account.uid;
    let home = &acc.account.home;
    let nginx_group = &os_prof.paths.nginx_user;

    ensure_runtime_script_dir(pre_actions);
    ensure_account_dirs(pre_actions, user, Part::Runtime);
    if !files.iter().any(|f| f.path == DAV_LAUNCHER_PATH) {
        files.push(root_file(DAV_LAUNCHER_PATH, DAV_LAUNCHER_SCRIPT, 0o644));
    }

    if acc.account.status != AccountStatus::Active {
        return Vec::new();
    }

    let caldav_conf_path = account_config::runtime_file(user, "caldav.conf");
    let caldav_store = format!("{home}/.caldav");
    files.push(root_file(
        &caldav_conf_path,
        format!(
            "# Generated by xPanel (calendars and contacts for {user}). Manual edits are overwritten.\n\
[auth]\n\
type = http_x_remote_user\n\
[rights]\n\
type = owner_only\n\
[storage]\n\
filesystem_folder = {caldav_store}\n\
[web]\n\
type = none\n\
[logging]\n\
level = warning\n"
        ),
        0o600,
    ));

    let caldav_svc = format!("xpanel-caldav-{user}.service");
    let caldav_sock = format!("xpanel-caldav-{user}.socket");
    let caldav_iso = account_isolation_lines(user, uid, home, "", false);
    let guard = bind_guard(None).join(" ");
    let (caldav_config, caldav_conf) = unit_config(
        os_prof,
        &format!("caldav-{user}"),
        "caldav.conf",
        &caldav_conf_path,
    );
    let (python, libraries) = os_prof.caldav_python();
    let libraries = libraries
        .map(|folder| format!(" PYTHONPATH={folder}"))
        .unwrap_or_default();
    files.push(root_file(
        format!("/etc/systemd/system/{caldav_svc}"),
        format!(
            "# Generated by xPanel (calendars and contacts for {user}). Manual edits are overwritten.\n\
[Unit]\n\
Description=xPanel calendars and contacts for {user}\n\n\
[Service]\n\
Type=simple\n\
ExecStart={guard} {python} {DAV_LAUNCHER_PATH} {caldav_conf} \"{caldav_store}\" 60\n\
{caldav_config}\n\
Environment=PYTHONUNBUFFERED=1 PYTHONDONTWRITEBYTECODE=1{libraries}\n\
{caldav_iso}\n"
        ),
        0o644,
    ));
    files.push(root_file(
        format!("/etc/systemd/system/{caldav_sock}"),
        format!(
            "# Generated by xPanel (socket of calendars and contacts for {user}). Manual edits are overwritten.\n\
[Unit]\n\
Description=xPanel socket of calendars and contacts for {user}\n\n\
[Socket]\n\
ListenStream={CALDAV_SOCKET_DIR}/{user}.sock\n\
SocketUser=root\n\
SocketGroup={nginx_group}\n\
SocketMode=0660\n\
DirectoryMode=0755\n\
Service={caldav_svc}\n\n\
[Install]\n\
WantedBy=sockets.target\n"
        ),
        0o644,
    ));
    post_actions.push(HostAction::Systemd {
        verb: "enable".to_string(),
        unit: caldav_sock.clone(),
    });
    post_actions.push(HostAction::Systemd {
        verb: "start".to_string(),
        unit: caldav_sock,
    });

    let webdisk_enabled = !disabled_features.iter().any(|k| k == "web-disk");
    let caldav_enabled = dav_enabled(disabled_features);
    let cert_groups = dav_cert_groups(&acc.account.id, account_domains, certs);

    let Some(panel_host) = panel_host else {
        return Vec::new();
    };
    if (!webdisk_enabled && !caldav_enabled) || cert_groups.is_empty() {
        return Vec::new();
    }

    if webdisk_enabled {
        let mut logins: Vec<(String, String, bool)> =
            vec![("main".to_string(), String::new(), false)];
        for u in account_users {
            if u.services.webdisk {
                logins.push((
                    u.id.clone(),
                    u.ftp_dir.clone().unwrap_or_default(),
                    u.webdisk_read_only.unwrap_or(false),
                ));
            }
        }
        for (subject, rel_dir, read_only) in logins {
            let clean_rel = rel_dir.trim_matches('/');
            let instance = xpanel_state::webdisk_instance_id(&subject, clean_rel, read_only);
            let root_dir = if clean_rel.is_empty() {
                home.clone()
            } else {
                format!("{home}/{clean_rel}")
            };
            let rt_dir = format!("xpanel-webdisk-state/{user}-{instance}");
            let state_path = format!("/run/{rt_dir}");
            let conf_path = account_config::runtime_file(user, &format!("webdisk-{instance}.conf"));
            let label = if subject == "main" {
                format!("Web Disk main account {instance} for {user}")
            } else {
                format!("Web Disk user {instance} for {user}")
            };
            let ro_line = if read_only {
                "webdav.is-readonly = \"enable\"\n"
            } else {
                ""
            };
            files.push(root_file(
                &conf_path,
                format!(
                    "# Generated by xPanel ({label}). Manual edits are overwritten.\n\
server.modules = (\"mod_webdav\")\n\
server.systemd-socket-activation = \"enable\"\n\
server.document-root = \"{root_dir}\"\n\
server.upload-dirs = (\"{state_path}\")\n\
server.max-connections = 32\n\
webdav.activate = \"enable\"\n\
webdav.sqlite-db-name = \"{state_path}/webdav.sqlite\"\n{ro_line}"
                ),
                0o600,
            ));

            let front_sock_unit = format!("xpanel-webdisk-{user}-{instance}.socket");
            let proxy_svc = format!("xpanel-webdisk-{user}-{instance}.service");
            let back_sock_unit = format!("xpanel-webdiskd-{user}-{instance}.socket");
            let back_svc = format!("xpanel-webdiskd-{user}-{instance}.service");
            let front_sock_path = format!("{WEBDISK_SOCKET_DIR}/{user}-{instance}.sock");
            let back_sock_path = format!("{WEBDISK_BACKEND_DIR}/{user}-{instance}/dav.sock");

            let (webdisk_config, webdisk_conf) = unit_config(
                os_prof,
                &format!("webdiskd-{user}-{instance}"),
                "webdisk.conf",
                &conf_path,
            );
            // The home, whose parent is root's: systemd would follow a link in place of a folder below it.
            let back_iso = account_isolation_lines(user, uid, home, &state_path, read_only);
            files.push(root_file(
                format!("/etc/systemd/system/{back_svc}"),
                format!(
                    "# Generated by xPanel ({label}). Manual edits are overwritten.\n\
[Unit]\n\
Description=xPanel {label}\n\
StopWhenUnneeded=yes\n\n\
[Service]\n\
Type=simple\n\
ExecStart={guard} /usr/sbin/lighttpd -D -f {webdisk_conf}\n\
{webdisk_config}\n\
RuntimeDirectory={rt_dir}\n\
RuntimeDirectoryMode=0700\n\
{back_iso}\n"
                ),
                0o644,
            ));
            files.push(root_file(
                format!("/etc/systemd/system/{back_sock_unit}"),
                format!(
                    "# Generated by xPanel (backend socket of {label}). Manual edits are overwritten.\n\
[Unit]\n\
Description=xPanel backend socket of {label}\n\n\
[Socket]\n\
ListenStream={back_sock_path}\n\
SocketUser={user}\n\
SocketGroup={user}\n\
SocketMode=0600\n\
DirectoryMode=0755\n\
Service={back_svc}\n\n\
[Install]\n\
WantedBy=sockets.target\n"
                ),
                0o644,
            ));

            let proxy_iso = account_isolation_lines(user, uid, home, "", false);
            files.push(root_file(
                format!("/etc/systemd/system/{proxy_svc}"),
                format!(
                    "# Generated by xPanel (front proxy of {label}). Manual edits are overwritten.\n\
[Unit]\n\
Description=xPanel front proxy of {label}\n\
Requires={front_sock_unit} {back_svc}\n\
After={front_sock_unit} {back_sock_unit} {back_svc}\n\n\
[Service]\n\
ExecStart={guard} {} {back_sock_path}\n\
{proxy_iso}\n",
                    crate::account_runtime::socket_proxyd(os_prof)
                ),
                0o644,
            ));
            files.push(root_file(
                format!("/etc/systemd/system/{front_sock_unit}"),
                format!(
                    "# Generated by xPanel (front socket of {label}). Manual edits are overwritten.\n\
[Unit]\n\
Description=xPanel front socket of {label}\n\n\
[Socket]\n\
ListenStream={front_sock_path}\n\
SocketUser=root\n\
SocketGroup={nginx_group}\n\
SocketMode=0660\n\
DirectoryMode=0755\n\
Service={proxy_svc}\n\n\
[Install]\n\
WantedBy=sockets.target\n"
                ),
                0o644,
            ));

            post_actions.push(HostAction::Systemd {
                verb: "enable".to_string(),
                unit: back_sock_unit.clone(),
            });
            post_actions.push(HostAction::Systemd {
                verb: "start".to_string(),
                unit: back_sock_unit,
            });
            post_actions.push(HostAction::Systemd {
                verb: "enable".to_string(),
                unit: front_sock_unit.clone(),
            });
            post_actions.push(HostAction::Systemd {
                verb: "start".to_string(),
                unit: front_sock_unit,
            });
        }
    }

    let mut cal_names = Vec::new();
    let mut blocks = Vec::new();
    for (cert, names) in &cert_groups {
        if caldav_enabled {
            cal_names.extend(names.iter().cloned());
        }
        let cert_path = format!("/etc/xpanel/ssl/{}/fullchain.pem", cert.id);
        let key_path = format!("/etc/xpanel/ssl/{}/privkey.pem", cert.id);
        let name_line = names.join(" ");
        if webdisk_enabled {
            blocks.push(format!(
                "server {{\n\
    listen 2078 ssl;\n\
    listen [::]:2078 ssl;\n\
    server_name {name_line};\n\
    ssl_certificate {cert_path};\n\
    ssl_certificate_key {key_path};\n\
{tls}\
    access_log {DAV_ACCESS_LOG} xpanel_panel;\n\
    client_max_body_size 0;\n\
{pages}    location = /.xpanel-dav-auth {{\n\
        internal;\n\
        proxy_pass http://127.0.0.1:12083/api/dav/authorize;\n\
        include {MANAGEMENT_INGRESS_INCLUDE};\n\
        proxy_pass_request_body off;\n\
        proxy_set_header Content-Length \"\";\n\
        proxy_set_header Content-Type \"\";\n\
        proxy_set_header Host {panel_host};\n\
        proxy_set_header X-Forwarded-Proto https;\n\
        proxy_set_header X-Real-IP $remote_addr;\n\
        proxy_set_header X-Forwarded-For \"\";\n\
        proxy_set_header Forwarded \"\";\n\
        proxy_set_header Cookie \"\";\n\
        proxy_set_header Authorization $http_authorization;\n\
        proxy_set_header X-Xpanel-Dav-Service webdisk;\n\
        proxy_set_header X-Xpanel-Dav-Account {user};\n\
    }}\n\
    location / {{\n\
        auth_request /.xpanel-dav-auth;\n\
        auth_request_set $xpanel_webdisk_instance $upstream_http_x_xpanel_dav_instance;\n\
        proxy_pass http://unix:{WEBDISK_SOCKET_DIR}/{user}-$xpanel_webdisk_target.sock:;\n\
        proxy_request_buffering off;\n\
        proxy_buffering off;\n\
        proxy_set_header X-Remote-User \"\";\n\
        proxy_set_header Destination $xpanel_webdisk_destination;\n\
        proxy_http_version 1.1;\n\
        proxy_set_header Connection \"\";\n\
        proxy_set_header Host $http_host;\n\
        proxy_set_header X-Real-IP $remote_addr;\n\
        proxy_set_header X-Forwarded-For \"\";\n\
        proxy_set_header Authorization \"\";\n\
        proxy_set_header Proxy \"\";\n\
        proxy_read_timeout 300s;\n\
        proxy_send_timeout 300s;\n\
    }}\n\
}}"
            ));
        }
        if caldav_enabled {
            blocks.push(format!(
                "server {{\n\
    listen 2080 ssl;\n\
    listen [::]:2080 ssl;\n\
    server_name {name_line};\n\
    ssl_certificate {cert_path};\n\
    ssl_certificate_key {key_path};\n\
{tls}\
    access_log {DAV_ACCESS_LOG} xpanel_panel;\n\
    client_max_body_size 64m;\n\
{pages}    location = /.xpanel-dav-auth {{\n\
        internal;\n\
        proxy_pass http://127.0.0.1:12083/api/dav/authorize;\n\
        include {MANAGEMENT_INGRESS_INCLUDE};\n\
        proxy_pass_request_body off;\n\
        proxy_set_header Content-Length \"\";\n\
        proxy_set_header Content-Type \"\";\n\
        proxy_set_header Host {panel_host};\n\
        proxy_set_header X-Forwarded-Proto https;\n\
        proxy_set_header X-Real-IP $remote_addr;\n\
        proxy_set_header X-Forwarded-For \"\";\n\
        proxy_set_header Forwarded \"\";\n\
        proxy_set_header Cookie \"\";\n\
        proxy_set_header Authorization $http_authorization;\n\
        proxy_set_header X-Xpanel-Dav-Service caldav;\n\
        proxy_set_header X-Xpanel-Dav-Account {user};\n\
    }}\n\
    location = /.well-known/caldav {{ return 301 /; }}\n\
    location = /.well-known/carddav {{ return 301 /; }}\n\
    location ^~ /.xpanel/ {{ return 404; }}\n\
    location / {{\n\
        auth_request /.xpanel-dav-auth;\n\
        auth_request_set $xpanel_dav_user $upstream_http_x_xpanel_dav_user;\n\
        proxy_pass http://unix:{CALDAV_SOCKET_DIR}/{user}.sock:;\n\
        proxy_set_header X-Remote-User $xpanel_dav_user;\n\
        proxy_http_version 1.1;\n\
        proxy_set_header Connection \"\";\n\
        proxy_set_header Host $http_host;\n\
        proxy_set_header X-Real-IP $remote_addr;\n\
        proxy_set_header X-Forwarded-For \"\";\n\
        proxy_set_header Authorization \"\";\n\
        proxy_set_header Proxy \"\";\n\
        proxy_read_timeout 300s;\n\
        proxy_send_timeout 300s;\n\
    }}\n\
}}"
            ));
        }
    }

    if !blocks.is_empty() {
        ensure_account_dirs(pre_actions, user, Part::Nginx);
        files.push(root_file(
            account_config::nginx_dav(user),
            format!(
                "# Managed by xPanel: Web Disk and calendars and contacts of account {user}\n\n{}\n",
                blocks.join("\n\n")
            ),
            0o644,
        ));
    }

    let dav_default_path = format!("{}/xpanel-dav.conf", os_prof.paths.nginx_vhost_dir);
    if !files.iter().any(|f| f.path == dav_default_path) {
        files.push(root_file(
            dav_default_path,
            format!(
                "# Managed by xPanel: default servers of Web Disk and calendars and contacts\n\
map $xpanel_webdisk_instance $xpanel_webdisk_target {{\n\
    \"~^[0-9a-f]{{12}}$\" $xpanel_webdisk_instance;\n\
    default unavailable;\n\
}}\n\
# The Web Disk service takes the target of MOVE and COPY as a path. Another host's stays whole and is refused.\n\
map \"$http_host|$http_destination\" $xpanel_webdisk_destination {{\n\
    \"~*^(?<xpanel_dav_host>[^|]+)\\|https?://\\k<xpanel_dav_host>(?<xpanel_dav_path>/.*)$\" $xpanel_dav_path;\n\
    default $http_destination;\n\
}}\n\n\
server {{\n\
    listen 2078 ssl default_server;\n\
    listen [::]:2078 ssl default_server;\n\
    listen 2080 ssl default_server;\n\
    listen [::]:2080 ssl default_server;\n\
    server_name _;\n\
    ssl_certificate /etc/xpanel/ssl/default/fullchain.pem;\n\
    ssl_certificate_key /etc/xpanel/ssl/default/privkey.pem;\n\
{tls}\
    access_log off;\n\
    set $xpanel_webdisk_instance \"\";\n\
    set $xpanel_dav_user \"\";\n\
{pages}    location / {{ return 421; }}\n\
}}\n"
            ),
            0o644,
        ));
    }

    cal_names.sort();
    cal_names.dedup();
    cal_names
}

/// Whether `compiled` was made from `script` as it is on disk now, by the installed compiler.
fn compiled_since(script: &RenderedConfigFile, compiled: &str) -> bool {
    use std::os::unix::fs::MetadataExt;
    let meta = |path: &str| std::fs::metadata(path).ok();
    let made = meta(compiled).map(|m| (m.mtime(), m.mtime_nsec()));
    let sources = [
        meta(&script.path).map(|m| (m.mtime(), m.mtime_nsec())),
        meta("/usr/bin/sievec").map(|m| (m.ctime(), m.ctime_nsec())),
    ];
    made.is_some()
        && sources
            .iter()
            .all(|source| source.is_some() && *source <= made)
        && std::fs::read_to_string(&script.path).is_ok_and(|text| text == script.content)
}

/// The `sieve_before` scripts of the routing plan in the root-owned policy tree, readable by the
/// owning account only (LMTP delivers as the account), each compiled before Dovecot reloads:
/// mailbox spam policies, and the posting check of each gated list with its rule file, which
/// needs Sieve `execute`.
fn push_before_scripts(
    plan: &xpanel_os::mail_routing::RoutingPlan,
    active_accounts: &BTreeMap<&str, &AccountRecord>,
    files: &mut Vec<RenderedConfigFile>,
    pre_actions: &mut Vec<HostAction>,
    post_actions: &mut Vec<HostAction>,
) {
    use crate::mail_ops::{MAILX_SIEVE_DIR, list_gate_rules_path, list_gate_store_path};
    let mut domain_groups: BTreeMap<String, String> = BTreeMap::new();
    let mut emit =
        |acc: &AccountRecord, address: &str, script: String, extra: Option<(String, String)>| {
            let Some((local, domain)) = address.split_once('@') else {
                return;
            };
            let group = acc.account.username.clone();
            domain_groups.insert(domain.to_owned(), group.clone());
            let script_path = format!("{MAILX_SIEVE_DIR}/{domain}/{local}.sieve");
            let svbin_path = format!("{MAILX_SIEVE_DIR}/{domain}/{local}.svbin");
            let mut sievec = vec!["/usr/bin/sievec".to_string()];
            if extra.is_some() {
                sievec.extend(
                    ["-P", "sieve_extprograms", "-x", "+vnd.dovecot.execute"].map(String::from),
                );
            }
            sievec.push(script_path.clone());
            for (path, content) in extra.into_iter().chain([(script_path, script)]) {
                files.push(RenderedConfigFile {
                    path,
                    content,
                    mode: 0o640,
                    owner: "root".to_string(),
                    group: group.clone(),
                });
            }
            // Every mailbox may have a script: one that did not change keeps its compiled form.
            if compiled_since(&files[files.len() - 1], &svbin_path) {
                return;
            }
            for argv in [
                sievec,
                vec![
                    "/usr/bin/chown".to_string(),
                    format!("root:{group}"),
                    svbin_path.clone(),
                ],
                vec!["/usr/bin/chmod".to_string(), "0640".to_string(), svbin_path],
            ] {
                post_actions.push(HostAction::Exec {
                    argv,
                    run_as_user: None,
                });
            }
        };
    for policy in &plan.policy_scripts {
        if let Some(acc) = active_accounts.get(policy.account_id.as_str()) {
            emit(acc, &policy.address, policy.script.clone(), None);
        }
    }
    for gate in &plan.list_gates {
        let (Some(acc), Some(rules_path)) = (
            active_accounts.get(gate.account_id.as_str()),
            list_gate_rules_path(&gate.target),
        ) else {
            continue;
        };
        let store = list_gate_store_path(&acc.account.home, &gate.domain, &gate.local);
        // a program that fails or times out answers false: the implicit keep holds the post
        let script = format!(
            "# managed by xPanel: posting check of a mailing list\n\
             require [\"vnd.dovecot.execute\"];\n\
             if execute :pipe \"xpanel-list-gate\" [\"filter\", {}] {{\n\
             \x20 discard;\n\
             \x20 stop;\n\
             }}\n",
            xpanel_os::mail_sieve::sieve_quote(&rules_path)
        );
        let rules = gate.rules(&store).to_string();
        emit(acc, &gate.target, script, Some((rules_path, rules)));
    }
    if !domain_groups.is_empty() {
        pre_actions.push(HostAction::EnsureDir {
            path: MAILX_SIEVE_DIR.to_string(),
            mode: 0o755,
            owner: "root".to_string(),
            group: "root".to_string(),
        });
    }
    for (domain, group) in domain_groups {
        pre_actions.push(HostAction::EnsureDir {
            path: format!("{MAILX_SIEVE_DIR}/{domain}"),
            mode: 0o750,
            owner: "root".to_string(),
            group,
        });
    }
}

/// Every account but those being deleted, by id.
fn accounts_that_stay(snapshot: &StateSnapshot) -> BTreeMap<&str, &AccountRecord> {
    snapshot
        .accounts
        .iter()
        .filter(|a| a.account.status != AccountStatus::Terminating)
        .map(|a| (a.account.id.as_str(), a))
        .collect()
}

/// Every domain with mailboxes, its account and the mailboxes.
pub(crate) fn domains_with_mail(
    snapshot: &StateSnapshot,
) -> BTreeMap<String, (&AccountRecord, Vec<&ServiceUserRecord>)> {
    let active_accounts = accounts_that_stay(snapshot);
    let mut domains_with_mail = BTreeMap::new();
    for dom in &snapshot.domains {
        let Some(&acc) = active_accounts.get(dom.account_id.as_str()) else {
            continue;
        };
        let mut mailboxes: Vec<&ServiceUserRecord> = snapshot
            .service_users
            .iter()
            .filter(|u| {
                u.account_id == acc.account.id
                    && u.services.email
                    && u.login
                        .split_once('@')
                        .is_some_and(|(_, d)| d.eq_ignore_ascii_case(&dom.name))
            })
            .collect();
        mailboxes.sort_by(|a, b| a.login.cmp(&b.login));
        if !mailboxes.is_empty() {
            domains_with_mail.insert(dom.name.to_ascii_lowercase(), (acc, mailboxes));
        }
    }
    domains_with_mail
}

/// Whether a site has documents of its own at the paths where mail programs look for settings,
/// such as those of another mail service.
fn has_mail_documents(site: &Domain) -> bool {
    [
        ".well-known/autoconfig",
        "autodiscover",
        "Autodiscover",
        "AutoDiscover",
    ]
    .iter()
    .any(|folder| Path::new(&site.doc_root).join(folder).exists())
}

/// What other mailboxes of the account share with `guest`: the fields of its user record, and the
/// file of its rights, which its mail process reads as the account.
fn shares_of(
    os: &XpanelOsProfile,
    acc: &AccountRecord,
    guest: &str,
    domains: &BTreeMap<String, (&AccountRecord, Vec<&ServiceUserRecord>)>,
) -> Option<(String, RenderedConfigFile)> {
    let owners = domains
        .values()
        .filter(|(holder, _)| holder.account.id == acc.account.id)
        .flat_map(|(_, mailboxes)| mailboxes)
        .map(|mb| (mb.login.as_str(), &mb.mail_access));
    let seen = xpanel_state::mail_access::shared_with(guest, owners);
    if seen.is_empty() {
        return None;
    }
    let path = format!("{}/{}/{guest}", os.paths.dovecot_dir, mail::SHARE_RULES);
    let shares: Vec<mail::DovecotShare<'_>> = seen
        .iter()
        .filter_map(|s| {
            let (local, domain) = s.owner.split_once('@')?;
            Some(mail::DovecotShare {
                maildir: format!("~/mail/{domain}/{local}"),
                name: &s.name,
            })
        })
        .collect();
    let rules: String = seen
        .iter()
        .flat_map(|s| s.shares.iter().map(|share| (&s.name, share)))
        .map(|(name, share)| {
            mail::dovecot_share_rules(name, share.folder.as_deref(), share.rights.letters())
        })
        .collect();
    Some((
        mail::dovecot_share_fields(os, &shares, &path),
        RenderedConfigFile {
            path,
            content: format!("# managed by xPanel: what others share with {guest}\n{rules}"),
            mode: 0o640,
            owner: "root".to_string(),
            group: acc.account.username.clone(),
        },
    ))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn compile_mail_stack(
    snapshot: &StateSnapshot,
    state_root: Option<&Path>,
    settings: Option<&ServerSettings>,
    os_prof: &XpanelOsProfile,
    boxtrapper_execute: bool,
    list_gate_ready: bool,
    can_sign: bool,
    files: &mut Vec<RenderedConfigFile>,
    pre_actions: &mut Vec<HostAction>,
    post_actions: &mut Vec<HostAction>,
    tests: &mut Vec<ConfigTestSpec>,
    remote_smtp: &[String],
) -> Result<()> {
    let active_accounts = accounts_that_stay(snapshot);
    let domains_with_mail = domains_with_mail(snapshot);

    // Forwarders, domain forwarders and default addresses, checked against who owns what.
    let mut ctx = xpanel_os::mail_routing::RoutingContext::default();
    for dom in &snapshot.domains {
        if active_accounts.contains_key(dom.account_id.as_str()) {
            ctx.domain_owner
                .insert(dom.name.to_ascii_lowercase(), dom.account_id.clone());
        }
    }
    for (acc, mailboxes) in domains_with_mail.values() {
        for mb in mailboxes {
            let login = mb.login.to_ascii_lowercase();
            if let Some(mode) = state_root.and_then(|root| {
                crate::mail_ops::plus_folders_of(root, &acc.account.id, &mb.id, &login)
            }) {
                ctx.plus_folders.insert(login.clone(), mode);
            }
            ctx.mailbox_id.insert(login.clone(), mb.id.clone());
            ctx.mailbox_owner.insert(login, acc.account.id.clone());
        }
    }
    let records = |key: &str| -> Vec<serde_json::Value> {
        snapshot
            .mail_routing
            .as_ref()
            .and_then(|r| r.get(key))
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let (forwarders, domain_forwarders, default_addresses, filters, vacations, autoresponders) = (
        records("forwarders"),
        records("domainForwarders"),
        records("defaultAddresses"),
        records("filters"),
        records("vacations"),
        records("autoresponders"),
    );
    let mailing_lists = records("mailingLists");
    let spam_policies = records("spamPolicies");
    let mut policy = match state_root {
        Some(root) => crate::mail_policy::read_saved(root, snapshot)?,
        None => Default::default(),
    };
    let delivery = policy.sections.get("delivery");
    let asks_policies = delivery.is_some_and(|d| d["mtaSts"] == true);
    let engine = crate::mail_policy::spam_engine();
    ctx.spam_defaults = crate::mail_policy::spam_defaults(&policy, engine.as_ref());
    let mut plan = xpanel_os::mail_routing::plan_mail_routing(
        &ctx,
        &xpanel_os::mail_routing::RoutingRecords {
            forwarders: &forwarders,
            domain_forwarders: &domain_forwarders,
            default_addresses: &default_addresses,
            filters: &filters,
            vacations: &vacations,
            autoresponders: &autoresponders,
            mailing_lists: &mailing_lists,
            spam_policies: &spam_policies,
        },
    );
    if !list_gate_ready {
        plan.drop_list_gates();
    }
    let sieve_execute = boxtrapper_execute || !plan.list_gates.is_empty();
    for issue in &plan.issues {
        tracing::warn!(kind = issue.kind, id = %issue.id, reason = %issue.reason, "mail routing record left out");
    }
    let mut hosted: BTreeSet<String> = domains_with_mail.keys().cloned().collect();
    hosted.extend(plan.domains.keys().cloned());
    crate::mail_policy::resolve_country(
        &mut policy,
        Path::new(xpanel_os::geoip::GEOIP_DATABASE),
        Path::new(xpanel_os::geoip::GEOIP_SOURCE_FILE),
    )?;
    crate::mail_policy::admit_archives(&mut policy, snapshot);
    // A site sends mail without a mailbox on the server, and the DNS zone of its domain says that
    // the mail is signed.
    let signs = can_sign && !ctx.domain_owner.is_empty();
    if hosted.is_empty() && snapshot.mail_ip_config.is_none() && policy.is_empty() && !signs {
        let unit = os_prof.service_unit(xpanel_os::types::ServiceRole::Postfix);
        if let Some(verb) = push_postfix_managed_blocks(os_prof, None, files)?
            && !unit.is_empty()
        {
            post_actions.push(HostAction::Systemd {
                verb: verb.to_string(),
                unit: unit.to_string(),
            });
        }
        return Ok(());
    }

    let dovecot_dir = &os_prof.paths.dovecot_dir;
    let postfix_dir = &os_prof.paths.postfix_dir;
    pre_actions.push(HostAction::EnsureDir {
        path: format!("{dovecot_dir}/xpanel"),
        mode: 0o755,
        owner: "root".to_string(),
        group: "root".to_string(),
    });
    pre_actions.push(HostAction::EnsureDir {
        path: format!("{dovecot_dir}/xpanel/domains"),
        mode: 0o750,
        owner: "root".to_string(),
        group: "dovecot".to_string(),
    });
    pre_actions.push(HostAction::EnsureDir {
        path: format!("{postfix_dir}/xpanel"),
        mode: 0o750,
        owner: "root".to_string(),
        group: "postfix".to_string(),
    });

    for dropin in mail::postfix_order_dropins(os_prof) {
        if let Some((dir, _)) = dropin.path.rsplit_once('/') {
            pre_actions.push(HostAction::EnsureDir {
                path: dir.to_string(),
                mode: 0o755,
                owner: "root".to_string(),
                group: "root".to_string(),
            });
        }
        push_rendered(files, dropin, "root", "root");
    }

    let postmaster = mail::mailbox_postmaster(settings.map(|s| s.hostname.as_str()));
    let hostname = settings
        .map(|s| s.hostname.clone())
        .unwrap_or_else(|| "localhost.localdomain".to_string());
    let certificates = crate::mail_certificate::served(snapshot, &hostname);
    let old_hashes = domains_with_mail
        .values()
        .flat_map(|(_, mailboxes)| mailboxes)
        .filter_map(|mb| mb.password_hash.as_deref())
        .any(xpanel_os::service_password::mail_only);
    let fronts = state_root.map(mail_fronts).transpose()?.unwrap_or_default();
    let mut dovecot_files = vec![
        mail::render_dovecot_auth_conf(os_prof, old_hashes, &fronts)?,
        mail::render_dovecot_mailbox_conf(
            os_prof,
            &postmaster,
            certificates.own.as_ref(),
            &certificates.names,
        )?,
        mail::render_dovecot_special_use_conf(os_prof)?,
        mail::render_dovecot_sieve_conf(os_prof, sieve_execute)?,
        mail::render_dovecot_quota_conf(os_prof)?,
    ];
    if mail::FTS_XAPIAN_PLUGINS
        .iter()
        .any(|plugin| Path::new(plugin).is_file())
    {
        dovecot_files.push(mail::render_dovecot_fts_conf(os_prof)?);
    }
    for f in dovecot_files {
        push_rendered(files, f, "root", "root");
    }

    let mut valiases = vec!["# managed by xPanel: forwarders and default addresses".to_string()];
    let mut transport = vec!["# managed by xPanel: transports".to_string()];
    let mut sender_logins = vec!["# managed by xPanel: sender login ownership".to_string()];
    let mut recipient_access =
        vec!["# managed by xPanel: suspended and deferred recipients".to_string()];
    let mut vdomains = vec!["# managed by xPanel: virtual mailbox domains".to_string()];
    let mut valias_domains = vec!["# managed by xPanel: virtual alias domains".to_string()];
    let mut vmailboxes = vec!["# managed by xPanel: virtual mailboxes".to_string()];
    let mut app_passwords = vec!["# managed by xPanel: device passwords".to_string()];
    let mut shared = false;
    let mut all_aliases: BTreeMap<String, String> = BTreeMap::new();
    let mut all_boxes: BTreeSet<String> = BTreeSet::new();
    let mut discards = false;
    let elsewhere = policy.elsewhere();

    for dom_name in &hosted {
        let owner = ctx
            .domain_owner
            .get(dom_name)
            .and_then(|id| active_accounts.get(id.as_str()));
        let suspended = owner.is_some_and(|a| a.account.status != AccountStatus::Active);
        // A live transfer's source: suspension defers its mail while it is frozen; once cut
        // over, mail is relayed to the destination and logins pass through to it. The copy a standby
        // server keeps is marked the same way with its primary, which has the mailboxes.
        let arriving = match owner {
            Some(a) => account_arriving(state_root, &a.account)?,
            None => false,
        };
        let moved = match owner {
            Some(a) if suspended || arriving => account_moved(state_root, &a.account)?,
            _ => None,
        };
        let moved_to = moved.clone().flatten();
        let waits = moved_to.is_none() && (arriving || moved.is_some());
        let locked = moved_to.is_none() && (arriving || suspended);
        let mut boxes: BTreeSet<String> = BTreeSet::new();
        if let Some((acc, mailboxes)) = domains_with_mail.get(dom_name) {
            let mut passwd_lines = vec![format!("# managed by xPanel: mailboxes of {dom_name}")];
            for mb in mailboxes {
                let addr = mb.login.to_ascii_lowercase();
                let local = mb
                    .local_part
                    .as_deref()
                    .unwrap_or_else(|| addr.split('@').next().unwrap_or(&addr));
                let proxy = moved_to.as_deref().map(mail::dovecot_proxy_fields);
                if !locked {
                    app_passwords.extend(mb.mail_access.app_passwords.iter().map(|p| {
                        mail::dovecot_app_password_line(&addr, &p.digest, proxy.as_deref())
                    }));
                }
                let hash = if locked || mb.mail_access.app_passwords_only {
                    "*LOCKED*".to_string()
                } else {
                    mb.password_hash
                        .clone()
                        .unwrap_or_else(|| "*LOCKED*".to_string())
                };
                let userdb = mail::dovecot_userdb_fields(
                    os_prof,
                    &format!("~/mail/{dom_name}/{local}"),
                    match mb.mail_quota_mb {
                        Some(Limit::Bounded(mb_val)) => Some(mb_val),
                        _ => None,
                    },
                );
                let nologin = match proxy {
                    Some(fields) => fields,
                    None if locked => " nopassword nologin".to_string(),
                    None => String::new(),
                };
                let shares = (!locked && moved_to.is_none())
                    .then(|| shares_of(os_prof, acc, &addr, &domains_with_mail))
                    .flatten();
                let shares = shares.map_or_else(String::new, |(fields, rules)| {
                    shared = true;
                    files.push(rules);
                    format!(" {fields}")
                });
                passwd_lines.push(format!(
                    "{addr}:{hash}:{}:{}::{home}::{userdb}{shares}{nologin}",
                    acc.account.uid,
                    acc.account.gid,
                    home = acc.account.home,
                ));
                vmailboxes.push(format!("{addr}\tOK"));
                boxes.insert(addr);
            }
            files.push(RenderedConfigFile {
                path: format!("{dovecot_dir}/xpanel/domains/{dom_name}.passwd"),
                content: format!("{}\n", passwd_lines.join("\n")),
                mode: 0o640,
                owner: "root".to_string(),
                group: "dovecot".to_string(),
            });
        }
        let maps = xpanel_os::mail_routing::domain_maps(
            dom_name,
            &boxes,
            locked,
            plan.domains.get(dom_name),
        );
        for (k, v) in &maps.senders {
            let also = domains_with_mail.get(dom_name).into_iter();
            let also = also
                .flat_map(|(_, boxes)| boxes)
                .filter(|mb| mb.login == *k);
            // A share may outlive its guest, and the address may belong to somebody else by now.
            let account = domains_with_mail.get(dom_name).map(|(a, _)| &a.account.id);
            let is_own = |guest: &str| ctx.mailbox_owner.get(guest) == account;
            let guests: Vec<&str> = also
                .flat_map(|mb| &mb.mail_access.shares)
                .filter(|s| s.send_as && is_own(&s.with))
                .filter(|s| !v.split(',').any(|owner| owner == s.with))
                .map(|s| s.with.as_str())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            let owners = std::iter::once(v.as_str()).chain(guests);
            sender_logins.push(format!("{k}\t{}", owners.collect::<Vec<_>>().join(",")));
        }
        // Mail of a domain routed elsewhere goes to its MX: this server delivers none of it, and
        // the domain's mailboxes only sign in and send.
        if !elsewhere.contains(dom_name.as_str()) {
            // Postfix VIRTUAL_README: a forwarding-only domain is in the alias class, never both.
            if boxes.is_empty() {
                valias_domains.push(format!("{dom_name}\tOK"));
            } else {
                vdomains.push(format!("{dom_name}\tOK"));
            }
            if let Some(ip) = &moved_to {
                transport.push(mail::moved_domain_transport(dom_name, ip));
            }
            if waits {
                transport.push(mail::waiting_domain_transport(dom_name));
            }
            discards |= maps.discards;
            for (k, v) in &maps.aliases {
                valiases.push(format!("{k}\t{v}"));
            }
            for (k, v) in &maps.access {
                recipient_access.push(format!("{k}\t{v}"));
            }
        }
        all_aliases.extend(maps.aliases);
        all_boxes.extend(boxes);
    }
    // hidden users of an account, one passwd file per account: autoresponders reply and keep
    // nothing; list gates check posts and keep only those they could not decide
    // hidden user domain to its account and (local part, quota in MiB)
    type HiddenUsers<'a> = BTreeMap<String, (&'a AccountRecord, Vec<(String, u64)>)>;
    let mut hidden: HiddenUsers = BTreeMap::new();
    let mut footers: BTreeMap<String, String> = BTreeMap::new();
    for (domain, settled) in crate::mail_domains::settled(state_root, snapshot) {
        if let Some(footer) = settled.set.footer.as_ref().filter(|f| f.enabled) {
            footers.insert(domain.clone(), footer.text.clone());
        }
        let here = domains_with_mail.get(&domain);
        let Some((acc, _)) = here.filter(|_| settled.set.reports) else {
            continue;
        };
        let address = xpanel_os::mail_domains::report_address(&domain);
        if elsewhere.contains(domain.as_str())
            || all_boxes.contains(&address)
            || all_aliases.contains_key(&address)
        {
            continue;
        }
        let target = xpanel_os::mail_domains::report_box(&settled.account_id);
        valiases.push(format!("{address}\t{target}"));
        if let Some((local, box_domain)) = target.split_once('@') {
            let user = (local.to_owned(), xpanel_os::mail_domains::REPORTS_QUOTA_MB);
            hidden.insert(box_domain.to_owned(), (*acc, vec![user]));
        }
    }
    let gate_users = plan.list_gates.iter().map(|g| {
        (
            g.account_id.as_str(),
            g.target.as_str(),
            xpanel_os::mail_routing::LIST_GATE_QUOTA_MB,
        )
    });
    for (account_id, target, quota_mb) in plan
        .autoreplies
        .iter()
        .map(|r| (r.account_id.as_str(), r.target.as_str(), 1))
        .chain(gate_users)
    {
        let Some(acc) = active_accounts.get(account_id) else {
            continue;
        };
        let Some((local, domain)) = target.split_once('@') else {
            continue;
        };
        hidden
            .entry(domain.to_owned())
            .or_insert_with(|| (acc, Vec::new()))
            .1
            .push((local.to_owned(), quota_mb));
    }
    for (domain, (acc, locals)) in &hidden {
        let mut passwd_lines = vec![format!(
            "# managed by xPanel: hidden mail users of {}",
            acc.account.username
        )];
        for (local, quota_mb) in locals {
            passwd_lines.push(format!(
                "{local}@{domain}:*LOCKED*:{}:{}::{}::{} nologin",
                acc.account.uid,
                acc.account.gid,
                acc.account.home,
                mail::dovecot_userdb_fields(
                    os_prof,
                    &format!("~/mail/{domain}/{local}"),
                    Some(*quota_mb)
                ),
            ));
            vmailboxes.push(format!("{local}@{domain}\tOK"));
        }
        files.push(RenderedConfigFile {
            path: format!("{dovecot_dir}/xpanel/domains/{domain}.passwd"),
            content: format!("{}\n", passwd_lines.join("\n")),
            mode: 0o640,
            owner: "root".to_string(),
            group: "dovecot".to_string(),
        });
        vdomains.push(format!("{domain}\tOK"));
        recipient_access.push(format!(
            "{domain}\t{}",
            xpanel_os::mail_routing::UNKNOWN_RECIPIENT_REPLY
        ));
    }

    files.push(RenderedConfigFile {
        path: format!("{dovecot_dir}/{}", mail::APP_PASSWORDS),
        content: format!("{}\n", app_passwords.join("\n")),
        mode: 0o640,
        owner: "root".to_string(),
        group: "dovecot".to_string(),
    });
    if shared {
        pre_actions.push(HostAction::EnsureDir {
            path: format!("{dovecot_dir}/{}", mail::SHARE_RULES),
            mode: 0o711,
            owner: "root".to_string(),
            group: "root".to_string(),
        });
        push_rendered(
            files,
            mail::render_dovecot_shares_conf(os_prof)?,
            "root",
            "root",
        );
    }

    push_before_scripts(&plan, &active_accounts, files, pre_actions, post_actions);

    // one active Sieve script per mailbox: filters, then its autoresponder
    for script in &plan.scripts {
        let Some(acc) = active_accounts.get(script.account_id.as_str()) else {
            continue;
        };
        let Some((local, domain)) = script.address.split_once('@') else {
            continue;
        };
        let user = &acc.account.username;
        let mail_root = format!("{}/mail", acc.account.home);
        for path in [
            mail_root.clone(),
            format!("{mail_root}/{domain}"),
            format!("{mail_root}/{domain}/{local}"),
        ] {
            let ensure = HostAction::EnsureDir {
                path,
                mode: 0o700,
                owner: user.clone(),
                group: user.clone(),
            };
            if !pre_actions.contains(&ensure) {
                pre_actions.push(ensure);
            }
        }
        files.push(RenderedConfigFile {
            path: format!("{mail_root}/{domain}/{local}/.dovecot.sieve"),
            content: script.script.clone(),
            mode: 0o600,
            owner: user.clone(),
            group: user.clone(),
        });
        files.push(root_file(
            format!("{}/{}.sieve", mail::SIEVE_CHECK_DIR, script.address),
            script.script.clone(),
            0o600,
        ));
    }
    if !plan.scripts.is_empty() {
        pre_actions.push(HostAction::EnsureDir {
            path: mail::SIEVE_CHECK_DIR.to_string(),
            mode: 0o700,
            owner: "root".to_string(),
            group: "root".to_string(),
        });
        let t = mail::sieve_config_test();
        tests.push(ConfigTestSpec {
            name: t.name,
            argv: t.argv,
            inputs: Vec::new(),
        });
    }

    if discards {
        transport.push(format!(
            "{}\tdiscard:default-address",
            xpanel_os::mail_routing::DISCARD_DOMAIN
        ));
    }
    if let Some(at) = xpanel_os::mail_routing::forward_loop(&all_aliases, &all_boxes) {
        // Postfix bounces such mail after its hop limit; the API refuses records that loop.
        tracing::warn!(address = %at, "mail forwarders contain a forwarding loop");
    }

    let outbound = match &snapshot.mail_ip_config {
        Some(cfg) => Some(mail::render_postfix_outbound_transports(
            os_prof,
            &outbound_routes(snapshot, cfg, &hostname),
        )?),
        None => None,
    };
    if let Some(o) = &outbound {
        push_rendered(files, o.sender_map.clone(), "root", "root");
        push_rendered(files, o.master.clone(), "root", "root");
    }
    let policy_maps = format!("{postfix_dir}/xpanel/mailx");
    let mut rendered_policy = xpanel_os::mail_policy::render(
        &policy,
        &policy_maps,
        Some(os_prof),
        engine.as_ref(),
        &backup_recipients(snapshot, &all_aliases),
    );
    // Once written it stays, switched off without a server in front: the reload that follows ends the
    // trust in the last one.
    let file = xpanel_os::mail_policy::passed_on_mail(&fronts);
    if engine == Some(xpanel_os::mail_policy::SpamEngine::Rspamd)
        && (!fronts.is_empty() || Path::new(&file.file.path).exists())
    {
        rendered_policy.files.push(file);
        rendered_policy.engine_files = true;
    }
    if ctx.spam_defaults.is_some() {
        let store = crate::account_runtime::CacheService::Redis
            .binaries()
            .iter()
            .copied()
            .find(|program| Path::new(program).is_file());
        push_spam_store(
            store,
            |path| std::fs::read_to_string(path).ok(),
            &mut rendered_policy,
            files,
            post_actions,
        );
    }
    push_mail_policy(
        &rendered_policy,
        &policy_maps,
        engine.as_ref(),
        files,
        pre_actions,
        post_actions,
        tests,
    );
    // a chosen certificate is used once its pair is on disk; the API admits only unexpired ones
    let policy_tls = |id: &Option<String>| {
        id.as_deref()
            .filter(|id| crate::autossl::pair_on_disk(id))
            .and_then(|id| xpanel_os::web::cert_paths(id).ok())
            .map(|(cert_file, key_file)| mail::MailTls {
                cert_file,
                key_file,
            })
    };
    let options = mail::PostfixMailOptions {
        hostname,
        tls: certificates.own,
        names: certificates.names,
        outbound,
        limit_exceptions: remote_smtp.to_vec(),
        policy: rendered_policy
            .settings
            .iter()
            .map(|(_, k, v)| (k.clone(), v.clone()))
            .collect(),
        policy_master: rendered_policy.master.clone(),
        footers: !footers.is_empty(),
        spam_milter: (engine == Some(xpanel_os::mail_policy::SpamEngine::Rspamd))
            .then(|| xpanel_os::mail_policy::RSPAMD_MILTER.to_string()),
        smtp_tls: policy_tls(&rendered_policy.smtp_certificate),
        submission_tls: policy_tls(&rendered_policy.submission_certificate),
    };
    let postfix_verb = push_postfix_managed_blocks(
        os_prof,
        Some((
            mail::local_delivery_main_block(os_prof, &options)?,
            mail::local_submission_master_block(os_prof, &options)?,
        )),
        files,
    )?
    .unwrap_or("reload-or-restart");

    if !options.names.is_empty() {
        let names = mail::render_postfix_tls_names(os_prof, &options.names)?;
        push_rendered(files, names, "root", "root");
    }

    let postfix_files = [
        ("virtual_domains", format!("{}\n", vdomains.join("\n"))),
        (
            "virtual_alias_domains",
            format!("{}\n", valias_domains.join("\n")),
        ),
        ("virtual_mailboxes", format!("{}\n", vmailboxes.join("\n"))),
        ("virtual_aliases", format!("{}\n", valiases.join("\n"))),
        ("transport", format!("{}\n", transport.join("\n"))),
        ("sender_logins", format!("{}\n", sender_logins.join("\n"))),
        (
            "recipient_access",
            format!("{}\n", recipient_access.join("\n")),
        ),
    ];
    for (name, content) in postfix_files {
        files.push(RenderedConfigFile {
            path: format!("{postfix_dir}/xpanel/{name}"),
            content,
            mode: 0o640,
            owner: "root".to_string(),
            group: "postfix".to_string(),
        });
    }

    if !footers.is_empty() {
        files.push(RenderedConfigFile {
            path: xpanel_os::mail::FOOTERS.to_owned(),
            content: serde_json::json!(footers).to_string(),
            mode: 0o640,
            owner: "root".to_string(),
            group: "postfix".to_string(),
        });
    }
    let services = [
        (!footers.is_empty()).then_some(FOOTER_SERVICE),
        asks_policies.then_some(MAIL_TLS_SERVICE),
    ];
    for service in services.iter().flatten() {
        files.extend(postfix_service_units(service));
        // The socket stands before Postfix is told of it.
        post_actions.push(HostAction::SystemdDaemonReload);
        for verb in ["enable", "start"] {
            post_actions.push(HostAction::Systemd {
                verb: verb.to_string(),
                unit: format!("{}.socket", service.unit),
            });
        }
    }

    for (role, verb) in [
        (xpanel_os::types::ServiceRole::Dovecot, "reload-or-restart"),
        (xpanel_os::types::ServiceRole::Postfix, postfix_verb),
    ] {
        let unit = os_prof.service_unit(role);
        if !unit.is_empty() {
            post_actions.push(HostAction::Systemd {
                verb: "enable".to_string(),
                unit: unit.to_string(),
            });
            post_actions.push(HostAction::Systemd {
                // An enabled service runs: a stopped one (a fresh EL host) starts, a running one reloads.
                verb: verb.to_string(),
                unit: unit.to_string(),
            });
        }
    }
    Ok(())
}

/// Saved forwards of root, nobody and the panel user, merged into /etc/aliases. A state without
/// them, as after a rollback, takes the panel's lines out of the file.
fn compile_system_aliases(
    state_root: &Path,
    files: &mut Vec<RenderedConfigFile>,
    post_actions: &mut Vec<HostAction>,
) -> Result<()> {
    let forwards = xpanel_state::ServerSettingsStore::from_root(state_root)
        .read_value_if_exists("system-mail.json")?;
    let previous = fs::read_to_string(mail::SYSTEM_ALIASES_PATH).ok();
    let file = match forwards {
        Some(forwards) => Some(mail::render_system_aliases(&forwards, previous.as_deref())),
        None => previous.as_deref().and_then(mail::strip_system_aliases),
    };
    let Some(file) = file else {
        return Ok(());
    };
    push_rendered(files, file, "root", "root");
    if Path::new("/usr/sbin/restorecon").exists() && Path::new("/sys/fs/selinux/enforce").exists() {
        // EL labels /etc/aliases etc_aliases_t; an atomic rename into /etc leaves etc_t
        post_actions.push(HostAction::Exec {
            argv: vec![
                "/usr/sbin/restorecon".to_string(),
                mail::SYSTEM_ALIASES_PATH.to_string(),
            ],
            run_as_user: None,
        });
    }
    if Path::new("/usr/bin/newaliases").exists() {
        post_actions.push(HostAction::Exec {
            argv: vec!["/usr/bin/newaliases".to_string()],
            run_as_user: None,
        });
    }
    Ok(())
}

/// Known recipients of each hosted domain for a backup MX: its mailboxes and forwarders, or
/// `@domain` when a domain forwarder accepts every address.
fn backup_recipients(
    snapshot: &StateSnapshot,
    aliases: &BTreeMap<String, String>,
) -> BTreeMap<String, Vec<String>> {
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let logins = snapshot
        .service_users
        .iter()
        .filter(|u| u.services.email)
        .map(|u| u.login.to_ascii_lowercase());
    for key in logins.chain(aliases.keys().map(|k| k.to_ascii_lowercase())) {
        if let Some((local, domain)) = key.rsplit_once('@') {
            let entry = out.entry(domain.to_string()).or_default();
            entry.insert(if local.is_empty() {
                format!("@{domain}")
            } else {
                key.clone()
            });
        }
    }
    out.into_iter()
        .map(|(d, keys)| {
            let all = format!("@{d}");
            let keys = if keys.contains(&all) {
                vec![all]
            } else {
                keys.into_iter().collect()
            };
            (d, keys)
        })
        .collect()
}

/// The filter's closed controller, and its store when this server has a Redis `program`. A file
/// that `read` finds without our mark is the administrator's own and stays.
fn push_spam_store(
    program: Option<&str>,
    read: impl Fn(&str) -> Option<String>,
    rendered: &mut xpanel_os::mail_policy::PolicyRender,
    files: &mut Vec<RenderedConfigFile>,
    post_actions: &mut Vec<HostAction>,
) {
    use xpanel_os::mail_policy::{MARKER, SPAM_STORE_UNIT};
    let ours = |f: &xpanel_os::mail_policy::PolicyFile| {
        read(&f.file.path).is_none_or(|text| text.starts_with(MARKER))
    };
    let [controller, store] = xpanel_os::mail_policy::rspamd_private_files();
    if ours(&controller) {
        rendered.files.push(controller);
    }
    let Some(program) = program.filter(|_| ours(&store)) else {
        return;
    };
    rendered.files.push(store);
    let path = format!("/etc/systemd/system/{SPAM_STORE_UNIT}");
    files.push(root_file(
        path.clone(),
        xpanel_os::mail_policy::spam_store_unit(program),
        0o644,
    ));
    post_actions.extend([
        HostAction::SystemdDaemonReload,
        HostAction::Systemd {
            verb: "enable".to_string(),
            unit: SPAM_STORE_UNIT.to_string(),
        },
        HostAction::RestartOnChange {
            unit: SPAM_STORE_UNIT.to_string(),
            inputs: vec![path],
        },
    ]);
}

/// The server mail policy's own tables and files, the configuration tests that guard them and
/// the spam filter reload.
fn push_mail_policy(
    rendered: &xpanel_os::mail_policy::PolicyRender,
    maps: &str,
    engine: Option<&xpanel_os::mail_policy::SpamEngine>,
    files: &mut Vec<RenderedConfigFile>,
    pre_actions: &mut Vec<HostAction>,
    post_actions: &mut Vec<HostAction>,
    tests: &mut Vec<ConfigTestSpec>,
) {
    use xpanel_os::mail_policy::SpamEngine;
    if rendered.settings.is_empty() && rendered.files.is_empty() {
        return;
    }
    pre_actions.push(HostAction::EnsureDir {
        path: maps.to_string(),
        mode: 0o750,
        owner: "root".to_string(),
        group: "postfix".to_string(),
    });
    for f in &rendered.files {
        if let Some(dir) = f.file.path.strip_suffix("/90-xpanel-startup.conf") {
            pre_actions.push(HostAction::EnsureDir {
                path: dir.to_string(),
                mode: 0o755,
                owner: "root".to_string(),
                group: "root".to_string(),
            });
        }
        push_rendered(files, f.file.clone(), "root", f.group);
    }
    if Path::new("/usr/sbin/postfix").exists() {
        tests.push(ConfigTestSpec {
            name: "postfix".to_string(),
            argv: vec!["/usr/sbin/postfix".to_string(), "check".to_string()],
            inputs: Vec::new(),
        });
    }
    if rendered.files.iter().any(|f| f.section == "server")
        && Path::new("/usr/bin/doveconf").exists()
    {
        tests.push(ConfigTestSpec {
            name: "dovecot".to_string(),
            argv: vec!["/usr/bin/doveconf".to_string(), "-n".to_string()],
            inputs: Vec::new(),
        });
    }
    if !rendered.engine_files {
        return;
    }
    let (test, unit) = match engine {
        Some(SpamEngine::Rspamd) => (
            vec![crate::mail_policy::RSPAMADM, "configtest"],
            "rspamd.service",
        ),
        Some(SpamEngine::SpamAssassin { unit, .. }) => {
            (vec!["/usr/bin/spamassassin", "--lint"], unit.as_str())
        }
        None => return,
    };
    tests.push(ConfigTestSpec {
        name: "spam-filter".to_string(),
        argv: test.into_iter().map(str::to_owned).collect(),
        inputs: Vec::new(),
    });
    if matches!(engine, Some(SpamEngine::SpamAssassin { .. })) && rendered.engine_restart {
        post_actions.push(HostAction::SystemdDaemonReload);
    }
    // Startup settings load only on a restart; a reload keeps the running workers. A filter that
    // the administrator stopped stays stopped and reads the files when it starts.
    post_actions.push(HostAction::Systemd {
        verb: if rendered.engine_restart {
            "try-restart"
        } else {
            "try-reload-or-restart"
        }
        .to_string(),
        unit: unit.to_string(),
    });
}

/// main.cf and master.cf belong to the distribution; only the marked block is xPanel's, and
/// without a mail domain the block is removed. Returns how Postfix takes a change of either file.
fn push_postfix_managed_blocks(
    os_prof: &XpanelOsProfile,
    blocks: Option<(String, String)>,
    files: &mut Vec<RenderedConfigFile>,
) -> Result<Option<&'static str>> {
    let (main, master) = match blocks {
        Some((main, master)) => (Some(main), Some(master)),
        None => (None, None),
    };
    let mut verb = None;
    for (name, body) in [("main.cf", main), ("master.cf", master)] {
        let path = format!("{}/{name}", os_prof.paths.postfix_dir);
        let existing = match fs::read_to_string(&path) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                return Err(XpanelError::new(
                    ErrorCode::PreconditionFailed,
                    format!("cannot read {path}: {e}"),
                ));
            }
        };
        let content = match (body, &existing) {
            (Some(body), existing) if name == "main.cf" => {
                mail::replace_main_cf_block(existing.as_deref().unwrap_or(""), &body)
            }
            (Some(body), existing) => {
                mail::replace_managed_block(existing.as_deref().unwrap_or(""), &body)
            }
            (None, Some(existing)) => mail::strip_managed_block(existing),
            (None, None) => continue,
        };
        let old = existing.as_deref().unwrap_or("");
        let moved = if name == "main.cf" {
            mail::listen_settings(old) != mail::listen_settings(&content)
        } else {
            mail::listen_services(old) != mail::listen_services(&content)
        };
        if moved {
            verb = Some("restart");
        } else if existing.as_deref() != Some(content.as_str()) {
            verb = verb.or(Some("reload-or-restart"));
        }
        files.push(root_file(path, content, 0o644));
    }
    Ok(verb)
}

/// The outbound source of every domain under the saved mail IP mode: the server default, the
/// account's or the domain's own address, then any per-domain override.
pub(crate) fn outbound_routes(
    snapshot: &StateSnapshot,
    cfg: &MailIpConfig,
    hostname: &str,
) -> Vec<mail::OutboundRoute> {
    let pool = |version: u8| {
        snapshot
            .ip_pool
            .iter()
            .find(|ip| ip.version == version && ip.is_primary)
            .or_else(|| snapshot.ip_pool.iter().find(|ip| ip.version == version))
            .map(|ip| ip.address.clone())
    };
    let server_ipv4 = pool(4)
        .or_else(|| snapshot.accounts.first().map(|a| a.account.ipv4.clone()))
        .unwrap_or_else(|| "127.0.0.1".to_string());
    let server_ipv6 = pool(6);
    let mut routes = Vec::new();
    for dom in &snapshot.domains {
        let Some(acc) = snapshot.accounts.iter().find(|a| {
            a.account.id == dom.account_id && a.account.status != AccountStatus::Terminating
        }) else {
            continue;
        };
        let acc = &acc.account;
        let mut ipv4 = cfg
            .default_ipv4
            .clone()
            .unwrap_or_else(|| server_ipv4.clone());
        let mut ipv6 = cfg.default_ipv6.clone().or_else(|| server_ipv6.clone());
        let mut helo = cfg
            .default_helo
            .clone()
            .unwrap_or_else(|| hostname.to_string());
        match cfg.mode {
            MailOutboundMode::AccountIp => {
                ipv4 = acc.ipv4.clone();
                ipv6 = acc.ipv6.clone().or(ipv6);
                helo = format!("mail.{}", dom.name);
            }
            MailOutboundMode::DomainIp => {
                ipv4 = dom.ipv4.clone().unwrap_or_else(|| acc.ipv4.clone());
                ipv6 = dom.ipv6.clone().or_else(|| acc.ipv6.clone()).or(ipv6);
                helo = format!("mail.{}", dom.name);
            }
            MailOutboundMode::ServerDefault | MailOutboundMode::CustomMap => {}
        }
        let name = dom.name.to_ascii_lowercase();
        if let Some(o) = cfg.domain_overrides.iter().find(|o| o.domain_name == name) {
            ipv4 = o.ipv4.clone().unwrap_or(ipv4);
            ipv6 = o.ipv6.clone().or(ipv6);
            helo = o.helo_hostname.clone().unwrap_or(helo);
        }
        routes.push(mail::OutboundRoute {
            domain: name,
            ipv4,
            ipv6,
            helo,
        });
    }
    routes
}

/// The applied NFS exports (`server/file-sharing/applied.json`, written by File Sharing's apply):
/// one managed exports file, the NFS server on, and a re-export. No applied file: nothing is managed.
fn compile_file_sharing(
    state_root: Option<&Path>,
    files: &mut Vec<RenderedConfigFile>,
    pre_actions: &mut Vec<HostAction>,
    post_actions: &mut Vec<HostAction>,
) -> Result<()> {
    use xpanel_os::nfs;
    let Some(raw) = state_root
        .map(|r| {
            crate::state_store::read_json_if_exists::<serde_json::Value>(
                &r.join("server/file-sharing/applied.json"),
            )
        })
        .transpose()?
        .flatten()
    else {
        return Ok(());
    };
    let config = nfs::parse_share_config(&raw)?;
    let reexport = HostAction::Exec {
        argv: vec![nfs::EXPORTFS_BIN.to_string(), "-ra".to_string()],
        run_as_user: None,
    };
    if config.shares.is_empty() {
        // The removed managed file unexports its shares only through a re-export.
        if Path::new(nfs::EXPORTFS_BIN).exists() {
            post_actions.push(reexport);
        }
        return Ok(());
    }
    pre_actions.push(HostAction::EnsureDir {
        path: "/etc/exports.d".to_string(),
        mode: 0o755,
        owner: "root".to_string(),
        group: "root".to_string(),
    });
    files.push(root_file(
        nfs::MANAGED_EXPORTS_PATH,
        nfs::render_managed_exports(&config),
        0o644,
    ));
    for verb in ["enable", "start"] {
        post_actions.push(HostAction::Systemd {
            verb: verb.to_string(),
            unit: nfs::NFS_SERVER_UNIT.to_string(),
        });
    }
    post_actions.push(reexport);
    Ok(())
}

/// Anonymous FTP: pure-authd answers `anonymous@<domain>` sign-ins PureDB refused, from a map of
/// the saved accounts' logins, as the overflow uid inside a `nosymfollow` read-only (or, with
/// uploads, read-write) bind view of the home base; the account's own file modes bound the rest.
pub const FTP_ANONYMOUS_STATE: &str = "server/panel/ftp-anonymous.json";
const FTP_ANONYMOUS_MAP: &str = "/etc/pure-ftpd/xpanel-anonymous.map";
const FTP_ANONYMOUS_AUTH: &str = "/etc/pure-ftpd/xpanel-anonymous-auth";
const FTP_ANONYMOUS_UNIT: &str = "xpanel-ftp-anonymous-auth.service";
const FTP_AUTH_SOCKET: &str = "/run/xpanel-ftp-auth/auth.sock";
const FTP_EXTAUTH_LINK: &str = "/etc/pure-ftpd/auth/60extauth";
/// The overflow uid: anonymous sessions never run as the account.
const FTP_ANONYMOUS_ID: u32 = 65534;

const FTP_VIEWS: &str = "/run/xpanelftp";

/// A bind mount of a folder of homes that follows no links, in a folder only root can change. The
/// daemon enters a login's folder as root, so a login below a home gets there through a view.
struct FtpView {
    unit: String,
    what: String,
    place: String,
    writable: bool,
}

/// Each view once, by its unit.
type FtpViews = BTreeMap<String, FtpView>;

fn ftp_view(what: &str, writable: bool) -> FtpView {
    let mode = if writable { "rw" } else { "ro" };
    // No folder of homes has `+` in its name.
    let name = what.trim_start_matches('/').replace('/', "+");
    let escaped = name.replace('-', "\\x2d").replace('+', "\\x2b");
    FtpView {
        unit: format!("run-xpanelftp-{mode}-{escaped}.mount"),
        what: what.to_string(),
        place: format!("{FTP_VIEWS}/{mode}/{name}"),
        writable,
    }
}

/// The path in the home for `path`, which the daemon may name through a view.
pub(crate) fn outside_ftp_view(path: &str) -> String {
    let inside = path
        .strip_prefix(FTP_VIEWS)
        .and_then(|p| p.strip_prefix("/rw/").or_else(|| p.strip_prefix("/ro/")))
        .and_then(|p| p.split_once('/'));
    match inside {
        Some((name, rest)) => format!("/{}/{rest}", name.replace('+', "/")),
        None => path.to_string(),
    }
}

/// The anonymous FTP files and views of active accounts with saved access; `None` when no login exists.
fn compile_ftp_anonymous(
    snapshot: &StateSnapshot,
    state_root: Option<&Path>,
    ftp: Option<&xpanel_os::types::ServerFtpSettings>,
) -> Result<Option<(Vec<RenderedConfigFile>, FtpViews)>> {
    let Some(ftp) = ftp.filter(|f| f.enabled && f.anonymous) else {
        return Ok(None);
    };
    let Some(saved) = state_root
        .map(|r| {
            crate::state_store::read_json_if_exists::<serde_json::Value>(
                &r.join(FTP_ANONYMOUS_STATE),
            )
        })
        .transpose()?
        .flatten()
    else {
        return Ok(None);
    };
    let mut lines = Vec::new();
    let mut views = FtpViews::new();
    for acc in snapshot
        .accounts
        .iter()
        .filter(|a| a.account.status == AccountStatus::Active)
    {
        let Some(entry) = saved.get(&acc.account.id) else {
            continue;
        };
        if entry.get("enabled") != Some(&serde_json::Value::Bool(true)) {
            continue;
        }
        let uploads =
            entry.get("uploads") == Some(&serde_json::Value::Bool(true)) && ftp.anonymous_uploads;
        // shortcut: one view per /homeN base; a home elsewhere gets no anonymous login until another layout exists.
        let Some((what, user)) = acc.account.home.rsplit_once('/') else {
            continue;
        };
        let base = what.trim_start_matches('/');
        let digits = base.strip_prefix("home").unwrap_or("x");
        if !what.starts_with("/home")
            || digits.len() > 3
            || !digits.bytes().all(|b| b.is_ascii_digit())
            || !xpanel_os::validate::validate_username(user).is_ok_and(|u| u == user)
        {
            continue;
        }
        let view = ftp_view(what, uploads);
        let dir = format!("{}/{user}/public_ftp/./", view.place);
        for d in snapshot
            .domains
            .iter()
            .filter(|d| d.account_id == acc.account.id)
        {
            lines.push(format!(
                "anonymous@{}\t{dir}\n",
                d.name.to_ascii_lowercase()
            ));
        }
        views.insert(view.unit.clone(), view);
    }
    if lines.is_empty() {
        return Ok(None);
    }
    lines.sort();
    let unit_dir = xpanel_os::systemd::UNIT_DIR;
    let files = vec![
        root_file(FTP_ANONYMOUS_MAP, lines.concat(), 0o644),
        root_file(
            FTP_ANONYMOUS_AUTH,
            format!(
                "#!/bin/sh\n\
# Managed by xPanel. pure-authd calls this after PureDB refused a login; the map holds only anonymous@domain lines.\n\
dir=$(LC_ALL=C /usr/bin/awk -F '\\t' 'ENVIRON[\"AUTHD_ACCOUNT\"] == $1 {{ print $2; exit }}' {FTP_ANONYMOUS_MAP})\n\
if [ -n \"$dir\" ]; then printf 'auth_ok:1\\nuid:{FTP_ANONYMOUS_ID}\\ngid:{FTP_ANONYMOUS_ID}\\ndir:%s\\nend\\n' \"$dir\"; else printf 'auth_ok:0\\nend\\n'; fi\n"
            ),
            0o755,
        ),
        root_file(
            format!("{unit_dir}/{FTP_ANONYMOUS_UNIT}"),
            format!(
                "[Unit]\nDescription=xPanel anonymous FTP sign-in\nBefore=pure-ftpd.service\n\n\
[Service]\nRuntimeDirectory=xpanel-ftp-auth\nRuntimeDirectoryMode=0755\n\
ExecStart=/usr/sbin/pure-authd -s {FTP_AUTH_SOCKET} -r {FTP_ANONYMOUS_AUTH} -u {FTP_ANONYMOUS_ID} -g {FTP_ANONYMOUS_ID}\n\
ExecStartPost=/usr/bin/timeout 5 /bin/sh -c 'until [ -S {FTP_AUTH_SOCKET} ]; do sleep 0.1; done'\n\
Restart=on-failure\n\n[Install]\nWantedBy=multi-user.target\n"
            ),
            0o644,
        ),
    ];
    Ok(Some((files, views)))
}

fn ftp_view_file(view: &FtpView) -> RenderedConfigFile {
    // nosymfollow is the account boundary: a folder replaced by a symlink fails chdir(2) and chroot(2).
    // LazyUnmount: the view goes with its last login though a session still runs in it.
    root_file(
        format!("{}/{}", xpanel_os::systemd::UNIT_DIR, view.unit),
        format!(
            "[Unit]\nDescription=xPanel FTP view of {}\nBefore=pure-ftpd.service\n\n\
[Mount]\nWhat={}\nWhere={}\nType=none\n\
Options=bind,{},nosymfollow,nosuid,nodev,noexec\nLazyUnmount=yes\n\n[Install]\nWantedBy=multi-user.target\n",
            view.what,
            view.what,
            view.place,
            if view.writable { "rw" } else { "ro" }
        ),
        0o644,
    )
}

/// The pure-ftpd directives the saved FTP settings ask for: on Debian one file each under
/// `/etc/pure-ftpd/conf`, on EL the `PURE_FTPD_CONF_FILE_DIRECTIVES` lines of `pure-ftpd.conf`.
pub fn pure_ftpd_directives(
    ftp: Option<&xpanel_os::ServerFtpSettings>,
) -> Vec<(&'static str, String)> {
    let tls_val = ftp
        .map(|f| if f.tls == "required" { "2" } else { "1" })
        .unwrap_or("2");
    let cipher = ftp.map(|f| f.tls_cipher_suite.as_str()).unwrap_or("HIGH");
    let passive = ftp
        .map(|f| format!("{} {}", f.passive_ports.min, f.passive_ports.max))
        .unwrap_or_else(|| "30000 35000".to_string());
    let max_clients = ftp.map(|f| f.max_connections).unwrap_or(150);
    let max_per_ip = ftp.map(|f| f.max_connections_per_ip).unwrap_or(8);
    let max_idle = ftp.map(|f| f.max_idle_minutes).unwrap_or(15);
    let broken = ftp
        .map(|f| if f.broken_clients { "yes" } else { "no" })
        .unwrap_or("no");
    let limit_rec = ftp
        .map(|f| format!("{} 8", f.listing_limit))
        .unwrap_or_else(|| "10000 8".to_string());
    vec![
        ("AltLog", "clf:/var/log/pure-ftpd/transfer.log".to_string()),
        ("BrokenClientsCompatibility", broken.to_string()),
        ("ChrootEveryone", "yes".to_string()),
        ("CreateHomeDir", "no".to_string()),
        ("CustomerProof", "yes".to_string()),
        ("DontResolve", "yes".to_string()),
        ("FSCharset", "UTF-8".to_string()),
        ("LimitRecursion", limit_rec),
        ("MaxClientsNumber", max_clients.to_string()),
        ("MaxClientsPerIP", max_per_ip.to_string()),
        ("MaxDiskUsage", "95".to_string()),
        ("MaxIdleTime", max_idle.to_string()),
        ("MinUID", "1000".to_string()),
        ("NoAnonymous", "yes".to_string()),
        ("PAMAuthentication", "no".to_string()),
        ("PassivePortRange", passive),
        ("PureDB", PURE_FTPD_PDB_FILE.to_string()),
        ("TLS", tls_val.to_string()),
        ("TLSCipherSuite", cipher.to_string()),
        ("UnixAuthentication", "no".to_string()),
    ]
}

/// The directives EL's single `pure-ftpd.conf` holds, in file order.
pub const PURE_FTPD_CONF_FILE_DIRECTIVES: [&str; 15] = [
    "ChrootEveryone",
    "NoAnonymous",
    "PAMAuthentication",
    "UnixAuthentication",
    "PureDB",
    "TLS",
    "TLSCipherSuite",
    "PassivePortRange",
    "CreateHomeDir",
    "CustomerProof",
    "MinUID",
    "DontResolve",
    "MaxClientsNumber",
    "MaxClientsPerIP",
    "MaxIdleTime",
];

const PURE_FTPD_PUREDB_LINK: &str = "/etc/pure-ftpd/auth/50pure";
/// FTP serves the host's default certificate: settings refuse plaintext-only FTP, and the store's
/// certificates go to the mail services only.
const PURE_FTPD_TLS_KEY: &str = xpanel_os::web::DEFAULT_TLS_KEY;
const PURE_FTPD_TLS_CERT: &str = xpanel_os::web::DEFAULT_TLS_CERT;

/// Builds pure-ftpd's sign-in database from its password file.
const PURE_PW: &str = "/usr/bin/pure-pw";

/// pure-ftpd's built-in certificate path, one file with the key and then the chain. Debian's
/// wrapper has no option to name another.
pub fn pure_ftpd_tls_pem(family: OsFamily) -> &'static str {
    match family {
        OsFamily::Debian => "/etc/ssl/private/pure-ftpd.pem",
        OsFamily::Rhel => "/etc/pki/pure-ftpd/pure-ftpd.pem",
    }
}

/// Writes the key and the chain into pure-ftpd's certificate file, readable by root only.
fn pure_ftpd_tls_pem_action(os_prof: &XpanelOsProfile) -> HostAction {
    HostAction::Exec {
        argv: [
            "/bin/sh",
            "-c",
            "umask 077 && mkdir -p -- \"${3%/*}\" && cat -- \"$1\" \"$2\" > \"$3.new\" && mv -f -- \"$3.new\" \"$3\"",
            "sh",
            PURE_FTPD_TLS_KEY,
            PURE_FTPD_TLS_CERT,
            pure_ftpd_tls_pem(os_prof.family),
        ]
        .map(str::to_string)
        .to_vec(),
        run_as_user: None,
    }
}

/// Leaves out the steps of the FTP daemon on a server that has none: FTP is optional at install, and
/// a step that names a missing program or unit fails the whole change.
pub(crate) fn skip_absent_ftp(
    actions: &mut Vec<HostAction>,
    os: &SupportedOs,
    installed: impl Fn(&str) -> bool,
) -> Result<()> {
    let os_prof = profile_for_supported_os(os)?;
    let daemon = os_prof.service_unit(xpanel_os::types::ServiceRole::Ftp);
    if installed(daemon) {
        return Ok(());
    }
    actions.retain(|action| match action {
        HostAction::Systemd { unit, .. } => unit != daemon,
        // Its certificate and its settings lie in paths that carry its name.
        HostAction::Exec { argv, .. } => !argv
            .iter()
            .any(|arg| arg == PURE_PW || arg.contains("pure-ftpd")),
        _ => true,
    });
    Ok(())
}

/// Leaves out the files, checks and steps of a mail daemon the server does not have. Mail is
/// optional at install, and a file that belongs to a missing daemon's group fails the whole change,
/// and with one saved mailbox every later change too.
pub(crate) fn skip_absent_mail(
    compiled: &mut CompiledGeneration,
    installed: impl Fn(&str) -> bool,
) {
    for (daemon, words) in [
        ("dovecot", ["dovecot", "doveconf", "sievec"]),
        ("postfix", ["postfix", "newaliases", "postmap"]),
    ] {
        if installed(daemon) {
            continue;
        }
        let named = |text: &String| words.iter().any(|word| text.contains(word));
        let step = |action: &HostAction| match action {
            HostAction::EnsureDir { path, group, .. } => named(path) || named(group),
            HostAction::Systemd { unit, .. } => named(unit),
            HostAction::Exec { argv, .. } => argv.iter().any(named),
            _ => false,
        };
        compiled
            .files
            .retain(|f| !named(&f.path) && !named(&f.group));
        compiled.tests.retain(|t| !t.argv.iter().any(named));
        compiled.pre_actions.retain(|a| !step(a));
        compiled.post_actions.retain(|a| !step(a));
    }
}

fn compile_ftp_stack(
    snapshot: &StateSnapshot,
    state_root: Option<&Path>,
    settings: &ServerSettings,
    os_prof: &XpanelOsProfile,
    role_enabled: bool,
    files: &mut Vec<RenderedConfigFile>,
    post_actions: &mut Vec<HostAction>,
) -> Result<()> {
    let ftp = settings.ftp.as_ref();
    let anonymous = compile_ftp_anonymous(snapshot, state_root, ftp)?;
    let ext_auth = anonymous.is_some();
    let (anon_files, mut views) = anonymous.unwrap_or_default();
    // pure-ftpd reads its options, its authentication methods and its certificate only at start, and
    // the package starts it before xPanel configures it: any change to them restarts the daemon.
    let mut start_changed = fs::read(PURE_FTPD_TLS_KEY)
        .and_then(|mut pem| {
            pem.extend(fs::read(PURE_FTPD_TLS_CERT)?);
            Ok(pem)
        })
        .ok()
        != fs::read(pure_ftpd_tls_pem(os_prof.family)).ok();
    let enabled = role_enabled && ftp.map(|f| f.enabled).unwrap_or(true);
    let directives = pure_ftpd_directives(ftp);

    if os_prof.family == OsFamily::Debian {
        for (k, v) in &directives {
            let path = format!("{PURE_FTPD_CONF_DIR}/{k}");
            let content = format!("{v}\n");
            start_changed |= fs::read_to_string(&path).ok().as_deref() != Some(content.as_str());
            files.push(root_file(path, content, 0o644));
        }
        let ext_conf = format!("{PURE_FTPD_CONF_DIR}/ExtAuth");
        start_changed |= fs::read_to_string(&ext_conf).ok().is_some() != ext_auth;
        start_changed |= fs::read_link(PURE_FTPD_PUREDB_LINK).ok()
            != Some(std::path::PathBuf::from("../conf/PureDB"));
        if ext_auth {
            files.push(root_file(ext_conf, format!("{FTP_AUTH_SOCKET}\n"), 0o644));
        }
        post_actions.push(HostAction::Exec {
            argv: vec![
                "/usr/bin/ln".to_string(),
                "-sfn".to_string(),
                "../conf/PureDB".to_string(),
                PURE_FTPD_PUREDB_LINK.to_string(),
            ],
            run_as_user: None,
        });
        // The Debian wrapper reads authentication methods only through numbered links, in name order.
        post_actions.push(if ext_auth {
            HostAction::Exec {
                argv: vec![
                    "/usr/bin/ln".to_string(),
                    "-sfn".to_string(),
                    "../conf/ExtAuth".to_string(),
                    FTP_EXTAUTH_LINK.to_string(),
                ],
                run_as_user: None,
            }
        } else {
            HostAction::RemovePath {
                path: FTP_EXTAUTH_LINK.to_string(),
            }
        });
    } else {
        // EL's pure-ftpd.service is Type=forking: a daemon left in the foreground never finishes starting.
        let mut conf = String::from("# Managed by xPanel\nDaemonize yes\n");
        for key in PURE_FTPD_CONF_FILE_DIRECTIVES {
            if let Some((_, v)) = directives.iter().find(|(k, _)| *k == key) {
                conf.push_str(&format!("{key} {v}\n"));
            }
        }
        let conf = if ext_auth {
            format!("{conf}ExtAuth {FTP_AUTH_SOCKET}\n")
        } else {
            conf
        };
        start_changed |=
            fs::read_to_string(PURE_FTPD_CONF_FILE).ok().as_deref() != Some(conf.as_str());
        files.push(root_file(PURE_FTPD_CONF_FILE, conf, 0o644));
    }

    let accounts_by_id: BTreeMap<&str, &AccountRecord> = snapshot
        .accounts
        .iter()
        .filter(|a| a.account.status != AccountStatus::Terminating)
        .map(|a| (a.account.id.as_str(), a))
        .collect();
    let mut passwd_lines = Vec::new();
    for u in &snapshot.service_users {
        if !u.services.ftp {
            continue;
        }
        let Some(acc) = accounts_by_id.get(u.account_id.as_str()) else {
            continue;
        };
        let suspended = acc.account.status != AccountStatus::Active;
        let raw_hash = u.password_hash.as_deref().unwrap_or("");
        let clean_hash = if suspended {
            "*".to_string()
        } else if let Some((_, rest)) = raw_hash.strip_prefix('{').and_then(|s| s.split_once('}')) {
            rest.to_string()
        } else {
            raw_hash.to_string()
        };
        let rel_dir = u
            .ftp_dir
            .as_deref()
            .unwrap_or("public_html")
            .trim_matches('/');
        let home = &acc.account.home;
        let home_dir = match home.rsplit_once('/') {
            _ if rel_dir.is_empty() => home.clone(),
            Some((what, name)) if os_prof.mounts_follow_no_links() => {
                let view = ftp_view(what, true);
                let dir = format!("{}/{name}/{rel_dir}", view.place);
                views.insert(view.unit.clone(), view);
                dir
            }
            _ => format!("{home}/{rel_dir}"),
        };
        for name in std::iter::once(&u.login).chain(&u.ftp_login) {
            passwd_lines.push(format!(
                "{name}:{clean_hash}:{}:{}::{home_dir}::::::::::::",
                acc.account.uid, acc.account.gid
            ));
        }
    }
    let pw_content = if passwd_lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", passwd_lines.join("\n"))
    };
    files.push(root_file(PURE_FTPD_PASSWD_FILE, pw_content, 0o600));

    // Views and sign-in are up before the logins that need them and the daemon that serves them.
    files.extend(views.values().map(ftp_view_file));
    files.extend(anon_files);
    let units = views
        .into_keys()
        .chain(ext_auth.then(|| FTP_ANONYMOUS_UNIT.to_string()));
    for (i, unit) in units.enumerate() {
        if i == 0 {
            post_actions.push(HostAction::SystemdDaemonReload);
        }
        for verb in ["enable", "start"] {
            post_actions.push(HostAction::Systemd {
                verb: verb.to_string(),
                unit: unit.clone(),
            });
        }
    }
    post_actions.push(HostAction::Exec {
        argv: vec![PURE_PW.to_string(), "mkdb".to_string()],
        run_as_user: None,
    });
    post_actions.push(pure_ftpd_tls_pem_action(os_prof));

    let ftp_unit = os_prof.service_unit(xpanel_os::types::ServiceRole::Ftp);
    if !ftp_unit.is_empty() {
        if enabled && start_changed {
            post_actions.push(HostAction::Systemd {
                verb: "restart".to_string(),
                unit: ftp_unit.to_string(),
            });
        }
        if enabled {
            post_actions.push(HostAction::Systemd {
                verb: "enable".to_string(),
                unit: ftp_unit.to_string(),
            });
            post_actions.push(HostAction::Systemd {
                verb: "start".to_string(),
                unit: ftp_unit.to_string(),
            });
        } else {
            post_actions.push(HostAction::Systemd {
                verb: "stop".to_string(),
                unit: ftp_unit.to_string(),
            });
            post_actions.push(HostAction::Systemd {
                verb: "disable".to_string(),
                unit: ftp_unit.to_string(),
            });
        }
    }
    Ok(())
}

fn read_opendkim_txt_for_zone(domain: &str) -> Option<(String, String)> {
    let raw = fs::read_to_string(crate::opendkim::SIGNING_PATH).ok()?;
    let parsed: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let mat = parsed.get("domains")?.get(domain)?;
    let selector = mat.get("selector")?.as_str()?.trim();
    let pem = mat.get("publicKeyPem")?.as_str()?;
    if selector.is_empty() || pem.contains("PRIVATE KEY") {
        return None;
    }
    let b64: String = pem
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("-----"))
        .collect();
    if b64.is_empty() {
        return None;
    }
    Some((
        format!("{selector}._domainkey"),
        format!("v=DKIM1; k=rsa; p={b64}"),
    ))
}

/// Where PowerDNS's BIND backend reads the rendered zones and their catalog.
pub const ZONE_DIR: &str = "/var/lib/powerdns/zones";
pub const ZONE_CATALOG: &str = "/etc/powerdns/named.conf.xpanel-zones";

/// The saved zones a generation publishes (lowercase names): a terminating account's are left out.
pub fn published_zones(snapshot: &StateSnapshot) -> Vec<(String, &DnsZoneRecord)> {
    let terminating: BTreeSet<&str> = snapshot
        .accounts
        .iter()
        .filter(|a| a.account.status == AccountStatus::Terminating)
        .map(|a| a.account.id.as_str())
        .collect();
    snapshot
        .zones
        .iter()
        .filter(|z| {
            !z.account_id
                .as_deref()
                .is_some_and(|a| terminating.contains(a))
        })
        .map(|z| (z.name.trim_end_matches('.').to_ascii_lowercase(), z))
        .collect()
}

/// The PowerDNS BIND zone catalog naming each published zone's file.
pub fn zone_catalog(zones: &[String]) -> String {
    let mut lines = vec!["// Managed by xPanel: PowerDNS BIND zone catalog".to_string()];
    for zone in zones {
        lines.push(format!(
            "zone \"{zone}\" {{\n  type master;\n  file \"{ZONE_DIR}/{zone}.zone\";\n}};"
        ));
    }
    format!("{}\n", lines.join("\n"))
}

/// What the mail services add to the zones of their domains.
#[derive(Default)]
struct ZoneAdditions<'a> {
    caldav_names: &'a [String],
    autoconfig_names: &'a [(String, (String, Option<String>))],
    mail_words: &'a [crate::mail_domains::ZoneWords],
}

fn compile_dns_zones(
    snapshot: &StateSnapshot,
    settings: Option<&ServerSettings>,
    mail: &ZoneAdditions<'_>,
    files: &mut Vec<RenderedConfigFile>,
    post_actions: &mut Vec<HostAction>,
    failures: &mut PartFailures,
) -> Result<()> {
    if snapshot.zones.is_empty() {
        return Ok(());
    }
    // Behind 1:1 NAT a zone keeps the local address the site is bound to and publishes its public one.
    let nat: BTreeMap<&str, &str> = snapshot
        .ip_pool
        .iter()
        .filter_map(|ip| Some((ip.address.as_str(), ip.public_address.as_deref()?)))
        .collect();
    let mut active_zone_names = Vec::new();
    for (zone_name, z) in published_zones(snapshot) {
        let zone_path = format!("{ZONE_DIR}/{zone_name}.zone");

        let saved = z
            .records
            .iter()
            .filter_map(|r| {
                let record_type = ZoneRecordType::parse(&r.record_type)?;
                let content = match record_type {
                    ZoneRecordType::A | ZoneRecordType::Aaaa => {
                        nat.get(r.content.as_str()).copied()
                    }
                    _ => None,
                };
                Some(ZoneRecord {
                    zone: zone_name.clone(),
                    name: r.name.clone(),
                    record_type,
                    ttl: r.ttl,
                    content: content.map_or_else(|| r.content.clone(), str::to_owned),
                    priority: r.priority,
                })
            })
            .collect();
        let mut records = published_zone_records(
            &zone_name,
            z.serial,
            settings
                .and_then(|s| s.nameservers.first())
                .map(String::as_str),
            saved,
        );

        // Add RFC 6764 CalDAV/CardDAV SRV/TXT records when served on 2080 and not already declared
        for served in mail.caldav_names {
            if served == &zone_name || served.ends_with(&format!(".{zone_name}")) {
                for svc in ["_caldavs._tcp", "_carddavs._tcp"] {
                    let owner = if served == &zone_name {
                        svc.to_string()
                    } else {
                        let sub = &served[..served.len() - zone_name.len() - 1];
                        format!("{svc}.{sub}")
                    };
                    if !records
                        .iter()
                        .any(|r| r.record_type == ZoneRecordType::Srv && r.name == owner)
                    {
                        records.push(ZoneRecord {
                            zone: zone_name.clone(),
                            name: owner.clone(),
                            record_type: ZoneRecordType::Srv,
                            ttl: 3600,
                            content: format!("0 2080 {served}."),
                            priority: Some(0),
                        });
                        records.push(ZoneRecord {
                            zone: zone_name.clone(),
                            name: owner,
                            record_type: ZoneRecordType::Txt,
                            ttl: 3600,
                            content: "path=/".to_string(),
                            priority: None,
                        });
                    }
                }
            }
        }

        // The names mail programs ask for their settings, unless the zone says something of them.
        for (name, (v4, v6)) in mail.autoconfig_names {
            let Some(owner) = name.strip_suffix(&format!(".{zone_name}")) else {
                continue;
            };
            if records.iter().any(|r| r.name.eq_ignore_ascii_case(owner)) {
                continue;
            }
            let v6 = v6.iter().map(|ip| (ZoneRecordType::Aaaa, ip));
            for (record_type, ip) in std::iter::once((ZoneRecordType::A, v4)).chain(v6) {
                let public = nat.get(ip.as_str()).copied().unwrap_or(ip);
                records.push(ZoneRecord {
                    zone: zone_name.clone(),
                    name: owner.to_owned(),
                    record_type,
                    ttl: 3600,
                    content: public.to_owned(),
                    priority: None,
                });
            }
        }

        crate::mail_domains::add_to_zone(&zone_name, &mut records, mail.mail_words);

        // Preserve OpenDKIM TXT key record from /etc/opendkim/signing.json if present
        if let Some((dkim_name, dkim_txt)) = read_opendkim_txt_for_zone(&zone_name)
            && !records
                .iter()
                .any(|r| r.record_type == ZoneRecordType::Txt && r.name == dkim_name)
        {
            records.push(ZoneRecord {
                zone: zone_name.clone(),
                name: dkim_name,
                record_type: ZoneRecordType::Txt,
                ttl: 3600,
                content: dkim_txt,
                priority: None,
            });
        }

        let owner = snapshot
            .accounts
            .iter()
            .find(|a| Some(a.account.id.as_str()) == z.account_id.as_deref());
        let body = render_bind_zone(&zone_name, &records);
        let body = match owner {
            Some(owner) => {
                let part = vec![zone_path.clone()];
                failures.rendered_or_kept(&owner.account, part, true, body)
            }
            None => Some(body?),
        };
        // The catalog names a zone only with its file: PowerDNS refuses to load one without.
        if body.is_some() || Path::new(&zone_path).exists() {
            active_zone_names.push(zone_name);
        }
        files.extend(body.map(|body| root_file(zone_path, body, 0o644)));
    }

    files.push(root_file(
        ZONE_CATALOG,
        zone_catalog(&active_zone_names),
        0o644,
    ));

    if Path::new("/usr/bin/pdns_control").exists() {
        post_actions.push(HostAction::Exec {
            argv: vec![
                "/usr/bin/pdns_control".to_string(),
                "rediscover".to_string(),
            ],
            run_as_user: None,
        });
        // Every zone is read again at the next question for it.
        post_actions.push(HostAction::Exec {
            argv: vec!["/usr/bin/pdns_control".to_string(), "reload".to_string()],
            run_as_user: None,
        });
        post_actions.push(HostAction::Exec {
            argv: vec!["/usr/bin/pdns_control".to_string(), "purge".to_string()],
            run_as_user: None,
        });
    }
    Ok(())
}

/// WHM server settings the generation renders, each from its saved file under
/// the server scope; a file that fails its validator fails the generation.
#[derive(Default)]
struct ServerNetworkSettings {
    panel_tls: Option<xpanel_os::web::PanelTlsPolicy>,
    trusted_proxies: Option<xpanel_os::web::TrustedProxyPolicy>,
    remote_smtp: Vec<String>,
    roles: Option<xpanel_os::server_roles::ServerRoleState>,
}

/// The activated trusted-proxy policy; the saved one is only a draft until it is applied.
#[derive(serde::Deserialize)]
struct ActiveTrustedProxies {
    policy: xpanel_os::web::TrustedProxyPolicy,
}

fn read_server_network(state_root: Option<&Path>) -> Result<ServerNetworkSettings> {
    let Some(root) = state_root else {
        return Ok(ServerNetworkSettings::default());
    };
    let dir = root.join("server");
    let panel_tls =
        read_json_if_exists::<xpanel_os::web::PanelTlsPolicy>(&dir.join("panel-tls.json"))?
            .map(|p| xpanel_os::web::validate_panel_tls_policy(&p))
            .transpose()?;
    let trusted_proxies = read_trusted_proxies(root)?;
    let remote_smtp = read_json_if_exists::<xpanel_os::validate::RemoteServiceIps>(
        &dir.join("remote-service-ips.json"),
    )?
    .map(|r| xpanel_os::validate::validate_remote_service_ips(&r))
    .transpose()?
    .map(|r| r.smtp)
    .unwrap_or_default();
    let roles = read_json_if_exists::<xpanel_os::server_roles::ServerRoleState>(
        &dir.join("service-roles.json"),
    )?
    .map(|r| xpanel_os::server_roles::validate_server_roles(&r))
    .transpose()?;
    Ok(ServerNetworkSettings {
        panel_tls,
        trusted_proxies,
        remote_smtp,
        roles,
    })
}

fn read_trusted_proxies(root: &Path) -> Result<Option<xpanel_os::web::TrustedProxyPolicy>> {
    read_json_if_exists::<ActiveTrustedProxies>(&root.join("server/trusted-proxies-active.json"))?
        .map(|a| xpanel_os::web::parse_trusted_proxy_policy(&a.policy, &[]))
        .transpose()
}

/// The addresses of the servers whose word for the visitor's address counts here: the saved ones
/// and the networks of Cloudflare while a zone is connected.
pub(crate) fn trusted_proxies(state_root: &Path) -> Result<Vec<String>> {
    let saved = read_trusted_proxies(state_root)?.map(|policy| policy.cidrs);
    let mut fronts = crate::cloudflare_waf::read(state_root)?.networks();
    fronts.extend(saved.unwrap_or_default());
    fronts.sort();
    fronts.dedup();
    Ok(fronts)
}

/// Those of them that pass on mail: each named by its own address, as the old server of a moved
/// account is. A network is one of a CDN, which passes on web visitors only and where anybody can
/// have a machine.
pub(crate) fn mail_fronts(state_root: &Path) -> Result<Vec<String>> {
    let mut fronts = trusted_proxies(state_root)?;
    fronts.retain(|front| {
        xpanel_core::validation::parse_cidr(front)
            .is_some_and(|n| n.prefix_len() == n.max_prefix_len())
    });
    Ok(fronts)
}

/// The handler a PHP site runs with under the engine: OpenLiteSpeed serves PHP only through
/// lsphp, and Apache serves a site saved for lsphp through PHP-FPM. The saved handler stays the
/// domain's choice for when the engine changes back.
pub(crate) fn served_php_handler(engine: Engine, saved: PhpHandler) -> PhpHandler {
    match (engine, saved) {
        (Engine::Openlitespeed, _) => PhpHandler::Lsphp,
        (Engine::Apache, _) => PhpHandler::Fpm,
    }
}

/// The web folders of an account and the ones above them, up to its home, for the workers of
/// OpenLiteSpeed.
pub(crate) fn engine_access(account: &Account, roots: impl Iterator<Item = String>) -> HostAction {
    let home = Path::new(&account.home);
    let folders: BTreeSet<String> = roots
        .filter(|root| root.as_str() != account.home && Path::new(root).starts_with(home))
        .collect();
    let above: BTreeSet<String> = folders
        .iter()
        .flat_map(|folder| Path::new(folder).ancestors().skip(1))
        .filter(|dir| dir.starts_with(home))
        .map(|dir| dir.to_string_lossy().into_owned())
        .filter(|dir| {
            !folders
                .iter()
                .any(|folder| Path::new(dir).starts_with(folder))
        })
        .collect();
    HostAction::LetEngineRead {
        home: account.home.clone(),
        above: above.into_iter().collect(),
        folders: folders.into_iter().collect(),
        user: account.username.clone(),
    }
}

/// The engine's backend unit runs, reloaded gracefully, and the other installed engine stops:
/// both listen on the same loopback backend port.
pub(crate) fn web_backend_actions(
    engine: Engine,
    os: &XpanelOsProfile,
    installed: impl Fn(&str) -> bool,
) -> Vec<HostAction> {
    let apache = os.service_unit(xpanel_os::types::ServiceRole::Apache);
    let ols = os.service_unit(xpanel_os::types::ServiceRole::Openlitespeed);
    let (active, idle) = match engine {
        Engine::Apache => (apache, ols),
        Engine::Openlitespeed => (ols, apache),
    };
    let mut verbs: Vec<(&str, &str)> = Vec::new();
    if installed(idle) {
        verbs.extend([("stop", idle), ("disable", idle)]);
    }
    if !active.is_empty() {
        verbs.extend([("enable", active), ("start", active), ("reload", active)]);
    }
    verbs
        .into_iter()
        .map(|(verb, unit)| HostAction::Systemd {
            verb: verb.to_string(),
            unit: unit.to_string(),
        })
        .collect()
}

pub fn compile_full_generation(
    snapshot: &StateSnapshot,
    os: &SupportedOs,
    state_root: Option<&Path>,
    bin_dir: Option<&Path>,
) -> Result<CompiledGeneration> {
    let mut files = Vec::new();
    let mut tests = Vec::new();
    let mut pre_actions = Vec::new();
    let mut post_actions = Vec::new();
    // What a closed account or a job that is off still runs ends last: by then its sites answer
    // with the page that says why.
    let mut ends = Vec::new();
    let mut failures = PartFailures::default();
    let mut needs_daemon_reload = false;
    let host_tuning = snapshot
        .server
        .as_ref()
        .and_then(|s| s.settings.host_tuning.clone())
        .unwrap_or_default();

    let os_prof = profile_for_supported_os(os)?;
    let plans_by_id: BTreeMap<&str, &crate::ports::PlanRecord> =
        snapshot.plans.iter().map(|p| (p.id.as_str(), p)).collect();
    let db_quota_locks = state_root
        .map(crate::db_quota::read_locks)
        .unwrap_or_default();
    let feature_lists_by_id: BTreeMap<&str, &[String]> = snapshot
        .feature_lists
        .iter()
        .map(|fl| (fl.id.as_str(), fl.disabled.as_slice()))
        .collect();

    // Pull mirrors of the container trust policy, for every rootless store.
    if let Some(r) = state_root
        && let Some(conf) =
            crate::ctr_policy::render_registries_conf(&crate::ctr_policy::read_policy(r)?)
    {
        files.push(conf);
    }
    files.extend(crate::ctr_policy::render_network_conf(os));
    let live = crate::ctr_policy::live_storage_conf();
    files.extend(crate::ctr_policy::render_storage_conf(os, live.as_deref()));

    // 1. Symlink & kernel hardening + home base permissions
    files.push(root_file(
        SYMLINK_SYSCTL_PATH,
        "# Generated by xPanel: kernel symlink, hardlink, FIFO, and ptrace isolation.\n\
fs.protected_symlinks = 1\n\
fs.protected_hardlinks = 1\n\
fs.protected_fifos = 2\n\
fs.protected_regular = 2\n\
kernel.yama.ptrace_scope = 2\n\
kernel.dmesg_restrict = 1\n\
kernel.kptr_restrict = 2\n",
        0o644,
    ));
    files.push(root_file(COMPLETION_PATH, COMPLETION, 0o644));
    let sysctl_bin = if Path::new("/usr/sbin/sysctl").exists() {
        "/usr/sbin/sysctl"
    } else {
        "/sbin/sysctl"
    };
    if Path::new(sysctl_bin).exists() {
        post_actions.push(HostAction::Exec {
            argv: vec![
                sysctl_bin.to_string(),
                "-p".to_string(),
                SYMLINK_SYSCTL_PATH.to_string(),
            ],
            run_as_user: None,
        });
    }
    if let Some(kernel) = xpanel_os::host_tuning::sysctl_file(&host_tuning) {
        post_actions.push(HostAction::Exec {
            argv: vec![
                sysctl_bin.to_string(),
                "-p".to_string(),
                kernel.path.clone(),
            ],
            run_as_user: None,
        });
        push_rendered(&mut files, kernel, "root", "root");
    }
    if let Some(journal) = xpanel_os::host_tuning::journal_file(&host_tuning) {
        pre_actions.push(HostAction::EnsureDir {
            path: xpanel_os::host_tuning::JOURNAL_DIR.to_string(),
            mode: 0o755,
            owner: "root".to_string(),
            group: "root".to_string(),
        });
        push_rendered(&mut files, journal, "root", "root");
    }
    // Also without the file: taking the limit away restarts the journal on its own default.
    post_actions.push(HostAction::RestartOnChange {
        unit: "systemd-journald.service".to_string(),
        inputs: vec![xpanel_os::host_tuning::JOURNAL_PATH.to_string()],
    });
    let home_bases = crate::shell_jail::home_bases(snapshot.accounts.iter().map(|a| &a.account));
    for base in &home_bases {
        pre_actions.push(HostAction::EnsureDir {
            path: base.clone(),
            mode: 0o711,
            owner: "root".to_string(),
            group: "root".to_string(),
        });
    }

    let os_certs = to_os_certificates(&snapshot.certificates);
    let (panel_redirects, management_hosts, panel_host) = parse_api_env_origins()?;
    if let Some(names) = crate::panel_binding::site_names(snapshot) {
        files.push(root_file(xpanel_os::panel_names::SITE_FILE, names, 0o644));
    }

    let server_settings = snapshot.server.as_ref().map(|s| {
        let mut settings = to_os_server_settings(&s.settings);
        settings.nginx.worker_rlimit_nofile =
            xpanel_os::web::nginx_open_files(&settings.nginx, snapshot.domains.len());
        settings
    });
    // The largest upload to a site: nginx, the web engine and every PHP pool hold this one value.
    let upload_mb = server_settings
        .as_ref()
        .map(assert_web_directives)
        .transpose()?
        .unwrap_or_default()
        .client_max_body_mb;
    let network = read_server_network(state_root)?;
    let role_on = |role: &str| {
        network
            .roles
            .as_ref()
            .is_none_or(|r| xpanel_os::server_roles::effective_roles(r).contains(&role))
    };
    let active_accounts: Vec<&AccountRecord> = snapshot
        .accounts
        .iter()
        .filter(|a| a.account.status != AccountStatus::Terminating)
        .collect();

    // The edge WAF (lists, limits, ModSecurity) every nginx site and the main file share.
    let edge_waf = match state_root {
        Some(root) => {
            let domains: Vec<(String, String)> = snapshot
                .domains
                .iter()
                .map(|d| (d.name.clone(), d.account_id.clone()))
                .collect();
            let mut edge = crate::waf::read_edge_waf(root, os, &crate::waf::HostProbe, &domains)?;
            edge.extras.resolvers = saved_resolvers(root)?;
            Some(edge)
        }
        None => None,
    };

    let any_probe_account = active_accounts.iter().any(|acc| {
        snapshot.domains.iter().any(|d| {
            d.account_id == acc.account.id && d.site_type == SiteType::Php && {
                let saved = d.php.as_ref().map_or(PhpHandler::Fpm, |p| p.handler);
                server_settings
                    .as_ref()
                    .map_or(saved, |s| served_php_handler(s.engine, saved))
                    == PhpHandler::Fpm
            }
        })
    });

    let (page_files, page_dirs, page_scope_of) = server_settings
        .as_ref()
        .map(|s| account_pages(snapshot, state_root, &s.admin_email))
        .unwrap_or_default();
    pre_actions.extend(page_dirs);
    let default_php = server_settings
        .as_ref()
        .and_then(|s| s.default_php_version.as_deref());
    if let Some(file) = php_command(&os_prof, default_php, Path::new(PHP_COMMAND)) {
        files.push(file);
    }
    if let Some(ref settings) = server_settings {
        let mut jail = state_root
            .map(crate::shell_jail::read)
            .transpose()?
            .unwrap_or_default();
        // A host that lost sudo keeps its sites: the jail is left out and its screen says so.
        let exists = |p: &str| Path::new(p).exists();
        if crate::shell_jail::require_host(&jail, exists).is_err() {
            tracing::warn!("sudo is missing: account shells are not isolated");
            jail = Default::default();
        }
        let (jail_files, jail_tests) =
            crate::shell_jail::render(&jail, &home_bases, crate::shell_jail::sudo(exists))?;
        files.extend(jail_files);
        tests.extend(jail_tests);
        if state_root
            .map(crate::fork_bomb::enabled)
            .transpose()?
            .unwrap_or(false)
        {
            let accounts: Vec<Account> =
                active_accounts.iter().map(|a| a.account.clone()).collect();
            files.push(crate::fork_bomb::render(&crate::fork_bomb::shell_accounts(
                &accounts,
            )));
        }
        files.extend(page_files);
        files.push(render_logrotate_file(
            settings.engine,
            os_prof.service_unit(xpanel_os::types::ServiceRole::Apache),
            &active_accounts,
        ));
        files.push(root_file(
            "/etc/hostname",
            format!("{}\n", settings.hostname),
            0o644,
        ));
        let hosts_line = hosts_line(&settings.hostname, &snapshot.ip_pool);
        let hosts_now = fs::read_to_string("/etc/hosts")
            .ok()
            .map(|t| hosts_line_moved(&t, &hosts_line, &snapshot.ip_pool));
        let hosts = render_hosts_content(hosts_now.as_deref(), &settings.hostname, &hosts_line);
        let hosts = with_php_lookup_answered(&hosts, os_prof.family);
        files.push(root_file(
            "/etc/hosts",
            crate::linux_tools::with_saved_hosts(state_root, &hosts)?,
            0o644,
        ));
        if let Some(template) = hosts_now.as_deref().and_then(cloud_init_hosts_template)
            && let Ok(text) = fs::read_to_string(template)
        {
            let text = hosts_line_moved(&text, &hosts_line, &snapshot.ip_pool);
            let kept = hosts_template_content(&text, &hosts, &settings.hostname, &hosts_line);
            let kept = with_php_lookup_answered(&kept, os_prof.family);
            files.push(root_file(
                template,
                crate::linux_tools::with_saved_hosts(state_root, &kept)?,
                0o644,
            ));
        }
        if Path::new("/usr/sbin/restorecon").exists()
            && Path::new("/sys/fs/selinux/enforce").exists()
        {
            // EL labels these two net_conf_t and hostname_etc_t; a rename into /etc leaves etc_t.
            post_actions.push(HostAction::Exec {
                argv: ["/usr/sbin/restorecon", "--", "/etc/hosts", "/etc/hostname"]
                    .map(str::to_owned)
                    .to_vec(),
                run_as_user: None,
            });
        }

        // Account probe asset
        if any_probe_account {
            pre_actions.push(HostAction::EnsureDir {
                path: ACCOUNT_PROBE_ASSET_DIR.to_string(),
                mode: 0o755,
                owner: "root".to_string(),
                group: "root".to_string(),
            });
            pre_actions.push(HostAction::EnsureDir {
                path: format!("{ACCOUNT_PROBE_ASSET_DIR}/runtime"),
                mode: 0o555,
                owner: "root".to_string(),
                group: "root".to_string(),
            });
            pre_actions.push(HostAction::EnsureDir {
                path: ACCOUNT_PROBE_RUNTIME.to_string(),
                mode: 0o711,
                owner: "root".to_string(),
                group: "root".to_string(),
            });
            files.push(root_file(ACCOUNT_PROBE_ASSET, ACCOUNT_PROBE_PHP, 0o444));
        }

        // Nginx main + default + status
        let edge_dirs = nginx_edge_dirs(&os_prof)?;
        pre_actions.extend(edge_dirs.into_iter().filter_map(convert_host_action));
        let edge_extras = edge_waf.as_ref().map(|w| &w.extras);
        // A directory created by the agent inherits the label of /run. The nginx config
        // test must be able to bind its socket before systemd starts the service.
        if Path::new("/usr/sbin/restorecon").exists()
            && Path::new("/sys/fs/selinux/enforce").exists()
        {
            pre_actions.push(HostAction::Exec {
                argv: vec![
                    "/usr/sbin/restorecon".to_string(),
                    "-F".to_string(),
                    "--".to_string(),
                    xpanel_os::web::nginx_status_directory(),
                ],
                run_as_user: None,
            });
        }
        let nginx_main = render_nginx_main(
            settings,
            &os_prof,
            network.trusted_proxies.as_ref(),
            edge_extras,
        )?;
        push_rendered(&mut files, nginx_main, "root", "root");
        let apache = os_prof.service_unit(xpanel_os::types::ServiceRole::Apache);
        let postgresql = match os_prof.family {
            OsFamily::Rhel => "postgresql",
            _ => "postgresql@",
        };
        // A database that a full disk stopped needs the longer pause: it checks its files first.
        for (unit, after) in [
            ("nginx", 2),
            (apache, 2),
            (
                os_prof.service_unit(xpanel_os::types::ServiceRole::Mariadb),
                30,
            ),
            (postgresql, 30),
        ] {
            if unit == apache && settings.engine != Engine::Apache {
                continue;
            }
            pre_actions.push(HostAction::EnsureDir {
                path: format!("/etc/systemd/system/{unit}.service.d"),
                mode: 0o755,
                owner: "root".to_string(),
                group: "root".to_string(),
            });
            push_rendered(&mut files, restart_dropin(unit, after), "root", "root");
        }
        for file in xpanel_os::systemd::quota_check_dropins() {
            pre_actions.push(HostAction::EnsureDir {
                path: file
                    .path
                    .rsplit_once('/')
                    .map_or("", |(dir, _)| dir)
                    .to_string(),
                mode: 0o755,
                owner: "root".to_string(),
                group: "root".to_string(),
            });
            push_rendered(&mut files, file, "root", "root");
        }
        push_rendered(&mut files, nginx_limits_dropin(settings)?, "root", "root");
        needs_daemon_reload = true;
        post_actions.push(HostAction::RestartOnChange {
            unit: "nginx.service".to_string(),
            inputs: vec![NGINX_LIMITS_DROPIN.to_string()],
        });
        for f in xpanel_os::stock_awstats_files(&os_prof)? {
            push_rendered(&mut files, f, "root", "root");
        }
        push_rendered(
            &mut files,
            nginx_accounts_include_file(&os_prof)?,
            "root",
            "root",
        );
        if let Some(modsec) = edge_extras.and_then(|e| e.modsecurity.as_ref()) {
            pre_actions.push(HostAction::EnsureDir {
                path: "/etc/xpanel/modsecurity".to_string(),
                mode: 0o755,
                owner: "root".to_string(),
                group: "root".to_string(),
            });
            push_rendered(&mut files, render_modsecurity_main(modsec)?, "root", "root");
            if !modsec.owasp_files.is_empty() {
                pre_actions.push(HostAction::EnsureDir {
                    path: xpanel_os::web::OWASP_DIR.to_string(),
                    mode: 0o755,
                    owner: "root".to_string(),
                    group: "root".to_string(),
                });
                for file in crate::owasp_rules::rendered() {
                    push_rendered(&mut files, file, "root", "root");
                }
            }
            if let Some(custom) =
                render_modsecurity_custom_rules(modsec.custom_rules.as_deref().unwrap_or(&[]))?
            {
                push_rendered(&mut files, custom, "root", "root");
            }
        }
        if let Some(attack) = edge_waf
            .as_ref()
            .and_then(|w| w.attack.as_ref())
            .filter(|a| a.check_visitors)
        {
            if !xpanel_os::profiles::checks_visitors(&os_prof.version_id) {
                return Err(XpanelError::new(
                    ErrorCode::PreconditionFailed,
                    "the web server of this system cannot check browsers: start the attack mode without that check",
                ));
            }
            push_rendered(
                &mut files,
                render_visitor_check(&attack.secret)?,
                "root",
                "root",
            );
            pre_actions.push(HostAction::EnsureDir {
                path: VISITOR_CHECK_DIR.to_string(),
                mode: 0o755,
                owner: "root".to_string(),
                group: "root".to_string(),
            });
            for locale in [Locale::En, Locale::Ar] {
                files.push(root_file(
                    format!("{VISITOR_CHECK_DIR}/{}.html", locale.as_str()),
                    xpanel_os::pages::visitor_page(locale),
                    0o644,
                ));
            }
        }
        let fronts = edge_waf.iter().filter_map(|e| e.extras.waf.as_ref());
        for waf in fronts.filter(|waf| !waf.fronts.is_empty()) {
            let own = network.trusted_proxies.as_ref();
            let header_set = own.is_some_and(|policy| !policy.cidrs.is_empty());
            push_rendered(
                &mut files,
                render_fronts(&waf.fronts, header_set)?,
                "root",
                "root",
            );
        }
        // Once saved, the panel listeners' TLS policy is the generation's; nginx -t tests it.
        if let Some(policy) = &network.panel_tls {
            files.push(root_file(
                xpanel_os::web::MANAGEMENT_TLS_POLICY_PATH,
                xpanel_os::web::render_panel_tls_policy(policy)?,
                0o644,
            ));
        }
        // A name an account hosts is its site's, the server's own name included: nginx gives a
        // name to the first server block that has it, and this one comes first.
        let hosted = snapshot
            .domains
            .iter()
            .flat_map(|d| [d.name.clone(), format!("www.{}", d.name)]);
        let taken: Vec<String> = management_hosts.iter().cloned().chain(hosted).collect();
        let def_site = default_site_file(&os_prof, Some(settings), None, &taken, None)?;
        push_rendered(&mut files, def_site, "root", "root");
        let autodiscover = xpanel_os::web::autodiscover_file(&os_prof);
        push_rendered(&mut files, autodiscover, "root", "root");
        files.push(root_file(
            format!("{}/000-xpanel-status.conf", os_prof.paths.nginx_vhost_dir),
            format!(
                "# Managed by xPanel: nginx status on the private service socket.\n\
server {{\n\
    listen unix:{};\n\
    server_name _;\n\
    access_log off;\n\
    location = /status {{ stub_status; }}\n\
    location / {{ return 404; }}\n\
}}\n",
                xpanel_os::web::nginx_status_socket()
            ),
            0o644,
        ));
        if settings.engine == Engine::Apache {
            pre_actions.extend(crate::web_status::unload_server_pages(&os_prof));
            if let Some(enable) = crate::web_status::load_site_modules(&os_prof) {
                pre_actions.push(enable);
                post_actions.push(HostAction::Systemd {
                    verb: "try-reload-or-restart".to_owned(),
                    unit: apache.to_owned(),
                });
            }
            files.push(root_file(
                crate::web_status::apache_include(&os_prof),
                format!(
                    "# Managed by xPanel: Apache worker statistics.\nExtendedStatus On\nScoreBoardFile {}\n",
                    crate::web_status::SCOREBOARD
                ),
                0o644,
            ));
        }
        files.push(render_domain_forwards(
            &read_domain_forwards(state_root)?,
            &snapshot.certificates,
            &os_prof.paths.nginx_vhost_dir,
        )?);
        let t = nginx_config_test(&os_prof)?;
        tests.push(ConfigTestSpec {
            name: t.name,
            argv: t.argv,
            inputs: Vec::new(),
        });

        // Apache base + MPM
        if settings.engine == Engine::Apache {
            for a in apache_log_dirs() {
                if let Some(conv) = convert_host_action(a) {
                    pre_actions.push(conv);
                }
            }
            let mpm_opts = itk_mpm_options(xpanel_state::lookup_passwd_owner(
                &os_prof.paths.apache_user,
            ));
            let mpm = apache_mpm_file(settings, &os_prof, &mpm_opts)?;
            push_rendered(&mut files, mpm, "root", "root");
            // Apache's only Listen line is in it: without it Apache does not start.
            let base = render_apache_base(settings, &os_prof)?;
            push_rendered(&mut files, base, "root", "root");
            if let Some(userdir) = xpanel_os::apache_userdir_file(&os_prof)? {
                push_rendered(&mut files, userdir, "root", "root");
            }
            push_rendered(
                &mut files,
                apache_accounts_include_file(&os_prof)?,
                "root",
                "root",
            );
            if let Some(post_inc) = render_apache_post_vhost_include(settings, &os_prof)? {
                push_rendered(&mut files, post_inc, "root", "root");
            }
            let t = apache_config_test(&os_prof)?;
            tests.push(ConfigTestSpec {
                name: t.name,
                argv: t.argv,
                inputs: Vec::new(),
            });
        }

        // phpMyAdmin access: rendered only where the package and a PHP-FPM are present.
        let (panel_name, panel_port) = panel_address(&settings.hostname, settings.panel_port)?;
        let phpmyadmin = state_root.and_then(|root| {
            crate::phpmyadmin::observe(
                &os_prof,
                root,
                Some((panel_name.as_str(), panel_port)),
                crate::phpmyadmin::certificate(snapshot, &panel_name),
            )
        });
        let mut panels = crate::panel_binding::saved_firewall_ports()?;
        if let Some(view) = &phpmyadmin {
            let (pma_files, pma_pre, pma_post) =
                crate::phpmyadmin::compile(&os_prof, view, upload_mb);
            files.extend(pma_files);
            pre_actions.extend(pma_pre);
            post_actions.extend(pma_post);
            panels.panel.extend(crate::phpmyadmin::ports(view));
        }

        // Firewall (nftables)
        let (nft_file, has_forwards) = render_nftables_file(
            snapshot,
            settings,
            &os_prof,
            &applied_nfs_clients(state_root)?,
            &panels,
            edge_waf
                .as_ref()
                .map(|edge| &edge.flood)
                .unwrap_or(&Default::default()),
            &state_root
                .map(trusted_proxies)
                .transpose()?
                .unwrap_or_default(),
            state_root
                .map(crate::host_access::Refused::read)
                .transpose()?
                .unwrap_or_default(),
            &state_root
                .map(|root| crate::outgoing::rules(root, snapshot))
                .transpose()?
                .unwrap_or_default(),
            &state_root
                .map(crate::bad_addresses::Chosen::read)
                .transpose()?
                .unwrap_or_default(),
        )?;
        let nft_path = nft_file.path.clone();
        files.push(nft_file);
        if has_forwards && let Some(sysctl) = render_forwarding_sysctl(snapshot) {
            post_actions.push(HostAction::Exec {
                argv: vec![
                    "/usr/sbin/sysctl".to_string(),
                    "-p".to_string(),
                    sysctl.path.clone(),
                ],
                run_as_user: None,
            });
            files.push(sysctl);
        }
        if edge_waf.as_ref().is_some_and(|edge| {
            edge.flood.enabled
                && edge.flood.network_reviewed
                && edge.flood.new_connections_per_second.is_some()
        }) {
            // `-e`: a container may not own every one of these.
            post_actions.push(HostAction::Exec {
                argv: ["/usr/sbin/sysctl", "-e", "-p", FLOOD_SYSCTL_PATH]
                    .map(str::to_owned)
                    .to_vec(),
                run_as_user: None,
            });
            files.push(root_file(FLOOD_SYSCTL_PATH.to_owned(), FLOOD_SYSCTL, 0o644));
        }
        tests.push(ConfigTestSpec {
            name: "nftables".to_string(),
            argv: vec![
                "/usr/sbin/nft".to_string(),
                "-c".to_string(),
                "-f".to_string(),
                nft_path.clone(),
            ],
            inputs: Vec::new(),
        });
        post_actions.push(HostAction::Exec {
            argv: vec!["/usr/sbin/nft".to_string(), "-f".to_string(), nft_path],
            run_as_user: None,
        });
        // The swap empties the ban sets: put every running auto-ban back in the same apply.
        if let Some(root) = state_root {
            let now = time::OffsetDateTime::now_utc().unix_timestamp();
            for argv in crate::ssh_autoban::restore_argvs_from_root(root, now) {
                post_actions.push(HostAction::Exec {
                    argv,
                    run_as_user: None,
                });
            }
        }
        let nft_unit = os_prof.service_unit(xpanel_os::types::ServiceRole::Nftables);
        if !nft_unit.is_empty() {
            let folder = format!("/etc/systemd/system/{nft_unit}.service.d");
            files.push(root_file(
                format!("{folder}/90-xpanel.conf"),
                format!(
                    "# Managed by xPanel. Changes are overwritten on the next config generation.\n\
# The package's own stop, which an update of it runs too, empties the tables of every program.\n\
[Service]\n\
ExecStartPost=-{read_in}\n\
ExecReload=-{read_in}\n\
ExecStop=\n\
ExecStop=/usr/sbin/nft \"add table inet xpanel; delete table inet xpanel\"\n",
                    read_in = crate::bad_addresses::read_in(),
                ),
                0o644,
            ));
            pre_actions.push(HostAction::EnsureDir {
                path: folder,
                mode: 0o755,
                owner: "root".to_string(),
                group: "root".to_string(),
            });
            needs_daemon_reload = true;
            post_actions.push(HostAction::Systemd {
                verb: "enable".to_string(),
                unit: nft_unit.to_string(),
            });
            post_actions.push(HostAction::Systemd {
                verb: "start".to_string(),
                unit: nft_unit.to_string(),
            });
        }

        // SSHD drop-in
        let sshd_dropin = render_sshd_dropin_file(settings, &os_prof);
        if Path::new("/usr/sbin/sshd").exists() {
            if fs::read_to_string(&sshd_dropin.path).ok().as_deref()
                != Some(sshd_dropin.content.as_str())
            {
                post_actions.extend(sshd_apply_actions(&os_prof));
            }
            tests.push(ConfigTestSpec {
                name: "sshd".to_string(),
                argv: vec![
                    "/usr/sbin/sshd".to_string(),
                    "-t".to_string(),
                    "-f".to_string(),
                    os_prof.paths.sshd_config.clone(),
                ],
                inputs: Vec::new(),
            });
        }
        files.push(sshd_dropin);

        // MariaDB config drop-in
        if Path::new(MARIADB_SERVER_BINARY).exists() {
            let dropin = render_mariadb_dropin(os, state_root);
            let folder = missing_log_folder(&dropin.content, os);
            // A running server reads its options and opens its logs only when it starts.
            let verb = match fs::read_to_string(&dropin.path) {
                Ok(text) if text == dropin.content && folder.is_none() => "start",
                _ => "restart",
            };
            files.push(dropin);
            post_actions.extend(folder);
            post_actions.push(HostAction::Exec {
                argv: vec![
                    MARIADB_SERVER_BINARY.to_string(),
                    "--verbose".to_string(),
                    "--help".to_string(),
                ],
                run_as_user: None,
            });
            let db_unit = os_prof.service_unit(xpanel_os::types::ServiceRole::Mariadb);
            if !db_unit.is_empty() {
                post_actions.push(HostAction::Systemd {
                    verb: "enable".to_string(),
                    unit: db_unit.to_string(),
                });
                post_actions.push(HostAction::Systemd {
                    verb: verb.to_string(),
                    unit: db_unit.to_string(),
                });
            }
        }
    }

    // 2. Accounts, slices, web sites, PHP-FPM, DAV, crons, SQL
    let mut sql_statements = Vec::new();
    let mut ols_accounts: Vec<OlsAccountRender> = Vec::new();
    let mut grant_sync = Vec::new();
    let mut all_caldav_names = Vec::new();
    // Names every site serves (with its www twin) and, as accounts render, their proxy projects'
    // names: a later proxy project never competes with them for a server block.
    let mut claimed_names: BTreeSet<String> = snapshot
        .domains
        .iter()
        .flat_map(|d| {
            let name = d.name.to_ascii_lowercase();
            let www = (!name.starts_with("www.")).then(|| format!("www.{name}"));
            std::iter::once(name).chain(www)
        })
        .collect();
    // Owners of every name, so a saved proxy project never takes another account's or the
    // server's name, nor a name under one.
    let mut name_owners = xpanel_core::domain_names::NameOwners::default();
    for d in &snapshot.domains {
        name_owners.add(&d.name, Some(&d.account_id));
    }
    let hostname = snapshot.server.as_ref().map(|s| &s.settings.hostname);
    for name in server_names(hostname, state_root)? {
        name_owners.add(&name, None);
    }
    for z in &snapshot.zones {
        name_owners.add(&z.name, z.account_id.as_deref());
    }
    // The domains whose mail this server keeps, and the names and certificates it keeps it with.
    let mailed = domains_with_mail(snapshot);
    let mail_policy = match state_root {
        Some(root) => crate::mail_policy::read_saved(root, snapshot)?,
        None => Default::default(),
    };
    let mail_elsewhere = mail_policy.elsewhere();
    let mail_host = hostname.map(String::as_str).unwrap_or_default();
    let mail_served = crate::mail_certificate::served(snapshot, mail_host);
    let mut autoconfig_names = Vec::new();
    let mail_domains = crate::mail_domains::settled(state_root, snapshot);
    let mut mail_words: Vec<crate::mail_domains::ZoneWords> = Vec::new();
    let default_io_dev = if Path::new("/dev/block/8:0").exists() {
        Some("/dev/block/8:0")
    } else {
        None
    };

    // A deployment's `OnSuccess=` names this template and outlives the generation that started
    // it (the app may be stopped or removed, or its account suspended, before the build ends), so
    // the fixed, input-free template is part of every generation.
    files.push(root_file(
        crate::web_apps::RESTART_TEMPLATE_PATH,
        crate::web_apps::RESTART_TEMPLATE,
        0o644,
    ));

    if has_postfix() {
        files.extend(site_mail_units());
        needs_daemon_reload = true;
        for verb in ["enable", "start"] {
            post_actions.push(HostAction::Systemd {
                verb: verb.to_string(),
                unit: SITE_MAIL_SOCKET.to_string(),
            });
        }
    }

    let (dav_tls, _) = dav_tls_policy(state_root)?;
    if let Some(root) = state_root {
        let accounts: Vec<Account> = active_accounts.iter().map(|a| a.account.clone()).collect();
        crate::compiler_access::compile(root, os.family, &accounts, &mut files, &mut post_actions)?;
    }
    let disabled_php_functions = state_root
        .map(crate::php_functions::read)
        .transpose()?
        .flatten();
    let pear_versions = crate::pear::versions_with_packages();
    let mut probe_folders = vec![ACCOUNT_PROBE_RUNTIME.to_owned()];
    let home_roots = home_roots(&snapshot.accounts.iter().collect::<Vec<_>>());
    for acc in &active_accounts {
        let plan = plans_by_id.get(acc.account.plan_id.as_str()).copied();
        let res = plan
            .map(|p| acc.effective_resources(p))
            .unwrap_or_else(|| ResourceLimits {
                disk_mb: Limit::Bounded(10240),
                bandwidth_mb_month: Limit::Unlimited,
                io_read_bps: Limit::Unlimited,
                io_write_bps: Limit::Unlimited,
                io_read_iops: Limit::Unlimited,
                io_write_iops: Limit::Unlimited,
                memory_mb: Limit::Bounded(1024),
                max_processes: Limit::Bounded(64),
                cpu_percent: Limit::Bounded(200),
            });
        let worker_cap = plan.map(|p| acc.effective_caps(p).php_workers);

        // Linux user/group, home dirs, quota
        if server_settings.is_some() {
            let shell = if acc.account.status == AccountStatus::Active
                && acc.account.shell == ShellAccess::Jailed
                && plan.and_then(|p| p.shell) == Some(ShellAccess::Jailed)
            {
                crate::shell_jail::JAIL_SHELL.to_string()
            } else {
                "/usr/sbin/nologin".to_string()
            };
            pre_actions.push(HostAction::EnsureGroup {
                name: acc.account.username.clone(),
                gid: acc.account.gid,
            });
            pre_actions.push(HostAction::EnsureUser {
                name: acc.account.username.clone(),
                uid: acc.account.uid,
                gid: acc.account.gid,
                home: acc.account.home.clone(),
                shell,
            });
            let mut dirs = Vec::new();
            for (rel, mode) in [
                ("", 0o750),
                ("public_html", 0o750),
                ("tmp", 0o700),
                ("logs", 0o750),
                ("mail", 0o700),
            ] {
                let p = if rel.is_empty() {
                    acc.account.home.clone()
                } else {
                    format!("{}/{rel}", acc.account.home)
                };
                dirs.push(p.clone());
                pre_actions.push(HostAction::EnsureDir {
                    path: p,
                    mode,
                    owner: acc.account.username.clone(),
                    group: acc.account.username.clone(),
                });
            }
            // A domain's own document root, and its run directory in it: created by the account, so
            // nothing in its tree is root's. A site whose folder was deleted serves an empty one,
            // never the folder around it.
            let public_html = format!("{}/public_html", acc.account.home);
            for root in snapshot
                .domains
                .iter()
                .filter(|d| d.account_id == acc.account.id)
                .flat_map(|d| {
                    let run = d.site.as_ref().and_then(|s| s.run_directory.as_ref());
                    let served = run.map(|_| d.served_folder());
                    d.doc_roots().cloned().chain(served)
                })
                .filter(|root| {
                    *root != public_html && root.starts_with(&format!("{}/", acc.account.home))
                })
            {
                pre_actions.push(HostAction::MakeAccountDir {
                    path: root.clone(),
                    user: acc.account.username.clone(),
                });
                dirs.push(root.clone());
            }
            // The folder of an FTP or Web Disk login: Pure-FTPd refuses a login whose folder is missing, and the
            // Web Disk unit cannot bind one. Created by the account, as a document root is.
            for login in snapshot.service_users.iter().filter(|u| {
                u.account_id == acc.account.id && (u.services.ftp || u.services.webdisk)
            }) {
                let rel = login.ftp_dir.as_deref().unwrap_or("").trim_matches('/');
                let folder = format!("{}/{rel}", acc.account.home);
                if rel.is_empty() || dirs.contains(&folder) {
                    continue;
                }
                pre_actions.push(HostAction::MakeAccountDir {
                    path: folder.clone(),
                    user: acc.account.username.clone(),
                });
                dirs.push(folder);
            }
            if server_settings
                .as_ref()
                .is_some_and(|s| s.engine == Engine::Openlitespeed)
            {
                let roots = snapshot
                    .domains
                    .iter()
                    .filter(|d| d.account_id == acc.account.id)
                    .flat_map(|d| d.doc_roots().cloned())
                    .chain([public_html.clone()]);
                pre_actions.push(engine_access(&acc.account, roots));
            }
            if Path::new("/usr/sbin/restorecon").exists()
                && Path::new("/sys/fs/selinux/enforce").exists()
            {
                // A new directory takes its parent's home_root_t, and every file the account then writes inherits
                // it, which httpd may not read.
                // As the account, as every relabel of a tenant-writable tree (docs/decisions/2026-11-07-el-account-home-contexts.md).
                pre_actions.push(HostAction::LabelAccountDirs {
                    home: acc.account.home.clone(),
                    paths: dirs,
                    user: acc.account.username.clone(),
                });
            }
        }

        // Systemd account slice + user login slice drop-in
        files.push(render_account_slice_file(acc, &res, default_io_dev));
        pre_actions.push(HostAction::EnsureDir {
            path: format!("/etc/systemd/system/user-{}.slice.d", acc.account.uid),
            mode: 0o755,
            owner: "root".to_string(),
            group: "root".to_string(),
        });
        files.push(render_login_slice_dropin_file(acc, &res, default_io_dev));
        needs_daemon_reload = true;

        let account_domains_raw: Vec<&DomainRecord> = snapshot
            .domains
            .iter()
            .filter(|d| d.account_id == acc.account.id)
            .collect();
        let engine = server_settings.as_ref().map(|s| s.engine);
        let account_domains: Vec<Domain> = account_domains_raw
            .iter()
            .map(|d| {
                let mut dom = to_os_domain(d);
                if let Some(engine) = engine {
                    dom.php.handler = served_php_handler(engine, dom.php.handler);
                }
                limit_upload_sizes(&mut dom.php.ini, upload_mb);
                dom
            })
            .collect();
        let account_users: Vec<&ServiceUserRecord> = snapshot
            .service_users
            .iter()
            .filter(|u| u.account_id == acc.account.id)
            .collect();
        let disabled_features: &[String] = plan
            .and_then(|p| feature_lists_by_id.get(p.feature_list_id.as_str()).copied())
            .unwrap_or(&[]);

        if server_settings.is_some() {
            let cal_names = compile_account_dav(
                acc,
                &account_domains,
                &account_users,
                &os_certs,
                &os_prof,
                panel_host.as_deref(),
                disabled_features,
                &dav_tls,
                &mut files,
                &mut pre_actions,
                &mut post_actions,
            );
            all_caldav_names.extend(cal_names.iter().cloned());

            if let Some(ref settings) = server_settings {
                let acc_ext = AccountRenderExt {
                    account: acc.account.clone(),
                    bandwidth_limited_month: acc.extra.bandwidth_limited_month.clone(),
                    extra_ips: Vec::new(),
                };
                let compression = snapshot.runtimes.get(&acc.account.id).and_then(|reg| {
                    crate::account_runtime::site_compression(
                        reg,
                        disabled_features
                            .iter()
                            .any(|k| k == crate::account_runtime::OPTIMIZE_FEATURE),
                    )
                });
                let mut runtime = crate::account_runtime::CompiledRuntime::default();
                if let Some(reg) = snapshot.runtimes.get(&acc.account.id) {
                    runtime = crate::account_runtime::compile_account_runtime(
                        acc,
                        &account_domains_raw,
                        reg,
                        disabled_features
                            .iter()
                            .any(|k| k == crate::account_runtime::APPS_FEATURE),
                        &os_prof,
                        &mut files,
                        &mut pre_actions,
                        &mut post_actions,
                    );
                    if !disabled_features
                        .iter()
                        .any(|k| k == crate::account_runtime::CONTAINERS_FEATURE)
                    {
                        runtime.port_sockets.extend(
                            crate::account_runtime::compile_account_containers(
                                acc,
                                reg,
                                &res,
                                &os_prof,
                                &mut files,
                                &mut pre_actions,
                                &mut post_actions,
                                &mut failures,
                            ),
                        );
                    }
                    if !disabled_features
                        .iter()
                        .any(|k| k == crate::account_runtime::CACHE_FEATURE)
                    {
                        crate::account_runtime::compile_account_cache(
                            acc,
                            reg,
                            crate::account_runtime::cache_cap_mb(res.memory_mb),
                            &mut files,
                            &mut post_actions,
                        );
                    }
                }
                let edge = saved_account_edge(state_root, &acc.account);
                let kept_here = |domain: &str| {
                    acc.account.status == AccountStatus::Active
                        && mailed.contains_key(domain)
                        && !mail_elsewhere.contains(domain)
                };
                let certs_here: Vec<_> = os_certs
                    .iter()
                    .filter(|c| c.account_id.as_ref().is_none_or(|a| *a == acc.account.id))
                    .filter(|c| crate::autossl::pair_on_disk(&c.id))
                    .cloned()
                    .collect();
                let name_is_free = |name: &str| {
                    let projects = edge.iter().flat_map(|e| &e.proxy_projects);
                    !claimed_names.contains(name)
                        && !name_owners.taken_from(name, &acc.account.id)
                        && !projects.flat_map(|p| &p.domains).any(|d| d == name)
                };
                let mail_autoconfig = crate::mail_certificate::autoconfig(
                    &account_domains,
                    kept_here,
                    &mail_served,
                    mail_host,
                    &certs_here,
                    name_is_free,
                );
                let mail_policies = crate::mail_domains::served(
                    &mail_domains,
                    &acc.account.id,
                    |name| crate::mail_certificate::covering_in(&certs_here, name),
                    name_is_free,
                );
                for d in &account_domains {
                    let names = mail_autoconfig.get(&d.name).into_iter();
                    let ips = resolve_domain_effective_ips(d, &acc.account);
                    autoconfig_names.extend(
                        names
                            .flat_map(|m| &m.names)
                            .map(|(name, _)| (name.clone(), ips.clone())),
                    );
                    // The address of the policy name comes first: its certificate needs it.
                    let settled = mail_domains.get(&d.name.to_ascii_lowercase());
                    let Some(settled) = settled.filter(|s| s.account_id == acc.account.id) else {
                        continue;
                    };
                    let host = xpanel_os::mail_domains::policy_host(&d.name.to_ascii_lowercase());
                    let served = mail_policies.iter().find(|(name, ..)| *name == host);
                    if settled.policy.is_some() && name_is_free(&host) {
                        autoconfig_names.push((host, ips));
                    }
                    mail_words.push(crate::mail_domains::ZoneWords {
                        domain: d.name.to_ascii_lowercase(),
                        policy: served.map(|(.., policy)| policy.clone()),
                        reports: settled.set.reports && kept_here(&d.name),
                    });
                }
                // An account without domains still serves its proxy projects.
                if !account_domains.is_empty()
                    || edge.as_ref().map_or(true, |e| !e.proxy_projects.is_empty())
                {
                    let page_scope = page_scope_of
                        .get(&acc.account.id)
                        .cloned()
                        .unwrap_or_default();
                    let mut nginx_opts = NginxSiteOptions {
                        waf: edge_waf
                            .as_ref()
                            .map(|w| {
                                account_domains
                                    .iter()
                                    .filter_map(|d| {
                                        w.sites.get(&d.name).map(|p| (d.name.clone(), p.clone()))
                                    })
                                    .collect()
                            })
                            .unwrap_or_default(),
                        edge: edge_waf.as_ref().map(|w| w.extras.clone()),
                        cal_dav_names: cal_names,
                        mail_autoconfig,
                        mail_policies,
                        own_mail_documents: account_domains
                            .iter()
                            .filter(|d| has_mail_documents(d))
                            .map(|d| d.name.clone())
                            .collect(),
                        panel_redirects: panel_redirects.clone(),
                        proxy_rules: account_proxy_rules(state_root, &acc.account),
                        page_scope: Some(page_scope.clone()),
                        responses: account_domains
                            .iter()
                            .filter_map(|d| {
                                let saved = snapshot.site_responses.get(&d.id)?;
                                Some((d.name.clone(), saved.clone()))
                            })
                            .collect(),
                        app_routes: runtime.routes,
                        loopback_port_sockets: runtime.port_sockets,
                        compression,
                        claimed_names: claimed_names.clone(),
                        name_owners: name_owners.clone(),
                        ..Default::default()
                    };
                    ensure_account_dirs(&mut pre_actions, &acc.account.username, Part::Nginx);
                    ensure_dirs(
                        &mut pre_actions,
                        account_logs::nginx_dirs(&acc.account.username, &os_prof.paths.nginx_user),
                    );
                    let site_file = edge.and_then(|edge| {
                        nginx_opts.account_edge = edge.policy;
                        nginx_opts.cache = edge.cache;
                        nginx_opts.proxy_projects = edge.proxy_projects;
                        nginx_site_file(
                            &acc_ext,
                            &account_domains,
                            settings,
                            &os_certs,
                            &nginx_opts,
                        )
                    });
                    let part = vec![account_config::nginx_site(&acc.account.username)];
                    if let Some(site_file) = failures.rendered(&acc.account, part, site_file) {
                        push_rendered(&mut files, site_file, "root", "root");
                    }
                    let projects = &nginx_opts.proxy_projects;
                    claimed_names.extend(projects.iter().flat_map(|p| p.domains.clone()));

                    let allowed_fns: Vec<String> = settings
                        .php_function_exceptions
                        .as_deref()
                        .unwrap_or(&[])
                        .iter()
                        .filter(|e| e.account == acc.account.username)
                        .flat_map(|e| e.functions.iter().cloned())
                        .collect();
                    let isolation = PhpIsolationOptions {
                        global_disabled_functions: disabled_php_functions.clone(),
                        allowed_functions: allowed_fns,
                        include_system_php_lib: false,
                        pear_versions: pear_versions.clone(),
                        postfix: has_postfix(),
                    };
                    if settings.engine == Engine::Apache {
                        let vhost_opts = ApacheVhostOptions {
                            page_scope: Some(page_scope),
                            isolation: isolation.clone(),
                            ..Default::default()
                        };
                        ensure_account_dirs(&mut pre_actions, &acc.account.username, Part::Apache);
                        let vhosts = render_apache_vhosts(
                            &acc.account,
                            &account_domains,
                            settings,
                            &os_prof,
                            &vhost_opts,
                        );
                        let part = account_config::part_dir(&acc.account.username, Part::Apache);
                        let part = vec![format!("{part}/")];
                        let vhosts = failures.rendered(&acc.account, part, vhosts);
                        for vf in vhosts.into_iter().flatten() {
                            push_rendered(&mut files, vf, "root", "root");
                        }
                    } else if !account_domains.is_empty() {
                        // lsphp has no pool file: the server php.ini fills what a site leaves unset.
                        let ols_domains: Vec<Domain> = account_domains
                            .iter()
                            .cloned()
                            .map(|mut d| {
                                for dflt in server_php_ini_defaults(settings, &d.php.version) {
                                    d.php.ini.entry(dflt.key).or_insert(dflt.value);
                                }
                                hold_in_limits(&mut d.php, worker_cap, res.memory_mb);
                                d
                            })
                            .collect();
                        let ols = render_ols_account(
                            &acc.account,
                            &ols_domains,
                            settings,
                            &os_prof,
                            &OlsPhpOptions {
                                isolation: isolation.clone(),
                                worker_cap,
                                now_ms: None,
                                page_scope: Some(page_scope),
                            },
                        );
                        let kept = (ols.is_err() && acc.account.status == AccountStatus::Active)
                            .then(|| kept_ols_account(snapshot, &acc.account, &os_prof))
                            .flatten();
                        let vhosts = kept.iter().flat_map(|k| &k.maps).map(|m| &m.vhost);
                        let part = vhosts
                            .chain([&acc.account.primary_domain])
                            .map(|vhost| ols_vhconf_path(&os_prof, vhost))
                            .collect();
                        let ols = failures.rendered(&acc.account, part, ols).or(kept);
                        for vf in ols.iter().flat_map(|ols| ols.vhconfs.iter().cloned()) {
                            push_rendered(&mut files, vf, "root", "root");
                        }
                        ols_accounts.extend(ols);
                    }

                    // PHP-FPM per distinct FPM version used by account domains
                    let mut fpm_versions: BTreeMap<String, xpanel_os::PhpSettings> =
                        BTreeMap::new();
                    for d in &account_domains {
                        if d.site_type == SiteType::Php && d.php.handler == PhpHandler::Fpm {
                            let php =
                                pool_php_settings(&d.php, settings, worker_cap, res.memory_mb);
                            share_php_pool(&mut fpm_versions, php);
                        }
                    }
                    let has_probe = !fpm_versions.is_empty();
                    if has_probe && let Ok((probe_runtime, _)) = account_probe_paths(&acc.account) {
                        probe_folders.push(probe_runtime.clone());
                        pre_actions.push(HostAction::EnsureDir {
                            path: probe_runtime,
                            mode: 0o711,
                            owner: "root".to_string(),
                            group: "root".to_string(),
                        });
                    }

                    for (ver, mut php_cfg) in fpm_versions {
                        php_cfg.disabled_functions = pool_disabled_functions(
                            account_domains
                                .iter()
                                .map(|d| &d.php)
                                .filter(|p| p.version == ver),
                        );
                        let pool_opts = FpmPoolOptions {
                            isolation: isolation.clone(),
                            max_memory_mb: Some(res.memory_mb),
                            worker_cap,
                            request_terminate_timeout_sec: None,
                            apache_mpm: Some(settings.apache_mpm),
                            ini_defaults: server_php_ini_defaults(settings, &ver),
                            limited_sites: account_domains
                                .iter()
                                .filter(|d| d.php.version == ver)
                                .filter(|d| {
                                    d.site.as_ref().and_then(|s| s.open_basedir) == Some(true)
                                })
                                .map(|d| d.name.clone())
                                .collect(),
                        };
                        let user = &acc.account.username;
                        let unit = format!("xpanel-php-fpm-{user}-{ver}.service");
                        let socket_unit = unit.replace(".service", ".socket");
                        let instance =
                            render_fpm_pool(&acc.account, &php_cfg, &os_prof, &pool_opts).and_then(
                                |pool| {
                                    Ok((
                                        fpm_instance_dirs(&acc.account, &ver)?,
                                        [pool, render_fpm_master(&acc.account, &ver, &os_prof)?],
                                        fpm_config_test(&acc.account, &ver, &os_prof)?,
                                    ))
                                },
                            );
                        let part = vec![
                            account_config::fpm_pool(user, &ver),
                            account_config::fpm_config(user, &ver),
                            format!("/etc/systemd/system/{unit}"),
                            format!("/etc/systemd/system/{socket_unit}"),
                        ];
                        let Some((dirs, rendered, test)) =
                            failures.rendered(&acc.account, part, instance)
                        else {
                            continue;
                        };
                        ensure_dirs(&mut pre_actions, dirs);
                        let mut pool_inputs: Vec<String> =
                            rendered.iter().map(|f| f.path.clone()).collect();
                        for f in rendered {
                            push_rendered(&mut files, f, "root", user);
                        }
                        tests.push(ConfigTestSpec {
                            name: test.name,
                            argv: test.argv,
                            inputs: pool_inputs.clone(),
                        });
                        if let Some(unit_file) =
                            render_fpm_service_unit(acc, &ver, &os_prof, &host_tuning, &home_roots)
                        {
                            pool_inputs.push(unit_file.path.clone());
                            files.push(unit_file);
                            needs_daemon_reload = true;
                        }
                        files.extend(render_fpm_socket_unit(acc, &ver));
                        if acc.account.status == AccountStatus::Active {
                            post_actions.push(HostAction::Systemd {
                                verb: "enable".to_string(),
                                unit: unit.clone(),
                            });
                            post_actions.push(HostAction::RestartOnChange {
                                unit,
                                inputs: pool_inputs,
                            });
                            post_actions.extend(fpm_paths(user, &ver).iter().map(open_fpm_socket));
                        } else {
                            // The socket first: a visitor would start the pool again.
                            for unit in [socket_unit, unit.clone()] {
                                ends.push(HostAction::Systemd {
                                    verb: "stop".to_string(),
                                    unit,
                                });
                            }
                            ends.push(HostAction::Systemd {
                                verb: "disable".to_string(),
                                unit,
                            });
                        }
                    }
                }
            }
        }

        // MariaDB databases, users, and grants for this account
        let acc_dbs: Vec<_> = snapshot
            .databases
            .iter()
            .filter(|d| {
                d.account_id == acc.account.id && (d.engine.is_empty() || d.engine == "mariadb")
            })
            .collect();
        for db in &acc_dbs {
            let created = os_db::create_database(&db.name, None, None).and_then(|mut sql| {
                // A trashed database keeps its data but loses every grant; the comment marks it.
                sql.extend(os_db::database_trash_comment(
                    &db.name,
                    db.trashed_at.as_deref(),
                )?);
                Ok(sql)
            });
            let part = vec![format!("/var/lib/mysql/{}", db.name)];
            let created = failures.rendered(&acc.account, part, created);
            sql_statements.extend(created.into_iter().flatten());
        }
        let dbs_by_id: BTreeMap<&str, &crate::ports::DatabaseRecord> =
            acc_dbs.iter().map(|d| (d.id.as_str(), *d)).collect();
        for dbu in snapshot.database_users.iter().filter(|u| {
            u.account_id == acc.account.id && (u.engine.is_empty() || u.engine == "mariadb")
        }) {
            if let Some(ref auth_str) = dbu.auth_string {
                let plugin = dbu
                    .auth_plugin
                    .as_deref()
                    .unwrap_or("mysql_native_password");
                for want in crate::mariadb_grants::desired(acc, dbu, &dbs_by_id, &db_quota_locks) {
                    // CREATE USER IF NOT EXISTS leaves an existing user's password alone, so the
                    // stored hash is set explicitly to make a password change take effect.
                    let user_sql = if plugin == "ed25519" {
                        os_db::ed25519_user(&dbu.name, &want.host, auth_str)
                    } else {
                        os_db::create_user(&dbu.name, &want.host, auth_str, true).and_then(
                            |mut v| {
                                v.extend(os_db::set_user_password(
                                    &dbu.name, &want.host, auth_str, true,
                                )?);
                                Ok(v)
                            },
                        )
                    };
                    // SHOW GRANTS needs the user to exist; a hash that does not render makes none.
                    let part = vec![format!("/var/lib/mysql/mysql/user/{}", dbu.name)];
                    let Some(user_sql) = failures.rendered(&acc.account, part, user_sql) else {
                        continue;
                    };
                    sql_statements.extend(user_sql);
                    grant_sync.push(want);
                }
            }
        }
    }

    let probe_rules: String = probe_folders
        .iter()
        .map(|folder| format!("d {folder} 0711 root root -\n"))
        .collect();
    files.push(root_file(
        ACCOUNT_PROBE_TMPFILES,
        format!("# Generated by xPanel. Manual edits are overwritten.\n{probe_rules}"),
        0o644,
    ));

    // Account cron jobs
    let accounts_by_id: BTreeMap<&str, &AccountRecord> = active_accounts
        .iter()
        .map(|a| (a.account.id.as_str(), *a))
        .collect();
    let mut cron_mail: BTreeMap<&str, Result<Option<(String, CronMail)>>> = BTreeMap::new();
    for cron in &snapshot.cron_jobs {
        let Some(acc_rec) = accounts_by_id.get(cron.account_id.as_str()) else {
            continue;
        };
        let active_cron = cron.enabled
            && acc_rec.account.status == AccountStatus::Active
            && account_setting(state_root, &acc_rec.account, AccountSetting::AwaitsFiles)?
                .is_none();
        let mail = match cron_mail.entry(cron.account_id.as_str()) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(e) => e.insert(saved_cron_mail(state_root, &cron.account_id)),
        };
        let user = &acc_rec.account.username;
        let isolation =
            account_isolation_lines(user, acc_rec.account.uid, &acc_rec.account.home, "", false);
        let input = |mail: &Option<(String, CronMail)>| CronJobInput {
            id: cron.id.clone(),
            schedule: cron.schedule.clone(),
            command: cron.command.clone(),
            enabled: active_cron,
            description: None,
            max_runtime_sec: cron.max_runtime_sec,
            mail: mail.as_ref().map_or(CronMail::Never, |(_, when)| *when),
        };
        let job = mail.as_ref().map_err(Clone::clone).and_then(|mail| {
            let units = render_cron_units(
                &acc_rec.account,
                &input(mail),
                &isolation,
                &bind_guard(None),
                os_prof.systemd_is_current(),
            )?;
            Ok((units, cron_unit_names(user, &cron.id)?))
        });
        let mut part = vec![
            account_config::cron_command(user, &cron.id),
            format!("/etc/systemd/system/xpanel-cron-{user}-{}.", cron.id),
        ];
        if mail.is_err() {
            part.push(account_config::runtime_file(user, CRON_MAIL_FILE));
        }
        if let Some((rendered, names)) = failures.rendered(&acc_rec.account, part, job) {
            ensure_account_dirs(&mut pre_actions, user, Part::Cron);
            for rf in rendered {
                let group = if rf.mode == 0o640 { user } else { "root" };
                push_rendered(&mut files, rf, "root", group);
            }
            needs_daemon_reload = true;
            if active_cron {
                post_actions.push(HostAction::Systemd {
                    verb: "enable".to_string(),
                    unit: names.timer.clone(),
                });
                post_actions.push(HostAction::Systemd {
                    verb: "start".to_string(),
                    unit: names.timer,
                });
            } else {
                ends.push(HostAction::Systemd {
                    verb: "stop".to_string(),
                    unit: names.timer.clone(),
                });
                ends.push(HostAction::Systemd {
                    verb: "disable".to_string(),
                    unit: names.timer,
                });
                // A run of a job that was only switched off goes on to its end.
                if acc_rec.account.status != AccountStatus::Active {
                    ends.push(HostAction::Systemd {
                        verb: "stop".to_string(),
                        unit: names.service,
                    });
                }
            }
        }
    }

    for (account_id, mail) in &cron_mail {
        let (Some(acc_rec), Ok(Some((address, _)))) = (accounts_by_id.get(account_id), mail) else {
            continue;
        };
        let user = &acc_rec.account.username;
        ensure_account_dirs(&mut pre_actions, user, Part::Runtime);
        files.push(root_file(
            account_config::runtime_file(user, CRON_MAIL_FILE),
            format!("MAILTO={address}\n"),
            0o600,
        ));
    }
    // A job that keeps its last unit may still call it.
    if !cron_mail.values().all(|mail| matches!(mail, Ok(None))) {
        ensure_runtime_script_dir(&mut pre_actions);
        for rf in render_cron_notify() {
            push_rendered(&mut files, rf, "root", "root");
        }
    }

    // BoxTrapper, list gates and host tasks; their Sieve compiles run before Dovecot reloads.
    let boxtrapper_execute = match state_root {
        Some(root) => crate::reconciler::append_extended_host_generation(
            root,
            bin_dir,
            snapshot,
            os,
            &mut files,
            &mut pre_actions,
            &mut post_actions,
            &mut needs_daemon_reload,
        )?,
        None => false,
    };

    // Mail, FTP, DNS
    compile_mail_stack(
        snapshot,
        state_root,
        server_settings.as_ref(),
        &os_prof,
        boxtrapper_execute,
        crate::mail_ops::sieve_execute_host_ready(),
        crate::opendkim::can_sign(),
        &mut files,
        &mut pre_actions,
        &mut post_actions,
        &mut tests,
        &network.remote_smtp,
    )?;
    if let Some(root) = state_root {
        compile_system_aliases(root, &mut files, &mut post_actions)?;
    }
    if let Some(ref settings) = server_settings {
        compile_ftp_stack(
            snapshot,
            state_root,
            settings,
            &os_prof,
            role_on("ftp"),
            &mut files,
            &mut post_actions,
        )?;
    }
    compile_file_sharing(state_root, &mut files, &mut pre_actions, &mut post_actions)?;
    if role_on("dns") {
        if let Some(root) = state_root {
            crate::dns_transfer::compile(
                root,
                &os_prof,
                &mut files,
                &mut tests,
                &mut post_actions,
            )?;
        }
        compile_dns_zones(
            snapshot,
            server_settings.as_ref(),
            &ZoneAdditions {
                caldav_names: &all_caldav_names,
                autoconfig_names: &autoconfig_names,
                mail_words: &mail_words,
            },
            &mut files,
            &mut post_actions,
            &mut failures,
        )?;
    }
    // A saved server profile starts or stops PowerDNS; FTP follows it in compile_ftp_stack.
    let dns_unit = os_prof.service_unit(xpanel_os::types::ServiceRole::Powerdns);
    if network.roles.is_some() && crate::mail_policy::service_installed(dns_unit) {
        let verbs = if role_on("dns") {
            ["enable", "start"]
        } else {
            ["stop", "disable"]
        };
        for verb in verbs {
            post_actions.push(HostAction::Systemd {
                verb: verb.to_string(),
                unit: dns_unit.to_string(),
            });
        }
    }

    needs_daemon_reload |= files
        .iter()
        .any(|f| f.path.ends_with("/90-xpanel-order.conf"));
    if needs_daemon_reload {
        post_actions.insert(0, HostAction::SystemdDaemonReload);
    }

    if let Some(ref settings) = server_settings {
        if settings.engine == Engine::Openlitespeed {
            let config = render_ols_server_config(settings, &os_prof, &ols_accounts)?;
            push_rendered(&mut files, config, "root", "root");
            ensure_dirs(&mut pre_actions, vec![ols_memory_dir(&os_prof)]);
            let t = ols_config_test(&os_prof)?;
            tests.push(ConfigTestSpec {
                name: t.name,
                argv: t.argv,
                inputs: Vec::new(),
            });
        }
        let ols = os_prof.service_unit(xpanel_os::types::ServiceRole::Openlitespeed);
        if crate::mail_policy::service_installed(ols) {
            pre_actions.push(HostAction::EnsureDir {
                path: format!("/etc/systemd/system/{ols}.service.d"),
                mode: 0o755,
                owner: "root".to_string(),
                group: "root".to_string(),
            });
            let dropin = crate::web_stack::engine_dropin(&os_prof);
            push_rendered(&mut files, dropin, "root", "root");
        }
        post_actions.extend(web_backend_actions(
            settings.engine,
            &os_prof,
            crate::mail_policy::service_installed,
        ));
        // A graceful reload reuses the parent process's existing scoreboard.
        if settings.engine == Engine::Apache {
            post_actions.push(HostAction::RestartOnChange {
                unit: format!(
                    "{}.service",
                    os_prof.service_unit(xpanel_os::types::ServiceRole::Apache)
                ),
                inputs: vec![crate::web_status::apache_include(&os_prof)],
            });
        }
        let nginx_unit = os_prof.service_unit(xpanel_os::types::ServiceRole::Nginx);
        if !nginx_unit.is_empty() {
            post_actions.push(HostAction::Systemd {
                verb: "enable".to_string(),
                unit: nginx_unit.to_string(),
            });
            post_actions.push(HostAction::Systemd {
                verb: "reload-or-restart".to_string(),
                unit: nginx_unit.to_string(),
            });
        }
    }

    post_actions.extend(ends);

    if !sql_statements.is_empty() {
        post_actions.push(HostAction::Sql {
            engine: "mariadb".to_string(),
            statements: sql_statements,
        });
    }
    if !grant_sync.is_empty() {
        post_actions.push(HostAction::MariadbGrants { users: grant_sync });
    }
    let sites = crate::site_quota::desired(&snapshot.accounts, &snapshot.domains);
    if !sites.is_empty() {
        post_actions.push(HostAction::SiteQuotas { sites });
    }

    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(CompiledGeneration {
        files,
        tests,
        pre_actions,
        post_actions,
        part_failures: failures,
    })
}

#[cfg(test)]
mod mariadb_settings_tests {
    use super::{HostAction, missing_log_folder, render_mariadb_dropin};

    #[test]
    fn the_saved_options_reach_the_server_and_its_log_gets_a_folder() {
        let root = std::env::temp_dir().join(format!("xpanel-sql-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(root.join("server")).unwrap();
        let os = xpanel_os::SupportedOs {
            family: xpanel_core::OsFamily::Debian,
            id: xpanel_os::SupportedOsId::Ubuntu,
            version_id: "24.04".into(),
            major: 24,
            codename: "noble".into(),
        };
        let lines = |saved: &str| {
            std::fs::write(root.join("server/tweak-settings.json"), saved).unwrap();
            let file = render_mariadb_dropin(&os, Some(&root));
            assert_eq!(file.path, "/etc/mysql/mariadb.conf.d/90-xpanel.cnf");
            let ours = ["character_set", "collation", "sql_mode"];
            file.content
                .lines()
                .filter(|l| ours.iter().any(|o| l.starts_with(o)))
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            lines(r#"{"sql.defaultCollation":"latin1_swedish_ci","sql.defaultMode":"0"}"#),
            [
                "character_set_server = latin1",
                "collation_server = latin1_swedish_ci",
                "sql_mode = 0"
            ]
        );
        assert!(lines(r#"{"sql.defaultCollation":""}"#).is_empty());
        let folder = root.join("logs");
        let dropin = format!(
            "slow_query_log = 1\nslow_query_log_file = {}/slow.log\n",
            folder.display()
        );
        let made = missing_log_folder(&dropin, &os);
        assert!(
            matches!(made, Some(HostAction::EnsureDir { path, .. }) if path == folder.display().to_string())
        );
        std::fs::create_dir(&folder).unwrap();
        assert!(missing_log_folder(&dropin, &os).is_none());
        assert!(missing_log_folder("[mysqld]\n", &os).is_none());
        std::fs::remove_dir_all(&root).unwrap();
    }
}

#[cfg(test)]
mod spam_filter_tests {
    use super::{HostAction, RenderedConfigFile, compiled_since, push_spam_store, root_file};
    use xpanel_os::mail_policy::{MARKER, SPAM_STORE_UNIT};

    const CONTROLLER: &str = "/etc/rspamd/local.d/worker-controller.inc";
    const STORE: &str = "/etc/rspamd/local.d/redis.conf";

    fn pushed(
        program: Option<&str>,
        read: impl Fn(&str) -> Option<String>,
    ) -> (Vec<String>, Vec<RenderedConfigFile>, Vec<HostAction>) {
        let (mut rendered, mut files, mut post) = Default::default();
        push_spam_store(program, read, &mut rendered, &mut files, &mut post);
        let own = rendered.files.into_iter().map(|f| f.file.path).collect();
        (own, files, post)
    }

    #[test]
    fn the_filter_gets_its_store_when_the_server_has_the_program() {
        let (own, files, post) = pushed(Some("/usr/bin/valkey-server"), |_| None);
        assert_eq!(own, [CONTROLLER, STORE]);
        assert_eq!(files.len(), 1);
        assert!(files[0].path.ends_with(SPAM_STORE_UNIT));
        assert!(
            files[0]
                .content
                .contains("ExecStart=/usr/bin/valkey-server --port 0")
        );
        assert!(matches!(post[0], HostAction::SystemdDaemonReload));
        assert!(
            matches!(&post[2], HostAction::RestartOnChange { unit, .. } if unit == SPAM_STORE_UNIT)
        );

        let (own, files, post) = pushed(None, |_| None);
        assert_eq!(own, [CONTROLLER]);
        assert!(files.is_empty() && post.is_empty());
    }

    #[test]
    fn a_file_the_administrator_wrote_stays() {
        let (own, files, _) = pushed(Some("/usr/bin/redis-server"), |path| {
            Some(if path == STORE {
                "servers = \"10.0.0.5\";".into()
            } else {
                format!("{MARKER}\nold")
            })
        });
        assert_eq!(own, [CONTROLLER]);
        assert!(files.is_empty());
    }

    #[test]
    fn a_script_is_compiled_again_only_when_it_changed() {
        let dir = crate::test_dir::TestDir::new("xpanel-sieve-kept");
        let path = dir.join("a.sieve").display().to_string();
        let compiled = dir.join("a.svbin").display().to_string();
        let script = |text: &str| root_file(path.clone(), text, 0o640);
        assert!(!compiled_since(&script("keep;"), &compiled));
        std::fs::write(&path, "keep;").unwrap();
        std::fs::write(&compiled, "").unwrap();
        // Without the compiler on this host there is nothing to compare its age with.
        let has_compiler = std::path::Path::new("/usr/bin/sievec").exists();
        assert_eq!(compiled_since(&script("keep;"), &compiled), has_compiler);
        assert!(!compiled_since(&script("discard;"), &compiled));
    }
}

#[cfg(test)]
mod site_mail_tests {
    use super::{SITE_SENDMAIL, push_postfix_managed_blocks, sendmail_property, site_mail_units};

    #[test]
    fn postfix_restarts_when_it_listens_elsewhere_and_reloads_for_the_rest() {
        let dir = crate::test_dir::TestDir::new("xpanel-postfix-verb");
        let mut os_prof = xpanel_os::profile_for_supported_os(&xpanel_os::SupportedOs {
            family: xpanel_core::OsFamily::Rhel,
            id: xpanel_os::SupportedOsId::Rocky,
            version_id: "9".to_owned(),
            major: 9,
            codename: String::new(),
        })
        .unwrap();
        os_prof.paths.postfix_dir = dir.display().to_string();
        let package = "inet_interfaces = localhost\ninet_protocols = all\n";
        std::fs::write(dir.join("main.cf"), package).unwrap();
        std::fs::write(dir.join("master.cf"), "smtp inet n - n - - smtpd\n").unwrap();
        let with = |main: &str, master: &str| {
            let mut files = Vec::new();
            let blocks = Some((main.to_owned(), master.to_owned()));
            let verb = push_postfix_managed_blocks(&os_prof, blocks, &mut files).unwrap();
            files
                .iter()
                .for_each(|file| std::fs::write(&file.path, &file.content).unwrap());
            verb
        };
        let closed = "127.0.0.1:587 inet n - n - - smtpd\n  -o a=1";
        let verb = |main: &str| with(main, closed);
        assert_eq!(verb("myhostname = a.example"), Some("restart"));
        assert_eq!(verb("myhostname = a.example"), None);
        assert_eq!(verb("myhostname = b.example"), Some("reload-or-restart"));
        let policy = "myhostname = b.example\ninet_interfaces = 192.0.2.5";
        assert_eq!(verb(policy), Some("restart"));
        assert_eq!(verb("myhostname = b.example"), Some("restart"));
        // The first trusted certificate opens the port of mail programs to every address.
        let main = "myhostname = b.example";
        let other = closed.replace("a=1", "a=2");
        assert_eq!(with(main, &other), Some("reload-or-restart"));
        let open = closed.replace("127.0.0.1:", "");
        assert_eq!(with(main, &open), Some("restart"));
        assert_eq!(with(main, &open), None);
    }

    #[test]
    fn a_programs_sendmail_is_the_panels_where_the_server_has_a_mail_server() {
        assert_eq!(
            sendmail_property(true).unwrap(),
            "BindReadOnlyPaths=-/opt/xpanel/current/rust/bin/xpanel-sendmail:/usr/sbin/sendmail"
        );
        assert_eq!(sendmail_property(false), None);
    }

    #[test]
    fn the_mail_service_starts_by_its_socket_and_holds_two_capabilities() {
        let [socket, service] = site_mail_units();
        assert_eq!(socket.path, "/etc/systemd/system/xpanel-sendmail.socket");
        assert_eq!(service.path, "/etc/systemd/system/xpanel-sendmail.service");
        for line in [
            &format!(
                "ListenSequentialPacket={}",
                xpanel_host_programs::site_mail::SOCKET
            ),
            "SocketMode=0666",
            "WantedBy=sockets.target",
        ] {
            assert!(socket.content.lines().any(|l| l == line), "{line}");
        }
        let has = |line: &str| service.content.lines().any(|l| l == line);
        assert!(has(&format!("ExecStart={SITE_SENDMAIL} --serve")));
        assert!(has("CapabilityBoundingSet=CAP_SETUID CAP_SETGID"));
        let unit = service.content.split("[Service]").next().unwrap();
        assert!(unit.contains("[Unit]\n") && unit.contains("\nStartLimitIntervalSec=0\n"));
        // Postfix's sendmail takes the group of the mail queue.
        assert!(!service.content.contains("NoNewPrivileges"));
        assert!(!service.content.contains("[Install]"));
    }
}

#[cfg(test)]
mod nat_zone_tests {
    use super::{PartFailures, ZoneAdditions, compile_dns_zones};
    use crate::ports::StateSnapshot;
    use serde_json::json;

    #[test]
    fn a_zone_behind_nat_publishes_the_public_address_of_its_local_one() {
        let snapshot: StateSnapshot = serde_json::from_value(json!({
            "revision": 1,
            "ipPool": [
                { "address": "10.0.0.5", "version": 4, "publicAddress": "203.0.113.5" },
                { "address": "10.0.0.6", "version": 4 }
            ],
            "zones": [{ "id": "z1", "name": "nat.example.test", "serial": 2026121801, "records": [
                { "name": "@", "type": "A", "content": "10.0.0.5", "ttl": 300 },
                { "name": "mail", "type": "A", "content": "10.0.0.6", "ttl": 300 },
                { "name": "@", "type": "TXT", "content": "10.0.0.5", "ttl": 300 }
            ]}]
        }))
        .unwrap();
        let (mut files, mut post) = (Vec::new(), Vec::new());
        let failures = &mut PartFailures::default();
        compile_dns_zones(
            &snapshot,
            None,
            &ZoneAdditions::default(),
            &mut files,
            &mut post,
            failures,
        )
        .unwrap();
        let zone = files
            .iter()
            .find(|f| f.path.ends_with("/nat.example.test.zone"))
            .expect("zone file");
        let a: Vec<&str> = zone
            .content
            .lines()
            .filter(|l| l.contains("\tA\t") || l.contains(" A "))
            .collect();
        assert!(
            a.iter().any(|l| l.ends_with("203.0.113.5")),
            "{}",
            zone.content
        );
        assert!(
            a.iter().any(|l| l.ends_with("10.0.0.6")),
            "{}",
            zone.content
        );
        assert!(
            !a.iter().any(|l| l.ends_with("10.0.0.5")),
            "{}",
            zone.content
        );
        // Only address records are mapped.
        assert!(zone.content.contains("\"10.0.0.5\""), "{}", zone.content);
    }

    #[test]
    fn a_zone_names_the_mail_settings_where_it_says_nothing_of_them() {
        let snapshot: StateSnapshot = serde_json::from_value(json!({
            "revision": 1,
            "ipPool": [{ "address": "10.0.0.5", "version": 4, "publicAddress": "203.0.113.5" }],
            "zones": [{ "id": "z1", "name": "a.test", "serial": 2026122801, "records": [
                { "name": "autodiscover", "type": "CNAME", "content": "mail.other.test.", "ttl": 300 }
            ]}]
        }))
        .unwrap();
        let name = |label: &str| {
            let ips = ("10.0.0.5".to_owned(), Some("2001:db8::5".to_owned()));
            (format!("{label}.a.test"), ips)
        };
        let names = [name("autoconfig"), name("autodiscover")];
        let (mut files, mut post) = (Vec::new(), Vec::new());
        let failures = &mut PartFailures::default();
        compile_dns_zones(
            &snapshot,
            None,
            &ZoneAdditions {
                autoconfig_names: &names,
                ..Default::default()
            },
            &mut files,
            &mut post,
            failures,
        )
        .unwrap();
        let zone = files.iter().find(|f| f.path.ends_with("/a.test.zone"));
        let zone = &zone.expect("zone file").content;
        let of = |label: &str| -> Vec<&str> {
            let lines = zone.lines().filter(|l| l.starts_with(label));
            lines.filter_map(|l| l.split_whitespace().last()).collect()
        };
        assert_eq!(of("autoconfig"), ["203.0.113.5", "2001:db8::5"], "{zone}");
        assert_eq!(of("autodiscover"), ["mail.other.test."], "{zone}");
    }
}

#[cfg(test)]
mod webdisk_tests {
    use super::{Certificate, compile_account_dav, to_os_domain};
    use serde_json::json;

    /// The Web Disk service answers 502 to a rename whose target names another scheme or port than
    /// its own socket; nginx hands it the path when the target is on the host the client asked for.
    #[test]
    fn a_rename_reaches_web_disk_as_a_path() {
        let acc = crate::account_runtime::tests::account();
        let domain = to_os_domain(
            &serde_json::from_value(json!({
                "id": "d1", "accountId": acc.account.id, "name": "alice.example.test",
                "kind": "primary", "docRoot": "/home/alice/public_html", "siteType": "php"
            }))
            .unwrap(),
        );
        let cert = Certificate {
            id: "c1".into(),
            account_id: None,
            names: vec!["alice.example.test".into()],
            source: xpanel_os::types::CertificateSource::Upload,
            challenge: None,
            not_after: "2099-01-01T00:00:00.000Z".into(),
            auto_renew: false,
        };
        let os = xpanel_os::SupportedOs {
            family: xpanel_core::OsFamily::Debian,
            id: xpanel_os::SupportedOsId::Ubuntu,
            version_id: "24.04".into(),
            major: 24,
            codename: "noble".into(),
        };
        let mut files = Vec::new();
        compile_account_dav(
            &acc,
            &[domain],
            &[],
            &[cert],
            &xpanel_os::profile_for_supported_os(&os).unwrap(),
            Some("srv.example.test"),
            &[],
            &Default::default(),
            &mut files,
            &mut Vec::new(),
            &mut Vec::new(),
        );
        let content = |end: &str| {
            let file = files.iter().find(|f| f.path.ends_with(end)).unwrap();
            file.content.clone()
        };
        assert!(
            content("/xpanel-dav.conf")
                .contains("map \"$http_host|$http_destination\" $xpanel_webdisk_destination {")
        );
        assert!(
            content("/alice/nginx/dav.conf")
                .contains("proxy_set_header Destination $xpanel_webdisk_destination;")
        );
    }
}

#[cfg(test)]
mod ping_tests {
    use serde_json::json;

    fn input_chain(enabled: bool, block_ping: bool) -> String {
        let snapshot: crate::ports::StateSnapshot = serde_json::from_value(json!({
            "server": { "settings": {
                "hostname": "srv.example.test", "nameservers": ["ns1.example.test"],
                "adminEmail": null, "engine": "apache", "apacheMpm": "itk",
                "panelPort": 2087, "sshPort": 22, "backendPort": 8080, "backendTlsPort": 8443
            }},
            "firewall": { "enabled": enabled, "blockPing": block_ping, "prefixLists": [], "rules": [{
                "id": "no-ping", "kind": "icmp", "action": "drop", "protocol": null, "port": null,
                "source": "198.51.100.0/24", "forwardTo": null, "list": null,
                "comment": "", "enabled": true
            }]}
        }))
        .unwrap();
        let os = xpanel_os::SupportedOs {
            family: xpanel_core::OsFamily::Debian,
            id: xpanel_os::SupportedOsId::Ubuntu,
            version_id: "24.04".to_string(),
            major: 24,
            codename: "noble".to_string(),
        };
        let flood = xpanel_state::types::SecFloodPolicy {
            enabled: true,
            network_reviewed: true,
            ping_per_second: Some(25),
            ..Default::default()
        };
        let (nft, _) = super::render_nftables_file(
            &snapshot,
            &super::to_os_server_settings(&snapshot.server.as_ref().unwrap().settings),
            &xpanel_os::profile_for_supported_os(&os).unwrap(),
            &[],
            &crate::firewall_plan::PanelPorts {
                admin: [2087].into(),
                panel: [2083].into(),
                webmail: [2096].into(),
            },
            &flood,
            &[],
            Default::default(),
            &Default::default(),
            &Default::default(),
        )
        .unwrap();
        nft.content
    }

    #[test]
    fn a_firewall_that_does_not_block_ping_answers_it_within_the_limit_and_the_rules() {
        let c = input_chain(true, false);
        let body = |chain: &str| {
            let after = c.split(&format!("chain {chain} {{")).nth(1).unwrap();
            &after[..after.find("\n  }").unwrap()]
        };
        let input = body("input");
        let at = |line: &str| {
            input
                .find(line)
                .unwrap_or_else(|| panic!("{line}: {input}"))
        };
        for (family, echo) in [("ip", "icmp"), ("ip6", "icmpv6")] {
            assert!(
                body("packets").contains(&format!(
                    "{echo} type echo-request update @xp_echo_{family} "
                )),
                "{c}"
            );
            assert!(at("jump packets") < at(&format!("{echo} type echo-request accept")));
        }
        assert!(
            at("ip saddr 198.51.100.0/24 icmp type echo-request goto refuse_blocked")
                < at("icmp type echo-request accept"),
            "{c}"
        );

        // Blocked ping, and a firewall that is off and drops nothing, need no accept.
        assert!(!input_chain(true, true).contains("echo-request accept"));
        assert!(!input_chain(false, false).contains("echo-request accept"));
    }
}

#[cfg(test)]
mod dav_tests {
    use super::DAV_LAUNCHER_SCRIPT;
    use serde_json::{Value, json};

    /// The store page as the launcher makes it, without its socket.
    #[test]
    fn a_store_page_takes_the_text_of_files_and_waits_for_no_pipe() {
        let dir = crate::test_dir::TestDir::new("xpanel-dav");
        let root = dir.join("collection-root/main");
        for name in ["huge", "pipe", "work"] {
            std::fs::create_dir_all(root.join(name)).unwrap();
        }
        let props = |name: &str| root.join(name).join(".Radicale.props");
        let own = json!({ "tag": "VCALENDAR", "x": [0, 0], "D:displayname": "Work" });
        std::fs::write(props("work"), own.to_string()).unwrap();
        std::fs::write(root.join("work/a.ics"), "BEGIN").unwrap();
        std::fs::write(
            props("huge"),
            format!("{{\"tag\":\"{}\"}}", "x".repeat(300_000)),
        )
        .unwrap();
        let mode = nix::sys::stat::Mode::from_bits_truncate(0o600);
        nix::unistd::mkfifo(&props("pipe"), mode).unwrap();
        nix::unistd::mkfifo(&root.join("work/b.ics"), mode).unwrap();

        let functions = DAV_LAUNCHER_SCRIPT.split("\nclass Handler").next().unwrap();
        let script = format!("{functions}\nprint(json.dumps(store_page('main', ['', '', ''])))\n");
        let run = std::process::Command::new("timeout")
            .args(["20", "python3", "-I", "-c", &script, "config"])
            .arg(dir.as_os_str())
            .arg("60")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&run.stderr);
        assert!(run.status.success(), "{said}");
        let page: Value = serde_json::from_slice(&run.stdout).unwrap();
        assert_eq!(
            page["collections"],
            json!([{
                "owner": "main", "name": "work",
                "props": { "tag": "VCALENDAR", "D:displayname": "Work" },
                "items": [{ "href": "a.ics", "text": "BEGIN" }],
            }])
        );
    }
}

#[cfg(test)]
mod ftp_tests {
    use super::{
        PURE_FTPD_PASSWD_FILE, compile_ftp_stack, compile_full_generation, skip_absent_ftp,
        to_os_server_settings,
    };
    use crate::executor::HostAction;
    use crate::ports::StateSnapshot;
    use serde_json::json;
    use xpanel_core::{AccountStatus, OsFamily};
    use xpanel_os::{SupportedOs, SupportedOsId};

    #[test]
    fn the_second_name_of_an_ftp_login_has_the_same_line_and_goes_with_it() {
        let account = crate::account_runtime::tests::account();
        let mut snapshot: StateSnapshot = serde_json::from_value(json!({
            "revision": 1,
            "server": { "settings": {
                "hostname": "srv.example.test", "engine": "apache", "apacheMpm": "itk",
                "panelPort": 2087, "sshPort": 22, "backendPort": 8080, "backendTlsPort": 8443
            }},
            "serviceUsers": [{
                "id": "s1", "accountId": account.account.id, "login": "alice@alice.example.test",
                "services": { "email": false, "ftp": true, "webdisk": false }, "ftpDir": "",
                "ftpLogin": "alice", "passwordHash": "{SHA512-CRYPT}$6$s$h",
            }],
        }))
        .unwrap();
        snapshot.accounts.push(account);
        let os = xpanel_os::profile_for_supported_os(&SupportedOs {
            family: OsFamily::Debian,
            id: SupportedOsId::Ubuntu,
            version_id: "24.04".to_owned(),
            major: 24,
            codename: "noble".to_owned(),
        })
        .unwrap();
        let settings = to_os_server_settings(&snapshot.server.as_ref().unwrap().settings);
        let passwd = |snapshot: &StateSnapshot| {
            let mut files = Vec::new();
            compile_ftp_stack(
                snapshot,
                None,
                &settings,
                &os,
                true,
                &mut files,
                &mut Vec::new(),
            )
            .unwrap();
            let file = files.into_iter().find(|f| f.path == PURE_FTPD_PASSWD_FILE);
            file.unwrap().content
        };
        let line =
            |name: &str, hash: &str| format!("{name}:{hash}:1001:1001::/home/alice::::::::::::\n");
        let both = |hash: &str| line("alice@alice.example.test", hash) + &line("alice", hash);
        assert_eq!(passwd(&snapshot), both("$6$s$h"));
        snapshot.accounts[0].account.status = AccountStatus::Suspended;
        assert_eq!(passwd(&snapshot), both("*"));
        snapshot.accounts[0].account.status = AccountStatus::Active;
        snapshot.service_users[0].ftp_login = None;
        assert_eq!(
            passwd(&snapshot),
            line("alice@alice.example.test", "$6$s$h")
        );
        snapshot.service_users.clear();
        assert_eq!(passwd(&snapshot), "");
    }

    /// A server installed without FTP saves its settings and creates accounts like any other.
    #[test]
    fn a_server_without_ftp_runs_none_of_its_steps() {
        let snapshot: StateSnapshot = serde_json::from_value(json!({
            "revision": 1,
            "server": { "settings": {
                "hostname": "srv.example.test", "engine": "apache", "apacheMpm": "itk",
                "panelPort": 2087, "sshPort": 22, "backendPort": 8080, "backendTlsPort": 8443
            }}
        }))
        .unwrap();
        for (family, id, version, codename) in [
            (OsFamily::Debian, SupportedOsId::Ubuntu, "24.04", "noble"),
            (OsFamily::Rhel, SupportedOsId::Rocky, "9.9", ""),
        ] {
            let os = SupportedOs {
                family,
                id,
                version_id: version.to_string(),
                major: version.split('.').next().unwrap().parse().unwrap(),
                codename: codename.to_string(),
            };
            let all = compile_full_generation(&snapshot, &os, None, None)
                .unwrap()
                .post_actions;
            // Removing a file that is not there does nothing; a program or a unit must exist.
            let needs_ftp = |a: &&HostAction| {
                let step = serde_json::to_string(a).unwrap();
                !matches!(a, HostAction::RemovePath { .. })
                    && (step.contains("pure-pw") || step.contains("pure-ftpd"))
            };
            assert!(all.iter().filter(needs_ftp).count() >= 4, "{all:?}");

            let mut kept = all.clone();
            skip_absent_ftp(&mut kept, &os, |_| true).unwrap();
            assert_eq!(kept.len(), all.len());

            skip_absent_ftp(&mut kept, &os, |unit| unit != "pure-ftpd").unwrap();
            assert_eq!(kept.iter().find(needs_ftp), None);
            let others = all.iter().filter(|a| !needs_ftp(a)).count();
            assert_eq!(kept.len(), others);
        }
    }
}

#[cfg(test)]
mod moved_tests {
    use super::parse_moved;
    use serde_json::json;

    #[test]
    fn a_live_transfer_mark_is_exact_and_names_a_routable_address() {
        let mark = |ipv4: serde_json::Value| json!({ "version": 1, "ipv4": ipv4, "hostname": "dest.example.test", "movedAt": "2026-12-17T00:00:00.000Z" });
        assert_eq!(parse_moved(&mark(json!(null))), Some(None));
        assert_eq!(
            parse_moved(&mark(json!("192.0.2.10"))),
            Some(Some("192.0.2.10".to_owned()))
        );
        for bad in [
            json!("127.0.0.1"),
            json!("0.0.0.0"),
            json!("192.0.2.1/24"),
            json!(7),
        ] {
            assert_eq!(parse_moved(&mark(bad.clone())), None, "{bad}");
        }
        let mut extra = mark(json!(null));
        extra["proxy"] = json!(true);
        assert_eq!(parse_moved(&extra), None);
    }
}

#[cfg(test)]
mod log_and_itk_tests {
    use super::{
        cloud_init_hosts_template, home_roots, hosts_line_moved, hosts_template_content,
        itk_mpm_options, render_hosts_content, render_logrotate_file, with_hosts_line,
        with_php_lookup_answered,
    };
    use crate::ports::IpPoolEntry;
    use xpanel_core::Engine;
    use xpanel_core::OsFamily;

    #[test]
    fn itk_range_admits_apache_run_ids_and_every_account_but_never_root() {
        // Debian www-data, EL apache: both sit below the account ids.
        for run in [33, 48] {
            let o = itk_mpm_options(Some((run, run)));
            assert_eq!(o.uid_range, Some((run, 60_000)));
            assert_eq!(o.gid_range, Some((run, 60_000)));
        }
        let o = itk_mpm_options(Some((33, 1001)));
        assert_eq!(
            (o.uid_range, o.gid_range),
            (Some((33, 60_000)), Some((1001, 60_000)))
        );
        let o = itk_mpm_options(None);
        assert_eq!((o.uid_range, o.gid_range), (None, None));
    }

    #[test]
    fn the_dav_log_drops_query_strings() {
        // The default `combined` format writes the request line with its query string.
        let src = include_str!("compiler.rs");
        assert_eq!(
            src.matches(concat!("access_log {DAV_ACCESS_LOG}", ";"))
                .count(),
            0
        );
        assert_eq!(
            src.matches(concat!("access_log {DAV_ACCESS_LOG} ", "xpanel_panel;"))
                .count(),
            2
        );
    }

    #[test]
    fn apache_logs_reload_the_os_profiles_apache_unit() {
        for unit in ["apache2", "httpd"] {
            let file = render_logrotate_file(Engine::Apache, unit, &[]);
            let reload =
                format!("/usr/bin/systemctl reload {unit}.service >/dev/null 2>&1 || true\n");
            assert!(file.content.contains(&reload), "{}", file.content);
        }
    }

    #[test]
    fn a_php_start_waits_for_no_name_server() {
        let own = "127.0.0.1 localhost\n";
        let answered = with_php_lookup_answered(own, OsFamily::Debian);
        assert_eq!(answered, format!("{own}0.0.0.0 telemetry.sury.org\n"));
        assert_eq!(
            with_php_lookup_answered(&answered, OsFamily::Debian),
            answered
        );
        assert_eq!(with_php_lookup_answered(own, OsFamily::Rhel), own);
    }

    #[test]
    fn the_servers_hosts_line_also_goes_into_the_template_cloud_init_rewrites_the_file_from() {
        let line = "203.0.113.7 panel.example.test panel";
        let written = "# Your system has configured 'manage_etc_hosts' as True.\n\
# a.) make changes to the master file in /etc/cloud/templates/hosts.redhat.tmpl\n\
# b.) change or remove the value of 'manage_etc_hosts' in\n\
#     /etc/cloud/cloud.cfg or cloud-config from user-data\n\
#\n\
127.0.0.1 vm-1 vm-1\n\
::1 localhost6\n\n";
        assert_eq!(
            cloud_init_hosts_template(written),
            Some("/etc/cloud/templates/hosts.redhat.tmpl")
        );
        // A path anywhere else, or a line that is not part of the opening comment, names nothing.
        assert_eq!(cloud_init_hosts_template("127.0.0.1 localhost\n"), None);
        assert_eq!(
            cloud_init_hosts_template("# see /etc/cloud/templates/../hosts.redhat.tmpl\n"),
            None
        );
        assert_eq!(
            cloud_init_hosts_template(
                "127.0.0.1 localhost\n# /etc/cloud/templates/hosts.redhat.tmpl\n"
            ),
            None
        );

        let template = "## template:jinja\n127.0.0.1 {{fqdn}} {{hostname}}\n::1 localhost6\n\n";
        let kept = with_hosts_line(template, "panel.example.test", line);
        assert_eq!(
            kept,
            format!(
                "## template:jinja\n127.0.0.1 {{{{fqdn}}}} {{{{hostname}}}}\n::1 localhost6\n{line}\n"
            )
        );
        // Written once: the file and the template stay as they are afterwards.
        assert_eq!(with_hosts_line(&kept, "panel.example.test", line), kept);
        // The server's primary address changed: our line follows, a line of anyone else stays.
        let pool: Vec<IpPoolEntry> = serde_json::from_value(serde_json::json!([
            { "address": "203.0.113.18", "version": 4 },
            { "address": line.split(' ').next().unwrap(), "version": 4, "isPrimary": true },
        ]))
        .unwrap();
        let names = line.split_once(' ').unwrap().1;
        let before = format!("203.0.113.18 {names}\n10.0.0.5 {names}\n203.0.113.18 other\n");
        assert_eq!(
            hosts_line_moved(&before, line, &pool),
            format!("{line}\n10.0.0.5 {names}\n203.0.113.18 other\n")
        );
        // The template follows the file: no line where cloud-init's own line names the server.
        let named = "127.0.0.1 panel.example.test panel\n";
        assert_eq!(
            hosts_template_content(template, named, "panel.example.test", line),
            template
        );
        assert_eq!(
            hosts_template_content(
                template,
                &format!("{named}{line}\n"),
                "panel.example.test",
                line
            ),
            kept
        );
        let hosts = render_hosts_content(Some(written), "panel.example.test", line);
        assert!(
            hosts.ends_with(&format!("::1 localhost6\n{line}\n")),
            "{hosts}"
        );
        assert_eq!(
            render_hosts_content(Some(&hosts), "panel.example.test", line),
            hosts
        );
        assert!(
            render_hosts_content(None, "panel.example.test", line).ends_with(&format!("{line}\n"))
        );
    }

    #[test]
    fn logrotate_owns_the_server_level_nginx_logs_and_reopens_nginx() {
        let file = render_logrotate_file(Engine::Openlitespeed, "apache2", &[]);
        let block = file
            .content
            .lines()
            .find(|l| l.starts_with("/var/log/xpanel/accounts/*/nginx/*.error.log "))
            .expect("nginx block");
        for path in [
            "/var/log/xpanel/nginx/error.log",
            "/var/log/xpanel/nginx/access.log",
            "/var/log/xpanel/nginx/default.access.log",
        ] {
            assert!(block.split_whitespace().any(|p| p == path), "{block}");
        }
        // Site access logs stay with the agent's rotation, which counts their traffic first.
        assert!(!file.content.contains("*.access.log"));
        assert!(file.content.contains("--signal=USR1 nginx.service"));
    }

    #[test]
    fn an_ftp_view_has_the_unit_name_systemd_gives_its_place() {
        let view = super::ftp_view("/srv/my-sites", true);
        assert_eq!(view.place, "/run/xpanelftp/rw/srv+my-sites");
        // systemd-escape -p --suffix=mount /run/xpanelftp/rw/srv+my-sites
        assert_eq!(view.unit, r"run-xpanelftp-rw-srv\x2bmy\x2dsites.mount");
    }

    #[test]
    fn each_accounts_php_fpm_logs_live_and_rotate_as_the_account_in_its_log_folder() {
        let snapshot: crate::ports::StateSnapshot =
            serde_json::from_value(serde_json::json!({ "accounts": [{
                "id": "acc1", "username": "alice", "uid": 2001, "gid": 2001, "home": "/home/alice",
                "primaryDomain": "a.test", "planId": "p", "ownerId": null, "status": "active",
                "suspendReason": null, "contactEmail": "a@a.test", "ipv4": "192.0.2.1",
                "shell": "none", "createdAt": "2026-12-01T00:00:00Z"
            }]}))
            .unwrap();
        let accounts: Vec<_> = snapshot.accounts.iter().collect();
        let file = render_logrotate_file(Engine::Apache, "apache2", &accounts);
        assert!(
            file.content
                .contains("/var/log/xpanel/accounts/alice/php-fpm/*.log {\nsu alice alice\n")
        );
        assert!(!file.content.contains("/var/log/xpanel/php-fpm"));

        let os = xpanel_os::SupportedOs {
            family: xpanel_core::OsFamily::Debian,
            id: xpanel_os::SupportedOsId::Ubuntu,
            version_id: "24.04".to_string(),
            major: 24,
            codename: "noble".to_string(),
        };
        let profile = xpanel_os::profiles::profile_for_supported_os(&os).unwrap();
        let unit = super::render_fpm_service_unit(
            accounts[0],
            "8.3",
            &profile,
            &xpanel_os::HostTuning {
                opcache_memory_mib: Some(64),
                ..Default::default()
            },
            &home_roots(&accounts),
        )
        .unwrap();
        assert!(unit.content.contains(
            "/usr/sbin/php-fpm8.3 -d opcache.memory_consumption=64 --nodaemonize --fpm-config "
        ));
        assert!(
            unit.content
                .contains("\nLogsDirectory=xpanel/accounts/alice/php-fpm\n")
        );
        assert!(
            unit.content
                .contains("\nReadWritePaths=/home/alice /var/log/xpanel/accounts/alice/php-fpm\n")
        );

        // systemd holds the socket and hands it over; a stop lets the running pages end first.
        for line in [
            "Wants=xpanel-php-fpm-alice-8.3.socket",
            "After=network.target xpanel-php-fpm-alice-8.3.socket",
            // A few changes in ten seconds would end the pool and its socket; RestartSec holds a loop back.
            "StartLimitIntervalSec=0",
            "Environment=FPM_SOCKETS=/run/xpanel-fpm/alice-8.3/php-fpm.sock=3",
            "KillMode=mixed",
            "KillSignal=SIGQUIT",
            "TimeoutStopSec=15s",
        ] {
            assert!(unit.content.contains(&format!("\n{line}\n")), "{line}");
        }
        // It would take the socket's folder away on every stop.
        assert!(!unit.content.contains("RuntimeDirectory="));
        let socket = super::render_fpm_socket_unit(accounts[0], "8.3").unwrap();
        assert_eq!(
            socket.path,
            "/etc/systemd/system/xpanel-php-fpm-alice-8.3.socket"
        );
        assert!(socket.content.ends_with(
            "[Socket]\nListenStream=/run/xpanel-fpm/alice-8.3/php-fpm.sock\nSocketUser=alice\n\
             SocketGroup=alice\nSocketMode=0660\nDirectoryMode=0755\nBacklog=511\n"
        ));
    }

    #[test]
    fn a_php_pool_sees_its_own_part_of_the_panels_folders_and_of_every_home_root() {
        let account = |user: &str, home: &str| {
            serde_json::json!({
                "id": user, "username": user, "uid": 2001, "gid": 2001, "home": home,
                "primaryDomain": "a.test", "planId": "p", "ownerId": null, "status": "active",
                "suspendReason": null, "contactEmail": "a@a.test", "ipv4": "192.0.2.1",
                "shell": "none", "createdAt": "2026-12-01T00:00:00Z"
            })
        };
        let snapshot: crate::ports::StateSnapshot =
            serde_json::from_value(serde_json::json!({ "accounts": [
                account("alice", "/home/alice"), account("bob", "/home2/bob"),
                account("carol", "/home2/carol"), account("dave", "/home3/dave"),
            ]}))
            .unwrap();
        let accounts: Vec<_> = snapshot.accounts.iter().collect();
        let roots = home_roots(&accounts);
        assert_eq!(roots, ["/home2", "/home3"].map(str::to_owned).into());
        let os = xpanel_os::SupportedOs {
            family: xpanel_core::OsFamily::Rhel,
            id: xpanel_os::SupportedOsId::Rocky,
            version_id: "8.10".to_string(),
            major: 8,
            codename: String::new(),
        };
        let profile = xpanel_os::profiles::profile_for_supported_os(&os).unwrap();
        for (acc, user) in accounts.iter().zip(["alice", "bob"]) {
            let unit = super::render_fpm_service_unit(
                acc,
                "8.3",
                &profile,
                &xpanel_os::HostTuning::default(),
                &roots,
            )
            .unwrap();
            let values = |key: &str| -> Vec<&str> {
                (unit.content.lines())
                    .filter_map(|l| l.strip_prefix(key))
                    .flat_map(str::split_whitespace)
                    .collect()
            };
            assert_eq!(values("ProtectHome="), ["tmpfs"]);
            assert_eq!(
                values("TemporaryFileSystem="),
                [
                    "/etc/xpanel:ro",
                    "/etc/xpanel/accounts:ro",
                    &format!("/etc/xpanel/accounts/{user}:ro"),
                    "/var/lib/xpanel:ro",
                    "/var/log/xpanel:ro",
                    "/var/log/xpanel/accounts:ro",
                    &format!("/var/log/xpanel/accounts/{user}:ro"),
                    "/home2:ro",
                    "/home3:ro"
                ]
            );
            assert_eq!(
                values("BindPaths="),
                [
                    acc.account.home.clone(),
                    format!("/var/log/xpanel/accounts/{user}/php-fpm")
                ]
            );
            assert_eq!(
                values("BindReadOnlyPaths="),
                [format!("/etc/xpanel/accounts/{user}/php-fpm")]
            );
        }
    }
}

#[cfg(test)]
mod php_command_tests {
    use super::*;

    #[test]
    fn a_socket_beside_postfix_starts_with_the_rules_it_needs() {
        let start = |verb: &str, unit: &str| {
            starts_mail_socket(&HostAction::Systemd {
                verb: verb.to_owned(),
                unit: unit.to_owned(),
            })
        };
        for service in [FOOTER_SERVICE, MAIL_TLS_SERVICE] {
            let [socket, _] = postfix_service_units(&service);
            let unit = socket.path.rsplit('/').next().unwrap();
            assert!(start("start", unit) && !start("stop", unit));
        }
        assert!(!start("start", "postfix.service"));
    }

    #[test]
    fn php_is_the_default_version_unless_someone_has_their_own() {
        let dir = crate::test_dir::TestDir::new("xpanel-php-command");
        let at = dir.join("php");
        let command = |system: &str, version: Option<&str>| {
            let os = xpanel_os::profiles::profile_for_raw(system).unwrap();
            php_command(&os, version, &at)
        };
        let el =
            "ID=almalinux\nVERSION_ID=\"9.6\"\nVERSION_CODENAME=\nPRETTY_NAME=\"AlmaLinux 9.6\"\n";
        let debian =
            "ID=debian\nVERSION_ID=\"12\"\nVERSION_CODENAME=bookworm\nPRETTY_NAME=\"Debian 12\"\n";
        let made = command(el, Some("8.3")).unwrap();
        assert_eq!((made.path.as_str(), made.mode), (PHP_COMMAND, 0o755));
        let run = "\nexec /opt/remi/php83/root/usr/bin/php \"$@\"\n";
        assert!(made.content.ends_with(run), "{}", made.content);
        assert!(command(el, None).is_none());
        let made = command(debian, Some("8.3")).unwrap();
        let run = "\nexec /usr/bin/php8.3 \"$@\"\n";
        assert!(made.content.ends_with(run), "{}", made.content);
        fs::write(&at, &made.content).unwrap();
        assert!(command(el, Some("8.4")).is_some());
        fs::write(&at, "#!/bin/sh\nexec /opt/own/php \"$@\"\n").unwrap();
        assert!(command(el, Some("8.4")).is_none());
        // Also a link to nothing, or to what xPanel wrote.
        let ours = dir.join("ours");
        fs::write(&ours, &made.content).unwrap();
        for target in [ours, dir.join("nothing")] {
            fs::remove_file(&at).unwrap();
            std::os::unix::fs::symlink(&target, &at).unwrap();
            assert!(command(el, Some("8.4")).is_none(), "{target:?}");
        }
    }
}
