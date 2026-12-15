//! xPanel account-owner routes (`/api/account/*`, `/api/domains/*`, `/api/files/*`,
//! `/api/databases/*`, `/api/email/*`, `/api/ssl/*`, `/api/cron/*`, `/api/backups/*`,
//! `/api/git/*`, `/api/metrics/*`, `/api/apps/*`, `/api/containers/*`, `/api/terminal/tickets`).

use crate::AppState;
use crate::routes::{
    ApiError, AuditScope, CallerContext, ensure_allowed_single_query, ensure_no_query,
    forbid_mailbox_principal, is_canonical_uuid, is_valid_username, json_response, json_status,
    normalize_domain_name, parse_json_object, parse_json_value, reject_unknown_keys,
    require_any_entry_point, require_entry_point,
};
use crate::session::RequestMeta;
use axum::Extension;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use axum::routing::{delete, get, patch, post, put};
use serde_json::{Map, Value, json};
use xpanel_core::{Account, AccountStatus, EntryPoint, ErrorCode};
use xpanel_db::NewAuditEntry;

pub fn router() -> Router<AppState> {
    Router::new()
        // Account Home, Security Summary & Preferences / Sessions / Tokens / Team
        .route("/api/account/home", get(account_home))
        .route(
            "/api/account/security/summary",
            get(account_security_summary),
        )
        .route(
            "/api/account/ui-preferences",
            get(ui_preferences_get).put(ui_preferences_put),
        )
        .route(
            "/api/auth/ui-preferences",
            get(ui_preferences_get).put(ui_preferences_put),
        )
        .route(
            "/api/auth/personal-preferences",
            get(personal_preferences_get).put(personal_preferences_put),
        )
        .route("/api/auth/sessions", get(auth_sessions_list))
        .route(
            "/api/auth/sessions/revoke-others",
            post(auth_sessions_revoke_others),
        )
        .route("/api/auth/sessions/{id}", delete(auth_sessions_revoke_one))
        .route(
            "/api/auth/api-tokens",
            get(owner_api_tokens_list).post(owner_api_tokens_create),
        )
        .route(
            "/api/auth/api-tokens/revoke",
            post(owner_api_tokens_revoke_body),
        )
        .route("/api/auth/api-tokens/{id}", patch(owner_api_tokens_update))
        .route(
            "/api/auth/api-tokens/{id}/revoke",
            post(owner_api_tokens_revoke_one),
        )
        .route(
            "/api/account/preferences",
            get(account_preferences_get).patch(account_preferences_patch),
        )
        .route("/api/account/team", get(team_list).post(team_create))
        .route(
            "/api/account/team/{id}",
            put(team_update).delete(team_delete),
        )
        .route("/api/account/team/{id}/{action}", post(team_member_action))
        .route("/api/account/team-audit", get(team_audit_list))
        .route("/api/account/announcements", get(announcements_list))
        .route(
            "/api/account/announcements/{id}/dismiss",
            post(announcements_dismiss),
        )
        .route("/api/account/plugins", get(account_plugins_list))
        .route(
            "/api/account/plugins/{plugin}/{item}/icon",
            get(account_plugin_icon),
        )
        .route("/api/account/collaboration", get(collaboration_get))
        .route(
            "/api/account/collaboration/calendars",
            post(collaboration_calendar_create),
        )
        .route(
            "/api/account/collaboration/calendars/{calendar_id}",
            patch(collaboration_calendar_patch).delete(collaboration_calendar_delete),
        )
        .route(
            "/api/account/calendars-contacts/connection",
            get(calendars_contacts_connection),
        )
        .route(
            "/api/account/calendars-contacts/connection/apple.mobileconfig",
            get(calendars_contacts_mobileconfig),
        )
        // Domains, Site Settings, Custom Config, Reverse Proxy, Site Publisher, .htaccess, Web Directives
        .route("/api/domains", get(domains_list).post(domains_create))
        .route("/api/domains/force-https", post(domains_force_https))
        .route(
            "/api/domains/{domain_id}",
            patch(domains_update).delete(domains_delete),
        )
        .route(
            "/api/domains/{domain_id}/custom-config",
            get(domain_custom_config_get)
                .put(domain_custom_config_put)
                .delete(domain_custom_config_delete),
        )
        .route(
            "/api/domains/{domain_id}/site-settings",
            get(domain_site_settings_get).put(domain_site_settings_put),
        )
        .route(
            "/api/domains/{domain_id}/reverse-proxy",
            get(domain_reverse_proxy_get).put(domain_reverse_proxy_put),
        )
        .route(
            "/api/domains/{domain_id}/site-publisher",
            get(domain_site_publisher_get).post(domain_site_publisher_post),
        )
        .route(
            "/api/domains/{domain_id}/site-publisher/{action}",
            post(domain_site_publisher_action),
        )
        .route(
            "/api/domains/{domain_id}/htaccess",
            get(domain_htaccess_get)
                .post(domain_htaccess_post)
                .put(domain_htaccess_post),
        )
        .route(
            "/api/domains/{domain_id}/htaccess/{action}",
            post(domain_htaccess_action),
        )
        .route(
            "/api/domains/{domain_id}/web-directives/{kind}",
            get(domain_web_directives_get).put(domain_web_directives_put),
        )
        .route(
            "/api/account/domains/rename-primary",
            post(account_domain_rename_primary),
        )
        .route(
            "/api/account/domains/proxy-rules",
            get(account_proxy_rules_list).post(account_proxy_rules_create),
        )
        .route(
            "/api/account/domains/proxy-rules/{target}",
            get(account_proxy_rules_get)
                .put(account_proxy_rules_put)
                .delete(account_proxy_rules_delete),
        )
        .route(
            "/api/account/domains/{domain_id}/certificate",
            get(account_domain_certificate),
        )
        .route(
            "/api/account/domains/{domain_id}/force-https",
            post(account_domain_force_https),
        )
        .route(
            "/api/account/domains/{domain_id}/redirect",
            put(account_domain_redirect),
        )
        .route(
            "/api/account/proxy-projects",
            get(account_proxy_projects_list).post(account_proxy_projects_create),
        )
        .route(
            "/api/account/proxy-projects/{id}",
            get(account_proxy_projects_get)
                .put(account_proxy_projects_put)
                .delete(account_proxy_projects_delete),
        )
        .route(
            "/api/account/proxy-projects/{id}/rules",
            post(account_proxy_project_rules_add).delete(account_proxy_project_rules_delete),
        )
        .route(
            "/api/web-features/{account}/directory-privacy",
            get(directory_privacy_get).put(directory_privacy_put),
        )
        .route(
            "/api/web-features/{account}/extras",
            get(web_extras_get).put(web_extras_put),
        )
        .route(
            "/api/account/staging",
            get(account_staging_list).post(account_staging_create),
        )
        .route("/api/account/staging/{id}", get(account_staging_get))
        .route(
            "/api/account/staging/{id}/{action}",
            post(account_staging_action),
        )
        .route(
            "/api/account/dynamic-dns",
            get(dynamic_dns_list).post(dynamic_dns_create),
        )
        .route(
            "/api/account/dynamic-dns/{ddns_id}",
            delete(dynamic_dns_delete),
        )
        .route(
            "/api/account/dynamic-dns/{ddns_id}/rotate",
            post(dynamic_dns_rotate),
        )
        // Files, Web Disk, SSH, Terminal Tickets, FTP & Account Backups
        .route("/api/accounts/{account}/files", post(account_files_exec))
        .route("/api/files/{op}", post(owner_files_op))
        .route("/api/account/web-disk", get(account_web_disk_get))
        .route(
            "/api/account/ssh/keys",
            get(account_ssh_keys_list)
                .post(account_ssh_keys_add)
                .delete(account_ssh_keys_delete),
        )
        .route(
            "/api/account/terminal",
            get(account_terminal_get)
                .post(account_terminal_ticket)
                .delete(account_terminal_revoke),
        )
        .route("/api/terminal/tickets", post(terminal_ticket_create))
        .route("/api/account/ftp/sessions", get(ftp_sessions_list))
        .route(
            "/api/account/ftp/sessions/disconnect",
            post(ftp_sessions_disconnect),
        )
        .route(
            "/api/account/ftp/anonymous",
            get(ftp_anonymous_get).put(ftp_anonymous_put),
        )
        .route("/api/account/ftp/monthly-report", get(ftp_monthly_report))
        .route(
            "/api/account/backups",
            get(account_backups_list).post(account_backups_create),
        )
        .route(
            "/api/account/backups/{backup}/preview",
            post(account_backups_preview),
        )
        .route(
            "/api/account/backups/{backup}/restore",
            post(account_backups_restore),
        )
        .route(
            "/api/account/backups/{backup}/download",
            get(account_backups_download),
        )
        .route(
            "/api/account/backups/{backup}/preview.csv",
            get(account_backups_preview_csv),
        )
        .route("/api/account/file-restoration", get(file_restoration_list))
        .route(
            "/api/account/file-restoration/{action}",
            post(file_restoration_action),
        )
        .route(
            "/api/account/website-backups",
            get(website_backups_list).post(website_backups_run),
        )
        // Databases (MariaDB/MySQL + PostgreSQL + phpMyAdmin/phpPgAdmin)
        .route("/api/databases", get(databases_list).post(databases_create))
        .route(
            "/api/databases/remote-hosts",
            get(databases_remote_hosts_get).put(databases_remote_hosts_put),
        )
        .route("/api/databases/repair", post(databases_repair))
        .route(
            "/api/databases/users",
            get(database_users_list).post(database_users_create),
        )
        .route("/api/databases/users/{id}", delete(database_users_delete))
        .route(
            "/api/databases/users/{id}/grants",
            post(database_users_grants),
        )
        .route(
            "/api/databases/users/{id}/password",
            post(database_users_password),
        )
        .route("/api/databases/{id}", delete(databases_delete))
        .route("/api/databases/{id}/trash", post(databases_trash))
        .route("/api/databases/{id}/restore", post(databases_restore))
        .route("/api/databases/{id}/dump", get(databases_dump))
        .route("/api/databases/{id}/import", post(databases_import))
        .route("/api/databases/{id}/rename", post(databases_rename))
        .route(
            "/api/databases/{id}/maintenance",
            post(databases_maintenance),
        )
        .route(
            "/api/databases/{id}/remote-hosts",
            get(databases_account_remote_hosts_get).put(databases_account_remote_hosts_put),
        )
        .route(
            "/api/account/database-remote-access",
            get(account_db_remote_access_get).post(account_db_remote_access_post),
        )
        .route(
            "/api/account/database-insights",
            get(account_database_insights),
        )
        .route(
            "/api/account/databases/inspect",
            get(account_databases_inspect),
        )
        .route(
            "/api/account/databases/sql-preview",
            post(account_databases_sql_preview),
        )
        .route(
            "/api/account/databases/{id}/charset",
            put(account_databases_charset),
        )
        .route(
            "/api/account/database-engines/postgresql",
            get(pg_engine_get),
        )
        .route(
            "/api/account/database-engines/postgresql/users",
            post(pg_users_create),
        )
        .route(
            "/api/account/database-engines/postgresql/users/{id}",
            delete(pg_users_delete),
        )
        .route(
            "/api/account/database-engines/postgresql/users/{id}/password",
            post(pg_users_password),
        )
        .route(
            "/api/account/database-engines/postgresql/databases",
            post(pg_databases_create),
        )
        .route(
            "/api/account/database-engines/postgresql/databases/{id}",
            delete(pg_databases_delete),
        )
        .route(
            "/api/account/database-engines/postgresql/databases/{id}/trash",
            post(pg_databases_trash),
        )
        .route(
            "/api/account/database-engines/postgresql/databases/{id}/restore",
            post(pg_databases_restore),
        )
        .route(
            "/api/account/database-engines/phpmyadmin",
            get(phpmyadmin_get),
        )
        .route(
            "/api/account/database-engines/phpmyadmin/sign-on",
            post(phpmyadmin_sign_on),
        )
        .route(
            "/api/account/database-engines/phppgadmin",
            get(phppgadmin_get),
        )
        .route(
            "/api/account/database-engines/phppgadmin/sign-on",
            post(phppgadmin_sign_on),
        )
        // Service Users (Mailboxes/FTP/WebDisk) & Account Email / Mail Routing
        .route(
            "/api/service-users",
            get(service_users_list).post(service_users_create),
        )
        .route(
            "/api/service-users/{id}",
            patch(service_users_update).delete(service_users_delete),
        )
        .route(
            "/api/account/email/disk-usage",
            get(account_email_disk_usage),
        )
        .route(
            "/api/account/email/disk-usage/cleanup",
            post(account_email_disk_usage_cleanup),
        )
        .route(
            "/api/account/email/connect-devices",
            get(account_email_connect_devices),
        )
        .route(
            "/api/account/email/connect-devices/{kind}",
            get(account_email_connect_devices_asset).post(account_email_connect_devices_send),
        )
        .route(
            "/api/email/{*rest}",
            get(email_compat_get).post(email_compat_post),
        )
        .route(
            "/api/account/pgp",
            get(pgp_list).post(pgp_create).delete(pgp_delete),
        )
        .route("/api/account/pgp/{fingerprint}/public", get(pgp_public))
        .route(
            "/api/account/mailx/{*rest}",
            get(account_mailx_get)
                .post(account_mailx_post)
                .put(account_mailx_put),
        )
        .route(
            "/api/mail/domain-forwarders",
            get(mail_domain_forwarders_list)
                .post(mail_domain_forwarders_create)
                .delete(mail_domain_forwarders_delete_query),
        )
        .route(
            "/api/mail/domain-forwarders/{id}",
            delete(mail_domain_forwarders_delete_path),
        )
        .route(
            "/api/mail/forwarders",
            get(mail_forwarders_list)
                .post(mail_forwarders_create)
                .delete(mail_forwarders_delete_query),
        )
        .route(
            "/api/mail/forwarders/{id}",
            delete(mail_forwarders_delete_path),
        )
        .route(
            "/api/mail/default-addresses",
            get(mail_default_addresses_get).put(mail_default_addresses_put),
        )
        .route(
            "/api/mail/mailing-lists",
            get(mail_mailing_lists_list)
                .post(mail_mailing_lists_create)
                .delete(mail_mailing_lists_delete_query),
        )
        .route(
            "/api/mail/mailing-lists/{id}",
            delete(mail_mailing_lists_delete_path),
        )
        .route(
            "/api/mail/mailing-lists/{id}/password",
            put(mail_mailing_lists_password),
        )
        .route(
            "/api/mail/mailing-lists/{id}/moderation",
            get(mail_mailing_lists_moderation_get).put(mail_mailing_lists_moderation_put),
        )
        .route(
            "/api/mail/mailing-lists/{id}/moderation/queue",
            post(mail_mailing_lists_moderation_queue),
        )
        .route(
            "/api/mail/filters",
            get(mail_filters_list).post(mail_filters_create),
        )
        .route("/api/mail/filters/reorder", post(mail_filters_reorder))
        .route("/api/mail/filters/test", post(mail_filters_test))
        .route(
            "/api/mail/filters/{id}",
            patch(mail_filters_patch).delete(mail_filters_delete),
        )
        .route(
            "/api/mail/autoresponders",
            get(mail_autoresponders_get)
                .put(mail_autoresponders_put)
                .delete(mail_autoresponders_delete),
        )
        .route(
            "/api/mail/spam-settings",
            get(mail_spam_settings_get).put(mail_spam_settings_put),
        )
        .route("/api/mail/import-csv", post(mail_import_csv))
        .route("/api/mail/quarantine", get(mail_quarantine_list))
        .route(
            "/api/mail/quarantine/release",
            post(mail_quarantine_release),
        )
        .route("/api/mail/quarantine/delete", post(mail_quarantine_delete))
        .route("/api/mail/quarantine/expire", post(mail_quarantine_expire))
        .route("/api/mail/boxtrapper", get(mail_boxtrapper_list))
        .route(
            "/api/mail/boxtrapper/{mailbox}",
            get(mail_boxtrapper_get).put(mail_boxtrapper_put),
        )
        .route(
            "/api/mail/boxtrapper/{mailbox}/queue",
            post(mail_boxtrapper_queue),
        )
        // SSL / Certificates (Account)
        .route(
            "/api/accounts/{account}/certificates",
            get(account_certificates_list).post(account_certificates_create),
        )
        .route(
            "/api/accounts/{account}/certificates/install",
            post(account_certificates_install),
        )
        .route(
            "/api/accounts/{account}/certificates/{id}",
            delete(account_certificates_delete),
        )
        .route("/api/accounts/{account}/ssl", get(account_ssl_list))
        .route(
            "/api/accounts/{account}/ssl/{kind}",
            post(account_ssl_create),
        )
        .route(
            "/api/accounts/{account}/ssl/{kind}/{id}",
            get(account_ssl_get)
                .patch(account_ssl_rename)
                .delete(account_ssl_delete),
        )
        .route("/api/ssl", get(owner_ssl_list))
        .route(
            "/api/ssl/{*rest}",
            get(owner_ssl_compat_get).post(owner_ssl_compat_post),
        )
        // Cron & Git
        .route(
            "/api/account/cron",
            get(account_cron_list).post(account_cron_create),
        )
        .route("/api/account/cron/preview", post(account_cron_preview))
        .route(
            "/api/account/cron/mailto",
            get(account_cron_mailto_get).put(account_cron_mailto_put),
        )
        .route(
            "/api/account/cron/{id}",
            patch(account_cron_patch).delete(account_cron_delete),
        )
        .route("/api/account/cron/{id}/status", get(account_cron_status))
        .route("/api/account/cron/{id}/run", post(account_cron_run))
        .route(
            "/api/cron",
            get(account_cron_list).post(account_cron_create),
        )
        .route(
            "/api/cron/{*rest}",
            get(cron_compat_get).post(cron_compat_post),
        )
        .route(
            "/api/account/git",
            get(account_git_list).post(account_git_create),
        )
        .route("/api/account/git/view", get(account_git_view))
        .route("/api/git", get(account_git_list).post(account_git_create))
        .route("/api/git/view", get(account_git_view))
        // Logs, Metrics, Web Stats, Resources & Analytics
        .route(
            "/api/account/logs/settings",
            get(log_settings_get).put(log_settings_put),
        )
        .route("/api/account/logs/archives", get(log_archives_list))
        .route(
            "/api/account/logs/archives/{archive}",
            get(log_archive_download),
        )
        .route(
            "/api/account/logs/{domain_id}/access",
            get(domain_access_log),
        )
        .route(
            "/api/account/logs/{domain_id}/access/download",
            get(domain_access_log_download),
        )
        .route("/api/account/logs/{domain_id}/error", get(domain_error_log))
        .route(
            "/api/account/web-stats",
            get(account_web_stats_get).put(account_web_stats_put),
        )
        .route(
            "/api/account/web-stats/webalizer/{scheme}/{domain}/{file}",
            get(account_webalizer_asset),
        )
        .route("/api/account/resources/live", get(account_resources_live))
        .route(
            "/api/account/resources/folders",
            get(account_resources_folders),
        )
        .route("/api/metrics/live", get(account_resources_live))
        .route("/api/metrics/folders", get(account_resources_folders))
        .route("/api/account/site-health", get(account_site_health))
        .route("/api/account/traffic-monitor", get(traffic_monitor_get))
        .route(
            "/api/account/traffic-monitor/block-ip",
            post(traffic_monitor_block_ip),
        )
        .route("/api/analytics/io", get(analytics_io_get))
        .route(
            "/api/analytics/websites/{domain_id}",
            get(analytics_websites_get),
        )
        // Account Runtime, Optimization, PHP INI, Edge/Security, Apps, Containers & Cache
        .route("/api/account/optimize", get(account_optimize_get))
        .route("/api/account/php/ini", get(account_php_ini_get))
        .route(
            "/api/account/php/ini/preview",
            post(account_php_ini_preview),
        )
        .route("/api/account/php/ini/apply", post(account_php_ini_apply))
        .route(
            "/api/account/packages",
            get(account_packages_list).post(account_packages_install),
        )
        .route(
            "/api/account/server-information",
            get(account_server_information),
        )
        .route(
            "/api/account/perl-modules",
            get(account_perl_modules_list).post(account_perl_modules_run),
        )
        .route(
            "/api/account/perl-modules/log",
            get(account_perl_modules_log),
        )
        .route(
            "/api/account/perl-modules/search",
            get(account_perl_modules_search),
        )
        .route(
            "/api/account/images",
            get(account_images_status).post(account_images_run),
        )
        .route(
            "/api/account/sec/waf",
            get(account_waf_get).put(account_waf_put),
        )
        .route(
            "/api/account/ip-blocker",
            get(account_ip_blocker_get).post(account_ip_blocker_post),
        )
        .route(
            "/api/account/edge-cache",
            get(account_edge_cache_get).post(account_edge_cache_post),
        )
        .route(
            "/api/account/leech-protection",
            get(account_leech_protection_get).post(account_leech_protection_post),
        )
        .route("/api/account/sec/cloudflare", get(account_cloudflare_get))
        .route(
            "/api/account/sec/cloudflare/zone",
            get(account_cloudflare_zone),
        )
        .route(
            "/api/account/sec/cloudflare/purge",
            post(account_cloudflare_purge),
        )
        .route(
            "/api/account/virus-scan",
            get(account_virus_scan_get).post(account_virus_scan_post),
        )
        .route(
            "/api/account/network-tools/{tool}",
            post(account_network_tool),
        )
        .route(
            "/api/account/developer",
            get(account_developer_get).post(account_developer_post),
        )
        .route(
            "/api/account/developer/functions",
            get(account_developer_functions),
        )
        .route(
            "/api/account/developer/openapi",
            get(account_developer_openapi),
        )
        .route("/api/account/developer/call", post(account_developer_call))
        .route(
            "/api/account/runtime",
            get(account_runtime_list).post(account_runtime_mutate),
        )
        .route("/api/account/runtime/log", get(account_runtime_log))
        .route("/api/account/applications", get(account_applications_list))
        .route(
            "/api/account/applications/jobs",
            post(account_applications_jobs),
        )
        .route(
            "/api/account/applications/recover",
            post(account_applications_recover),
        )
        .route("/api/apps/{account}", get(apps_list).post(apps_create))
        .route("/api/apps/{account}/{app_id}", delete(apps_delete))
        .route(
            "/api/apps/{account}/{app_id}/{action}",
            post(apps_staging_action),
        )
        .route("/api/containers", get(owner_containers_list))
        .route("/api/containers/{account}", get(containers_list))
        .route("/api/cache/{account}", get(cache_get))
}

async fn assert_active_owner(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
    _method: &Method,
    _path: &str,
    action: &str,
) -> Result<(CallerContext, Account), ApiError> {
    require_entry_point(state, EntryPoint::Xpanel)?;
    let caller = state.authenticate_request(headers, meta).await?;
    forbid_mailbox_principal(&caller, "hosting account owner access is required")?;
    let Some(account_id) = caller.account_id() else {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "hosting account owner access is required",
        ));
    };
    let account = state
        .assert_can_access_account(&caller, account_id, action, true)
        .await?;
    if account.status != AccountStatus::Active {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "active hosting account owner access is required",
        ));
    }
    Ok((caller, account))
}

async fn assert_domain_access(
    state: &AppState,
    caller: &CallerContext,
    domain_id: &str,
    action: &str,
    tool_ids: &[&str],
) -> Result<(Account, Value), ApiError> {
    forbid_mailbox_principal(caller, "hosting account access is required")?;
    let all_domains = state.store_read("domains.list", json!({})).await?;
    let dom = all_domains
        .get("domains")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .find(|d| d.get("id").and_then(Value::as_str) == Some(domain_id))
        })
        .cloned()
        .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "domain not found"))?;
    let account_id = dom
        .get("accountId")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "domain owner not found"))?;
    let account = state
        .assert_can_access_account(caller, account_id, action, true)
        .await?;
    if caller.is_user() {
        if account.status != AccountStatus::Active {
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "active hosting account access is required",
            ));
        }
        if !tool_ids.is_empty() {
            state
                .assert_account_features(caller, &account, tool_ids)
                .await?;
        }
    }
    Ok((account, dom))
}

async fn resolve_scoped_account_for_body(
    state: &AppState,
    caller: &CallerContext,
    requested_account_id: Option<&str>,
    action: &str,
    tool_ids: &[&str],
) -> Result<Account, ApiError> {
    forbid_mailbox_principal(caller, "hosting account access is required")?;
    let target_id = if caller.is_user() {
        let own = caller.account_id().ok_or_else(|| {
            ApiError::unchanged(ErrorCode::Forbidden, "hosting account access is required")
        })?;
        if let Some(req) = requested_account_id.filter(|s| !s.is_empty())
            && req != own
        {
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "cross-account mutation is forbidden",
            ));
        }
        own.to_owned()
    } else {
        requested_account_id
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, "accountId is required"))?
            .to_owned()
    };
    let account = state
        .assert_can_access_account(caller, &target_id, action, true)
        .await?;
    if caller.is_user() {
        if account.status != AccountStatus::Active {
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "active hosting account access is required",
            ));
        }
        if !tool_ids.is_empty() {
            state
                .assert_account_features(caller, &account, tool_ids)
                .await?;
        }
    }
    Ok(account)
}

async fn assert_database_item_access(
    state: &AppState,
    caller: &CallerContext,
    list_key: &str,
    item_id: &str,
    not_found_msg: &str,
    action: &str,
    tool_ids: &[&str],
) -> Result<Account, ApiError> {
    forbid_mailbox_principal(caller, "hosting account access is required")?;
    if caller.is_user() {
        let own = caller.account_id().ok_or_else(|| {
            ApiError::unchanged(ErrorCode::Forbidden, "hosting account access is required")
        })?;
        let acct = state
            .assert_can_access_account(caller, own, action, true)
            .await?;
        if acct.status != AccountStatus::Active {
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "active hosting account access is required",
            ));
        }
        if !tool_ids.is_empty() {
            state
                .assert_account_features(caller, &acct, tool_ids)
                .await?;
        }
        let db_state = state
            .store_read(
                "account.databases",
                json!({ "accountId": acct.id, "includeTrashed": true }),
            )
            .await?;
        let found = db_state
            .get(list_key)
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                arr.iter()
                    .any(|item| item.get("id").and_then(Value::as_str) == Some(item_id))
            });
        if !found {
            return Err(ApiError::unchanged(ErrorCode::NotFound, not_found_msg));
        }
        return Ok(acct);
    }

    let accts_val = state.store_read("accounts.list_scoped", json!({})).await?;
    let candidates: Vec<String> = accts_val
        .get("accounts")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter(|a| {
                    caller.is_root()
                        || a.get("ownerId").and_then(Value::as_str) == Some(caller.principal_id())
                })
                .filter_map(|a| a.get("id").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();

    for aid in candidates {
        let db_state = state
            .store_read(
                "account.databases",
                json!({ "accountId": aid, "includeTrashed": true }),
            )
            .await?;
        let found = db_state
            .get(list_key)
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                arr.iter()
                    .any(|item| item.get("id").and_then(Value::as_str) == Some(item_id))
            });
        if found {
            return state
                .assert_can_access_account(caller, &aid, action, false)
                .await;
        }
    }
    Err(ApiError::unchanged(ErrorCode::NotFound, not_found_msg))
}

async fn assert_service_user_access(
    state: &AppState,
    caller: &CallerContext,
    su_id: &str,
    action: &str,
    tool_ids: &[&str],
) -> Result<Account, ApiError> {
    forbid_mailbox_principal(caller, "hosting account access is required")?;
    let all = state.store_read("service_users.list", json!({})).await?;
    let su = all
        .get("serviceUsers")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .find(|u| u.get("id").and_then(Value::as_str) == Some(su_id))
        })
        .cloned()
        .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "service user not found"))?;
    let aid = su
        .get("accountId")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "service user not found"))?;
    let acct = state
        .assert_can_access_account(caller, aid, action, true)
        .await?;
    if caller.is_user() {
        if acct.status != AccountStatus::Active {
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "active hosting account access is required",
            ));
        }
        if !tool_ids.is_empty() {
            state
                .assert_account_features(caller, &acct, tool_ids)
                .await?;
        }
    }
    Ok(acct)
}

async fn assert_mail_panel_caller(
    state: &AppState,
    caller: &CallerContext,
    action: &str,
    tool_ids: &[&str],
) -> Result<(), ApiError> {
    forbid_mailbox_principal(caller, "hosting account access is required")?;
    if caller.is_user() {
        let own = caller.account_id().ok_or_else(|| {
            ApiError::unchanged(ErrorCode::Forbidden, "hosting account access is required")
        })?;
        let acct = state
            .assert_can_access_account(caller, own, action, true)
            .await?;
        if acct.status != AccountStatus::Active {
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "active hosting account access is required",
            ));
        }
        if !tool_ids.is_empty() {
            state
                .assert_account_features(caller, &acct, tool_ids)
                .await?;
        }
        return Ok(());
    }
    if !caller.is_root() && !caller.is_reseller() {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "hosting account access is required",
        ));
    }
    Ok(())
}

async fn account_home(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    ensure_no_query(
        q.as_deref(),
        "account read endpoints accept no query selectors",
    )?;
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/home",
        "account.home.read",
    )
    .await?;

    let usage_path = format!("/host/account-usage?username={}", account.username);
    let (workspace, db_state, owned_users, sessions, recent_audit, active_gen, certs, domains, usage, auto_ssl, announcements, plugins) = tokio::join!(
        state.store_read("account.workspace", json!({ "accountId": account.id, "username": account.username })),
        state.store_read("account.databases", json!({ "accountId": account.id, "username": account.username, "includeTrashed": false })),
        state.store_read("service_users.list", json!({ "accountId": account.id })),
        state.db_op(Some(&caller), "sessions.list_for_principal", json!({ "principalId": caller.principal_id() })),
        state.db_op(Some(&caller), "audit.list_scoped", json!({ "limit": 8 })),
        state.db_op(Some(&caller), "generations.latest_active", json!({})),
        state.store_read("certificates.list", json!({ "accountId": account.id })),
        state.store_read("domains.list", json!({ "accountId": account.id })),
        state.forward_agent_json(Some(&caller), Method::GET, &usage_path, None),
        state.store_read("autossl.scheduler", json!({})),
        state.store_read("announcements.for_account", json!({ "accountId": account.id })),
        state.store_read("plugins.for_account", json!({ "caller": caller })),
    );

    let ws = workspace?;
    let plan = ws.get("plan").cloned().unwrap_or(Value::Null);
    let db_val = db_state.unwrap_or_else(|_| json!({ "databases": [], "databaseUsers": [] }));
    let databases = db_val
        .get("databases")
        .cloned()
        .unwrap_or_else(|| json!([]));
    let database_users: Vec<Value> = db_val
        .get("databaseUsers")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|u| {
                    json!({
                        "id": u.get("id").cloned().unwrap_or(Value::Null),
                        "name": u.get("name").cloned().unwrap_or(Value::Null),
                        "grants": u.get("grants").cloned().unwrap_or_else(|| json!([])),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let safe_service_users: Vec<Value> = owned_users
        .ok()
        .and_then(|v| v.get("serviceUsers").and_then(Value::as_array).cloned())
        .unwrap_or_default()
        .into_iter()
        .map(|mut item| {
            if let Some(obj) = item.as_object_mut() {
                obj.remove("passwordHash");
            }
            item
        })
        .collect();

    let last_sign_in_at = if caller.team.is_some() {
        Value::Null
    } else {
        sessions
            .ok()
            .and_then(|v| v.get("sessions").and_then(Value::as_array).cloned())
            .unwrap_or_default()
            .into_iter()
            .filter(|s| s.get("id").and_then(Value::as_str) != caller.session_id.as_deref())
            .filter_map(|s| {
                s.get("createdAt")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .max()
            .map(Value::String)
            .unwrap_or(Value::Null)
    };

    let gen_val = active_gen.ok();
    let generation_id = gen_val
        .as_ref()
        .and_then(|g| g.get("id"))
        .cloned()
        .unwrap_or(Value::Null);
    let generation_activated_at = gen_val
        .as_ref()
        .and_then(|g| g.get("activatedAt"))
        .cloned()
        .unwrap_or(Value::Null);

    Ok(json_response(json!({
        "account": account,
        "plan": plan,
        "domains": domains.ok().and_then(|v| v.get("domains").cloned()).unwrap_or_else(|| json!([])),
        "certificates": certs.ok().and_then(|v| v.get("certificates").cloned()).unwrap_or_else(|| json!([])),
        "generationId": generation_id,
        "generationActivatedAt": generation_activated_at,
        "autoSsl": auto_ssl.ok().unwrap_or(Value::Null),
        "usage": usage.ok().unwrap_or(Value::Null),
        "databases": databases,
        "databaseUsers": database_users,
        "serviceUsers": safe_service_users,
        "lastSignInAt": last_sign_in_at,
        "recentAudit": if caller.team.is_some() { json!([]) } else { recent_audit.ok().and_then(|v| v.get("entries").cloned()).unwrap_or_else(|| json!([])) },
        "announcements": announcements.ok().and_then(|v| v.get("items").cloned()).unwrap_or_else(|| json!([])),
        "plugins": plugins.ok().and_then(|v| v.get("items").cloned()).unwrap_or_else(|| json!([])),
    })))
}

async fn account_security_summary(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    ensure_no_query(
        q.as_deref(),
        "account read endpoints accept no query selectors",
    )?;
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/security/summary",
        "account.security.summary",
    )
    .await?;

    let original_owner = caller.session_id.is_some()
        && caller.api_token_id.is_none()
        && caller.team.is_none()
        && caller.impersonator.is_none();
    let tokens_allowed = if original_owner {
        state
            .assert_account_features(&caller, &account, &["api-tokens"])
            .await
            .is_ok()
    } else {
        false
    };

    let summary = if original_owner {
        let ssh_keys_path = format!("/accounts/{}/ssh/keys", account.username);
        let (sessions_res, tokens_res, ssh_res) = tokio::join!(
            state.db_op(
                Some(&caller),
                "sessions.active_count",
                json!({ "principalId": caller.principal_id() })
            ),
            async {
                if tokens_allowed {
                    state
                        .db_op(
                            Some(&caller),
                            "api_tokens.active_count",
                            json!({ "principalId": caller.principal_id() }),
                        )
                        .await
                } else {
                    Ok(Value::Null)
                }
            },
            state.forward_agent_json(Some(&caller), Method::GET, &ssh_keys_path, None,),
        );
        let active_sessions = sessions_res
            .ok()
            .and_then(|v| v.get("count").and_then(Value::as_u64));
        let api_tokens = if tokens_allowed {
            tokens_res
                .ok()
                .and_then(|v| v.get("count").and_then(Value::as_u64))
        } else {
            None
        };
        let ssh_keys = ssh_res.ok().and_then(|v| {
            v.get("keys")
                .and_then(Value::as_array)
                .map(|a| a.len() as u64)
        });
        json!({
            "totpEnabled": caller.totp_enabled,
            "activeSessions": active_sessions,
            "apiTokens": api_tokens,
            "sshKeys": ssh_keys,
        })
    } else {
        Value::Null
    };

    Ok(json_response(json!({
        "accountSecuritySummary": summary,
        "authPersonal": {
            "schemaVersion": 1,
            "provenance": "interactive-owner",
            "surface": "xpanel",
            "route": "/security/account",
            "principalId": caller.principal_id(),
            "accountId": account.id,
            "username": caller.username(),
            "state": if original_owner { "ready" } else { "denied" },
            "canChangePassword": original_owner,
            "canReadSessions": original_owner,
            "canRevokeSessions": original_owner,
            "canReadApiTokens": original_owner && tokens_allowed,
            "canManageApiTokens": original_owner && tokens_allowed,
        }
    })))
}

async fn ui_preferences_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let res = state
        .store_read("ui_preferences.get", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn ui_preferences_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "ui_preferences.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn personal_preferences_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let res = state
        .store_read("personal_preferences.get", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn personal_preferences_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(&caller, "personal_preferences.put", Value::Object(parsed))
        .await?;
    Ok(json_response(res))
}

async fn auth_sessions_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xpanel)?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    if caller.api_token_id.is_some() {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "session listing requires an interactive session",
        ));
    }
    let res = state
        .db_op(Some(&caller), "sessions.list", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn auth_sessions_revoke_others(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xpanel)?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    if caller.session_id.is_none() || caller.api_token_id.is_some() {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "revoking other sessions requires an interactive session",
        ));
    }
    let res = state
        .db_op(
            Some(&caller),
            "sessions.revoke_others",
            json!({ "caller": caller }),
        )
        .await?;
    Ok(json_response(res))
}

async fn auth_sessions_revoke_one(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xpanel)?;
    let session_id = id.to_ascii_lowercase();
    if !is_canonical_uuid(&session_id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "session not found",
        ));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    if caller.session_id.is_none() || caller.api_token_id.is_some() {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "session revocation requires an interactive session",
        ));
    }
    state
        .handle_auth_op(
            "sessions-revoke",
            &headers,
            &format!("id={session_id}"),
            Some(json!({ "id": session_id })),
        )
        .await
}

async fn owner_api_tokens_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xpanel)?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    forbid_mailbox_principal(&caller, "principal owner session required")?;
    if caller.team.is_some() || caller.impersonator.is_some() {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "principal owner session required",
        ));
    }
    let res = state
        .db_op(
            Some(&caller),
            "owner_api_tokens.list",
            json!({ "caller": caller }),
        )
        .await?;
    Ok(json_response(res))
}

async fn owner_api_tokens_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xpanel)?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    forbid_mailbox_principal(&caller, "principal owner session required")?;
    if caller.team.is_some() || caller.impersonator.is_some() {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "principal owner session required",
        ));
    }
    let parsed = parse_json_object(&body)?;
    let res = state
        .db_op(
            Some(&caller),
            "owner_api_tokens.create",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn owner_api_tokens_revoke_body(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xpanel)?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    forbid_mailbox_principal(&caller, "principal owner session required")?;
    if caller.team.is_some() || caller.impersonator.is_some() {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "principal owner session required",
        ));
    }
    let parsed = parse_json_object(&body)?;
    let res = state
        .db_op(
            Some(&caller),
            "owner_api_tokens.revoke",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn owner_api_tokens_update(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xpanel)?;
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "API token not found",
        ));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    forbid_mailbox_principal(&caller, "principal owner session required")?;
    if caller.team.is_some() || caller.impersonator.is_some() {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "principal owner session required",
        ));
    }
    let parsed = parse_json_object(&body)?;
    let res = state
        .db_op(
            Some(&caller),
            "owner_api_tokens.update",
            json!({ "caller": caller, "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn owner_api_tokens_revoke_one(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xpanel)?;
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "API token not found",
        ));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    forbid_mailbox_principal(&caller, "principal owner session required")?;
    if caller.team.is_some() || caller.impersonator.is_some() {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "principal owner session required",
        ));
    }
    let res = state
        .db_op(
            Some(&caller),
            "owner_api_tokens.revoke",
            json!({ "caller": caller, "id": id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_preferences_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    ensure_no_query(
        q.as_deref(),
        "account preferences do not accept query selectors",
    )?;
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/preferences",
        "account.contact.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["account-preferences"])
        .await?;
    let res = state
        .store_read(
            "account.preferences.get",
            json!({ "accountId": account.id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_preferences_patch(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    ensure_no_query(
        q.as_deref(),
        "account preferences do not accept query selectors",
    )?;
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PATCH,
        "/api/account/preferences",
        "account.contact.update",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["account-preferences"])
        .await?;
    let parsed = parse_json_object(&body)?;
    reject_unknown_keys(
        &parsed,
        &["contactEmail", "expectedRevision", "currentPassword"],
        "account preferences",
    )?;
    if !parsed.contains_key("contactEmail")
        || parsed
            .get("expectedRevision")
            .and_then(Value::as_str)
            .is_none()
    {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "contactEmail, expectedRevision and currentPassword are required; other settings are not accepted",
        ));
    }
    let res = state
        .store_mutate(
            &caller,
            "account.preferences.update",
            json!({ "accountId": account.id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn team_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/team",
        "team.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["manage-team"])
        .await?;
    let res = state
        .store_read("team.list", json!({ "accountId": account.id }))
        .await?;
    Ok(json_response(res))
}

async fn team_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/team",
        "team.create",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["manage-team"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "team.create",
            json!({ "accountId": account.id, "body": parsed }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn team_update(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "team member not found",
        ));
    }
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        &format!("/api/account/team/{id}"),
        "team.update",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["manage-team"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "team.update",
            json!({ "accountId": account.id, "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn team_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "team member not found",
        ));
    }
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/account/team/{id}"),
        "team.delete",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["manage-team"])
        .await?;
    let parsed = if body.is_empty() {
        serde_json::Map::new()
    } else {
        parse_json_object(&body)?
    };
    let res = state
        .store_mutate(
            &caller,
            "team.delete",
            json!({ "accountId": account.id, "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn team_member_action(
    State(state): State<AppState>,
    Path((id, action)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id)
        || !matches!(
            action.as_str(),
            "suspend" | "reinstate" | "password-link" | "revoke-sessions"
        )
    {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "team action not found",
        ));
    }
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/account/team/{id}/{action}"),
        "team.update",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["manage-team"])
        .await?;
    let parsed = if body.is_empty() {
        serde_json::Map::new()
    } else {
        parse_json_object(&body)?
    };
    let res = state
        .store_mutate(
            &caller,
            &format!("team.{action}"),
            json!({ "accountId": account.id, "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn team_audit_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/team-audit",
        "team.audit",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["team-audit-log"])
        .await?;
    let res = state
        .db_op(
            Some(&caller),
            "team.audit",
            json!({ "accountId": account.id, "query": q.unwrap_or_default() }),
        )
        .await?;
    Ok(json_response(res))
}

async fn announcements_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (_caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/announcements",
        "announcements.read",
    )
    .await?;
    let res = state
        .store_read(
            "announcements.for_account",
            json!({ "accountId": account.id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn announcements_dismiss(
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
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/account/announcements/{id}/dismiss"),
        "announcements.dismiss",
    )
    .await?;
    let res = state
        .store_mutate(
            &caller,
            "announcements.dismiss",
            json!({ "accountId": account.id, "id": id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_plugins_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, _account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/plugins",
        "plugins.read",
    )
    .await?;
    let res = state
        .store_read("plugins.for_account", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn account_plugin_icon(
    State(state): State<AppState>,
    Path((plugin, item)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/account/plugins/{plugin}/{item}/icon"),
        "plugins.read",
    )
    .await?;
    let agent_path = format!(
        "/accounts/{}/plugins/{plugin}/{item}/icon",
        account.username
    );
    state
        .forward_agent_raw(Some(&caller), Method::GET, &agent_path, None, None)
        .await
}

async fn collaboration_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/collaboration",
        "collaboration.read",
    )
    .await?;
    state
        .assert_account_features(
            &caller,
            &account,
            &["email-accounts", "calendars-contacts-management"],
        )
        .await?;
    let res = state
        .mailbox_op(
            Some(&caller),
            "collaboration.get",
            json!({ "accountId": account.id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn collaboration_calendar_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/collaboration/calendars",
        "collaboration.write",
    )
    .await?;
    state
        .assert_account_features(
            &caller,
            &account,
            &["email-accounts", "calendars-contacts-management"],
        )
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .mailbox_op(
            Some(&caller),
            "collaboration.calendars.create",
            json!({ "accountId": account.id, "body": parsed }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn collaboration_calendar_patch(
    State(state): State<AppState>,
    Path(calendar_id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PATCH,
        &format!("/api/account/collaboration/calendars/{calendar_id}"),
        "collaboration.write",
    )
    .await?;
    state
        .assert_account_features(
            &caller,
            &account,
            &["email-accounts", "calendars-contacts-management"],
        )
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .mailbox_op(
            Some(&caller),
            "collaboration.calendars.update",
            json!({ "accountId": account.id, "calendarId": calendar_id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn collaboration_calendar_delete(
    State(state): State<AppState>,
    Path(calendar_id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/account/collaboration/calendars/{calendar_id}"),
        "collaboration.write",
    )
    .await?;
    state
        .assert_account_features(
            &caller,
            &account,
            &["email-accounts", "calendars-contacts-management"],
        )
        .await?;
    let res = state
        .mailbox_op(
            Some(&caller),
            "collaboration.calendars.delete",
            json!({ "accountId": account.id, "calendarId": calendar_id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn calendars_contacts_connection(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/calendars-contacts/connection",
        "collaboration.read",
    )
    .await?;
    state
        .assert_account_features(
            &caller,
            &account,
            &["email-accounts", "calendars-contacts-config"],
        )
        .await?;
    let res = state
        .store_read("dav.connection_info", json!({ "accountId": account.id }))
        .await?;
    Ok(json_response(res))
}

async fn calendars_contacts_mobileconfig(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/calendars-contacts/connection/apple.mobileconfig",
        "collaboration.read",
    )
    .await?;
    state
        .assert_account_features(
            &caller,
            &account,
            &["email-accounts", "calendars-contacts-config"],
        )
        .await?;
    let suffix = q
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|s| format!("?{s}"))
        .unwrap_or_default();
    let agent_path = format!(
        "/accounts/{}/calendars-contacts/connection/apple.mobileconfig{suffix}",
        account.username
    );
    state
        .forward_agent_raw(Some(&caller), Method::GET, &agent_path, None, None)
        .await
}

async fn domains_list(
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
    if caller.is_user() {
        ensure_no_query(
            q.as_deref(),
            "domain workspace does not accept query selectors",
        )?;
        let account_id = caller.account_id().unwrap_or_default();
        let account = state
            .assert_can_access_account(&caller, account_id, "domains.list", true)
            .await?;
        if account.status != AccountStatus::Active {
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "active hosting account owner access is required",
            ));
        }
        state
            .assert_account_features(&caller, &account, &["domains"])
            .await?;
        let ws = state
            .store_read("domains.workspace", json!({ "accountId": account.id }))
            .await?;
        return Ok(json_response(ws));
    }
    let query = ensure_allowed_single_query(
        q.as_deref(),
        &["accountId", "workspace"],
        "invalid domain query selectors",
    )?;
    if query.contains_key("workspace") {
        let Some(account_id) = query.get("accountId") else {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "select one account domain workspace",
            ));
        };
        if query.get("workspace").map(String::as_str) != Some("1") {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "select one account domain workspace",
            ));
        }
        let account = state
            .assert_can_access_account(&caller, account_id, "domains.list", false)
            .await?;
        let ws = state
            .store_read("domains.workspace", json!({ "accountId": account.id }))
            .await?;
        return Ok(json_response(ws));
    }
    let res = state
        .store_read(
            "domains.list_scoped",
            json!({ "caller": caller, "accountId": query.get("accountId") }),
        )
        .await?;
    Ok(json_response(res))
}

async fn domains_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    forbid_mailbox_principal(&caller, "hosting account access is required")?;
    if caller.is_user() {
        ensure_no_query(q.as_deref(), "domain creation accepts no query selectors")?;
    }
    let mut parsed = parse_json_object(&body)?;
    let req_aid = parsed
        .get("accountId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let acct = resolve_scoped_account_for_body(
        &state,
        &caller,
        req_aid.as_deref(),
        "domains.create",
        &["domains"],
    )
    .await?;
    parsed.insert("accountId".to_owned(), Value::String(acct.id));
    let name_raw = parsed
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, "domain name is required"))?;
    let _ = normalize_domain_name(name_raw)?;
    let res = state
        .store_mutate(
            &caller,
            "domains.create",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn domains_force_https(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    forbid_mailbox_principal(&caller, "hosting account access is required")?;
    let mut parsed = parse_json_object(&body)?;
    if let Some(did) = parsed
        .get("domainId")
        .and_then(Value::as_str)
        .map(str::to_owned)
    {
        let _ = assert_domain_access(&state, &caller, &did, "domains.force_https", &["domains"])
            .await?;
    } else if let Some(arr) = parsed.get("domainIds").and_then(Value::as_array) {
        if arr.is_empty() {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "at least one domainId is required",
            ));
        }
        let mut resolved_aid: Option<String> = None;
        for item in arr {
            let did = item
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    ApiError::unchanged(ErrorCode::Validation, "domainIds must contain valid IDs")
                })?;
            let (acct, _dom) =
                assert_domain_access(&state, &caller, did, "domains.force_https", &["domains"])
                    .await?;
            match &resolved_aid {
                Some(aid) if aid != &acct.id => {
                    return Err(ApiError::unchanged(
                        ErrorCode::Forbidden,
                        "all domains in a batch must belong to the same account",
                    ));
                }
                None => resolved_aid = Some(acct.id),
                _ => {}
            }
        }
        if let Some(aid) = resolved_aid {
            parsed.insert("accountId".to_owned(), Value::String(aid));
        }
    } else {
        let req_aid = parsed
            .get("accountId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let acct = resolve_scoped_account_for_body(
            &state,
            &caller,
            req_aid.as_deref(),
            "domains.force_https",
            &["domains"],
        )
        .await?;
        parsed.insert("accountId".to_owned(), Value::String(acct.id));
    }
    let res = state
        .store_mutate(
            &caller,
            "domains.force_https",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn domains_update(
    State(state): State<AppState>,
    Path(domain_id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    if !is_canonical_uuid(&domain_id) {
        return Err(ApiError::unchanged(ErrorCode::NotFound, "domain not found"));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let _ =
        assert_domain_access(&state, &caller, &domain_id, "domains.update", &["domains"]).await?;
    if caller.is_user() {
        ensure_no_query(
            q.as_deref(),
            "domain workspace does not accept query selectors",
        )?;
    }
    let parsed = parse_json_object(&body)?;
    if parsed.contains_key("indexFiles") {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "index files must be changed through the root default-index workspace",
        ));
    }
    let res = state
        .store_mutate(
            &caller,
            "domains.update",
            json!({ "caller": caller, "domainId": domain_id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn domains_delete(
    State(state): State<AppState>,
    Path(domain_id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    if !is_canonical_uuid(&domain_id) {
        return Err(ApiError::unchanged(ErrorCode::NotFound, "domain not found"));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let _ =
        assert_domain_access(&state, &caller, &domain_id, "domains.delete", &["domains"]).await?;
    if caller.is_user() {
        ensure_no_query(
            q.as_deref(),
            "domain workspace does not accept query selectors",
        )?;
    }
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "domains.delete",
            json!({ "caller": caller, "domainId": domain_id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn domain_custom_config_get(
    State(state): State<AppState>,
    Path(domain_id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    if !is_canonical_uuid(&domain_id) {
        return Err(ApiError::unchanged(ErrorCode::NotFound, "domain not found"));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let _ = assert_domain_access(
        &state,
        &caller,
        &domain_id,
        "domains.custom_config.read",
        &["domains"],
    )
    .await?;
    let res = state
        .store_read(
            "domains.custom_config.get",
            json!({ "caller": caller, "domainId": domain_id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn domain_custom_config_put(
    State(state): State<AppState>,
    Path(domain_id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    if !is_canonical_uuid(&domain_id) {
        return Err(ApiError::unchanged(ErrorCode::NotFound, "domain not found"));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let _ = assert_domain_access(
        &state,
        &caller,
        &domain_id,
        "domains.custom_config.write",
        &["domains"],
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "domains.custom_config.put",
            json!({ "caller": caller, "domainId": domain_id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn domain_custom_config_delete(
    State(state): State<AppState>,
    Path(domain_id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    if !is_canonical_uuid(&domain_id) {
        return Err(ApiError::unchanged(ErrorCode::NotFound, "domain not found"));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let _ = assert_domain_access(
        &state,
        &caller,
        &domain_id,
        "domains.custom_config.write",
        &["domains"],
    )
    .await?;
    let res = state
        .store_mutate(
            &caller,
            "domains.custom_config.delete",
            json!({ "caller": caller, "domainId": domain_id }),
        )
        .await?;
    Ok(json_response(res))
}

fn default_custom_config_view(
    domain_id: &str,
    account_id: &str,
    domain_name: &str,
    saved: Option<&Value>,
) -> Value {
    let s = saved.and_then(Value::as_object);
    json!({
        "domainId": domain_id,
        "accountId": account_id,
        "domainName": domain_name,
        "nginxInclude": s.and_then(|o| o.get("nginxInclude")).cloned().unwrap_or_else(|| json!("")),
        "apacheInclude": s.and_then(|o| o.get("apacheInclude")).cloned().unwrap_or_else(|| json!("")),
        "userIni": s.and_then(|o| o.get("userIni")).cloned().unwrap_or_else(|| json!({})),
        "customHeaders": s.and_then(|o| o.get("customHeaders")).cloned().unwrap_or_else(|| json!({})),
        "cacheBypassPaths": s.and_then(|o| o.get("cacheBypassPaths")).cloned().unwrap_or_else(|| json!([])),
        "updatedAt": s.and_then(|o| o.get("updatedAt")).cloned().unwrap_or_else(|| json!("")),
        "updatedBy": s.and_then(|o| o.get("updatedBy")).cloned().unwrap_or_else(|| json!("user")),
    })
}

async fn domain_site_settings_get(
    State(state): State<AppState>,
    Path(domain_id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xpanel)?;
    if !is_canonical_uuid(&domain_id) {
        return Err(ApiError::unchanged(ErrorCode::NotFound, "domain not found"));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let _ = assert_domain_access(
        &state,
        &caller,
        &domain_id,
        "domains.site_settings.read",
        &["domains"],
    )
    .await?;
    let mut res = state
        .store_read(
            "domains.site_settings.get",
            json!({ "caller": caller, "domainId": domain_id }),
        )
        .await?;
    if let Some(obj) = res.as_object_mut()
        && !obj.contains_key("customConfigView")
    {
        let acc_id = obj
            .get("domain")
            .and_then(|d| d.get("accountId"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let dom_name = obj
            .get("domain")
            .and_then(|d| d.get("name"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let saved = obj.get("customConfig").cloned();
        obj.insert(
            "customConfigView".to_owned(),
            default_custom_config_view(&domain_id, &acc_id, &dom_name, saved.as_ref()),
        );
    }
    Ok(json_response(res))
}

async fn domain_site_settings_put(
    State(state): State<AppState>,
    Path(domain_id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_entry_point(&state, EntryPoint::Xpanel)?;
    if !is_canonical_uuid(&domain_id) {
        return Err(ApiError::unchanged(ErrorCode::NotFound, "domain not found"));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let _ = assert_domain_access(
        &state,
        &caller,
        &domain_id,
        "domains.site_settings.write",
        &["domains"],
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let mut res = state
        .store_mutate(
            &caller,
            "domains.site_settings.put",
            json!({ "caller": caller, "domainId": domain_id, "body": parsed }),
        )
        .await?;
    if let Some(obj) = res.as_object_mut()
        && !obj.contains_key("customConfigView")
    {
        let acc_id = obj
            .get("domain")
            .and_then(|d| d.get("accountId"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let dom_name = obj
            .get("domain")
            .and_then(|d| d.get("name"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let saved = obj.get("customConfig").cloned();
        obj.insert(
            "customConfigView".to_owned(),
            default_custom_config_view(&domain_id, &acc_id, &dom_name, saved.as_ref()),
        );
    }
    Ok(json_response(res))
}

async fn domain_reverse_proxy_get(
    State(state): State<AppState>,
    Path(domain_id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let _ = assert_domain_access(
        &state,
        &caller,
        &domain_id,
        "domains.reverse_proxy.read",
        &["domains"],
    )
    .await?;
    let res = state
        .store_read(
            "domains.reverse_proxy.get",
            json!({ "caller": caller, "domainId": domain_id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn domain_reverse_proxy_put(
    State(state): State<AppState>,
    Path(domain_id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let _ = assert_domain_access(
        &state,
        &caller,
        &domain_id,
        "domains.reverse_proxy.write",
        &["domains"],
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "domains.reverse_proxy.put",
            json!({ "caller": caller, "domainId": domain_id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn domain_site_publisher_get(
    State(state): State<AppState>,
    Path(domain_id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    ensure_no_query(q.as_deref(), "site publisher accepts no query selectors")?;
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/domains/{domain_id}/site-publisher"),
        "site_publisher.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["site-publisher"])
        .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/site-publisher/{domain_id}", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn domain_site_publisher_post(
    State(state): State<AppState>,
    Path(domain_id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/domains/{domain_id}/site-publisher"),
        "site_publisher.write",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["site-publisher"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/site-publisher/{domain_id}", account.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn domain_site_publisher_action(
    State(state): State<AppState>,
    Path((domain_id, action)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    ensure_no_query(q.as_deref(), "site publisher accepts no query selectors")?;
    if !matches!(action.as_str(), "preview" | "publish" | "rollback") {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "site publisher action not found",
        ));
    }
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/domains/{domain_id}/site-publisher/{action}"),
        "site_publisher.write",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["site-publisher"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!(
                "/accounts/{}/site-publisher/{domain_id}/{action}",
                account.username
            ),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn domain_htaccess_get(
    State(state): State<AppState>,
    Path(domain_id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    ensure_no_query(q.as_deref(), ".htaccess does not accept scope selectors")?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let _ = assert_domain_access(
        &state,
        &caller,
        &domain_id,
        "domains.htaccess.read",
        &["domains"],
    )
    .await?;
    let res = state
        .store_read(
            "domains.htaccess.get",
            json!({ "caller": caller, "domainId": domain_id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn domain_htaccess_post(
    State(state): State<AppState>,
    method: Method,
    Path(domain_id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    ensure_no_query(q.as_deref(), ".htaccess does not accept scope selectors")?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let _ = assert_domain_access(
        &state,
        &caller,
        &domain_id,
        "domains.htaccess.write",
        &["domains"],
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let op = if method == Method::PUT {
        "domains.htaccess.put"
    } else {
        "domains.htaccess.post"
    };
    let res = state
        .store_mutate(
            &caller,
            op,
            json!({ "caller": caller, "domainId": domain_id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn domain_htaccess_action(
    State(state): State<AppState>,
    Path((domain_id, action)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    ensure_no_query(q.as_deref(), ".htaccess does not accept scope selectors")?;
    if !matches!(action.as_str(), "restore" | "migrate-php") {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "htaccess action not found",
        ));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let _ = assert_domain_access(
        &state,
        &caller,
        &domain_id,
        "domains.htaccess.write",
        &["domains"],
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            &format!("domains.htaccess.{action}"),
            json!({ "caller": caller, "domainId": domain_id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn domain_web_directives_get(
    State(state): State<AppState>,
    Path((domain_id, kind)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    if !matches!(
        kind.as_str(),
        "error-pages" | "indexes" | "mime-types" | "handlers" | "hotlink" | "redirects"
    ) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "web directive kind not found",
        ));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let _ = assert_domain_access(
        &state,
        &caller,
        &domain_id,
        "domains.web_directives.read",
        &["domains"],
    )
    .await?;
    let res = state
        .store_read(
            "domains.web_directives.get",
            json!({ "caller": caller, "domainId": domain_id, "kind": kind }),
        )
        .await?;
    Ok(json_response(res))
}

async fn domain_web_directives_put(
    State(state): State<AppState>,
    Path((domain_id, kind)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    if !matches!(
        kind.as_str(),
        "error-pages" | "indexes" | "mime-types" | "handlers" | "hotlink" | "redirects"
    ) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "web directive kind not found",
        ));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let _ = assert_domain_access(
        &state,
        &caller,
        &domain_id,
        "domains.web_directives.write",
        &["domains"],
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "domains.web_directives.put",
            json!({ "caller": caller, "domainId": domain_id, "kind": kind, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_domain_rename_primary(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/domains/rename-primary",
        "domain.modify",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["domains"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "account.domains.rename_primary",
            json!({ "accountId": account.id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_proxy_rules_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/domains/proxy-rules",
        "domains.list",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["domains"])
        .await?;
    let res = state
        .store_read(
            "account.proxy_rules.list",
            json!({ "accountId": account.id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_proxy_rules_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/domains/proxy-rules",
        "domain.modify",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["domains"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "account.proxy_rules.create",
            json!({ "accountId": account.id, "body": parsed }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn account_proxy_rules_get(
    State(state): State<AppState>,
    Path(target): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/account/domains/proxy-rules/{target}"),
        "domains.list",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["domains"])
        .await?;
    let res = state
        .store_read(
            "account.proxy_rules.get",
            json!({ "accountId": account.id, "target": target }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_proxy_rules_put(
    State(state): State<AppState>,
    Path(target): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        &format!("/api/account/domains/proxy-rules/{target}"),
        "domain.modify",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["domains"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "account.proxy_rules.put",
            json!({ "accountId": account.id, "target": target, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_proxy_rules_delete(
    State(state): State<AppState>,
    Path(target): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/account/domains/proxy-rules/{target}"),
        "domain.modify",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["domains"])
        .await?;
    let res = state
        .store_mutate(
            &caller,
            "account.proxy_rules.delete",
            json!({ "accountId": account.id, "target": target }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_domain_certificate(
    State(state): State<AppState>,
    Path(domain_id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/account/domains/{domain_id}/certificate"),
        "domains.list",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["domains"])
        .await?;
    let res = state
        .store_read(
            "account.domains.certificate",
            json!({ "accountId": account.id, "domainId": domain_id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_domain_force_https(
    State(state): State<AppState>,
    Path(domain_id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/account/domains/{domain_id}/force-https"),
        "domain.modify",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["domains", "force-https-redirect"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "account.domains.force_https",
            json!({ "accountId": account.id, "domainId": domain_id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_domain_redirect(
    State(state): State<AppState>,
    Path(domain_id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        &format!("/api/account/domains/{domain_id}/redirect"),
        "domain.modify",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["domains"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "account.domains.redirect",
            json!({ "accountId": account.id, "domainId": domain_id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_proxy_projects_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/proxy-projects",
        "domains.list",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["domains"])
        .await?;
    let res = state
        .store_read(
            "account.proxy_projects.list",
            json!({ "accountId": account.id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_proxy_projects_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/proxy-projects",
        "domain.modify",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["domains"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "account.proxy_projects.create",
            json!({ "accountId": account.id, "body": parsed }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn account_proxy_projects_get(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/account/proxy-projects/{id}"),
        "domains.list",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["domains"])
        .await?;
    let res = state
        .store_read(
            "account.proxy_projects.get",
            json!({ "accountId": account.id, "id": id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_proxy_projects_put(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        &format!("/api/account/proxy-projects/{id}"),
        "domain.modify",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["domains"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "account.proxy_projects.put",
            json!({ "accountId": account.id, "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_proxy_projects_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/account/proxy-projects/{id}"),
        "domain.modify",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["domains"])
        .await?;
    let res = state
        .store_mutate(
            &caller,
            "account.proxy_projects.delete",
            json!({ "accountId": account.id, "id": id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_proxy_project_rules_add(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/account/proxy-projects/{id}/rules"),
        "domain.modify",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["domains"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "account.proxy_projects.rules.add",
            json!({ "accountId": account.id, "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_proxy_project_rules_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/account/proxy-projects/{id}/rules"),
        "domain.modify",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["domains"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "account.proxy_projects.rules.delete",
            json!({ "accountId": account.id, "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn directory_privacy_get(
    State(state): State<AppState>,
    Path(account): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let acc = state
        .assert_can_access_account(&caller, &account, "web_features.directory_privacy", true)
        .await?;
    state
        .assert_account_features(&caller, &acc, &["directory-privacy"])
        .await?;
    let res = state
        .store_read(
            "web_features.directory_privacy.get",
            json!({ "accountId": acc.id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn directory_privacy_put(
    State(state): State<AppState>,
    Path(account): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let acc = state
        .assert_can_access_account(&caller, &account, "web_features.directory_privacy", true)
        .await?;
    state
        .assert_account_features(&caller, &acc, &["directory-privacy"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "web_features.directory_privacy.put",
            json!({ "accountId": acc.id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn web_extras_get(
    State(state): State<AppState>,
    Path(account): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let acc = state
        .assert_can_access_account(&caller, &account, "web_features.extras", true)
        .await?;
    let rel = format!("extended/web-features/{}/extras.json", acc.id);
    let config = state.read_state_json(&rel).await?.unwrap_or_else(|| {
        json!({
            "accountId": acc.id,
            "errorPages": { "404": "/404.html", "500": "/500.html" },
            "redirects": [],
            "mimeTypes": [],
            "deniedCidrs": [],
            "directoryIndexMode": "disabled",
            "compiledNginx": "",
            "compiledApache": "",
            "updatedAt": ""
        })
    });
    Ok(json_response(json!({ "config": config })))
}

async fn web_extras_put(
    State(state): State<AppState>,
    Path(account): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let acc = state
        .assert_can_access_account(&caller, &account, "web_features.extras", true)
        .await?;
    let parsed = parse_json_object(&body)?;
    reject_unknown_keys(
        &parsed,
        &[
            "errorPages",
            "redirects",
            "mimeTypes",
            "deniedCidrs",
            "directoryIndexMode",
        ],
        "web extras",
    )?;
    let res = state
        .store_mutate(
            &caller,
            "web_features.extras.put",
            json!({ "accountId": acc.id, "username": acc.username, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_staging_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/staging",
        "staging.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["site-staging"])
        .await?;
    let res = state
        .store_read("staging.list", json!({ "accountId": account.id }))
        .await?;
    Ok(json_response(res))
}

async fn account_staging_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/staging",
        "staging.create",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["site-staging"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "staging.create",
            json!({ "accountId": account.id, "body": parsed }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn account_staging_get(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "staging environment not found",
        ));
    }
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/account/staging/{id}"),
        "staging.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["site-staging"])
        .await?;
    let res = state
        .store_read("staging.get", json!({ "accountId": account.id, "id": id }))
        .await?;
    Ok(json_response(res))
}

async fn account_staging_action(
    State(state): State<AppState>,
    Path((id, action)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id)
        || !matches!(action.as_str(), "copy" | "review" | "promote" | "discard")
    {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "staging action not found",
        ));
    }
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/account/staging/{id}/{action}"),
        "staging.write",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["site-staging"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            &format!("staging.{action}"),
            json!({ "accountId": account.id, "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn dynamic_dns_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/dynamic-dns",
        "dynamic_dns.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["dynamic-dns"])
        .await?;
    let res = state
        .store_read("dynamic_dns.list", json!({ "accountId": account.id }))
        .await?;
    Ok(json_response(res))
}

async fn dynamic_dns_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/dynamic-dns",
        "dynamic_dns.create",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["dynamic-dns"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "dynamic_dns.create",
            json!({ "accountId": account.id, "body": parsed }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn dynamic_dns_delete(
    State(state): State<AppState>,
    Path(ddns_id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/account/dynamic-dns/{ddns_id}"),
        "dynamic_dns.delete",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["dynamic-dns"])
        .await?;
    let res = state
        .store_mutate(
            &caller,
            "dynamic_dns.delete",
            json!({ "accountId": account.id, "id": ddns_id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn dynamic_dns_rotate(
    State(state): State<AppState>,
    Path(ddns_id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/account/dynamic-dns/{ddns_id}/rotate"),
        "dynamic_dns.rotate",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["dynamic-dns"])
        .await?;
    let res = state
        .store_mutate(
            &caller,
            "dynamic_dns.rotate",
            json!({ "accountId": account.id, "id": ddns_id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_files_exec(
    State(state): State<AppState>,
    Path(account): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    if !is_valid_username(&account) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "account not found",
        ));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let target = state
        .assert_can_access_account(&caller, &account, "files", true)
        .await?;
    state
        .assert_account_features(&caller, &target, &["file-manager"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let op = parsed.get("op").and_then(Value::as_str).ok_or_else(|| {
        ApiError::unchanged(ErrorCode::Validation, "file operation op is required")
    })?;
    const ALLOWED_OPS: &[&str] = &[
        "list",
        "read",
        "write",
        "write-checked",
        "put-bytes",
        "get-bytes",
        "mkdir",
        "chmod",
        "move",
        "copy",
        "compress",
        "extract",
        "trash",
        "list-trash",
        "restore",
        "empty-trash",
        "purge-trash",
    ];
    if !ALLOWED_OPS.contains(&op) {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            format!("unsupported file operation \"{op}\""),
        ));
    }
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/files", target.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn owner_files_op(
    State(state): State<AppState>,
    Path(op): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/files/{op}"),
        "files",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["file-manager"])
        .await?;
    let mut parsed = parse_json_object(&body)?;
    if !parsed.contains_key("op") {
        let mapped = match op.as_str() {
            "upload" => "put-bytes",
            other => other,
        };
        parsed.insert("op".to_owned(), Value::String(mapped.to_owned()));
    }
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/files", account.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_web_disk_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/web-disk",
        "files.webdisk",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["web-disk"])
        .await?;
    let res = state
        .store_read("account.web_disk", json!({ "accountId": account.id }))
        .await?;
    Ok(json_response(res))
}

async fn account_ssh_keys_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/ssh/keys",
        "ssh.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["ssh-access"])
        .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/ssh/keys", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn account_ssh_keys_add(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/ssh/keys",
        "ssh.write",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["ssh-access"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/ssh/keys", account.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn account_ssh_keys_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        "/api/account/ssh/keys",
        "ssh.write",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["ssh-access"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::DELETE,
            &format!("/accounts/{}/ssh/keys", account.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_terminal_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/terminal",
        "terminal.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["terminal"])
        .await?;
    let res = state
        .db_op(
            Some(&caller),
            "terminal.account_status",
            json!({ "caller": caller, "account": account }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_terminal_ticket(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/terminal",
        "terminal.open",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["terminal"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .db_op(
            Some(&caller),
            "terminal.account_ticket",
            json!({ "caller": caller, "account": account, "body": parsed }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn account_terminal_revoke(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        "/api/account/terminal",
        "terminal.revoke",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["terminal"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .db_op(
            Some(&caller),
            "terminal.account_revoke",
            json!({ "caller": caller, "account": account, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn terminal_ticket_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    forbid_mailbox_principal(&caller, "mailbox principals cannot open terminal sessions")?;
    let parsed = parse_json_object(&body)?;
    if caller.is_root() {
        let res = state
            .db_op(
                Some(&caller),
                "terminal.server_ticket",
                json!({ "caller": caller, "body": parsed }),
            )
            .await?;
        return Ok(json_status(res, StatusCode::CREATED));
    }
    let account_id = caller.account_id().ok_or_else(|| {
        ApiError::unchanged(
            ErrorCode::Forbidden,
            "hosting account owner or root access is required",
        )
    })?;
    let account = state
        .assert_can_access_account(&caller, account_id, "terminal.open", true)
        .await?;
    state
        .assert_account_features(&caller, &account, &["terminal"])
        .await?;
    let res = state
        .db_op(
            Some(&caller),
            "terminal.account_ticket",
            json!({ "caller": caller, "account": account, "body": parsed }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn ftp_sessions_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/ftp/sessions",
        "ftp.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["ftp-connections"])
        .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/ftp/sessions", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn ftp_sessions_disconnect(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/ftp/sessions/disconnect",
        "ftp.disconnect",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["ftp-connections"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/ftp/sessions/disconnect", account.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn ftp_anonymous_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/ftp/anonymous",
        "ftp.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["anonymous-ftp"])
        .await?;
    let res = state
        .store_read("ftp.anonymous.get", json!({ "accountId": account.id }))
        .await?;
    Ok(json_response(res))
}

async fn ftp_anonymous_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/account/ftp/anonymous",
        "ftp.write",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["anonymous-ftp"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "ftp.anonymous.put",
            json!({ "accountId": account.id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn ftp_monthly_report(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/ftp/monthly-report",
        "ftp.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["web-stats-ftp"])
        .await?;
    let suffix = q.map(|s| format!("?{s}")).unwrap_or_default();
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/ftp/monthly-report{suffix}", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn account_backups_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/backups",
        "backup.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["backup"])
        .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/backups", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn account_backups_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/backups",
        "backup.create",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["backup"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/backups", account.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn account_backups_preview(
    State(state): State<AppState>,
    Path(backup): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/account/backups/{backup}/preview"),
        "backup.restore",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["backup-restoration"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/backups/{backup}/preview", account.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_backups_restore(
    State(state): State<AppState>,
    Path(backup): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/account/backups/{backup}/restore"),
        "backup.restore",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["backup-restoration"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/backups/{backup}/restore", account.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_backups_download(
    State(state): State<AppState>,
    Path(backup): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/account/backups/{backup}/download"),
        "backup.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["backup"])
        .await?;
    state
        .forward_agent_raw(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/backups/{backup}/download", account.username),
            None,
            None,
        )
        .await
}

async fn account_backups_preview_csv(
    State(state): State<AppState>,
    Path(backup): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/account/backups/{backup}/preview.csv"),
        "backup.restore",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["backup-restoration"])
        .await?;
    state
        .forward_agent_raw(
            Some(&caller),
            Method::GET,
            &format!(
                "/accounts/{}/backups/{backup}/preview.csv",
                account.username
            ),
            None,
            None,
        )
        .await
}

async fn file_restoration_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/file-restoration",
        "backup.restore",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["file-restoration"])
        .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/file-restoration", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn file_restoration_action(
    State(state): State<AppState>,
    Path(action): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !matches!(action.as_str(), "browse" | "preview" | "restore") {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "file restoration action not found",
        ));
    }
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/account/file-restoration/{action}"),
        "backup.restore",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["file-restoration"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/file-restoration/{action}", account.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn website_backups_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/website-backups",
        "backup.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["website-backups"])
        .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/website-backups", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn website_backups_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/website-backups",
        "backup.create",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["website-backups"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/website-backups", account.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn databases_list(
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
        &["includeTrashed", "accountId"],
        "unsupported database workspace selectors",
    )?;
    let include_trashed = match query.get("includeTrashed").map(String::as_str) {
        None => false,
        Some("true") => true,
        Some("false") => false,
        Some(_) => {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "includeTrashed must be true or false",
            ));
        }
    };
    if caller.is_user() {
        if query.contains_key("accountId") {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "unsupported database workspace selectors",
            ));
        }
        let account_id = caller.account_id().unwrap_or_default();
        let account = state
            .assert_can_access_account(&caller, account_id, "database.list", true)
            .await?;
        state
            .assert_account_features(&caller, &account, &["mysql-databases"])
            .await?;
        let ws = state
            .store_read(
                "account.databases",
                json!({ "accountId": account.id, "username": account.username, "includeTrashed": include_trashed }),
            )
            .await?;
        let dbs = ws.get("databases").cloned().unwrap_or_else(|| json!([]));
        return Ok(json_response(json!({
            "context": { "accountId": account.id },
            "databases": dbs,
            "application": { "status": "unverified", "targetVerified": false },
        })));
    }
    let res = state
        .store_read(
            "databases.list_scoped",
            json!({ "caller": caller, "accountId": query.get("accountId"), "includeTrashed": include_trashed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn databases_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    if caller.is_user() {
        ensure_no_query(
            q.as_deref(),
            "database creation does not accept owner selectors",
        )?;
    }
    let mut parsed = parse_json_object(&body)?;
    let req_aid = parsed
        .get("accountId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let acct = resolve_scoped_account_for_body(
        &state,
        &caller,
        req_aid.as_deref(),
        "databases.create",
        &["mysql-databases"],
    )
    .await?;
    parsed.insert("accountId".to_owned(), Value::String(acct.id));
    let res = state
        .store_mutate(
            &caller,
            "databases.create",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn databases_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "database not found",
        ));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let _ = assert_database_item_access(
        &state,
        &caller,
        "databases",
        &id,
        "database not found",
        "databases.delete",
        &["mysql-databases"],
    )
    .await?;
    let res = state
        .store_mutate(
            &caller,
            "databases.purge",
            json!({ "caller": caller, "id": id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn databases_trash(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "database not found",
        ));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let _ = assert_database_item_access(
        &state,
        &caller,
        "databases",
        &id,
        "database not found",
        "databases.trash",
        &["mysql-databases"],
    )
    .await?;
    if caller.is_user() {
        ensure_no_query(
            q.as_deref(),
            "database state changes do not accept owner selectors",
        )?;
    }
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "databases.trash",
            json!({ "caller": caller, "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn databases_restore(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "database not found",
        ));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let _ = assert_database_item_access(
        &state,
        &caller,
        "databases",
        &id,
        "database not found",
        "databases.restore",
        &["mysql-databases"],
    )
    .await?;
    if caller.is_user() {
        ensure_no_query(
            q.as_deref(),
            "database state changes do not accept owner selectors",
        )?;
    }
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "databases.restore",
            json!({ "caller": caller, "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn databases_dump(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let _ = assert_database_item_access(
        &state,
        &caller,
        "databases",
        &id,
        "database not found",
        "databases.dump",
        &["mysql-databases"],
    )
    .await?;
    state
        .forward_agent_raw(
            Some(&caller),
            Method::GET,
            &format!("/databases/{id}/dump"),
            None,
            None,
        )
        .await
}

async fn databases_import(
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
    let _ = assert_database_item_access(
        &state,
        &caller,
        "databases",
        &id,
        "database not found",
        "databases.import",
        &["mysql-databases"],
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "databases.import",
            json!({ "caller": caller, "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn databases_rename(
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
    let _ = assert_database_item_access(
        &state,
        &caller,
        "databases",
        &id,
        "database not found",
        "databases.rename",
        &["mysql-databases"],
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "databases.rename",
            json!({ "caller": caller, "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn databases_maintenance(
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
    let acc = assert_database_item_access(
        &state,
        &caller,
        "databases",
        &id,
        "database not found",
        "database.maintenance",
        &["mysql-databases"],
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/databases/maintenance", acc.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn databases_remote_hosts_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let query = ensure_allowed_single_query(
        q.as_deref(),
        &["accountId"],
        "remote-hosts accepts only accountId",
    )?;
    let target = query
        .get("accountId")
        .map(String::as_str)
        .or_else(|| caller.account_id())
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, "accountId is required"))?;
    let acc = state
        .assert_can_access_account(&caller, target, "database.remote_hosts", true)
        .await?;
    if caller.is_user() {
        state
            .assert_account_features(&caller, &acc, &["mysql-databases"])
            .await?;
    }
    let res = state
        .store_read("databases.remote_hosts.get", json!({ "accountId": acc.id }))
        .await?;
    Ok(json_response(res))
}

async fn databases_remote_hosts_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let query = ensure_allowed_single_query(
        q.as_deref(),
        &["accountId"],
        "remote-hosts accepts only accountId",
    )?;
    let target = query
        .get("accountId")
        .map(String::as_str)
        .or_else(|| caller.account_id())
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, "accountId is required"))?;
    let acc = state
        .assert_can_access_account(&caller, target, "database.remote_hosts", true)
        .await?;
    if caller.is_user() {
        state
            .assert_account_features(&caller, &acc, &["mysql-databases"])
            .await?;
    }
    let parsed = parse_json_object(&body)?;
    reject_unknown_keys(&parsed, &["hosts"], "remote database hosts")?;
    let res = state
        .store_mutate(
            &caller,
            "databases.remote_hosts.put",
            json!({ "accountId": acc.id, "username": acc.username, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn databases_account_remote_hosts_get(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let acc = state
        .assert_can_access_account(&caller, &id, "database.remote_hosts", true)
        .await?;
    if caller.is_user() {
        state
            .assert_account_features(&caller, &acc, &["mysql-databases"])
            .await?;
    }
    let res = state
        .store_read("databases.remote_hosts.get", json!({ "accountId": acc.id }))
        .await?;
    Ok(json_response(res))
}

async fn databases_account_remote_hosts_put(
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
    let acc = state
        .assert_can_access_account(&caller, &id, "database.remote_hosts", true)
        .await?;
    if caller.is_user() {
        state
            .assert_account_features(&caller, &acc, &["mysql-databases"])
            .await?;
    }
    let parsed = parse_json_object(&body)?;
    reject_unknown_keys(&parsed, &["hosts"], "remote database hosts")?;
    let res = state
        .store_mutate(
            &caller,
            "databases.remote_hosts.put",
            json!({ "accountId": acc.id, "username": acc.username, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn databases_repair(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let mut parsed = parse_json_object(&body)?;
    if let Some(db_id) = parsed
        .get("databaseId")
        .and_then(Value::as_str)
        .map(str::to_owned)
    {
        let _ = assert_database_item_access(
            &state,
            &caller,
            "databases",
            &db_id,
            "database not found",
            "databases.repair",
            &["mysql-databases"],
        )
        .await?;
    } else {
        let req_aid = parsed
            .get("accountId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let acct = resolve_scoped_account_for_body(
            &state,
            &caller,
            req_aid.as_deref(),
            "databases.repair",
            &["mysql-databases"],
        )
        .await?;
        parsed.insert("accountId".to_owned(), Value::String(acct.id));
    }
    let res = state
        .store_mutate(
            &caller,
            "databases.repair",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn database_users_list(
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
        &["accountId"],
        "database users accept only accountId",
    )?;
    let scoped_aid = if caller.is_user() {
        ensure_no_query(q.as_deref(), "database users do not accept owner selectors")?;
        let acct = resolve_scoped_account_for_body(
            &state,
            &caller,
            caller.account_id(),
            "databases.users.read",
            &["mysql-databases"],
        )
        .await?;
        Some(acct.id)
    } else if let Some(aid) = query.get("accountId") {
        let acct = state
            .assert_can_access_account(&caller, aid, "databases.users.read", false)
            .await?;
        Some(acct.id)
    } else if caller.is_root() || caller.is_reseller() {
        None
    } else {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "hosting account access is required",
        ));
    };
    let res = state
        .store_read(
            "database_users.list",
            json!({ "caller": caller, "accountId": scoped_aid }),
        )
        .await?;
    Ok(json_response(res))
}

async fn database_users_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    if caller.is_user() {
        ensure_no_query(
            q.as_deref(),
            "database user creation does not accept owner selectors",
        )?;
    }
    let mut parsed = parse_json_object(&body)?;
    let req_aid = parsed
        .get("accountId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let acct = resolve_scoped_account_for_body(
        &state,
        &caller,
        req_aid.as_deref(),
        "databases.users.create",
        &["mysql-databases"],
    )
    .await?;
    parsed.insert("accountId".to_owned(), Value::String(acct.id));
    let res = state
        .store_mutate(
            &caller,
            "database_users.create",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn database_users_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "database user not found",
        ));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let _ = assert_database_item_access(
        &state,
        &caller,
        "databaseUsers",
        &id,
        "database user not found",
        "databases.users.delete",
        &["mysql-databases"],
    )
    .await?;
    let res = state
        .store_mutate(
            &caller,
            "database_users.delete",
            json!({ "caller": caller, "id": id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn database_users_grants(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "database user not found",
        ));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let _ = assert_database_item_access(
        &state,
        &caller,
        "databaseUsers",
        &id,
        "database user not found",
        "databases.users.grants",
        &["mysql-databases"],
    )
    .await?;
    if caller.is_user() {
        ensure_no_query(
            q.as_deref(),
            "database privileges do not accept owner selectors",
        )?;
    }
    let parsed = parse_json_object(&body)?;
    if parsed.get("databaseId").and_then(Value::as_str).is_none() {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "databaseId is required",
        ));
    }
    let res = state
        .store_mutate(
            &caller,
            "database_users.grant",
            json!({ "caller": caller, "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn database_users_password(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "database user not found",
        ));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let _ = assert_database_item_access(
        &state,
        &caller,
        "databaseUsers",
        &id,
        "database user not found",
        "databases.users.password",
        &["mysql-databases"],
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "database_users.password",
            json!({ "caller": caller, "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_db_remote_access_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/database-remote-access",
        "database.remote_hosts",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["remote-database-access"])
        .await?;
    let res = state
        .store_read(
            "account.db_remote_access.get",
            json!({ "accountId": account.id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_db_remote_access_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/database-remote-access",
        "database.remote_hosts",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["remote-database-access"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "account.db_remote_access.post",
            json!({ "accountId": account.id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_database_insights(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/database-insights",
        "database.insights",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["database-insights"])
        .await?;
    let suffix = q.map(|s| format!("?{s}")).unwrap_or_default();
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/database-insights{suffix}", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn account_databases_inspect(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/databases/inspect",
        "database.inspect",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["mysql-databases"])
        .await?;
    let suffix = q.map(|s| format!("?{s}")).unwrap_or_default();
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/databases/inspect{suffix}", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn account_databases_sql_preview(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/databases/sql-preview",
        "database.inspect",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["mysql-databases"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_read(
            "account.databases.sql_preview",
            json!({ "accountId": account.id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_databases_charset(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "database not found",
        ));
    }
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        &format!("/api/account/databases/{id}/charset"),
        "database.modify",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["mysql-databases"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "account.databases.charset",
            json!({ "accountId": account.id, "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn pg_engine_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/database-engines/postgresql",
        "database.list",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["postgresql-databases"])
        .await?;
    let res = state
        .store_read("account.pg.workspace", json!({ "accountId": account.id }))
        .await?;
    Ok(json_response(res))
}

async fn pg_users_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/database-engines/postgresql/users",
        "database_user.create",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["postgresql-databases"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "account.pg.users.create",
            json!({ "accountId": account.id, "body": parsed }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn pg_users_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "PostgreSQL user not found",
        ));
    }
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/account/database-engines/postgresql/users/{id}"),
        "database_user.delete",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["postgresql-databases"])
        .await?;
    let parsed = if body.is_empty() {
        Map::new()
    } else {
        parse_json_object(&body)?
    };
    let res = state
        .store_mutate(
            &caller,
            "account.pg.users.delete",
            json!({ "accountId": account.id, "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn pg_users_password(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "PostgreSQL user not found",
        ));
    }
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/account/database-engines/postgresql/users/{id}/password"),
        "database_user.modify",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["postgresql-databases"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "account.pg.users.password",
            json!({ "accountId": account.id, "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn pg_databases_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/database-engines/postgresql/databases",
        "database.create",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["postgresql-databases"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "account.pg.databases.create",
            json!({ "accountId": account.id, "body": parsed }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn pg_databases_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "PostgreSQL database not found",
        ));
    }
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/account/database-engines/postgresql/databases/{id}"),
        "database.purge",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["postgresql-databases"])
        .await?;
    let parsed = if body.is_empty() {
        Map::new()
    } else {
        parse_json_object(&body)?
    };
    let res = state
        .store_mutate(
            &caller,
            "account.pg.databases.delete",
            json!({ "accountId": account.id, "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn pg_databases_trash(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "PostgreSQL database not found",
        ));
    }
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/account/database-engines/postgresql/databases/{id}/trash"),
        "database.trash",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["postgresql-databases"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "account.pg.databases.trash",
            json!({ "accountId": account.id, "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn pg_databases_restore(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "PostgreSQL database not found",
        ));
    }
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/account/database-engines/postgresql/databases/{id}/restore"),
        "database.restore",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["postgresql-databases"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "account.pg.databases.restore",
            json!({ "accountId": account.id, "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn phpmyadmin_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/database-engines/phpmyadmin",
        "database.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["phpmyadmin"])
        .await?;
    let res = state
        .store_read(
            "account.phpmyadmin.get",
            json!({ "accountId": account.id, "username": account.username }),
        )
        .await?;
    Ok(json_response(res))
}

async fn phpmyadmin_sign_on(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/database-engines/phpmyadmin/sign-on",
        "database.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["phpmyadmin"])
        .await?;
    let parsed = if body.is_empty() {
        Map::new()
    } else {
        parse_json_object(&body)?
    };
    let res = state
        .store_mutate(
            &caller,
            "account.phpmyadmin.sign_on",
            json!({ "accountId": account.id, "username": account.username, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn phppgadmin_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/database-engines/phppgadmin",
        "database.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["phppgadmin"])
        .await?;
    let res = state
        .store_read(
            "account.phppgadmin.get",
            json!({ "accountId": account.id, "username": account.username }),
        )
        .await?;
    Ok(json_response(res))
}

async fn phppgadmin_sign_on(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/database-engines/phppgadmin/sign-on",
        "database.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["phppgadmin"])
        .await?;
    let parsed = if body.is_empty() {
        Map::new()
    } else {
        parse_json_object(&body)?
    };
    let res = state
        .store_mutate(
            &caller,
            "account.phppgadmin.sign_on",
            json!({ "accountId": account.id, "username": account.username, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn service_users_list(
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
        &["accountId"],
        "service-users accepts only accountId",
    )?;
    let scoped_aid = if caller.is_user() {
        let acct = resolve_scoped_account_for_body(
            &state,
            &caller,
            query.get("accountId").map(String::as_str),
            "service_users.read",
            &[],
        )
        .await?;
        Some(acct.id)
    } else if let Some(aid) = query.get("accountId") {
        let acct = state
            .assert_can_access_account(&caller, aid, "service_users.read", false)
            .await?;
        Some(acct.id)
    } else if caller.is_root() {
        None
    } else {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "accountId is required",
        ));
    };
    let res = state
        .store_read(
            "service_users.list_scoped",
            json!({ "caller": caller, "accountId": scoped_aid }),
        )
        .await?;
    Ok(json_response(res))
}

async fn service_users_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    forbid_mailbox_principal(&caller, "hosting account access is required")?;
    let mut parsed = parse_json_object(&body)?;
    let req_aid = parsed
        .get("accountId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let acct = resolve_scoped_account_for_body(
        &state,
        &caller,
        req_aid.as_deref(),
        "service_users.create",
        &[],
    )
    .await?;
    parsed.insert("accountId".to_owned(), Value::String(acct.id));
    let res = state
        .store_mutate(
            &caller,
            "service_users.create",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn service_users_update(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "service user not found",
        ));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let _ = assert_service_user_access(&state, &caller, &id, "service_users.update", &[]).await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "service_users.update",
            json!({ "caller": caller, "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn service_users_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "service user not found",
        ));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let _ = assert_service_user_access(&state, &caller, &id, "service_users.delete", &[]).await?;
    let res = state
        .store_mutate(
            &caller,
            "service_users.delete",
            json!({ "caller": caller, "id": id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_email_disk_usage(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/email/disk-usage",
        "mail.disk_usage",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["email-disk-usage"])
        .await?;
    let suffix = q.map(|s| format!("?{s}")).unwrap_or_default();
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/email/disk-usage{suffix}", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn account_email_disk_usage_cleanup(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/email/disk-usage/cleanup",
        "mail.disk_usage.cleanup",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["email-disk-usage"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/email/disk-usage/cleanup", account.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_email_connect_devices(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/email/connect-devices",
        "mail.connect_devices",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["email-accounts", "connect-devices"])
        .await?;
    let res = state
        .mailbox_op(
            Some(&caller),
            "account.email.connect_devices",
            json!({ "accountId": account.id, "query": q.unwrap_or_default() }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_email_connect_devices_asset(
    State(state): State<AppState>,
    Path(kind): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    if !matches!(kind.as_str(), "autoconfig.xml" | "apple.mobileconfig") {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "device profile not found",
        ));
    }
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/account/email/connect-devices/{kind}"),
        "mail.connect_devices",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["email-accounts", "connect-devices"])
        .await?;
    let suffix = q
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|s| format!("?{s}"))
        .unwrap_or_default();
    let agent_path = format!(
        "/accounts/{}/email/connect-devices/{kind}{suffix}",
        account.username
    );
    state
        .forward_agent_raw(Some(&caller), Method::GET, &agent_path, None, None)
        .await
}

async fn account_email_connect_devices_send(
    State(state): State<AppState>,
    Path(kind): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if kind != "send-instructions" {
        return Err(ApiError::unchanged(ErrorCode::NotFound, "action not found"));
    }
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/email/connect-devices/send-instructions",
        "mail.connect_devices",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["email-accounts", "connect-devices"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .mailbox_op(
            Some(&caller),
            "account.email.connect_devices.send",
            json!({ "accountId": account.id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn email_compat_get(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/email/{rest}"),
        "mail.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["email-accounts"])
        .await?;
    let res = state
        .store_read(
            "account.email.compat",
            json!({ "accountId": account.id, "method": "GET", "path": rest, "query": q.unwrap_or_default() }),
        )
        .await?;
    Ok(json_response(res))
}

async fn email_compat_post(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/email/{rest}"),
        "mail.write",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["email-accounts"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "account.email.compat",
            json!({ "accountId": account.id, "method": "POST", "path": rest, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn pgp_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/pgp",
        "pgp.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["email-encryption"])
        .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/pgp", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn pgp_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/pgp",
        "pgp.create",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["email-encryption"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/pgp", account.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn pgp_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        "/api/account/pgp",
        "pgp.delete",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["email-encryption"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::DELETE,
            &format!("/accounts/{}/pgp", account.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn pgp_public(
    State(state): State<AppState>,
    Path(fingerprint): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/account/pgp/{fingerprint}/public"),
        "pgp.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["email-encryption"])
        .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/pgp/{fingerprint}/public", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn account_mailx_get(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/account/mailx/{rest}"),
        "mailx.read",
    )
    .await?;
    let res = state
        .store_read(
            "account.mailx.dispatch",
            json!({ "caller": caller, "accountId": account.id, "method": "GET", "path": rest, "query": q.unwrap_or_default() }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_mailx_post(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/account/mailx/{rest}"),
        "mailx.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "account.mailx.dispatch",
            json!({ "caller": caller, "accountId": account.id, "method": "POST", "path": rest, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_mailx_put(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        &format!("/api/account/mailx/{rest}"),
        "mailx.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "account.mailx.dispatch",
            json!({ "caller": caller, "accountId": account.id, "method": "PUT", "path": rest, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn mail_domain_forwarders_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(
        &state,
        &caller,
        "mail.domain_forwarders.read",
        &["domain-forwarders"],
    )
    .await?;
    let res = state
        .store_read("mail.domain_forwarders.list", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn mail_domain_forwarders_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(
        &state,
        &caller,
        "mail.domain_forwarders.write",
        &["domain-forwarders"],
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "mail.domain_forwarders.create",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn mail_domain_forwarders_delete_query(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(
        &state,
        &caller,
        "mail.domain_forwarders.write",
        &["domain-forwarders"],
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "mail.domain_forwarders.delete",
            json!({ "caller": caller, "query": q.unwrap_or_default(), "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn mail_domain_forwarders_delete_path(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(
        &state,
        &caller,
        "mail.domain_forwarders.write",
        &["domain-forwarders"],
    )
    .await?;
    let res = state
        .store_mutate(
            &caller,
            "mail.domain_forwarders.delete",
            json!({ "caller": caller, "id": id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn mail_forwarders_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(&state, &caller, "mail.forwarders.read", &["forwarders"]).await?;
    let res = state
        .store_read("mail.forwarders.list", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn mail_forwarders_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(&state, &caller, "mail.forwarders.write", &["forwarders"]).await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "mail.forwarders.create",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn mail_forwarders_delete_query(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(&state, &caller, "mail.forwarders.write", &["forwarders"]).await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "mail.forwarders.delete",
            json!({ "caller": caller, "query": q.unwrap_or_default(), "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn mail_forwarders_delete_path(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(&state, &caller, "mail.forwarders.write", &["forwarders"]).await?;
    let res = state
        .store_mutate(
            &caller,
            "mail.forwarders.delete",
            json!({ "caller": caller, "id": id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn mail_default_addresses_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(
        &state,
        &caller,
        "mail.default_addresses.read",
        &["email-accounts"],
    )
    .await?;
    let res = state
        .store_read(
            "mail.default_addresses.get",
            json!({ "caller": caller, "query": q.unwrap_or_default() }),
        )
        .await?;
    Ok(json_response(res))
}

async fn mail_default_addresses_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(
        &state,
        &caller,
        "mail.default_addresses.write",
        &["email-accounts"],
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    reject_unknown_keys(
        &parsed,
        &["domain", "kind", "destination"],
        "default address",
    )?;
    let res = state
        .store_mutate(
            &caller,
            "mail.default_addresses.put",
            json!({ "caller": caller, "query": q.unwrap_or_default(), "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn mail_mailing_lists_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(
        &state,
        &caller,
        "mail.mailing_lists.read",
        &["mailing-lists"],
    )
    .await?;
    let res = state
        .store_read("mail.mailing_lists.list", json!({ "caller": caller }))
        .await?;
    Ok(json_response(res))
}

async fn mail_mailing_lists_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(
        &state,
        &caller,
        "mail.mailing_lists.write",
        &["mailing-lists"],
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    if parsed.contains_key("memberAuthorities") {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "mailing list ownership metadata cannot be supplied",
        ));
    }
    let res = state
        .store_mutate(
            &caller,
            "mail.mailing_lists.create",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn mail_mailing_lists_delete_query(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(
        &state,
        &caller,
        "mail.mailing_lists.write",
        &["mailing-lists"],
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "mail.mailing_lists.delete",
            json!({ "caller": caller, "query": q.unwrap_or_default(), "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn mail_mailing_lists_delete_path(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(
        &state,
        &caller,
        "mail.mailing_lists.write",
        &["mailing-lists"],
    )
    .await?;
    let res = state
        .store_mutate(
            &caller,
            "mail.mailing_lists.delete",
            json!({ "caller": caller, "id": id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn mail_mailing_lists_password(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "mailing list not found",
        ));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(
        &state,
        &caller,
        "mail.mailing_lists.write",
        &["mailing-lists"],
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "mail.mailing_lists.password",
            json!({ "caller": caller, "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn mail_mailing_lists_moderation_get(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "mailing list not found",
        ));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(
        &state,
        &caller,
        "mail.mailing_lists.read",
        &["mailing-lists"],
    )
    .await?;
    let mut res = state
        .store_read(
            "mail.mailing_lists.moderation.get",
            json!({ "caller": caller, "id": id }),
        )
        .await?;
    let account_id = res
        .get("list")
        .and_then(|l| l.get("accountId"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let address = res
        .get("list")
        .and_then(|l| l.get("listAddress").or_else(|| l.get("address")))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    state
        .assert_can_access_account(&caller, &account_id, "mail.mailing_lists.read", true)
        .await?;
    let host_status = state
        .mailbox_op(
            Some(&caller),
            "webmail.mailing_lists.moderation",
            json!({
                "accountId": account_id,
                "mailbox": address,
                "body": { "address": address, "call": { "op": "status" } },
            }),
        )
        .await;
    if let Some(obj) = res.as_object_mut() {
        match host_status {
            Ok(st) => {
                let ready = st.get("ready").and_then(Value::as_bool);
                let active = st.get("active").and_then(Value::as_bool);
                obj.insert(
                    "host".to_owned(),
                    json!({ "state": "connected", "ready": ready, "active": active }),
                );
            }
            Err(_) => {
                obj.insert(
                    "host".to_owned(),
                    json!({ "state": "unavailable", "ready": null, "active": null }),
                );
            }
        }
    }
    Ok(json_response(res))
}

async fn mail_mailing_lists_moderation_put(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "mailing list not found",
        ));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(
        &state,
        &caller,
        "mail.mailing_lists.write",
        &["mailing-lists"],
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    reject_unknown_keys(
        &parsed,
        &[
            "moderation",
            "selfSubscription",
            "policy",
            "expectedRevision",
        ],
        "mailing list moderation",
    )?;
    let existing = state
        .store_read(
            "mail.mailing_lists.moderation.get",
            json!({ "caller": caller, "id": id }),
        )
        .await?;
    let account_id = existing
        .get("list")
        .and_then(|l| l.get("accountId"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    state
        .assert_can_access_account(&caller, &account_id, "mail.mailing_lists.write", true)
        .await?;
    let res = state
        .store_mutate(
            &caller,
            "mail.mailing_lists.moderation.put",
            json!({ "caller": caller, "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn mail_mailing_lists_moderation_queue(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "mailing list not found",
        ));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(
        &state,
        &caller,
        "mail.mailing_lists.write",
        &["mailing-lists"],
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    reject_unknown_keys(&parsed, &["op", "args"], "mailing list queue")?;
    let existing = state
        .store_read(
            "mail.mailing_lists.moderation.get",
            json!({ "caller": caller, "id": id }),
        )
        .await?;
    let account_id = existing
        .get("list")
        .and_then(|l| l.get("accountId"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let address = existing
        .get("list")
        .and_then(|l| l.get("listAddress").or_else(|| l.get("address")))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    state
        .assert_can_access_account(&caller, &account_id, "mail.mailing_lists.write", true)
        .await?;
    let res = state
        .mailbox_op(
            Some(&caller),
            "webmail.mailing_lists.moderation",
            json!({
                "accountId": account_id,
                "mailbox": address,
                "body": { "address": address, "call": parsed },
            }),
        )
        .await?;
    Ok(json_response(res))
}

async fn mail_filters_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(&state, &caller, "mail.filters.read", &["email-filters"]).await?;
    let res = state
        .store_read(
            "mail.filters.list",
            json!({ "caller": caller, "query": q.unwrap_or_default() }),
        )
        .await?;
    Ok(json_response(res))
}

async fn mail_filters_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(&state, &caller, "mail.filters.write", &["email-filters"]).await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "mail.filters.create",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn mail_filters_reorder(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(&state, &caller, "mail.filters.write", &["email-filters"]).await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "mail.filters.reorder",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn mail_filters_test(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(&state, &caller, "mail.filters.read", &["email-filters"]).await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_read(
            "mail.filters.test",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn mail_filters_patch(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(&state, &caller, "mail.filters.write", &["email-filters"]).await?;
    if caller.is_user() {
        let filters_val = state
            .store_read("mail.filters.list", json!({ "caller": caller }))
            .await?;
        let owned = filters_val
            .get("filters")
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                arr.iter()
                    .any(|f| f.get("id").and_then(Value::as_str) == Some(id.as_str()))
            });
        if !owned {
            return Err(ApiError::unchanged(
                ErrorCode::NotFound,
                "email filter not found",
            ));
        }
    }
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "mail.filters.update",
            json!({ "caller": caller, "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn mail_filters_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(&state, &caller, "mail.filters.write", &["email-filters"]).await?;
    if caller.is_user() {
        let filters_val = state
            .store_read("mail.filters.list", json!({ "caller": caller }))
            .await?;
        let owned = filters_val
            .get("filters")
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                arr.iter()
                    .any(|f| f.get("id").and_then(Value::as_str) == Some(id.as_str()))
            });
        if !owned {
            return Err(ApiError::unchanged(
                ErrorCode::NotFound,
                "email filter not found",
            ));
        }
    }
    let res = state
        .store_mutate(
            &caller,
            "mail.filters.delete",
            json!({ "caller": caller, "id": id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn mail_autoresponders_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(
        &state,
        &caller,
        "mail.autoresponders.read",
        &["autoresponders"],
    )
    .await?;
    let res = state
        .store_read(
            "mail.autoresponders.get",
            json!({ "caller": caller, "query": q.unwrap_or_default() }),
        )
        .await?;
    Ok(json_response(res))
}

async fn mail_autoresponders_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(
        &state,
        &caller,
        "mail.autoresponders.write",
        &["autoresponders"],
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "mail.autoresponders.put",
            json!({ "caller": caller, "query": q.unwrap_or_default(), "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn mail_autoresponders_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(
        &state,
        &caller,
        "mail.autoresponders.write",
        &["autoresponders"],
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "mail.autoresponders.delete",
            json!({ "caller": caller, "query": q.unwrap_or_default(), "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn mail_spam_settings_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(
        &state,
        &caller,
        "mail.spam_settings.read",
        &["spam-filters"],
    )
    .await?;
    let res = state
        .store_read(
            "mail.spam_settings.get",
            json!({ "caller": caller, "query": q.unwrap_or_default() }),
        )
        .await?;
    Ok(json_response(res))
}

async fn mail_spam_settings_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(
        &state,
        &caller,
        "mail.spam_settings.write",
        &["spam-filters"],
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    reject_unknown_keys(
        &parsed,
        &[
            "enabled",
            "rewriteSubjectScore",
            "addHeaderScore",
            "greylistScore",
            "rejectScore",
            "spamBoxEnabled",
            "autoDeleteSpam",
            "autoDeleteScore",
            "allowlist",
            "blocklist",
        ],
        "spam settings",
    )?;
    let res = state
        .store_mutate(
            &caller,
            "mail.spam_settings.put",
            json!({ "caller": caller, "query": q.unwrap_or_default(), "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn mail_import_csv(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(&state, &caller, "mail.import.write", &["email-accounts"]).await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "mail.import_csv",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn mail_quarantine_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(
        &state,
        &caller,
        "mail.quarantine.read",
        &["spam-quarantine"],
    )
    .await?;
    let res = state
        .store_read(
            "mail.quarantine.list",
            json!({ "caller": caller, "query": q.unwrap_or_default() }),
        )
        .await?;
    Ok(json_response(res))
}

async fn mail_quarantine_release(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(
        &state,
        &caller,
        "mail.quarantine.write",
        &["spam-quarantine"],
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "mail.quarantine.release",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn mail_quarantine_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(
        &state,
        &caller,
        "mail.quarantine.write",
        &["spam-quarantine"],
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "mail.quarantine.delete",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn mail_quarantine_expire(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(
        &state,
        &caller,
        "mail.quarantine.write",
        &["spam-quarantine"],
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "mail.quarantine.expire",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn mail_boxtrapper_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(
        &state,
        &caller,
        "mail.boxtrapper.read",
        &["sender-verification"],
    )
    .await?;
    let req_aid = super::parse_query_pairs(q.as_deref())
        .into_iter()
        .find(|(k, _)| k == "accountId")
        .map(|(_, v)| v)
        .filter(|v| !v.is_empty());
    let resolved_aid = if let Some(ref aid) = req_aid {
        Some(
            state
                .assert_can_access_account(&caller, aid, "mail.boxtrapper.read", true)
                .await?
                .id,
        )
    } else {
        caller.account_id().map(str::to_owned)
    };
    let res = state
        .store_read(
            "mail.boxtrapper.list",
            json!({ "caller": caller, "accountId": resolved_aid }),
        )
        .await?;
    Ok(json_response(res))
}

async fn resolve_owned_boxtrapper_mailbox(
    state: &AppState,
    caller: &CallerContext,
    mailbox: &str,
    action: &str,
) -> Result<(String, String), ApiError> {
    let normalized = mailbox.trim().to_ascii_lowercase();
    if !normalized.contains('@') || normalized.len() > 254 {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "a valid mailbox address is required",
        ));
    }
    let su = state
        .find_service_user_by_login(&normalized)
        .await?
        .filter(|s| s.services.email)
        .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "mailbox not found"))?;
    let acct = state
        .assert_can_access_account(caller, &su.account_id, action, true)
        .await?;
    if caller.is_user() {
        state
            .assert_account_features(caller, &acct, &["email-accounts", "sender-verification"])
            .await?;
    }
    Ok((acct.id, normalized))
}

async fn mail_boxtrapper_get(
    State(state): State<AppState>,
    Path(mailbox): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(
        &state,
        &caller,
        "mail.boxtrapper.read",
        &["sender-verification"],
    )
    .await?;
    let (account_id, mbx) =
        resolve_owned_boxtrapper_mailbox(&state, &caller, &mailbox, "mail.boxtrapper.read").await?;
    let res = state
        .mailbox_op(
            Some(&caller),
            "webmail.boxtrapper.read",
            json!({ "accountId": account_id, "mailbox": mbx }),
        )
        .await?;
    Ok(json_response(res))
}

async fn mail_boxtrapper_put(
    State(state): State<AppState>,
    Path(mailbox): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(
        &state,
        &caller,
        "mail.boxtrapper.write",
        &["sender-verification"],
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    reject_unknown_keys(&parsed, &["config", "expectedRevision"], "boxtrapper")?;
    let (account_id, mbx) =
        resolve_owned_boxtrapper_mailbox(&state, &caller, &mailbox, "mail.boxtrapper.write")
            .await?;
    let res = state
        .mailbox_op(
            Some(&caller),
            "webmail.boxtrapper.update",
            json!({ "accountId": account_id, "mailbox": mbx, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn mail_boxtrapper_queue(
    State(state): State<AppState>,
    Path(mailbox): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    assert_mail_panel_caller(
        &state,
        &caller,
        "mail.boxtrapper.write",
        &["sender-verification"],
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    reject_unknown_keys(&parsed, &["op", "args"], "boxtrapper queue")?;
    let (account_id, mbx) =
        resolve_owned_boxtrapper_mailbox(&state, &caller, &mailbox, "mail.boxtrapper.write")
            .await?;
    let res = state
        .mailbox_op(
            Some(&caller),
            "webmail.boxtrapper.queue",
            json!({ "accountId": account_id, "mailbox": mbx, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_certificates_list(
    State(state): State<AppState>,
    Path(account): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let acc = state
        .assert_can_access_account(&caller, &account, "ssl.read", true)
        .await?;
    state
        .assert_account_features(&caller, &acc, &["ssl-install"])
        .await?;
    let res = state
        .store_read("certificates.list", json!({ "accountId": acc.id }))
        .await?;
    Ok(json_response(res))
}

async fn account_certificates_create(
    State(state): State<AppState>,
    Path(account): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let acc = state
        .assert_can_access_account(&caller, &account, "ssl.create", true)
        .await?;
    state
        .assert_account_features(&caller, &acc, &["ssl-install"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "certificates.create",
            json!({ "accountId": acc.id, "body": parsed }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn account_certificates_install(
    State(state): State<AppState>,
    Path(account): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let acc = state
        .assert_can_access_account(&caller, &account, "ssl.install", true)
        .await?;
    state
        .assert_account_features(&caller, &acc, &["ssl-install"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "certificates.install",
            json!({ "accountId": acc.id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_certificates_delete(
    State(state): State<AppState>,
    Path((account, id)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "certificate not found",
        ));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let acc = state
        .assert_can_access_account(&caller, &account, "ssl.delete", true)
        .await?;
    state
        .assert_account_features(&caller, &acc, &["ssl-install"])
        .await?;
    let res = state
        .store_mutate(
            &caller,
            "certificates.delete",
            json!({ "accountId": acc.id, "id": id }),
        )
        .await?;
    Ok(json_response(res))
}

fn validate_ssl_kind(kind: &str) -> Result<&'static str, ApiError> {
    match kind {
        "keys" => Ok("ssl-private-keys"),
        "csrs" => Ok("ssl-csrs"),
        "certificates" => Ok("ssl-certificates"),
        _ => Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "SSL resource not found",
        )),
    }
}

async fn account_ssl_list(
    State(state): State<AppState>,
    Path(account): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let acc = state
        .assert_can_access_account(&caller, &account, "ssl.read", true)
        .await?;
    state
        .assert_account_features(&caller, &acc, &["ssl-certificates"])
        .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/ssl", acc.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn account_ssl_create(
    State(state): State<AppState>,
    Path((account, kind)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let tool = validate_ssl_kind(&kind)?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let acc = state
        .assert_can_access_account(&caller, &account, "ssl.create", true)
        .await?;
    state
        .assert_account_features(&caller, &acc, &[tool])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/ssl/{kind}", acc.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn account_ssl_get(
    State(state): State<AppState>,
    Path((account, kind, id)): Path<(String, String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let tool = validate_ssl_kind(&kind)?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let acc = state
        .assert_can_access_account(&caller, &account, "ssl.read", true)
        .await?;
    state
        .assert_account_features(&caller, &acc, &[tool])
        .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/ssl/{kind}/{id}", acc.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn account_ssl_rename(
    State(state): State<AppState>,
    Path((account, kind, id)): Path<(String, String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let tool = validate_ssl_kind(&kind)?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let acc = state
        .assert_can_access_account(&caller, &account, "ssl.update", true)
        .await?;
    state
        .assert_account_features(&caller, &acc, &[tool])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::PATCH,
            &format!("/accounts/{}/ssl/{kind}/{id}", acc.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_ssl_delete(
    State(state): State<AppState>,
    Path((account, kind, id)): Path<(String, String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let tool = validate_ssl_kind(&kind)?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let acc = state
        .assert_can_access_account(&caller, &account, "ssl.delete", true)
        .await?;
    state
        .assert_account_features(&caller, &acc, &[tool])
        .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::DELETE,
            &format!("/accounts/{}/ssl/{kind}/{id}", acc.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn owner_ssl_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/ssl",
        "ssl.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["ssl-certificates"])
        .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/ssl", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn owner_ssl_compat_get(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/ssl/{rest}"),
        "ssl.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["ssl-certificates"])
        .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/ssl/{rest}", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn owner_ssl_compat_post(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/ssl/{rest}"),
        "ssl.create",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["ssl-certificates"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/ssl/{rest}", account.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_cron_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/cron",
        "cron.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["cron-jobs"])
        .await?;
    let res = state
        .store_read("cron.list", json!({ "accountId": account.id }))
        .await?;
    Ok(json_response(res))
}

async fn account_cron_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/cron",
        "cron.create",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["cron-jobs"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "cron.create",
            json!({ "accountId": account.id, "body": parsed }),
        )
        .await?;
    Ok(json_status(res, StatusCode::CREATED))
}

async fn account_cron_preview(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/cron/preview",
        "cron.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["cron-jobs"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_read(
            "cron.preview",
            json!({ "accountId": account.id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_cron_mailto_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/cron/mailto",
        "cron.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["cron-jobs"])
        .await?;
    let res = state
        .store_read("cron.mailto.get", json!({ "accountId": account.id }))
        .await?;
    Ok(json_response(res))
}

async fn account_cron_mailto_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/account/cron/mailto",
        "cron.write",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["cron-jobs"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "cron.mailto.put",
            json!({ "accountId": account.id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_cron_patch(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "cron job not found",
        ));
    }
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PATCH,
        &format!("/api/account/cron/{id}"),
        "cron.update",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["cron-jobs"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "cron.update",
            json!({ "accountId": account.id, "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_cron_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "cron job not found",
        ));
    }
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/account/cron/{id}"),
        "cron.delete",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["cron-jobs"])
        .await?;
    let res = state
        .store_mutate(
            &caller,
            "cron.delete",
            json!({ "accountId": account.id, "id": id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_cron_status(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "cron job not found",
        ));
    }
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/account/cron/{id}/status"),
        "cron.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["cron-jobs"])
        .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/cron/{id}/status", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn account_cron_run(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "cron job not found",
        ));
    }
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/account/cron/{id}/run"),
        "cron.run",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["cron-jobs"])
        .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/cron/{id}/run", account.username),
            Some(json!({})),
        )
        .await?;
    Ok(json_response(res))
}

async fn cron_compat_get(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/cron/{rest}"),
        "cron.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["cron-jobs"])
        .await?;
    let res = state
        .store_read(
            "cron.compat",
            json!({ "accountId": account.id, "path": rest }),
        )
        .await?;
    Ok(json_response(res))
}

async fn cron_compat_post(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/cron/{rest}"),
        "cron.write",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["cron-jobs"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "cron.compat",
            json!({ "accountId": account.id, "path": rest, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_git_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/git",
        "git.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["git-version-control"])
        .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/git", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn account_git_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/git",
        "git.write",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["git-version-control"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/git", account.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_git_view(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/git/view",
        "git.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["git-version-control", "gitweb"])
        .await?;
    let suffix = q.map(|s| format!("?{s}")).unwrap_or_default();
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/git/view{suffix}", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn log_settings_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/logs/settings",
        "logs.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["raw-access"])
        .await?;
    let res = state
        .store_read("logs.settings.get", json!({ "accountId": account.id }))
        .await?;
    Ok(json_response(res))
}

async fn log_settings_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/account/logs/settings",
        "logs.write",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["raw-access"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "logs.settings.put",
            json!({ "accountId": account.id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn log_archives_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/logs/archives",
        "logs.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["raw-access"])
        .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/logs/archives", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn log_archive_download(
    State(state): State<AppState>,
    Path(archive): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    if !archive.ends_with(".gz") || archive.contains('/') || archive.contains("..") {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "invalid log archive name",
        ));
    }
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/account/logs/archives/{archive}"),
        "logs.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["raw-access"])
        .await?;
    state
        .forward_agent_raw(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/logs/archives/{archive}", account.username),
            None,
            None,
        )
        .await
}

async fn domain_access_log(
    State(state): State<AppState>,
    Path(domain_id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&domain_id) {
        return Err(ApiError::unchanged(ErrorCode::NotFound, "domain not found"));
    }
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/account/logs/{domain_id}/access"),
        "logs.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["raw-access"])
        .await?;
    let suffix = q.map(|s| format!("?{s}")).unwrap_or_default();
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!(
                "/accounts/{}/logs/{domain_id}/access{suffix}",
                account.username
            ),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn domain_access_log_download(
    State(state): State<AppState>,
    Path(domain_id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&domain_id) {
        return Err(ApiError::unchanged(ErrorCode::NotFound, "domain not found"));
    }
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/account/logs/{domain_id}/access/download"),
        "logs.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["raw-access"])
        .await?;
    state
        .forward_agent_raw(
            Some(&caller),
            Method::GET,
            &format!(
                "/accounts/{}/logs/{domain_id}/access/download",
                account.username
            ),
            None,
            None,
        )
        .await
}

async fn domain_error_log(
    State(state): State<AppState>,
    Path(domain_id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    if !is_canonical_uuid(&domain_id) {
        return Err(ApiError::unchanged(ErrorCode::NotFound, "domain not found"));
    }
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/account/logs/{domain_id}/error"),
        "logs.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["errors"])
        .await?;
    let suffix = q.map(|s| format!("?{s}")).unwrap_or_default();
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!(
                "/accounts/{}/logs/{domain_id}/error{suffix}",
                account.username
            ),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn account_web_stats_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (_caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/web-stats",
        "analytics.read",
    )
    .await?;
    let res = state
        .store_read("web_stats.account.get", json!({ "accountId": account.id }))
        .await?;
    Ok(json_response(res))
}

async fn account_web_stats_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/account/web-stats",
        "analytics.write",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["metrics-editor"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "web_stats.account.put",
            json!({ "accountId": account.id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_webalizer_asset(
    State(state): State<AppState>,
    Path((scheme, domain, file)): Path<(String, String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    if !matches!(scheme.as_str(), "http" | "https") {
        return Err(ApiError::unchanged(ErrorCode::NotFound, "report not found"));
    }
    let _ = normalize_domain_name(&domain)?;
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/account/web-stats/webalizer/{scheme}/{domain}/{file}"),
        "analytics.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["web-stats-webalizer"])
        .await?;
    state
        .forward_agent_raw(
            Some(&caller),
            Method::GET,
            &format!(
                "/accounts/{}/web-stats/webalizer/{scheme}/{domain}/{file}",
                account.username
            ),
            None,
            None,
        )
        .await
}

async fn account_resources_live(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/resources/live",
        "accounts.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["resource-usage"])
        .await?;
    let suffix = q.map(|s| format!("?{s}")).unwrap_or_default();
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/resources/live{suffix}", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn account_resources_folders(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/resources/folders",
        "accounts.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["resource-usage"])
        .await?;
    match state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!(
                "/host/workspace/account-folders?username={}",
                account.username
            ),
            None,
        )
        .await
    {
        Ok(res) => Ok(json_response(res)),
        Err(err) if err.code == "SERVICE_UNAVAILABLE" => Ok(json_response(json!({
            "state": "unavailable",
            "totalBytes": Value::Null,
            "truncated": false,
            "folders": []
        }))),
        Err(err) => Err(err),
    }
}

async fn account_site_health(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/site-health",
        "health.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["account-health-overview"])
        .await?;
    let res = state
        .store_read("account.site_health", json!({ "accountId": account.id }))
        .await?;
    Ok(json_response(res))
}

async fn traffic_monitor_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/traffic-monitor",
        "analytics.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["traffic-monitor"])
        .await?;
    let suffix = q.map(|s| format!("?{s}")).unwrap_or_default();
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/traffic-monitor{suffix}", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn traffic_monitor_block_ip(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/traffic-monitor/block-ip",
        "edge.write",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["traffic-monitor", "ip-blocker"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "account.traffic_monitor.block_ip",
            json!({ "accountId": account.id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn analytics_io_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    forbid_mailbox_principal(&caller, "hosting account access is required")?;
    let snap = state
        .forward_agent_json(Some(&caller), Method::GET, "/analytics/io", None)
        .await?;
    let res = state
        .store_read(
            "analytics.io_filter",
            json!({ "caller": caller, "snapshot": snap }),
        )
        .await?;
    Ok(json_response(res))
}

async fn analytics_websites_get(
    State(state): State<AppState>,
    Path(domain_id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    if !is_canonical_uuid(&domain_id) {
        return Err(ApiError::unchanged(ErrorCode::NotFound, "domain not found"));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let _ = assert_domain_access(&state, &caller, &domain_id, "analytics.websites", &[]).await?;
    let query = ensure_allowed_single_query(
        q.as_deref(),
        &["window"],
        "website analytics accepts only window",
    )?;
    let window = query.get("window").map(String::as_str).unwrap_or("24h");
    let res = state
        .store_read(
            "analytics.websites",
            json!({ "caller": caller, "domainId": domain_id, "window": window }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_optimize_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/optimize",
        "optimize.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["optimize-website"])
        .await?;
    let res = state
        .store_read("account.optimize", json!({ "accountId": account.id }))
        .await?;
    Ok(json_response(res))
}

async fn account_php_ini_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/php/ini",
        "php.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["multiphp-ini-editor"])
        .await?;
    let res = state
        .store_read(
            "account.php_ini.get",
            json!({ "accountId": account.id, "query": q.unwrap_or_default() }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_php_ini_preview(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/php/ini/preview",
        "php.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["multiphp-ini-editor"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_read(
            "account.php_ini.preview",
            json!({ "accountId": account.id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_php_ini_apply(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/php/ini/apply",
        "php.write",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["multiphp-ini-editor"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "account.php_ini.apply",
            json!({ "accountId": account.id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_packages_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/packages",
        "packages.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["php-pear-packages"])
        .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/packages", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn account_packages_install(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/packages",
        "packages.write",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["php-pear-packages"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/packages", account.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_server_information(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/server-information",
        "server_info.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["xpanel-server-information"])
        .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/server-information", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn account_perl_modules_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/perl-modules",
        "perl_modules.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["perl-modules"])
        .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/perl-modules", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn account_perl_modules_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/perl-modules",
        "perl_modules.write",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["perl-modules"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/perl-modules", account.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_perl_modules_log(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/perl-modules/log",
        "perl_modules.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["perl-modules"])
        .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/perl-modules/log", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn account_perl_modules_search(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/perl-modules/search",
        "perl_modules.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["perl-modules"])
        .await?;
    let suffix = q.map(|s| format!("?{s}")).unwrap_or_default();
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/perl-modules/search{suffix}", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn account_images_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/images",
        "images.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["images"])
        .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/images", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn account_images_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/images",
        "images.write",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["images"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/images", account.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_waf_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/sec/waf",
        "waf.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["modsecurity"])
        .await?;
    let res = state
        .store_read("account.waf.get", json!({ "accountId": account.id }))
        .await?;
    Ok(json_response(res))
}

async fn account_waf_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::PUT,
        "/api/account/sec/waf",
        "waf.write",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["modsecurity"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "account.waf.put",
            json!({ "accountId": account.id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_ip_blocker_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/ip-blocker",
        "edge.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["ip-blocker"])
        .await?;
    let res = state
        .store_read("account.ip_blocker.get", json!({ "accountId": account.id }))
        .await?;
    Ok(json_response(res))
}

async fn account_ip_blocker_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/ip-blocker",
        "edge.write",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["ip-blocker"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "account.ip_blocker.post",
            json!({ "accountId": account.id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_edge_cache_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/edge-cache",
        "edge.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["nginx-cache-control"])
        .await?;
    let res = state
        .store_read("account.edge_cache.get", json!({ "accountId": account.id }))
        .await?;
    Ok(json_response(res))
}

async fn account_edge_cache_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/edge-cache",
        "edge.write",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["nginx-cache-control"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "account.edge_cache.post",
            json!({ "accountId": account.id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_leech_protection_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/leech-protection",
        "edge.read",
    )
    .await?;
    state
        .assert_account_features(
            &caller,
            &account,
            &["directory-privacy", "leech-protection"],
        )
        .await?;
    let res = state
        .store_read(
            "account.leech_protection.get",
            json!({ "accountId": account.id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_leech_protection_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/leech-protection",
        "edge.write",
    )
    .await?;
    state
        .assert_account_features(
            &caller,
            &account,
            &["directory-privacy", "leech-protection"],
        )
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "account.leech_protection.post",
            json!({ "accountId": account.id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_cloudflare_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/sec/cloudflare",
        "cloudflare.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["cloudflare-account"])
        .await?;
    let res = state
        .store_read("account.cloudflare.get", json!({ "accountId": account.id }))
        .await?;
    Ok(json_response(res))
}

async fn account_cloudflare_zone(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/sec/cloudflare/zone",
        "cloudflare.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["cloudflare-account"])
        .await?;
    let res = state
        .store_read(
            "account.cloudflare.zone",
            json!({ "accountId": account.id, "query": q.unwrap_or_default() }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_cloudflare_purge(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/sec/cloudflare/purge",
        "cloudflare.purge",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["cloudflare-account"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "account.cloudflare.purge",
            json!({ "accountId": account.id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_virus_scan_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/virus-scan",
        "virus_scan.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["virus-scanner"])
        .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/virus-scan", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn account_virus_scan_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/virus-scan",
        "virus_scan.run",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["virus-scanner"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/virus-scan", account.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_network_tool(
    State(state): State<AppState>,
    Path(tool): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    if !matches!(tool.as_str(), "dns" | "ping" | "traceroute" | "port") {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "network tool not found",
        ));
    }
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/account/network-tools/{tool}"),
        "network_tools.run",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["track-dns"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/network-tools/{tool}", account.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_developer_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/developer",
        "developer.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["api-shell"])
        .await?;
    let res = state
        .store_read("developer.account.get", json!({ "accountId": account.id }))
        .await?;
    Ok(json_response(res))
}

async fn account_developer_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/developer",
        "developer.write",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["api-shell"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "developer.account.post",
            json!({ "accountId": account.id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_developer_functions(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/developer/functions",
        "developer.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["api-shell"])
        .await?;
    let res = state
        .store_read("developer.functions", json!({ "surface": "xpanel" }))
        .await?;
    Ok(json_response(res))
}

async fn account_developer_openapi(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/developer/openapi",
        "developer.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["api-shell"])
        .await?;
    let res = state
        .store_read("developer.openapi", json!({ "surface": "xpanel" }))
        .await?;
    Ok(json_response(res))
}

async fn account_developer_call(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/developer/call",
        "developer.call",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["api-shell"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "developer.call",
            json!({ "surface": "xpanel", "caller": caller, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_runtime_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/runtime",
        "runtime.read",
    )
    .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/runtime", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn account_runtime_mutate(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/runtime",
        "runtime.write",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/runtime", account.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_runtime_log(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/runtime/log",
        "runtime.read",
    )
    .await?;
    let suffix = q.map(|s| format!("?{s}")).unwrap_or_default();
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/runtime/log{suffix}", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn account_applications_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/applications",
        "applications.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["application-manager"])
        .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/applications", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn account_applications_jobs(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/applications/jobs",
        "applications.write",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["application-manager"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/applications/jobs", account.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_applications_recover(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/applications/recover",
        "applications.write",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["application-manager"])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/applications/recover", account.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    Ok(json_response(res))
}

fn web_apps_replaced_error() -> ApiError {
    let mut detail = std::collections::BTreeMap::new();
    detail.insert(
        "reason".to_owned(),
        Value::String("application_route_replaced".to_owned()),
    );
    detail.insert("stateChanged".to_owned(), Value::Bool(false));
    detail.insert("nativeApplied".to_owned(), Value::Bool(false));
    ApiError::with_detail(
        ErrorCode::PreconditionFailed,
        "applications are changed through the account applications page or /api/server/site-software/instances",
        detail,
    )
}

async fn apps_list(
    State(state): State<AppState>,
    Path(account): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let acc = state
        .assert_can_access_account(&caller, &account, "apps.manage", true)
        .await?;
    if caller.is_user() {
        state
            .assert_account_features(&caller, &acc, &["web-apps"])
            .await?;
    }
    let rel = format!("extended/apps/{}.json", acc.id);
    let apps = state
        .read_state_json(&rel)
        .await?
        .unwrap_or_else(|| json!([]));
    Ok(json_response(json!({ "apps": apps })))
}

async fn apps_create(
    State(state): State<AppState>,
    Path(account): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let acc = state
        .assert_can_access_account(&caller, &account, "apps.manage", true)
        .await?;
    if caller.is_user() {
        state
            .assert_account_features(&caller, &acc, &["web-apps"])
            .await?;
    }
    let parsed = parse_json_object(&body)?;
    if let Some(dom) = parsed.get("domain").and_then(Value::as_str) {
        let _ = normalize_domain_name(dom)?;
    }
    let _ = acc;
    Err(web_apps_replaced_error())
}

async fn apps_delete(
    State(state): State<AppState>,
    Path((account, app_id)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let acc = state
        .assert_can_access_account(&caller, &account, "apps.manage", true)
        .await?;
    if caller.is_user() {
        state
            .assert_account_features(&caller, &acc, &["web-apps"])
            .await?;
    }
    let rel = format!("extended/apps/{}.json", acc.id);
    let apps = state
        .read_state_json(&rel)
        .await?
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default();
    if !apps
        .iter()
        .any(|a| a.get("id").and_then(Value::as_str) == Some(app_id.as_str()))
    {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            format!("installed app \"{app_id}\" not found"),
        ));
    }
    Err(web_apps_replaced_error())
}

async fn apps_staging_action(
    State(state): State<AppState>,
    Path((account, app_id, action)): Path<(String, String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    if !matches!(action.as_str(), "staging-clone" | "staging-push") {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "app staging action not found",
        ));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let acc = state
        .assert_can_access_account(&caller, &account, "apps.manage", true)
        .await?;
    if caller.is_user() {
        state
            .assert_account_features(&caller, &acc, &["web-apps"])
            .await?;
    }
    let _ = parse_json_object(&body)?;
    let rel = format!("extended/apps/{}.json", acc.id);
    let apps = state
        .read_state_json(&rel)
        .await?
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default();
    if !apps
        .iter()
        .any(|a| a.get("id").and_then(Value::as_str) == Some(app_id.as_str()))
    {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            format!("installed app \"{app_id}\" not found"),
        ));
    }
    Err(web_apps_replaced_error())
}

async fn owner_containers_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/containers",
        "containers.manage",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["account-containers"])
        .await?;
    let res = state
        .store_read(
            "containers.project",
            json!({ "caller": caller, "accountId": account.id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn containers_list(
    State(state): State<AppState>,
    Path(account): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let acc = state
        .assert_can_access_account(&caller, &account, "containers.manage", true)
        .await?;
    if caller.is_user() {
        state
            .assert_account_features(&caller, &acc, &["account-containers"])
            .await?;
    }
    let res = state
        .store_read(
            "containers.project",
            json!({ "caller": caller, "accountId": acc.id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn cache_get(
    State(state): State<AppState>,
    Path(account): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let acc = state
        .assert_can_access_account(&caller, &account, "cache.manage", true)
        .await?;
    if caller.is_user() {
        state
            .assert_account_features(&caller, &acc, &["account-cache-services"])
            .await?;
    }
    let res = state
        .store_read(
            "cache.project",
            json!({ "caller": caller, "accountId": acc.id }),
        )
        .await?;
    Ok(json_response(res))
}

// Keep unused imports clean if needed
#[allow(dead_code)]
fn _touch_audit_and_json_helpers(
    v: Value,
    _m: Map<String, Value>,
    _e: NewAuditEntry,
    _s: AuditScope,
) -> Value {
    let _ = parse_json_value;
    v
}
