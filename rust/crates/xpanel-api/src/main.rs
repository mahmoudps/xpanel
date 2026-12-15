use std::process::ExitCode;

fn main() -> ExitCode {
    // SAFETY: Configure glibc malloc arenas, mmap, and trim thresholds before spawning threads.
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 2);
        libc::mallopt(libc::M_MMAP_THRESHOLD, 16 * 1024);
        libc::mallopt(libc::M_TRIM_THRESHOLD, 16 * 1024);
    }
    tracing_subscriber::fmt::init();
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(16)
        .thread_keep_alive(std::time::Duration::from_secs(5))
        .thread_stack_size(512 * 1024)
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
