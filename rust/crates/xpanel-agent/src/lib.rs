//! Privileged host agent (`xpanel-agent`) listening on `/run/xpanel/agent.sock`
//! with `SO_PEERCRED` peer verification, host reconciler, metrics, backups, PTY sessions,
//! and socket-activated `xpanel-lifecycle` upgrade coordination.

use std::path::PathBuf;
use xpanel_core::{ErrorCode, Result, XpanelError};

pub const DEFAULT_AGENT_SOCKET_PATH: &str = "/run/xpanel/agent.sock";
pub const DEFAULT_LIFECYCLE_UPGRADE_SOCK: &str = "/run/xpanel-lifecycle/upgrade.sock";
pub const DEFAULT_LIFECYCLE_OPERATOR_SOCK: &str = "/run/xpanel-lifecycle/operator.sock";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentConfig {
    pub socket_path: PathBuf,
    pub state_root: PathBuf,
    pub db_path: PathBuf,
    pub allowed_peer_uids: Vec<u32>,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            socket_path: PathBuf::from(DEFAULT_AGENT_SOCKET_PATH),
            state_root: PathBuf::from(xpanel_state::DEFAULT_STATE_ROOT),
            db_path: PathBuf::from("/var/lib/xpanel/xpanel.db"),
            allowed_peer_uids: Vec::new(),
        }
    }
}

/// Host reconciliation and service orchestration contract implemented in Wave 2.
pub trait Reconciler {
    fn reconcile(&self, force: bool) -> Result<serde_json::Value>;
}

/// Host telemetry sampling contract (`verified` vs host-gated vs unavailable).
pub trait HostMetricsCollector {
    fn sample_host(&self) -> Result<serde_json::Value>;
}

pub async fn run(_config: AgentConfig) -> Result<()> {
    Err(XpanelError::new(
        ErrorCode::PreconditionFailed,
        "xpanel-agent daemon is awaiting Wave 2 implementation",
    ))
}
