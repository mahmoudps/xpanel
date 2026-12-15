//! xWHM administrative, reseller, DNS, service, firewall, mail-ops, backup,
//! transfer, upgrade, branding, panel, audit, and job routes.

use crate::AppState;
use crate::routes::{
    ApiError, CallerContext, ensure_allowed_single_query, ensure_no_query,
    forbid_mailbox_principal, is_canonical_uuid, is_valid_username, json_response, json_status,
    normalize_domain_name, parse_json_object, reject_unknown_keys, require_any_entry_point,
    require_entry_point,
};
use crate::session::RequestMeta;
use axum::Extension;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::Response;
use axum::routing::{delete, get, patch, post, put};
use serde_json::{Map, Value, json};
use xpanel_core::{Account, EntryPoint, ErrorCode};

pub fn router() -> Router<AppState> {
    Router::new()
        // xWHM Overview, Summaries, Admin Preferences, Notifications, Search & Metrics
        .route("/api/server/overview", get(server_overview))
        .route("/api/resellers/usage", get(resellers_usage))
        .route(
            "/api/server/security/access-summary",
            get(server_security_access_summary),
        )
        .route("/api/server/php/fpm-summary", get(server_php_fpm_summary))
        .route("/api/server/ips/overview", get(server_ips_overview))
        .route(
            "/api/server/plan-features/plugins",
            get(server_plan_features_plugins),
        )
        .route(
            "/api/admin/preferences",
            get(admin_preferences_get).put(admin_preferences_put),
        )
        .route(
            "/api/admin/favorites",
            get(admin_favorites_get).put(admin_favorites_put),
        )
        .route("/api/admin/notifications", get(admin_notifications_list))
        .route(
            "/api/admin/notifications/read",
            post(admin_notifications_read),
        )
        .route("/api/search", get(search_get))
        .route("/api/metrics", get(metrics_export_read))
        // Setup Wizard, Server Settings, Info, Drift, Services, Generations, Reconcile, Audit & Jobs
        .route(
            "/api/setup/wizard",
            get(setup_wizard_get).post(setup_wizard_post),
        )
        .route("/api/setup/wizard/complete", post(setup_wizard_complete))
        .route(
            "/api/server/settings",
            get(server_settings_get).put(server_settings_put),
        )
        .route("/api/server/settings-index", get(server_settings_index))
        .route("/api/server/hostname", post(server_hostname_post))
        .route("/api/server/quotas/init", post(server_quotas_init))
        .route("/api/server/info", get(server_info_get))
        .route("/api/server/drift", get(server_drift_get))
        .route("/api/server/services", get(server_services_get))
        .route("/api/services", get(server_services_get))
        .route(
            "/api/server/services/{*rest}",
            get(server_services_sub_get).post(server_services_sub_post),
        )
        .route("/api/generations", get(generations_list))
        .route("/api/generations/{id}/rollback", post(generations_rollback))
        .route("/api/reconcile", post(reconcile_post))
        .route("/api/server/reconcile", post(reconcile_post))
        .route("/api/audit", get(audit_list))
        .route("/api/jobs", get(jobs_list))
        .route("/api/jobs/{id}", get(jobs_get))
        .route("/api/jobs/{id}/log", get(jobs_log))
        .route("/api/jobs/{id}/cancel", post(jobs_cancel))
        // Accounts, Plans, Feature Lists, Resellers, IPs & Domain Bulk Actions
        .route("/api/accounts", get(accounts_list).post(accounts_create))
        .route("/api/accounts/preflight", get(accounts_preflight))
        .route("/api/accounts/health", get(accounts_health))
        .route(
            "/api/accounts/repair/preview",
            post(accounts_repair_preview),
        )
        .route("/api/accounts/repair/run", post(accounts_repair_run))
        .route("/api/accounts/admin", get(accounts_admin_get))
        .route(
            "/api/accounts/admin/password-change",
            put(accounts_admin_password_change),
        )
        .route("/api/accounts/disk-quotas", get(accounts_disk_quotas))
        .route(
            "/api/accounts/bandwidth/custom",
            get(accounts_bandwidth_custom),
        )
        .route(
            "/api/accounts/bandwidth/relief",
            post(accounts_bandwidth_relief),
        )
        .route(
            "/api/accounts/bandwidth/reset",
            post(accounts_bandwidth_reset),
        )
        .route(
            "/api/accounts/bulk-actions",
            delete(accounts_bulk_terminate),
        )
        .route(
            "/api/accounts/bulk-actions/{action}",
            post(accounts_bulk_action),
        )
        .route("/api/accounts/operations/{id}", get(accounts_operation_get))
        .route("/api/accounts/skeleton", get(accounts_skeleton_get))
        .route(
            "/api/accounts/skeleton/file",
            put(accounts_skeleton_file_put).delete(accounts_skeleton_file_delete),
        )
        .route(
            "/api/accounts/web-templates",
            get(accounts_web_templates_get),
        )
        .route(
            "/api/accounts/web-templates/{kind}",
            put(accounts_web_templates_put).delete(accounts_web_templates_delete),
        )
        .route(
            "/api/accounts/enhancements",
            get(accounts_enhancements_list),
        )
        .route(
            "/api/accounts/{account}",
            get(accounts_get)
                .patch(accounts_update)
                .delete(accounts_delete),
        )
        .route("/api/accounts/{account}/suspend", post(accounts_suspend))
        .route(
            "/api/accounts/{account}/unsuspend",
            post(accounts_unsuspend),
        )
        .route("/api/accounts/{account}/password", post(accounts_password))
        .route("/api/accounts/{account}/ip", post(accounts_ip_change))
        .route("/api/accounts/{account}/ipv6", post(accounts_ipv6_assign))
        .route(
            "/api/accounts/{account}/limits",
            patch(accounts_limits_patch),
        )
        .route(
            "/api/accounts/{account}/rearrange",
            post(accounts_rearrange).delete(accounts_rearrange_recover),
        )
        .route(
            "/api/accounts/{account}/enhancements",
            put(accounts_enhancements_set),
        )
        .route(
            "/api/feature-lists",
            get(feature_lists_list).post(feature_lists_create),
        )
        .route(
            "/api/feature-lists/{id}",
            patch(feature_lists_update).delete(feature_lists_delete),
        )
        .route("/api/plans", get(plans_list).post(plans_create))
        .route("/api/plans/{id}", patch(plans_update).delete(plans_delete))
        .route("/api/resellers", get(resellers_list).post(resellers_create))
        .route("/api/resellers/acl-lists", get(resellers_acl_lists_get))
        .route(
            "/api/resellers/acl-lists/{name}",
            put(resellers_acl_lists_put).delete(resellers_acl_lists_delete),
        )
        .route(
            "/api/resellers/acl-lists/{name}/apply",
            post(resellers_acl_lists_apply),
        )
        .route("/api/resellers/email", post(resellers_email))
        .route(
            "/api/resellers/web-stats",
            get(resellers_web_stats_get).put(resellers_web_stats_put),
        )
        .route(
            "/api/resellers/{id}",
            patch(resellers_update).delete(resellers_delete),
        )
        .route("/api/resellers/{id}/suspend", post(resellers_suspend))
        .route("/api/resellers/{id}/unsuspend", post(resellers_unsuspend))
        .route("/api/ips", get(ips_list).post(ips_save))
        .route("/api/ips/ranges", get(ips_ranges_get).put(ips_ranges_put))
        .route("/api/ips/usage", get(ips_usage_get))
        .route("/api/ips/change-many", post(ips_change_many))
        .route("/api/ips/migrate", post(ips_migrate))
        .route("/api/ips/rebuild", post(ips_rebuild))
        .route("/api/ips/{id}", patch(ips_update).delete(ips_delete))
        .route("/api/domains/bulk-actions", post(domains_bulk_actions))
        // DNS Global Zones, Templates, Email Auth Batch, Cleanup, DNSSEC & Zone File
        .route("/api/dns/zones", get(dns_zones_list))
        .route(
            "/api/dns/zones/{zone_name}",
            put(dns_zones_put).delete(dns_zones_delete),
        )
        .route(
            "/api/dns/zones/{zone_name}/dnssec",
            get(dns_dnssec_get).post(dns_dnssec_post),
        )
        .route(
            "/api/dns/zones/{zone_name}/zone-file",
            get(dns_zone_file_get).post(dns_zone_file_preview),
        )
        .route(
            "/api/dns/templates",
            get(dns_templates_get).put(dns_templates_put),
        )
        .route("/api/dns/templates/apply", post(dns_templates_apply))
        .route("/api/dns/email-auth/batch", post(dns_email_auth_batch))
        .route("/api/dns/cleanup", post(dns_cleanup))
        // Firewall, Security Workspace, Certificate Workspace, Server SSL & SSH/Terminal
        .route("/api/firewall", get(firewall_get))
        .route("/api/firewall/policy", put(firewall_policy_put))
        .route("/api/firewall/rules", post(firewall_rules_create))
        .route(
            "/api/firewall/rules/{id}",
            patch(firewall_rules_update).delete(firewall_rules_delete),
        )
        .route("/api/firewall/bans", get(firewall_bans_get))
        .route("/api/firewall/bans/unban", post(firewall_bans_unban))
        .route("/api/firewall/confirm", post(firewall_confirm))
        .route("/api/firewall/export", get(firewall_export))
        .route("/api/firewall/import", post(firewall_import))
        .route("/api/firewall/staged", get(firewall_staged_get))
        .route("/api/firewall/staged/apply", post(firewall_staged_apply))
        .route(
            "/api/firewall/prefix-lists/{name}",
            get(firewall_prefix_list_get)
                .put(firewall_prefix_list_put)
                .delete(firewall_prefix_list_delete),
        )
        .route("/api/security/workspace", get(security_workspace_get))
        .route("/api/security/ssh", get(security_ssh_get))
        .route(
            "/api/security/ssh/keys",
            get(security_ssh_keys_list)
                .post(security_ssh_keys_add)
                .delete(security_ssh_keys_delete),
        )
        .route(
            "/api/certificate-workspace",
            get(certificate_workspace_get).post(certificate_workspace_post),
        )
        .route(
            "/api/certificate-workspace/{*rest}",
            get(certificate_workspace_sub_get)
                .post(certificate_workspace_sub_post)
                .put(certificate_workspace_sub_post)
                .patch(certificate_workspace_sub_post)
                .delete(certificate_workspace_sub_delete),
        )
        .route("/api/server/ssl", get(server_ssl_list))
        .route("/api/server/ssl/autossl/run", post(server_autossl_run))
        .route(
            "/api/server/ssl/certificates/{id}/install",
            post(server_ssl_cert_install),
        )
        .route("/api/server/ssl/{kind}", post(server_ssl_create))
        .route(
            "/api/server/ssl/{kind}/{id}",
            get(server_ssl_get)
                .patch(server_ssl_rename)
                .delete(server_ssl_delete),
        )
        .route(
            "/api/server/terminal",
            get(server_terminal_get)
                .post(server_terminal_ticket)
                .delete(server_terminal_revoke),
        )
        .route("/api/server/ssh", get(server_ssh_get).put(server_ssh_put))
        .route(
            "/api/server/ssh/login-alarm",
            put(server_ssh_login_alarm_put),
        )
        .route("/api/server/ssh/service", post(server_ssh_service_post))
        // Mail Server, Outbound IPs, Queues, Reports, Logs, Marketing & Mailx Admin
        .route("/api/mail/ips", get(mail_ips_get).put(mail_ips_put))
        .route("/api/server/mail-queue", get(server_mail_queue_get))
        .route(
            "/api/server/mail-queue/action",
            post(server_mail_queue_action),
        )
        .route(
            "/api/server/mail-log/delivery",
            get(server_mail_log_delivery),
        )
        .route("/api/server/mail-log/monitor", get(server_mail_log_monitor))
        .route("/api/server/mail-quality", get(server_mail_quality_get))
        .route(
            "/api/server/mail-quality/check",
            post(server_mail_quality_check),
        )
        .route(
            "/api/server/mail-maintenance",
            get(server_mail_maintenance_get),
        )
        .route(
            "/api/server/mail-maintenance/jobs",
            get(server_mail_maintenance_jobs).post(server_mail_maintenance_jobs_post),
        )
        .route(
            "/api/server/mail-maintenance/repair",
            post(server_mail_maintenance_repair),
        )
        .route(
            "/api/server/mail-reports/repair",
            post(server_mail_maintenance_repair),
        )
        .route(
            "/api/server/mail-reports/mail-trace",
            post(server_mail_trace),
        )
        .route(
            "/api/server/mail-reports/relayers",
            get(server_mail_reports_relayers),
        )
        .route(
            "/api/server/mail-reports/sent-summary",
            get(server_mail_reports_sent_summary),
        )
        .route(
            "/api/server/mail-reports/send-limits",
            get(server_mail_reports_send_limits_get).put(server_mail_reports_send_limits_put),
        )
        .route("/api/server/mail-trace", post(server_mail_trace))
        .route(
            "/api/server/mail-server/{page}",
            get(server_mail_server_page),
        )
        .route("/api/server/mailx/apply", post(server_mailx_apply))
        .route(
            "/api/server/mailx/{section}",
            get(server_mailx_get).put(server_mailx_put),
        )
        .route(
            "/api/server/mailx/{section}/preview",
            post(server_mailx_preview),
        )
        .route(
            "/api/server/mailx-config/{*rest}",
            get(server_mailx_config_get).post(server_mailx_config_post),
        )
        .route("/api/server/mailing-lists", get(server_mailing_lists_get))
        .route(
            "/api/server/mailing-lists/restart",
            post(server_mailing_lists_restart),
        )
        .route(
            "/api/server/mailing-lists/{id}/password",
            put(server_mailing_lists_password),
        )
        .route(
            "/api/server/mail/{*rest}",
            get(server_mail_sub_get).post(server_mail_sub_post),
        )
        // Global Backups, Transfers, Lifecycle & Upgrade
        .route(
            "/api/backups/destinations",
            get(backups_destinations_list).post(backups_destinations_create),
        )
        .route(
            "/api/backups/destinations/{id}",
            delete(backups_destinations_delete),
        )
        .route(
            "/api/backups/schedule",
            get(backups_schedule_get).put(backups_schedule_put),
        )
        .route(
            "/api/backups/snapshots",
            get(backups_snapshots_list).post(backups_snapshots_create),
        )
        .route(
            "/api/backups/snapshots/{id}/restore-file",
            post(backups_snapshots_restore_file),
        )
        .route("/api/backups/workspace", get(backups_workspace_get))
        .route(
            "/api/backups/workspace/{*rest}",
            get(backups_workspace_sub_get)
                .post(backups_workspace_sub_post)
                .put(backups_workspace_sub_put)
                .patch(backups_workspace_sub_patch)
                .delete(backups_workspace_sub_delete),
        )
        .route("/api/backups/files", get(backups_files_root))
        .route("/api/backups/files/{username}", get(backups_files_user_get))
        .route(
            "/api/backups/files/{username}/{action}",
            get(backups_files_action_get).post(backups_files_action_post),
        )
        .route(
            "/api/backups/components/{username}/{action}",
            post(backups_components_action),
        )
        .route(
            "/api/backups/accounts/{username}",
            get(backups_account_get).post(backups_account_post),
        )
        .route(
            "/api/transfers/credentials",
            get(transfers_credentials_list).post(transfers_credentials_create),
        )
        .route(
            "/api/transfers/credentials/{id}",
            delete(transfers_credentials_delete),
        )
        .route(
            "/api/transfers/source/inventory",
            get(transfers_source_inventory),
        )
        .route(
            "/api/transfers/source/accounts/{username}/package",
            post(transfers_source_package_create),
        )
        .route(
            "/api/transfers/source/accounts/{username}/package/{id}",
            get(transfers_source_package_get).delete(transfers_source_package_delete),
        )
        .route(
            "/api/transfers/source/accounts/{username}/package/{id}/{artifact}",
            get(transfers_source_package_artifact),
        )
        .route(
            "/api/transfers/convert-addon",
            get(transfers_convert_addon_get),
        )
        .route(
            "/api/transfers/convert-addon/{action}",
            post(transfers_convert_addon_action),
        )
        .route(
            "/api/transfers/sessions",
            get(transfers_sessions_list).post(transfers_sessions_create),
        )
        .route(
            "/api/transfers/sessions/{id}",
            patch(transfers_sessions_update).delete(transfers_sessions_delete),
        )
        .route(
            "/api/transfers/cpanel-imports",
            post(transfers_cpanel_imports_create),
        )
        .route(
            "/api/transfers/cpanel-imports/ssh",
            post(transfers_cpanel_imports_ssh),
        )
        .route(
            "/api/transfers/cpanel-imports/{id}",
            put(transfers_cpanel_imports_put).patch(transfers_cpanel_imports_patch),
        )
        .route("/api/transfers/ssh-key", get(transfers_ssh_key))
        .route("/api/lifecycle/transfer", post(lifecycle_transfer))
        .route(
            "/api/lifecycle/cpanel-import",
            post(lifecycle_cpanel_import),
        )
        .route("/api/server/upgrade", get(server_upgrade_get))
        .route("/api/server/upgrade/status", get(server_upgrade_status))
        .route("/api/server/upgrade/packages", get(server_upgrade_packages))
        .route(
            "/api/server/upgrade/packages/retry",
            post(server_upgrade_packages_retry),
        )
        .route(
            "/api/server/upgrade/preflight",
            post(server_upgrade_preflight),
        )
        .route("/api/server/upgrade/start", post(server_upgrade_start))
        .route("/api/upgrade", get(server_upgrade_get))
        .route("/api/upgrade/status", get(server_upgrade_status))
        .route("/api/upgrade/preflight", post(server_upgrade_preflight))
        .route("/api/upgrade/start", post(server_upgrade_start))
        .route(
            "/api/server/updates/{action}",
            get(server_updates_action_get).post(server_updates_action),
        )
        // Branding, Panel Settings, Languages, API Tokens, WHMCS, Developer, Tools & Remaining /api/server/*
        .route(
            "/api/branding",
            get(panel_branding_get).put(panel_branding_put),
        )
        .route(
            "/api/panel/{*rest}",
            get(panel_compat_get)
                .post(panel_compat_post)
                .put(panel_compat_put)
                .delete(panel_compat_delete),
        )
        .route(
            "/api/server/panel/settings",
            get(panel_settings_get).put(panel_settings_put),
        )
        .route(
            "/api/server/panel/branding",
            get(panel_branding_get)
                .put(panel_branding_put)
                .delete(panel_branding_delete),
        )
        .route(
            "/api/server/panel/branding/{asset}",
            get(panel_branding_asset_get)
                .put(panel_branding_asset_put)
                .delete(panel_branding_asset_delete),
        )
        .route(
            "/api/server/panel/languages",
            get(panel_languages_list).put(panel_languages_put),
        )
        .route(
            "/api/server/panel/languages/{tag}/catalog",
            put(panel_languages_catalog_put).delete(panel_languages_catalog_delete),
        )
        .route(
            "/api/server/panel/languages/copies",
            post(panel_languages_copy_create),
        )
        .route(
            "/api/server/panel/languages/copies/{tag}",
            delete(panel_languages_copy_delete),
        )
        .route(
            "/api/server/panel/api-tokens",
            get(panel_api_tokens_list).post(panel_api_tokens_create),
        )
        .route(
            "/api/server/panel/api-tokens/{id}/revoke",
            post(panel_api_tokens_revoke),
        )
        .route(
            "/api/server/panel/whmcs",
            get(panel_whmcs_get).put(panel_whmcs_put),
        )
        .route("/api/server/panel/whmcs/token", post(panel_whmcs_token))
        .route("/api/server/panel/whmcs/module", get(panel_whmcs_module))
        .route(
            "/api/server/panel/whmcs/activity",
            get(panel_whmcs_activity),
        )
        .route(
            "/api/server/panel/developer",
            get(panel_developer_get).post(panel_developer_post),
        )
        .route(
            "/api/server/panel/developer/functions",
            get(panel_developer_functions),
        )
        .route(
            "/api/server/panel/developer/openapi",
            get(panel_developer_openapi),
        )
        .route(
            "/api/server/panel/developer/call",
            post(panel_developer_call),
        )
        .route(
            "/api/server/panel/integrations",
            get(panel_integrations_get).post(panel_integrations_post),
        )
        .route(
            "/api/server/panel/notifications",
            get(panel_notifications_get).put(panel_notifications_put),
        )
        .route(
            "/api/server/panel/notifications/{action}",
            post(panel_notifications_action),
        )
        .route(
            "/api/server/panel-access",
            get(panel_access_get).put(panel_access_put),
        )
        .route("/api/server/panel-access/gate", put(panel_access_gate_put))
        .route(
            "/api/server/panel-access/entrance",
            post(panel_access_entrance_post),
        )
        .route(
            "/api/server/panel-access/binding",
            put(panel_access_binding_put),
        )
        .route(
            "/api/server/panel-access/binding/{action}",
            post(panel_access_binding_action),
        )
        .route(
            "/api/server/panel-access/service",
            post(panel_access_service_post),
        )
        .route(
            "/api/server/panel-access/temporary-logins",
            post(panel_access_temporary_create),
        )
        .route(
            "/api/server/panel-access/temporary-logins/{id}",
            delete(panel_access_temporary_revoke),
        )
        .route(
            "/api/server/panel-access/temporary-logins/{id}/activity",
            get(panel_access_temporary_activity),
        )
        .route(
            "/api/server/tweak-settings",
            get(tweak_settings_get).put(tweak_settings_put),
        )
        .route(
            "/api/server/root-password",
            get(root_password_get).put(root_password_put),
        )
        // Server Subtrees (sec, php, databases, software, host-tools, monitoring, nodes, cluster, dns-cluster, security-tools, logs, notification-templates, etc.)
        .route(
            "/api/server/sec/{*rest}",
            get(server_sec_get)
                .post(server_sec_post)
                .put(server_sec_put)
                .delete(server_sec_delete),
        )
        .route(
            "/api/server/php/{*rest}",
            get(server_php_get)
                .post(server_php_post)
                .put(server_php_put)
                .delete(server_php_delete),
        )
        .route(
            "/api/server/databases/{*rest}",
            get(server_databases_get)
                .post(server_databases_post)
                .put(server_databases_put),
        )
        .route(
            "/api/server/software/{*rest}",
            get(server_software_get).post(server_software_post),
        )
        .route(
            "/api/server/software-center",
            get(server_software_center_get),
        )
        .route(
            "/api/server/software-center/{*rest}",
            get(server_software_center_sub_get).post(server_software_center_sub_post),
        )
        .route(
            "/api/server/host-tools/{*rest}",
            get(server_host_tools_get)
                .post(server_host_tools_post)
                .put(server_host_tools_put)
                .delete(server_host_tools_delete),
        )
        .route(
            "/api/server/monitoring/{*rest}",
            get(server_monitoring_get).post(server_monitoring_post),
        )
        .route(
            "/api/server/monitoring-alerts",
            get(server_monitoring_alerts_get).put(server_monitoring_alerts_put),
        )
        .route(
            "/api/server/monitoring-alerts/{*rest}",
            get(server_monitoring_alerts_sub_get).post(server_monitoring_alerts_sub_post),
        )
        .route(
            "/api/server/nodes",
            get(server_nodes_get).post(server_nodes_post),
        )
        .route(
            "/api/server/nodes/{*rest}",
            get(server_nodes_sub_get)
                .post(server_nodes_sub_post)
                .patch(server_nodes_sub_patch)
                .delete(server_nodes_sub_delete),
        )
        .route("/api/server/cluster", get(server_cluster_get))
        .route(
            "/api/server/cluster/{*rest}",
            post(server_cluster_sub_post).put(server_cluster_sub_put),
        )
        .route(
            "/api/server/dns-cluster",
            get(server_dns_cluster_get).put(server_dns_cluster_put),
        )
        .route(
            "/api/server/dns-cluster/{*rest}",
            post(server_dns_cluster_sub_post)
                .put(server_dns_cluster_sub_put)
                .delete(server_dns_cluster_sub_delete),
        )
        .route(
            "/api/server/dns-tools",
            get(server_dns_tools_get).post(server_dns_tools_post),
        )
        .route(
            "/api/server/dns-tools/{*rest}",
            get(server_dns_tools_sub_get).post(server_dns_tools_sub_post),
        )
        .route(
            "/api/server/dns/nameserver-report",
            get(server_dns_nameserver_report),
        )
        .route(
            "/api/server/dns-ops/{action}",
            get(server_dns_ops_get).post(server_dns_ops_post),
        )
        .route(
            "/api/server/security-tools/{*rest}",
            get(server_security_tools_get)
                .post(server_security_tools_post)
                .put(server_security_tools_put),
        )
        .route("/api/server/logs/{*rest}", get(server_logs_get))
        .route(
            "/api/server/notification-templates",
            get(server_notification_templates_get),
        )
        .route(
            "/api/server/notification-templates/{action}",
            post(server_notification_templates_action),
        )
        .route(
            "/api/server/service-manager",
            get(server_service_manager_get),
        )
        .route(
            "/api/server/service-manager/action",
            post(server_service_manager_action),
        )
        .route("/api/server/web-stack", get(server_web_stack_get))
        .route(
            "/api/server/web-stack/{action}",
            post(server_web_stack_action),
        )
        .route("/api/server/composer", get(server_composer_get))
        .route(
            "/api/server/composer/jobs/{action}",
            post(server_composer_job_action),
        )
        .route(
            "/api/server/db-profiles",
            get(server_db_profiles_list).post(server_db_profiles_create),
        )
        .route(
            "/api/server/db-profiles/{name}",
            put(server_db_profiles_put).delete(server_db_profiles_delete),
        )
        .route(
            "/api/server/db-profiles/{name}/{action}",
            post(server_db_profiles_action),
        )
        .route("/api/server/default-index", get(server_default_index_get))
        .route(
            "/api/server/default-index/{*rest}",
            get(server_default_index_sub_get)
                .post(server_default_index_sub_post)
                .put(server_default_index_sub_put),
        )
        .route(
            "/api/server/default-site",
            get(server_default_site_get).put(server_default_site_put),
        )
        .route(
            "/api/server/default-site/requests",
            get(server_default_site_requests),
        )
        .route(
            "/api/server/configuration-health",
            get(server_configuration_health_get),
        )
        .route(
            "/api/server/configuration-health/repair",
            post(server_configuration_health_repair),
        )
        .route(
            "/api/server/repair/{action}",
            get(server_repair_get).post(server_repair_post),
        )
        .route(
            "/api/server/search-index/rebuild",
            post(server_search_index_rebuild),
        )
        .route(
            "/api/server/trusted-proxies",
            get(server_trusted_proxies_get).put(server_trusted_proxies_put),
        )
        .route(
            "/api/server/trusted-proxies/{*rest}",
            get(server_trusted_proxies_sub_get).post(server_trusted_proxies_sub_post),
        )
        .route(
            "/api/server/remote-service-ips",
            get(server_remote_service_ips_get).put(server_remote_service_ips_put),
        )
        .route(
            "/api/server/integrations",
            get(server_integrations_get).put(server_integrations_put),
        )
        .route(
            "/api/server/integrations/test",
            post(server_integrations_test),
        )
        .route(
            "/api/server/file-sharing",
            get(server_file_sharing_get).put(server_file_sharing_put),
        )
        .route(
            "/api/server/file-sharing/apply",
            post(server_file_sharing_apply),
        )
        .route(
            "/api/server/file-sharing/links",
            get(server_file_sharing_links_list).post(server_file_sharing_links_create),
        )
        .route(
            "/api/server/file-sharing/links/{id}",
            delete(server_file_sharing_links_revoke),
        )
        .route(
            "/api/server/announcements",
            get(server_announcements_list).post(server_announcements_create),
        )
        .route(
            "/api/server/announcements/email",
            post(server_announcements_email),
        )
        .route(
            "/api/server/announcements/{id}",
            put(server_announcements_patch)
                .patch(server_announcements_patch)
                .delete(server_announcements_delete),
        )
        .route(
            "/api/server/announcements/{id}/archive",
            post(server_announcements_archive),
        )
        .route(
            "/api/server/account-templates",
            get(server_account_templates_list).post(server_account_templates_create),
        )
        .route(
            "/api/server/account-templates/{id}",
            put(server_account_templates_put).delete(server_account_templates_delete),
        )
        .route(
            "/api/server/account-enhancements",
            get(server_account_enhancements_get).put(server_account_enhancements_put),
        )
        .route(
            "/api/server/web-stats",
            get(server_web_stats_get).put(server_web_stats_put),
        )
        .route(
            "/api/server/web-stats/process",
            post(server_web_stats_process),
        )
        .route("/api/server/nginx-proxy", get(server_nginx_proxy_get))
        .route(
            "/api/server/nginx-proxy/cache",
            post(server_nginx_proxy_cache),
        )
        .route(
            "/api/server/nginx-proxy/domains/{name}",
            get(server_nginx_proxy_domain_get).post(server_nginx_proxy_domain_post),
        )
        .route(
            "/api/server/ftp/settings",
            get(server_ftp_settings_get).put(server_ftp_settings_put),
        )
        .route("/api/server/ftp-log/activity", get(server_ftp_log_activity))
        .route("/api/server/ftp-log/raw", get(server_ftp_log_raw))
        .route(
            "/api/server/server-observation/{kind}",
            get(server_observation_get),
        )
        .route("/api/server/server-health", get(server_health_get))
        .route("/api/server/server-limits", get(server_limits_get))
        .route("/api/server/support", get(server_support_get))
        .route("/api/server/support/bundle", get(server_support_bundle))
        .route(
            "/api/server/metrics-export",
            get(server_metrics_export_get).put(server_metrics_export_put),
        )
        .route(
            "/api/server/error-reporting",
            get(server_error_reporting_get).put(server_error_reporting_put),
        )
        .route(
            "/api/server/error-reporting/test",
            post(server_error_reporting_test),
        )
        .route(
            "/api/server/config-as-code/{action}",
            get(server_config_as_code_get).post(server_config_as_code_post),
        )
        .route(
            "/api/server/panel-backups",
            get(server_panel_backups_list).post(server_panel_backups_post),
        )
        .route(
            "/api/server/panel-backups/{file}",
            get(server_panel_backups_download),
        )
        .route(
            "/api/server/application-projects",
            get(server_application_projects_list).post(server_application_projects_post),
        )
        .route(
            "/api/server/application-projects/log",
            get(server_application_projects_log),
        )
        .route(
            "/api/server/demo-mode",
            get(server_demo_mode_get).put(server_demo_mode_put),
        )
        .route("/api/server/registered-apps", get(server_registered_apps))
        .route(
            "/api/server/site-software",
            get(server_site_software_get).put(server_site_software_put),
        )
        .route(
            "/api/server/site-software/{*rest}",
            get(server_site_software_sub_get).post(server_site_software_sub_post),
        )
        .route(
            "/api/server/plugins",
            get(server_plugins_list).post(server_plugins_install),
        )
        .route("/api/server/plugins/{name}", delete(server_plugins_delete))
        .route(
            "/api/server/plugins/{name}/package",
            get(server_plugins_package),
        )
        .route(
            "/api/server/plugin-generator",
            post(server_plugin_generator),
        )
        .route(
            "/api/server/themes",
            get(server_themes_list).post(server_themes_install),
        )
        .route("/api/server/themes/{id}", delete(server_themes_delete))
        .route("/api/server/themes/{id}/clone", post(server_themes_clone))
        .route(
            "/api/server/themes/{id}/package",
            get(server_themes_package),
        )
        .route(
            "/api/server/hooks",
            get(server_hooks_list).post(server_hooks_create),
        )
        .route(
            "/api/server/hooks/{id}",
            patch(server_hooks_patch).delete(server_hooks_delete),
        )
        .route("/api/server/hooks/{id}/move", post(server_hooks_move))
        .route(
            "/api/server/resolvers",
            get(server_op_get_resolvers).put(server_op_put_resolvers),
        )
        .route(
            "/api/server/domain-forwards",
            get(server_domain_forwards_list).post(server_domain_forwards_create),
        )
        .route(
            "/api/server/domain-forwards/{domain}",
            delete(server_domain_forwards_delete),
        )
        .route(
            "/api/server/domain-forwards/{domain}/certificate",
            post(server_domain_forwards_cert),
        )
        .route(
            "/api/server/role-profile",
            get(server_role_profile_get).put(server_role_profile_put),
        )
        .route(
            "/api/server/role-profile/review",
            post(server_role_profile_review),
        )
        .route(
            "/api/server/service-selection",
            get(server_service_selection_get).put(server_service_selection_put),
        )
        .route(
            "/api/server/system-mail",
            get(server_system_mail_get).put(server_system_mail_put),
        )
        .route(
            "/api/server/panel-tls",
            get(server_panel_tls_get).put(server_panel_tls_put),
        )
        .route(
            "/api/server/maintenance-schedule",
            get(server_maintenance_schedule_get).put(server_maintenance_schedule_put),
        )
        .route(
            "/api/server/update-preferences",
            get(server_update_preferences_get).put(server_update_preferences_put),
        )
}

async fn require_root_admin(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
    _method: &Method,
    _path: &str,
    action: &str,
) -> Result<CallerContext, ApiError> {
    require_entry_point(state, EntryPoint::Xwhm)?;
    let caller = state.authenticate_request(headers, meta).await?;
    forbid_mailbox_principal(&caller, "administrator access is required")?;
    state.assert_root(&caller, action).await?;
    Ok(caller)
}

async fn require_root_or_reseller(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
) -> Result<CallerContext, ApiError> {
    require_entry_point(state, EntryPoint::Xwhm)?;
    let caller = state.authenticate_request(headers, meta).await?;
    forbid_mailbox_principal(&caller, "administrator access is required")?;
    if !caller.is_root() && !caller.is_reseller() {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "administrator access is required",
        ));
    }
    Ok(caller)
}

async fn require_reseller_only(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
    message: &str,
) -> Result<CallerContext, ApiError> {
    require_entry_point(state, EntryPoint::Xwhm)?;
    let caller = state.authenticate_request(headers, meta).await?;
    forbid_mailbox_principal(&caller, message)?;
    if !caller.is_reseller() {
        return Err(ApiError::unchanged(ErrorCode::Forbidden, message));
    }
    Ok(caller)
}

async fn reseller_owned_account_ids(
    state: &AppState,
    caller: &CallerContext,
) -> Result<Vec<String>, ApiError> {
    let raw = state.store_read("accounts.list_scoped", json!({})).await?;
    let mut ids = Vec::new();
    if let Some(arr) = raw.get("accounts").and_then(Value::as_array) {
        for item in arr {
            if item.get("ownerId").and_then(Value::as_str) == Some(caller.principal_id())
                && let Some(id) = item.get("id").and_then(Value::as_str)
            {
                ids.push(id.to_owned());
            }
        }
    }
    Ok(ids)
}

async fn filter_dns_zones_for_caller(
    state: &AppState,
    caller: &CallerContext,
    mut res: Value,
) -> Result<Value, ApiError> {
    if caller.is_root() {
        return Ok(res);
    }
    let allowed_ids: Vec<String> = if caller.is_reseller() {
        reseller_owned_account_ids(state, caller).await?
    } else if let Some(aid) = caller.account_id() {
        let acct = state
            .assert_can_access_account(caller, aid, "dns.zone.list", true)
            .await?;
        state
            .assert_account_features(caller, &acct, &["zone-editor"])
            .await?;
        vec![acct.id]
    } else {
        Vec::new()
    };
    if let Some(obj) = res.as_object_mut()
        && let Some(Value::Array(zones)) = obj.get_mut("zones")
    {
        zones.retain(|z| {
            z.get("accountId")
                .and_then(Value::as_str)
                .is_some_and(|aid| allowed_ids.iter().any(|x| x == aid))
        });
    }
    Ok(res)
}

async fn authorize_dns_zone_access(
    state: &AppState,
    caller: &CallerContext,
    zone: &str,
    action: &str,
    tool_ids: &[&str],
    requested_account_id: Option<&str>,
    forbid_ownership_change: bool,
) -> Result<Option<Account>, ApiError> {
    forbid_mailbox_principal(caller, "mailbox accounts cannot access DNS zones")?;
    let zones_val = state.store_read("dns.zones.list", json!({})).await?;
    let existing_zone = zones_val
        .get("zones")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter().find(|z| {
                z.get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|n| n.eq_ignore_ascii_case(zone))
            })
        })
        .cloned();

    if caller.is_root() {
        if let Some(aid) = requested_account_id.filter(|s| !s.is_empty()) {
            let acct = state
                .assert_can_access_account(caller, aid, action, false)
                .await?;
            return Ok(Some(acct));
        }
        return Ok(None);
    }

    if let Some(z) = existing_zone {
        let Some(existing_aid) = z.get("accountId").and_then(Value::as_str) else {
            return Err(ApiError::unchanged(ErrorCode::NotFound, "zone not found"));
        };
        if forbid_ownership_change
            && let Some(req_aid) = requested_account_id
            && req_aid != existing_aid
        {
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "zone ownership cannot be changed",
            ));
        }
        let acct = state
            .assert_can_access_account(caller, existing_aid, action, true)
            .await?;
        if caller.is_user() {
            state
                .assert_account_features(caller, &acct, tool_ids)
                .await?;
        }
        return Ok(Some(acct));
    }

    let domains_val = state.store_read("domains.list", json!({})).await?;
    let domains_arr = domains_val
        .get("domains")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let target_aid = if caller.is_user() {
        let own_aid = caller.account_id().ok_or_else(|| {
            ApiError::unchanged(ErrorCode::Forbidden, "account ownership required")
        })?;
        if let Some(req_aid) = requested_account_id
            && req_aid != own_aid
        {
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "zone ownership cannot be changed",
            ));
        }
        own_aid.to_owned()
    } else if let Some(req_aid) = requested_account_id.filter(|s| !s.is_empty()) {
        req_aid.to_owned()
    } else {
        domains_arr
            .iter()
            .find(|d| {
                d.get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|n| n.eq_ignore_ascii_case(zone))
            })
            .and_then(|d| d.get("accountId").and_then(Value::as_str))
            .map(str::to_owned)
            .ok_or_else(|| ApiError::unchanged(ErrorCode::Forbidden, "zone ownership required"))?
    };

    let owns_domain = domains_arr.iter().any(|d| {
        d.get("accountId").and_then(Value::as_str) == Some(target_aid.as_str())
            && d.get("name")
                .and_then(Value::as_str)
                .is_some_and(|n| n.eq_ignore_ascii_case(zone))
    });
    if !owns_domain {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "domain does not belong to the target account",
        ));
    }
    let acct = state
        .assert_can_access_account(caller, &target_aid, action, true)
        .await?;
    if caller.is_user() {
        state
            .assert_account_features(caller, &acct, tool_ids)
            .await?;
    }
    Ok(Some(acct))
}

fn filter_owner_scoped_catalog(mut res: Value, list_key: &str, caller: &CallerContext) -> Value {
    if caller.is_root() {
        return res;
    }
    if let Some(obj) = res.as_object_mut()
        && let Some(Value::Array(items)) = obj.get_mut(list_key)
    {
        items.retain(|item| match item.get("ownerId") {
            None | Some(Value::Null) => true,
            Some(Value::String(owner)) => owner == caller.principal_id(),
            _ => false,
        });
    }
    res
}

async fn enforce_owner_scoped_catalog_mutation(
    state: &AppState,
    caller: &CallerContext,
    store_op: &str,
    list_key: &str,
    id: &str,
    what: &str,
) -> Result<(), ApiError> {
    if caller.is_root() {
        return Ok(());
    }
    let res = state.store_read(store_op, json!({})).await?;
    let Some(item) = res.get(list_key).and_then(Value::as_array).and_then(|arr| {
        arr.iter()
            .find(|x| x.get("id").and_then(Value::as_str) == Some(id))
    }) else {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            format!("{what} not found"),
        ));
    };
    if item.get("ownerId").and_then(Value::as_str) != Some(caller.principal_id()) {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            format!("resellers cannot modify global or foreign {what}"),
        ));
    }
    Ok(())
}

async fn verify_bulk_account_targets(
    state: &AppState,
    caller: &CallerContext,
    parsed: &Map<String, Value>,
) -> Result<(), ApiError> {
    if caller.is_root() {
        return Ok(());
    }
    let mut targets = Vec::new();
    for key in ["usernames", "accountIds", "accounts", "targets"] {
        if let Some(Value::Array(arr)) = parsed.get(key) {
            for item in arr {
                if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    targets.push(s.to_owned());
                } else if let Some(id) = item
                    .get("id")
                    .or_else(|| item.get("username"))
                    .and_then(Value::as_str)
                {
                    targets.push(id.to_owned());
                }
            }
        }
    }
    if targets.is_empty() {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "at least one account target is required",
        ));
    }
    for t in targets {
        let _ = state
            .assert_can_access_account(caller, &t, "accounts.bulk", false)
            .await?;
    }
    Ok(())
}

async fn server_overview(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    ensure_no_query(q.as_deref(), "this endpoint accepts no query selectors")?;
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/overview",
        "server.overview.read",
    )
    .await?;

    let (
        snap,
        active_gen,
        rollback_gen,
        host_info,
        host_services,
        host_drift,
        audit_res,
        auto_ssl,
        perf_res,
    ) = tokio::join!(
        state.store_read("snapshot.overview", json!({})),
        state.db_op(Some(&caller), "generations.latest_active", json!({})),
        state.db_op(Some(&caller), "generations.previous", json!({})),
        state.forward_agent_json(Some(&caller), Method::GET, "/host/info", None),
        state.forward_agent_json(Some(&caller), Method::GET, "/host/services", None),
        state.forward_agent_json(Some(&caller), Method::GET, "/host/drift", None),
        state.db_op(Some(&caller), "audit.list", json!({ "limit": 8 })),
        state.store_read("autossl.scheduler", json!({})),
        state.db_op(
            Some(&caller),
            "metrics.host_performance",
            json!({ "window": "24h" })
        ),
    );

    let snap_val = snap.unwrap_or_else(|_| json!({}));
    let host_info_val = host_info.ok();
    let host_services_val = host_services.ok();
    let host_drift_val = host_drift.ok();

    let host_sample = host_info_val.as_ref().map(|info| {
        let load = info.get("load");
        let memory = info.get("memory");
        let disk = info.get("disk");
        let inodes = info.get("inodes");
        let identity = info.get("identity");
        json!({
            "hostname": identity.and_then(|i| i.get("hostname")).cloned().unwrap_or(Value::Null),
            "load1": load.and_then(|l| l.get("load1")).cloned().unwrap_or(Value::Null),
            "load5": load.and_then(|l| l.get("load5")).cloned().unwrap_or(Value::Null),
            "load15": load.and_then(|l| l.get("load15")).cloned().unwrap_or(Value::Null),
            "cores": identity.and_then(|i| i.get("cores")).cloned().unwrap_or(Value::Null),
            "cpuModel": identity.and_then(|i| i.get("model")).cloned().unwrap_or(Value::Null),
            "memory": memory.cloned().unwrap_or(Value::Null),
            "disk": disk.cloned().unwrap_or(Value::Null),
            "inodes": inodes.cloned().unwrap_or(Value::Null),
            "system": identity.and_then(|i| i.get("system")).cloned().unwrap_or(Value::Null),
            "kernel": identity.and_then(|i| i.get("kernel")).cloned().unwrap_or(Value::Null),
            "uptimeSeconds": identity.and_then(|i| i.get("uptimeSeconds")).cloned().unwrap_or(Value::Null),
            "engine": identity.and_then(|i| i.get("engine")).cloned().unwrap_or(Value::Null),
            "panelVersion": identity.and_then(|i| i.get("version")).cloned().unwrap_or(Value::Null),
            "panelDomain": identity.and_then(|i| i.get("panelDomain")).cloned().unwrap_or(Value::Null),
            "sampledAt": info.get("sampledAt").cloned().unwrap_or(Value::Null),
            "enforcedLimits": identity.and_then(|i| i.get("enforcedLimits")).cloned().unwrap_or(Value::Null),
            "observedLimits": identity.and_then(|i| i.get("observedLimits")).cloned().unwrap_or(Value::Null),
        })
    });

    let services = host_services_val.as_ref().and_then(|v| {
        v.get("services").and_then(Value::as_array).map(|arr| {
            arr.iter()
                .filter_map(|row| {
                    let label = row.get("label").and_then(Value::as_str)?;
                    if label.is_empty() || label.len() > 80 {
                        return None;
                    }
                    let svc_state = row.get("state").and_then(Value::as_str).unwrap_or("");
                    let installed = matches!(svc_state, "active" | "inactive" | "failed");
                    let checked = installed || svc_state == "not-installed";
                    Some(json!({
                        "name": label,
                        "unit": row.get("unit").and_then(Value::as_str).unwrap_or(""),
                        "version": "",
                        "active": svc_state == "active",
                        "enabled": Value::Null,
                        "rssMb": Value::Null,
                        "role": "",
                        "installed": installed,
                        "checked": checked,
                    }))
                })
                .collect::<Vec<_>>()
        })
    });

    let drift_count = host_drift_val
        .as_ref()
        .and_then(|d| d.get("count").and_then(Value::as_u64));
    let drift_checked_at = host_drift_val
        .as_ref()
        .and_then(|d| d.get("checkedAt"))
        .cloned()
        .unwrap_or(Value::Null);

    let server_settings = snap_val
        .get("serverSettings")
        .cloned()
        .unwrap_or(Value::Null);
    let hostname = host_sample
        .as_ref()
        .and_then(|h| h.get("hostname"))
        .filter(|v| !v.is_null())
        .cloned()
        .or_else(|| server_settings.get("hostname").cloned())
        .unwrap_or(Value::Null);
    let panel_hostname = host_sample
        .as_ref()
        .and_then(|h| h.get("panelDomain"))
        .cloned()
        .unwrap_or(Value::Null);

    let active_val = active_gen.ok();
    let rollback_val = rollback_gen.ok();

    Ok(json_response(json!({
        "hostname": hostname,
        "panelHostname": panel_hostname,
        "hostSample": host_sample,
        "services": services,
        "driftCount": drift_count,
        "driftCheckedAt": drift_checked_at,
        "autoSsl": auto_ssl.ok().unwrap_or(Value::Null),
        "certificates": snap_val.get("certificates").cloned().unwrap_or_else(|| json!([])),
        "nearLimits": snap_val.get("nearLimits").cloned().unwrap_or_else(|| json!([])),
        "generationId": active_val.as_ref().and_then(|g| g.get("id")).cloned().unwrap_or(Value::Null),
        "generationActivatedAt": active_val.as_ref().and_then(|g| g.get("activatedAt")).cloned().unwrap_or(Value::Null),
        "rollbackGenerationId": rollback_val.as_ref().and_then(|g| g.get("id")).cloned().unwrap_or(Value::Null),
        "performanceHistory": perf_res.ok().unwrap_or(Value::Null),
        "recentAudit": audit_res.ok().and_then(|v| v.get("entries").cloned()).unwrap_or_else(|| json!([])),
        "serverSettings": server_settings,
    })))
}

async fn resellers_usage(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    ensure_no_query(q.as_deref(), "this endpoint accepts no query selectors")?;
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/resellers/usage",
        "resellers.usage.read",
    )
    .await?;
    let res = state
        .store_read("resellers.usage", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn server_security_access_summary(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    ensure_no_query(q.as_deref(), "this endpoint accepts no query selectors")?;
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/security/access-summary",
        "server.security.access_summary",
    )
    .await?;
    let res = state
        .store_read("server.security.access_summary", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_php_fpm_summary(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    ensure_no_query(q.as_deref(), "this endpoint accepts no query selectors")?;
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/php/fpm-summary",
        "server.php.read",
    )
    .await?;
    let res = state
        .store_read("server.php.fpm_summary", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_ips_overview(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    ensure_no_query(q.as_deref(), "this endpoint accepts no query selectors")?;
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/ips/overview",
        "server.ips.overview",
    )
    .await?;
    let res = state.store_read("server.ips.overview", json!({})).await?;
    Ok(json_response(res))
}

async fn server_plan_features_plugins(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    ensure_no_query(q.as_deref(), "this endpoint accepts no query selectors")?;
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let res = state
        .store_read("server.plan_features.plugins", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn admin_preferences_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let res = state
        .store_read("admin_preferences.get", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn admin_preferences_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "admin_preferences.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn admin_favorites_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/admin/favorites",
        "admin.favorites.read",
    )
    .await?;
    let res = state
        .store_read("admin_favorites.get", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn admin_favorites_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/admin/favorites",
        "admin.favorites.update",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "admin_favorites.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn admin_notifications_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/admin/notifications",
        "admin.notifications.read",
    )
    .await?;
    let res = state
        .store_read("admin_notifications.list", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn admin_notifications_read(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/admin/notifications/read",
        "admin.notifications.read",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "admin_notifications.read", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn search_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let query = ensure_allowed_single_query(
        q.as_deref(),
        &["q", "kind"],
        "search accepts only q and kind",
    )?;
    let term = query.get("q").map(String::as_str).unwrap_or("").trim();
    if term.is_empty() {
        return Ok(json_response(json!({ "hits": [] })));
    }
    let kind = query
        .get("kind")
        .filter(|k| matches!(k.as_str(), "account" | "domain" | "reseller" | "plan"));
    let res = state
        .db_op(
            Some(&caller),
            "search.index",
            json!({ "caller": caller, "q": term, "kind": kind }),
        )
        .await?;
    Ok(json_response(res))
}

async fn metrics_export_read(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/metrics",
        "metrics.read",
    )
    .await?;
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/monitoring/metrics", None)
        .await?;
    Ok(json_response(res))
}

async fn setup_wizard_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/setup/wizard",
        "setup.wizard",
    )
    .await?;
    let res = state
        .store_read("setup.wizard.get", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn setup_wizard_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/setup/wizard",
        "setup.wizard",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "setup.wizard.post", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn setup_wizard_complete(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/setup/wizard/complete",
        "setup.wizard",
    )
    .await?;
    let res = state
        .store_mutate(&caller, "setup.wizard.complete", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_settings_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/settings",
        "server.settings.read",
    )
    .await?;
    let res = state.store_read("server.settings.get", json!({})).await?;
    Ok(json_response(res))
}

async fn server_settings_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/settings",
        "server.settings.update",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.settings.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn server_settings_index(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/settings-index",
        "server.settings.read",
    )
    .await?;
    let res = state.store_read("server.settings_index", json!({})).await?;
    Ok(json_response(res))
}

async fn server_hostname_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/hostname",
        "server.hostname_change",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let hostname = parsed
        .get("hostname")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, "hostname is required"))?;
    let _ = normalize_domain_name(hostname)?;
    let res = state
        .store_mutate(&caller, "server.hostname.set", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn server_quotas_init(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/quotas/init",
        "server.quota_init",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/quota/initialize",
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_info_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/info",
        "server.info",
    )
    .await?;
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/info", None)
        .await?;
    Ok(json_response(res))
}

async fn server_drift_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/drift",
        "server.drift",
    )
    .await?;
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/drift", None)
        .await?;
    Ok(json_response(res))
}

async fn server_services_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/services",
        "server.services",
    )
    .await?;
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/services", None)
        .await?;
    Ok(json_response(res))
}

async fn server_services_sub_get(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/services/{rest}"),
        "server.services",
    )
    .await?;
    let suffix = q.map(|s| format!("?{s}")).unwrap_or_default();
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/services/{rest}{suffix}"),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn server_services_sub_post(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/services/{rest}"),
        "server.services.manage",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/host/services/{rest}"),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn generations_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    ensure_no_query(q.as_deref(), "generation history does not accept selectors")?;
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/generations",
        "generations.list",
    )
    .await?;
    let res = state
        .db_op(
            Some(&caller),
            "generations.workspace",
            json!({ "caller": caller }),
        )
        .await?;
    Ok(json_response(res))
}

async fn generations_rollback(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    ensure_no_query(
        q.as_deref(),
        "a canonical positive generation ID without selectors is required",
    )?;
    let gen_id: u64 = id
        .parse()
        .ok()
        .filter(|&n| n >= 1 && id.as_bytes()[0] != b'0')
        .ok_or_else(|| {
            ApiError::unchanged(
                ErrorCode::Validation,
                "a canonical positive generation ID without selectors is required",
            )
        })?;
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/generations/{gen_id}/rollback"),
        "generations.rollback",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/generations/{gen_id}/rollback"),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn reconcile_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/reconcile",
        "reconcile",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let force = parsed
        .get("force")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let res = state.reconcile(&caller, force, None).await?;
    Ok(json_response(res))
}

async fn audit_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let res = state
        .db_op(
            Some(&caller),
            "audit.list_scoped",
            json!({ "caller": caller, "query": q.unwrap_or_default() }),
        )
        .await?;
    Ok(json_response(res))
}

async fn jobs_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/jobs",
        "jobs.list",
    )
    .await?;
    let res = state
        .db_op(
            Some(&caller),
            "jobs.list",
            json!({ "query": q.unwrap_or_default() }),
        )
        .await?;
    Ok(json_response(res))
}

async fn jobs_get(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/jobs/{id}"),
        "jobs.read",
    )
    .await?;
    let res = state
        .db_op(Some(&caller), "jobs.get", json!({ "id": id }))
        .await?;
    Ok(json_response(res))
}

async fn jobs_log(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/jobs/{id}/log"),
        "jobs.read",
    )
    .await?;
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, &format!("/jobs/{id}/log"), None)
        .await?;
    Ok(json_response(res))
}

async fn jobs_cancel(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/jobs/{id}/cancel"),
        "jobs.cancel",
    )
    .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/jobs/{id}/cancel"),
            Some(json!({})),
        )
        .await?;
    Ok(json_response(res))
}

async fn accounts_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    forbid_mailbox_principal(&caller, "hosting account access is required")?;
    let query = ensure_allowed_single_query(
        q.as_deref(),
        &["includeUsage"],
        "invalid accounts query selector",
    )?;
    if let Some(usage) = query.get("includeUsage") {
        if usage != "1" {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "includeUsage must be 1",
            ));
        }
        if !caller.is_root() {
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "root role is required for account usage observations",
            ));
        }
        let res = state
            .store_read("accounts.list_with_usage", json!({ "caller": caller }))
            .await?;
        return Ok(json_response(res));
    }
    let res = state
        .store_read("accounts.list_scoped", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn accounts_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let mut parsed = parse_json_object(&body)?;
    if caller.is_reseller() {
        if let Some(req_owner) = parsed.get("ownerId").and_then(Value::as_str)
            && req_owner != caller.principal_id()
        {
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "resellers can only create accounts under their own ownership",
            ));
        }
        parsed.insert(
            "ownerId".to_owned(),
            Value::String(caller.principal_id().to_owned()),
        );
    }
    let idempotency_key = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let res = state
        .store_mutate(
            &caller,
            "accounts.create",
            json!({ "caller": caller, "body": parsed, "idempotencyKey": idempotency_key }),
        )
        .await?;
    let status = if res.get("status").and_then(Value::as_str) == Some("accepted") {
        StatusCode::ACCEPTED
    } else {
        StatusCode::CREATED
    };
    Ok(json_status(res, status))
}

async fn accounts_preflight(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let res = state
        .store_read(
            "accounts.preflight",
            json!({ "caller": caller, "query": q.unwrap_or_default() }),
        )
        .await?;
    Ok(json_response(res))
}

async fn accounts_health(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/accounts/health",
        "accounts.health",
    )
    .await?;
    let res = state
        .store_read("accounts.health", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn accounts_repair_preview(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/accounts/repair/preview",
        "accounts.repair.preview",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/accounts/repair/preview",
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn accounts_repair_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/accounts/repair/run",
        "accounts.repair.run",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/accounts/repair/run",
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn accounts_admin_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/accounts/admin",
        "accounts.admin.read",
    )
    .await?;
    let res = state
        .store_read("accounts.admin.get", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn accounts_admin_password_change(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/accounts/admin/password-change",
        "accounts.admin.password_change",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "accounts.admin.password_change",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn accounts_disk_quotas(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let mut res = state
        .store_read("accounts.disk_quotas", json!({ "caller": caller }))
        .await?;
    if caller.is_reseller()
        && let Some(obj) = res.as_object_mut()
        && let Some(Value::Array(accts)) = obj.get_mut("accounts")
    {
        accts.retain(|a| a.get("ownerId").and_then(Value::as_str) == Some(caller.principal_id()));
    }
    Ok(json_response(res))
}

async fn accounts_bandwidth_custom(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/accounts/bandwidth/custom",
        "accounts.bandwidth",
    )
    .await?;
    let res = state
        .store_read("accounts.bandwidth.custom", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn accounts_bandwidth_relief(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/accounts/bandwidth/relief",
        "accounts.bandwidth",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "accounts.bandwidth.relief",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn accounts_bandwidth_reset(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/accounts/bandwidth/reset",
        "accounts.bandwidth",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "accounts.bandwidth.reset",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn accounts_bulk_terminate(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let parsed = parse_json_object(&body)?;
    verify_bulk_account_targets(&state, &caller, &parsed).await?;
    let res = state
        .store_mutate(
            &caller,
            "accounts.bulk.terminate",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn accounts_bulk_action(
    State(state): State<AppState>,
    Path(action): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !matches!(
        action.as_str(),
        "suspend" | "unsuspend" | "plan" | "owner" | "shell"
    ) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "bulk action not found",
        ));
    }
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let parsed = parse_json_object(&body)?;
    verify_bulk_account_targets(&state, &caller, &parsed).await?;
    let res = state
        .store_mutate(
            &caller,
            &format!("accounts.bulk.{action}"),
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn accounts_operation_get(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let res = state
        .db_op(
            Some(&caller),
            "accounts.operation.get",
            json!({ "caller": caller, "id": id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn accounts_skeleton_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let res = state
        .store_read("accounts.skeleton.get", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn accounts_skeleton_file_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "accounts.skeleton.put",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn accounts_skeleton_file_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "accounts.skeleton.delete",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn accounts_web_templates_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let res = state
        .store_read("accounts.web_templates.get", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn accounts_web_templates_put(
    State(state): State<AppState>,
    Path(kind): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "accounts.web_templates.put",
            json!({ "caller": caller, "kind": kind, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn accounts_web_templates_delete(
    State(state): State<AppState>,
    Path(kind): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let res = state
        .store_mutate(
            &caller,
            "accounts.web_templates.delete",
            json!({ "caller": caller, "kind": kind }),
        )
        .await?;
    Ok(json_response(res))
}

async fn accounts_enhancements_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let res = state
        .store_read("accounts.enhancements.list", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn accounts_get(
    State(state): State<AppState>,
    Path(account): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let target = state
        .assert_can_access_account(&caller, &account, "account.read", true)
        .await?;
    let domains = state
        .store_read("domains.list", json!({ "accountId": target.id }))
        .await?;
    Ok(json_response(json!({
        "account": target,
        "domains": domains.get("domains").cloned().unwrap_or_else(|| json!([])),
    })))
}

async fn accounts_update(
    State(state): State<AppState>,
    Path(account): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xwhm)?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let target = state
        .assert_can_access_account(&caller, &account, "account.update", false)
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "accounts.update",
            json!({ "caller": caller, "accountId": target.id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn accounts_delete(
    State(state): State<AppState>,
    Path(account): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xwhm)?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let target = state
        .assert_can_access_account(&caller, &account, "account.delete", false)
        .await?;
    let parsed = parse_json_object(&body)?;
    reject_unknown_keys(&parsed, &["confirmUsername"], "account termination")?;
    if parsed.get("confirmUsername").and_then(Value::as_str) != Some(target.username.as_str()) {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "confirmation must match the account username",
        ));
    }
    let dbs: Vec<String> = state
        .store
        .list_databases(Some(&target.id))
        .unwrap_or_default()
        .into_iter()
        .map(|d| d.name)
        .collect();
    let db_users: Vec<String> = state
        .store
        .list_database_users(Some(&target.id))
        .unwrap_or_default()
        .into_iter()
        .map(|u| u.name)
        .collect();
    let res = state
        .store_mutate(
            &caller,
            "accounts.delete",
            json!({ "caller": caller, "accountId": target.id, "confirmUsername": target.username }),
        )
        .await?;
    if state.config.agent_socket_path.exists()
        && let Err(err) = state
            .forward_agent_json(
                None,
                Method::POST,
                &format!("/host/accounts/{}/cleanup", target.username),
                Some(json!({
                    "uid": target.uid,
                    "home": target.home,
                    "databases": dbs,
                    "dbUsers": db_users,
                })),
            )
            .await
    {
        tracing::error!(
            username = %target.username,
            error = ?err,
            "account host cleanup failed after account deletion"
        );
        return Err(err);
    }
    Ok(json_response(res))
}

async fn accounts_suspend(
    State(state): State<AppState>,
    Path(account): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xwhm)?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let target = state
        .assert_can_access_account(&caller, &account, "account.suspend", false)
        .await?;
    let parsed = parse_json_object(&body)?;
    reject_unknown_keys(&parsed, &["reason", "lock"], "account suspension")?;
    let res = state
        .store_mutate(
            &caller,
            "accounts.suspend",
            json!({ "caller": caller, "accountId": target.id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn accounts_unsuspend(
    State(state): State<AppState>,
    Path(account): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xwhm)?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let target = state
        .assert_can_access_account(&caller, &account, "account.unsuspend", false)
        .await?;
    let parsed = parse_json_object(&body)?;
    reject_unknown_keys(&parsed, &["reason", "lock"], "account unsuspension")?;
    let res = state
        .store_mutate(
            &caller,
            "accounts.unsuspend",
            json!({ "caller": caller, "accountId": target.id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn accounts_password(
    State(state): State<AppState>,
    Path(account): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xwhm)?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let target = state
        .assert_can_access_account(&caller, &account, "account.password", false)
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "accounts.password",
            json!({ "caller": caller, "accountId": target.id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn accounts_ip_change(
    State(state): State<AppState>,
    Path(account): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xwhm)?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let target = state
        .assert_can_access_account(&caller, &account, "account.ip", false)
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "accounts.ip",
            json!({ "caller": caller, "accountId": target.id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn accounts_ipv6_assign(
    State(state): State<AppState>,
    Path(account): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xwhm)?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let target = state
        .assert_can_access_account(&caller, &account, "account.ipv6", false)
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "accounts.ipv6",
            json!({ "caller": caller, "accountId": target.id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn accounts_limits_patch(
    State(state): State<AppState>,
    Path(account): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xwhm)?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let target = state
        .assert_can_access_account(&caller, &account, "account.update", false)
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "accounts.limits",
            json!({ "caller": caller, "accountId": target.id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn accounts_rearrange(
    State(state): State<AppState>,
    Path(account): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xwhm)?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let target = state
        .assert_can_access_account(&caller, &account, "account.update", false)
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/host/accounts/{}/rearrange", target.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn accounts_rearrange_recover(
    State(state): State<AppState>,
    Path(account): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xwhm)?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let target = state
        .assert_can_access_account(&caller, &account, "account.update", false)
        .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::DELETE,
            &format!("/host/accounts/{}/rearrange", target.username),
            Some(json!({})),
        )
        .await?;
    Ok(json_response(res))
}

async fn accounts_enhancements_set(
    State(state): State<AppState>,
    Path(account): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xwhm)?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let target = state
        .assert_can_access_account(&caller, &account, "account.update", false)
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "accounts.enhancements.set",
            json!({ "caller": caller, "accountId": target.id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn feature_lists_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let res = state
        .store_read("feature_lists.list", json!({ "caller": caller }))
        .await?;
    Ok(json_response(filter_owner_scoped_catalog(
        res,
        "featureLists",
        &caller,
    )))
}

async fn feature_lists_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let mut parsed = parse_json_object(&body)?;
    if caller.is_reseller() {
        if let Some(req_owner) = parsed.get("ownerId").and_then(Value::as_str)
            && req_owner != caller.principal_id()
        {
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "resellers can only create feature lists for themselves",
            ));
        }
        parsed.insert(
            "ownerId".to_owned(),
            Value::String(caller.principal_id().to_owned()),
        );
    }
    let res = state
        .store_mutate(
            &caller,
            "feature_lists.create",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn feature_lists_update(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "feature list not found",
        ));
    }
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    enforce_owner_scoped_catalog_mutation(
        &state,
        &caller,
        "feature_lists.list",
        "featureLists",
        &id,
        "feature list",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "feature_lists.update",
            json!({ "caller": caller, "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn feature_lists_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "feature list not found",
        ));
    }
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    enforce_owner_scoped_catalog_mutation(
        &state,
        &caller,
        "feature_lists.list",
        "featureLists",
        &id,
        "feature list",
    )
    .await?;
    let res = state
        .store_mutate(
            &caller,
            "feature_lists.delete",
            json!({ "caller": caller, "id": id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn plans_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let res = state
        .store_read("plans.list", json!({ "caller": caller }))
        .await?;
    Ok(json_response(filter_owner_scoped_catalog(
        res, "plans", &caller,
    )))
}

async fn plans_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let mut parsed = parse_json_object(&body)?;
    if caller.is_reseller() {
        if let Some(req_owner) = parsed.get("ownerId").and_then(Value::as_str)
            && req_owner != caller.principal_id()
        {
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "resellers can only create plans for themselves",
            ));
        }
        parsed.insert(
            "ownerId".to_owned(),
            Value::String(caller.principal_id().to_owned()),
        );
    }
    let res = state
        .store_mutate(
            &caller,
            "plans.create",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn plans_update(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(ErrorCode::NotFound, "plan not found"));
    }
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    enforce_owner_scoped_catalog_mutation(&state, &caller, "plans.list", "plans", &id, "plan")
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "plans.update",
            json!({ "caller": caller, "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn plans_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(ErrorCode::NotFound, "plan not found"));
    }
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    enforce_owner_scoped_catalog_mutation(&state, &caller, "plans.list", "plans", &id, "plan")
        .await?;
    let res = state
        .store_mutate(
            &caller,
            "plans.delete",
            json!({ "caller": caller, "id": id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn resellers_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    if !caller.is_reseller() {
        state.assert_root(&caller, "resellers.list").await?;
    }
    let mut res = state
        .store_read("resellers.list", json!({ "caller": caller }))
        .await?;
    if caller.is_reseller()
        && let Some(obj) = res.as_object_mut()
        && let Some(Value::Array(items)) = obj.get_mut("resellers")
    {
        items.retain(|r| r.get("id").and_then(Value::as_str) == Some(caller.principal_id()));
    }
    Ok(json_response(res))
}

async fn resellers_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/resellers",
        "resellers.create",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "resellers.create",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn resellers_acl_lists_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/resellers/acl-lists",
        "resellers.acl.read",
    )
    .await?;
    let res = state
        .store_read("resellers.acl_lists.get", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn resellers_acl_lists_put(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        &format!("/api/resellers/acl-lists/{name}"),
        "resellers.acl.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "resellers.acl_lists.put",
            json!({ "name": name, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn resellers_acl_lists_delete(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/resellers/acl-lists/{name}"),
        "resellers.acl.delete",
    )
    .await?;
    let res = state
        .store_mutate(
            &caller,
            "resellers.acl_lists.delete",
            json!({ "name": name }),
        )
        .await?;
    Ok(json_response(res))
}

async fn resellers_acl_lists_apply(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/resellers/acl-lists/{name}/apply"),
        "resellers.acl.apply",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "resellers.acl_lists.apply",
            json!({ "name": name, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn resellers_email(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/resellers/email",
        "resellers.email",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "resellers.email", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn resellers_web_stats_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_reseller_only(
        &state,
        &headers,
        meta.as_deref(),
        "a reseller locks statistics engines for its own accounts",
    )
    .await?;
    let res = state
        .store_read("resellers.web_stats.get", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn resellers_web_stats_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_reseller_only(
        &state,
        &headers,
        meta.as_deref(),
        "a reseller locks statistics engines for its own accounts",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "resellers.web_stats.put",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn resellers_update(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "reseller not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PATCH,
        &format!("/api/resellers/{id}"),
        "resellers.modify",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "resellers.update",
            json!({ "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn resellers_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "reseller not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/resellers/{id}"),
        "resellers.modify",
    )
    .await?;
    let res = state
        .store_mutate(&caller, "resellers.delete", json!({ "id": id }))
        .await?;
    Ok(json_response(res))
}

async fn resellers_suspend(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "reseller not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/resellers/{id}/suspend"),
        "resellers.suspend",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "resellers.suspend",
            json!({ "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn resellers_unsuspend(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "reseller not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/resellers/{id}/unsuspend"),
        "resellers.unsuspend",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "resellers.unsuspend",
            json!({ "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn ips_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let query_map = ensure_allowed_single_query(
        q.as_deref(),
        &["view", "planId", "ownerId"],
        "ips listing accepts only view, planId, and ownerId",
    )?;
    if caller.is_reseller()
        && let Some(req_owner) = query_map.get("ownerId")
        && req_owner != caller.principal_id()
    {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "resellers cannot inspect another owner's IP allocation",
        ));
    }
    let res = state
        .store_read(
            "ips.list",
            json!({ "caller": caller, "query": q.unwrap_or_default() }),
        )
        .await?;
    Ok(json_response(res))
}

async fn ips_save(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/ips",
        "ips.save",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    if parsed.get("address").and_then(Value::as_str).is_none() {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "address must be an IP address string",
        ));
    }
    let res = state
        .store_mutate(&caller, "ips.save", Value::Object(parsed))
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn ips_ranges_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/ips/ranges",
        "ips.read",
    )
    .await?;
    let res = state.store_read("ips.ranges.get", json!({})).await?;
    Ok(json_response(res))
}

async fn ips_ranges_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/ips/ranges",
        "ips.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "ips.ranges.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn ips_usage_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/ips/usage",
        "ips.read",
    )
    .await?;
    let res = state.store_read("ips.usage", json!({})).await?;
    Ok(json_response(res))
}

async fn ips_change_many(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/ips/change-many",
        "ips.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "ips.change_many", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn ips_migrate(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/ips/migrate",
        "ips.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "ips.migrate", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn ips_rebuild(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/ips/rebuild",
        "ips.write",
    )
    .await?;
    let res = state
        .store_mutate(&caller, "ips.rebuild", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn ips_update(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "IP pool entry not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PATCH,
        &format!("/api/ips/{id}"),
        "ips.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "ips.update", json!({ "id": id, "body": parsed }))
        .await?;
    Ok(json_response(res))
}

async fn ips_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "IP pool entry not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/ips/{id}"),
        "ips.delete",
    )
    .await?;
    let res = state
        .store_mutate(&caller, "ips.delete", json!({ "id": id }))
        .await?;
    Ok(json_response(res))
}

async fn domains_bulk_actions(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/domains/bulk-actions",
        "domains.bulk",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "domains.bulk_actions", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn dns_zones_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    forbid_mailbox_principal(&caller, "mailbox accounts cannot access DNS zones")?;
    let res = state
        .store_read("dns.zones.list", json!({ "caller": caller }))
        .await?;
    let scoped = filter_dns_zones_for_caller(&state, &caller, res).await?;
    Ok(json_response(scoped))
}

async fn dns_zones_put(
    State(state): State<AppState>,
    Path(zone_name): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let zone = normalize_domain_name(&zone_name)?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let mut parsed = parse_json_object(&body)?;
    let req_aid = parsed
        .get("accountId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if let Some(acct) = authorize_dns_zone_access(
        &state,
        &caller,
        &zone,
        "dns.zone.save",
        &["zone-editor"],
        req_aid.as_deref(),
        true,
    )
    .await?
        && caller.is_user()
    {
        parsed.insert("accountId".to_owned(), Value::String(acct.id));
    }
    let res = state
        .store_mutate(
            &caller,
            "dns.zones.put",
            json!({ "caller": caller, "zone": zone, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn dns_zones_delete(
    State(state): State<AppState>,
    Path(zone_name): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let zone = normalize_domain_name(&zone_name)?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let _ = authorize_dns_zone_access(
        &state,
        &caller,
        &zone,
        "dns.zone.delete",
        &["zone-editor"],
        None,
        false,
    )
    .await?;
    let has_content_type = headers.contains_key(header::CONTENT_TYPE);
    let parsed = if has_content_type {
        Some(parse_json_object(&body)?)
    } else {
        None
    };
    let res = state
        .store_mutate(
            &caller,
            "dns.zones.delete",
            json!({ "caller": caller, "zone": zone, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn dns_dnssec_get(
    State(state): State<AppState>,
    Path(zone_name): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let zone = normalize_domain_name(&zone_name)?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let _ = authorize_dns_zone_access(
        &state,
        &caller,
        &zone,
        "dns.dnssec.read",
        &["dnssec"],
        None,
        false,
    )
    .await?;
    let res = state
        .store_read("dns.dnssec.get", json!({ "caller": caller, "zone": zone }))
        .await?;
    Ok(json_response(res))
}

async fn dns_dnssec_post(
    State(state): State<AppState>,
    Path(zone_name): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let zone = normalize_domain_name(&zone_name)?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let _ = authorize_dns_zone_access(
        &state,
        &caller,
        &zone,
        "dns.dnssec.manage",
        &["dnssec"],
        None,
        false,
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "dns.dnssec.post",
            json!({ "caller": caller, "zone": zone, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn dns_zone_file_get(
    State(state): State<AppState>,
    Path(zone_name): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let zone = normalize_domain_name(&zone_name)?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let _ = authorize_dns_zone_access(
        &state,
        &caller,
        &zone,
        "dns.zone_file.read",
        &["dns-zone-manager"],
        None,
        false,
    )
    .await?;
    let res = state
        .store_read(
            "dns.zone_file.get",
            json!({ "caller": caller, "zone": zone }),
        )
        .await?;
    Ok(json_response(res))
}

async fn dns_zone_file_preview(
    State(state): State<AppState>,
    Path(zone_name): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let zone = normalize_domain_name(&zone_name)?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let _ = authorize_dns_zone_access(
        &state,
        &caller,
        &zone,
        "dns.zone_file.preview",
        &["dns-zone-manager"],
        None,
        false,
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "dns.zone_file.preview",
            json!({ "caller": caller, "zone": zone, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn dns_templates_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    forbid_mailbox_principal(&caller, "mailbox accounts cannot access DNS templates")?;
    if let Some(aid) = caller.account_id() {
        let acct = state
            .assert_can_access_account(&caller, aid, "dns.templates.read", true)
            .await?;
        state
            .assert_account_features(&caller, &acct, &["zone-editor"])
            .await?;
    }
    let res = state
        .store_read("dns.templates.get", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn dns_templates_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    state.assert_root(&caller, "dns.templates.update").await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "dns.templates.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn dns_templates_apply(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let parsed = parse_json_object(&body)?;
    let raw_domain = parsed
        .get("domain")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, "domain is required"))?;
    let domain = normalize_domain_name(raw_domain)?;
    let req_aid = parsed.get("accountId").and_then(Value::as_str);
    let _ = authorize_dns_zone_access(
        &state,
        &caller,
        &domain,
        "dns.template.apply",
        &["zone-editor"],
        req_aid,
        false,
    )
    .await?;
    let res = state
        .store_mutate(
            &caller,
            "dns.templates.apply",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn dns_email_auth_batch(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/dns/email-auth/batch",
        "dns.email_auth.batch",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "dns.email_auth.batch",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn dns_cleanup(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    state.assert_root(&caller, "dns.cleanup").await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "dns.cleanup", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn firewall_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/firewall",
        "firewall.read",
    )
    .await?;
    let res = state
        .store_read("firewall.get", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn firewall_policy_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/firewall/policy",
        "firewall.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "firewall.policy.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn firewall_rules_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/firewall/rules",
        "firewall.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "firewall.rules.create", Value::Object(parsed))
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn firewall_rules_update(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PATCH,
        &format!("/api/firewall/rules/{id}"),
        "firewall.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "firewall.rules.update",
            json!({ "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn firewall_rules_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/firewall/rules/{id}"),
        "firewall.write",
    )
    .await?;
    let res = state
        .store_mutate(&caller, "firewall.rules.delete", json!({ "id": id }))
        .await?;
    Ok(json_response(res))
}

async fn firewall_bans_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/firewall/bans",
        "firewall.read",
    )
    .await?;
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/firewall/bans", None)
        .await?;
    Ok(json_response(res))
}

async fn firewall_bans_unban(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/firewall/bans/unban",
        "firewall.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/firewall/bans/unban",
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn firewall_confirm(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/firewall/confirm",
        "firewall.write",
    )
    .await?;
    let res = state
        .store_mutate(&caller, "firewall.confirm", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn firewall_export(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/firewall/export",
        "firewall.read",
    )
    .await?;
    let res = state.store_read("firewall.export", json!({})).await?;
    Ok(json_response(res))
}

async fn firewall_import(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/firewall/import",
        "firewall.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "firewall.import", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn firewall_staged_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/firewall/staged",
        "firewall.read",
    )
    .await?;
    let res = state.store_read("firewall.staged.get", json!({})).await?;
    Ok(json_response(res))
}

async fn firewall_staged_apply(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/firewall/staged/apply",
        "firewall.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "firewall.staged.apply", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

fn validate_prefix_list_name(name: &str) -> Result<(), ApiError> {
    if name.is_empty()
        || name.len() > 64
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "prefix list name is invalid",
        ));
    }
    Ok(())
}

async fn firewall_prefix_list_get(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    validate_prefix_list_name(&name)?;
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/firewall/prefix-lists/{name}"),
        "firewall.read",
    )
    .await?;
    let res = state
        .store_read("firewall.prefix_lists.get", json!({ "name": name }))
        .await?;
    Ok(json_response(res))
}

async fn firewall_prefix_list_put(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    validate_prefix_list_name(&name)?;
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        &format!("/api/firewall/prefix-lists/{name}"),
        "firewall.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "firewall.prefix_lists.put",
            json!({ "name": name, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn firewall_prefix_list_delete(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    validate_prefix_list_name(&name)?;
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/firewall/prefix-lists/{name}"),
        "firewall.write",
    )
    .await?;
    let res = state
        .store_mutate(
            &caller,
            "firewall.prefix_lists.delete",
            json!({ "name": name }),
        )
        .await?;
    Ok(json_response(res))
}

async fn security_workspace_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/security/workspace",
        "security.workspace",
    )
    .await?;
    let res = state.store_read("security.workspace", json!({})).await?;
    Ok(json_response(res))
}

async fn security_ssh_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/security/ssh",
        "security.workspace",
    )
    .await?;
    let query = ensure_allowed_single_query(
        q.as_deref(),
        &["window"],
        "security/ssh accepts only window",
    )?;
    let window = query.get("window").map(String::as_str).unwrap_or("24h");
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/security/ssh?window={window}"),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn security_ssh_keys_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/security/ssh/keys",
        "security.workspace",
    )
    .await?;
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/security/ssh/keys", None)
        .await?;
    Ok(json_response(res))
}

async fn security_ssh_keys_add(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/security/ssh/keys",
        "security.workspace",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "security.ssh_keys.add", Value::Object(parsed))
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn security_ssh_keys_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        "/api/security/ssh/keys",
        "security.workspace",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "security.ssh_keys.delete", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn certificate_workspace_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let res = state
        .store_read("certificate_workspace.get", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn certificate_workspace_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/certificate-workspace",
        "server.ssl.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "certificate_workspace.post",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn certificate_workspace_sub_get(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let res = state
        .store_read(
            "certificate_workspace.sub",
            json!({ "caller": caller, "path": rest }),
        )
        .await?;
    Ok(json_response(res))
}

async fn certificate_workspace_sub_post(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/certificate-workspace/{rest}"),
        "server.ssl.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "certificate_workspace.sub",
            json!({ "caller": caller, "path": rest, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn certificate_workspace_sub_delete(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/certificate-workspace/{rest}"),
        "server.ssl.write",
    )
    .await?;
    let res = state
        .store_mutate(
            &caller,
            "certificate_workspace.delete",
            json!({ "caller": caller, "id": rest, "path": rest }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_ssl_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/ssl",
        "server.ssl.read",
    )
    .await?;
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/ssl", None)
        .await?;
    Ok(json_response(res))
}

async fn server_autossl_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/ssl/autossl/run",
        "server.ssl.autossl",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/ssl/autossl/run",
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_ssl_cert_install(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/ssl/certificates/{id}/install"),
        "server.ssl.install",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/host/ssl/certificates/{id}/install"),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_ssl_create(
    State(state): State<AppState>,
    Path(kind): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !matches!(kind.as_str(), "keys" | "csrs" | "certificates") {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "server SSL resource not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/ssl/{kind}"),
        "server.ssl.create",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/host/ssl/{kind}"),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn server_ssl_get(
    State(state): State<AppState>,
    Path((kind, id)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    if !matches!(kind.as_str(), "keys" | "csrs" | "certificates") {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "server SSL resource not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/ssl/{kind}/{id}"),
        "server.ssl.read",
    )
    .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/ssl/{kind}/{id}"),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn server_ssl_rename(
    State(state): State<AppState>,
    Path((kind, id)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !matches!(kind.as_str(), "keys" | "csrs" | "certificates") {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "server SSL resource not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PATCH,
        &format!("/api/server/ssl/{kind}/{id}"),
        "server.ssl.update",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::PATCH,
            &format!("/host/ssl/{kind}/{id}"),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_ssl_delete(
    State(state): State<AppState>,
    Path((kind, id)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    if !matches!(kind.as_str(), "keys" | "csrs" | "certificates") {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "server SSL resource not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/server/ssl/{kind}/{id}"),
        "server.ssl.delete",
    )
    .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::DELETE,
            &format!("/host/ssl/{kind}/{id}"),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn server_terminal_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/terminal",
        "server.terminal.read",
    )
    .await?;
    let res = state
        .db_op(
            Some(&caller),
            "terminal.server_status",
            json!({ "caller": caller }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_terminal_ticket(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/terminal",
        "server.terminal.open",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .db_op(
            Some(&caller),
            "terminal.server_ticket",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn server_terminal_revoke(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        "/api/server/terminal",
        "server.terminal.revoke",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .db_op(
            Some(&caller),
            "terminal.server_revoke",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_ssh_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/ssh",
        "server.ssh.read",
    )
    .await?;
    let res = state
        .store_read("server.ssh.get", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn server_ssh_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/ssh",
        "server.ssh.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.ssh.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn server_ssh_login_alarm_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/ssh/login-alarm",
        "server.ssh.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.ssh.login_alarm", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn server_ssh_service_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/ssh/service",
        "server.ssh.service",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/ssh/service",
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn mail_ips_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/mail/ips",
        "mail.ips.read",
    )
    .await?;
    let res = state.store_read("mail.ips.get", json!({})).await?;
    Ok(json_response(res))
}

async fn mail_ips_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/mail/ips",
        "mail.ips.update",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "mail.ips.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn server_mail_queue_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/mail-queue",
        "mail.queue.read",
    )
    .await?;
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/mail/queue", None)
        .await?;
    Ok(json_response(res))
}

async fn server_mail_queue_action(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/mail-queue/action",
        "mail.queue.action",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/mail/queue/action",
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_mail_log_delivery(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let res = state
        .store_read(
            "server.mail_log.delivery",
            json!({ "caller": caller, "query": q.unwrap_or_default() }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_mail_log_monitor(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/mail-log/monitor",
        "mail.log.monitor",
    )
    .await?;
    let suffix = q.map(|s| format!("?{s}")).unwrap_or_default();
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/mail/log{suffix}"),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn server_mail_quality_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/mail-quality",
        "mail.quality.read",
    )
    .await?;
    let res = state
        .store_read("server.mail_quality.get", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn server_mail_quality_check(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/mail-quality/check",
        "mail.quality.check",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_read(
            "server.mail_quality.check",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_mail_maintenance_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/mail-maintenance",
        "mail.maintenance.read",
    )
    .await?;
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/mail/maintenance", None)
        .await?;
    Ok(json_response(res))
}

async fn server_mail_maintenance_jobs(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/mail-maintenance/jobs",
        "mail.maintenance.read",
    )
    .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            "/host/mail/maintenance/jobs",
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn server_mail_maintenance_jobs_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/mail-maintenance/jobs",
        "mail.maintenance.run",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.mail_maintenance.jobs.create",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn server_mail_maintenance_repair(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/mail-maintenance/repair",
        "mail.maintenance.repair",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/mail/maintenance/repair",
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_mail_reports_relayers(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/mail-reports/relayers",
        "mail.reports.read",
    )
    .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            "/host/mail/reports/relayers",
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn server_mail_reports_sent_summary(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/mail-reports/sent-summary",
        "mail.reports.read",
    )
    .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            "/host/mail/reports/sent-summary",
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn server_mail_reports_send_limits_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/mail-reports/send-limits",
        "mail.reports.read",
    )
    .await?;
    let res = state
        .store_read("server.mail_reports.send_limits.get", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_mail_reports_send_limits_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/mail-reports/send-limits",
        "mail.reports.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.mail_reports.send_limits.put",
            Value::Object(parsed),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_mail_trace(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/mail-trace",
        "mail.trace",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/mail/trace",
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_mail_server_page(
    State(state): State<AppState>,
    Path(page): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/mail-server/{page}"),
        "mail.server.read",
    )
    .await?;
    let res = state
        .store_read(
            "server.mail_server.page",
            json!({ "caller": caller, "page": page }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_mailx_apply(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/mailx/apply",
        "mailx.apply",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.mailx.apply", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn server_mailx_get(
    State(state): State<AppState>,
    Path(section): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/mailx/{section}"),
        "mailx.read",
    )
    .await?;
    let res = state
        .store_read(
            "server.mailx.get",
            json!({ "caller": caller, "section": section }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_mailx_put(
    State(state): State<AppState>,
    Path(section): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        &format!("/api/server/mailx/{section}"),
        "mailx.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.mailx.put",
            json!({ "section": section, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_mailx_preview(
    State(state): State<AppState>,
    Path(section): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/mailx/{section}/preview"),
        "mailx.read",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_read(
            "server.mailx.preview",
            json!({ "caller": caller, "section": section, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_mailx_config_get(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/mailx-config/{rest}"),
        "mailx.config.read",
    )
    .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/mailx-config/{rest}"),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn server_mailx_config_post(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/mailx-config/{rest}"),
        "mailx.config.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/host/mailx-config/{rest}"),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_mailing_lists_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/mailing-lists",
        "mail.mailing_lists.read",
    )
    .await?;
    let res = state
        .store_read("server.mailing_lists.list", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_mailing_lists_restart(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/mailing-lists/restart",
        "mail.mailing_lists.restart",
    )
    .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/mail/mailing-lists/restart",
            Some(json!({})),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_mailing_lists_password(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "mailing list not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        &format!("/api/server/mailing-lists/{id}/password"),
        "mail.mailing_lists.password",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.mailing_lists.password",
            json!({ "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_mail_sub_get(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/mail/{rest}"),
        "mail.server.read",
    )
    .await?;
    let res = state
        .store_read(
            "server.mail.dispatch",
            json!({ "caller": caller, "method": "GET", "path": rest, "query": q.unwrap_or_default() }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_mail_sub_post(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/mail/{rest}"),
        "mail.server.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.mail.dispatch",
            json!({ "caller": caller, "method": "POST", "path": rest, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn backups_destinations_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/backups/destinations",
        "backups.destinations.read",
    )
    .await?;
    let res = state
        .store_read("backups.destinations.list", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn backups_destinations_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/backups/destinations",
        "backups.destinations.create",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "backups.destinations.create",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn backups_destinations_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        "/api/backups/destinations/{id}",
        "backups.destinations.delete",
    )
    .await?;
    let res = state
        .store_mutate(
            &caller,
            "backups.destinations.delete",
            json!({ "caller": caller, "id": id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn backups_schedule_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/backups/schedule",
        "backups.schedule.read",
    )
    .await?;
    let res = state
        .store_read("backups.schedule.get", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn backups_schedule_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/backups/schedule",
        "backups.schedule.update",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "backups.schedule.put",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn backups_snapshots_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    forbid_mailbox_principal(&caller, "mailbox accounts cannot access backup snapshots")?;
    let allowed_ids: Option<Vec<String>> = if caller.is_root() {
        None
    } else if caller.is_reseller() {
        Some(reseller_owned_account_ids(&state, &caller).await?)
    } else if let Some(aid) = caller.account_id() {
        let acct = state
            .assert_can_access_account(&caller, aid, "backup.snapshot.list", true)
            .await?;
        state
            .assert_account_features(&caller, &acct, &["backup", "backup-restoration"])
            .await?;
        Some(vec![acct.id])
    } else {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "account scope required",
        ));
    };
    let mut res = state
        .store_read(
            "backups.snapshots.list",
            json!({ "caller": caller, "query": q.unwrap_or_default() }),
        )
        .await?;
    if let Some(ids) = allowed_ids
        && let Some(obj) = res.as_object_mut()
        && let Some(Value::Array(items)) = obj.get_mut("snapshots")
    {
        items.retain(|s| {
            s.get("accountId")
                .and_then(Value::as_str)
                .is_some_and(|aid| ids.iter().any(|x| x == aid))
        });
    }
    Ok(json_response(res))
}

async fn backups_snapshots_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    forbid_mailbox_principal(&caller, "mailbox accounts cannot create backup snapshots")?;
    let mut parsed = parse_json_object(&body)?;
    let target_ref = parsed
        .get("accountId")
        .or_else(|| parsed.get("account"))
        .or_else(|| parsed.get("username"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| caller.account_id().map(str::to_owned))
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, "accountId is required"))?;
    let acct = state
        .assert_can_access_account(&caller, &target_ref, "backup.snapshot.create", true)
        .await?;
    if caller.is_user() {
        state
            .assert_account_features(&caller, &acct, &["backup"])
            .await?;
    }
    parsed.insert("accountId".to_owned(), Value::String(acct.id));
    let res = state
        .store_mutate(
            &caller,
            "backups.snapshots.create",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn backups_snapshots_restore_file(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    forbid_mailbox_principal(&caller, "mailbox accounts cannot restore backup snapshots")?;
    if !caller.is_root() {
        let snap_list = state
            .store_read("backups.snapshots.list", json!({ "caller": caller }))
            .await?;
        let snap_aid = snap_list
            .get("snapshots")
            .and_then(Value::as_array)
            .and_then(|arr| {
                arr.iter()
                    .find(|x| x.get("id").and_then(Value::as_str) == Some(id.as_str()))
            })
            .and_then(|x| x.get("accountId").and_then(Value::as_str))
            .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "backup snapshot not found"))?
            .to_owned();
        let acct = state
            .assert_can_access_account(&caller, &snap_aid, "backup.restore_file", true)
            .await?;
        if caller.is_user() {
            state
                .assert_account_features(&caller, &acct, &["backup-restoration"])
                .await?;
        }
    }
    let res = state
        .store_mutate(
            &caller,
            "backups.snapshots.restore_file",
            json!({ "caller": caller, "id": id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn backups_workspace_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/backups/workspace",
        "backups.workspace.read",
    )
    .await?;
    let res = state
        .store_read("backups.workspace.get", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn backups_workspace_sub_get(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/backups/workspace/{rest}",
        "backups.workspace.read",
    )
    .await?;
    let res = state
        .store_read(
            "backups.workspace.dispatch",
            json!({ "caller": caller, "method": "GET", "path": rest, "query": q.unwrap_or_default() }),
        )
        .await?;
    Ok(json_response(res))
}

async fn backups_workspace_sub_post(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/backups/workspace/{rest}",
        "backups.workspace.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "backups.workspace.dispatch",
            json!({ "caller": caller, "method": "POST", "path": rest, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn backups_workspace_sub_put(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/backups/workspace/{rest}",
        "backups.workspace.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "backups.workspace.dispatch",
            json!({ "caller": caller, "method": "PUT", "path": rest, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn backups_workspace_sub_patch(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PATCH,
        "/api/backups/workspace/{rest}",
        "backups.workspace.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "backups.workspace.dispatch",
            json!({ "caller": caller, "method": "PATCH", "path": rest, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn backups_workspace_sub_delete(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        "/api/backups/workspace/{rest}",
        "backups.workspace.write",
    )
    .await?;
    let res = state
        .store_mutate(
            &caller,
            "backups.workspace.dispatch",
            json!({ "caller": caller, "method": "DELETE", "path": rest }),
        )
        .await?;
    Ok(json_response(res))
}

async fn backups_files_root(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let res = state
        .store_read("backups.files.list", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn backups_files_user_get(
    State(state): State<AppState>,
    Path(username): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    if !is_valid_username(&username) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "account not found",
        ));
    }
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let account = state
        .assert_can_access_account(&caller, &username, "backups.files.read", false)
        .await?;
    let res = state
        .store_read(
            "backups.files.list",
            json!({ "caller": caller, "accountId": account.id, "username": account.username }),
        )
        .await?;
    Ok(json_response(res))
}

async fn backups_files_action_get(
    State(state): State<AppState>,
    Path((username, action)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xwhm)?;
    if !is_valid_username(&username) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "account not found",
        ));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let acc = state
        .assert_can_access_account(&caller, &username, "backup.files", false)
        .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/backups/files/{action}", acc.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn backups_files_action_post(
    State(state): State<AppState>,
    Path((username, action)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xwhm)?;
    if !is_valid_username(&username) || !matches!(action.as_str(), "browse" | "preview" | "restore")
    {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "backup file operation not found",
        ));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let acc = state
        .assert_can_access_account(&caller, &username, "backup.files", false)
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/backups/files/{action}", acc.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn backups_components_action(
    State(state): State<AppState>,
    Path((username, action)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xwhm)?;
    if !is_valid_username(&username)
        || !matches!(action.as_str(), "inventory" | "preview" | "restore")
    {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "backup component operation not found",
        ));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let acc = state
        .assert_can_access_account(&caller, &username, "backup.components", false)
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/backups/components/{action}", acc.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn backups_account_get(
    State(state): State<AppState>,
    Path(username): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    if !is_valid_username(&username) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "account not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/backups/accounts/{username}"),
        "backup.account",
    )
    .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{username}/backups"),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn backups_account_post(
    State(state): State<AppState>,
    Path(username): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !is_valid_username(&username) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "account not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/backups/accounts/{username}"),
        "backup.account",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{username}/backups"),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn transfers_credentials_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/transfers/credentials",
        "transfers.credentials.list",
    )
    .await?;
    let res = state
        .store_read("transfers.credentials.list", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn transfers_credentials_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/transfers/credentials",
        "transfers.credentials.create",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "transfers.credentials.create",
            Value::Object(parsed),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn transfers_credentials_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/transfers/credentials/{id}"),
        "transfers.credentials.delete",
    )
    .await?;
    let res = state
        .store_mutate(&caller, "transfers.credentials.delete", json!({ "id": id }))
        .await?;
    Ok(json_response(res))
}

async fn transfers_source_inventory(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/transfers/source/inventory",
        "transfers.source.inventory",
    )
    .await?;
    let res = state
        .store_read("transfers.source.inventory", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn transfers_source_package_create(
    State(state): State<AppState>,
    Path(username): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !is_valid_username(&username) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "account not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/transfers/source/accounts/{username}/package"),
        "transfers.source.package",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/transfers/source/accounts/{username}/package"),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn transfers_source_package_get(
    State(state): State<AppState>,
    Path((username, id)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    if !is_valid_username(&username) || !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "source package not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/transfers/source/accounts/{username}/package/{id}"),
        "transfers.source.package",
    )
    .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/transfers/source/accounts/{username}/package/{id}"),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn transfers_source_package_delete(
    State(state): State<AppState>,
    Path((username, id)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    if !is_valid_username(&username) || !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "source package not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/transfers/source/accounts/{username}/package/{id}"),
        "transfers.source.package",
    )
    .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::DELETE,
            &format!("/transfers/source/accounts/{username}/package/{id}"),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn transfers_source_package_artifact(
    State(state): State<AppState>,
    Path((username, id, artifact)): Path<(String, String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    if !is_valid_username(&username) || !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "source package artifact not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/transfers/source/accounts/{username}/package/{id}/{artifact}"),
        "transfers.source.package",
    )
    .await?;
    state
        .forward_agent_raw(
            Some(&caller),
            Method::GET,
            &format!("/transfers/source/accounts/{username}/package/{id}/{artifact}"),
            None,
            None,
        )
        .await
}

async fn transfers_convert_addon_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/transfers/convert-addon",
        "transfers.convert_addon",
    )
    .await?;
    let res = state
        .store_read("transfers.convert_addon.get", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn transfers_convert_addon_action(
    State(state): State<AppState>,
    Path(action): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !matches!(action.as_str(), "preview" | "apply") {
        return Err(ApiError::unchanged(ErrorCode::NotFound, "action not found"));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/transfers/convert-addon/{action}"),
        "transfers.convert_addon",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            &format!("transfers.convert_addon.{action}"),
            Value::Object(parsed),
        )
        .await?;
    Ok(json_response(res))
}

async fn transfers_sessions_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/transfers/sessions",
        "transfers.sessions.list",
    )
    .await?;
    let res = state
        .store_read("transfers.sessions.list", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn transfers_sessions_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/transfers/sessions",
        "transfers.sessions.create",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "transfers.sessions.create", Value::Object(parsed))
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn transfers_sessions_update(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "transfer session not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PATCH,
        &format!("/api/transfers/sessions/{id}"),
        "transfers.sessions.update",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "transfers.sessions.update",
            json!({ "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn transfers_sessions_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "transfer session not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/transfers/sessions/{id}"),
        "transfers.sessions.delete",
    )
    .await?;
    let res = state
        .store_mutate(&caller, "transfers.sessions.delete", json!({ "id": id }))
        .await?;
    Ok(json_response(res))
}

async fn transfers_cpanel_imports_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/transfers/cpanel-imports",
        "transfers.cpanel_import",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "transfers.cpanel_imports.create",
            Value::Object(parsed),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn transfers_cpanel_imports_ssh(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/transfers/cpanel-imports/ssh",
        "transfers.cpanel_import",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "transfers.cpanel_imports.ssh",
            Value::Object(parsed),
        )
        .await?;
    Ok(json_response(res))
}

async fn transfers_cpanel_imports_put(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "cPanel import not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        &format!("/api/transfers/cpanel-imports/{id}"),
        "transfers.cpanel_import",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "transfers.cpanel_imports.put",
            json!({ "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn transfers_cpanel_imports_patch(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "cPanel import not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PATCH,
        &format!("/api/transfers/cpanel-imports/{id}"),
        "transfers.cpanel_import",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "transfers.cpanel_imports.patch",
            json!({ "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn transfers_ssh_key(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/transfers/ssh-key",
        "transfers.ssh_key",
    )
    .await?;
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, "/transfers/ssh-key", None)
        .await?;
    Ok(json_response(res))
}

async fn lifecycle_transfer(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/lifecycle/transfer",
        "lifecycle.transfer",
    )
    .await?;
    let mut detail = std::collections::BTreeMap::new();
    detail.insert("stateChanged".to_owned(), Value::Bool(false));
    detail.insert("nativeApplied".to_owned(), Value::Bool(false));
    Err(ApiError::with_detail(
        ErrorCode::PreconditionFailed,
        "use the saved transfer workspace at /api/transfers/sessions; client-supplied lifecycle events cannot authorize execution",
        detail,
    ))
}

async fn lifecycle_cpanel_import(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/lifecycle/cpanel-import",
        "lifecycle.cpanel_import",
    )
    .await?;
    let mut detail = std::collections::BTreeMap::new();
    detail.insert("stateChanged".to_owned(), Value::Bool(false));
    detail.insert("nativeApplied".to_owned(), Value::Bool(false));
    Err(ApiError::with_detail(
        ErrorCode::PreconditionFailed,
        "cPanel import requires retained verified archive custody and a qualified execution adapter",
        detail,
    ))
}

async fn server_upgrade_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/upgrade",
        "server.upgrade.read",
    )
    .await?;
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/upgrade", None)
        .await?;
    Ok(json_response(res))
}

async fn server_upgrade_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/upgrade/status",
        "server.upgrade.read",
    )
    .await?;
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/upgrade/status", None)
        .await?;
    Ok(json_response(res))
}

async fn server_upgrade_packages(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/upgrade/packages",
        "server.upgrade.read",
    )
    .await?;
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/upgrade/packages", None)
        .await?;
    Ok(json_response(res))
}

async fn server_upgrade_packages_retry(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/upgrade/packages/retry",
        "server.upgrade.packages",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/upgrade/packages/retry",
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_upgrade_preflight(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/upgrade/preflight",
        "server.upgrade.preflight",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/upgrade/preflight",
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_upgrade_start(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/upgrade/start",
        "server.upgrade.start",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/upgrade/start",
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_updates_action_get(
    State(state): State<AppState>,
    Path(action): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    if action != "plan" {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "update action not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/updates/{action}"),
        "server.updates",
    )
    .await?;
    let _ = ensure_allowed_single_query(
        q.as_deref(),
        &["excludeKernel"],
        "system update plan accepts only excludeKernel",
    )?;
    let suffix = q
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|s| format!("?{s}"))
        .unwrap_or_default();
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/updates/plan{suffix}"),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn server_updates_action(
    State(state): State<AppState>,
    Path(action): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !matches!(action.as_str(), "plan" | "refresh" | "apply") {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "update action not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/updates/{action}"),
        "server.updates",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/host/updates/{action}"),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn panel_compat_get(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/panel/{rest}"),
        "panel.read",
    )
    .await?;
    let res = state
        .store_read(
            "server.panel.dispatch",
            json!({ "caller": caller, "method": "GET", "path": rest, "query": q.unwrap_or_default() }),
        )
        .await?;
    Ok(json_response(res))
}

async fn panel_compat_post(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/panel/{rest}"),
        "panel.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.panel.dispatch",
            json!({ "caller": caller, "method": "POST", "path": rest, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn panel_compat_put(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        &format!("/api/panel/{rest}"),
        "panel.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.panel.dispatch",
            json!({ "caller": caller, "method": "PUT", "path": rest, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn panel_compat_delete(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/panel/{rest}"),
        "panel.write",
    )
    .await?;
    let res = state
        .store_mutate(
            &caller,
            "server.panel.dispatch",
            json!({ "caller": caller, "method": "DELETE", "path": rest }),
        )
        .await?;
    Ok(json_response(res))
}

async fn panel_settings_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/panel/settings",
        "panel.settings.read",
    )
    .await?;
    let res = state.store_read("panel.settings.get", json!({})).await?;
    Ok(json_response(res))
}

async fn panel_settings_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/panel/settings",
        "panel.settings.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "panel.settings.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn panel_branding_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/panel/branding",
        "panel.branding.read",
    )
    .await?;
    let res = state.store_read("panel.branding.get", json!({})).await?;
    Ok(json_response(res))
}

async fn panel_branding_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/panel/branding",
        "panel.branding.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "panel.branding.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn panel_branding_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        "/api/server/panel/branding",
        "panel.branding.write",
    )
    .await?;
    let query = ensure_allowed_single_query(
        q.as_deref(),
        &["expectedRevision"],
        "branding delete accepts only expectedRevision",
    )?;
    let res = state
        .store_mutate(
            &caller,
            "panel.branding.delete",
            json!({ "expectedRevision": query.get("expectedRevision") }),
        )
        .await?;
    Ok(json_response(res))
}

async fn panel_branding_asset_get(
    State(state): State<AppState>,
    Path(asset): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    if !matches!(asset.as_str(), "logo" | "favicon") {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "branding asset not found",
        ));
    }
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/panel/branding/{asset}"),
        "panel.branding.read",
    )
    .await?;
    state
        .handle_hook_op(
            &format!("branding-{asset}"),
            &headers,
            "",
            Bytes::new(),
            None,
        )
        .await
}

async fn panel_branding_asset_put(
    State(state): State<AppState>,
    Path(asset): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !matches!(asset.as_str(), "logo" | "favicon") {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "branding asset not found",
        ));
    }
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        &format!("/api/server/panel/branding/{asset}"),
        "panel.branding.write",
    )
    .await?;
    state
        .handle_hook_op("panel-branding-upload", &headers, "", body, Some(&asset))
        .await
}

async fn panel_branding_asset_delete(
    State(state): State<AppState>,
    Path(asset): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    if !matches!(asset.as_str(), "logo" | "favicon") {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "branding asset not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/server/panel/branding/{asset}"),
        "panel.branding.write",
    )
    .await?;
    let query = ensure_allowed_single_query(
        q.as_deref(),
        &["expectedRevision"],
        "branding asset delete accepts only expectedRevision",
    )?;
    let res = state
        .store_mutate(
            &caller,
            "panel.branding.asset_delete",
            json!({ "asset": asset, "expectedRevision": query.get("expectedRevision") }),
        )
        .await?;
    Ok(json_response(res))
}

async fn panel_languages_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/panel/languages",
        "panel.languages.read",
    )
    .await?;
    let res = state.store_read("panel.languages.list", json!({})).await?;
    Ok(json_response(res))
}

async fn panel_languages_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/panel/languages",
        "panel.languages.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "panel.languages.update", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn panel_languages_catalog_put(
    State(state): State<AppState>,
    Path(tag): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        &format!("/api/server/panel/languages/{tag}/catalog"),
        "panel.languages.write",
    )
    .await?;
    state
        .handle_hook_op("panel-language-catalog-put", &headers, "", body, Some(&tag))
        .await
}

async fn panel_languages_catalog_delete(
    State(state): State<AppState>,
    Path(tag): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/server/panel/languages/{tag}/catalog"),
        "panel.languages.write",
    )
    .await?;
    let res = state
        .store_mutate(
            &caller,
            "panel.languages.catalog_delete",
            json!({ "tag": tag }),
        )
        .await?;
    Ok(json_response(res))
}

async fn panel_languages_copy_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/panel/languages/copies",
        "panel.languages.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "panel.languages.copy_create",
            Value::Object(parsed),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn panel_languages_copy_delete(
    State(state): State<AppState>,
    Path(tag): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/server/panel/languages/copies/{tag}"),
        "panel.languages.write",
    )
    .await?;
    let res = state
        .store_mutate(
            &caller,
            "panel.languages.copy_delete",
            json!({ "tag": tag }),
        )
        .await?;
    Ok(json_response(res))
}

async fn panel_api_tokens_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/panel/api-tokens",
        "panel.api_tokens.list",
    )
    .await?;
    let res = state
        .db_op(
            Some(&caller),
            "panel_api_tokens.list",
            json!({ "caller": caller }),
        )
        .await?;
    Ok(json_response(res))
}

async fn panel_api_tokens_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/panel/api-tokens",
        "panel.api_tokens.create",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .db_op(
            Some(&caller),
            "panel_api_tokens.create",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn panel_api_tokens_revoke(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "API token not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/panel/api-tokens/{id}/revoke"),
        "panel.api_tokens.revoke",
    )
    .await?;
    let res = state
        .db_op(
            Some(&caller),
            "panel_api_tokens.revoke",
            json!({ "caller": caller, "id": id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn panel_whmcs_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/panel/whmcs",
        "panel.whmcs.read",
    )
    .await?;
    let res = state.store_read("panel.whmcs.get", json!({})).await?;
    Ok(json_response(res))
}

async fn panel_whmcs_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/panel/whmcs",
        "panel.whmcs.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "panel.whmcs.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn panel_whmcs_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/panel/whmcs/token",
        "panel.whmcs.token",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "panel.whmcs.token", Value::Object(parsed))
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn panel_whmcs_module(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/panel/whmcs/module",
        "panel.whmcs.read",
    )
    .await?;
    state
        .handle_hook_op("panel-whmcs-module", &headers, "", Bytes::new(), None)
        .await
}

async fn panel_whmcs_activity(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/panel/whmcs/activity",
        "panel.whmcs.read",
    )
    .await?;
    let res = state.store_read("panel.whmcs.activity", json!({})).await?;
    Ok(json_response(res))
}

async fn panel_developer_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/panel/developer",
        "panel.developer.read",
    )
    .await?;
    let res = state.store_read("developer.admin.get", json!({})).await?;
    Ok(json_response(res))
}

async fn panel_developer_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/panel/developer",
        "panel.developer.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "developer.admin.post", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn panel_developer_functions(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/panel/developer/functions",
        "panel.developer.read",
    )
    .await?;
    let res = state
        .store_read("developer.functions", json!({ "surface": "xwhm" }))
        .await?;
    Ok(json_response(res))
}

async fn panel_developer_openapi(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/panel/developer/openapi",
        "panel.developer.read",
    )
    .await?;
    let res = state
        .store_read("developer.openapi", json!({ "surface": "xwhm" }))
        .await?;
    Ok(json_response(res))
}

async fn panel_developer_call(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/panel/developer/call",
        "panel.developer.call",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "developer.call",
            json!({ "surface": "xwhm", "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn panel_integrations_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/panel/integrations",
        "panel.integrations.read",
    )
    .await?;
    let res = state
        .store_read("panel.integrations.get", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn panel_integrations_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/panel/integrations",
        "panel.integrations.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "panel.integrations.post", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn panel_notifications_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/panel/notifications",
        "panel.notifications.read",
    )
    .await?;
    let res = state
        .store_read("panel.notifications.get", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn panel_notifications_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/panel/notifications",
        "panel.notifications.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "panel.notifications.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn panel_notifications_action(
    State(state): State<AppState>,
    Path(action): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/panel/notifications/{action}"),
        "panel.notifications.action",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "panel.notifications.action",
            json!({ "action": action, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn panel_access_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/panel-access",
        "server.panel_access.read",
    )
    .await?;
    let res = state
        .store_read("panel_access.get", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn panel_access_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/panel-access",
        "server.panel_access.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "panel_access.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn panel_access_gate_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/panel-access/gate",
        "server.panel_access.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "panel_access.gate.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn panel_access_entrance_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/panel-access/entrance",
        "server.panel_access.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "panel_access.entrance", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn panel_access_binding_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/panel-access/binding",
        "server.panel_access.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "panel_access.binding.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn panel_access_binding_action(
    State(state): State<AppState>,
    Path(action): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !matches!(action.as_str(), "confirm" | "revert") {
        return Err(ApiError::unchanged(ErrorCode::NotFound, "action not found"));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/panel-access/binding/{action}"),
        "server.panel_access.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            &format!("panel_access.binding.{action}"),
            Value::Object(parsed),
        )
        .await?;
    Ok(json_response(res))
}

async fn panel_access_service_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/panel-access/service",
        "server.panel_access.service",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "panel_access.service", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn panel_access_temporary_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/panel-access/temporary-logins",
        "server.panel_access.temp_login",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "panel_access.temporary.create",
            Value::Object(parsed),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn panel_access_temporary_revoke(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/server/panel-access/temporary-logins/{id}"),
        "server.panel_access.temp_login",
    )
    .await?;
    let res = state
        .store_mutate(
            &caller,
            "panel_access.temporary.revoke",
            json!({ "id": id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn panel_access_temporary_activity(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/panel-access/temporary-logins/{id}/activity"),
        "server.panel_access.read",
    )
    .await?;
    let res = state
        .db_op(None, "panel_access.temporary.activity", json!({ "id": id }))
        .await?;
    Ok(json_response(res))
}

async fn tweak_settings_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/tweak-settings",
        "server.tweak_settings.read",
    )
    .await?;
    let res = state
        .store_read("server.tweak_settings.get", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn tweak_settings_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/tweak-settings",
        "server.tweak_settings.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.tweak_settings.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn root_password_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/root-password",
        "server.root_password.read",
    )
    .await?;
    let res = state
        .store_read("server.root_password.get", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn root_password_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/root-password",
        "server.root_password.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.root_password.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

fn is_store_sec_path(path: &str) -> bool {
    matches!(
        path,
        "waf"
            | "waf/sites"
            | "flood"
            | "flood/reset"
            | "compiler"
            | "compiler-access"
            | "panel-access"
            | "sign-in"
            | "sign-in-policy"
            | "sign-in/lockouts"
            | "sign-in/unlock"
            | "external-auth"
            | "security-questions"
    ) || path.starts_with("external-auth/links/")
}

fn sec_client_addr(meta: &Option<Extension<RequestMeta>>) -> Value {
    meta.as_ref()
        .and_then(|m| m.remote_addr)
        .map(|ip| Value::String(ip.to_string()))
        .unwrap_or(Value::Null)
}

async fn server_sec_get(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/sec/{rest}"),
        "server.sec.read",
    )
    .await?;
    let suffix = q
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|s| format!("?{s}"))
        .unwrap_or_default();
    if is_store_sec_path(&rest) {
        let res = state
            .store_read(
                "server.sec.dispatch",
                json!({
                    "caller": caller,
                    "method": "GET",
                    "path": rest,
                    "query": q.unwrap_or_default(),
                    "clientAddr": sec_client_addr(&meta),
                }),
            )
            .await?;
        return Ok(json_response(res));
    }
    if rest == "ssh" || rest == "ssh/keys" {
        let res = state
            .forward_agent_json(
                Some(&caller),
                Method::GET,
                &format!("/host/security/{rest}{suffix}"),
                None,
            )
            .await?;
        return Ok(json_response(res));
    }
    let agent_path = if let Some(sub) = rest.strip_prefix("security-tools/") {
        format!("/host/security-tools/{sub}{suffix}")
    } else {
        format!("/host/security-tools/{rest}{suffix}")
    };
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, &agent_path, None)
        .await?;
    Ok(json_response(res))
}

async fn server_sec_post(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/sec/{rest}"),
        "server.sec.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    if is_store_sec_path(&rest) {
        let res = state
            .store_mutate(
                &caller,
                "server.sec.dispatch",
                json!({
                    "caller": caller,
                    "method": "POST",
                    "path": rest,
                    "body": parsed,
                    "clientAddr": sec_client_addr(&meta),
                }),
            )
            .await?;
        return Ok(json_response(res));
    }
    let agent_path = if let Some(sub) = rest.strip_prefix("security-tools/") {
        format!("/host/security-tools/{sub}")
    } else {
        format!("/host/security-tools/{rest}")
    };
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &agent_path,
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_sec_put(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        &format!("/api/server/sec/{rest}"),
        "server.sec.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    if is_store_sec_path(&rest) {
        let res = state
            .store_mutate(
                &caller,
                "server.sec.dispatch",
                json!({
                    "caller": caller,
                    "method": "PUT",
                    "path": rest,
                    "body": parsed,
                    "clientAddr": sec_client_addr(&meta),
                }),
            )
            .await?;
        return Ok(json_response(res));
    }
    let agent_path = if let Some(sub) = rest.strip_prefix("security-tools/") {
        format!("/host/security-tools/{sub}")
    } else {
        format!("/host/security-tools/{rest}")
    };
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::PUT,
            &agent_path,
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_sec_delete(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/server/sec/{rest}"),
        "server.sec.write",
    )
    .await?;
    if is_store_sec_path(&rest) {
        let res = state
            .store_mutate(
                &caller,
                "server.sec.dispatch",
                json!({
                    "caller": caller,
                    "method": "DELETE",
                    "path": rest,
                    "clientAddr": sec_client_addr(&meta),
                }),
            )
            .await?;
        return Ok(json_response(res));
    }
    let agent_path = if let Some(sub) = rest.strip_prefix("security-tools/") {
        format!("/host/security-tools/{sub}")
    } else {
        format!("/host/security-tools/{rest}")
    };
    let res = state
        .forward_agent_json(Some(&caller), Method::DELETE, &agent_path, None)
        .await?;
    Ok(json_response(res))
}

async fn server_php_get(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/php/{rest}"),
        "server.php.read",
    )
    .await?;
    if matches!(
        rest.as_str(),
        "fpm-summary" | "settings" | "handlers" | "default-version"
    ) {
        let res = state
            .store_read(
                "server.php.dispatch",
                json!({ "caller": caller, "method": "GET", "path": rest, "query": q.unwrap_or_default() }),
            )
            .await?;
        return Ok(json_response(res));
    }
    let suffix = q
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|s| format!("?{s}"))
        .unwrap_or_default();
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/php/{rest}{suffix}"),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn server_php_post(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/php/{rest}"),
        "server.php.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    if matches!(rest.as_str(), "settings" | "handlers" | "default-version") {
        let res = state
            .store_mutate(
                &caller,
                "server.php.dispatch",
                json!({ "caller": caller, "method": "POST", "path": rest, "body": parsed }),
            )
            .await?;
        return Ok(json_response(res));
    }
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/host/php/{rest}"),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_php_put(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        &format!("/api/server/php/{rest}"),
        "server.php.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    if matches!(rest.as_str(), "settings" | "handlers" | "default-version") {
        let res = state
            .store_mutate(
                &caller,
                "server.php.dispatch",
                json!({ "caller": caller, "method": "PUT", "path": rest, "body": parsed }),
            )
            .await?;
        return Ok(json_response(res));
    }
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::PUT,
            &format!("/host/php/{rest}"),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_php_delete(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/server/php/{rest}"),
        "server.php.write",
    )
    .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::DELETE,
            &format!("/host/php/{rest}"),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn server_databases_get(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/databases/{rest}"),
        "server.databases.read",
    )
    .await?;
    let suffix = q
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|s| format!("?{s}"))
        .unwrap_or_default();
    let agent_path = if rest == "profiles" || rest.starts_with("profiles/") {
        format!(
            "/host/db-profiles{}{suffix}",
            rest.strip_prefix("profiles").unwrap_or("")
        )
    } else {
        format!("/host/databases/{rest}{suffix}")
    };
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, &agent_path, None)
        .await?;
    Ok(json_response(res))
}

async fn server_databases_post(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/databases/{rest}"),
        "server.databases.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let agent_path = if rest == "profiles" || rest.starts_with("profiles/") {
        format!(
            "/host/db-profiles{}",
            rest.strip_prefix("profiles").unwrap_or("")
        )
    } else {
        format!("/host/databases/{rest}")
    };
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &agent_path,
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_databases_put(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        &format!("/api/server/databases/{rest}"),
        "server.databases.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let agent_path = if rest == "profiles" || rest.starts_with("profiles/") {
        format!(
            "/host/db-profiles{}",
            rest.strip_prefix("profiles").unwrap_or("")
        )
    } else {
        format!("/host/databases/{rest}")
    };
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::PUT,
            &agent_path,
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_software_get(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/software/{rest}"),
        "server.software.read",
    )
    .await?;
    let suffix = q
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|s| format!("?{s}"))
        .unwrap_or_default();
    if rest == "containers/log-stream" {
        return state
            .forward_agent_raw(
                Some(&caller),
                Method::GET,
                &format!("/host/software/containers/log-stream{suffix}"),
                None,
                None,
            )
            .await;
    }
    let agent_path = if rest == "center" || rest.starts_with("center/") {
        format!(
            "/host/software-center{}{suffix}",
            rest.strip_prefix("center").unwrap_or("")
        )
    } else if rest == "composer" || rest.starts_with("composer/") {
        format!(
            "/host/composer{}{suffix}",
            rest.strip_prefix("composer").unwrap_or("")
        )
    } else if rest == "application-projects" || rest.starts_with("application-projects/") {
        format!(
            "/host/application-projects{}{suffix}",
            rest.strip_prefix("application-projects").unwrap_or("")
        )
    } else if rest == "service-manager" || rest.starts_with("service-manager/") {
        format!(
            "/host/service-manager{}{suffix}",
            rest.strip_prefix("service-manager").unwrap_or("")
        )
    } else {
        format!("/host/software/{rest}{suffix}")
    };
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, &agent_path, None)
        .await?;
    Ok(json_response(res))
}

async fn server_software_post(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/software/{rest}"),
        "server.software.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let agent_path = if rest == "center" || rest.starts_with("center/") {
        format!(
            "/host/software-center{}",
            rest.strip_prefix("center").unwrap_or("")
        )
    } else if rest == "composer" || rest.starts_with("composer/") {
        format!(
            "/host/composer{}",
            rest.strip_prefix("composer").unwrap_or("")
        )
    } else if rest == "application-projects" || rest.starts_with("application-projects/") {
        format!(
            "/host/application-projects{}",
            rest.strip_prefix("application-projects").unwrap_or("")
        )
    } else if rest == "service-manager" || rest.starts_with("service-manager/") {
        format!(
            "/host/service-manager{}",
            rest.strip_prefix("service-manager").unwrap_or("")
        )
    } else {
        format!("/host/software/{rest}")
    };
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &agent_path,
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_software_center_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/software-center",
        "server.software.read",
    )
    .await?;
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/software-center", None)
        .await?;
    Ok(json_response(res))
}

async fn server_software_center_sub_get(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/software-center/{rest}"),
        "server.software.read",
    )
    .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/software-center/{rest}"),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn server_software_center_sub_post(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/software-center/{rest}"),
        "server.software.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/host/software-center/{rest}"),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_host_tools_get(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/host-tools/{rest}"),
        "server.host_tools.read",
    )
    .await?;
    let suffix = q
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|s| format!("?{s}"))
        .unwrap_or_default();
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/{rest}{suffix}"),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn server_host_tools_post(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/host-tools/{rest}"),
        "server.host_tools.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/host/{rest}"),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_host_tools_put(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        &format!("/api/server/host-tools/{rest}"),
        "server.host_tools.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::PUT,
            &format!("/host/{rest}"),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_host_tools_delete(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/server/host-tools/{rest}"),
        "server.host_tools.write",
    )
    .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::DELETE,
            &format!("/host/{rest}"),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn server_monitoring_get(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/monitoring/{rest}"),
        "server.monitoring.read",
    )
    .await?;
    if rest == "performance" {
        let query_str = q.unwrap_or_default();
        let res = state
            .db_op(
                Some(&caller),
                "metrics.host_performance",
                json!({ "query": query_str }),
            )
            .await?;
        let formatted =
            crate::workspace_views::build_monitoring_performance_history(&res, &query_str);
        return Ok(json_response(formatted));
    }
    let suffix = q
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|s| format!("?{s}"))
        .unwrap_or_default();
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/monitoring/{rest}{suffix}"),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn server_monitoring_post(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/monitoring/{rest}"),
        "server.monitoring.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/host/monitoring/{rest}"),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_monitoring_alerts_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/monitoring-alerts",
        "server.monitoring.read",
    )
    .await?;
    let res = state
        .store_read("server.monitoring_alerts.get", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_monitoring_alerts_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/monitoring-alerts",
        "server.monitoring.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.monitoring_alerts.put",
            Value::Object(parsed),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_monitoring_alerts_sub_get(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/monitoring-alerts/{rest}"),
        "server.monitoring.read",
    )
    .await?;
    let res = state
        .store_read("server.monitoring_alerts.sub", json!({ "path": rest }))
        .await?;
    Ok(json_response(res))
}

async fn server_monitoring_alerts_sub_post(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/monitoring-alerts/{rest}"),
        "server.monitoring.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.monitoring_alerts.sub",
            json!({ "path": rest, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_nodes_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/nodes",
        "server.nodes.read",
    )
    .await?;
    let res = state.store_read("server.nodes.list", json!({})).await?;
    Ok(json_response(res))
}

async fn server_nodes_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/nodes",
        "server.nodes.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.nodes.post", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn server_nodes_sub_get(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/nodes/{rest}"),
        "server.nodes.read",
    )
    .await?;
    let res = state
        .store_read(
            "server.nodes.dispatch",
            json!({ "method": "GET", "path": rest }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_nodes_sub_post(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/nodes/{rest}"),
        "server.nodes.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.nodes.dispatch",
            json!({ "method": "POST", "path": rest, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_nodes_sub_patch(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PATCH,
        &format!("/api/server/nodes/{rest}"),
        "server.nodes.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.nodes.dispatch",
            json!({ "method": "PATCH", "path": rest, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_nodes_sub_delete(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/server/nodes/{rest}"),
        "server.nodes.write",
    )
    .await?;
    let res = state
        .store_mutate(
            &caller,
            "server.nodes.dispatch",
            json!({ "method": "DELETE", "path": rest }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_cluster_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/cluster",
        "server.cluster.read",
    )
    .await?;
    let res = state.store_read("server.cluster.get", json!({})).await?;
    Ok(json_response(res))
}

async fn server_cluster_sub_post(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/cluster/{rest}"),
        "server.cluster.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.cluster.dispatch",
            json!({ "method": "POST", "path": rest, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_cluster_sub_put(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        &format!("/api/server/cluster/{rest}"),
        "server.cluster.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.cluster.dispatch",
            json!({ "method": "PUT", "path": rest, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_dns_cluster_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/dns-cluster",
        "server.dns_cluster.read",
    )
    .await?;
    let res = state
        .store_read("server.dns_cluster.get", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_dns_cluster_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/dns-cluster",
        "server.dns_cluster.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.dns_cluster.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn server_dns_cluster_sub_post(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/dns-cluster/{rest}"),
        "server.dns_cluster.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.dns_cluster.dispatch",
            json!({ "method": "POST", "path": rest, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_dns_cluster_sub_put(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        &format!("/api/server/dns-cluster/{rest}"),
        "server.dns_cluster.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.dns_cluster.dispatch",
            json!({ "method": "PUT", "path": rest, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_dns_cluster_sub_delete(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/server/dns-cluster/{rest}"),
        "server.dns_cluster.write",
    )
    .await?;
    let res = state
        .store_mutate(
            &caller,
            "server.dns_cluster.dispatch",
            json!({ "method": "DELETE", "path": rest }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_dns_tools_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/dns-tools",
        "server.dns_tools.read",
    )
    .await?;
    let res = state.store_read("server.dns_tools.get", json!({})).await?;
    Ok(json_response(res))
}

async fn server_dns_tools_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/dns-tools",
        "server.dns_tools.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.dns_tools.post", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn server_dns_tools_sub_get(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/dns-tools/{rest}"),
        "server.dns_tools.read",
    )
    .await?;
    let suffix = q.map(|s| format!("?{s}")).unwrap_or_default();
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/dns-tools/{rest}{suffix}"),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn server_dns_tools_sub_post(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/dns-tools/{rest}"),
        "server.dns_tools.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/host/dns-tools/{rest}"),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_dns_nameserver_report(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/dns/nameserver-report",
        "server.dns.read",
    )
    .await?;
    let res = state
        .store_read("server.dns.nameserver_report", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_dns_ops_get(
    State(state): State<AppState>,
    Path(action): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/dns-ops/{action}"),
        "server.dns_ops.read",
    )
    .await?;
    let res = state
        .store_read(
            "server.dns_ops.dispatch",
            json!({ "caller": caller, "method": "GET", "action": action }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_dns_ops_post(
    State(state): State<AppState>,
    Path(action): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/dns-ops/{action}"),
        "server.dns_ops.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.dns_ops.dispatch",
            json!({ "caller": caller, "method": "POST", "action": action, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_security_tools_get(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/security-tools/{rest}"),
        "server.security_tools.read",
    )
    .await?;
    let suffix = q.map(|s| format!("?{s}")).unwrap_or_default();
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/security-tools/{rest}{suffix}"),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn server_security_tools_post(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/security-tools/{rest}"),
        "server.security_tools.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/host/security-tools/{rest}"),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_security_tools_put(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        &format!("/api/server/security-tools/{rest}"),
        "server.security_tools.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.security_tools.put",
            json!({ "path": rest, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_logs_get(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/logs/{rest}"),
        "server.logs.read",
    )
    .await?;
    let suffix = q.map(|s| format!("?{s}")).unwrap_or_default();
    if rest.starts_with("raw/") {
        return state
            .forward_agent_raw(
                Some(&caller),
                Method::GET,
                &format!("/host/logs/{rest}{suffix}"),
                None,
                None,
            )
            .await;
    }
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/logs/{rest}{suffix}"),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn server_notification_templates_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/notification-templates",
        "server.notifications.read",
    )
    .await?;
    let res = state
        .store_read("server.notification_templates.get", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_notification_templates_action(
    State(state): State<AppState>,
    Path(action): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !matches!(action.as_str(), "save" | "reset" | "preview" | "test") {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "notification template action not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/notification-templates/{action}"),
        "server.notifications.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            &format!("server.notification_templates.{action}"),
            Value::Object(parsed),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_service_manager_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/service-manager",
        "server.services",
    )
    .await?;
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/service-manager", None)
        .await?;
    Ok(json_response(res))
}

async fn server_service_manager_action(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/service-manager/action",
        "server.services.manage",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let service_id = parsed
        .get("id")
        .or_else(|| parsed.get("service"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty() && !id.contains('/') && !id.contains(".."))
        .ok_or_else(|| {
            ApiError::unchanged(
                ErrorCode::Validation,
                "service id is required for service-manager action",
            )
        })?
        .to_owned();
    let agent_path = format!("/host/service-manager/{service_id}/action");
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &agent_path,
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_web_stack_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/web-stack",
        "server.web_stack.read",
    )
    .await?;
    let res = state
        .store_read("server.web_stack.get", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn server_web_stack_action(
    State(state): State<AppState>,
    Path(action): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !matches!(action.as_str(), "preview" | "apply") {
        return Err(ApiError::unchanged(ErrorCode::NotFound, "action not found"));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/web-stack/{action}"),
        "server.web_stack.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            &format!("server.web_stack.{action}"),
            Value::Object(parsed),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_composer_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/composer",
        "server.composer.read",
    )
    .await?;
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/composer", None)
        .await?;
    Ok(json_response(res))
}

async fn server_composer_job_action(
    State(state): State<AppState>,
    Path(action): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !matches!(action.as_str(), "preview" | "apply") {
        return Err(ApiError::unchanged(ErrorCode::NotFound, "action not found"));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/composer/jobs/{action}"),
        "server.composer.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/host/composer/jobs/{action}"),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_db_profiles_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/db-profiles",
        "server.db_profiles.read",
    )
    .await?;
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/db-profiles", None)
        .await?;
    Ok(json_response(res))
}

async fn server_db_profiles_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/db-profiles",
        "server.db_profiles.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/db-profiles",
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn server_db_profiles_put(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        &format!("/api/server/db-profiles/{name}"),
        "server.db_profiles.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::PUT,
            &format!("/host/db-profiles/{name}"),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_db_profiles_delete(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/server/db-profiles/{name}"),
        "server.db_profiles.write",
    )
    .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::DELETE,
            &format!("/host/db-profiles/{name}"),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn server_db_profiles_action(
    State(state): State<AppState>,
    Path((name, action)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !matches!(action.as_str(), "validate" | "activate") {
        return Err(ApiError::unchanged(ErrorCode::NotFound, "action not found"));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/db-profiles/{name}/{action}"),
        "server.db_profiles.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/host/db-profiles/{name}/{action}"),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_default_index_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/default-index",
        "server.default_index.workspace",
    )
    .await?;
    let res = state
        .store_read("server.default_index.get", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_default_index_sub_get(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/default-index/{rest}"),
        "server.default_index.workspace",
    )
    .await?;
    let res = state
        .store_read("server.default_index.sub", json!({ "path": rest }))
        .await?;
    Ok(json_response(res))
}

async fn server_default_index_sub_post(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/default-index/{rest}"),
        "server.default_index.workspace",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.default_index.post",
            json!({ "path": rest, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_default_index_sub_put(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        &format!("/api/server/default-index/{rest}"),
        "server.default_index.workspace",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.default_index.put",
            json!({ "path": rest, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_default_site_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/default-site",
        "default-site.workspace",
    )
    .await?;
    let res = state
        .store_read("server.default_site.get", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_default_site_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/default-site",
        "default-site.workspace",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.default_site.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn server_default_site_requests(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/default-site/requests",
        "default-site.workspace",
    )
    .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            "/host/default-site/requests",
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn server_configuration_health_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/configuration-health",
        "server.config_health.read",
    )
    .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            "/host/configuration-health",
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn server_configuration_health_repair(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/configuration-health/repair",
        "server.config_health.repair",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/configuration-health/repair",
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_repair_get(
    State(state): State<AppState>,
    Path(action): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/repair/{action}"),
        "server.repair.read",
    )
    .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/repair/{action}"),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn server_repair_post(
    State(state): State<AppState>,
    Path(action): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/repair/{action}"),
        "server.repair.run",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/host/repair/{action}"),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_search_index_rebuild(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/search-index/rebuild",
        "server.search_index.rebuild",
    )
    .await?;
    let res = state
        .db_op(Some(&caller), "search.rebuild", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn server_trusted_proxies_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/trusted-proxies",
        "server.trusted_proxies.read",
    )
    .await?;
    let res = state
        .store_read("server.trusted_proxies.get", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_trusted_proxies_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/trusted-proxies",
        "server.trusted_proxies.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.trusted_proxies.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn server_trusted_proxies_sub_get(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/trusted-proxies/{rest}"),
        "server.trusted_proxies.read",
    )
    .await?;
    let res = state
        .store_read(
            "server.trusted_proxies.sub",
            json!({ "caller": caller, "path": rest }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_trusted_proxies_sub_post(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/trusted-proxies/{rest}"),
        "server.trusted_proxies.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.trusted_proxies.sub",
            json!({ "path": rest, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_remote_service_ips_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/remote-service-ips",
        "server.remote_service_ips.read",
    )
    .await?;
    let res = state
        .store_read("server.remote_service_ips.get", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_remote_service_ips_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/remote-service-ips",
        "server.remote_service_ips.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.remote_service_ips.put",
            Value::Object(parsed),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_integrations_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/integrations",
        "server.integrations.read",
    )
    .await?;
    let res = state
        .store_read("server.integrations.get", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_integrations_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/integrations",
        "server.integrations.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.integrations.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn server_integrations_test(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/integrations/test",
        "server.integrations.test",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.integrations.test", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn server_file_sharing_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/file-sharing",
        "server.file_sharing.read",
    )
    .await?;
    let res = state
        .store_read("server.file_sharing.get", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_file_sharing_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/file-sharing",
        "server.file_sharing.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.file_sharing.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn server_file_sharing_apply(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/file-sharing/apply",
        "server.file_sharing.apply",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.file_sharing.apply", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn server_file_sharing_authorize(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
    method: &Method,
    path: &str,
    root_action: &str,
    owner_action: &str,
) -> Result<(CallerContext, Option<Account>), ApiError> {
    require_any_entry_point(state, &[EntryPoint::Xwhm, EntryPoint::Xpanel])?;
    let caller = state.authenticate_request(headers, meta).await?;
    forbid_mailbox_principal(
        &caller,
        "hosting account or administrator access is required",
    )?;
    if state.entry_point() == Some(EntryPoint::Xpanel) {
        let Some(aid) = caller.account_id() else {
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "active hosting account owner access is required",
            ));
        };
        let acct = state
            .assert_can_access_account(&caller, aid, owner_action, true)
            .await?;
        if acct.status != xpanel_core::AccountStatus::Active {
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "active hosting account access is required",
            ));
        }
        state
            .assert_account_features(&caller, &acct, &["file-manager"])
            .await?;
        return Ok((caller, Some(acct)));
    }
    let _ = (method, path);
    state.assert_root(&caller, root_action).await?;
    Ok((caller, None))
}

async fn server_file_sharing_links_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, acct) = server_file_sharing_authorize(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/file-sharing/links",
        "server.file_sharing.read",
        "files.share.read",
    )
    .await?;
    let res = state
        .store_read(
            "server.file_sharing.links.list",
            json!({
                "caller": caller,
                "accountId": acct.as_ref().map(|a| a.id.as_str()),
            }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_file_sharing_links_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, acct) = server_file_sharing_authorize(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/file-sharing/links",
        "server.file_sharing.write",
        "files.share.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.file_sharing.links.create",
            json!({
                "caller": caller,
                "accountId": acct.as_ref().map(|a| a.id.as_str()),
                "username": acct.as_ref().map(|a| a.username.as_str()),
                "home": acct.as_ref().map(|a| a.home.as_str()),
                "body": parsed,
            }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn server_file_sharing_links_revoke(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, acct) = server_file_sharing_authorize(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/server/file-sharing/links/{id}"),
        "server.file_sharing.write",
        "files.share.write",
    )
    .await?;
    let res = state
        .store_mutate(
            &caller,
            "server.file_sharing.links.revoke",
            json!({
                "caller": caller,
                "id": id,
                "accountId": acct.as_ref().map(|a| a.id.as_str()),
            }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_announcements_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/announcements",
        "announcements.manage",
    )
    .await?;
    let res = state
        .store_read("server.announcements.list", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_announcements_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/announcements",
        "announcements.manage",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.announcements.create",
            Value::Object(parsed),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn server_announcements_email(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/announcements/email",
        "announcements.email",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.announcements.email", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn server_announcements_patch(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "announcement not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PATCH,
        &format!("/api/server/announcements/{id}"),
        "announcements.manage",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.announcements.update",
            json!({ "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_announcements_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "announcement not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/server/announcements/{id}"),
        "announcements.manage",
    )
    .await?;
    let res = state
        .store_mutate(&caller, "server.announcements.delete", json!({ "id": id }))
        .await?;
    Ok(json_response(res))
}

async fn server_announcements_archive(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "announcement not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/announcements/{id}/archive"),
        "announcements.manage",
    )
    .await?;
    let mut parsed = parse_json_object(&body)?;
    parsed.insert("status".to_owned(), Value::String("archived".to_owned()));
    let res = state
        .store_mutate(
            &caller,
            "server.announcements.update",
            json!({ "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_account_templates_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/account-templates",
        "server.account_templates.read",
    )
    .await?;
    let res = state
        .store_read("server.account_templates.list", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_account_templates_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/account-templates",
        "server.account_templates.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.account_templates.create",
            Value::Object(parsed),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn server_account_templates_put(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        &format!("/api/server/account-templates/{id}"),
        "server.account_templates.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.account_templates.update",
            json!({ "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_account_templates_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/server/account-templates/{id}"),
        "server.account_templates.write",
    )
    .await?;
    let res = state
        .store_mutate(
            &caller,
            "server.account_templates.delete",
            json!({ "id": id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_account_enhancements_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/account-enhancements",
        "server.account_enhancements.read",
    )
    .await?;
    let res = state
        .store_read("server.account_enhancements.get", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_account_enhancements_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/account-enhancements",
        "server.account_enhancements.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.account_enhancements.put",
            Value::Object(parsed),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_web_stats_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/web-stats",
        "server.web_stats.read",
    )
    .await?;
    let res = state.store_read("server.web_stats.get", json!({})).await?;
    Ok(json_response(res))
}

async fn server_web_stats_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/web-stats",
        "server.web_stats.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.web_stats.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn server_web_stats_process(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/web-stats/process",
        "server.web_stats.process",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/web-stats/process",
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_nginx_proxy_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/nginx-proxy",
        "server.nginx_proxy.read",
    )
    .await?;
    let res = state
        .store_read("server.nginx_proxy.get", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_nginx_proxy_cache(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/nginx-proxy/cache",
        "server.nginx_proxy.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/nginx-proxy/cache",
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_nginx_proxy_domain_get(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let domain = normalize_domain_name(&name)?;
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/nginx-proxy/domains/{domain}"),
        "server.nginx_proxy.read",
    )
    .await?;
    let res = state
        .store_read("server.nginx_proxy.domain.get", json!({ "domain": domain }))
        .await?;
    Ok(json_response(res))
}

async fn server_nginx_proxy_domain_post(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let domain = normalize_domain_name(&name)?;
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/nginx-proxy/domains/{domain}"),
        "server.nginx_proxy.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.nginx_proxy.domain.post",
            json!({ "domain": domain, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_ftp_settings_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/ftp/settings",
        "server.ftp.read",
    )
    .await?;
    let res = state
        .store_read("server.ftp.settings.get", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_ftp_settings_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/ftp/settings",
        "server.ftp.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.ftp.settings.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn server_ftp_log_activity(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/ftp-log/activity",
        "server.ftp_log.read",
    )
    .await?;
    let suffix = q.map(|s| format!("?{s}")).unwrap_or_default();
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/ftp/log{suffix}"),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn server_ftp_log_raw(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/ftp-log/raw",
        "server.ftp_log.read",
    )
    .await?;
    let suffix = q.map(|s| format!("?{s}")).unwrap_or_default();
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/ftp/log/raw{suffix}"),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn server_observation_get(
    State(state): State<AppState>,
    Path(kind): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    if !matches!(kind.as_str(), "network" | "role" | "timers") {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "server observation kind not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/server-observation/{kind}"),
        "server.observation.read",
    )
    .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/server-observation/{kind}"),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn server_health_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/server-health",
        "server.health.read",
    )
    .await?;
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/server-health", None)
        .await?;
    Ok(json_response(res))
}

async fn server_limits_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/server-limits",
        "server.limits.read",
    )
    .await?;
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/server-limits", None)
        .await?;
    Ok(json_response(res))
}

async fn server_support_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/support",
        "server.support.read",
    )
    .await?;
    let res = state
        .store_read("server.support.get", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn server_support_bundle(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/support/bundle",
        "server.support.bundle",
    )
    .await?;
    let suffix = q.map(|s| format!("?{s}")).unwrap_or_default();
    state
        .forward_agent_raw(
            Some(&caller),
            Method::GET,
            &format!("/host/support/bundle{suffix}"),
            None,
            None,
        )
        .await
}

async fn server_metrics_export_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/metrics-export",
        "server.metrics_export.read",
    )
    .await?;
    let res = state
        .store_read("server.metrics_export.get", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_metrics_export_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/metrics-export",
        "server.metrics_export.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.metrics_export.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn server_error_reporting_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/error-reporting",
        "server.error_reporting.read",
    )
    .await?;
    let res = state
        .store_read("server.error_reporting.get", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_error_reporting_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/error-reporting",
        "server.error_reporting.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.error_reporting.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn server_error_reporting_test(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/error-reporting/test",
        "server.error_reporting.test",
    )
    .await?;
    let res = state
        .store_mutate(&caller, "server.error_reporting.test", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_config_as_code_get(
    State(state): State<AppState>,
    Path(action): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    if action != "export" {
        return Err(ApiError::unchanged(ErrorCode::NotFound, "action not found"));
    }
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/config-as-code/export",
        "server.config_as_code.export",
    )
    .await?;
    let res = state
        .store_read("server.config_as_code.export", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_config_as_code_post(
    State(state): State<AppState>,
    Path(action): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !matches!(action.as_str(), "preview" | "apply") {
        return Err(ApiError::unchanged(ErrorCode::NotFound, "action not found"));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/config-as-code/{action}"),
        "server.config_as_code.apply",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            &format!("server.config_as_code.{action}"),
            Value::Object(parsed),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_panel_backups_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/panel-backups",
        "server.panel_backups.list",
    )
    .await?;
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/panel-backups", None)
        .await?;
    Ok(json_response(res))
}

async fn server_panel_backups_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/panel-backups",
        "server.panel_backups.create",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/panel-backups",
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_panel_backups_download(
    State(state): State<AppState>,
    Path(file): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/panel-backups/{file}"),
        "server.panel_backups.download",
    )
    .await?;
    state
        .forward_agent_raw(
            Some(&caller),
            Method::GET,
            &format!("/host/panel-backups/{file}"),
            None,
            None,
        )
        .await
}

async fn server_application_projects_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/application-projects",
        "server.application_projects.read",
    )
    .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            "/host/application-projects",
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn server_application_projects_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/application-projects",
        "server.application_projects.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/application-projects",
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_application_projects_log(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/application-projects/log",
        "server.application_projects.read",
    )
    .await?;
    let suffix = q.map(|s| format!("?{s}")).unwrap_or_default();
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/application-projects/log{suffix}"),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn server_demo_mode_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/demo-mode",
        "server.demo_mode.read",
    )
    .await?;
    let res = state.store_read("server.demo_mode.get", json!({})).await?;
    Ok(json_response(res))
}

async fn server_demo_mode_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/demo-mode",
        "server.demo_mode.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.demo_mode.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn server_registered_apps(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/registered-apps",
        "server.registered_apps.read",
    )
    .await?;
    let res = state
        .store_read("server.registered_apps.list", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_site_software_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/site-software",
        "server.site_software.read",
    )
    .await?;
    let res = state
        .store_read("server.site_software.get", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_site_software_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/site-software",
        "server.site_software.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.site_software.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn server_site_software_sub_get(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/site-software/{rest}"),
        "server.site_software.read",
    )
    .await?;
    let res = state
        .store_read(
            "server.site_software.dispatch",
            json!({ "caller": caller, "method": "GET", "path": rest, "query": q.unwrap_or_default() }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_site_software_sub_post(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/site-software/{rest}"),
        "server.site_software.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.site_software.dispatch",
            json!({ "caller": caller, "method": "POST", "path": rest, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_plugins_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/plugins",
        "server.plugins.read",
    )
    .await?;
    let res = state.store_read("server.plugins.list", json!({})).await?;
    Ok(json_response(res))
}

async fn server_plugins_install(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/plugins",
        "server.plugins.install",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.plugins.install", Value::Object(parsed))
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn server_plugins_delete(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/server/plugins/{name}"),
        "server.plugins.delete",
    )
    .await?;
    let res = state
        .store_mutate(&caller, "server.plugins.delete", json!({ "name": name }))
        .await?;
    Ok(json_response(res))
}

async fn server_plugins_package(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/plugins/{name}/package"),
        "server.plugins.read",
    )
    .await?;
    state
        .handle_hook_op(
            "server-plugin-package",
            &headers,
            "",
            Bytes::new(),
            Some(&name),
        )
        .await
}

async fn server_plugin_generator(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/plugin-generator",
        "server.plugins.generate",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.plugin_generator", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn server_themes_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/themes",
        "server.themes.read",
    )
    .await?;
    let res = state.store_read("server.themes.list", json!({})).await?;
    Ok(json_response(res))
}

async fn server_themes_install(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/themes",
        "server.themes.install",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.themes.install", Value::Object(parsed))
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn server_themes_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/server/themes/{id}"),
        "server.themes.delete",
    )
    .await?;
    let res = state
        .store_mutate(&caller, "server.themes.delete", json!({ "id": id }))
        .await?;
    Ok(json_response(res))
}

async fn server_themes_clone(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/themes/{id}/clone"),
        "server.themes.clone",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.themes.clone",
            json!({ "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn server_themes_package(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/themes/{id}/package"),
        "server.themes.read",
    )
    .await?;
    state
        .handle_hook_op(
            "server-theme-package",
            &headers,
            "",
            Bytes::new(),
            Some(&id),
        )
        .await
}

async fn server_hooks_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/hooks",
        "server.hooks.read",
    )
    .await?;
    let res = state.store_read("server.hooks.list", json!({})).await?;
    Ok(json_response(res))
}

async fn server_hooks_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/hooks",
        "server.hooks.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.hooks.create", Value::Object(parsed))
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn server_hooks_patch(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PATCH,
        &format!("/api/server/hooks/{id}"),
        "server.hooks.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.hooks.update",
            json!({ "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_hooks_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/server/hooks/{id}"),
        "server.hooks.write",
    )
    .await?;
    let res = state
        .store_mutate(&caller, "server.hooks.delete", json!({ "id": id }))
        .await?;
    Ok(json_response(res))
}

async fn server_hooks_move(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/hooks/{id}/move"),
        "server.hooks.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.hooks.move",
            json!({ "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_op_get_resolvers(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/resolvers",
        "server.operations.read",
    )
    .await?;
    let res = state
        .store_read("server.ops.resolvers.get", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_op_put_resolvers(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/resolvers",
        "server.operations.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.ops.resolvers.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn server_domain_forwards_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/domain-forwards",
        "server.operations.read",
    )
    .await?;
    let res = state
        .store_read("server.ops.domain_forwards.list", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_domain_forwards_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/domain-forwards",
        "server.operations.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.ops.domain_forwards.create",
            Value::Object(parsed),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn server_domain_forwards_delete(
    State(state): State<AppState>,
    Path(domain): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let dom = normalize_domain_name(&domain)?;
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/server/domain-forwards/{dom}"),
        "server.operations.write",
    )
    .await?;
    let res = state
        .store_mutate(
            &caller,
            "server.ops.domain_forwards.delete",
            json!({ "domain": dom }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_domain_forwards_cert(
    State(state): State<AppState>,
    Path(domain): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let dom = normalize_domain_name(&domain)?;
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/domain-forwards/{dom}/certificate"),
        "server.operations.write",
    )
    .await?;
    let res = state
        .store_mutate(
            &caller,
            "server.ops.domain_forwards.certificate",
            json!({ "domain": dom }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_role_profile_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/role-profile",
        "server.operations.read",
    )
    .await?;
    let res = state
        .store_read("server.ops.role_profile.get", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_role_profile_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/role-profile",
        "server.operations.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.ops.role_profile.put",
            Value::Object(parsed),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_role_profile_review(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/role-profile/review",
        "server.operations.read",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_read(
            "server.ops.role_profile.review",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_service_selection_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/service-selection",
        "server.operations.read",
    )
    .await?;
    let res = state
        .store_read("server.ops.service_selection.get", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_service_selection_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/service-selection",
        "server.operations.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.ops.service_selection.put",
            Value::Object(parsed),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_system_mail_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/system-mail",
        "server.operations.read",
    )
    .await?;
    let res = state
        .store_read("server.ops.system_mail.get", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_system_mail_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/system-mail",
        "server.operations.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.ops.system_mail.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn server_panel_tls_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/panel-tls",
        "server.operations.read",
    )
    .await?;
    let res = state
        .store_read("server.ops.panel_tls.get", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_panel_tls_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/panel-tls",
        "server.operations.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.ops.panel_tls.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn server_maintenance_schedule_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/maintenance-schedule",
        "server.operations.read",
    )
    .await?;
    let res = state
        .store_read("server.ops.maintenance_schedule.get", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_maintenance_schedule_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/maintenance-schedule",
        "server.operations.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.ops.maintenance_schedule.put",
            Value::Object(parsed),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_update_preferences_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/update-preferences",
        "server.operations.read",
    )
    .await?;
    let res = state
        .store_read("server.ops.update_preferences.get", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_update_preferences_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/update-preferences",
        "server.operations.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.ops.update_preferences.put",
            Value::Object(parsed),
        )
        .await?;
    Ok(json_response(res))
}
