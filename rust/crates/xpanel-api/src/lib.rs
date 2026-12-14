//! HTTP/WS/CLI API daemon (`xpanel-api`) serving `127.0.0.1:{12083,12087,12096}`
//! (`xpanel`, `xwhm`, `xmail`) and CLI UNIX sockets (`/run/xpanel-api/*.sock`).

use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::path::PathBuf;
use xpanel_core::{EntryPoint, ErrorCode, Result, XpanelError};

pub const XPANEL_BACKEND_PORT: u16 = 12083;
pub const XWHM_BACKEND_PORT: u16 = 12087;
pub const XMAIL_BACKEND_PORT: u16 = 12096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListenerBinding {
    pub entry_point: EntryPoint,
    pub addr: SocketAddr,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiConfig {
    pub listeners: Vec<ListenerBinding>,
    pub agent_socket_path: PathBuf,
    pub state_root: PathBuf,
    pub db_path: PathBuf,
    pub cli_socket_dir: PathBuf,
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self {
            listeners: vec![
                ListenerBinding {
                    entry_point: EntryPoint::Xpanel,
                    addr: SocketAddr::from(([127, 0, 0, 1], XPANEL_BACKEND_PORT)),
                },
                ListenerBinding {
                    entry_point: EntryPoint::Xwhm,
                    addr: SocketAddr::from(([127, 0, 0, 1], XWHM_BACKEND_PORT)),
                },
                ListenerBinding {
                    entry_point: EntryPoint::Xmail,
                    addr: SocketAddr::from(([127, 0, 0, 1], XMAIL_BACKEND_PORT)),
                },
            ],
            agent_socket_path: PathBuf::from("/run/xpanel/agent.sock"),
            state_root: PathBuf::from(xpanel_state::DEFAULT_STATE_ROOT),
            db_path: PathBuf::from("/var/lib/xpanel/xpanel.db"),
            cli_socket_dir: PathBuf::from("/run/xpanel-api"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthContextResponse {
    pub surface: EntryPoint,
    pub entry_point: EntryPoint,
    pub mfa_mode: String,
    pub offline_mode: bool,
    pub handoff_failed: bool,
}

/// Pre-auth NGINX `auth_request /_xpanel_gate` outcome contract (`200`, `401`, or `403` proxy).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IngressGateOutcome {
    Allow,
    BasicAuthChallenge,
    ProxyToBackend,
}

pub trait AgentRpcClient {
    fn forward_json(&self, method: &str, path: &str, body: Option<serde_json::Value>) -> Result<serde_json::Value>;
}

pub async fn run(_config: ApiConfig) -> Result<()> {
    Err(XpanelError::new(
        ErrorCode::PreconditionFailed,
        "xpanel-api server is awaiting Wave 2 implementation",
    ))
}
