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

/// `xpanel-agent read-backup <file>`: prints what the import reads in a panel backup, with no
/// server running. Exit status 0 when the backup is readable.
fn read_backup(file: &std::ffi::OsStr) -> ExitCode {
    match xpanel_agent::cpanel_import::check::check_file(std::path::Path::new(file)) {
        Ok(read) => {
            println!("{read}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("{}", err.message);
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    match args.next().as_deref().and_then(std::ffi::OsStr::to_str) {
        Some("inplace-read") => {
            // A word that is not UTF-8 is no flag the read takes: it answers with its usage.
            let words: Option<Vec<String>> = args.map(|a| a.into_string().ok()).collect();
            return ExitCode::from(xpanel_agent::cpanel_import::live::main(
                &words.unwrap_or_else(|| vec![String::new()]),
            ));
        }
        Some("read-backup") => {
            return match (args.next(), args.next()) {
                (Some(file), None) => read_backup(&file),
                _ => {
                    eprintln!("usage: xpanel-agent read-backup <file>");
                    ExitCode::FAILURE
                }
            };
        }
        // Restructures one account of an in-place migration where it lies; the engine's parts
        // run it with a job file.
        Some("inplace-adopt") => {
            let rest: Vec<String> = std::env::args_os()
                .skip(2)
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            return xpanel_agent::inplace_adopt::cli(&rest);
        }
        // Prints the script a transfer runs on a source panel, with no server running.
        Some("panel-stream-script") => {
            print!("{}", xpanel_agent::cpanel_fetch::panel_stream_script());
            return ExitCode::SUCCESS;
        }
        _ => {}
    }
    // SAFETY: Configure glibc malloc arenas, mmap threshold, and trim threshold before spawning threads.
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 2);
        libc::mallopt(libc::M_MMAP_THRESHOLD, 16 * 1024);
        libc::mallopt(libc::M_TRIM_THRESHOLD, 16 * 1024);
    }
    // Without RUST_LOG the journal has the warnings too.
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::builder()
                .with_default_directive(tracing::level_filters::LevelFilter::WARN.into())
                .from_env_lossy(),
        )
        .init();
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
