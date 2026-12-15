use std::path::PathBuf;
use std::process::ExitCode;

fn first_non_empty_env(names: &[&str]) -> Option<PathBuf> {
    for name in names {
        if let Ok(val) = std::env::var(name) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(PathBuf::from(trimmed));
            }
        }
    }
    None
}

fn main() -> ExitCode {
    // SAFETY: Configure glibc malloc arenas, mmap threshold, and trim threshold before spawning threads.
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
            tracing::error!(error = %err, "xpanel-agent failed building tokio runtime");
            return ExitCode::FAILURE;
        }
    };
    runtime.block_on(async {
        let mut config = xpanel_agent::AgentConfig::default();
        if let Some(sock) =
            first_non_empty_env(&["XPANEL_AGENT_SOCKET", "XPANEL_AGENT_SOCKET_PATH"])
        {
            config.socket_path = sock;
        }
        if let Some(state_root) = first_non_empty_env(&["XPANEL_STATE_DIR", "XPANEL_STATE_ROOT"]) {
            config.state_root = state_root;
        }
        if let Some(db_path) = first_non_empty_env(&["XPANEL_DB_PATH"]) {
            config.db_path = db_path;
        }

        match xpanel_agent::run(config).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                tracing::error!(error = %err, "xpanel-agent exited with error");
                ExitCode::FAILURE
            }
        }
    })
}
