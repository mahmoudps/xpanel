//! xWHM administrative, reseller, DNS, service, firewall, mail-ops, backup,
//! transfer, upgrade, branding, panel, audit, and job routes.

use crate::AppState;
use crate::account_provision;
use crate::measured_usage;
use crate::routes::{
    ApiError, AuditScope, CallerContext, agent_reply, ensure_allowed_single_query, ensure_no_query,
    forbid_mailbox_principal, is_canonical_uuid, is_valid_username, job_log_query, json_response,
    json_status, normalize_domain_name, parse_json_object, reader_locale, reject_unknown_keys,
    require_any_entry_point, require_entry_point, started_job, translate_items, translate_texts,
};
use crate::session::RequestMeta;
use axum::Extension;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};
use serde_json::{Map, Value, json};
use xpanel_core::{Account, EntryPoint, ErrorCode, Principal};

pub fn router() -> Router<AppState> {
    Router::new()
        // xWHM Overview, Summaries, Admin Preferences, Notifications, Search & Metrics
        .route("/api/server/assistant", get(assistant_get))
        .route("/api/server/assistant/{action}", post(assistant_post))
        .route("/api/server/overview", get(server_overview))
        .route(
            "/api/server/ops-assistant",
            get(crate::ops_assistant::report),
        )
        .route(
            "/api/server/ops-assistant/{command}",
            post(crate::ops_assistant::command),
        )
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
        .route("/api/setup/wizard", get(setup_wizard_get))
        .route("/api/setup/wizard/complete", post(setup_wizard_complete))
        .route(
            "/api/server/settings",
            get(server_settings_get).put(server_settings_put),
        )
        .route("/api/server/settings-index", get(server_settings_index))
        .route("/api/server/tuning", get(server_tuning_get))
        .route("/api/server/tuning/{action}", post(server_tuning_post))
        .route("/api/server/hostname", post(server_hostname_post))
        .route("/api/server/quotas/init", post(server_quotas_init))
        .route("/api/server/info", get(server_info_get))
        .route("/api/server/drift", get(server_drift_get))
        .route("/api/server/services", get(server_services_get))
        .route(
            "/api/server/services/{*rest}",
            get(server_services_sub_get).post(server_services_sub_post),
        )
        .route("/api/generations", get(generations_list))
        .route("/api/generations/{id}/rollback", post(generations_rollback))
        .route(
            "/api/generations/{id}/resolve-failed",
            post(generations_resolve_failed),
        )
        .route("/api/reconcile", post(reconcile_post))
        .route("/api/server/reconcile", post(reconcile_post))
        .route("/api/audit", get(audit_list))
        .route("/api/audit/export", get(audit_export))
        .route("/api/audit/integrity", get(audit_integrity))
        .route("/api/jobs", get(jobs_list))
        .route("/api/jobs/{id}", get(jobs_get))
        .route("/api/jobs/{id}/log", get(jobs_log))
        .route("/api/jobs/{id}/cancel", post(jobs_cancel))
        // Accounts, Plans, Feature Lists, Resellers, IPs & Domain Bulk Actions
        .route("/api/accounts", get(accounts_list).post(accounts_create))
        .route(
            "/api/server/account-trash",
            get(account_trash).post(account_trash).delete(account_trash),
        )
        .route("/api/accounts/preflight", get(accounts_preflight))
        .route("/api/accounts/health", get(accounts_health))
        .route(
            "/api/accounts/repair/preview",
            post(accounts_repair_preview),
        )
        .route("/api/accounts/repair/run", post(accounts_repair_run))
        .route("/api/accounts/admin", get(accounts_admin_get))
        .route("/api/accounts/disk-quotas", get(accounts_disk_quotas))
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
            "/api/accounts/{account}/rename",
            get(accounts_rename_status).post(accounts_rename),
        )
        .route(
            "/api/accounts/{account}/rename/plan",
            post(accounts_rename_plan),
        )
        .route(
            "/api/accounts/{account}/rename/undo",
            post(accounts_rename_undo),
        )
        .route(
            "/api/accounts/{account}/rearrange",
            get(accounts_rearrange)
                .post(accounts_rearrange)
                .delete(accounts_rearrange),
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
            "/api/dns/zones/{zone_name}/provider-records",
            get(dns_provider_records_get),
        )
        .route(
            "/api/dns/zones/{zone_name}/mail-provider",
            put(dns_mail_provider_apply).post(dns_mail_provider_preview),
        )
        .route(
            "/api/dns/templates",
            get(dns_templates_get).put(dns_templates_put),
        )
        .route("/api/dns/templates/apply", post(dns_templates_apply))
        .route("/api/dns/email-auth/batch", post(dns_email_auth_batch))
        .route("/api/dns/cleanup", post(dns_cleanup))
        // Firewall, Security Workspace, Certificate Workspace, Server SSL & SSH/Terminal
        .route("/api/server/sec/flood", get(flood_get).put(flood_put))
        .route("/api/server/sec/flood/reset", post(flood_reset))
        .route("/api/firewall", get(firewall_get))
        .route("/api/firewall/policy", put(firewall_policy_put))
        .route("/api/firewall/rules", post(firewall_rules_create))
        .route(
            "/api/firewall/rules/{id}",
            patch(firewall_rules_update).delete(firewall_rules_delete),
        )
        .route("/api/firewall/rules/{id}/move", post(firewall_rules_move))
        .route("/api/firewall/order", put(firewall_rules_order))
        .route("/api/firewall/doors/{id}", put(firewall_doors_update))
        .route(
            "/api/firewall/countries",
            put(firewall_countries_update).delete(firewall_countries_clear),
        )
        .route("/api/firewall/trusted", put(firewall_trusted_update))
        .route(
            "/api/firewall/attack",
            post(firewall_attack_start).delete(firewall_attack_stop),
        )
        .route("/api/firewall/test", post(firewall_test))
        .route("/api/firewall/history", get(firewall_history))
        .route(
            "/api/firewall/bans",
            get(firewall_bans_get).post(firewall_bans_block),
        )
        .route("/api/firewall/bans/unban", post(firewall_bans_unban))
        .route("/api/firewall/confirm", post(firewall_confirm))
        .route("/api/firewall/export", get(firewall_export))
        .route("/api/firewall/import", post(firewall_import))
        .route(
            "/api/firewall/staged",
            get(firewall_staged_get)
                .put(firewall_staged_put)
                .delete(firewall_staged_delete),
        )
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
        .route("/api/certificate-workspace", get(certificate_workspace_get))
        .route(
            "/api/certificate-workspace/install",
            post(certificate_workspace_install),
        )
        .route(
            "/api/certificate-workspace/{*rest}",
            get(certificate_workspace_sub_get).delete(certificate_workspace_sub_delete),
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
        .route("/api/server/mail-tls-policies", get(server_mail_tls_get))
        .route(
            "/api/server/mail-tls-policies/check",
            post(server_mail_tls_check),
        )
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
            "/api/server/mailx-config/backups",
            get(server_mailx_backups_list).post(server_mailx_backup_create),
        )
        .route(
            "/api/server/mailx-config/backups/{id}",
            get(server_mailx_backup_get),
        )
        .route(
            "/api/server/mailx-config/restore",
            post(server_mailx_restore),
        )
        .route("/api/server/mailx-config/reset", post(server_mailx_reset))
        .route("/api/server/mailing-lists", get(server_mailing_lists_get))
        .route(
            "/api/server/mailing-lists/restart",
            post(server_mailing_lists_restart),
        )
        .route(
            "/api/server/mailing-lists/{id}/password",
            put(server_mailing_lists_password),
        )
        .route("/api/server/mail/marketing", get(server_mail_marketing_get))
        .route(
            "/api/server/mail/marketing/{group}/{verb}",
            post(server_mail_marketing_post),
        )
        .route(
            "/api/server/mail/outbound/holds/{action}",
            post(server_mail_outbound_hold),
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
        .route("/api/backups/archives", post(backup_archives_open))
        .route(
            "/api/backups/archives/{folder}/{file}",
            get(backup_archives_download),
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
            get(transfers_source_package_artifact).delete(transfers_source_package_archive_delete),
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
            "/api/transfers/server-settings/{id}",
            get(transfers_server_settings_get)
                .post(transfers_server_settings_post)
                .delete(transfers_server_settings_delete),
        )
        .route(
            "/api/transfers/cpanel-imports",
            post(transfers_cpanel_imports_create),
        )
        .route(
            "/api/transfers/cpanel-imports/inbox",
            get(transfers_cpanel_imports_inbox),
        )
        .route(
            "/api/transfers/cpanel-imports/report",
            get(transfers_cpanel_imports_report),
        )
        .route(
            "/api/transfers/cpanel-imports/switch/{id}",
            get(transfers_cpanel_imports_switch_plan),
        )
        .route(
            "/api/transfers/cpanel-imports/account",
            post(transfers_cpanel_imports_account),
        )
        .route(
            "/api/transfers/cpanel-imports/account/certificate",
            post(transfers_cpanel_account_certificate),
        )
        .route(
            "/api/transfers/cpanel-imports/account/inventory",
            post(transfers_cpanel_account_inventory),
        )
        .route(
            "/api/transfers/cpanel-imports/ssh",
            post(transfers_cpanel_imports_ssh),
        )
        .route(
            "/api/transfers/cpanel-imports/ssh/accounts",
            post(transfers_cpanel_ssh_accounts),
        )
        .route(
            "/api/transfers/cpanel-imports/ssh/stop",
            post(transfers_cpanel_ssh_stop),
        )
        .route(
            "/api/transfers/cpanel-imports/ssh/packages",
            post(transfers_cpanel_ssh_packages),
        )
        .route(
            "/api/transfers/cpanel-imports/ssh/packages/import",
            post(transfers_cpanel_ssh_packages_import),
        )
        .route(
            "/api/transfers/cpanel-imports/ssh/settings",
            post(transfers_cpanel_ssh_settings),
        )
        .route(
            "/api/transfers/cpanel-imports/ssh/settings/apply",
            post(transfers_cpanel_ssh_settings_apply),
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
        .route("/api/server/upgrade/check", post(server_upgrade_check))
        .route("/api/server/upgrade/fetch", post(server_upgrade_fetch))
        .route(
            "/api/server/updates/{action}",
            get(server_updates_action_get).post(server_updates_action),
        )
        // Branding, Panel Settings, Languages, API Tokens, WHMCS, Developer, Tools & Remaining /api/server/*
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
            get(panel_languages_catalog_get)
                .put(panel_languages_catalog_put)
                .delete(panel_languages_catalog_delete),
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
            "/api/server/panel-access/certificate",
            post(panel_access_certificate_post),
        )
        .route(
            "/api/server/panel-access/service",
            post(panel_access_service_post),
        )
        .route(
            "/api/server/panel-access/temporary-logins",
            get(panel_access_temporary_list).post(panel_access_temporary_create),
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
        .route("/api/server/schedulers", get(server_schedulers_get))
        .route(
            "/api/alerting/{*rest}",
            get(alerting).post(alerting).put(alerting).delete(alerting),
        )
        .route("/api/server/nodes", get(server_nodes_get))
        .route(
            "/api/server/nodes/{id}",
            post(server_nodes_post)
                .patch(server_nodes_patch)
                .delete(server_nodes_delete),
        )
        .route(
            "/api/server/nodes/{id}/migration-grant",
            post(server_nodes_grant_post).delete(server_nodes_grant_delete),
        )
        .route(
            "/api/server/standby",
            get(standby_get).put(standby_put).delete(standby_delete),
        )
        .route("/api/server/standby/sync", post(standby_sync))
        .route(
            "/api/server/standby/switch",
            get(standby_switch_plan).post(standby_switch),
        )
        .route(
            "/api/server/standby/return",
            get(standby_return_plan).post(standby_return),
        )
        .route(
            "/api/server/nodes/peer/{*rest}",
            get(server_nodes_peer).post(server_nodes_peer),
        )
        // In-place migrations of this server from another panel
        .route(
            "/api/server/inplace/runs",
            get(crate::inplace_migration::runs),
        )
        .route(
            "/api/server/inplace/runs/{id}",
            get(crate::inplace_migration::run),
        )
        .route(
            "/api/server/inplace/runs/{id}/verify",
            post(crate::inplace_migration::verify),
        )
        .route(
            "/api/server/inplace/runs/{id}/rollback",
            post(crate::inplace_migration::rollback),
        )
        .route(
            "/api/server/inplace/runs/{id}/cleanup",
            post(crate::inplace_migration::cleanup),
        )
        .route(
            "/api/server/inplace/runs/{id}/accounts",
            post(crate::inplace_migration::accounts_apply),
        )
        .route(
            "/api/server/inplace/runs/{id}/accounts/{user}",
            put(crate::inplace_migration::account_put)
                .post(crate::inplace_migration::account_settle)
                .delete(crate::inplace_migration::account_delete),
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
            "/api/server/dns-cluster/members",
            post(server_dns_cluster_member_add),
        )
        .route(
            "/api/server/dns-cluster/members/{name}",
            put(server_dns_cluster_member_update).delete(server_dns_cluster_member_remove),
        )
        .route(
            "/api/server/dns-cluster/members/{name}/reset",
            post(server_dns_cluster_member_reset),
        )
        .route(
            "/api/server/dns-cluster/inbound",
            post(server_dns_cluster_inbound_issue),
        )
        .route(
            "/api/server/dns-cluster/inbound/{name}",
            delete(server_dns_cluster_inbound_revoke),
        )
        .route(
            "/api/server/dns-cluster/sync",
            post(server_dns_cluster_sync),
        )
        .route("/api/server/dns-tools", get(server_dns_tools_get))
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
            put(server_announcements_put).delete(server_announcements_delete),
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
        .route(
            "/api/server/registered-apps",
            get(server_registered_apps).post(server_registered_apps_save),
        )
        .route(
            "/api/server/registered-apps/{name}",
            delete(server_registered_apps_delete),
        )
        .route(
            "/api/server/applications",
            get(server_applications_get).put(server_applications_put),
        )
        .route(
            "/api/server/applications/check",
            post(server_applications_check),
        )
        .route(
            "/api/server/applications/index",
            post(server_applications_index),
        )
        .route(
            "/api/server/applications/accounts/{username}",
            get(server_account_applications).post(server_account_applications_change),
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

async fn assistant_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/assistant",
        "server.assistant.read",
    )
    .await?;
    if !caller.in_person() {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "interactive root access is required",
        ));
    }
    let mut view = crate::assistant::view(&state).await?;
    translate_items(&mut view, "allowList", "summary", reader_locale(&headers));
    Ok(json_response(view))
}

async fn assistant_post(
    State(state): State<AppState>,
    Path(action): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let path = format!("/api/server/assistant/{action}");
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &path,
        "server.assistant.write",
    )
    .await?;
    if !caller.in_person() {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "interactive root access is required",
        ));
    }
    let result = crate::assistant::post(
        &state,
        &caller,
        &action,
        Value::Object(parse_json_object(&body)?),
    )
    .await?;
    Ok(json_response(result))
}

pub(crate) async fn require_root_admin(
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
    let raw = state
        .store_read("accounts.list_scoped", json!({ "caller": caller }))
        .await?;
    let mut ids = Vec::new();
    if let Some(arr) = raw.get("accounts").and_then(Value::as_array) {
        for item in arr {
            if let Some(id) = item.get("id").and_then(Value::as_str) {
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
    if caller.is_root() {
        if let Some(aid) = requested_account_id.filter(|s| !s.is_empty()) {
            let acct = state
                .assert_can_access_account(caller, aid, action, false)
                .await?;
            return Ok(Some(acct));
        }
        return Ok(None);
    }

    let held = state
        .store_read("dns.zones.holder", json!({ "zone": zone }))
        .await?;
    if held["saved"] == true {
        let Some(existing_aid) = held["accountId"].as_str() else {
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
        state.db_op(Some(&caller), "audit.page", json!({ "query": "limit=8" })),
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

    let services = host_services_val
        .as_ref()
        .and_then(|v| v.get("services"))
        .cloned();

    // The agent checks drift live on this request: its report counts the drifted files.
    let drift_count = host_drift_val
        .as_ref()
        .filter(|d| d.get("manifestMissing") != Some(&Value::Bool(true)))
        .and_then(|d| d.get("items").and_then(Value::as_array))
        .map(|items| items.len() as u64);
    let drift_checked_at = drift_count
        .map(|_| json!(crate::session::now_iso_utc()))
        .unwrap_or(Value::Null);

    let hostname = host_sample
        .as_ref()
        .and_then(|h| h.get("hostname"))
        .cloned()
        .unwrap_or(Value::Null);
    let panel_hostname = host_sample
        .as_ref()
        .and_then(|h| h.get("panelDomain"))
        .cloned()
        .unwrap_or(Value::Null);

    let active_val = active_gen.ok().and_then(|v| v.get("generation").cloned());
    let rollback_val = rollback_gen.ok().and_then(|v| v.get("generation").cloned());
    let mut audit = audit_res.unwrap_or_default();
    super::label_audit_entries(&mut audit, super::reader_locale(&headers));

    Ok(json_response(json!({
        "hostname": hostname,
        "panelHostname": panel_hostname,
        "hostSample": host_sample,
        "services": services,
        "driftCount": drift_count,
        "driftCheckedAt": drift_checked_at,
        "autoSsl": auto_ssl.ok().unwrap_or(Value::Null),
        "certificates": snap_val.get("certificates").cloned().unwrap_or(Value::Null),
        "generationId": active_val.as_ref().and_then(|g| g.get("id")).cloned().unwrap_or(Value::Null),
        "generationActivatedAt": active_val.as_ref().and_then(|g| g.get("activatedAt")).cloned().unwrap_or(Value::Null),
        "rollbackGenerationId": rollback_val.as_ref().and_then(|g| g.get("id")).cloned().unwrap_or(Value::Null),
        "performanceHistory": perf_res.as_ref().ok().map(crate::workspace_views::performance::overview),
        "recentAudit": audit.get("entries").cloned().unwrap_or_else(|| json!([])),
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
    let (resellers, accounts, quota, traffic) = tokio::join!(
        state.store_read("resellers.list", json!({})),
        state.store_read("accounts.admin.get", json!({ "caller": caller })),
        state.forward_agent_json(Some(&caller), Method::GET, measured_usage::QUOTA_PATH, None),
        state.forward_agent_json(
            Some(&caller),
            Method::GET,
            measured_usage::BANDWIDTH_PATH,
            None
        ),
    );
    let ids: Vec<String> = resellers?["resellers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["id"].as_str().map(str::to_owned))
        .collect();
    let owned: Vec<(Option<String>, String)> = accounts?["accounts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| {
            Some((
                a["ownerId"].as_str().map(str::to_owned),
                a["username"].as_str()?.to_owned(),
            ))
        })
        .collect();
    Ok(json_response(json!({
        "resellers": measured_usage::per_reseller(
            &ids,
            &owned,
            measured_usage::read_quota(quota.as_ref().ok()).as_ref(),
            measured_usage::read_traffic(traffic.as_ref().ok()).as_ref(),
        ),
    })))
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
    let marks = state
        .store_read("admin_notifications.marks", json!({ "caller": caller }))
        .await?;
    let res = state
        .db_op(
            Some(&caller),
            "admin_notifications.list",
            json!({ "marks": marks, "locale": reader_locale(&headers) }),
        )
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
    let (enabled, allow) = state
        .store_read("server.metrics_export.get", json!({}))
        .await
        .map(|v| {
            let enabled = v.pointer("/config/enabled") == Some(&Value::Bool(true))
                && v["invalid"] == Value::Bool(false);
            let allow: Vec<String> = v
                .pointer("/config/allow")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            (enabled, allow)
        })?;
    if !enabled {
        let mut err = ApiError::unchanged(
            ErrorCode::PreconditionFailed,
            "the metrics endpoint is turned off",
        );
        err.detail
            .insert("reason".to_owned(), json!("metrics_disabled"));
        return Err(err);
    }
    let source =
        state.extract_client_ip_with_meta(&headers, meta.as_deref().and_then(|m| m.remote_addr));
    // The shell of this server is not an address.
    if !allow.is_empty()
        && !caller.cli_peer
        && !source
            .and_then(|ip| ip.parse::<std::net::IpAddr>().ok())
            .is_some_and(|ip| allow.contains(&ip.to_string()))
    {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "this source address may not read metrics",
        ));
    }
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/monitoring/metrics", None)
        .await?;
    let text = metrics_text(&res)?.to_owned();
    let kind = "application/openmetrics-text; version=1.0.0; charset=utf-8";
    Ok((
        [
            (header::CONTENT_TYPE, kind),
            (header::CACHE_CONTROL, "no-store"),
        ],
        text,
    )
        .into_response())
}

fn metrics_text(response: &Value) -> Result<&str, ApiError> {
    response["text"]
        .as_str()
        .filter(|text| {
            text.starts_with("# TYPE ")
                && text.ends_with("\n# EOF\n")
                && text.lines().any(|line| line.starts_with("xpanel_"))
        })
        .ok_or_else(|| ApiError::unchanged(ErrorCode::ServiceUnavailable, "invalid agent response"))
}

#[test]
fn incomplete_metrics_are_unavailable() {
    for reply in [
        json!({}),
        json!({"text": false}),
        json!({"text": ""}),
        json!({"text": "# TYPE xpanel_cpus gauge\n"}),
        json!({"text": "# EOF\n"}),
        json!({"text": "# TYPE xpanel_cpus gauge\n# EOF\n"}),
    ] {
        assert_eq!(
            metrics_text(&reply).unwrap_err().status,
            StatusCode::SERVICE_UNAVAILABLE
        );
    }
    let text = "# TYPE xpanel_cpus gauge\nxpanel_cpus 2\n# EOF\n";
    assert_eq!(metrics_text(&json!({"text": text})).unwrap(), text);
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
    // Setup is complete once the server settings are saved; quotas are read on the host now.
    let (saved, quota) = tokio::join!(
        state.store_read("server.settings.get", json!({})),
        state.forward_agent_json(Some(&caller), Method::GET, "/host/quota/usage", None),
    );
    let saved = saved?;
    let filesystem = quota
        .as_ref()
        .ok()
        .and_then(|q| q.get("filesystem"))
        .cloned();
    let status = filesystem
        .as_ref()
        .and_then(|f| f.get("status"))
        .and_then(Value::as_str)
        .unwrap_or("unavailable")
        .to_owned();
    let reason = match &filesystem {
        Some(f) => f.get("reason").cloned().unwrap_or(Value::Null),
        None => json!("quota_state_unconfirmed"),
    };
    Ok(json_response(json!({
        "setupComplete": saved.get("setupComplete").cloned().unwrap_or(json!(false)),
        "settings": saved.get("settings").cloned().unwrap_or(Value::Null),
        "quotaInitialized": status == "enabled",
        "quotaInitialization": {
            "status": status,
            "filesystem": filesystem
                .as_ref()
                .and_then(|f| f.get("filesystem"))
                .cloned()
                .unwrap_or(json!("/home")),
            "reason": reason,
        },
    })))
}

/// Marks the first-run setup done once the server settings are saved; a second completion conflicts.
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
        .store_mutate(&caller, "setup.wizard.completed", json!({}))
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
    if parsed.get("engine").and_then(Value::as_str) == Some("openlitespeed") {
        let saved = state.store_read("server.settings.get", json!({})).await?;
        if saved["settings"]["engine"] != json!("openlitespeed") {
            // The switch renders OpenLiteSpeed's configuration and starts it: it must be installed.
            let ols = state
                .forward_agent_json(
                    Some(&caller),
                    Method::GET,
                    "/host/services/openlitespeed",
                    None,
                )
                .await?;
            if ols.get("installed") != Some(&Value::Bool(true)) {
                let mut err = ApiError::unchanged(
                    ErrorCode::EngineUnavailable,
                    "OpenLiteSpeed is not installed on this host: build the OpenLiteSpeed stack on \
                     the Web Stack tab first (its packages come from the LiteSpeed repository); \
                     the server keeps serving sites with Apache",
                );
                err.detail.insert("reason".to_owned(), json!("host_gated"));
                return Err(err);
            }
        }
    }
    let res = state
        .store_mutate(&caller, "server.settings.put", Value::Object(parsed))
        .await?;
    crate::server_network::ensure_primary_ipv4(&state, &caller).await?;
    Ok(json_response(res))
}

/// `GET /api/server/tuning`: the configuration wizard's host profile, goals, plan and last run.
async fn server_tuning_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/tuning",
        "server.tuning.read",
    )
    .await?;
    Ok(json_response(
        crate::server_tuning::view(&state, &caller).await?,
    ))
}

/// `POST /api/server/tuning/{plan|apply|revert}`.
async fn server_tuning_post(
    State(state): State<AppState>,
    Path(action): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let path = format!("/api/server/tuning/{action}");
    let label = match action.as_str() {
        "plan" => "server.tuning.read",
        "apply" | "revert" => "server.tuning.write",
        _ => {
            return Err(ApiError::unchanged(
                ErrorCode::NotFound,
                "unknown tuning action",
            ));
        }
    };
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &path,
        label,
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = match action.as_str() {
        "plan" => crate::server_tuning::plan_for(&state, &caller, &parsed).await?,
        "apply" => crate::server_tuning::apply(&state, &caller, &parsed).await?,
        _ => crate::server_tuning::revert(&state, &caller, &parsed).await?,
    };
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
    let mut res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/services/{rest}{suffix}"),
            None,
        )
        .await?;
    translate_texts(&mut res, &["mailClosed", "reason"], reader_locale(&headers));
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
    let (path, body) = (format!("/host/services/{rest}"), Value::Object(parsed));
    let res = if rest == "pear/change" {
        let action = "server.services.pear_change";
        host_change(&state, &caller, Method::POST, &path, body, action).await?
    } else {
        state
            .forward_agent_json(Some(&caller), Method::POST, &path, Some(body))
            .await?
    };
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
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

/// Clears a generation whose reconciliation waits for operator attention. The host checks the
/// live files against the journal; `attestPreActions` records the operator's attestation that
/// interrupted host prerequisites were verified.
async fn generations_resolve_failed(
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
        &format!("/api/generations/{gen_id}/resolve-failed"),
        "generations.resolve_failed",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    reject_unknown_keys(
        &parsed,
        &["attestPreActions"],
        "resolving a failed generation",
    )?;
    let attest = match parsed.get("attestPreActions") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "attestPreActions must be true or false",
            ));
        }
    };
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/generations/{gen_id}/resolve-failed"),
            Some(json!({ "attestPreActions": attest })),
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
    let mut res = state
        .db_op(
            Some(&caller),
            "audit.page",
            json!({ "query": q.unwrap_or_default() }),
        )
        .await?;
    super::label_audit_entries(&mut res, super::reader_locale(&headers));
    Ok(json_response(res))
}

/// Checks the hash chain of the whole log: every sealed entry against the one before it.
async fn audit_integrity(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/audit/integrity",
        "audit.integrity",
    )
    .await?;
    let res = state
        .db_op(Some(&caller), "audit.integrity", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn audit_export(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    crate::audit_log::export(
        &state,
        &caller,
        q.as_deref().unwrap_or_default(),
        reader_locale(&headers),
    )
    .await
}

/// One job the caller may read, and for a reseller the account it ran for: a job of another
/// owner's account or of the server is missing.
async fn readable_job(
    state: &AppState,
    caller: &CallerContext,
    headers: &HeaderMap,
    id: &str,
) -> Result<(Value, Option<Account>), ApiError> {
    let res = state
        .db_op(
            Some(caller),
            "jobs.get",
            json!({ "id": id, "locale": reader_locale(headers) }),
        )
        .await?;
    if caller.is_root() {
        return Ok((res, None));
    }
    let missing = || ApiError::unchanged(ErrorCode::NotFound, "job not found");
    let account = res["job"]["accountId"].as_str().ok_or_else(missing)?;
    let account = state
        .assert_can_access_account(caller, account, "account.jobs.read", false)
        .await
        .map_err(|_| missing())?;
    Ok((res, Some(account)))
}

async fn jobs_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let accounts = if caller.is_root() {
        None
    } else {
        Some(reseller_owned_account_ids(&state, &caller).await?)
    };
    let res = state
        .db_op(
            Some(&caller),
            "jobs.list",
            json!({
                "query": q.unwrap_or_default(), "locale": reader_locale(&headers),
                "accountIds": accounts,
            }),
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
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let (res, _) = readable_job(&state, &caller, &headers, &id).await?;
    Ok(json_response(res))
}

/// The log of one job, from `offset` up to `limit` bytes.
async fn jobs_log(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let query = job_log_query(q.as_deref(), &headers)?;
    let (_, account) = readable_job(&state, &caller, &headers, &id).await?;
    // The agent checks a reseller against the account the job ran for.
    let path = match account {
        Some(account) => format!("/accounts/{}/jobs/{id}/log{query}", account.username),
        None => format!("/jobs/{id}/log{query}"),
    };
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, &path, None)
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
    // A server transfer or a standby run is of this process and stops after its current account.
    let res = if crate::transfer_runs::stop_job(&state, &caller, &id).await?
        || crate::standby::stop_job(&state, &id)?
    {
        json!({ "job": { "id": id } })
    } else {
        state
            .forward_agent_json(
                Some(&caller),
                Method::POST,
                &format!("/jobs/{id}/cancel"),
                Some(json!({})),
            )
            .await?
    };
    super::job_reply(&state, &caller, &headers, res).await
}

async fn account_trash(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        "/api/server/account-trash",
        "accounts.trash",
    )
    .await?;
    if !caller.in_person() {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "a direct root session is required",
        ));
    }
    ensure_no_query(q.as_deref(), "account trash takes no query parameters")?;
    match method {
        Method::POST => Ok(json_response(
            change_account_trash(&state, &caller, parse_json_object(&body)?).await?,
        )),
        Method::DELETE => {
            delete_trashed_accounts(&state, &caller, &headers, &parse_json_object(&body)?).await
        }
        _ => Ok(json_response(
            state
                .store_read("accounts.trash.list", json!({"caller":caller}))
                .await?,
        )),
    }
}

/// Deletes accounts in the Trash for good, each through the account termination in turn and under
/// its own checks. The reply names each outcome and the one job that removes what the accounts
/// left on the server.
async fn delete_trashed_accounts(
    state: &AppState,
    caller: &CallerContext,
    headers: &HeaderMap,
    parsed: &Map<String, Value>,
) -> Result<Response, ApiError> {
    reject_unknown_keys(parsed, &["accounts"], "permanent account deletion")?;
    let mut results = Vec::new();
    let mut removed = Vec::new();
    let mut stopped = false;
    for id in bulk_account_ids(parsed)? {
        if stopped {
            results.push(bulk_result(&id, "not-attempted", None));
            continue;
        }
        let outcome = async {
            let target = state
                .store
                .get_account_by_id(&id)?
                .filter(|a| a.trash.is_some())
                .ok_or_else(|| {
                    ApiError::unchanged(ErrorCode::NotFound, "the account is not in the Trash")
                })?;
            assert_no_account_job(state, &target.id, &target.username).await?;
            let left = left_on_host(state, &Account::from(&target))?;
            let (res, not_applied) =
                delete_saved_account(state, caller, "accounts.trash.delete", &target.id, None)
                    .await?;
            removed.push(left);
            not_applied.map_or(Ok(res), Err)
        }
        .await;
        results.push(bulk_outcome(&id, outcome, &mut stopped));
    }
    let mut reply = bulk_reply("delete", stopped, results);
    translate_texts(&mut reply, &["message"], reader_locale(headers));
    if removed.is_empty() {
        return Ok(json_response(reply));
    }
    let started = state
        .forward_agent_json(
            Some(caller),
            Method::POST,
            "/host/accounts/cleanup",
            Some(json!({ "accounts": removed })),
        )
        .await
        .map_err(|err| host_cleanup_failed("the accounts in the Trash", err))?;
    reply["job"] = started["job"].clone();
    agent_reply(state, caller, headers, reply, StatusCode::OK).await
}

/// The accounts are gone from the panel; what they left on the host is not.
fn host_cleanup_failed(which: &str, mut err: ApiError) -> ApiError {
    tracing::error!(accounts = which, error = ?err, "host cleanup failed after account deletion");
    err.message = format!(
        "The account was removed from the panel but removing it from the server failed: {}",
        err.message
    );
    err.detail
        .insert("stateChanged".to_owned(), Value::Bool(true));
    err
}

pub(crate) async fn change_account_trash(
    state: &AppState,
    caller: &CallerContext,
    parsed: serde_json::Map<String, Value>,
) -> Result<Value, ApiError> {
    if !caller.is_root() || !caller.in_person() {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "a direct root session is required",
        ));
    }
    reject_unknown_keys(
        &parsed,
        &["action", "accountId", "expectedRevision"],
        "account trash",
    )?;
    let op = match parsed.get("action").and_then(Value::as_str) {
        Some("trash") => "accounts.trash",
        Some("restore") => "accounts.restore",
        _ => {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "choose trash or restore",
            ));
        }
    };
    let aid = parsed
        .get("accountId")
        .and_then(Value::as_str)
        .filter(|v| is_canonical_uuid(v))
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, "an account id is required"))?;
    if parsed
        .get("expectedRevision")
        .and_then(Value::as_u64)
        .is_none()
    {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "expectedRevision is required for account trash",
        ));
    }
    let name = state
        .store
        .get_account_by_id(aid)?
        .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "account not found"))?
        .username;
    assert_no_account_job(state, aid, &name).await?;
    state
        .store_mutate(
            caller,
            op,
            json!({"caller":caller, "accountId":aid,"body":parsed}),
        )
        .await
}

/// Refuses a change to an account that a queued or running job works on.
async fn assert_no_account_job(state: &AppState, id: &str, name: &str) -> Result<(), ApiError> {
    let db = state.require_db()?;
    let (id, name) = (id.to_owned(), name.to_owned());
    tokio::task::spawn_blocking(move || {
        use xpanel_db::repos::jobs::{JobQuery, JobStatus, list_jobs};
        for status in [JobStatus::Queued, JobStatus::Running] {
            let jobs = list_jobs(
                &db,
                &JobQuery {
                    status: Some(status),
                    limit: Some(500),
                    ..JobQuery::default()
                },
            )?;
            if jobs.len() == 500
                || jobs.iter().any(|job| {
                    job.account_id.as_ref() == Some(&id)
                        || job
                            .detail
                            .get("accounts")
                            .and_then(Value::as_array)
                            .is_some_and(|targets| targets.iter().any(|t| t == &name || t == &id))
                })
            {
                return Err(xpanel_core::XpanelError::new(
                    ErrorCode::Conflict,
                    "another account operation is in progress",
                ));
            }
        }
        Ok(())
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "account job check failed"))?
    .map_err(ApiError::from_xpanel)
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
        let (listed, quota, traffic) = tokio::join!(
            state.store_read("accounts.list_scoped", json!({ "caller": caller })),
            state.forward_agent_json(Some(&caller), Method::GET, measured_usage::QUOTA_PATH, None),
            state.forward_agent_json(
                Some(&caller),
                Method::GET,
                measured_usage::BANDWIDTH_PATH,
                None
            ),
        );
        let mut listed = listed?;
        let rows: Vec<(String, String)> = listed["accounts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| {
                Some((
                    a["id"].as_str()?.to_owned(),
                    a["username"].as_str()?.to_owned(),
                ))
            })
            .collect();
        listed["diskLimitsEnforced"] = quota
            .as_ref()
            .map_or(Value::Null, |report| report["enforced"].clone());
        listed["accountUsage"] = Value::Object(measured_usage::per_account(
            &rows,
            measured_usage::read_quota(quota.as_ref().ok()).as_ref(),
            measured_usage::read_traffic(traffic.as_ref().ok()).as_ref(),
        ));
        return Ok(json_response(listed));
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
    let res = create_account(state, caller, parsed, idempotency_key).await?;
    let status = if res.get("status").and_then(Value::as_str) == Some("accepted") {
        StatusCode::ACCEPTED
    } else {
        StatusCode::CREATED
    };
    Ok(json_status(res, status))
}

/// Creates the account with its skeleton. The creation runs to its recorded end whether or not
/// the client stays connected.
pub(crate) async fn create_account(
    state: AppState,
    caller: CallerContext,
    parsed: Map<String, Value>,
    idempotency_key: Option<String>,
) -> Result<Value, ApiError> {
    tokio::spawn(async move {
        let mut res = state
            .store_mutate(
                &caller,
                "accounts.create",
                json!({ "caller": caller, "body": parsed, "idempotencyKey": idempotency_key }),
            )
            .await?;
        if let Some(account) = res.get("account").cloned() {
            res["skeleton"] = copy_skeleton(&state, &caller, &account).await;
            if let Some(job) = res["operationId"].as_str() {
                let left_out = skeleton_error(&res["skeleton"]);
                account_provision::step_done(&state, job, "files", left_out.as_ref()).await;
            }
        }
        Ok::<_, ApiError>(res)
    })
    .await
    .map_err(|_| {
        ApiError::with_detail(
            ErrorCode::ServiceUnavailable,
            "the account creation stopped; check the account before you create it again",
            [("unknownOutcome".to_owned(), Value::Bool(true))].into(),
        )
    })?
}

/// What the copy of the skeleton left out, when it did.
fn skeleton_error(skeleton: &Value) -> Option<ApiError> {
    let failed: Vec<&str> = skeleton["failed"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let reason = match skeleton["error"].as_str() {
        Some(error) => error.to_owned(),
        None if failed.is_empty() => return None,
        None => format!("not copied: {}", failed.join(", ")),
    };
    Some(ApiError::new(
        ErrorCode::PreconditionFailed,
        format!("The account was created without all of its skeleton files: {reason}"),
    ))
}

/// cPanel copies the skeleton at creation only: each folder and file is written as the new
/// account through the confined file helper. A file that fails is reported; the account stays.
async fn copy_skeleton(state: &AppState, caller: &CallerContext, account: &Value) -> Value {
    let username = account["username"].as_str().unwrap_or_default();
    let owner = account["ownerId"].as_str();
    let ops = match crate::account_skeleton::copy_ops(&state.store, owner) {
        Ok(ops) => ops,
        Err(e) => {
            tracing::error!(username, error = %e.message, "the account skeleton could not be read");
            return json!({ "copied": 0, "failed": [], "error": "the skeleton could not be read" });
        }
    };
    let (mut copied, mut failed) = (0, Vec::new());
    for op in ops {
        let file = op["op"] == "put-bytes";
        let ok = state
            .forward_agent_json(
                Some(caller),
                Method::POST,
                &format!("/accounts/{username}/files"),
                Some(op.clone()),
            )
            .await
            .is_ok();
        match (file, ok) {
            (true, true) => copied += 1,
            (true, false) => failed.push(op["path"].clone()),
            _ => {}
        }
    }
    json!({ "copied": copied, "failed": failed })
}

async fn accounts_preflight(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let query = q.unwrap_or_default();
    let mut res = state
        .store_read(
            "accounts.preflight",
            json!({ "caller": caller, "query": query }),
        )
        .await?;
    crate::reseller_limits::preflight_real_use(&state, &caller, &query, &mut res).await;
    translate_texts(&mut res, &["reason"], reader_locale(&headers));
    Ok(json_response(res))
}

/// One batch of the health report: saved-state checks from the store, host checks from the
/// agent; an agent that does not answer leaves the host checks unavailable.
async fn accounts_health(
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
        "/api/accounts/health",
        "accounts.health",
    )
    .await?;
    let mut report = state
        .store_read(
            "accounts.health",
            json!({ "caller": caller, "query": q.unwrap_or_default() }),
        )
        .await?;
    let names = crate::account_health::batch_usernames(&report);
    let host = if names.is_empty() {
        Some(json!({ "accounts": [] }))
    } else {
        match state
            .forward_agent_json(
                Some(&caller),
                Method::POST,
                "/host/accounts/health",
                Some(json!({ "accounts": names })),
            )
            .await
        {
            Ok(host) => Some(host),
            Err(e) => {
                tracing::warn!(error = ?e, "account health host checks could not be read");
                None
            }
        }
    };
    crate::account_health::complete(&mut report, host.as_ref(), crate::session::now_iso_utc());
    Ok(json_response(report))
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
    // A queued ownership job is accepted, not done; a re-render alone has finished.
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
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

/// One request terminates at most this many accounts.
const ACCOUNT_BULK_LIMIT: usize = 25;
const BULK_REFUSALS: [&str; 9] = [
    "VALIDATION",
    "NOT_FOUND",
    "FORBIDDEN",
    "UNAUTHENTICATED",
    "CONFLICT",
    "LIMIT_EXCEEDED",
    "OVERSELL_BLOCKED",
    "SELF_LOCKOUT",
    "PRECONDITION_FAILED",
];

/// WHM bulk termination: each account runs the single-account termination in turn, under its own
/// access check. A failure that may have changed state stops the run; the accounts after it are
/// not attempted.
async fn accounts_bulk_terminate(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xwhm)?;
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let parsed = parse_json_object(&body)?;
    reject_unknown_keys(&parsed, &["accounts"], "bulk account termination")?;
    let ids = bulk_account_ids(&parsed)?;
    let mut results = Vec::with_capacity(ids.len());
    let mut stopped = false;
    for id in ids {
        if stopped {
            results.push(bulk_result(&id, "not-attempted", None));
            continue;
        }
        let outcome = async {
            let target = state
                .assert_can_access_account(&caller, &id, "account.delete", false)
                .await?;
            terminate_account(&state, &caller, &target).await
        }
        .await;
        results.push(bulk_outcome(&id, outcome, &mut stopped));
    }
    let mut reply = bulk_reply("terminate", stopped, results);
    translate_texts(&mut reply, &["message"], reader_locale(&headers));
    Ok(json_response(reply))
}

/// The accounts a bulk request names: 1 to 25 distinct `{ "id": <lowercase UUID> }` objects.
fn bulk_account_ids(parsed: &serde_json::Map<String, Value>) -> Result<Vec<String>, ApiError> {
    let invalid = |m: &str| ApiError::unchanged(ErrorCode::Validation, m.to_owned());
    let items = parsed
        .get("accounts")
        .and_then(Value::as_array)
        .filter(|a| (1..=ACCOUNT_BULK_LIMIT).contains(&a.len()))
        .ok_or_else(|| invalid("1..25 accounts are required"))?;
    let mut ids: Vec<String> = Vec::with_capacity(items.len());
    for item in items {
        let id = item
            .as_object()
            .filter(|o| o.len() == 1)
            .and_then(|o| o.get("id"))
            .and_then(Value::as_str)
            .filter(|id| is_canonical_uuid(id))
            .ok_or_else(|| invalid("each account needs exactly its lowercase UUID id"))?;
        if ids.iter().any(|t| t == id) {
            return Err(invalid("each account may be listed once"));
        }
        ids.push(id.to_owned());
    }
    Ok(ids)
}

/// One account's bulk result. A refusal changed nothing; anything else may have changed state,
/// needs review and stops the run.
fn bulk_outcome(id: &str, outcome: Result<Value, ApiError>, stopped: &mut bool) -> Value {
    match outcome {
        Ok(_) => bulk_result(id, "applied", None),
        Err(err) => {
            let flag = |k: &str| err.detail.get(k) == Some(&Value::Bool(true));
            let refused = err.detail.get("stateChanged") == Some(&Value::Bool(false))
                || (!flag("stateChanged")
                    && !flag("verificationRequired")
                    && !flag("unknownOutcome")
                    && BULK_REFUSALS.contains(&err.code.as_str()));
            *stopped |= !refused;
            bulk_result(
                id,
                if refused {
                    "refused"
                } else {
                    "review-required"
                },
                Some(&err),
            )
        }
    }
}

fn bulk_reply(action: &str, stopped: bool, results: Vec<Value>) -> Value {
    let count = |o: &str| results.iter().filter(|r| r["outcome"] == o).count();
    let summary = json!({
        "applied": count("applied"),
        "refused": count("refused"),
        "reviewRequired": count("review-required"),
        "notAttempted": count("not-attempted"),
    });
    json!({
        "action": action,
        "status": if stopped { "stopped" } else { "completed" },
        "results": results,
        "summary": summary,
    })
}

/// The single-account operation, its access action and its body for one bulk change.
fn bulk_change(
    action: &str,
    parsed: &Map<String, Value>,
) -> Result<(&'static str, &'static str, Value), ApiError> {
    let invalid = |m: &str| ApiError::unchanged(ErrorCode::Validation, m.to_owned());
    let (field, access, op) = match action {
        "suspend" => ("reason", "account.suspend", "accounts.suspend"),
        "unsuspend" => ("", "account.unsuspend", "accounts.unsuspend"),
        "plan" => ("planId", "account.update", "accounts.update"),
        "shell" => ("shell", "account.update", "accounts.update"),
        _ => ("ownerId", "account.update", "accounts.owner"),
    };
    let allowed: &[&str] = if field.is_empty() {
        &["operationId", "accounts"]
    } else {
        &["operationId", "accounts", field]
    };
    reject_unknown_keys(parsed, allowed, "bulk account change")?;
    let value = parsed.get(field);
    let body = match action {
        "suspend" => match value {
            None => json!({}),
            Some(Value::String(r))
                if !r.trim().is_empty()
                    && r.chars().count() <= 512
                    && !r.contains(['\r', '\n', '\0']) =>
            {
                json!({ "reason": r.trim() })
            }
            Some(_) => {
                return Err(invalid(
                    "the suspension reason must be one line of at most 512 characters",
                ));
            }
        },
        "unsuspend" => json!({}),
        "plan" => match value.and_then(Value::as_str) {
            Some(plan) if !plan.is_empty() => json!({ "planId": plan }),
            _ => return Err(invalid("planId is required")),
        },
        "shell" => match value.and_then(Value::as_str) {
            Some(shell @ ("none" | "jailed")) => json!({ "shell": shell }),
            _ => return Err(invalid("shell must be none or jailed")),
        },
        _ => match value {
            Some(Value::Null) => json!({ "ownerId": null }),
            Some(Value::String(owner)) if is_canonical_uuid(owner) => json!({ "ownerId": owner }),
            _ => return Err(invalid("ownerId must be a reseller id, or null for root")),
        },
    };
    Ok((access, op, body))
}

/// WHM bulk changes (suspend, unsuspend, plan, owner, shell): each account runs the
/// single-account change in turn under its own access check. A failure that may have changed
/// state stops the run.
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
    require_entry_point(&state, EntryPoint::Xwhm)?;
    if action == "owner" && !caller.is_root() {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "only root can reassign account ownership",
        ));
    }
    let parsed = parse_json_object(&body)?;
    let invalid = |m: &str| ApiError::unchanged(ErrorCode::Validation, m.to_owned());
    if !parsed
        .get("operationId")
        .and_then(Value::as_str)
        .is_some_and(is_canonical_uuid)
    {
        return Err(invalid("operationId must be a lowercase UUID"));
    }
    let (access, op, change) = bulk_change(&action, &parsed)?;
    let ids = bulk_account_ids(&parsed)?;
    let mut results = Vec::with_capacity(ids.len());
    let mut stopped = false;
    for id in ids {
        if stopped {
            results.push(bulk_result(&id, "not-attempted", None));
            continue;
        }
        let outcome = async {
            let target = state
                .assert_can_access_account(&caller, &id, access, false)
                .await?;
            state
                .store_mutate(
                    &caller,
                    op,
                    json!({ "caller": caller, "accountId": target.id, "body": change }),
                )
                .await
        }
        .await;
        results.push(bulk_outcome(&id, outcome, &mut stopped));
    }
    let mut reply = bulk_reply(&action, stopped, results);
    translate_texts(&mut reply, &["message"], reader_locale(&headers));
    Ok(json_response(reply))
}

fn bulk_result(account_id: &str, outcome: &str, err: Option<&ApiError>) -> Value {
    let reason = err
        .and_then(|e| e.detail.get("reason"))
        .and_then(Value::as_str)
        .filter(|r| {
            r.len() <= 64
                && r.starts_with(|c: char| c.is_ascii_lowercase())
                && r.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        });
    json!({
        "accountId": account_id,
        "outcome": outcome,
        "code": err.map(|e| e.code.clone()),
        "reason": reason,
        "message": err.map(|e| e.message.clone()),
    })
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
            json!({ "caller": caller, "id": id, "locale": reader_locale(&headers) }),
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
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "accounts.web_templates.delete",
            json!({ "caller": caller, "kind": kind, "body": parsed }),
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
    reject_unknown_keys(&parse_json_object(&body)?, &[], "account termination")?;
    Ok(json_response(
        terminate_account(&state, &caller, &target).await?,
    ))
}

/// What the host removes once the account is no longer saved. An unreadable record stops here: the
/// host would keep what its list leaves out, and the saved state that names it is removed with the
/// account.
pub(crate) fn left_on_host(state: &AppState, target: &Account) -> Result<Value, ApiError> {
    let dbs: Vec<String> = state
        .store
        .list_databases(Some(&target.id))?
        .into_iter()
        .map(|d| d.name)
        .collect();
    let db_users: Vec<String> = state
        .store
        .list_database_users(Some(&target.id))?
        .into_iter()
        .map(|u| u.name)
        .collect();
    let domains: Vec<String> = state
        .store
        .list_domains(Some(&target.id))?
        .into_iter()
        .map(|d| d.name)
        .collect();
    Ok(json!({
        "id": target.id,
        "username": target.username,
        "uid": target.uid,
        "home": target.home,
        "domains": domains,
        "databases": dbs,
        "dbUsers": db_users,
    }))
}

/// Deletes an account from the saved state by `op`. The second value is why the server did not
/// apply that: the account is gone all the same, and what it left on the host has to go too, or its
/// system user would stand in the way of the next account of that name.
async fn delete_saved_account(
    state: &AppState,
    caller: &CallerContext,
    op: &str,
    id: &str,
    made: Option<Value>,
) -> Result<(Value, Option<ApiError>), ApiError> {
    // Only the agent removes what the account leaves, so nothing is deleted while it is away.
    state
        .forward_agent_json(None, Method::GET, "/health", None)
        .await
        .map_err(|mut err| {
            err.detail
                .insert("stateChanged".to_owned(), Value::Bool(false));
            err
        })?;
    let mut params = json!({ "caller": caller, "accountId": id });
    if let Some(made) = made {
        params["takeBack"] = made;
    }
    match state.store_mutate(caller, op, params).await {
        Ok(res) => Ok((res, None)),
        Err(err) if state.store.get_account_by_id(id)?.is_none() => Ok((Value::Null, Some(err))),
        Err(err) => Err(err),
    }
}

/// Removes the account from the saved state, then its home, databases and users from the host.
pub(crate) async fn terminate_account(
    state: &AppState,
    caller: &CallerContext,
    target: &Account,
) -> Result<Value, ApiError> {
    remove_account(state, caller, target, None).await
}

/// Takes back an account a failed move left half made, with what the move made for it (`made`, as
/// its record holds it), so the same move can run again. Reseller access is no obstacle here: the
/// move gave it, or it was there before the account and stays.
pub(crate) async fn take_back_account(
    state: &AppState,
    caller: &CallerContext,
    target: &Account,
    made: Value,
) -> Result<Value, ApiError> {
    remove_account(state, caller, target, Some(made)).await
}

async fn remove_account(
    state: &AppState,
    caller: &CallerContext,
    target: &Account,
    made: Option<Value>,
) -> Result<Value, ApiError> {
    let left = left_on_host(state, target)?;
    let (res, not_applied) =
        delete_saved_account(state, caller, "accounts.delete", &target.id, made).await?;
    clean_up_host(state, &target.username, left).await?;
    not_applied.map_or(Ok(res), Err)
}

/// Removes from the host what [`left_on_host`] named of an account that is not saved any more.
pub(crate) async fn clean_up_host(
    state: &AppState,
    username: &str,
    left: Value,
) -> Result<(), ApiError> {
    let path = format!("/host/accounts/{username}/cleanup");
    let cleaned = state.forward_agent_json(None, Method::POST, &path, Some(left));
    cleaned
        .await
        .map(drop)
        .map_err(|err| host_cleanup_failed(username, err))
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
    reject_unknown_keys(&parsed, &["reason"], "account unsuspension")?;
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

/// Moving an account to another home root of the server is root's: it stops the account and fills a
/// filesystem that every owner shares.
async fn accounts_rearrange(
    State(state): State<AppState>,
    Path(account): Path<String>,
    method: Method,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        "/api/accounts/{id}/rearrange",
        "account.rearrange",
    )
    .await?;
    let target = state
        .assert_can_access_account(&caller, &account, "account.update", false)
        .await?;
    let path = format!("/host/accounts/{}/rearrange", target.username);
    let (body, action) = match method {
        Method::POST => (
            Value::Object(parse_json_object(&body)?),
            "account.rearrange.started",
        ),
        Method::DELETE => (json!({}), "account.rearrange.recovered"),
        _ => {
            let view = state
                .forward_agent_json(Some(&caller), Method::GET, &path, None)
                .await?;
            return Ok(json_response(view));
        }
    };
    let target = format!("account:{}", target.username);
    let res = host_change_of(&state, &caller, method, &path, body, action, &target).await?;
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
}

/// The caller of a change of an account's user name, who is root or the reseller that owns the
/// account, and the agent's address for it.
async fn rename_target(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
    account: &str,
) -> Result<(CallerContext, String, String), ApiError> {
    require_entry_point(state, EntryPoint::Xwhm)?;
    let caller = state.authenticate_request(headers, meta).await?;
    let target = state
        .assert_can_access_account(&caller, account, "account.rename", false)
        .await?;
    let path = format!("/host/accounts/{}/rename", target.username);
    Ok((caller, path, format!("account:{}", target.username)))
}

async fn accounts_rename_status(
    State(state): State<AppState>,
    Path(account): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, path, _) = rename_target(&state, &headers, meta.as_deref(), &account).await?;
    let view = state
        .forward_agent_json(Some(&caller), Method::GET, &path, None)
        .await?;
    Ok(json_response(view))
}

/// What a new user name would change; nothing is written.
async fn accounts_rename_plan(
    State(state): State<AppState>,
    Path(account): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, path, _) = rename_target(&state, &headers, meta.as_deref(), &account).await?;
    let asked = Value::Object(parse_json_object(&body)?);
    let plan = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("{path}/plan"),
            Some(asked),
        )
        .await?;
    Ok(json_response(plan))
}

async fn accounts_rename(
    State(state): State<AppState>,
    Path(account): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, path, target) = rename_target(&state, &headers, meta.as_deref(), &account).await?;
    let asked = Value::Object(parse_json_object(&body)?);
    let action = "account.rename.started";
    let res = host_change_of(&state, &caller, Method::POST, &path, asked, action, &target).await?;
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
}

/// Gives the account its earlier user name back, or ends a way back that did not end.
async fn accounts_rename_undo(
    State(state): State<AppState>,
    Path(account): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, path, target) = rename_target(&state, &headers, meta.as_deref(), &account).await?;
    let (action, body) = ("account.rename.undone", json!({}));
    let res = host_change_of(
        &state,
        &caller,
        Method::DELETE,
        &path,
        body,
        action,
        &target,
    )
    .await?;
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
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
    let db = state.require_db()?;
    let res = tokio::task::spawn_blocking(move || {
        use xpanel_db::repos::principals::{PrincipalKind, get_principal};
        for reseller in res["resellers"].as_array_mut().into_iter().flatten() {
            let id = reseller["id"].as_str().unwrap_or_default();
            // How the reseller signs in: the login of its hosting account, its own, or none.
            reseller["signIn"] = json!(match get_principal(&db, id)?.map(|p| p.kind) {
                Some(PrincipalKind::User) => "account",
                Some(_) => "own",
                None => "none",
            });
        }
        Ok::<_, xpanel_core::XpanelError>(res)
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "principal lookup failed"))?
    .map_err(ApiError::from_xpanel)?;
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
    if let Some(k) = parsed
        .keys()
        .find(|k| !["subject", "body"].contains(&k.as_str()))
    {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            format!("unknown field {k}"),
        ));
    }
    let subject = parsed
        .get("subject")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if subject.is_empty() || subject.chars().count() > 200 || subject.contains(['\r', '\n', '\0']) {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "subject must be one line of 1-200 characters",
        ));
    }
    let text = parsed
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if text.trim().is_empty() || text.chars().count() > 20_000 || text.contains('\0') {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "body must be 1-20000 characters",
        ));
    }
    let listed = state.store_read("resellers.list", json!({})).await?;
    let mut recipients = Vec::new();
    let mut without_contact = Vec::new();
    for r in listed["resellers"].as_array().into_iter().flatten() {
        let username = r["username"].as_str().unwrap_or_default();
        match r["contactEmail"].as_str().filter(|e| !e.is_empty()) {
            Some(to) => recipients.push(json!({ "username": username, "to": to })),
            None => without_contact.push(username.to_owned()),
        }
    }
    if recipients.is_empty() {
        let mut err = ApiError::unchanged(
            ErrorCode::PreconditionFailed,
            "no reseller has a contact email address",
        );
        err.detail
            .insert("reason".to_owned(), json!("reseller_contact_unavailable"));
        err.detail
            .insert("withoutContact".to_owned(), json!(without_contact));
        return Err(err);
    }
    // One message per reseller, so no reseller learns another one's address.
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/resellers/email",
            Some(json!({ "subject": subject, "text": text, "recipients": recipients })),
        )
        .await?;
    let sent = res["sent"].clone();
    let failed = res["failed"].clone();
    let _ = state
        .emit_audit(
            xpanel_db::NewAuditEntry {
                actor: caller.username().to_owned(),
                action: "reseller.email.sent".to_owned(),
                target: "resellers:all".to_owned(),
                detail: [
                    ("subject".to_owned(), json!(subject)),
                    ("sent".to_owned(), sent.clone()),
                    (
                        "failed".to_owned(),
                        json!(
                            failed
                                .as_array()
                                .into_iter()
                                .flatten()
                                .map(|f| f["username"].clone())
                                .collect::<Vec<_>>()
                        ),
                    ),
                    ("withoutContact".to_owned(), json!(without_contact)),
                ]
                .into(),
                outcome: xpanel_core::AuditOutcome::Ok,
                principal_id: Some(caller.principal_id().to_owned()),
                ip: caller.ip.clone(),
            },
            None,
        )
        .await;
    if sent.as_array().is_none_or(Vec::is_empty) {
        let mut err = none_sent(failed);
        err.detail
            .insert("withoutContact".to_owned(), json!(without_contact));
        return Err(err);
    }
    Ok(json_response(
        json!({ "sent": sent, "failed": failed, "withoutContact": without_contact }),
    ))
}

/// The answer to a message no recipient got.
fn none_sent(failed: Value) -> ApiError {
    let mut err = ApiError::unchanged(
        ErrorCode::ServiceUnavailable,
        "no message could be sent; check the mail service under Services, then send it again",
    );
    err.detail.insert("sent".to_owned(), json!([]));
    err.detail.insert("failed".to_owned(), failed);
    err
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
    if !query_map.is_empty() {
        let plan_id = query_map.get("planId").filter(|id| is_canonical_uuid(id));
        let owner = query_map.get("ownerId");
        let (Some("allocation"), Some(plan_id), true) = (
            query_map.get("view").map(String::as_str),
            plan_id,
            owner.is_none_or(|o| is_canonical_uuid(o)),
        ) else {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "allocation preview requires a canonical planId and optional ownerId UUID",
            ));
        };
        // A reseller always previews its own allocation.
        let owner = if caller.is_reseller() {
            Some(caller.principal_id().to_owned())
        } else {
            owner.cloned()
        };
        let res = state
            .store_read(
                "ips.allocation",
                json!({ "planId": plan_id, "ownerId": owner }),
            )
            .await?;
        return Ok(json_response(res));
    }
    let res = state
        .store_read(
            "ips.list",
            json!({ "resellerId": caller.is_reseller().then(|| caller.principal_id()) }),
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
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/ips/usage",
        "ips.read",
    )
    .await?;
    // Without the host's reading every address stays unverified, never assumed bound.
    let interfaces = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/addresses", None)
        .await
        .map_or(Value::Null, |host| host["interfaces"].clone());
    let res = state
        .store_read("ips.usage", json!({ "interfaces": interfaces }))
        .await?;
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
        .store_mutate(&caller, "ips.change_many", json!({ "body": parsed }))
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
        .store_mutate(&caller, "ips.migrate", json!({ "body": parsed }))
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
    let res =
        crate::server_network::mutate(&state, &caller, "ips.rebuild", json!({}), None).await?;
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
    let res = crate::domain_ops::bulk_actions(&state, &caller, Value::Object(parsed)).await?;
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
    let reply = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/host/dns/dnssec/{zone}"),
            Some(json!({ "op": "read" })),
        )
        .await?;
    let res = state
        .store_read("dns.dnssec.get", json!({ "zone": zone, "reply": reply }))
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
    let request = state
        .store_read(
            "dns.dnssec.request",
            json!({ "zone": zone, "body": parsed }),
        )
        .await?;
    // The agent runs pdnsutil and reads the key store back; the rollover record follows it.
    let reply = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/host/dns/dnssec/{zone}"),
            Some(request.clone()),
        )
        .await?;
    let res = state
        .store_mutate(
            &caller,
            "dns.dnssec.post",
            json!({ "zone": zone, "request": request, "reply": reply }),
        )
        .await
        .map_err(|mut e| {
            e.message = format!(
                "The DNSSEC change was applied but its record could not be saved: {}",
                e.message
            );
            e.detail.insert("stateChanged".into(), Value::Bool(true));
            e.detail
                .insert("verificationRequired".into(), Value::Bool(true));
            e
        })?;
    Ok(json_response(res))
}

async fn dns_provider_records_get(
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
        "dns.provider_records.read",
        &["dns-zone-manager"],
        None,
        false,
    )
    .await?;
    let path = format!("/host/dns/provider-records/{zone}");
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, &path, None)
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
        .store_read(
            "dns.zone_file.preview",
            json!({ "zone": zone, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

/// What the records of Google Workspace or Microsoft 365 would change in a zone.
async fn dns_mail_provider_preview(
    State(state): State<AppState>,
    Path(zone_name): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (_, _, params) = mail_provider_request(&state, &zone_name, &headers, meta, &body).await?;
    let view = state
        .store_read("dns.mail_provider.preview", params)
        .await?;
    Ok(json_response(view))
}

async fn dns_mail_provider_apply(
    State(state): State<AppState>,
    Path(zone_name): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account, params) =
        mail_provider_request(&state, &zone_name, &headers, meta, &body).await?;
    // The mail of a domain hosted here is routed elsewhere with it, which is a request and a tool
    // of its own.
    let plan = state
        .store_read("dns.mail_provider.preview", params.clone())
        .await?;
    let before = &plan["routing"]["before"];
    if !before.is_null() && before != "remote" {
        state
            .assert_may_also(&caller, "/api/account/mailx/routing", "PUT")
            .await?;
        if let Some(account) = account.filter(|_| caller.is_user()) {
            let tools = crate::routes::xpanel::ROUTING_TOOLS;
            state
                .assert_account_features(&caller, &account, tools)
                .await?;
        }
    }
    let op = "dns.mail_provider.apply";
    let saved = state.store_mutate(&caller, op, params).await?;
    Ok(json_response(saved))
}

/// The caller and the parameters of a mail provider request, once the zone is theirs to edit.
async fn mail_provider_request(
    state: &AppState,
    zone_name: &str,
    headers: &HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: &Bytes,
) -> Result<(CallerContext, Option<Account>, Value), ApiError> {
    require_any_entry_point(state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let zone = normalize_domain_name(zone_name)?;
    let caller = state.authenticate_request(headers, meta.as_deref()).await?;
    let tools = &["zone-editor"];
    let action = "dns.zone.save";
    let account =
        authorize_dns_zone_access(state, &caller, &zone, action, tools, None, false).await?;
    let parsed = parse_json_object(body)?;
    let params = json!({ "caller": caller, "zone": zone, "body": parsed });
    Ok((caller, account, params))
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
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let parsed = parse_json_object(&body)?;
    let requested: Vec<String> = match parsed.get("domains") {
        Some(Value::Array(list)) if !list.is_empty() => list
            .iter()
            .map(|d| {
                d.as_str()
                    .ok_or(())
                    .and_then(|d| normalize_domain_name(d).map_err(|_| ()))
            })
            .collect::<std::result::Result<_, _>>()
            .map_err(|_| {
                ApiError::unchanged(ErrorCode::Validation, "domains must be domain names")
            })?,
        // no list repairs every hosted domain, which only root may ask for
        _ => {
            if !caller.is_root() {
                return Err(ApiError::unchanged(
                    ErrorCode::Validation,
                    "choose the domains to repair",
                ));
            }
            let listed = state.store_read("domains.list", json!({})).await?;
            listed["domains"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|z| z["name"].as_str().map(str::to_owned))
                .collect()
        }
    };
    if requested.len() > 500 {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "at most 500 domains can be repaired at once",
        ));
    }
    let mut material = Map::new();
    for domain in &requested {
        authorize_dns_zone_access(
            &state,
            &caller,
            domain,
            "dns.email_auth.batch",
            &["zone-editor"],
            None,
            false,
        )
        .await?;
        // the agent reads the signing key on disk; no key material comes from the request
        let key = state
            .forward_agent_json(
                Some(&caller),
                Method::GET,
                &format!("/host/dkim-public?domain={domain}"),
                None,
            )
            .await
            .map_err(|_| {
                ApiError::unchanged(
                    ErrorCode::PreconditionFailed,
                    "verified DKIM signing material is unavailable",
                )
            })?;
        material.insert(domain.clone(), key);
    }
    let res = state
        .store_mutate(
            &caller,
            "dns.email_auth.batch",
            json!({ "body": { "domains": requested, "ipv4": parsed.get("ipv4"), "material": material } }),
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

async fn firewall_read(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
    path: &str,
    op: &str,
) -> Result<Response, ApiError> {
    let caller =
        require_root_admin(state, headers, meta, &Method::GET, path, "firewall.read").await?;
    let ip = state.extract_client_ip_with_meta(headers, meta.and_then(|m| m.remote_addr));
    Ok(json_response(
        crate::firewall_workspace::read(state, &caller, ip, op).await?,
    ))
}

#[allow(clippy::too_many_arguments)]
async fn firewall_change(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
    method: Method,
    path: &str,
    op: &str,
    params: Value,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(state, headers, meta, &method, path, "firewall.write").await?;
    let ip = state.extract_client_ip_with_meta(headers, meta.and_then(|m| m.remote_addr));
    let (status, body) = crate::firewall_workspace::mutate(state, &caller, ip, op, params).await?;
    Ok(json_status(body, status))
}

fn optional_json_object(body: &Bytes) -> Result<Value, ApiError> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(json!({}));
    }
    Ok(Value::Object(parse_json_object(body)?))
}

async fn flood_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    firewall_read(
        &state,
        &headers,
        meta.as_deref(),
        "/api/server/sec/flood",
        "flood",
    )
    .await
}

async fn flood_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    firewall_change(
        &state,
        &headers,
        meta.as_deref(),
        Method::PUT,
        "/api/server/sec/flood",
        "flood.update",
        json!({ "body": parse_json_object(&body)? }),
    )
    .await
}

async fn flood_reset(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    firewall_change(
        &state,
        &headers,
        meta.as_deref(),
        Method::POST,
        "/api/server/sec/flood/reset",
        "flood.reset",
        json!({ "body": parse_json_object(&body)? }),
    )
    .await
}

async fn firewall_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    firewall_read(&state, &headers, meta.as_deref(), "/api/firewall", "view").await
}

async fn firewall_export(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    firewall_read(
        &state,
        &headers,
        meta.as_deref(),
        "/api/firewall/export",
        "export",
    )
    .await
}

async fn firewall_staged_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    firewall_read(
        &state,
        &headers,
        meta.as_deref(),
        "/api/firewall/staged",
        "staged",
    )
    .await
}

async fn firewall_policy_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let body = optional_json_object(&body)?;
    firewall_change(
        &state,
        &headers,
        meta.as_deref(),
        Method::PUT,
        "/api/firewall/policy",
        "policy",
        json!({ "body": body }),
    )
    .await
}

async fn firewall_rules_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let body = optional_json_object(&body)?;
    firewall_change(
        &state,
        &headers,
        meta.as_deref(),
        Method::POST,
        "/api/firewall/rules",
        "rules.create",
        json!({ "body": body }),
    )
    .await
}

async fn firewall_rules_update(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let body = optional_json_object(&body)?;
    let path = format!("/api/firewall/rules/{id}");
    firewall_change(
        &state,
        &headers,
        meta.as_deref(),
        Method::PATCH,
        &path,
        "rules.update",
        json!({ "id": id, "body": body }),
    )
    .await
}

async fn firewall_rules_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let body = optional_json_object(&body)?;
    let path = format!("/api/firewall/rules/{id}");
    firewall_change(
        &state,
        &headers,
        meta.as_deref(),
        Method::DELETE,
        &path,
        "rules.delete",
        json!({ "id": id, "body": body }),
    )
    .await
}

async fn firewall_rules_move(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let body = optional_json_object(&body)?;
    let path = format!("/api/firewall/rules/{id}/move");
    firewall_change(
        &state,
        &headers,
        meta.as_deref(),
        Method::POST,
        &path,
        "rules.move",
        json!({ "id": id, "body": body }),
    )
    .await
}

async fn firewall_rules_order(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let body = optional_json_object(&body)?;
    firewall_change(
        &state,
        &headers,
        meta.as_deref(),
        Method::PUT,
        "/api/firewall/order",
        "rules.order",
        json!({ "body": body }),
    )
    .await
}

async fn firewall_doors_update(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let path = format!("/api/firewall/doors/{id}");
    let params = json!({ "id": id, "body": parse_json_object(&body)? });
    let meta = meta.as_deref();
    firewall_change(
        &state,
        &headers,
        meta,
        Method::PUT,
        &path,
        "doors.update",
        params,
    )
    .await
}

async fn firewall_countries_update(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let params = json!({ "body": parse_json_object(&body)? });
    let (path, meta) = ("/api/firewall/countries", meta.as_deref());
    firewall_change(
        &state,
        &headers,
        meta,
        Method::PUT,
        path,
        "countries.update",
        params,
    )
    .await
}

async fn firewall_countries_clear(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let params = json!({ "body": optional_json_object(&body)? });
    let (path, meta) = ("/api/firewall/countries", meta.as_deref());
    firewall_change(
        &state,
        &headers,
        meta,
        Method::DELETE,
        path,
        "countries.clear",
        params,
    )
    .await
}

async fn firewall_trusted_update(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let params = json!({ "body": parse_json_object(&body)? });
    let (path, meta) = ("/api/firewall/trusted", meta.as_deref());
    firewall_change(&state, &headers, meta, Method::PUT, path, "trusted", params).await
}

async fn firewall_attack_start(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let params = json!({ "body": optional_json_object(&body)? });
    let (path, meta) = ("/api/firewall/attack", meta.as_deref());
    firewall_change(
        &state,
        &headers,
        meta,
        Method::POST,
        path,
        "attack.start",
        params,
    )
    .await
}

async fn firewall_attack_stop(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let params = json!({ "body": optional_json_object(&body)? });
    let (path, meta) = ("/api/firewall/attack", meta.as_deref());
    firewall_change(
        &state,
        &headers,
        meta,
        Method::DELETE,
        path,
        "attack.stop",
        params,
    )
    .await
}

/// What the saved rules do to a new connection from an address, to a port or the administration's.
async fn firewall_test(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let path = "/api/firewall/test";
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        path,
        "firewall.read",
    )
    .await?;
    let asked = parse_json_object(&body)?;
    if let Some(extra) = asked
        .keys()
        .find(|k| !matches!(k.as_str(), "address" | "port" | "udp"))
    {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            format!("{extra} is not a known field"),
        ));
    }
    let asked = Some(Value::Object(asked));
    let answer = state
        .forward_agent_json(Some(&caller), Method::POST, "/host/firewall/test", asked)
        .await?;
    Ok(json_response(answer))
}

async fn firewall_history(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(query): RawQuery,
) -> Result<Response, ApiError> {
    let path = "/api/firewall/history";
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        path,
        "firewall.read",
    )
    .await?;
    let ask = format!("/host/protection/history?{}", query.unwrap_or_default());
    let answer = state
        .forward_agent_json(Some(&caller), Method::GET, &ask, None)
        .await?;
    Ok(json_response(answer))
}

async fn firewall_confirm(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let body = optional_json_object(&body)?;
    firewall_change(
        &state,
        &headers,
        meta.as_deref(),
        Method::POST,
        "/api/firewall/confirm",
        "confirm",
        json!({ "body": body }),
    )
    .await
}

async fn firewall_import(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let body = optional_json_object(&body)?;
    firewall_change(
        &state,
        &headers,
        meta.as_deref(),
        Method::POST,
        "/api/firewall/import",
        "import",
        json!({ "body": body }),
    )
    .await
}

async fn firewall_staged_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let body = optional_json_object(&body)?;
    firewall_change(
        &state,
        &headers,
        meta.as_deref(),
        Method::PUT,
        "/api/firewall/staged",
        "staged.put",
        json!({ "body": body }),
    )
    .await
}

async fn firewall_staged_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    firewall_change(
        &state,
        &headers,
        meta.as_deref(),
        Method::DELETE,
        "/api/firewall/staged",
        "staged.delete",
        json!({}),
    )
    .await
}

async fn firewall_staged_apply(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let body = optional_json_object(&body)?;
    firewall_change(
        &state,
        &headers,
        meta.as_deref(),
        Method::POST,
        "/api/firewall/staged/apply",
        "staged.apply",
        json!({ "body": body }),
    )
    .await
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

async fn firewall_bans_block(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let params = json!({ "body": parse_json_object(&body)? });
    let (path, meta) = ("/api/firewall/bans", meta.as_deref());
    firewall_change(&state, &headers, meta, Method::POST, path, "block", params).await
}

async fn firewall_bans_unban(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let params = json!({ "body": parse_json_object(&body)? });
    let (path, meta) = ("/api/firewall/bans/unban", meta.as_deref());
    firewall_change(
        &state,
        &headers,
        meta,
        Method::POST,
        path,
        "unblock",
        params,
    )
    .await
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
    let body = optional_json_object(&body)?;
    let path = format!("/api/firewall/prefix-lists/{name}");
    firewall_change(
        &state,
        &headers,
        meta.as_deref(),
        Method::PUT,
        &path,
        "prefix_lists.put",
        json!({ "name": name, "body": body }),
    )
    .await
}

async fn firewall_prefix_list_delete(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    validate_prefix_list_name(&name)?;
    let body = optional_json_object(&body)?;
    let path = format!("/api/firewall/prefix-lists/{name}");
    firewall_change(
        &state,
        &headers,
        meta.as_deref(),
        Method::DELETE,
        &path,
        "prefix_lists.delete",
        json!({ "name": name, "body": body }),
    )
    .await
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
    let res = host_change(
        &state,
        &caller,
        Method::POST,
        "/host/security/ssh/keys",
        Value::Object(parsed),
        "security.ssh_keys.added",
    )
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
    let res = host_change(
        &state,
        &caller,
        Method::DELETE,
        "/host/security/ssh/keys",
        Value::Object(parsed),
        "security.ssh_keys.removed",
    )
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

/// Installs a certificate on a domain of an account the caller administers: root for every
/// account, a reseller for its own.
async fn certificate_workspace_install(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let mut parsed = parse_json_object(&body)?;
    let username = match parsed.remove("username") {
        Some(Value::String(u)) => u,
        _ => {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "username is required",
            ));
        }
    };
    let account = state
        .assert_can_access_account(&caller, &username, "ssl.install", false)
        .await?;
    let res = state
        .install_domain_certificate(&caller, &account, parsed)
        .await?;
    Ok(json_response(res))
}

async fn certificate_workspace_sub_delete(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    if !is_canonical_uuid(&rest) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "certificate not found",
        ));
    }
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "certificate_workspace.delete",
            json!({ "id": rest, "body": parsed }),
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
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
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
    let prepared = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/host/ssl/certificates/{id}/install"),
            Some(Value::Object(parsed)),
        )
        .await?;
    let res = state
        .store_mutate(
            &caller,
            "server.ssl.service_certificate",
            json!({ "certificate": prepared["certificate"], "mailUses": prepared["mailUses"] }),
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
        &Method::DELETE,
        &format!("/api/server/ssl/{kind}/{id}"),
        "server.ssl.delete",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::DELETE,
            &format!("/host/ssl/{kind}/{id}"),
            Some(Value::Object(parsed)),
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
    let passkey = parsed.get("passkey").filter(|v| !v.is_null());
    if let Some(answer) = passkey {
        crate::passkeys::confirm_own_passkey(
            &state,
            &headers,
            &caller,
            answer,
            "bad_terminal_passkey",
        )
        .await?;
    }
    let res = state
        .db_op(
            Some(&caller),
            "terminal.server_ticket",
            json!({ "caller": caller, "body": parsed, "confirmed": passkey.is_some() }),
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
    let mut res = state
        .store_read("server.ssh.get", json!({ "caller": caller }))
        .await?;
    // The host facts come from the agent; when it cannot read them the page shows none.
    if let Ok(host) = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            "/host/security/ssh/counters",
            None,
        )
        .await
    {
        res["host"] = host;
    }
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
    // The trusted transport peer, never a browser-supplied header.
    let client_ip =
        state.extract_client_ip_with_meta(&headers, meta.as_deref().and_then(|m| m.remote_addr));
    let res = crate::server_ssh::put(&state, &caller, client_ip, &Value::Object(parsed)).await?;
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
    let res = crate::server_ssh::login_alarm(&state, &caller, &Value::Object(parsed)).await?;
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
    let res = crate::server_ssh::service(&state, &caller, &Value::Object(parsed)).await?;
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
    let (window, rest) = crate::mail_reports::split_query(
        q.as_deref().unwrap_or(""),
        &[
            "since",
            "until",
            "sender",
            "recipient",
            "domain",
            "status",
            "dsn",
            "show_deliveries",
        ],
        time::OffsetDateTime::now_utc(),
    )?;
    let mut show = true;
    let path = {
        let mut query = url::form_urlencoded::Serializer::new(window);
        for (k, v) in &rest {
            match (k.as_str(), v.as_str()) {
                ("show_deliveries", "0") => show = false,
                ("show_deliveries", "1") => {}
                ("show_deliveries", _) => {
                    return Err(ApiError::unchanged(
                        ErrorCode::Validation,
                        "show_deliveries must be 0 or 1",
                    ));
                }
                _ => {
                    query.append_pair(k, v);
                }
            }
        }
        format!("/host/mail/log?{}", query.finish())
    };
    // A reseller reads through the API's own identity; only its domains' messages come back.
    let owned: Option<Vec<String>> = if caller.is_root() {
        None
    } else {
        let scope = state
            .store_read("server.mail_log.domains", json!({ "caller": caller }))
            .await?;
        Some(serde_json::from_value(scope["domains"].clone()).unwrap_or_default())
    };
    // The agent reads the server log for root only: a reseller's read, already narrowed to its
    // own domains, is made under the root principal.
    let reader = if caller.is_root() {
        caller.clone()
    } else {
        let db = state.require_db()?;
        let root = tokio::task::spawn_blocking(move || {
            xpanel_db::repos::principals::find_principal_by_username(&db, "root")
        })
        .await
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "principal read failed"))?
        .map_err(ApiError::from_xpanel)?
        .filter(|p| !p.disabled && p.kind == xpanel_db::repos::principals::PrincipalKind::Root)
        .ok_or_else(|| {
            ApiError::unchanged(
                ErrorCode::ServiceUnavailable,
                "the root principal is unavailable",
            )
        })?;
        CallerContext {
            principal: Principal::Root {
                id: root.id,
                username: root.username,
            },
            ..caller.clone()
        }
    };
    let view = state
        .forward_agent_json(Some(&reader), Method::GET, &path, None)
        .await?;
    Ok(json_response(crate::mail_reports::delivery(
        view,
        show,
        owned.as_deref(),
    )?))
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
    let (window, _) = crate::mail_reports::split_query(
        q.as_deref().unwrap_or(""),
        &["since", "until"],
        time::OffsetDateTime::now_utc(),
    )?;
    let view = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/mail/log?{window}"),
            None,
        )
        .await?;
    Ok(json_response(crate::mail_reports::monitor(view)?))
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
    let targets = state
        .store_read(
            "server.mail_quality.check",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/mail-quality/check",
            Some(targets),
        )
        .await?;
    Ok(json_response(res))
}

/// The MTA-STS policies of other domains that mail from here follows.
async fn server_mail_tls_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/mail-tls-policies",
        "mail.tls.read",
    )
    .await?;
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/mail/mta-sts", None)
        .await?;
    Ok(json_response(res))
}

async fn server_mail_tls_check(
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
        "/api/server/mail-tls-policies/check",
        "mail.tls.check",
    )
    .await?;
    let body = Value::Object(parse_json_object(&body)?);
    let path = "/host/mail/mta-sts/check";
    let res = state
        .forward_agent_json(Some(&caller), Method::POST, path, Some(body))
        .await?;
    Ok(json_response(res))
}

async fn server_mail_maintenance_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(query): RawQuery,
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
    let path = match query.filter(|q| !q.is_empty()) {
        Some(q) => format!("/host/mail/maintenance?{q}"),
        None => "/host/mail/maintenance".to_owned(),
    };
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, &path, None)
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
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/mail/maintenance/jobs",
            Some(Value::Object(parsed.clone())),
        )
        .await?;
    let _ = state
        .emit_audit(
            xpanel_db::NewAuditEntry {
                actor: caller.username().to_owned(),
                action: "mail.maintenance.job".to_owned(),
                target: format!("job:{}", res["job"]["id"].as_str().unwrap_or_default()),
                detail: [
                    (
                        "operation".to_owned(),
                        parsed.get("operation").cloned().unwrap_or(Value::Null),
                    ),
                    (
                        "mailboxes".to_owned(),
                        parsed.get("mailboxes").cloned().unwrap_or(Value::Null),
                    ),
                ]
                .into(),
                outcome: xpanel_core::AuditOutcome::Ok,
                principal_id: Some(caller.principal_id().to_owned()),
                ip: caller.ip.clone(),
            },
            None,
        )
        .await;
    agent_reply(&state, &caller, &headers, res, StatusCode::CREATED).await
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
    Ok(json_status(res, StatusCode::ACCEPTED))
}

/// The agent's report over the window; `view` is accepted on the sent summary only.
async fn mail_log_report(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
    path: &str,
    q: Option<&str>,
) -> Result<(Value, bool), ApiError> {
    let caller = require_root_admin(
        state,
        headers,
        meta,
        &Method::GET,
        path,
        "mail.reports.read",
    )
    .await?;
    let allowed: &[&str] = if path.ends_with("/sent-summary") {
        &["since", "until", "view"]
    } else {
        &["since", "until"]
    };
    let (window, rest) = crate::mail_reports::split_query(
        q.unwrap_or(""),
        allowed,
        time::OffsetDateTime::now_utc(),
    )?;
    let current = rest.iter().any(|(k, v)| k == "view" && v == "current");
    let report = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/mail/log/report?{window}"),
            None,
        )
        .await?;
    Ok((report, current))
}

async fn server_mail_reports_relayers(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let (report, _) = mail_log_report(
        &state,
        &headers,
        meta.as_deref(),
        "/api/server/mail-reports/relayers",
        q.as_deref(),
    )
    .await?;
    Ok(json_response(crate::mail_reports::relayers(report)?))
}

async fn server_mail_reports_sent_summary(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let (report, current) = mail_log_report(
        &state,
        &headers,
        meta.as_deref(),
        "/api/server/mail-reports/sent-summary",
        q.as_deref(),
    )
    .await?;
    let limits = state
        .store_read("server.mail_reports.send_limits.get", json!({}))
        .await?;
    Ok(json_response(crate::mail_reports::sent_summary(
        report, limits, current,
    )?))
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
    RawQuery(q): RawQuery,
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
    if !["server", "routing", "outbound"].contains(&page.as_str()) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "unknown mail server page",
        ));
    }
    if q.is_some() {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "mail server pages do not accept selectors",
        ));
    }
    // Without the agent nothing is observed or rendered, so no setting row is claimed.
    let mut view = match state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/mail/server/{page}"),
            None,
        )
        .await
    {
        Ok(v) if v["page"] == page.as_str() => v,
        _ => json!({
            "page": page, "host": "not-connected", "observedAt": null,
            "sources": { "postfix": "unavailable", "master": "unavailable", "dovecot": "unavailable", "desired": "unavailable" },
            "settings": [], "services": [],
        }),
    };
    let (domains, truncated) = if page == "routing" {
        let saved = state
            .store_read("server.mail_server.routing", json!({}))
            .await?;
        (saved["domains"].clone(), saved["truncated"].clone())
    } else {
        (json!([]), json!(false))
    };
    view["domains"] = domains;
    view["truncated"] = truncated;
    view["editable"] = json!(true);
    Ok(json_response(view))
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
    state
        .store_mutate(&caller, "server.mailx.apply", json!({ "body": parsed }))
        .await?;
    Ok(json_response(
        json!({ "application": crate::mail_policy::applied(None) }),
    ))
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
    Ok(json_response(mailx_observed(&state, &caller, res).await))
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
    let mut res = state
        .store_mutate(
            &caller,
            "server.mailx.put",
            json!({ "section": section, "body": parsed }),
        )
        .await?;
    // the generation applied (a rolled-back apply came back as an error above)
    if res["stateChanged"] == true {
        res["application"] = crate::mail_policy::applied(Some(&section));
    }
    Ok(json_response(mailx_observed(&state, &caller, res).await))
}

/// A mail policy section view with the agent's observation of the host.
async fn mailx_observed(state: &AppState, caller: &CallerContext, view: Value) -> Value {
    let observed = state
        .forward_agent_json(Some(caller), Method::GET, "/host/mailx/state", None)
        .await;
    crate::mail_policy::with_host(view, observed.map_err(|_| ()))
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

async fn server_mailx_backups_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/mailx-config/backups",
        "mailx.config.read",
    )
    .await?;
    let res = state
        .store_read("server.mailx.backups.list", json!({}))
        .await?;
    Ok(json_response(res))
}

async fn server_mailx_backup_get(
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
        &format!("/api/server/mailx-config/backups/{id}"),
        "mailx.config.read",
    )
    .await?;
    let res = state
        .store_read("server.mailx.backups.get", json!({ "id": id }))
        .await?;
    Ok(json_response(res))
}

async fn server_mailx_backup_create(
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
        "/api/server/mailx-config/backups",
        "mailx.config.write",
    )
    .await?;
    let _ = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.mailx.backups.create", json!({}))
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

/// Restore and reset save the replaced policy, then the generation applies it (a rolled-back
/// apply comes back as an error).
async fn server_mailx_replace(
    state: AppState,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
    action: &str,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/mailx-config/{action}"),
        "mailx.config.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let mut res = state
        .store_mutate(
            &caller,
            &format!("server.mailx.{action}"),
            json!({ "body": parsed }),
        )
        .await?;
    res["application"] = crate::mail_policy::applied(None);
    Ok(json_response(res))
}

async fn server_mailx_restore(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    server_mailx_replace(state, headers, meta, body, "restore").await
}

async fn server_mailx_reset(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    server_mailx_replace(state, headers, meta, body, "reset").await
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
    let parsed = Value::Object(parse_json_object(&body)?);
    let password = crate::mail_routing::list_password_of(&parsed).map_err(ApiError::from_xpanel)?;
    let hash = crate::auth::hash_password_argon2id(password).await?;
    let res = state
        .store_mutate(
            &caller,
            "server.mailing_lists.password",
            json!({ "id": id, "passwordHash": hash }),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_mail_marketing_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/mail/marketing",
        "mail.marketing.read",
    )
    .await?;
    ensure_no_query(q.as_deref(), "this route takes no selectors")?;
    let res = state
        .store_read("server.mail_marketing.get", json!({}))
        .await?;
    Ok(json_response(res))
}

/// Campaign workspace changes. The test message and the invalid-domain scan need the host: the
/// test goes through the local MTA, the scan asks DNS for each subscriber domain.
async fn server_mail_marketing_post(
    State(state): State<AppState>,
    Path((group, verb)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let op = format!("{group}/{verb}");
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/mail/marketing/{op}"),
        "mail.marketing.write",
    )
    .await?;
    let parsed = Value::Object(parse_json_object(&body)?);
    if !parsed["expectedRevision"].is_string() {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "the exact observed revision is required",
        ));
    }
    match op.as_str() {
        "templates/preview" => {
            let res = state
                .store_read(
                    "server.mail_marketing.message",
                    json!({ "op": op, "body": parsed }),
                )
                .await?;
            Ok(json_response(res))
        }
        "campaigns/test" => {
            let m = state
                .store_read(
                    "server.mail_marketing.message",
                    json!({ "op": op, "body": parsed }),
                )
                .await?;
            let res = state
                .forward_agent_json(
                    Some(&caller),
                    Method::POST,
                    "/host/announcements/email",
                    Some(json!({
                        "fromName": m["fromName"],
                        "fromAddress": m["fromAddress"],
                        "subject": m["subject"],
                        "body": m["text"],
                        "recipients": [{ "username": "test", "email": m["to"] }],
                    })),
                )
                .await?;
            let accepted = res["sent"]
                .as_array()
                .is_some_and(|sent| sent.iter().any(|r| r["address"] == m["to"]));
            if !accepted {
                let mut e = ApiError::unchanged(
                    ErrorCode::ServiceUnavailable,
                    "the local mail server did not accept the test message",
                );
                e.detail.insert("reason".to_owned(), json!("mail_refused"));
                return Err(e);
            }
            let _ = state
                .emit_audit(
                    xpanel_db::NewAuditEntry {
                        actor: caller.username().to_owned(),
                        action: "mail.marketing.campaigns_test".to_owned(),
                        target: format!(
                            "mail-campaign:{}",
                            parsed["id"].as_str().unwrap_or_default()
                        ),
                        detail: Default::default(),
                        outcome: xpanel_core::AuditOutcome::Ok,
                        principal_id: Some(caller.principal_id().to_owned()),
                        ip: caller.ip.clone(),
                    },
                    None,
                )
                .await;
            let res = state
                .store_read("server.mail_marketing.get", json!({}))
                .await?;
            Ok(json_response(res))
        }
        "suppressed/scan" => {
            let domains = state
                .store_read("server.mail_marketing.scan_domains", json!({}))
                .await?;
            let checked = domains.as_array().map_or(0, Vec::len);
            let dead = if checked == 0 {
                json!([])
            } else {
                state
                    .forward_agent_json(
                        Some(&caller),
                        Method::POST,
                        "/host/mail-quality/no-mail",
                        Some(json!({ "domains": domains })),
                    )
                    .await?["dead"]
                    .take()
            };
            let res = state
                .store_mutate(
                    &caller,
                    "mail.marketing.suppressed_scan",
                    json!({ "body": parsed, "dead": dead }),
                )
                .await?;
            Ok(json_response(res))
        }
        _ => {
            let starts = state
                .store_read(
                    "server.mail_marketing.starts_sending",
                    json!({ "op": op, "body": parsed }),
                )
                .await?
                == json!(true);
            if starts {
                // The host must be able to send before anything is saved as sending.
                state
                    .forward_agent_json(
                        Some(&caller),
                        Method::POST,
                        "/host/mail/marketing/prepare",
                        Some(json!({})),
                    )
                    .await?;
            }
            let res = state
                .store_mutate(
                    &caller,
                    &format!("mail.marketing.{group}_{verb}"),
                    json!({ "body": parsed, "origin": state.public_origin() }),
                )
                .await?;
            Ok(json_response(res))
        }
    }
}

/// Lifts one outbound hold (the mail policy is applied without it), then releases or deletes the
/// messages Postfix held for it. Done only when the queue, read back, holds none of them.
async fn server_mail_outbound_hold(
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
        &format!("/api/server/mail/outbound/holds/{action}"),
        "mail.outbound.manage",
    )
    .await?;
    if action != "release" && action != "delete" {
        return Err(ApiError::unchanged(ErrorCode::NotFound, "not found"));
    }
    let parsed = parse_json_object(&body)?;
    let Some(key) = parsed
        .get("key")
        .and_then(Value::as_str)
        .filter(|_| parsed.len() == 1)
    else {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "name the held sender",
        ));
    };
    let lifted = state
        .store_mutate(&caller, "server.mail_outbound.lift", json!({ "key": key }))
        .await?;
    let held = &lifted["held"];
    let result = if held["senders"] == json!([]) && held["uids"] == json!([]) {
        Ok(json!({ "matched": 0, "remaining": 0 }))
    } else {
        state
            .forward_agent_json(
                Some(&caller),
                Method::POST,
                "/host/mail/queue/held",
                Some(json!({ "held": held, "action": action })),
            )
            .await
    };
    let done = result.as_ref().is_ok_and(|r| r["remaining"] == 0);
    let observed = result.as_ref().ok();
    let _ = state
        .emit_audit(
            xpanel_db::NewAuditEntry {
                actor: caller.username().to_owned(),
                action: format!(
                    "mail.outbound.{}",
                    if action == "release" {
                        "released"
                    } else {
                        "deleted"
                    }
                ),
                target: format!("{}:{key}", lifted["scope"].as_str().unwrap_or("mailbox")),
                detail: [
                    (
                        "matched".to_owned(),
                        observed.map_or(Value::Null, |r| r["matched"].clone()),
                    ),
                    (
                        "remaining".to_owned(),
                        observed.map_or(Value::Null, |r| r["remaining"].clone()),
                    ),
                ]
                .into(),
                outcome: if done {
                    xpanel_core::AuditOutcome::Ok
                } else {
                    xpanel_core::AuditOutcome::Failed
                },
                principal_id: Some(caller.principal_id().to_owned()),
                ip: caller.ip.clone(),
            },
            None,
        )
        .await;
    // The hold is lifted either way; only the held messages may still need review.
    let mut review = match result {
        Ok(r) if done => {
            return Ok(json_response(
                json!({ "key": key, "action": action, "matched": r["matched"] }),
            ));
        }
        Ok(_) => ApiError::unchanged(
            ErrorCode::ServiceUnavailable,
            "held messages require review in the mail queue",
        ),
        Err(e) => e,
    };
    review
        .detail
        .insert("stateChanged".to_owned(), Value::Bool(true));
    if review.code == ErrorCode::ServiceUnavailable.as_str() {
        review
            .detail
            .insert("verificationRequired".to_owned(), Value::Bool(true));
        review
            .detail
            .insert("unknownOutcome".to_owned(), Value::Bool(true));
    }
    Err(review)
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
    if let Some(aid) = caller.account_id().filter(|_| caller.is_user()) {
        let acct = state
            .assert_can_access_account(&caller, aid, "backup.snapshot.list", true)
            .await?;
        state
            .assert_account_features(&caller, &acct, &["backup", "backup-restoration"])
            .await?;
    } else if !caller.is_root() && !caller.is_reseller() {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "account scope required",
        ));
    }
    let account_filter = q.as_deref().and_then(|q| {
        q.split('&')
            .find_map(|kv| kv.strip_prefix("accountId="))
            .map(str::to_owned)
    });
    let visible = state
        .store_read(
            "backups.snapshots.accounts",
            json!({ "caller": caller, "accountId": account_filter }),
        )
        .await?;
    // The archives on disk, as the agent lists them for each account the caller may see.
    let mut snapshots = Vec::new();
    for acct in visible["accounts"].as_array().into_iter().flatten() {
        let (Some(id), Some(username)) = (acct["id"].as_str(), acct["username"].as_str()) else {
            continue;
        };
        let listed = state
            .forward_agent_json(
                Some(&caller),
                Method::GET,
                &format!("/accounts/{username}/backups"),
                None,
            )
            .await?;
        for archive in listed["backups"].as_array().into_iter().flatten() {
            let Some(file) = archive["file"].as_str() else {
                continue;
            };
            snapshots.push(json!({
                "id": file,
                "accountId": id,
                "username": username,
                "kind": "account",
                "file": file,
                "sizeBytes": archive["bytes"],
                "createdAt": archive_created_at(file),
            }));
        }
    }
    Ok(json_response(json!({ "snapshots": snapshots })))
}

/// The UTC time in an archive name (`...-YYYYMMDDTHHMMSSZ[-...].tar.*`) as RFC 3339: the first
/// stamp, since a differential archive names its full's stamp after its own.
pub(crate) fn archive_created_at(file: &str) -> Value {
    let stem = file
        .strip_suffix(".tar.gz")
        .or_else(|| file.strip_suffix(".tar.zst"))
        .or_else(|| file.strip_suffix(".tar"))
        .unwrap_or(file);
    stem.split('-')
        .find(|p| p.len() == 16 && p.as_bytes()[8] == b'T' && p.ends_with('Z'))
        .map_or(Value::Null, |t| {
            json!(format!(
                "{}-{}-{}T{}:{}:{}Z",
                &t[0..4],
                &t[4..6],
                &t[6..8],
                &t[9..11],
                &t[11..13],
                &t[13..15]
            ))
        })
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
    let parsed = parse_json_object(&body)?;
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
    let exclude_mail = parsed.get("includeMail").and_then(Value::as_bool) == Some(false);
    let exclude_databases = parsed.get("includeDatabases").and_then(Value::as_bool) == Some(false);
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/backups", acct.username),
            Some(json!({ "excludeMail": exclude_mail, "excludeDatabases": exclude_databases })),
        )
        .await?;
    agent_reply(&state, &caller, &headers, res, StatusCode::CREATED).await
}

/// Restores chosen paths of one account archive (`{id}` is its file name) through the same agent
/// file-restore path as `/api/backups/files/{username}/restore`.
async fn backups_snapshots_restore_file(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    forbid_mailbox_principal(&caller, "mailbox accounts cannot restore backup snapshots")?;
    let visible = state
        .store_read("backups.snapshots.accounts", json!({ "caller": caller }))
        .await?;
    // The longest matching name wins, so `ab` never claims an archive of `abc`.
    let owner = visible
        .get("accounts")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .filter_map(|x| x.get("username").and_then(Value::as_str))
                .filter(|u| id.starts_with(&format!("xpanel-backup-{u}-")))
                .max_by_key(|u| u.len())
        })
        .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "backup snapshot not found"))?
        .to_owned();
    let acct = state
        .assert_can_access_account(&caller, &owner, "backup.restore_file", true)
        .await?;
    if caller.is_user() {
        state
            .assert_account_features(&caller, &acct, &["backup-restoration"])
            .await?;
    }
    let mut parsed = parse_json_object(&body)?;
    parsed.insert("file".to_owned(), json!(id));
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/backups/files/restore", acct.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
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
    let observed = observe_backups(&state, &caller, true).await;
    let res = state
        .store_read(
            "backups.workspace.get",
            json!({ "caller": caller, "_observedRuns": observed }),
        )
        .await?;
    Ok(json_response(res))
}

/// The agent's backup run view, with the `archives` on the server when asked, or null when the
/// agent does not answer.
async fn observe_backups(state: &AppState, caller: &CallerContext, archives: bool) -> Value {
    let read = async |path: &str| {
        state
            .forward_agent_json(Some(caller), Method::GET, path, None)
            .await
            .unwrap_or(Value::Null)
    };
    let mut observed = read("/host/backups/runs").await;
    if archives && observed.is_object() {
        observed["archives"] = read("/host/backups/archives").await["archives"].take();
    }
    observed
}

/// `POST /api/backups/workspace/runs`: backs up the schedule's accounts now.
async fn backups_workspace_run_now(
    state: &AppState,
    caller: &CallerContext,
    headers: &HeaderMap,
    body: &Map<String, Value>,
) -> Result<Response, ApiError> {
    // The schedule alone says what is backed up: an account named here would be passed over.
    reject_unknown_keys(
        body,
        &["expectedRevision", "expectedRunsRevision", "expectedScope"],
        "a run of the backup schedule",
    )?;
    let workspace = state
        .store_read(
            "backups.workspace.get",
            json!({ "caller": caller, "_observedRuns": Value::Null }),
        )
        .await?;
    let runs = state
        .forward_agent_json(Some(caller), Method::GET, "/host/backups/runs", None)
        .await?;
    if body.get("expectedRevision") != workspace.get("revision")
        || body.get("expectedRunsRevision") != runs.get("revision")
        || body.get("expectedScope").is_some_and(|scope| {
            scope.as_str() != Some(crate::workspace_views::backup_run_scope(&workspace).as_str())
        })
    {
        return Err(ApiError::unchanged(
            ErrorCode::Conflict,
            "The backup settings or runs changed since they were loaded; reload and try again",
        ));
    }
    let usernames: Vec<Value> = match workspace.pointer("/schedule/selectedAccounts") {
        Some(Value::Array(names)) => names.clone(),
        _ => workspace
            .get("accounts")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.get("username").cloned())
                    .collect()
            })
            .unwrap_or_default(),
    };
    let res = state
        .forward_agent_json(
            Some(caller),
            Method::POST,
            "/host/backups/runs",
            Some(json!({ "usernames": usernames })),
        )
        .await?;
    agent_reply(state, caller, headers, res, StatusCode::ACCEPTED).await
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
    if rest == "credentials" {
        let res = state
            .forward_agent_json(
                Some(&caller),
                Method::GET,
                "/host/backups/credentials",
                None,
            )
            .await?;
        return Ok(json_response(res));
    }
    if rest == "removed" {
        let res = state
            .forward_agent_json(Some(&caller), Method::GET, "/host/backups/removed", None)
            .await?;
        return Ok(json_response(res));
    }
    // The agent lists, plans and measures the archives at the destination itself.
    if let Some((id, action @ ("retention" | "space"))) = backup_destination_action(&rest) {
        let res = state
            .forward_agent_json(
                Some(&caller),
                Method::GET,
                &format!("/host/backups/destinations/{id}/{action}"),
                None,
            )
            .await?;
        return Ok(json_response(res));
    }
    if let Some(id) = rest
        .strip_prefix("runs/")
        .filter(|id| id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
    {
        let res = state
            .forward_agent_json(
                Some(&caller),
                Method::GET,
                &format!("/host/backups/runs/{id}"),
                None,
            )
            .await?;
        return Ok(json_response(json!({
            "run": crate::workspace_views::backup_run_wire(&res["run"]),
        })));
    }
    let observed = observe_backups(&state, &caller, rest == "snapshots").await;
    // Without the agent's profiles no destination can be tested; the view says so.
    let profiles = if rest == "destination-lifecycle" {
        state
            .forward_agent_json(
                Some(&caller),
                Method::GET,
                "/host/backups/credentials",
                None,
            )
            .await
            .ok()
            .and_then(|v| v.get("profiles").cloned())
            .unwrap_or_else(|| json!([]))
    } else {
        json!([])
    };
    let res = state
        .store_read(
            "backups.workspace.dispatch",
            json!({ "caller": caller, "method": "GET", "path": rest, "query": q.unwrap_or_default(), "_observedRuns": observed, "_profiles": profiles }),
        )
        .await?;
    Ok(json_response(res))
}

/// `destinations/<id>/<action>` with a plain destination id.
fn backup_destination_action(rest: &str) -> Option<(&str, &str)> {
    let (id, action) = rest.strip_prefix("destinations/")?.split_once('/')?;
    let plain =
        (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    plain.then_some((id, action))
}

/// The destination's current target digest, so the agent probes exactly what was read.
async fn backup_destination_digest(
    state: &AppState,
    caller: &CallerContext,
    id: &str,
    body: &Map<String, Value>,
) -> Result<String, ApiError> {
    let view = state
        .store_read(
            "backups.workspace.dispatch",
            json!({ "caller": caller, "method": "GET", "path": "destination-lifecycle", "_observedRuns": Value::Null }),
        )
        .await?;
    if body.get("expectedRevision") != view.get("revision") {
        return Err(ApiError::unchanged(
            ErrorCode::Conflict,
            "backup settings changed; read them again",
        ));
    }
    view["destinations"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["id"] == id))
        .and_then(|r| r["targetDigest"].as_str())
        .map(str::to_owned)
        .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "destination not found"))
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
    if rest == "runs" {
        return backups_workspace_run_now(&state, &caller, &headers, &parsed).await;
    }
    if rest == "credentials" {
        let res = state
            .forward_agent_json(
                Some(&caller),
                Method::POST,
                "/host/backups/credentials",
                Some(Value::Object(parsed)),
            )
            .await?;
        return Ok(json_response(res));
    }
    if rest == "removed" {
        let res = state
            .forward_agent_json(
                Some(&caller),
                Method::POST,
                "/host/backups/removed",
                Some(Value::Object(parsed)),
            )
            .await?;
        let detail = ["folder", "archives"].map(|key| (key.to_owned(), res[key].clone()));
        let _ = state
            .emit_audit(
                xpanel_db::NewAuditEntry {
                    actor: caller.username().to_owned(),
                    action: "backup.removed.given_back".to_owned(),
                    target: res["username"].as_str().unwrap_or_default().to_owned(),
                    detail: detail.into(),
                    outcome: xpanel_core::AuditOutcome::Ok,
                    principal_id: Some(caller.principal_id().to_owned()),
                    ip: caller.ip.clone(),
                },
                None,
            )
            .await;
        return Ok(json_response(res));
    }
    if let Some((id, "retention")) = backup_destination_action(&rest) {
        backup_destination_digest(&state, &caller, id, &parsed).await?;
        let digest = parsed
            .get("expectedPlanDigest")
            .and_then(Value::as_str)
            .filter(|d| d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| {
                ApiError::unchanged(
                    ErrorCode::Validation,
                    "the reviewed plan digest is required",
                )
            })?;
        let res = state
            .forward_agent_json(
                Some(&caller),
                Method::POST,
                &format!("/host/backups/destinations/{id}/retention"),
                Some(json!({ "expectedPlanDigest": digest })),
            )
            .await?;
        return Ok(json_response(res));
    }
    // The agent brings the archive back as a job; its name is checked where the archives are.
    if let Some((id, "recover")) = backup_destination_action(&rest) {
        let archive = parsed
            .get("archive")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ApiError::unchanged(ErrorCode::Validation, "the archive to fetch is required")
            })?;
        let res = state
            .forward_agent_json(
                Some(&caller),
                Method::POST,
                &format!("/host/backups/destinations/{id}/recover"),
                Some(json!({ "archive": archive })),
            )
            .await?;
        return agent_reply(&state, &caller, &headers, res, StatusCode::ACCEPTED).await;
    }
    if let Some((id, "test")) = backup_destination_action(&rest) {
        let digest = backup_destination_digest(&state, &caller, id, &parsed).await?;
        let mut res = state
            .forward_agent_json(
                Some(&caller),
                Method::POST,
                &format!("/host/backups/destinations/{id}/test"),
                Some(json!({ "expectedTargetDigest": digest })),
            )
            .await?;
        translate_texts(&mut res, &["error"], reader_locale(&headers));
        return Ok(json_response(res));
    }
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
    body: Bytes,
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
    let parsed = parse_json_object(&body)?;
    if let Some(r) = rest.strip_prefix("credentials/") {
        let res = state
            .forward_agent_json(
                Some(&caller),
                Method::DELETE,
                "/host/backups/credentials",
                Some(json!({ "ref": r })),
            )
            .await?;
        return Ok(json_response(res));
    }
    let res = state
        .store_mutate(
            &caller,
            "backups.workspace.dispatch",
            json!({ "caller": caller, "method": "DELETE", "path": rest, "body": parsed }),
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
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/backups/files/list", account.username),
            None,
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
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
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
        || !matches!(
            action.as_str(),
            "inventory" | "preview" | "restore" | "parts"
        )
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
    if action == "parts" {
        return restore_backup_parts(&state, &caller, &headers, &acc, parsed).await;
    }
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/backups/components/{action}", acc.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
}

/// Databases are loaded by the agent as a `restore.databases` job; zones are saved state: the
/// agent reads and validates their archived saved records, which are saved here over the
/// account's current zones of the same name, so the reconciler renders and serves them (a failed
/// apply comes back as an error). With databases chosen the answer is `202` with the job and
/// the zones already restored.
async fn restore_backup_parts(
    state: &AppState,
    caller: &CallerContext,
    headers: &HeaderMap,
    acc: &Account,
    mut parsed: Map<String, Value>,
) -> Result<Response, ApiError> {
    let names = |key: &str| -> Result<Vec<String>, ApiError> {
        match parsed.get(key) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::Array(items)) => items
                .iter()
                .map(|v| v.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| {
                    ApiError::unchanged(ErrorCode::Validation, format!("{key} must be names"))
                }),
            Some(_) => Err(ApiError::unchanged(
                ErrorCode::Validation,
                format!("{key} must be a list"),
            )),
        }
    };
    let (databases, zones) = (names("databases")?, names("zones")?);
    if databases.is_empty() && zones.is_empty() {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "choose at least one database or zone",
        ));
    }
    let agent_path = format!("/accounts/{}/backups/components", acc.username);
    let mut restored_zones = Vec::new();
    if !zones.is_empty() {
        let saved = state
            .store_read("dns.zones.list", json!({ "accountId": acc.id }))
            .await?;
        // Each owned zone with the revision its save must match.
        let owned: Vec<(&str, &Value)> = saved["zones"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|z| z["accountId"] == json!(acc.id))
            .filter_map(|z| Some((z["name"].as_str()?, &z["revision"])))
            .collect();
        let missing: Vec<&String> = zones
            .iter()
            .filter(|z| !owned.iter().any(|(n, _)| n == z))
            .collect();
        if !missing.is_empty() {
            let mut err = ApiError::unchanged(
                ErrorCode::PreconditionFailed,
                "a selected zone does not exist now; create it again before restoring it",
            );
            err.detail.insert("parts".into(), json!(missing));
            return Err(err);
        }
        let read = state
            .forward_agent_json(
                Some(caller),
                Method::POST,
                &format!("{agent_path}/zones"),
                Some(json!({
                    "file": parsed.get("file"),
                    "expectedArchiveSha256": parsed.get("expectedArchiveSha256"),
                    "zones": zones,
                })),
            )
            .await?;
        for zone in read["zones"].as_array().into_iter().flatten() {
            let name = zone["name"].as_str().unwrap_or_default();
            let Some((_, revision)) = owned
                .iter()
                .find(|(n, _)| *n == name && zones.iter().any(|z| z == n))
            else {
                continue;
            };
            let saved = state
                .store_mutate(
                    caller,
                    "dns.zones.put",
                    json!({
                        "caller": caller,
                        "zone": name,
                        "body": {
                            "records": zone["records"],
                            "expectedZoneRevision": revision,
                        },
                    }),
                )
                .await;
            if let Err(mut e) = saved {
                if !restored_zones.is_empty() {
                    e.detail.insert("stateChanged".into(), json!(true));
                    e.detail
                        .insert("restoredZones".into(), json!(restored_zones));
                }
                return Err(e);
            }
            restored_zones.push(name.to_owned());
        }
    }
    if !databases.is_empty() {
        parsed.insert("zones".into(), json!([]));
        let res = state
            .forward_agent_json(
                Some(caller),
                Method::POST,
                &format!("{agent_path}/parts"),
                Some(Value::Object(parsed.clone())),
            )
            .await;
        return match res {
            Ok(mut v) => match started_job(state, caller, headers, &v).await? {
                Some(job) => Ok(json_status(
                    json!({ "job": job, "restored": { "zones": restored_zones } }),
                    StatusCode::ACCEPTED,
                )),
                // An agent that answered at once: its reply with the zones restored here.
                None => {
                    v["restored"]["zones"] = json!(restored_zones);
                    Ok(json_response(v))
                }
            },
            Err(mut e) => {
                if !restored_zones.is_empty() {
                    e.detail.insert("stateChanged".into(), json!(true));
                    e.detail
                        .insert("restoredZones".into(), json!(restored_zones));
                }
                Err(e)
            }
        };
    }
    Ok(json_response(json!({
        "file": parsed.get("file"),
        "restored": { "databases": [], "zones": restored_zones },
    })))
}

/// An archive of an account, or a panel snapshot (`_control`), encrypted with the recovery key.
async fn backup_archives_download(
    State(state): State<AppState>,
    Path((folder, file)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/backups/archives/{folder}/{file}",
        "backup.archives.download",
    )
    .await?;
    let plain = |part: &str| {
        part.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    };
    if !plain(&folder) || !plain(&file) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "backup archive not found",
        ));
    }
    let sent = state
        .forward_agent_raw(
            Some(&caller),
            Method::GET,
            &format!("/host/backup-archives/{folder}/{file}/download"),
            None,
            None,
        )
        .await?;
    let _ = state
        .emit_audit(
            xpanel_db::NewAuditEntry {
                actor: caller.username().to_owned(),
                action: "backups.archive.downloaded".to_owned(),
                target: format!("backup:{folder}"),
                detail: [("archive".to_owned(), json!(file))].into(),
                outcome: if sent.status().is_success() {
                    xpanel_core::AuditOutcome::Ok
                } else {
                    xpanel_core::AuditOutcome::Failed
                },
                principal_id: Some(caller.principal_id().to_owned()),
                ip: caller.ip.clone(),
            },
            None,
        )
        .await;
    Ok(sent)
}

/// Puts an archive file that lies on this server among the archives here, decrypted.
async fn backup_archives_open(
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
        "/api/backups/archives",
        "backup.archives.open",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/backup-archives/open",
            Some(Value::Object(parsed)),
        )
        .await?;
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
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
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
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
    reject_unknown_keys(
        &parsed,
        &["label", "token", "expectedRevision"],
        "a transfer credential",
    )?;
    let label = parsed
        .get("label")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    xpanel_state::validate::assert_line(label, 80, "credential label", false)
        .map_err(ApiError::from_xpanel)?;
    if label.contains(['<', '>']) {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "the credential label must be 1 to 80 characters of plain text",
        ));
    }
    // A source xPanel API token: `xp_` and 32 random bytes in base64url.
    let token = parsed
        .get("token")
        .and_then(Value::as_str)
        .filter(|t| {
            t.strip_prefix("xp_").is_some_and(|rest| {
                rest.len() == 43
                    && rest
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            })
        })
        .ok_or_else(|| {
            ApiError::unchanged(
                ErrorCode::Validation,
                "paste the complete xPanel API token issued on the source server",
            )
        })?;
    // The token is stored sealed with the server secret; only its fingerprint is ever shown.
    let sealed = crate::session::seal_secret_blob(
        "transfer-credential-seal",
        token.as_bytes(),
        state.server_secret(),
    )?;
    let res = state
        .store_mutate(
            &caller,
            "transfers.credentials.create",
            json!({ "body": {
                "label": label,
                "fingerprint": crate::session::sha256_hex(token)[..16],
                "sealedToken": hex::encode(sealed),
                "expectedRevision": parsed.get("expectedRevision"),
            } }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn transfers_credentials_delete(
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
        &Method::DELETE,
        &format!("/api/transfers/credentials/{id}"),
        "transfers.credentials.delete",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    reject_unknown_keys(
        &parsed,
        &["expectedRevision"],
        "removing a transfer credential",
    )?;
    let res = state
        .store_mutate(
            &caller,
            "transfers.credentials.delete",
            json!({ "id": id, "body": parsed }),
        )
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
    let disk = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/monitoring/disk", None)
        .await?;
    let res = state
        .store_read("transfers.source.inventory", json!({ "disk": disk }))
        .await?;
    Ok(json_response(res))
}

/// A source package route: root, through an API token holding the scope the route policy names
/// (`lifecycle:read`), since the manifest is signed with that token. Answers the caller and the
/// token.
async fn require_source_caller(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
    method: &Method,
    path: &str,
) -> Result<(CallerContext, String), ApiError> {
    let caller = require_root_admin(
        state,
        headers,
        meta,
        method,
        path,
        "transfers.source.package",
    )
    .await?;
    let token = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            v.strip_prefix("Bearer ")
                .or_else(|| v.strip_prefix("bearer "))
        })
        .map(str::trim)
        .filter(|t| !t.is_empty());
    let (Some(token), Some(_)) = (token, caller.api_token_id.as_ref()) else {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "transfer packages are read with a root API token",
        ));
    };
    // The token's scope was checked against the route policy when it authenticated.
    Ok((caller, token.to_owned()))
}

/// The host package task behind `id`, when it packages `username`.
async fn source_package_task(
    state: &AppState,
    caller: &CallerContext,
    username: &str,
    id: &str,
) -> Result<Value, ApiError> {
    let missing = || ApiError::unchanged(ErrorCode::NotFound, "source package not found");
    if !is_valid_username(username) || !is_canonical_uuid(id) {
        return Err(missing());
    }
    let read = state
        .forward_agent_json(
            Some(caller),
            Method::GET,
            &format!("/transfers/tasks/{id}"),
            None,
        )
        .await?;
    let task = read["task"].clone();
    if task["kind"] != "package" || task["username"] != username {
        return Err(missing());
    }
    Ok(task)
}

fn require_source_account(state: &AppState, username: &str) -> Result<(), ApiError> {
    if is_valid_username(username)
        && state
            .store
            .get_account(username)
            .map_err(ApiError::from_xpanel)?
            .is_some_and(|a| crate::transfer_sessions::source_available(&a))
    {
        return Ok(());
    }
    Err(ApiError::unchanged(
        ErrorCode::NotFound,
        "account not found",
    ))
}

/// Recheck after the agent read. Disposal of an earlier package can still use
/// the task identity check alone, even after the source is no longer available.
async fn readable_source_package(
    state: &AppState,
    caller: &CallerContext,
    username: &str,
    id: &str,
) -> Result<Value, ApiError> {
    require_source_account(state, username)?;
    let task = source_package_task(state, caller, username, id).await?;
    require_source_account(state, username)?;
    Ok(task)
}

async fn transfers_source_package_create(
    State(state): State<AppState>,
    Path(username): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let path = format!("/api/transfers/source/accounts/{username}/package");
    let (caller, _) =
        require_source_caller(&state, &headers, meta.as_deref(), &Method::POST, &path).await?;
    // A live transfer's packages record what they hold, so the final one carries only what
    // changed since its `base`.
    let options = parse_json_object(&body)?;
    let mut task = json!({ "kind": "package", "username": username });
    match (options.get("live"), options.get("base"), options.len()) {
        (None, None, 0) => {}
        (Some(Value::Bool(true)), None, 1) => task["live"] = json!(true),
        (Some(Value::Bool(true)), Some(Value::String(base)), 2)
            if uuid::Uuid::parse_str(base).is_ok_and(|u| u.hyphenated().to_string() == *base) =>
        {
            task["live"] = json!(true);
            task["base"] = json!(base);
        }
        _ => {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "a package request takes only live and the package it follows",
            ));
        }
    }
    require_source_account(&state, &username)?;
    let res = state
        .forward_agent_json(Some(&caller), Method::POST, "/transfers/tasks", Some(task))
        .await?;
    Ok(json_status(
        json!({ "package": res["task"]["id"] }),
        StatusCode::ACCEPTED,
    ))
}

async fn transfers_source_package_get(
    State(state): State<AppState>,
    Path((username, id)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let path = format!("/api/transfers/source/accounts/{username}/package/{id}");
    let (caller, token) =
        require_source_caller(&state, &headers, meta.as_deref(), &Method::GET, &path).await?;
    let task = readable_source_package(&state, &caller, &username, &id).await?;
    let res = match task["state"].as_str() {
        Some("queued" | "running") => json!({ "state": "running" }),
        Some("succeeded") => {
            let db = state.require_db()?;
            let manifest = crate::transfer_runs::source_login(&state.store, &db, &username)
                .and_then(|login| {
                    crate::transfer_runs::source_manifest(
                        &state.store,
                        &username,
                        &id,
                        &task,
                        login,
                    )
                })
                .map_err(ApiError::from_xpanel)?;
            let signature = crate::transfer_runs::sign_manifest(&token, &manifest);
            json!({ "state": "ready", "manifest": manifest, "signature": signature })
        }
        _ => json!({
            "state": "failed",
            "error": task["error"].as_str().unwrap_or("the package task did not finish"),
        }),
    };
    Ok(json_response(res))
}

async fn transfers_source_package_delete(
    State(state): State<AppState>,
    Path((username, id)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let path = format!("/api/transfers/source/accounts/{username}/package/{id}");
    let (caller, _) =
        require_source_caller(&state, &headers, meta.as_deref(), &Method::DELETE, &path).await?;
    source_package_task(&state, &caller, &username, &id).await?;
    state
        .forward_agent_json(
            Some(&caller),
            Method::DELETE,
            &format!("/transfers/tasks/{id}"),
            None,
        )
        .await?;
    Ok(json_response(json!({ "discarded": true })))
}

/// The destination holds the archive: only the level file the next package follows stays here.
async fn transfers_source_package_archive_delete(
    State(state): State<AppState>,
    Path((username, id, artifact)): Path<(String, String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let path = format!("/api/transfers/source/accounts/{username}/package/{id}/{artifact}");
    let (caller, _) =
        require_source_caller(&state, &headers, meta.as_deref(), &Method::DELETE, &path).await?;
    source_package_task(&state, &caller, &username, &id).await?;
    if artifact != crate::transfer_runs::ARTIFACTS[0] {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "source package artifact not found",
        ));
    }
    let agent_path = format!("/transfers/packages/{id}/{artifact}");
    state
        .forward_agent_json(Some(&caller), Method::DELETE, &agent_path, None)
        .await?;
    Ok(json_response(json!({ "discarded": true })))
}

async fn transfers_source_package_artifact(
    State(state): State<AppState>,
    Path((username, id, artifact)): Path<(String, String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let path = format!("/api/transfers/source/accounts/{username}/package/{id}/{artifact}");
    let (caller, _) =
        require_source_caller(&state, &headers, meta.as_deref(), &Method::GET, &path).await?;
    readable_source_package(&state, &caller, &username, &id).await?;
    if !crate::transfer_runs::ARTIFACTS.contains(&artifact.as_str()) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "source package artifact not found",
        ));
    }
    let mut agent_path = format!("/transfers/packages/{id}/{artifact}");
    // Only `bytes=N-`, the rest of an interrupted download; any other range gets the whole file.
    if let Some(from) = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("bytes=")?.strip_suffix('-'))
        .and_then(|n| n.parse::<u64>().ok())
        .filter(|n| *n > 0)
    {
        agent_path.push_str(&format!("?from={from}"));
    }
    state
        .forward_agent_raw(Some(&caller), Method::GET, &agent_path, None, None)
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
    let res = if action == "preview" {
        state
            .store_read("transfers.convert_addon.preview", json!({ "body": parsed }))
            .await?
    } else {
        crate::account_moves::apply(&state, &caller, parsed).await?
    };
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
    let mut res = state
        .store_read("transfers.sessions.list", json!({}))
        .await?;
    // review lines, import errors and sync errors are English messages of the catalog
    translate_texts(
        &mut res,
        &["message", "error", "syncError", "detail"],
        reader_locale(&headers),
    );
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
        .store_mutate(
            &caller,
            "transfers.sessions.create",
            json!({ "body": parsed }),
        )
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
    let res = match parsed.get("action").and_then(Value::as_str) {
        Some("discover") => {
            crate::transfer_sessions::discover(&state, &caller, &id, &Value::Object(parsed)).await?
        }
        Some("preflight") => {
            let session =
                crate::transfer_sessions::get(&state.store, &id).map_err(ApiError::from_xpanel)?;
            let mut preflight = crate::transfer_preflight::check(&state, &caller, &session).await;
            translate_texts(&mut preflight, &["message", "fix"], reader_locale(&headers));
            json!({ "preflight": preflight })
        }
        Some("run" | "retry") => {
            let res =
                crate::transfer_runs::start(&state, &caller, &id, &Value::Object(parsed)).await?;
            return super::agent_reply(&state, &caller, &headers, res, StatusCode::ACCEPTED).await;
        }
        Some("stop") => {
            crate::transfer_runs::stop(&state, &caller, &id, &Value::Object(parsed)).await?
        }
        Some("revert-preview" | "revert") => {
            crate::live_transfer::revert_cutover(&state, &caller, &id, &Value::Object(parsed))
                .await?
        }
        _ => {
            state
                .store_mutate(
                    &caller,
                    "transfers.sessions.update",
                    json!({ "id": id, "body": parsed }),
                )
                .await?
        }
    };
    Ok(json_response(res))
}

/// The server settings of a node that granted migration, read over the pinned channel.
async fn server_settings_export(state: &AppState, id: &str) -> Result<(Value, Value), ApiError> {
    node_path_id(id)?;
    let node = crate::server_nodes::node(&state.store, id).map_err(ApiError::from_xpanel)?;
    let export = crate::server_nodes::call_node(
        state,
        &node,
        "GET",
        "/api/server/nodes/peer/config/export",
        None,
    )
    .await?;
    Ok((node, export))
}

/// What the source's server settings would change here.
async fn transfers_server_settings_get(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/transfers/server-settings/{id}"),
        "transfers.server_settings.read",
    )
    .await?;
    let (node, export) = server_settings_export(&state, &id).await?;
    Ok(json_response(crate::config_cluster::compare(
        &state.store,
        &node,
        &export,
    )?))
}

/// Takes the chosen server settings from the source, unchanged since the preview.
async fn transfers_server_settings_post(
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
        &format!("/api/transfers/server-settings/{id}"),
        "transfers.server_settings.apply",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    reject_unknown_keys(&parsed, &["sections", "digest"], "taking server settings")?;
    let chosen: Vec<String> = serde_json::from_value(
        parsed.get("sections").cloned().unwrap_or_default(),
    )
    .map_err(|_| {
        ApiError::unchanged(
            ErrorCode::Validation,
            "sections must be a list of section ids",
        )
    })?;
    let (node, export) = server_settings_export(&state, &id).await?;
    if parsed.get("digest") != Some(&export["digest"]) {
        return Err(ApiError::unchanged(
            ErrorCode::Conflict,
            "the source's settings changed since the preview; read them again",
        ));
    }
    let res = crate::config_cluster::take(&state, &caller, &node, &export, &chosen).await?;
    state.publish_state_change(&caller, "transfers.server_settings.apply", &[]);
    Ok(json_response(res))
}

/// Puts back what the last settings taken from that source replaced.
async fn transfers_server_settings_delete(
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
        &Method::DELETE,
        &format!("/api/transfers/server-settings/{id}"),
        "transfers.server_settings.rollback",
    )
    .await?;
    node_path_id(&id)?;
    let node = crate::server_nodes::node(&state.store, &id).map_err(ApiError::from_xpanel)?;
    let parsed = Value::Object(parse_json_object(&body)?);
    let res = crate::config_cluster::rollback(&state, &caller, &node, &parsed).await?;
    state.publish_state_change(&caller, "transfers.server_settings.rollback", &[]);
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
    let inbox_file = (parsed.get("inbox") == Some(&Value::Bool(true)))
        .then(|| parsed.get("filename").cloned().unwrap_or_default());
    let res = state
        .store_mutate(
            &caller,
            "transfers.cpanel_imports.create",
            json!({ "body": parsed }),
        )
        .await?;
    let Some(filename) = inbox_file else {
        return Ok(json_status(res, StatusCode::CREATED));
    };
    let id = res["cpanelImport"]["id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let source = json!({ "method": "inbox", "filename": filename });
    cpanel_fetch_reply(&state, caller, &headers, id, source, res).await
}

/// Starts the fetch of import `id` and names its job beside the record `res` answers; the archive
/// is read once the job ends.
async fn cpanel_fetch_reply(
    state: &AppState,
    caller: CallerContext,
    headers: &HeaderMap,
    id: String,
    source: Value,
    mut res: Value,
) -> Result<Response, ApiError> {
    let started = crate::cpanel_imports::start_fetch(state, &caller, &id, source).await?;
    res["job"] = started["job"].clone();
    tokio::spawn(crate::cpanel_imports::fetched(
        state.clone(),
        caller.clone(),
        id,
        started,
    ));
    agent_reply(state, &caller, headers, res, StatusCode::CREATED).await
}

/// The password or API token of a request, taken out of its body: it goes to the host with this
/// request and is never part of a saved mutation.
fn take_sign_in(parsed: &mut serde_json::Map<String, Value>) -> Value {
    let mut sign_in = serde_json::Map::new();
    for key in ["password", "token"] {
        if let Some(v) = parsed.remove(key) {
            sign_in.insert(key.to_owned(), v);
        }
    }
    Value::Object(sign_in)
}

/// What the server of a cPanel account presents, for root to compare and confirm.
async fn transfers_cpanel_account_certificate(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    cpanel_account_step(state, headers, meta, body, "certificate", &["host", "port"]).await
}

/// What a cPanel account holds, read with its own sign-in, and the method it can use.
async fn transfers_cpanel_account_inventory(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let allowed = [
        "host",
        "port",
        "cpanelUser",
        "tlsFingerprint",
        "password",
        "token",
    ];
    cpanel_account_step(state, headers, meta, body, "inventory", &allowed).await
}

async fn cpanel_account_step(
    state: AppState,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
    step: &str,
    allowed: &[&str],
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/transfers/cpanel-imports/account/{step}"),
        "transfers.cpanel_import",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    reject_unknown_keys(&parsed, allowed, "a cPanel account source")?;
    let mut out = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/transfers/cpanel-account/{step}"),
            Some(Value::Object(parsed)),
        )
        .await?;
    out["stateChanged"] = json!(false);
    Ok(json_response(out))
}

/// Fetches a cPanel account with that account's own sign-in over the confirmed HTTPS channel.
async fn transfers_cpanel_imports_account(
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
        "/api/transfers/cpanel-imports/account",
        "transfers.cpanel_import",
    )
    .await?;
    let mut parsed = parse_json_object(&body)?;
    let sign_in = take_sign_in(&mut parsed);
    if sign_in.as_object().map_or(0, serde_json::Map::len) != 1 {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "send the account's password or one of its API tokens",
        ));
    }
    let res = state
        .store_mutate(
            &caller,
            "transfers.cpanel_imports.account",
            json!({ "body": parsed }),
        )
        .await?;
    let rec = &res["cpanelImport"];
    let id = rec["id"].as_str().unwrap_or_default().to_owned();
    let source = crate::cpanel_imports::account_source(rec, &sign_in);
    cpanel_fetch_reply(&state, caller, &headers, id, source, res).await
}

/// How an imported account goes from its old server to this one and back, and what stands in the
/// way now.
async fn transfers_cpanel_imports_switch_plan(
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
        &format!("/api/transfers/cpanel-imports/switch/{id}"),
        "transfers.cpanel_import",
    )
    .await?;
    let plan = crate::cpanel_imports::switch_plan(&state, &caller, &id).await?;
    Ok(json_response(plan))
}

/// What each import counted on both servers and what it left for a person: one import with `id`,
/// else every one that ran. `mailClosed` says why mail programs outside cannot send to this server,
/// when they cannot and an account in the report has a mailbox.
async fn transfers_cpanel_imports_report(
    State(state): State<AppState>,
    RawQuery(q): RawQuery,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/transfers/cpanel-imports/report",
        "transfers.cpanel_import",
    )
    .await?;
    let id = super::parse_query_pairs(q.as_deref())
        .into_iter()
        .find_map(|(key, value)| (key == "id").then_some(value));
    let mut res = state
        .store_read("transfers.cpanel_imports.report", json!({ "id": id }))
        .await?;
    res["mailClosed"] = Value::Null;
    if crate::cpanel_imports::has_mailboxes(&res) {
        let services = "/host/services/certificates";
        let served = state.forward_agent_json(Some(&caller), Method::GET, services, None);
        if let Ok(view) = served.await {
            res["mailClosed"] = view["mailClosed"].clone();
        }
    }
    translate_texts(
        &mut res,
        &["message", "error", "detail", "mailClosed"],
        reader_locale(&headers),
    );
    Ok(json_response(res))
}

/// The archives root placed in the server's inbox folder, and where that folder is.
async fn transfers_cpanel_imports_inbox(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/transfers/cpanel-imports/inbox",
        "transfers.cpanel_import",
    )
    .await?;
    let listed = state
        .forward_agent_json(Some(&caller), Method::GET, "/transfers/inbox", None)
        .await?;
    Ok(json_response(json!({
        "folder": listed["folder"],
        "files": listed.get("files").cloned().unwrap_or_else(|| json!([])),
    })))
}

/// Fetches a cPanel account over SSH. Without a confirmed host key nothing is saved: the
/// answer lists the keys the source presents, for root to compare and confirm.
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
    let confirmed = parsed
        .get("hostKeyFingerprint")
        .and_then(Value::as_str)
        .is_some_and(|f| !f.trim().is_empty());
    if !confirmed {
        reject_unknown_keys(
            &parsed,
            &[
                "host",
                "port",
                "cpanelUser",
                "cpanelUsers",
                "targetUsername",
                "hostKeyFingerprint",
            ],
            "an SSH host key scan",
        )?;
        let scanned = state
            .forward_agent_json(
                Some(&caller),
                Method::POST,
                "/transfers/ssh-host-keys",
                Some(json!({ "host": parsed.get("host"), "port": parsed.get("port") })),
            )
            .await?;
        return Ok(json_response(json!({
            "hostKeys": scanned.get("hostKeys").cloned().unwrap_or_else(|| json!([])),
            "stateChanged": false,
        })));
    }
    let request = Value::Object(parsed);
    let selection = crate::cpanel_imports::source_plan::Selection::parse(&request)?;
    let endpoint = selection.endpoint.clone();
    let target = selection.target.as_deref();
    let inventory = ssh_inventory(&state, &caller, endpoint, target).await?;
    let mut plan = crate::cpanel_imports::source_plan::review(selection, &inventory)?;
    translate_texts(
        &mut plan.view["skipped"],
        &["reason"],
        reader_locale(&headers),
    );
    let Some(digest) = request.get("reviewDigest") else {
        return Ok(json_response(plan.view));
    };
    plan.confirm(digest)?;
    let skipped = plan.view["skipped"].take();
    if plan.queue["sources"] == json!([]) {
        return Ok(json_response(
            json!({ "cpanelImports": [], "skipped": skipped, "stateChanged": false }),
        ));
    }
    let moves = plan.queue["importWith"].is_object();
    let mut res = state
        .store_mutate(
            &caller,
            "transfers.cpanel_imports.fetch",
            json!({ "body": plan.queue }),
        )
        .await?;
    let sources = res.as_object_mut().and_then(|o| o.remove("sources"));
    res["skipped"] = skipped;
    let mut ids: Vec<String> = res["cpanelImports"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["id"].as_str().map(str::to_owned))
        .collect();
    match sources {
        // The fetch of one account answers its job; each of a group's has its own in the jobs list.
        Some(Value::Array(mut sources)) if !moves && sources.len() == 1 && ids.len() == 1 => {
            let (id, source) = (ids.remove(0), sources.remove(0));
            return cpanel_fetch_reply(&state, caller, &headers, id, source, res).await;
        }
        Some(Value::Array(sources)) if sources.len() == ids.len() && !ids.is_empty() => {
            let records = res["cpanelImports"].clone();
            let (state, workers) = (state.clone(), plan.workers);
            tokio::spawn(async move {
                crate::cpanel_imports::fetch_queue(state, caller, &records, sources, workers).await;
            });
        }
        _ => ids.iter().for_each(|id| crate::cpanel_imports::stop(id)),
    }
    Ok(json_status(res, StatusCode::CREATED))
}

async fn ssh_inventory(
    state: &AppState,
    caller: &CallerContext,
    source: Value,
    target: Option<&str>,
) -> Result<Value, ApiError> {
    let mut listed = state
        .forward_agent_json(
            Some(caller),
            Method::POST,
            "/transfers/cpanel-accounts",
            Some(source.clone()),
        )
        .await?;
    if !listed["accounts"].is_array()
        || !listed["source"]["panel"].is_string()
        || !listed["source"]["tools"].is_array()
    {
        return Err(ApiError::unchanged(
            ErrorCode::PreconditionFailed,
            "the source inventory is incomplete",
        ));
    }
    crate::cpanel_imports::server_move::add_standings(&state.store, &source, target, &mut listed)
        .map_err(ApiError::from_xpanel)?;
    Ok(json!({"source":listed["source"],"accounts":listed["accounts"],"stateChanged":false}))
}

/// The inventory of a source, read over the pinned SSH connection root confirmed.
async fn transfers_cpanel_ssh_accounts(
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
        "/api/transfers/cpanel-imports/ssh/accounts",
        "transfers.cpanel_import",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    reject_unknown_keys(
        &parsed,
        &["host", "port", "hostKeyFingerprint"],
        "listing cPanel accounts",
    )?;
    let endpoint = crate::cpanel_imports::source_plan::endpoint(&Value::Object(parsed))?;
    let mut inventory = ssh_inventory(&state, &caller, endpoint, None).await?;
    translate_texts(
        &mut inventory["accounts"],
        &["reason"],
        reader_locale(&headers),
    );
    Ok(json_response(inventory))
}

/// Takes the accounts of a source that did not start yet out of the queue.
async fn transfers_cpanel_ssh_stop(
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
        "/api/transfers/cpanel-imports/ssh/stop",
        "transfers.cpanel_import",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let op = "transfers.cpanel_imports.stop";
    Ok(json_response(
        state
            .store_mutate(&caller, op, json!({ "body": parsed }))
            .await?,
    ))
}

/// Reads a cPanel source's packages over the pinned SSH connection root confirmed.
async fn cpanel_source_packages(
    state: &AppState,
    caller: &CallerContext,
    source: Map<String, Value>,
) -> Result<Vec<Value>, ApiError> {
    let listed = state
        .forward_agent_json(
            Some(caller),
            Method::POST,
            "/transfers/cpanel-packages",
            Some(Value::Object(source)),
        )
        .await?;
    Ok(listed["packages"].as_array().cloned().unwrap_or_default())
}

/// The packages of a cPanel source, each marked when a plan here already has its name.
async fn transfers_cpanel_ssh_packages(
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
        "/api/transfers/cpanel-imports/ssh/packages",
        "transfers.cpanel_import",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    reject_unknown_keys(
        &parsed,
        &["host", "port", "hostKeyFingerprint"],
        "listing cPanel packages",
    )?;
    let mut packages = cpanel_source_packages(&state, &caller, parsed).await?;
    // Imports make global plans, so only a global plan's name counts as taken.
    let plans = state
        .store_read("plans.list", json!({ "caller": caller }))
        .await?;
    let here: std::collections::HashSet<String> = plans["plans"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| p["ownerId"].is_null())
        .filter_map(|p| p["name"].as_str())
        .map(str::to_ascii_lowercase)
        .collect();
    for p in &mut packages {
        let exists = p["name"]
            .as_str()
            .is_some_and(|n| here.contains(&n.to_ascii_lowercase()));
        p["existsHere"] = json!(exists);
    }
    Ok(json_response(
        json!({ "packages": packages, "stateChanged": false }),
    ))
}

/// Makes plans here from the chosen packages, read again from the source so the limits are its own.
async fn transfers_cpanel_ssh_packages_import(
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
        "/api/transfers/cpanel-imports/ssh/packages/import",
        "transfers.cpanel_import",
    )
    .await?;
    let mut parsed = parse_json_object(&body)?;
    reject_unknown_keys(
        &parsed,
        &["host", "port", "hostKeyFingerprint", "names"],
        "importing cPanel packages",
    )?;
    let names: Vec<String> = parsed
        .remove("names")
        .and_then(|v| serde_json::from_value::<Vec<String>>(v).ok())
        .filter(|n| (1..=200).contains(&n.len()))
        .filter(|n| n.iter().collect::<std::collections::HashSet<_>>().len() == n.len())
        .ok_or_else(|| {
            ApiError::unchanged(
                ErrorCode::Validation,
                "names must list 1 to 200 distinct package names",
            )
        })?;
    let packages = cpanel_source_packages(&state, &caller, parsed).await?;
    let chosen: Vec<Value> = names
        .iter()
        .map(|n| {
            packages
                .iter()
                .find(|p| p["name"].as_str() == Some(n.as_str()))
                .cloned()
                .ok_or_else(|| {
                    ApiError::unchanged(
                        ErrorCode::NotFound,
                        format!("the source has no package {n}"),
                    )
                })
        })
        .collect::<Result<_, _>>()?;
    let res = state
        .store_mutate(
            &caller,
            "transfers.cpanel_packages.import",
            json!({ "packages": chosen }),
        )
        .await?;
    Ok(json_response(res))
}

/// A cPanel source's own settings, read over the pinned SSH connection, and this host's PHP.
async fn cpanel_source_settings(
    state: &AppState,
    caller: &CallerContext,
    source: Map<String, Value>,
) -> Result<(Value, Value), ApiError> {
    let settings = state
        .forward_agent_json(
            Some(caller),
            Method::POST,
            "/transfers/cpanel-settings",
            Some(Value::Object(source)),
        )
        .await?;
    // An unknown PHP state blocks the PHP item rather than guessing.
    let observed = state
        .forward_agent_json(Some(caller), Method::GET, "/host/php/manage", None)
        .await
        .unwrap_or(Value::Null);
    Ok((settings, observed))
}

/// What a cPanel source's server settings would change here, each mapped or not.
async fn transfers_cpanel_ssh_settings(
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
        "/api/transfers/cpanel-imports/ssh/settings",
        "transfers.cpanel_import",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    reject_unknown_keys(
        &parsed,
        &["host", "port", "hostKeyFingerprint"],
        "reading cPanel server settings",
    )?;
    let (settings, observed) = cpanel_source_settings(&state, &caller, parsed).await?;
    let mut res = crate::cpanel_settings::review(&state.store, &settings, &observed)
        .map_err(ApiError::from_xpanel)?;
    res["stateChanged"] = json!(false);
    translate_texts(&mut res, &["reason"], reader_locale(&headers));
    Ok(json_response(res))
}

/// Takes the chosen settings of a review, read again from the source and unchanged since.
async fn transfers_cpanel_ssh_settings_apply(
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
        "/api/transfers/cpanel-imports/ssh/settings/apply",
        "transfers.cpanel_import",
    )
    .await?;
    let mut parsed = parse_json_object(&body)?;
    reject_unknown_keys(
        &parsed,
        &["host", "port", "hostKeyFingerprint", "digest", "items"],
        "taking cPanel server settings",
    )?;
    let digest = parsed.remove("digest").unwrap_or(Value::Null);
    let items = parsed.remove("items").unwrap_or(Value::Null);
    let (settings, observed) = cpanel_source_settings(&state, &caller, parsed).await?;
    let res = state
        .store_mutate(
            &caller,
            "transfers.cpanel_settings.apply",
            json!({ "settings": settings, "_observedPhp": observed, "digest": digest, "items": items }),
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
    let mut res = state
        .store_mutate(
            &caller,
            "transfers.cpanel_imports.put",
            json!({ "id": id, "body": parsed }),
        )
        .await?;
    let complete = res.as_object_mut().and_then(|o| o.remove("complete"));
    if complete != Some(Value::Bool(true)) {
        return Ok(json_response(res));
    }
    // The last chunk sealed the archive: the host reads it as a job, which the reply names.
    let started = crate::cpanel_imports::start_inspect(&state, &caller, &id).await?;
    res["job"] = started["job"].clone();
    tokio::spawn(crate::cpanel_imports::inspected(
        state.clone(),
        caller.clone(),
        id,
        started,
    ));
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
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
    let mut parsed = parse_json_object(&body)?;
    // A sync of an account fetched with its own sign-in asks for that sign-in again.
    let sign_in = take_sign_in(&mut parsed);
    let op = match parsed.get("action").and_then(Value::as_str) {
        Some("discard") => "transfers.cpanel_imports.discard",
        Some("import") => "transfers.cpanel_imports.import",
        Some("sync") => "transfers.cpanel_imports.sync",
        Some("switch" | "switch-back") => "transfers.cpanel_imports.switch",
        _ => {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "action must be import, sync, switch, switch-back or discard",
            ));
        }
    };
    let params = json!({ "id": id, "body": parsed });
    if op == "transfers.cpanel_imports.sync" {
        let replace = params["body"]["replaceChanges"] == true;
        let res = state.store_mutate(&caller, op, params).await?;
        let started =
            crate::cpanel_imports::start_sync(&state, &caller, &id, &sign_in, replace).await?;
        let reply = json!({ "cpanelImport": res["cpanelImport"], "job": started["job"] });
        tokio::spawn(crate::cpanel_imports::synced(
            state.clone(),
            caller.clone(),
            id,
            started,
        ));
        return agent_reply(&state, &caller, &headers, reply, StatusCode::ACCEPTED).await;
    }
    if op != "transfers.cpanel_imports.import" {
        return Ok(json_response(
            state.store_mutate(&caller, op, params).await?,
        ));
    }
    // The restore runs as a job: the reply names it, and the import finishes when it ends.
    let (res, started) = crate::cpanel_imports::start_import(&state, &caller, &id, params).await?;
    let reply = json!({ "cpanelImport": res["cpanelImport"], "job": started["job"] });
    tokio::spawn(crate::cpanel_imports::restore(
        state.clone(),
        caller.clone(),
        id,
        started,
    ));
    agent_reply(&state, &caller, &headers, reply, StatusCode::ACCEPTED).await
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
        "use the cPanel import workspace at /api/transfers/cpanel-imports; client-supplied lifecycle events cannot authorize an import",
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
    let mut res = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/upgrade", None)
        .await?;
    translate_texts(&mut res, &["reason", "error"], reader_locale(&headers));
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
    let mut res = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/upgrade/status", None)
        .await?;
    // Why a change of the release was undone.
    translate_texts(&mut res, &["error"], reader_locale(&headers));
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
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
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
    let mut res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/upgrade/preflight",
            Some(Value::Object(parsed)),
        )
        .await?;
    // Why the upgrade cannot start.
    translate_texts(&mut res, &["message"], reader_locale(&headers));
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
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
}

async fn server_upgrade_check(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/upgrade/check",
        "server.upgrade.check",
    )
    .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/upgrade/check",
            Some(json!({})),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_upgrade_fetch(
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
        "/api/server/upgrade/fetch",
        "server.upgrade.fetch",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/upgrade/fetch",
            Some(Value::Object(parsed)),
        )
        .await?;
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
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
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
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
    RawQuery(q): RawQuery,
    body: Bytes,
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
        &Method::PUT,
        &format!("/api/server/panel/branding/{asset}"),
        "panel.branding.write",
    )
    .await?;
    // The body is the raw image; its revision comes in the query.
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .map(|v| v.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let expected = url::form_urlencoded::parse(q.unwrap_or_default().as_bytes())
        .find(|(k, _)| k == "expectedRevision")
        .map(|(_, v)| v.into_owned());
    use base64::Engine as _;
    let res = state
        .store_mutate(
            &caller,
            "panel.branding.asset_put",
            json!({
                "asset": asset,
                "contentType": content_type,
                "data": base64::engine::general_purpose::STANDARD.encode(&body),
                "expectedRevision": expected,
            }),
        )
        .await?;
    Ok(json_response(res))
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

/// The catalog in effect for one locale: a PO attachment, or `{locale, filename, catalog}` when
/// the client asks for JSON.
async fn panel_languages_catalog_get(
    State(state): State<AppState>,
    Path(tag): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/panel/languages/{tag}/catalog"),
        "panel.languages.read",
    )
    .await?;
    if !crate::panel_languages::valid_tag(&tag) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "no such locale on this panel",
        ));
    }
    let res = state
        .store_read("panel.languages.catalog_read", json!({ "tag": tag }))
        .await?;
    let wants_json = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.to_ascii_lowercase().contains("application/json"));
    if wants_json {
        return Ok(json_response(res));
    }
    let filename = res["filename"].as_str().unwrap_or_default().to_owned();
    let mut out = Response::new(axum::body::Body::from(
        res["catalog"].as_str().unwrap_or_default().to_owned(),
    ));
    let h = out.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("text/x-gettext-translation; charset=utf-8"),
    );
    h.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        header::HeaderValue::from_static("nosniff"),
    );
    if let Ok(v) = header::HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    Ok(out)
}

async fn panel_languages_catalog_put(
    State(state): State<AppState>,
    Path(tag): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        &format!("/api/server/panel/languages/{tag}/catalog"),
        "panel.languages.write",
    )
    .await?;
    // The body is the raw PO file; its revision comes in the query.
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .map(|v| v.trim().to_ascii_lowercase())
        .unwrap_or_default();
    if !matches!(
        content_type.as_str(),
        "text/x-gettext-translation" | "text/x-po" | "text/plain"
    ) {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "the catalog must be sent as text/x-gettext-translation",
        ));
    }
    if body.len() > xpanel_core::i18n::MAX_CATALOG_BYTES {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "the catalog is too large",
        ));
    }
    let catalog = std::str::from_utf8(&body).map_err(|_| {
        ApiError::unchanged(ErrorCode::Validation, "the catalog must be UTF-8 text")
    })?;
    let expected = url::form_urlencoded::parse(q.unwrap_or_default().as_bytes())
        .find(|(k, _)| k == "expectedRevision")
        .map(|(_, v)| v.into_owned());
    let res = state
        .store_mutate(
            &caller,
            "panel.languages.catalog_upload",
            json!({ "tag": tag, "catalog": catalog, "expectedRevision": expected }),
        )
        .await?;
    Ok(json_response(res))
}

async fn panel_languages_catalog_delete(
    State(state): State<AppState>,
    Path(tag): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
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
            json!({ "tag": tag, "body": Value::Object(parse_json_object(&body)?) }),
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
    body: Bytes,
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
            json!({ "tag": tag, "body": Value::Object(parse_json_object(&body)?) }),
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

/// The module of the billing system `system` names, or of the one saved on the page.
async fn panel_whmcs_module(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let takes = "the module download takes only the parameter system";
    let mut asked = ensure_allowed_single_query(q.as_deref(), &["system"], takes)?.remove("system");
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/panel/whmcs/module",
        "panel.whmcs.read",
    )
    .await?;
    if asked.is_none() {
        let page = state.store_read("panel.whmcs.get", json!({})).await?;
        asked = page["settings"]["system"].as_str().map(str::to_owned);
    }
    let system = crate::billing::system(asked.as_deref()).map_err(ApiError::from_xpanel)?;
    let archive = system.module_archive().map_err(|e| {
        ApiError::unchanged(
            ErrorCode::ServiceUnavailable,
            format!("the module could not be packed: {e}"),
        )
    })?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/gzip".to_owned()),
            (
                header::CONTENT_DISPOSITION,
                format!(
                    "attachment; filename=\"xpanel-{}-module.tar.gz\"",
                    system.id
                ),
            ),
            (header::CACHE_CONTROL, "no-store".to_owned()),
        ],
        archive,
    )
        .into_response())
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
    Ok(json_response(crate::billing::activity(&state).await?))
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
    let res = crate::api_shell::read(
        &state,
        &caller,
        crate::api_shell::DeveloperSurface::Administrator,
        &headers,
        meta.as_deref(),
        &parsed,
    )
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
    Ok(json_response(xpanel_contract::openapi::document(
        xpanel_contract::Surface::Server,
    )))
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
    let res = crate::api_shell::call(
        &state,
        &caller,
        xpanel_cli::functions::CliApiCommand::Xwhmapi,
        &headers,
        meta.as_deref(),
        &parsed,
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
    let mut res = state
        .store_read("panel_access.get", json!({ "caller": caller }))
        .await?;
    // The binding is root-only host state; without the agent the page shows it as unknown.
    res["host"] = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/panel-access", None)
        .await
        .unwrap_or(Value::Null);
    Ok(json_response(res))
}

/// The public port this request reached: the Host header the management nginx checked
/// against the saved binding before proxying.
fn request_public_port(headers: &HeaderMap) -> Result<u16, ApiError> {
    headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.rsplit_once(':'))
        .and_then(|(_, port)| port.parse().ok())
        .ok_or_else(|| {
            ApiError::unchanged(
                ErrorCode::Validation,
                "open WHM through its public address to change the panel binding",
            )
        })
}

async fn panel_binding_audit(
    state: &AppState,
    caller: &CallerContext,
    action: &str,
    detail: Value,
) {
    let _ = state
        .emit_audit(
            xpanel_db::NewAuditEntry {
                actor: caller.username().to_owned(),
                action: action.to_owned(),
                target: "server:panel-access".to_owned(),
                detail: detail
                    .as_object()
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .collect(),
                outcome: xpanel_core::AuditOutcome::Ok,
                principal_id: Some(caller.principal_id().to_owned()),
                ip: caller.ip.clone(),
            },
            None,
        )
        .await;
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
    let mut parsed = parse_json_object(&body)?;
    if parsed.len() != 5 {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "only entrance, response, basicAuth, stopped and expectedRevision are accepted",
        ));
    }
    reject_unknown_keys(
        &parsed,
        &[
            "entrance",
            "response",
            "basicAuth",
            "stopped",
            "expectedRevision",
        ],
        "the panel gate",
    )?;
    // The password is hashed here and never stored or returned; none keeps the saved hash.
    if let Some(Value::Object(basic)) = parsed.get_mut("basicAuth") {
        reject_unknown_keys(
            basic,
            &["username", "password", "listeners"],
            "basic authentication",
        )?;
        match basic.remove("password") {
            None | Some(Value::Null) => {}
            Some(Value::String(p)) if p.is_empty() => {}
            Some(Value::String(p))
                if p.len() >= 8 && p.len() <= 1024 && !p.contains(['\r', '\n', '\0']) =>
            {
                let hash = crate::auth::hash_password_argon2id(&p).await?;
                basic.insert("passwordHash".to_owned(), Value::String(hash));
            }
            _ => {
                return Err(ApiError::unchanged(
                    ErrorCode::Validation,
                    "the basic authentication password must be one line of 8 to 1024 bytes",
                ));
            }
        }
    }
    let res = state
        .store_mutate(&caller, "panel_access.gate.put", json!({ "body": parsed }))
        .await?;
    Ok(json_response(res))
}

async fn panel_access_entrance_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/panel-access/entrance",
        "server.panel_access.write",
    )
    .await?;
    // Only a suggestion: the path is saved with the gate. It ends in a digit, as the gate requires.
    let mut digit = [0u8; 1];
    rand::RngExt::fill(&mut rand::rng(), &mut digit);
    let stem = crate::auth::random_token_b64url(9).replace(['-', '_'], "x");
    Ok(json_response(
        json!({ "path": format!("{stem}{}", digit[0] % 10) }),
    ))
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
    if parsed.len() != 2 || !parsed.contains_key("ports") || !parsed.contains_key("hosts") {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "only ports and hosts are accepted",
        ));
    }
    let port = request_public_port(&headers)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/panel-access/apply",
            Some(json!({ "binding": parsed, "caller": { "listener": "xwhm", "port": port } })),
        )
        .await?;
    panel_binding_audit(
        &state,
        &caller,
        "server.panel_access.binding_applied",
        json!({ "ports": parsed["ports"], "hosts": parsed["hosts"], "deadline": res["deadline"] }),
    )
    .await;
    Ok(json_status(res, StatusCode::ACCEPTED))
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
    if !parse_json_object(&body)?.is_empty() {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "no fields are accepted",
        ));
    }
    let confirm = action == "confirm";
    // Only a session on the new binding confirms; the agent compares the port it reached.
    let payload = if confirm {
        json!({ "caller": { "listener": "xwhm", "port": request_public_port(&headers)? } })
    } else {
        json!({})
    };
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/host/panel-access/{action}"),
            Some(payload),
        )
        .await?;
    panel_binding_audit(
        &state,
        &caller,
        if confirm {
            "server.panel_access.binding_confirmed"
        } else {
            "server.panel_access.binding_reverted"
        },
        json!({}),
    )
    .await;
    Ok(json_response(res))
}

/// Orders a certificate for the panel's name, or for the address of a server without a domain.
async fn panel_access_certificate_post(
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
        "/api/server/panel-access/certificate",
        "server.panel_access.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    if parsed
        .keys()
        .any(|k| !matches!(k.as_str(), "name" | "acceptTerms"))
    {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "only name and acceptTerms are accepted",
        ));
    }
    let asked = json!({ "name": parsed.get("name") });
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/panel-access/certificate",
            Some(Value::Object(parsed)),
        )
        .await?;
    let action = "server.panel_access.certificate_requested";
    panel_binding_audit(&state, &caller, action, asked).await;
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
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

async fn panel_access_temporary_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/panel-access/temporary-logins",
        "server.panel_access.read",
    )
    .await?;
    let access = state
        .store_read("panel_access.get", json!({ "caller": caller }))
        .await?;
    Ok(json_response(
        json!({ "temporaryLogins": access["temporaryLogins"] }),
    ))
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
    // A borrowed or token session never issues more sessions of the root it acts for.
    require_own_session(&caller)?;
    let parsed = parse_json_object(&body)?;
    let (db, issuer) = (state.require_db()?, caller.principal_id().to_owned());
    let issuer = tokio::task::spawn_blocking(move || {
        xpanel_db::repos::principals::get_principal(&db, &issuer)
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "issuer lookup failed"))?
    .map_err(ApiError::from_xpanel)?;
    if issuer.is_some_and(|p| p.force_password_change) {
        return Err(ApiError::unchanged(
            ErrorCode::PreconditionFailed,
            format!(
                "a sign-in link opens only after root has a new password; set one in xWHM, or on the server with this command: {}",
                xpanel_core::protocol::ROOT_PASSWORD_COMMAND
            ),
        ));
    }
    let mut res = state
        .store_mutate(
            &caller,
            "panel_access.temporary.create",
            Value::Object(parsed),
        )
        .await?;
    // The link names the listener that issued it.
    if let (Some(origin), Some(path)) = (state.public_origin(), res["url"].as_str()) {
        res["url"] = Value::String(format!("{origin}{path}"));
    }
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
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/panel-access/temporary-logins/{id}/activity"),
        "server.panel_access.read",
    )
    .await?;
    let res = state
        .db_op(
            Some(&caller),
            "panel_access.temporary.activity",
            json!({ "id": id }),
        )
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

/// A host-only change: no saved state, so the agent's answer (or error) is the outcome and the
/// audit record is written here.
async fn host_change(
    state: &AppState,
    caller: &CallerContext,
    method: Method,
    agent_path: &str,
    body: Value,
    action: &str,
) -> Result<Value, ApiError> {
    host_change_of(state, caller, method, agent_path, body, action, "server").await
}

async fn host_change_of(
    state: &AppState,
    caller: &CallerContext,
    method: Method,
    agent_path: &str,
    body: Value,
    action: &str,
    target: &str,
) -> Result<Value, ApiError> {
    let res = state
        .forward_agent_json(Some(caller), method, agent_path, Some(body))
        .await;
    let mut detail = std::collections::BTreeMap::new();
    let outcome = crate::audit_outcome(&res, &mut detail);
    let _ = state
        .emit_audit(
            xpanel_db::NewAuditEntry {
                actor: caller.username().to_owned(),
                action: action.to_owned(),
                target: target.to_owned(),
                detail,
                outcome,
                principal_id: Some(caller.principal_id().to_owned()),
                ip: caller.ip.clone(),
            },
            None,
        )
        .await;
    res
}

async fn root_password_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/root-password",
        "server.root_password.read",
    )
    .await?;
    let (store, db) = (state.store.clone(), state.db.clone());
    let id = caller.principal_id().to_owned();
    let (policy, principal) = tokio::task::spawn_blocking(move || {
        let policy = store.get_sign_in_policy()?.policy.unwrap_or_default();
        let principal = match db {
            Some(db) => xpanel_db::repos::principals::get_principal(&db, &id)?,
            None => None,
        };
        Ok((policy, principal))
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "policy lookup failed"))?
    .map_err(ApiError::from_xpanel)?;
    Ok(json_response(json!({
        "canChange": caller.in_person(),
        "requiredStrength": root_login_strength(&policy.password_strength),
        "secondFactor": principal
            .is_some_and(|p| crate::auth::panel_second_factor_enrolled(&state, &p)),
    })))
}

/// The root system password signs in over SSH and on the console, so the SSH rule applies.
fn root_login_strength(policy: &xpanel_state::PasswordStrengthPolicy) -> u8 {
    policy.per_service.ssh.unwrap_or(policy.default)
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
    if !caller.in_person() {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "a direct root session is required",
        ));
    }
    let parsed = parse_json_object(&body)?;
    reject_unknown_keys(
        &parsed,
        &["currentPassword", "password", "totpCode", "recoveryCode"],
        "root password",
    )?;
    let password = parsed
        .get("password")
        .and_then(Value::as_str)
        .unwrap_or_default();
    crate::mailbox_security::assert_strength(&state, password, root_login_strength).await?;
    // Root at the server's own shell can already change it; a browser session proves the person.
    if caller.session_id.is_some() {
        let principal = crate::auth::confirm_own_password(
            &state,
            &caller,
            parsed.get("currentPassword").and_then(Value::as_str),
            "bad_root_password_confirmation",
        )
        .await?;
        crate::auth::confirm_own_second_factor(&state, &caller, &principal, &parsed).await?;
    }
    let res = host_change(
        &state,
        &caller,
        Method::POST,
        "/host/identity/root-password",
        json!({ "password": password }),
        "server.root_password.update",
    )
    .await?;
    Ok(json_response(res))
}

/// Traffic protection has explicit routes. Never proxy a second spelling to a host tool.
fn reject_flood_alias(rest: &str) -> Result<(), ApiError> {
    if rest
        .split('/')
        .any(|part| part.eq_ignore_ascii_case("flood"))
    {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "security section not found",
        ));
    }
    Ok(())
}

fn is_store_sec_path(path: &str) -> bool {
    matches!(
        path,
        "waf"
            | "waf/sites"
            | "waf/site"
            | "panel-access"
            | "sign-in"
            | "sign-in-policy"
            | "sign-in/lockouts"
            | "sign-in/unlock"
            | "external-auth"
            | "security-questions"
            | "passkeys"
    ) || path.starts_with("external-auth/links/")
        || path.starts_with("passkeys/")
}

/// The address of the caller's browser session; a command or a token has none to lock out.
fn sec_client_addr(
    state: &AppState,
    caller: &CallerContext,
    headers: &HeaderMap,
    meta: &Option<Extension<RequestMeta>>,
) -> Option<String> {
    caller.session_id.as_ref()?;
    state.extract_client_ip_with_meta(headers, meta.as_deref().and_then(|m| m.remote_addr))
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
    reject_flood_alias(&rest)?;
    let suffix = q
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|s| format!("?{s}"))
        .unwrap_or_default();
    if is_store_sec_path(&rest) {
        let mut res = state
            .store_read(
                "server.sec.dispatch",
                json!({
                    "caller": caller,
                    "method": "GET",
                    "path": rest,
                    "query": q.unwrap_or_default(),
                    "clientAddr": sec_client_addr(&state, &caller, &headers, &meta),
                }),
            )
            .await?;
        if rest == "waf" {
            // The saved policy stays readable while the host cannot say what nginx runs.
            let mut live = state
                .forward_agent_json(
                    Some(&caller),
                    Method::GET,
                    "/host/security-tools/waf-status",
                    None,
                )
                .await
                .unwrap_or(Value::Null);
            translate_texts(&mut live, &["message"], reader_locale(&headers));
            res["observation"] = live;
        }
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
    let mut res = state
        .forward_agent_json(Some(&caller), Method::GET, &agent_path, None)
        .await?;
    translate_texts(
        &mut res,
        &["reason", "description", "waitingFor"],
        reader_locale(&headers),
    );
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
    reject_flood_alias(&rest)?;
    let parsed = parse_json_object(&body)?;
    if rest == "security-questions/reset" {
        return Ok(json_response(
            crate::security_questions::reset(&state, &caller, &parsed).await?,
        ));
    }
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
                    "clientAddr": sec_client_addr(&state, &caller, &headers, &meta),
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
    let res = host_change(
        &state,
        &caller,
        Method::POST,
        &agent_path,
        Value::Object(parsed),
        &security_tools_action(&rest),
    )
    .await?;
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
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
    reject_flood_alias(&rest)?;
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
                    "clientAddr": sec_client_addr(&state, &caller, &headers, &meta),
                }),
            )
            .await?;
        return Ok(json_response(res));
    }
    let mut parsed = parsed;
    if rest.trim_start_matches("security-tools/") == "bad-addresses" {
        // What the caller writes there itself does not count.
        let client = sec_client_addr(&state, &caller, &headers, &meta);
        parsed.insert("clientAddress".to_owned(), json!(client));
    }
    let agent_path = if let Some(sub) = rest.strip_prefix("security-tools/") {
        format!("/host/security-tools/{sub}")
    } else {
        format!("/host/security-tools/{rest}")
    };
    let res = host_change(
        &state,
        &caller,
        Method::PUT,
        &agent_path,
        Value::Object(parsed),
        &security_tools_action(&rest),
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
    reject_flood_alias(&rest)?;
    if is_store_sec_path(&rest) {
        let res = state
            .store_mutate(
                &caller,
                "server.sec.dispatch",
                json!({
                    "caller": caller,
                    "method": "DELETE",
                    "path": rest,
                    "clientAddr": sec_client_addr(&state, &caller, &headers, &meta),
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
        .await;
    let mut detail = std::collections::BTreeMap::new();
    let outcome = crate::audit_outcome(&res, &mut detail);
    let _ = state
        .emit_audit(
            xpanel_db::NewAuditEntry {
                actor: caller.username().to_owned(),
                action: security_tools_action(&rest),
                target: "server".to_owned(),
                detail,
                outcome,
                principal_id: Some(caller.principal_id().to_owned()),
                ip: caller.ip.clone(),
            },
            None,
        )
        .await;
    Ok(json_response(res?))
}

/// The audit action of a security tool change, named by its path (WAF rules, deploy, discard...).
fn security_tools_action(rest: &str) -> String {
    let sub = rest.strip_prefix("security-tools/").unwrap_or(rest);
    match sub {
        "bad-addresses" | "cloud-metadata" | "domain-proof" | "outgoing" | "process-killer"
        | "security-updates" | "smtp-restrictions" | "traceroute" | "waf-vendors" => {
            format!("server.sec.{sub}.saved")
        }
        "process-killer/run" => "server.services.process_killer_run".to_owned(),
        "admin-group" => "server.sec.admin_group.changed".to_owned(),
        "bad-addresses/fetch" => "server.sec.bad-addresses.fetched".to_owned(),
        "bad-addresses/crowdsec" => "server.sec.bad-addresses.crowdsec".to_owned(),
        "waf-vendors/install" => "server.sec.waf-vendors.installed".to_owned(),
        "waf-vendors/remove" => "server.sec.waf-vendors.removed".to_owned(),
        "dns-providers/records/create" => "server.sec.dns-providers.record_created".to_owned(),
        "dns-providers/records/update" => "server.sec.dns-providers.record_updated".to_owned(),
        "dns-providers/records/remove" => "server.sec.dns-providers.record_removed".to_owned(),
        _ => format!("server.security_tools.{}", sub.replace('/', ".")),
    }
}

fn require_own_session(caller: &CallerContext) -> Result<(), ApiError> {
    if caller.in_person() {
        return Ok(());
    }
    Err(ApiError::unchanged(
        ErrorCode::Forbidden,
        "a signed-in session or the server's command line is required",
    ))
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
        "fpm-summary" | "settings" | "handlers" | "default-version" | "ini" | "pool-defaults"
    ) {
        let res = state
            .store_read(
                "server.php.dispatch",
                json!({ "caller": caller, "method": "GET", "path": rest, "query": q.unwrap_or_default() }),
            )
            .await?;
        return Ok(json_response(if rest == "ini" {
            crate::server_php::with_php_settings(&state, res).await
        } else {
            res
        }));
    }
    if rest == "manage" {
        // The host observation, merged with the saved PHP settings.
        let observed = state
            .forward_agent_json(Some(&caller), Method::GET, "/host/php/manage", None)
            .await?;
        let res = state
            .store_read(
                "server.php.dispatch",
                json!({ "caller": caller, "path": "manage", "_observedPhp": observed }),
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
    if rest == "ini/preview" {
        let res = state
            .store_read(
                "server.php.dispatch",
                json!({ "caller": caller, "path": rest, "body": parsed }),
            )
            .await?;
        return Ok(json_response(res));
    }
    if matches!(rest.as_str(), "assign" | "ini/apply" | "exceptions") {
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
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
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
    if matches!(rest.as_str(), "default-version" | "pool-defaults") {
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

/// Only a function exception is removed here (`exceptions/{account}`); it is desired state.
async fn server_php_delete(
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
        &Method::DELETE,
        &format!("/api/server/php/{rest}"),
        "server.php.write",
    )
    .await?;
    if !rest.starts_with("exceptions/") {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "PHP settings path not found",
        ));
    }
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.php.dispatch",
            json!({ "caller": caller, "method": "DELETE", "path": rest, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

/// Server database pages whose state the panel keeps. Everything else belongs to the host and
/// goes to the agent.
async fn server_databases_state(
    state: &AppState,
    caller: &CallerContext,
    method: &Method,
    rest: &str,
    body: &Map<String, Value>,
) -> Option<Result<Value, ApiError>> {
    let mutate = |op: &'static str| {
        state.store_mutate(caller, op, json!({ "body": Value::Object(body.clone()) }))
    };
    Some(match (method.as_str(), rest) {
        ("GET", "access-hosts") => {
            state
                .store_read("server.databases.access_hosts.get", json!({}))
                .await
        }
        ("PUT", "access-hosts") => mutate("server.databases.access_hosts.put").await,
        ("POST", "access-hosts/push") => mutate("server.databases.access_hosts.push").await,
        ("GET", "settings") => {
            state
                .store_read("server.databases.settings.get", json!({}))
                .await
        }
        ("PUT", "settings") => mutate("server.databases.settings.put").await,
        ("GET", "postgresql") => postgresql_view(state, caller).await,
        ("POST", "ownership") => mutate("server.databases.ownership").await,
        // The map reads stored password hashes from the host; they never leave the API.
        (_, "ownership/inspect") => Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "database route not found",
        )),
        ("GET", "phpmyadmin-access") => phpmyadmin_access(state, caller, None).await,
        ("PUT", "phpmyadmin-access") => phpmyadmin_access(state, caller, Some(body)).await,
        ("POST", "postgresql/roles") => mutate("server.databases.postgresql.roles").await,
        ("POST", "postgresql/superuser-password") => superuser_password(state, caller, body).await,
        ("POST", "services/mongodb/import") => crate::server_databases::mongodb_upload_start(
            &state.store,
            &Value::Object(body.clone()),
        )
        .map_err(ApiError::from_xpanel),
        ("PUT", r) if r.starts_with("services/mongodb/import/") => {
            mongodb_upload(state, caller, &r["services/mongodb/import/".len()..], body).await
        }
        _ => return None,
    })
}

/// One chunk of a MongoDB archive; the last one hands the archive to the agent, which proves it
/// is a mongodump archive before it joins the backups.
async fn mongodb_upload(
    state: &AppState,
    caller: &CallerContext,
    id: &str,
    body: &Map<String, Value>,
) -> Result<Value, ApiError> {
    let (reply, done) =
        crate::server_databases::mongodb_upload_put(&state.store, id, &Value::Object(body.clone()))
            .map_err(ApiError::from_xpanel)?;
    let Some(done) = done else {
        return Ok(reply);
    };
    let res = state
        .forward_agent_json(
            Some(caller),
            Method::POST,
            "/host/databases/services/mongodb/import",
            Some(done),
        )
        .await;
    if res.is_err() {
        crate::server_databases::mongodb_upload_discard(&state.store, id);
    }
    let mut detail = std::collections::BTreeMap::new();
    let outcome = crate::audit_outcome(&res, &mut detail);
    let _ = state
        .emit_audit(
            xpanel_db::NewAuditEntry {
                actor: caller.username().to_owned(),
                action: "server.databases.services.mongodb.import".to_owned(),
                target: "database:server".to_owned(),
                detail,
                outcome,
                principal_id: Some(caller.principal_id().to_owned()),
                ip: caller.ip.clone(),
            },
            None,
        )
        .await;
    let backup = res?;
    Ok(json!({ "received": reply["received"], "complete": true, "backup": backup }))
}

/// phpMyAdmin access: the saved settings with what the host offers. A save is applied to the host
/// before the reply; a new access password leaves here only as its SHA-512-crypt hash.
async fn phpmyadmin_access(
    state: &AppState,
    caller: &CallerContext,
    body: Option<&Map<String, Value>>,
) -> Result<Value, ApiError> {
    let host = state
        .forward_agent_json(
            Some(caller),
            Method::GET,
            "/host/databases/phpmyadmin-access",
            None,
        )
        .await?;
    let Some(body) = body else {
        return state
            .store_read(
                "server.databases.phpmyadmin_access.get",
                json!({ "host": host }),
            )
            .await;
    };
    let mut body = body.clone();
    let hash = match body.get("basicAuthPassword") {
        Some(Value::String(pw))
            if (8..=1024).contains(&pw.len()) && !pw.chars().any(char::is_control) =>
        {
            Some(xpanel_os::service_password::sha512_crypt_hash(pw))
        }
        None | Some(Value::Null) => None,
        Some(_) => {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "passwords are 8 to 1024 bytes on one line",
            ));
        }
    };
    if body.contains_key("basicAuthPassword") {
        body.insert("basicAuthPassword".to_owned(), Value::Null);
    }
    state
        .store_mutate(
            caller,
            "server.databases.phpmyadmin_access.put",
            json!({ "body": Value::Object(body), "host": host, "passwordHash": hash }),
        )
        .await
}

/// The host reports the PostgreSQL service; the saved state names the accounts without a role.
async fn postgresql_view(state: &AppState, caller: &CallerContext) -> Result<Value, ApiError> {
    let mut view = state
        .forward_agent_json(
            Some(caller),
            Method::GET,
            "/host/databases/postgresql",
            None,
        )
        .await?;
    let without_role = state
        .store_read("server.databases.postgresql.without_role", json!({}))
        .await?;
    view["accountsWithoutRole"] = without_role;
    Ok(view)
}

/// The password goes to the host with its SCRAM verifier: the server stores the verifier and
/// root's `.pgpass` the password.
async fn superuser_password(
    state: &AppState,
    caller: &CallerContext,
    body: &Map<String, Value>,
) -> Result<Value, ApiError> {
    let password = body
        .get("password")
        .and_then(Value::as_str)
        .filter(|_| body.len() == 1)
        .ok_or_else(|| {
            ApiError::unchanged(ErrorCode::Validation, "exactly password is required")
        })?;
    let verifier =
        xpanel_os::pg_scram::checked_verifier(password).map_err(ApiError::from_xpanel)?;
    state
        .forward_agent_json(
            Some(caller),
            Method::POST,
            "/host/databases/postgresql/superuser-password",
            Some(json!({ "password": password, "verifier": verifier })),
        )
        .await
}

fn server_databases_agent_path(rest: &str, suffix: &str) -> String {
    match rest.strip_prefix("profiles") {
        Some(tail) if tail.is_empty() || tail.starts_with('/') => {
            format!("/host/db-profiles{tail}{suffix}")
        }
        _ => format!("/host/databases/{rest}{suffix}"),
    }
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
    if let Some(res) =
        server_databases_state(&state, &caller, &Method::GET, &rest, &Map::new()).await
    {
        return Ok(json_response(res?));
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
            &server_databases_agent_path(&rest, &suffix),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn server_databases_write(
    state: AppState,
    method: Method,
    rest: String,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        &format!("/api/server/databases/{rest}"),
        "server.databases.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    if let Some(res) = server_databases_state(&state, &caller, &method, &rest, &parsed).await {
        return Ok(json_response(res?));
    }
    let res = state
        .forward_agent_json(
            Some(&caller),
            method,
            &server_databases_agent_path(&rest, ""),
            Some(Value::Object(parsed)),
        )
        .await;
    // Host-only changes leave no saved state behind, so the audit record is written here.
    let mut detail = std::collections::BTreeMap::new();
    let outcome = crate::audit_outcome(&res, &mut detail);
    let _ = state
        .emit_audit(
            xpanel_db::NewAuditEntry {
                actor: caller.username().to_owned(),
                action: format!("server.databases.{}", rest.replace('/', ".")),
                target: "database:server".to_owned(),
                detail,
                outcome,
                principal_id: Some(caller.principal_id().to_owned()),
                ip: caller.ip.clone(),
            },
            None,
        )
        .await;
    agent_reply(&state, &caller, &headers, res?, StatusCode::OK).await
}

async fn server_databases_post(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    server_databases_write(state, Method::POST, rest, headers, meta, body).await
}

async fn server_databases_put(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    server_databases_write(state, Method::PUT, rest, headers, meta, body).await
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
    let mut res = state
        .forward_agent_json(Some(&caller), Method::GET, &agent_path, None)
        .await?;
    translate_items(&mut res, "components", "name", reader_locale(&headers));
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
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
}

async fn server_software_center_get(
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
        "/api/server/software-center",
        "server.software.read",
    )
    .await?;
    let suffix = q.map(|q| format!("?{q}")).unwrap_or_default();
    let mut res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/software-center{suffix}"),
            None,
        )
        .await?;
    translate_items(&mut res, "components", "name", reader_locale(&headers));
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
    let mut res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/host/software-center/{rest}"),
            Some(Value::Object(parsed)),
        )
        .await?;
    translate_texts(&mut res, &["message"], reader_locale(&headers));
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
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
    assert_host_tool(&rest)?;
    let suffix = q
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|s| format!("?{s}"))
        .unwrap_or_default();
    let mut res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/{rest}{suffix}"),
            None,
        )
        .await?;
    if rest == "server-restore" {
        translate_texts(&mut res, &["error"], reader_locale(&headers));
    }
    Ok(json_response(res))
}

/// The host tools this route reaches. Every other path of the host has its own route, with its
/// own checks and audit record.
fn assert_host_tool(rest: &str) -> Result<(), ApiError> {
    const TOOLS: [&str; 25] = [
        "backup-recovery",
        "daemon-profile",
        "daemons",
        "ddns",
        "ddns-settings",
        "directories",
        "frp-client",
        "frp-install",
        "frp-server",
        "frp-tunnels",
        "hooks",
        "hosts-file",
        "language-runtimes",
        "log-cleanup",
        "php-guardian",
        "ram-disks",
        "saved-commands",
        "scripts",
        "server-restore",
        "swap",
        "tasks",
        "timezone",
        "triggers",
        "watchdog",
        "watchdog-settings",
    ];
    let tool = rest.split('/').next().unwrap_or_default();
    if TOOLS.contains(&tool) {
        return Ok(());
    }
    Err(ApiError::unchanged(ErrorCode::NotFound, "not found"))
}

/// The audit action of a host tool change, with its target; the watchdog and the PHP guardian
/// audit elsewhere.
fn host_tool_audit(method: &Method, rest: &str, res: &Value) -> Option<(&'static str, String)> {
    let mut parts = rest.split('/');
    let (tool, id, verb) = (parts.next()?, parts.next(), parts.next());
    let action = match (method.as_str(), tool, id, verb) {
        ("POST", "backup-recovery", Some(step), _) => {
            let action = match step {
                "sheet" => "server.backup_recovery.shown",
                "confirm" => "server.backup_recovery.confirmed",
                _ => "server.backup_recovery.imported",
            };
            return Some((action, "server:backup-recovery".to_owned()));
        }
        ("POST", "server-restore", step, _) => {
            let action = match step {
                Some(_) => "server.restore.checked",
                None => "server.restore.started",
            };
            return Some((action, "server:restore".to_owned()));
        }
        ("PUT", "ddns-settings", None, _) => {
            return Some(("server.ddns.updated", "server:ddns".to_owned()));
        }
        ("POST", "ddns", None, _) => "server.ddns_record.created",
        ("PUT", "ddns", ..) => "server.ddns_record.updated",
        ("DELETE", "ddns", ..) => "server.ddns_record.removed",
        ("PUT", "timezone", ..) => "server.timezone.changed",
        ("PUT", "swap", ..) => "server.swap.changed",
        ("POST", "log-cleanup", ..) => "server.log_cleanup.ran",
        ("POST", "ram-disks", ..) => "server.ram_disk.created",
        ("DELETE", "ram-disks", ..) => "server.ram_disk.removed",
        ("POST", "hosts-file", ..) => "server.hosts_entry.created",
        ("PUT", "hosts-file", ..) => "server.hosts_entry.updated",
        ("DELETE", "hosts-file", ..) => "server.hosts_entry.removed",
        ("PUT", "daemon-profile", ..) => "server.daemon_profile.updated",
        ("POST", "daemons", None, _) => "server.daemon.created",
        ("POST", "daemons", ..) => "server.daemon.action",
        ("PUT", "daemons", ..) => "server.daemon.updated",
        ("DELETE", "daemons", ..) => "server.daemon.removed",
        ("PUT", "frp-client", ..) => "server.frp_client.updated",
        ("PUT", "frp-server", ..) => "server.frp_server.updated",
        ("POST", "frp-install", ..) => "server.frp.installed",
        ("POST", "language-runtimes", ..) => {
            let version = rest.trim_start_matches("language-runtimes/");
            return Some(("server.language_runtime.installed", version.to_owned()));
        }
        ("DELETE", "language-runtimes", ..) => {
            let version = rest.trim_start_matches("language-runtimes/");
            return Some(("server.language_runtime.removed", version.to_owned()));
        }
        ("POST", "frp-tunnels", ..) => "server.frp_tunnel.created",
        ("PUT", "frp-tunnels", ..) => "server.frp_tunnel.updated",
        ("DELETE", "frp-tunnels", ..) => "server.frp_tunnel.removed",
        ("POST", "hooks", None, _) => "server.hook.created",
        ("POST", "hooks", _, Some("rotate")) => "server.hook.rotated",
        ("DELETE", "hooks", ..) => "server.hook.removed",
        ("POST", "saved-commands", ..) => "server.saved_command.created",
        ("PUT", "saved-commands", ..) => "server.saved_command.updated",
        ("DELETE", "saved-commands", ..) => "server.saved_command.removed",
        ("POST", "scripts" | "tasks", _, Some("run")) => "server.task.run_requested",
        ("DELETE", "scripts" | "tasks", _, Some("log")) => "server.task.log_cleared",
        ("POST", "scripts", ..) => "server.script.created",
        ("PUT", "scripts", ..) => "server.script.updated",
        ("DELETE", "scripts", ..) => "server.script.removed",
        ("POST", "tasks", ..) => "server.task.created",
        ("PUT", "tasks", ..) => "server.task.updated",
        ("DELETE", "tasks", ..) => "server.task.removed",
        ("POST", "triggers", ..) => "server.trigger.created",
        ("PUT", "triggers", ..) => "server.trigger.updated",
        ("DELETE", "triggers", ..) => "server.trigger.removed",
        _ => return None,
    };
    if tool == "ddns" && id == Some("check") {
        return None;
    }
    let id = id.or_else(|| res.get("id").and_then(Value::as_str));
    let kind = action.split('.').nth(1)?;
    let target = id.map_or_else(|| "server".to_owned(), |id| format!("{kind}:{id}"));
    Some((action, target))
}

async fn server_host_tools_write(
    state: AppState,
    method: Method,
    rest: String,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        &format!("/api/server/host-tools/{rest}"),
        "server.host_tools.write",
    )
    .await?;
    assert_host_tool(&rest)?;
    let parsed = if body.iter().all(u8::is_ascii_whitespace) {
        Map::new()
    } else {
        parse_json_object(&body)?
    };
    let res = state
        .forward_agent_json(
            Some(&caller),
            method.clone(),
            &format!("/host/{rest}"),
            Some(Value::Object(parsed)),
        )
        .await;
    let answer = res.as_ref().unwrap_or(&Value::Null);
    if let Some((action, target)) = host_tool_audit(&method, &rest, answer) {
        let mut detail = std::collections::BTreeMap::new();
        let outcome = crate::audit_outcome(&res, &mut detail);
        let _ = state
            .emit_audit(
                xpanel_db::NewAuditEntry {
                    actor: caller.username().to_owned(),
                    action: action.to_owned(),
                    target,
                    detail,
                    outcome,
                    principal_id: Some(caller.principal_id().to_owned()),
                    ip: caller.ip.clone(),
                },
                None,
            )
            .await;
    }
    agent_reply(&state, &caller, &headers, res?, StatusCode::OK).await
}

async fn server_host_tools_post(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    server_host_tools_write(state, Method::POST, rest, headers, meta, body).await
}

async fn server_host_tools_put(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    server_host_tools_write(state, Method::PUT, rest, headers, meta, body).await
}

async fn server_host_tools_delete(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    server_host_tools_write(state, Method::DELETE, rest, headers, meta, body).await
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
        let query = ensure_allowed_single_query(
            q.as_deref(),
            &["window"],
            crate::workspace_views::performance::WINDOW_ERROR,
        )?;
        let res = state
            .db_op(Some(&caller), "metrics.host_performance", json!(query))
            .await?;
        return Ok(json_response(res));
    }
    let suffix = q
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|s| format!("?{s}"))
        .unwrap_or_default();
    let mut res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/monitoring/{rest}{suffix}"),
            None,
        )
        .await?;
    translate_texts(
        &mut res,
        &["reason", "description"],
        reader_locale(&headers),
    );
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
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
}

/// The agent's background schedulers: last run, next run, outcome and last error of each.
async fn server_schedulers_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/schedulers",
        "server.monitoring.read",
    )
    .await?;
    let res = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/schedulers", None)
        .await?;
    Ok(json_response(res))
}

/// Alerting for root and resellers: each acts on its own scope, which the agent takes from the
/// caller; root alone saves rules and evaluates now.
async fn alerting(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    method: Method,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_or_reseller(&state, &headers, meta.as_deref()).await?;
    let scope = caller.is_reseller().then(|| AuditScope {
        account_id: None,
        reseller_id: Some(caller.principal_id().to_owned()),
    });
    let mut reply = crate::alerting::forward(&state, &caller, method, &rest, &body, scope).await?;
    translate_texts(&mut reply, &["evidence"], reader_locale(&headers));
    Ok(json_response(reply))
}

async fn server_nodes_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/nodes",
        "server.nodes.read",
    )
    .await?;
    Ok(json_response(crate::server_nodes::read_view(&state)?))
}

/// Creating a link code, linking and verifying: each talks to the peer over the pinned channel.
async fn server_nodes_post(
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
        &format!("/api/server/nodes/{id}"),
        "server.nodes.write",
    )
    .await?;
    let parsed = Value::Object(parse_json_object(&body)?);
    let res = match id.as_str() {
        "invitations" => {
            let v = crate::server_nodes::invite(&state, &caller, &parsed).await?;
            return Ok(json_status(v, StatusCode::CREATED));
        }
        "link" => {
            let v = crate::server_nodes::link(&state, &caller, &parsed).await?;
            return Ok(json_status(v, StatusCode::CREATED));
        }
        "verify" => crate::server_nodes::verify(&state, &caller, &parsed).await?,
        _ => {
            return Err(ApiError::unchanged(
                ErrorCode::NotFound,
                "unknown node route",
            ));
        }
    };
    Ok(json_response(res))
}

fn node_path_id(id: &str) -> Result<(), ApiError> {
    if crate::server_nodes::is_node_id(id) {
        Ok(())
    } else {
        Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "the node is not linked",
        ))
    }
}

async fn server_nodes_patch(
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
        &format!("/api/server/nodes/{id}"),
        "server.nodes.write",
    )
    .await?;
    node_path_id(&id)?;
    let parsed = Value::Object(parse_json_object(&body)?);
    Ok(json_response(
        crate::server_nodes::patch(&state, &caller, &id, &parsed).await?,
    ))
}

async fn standby_root(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: Method,
    path: &str,
) -> Result<CallerContext, ApiError> {
    let action = if method == Method::GET {
        "server.standby.read"
    } else {
        "server.standby.write"
    };
    require_root_admin(state, headers, meta.as_deref(), &method, path, action).await
}

/// The standby set-up of this server and its copies.
async fn standby_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    standby_root(&state, &headers, meta, Method::GET, "/api/server/standby").await?;
    let mut view = crate::standby::view(&state)?;
    let texts = ["error", "lastError", "differs"];
    translate_texts(&mut view, &texts, reader_locale(&headers));
    Ok(json_response(view))
}

async fn standby_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = standby_root(&state, &headers, meta, Method::PUT, "/api/server/standby").await?;
    let parsed = Value::Object(parse_json_object(&body)?);
    let mut saved = crate::standby::save(&state, &caller, &parsed).await?;
    translate_texts(&mut saved, &["error", "lastError"], reader_locale(&headers));
    Ok(json_response(saved))
}

async fn standby_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = standby_root(
        &state,
        &headers,
        meta,
        Method::DELETE,
        "/api/server/standby",
    )
    .await?;
    let started = crate::standby::stop(&state, &caller)?;
    Ok(json_status(started, StatusCode::ACCEPTED))
}

async fn standby_sync(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = standby_root(
        &state,
        &headers,
        meta,
        Method::POST,
        "/api/server/standby/sync",
    )
    .await?;
    let started = crate::standby::sync(&state, &caller)?;
    Ok(json_status(started, StatusCode::ACCEPTED))
}

async fn standby_switch_plan(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    standby_root(
        &state,
        &headers,
        meta,
        Method::GET,
        "/api/server/standby/switch",
    )
    .await?;
    Ok(json_response(crate::standby::switch_plan(&state).await?))
}

async fn standby_switch(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = standby_root(
        &state,
        &headers,
        meta,
        Method::POST,
        "/api/server/standby/switch",
    )
    .await?;
    let parsed = Value::Object(parse_json_object(&body)?);
    let started = crate::standby::switch(&state, &caller, &parsed).await?;
    Ok(json_status(started, StatusCode::ACCEPTED))
}

async fn standby_return_plan(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    standby_root(
        &state,
        &headers,
        meta,
        Method::GET,
        "/api/server/standby/return",
    )
    .await?;
    Ok(json_response(crate::standby::return_plan(&state).await?))
}

async fn standby_return(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = standby_root(
        &state,
        &headers,
        meta,
        Method::POST,
        "/api/server/standby/return",
    )
    .await?;
    let parsed = Value::Object(parse_json_object(&body)?);
    let started = crate::standby::go_back(&state, &caller, &parsed).await?;
    Ok(json_status(started, StatusCode::ACCEPTED))
}

/// Lets a linked node read this server's accounts for a transfer, for a window or until revoked.
async fn server_nodes_grant_post(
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
        &format!("/api/server/nodes/{id}/migration-grant"),
        "server.nodes.write",
    )
    .await?;
    node_path_id(&id)?;
    let parsed = Value::Object(parse_json_object(&body)?);
    Ok(json_response(
        crate::migration_grants::grant(&state, &caller, &id, &parsed).await?,
    ))
}

/// Revokes the migration grant of a linked node.
async fn server_nodes_grant_delete(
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
        &format!("/api/server/nodes/{id}/migration-grant"),
        "server.nodes.write",
    )
    .await?;
    node_path_id(&id)?;
    Ok(json_response(
        crate::migration_grants::withdraw(&state, &caller, &id).await?,
    ))
}

/// Unlinks a node: the peer is told first, or `force` unlinks without it.
async fn server_nodes_delete(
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
        &Method::DELETE,
        &format!("/api/server/nodes/{id}"),
        "server.nodes.write",
    )
    .await?;
    node_path_id(&id)?;
    let parsed = Value::Object(parse_json_object(&body)?);
    Ok(json_response(
        crate::server_nodes::unlink(&state, &caller, &id, &parsed).await?,
    ))
}

/// Calls from a linked node, authenticated by the link token alone (scope `nodes`).
async fn server_nodes_peer(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    method: Method,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        &format!("/api/server/nodes/peer/{rest}"),
        "server.nodes.peer",
    )
    .await?;
    if body.len() > 2 * 1024 * 1024 + 4096 {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "the request body is too large",
        ));
    }
    let parsed = Value::Object(parse_json_object(&body)?);
    Ok(json_response(
        crate::server_nodes::peer(&state, &caller, &rest, &method, &parsed).await?,
    ))
}

async fn server_cluster_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/cluster",
        "server.cluster.read",
    )
    .await?;
    Ok(json_response(
        crate::config_cluster::view(&state.store).map_err(ApiError::from_xpanel)?,
    ))
}

/// `versions` (create), `versions/{n}/push` and `versions/{n}/rollback`.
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
    let parsed = Value::Object(parse_json_object(&body)?);
    let parts: Vec<&str> = rest.split('/').collect();
    let number = |n: &str| {
        n.parse::<u64>()
            .ok()
            .filter(|v| (1..=999_999_999).contains(v) && !n.starts_with('0'))
            .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "cluster version not found"))
    };
    match parts.as_slice() {
        ["versions"] => {
            let v = crate::config_cluster::create_version(&state, &caller, &parsed).await?;
            Ok(json_status(v, StatusCode::CREATED))
        }
        ["versions", n, "push"] => {
            let v = crate::config_cluster::push(&state, &caller, number(n)?, &parsed).await?;
            Ok(json_status(v, StatusCode::ACCEPTED))
        }
        ["versions", n, "rollback"] => Ok(json_response(
            crate::config_cluster::rollback_member(&state, &caller, number(n)?, &parsed).await?,
        )),
        _ => Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "unknown cluster route",
        )),
    }
}

/// `members`: the linked nodes that receive pushes.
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
    if rest != "members" {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "unknown cluster route",
        ));
    }
    let parsed = Value::Object(parse_json_object(&body)?);
    Ok(json_response(
        crate::config_cluster::put_members(&state, &caller, &parsed).await?,
    ))
}

async fn server_dns_cluster_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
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
    Ok(json_response(
        dns_cluster_observed(&state, &caller, res).await,
    ))
}

/// The saved view with what the host agent observed; an agent that does not answer leaves
/// `observation: unavailable`.
async fn dns_cluster_observed(state: &AppState, caller: &CallerContext, view: Value) -> Value {
    let host = state
        .forward_agent_json(Some(caller), Method::GET, "/host/dns-cluster", None)
        .await
        .ok();
    crate::dns_cluster::with_runtime(view, host.as_ref())
}

/// A saved member with its token unsealed, in the shape the host agent takes; for one request.
fn dns_cluster_wire(state: &AppState, member: &Value) -> Result<Value, ApiError> {
    let sealed = member["tokenSealed"].as_str().unwrap_or("");
    let mut wire = member.clone();
    if let Some(o) = wire.as_object_mut() {
        o.remove("tokenSealed");
        o.remove("createdAt");
        o.insert(
            "token".into(),
            json!(crate::dns_cluster::unseal_token(
                sealed,
                state.server_secret()
            )?),
        );
    }
    Ok(wire)
}

async fn dns_cluster_saved(state: &AppState) -> Result<crate::dns_cluster::Saved, ApiError> {
    let store = state.store.clone();
    tokio::task::spawn_blocking(move || crate::dns_cluster::saved(&store))
        .await
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "store read failed"))?
        .map_err(ApiError::from_xpanel)
}

async fn dns_cluster_audit(state: &AppState, caller: &CallerContext, action: &str, detail: Value) {
    let _ = state
        .emit_audit(
            xpanel_db::NewAuditEntry {
                actor: caller.username().to_owned(),
                action: format!("server.dns_cluster.{action}"),
                target: "dns:cluster".to_owned(),
                detail: detail
                    .as_object()
                    .map(|o| o.clone().into_iter().collect())
                    .unwrap_or_default(),
                outcome: xpanel_core::AuditOutcome::Ok,
                principal_id: Some(caller.principal_id().to_owned()),
                ip: caller.ip.clone(),
            },
            None,
        )
        .await;
}

async fn dns_cluster_root(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
    method: &Method,
    path: &str,
) -> Result<CallerContext, ApiError> {
    require_root_admin(
        state,
        headers,
        meta,
        method,
        path,
        "server.dns_cluster.write",
    )
    .await
}

async fn server_dns_cluster_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = dns_cluster_root(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/server/dns-cluster",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "server.dns_cluster.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn server_dns_cluster_inbound_issue(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = dns_cluster_root(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/dns-cluster/inbound",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.dns_cluster.inbound.issue",
            Value::Object(parsed),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_dns_cluster_inbound_revoke(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = dns_cluster_root(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/server/dns-cluster/inbound/{name}"),
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.dns_cluster.inbound.revoke",
            json!({ "name": name, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

/// Proves the member's address, pin and token through the host agent, then saves it with the
/// token sealed. Nothing is saved when the member does not answer as itself.
async fn server_dns_cluster_member_add(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = dns_cluster_root(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/dns-cluster/members",
    )
    .await?;
    let parsed = Value::Object(parse_json_object(&body)?);
    let member = crate::dns_cluster::new_member(&parsed).map_err(ApiError::from_xpanel)?;
    state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/dns-cluster/hello",
            Some(json!({ "member": member })),
        )
        .await?;
    let sealed = crate::dns_cluster::seal_token(
        member["token"].as_str().unwrap_or(""),
        state.server_secret(),
    )?;
    let res = state
        .store_mutate(
            &caller,
            "server.dns_cluster.member.add",
            json!({
                "name": member["name"], "address": member["address"], "port": member["port"],
                "pin": member["pin"], "role": member["role"], "tokenSealed": sealed,
                "expectedRevision": parsed["expectedRevision"],
            }),
        )
        .await?;
    Ok(json_response(
        dns_cluster_observed(&state, &caller, res).await,
    ))
}

/// A role change is saved; a new pin or token is proved through the host agent first, so it
/// never replaces one that works with one that does not.
async fn server_dns_cluster_member_update(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = dns_cluster_root(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        &format!("/api/server/dns-cluster/members/{name}"),
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let keys = ["role", "pin", "token", "expectedRevision"];
    if parsed.len() != keys.len() || !keys.iter().all(|k| parsed.contains_key(*k)) {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "unsupported request fields",
        ));
    }
    let mut sealed = Value::Null;
    if !parsed["pin"].is_null() || !parsed["token"].is_null() {
        let saved = dns_cluster_saved(&state).await?;
        let mut wire = dns_cluster_wire(
            &state,
            &crate::dns_cluster::saved_member(&saved, &name).map_err(ApiError::from_xpanel)?,
        )?;
        if !parsed["pin"].is_null() {
            wire["pin"] = json!(
                xpanel_os::dns_cluster::member_pin(&parsed["pin"])
                    .map_err(ApiError::from_xpanel)?
            );
        }
        if !parsed["token"].is_null() {
            let token = xpanel_os::dns_cluster::member_token(&parsed["token"])
                .map_err(ApiError::from_xpanel)?;
            sealed = json!(crate::dns_cluster::seal_token(
                &token,
                state.server_secret()
            )?);
            wire["token"] = json!(token);
        }
        state
            .forward_agent_json(
                Some(&caller),
                Method::POST,
                "/host/dns-cluster/hello",
                Some(json!({ "member": wire })),
            )
            .await?;
    }
    let res = state
        .store_mutate(
            &caller,
            "server.dns_cluster.member.update",
            json!({ "name": name, "body": {
                "role": parsed["role"], "pin": parsed["pin"], "tokenSealed": sealed,
                "expectedRevision": parsed["expectedRevision"],
            } }),
        )
        .await?;
    Ok(json_response(
        dns_cluster_observed(&state, &caller, res).await,
    ))
}

async fn server_dns_cluster_member_remove(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = dns_cluster_root(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/server/dns-cluster/members/{name}"),
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.dns_cluster.member.remove",
            json!({ "name": name, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

/// Clears a member's failures (an automatically disabled member runs again) and checks it once
/// over its pinned channel, so the page shows its state now.
async fn server_dns_cluster_member_reset(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = dns_cluster_root(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/server/dns-cluster/members/{name}/reset"),
    )
    .await?;
    let saved = dns_cluster_saved(&state).await?;
    let member = crate::dns_cluster::saved_member(&saved, &name).map_err(ApiError::from_xpanel)?;
    let out = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/dns-cluster/reset",
            Some(json!({ "member": dns_cluster_wire(&state, &member)?, "failureThreshold": saved.threshold })),
        )
        .await?;
    dns_cluster_audit(
        &state,
        &caller,
        "member_reset",
        json!({ "member": member["name"], "state": out["state"] }),
    )
    .await;
    let res = state
        .store_read("server.dns_cluster.get", json!({}))
        .await?;
    Ok(json_response(
        dns_cluster_observed(&state, &caller, res).await,
    ))
}

/// Pushes this server's zones to the members, or pulls theirs here, through the host agent with
/// the members' tokens unsealed for this request. Answers what each member did.
async fn server_dns_cluster_sync(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = dns_cluster_root(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/dns-cluster/sync",
    )
    .await?;
    let parsed = Value::Object(parse_json_object(&body)?);
    let (mut request, member) =
        crate::dns_cluster::sync_request(&parsed).map_err(ApiError::from_xpanel)?;
    let saved = dns_cluster_saved(&state).await?;
    if !saved.enabled {
        let mut err = ApiError::unchanged(
            ErrorCode::PreconditionFailed,
            "DNS clustering is turned off",
        );
        err.detail
            .insert("reason".into(), json!("cluster_disabled"));
        return Err(err);
    }
    let chosen = match &member {
        Some(n) => {
            vec![crate::dns_cluster::saved_member(&saved, n).map_err(ApiError::from_xpanel)?]
        }
        None => saved.members.clone(),
    };
    let wire = chosen
        .iter()
        .map(|m| dns_cluster_wire(&state, m))
        .collect::<Result<Vec<_>, _>>()?;
    request["members"] = json!(wire);
    request["failureThreshold"] = json!(saved.threshold);
    let out = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/dns-cluster/sync",
            Some(request.clone()),
        )
        .await?;
    dns_cluster_audit(
        &state,
        &caller,
        "synced",
        json!({ "mode": request["mode"], "zone": request["zone"], "member": member, "forced": request["force"] }),
    )
    .await;
    Ok(json_response(out))
}

/// The agent takes this many zones over in one pass.
const TAKE_OVER_ZONES: usize = 64;

/// Has every member of the DNS cluster take `zones` from this server, whichever server it had them
/// from. Answers the members that did not take them all, by name.
pub(crate) async fn take_over_zones(
    state: &AppState,
    caller: &CallerContext,
    zones: &[String],
) -> Vec<String> {
    let mut left = std::collections::BTreeSet::new();
    let pushed: Result<(), ApiError> = async {
        let saved = dns_cluster_saved(state).await?;
        if !saved.enabled {
            return Ok(());
        }
        left = saved
            .members
            .iter()
            .filter_map(|m| m["name"].as_str().map(str::to_owned))
            .collect();
        let wire = saved
            .members
            .iter()
            .map(|m| dns_cluster_wire(state, m))
            .collect::<Result<Vec<_>, _>>()?;
        let mut missed = std::collections::BTreeSet::new();
        for part in zones.chunks(TAKE_OVER_ZONES) {
            let request = json!({
                "mode": "push", "zone": null, "includeMissing": true, "force": false, "all": true,
                "takeOver": part, "members": wire, "failureThreshold": saved.threshold,
            });
            let out = state
                .forward_agent_json(
                    Some(caller),
                    Method::POST,
                    "/host/dns-cluster/sync",
                    Some(request),
                )
                .await?;
            for m in out["members"].as_array().into_iter().flatten() {
                let taken = |c: &Value| c["reason"] == "owned_locally";
                let conflicts = m["conflicts"].as_array();
                // The server the zones came from has its own, already changed by the switch.
                let whole = m["failure"].is_null()
                    && m["skipped"].is_null()
                    && conflicts.into_iter().flatten().all(taken)
                    && m["withheld"].as_array().is_none_or(Vec::is_empty);
                if !whole {
                    missed.extend(m["member"].as_str().map(str::to_owned));
                }
            }
        }
        left = missed;
        Ok(())
    }
    .await;
    if let Err(e) = pushed {
        tracing::warn!("the DNS cluster did not take the zones over: {}", e.message);
    }
    left.into_iter().collect()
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
    let parsed = Value::Object(parse_json_object(&body)?);
    let res = match rest.as_str() {
        "ttl/preview" => {
            state
                .store_read("server.dns_tools.ttl_preview", json!({ "body": parsed }))
                .await?
        }
        "ttl/apply" => {
            state
                .store_mutate(
                    &caller,
                    "server.dns_tools.ttl_apply",
                    json!({ "body": parsed }),
                )
                .await?
        }
        _ => return Err(ApiError::unchanged(ErrorCode::NotFound, "unknown DNS tool")),
    };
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
    let res = match action.as_str() {
        "cleanup" => {
            state
                .forward_agent_json(Some(&caller), Method::GET, "/host/dns-ops/cleanup", None)
                .await?
        }
        "mail-auth" => {
            state
                .store_read("server.dns_ops.mail_auth.get", json!({}))
                .await?
        }
        _ => {
            return Err(ApiError::unchanged(
                ErrorCode::NotFound,
                "unknown DNS operation",
            ));
        }
    };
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
    let parsed = Value::Object(parse_json_object(&body)?);
    let res = match action.as_str() {
        "hostname-a-record" => {
            let mut res = state
                .store_mutate(
                    &caller,
                    "server.dns_ops.hostname_record",
                    json!({ "body": parsed }),
                )
                .await?;
            // The saved record is applied; the local listener must now answer with it.
            let host = res["hostname"].as_str().unwrap_or_default().to_owned();
            let answer = state
                .forward_agent_json(
                    Some(&caller),
                    Method::GET,
                    &format!("/host/dns-ops/lookup?name={host}"),
                    None,
                )
                .await
                .ok();
            res["verified"] = json!(answer.and_then(|a| {
                a["addresses"]
                    .as_array()
                    .map(|l| l.iter().any(|v| *v == res["ip"]))
            }));
            res
        }
        "cleanup" => {
            let res = state
                .forward_agent_json(
                    Some(&caller),
                    Method::POST,
                    "/host/dns-ops/cleanup",
                    Some(json!({})),
                )
                .await?;
            let _ = state
                .emit_audit(
                    xpanel_db::NewAuditEntry {
                        actor: caller.username().to_owned(),
                        action: "server.dns_cleanup.done".to_owned(),
                        target: "server:dns".to_owned(),
                        detail: [("cleaned".to_owned(), res["cleaned"].clone())].into(),
                        outcome: xpanel_core::AuditOutcome::Ok,
                        principal_id: Some(caller.principal_id().to_owned()),
                        ip: caller.ip.clone(),
                    },
                    None,
                )
                .await;
            res
        }
        "mail-auth" => {
            state
                .store_mutate(&caller, "server.dns_ops.mail_auth", json!({}))
                .await?
        }
        _ => {
            return Err(ApiError::unchanged(
                ErrorCode::NotFound,
                "unknown DNS operation",
            ));
        }
    };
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
    reject_flood_alias(&rest)?;
    let suffix = q.map(|s| format!("?{s}")).unwrap_or_default();
    let mut res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/security-tools/{rest}{suffix}"),
            None,
        )
        .await?;
    // What each isolation check expects and found.
    translate_texts(&mut res, &["expected", "observed"], reader_locale(&headers));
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
    reject_flood_alias(&rest)?;
    let parsed = parse_json_object(&body)?;
    let res = host_change(
        &state,
        &caller,
        Method::POST,
        &format!("/host/security-tools/{rest}"),
        Value::Object(parsed),
        &security_tools_action(&rest),
    )
    .await?;
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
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
    reject_flood_alias(&rest)?;
    let parsed = parse_json_object(&body)?;
    // The agent owns the security tool policies; it checks the revision and saves them.
    let res = host_change(
        &state,
        &caller,
        Method::PUT,
        &format!("/host/security-tools/{rest}"),
        Value::Object(parsed),
        &security_tools_action(&rest),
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
    if let Some(log) = rest.strip_prefix("raw/") {
        let res = state
            .forward_agent_raw(
                Some(&caller),
                Method::GET,
                &format!("/host/logs/{rest}{suffix}"),
                None,
                None,
            )
            .await?;
        // `raw/<server>` lists; `raw/<server>/<file>` is a download.
        if log.contains('/') && res.status().is_success() {
            let _ = state
                .emit_audit(
                    xpanel_db::NewAuditEntry {
                        actor: caller.username().to_owned(),
                        action: "server.logs.raw.downloaded".to_owned(),
                        target: format!("log:{log}"),
                        detail: Default::default(),
                        outcome: xpanel_core::AuditOutcome::Ok,
                        principal_id: Some(caller.principal_id().to_owned()),
                        ip: caller.ip.clone(),
                    },
                    None,
                )
                .await;
        }
        return Ok(res);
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

/// `save` and `reset` change one event's templates; `preview` fills one with sample values;
/// `test` sends that preview to the server's administrator address through the local MTA.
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
    if body.len() > 64 * 1024 {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "the request body is too large",
        ));
    }
    let parsed = Value::Object(parse_json_object(&body)?);
    if matches!(action.as_str(), "save" | "reset") {
        let res = state
            .store_mutate(
                &caller,
                &format!("server.notification_templates.{action}"),
                parsed,
            )
            .await?;
        return Ok(json_response(res));
    }
    let rendered = state
        .store_read("server.notification_templates.preview", parsed)
        .await?;
    if action == "preview" {
        return Ok(json_response(rendered));
    }
    let sent = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/notifications/admin-mail",
            Some(json!({ "subject": rendered["subject"], "text": rendered["body"] })),
        )
        .await?;
    let mut detail = Map::new();
    detail.insert("locale".to_owned(), rendered["locale"].clone());
    state
        .emit_audit(
            xpanel_db::NewAuditEntry {
                actor: caller.username().to_owned(),
                action: "server.notification-templates.tested".to_owned(),
                target: format!(
                    "notification:{}",
                    rendered["event"].as_str().unwrap_or_default()
                ),
                detail: detail.into_iter().collect(),
                outcome: xpanel_core::AuditOutcome::Ok,
                principal_id: Some(caller.principal_id().to_owned()),
                ip: caller.ip.clone(),
            },
            None,
        )
        .await?;
    Ok(json_response(json!({
        "event": rendered["event"],
        "locale": rendered["locale"],
        "sentTo": sent["sentTo"],
    })))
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
    // A unit action names the unit; a reboot names none.
    let parsed = parse_json_object(&body)?;
    let mut keys: Vec<&str> = parsed.keys().map(String::as_str).collect();
    keys.sort_unstable();
    let shape_ok = match parsed.get("action").and_then(Value::as_str) {
        Some("reboot") => keys == ["action", "expectedRevision"],
        Some(_) => keys == ["action", "expectedRevision", "unit"],
        None => false,
    };
    if !shape_ok {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "a service action takes action, unit and expectedRevision; a reboot takes action and expectedRevision",
        ));
    }
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/service-manager/action",
            Some(Value::Object(parsed)),
        )
        .await?;
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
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
    let mut res = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/web-stack", None)
        .await?;
    translate_texts(&mut res, &["summary"], reader_locale(&headers));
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
    let mut res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/host/web-stack/{action}"),
            Some(Value::Object(parsed)),
        )
        .await?;
    translate_texts(
        &mut res,
        &["summary", "blockers", "warnings"],
        reader_locale(&headers),
    );
    if action == "apply" {
        let _ = state
            .emit_audit(
                xpanel_db::NewAuditEntry {
                    actor: caller.username().to_owned(),
                    action: "server.web_stack.applied".to_owned(),
                    target: format!(
                        "web-stack:{}",
                        res["preview"]["selection"]["profileId"]
                            .as_str()
                            .unwrap_or("custom")
                    ),
                    detail: [
                        ("job".to_owned(), res["job"]["id"].clone()),
                        ("packages".to_owned(), res["preview"]["packages"].clone()),
                    ]
                    .into_iter()
                    .collect(),
                    outcome: xpanel_core::AuditOutcome::Ok,
                    principal_id: Some(caller.principal_id().to_owned()),
                    ip: caller.ip.clone(),
                },
                None,
            )
            .await;
    }
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
}

async fn server_composer_get(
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
        "/api/server/composer",
        "server.composer.read",
    )
    .await?;
    // Only the one saved-site selector the agent accepts; it refuses anything else.
    let suffix = q.map(|s| format!("?{s}")).unwrap_or_default();
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/composer{suffix}"),
            None,
        )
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
    let parsed = Value::Object(parse_json_object(&body)?);
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/host/composer/jobs/{action}"),
            Some(parsed.clone()),
        )
        .await;
    // A preview runs nothing, and a request for a site that does not exist concerns no account.
    if action == "apply"
        && let Some(id) = parsed["domainId"].as_str()
        && let Ok(Some(site)) = state.store.get_domain_by_id(id)
        && let Ok(Some(account)) = state.store.get_account_by_id(&site.account_id)
    {
        let account = account.into();
        crate::routes::xpanel::composer_audit(&state, &caller, &account, &parsed, &res).await;
    }
    agent_reply(&state, &caller, &headers, res?, StatusCode::OK).await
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
    let params = json!({ "path": rest, "body": parsed });
    // A preview saves nothing, so it is a read.
    let res = if rest.ends_with("/preview") {
        state
            .store_read("server.default_index.preview", params)
            .await?
    } else {
        state
            .store_mutate(&caller, "server.default_index.post", params)
            .await?
    };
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
    let mut res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/repair/{action}"),
            None,
        )
        .await?;
    translate_items(&mut res, "diagnostics", "cause", reader_locale(&headers));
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
    let path = format!("/host/repair/{action}");
    let body = Value::Object(parsed);
    let res = match action.as_str() {
        // It only reads what a repair would do.
        "preview" => {
            state
                .forward_agent_json(Some(&caller), Method::POST, &path, Some(body))
                .await?
        }
        _ => {
            let audited = format!("server.repair.{action}");
            host_change(&state, &caller, Method::POST, &path, body, &audited).await?
        }
    };
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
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
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/trusted-proxies",
        "server.trusted_proxies.read",
    )
    .await?;
    let res = crate::server_network::trusted_view(&state, &caller).await?;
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
    let client_ip =
        state.extract_client_ip_with_meta(&headers, meta.as_deref().and_then(|m| m.remote_addr));
    let res = crate::server_network::mutate(
        &state,
        &caller,
        "server.trusted_proxies.put",
        Value::Object(parsed),
        client_ip.as_deref(),
    )
    .await?;
    Ok(json_response(res))
}

async fn server_trusted_proxies_sub_get(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/trusted-proxies/{rest}"),
        "server.trusted_proxies.read",
    )
    .await?;
    Err(ApiError::unchanged(ErrorCode::NotFound, "not found"))
}

async fn server_trusted_proxies_sub_post(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if rest != "apply" {
        return Err(ApiError::unchanged(ErrorCode::NotFound, "action not found"));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/trusted-proxies/apply",
        "server.trusted_proxies.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let client_ip =
        state.extract_client_ip_with_meta(&headers, meta.as_deref().and_then(|m| m.remote_addr));
    let res = crate::server_network::mutate(
        &state,
        &caller,
        "server.trusted_proxies.apply",
        Value::Object(parsed),
        client_ip.as_deref(),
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
    let client_ip =
        state.extract_client_ip_with_meta(&headers, meta.as_deref().and_then(|m| m.remote_addr));
    let res = crate::server_network::mutate(
        &state,
        &caller,
        "server.remote_service_ips.put",
        Value::Object(parsed),
        client_ip.as_deref(),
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
    let id = parsed
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| {
            parsed.len() == 1
                && id.len() == 20
                && id.starts_with("whk_")
                && id[4..]
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
        .ok_or_else(|| {
            ApiError::unchanged(ErrorCode::Validation, "a webhook endpoint id is required")
        })?
        .to_owned();
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/integrations/test",
            Some(json!({ "id": id })),
        )
        .await;
    audit_outbound_test(
        &state,
        &caller,
        "server.integrations.tested",
        format!("webhook:{id}"),
        &res,
    )
    .await;
    Ok(json_response(res?))
}

async fn server_file_sharing_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/file-sharing",
        "server.file_sharing.read",
    )
    .await?;
    let mut res = state
        .store_read("server.file_sharing.get", json!({}))
        .await?;
    // The kernel export table decides which applied shares are active; an unreadable host is said so.
    let observed = match state
        .forward_agent_json(Some(&caller), Method::GET, "/host/file-sharing", None)
        .await
    {
        Ok(host) => host.get("observed").cloned().unwrap_or(Value::Null),
        Err(_) => Value::Null,
    };
    res["observed"] = if observed.is_object() {
        observed
    } else {
        json!({
            "state": "unavailable",
            "managedPresent": false,
            "shares": [],
            "foreignExports": [],
            "reason": "nfs_observation_unverified",
        })
    };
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
    let host = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/file-sharing", None)
        .await?;
    if host.get("installed") != Some(&Value::Bool(true)) {
        let mut err = ApiError::unchanged(
            ErrorCode::EngineUnavailable,
            "the NFS server (exportfs) is not installed on this host; saved shares have not changed active exports",
        );
        err.detail.insert("reason".to_owned(), json!("host_gated"));
        return Err(err);
    }
    let applied = state
        .store_mutate(&caller, "server.file_sharing.apply", Value::Object(parsed))
        .await?;
    let active = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/file-sharing", None)
        .await?;
    Ok(json_response(json!({
        "active": active.get("observed").cloned().unwrap_or(Value::Null),
        "appliedRevision": applied.get("appliedRevision").cloned().unwrap_or(Value::Null),
    })))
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
    let file = parsed
        .get("path")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    let outside = || {
        ApiError::unchanged(
            ErrorCode::Validation,
            "shared path must belong to a hosting account home directory",
        )
    };
    let holds = |a: &Account| {
        let home = a.home.trim_end_matches('/');
        !home.is_empty()
            && file
                .strip_prefix(home)
                .is_some_and(|rest| rest.starts_with('/'))
    };
    let acct = match acct {
        Some(own) => Some(own).filter(holds),
        None => {
            let store = state.store.clone();
            tokio::task::spawn_blocking(move || store.list_stored_accounts(None))
                .await
                .map_err(|_| {
                    ApiError::unchanged(ErrorCode::ServiceUnavailable, "state read failed")
                })??
                .iter()
                .map(Account::from)
                .find(holds)
        }
    }
    .ok_or_else(outside)?;
    // The agent opens the file as a download will, so a link is never made for one that cannot be.
    let shared = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/shared-file", acct.username),
            Some(json!({ "path": file })),
        )
        .await?;
    let mut res = state
        .store_mutate(
            &caller,
            "server.file_sharing.links.create",
            json!({
                "caller": caller,
                "accountId": acct.id,
                "username": acct.username,
                "_shared": shared,
                "body": parsed,
            }),
        )
        .await?;
    // The link opens on xPanel, wherever it was made.
    if let (Some(origin), Some(path)) =
        (state.panel_origin(EntryPoint::Xpanel), res["path"].as_str())
    {
        res["path"] = Value::String(format!("{origin}{path}"));
    }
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
            json!({ "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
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
    reject_unknown_keys(
        &parsed,
        &[
            "fromName",
            "fromAddress",
            "subject",
            "body",
            "includeResellerCustomers",
            "confirm",
        ],
        "message",
    )?;
    let invalid = |m: String| ApiError::unchanged(ErrorCode::Validation, m);
    let line = |key: &str, what: &str, max: usize| {
        parsed
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|t| {
                !t.is_empty()
                    && t.chars().count() <= max
                    && !t
                        .chars()
                        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
            })
            .map(str::to_owned)
            .ok_or_else(|| invalid(format!("{what} must be one line of 1-{max} characters")))
    };
    let from_address = line("fromAddress", "the sender address", 254)?;
    if !announcement_address(&from_address) {
        return Err(invalid("the sender address is not valid".to_owned()));
    }
    let text = parsed
        .get("body")
        .and_then(Value::as_str)
        .filter(|t| !t.trim().is_empty() && t.chars().count() <= 20_000 && !t.contains('\0'))
        .ok_or_else(|| invalid("the message must be 1-20000 characters".to_owned()))?
        .to_owned();
    let include = match parsed.get("includeResellerCustomers") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            return Err(invalid(
                "includeResellerCustomers must be true or false".to_owned(),
            ));
        }
    };
    let from_name = line("fromName", "the sender name", 80)?;
    let subject = line("subject", "the subject", 200)?;
    // One recipient per account with a contact address; resellers' customers only on request.
    let mut recipients = Vec::new();
    let mut skipped = Vec::new();
    for a in state
        .store
        .live()
        .list_stored_accounts(None)
        .map_err(ApiError::from_xpanel)?
    {
        if a.status == xpanel_core::AccountStatus::Terminating || !(include || a.owner_id.is_none())
        {
            continue;
        }
        match a.contact_email.trim() {
            "" => skipped.push(a.username),
            email => recipients.push(json!({ "username": a.username, "address": email })),
        }
    }
    if recipients.is_empty() {
        let mut detail = std::collections::BTreeMap::new();
        detail.insert("stateChanged".to_owned(), json!(false));
        detail.insert("reason".to_owned(), json!("contact_unavailable"));
        detail.insert("skipped".to_owned(), json!(skipped));
        return Err(ApiError::with_detail(
            ErrorCode::PreconditionFailed,
            "no account has a contact email address",
            detail,
        ));
    }
    // shortcut: one request sends in sequence and answers with the list; a job queue is needed above this bound.
    if recipients.len() > 5000 {
        let mut detail = std::collections::BTreeMap::new();
        detail.insert("stateChanged".to_owned(), json!(false));
        detail.insert("reason".to_owned(), json!("too_many_recipients"));
        return Err(ApiError::with_detail(
            ErrorCode::LimitExceeded,
            "one message goes to at most 5000 accounts",
            detail,
        ));
    }
    let review = {
        use sha2::Digest;
        let canonical = json!([from_name, from_address, subject, text, recipients]).to_string();
        hex::encode(sha2::Sha256::digest(canonical.as_bytes()))
    };
    let Some(confirm) = parsed.get("confirm") else {
        return Ok(json_response(json!({
            "review": review,
            "recipients": recipients.len(),
            "sample": recipients.iter().take(50).collect::<Vec<_>>(),
            "skipped": skipped,
        })));
    };
    if confirm.as_str() != Some(review.as_str()) {
        let mut detail = std::collections::BTreeMap::new();
        detail.insert("stateChanged".to_owned(), json!(false));
        detail.insert("reason".to_owned(), json!("review_stale"));
        return Err(ApiError::with_detail(
            ErrorCode::Conflict,
            "the message or its recipients changed; review it again",
            detail,
        ));
    }
    // One message per account, so no account learns another one's address.
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/announcements/email",
            Some(json!({
                "fromName": from_name,
                "fromAddress": from_address,
                "subject": subject,
                "body": text,
                "recipients": recipients.iter().map(|r| json!({ "username": r["username"], "email": r["address"] })).collect::<Vec<_>>(),
            })),
        )
        .await?;
    let sent = res["sent"].as_array().cloned().unwrap_or_default();
    let failed = res["failed"].as_array().cloned().unwrap_or_default();
    let _ = state
        .emit_audit(
            xpanel_db::NewAuditEntry {
                actor: caller.username().to_owned(),
                action: "server.users_email.sent".to_owned(),
                target: "accounts:all".to_owned(),
                detail: [
                    ("subject".to_owned(), json!(subject)),
                    ("sent".to_owned(), json!(sent.len())),
                    ("failed".to_owned(), json!(failed.len())),
                    ("skipped".to_owned(), json!(skipped.len())),
                    ("includeResellerCustomers".to_owned(), json!(include)),
                ]
                .into(),
                outcome: xpanel_core::AuditOutcome::Ok,
                principal_id: Some(caller.principal_id().to_owned()),
                ip: caller.ip.clone(),
            },
            None,
        )
        .await;
    if sent.is_empty() && !failed.is_empty() {
        return Err(none_sent(json!(failed)));
    }
    Ok(json_response(
        json!({ "sent": sent, "failed": failed, "skipped": skipped }),
    ))
}

/// A plain sender address: a local part without spaces, quotes or separators, and a host name.
fn announcement_address(address: &str) -> bool {
    let Some((local, host)) = address.split_once('@') else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    (1..=64).contains(&local.chars().count())
        && !local
            .chars()
            .any(|c| c.is_whitespace() || "@<>\"',;:\\".contains(c))
        && (1..=253).contains(&host.len())
        && host
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
        && !host.starts_with(['.', '-'])
        && !host.ends_with(['.', '-'])
}

async fn server_announcements_put(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    server_announcements_change(state, id, headers, meta, body, "update").await
}

async fn server_announcements_archive(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    server_announcements_change(state, id, headers, meta, body, "archive").await
}

async fn server_announcements_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    server_announcements_change(state, id, headers, meta, body, "delete").await
}

async fn server_announcements_change(
    state: AppState,
    id: String,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
    action: &str,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "announcement not found",
        ));
    }
    let item = format!("/api/server/announcements/{id}");
    let (method, path) = match action {
        "archive" => (Method::POST, format!("{item}/archive")),
        "delete" => (Method::DELETE, item),
        _ => (Method::PUT, item),
    };
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        &path,
        "announcements.manage",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            &format!("server.announcements.{action}"),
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
            json!({ "body": parsed }),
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
    server_account_templates_change(state, id, headers, meta, body, Method::PUT).await
}

async fn server_account_templates_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    server_account_templates_change(state, id, headers, meta, body, Method::DELETE).await
}

async fn server_account_templates_change(
    state: AppState,
    id: String,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
    method: Method,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "template not found",
        ));
    }
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        &format!("/api/server/account-templates/{id}"),
        "server.account_templates.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let op = if method == Method::PUT {
        "server.account_templates.update"
    } else {
        "server.account_templates.delete"
    };
    let res = state
        .store_mutate(&caller, op, json!({ "id": id, "body": parsed }))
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
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/web-stats",
        "server.web_stats.read",
    )
    .await?;
    let mut res = state.store_read("server.web_stats.get", json!({})).await?;
    // The agent's run status; null when the agent cannot answer, never a guessed schedule.
    res["host"] = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/web-stats/status", None)
        .await
        .unwrap_or(Value::Null);
    res["actions"] = json!({ "save": true, "process": !res["host"].is_null() });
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
    if res["state"] != "started" {
        return Err(ApiError::unchanged(
            ErrorCode::ServiceUnavailable,
            "the agent did not confirm the statistics run",
        ));
    }
    Ok(json_status(res, StatusCode::ACCEPTED))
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
        .store_mutate(&caller, "server.nginx_proxy.cache", Value::Object(parsed))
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
    let res =
        crate::nginx_proxy::domain_change(&state, &caller, &domain, Value::Object(parsed)).await?;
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
    state
        .forward_agent_raw(Some(&caller), Method::GET, "/host/ftp/log/raw", None, None)
        .await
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
    let mut res = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/support", None)
        .await?;
    res["contact"] = state
        .store_read("server.support.contact", json!({}))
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
    let query = ensure_allowed_single_query(
        q.as_deref(),
        &["manifest"],
        "the support bundle accepts only its manifest id",
    )?;
    let manifest = query
        .get("manifest")
        .filter(|id| id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| {
            ApiError::unchanged(
                ErrorCode::Validation,
                "name the bundle manifest you reviewed",
            )
        })?;
    let res = state
        .forward_agent_raw(
            Some(&caller),
            Method::GET,
            &format!("/host/support/bundle?manifest={manifest}"),
            None,
            None,
        )
        .await?;
    if res.status().is_success() {
        state
            .emit_audit(
                xpanel_db::NewAuditEntry {
                    actor: caller.username().to_owned(),
                    action: "server.support.bundle_downloaded".to_owned(),
                    target: "server:support".to_owned(),
                    detail: [("manifest".to_owned(), json!(manifest))].into(),
                    outcome: xpanel_core::AuditOutcome::Ok,
                    principal_id: Some(caller.principal_id().to_owned()),
                    ip: caller.ip.clone(),
                },
                None,
            )
            .await?;
    }
    Ok(res)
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
    // The agent sends the synthetic event through its pinned HTTPS egress.
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/error-reporting/test",
            Some(json!({})),
        )
        .await;
    audit_outbound_test(
        &state,
        &caller,
        "server.error_reporting.tested",
        "server:error-reporting".to_owned(),
        &res,
    )
    .await;
    Ok(json_response(res?))
}

/// Records an outbound test delivery with its HTTP status, whether or not it was accepted.
async fn audit_outbound_test(
    state: &AppState,
    caller: &CallerContext,
    action: &str,
    target: String,
    res: &Result<Value, ApiError>,
) {
    let (outcome, status) = match res {
        Ok(v) => (
            xpanel_core::AuditOutcome::Ok,
            v.get("status")
                .or_else(|| v.pointer("/delivery/lastStatus"))
                .cloned(),
        ),
        Err(e) => (
            xpanel_core::AuditOutcome::Failed,
            e.detail.get("status").cloned(),
        ),
    };
    let _ = state
        .emit_audit(
            xpanel_db::NewAuditEntry {
                actor: caller.username().to_owned(),
                action: action.to_owned(),
                target,
                detail: [("status".to_owned(), status.unwrap_or(Value::Null))].into(),
                outcome,
                principal_id: Some(caller.principal_id().to_owned()),
                ip: caller.ip.clone(),
            },
            None,
        )
        .await;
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
    let caller = require_root_admin(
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
    let files = res["files"].as_object().map_or(0, Map::len);
    let _ = state
        .emit_audit(
            xpanel_db::NewAuditEntry {
                actor: caller.username().to_owned(),
                action: "server.config_as_code.exported".to_owned(),
                target: "server:config-as-code".to_owned(),
                detail: [("files".to_owned(), json!(files))].into(),
                outcome: xpanel_core::AuditOutcome::Ok,
                principal_id: Some(caller.principal_id().to_owned()),
                ip: caller.ip.clone(),
            },
            None,
        )
        .await;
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
    let parsed = Value::Object(parse_json_object(&body)?);
    let res = if action == "preview" {
        state
            .store_read("server.config_as_code.preview", parsed)
            .await?
    } else {
        let change = crate::config_as_code::server_change(&state.store, &parsed);
        if let Some((before, after)) = change.map_err(ApiError::from_xpanel)?
            && crate::server_ssh::revision(&before) != crate::server_ssh::revision(&after)
        {
            crate::server_ssh::assert_reachable(&state, &caller, &before, &after).await?;
        }
        state
            .store_mutate(&caller, "server.config_as_code.apply", parsed)
            .await?
    };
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
        "server.panel_backups.change",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let op = parsed.get("op").and_then(Value::as_str).unwrap_or("");
    // Restore and delete name one snapshot; the agent checks the name again before it reads it.
    let file = || -> Result<&str, ApiError> {
        parsed
            .get("file")
            .and_then(Value::as_str)
            .filter(|f| {
                !f.is_empty()
                    && f.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            })
            .ok_or_else(|| {
                ApiError::unchanged(ErrorCode::Validation, "a snapshot file name is required")
            })
    };
    let res = match op {
        "create" => {
            state
                .forward_agent_json(Some(&caller), Method::POST, "/host/panel-backups", None)
                .await?
        }
        "restore" => {
            let overwrite = parsed
                .get("overwrite")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            state
                .forward_agent_json(
                    Some(&caller),
                    Method::POST,
                    &format!("/host/panel-backups/{}/restore", file()?),
                    Some(json!({ "overwrite": overwrite })),
                )
                .await?
        }
        "delete" => {
            state
                .forward_agent_json(
                    Some(&caller),
                    Method::DELETE,
                    &format!("/host/panel-backups/{}", file()?),
                    None,
                )
                .await?
        }
        _ => {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "op must be create, restore or delete",
            ));
        }
    };
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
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

async fn server_registered_apps_save(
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
        "/api/server/registered-apps",
        "server.registered_apps.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.registered_apps.save",
            Value::Object(parsed),
        )
        .await?;
    Ok(json_response(res))
}

async fn server_registered_apps_delete(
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
        &format!("/api/server/registered-apps/{name}"),
        "server.registered_apps.write",
    )
    .await?;
    let res = state
        .store_mutate(
            &caller,
            "server.registered_apps.delete",
            json!({ "name": name }),
        )
        .await?;
    Ok(json_response(res))
}

/// The application index of this server, what the administrator withholds from the accounts, and
/// what is installed in them.
async fn applications_view(
    state: &AppState,
    caller: &CallerContext,
    mut host: Value,
) -> Result<Response, ApiError> {
    if host.get("installed").is_none() {
        let read = state.forward_agent_json(Some(caller), Method::GET, "/host/applications", None);
        host["installed"] = read.await?["installed"].take();
    }
    let held = state
        .store_read("server.applications.get", json!({}))
        .await?;
    host["withheld"] = held["withheld"].clone();
    host["revision"] = held["revision"].clone();
    Ok(json_response(host))
}

async fn server_applications_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/applications",
        "server.applications.read",
    )
    .await?;
    let host = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/applications", None)
        .await?;
    applications_view(&state, &caller, host).await
}

async fn server_applications_put(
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
        "/api/server/applications",
        "server.applications.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    state
        .store_mutate(&caller, "server.applications.put", Value::Object(parsed))
        .await?;
    let host = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/applications", None)
        .await?;
    applications_view(&state, &caller, host).await
}

/// Reads the published index now.
async fn server_applications_check(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/applications/check",
        "server.applications.write",
    )
    .await?;
    let host = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/applications/check",
            None,
        )
        .await?;
    applications_view(&state, &caller, host).await
}

/// Takes a signed index from its text, on a server that cannot reach the published one.
async fn server_applications_index(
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
        "/api/server/applications/index",
        "server.applications.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let taken = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/applications/import",
            Some(json!({ "index": parsed.get("index") })),
        )
        .await;
    let detail = match &taken {
        Ok(host) => json!({ "keyId": host["keyId"], "sequence": host["sequence"] }),
        Err(e) => json!({ "error": crate::audit_error(e) }),
    };
    let _ = state
        .emit_audit(
            xpanel_db::NewAuditEntry {
                actor: caller.username().to_owned(),
                action: "server.applications.index_imported".to_owned(),
                target: "applications".to_owned(),
                detail: detail
                    .as_object()
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .collect(),
                outcome: if taken.is_ok() {
                    xpanel_core::AuditOutcome::Ok
                } else {
                    xpanel_core::AuditOutcome::Failed
                },
                principal_id: Some(caller.principal_id().to_owned()),
                ip: caller.ip.clone(),
            },
            None,
        )
        .await;
    applications_view(&state, &caller, taken?).await
}

async fn server_account_applications(
    State(state): State<AppState>,
    Path(username): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/applications/accounts/{username}",
        "server.applications.read",
    )
    .await?;
    let account = state
        .assert_can_access_account(&caller, &username, "server.applications.read", false)
        .await?;
    let view = crate::applications::view(&state, &caller, &account).await?;
    Ok(json_response(view))
}

async fn server_account_applications_change(
    State(state): State<AppState>,
    Path(username): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/applications/accounts/{username}",
        "server.applications.write",
    )
    .await?;
    let account = state
        .assert_can_access_account(&caller, &username, "server.applications.write", false)
        .await?;
    let parsed = Value::Object(parse_json_object(&body)?);
    let res = crate::applications::change(&state, &caller, &account, &parsed).await?;
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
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
    let package = state
        .store_read("server.plugins.package", json!({ "name": name }))
        .await?;
    Ok(plugin_download(package))
}

/// A plugin package as a file the browser saves.
fn plugin_download(package: Value) -> Response {
    let name = package["name"].as_str().unwrap_or("plugin").to_owned();
    let mut res = json_response(package);
    if let Ok(v) = header::HeaderValue::from_str(&format!(
        "attachment; filename=\"{name}.xpanel-plugin.json\""
    )) {
        res.headers_mut().insert(header::CONTENT_DISPOSITION, v);
    }
    res
}

async fn server_plugin_generator(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let _caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/plugin-generator",
        "server.plugins.generate",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let pkg = state
        .store_read("server.plugins.generate", Value::Object(parsed))
        .await?;
    Ok(plugin_download(pkg))
}

async fn server_themes_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_root_admin(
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

/// A theme package is one JSON document of at most 64 KiB; anything else is refused unread.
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
        "server.themes.update",
    )
    .await?;
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .map(|v| v.trim().to_ascii_lowercase());
    if content_type.as_deref() != Some("application/json") {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "a theme package is a JSON document",
        ));
    }
    let package = crate::theme_packages::parse_upload(&body).map_err(ApiError::from_xpanel)?;
    let res = state
        .store_mutate(&caller, "server.themes.install", json!({ "body": package }))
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
        "server.themes.update",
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
        "server.themes.update",
    )
    .await?;
    if body.len() > 1024 {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "exactly id and name are required",
        ));
    }
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.themes.clone",
            json!({ "id": id, "body": Value::Object(parsed) }),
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
    require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/server/themes/{id}/package"),
        "server.themes.read",
    )
    .await?;
    let pkg = state
        .store_read("server.themes.package", json!({ "id": id }))
        .await?;
    let mut res = json_response(pkg);
    if let Ok(v) =
        header::HeaderValue::from_str(&format!("attachment; filename=\"{id}.xpanel-theme.json\""))
    {
        res.headers_mut().insert(header::CONTENT_DISPOSITION, v);
    }
    Ok(res)
}

async fn server_hooks_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/server/hooks",
        "server.hooks.read",
    )
    .await?;
    let mut res = state.store_read("server.hooks.list", json!({})).await?;
    // Whether each program still is the reviewed one; unknown while the host does not answer.
    let observed = state
        .forward_agent_json(Some(&caller), Method::GET, "/host/lifecycle-hooks", None)
        .await;
    res["observation"] = observed.map_or(Value::Null, |seen| seen["hooks"].clone());
    Ok(json_response(res))
}

/// The host reviews the program; only one it accepts is registered, by the digest it saw.
async fn reviewed_hook_digest(
    state: &AppState,
    caller: &CallerContext,
    executable: &Value,
) -> Result<Value, ApiError> {
    let seen = state
        .forward_agent_json(
            Some(caller),
            Method::POST,
            "/host/lifecycle-hooks/inspect",
            Some(json!({ "executable": executable })),
        )
        .await?;
    if seen["state"] == "reviewed" && seen["sha256"].is_string() {
        return Ok(seen["sha256"].clone());
    }
    let mut refused = ApiError::unchanged(
        ErrorCode::PreconditionFailed,
        "the program must be a root-owned file in the reviewed hooks folder that everyone can read and run and only root can change",
    );
    refused
        .detail
        .insert("reason".to_owned(), seen["reason"].clone());
    Err(refused)
}

async fn audit_hook_change(state: &AppState, caller: &CallerContext, action: &str, id: &str) {
    let _ = state
        .emit_audit(
            xpanel_db::NewAuditEntry {
                actor: caller.username().to_owned(),
                action: action.to_owned(),
                target: format!("hook:{id}"),
                detail: Default::default(),
                outcome: xpanel_core::AuditOutcome::Ok,
                principal_id: Some(caller.principal_id().to_owned()),
                ip: caller.ip.clone(),
            },
            None,
        )
        .await;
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
    let mut parsed = parse_json_object(&body)?;
    let program = parsed.get("executable").cloned().unwrap_or(Value::Null);
    parsed.insert(
        "sha256".to_owned(),
        reviewed_hook_digest(&state, &caller, &program).await?,
    );
    let res = state
        .store_mutate(&caller, "server.hooks.create", json!({ "body": parsed }))
        .await?;
    let id = res["hooks"]
        .as_array()
        .and_then(|hooks| hooks.last()?["id"].as_str())
        .unwrap_or("");
    audit_hook_change(&state, &caller, "server.hook.registered", id).await;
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
    audit_hook_change(&state, &caller, "server.hook.updated", &id).await;
    Ok(json_response(res))
}

async fn server_hooks_delete(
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
        &Method::DELETE,
        &format!("/api/server/hooks/{id}"),
        "server.hooks.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "server.hooks.delete",
            json!({ "id": id, "body": parsed }),
        )
        .await?;
    audit_hook_change(&state, &caller, "server.hook.deleted", &id).await;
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
    audit_hook_change(&state, &caller, "server.hook.reordered", &id).await;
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
    let mut res = state
        .store_mutate(&caller, "server.ops.resolvers.put", Value::Object(parsed))
        .await?;
    // Saved first; the agent then renders /etc/resolv.conf and reads it back.
    let (applied, refused) = match state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/server/resolvers/apply",
            Some(json!({})),
        )
        .await
    {
        Ok(out) => (json!(out["applied"] == json!(true)), Value::Null),
        Err(e) => (
            json!(false),
            json!(
                e.detail
                    .get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or(&e.code)
            ),
        ),
    };
    res["applied"] = applied;
    res["refused"] = refused;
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
    let res = crate::domain_forwards::create(&state, &caller, Value::Object(parsed)).await?;
    Ok(json_response(res))
}

async fn server_domain_forwards_delete(
    State(state): State<AppState>,
    Path(domain): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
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
    let parsed = parse_json_object(&body)?;
    let res = crate::domain_forwards::delete(&state, &caller, &dom, Value::Object(parsed)).await?;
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
    let res = crate::domain_forwards::certificate(&state, &caller, &dom).await?;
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
    let client_ip =
        state.extract_client_ip_with_meta(&headers, meta.as_deref().and_then(|m| m.remote_addr));
    let res = crate::server_network::mutate(
        &state,
        &caller,
        "server.ops.role_profile.put",
        Value::Object(parsed),
        client_ip.as_deref(),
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
    require_root_admin(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/server/role-profile/review",
        "server.operations.read",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = crate::server_network::review(&state, Value::Object(parsed)).await?;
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
    let client_ip =
        state.extract_client_ip_with_meta(&headers, meta.as_deref().and_then(|m| m.remote_addr));
    let res = crate::server_network::mutate(
        &state,
        &caller,
        "server.ops.service_selection.put",
        Value::Object(parsed),
        client_ip.as_deref(),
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
    let client_ip =
        state.extract_client_ip_with_meta(&headers, meta.as_deref().and_then(|m| m.remote_addr));
    let res = crate::server_network::mutate(
        &state,
        &caller,
        "server.ops.panel_tls.put",
        Value::Object(parsed),
        client_ip.as_deref(),
    )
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
    let client_ip =
        state.extract_client_ip_with_meta(&headers, meta.as_deref().and_then(|m| m.remote_addr));
    let res = crate::server_network::mutate(
        &state,
        &caller,
        "server.ops.maintenance_schedule.put",
        Value::Object(parsed),
        client_ip.as_deref(),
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
