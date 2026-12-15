use std::process::ExitCode;

fn main() -> ExitCode {
    // SAFETY: Configure glibc malloc arenas and trim threshold before spawning threads.
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 2);
        libc::mallopt(libc::M_TRIM_THRESHOLD, 128 * 1024);
    }
    tracing_subscriber::fmt::init();
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            tracing::error!(error = %err, "xpanel-api failed building tokio runtime");
            return ExitCode::FAILURE;
        }
    };
    runtime.block_on(async {
        let config = match xpanel_api::ApiConfig::from_env() {
            Ok(cfg) => cfg,
            Err(err) => {
                tracing::error!(error = %err, "xpanel-api failed loading configuration");
                return ExitCode::FAILURE;
            }
        };
        match xpanel_api::run(config).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                tracing::error!(error = %err, "xpanel-api exited with error");
                ExitCode::FAILURE
            }
        }
    })
}
