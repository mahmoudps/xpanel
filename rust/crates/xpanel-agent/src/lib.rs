//! Privileged host agent (`xpanel-agent`) listening on `/run/xpanel/agent.sock`
//! with `SO_PEERCRED` peer verification, host reconciler, metrics, backups, PTY sessions,
//! confined account file runner, and socket-activated `xpanel-lifecycle` upgrade coordinator.

mod account_cleanup;
mod account_database_insights;
pub mod account_files;
pub mod account_git;
pub mod account_health;
mod account_limits;
mod account_parts;
pub mod account_pgp;
mod account_pools;
mod account_rename;
pub mod account_repair;
pub mod account_runtime;
pub mod account_software;
mod account_traffic;
mod account_units;
pub mod account_views;
pub mod account_workers;
mod acme_dns;
pub mod addon_files;
pub mod alerts;
pub mod antivirus;
pub mod app_index;
mod assistant;
mod assistant_review;
pub mod autossl;
pub mod backup_restore;
pub mod backup_transport;
mod backup_verification;
pub mod backups;
mod bad_addresses;
pub mod bandwidth;
pub mod cloudflare;
mod cloudflare_waf;
pub mod compiler;
pub mod compiler_access;
mod container_data;
pub mod cpanel_fetch;
pub mod cpanel_import;
pub mod crypto_util;
pub mod ctr_apps;
pub mod ctr_compose;
pub mod ctr_policy;
pub mod ctr_workspace;
mod database_logs;
pub mod database_snapshots;
pub mod db_adapter;
pub mod db_admin;
pub mod db_mongodb;
pub mod db_profiles;
pub mod db_quota;
pub mod db_redis;
pub mod db_services;
pub mod db_switch;
pub mod db_tuning;
mod db_use;
pub mod ddns;
pub mod default_site_requests;
pub mod directory_privacy;
mod disk_limits;
mod disk_room;
pub mod dns_cluster;
pub mod dns_host;
mod dns_providers;
pub mod dns_transfer;
mod domain_proof;
pub mod dynamic_dns;
mod edge_compression;
pub mod error;
pub mod executor;
mod firewall_hits;
mod firewall_plan;
pub mod firewall_services;
pub mod fork_bomb;
mod front_certificates;
mod frp;
mod ftp_log;
pub mod ftp_sessions;
pub mod home_move;
mod host_access;
mod host_call;
pub mod host_composer;
mod host_daemons;
pub mod host_databases;
mod host_directories;
pub mod host_info;
pub mod host_jobs;
pub mod host_monitoring;
pub mod host_observer;
pub mod host_ops;
pub mod host_packages;
pub mod host_php_software;
mod host_scheduler;
pub mod host_security_tools;
pub mod host_tuning;
pub mod host_watch;
pub mod htaccess_blocks;
pub mod htaccess_editor;
pub mod htaccess_policy;
pub mod identity_provider;
pub mod inplace_adopt;
mod inplace_migration;
pub mod integrations;
pub mod job_progress;
mod journal;
mod language_runtimes;
pub mod leech_protection;
pub mod lifecycle_client;
mod lifecycle_hooks;
mod linux_tools;
pub mod listener;
mod log_cleanup;
pub mod log_rotation;
pub mod log_security;
pub mod mail_calendar;
mod mail_certificate;
pub mod mail_collections;
pub mod mail_contacts;
mod mail_domains;
pub mod mail_holds;
pub mod mail_log;
pub mod mail_maintenance;
pub mod mail_marketing;
pub mod mail_messages;
pub mod mail_ops;
pub mod mail_policy;
mod mail_pull;
pub mod mail_quality;
pub mod mail_quarantine;
pub mod mail_queue;
mod mail_receipts;
mod mail_reports;
pub mod mail_server;
pub mod mail_trace;
pub mod mariadb_grants;
pub mod mariadb_ops;
pub mod mariadb_upgrade;
mod metrics_text;
pub mod mongo_wire;
pub mod mta_sts;
pub mod network_tools;
mod nightly;
pub mod opendkim;
mod ops_health;
mod ops_https;
mod ops_maintenance;
pub mod outbound_usage;
mod outgoing;
mod owasp_rules;
pub mod page_cache;
pub mod panel_binding;
pub mod panel_snapshots;
mod pear;
pub mod peer_auth;
pub mod php_functions;
pub mod php_refresh;
pub mod php_slow_log;
pub mod phpmyadmin;
pub mod phppgadmin;
pub mod portable_archive;
pub mod ports;
pub mod postgres;
mod process_killer;
mod process_log;
mod protection;
pub mod protection_history;
mod provider_records;
mod public_fetch;
pub mod reconciler;
pub mod recovery;
pub mod recovery_key;
pub mod release_apply;
pub mod release_channel;
pub mod release_packages;
mod removed_backups;
mod repair_areas;
pub mod repair_center;
mod reputation;
pub mod restic;
pub mod root_identity;
pub mod root_ssh_keys;
pub mod routes;
pub mod schedulers;
mod secondary_dns;
mod security_updates;
pub mod selinux;
pub mod server_events;
pub mod server_health;
mod server_logs;
pub mod server_network;
pub mod server_restore;
pub mod service_detail;
mod share_links;
pub mod shell_jail;
pub mod signed_files;
pub mod site_applications;
mod site_cleaner;
mod site_cookies;
pub mod site_copy;
pub mod site_expiry;
mod site_health;
pub mod site_publisher;
mod site_quota;
mod slow_queries;
mod source_builds;
pub mod ssh_autoban;
pub mod ssh_host;
pub mod ssh_login_alarm;
pub mod ssl_store;
pub mod staging;
pub mod state_store;
mod support_summary;
mod system_files;
pub mod system_updates;
mod systemd_run;
mod table_files;
pub mod terminal;
#[cfg(test)]
pub(crate) mod test_dir;
mod traffic_limits;
pub mod transfer_source;
pub mod transfer_tasks;
pub mod trusted_proxies;
mod unit_states;
pub mod updater;
pub mod waf;
mod waf_events;
mod waf_sensor;
mod waf_vendors;
mod waiting;
pub mod web_apps;
pub mod web_directives;
pub mod web_engine;
pub mod web_stack;
pub mod web_stats;
mod web_status;
pub mod website_backups;
mod weekly_report;
pub mod wordpress;
mod work_place;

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
use crate::bandwidth::BandwidthMeterService;
use crate::db_adapter::SqliteAgentDb;
use crate::error::xpanel_err;
use crate::executor::LinuxHostExecutor;
use crate::host_info::HostMetricsService;
use crate::lifecycle_client::{DEFAULT_LIFECYCLE_PUB_PATH, DEFAULT_RELEASES_DIR, LifecycleClient};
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
            state_root: PathBuf::from(xpanel_state::paths::STATE_ROOT),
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

    // The new release moves the desired state into the account tree before anything reads it:
    // the lifecycle that installs a release is the previous one, which may not know the move.
    let user_principals = xpanel_db::repos::principals::user_principal_accounts(&config.db_path)?;
    if let Some(moved) =
        xpanel_state::layout_move::move_state_layout(&config.state_root, &user_principals)?
    {
        tracing::info!(
            backup = %moved.backup.display(),
            written = moved.written.len(),
            retired = moved.retired.len(),
            dropped = moved.dropped,
            "desired state moved into the scoped layout"
        );
    }
    let changed =
        xpanel_state::StateStore::from_root(&config.state_root).migrate_feature_lists()?;
    if changed > 0 {
        tracing::info!(changed, "feature lists migrated to account feature ids");
    }
    let default_web = serde_json::to_value(xpanel_os::ServerWebSettings::default())
        .and_then(serde_json::from_value)
        .map_err(|e| xpanel_err(ErrorCode::ServiceUnavailable, e.to_string()))?;
    if xpanel_state::StateStore::from_root(&config.state_root).migrate_upload_limit(&default_web)? {
        tracing::info!("the firewall's body limit is now the web server's largest upload");
    }
    let limited =
        xpanel_state::StateStore::from_root(&config.state_root).migrate_site_isolation()?;
    if limited > 0 {
        tracing::info!(
            limited,
            "PHP of these sites is limited to the site's folder"
        );
    }
    let sqlite_db = SqliteAgentDb::open(&config.db_path, &config.state_root)?;
    let db: Arc<dyn AgentDbPort> = Arc::new(sqlite_db);
    let store = Arc::new(FileDesiredStateStore::new(&config.state_root));
    let executor = Arc::new(LinuxHostExecutor::default());

    let reconciler = Arc::new(HostReconciler::new(
        store.clone(),
        db.clone(),
        executor.clone(),
        os.clone(),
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
    // Backup and restore jobs left running by a stopped agent have an unknown outcome.
    let kept = crate::recovery::left_behind(&backup_root);
    crate::database_snapshots::discard_unfinished(&backup_root);
    backups.tracked().settle_interrupted(&kept).await;
    mail_pull::forget_cut_runs();
    if let Err(e) = backups.settle_cut_run() {
        tracing::warn!(error = %e.message, "the backup run a restart cut could not be recorded");
    }
    // Only a state that holds accounts tells which archives have none.
    if let Ok(held) = store.read_snapshot()
        && !held.accounts.is_empty()
    {
        let mut names = account_rename::changing_names();
        names.extend(held.accounts.into_iter().map(|a| a.account.username));
        let unowned =
            crate::removed_backups::set_aside_unowned(&backup_root, |name| names.contains(name));
        if !unowned.is_empty() {
            tracing::warn!(usernames = ?unowned, "archives without an account were set aside");
        }
    }
    // What those jobs staged is of no use to a later one, and no job runs yet.
    for dir in [
        crate::backup_restore::BACKUP_STAGING_DIR,
        crate::backups::RESTORE_STAGING_DIR,
    ] {
        let _ = std::fs::remove_dir_all(dir);
    }
    crate::backups::spawn_scheduler(backups.clone());

    let upgrade_sock = env_path(
        "XPANEL_LIFECYCLE_UPGRADE_SOCK",
        DEFAULT_LIFECYCLE_UPGRADE_SOCK,
    );
    let operator_sock = env_path(
        "XPANEL_LIFECYCLE_OPERATOR_SOCK",
        DEFAULT_LIFECYCLE_OPERATOR_SOCK,
    );
    let launcher_pub = env_path("XPANEL_LIFECYCLE_PUB_PATH", DEFAULT_LIFECYCLE_PUB_PATH);
    let releases_dir = env_path("XPANEL_RELEASES_DIR", DEFAULT_RELEASES_DIR);
    let lifecycle = Arc::new(LifecycleClient::new(
        upgrade_sock,
        operator_sock,
        launcher_pub,
        releases_dir,
        db.clone(),
        executor.clone(),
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

    let jobs = {
        let flag = fenced.clone();
        let lifecycle = lifecycle.clone();
        crate::host_jobs::HostJobRunner::start(
            db.clone(),
            Arc::new(crate::host_jobs::HostStepRunner),
            Arc::new(move || flag.load(Ordering::SeqCst) || lifecycle.is_fenced()),
        )
    };
    match jobs.recover().await {
        Ok(0) => {}
        Ok(n) => tracing::warn!(
            jobs = n,
            "host jobs interrupted by restart were marked failed"
        ),
        Err(e) => {
            tracing::warn!(error = %e.message, "host job recovery could not read the job table")
        }
    }
    if !lifecycle.is_fenced() {
        settle_interrupted_apply(reconciler.clone(), admission.clone());
    }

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
        jobs,
        inflight_semaphore: Arc::new(Semaphore::new(MAX_AGENT_INFLIGHT_REQUESTS)),
        long_work_semaphore: Arc::new(Semaphore::new(MAX_AGENT_INFLIGHT_REQUESTS)),
        route_timeout_ms,
    });

    // A change of an account's user name that a stop cut ends before anything else is applied.
    if account_rename::is_interrupted() && !lifecycle.is_fenced() {
        let (holding, held) = tokio::sync::oneshot::channel();
        tokio::spawn(account_rename::settle_interrupted(state.clone(), holding));
        let _ = held.await;
    }

    // A panel binding trial left running by a previous run still reverts unless confirmed.
    panel_binding::arm_after_restart(state.clone()).await;

    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    // Background telemetry sampler & retention loop
    let bg_metrics = metrics;
    let bg_reconciler = reconciler;
    let bg_admission = admission.clone();
    let bg_fenced = fenced.clone();
    let bg_lifecycle = lifecycle.clone();
    let bg_autoban_state = state.clone();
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
                    if let Err(err) = bg_metrics.collect_scheduled().await {
                        tracing::debug!(error = %err, "host metrics sample skipped");
                    }
                    if let Err(err) = bg_reconciler.collect_account_metrics().await {
                        tracing::debug!(error = %err, "account metrics sample skipped");
                    }
                    if let Err(err) = host_security_tools::enforce_ssh_autoban(&bg_autoban_state).await {
                        tracing::warn!(error = %err, "SSH auto-ban pass failed");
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

    // Scheduled AutoSSL: issue missing certificates and renew those inside the renewal window.
    let bg_ssl_state = state.clone();
    let mut ssl_shutdown = shutdown_rx.clone();
    let autossl_task = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(3600));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    let st = &bg_ssl_state;
                    if st.fenced.load(Ordering::SeqCst) || st.lifecycle.is_fenced() {
                        continue;
                    }
                    let now_ms = xpanel_state::autossl::parse_iso_ms(&xpanel_state::now_iso_utc()).unwrap_or_default();
                    let due = match autossl::scheduled_run_due(st, now_ms) {
                        Ok(due) => due,
                        Err(err) => {
                            tracing::warn!(error = %err, "autossl schedule check failed");
                            continue;
                        }
                    };
                    // A stop in the middle of an order leaves its DNS records.
                    if !due && !acme_dns::has_placed(st.store.root_dir()) {
                        continue;
                    }
                    let _writer_guard = match try_enter_writer_async(&st.admission).await {
                        Ok(guard) => guard,
                        Err(_) => continue,
                    };
                    if !autossl::try_start_run() {
                        continue;
                    }
                    if !due {
                        acme_dns::remove_placed(st.as_ref()).await;
                    } else if let Err(err) = autossl::run(st, None, false).await {
                        tracing::warn!(error = %err, "scheduled autossl run failed");
                    }
                    autossl::finish_run();
                }
                _ = ssl_shutdown.changed() => {
                    if *ssl_shutdown.borrow() {
                        break;
                    }
                }
            }
        }
    });

    let (units_in_place, units_ready) = tokio::sync::oneshot::channel();
    // Bandwidth collection and plan enforcement, site expiry, database size limits and snapshots.
    let scheduler_tasks = [
        spawn_scheduler(
            "bandwidth",
            bandwidth::BANDWIDTH_INTERVAL_SECS,
            state.clone(),
            shutdown_rx.clone(),
            |st| async move {
                let counted = st
                    .bandwidth
                    .run(
                        st.db.as_ref(),
                        &st.reconciler,
                        time::OffsetDateTime::now_utc(),
                    )
                    .await?;
                let paths = log_rotation::RotationPaths::host(st.store.root_dir());
                let run = st
                    .bandwidth
                    .rotate_logs(
                        &paths,
                        st.executor.as_ref(),
                        time::OffsetDateTime::now_utc(),
                    )
                    .await?;
                Ok(format!(
                    "{counted}; logs: {} rotated, {} archived, {} held, {} failures",
                    run.rotated, run.archived, run.held, run.failures
                ))
            },
        ),
        spawn_scheduler(
            "web-stats",
            web_stats::TICK_SECS,
            state.clone(),
            shutdown_rx.clone(),
            web_stats::tick,
        ),
        spawn_scheduler(
            "protection",
            protection::INTERVAL_SECS,
            state.clone(),
            shutdown_rx.clone(),
            protection::tick,
        ),
        spawn_scheduler(
            "bad-addresses",
            bad_addresses::INTERVAL_SECS,
            state.clone(),
            shutdown_rx.clone(),
            |st| async move {
                bad_addresses::tick(&st)
                    .await
                    .map(|()| "addresses followed".to_owned())
            },
        ),
        spawn_scheduler(
            "site-expiry",
            site_expiry::SITE_EXPIRY_INTERVAL_SECS,
            state.clone(),
            shutdown_rx.clone(),
            |st| async move {
                let now_ms =
                    (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64;
                site_expiry::tick(&st, now_ms).await
            },
        ),
        spawn_scheduler(
            "mail-certificate",
            mail_certificate::INTERVAL_SECS,
            state.clone(),
            shutdown_rx.clone(),
            |st| async move { mail_certificate::tick(&st).await },
        ),
        spawn_scheduler(
            "mta-sts",
            mta_sts::INTERVAL_SECS,
            state.clone(),
            shutdown_rx.clone(),
            |_| mta_sts::tick(),
        ),
        spawn_scheduler(
            "db-quota",
            db_quota::DB_QUOTA_INTERVAL_SECS,
            state.clone(),
            shutdown_rx.clone(),
            |st| async move { db_quota::enforce(&st, "system:database-quota").await },
        ),
        spawn_scheduler(
            "db-use",
            db_use::INTERVAL_SECS,
            state.clone(),
            shutdown_rx.clone(),
            |st| async move { db_use::enforce(&st).await },
        ),
        spawn_scheduler(
            "database-snapshots",
            database_snapshots::INTERVAL_SECS,
            state.clone(),
            shutdown_rx.clone(),
            database_snapshots::tick,
        ),
        spawn_scheduler(
            "host-watch",
            host_watch::HOST_WATCH_INTERVAL_SECS,
            state.clone(),
            shutdown_rx.clone(),
            |st| async move {
                host_watch::tick(
                    &st,
                    Path::new(host_watch::HOST_WATCH_STATE),
                    host_watch::now_ms(),
                )
                .await
            },
        ),
        spawn_scheduler(
            "server-events",
            server_events::INTERVAL_SECS,
            state.clone(),
            shutdown_rx.clone(),
            |st| async move { server_events::tick(&st).await },
        ),
        spawn_scheduler(
            "alerts",
            alerts::ALERTS_INTERVAL_SECS,
            state.clone(),
            shutdown_rx.clone(),
            |st| async move { alerts::tick(&st, false).await },
        ),
        spawn_scheduler(
            "leech-protection",
            leech_protection::LEECH_INTERVAL_SECS,
            state.clone(),
            shutdown_rx.clone(),
            |st| async move { leech_protection::tick(&st).await },
        ),
        spawn_scheduler(
            "ddns",
            ddns::DDNS_INTERVAL_SECS,
            state.clone(),
            shutdown_rx.clone(),
            |st| async move {
                Ok(match ddns::tick(&st, false).await? {
                    None => "no-records".to_owned(),
                    Some(status) => format!("checked {}", status.checked_at.unwrap_or_default()),
                })
            },
        ),
        spawn_scheduler(
            "mail-log",
            outbound_usage::INTERVAL_SECS,
            state.clone(),
            shutdown_rx.clone(),
            |st| async move { outbound_usage::tick(&st).await },
        ),
        spawn_scheduler(
            "mail-marketing",
            mail_marketing::INTERVAL_SECS,
            state.clone(),
            shutdown_rx.clone(),
            |st| async move { mail_marketing::tick(&st).await },
        ),
        spawn_scheduler(
            "process-log",
            process_log::INTERVAL_SECS,
            state.clone(),
            shutdown_rx.clone(),
            |st| async move { process_log::tick(&st).await },
        ),
        spawn_scheduler(
            "nightly",
            nightly::INTERVAL_SECS,
            state.clone(),
            shutdown_rx.clone(),
            |st| async move { nightly::tick(&st).await },
        ),
        spawn_scheduler(
            "updater",
            updater::UPDATER_INTERVAL_SECS,
            state.clone(),
            shutdown_rx.clone(),
            |st| async move { updater::tick(&st, time::OffsetDateTime::now_utc()).await },
        ),
        // These start jobs, and a restart of the panel for the units of this release would end one.
        tokio::spawn({
            let (state, shutdown) = (state.clone(), shutdown_rx.clone());
            async move {
                if units_ready.await.is_ok() {
                    let refresh = spawn_scheduler(
                        "php-refresh",
                        php_refresh::INTERVAL_SECS,
                        state.clone(),
                        shutdown.clone(),
                        |st| async move { php_refresh::tick(&st).await },
                    );
                    let security = spawn_scheduler(
                        "security-updates",
                        security_updates::INTERVAL_SECS,
                        state.clone(),
                        shutdown.clone(),
                        |st| async move {
                            security_updates::tick(&st, time::OffsetDateTime::now_utc()).await
                        },
                    );
                    let packages = spawn_scheduler(
                        "release-packages",
                        release_packages::INTERVAL_SECS,
                        state,
                        shutdown,
                        |st| async move { release_packages::tick(&st).await },
                    );
                    let _ = tokio::join!(refresh, packages, security);
                }
            }
        }),
    ];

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

    let release_task = tokio::spawn(release_apply::run(
        state.clone(),
        shutdown_rx.clone(),
        units_in_place,
    ));
    let waiting_task = tokio::spawn(waiting::run(state.clone(), shutdown_rx.clone()));

    // New files of the websites are read as they arrive.
    let arrival_task = site_cleaner::watch_arrivals(state.clone(), shutdown_rx.clone());

    // Live host observation for the panel's open pages.
    let observe_task = host_observer::spawn(state.clone(), shutdown_rx.clone());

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
    // A certificate request can take minutes; stop it rather than hold shutdown.
    autossl_task.abort();
    for task in scheduler_tasks {
        let _ = task.await;
    }
    let _ = release_task.await;
    let _ = waiting_task.await;
    let _ = metrics_task.await;
    let _ = arrival_task.await;
    let _ = observe_task.await;
    let _ = term_task.await;
    let _ = trim_task.await;
    drop(_participant_handle);
    serve_res
}

/// Runs `work` every `every_secs` while the lifecycle is not fenced and writer admission is
/// granted, and records each run in the scheduler ledger.
fn spawn_scheduler<F, Fut>(
    id: &'static str,
    every_secs: u64,
    state: Arc<AgentAppState>,
    mut shutdown: watch::Receiver<bool>,
    work: F,
) -> tokio::task::JoinHandle<()>
where
    F: Fn(Arc<AgentAppState>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<String>> + Send + 'static,
{
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(every_secs));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut reported = None;
        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    if state.fenced.load(Ordering::SeqCst) || state.lifecycle.is_fenced() {
                        continue;
                    }
                    let Ok(_writer_guard) = try_enter_writer_async(&state.admission).await else {
                        continue;
                    };
                    let result = work(state.clone()).await;
                    // A stop of the agent ends the commands of a run: that is no fault of the run.
                    if *shutdown.borrow() {
                        break;
                    }
                    let failure = result.as_ref().err().map(ToString::to_string);
                    if let Some(error) = &failure
                        && failure != reported
                    {
                        tracing::warn!(scheduler = id, error, "scheduled run failed");
                    }
                    reported = failure;
                    if let Err(err) = schedulers::record_run(
                        Path::new(schedulers::SCHEDULER_STATUS_PATH),
                        id,
                        every_secs,
                        time::OffsetDateTime::now_utc(),
                        &result,
                    ) {
                        tracing::warn!(scheduler = id, error = %err, "scheduler run could not be recorded");
                    }
                }
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        break;
                    }
                }
            }
        }
    })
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

/// Settles a reconciliation that a crash, kill or dropped request interrupted while the agent
/// already answers: with many accounts it restarts units for minutes. A change that comes first
/// settles it itself, and one that comes later waits for it.
fn settle_interrupted_apply(
    reconciler: Arc<HostReconciler>,
    admission: Arc<LifecycleAdmissionController>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let Ok(_writer_guard) = try_enter_writer_async(&admission).await else {
            return;
        };
        match reconciler.recover_interrupted().await {
            Ok(None) => {}
            Ok(Some(journal)) => tracing::warn!(
                generation = journal.generation_id,
                phase = %journal.phase,
                "an interrupted reconciliation was recovered"
            ),
            Err(e) => {
                tracing::warn!(error = %e.message, "interrupted reconciliation recovery failed")
            }
        }
    })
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
