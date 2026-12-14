use std::process::ExitCode;

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    tracing_subscriber::fmt::init();
    let config = xpanel_agent::AgentConfig::default();
    match xpanel_agent::run(config).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!(error = %err, "xpanel-agent exited with error");
            ExitCode::FAILURE
        }
    }
}
