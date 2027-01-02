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
use xpanel_core::protocol::AccountFileRequest;
use xpanel_core::{AccountStatus, ErrorCode, Limit, XpanelError};
use xpanel_os::SupportedOs;
use xpanel_os::web::XP_SSL_DIR;
use xpanel_peer_identity::KernelPeerCredentials;
use xpanel_state::lifecycle_admission::{
    LifecycleAdmissionController, LifecycleAdmissionError, WriterAdmissionGuard,
};

use crate::account_files::{AccountFileRunner, RawFileBody, list_envelope_key, parse_file_request};
use crate::backups::{
    BackupRunController, backup_media_type, create_account_backup, handle_panel_backup_upload,
    list_account_backups, list_panel_backups,
};
use crate::bandwidth::BandwidthMeterService;
use crate::dns_host;
use crate::error::{AgentProblem, json_no_store, json_response, xpanel_err, xpanel_err_detail};
use crate::executor::{HostAction, LinuxHostExecutor};
use crate::firewall_services::{execute_service_manager_action, read_blocks, read_service_manager};
use crate::host_info::{
    HostMetricsService, build_host_info, observe_user_quota, probe_dkim_outcome,
    probe_host_capabilities_measured, read_account_live_resources, read_account_usage,
    read_host_services, read_quota_usage, resolve_home_quota_filesystem, restart_host_service,
};
use crate::host_ops::{
    account_cron_action, account_ssh_keys, delete_panel_backup, host_configuration_health,
    host_security_ssh, panel_backup_path,
};
use crate::lifecycle_client::LifecycleClient;
use crate::mail_ops::{dispatch_mailbox_op, render_mobileconfig_xml, resolve_mailbox_context};
use crate::panel_snapshots::{Scope, create_panel_backup, restore_panel_snapshot};
use crate::peer_auth::{
    AgentCallerIdentity, CallerRole, VerifiedRequestPeer, assert_account_caller,
    assert_root_caller, assert_socket_peer_authorized, authenticate_caller,
    authenticate_service_token,
};
use crate::ports::{
    AccountRecord, AgentDbPort, DatabaseRecord, LiveEvent, LiveEventScope, PlanRecord,
    is_valid_username, now_iso_millis_utc, now_iso_utc,
};
use crate::reconciler::HostReconciler;
use crate::ssl_store;
use crate::state_store::FileDesiredStateStore;
use crate::terminal::{TerminalSessionManager, TerminalTarget};

pub const MAX_AGENT_BODY_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_AGENT_INFLIGHT_REQUESTS: usize = 32;
pub const DEFAULT_ROUTE_TIMEOUT_MS: u64 = 15_000;
pub const RECONCILE_ROUTE_TIMEOUT_MS: u64 = xpanel_core::protocol::APPLY_WAIT_SECS * 1000;
/// A plan of a new user name reads every settings file of the account.
const ACCOUNT_RENAME_PLAN_TIMEOUT_MS: u64 = 280_000;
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
    pub jobs: Arc<crate::host_jobs::HostJobRunner>,
    pub inflight_semaphore: Arc<Semaphore>,
    /// The work that takes minutes: applies and jobs, running or waiting for their turn.
    pub long_work_semaphore: Arc<Semaphore>,
    pub route_timeout_ms: u64,
}

pub struct RouteError {
    pub err: XpanelError,
    pub instance: String,
}

impl RouteError {
    pub(crate) fn from_err(err: XpanelError, uri: &Uri) -> Self {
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
            "/generations/{gen_id}/rollback",
            post(generation_rollback_handler),
        )
        .route(
            "/generations/{gen_id}/resolve-failed",
            post(generation_resolve_failed_handler),
        )
        // Host info, telemetry, health & limits
        .route("/host/drift", get(host_drift_handler))
        .route("/host/info", get(host_info_handler))
        .route("/host/tuning/profile", get(host_tuning_profile_handler))
        .route("/host/server-health", get(host_server_health_handler))
        .route("/host/assistant/review", get(assistant_review))
        .route("/host/assistant/complete", post(assistant_complete))
        .route(
            "/host/identity-provider/request",
            post(identity_provider_request),
        )
        .route("/host/alerting/{*rest}", any(host_alerting_handler))
        .route(
            "/host/notifications/admin-mail",
            post(host_notifications_admin_mail_handler),
        )
        .route(
            "/host/ddns",
            get(host_ddns_records_handler).post(host_ddns_records_handler),
        )
        .route("/host/ddns/check", post(host_ddns_check_handler))
        .route(
            "/host/ddns/{id}",
            put(host_ddns_record_handler).delete(host_ddns_record_handler),
        )
        .route(
            "/host/ddns-settings",
            get(host_ddns_settings_handler).put(host_ddns_settings_handler),
        )
        .route(
            "/host/integrations/test",
            post(host_integrations_test_handler),
        )
        .route(
            "/host/error-reporting/test",
            post(host_error_reporting_test_handler),
        )
        .route(
            "/host/server-events/account",
            post(host_account_event_handler),
        )
        .route("/host/resellers/email", post(host_reseller_email_handler))
        .route(
            "/host/announcements/email",
            post(host_announcements_email_handler),
        )
        .route("/host/server-limits", get(host_server_limits_handler))
        .route(
            "/host/server-observation/{kind}",
            get(host_server_observation_handler),
        )
        .route("/host/addresses", get(host_addresses_handler))
        .route("/host/trusted-proxies", get(host_trusted_proxies_handler))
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
        .route("/host/file-sharing", get(host_file_sharing_handler))
        .route("/host/schedulers", get(host_schedulers_handler))
        .route(
            "/host/watchdog",
            get(host_watchdog_get_handler).put(host_watchdog_put_handler),
        )
        .route(
            "/host/watchdog/{service}",
            put(host_watchdog_service_put_handler),
        )
        .route(
            "/host/php-guardian",
            get(host_guardian_get_handler).put(host_guardian_put_handler),
        )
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
        .route("/host/mailx/state", get(host_mailx_state_handler))
        .route(
            "/host/mail-quality/check",
            post(host_mail_quality_check_handler),
        )
        .route(
            "/host/mail-quality/no-mail",
            post(host_mail_quality_no_mail_handler),
        )
        // Host security, SSH, firewall, configuration & repair
        .route("/host/firewall/status", get(firewall_status_handler))
        .route("/host/firewall/test", post(firewall_test_handler))
        .route("/host/protection/history", get(protection_history_handler))
        .route(
            "/host/firewall/bans",
            get(firewall_bans_handler).post(firewall_block_handler),
        )
        .route("/host/firewall/bans/unban", post(firewall_unban_handler))
        .route("/host/service-manager", get(service_manager_handler))
        .route(
            "/host/service-manager/action",
            post(service_manager_action_body_handler),
        )
        .route("/host/security/ssh", get(host_security_ssh_handler))
        .route(
            "/host/security/ssh/counters",
            get(host_security_ssh_counters_handler),
        )
        .route(
            "/host/security/ssh/keys",
            get(host_security_ssh_keys_handler)
                .post(host_security_ssh_keys_handler)
                .delete(host_security_ssh_keys_handler),
        )
        .route(
            "/host/identity/root-password",
            post(host_root_password_handler),
        )
        .route(
            "/host/domain-forwards/certificate",
            post(host_domain_forward_certificate_handler),
        )
        .route(
            "/host/security/ssh/{action}",
            post(host_security_ssh_action_handler),
        )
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
        .route("/host/php-installed", get(host_php_installed_handler))
        .route("/host/php-settings", get(host_php_settings_handler))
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
        .route("/host/accounts/health", post(host_accounts_health_handler))
        .route(
            "/host/accounts/repair/preview",
            post(host_accounts_repair_preview_handler),
        )
        .route(
            "/host/accounts/repair/run",
            post(host_accounts_repair_run_handler),
        )
        .route(
            "/host/accounts/{username}/task-times",
            get(host_account_task_times_handler).post(host_account_task_times_save_handler),
        )
        .route(
            "/host/accounts/{username}/rearrange",
            get(host_account_rearrange_handler)
                .post(host_account_rearrange_handler)
                .delete(host_account_rearrange_handler),
        )
        .route(
            "/host/accounts/{username}/rename",
            get(host_account_rename_handler)
                .post(host_account_rename_handler)
                .delete(host_account_rename_handler),
        )
        .route(
            "/host/accounts/{username}/rename/plan",
            post(host_account_rename_plan_handler),
        )
        .route(
            "/host/accounts/cleanup",
            post(host_accounts_cleanup_handler),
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
        .route("/host/applications", get(host_applications_handler))
        .route(
            "/host/applications/check",
            post(host_applications_check_handler),
        )
        .route(
            "/host/applications/import",
            post(host_applications_import_handler),
        )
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
        .route("/host/mail/queue/held", post(host_mail_queue_held_handler))
        .route(
            "/host/mail/queue/drain",
            post(host_mail_queue_drain_handler),
        )
        .route("/host/mail/log", get(host_mail_log_handler))
        .route("/host/mail/server/{page}", get(host_mail_server_handler))
        .route("/host/mail/log/report", get(host_mail_log_report_handler))
        .route("/host/mail/maintenance", get(host_mail_maintenance_handler))
        .route(
            "/host/mail/maintenance/jobs",
            get(host_mail_maintenance_jobs_handler).post(host_mail_maintenance_job_start_handler),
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
            "/host/mail/quarantine/{action}",
            post(host_mail_quarantine_handler),
        )
        .route(
            "/host/mailx/accounts/{username}/state",
            get(host_mailx_account_state_handler),
        )
        .route(
            "/host/mailx/accounts/{username}/retention",
            post(host_mailx_account_retention_handler),
        )
        .route(
            "/host/mailx/accounts/{username}/learn",
            post(host_mailx_account_learn_handler),
        )
        .route(
            "/host/mailx/accounts/{username}/quality-check",
            post(host_mailx_account_quality_check_handler),
        )
        .route(
            "/host/mailx/accounts/{username}/mail-domains/{op}",
            post(host_mailx_account_mail_domains_handler),
        )
        .route(
            "/host/mail/log/account/{username}",
            get(host_mail_log_account_handler),
        )
        .route(
            "/host/mailx/accounts/{username}/boxtrapper",
            post(host_mailx_boxtrapper_handler),
        )
        .route(
            "/host/mailx/accounts/{username}/list-moderation",
            post(host_mailx_list_moderation_handler),
        )
        // Host operational tools, DB profiles, updates & upgrades
        .route(
            "/host/db-profiles",
            get(host_db_profiles_list_handler).post(host_db_profiles_create_handler),
        )
        .route(
            "/host/db-profiles/{name}",
            put(host_db_profile_put_handler).delete(host_db_profile_delete_handler),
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
        .route(
            "/host/backups/credentials",
            get(host_backup_credentials_handler)
                .post(host_backup_credentials_handler)
                .delete(host_backup_credentials_handler),
        )
        .route(
            "/host/backups/destinations/{id}/test",
            post(host_backup_destination_test_handler),
        )
        .route(
            "/host/backups/destinations/{id}/retention",
            get(host_backup_destination_retention_handler)
                .post(host_backup_destination_retention_handler),
        )
        .route(
            "/host/backups/destinations/{id}/recover",
            post(host_backup_destination_recover_handler),
        )
        .route(
            "/host/backups/destinations/{id}/space",
            get(host_backup_destination_space_handler),
        )
        .route("/host/composer", get(host_composer_handler))
        .route(
            "/host/composer/jobs/{action}",
            post(host_composer_job_handler),
        )
        .route("/host/dns-tools/{tool}", get(host_dns_tools_handler))
        .route("/host/dns/dnssec/{zone}", post(host_dnssec_handler))
        .route(
            "/host/dns/provider-records/{zone}",
            get(host_provider_records_handler),
        )
        .route("/host/dns-ops/lookup", get(host_dns_lookup_handler))
        .route(
            "/host/dns-ops/cleanup",
            get(host_dns_cleanup_handler).post(host_dns_cleanup_handler),
        )
        .route(
            "/host/server/resolvers/apply",
            post(host_resolvers_apply_handler),
        )
        .route("/host/ftp/log", get(host_ftp_log_handler))
        .route("/host/ftp/log/raw", get(host_ftp_log_raw_handler))
        .route("/host/logs/{*rest}", get(host_logs_handler))
        .route("/host/panel-access", get(host_panel_access_handler))
        .route(
            "/host/panel-access/{action}",
            post(host_panel_access_action_handler),
        )
        .route("/host/software-center", get(host_software_center_handler))
        .route("/host/web-stack", get(host_web_stack_handler))
        .route(
            "/host/web-stack/{action}",
            post(host_web_stack_action_handler),
        )
        .route(
            "/host/software-center/{*rest}",
            get(host_software_center_sub_handler).post(host_software_center_sub_handler),
        )
        .route("/host/support", get(host_support_handler))
        .route("/host/support/bundle", get(host_support_bundle_handler))
        .route(
            "/host/updates/{action}",
            get(host_updates_handler).post(host_updates_handler),
        )
        .route(
            "/host/web-stats/process",
            post(host_web_stats_process_handler),
        )
        .route("/host/web-stats/status", get(host_web_stats_status_handler))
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
        .route("/host/backups/runs/{id}", get(backup_run_handler))
        .route("/host/backups/archives", get(backup_archives_handler))
        .route("/host/backups/verify", post(verify_backup_handler))
        .route(
            "/host/backups/local",
            get(local_backup_handler).post(local_backup_handler),
        )
        .route(
            "/host/backups/removed",
            get(removed_backups_handler).post(give_back_backups_handler),
        )
        .route("/host/ops/health", get(ops_health_handler))
        .route("/host/ops/https", get(ops_https_handler))
        .route("/host/ops/logs", get(ops_logs_handler))
        .route("/host/ops/{kind}", post(maintenance_handler))
        .route("/host/upgrade", get(upgrade_observe_handler))
        .route("/host/upgrade/status", get(upgrade_status_handler))
        .route("/host/upgrade/preflight", post(upgrade_preflight_handler))
        .route("/host/upgrade/start", post(upgrade_start_handler))
        .route("/host/upgrade/check", post(upgrade_check_handler))
        .route("/host/upgrade/fetch", post(upgrade_fetch_handler))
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
        .route(
            "/accounts/{username}/jobs/{id}/log",
            get(account_job_log_handler),
        )
        .route(
            "/accounts/{username}/jobs/{id}/cancel",
            post(account_job_cancel_handler),
        )
        .route("/accounts/{username}/files", post(account_files_handler))
        .route(
            "/accounts/{username}/shared-file",
            post(account_shared_file_handler),
        )
        .route("/files/share/{token}", get(share_download_handler))
        .route(
            "/accounts/{username}/directory-privacy",
            post(account_directory_privacy_handler),
        )
        .route(
            "/accounts/{username}/htaccess/{domain_id}",
            post(account_htaccess_handler),
        )
        .route(
            "/accounts/{username}/leech-protection",
            post(account_leech_protection_handler),
        )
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
            "/accounts/{username}/optimize",
            get(account_optimize_handler),
        )
        .route(
            "/accounts/{username}/domains/{domain_id}/quota",
            get(account_site_quota_handler),
        )
        .route(
            "/accounts/{username}/site-health",
            get(account_site_health_handler),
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
            "/accounts/{username}/databases/drop",
            post(account_databases_drop_handler),
        )
        .route(
            "/accounts/{username}/database-engines/phpmyadmin",
            get(account_phpmyadmin_handler),
        )
        .route(
            "/accounts/{username}/database-engines/phpmyadmin/sign-on",
            post(account_phpmyadmin_handler),
        )
        .route(
            "/accounts/{username}/database-engines/phppgadmin",
            get(account_phppgadmin_handler),
        )
        .route(
            "/accounts/{username}/database-engines/phppgadmin/sign-on",
            post(account_phppgadmin_handler),
        )
        .route(
            "/accounts/{username}/certificates/issue",
            post(account_certificate_issue_handler),
        )
        .route(
            "/accounts/{username}/certificates/install",
            post(account_certificate_install_handler),
        )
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
            "/accounts/{username}/database-snapshots",
            get(account_database_snapshots_handler).post(account_database_snapshots_handler),
        )
        .route(
            "/accounts/{username}/page-cache/purge",
            post(account_page_cache_purge_handler),
        )
        .route(
            "/accounts/{username}/wordpress",
            get(account_wordpress_list_handler),
        )
        .route(
            "/accounts/{username}/wordpress/{domain_id}/{part}",
            post(account_wordpress_handler),
        )
        .route(
            "/accounts/{username}/site-copies",
            post(account_site_copy_handler),
        )
        .route(
            "/accounts/{username}/site-copies/{domain_id}",
            get(account_site_copy_look_handler),
        )
        .route(
            "/accounts/{username}/website-backups",
            get(account_website_backups_handler).post(account_website_backups_handler),
        )
        .route(
            "/accounts/{username}/website-backups/{domain_id}/{id}/download",
            get(account_website_backup_download_handler),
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
            "/accounts/{username}/ftp/anonymous-welcome",
            get(account_ftp_welcome_get_handler).put(account_ftp_welcome_put_handler),
        )
        .route(
            "/accounts/{username}/cloudflare",
            get(account_cloudflare_handler),
        )
        .route(
            "/accounts/{username}/cloudflare/zone",
            get(account_cloudflare_zone_handler),
        )
        .route(
            "/accounts/{username}/cloudflare/purge",
            post(account_cloudflare_purge_handler),
        )
        .route(
            "/accounts/{username}/cloudflare/site-record",
            post(account_cloudflare_site_record_handler),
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
            "/accounts/{username}/slow-queries",
            get(account_slow_queries_handler),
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
            "/accounts/{username}/databases/charset",
            post(account_databases_maintenance_handler),
        )
        .route(
            "/accounts/{username}/postgresql",
            get(account_postgresql_handler),
        )
        .route(
            "/accounts/{username}/postgresql/apply",
            post(account_postgresql_handler),
        )
        .route(
            "/accounts/{username}/postgresql/drop",
            post(account_postgresql_handler),
        )
        .route(
            "/accounts/{username}/databases/rename",
            post(account_databases_maintenance_handler),
        )
        .route(
            "/accounts/{username}/databases/import",
            post(account_databases_import_handler),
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
            "/accounts/{username}/git",
            get(account_git_handler).post(account_git_operate_handler),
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
            "/accounts/{username}/php/slow-log",
            get(account_php_slow_log_handler),
        )
        .route(
            "/accounts/{username}/composer",
            get(account_composer_handler).post(account_composer_handler),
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
            "/accounts/{username}/runtime",
            get(account_runtime_handler).post(account_runtime_handler),
        )
        .route(
            "/accounts/{username}/runtime/log",
            get(account_runtime_log_handler),
        )
        .route(
            "/accounts/{username}/site-publisher/{domain_id}",
            get(account_site_publisher_handler),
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
        .route(
            "/accounts/{username}/web-stats",
            get(account_web_stats_handler),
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
        .route("/nic/update", post(nic_update_handler))
        .route(
            "/mail/unsubscribe",
            get(mail_unsubscribe_handler).post(mail_unsubscribe_handler),
        )
        .route(
            "/host/mail/marketing/prepare",
            post(host_mail_marketing_prepare_handler),
        )
        .route("/transfers/ssh-key", get(transfers_ssh_key_handler))
        .route(
            "/transfers/convert-addon/{op}",
            post(transfers_convert_addon_files_handler),
        )
        .route(
            "/transfers/cpanel-imports/{id}/inspect",
            get(transfers_cpanel_read_handler).post(transfers_cpanel_inspect_handler),
        )
        .route(
            "/transfers/cpanel-imports/{id}/fetch",
            post(transfers_cpanel_fetch_handler),
        )
        .route("/transfers/inbox", get(transfers_inbox_handler))
        .route(
            "/transfers/cpanel-account/{step}",
            post(transfers_cpanel_account_handler),
        )
        .route(
            "/transfers/ssh-host-keys",
            post(transfers_ssh_host_keys_handler),
        )
        .route(
            "/transfers/cpanel-accounts",
            post(transfers_cpanel_accounts_handler),
        )
        .route(
            "/transfers/cpanel-packages",
            post(transfers_cpanel_packages_handler),
        )
        .route(
            "/transfers/cpanel-settings",
            post(transfers_cpanel_settings_handler),
        )
        .route(
            "/transfers/source-call",
            post(transfers_source_call_handler),
        )
        .route("/transfers/site-probe", post(transfers_site_probe_handler))
        .route("/host/nodes/call", post(nodes_call_handler))
        .route("/host/nodes/observe", post(nodes_observe_handler))
        .route("/host/nodes/certificate", get(nodes_certificate_handler))
        .route("/host/dns-cluster", get(dns_cluster_view_handler))
        .route("/host/dns-cluster/{op}", post(dns_cluster_op_handler))
        .route(
            "/transfers/cpanel-imports/{id}/sync",
            post(transfers_cpanel_sync_handler),
        )
        .route(
            "/transfers/cpanel-imports/{id}/restore",
            get(transfers_cpanel_done_handler).post(transfers_cpanel_restore_handler),
        )
        .route("/transfers/tasks", post(transfers_task_start_handler))
        .route(
            "/transfers/tasks/{id}",
            get(transfers_task_get_handler).delete(transfers_task_discard_handler),
        )
        .route(
            "/transfers/packages/{id}/{artifact}",
            get(transfers_package_artifact_handler).delete(transfers_package_archive_handler),
        )
        .merge(crate::host_call::routes());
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
        .route("/internal/host-changes", get(internal_host_changes_handler))
        .route(
            "/terminal/sessions/{id}/stream",
            get(terminal_stream_handler),
        )
        .route(
            "/terminal/sessions/{id}/output",
            get(terminal_stream_handler),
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

pub(crate) async fn acquire_inflight(
    state: &AgentAppState,
    uri: &Uri,
) -> RouteResult<tokio::sync::OwnedSemaphorePermit> {
    take_permit(&state.inflight_semaphore, uri)
}

/// The long calls each account has open, by kind.
static ACCOUNT_CALLS: std::sync::Mutex<std::collections::BTreeMap<(String, &str), usize>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// One place among the long calls of an account, free again when it is dropped.
struct AccountPlace((String, &'static str));

impl AccountPlace {
    fn claim(account: &str, kind: &'static str, most: usize) -> Option<Self> {
        let mut calls = ACCOUNT_CALLS.lock().expect("account calls");
        let place = (account.to_owned(), kind);
        let held = calls.entry(place.clone()).or_default();
        if *held >= most {
            return None;
        }
        *held += 1;
        Some(Self(place))
    }
}

impl Drop for AccountPlace {
    fn drop(&mut self) {
        let mut calls = ACCOUNT_CALLS.lock().expect("account calls");
        match calls.get_mut(&self.0) {
            Some(held) if *held > 1 => *held -= 1,
            _ => {
                calls.remove(&self.0);
            }
        }
    }
}

/// Calls into the WordPress sites of one account. Each runs the sites' own code, which can hang.
const WORDPRESS_CALLS: (&str, usize) = ("wordpress", 3);

/// Exchanges the permit of a request for a place among the at most `most` calls of this kind the
/// account may have open, so that one account never takes what the others wait for.
fn account_work(
    state: &AgentAppState,
    request: tokio::sync::OwnedSemaphorePermit,
    acc: &AccountRecord,
    (kind, most): (&'static str, usize),
    uri: &Uri,
) -> RouteResult<(AccountPlace, tokio::sync::OwnedSemaphorePermit)> {
    let place = AccountPlace::claim(&acc.account.id, kind, most)
        .ok_or_else(|| RouteError::from_err(crate::error::account_busy(), uri))?;
    Ok((place, long_work_permit(state, request, uri)?))
}

/// Exchanges the permit of a request for one of the work that takes minutes, so however much of it
/// waits for its turn, the panel still answers reads.
pub(crate) fn long_work_permit(
    state: &AgentAppState,
    request: tokio::sync::OwnedSemaphorePermit,
    uri: &Uri,
) -> RouteResult<tokio::sync::OwnedSemaphorePermit> {
    drop(request);
    take_permit(&state.long_work_semaphore, uri)
}

fn take_permit(
    permits: &Arc<Semaphore>,
    uri: &Uri,
) -> RouteResult<tokio::sync::OwnedSemaphorePermit> {
    permits.clone().try_acquire_owned().map_err(|_| {
        RouteError::from_err(
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                "Agent is saturated; retry shortly",
            ),
            uri,
        )
    })
}

/// Starts `spec` as a job of this agent and answers `202 {"job": …}`. The job counts as long work
/// until it ends; the request's own permit is free again.
async fn start_job<F>(
    state: &AgentAppState,
    permit: tokio::sync::OwnedSemaphorePermit,
    spec: crate::job_progress::JobSpec,
    uri: &Uri,
    work: F,
) -> RouteResult<Response>
where
    F: std::future::Future<Output = xpanel_core::Result<serde_json::Value>> + Send + 'static,
{
    let permit = long_work_permit(state, permit, uri)?;
    let restored = spec
        .account_id
        .clone()
        .filter(|_| ["restore.home", "restore.files", "restore.databases"].contains(&spec.kind));
    let store = state.store.clone();
    let job = state
        .backups
        .tracked()
        .start(spec, async move {
            let _permit = permit;
            let result = work.await;
            if let Some(account_id) = restored {
                crate::page_cache::drop_all(&store, &account_id).await;
            }
            result
        })
        .await
        .map_err(|e| RouteError::from_err(e, uri))?;
    Ok(json_response(
        StatusCode::ACCEPTED,
        &serde_json::json!({ "job": job }),
    ))
}

/// Who a job of an account route runs for: the signed-in caller, or the account itself when a
/// mailbox-scoped service call carries no principal.
async fn job_actor(state: &AgentAppState, headers: &HeaderMap, acc: &AccountRecord) -> String {
    if headers.contains_key("x-xpanel-principal-id")
        && let Ok(caller) =
            authenticate_caller(headers, state.db.as_ref(), state.store.as_ref()).await
    {
        return caller.actor;
    }
    format!("account:{}", acc.account.username)
}

/// An account job's spec. `cancellable` marks work that stops at its next safe point when asked
/// (an archive between its steps, a database restore between databases, a home restore before
/// its files are extracted); the rest runs to its end.
pub(crate) fn account_job(
    kind: &'static str,
    acc: &AccountRecord,
    actor: &str,
    summary: &str,
    steps: &'static [&'static str],
    cancellable: bool,
) -> crate::job_progress::JobSpec {
    crate::job_progress::JobSpec {
        kind,
        account_id: Some(acc.account.id.clone()),
        actor: actor.to_owned(),
        summary: format!("{summary} {}", acc.account.username),
        steps,
        cancellable,
    }
}

/// Waits up to `timeout_ms` for a route. The work runs in its own task, so a timeout ends only
/// the wait: a host change it started (a reconcile mid-activate) still runs to its end.
pub(crate) async fn with_route_timeout<F>(
    timeout_ms: u64,
    instance: String,
    fut: F,
) -> RouteResult<Response>
where
    F: std::future::Future<Output = RouteResult<Response>> + Send + 'static,
{
    let mut task = tokio::spawn(fut);
    match timeout(Duration::from_millis(timeout_ms), &mut task).await {
        Ok(Ok(res)) => res,
        Ok(Err(join)) => Err(RouteError {
            err: xpanel_err(
                ErrorCode::ServiceUnavailable,
                format!("agent route task failed: {join}"),
            ),
            instance,
        }),
        Err(_) => Err(RouteError {
            err: xpanel_err_detail(
                ErrorCode::ServiceUnavailable,
                "the host is still working on this request; its outcome is not known yet",
                &[
                    ("stateChanged", serde_json::json!(null)),
                    ("verificationRequired", serde_json::json!(true)),
                ],
            ),
            instance,
        }),
    }
}

pub(crate) async fn verify_service(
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

pub(crate) async fn require_caller(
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

pub(crate) async fn require_root(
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

/// Root, or the API itself: a call that names no caller carries the API's own authority.
pub(crate) async fn require_root_or_api(
    state: &AgentAppState,
    peer: Option<&VerifiedRequestPeer>,
    headers: &HeaderMap,
    uri: &Uri,
) -> RouteResult<Option<AgentCallerIdentity>> {
    if headers.contains_key("x-xpanel-principal-id") {
        return Ok(Some(require_root(state, peer, headers, uri).await?));
    }
    verify_service(state, peer, headers, uri).await?;
    Ok(None)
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

pub(crate) async fn acquire_writer_admission(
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

pub(crate) fn parse_json_value(body: &[u8], uri: &Uri) -> RouteResult<serde_json::Value> {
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
        .live()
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
        &state.os,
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
    Ok(event_stream(state.reconciler.subscribe()))
}

async fn internal_host_changes_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _ = verify_service(&state, peer.as_deref(), &headers, &uri).await?;
    Ok(event_stream(state.reconciler.host_changes.subscribe()))
}

/// Every event `rx` receives as one JSON line, with a keepalive each 20 seconds of silence.
fn event_stream(rx: tokio::sync::broadcast::Receiver<LiveEvent>) -> Response {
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
    resp
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReconcileBody {
    #[serde(default)]
    restore: Option<crate::ports::AccountRestore>,
    #[serde(default)]
    force: bool,
    #[serde(default)]
    account_id: Option<String>,
    #[serde(default)]
    reseller_id: Option<String>,
    #[serde(default)]
    scope: Option<LiveEventScope>,
    /// Accounts saved together, whose one apply this is.
    #[serde(default)]
    account_ids: Vec<String>,
}

async fn reconcile_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed: ReconcileBody = parse_optional_json_body(&body, &uri)?;
    let scope = parsed.scope.unwrap_or(LiveEventScope {
        account_id: parsed.account_id,
        reseller_id: parsed.reseller_id,
    });
    let scope_account = scope.account_id.clone();
    let permit = long_work_permit(&state, permit, &uri)?;
    with_route_timeout(
        state.route_timeout_ms.max(RECONCILE_ROUTE_TIMEOUT_MS),
        uri.path().to_string(),
        async move {
            let _permit = permit;
            let outcome = state
                .reconciler
                .reconcile_async(parsed.force, &caller.actor, scope)
                .await
                .map_err(|e| RouteError::from_err(e, &uri))?;
            finish_apply(&state, &uri, &outcome, scope_account.as_deref(), None).await
        },
    )
    .await
}

/// Applies the desired state after a state change the API has already authorized. Any
/// authenticated principal may ask, because it only converges the host to the stored state:
/// it is never forced and takes no input beyond the live-event scope.
async fn state_apply_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let caller = require_caller(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed: ReconcileBody = parse_optional_json_body(&body, &uri)?;
    if parsed.restore.is_some() {
        assert_root_caller(&caller, state.db.as_ref(), uri.path())
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        if parsed.scope.is_some()
            || parsed.account_id.is_some()
            || parsed.reseller_id.is_some()
            || !parsed.account_ids.is_empty()
        {
            return Err(RouteError::from_err(
                xpanel_err(ErrorCode::Validation, "restore cannot override apply scope"),
                &uri,
            ));
        }
    }
    let scope = parsed.scope.unwrap_or(LiveEventScope {
        account_id: parsed.account_id,
        reseller_id: parsed.reseller_id,
    });
    let scope_account = scope.account_id.clone();
    let permit = long_work_permit(&state, permit, &uri)?;
    with_route_timeout(
        state.route_timeout_ms.max(RECONCILE_ROUTE_TIMEOUT_MS),
        uri.path().to_string(),
        async move {
            let _permit = permit;
            let outcome = state
                .reconciler
                .apply_with_restore(
                    false,
                    &caller.actor,
                    scope,
                    parsed.restore.as_ref(),
                    &parsed.account_ids,
                )
                .await
                .map_err(|e| RouteError::from_err(e, &uri))?;
            finish_apply(
                &state,
                &uri,
                &outcome,
                scope_account.as_deref(),
                parsed.restore.as_ref(),
            )
            .await
        },
    )
    .await
}

/// What an applied state changes outside its generation, then the answer to the request.
async fn finish_apply(
    state: &AgentAppState,
    uri: &Uri,
    outcome: &crate::reconciler::ReconcileOutcome,
    account_id: Option<&str>,
    restore: Option<&crate::ports::AccountRestore>,
) -> RouteResult<Response> {
    revoke_inactive_terminals(state).await;
    // PostgreSQL lives outside the reconciled snapshot; a suspension must reach it too.
    let store = crate::autossl::open_store(state);
    crate::postgres::apply_all(&state.executor, &store, account_id, restore)
        .await
        .map_err(|e| RouteError::from_err(e, uri))?;
    Ok(json_response(StatusCode::OK, outcome))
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
            .settled_drift()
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

async fn host_tuning_profile_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let profile = crate::host_tuning::profile(&state)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &profile))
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
        let report = crate::server_health::evaluate(&state).await;
        Ok(json_no_store(StatusCode::OK, &report))
    })
    .await
}

async fn assistant_review(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    require_root(&state, peer.as_deref(), &headers, &uri).await?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let report = crate::assistant_review::collect(&state).await;
        Ok(json_no_store(StatusCode::OK, &report))
    })
    .await
}

async fn assistant_complete(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let request = parse_json_value(&body, &uri)?;
    with_route_timeout(250_000, uri.path().to_string(), async move {
        let reply = crate::assistant::complete(&request)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_no_store(StatusCode::OK, &reply))
    })
    .await
}

async fn identity_provider_request(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    // Nobody is signed in yet, so the panel asks for itself rather than for a user.
    verify_service(&state, peer.as_deref(), &headers, &uri).await?;
    let request = parse_json_value(&body, &uri)?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let reply = crate::identity_provider::request(&request)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_no_store(StatusCode::OK, &reply))
    })
    .await
}

async fn ops_logs_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    require_root(&state, peer.as_deref(), &headers, &uri).await?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let report = crate::assistant_review::journal_snapshot().await;
        Ok(json_no_store(StatusCode::OK, &report))
    })
    .await
}

async fn ops_health_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    require_root(&state, peer.as_deref(), &headers, &uri).await?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let report = crate::ops_health::observe(&state.executor).await;
        Ok(json_no_store(StatusCode::OK, &report))
    })
    .await
}

async fn ops_https_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let report = crate::ops_https::observe()
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &report))
}

/// The alerting routes: every caller acts on its own scope, root alone on the rules and on an
/// evaluation now. The owner comes from the caller, never from the body.
async fn host_alerting_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    method: Method,
    uri: Uri,
    Path(rest): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    use crate::alerts::service;
    let _permit = acquire_inflight(&state, &uri).await?;
    let caller = require_caller(&state, peer.as_deref(), &headers, &uri).await?;
    let root_only = matches!(
        (&method, rest.as_str()),
        (&Method::PUT, "rules") | (&Method::POST, "evaluate")
    );
    if root_only {
        assert_root_caller(&caller, state.db.as_ref(), uri.path())
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
    }
    let body = if method == Method::GET || method == Method::DELETE {
        serde_json::Value::Null
    } else {
        parse_json_value(&body, &uri)?
    };
    // A test or an evaluation waits for providers: up to `SENDS_PER_PASS` sends, a few at a time.
    let sends = matches!(
        (&method, rest.split('/').collect::<Vec<_>>().as_slice()),
        (&Method::POST, ["evaluate"]) | (&Method::POST, ["channels", _, "test"])
    );
    let wait = if sends {
        state.route_timeout_ms.max(RECONCILE_ROUTE_TIMEOUT_MS)
    } else {
        state.route_timeout_ms
    };
    let instance = uri.path().to_string();
    with_route_timeout(wait, instance, async move {
        let st = state.as_ref();
        let parts: Vec<&str> = rest.split('/').collect();
        let out = match (&method, parts.as_slice()) {
            (&Method::GET, ["alerts"]) => service::list_alerts(st, &caller).await,
            (&Method::POST, ["alerts", id, action]) => {
                service::act_on(st, &caller, id, action).await
            }
            (&Method::GET, ["rules"]) => service::rules_view(st, &caller),
            (&Method::PUT, ["rules"]) => service::put_rules(st, &caller, &body).await,
            (&Method::GET, ["policy"]) => service::policy_view(st, &caller),
            (&Method::PUT, ["policy"]) => service::put_policy(st, &caller, &body).await,
            (&Method::GET, ["channels"]) => service::channels_view(st, &caller),
            (&Method::POST, ["channels"]) => service::create_channel(st, &caller, &body).await,
            (&Method::PUT, ["channels", id]) => {
                service::update_channel(st, &caller, id, &body).await
            }
            (&Method::DELETE, ["channels", id]) => service::delete_channel(st, &caller, id).await,
            (&Method::POST, ["channels", id, "test"]) => {
                service::test_channel(st, &caller, id).await
            }
            (&Method::POST, ["channels", id, "signing-key"]) => {
                service::rotate_signing_key(st, &caller, id).await
            }
            (&Method::GET, ["push-key"]) => service::push_key_view(st, &caller).await,
            (&Method::POST, ["channels", id, "browsers"]) => {
                service::add_browser(st, &caller, id, &body).await
            }
            (&Method::DELETE, ["browsers", id]) => service::remove_browser(st, &caller, id).await,
            (&Method::GET, ["deliveries"]) => service::deliveries_view(st, &caller),
            (&Method::POST, ["evaluate"]) => service::evaluate(st).await,
            _ => Err(xpanel_err(ErrorCode::NotFound, "unknown alerting route")),
        };
        out.map(|v| json_no_store(StatusCode::OK, &v))
            .map_err(|e| RouteError::from_err(e, &uri))
    })
    .await
}

/// A notification template test: the rendered text goes to the administrator address only.
async fn host_notifications_admin_mail_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let body = parse_json_value(&body, &uri)?;
    let (Some(subject), Some(text)) = (body["subject"].as_str(), body["text"].as_str()) else {
        return Err(RouteError::from_err(
            xpanel_err(ErrorCode::Validation, "subject and text are required"),
            &uri,
        ));
    };
    let sent = crate::alerts::admin_mail(&state, subject, text)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &sent))
}

async fn host_server_limits_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let report = crate::account_limits::report(&state.executor, &state.metrics, &state.store)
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
            let mut out = crate::server_network::observe(state.executor.as_ref()).await;
            let snapshot = state
                .store
                .read_snapshot()
                .map_err(|e| RouteError::from_err(e, &uri))?;
            let saved = snapshot
                .server
                .as_ref()
                .map(|s| s.settings.hostname.as_str());
            out["hostnameComparison"] = serde_json::json!(crate::server_network::compare_hostname(
                out["hostname"]["value"].as_str(),
                saved
            ));
            out["pool"] = serde_json::json!(crate::server_network::compare_pool(
                &out["interfaces"],
                &snapshot.ip_pool
            ));
            Ok(json_no_store(StatusCode::OK, &out))
        }
        "role" => {
            let services = match read_host_services(&state.executor).await {
                Ok(items) => serde_json::json!({ "state": "read", "items": items }),
                Err(_) => serde_json::json!({ "state": "unavailable", "items": [] }),
            };
            Ok(json_response(
                StatusCode::OK,
                &serde_json::json!({ "observedAt": observed, "services": services }),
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
            let timers = match res
                .ok()
                .filter(|r| r.ok)
                .and_then(|r| crate::server_network::parse_timers(&r.stdout))
            {
                Some(items) => serde_json::json!({ "state": "read", "items": items }),
                None => serde_json::json!({ "state": "unavailable", "items": [] }),
            };
            Ok(json_no_store(
                StatusCode::OK,
                &serde_json::json!({
                    "observedAt": observed,
                    "timers": timers,
                    "cronDirectory": crate::server_network::cron_directory(std::path::Path::new("/etc/cron.d")),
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

async fn host_trusted_proxies_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let conf = xpanel_os::profiles::profile_for_supported_os(&state.os)
        .ok()
        .and_then(|p| fs::read_to_string(format!("{}/nginx.conf", p.paths.nginx_root)).ok());
    Ok(json_response(
        StatusCode::OK,
        &crate::trusted_proxies::observe(conf.as_deref()),
    ))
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
        let interfaces = crate::host_info::read_interface_addresses(&state.executor).await;
        let default_ipv4 = crate::host_info::read_default_ipv4(&state.executor).await;
        let addresses: Vec<&str> = interfaces.iter().map(|a| a.address.as_str()).collect();
        Ok(json_response(
            StatusCode::OK,
            &serde_json::json!({
                "addresses": addresses,
                "interfaces": interfaces,
                "defaultIpv4": default_ipv4,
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
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let fail = |e| RouteError::from_err(e, &uri);
    let run = state.executor.as_ref();
    let settings = state.store.get_server_settings().ok().flatten();
    let out = match rest.as_str() {
        "web-status" => {
            crate::web_status::observe(run, settings.as_ref().map(|s| s.engine), state.os.family)
                .await
        }
        "certificates" => {
            let services = read_host_services(run).await.unwrap_or_default();
            let mut view = crate::service_detail::certificates(
                run,
                settings.as_ref().map(|s| s.hostname.as_str()),
                &services,
                crate::compiler::pure_ftpd_tls_pem(state.os.family),
            )
            .await;
            let installed =
                |id: &str| (services.iter()).any(|s| s.id == id && s.state != "not-installed");
            view["mailClosed"] = if installed("postfix") && installed("dovecot") {
                serde_json::json!(crate::mail_certificate::closed(run, &state).await)
            } else {
                serde_json::Value::Null
            };
            view
        }
        "dns" => {
            let saved = state.store.list_dns_zones(None).ok().map(|zones| {
                dns_host::saved_zones(&zones)
                    .into_iter()
                    .map(|z| (z.name, z.serial))
                    .collect()
            });
            crate::service_detail::dns(
                run,
                service_row_by_id(run, "pdns").await,
                saved,
                std::path::Path::new(crate::compiler::ZONE_DIR),
            )
            .await
        }
        "dns/zone-check" => crate::service_detail::dns_zone_check(
            run,
            query.get("zone").map(String::as_str).unwrap_or_default(),
        )
        .await
        .map_err(fail)?,
        "ftp" => {
            let policy: Option<xpanel_os::ServerFtpSettings> = settings
                .as_ref()
                .and_then(|s| s.ftp.clone())
                .and_then(|v| serde_json::from_value(v).ok());
            let ftp_accounts =
                state
                    .store
                    .live()
                    .list_account_records()
                    .ok()
                    .and_then(|accounts| {
                        accounts.iter().try_fold(0usize, |n, acc| {
                            let users = state.store.list_service_users(&acc.account.id).ok()?;
                            Some(n + users.iter().filter(|u| u.services.ftp).count())
                        })
                    });
            crate::service_detail::ftp(
                run,
                service_row_by_id(run, "pure-ftpd").await,
                policy.as_ref(),
                ftp_accounts,
                state.os.family != xpanel_core::OsFamily::Debian,
            )
            .await
        }
        "openlitespeed" => {
            crate::service_detail::openlitespeed(
                run,
                crate::service_detail::openlitespeed_binary_present(),
            )
            .await
        }
        _ if rest.ends_with("/logs") => {
            let service_id = rest.split('/').next().unwrap_or("");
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
            serde_json::json!({
                "service": service_row_by_id(run, service_id).await,
                "lines": lines,
                "observedAt": now_iso_millis_utc(),
            })
        }
        _ => {
            return Err(fail(xpanel_err(
                ErrorCode::NotFound,
                "service route not found",
            )));
        }
    };
    Ok(json_response(StatusCode::OK, &out))
}

async fn service_row_by_id(
    run: &LinuxHostExecutor,
    id: &str,
) -> Option<crate::host_info::HostServiceStatus> {
    read_host_services(run)
        .await
        .ok()
        .and_then(|rows| rows.into_iter().find(|s| s.id == id))
}

/// The service id of a `<id>/restart` path; any other path changes nothing.
fn service_restart_target(rest: &str) -> Option<&str> {
    rest.strip_suffix("/restart")
        .filter(|id| !id.is_empty() && !id.contains('/'))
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
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let payload = parse_json_value(&body, &uri)?;
    if rest == "openlitespeed/action" {
        let out = crate::service_detail::openlitespeed_action(
            state.executor.as_ref(),
            crate::service_detail::openlitespeed_binary_present(),
            &payload,
        )
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
        return Ok(json_response(StatusCode::OK, &out));
    }
    if let Some(id) = service_restart_target(&rest) {
        let id = id.to_string();
        // A hook that may stop the restart runs first and has its own time limit.
        let wait = state.route_timeout_ms.max(RECONCILE_ROUTE_TIMEOUT_MS);
        return with_route_timeout(wait, uri.path().to_string(), async move {
            let fail = |e| RouteError::from_err(e, &uri);
            crate::lifecycle_hooks::before_service_restart(&state, &id, &caller.actor)
                .await
                .map_err(fail)?;
            let service = restart_host_service(&state.executor, &id, &state.os)
                .await
                .map_err(fail)?;
            crate::lifecycle_hooks::service_event(&state, "service.restart", &id, &caller.actor);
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
    // Only `<id>/restart` and the OpenLiteSpeed action change a service.
    Err(RouteError::from_err(
        xpanel_err(ErrorCode::NotFound, "service route not found"),
        &uri,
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
    require_root_or_api(&state, peer.as_deref(), &headers, &uri).await?;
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
        // The limits of the plans take effect now, not with the next change.
        let snapshot = state
            .store
            .live()
            .read_snapshot()
            .map_err(|e| RouteError::from_err(e, &uri))?;
        let gaps = crate::disk_limits::apply(&state.executor, &snapshot).await;
        Ok(json_response(
            StatusCode::OK,
            &serde_json::json!({
                "filesystem": fs_path,
                "quota": report,
                "diskLimitGaps": gaps,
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
    require_root_or_api(&state, peer.as_deref(), &headers, &uri).await?;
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

/// What the kernel exports of the applied File Sharing configuration.
async fn host_file_sharing_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    use xpanel_os::nfs;
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let applied = crate::state_store::read_json_if_exists::<serde_json::Value>(
        &state
            .store
            .root_dir()
            .join("server/file-sharing/applied.json"),
    )
    .map_err(|e| RouteError::from_err(e, &uri))?
    .map(|raw| nfs::parse_share_config(&raw))
    .transpose()
    .map_err(|e| RouteError::from_err(e, &uri))?
    .unwrap_or_default();
    let managed = std::fs::read_to_string(nfs::MANAGED_EXPORTS_PATH).ok();
    // Without exportfs there is no NFS server; a stopped server keeps a stale table, so only
    // running nfsd threads make the table the active exports.
    let installed = std::path::Path::new(nfs::EXPORTFS_BIN).exists();
    let running = std::fs::read_to_string("/proc/fs/nfsd/threads")
        .is_ok_and(|t| t.trim().parse::<u32>().is_ok_and(|n| n > 0));
    let etab = (installed && running)
        .then(|| std::fs::read_to_string(nfs::NFS_ETAB_PATH).ok())
        .flatten();
    let observed = nfs::observe(&applied, managed.as_deref(), etab.as_deref());
    Ok(json_no_store(
        StatusCode::OK,
        &serde_json::json!({ "installed": installed, "observed": observed }),
    ))
}

async fn host_schedulers_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let view = crate::schedulers::schedulers_view(std::path::Path::new(
        crate::schedulers::SCHEDULER_STATUS_PATH,
    ));
    Ok(json_no_store(StatusCode::OK, &view))
}

async fn host_watchdog_get_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let view = crate::host_watch::watchdog_view(
        state.store.root_dir(),
        std::path::Path::new(crate::host_watch::HOST_WATCH_STATE),
        crate::host_watch::now_ms(),
    );
    Ok(json_no_store(StatusCode::OK, &view))
}

async fn host_watchdog_put_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    host_watchdog_put(state, peer, headers, uri, None, body).await
}

async fn host_watchdog_service_put_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(service): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    host_watchdog_put(state, peer, headers, uri, Some(service), body).await
}

async fn host_watchdog_put(
    state: Arc<AgentAppState>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    service: Option<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed: serde_json::Value = parse_json_body(&body, &uri)?;
    let view = crate::host_watch::put_watchdog(&state, &caller.actor, service.as_deref(), &parsed)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &view))
}

async fn host_guardian_get_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let view = crate::host_watch::guardian_view(
        state.store.root_dir(),
        std::path::Path::new(crate::host_watch::HOST_WATCH_STATE),
    );
    Ok(json_no_store(StatusCode::OK, &view))
}

async fn host_guardian_put_handler(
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
    let parsed: serde_json::Value = parse_json_body(&body, &uri)?;
    let view = crate::host_watch::put_guardian(&state, &caller.actor, &parsed)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &view))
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
        let text = crate::metrics_text::read(&state).await;
        Ok(json_no_store(
            StatusCode::OK,
            &serde_json::json!({ "text": text }),
        ))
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
            let usage = read_account_usage(&state.executor, &acc, &state.bandwidth).await;
            Ok(json_response(StatusCode::OK, &usage))
        })
        .await;
    }
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let accounts = state
            .store
            .live()
            .list_account_records()
            .map_err(|e| RouteError::from_err(e, &uri))?;
        let mut rows = Vec::with_capacity(accounts.len());
        for acc in accounts {
            let u = read_account_usage(&state.executor, &acc, &state.bandwidth).await;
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
        .live()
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
    // a public key is published by the domain's owner too (email authentication repair)
    let caller = require_caller(&state, peer.as_deref(), &headers, &uri).await?;
    if caller.role != CallerRole::Root {
        let owner = state
            .store
            .list_domains(None)
            .map_err(|e| RouteError::from_err(e, &uri))?
            .into_iter()
            .find(|d| d.name.eq_ignore_ascii_case(&q.domain))
            .map(|d| state.store.get_account(&d.account_id))
            .transpose()
            .map_err(|e| RouteError::from_err(e, &uri))?
            .flatten()
            .ok_or_else(|| {
                RouteError::from_err(xpanel_err(ErrorCode::NotFound, "domain not found"), &uri)
            })?;
        assert_account_caller(&caller, &owner, state.db.as_ref(), "dkim.public")
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
    }
    let material = crate::opendkim::read_public_material(&state.executor, &q.domain)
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

/// Observed Postfix and Dovecot settings of one mail server page beside the rendered values.
async fn host_mail_server_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    Path(page): Path<String>,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    if crate::mail_server::page_keys(&page).is_none() || uri.query().is_some() {
        return Err(RouteError::from_err(
            xpanel_err(ErrorCode::NotFound, "unknown mail server page"),
            &uri,
        ));
    }
    let os = xpanel_os::profiles::profile_for_supported_os(&state.os)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let snapshot = state
        .store
        .read_snapshot()
        .map_err(|e| RouteError::from_err(e, &uri))?;
    // A generation that does not compile leaves the rendered column unavailable, never half-filled.
    let desired = crate::reconciler::compile_desired_generation_for_root(
        &snapshot,
        &state.os,
        Some(state.store.root_dir()),
        crate::reconciler::resolve_host_bin_dir().as_deref(),
    )
    .ok()
    .and_then(|g| {
        crate::mail_server::desired(&g.files, &os.paths.postfix_dir, &os.paths.dovecot_dir)
    });
    let observation = crate::mail_server::observe(&state.executor).await;
    let body = crate::mail_server::view(&page, &observation, desired.as_ref())
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &body))
}

/// Observed state of the saved server mail policy sections and the spam filter.
async fn host_mailx_state_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let os = xpanel_os::profiles::profile_for_supported_os(&state.os)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let snapshot = state
        .store
        .read_snapshot()
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let body = crate::mail_policy::observe(&state.executor, state.store.root_dir(), &snapshot, &os)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &body))
}

/// DNS checks of hosted domains; the API builds the targets from the saved state.
async fn host_mail_quality_check_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed: serde_json::Value = parse_optional_json_body(&body, &uri)?;
    let targets =
        crate::mail_quality::parse_targets(&parsed).map_err(|e| RouteError::from_err(e, &uri))?;
    with_route_timeout(60_000, uri.path().to_string(), async move {
        let res = crate::mail_quality::run_checks(&state.executor, &targets)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &res))
    })
    .await
}

async fn host_mail_quality_no_mail_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed: serde_json::Value = parse_json_body(&body, &uri)?;
    let domains =
        crate::mail_quality::parse_domains(&parsed).map_err(|e| RouteError::from_err(e, &uri))?;
    with_route_timeout(60_000, uri.path().to_string(), async move {
        let res = crate::mail_quality::domains_without_mail(&state.executor, &domains)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &res))
    })
    .await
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
    let permit = acquire_inflight(&state, &uri).await?;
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
    let envelope = list_envelope_key(&file_req);
    let runner = state.file_runner.clone().ok_or_else(|| {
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
    let disk_quota_mb = account_disk_limit(&state, &acc);
    let job: Option<(_, _, &'static [&'static str], _)> = match &file_req {
        AccountFileRequest::Compress { .. } => Some((
            "files.compress",
            "Create an archive for",
            &["archive"],
            None,
        )),
        AccountFileRequest::Extract { destination, .. } => Some((
            "files.extract",
            "Extract an archive for",
            &["extract"],
            Some(destination.clone()),
        )),
        _ => None,
    };
    let Some((kind, summary, steps, extract_to)) = job else {
        let outcome = runner
            .execute_request(&acc, &home_root, disk_quota_mb, file_req)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        let outcome = match envelope {
            Some(key) => serde_json::json!({ key: outcome }),
            None => outcome,
        };
        return Ok(json_no_store(StatusCode::OK, &outcome));
    };

    // The helper's own checks (names, paths, the destination, the scan against the quota) answer
    // this request; the work after its first progress line runs as the job.
    let (progress_tx, mut progress) = tokio::sync::watch::channel(None);
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
    let feed = crate::account_files::ArchiveFeed {
        progress: progress_tx,
        stop: stop_rx,
    };
    let spec = account_job(kind, &acc, &caller.actor, summary, steps, true);
    let mut run = tokio::spawn(async move {
        runner
            .execute_archive(&acc, &home_root, disk_quota_mb, file_req, feed)
            .await
    });
    let ended = |joined: std::result::Result<xpanel_core::Result<serde_json::Value>, _>| {
        joined.unwrap_or_else(|_| {
            Err(xpanel_err(
                ErrorCode::ServiceUnavailable,
                "the archive run stopped unexpectedly",
            ))
        })
    };
    if progress.changed().await.is_err() {
        let outcome = ended((&mut run).await).map_err(|e| RouteError::from_err(e, &uri))?;
        return Ok(json_no_store(StatusCode::OK, &outcome));
    }
    let first = progress.borrow_and_update().clone();
    let work = async move {
        crate::job_progress::phase(steps[0]);
        if let Some(first) = first {
            crate::account_files::report_progress(&first);
        }
        let mut stop = Some(stop_tx);
        let mut tick = tokio::time::interval(Duration::from_millis(500));
        loop {
            tokio::select! {
                changed = progress.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    if let Some(now) = progress.borrow_and_update().clone() {
                        crate::account_files::report_progress(&now);
                    }
                }
                _ = tick.tick(), if stop.is_some() => {
                    if crate::job_progress::cancel_requested()
                        && let Some(stop) = stop.take()
                    {
                        let _ = stop.send(());
                    }
                }
            }
        }
        match ended(run.await) {
            Ok(outcome) => {
                // A stop asked after the helper's last stop point came too late: it finished.
                crate::job_progress::finished_before_stop();
                Ok(outcome)
            }
            // Stopped as asked: the staging entry is gone and nothing was published.
            Err(e)
                if crate::account_files::is_stopped(&e)
                    && crate::job_progress::cancel_requested() =>
            {
                Ok(match extract_to {
                    Some(destination) => {
                        serde_json::json!({ "destination": destination, "entries": 0, "bytes": 0 })
                    }
                    None => serde_json::Value::Null,
                })
            }
            Err(e) => Err(e),
        }
    };
    start_job(&state, permit, spec, &uri, work).await
}

async fn account_directory_privacy_handler(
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
    assert_account_caller(
        &caller,
        &acc,
        state.db.as_ref(),
        "web_features.directory-privacy",
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    let request: serde_json::Value = parse_json_body(&body, &uri)?;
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
    let domains = state
        .store
        .list_domains(Some(&acc.account.id))
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let engine = state
        .store
        .get_server_settings()
        .map_err(|e| RouteError::from_err(e, &uri))?
        .map(|s| s.engine);
    let ctx = crate::directory_privacy::Context {
        account_id: &acc.account.id,
        username: &acc.account.username,
        home: &acc.account.home,
        status: acc.account.status,
        engine,
        domains: &domains,
    };
    let files = crate::directory_privacy::ConfinedFiles {
        runner,
        executor: &state.executor,
        account: &acc,
        disk_quota_mb: state
            .store
            .get_plan(&acc.account.plan_id)
            .ok()
            .flatten()
            .map(|p| acc.effective_resources(&p).disk_mb)
            .unwrap_or(Limit::Unlimited),
    };
    let view = crate::directory_privacy::run(&ctx, &files, &request)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &view))
}

async fn account_htaccess_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, domain_id)): Path<(String, String)>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let caller = require_caller(&state, peer.as_deref(), &headers, &uri).await?;
    let acc = resolve_account_by_username(&state, &username, &uri)?;
    assert_account_caller(&caller, &acc, state.db.as_ref(), "domains.htaccess")
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let request: serde_json::Value = parse_json_body(&body, &uri)?;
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
    let domains = state
        .store
        .list_domains(Some(&acc.account.id))
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let settings = state
        .store
        .get_server_settings()
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let target = crate::htaccess_editor::derive(
        &acc.account,
        &domains,
        &domain_id,
        settings.as_ref().map(|s| s.engine),
        settings.as_ref().map_or(0, |s| s.backend_port),
        settings
            .as_ref()
            .is_some_and(|s| s.apache_mpm == xpanel_core::ApacheMpm::Itk),
    )
    .map_err(|e| RouteError::from_err(e, &uri))?;
    let profile = xpanel_os::profiles::profile_for_supported_os(&state.os)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let host = crate::htaccess_editor::NativeHost {
        files: crate::directory_privacy::ConfinedFiles {
            runner,
            executor: &state.executor,
            account: &acc,
            disk_quota_mb: state
                .store
                .get_plan(&acc.account.plan_id)
                .ok()
                .flatten()
                .map(|p| acc.effective_resources(&p).disk_mb)
                .unwrap_or(Limit::Unlimited),
        },
        executor: &state.executor,
        apache_ctl: profile.paths.apache_ctl.clone(),
        main_conf: profile.paths.apache_main_conf.clone(),
    };
    let view = crate::htaccess_editor::run(&host, &target, &caller.actor, &request)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &view))
}

/// The signed-in owner of an account whose plan has `feature`, or the administrator of the server.
async fn owner_or_root(
    state: &AgentAppState,
    peer: Option<&VerifiedRequestPeer>,
    headers: &HeaderMap,
    uri: &Uri,
    username: &str,
    feature: &str,
) -> RouteResult<(AgentCallerIdentity, AccountRecord)> {
    let caller = require_caller(state, peer, headers, uri).await?;
    if caller.role == CallerRole::User {
        return owner_with_feature(state, peer, headers, uri, username, feature).await;
    }
    assert_root_caller(&caller, state.db.as_ref(), uri.path())
        .await
        .map_err(|e| RouteError::from_err(e, uri))?;
    Ok((caller, resolve_account_by_username(state, username, uri)?))
}

/// The signed-in owner of an account whose plan has `feature`.
async fn owner_with_feature(
    state: &AgentAppState,
    peer: Option<&VerifiedRequestPeer>,
    headers: &HeaderMap,
    uri: &Uri,
    username: &str,
    feature: &str,
) -> RouteResult<(AgentCallerIdentity, AccountRecord)> {
    let refuse =
        |code: ErrorCode, message: &str| RouteError::from_err(xpanel_err(code, message), uri);
    let caller = require_caller(state, peer, headers, uri).await?;
    let acc = resolve_account_by_username(state, username, uri)?;
    if caller.role != CallerRole::User {
        return Err(refuse(
            ErrorCode::Forbidden,
            "this requires the signed-in account owner",
        ));
    }
    assert_account_caller(&caller, &acc, state.db.as_ref(), feature)
        .await
        .map_err(|e| RouteError::from_err(e, uri))?;
    let unavailable = || {
        refuse(
            ErrorCode::PreconditionFailed,
            "the account plan is unavailable",
        )
    };
    let plan = state
        .store
        .get_plan(&acc.account.plan_id)
        .map_err(|e| RouteError::from_err(e, uri))?
        .ok_or_else(unavailable)?;
    let features = state
        .store
        .get_feature_list(&plan.feature_list_id)
        .map_err(|e| RouteError::from_err(e, uri))?
        .ok_or_else(unavailable)?;
    if (features.disabled.iter()).any(|f| f == feature) {
        return Err(refuse(
            ErrorCode::Forbidden,
            "the account plan does not include this",
        ));
    }
    Ok((caller, acc))
}

async fn account_leech_protection_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    use crate::leech_protection as leech;
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let caller = require_caller(&state, peer.as_deref(), &headers, &uri).await?;
    let acc = resolve_account_by_username(&state, &username, &uri)?;
    assert_account_caller(&caller, &acc, state.db.as_ref(), "account.leech_protection")
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let request: serde_json::Value = parse_json_body(&body, &uri)?;
    let fail = |m: &str| RouteError::from_err(xpanel_err(ErrorCode::Validation, m), &uri);
    let keys = |k: &[&str]| {
        request
            .as_object()
            .is_some_and(|o| o.len() == k.len() && k.iter().all(|x| o.contains_key(*x)))
    };
    let op = request["op"].as_str().unwrap_or_default();
    if op == "check" && keys(&["op", "folder"]) {
        let folder =
            leech::parse_folder(&request["folder"]).map_err(|e| RouteError::from_err(e, &uri))?;
        return Ok(json_no_store(
            StatusCode::OK,
            &serde_json::json!({ "folder": folder }),
        ));
    }
    let engine = state
        .store
        .get_server_settings()
        .map_err(|e| RouteError::from_err(e, &uri))?
        .map(|s| s.engine);
    let reason = if state.file_runner.is_none() {
        Some("monitor")
    } else if engine != Some(xpanel_core::Engine::Apache) {
        Some("engine")
    } else {
        None
    };
    let folders = match op {
        "status" if keys(&["op"]) => {
            let record = leech::saved(state.store.root_dir(), &acc.account.id)
                .map_err(|e| RouteError::from_err(e, &uri))?;
            leech::status(
                &acc.account.id,
                &record.map(|r| r.folders).unwrap_or_default(),
            )
            .await
        }
        "apply" if keys(&["op", "path"]) => {
            let path = request["path"]
                .as_str()
                .and_then(|p| crate::directory_privacy::assert_folder(p).ok())
                .ok_or_else(|| {
                    fail("the folder must be a canonical path inside the account home")
                })?;
            if let Some(r) = reason {
                let mut e = xpanel_err(
                    ErrorCode::PreconditionFailed,
                    "leech protection cannot be applied on this host",
                );
                e.detail.insert("reason".to_owned(), serde_json::json!(r));
                return Err(RouteError::from_err(e, &uri));
            }
            leech::apply_account(&state, &acc, Some(path))
                .await
                .map_err(|e| RouteError::from_err(e, &uri))?
        }
        _ => return Err(fail("unsupported leech protection request")),
    };
    let view = serde_json::json!({
        "context": { "accountId": acc.account.id, "username": acc.account.username },
        "capabilities": { "canSave": reason.is_none(), "reason": reason },
        "folders": folders,
    });
    Ok(json_no_store(StatusCode::OK, &view))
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
        let usage = read_account_usage(&state.executor, &acc, &state.bandwidth).await;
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
    let res = read_account_live_resources(
        &state.executor,
        &state.metrics,
        &acc,
        plan.as_ref(),
        &state.bandwidth,
    )
    .await;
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
    let payload = crate::account_views::build_account_server_info(
        &state.executor,
        &state.store,
        &acc,
        &format!("{:?}", state.os.id),
    )
    .await;
    Ok(json_response(StatusCode::OK, &payload))
}

async fn account_optimize_handler(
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
        "optimize",
    )
    .await?;
    let st = state.clone();
    let payload = run_blocking(&uri, move || crate::edge_compression::view(&st, &acc)).await?;
    Ok(json_no_store(StatusCode::OK, &payload))
}

/// `?fresh=true` runs new checks instead of answering the last ones.
async fn account_site_health_handler(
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
        "site_health",
    )
    .await?;
    let payload = crate::site_health::view(&state, &acc, uri.query() == Some("fresh=true"))
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &payload))
}

async fn account_site_quota_handler(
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
        "site_quota",
    )
    .await?;
    let payload = async {
        let domains = state.store.list_domains(Some(&acc.account.id))?;
        crate::site_quota::view(&state.executor, &domains, &domain_id).await
    }
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &payload))
}

async fn account_traffic_monitor_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
    Query(query): Query<std::collections::HashMap<String, String>>,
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
    let st = state.clone();
    let payload = run_blocking(&uri, move || {
        crate::account_traffic::view(&st, &acc, query.get("domain").map(String::as_str))
    })
    .await?;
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
    let base = ssl_store::store_dir(std::path::Path::new(XP_SSL_DIR), Some(&acc.account.id));
    let out = run_blocking(&uri, move || {
        ssl_store::store_route(&base, "GET", None, None, &serde_json::json!({}))
    })
    .await?;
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
    let kind = parts.next().filter(|s| !s.is_empty()).map(str::to_owned);
    let id = parts.next().filter(|s| !s.is_empty()).map(str::to_owned);
    let base = ssl_store::store_dir(std::path::Path::new(XP_SSL_DIR), Some(&acc.account.id));
    let out = run_blocking(&uri, move || {
        ssl_store::store_route(
            &base,
            method.as_str(),
            kind.as_deref(),
            id.as_deref(),
            &payload,
        )
    })
    .await?;
    Ok(json_no_store(StatusCode::OK, &out))
}

/// Checks pasted or stored certificate material for a domain of the account and writes it
/// under a new certificate id. The API records it and binds the domain through `/state/apply`.
async fn account_certificate_install_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
    Query(query): Query<std::collections::HashMap<String, String>>,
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
        "ssl.install",
    )
    .await?;
    let payload = parse_json_value(&body, &uri)?;
    // Set by the in-place import alone: the API builds the path, a caller gives only the body.
    let carried = query.get("carried").is_some_and(|v| v == "true");
    let store = crate::autossl::open_store(&state);
    let account_id = acc.account.id.clone();
    let out = run_blocking(&uri, move || {
        ssl_store::prepare_domain_certificate(
            &store,
            std::path::Path::new(XP_SSL_DIR),
            &account_id,
            &payload,
            carried,
        )
    })
    .await?;
    Ok(json_no_store(StatusCode::OK, &out))
}

/// Runs a blocking SSL storage or openssl step off the async workers.
async fn run_blocking<T: Send + 'static>(
    uri: &Uri,
    task: impl FnOnce() -> xpanel_core::Result<T> + Send + 'static,
) -> RouteResult<T> {
    tokio::task::spawn_blocking(task)
        .await
        .map_err(|_| {
            RouteError::from_err(
                xpanel_err(ErrorCode::ServiceUnavailable, "the host task stopped"),
                uri,
            )
        })?
        .map_err(|e| RouteError::from_err(e, uri))
}

/// Drops account MariaDB databases and users on the server. The caller removes them from the
/// desired state only after this succeeds, so a failed drop leaves both sides unchanged.
/// phpMyAdmin readiness for the account (GET) and its single sign-on (POST).
async fn account_phpmyadmin_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    method: Method,
    uri: Uri,
    Path(username): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let sign_on = method == Method::POST;
    if sign_on && let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        if sign_on {
            "databases.signon"
        } else {
            "databases.read"
        },
    )
    .await?;
    let payload = parse_json_value(&body, &uri)?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let out = if sign_on {
            crate::phpmyadmin::account_sign_on(&state, &acc, &payload).await
        } else {
            crate::phpmyadmin::account_view(&state, &acc).await
        }
        .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_no_store(StatusCode::OK, &out))
    })
    .await
}

/// phpPgAdmin readiness for the account (GET) and its single sign-on (POST).
async fn account_phppgadmin_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    method: Method,
    uri: Uri,
    Path(username): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let sign_on = method == Method::POST;
    if sign_on && let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        if sign_on {
            "databases.signon"
        } else {
            "databases.read"
        },
    )
    .await?;
    let payload = parse_json_value(&body, &uri)?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let host = crate::phppgadmin::PgLiveHost(&state.executor);
        let family = state.os.family;
        let installed = crate::phppgadmin::installed(family);
        let out = if sign_on {
            crate::phppgadmin::account_sign_on(&host, family, installed, &acc, &payload)
                .await
                .map_err(|e| RouteError::from_err(e, &uri))?
        } else {
            crate::phppgadmin::account_view(&host, family, installed, &acc).await
        };
        Ok(json_no_store(StatusCode::OK, &out))
    })
    .await
}

/// Keeps a dump, a restore and an import of the account's databases away while one is dropped or
/// renamed: a load that went on would make the old name again. Refuses while such work runs.
fn hold_databases(
    acc: &crate::ports::AccountRecord,
    databases: &[String],
) -> xpanel_core::Result<Option<crate::website_backups::Slot>> {
    (!databases.is_empty())
        .then(|| crate::website_backups::hold(&acc.account.username))
        .transpose()
}

async fn account_databases_drop_handler(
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
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "databases.delete",
    )
    .await?;
    let payload = parse_json_value(&body, &uri)?;
    let names = |key: &str| -> Vec<String> {
        payload
            .get(key)
            .and_then(serde_json::Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default()
    };
    let (databases, users) = (names("databases"), names("users"));
    // The saved state says whose a name is; the record is still there when the drop is asked.
    let mariadb = |engine: &str| engine.is_empty() || engine == "mariadb";
    let owned_databases = state
        .store
        .list_databases(&acc.account.id)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let owned_users = state
        .store
        .list_database_users(&acc.account.username)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let mut stmts = Vec::new();
    let invalid = |name: &str| {
        RouteError::from_err(
            xpanel_err(
                ErrorCode::Validation,
                format!("{name} does not belong to account {}", acc.account.username),
            ),
            &uri,
        )
    };
    for db in &databases {
        if !owned_databases
            .iter()
            .any(|d| &d.name == db && mariadb(&d.engine))
        {
            return Err(invalid(db));
        }
        stmts.extend(xpanel_os::db::drop_database(db).map_err(|e| RouteError::from_err(e, &uri))?);
    }
    for user in &users {
        if !owned_users
            .iter()
            .any(|u| &u.name == user && u.account_id == acc.account.id && mariadb(&u.engine))
        {
            return Err(invalid(user));
        }
    }
    if stmts.is_empty() && users.is_empty() {
        return Err(RouteError::from_err(
            xpanel_err(ErrorCode::Validation, "nothing to drop"),
            &uri,
        ));
    }
    let _slot = hold_databases(&acc, &databases).map_err(|e| RouteError::from_err(e, &uri))?;
    let user_refs: Vec<&str> = users.iter().map(String::as_str).collect();
    state
        .executor
        .drop_mariadb_users(&user_refs)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    if !stmts.is_empty() {
        state
            .executor
            .run_mariadb(&stmts.join("\n"))
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        crate::database_snapshots::forget(&state.backup_root, &acc, &owned_databases, &databases);
    }
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "dropped": { "databases": databases, "users": users } }),
    ))
}

/// Account PostgreSQL: `GET` reads the server live, `apply` converges it to the desired state,
/// `drop` removes databases and roles on the server before they leave the desired state.
async fn account_postgresql_handler(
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
        "postgresql",
    )
    .await?;
    let path = uri.path().to_owned();
    let to_err = |e| RouteError::from_err(e, &uri);
    let out = if path.ends_with("/apply") {
        if let Some(fenced) = check_lifecycle_fence(&state) {
            return Ok(fenced);
        }
        let store = crate::autossl::open_store(&state);
        let stored = store
            .get_account_by_id(&acc.account.id)
            .map_err(to_err)?
            .ok_or_else(|| {
                RouteError::from_err(xpanel_err(ErrorCode::NotFound, "account not found"), &uri)
            })?;
        crate::postgres::apply(&state.executor, &store, &stored)
            .await
            .map_err(to_err)?
    } else if path.ends_with("/drop") {
        if let Some(fenced) = check_lifecycle_fence(&state) {
            return Ok(fenced);
        }
        let payload = parse_json_value(&body, &uri)?;
        let list = |k: &str| -> Vec<String> {
            payload
                .get(k)
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str)
                .map(str::to_owned)
                .collect()
        };
        let databases = list("databases");
        let _slot = hold_databases(&acc, &databases).map_err(to_err)?;
        crate::postgres::drop(&state.executor, &acc, &databases, &list("users"))
            .await
            .map_err(to_err)?;
        let owned = state
            .store
            .list_databases(&acc.account.id)
            .map_err(to_err)?;
        crate::database_snapshots::forget(&state.backup_root, &acc, &owned, &databases);
        serde_json::json!({ "dropped": true })
    } else {
        crate::postgres::live(&state.executor, &acc)
            .await
            .map_err(to_err)?
    };
    Ok(json_response(StatusCode::OK, &out))
}

async fn account_certificate_issue_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "ssl.create",
    )
    .await?;
    let payload = parse_json_value(&body, &uri)?;
    let domain = payload
        .get("domain")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| {
            RouteError::from_err(
                xpanel_err(ErrorCode::Validation, "domain is required"),
                &uri,
            )
        })?
        .to_owned();
    let cert_id = payload
        .get("certificateId")
        .and_then(serde_json::Value::as_str);
    let request = crate::autossl::prepare_issue(&state, &acc.account.id, &domain, cert_id)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let actor = job_actor(&state, &headers, &acc).await;
    // The request waits on the CA's validation, so it runs as a job whose result is the row.
    let spec = account_job(
        "ssl.issue",
        &acc,
        &actor,
        "Issue a certificate for a domain of",
        crate::autossl::ISSUE_STEPS,
        false,
    );
    let work = {
        let state = state.clone();
        async move { crate::autossl::issue(&state, request).await }
    };
    let started = start_job(&state, permit, spec, &uri, work).await;
    // A job that never started gives the AutoSSL slot back; a started one does at its end.
    if started.is_err() {
        crate::autossl::finish_run();
    }
    started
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
    #[serde(default)]
    exclude_databases: bool,
}

async fn account_backups_create_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let caller = require_caller(&state, peer.as_deref(), &headers, &uri).await?;
    let acc = resolve_account_by_username(&state, &username, &uri)?;
    assert_account_caller(&caller, &acc, state.db.as_ref(), "backups.create")
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let parsed: AccountBackupCreateBody = parse_optional_json_body(&body, &uri)?;
    let databases = if parsed.exclude_databases {
        Vec::new()
    } else {
        state
            .store
            .list_databases(&acc.account.id)
            .map_err(|e| RouteError::from_err(e, &uri))?
    };
    // The account's saved zones go in like a scheduled run's, so a partial restore can offer them.
    let snapshot = state
        .store
        .read_snapshot()
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let zones = crate::backups::account_zones(&snapshot.domains, &snapshot.zones, &acc.account.id);
    let spec = account_job(
        "backup.account",
        &acc,
        &caller.actor,
        "Back up account",
        &["databases", "archive", "store"],
        true,
    );
    let work = {
        let state = state.clone();
        async move {
            let archive = create_account_backup(
                &state.executor,
                &state.backup_root,
                &acc,
                parsed.exclude_mail,
                &databases,
                &crate::backups::ArchiveContent {
                    zones,
                    ..Default::default()
                },
            )
            .await;
            match archive {
                Ok(archive) => Ok(serde_json::json!({ "backup": archive })),
                // Stopped as asked: the job ends cancelled and keeps no archive.
                Err(e) if crate::backups::is_stopped(&e) => {
                    Ok(serde_json::json!({ "backup": null }))
                }
                Err(e) => Err(e),
            }
        }
    };
    start_job(&state, permit, spec, &uri, work).await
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
    let file = crate::peer_auth::open_nofollow_readonly(&path)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let len = file
        .metadata()
        .ok()
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .ok_or_else(|| {
            RouteError::from_err(
                xpanel_err(ErrorCode::NotFound, "backup archive not found"),
                &uri,
            )
        })?;
    stream_file(file, len, backup_media_type(&backup), &backup)
        .map_err(|e| RouteError::from_err(e, &uri))
}

/// The first `len` bytes of a file as an attachment, streamed in chunks: an archive is never held
/// in memory whole, and a log that still grows ends at the length the reply announced.
pub(crate) fn stream_file(
    file: std::fs::File,
    len: u64,
    media_type: &str,
    name: &str,
) -> xpanel_core::Result<Response> {
    let file = tokio::io::AsyncReadExt::take(tokio::fs::File::from_std(file), len);
    let stream = futures::stream::unfold(file, |mut f| async move {
        let mut buf = vec![0u8; 64 * 1024];
        match tokio::io::AsyncReadExt::read(&mut f, &mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok::<_, std::io::Error>(Bytes::from(buf)), f))
            }
            // The body ends at its first error, so the stream is not polled again.
            Err(e) => Some((Err(e), f)),
        }
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, media_type)
        .header(header::CONTENT_LENGTH, len)
        .header(
            header::CONTENT_DISPOSITION,
            crate::share_links::attachment(name),
        )
        .header(header::CACHE_CONTROL, "no-store")
        .body(axum::body::Body::from_stream(stream))
        .map_err(|_| xpanel_err(ErrorCode::ServiceUnavailable, "invalid download response"))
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
    let preview = crate::backup_restore::home_preview_page(
        &state.executor,
        &state.backup_root,
        &acc,
        &backup,
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "preview": preview }),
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
    let preview =
        crate::backup_restore::home_preview(&state.executor, &state.backup_root, &acc, &backup)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
    let mut csv = String::from("Path,Result,Archive bytes,Current bytes\n");
    let bytes = |bytes: Option<u64>| bytes.map(|b| b.to_string()).unwrap_or_default();
    for row in preview.rows {
        csv.push_str(&format!(
            "\"{}\",{},{},{}\n",
            xpanel_core::file_names::shown(&row.path).replace('"', "\"\""),
            row.state,
            bytes(row.archive_bytes),
            bytes(row.current_bytes),
        ));
    }
    Ok(raw_response(
        StatusCode::OK,
        "text/csv; charset=utf-8",
        csv.into_bytes(),
    ))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AccountBackupRestoreBody {
    expected_revision: String,
}

async fn account_backup_restore_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, backup)): Path<(String, String)>,
    body: Bytes,
) -> RouteResult<Response> {
    let permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let caller = require_caller(&state, peer.as_deref(), &headers, &uri).await?;
    let acc = resolve_account_by_username(&state, &username, &uri)?;
    assert_account_caller(&caller, &acc, state.db.as_ref(), "backups.restore")
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let parsed: AccountBackupRestoreBody = parse_json_body(&body, &uri)?;
    let disk_limit = account_disk_limit(&state, &acc);
    let spec = account_job(
        "restore.home",
        &acc,
        &caller.actor,
        "Restore the home of",
        &["recovery", "files", "verify"],
        true,
    );
    let work = {
        let (state, actor) = (state.clone(), caller.actor.clone());
        async move {
            let restored = crate::backup_restore::restore_home(
                &state.executor,
                &state.backup_root,
                &acc,
                disk_limit,
                &backup,
                &parsed.expected_revision,
            )
            .await;
            // An archive with nothing the home lacks leaves it as it should be too.
            let whole = restored.as_ref().map_or_else(
                |e| {
                    e.detail
                        .get("reason")
                        .is_some_and(|r| r == crate::backup_restore::NOTHING_TO_RESTORE)
                },
                |_| true,
            );
            let store = xpanel_state::StateStore::from_root(state.store.root_dir());
            if whole && store.release_tasks(&acc.account.username)? {
                let scope = Default::default();
                let applied = state.reconciler.reconcile_async(false, &actor, scope).await;
                if let Err(e) = applied {
                    tracing::warn!(error = %e.message, "the scheduled tasks of a restored account start with the next change");
                }
            }
            let outcome = restored?;
            Ok(serde_json::json!({ "backup": outcome }))
        }
    };
    start_job(&state, permit, spec, &uri, work).await
}

async fn account_backup_components_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, action)): Path<(String, String)>,
    body: Bytes,
) -> RouteResult<Response> {
    let permit = acquire_inflight(&state, &uri).await?;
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
    let parsed = parse_json_value(&body, &uri)?;
    let fail = |e| RouteError::from_err(e, &uri);
    let databases = state.store.list_databases(&acc.account.id).map_err(fail)?;
    let users = state
        .store
        .list_service_users(&acc.account.id)
        .map_err(fail)?;
    let zones: Vec<String> = state
        .store
        .list_dns_zones(Some(&acc.account.id))
        .map_err(fail)?
        .into_iter()
        .map(|z| z.name)
        .collect();
    let disk_limit = account_disk_limit(&state, &acc);
    let job = match action.as_str() {
        "parts" => Some((
            "restore.databases",
            "Restore databases of",
            &["recovery", "databases"][..],
            true,
        )),
        // Mail is extracted in one archive run (two for a differential), so it cannot stop part way.
        "restore" => Some(("restore.mail", "Restore mail of", &[][..], false)),
        _ => None,
    };
    let spec = match job {
        Some((kind, summary, steps, cancellable)) => Some(account_job(
            kind,
            &acc,
            &job_actor(&state, &headers, &acc).await,
            summary,
            steps,
            cancellable,
        )),
        None => None,
    };
    let work = {
        let state = state.clone();
        async move {
            let former = crate::account_rename::former_names(&acc.account.id).databases;
            let now = crate::backup_restore::ComponentContext {
                former: &former,
                databases: &databases,
                users: &users,
                zones: &zones,
                disk_limit,
            };
            crate::backup_restore::components(
                &state.executor,
                &state.backup_root,
                &acc,
                &now,
                &action,
                &parsed,
            )
            .await
        }
    };
    match spec {
        Some(spec) => start_job(&state, permit, spec, &uri, work).await,
        None => {
            let out = work.await.map_err(|e| RouteError::from_err(e, &uri))?;
            Ok(json_response(StatusCode::OK, &out))
        }
    }
}

async fn account_backup_files_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, action)): Path<(String, String)>,
    body: Bytes,
) -> RouteResult<Response> {
    let permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "backups.files",
    )
    .await?;
    if action == "list" {
        let archives = list_account_backups(&state.backup_root, &acc)
            .map_err(|e| RouteError::from_err(e, &uri))?;
        // Archives are listed by name and size; nothing re-reads them here.
        let rows: Vec<serde_json::Value> = archives
            .into_iter()
            .rev()
            .map(|a| serde_json::json!({ "file": a.file, "bytes": a.bytes, "kind": a.kind, "base": a.base, "integrity": if a.problem.is_some() { "rejected" } else { "unverified" }, "reason": a.problem }))
            .collect();
        return Ok(json_response(
            StatusCode::OK,
            &serde_json::json!({ "archives": rows }),
        ));
    }
    if action == "restore"
        && let Some(fenced) = check_lifecycle_fence(&state)
    {
        return Ok(fenced);
    }
    let parsed = parse_json_value(&body, &uri)?;
    restore_files(&state, permit, &headers, &uri, acc, action, parsed).await
}

/// Browses or previews an archive's files at once; restores them as a `restore.files` job.
async fn restore_files(
    state: &Arc<AgentAppState>,
    permit: tokio::sync::OwnedSemaphorePermit,
    headers: &HeaderMap,
    uri: &Uri,
    acc: AccountRecord,
    action: String,
    parsed: serde_json::Value,
) -> RouteResult<Response> {
    let disk_limit = account_disk_limit(state, &acc);
    let spec = if action == "restore" {
        Some(account_job(
            "restore.files",
            &acc,
            &job_actor(state, headers, &acc).await,
            "Restore files of",
            &[],
            // One archive run (two for a differential) writes the files; no safe stop within it.
            false,
        ))
    } else {
        None
    };
    let work = {
        let state = state.clone();
        async move {
            crate::backup_restore::files(
                &state.executor,
                &state.backup_root,
                &acc,
                disk_limit,
                &action,
                &parsed,
            )
            .await
        }
    };
    match spec {
        Some(spec) => start_job(state, permit, spec, uri, work).await,
        None => {
            let out = work.await.map_err(|e| RouteError::from_err(e, uri))?;
            Ok(json_response(StatusCode::OK, &out))
        }
    }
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
    // Newest first; archives are listed by name and size, each is read when it is opened.
    let rows: Vec<serde_json::Value> = archives
        .into_iter()
        .rev()
        .map(|a| {
            serde_json::json!({
                "createdAt": crate::backup_restore::archive_created_at(&a.file),
                "file": a.file,
                "bytes": a.bytes,
                "kind": a.kind,
                "base": a.base,
                "integrity": if a.problem.is_some() { "rejected" } else { "unverified" },
                "reason": a.problem,
            })
        })
        .collect();
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "archives": rows }),
    ))
}

/// The account's effective plan disk quota; an account without a readable plan is unlimited
/// here, as in the file manager.
pub(crate) fn account_disk_limit(state: &AgentAppState, acc: &AccountRecord) -> Limit {
    state
        .store
        .get_plan(&acc.account.plan_id)
        .ok()
        .flatten()
        .map(|p| acc.effective_resources(&p).disk_mb)
        .unwrap_or(Limit::Unlimited)
}

async fn account_file_restoration_action_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, action)): Path<(String, String)>,
    body: Bytes,
) -> RouteResult<Response> {
    let permit = acquire_inflight(&state, &uri).await?;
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
    let parsed = parse_json_value(&body, &uri)?;
    restore_files(&state, permit, &headers, &uri, acc, action, parsed).await
}

/// Empties pages of the account's sites out of the page cache.
async fn account_page_cache_purge_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let permit = acquire_inflight(&state, &uri).await?;
    let (peer, feature) = (peer.as_deref(), "nginx-cache-control");
    let (_, acc) = owner_with_feature(&state, peer, &headers, &uri, &username, feature).await?;
    // It mostly waits for its turn, so it holds none of the places of long work meanwhile.
    drop(permit);
    let _place = AccountPlace::claim(&acc.account.id, "page cache", 8)
        .ok_or_else(|| RouteError::from_err(crate::error::account_busy(), &uri))?;
    let done = crate::page_cache::purge(&state, &acc, parse_json_body(&body, &uri)?)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &done))
}

/// The WordPress sites of an account.
async fn account_wordpress_list_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    use crate::wordpress as wp;
    let permit = acquire_inflight(&state, &uri).await?;
    let (peer, feature) = (peer.as_deref(), wp::FEATURE);
    let (_, acc) = owner_with_feature(&state, peer, &headers, &uri, &username, feature).await?;
    let _place = account_work(&state, permit, &acc, WORDPRESS_CALLS, &uri)?;
    let found = wp::list(&state, &acc)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &found))
}

/// One of them: `look`, `person`, `session` or `change`. Every request is a POST, for one of them
/// gives cookies and another takes a password.
async fn account_wordpress_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, domain_id, part)): Path<(String, String, String)>,
    body: Bytes,
) -> RouteResult<Response> {
    use crate::wordpress as wp;
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Look {
        path: String,
        refresh: bool,
    }
    let permit = acquire_inflight(&state, &uri).await?;
    let (peer, feature) = (peer.as_deref(), wp::FEATURE);
    let (caller, acc) =
        owner_with_feature(&state, peer, &headers, &uri, &username, feature).await?;
    let _place = account_work(&state, permit, &acc, WORDPRESS_CALLS, &uri)?;
    let fail = |e| RouteError::from_err(e, &uri);
    let done = match part.as_str() {
        "look" => {
            let Look { path, refresh } = parse_json_body(&body, &uri)?;
            wp::look(&state, acc, &domain_id, &path, refresh).await
        }
        "person" => wp::person(&state, acc, &domain_id, &parse_json_body(&body, &uri)?).await,
        "session" => wp::session(&state, acc, &domain_id, &parse_json_body(&body, &uri)?).await,
        "change" => {
            if let Some(fenced) = check_lifecycle_fence(&state) {
                return Ok(fenced);
            }
            let disk = account_disk_limit(&state, &acc);
            let request: wp::Request = parse_json_body(&body, &uri)?;
            wp::change(state.clone(), acc, caller, disk, &domain_id, request).await
        }
        _ => Err(xpanel_err(ErrorCode::NotFound, "not found")),
    }
    .map_err(fail)?;
    let status = if done.get("job").is_some() {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };
    Ok(json_no_store(status, &done))
}

/// What a copy of one site takes with it.
async fn account_site_copy_look_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, domain_id)): Path<(String, String)>,
) -> RouteResult<Response> {
    let permit = acquire_inflight(&state, &uri).await?;
    let (_, acc) = owner_with_feature(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        crate::site_copy::FEATURE,
    )
    .await?;
    let _place = account_work(&state, permit, &acc, ("site copy", 2), &uri)?;
    let disk = account_disk_limit(&state, &acc);
    let found = crate::site_copy::look(&state, &acc, disk, &domain_id)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &found))
}

/// Starts a copy of one site into another.
async fn account_site_copy_handler(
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
    let (caller, acc) = owner_with_feature(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        crate::site_copy::FEATURE,
    )
    .await?;
    let disk = account_disk_limit(&state, &acc);
    let parsed = parse_json_value(&body, &uri)?;
    let started = crate::site_copy::start(state.clone(), acc, caller, disk, &parsed)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::ACCEPTED, &started))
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
    let disk = account_disk_limit(&state, &acc);
    if method == Method::POST {
        if let Some(fenced) = check_lifecycle_fence(&state) {
            return Ok(fenced);
        }
        let caller = require_caller(&state, peer.as_deref(), &headers, &uri).await?;
        let parsed = parse_json_value(&body, &uri)?;
        let (status, out) =
            crate::website_backups::mutate(state.clone(), acc, caller, disk, &parsed)
                .await
                .map_err(|e| RouteError::from_err(e, &uri))?;
        return Ok(json_response(
            StatusCode::from_u16(status).unwrap_or(StatusCode::OK),
            &out,
        ));
    }
    let query: BTreeMap<String, String> = uri
        .query()
        .map(|q| {
            url::form_urlencoded::parse(q.as_bytes())
                .into_owned()
                .collect()
        })
        .unwrap_or_default();
    if query.keys().any(|k| k != "domainId") {
        return Err(RouteError::from_err(
            xpanel_err(ErrorCode::Validation, "only domainId may be given"),
            &uri,
        ));
    }
    let payload = crate::website_backups::view(
        &state,
        &acc,
        disk,
        query.get("domainId").map(String::as_str),
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &payload))
}

async fn account_database_snapshots_handler(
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
        "database_snapshots",
    )
    .await?;
    let fail = |e| RouteError::from_err(e, &uri);
    if method == Method::POST {
        if let Some(fenced) = check_lifecycle_fence(&state) {
            return Ok(fenced);
        }
        let caller = require_caller(&state, peer.as_deref(), &headers, &uri).await?;
        let parsed = parse_json_value(&body, &uri)?;
        let disk = account_disk_limit(&state, &acc);
        let (status, out) =
            crate::database_snapshots::mutate(state.clone(), acc, caller, disk, &parsed)
                .await
                .map_err(fail)?;
        return Ok(json_response(
            StatusCode::from_u16(status).unwrap_or(StatusCode::OK),
            &out,
        ));
    }
    let id = Query::<BTreeMap<String, String>>::try_from_uri(&uri)
        .ok()
        .filter(|query| query.len() == 1)
        .and_then(|query| query.get("databaseId").cloned())
        .ok_or_else(|| fail(xpanel_err(ErrorCode::Validation, "choose a database")))?;
    let payload = crate::database_snapshots::view(&state, &acc, &id).map_err(fail)?;
    Ok(json_response(StatusCode::OK, &payload))
}

async fn account_databases_import_handler(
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
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "db.import",
    )
    .await?;
    let caller = require_caller(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    let disk = account_disk_limit(&state, &acc);
    let (status, out) =
        crate::database_snapshots::import(state.clone(), acc, caller, disk, &parsed)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(
        StatusCode::from_u16(status).unwrap_or(StatusCode::OK),
        &out,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SharedFileBody {
    path: String,
}

/// The size and the inode of a file an account may share.
async fn account_shared_file_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_by_username_or_root(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "files.share",
    )
    .await?;
    let asked: SharedFileBody = parse_json_body(&body, &uri)?;
    let file = crate::share_links::shared_file(&acc, &asked.path)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &file))
}

/// The file of a share link; its token is the only credential.
async fn share_download_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(token): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = verify_service(&state, peer.as_deref(), &headers, &uri).await?;
    crate::share_links::download(&state.store, &token).map_err(|e| RouteError::from_err(e, &uri))
}

async fn account_website_backup_download_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, domain_id, id)): Path<(String, String, String)>,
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
    let (file, len, name) = crate::website_backups::open_archive(&state, &acc, &domain_id, &id)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    stream_file(file, len, "application/gzip", &name).map_err(|e| RouteError::from_err(e, &uri))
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
    let fork_bomb = crate::fork_bomb::enabled(state.store.root_dir())
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let target = match username_hint.as_deref() {
        Some(uname) => {
            let acc = resolve_account_by_username(&state, uname, &uri)?;
            assert_account_caller(&caller, &acc, state.db.as_ref(), "terminal.open")
                .await
                .map_err(|e| RouteError::from_err(e, &uri))?;
            TerminalTarget::Account {
                account: acc,
                fork_bomb,
            }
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
                TerminalTarget::Account {
                    account: acc,
                    fork_bomb,
                }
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

async fn firewall_status_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let seen = crate::protection::status(&state)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &seen))
    })
    .await
}

async fn firewall_test_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let request: crate::protection::TestRequest = parse_json_body(&body, &uri)?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let answer = crate::protection::test(&state, request)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &answer))
    })
    .await
}

async fn protection_history_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    query: Query<crate::protection_history::Query>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let answer = crate::protection::history(query.0)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &answer))
    })
    .await
}

async fn firewall_bans_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let obs = read_blocks(&state.executor).await;
        Ok(json_response(StatusCode::OK, &obs))
    })
    .await
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UnbanBody {
    addresses: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BlockBody {
    addresses: Vec<String>,
    hours: u32,
}

async fn firewall_block_handler(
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
    let asked: BlockBody = parse_json_body(&body, &uri)?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let outcome =
            crate::host_security_tools::block_addresses(&state, &asked.addresses, asked.hours)
                .await
                .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &outcome))
    })
    .await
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
        let outcome = crate::host_security_tools::lift_bans(&state, &parsed.addresses)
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
    unit: Option<String>,
    action: String,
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
    let target_unit = parsed.unit;
    let expected_rev = parsed.expected_revision.unwrap_or_default();
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let outcome = execute_service_manager_action(
            &state.executor,
            state.db.as_ref(),
            &caller.actor,
            &parsed.action,
            target_unit.as_deref(),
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
    let keys = crate::root_ssh_keys::observe(&crate::root_ssh_keys::RootKeyPaths::for_state_root(
        state.store.root_dir(),
    ));
    let out = host_security_ssh(&state.executor, keys, q.window.as_deref())
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn host_security_ssh_counters_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let out = crate::host_ops::ssh_counters(&state.executor)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn host_security_ssh_keys_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if method != Method::GET
        && let Some(fenced) = check_lifecycle_fence(&state)
    {
        return Ok(fenced);
    }
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let paths = crate::root_ssh_keys::RootKeyPaths::for_state_root(state.store.root_dir());
    let out = match method {
        Method::GET => Ok(crate::root_ssh_keys::observe(&paths)),
        Method::POST => crate::root_ssh_keys::add_key(&paths, &parse_json_value(&body, &uri)?),
        _ => {
            let body = parse_json_value(&body, &uri)?;
            let sessions = crate::root_ssh_keys::detect_session_keys(&state.executor).await;
            crate::root_ssh_keys::remove_key(&paths, &body, sessions.as_ref())
        }
    }
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn host_root_password_handler(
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
    let out = crate::root_identity::set_root_password(&state.executor, &payload)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

/// The certificate of a WHM domain forward: no account owns the name, so root alone asks for it.
async fn host_domain_forward_certificate_handler(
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
    let domain = payload
        .get("domain")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| {
            RouteError::from_err(
                xpanel_err(ErrorCode::Validation, "domain is required"),
                &uri,
            )
        })?
        .to_owned();
    let path = uri.path().to_string();
    // A certificate request waits on the CA's validation, which outlasts the default timeout.
    with_route_timeout(
        state.route_timeout_ms.max(RECONCILE_ROUTE_TIMEOUT_MS),
        path,
        async move {
            let out = crate::autossl::issue_forward(&state, &domain)
                .await
                .map_err(|e| RouteError::from_err(e, &uri))?;
            Ok(json_no_store(StatusCode::OK, &out))
        },
    )
    .await
}

/// `POST /host/security/ssh/{prepare,probe,service}`: the SSH page's checks and daemon control.
async fn host_security_ssh_action_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    Path(action): Path<String>,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let payload = parse_json_value(&body, &uri)?;
    let out = match action.as_str() {
        "prepare" => {
            crate::ssh_host::prepare(&state.executor, state.store.root_dir(), &payload).await
        }
        "probe" => crate::ssh_host::probe_route(&payload).await,
        "service" => crate::ssh_host::service(&state.executor, &state.os, &payload).await,
        _ => Err(xpanel_err(ErrorCode::NotFound, "unknown SSH action")),
    }
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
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
    if method != Method::GET
        && let Some(fenced) = check_lifecycle_fence(&state)
    {
        return Ok(fenced);
    }
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    let query = uri.query().map(str::to_owned);
    // a saved host control applies the generation before it answers
    let budget = if method == Method::GET {
        state.route_timeout_ms
    } else {
        state.route_timeout_ms.max(RECONCILE_ROUTE_TIMEOUT_MS)
    };
    with_route_timeout(budget, uri.path().to_string(), async move {
        let out = crate::host_security_tools::dispatch_security_tools(
            &state,
            &caller.actor,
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
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    let query = uri.query().map(str::to_owned);
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let out = crate::host_databases::dispatch_databases(
            &state,
            &caller.actor,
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

async fn host_php_installed_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    // Every account sees these versions in its selector, and the API reads them with no caller
    // to check the version a site asks for, so the service check is the boundary.
    let _ = verify_service(&state, peer.as_deref(), &headers, &uri).await?;
    let versions =
        crate::host_packages::fpm_versions(&state).map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "versions": versions }),
    ))
}

async fn host_php_settings_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Query(query): Query<BTreeMap<String, String>>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    // The API reads these for every account, as it does the installed versions.
    let _ = verify_service(&state, peer.as_deref(), &headers, &uri).await?;
    let version = query.get("version").map_or("", String::as_str);
    let settings = crate::host_packages::php_settings(&state, version)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "settings": settings }),
    ))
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
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    let query = uri.query().map(str::to_owned);
    // A change asks the package sources first, which may take longer than a page read.
    let wait = if method == Method::GET {
        state.route_timeout_ms
    } else {
        state.route_timeout_ms.max(RECONCILE_ROUTE_TIMEOUT_MS)
    };
    with_route_timeout(wait, uri.path().to_string(), async move {
        let out = crate::host_php_software::dispatch_php(
            &state,
            &caller.actor,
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
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    let query = uri.query().map(str::to_owned);
    // A software change (a container stack, a policy) reconciles, which starts units.
    let wait = if method == Method::GET {
        state.route_timeout_ms
    } else {
        state.route_timeout_ms.max(RECONCILE_ROUTE_TIMEOUT_MS)
    };
    with_route_timeout(wait, uri.path().to_string(), async move {
        let out = crate::host_php_software::dispatch_software(
            &state,
            &caller.actor,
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
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let out =
            crate::host_monitoring::host_monitoring_benchmark_job(&state, &caller.actor, &parsed)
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
    require_root_or_api(&state, peer.as_deref(), &headers, &uri).await?;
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

async fn host_configuration_health_get_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let out = host_configuration_health(&state.executor, &state.store, &state.reconciler)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn host_configuration_health_repair_handler(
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
    let out = crate::host_ops::repair_configuration_target(
        &state.executor,
        &state.store,
        &state.reconciler,
        &payload,
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

/// `GET diagnostics`, `POST preview` and `POST run` of the Repair Center. A preview or run is
/// checked against the revision of fresh diagnostics; a run is a host job whose verification
/// reads the targeted diagnostic again.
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
    let fail = |e| RouteError::from_err(e, &uri);
    let family = state.os.family;
    let drift = state.reconciler.settled_drift().await.ok();
    let report =
        crate::repair_center::diagnostics(state.executor.as_ref(), family, drift.as_ref()).await;
    match (method.as_str(), action.as_str()) {
        ("GET", "diagnostics") => Ok(json_no_store(StatusCode::OK, &report)),
        ("POST", "preview" | "run") => {
            let payload = parse_json_value(&body, &uri)?;
            let repair_id = crate::repair_center::check_request(
                &payload,
                report["revision"].as_str().unwrap_or_default(),
            )
            .map_err(fail)?;
            let preview =
                crate::repair_center::preview(state.executor.as_ref(), family, &repair_id)
                    .await
                    .map_err(fail)?;
            if action == "preview" {
                return Ok(json_response(StatusCode::OK, &preview));
            }
            if let Some(fenced) = check_lifecycle_fence(&state) {
                return Ok(fenced);
            }
            let mut plan = crate::repair_center::plan(&preview, &payload).map_err(fail)?;
            let executor = state.executor.clone();
            plan.verify = Some(Box::new(move || {
                Box::pin(async move {
                    crate::repair_center::verify_after(executor.as_ref(), &repair_id).await
                })
            }));
            let job = state.jobs.submit(plan, &caller.actor).await.map_err(fail)?;
            Ok(json_response(
                StatusCode::ACCEPTED,
                &serde_json::json!({ "job": job, "preview": preview }),
            ))
        }
        _ => Err(fail(xpanel_err(
            ErrorCode::NotFound,
            "repair route not found",
        ))),
    }
}

/// Host checks of up to `MAX_HEALTH_ACCOUNTS` saved accounts named in `{ "accounts": [..] }`.
async fn host_accounts_health_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    let names =
        crate::account_repair::account_names(&parsed, crate::account_health::MAX_HEALTH_ACCOUNTS)
            .map_err(|e| RouteError::from_err(e, &uri))?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let report = crate::account_health::evaluate(&state, &names)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_no_store(StatusCode::OK, &report))
    })
    .await
}

/// The scheduled tasks of a saved account, for the times of their last runs.
fn account_tasks(state: &AgentAppState, username: &str, uri: &Uri) -> RouteResult<Vec<String>> {
    let snap = state
        .store
        .read_snapshot()
        .map_err(|e| RouteError::from_err(e, uri))?;
    let Some(acc) = snap
        .accounts
        .iter()
        .find(|a| a.account.username == username)
    else {
        let e = xpanel_err(ErrorCode::NotFound, "account not found");
        return Err(RouteError::from_err(e, uri));
    };
    let own = snap
        .cron_jobs
        .iter()
        .filter(|job| job.account_id == acc.account.id);
    Ok(own.map(|job| job.id.clone()).collect())
}

async fn host_account_task_times_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let jobs = account_tasks(&state, &username, &uri)?;
    let stamps = std::path::Path::new(crate::host_ops::TIMER_STAMPS);
    let out = crate::host_ops::task_times(stamps, &username, &jobs)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

async fn host_account_task_times_save_handler(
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
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let times = parse_json_value(&body, &uri)?;
    let jobs = account_tasks(&state, &username, &uri)?;
    let stamps = std::path::Path::new(crate::host_ops::TIMER_STAMPS);
    crate::host_ops::set_task_times(stamps, &username, &jobs, &times)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "saved": true }),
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
    let parsed = parse_json_value(&body, &uri)?;
    let targets = repair_targets(&state, &parsed, &uri)?;
    let preview = crate::account_repair::ownership_preview(&state.executor, &targets).await;
    Ok(json_response(StatusCode::OK, &preview))
}

/// The chosen saved accounts (never terminating) as repair targets; identities come from saved
/// state only.
fn repair_targets(
    state: &AgentAppState,
    body: &serde_json::Value,
    uri: &Uri,
) -> RouteResult<Vec<crate::account_repair::RepairTarget>> {
    let names =
        crate::account_repair::account_names(body, crate::account_repair::MAX_REPAIR_ACCOUNTS)
            .map_err(|e| RouteError::from_err(e, uri))?;
    names
        .iter()
        .map(|name| {
            let acc = state
                .store
                .live()
                .get_account_by_username(name)
                .map_err(|e| RouteError::from_err(e, uri))?
                .filter(|a| a.account.status != AccountStatus::Terminating)
                .ok_or_else(|| {
                    RouteError::from_err(xpanel_err(ErrorCode::NotFound, "account not found"), uri)
                })?;
            crate::account_repair::RepairTarget::of(&acc).map_err(|e| RouteError::from_err(e, uri))
        })
        .collect()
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
    let parsed = parse_json_value(&body, &uri)?;
    let targets = repair_targets(&state, &parsed, &uri)?;
    let (ownership, rerender) =
        crate::account_repair::repair_fixes(&parsed).map_err(|e| RouteError::from_err(e, &uri))?;
    // Saved configuration is rendered for the whole server at once; a re-render reconciles it.
    let reconcile = if rerender {
        let outcome = state
            .reconciler
            .reconcile_async(true, &caller.actor, LiveEventScope::default())
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Some(outcome.status)
    } else {
        None
    };
    let job = if ownership {
        let plan = crate::account_repair::ownership_plan(state.executor.clone(), &targets);
        let job = state
            .jobs
            .submit(plan, &caller.actor)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Some(serde_json::json!({ "id": job.id, "kind": job.kind, "status": job.status }))
    } else {
        None
    };
    Ok(json_response(
        if job.is_some() {
            StatusCode::ACCEPTED
        } else {
            StatusCode::OK
        },
        &serde_json::json!({ "accounts": targets.len(), "job": job, "reconcile": reconcile }),
    ))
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
    let _ = resolve_account_by_username(&state, &username, &uri)?;
    let result = match method {
        Method::GET => crate::home_move::view(&state, &username).await,
        Method::DELETE => crate::home_move::recover(&state, &username, &caller.actor).await,
        _ => {
            let request = parse_json_value(&body, &uri)?;
            crate::home_move::start(&state, &username, &request, &caller.actor).await
        }
    };
    result
        .map(|view| json_no_store(StatusCode::OK, &view))
        .map_err(|e| RouteError::from_err(e, &uri))
}

/// Who may change an account's user name: root, and the reseller who owns the account.
async fn require_account_owner(
    state: &AgentAppState,
    peer: Option<&VerifiedRequestPeer>,
    headers: &HeaderMap,
    uri: &Uri,
    username: &str,
) -> RouteResult<(AgentCallerIdentity, AccountRecord)> {
    let caller = require_caller(state, peer, headers, uri).await?;
    let account = resolve_account_by_username(state, username, uri)?;
    let owns = caller.role == CallerRole::Reseller
        && caller.reseller_id.is_some()
        && caller.reseller_id == account.account.owner_id;
    if !owns {
        assert_root_caller(&caller, state.db.as_ref(), uri.path())
            .await
            .map_err(|e| RouteError::from_err(e, uri))?;
    }
    Ok((caller, account))
}

async fn host_account_rename_plan_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let permit = acquire_inflight(&state, &uri).await?;
    let (_, account) =
        require_account_owner(&state, peer.as_deref(), &headers, &uri, &username).await?;
    let asked = parse_json_body(&body, &uri)?;
    let permit = long_work_permit(&state, permit, &uri)?;
    with_route_timeout(
        ACCOUNT_RENAME_PLAN_TIMEOUT_MS,
        uri.path().to_string(),
        async move {
            let _permit = permit;
            crate::account_rename::plan_view(&state, &account.account.id, &asked)
                .await
                .map(|plan| json_no_store(StatusCode::OK, &plan))
                .map_err(|e| RouteError::from_err(e, &uri))
        },
    )
    .await
}

/// The last change of the account's user name, a new one, or the way back to the earlier name.
async fn host_account_rename_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    method: Method,
    Path(username): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    use crate::account_rename::{JOB_KIND, JOB_STEPS, Request, Undo, check, resume, run};
    let permit = acquire_inflight(&state, &uri).await?;
    let (caller, account) =
        require_account_owner(&state, peer.as_deref(), &headers, &uri, &username).await?;
    let fail = |e| RouteError::from_err(e, &uri);
    let id = account.account.id.clone();
    if method == Method::GET {
        let view = crate::account_rename::status(&state, &id).map_err(fail)?;
        return Ok(json_no_store(StatusCode::OK, &view));
    }
    // An upgrade waits for the change to end: the next release would find it half done.
    let writer = match acquire_writer_admission(&state).await {
        Ok(writer) => writer,
        Err(refused) => return Ok(refused),
    };
    let asked: Option<Request> = if method == Method::DELETE {
        match crate::account_rename::undo_of(&id).map_err(fail)? {
            Undo::Change(request) => Some(request),
            Undo::Resume => None,
        }
    } else {
        Some(parse_json_body(&body, &uri)?)
    };
    let summary = match &asked {
        Some(request) => {
            let change = check(&state, &id, request).await.map_err(fail)?;
            format!("Rename account {username} to {}", change.to.username)
        }
        None => format!("Give account {username} its earlier user name back"),
    };
    let spec = account_job(
        JOB_KIND,
        &account,
        &caller.actor,
        &summary,
        JOB_STEPS,
        false,
    );
    let (work, actor) = (state.clone(), caller.actor.clone());
    start_job(&state, permit, spec, &uri, async move {
        let _writer = writer;
        match asked {
            Some(request) => run(work, id, request, actor).await,
            None => resume(work, id).await,
        }
    })
    .await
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
    require_root_or_api(&state, peer.as_deref(), &headers, &uri).await?;
    let fail = |e| RouteError::from_err(e, &uri);
    let listed = parse_json_value(&body, &uri)?;
    let account =
        crate::account_cleanup::removed_account(&state, &username, &listed).map_err(fail)?;
    crate::account_cleanup::run(&state, vec![account])
        .await
        .map_err(fail)?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "cleaned": true, "username": username }),
    ))
}

/// Accounts deleted from the Trash: what they left on the host is removed as one job.
async fn host_accounts_cleanup_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    use crate::account_cleanup::{JOB_KIND, JOB_STEPS, removed_accounts, run};
    let permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let accounts = removed_accounts(&state, &parse_json_value(&body, &uri)?)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let names: Vec<&str> = accounts.iter().map(|a| a.username.as_str()).collect();
    let spec = crate::job_progress::JobSpec {
        kind: JOB_KIND,
        account_id: None,
        actor: caller.actor.clone(),
        summary: format!("Permanently delete {}", names.join(", ")),
        steps: JOB_STEPS,
        cancellable: false,
    };
    let bg = state.clone();
    start_job(&state, permit, spec, &uri, async move {
        run(&bg, accounts).await
    })
    .await
}

async fn host_default_site_requests_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let observation = run_blocking(&uri, || {
        Ok(crate::default_site_requests::observe(
            std::path::Path::new(xpanel_os::web::NGINX_DEFAULT_ACCESS_LOG),
            &now_iso_millis_utc(),
        ))
    })
    .await?;
    Ok(json_no_store(
        StatusCode::OK,
        &serde_json::json!({ "observation": observation }),
    ))
}

/// The application index this server holds, and what is installed from it in every account.
async fn host_applications_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let mut out = crate::app_index::host_view()
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let st = state.clone();
    out["installed"] =
        run_blocking(&uri, move || crate::site_applications::everywhere(&st)).await?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn host_applications_check_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let out = crate::app_index::check(&state)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

/// Takes a signed index from its text, on a server that cannot reach the published one.
async fn host_applications_import_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let body = parse_json_value(&body, &uri)?;
    let text = body["index"].as_str().unwrap_or_default().to_owned();
    let out = crate::app_index::import(text)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn host_ssl_root_get_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let base = ssl_store::store_dir(std::path::Path::new(XP_SSL_DIR), None);
    let out = run_blocking(&uri, move || {
        ssl_store::store_route(&base, "GET", None, None, &serde_json::json!({}))
    })
    .await?;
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
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let _ = parse_json_value(&body, &uri)?;
    // Certificate requests take seconds each, so the run continues after the response.
    if !crate::autossl::try_start_run() {
        return Err(RouteError::from_err(
            xpanel_err(ErrorCode::Conflict, "an AutoSSL run is already in progress"),
            &uri,
        ));
    }
    let writer_guard = match acquire_writer_admission(&state).await {
        Ok(guard) => guard,
        Err(resp) => {
            crate::autossl::finish_run();
            return Ok(resp);
        }
    };
    let bg = state.clone();
    let spec = crate::job_progress::JobSpec {
        kind: "ssl.autossl.run",
        account_id: None,
        actor: caller.actor.clone(),
        summary: "Run AutoSSL for every domain".to_owned(),
        steps: &[],
        cancellable: false,
    };
    let started = state
        .backups
        .tracked()
        .start(spec, async move {
            let _writer_guard = writer_guard;
            let out = crate::autossl::run(&bg, None, true).await;
            crate::autossl::finish_run();
            out
        })
        .await;
    match started {
        Ok(job) => Ok(json_response(
            StatusCode::ACCEPTED,
            &serde_json::json!({ "job": job }),
        )),
        Err(e) => {
            crate::autossl::finish_run();
            Err(RouteError::from_err(e, &uri))
        }
    }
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
    let store = crate::autossl::open_store(&state);
    let out = run_blocking(&uri, move || {
        ssl_store::prepare_service_certificate(
            &store,
            std::path::Path::new(XP_SSL_DIR),
            &id,
            &payload,
        )
    })
    .await?;
    Ok(json_no_store(StatusCode::OK, &out))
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
    let base = ssl_store::store_dir(std::path::Path::new(XP_SSL_DIR), None);
    let out = run_blocking(&uri, move || {
        ssl_store::store_route(&base, method.as_str(), Some(&kind), None, &payload)
    })
    .await?;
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
    let base = ssl_store::store_dir(std::path::Path::new(XP_SSL_DIR), None);
    let out = run_blocking(&uri, move || {
        ssl_store::store_route(&base, method.as_str(), Some(&kind), Some(&id), &payload)
    })
    .await?;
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
    let out = crate::mail_queue::listing(&state.executor)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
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
    let parsed = parse_json_value(&body, &uri)?;
    let out = crate::mail_queue::act(&state.executor, &parsed)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

/// Sends on what Postfix holds for an account's domains before a live transfer's final sync.
async fn host_mail_queue_drain_handler(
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
    let parsed = parse_json_value(&body, &uri)?;
    let out = crate::mail_queue::drain(&state.executor, &parsed)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MailQueueHeldBody {
    held: crate::mail_holds::Held,
    action: String,
}

async fn host_mail_queue_held_handler(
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
    let parsed: MailQueueHeldBody = parse_json_body(&body, &uri)?;
    let out = crate::mail_holds::act_on_held(&state.executor, &parsed.held, &parsed.action)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

/// The selectors and window of a root mail log read, checked before the journal is read.
fn mail_log_window(
    uri: &Uri,
    allowed: &[&str],
) -> RouteResult<(
    crate::mail_log::Window,
    std::collections::BTreeMap<String, String>,
)> {
    let seen = crate::mail_log::selectors(uri.query().unwrap_or(""), allowed)
        .map_err(|e| RouteError::from_err(e, uri))?;
    let get = |k: &str| seen.get(k).map(String::as_str).unwrap_or("");
    let window = crate::mail_log::Window::new(get("since"), get("until"))
        .map_err(|e| RouteError::from_err(e, uri))?;
    Ok((window, seen))
}

async fn host_mail_log_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let (window, seen) = mail_log_window(
        &uri,
        &[
            "since",
            "until",
            "sender",
            "recipient",
            "domain",
            "status",
            "dsn",
        ],
    )?;
    let filters = crate::mail_log::Filters::parse(|k| seen.get(k).cloned())
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let observation = crate::mail_log::observe(&window).await;
    Ok(json_no_store(
        StatusCode::OK,
        &crate::mail_log::server_view(&observation, &filters),
    ))
}

async fn host_mail_log_report_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let (window, _) = mail_log_window(&uri, &["since", "until"])?;
    let observation = crate::mail_log::observe(&window).await;
    let snapshot = state
        .store
        .read_snapshot()
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(
        StatusCode::OK,
        &crate::mail_log::report(&observation, &snapshot),
    ))
}

async fn host_mail_maintenance_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let mut mailbox = None;
    for (k, v) in url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()) {
        if k != "mailbox" || mailbox.is_some() {
            return Err(RouteError::from_err(
                xpanel_err(ErrorCode::Validation, "only one mailbox may be named"),
                &uri,
            ));
        }
        mailbox = Some(v.into_owned());
    }
    let out = crate::mail_maintenance::read(&state.executor, &state.store, mailbox.as_deref())
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn host_mail_maintenance_job_start_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    let out = crate::mail_maintenance::start_job(
        state.executor.clone(),
        state.db.clone(),
        &state.store,
        &caller.actor,
        &parsed,
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::CREATED, &out))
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

/// `{ "accounts": "all" | [names] }`: ownership and modes of each chosen account's `~/mail`, as
/// host jobs of ten accounts each. Accounts without a mail folder have nothing to repair.
async fn host_mail_maintenance_repair_handler(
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
    let parsed = parse_json_value(&body, &uri)?;
    let wanted = match parsed.get("accounts") {
        Some(v) if v == "all" => None,
        _ => Some(
            crate::account_repair::account_names(&parsed, 10_000)
                .map_err(|e| RouteError::from_err(e, &uri))?,
        ),
    };
    let saved: Vec<AccountRecord> = state
        .store
        .live()
        .list_account_records()
        .map_err(|e| RouteError::from_err(e, &uri))?
        .into_iter()
        .filter(|a| a.account.status != AccountStatus::Terminating)
        .filter(|a| {
            std::fs::symlink_metadata(format!("{}/mail", a.account.home)).is_ok_and(|m| m.is_dir())
        })
        .collect();
    if let Some(names) = &wanted
        && names
            .iter()
            .any(|n| !saved.iter().any(|a| &a.account.username == n))
    {
        return Err(RouteError::from_err(
            xpanel_err(
                ErrorCode::NotFound,
                "account not found or has no mail folder",
            ),
            &uri,
        ));
    }
    let mut targets = saved
        .iter()
        .filter(|a| {
            wanted
                .as_ref()
                .is_none_or(|n| n.contains(&a.account.username))
        })
        .map(crate::account_repair::RepairTarget::of)
        .collect::<xpanel_core::Result<Vec<_>>>()
        .map_err(|e| RouteError::from_err(e, &uri))?;
    targets.sort_by(|a, b| a.username.cmp(&b.username));
    if targets.is_empty() {
        return Err(RouteError::from_err(
            xpanel_err(
                ErrorCode::PreconditionFailed,
                "no saved account has a mail folder to repair",
            ),
            &uri,
        ));
    }
    let mut jobs = Vec::new();
    for plan in crate::account_repair::mail_plans(&state.executor, &targets) {
        match state.jobs.submit(plan, &caller.actor).await {
            Ok(job) => jobs
                .push(serde_json::json!({ "id": job.id, "kind": job.kind, "status": job.status })),
            Err(e) if jobs.is_empty() => return Err(RouteError::from_err(e, &uri)),
            Err(_) => {
                return Err(RouteError::from_err(
                    crate::error::xpanel_err_detail(
                        ErrorCode::ServiceUnavailable,
                        "only some repair jobs were queued; review host jobs before retrying",
                        &[
                            ("stateChanged", serde_json::json!(true)),
                            ("verificationRequired", serde_json::json!(true)),
                            ("jobs", serde_json::json!(jobs)),
                        ],
                    ),
                    &uri,
                ));
            }
        }
    }
    Ok(json_response(
        StatusCode::ACCEPTED,
        &serde_json::json!({ "accounts": targets.len(), "jobs": jobs }),
    ))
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
    restart_host_service(&state.executor, "postfix", &state.os)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({
            "restarted": true,
            "observedAt": now_iso_millis_utc(),
        }),
    ))
}

/// The API checks the caller may act for the account before it calls; the mailbox is checked
/// against the desired state again here.
async fn host_mail_quarantine_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(action): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = verify_service(&state, peer.as_deref(), &headers, &uri).await?;
    let payload = parse_json_value(&body, &uri)?;
    let out = crate::mail_quarantine::run(&state.executor, &state.store, &action, &payload)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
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
    let snapshot = state
        .store
        .read_snapshot()
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let out =
        crate::mail_trace::trace(&state.executor, state.store.root_dir(), &snapshot, &payload)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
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
    let permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let spec = crate::job_progress::JobSpec {
        kind: "backup.panel",
        account_id: None,
        actor: caller.actor,
        summary: "Create a panel snapshot".to_owned(),
        steps: &[],
        cancellable: false,
    };
    let work = {
        let state = state.clone();
        async move {
            let made = create_panel_backup(
                &state.executor,
                &*state.db,
                &state.backup_root,
                state.store.root_dir(),
                &crate::panel_snapshots::ServerFiles::host(),
            )
            .await?;
            Ok(serde_json::json!({ "file": made.file, "bytes": made.bytes }))
        }
    };
    start_job(&state, permit, spec, &uri, work).await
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
    .await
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
    let archive = crate::peer_auth::open_nofollow_readonly(&path)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let len = archive
        .metadata()
        .map_err(|_| {
            let gone = xpanel_err(ErrorCode::NotFound, "backup archive not found");
            RouteError::from_err(gone, &uri)
        })?
        .len();
    stream_file(archive, len, media, &file).map_err(|e| RouteError::from_err(e, &uri))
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
    let permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed: PanelBackupRestoreBody = parse_optional_json_body(&body, &uri)?;
    let spec = crate::job_progress::JobSpec {
        kind: "restore.panel",
        account_id: None,
        actor: caller.actor.clone(),
        summary: format!("Restore the panel snapshot {file}"),
        steps: &[],
        cancellable: false,
    };
    let work = {
        let state = state.clone();
        async move {
            restore_panel_snapshot(
                &state.executor,
                state.store.root_dir(),
                &state.reconciler,
                &state.backup_root,
                &file,
                if parsed.overwrite {
                    Scope::All
                } else {
                    Scope::Missing
                },
                &caller.actor,
            )
            .await
        }
    };
    start_job(&state, permit, spec, &uri, work).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MaintenanceSelection {
    expected: Option<String>,
    restore: Option<String>,
}
async fn maintenance_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(kind): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let selection: MaintenanceSelection = parse_json_body(&body, &uri)?;
    let result = match kind.as_str() {
        "renew-panel-tls" if selection.restore.is_none() => {
            crate::ops_maintenance::renew(&state, selection.expected.as_deref()).await
        }
        "quarantine-temp" => {
            crate::ops_maintenance::quarantine(&state, selection.restore, selection.expected).await
        }
        _ => Err(xpanel_err(ErrorCode::Validation, "operation unavailable")),
    }
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &result))
}

async fn verify_backup_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let _: EmptySelection = parse_json_body(&body, &uri)?;
    let result = crate::backup_verification::verify(&state)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &result))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptySelection {}

/// The archives of accounts that were deleted for good.
async fn removed_backups_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let removed = crate::removed_backups::list(&state.backup_root);
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "removed": removed }),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GiveBackBackups {
    folder: String,
}

/// Gives the archives of a removed account to the account that has its name now.
async fn give_back_backups_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let asked: GiveBackBackups = parse_json_body(&body, &uri)?;
    let given = crate::removed_backups::give_back(&state.backup_root, &asked.folder, |name| {
        matches!(state.store.get_account_by_username(name), Ok(Some(_)))
    })
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &given))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LocalBackup {
    expected_scope: String,
}

async fn local_backup_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    method: Method,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let selection = if method == Method::POST {
        Some(parse_json_body::<LocalBackup>(&body, &uri)?.expected_scope)
    } else {
        None
    };
    let result = state
        .backups
        .local_copy(&caller.actor, selection.as_deref())
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &result))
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
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &view))
}

async fn backup_run_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let run = state
        .backups
        .run_record(&id)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "run": run }),
    ))
}

async fn backup_archives_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let archives = state
        .backups
        .archives()
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "archives": archives }),
    ))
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
    let job = state
        .backups
        .start_accounts(&caller.actor, &parsed.usernames)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(
        StatusCode::ACCEPTED,
        &serde_json::json!({ "job": job }),
    ))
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
                &caller.actor,
            )
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_no_store(StatusCode::ACCEPTED, &accepted))
    })
    .await
}

async fn upgrade_check_handler(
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
    let channel = crate::release_channel::check(&state, &caller.actor)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &channel))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpgradeFetchBody {
    version: String,
}

async fn upgrade_fetch_handler(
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
    let parsed: UpgradeFetchBody = parse_json_body(&body, &uri)?;
    let accepted = crate::release_channel::fetch(&state, parsed.version.trim(), &caller.actor)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::ACCEPTED, &accepted))
}

async fn upgrade_packages_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let view = crate::release_packages::read_view(&state)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &view))
}

async fn upgrade_packages_retry_handler(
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
    let parsed = parse_json_value(&body, &uri)?;
    let out = crate::release_packages::retry(&state, &parsed, &caller.actor)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::ACCEPTED, &out))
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
            finish_apply(&state, &uri, &outcome, None, None).await
        },
    )
    .await
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ResolveFailedBody {
    #[serde(default)]
    attest_pre_actions: bool,
}

async fn generation_resolve_failed_handler(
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
    let parsed: ResolveFailedBody = parse_optional_json_body(&body, &uri)?;
    let res = state
        .reconciler
        .resolve_failed_generation(gen_id, &caller.actor, parsed.attest_pre_actions)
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
    let out = crate::db_profiles::read(&crate::db_profiles::ProfilePaths::host())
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
    let input =
        crate::db_profiles::parse_input(&payload).map_err(|e| RouteError::from_err(e, &uri))?;
    let out = crate::db_profiles::save(&crate::db_profiles::ProfilePaths::host(), input)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::CREATED, &out))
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
    let input =
        crate::db_profiles::parse_input(&payload).map_err(|e| RouteError::from_err(e, &uri))?;
    if input.name != name {
        return Err(RouteError::from_err(
            xpanel_err(ErrorCode::Validation, "a profile name cannot change"),
            &uri,
        ));
    }
    let out = crate::db_profiles::save(&crate::db_profiles::ProfilePaths::host(), input)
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
    let out = crate::db_profiles::remove(&crate::db_profiles::ProfilePaths::host(), &name)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

/// `validate` connects through the profile's option file and records the result; `activate`
/// validates, switches the admin client file and confirms it with a live probe.
async fn host_db_profile_action_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((name, action)): Path<(String, String)>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let paths = crate::db_profiles::ProfilePaths::host();
    let out = match action.as_str() {
        "validate" => crate::db_profiles::validate(&state.executor, &paths, &name).await,
        "activate" => {
            // MariaDB databases and every database user live on the active server.
            let snapshot = state
                .store
                .read_snapshot()
                .map_err(|e| RouteError::from_err(e, &uri))?;
            let saved = snapshot
                .databases
                .iter()
                .filter(|db| db.engine.is_empty() || db.engine == "mariadb")
                .count()
                + snapshot.database_users.len();
            let executor = state.executor.clone();
            crate::db_profiles::activate(&state.executor, &paths, &name, saved, async move || {
                executor.run_mariadb("SELECT 1;").await.map(|_| ())
            })
            .await
        }
        _ => Err(xpanel_err(
            ErrorCode::NotFound,
            "database profile action not found",
        )),
    }
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

/// `/host/backups/credentials`: profiles without secrets (the built-in local-disk profile first);
/// POST creates an SSH key pair for SFTP and rsync, or saves an S3 key pair or an FTP login; DELETE
/// `{ref}` removes a profile no destination uses. Root only.
async fn host_backup_credentials_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let paths = crate::backup_transport::TransportPaths::host();
    if method == Method::GET {
        let out = crate::backup_transport::profiles_view(&paths)
            .map_err(|e| RouteError::from_err(e, &uri))?;
        return Ok(json_response(StatusCode::OK, &out));
    }
    let parsed = parse_json_value(&body, &uri)?;
    if method == Method::DELETE {
        let r = parsed
            .get("ref")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        let used_by = crate::backup_transport::destinations_using(state.store.root_dir(), r)
            .map_err(|e| RouteError::from_err(e, &uri))?;
        let out = crate::backup_transport::delete_profile(&paths, r, &used_by)
            .map_err(|e| RouteError::from_err(e, &uri))?;
        return Ok(json_response(StatusCode::OK, &out));
    }
    let out = crate::backup_transport::create_profile(&state.executor, &paths, &parsed)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::CREATED, &out))
}

/// `/host/backups/destinations/{id}/test`: writes, reads back and removes a probe object.
async fn host_backup_destination_test_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    let out = crate::backup_transport::probe(
        &state.executor,
        &crate::backup_transport::TransportPaths::host(),
        state.store.root_dir(),
        &id,
        &parsed,
        state.backups.made_archives(),
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RetentionApplyBody {
    expected_plan_digest: String,
}

/// `/host/backups/destinations/{id}/retention`: GET plans retention of the archives listed at an
/// active destination; POST deletes exactly the expired archives of the plan it confirms.
async fn host_backup_destination_retention_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    method: Method,
    uri: Uri,
    Path(id): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let out = if method == Method::GET {
        state.backups.retention_preview(&id).await
    } else {
        let parsed: RetentionApplyBody = parse_json_body(&body, &uri)?;
        state
            .backups
            .retention_apply(&caller.actor, &id, &parsed.expected_plan_digest)
            .await
    }
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecoverArchiveBody {
    archive: String,
}

/// `/host/backups/destinations/{id}/recover`: starts the job that brings an archive back.
async fn host_backup_destination_recover_handler(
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
    let parsed: RecoverArchiveBody = parse_json_body(&body, &uri)?;
    let job = state
        .backups
        .start_fetch(&caller.actor, &id, &parsed.archive)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(
        StatusCode::ACCEPTED,
        &serde_json::json!({ "job": job }),
    ))
}

/// `/host/backups/destinations/{id}/space`: free and total bytes at a verified destination.
async fn host_backup_destination_space_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let out = state
        .backups
        .space(&id)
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
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let out = if method == Method::GET {
        crate::account_runtime::projects_view(&state).await
    } else {
        if let Some(fenced) = check_lifecycle_fence(&state) {
            return Ok(fenced);
        }
        let payload = parse_json_value(&body, &uri)?;
        crate::account_runtime::projects_mutate(&state, &caller.actor, &payload).await
    }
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
    let out = crate::account_runtime::projects_log(&state, uri.query())
        .await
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
    let view = crate::host_composer::workspace(&state, None, uri.query())
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &view))
}

async fn host_composer_job_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(action): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed: serde_json::Value = parse_json_body(&body, &uri)?;
    let (status, out) = crate::host_composer::job(&state, None, &action, &parsed, &caller.actor)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(status, &out))
}

async fn host_dns_tools_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(tool): Path<String>,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let page = query.get("page").map(String::as_str);
    let fail = |e| RouteError::from_err(e, &uri);
    // The host still publishes the zones of an account in the Trash, so only the comparison with
    // what it publishes reads them.
    let zones = if tool == "compare" {
        state.store.list_dns_zones(None)
    } else {
        state.store.live().list_dns_zones(None)
    };
    let zones = dns_host::saved_zones(&zones.map_err(fail)?);
    let run = state.executor.as_ref();
    let out = match tool.as_str() {
        "compare" => dns_host::compare_zones(run, &zones, page, crate::compiler::ZONE_DIR).await,
        "nameservers" => {
            let local = crate::host_info::read_interface_addresses(run)
                .await
                .into_iter()
                .map(|a| a.address.to_ascii_lowercase())
                .collect();
            dns_host::check_nameservers(run, &zones, page, &local).await
        }
        "check" => dns_host::check_zones(run, &zones, page).await,
        _ => return Err(fail(xpanel_err(ErrorCode::NotFound, "unknown DNS tool"))),
    };
    Ok(json_response(StatusCode::OK, &out.map_err(fail)?))
}

/// A zone of this server answers its account's owner, its reseller and root.
async fn assert_zone_caller(
    state: &AgentAppState,
    caller: &AgentCallerIdentity,
    zone: &str,
    uri: &Uri,
    op: &str,
) -> RouteResult<()> {
    let fail = |e| RouteError::from_err(e, uri);
    let missing = || fail(xpanel_err(ErrorCode::NotFound, "zone not found"));
    if !dns_host::is_zone(zone) {
        return Err(fail(xpanel_err(
            ErrorCode::Validation,
            "a lowercase zone name is required",
        )));
    }
    let zones = state.store.list_dns_zones(None).map_err(fail)?;
    let stored = zones.into_iter().find(|z| z.name == zone);
    match stored.ok_or_else(missing)?.account_id.as_deref() {
        None => assert_root_caller(caller, state.db.as_ref(), uri.path()).await,
        Some(id) => {
            let acc = state.store.get_account(id).map_err(fail)?;
            let acc = acc.ok_or_else(missing)?;
            assert_account_caller(caller, &acc, state.db.as_ref(), op).await
        }
    }
    .map_err(fail)
}

/// Who answers for a zone on the internet, and each record of the zone beside that answer.
async fn host_provider_records_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(zone): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let caller = require_caller(&state, peer.as_deref(), &headers, &uri).await?;
    assert_zone_caller(&state, &caller, &zone, &uri, "dns.provider_records").await?;
    let out = crate::provider_records::read(state.as_ref(), &zone).await;
    let out = out.map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

/// One zone's DNSSEC keys through pdnsutil: the zone's account owner, its reseller or root.
async fn host_dnssec_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(zone): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let fail = |e| RouteError::from_err(e, &uri);
    let caller = require_caller(&state, peer.as_deref(), &headers, &uri).await?;
    assert_zone_caller(&state, &caller, &zone, &uri, "dns.dnssec").await?;
    let request = dns_host::parse_dnssec_request(&parse_json_value(&body, &uri)?).map_err(fail)?;
    // One DNSSEC change at a time on this host, so a check and its change never interleave.
    static CHANGES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _turn = CHANGES.lock().await;
    let run = state.executor.as_ref();
    let (view, added) = if request == dns_host::DnssecRequest::Read {
        (
            dns_host::read_dnssec_view(run, &zone).await.map_err(fail)?,
            Vec::new(),
        )
    } else {
        dns_host::run_dnssec_change(run, &zone, &request)
            .await
            .map_err(fail)?
    };
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "view": view, "addedKeyIds": added }),
    ))
}

/// The IPv4 addresses the local authoritative listener gives a host name.
async fn host_dns_lookup_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let name = query.get("name").map(String::as_str).unwrap_or("");
    let out = dns_host::lookup(state.executor.as_ref(), name)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

/// Catalog stanzas and zone files no published zone owns. POST rewrites the catalog from the
/// published zones, removes the orphan zone files and makes PowerDNS read the catalog again.
async fn host_dns_cleanup_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    method: Method,
) -> RouteResult<Response> {
    use crate::compiler::{ZONE_CATALOG, ZONE_DIR, published_zones, zone_catalog};
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let fail = |e| RouteError::from_err(e, &uri);
    let snapshot = state.store.read_snapshot().map_err(fail)?;
    let saved: Vec<String> = published_zones(&snapshot)
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    let scan = |catalog: Option<String>| {
        let (files, truncated) = dns_host::list_zone_files(ZONE_DIR, 5000);
        dns_host::scan_catalog(catalog.as_deref(), &saved, &files, truncated)
    };
    let before = scan(state.executor.read_file(ZONE_CATALOG).await.map_err(fail)?);
    if method == Method::GET {
        return Ok(json_response(StatusCode::OK, &before));
    }
    let names = |key: &str| -> Vec<String> {
        before[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect()
    };
    let orphan_files = names("orphanFiles");
    let cleaned = names("duplicates").len() + names("orphanStanzas").len() + orphan_files.len();
    let exec = &state.executor;
    exec.write_file(ZONE_CATALOG, &zone_catalog(&saved), 0o644, "root", "root")
        .await
        .map_err(fail)?;
    for name in &orphan_files {
        exec.remove_path(&format!("{ZONE_DIR}/{name}"))
            .await
            .map_err(fail)?;
    }
    for verb in ["rediscover", "reload"] {
        exec.run_action(&HostAction::Exec {
            argv: vec![dns_host::PDNS_CONTROL.to_owned(), verb.to_owned()],
            run_as_user: None,
        })
        .await
        .map_err(fail)?;
    }
    let after = scan(exec.read_file(ZONE_CATALOG).await.map_err(fail)?);
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "cleaned": cleaned, "before": before, "after": after }),
    ))
}

/// Renders the saved resolvers into /etc/resolv.conf and reads the file back.
async fn host_resolvers_apply_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let fail = |e| RouteError::from_err(e, &uri);
    let saved: Option<serde_json::Value> = crate::state_store::read_json_if_exists(
        &state.store.root_dir().join("server/ops-resolvers.json"),
    )
    .map_err(fail)?;
    let Some(saved) = saved else {
        return Err(fail(xpanel_err(
            ErrorCode::PreconditionFailed,
            "no resolvers are saved",
        )));
    };
    let resolvers = dns_host::validate_resolvers(&saved["resolvers"]).map_err(fail)?;
    let exec = &state.executor;
    if std::path::Path::new("/etc/NetworkManager/conf.d").is_dir() {
        exec.write_file(
            dns_host::NM_DNS_NONE,
            dns_host::NM_DNS_NONE_CONTENT,
            0o644,
            "root",
            "root",
        )
        .await
        .map_err(fail)?;
        // A host whose NetworkManager is not running has nothing that rewrites resolv.conf.
        let _ = exec
            .run_command(
                &["/usr/bin/systemctl", "reload", "NetworkManager.service"].map(str::to_owned),
            )
            .await;
    }
    // A symlink to the systemd-resolved stub reads as absent: there are no lines to keep.
    let previous = exec.read_file(dns_host::RESOLV_CONF).await.ok().flatten();
    let content = dns_host::render_resolv_conf(&resolvers, previous.as_deref());
    exec.write_file(dns_host::RESOLV_CONF, &content, 0o644, "root", "root")
        .await
        .map_err(fail)?;
    if std::path::Path::new("/sys/fs/selinux/enforce").exists() {
        let _ = exec
            .run_command(&["/usr/sbin/restorecon", dns_host::RESOLV_CONF].map(str::to_owned))
            .await;
    }
    let written = exec.read_file(dns_host::RESOLV_CONF).await.ok().flatten();
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "applied": written.as_deref() == Some(content.as_str()), "resolvers": resolvers }),
    ))
}

async fn host_ftp_log_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let view = crate::ftp_log::activity(query.get("kind").map(String::as_str))
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &view))
}

async fn host_ftp_log_raw_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let text = crate::ftp_log::raw()
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(raw_response(
        StatusCode::OK,
        "text/plain; charset=utf-8",
        text.into_bytes(),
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
    let sub = rest.split('/').next().unwrap_or("");
    if sub == "database" {
        let query: std::collections::HashMap<&str, &str> = uri
            .query()
            .unwrap_or("")
            .split('&')
            .filter_map(|p| p.split_once('='))
            .collect();
        let engine = query.get("engine").copied().unwrap_or("mariadb");
        let log = query.get("log").copied().unwrap_or("error");
        let view = crate::database_logs::view(&state, engine, log)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        return Ok(json_no_store(StatusCode::OK, &view));
    }
    if sub == "security-analysis" {
        let fail = |e| RouteError::from_err(e, &uri);
        let domain_id = uri
            .query()
            .unwrap_or("")
            .split('&')
            .filter_map(|p| p.split_once('='))
            .find(|(k, _)| *k == "domainId")
            .map(|(_, v)| v)
            .unwrap_or("");
        let snapshot = state.store.read_snapshot().map_err(fail)?;
        let log = crate::log_security::site_log(&snapshot, domain_id, false).map_err(fail)?;
        let out = crate::log_security::report(std::path::Path::new(&log.path), &log.site)
            .map_err(fail)?;
        return Ok(json_no_store(StatusCode::OK, &out));
    }
    Err(RouteError::from_err(
        xpanel_err(ErrorCode::NotFound, "unknown server log"),
        &uri,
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
    let page = uri
        .query()
        .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("page=")))
        .map(str::to_owned);
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let out = crate::host_packages::center_view(&state, page.as_deref())
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &out))
    })
    .await
}

/// `GET /host/panel-access`: the saved panel binding, its trial and whether a move is staged.
async fn host_panel_access_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let out = crate::panel_binding::observe(&*state)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

/// `POST /host/panel-access/apply`, `/confirm` and `/revert`: the panel binding trial;
/// `/certificate`: the panel's name and its certificate.
async fn host_panel_access_action_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(action): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let actor = require_root(&state, peer.as_deref(), &headers, &uri)
        .await?
        .actor;
    let parsed = parse_json_value(&body, &uri)?;
    with_route_timeout(
        state.route_timeout_ms.max(RECONCILE_ROUTE_TIMEOUT_MS),
        uri.path().to_string(),
        async move {
            use crate::panel_binding as binding;
            let _guard = crate::ops_maintenance::TLS_LOCK.lock().await;
            let out = match action.as_str() {
                "apply" => {
                    let next = binding::parse_binding(
                        parsed.get("binding").unwrap_or(&serde_json::Value::Null),
                    );
                    let caller = binding::parse_caller(&parsed);
                    match (next, caller) {
                        (Ok(next), Ok(caller)) => {
                            let out = binding::apply(
                                &*state,
                                &next,
                                &caller,
                                time::OffsetDateTime::now_utc(),
                            )
                            .await;
                            if let Some(deadline) = out
                                .as_ref()
                                .ok()
                                .and_then(|o| o["deadline"].as_str())
                                .and_then(|d| {
                                    time::OffsetDateTime::parse(
                                        d,
                                        &time::format_description::well_known::Rfc3339,
                                    )
                                    .ok()
                                })
                            {
                                binding::schedule_revert(state.clone(), deadline);
                            }
                            out
                        }
                        (Err(e), _) | (_, Err(e)) => Err(e),
                    }
                }
                "confirm" => match binding::parse_caller(&parsed) {
                    Ok(caller) => binding::confirm(&*state, &caller).await,
                    Err(e) => Err(e),
                },
                "revert" => binding::revert(&*state).await,
                "certificate" => binding::request_certificate(&state, &parsed, &actor).await,
                _ => Err(xpanel_err(
                    ErrorCode::NotFound,
                    format!("panel access route /host/panel-access/{action} not found"),
                )),
            }
            .map_err(|e| RouteError::from_err(e, &uri))?;
            Ok(json_response(StatusCode::OK, &out))
        },
    )
    .await
}

/// `GET /host/web-stack`: the stack profiles and what this host has installed.
async fn host_web_stack_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let out = crate::web_stack::view(&state)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &out))
    })
    .await
}

/// `POST /host/web-stack/preview` and `/apply`: the reviewed package plan of a stack selection.
async fn host_web_stack_action_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(action): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let out = match action.as_str() {
            "preview" => crate::web_stack::preview(&state, &parsed).await,
            "apply" => crate::web_stack::apply(&state, &parsed, &caller.actor).await,
            _ => Err(xpanel_err(
                ErrorCode::NotFound,
                format!("web stack route /host/web-stack/{action} not found"),
            )),
        }
        .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &out))
    })
    .await
}

/// `POST /host/software-center/preview` and `/apply`: reviewed catalog package changes.
async fn host_software_center_sub_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    method: Method,
    Path(rest): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    // A preview resolves the package manager's full plan, which alone takes over 10 s on a
    // single core; it gets the same budget as the software changes it plans.
    let budget = state.route_timeout_ms.max(RECONCILE_ROUTE_TIMEOUT_MS);
    with_route_timeout(budget, uri.path().to_string(), async move {
        let out = match (method.as_str(), rest.as_str()) {
            ("POST", "preview") => crate::host_packages::center_preview(&state, &parsed).await,
            ("POST", "apply") => {
                crate::host_packages::center_apply(&state, &parsed, &caller.actor).await
            }
            _ => Err(xpanel_err(
                ErrorCode::NotFound,
                format!("software center route /host/software-center/{rest} not found"),
            )),
        }
        .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &out))
    })
    .await
}

async fn host_support_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    Ok(json_no_store(
        StatusCode::OK,
        &serde_json::json!({
            "summary": crate::support_summary::summary(&state).await,
            "manifest": crate::support_summary::manifest(),
        }),
    ))
}

/// `?manifest=<id>` names the manifest the administrator read before the download.
async fn host_support_bundle_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let manifest = crate::support_summary::manifest();
    let reviewed = uri.query().and_then(|q| q.strip_prefix("manifest="));
    if reviewed != manifest["id"].as_str() {
        return Err(RouteError::from_err(
            xpanel_err(
                ErrorCode::Conflict,
                "the bundle's contents changed; review them again before downloading",
            ),
            &uri,
        ));
    }
    Ok(json_no_store(
        StatusCode::OK,
        &crate::support_summary::bundle(&state).await,
    ))
}

/// `GET /host/updates/plan[?excludeKernel=true]`, `POST /host/updates/refresh` and
/// `POST /host/updates/apply`.
async fn host_updates_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    method: Method,
    uri: Uri,
    Path(action): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    if method == Method::GET && action == "plan" {
        let exclude_kernel = match uri.query() {
            None | Some("") => false,
            Some("excludeKernel=true") => true,
            Some(_) => {
                return Err(RouteError::from_err(
                    xpanel_err(
                        ErrorCode::Validation,
                        "only the reviewed kernel exclusion option is accepted",
                    ),
                    &uri,
                ));
            }
        };
        let out = crate::system_updates::plan_view(&state, exclude_kernel).await;
        return Ok(json_no_store(StatusCode::OK, &out));
    }
    let parsed = parse_json_value(&body, &uri)?;
    let out = match (method.as_str(), action.as_str()) {
        ("POST", "refresh") => crate::system_updates::refresh(&state, &parsed, &caller.actor).await,
        ("POST", "apply") => crate::system_updates::apply(&state, &parsed, &caller.actor).await,
        _ => Err(xpanel_err(
            ErrorCode::NotFound,
            format!("update action '{action}' not found"),
        )),
    }
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::ACCEPTED, &out))
}

async fn host_web_stats_process_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let parsed = parse_json_value(&body, &uri)?;
    let out = crate::web_stats::process_now(state.clone(), &parsed)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::ACCEPTED, &out))
}

async fn host_web_stats_status_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let snapshot = state
        .store
        .read_snapshot()
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let bandwidth = state.bandwidth.ledger_summary().await;
    let out = crate::web_stats::host_status(
        &crate::web_stats::StatsPaths::host(),
        state.store.root_dir(),
        &snapshot,
        bandwidth.as_ref(),
        time::OffsetDateTime::now_utc(),
    )
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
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
    let job = read_job(&state, &id, None, &uri).await?;
    job_log_reply(&state, &job, &uri)
}

async fn job_cancel_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    require_root(&state, peer.as_deref(), &headers, &uri).await?;
    cancel_job(&state, &id, &uri).await
}

/// The log of a job the account ran; a job of another account or of the server is missing.
async fn account_job_log_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, id)): Path<(String, String)>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let caller = require_caller(&state, peer.as_deref(), &headers, &uri).await?;
    let acc = resolve_account_by_username(&state, &username, &uri)?;
    assert_account_caller(&caller, &acc, state.db.as_ref(), "jobs.read")
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let job = read_job(&state, &id, Some(&acc.account.id), &uri).await?;
    job_log_reply(&state, &job, &uri)
}

/// Stops a job the account ran, where the job can stop safely.
async fn account_job_cancel_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, id)): Path<(String, String)>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let caller = require_caller(&state, peer.as_deref(), &headers, &uri).await?;
    let acc = resolve_account_by_username(&state, &username, &uri)?;
    assert_account_caller(&caller, &acc, state.db.as_ref(), "jobs.cancel")
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    read_job(&state, &id, Some(&acc.account.id), &uri).await?;
    cancel_job(&state, &id, &uri).await
}

/// The job row `id`; with `account`, only a job of that account.
async fn read_job(
    state: &AgentAppState,
    id: &str,
    account: Option<&str>,
    uri: &Uri,
) -> RouteResult<crate::ports::DurableJobRecord> {
    state
        .db
        .get_durable_job(id)
        .await
        .map_err(|e| RouteError::from_err(e, uri))?
        .filter(|job| account.is_none_or(|a| job.account_id.as_deref() == Some(a)))
        .ok_or_else(|| RouteError::from_err(xpanel_err(ErrorCode::NotFound, "Job not found"), uri))
}

fn job_log_reply(
    state: &AgentAppState,
    job: &crate::ports::DurableJobRecord,
    uri: &Uri,
) -> RouteResult<Response> {
    let query: std::collections::HashMap<String, String> = uri
        .query()
        .map(|q| {
            q.split('&')
                .filter_map(|kv| kv.split_once('='))
                .map(|(k, v)| (k.to_owned(), v.to_owned()))
                .collect()
        })
        .unwrap_or_default();
    let number = |key: &str, default: usize| -> std::result::Result<usize, RouteError> {
        query.get(key).map_or(Ok(default), |v| {
            v.parse::<usize>().map_err(|_| {
                RouteError::from_err(
                    xpanel_err(
                        ErrorCode::Validation,
                        format!("{key} must be a whole number"),
                    ),
                    uri,
                )
            })
        })
    };
    let locale = xpanel_core::i18n::negotiate_locale(query.get("locale").map(String::as_str), None);
    let text = state.jobs.log_text(job, locale);
    let total = text.len();
    let mut offset = number("offset", 0)?.min(total);
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    let mut end = offset
        .saturating_add(number("limit", 65_536)?.clamp(1, 262_144))
        .min(total);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    Ok(json_no_store(
        StatusCode::OK,
        &serde_json::json!({
            "offset": offset,
            "nextOffset": end,
            "totalBytes": total,
            "text": &text[offset..end],
            "truncated": end < total,
        }),
    ))
}

async fn cancel_job(state: &AgentAppState, id: &str, uri: &Uri) -> RouteResult<Response> {
    // A backup run stops between two accounts; its row says so once it has stopped.
    if let Some(asked) = state.backups.tracked().cancel(id) {
        asked.map_err(|e| RouteError::from_err(e, uri))?;
        let job = state
            .db
            .get_durable_job(id)
            .await
            .map_err(|e| RouteError::from_err(e, uri))?;
        return Ok(json_response(
            StatusCode::OK,
            &serde_json::json!({ "job": job }),
        ));
    }
    let job = state
        .jobs
        .cancel(id)
        .await
        .map_err(|e| RouteError::from_err(e, uri))?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "job": job }),
    ))
}

/// The command that prints the dump of a database, signed in as every other dump here is.
fn printed_dump_argv(engine: &str, name: &str) -> xpanel_core::Result<Vec<String>> {
    if !["postgres", "postgresql"].contains(&engine.to_ascii_lowercase().as_str()) {
        let base = crate::mariadb_ops::dump_args()?;
        return Ok(crate::backup_restore::mariadb_dump_argv(base, name, None));
    }
    let dump_bin = "/usr/bin/pg_dump";
    if !std::path::Path::new(dump_bin).exists() {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("Database dump binary {dump_bin} not installed"),
        ));
    }
    Ok(crate::backup_restore::postgres_dump_argv(name))
}

async fn database_dump_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<String>,
) -> RouteResult<Response> {
    let permit = acquire_inflight(&state, &uri).await?;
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
    if !crate::backup_restore::valid_db_name(&db_rec.name) {
        return Err(RouteError::from_err(
            xpanel_err(ErrorCode::Validation, "Invalid database name"),
            &uri,
        ));
    }
    let argv = printed_dump_argv(&db_rec.engine, &db_rec.name)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    // An export lasts as long as its download, so one account never holds more than one place.
    let busy = AccountPlace::claim(&owner_acc.account.id, "export", 1).ok_or_else(|| {
        let why = "A database export of this account is already running";
        RouteError::from_err(xpanel_err(ErrorCode::Conflict, why), &uri)
    })?;
    let until_the_end = (busy, long_work_permit(&state, permit, &uri)?);
    let dump = state.executor.stream_output(&argv).await.map_err(|e| {
        let why = format!("Database dump failed: {}", e.message);
        RouteError::from_err(xpanel_err(ErrorCode::PreconditionFailed, why), &uri)
    })?;
    let dump = futures::StreamExt::map(dump, move |piece| {
        let _held = &until_the_end;
        piece
    });
    Response::builder()
        .header(header::CONTENT_TYPE, "application/sql; charset=utf-8")
        .header(
            header::CONTENT_DISPOSITION,
            crate::share_links::attachment(&format!("{}.sql", db_rec.name)),
        )
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from_stream(dump))
        .map_err(|_| {
            let why = "invalid download response";
            RouteError::from_err(xpanel_err(ErrorCode::ServiceUnavailable, why), &uri)
        })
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

const FTP_WELCOME_MAX: usize = 2048;

/// `<home>/public_ftp/.banner`, the message pure-ftpd shows anonymous sessions at sign-in.
fn ftp_welcome_path(acc: &AccountRecord) -> String {
    format!("{}/public_ftp/.banner", acc.account.home)
}

async fn account_ftp_welcome_get_handler(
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
        "ftp.anonymous.read",
    )
    .await?;
    // Read as the account, so a planted symlink reaches only what the account can read.
    let argv = ["/usr/bin/cat".to_owned(), ftp_welcome_path(&acc)];
    let welcome = state
        .executor
        .run_command_input(&argv, Some(&acc.account.username), None)
        .await
        .ok()
        .filter(|r| r.ok && r.stdout.len() <= FTP_WELCOME_MAX * 4)
        .map(|r| r.stdout);
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "welcome": welcome }),
    ))
}

/// Prepares `public_ftp` (and `incoming`, writable by anonymous sessions only with uploads) and
/// writes the welcome message, every step as the account before a login can reach it.
async fn account_ftp_welcome_put_handler(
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
        "ftp.anonymous.write",
    )
    .await?;
    let body: serde_json::Value = parse_json_body(&body, &uri)?;
    let invalid = |m: &str| RouteError::from_err(xpanel_err(ErrorCode::Validation, m), &uri);
    let welcome = body
        .get("welcome")
        .and_then(serde_json::Value::as_str)
        .filter(|w| {
            w.chars().count() <= FTP_WELCOME_MAX
                && !w
                    .chars()
                    .any(|c| c.is_control() && !matches!(c, '\t' | '\n'))
        })
        .ok_or_else(|| {
            invalid("the welcome message must be plain text of at most 2048 characters")
        })?;
    let uploads = body
        .get("uploads")
        .and_then(serde_json::Value::as_bool)
        .ok_or_else(|| invalid("uploads must be a boolean"))?;
    let root = format!("{}/public_ftp", acc.account.home);
    let banner = ftp_welcome_path(&acc);
    let user = acc.account.username.as_str();
    let steps: [(Vec<String>, Option<&[u8]>); 5] = [
        (
            vec![
                "/usr/bin/mkdir".into(),
                "-p".into(),
                format!("{root}/incoming"),
            ],
            None,
        ),
        (
            vec!["/usr/bin/chmod".into(), "0755".into(), root.clone()],
            None,
        ),
        (
            vec![
                "/usr/bin/chmod".into(),
                if uploads { "0733" } else { "0700" }.into(),
                format!("{root}/incoming"),
            ],
            None,
        ),
        (
            vec![
                "/usr/bin/dd".into(),
                format!("of={banner}"),
                "status=none".into(),
            ],
            Some(welcome.as_bytes()),
        ),
        (
            vec!["/usr/bin/chmod".into(), "0644".into(), banner.clone()],
            None,
        ),
    ];
    for (argv, input) in steps {
        let ok = state
            .executor
            .run_command_input(&argv, Some(user), input)
            .await
            .is_ok_and(|r| r.ok);
        if !ok {
            return Err(RouteError::from_err(
                crate::error::xpanel_err_detail(
                    ErrorCode::ServiceUnavailable,
                    "the welcome message could not be saved",
                    &[
                        ("stateChanged", serde_json::json!(true)),
                        ("verificationRequired", serde_json::json!(true)),
                    ],
                ),
                &uri,
            ));
        }
    }
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "welcome": welcome }),
    ))
}

fn account_domain_names(
    state: &AgentAppState,
    acc: &AccountRecord,
    uri: &Uri,
) -> RouteResult<Vec<String>> {
    Ok(state
        .store
        .read_snapshot()
        .map_err(|e| RouteError::from_err(e, uri))?
        .domains
        .into_iter()
        .filter(|d| d.account_id == acc.account.id)
        .map(|d| d.name)
        .collect())
}

async fn account_cloudflare_handler(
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
        "cloudflare.read",
    )
    .await?;
    let owned = account_domain_names(&state, &acc, &uri)?;
    let out = crate::cloudflare::domains(state.store.root_dir(), &owned)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

async fn account_cloudflare_zone_handler(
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
        "cloudflare.read",
    )
    .await?;
    let domain = uri
        .query()
        .and_then(|q| q.strip_prefix("domain="))
        .filter(|d| {
            !d.is_empty()
                && d.len() <= 253
                && d.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
        })
        .ok_or_else(|| {
            RouteError::from_err(
                xpanel_err(ErrorCode::Validation, "exactly one domain is required"),
                &uri,
            )
        })?
        .to_owned();
    let snapshot = state
        .store
        .read_snapshot()
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let owned: Vec<String> = snapshot
        .domains
        .iter()
        .filter(|d| d.account_id == acc.account.id)
        .map(|d| d.name.clone())
        .collect();
    let local = snapshot
        .zones
        .iter()
        .find(|z| z.name == domain)
        .map(|z| z.records.as_slice());
    let out = crate::cloudflare::zone(
        &state.executor,
        state.store.root_dir(),
        &owned,
        &domain,
        local,
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

async fn account_cloudflare_purge_handler(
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
        "cloudflare.purge",
    )
    .await?;
    let body: serde_json::Value = parse_json_body(&body, &uri)?;
    let domain = body
        .get("domain")
        .and_then(serde_json::Value::as_str)
        .filter(|_| body.as_object().is_some_and(|o| o.len() == 1))
        .ok_or_else(|| {
            RouteError::from_err(
                xpanel_err(ErrorCode::Validation, "exactly one domain is required"),
                &uri,
            )
        })?;
    let owned = account_domain_names(&state, &acc, &uri)?;
    let out = crate::cloudflare::purge(&state.executor, state.store.root_dir(), &owned, domain)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

/// The record of a site just created with "add a record automatically"; the answer says what was
/// written or why nothing was.
async fn account_cloudflare_site_record_handler(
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
        "cloudflare.site_record",
    )
    .await?;
    let is_root = require_caller(&state, peer.as_deref(), &headers, &uri)
        .await?
        .role
        == crate::peer_auth::CallerRole::Root;
    let body: serde_json::Value = parse_json_body(&body, &uri)?;
    let domain = body
        .get("domain")
        .and_then(serde_json::Value::as_str)
        .filter(|_| body.as_object().is_some_and(|o| o.len() == 1))
        .ok_or_else(|| {
            RouteError::from_err(
                xpanel_err(ErrorCode::Validation, "exactly one domain is required"),
                &uri,
            )
        })?;
    let snapshot = state
        .store
        .read_snapshot()
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let site = snapshot
        .domains
        .iter()
        .find(|d| d.account_id == acc.account.id && d.name == domain)
        .ok_or_else(|| {
            RouteError::from_err(xpanel_err(ErrorCode::NotFound, "domain not found"), &uri)
        })?;
    let ipv4 = site
        .ipv4
        .clone()
        .unwrap_or_else(|| acc.account.ipv4.clone());
    let policy = crate::host_security_tools::read_tool_state(&state, "auto-dns")
        .map_err(|e| RouteError::from_err(e, &uri))?
        .unwrap_or_else(|| serde_json::json!({ "enabled": false }));
    let owned = account_domain_names(&state, &acc, &uri)?;
    let out = crate::cloudflare::publish_site_record(
        &state.executor,
        state.store.root_dir(),
        &policy,
        &owned,
        domain,
        Some(&ipv4),
        is_root,
    )
    .await;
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
    let logins = ftp_logins(&state, &acc, &uri)?;
    let executor = state.executor.clone();
    let run = |argv: Vec<String>| {
        let executor = executor.clone();
        async move { executor.run_command(&argv).await }
    };
    let present = std::path::Path::new(crate::ftp_sessions::FTP_WHO).exists();
    let view = crate::ftp_sessions::read(&run, present, &logins, &now_iso_millis_utc()).await;
    Ok(json_no_store(StatusCode::OK, &view))
}

/// The account's FTP logins: the names of its FTP service users and its domains' anonymous logins.
fn ftp_logins(
    state: &AgentAppState,
    acc: &AccountRecord,
    uri: &Uri,
) -> RouteResult<std::collections::BTreeSet<String>> {
    let names: Vec<String> = state
        .store
        .list_service_users(&acc.account.id)
        .map_err(|e| RouteError::from_err(e, uri))?
        .into_iter()
        .filter(|u| u.services.ftp)
        .flat_map(|u| std::iter::once(u.login).chain(u.ftp_login))
        .collect();
    let domains: Vec<String> = state
        .store
        .list_domains(Some(&acc.account.id))
        .map_err(|e| RouteError::from_err(e, uri))?
        .into_iter()
        .map(|d| d.name)
        .collect();
    Ok(crate::ftp_sessions::account_logins(&names, &domains))
}

async fn account_ftp_disconnect_handler(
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
    let (_, acc) = owner_tool(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "ftp.disconnect",
    )
    .await?;
    let target = crate::ftp_sessions::parse_target(&parse_json_value(&body, &uri)?)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let logins = ftp_logins(&state, &acc, &uri)?;
    let executor = state.executor.clone();
    let run = |argv: Vec<String>| {
        let executor = executor.clone();
        async move { executor.run_command(&argv).await }
    };
    let present = std::path::Path::new(crate::ftp_sessions::FTP_WHO).exists();
    let uid = acc.account.uid;
    let signal = |pid| crate::ftp_sessions::terminate(pid, uid);
    let out = crate::ftp_sessions::disconnect(&run, &signal, present, &logins, target)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn account_ftp_monthly_report_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
    Query(query): Query<std::collections::HashMap<String, String>>,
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
    let logins = ftp_logins(&state, &acc, &uri)?;
    let month = query.get("month").map(String::as_str);
    let report = crate::ftp_log::monthly_report(&logins, &acc.account.created_at, month)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &report))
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
    let observed = now_iso_millis_utc();
    let listed = crate::log_rotation::list_account_archives(&acc);
    let archives: Vec<serde_json::Value> = listed
        .iter()
        .flatten()
        .map(|(name, day, size, mtime)| {
            serde_json::json!({
                "name": name,
                "site": crate::log_rotation::parse_archive_name(name).map(|p| p.0),
                "day": day,
                "sizeBytes": size,
                "mtime": crate::schedulers::iso(
                    time::OffsetDateTime::from_unix_timestamp(*mtime)
                        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH)
                ),
            })
        })
        .collect();
    let paths = crate::log_rotation::RotationPaths::host(state.store.root_dir());
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({
            "context": { "accountId": acc.account.id, "username": acc.account.username },
            // No ~/logs yet is an empty archive; a ~/logs that is not the account's own is unavailable.
            "available": listed.is_some()
                || fs::symlink_metadata(std::path::Path::new(&acc.account.home).join("logs")).is_err(),
            "archives": archives,
            "pending": crate::log_rotation::held_pending(&paths, &acc.account.username),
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
    let bytes = crate::log_rotation::read_account_archive(&acc, &archive, MAX_AGENT_BODY_BYTES)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(raw_response(
        StatusCode::OK,
        "application/octet-stream",
        bytes,
    ))
}

/// The newest `max` bytes of the access or error log of the account's site serving `domain_id`;
/// a domain of another account is not found.
fn account_site_log(
    state: &AgentAppState,
    acc: &AccountRecord,
    domain_id: &str,
    error: bool,
    max: u64,
) -> xpanel_core::Result<(crate::log_security::SiteLog, crate::log_security::LogTail)> {
    let snapshot = state.store.read_snapshot()?;
    let log = crate::log_security::site_log(&snapshot, domain_id, error)?;
    if log.username != acc.account.username {
        return Err(crate::error::xpanel_err(
            xpanel_core::ErrorCode::NotFound,
            "domain not found",
        ));
    }
    let tail = crate::log_security::read_tail(std::path::Path::new(&log.path), &log.site, max)?;
    Ok((log, tail))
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
    let (log, tail) = account_site_log(
        &state,
        &acc,
        &domain_id,
        false,
        crate::account_views::LOG_VIEW_MAX_BYTES,
    )
    .map_err(|e| RouteError::from_err(e, &uri))?;
    let payload = crate::account_views::build_account_log_view(
        &state.store,
        &acc,
        &domain_id,
        "access",
        &log.site,
        &tail,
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
    let (_, tail) = account_site_log(
        &state,
        &acc,
        &domain_id,
        false,
        crate::executor::MAX_READ_FILE_BYTES as u64,
    )
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(raw_response(
        StatusCode::OK,
        "text/plain; charset=utf-8",
        tail.text.into_bytes(),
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
    let (log, tail) = account_site_log(
        &state,
        &acc,
        &domain_id,
        true,
        crate::account_views::LOG_VIEW_MAX_BYTES,
    )
    .map_err(|e| RouteError::from_err(e, &uri))?;
    let payload = crate::account_views::build_account_log_view(
        &state.store,
        &acc,
        &domain_id,
        "error",
        &log.site,
        &tail,
    );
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
    let payload = crate::account_database_insights::view(&state, &acc)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &payload))
}

async fn account_slow_queries_handler(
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
    let payload = crate::db_use::account_slow_queries(&state, &acc.account.username)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &payload))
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
    // A rename asks every account's databases for the new name; each step finds its own database
    // among the account's.
    let dbs = if uri.path().ends_with("/rename") {
        state.store.read_snapshot().map(|snap| snap.databases)
    } else {
        state.store.list_databases(&acc.account.id)
    }
    .map_err(|e| RouteError::from_err(e, &uri))?;
    let path = uri.path().to_string();
    // REPAIR TABLE and renames outlast the default route timeout.
    with_route_timeout(state.route_timeout_ms.max(290_000), path, async move {
        let field = |k: &str| {
            payload
                .get(k)
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let report = if uri.path().ends_with("/rename") {
            let from = field("from");
            match hold_databases(&acc, std::slice::from_ref(&from)) {
                Ok(_slot) => {
                    crate::mariadb_ops::rename_database(&acc, &dbs, &from, &field("to")).await
                }
                Err(e) => Err(e),
            }
        } else if uri.path().ends_with("/charset") {
            crate::mariadb_ops::set_charset(
                &state.executor,
                &acc,
                &dbs,
                &field("database"),
                &field("charset"),
                &field("collation"),
            )
            .await
        } else {
            crate::mariadb_ops::maintenance(
                &state.executor,
                &acc,
                &dbs,
                &field("database"),
                &field("operation"),
            )
            .await
        }
        .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &report))
    })
    .await
}

async fn account_email_disk_usage_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
    Query(query): Query<BTreeMap<String, String>>,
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
    let out = crate::mail_maintenance::account_disk_usage(
        &state.executor,
        &state.store,
        &username,
        query.get("mailbox").map(String::as_str),
        None,
    )
    .await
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
    let out = crate::mail_maintenance::account_disk_usage(
        &state.executor,
        &state.store,
        &username,
        None,
        Some(&payload),
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn account_email_connect_devices_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, kind)): Path<(String, String)>,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "email.connect",
    )
    .await?;
    let mailbox = query.get("mailbox").map(String::as_str);
    let fail = |e| RouteError::from_err(e, &uri);
    let ctx = resolve_mailbox_context(
        &state.store,
        &serde_json::json!({}),
        Some(&username),
        mailbox,
    )
    .map_err(fail)?;
    let host = crate::mail_ops::client_host_of(&state.store, &ctx).map_err(fail)?;
    let (kind, file) = if kind.contains("autoconfig") {
        (
            "application/xml; charset=utf-8",
            xpanel_os::web::render_autoconfig_xml(&ctx.domain, &host).map_err(fail)?,
        )
    } else {
        (
            "application/x-apple-aspen-config",
            render_mobileconfig_xml(&ctx.domain, &ctx.email, &host),
        )
    };
    Ok(raw_response(StatusCode::OK, kind, file.into_bytes()))
}

async fn account_dav_mobileconfig_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
    Query(query): Query<std::collections::HashMap<String, String>>,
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
    let principal = query.get("principal").map_or("main", String::as_str);
    let profile = crate::mail_ops::account_dav_mobileconfig(&state.store, &acc, principal)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(raw_response(
        StatusCode::OK,
        "application/x-apple-aspen-config",
        profile.into_bytes(),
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
    let client_host = || {
        crate::mail_ops::client_host_of(&state.store, &ctx)
            .map_err(|e| RouteError::from_err(e, &uri))
    };
    if rest.starts_with("connect-devices/autoconfig.xml") {
        return Ok(raw_response(
            StatusCode::OK,
            "application/xml; charset=utf-8",
            xpanel_os::web::render_autoconfig_xml(&ctx.domain, &client_host()?)
                .map_err(|e| RouteError::from_err(e, &uri))?
                .into_bytes(),
        ));
    }
    if rest == "dav-config/apple.mobileconfig" {
        let profile = crate::mail_ops::mailbox_dav_mobileconfig(&state.store, &ctx)
            .map_err(|e| RouteError::from_err(e, &uri))?;
        return Ok(raw_response(
            StatusCode::OK,
            "application/x-apple-aspen-config",
            profile.into_bytes(),
        ));
    }
    if rest == "connect-devices/apple.mobileconfig" {
        return Ok(raw_response(
            StatusCode::OK,
            "application/x-apple-aspen-config",
            render_mobileconfig_xml(&ctx.domain, &ctx.email, &client_host()?).into_bytes(),
        ));
    }
    if let Some(address) = rest.strip_prefix("attachment-download/") {
        let folder = uri.query().and_then(|q| {
            url::form_urlencoded::parse(q.as_bytes())
                .find(|(key, _)| key == "folder")
                .map(|(_, value)| value.into_owned())
        });
        let dovecot = crate::mail_messages::Dovecot::new(&state.executor, &ctx);
        let (name, file) = crate::mail_messages::attachment(&dovecot, address, folder.as_deref())
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        let mut answer = raw_response(StatusCode::OK, "application/octet-stream", file);
        let disposition = HeaderValue::from_str(&crate::share_links::attachment(&name))
            .unwrap_or_else(|_| HeaderValue::from_static("attachment"));
        answer
            .headers_mut()
            .insert(header::CONTENT_DISPOSITION, disposition);
        return Ok(answer);
    }
    if let Some(cal) = rest.strip_prefix("calendars/") {
        let (id, kind) = cal.split_once('/').unwrap_or((cal, ""));
        let out = crate::mail_calendar::handle(
            &state.store,
            &ctx,
            "webmail.calendars.export",
            &serde_json::json!({ "id": id }),
        )
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
        return Ok(match kind {
            "export" => json_no_store(StatusCode::OK, &out),
            "ics" => raw_response(
                StatusCode::OK,
                "text/calendar; charset=utf-8",
                out["ics"].as_str().unwrap_or_default().as_bytes().to_vec(),
            ),
            _ => {
                return Err(RouteError::from_err(
                    xpanel_err(ErrorCode::NotFound, "Webmail artifact not found"),
                    &uri,
                ));
            }
        });
    }
    Err(RouteError::from_err(
        xpanel_err(ErrorCode::NotFound, "Webmail artifact not found"),
        &uri,
    ))
}

/// What the index offers this account, the sites that can hold it, and what is installed.
async fn account_applications_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let (_, acc) = owner_or_root(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        crate::wordpress::FEATURE,
    )
    .await?;
    let view = crate::site_applications::list(&state, &acc)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &view))
}

/// Checks one change of an application and runs it as a job.
async fn account_applications_jobs_handler(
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
    let (caller, acc) = owner_or_root(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        crate::wordpress::FEATURE,
    )
    .await?;
    let disk = account_disk_limit(&state, &acc);
    let parsed = parse_json_value(&body, &uri)?;
    let started = crate::site_applications::start(state.clone(), acc, caller, disk, &parsed)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::ACCEPTED, &started))
}

/// Whether git is installed; repositories and their releases are the API's saved state.
async fn account_git_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ =
        require_account_or_mailbox_scope(&state, peer.as_deref(), &headers, &uri, &username, "git")
            .await?;
    let available = std::path::Path::new(crate::account_git::GIT_BIN).exists();
    Ok(json_no_store(
        StatusCode::OK,
        &serde_json::json!({ "available": available }),
    ))
}

/// One repository operation, run as the account and answered with the repository read back.
async fn account_git_operate_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc =
        require_account_or_mailbox_scope(&state, peer.as_deref(), &headers, &uri, &username, "git")
            .await?;
    let body = parse_json_value(&body, &uri)?;
    let own = state
        .store
        .read_snapshot()
        .map(|s| crate::account_git::own_addresses(&s))
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let out = crate::account_git::operate(&acc, &own, &body)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn account_git_view_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
    Query(query): Query<std::collections::BTreeMap<String, String>>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc =
        require_account_or_mailbox_scope(&state, peer.as_deref(), &headers, &uri, &username, "git")
            .await?;
    let out = crate::account_git::view(&acc, &query)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn account_images_handler(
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
        "images",
    )
    .await?;
    let parsed = (method == Method::POST)
        .then(|| parse_json_body(&body, &uri))
        .transpose()?;
    let out = crate::account_software::images(&state, &acc, parsed.as_ref())
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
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
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "network_tools",
    )
    .await?;
    let payload = parse_json_value(&body, &uri)?;
    let out = crate::network_tools::run(&state.executor, &acc.account.id, &tool, &payload)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

async fn account_packages_handler(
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
        "packages",
    )
    .await?;
    let parsed = (method == Method::POST)
        .then(|| parse_json_body(&body, &uri))
        .transpose()?;
    let out = crate::account_software::pear_packages(&state, &acc, parsed.as_ref())
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn account_php_slow_log_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_or_mailbox_scope(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "php.slow_log",
    )
    .await?;
    let st = state.clone();
    let payload = run_blocking(&uri, move || {
        crate::php_slow_log::view(&st, &acc, query.get("domainId").map(String::as_str))
    })
    .await?;
    Ok(json_no_store(StatusCode::OK, &payload))
}

async fn account_composer_handler(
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
        "composer",
    )
    .await?;
    let owner = Some(acc.account.username.as_str());
    let (status, out) = if method == Method::GET {
        crate::host_composer::workspace(&state, owner, uri.query())
            .await
            .map(|view| (StatusCode::OK, view))
    } else {
        let caller = require_caller(&state, peer.as_deref(), &headers, &uri).await?;
        let parsed: serde_json::Value = parse_json_body(&body, &uri)?;
        crate::host_composer::job(&state, owner, "run", &parsed, &caller.actor).await
    }
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(status, &out))
}

async fn account_perl_modules_handler(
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
        "perl",
    )
    .await?;
    let parsed = (method == Method::POST)
        .then(|| parse_json_body(&body, &uri))
        .transpose()?;
    let (status, out) = crate::account_software::perl_modules(&state, &acc, parsed.as_ref())
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(status, &out))
}

async fn account_perl_modules_log_handler(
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
        "perl.log",
    )
    .await?;
    let out = crate::account_software::perl_log(&state, &acc)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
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
    let words = url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
        .find_map(|(k, v)| (k == "q").then(|| v.into_owned()))
        .unwrap_or_default();
    let out = crate::account_software::perl_search(&words)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn account_pgp_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    method: Method,
    Path(username): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    use crate::account_pgp::{Request, parse_request, run_for_account};
    let _permit = acquire_inflight(&state, &uri).await?;
    let (caller, acc) =
        owner_tool(&state, peer.as_deref(), &headers, &uri, &username, "pgp").await?;
    if method == Method::GET {
        let out = run_for_account(&state, &acc, Request::Read)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        return Ok(json_no_store(StatusCode::OK, &out));
    }
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let request = parse_request(method.as_str(), &parse_json_value(&body, &uri)?)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let out = run_for_account(&state, &acc, request)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let recorded = state
        .db
        .append_audit(xpanel_db::NewAuditEntry {
            actor: caller.actor.clone(),
            action: format!(
                "account.pgp.{}",
                out["application"]["status"].as_str().unwrap_or("changed")
            ),
            target: format!("account:{}", acc.account.username),
            detail: std::collections::BTreeMap::from([(
                "fingerprint".to_owned(),
                out["application"]["fingerprint"].clone(),
            )]),
            outcome: xpanel_core::AuditOutcome::Ok,
            principal_id: Some(caller.principal_id.clone()),
            ip: None,
        })
        .await;
    if recorded.is_err() {
        let mut e = xpanel_err(
            ErrorCode::ServiceUnavailable,
            "the OpenPGP change was made, but its audit record could not be written",
        );
        e.detail
            .insert("stateChanged".to_owned(), serde_json::json!(true));
        return Err(RouteError::from_err(e, &uri));
    }
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn account_pgp_public_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, fingerprint)): Path<(String, String)>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let (_, acc) = owner_tool(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "pgp.public",
    )
    .await?;
    if !crate::account_pgp::is_fingerprint(&fingerprint) {
        return Err(RouteError::from_err(
            xpanel_err(ErrorCode::Validation, "invalid OpenPGP fingerprint"),
            &uri,
        ));
    }
    let request = crate::account_pgp::Request::Export { fingerprint };
    let out = crate::account_pgp::run_for_account(&state, &acc, request)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn account_runtime_handler(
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
        "runtime",
    )
    .await?;
    if method == Method::GET {
        let payload = crate::account_runtime::account_view(&state, &acc)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        return Ok(json_response(StatusCode::OK, &payload));
    }
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let caller = require_caller(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    let (status, out) = crate::account_runtime::mutate(&state, &acc, &caller.actor, &parsed, false)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(
        StatusCode::from_u16(status).unwrap_or(StatusCode::OK),
        &out,
    ))
}

async fn account_runtime_log_handler(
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
        "runtime.log",
    )
    .await?;
    let out = crate::account_runtime::app_log(&state, &acc, uri.query())
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

async fn account_site_publisher_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, domain_id)): Path<(String, String)>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let (_, acc) = owner_tool(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "site_publisher",
    )
    .await?;
    let out = site_publisher(&state, &acc, &domain_id, "read", &serde_json::json!({}))
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn account_site_publisher_action_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, domain_id, action)): Path<(String, String, String)>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if !matches!(action.as_str(), "preview" | "publish" | "rollback") {
        return Err(RouteError::from_err(
            xpanel_err(ErrorCode::NotFound, "site publisher action not found"),
            &uri,
        ));
    }
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let (caller, acc) = owner_tool(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "site_publisher",
    )
    .await?;
    let body = parse_json_value(&body, &uri)?;
    let out = site_publisher(&state, &acc, &domain_id, &action, &body)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    if action != "preview" {
        let recorded = state
            .db
            .append_audit(xpanel_db::NewAuditEntry {
                actor: caller.actor.clone(),
                action: format!("domain.site_publisher.{action}"),
                target: format!(
                    "domain:{}",
                    out["context"]["domainName"].as_str().unwrap_or_default()
                ),
                detail: std::collections::BTreeMap::from([
                    ("file".to_owned(), serde_json::json!("index.html")),
                    ("revision".to_owned(), out["revision"].clone()),
                ]),
                outcome: xpanel_core::AuditOutcome::Ok,
                principal_id: Some(caller.principal_id.clone()),
                ip: None,
            })
            .await;
        if recorded.is_err() {
            let mut e = xpanel_err(
                ErrorCode::ServiceUnavailable,
                "the site was changed, but its audit record could not be written",
            );
            e.detail
                .insert("stateChanged".to_owned(), serde_json::json!(true));
            return Err(RouteError::from_err(e, &uri));
        }
    }
    Ok(json_no_store(StatusCode::OK, &out))
}

/// One Site Publisher step for an owned domain: the files through the confined helper as the
/// account, the publication journal root-owned under the state root.
async fn site_publisher(
    state: &AgentAppState,
    acc: &AccountRecord,
    domain_id: &str,
    action: &str,
    body: &serde_json::Value,
) -> xpanel_core::Result<serde_json::Value> {
    use crate::site_publisher as sp;
    if action == "preview" {
        let (html, hash) = sp::render(&sp::parse_draft(body)?);
        return Ok(serde_json::json!({ "html": html, "hash": hash }));
    }
    let domains = state.store.list_domains(Some(&acc.account.id))?;
    let target = sp::target(acc, domain_id, &domains)?;
    let runner = state.file_runner.as_ref().ok_or_else(|| {
        crate::error::host_gated("the confined account file helper is not installed on this server")
    })?;
    let plan = state.store.get_plan(&acc.account.plan_id)?.ok_or_else(|| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            "the account plan is unavailable",
        )
    })?;
    let files = crate::staging::ConfinedStagingFiles {
        runner,
        account: acc,
        disk_quota_mb: acc.effective_resources(&plan).disk_mb,
    };
    let journal_path = state
        .store
        .root_dir()
        .join("server/site-publisher")
        .join(&acc.account.id)
        .join(format!("{}.json", target.domain_id));
    let journal: Option<sp::Journal> = crate::state_store::read_json_if_exists(&journal_path)?;
    let journal = journal.filter(|j| j.domain_id == target.domain_id && j.path == target.path);
    let (view, next) = match action {
        "publish" => sp::publish(&files, &target, journal.as_ref(), body, &now_iso_utc()).await?,
        "rollback" => sp::rollback(&files, &target, journal.as_ref(), body).await?,
        _ => return sp::read(&files, &target, journal.as_ref()).await,
    };
    if crate::state_store::atomic_write_json(&journal_path, &next, 0o600).is_err() {
        let mut e = xpanel_err(
            ErrorCode::ServiceUnavailable,
            "the site was changed, but its recovery record could not be saved; the replaced files are in the account trash",
        );
        e.detail
            .insert("stateChanged".to_owned(), serde_json::json!(true));
        return Err(e);
    }
    Ok(view)
}

async fn account_virus_scan_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    method: Method,
    Path(username): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let (caller, acc) = owner_tool(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "virus_scan",
    )
    .await?;
    let out = if method == Method::POST {
        if let Some(fenced) = check_lifecycle_fence(&state) {
            return Ok(fenced);
        }
        let parsed = parse_json_value(&body, &uri)?;
        crate::antivirus::account_scan(&state, &acc, &parsed, &caller.actor).await
    } else {
        crate::antivirus::account_read(&state, &acc, None).await
    }
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

/// An owner tool: the signed-in owner of an active account, or root acting for it.
async fn owner_tool(
    state: &AgentAppState,
    peer: Option<&VerifiedRequestPeer>,
    headers: &HeaderMap,
    uri: &Uri,
    username: &str,
    op_name: &str,
) -> RouteResult<(AgentCallerIdentity, AccountRecord)> {
    let caller = require_caller(state, peer, headers, uri).await?;
    let acc = resolve_account_by_username(state, username, uri)?;
    assert_account_caller(&caller, &acc, state.db.as_ref(), op_name)
        .await
        .map_err(|e| RouteError::from_err(e, uri))?;
    if !crate::ports::is_account_home(&acc.account.home, &acc.account.username) {
        return Err(RouteError::from_err(
            xpanel_err(ErrorCode::Validation, "invalid account home directory"),
            uri,
        ));
    }
    Ok((caller, acc))
}

async fn account_web_stats_handler(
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
        "web_stats",
    )
    .await?;
    let snapshot = state
        .store
        .read_snapshot()
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let out = crate::web_stats::account_view(
        &crate::web_stats::StatsPaths::host(),
        state.store.root_dir(),
        &snapshot,
        &acc,
        &crate::web_stats::Engines::installed(),
        uri.query().unwrap_or(""),
        time::OffsetDateTime::now_utc(),
    )
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

/// One generated Webalizer page or image, read as the account: root never opens a path inside
/// the account's home.
async fn account_web_stats_file_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, scheme, domain, file)): Path<(String, String, String, String)>,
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
    let snapshot = state
        .store
        .read_snapshot()
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let bytes = crate::web_stats::webalizer_file(
        &crate::web_stats::LinuxStatsHost,
        &snapshot,
        &acc,
        &scheme,
        &domain,
        &file,
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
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
    let out = if op.starts_with("webmail.search_index.") {
        // a rebuild is a durable job, which needs the agent's job store
        crate::mail_maintenance::search_index(
            state.executor.clone(),
            state.db.clone(),
            &state.store,
            &op,
            &payload,
        )
        .await
    } else if op.starts_with("webmail.pull.") {
        crate::mail_pull::handle(&state, &op, &payload).await
    } else if op == "webmail.boxtrapper.update" {
        if let Some(fenced) = check_lifecycle_fence(&state) {
            return Ok(fenced);
        }
        save_boxtrapper(&state, &payload).await
    } else if op == "mailbox.forget" {
        match state.file_runner.as_deref() {
            Some(runner) => crate::mail_ops::forget_mailbox(runner, &state.store, &payload).await,
            None => Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                "Confined account file helper is unavailable on this host",
            )),
        }
    } else {
        dispatch_mailbox_op(&state.executor, &state.store, &op, &payload).await
    }
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

/// Saves a mailbox's BoxTrapper settings and applies them; settings the host does not take go back.
async fn save_boxtrapper(
    state: &AgentAppState,
    payload: &serde_json::Value,
) -> xpanel_core::Result<serde_json::Value> {
    let (record, account) = crate::mail_ops::boxtrapper_record(&state.store, payload)?;
    let previous = match std::fs::read(&record) {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => {
            return Err(xpanel_err(
                ErrorCode::ServiceUnavailable,
                "the saved BoxTrapper settings could not be read",
            ));
        }
    };
    let op = "webmail.boxtrapper.update";
    let saved = dispatch_mailbox_op(&state.executor, &state.store, op, payload).await?;
    if saved["stateChanged"] != true {
        return Ok(saved);
    }
    let apply = || {
        state.reconciler.reconcile_async(
            false,
            &account.account.username,
            LiveEventScope {
                account_id: Some(account.account.id.clone()),
                reseller_id: account.account.owner_id.clone(),
            },
        )
    };
    let failure = match apply().await {
        Ok(_) => {
            let op = "webmail.boxtrapper.read";
            let mut view = dispatch_mailbox_op(&state.executor, &state.store, op, payload).await?;
            view["stateChanged"] = serde_json::json!(true);
            return Ok(view);
        }
        Err(e) => e,
    };
    let restored = match previous {
        Some(bytes) => crate::state_store::atomic_write_bytes(&record, &bytes, 0o640).is_ok(),
        None => std::fs::remove_file(&record).is_ok(),
    };
    if !restored {
        return Err(xpanel_err(
            ErrorCode::ServiceUnavailable,
            "the earlier BoxTrapper settings could not be restored",
        ));
    }
    apply().await?;
    Err(failure)
}

/// The dyndns2 update the API forwards: its credentials, query and client address as JSON.
async fn nic_update_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = verify_service(&state, peer.as_deref(), &headers, &uri).await?;
    let req: crate::dynamic_dns::NicRequest = parse_json_body(&body, &uri)?;
    let store = crate::autossl::open_store(&state);
    let done = crate::dynamic_dns::update(
        &store,
        &crate::dynamic_dns::AgentNicHost(&state),
        &crate::dynamic_dns::NIC_GUARD,
        &req,
        time::OffsetDateTime::now_utc(),
    )
    .await;
    let mut resp = raw_response(
        StatusCode::from_u16(done.status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
        "text/plain; charset=utf-8",
        format!("{}\n", done.text).into_bytes(),
    );
    let h = resp.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if done.status == 401 {
        h.insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Basic realm=\"Dynamic DNS\""),
        );
    }
    Ok(resp)
}

/// The public unsubscribe page, which the API forwards with the token and the reader's
/// language; the signed token is the only credential.
async fn mail_unsubscribe_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    method: Method,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = verify_service(&state, peer.as_deref(), &headers, &uri).await?;
    let store = crate::autossl::open_store(&state);
    let post = method == Method::POST;
    let query = uri.query().unwrap_or("").to_owned();
    let (status, page) = tokio::task::spawn_blocking(move || {
        crate::mail_marketing::unsubscribe(&store, post, &query)
    })
    .await
    .unwrap_or((503, String::new()));
    let mut resp = raw_response(
        StatusCode::from_u16(status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
        "text/html; charset=utf-8",
        page.into_bytes(),
    );
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(xpanel_os::pages::PAGE_CSP),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Ok(resp)
}

/// Before a campaign starts or a flow turns on: the host can send campaign mail.
async fn host_mail_marketing_prepare_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let res = crate::mail_marketing::prepare(&crate::autossl::open_store(&state))
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &res))
}

/// Server dynamic DNS records: list and create.
async fn host_ddns_records_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let body = parse_json_value(&body, &uri)?;
    let server_dir = state.store.root_dir().join(xpanel_state::paths::SERVER_DIR);
    let out = crate::ddns::records(&server_dir, method.as_str(), None, &body)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

/// One server dynamic DNS record: update (an empty secret keeps the saved one) and delete.
async fn host_ddns_record_handler(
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
    let body = parse_json_value(&body, &uri)?;
    let server_dir = state.store.root_dir().join(xpanel_state::paths::SERVER_DIR);
    let out = crate::ddns::records(&server_dir, method.as_str(), Some(&id), &body)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

async fn host_ddns_settings_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    method: Method,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let body = parse_json_value(&body, &uri)?;
    let server_dir = state.store.root_dir().join(xpanel_state::paths::SERVER_DIR);
    let out = crate::ddns::settings(&server_dir, method.as_str(), &body)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

/// Runs a dynamic DNS cycle now and returns its status (null when no record is saved).
async fn host_ddns_check_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let status = crate::ddns::tick(&state, true)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(
        StatusCode::OK,
        &serde_json::json!({ "status": status }),
    ))
}

/// Root only: the file steps of an addon domain conversion (`copy` or `cleanup`).
async fn transfers_convert_addon_files_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(op): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let fail = |e| RouteError::from_err(e, &uri);
    let invalid = |m: &str| {
        let mut e = xpanel_err(ErrorCode::Validation, m);
        e.detail
            .insert("stateChanged".to_owned(), serde_json::Value::Bool(false));
        RouteError::from_err(e, &uri)
    };
    let body: serde_json::Map<String, serde_json::Value> = parse_json_body(&body, &uri)?;
    let text = |k: &str| {
        body.get(k)
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let mut keys: Vec<&str> = body.keys().map(String::as_str).collect();
    keys.sort_unstable();
    let out = match op.as_str() {
        "copy" if keys == ["items", "source", "target"] => {
            let source = resolve_account_by_username(&state, &text("source"), &uri)?;
            let target = resolve_account_by_username(&state, &text("target"), &uri)?;
            let items = body["items"]
                .as_array()
                .ok_or_else(|| invalid("copy items are required"))?
                .iter()
                .map(|i| {
                    match (
                        i["from"].as_str(),
                        i["to"].as_str(),
                        i.as_object().map(|o| o.len()),
                    ) {
                        (Some(from), Some(to), Some(2)) => Ok((from.to_owned(), to.to_owned())),
                        _ => Err(invalid("each copy item is { from, to }")),
                    }
                })
                .collect::<RouteResult<Vec<_>>>()?;
            crate::addon_files::copy(&state.executor, &source, &target, &items)
                .await
                .map_err(fail)?
        }
        "cleanup" if keys == ["paths", "source"] => {
            let source = resolve_account_by_username(&state, &text("source"), &uri)?;
            let paths = body["paths"]
                .as_array()
                .ok_or_else(|| invalid("a bounded path list is required"))?
                .iter()
                .map(|p| {
                    p.as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| invalid("each path is a string"))
                })
                .collect::<RouteResult<Vec<_>>>()?;
            let runner = state.file_runner.as_ref().ok_or_else(|| {
                fail(xpanel_err(
                    ErrorCode::PreconditionFailed,
                    "Confined account file helper is unavailable on this host",
                ))
            })?;
            let quota = state
                .store
                .get_plan(&source.account.plan_id)
                .ok()
                .flatten()
                .map(|p| source.effective_resources(&p).disk_mb)
                .unwrap_or(Limit::Unlimited);
            crate::addon_files::cleanup(runner, &source, quota, &paths)
                .await
                .map_err(fail)?
        }
        "copy" | "cleanup" => return Err(invalid("unsupported addon conversion file request")),
        _ => return Err(fail(xpanel_err(ErrorCode::NotFound, "not found"))),
    };
    Ok(json_response(StatusCode::OK, &out))
}

async fn transfers_ssh_key_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let out = crate::cpanel_fetch::transfer_key(&state.executor)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

/// What the read job of an import found: its plan, for the API alone.
async fn transfers_cpanel_read_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let read = crate::cpanel_import::take_read(&id).map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &read))
}

/// What the last restore or sync of an import did, whole, for the API alone.
async fn transfers_cpanel_done_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    uuid_path(&id, &uri)?;
    let done = crate::cpanel_import::done(state.store.root_dir(), &id)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &done))
}

/// Reads an uploaded or fetched cPanel archive into its import plan as a
/// `restore.cpanel-import.inspect` job (`202 {"job": …}`); nothing is written, and the plan waits
/// at the same path for the API.
async fn transfers_cpanel_inspect_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let permit = acquire_inflight(&state, &uri).await?;
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    let spec = crate::job_progress::JobSpec {
        kind: "restore.cpanel-import.inspect",
        account_id: None,
        actor: caller.actor,
        summary: "Read an account archive for its review".to_owned(),
        steps: crate::cpanel_import::INSPECT_STEPS,
        cancellable: false,
    };
    let work = {
        let state = state.clone();
        async move {
            let server =
                crate::cpanel_import::ServerNames::read(&state.store, &state.executor).await?;
            let root = state.store.root_dir().to_path_buf();
            let import = id.clone();
            let executor = state.executor.clone();
            let archive = crate::job_progress::blocking(move || {
                let runtime = tokio::runtime::Handle::current();
                let limit = crate::cpanel_import::mail_route::LIMIT;
                let ask = |questions: &[(String, &'static str)]| {
                    runtime.block_on(crate::network_tools::look_up_all(
                        &executor, questions, limit,
                    ))
                };
                crate::cpanel_import::inspect_job(&root, &id, &parsed, &server, &ask)
            })
            .await
            .map_err(|_| {
                xpanel_err(ErrorCode::ServiceUnavailable, "the archive reader stopped")
            })??;
            crate::cpanel_import::note_signed_domains(&state.executor, &import).await;
            Ok(archive)
        }
    };
    start_job(&state, permit, spec, &uri, work).await
}

/// What each DNS cluster member last did, and the key this server presents to members.
async fn dns_cluster_view_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let store = crate::autossl::open_store(&state);
    let pin = crate::dns_cluster::local_pin(&state.executor).await;
    Ok(json_response(
        StatusCode::OK,
        &crate::dns_cluster::view(&store, pin),
    ))
}

/// DNS cluster passes with the member tokens the panel unsealed for this request, and the
/// calls other members make here (`peer`, after the panel matched their token and address).
async fn dns_cluster_op_handler(
    State(state): State<Arc<AgentAppState>>,
    Path(op): Path<String>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    let store = crate::autossl::open_store(&state);
    let host = crate::dns_cluster::AgentClusterHost(&state);
    if op == "peer" {
        let _ = verify_service(&state, peer.as_deref(), &headers, &uri).await?;
        let (status, answer) = crate::dns_cluster::peer(&store, &host, &parsed).await;
        return Ok(json_response(
            StatusCode::from_u16(status).unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
            &answer,
        ));
    }
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let _one = match op.as_str() {
        "sync" | "reset" => Some(
            crate::dns_cluster::Exclusive::enter().map_err(|e| RouteError::from_err(e, &uri))?,
        ),
        _ => None,
    };
    let out = match op.as_str() {
        "hello" => crate::dns_cluster::hello(&host, &parsed).await,
        "sync" => crate::dns_cluster::sync(&store, &host, &parsed).await,
        "reset" => crate::dns_cluster::reset(&store, &host, &parsed).await,
        _ => Err(xpanel_err(
            ErrorCode::NotFound,
            "unknown DNS cluster operation",
        )),
    }
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

/// Calls one transfer source route of another xPanel server with the token the panel unsealed.
async fn transfers_source_call_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    let out = crate::transfer_source::call(&parsed)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

/// What a moved site answers here and where its name points now, for the transfer check.
async fn transfers_site_probe_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    let out = crate::transfer_source::site_probe(&parsed)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

/// Calls one peer route of a linked node over its pinned certificate, with the token the panel
/// unsealed for this request.
async fn nodes_call_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    // The API reaches a peer for itself, never for a signed-in caller; the service check is
    // the boundary, as for the certificate read.
    let _ = verify_service(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    let out = crate::transfer_source::node_call(&parsed)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

/// The certificate a node presents, read without sending it anything.
async fn nodes_observe_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    // The API reaches a peer for itself, never for a signed-in caller; the service check is
    // the boundary, as for the certificate read.
    let _ = verify_service(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    let out = crate::transfer_source::observe(&parsed)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

/// The fingerprint of the management certificate this server's links are pinned to.
async fn nodes_certificate_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    // The fingerprint is what port 2087 shows anyone; the API reads it with no caller when it
    // names this server to a peer, so the service check is the boundary.
    let _ = verify_service(&state, peer.as_deref(), &headers, &uri).await?;
    Ok(json_response(
        StatusCode::OK,
        &crate::transfer_source::management_certificate().await,
    ))
}

/// The SSH host keys a source presents, for root to confirm one before a fetch.
async fn transfers_ssh_host_keys_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    let out = crate::cpanel_fetch::host_keys(&parsed)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

/// Read-only source discovery over the pinned SSH connection.
async fn transfers_cpanel_accounts_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    let out = crate::cpanel_fetch::accounts(&parsed, state.store.root_dir())
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

/// Lists the packages of a cPanel source over the pinned SSH connection.
async fn transfers_cpanel_packages_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    let out = crate::cpanel_fetch::packages(&parsed)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

/// Reads a cPanel source's own server settings over the pinned SSH connection.
async fn transfers_cpanel_settings_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    let out = crate::cpanel_fetch::server_settings(&parsed, &state.executor)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

/// Fetches the reviewed archive over the pinned SSH connection as a `restore.cpanel-import.fetch`
/// job (`202 {"job": …}`) whose result names the stored archive. A fetch over SSH can be stopped;
/// the claim of an inbox file and a customer's own backup run to their end.
async fn transfers_cpanel_fetch_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    let spec = crate::job_progress::JobSpec {
        kind: "restore.cpanel-import.fetch",
        account_id: None,
        actor: caller.actor,
        summary: "Fetch an account archive".to_owned(),
        steps: crate::cpanel_fetch::FETCH_STEPS,
        cancellable: !matches!(parsed["method"].as_str(), Some("inbox" | "account")),
    };
    let work = {
        let state = state.clone();
        async move {
            match crate::cpanel_fetch::fetch(state.store.root_dir(), &id, &parsed).await {
                Ok(fetched) => {
                    crate::job_progress::finished_before_stop();
                    Ok(fetched)
                }
                Err(e) if crate::backups::is_stopped(&e) => {
                    Ok(serde_json::json!({ "archive": null }))
                }
                Err(e) => Err(e),
            }
        }
    };
    start_job(&state, permit, spec, &uri, work).await
}

/// A cPanel account reached with its own sign-in: the certificate its server presents
/// (`certificate`) and what the account holds (`inventory`).
async fn transfers_cpanel_account_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(step): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    let out = match step.as_str() {
        "certificate" => crate::cpanel_fetch::account::certificate(&parsed).await,
        "inventory" => crate::cpanel_fetch::account::inventory(&parsed).await,
        _ => Err(crate::error::xpanel_err(
            xpanel_core::ErrorCode::NotFound,
            "no such step",
        )),
    }
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

/// The account backups root placed in the inbox folder, for an import to take.
async fn transfers_inbox_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let out = crate::cpanel_fetch::inbox::list(state.store.root_dir())
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(StatusCode::OK, &out))
}

/// The account an archive is restored into, with what its restore needs of the saved state.
struct ImportTarget {
    account: AccountRecord,
    databases: Vec<DatabaseRecord>,
    plan: Option<PlanRecord>,
}

impl ImportTarget {
    fn read(state: &AgentAppState, request: &serde_json::Value, uri: &Uri) -> RouteResult<Self> {
        let username = request["username"].as_str().unwrap_or_default();
        let account = resolve_account_by_username(state, username, uri)?;
        let databases = state
            .store
            .list_databases(&account.account.id)
            .map_err(|e| RouteError::from_err(e, uri))?;
        let plan = state
            .store
            .get_plan(&account.account.plan_id)
            .map_err(|e| RouteError::from_err(e, uri))?;
        Ok(Self {
            account,
            databases,
            plan,
        })
    }

    fn files<'a>(
        &'a self,
        state: &'a AgentAppState,
    ) -> Option<crate::staging::ConfinedStagingFiles<'a>> {
        self.plan
            .as_ref()
            .zip(state.file_runner.as_ref())
            .map(|(plan, runner)| crate::staging::ConfinedStagingFiles {
                runner,
                account: &self.account,
                disk_quota_mb: self.account.effective_resources(plan).disk_mb,
            })
    }
}

/// Restores a reviewed cPanel archive into the account the panel created from its plan: what
/// can be refused is refused at once, then the restore runs as a `restore.cpanel-import` job
/// (`202 {"job": …}`). What it did waits at the same path for the API. One job restores one account
/// whole; a failure leaves the API to remove that account, so the job is not stopped halfway.
async fn transfers_cpanel_restore_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    let target = ImportTarget::read(&state, &parsed, &uri)?;
    let executor = LinuxHostExecutor::default().for_account_data();
    let prepared = crate::cpanel_import::prepare_restore(
        &executor,
        &state.store,
        &id,
        &target.account,
        &parsed,
        target.files(&state).is_some(),
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    let spec = account_job(
        "restore.cpanel-import",
        &target.account,
        &caller.actor,
        "Restore the imported archive into",
        crate::cpanel_import::RESTORE_STEPS,
        false,
    );
    let work = {
        let state = state.clone();
        async move {
            // The home and the databases of the account are extracted, compared and loaded here.
            let done = crate::cpanel_import::restore(
                &executor,
                &id,
                &target.account,
                &target.databases,
                prepared,
                &state.store,
                target.files(&state).as_ref(),
            )
            .await?;
            crate::cpanel_import::finished(state.store.root_dir(), &id, &done)
        }
    };
    start_job(&state, permit, spec, &uri, work).await
}

/// Brings an imported account up to its source: `source` is a fetch request with `changedSince`,
/// `restore` a restore request without the archive's digest. Both run in one
/// `restore.cpanel-import.sync` job (`202 {"job": …}`), so whoever follows it sees the account
/// synced or the reason it is not. It is not stopped halfway: the restore writes the live account.
async fn transfers_cpanel_sync_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let permit = acquire_inflight(&state, &uri).await?;
    if let Some(fenced) = check_lifecycle_fence(&state) {
        return Ok(fenced);
    }
    let caller = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let mut parsed = parse_json_value(&body, &uri)?;
    let (source, request) = (parsed["source"].take(), parsed["restore"].take());
    let target = ImportTarget::read(&state, &request, &uri)?;
    let spec = account_job(
        "restore.cpanel-import.sync",
        &target.account,
        &caller.actor,
        "Sync the changes on the source into",
        crate::cpanel_import::SYNC_STEPS,
        false,
    );
    let work = {
        let state = state.clone();
        async move {
            let done = crate::cpanel_import::sync(
                &LinuxHostExecutor::default().for_account_data(),
                &id,
                &target.account,
                &target.databases,
                &source,
                request,
                &state.store,
                target.files(&state).as_ref(),
            )
            .await?;
            crate::cpanel_import::finished(state.store.root_dir(), &id, &done)
        }
    };
    start_job(&state, permit, spec, &uri, work).await
}

fn uuid_path(id: &str, uri: &Uri) -> RouteResult<()> {
    if uuid::Uuid::parse_str(id).is_ok_and(|u| u.hyphenated().to_string() == id) {
        return Ok(());
    }
    Err(RouteError::from_err(
        xpanel_err(ErrorCode::NotFound, "transfer task not found"),
        uri,
    ))
}

/// Starts a transfer task (`package`, `fetch`, `restore`, `home-changes` or `database-changes`); 202 with the
/// queued task.
async fn transfers_task_start_handler(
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
    let parsed = parse_json_value(&body, &uri)?;
    let fail = |e| RouteError::from_err(e, &uri);
    let invalid = |m: &str| RouteError::from_err(xpanel_err(ErrorCode::Validation, m), &uri);
    let allowed: &[&str] = match parsed["kind"].as_str() {
        Some("package") => &["kind", "username", "live", "base"],
        Some("fetch") => &[
            "kind",
            "username",
            "url",
            "token",
            "tlsFingerprint",
            "source",
            "package",
            "artifacts",
        ],
        Some("restore") => &["kind", "username", "fetch", "databases", "incremental"],
        Some("home-changes" | "database-changes") => &["kind", "username", "since"],
        _ => return Err(invalid("unknown transfer task kind")),
    };
    if parsed
        .as_object()
        .is_some_and(|o| o.keys().any(|k| !allowed.contains(&k.as_str())))
    {
        return Err(invalid("unsupported transfer task fields"));
    }
    let username = parsed["username"].as_str().unwrap_or_default().to_owned();
    if xpanel_core::validation::validate_username(&username).is_err() {
        return Err(invalid("invalid username"));
    }
    let root = crate::transfer_tasks::default_root();
    let st = state.clone();
    let task = match parsed["kind"].as_str() {
        Some("package") => {
            let acc = resolve_account_by_username(&state, &username, &uri)?;
            crate::backups::assert_backup_account_target(&acc).map_err(fail)?;
            let live = match &parsed["live"] {
                serde_json::Value::Null => false,
                serde_json::Value::Bool(true) => true,
                _ => return Err(invalid("live is true or absent")),
            };
            let base = match &parsed["base"] {
                serde_json::Value::Null => None,
                serde_json::Value::String(b) if live => {
                    uuid_path(b, &uri)?;
                    Some(b.clone())
                }
                _ => return Err(invalid("a base package follows a live package only")),
            };
            crate::transfer_tasks::submit(&root, "package", &username, move |id| async move {
                let databases = st.store.list_databases(&acc.account.id)?;
                let root = crate::transfer_tasks::default_root();
                crate::transfer_tasks::package(
                    &st.executor,
                    crate::autossl::open_store(&st),
                    &root,
                    &acc,
                    &databases,
                    &id,
                    live,
                    base.as_deref(),
                )
                .await
            })
            .await
        }
        Some(kind @ ("home-changes" | "database-changes")) => {
            let kind = kind.to_owned();
            let acc = resolve_account_by_username(&state, &username, &uri)?;
            crate::backups::assert_backup_account_target(&acc).map_err(fail)?;
            let since = parsed["since"]
                .as_u64()
                .filter(|s| (1..=4_102_444_800).contains(s))
                .ok_or_else(|| invalid("since is a time in seconds since the epoch"))?;
            crate::transfer_tasks::submit(&root, &kind.clone(), &username, move |_| async move {
                if kind == "home-changes" {
                    return crate::transfer_tasks::home_changes(&st.executor, &acc, since).await;
                }
                let databases = st.store.list_databases(&acc.account.id)?;
                crate::transfer_tasks::database_changes(&st.executor, &databases, since).await
            })
            .await
        }
        Some("fetch") => {
            let req = crate::transfer_source::parse_request(&parsed).map_err(fail)?;
            let source = parsed["source"]
                .as_str()
                .filter(|s| xpanel_core::validation::validate_username(s).is_ok())
                .ok_or_else(|| invalid("invalid source account"))?
                .to_owned();
            let package = parsed["package"].as_str().unwrap_or_default().to_owned();
            uuid_path(&package, &uri)?;
            let artifacts =
                crate::transfer_tasks::parse_artifacts(&parsed["artifacts"]).map_err(fail)?;
            crate::transfer_tasks::submit(&root, "fetch", &username, move |id| async move {
                let root = crate::transfer_tasks::default_root();
                crate::transfer_tasks::fetch(&root, &id, &req, &source, &package, &artifacts).await
            })
            .await
        }
        _ => {
            // The fetch ran before this account existed; the restore needs it saved and applied.
            let acc = resolve_account_by_username(&state, &username, &uri)?;
            let fetch = parsed["fetch"].as_str().unwrap_or_default().to_owned();
            uuid_path(&fetch, &uri)?;
            let map =
                crate::transfer_tasks::parse_database_map(&parsed["databases"]).map_err(fail)?;
            let incremental = match &parsed["incremental"] {
                serde_json::Value::Null => false,
                serde_json::Value::Bool(true) => true,
                _ => return Err(invalid("incremental is true or absent")),
            };
            crate::transfer_tasks::submit(&root, "restore", &username, move |_| async move {
                let databases = st.store.list_databases(&acc.account.id)?;
                let root = crate::transfer_tasks::default_root();
                crate::transfer_tasks::restore(
                    &LinuxHostExecutor::default().for_account_data(),
                    crate::autossl::open_store(&st),
                    &root,
                    &acc,
                    &databases,
                    &fetch,
                    &map,
                    incremental,
                )
                .await
            })
            .await
        }
    }
    .map_err(fail)?;
    Ok(json_response(
        StatusCode::ACCEPTED,
        &serde_json::json!({ "task": task }),
    ))
}

async fn transfers_task_get_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    uuid_path(&id, &uri)?;
    let root = crate::transfer_tasks::default_root();
    let task = crate::transfer_tasks::get(&root, &id)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let mut body = serde_json::json!({ "task": task });
    if task.kind == "fetch" && task.state == "running" {
        body["task"]["received"] = serde_json::json!(crate::transfer_tasks::received(&root, &id));
    }
    Ok(json_response(StatusCode::OK, &body))
}

async fn transfers_task_discard_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(id): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    uuid_path(&id, &uri)?;
    crate::transfer_tasks::discard(&crate::transfer_tasks::default_root(), &id)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_response(
        StatusCode::OK,
        &serde_json::json!({ "discarded": true }),
    ))
}

async fn transfers_package_archive_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((id, artifact)): Path<(String, String)>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    uuid_path(&id, &uri)?;
    if artifact != crate::transfer_tasks::ARCHIVE {
        let e = xpanel_err(ErrorCode::NotFound, "artifact not found");
        return Err(RouteError::from_err(e, &uri));
    }
    crate::transfer_tasks::drop_archive(&crate::transfer_tasks::default_root(), &id)
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let body = serde_json::json!({ "discarded": true });
    Ok(json_response(StatusCode::OK, &body))
}

/// Streams one packaged artifact to the source API in chunks; it is never held in memory whole.
async fn transfers_package_artifact_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((id, artifact)): Path<(String, String)>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    uuid_path(&id, &uri)?;
    let (mut file, len) = crate::transfer_tasks::open_artifact(
        &crate::transfer_tasks::default_root(),
        &id,
        &artifact,
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    // `?from=N`: the rest of a download the destination holds the first N bytes of.
    let from = uri
        .query()
        .and_then(|q| q.strip_prefix("from="))
        .map_or(Some(0), |n| n.parse::<u64>().ok())
        .filter(|from| *from == 0 || *from < len)
        .ok_or_else(|| {
            RouteError::from_err(
                xpanel_err(
                    ErrorCode::Validation,
                    "from is past the end of the artifact",
                ),
                &uri,
            )
        })?;
    std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(from)).map_err(|_| {
        RouteError::from_err(
            xpanel_err(ErrorCode::ServiceUnavailable, "artifact not readable"),
            &uri,
        )
    })?;
    let stream = futures::stream::unfold(tokio::fs::File::from_std(file), |mut f| async move {
        let mut buf = vec![0u8; 64 * 1024];
        match tokio::io::AsyncReadExt::read(&mut f, &mut buf).await {
            Ok(0) => None,
            Ok(n) => {
                buf.truncate(n);
                Some((Ok::<_, std::io::Error>(Bytes::from(buf)), f))
            }
            Err(e) => Some((Err(e), f)),
        }
    });
    let mut response = Response::builder()
        .status(if from == 0 {
            StatusCode::OK
        } else {
            StatusCode::PARTIAL_CONTENT
        })
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_LENGTH, len - from)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CACHE_CONTROL, "no-store")
        .header("x-content-type-options", "nosniff");
    if from > 0 {
        response = response.header(
            header::CONTENT_RANGE,
            format!("bytes {from}-{}/{len}", len - 1),
        );
    }
    response
        .body(axum::body::Body::from_stream(stream))
        .map_err(|_| {
            RouteError::from_err(
                xpanel_err(ErrorCode::ServiceUnavailable, "invalid download response"),
                &uri,
            )
        })
}

/// One account's view of the mail policy on the host (owner archive, greylisting, routing).
async fn host_mailx_account_state_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_account_by_username_or_root(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "mailx.state",
    )
    .await?;
    let os = xpanel_os::profiles::profile_for_supported_os(&state.os)
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let snapshot = state
        .store
        .read_snapshot()
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let body =
        crate::mail_policy::account_state(&state.executor, state.store.root_dir(), &snapshot, &os)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &body))
}

/// Runs the saved archive retention of one of the account's domains.
async fn host_mailx_account_retention_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_by_username_or_root(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "mailx.retention",
    )
    .await?;
    let payload = parse_json_value(&body, &uri)?;
    let domain = payload["domain"]
        .as_str()
        .unwrap_or("")
        .to_ascii_lowercase();
    let snapshot = state
        .store
        .read_snapshot()
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let out = crate::mail_policy::archive_retention(
        &state.executor,
        state.store.root_dir(),
        &snapshot,
        &acc.account.id,
        &domain,
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

/// Trains the spam filter with one of the account's mailboxes, run as the account.
async fn host_mailx_account_learn_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_by_username_or_root(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "mailx.learn",
    )
    .await?;
    let payload = parse_json_value(&body, &uri)?;
    let spam = match payload["direction"].as_str() {
        Some("spam") => true,
        Some("ham") => false,
        _ => {
            return Err(RouteError::from_err(
                xpanel_err(ErrorCode::Validation, "direction must be spam or ham"),
                &uri,
            ));
        }
    };
    let snapshot = state
        .store
        .read_snapshot()
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let out = crate::mail_policy::learn(
        &state.executor,
        &snapshot,
        &acc.account,
        payload["mailbox"].as_str().unwrap_or(""),
        spam,
    )
    .await
    .map_err(|e| RouteError::from_err(e, &uri))?;
    Ok(json_no_store(StatusCode::OK, &out))
}

/// DNS checks of the account's own domains; a target of another account is refused.
async fn host_mailx_account_quality_check_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_by_username_or_root(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "mail.quality.check",
    )
    .await?;
    let parsed: serde_json::Value = parse_optional_json_body(&body, &uri)?;
    let targets =
        crate::mail_quality::parse_targets(&parsed).map_err(|e| RouteError::from_err(e, &uri))?;
    let snapshot = state
        .store
        .read_snapshot()
        .map_err(|e| RouteError::from_err(e, &uri))?;
    if !targets.iter().all(|t| {
        snapshot
            .domains
            .iter()
            .any(|d| d.account_id == acc.account.id && d.name.eq_ignore_ascii_case(&t.domain))
    }) {
        return Err(RouteError::from_err(
            xpanel_err(
                ErrorCode::Forbidden,
                "only the account's own domains can be checked",
            ),
            &uri,
        ));
    }
    with_route_timeout(60_000, uri.path().to_string(), async move {
        let res = crate::mail_quality::run_checks(&state.executor, &targets)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &res))
    })
    .await
}

/// The policies and reports of an account's mail domains: `status`, `check`, `reports` and
/// `read-reports`.
async fn host_mailx_account_mail_domains_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path((username, op)): Path<(String, String)>,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_by_username_or_root(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "mail.domains",
    )
    .await?;
    let parsed: serde_json::Value = parse_optional_json_body(&body, &uri)?;
    with_route_timeout(90_000, uri.path().to_string(), async move {
        let res = crate::mail_domains::handle(&state, &acc, &op, &parsed)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_response(StatusCode::OK, &res))
    })
    .await
}

/// Track Delivery of one hosting account: the mail log filtered to its own domains here.
async fn host_mail_log_account_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    Path(username): Path<String>,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let acc = require_account_by_username_or_root(
        &state,
        peer.as_deref(),
        &headers,
        &uri,
        &username,
        "mail.log.account",
    )
    .await?;
    let query = crate::mail_policy::LogQuery::parse(
        uri.query().unwrap_or(""),
        time::OffsetDateTime::now_utc(),
    )
    .map_err(|e| RouteError::from_err(e, &uri))?;
    let snapshot = state
        .store
        .read_snapshot()
        .map_err(|e| RouteError::from_err(e, &uri))?;
    let journal = crate::journal::Journal::new(&state.executor);
    let domains: Vec<String> = snapshot
        .domains
        .iter()
        .filter(|d| d.account_id == acc.account.id)
        .map(|d| d.name.to_ascii_lowercase())
        .collect();
    let out =
        crate::mail_policy::account_log(&journal, &acc.account.username, &domains, &query).await;
    Ok(json_no_store(StatusCode::OK, &out))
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

/// One signed test delivery to a saved webhook endpoint.
async fn host_integrations_test_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed = parse_json_value(&body, &uri)?;
    let id = parsed
        .get("id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let transport = crate::alerts::HostTransport {
            executor: &state.executor,
            sender: String::new(),
        };
        let server_dir = state.store.root_dir().join(xpanel_state::paths::SERVER_DIR);
        let out = crate::integrations::test_webhook(
            &server_dir,
            &id,
            &transport,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_no_store(StatusCode::OK, &out))
    })
    .await
}

/// One synthetic event to the saved error reporting DSN.
async fn host_error_reporting_test_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let transport = crate::alerts::HostTransport {
            executor: &state.executor,
            sender: String::new(),
        };
        let server_dir = state.store.root_dir().join(xpanel_state::paths::SERVER_DIR);
        let out = crate::integrations::test_error_reporting(
            &server_dir,
            &transport,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_no_store(StatusCode::OK, &out))
    })
    .await
}

/// An account change the API applied: its webhooks, and the notice of its customer. The API tells it
/// after it answered its own caller.
async fn host_account_event_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    require_root_or_api(&state, peer.as_deref(), &headers, &uri).await?;
    let body = parse_json_value(&body, &uri)?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let (transport, server) = crate::alerts::host_transport(&state);
        let out = crate::server_events::account_changed(
            &state.store.root_dir().join(xpanel_state::paths::SERVER_DIR),
            &transport,
            &server,
            &body,
            time::OffsetDateTime::now_utc(),
        )
        .await
        .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_no_store(StatusCode::OK, &out))
    })
    .await
}

async fn host_reseller_email_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed: serde_json::Value = serde_json::from_slice(&body).map_err(|_| {
        RouteError::from_err(
            xpanel_err(ErrorCode::Validation, "a JSON body is required"),
            &uri,
        )
    })?;
    with_route_timeout(state.route_timeout_ms, uri.path().to_string(), async move {
        let out = crate::alerts::send_reseller_email(&state, &parsed)
            .await
            .map_err(|e| RouteError::from_err(e, &uri))?;
        Ok(json_no_store(StatusCode::OK, &out))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct AnnouncementRecipient {
    username: String,
    email: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct AnnouncementBody {
    from_name: String,
    from_address: String,
    subject: String,
    body: String,
    recipients: Vec<AnnouncementRecipient>,
}

/// The panel reviewed and confirmed this announcement; the host hands one message per recipient
/// to the local MTA, in order, and reports each one it did not accept.
const ANNOUNCEMENT_MAX_RECIPIENTS: usize = 5000;
const ANNOUNCEMENT_ROUTE_TIMEOUT_MS: u64 = 290_000;

async fn host_announcements_email_handler(
    State(state): State<Arc<AgentAppState>>,
    peer: Option<Extension<VerifiedRequestPeer>>,
    headers: HeaderMap,
    uri: Uri,
    body: Bytes,
) -> RouteResult<Response> {
    let _permit = acquire_inflight(&state, &uri).await?;
    let _ = require_root(&state, peer.as_deref(), &headers, &uri).await?;
    let parsed: AnnouncementBody = parse_json_body(&body, &uri)?;
    if parsed.recipients.is_empty()
        || parsed.recipients.len() > ANNOUNCEMENT_MAX_RECIPIENTS
        || parsed.body.is_empty()
        || parsed.body.chars().count() > 20_000
        || parsed.body.contains('\0')
    {
        return Err(RouteError::from_err(
            xpanel_err(ErrorCode::Validation, "invalid announcement"),
            &uri,
        ));
    }
    with_route_timeout(
        state.route_timeout_ms.max(ANNOUNCEMENT_ROUTE_TIMEOUT_MS),
        uri.path().to_string(),
        async move {
            let (mut sent, mut failed) = (Vec::new(), Vec::new());
            for r in &parsed.recipients {
                match crate::schedulers::send_mail(
                    &state.executor,
                    &parsed.from_name,
                    &parsed.from_address,
                    &r.email,
                    &parsed.subject,
                    &parsed.body,
                )
                .await
                {
                    Ok(()) => sent.push(serde_json::json!({
                        "username": r.username,
                        "address": r.email,
                    })),
                    Err(e) => failed.push(serde_json::json!({
                        "username": r.username,
                        "error": e.code,
                    })),
                }
            }
            Ok(json_no_store(
                StatusCode::OK,
                &serde_json::json!({ "sent": sent, "failed": failed }),
            ))
        },
    )
    .await
}

#[cfg(test)]
pub(crate) mod tests {

    #[test]
    fn an_account_holds_only_its_share_of_the_long_calls() {
        let claim = |account: &str| super::AccountPlace::claim(account, "a test", 2);
        let held = (claim("a"), claim("a"));
        assert!(held.0.is_some() && held.1.is_some());
        assert!(claim("a").is_none());
        assert!(claim("b").is_some());
        drop(held.0);
        assert!(claim("a").is_some());
    }

    #[tokio::test]
    async fn a_route_timeout_ends_the_wait_not_the_work() {
        use super::*;
        let [gate, done] = [(); 2].map(|()| Arc::new(tokio::sync::Notify::new()));
        let (open, ends) = (gate.clone(), done.clone());
        let err = with_route_timeout(20, "/slow".to_owned(), async move {
            open.notified().await;
            ends.notify_one();
            Ok(StatusCode::OK.into_response())
        })
        .await
        .unwrap_err();
        assert_eq!(err.err.code, ErrorCode::ServiceUnavailable);
        assert_eq!(
            err.err.detail["verificationRequired"],
            serde_json::json!(true)
        );
        gate.notify_one();
        let ended = tokio::time::timeout(Duration::from_secs(20), done.notified());
        ended.await.expect("the work was cut off with the wait");
    }

    #[test]
    fn bandwidth_collection_routes_take_writer_admission_and_the_fence() {
        use axum::http::Method;
        // The ledger write on /metrics/collect is refused while fenced, for a GET as well.
        assert!(super::route_requires_writer_admission(
            &Method::GET,
            "/metrics/collect"
        ));
        assert!(super::route_requires_writer_admission(
            &Method::POST,
            "/metrics/collect"
        ));
        assert!(!super::route_requires_writer_admission(
            &Method::GET,
            "/host/schedulers"
        ));
    }

    use super::{
        AccountUsageQuery, AgentAppState, DEFAULT_ROUTE_TIMEOUT_MS, MAX_AGENT_INFLIGHT_REQUESTS,
        database_dump_handler, host_account_cleanup_handler, host_account_usage_handler,
        host_watchdog_put_handler, host_workspace_account_folders_handler,
        require_account_or_mailbox_scope,
    };
    use crate::account_cleanup::validate_cleanup_id;
    use crate::backups::BackupRunController;
    use crate::bandwidth::BandwidthMeterService;
    use crate::db_adapter::SqliteAgentDb;
    use crate::error::xpanel_err;
    use crate::executor::LinuxHostExecutor;
    use crate::host_info::HostMetricsService;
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

    pub(crate) fn test_state(root: &std::path::Path) -> (Arc<AgentAppState>, Db) {
        let acc_dir = root.join("accounts/alice");
        let db_dir = acc_dir.join("databases/mariadb");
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
            db.clone(),
            executor.clone(),
        ));
        let admission = Arc::new(LifecycleAdmissionController::new());
        let db_for_jobs = db.clone();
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
            jobs: crate::host_jobs::HostJobRunner::start(
                db_for_jobs,
                Arc::new(crate::host_jobs::testing::RecordingRunner::default()),
                Arc::new(|| false),
            ),
            inflight_semaphore: Arc::new(Semaphore::new(MAX_AGENT_INFLIGHT_REQUESTS)),
            long_work_semaphore: Arc::new(Semaphore::new(MAX_AGENT_INFLIGHT_REQUESTS)),
            route_timeout_ms: DEFAULT_ROUTE_TIMEOUT_MS,
        });
        (state, raw_db)
    }

    #[tokio::test]
    async fn waiting_applies_and_jobs_leave_the_panel_room_for_reads() {
        use super::*;
        let dir = crate::test_dir::TestDir::new("xpanel-long-work");
        let (state, _) = test_state(&dir);
        let uri: Uri = "/state/apply".parse().unwrap();
        let mut waiting = Vec::new();
        for _ in 0..MAX_AGENT_INFLIGHT_REQUESTS {
            let request = acquire_inflight(&state, &uri).await.ok().unwrap();
            waiting.push(long_work_permit(&state, request, &uri).ok().unwrap());
        }
        let read = acquire_inflight(&state, &uri).await.ok().unwrap();
        // One more change is refused, and its request does not keep its place.
        assert!(long_work_permit(&state, read, &uri).is_err());
        assert_eq!(
            state.inflight_semaphore.available_permits(),
            MAX_AGENT_INFLIGHT_REQUESTS
        );
    }

    #[test]
    fn an_answer_waits_for_the_longest_activation() {
        use super::*;
        let activation = crate::reconciler::ACTIVATION_DEADLINE.as_millis();
        assert!(u128::from(RECONCILE_ROUTE_TIMEOUT_MS) > activation);
    }

    /// Gives the account alice of [`test_state`] these sites, and both accounts a plan.
    pub(crate) fn test_domains(root: &std::path::Path, names: &[String]) {
        const PLAN: &str = "22222222-2222-4222-8222-222222222222";
        let write = |rel: &str, record: serde_json::Value| {
            let file = root.join(rel);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, record.to_string()).unwrap();
        };
        write(
            &xpanel_state::paths::plan(xpanel_state::paths::Scope::Server, PLAN),
            serde_json::json!({
                "id": PLAN, "name": "Starter", "ownerId": null, "featureListId": PLAN,
                "resources": {
                    "diskMb": 10240, "bandwidthMbMonth": 102400, "ioReadBps": 50000000,
                    "ioWriteBps": 50000000, "ioReadIops": 2000, "ioWriteIops": 2000,
                    "memoryMb": 1024, "maxProcesses": 64, "cpuPercent": 200
                },
                "caps": {
                    "addonDomains": "unlimited", "aliasDomains": 5, "subdomains": 10,
                    "mailboxes": 10, "forwarders": 20, "mailingLists": 2, "ftpAccounts": 5,
                    "databases": 10, "phpWorkers": 4
                },
                "dedicatedIp": false, "enforceBandwidth": true, "shell": "none",
                "defaultMailboxQuotaMb": 512
            }),
        );
        for user in ["alice", "bob"] {
            let file = root.join(format!("accounts/{user}/account.json"));
            let account = std::fs::read_to_string(&file)
                .unwrap()
                .replace("\"p1\"", &format!("\"{PLAN}\""))
                .replace("id\":100", "id\":2000");
            std::fs::write(file, account).unwrap();
        }
        for (n, name) in names.iter().enumerate() {
            let id = format!("77777777-7777-4777-8777-{n:012}");
            write(
                &xpanel_state::paths::account_domain("alice", name),
                serde_json::json!({
                    "id": id, "accountId": "11111111-1111-4111-8111-111111111111", "name": name,
                    "kind": if n == 0 { "primary" } else { "addon" }, "parentId": null,
                    "docRoot": format!("/home/alice/{name}"), "siteType": "static",
                    "upstream": null, "redirect": null,
                    "php": {
                        "version": "8.4", "handler": "fpm", "ini": {},
                        "fpm": {
                            "mode": "ondemand", "maxChildren": 4, "startServers": 2,
                            "minSpareServers": 1, "maxSpareServers": 3, "maxRequests": 500,
                            "processIdleTimeoutSec": 10
                        }
                    },
                    "wildcard": false, "certificateId": null, "suspended": false,
                    "expiresAt": null, "pathQuotaMb": "unlimited"
                }),
            );
        }
    }

    /// On xWHM the login of an account is the reseller root made of it, or nobody.
    #[tokio::test]
    async fn an_accounts_login_is_a_reseller_on_xwhm_only_with_reseller_access() {
        const BOB: &str = "55555555-5555-4555-8555-555555555555";
        let dir = crate::test_dir::TestDir::new("xpanel-route-test");
        let (state, _raw_db) = test_state(&dir);
        let role_on = async |entry_point: &'static str| {
            let mut headers = HeaderMap::new();
            headers.insert("x-xpanel-principal-id", HeaderValue::from_static(BOB));
            headers.insert(
                "x-xpanel-entry-point",
                HeaderValue::from_static(entry_point),
            );
            crate::peer_auth::authenticate_caller(&headers, state.db.as_ref(), state.store.as_ref())
                .await
                .map(|c| (c.role.as_str(), c.reseller_id, c.account_id.is_some()))
                .map_err(|e| e.code)
        };
        let account = Ok(("user", None, true));
        assert_eq!(role_on("xpanel").await, account);
        assert_eq!(role_on("xwhm").await, Err(ErrorCode::Unauthenticated));

        let save = |id: &str, suspended: bool| {
            let file = dir.join("resellers/bob/reseller.json");
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            let record = serde_json::json!({ "id": id, "username": "bob", "suspended": suspended });
            std::fs::write(file, record.to_string()).unwrap();
        };
        save(BOB, false);
        assert_eq!(
            role_on("xwhm").await,
            Ok(("reseller", Some(BOB.to_owned()), false))
        );
        assert_eq!(role_on("xpanel").await, account);
        save(BOB, true);
        assert_eq!(role_on("xwhm").await, Err(ErrorCode::Unauthenticated));
        // A record of the same name that is not this login's.
        save("66666666-6666-4666-8666-666666666666", false);
        assert_eq!(role_on("xwhm").await, Err(ErrorCode::Unauthenticated));
    }

    #[tokio::test]
    async fn account_scope_db_dump_and_ops_health_fail_closed() {
        let dir = crate::test_dir::TestDir::new("xpanel-route-test");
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
        for (credentials, expected) in [
            (headers, ErrorCode::Unauthenticated),
            (dump_headers.clone(), ErrorCode::Forbidden),
        ] {
            let denied = super::ops_logs_handler(
                State(state.clone()),
                Some(Extension(peer.clone())),
                credentials.clone(),
                "/host/ops/logs".parse().unwrap(),
            )
            .await
            .unwrap_err();
            assert_eq!(denied.err.code, expected);
            let denied = super::ops_health_handler(
                State(state.clone()),
                Some(Extension(peer.clone())),
                credentials,
                "/host/ops/health".parse().unwrap(),
            )
            .await
            .unwrap_err();
            assert_eq!(denied.err.code, expected);
        }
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
    }

    #[tokio::test]
    async fn the_apis_own_calls_name_no_caller() {
        use tower::ServiceExt;
        let dir = crate::test_dir::TestDir::new("xpanel-own-calls-test");
        let (state, _db) = test_state(&dir);
        let uid = unsafe { libc::geteuid() };
        let peer = VerifiedRequestPeer {
            peer: KernelPeerCredentials {
                pid: 1,
                uid,
                gid: unsafe { libc::getegid() },
            },
            allowed_uids: BTreeSet::from([uid]),
        };
        let app = super::build_router(state).layer(Extension(peer));
        let event = r#"{"event":"account.suspended","username":"alice","domain":"a.test"}"#;
        // The stand-in agent of the API's own tests refuses such a call to any other route.
        for call in include_str!("../tests/api_own_calls.txt").lines() {
            let (method, path) = call.split_once(' ').unwrap();
            let body = match path {
                "/host/server-events/account" => event,
                // An account that is still here: the cleanup goes no further.
                "/host/accounts/*/cleanup" => r#"{"uid":20050,"home":"/home/alice"}"#,
                _ if method == "GET" => "",
                _ => "{}",
            };
            for (token, let_in) in [("test-svc-token", true), ("another-token", false)] {
                let request = axum::http::Request::builder()
                    .method(method)
                    .uri(path.replace('*', "alice"))
                    .header("x-xpanel-agent-token", token)
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(body))
                    .unwrap();
                let reply = app.clone().oneshot(request).await.unwrap();
                let status = reply.status();
                let said = axum::body::to_bytes(reply.into_body(), 64 * 1024).await;
                let said = String::from_utf8_lossy(&said.unwrap()).into_owned();
                assert_ne!(status, StatusCode::METHOD_NOT_ALLOWED, "{call}");
                if let_in {
                    assert!(!said.contains("principal is required"), "{call}: {said}");
                } else {
                    assert_eq!(status, StatusCode::UNAUTHORIZED, "{call}: {said}");
                }
            }
        }
    }

    /// The API passes on what a user of an account asks, so the route itself asks whose it is.
    #[tokio::test]
    async fn a_domain_is_asked_about_for_ones_own_account_only() {
        use tower::ServiceExt;
        const BOB: &str = "55555555-5555-4555-8555-555555555555";
        let dir = crate::test_dir::TestDir::new("xpanel-domain-proof-caller-test");
        let (state, _db) = test_state(&dir);
        // Off answers before the record of the host is opened.
        let off = serde_json::json!({ "mode": "off" });
        crate::host_call::save(&state, "security-tools/domain-proof.json", &off).unwrap();
        let uid = unsafe { libc::geteuid() };
        let peer = VerifiedRequestPeer {
            peer: KernelPeerCredentials {
                pid: 1,
                uid,
                gid: unsafe { libc::getegid() },
            },
            allowed_uids: BTreeSet::from([uid]),
        };
        let app = super::build_router(state).layer(Extension(peer));
        for (account, answer) in [
            ("44444444-4444-4444-8444-444444444444", StatusCode::OK),
            (
                "11111111-1111-4111-8111-111111111111",
                StatusCode::FORBIDDEN,
            ),
        ] {
            let request = axum::http::Request::builder()
                .method("POST")
                .uri("/host/domain-proof/check")
                .header("x-xpanel-agent-token", "test-svc-token")
                .header("x-xpanel-principal-id", BOB)
                .header("x-xpanel-entry-point", "xpanel")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    serde_json::json!({ "account": account, "name": "new.example" }).to_string(),
                ))
                .unwrap();
            let reply = app.clone().oneshot(request).await.unwrap();
            let status = reply.status();
            let said = axum::body::to_bytes(reply.into_body(), 64 * 1024).await;
            assert_eq!(status, answer, "{account}: {said:?}");
        }
    }

    #[tokio::test]
    async fn the_host_views_leave_out_an_account_in_the_trash_and_the_host_keeps_it() {
        use tower::ServiceExt;
        // Every view that lists accounts or what they own. One line each.
        const VIEWS: &[&str] = &[
            "/host/server-limits",
            "/host/account-usage",
            "/host/workspace/account-folders",
            "/host/logs/retention",
            "/host/security-tools/isolation",
            "/host/security-tools/antivirus",
            "/host/security-tools/process-killer",
            "/host/software/deployments",
            "/host/databases/overview",
            "/host/databases/users",
        ];
        const ALICE: &str = "11111111-1111-4111-8111-111111111111";
        let dir = crate::test_dir::TestDir::new("xpanel-trash-views-test");
        let (state, raw_db) = test_state(&dir);
        raw_db
            .with_conn(|conn| {
                conn.execute_batch(
                    "INSERT INTO principals (
                        id, kind, username, password_hash, force_password_change,
                        password_changed_at, account_id, disabled, created_at, updated_at
                    ) VALUES (
                        '66666666-6666-4666-8666-666666666666', 'root', 'root',
                        '$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaGhhc2hoYXNoaGFzaGhhc2g',
                        0, '2026-01-01T00:00:00.000Z', NULL, 0,
                        '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
                    );",
                )
                .map_err(|e| xpanel_err(ErrorCode::PreconditionFailed, format!("{e}")))
            })
            .unwrap();
        for (id, name) in [
            (ALICE, "alice"),
            ("44444444-4444-4444-8444-444444444444", "bob"),
        ] {
            let site = serde_json::json!({
                "id": format!("d-{name}"), "accountId": id, "name": format!("{name}.example.test"),
                "kind": "primary", "docRoot": format!("/home/{name}/public_html"), "siteType": "php",
            });
            let user = serde_json::json!({
                "id": format!("u-{name}"), "accountId": id, "name": format!("{name}_app"),
                "engine": "mariadb", "authString": "*A", "grants": [],
            });
            for (rel, record) in [
                (
                    xpanel_state::paths::account_domain(name, &format!("{name}.example.test")),
                    site,
                ),
                (
                    format!(
                        "{}/{name}_app.json",
                        xpanel_state::paths::account_database_users_dir(
                            name,
                            xpanel_state::paths::DatabaseEngine::Mariadb
                        )
                    ),
                    user,
                ),
            ] {
                let path = dir.join(rel);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, record.to_string()).unwrap();
            }
        }
        let uid = unsafe { libc::geteuid() };
        let peer = VerifiedRequestPeer {
            peer: KernelPeerCredentials {
                pid: 1,
                uid,
                gid: unsafe { libc::getegid() },
            },
            allowed_uids: BTreeSet::from([uid]),
        };
        let app = super::build_router(state.clone()).layer(Extension(peer));
        let get = |path: &'static str| {
            let request = axum::http::Request::builder()
                .uri(path)
                .header("x-xpanel-agent-token", "test-svc-token")
                .header(
                    "x-xpanel-principal-id",
                    "66666666-6666-4666-8666-666666666666",
                )
                .body(axum::body::Body::empty())
                .unwrap();
            let app = app.clone();
            async move {
                let reply = app.oneshot(request).await.unwrap();
                let status = reply.status();
                let body = axum::body::to_bytes(reply.into_body(), 1 << 20)
                    .await
                    .unwrap();
                let body = String::from_utf8(body.to_vec()).unwrap();
                assert_eq!(status, StatusCode::OK, "{path}: {body}");
                body
            }
        };
        for path in VIEWS {
            assert!(
                get(path).await.contains("alice"),
                "{path} lists a live account"
            );
        }
        let account = dir.join(xpanel_state::paths::account_file("alice"));
        let mut record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&account).unwrap()).unwrap();
        record["status"] = "suspended".into();
        record["trash"] =
            serde_json::json!({ "movedAt": "2026-01-02T00:00:00.000Z", "wasSuspended": false });
        std::fs::write(&account, record.to_string()).unwrap();
        for path in VIEWS {
            let body = get(path).await;
            assert!(
                !body.contains("alice"),
                "{path} lists an account in the Trash: {body}"
            );
            assert!(
                body.contains("bob"),
                "{path} still lists the live account: {body}"
            );
        }
        // The totals say what the rows leave out, and the state the host renders still has it.
        let overview: serde_json::Value =
            serde_json::from_str(&get("/host/databases/overview").await).unwrap();
        assert_eq!(overview["saved"]["totals"]["trashedAccountDatabases"], 1);
        let users: serde_json::Value =
            serde_json::from_str(&get("/host/databases/users").await).unwrap();
        assert_eq!(users["trashedAccountUsers"], 1);
        let whole = state.store.read_snapshot().unwrap();
        assert!(whole.accounts.iter().any(|a| a.account.id == ALICE));
        assert!(whole.domains.iter().any(|d| d.account_id == ALICE));
        let live = whole.live();
        assert_eq!(live, {
            let mut read = state.store.live().read_snapshot().unwrap();
            read.checksum.clone_from(&live.checksum);
            read
        });
    }

    #[tokio::test]
    async fn antivirus_scans_are_jobs_and_remediation_needs_a_reported_file() {
        let dir = crate::test_dir::TestDir::new("xpanel-av-test");
        let (state, _raw_db) = test_state(&dir);
        let call = |method: &'static str, path: &'static str, body: serde_json::Value| {
            let state = state.clone();
            async move {
                crate::host_security_tools::dispatch_security_tools(
                    &state, "root", method, path, None, &body,
                )
                .await
            }
        };
        let installed = std::path::Path::new(crate::antivirus::CLAMSCAN).exists();
        let read = call("GET", "antivirus", serde_json::json!({}))
            .await
            .unwrap();
        assert_eq!(read["jobsAvailable"], serde_json::json!(true));
        if !installed {
            assert_eq!(read["engine"]["state"], serde_json::json!("unavailable"));
            assert_eq!(
                read["engine"]["reason"],
                serde_json::json!("package-missing")
            );
            let err = call(
                "POST",
                "antivirus/scan",
                serde_json::json!({ "account": "alice" }),
            )
            .await
            .unwrap_err();
            assert_eq!(err.code, ErrorCode::EngineUnavailable);
            assert_eq!(err.detail["reason"], serde_json::json!("package-missing"));
        }

        // A scan is a host job with the fixed clamscan argv; exit 1 (infected) counts as done.
        let alice = state
            .store
            .list_account_records()
            .unwrap()
            .into_iter()
            .find(|a| a.account.username == "alice")
            .unwrap();
        let plan = crate::antivirus::scan_plan(
            &alice,
            "/home/alice",
            crate::antivirus::Scope {
                home: true,
                mail: true,
                public_ftp: true,
                public_web: true,
            },
        )
        .unwrap();
        let step = plan.steps.last().unwrap();
        assert_eq!(step.ok_codes, &[0, 1]);
        assert_eq!(step.argv.last().unwrap(), "/home/alice");
        let job = state.jobs.submit(plan, "root").await.unwrap();
        crate::host_jobs::testing::settle(&state.db, &job.id).await;
        let read = call("GET", "antivirus", serde_json::json!({}))
            .await
            .unwrap();
        let scan = &read["scans"][0];
        assert_eq!(scan["jobId"], serde_json::json!(job.id));
        assert_eq!(scan["account"], serde_json::json!("alice"));
        assert_eq!(scan["result"], serde_json::json!("clean"));
        // The recorded log has no summary, so none is shown and the list is not complete.
        assert_eq!(scan["summary"], serde_json::Value::Null);
        assert_eq!(scan["listComplete"], serde_json::json!(false));

        // Only a file the account's latest infected scan reported can be quarantined or deleted.
        for action in ["antivirus/quarantine", "antivirus/delete"] {
            let err = call(
                "POST",
                action,
                serde_json::json!({ "account": "alice", "path": "/home/alice/public_html/index.php" }),
            )
            .await
            .unwrap_err();
            assert_eq!(err.code, ErrorCode::NotFound, "{action}");
        }
        let err = call(
            "POST",
            "antivirus/restore",
            serde_json::json!({ "id": "11111111-1111-4111-8111-111111111111" }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::NotFound);
    }

    #[tokio::test]
    async fn host_tools_endpoints_return_valid_json_and_guard_init_pid() {
        let dir = crate::test_dir::TestDir::new("xpanel-tools-test");
        let (state, _raw_db) = test_state(&dir);

        // 1. security-tools GET & PUT across all newly backed sections
        for path in [
            "dns-cluster",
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
        ] {
            let res = crate::host_security_tools::dispatch_security_tools(
                &state,
                "root",
                "GET",
                path,
                None,
                &serde_json::json!({}),
            )
            .await
            .unwrap_or_else(|e| panic!("GET /host/security-tools/{path} failed: {e}"));
            assert!(res.is_object(), "{path} must return object");
        }

        // The seeded alice has no login shell, so there is no login to prove anything through.
        let iso = crate::host_security_tools::dispatch_security_tools(
            &state,
            "root",
            "POST",
            "isolation/verify",
            None,
            &serde_json::json!({ "account": "alice" }),
        )
        .await
        .unwrap();
        assert_eq!(iso["checks"].as_array().unwrap().len(), 1);
        assert_eq!(iso["checks"][0]["state"], "unavailable");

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
            "processes",
            "engines",
            "upgrade",
            "web-clients",
            "phpmyadmin-access",
            "tuning",
            "servers",
            "postgresql",
            "root-password",
            "services/redis",
        ] {
            let res = crate::host_databases::dispatch_databases(
                &state,
                "root",
                "GET",
                sub,
                None,
                &serde_json::json!({}),
            )
            .await
            .unwrap_or_else(|e| panic!("GET /host/databases/{sub} failed: {e}"));
            assert!(res.is_object(), "databases/{sub} must return object");
        }
        // Access hosts and Tweak Settings: SQL are desired state, served by the API.
        for sub in ["access-hosts", "settings"] {
            let err = crate::host_databases::dispatch_databases(
                &state,
                "root",
                "GET",
                sub,
                None,
                &serde_json::json!({}),
            )
            .await
            .unwrap_err();
            assert_eq!(err.code, ErrorCode::NotFound, "{sub}");
        }
        let gated = crate::host_databases::dispatch_databases(
            &state,
            "root",
            "POST",
            "upgrade/apply",
            None,
            &serde_json::json!({}),
        )
        .await
        .unwrap_err();
        assert_eq!(gated.code, ErrorCode::Validation);

        // 4. php, software, updates/plan, and tasks CRUD
        for sub in ["inventory", "manage"] {
            assert!(
                crate::host_php_software::dispatch_php(
                    &state,
                    "root",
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
            "deployments",
            "distro-packages",
        ] {
            assert!(
                crate::host_php_software::dispatch_software(
                    &state,
                    "root",
                    "GET",
                    sub,
                    None,
                    &serde_json::json!({}),
                )
                .await
                .is_ok()
            );
        }
    }

    /// Reads this host's container engine and package manager (`docker`, `apt-get -s upgrade`):
    /// seconds wherever they are installed, so it runs in the full lane.
    #[tokio::test]
    #[ignore = "slow"]
    async fn host_container_and_update_reads_answer_on_this_host() {
        let dir = std::env::temp_dir().join(format!("xpanel-tools-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let (state, _raw_db) = test_state(&dir);
        for sub in [
            "containers",
            "containers/engine",
            "containers/accounts",
            "containers/scope",
            "containers/policy",
        ] {
            assert!(
                crate::host_php_software::dispatch_software(
                    &state,
                    "root",
                    "GET",
                    sub,
                    None,
                    &serde_json::json!({}),
                )
                .await
                .is_ok(),
                "{sub}"
            );
        }
        assert!(crate::system_updates::plan_view(&state, false).await["plan"]["state"].is_string());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn workspace_account_folders_and_usage_enforce_account_or_root_scope() {
        let dir = crate::test_dir::TestDir::new("xpanel-folders-test");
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
    }

    #[test]
    fn only_the_restart_path_restarts_a_host_service() {
        assert_eq!(
            super::service_restart_target("mariadb/restart"),
            Some("mariadb")
        );
        for rest in [
            "mariadb/action",
            "mariadb",
            "mariadb/stop",
            "/restart",
            "a/b/restart",
        ] {
            assert_eq!(super::service_restart_target(rest), None, "{rest}");
        }
    }

    #[tokio::test]
    async fn host_account_cleanup_rejects_system_paths_reserved_names_and_low_uids() {
        let dir = crate::test_dir::TestDir::new("xpanel-cleanup-guard-test");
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

        // The deletion of several accounts refuses the whole list before it touches one of them.
        let removed = |names: &[&str]| {
            let accounts: Vec<_> = names
                .iter()
                .map(|n| serde_json::json!({ "username": n, "uid": 20050, "home": format!("/home/{n}") }))
                .collect();
            crate::account_cleanup::removed_accounts(
                &state,
                &serde_json::json!({ "accounts": accounts }),
            )
            .map_err(|e| e.code)
        };
        assert_eq!(removed(&[]).unwrap_err(), ErrorCode::Validation);
        assert_eq!(
            removed(&["charlie", "alice"]).unwrap_err(),
            ErrorCode::Conflict
        );
        assert_eq!(removed(&["charlie", "delta"]).unwrap().len(), 2);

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
        // A cleanup that passes the guards runs systemctl, psql, userdel and rm on the real host, so
        // it is proven by the native account deletion journey, not here.
    }

    #[tokio::test]
    async fn watchdog_settings_are_root_only_revisioned_and_saved_to_their_file() {
        let dir = crate::test_dir::TestDir::new("xpanel-watchdog-test");
        let (state, raw_db) = test_state(&dir);
        raw_db
            .with_conn(|conn| {
                conn.execute_batch(
                    "INSERT INTO principals (
                        id, kind, username, password_hash, force_password_change,
                        password_changed_at, account_id, disabled, created_at, updated_at
                    ) VALUES (
                        '66666666-6666-4666-8666-666666666666', 'root', 'root',
                        '$argon2id$v=19$m=65536,t=3,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaGhhc2hoYXNoaGFzaGhhc2g',
                        0, '2026-01-01T00:00:00.000Z', NULL, 0,
                        '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z'
                    );",
                )
                .map_err(|e| xpanel_err(ErrorCode::PreconditionFailed, format!("{e}")))
            })
            .unwrap();
        let uid = unsafe { libc::geteuid() };
        let peer = VerifiedRequestPeer {
            peer: KernelPeerCredentials {
                pid: 1,
                uid,
                gid: unsafe { libc::getegid() },
            },
            allowed_uids: BTreeSet::from([uid]),
        };
        let mut svc_headers = HeaderMap::new();
        svc_headers.insert(
            "x-xpanel-agent-token",
            HeaderValue::from_static("test-svc-token"),
        );
        let mut user_headers = svc_headers.clone();
        svc_headers.insert(
            "x-xpanel-principal-id",
            HeaderValue::from_static("66666666-6666-4666-8666-666666666666"),
        );
        user_headers.insert(
            "x-xpanel-principal-id",
            HeaderValue::from_static("55555555-5555-4555-8555-555555555555"),
        );
        let uri: Uri = "/host/watchdog".parse().unwrap();
        let view = crate::host_watch::watchdog_view(&dir, &dir.join("watch.json"), 0);
        let body = serde_json::json!({
            "budgetPerHour": 3,
            "services": { "nginx": { "enabled": true, "autoRestart": true, "intervalSec": 120 } },
            "expectedRevision": view["revision"],
        });

        let denied = host_watchdog_put_handler(
            State(state.clone()),
            Some(Extension(peer.clone())),
            user_headers,
            uri.clone(),
            Bytes::from(body.to_string()),
        )
        .await
        .unwrap_err();
        assert_eq!(denied.err.code, ErrorCode::Forbidden);
        assert!(!dir.join(crate::host_watch::WATCHDOG_FILE).exists());

        let ok = host_watchdog_put_handler(
            State(state.clone()),
            Some(Extension(peer.clone())),
            svc_headers.clone(),
            uri.clone(),
            Bytes::from(body.to_string()),
        )
        .await
        .unwrap_or_else(|e| panic!("watchdog save failed: {}", e.err));
        assert_eq!(ok.status(), StatusCode::OK);
        let saved: serde_json::Value = serde_json::from_slice(
            &std::fs::read(dir.join(crate::host_watch::WATCHDOG_FILE)).unwrap(),
        )
        .unwrap();
        assert_eq!(saved["budgetPerHour"], 3);
        assert_eq!(saved["services"]["nginx"]["intervalSec"], 120);

        // The same stale revision is refused.
        let stale = host_watchdog_put_handler(
            State(state),
            Some(Extension(peer)),
            svc_headers,
            uri,
            Bytes::from(body.to_string()),
        )
        .await
        .unwrap_err();
        assert_eq!(stale.err.code, ErrorCode::Conflict);
    }
}
