//! Listener configuration, environment resolution, MFA runtime policy, and
//! per-entrypoint route confinement (`apps/api/src/entry-points.ts`, `main.ts`).

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use url::Url;
use xpanel_core::{EntryPoint, ErrorCode, Principal, Result, XpanelError};

pub const XPANEL_BACKEND_PORT: u16 = 12083;
pub const XWHM_BACKEND_PORT: u16 = 12087;
pub const XMAIL_BACKEND_PORT: u16 = 12096;

pub const XPANEL_PUBLIC_PORT: u16 = 2083;
pub const XWHM_PUBLIC_PORT: u16 = 2087;
pub const XMAIL_PUBLIC_PORT: u16 = 2096;

pub const DEFAULT_DB_PATH: &str = "/var/lib/xpanel/control.db";
pub const DEFAULT_AGENT_SOCKET_PATH: &str = "/run/xpanel/agent.sock";
pub const DEFAULT_CLI_SOCKET_DIR: &str = "/run/xpanel-api";
pub const DEFAULT_SERVER_SECRET_FILE: &str = "/etc/xpanel/server.secret";
pub const DEFAULT_AGENT_TOKEN_FILE: &str = "/etc/xpanel/agent.token";
pub const DEFAULT_INGRESS_SECRET_FILE: &str = "/etc/xpanel/ingress.secret";

pub const MIN_SECRET_BYTES: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MfaRuntimeMode {
    Disabled,
    Optional,
}

impl MfaRuntimeMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::Optional => "optional",
        }
    }

    pub fn capture_from_env() -> Self {
        match std::env::var("XPANEL_ENV").ok().as_deref() {
            Some("development") => Self::Disabled,
            _ => Self::Optional,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListenerBinding {
    pub entry_point: EntryPoint,
    pub addr: SocketAddr,
    pub public_origin: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiConfig {
    pub listeners: Vec<ListenerBinding>,
    pub agent_socket_path: PathBuf,
    pub state_root: PathBuf,
    pub db_path: PathBuf,
    pub cli_socket_dir: PathBuf,
    pub server_secret: Option<String>,
    pub server_secret_file: PathBuf,
    pub agent_token: Option<String>,
    pub agent_token_file: PathBuf,
    pub ingress_secret: Option<String>,
    pub ingress_secret_file: PathBuf,
    pub mfa_mode: MfaRuntimeMode,
    pub require_secure_cookies: bool,
    pub require_origin_header: bool,
    pub secure_cookies: bool,
    pub trusted_proxy_addresses: Vec<String>,
    pub home_base_dir: PathBuf,
    pub audit_log_path: Option<PathBuf>,
    pub enable_cli_sockets: bool,
    pub offline_mode: bool,
    pub qualification_mode: bool,
    pub require_ingress_secret: bool,
    pub trusted_local_only: bool,
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self {
            listeners: vec![
                ListenerBinding {
                    entry_point: EntryPoint::Xpanel,
                    addr: SocketAddr::from(([127, 0, 0, 1], XPANEL_BACKEND_PORT)),
                    public_origin: None,
                },
                ListenerBinding {
                    entry_point: EntryPoint::Xwhm,
                    addr: SocketAddr::from(([127, 0, 0, 1], XWHM_BACKEND_PORT)),
                    public_origin: None,
                },
                ListenerBinding {
                    entry_point: EntryPoint::Xmail,
                    addr: SocketAddr::from(([127, 0, 0, 1], XMAIL_BACKEND_PORT)),
                    public_origin: None,
                },
            ],
            agent_socket_path: PathBuf::from(DEFAULT_AGENT_SOCKET_PATH),
            state_root: PathBuf::from(xpanel_state::paths::STATE_ROOT),
            db_path: PathBuf::from(DEFAULT_DB_PATH),
            cli_socket_dir: PathBuf::from(DEFAULT_CLI_SOCKET_DIR),
            server_secret: None,
            server_secret_file: PathBuf::from(DEFAULT_SERVER_SECRET_FILE),
            agent_token: None,
            agent_token_file: PathBuf::from(DEFAULT_AGENT_TOKEN_FILE),
            ingress_secret: None,
            ingress_secret_file: PathBuf::from(DEFAULT_INGRESS_SECRET_FILE),
            mfa_mode: MfaRuntimeMode::capture_from_env(),
            require_secure_cookies: true,
            require_origin_header: true,
            secure_cookies: false,
            trusted_proxy_addresses: Vec::new(),
            home_base_dir: PathBuf::from("/home"),
            audit_log_path: None,
            enable_cli_sockets: true,
            offline_mode: false,
            qualification_mode: false,
            require_ingress_secret: false,
            trusted_local_only: false,
        }
    }
}

impl ApiConfig {
    /// Loads listener bindings, paths, and runtime policy from environment variables.
    pub fn from_env() -> Result<Self> {
        let mut cfg = Self::default();
        let host_str = std::env::var("XPANEL_HOST").unwrap_or_else(|_| "127.0.0.1".to_string());
        let host: IpAddr = match host_str.as_str() {
            "127.0.0.1" => IpAddr::V4(Ipv4Addr::LOCALHOST),
            "::1" => IpAddr::V6(Ipv6Addr::LOCALHOST),
            _ => {
                return Err(XpanelError::new(
                    ErrorCode::PreconditionFailed,
                    "entrypoint listeners must bind an explicit loopback address",
                ));
            }
        };

        let specs = [
            (
                EntryPoint::Xpanel,
                "XPANEL_PANEL_PORT",
                XPANEL_BACKEND_PORT,
                "XPANEL_PANEL_PUBLIC_ORIGIN",
            ),
            (
                EntryPoint::Xwhm,
                "XPANEL_WHM_PORT",
                XWHM_BACKEND_PORT,
                "XPANEL_WHM_PUBLIC_ORIGIN",
            ),
            (
                EntryPoint::Xmail,
                "XPANEL_MAIL_PORT",
                XMAIL_BACKEND_PORT,
                "XPANEL_MAIL_PUBLIC_ORIGIN",
            ),
        ];

        let mut listeners = Vec::with_capacity(3);
        let mut ports = HashSet::new();
        let mut origin_hosts = HashSet::new();

        let is_production = std::env::var("XPANEL_ENV").ok().as_deref() != Some("development");
        for (ep, port_env, default_port, origin_env) in specs {
            let port = match std::env::var(port_env) {
                Ok(raw) => {
                    let parsed: u16 = raw.parse().map_err(|_| {
                        XpanelError::new(
                            ErrorCode::PreconditionFailed,
                            format!("{port_env} must be an integer port"),
                        )
                    })?;
                    if parsed == 0 {
                        return Err(XpanelError::new(
                            ErrorCode::PreconditionFailed,
                            "entrypoint listener ports must be distinct integers in 1..65535",
                        ));
                    }
                    parsed
                }
                Err(_) => default_port,
            };
            if !ports.insert(port) {
                return Err(XpanelError::new(
                    ErrorCode::PreconditionFailed,
                    "entrypoint listener ports must be distinct integers in 1..65535",
                ));
            }

            let public_origin = match std::env::var(origin_env) {
                Ok(raw) if !raw.trim().is_empty() => {
                    let parsed = validate_https_origin(&raw, origin_env)?;
                    if let Some(h) = parsed.host_str()
                        && !origin_hosts.insert(h.to_ascii_lowercase())
                    {
                        return Err(XpanelError::new(
                            ErrorCode::PreconditionFailed,
                            "the xPanel, xWHM and xMail origins must use three distinct hostnames",
                        ));
                    }
                    Some(raw)
                }
                _ if is_production => {
                    return Err(XpanelError::new(
                        ErrorCode::PreconditionFailed,
                        format!("{origin_env} must be an exact HTTPS origin with an explicit port"),
                    ));
                }
                _ => None,
            };

            listeners.push(ListenerBinding {
                entry_point: ep,
                addr: SocketAddr::new(host, port),
                public_origin,
            });
        }
        cfg.listeners = listeners;

        if let Ok(val) = std::env::var("XPANEL_DB_PATH")
            && !val.trim().is_empty()
        {
            cfg.db_path = PathBuf::from(val);
        }
        if let Ok(val) = std::env::var("XPANEL_STATE_DIR")
            && !val.trim().is_empty()
        {
            cfg.state_root = PathBuf::from(val);
        }
        if let Ok(val) = std::env::var("XPANEL_AGENT_SOCKET")
            && !val.trim().is_empty()
        {
            cfg.agent_socket_path = PathBuf::from(val);
        }
        if let Ok(val) = std::env::var("XPANEL_CLI_SOCKET_DIR")
            && !val.trim().is_empty()
        {
            cfg.cli_socket_dir = PathBuf::from(val);
        }
        if let Ok(val) = std::env::var("XPANEL_HOME_BASE_DIR")
            && !val.trim().is_empty()
        {
            cfg.home_base_dir = PathBuf::from(val);
        }
        if let Ok(val) = std::env::var("XPANEL_AUDIT_LOG_PATH")
            && !val.trim().is_empty()
        {
            cfg.audit_log_path = Some(PathBuf::from(val));
        }
        if let Ok(val) = std::env::var("XPANEL_SERVER_SECRET_FILE")
            && !val.trim().is_empty()
        {
            cfg.server_secret_file = PathBuf::from(val);
        }
        if let Ok(val) = std::env::var("XPANEL_AGENT_TOKEN_FILE")
            && !val.trim().is_empty()
        {
            cfg.agent_token_file = PathBuf::from(val);
        }
        if let Ok(val) = std::env::var("XPANEL_INGRESS_SECRET_FILE")
            && !val.trim().is_empty()
        {
            cfg.ingress_secret_file = PathBuf::from(val);
        }
        if let Ok(val) = std::env::var("XPANEL_TRUSTED_PROXIES") {
            cfg.trusted_proxy_addresses = val
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
        }
        cfg.require_ingress_secret = match std::env::var("XPANEL_REQUIRE_INGRESS_SECRET") {
            Ok(v) if !v.trim().is_empty() => v == "1" || v.eq_ignore_ascii_case("true"),
            _ => is_production,
        };
        if let Ok(v) = std::env::var("XPANEL_SECURE_COOKIES")
            && !v.trim().is_empty()
        {
            cfg.secure_cookies = v == "1" || v.eq_ignore_ascii_case("true");
        }
        if let Ok(v) = std::env::var("XPANEL_REQUIRE_SECURE_COOKIES")
            && !v.trim().is_empty()
        {
            cfg.require_secure_cookies = v == "1" || v.eq_ignore_ascii_case("true");
        }
        if let Ok(v) = std::env::var("XPANEL_REQUIRE_ORIGIN_HEADER")
            && !v.trim().is_empty()
        {
            cfg.require_origin_header = v == "1" || v.eq_ignore_ascii_case("true");
        }
        cfg.offline_mode = std::env::var("XPANEL_OFFLINE_MODE")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        cfg.qualification_mode = std::env::var("XPANEL_QUALIFICATION_MODE")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        Ok(cfg)
    }

    pub fn listener_for(&self, entry_point: EntryPoint) -> Option<&ListenerBinding> {
        self.listeners.iter().find(|l| l.entry_point == entry_point)
    }

    pub fn public_origins_map(&self) -> BTreeMap<EntryPointKey, String> {
        let mut map = BTreeMap::new();
        for l in &self.listeners {
            if let Some(origin) = &l.public_origin {
                map.insert(EntryPointKey(l.entry_point), origin.clone());
            }
        }
        map
    }

    pub fn handoff_target_origin(&self, from: EntryPoint) -> Option<String> {
        match from {
            EntryPoint::Xwhm => self
                .listener_for(EntryPoint::Xpanel)
                .and_then(|l| l.public_origin.clone()),
            EntryPoint::Xpanel => self
                .listener_for(EntryPoint::Xmail)
                .and_then(|l| l.public_origin.clone()),
            EntryPoint::Xmail => None,
        }
    }

    pub fn handoff_issuer_origin(&self, at: EntryPoint) -> Option<String> {
        match at {
            EntryPoint::Xpanel => self
                .listener_for(EntryPoint::Xwhm)
                .and_then(|l| l.public_origin.clone()),
            EntryPoint::Xmail => self
                .listener_for(EntryPoint::Xpanel)
                .and_then(|l| l.public_origin.clone()),
            EntryPoint::Xwhm => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EntryPointKey(pub EntryPoint);

impl EntryPointKey {
    const fn rank(self) -> u8 {
        match self.0 {
            EntryPoint::Xpanel => 0,
            EntryPoint::Xwhm => 1,
            EntryPoint::Xmail => 2,
        }
    }
}

impl Ord for EntryPointKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.rank().cmp(&other.rank())
    }
}

impl PartialOrd for EntryPointKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

pub fn validate_https_origin(raw: &str, name: &str) -> Result<Url> {
    let parsed = Url::parse(raw).map_err(|_| {
        XpanelError::new(
            ErrorCode::PreconditionFailed,
            format!("{name} must be an exact HTTPS origin"),
        )
    })?;
    let origin = parsed.origin().ascii_serialization();
    if parsed.scheme() != "https" || origin != raw || parsed.port().is_none() {
        return Err(XpanelError::new(
            ErrorCode::PreconditionFailed,
            format!("{name} must be an exact HTTPS origin with an explicit port"),
        ));
    }
    Ok(parsed)
}

pub fn load_secret_from_opt_or_file(
    inline: Option<&str>,
    path: &Path,
    label: &str,
) -> Result<String> {
    let raw = match inline {
        Some(s) => s.to_string(),
        None => std::fs::read_to_string(path).map_err(|err| {
            XpanelError::new(
                ErrorCode::PreconditionFailed,
                format!(
                    "failed to read {label} credential file {}: {err}",
                    path.display()
                ),
            )
        })?,
    };
    let trimmed = raw.trim().to_string();
    if trimmed.len() < MIN_SECRET_BYTES {
        return Err(XpanelError::new(
            ErrorCode::PreconditionFailed,
            format!("a protected {label} credential of at least 32 bytes is required"),
        ));
    }
    Ok(trimmed)
}

pub fn entry_point_name(ep: EntryPoint) -> &'static str {
    match ep {
        EntryPoint::Xpanel => "xpanel",
        EntryPoint::Xwhm => "xwhm",
        EntryPoint::Xmail => "xmail",
    }
}

pub fn entry_point_home(ep: EntryPoint) -> &'static str {
    match ep {
        EntryPoint::Xpanel => "/panel",
        EntryPoint::Xwhm => "/whm",
        EntryPoint::Xmail => "/mail",
    }
}

pub fn entry_point_public_port(ep: EntryPoint) -> u16 {
    match ep {
        EntryPoint::Xpanel => XPANEL_PUBLIC_PORT,
        EntryPoint::Xwhm => XWHM_PUBLIC_PORT,
        EntryPoint::Xmail => XMAIL_PUBLIC_PORT,
    }
}

pub fn cli_command_for(ep: EntryPoint) -> Option<&'static str> {
    match ep {
        EntryPoint::Xpanel => Some("xuapi"),
        EntryPoint::Xwhm => Some("xwhmapi"),
        EntryPoint::Xmail => None,
    }
}

/// Mailbox sign-ins persist a `user` principal named `mbx<28 hex chars>` or an email address.
pub fn is_mailbox_principal_username(username: &str) -> bool {
    if username.contains('@') {
        return true;
    }
    let bytes = username.as_bytes();
    bytes.len() == 31
        && bytes[..3].eq_ignore_ascii_case(b"mbx")
        && bytes[3..].iter().all(|b| b.is_ascii_hexdigit())
}

pub fn entry_point_allows_role(ep: EntryPoint, kind: &str) -> bool {
    match ep {
        EntryPoint::Xpanel | EntryPoint::Xmail => kind == "user",
        EntryPoint::Xwhm => kind == "root" || kind == "reseller",
    }
}

pub fn entry_point_admits_principal(ep: EntryPoint, kind: &str, username: &str) -> bool {
    if !entry_point_allows_role(ep, kind) {
        return false;
    }
    if kind == "user" {
        return (ep == EntryPoint::Xmail) == is_mailbox_principal_username(username);
    }
    true
}

pub fn entry_point_admits_core_principal(ep: EntryPoint, principal: &Principal) -> bool {
    match principal {
        Principal::Root { username, .. } => entry_point_admits_principal(ep, "root", username),
        Principal::Reseller { username, .. } => {
            entry_point_admits_principal(ep, "reseller", username)
        }
        Principal::User { username, .. } => entry_point_admits_principal(ep, "user", username),
    }
}

pub fn is_uuid_lower_or_mixed(s: &str) -> bool {
    uuid::Uuid::parse_str(s).is_ok() && s.len() == 36
}

pub fn is_hex_lower(s: &str, min_len: usize, max_len: usize) -> bool {
    s.len() >= min_len
        && s.len() <= max_len
        && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Listener confinement mirroring `apps/api/src/entry-points.ts` `entryPointAllowsApiRoute`.
pub fn entry_point_allows_api_route(ep: EntryPoint, pathname: &str, method: &str) -> bool {
    if method == "GET" && pathname == "/api/health" {
        return true;
    }
    if pathname == "/api/internal/ingress-gate" {
        return true;
    }
    if pathname == "/api/dav/authorize" {
        return ep == EntryPoint::Xpanel && method == "GET";
    }
    if pathname == "/api/auth/ui-preferences" || pathname == "/api/auth/personal-preferences" {
        return method == "GET" || method == "PUT";
    }
    if crate::session::is_ui_theme_stylesheet(pathname) {
        return method == "GET";
    }
    if pathname == "/api/auth/sessions" {
        return ep == EntryPoint::Xpanel && method == "GET";
    }
    if pathname == "/api/auth/sessions/revoke-others" {
        return ep == EntryPoint::Xpanel && method == "POST";
    }
    if let Some(id) = pathname.strip_prefix("/api/auth/sessions/")
        && !id.contains('/')
        && is_uuid_lower_or_mixed(id)
    {
        return ep == EntryPoint::Xpanel && method == "DELETE";
    }
    // A token's own routes: who it is, and MCP. Both refuse anything but an API token or a session.
    if pathname == "/api/access" {
        return ep != EntryPoint::Xmail && method == "GET";
    }
    if pathname == "/api/mcp" {
        return ep != EntryPoint::Xmail;
    }
    if pathname == "/api/auth/api-tokens" {
        return ep != EntryPoint::Xmail && (method == "GET" || method == "POST");
    }
    if pathname == "/api/auth/api-tokens/revoke" {
        return ep != EntryPoint::Xmail && method == "POST";
    }
    if let Some(rest) = pathname.strip_prefix("/api/auth/api-tokens/") {
        if let Some(id) = rest.strip_suffix("/revoke") {
            if !id.contains('/') && is_uuid_lower_or_mixed(id) {
                return ep != EntryPoint::Xmail && method == "POST";
            }
        } else if !rest.contains('/') && is_uuid_lower_or_mixed(rest) {
            return ep != EntryPoint::Xmail && method == "PATCH";
        }
    }
    if pathname == "/api/auth/security-questions"
        || pathname == "/api/auth/security-questions/addresses"
        || pathname == "/api/auth/oidc/start"
        || pathname == "/api/auth/oidc/callback"
        || pathname == "/api/auth/oidc/pending"
        || pathname == "/api/auth/external-identities"
        || pathname == "/api/auth/external-identities/start"
    {
        return ep != EntryPoint::Xmail;
    }
    if let Some(id) = pathname.strip_prefix("/api/auth/external-identities/")
        && !id.contains('/')
        && is_uuid_lower_or_mixed(id)
    {
        return ep != EntryPoint::Xmail;
    }
    if let Some(rest) = pathname.strip_prefix("/api/auth/") {
        return matches!(
            rest,
            "login"
                | "logout"
                | "me"
                | "context"
                | "change-password"
                | "password"
                | "2fa/setup"
                | "2fa/enable"
                | "2fa/disable"
                | "2fa/verify"
                | "mfa/setup"
                | "mfa/enable"
                | "mfa/disable"
                | "mfa/verify"
                | "mfa/recovery"
                | "team/password"
        );
    }
    if pathname == "/api/handoff/xpanel" {
        return ep == EntryPoint::Xwhm && method == "POST";
    }
    if pathname == "/api/handoff/xmail" {
        return ep == EntryPoint::Xpanel && method == "POST";
    }
    if pathname == "/api/integrations/whmcs" || pathname == "/api/integrations/whmcs/provision" {
        return ep == EntryPoint::Xwhm && method == "POST";
    }
    if pathname.starts_with("/api/cluster/dns/") {
        return ep == EntryPoint::Xwhm;
    }
    if ep == EntryPoint::Xmail {
        if method == "GET" && pathname == "/api/ws" {
            return true;
        }
        return pathname == "/api/webmail" || pathname.starts_with("/api/webmail/");
    }
    if matches!(
        pathname,
        "/api/catalog" | "/api/events/recent" | "/api/ws" | "/api/terminal/ws"
    ) {
        return method == "GET";
    }
    if pathname == "/api/metrics" {
        return ep == EntryPoint::Xwhm && method == "GET";
    }
    if pathname == "/api/admin/preferences" || pathname == "/api/admin/favorites" {
        return ep == EntryPoint::Xwhm && (method == "GET" || method == "PUT");
    }
    if pathname == "/api/admin/notifications" {
        return ep == EntryPoint::Xwhm && method == "GET";
    }
    if pathname == "/api/admin/notifications/read" {
        return ep == EntryPoint::Xwhm && method == "POST";
    }
    if pathname == "/api/domains/bulk-actions" {
        return ep == EntryPoint::Xwhm && method == "POST";
    }
    if let Some(rest) = pathname.strip_prefix("/api/domains/")
        && let Some(id) = rest.strip_suffix("/site-settings")
        && !id.is_empty()
        && !id.contains('/')
    {
        return ep == EntryPoint::Xpanel && (method == "GET" || method == "PUT");
    }
    if pathname == "/api/server/file-sharing/links" {
        return matches!(ep, EntryPoint::Xwhm | EntryPoint::Xpanel)
            && (method == "GET" || method == "POST");
    }
    if let Some(id) = pathname.strip_prefix("/api/server/file-sharing/links/")
        && let Some(hex_part) = id.strip_prefix("fsl_")
        && is_hex_lower(hex_part, 16, 16)
    {
        return matches!(ep, EntryPoint::Xwhm | EntryPoint::Xpanel) && method == "DELETE";
    }
    if ep == EntryPoint::Xwhm {
        if pathname == "/api/search" {
            return method == "GET";
        }
        if pathname == "/api/certificate-workspace"
            || pathname.starts_with("/api/certificate-workspace/")
            || pathname == "/api/security/workspace"
            || pathname == "/api/security/ssh"
            || pathname == "/api/security/ssh/keys"
        {
            return true;
        }
        return matches_first_api_segment(
            pathname,
            &[
                "server",
                "setup",
                "jobs",
                "feature-lists",
                "plans",
                "resellers",
                "accounts",
                "ips",
                "domains",
                "databases",
                "service-users",
                "dns",
                "mail",
                "backups",
                "transfers",
                "lifecycle",
                "web-features",
                "git",
                "cache",
                "containers",
                "apps",
                "analytics",
                "firewall",
                "generations",
                "reconcile",
                "audit",
            ],
        );
    }

    // xpanel branch
    if pathname == "/api/backups/files"
        || pathname.starts_with("/api/backups/files/")
        || pathname == "/api/backups/components"
        || pathname.starts_with("/api/backups/components/")
    {
        return false;
    }
    if pathname == "/api/account/preferences" {
        return method == "GET" || method == "PATCH";
    }
    if pathname == "/api/account/collaboration" {
        return method == "GET";
    }
    if pathname == "/api/account/collaboration/calendars" {
        return method == "POST";
    }
    // A calendar id is its collection name in the mailbox's DAV store.
    if let Some(id) = pathname.strip_prefix("/api/account/collaboration/calendars/")
        && !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return method == "PATCH" || method == "DELETE";
    }
    if pathname.starts_with("/api/account/") {
        return xpanel_account_route_allowed(pathname, method);
    }
    if pathname == "/api/accounts/disk-quotas"
        || pathname.starts_with("/api/accounts/admin")
        || pathname.starts_with("/api/accounts/enhancements")
        || pathname.starts_with("/api/accounts/skeleton")
        || pathname.starts_with("/api/accounts/web-templates")
    {
        return false;
    }
    if let Some(rest) = pathname.strip_prefix("/api/accounts") {
        if rest.is_empty() || (rest.starts_with('/') && !rest[1..].contains('/')) {
            return method == "GET";
        }
        if let Some(sub) = rest.strip_prefix('/')
            && let Some((_acct, tail)) = sub.split_once('/')
        {
            if tail == "files" {
                return true;
            }
            if tail == "certificates" {
                return method == "GET" || method == "POST";
            }
            if tail == "certificates/install" {
                return method == "POST";
            }
            if let Some(cid) = tail.strip_prefix("certificates/")
                && is_uuid_lower_or_mixed(cid)
            {
                return method == "DELETE";
            }
            if tail == "ssl" {
                return method == "GET";
            }
            if matches!(tail, "ssl/keys" | "ssl/csrs" | "ssl/certificates") {
                return method == "POST";
            }
            if let Some(ssl_rest) = tail.strip_prefix("ssl/")
                && let Some((kind, item)) = ssl_rest.split_once('/')
                && matches!(kind, "keys" | "csrs" | "certificates")
                && !item.is_empty()
                && item.len() <= 64
                && !item.contains('/')
            {
                return matches!(method, "GET" | "PATCH" | "DELETE");
            }
        }
    }
    if matches_first_api_segment(
        pathname,
        &[
            "domains",
            "databases",
            "service-users",
            "dns",
            "backups",
            "web-features",
            "git",
            "cache",
            "containers",
            "apps",
            "analytics",
        ],
    ) {
        return pathname != "/api/analytics/io";
    }
    if pathname == "/api/mail" || pathname.starts_with("/api/mail/") {
        return pathname != "/api/mail/ips";
    }
    false
}

fn matches_first_api_segment(pathname: &str, families: &[&str]) -> bool {
    let Some(rest) = pathname.strip_prefix("/api/") else {
        return false;
    };
    let seg = rest.split('/').next().unwrap_or("");
    families.contains(&seg)
}

fn xpanel_account_route_allowed(pathname: &str, method: &str) -> bool {
    match pathname {
        "/api/account/home"
        | "/api/account/security/summary"
        | "/api/account/site-health"
        | "/api/account/resources/live"
        | "/api/account/resources/folders"
        | "/api/account/web-disk"
        | "/api/account/calendars-contacts/connection"
        | "/api/account/calendars-contacts/connection/apple.mobileconfig"
        | "/api/account/sec/cloudflare"
        | "/api/account/sec/cloudflare/zone"
        | "/api/account/announcements"
        | "/api/account/database-insights"
        | "/api/account/ftp/sessions"
        | "/api/account/ftp/monthly-report"
        | "/api/account/optimize"
        | "/api/account/applications"
        | "/api/account/runtime/log"
        | "/api/account/file-restoration"
        | "/api/account/team-audit"
        | "/api/account/server-information"
        | "/api/account/perl-modules/log"
        | "/api/account/perl-modules/search"
        | "/api/account/traffic-monitor"
        | "/api/account/php/ini"
        | "/api/account/databases/inspect"
        | "/api/account/email/disk-usage"
        | "/api/account/developer/functions"
        | "/api/account/developer/openapi"
        | "/api/account/git/view"
        | "/api/account/mailx/mail-tools"
        | "/api/account/mailx/track-delivery"
        | "/api/account/collaboration" => method == "GET",
        "/api/account/sec/cloudflare/purge"
        | "/api/account/ftp/sessions/disconnect"
        | "/api/account/applications/jobs"
        | "/api/account/applications/recover"
        | "/api/account/traffic-monitor/block-ip"
        | "/api/account/email/connect-devices/send-instructions"
        | "/api/account/php/ini/preview"
        | "/api/account/php/ini/apply"
        | "/api/account/cron/preview"
        | "/api/account/domains/rename-primary"
        | "/api/account/databases/sql-preview"
        | "/api/account/email/disk-usage/cleanup"
        | "/api/account/developer/call"
        | "/api/account/mailx/mail-tools/learn"
        | "/api/account/mailx/mail-tools/apply"
        | "/api/account/mailx/archive/retention"
        | "/api/account/database-engines/phpmyadmin/sign-on"
        | "/api/account/database-engines/phppgadmin/sign-on"
        | "/api/account/network-tools/dns"
        | "/api/account/network-tools/ping"
        | "/api/account/network-tools/traceroute"
        | "/api/account/network-tools/port" => method == "POST",
        "/api/account/mailx/collections"
        | "/api/account/mailx/archive"
        | "/api/account/mailx/greylisting"
        | "/api/account/mailx/routing"
        | "/api/account/logs/settings"
        | "/api/account/web-stats"
        | "/api/account/sec/waf"
        | "/api/account/ftp/anonymous"
        | "/api/account/cron/mailto" => method == "GET" || method == "PUT",
        "/api/account/mailx/mail-tools/lists"
        | "/api/account/mailx/deliverability"
        | "/api/account/backups"
        | "/api/account/cron"
        | "/api/account/git"
        | "/api/account/packages"
        | "/api/account/database-remote-access"
        | "/api/account/developer"
        | "/api/account/ip-blocker"
        | "/api/account/edge-cache"
        | "/api/account/leech-protection"
        | "/api/account/team"
        | "/api/account/runtime"
        | "/api/account/perl-modules"
        | "/api/account/images"
        | "/api/account/website-backups"
        | "/api/account/virus-scan"
        | "/api/account/proxy-projects" => method == "GET" || method == "POST",
        "/api/account/ssh/keys" | "/api/account/terminal" | "/api/account/pgp" => {
            matches!(method, "GET" | "POST" | "DELETE")
        }
        "/api/account/domains/proxy-rules" => {
            matches!(method, "GET" | "POST" | "PUT" | "DELETE")
        }
        "/api/account/staging"
        | "/api/account/plugins"
        | "/api/account/website-backups/download" => method == "GET",
        "/api/account/file-restoration/browse"
        | "/api/account/file-restoration/preview"
        | "/api/account/file-restoration/restore" => method == "POST",
        "/api/account/email/connect-devices"
        | "/api/account/email/connect-devices/autoconfig.xml"
        | "/api/account/email/connect-devices/apple.mobileconfig" => method == "GET",
        "/api/account/database-engines/postgresql"
        | "/api/account/database-engines/phpmyadmin"
        | "/api/account/database-engines/phppgadmin" => method == "GET",
        "/api/account/database-engines/postgresql/users"
        | "/api/account/database-engines/postgresql/databases" => method == "POST",
        _ => {
            if let Some(rest) = pathname.strip_prefix("/api/account/git/webhook/") {
                return is_hex_lower(rest, 16, 64) && method == "POST";
            }
            if pathname.starts_with("/api/account/backups/") {
                if pathname.ends_with("/preview") || pathname.ends_with("/restore") {
                    return method == "POST";
                }
                if pathname.ends_with("/download") || pathname.ends_with("/preview.csv") {
                    return method == "GET";
                }
            }
            if let Some(rest) = pathname.strip_prefix("/api/account/cron/") {
                if is_uuid_lower_or_mixed(rest) {
                    return method == "PATCH" || method == "DELETE";
                }
                if let Some(id) = rest.strip_suffix("/status") {
                    return is_uuid_lower_or_mixed(id) && method == "GET";
                }
                if let Some(id) = rest.strip_suffix("/run") {
                    return is_uuid_lower_or_mixed(id) && method == "POST";
                }
            }
            if pathname.starts_with("/api/account/dynamic-dns") {
                return matches!(method, "GET" | "POST" | "DELETE");
            }
            if pathname.starts_with("/api/account/logs/") {
                return method == "GET";
            }
            if pathname.starts_with("/api/account/web-stats/webalizer/") {
                return method == "GET";
            }
            if let Some(rest) = pathname.strip_prefix("/api/account/staging/") {
                if is_uuid_lower_or_mixed(rest) {
                    return method == "GET";
                }
                if let Some((id, op)) = rest.split_once('/')
                    && is_uuid_lower_or_mixed(id)
                    && matches!(op, "copy" | "review" | "promote" | "discard")
                {
                    return method == "POST";
                }
            }
            if pathname.starts_with("/api/account/plugins/") {
                return method == "GET";
            }
            if let Some(rest) = pathname.strip_prefix("/api/account/announcements/")
                && let Some(id) = rest.strip_suffix("/dismiss")
            {
                return is_uuid_lower_or_mixed(id) && method == "POST";
            }
            if let Some(rest) = pathname.strip_prefix("/api/account/team/") {
                if is_uuid_lower_or_mixed(rest) {
                    return method == "PUT" || method == "DELETE";
                }
                if let Some((id, op)) = rest.split_once('/')
                    && is_uuid_lower_or_mixed(id)
                    && matches!(
                        op,
                        "suspend" | "reinstate" | "password-link" | "revoke-sessions"
                    )
                {
                    return method == "POST";
                }
            }
            if pathname.starts_with("/api/account/pgp/") {
                return matches!(method, "GET" | "POST" | "DELETE");
            }
            if let Some(rest) = pathname.strip_prefix("/api/account/database-engines/postgresql/") {
                if let Some(id) = rest
                    .strip_prefix("users/")
                    .or_else(|| rest.strip_prefix("databases/"))
                    && is_uuid_lower_or_mixed(id)
                {
                    return method == "DELETE";
                }
                if let Some(id) = rest
                    .strip_prefix("users/")
                    .and_then(|s| s.strip_suffix("/password"))
                {
                    return is_uuid_lower_or_mixed(id) && method == "POST";
                }
                if let Some(id) = rest.strip_prefix("databases/").and_then(|s| {
                    s.strip_suffix("/trash")
                        .or_else(|| s.strip_suffix("/restore"))
                }) {
                    return is_uuid_lower_or_mixed(id) && method == "POST";
                }
            }
            if pathname.starts_with("/api/account/domains/proxy-rules/") {
                return matches!(method, "GET" | "POST" | "PUT" | "DELETE");
            }
            if let Some(rest) = pathname.strip_prefix("/api/account/proxy-projects/") {
                if is_uuid_lower_or_mixed(rest) {
                    return matches!(method, "GET" | "PUT" | "DELETE");
                }
                if let Some(id) = rest.strip_suffix("/rules") {
                    return is_uuid_lower_or_mixed(id) && (method == "POST" || method == "DELETE");
                }
            }
            if let Some(rest) = pathname.strip_prefix("/api/account/domains/") {
                if let Some(id) = rest.strip_suffix("/certificate") {
                    return is_uuid_lower_or_mixed(id) && method == "GET";
                }
                if let Some(id) = rest.strip_suffix("/force-https") {
                    return is_uuid_lower_or_mixed(id) && method == "POST";
                }
                if let Some(id) = rest.strip_suffix("/redirect") {
                    return is_uuid_lower_or_mixed(id) && method == "PUT";
                }
            }
            if let Some(rest) = pathname.strip_prefix("/api/account/databases/")
                && let Some(id) = rest.strip_suffix("/charset")
            {
                return is_uuid_lower_or_mixed(id) && method == "PUT";
            }
            false
        }
    }
}

/// Routes reachable from `xuapi` / `xwhmapi` UNIX sockets (`cli-api/identity.ts`).
pub fn cli_api_allows_route(pathname: &str, method: &str) -> bool {
    if !pathname.starts_with("/api/") {
        return false;
    }
    if pathname.starts_with("/api/auth/") {
        // Root's shell may issue and manage tokens; the API still requires a person in front.
        return (pathname == "/api/auth/me" && method == "GET")
            || pathname == "/api/auth/api-tokens"
            || pathname.starts_with("/api/auth/api-tokens/");
    }
    !matches_first_api_segment(pathname, &["handoff", "integrations", "dav"])
}
