use std::process::ExitCode;

fn main() -> ExitCode {
    // SAFETY: Configure glibc malloc arenas, mmap, and trim thresholds before spawning threads.
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 2);
        libc::mallopt(libc::M_MMAP_THRESHOLD, 16 * 1024);
        libc::mallopt(libc::M_TRIM_THRESHOLD, 16 * 1024);
    }
    if std::env::args_os().skip(1).eq(["--list-ops-actions"]) {
        println!("{}", serde_json::json!(xpanel_api::ops_action_ids()));
        return ExitCode::SUCCESS;
    }
    tracing_subscriber::fmt::init();
    let mut builder = tokio::runtime::Builder::new_current_thread();
    // Unoptimized state writes need the standard worker stack. Keep the smaller
    // stack for optimized binaries without overriding the debug test environment.
    if !cfg!(debug_assertions) {
        builder.thread_stack_size(512 * 1024);
    }
    let runtime = match builder
        .max_blocking_threads(16)
        .thread_keep_alive(std::time::Duration::from_secs(5))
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
