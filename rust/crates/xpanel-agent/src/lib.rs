//! Privileged host agent (`xpanel-agent`) listening on `/run/xpanel/agent.sock`
//! with `SO_PEERCRED` peer verification, host reconciler, metrics, backups, PTY sessions,
//! confined account file runner, and socket-activated `xpanel-lifecycle` upgrade coordinator.

pub mod account_files;
pub mod account_views;
pub mod backups;
pub mod compiler;
pub mod crypto_util;
pub mod db_adapter;
pub mod error;
pub mod executor;
pub mod firewall_services;
pub mod host_databases;
pub mod host_info;
pub mod host_monitoring;
pub mod host_ops;
pub mod host_php_software;
pub mod host_security_tools;
pub mod lifecycle_client;
pub mod listener;
pub mod mail_ops;
pub mod peer_auth;
pub mod ports;
pub mod reconciler;
pub mod routes;
pub mod state_store;
pub mod terminal;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::{Semaphore, watch};
use xpanel_core::{ErrorCode, OsFamily, Result, XpanelError};
use xpanel_os::{DefaultOsDetector, OsDetector, SupportedOs, SupportedOsId};
use xpanel_state::lifecycle_admission::{
    LifecycleAdmissionController, LifecycleAdmissionError, WriterAdmissionGuard,
};

use crate::account_files::{
    AccountFileRunner, DEFAULT_FILE_HELPER_BINARY, DEFAULT_FILE_WORKER_INCIDENT_DIR,
};
use crate::backups::{BackupRunController, default_backup_root};
use crate::db_adapter::SqliteAgentDb;
use crate::error::xpanel_err;
use crate::executor::LinuxHostExecutor;
use crate::host_info::{BandwidthMeterService, HostMetricsService};
use crate::lifecycle_client::{
    DEFAULT_LIFECYCLE_PUB_PATH, DEFAULT_TRUSTED_RELEASES_DIR, LifecycleClient,
};
use crate::listener::{resolve_socket_gid, serve_unix_listener};
use crate::peer_auth::{
    assert_agent_credential, load_agent_credential_file, resolve_provisioned_peer_uids,
};
use crate::ports::AgentDbPort;
use crate::reconciler::HostReconciler;
use crate::routes::{
    AgentAppState, DEFAULT_ROUTE_TIMEOUT_MS, MAX_AGENT_INFLIGHT_REQUESTS, build_router,
};
use crate::state_store::FileDesiredStateStore;
use crate::terminal::{DEFAULT_TERMINAL_PTY_HELPER, TerminalSessionManager};

pub use crate::routes::AgentAppState as AgentState;

pub const DEFAULT_AGENT_SOCKET_PATH: &str = "/run/xpanel/agent.sock";
pub const DEFAULT_LIFECYCLE_UPGRADE_SOCK: &str = "/run/xpanel-lifecycle/upgrade.sock";
pub const DEFAULT_LIFECYCLE_OPERATOR_SOCK: &str = "/run/xpanel-lifecycle/operator.sock";
pub const DEFAULT_AGENT_TOKEN_PATH: &str = "/etc/xpanel/agent.token";
pub const DEFAULT_CONTROL_DB_PATH: &str = "/var/lib/xpanel/control.db";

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
            db_path: PathBuf::from(DEFAULT_CONTROL_DB_PATH),
            allowed_peer_uids: Vec::new(),
        }
    }
}

/// Host reconciliation and service orchestration contract.
pub trait Reconciler {
    fn reconcile(&self, force: bool) -> Result<serde_json::Value>;
}

/// Host telemetry sampling contract (`verified` vs host-gated vs unavailable).
pub trait HostMetricsCollector {
    fn sample_host(&self) -> Result<serde_json::Value>;
}

pub async fn run(config: AgentConfig) -> Result<()> {
    let os = detect_supported_os()?;
    let service_token = load_service_token()?;
    let socket_group = std::env::var("XPANEL_AGENT_SOCKET_GROUP")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "xpanel-agent".to_string());
    let socket_gid = resolve_socket_gid(&socket_group)?;
    let allowed_peer_uids = resolve_allowed_uids(&config.allowed_peer_uids, socket_gid)?;

    if let Some(parent) = config.db_path.parent()
        && !parent.exists()
    {
        fs::create_dir_all(parent).map_err(|e| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!(
                    "Failed creating database directory {}: {e}",
                    parent.display()
                ),
            )
        })?;
    }

    let sqlite_db = SqliteAgentDb::open(&config.db_path, &config.state_root)?;
    let db: Arc<dyn AgentDbPort> = Arc::new(sqlite_db);
    let store = Arc::new(FileDesiredStateStore::new(&config.state_root));
    let executor = Arc::new(LinuxHostExecutor::default());

    let quota_fs =
        first_env_str(&["XPANEL_QUOTA_FS", "XPANEL_QUOTA_FILESYSTEM"]).filter(|s| s != "none");
    let reconciler = Arc::new(HostReconciler::new(
        store.clone(),
        db.clone(),
        executor.clone(),
        os.clone(),
        quota_fs,
    ));
    let metrics = Arc::new(HostMetricsService::new(executor.clone(), db.clone()));
    let bandwidth = Arc::new(BandwidthMeterService::new(store.clone()));

    let helper_bin = first_env_path(
        &["XPANEL_FILE_HELPER_BINARY", "XPANEL_FILE_HELPER_PATH"],
        DEFAULT_FILE_HELPER_BINARY,
    );
    let incident_dir = first_env_path(
        &[
            "XPANEL_FILE_WORKER_INCIDENT_DIR",
            "XPANEL_FILE_INCIDENT_DIR",
        ],
        DEFAULT_FILE_WORKER_INCIDENT_DIR,
    );
    let file_runner = match AccountFileRunner::initialize(&helper_bin, &incident_dir) {
        Ok(Some(runner)) => Some(Arc::new(runner)),
        Ok(None) => {
            tracing::warn!(
                helper = %helper_bin.display(),
                "account file helper binary not present; file operations disabled"
            );
            None
        }
        Err(err) => {
            tracing::error!(
                error = %err,
                helper = %helper_bin.display(),
                "account file helper integrity check failed; file operations disabled"
            );
            None
        }
    };

    let terminal_bin = first_env_path(
        &["XPANEL_TERMINAL_PTY_BINARY", "XPANEL_TERMINAL_HELPER_PATH"],
        DEFAULT_TERMINAL_PTY_HELPER,
    );
    let terminal = Arc::new(TerminalSessionManager::initialize(terminal_bin));

    let backup_root = default_backup_root();
    let backups = Arc::new(BackupRunController::new(
        store.clone(),
        db.clone(),
        executor.clone(),
        backup_root.clone(),
    ));

    let upgrade_sock = env_path(
        "XPANEL_LIFECYCLE_UPGRADE_SOCK",
        DEFAULT_LIFECYCLE_UPGRADE_SOCK,
    );
    let operator_sock = env_path(
        "XPANEL_LIFECYCLE_OPERATOR_SOCK",
        DEFAULT_LIFECYCLE_OPERATOR_SOCK,
    );
    let launcher_pub = env_path("XPANEL_LIFECYCLE_PUB_PATH", DEFAULT_LIFECYCLE_PUB_PATH);
    let trusted_releases = env_path("XPANEL_TRUSTED_RELEASES_DIR", DEFAULT_TRUSTED_RELEASES_DIR);
    let lifecycle = Arc::new(LifecycleClient::new(
        upgrade_sock,
        operator_sock,
        launcher_pub,
        trusted_releases,
        store.clone(),
        db.clone(),
        executor.clone(),
        backups.clone(),
    ));

    let route_timeout_ms = std::env::var("XPANEL_AGENT_ROUTE_TIMEOUT_MS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&v| v >= 1_000)
        .unwrap_or(DEFAULT_ROUTE_TIMEOUT_MS);

    let admission = Arc::new(LifecycleAdmissionController::new());
    let fenced = Arc::new(AtomicBool::new(false));
    let _participant_handle = if should_start_lifecycle_participant(&admission) {
        let fence_flag = fenced.clone();
        Some(
            admission
                .start_participant(
                    "agent",
                    Some(Arc::new(move || {
                        fence_flag.store(true, Ordering::SeqCst);
                    })),
                )
                .map_err(|err| {
                    xpanel_err(
                        ErrorCode::PreconditionFailed,
                        format!(
                            "failed starting lifecycle-admission-v1 participant socket: {err:?}"
                        ),
                    )
                })?,
        )
    } else {
        None
    };

    let state = Arc::new(AgentAppState {
        service_token,
        allowed_peer_uids: allowed_peer_uids.clone(),
        os,
        store: store.clone(),
        db: db.clone(),
        executor,
        reconciler: reconciler.clone(),
        metrics: metrics.clone(),
        bandwidth: bandwidth.clone(),
        file_runner,
        terminal: terminal.clone(),
        backups,
        backup_root,
        lifecycle: lifecycle.clone(),
        admission: admission.clone(),
        fenced: fenced.clone(),
        inflight_semaphore: Arc::new(Semaphore::new(MAX_AGENT_INFLIGHT_REQUESTS)),
        route_timeout_ms,
    });

    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    // Background telemetry sampler & retention loop
    let bg_metrics = metrics;
    let bg_reconciler = reconciler;
    let bg_bandwidth = bandwidth;
    let bg_admission = admission.clone();
    let bg_fenced = fenced.clone();
    let bg_lifecycle = lifecycle.clone();
    let mut metrics_shutdown = shutdown_rx.clone();
    let metrics_task = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(60));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    if bg_fenced.load(Ordering::SeqCst) || bg_lifecycle.is_fenced() {
                        tracing::debug!("metrics tick skipped: lifecycle fenced");
                        continue;
                    }
                    let _writer_guard = match try_enter_writer_async(&bg_admission).await {
                        Ok(guard) => guard,
                        Err(err) => {
                            tracing::debug!(error = ?err, "metrics tick skipped: writer admission unavailable");
                            continue;
                        }
                    };
                    if let Err(err) = bg_metrics.collect_once().await {
                        tracing::debug!(error = %err, "host metrics sample skipped");
                    }
                    if let Err(err) = bg_reconciler.collect_account_metrics().await {
                        tracing::debug!(error = %err, "account metrics sample skipped");
                    }
                    if let Err(err) = bg_bandwidth.collect_once().await {
                        tracing::debug!(error = %err, "bandwidth sample skipped");
                    }
                }
                _ = metrics_shutdown.changed() => {
                    if *metrics_shutdown.borrow() {
                        break;
                    }
                }
            }
        }
    });

    // Background terminal session authorization sweep
    let bg_terminal = terminal.clone();
    let bg_db = db;
    let bg_store = store;
    let bg_term_admission = admission;
    let bg_term_fenced = fenced;
    let bg_term_lifecycle = lifecycle;
    let mut term_shutdown = shutdown_rx.clone();
    let term_task = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(30));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    if bg_term_fenced.load(Ordering::SeqCst) || bg_term_lifecycle.is_fenced() {
                        continue;
                    }
                    let _writer_guard = match try_enter_writer_async(&bg_term_admission).await {
                        Ok(guard) => guard,
                        Err(_) => continue,
                    };
                    let _ = bg_terminal
                        .revoke_unauthorized(bg_db.as_ref(), &bg_store)
                        .await;
                }
                _ = term_shutdown.changed() => {
                    if *term_shutdown.borrow() {
                        break;
                    }
                }
            }
        }
    });

    // Background heap trim loop to return transient allocations back to Linux
    let mut trim_shutdown = shutdown_rx.clone();
    let trim_task = tokio::spawn(async move {
        let mut ticker = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(2),
            Duration::from_secs(15),
        );
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    // SAFETY: Periodic glibc heap trim frees unused pages back to the kernel.
                    unsafe {
                        libc::malloc_trim(0);
                    }
                }
                _ = trim_shutdown.changed() => {
                    if *trim_shutdown.borrow() {
                        break;
                    }
                }
            }
        }
    });

    // OS shutdown signals (SIGINT / SIGTERM)
    let sig_tx = shutdown_tx.clone();
    tokio::spawn(async move {
        wait_for_shutdown_signal().await;
        tracing::info!("shutdown signal received; stopping xpanel-agent");
        let _ = sig_tx.send(true);
    });

    let router = build_router(state);
    // SAFETY: Trim startup/DB migration allocations before serving requests.
    unsafe {
        libc::malloc_trim(0);
    }
    let serve_res = serve_unix_listener(
        &config.socket_path,
        socket_gid,
        allowed_peer_uids,
        router,
        shutdown_rx,
    )
    .await;

    let _ = shutdown_tx.send(true);
    terminal.close_all().await;
    let _ = metrics_task.await;
    let _ = term_task.await;
    let _ = trim_task.await;
    drop(_participant_handle);
    serve_res
}

fn running_in_agent_systemd_unit() -> bool {
    let Ok(cgroup) = fs::read_to_string("/proc/self/cgroup") else {
        return false;
    };
    cgroup.lines().any(|line| {
        let trimmed = line.trim();
        trimmed == "0::/system.slice/xpanel-agent.service"
            || trimmed.ends_with("/system.slice/xpanel-agent.service")
    })
}

fn should_start_lifecycle_participant(admission: &LifecycleAdmissionController) -> bool {
    admission.is_managed() && running_in_agent_systemd_unit()
}

async fn try_enter_writer_async(
    admission: &Arc<LifecycleAdmissionController>,
) -> std::result::Result<Option<WriterAdmissionGuard>, LifecycleAdmissionError> {
    let adm = admission.clone();
    match tokio::task::spawn_blocking(move || adm.try_enter_writer()).await {
        Ok(res) => res,
        Err(_) => Err(LifecycleAdmissionError::Busy),
    }
}

pub(crate) fn allow_dev_os_override_permitted(euid: u32, env_val: Option<&str>) -> bool {
    euid != 0 && env_val == Some("1")
}

fn detect_supported_os() -> Result<SupportedOs> {
    match xpanel_os::os_release::read_os_release() {
        Ok(rel) => match DefaultOsDetector.classify_release(&rel) {
            Ok(os) => Ok(os),
            Err(err) => {
                let euid = unsafe { libc::geteuid() };
                let allow_dev_os = std::env::var("XPANEL_ALLOW_DEV_OS").ok();
                if allow_dev_os_override_permitted(euid, allow_dev_os.as_deref()) {
                    tracing::warn!(error = %err, "allowing non-matrix OS due to XPANEL_ALLOW_DEV_OS=1");
                    Ok(SupportedOs {
                        family: OsFamily::Debian,
                        id: SupportedOsId::Ubuntu,
                        version_id: "24.04".to_string(),
                        major: 24,
                        codename: "noble".to_string(),
                    })
                } else {
                    Err(err)
                }
            }
        },
        Err(err) => Err(err),
    }
}

fn load_service_token() -> Result<String> {
    if let Ok(file) = std::env::var("XPANEL_AGENT_TOKEN_FILE") {
        let trimmed = file.trim();
        if !trimmed.is_empty() {
            return load_agent_credential_file(Path::new(trimmed));
        }
    }
    if let Ok(token) = std::env::var("XPANEL_AGENT_TOKEN")
        && !token.trim().is_empty()
    {
        return assert_agent_credential(token.trim());
    }
    let default_path = Path::new(DEFAULT_AGENT_TOKEN_PATH);
    if default_path.exists() {
        return load_agent_credential_file(default_path);
    }
    Err(XpanelError::new(
        ErrorCode::PreconditionFailed,
        "XPANEL_AGENT_TOKEN_FILE or XPANEL_AGENT_TOKEN is required",
    ))
}

fn resolve_allowed_uids(explicit: &[u32], socket_gid: u32) -> Result<BTreeSet<u32>> {
    let mut extra_uids: Vec<u32> = explicit.to_vec();
    if let Ok(raw) = std::env::var("XPANEL_AGENT_PEER_UIDS") {
        for part in raw.split(',') {
            if let Ok(uid) = part.trim().parse::<u32>() {
                extra_uids.push(uid);
            }
        }
    }
    let allow_root = std::env::var("XPANEL_AGENT_ALLOW_ROOT_PEER").as_deref() == Ok("1");
    resolve_provisioned_peer_uids(socket_gid, &extra_uids, allow_root)
}

fn first_env_str(names: &[&str]) -> Option<String> {
    for name in names {
        if let Ok(val) = std::env::var(name) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn first_env_path(names: &[&str], default_path: &str) -> PathBuf {
    first_env_str(names)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(default_path))
}

fn env_path(var_name: &str, default_path: &str) -> PathBuf {
    first_env_path(&[var_name], default_path)
}

async fn wait_for_shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            let _ = sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

#[cfg(test)]
mod tests {
    use super::allow_dev_os_override_permitted;

    #[test]
    fn dev_os_override_denied_for_root_and_requires_explicit_one() {
        assert!(!allow_dev_os_override_permitted(0, Some("1")));
        assert!(!allow_dev_os_override_permitted(0, None));
        assert!(!allow_dev_os_override_permitted(1000, None));
        assert!(!allow_dev_os_override_permitted(1000, Some("0")));
        assert!(!allow_dev_os_override_permitted(1000, Some("true")));
        assert!(allow_dev_os_override_permitted(1000, Some("1")));
    }
}
