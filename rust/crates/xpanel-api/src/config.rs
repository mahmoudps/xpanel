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
    pub ops_assistant: bool,
    pub ops_autonomous: bool,
    pub ops_actions: Vec<String>,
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
            ops_assistant: false,
            ops_autonomous: false,
            ops_actions: Vec::new(),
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
        cfg.ops_assistant = std::env::var("XPANEL_OPS_ASSISTANT").as_deref() == Ok("1");
        if cfg.ops_assistant {
            cfg.ops_actions = crate::ops_assistant::grants(
                &std::env::var("XPANEL_OPS_ACTIONS").unwrap_or_default(),
            );
            cfg.ops_autonomous = !cfg.ops_actions.is_empty()
                && std::env::var("XPANEL_OPS_DEFAULT_MODE").as_deref() == Ok("automatic");
        }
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
