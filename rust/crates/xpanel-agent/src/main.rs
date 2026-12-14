use std::path::PathBuf;
use std::process::ExitCode;

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    tracing_subscriber::fmt::init();

    let mut config = xpanel_agent::AgentConfig::default();
    if let Ok(sock) = std::env::var("XPANEL_AGENT_SOCKET_PATH") {
        if !sock.trim().is_empty() {
            config.socket_path = PathBuf::from(sock.trim());
        }
    }
    if let Ok(state_root) = std::env::var("XPANEL_STATE_ROOT") {
        if !state_root.trim().is_empty() {
            config.state_root = PathBuf::from(state_root.trim());
        }
    }
    if let Ok(db_path) = std::env::var("XPANEL_DB_PATH") {
        if !db_path.trim().is_empty() {
            config.db_path = PathBuf::from(db_path.trim());
        }
    }

    match xpanel_agent::run(config).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!(error = %err, "xpanel-agent exited with error");
            ExitCode::FAILURE
        }
    }
}
