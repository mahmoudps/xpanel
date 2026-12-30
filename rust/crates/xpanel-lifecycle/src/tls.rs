//! Management TLS issuance, activation, ingress rendering, and renewal.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::net::{IpAddr, ToSocketAddrs};

use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use xpanel_core::validation::is_public_ip;

use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg};
use nix::unistd::{Group, geteuid};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use xpanel_os::NginxHttp2Style;
use xpanel_os::pages::{PERMISSIONS_POLICY, nginx_error_pages, nginx_page_server};
use xpanel_os::web::{DEFAULT_TLS_CERT, DEFAULT_TLS_KEY, pair_intact};

use crate::error::{LifecycleError, Result};
use crate::trust::{
    Pin, remove_atomic_if_exists, verify_trusted_dir, verify_trusted_file, write_atomic_file,
};

pub const ACME_DIRECTORY: &str = "https://acme-v02.api.letsencrypt.org/directory";
pub const MANAGED_MARKER: &str = xpanel_os::web::MANAGEMENT_MANAGED_MARKER;
pub const DEFAULT_PROGRAM_ROOT: &str = "/opt/xpanel/current";

pub const PATH_CONFIG: &str = "/etc/xpanel/management-tls.json";
pub const PATH_ACCESS: &str = "/etc/xpanel/management-access.json";
pub const PATH_ACCESS_NEXT: &str = "/etc/xpanel/management-access.next.json";
pub const PATH_API_ENV: &str = "/etc/xpanel/api.env";
pub const PATH_SECRET: &str = "/etc/xpanel/ingress.secret";
pub const PATH_STATE: &str = "/var/lib/xpanel-management-tls";
pub const PATH_LOCK: &str = "/var/lib/xpanel-management-tls/lifecycle.lock";
pub const PATH_WEBROOT: &str = "/var/lib/xpanel-management-tls/challenge";
pub const PATH_ACME: &str = "/etc/xpanel/management-acme";
pub const PATH_ACME_WORK: &str = "/var/lib/xpanel-management-tls/acme-work";
pub const PATH_LOGS: &str = "/var/lib/xpanel-management-tls/logs";
pub const PATH_CHALLENGE_CONF: &str = "/etc/nginx/conf.d/xpanel-management-challenge.conf";
pub const PATH_INGRESS_CONF: &str = "/etc/nginx/conf.d/xpanel-management.conf";
pub const PATH_INCLUDE_DIR: &str = "/etc/nginx/xpanel-management";
pub const PATH_INCLUDE_CONF: &str = "/etc/nginx/xpanel-management/ingress-secret.conf";
pub const PATH_TLS_POLICY_CONF: &str = xpanel_os::web::MANAGEMENT_TLS_POLICY_PATH;
pub const PATH_CERTS: &str = "/etc/xpanel/management-certificates";
pub const PATH_STATUS: &str = "/var/lib/xpanel-management-tls/status.json";

const ENTRY_POINTS: [&str; 3] = ["xpanel", "xwhm", "xmail"];
/// The paths of the main name that lead to each of them, as the sites of the server have them.
const PANEL_PATHS: [&str; 3] = ["xpanel|cpanel", "whm", "webmail"];
const RESERVED_PORTS: [u16; 7] = [80, 443, 2078, 2080, 12083, 12087, 12096];
const PACKAGED_CERTBOT_DEFAULTS: [&str; 2] =
    ["max-log-backups = 0", "preconfigured-renewal = True"];
/// The policy of the panels' own pages, without `form-action`: see [`form_targets`]. The live updates
/// name their own address, since not every browser takes `'self'` for a WebSocket too.
const CSP_HEADER: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; font-src 'self'; img-src 'self' data: blob:; connect-src 'self' wss://$host:$server_port; object-src 'none'; base-uri 'none'; frame-ancestors 'self'";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagementTlsConfig {
    pub schema_version: u32,
    pub hostname: String,
    pub addresses: Vec<String>,
    pub accept_acme_terms: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagementAccessPorts {
    pub xpanel: u16,
    pub xwhm: u16,
    pub xmail: u16,
}

impl Default for ManagementAccessPorts {
    fn default() -> Self {
        Self {
            xpanel: 2083,
            xwhm: 2087,
            xmail: 2096,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagementAccessHosts {
    pub xpanel: Option<String>,
    pub xwhm: Option<String>,
    pub xmail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[derive(Default)]
pub struct ManagementAccess {
    pub ports: ManagementAccessPorts,
    pub hosts: ManagementAccessHosts,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagementTlsState {
    pub config: ManagementTlsConfig,
    pub access: Option<ManagementAccess>,
    pub certificate_generation: String,
    pub http2: NginxHttp2Style,
    pub spa_listeners: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagementProfile {
    pub name: String,
    pub host: String,
    /// The name that leads to this panel without a port.
    pub front: String,
    pub port: u16,
    pub backend: u16,
    pub bound: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivationListener {
    pub inode: String,
    pub port: u16,
    pub local_address_hex: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivationProcess {
    pub pid: u32,
    pub parent_pid: u32,
    pub uid: u32,
    pub start_ticks: String,
    pub role: String,
    pub command_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct NginxServiceState {
    load_state: String,
    active_state: String,
    sub_state: String,
    invocation_id: String,
    main_pid: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CertificateMaterial {
    fullchain: Vec<u8>,
    privkey: Vec<u8>,
    generation: String,
    expires_at: String,
    names: Vec<String>,
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

fn now_iso_utc() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_string())
}

fn is_lower_hex_64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_valid_host_label(label: &str) -> bool {
    if label.is_empty() || label.len() > 63 {
        return false;
    }
    let bytes = label.as_bytes();
    let first = bytes[0];
    let last = bytes[bytes.len() - 1];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit())
        || !(last.is_ascii_lowercase() || last.is_ascii_digit())
    {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

pub fn is_valid_hostname(host: &str) -> bool {
    if host.is_empty()
        || host.len() > 248
        || host.to_ascii_lowercase() != host
        || !host.contains('.')
        // No public name ends in a label that starts with a digit; an IPv4 address does.
        || host
            .rsplit('.')
            .next()
            .is_none_or(|l| !l.starts_with(|c: char| c.is_ascii_alphabetic()))
    {
        return false;
    }
    host.split('.').all(is_valid_host_label)
}

/// The address releases up to 0.1.278 asked for and saved. Nothing reads it, and the next write
/// leaves it out.
pub(crate) const SAVED_EMAIL: &str = "acmeEmail";

pub fn validate_management_tls_config(val: &Value) -> Result<ManagementTlsConfig> {
    let obj = val.as_object().ok_or_else(|| {
        LifecycleError::prerequisite(
            "CONFIG_INVALID",
            "management-tls.json must be a JSON object",
        )
    })?;
    let expected_keys = ["acceptAcmeTerms", "addresses", "hostname", "schemaVersion"];
    let unexpected = |k: &String| k != SAVED_EMAIL && !expected_keys.contains(&k.as_str());
    if obj.keys().any(unexpected) || expected_keys.iter().any(|k| !obj.contains_key(*k)) {
        return Err(LifecycleError::prerequisite(
            "ACME_EXPLICIT_CONSENT_REQUIRED",
            "management-tls.json has unexpected or missing keys",
        ));
    }
    if obj.get("schemaVersion").and_then(Value::as_u64) != Some(1)
        || obj.get("acceptAcmeTerms").and_then(Value::as_bool) != Some(true)
    {
        return Err(LifecycleError::prerequisite(
            "ACME_EXPLICIT_CONSENT_REQUIRED",
            "schemaVersion must be 1 and acceptAcmeTerms must be true",
        ));
    }

    let hostname = obj.get("hostname").and_then(Value::as_str).ok_or_else(|| {
        LifecycleError::prerequisite("HOSTNAME_INVALID", "hostname must be a string")
    })?;
    if !is_valid_hostname(hostname) {
        return Err(LifecycleError::prerequisite(
            "HOSTNAME_INVALID",
            format!("invalid management hostname: {hostname}"),
        ));
    }
    if [".invalid", ".localhost", ".local", ".test", ".example"]
        .iter()
        .any(|suffix| hostname.ends_with(suffix))
    {
        return Err(LifecycleError::prerequisite(
            "PUBLIC_HOSTNAME_REQUIRED",
            format!("public management hostname required: {hostname}"),
        ));
    }

    let raw_addrs = obj
        .get("addresses")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            LifecycleError::prerequisite("PUBLIC_ADDRESSES_INVALID", "addresses must be an array")
        })?;
    if raw_addrs.is_empty() || raw_addrs.len() > 4 {
        return Err(LifecycleError::prerequisite(
            "PUBLIC_ADDRESSES_INVALID",
            "addresses must contain 1..=4 IP addresses",
        ));
    }
    let mut addresses = Vec::with_capacity(raw_addrs.len());
    let mut seen = BTreeSet::new();
    for item in raw_addrs {
        let addr = item.as_str().ok_or_else(|| {
            LifecycleError::prerequisite(
                "EXPLICIT_PUBLIC_ADDRESS_REQUIRED",
                "address entry must be a string",
            )
        })?;
        if !seen.insert(addr.to_string()) {
            return Err(LifecycleError::prerequisite(
                "PUBLIC_ADDRESSES_INVALID",
                "duplicate address in management-tls.json",
            ));
        }
        if !is_public_ip(addr) {
            return Err(LifecycleError::prerequisite(
                "EXPLICIT_PUBLIC_ADDRESS_REQUIRED",
                format!("explicit public IP address required, got {addr}"),
            ));
        }
        addresses.push(addr.to_string());
    }

    Ok(ManagementTlsConfig {
        schema_version: 1,
        hostname: hostname.to_string(),
        addresses,
        accept_acme_terms: true,
    })
}

pub fn validate_management_access(val: &Value) -> Result<ManagementAccess> {
    let obj = val.as_object().ok_or_else(|| {
        LifecycleError::prerequisite("ACCESS_INVALID", "management-access.json must be an object")
    })?;
    if obj.get("schemaVersion").and_then(Value::as_u64) != Some(1) {
        return Err(LifecycleError::prerequisite(
            "ACCESS_INVALID",
            "management-access.json schemaVersion must be 1",
        ));
    }
    let ports_obj = obj
        .get("ports")
        .and_then(Value::as_object)
        .ok_or_else(|| LifecycleError::prerequisite("ACCESS_INVALID", "missing access ports"))?;
    let hosts_obj = obj
        .get("hosts")
        .and_then(Value::as_object)
        .ok_or_else(|| LifecycleError::prerequisite("ACCESS_INVALID", "missing access hosts"))?;

    let mut ports_map = BTreeMap::new();
    let mut hosts_map = BTreeMap::new();
    let mut distinct_ports = BTreeSet::new();
    let mut distinct_hosts = BTreeSet::new();

    for name in ENTRY_POINTS {
        let raw_port = ports_obj.get(name).and_then(Value::as_u64).ok_or_else(|| {
            LifecycleError::prerequisite("ACCESS_PORT_INVALID", "invalid access port")
        })?;
        let port = u16::try_from(raw_port)
            .ok()
            .filter(|p| *p >= 1 && !RESERVED_PORTS.contains(p))
            .ok_or_else(|| {
                LifecycleError::prerequisite("ACCESS_PORT_INVALID", "port out of allowed range")
            })?;
        if !distinct_ports.insert(port) {
            return Err(LifecycleError::prerequisite(
                "ACCESS_NOT_DISTINCT",
                "management access ports must be distinct",
            ));
        }
        ports_map.insert(name, port);

        let host_opt = match hosts_obj.get(name) {
            Some(Value::Null) => None,
            Some(Value::String(s)) => {
                if !is_valid_hostname(s) {
                    return Err(LifecycleError::prerequisite(
                        "ACCESS_HOST_INVALID",
                        format!("invalid access host for {name}"),
                    ));
                }
                if !distinct_hosts.insert(s.clone()) {
                    return Err(LifecycleError::prerequisite(
                        "ACCESS_NOT_DISTINCT",
                        "management access hosts must be distinct",
                    ));
                }
                Some(s.clone())
            }
            _ => {
                return Err(LifecycleError::prerequisite(
                    "ACCESS_HOST_INVALID",
                    format!("missing or invalid host for {name}"),
                ));
            }
        };
        hosts_map.insert(name, host_opt);
    }

    Ok(ManagementAccess {
        ports: ManagementAccessPorts {
            xpanel: ports_map["xpanel"],
            xwhm: ports_map["xwhm"],
            xmail: ports_map["xmail"],
        },
        hosts: ManagementAccessHosts {
            xpanel: hosts_map["xpanel"].clone(),
            xwhm: hosts_map["xwhm"].clone(),
            xmail: hosts_map["xmail"].clone(),
        },
    })
}

/// The three panels. They share the server's management name, each on its own port; a panel with a
/// name of its own answers under that one alone. `front` names of the shared panels are the
/// management name and `whm.` and `mail.` before it.
pub fn management_profiles(cfg: &ManagementTlsState) -> Vec<ManagementProfile> {
    let access = cfg.access.clone().unwrap_or_default();
    let ManagementAccess { ports, hosts } = access;
    let main = &cfg.config.hostname;
    let [front, whm, mail] = xpanel_os::web::panel_names(main);
    [
        ("xpanel", hosts.xpanel, front, ports.xpanel, 12083),
        ("xwhm", hosts.xwhm, whm, ports.xwhm, 12087),
        ("xmail", hosts.xmail, mail, ports.xmail, 12096),
    ]
    .into_iter()
    .map(|(name, own, front, port, backend)| ManagementProfile {
        name: name.to_string(),
        bound: own.is_some(),
        front: own.clone().unwrap_or(front),
        host: own.unwrap_or_else(|| main.clone()),
        port,
        backend,
    })
    .collect()
}

/// The address browsers open a panel at.
pub fn management_origin(profile: &ManagementProfile) -> String {
    format!("https://{}:{}", profile.host, profile.port)
}

/// Every name of the panels on the web ports, each with the panel it leads to.
fn front_names(points: &[ManagementProfile]) -> Vec<(&str, &ManagementProfile)> {
    let mut names: Vec<(&str, &ManagementProfile)> = Vec::new();
    let fronts = points.iter().map(|p| (p.front.as_str(), p));
    for (name, point) in fronts.chain(points.iter().map(|p| (p.host.as_str(), p))) {
        if !names.iter().any(|(known, _)| *known == name) {
            names.push((name, point));
        }
    }
    names
}

/// Detect NGINX HTTP/2 syntax style from `nginx -v` or `nginx -V` output (`nginx-http2.mjs`).
pub fn detect_nginx_http2_style(version_output: &str) -> Option<NginxHttp2Style> {
    for line in version_output.lines() {
        let Some(rest) = line.strip_prefix("nginx version: ") else {
            continue;
        };
        let Some((_, ver)) = rest.split_once('/') else {
            continue;
        };
        let ver_token = ver.split_whitespace().next().unwrap_or("");
        let mut parts = ver_token.split('.');
        let major: u32 = parts.next()?.parse().ok()?;
        let minor: u32 = parts.next()?.parse().ok()?;
        let patch_str = parts.next()?;
        let patch_digits: String = patch_str
            .bytes()
            .take_while(|b| b.is_ascii_digit())
            .map(|b| b as char)
            .collect();
        if patch_digits.is_empty() {
            return None;
        }
        let patch: u32 = patch_digits.parse().ok()?;
        if major > 1 || (major == 1 && (minor > 25 || (minor == 25 && patch >= 1))) {
            return Some(NginxHttp2Style::Directive);
        } else {
            return Some(NginxHttp2Style::Listen);
        }
    }
    None
}

fn validate_program_root(program_root: &str) -> Result<String> {
    if !program_root.starts_with('/')
        || program_root.len() > 1024
        || program_root.ends_with('/')
        || program_root.contains("//")
        || !program_root
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'))
        || program_root.split('/').any(|seg| seg == "..")
    {
        return Err(LifecycleError::usage(
            "SPA_ROOT_INVALID",
            format!("invalid program_root for NGINX SPA root: {program_root}"),
        ));
    }
    Ok(format!("{program_root}/apps/ui/dist"))
}

fn format_listen_lines(addresses: &[String], port: u16, options: &str) -> String {
    addresses
        .iter()
        .map(|addr| {
            let formatted = match addr.parse::<IpAddr>() {
                Ok(IpAddr::V6(_)) => format!("[{addr}]"),
                _ => addr.clone(),
            };
            format!("    listen {formatted}:{port} {options};")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn format_shared_listen(addresses: &[String], port: u16, options: &str) -> String {
    let mut lines = vec![format!("    listen {port}{options};")];
    if addresses
        .iter()
        .any(|a| matches!(a.parse::<IpAddr>(), Ok(IpAddr::V6(_))))
    {
        lines.push(format!("    listen [::]:{port}{options};"));
    }
    lines.join("\n")
}

pub fn render_management_challenge(cfg: &ManagementTlsState) -> Result<String> {
    let points = management_profiles(cfg);
    let listen = format_shared_listen(&cfg.config.addresses, 80, "");
    let servers: Vec<String> = front_names(&points)
        .into_iter()
        .map(|(name, point)| {
            format!(
                "server {{\n{listen}\n    server_name {name};\n    if ($host != \"{name}\") {{ return 421; }}\n    location ~ \"^/\\.well-known/acme-challenge/[A-Za-z0-9_-]{{1,128}}$\" {{\n        root {PATH_WEBROOT};\n        default_type text/plain;\n        try_files $uri =404;\n    }}\n    location / {{ return 307 {}$request_uri; }}\n}}\n",
                management_origin(point),
            )
        })
        .collect();
    Ok(format!("{MANAGED_MARKER}{}", servers.join("\n")))
}

/// Where the forms of `point`'s pages may go besides its own address: xWHM hands a sign-in to the other
/// two panels and xPanel to xMail, and both open phpMyAdmin on a port of xPanel's name and phpPgAdmin
/// on one of the management name `main`. xWHM's own name is told to no other panel.
fn form_targets(point: &ManagementProfile, points: &[ManagementProfile], main: &str) -> String {
    let panels: &[&str] = match point.name.as_str() {
        "xwhm" => &["xpanel", "xmail"],
        "xpanel" => &["xpanel", "xmail"],
        _ => return "'self'".to_owned(),
    };
    let named = |p: &&ManagementProfile| panels.contains(&p.name.as_str());
    let hosts: BTreeSet<&str> = std::iter::once(main)
        .chain(points.iter().filter(named).map(|p| p.host.as_str()))
        .collect();
    hosts.iter().fold("'self'".to_owned(), |out, host| {
        format!("{out} https://{host}:*")
    })
}

fn static_security_headers(cache_control: &str, csp: &str, forms: &str) -> String {
    format!(
        "        add_header Cache-Control \"{cache_control}\" always;\n        add_header X-Content-Type-Options nosniff always;\n        add_header Strict-Transport-Security \"max-age=31536000\" always;\n        add_header X-Frame-Options \"SAMEORIGIN\" always;\n        add_header Referrer-Policy \"strict-origin-when-cross-origin\" always;\n        add_header Permissions-Policy \"{PERMISSIONS_POLICY}\" always;\n        add_header Cross-Origin-Opener-Policy \"same-origin\" always;\n        add_header Cross-Origin-Resource-Policy \"same-origin\" always;\n        add_header Content-Security-Policy \"{csp}; form-action {forms};\" always;"
    )
}

fn proxy_directives(backend: u16) -> String {
    format!(
        "        proxy_pass http://127.0.0.1:{backend};\n        include {PATH_INCLUDE_CONF};\n        proxy_http_version 1.1;\n        proxy_set_header Host $http_host;\n        proxy_set_header X-Forwarded-Proto https;\n        proxy_set_header X-Forwarded-For $remote_addr;\n        proxy_set_header X-Real-IP $remote_addr;\n        proxy_set_header Forwarded \"\";\n        proxy_set_header X-Forwarded-Host \"\";\n        proxy_set_header Upgrade $http_upgrade;\n        proxy_set_header Connection $xpanel_management_connection_upgrade;\n        # A change answers when it is applied, which may take minutes; nginx's own default is 60 s.\n        proxy_read_timeout {}s;",
        xpanel_core::protocol::PROXY_APPLY_WAIT_SECS
    )
}

pub fn render_management_nginx(program_root: &str, cfg: &ManagementTlsState) -> Result<String> {
    if !is_lower_hex_64(&cfg.certificate_generation) {
        return Err(LifecycleError::prerequisite(
            "CERTIFICATE_GENERATION_INVALID",
            "certificate_generation must be a 64-character lowercase hex SHA-256 digest",
        ));
    }
    let spa_root = validate_program_root(program_root)?;
    let listeners: BTreeSet<&str> = if cfg.spa_listeners.is_empty() {
        ENTRY_POINTS.iter().copied().collect()
    } else {
        let mut set = BTreeSet::new();
        for name in &cfg.spa_listeners {
            if !ENTRY_POINTS.contains(&name.as_str()) {
                return Err(LifecycleError::usage(
                    "SPA_LISTENER_INVALID",
                    format!("unknown SPA listener: {name}"),
                ));
            }
            set.insert(name.as_str());
        }
        set
    };

    let shared443 = match cfg.http2 {
        NginxHttp2Style::Listen => format_shared_listen(&cfg.config.addresses, 443, " ssl http2"),
        NginxHttp2Style::Directive => {
            format!(
                "{}\n    http2 on;",
                format_shared_listen(&cfg.config.addresses, 443, " ssl")
            )
        }
    };
    let cert_dir = format!("{PATH_CERTS}/{}", cfg.certificate_generation);
    let tls_block = format!(
        "    ssl_certificate {cert_dir}/fullchain.pem;\n    ssl_certificate_key {cert_dir}/privkey.pem;\n    include {PATH_TLS_POLICY_CONF};"
    );

    let mut out = String::from(MANAGED_MARKER);
    out.push_str(
        "map $http_upgrade $xpanel_management_connection_upgrade { default upgrade; '' close; }\n\n",
    );

    let points = management_profiles(cfg);
    // Where a browser may be led next is never kept by it: an administrator can move the panel.
    let pages = format!(
        "    recursive_error_pages on;\n{}",
        nginx_page_server(&spa_root)
    );
    for (name, point) in front_names(&points) {
        // A panel with a name of its own is not told of here.
        let shared = points.iter().zip(PANEL_PATHS).filter(|(p, _)| !p.bound);
        let paths: String = shared
            .filter(|_| name == cfg.config.hostname)
            .map(|(p, path)| {
                let origin = management_origin(p);
                format!("    location ~ ^/(?:{path})(?:/|$) {{ return 307 {origin}/; }}\n")
            })
            .collect();
        out.push_str(&format!(
            "server {{\n{shared443}\n    server_name {name};\n{tls_block}\n{pages}{paths}    location / {{\n        if ($host != \"{name}\") {{ return 421; }}\n        add_header Strict-Transport-Security \"max-age=31536000\" always;\n        return 307 {}$request_uri;\n    }}\n}}\n\n",
            management_origin(point),
        ));
    }
    for (idx, point) in points.iter().enumerate() {
        let listen_port = format_listen_lines(&cfg.config.addresses, point.port, "ssl");
        let origin = management_origin(point);
        // Any other name of this server leads to the panel's one address. A panel with a name of
        // its own is not shown to who does not know it.
        let (elsewhere, plain) = if point.bound {
            (
                "return 403;".to_owned(),
                "=403 /_pages/en/$status.html".to_owned(),
            )
        } else {
            let to = format!("{origin}$request_uri");
            (format!("return 307 {to};"), format!("=307 {to}"))
        };
        out.push_str(&format!(
            "server {{\n{}\n    server_name _;\n{tls_block}\n    error_page 497 {plain};\n{pages}    location / {{ {elsewhere} }}\n}}\n",
            format_listen_lines(&cfg.config.addresses, point.port, "ssl default_server"),
        ));

        let locations = if listeners.contains(point.name.as_str()) {
            let proxy = proxy_directives(point.backend);
            let forms = form_targets(point, &points, &cfg.config.hostname);
            // The pictures of a mail are on other servers; xMail names them only when its reader asks.
            let csp = match point.name.as_str() {
                "xmail" => CSP_HEADER.replace("img-src 'self'", "img-src 'self' https:"),
                _ => CSP_HEADER.to_owned(),
            };
            let assets_headers =
                static_security_headers("public, max-age=31536000, immutable", &csp, &forms);
            let index_headers = static_security_headers("no-store", &csp, &forms);
            // The gate cannot be asked while the panel is stopped or closed by an update.
            let gate_pages = format!(
                "        error_page 500 =503 /_pages/en/$status.html;\n{}",
                nginx_error_pages("        ")
            );
            // Each panel has its own shell, so the title and colours are right before any script
            // runs; a release rolled back to one built before them has only index.html.
            let shell = match point.name.as_str() {
                "xpanel" => "/index.html".to_owned(),
                name => format!("/{name}.html /index.html"),
            };
            format!(
                "    root {spa_root};
    location = /_xpanel_gate {{
        internal;
        proxy_pass http://127.0.0.1:{backend}/api/internal/ingress-gate;
        proxy_pass_request_body off;
        proxy_set_header Content-Length \"\";
        include {PATH_INCLUDE_CONF};
        proxy_set_header Host $http_host;
        proxy_set_header X-Forwarded-Proto https;
        proxy_set_header X-Forwarded-For $remote_addr;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header Forwarded \"\";
        proxy_set_header X-Forwarded-Host \"\";
        proxy_set_header X-Original-URI $request_uri;
        proxy_set_header X-Original-Method $request_method;
    }}
    location @gate_proxy {{
        proxy_pass http://127.0.0.1:{backend};
        include {PATH_INCLUDE_CONF};
        proxy_http_version 1.1;
        proxy_set_header Host $http_host;
        proxy_set_header X-Forwarded-Proto https;
        proxy_set_header X-Forwarded-For $remote_addr;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header Forwarded \"\";
        proxy_set_header X-Forwarded-Host \"\";
        # The gate refuses with an empty answer.
        proxy_intercept_errors on;
    }}
    # The page of the setup program, which is not this server.
    location = /setup.html {{
        return 404;
    }}
    location ^~ /assets/ {{
        auth_request /_xpanel_gate;
        error_page 403 = @gate_proxy;
{gate_pages}        try_files $uri =404;
{assets_headers}
    }}
    location ^~ /fonts/ {{
        auth_request /_xpanel_gate;
        error_page 403 = @gate_proxy;
{gate_pages}        try_files $uri =404;
{assets_headers}
    }}
    location / {{
        auth_request /_xpanel_gate;
        error_page 403 = @gate_proxy;
{gate_pages}        try_files $uri {shell} =404;
{index_headers}
    }}
    location /api/ {{
        auth_request off;
{proxy}
    }}
    # This server's own web servers ask these on the loopback address.
    location ~ ^/api/(?:internal|dav)/ {{
        return 404;
    }}
    location = /login/handoff {{
        auth_request off;
{proxy}
    }}
    # These paths carry a credential, so no access log may keep them.
    location ~ ^/(?:login/temporary|api/account/git/webhook)/ {{
        auth_request off;
        access_log off;
{proxy}
    }}
    # These links carry one too, and the API refuses them with an empty answer.
    location ~ ^/(?:share/|mail/unsubscribe$) {{
        auth_request off;
        access_log off;
        proxy_intercept_errors on;
{proxy}
    }}
    location = /nic/update {{
        auth_request off;
{proxy}
    }}
    location ^~ /hook/ {{
        auth_request off;
{proxy}
    }}
    location ^~ /branding/ {{
        auth_request off;
{proxy}
    }}
    # A page address has no dot: a name with one is a file, and a missing file is a 404.
    location ~ ^/(?!api/).*\\. {{
        auth_request /_xpanel_gate;
        error_page 403 = @gate_proxy;
{gate_pages}        try_files $uri =404;
{index_headers}
    }}",
                backend = point.backend,
            )
        } else {
            let proxy = proxy_directives(point.backend);
            format!(
                "    location / {{\n{proxy}\n    }}\n    # These paths carry a credential, so no access log may keep them.\n    location ~ ^/(?:share|login/temporary|api/account/git/webhook)/ {{\n        access_log off;\n{proxy}\n    }}"
            )
        };

        let main_block = format!(
            "server {{\n{listen_port}\n    server_name {host};\n{tls_block}\n    error_page 497 =307 {origin}$request_uri;\n    # The http block's limit is the largest upload to a site; the panel's own uploads keep theirs.\n    client_max_body_size 128m;\n{pages}    # nginx asks this again for a page of its own, which must not lead away once more.\n    set $called $http_host;\n    if ($uri ~ ^/_pages/) {{ set $called \"{host}:{port}\"; }}\n    if ($called != \"{host}:{port}\") {{ {elsewhere} }}\n    proxy_hide_header X-Content-Type-Options;\n    add_header X-Content-Type-Options nosniff always;\n    add_header Strict-Transport-Security \"max-age=31536000\" always;\n{locations}\n}}\n",
            host = point.host,
            port = point.port,
        );
        out.push_str(&main_block);
        if idx + 1 < points.len() {
            out.push('\n');
        }
    }

    Ok(out)
}

fn read_pinned_bytes(pin: &mut Pin, max_bytes: u64) -> Result<Vec<u8>> {
    pin.file
        .seek(SeekFrom::Start(0))
        .map_err(|e| LifecycleError::io("seek pinned file", e))?;
    let mut buf = Vec::new();
    let mut limited = (&mut pin.file).take(max_bytes + 1);
    limited
        .read_to_end(&mut buf)
        .map_err(|e| LifecycleError::io("read pinned file", e))?;
    if buf.len() as u64 > max_bytes {
        return Err(LifecycleError::prerequisite(
            "UNTRUSTED_FILE",
            "pinned file exceeded size bound",
        ));
    }
    pin.verify()?;
    Ok(buf)
}

fn read_trusted_bytes(path: &Path, max_bytes: u64, exact_mode: Option<u32>) -> Result<Vec<u8>> {
    let mut pin = verify_trusted_file(path, max_bytes, exact_mode, None)?;
    read_pinned_bytes(&mut pin, max_bytes)
}

fn read_ingress_secret_bytes() -> Result<Vec<u8>> {
    let xpanel_gid = Group::from_name("xpanel")
        .ok()
        .flatten()
        .map(|g| g.gid.as_raw());
    let (_, bytes) = crate::trust::verify_trusted_file_with_allowed_gid(
        Path::new(PATH_SECRET),
        128,
        None,
        None,
        xpanel_gid,
    )?;
    Ok(bytes)
}

fn read_trusted_optional(
    path: &Path,
    max_bytes: u64,
    exact_mode: Option<u32>,
) -> Result<Option<Vec<u8>>> {
    if !path.exists() && fs::symlink_metadata(path).is_err() {
        return Ok(None);
    }
    Ok(Some(read_trusted_bytes(path, max_bytes, exact_mode)?))
}

fn ensure_root_dir(path: &Path, mode: u32) -> Result<()> {
    let parent = path.parent().ok_or_else(|| {
        LifecycleError::prerequisite("UNTRUSTED_DIRECTORY", "managed dir has no parent")
    })?;
    verify_trusted_dir(parent)?;
    if fs::symlink_metadata(path).is_err() {
        fs::create_dir(path)
            .map_err(|e| LifecycleError::io(format!("mkdir {}", path.display()), e))?;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .map_err(|e| LifecycleError::io(format!("chmod {}", path.display()), e))?;
    }
    let meta = fs::symlink_metadata(path)
        .map_err(|e| LifecycleError::io(format!("lstat {}", path.display()), e))?;
    if meta.file_type().is_symlink() || !meta.is_dir() || meta.uid() != 0 {
        return Err(LifecycleError::prerequisite(
            "UNTRUSTED_DIRECTORY",
            format!("{} is not a root-owned real directory", path.display()),
        ));
    }
    if (meta.mode() & 0o7777) != mode {
        return Err(LifecycleError::prerequisite(
            "MANAGED_DIRECTORY_MODE_INVALID",
            format!(
                "{} mode {:o} differs from expected {:o}",
                path.display(),
                meta.mode() & 0o7777,
                mode
            ),
        ));
    }
    verify_trusted_dir(path)?;
    Ok(())
}

fn require_linux_root() -> Result<()> {
    if !cfg!(target_os = "linux") || geteuid().as_raw() != 0 {
        return Err(LifecycleError::prerequisite(
            "ROOT_LINUX_REQUIRED",
            "management TLS lifecycle mutations require Linux root",
        ));
    }
    Ok(())
}

fn acquire_lifecycle_flock(create: bool) -> Result<Flock<File>> {
    verify_trusted_dir(Path::new("/etc/xpanel"))?;
    if create {
        ensure_root_dir(Path::new(PATH_STATE), 0o755)?;
    } else {
        verify_trusted_dir(Path::new(PATH_STATE))?;
    }
    let mut opts = OpenOptions::new();
    opts.read(true)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .mode(0o600);
    if create {
        opts.create(true);
    }
    let file = opts
        .open(PATH_LOCK)
        .map_err(|e| LifecycleError::io(format!("open {PATH_LOCK}"), e))?;
    let meta = file
        .metadata()
        .map_err(|e| LifecycleError::io(format!("stat {PATH_LOCK}"), e))?;
    if !meta.is_file() || meta.uid() != 0 || (meta.mode() & 0o777) != 0o600 {
        return Err(LifecycleError::prerequisite(
            "UNTRUSTED_LOCK",
            "lifecycle.lock must be a root-owned 0600 regular file",
        ));
    }
    match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
        Ok(locked) => Ok(locked),
        Err((_, errno)) if errno == Errno::EWOULDBLOCK || errno == Errno::EAGAIN => {
            Err(LifecycleError::lock_busy(
                "LIFECYCLE_ALREADY_ACTIVE",
                "another management TLS lifecycle operation holds the lock",
            ))
        }
        Err((_, errno)) => Err(LifecycleError::prerequisite(
            "LIFECYCLE_LOCK_FAILED",
            format!("flock failed on {PATH_LOCK}: {errno}"),
        )),
    }
}

fn run_trusted_command(
    executable: &Path,
    args: &[&str],
    extra_env: &[(&str, &str)],
    accepted_codes: &[i32],
) -> Result<(i32, String, String)> {
    let resolved = fs::canonicalize(executable)
        .map_err(|e| LifecycleError::io(format!("resolve {}", executable.display()), e))?;
    let pin = verify_trusted_file(&resolved, 64 * 1024 * 1024, None, None)?;
    if (pin.mode & 0o111) == 0 {
        return Err(LifecycleError::prerequisite(
            "UNTRUSTED_EXECUTABLE",
            format!("{} is not executable", resolved.display()),
        ));
    }
    let mut cmd = Command::new(&resolved);
    cmd.args(args)
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .env("LANG", "C")
        .env("HOME", "/root")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let output = cmd
        .output()
        .map_err(|e| LifecycleError::io(format!("spawn {}", resolved.display()), e))?;
    pin.verify()?;
    let code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if !accepted_codes.contains(&code) {
        return Err(LifecycleError::prerequisite(
            "COMMAND_FAILED",
            format!(
                "{} exited with code {code}: {}",
                resolved.display(),
                said(&stdout, &stderr)
            ),
        ));
    }
    Ok((code, stdout, stderr))
}

/// All a failed command said. certbot writes why the authority refused a name to its standard
/// output, and only that it failed to the other.
fn said(stdout: &str, stderr: &str) -> String {
    [stdout.trim(), stderr.trim()]
        .into_iter()
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn assert_no_certbot_hooks() -> Result<()> {
    for path_str in [
        "/etc/letsencrypt/cli.ini",
        "/etc/xpanel/management-acme/xdg/letsencrypt/cli.ini",
    ] {
        if let Some(bytes) = read_trusted_optional(Path::new(path_str), 64 * 1024, None)? {
            let text = String::from_utf8_lossy(&bytes);
            for line in text.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
                    continue;
                }
                if !PACKAGED_CERTBOT_DEFAULTS.contains(&trimmed) {
                    return Err(LifecycleError::prerequisite(
                        "ACME_GLOBAL_CONFIGURATION_REVIEW_REQUIRED",
                        format!("unexpected setting in {path_str}: {trimmed}"),
                    ));
                }
            }
        }
    }
    let renewal = Path::new("/etc/xpanel/management-acme/renewal/xpanel-management.conf");
    if let Some(bytes) = read_trusted_optional(renewal, 128 * 1024, None)? {
        let text = String::from_utf8_lossy(&bytes);
        for line in text.lines() {
            let trimmed = line.trim();
            if let Some((k, v)) = trimmed.split_once('=') {
                let key = k.trim();
                if matches!(key, "pre_hook" | "post_hook" | "renew_hook" | "deploy_hook")
                    && !v.trim().is_empty()
                {
                    return Err(LifecycleError::prerequisite(
                        "ACME_UNREVIEWED_HOOK_REFUSED",
                        format!("unreviewed certbot hook {key} in renewal config"),
                    ));
                }
            }
        }
    }
    Ok(())
}

/// The ACME account the panel's certificate belongs to, from its renewal file. The store of a lost
/// server put back over that of a new one holds two, and certbot asks which one to use.
fn acme_account(renewal: &str) -> Option<&str> {
    let (_, id) = (renewal.lines())
        .filter_map(|l| l.split_once('='))
        .find(|(key, _)| key.trim() == "account")?;
    let id = id.trim();
    (id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())).then_some(id)
}

fn saved_acme_account() -> Result<Option<String>> {
    let store = Path::new(PATH_ACME);
    let renewal = store.join("renewal/xpanel-management.conf");
    let Some(text) = read_trusted_optional(&renewal, 64 * 1024, None)? else {
        return Ok(None);
    };
    let accounts = (store.join("accounts")).join(ACME_DIRECTORY.trim_start_matches("https://"));
    Ok(acme_account(&String::from_utf8_lossy(&text))
        .filter(|id| accounts.join(id).is_dir())
        .map(str::to_owned))
}

/// The names the certificate must hold: those the browsers open the panels at.
fn required_names(points: &[ManagementProfile]) -> BTreeSet<String> {
    points.iter().map(|p| p.host.clone()).collect()
}

/// The names to order. The ones that only lead to a panel, and which mail programs may use, are
/// taken along while they point `here`. `live` is what the certificate holds, with its days left:
/// it is kept as it is until its renewal is near, and a name in it is given up only when the
/// renewal has failed for a while, since a lookup fails for a moment too.
fn certificate_names(
    points: &[ManagementProfile],
    live: Option<(&[String], i64)>,
    here: impl Fn(&str) -> bool,
) -> BTreeSet<String> {
    let required = required_names(points);
    if let Some((names, days)) = live
        && days > 30
        && required.iter().all(|name| names.contains(name))
    {
        return names.iter().cloned().collect();
    }
    let kept = |name: &String| live.is_some_and(|(names, days)| days > 20 && names.contains(name));
    let fronts = points.iter().map(|p| p.front.clone());
    let fronts = fronts.filter(|name| kept(name) || here(name)).collect();
    &required | &fronts
}

/// Whether `name` leads to this server: to the panel's addresses, or to where its main name does.
fn points_here(name: &str, cfg: &ManagementTlsConfig) -> bool {
    let look = |name: &str| -> Vec<IpAddr> {
        let found = (name, 0).to_socket_addrs();
        found
            .map(|all| all.map(|a| a.ip()).collect())
            .unwrap_or_default()
    };
    let own = cfg.addresses.iter().filter_map(|a| a.parse().ok());
    let own: Vec<IpAddr> = own.chain(look(&cfg.hostname)).collect();
    (0..3).any(|attempt| {
        std::thread::sleep(Duration::from_secs(attempt));
        let found = look(name);
        !found.is_empty() && found.iter().all(|ip| own.contains(ip))
    })
}

pub fn certbot_arguments(names: &BTreeSet<String>, account: Option<&str>) -> Vec<String> {
    let mut args = vec![
        "certonly".to_string(),
        "--config".to_string(),
        format!("{PATH_ACME}/cli.ini"),
        "--config-dir".to_string(),
        PATH_ACME.to_string(),
        "--work-dir".to_string(),
        PATH_ACME_WORK.to_string(),
        "--logs-dir".to_string(),
        PATH_LOGS.to_string(),
        "--max-log-backups".to_string(),
        "10".to_string(),
        "--server".to_string(),
        ACME_DIRECTORY.to_string(),
        "--non-interactive".to_string(),
        "--agree-tos".to_string(),
        "--register-unsafely-without-email".to_string(),
        "--no-directory-hooks".to_string(),
        "--webroot".to_string(),
        "--webroot-path".to_string(),
        PATH_WEBROOT.to_string(),
        "--preferred-challenges".to_string(),
        "http-01".to_string(),
        "--cert-name".to_string(),
        "xpanel-management".to_string(),
        "--keep-until-expiring".to_string(),
        "--reuse-key".to_string(),
        "--renew-with-new-domains".to_string(),
    ];
    if let Some(id) = account {
        args.extend(["--account".to_string(), id.to_string()]);
    }
    for name in names {
        args.extend(["-d".to_string(), name.clone()]);
    }
    args
}

fn read_live_certificate(cfg: &ManagementTlsState) -> Result<CertificateMaterial> {
    let lineage = Path::new(PATH_ACME).join("live/xpanel-management");
    let archive_prefix = Path::new(PATH_ACME).join("archive/xpanel-management");

    let fullchain_target = fs::canonicalize(lineage.join("fullchain.pem"))
        .map_err(|e| LifecycleError::io("resolve live fullchain.pem", e))?;
    let privkey_target = fs::canonicalize(lineage.join("privkey.pem"))
        .map_err(|e| LifecycleError::io("resolve live privkey.pem", e))?;
    if !fullchain_target.starts_with(&archive_prefix)
        || !privkey_target.starts_with(&archive_prefix)
    {
        return Err(LifecycleError::prerequisite(
            "CERTBOT_LINEAGE_OUTSIDE_MANAGED_SCOPE",
            "certbot live symlink points outside managed archive scope",
        ));
    }

    let fullchain = read_trusted_bytes(&fullchain_target, 128 * 1024, None)?;
    let privkey = read_trusted_bytes(&privkey_target, 32 * 1024, Some(0o600))?;

    let fullchain_str = fullchain_target.to_string_lossy().into_owned();
    let (_, info_out, _) = run_trusted_command(
        Path::new("/usr/bin/openssl"),
        &[
            "x509",
            "-in",
            &fullchain_str,
            "-noout",
            "-fingerprint",
            "-sha256",
            "-enddate",
            "-ext",
            "subjectAltName",
        ],
        &[],
        &[0],
    )?;

    let mut generation = None;
    let mut expires_at = String::new();
    let mut san_hosts = Vec::new();
    for line in info_out.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed
            .strip_prefix("sha256 Fingerprint=")
            .or_else(|| trimmed.strip_prefix("SHA256 Fingerprint="))
        {
            let hex_only: String = rest
                .chars()
                .filter(|c| c.is_ascii_hexdigit())
                .map(|c| c.to_ascii_lowercase())
                .collect();
            if is_lower_hex_64(&hex_only) {
                generation = Some(hex_only);
            }
        } else if let Some(rest) = trimmed.strip_prefix("notAfter=") {
            expires_at = rest.trim().to_string();
        } else if trimmed.contains("DNS:") {
            for part in trimmed.split(',') {
                if let Some(dns) = part.trim().strip_prefix("DNS:") {
                    san_hosts.push(dns.trim().to_string());
                }
            }
        }
    }

    let generation = generation.ok_or_else(|| {
        LifecycleError::prerequisite(
            "CERTIFICATE_IDENTITIES_OR_KEY_INVALID",
            "unable to parse certificate SHA-256 fingerprint",
        )
    })?;

    let required = required_names(&management_profiles(cfg));
    if !required.iter().all(|name| san_hosts.contains(name)) {
        return Err(LifecycleError::prerequisite(
            "CERTIFICATE_IDENTITIES_OR_KEY_INVALID",
            "certificate SANs do not match configured management hosts",
        ));
    }

    // Check certificate has at least 7 days validity remaining (`-checkend 604800`).
    let (checkend_code, _, _) = run_trusted_command(
        Path::new("/usr/bin/openssl"),
        &[
            "x509",
            "-in",
            &fullchain_str,
            "-noout",
            "-checkend",
            "604800",
        ],
        &[],
        &[0, 1],
    )?;
    if checkend_code != 0 {
        return Err(LifecycleError::prerequisite(
            "CERTIFICATE_VALIDITY_INSUFFICIENT",
            "certificate expires within 7 days",
        ));
    }

    // Verify private key matches certificate public key.
    let privkey_str = privkey_target.to_string_lossy().into_owned();
    let (_, cert_pub, _) = run_trusted_command(
        Path::new("/usr/bin/openssl"),
        &["x509", "-in", &fullchain_str, "-noout", "-pubkey"],
        &[],
        &[0],
    )?;
    let (_, key_pub, _) = run_trusted_command(
        Path::new("/usr/bin/openssl"),
        &["pkey", "-in", &privkey_str, "-pubout"],
        &[],
        &[0],
    )?;
    if cert_pub.trim() != key_pub.trim() {
        return Err(LifecycleError::prerequisite(
            "CERTIFICATE_IDENTITIES_OR_KEY_INVALID",
            "private key does not match management certificate",
        ));
    }

    Ok(CertificateMaterial {
        fullchain,
        privkey,
        generation,
        expires_at,
        names: san_hosts,
    })
}

fn render_ingress_secret_conf(secret_bytes: &[u8]) -> Result<String> {
    let secret = String::from_utf8_lossy(secret_bytes).trim().to_string();
    if !is_lower_hex_64(&secret) {
        return Err(LifecycleError::prerequisite(
            "INGRESS_SECRET_INVALID",
            "/etc/xpanel/ingress.secret must contain 64 lowercase hex characters",
        ));
    }
    Ok(format!(
        "{MANAGED_MARKER}proxy_set_header X-XPanel-Ingress-Secret \"{secret}\";\n"
    ))
}

fn ensure_ingress_secret_conf() -> Result<String> {
    verify_trusted_dir(Path::new(PATH_INCLUDE_DIR))?;
    let secret_bytes = read_ingress_secret_bytes()?;
    let expected_conf = render_ingress_secret_conf(&secret_bytes)?;
    if let Some(existing) =
        read_trusted_optional(Path::new(PATH_INCLUDE_CONF), 16 * 1024, Some(0o600))?
    {
        let existing_str = String::from_utf8_lossy(&existing);
        if !existing_str.starts_with(MANAGED_MARKER) {
            return Err(LifecycleError::prerequisite(
                "UNMANAGED_FILE_MIGRATION_REQUIRED",
                "ingress-secret.conf is not managed by xPanel TLS lifecycle",
            ));
        }
        if existing_str == expected_conf {
            return Ok(sha256_hex(&existing));
        }
    }
    write_atomic_file(
        Path::new(PATH_INCLUDE_CONF),
        expected_conf.as_bytes(),
        0o600,
    )?;
    Ok(sha256_hex(expected_conf.as_bytes()))
}

/// The include each nginx proxy to xPanel's API sends the ingress secret with: the management
/// ingress and every account's Web Disk. The install writes it whatever the certificate options,
/// since a Web Disk vhost includes it before any certificate is set; `tls apply` and each start of
/// the agent keep it current. Answers whether it changed.
pub fn ensure_ingress_include() -> Result<bool> {
    ensure_root_dir(Path::new(PATH_INCLUDE_DIR), 0o700)?;
    let before = fs::read(PATH_INCLUDE_CONF).ok().map(|now| sha256_hex(&now));
    Ok(before != Some(ensure_ingress_secret_conf()?))
}

fn ensure_tls_policy_conf() -> Result<()> {
    verify_trusted_dir(Path::new(PATH_INCLUDE_DIR))?;
    if let Some(existing) = read_trusted_optional(Path::new(PATH_TLS_POLICY_CONF), 64 * 1024, None)?
    {
        if !String::from_utf8_lossy(&existing).starts_with(MANAGED_MARKER) {
            return Err(LifecycleError::prerequisite(
                "UNMANAGED_FILE_MIGRATION_REQUIRED",
                "tls-policy.conf is not managed by xPanel",
            ));
        }
        // Preserve existing WHM-managed TLS policy file without overwriting.
        return Ok(());
    }
    let default_policy = format!("{MANAGED_MARKER}ssl_protocols TLSv1.2 TLSv1.3;\n");
    write_atomic_file(
        Path::new(PATH_TLS_POLICY_CONF),
        default_policy.as_bytes(),
        0o644,
    )?;
    Ok(())
}

fn observe_nginx_http2() -> Result<NginxHttp2Style> {
    let (_, stdout, stderr) =
        run_trusted_command(Path::new("/usr/sbin/nginx"), &["-V"], &[], &[0])?;
    let combined = format!("{stderr}\n{stdout}");
    detect_nginx_http2_style(&combined).ok_or_else(|| {
        LifecycleError::prerequisite(
            "NGINX_VERSION_UNOBSERVED",
            "unable to parse nginx version from nginx -V",
        )
    })
}

/// nginx's own test of its settings, the addresses it is to listen on included.
pub(crate) fn test_nginx() -> Result<()> {
    run_trusted_command(Path::new("/usr/sbin/nginx"), &["-t"], &[], &[0])?;
    Ok(())
}

/// Whether an `nginx -t` that passed still names a conflict in what it loaded. The two HTTP/2
/// notes are none: a newer nginx prints them for the `listen ... http2` lines of account sites.
fn nginx_refuses(stderr: &str) -> bool {
    for line in stderr.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.contains("conflicting server name")
            || lower.contains("duplicate listen")
            || lower.contains("emerg")
        {
            return true;
        }
        if lower.contains("warn") {
            if line.contains("protocol options redefined for")
                || line.contains("the \"listen ... http2\" directive is deprecated")
            {
                continue;
            }
            return true;
        }
    }
    false
}

/// Why nginx's settings are not taken: a name another site has already is said in plain words.
fn nginx_refusal(stderr: &str) -> String {
    let taken = stderr
        .split_once("conflicting server name \"")
        .and_then(|(_, rest)| rest.split_once('"'));
    match taken {
        Some((name, _)) => format!(
            "{name} is served by another site of this server already: its saved host name, a website or a domain forward; give the panel another name, or change that one first"
        ),
        None => format!("nginx -t failed: {}", stderr.trim()),
    }
}

fn read_nginx_service_state() -> Result<NginxServiceState> {
    let (_, stdout, _) = run_trusted_command(
        Path::new("/usr/bin/systemctl"),
        &[
            "show",
            "nginx.service",
            "--all",
            "--property=LoadState,ActiveState,SubState,InvocationID,MainPID",
        ],
        &[],
        &[0],
    )?;
    let mut map = BTreeMap::new();
    for line in stdout.lines() {
        if let Some((k, v)) = line.split_once('=') {
            map.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    let load_state = map.get("LoadState").cloned().unwrap_or_default();
    let active_state = map.get("ActiveState").cloned().unwrap_or_default();
    let sub_state = map.get("SubState").cloned().unwrap_or_default();
    let invocation_id = map.get("InvocationID").cloned().unwrap_or_default();
    let main_pid: u32 = map.get("MainPID").and_then(|s| s.parse().ok()).unwrap_or(0);
    if load_state != "loaded"
        || !matches!(
            (active_state.as_str(), sub_state.as_str()),
            ("active", "running") | ("inactive", "dead")
        )
    {
        return Err(LifecycleError::prerequisite(
            "INGRESS_BOOTSTRAP_BLOCKED_SERVICE_STATE",
            format!("unexpected nginx.service state: {load_state}/{active_state}/{sub_state}"),
        ));
    }
    Ok(NginxServiceState {
        load_state,
        active_state,
        sub_state,
        invocation_id,
        main_pid,
    })
}

pub fn parse_activation_process(
    stat: &str,
    status: &str,
    cmdline: &[u8],
    pid: u32,
) -> Result<ActivationProcess> {
    if pid == 0 || !stat.starts_with(&format!("{pid} (")) {
        return Err(LifecycleError::prerequisite(
            "ACTIVATION_PROCESS_INVALID",
            "invalid /proc/<pid>/stat prefix",
        ));
    }
    let Some(end) = stat.rfind(") ") else {
        return Err(LifecycleError::prerequisite(
            "ACTIVATION_PROCESS_INVALID",
            "malformed /proc/<pid>/stat",
        ));
    };
    let fields: Vec<&str> = stat[end + 2..].split_whitespace().collect();
    if fields.len() < 20 || matches!(fields[0], "Z" | "X" | "x") {
        return Err(LifecycleError::prerequisite(
            "ACTIVATION_PROCESS_INVALID",
            "process is zombie/dead or stat truncated",
        ));
    }
    let parent_pid: u32 = fields[1].parse().map_err(|_| {
        LifecycleError::prerequisite("ACTIVATION_PROCESS_INVALID", "invalid parent pid")
    })?;
    let start_ticks = fields[19];
    if start_ticks.is_empty() || !start_ticks.bytes().all(|b| b.is_ascii_digit()) {
        return Err(LifecycleError::prerequisite(
            "ACTIVATION_PROCESS_INVALID",
            "invalid process start ticks",
        ));
    }
    let mut uid = None;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("Uid:") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if parts.len() == 4 && parts.iter().all(|p| *p == parts[0]) {
                uid = parts[0].parse::<u32>().ok();
            }
            break;
        }
    }
    let uid = uid.ok_or_else(|| {
        LifecycleError::prerequisite("ACTIVATION_PROCESS_INVALID", "inconsistent or missing Uid")
    })?;

    if cmdline.is_empty() || cmdline.len() > 4096 {
        return Err(LifecycleError::prerequisite(
            "ACTIVATION_COMMAND_INVALID",
            "empty or oversized cmdline",
        ));
    }
    let title = String::from_utf8_lossy(cmdline)
        .trim_end_matches('\0')
        .to_string();
    let role = if title.starts_with("nginx: master process ") {
        let valid_master = [
            "nginx: master process /usr/sbin/nginx",
            "nginx: master process /usr/sbin/nginx -c /etc/nginx/nginx.conf",
            "nginx: master process /usr/sbin/nginx -g daemon on; master_process on;",
            "nginx: master process /usr/sbin/nginx -c /etc/nginx/nginx.conf -g daemon on; master_process on;",
            "nginx: master process /usr/sbin/nginx -g daemon on; master_process on; -c /etc/nginx/nginx.conf",
        ];
        if !valid_master.contains(&title.as_str()) {
            return Err(LifecycleError::prerequisite(
                "ACTIVATION_NONDEFAULT_NGINX",
                format!("non-default nginx master command line: {title}"),
            ));
        }
        "master"
    } else if title == "nginx: worker process" {
        "worker"
    } else if title == "nginx: worker process is shutting down" {
        "retiring-worker"
    } else {
        "other"
    };

    Ok(ActivationProcess {
        pid,
        parent_pid,
        uid,
        start_ticks: start_ticks.to_string(),
        role: role.to_string(),
        command_sha256: sha256_hex(cmdline),
    })
}

pub fn parse_activation_listeners(text: &str, ports: &[u16]) -> Result<Vec<ActivationListener>> {
    if text.len() > 1024 * 1024 {
        return Err(LifecycleError::prerequisite(
            "ACTIVATION_LISTENER_INPUT_INVALID",
            "/proc/net/tcp input too large",
        ));
    }
    let mut out = Vec::new();
    for line in text.lines().skip(1) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let fields: Vec<&str> = trimmed.split_whitespace().collect();
        if fields.len() < 10 {
            return Err(LifecycleError::prerequisite(
                "ACTIVATION_LISTENER_INPUT_INVALID",
                "malformed /proc/net/tcp line",
            ));
        }
        if fields[3] != "0A" {
            continue;
        }
        let Some((addr_hex, port_hex)) = fields[1].split_once(':') else {
            return Err(LifecycleError::prerequisite(
                "ACTIVATION_LISTENER_INPUT_INVALID",
                "malformed local address in /proc/net/tcp",
            ));
        };
        if port_hex.len() != 4 {
            return Err(LifecycleError::prerequisite(
                "ACTIVATION_LISTENER_INPUT_INVALID",
                "invalid hex port in /proc/net/tcp",
            ));
        }
        let port = u16::from_str_radix(port_hex, 16).map_err(|_| {
            LifecycleError::prerequisite("ACTIVATION_LISTENER_INPUT_INVALID", "invalid port hex")
        })?;
        let inode = fields[9];
        if inode.is_empty() || !inode.bytes().all(|b| b.is_ascii_digit()) || inode == "0" {
            return Err(LifecycleError::prerequisite(
                "ACTIVATION_LISTENER_INPUT_INVALID",
                "invalid listener socket inode",
            ));
        }
        if ports.contains(&port) {
            out.push(ActivationListener {
                inode: inode.to_string(),
                port,
                local_address_hex: addr_hex.to_ascii_uppercase(),
            });
        }
    }
    Ok(out)
}

fn inspect_proc_pid(
    pid: u32,
    expected_exe: &Path,
) -> Result<(ActivationProcess, String, BTreeSet<String>)> {
    let prefix = PathBuf::from(format!("/proc/{pid}"));
    let stat = fs::read_to_string(prefix.join("stat"))
        .map_err(|e| LifecycleError::io(format!("read /proc/{pid}/stat"), e))?;
    let status = fs::read_to_string(prefix.join("status"))
        .map_err(|e| LifecycleError::io(format!("read /proc/{pid}/status"), e))?;
    let cmdline = fs::read(prefix.join("cmdline"))
        .map_err(|e| LifecycleError::io(format!("read /proc/{pid}/cmdline"), e))?;
    let proc_info = parse_activation_process(&stat, &status, &cmdline, pid)?;

    let exe = fs::canonicalize(prefix.join("exe"))
        .map_err(|e| LifecycleError::io(format!("readlink /proc/{pid}/exe"), e))?;
    if exe != expected_exe {
        return Err(LifecycleError::prerequisite(
            "ACTIVATION_NGINX_EXECUTABLE_CHANGED",
            format!(
                "pid {pid} exe {} != {}",
                exe.display(),
                expected_exe.display()
            ),
        ));
    }
    let ns_net = fs::read_link(prefix.join("ns/net"))
        .map_err(|e| LifecycleError::io(format!("readlink /proc/{pid}/ns/net"), e))?
        .to_string_lossy()
        .into_owned();

    let mut inodes = BTreeSet::new();
    let fd_dir = fs::read_dir(prefix.join("fd"))
        .map_err(|e| LifecycleError::io(format!("readdir /proc/{pid}/fd"), e))?;
    for (idx, entry_res) in fd_dir.enumerate() {
        if idx >= 8192 {
            return Err(LifecycleError::prerequisite(
                "ACTIVATION_FD_LIMIT",
                "nginx process exceeds 8192 FDs",
            ));
        }
        let Ok(entry) = entry_res else { continue };
        if let Ok(target) = fs::read_link(entry.path()) {
            let s = target.to_string_lossy();
            if let Some(rest) = s.strip_prefix("socket:[")
                && let Some(inode) = rest.strip_suffix(']')
                && !inode.is_empty()
                && inode.bytes().all(|b| b.is_ascii_digit())
            {
                inodes.insert(inode.to_string());
            }
        }
    }

    Ok((proc_info, ns_net, inodes))
}

fn observe_nginx_listeners(nginx: &NginxServiceState, cfg: &ManagementTlsState) -> Result<Value> {
    if nginx.active_state != "active" || nginx.main_pid == 0 {
        return Err(LifecycleError::prerequisite(
            "ACTIVATION_SERVICE_UNOBSERVED",
            "nginx.service is not active",
        ));
    }
    let expected_exe = fs::canonicalize("/usr/sbin/nginx")
        .map_err(|e| LifecycleError::io("resolve /usr/sbin/nginx", e))?;
    let exe_pin = verify_trusted_file(&expected_exe, 64 * 1024 * 1024, None, None)?;
    exe_pin.verify()?;

    let (master, master_ns, _) = inspect_proc_pid(nginx.main_pid, &expected_exe)?;
    if master.role != "master" || master.uid != 0 {
        return Err(LifecycleError::prerequisite(
            "ACTIVATION_MASTER_INVALID",
            "nginx main process is not root master",
        ));
    }

    let children_raw =
        fs::read_to_string(format!("/proc/{}/task/{}/children", master.pid, master.pid))
            .map_err(|e| LifecycleError::io("read nginx master children", e))?;
    let children_pids: Vec<u32> = children_raw
        .split_whitespace()
        .filter_map(|s| s.parse::<u32>().ok())
        .collect();
    if children_pids.is_empty() || children_pids.len() > 256 {
        return Err(LifecycleError::prerequisite(
            "ACTIVATION_WORKERS_INVALID",
            "no active nginx workers observed",
        ));
    }

    let points = management_profiles(cfg);
    let mut watched_ports = vec![443u16];
    for point in &points {
        watched_ports.push(point.port);
    }

    let tcp4 = fs::read_to_string(format!("/proc/{}/net/tcp", master.pid))
        .map_err(|e| LifecycleError::io("read /proc/<pid>/net/tcp", e))?;
    let tcp6 = fs::read_to_string(format!("/proc/{}/net/tcp6", master.pid)).unwrap_or_default();
    let mut listeners = parse_activation_listeners(&tcp4, &watched_ports)?;
    if !tcp6.is_empty() {
        listeners.extend(parse_activation_listeners(&tcp6, &watched_ports)?);
    }

    let mut worker_rows = Vec::new();
    let mut observed_ports = BTreeSet::new();
    for wpid in children_pids {
        let (worker, worker_ns, inodes) = inspect_proc_pid(wpid, &expected_exe)?;
        if worker.parent_pid != master.pid || worker_ns != master_ns {
            return Err(LifecycleError::prerequisite(
                "ACTIVATION_WORKER_LINEAGE_CHANGED",
                format!("worker {wpid} lineage or network namespace mismatch"),
            ));
        }
        let owned: Vec<ActivationListener> = listeners
            .iter()
            .filter(|l| inodes.contains(&l.inode))
            .cloned()
            .collect();
        for l in &owned {
            observed_ports.insert(l.port);
        }
        if worker.role == "worker" || !owned.is_empty() {
            worker_rows.push(json!({
                "pid": worker.pid,
                "uid": worker.uid,
                "role": worker.role,
                "startTicks": worker.start_ticks,
                "listeners": owned,
            }));
        }
    }

    for port in &watched_ports {
        if !observed_ports.contains(port) {
            return Err(LifecycleError::prerequisite(
                "ACTIVATION_ACCEPTING_WORKER_UNOBSERVED",
                format!("no nginx worker listening on port {port}"),
            ));
        }
    }

    Ok(json!({
        "master": {
            "pid": master.pid,
            "uid": master.uid,
            "invocationId": nginx.invocation_id,
            "startTicks": master.start_ticks,
        },
        "workers": worker_rows,
        "listeningPorts": observed_ports.into_iter().collect::<Vec<_>>(),
    }))
}

/// What `tls status` says of the ports nginx answers the panel on.
fn listener_report(observed: Result<Value>) -> Value {
    match observed {
        Ok(seen) => json!({ "ok": true, "ports": seen["listeningPorts"] }),
        Err(e) => json!({ "ok": false, "reason": e.to_string() }),
    }
}

fn probe_https_readiness(cfg: &ManagementTlsState, verify_application: bool) -> Result<Vec<Value>> {
    let curl = if Path::new("/usr/bin/curl").exists() {
        Path::new("/usr/bin/curl")
    } else {
        return Err(LifecycleError::prerequisite(
            "CURL_UNAVAILABLE",
            "/usr/bin/curl is required for HTTPS readiness probing",
        ));
    };
    let mut probes = Vec::new();
    let points = management_profiles(cfg);
    let hosts = required_names(&points);
    for address in &cfg.config.addresses {
        // The other names may be missing from the certificate, and curl would refuse them.
        for (name, point) in front_names(&points) {
            if !hosts.contains(name) {
                continue;
            }
            let resolve_443 = format!("{name}:443:{address}");
            let url_443 = format!("https://{name}/login");
            let (_, out_443, _) = run_trusted_command(
                curl,
                &[
                    "--silent",
                    "--show-error",
                    "--max-time",
                    "3",
                    "--proto",
                    "=https",
                    "--tlsv1.2",
                    "--resolve",
                    &resolve_443,
                    "-o",
                    "/dev/null",
                    "-w",
                    "%{http_code}\n%{redirect_url}",
                    &url_443,
                ],
                &[],
                &[0],
            )?;
            let mut lines_443 = out_443.lines();
            let status_443 = lines_443.next().unwrap_or("").trim();
            let redirect_url = lines_443.next().unwrap_or("").trim();
            if status_443 != "307" || redirect_url != format!("{}/login", management_origin(point))
            {
                return Err(LifecycleError::prerequisite(
                    "CANONICAL_REDIRECT_INVALID",
                    format!("port 443 redirect for {name} returned {status_443} -> {redirect_url}"),
                ));
            }
        }
        for point in &points {
            let resolve_port = format!("{}:{}:{address}", point.host, point.port);
            if verify_application {
                let health_url = format!("https://{}:{}/api/health", point.host, point.port);
                let (_, out_health, _) = run_trusted_command(
                    curl,
                    &[
                        "--silent",
                        "--show-error",
                        "--max-time",
                        "3",
                        "--proto",
                        "=https",
                        "--tlsv1.2",
                        "--resolve",
                        &resolve_port,
                        "-w",
                        "\n%{http_code}",
                        &health_url,
                    ],
                    &[],
                    &[0],
                )?;
                let (body_part, code_part) = out_health
                    .rsplit_once('\n')
                    .unwrap_or(("", out_health.as_str()));
                let status_health: u16 = code_part.trim().parse().unwrap_or(0);
                let parsed: Value = serde_json::from_str(body_part).unwrap_or(Value::Null);
                if status_health != 200 || parsed.get("ok").and_then(Value::as_bool) != Some(true) {
                    return Err(LifecycleError::prerequisite(
                        "APPLICATION_HEALTH_NOT_READY",
                        format!("health probe failed at {health_url}: status={status_health}"),
                    ));
                }
                probes.push(json!({
                    "audience": point.name,
                    "address": address,
                    "port": point.port,
                    "healthStatus": status_health,
                    "ok": true,
                }));
            } else {
                probes.push(json!({
                    "audience": point.name,
                    "address": address,
                    "port": point.port,
                    "ok": true,
                }));
            }
        }
    }
    Ok(probes)
}

fn load_host_tls_state() -> Result<ManagementTlsState> {
    let config_bytes = read_trusted_bytes(Path::new(PATH_CONFIG), 16 * 1024, None)?;
    let config_val: Value = serde_json::from_slice(&config_bytes)
        .map_err(|e| LifecycleError::json("parse management-tls.json", e))?;
    let config = validate_management_tls_config(&config_val)?;

    let access = match read_trusted_optional(Path::new(PATH_ACCESS), 16 * 1024, None)? {
        Some(bytes) => {
            let val: Value = serde_json::from_slice(&bytes)
                .map_err(|e| LifecycleError::json("parse management-access.json", e))?;
            Some(validate_management_access(&val)?)
        }
        None => None,
    };

    let http2 = observe_nginx_http2().unwrap_or(NginxHttp2Style::Directive);
    let mut state = ManagementTlsState {
        config,
        access,
        certificate_generation: "0".repeat(64),
        http2,
        spa_listeners: ENTRY_POINTS.iter().map(|s| (*s).to_string()).collect(),
    };
    if let Ok(cert) = read_live_certificate(&state) {
        state.certificate_generation = cert.generation;
    } else if let Some(ingress_bytes) =
        read_trusted_optional(Path::new(PATH_INGRESS_CONF), 1024 * 1024, None)?
    {
        let text = String::from_utf8_lossy(&ingress_bytes);
        if let Some(cert_gen) = extract_cert_generation_from_ingress(&text) {
            state.certificate_generation = cert_gen;
        }
    }
    Ok(state)
}

fn extract_cert_generation_from_ingress(text: &str) -> Option<String> {
    let marker = "/etc/xpanel/management-certificates/";
    let idx = text.find(marker)?;
    let rest = &text[idx + marker.len()..];
    let candidate = rest.split('/').next()?;
    if is_lower_hex_64(candidate) {
        Some(candidate.to_string())
    } else {
        None
    }
}

/// Whole days until `not_after`, as openssl writes it: `Mar 29 10:00:00 2027 GMT`.
fn days_left(not_after: &str) -> i64 {
    let format = time::macros::format_description!(
        "[month repr:short] [day padding:space] [hour]:[minute]:[second] [year] GMT"
    );
    time::PrimitiveDateTime::parse(not_after, format).map_or(0, |end| {
        (end.assume_utc() - OffsetDateTime::now_utc()).whole_days()
    })
}

/// The served site on `addresses` with its own names and certificate, or `None` when it listens on
/// no other address. nginx refuses a site on an address that has left the server, and with it
/// every change after that.
fn site_moved_to(
    addresses: &[String],
    program_root: &str,
    site: &str,
    mut served: ManagementTlsState,
) -> Result<Option<String>> {
    let kept = |ip: IpAddr| ip.is_unspecified() || addresses.iter().any(|a| a.parse() == Ok(ip));
    let left_behind = site
        .lines()
        .filter_map(|line| line.trim().strip_prefix("listen ")?.rsplit_once(':'))
        .filter_map(|(host, _)| host.trim_matches(['[', ']']).parse().ok())
        .any(|ip| !kept(ip));
    let Some(generation) = extract_cert_generation_from_ingress(site).filter(|_| left_behind)
    else {
        return Ok(None);
    };
    served.config.addresses = addresses.to_vec();
    served.certificate_generation = generation;
    render_management_nginx(program_root, &served).map(Some)
}

fn resolve_program_root() -> String {
    if Path::new(DEFAULT_PROGRAM_ROOT).exists() {
        DEFAULT_PROGRAM_ROOT.to_string()
    } else {
        "/opt/xpanel".to_string()
    }
}

pub fn verify_tls_readiness(verify_application: bool) -> Result<Value> {
    require_linux_root()?;
    verify_trusted_dir(Path::new("/etc/xpanel"))?;
    let state = load_host_tls_state()?;
    let cert = read_live_certificate(&state)?;

    let cert_gen_dir = Path::new(PATH_CERTS).join(&cert.generation);
    verify_trusted_dir(&cert_gen_dir)?;
    let installed_fullchain =
        read_trusted_bytes(&cert_gen_dir.join("fullchain.pem"), 128 * 1024, None)?;
    if sha256_hex(&installed_fullchain) != sha256_hex(&cert.fullchain) {
        return Err(LifecycleError::prerequisite(
            "INSTALLED_CERTIFICATE_DRIFT",
            "installed certificate differs from active certbot lineage",
        ));
    }

    let secret_bytes = read_ingress_secret_bytes()?;
    let expected_include = render_ingress_secret_conf(&secret_bytes)?;
    let actual_include = read_trusted_bytes(Path::new(PATH_INCLUDE_CONF), 16 * 1024, Some(0o600))?;
    if String::from_utf8_lossy(&actual_include) != expected_include {
        return Err(LifecycleError::prerequisite(
            "INSTALL_READINESS_TLS_INCLUDE_INVALID",
            "ingress-secret.conf does not match /etc/xpanel/ingress.secret",
        ));
    }

    let ingress_bytes = read_trusted_bytes(Path::new(PATH_INGRESS_CONF), 1024 * 1024, None)?;
    let ingress_text = String::from_utf8_lossy(&ingress_bytes);
    if extract_cert_generation_from_ingress(&ingress_text).as_deref()
        != Some(cert.generation.as_str())
    {
        return Err(LifecycleError::prerequisite(
            "INSTALL_READINESS_TLS_INGRESS_CHANGED",
            "xpanel-management.conf does not reference active certificate generation",
        ));
    }

    let nginx = read_nginx_service_state()?;
    let proc_observation = observe_nginx_listeners(&nginx, &state)?;
    let deadline_probes = if verify_application {
        probe_https_readiness(&state, true)?
    } else {
        Vec::new()
    };

    Ok(json!({
        "ok": true,
        "hostname": state.config.hostname,
        "addresses": state.config.addresses,
        "certificateSha256": cert.generation,
        "expiresAt": cert.expires_at,
        "http2": match state.http2 {
            NginxHttp2Style::Directive => "directive",
            NginxHttp2Style::Listen => "listen",
        },
        "nginx": proc_observation,
        "probes": deadline_probes,
    }))
}

/// One file as a run found it: its mode and its bytes, or `None` when it was not there.
type FileBefore = (PathBuf, Option<(u32, Vec<u8>)>);

fn files_before(paths: &[&Path]) -> Result<Vec<FileBefore>> {
    let read = |path: &&Path| {
        let found = fs::read(path).and_then(|bytes| Ok((fs::metadata(path)?.mode(), bytes)));
        match found {
            Ok((mode, bytes)) => Ok((path.to_path_buf(), Some((mode & 0o777, bytes)))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok((path.to_path_buf(), None)),
            Err(e) => Err(LifecycleError::io(format!("read {}", path.display()), e)),
        }
    };
    paths.iter().map(read).collect()
}

fn put_back(files: &[FileBefore]) -> Result<()> {
    for (path, found) in files {
        match found {
            Some((mode, bytes)) => write_atomic_file(path, bytes, *mode)?,
            None => {
                remove_atomic_if_exists(path)?;
            }
        }
    }
    Ok(())
}

fn execute_apply_or_renew(
    is_renew: bool,
    override_cfg: Option<ManagementTlsConfig>,
    rebind_access: Option<ManagementAccess>,
) -> Result<Value> {
    require_linux_root()?;
    let _lock = acquire_lifecycle_flock(!is_renew)?;

    for (dir, mode) in [
        (PATH_STATE, 0o755u32),
        (PATH_WEBROOT, 0o755),
        (
            "/var/lib/xpanel-management-tls/challenge/.well-known",
            0o755,
        ),
        (
            "/var/lib/xpanel-management-tls/challenge/.well-known/acme-challenge",
            0o755,
        ),
        (PATH_ACME, 0o700),
        (PATH_LOGS, 0o700),
        (PATH_ACME_WORK, 0o700),
        (PATH_CERTS, 0o700),
        (PATH_INCLUDE_DIR, 0o700),
    ] {
        ensure_root_dir(Path::new(dir), mode)?;
    }

    let cli_ini = Path::new(PATH_ACME).join("cli.ini");
    if let Some(existing_ini) = read_trusted_optional(&cli_ini, 1024, Some(0o600))? {
        if existing_ini != b"# Dedicated management ACME scope.\n" {
            return Err(LifecycleError::prerequisite(
                "ACME_CONFIG_DRIFT",
                "unexpected contents in management-acme/cli.ini",
            ));
        }
    } else {
        write_atomic_file(&cli_ini, b"# Dedicated management ACME scope.\n", 0o600)?;
    }

    assert_no_certbot_hooks()?;

    // What this run writes before nginx has taken it. A name nginx refuses leaves none of it: the
    // renewal would ask for that name again, and the next reload would take its site.
    let before = files_before(&[
        Path::new(PATH_CONFIG),
        Path::new(PATH_ACCESS),
        Path::new(PATH_ACCESS_NEXT),
        Path::new(PATH_CHALLENGE_CONF),
        Path::new(PATH_INGRESS_CONF),
        &names_beside(Path::new(PATH_INGRESS_CONF)),
    ])?;

    // The names and the certificate of the site that is served now.
    let served = load_host_tls_state().ok();
    let config = if let Some(cfg) = override_cfg {
        let bytes = serde_json::to_vec_pretty(&cfg)
            .map_err(|e| LifecycleError::json("serialize management-tls.json", e))?;
        let mut out = bytes;
        out.push(b'\n');
        write_atomic_file(Path::new(PATH_CONFIG), &out, 0o600)?;
        cfg
    } else {
        let bytes = read_trusted_bytes(Path::new(PATH_CONFIG), 16 * 1024, None)?;
        let val: Value = serde_json::from_slice(&bytes)
            .map_err(|e| LifecycleError::json("parse management-tls.json", e))?;
        validate_management_tls_config(&val)?
    };

    // A renewal of the same binding goes on with the names the certificate has.
    let mut renews = is_renew;
    let access = if let Some(acc) = rebind_access {
        renews = false;
        let payload = json!({
            "schemaVersion": 1,
            "ports": acc.ports,
            "hosts": acc.hosts,
        });
        let mut bytes = serde_json::to_vec_pretty(&payload)
            .map_err(|e| LifecycleError::json("serialize management-access.json", e))?;
        bytes.push(b'\n');
        write_atomic_file(Path::new(PATH_ACCESS), &bytes, 0o600)?;
        Some(acc)
    } else if is_renew && Path::new(PATH_ACCESS_NEXT).exists() {
        renews = false;
        let next_bytes = read_trusted_bytes(Path::new(PATH_ACCESS_NEXT), 16 * 1024, None)?;
        let val: Value = serde_json::from_slice(&next_bytes)
            .map_err(|e| LifecycleError::json("parse management-access.next.json", e))?;
        let acc = validate_management_access(&val)?;
        write_atomic_file(Path::new(PATH_ACCESS), &next_bytes, 0o600)?;
        let _ = fs::remove_file(PATH_ACCESS_NEXT);
        Some(acc)
    } else if let Some(bytes) = read_trusted_optional(Path::new(PATH_ACCESS), 16 * 1024, None)? {
        let val: Value = serde_json::from_slice(&bytes)
            .map_err(|e| LifecycleError::json("parse management-access.json", e))?;
        Some(validate_management_access(&val)?)
    } else {
        None
    };

    let http2 = observe_nginx_http2()?;
    let mut state = ManagementTlsState {
        config,
        access,
        certificate_generation: "0".repeat(64),
        http2,
        spa_listeners: ENTRY_POINTS.iter().map(|s| (*s).to_string()).collect(),
    };

    // Write challenge block first so HTTP-01 ACME challenges route cleanly.
    let challenge_conf = render_management_challenge(&state)?;
    write_atomic_file(
        Path::new(PATH_CHALLENGE_CONF),
        challenge_conf.as_bytes(),
        0o644,
    )?;

    ensure_tls_policy_conf()?;
    ensure_ingress_secret_conf()?;

    let program_root = resolve_program_root();
    if let Some(served) = served
        && let Some(site) = read_trusted_optional(Path::new(PATH_INGRESS_CONF), 1024 * 1024, None)?
        && let Some(moved) = site_moved_to(
            &state.config.addresses,
            &program_root,
            &String::from_utf8_lossy(&site),
            served,
        )?
    {
        write_site(Path::new(PATH_INGRESS_CONF), &moved)?;
    }

    if let Err(e) = mend_panel_certificate() {
        eprintln!("the files of the panel's certificate could not be restored: {e}");
    }

    // Reload or start nginx before certbot if needed.
    let nginx_before = read_nginx_service_state()?;
    let taken = run_trusted_command(Path::new("/usr/sbin/nginx"), &["-t"], &[], &[0]);
    let taken = taken.and_then(|(_, _, stderr)| match nginx_refuses(&stderr) {
        true => Err(LifecycleError::prerequisite(
            "NGINX_CONFIG_CONFLICT",
            nginx_refusal(&stderr),
        )),
        false => Ok(()),
    });
    if let Err(refused) = taken {
        if let Err(e) = put_back(&before) {
            eprintln!("the files from before this run could not be put back: {e}");
        }
        return Err(refused);
    }
    if nginx_before.active_state == "active" {
        run_trusted_command(
            Path::new("/usr/bin/systemctl"),
            &["reload", "nginx.service"],
            &[],
            &[0],
        )?;
    } else {
        run_trusted_command(
            Path::new("/usr/bin/systemctl"),
            &["start", "nginx.service"],
            &[],
            &[0],
        )?;
    }

    // Invoke certbot HTTP-01 (--webroot) cleanly without breaking existing ACME cert lineage.
    let points = management_profiles(&state);
    let live = read_live_certificate(&state).ok().filter(|_| renews);
    let live = live
        .as_ref()
        .map(|cert| (cert.names.as_slice(), days_left(&cert.expires_at)));
    let names = certificate_names(&points, live, |name| points_here(name, &state.config));
    let account = saved_acme_account()?;
    set_aside_damaged_lineage(Path::new(PATH_ACME))?;
    let order = |names: &BTreeSet<String>| {
        let args = certbot_arguments(names, account.as_deref());
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        run_trusted_command(
            Path::new("/usr/bin/certbot"),
            &args,
            &[
                ("HOME", PATH_STATE),
                ("XDG_CONFIG_HOME", "/etc/xpanel/management-acme/xdg"),
            ],
            &[0],
        )
    };
    let required = required_names(&points);
    if let Err(refused) = order(&names) {
        // A name that only leads to the panel must not keep it from its certificate.
        if names == required || live.is_some_and(|(_, days)| days > 20) {
            return Err(refused);
        }
        eprintln!(
            "no certificate for all of {names:?}, so the names beside {required:?} are left out: {refused}"
        );
        order(&required)?;
    }

    let cert = read_live_certificate(&state)?;
    state.certificate_generation = cert.generation.clone();
    install_generation(&cert)?;

    let ingress_conf = render_management_nginx(&program_root, &state)?;
    write_site(Path::new(PATH_INGRESS_CONF), &ingress_conf)?;

    let (_, _, final_test_err) =
        run_trusted_command(Path::new("/usr/sbin/nginx"), &["-t"], &[], &[0])?;
    if nginx_refuses(&final_test_err) {
        return Err(LifecycleError::prerequisite(
            "NGINX_CONFIG_CONFLICT",
            nginx_refusal(&final_test_err),
        ));
    }
    run_trusted_command(
        Path::new("/usr/bin/systemctl"),
        &["reload", "nginx.service"],
        &[],
        &[0],
    )?;

    if write_api_origins(Path::new(PATH_API_ENV), &points)? {
        // A stopped API reads them when it starts. 5: no such unit yet.
        run_trusted_command(
            Path::new("/usr/bin/systemctl"),
            &["try-restart", "xpanel-api.service"],
            &[],
            &[0, 5],
        )?;
    }

    // Wait briefly for new worker generation and verify /proc + /api/health readiness.
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut last_err = None;
    let mut readiness = None;
    while Instant::now() < deadline {
        match verify_tls_readiness(true) {
            Ok(val) => {
                readiness = Some(val);
                break;
            }
            Err(err) => {
                last_err = Some(err);
                std::thread::sleep(Duration::from_millis(250));
            }
        }
    }
    let readiness = match readiness {
        Some(v) => v,
        None => {
            return Err(last_err.unwrap_or_else(|| {
                LifecycleError::prerequisite("SERVED_READINESS_FAILED", "TLS readiness timed out")
            }));
        }
    };

    let status_doc = json!({
        "schemaVersion": 1,
        "at": now_iso_utc(),
        "phase": if is_renew { "renew" } else { "apply" },
        "status": "tls-ready",
        "fingerprint": cert.generation,
        "expiresAt": cert.expires_at,
        "readiness": readiness,
    });
    let mut status_bytes = serde_json::to_vec_pretty(&status_doc)
        .map_err(|e| LifecycleError::json("serialize status.json", e))?;
    status_bytes.push(b'\n');
    write_atomic_file(Path::new(PATH_STATUS), &status_bytes, 0o600)?;

    if !is_renew {
        // The install only enables it, so it would wait for a restart. 5: no such unit yet.
        run_trusted_command(
            Path::new("/usr/bin/systemctl"),
            &["start", "xpanel-management-tls.timer"],
            &[],
            &[0, 5],
        )?;
    }

    Ok(status_doc)
}

/// Writes the pair of a certificate into the folder of its own that the panel's site names. A file
/// there that differs is damaged: the folder carries the fingerprint of the certificate.
fn install_generation(cert: &CertificateMaterial) -> Result<()> {
    let folder = Path::new(PATH_CERTS).join(&cert.generation);
    ensure_root_dir(Path::new(PATH_CERTS), 0o700)?;
    ensure_root_dir(&folder, 0o700)?;
    for (name, bytes) in [
        ("fullchain.pem", &cert.fullchain),
        ("privkey.pem", &cert.privkey),
    ] {
        let file = folder.join(name);
        let kept = read_trusted_optional(&file, 128 * 1024, Some(0o600));
        if kept.ok().flatten().as_ref() != Some(bytes) {
            write_atomic_file(&file, bytes, 0o600)?;
        }
    }
    Ok(())
}

/// The file of the agent's servers beside the panel's `site`.
fn names_beside(site: &Path) -> PathBuf {
    let names = Path::new(xpanel_os::panel_names::SITE_FILE).file_name();
    site.with_file_name(names.unwrap_or_default())
}

/// Writes the panel's site. The agent's servers beside it that hold an address or a port the panel
/// leaves go first: nginx takes no settings with an address the server no longer has. The agent
/// writes them again for the new one.
pub(crate) fn write_site(site: &Path, text: &str) -> Result<()> {
    let names = names_beside(site);
    if fs::read_to_string(&names)
        .is_ok_and(|servers| xpanel_os::panel_names::left_behind(&servers, text))
    {
        fs::remove_file(&names)
            .map_err(|e| LifecycleError::io("remove the site names of the panel's ports", e))?;
    }
    write_atomic_file(site, text.as_bytes(), 0o644)
}

/// Lets nginx start when a file of the panel's certificate is lost or damaged: with the settings of
/// one site refused, no change of any site is applied. The pair is written again from certbot's own
/// copy; without that copy the panel's site gets the server's self-signed pair until a renewal
/// brings a certificate. True when something was changed.
pub fn mend_panel_certificate() -> Result<bool> {
    let site = Path::new(PATH_INGRESS_CONF);
    let Ok(text) = fs::read_to_string(site) else {
        return Ok(false);
    };
    let restore = || {
        let cert = read_live_certificate(&load_host_tls_state()?)?;
        install_generation(&cert)?;
        Ok(cert.generation)
    };
    let Some(mended) = mended_site(&text, pair_intact, restore)? else {
        return Ok(false);
    };
    if mended != text {
        write_atomic_file(site, mended.as_bytes(), 0o644)?;
    }
    Ok(true)
}

/// The panel's site with a pair nginx can read, or `None` when nothing is to be done.
fn mended_site(
    site: &str,
    intact: impl Fn(&str, &str) -> bool,
    restore: impl FnOnce() -> Result<String>,
) -> Result<Option<String>> {
    let named = |directive: &str| {
        let mut lines = site.lines().map(str::trim);
        lines.find_map(|l| l.strip_prefix(directive)?.strip_suffix(';'))
    };
    let (Some(cert), Some(key)) = (named("ssl_certificate "), named("ssl_certificate_key ")) else {
        return Ok(None);
    };
    let stands_in = cert == DEFAULT_TLS_CERT;
    if !stands_in && intact(cert, key) {
        return Ok(None);
    }
    let folder = match restore() {
        Ok(generation) => format!("{PATH_CERTS}/{generation}"),
        Err(_) if stands_in => return Ok(None),
        Err(_) if intact(DEFAULT_TLS_CERT, DEFAULT_TLS_KEY) => DEFAULT_TLS_CERT
            .trim_end_matches("/fullchain.pem")
            .to_owned(),
        Err(e) => return Err(e),
    };
    Ok(Some(
        site.replace(cert, &format!("{folder}/fullchain.pem"))
            .replace(key, &format!("{folder}/privkey.pem")),
    ))
}

/// Takes what is left of a damaged certificate out of certbot's `store`. Beside it certbot would
/// put the new one under another name, where nothing reads it, and order one more each day.
fn set_aside_damaged_lineage(store: &Path) -> Result<()> {
    let parts = [
        "renewal/xpanel-management.conf",
        "live/xpanel-management",
        "archive/xpanel-management",
    ]
    .map(|part| store.join(part));
    let live = |name: &str| parts[1].join(name).to_string_lossy().into_owned();
    let whole = parts[0].is_file()
        && pair_intact(&live("cert.pem"), &live("privkey.pem"))
        && pair_intact(&live("fullchain.pem"), &live("privkey.pem"))
        && Path::new(&live("chain.pem")).is_file();
    let left = parts.iter().filter(|p| fs::symlink_metadata(p).is_ok());
    let left: Vec<&PathBuf> = left.collect();
    if whole || left.is_empty() {
        return Ok(());
    }
    let aside = store.join(format!("damaged-{}", now_iso_utc().replace(':', "")));
    fs::create_dir(&aside).map_err(|e| LifecycleError::io("mkdir damaged lineage", e))?;
    fs::set_permissions(&aside, fs::Permissions::from_mode(0o700))
        .map_err(|e| LifecycleError::io("chmod damaged lineage", e))?;
    for part in left {
        let folder = part.parent().and_then(Path::file_name).unwrap_or_default();
        fs::rename(part, aside.join(folder))
            .map_err(|e| LifecycleError::io(format!("set aside {}", part.display()), e))?;
    }
    Ok(())
}

/// The options `tls apply` takes among those of the installer.
pub fn management_options(installer: &[String]) -> Vec<String> {
    installer
        .iter()
        .filter(|a| {
            ["--management-hostname=", "--management-address="]
                .iter()
                .any(|o| a.starts_with(o))
                || a.as_str() == "--accept-acme-terms"
        })
        .cloned()
        .collect()
}

/// The management options of an in-place run. The name alone gives xPanel's API its three
/// origins and starts no certificate step; any certificate option asks for all three, checked as
/// `tls plan` checks them.
pub fn check_in_place_management(installer: &[String]) -> Result<()> {
    let options = management_options(installer);
    match options
        .iter()
        .find_map(|a| a.strip_prefix("--management-hostname="))
    {
        None => Err(LifecycleError::prerequisite(
            "MANAGEMENT_HOSTNAME_REQUIRED",
            "an in-place run needs --management-hostname=NAME: xPanel's API answers on https://NAME:2083, https://NAME:2087 and https://NAME:2096",
        )),
        Some(name) if !is_valid_hostname(name) => Err(LifecycleError::prerequisite(
            "HOSTNAME_INVALID",
            format!("invalid management hostname: {name}"),
        )),
        Some(_) if options.len() > 1 => parse_plan_config_args(&options).map(|_| ()),
        Some(_) => Ok(()),
    }
}

fn parse_plan_config_args(args: &[String]) -> Result<ManagementTlsConfig> {
    let mut hostname: Option<String> = None;
    let mut addresses: Vec<String> = Vec::new();
    let mut accept_terms = false;

    let mut i = 0;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--json" {
            i += 1;
            continue;
        }
        if arg == "--accept-acme-terms" {
            if accept_terms {
                return Err(LifecycleError::usage(
                    "DUPLICATE_ARGUMENT",
                    "duplicate --accept-acme-terms",
                ));
            }
            accept_terms = true;
            i += 1;
            continue;
        }
        let (key, val) = if let Some((k, v)) = arg.split_once('=') {
            (k, v.to_string())
        } else if matches!(
            arg.as_str(),
            "--management-hostname" | "--management-address"
        ) {
            i += 1;
            if i >= args.len() {
                return Err(LifecycleError::usage(
                    "MISSING_OPTION_VALUE",
                    format!("missing value for {arg}"),
                ));
            }
            (arg.as_str(), args[i].clone())
        } else {
            return Err(LifecycleError::usage(
                "UNKNOWN_ARGUMENT",
                format!("unknown TLS argument: {arg}"),
            ));
        };
        match key {
            "--management-hostname" => {
                if hostname.is_some() {
                    return Err(LifecycleError::usage(
                        "DUPLICATE_ARGUMENT",
                        "duplicate --management-hostname",
                    ));
                }
                hostname = Some(val);
            }
            "--management-address" => {
                addresses.push(val);
            }
            _ => {
                return Err(LifecycleError::usage(
                    "UNKNOWN_ARGUMENT",
                    format!("unknown TLS option: {key}"),
                ));
            }
        }
        i += 1;
    }

    let raw = json!({
        "schemaVersion": 1,
        "hostname": hostname.unwrap_or_default(),
        "addresses": addresses,
        "acceptAcmeTerms": accept_terms,
    });
    validate_management_tls_config(&raw)
}

/// The settings of the API that hold the address of each panel.
const ORIGIN_KEYS: [&str; 3] = [
    "XPANEL_PANEL_PUBLIC_ORIGIN",
    "XPANEL_WHM_PUBLIC_ORIGIN",
    "XPANEL_MAIL_PUBLIC_ORIGIN",
];

fn api_origins(points: &[ManagementProfile]) -> Vec<(&'static str, String)> {
    let addresses = points.iter().map(management_origin);
    ORIGIN_KEYS.into_iter().zip(addresses).collect()
}

/// Puts the addresses of the panels into the API's settings, whose other lines stay. The API takes
/// them at its next start, and refuses a browser that came by another address. True when one
/// changed; without the file there is no API to tell.
pub(crate) fn write_api_origins(file: &Path, points: &[ManagementProfile]) -> Result<bool> {
    let Ok(saved) = fs::read_to_string(file) else {
        return Ok(false);
    };
    let mut origins = api_origins(points);
    let mut lines: Vec<String> = Vec::new();
    for line in saved.lines() {
        let key = line.split('=').next().unwrap_or_default().trim();
        match origins.iter().position(|(name, _)| *name == key) {
            Some(at) => {
                let (name, origin) = origins.remove(at);
                lines.push(format!("{name}={origin}"));
            }
            None => lines.push(line.to_owned()),
        }
    }
    lines.extend(
        origins
            .iter()
            .map(|(name, origin)| format!("{name}={origin}")),
    );
    let text = format!("{}\n", lines.join("\n"));
    if text == saved {
        return Ok(false);
    }
    let meta = fs::metadata(file).map_err(|e| LifecycleError::io("stat api.env", e))?;
    write_atomic_file(file, text.as_bytes(), meta.mode() & 0o777)?;
    std::os::unix::fs::chown(file, None, Some(meta.gid()))
        .map_err(|e| LifecycleError::io("chown api.env", e))?;
    Ok(true)
}

pub fn run_tls_command(args: &[String]) -> Result<Value> {
    let filtered: Vec<String> = args
        .iter()
        .filter(|a| a.as_str() != "--json")
        .cloned()
        .collect();
    let Some((subcmd, rest)) = filtered.split_first() else {
        return Err(LifecycleError::usage(
            "USAGE_INVALID",
            "xpanel-ctl tls requires a subcommand: plan | apply | renew | status | verify | access",
        ));
    };

    match subcmd.as_str() {
        "plan" => {
            let state = ManagementTlsState {
                config: parse_plan_config_args(rest)?,
                access: None,
                certificate_generation: String::new(),
                http2: NginxHttp2Style::Directive,
                spa_listeners: Vec::new(),
            };
            let origins = api_origins(&management_profiles(&state));
            Ok(json!({
                "ok": true,
                "command": "tls.plan",
                "config": state.config,
                "origins": origins.into_iter().collect::<BTreeMap<_, _>>(),
                "applicationBootstrap": "pending",
            }))
        }
        "apply" => {
            let override_cfg = if rest.is_empty() {
                None
            } else {
                Some(parse_plan_config_args(rest)?)
            };
            execute_apply_or_renew(false, override_cfg, None)
        }
        "renew" => {
            if !rest.is_empty() {
                return Err(LifecycleError::usage(
                    "USAGE_INVALID",
                    "tls renew accepts no extra positional arguments",
                ));
            }
            execute_apply_or_renew(true, None, None)
        }
        "status" => {
            require_linux_root()?;
            let state = load_host_tls_state()?;
            let status_json = read_trusted_optional(Path::new(PATH_STATUS), 1024 * 1024, None)?
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
            let cert = read_live_certificate(&state).ok();
            let listeners = listener_report(
                read_nginx_service_state().and_then(|n| observe_nginx_listeners(&n, &state)),
            );
            Ok(json!({
                "ok": listeners["ok"],
                "command": "tls.status",
                "listeners": listeners,
                "config": state.config,
                "access": state.access,
                "http2": match state.http2 {
                    NginxHttp2Style::Directive => "directive",
                    NginxHttp2Style::Listen => "listen",
                },
                "certificate": cert.map(|c| json!({
                    "generation": c.generation,
                    "expiresAt": c.expires_at,
                })),
                "lastStatus": status_json,
            }))
        }
        "verify" => {
            if !rest.is_empty() {
                return Err(LifecycleError::usage(
                    "USAGE_INVALID",
                    "tls verify accepts no extra arguments",
                ));
            }
            verify_tls_readiness(true)
        }
        "access" => {
            require_linux_root()?;
            if rest.is_empty() || rest[0] == "show" {
                let current = read_trusted_optional(Path::new(PATH_ACCESS), 16 * 1024, None)?
                    .map(|b| serde_json::from_slice::<Value>(&b))
                    .transpose()
                    .map_err(|e| LifecycleError::json("parse management-access.json", e))?;
                return Ok(json!({
                    "ok": true,
                    "command": "tls.access",
                    "access": current.unwrap_or_else(|| json!({
                        "schemaVersion": 1,
                        "ports": ManagementAccessPorts::default(),
                        "hosts": ManagementAccessHosts::default(),
                    })),
                }));
            }
            if rest[0] == "reset" {
                let default_access = ManagementAccess::default();
                return execute_apply_or_renew(true, None, Some(default_access));
            }
            Err(LifecycleError::usage(
                "USAGE_INVALID",
                "tls access accepts 'show' or 'reset'",
            ))
        }
        other => Err(LifecycleError::usage(
            "UNKNOWN_COMMAND",
            format!("unknown tls subcommand: {other}"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_certificate_is_renewed_with_the_account_it_belongs_to() {
        let id = "d1c8".repeat(8);
        let renewal = format!(
            "version = 2.9.0\n[renewalparams]\naccount = {id}\nserver = {ACME_DIRECTORY}\n"
        );
        assert_eq!(acme_account(&renewal), Some(id.as_str()));
        assert_eq!(acme_account("[renewalparams]\naccount = ../../x\n"), None);
        assert_eq!(acme_account(""), None);
    }

    /// An earlier release saved an address, and its certbot account may have one.
    #[test]
    fn the_settings_of_an_earlier_release_are_read_and_saved_without_its_email() {
        let mut saved = json!({
            "schemaVersion": 1,
            "hostname": "panel.example.com",
            "addresses": ["203.0.113.18"],
            "acceptAcmeTerms": true,
        });
        let config = validate_management_tls_config(&saved).unwrap();
        assert_eq!(serde_json::to_value(&config).unwrap(), saved);
        saved[SAVED_EMAIL] = json!("admin@example.com");
        assert_eq!(validate_management_tls_config(&saved).unwrap(), config);
        saved["email"] = json!("admin@example.com");
        assert!(validate_management_tls_config(&saved).is_err());

        let id = "d1c8".repeat(8);
        let arguments = certbot_arguments(&BTreeSet::from([config.hostname]), Some(&id));
        assert!(arguments.windows(2).any(|a| a == ["--account", &id]));
        assert!(!arguments.iter().any(|a| a == "--email"));
        assert!(arguments.contains(&"--register-unsafely-without-email".to_owned()));
    }

    fn panels(access: ManagementAccess) -> Vec<ManagementProfile> {
        management_profiles(&ManagementTlsState {
            config: ManagementTlsConfig {
                hostname: "panel.example.com".to_owned(),
                addresses: vec!["203.0.113.18".to_owned()],
                accept_acme_terms: true,
                schema_version: 1,
            },
            access: Some(access),
            certificate_generation: "a".repeat(64),
            http2: NginxHttp2Style::Directive,
            spa_listeners: Vec::new(),
        })
    }

    #[test]
    fn the_certificate_takes_the_names_that_lead_here_and_keeps_them() {
        let (main, whm, mail) = (
            "panel.example.com",
            "whm.panel.example.com",
            "mail.panel.example.com",
        );
        let points = panels(ManagementAccess::default());
        let order = |live: Option<(&[&str], i64)>, here: &[&str]| -> Vec<String> {
            let live = live.map(|(names, days)| {
                let names: Vec<String> = names.iter().map(|n| (*n).to_owned()).collect();
                (names, days)
            });
            let live = live.as_ref().map(|(names, days)| (names.as_slice(), *days));
            certificate_names(&points, live, |name| here.contains(&name))
                .into_iter()
                .collect()
        };
        assert_eq!(order(None, &[]), [main], "one name in the DNS is enough");
        assert_eq!(order(None, &[whm, mail]), [mail, main, whm]);
        // Far from its end it stays as it is, whatever a lookup says today.
        assert_eq!(
            order(Some((&[mail, main, whm], 60)), &[]),
            [mail, main, whm]
        );
        assert_eq!(order(Some((&[main], 60)), &[whm]), [main]);
        // Its renewal takes along what came since, and gives a name up only at last.
        assert_eq!(order(Some((&[mail, main], 29)), &[whm]), [mail, main, whm]);
        assert_eq!(order(Some((&[mail, main], 19)), &[]), [main]);
        // One that does not cover the panels is no reason to wait.
        assert_eq!(order(Some((&[whm], 60)), &[]), [main, whm]);

        let mut access = ManagementAccess::default();
        access.hosts.xwhm = Some("admin.example.com".to_owned());
        let names = certificate_names(&panels(access), None, |_| false);
        assert_eq!(
            names.into_iter().collect::<Vec<_>>(),
            ["admin.example.com", main]
        );
    }

    #[test]
    fn the_days_of_a_certificate_are_counted_from_what_openssl_says() {
        let end = OffsetDateTime::now_utc() + time::Duration::days(12) + time::Duration::hours(1);
        let format = time::macros::format_description!(
            "[month repr:short] [day padding:space] [hour]:[minute]:[second] [year] GMT"
        );
        assert_eq!(days_left(&end.format(format).unwrap()), 12);
        assert!(days_left("Mar  9 10:00:00 2024 GMT") < 0);
        assert_eq!(days_left("soon"), 0);
    }

    #[test]
    fn the_api_learns_the_addresses_of_the_panels_and_keeps_its_other_settings() {
        let dir = crate::test_dir::TestDir::new("xpanel-origins");
        let file = dir.join("api.env");
        let points = panels(ManagementAccess::default());
        assert!(!write_api_origins(&file, &points).unwrap(), "no API here");
        fs::write(
            &file,
            "XPANEL_PANEL_PUBLIC_ORIGIN=https://panel.example.com:2083\n\
             XPANEL_WHM_PUBLIC_ORIGIN=https://whm.panel.example.com:2087\n\
             # by hand\nXPANEL_HOST=127.0.0.1\n",
        )
        .unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(write_api_origins(&file, &points).unwrap());
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "XPANEL_PANEL_PUBLIC_ORIGIN=https://panel.example.com:2083\n\
             XPANEL_WHM_PUBLIC_ORIGIN=https://panel.example.com:2087\n\
             # by hand\nXPANEL_HOST=127.0.0.1\n\
             XPANEL_MAIL_PUBLIC_ORIGIN=https://panel.example.com:2096\n"
        );
        assert_eq!(fs::metadata(&file).unwrap().mode() & 0o777, 0o640);
        assert!(!write_api_origins(&file, &points).unwrap(), "nothing new");
    }

    #[test]
    fn an_email_is_no_option_of_the_certificate() {
        let options = [
            "--management-hostname=panel.example.com",
            "--management-address=203.0.113.18",
            "--accept-acme-terms",
        ]
        .map(str::to_owned);
        assert!(parse_plan_config_args(&options).is_ok());
        for more in ["--acme-email=admin@example.com", "--acme-email"] {
            let err = parse_plan_config_args(&[&options[..], &[more.to_owned()]].concat());
            assert_eq!(err.unwrap_err().code(), "UNKNOWN_ARGUMENT", "{more}");
        }
    }

    #[test]
    fn the_served_site_follows_the_server_to_its_new_address() {
        let served = |addresses: &[&str]| ManagementTlsState {
            config: ManagementTlsConfig {
                hostname: "panel.example.com".to_owned(),
                addresses: addresses.iter().map(|a| (*a).to_owned()).collect(),
                accept_acme_terms: true,
                schema_version: 1,
            },
            access: None,
            certificate_generation: "a".repeat(64),
            http2: NginxHttp2Style::Directive,
            spa_listeners: Vec::new(),
        };
        let old = served(&["203.0.113.18", "2001:db8::18"]);
        let site = render_management_nginx("/opt/xpanel/current", &old).unwrap();
        let moved = |addresses: &[&str]| {
            let addresses: Vec<String> = addresses.iter().map(|a| (*a).to_owned()).collect();
            // A renewed certificate the site does not serve yet changes nothing here.
            let mut now = old.clone();
            now.certificate_generation = "b".repeat(64);
            site_moved_to(&addresses, "/opt/xpanel/current", &site, now).unwrap()
        };
        assert_eq!(moved(&["203.0.113.18", "2001:db8:0::18"]), None);
        assert_eq!(
            moved(&["203.0.113.18", "2001:db8::18", "203.0.113.19"]),
            None
        );
        assert_eq!(
            moved(&["203.0.113.19"]),
            Some(
                render_management_nginx("/opt/xpanel/current", &served(&["203.0.113.19"])).unwrap()
            )
        );
    }

    #[test]
    fn a_lost_panel_certificate_is_restored_or_the_servers_own_stands_in() {
        let site = |folder: &str| {
            format!(
                "server {{\n    ssl_certificate {folder}/fullchain.pem;\n    ssl_certificate_key {folder}/privkey.pem;\n}}\n"
            )
        };
        let (old, new) = (
            format!("{PATH_CERTS}/{}", "a".repeat(64)),
            format!("{PATH_CERTS}/{}", "b".repeat(64)),
        );
        let spare = DEFAULT_TLS_CERT.trim_end_matches("/fullchain.pem");
        let lost = || Err(LifecycleError::prerequisite("LOST", "no copy is left"));
        // Which folders hold a whole pair, and the certificate certbot's copy gives.
        let mend = |served: &str, whole: &[&str], copy: Option<&str>| {
            let intact = |cert: &str, key: &str| {
                whole.iter().any(|f| {
                    cert == format!("{f}/fullchain.pem") && key == format!("{f}/privkey.pem")
                })
            };
            mended_site(&site(served), intact, || {
                copy.map_or_else(lost, |c| Ok(c.rsplit('/').next().unwrap().to_owned()))
            })
        };
        // A whole pair stays, one that an administrator put there too.
        assert_eq!(mend(&old, &[&old, spare], Some(&new)).unwrap(), None);
        assert_eq!(mend("/etc/own", &["/etc/own"], None).unwrap(), None);
        assert_eq!(mend(&old, &[spare], Some(&old)).unwrap(), Some(site(&old)));
        assert_eq!(mend(&old, &[spare], Some(&new)).unwrap(), Some(site(&new)));
        assert_eq!(mend(&old, &[spare], None).unwrap(), Some(site(spare)));
        assert!(mend(&old, &[], None).is_err());
        // The certificate takes its place back as soon as there is one.
        assert_eq!(mend(spare, &[spare], None).unwrap(), None);
        assert_eq!(mend(spare, &[spare], Some(&new)).unwrap(), Some(site(&new)));
        assert_eq!(
            mended_site("server {}\n", |_, _| false, lost).unwrap(),
            None
        );
    }

    #[test]
    fn a_refused_name_leaves_the_files_as_they_were() {
        let dir = crate::test_dir::TestDir::new("xpanel-refused-name");
        let (config, challenge) = (dir.join("config.json"), dir.join("challenge.conf"));
        write_atomic_file(&config, b"the name served", 0o600).unwrap();
        let before = files_before(&[&config, &challenge]).unwrap();
        write_atomic_file(&config, b"the name refused", 0o644).unwrap();
        write_atomic_file(&challenge, b"the name refused", 0o644).unwrap();
        put_back(&before).unwrap();
        assert_eq!(fs::read(&config).unwrap(), b"the name served");
        assert_eq!(fs::metadata(&config).unwrap().mode() & 0o777, 0o600);
        assert!(!challenge.exists());
        put_back(&before).unwrap();
        // The first thing a run does: a file written before it would not be known.
        let run = include_str!("tls.rs");
        let run = &run[run.find("fn execute_apply_or_renew(").unwrap()..];
        assert!(
            run.find("files_before(").unwrap() < run.find("Path::new(PATH_CONFIG), &out").unwrap()
        );
    }

    #[test]
    fn certbot_starts_anew_only_when_its_copy_is_damaged() {
        let store = crate::test_dir::TestDir::new("xpanel-damaged-lineage");
        let part = |name: &str| store.join(name).join("xpanel-management");
        let fill = || {
            for folder in ["live", "archive"] {
                fs::create_dir_all(part(folder)).unwrap();
            }
            fs::create_dir_all(store.join("renewal")).unwrap();
            fs::write(store.join("renewal/xpanel-management.conf"), "x").unwrap();
            for name in ["cert", "chain", "fullchain", "privkey"] {
                let kind = if name == "privkey" {
                    "PRIVATE KEY"
                } else {
                    "CERTIFICATE"
                };
                let file = part("archive").join(format!("{name}1.pem"));
                fs::write(
                    &file,
                    format!("-----BEGIN {kind}-----\nMAA=\n-----END {kind}-----\n"),
                )
                .unwrap();
                let _ = fs::remove_file(part("live").join(format!("{name}.pem")));
                std::os::unix::fs::symlink(&file, part("live").join(format!("{name}.pem")))
                    .unwrap();
            }
        };
        let aside = || {
            let folders = fs::read_dir(&*store)
                .unwrap()
                .map(|e| e.unwrap().file_name());
            folders
                .filter(|n| n.to_string_lossy().starts_with("damaged-"))
                .count()
        };
        // Nothing was ordered yet.
        set_aside_damaged_lineage(&store).unwrap();
        fill();
        set_aside_damaged_lineage(&store).unwrap();
        assert_eq!(aside(), 0);
        assert!(part("live").join("cert.pem").is_file());
        // An archive without its key.
        fs::remove_file(part("archive").join("privkey1.pem")).unwrap();
        set_aside_damaged_lineage(&store).unwrap();
        assert_eq!(aside(), 1);
        for gone in [
            part("live"),
            part("archive"),
            part("renewal").with_extension("conf"),
        ] {
            assert!(!gone.exists(), "{}", gone.display());
        }
    }

    #[test]
    fn a_failed_command_tells_what_it_wrote_to_either_output() {
        let why = "  Domain: whm.panel.example.com\n  Detail: DNS problem: NXDOMAIN\n";
        let all = said(why, "Some challenges have failed.\n");
        assert_eq!(
            all,
            "Domain: whm.panel.example.com\n  Detail: DNS problem: NXDOMAIN\nSome challenges have failed."
        );
        assert_eq!(
            said("", " nginx: [emerg] bind() failed\n"),
            "nginx: [emerg] bind() failed"
        );
    }

    #[test]
    fn only_a_conflict_in_the_loaded_sites_stops_an_apply() {
        let http2 = "nginx: [warn] the \"listen ... http2\" directive is deprecated, use the \"http2\" directive instead in /etc/nginx/sites-enabled/000-xpanel-default.conf:4\n\
             nginx: [warn] protocol options redefined for 0.0.0.0:443 in /etc/nginx/sites-enabled/shop.example.com.conf:12\n\
             nginx: the configuration file /etc/nginx/nginx.conf syntax is ok\n\
             nginx: configuration file /etc/nginx/nginx.conf test is successful\n";
        assert!(!nginx_refuses(http2));
        for refusal in [
            "nginx: [emerg] unknown directive \"serve\" in /etc/nginx/nginx.conf:3",
            "nginx: [emerg] a duplicate listen 0.0.0.0:2087 in /etc/nginx/conf.d/a.conf:2",
            "nginx: [warn] conflicting server name \"panel.example.com\" on 0.0.0.0:443, ignored",
            "nginx: [warn] could not build optimal types_hash",
        ] {
            assert!(nginx_refuses(&format!("{http2}{refusal}\n")), "{refusal}");
        }
        let taken =
            "nginx: [warn] conflicting server name \"s1.example.test\" on 0.0.0.0:80, ignored";
        assert!(nginx_refusal(taken).starts_with("s1.example.test is served by another site"));
        assert_eq!(nginx_refusal("[emerg] x\n"), "nginx -t failed: [emerg] x");
    }

    #[test]
    fn the_status_is_not_ok_while_a_panel_port_does_not_answer() {
        let ready = listener_report(Ok(json!({ "listeningPorts": [443, 2083, 2087, 2096] })));
        assert_eq!(
            ready,
            json!({ "ok": true, "ports": [443, 2083, 2087, 2096] })
        );
        let silent = listener_report(Err(LifecycleError::prerequisite(
            "ACTIVATION_ACCEPTING_WORKER_UNOBSERVED",
            "no nginx worker listening on port 2087",
        )));
        assert_eq!(silent["ok"], false);
        assert!(silent["reason"].as_str().unwrap().contains("port 2087"));
    }

    #[test]
    fn the_ingress_include_sends_the_secret_the_api_checks_and_refuses_a_malformed_one() {
        let secret = "0123456789abcdef".repeat(4);
        let conf = render_ingress_secret_conf(format!("{secret}\n").as_bytes()).unwrap();
        assert_eq!(
            conf,
            format!("{MANAGED_MARKER}proxy_set_header X-XPanel-Ingress-Secret \"{secret}\";\n")
        );
        // The Web Disk vhosts and the management ingress include this very file.
        assert_eq!(
            PATH_INCLUDE_CONF,
            format!("{PATH_INCLUDE_DIR}/ingress-secret.conf")
        );
        for bad in [&secret[1..], &secret.to_uppercase(), "\";\nallow all;"] {
            assert!(render_ingress_secret_conf(bad.as_bytes()).is_err(), "{bad}");
        }
    }
}
