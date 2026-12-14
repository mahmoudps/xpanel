use std::process::ExitCode;

#[tokio::main(flavor = "multi_thread")]
async fn main() -> ExitCode {
    tracing_subscriber::fmt::init();
    let config = xpanel_api::ApiConfig::default();
    match xpanel_api::run(config).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!(error = %err, "xpanel-api exited with error");
            ExitCode::FAILURE
        }
    }
}
