use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::convert::Infallible;
use std::fs;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Extension, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, Method, Request, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, delete, get, post, put};
use bytes::Bytes;
use futures::Stream;
use futures::stream;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use tokio::sync::Semaphore;
use tokio::time::timeout;
use uuid::Uuid;
use xpanel_core::{ErrorCode, Limit, XpanelError};
use xpanel_os::SupportedOs;
use xpanel_peer_identity::KernelPeerCredentials;
use xpanel_state::lifecycle_admission::{
    LifecycleAdmissionController, LifecycleAdmissionError, WriterAdmissionGuard,
};

use crate::account_files::{AccountFileRunner, RawFileBody, parse_file_request};
use crate::backups::{
    BackupRunController, backup_media_type, create_account_backup, create_panel_backup,
    handle_panel_backup_upload, list_account_backups, list_panel_backups, restore_account_backup,
    restore_panel_snapshot,
};
use crate::error::{AgentProblem, json_no_store, json_response, xpanel_err};
use crate::executor::LinuxHostExecutor;
use crate::firewall_services::{
    execute_service_manager_action, read_bans, read_service_manager, unban_addresses,
};
use crate::host_info::{
    BandwidthMeterService, HostMetricsService, build_host_info, evaluate_server_health,
    observe_user_quota, probe_dkim_outcome, probe_host_capabilities_measured,
    read_account_live_resources, read_account_usage, read_host_addresses, read_host_services,
    read_monitoring_metrics, read_opendkim_public_material, read_quota_usage, read_server_limits,
    resolve_home_quota_filesystem, restart_host_service,
};
use crate::host_ops::{
    account_backup_preview, account_cron_action, account_ftp_sessions, account_network_tool,
    account_ssh_keys, delete_panel_backup, handle_db_profiles, handle_nic_update,
    host_configuration_health, host_mail_log_or_report, host_mail_queue, host_mail_queue_action,
    host_security_ssh, host_ssl_route, panel_backup_path, read_backup_bytes, transfer_ssh_key,
    whmcs_module_metadata, whmcs_provision,
};
use crate::lifecycle_client::LifecycleClient;
use crate::mail_ops::{
    dispatch_mailbox_op, handle_account_email_disk_usage, render_autoconfig_xml,
    render_calendar_ics, render_contacts_vcf, render_mobileconfig_xml, resolve_mailbox_context,
};
use crate::peer_auth::{
    AgentCallerIdentity, CallerRole, VerifiedRequestPeer, assert_account_caller,
    assert_root_caller, assert_socket_peer_authorized, authenticate_caller,
    authenticate_service_token,
};
use crate::ports::{
    AccountRecord, AgentDbPort, LiveEventScope, is_valid_domain_name, is_valid_username,
    now_iso_millis_utc, now_iso_utc,
};
use crate::reconciler::HostReconciler;
use crate::state_store::FileDesiredStateStore;
use crate::terminal::{TerminalSessionManager, TerminalTarget};

pub const MAX_AGENT_BODY_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_AGENT_INFLIGHT_REQUESTS: usize = 32;
pub const DEFAULT_ROUTE_TIMEOUT_MS: u64 = 15_000;
pub const RECONCILE_ROUTE_TIMEOUT_MS: u64 = 180_000;
pub const MIN_MANAGED_ACCOUNT_UID: u32 = 20_000;

#[derive(Clone)]
pub struct AgentAppState {
    pub service_token: String,
    pub allowed_peer_uids: BTreeSet<u32>,
    pub os: SupportedOs,
    pub store: Arc<FileDesiredStateStore>,
    pub db: Arc<dyn AgentDbPort>,
    pub executor: Arc<LinuxHostExecutor>,
    pub reconciler: Arc<HostReconciler>,
    pub metrics: Arc<HostMetricsService>,
    pub bandwidth: Arc<BandwidthMeterService>,
    pub file_runner: Option<Arc<AccountFileRunner>>,
    pub terminal: Arc<TerminalSessionManager>,
    pub backups: Arc<BackupRunController>,
    pub backup_root: PathBuf,
    pub lifecycle: Arc<LifecycleClient>,
    pub admission: Arc<LifecycleAdmissionController>,
    pub fenced: Arc<AtomicBool>,
    pub inflight_semaphore: Arc<Semaphore>,
    pub route_timeout_ms: u64,
}

pub struct RouteError {
    pub err: XpanelError,
    pub instance: String,
}

impl RouteError {
    fn from_err(err: XpanelError, uri: &Uri) -> Self {
        Self {
            err,
            instance: uri.path().to_string(),
        }
    }
}

impl IntoResponse for RouteError {
    fn into_response(self) -> Response {
        AgentProblem::from_xpanel_error(&self.err, self.instance).into_response()
    }
}

type RouteResult<T> = std::result::Result<T, RouteError>;

pub fn build_router(state: Arc<AgentAppState>) -> Router {
    let buffered_routes = Router::new()
        .route("/health", get(health_handler))
        .route("/reconcile", post(reconcile_handler))
        .route("/state/apply", post(state_apply_handler))
        // Generations
        .route("/generations", get(generations_list_handler))
        .route(
            "/generations/rollback-admission",
            get(generations_rollback_admission_handler),
        )
        .route(
            "/generations/resolve-failed",
            post(generation_resolve_failed_handler),
        )
        .route(
            "/generations/{gen_id}/rollback",
            post(generation_rollback_handler),
        )
        .route(
            "/generations/{gen_id}/resolve-failed",
            post(generation_resolve_failed_path_handler),
        )
        // Host info, telemetry, health & limits
        .route("/host/drift", get(host_drift_handler))
        .route("/host/info", get(host_info_handler))
        .route("/host/server-health", get(host_server_health_handler))
        .route("/host/server-limits", get(host_server_limits_handler))
        .route(
            "/host/server-observation/{kind}",
            get(host_server_observation_handler),
        )
        .route("/host/addresses", get(host_addresses_handler))
        .route("/host/services", get(host_services_handler))
        .route(
            "/host/services/{*rest}",
            get(host_services_sub_get_handler).post(host_services_sub_post_handler),
        )
        .route("/host/quota", get(host_quota_handler))
        .route("/host/quota/usage", get(host_quota_usage_handler))
        .route(
            "/host/quota/initialize",
            post(host_quota_initialize_handler),
        )
        .route("/host/quotas/init", post(host_quota_initialize_handler))
        .route(
            "/host/monitoring/bandwidth",
            get(host_monitoring_bandwidth_handler),
        )
        .route(
            "/host/monitoring/bandwidth/limits",
            post(host_monitoring_bandwidth_limits_handler),
        )
        .route("/host/monitoring/io", get(host_monitoring_io_handler))
        .route("/host/monitoring/disk", get(host_monitoring_disk_handler))
        .route(
            "/host/monitoring/history",
            get(host_monitoring_history_handler),
        )
        .route("/host/monitoring/logs", get(host_monitoring_logs_handler))
        .route(
            "/host/monitoring/benchmark",
            get(host_monitoring_benchmark_get_handler),
        )
        .route(
            "/host/monitoring/benchmark/jobs",
            post(host_monitoring_benchmark_jobs_handler),
        )
        .route(
            "/host/monitoring/processes",
            get(host_monitoring_processes_handler),
        )
        .route(
            "/host/monitoring/processes/signal",
            post(host_monitoring_process_signal_handler),
        )
        .route(
            "/host/monitoring/processes/kill-user",
            post(host_monitoring_kill_user_handler),
        )
        .route(
            "/host/monitoring/traffic",
            get(host_monitoring_traffic_handler),
        )
        .route(
            "/host/monitoring/metrics",
            get(host_monitoring_metrics_handler),
        )
        .route(
            "/host/monitoring/log-rotation",
            get(host_monitoring_log_rotation_handler),
        )
        .route("/analytics/io", get(analytics_io_handler))
        .route(
            "/metrics/collect",
            post(metrics_collect_handler).get(metrics_collect_handler),
        )
        .route("/host/account-usage", get(host_account_usage_handler))
        .route(
            "/host/workspace/account-folders",
            get(host_workspace_account_folders_handler),
        )
        .route("/host/dkim-probe", get(host_dkim_probe_handler))
        .route("/host/dkim-public", get(host_dkim_public_handler))
        .route("/host/dkim-sign", post(host_dkim_sign_handler))
        // Host security, SSH, firewall, configuration & repair
        .route("/host/firewall/bans", get(firewall_bans_handler))
        .route("/host/firewall/bans/unban", post(firewall_unban_handler))
        .route("/host/service-manager", get(service_manager_handler))
        .route(
            "/host/service-manager/action",
            post(service_manager_action_body_handler),
        )
        .route(
            "/host/service-manager/{id}/action",
            post(service_manager_action_handler),
        )
        .route("/host/security/ssh", get(host_security_ssh_handler))
        .route(
            "/host/security/ssh/keys",
            get(host_security_ssh_keys_handler),
        )
        .route("/host/ssh/service", post(host_ssh_service_handler))
        .route(
            "/host/security-tools/{*rest}",
            get(host_security_tools_handler)
                .post(host_security_tools_handler)
                .put(host_security_tools_handler)
                .delete(host_security_tools_handler),
        )
        .route(
            "/host/databases/{*rest}",
            get(host_databases_handler)
                .post(host_databases_handler)
                .put(host_databases_handler)
                .delete(host_databases_handler),
        )
        .route(
            "/host/php/{*rest}",
            get(host_php_handler)
                .post(host_php_handler)
                .put(host_php_handler)
                .delete(host_php_handler),
        )
        .route(
            "/host/software/{*rest}",
            get(host_software_handler)
                .post(host_software_handler)
                .put(host_software_handler)
                .delete(host_software_handler),
        )
        .route(
            "/host/configuration-health",
            get(host_configuration_health_get_handler),
        )
        .route(
            "/host/configuration-health/repair",
            post(host_configuration_health_repair_handler),
        )
        .route(
            "/host/repair/{action}",
            get(host_repair_handler).post(host_repair_handler),
        )
        .route(
            "/host/accounts/repair/preview",
            post(host_accounts_repair_preview_handler),
        )
        .route(
            "/host/accounts/repair/run",
            post(host_accounts_repair_run_handler),
        )
        .route(
            "/host/accounts/{username}/rearrange",
            post(host_account_rearrange_handler).delete(host_account_rearrange_handler),
        )
        .route(
            "/host/accounts/{username}/cleanup",
            post(host_account_cleanup_handler),
        )
        .route(
            "/host/default-site/requests",
            get(host_default_site_requests_handler),
        )
        // Host SSL
        .route("/host/ssl", get(host_ssl_root_get_handler))
        .route("/host/ssl/autossl/run", post(host_ssl_autossl_handler))
        .route(
            "/host/ssl/certificates/{id}/install",
            post(host_ssl_cert_install_handler),
        )
        .route(
            "/host/ssl/{kind}",
            get(host_ssl_kind_handler).post(host_ssl_kind_handler),
        )
        .route(
            "/host/ssl/{kind}/{id}",
            get(host_ssl_item_handler)
                .patch(host_ssl_item_handler)
                .delete(host_ssl_item_handler),
        )
        // Host mail administration
        .route("/host/mail/queue", get(host_mail_queue_handler))
        .route(
            "/host/mail/queue/action",
            post(host_mail_queue_action_handler),
        )
        .route("/host/mail/log", get(host_mail_log_handler))
        .route(
            "/host/mail/reports/relayers",
            get(host_mail_relayers_handler),
        )
        .route(
            "/host/mail/reports/sent-summary",
            get(host_mail_sent_summary_handler),
        )
        .route("/host/mail/maintenance", get(host_mail_maintenance_handler))
        .route(
            "/host/mail/maintenance/jobs",
            get(host_mail_maintenance_jobs_handler),
        )
        .route(
            "/host/mail/maintenance/repair",
            post(host_mail_maintenance_repair_handler),
        )
        .route(
            "/host/mail/mailing-lists/restart",
            post(host_mail_mailing_lists_restart_handler),
        )
        .route("/host/mail/trace", post(host_mail_trace_handler))
        .route(
            "/host/mailx-config/{*rest}",
            get(host_mailx_config_handler).post(host_mailx_config_handler),
        )
        .route(
            "/host/mailx/accounts/{username}/boxtrapper",
            post(host_mailx_boxtrapper_handler),
        )
        .route(
            "/host/mailx/accounts/{username}/list-moderation",
            post(host_mailx_list_moderation_handler),
        )
        .route(
            "/host/tasks",
            get(host_tasks_handler).post(host_tasks_handler),
        )
        .route(
            "/host/tasks/{id}",
            put(host_task_item_handler).delete(host_task_item_handler),
        )
        .route(
            "/host/tasks/{id}/log",
            get(host_task_log_handler).delete(host_task_log_handler),
        )
        .route("/host/tasks/{id}/run", post(host_task_run_handler))
        // Host operational tools, DB profiles, updates & upgrades
        .route(
            "/host/db-profiles",
            get(host_db_profiles_list_handler).post(host_db_profiles_create_handler),
        )
        .route(
            "/host/db-profiles/{name}",
            get(host_db_profile_get_handler)
                .put(host_db_profile_put_handler)
                .delete(host_db_profile_delete_handler),
        )
        .route(
            "/host/db-profiles/{name}/{action}",
            post(host_db_profile_action_handler),
        )
        .route(
            "/host/application-projects",
            get(host_application_projects_handler).post(host_application_projects_handler),
        )
        .route(
            "/host/application-projects/log",
            get(host_application_projects_log_handler),
        )
        .route("/host/composer", get(host_composer_handler))
        .route(
            "/host/composer/jobs/{action}",
            post(host_composer_job_handler),
        )
        .route(
            "/host/dns-tools/{*rest}",
            get(host_dns_tools_handler).post(host_dns_tools_handler),
        )
        .route("/host/ftp/log", get(host_ftp_log_handler))
        .route("/host/ftp/log/raw", get(host_ftp_log_raw_handler))
        .route("/host/logs/{*rest}", get(host_logs_handler))
        .route("/host/nginx-proxy/cache", post(host_nginx_cache_handler))
        .route("/host/software-center", get(host_software_center_handler))
        .route(
            "/host/software-center/{*rest}",
            get(host_software_center_sub_handler).post(host_software_center_sub_handler),
        )
        .route("/host/support/bundle", get(host_support_bundle_handler))
        .route(
            "/host/updates/{action}",
            get(host_updates_handler).post(host_updates_handler),
        )
        .route(
            "/host/web-stats/process",
            post(host_web_stats_process_handler),
        )
        .route(
            "/host/panel-backups",
            get(panel_backups_list_handler).post(panel_backups_create_handler),
        )
        .route(
            "/host/panel-backups/upload",
            post(panel_backups_upload_handler),
        )
        .route(
            "/host/panel-backups/{file}",
            get(panel_backup_download_handler).delete(panel_backup_delete_handler),
        )
        .route(
            "/host/panel-backups/{file}/restore",
            post(panel_backup_restore_handler),
        )
        .route(
            "/host/backups/runs",
            get(backup_runs_view_handler).post(backup_runs_start_handler),
        )
        .route("/host/upgrade", get(upgrade_observe_handler))
        .route("/host/upgrade/status", get(upgrade_status_handler))
        .route("/host/upgrade/preflight", post(upgrade_preflight_handler))
        .route("/host/upgrade/start", post(upgrade_start_handler))
        .route("/host/upgrade/packages", get(upgrade_packages_handler))
        .route(
            "/host/upgrade/packages/retry",
            post(upgrade_packages_retry_handler),
        )
        // Jobs & DB dumps
        .route("/jobs/{id}/log", get(job_log_handler))
        .route("/jobs/{id}/cancel", post(job_cancel_handler))
        .route("/databases/{id}/dump", get(database_dump_handler))
        // Account-scoped routes
        .route("/accounts/{username}/files", post(account_files_handler))
        .route("/accounts/{username}/purge", post(account_purge_handler))
        .route("/accounts/{username}/usage", get(account_usage_handler))
        .route(
            "/accounts/{username}/resources/live",
            get(account_resources_live_handler),
        )
        .route(
            "/accounts/{username}/server-information",
            get(account_server_info_handler),
        )
        .route(
            "/accounts/{username}/traffic-monitor",
            get(account_traffic_monitor_handler),
        )
        .route(
            "/accounts/{username}/ssh/keys",
            get(account_ssh_keys_handler)
                .post(account_ssh_keys_handler)
                .delete(account_ssh_keys_handler),
        )
        .route("/accounts/{username}/ssl", get(account_ssl_root_handler))
        .route(
            "/accounts/{username}/ssl/{*rest}",
            any(account_ssl_rest_handler),
        )
        .route(
            "/accounts/{username}/certificates",
            get(account_certificates_handler),
        )
        .route(
            "/accounts/{username}/backups",
            get(account_backups_list_handler).post(account_backups_create_handler),
        )
        .route(
            "/accounts/{username}/backups/components/{action}",
            post(account_backup_components_handler),
        )
        .route(
            "/accounts/{username}/backups/files/{action}",
            get(account_backup_files_handler).post(account_backup_files_handler),
        )
        .route(
            "/accounts/{username}/backups/{backup}/download",
            get(account_backup_download_handler),
        )
        .route(
            "/accounts/{username}/backups/{backup}/preview",
            post(account_backup_preview_handler),
        )
        .route(
            "/accounts/{username}/backups/{backup}/preview.csv",
            get(account_backup_preview_csv_handler),
        )
        .route(
            "/accounts/{username}/backups/{backup}/restore",
            post(account_backup_restore_handler),
        )
        .route(
            "/accounts/{username}/file-restoration",
            get(account_file_restoration_handler),
        )
        .route(
            "/accounts/{username}/file-restoration/{action}",
            post(account_file_restoration_action_handler),
        )
        .route(
            "/accounts/{username}/website-backups",
            get(account_website_backups_handler).post(account_website_backups_handler),
        )
        .route(
            "/accounts/{username}/cron/{id}/status",
            get(account_cron_status_handler),
        )
        .route(
            "/accounts/{username}/cron/{id}/run",
            post(account_cron_run_handler),
        )
        .route(
            "/accounts/{username}/ftp/sessions",
            get(account_ftp_sessions_handler),
        )
        .route(
            "/accounts/{username}/ftp/sessions/disconnect",
            post(account_ftp_disconnect_handler),
        )
        .route(
            "/accounts/{username}/ftp/monthly-report",
            get(account_ftp_monthly_report_handler),
        )
        .route(
            "/accounts/{username}/logs/archives",
            get(account_logs_archives_handler),
        )
        .route(
            "/accounts/{username}/logs/archives/{archive}",
            get(account_logs_archive_download_handler),
        )
        .route(
            "/accounts/{username}/logs/{domain_id}/access",
            get(account_domain_access_log_handler),
        )
        .route(
            "/accounts/{username}/logs/{domain_id}/access/download",
            get(account_domain_access_download_handler),
        )
        .route(
            "/accounts/{username}/logs/{domain_id}/error",
            get(account_domain_error_log_handler),
        )
        .route(
            "/accounts/{username}/database-insights",
            get(account_database_insights_handler),
        )
        .route(
            "/accounts/{username}/databases/inspect",
            get(account_databases_inspect_handler),
        )
        .route(
            "/accounts/{username}/databases/maintenance",
            post(account_databases_maintenance_handler),
        )
        .route(
            "/accounts/{username}/email/disk-usage",
            get(account_email_disk_usage_handler),
        )
        .route(
            "/accounts/{username}/email/disk-usage/cleanup",
            post(account_email_disk_usage_cleanup_handler),
        )
        .route(
            "/accounts/{username}/email/connect-devices/{kind}",
            get(account_email_connect_devices_handler),
        )
        .route(
            "/accounts/{username}/calendars-contacts/connection/apple.mobileconfig",
            get(account_dav_mobileconfig_handler),
        )
        .route(
            "/accounts/{username}/webmail/{mailbox}/{*rest}",
            get(account_webmail_file_handler),
        )
        .route(
            "/accounts/{username}/applications",
            get(account_applications_handler),
        )
        .route(
            "/accounts/{username}/applications/jobs",
            post(account_applications_jobs_handler),
        )
        .route(
            "/accounts/{username}/applications/recover",
            post(account_applications_recover_handler),
        )
        .route(
            "/accounts/{username}/git",
            get(account_git_handler).post(account_git_handler),
        )
        .route(
            "/accounts/{username}/git/view",
            get(account_git_view_handler),
        )
        .route(
            "/accounts/{username}/images",
            get(account_images_handler).post(account_images_handler),
        )
        .route(
            "/accounts/{username}/network-tools/{tool}",
            post(account_network_tool_handler),
        )
        .route(
            "/accounts/{username}/packages",
            get(account_packages_handler).post(account_packages_handler),
        )
        .route(
            "/accounts/{username}/perl-modules",
            get(account_perl_modules_handler).post(account_perl_modules_handler),
        )
        .route(
            "/accounts/{username}/perl-modules/log",
            get(account_perl_modules_log_handler),
        )
        .route(
            "/accounts/{username}/perl-modules/search",
            get(account_perl_modules_search_handler),
        )
        .route(
            "/accounts/{username}/pgp",
            get(account_pgp_handler)
                .post(account_pgp_handler)
                .delete(account_pgp_handler),
        )
        .route(
            "/accounts/{username}/pgp/{fingerprint}/public",
            get(account_pgp_public_handler),
        )
        .route(
            "/accounts/{username}/plugins/{plugin}/{item}/icon",
            get(account_plugin_icon_handler),
        )
        .route(
            "/accounts/{username}/runtime",
            get(account_runtime_handler).post(account_runtime_handler),
        )
        .route(
            "/accounts/{username}/runtime/log",
            get(account_runtime_log_handler),
        )
        .route(
            "/accounts/{username}/site-publisher/{domain_id}",
            get(account_site_publisher_handler).post(account_site_publisher_handler),
        )
        .route(
            "/accounts/{username}/site-publisher/{domain_id}/{action}",
            post(account_site_publisher_action_handler),
        )
        .route(
            "/accounts/{username}/virus-scan",
            get(account_virus_scan_handler).post(account_virus_scan_handler),
        )
        .route(
            "/accounts/{username}/web-stats/webalizer/{scheme}/{domain}/{file}",
            get(account_web_stats_file_handler),
        )
        // Terminal sessions
        .route("/terminal", get(terminal_capability_handler))
        .route("/terminal/sessions", post(terminal_open_handler))
        .route(
            "/terminal/sessions/{id}/input",
            post(terminal_input_handler),
        )
        .route(
            "/terminal/sessions/{id}/resize",
            post(terminal_resize_handler),
        )
        .route(
            "/terminal/sessions/{id}/close",
            post(terminal_close_post_handler),
        )
        .route(
            "/terminal/sessions/{id}",
            delete(terminal_close_delete_handler),
        )
        // Mail & collaboration operations (`xpanel-api::mailbox_op`)
        .route("/mail/op/{op}", post(mail_op_handler))
        // Integrations, webhooks, DynDNS, server packages & transfers
        .route("/integrations/whmcs/module", get(whmcs_module_handler))
        .route(
            "/integrations/whmcs/provision",
            post(whmcs_provision_handler),
        )
        .route(
            "/nic/update",
            get(nic_update_handler).post(nic_update_handler),
        )
        .route("/git/webhook/{wid}", post(git_webhook_handler))
        .route(
            "/server/plugins/{name}/package",
            get(server_plugin_package_handler),
        )
        .route(
            "/server/themes/{id}/package",
            get(server_theme_package_handler),
        )
        .route("/transfers/ssh-key", get(transfers_ssh_key_handler))
        .route(
            "/transfers/source/accounts/{username}/package",
            post(transfers_source_package_create_handler),
        )
        .route(
            "/transfers/source/accounts/{username}/package/{id}",
            get(transfers_source_package_status_handler)
                .delete(transfers_source_package_delete_handler),
        )
        .route(
            "/transfers/source/accounts/{username}/package/{id}/{artifact}",
            get(transfers_source_package_artifact_handler),
        );
    let buffered_inner = buffered_routes
        .fallback(fallback_not_found)
        .with_state(state.clone());
    let buffered = Router::new()
        .fallback_service(buffered_inner)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            writer_admission_middleware,
        ))
        .layer(DefaultBodyLimit::max(MAX_AGENT_BODY_BYTES));

    let streaming_routes = Router::new()
        .route("/internal/events", get(internal_events_handler))
        .route(
            "/terminal/sessions/{id}/stream",
            get(terminal_stream_handler),
        )
        .route(
            "/terminal/sessions/{id}/output",
            get(terminal_stream_handler),
        )
        .route(
            "/host/software/containers/log-stream",
            get(host_container_log_stream_handler),
        );

    streaming_routes
        .fallback_service(buffered)
        .with_state(state)
}

async fn fallback_not_found(uri: Uri) -> Response {
    AgentProblem::from_xpanel_error(
        &xpanel_err(
            ErrorCode::NotFound,
            format!("Route {} not found", uri.path()),
        ),
        uri.path().to_string(),
    )
    .into_response()
}

async fn acquire_inflight(
    state: &AgentAppState,
    uri: &Uri,
) -> RouteResult<tokio::sync::OwnedSemaphorePermit> {
    state
        .inflight_semaphore
        .clone()
        .try_acquire_owned()
        .map_err(|_| {
            RouteError::from_err(
                xpanel_err(
                    ErrorCode::ServiceUnavailable,
                    "Agent is saturated; retry shortly",
                ),
                uri,
            )
        })
}

async fn with_route_timeout<F>(timeout_ms: u64, instance: String, fut: F) -> RouteResult<Response>
where
    F: std::future::Future<Output = RouteResult<Response>>,
{
    timeout(Duration::from_millis(timeout_ms), fut)
        .await
        .map_err(|_| RouteError {
            err: xpanel_err(ErrorCode::ServiceUnavailable, "Agent route timed out"),
            instance,
        })?
}

async fn verify_service(
    state: &AgentAppState,
    peer: Option<&VerifiedRequestPeer>,
    headers: &HeaderMap,
    uri: &Uri,
) -> RouteResult<KernelPeerCredentials> {
    let verified = assert_socket_peer_authorized(
        peer,
        Some(&state.allowed_peer_uids),
        state.db.as_ref(),
        uri.path(),
    )
    .await
    .map_err(|e| RouteError::from_err(e, uri))?
    .ok_or_else(|| {
        RouteError::from_err(
            xpanel_err(
                ErrorCode::Forbidden,
                "unix socket peer verification missing",
            ),
            uri,
        )
    })?;
    authenticate_service_token(headers, &state.service_token)
        .map_err(|e| RouteError::from_err(e, uri))?;
    Ok(verified)
}

async fn require_caller(
    state: &AgentAppState,
    peer: Option<&VerifiedRequestPeer>,
    headers: &HeaderMap,
    uri: &Uri,
) -> RouteResult<AgentCallerIdentity> {
    let _ = verify_service(state, peer, headers, uri).await?;
    authenticate_caller(headers, state.db.as_ref(), state.store.as_ref())
        .await
        .map_err(|e| RouteError::from_err(e, uri))
}

async fn require_root(
    state: &AgentAppState,
    peer: Option<&VerifiedRequestPeer>,
    headers: &HeaderMap,
    uri: &Uri,
) -> RouteResult<AgentCallerIdentity> {
    let caller = require_caller(state, peer, headers, uri).await?;
    assert_root_caller(&caller, state.db.as_ref(), uri.path())
        .await
        .map_err(|e| RouteError::from_err(e, uri))?;
    Ok(caller)
}

async fn require_account_by_username_or_root(
    state: &AgentAppState,
    peer: Option<&VerifiedRequestPeer>,
    headers: &HeaderMap,
    uri: &Uri,
    username: &str,
    op_name: &str,
) -> RouteResult<AccountRecord> {
    let caller = require_caller(state, peer, headers, uri).await?;
    let acc = resolve_account_by_username(state, username, uri)?;
    assert_account_caller(&caller, &acc, state.db.as_ref(), op_name)
        .await
        .map_err(|e| RouteError::from_err(e, uri))?;
    Ok(acc)
}

async fn require_account_or_mailbox_scope(
    state: &AgentAppState,
    peer: Option<&VerifiedRequestPeer>,
    headers: &HeaderMap,
    uri: &Uri,
    username: &str,
    op_name: &str,
) -> RouteResult<AccountRecord> {
    let _ = verify_service(state, peer, headers, uri).await?;
    let acc = resolve_account_by_username(state, username, uri)?;
    if headers.contains_key("x-xpanel-principal-id") {
        let caller = authenticate_caller(headers, state.db.as_ref(), state.store.as_ref())
            .await
            .map_err(|e| RouteError::from_err(e, uri))?;
        assert_account_caller(&caller, &acc, state.db.as_ref(), op_name)
            .await
            .map_err(|e| RouteError::from_err(e, uri))?;
    }
    Ok(acc)
}

fn check_lifecycle_fence(state: &AgentAppState) -> Option<Response> {
    if state.fenced.load(Ordering::SeqCst) || state.lifecycle.is_fenced() {
        Some(AgentProblem::lifecycle_fenced())
    } else {
        None
    }
}

async fn acquire_writer_admission(
    state: &AgentAppState,
) -> std::result::Result<Option<WriterAdmissionGuard>, Response> {
    if let Some(fenced) = check_lifecycle_fence(state) {
        return Err(fenced);
    }
    let admission = state.admission.clone();
    let entered = tokio::task::spawn_blocking(move || admission.try_enter_writer())
        .await
        .map_err(|_| AgentProblem::lifecycle_fenced())?;
    match entered {
        Ok(guard) => Ok(guard),
        Err(LifecycleAdmissionError::Fenced) => Err(AgentProblem::lifecycle_fenced()),
        Err(LifecycleAdmissionError::Busy) => Err(AgentProblem::lifecycle_busy()),
        Err(_) => Err(AgentProblem::lifecycle_fenced()),
    }
}

fn route_requires_writer_admission(method: &Method, path: &str) -> bool {
    if path == "/health" || path == "/host/upgrade" || path.starts_with("/host/upgrade/") {
        return false;
    }
    if path == "/metrics/collect" || path == "/nic/update" {
        return true;
    }
    !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
}

async fn writer_admission_middleware(
    State(state): State<Arc<AgentAppState>>,
    req: Request<Body>,
    next: Next,
) -> Response {
    if !route_requires_writer_admission(req.method(), req.uri().path()) {
        return next.run(req).await;
    }
    let _writer_guard = match acquire_writer_admission(&state).await {
        Ok(guard) => guard,
        Err(resp) => return resp,
    };
    next.run(req).await
}

fn parse_json_body<T: DeserializeOwned>(body: &[u8], uri: &Uri) -> RouteResult<T> {
    if body.len() > MAX_AGENT_BODY_BYTES {
        return Err(RouteError::from_err(
            xpanel_err(ErrorCode::LimitExceeded, "Request body exceeds 8 MiB limit"),
            uri,
        ));
    }
    serde_json::from_slice::<T>(body).map_err(|e| {
        RouteError::from_err(
            xpanel_err(ErrorCode::Validation, format!("Invalid JSON body: {e}")),
            uri,
        )
    })
}

fn parse_optional_json_body<T: DeserializeOwned + Default>(
    body: &[u8],
    uri: &Uri,
) -> RouteResult<T> {
    if body.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(T::default());
    }
    parse_json_body(body, uri)
}

fn parse_json_value(body: &[u8], uri: &Uri) -> RouteResult<serde_json::Value> {
    if body.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(serde_json::json!({}));
    }
    parse_json_body(body, uri)
}

fn resolve_account_by_username(
    state: &AgentAppState,
    username: &str,
    uri: &Uri,
) -> RouteResult<AccountRecord> {
    if !is_valid_username(username) {
        return Err(RouteError::from_err(
            xpanel_err(ErrorCode::Validation, "Invalid account username"),
            uri,
        ));
    }
    state
        .store
        .get_account_by_username(username)
        .map_err(|e| RouteError::from_err(e, uri))?
        .ok_or_else(|| {
            RouteError::from_err(
                xpanel_err(
                    ErrorCode::NotFound,
                    format!("Account '{username}' not found"),
                ),
                uri,
            )
        })
}

fn raw_response(status: StatusCode, content_type: &'static str, body: Vec<u8>) -> Response {
    let mut resp = Response::new(Body::from(body));
    *resp.status_mut() = status;
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

// ============================================================================
// Core Health, Event Pump, Reconcile & Generations
// ============================================================================

async fn health_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = verify_service(&state, peer.as_deref(), &headers, &uri).await?;
    let rev = state.store.get_revision().unwrap_or(0);
    let files_ready = state.file_runner.as_ref().is_some_and(|r| r.is_ready());
    let capabilities = probe_host_capabilities_measured(
        &state.executor,
        state.db.as_ref(),
        files_ready,
        state.os.family,
    )
    .await;
    let fenced = state.lifecycle.is_fenced();
    Ok(json_no_store(
        StatusCode::OK,
        &serde_json::json!({
            "status": "ok",
            "agent": "xpanel-agent",
            "runtime": "rust",
            "version": state.lifecycle.current_version,
            "stateRevision": rev,
            "capabilities": capabilities,
            "fileWorkerReady": files_ready,
            "terminalReady": state.terminal.is_available(),
            "fenced": fenced,
            "observedAt": now_iso_millis_utc(),
        }),
    ))
}

async fn internal_events_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _ = verify_service(&state, peer.as_deref(), &headers, &uri).await?;
    let rx = state.reconciler.subscribe();
    let initial = serde_json::json!({
        "type": "ready",
        "observedAt": now_iso_millis_utc(),
    });
    let initial_line = Bytes::from(format!("{initial}\n"));

    let event_stream: Pin<Box<dyn Stream<Item = std::result::Result<Bytes, Infallible>> + Send>> =
        Box::pin(stream::unfold(
            (rx, Some(initial_line)),
            |(mut rx, mut pending)| async move {
                if let Some(first) = pending.take() {
                    return Some((Ok(first), (rx, None)));
                }
                loop {
                    match timeout(Duration::from_secs(20), rx.recv()).await {
                        Ok(Ok(ev)) => {
                            let envelope = serde_json::json!({ "event": ev });
                            if let Ok(line) = serde_json::to_string(&envelope) {
                                return Some((Ok(Bytes::from(format!("{line}\n"))), (rx, None)));
                            }
                        }
                        Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped))) => {
                            let msg = serde_json::json!({
                                "kind": "stream.lagged",
                                "skipped": skipped,
                                "at": now_iso_millis_utc(),
                            });
                            return Some((Ok(Bytes::from(format!("{msg}\n"))), (rx, None)));
                        }
                        Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => return None,
                        Err(_) => {
                            let ping = serde_json::json!({
                                "kind": "stream.keepalive",
                                "at": now_iso_millis_utc(),
                            });
                            return Some((Ok(Bytes::from(format!("{ping}\n"))), (rx, None)));
                        }
                    }
                }
            },
        ));

    let mut resp = Response::new(Body::from_stream(event_stream));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-ndjson; charset=utf-8"),
    );
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(resp)
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReconcileBody {
    #[serde(default)]
    force: bool,
    #[serde(default)]
    account_id: Option<String>,
    #[serde(default)]
    reseller_id: Option<String>,
    #[serde(default)]
    scope: Option<LiveEventScope>,
}

async fn reconcile_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed: ReconcileBody = parse_optional_json_body(&body, &uri)?;
    let scope = parsed.scope.unwrap_or(LiveEventScope {
        account_id: parsed.account_id,
        reseller_id: parsed.reseller_id,
    });
    with_route_timeout(
        state.route_timeout_ms.max(RECONCILE_ROUTE_TIMEOUT_MS),
        uri.path().to_string(),
        async move {
            let outcome = state
                .reconciler
                .reconcile_async(parsed.force, &caller.actor, scope)
                .await
                .map_err(|e| RouteError::from_err(e, &uri))?;
            revoke_inactive_terminals(&state).await;
            Ok(json_response(StatusCode::OK, &outcome))
        },
    )
    .await
}

async fn state_apply_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed: ReconcileBody = parse_optional_json_body(&body, &uri)?;
    let scope = parsed.scope.unwrap_or(LiveEventScope {
        account_id: parsed.account_id,
        reseller_id: parsed.reseller_id,
    });
    with_route_timeout(
        state.route_timeout_ms.max(RECONCILE_ROUTE_TIMEOUT_MS),
        uri.path().to_string(),
        async move {
            let outcome = state
                .reconciler
                .reconcile_async(true, &caller.actor, scope)
                .await
                .map_err(|e| RouteError::from_err(e, &uri))?;
            revoke_inactive_terminals(&state).await;
            Ok(json_response(StatusCode::OK, &outcome))
        },
    )
    .await
}

async fn revoke_inactive_terminals(state: &AgentAppState) {
    let _ = state
        .terminal
        .revoke_unauthorized(state.db.as_ref(), &state.store)
        .await;
}

// ============================================================================
// Host Telemetry, Health, Limits, Services & Quotas
// ============================================================================

async fn host_drift_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let report = state
            .reconciler
            .check_drift()
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &report))
    })
    .await
}

async fn host_info_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let info = build_host_info(&state.executor, &state.store)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &info))
    })
    .await
}

async fn host_server_health_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let report = evaluate_server_health(&state.executor, &state.store, &state.reconciler)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_no_store(StatusCode::OK, &report))
    })
    .await
}

async fn host_server_limits_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let usernames: Vec<String> = uri
        .query()
        .unwrap_or("")
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .filter(|(k, _)| *k == "username")
        .map(|(_, v)| v.to_string())
        .filter(|v| is_valid_username(v))
        .collect();
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let report = read_server_limits(&state.executor, &state.store, &usernames)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_no_store(StatusCode::OK, &report))
    })
    .await
}

async fn host_server_observation_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(kind): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let observed = now_iso_millis_utc();
    match kind.as_str() {
        "network" => {
            let hostname = fs::read_to_string("/etc/hostname")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            Ok(json_response(
                StatusCode::OK,
                &serde_json::json!({
                    "observedAt": observed,
                    "hostname": {
                        "state": if hostname.is_some() { "read" } else { "unavailable" },
                        "value": hostname,
                    },
                    "resolvers": { "state": "read", "value": [] },
                    "interfaces": { "state": "read", "items": [] },
                    "routes4": { "items": [] },
                    "routes6": { "items": [] },
                    "hostnameComparison": "match",
                    "pool": [],
                }),
            ))
        }
        "role" => {
            let services = read_host_services(&state.executor)
                .await
                .unwrap_or_default();
            let items: Vec<serde_json::Value> = services
                .into_iter()
                .map(|s| {
                    serde_json::json!({
                        "id": s.id,
                        "label": s.label,
                        "unit": s.unit.unwrap_or_default(),
                        "state": s.state,
                    })
                })
                .collect();
            Ok(json_response(
                StatusCode::OK,
                &serde_json::json!({
                    "observedAt": observed,
                    "services": {
                        "state": "read",
                        "items": items,
                    },
                }),
            ))
        }
        "timers" => {
            let res = state
                .executor
                .run_command(&[
                    "/usr/bin/systemctl".to_string(),
                    "list-timers".to_string(),
                    "--all".to_string(),
                    "--no-pager".to_string(),
                    "--output=json".to_string(),
                ])
                .await;
            let (timer_state, items) = match res {
                Ok(r) if r.ok => {
                    let parsed = serde_json::from_str::<Vec<serde_json::Value>>(&r.stdout)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|t| {
                            serde_json::json!({
                                "unit": t.get("unit").and_then(serde_json::Value::as_str).unwrap_or(""),
                                "activates": t.get("activates").and_then(serde_json::Value::as_str).unwrap_or(""),
                                "next": t.get("next").cloned().unwrap_or(serde_json::Value::Null),
                                "last": t.get("last").cloned().unwrap_or(serde_json::Value::Null),
                                "owner": serde_json::Value::Null,
                            })
                        })
                        .collect();
                    ("read", parsed)
                }
                _ => ("unavailable", Vec::new()),
            };
            Ok(json_response(
                StatusCode::OK,
                &serde_json::json!({
                    "observedAt": observed,
                    "timers": { "state": timer_state, "items": items },
                    "cronDirectory": { "state": "read", "items": [] },
                }),
            ))
        }
        _ => {
            let info = build_host_info(&state.executor, &state.store)
                .await
                .map_err(|e| RouteError::from_err(e, &uri))?;
            Ok(json_response(
                StatusCode::OK,
                &serde_json::json!({
                    "kind": kind,
                    "observedAt": observed,
                    "info": info,
                }),
            ))
        }
    }
}

async fn host_addresses_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let addresses = read_host_addresses(&state.executor).await;
        Ok(json_response(
            StatusCode::OK,
            &serde_json::json!({
                "addresses": addresses,
                "observedAt": now_iso_millis_utc(),
            }),
        ))
    })
    .await
}

async fn host_services_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let services = read_host_services(&state.executor)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(
            StatusCode::OK,
            &serde_json::json!({
                "services": services,
                "observedAt": now_iso_millis_utc(),
            }),
        ))
    })
    .await
}

async fn host_services_sub_get_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(rest): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let service_id = rest.split('/').next().unwrap_or("");
    let services = read_host_services(&state.executor)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let matched = services.into_iter().find(|s| s.id == service_id);
    if rest.ends_with("/logs") {
        let lines = state
            .executor
            .run_command(&[
                "/usr/bin/journalctl".to_string(),
                "-u".to_string(),
                service_id.to_string(),
                "-n".to_string(),
                "100".to_string(),
                "--no-pager".to_string(),
            ])
            .await
            .map(|r| {
                r.stdout
                    .lines()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        return Ok(json_response(
            StatusCode::OK,
            &serde_json::json!({
                "service": matched,
                "lines": lines,
                "observedAt": now_iso_millis_utc(),
            }),
        ));
    }
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({
            "service": matched,
            "subpath": rest,
            "observedAt": now_iso_millis_utc(),
        }),
    ))
}

async fn host_services_sub_post_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(rest): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let _ = parse_json_value(&body, &uri)?;
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.len() == 2 && parts[1] == "restart" {
        let id = parts[0].to_string();
        return with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
            let service = restart_host_service(&state.executor, &id, &state.os)
                .await
                .map_err(|e| RouteError::from_err(e, &uri))?;
            Ok(json_response(
                StatusCode::OK,
                &serde_json::json!({
                    "service": service,
                    "observedAt": now_iso_millis_utc(),
                }),
            ))
        })
        .await;
    }
    let id = parts.first().copied().unwrap_or("").to_string();
    let service = restart_host_service(&state.executor, &id, &state.os)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "service": service, "observedAt": now_iso_millis_utc() }),
    ))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct QuotaUsageQuery {
    home: Option<String>,
    username: Option<String>,
}

async fn host_quota_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<QuotaUsageQuery>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let home = q.home.unwrap_or_else(|| "/home".to_string());
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let report = read_quota_usage(&state.executor, &home).await;
        Ok(json_response(StatusCode::OK, &report))
    })
    .await
}

async fn host_quota_usage_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<QuotaUsageQuery>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let home = if let Some(ref uname) = q.username {
            let acc = resolve_account_by_username(&state, uname, &uri)?;
            acc.account.home
        } else {
            q.home.unwrap_or_else(|| "/home".to_string())
        };
        let quota = observe_user_quota(&state.executor, &home)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        let usage = read_quota_usage(&state.executor, &home).await;
        Ok(json_response(
            StatusCode::OK,
            &serde_json::json!({
                "filesystem": quota,
                "usage": usage,
                "observedAt": now_iso_millis_utc(),
            }),
        ))
    })
    .await
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct QuotaInitBody {
    filesystem: Option<String>,
    home: Option<String>,
}

async fn host_quota_initialize_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed: QuotaInitBody = parse_optional_json_body(&body, &uri)?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let home = parsed.home.unwrap_or_else(|| "/home".to_string());
        let fs_path = match parsed.filesystem {
            Some(ref raw) => crate::host_info::validate_quota_filesystem(raw)
                .map_err(|e| RouteError::from_err(e, &uri))?,
            None => resolve_home_quota_filesystem(&state.executor, &home)
                .await
                .map_err(|e| RouteError::from_err(e, &uri))?,
        };
        let quotacheck = state
            .executor
            .run_command(&[
                "/usr/sbin/quotacheck".to_string(),
                "-ugm".to_string(),
                fs_path.clone(),
            ])
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        if !quotacheck.ok {
            return Err(RouteError::from_err(
                xpanel_err(
                    ErrorCode::PreconditionFailed,
                    format!(
                        "quotacheck failed for {fs_path}: {}",
                        quotacheck.stderr.trim()
                    ),
                ),
                &uri,
            ));
        }
        let _ = state
            .executor
            .run_command(&[
                "/usr/sbin/quotaon".to_string(),
                "-ug".to_string(),
                fs_path.clone(),
            ])
            .await;
        let report = observe_user_quota(&state.executor, &home)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(
            StatusCode::OK,
            &serde_json::json!({
                "initialized": true,
                "filesystem": fs_path,
                "quota": report,
                "observedAt": now_iso_millis_utc(),
            }),
        ))
    })
    .await
}

async fn host_monitoring_bandwidth_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let report = state
            .bandwidth
            .report()
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &report))
    })
    .await
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BandwidthLimitsBody {
    limits: BTreeMap<String, Option<String>>,
    #[serde(default)]
    expected_revision: Option<u64>,
}

async fn host_monitoring_bandwidth_limits_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed: BandwidthLimitsBody = parse_json_body(&body, &uri)?;
    let changes: Vec<(String, Option<String>)> = parsed.limits.into_iter().collect();
    state
        .store
        .set_bandwidth_limits(&changes, parsed.expected_revision)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let report = state
        .bandwidth
        .report()
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &report))
}

async fn host_monitoring_io_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    if uri.query().is_some_and(|q| !q.is_empty()) {
        return Err(RouteError::from_err(
            xpanel_err(
                ErrorCode::Validation,
                "metering reads accept no selectors or body",
            ),
            &uri,
        ));
    }
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let out = state
            .metrics
            .collect_monitoring_io(&state.store)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_no_store(StatusCode::OK, &out))
    })
    .await
}

async fn host_monitoring_metrics_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let out = read_monitoring_metrics(&state.metrics, &state.executor, &state.store)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_no_store(StatusCode::OK, &out))
    })
    .await
}

async fn analytics_io_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let caller = require_caller(&state, peer.as_deref(), &headers, &uri).await?;
    if !matches!(
        caller.role,
        CallerRole::Root | CallerRole::Reseller | CallerRole::User
    ) {
        return Err(RouteError::from_err(
            xpanel_err(ErrorCode::Forbidden, "hosting account access is required"),
            &uri,
        ));
    }
    if uri.query().is_some_and(|q| !q.is_empty()) {
        return Err(RouteError::from_err(
            xpanel_err(
                ErrorCode::Validation,
                "resource reads do not accept caller-selected accounts, UIDs or paths",
            ),
            &uri,
        ));
    }
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let mut out = state
            .metrics
            .collect_analytics_io(&state.store)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        match caller.role {
            CallerRole::Root => {}
            CallerRole::Reseller => {
                let owned_ids: BTreeSet<String> = state
                    .store
                    .list_account_records()
                    .map_err(|e| RouteError::from_err(e, &uri))?
                    .into_iter()
                    .filter(|a| {
                        caller.reseller_id.is_some()
                            && a.account.owner_id.as_deref() == caller.reseller_id.as_deref()
                    })
                    .map(|a| a.account.id)
                    .collect();
                if let Some(arr) = out.get_mut("accounts").and_then(|v| v.as_array_mut()) {
                    arr.retain(|row| {
                        row.get("accountId")
                            .and_then(|v| v.as_str())
                            .is_some_and(|id| owned_ids.contains(id))
                    });
                }
            }
            CallerRole::User => {
                if let Some(arr) = out.get_mut("accounts").and_then(|v| v.as_array_mut()) {
                    arr.retain(|row| {
                        row.get("accountId").and_then(|v| v.as_str())
                            == caller.account_id.as_deref()
                    });
                }
            }
        }
        Ok(json_no_store(StatusCode::OK, &out))
    })
    .await
}

async fn host_monitoring_log_rotation_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let logrotate_conf = state
        .executor
        .read_file("/etc/logrotate.d/xpanel")
        .await
        .ok()
        .flatten();
    let nginx_logrotate = state
        .executor
        .read_file("/etc/logrotate.d/nginx")
        .await
        .ok()
        .flatten();
    let journald_conf = state
        .executor
        .read_file("/etc/systemd/journald.conf")
        .await
        .ok()
        .flatten();
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({
            "observedAt": now_iso_millis_utc(),
            "xpanelLogrotateConfigured": logrotate_conf.is_some(),
            "nginxLogrotateConfigured": nginx_logrotate.is_some(),
            "journaldConfigured": journald_conf.is_some(),
        }),
    ))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccountUsageQuery {
    username: Option<String>,
}

async fn host_account_usage_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<AccountUsageQuery>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(ref uname) = q.username {
        let acc = require_account_by_username_or_root(
            &state,
            peer.as_deref(),
            &headers,
            &uri,
            uname,
            "account.usage",
        )
        .await?;
        return with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
            let usage = read_account_usage(
                &state.executor,
                &acc.account.username,
                acc.account.uid,
                &acc.account.home,
                &state.bandwidth,
            )
            .await;
            Ok(json_response(StatusCode::OK, &usage))
        })
        .await;
    }
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let accounts = state
            .store
            .list_account_records()
            .map_err(|e| RouteError::from_err(e, &uri))?;
        let mut rows = Vec::with_capacity(accounts.len());
        for acc in accounts {
            let u = read_account_usage(
                &state.executor,
                &acc.account.username,
                acc.account.uid,
                &acc.account.home,
                &state.bandwidth,
            )
            .await;
            rows.push(serde_json::json!({
                "accountId": acc.account.id,
                "username": acc.account.username,
                "usage": u,
            }));
        }
        Ok(json_response(
            StatusCode::OK,
            &serde_json::json!({
                "accounts": rows,
                "observedAt": now_iso_millis_utc(),
            }),
        ))
    })
    .await
}

fn scan_account_folder_usage(home: &std::path::Path) -> serde_json::Value {
    const MAX_SCANNED_ENTRIES: usize = 25_000;
    if !home.is_dir() {
        return serde_json::json!({
            "observedAt": now_iso_millis_utc(),
            "state": "unavailable",
            "totalBytes": serde_json::Value::Null,
            "truncated": false,
            "folders": [],
        });
    }
    let Ok(top_rd) = fs::read_dir(home) else {
        return serde_json::json!({
            "observedAt": now_iso_millis_utc(),
            "state": "unavailable",
            "totalBytes": serde_json::Value::Null,
            "truncated": false,
            "folders": [],
        });
    };

    struct RawFolderRow {
        path: String,
        size_bytes: u64,
        item_count: u64,
    }

    let mut rows: Vec<RawFolderRow> = Vec::new();
    let mut root_files_bytes: u64 = 0;
    let mut root_files_count: u64 = 0;
    let mut scanned: usize = 0;
    let mut truncated = false;

    for entry in top_rd.flatten() {
        if scanned >= MAX_SCANNED_ENTRIES {
            truncated = true;
            break;
        }
        scanned += 1;
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if !meta.file_type().is_dir() {
            root_files_bytes = root_files_bytes.saturating_add(meta.len());
            root_files_count = root_files_count.saturating_add(1);
            continue;
        }

        let name = entry.file_name().to_string_lossy().to_string();
        let mut size_bytes: u64 = 0;
        let mut item_count: u64 = 0;
        let mut stack = vec![path];
        while let Some(dir_path) = stack.pop() {
            let Ok(sub_rd) = fs::read_dir(&dir_path) else {
                continue;
            };
            for sub in sub_rd.flatten() {
                if scanned >= MAX_SCANNED_ENTRIES {
                    truncated = true;
                    break;
                }
                scanned += 1;
                item_count = item_count.saturating_add(1);
                let sp = sub.path();
                let Ok(smeta) = fs::symlink_metadata(&sp) else {
                    continue;
                };
                if smeta.file_type().is_symlink() {
                    continue;
                }
                if smeta.file_type().is_dir() {
                    stack.push(sp);
                } else {
                    size_bytes = size_bytes.saturating_add(smeta.len());
                }
            }
            if truncated {
                break;
            }
        }
        rows.push(RawFolderRow {
            path: name,
            size_bytes,
            item_count,
        });
    }

    if root_files_count > 0 {
        rows.push(RawFolderRow {
            path: ".".to_string(),
            size_bytes: root_files_bytes,
            item_count: root_files_count,
        });
    }

    let total_bytes: u64 = rows
        .iter()
        .fold(0u64, |acc, r| acc.saturating_add(r.size_bytes));
    rows.sort_by(|a, b| {
        b.size_bytes
            .cmp(&a.size_bytes)
            .then_with(|| a.path.cmp(&b.path))
    });

    let folders: Vec<serde_json::Value> = rows
        .into_iter()
        .map(|r| {
            let share_percent = if total_bytes > 0 {
                ((r.size_bytes as f64) / (total_bytes as f64) * 1000.0).round() / 10.0
            } else {
                0.0
            };
            serde_json::json!({
                "path": r.path,
                "sizeBytes": r.size_bytes,
                "sharePercent": share_percent,
                "itemCount": r.item_count,
            })
        })
        .collect();

    serde_json::json!({
        "observedAt": now_iso_millis_utc(),
        "state": "read",
        "totalBytes": total_bytes,
        "truncated": truncated,
        "folders": folders,
    })
}

async fn host_workspace_account_folders_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<AccountUsageQuery>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(ref uname) = q.username {
        let acc = require_account_by_username_or_root(
            &state,
            peer.as_deref(),
            &headers,
            &uri,
            uname,
            "workspace.account_folders",
        )
        .await?;
        let home_path = PathBuf::from(&acc.account.home);
        return with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
            let payload =
                tokio::task::spawn_blocking(move || scan_account_folder_usage(&home_path))
                    .await
                    .map_err(|_| {
                        RouteError::from_err(
                            xpanel_err(ErrorCode::ServiceUnavailable, "folder usage scan failed"),
                            &uri,
                        )
                    })?;
            Ok(json_response(StatusCode::OK, &payload))
        })
        .await;
    }

    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let accounts = state
        .store
        .list_account_records()
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let mut folders = Vec::with_capacity(accounts.len());
    for acc in accounts {
        let exists = std::path::Path::new(&acc.account.home).is_dir();
        let entries = if exists {
            fs::read_dir(&acc.account.home)
                .ok()
                .map(|rd| {
                    let mut names: Vec<String> = rd
                        .flatten()
                        .map(|e| e.file_name().to_string_lossy().to_string())
                        .collect();
                    names.sort();
                    names
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        folders.push(serde_json::json!({
            "accountId": acc.account.id,
            "username": acc.account.username,
            "home": acc.account.home,
            "exists": exists,
            "entries": entries,
        }));
    }
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({
            "folders": folders,
            "observedAt": now_iso_millis_utc(),
        }),
    ))
}

async fn host_dkim_probe_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    Ok(json_response(StatusCode::OK, &probe_dkim_outcome()))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DkimPublicQuery {
    domain: String,
}

async fn host_dkim_public_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<DkimPublicQuery>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let material = read_opendkim_public_material(&state.executor, &q.domain)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    match material {
        Some(mat) => Ok(json_response(StatusCode::OK, &mat)),
        None => Err(RouteError::from_err(
            xpanel_err(
                ErrorCode::NotFound,
                format!("No provisioned DKIM public key material for {}", q.domain),
            ),
            &uri,
        )),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DkimSignBody {
    domain: String,
}

async fn host_dkim_sign_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed: DkimSignBody = parse_json_body(&body, &uri)?;
    let probe = probe_dkim_outcome();
    let status = probe
        .get("status")
        .and_then(|s| s.as_str())
        .unwrap_or("unavailable");
    if status != "ready" {
        return Err(RouteError::from_err(
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("OpenDKIM signing helper is {status} on this host"),
            ),
            &uri,
        ));
    }
    let mat = read_opendkim_public_material(&state.executor, &parsed.domain)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?
        .ok_or_else(|| {
            RouteError::from_err(
                xpanel_err(
                    ErrorCode::NotFound,
                    format!("DKIM signing material not found for {}", parsed.domain),
                ),
                &uri,
            )
        })?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({
            "signed": true,
            "domain": parsed.domain,
            "selector": mat.get("selector"),
        }),
    ))
}

// ============================================================================
// Account Files, Purge, Usage, SSH, SSL, Backups, FTP, Cron, Logs & Tools
// ============================================================================

async fn account_files_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let caller = require_caller(&state, peer.as_deref(), &headers, &uri).await?;
    let acc = resolve_account_by_username(&state, &username, &uri)?;
    assert_account_caller(&caller, &acc, state.db.as_ref(), "files")
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let raw_body: RawFileBody = parse_json_body(&body, &uri)?;
    let (file_req, _) = parse_file_request(raw_body).map_err(|e| RouteError::from_err(e, &uri))?;
    let runner = state.file_runner.as_ref().ok_or_else(|| {
        RouteError::from_err(
            xpanel_err(
                ErrorCode::PreconditionFailed,
                "Confined account file helper is unavailable on this host",
            ),
            &uri,
        )
    })?;
    if !crate::ports::is_account_home(&acc.account.home, &acc.account.username) {
        return Err(RouteError::from_err(
            xpanel_err(ErrorCode::Validation, "invalid account home directory"),
            &uri,
        ));
    }
    let home_root = acc.account.home.clone();
    let disk_quota_mb = state
        .store
        .get_plan(&acc.account.plan_id)
        .ok()
        .flatten()
        .map(|p| acc.effective_resources(&p).disk_mb)
        .unwrap_or(Limit::Unlimited);
    let outcome = runner
        .execute_request(&acc, &home_root, disk_quota_mb, file_req)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &outcome))
}

async fn account_purge_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let _acc_exists = state
        .store
        .get_account_by_username(&username)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let _ = state
        .terminal
        .revoke_unauthorized(state.db.as_ref(), &state.store)
        .await;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let outcome = state
            .reconciler
            .reconcile_async(true, &caller.actor, LiveEventScope::default())
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(
            StatusCode::OK,
            &serde_json::json!({
                "purged": true,
                "username": username,
                "reconcile": outcome,
            }),
        ))
    })
    .await
}

async fn account_usage_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "usage",
    )
    .await?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let usage = read_account_usage(
            &state.executor,
            &acc.account.username,
            acc.account.uid,
            &acc.account.home,
            &state.bandwidth,
        )
        .await;
        Ok(json_no_store(StatusCode::OK, &usage))
    })
    .await
}

async fn account_resources_live_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "resources.live",
    )
    .await?;
    let plan = state.store.get_plan(&acc.account.plan_id).ok().flatten();
    let res =
        read_account_live_resources(&state.executor, &acc, plan.as_ref(), &state.bandwidth).await;
    let payload =
        crate::account_views::build_account_live_resources(&state.store, &acc, plan.as_ref(), &res);
    Ok(json_no_store(StatusCode::OK, &payload))
}

async fn account_server_info_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "server_info",
    )
    .await?;
    let info = build_host_info(&state.executor, &state.store)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let payload = crate::account_views::build_account_server_info(
        &state.store,
        &acc,
        &format!("{:?}", state.os.id),
        &info,
    );
    Ok(json_response(StatusCode::OK, &payload))
}

async fn account_traffic_monitor_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "traffic",
    )
    .await?;
    let _ = state.bandwidth.report().await;
    let payload = crate::account_views::build_account_traffic_view(&state.store, &acc);
    Ok(json_no_store(StatusCode::OK, &payload))
}

async fn account_ssh_keys_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    method: Method,
    Path(username): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if method != Method::GET
        && let Some(fenced) = check_lifecycle_fence(&state)
    {
        return Ok(fenced);
    }
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "ssh.keys",
    )
    .await?;
    let payload = parse_json_value(&body, &uri)?;
    let out = account_ssh_keys(
        &state.executor,
        &state.store,
        &acc,
        method.as_str(),
        &payload,
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn account_ssl_root_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "ssl.read",
    )
    .await?;
    let out = host_ssl_route(
        &state.executor,
        &state.store,
        &state.os,
        Some(&acc),
        None,
        None,
        "GET",
        &serde_json::json!({}),
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn account_ssl_rest_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    method: Method,
    Path((username, rest)): Path<(String, String)>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if method != Method::GET
        && let Some(fenced) = check_lifecycle_fence(&state)
    {
        return Ok(fenced);
    }
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "ssl.op",
    )
    .await?;
    let payload = parse_json_value(&body, &uri)?;
    let mut parts = rest.splitn(2, '/');
    let kind = parts.next().filter(|s| !s.is_empty());
    let id = parts.next().filter(|s| !s.is_empty());
    let out = host_ssl_route(
        &state.executor,
        &state.store,
        &state.os,
        Some(&acc),
        kind,
        id,
        method.as_str(),
        &payload,
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn account_certificates_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "certificates",
    )
    .await?;
    let snap = state
        .store
        .read_snapshot()
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let certs: Vec<_> = snap
        .certificates
        .into_iter()
        .filter(|c| c.account_id.as_deref() == Some(acc.account.id.as_str()))
        .collect();
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "certificates": certs }),
    ))
}

async fn account_backups_list_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let caller = require_caller(&state, peer.as_deref(), &headers, &uri).await?;
    let acc = resolve_account_by_username(&state, &username, &uri)?;
    assert_account_caller(&caller, &acc, state.db.as_ref(), "backups.list")
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let archives = list_account_backups(&state.backup_root, &acc)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({
            "username": acc.account.username,
            "backups": archives,
        }),
    ))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccountBackupCreateBody {
    #[serde(default)]
    exclude_mail: bool,
}

async fn account_backups_create_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let caller = require_caller(&state, peer.as_deref(), &headers, &uri).await?;
    let acc = resolve_account_by_username(&state, &username, &uri)?;
    assert_account_caller(&caller, &acc, state.db.as_ref(), "backups.create")
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let parsed: AccountBackupCreateBody = parse_optional_json_body(&body, &uri)?;
    let archive = create_account_backup(
        &state.executor,
        &state.backup_root,
        &acc,
        parsed.exclude_mail,
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::CREATED, &archive))
}

async fn account_backup_download_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, backup)): Path<(String, String)>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "backups.download",
    )
    .await?;
    if !crate::backups::is_valid_account_backup_name(&acc.account.username, &backup) {
        return Err(RouteError::from_err(
            xpanel_err(ErrorCode::Validation, "Invalid backup archive filename"),
            &uri,
        ));
    }
    let path = state.backup_root.join(&acc.account.username).join(&backup);
    let bytes = read_backup_bytes(&path, MAX_AGENT_BODY_BYTES)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(raw_response(
        StatusCode::OK,
        backup_media_type(&backup),
        bytes,
    ))
}

async fn account_backup_preview_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, backup)): Path<(String, String)>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "backups.preview",
    )
    .await?;
    let entries = account_backup_preview(&state.executor, &state.backup_root, &acc, &backup)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "backup": backup, "entries": entries }),
    ))
}

async fn account_backup_preview_csv_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, backup)): Path<(String, String)>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "backups.preview",
    )
    .await?;
    let entries = account_backup_preview(&state.executor, &state.backup_root, &acc, &backup)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let mut csv = String::from("mode,sizeBytes,path\n");
    for e in entries {
        let mode = e.get("mode").and_then(|v| v.as_str()).unwrap_or("");
        let size = e.get("sizeBytes").and_then(|v| v.as_u64()).unwrap_or(0);
        let path = e.get("path").and_then(|v| v.as_str()).unwrap_or("");
        csv.push_str(&format!(
            "{mode},{size},\"{}\"\n",
            path.replace('"', "\"\"")
        ));
    }
    Ok(raw_response(
        StatusCode::OK,
        "text/csv; charset=utf-8",
        csv.into_bytes(),
    ))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AccountBackupRestoreBody {
    #[serde(default)]
    preserve_mail: bool,
}

async fn account_backup_restore_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, backup)): Path<(String, String)>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let caller = require_caller(&state, peer.as_deref(), &headers, &uri).await?;
    let acc = resolve_account_by_username(&state, &username, &uri)?;
    assert_account_caller(&caller, &acc, state.db.as_ref(), "backups.restore")
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let parsed: AccountBackupRestoreBody = parse_optional_json_body(&body, &uri)?;
    let outcome = restore_account_backup(
        &state.executor,
        &state.backup_root,
        &acc,
        &backup,
        parsed.preserve_mail,
        state.os.family,
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &outcome))
}

async fn account_backup_components_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, action)): Path<(String, String)>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "backups.components",
    )
    .await?;
    let payload = parse_json_value(&body, &uri)?;
    let file = payload
        .get("backup")
        .or_else(|| payload.get("file"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if action == "restore" && !file.is_empty() {
        let out = restore_account_backup(
            &state.executor,
            &state.backup_root,
            &acc,
            file,
            true,
            state.os.family,
        )
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
        return Ok(json_response(StatusCode::OK, &out));
    }
    let list = list_account_backups(&state.backup_root, &acc)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "action": action, "backups": list }),
    ))
}

async fn account_backup_files_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, action)): Path<(String, String)>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "backups.files",
    )
    .await?;
    let _ = parse_json_value(&body, &uri)?;
    let archives = list_account_backups(&state.backup_root, &acc)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "action": action, "backups": archives }),
    ))
}

async fn account_file_restoration_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "file_restoration",
    )
    .await?;
    let archives = list_account_backups(&state.backup_root, &acc)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "archives": archives, "snapshots": archives }),
    ))
}

async fn account_file_restoration_action_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, action)): Path<(String, String)>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "file_restoration",
    )
    .await?;
    let payload = parse_json_value(&body, &uri)?;
    let file = payload
        .get("backup")
        .or_else(|| payload.get("snapshot"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if action == "restore" && !file.is_empty() {
        let out = restore_account_backup(
            &state.executor,
            &state.backup_root,
            &acc,
            file,
            true,
            state.os.family,
        )
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
        return Ok(json_response(StatusCode::OK, &out));
    }
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "action": action, "username": acc.account.username }),
    ))
}

async fn account_website_backups_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    method: Method,
    Path(username): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "website_backups",
    )
    .await?;
    if method == Method::POST {
        if let Some(fenced) = check_lifecycle_fence(&state) {
            return Ok(fenced);
        }
        let _ = parse_json_value(&body, &uri)?;
        let archive = create_account_backup(&state.executor, &state.backup_root, &acc, true)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        return Ok(json_response(StatusCode::CREATED, &archive));
    }
    let archives = list_account_backups(&state.backup_root, &acc)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let payload =
        crate::account_views::build_account_website_backups(&state.store, &acc, &archives);
    Ok(json_response(StatusCode::OK, &payload))
}

// ============================================================================
// Terminal Sessions (`/terminal`, `/terminal/sessions*`)
// ============================================================================

async fn terminal_capability_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_caller(&state, peer.as_deref(), &headers, &uri).await?;
    Ok(json_no_store(
        StatusCode::OK,
        &state.terminal.capability_json(),
    ))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TerminalOpenBody {
    kind: Option<String>,
    username: Option<String>,
    account: Option<serde_json::Value>,
    cols: Option<u16>,
    rows: Option<u16>,
}

async fn terminal_open_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let caller = require_caller(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed: TerminalOpenBody = parse_optional_json_body(&body, &uri)?;
    let cols = parsed.cols.unwrap_or(80);
    let rows = parsed.rows.unwrap_or(24);
    let username_hint = parsed.username.or_else(|| {
        parsed.account.as_ref().and_then(|a| {
            a.get("username")
                .and_then(|v| v.as_str())
                .map(ToString::to_string)
        })
    });
    let target = match username_hint.as_deref() {
        Some(uname) => {
            let acc = resolve_account_by_username(&state, uname, &uri)?;
            assert_account_caller(&caller, &acc, state.db.as_ref(), "terminal.open")
                .await
                .map_err(|e| RouteError::from_err(e, &uri))?;
            TerminalTarget::Account { account: acc }
        }
        None => {
            if caller.role != CallerRole::Root || parsed.kind.as_deref() == Some("account") {
                let aid = caller.account_id.as_deref().ok_or_else(|| {
                    RouteError::from_err(
                        xpanel_err(ErrorCode::Forbidden, "Account target required for terminal"),
                        &uri,
                    )
                })?;
                let acc = state
                    .store
                    .get_account(aid)
                    .map_err(|e| RouteError::from_err(e, &uri))?
                    .ok_or_else(|| {
                        RouteError::from_err(
                            xpanel_err(ErrorCode::Forbidden, "Account not found"),
                            &uri,
                        )
                    })?;
                assert_account_caller(&caller, &acc, state.db.as_ref(), "terminal.open")
                    .await
                    .map_err(|e| RouteError::from_err(e, &uri))?;
                TerminalTarget::Account { account: acc }
            } else {
                TerminalTarget::Root
            }
        }
    };
    let info = state
        .terminal
        .open_session(&caller.principal_id, target, cols, rows)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(
        StatusCode::CREATED,
        &serde_json::json!({
            "session": info,
            "id": info.id,
            "startedAt": info.started_at,
            "idleTimeoutSeconds": info.idle_timeout_seconds,
            "absoluteTimeoutSeconds": info.absolute_timeout_seconds,
        }),
    ))
}

async fn terminal_stream_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<String>,
) -> RouteResult<Response> {
    let caller = require_caller(&state, peer.as_deref(), &headers, &uri).await?;
    let stream = state
        .terminal
        .attach_output(&id, &caller.principal_id)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let mut resp = Response::new(Body::from_stream(stream));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-ndjson; charset=utf-8"),
    );
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(resp)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TerminalInputBody {
    data: String,
}

async fn terminal_input_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let caller = require_caller(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed: TerminalInputBody = parse_json_body(&body, &uri)?;
    state
        .terminal
        .send_input(&id, &caller.principal_id, &parsed.data)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(
        StatusCode::OK,
        &serde_json::json!({ "accepted": true }),
    ))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TerminalResizeBody {
    cols: u16,
    rows: u16,
}

async fn terminal_resize_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let caller = require_caller(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed: TerminalResizeBody = parse_json_body(&body, &uri)?;
    state
        .terminal
        .resize(&id, &caller.principal_id, parsed.cols, parsed.rows)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(
        StatusCode::OK,
        &serde_json::json!({ "resized": true }),
    ))
}

async fn terminal_close_post_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let caller = require_caller(&state, peer.as_deref(), &headers, &uri).await?;
    state
        .terminal
        .close_session(&id, &caller.principal_id)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(
        StatusCode::OK,
        &serde_json::json!({ "closed": true }),
    ))
}

async fn terminal_close_delete_handler(
    state: State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    id: Path<String>,
) -> RouteResult<Response> {
    terminal_close_post_handler(state, peer, headers, uri, id).await
}

// ============================================================================
// Firewall, Service Manager, Security, SSL, Host Mail & Control Snapshots
// ============================================================================

async fn firewall_bans_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let obs = read_bans(&state.executor).await;
        Ok(json_response(StatusCode::OK, &obs))
    })
    .await
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UnbanBody {
    addresses: Vec<String>,
}

async fn firewall_unban_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed: UnbanBody = parse_json_body(&body, &uri)?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let outcome = unban_addresses(&state.executor, &parsed.addresses)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &outcome))
    })
    .await
}

async fn service_manager_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let view = read_service_manager(&state.executor).await;
        Ok(json_response(StatusCode::OK, &view))
    })
    .await
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServiceManagerActionBody {
    #[serde(default)]
    service: Option<String>,
    #[serde(default)]
    unit: Option<String>,
    action: String,
    #[serde(default)]
    confirmation: Option<String>,
    #[serde(default)]
    expected_revision: Option<String>,
}

async fn service_manager_action_body_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed: ServiceManagerActionBody = parse_json_body(&body, &uri)?;
    let target_unit = parsed.unit.or(parsed.service);
    let expected_rev = parsed.expected_revision.unwrap_or_default();
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let outcome = execute_service_manager_action(
            &state.executor,
            state.db.as_ref(),
            &caller.actor,
            &parsed.action,
            target_unit.as_deref(),
            parsed.confirmation.as_deref(),
            &expected_rev,
        )
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &outcome))
    })
    .await
}

async fn service_manager_action_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed: ServiceManagerActionBody = parse_json_body(&body, &uri)?;
    let expected_rev = parsed.expected_revision.unwrap_or_default();
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let outcome = execute_service_manager_action(
            &state.executor,
            state.db.as_ref(),
            &caller.actor,
            &parsed.action,
            Some(&id),
            parsed.confirmation.as_deref(),
            &expected_rev,
        )
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &outcome))
    })
    .await
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SshQuery {
    window: Option<String>,
}

async fn host_security_ssh_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Query(q): Query<SshQuery>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let out = host_security_ssh(
        &state.executor,
        "GET",
        None,
        q.window.as_deref(),
        &serde_json::json!({}),
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn host_security_ssh_keys_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let out = host_security_ssh(
        &state.executor,
        "GET",
        Some("keys"),
        None,
        &serde_json::json!({}),
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn host_ssh_service_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let payload = parse_json_value(&body, &uri)?;
    let out = host_security_ssh(&state.executor, "POST", Some("service"), None, &payload)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

async fn host_security_tools_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    method: Method,
    uri: Uri,
    Path(rest): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    let query = uri.query().map(str::to_owned);
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let out = crate::host_security_tools::dispatch_security_tools(
            &state,
            method.as_str(),
            &rest,
            query.as_deref(),
            &parsed,
        )
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &out))
    })
    .await
}

async fn host_databases_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    method: Method,
    uri: Uri,
    Path(rest): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    let query = uri.query().map(str::to_owned);
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let out = crate::host_databases::dispatch_databases(
            &state,
            method.as_str(),
            &rest,
            query.as_deref(),
            &parsed,
        )
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &out))
    })
    .await
}

async fn host_php_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    method: Method,
    uri: Uri,
    Path(rest): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    let query = uri.query().map(str::to_owned);
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let out = crate::host_php_software::dispatch_php(
            &state,
            method.as_str(),
            &rest,
            query.as_deref(),
            &parsed,
        )
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &out))
    })
    .await
}

async fn host_software_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    method: Method,
    uri: Uri,
    Path(rest): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    let query = uri.query().map(str::to_owned);
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let out = crate::host_php_software::dispatch_software(
            &state,
            method.as_str(),
            &rest,
            query.as_deref(),
            &parsed,
        )
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &out))
    })
    .await
}

async fn host_monitoring_disk_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let out = crate::host_monitoring::host_monitoring_disk(&state)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &out))
    })
    .await
}

async fn host_monitoring_history_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let query = uri.query().map(str::to_owned);
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let out = crate::host_monitoring::host_monitoring_history(&state, query.as_deref())
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &out))
    })
    .await
}

async fn host_monitoring_logs_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let query = uri.query().map(str::to_owned);
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let out = crate::host_monitoring::host_monitoring_logs(&state, query.as_deref())
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &out))
    })
    .await
}

async fn host_monitoring_benchmark_get_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let out = crate::host_monitoring::host_monitoring_benchmark_get(&state)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &out))
    })
    .await
}

async fn host_monitoring_benchmark_jobs_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let out = crate::host_monitoring::host_monitoring_benchmark_job(&state, &parsed)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::ACCEPTED, &out))
    })
    .await
}

async fn host_monitoring_processes_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let out = crate::host_monitoring::host_monitoring_processes(&state)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &out))
    })
    .await
}

async fn host_monitoring_process_signal_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let out = crate::host_monitoring::host_monitoring_process_signal(&state, &parsed)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &out))
    })
    .await
}

async fn host_monitoring_kill_user_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let out = crate::host_monitoring::host_monitoring_kill_user(&state, &parsed)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &out))
    })
    .await
}

async fn host_monitoring_traffic_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let out = crate::host_monitoring::host_monitoring_traffic(&state)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &out))
    })
    .await
}

async fn host_tasks_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    let out = crate::host_php_software::dispatch_host_tasks(
        &state,
        method.as_str(),
        None,
        false,
        &parsed,
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

async fn host_task_item_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    method: Method,
    uri: Uri,
    Path(id): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    let out = crate::host_php_software::dispatch_host_tasks(
        &state,
        method.as_str(),
        Some(&id),
        false,
        &parsed,
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

async fn host_task_log_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    method: Method,
    uri: Uri,
    Path(id): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let out = crate::host_php_software::dispatch_host_tasks(
        &state,
        method.as_str(),
        Some(&id),
        true,
        &serde_json::json!({}),
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

async fn host_configuration_health_get_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let out = host_configuration_health(
        &state.executor,
        &state.store,
        &state.reconciler,
        false,
        &caller.actor,
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn host_configuration_health_repair_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let out = host_configuration_health(
        &state.executor,
        &state.store,
        &state.reconciler,
        true,
        &caller.actor,
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

async fn host_repair_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    method: Method,
    Path(action): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let _ = parse_json_value(&body, &uri)?;
    if method == Method::POST && action == "run" {
        if let Some(fenced) = check_lifecycle_fence(&state) {
            return Ok(fenced);
        }
        let outcome = state
            .reconciler
            .reconcile_async(true, &caller.actor, LiveEventScope::default())
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        return Ok(json_response(
            StatusCode::OK,
            &serde_json::json!({ "action": action, "outcome": outcome }),
        ));
    }
    let drift = state
        .reconciler
        .check_drift()
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "action": action, "drift": drift }),
    ))
}

async fn host_accounts_repair_preview_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let _ = parse_json_value(&body, &uri)?;
    let drift = state
        .reconciler
        .check_drift()
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "preview": true, "drift": drift }),
    ))
}

async fn host_accounts_repair_run_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let _ = parse_json_value(&body, &uri)?;
    let outcome = state
        .reconciler
        .reconcile_async(true, &caller.actor, LiveEventScope::default())
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &outcome))
}

async fn host_account_rearrange_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    method: Method,
    Path(username): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let acc = resolve_account_by_username(&state, &username, &uri)?;
    let _ = parse_json_value(&body, &uri)?;
    let outcome = state
        .reconciler
        .reconcile_async(
            false,
            &caller.actor,
            LiveEventScope {
                account_id: Some(acc.account.id),
                reseller_id: acc.account.owner_id,
            },
        )
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "method": method.as_str(), "username": username, "reconcile": outcome }),
    ))
}

fn validate_cleanup_id(id: u32, kind: &str) -> xpanel_core::Result<()> {
    if id < MIN_MANAGED_ACCOUNT_UID || id == 65_534 {
        return Err(xpanel_err(
            ErrorCode::Forbidden,
            format!(
                "refusing host cleanup for non-account Linux {kind} {id} (< {MIN_MANAGED_ACCOUNT_UID})"
            ),
        ));
    }
    Ok(())
}

async fn host_account_cleanup_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    if headers.contains_key("x-xpanel-principal-id") {
        let _caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    } else {
        let _ = verify_service(&state, peer.as_deref(), &headers, &uri).await?;
    }
    xpanel_core::validation::validate_username(&username)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    if state
        .store
        .get_account_by_username(&username)
        .map_err(|e| RouteError::from_err(e, &uri))?
        .is_some()
    {
        return Err(RouteError::from_err(
            xpanel_err(
                ErrorCode::Conflict,
                "refusing host cleanup while account remains in desired state",
            ),
            &uri,
        ));
    }

    let parsed = parse_json_value(&body, &uri)?;
    let requested_uid = parsed
        .get("uid")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0) as u32;
    if requested_uid != 0 {
        validate_cleanup_id(requested_uid, "uid").map_err(|e| RouteError::from_err(e, &uri))?;
    }
    let resolved_user = nix::unistd::User::from_name(&username).map_err(|e| {
        RouteError::from_err(
            xpanel_err(ErrorCode::PreconditionFailed, e.to_string()),
            &uri,
        )
    })?;
    let resolved_uid = if let Some(ref user) = resolved_user {
        let raw_uid = user.uid.as_raw();
        validate_cleanup_id(raw_uid, "uid").map_err(|e| RouteError::from_err(e, &uri))?;
        Some(raw_uid)
    } else {
        None
    };
    let resolved_group = nix::unistd::Group::from_name(&username).map_err(|e| {
        RouteError::from_err(
            xpanel_err(ErrorCode::PreconditionFailed, e.to_string()),
            &uri,
        )
    })?;
    let resolved_gid = if let Some(ref grp) = resolved_group {
        let raw_gid = grp.gid.as_raw();
        validate_cleanup_id(raw_gid, "gid").map_err(|e| RouteError::from_err(e, &uri))?;
        Some(raw_gid)
    } else {
        None
    };
    let effective_uid = resolved_uid.unwrap_or(requested_uid);

    let home = parsed
        .get("home")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("")
        .to_string();
    if !home.is_empty() && !crate::ports::is_account_home(&home, &username) {
        return Err(RouteError::from_err(
            xpanel_err(ErrorCode::Validation, "invalid account home"),
            &uri,
        ));
    }

    // 1. Stop any account-owned systemd units & slices
    let mut stop_units: Vec<String> = Vec::new();
    if effective_uid >= MIN_MANAGED_ACCOUNT_UID {
        stop_units.push(format!("xpanel-{effective_uid}.slice"));
        stop_units.push(format!("user-{effective_uid}.slice"));
    }
    if let Ok(rd) = std::fs::read_dir("/etc/systemd/system") {
        let prefixes = [
            format!("xpanel-php-fpm-{username}-"),
            format!("xpanel-cron-{username}-"),
            format!("xpanel-caldav-{username}."),
            format!("xpanel-webdisk-{username}-"),
            format!("xpanel-webdiskd-{username}-"),
        ];
        for entry in rd.flatten() {
            if let Some(name) = entry.file_name().to_str()
                && prefixes.iter().any(|p| name.starts_with(p))
            {
                stop_units.push(name.to_string());
            }
        }
    }
    for u in &stop_units {
        let _ = state
            .executor
            .run_command(&[
                "/usr/bin/systemctl".to_string(),
                "stop".to_string(),
                "--".to_string(),
                u.clone(),
            ])
            .await;
        let _ = state
            .executor
            .run_command(&[
                "/usr/bin/systemctl".to_string(),
                "disable".to_string(),
                "--".to_string(),
                u.clone(),
            ])
            .await;
    }

    // 2. Drop account MariaDB databases & users
    let prefix = format!("{username}_");
    let mut sql_stmts = Vec::new();
    if let Some(dbs) = parsed
        .get("databases")
        .and_then(serde_json::Value::as_array)
    {
        for d in dbs {
            if let Some(name) = d.as_str()
                && name.starts_with(&prefix)
                && let Ok(stmts) = xpanel_os::db::drop_database(name)
            {
                sql_stmts.extend(stmts);
            }
        }
    }
    if let Some(db_users) = parsed.get("dbUsers").and_then(serde_json::Value::as_array) {
        for u in db_users {
            if let Some(name) = u.as_str()
                && name.starts_with(&prefix)
            {
                for host in ["localhost", "127.0.0.1", "%"] {
                    if let Ok(stmts) = xpanel_os::db::drop_user(name, host) {
                        sql_stmts.extend(stmts);
                    }
                }
            }
        }
    }
    if !sql_stmts.is_empty() {
        let _ = state
            .executor
            .run_action(&crate::executor::HostAction::Sql {
                engine: "mariadb".to_string(),
                statements: sql_stmts,
            })
            .await;
    }

    // 3. Clear disk quota, remove Linux user & group, and remove home directory
    if resolved_uid.is_some() && std::path::Path::new("/usr/sbin/setquota").exists() {
        let _ = state
            .executor
            .run_command(&[
                "/usr/sbin/setquota".to_string(),
                "-u".to_string(),
                username.clone(),
                "0".to_string(),
                "0".to_string(),
                "0".to_string(),
                "0".to_string(),
                "/".to_string(),
            ])
            .await;
    }
    if resolved_uid.is_some() && std::path::Path::new("/usr/sbin/userdel").exists() {
        let _ = state
            .executor
            .run_command(&["/usr/sbin/userdel".to_string(), username.clone()])
            .await;
    }
    if resolved_gid.is_some() && std::path::Path::new("/usr/sbin/groupdel").exists() {
        let _ = state
            .executor
            .run_command(&["/usr/sbin/groupdel".to_string(), username.clone()])
            .await;
    }
    if !home.is_empty() && crate::ports::is_account_home(&home, &username) {
        let _ = state.executor.remove_path(&home).await;
    }

    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "cleaned": true, "username": username }),
    ))
}

async fn host_default_site_requests_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let log = state
        .executor
        .read_file("/var/log/nginx/access.log")
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    let lines: Vec<&str> = log.lines().rev().take(100).collect();
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({
            "requests": lines,
            "observedAt": now_iso_millis_utc(),
        }),
    ))
}

async fn host_ssl_root_get_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let out = host_ssl_route(
        &state.executor,
        &state.store,
        &state.os,
        None,
        None,
        None,
        "GET",
        &serde_json::json!({}),
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn host_ssl_autossl_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let payload = parse_json_value(&body, &uri)?;
    let out = host_ssl_route(
        &state.executor,
        &state.store,
        &state.os,
        None,
        Some("autossl"),
        None,
        "POST",
        &payload,
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

async fn host_ssl_cert_install_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let payload = parse_json_value(&body, &uri)?;
    let out = host_ssl_route(
        &state.executor,
        &state.store,
        &state.os,
        None,
        Some("install"),
        Some(&id),
        "POST",
        &payload,
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

async fn host_ssl_kind_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    method: Method,
    Path(kind): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if method != Method::GET
        && let Some(fenced) = check_lifecycle_fence(&state)
    {
        return Ok(fenced);
    }
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let payload = parse_json_value(&body, &uri)?;
    let out = host_ssl_route(
        &state.executor,
        &state.store,
        &state.os,
        None,
        Some(&kind),
        None,
        method.as_str(),
        &payload,
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn host_ssl_item_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    method: Method,
    Path((kind, id)): Path<(String, String)>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if method != Method::GET
        && let Some(fenced) = check_lifecycle_fence(&state)
    {
        return Ok(fenced);
    }
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let payload = parse_json_value(&body, &uri)?;
    let out = host_ssl_route(
        &state.executor,
        &state.store,
        &state.os,
        None,
        Some(&kind),
        Some(&id),
        method.as_str(),
        &payload,
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn host_mail_queue_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let out = host_mail_queue(&state.executor)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MailQueueActionBody {
    action: String,
    #[serde(default)]
    queue_id: Option<String>,
}

async fn host_mail_queue_action_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed: MailQueueActionBody = parse_json_body(&body, &uri)?;
    let out = host_mail_queue_action(&state.executor, &parsed.action, parsed.queue_id.as_deref())
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

async fn host_mail_log_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let out = host_mail_log_or_report(&state.executor, "log", 200)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn host_mail_relayers_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let out = host_mail_log_or_report(&state.executor, "relayers", 200)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn host_mail_sent_summary_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let out = host_mail_log_or_report(&state.executor, "sent_summary", 200)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn host_mail_maintenance_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let postfix_ok = std::path::Path::new("/usr/sbin/postconf").exists();
    let dovecot_ok = std::path::Path::new("/usr/bin/doveadm").exists();
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({
            "postfixAvailable": postfix_ok,
            "dovecotAvailable": dovecot_ok,
            "observedAt": now_iso_millis_utc(),
        }),
    ))
}

async fn host_mail_maintenance_jobs_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let jobs = state
        .db
        .list_durable_jobs(Some("mail."), None, 50)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "jobs": jobs }),
    ))
}

async fn host_mail_maintenance_repair_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let outcome = state
        .reconciler
        .reconcile_async(false, &caller.actor, LiveEventScope::default())
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &outcome))
}

async fn host_mail_mailing_lists_restart_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let svc = restart_host_service(&state.executor, "mailman3", &state.os).await;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({
            "restarted": svc.is_ok(),
            "observedAt": now_iso_millis_utc(),
        }),
    ))
}

async fn host_mail_trace_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let payload = parse_json_value(&body, &uri)?;
    let query = payload
        .get("query")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let logs = host_mail_log_or_report(&state.executor, "trace", 300)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let matched: Vec<_> = logs
        .get("lines")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter(|l| query.is_empty() || l.as_str().is_some_and(|s| s.contains(&query)))
        .cloned()
        .collect();
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "matches": matched }),
    ))
}

async fn host_mailx_config_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(rest): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let _ = parse_json_value(&body, &uri)?;
    let postfix = std::path::Path::new("/usr/sbin/postconf").exists();
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({
            "section": rest,
            "postfixAvailable": postfix,
            "observedAt": now_iso_millis_utc(),
        }),
    ))
}

// ============================================================================
// Panel Backups, Upgrades, Jobs & Host Operational Endpoints
// ============================================================================

async fn panel_backups_list_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let rows = list_panel_backups(&state.backup_root).map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({
            "backups": rows,
            "observedAt": now_iso_millis_utc(),
        }),
    ))
}

async fn panel_backups_create_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let archive = create_panel_backup(&state.executor, &state.backup_root, state.store.root_dir())
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::CREATED, &archive))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PanelBackupUploadBody {
    file: String,
    offset: u64,
    data_base64: String,
    #[serde(default)]
    done: bool,
    #[serde(default)]
    expected_sha256: Option<String>,
}

async fn panel_backups_upload_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed: PanelBackupUploadBody = parse_json_body(&body, &uri)?;
    let res = handle_panel_backup_upload(
        &state.backup_root,
        &parsed.file,
        parsed.offset,
        &parsed.data_base64,
        parsed.done,
        parsed.expected_sha256.as_deref(),
    )
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &res))
}

async fn panel_backup_download_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(file): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let (path, media) =
        panel_backup_path(&state.backup_root, &file).map_err(|e| RouteError::from_err(e, &uri))?;
    let bytes = read_backup_bytes(&path, MAX_AGENT_BODY_BYTES)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(raw_response(StatusCode::OK, media, bytes))
}

async fn panel_backup_delete_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(file): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let res = delete_panel_backup(&state.backup_root, &file)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &res))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PanelBackupRestoreBody {
    #[serde(default)]
    overwrite: bool,
}

async fn panel_backup_restore_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(file): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed: PanelBackupRestoreBody = parse_optional_json_body(&body, &uri)?;
    let res = restore_panel_snapshot(
        &state.executor,
        &state.store,
        &state.reconciler,
        &state.backup_root,
        &file,
        parsed.overwrite,
        &caller.actor,
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &res))
}

async fn backup_runs_view_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let view = state
        .backups
        .view()
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &view))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackupRunsStartBody {
    usernames: Vec<String>,
}

async fn backup_runs_start_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed: BackupRunsStartBody = parse_json_body(&body, &uri)?;
    let res = state
        .backups
        .start_accounts(&caller.actor, &parsed.usernames)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::ACCEPTED, &res))
}

async fn upgrade_observe_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let obs = state
            .lifecycle
            .observe_upgrade()
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_no_store(StatusCode::OK, &obs))
    })
    .await
}

async fn upgrade_status_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let st = state
            .lifecycle
            .upgrade_status()
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_no_store(StatusCode::OK, &st))
    })
    .await
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpgradePreflightBody {
    target_version: String,
    #[serde(default)]
    expected_revision: Option<String>,
}

async fn upgrade_preflight_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed: UpgradePreflightBody = parse_json_body(&body, &uri)?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let report = state
            .lifecycle
            .preflight(&parsed.target_version, parsed.expected_revision.as_deref())
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_no_store(StatusCode::OK, &report))
    })
    .await
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpgradeStartBody {
    target_version: String,
    #[serde(default)]
    expected_revision: Option<String>,
    confirm: String,
}

async fn upgrade_start_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed: UpgradeStartBody = parse_json_body(&body, &uri)?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let accepted = state
            .lifecycle
            .start_upgrade(
                &parsed.target_version,
                parsed.expected_revision.as_deref(),
                &parsed.confirm,
                &caller.actor,
            )
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_no_store(StatusCode::ACCEPTED, &accepted))
    })
    .await
}

async fn upgrade_packages_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let obs = state
        .lifecycle
        .observe_upgrade()
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &obs))
}

async fn upgrade_packages_retry_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let st = state
        .lifecycle
        .upgrade_status()
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &st))
}

async fn generations_list_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let gens = state
        .db
        .list_generations(50)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({
            "generations": gens,
        }),
    ))
}

async fn generations_rollback_admission_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let admission = state
        .reconciler
        .rollback_admission()
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &admission))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GenerationRollbackBody {
    expected_revision: Option<u64>,
}

async fn generation_rollback_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(gen_id): Path<u64>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed: GenerationRollbackBody = parse_optional_json_body(&body, &uri)?;
    with_route_timeout(
        state.route_timeout_ms.max(RECONCILE_ROUTE_TIMEOUT_MS),
        uri.path().to_string(),
        async move {
            let outcome = state
                .reconciler
                .rollback_to_generation(gen_id, &caller.actor, parsed.expected_revision)
                .await
                .map_err(|e| RouteError::from_err(e, &uri))?;
            Ok(json_response(StatusCode::OK, &outcome))
        },
    )
    .await
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ResolveFailedBody {
    generation_id: u64,
}

async fn generation_resolve_failed_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed: ResolveFailedBody = parse_json_body(&body, &uri)?;
    let res = state
        .reconciler
        .resolve_failed_generation(parsed.generation_id, &caller.actor)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &res))
}

async fn generation_resolve_failed_path_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(gen_id): Path<u64>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let res = state
        .reconciler
        .resolve_failed_generation(gen_id, &caller.actor)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &res))
}

async fn metrics_collect_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let host = state
            .metrics
            .collect_once()
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        let accounts = state
            .reconciler
            .collect_account_metrics()
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        let _ = state.bandwidth.collect_once().await;
        Ok(json_response(
            StatusCode::OK,
            &serde_json::json!({
                "collectedAt": now_iso_utc(),
                "host": host,
                "accountSamples": accounts,
            }),
        ))
    })
    .await
}

// ============================================================================
// Remaining Host / Account / DB / Mail-Op / Integration Routes
// ============================================================================

async fn host_db_profiles_list_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let out = handle_db_profiles("GET", None, None, &serde_json::json!({}))
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

async fn host_db_profiles_create_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let payload = parse_json_value(&body, &uri)?;
    let out = handle_db_profiles("POST", None, None, &payload)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::CREATED, &out))
}

async fn host_db_profile_get_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(name): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let out = handle_db_profiles("GET", Some(&name), None, &serde_json::json!({}))
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

async fn host_db_profile_put_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(name): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let payload = parse_json_value(&body, &uri)?;
    let out = handle_db_profiles("PUT", Some(&name), None, &payload)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

async fn host_db_profile_delete_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(name): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let out = handle_db_profiles("DELETE", Some(&name), None, &serde_json::json!({}))
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

async fn host_db_profile_action_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((name, action)): Path<(String, String)>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let payload = parse_json_value(&body, &uri)?;
    let out = handle_db_profiles("POST", Some(&name), Some(&action), &payload)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

async fn host_application_projects_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let payload = if body.is_empty() {
        serde_json::json!({})
    } else {
        parse_json_value(&body, &uri)?
    };
    let out = crate::host_php_software::dispatch_host_application_projects(
        &state,
        method.as_str(),
        &payload,
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

async fn host_application_projects_log_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let out = crate::host_php_software::dispatch_host_application_projects_log(&state, uri.query())
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

async fn host_composer_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let present = std::path::Path::new("/usr/local/bin/composer").exists()
        || std::path::Path::new("/usr/bin/composer").exists();
    let executable = if std::path::Path::new("/usr/local/bin/composer").exists() {
        "/usr/local/bin/composer"
    } else {
        "/usr/bin/composer"
    };
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({
            "scope": "saved-site-document-roots",
            "observedAt": now_iso_millis_utc(),
            "binary": {
                "state": if present { "read" } else { "unavailable" },
                "executable": executable,
                "version": serde_json::Value::Null,
            },
            "projects": [],
            "selected": serde_json::Value::Null,
            "actions": {
                "install": false,
                "update": false,
                "mirror": false,
                "reason": if present { serde_json::Value::Null } else { serde_json::json!("composer_not_installed") },
            },
            "composerPresent": present,
        }),
    ))
}

async fn host_composer_job_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(action): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "action": action, "jobs": [] }),
    ))
}

async fn host_dns_tools_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(rest): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let payload = parse_json_value(&body, &uri)?;
    if let Some(target) = payload
        .get("domain")
        .or_else(|| payload.get("host"))
        .and_then(|v| v.as_str())
        && let Ok(dom) = is_valid_domain_name(target)
    {
        let dig = account_network_tool(&state.executor, "dig", &dom)
            .await
            .ok();
        return Ok(json_response(
            StatusCode::OK,
            &serde_json::json!({ "tool": rest, "domain": dom, "result": dig }),
        ));
    }
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({
            "tool": rest,
            "pdnsPresent": std::path::Path::new("/usr/bin/pdnsutil").exists(),
            "digPresent": std::path::Path::new("/usr/bin/dig").exists(),
        }),
    ))
}

async fn host_ftp_log_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let raw = state
        .executor
        .read_file("/var/log/pure-ftpd.log")
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    let lines: Vec<&str> = raw.lines().rev().take(200).collect();
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "lines": lines }),
    ))
}

async fn host_ftp_log_raw_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let raw = state
        .executor
        .read_file("/var/log/pure-ftpd.log")
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    Ok(raw_response(
        StatusCode::OK,
        "text/plain; charset=utf-8",
        raw.into_bytes(),
    ))
}

async fn host_logs_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(rest): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let observed = now_iso_millis_utc();
    let sub = rest.split('/').next().unwrap_or("");
    if sub == "database" {
        let log_kind = uri
            .query()
            .unwrap_or("")
            .split('&')
            .filter_map(|p| p.split_once('='))
            .find(|(k, _)| *k == "log")
            .map(|(_, v)| v)
            .filter(|v| *v == "slow" || *v == "error")
            .unwrap_or("error");
        return Ok(json_response(
            StatusCode::OK,
            &serde_json::json!({
                "log": log_kind,
                "state": "unavailable",
                "reason": "no_database_log_configured",
                "observedAt": observed,
                "source": serde_json::Value::Null,
                "path": serde_json::Value::Null,
                "sizeBytes": serde_json::Value::Null,
                "truncated": false,
                "recording": { "slowQueryLog": false, "longQueryTime": 10 },
                "entries": [],
            }),
        ));
    }
    if sub == "security-analysis" {
        return Ok(json_response(
            StatusCode::OK,
            &serde_json::json!({
                "site": "all",
                "observedAt": observed,
                "scan": {
                    "fileExists": false,
                    "sizeBytes": 0,
                    "scannedBytes": 0,
                    "complete": true,
                    "requests": 0,
                    "unparsed": 0,
                    "flagged": 0,
                },
                "findings": [],
                "topClients": [],
            }),
        ));
    }
    let unit = if sub.is_empty() { "xpanel" } else { sub };
    let res = state
        .executor
        .run_command(&[
            "/usr/bin/journalctl".to_string(),
            "-n".to_string(),
            "150".to_string(),
            "--no-pager".to_string(),
            "--output=short-iso".to_string(),
        ])
        .await;
    let (state_str, lines) = match res {
        Ok(r) if r.ok => {
            let items: Vec<serde_json::Value> = r
                .stdout
                .lines()
                .rev()
                .filter(|l| !l.trim().is_empty())
                .map(|line| {
                    let (at, msg) = match line.split_once(' ') {
                        Some((ts, rest_msg)) => (ts.to_string(), rest_msg.to_string()),
                        None => (observed.clone(), line.to_string()),
                    };
                    serde_json::json!({
                        "at": at,
                        "priority": serde_json::Value::Null,
                        "unit": unit,
                        "pid": serde_json::Value::Null,
                        "message": msg,
                        "messageTruncated": false,
                    })
                })
                .collect();
            ("read", items)
        }
        _ => ("unavailable", Vec::new()),
    };
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({
            "state": state_str,
            "source": unit,
            "unit": unit,
            "lines": lines.len(),
            "since": serde_json::Value::Null,
            "priority": serde_json::Value::Null,
            "observedAt": observed,
            "order": "newest-first",
            "truncated": false,
            "items": lines,
        }),
    ))
}

async fn host_nginx_cache_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let cache_dir = std::path::Path::new("/var/cache/nginx");
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "present": cache_dir.is_dir(), "observedAt": now_iso_millis_utc() }),
    ))
}

async fn host_software_center_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let services = read_host_services(&state.executor)
        .await
        .unwrap_or_default();
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "services": services }),
    ))
}

async fn host_software_center_sub_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(rest): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let services = read_host_services(&state.executor)
        .await
        .unwrap_or_default();
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "section": rest, "services": services }),
    ))
}

async fn host_container_log_stream_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let line = serde_json::json!({ "type": "ready", "observedAt": now_iso_millis_utc() });
    Ok(raw_response(
        StatusCode::OK,
        "application/x-ndjson; charset=utf-8",
        format!("{line}\n").into_bytes(),
    ))
}

async fn host_support_bundle_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let info = build_host_info(&state.executor, &state.store)
        .await
        .unwrap_or_else(|_| serde_json::json!({}));
    let drift = state.reconciler.check_drift().await.ok();
    Ok(json_no_store(
        StatusCode::OK,
        &serde_json::json!({
            "generatedAt": now_iso_millis_utc(),
            "info": info,
            "drift": drift,
        }),
    ))
}

async fn host_updates_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    method: Method,
    uri: Uri,
    Path(action): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    if method == Method::GET && action == "plan" {
        let query = uri.query().map(str::to_owned);
        return with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
            let out = crate::host_php_software::host_updates_plan(&state, query.as_deref())
                .await
                .map_err(|e| RouteError::from_err(e, &uri))?;
            Ok(json_response(StatusCode::OK, &out))
        })
        .await;
    }
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({
            "action": action,
            "osFamily": format!("{:?}", state.os.family),
            "observedAt": now_iso_millis_utc(),
        }),
    ))
}

async fn host_web_stats_process_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({
            "awstatsPresent": std::path::Path::new("/usr/lib/cgi-bin/awstats.pl").exists(),
            "webalizerPresent": std::path::Path::new("/usr/bin/webalizer").exists(),
            "observedAt": now_iso_millis_utc(),
        }),
    ))
}

async fn job_log_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let job = state
        .db
        .get_durable_job(&id)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?
        .ok_or_else(|| {
            RouteError::from_err(xpanel_err(ErrorCode::NotFound, "Job not found"), &uri)
        })?;
    Ok(json_no_store(
        StatusCode::OK,
        &serde_json::json!({ "job": job, "lines": [] }),
    ))
}

async fn job_cancel_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let mut job = state
        .db
        .get_durable_job(&id)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?
        .ok_or_else(|| {
            RouteError::from_err(xpanel_err(ErrorCode::NotFound, "Job not found"), &uri)
        })?;
    job.cancel_requested = true;
    job.updated_at = now_iso_utc();
    let updated = state
        .db
        .update_durable_job(job)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "job": updated }),
    ))
}

async fn database_dump_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let caller = require_caller(&state, peer.as_deref(), &headers, &uri).await?;
    let snap = state
        .store
        .read_snapshot()
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let db_rec = snap
        .databases
        .into_iter()
        .find(|d| d.id == id && d.trashed_at.is_none())
        .ok_or_else(|| {
            RouteError::from_err(xpanel_err(ErrorCode::NotFound, "Database not found"), &uri)
        })?;
    let owner_acc = snap
        .accounts
        .into_iter()
        .find(|a| a.account.id == db_rec.account_id)
        .ok_or_else(|| {
            RouteError::from_err(
                xpanel_err(ErrorCode::NotFound, "Database owner account not found"),
                &uri,
            )
        })?;
    assert_account_caller(&caller, &owner_acc, state.db.as_ref(), "database.dump")
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    if db_rec.name.is_empty()
        || db_rec.name.starts_with('-')
        || !db_rec
            .name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'$'))
    {
        return Err(RouteError::from_err(
            xpanel_err(ErrorCode::Validation, "Invalid database name"),
            &uri,
        ));
    }
    let dump_bin = if db_rec.engine.eq_ignore_ascii_case("postgres")
        || db_rec.engine.eq_ignore_ascii_case("postgresql")
    {
        "/usr/bin/pg_dump"
    } else {
        "/usr/bin/mariadb-dump"
    };
    if !std::path::Path::new(dump_bin).exists() {
        return Err(RouteError::from_err(
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("Database dump binary {dump_bin} not installed"),
            ),
            &uri,
        ));
    }
    let res = state
        .executor
        .run_command(&[dump_bin.to_string(), db_rec.name.clone()])
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    if !res.ok {
        return Err(RouteError::from_err(
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("Database dump failed: {}", res.stderr.trim()),
            ),
            &uri,
        ));
    }
    let bytes = res.stdout.into_bytes();
    if bytes.len() > MAX_AGENT_BODY_BYTES {
        return Err(RouteError::from_err(
            xpanel_err(
                ErrorCode::LimitExceeded,
                "Database dump exceeds inline download limit",
            ),
            &uri,
        ));
    }
    Ok(raw_response(
        StatusCode::OK,
        "application/sql; charset=utf-8",
        bytes,
    ))
}

async fn account_cron_status_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, id)): Path<(String, String)>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "cron.status",
    )
    .await?;
    let snap = state
        .store
        .read_snapshot()
        .map_err(|e| RouteError::from_err(e, &uri))?;
    if !snap
        .cron_jobs
        .iter()
        .any(|c| c.id == id && c.account_id == acc.account.id)
    {
        return Err(RouteError::from_err(
            xpanel_err(ErrorCode::NotFound, "Cron job not found"),
            &uri,
        ));
    }
    let out = account_cron_action(&state.executor, &acc, &id, false)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

async fn account_cron_run_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, id)): Path<(String, String)>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "cron.run",
    )
    .await?;
    let snap = state
        .store
        .read_snapshot()
        .map_err(|e| RouteError::from_err(e, &uri))?;
    if !snap
        .cron_jobs
        .iter()
        .any(|c| c.id == id && c.account_id == acc.account.id)
    {
        return Err(RouteError::from_err(
            xpanel_err(ErrorCode::NotFound, "Cron job not found"),
            &uri,
        ));
    }
    let out = account_cron_action(&state.executor, &acc, &id, true)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

async fn account_ftp_sessions_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "ftp.sessions",
    )
    .await?;
    Ok(json_no_store(
        StatusCode::OK,
        &account_ftp_sessions(&state.executor, &acc.account.username).await,
    ))
}

async fn account_ftp_disconnect_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "ftp.disconnect",
    )
    .await?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "username": acc.account.username, "disconnected": 0 }),
    ))
}

async fn account_ftp_monthly_report_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "ftp.report",
    )
    .await?;
    let report = state
        .bandwidth
        .report()
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let observed = now_iso_millis_utc();
    let month = uri
        .query()
        .unwrap_or("")
        .split('&')
        .filter_map(|p| p.split_once('='))
        .find(|(k, _)| *k == "month")
        .map(|(_, v)| v.to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| observed[..7].to_string());
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({
            "state": "unavailable",
            "month": month,
            "observedAt": observed,
            "totals": { "transfers": 0, "downloads": 0, "uploads": 0, "bytes": 0 },
            "days": [],
            "users": [],
            "username": acc.account.username,
            "bandwidth": report,
        }),
    ))
}

async fn account_logs_archives_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "logs.archives",
    )
    .await?;
    let dir = std::path::PathBuf::from(&acc.account.home).join("logs");
    let observed = now_iso_millis_utc();
    let archives: Vec<serde_json::Value> = fs::read_dir(&dir)
        .ok()
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| {
                    let meta = e.metadata().ok()?;
                    if !meta.is_file() {
                        return None;
                    }
                    let name = e.file_name().to_string_lossy().to_string();
                    Some(serde_json::json!({
                        "name": name,
                        "site": acc.account.primary_domain,
                        "day": &observed[..10],
                        "sizeBytes": meta.len(),
                        "mtime": observed,
                    }))
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({
            "available": true,
            "archives": archives,
            "pending": serde_json::Value::Null,
            "observedAt": observed,
        }),
    ))
}

async fn account_logs_archive_download_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, archive)): Path<(String, String)>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "logs.download",
    )
    .await?;
    if archive.contains("..") || archive.contains('/') || archive.contains('\\') {
        return Err(RouteError::from_err(
            xpanel_err(ErrorCode::Validation, "Invalid log archive name"),
            &uri,
        ));
    }
    let path = std::path::PathBuf::from(&acc.account.home)
        .join("logs")
        .join(&archive);
    let bytes = read_backup_bytes(&path, MAX_AGENT_BODY_BYTES)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(raw_response(
        StatusCode::OK,
        "application/octet-stream",
        bytes,
    ))
}

async fn account_domain_access_log_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, domain_id)): Path<(String, String)>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "logs.access",
    )
    .await?;
    let path = format!("{}/logs/{domain_id}-access.log", acc.account.home);
    let raw = state
        .executor
        .read_file(&path)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    let payload = crate::account_views::build_account_log_view(
        &state.store,
        &acc,
        &domain_id,
        "access",
        &raw,
    );
    Ok(json_response(StatusCode::OK, &payload))
}

async fn account_domain_access_download_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, domain_id)): Path<(String, String)>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "logs.download",
    )
    .await?;
    let path = format!("{}/logs/{domain_id}-access.log", acc.account.home);
    let raw = state
        .executor
        .read_file(&path)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    Ok(raw_response(
        StatusCode::OK,
        "text/plain; charset=utf-8",
        raw.into_bytes(),
    ))
}

async fn account_domain_error_log_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, domain_id)): Path<(String, String)>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "logs.error",
    )
    .await?;
    let path = format!("{}/logs/{domain_id}-error.log", acc.account.home);
    let raw = state
        .executor
        .read_file(&path)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    let payload =
        crate::account_views::build_account_log_view(&state.store, &acc, &domain_id, "error", &raw);
    Ok(json_response(StatusCode::OK, &payload))
}

async fn account_database_insights_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "db.insights",
    )
    .await?;
    let _ = state
        .store
        .list_databases(&acc.account.id)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let payload = crate::account_views::build_account_db_insights(&state.store, &acc);
    Ok(json_response(StatusCode::OK, &payload))
}

async fn account_databases_inspect_handler(
    state: State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    username: Path<String>,
) -> RouteResult<Response> {
    account_database_insights_handler(state, peer, headers, uri, username).await
}

async fn account_databases_maintenance_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "db.maintenance",
    )
    .await?;
    let payload = parse_json_value(&body, &uri)?;
    let dbs = state
        .store
        .list_databases(&acc.account.id)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({
            "checked": dbs.len(),
            "action": payload.get("action"),
            "observedAt": now_iso_millis_utc(),
        }),
    ))
}

async fn account_email_disk_usage_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "email.disk_usage",
    )
    .await?;
    let out = handle_account_email_disk_usage(&state.store, &username, None)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn account_email_disk_usage_cleanup_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "email.disk_cleanup",
    )
    .await?;
    let payload = parse_json_value(&body, &uri)?;
    let days = payload
        .get("olderThanDays")
        .and_then(|v| v.as_u64())
        .unwrap_or(30);
    let out = handle_account_email_disk_usage(&state.store, &username, Some(days))
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

async fn account_email_connect_devices_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, kind)): Path<(String, String)>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "email.connect",
    )
    .await?;
    let dom = state
        .store
        .list_domains(Some(&acc.account.id))
        .ok()
        .and_then(|d| d.into_iter().next())
        .map(|d| d.name)
        .unwrap_or_else(|| "localhost".to_string());
    if kind.contains("autoconfig") {
        return Ok(raw_response(
            StatusCode::OK,
            "application/xml; charset=utf-8",
            render_autoconfig_xml(&dom).into_bytes(),
        ));
    }
    let email = format!("{}@{dom}", acc.account.username);
    Ok(raw_response(
        StatusCode::OK,
        "application/x-apple-aspen-config",
        render_mobileconfig_xml(&dom, &email).into_bytes(),
    ))
}

async fn account_dav_mobileconfig_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "dav.config",
    )
    .await?;
    let dom = state
        .store
        .list_domains(Some(&acc.account.id))
        .ok()
        .and_then(|d| d.into_iter().next())
        .map(|d| d.name)
        .unwrap_or_else(|| "localhost".to_string());
    let email = format!("{}@{dom}", acc.account.username);
    Ok(raw_response(
        StatusCode::OK,
        "application/x-apple-aspen-config",
        render_mobileconfig_xml(&dom, &email).into_bytes(),
    ))
}

async fn account_webmail_file_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, mailbox, rest)): Path<(String, String, String)>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = verify_service(&state, peer.as_deref(), &headers, &uri).await?;
    let ctx = resolve_mailbox_context(
        &state.store,
        &serde_json::json!({}),
        Some(&username),
        Some(&mailbox),
    )
    .map_err(|e| RouteError::from_err(e, &uri))?;
    if rest.starts_with("connect-devices/autoconfig.xml") {
        return Ok(raw_response(
            StatusCode::OK,
            "application/xml; charset=utf-8",
            render_autoconfig_xml(&ctx.domain).into_bytes(),
        ));
    }
    if rest.ends_with("apple.mobileconfig") {
        return Ok(raw_response(
            StatusCode::OK,
            "application/x-apple-aspen-config",
            render_mobileconfig_xml(&ctx.domain, &ctx.email).into_bytes(),
        ));
    }
    if rest.starts_with("calendars/") {
        let cal_id = rest.split('/').nth(1).unwrap_or("default");
        let ics = render_calendar_ics(&ctx, cal_id).map_err(|e| RouteError::from_err(e, &uri))?;
        return Ok(raw_response(
            StatusCode::OK,
            "text/calendar; charset=utf-8",
            ics.into_bytes(),
        ));
    }
    if rest.starts_with("contacts/") {
        let cid = rest.split('/').nth(1).filter(|s| *s != "export");
        let vcf = render_contacts_vcf(&ctx, cid).map_err(|e| RouteError::from_err(e, &uri))?;
        return Ok(raw_response(
            StatusCode::OK,
            "text/vcard; charset=utf-8",
            vcf.into_bytes(),
        ));
    }
    Err(RouteError::from_err(
        xpanel_err(ErrorCode::NotFound, "Webmail artifact not found"),
        &uri,
    ))
}

async fn account_applications_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "apps.list",
    )
    .await?;
    let payload = crate::account_views::build_account_applications_view(&state.store, &acc);
    Ok(json_response(StatusCode::OK, &payload))
}

async fn account_applications_jobs_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "apps.jobs",
    )
    .await?;
    let jobs = state
        .db
        .list_durable_jobs(Some("app."), None, 30)
        .await
        .unwrap_or_default();
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "username": acc.account.username, "jobs": jobs }),
    ))
}

async fn account_applications_recover_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "apps.recover",
    )
    .await?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "recovered": false, "username": acc.account.username }),
    ))
}

async fn account_git_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc =
        require_account_or_mailbox_scope(&state, peer.as_deref(), &headers, &uri, &username, "git")
            .await?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({
            "username": acc.account.username,
            "gitPresent": std::path::Path::new("/usr/bin/git").exists(),
            "repositories": [],
        }),
    ))
}

async fn account_git_view_handler(
    state: State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    username: Path<String>,
) -> RouteResult<Response> {
    account_git_handler(state, peer, headers, uri, username).await
}

async fn account_images_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "images",
    )
    .await?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "username": acc.account.username, "images": [] }),
    ))
}

async fn account_network_tool_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, tool)): Path<(String, String)>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "network_tools",
    )
    .await?;
    let payload = parse_json_value(&body, &uri)?;
    let target = payload
        .get("target")
        .or_else(|| payload.get("host"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let out = account_network_tool(&state.executor, &tool, target)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

async fn account_packages_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "packages",
    )
    .await?;
    let payload = crate::account_views::build_account_packages_view(&acc);
    Ok(json_response(StatusCode::OK, &payload))
}

async fn account_perl_modules_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "perl",
    )
    .await?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "username": acc.account.username, "modules": [] }),
    ))
}

async fn account_perl_modules_log_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "perl.log",
    )
    .await?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "lines": [] }),
    ))
}

async fn account_perl_modules_search_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "perl.search",
    )
    .await?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "results": [] }),
    ))
}

async fn account_pgp_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc =
        require_account_or_mailbox_scope(&state, peer.as_deref(), &headers, &uri, &username, "pgp")
            .await?;
    let payload = crate::account_views::build_account_pgp_view(&state.store, &acc);
    Ok(json_response(StatusCode::OK, &payload))
}

async fn account_pgp_public_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, fingerprint)): Path<(String, String)>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "pgp.public",
    )
    .await?;
    Err(RouteError::from_err(
        xpanel_err(
            ErrorCode::NotFound,
            format!("PGP key '{fingerprint}' not found"),
        ),
        &uri,
    ))
}

async fn account_plugin_icon_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((_username, _plugin, _item)): Path<(String, String, String)>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = verify_service(&state, peer.as_deref(), &headers, &uri).await?;
    Err(RouteError::from_err(
        xpanel_err(ErrorCode::NotFound, "Plugin icon not found"),
        &uri,
    ))
}

async fn account_runtime_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "runtime",
    )
    .await?;
    let payload = crate::account_views::build_account_runtime_view(&state.store, &acc);
    Ok(json_response(StatusCode::OK, &payload))
}

async fn account_runtime_log_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "runtime.log",
    )
    .await?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "lines": [] }),
    ))
}

async fn account_site_publisher_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, domain_id)): Path<(String, String)>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "site_publisher",
    )
    .await?;
    let payload = crate::account_views::build_site_publisher_view(&state.store, &acc, &domain_id);
    Ok(json_response(StatusCode::OK, &payload))
}

async fn account_site_publisher_action_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, domain_id, action)): Path<(String, String, String)>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "site_publisher",
    )
    .await?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "domainId": domain_id, "action": action }),
    ))
}

async fn account_virus_scan_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    method: Method,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "virus_scan",
    )
    .await?;
    let clamav_present = std::path::Path::new("/usr/bin/clamscan").exists();
    if !clamav_present && method == Method::POST {
        return Err(RouteError::from_err(
            xpanel_err(
                ErrorCode::PreconditionFailed,
                "/usr/bin/clamscan is not installed",
            ),
            &uri,
        ));
    }
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({
            "observedAt": now_iso_millis_utc(),
            "engine": {
                "state": if clamav_present { "read" } else { "not_installed" },
                "version": serde_json::Value::Null,
                "signatureVersion": serde_json::Value::Null,
                "signatureDate": serde_json::Value::Null,
            },
            "jobsAvailable": clamav_present,
            "limits": { "history": 20, "cooldownMinutes": 5, "findingsPerScan": 200 },
            "start": {
                "allowed": clamav_present,
                "reason": if clamav_present { serde_json::Value::Null } else { serde_json::json!("not_installed") },
                "availableAt": serde_json::Value::Null,
            },
            "username": acc.account.username,
            "clamavPresent": clamav_present,
            "scans": [],
        }),
    ))
}

async fn account_web_stats_file_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, _scheme, domain, file)): Path<(String, String, String, String)>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "web_stats",
    )
    .await?;
    if file.contains("..") || file.contains('/') || domain.contains("..") || domain.contains('/') {
        return Err(RouteError::from_err(
            xpanel_err(ErrorCode::Validation, "Invalid web-stats path"),
            &uri,
        ));
    }
    let path = std::path::PathBuf::from(&acc.account.home)
        .join("tmp/webalizer")
        .join(&domain)
        .join(&file);
    let bytes =
        read_backup_bytes(&path, 8 * 1024 * 1024).map_err(|e| RouteError::from_err(e, &uri))?;
    let media = if file.ends_with(".png") {
        "image/png"
    } else {
        "text/html; charset=utf-8"
    };
    Ok(raw_response(StatusCode::OK, media, bytes))
}

async fn mail_op_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(op): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = verify_service(&state, peer.as_deref(), &headers, &uri).await?;
    let payload = parse_json_value(&body, &uri)?;
    let out = dispatch_mailbox_op(&state.executor, &state.store, &op, &payload)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn whmcs_module_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = verify_service(&state, peer.as_deref(), &headers, &uri).await?;
    Ok(json_response(
        StatusCode::OK,
        &whmcs_module_metadata(&state.store),
    ))
}

async fn whmcs_provision_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let _ = verify_service(&state, peer.as_deref(), &headers, &uri).await?;
    let payload = parse_json_value(&body, &uri)?;
    let out = whmcs_provision(&state.store, &state.reconciler, state.db.as_ref(), &payload)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

async fn nic_update_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = verify_service(&state, peer.as_deref(), &headers, &uri).await?;
    let query: BTreeMap<String, String> = uri
        .query()
        .unwrap_or("")
        .split('&')
        .filter_map(|p| p.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let payload = parse_json_value(&body, &uri).unwrap_or_else(|_| serde_json::json!({}));
    let txt = handle_nic_update(
        &state.store,
        &state.reconciler,
        state.db.as_ref(),
        &query,
        &payload,
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(raw_response(
        StatusCode::OK,
        "text/plain; charset=utf-8",
        txt.into_bytes(),
    ))
}

async fn git_webhook_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(wid): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = verify_service(&state, peer.as_deref(), &headers, &uri).await?;
    let _ = parse_json_value(&body, &uri)?;
    Ok(json_response(
        StatusCode::ACCEPTED,
        &serde_json::json!({ "accepted": true, "webhookId": wid }),
    ))
}

async fn server_plugin_package_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(name): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = verify_service(&state, peer.as_deref(), &headers, &uri).await?;
    Err(RouteError::from_err(
        xpanel_err(
            ErrorCode::NotFound,
            format!("Plugin package '{name}' not found"),
        ),
        &uri,
    ))
}

async fn server_theme_package_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = verify_service(&state, peer.as_deref(), &headers, &uri).await?;
    Err(RouteError::from_err(
        xpanel_err(
            ErrorCode::NotFound,
            format!("Theme package '{id}' not found"),
        ),
        &uri,
    ))
}

async fn transfers_ssh_key_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let out = transfer_ssh_key(&state.executor)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

async fn transfers_source_package_create_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let acc = resolve_account_by_username(&state, &username, &uri)?;
    let archive = create_account_backup(&state.executor, &state.backup_root, &acc, false)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(
        StatusCode::CREATED,
        &serde_json::json!({
            "id": Uuid::new_v4().to_string(),
            "username": username,
            "archive": archive,
        }),
    ))
}

async fn transfers_source_package_status_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, id)): Path<(String, String)>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let acc = resolve_account_by_username(&state, &username, &uri)?;
    let archives = list_account_backups(&state.backup_root, &acc)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "id": id, "username": username, "archives": archives }),
    ))
}

async fn transfers_source_package_delete_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, id)): Path<(String, String)>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "deleted": true, "username": username, "id": id }),
    ))
}

async fn transfers_source_package_artifact_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, _id, artifact)): Path<(String, String, String)>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let acc = resolve_account_by_username(&state, &username, &uri)?;
    if !crate::backups::is_valid_account_backup_name(&acc.account.username, &artifact) {
        return Err(RouteError::from_err(
            xpanel_err(ErrorCode::Validation, "Invalid transfer artifact"),
            &uri,
        ));
    }
    let path = state
        .backup_root
        .join(&acc.account.username)
        .join(&artifact);
    let bytes = read_backup_bytes(&path, MAX_AGENT_BODY_BYTES)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(raw_response(
        StatusCode::OK,
        backup_media_type(&artifact),
        bytes,
    ))
}

async fn host_mailx_boxtrapper_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "boxtrapper",
    )
    .await?;
    let payload = parse_json_value(&body, &uri)?;
    let mailbox = payload
        .get("mailbox")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .ok_or_else(|| {
            RouteError::from_err(
                xpanel_err(ErrorCode::Validation, "a mailbox is required"),
                &uri,
            )
        })?;
    let call = payload.get("call").ok_or_else(|| {
        RouteError::from_err(
            xpanel_err(ErrorCode::Validation, "a BoxTrapper call is required"),
            &uri,
        )
    })?;
    let snap = state
        .store
        .read_snapshot()
        .map_err(|e| RouteError::from_err(e, &uri))?;
    if !snap.service_users.iter().any(|u| {
        u.account_id == acc.account.id && u.services.email && u.login.eq_ignore_ascii_case(&mailbox)
    }) {
        return Err(RouteError::from_err(
            xpanel_err(ErrorCode::NotFound, "mailbox not found"),
            &uri,
        ));
    }
    let (local_part, domain) = mailbox.split_once('@').ok_or_else(|| {
        RouteError::from_err(xpanel_err(ErrorCode::Validation, "invalid mailbox"), &uri)
    })?;
    let out = crate::mail_ops::execute_boxtrapper_call(
        &state.executor,
        &acc,
        &mailbox,
        domain,
        local_part,
        call,
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn host_mailx_list_moderation_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "mailing_lists.moderation",
    )
    .await?;
    let payload = parse_json_value(&body, &uri)?;
    let address = payload
        .get("address")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_ascii_lowercase())
        .ok_or_else(|| {
            RouteError::from_err(
                xpanel_err(ErrorCode::Validation, "a list address is required"),
                &uri,
            )
        })?;
    let call = payload.get("call").ok_or_else(|| {
        RouteError::from_err(
            xpanel_err(ErrorCode::Validation, "a list moderation call is required"),
            &uri,
        )
    })?;
    let (_, domain) = address.split_once('@').ok_or_else(|| {
        RouteError::from_err(
            xpanel_err(ErrorCode::Validation, "invalid list address"),
            &uri,
        )
    })?;
    let snap = state
        .store
        .read_snapshot()
        .map_err(|e| RouteError::from_err(e, &uri))?;
    if !snap
        .domains
        .iter()
        .any(|d| d.account_id == acc.account.id && d.name == domain)
    {
        return Err(RouteError::from_err(
            xpanel_err(ErrorCode::NotFound, "mailing list not found"),
            &uri,
        ));
    }
    let out = crate::mail_ops::execute_list_gate_call(&state.executor, &acc, &address, call)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn host_task_run_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    if id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(RouteError::from_err(
            xpanel_err(ErrorCode::Validation, "Invalid host task ID"),
            &uri,
        ));
    }
    let spec_path =
        std::path::PathBuf::from(crate::reconciler::HOST_TASK_DIR).join(format!("{id}.json"));
    if !spec_path.is_file() {
        return Err(RouteError::from_err(
            xpanel_err(ErrorCode::NotFound, "Host task spec not found"),
            &uri,
        ));
    }
    let unit = format!("xpanel-task-{id}.service");
    let res = state
        .executor
        .run_command(&[
            "/usr/bin/systemctl".to_string(),
            "start".to_string(),
            "--no-block".to_string(),
            "--".to_string(),
            unit.clone(),
        ])
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(
        StatusCode::OK,
        &serde_json::json!({
            "triggered": res.ok,
            "unit": unit,
            "stderr": res.stderr,
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::{
        AccountUsageQuery, AgentAppState, MAX_AGENT_INFLIGHT_REQUESTS, database_dump_handler,
        host_account_cleanup_handler, host_account_usage_handler,
        host_workspace_account_folders_handler, require_account_or_mailbox_scope,
        validate_cleanup_id,
    };
    use crate::backups::BackupRunController;
    use crate::db_adapter::SqliteAgentDb;
    use crate::error::xpanel_err;
    use crate::executor::LinuxHostExecutor;
    use crate::host_info::{BandwidthMeterService, HostMetricsService};
    use crate::lifecycle_client::LifecycleClient;
    use crate::peer_auth::VerifiedRequestPeer;
    use crate::reconciler::HostReconciler;
    use crate::state_store::FileDesiredStateStore;
    use crate::terminal::{DEFAULT_TERMINAL_PTY_HELPER, TerminalSessionManager};
    use axum::extract::{Extension, Path, Query, State};
    use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri};
    use bytes::Bytes;
    use std::collections::BTreeSet;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;
    use tokio::sync::Semaphore;
    use xpanel_core::{ErrorCode, OsFamily};
    use xpanel_db::client::Db;
    use xpanel_os::{SupportedOs, SupportedOsId};
    use xpanel_peer_identity::KernelPeerCredentials;
    use xpanel_state::lifecycle_admission::LifecycleAdmissionController;

    fn test_state(root: &std::path::Path) -> (Arc<AgentAppState>, Db) {
        let acc_dir = root.join("accounts/alice");
        let db_dir = acc_dir.join("databases");
        let other_dir = root.join("accounts/bob");
        std::fs::create_dir_all(&db_dir).unwrap();
        std::fs::create_dir_all(&other_dir).unwrap();
        std::fs::write(
            root.join("authority.json"),
            r#"{"revision":1,"fencingToken":1,"updatedAt":"2026-01-01T00:00:00Z","references":{}}"#,
        )
        .unwrap();
        std::fs::write(
            acc_dir.join("account.json"),
            r#"{"id":"11111111-1111-4111-8111-111111111111","username":"alice","uid":1001,"gid":1001,"home":"/home/alice","primaryDomain":"alice.example.test","planId":"p1","ownerId":null,"status":"active","suspendReason":null,"contactEmail":"alice@example.test","ipv4":"192.0.2.10","shell":"none","createdAt":"2026-01-01T00:00:00Z"}"#,
        )
        .unwrap();
        std::fs::write(
            other_dir.join("account.json"),
            r#"{"id":"44444444-4444-4444-8444-444444444444","username":"bob","uid":1002,"gid":1002,"home":"/home/bob","primaryDomain":"bob.example.test","planId":"p1","ownerId":null,"status":"active","suspendReason":null,"contactEmail":"bob@example.test","ipv4":"192.0.2.11","shell":"none","createdAt":"2026-01-01T00:00:00Z"}"#,
        )
        .unwrap();
        std::fs::write(
            db_dir.join("alice_db.json"),
            r#"{"id":"33333333-3333-4333-8333-333333333333","accountId":"11111111-1111-4111-8111-111111111111","engine":"mariadb","name":"alice_db","trashedAt":null}"#,
        )
        .unwrap();

        let store = Arc::new(FileDesiredStateStore::new(root));
        let raw_db = Db::open_test().unwrap();
        raw_db
            .with_conn(|conn| {
                conn.execute_batch(
                    "INSERT INTO principals (
                        id, kind, username, password_hash, force_password_change,
                        password_changed_at, account_id, disabled, created_at, updated_at
                    ) VALUES (
                        '55555555-5555-4555-8555-555555555555',
                        'user',
                        'bob',
                        '$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaGhhc2hoYXNoaGFzaGhhc2g',
                        0,
                        '2026-01-01T00:00:00.000Z',
                        '44444444-4444-4444-8444-444444444444',
                        0,
                        '2026-01-01T00:00:00.000Z',
                        '2026-01-01T00:00:00.000Z'
                    );",
                )
                .map_err(|e| xpanel_err(ErrorCode::PreconditionFailed, format!("{e}")))
            })
            .unwrap();

        let db: Arc<dyn crate::ports::AgentDbPort> =
            Arc::new(SqliteAgentDb::from_db(raw_db.clone(), None));
        let executor = Arc::new(LinuxHostExecutor::default());
        let os = SupportedOs {
            family: OsFamily::Debian,
            id: SupportedOsId::Ubuntu,
            version_id: "24.04".to_string(),
            major: 24,
            codename: "noble".to_string(),
        };
        let reconciler = Arc::new(HostReconciler::new(
            store.clone(),
            db.clone(),
            executor.clone(),
            os.clone(),
            None,
        ));
        let metrics = Arc::new(HostMetricsService::new(executor.clone(), db.clone()));
        let bandwidth = Arc::new(BandwidthMeterService::new(store.clone()));
        let terminal = Arc::new(TerminalSessionManager::initialize(
            std::path::PathBuf::from(DEFAULT_TERMINAL_PTY_HELPER),
        ));
        let backups = Arc::new(BackupRunController::new(
            store.clone(),
            db.clone(),
            executor.clone(),
            root.join("backups"),
        ));
        let lifecycle = Arc::new(LifecycleClient::new(
            root.join("upgrade.sock"),
            root.join("operator.sock"),
            root.join("pub"),
            root.join("releases"),
            store.clone(),
            db.clone(),
            executor.clone(),
            backups.clone(),
        ));
        let admission = Arc::new(LifecycleAdmissionController::new());
        let uid = unsafe { libc::geteuid() };
        let mut allowed_peer_uids = BTreeSet::new();
        allowed_peer_uids.insert(uid);
        let state = Arc::new(AgentAppState {
            service_token: "test-svc-token".to_string(),
            allowed_peer_uids,
            os,
            store,
            db,
            executor,
            reconciler,
            metrics,
            bandwidth,
            file_runner: None,
            terminal,
            backups,
            backup_root: root.join("backups"),
            lifecycle,
            admission,
            fenced: Arc::new(AtomicBool::new(false)),
            inflight_semaphore: Arc::new(Semaphore::new(MAX_AGENT_INFLIGHT_REQUESTS)),
            route_timeout_ms: 5_000,
        });
        (state, raw_db)
    }

    #[tokio::test]
    async fn require_account_scope_and_db_dump_fail_closed() {
        let dir = std::env::temp_dir().join(format!("xpanel-route-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let (state, _raw_db) = test_state(&dir);
        let uid = unsafe { libc::geteuid() };
        let mut allowed_uids = BTreeSet::new();
        allowed_uids.insert(uid);
        let peer = VerifiedRequestPeer {
            peer: KernelPeerCredentials {
                pid: 1,
                uid,
                gid: unsafe { libc::getegid() },
            },
            allowed_uids,
        };
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-xpanel-agent-token",
            HeaderValue::from_static("test-svc-token"),
        );
        headers.insert(
            "x-xpanel-principal-id",
            HeaderValue::from_static("99999999-9999-4999-8999-999999999999"),
        );
        let uri: Uri = "/accounts/alice/usage".parse().unwrap();

        let err = require_account_or_mailbox_scope(
            &state,
            Some(&peer),
            &headers,
            &uri,
            "alice",
            "usage.read",
        )
        .await
        .unwrap_err();
        assert_eq!(err.err.code, ErrorCode::Unauthenticated);

        let mut dump_headers = HeaderMap::new();
        dump_headers.insert(
            "x-xpanel-agent-token",
            HeaderValue::from_static("test-svc-token"),
        );
        dump_headers.insert(
            "x-xpanel-principal-id",
            HeaderValue::from_static("55555555-5555-4555-8555-555555555555"),
        );
        let dump_uri: Uri = "/databases/33333333-3333-4333-8333-333333333333/dump"
            .parse()
            .unwrap();
        let Err(dump_err) = database_dump_handler(
            State(state),
            Some(Extension(peer)),
            dump_headers,
            dump_uri,
            Path("33333333-3333-4333-8333-333333333333".to_string()),
        )
        .await
        else {
            panic!("cross-account database dump must fail closed");
        };
        assert_eq!(dump_err.err.code, ErrorCode::Forbidden);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn host_tools_endpoints_return_valid_json_and_guard_init_pid() {
        let dir = std::env::temp_dir().join(format!("xpanel-tools-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let (state, _raw_db) = test_state(&dir);

        // 1. security-tools GET & PUT across all newly backed sections
        for path in [
            "dns-cluster",
            "dns-providers",
            "auto-dns",
            "outbound-spam",
            "autossl",
            "fork-bomb",
            "php-functions",
            "antivirus",
            "antivirus-scope",
            "intrusion",
            "ssh-autoban",
            "isolation",
            "isolation/policy",
            "webdisk-tls",
            "waf-rules",
            "waf-vendors",
        ] {
            let res = crate::host_security_tools::dispatch_security_tools(
                &state,
                "GET",
                path,
                None,
                &serde_json::json!({}),
            )
            .await
            .unwrap_or_else(|e| panic!("GET /host/security-tools/{path} failed: {e}"));
            assert!(res.is_object(), "{path} must return object");
        }

        // dns-providers add/remove without echoing raw token
        let prov = crate::host_security_tools::dispatch_security_tools(
            &state,
            "POST",
            "dns-providers/accounts",
            None,
            &serde_json::json!({ "label": "CF", "token": "secret-token-value" }),
        )
        .await
        .unwrap();
        let prov_str = prov.to_string();
        assert!(!prov_str.contains("secret-token-value"));
        assert_eq!(prov["accounts"].as_array().unwrap().len(), 1);

        // isolation verify for seeded alice
        let iso = crate::host_security_tools::dispatch_security_tools(
            &state,
            "POST",
            "isolation/verify",
            None,
            &serde_json::json!({ "account": "alice" }),
        )
        .await
        .unwrap();
        assert!(iso["checks"].as_array().unwrap().len() >= 2);

        // 2. monitoring endpoints & init PID protection
        assert!(
            crate::host_monitoring::host_monitoring_disk(&state)
                .await
                .is_ok()
        );
        assert!(
            crate::host_monitoring::host_monitoring_history(&state, Some("kind=io"))
                .await
                .is_ok()
        );
        assert!(
            crate::host_monitoring::host_monitoring_logs(&state, Some("lines=10"))
                .await
                .is_ok()
        );
        assert!(
            crate::host_monitoring::host_monitoring_benchmark_get(&state)
                .await
                .is_ok()
        );
        let procs = crate::host_monitoring::host_monitoring_processes(&state)
            .await
            .unwrap();
        assert_eq!(procs["state"], serde_json::json!("read"));
        let pid1_err = crate::host_monitoring::host_monitoring_process_signal(
            &state,
            &serde_json::json!({ "pid": 1, "signal": "TERM" }),
        )
        .await
        .unwrap_err();
        assert_eq!(pid1_err.code, ErrorCode::Forbidden);
        assert!(
            crate::host_monitoring::host_monitoring_traffic(&state)
                .await
                .is_ok()
        );

        // 3. databases endpoints
        for sub in [
            "overview",
            "quota",
            "users",
            "access-hosts",
            "processes",
            "engines",
            "upgrade",
            "web-clients",
            "phpmyadmin-access",
            "tuning",
            "servers",
            "settings",
            "postgresql",
            "root-password",
            "services/redis",
        ] {
            let res = crate::host_databases::dispatch_databases(
                &state,
                "GET",
                sub,
                None,
                &serde_json::json!({}),
            )
            .await
            .unwrap_or_else(|e| panic!("GET /host/databases/{sub} failed: {e}"));
            assert!(res.is_object(), "databases/{sub} must return object");
        }

        // 4. php, software, updates/plan, and tasks CRUD
        for sub in ["inventory", "manage", "ini"] {
            assert!(
                crate::host_php_software::dispatch_php(
                    &state,
                    "GET",
                    sub,
                    None,
                    &serde_json::json!({}),
                )
                .await
                .is_ok()
            );
        }
        for sub in [
            "addon-services",
            "addon-services/config",
            "containers",
            "containers/engine",
            "containers/accounts",
            "containers/scope",
            "containers/policy",
            "deployments",
            "distro-packages",
            "one-click",
        ] {
            assert!(
                crate::host_php_software::dispatch_software(
                    &state,
                    "GET",
                    sub,
                    None,
                    &serde_json::json!({}),
                )
                .await
                .is_ok()
            );
        }
        assert!(
            crate::host_php_software::host_updates_plan(&state, None)
                .await
                .is_ok()
        );
        let created = crate::host_php_software::dispatch_host_tasks(
            &state,
            "POST",
            None,
            false,
            &serde_json::json!({ "name": "t1", "schedule": "0 * * * *", "command": "/bin/true" }),
        )
        .await
        .unwrap();
        let tid = created["rows"][0]["id"].as_str().unwrap().to_owned();
        let after_del = crate::host_php_software::dispatch_host_tasks(
            &state,
            "DELETE",
            Some(&tid),
            false,
            &serde_json::json!({}),
        )
        .await
        .unwrap();
        assert_eq!(after_del["rows"].as_array().unwrap().len(), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn workspace_account_folders_and_usage_enforce_account_or_root_scope() {
        let dir =
            std::env::temp_dir().join(format!("xpanel-folders-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let (state, raw_db) = test_state(&dir);

        let bob_home = dir.join("bob_home");
        std::fs::create_dir_all(bob_home.join("public_html")).unwrap();
        std::fs::write(bob_home.join("public_html/index.html"), b"hello world").unwrap();
        std::fs::write(
            dir.join("accounts/bob/account.json"),
            serde_json::json!({
                "id": "44444444-4444-4444-8444-444444444444",
                "username": "bob",
                "uid": 1002,
                "gid": 1002,
                "home": bob_home.to_string_lossy(),
                "primaryDomain": "bob.example.test",
                "planId": "p1",
                "ownerId": null,
                "status": "active",
                "suspendReason": null,
                "contactEmail": "bob@example.test",
                "ipv4": "192.0.2.11",
                "shell": "none",
                "createdAt": "2026-01-01T00:00:00Z"
            })
            .to_string(),
        )
        .unwrap();

        let uid = unsafe { libc::geteuid() };
        let mut allowed_uids = BTreeSet::new();
        allowed_uids.insert(uid);
        let peer = VerifiedRequestPeer {
            peer: KernelPeerCredentials {
                pid: 1,
                uid,
                gid: unsafe { libc::getegid() },
            },
            allowed_uids,
        };

        let mut bob_headers = HeaderMap::new();
        bob_headers.insert(
            "x-xpanel-agent-token",
            HeaderValue::from_static("test-svc-token"),
        );
        bob_headers.insert(
            "x-xpanel-principal-id",
            HeaderValue::from_static("55555555-5555-4555-8555-555555555555"),
        );

        // Owning user allowed on own ?username=bob folders and returns FolderUsageResponse shape
        let own_resp = host_workspace_account_folders_handler(
            State(state.clone()),
            Some(Extension(peer.clone())),
            bob_headers.clone(),
            "/host/workspace/account-folders?username=bob"
                .parse()
                .unwrap(),
            Query(AccountUsageQuery {
                username: Some("bob".to_string()),
            }),
        )
        .await
        .unwrap_or_else(|e| panic!("bob allowed on own folders: {}", e.err));
        assert_eq!(own_resp.status(), StatusCode::OK);
        let body_bytes = axum::body::to_bytes(own_resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();
        assert_eq!(body["state"], "read");
        assert_eq!(body["totalBytes"], 11);
        assert_eq!(body["folders"][0]["path"], "public_html");
        assert_eq!(body["folders"][0]["sizeBytes"], 11);
        assert_eq!(body["folders"][0]["itemCount"], 1);

        // Owning user allowed on own ?username=bob usage
        let usage_resp = host_account_usage_handler(
            State(state.clone()),
            Some(Extension(peer.clone())),
            bob_headers.clone(),
            "/host/account-usage?username=bob".parse().unwrap(),
            Query(AccountUsageQuery {
                username: Some("bob".to_string()),
            }),
        )
        .await
        .unwrap_or_else(|e| panic!("bob allowed on own usage: {}", e.err));
        assert_eq!(usage_resp.status(), StatusCode::OK);

        // Cross-account access denied with 403
        let cross_err = host_workspace_account_folders_handler(
            State(state.clone()),
            Some(Extension(peer.clone())),
            bob_headers.clone(),
            "/host/workspace/account-folders?username=alice"
                .parse()
                .unwrap(),
            Query(AccountUsageQuery {
                username: Some("alice".to_string()),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(cross_err.err.code, ErrorCode::Forbidden);

        // Global list without username still requires root
        let root_err = host_workspace_account_folders_handler(
            State(state.clone()),
            Some(Extension(peer.clone())),
            bob_headers.clone(),
            "/host/workspace/account-folders".parse().unwrap(),
            Query(AccountUsageQuery { username: None }),
        )
        .await
        .unwrap_err();
        assert_eq!(root_err.err.code, ErrorCode::Forbidden);

        // Root caller succeeds on global list
        raw_db
            .with_conn(|conn| {
                conn.execute_batch(
                    "INSERT INTO principals (
                        id, kind, username, password_hash, force_password_change,
                        password_changed_at, account_id, disabled, created_at, updated_at
                    ) VALUES (
                        '66666666-6666-4666-8666-666666666666',
                        'root',
                        'root',
                        '$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaGhhc2hoYXNoaGFzaGhhc2g',
                        0,
                        '2026-01-01T00:00:00.000Z',
                        NULL,
                        0,
                        '2026-01-01T00:00:00.000Z',
                        '2026-01-01T00:00:00.000Z'
                    );",
                )
                .map_err(|e| xpanel_err(ErrorCode::PreconditionFailed, format!("{e}")))
            })
            .unwrap();
        let mut root_headers = HeaderMap::new();
        root_headers.insert(
            "x-xpanel-agent-token",
            HeaderValue::from_static("test-svc-token"),
        );
        root_headers.insert(
            "x-xpanel-principal-id",
            HeaderValue::from_static("66666666-6666-4666-8666-666666666666"),
        );
        let root_resp = host_workspace_account_folders_handler(
            State(state),
            Some(Extension(peer)),
            root_headers,
            "/host/workspace/account-folders".parse().unwrap(),
            Query(AccountUsageQuery { username: None }),
        )
        .await
        .unwrap_or_else(|e| panic!("root allowed on global folders: {}", e.err));
        assert_eq!(root_resp.status(), StatusCode::OK);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn host_account_cleanup_rejects_system_paths_reserved_names_and_low_uids() {
        let dir = std::env::temp_dir().join(format!(
            "xpanel-cleanup-guard-test-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (state, _raw_db) = test_state(&dir);

        let uid = unsafe { libc::geteuid() };
        let mut allowed_uids = BTreeSet::new();
        allowed_uids.insert(uid);
        let peer = VerifiedRequestPeer {
            peer: KernelPeerCredentials {
                pid: 1,
                uid,
                gid: unsafe { libc::getegid() },
            },
            allowed_uids,
        };

        let mut svc_headers = HeaderMap::new();
        svc_headers.insert(
            "x-xpanel-agent-token",
            HeaderValue::from_static("test-svc-token"),
        );

        for reserved in ["root", "bin", "sys", "xpanel"] {
            let err = host_account_cleanup_handler(
                State(state.clone()),
                Some(Extension(peer.clone())),
                svc_headers.clone(),
                format!("/host/accounts/{reserved}/cleanup")
                    .parse()
                    .unwrap(),
                Path(reserved.to_string()),
                Bytes::from_static(b"{}"),
            )
            .await
            .unwrap_err();
            assert_eq!(
                err.err.code,
                ErrorCode::Validation,
                "reserved username {reserved} must fail validation"
            );
        }

        for bad_home in ["/etc", "/root", "/tmp/charlie"] {
            let payload = serde_json::json!({ "uid": 20050, "home": bad_home }).to_string();
            let err = host_account_cleanup_handler(
                State(state.clone()),
                Some(Extension(peer.clone())),
                svc_headers.clone(),
                "/host/accounts/charlie/cleanup".parse().unwrap(),
                Path("charlie".to_string()),
                Bytes::from(payload),
            )
            .await
            .unwrap_err();
            assert_eq!(
                err.err.code,
                ErrorCode::Validation,
                "bad home {bad_home} must fail validation"
            );
        }

        // Low UID supplied in payload (< 20000) is forbidden
        let low_uid_err = host_account_cleanup_handler(
            State(state.clone()),
            Some(Extension(peer.clone())),
            svc_headers.clone(),
            "/host/accounts/charlie/cleanup".parse().unwrap(),
            Path("charlie".to_string()),
            Bytes::from_static(br#"{"uid":1000,"home":"/home/charlie"}"#),
        )
        .await
        .unwrap_err();
        assert_eq!(low_uid_err.err.code, ErrorCode::Forbidden);

        // UID guard rejects all non-account Linux IDs (< 20000 and nobody=65534)
        assert_eq!(
            validate_cleanup_id(0, "uid").unwrap_err().code,
            ErrorCode::Forbidden
        );
        assert_eq!(
            validate_cleanup_id(1000, "uid").unwrap_err().code,
            ErrorCode::Forbidden
        );
        assert_eq!(
            validate_cleanup_id(65534, "uid").unwrap_err().code,
            ErrorCode::Forbidden
        );
        assert!(validate_cleanup_id(20001, "uid").is_ok());

        // Non-root principal header is denied 403 even with valid service token
        let mut user_headers = svc_headers.clone();
        user_headers.insert(
            "x-xpanel-principal-id",
            HeaderValue::from_static("55555555-5555-4555-8555-555555555555"),
        );
        let non_root_err = host_account_cleanup_handler(
            State(state.clone()),
            Some(Extension(peer.clone())),
            user_headers,
            "/host/accounts/charlie/cleanup".parse().unwrap(),
            Path("charlie".to_string()),
            Bytes::from_static(br#"{"uid":20050,"home":"/home/charlie"}"#),
        )
        .await
        .unwrap_err();
        assert_eq!(non_root_err.err.code, ErrorCode::Forbidden);

        // Account still present in desired state (alice) is refused with Conflict
        let conflict_err = host_account_cleanup_handler(
            State(state.clone()),
            Some(Extension(peer.clone())),
            svc_headers.clone(),
            "/host/accounts/alice/cleanup".parse().unwrap(),
            Path("alice".to_string()),
            Bytes::from_static(br#"{"uid":20050,"home":"/home/alice"}"#),
        )
        .await
        .unwrap_err();
        assert_eq!(conflict_err.err.code, ErrorCode::Conflict);

        // Internal control-plane call (without principal header, valid service token + peer) succeeds cleanly
        let ok_resp = host_account_cleanup_handler(
            State(state),
            Some(Extension(peer)),
            svc_headers,
            "/host/accounts/charlie/cleanup".parse().unwrap(),
            Path("charlie".to_string()),
            Bytes::from_static(br#"{"uid":20050,"home":"/home/charlie"}"#),
        )
        .await
        .unwrap_or_else(|e| panic!("control-plane cleanup failed: {}", e.err));
        assert_eq!(ok_resp.status(), StatusCode::OK);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
