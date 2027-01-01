//! xPanel account-owner routes: `/api/account/*`, `/api/accounts/{account}/*`, `/api/domains/*`,
//! `/api/databases/*`, `/api/mail/*` and what the owner shares with the server administrator.

use crate::AppState;
use crate::routes::{
    ApiError, AuditScope, CallerContext, agent_reply, ensure_allowed_single_query, ensure_no_query,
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
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};
use base64::Engine;
use serde_json::{Map, Value, json};
use xpanel_core::{Account, AccountStatus, EntryPoint, ErrorCode, TeamRole};
use xpanel_db::NewAuditEntry;
use xpanel_db::repos::principals::{delete_principal, find_principal_by_username};

pub fn router() -> Router<AppState> {
    Router::new()
        // Account Home, Security Summary & Preferences / Sessions / Tokens / Team
        // The caller’s own access and the MCP endpoint on each listener.
        .route("/api/access", get(crate::api_platform::access_get))
        .route(
            "/api/mcp",
            post(crate::api_platform::mcp_post)
                .get(crate::api_platform::mcp_other)
                .delete(crate::api_platform::mcp_other),
        )
        .route("/api/account/home", get(account_home))
        .route(
            "/api/account/security/summary",
            get(account_security_summary),
        )
        .route(
            "/api/auth/ui-preferences",
            get(ui_preferences_get).put(ui_preferences_put),
        )
        .route(
            "/api/auth/personal-preferences",
            get(personal_preferences_get).put(personal_preferences_put),
        )
        .route(
            "/api/auth/ui-themes/{id}/tokens.css",
            get(ui_theme_stylesheet),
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
        .route(
            "/api/account/alerting/{*rest}",
            get(account_alerting)
                .post(account_alerting)
                .put(account_alerting)
                .delete(account_alerting),
        )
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
            get(domain_site_publisher_get),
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
            "/api/account/site-copies",
            get(site_copies_list).post(site_copies_create),
        )
        .route(
            "/api/account/site-copies/{id}",
            get(site_copies_look).delete(site_copies_delete),
        )
        .route(
            "/api/account/site-copies/{id}/refresh",
            post(site_copies_refresh),
        )
        .route("/api/account/site-copies/{id}/push", post(site_copies_push))
        .route("/api/account/wordpress", get(wordpress_list))
        .route(
            "/api/account/wordpress/{site}",
            get(wordpress_look).post(wordpress_change),
        )
        .route(
            "/api/account/wordpress/{site}/sign-in",
            post(wordpress_sign_in),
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
        .route("/api/account/jobs", get(account_jobs_list))
        .route("/api/account/jobs/{id}", get(account_job_get))
        .route("/api/account/jobs/{id}/log", get(account_job_log))
        .route("/api/account/jobs/{id}/cancel", post(account_job_cancel))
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
            "/api/account/database-snapshots",
            get(database_snapshots_list).post(database_snapshots_run),
        )
        .route(
            "/api/account/website-backups",
            get(website_backups_list).post(website_backups_run),
        )
        .route(
            "/api/account/website-backups/download",
            get(website_backups_download),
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
        .route("/api/account/slow-queries", get(account_slow_queries))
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
            "/api/service-users/{id}/app-passwords",
            get(crate::mailbox_access::passwords_get)
                .post(crate::mailbox_access::passwords_post)
                .put(crate::mailbox_access::passwords_put),
        )
        .route(
            "/api/service-users/{id}/app-passwords/{passwordId}",
            delete(crate::mailbox_access::passwords_delete),
        )
        .route(
            "/api/service-users/{id}/import-mail",
            get(crate::mail_pull::status)
                .post(crate::mail_pull::start)
                .delete(crate::mail_pull::stop),
        )
        .route(
            "/api/service-users/{id}/import-mail/check",
            post(crate::mail_pull::check),
        )
        .route(
            "/api/service-users/{id}/shares",
            get(crate::mailbox_access::shares_get).post(crate::mailbox_access::shares_post),
        )
        .route(
            "/api/service-users/{id}/shares/{shareId}",
            delete(crate::mailbox_access::shares_delete),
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
            "/api/account/pgp",
            get(pgp_list).post(pgp_create).delete(pgp_delete),
        )
        .route("/api/account/pgp/{fingerprint}/public", get(pgp_public))
        .route(
            "/api/account/mailx/collections",
            get(mailx_collections_get).put(mailx_collections_put),
        )
        .route(
            "/api/account/mailx/archive",
            get(mailx_archive_get).put(mailx_archive_put),
        )
        .route(
            "/api/account/mailx/archive/retention",
            post(mailx_archive_retention),
        )
        .route(
            "/api/account/mailx/greylisting",
            get(mailx_greylisting_get).put(mailx_greylisting_put),
        )
        .route(
            "/api/account/mailx/routing",
            get(mailx_routing_get).put(mailx_routing_put),
        )
        .route(
            "/api/account/mailx/deliverability",
            get(mailx_deliverability_get).post(mailx_deliverability_check),
        )
        .route(
            "/api/account/mailx/domains",
            get(crate::mail_domains::read).put(crate::mail_domains::change),
        )
        .route(
            "/api/account/mailx/domains/check",
            post(crate::mail_domains::check),
        )
        .route(
            "/api/account/mailx/domains/reports",
            post(crate::mail_domains::reports),
        )
        .route(
            "/api/account/mailx/track-delivery",
            get(mailx_track_delivery),
        )
        .route("/api/account/mailx/mail-tools", get(mailx_tools_get))
        .route(
            "/api/account/mailx/mail-tools/apply",
            post(mailx_tools_apply),
        )
        .route(
            "/api/account/mailx/mail-tools/learn",
            post(mailx_tools_learn),
        )
        .route(
            "/api/account/mailx/mail-tools/lists",
            get(mailx_lists_get).post(mailx_lists_apply),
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
            "/api/account/php/slow-log",
            get(account_php_slow_log).post(account_php_slow_log_set),
        )
        .route(
            "/api/account/packages",
            get(account_packages_list).post(account_packages_install),
        )
        .route(
            "/api/account/composer",
            get(account_composer).post(account_composer_run),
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
            "/api/account/edge-cache/purge",
            post(account_edge_cache_purge),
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

/// Alerting for the account owner: its own alerts, channels, quiet hours and delivery log.
async fn account_alerting(
    State(state): State<AppState>,
    Path(rest): Path<String>,
    method: Method,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let path = format!("/api/account/alerting/{rest}");
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &method,
        &path,
        "account.alerting",
    )
    .await?;
    let scope = Some(AuditScope {
        account_id: Some(account.id.clone()),
        reseller_id: account.owner_id.clone(),
    });
    let mut reply = crate::alerting::forward(&state, &caller, method, &rest, &body, scope).await?;
    super::translate_texts(&mut reply, &["evidence"], super::reader_locale(&headers));
    Ok(json_response(reply))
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

/// The name of an account's database (`list_key` "databases") or database user ("databaseUsers").
async fn database_name(
    state: &AppState,
    account: &Account,
    list_key: &str,
    id: &str,
) -> Result<String, ApiError> {
    let listing = state
        .store_read(
            "account.databases",
            json!({ "accountId": account.id, "includeTrashed": true }),
        )
        .await?;
    listing
        .get(list_key)
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .find(|item| item.get("id").and_then(Value::as_str) == Some(id))
        })
        .and_then(|item| item.get("name").and_then(Value::as_str))
        .map(str::to_owned)
        .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "not found"))
}

/// Drops a database or database user on the server before it leaves the desired state, so a
/// failed drop is reported and both sides stay as they were.
async fn drop_database_object_on_host(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
    list_key: &str,
    id: &str,
) -> Result<(), ApiError> {
    let name = database_name(state, account, list_key, id).await?;
    let key = if list_key == "databases" {
        "databases"
    } else {
        "users"
    };
    state
        .forward_agent_json(
            Some(caller),
            Method::POST,
            &format!("/accounts/{}/databases/drop", account.username),
            Some(json!({ key: [name] })),
        )
        .await?;
    Ok(())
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

    let accts_val = state
        .store_read("accounts.list_scoped", json!({ "caller": caller }))
        .await?;
    let candidates: Vec<String> = accts_val
        .get("accounts")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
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

pub(crate) async fn assert_service_user_access(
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
        state.db_op(Some(&caller), "audit.page", json!({ "query": "limit=8" })),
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

    // A team member reads the parts of the account its roles work on; null says what is left out.
    let sees = |roles: &[TeamRole]| {
        caller.team.as_ref().is_none_or(|team| {
            team.roles
                .iter()
                .any(|r| *r == TeamRole::Administrator || roles.contains(r))
        })
    };
    let part = |shown: bool, value: Value| if shown { value } else { Value::Null };
    let (sees_databases, sees_logins, sees_all) = (
        sees(&[TeamRole::Database]),
        sees(&[TeamRole::Email, TeamRole::Web]),
        sees(&[]),
    );

    let gen_val = active_gen.ok().and_then(|v| v.get("generation").cloned());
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
    let mut audit = recent_audit.unwrap_or_default();
    super::label_audit_entries(&mut audit, super::reader_locale(&headers));

    Ok(json_response(json!({
        "account": account,
        "plan": plan,
        "domains": domains.ok().and_then(|v| v.get("domains").cloned()).unwrap_or_else(|| json!([])),
        "certificates": certs.ok().and_then(|v| v.get("certificates").cloned()).unwrap_or_else(|| json!([])),
        "generationId": generation_id,
        "generationActivatedAt": generation_activated_at,
        "autoSsl": auto_ssl.ok().unwrap_or(Value::Null),
        "usage": usage.ok().unwrap_or(Value::Null),
        "databases": part(sees_databases, databases),
        "databaseUsers": part(sees_databases, json!(database_users)),
        "serviceUsers": part(sees_logins, json!(safe_service_users)),
        "lastSignInAt": last_sign_in_at,
        "recentAudit": if caller.team.is_some() { json!([]) } else { audit.get("entries").cloned().unwrap_or_else(|| json!([])) },
        "announcements": announcements.ok().filter(|_| sees_all).and_then(|v| v.get("announcements").cloned()).unwrap_or_else(|| json!([])),
        "plugins": plugins.ok().filter(|_| sees_all).and_then(|v| v.get("items").cloned()).unwrap_or_else(|| json!([])),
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
    let disabled = if original_owner {
        state.disabled_plan_features(&account.plan_id).await.ok()
    } else {
        None
    };
    let allowed = |key: &str| {
        disabled
            .as_ref()
            .is_some_and(|ids| !ids.iter().any(|id| id == key))
    };
    let tokens_allowed = allowed("api-tokens");
    let ssh_allowed = allowed("ssh-access");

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
            async {
                if ssh_allowed {
                    state
                        .forward_agent_json(Some(&caller), Method::GET, &ssh_keys_path, None)
                        .await
                } else {
                    Ok(Value::Null)
                }
            },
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
            "canReadSshKeys": ssh_allowed,
            "canReadApiTokens": tokens_allowed,
            "canManageApiTokens": tokens_allowed,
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

/// The token stylesheet of an installed theme package, for any signed-in principal: the
/// interface loads it when the principal's saved theme names the package.
async fn ui_theme_stylesheet(
    State(state): State<AppState>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    // The `v` digest only busts caches; the file is always read fresh.
    ensure_allowed_single_query(
        query.as_deref(),
        &["v"],
        "a theme stylesheet accepts only its v digest",
    )?;
    let res = state
        .store_read("ui.theme_stylesheet", json!({ "id": id }))
        .await?;
    let css = res["css"].as_str().unwrap_or_default().to_owned();
    let mut response = axum::response::IntoResponse::into_response((StatusCode::OK, css));
    let out = response.headers_mut();
    out.insert(
        axum::http::header::CONTENT_TYPE,
        axum::http::HeaderValue::from_static("text/css; charset=utf-8"),
    );
    crate::routes::apply_security_headers(out);
    Ok(response)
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
    state
        .handle_auth_op("sessions-list", &headers, "", None)
        .await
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

async fn token_owner(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
    revoking: bool,
) -> Result<CallerContext, ApiError> {
    require_any_entry_point(
        state,
        &[EntryPoint::Xpanel, EntryPoint::Xwhm, EntryPoint::Xmail],
    )?;
    let caller = state.authenticate_request(headers, meta).await?;
    if !caller.manages_own_tokens() {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "a direct sign-in is required to manage API tokens",
        ));
    }
    // A plan change must not prevent a principal from revoking their own credentials.
    if caller.is_mailbox {
        let tools: &[&str] = if revoking { &[] } else { &["api-tokens"] };
        state.authorize_mailbox(&caller, tools).await?;
    } else if caller.is_user() && !revoking {
        let tools: &[&str] = if caller.team.is_some() {
            &["api-tokens", "manage-team"]
        } else {
            &["api-tokens"]
        };
        resolve_scoped_account_for_body(state, &caller, None, "api_tokens.manage", tools).await?;
    }
    Ok(caller)
}

async fn owner_api_tokens_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let caller = token_owner(&state, &headers, meta.as_deref(), false).await?;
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
    let caller = token_owner(&state, &headers, meta.as_deref(), false).await?;
    let parsed = parse_json_object(&body)?;
    reject_unknown_keys(
        &parsed,
        &[
            "name",
            "scopes",
            "accounts",
            "domains",
            "expiresInDays",
            "allowedIps",
            "readOnly",
        ],
        "API token",
    )?;
    // Named accounts are resolved and authorized here, as any account route would; the token
    // stores their ids, so a later rename cannot widen it.
    let mut account_ids = Vec::new();
    if let Some(names) = parsed.get("accounts") {
        let names = names
            .as_array()
            .filter(|list| list.len() <= 64)
            .ok_or_else(|| {
                ApiError::unchanged(
                    ErrorCode::Validation,
                    "accounts must be a list of at most 64 account names",
                )
            })?;
        if !names.is_empty() && (caller.is_user() || caller.is_mailbox) {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "an account owner's token already reaches one account",
            ));
        }
        for name in names {
            let name = name.as_str().ok_or_else(|| {
                ApiError::unchanged(ErrorCode::Validation, "accounts must be account names")
            })?;
            let account = state
                .assert_can_access_account(&caller, name, "api_tokens.create", false)
                .await?;
            account_ids.push(account.id);
        }
    }
    let mut domains = Vec::new();
    if let Some(raw) = parsed.get("domains") {
        let invalid = || {
            ApiError::unchanged(
                ErrorCode::Validation,
                "domains must be a list of 1 to 64 domain names or ids",
            )
        };
        let names = raw
            .as_array()
            .filter(|v| !v.is_empty() && v.len() <= 64 && !caller.is_mailbox)
            .ok_or_else(invalid)?;
        for name in names {
            let target = name
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(invalid)?;
            let domain = state.token_domain(&caller, target).await?;
            if !account_ids.is_empty() && !account_ids.contains(&domain.account_id) {
                return Err(ApiError::unchanged(
                    ErrorCode::Forbidden,
                    "this API token is limited to other accounts",
                ));
            }
            if !domains.contains(&domain) {
                domains.push(domain);
            }
        }
    }
    let subject = state.issuance_subject(&caller).await?;
    let res = state
        .db_op(
            Some(&caller),
            "owner_api_tokens.create",
            json!({ "body": parsed, "accountIds": account_ids, "domains": domains, "subject": subject }),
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
    let caller = token_owner(&state, &headers, meta.as_deref(), true).await?;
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
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "API token not found",
        ));
    }
    let caller = token_owner(&state, &headers, meta.as_deref(), false).await?;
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
    if !is_canonical_uuid(&id) {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "API token not found",
        ));
    }
    let caller = token_owner(&state, &headers, meta.as_deref(), true).await?;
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
    let mut res = state
        .db_op(
            Some(&caller),
            "team.audit",
            json!({ "accountId": account.id, "query": q.unwrap_or_default() }),
        )
        .await?;
    super::label_audit_entries(&mut res, super::reader_locale(&headers));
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
    let (caller, _account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/account/plugins/{plugin}/{item}/icon"),
        "plugins.read",
    )
    .await?;
    let icon = state
        .store_read(
            "plugins.icon",
            json!({ "caller": caller, "plugin": plugin, "item": item }),
        )
        .await?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(icon["data"].as_str().unwrap_or_default())
        .unwrap_or_default();
    let kind = if icon["type"] == "image/png" {
        "image/png"
    } else {
        "image/svg+xml"
    };
    // The icon was checked when it was installed; an SVG opened on its own still gets no script.
    Ok((
        [
            (header::CONTENT_TYPE, kind),
            (header::CACHE_CONTROL, "private, max-age=300"),
            (header::CONTENT_SECURITY_POLICY, "default-src 'none'"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response())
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

const COLLECTION_TOOLS: &[&str] = &[
    "email-accounts",
    "calendars-contacts-management",
    "calendars-contacts-config",
];

async fn mailx_collections_get(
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
        "/api/account/mailx/collections",
        "collaboration.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, COLLECTION_TOOLS)
        .await?;
    if q.is_some_and(|q| !q.is_empty()) {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "collections accept no account, mailbox or path selectors",
        ));
    }
    let res = state
        .mailbox_op(
            Some(&caller),
            "collaboration.collections.get",
            json!({ "accountId": account.id }),
        )
        .await?;
    Ok(json_response(res))
}

async fn mailx_collections_put(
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
        "/api/account/mailx/collections",
        "collaboration.write",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, COLLECTION_TOOLS)
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .mailbox_op(
            Some(&caller),
            "collaboration.collections.put",
            json!({ "accountId": account.id, "body": parsed }),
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
    body: Bytes,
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
            json!({ "accountId": account.id, "calendarId": calendar_id, "body": parse_json_object(&body)? }),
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
        let mut ws = state
            .store_read("domains.workspace", json!({ "accountId": account.id }))
            .await?;
        crate::server_php::offer_versions(&state, &mut ws).await;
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
        let mut ws = state
            .store_read("domains.workspace", json!({ "accountId": account.id }))
            .await?;
        crate::server_php::offer_versions(&state, &mut ws).await;
        return Ok(json_response(ws));
    }
    let account_id = if let Some(id) = query.get("accountId") {
        Some(
            state
                .assert_can_access_account(&caller, id, "domains.list", false)
                .await?
                .id,
        )
    } else {
        None
    };
    let res = state
        .store_read(
            "domains.list_scoped",
            json!({ "caller": caller, "accountId": account_id }),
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
    let mut features = vec!["domains", "create-domain"];
    if parsed.contains_key("php") {
        features.push("php-version-selector");
    }
    if parsed.contains_key("forceHttps") {
        features.push("force-https-redirect");
    }
    let acct = resolve_scoped_account_for_body(
        &state,
        &caller,
        req_aid.as_deref(),
        "domains.create",
        &features,
    )
    .await?;
    let username = acct.username.clone();
    if parsed.get("pathQuotaMb").is_some_and(Value::is_number) {
        // The new site has no folder yet; it will share the filesystem of the account's main site.
        let sites = state
            .store
            .list_domains(Some(&acct.id))
            .map_err(ApiError::from_xpanel)?;
        let main = sites
            .iter()
            .find(|d| d.kind == xpanel_core::DomainKind::Primary)
            .map_or("", |d| d.id.as_str());
        require_site_quota(&state, &caller, &username, main).await?;
    }
    parsed.insert("accountId".to_owned(), Value::String(acct.id));
    let auto_dns = match parsed.remove("autoDns") {
        None => false,
        Some(Value::Bool(b)) => b,
        Some(_) => {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "autoDns is true or false",
            ));
        }
    };
    let name_raw = parsed
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, "domain name is required"))?;
    let name = normalize_domain_name(name_raw)?;
    let mut res = state
        .store_mutate(
            &caller,
            "domains.create",
            json!({ "caller": caller, "body": parsed }),
        )
        .await?;
    if auto_dns {
        // The site exists already: a record that could not be written is reported, never raised.
        let provider_dns = state
            .forward_agent_json(
                Some(&caller),
                Method::POST,
                &format!("/accounts/{username}/cloudflare/site-record"),
                Some(json!({ "domain": name })),
            )
            .await
            .unwrap_or_else(|_| json!({ "state": "failed", "reason": "provider_unreachable" }));
        res["providerDns"] = provider_dns;
    }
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
        let _ = assert_domain_access(
            &state,
            &caller,
            &did,
            "domains.force_https",
            &["domains", "force-https-redirect"],
        )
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
            let (acct, _dom) = assert_domain_access(
                &state,
                &caller,
                did,
                "domains.force_https",
                &["domains", "force-https-redirect"],
            )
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
            &["domains", "force-https-redirect"],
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
    let (account, dom) =
        assert_domain_access(&state, &caller, &domain_id, "domains.update", &["domains"]).await?;
    if caller.is_user() {
        ensure_no_query(
            q.as_deref(),
            "domain workspace does not accept query selectors",
        )?;
    }
    let parsed = parse_json_object(&body)?;
    if caller.is_user() && parsed.contains_key("php") {
        state
            .assert_account_features(&caller, &account, &["php-version-selector"])
            .await?;
    }
    if caller.is_user() && parsed.contains_key("forceHttps") {
        state
            .assert_account_features(&caller, &account, &["force-https-redirect"])
            .await?;
    }
    if parsed.contains_key("indexFiles") {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "index files must be changed through the root default-index workspace",
        ));
    }
    require_run_directory(&state, &caller, &account, &dom, &parsed).await?;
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
    reject_unknown_keys(&parsed, &["expectedRevision"], "domain delete")?;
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
        "customHeaders": s.and_then(|o| o.get("customHeaders")).cloned().unwrap_or_else(|| json!({})),
        "cacheBypassPaths": s.and_then(|o| o.get("cacheBypassPaths")).cloned().unwrap_or_else(|| json!([])),
        "updatedAt": s.and_then(|o| o.get("updatedAt")).cloned().unwrap_or_else(|| json!("")),
        "updatedBy": s.and_then(|o| o.get("updatedBy")).cloned().unwrap_or_else(|| json!("user")),
    })
}

/// What the host says of a site's disk limit; a host that cannot answer is `unavailable`.
async fn site_quota(
    state: &AppState,
    caller: &CallerContext,
    username: &str,
    domain_id: &str,
) -> Value {
    state
        .forward_agent_json(
            Some(caller),
            Method::GET,
            &format!("/accounts/{username}/domains/{domain_id}/quota"),
            None,
        )
        .await
        .unwrap_or_else(|_| json!({ "state": "unavailable" }))
}

/// A site's disk limit is saved only where the host says it can enforce one.
async fn require_site_quota(
    state: &AppState,
    caller: &CallerContext,
    username: &str,
    domain_id: &str,
) -> Result<(), ApiError> {
    if site_quota(state, caller, username, domain_id).await["state"] == "ready" {
        return Ok(());
    }
    Err(ApiError::unchanged(
        ErrorCode::PreconditionFailed,
        "this server cannot limit the disk space of one site",
    ))
}

/// Refuses a run directory that is not there: the site would answer with an empty folder. Asked
/// only when the save moves the folder the site serves.
async fn require_run_directory(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
    dom: &Value,
    body: &serde_json::Map<String, Value>,
) -> Result<(), ApiError> {
    let site = body.get("site").unwrap_or(&dom["site"]);
    let Some(run) = site["runDirectory"].as_str() else {
        return Ok(());
    };
    let saved = dom["docRoot"].as_str().unwrap_or_default();
    let root = body.get("docRoot").and_then(Value::as_str).unwrap_or(saved);
    let relative = |root: &str| -> String {
        let inside = root.strip_prefix(&account.home).unwrap_or(root);
        inside.trim_matches('/').to_owned()
    };
    let root = relative(root);
    if dom["site"]["runDirectory"].as_str() == Some(run) && relative(saved) == root {
        return Ok(());
    }
    let folder = format!("{root}/{run}");
    let listed = state
        .forward_agent_json(
            Some(caller),
            Method::POST,
            &format!("/accounts/{}/files", account.username),
            Some(json!({ "op": "list", "path": folder, "showHidden": false })),
        )
        .await;
    match listed {
        Ok(_) => Ok(()),
        Err(e) if e.code == ErrorCode::NotFound.as_str() => Err(ApiError::unchanged(
            ErrorCode::PreconditionFailed,
            format!("the folder {folder} does not exist; create it, then set the run directory"),
        )),
        // A folder reached through a link, or one with too many files to list, is there.
        Err(e) if matches!(e.code.as_str(), "FORBIDDEN" | "LIMIT_EXCEEDED") => Ok(()),
        Err(e) => Err(e),
    }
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
    let (account, _) = assert_domain_access(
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
    res["quota"] = site_quota(&state, &caller, &account.username, &domain_id).await;
    if let Some(obj) = res.as_object_mut() {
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
        let saved = obj.remove("customConfig");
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
    let (account, dom) = assert_domain_access(
        &state,
        &caller,
        &domain_id,
        "domains.site_settings.write",
        &["domains"],
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    if parsed
        .get("pathQuotaMb")
        .is_some_and(|v| v.is_number() && dom.get("pathQuotaMb") != Some(v))
    {
        require_site_quota(&state, &caller, &account.username, &domain_id).await?;
    }
    require_run_directory(&state, &caller, &account, &dom, &parsed).await?;
    let res = state
        .store_mutate(
            &caller,
            "domains.site_settings.put",
            json!({ "caller": caller, "domainId": domain_id, "body": parsed }),
        )
        .await?;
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
    let (caller, account) = site_publisher_owner(
        &state,
        &headers,
        meta.as_deref(),
        &domain_id,
        "site_publisher.read",
    )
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

/// The signed-in owner, with the Site Publisher tool, of an active account that owns the domain.
async fn site_publisher_owner(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
    domain_id: &str,
    action: &str,
) -> Result<(CallerContext, Account), ApiError> {
    let (caller, account) = assert_active_owner(
        state,
        headers,
        meta,
        &Method::POST,
        &format!("/api/domains/{domain_id}/site-publisher"),
        action,
    )
    .await?;
    let (owner, _) =
        assert_domain_access(state, &caller, domain_id, action, &["site-publisher"]).await?;
    if owner.id != account.id {
        return Err(ApiError::unchanged(ErrorCode::NotFound, "domain not found"));
    }
    Ok((caller, account))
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
    let (caller, account) = site_publisher_owner(
        &state,
        &headers,
        meta.as_deref(),
        &domain_id,
        "site_publisher.write",
    )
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

/// One request to the agent's checked `.htaccess` editor of a domain.
async fn htaccess_agent(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
    domain_id: &str,
    request: Value,
) -> Result<Value, ApiError> {
    state
        .forward_agent_json(
            Some(caller),
            Method::POST,
            &format!("/accounts/{}/htaccess/{domain_id}", account.username),
            Some(request),
        )
        .await
}

/// The revision of the domain's PHP settings, which a migration from `.htaccess` must name.
fn htaccess_php_revision(dom: &Value) -> Option<String> {
    (dom["siteType"] == "php").then(|| crate::session::sha256_hex(&dom["php"]["ini"].to_string()))
}

/// The view plus the PHP revision when its `php_value` lines can move to the domain settings.
fn htaccess_with_php(mut view: Value, dom: &Value) -> Value {
    let rev = htaccess_php_revision(dom);
    let can = view["capabilities"]["canSave"] == true && rev.is_some();
    view["capabilities"]["canMigrate"] = json!(can);
    if let Some(rev) = rev.filter(|_| can) {
        view["phpRevision"] = json!(rev);
    }
    view
}

/// The body keys a public `.htaccess` request takes; the operation comes from the route.
fn htaccess_body(body: &Bytes, op: &str, keys: &[&str]) -> Result<Value, ApiError> {
    let mut parsed = parse_json_object(body)?;
    if parsed.len() != keys.len() || !keys.iter().all(|k| parsed.contains_key(*k)) {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "unsupported .htaccess request field",
        ));
    }
    parsed.insert("op".to_owned(), json!(op));
    Ok(Value::Object(parsed))
}

/// One audit entry of an account action that ran on the host, with its outcome.
pub(crate) async fn account_audit(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
    action: &str,
    detail: std::collections::BTreeMap<String, Value>,
    outcome: xpanel_core::AuditOutcome,
) {
    let _ = state
        .emit_audit(
            NewAuditEntry {
                actor: caller.username().to_owned(),
                action: action.to_owned(),
                target: format!("account:{}", account.username),
                detail,
                outcome,
                principal_id: Some(caller.principal_id().to_owned()),
                ip: caller.ip.clone(),
            },
            None,
        )
        .await;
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
    let (account, dom) = assert_domain_access(
        &state,
        &caller,
        &domain_id,
        "domains.htaccess.read",
        &["domains", "domain-htaccess"],
    )
    .await?;
    let view = htaccess_agent(
        &state,
        &caller,
        &account,
        &domain_id,
        json!({ "op": "read" }),
    )
    .await?;
    Ok(json_response(htaccess_with_php(view, &dom)))
}

/// POST validates a candidate, PUT saves it.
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
    let (account, dom) = assert_domain_access(
        &state,
        &caller,
        &domain_id,
        "domains.htaccess.write",
        &["domains", "domain-htaccess"],
    )
    .await?;
    let save = method == Method::PUT;
    let op = if save { "save" } else { "validate" };
    let request = htaccess_body(&body, op, &["content", "expectedRevision"])?;
    let res = htaccess_agent(&state, &caller, &account, &domain_id, request).await;
    if save {
        let mut detail = std::collections::BTreeMap::new();
        detail.insert("domainId".to_owned(), json!(domain_id));
        detail.insert(
            "status".to_owned(),
            res.as_ref()
                .map_or(Value::Null, |v| v["application"]["status"].clone()),
        );
        let outcome = crate::audit_outcome(&res, &mut detail);
        account_audit(
            &state,
            &caller,
            &account,
            "domains.htaccess.saved",
            detail,
            outcome,
        )
        .await;
    }
    Ok(json_response(htaccess_with_php(res?, &dom)))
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
    let (account, dom) = assert_domain_access(
        &state,
        &caller,
        &domain_id,
        "domains.htaccess.write",
        &["domains", "domain-htaccess"],
    )
    .await?;
    let mut detail = std::collections::BTreeMap::new();
    detail.insert("domainId".to_owned(), json!(domain_id));
    if action == "restore" {
        let request = htaccess_body(&body, "restore", &["versionId", "expectedRevision"])?;
        detail.insert("versionId".to_owned(), request["versionId"].clone());
        let res = htaccess_agent(&state, &caller, &account, &domain_id, request).await;
        let outcome = crate::audit_outcome(&res, &mut detail);
        account_audit(
            &state,
            &caller,
            &account,
            "domains.htaccess.restored",
            detail,
            outcome,
        )
        .await;
        return Ok(json_response(htaccess_with_php(res?, &dom)));
    }
    let mut request = htaccess_body(
        &body,
        "plan-php",
        &["content", "expectedRevision", "expectedPhpRevision"],
    )?;
    let expected_php = request
        .as_object_mut()
        .and_then(|o| o.remove("expectedPhpRevision"))
        .unwrap_or_default();
    if htaccess_php_revision(&dom).as_ref().map(|r| json!(r)) != Some(expected_php) {
        return Err(ApiError::unchanged(
            ErrorCode::Conflict,
            "domain PHP configuration changed; read it before migration",
        ));
    }
    let expected = request["expectedRevision"].clone();
    let plan = htaccess_agent(&state, &caller, &account, &domain_id, request).await?["plan"].take();
    let before = dom["php"]["ini"].clone();
    let mut ini = before.as_object().cloned().unwrap_or_default();
    let keys: Vec<String> = plan["settings"]
        .as_object()
        .map(|s| s.keys().cloned().collect())
        .unwrap_or_default();
    for (k, v) in plan["settings"].as_object().cloned().unwrap_or_default() {
        ini.insert(k, v);
    }
    let write_ini = |ini: Value| {
        state.store_mutate(
            &caller,
            "account.php_ini.apply",
            json!({ "accountId": account.id, "body": { "domainId": domain_id, "ini": ini } }),
        )
    };
    let applied = write_ini(Value::Object(ini)).await?;
    let saved = htaccess_agent(
        &state,
        &caller,
        &account,
        &domain_id,
        json!({ "op": "save", "content": plan["content"], "expectedRevision": expected }),
    )
    .await;
    let moved = saved
        .as_ref()
        .is_ok_and(|v| v["application"]["status"] == "saved");
    // The file kept its PHP lines: the domain settings go back to what they were.
    let restored = if moved {
        None
    } else {
        Some(write_ini(before.clone()).await)
    };
    detail.insert("keys".to_owned(), json!(keys));
    detail.insert("moved".to_owned(), json!(moved));
    if let Err(e) = &saved {
        detail.insert("error".to_owned(), crate::audit_error(e));
    }
    account_audit(
        &state,
        &caller,
        &account,
        "domains.htaccess.php_migrated",
        detail,
        if moved {
            xpanel_core::AuditOutcome::Ok
        } else {
            xpanel_core::AuditOutcome::Failed
        },
    )
    .await;
    if let Some(Err(_)) = restored {
        return Err(ApiError::from_xpanel(
            xpanel_core::XpanelError::with_detail(
                ErrorCode::ServiceUnavailable,
                "PHP and file migration outcomes require inspection",
                [("stateChanged", true), ("verificationRequired", true)]
                    .into_iter()
                    .map(|(k, v)| (k.to_owned(), json!(v)))
                    .collect(),
            ),
        ));
    }
    let mut view = saved?;
    let ini_after = if moved {
        applied["ini"].clone()
    } else {
        before
    };
    view["migration"] = json!({
        "phpRevision": crate::session::sha256_hex(&ini_after.to_string()),
        "keys": keys,
        "status": if moved { "applied" } else { "restored" },
    });
    let mut dom = dom;
    dom["php"]["ini"] = ini_after;
    Ok(json_response(htaccess_with_php(view, &dom)))
}

fn web_directive_tools(kind: &str) -> Result<[&'static str; 3], ApiError> {
    let second = match kind {
        "error-pages" => "error-pages",
        "indexes" => "indexes",
        "mime-types" => "mime-types",
        "handlers" => "apache-handlers",
        "hotlink" => "hotlink-protection",
        "redirects" => "redirects",
        _ => {
            return Err(ApiError::unchanged(
                ErrorCode::NotFound,
                "web directive kind not found",
            ));
        }
    };
    Ok(["domains", "aapanel-url-rewrite", second])
}

async fn domain_web_directives_get(
    State(state): State<AppState>,
    Path((domain_id, kind)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let tools = web_directive_tools(&kind)?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let (account, _) = assert_domain_access(
        &state,
        &caller,
        &domain_id,
        "domains.web_directives.read",
        &tools,
    )
    .await?;
    let view = htaccess_agent(
        &state,
        &caller,
        &account,
        &domain_id,
        json!({ "op": "directive", "feature": kind }),
    )
    .await?;
    Ok(json_response(view))
}

async fn domain_web_directives_put(
    State(state): State<AppState>,
    Path((domain_id, kind)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let tools = web_directive_tools(&kind)?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let (account, _) = assert_domain_access(
        &state,
        &caller,
        &domain_id,
        "domains.web_directives.write",
        &tools,
    )
    .await?;
    let mut request = htaccess_body(&body, "directive", &["expectedRevision", "model"])?;
    request["feature"] = json!(kind);
    let res = htaccess_agent(&state, &caller, &account, &domain_id, request).await;
    let mut detail = std::collections::BTreeMap::new();
    detail.insert("domainId".to_owned(), json!(domain_id));
    detail.insert("feature".to_owned(), json!(kind));
    detail.insert(
        "status".to_owned(),
        res.as_ref()
            .map_or(Value::Null, |v| v["application"]["status"].clone()),
    );
    let outcome = crate::audit_outcome(&res, &mut detail);
    account_audit(
        &state,
        &caller,
        &account,
        "domains.web_directives.saved",
        detail,
        outcome,
    )
    .await;
    Ok(json_response(res?))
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
    let res =
        crate::domain_ops::rename_primary(&state, &caller, &account.id, Value::Object(parsed))
            .await?;
    Ok(json_response(res))
}

async fn account_proxy_rules_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    account_proxy_rules(state, headers, meta, Method::GET, None, Bytes::new()).await
}

async fn account_proxy_rules_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    account_proxy_rules(state, headers, meta, Method::POST, None, body).await
}

async fn account_proxy_rules_get(
    State(state): State<AppState>,
    Path(target): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    account_proxy_rules(
        state,
        headers,
        meta,
        Method::GET,
        Some(target),
        Bytes::new(),
    )
    .await
}

async fn account_proxy_rules_put(
    State(state): State<AppState>,
    Path(target): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    account_proxy_rules(state, headers, meta, Method::PUT, Some(target), body).await
}

async fn account_proxy_rules_delete(
    State(state): State<AppState>,
    Path(target): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    account_proxy_rules(state, headers, meta, Method::DELETE, Some(target), body).await
}

/// Path rules of the signed-in owner's domains. The account's application ports come from the
/// agent: the only loopback targets a rule may reach.
async fn account_proxy_rules(
    state: AppState,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    method: Method,
    target: Option<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let path = match &target {
        Some(t) => format!("/api/account/domains/proxy-rules/{t}"),
        None => "/api/account/domains/proxy-rules".to_owned(),
    };
    let action = if method == Method::GET {
        "domains.list"
    } else {
        "domain.modify"
    };
    let (caller, account) =
        assert_active_owner(&state, &headers, meta.as_deref(), &method, &path, action).await?;
    state
        .assert_account_features(&caller, &account, &["domains"])
        .await?;
    let ports = proxy_runtime_ports(&state, &caller, &account.username).await;
    let mut params = json!({ "accountId": account.id, "target": target, "runtimePorts": ports });
    if method == Method::GET {
        return Ok(json_response(
            state.store_read("account.proxy_rules.list", params).await?,
        ));
    }
    params["body"] = Value::Object(parse_json_object(&body)?);
    let op = match method {
        Method::POST => "account.proxy_rules.create",
        Method::PUT => "account.proxy_rules.put",
        _ => "account.proxy_rules.delete",
    };
    let res = state.store_mutate(&caller, op, params).await?;
    Ok(if method == Method::POST {
        json_status(res, StatusCode::CREATED)
    } else {
        json_response(res)
    })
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

/// Loopback ports of the account's enabled application projects and published containers, read
/// through the agent because the runtime registry is root-only. An unreadable view yields none,
/// so loopback targets stay refused.
async fn proxy_runtime_ports(state: &AppState, caller: &CallerContext, username: &str) -> Vec<u16> {
    let view = state
        .forward_agent_json(
            Some(caller),
            Method::GET,
            &format!("/accounts/{username}/runtime"),
            None,
        )
        .await
        .unwrap_or(Value::Null);
    let enabled = |key: &'static str, pointer: &'static str| {
        view.get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|row| row.get("enabled").and_then(Value::as_bool) == Some(true))
            .filter_map(move |row| row.pointer(pointer).and_then(Value::as_u64))
            .filter_map(|port| u16::try_from(port).ok())
    };
    enabled("apps", "/project/port")
        .chain(enabled("containers", "/publish/port"))
        .collect()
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
            json!({ "accountId": account.id, "runtimePorts": proxy_runtime_ports(&state, &caller, &account.username).await }),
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
            json!({ "accountId": account.id, "body": parsed, "runtimePorts": proxy_runtime_ports(&state, &caller, &account.username).await }),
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
            json!({ "accountId": account.id, "id": id, "runtimePorts": proxy_runtime_ports(&state, &caller, &account.username).await }),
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
            json!({ "accountId": account.id, "id": id, "body": parsed, "runtimePorts": proxy_runtime_ports(&state, &caller, &account.username).await }),
        )
        .await?;
    Ok(json_response(res))
}

async fn account_proxy_projects_delete(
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
            "account.proxy_projects.delete",
            json!({ "accountId": account.id, "id": id, "body": parsed, "runtimePorts": proxy_runtime_ports(&state, &caller, &account.username).await }),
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
            json!({ "accountId": account.id, "id": id, "body": parsed, "runtimePorts": proxy_runtime_ports(&state, &caller, &account.username).await }),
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
            json!({ "accountId": account.id, "id": id, "body": parsed, "runtimePorts": proxy_runtime_ports(&state, &caller, &account.username).await }),
        )
        .await?;
    Ok(json_response(res))
}

async fn directory_privacy_get(
    State(state): State<AppState>,
    Path(account): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let query = ensure_allowed_single_query(
        q.as_deref(),
        &["path"],
        "directory privacy reads accept only one folder path",
    )?;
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
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/directory-privacy", acc.username),
            Some(json!({ "op": "read", "path": query.get("path") })),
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
    let mut parsed = parse_json_object(&body)?;
    let keys: Vec<&str> = parsed.keys().map(String::as_str).collect();
    if keys != ["authName", "enabled", "expectedRevision", "path", "users"] {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "a save takes exactly path, expectedRevision, enabled, authName and users",
        ));
    }
    let users = parsed["users"].as_array().cloned().unwrap_or_default();
    let mut hashed = Vec::with_capacity(users.len());
    for user in &users {
        let obj = user
            .as_object()
            .filter(|u| u.keys().all(|k| k == "username" || k == "password"))
            .ok_or_else(|| {
                ApiError::unchanged(
                    ErrorCode::Validation,
                    "each user takes a username and an optional password",
                )
            })?;
        let hash = match obj.get("password") {
            None => Value::Null,
            Some(Value::String(pw))
                if (8..=1024).contains(&pw.len()) && !pw.chars().any(char::is_control) =>
            {
                Value::String(xpanel_os::service_password::sha512_crypt_hash(pw))
            }
            Some(_) => {
                return Err(ApiError::unchanged(
                    ErrorCode::Validation,
                    "passwords are 8 to 1024 bytes on one line",
                ));
            }
        };
        hashed.push(json!({ "username": obj.get("username").cloned().unwrap_or(Value::Null), "passwordHash": hash }));
    }
    parsed.insert("users".to_owned(), Value::Array(hashed));
    parsed.insert("op".to_owned(), json!("save"));
    let path = parsed["path"].clone();
    let enabled = parsed["enabled"].clone();
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/directory-privacy", acc.username),
            Some(Value::Object(parsed)),
        )
        .await;
    let mut detail = std::collections::BTreeMap::new();
    detail.insert("path".to_owned(), path);
    detail.insert("enabled".to_owned(), enabled);
    detail.insert("users".to_owned(), json!(users.len()));
    let outcome = crate::audit_outcome(&res, &mut detail);
    let _ = state
        .emit_audit(
            xpanel_db::NewAuditEntry {
                actor: caller.username().to_owned(),
                action: "web_features.directory_privacy.updated".to_owned(),
                target: format!("account:{}", acc.username),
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

/// The signed-in owner of an account whose plan has copies of sites. `id` names a site.
async fn site_copy_owner(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
    method: &Method,
    id: Option<&str>,
) -> Result<(CallerContext, Account), ApiError> {
    if id.is_some_and(|id| !is_canonical_uuid(id)) {
        return Err(ApiError::unchanged(ErrorCode::NotFound, "domain not found"));
    }
    let action = if method == Method::GET {
        "site-copies.read"
    } else {
        "site-copies.write"
    };
    let path = "/api/account/site-copies";
    let (caller, account) = assert_active_owner(state, headers, meta, method, path, action).await?;
    state
        .assert_account_features(&caller, &account, &["site-staging"])
        .await?;
    Ok((caller, account))
}

async fn site_copies_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) =
        site_copy_owner(&state, &headers, meta.as_deref(), &Method::GET, None).await?;
    Ok(json_response(
        crate::site_copies::view(&state, &caller, &account).await?,
    ))
}

/// What a copy of one site takes with it: its size, databases and folders.
async fn site_copies_look(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) =
        site_copy_owner(&state, &headers, meta.as_deref(), &Method::GET, Some(&id)).await?;
    Ok(json_response(
        crate::site_copies::look(&state, &caller, &account, &id).await?,
    ))
}

/// Copies a site to an empty one, and remembers it as a staging copy when asked to.
async fn site_copies_create(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) =
        site_copy_owner(&state, &headers, meta.as_deref(), &Method::POST, None).await?;
    let body = parse_json_object(&body)?;
    reject_unknown_keys(&body, &["sourceId", "targetId", "staging"], "a site copy")?;
    let id = |key: &str| {
        body.get(key)
            .and_then(Value::as_str)
            .filter(|id| is_canonical_uuid(id))
            .ok_or_else(|| {
                ApiError::unchanged(ErrorCode::Validation, format!("{key} must name a domain"))
            })
    };
    let sites = (id("sourceId")?, id("targetId")?);
    let staging = optional_flag(&body, "staging")?;
    let task = crate::site_copies::Task::New { staging };
    let res = crate::site_copies::start(&state, &caller, &account, sites, task).await?;
    agent_reply(&state, &caller, &headers, res, StatusCode::ACCEPTED).await
}

/// A field that is `true` or `false`, and `false` when it is left out.
fn optional_flag(body: &serde_json::Map<String, Value>, key: &str) -> Result<bool, ApiError> {
    match body.get(key) {
        None => Ok(false),
        Some(Value::Bool(on)) => Ok(*on),
        Some(_) => Err(ApiError::unchanged(
            ErrorCode::Validation,
            format!("{key} must be true or false"),
        )),
    }
}

/// Copies the live site over its staging copy.
async fn site_copies_refresh(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) =
        site_copy_owner(&state, &headers, meta.as_deref(), &Method::POST, Some(&id)).await?;
    reject_unknown_keys(&parse_json_object(&body)?, &[], "a refresh")?;
    let copy = crate::site_copies::find(&state, &account, &id).await?;
    let task = crate::site_copies::Task::Refresh;
    let sites = (copy.source_id.as_str(), id.as_str());
    let res = crate::site_copies::start(&state, &caller, &account, sites, task).await?;
    agent_reply(&state, &caller, &headers, res, StatusCode::ACCEPTED).await
}

/// Copies a staging copy over its live site: its files, and its databases when asked to.
async fn site_copies_push(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) =
        site_copy_owner(&state, &headers, meta.as_deref(), &Method::POST, Some(&id)).await?;
    let body = parse_json_object(&body)?;
    reject_unknown_keys(&body, &["databases", "removeOtherFiles"], "a push")?;
    let task = crate::site_copies::Task::Push {
        databases: optional_flag(&body, "databases")?,
        clean: optional_flag(&body, "removeOtherFiles")?,
    };
    let copy = crate::site_copies::find(&state, &account, &id).await?;
    let sites = (copy.source_id.as_str(), id.as_str());
    let res = crate::site_copies::start(&state, &caller, &account, sites, task).await?;
    agent_reply(&state, &caller, &headers, res, StatusCode::ACCEPTED).await
}

/// Removes a staging copy: its domain, and its files and databases to the trash.
async fn site_copies_delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = site_copy_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        Some(&id),
    )
    .await?;
    Ok(json_response(
        crate::site_copies::remove(&state, &caller, &account, &id).await?,
    ))
}

/// The signed-in owner of an account whose plan has applications. `id` names a site.
async fn wordpress_owner(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
    method: &Method,
    id: Option<&str>,
) -> Result<(CallerContext, Account), ApiError> {
    if id.is_some_and(|id| !is_canonical_uuid(id)) {
        return Err(ApiError::unchanged(ErrorCode::NotFound, "domain not found"));
    }
    let action = if method == Method::GET {
        "wordpress.read"
    } else {
        "wordpress.write"
    };
    let path = "/api/account/wordpress";
    let (caller, account) = assert_active_owner(state, headers, meta, method, path, action).await?;
    state
        .assert_account_features(&caller, &account, &["application-manager"])
        .await?;
    if let Some(id) = id {
        let own = state.store.list_domains(Some(&account.id));
        if !own.map_err(ApiError::from)?.iter().any(|d| d.id == id) {
            return Err(ApiError::unchanged(ErrorCode::NotFound, "domain not found"));
        }
    }
    Ok((caller, account))
}

/// The WordPress sites of the account.
async fn wordpress_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) =
        wordpress_owner(&state, &headers, meta.as_deref(), &Method::GET, None).await?;
    let path = format!("/accounts/{}/wordpress", account.username);
    let found = state
        .forward_agent_json(Some(&caller), Method::GET, &path, None)
        .await?;
    Ok(json_response(found))
}

/// What one WordPress holds. `path` is its folder below the site's, and `refresh=true` asks its
/// makers for newer versions first.
async fn wordpress_look(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let (caller, account) =
        wordpress_owner(&state, &headers, meta.as_deref(), &Method::GET, Some(&id)).await?;
    let query = ensure_allowed_single_query(
        q.as_deref(),
        &["path", "refresh"],
        "WordPress accepts only path and refresh",
    )?;
    let body = json!({
        "path": query.get("path").map_or("", String::as_str),
        "refresh": query.get("refresh").is_some_and(|r| r == "true"),
    });
    let path = format!("/accounts/{}/wordpress/{id}/look", account.username);
    let found = state
        .forward_agent_json(Some(&caller), Method::POST, &path, Some(body))
        .await?;
    Ok(json_response(found))
}

/// Changes WordPress, its plugins, themes or people. An update answers a job.
async fn wordpress_change(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) =
        wordpress_owner(&state, &headers, meta.as_deref(), &Method::POST, Some(&id)).await?;
    let mut change = parse_json_object(&body)?;
    let place = change.remove("path").unwrap_or_else(|| json!(""));
    if change.get("enabled") == Some(&json!(true)) {
        // The site's plugin calls the purge over the local socket of the account's commands.
        let needed: &[&str] = match change.get("action").and_then(Value::as_str) {
            Some("page-cache") => &["nginx-cache-control", "command-line-api"],
            Some("object-cache") => &["account-cache-services"],
            _ => &[],
        };
        for feature in needed {
            state
                .assert_account_features(&caller, &account, &[feature])
                .await?;
        }
    }
    let path = format!("/accounts/{}/wordpress/{id}/change", account.username);
    let body = json!({ "path": place, "change": change });
    let done = state
        .forward_agent_json(Some(&caller), Method::POST, &path, Some(body))
        .await?;
    if done.get("job").is_some() {
        return agent_reply(&state, &caller, &headers, done, StatusCode::ACCEPTED).await;
    }
    Ok(json_response(done))
}

/// A link that signs the person in to WordPress once.
async fn wordpress_sign_in(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) =
        wordpress_owner(&state, &headers, meta.as_deref(), &Method::POST, Some(&id)).await?;
    let body = parse_json_object(&body)?;
    reject_unknown_keys(&body, &["path", "login"], "a sign-in to WordPress")?;
    let text = |key: &str| body.get(key).and_then(Value::as_str);
    let (path, login) = (text("path").unwrap_or_default(), text("login"));
    let link =
        crate::site_sign_in::issue(&state, &caller, &account, &headers, &id, path, login).await?;
    Ok(json_response(link))
}

/// Credentials are issued only to an interactive session of the account owner, never to an API token.
async fn dynamic_dns_owner(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
    method: &Method,
    path: &str,
    action: &str,
) -> Result<(CallerContext, Account), ApiError> {
    let (caller, account) = assert_active_owner(state, headers, meta, method, path, action).await?;
    state
        .assert_account_features(&caller, &account, &["dynamic-dns"])
        .await?;
    if *method != Method::GET && (caller.session_id.is_none() || caller.api_token_id.is_some()) {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "dynamic DNS credentials require an interactive account-owner session",
        ));
    }
    Ok((caller, account))
}

async fn dynamic_dns_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (_, account) = dynamic_dns_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/dynamic-dns",
        "dynamic_dns.read",
    )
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
    let (caller, account) = dynamic_dns_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        "/api/account/dynamic-dns",
        "dynamic_dns.create",
    )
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
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = dynamic_dns_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::DELETE,
        &format!("/api/account/dynamic-dns/{ddns_id}"),
        "dynamic_dns.delete",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "dynamic_dns.delete",
            json!({ "accountId": account.id, "id": ddns_id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

async fn dynamic_dns_rotate(
    State(state): State<AppState>,
    Path(ddns_id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = dynamic_dns_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/account/dynamic-dns/{ddns_id}/rotate"),
        "dynamic_dns.rotate",
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "dynamic_dns.rotate",
            json!({ "accountId": account.id, "id": ddns_id, "body": parsed }),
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
        "browse",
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
    state.assert_demo_mode_admits(
        &caller,
        &format!("/api/accounts/{account}/files"),
        crate::demo_mode::FILE_READ_OPS.contains(&op),
    )?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/files", target.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    // A compress or extract answers `202` with its job once the helper's checks pass.
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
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
    let mut res = state
        .store_read("ftp.anonymous.get", json!({ "accountId": account.id }))
        .await?;
    res["welcome"] = ftp_anonymous_welcome(&state, &caller, &account).await;
    Ok(json_response(res))
}

/// The saved welcome message, read by the agent as the account; unknown when it cannot be read.
async fn ftp_anonymous_welcome(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
) -> Value {
    state
        .forward_agent_json(
            Some(caller),
            Method::GET,
            &format!("/accounts/{}/ftp/anonymous-welcome", account.username),
            None,
        )
        .await
        .ok()
        .and_then(|v| v.get("welcome").cloned())
        .unwrap_or(Value::Null)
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
    let parsed = Value::Object(parse_json_object(&body)?);
    let req = crate::ftp_anonymous::parse(&state.store, &parsed).map_err(ApiError::from_xpanel)?;
    crate::ftp_anonymous::check_revision(&state.store, &account.id, req.expected)
        .map_err(ApiError::from_xpanel)?;
    // public_ftp is ready, as the account, before a login can reach it; the save and apply follow.
    if req.enabled {
        state
            .forward_agent_json(
                Some(&caller),
                Method::PUT,
                &format!("/accounts/{}/ftp/anonymous-welcome", account.username),
                Some(json!({ "welcome": req.welcome, "uploads": req.uploads })),
            )
            .await?;
    }
    let mut res = state
        .store_mutate(
            &caller,
            "ftp.anonymous.put",
            json!({ "accountId": account.id, "body": parsed }),
        )
        .await?;
    res["welcome"] = ftp_anonymous_welcome(&state, &caller, &account).await;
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
    agent_reply(&state, &caller, &headers, res, StatusCode::CREATED).await
}

/// The jobs of the signed-in account, newest first: what runs now (`status=running`) is how a
/// page shows the progress of work it started before a reload. `kindPrefix` and `limit` filter;
/// the account is always the caller's own.
async fn account_jobs_list(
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
        "/api/account/jobs",
        "jobs.read",
    )
    .await?;
    let mut query: Vec<String> = q
        .unwrap_or_default()
        .split('&')
        .filter(|pair| {
            let key = pair.split_once('=').map_or(*pair, |(k, _)| k);
            matches!(
                key,
                "status" | "kindPrefix" | "limit" | "offset" | "cursor" | "q"
            )
        })
        .map(str::to_owned)
        .collect();
    query.push(format!("accountId={}", account.id));
    let res = state
        .db_op(
            Some(&caller),
            "jobs.list",
            json!({ "query": query.join("&"), "locale": super::reader_locale(&headers) }),
        )
        .await?;
    Ok(json_response(res))
}

/// One job of the signed-in account, such as the backup or restore it started, with its live
/// progress. A job of another account, or of the server, is answered as missing.
async fn account_job_get(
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
        &format!("/api/account/jobs/{id}"),
        "jobs.read",
    )
    .await?;
    let missing = || ApiError::unchanged(ErrorCode::NotFound, "job not found");
    let res = state
        .db_op(
            Some(&caller),
            "jobs.get",
            json!({ "id": id, "locale": super::reader_locale(&headers) }),
        )
        .await
        .map_err(|_| missing())?;
    if res.pointer("/job/accountId").and_then(Value::as_str) != Some(account.id.as_str()) {
        return Err(missing());
    }
    Ok(json_response(json!({ "job": res["job"] })))
}

/// The log of one job of the signed-in account, from `offset` up to `limit` bytes.
async fn account_job_log(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        &format!("/api/account/jobs/{id}/log"),
        "jobs.read",
    )
    .await?;
    let query = super::job_log_query(q.as_deref(), &headers)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/jobs/{id}/log{query}", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

/// Stops one job of the signed-in account where the job can stop safely: between two items,
/// never in the middle of a write. The job answers how it ended once it has stopped.
async fn account_job_cancel(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::POST,
        &format!("/api/account/jobs/{id}/cancel"),
        "jobs.cancel",
    )
    .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/jobs/{id}/cancel", account.username),
            Some(json!({})),
        )
        .await?;
    super::job_reply(&state, &caller, &headers, res).await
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
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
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
    if action != "browse" {
        refuse_owner_unrestorable(&parsed)?;
    }
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/file-restoration/{action}", account.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
}

/// Mail, panel settings and the trash come back to an owner only with a full account restore,
/// as in cPanel File and Directory Restoration.
fn refuse_owner_unrestorable(body: &Map<String, Value>) -> Result<(), ApiError> {
    const KEPT: [&str; 4] = ["mail", "etc", ".xpanel", ".trash"];
    let refused = body
        .get("paths")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .find(|p| {
            KEPT.iter()
                .any(|k| p == k || p.starts_with(&format!("{k}/")))
        });
    match refused {
        Some(path) => Err(ApiError::with_detail(
            ErrorCode::Validation,
            "mail, panel settings and the trash can be restored only with a full account restore",
            std::collections::BTreeMap::from([
                ("reason".to_owned(), json!("path_not_restorable")),
                ("path".to_owned(), json!(path)),
            ]),
        )),
        None => Ok(()),
    }
}

/// The site the page chose, a domain id; forwarded to the agent as the only query selector.
fn website_backup_query(
    q: Option<&str>,
    keys: &[&str],
) -> Result<std::collections::BTreeMap<String, String>, ApiError> {
    let query = ensure_allowed_single_query(q, keys, "unsupported website backup selectors")?;
    if query
        .get("domainId")
        .is_some_and(|d| !xpanel_core::validation::is_uuid(d))
    {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "domainId must be a domain id",
        ));
    }
    Ok(query)
}

async fn website_backups_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let query = website_backup_query(q.as_deref(), &["domainId"])?;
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
            &match query.get("domainId") {
                Some(id) => format!(
                    "/accounts/{}/website-backups?domainId={id}",
                    account.username
                ),
                None => format!("/accounts/{}/website-backups", account.username),
            },
            None,
        )
        .await?;
    Ok(json_response(res))
}

/// The archive of one site backup, streamed from the agent.
async fn website_backups_download(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let query = website_backup_query(q.as_deref(), &["domainId", "id"])?;
    let (Some(domain_id), Some(id)) = (query.get("domainId"), query.get("id")) else {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "domainId and id are required",
        ));
    };
    if id.len() != 25 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(ApiError::unchanged(ErrorCode::NotFound, "backup not found"));
    }
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/website-backups/download",
        "backup.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["website-backups"])
        .await?;
    state
        .forward_agent_raw(
            Some(&caller),
            Method::GET,
            &format!(
                "/accounts/{}/website-backups/{domain_id}/{id}/download",
                account.username
            ),
            None,
            None,
        )
        .await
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
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
}

/// The signed-in owner and its account, once `id` is a database of it; the engine of the database
/// says which feature of the plan its snapshots belong to.
async fn assert_snapshot_database(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
    method: &Method,
    id: Option<&str>,
) -> Result<(CallerContext, Account), ApiError> {
    let (caller, account) = assert_active_owner(
        state,
        headers,
        meta,
        method,
        "/api/account/database-snapshots",
        if method == Method::GET {
            "database.snapshots.read"
        } else {
            "database.snapshots.run"
        },
    )
    .await?;
    let not_found = || ApiError::unchanged(ErrorCode::NotFound, "database not found");
    let id = id.ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, "choose a database"))?;
    if !is_canonical_uuid(id) {
        return Err(not_found());
    }
    let own = |db: xpanel_state::Database| db.account_id == account.id;
    let feature = if state.store.get_database(id)?.is_some_and(own) {
        "mysql-databases"
    } else if state.store.get_postgresql_database(id)?.is_some_and(own) {
        "postgresql-databases"
    } else {
        return Err(not_found());
    };
    state
        .assert_account_features(&caller, &account, &[feature])
        .await?;
    Ok((caller, account))
}

async fn database_snapshots_list(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let query = ensure_allowed_single_query(
        q.as_deref(),
        &["databaseId"],
        "unsupported database snapshot selectors",
    )?;
    let id = query.get("databaseId").map(String::as_str);
    let (caller, account) =
        assert_snapshot_database(&state, &headers, meta.as_deref(), &Method::GET, id).await?;
    let mut res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!(
                "/accounts/{}/database-snapshots?databaseId={}",
                account.username,
                id.unwrap_or_default()
            ),
            None,
        )
        .await?;
    super::translate_texts(&mut res, &["message"], super::reader_locale(&headers));
    Ok(json_response(res))
}

async fn database_snapshots_run(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let parsed = parse_json_object(&body)?;
    let id = parsed.get("databaseId").and_then(Value::as_str);
    let (caller, account) =
        assert_snapshot_database(&state, &headers, meta.as_deref(), &Method::POST, id).await?;
    reject_unknown_keys(
        &parsed,
        &["op", "databaseId", "label", "id", "ids", "every", "keep"],
        "database snapshot",
    )?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/database-snapshots", account.username),
            Some(Value::Object(parsed)),
        )
        .await?;
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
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
    let account_id = match query.get("accountId") {
        Some(id) => {
            let account = state
                .assert_can_access_account(&caller, id, "database.list", false)
                .await?;
            Some(account.id)
        }
        None => None,
    };
    let res = state
        .store_read(
            "databases.list_scoped",
            json!({ "caller": caller, "accountId": account_id, "includeTrashed": include_trashed }),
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
    reject_unknown_keys(&parsed, &["accountId", "name"], "a MariaDB database")?;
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
    let account = assert_database_item_access(
        &state,
        &caller,
        "databases",
        &id,
        "database not found",
        "databases.delete",
        &["mysql-databases"],
    )
    .await?;
    drop_database_object_on_host(&state, &caller, &account, "databases", &id).await?;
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
    let acc = assert_database_item_access(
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
    reject_unknown_keys(&parsed, &["path", "snapshot"], "database import")?;
    let snapshot = match parsed.get("snapshot") {
        None => true,
        Some(Value::Bool(snapshot)) => *snapshot,
        Some(_) => {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "snapshot must be true or false",
            ));
        }
    };
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/databases/import", acc.username),
            Some(json!({ "databaseId": id, "path": parsed.get("path"), "snapshot": snapshot })),
        )
        .await?;
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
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
    let acc = assert_database_item_access(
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
    reject_unknown_keys(&parsed, &["name"], "database rename")?;
    let to = parsed
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, "name is required"))?
        .to_owned();
    // The saved record takes no other name, and a database is not moved to be refused.
    xpanel_core::validation::assert_db_name_owned(&acc.username, &to)?;
    let from = database_name(&state, &acc, "databases", &id).await?;
    let move_on_host = |from: String, to: String| {
        let path = format!("/accounts/{}/databases/rename", acc.username);
        let (state, caller) = (&state, &caller);
        async move {
            let names = json!({ "from": from, "to": to });
            state
                .forward_agent_json(Some(caller), Method::POST, &path, Some(names))
                .await
        }
    };
    // The host moves the database first and the saved record follows (grants follow the id). When
    // the record cannot follow, the database goes back to the name it records.
    move_on_host(from.clone(), to.clone()).await?;
    match state
        .store_mutate(
            &caller,
            "databases.rename",
            json!({ "caller": caller, "id": id, "body": parsed }),
        )
        .await
    {
        Ok(res) => Ok(json_response(res)),
        Err(mut err) => {
            if !err.detail.contains_key("stateChanged")
                && let Err(back) = move_on_host(to.clone(), from.clone()).await
            {
                err.message = format!(
                    "The database is named {to} on the server but its record still says {from}: {}; it could not be renamed back: {}",
                    err.message, back.message
                );
                err.detail
                    .insert("stateChanged".to_owned(), Value::Bool(true));
            }
            Err(err)
        }
    }
}

async fn databases_maintenance(
    State(state): State<AppState>,
    Path(account_id): Path<String>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    forbid_mailbox_principal(&caller, "hosting account access is required")?;
    let acc = state
        .assert_can_access_account(
            &caller,
            &account_id,
            "database.maintenance",
            caller.is_user(),
        )
        .await?;
    if caller.is_user() {
        state
            .assert_account_features(&caller, &acc, &["mysql-databases"])
            .await?;
    }
    let parsed = parse_json_object(&body)?;
    reject_unknown_keys(
        &parsed,
        &["database", "engine", "operation"],
        "database maintenance",
    )?;
    if parsed
        .get("engine")
        .and_then(Value::as_str)
        .is_some_and(|e| e != "mariadb")
    {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "maintenance is available for MariaDB databases",
        ));
    }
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
    let parsed = parse_json_object(&body)?;
    reject_unknown_keys(&parsed, &["databaseId"], "database repair")?;
    let db_id = parsed
        .get("databaseId")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, "databaseId is required"))?
        .to_owned();
    let acc = assert_database_item_access(
        &state,
        &caller,
        "databases",
        &db_id,
        "database not found",
        "databases.repair",
        &["mysql-databases"],
    )
    .await?;
    let name = database_name(&state, &acc, "databases", &db_id).await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/databases/maintenance", acc.username),
            Some(json!({ "database": name, "operation": "repair" })),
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
    let account = assert_database_item_access(
        &state,
        &caller,
        "databaseUsers",
        &id,
        "database user not found",
        "databases.users.delete",
        &["mysql-databases"],
    )
    .await?;
    drop_database_object_on_host(&state, &caller, &account, "databaseUsers", &id).await?;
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

async fn account_slow_queries(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/slow-queries",
        "database.insights",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["database-insights"])
        .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/slow-queries", account.username),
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
    reject_unknown_keys(&parsed, &["charset", "collation"], "database charset")?;
    let name = database_name(&state, &account, "databases", &id).await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/databases/charset", account.username),
            Some(json!({
                "database": name,
                "charset": parsed.get("charset"),
                "collation": parsed.get("collation"),
            })),
        )
        .await?;
    Ok(json_response(res))
}

/// Converges the account's PostgreSQL roles and databases on the server after a saved change.
async fn pg_apply(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
    res: Value,
) -> Result<Value, ApiError> {
    if let Err(mut err) = state
        .forward_agent_json(
            Some(caller),
            Method::POST,
            &format!("/accounts/{}/postgresql/apply", account.username),
            Some(json!({})),
        )
        .await
    {
        err.message = format!(
            "The change was saved but applying it to PostgreSQL failed: {}",
            err.message
        );
        err.detail
            .insert("stateChanged".to_owned(), Value::Bool(true));
        return Err(err);
    }
    Ok(res)
}

/// Drops a PostgreSQL database or role on the server; the caller removes it from the desired state
/// only when this succeeds.
async fn pg_drop(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
    name: &str,
    key: &str,
) -> Result<(), ApiError> {
    state
        .forward_agent_json(
            Some(caller),
            Method::POST,
            &format!("/accounts/{}/postgresql/drop", account.username),
            Some(json!({ key: [name] })),
        )
        .await?;
    Ok(())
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
    let mut res = state
        .store_read("account.pg.workspace", json!({ "accountId": account.id }))
        .await?;
    // Live state from the server; an unreachable or missing PostgreSQL is reported as such.
    match state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/postgresql", account.username),
            None,
        )
        .await
    {
        Ok(live) => {
            res["state"] = json!("read");
            res["provisioning"] = json!("available");
            res["version"] = live.get("version").cloned().unwrap_or(Value::Null);
            res["databases"] = live.get("databases").cloned().unwrap_or_else(|| json!([]));
            res["roles"] = live.get("roles").cloned().unwrap_or_else(|| json!([]));
        }
        Err(err) => {
            res["state"] = json!(if err.message.contains("not installed") {
                "not-installed"
            } else {
                "unavailable"
            });
        }
    }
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
    let res = pg_apply(&state, &caller, &account, res).await?;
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
    let user = state
        .store
        .get_postgresql_user(&id)
        .map_err(ApiError::from)?
        .filter(|u| u.account_id == account.id)
        .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "PostgreSQL user not found"))?;
    if state
        .store
        .list_postgresql_databases(Some(&account.id))
        .map_err(ApiError::from)?
        .iter()
        .any(|d| d.owner.as_deref() == Some(user.name.as_str()))
    {
        return Err(ApiError::unchanged(
            ErrorCode::Conflict,
            "this user owns databases; delete them or give them another owner first",
        ));
    }
    pg_drop(&state, &caller, &account, &user.name, "users").await?;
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
    let res = pg_apply(&state, &caller, &account, res).await?;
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
    let res = pg_apply(&state, &caller, &account, res).await?;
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
    let db = state
        .store
        .get_postgresql_database(&id)
        .map_err(ApiError::from)?
        .filter(|d| d.account_id == account.id)
        .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "PostgreSQL database not found"))?;
    pg_drop(&state, &caller, &account, &db.name, "databases").await?;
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
    let res = pg_apply(&state, &caller, &account, res).await?;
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
    let res = pg_apply(&state, &caller, &account, res).await?;
    Ok(json_response(res))
}

async fn phpmyadmin_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    web_client_view(&state, &headers, meta.as_deref(), "phpmyadmin").await
}

async fn phpmyadmin_sign_on(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    web_client_sign_on(&state, &headers, meta.as_deref(), "phpmyadmin", &body).await
}

async fn phppgadmin_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
) -> Result<Response, ApiError> {
    web_client_view(&state, &headers, meta.as_deref(), "phppgadmin").await
}

async fn phppgadmin_sign_on(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
) -> Result<Response, ApiError> {
    web_client_sign_on(&state, &headers, meta.as_deref(), "phppgadmin", &body).await
}

/// The database web client's readiness for the owner's account, read by the agent.
async fn web_client_view(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
    client: &str,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        state,
        headers,
        meta,
        &Method::GET,
        &format!("/api/account/database-engines/{client}"),
        "database.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &[client])
        .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/database-engines/{client}", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

/// One single sign-on of the database web client for the owner's account. The intent is audited
/// before any session login exists; an unaudited sign-on is never issued.
async fn web_client_sign_on(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
    client: &str,
    body: &Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        state,
        headers,
        meta,
        &Method::POST,
        &format!("/api/account/database-engines/{client}/sign-on"),
        "database.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &[client])
        .await?;
    let parsed = if body.is_empty() {
        Map::new()
    } else {
        parse_json_object(body)?
    };
    let entry = |action: String, outcome| xpanel_db::NewAuditEntry {
        actor: caller.username().to_owned(),
        action,
        target: format!("account:{}", account.username),
        detail: Default::default(),
        outcome,
        principal_id: Some(caller.principal_id().to_owned()),
        ip: caller.ip.clone(),
    };
    state
        .emit_audit(
            entry(
                format!("database.{client}.sign_on"),
                xpanel_core::AuditOutcome::Ok,
            ),
            None,
        )
        .await
        .map_err(|_| {
            ApiError::unchanged(
                ErrorCode::PreconditionFailed,
                "the sign-on could not be audited; nothing was created",
            )
        })?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!(
                "/accounts/{}/database-engines/{client}/sign-on",
                account.username
            ),
            Some(Value::Object(parsed)),
        )
        .await;
    if let Err(e) = &res {
        let mut failed = entry(
            format!("database.{client}.sign_on_failed"),
            xpanel_core::AuditOutcome::Failed,
        );
        failed
            .detail
            .insert("error".to_owned(), crate::audit_error(e));
        let _ = state.emit_audit(failed, None).await;
    }
    Ok(json_response(res?))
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
            &["user-manager"],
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
    let mut res = state
        .store_read(
            "service_users.list_scoped",
            json!({ "caller": caller, "accountId": scoped_aid }),
        )
        .await?;
    // Null on a system xPanel does not know: the form then says nothing about links.
    res["ftpFolderFollowsLinks"] = json!(
        xpanel_os::detect_os()
            .ok()
            .map(|os| !os.mounts_follow_no_links())
    );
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
        &["user-manager"],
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
    let _ = assert_service_user_access(
        &state,
        &caller,
        &id,
        "service_users.update",
        &["user-manager"],
    )
    .await?;
    let parsed = parse_json_object(&body)?;
    let new_password = parsed.contains_key("password");
    let res = state
        .store_mutate(
            &caller,
            "service_users.update",
            json!({ "caller": caller, "id": id, "body": parsed }),
        )
        .await?;
    let user = &res["serviceUser"];
    // A program that is signed in would keep reading with the password that is gone.
    if new_password && user["services"]["email"] == true {
        let text = |key: &str| user[key].as_str().unwrap_or_default().to_owned();
        let mailbox = vec![text("login")];
        crate::mailbox_access::end_open(&state, &caller, &text("accountId"), mailbox).await;
    }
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
    let _ = assert_service_user_access(
        &state,
        &caller,
        &id,
        "service_users.delete",
        &["user-manager"],
    )
    .await?;
    let removed = state
        .store
        .get_service_user(&id)
        .map_err(ApiError::from_xpanel)?;
    let res = state
        .store_mutate(
            &caller,
            "service_users.delete",
            json!({ "caller": caller, "id": id }),
        )
        .await?;
    // A mailbox made at this address later is another one: it must not ask for this one's codes,
    // nor show its messages.
    if let (Some(user), Some(db)) = (&removed, state.db.clone()) {
        let username = crate::session::mailbox_principal_username(&user.login);
        let gone = tokio::task::spawn_blocking(move || {
            match find_principal_by_username(&db, &username)? {
                Some(login) => delete_principal(&db, &login.id),
                None => Ok(()),
            }
        })
        .await;
        if !matches!(gone, Ok(Ok(()))) {
            tracing::warn!("the login record of a deleted mailbox was not removed");
        }
    }
    if let Some(user) = removed {
        state
            .forward_agent_json(
                Some(&caller),
                Method::POST,
                "/mail/op/mailbox.forget",
                Some(json!({
                    "accountId": user.account_id,
                    "serviceUserId": user.id,
                    "mailbox": user.login,
                    "recoverable": !user.services.email,
                })),
            )
            .await
            .map_err(|mut e| {
                e.detail.insert("reason".into(), json!(e.message));
                e.detail.insert("stateChanged".into(), json!(true));
                e.message = "the login is deleted, but the messages of its mailbox are still in the account's files; delete them in File Manager and empty the trash".into();
                e
            })?;
    }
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
    let mut payload = json!({ "accountId": account.id });
    for (k, v) in super::parse_query_pairs(q.as_deref()) {
        if k != "mailbox" || payload.get("mailbox").is_some() {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "connect devices accepts only one mailbox selector",
            ));
        }
        payload["mailbox"] = json!(v);
    }
    let res = state
        .mailbox_op(Some(&caller), "account.email.connect_devices", payload)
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

const ARCHIVE_TOOLS: &[&str] = &["email-accounts", "email-archive"];
const GREYLIST_TOOLS: &[&str] = &["email-accounts", "greylisting"];
pub(crate) const ROUTING_TOOLS: &[&str] = &["email-accounts", "email-routing"];
pub(crate) const DELIVERABILITY_TOOLS: &[&str] = &["email-accounts", "email-deliverability"];
const TRACK_TOOLS: &[&str] = &["email-accounts", "track-delivery"];
const MAIL_TOOLS: &[&str] = &["email-accounts", "spam-filters"];
const LIST_TOOLS: &[&str] = &["email-accounts", "mailing-lists"];

/// The active owner of the hosting account with the page's features; owner mail tools act on
/// the caller's own account only, so they accept no account, mailbox or path selector.
pub(crate) async fn mailx_owner(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
    method: Method,
    path: &str,
    tools: &[&str],
    query: Option<String>,
) -> Result<(CallerContext, Account), ApiError> {
    let action = if method == Method::GET {
        "mailx.read"
    } else {
        "mailx.write"
    };
    let (caller, account) =
        assert_active_owner(state, headers, meta, &method, path, action).await?;
    state
        .assert_account_features(&caller, &account, tools)
        .await?;
    if query.is_some_and(|q| !q.is_empty()) {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "mail tools accept no account, mailbox or path selectors",
        ));
    }
    Ok((caller, account))
}

/// The agent's observation of this account's mail policy, or Err when it cannot be read.
async fn mailx_observed(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
) -> Result<Value, ()> {
    state
        .forward_agent_json(
            Some(caller),
            Method::GET,
            &format!("/host/mailx/accounts/{}/state", account.username),
            None,
        )
        .await
        .map_err(|_| ())
}

pub(crate) async fn mailx_read(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
    op: &str,
    body: Value,
) -> Result<Value, ApiError> {
    state
        .store_read(
            op,
            json!({ "caller": caller, "accountId": account.id, "body": body }),
        )
        .await
}

/// A saved owner change: the generation applied it (a rolled-back apply came back as an error).
pub(crate) async fn mailx_saved(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
    op: &str,
    body: Value,
) -> Result<Value, ApiError> {
    let mut res = state
        .store_mutate(
            caller,
            op,
            json!({ "caller": caller, "accountId": account.id, "body": body }),
        )
        .await?;
    if res["stateChanged"] == true {
        res["application"] = crate::mail_policy::applied(Some("owner"));
    }
    Ok(res)
}

/// A host job's reply must name the job it ran.
fn mailx_job(reply: Value) -> Result<Response, ApiError> {
    let job = &reply["job"];
    let id_ok = job["id"].as_str().is_some_and(|id| {
        (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    });
    if !id_ok || !job["status"].is_string() {
        return Err(ApiError::unchanged(
            ErrorCode::ServiceUnavailable,
            "the host job reply could not be verified",
        ));
    }
    Ok(json_status(
        json!({ "job": { "id": job["id"], "status": job["status"] } }),
        StatusCode::ACCEPTED,
    ))
}

async fn mailx_archive_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let (caller, account) = mailx_owner(
        &state,
        &headers,
        meta.as_deref(),
        Method::GET,
        "/api/account/mailx/archive",
        ARCHIVE_TOOLS,
        q,
    )
    .await?;
    let view = mailx_read(
        &state,
        &caller,
        &account,
        "account.mailx.archive.get",
        json!({}),
    )
    .await?;
    let observed = mailx_observed(&state, &caller, &account).await;
    Ok(json_response(crate::account_mailx::with_host(
        view, "archive", observed,
    )))
}

async fn mailx_archive_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = mailx_owner(
        &state,
        &headers,
        meta.as_deref(),
        Method::PUT,
        "/api/account/mailx/archive",
        ARCHIVE_TOOLS,
        q,
    )
    .await?;
    let parsed = Value::Object(parse_json_object(&body)?);
    let view = mailx_saved(
        &state,
        &caller,
        &account,
        "account.mailx.archive.put",
        parsed,
    )
    .await?;
    let observed = mailx_observed(&state, &caller, &account).await;
    Ok(json_response(crate::account_mailx::with_host(
        view, "archive", observed,
    )))
}

async fn mailx_archive_retention(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = mailx_owner(
        &state,
        &headers,
        meta.as_deref(),
        Method::POST,
        "/api/account/mailx/archive/retention",
        ARCHIVE_TOOLS,
        q,
    )
    .await?;
    let parsed = Value::Object(parse_json_object(&body)?);
    let checked = mailx_read(
        &state,
        &caller,
        &account,
        "account.mailx.archive.retention",
        parsed,
    )
    .await?;
    let reply = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/host/mailx/accounts/{}/retention", account.username),
            Some(json!({ "domain": checked["domain"] })),
        )
        .await;
    let mut detail = [("domain".to_owned(), checked["domain"].clone())].into();
    let outcome = crate::audit_outcome(&reply, &mut detail);
    account_audit(
        &state,
        &caller,
        &account,
        "mail.archive.retention",
        detail,
        outcome,
    )
    .await;
    mailx_job(reply?)
}

async fn mailx_greylisting_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let (caller, account) = mailx_owner(
        &state,
        &headers,
        meta.as_deref(),
        Method::GET,
        "/api/account/mailx/greylisting",
        GREYLIST_TOOLS,
        q,
    )
    .await?;
    let view = mailx_read(
        &state,
        &caller,
        &account,
        "account.mailx.greylisting.get",
        json!({}),
    )
    .await?;
    let observed = mailx_observed(&state, &caller, &account).await;
    Ok(json_response(crate::account_mailx::with_host(
        view, "greylist", observed,
    )))
}

async fn mailx_greylisting_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = mailx_owner(
        &state,
        &headers,
        meta.as_deref(),
        Method::PUT,
        "/api/account/mailx/greylisting",
        GREYLIST_TOOLS,
        q,
    )
    .await?;
    let parsed = Value::Object(parse_json_object(&body)?);
    let view = mailx_saved(
        &state,
        &caller,
        &account,
        "account.mailx.greylisting.put",
        parsed,
    )
    .await?;
    let observed = mailx_observed(&state, &caller, &account).await;
    Ok(json_response(crate::account_mailx::with_host(
        view, "greylist", observed,
    )))
}

async fn mailx_routing_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let (caller, account) = mailx_owner(
        &state,
        &headers,
        meta.as_deref(),
        Method::GET,
        "/api/account/mailx/routing",
        ROUTING_TOOLS,
        q,
    )
    .await?;
    let view = mailx_read(
        &state,
        &caller,
        &account,
        "account.mailx.routing.get",
        json!({}),
    )
    .await?;
    Ok(json_response(view))
}

async fn mailx_routing_put(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = mailx_owner(
        &state,
        &headers,
        meta.as_deref(),
        Method::PUT,
        "/api/account/mailx/routing",
        ROUTING_TOOLS,
        q,
    )
    .await?;
    let parsed = Value::Object(parse_json_object(&body)?);
    let view = mailx_saved(
        &state,
        &caller,
        &account,
        "account.mailx.routing.put",
        parsed,
    )
    .await?;
    Ok(json_response(view))
}

async fn mailx_deliverability_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let (caller, account) = mailx_owner(
        &state,
        &headers,
        meta.as_deref(),
        Method::GET,
        "/api/account/mailx/deliverability",
        DELIVERABILITY_TOOLS,
        q,
    )
    .await?;
    let view = mailx_read(
        &state,
        &caller,
        &account,
        "account.mailx.deliverability.get",
        json!({}),
    )
    .await?;
    Ok(json_response(view))
}

/// The DNS checks root runs on Mail quality, limited to the owner's own domains; nothing changes.
async fn mailx_deliverability_check(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = mailx_owner(
        &state,
        &headers,
        meta.as_deref(),
        Method::POST,
        "/api/account/mailx/deliverability",
        DELIVERABILITY_TOOLS,
        q,
    )
    .await?;
    let parsed = Value::Object(parse_json_object(&body)?);
    let targets = mailx_read(
        &state,
        &caller,
        &account,
        "account.mailx.deliverability.targets",
        parsed,
    )
    .await?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/host/mailx/accounts/{}/quality-check", account.username),
            Some(targets),
        )
        .await?;
    Ok(json_response(res))
}

/// cPanel Track Delivery for the whole account: the agent keeps only the account's own domains.
async fn mailx_track_delivery(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let (caller, account) = mailx_owner(
        &state,
        &headers,
        meta.as_deref(),
        Method::GET,
        "/api/account/mailx/track-delivery",
        TRACK_TOOLS,
        None,
    )
    .await?;
    let query = q.unwrap_or_default();
    // the agent checks each selector; only these names and URL-encoded values pass through
    if query.split('&').filter(|p| !p.is_empty()).any(|p| {
        let key = p.split_once('=').map_or(p, |(k, _)| k);
        !["since", "until", "recipient", "statuses"].contains(&key)
    }) {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "unsupported delivery selector",
        ));
    }
    let suffix = if query.is_empty() {
        String::new()
    } else {
        format!("?{query}")
    };
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/host/mail/log/account/{}{suffix}", account.username),
            None,
        )
        .await?;
    if res["scope"] != "account" || res["account"] != account.username.as_str() {
        return Err(ApiError::unchanged(
            ErrorCode::ServiceUnavailable,
            "the delivery observation could not be verified",
        ));
    }
    Ok(json_response(res))
}

async fn mailx_tools_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let (caller, account) = mailx_owner(
        &state,
        &headers,
        meta.as_deref(),
        Method::GET,
        "/api/account/mailx/mail-tools",
        MAIL_TOOLS,
        q,
    )
    .await?;
    let view = mailx_read(
        &state,
        &caller,
        &account,
        "account.mailx.tools.get",
        json!({}),
    )
    .await?;
    let observed = mailx_observed(&state, &caller, &account).await;
    Ok(json_response(crate::account_mailx::tools_with_host(
        view, observed,
    )))
}

/// Applies the saved mail policy the page read through the generation.
async fn mailx_apply(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
    body: Value,
) -> Result<Value, ApiError> {
    state
        .store_mutate(
            caller,
            "account.mailx.apply",
            json!({ "caller": caller, "accountId": account.id, "body": body }),
        )
        .await?;
    Ok(crate::mail_policy::applied(None))
}

async fn mailx_tools_apply(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = mailx_owner(
        &state,
        &headers,
        meta.as_deref(),
        Method::POST,
        "/api/account/mailx/mail-tools/apply",
        MAIL_TOOLS,
        q,
    )
    .await?;
    let parsed = Value::Object(parse_json_object(&body)?);
    let application = mailx_apply(&state, &caller, &account, parsed).await?;
    Ok(json_response(json!({ "application": application })))
}

async fn mailx_tools_learn(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = mailx_owner(
        &state,
        &headers,
        meta.as_deref(),
        Method::POST,
        "/api/account/mailx/mail-tools/learn",
        MAIL_TOOLS,
        q,
    )
    .await?;
    let parsed = Value::Object(parse_json_object(&body)?);
    let checked = mailx_read(
        &state,
        &caller,
        &account,
        "account.mailx.learn.check",
        parsed,
    )
    .await?;
    let reply = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/host/mailx/accounts/{}/learn", account.username),
            Some(checked.clone()),
        )
        .await;
    let mut detail = [
        ("mailbox".to_owned(), checked["mailbox"].clone()),
        ("direction".to_owned(), checked["direction"].clone()),
    ]
    .into();
    let outcome = crate::audit_outcome(&reply, &mut detail);
    account_audit(
        &state,
        &caller,
        &account,
        "mail.spam.learn",
        detail,
        outcome,
    )
    .await;
    mailx_job(reply?)
}

async fn mailx_lists_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let (caller, account) = mailx_owner(
        &state,
        &headers,
        meta.as_deref(),
        Method::GET,
        "/api/account/mailx/mail-tools/lists",
        LIST_TOOLS,
        q,
    )
    .await?;
    let view = mailx_read(
        &state,
        &caller,
        &account,
        "account.mailx.lists.get",
        json!({}),
    )
    .await?;
    Ok(json_response(view))
}

async fn mailx_lists_apply(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (caller, account) = mailx_owner(
        &state,
        &headers,
        meta.as_deref(),
        Method::POST,
        "/api/account/mailx/mail-tools/lists",
        LIST_TOOLS,
        q,
    )
    .await?;
    let parsed = Value::Object(parse_json_object(&body)?);
    let application = mailx_apply(&state, &caller, &account, parsed).await?;
    let mut view = mailx_read(
        &state,
        &caller,
        &account,
        "account.mailx.lists.get",
        json!({}),
    )
    .await?;
    view["application"] = application;
    Ok(json_response(view))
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
    let parsed = Value::Object(parse_json_object(&body)?);
    let password = crate::mail_routing::list_password_of(&parsed).map_err(ApiError::from_xpanel)?;
    let hash = crate::auth::hash_password_argon2id(password).await?;
    let res = state
        .store_mutate(
            &caller,
            "mail.mailing_lists.password",
            json!({ "caller": caller, "id": id, "passwordHash": hash }),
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
        .get("accountId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let address = res
        .get("address")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let account = state
        .assert_can_access_account(&caller, &account_id, "mail.mailing_lists.read", true)
        .await?;
    let host_status = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/host/mailx/accounts/{}/list-moderation", account.username),
            Some(json!({ "address": address, "call": { "op": "status" } })),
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
        .get("accountId")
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
        .get("accountId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let address = existing
        .get("address")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let account = state
        .assert_can_access_account(&caller, &account_id, "mail.mailing_lists.write", true)
        .await?;
    // A list address is not a mailbox: the account's list gate answers for every list it owns.
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/host/mailx/accounts/{}/list-moderation", account.username),
            Some(json!({ "address": address, "call": parsed })),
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
    let query = super::ensure_allowed_single_query(
        q.as_deref(),
        &["accountId", "scope", "mailbox"],
        "filters accept only accountId, scope and mailbox once each",
    )?;
    let res = state
        .store_read(
            "mail.filters.list",
            json!({ "caller": caller, "query": query }),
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
            "mail.filters.delete",
            json!({ "caller": caller, "id": id, "body": parsed }),
        )
        .await?;
    Ok(json_response(res))
}

fn autoresponder_query(
    q: Option<&str>,
) -> Result<std::collections::BTreeMap<String, String>, ApiError> {
    super::ensure_allowed_single_query(q, &["accountId"], "autoresponders accept only accountId")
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
    let query = autoresponder_query(q.as_deref())?;
    let res = state
        .store_read(
            "mail.autoresponders.get",
            json!({ "caller": caller, "query": query }),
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
    let query = autoresponder_query(q.as_deref())?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "mail.autoresponders.put",
            json!({ "caller": caller, "query": query, "body": parsed }),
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
    let query = autoresponder_query(q.as_deref())?;
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "mail.autoresponders.delete",
            json!({ "caller": caller, "query": query, "body": parsed }),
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
    let planned = crate::mail_import::plan(&parsed).map_err(ApiError::from_xpanel)?;
    let dry_run = match parsed.get("dryRun") {
        None | Some(Value::Bool(false)) => false,
        Some(Value::Bool(true)) => true,
        Some(_) => {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "dryRun must be true or false",
            ));
        }
    };
    let account_id = match caller.account_id() {
        Some(own) => own.to_owned(),
        None => parsed
            .get("accountId")
            .and_then(Value::as_str)
            .filter(|a| !a.trim().is_empty())
            .ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, "accountId is required"))?
            .to_owned(),
    };
    let account = state
        .assert_can_access_account(&caller, &account_id, "mail.import_csv", true)
        .await?;
    let forwarders = planned
        .iter()
        .any(|p| matches!(p, crate::mail_import::Planned::Forwarder { .. }));
    let tools: &[&str] = if forwarders {
        &["email-accounts", "forwarders"]
    } else {
        &["email-accounts"]
    };
    state
        .assert_account_features(&caller, &account, tools)
        .await?;
    // Thousands of password hashes take seconds: they stay off the request threads.
    let rows: Vec<Value> = tokio::task::spawn_blocking(move || {
        planned
            .iter()
            .map(|p| {
                let hash = match p {
                    crate::mail_import::Planned::Mailbox { password, .. } if !dry_run => {
                        Some(xpanel_os::service_password::hash(password))
                    }
                    _ => None,
                };
                p.to_value(hash.as_deref())
            })
            .collect()
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "password hashing failed"))?;
    let params = json!({ "accountId": account.id, "rows": rows });
    let res = if dry_run {
        state.store_read("mail.import_csv.preview", params).await?
    } else {
        state
            .store_mutate(&caller, "mail.import_csv", params)
            .await?
    };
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
    let query = q.unwrap_or_default();
    let before_uid = crate::mail_quarantine::before_uid(&query).map_err(ApiError::from_xpanel)?;
    let context = state
        .store_read(
            "mail.quarantine.context",
            json!({ "caller": caller, "query": query }),
        )
        .await?;
    let Some(mailbox) = context["mailbox"].as_str() else {
        return Ok(json_response(json!({
            "context": context,
            "quarantine": { "state": "unavailable", "reason": "no_mailboxes" },
        })));
    };
    let quarantine = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            "/host/mail/quarantine/list",
            Some(json!({
                "accountId": context["accountId"],
                "mailbox": mailbox,
                "beforeUid": before_uid,
            })),
        )
        .await?;
    Ok(json_response(
        json!({ "context": context, "quarantine": quarantine }),
    ))
}

/// Release, delete or expire held messages of one of the caller's mailboxes; the outcome the
/// host reads back is returned and audited as it is.
async fn mail_quarantine_change(
    state: &AppState,
    headers: &HeaderMap,
    meta: Option<&RequestMeta>,
    query: Option<&str>,
    body: &Bytes,
    action: &str,
) -> Result<Response, ApiError> {
    require_any_entry_point(state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    let caller = state.authenticate_request(headers, meta).await?;
    assert_mail_panel_caller(
        state,
        &caller,
        "mail.quarantine.write",
        &["spam-quarantine"],
    )
    .await?;
    let parsed = parse_json_object(body)?;
    let input = crate::mail_quarantine::mutation_body(action, query, &parsed)
        .map_err(ApiError::from_xpanel)?;
    let context = state
        .store_read(
            "mail.quarantine.context",
            json!({ "caller": caller, "query": query.unwrap_or(""), "mailbox": input["mailbox"] }),
        )
        .await?;
    let mut payload = input;
    payload.insert("accountId".to_owned(), context["accountId"].clone());
    payload.insert("mailbox".to_owned(), context["mailbox"].clone());
    let outcome = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/host/mail/quarantine/{action}"),
            Some(Value::Object(payload)),
        )
        .await;
    let (result_state, removed) = match &outcome {
        Ok(r) => (
            r["state"].as_str().unwrap_or("unknown").to_owned(),
            r.get("removed").cloned(),
        ),
        Err(e) if e.detail.get("stateChanged") != Some(&json!(false)) => {
            ("unknown".to_owned(), None)
        }
        Err(_) => ("refused".to_owned(), None),
    };
    let mut detail = std::collections::BTreeMap::from([("state".to_owned(), json!(result_state))]);
    if let Some(n) = removed {
        detail.insert("removed".to_owned(), n);
    }
    let _ = state
        .emit_audit(
            NewAuditEntry {
                actor: caller.username().to_owned(),
                action: format!("mail.quarantine.{action}"),
                target: format!("mailbox:{}", context["mailbox"].as_str().unwrap_or("")),
                detail,
                outcome: if matches!(result_state.as_str(), "released" | "deleted" | "expired") {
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
    Ok(json_response(
        json!({ "context": context, "result": outcome? }),
    ))
}

async fn mail_quarantine_release(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    mail_quarantine_change(
        &state,
        &headers,
        meta.as_deref(),
        q.as_deref(),
        &body,
        "release",
    )
    .await
}

async fn mail_quarantine_delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    mail_quarantine_change(
        &state,
        &headers,
        meta.as_deref(),
        q.as_deref(),
        &body,
        "delete",
    )
    .await
}

async fn mail_quarantine_expire(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    mail_quarantine_change(
        &state,
        &headers,
        meta.as_deref(),
        q.as_deref(),
        &body,
        "expire",
    )
    .await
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

/// Runs a mailbox's BoxTrapper call; every change to settings, lists or held mail is audited.
pub(super) async fn boxtrapper_op(
    state: &AppState,
    caller: &CallerContext,
    op: &str,
    payload: Value,
) -> Result<Value, ApiError> {
    let call = &payload["body"];
    let queue_op = call["op"].as_str().unwrap_or_default();
    let action = match (op, queue_op) {
        ("webmail.boxtrapper.update", _) => Some("mail.boxtrapper.settings".to_owned()),
        ("webmail.boxtrapper.queue", "act") => Some(format!(
            "mail.boxtrapper.{}",
            call["args"]["action"]
                .as_str()
                .filter(|a| ["deliver", "allow", "delete", "ignore", "deny"].contains(a))
                .unwrap_or("act")
        )),
        ("webmail.boxtrapper.queue", "lists-set") => Some("mail.boxtrapper.lists".to_owned()),
        ("webmail.boxtrapper.queue", "lists") if call["args"].get("lists").is_some() => {
            Some("mail.boxtrapper.lists".to_owned())
        }
        _ => None,
    };
    let mailbox = payload["mailbox"].as_str().unwrap_or_default().to_owned();
    let messages = call["args"]["ids"].as_array().map(Vec::len);
    let res = state.mailbox_op(Some(caller), op, payload).await;
    let Some(action) = action else { return res };
    state
        .emit_audit(
            NewAuditEntry {
                actor: caller.username().to_owned(),
                action,
                target: format!("mailbox:{mailbox}"),
                detail: messages
                    .map(|n| ("messages".to_owned(), json!(n)))
                    .into_iter()
                    .collect(),
                outcome: if res.is_ok() {
                    xpanel_core::AuditOutcome::Ok
                } else {
                    xpanel_core::AuditOutcome::Failed
                },
                principal_id: Some(caller.principal_id().to_owned()),
                ip: caller.ip.clone(),
            },
            None,
        )
        .await?;
    res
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
    let res = boxtrapper_op(
        &state,
        &caller,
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
    let res = boxtrapper_op(
        &state,
        &caller,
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
    let mut detail = std::collections::BTreeMap::new();
    if let Some(domain) = parsed.get("domain").filter(|v| v.is_string()) {
        detail.insert("domain".to_owned(), domain.clone());
    }
    // The request waits on the CA's validation, so the host runs it as an `ssl.issue` job.
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/certificates/issue", acc.username),
            Some(Value::Object(parsed)),
        )
        .await;
    let outcome = crate::audit_outcome(&res, &mut detail);
    let action = "certificates.requested";
    account_audit(&state, &caller, &acc, action, detail, outcome).await;
    agent_reply(&state, &caller, &headers, res?, StatusCode::CREATED).await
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
        .install_domain_certificate(&caller, &acc, parsed)
        .await?;
    Ok(json_response(res))
}

async fn account_certificates_delete(
    State(state): State<AppState>,
    Path((account, id)): Path<(String, String)>,
    headers: HeaderMap,
    meta: Option<Extension<RequestMeta>>,
    body: Bytes,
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
    let parsed = parse_json_object(&body)?;
    let res = state
        .store_mutate(
            &caller,
            "certificates.delete",
            json!({ "accountId": acc.id, "id": id, "body": parsed }),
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
    body: Bytes,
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
    let parsed = parse_json_object(&body)?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::DELETE,
            &format!("/accounts/{}/ssl/{kind}/{id}", acc.username),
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
        .assert_account_features(&caller, &account, &[crate::account_git::FEATURE])
        .await?;
    let res = crate::account_git::list(&state, &caller, &account).await?;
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
        .assert_account_features(&caller, &account, &[crate::account_git::FEATURE])
        .await?;
    let parsed = parse_json_object(&body)?;
    let res = crate::account_git::operate(&state, &caller, &account, parsed).await?;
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
        .assert_account_features(&caller, &account, &[crate::account_git::FEATURE, "gitweb"])
        .await?;
    let query =
        crate::account_git::registered_view_query(&state, &account, q.as_deref().unwrap_or(""))?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/git/view?{query}", account.username),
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
    let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-');
    if !archive.ends_with(".gz") || archive.contains("..") || !archive.bytes().all(plain) {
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
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let (caller, account) = assert_active_owner(
        &state,
        &headers,
        meta.as_deref(),
        &Method::GET,
        "/api/account/web-stats",
        "analytics.read",
    )
    .await?;
    if !crate::web_stats::reports_available(&state.disabled_plan_features(&account.plan_id).await?)
    {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "this feature is disabled by the account plan",
        ));
    }
    // Only the selectors pass, re-encoded, so nothing else reaches the agent's query.
    let query = {
        let raw = q.unwrap_or_default();
        let mut out = url::form_urlencoded::Serializer::new(String::new());
        for (k, v) in url::form_urlencoded::parse(raw.as_bytes()) {
            out.append_pair(&k, &v);
        }
        out.finish()
    };
    let path = format!("/accounts/{}/web-stats", account.username);
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &if query.is_empty() {
                path
            } else {
                format!("{path}?{query}")
            },
            None,
        )
        .await?;
    if res["context"]["username"].as_str() != Some(account.username.as_str()) {
        return Err(ApiError::unchanged(
            ErrorCode::ServiceUnavailable,
            "the statistics view did not match this account",
        ));
    }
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
    let mut res = state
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
        .await?;
    // Generated pages carry text from visitors' requests: they run no script and reach nothing
    // but their own images.
    let headers = res.headers_mut();
    headers.insert(
        axum::http::header::CONTENT_SECURITY_POLICY,
        axum::http::HeaderValue::from_static(
            "sandbox allow-same-origin; default-src 'none'; img-src 'self'; \
             style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
        ),
    );
    headers.insert(
        axum::http::header::X_CONTENT_TYPE_OPTIONS,
        axum::http::HeaderValue::from_static("nosniff"),
    );
    Ok(res)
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
    RawQuery(q): RawQuery,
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
    let query =
        ensure_allowed_single_query(q.as_deref(), &["fresh"], "site health accepts only fresh")?;
    let suffix = match query.get("fresh").map(String::as_str) {
        None => "",
        Some("true") => "?fresh=true",
        Some(_) => {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "fresh accepts only true",
            ));
        }
    };
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/site-health{suffix}", account.username),
            None,
        )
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
    let query = ensure_allowed_single_query(
        q.as_deref(),
        &["domain"],
        "traffic monitor accepts only an optional domain selector",
    )?;
    let suffix = match query.get("domain") {
        None => String::new(),
        Some(name) => {
            let name = xpanel_core::validation::validate_domain_name(name).map_err(|_| {
                ApiError::unchanged(ErrorCode::Validation, "domain must be a valid hostname")
            })?;
            format!("?domain={name}")
        }
    };
    let mut res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/traffic-monitor{suffix}", account.username),
            None,
        )
        .await?;
    // The block action saves into the IP Blocker: hand out its revision and what it covers.
    let available = state
        .assert_account_features(&caller, &account, &["ip-blocker"])
        .await
        .is_ok();
    let blocker = state
        .store_read("account.ip_blocker.get", json!({ "accountId": account.id }))
        .await?;
    let entries: Vec<&str> = blocker["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| e["entry"].as_str())
        .collect();
    for row in res["topClientIps"].as_array_mut().into_iter().flatten() {
        let ip = row["ip"].as_str().unwrap_or_default();
        row["blocked"] = json!(crate::ip_blocker::covers(&entries, ip));
    }
    res["ipBlocker"] = json!({
        "available": available, "revision": blocker["revision"], "blockedCount": entries.len(),
    });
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
    let (Some(expected), Some(ip), 2) = (
        parsed.get("expectedRevision").and_then(Value::as_str),
        parsed
            .get("ip")
            .and_then(Value::as_str)
            .filter(|ip| ip.len() <= 100),
        parsed.len(),
    ) else {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "expectedRevision and ip (IPv4, IPv6, or CIDR) are required",
        ));
    };
    let blocks = crate::ip_blocker::parse_address_or_cidr(ip).map_err(|code| {
        ApiError::from_xpanel(crate::ip_blocker::field_error(
            "use a valid non-loopback IPv4, IPv6, or CIDR address",
            "ip",
            code,
        ))
    })?;
    let res = state
        .store_mutate(
            &caller,
            "account.ip_blocker.post",
            json!({ "accountId": account.id, "body": { "expectedRevision": expected, "add": blocks } }),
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
) -> Result<Response, ApiError> {
    require_any_entry_point(&state, &[EntryPoint::Xpanel, EntryPoint::Xwhm])?;
    if !is_canonical_uuid(&domain_id) {
        return Err(ApiError::unchanged(ErrorCode::NotFound, "domain not found"));
    }
    let caller = state
        .authenticate_request(&headers, meta.as_deref())
        .await?;
    let (account, domain) = assert_domain_access(
        &state,
        &caller,
        &domain_id,
        "analytics.websites",
        &["traffic-monitor"],
    )
    .await?;
    let name = domain["name"].as_str().unwrap_or_default();
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!(
                "/accounts/{}/traffic-monitor?domain={name}",
                account.username
            ),
            None,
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
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/optimize", account.username),
            None,
        )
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
    Ok(json_response(
        crate::server_php::with_php_settings(&state, res).await,
    ))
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

async fn account_php_slow_log(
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
        "/api/account/php/slow-log",
        "php.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["multiphp-ini-editor"])
        .await?;
    let suffix = q.map(|s| format!("?{s}")).unwrap_or_default();
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/php/slow-log{suffix}", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

async fn account_php_slow_log_set(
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
        "/api/account/php/slow-log",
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
            "account.php_slow_log.set",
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

async fn account_composer(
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
        "/api/account/composer",
        "composer.read",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["composer"])
        .await?;
    // Only the one saved-site selector the agent accepts; it refuses anything else.
    let suffix = q.map(|s| format!("?{s}")).unwrap_or_default();
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/composer{suffix}", account.username),
            None,
        )
        .await?;
    Ok(json_response(res))
}

/// Records a request for a Composer run in a site of the account.
pub(crate) async fn composer_audit(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
    asked: &Value,
    res: &Result<Value, ApiError>,
) {
    let mut detail = ["action", "domainId", "scripts"]
        .map(|key| (key.to_owned(), asked[key].clone()))
        .into();
    let outcome = crate::audit_outcome(res, &mut detail);
    let action = "composer.dependencies.requested";
    account_audit(state, caller, account, action, detail, outcome).await;
}

async fn account_composer_run(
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
        "/api/account/composer",
        "composer.write",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["composer"])
        .await?;
    let parsed = Value::Object(parse_json_object(&body)?);
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/composer", account.username),
            Some(parsed.clone()),
        )
        .await;
    composer_audit(&state, &caller, &account, &parsed, &res).await;
    Ok(json_response(res?))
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
    let detail = [
        (
            "action".to_owned(),
            parsed.get("action").cloned().unwrap_or_default(),
        ),
        (
            "module".to_owned(),
            parsed.get("module").cloned().unwrap_or_default(),
        ),
    ]
    .into();
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/perl-modules", account.username),
            Some(Value::Object(parsed)),
        )
        .await;
    account_audit(
        &state,
        &caller,
        &account,
        "account.perl_modules",
        detail,
        if res.is_ok() {
            xpanel_core::AuditOutcome::Ok
        } else {
            xpanel_core::AuditOutcome::Failed
        },
    )
    .await;
    Ok(json_response(res?))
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
    let detail = [
        (
            "op".to_owned(),
            parsed.get("op").cloned().unwrap_or_default(),
        ),
        (
            "path".to_owned(),
            parsed.get("path").cloned().unwrap_or_default(),
        ),
    ]
    .into();
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/images", account.username),
            Some(Value::Object(parsed)),
        )
        .await;
    account_audit(
        &state,
        &caller,
        &account,
        "account.images",
        detail,
        if res.is_ok() {
            xpanel_core::AuditOutcome::Ok
        } else {
            xpanel_core::AuditOutcome::Failed
        },
    )
    .await;
    Ok(json_response(res?))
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
    let mut res = state
        .store_read("account.waf.get", json!({ "accountId": account.id }))
        .await?;
    // What the running web server enforces, read from the host; absent while the host cannot say.
    let live = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            "/host/security-tools/waf-status",
            None,
        )
        .await
        .ok();
    res["live"] = live.map_or(Value::Null, |l| {
        json!({
            "crsVersion": l["crs"]["version"],
            "active": {
                "lists": l["active"]["lists"],
                "modsecurity": l["active"]["modsecurity"],
            },
        })
    });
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
    let expected = parsed
        .get("expectedRevision")
        .and_then(Value::as_str)
        .filter(|r| r.len() == 64 && r.bytes().all(|b| b.is_ascii_hexdigit()));
    let change = match (
        expected,
        parsed.len(),
        parsed.get("add").and_then(Value::as_str),
        parsed.get("remove").and_then(Value::as_str),
    ) {
        (Some(_), 2, Some(add), None) if add.len() <= 255 => {
            json!({ "add": crate::ip_blocker::resolve_input(add).await.map_err(ApiError::from_xpanel)? })
        }
        (Some(_), 2, None, Some(remove)) if remove.len() <= 255 => json!({ "remove": remove }),
        _ => {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "a change takes expectedRevision and exactly one of add or remove",
            ));
        }
    };
    let mut change_body = change;
    change_body["expectedRevision"] = json!(expected);
    let res = state
        .store_mutate(
            &caller,
            "account.ip_blocker.post",
            json!({ "accountId": account.id, "body": change_body }),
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

/// Lets single pages of the account's sites, or all of them, out of the page cache at once. The
/// plugin the panel puts into a WordPress calls it when a post changes.
async fn account_edge_cache_purge(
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
        "/api/account/edge-cache/purge",
        "edge.write",
    )
    .await?;
    state
        .assert_account_features(&caller, &account, &["nginx-cache-control"])
        .await?;
    let body = parse_json_object(&body)?;
    reject_unknown_keys(&body, &["host", "paths"], "a purge")?;
    let path = format!("/accounts/{}/page-cache/purge", account.username);
    let done = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &path,
            Some(Value::Object(body)),
        )
        .await?;
    Ok(json_response(done))
}

fn leech_rel(account: &Account) -> String {
    xpanel_state::paths::account_setting(
        &account.username,
        xpanel_state::paths::AccountSetting::EdgeLeech,
    )
}

/// The saved Leech Protection record of an account, as stored (`null` when none is saved).
fn leech_raw(state: &AppState, account: &Account) -> Result<Value, ApiError> {
    state
        .store
        .read_json_value(&leech_rel(account))
        .map(|v| v.unwrap_or(Value::Null))
        .map_err(|_| {
            ApiError::unchanged(
                ErrorCode::PreconditionFailed,
                "saved leech protection settings are unreadable; review them before changing them",
            )
        })
}

fn leech_view(account: &Account, raw: &Value, agent: Option<Value>) -> Value {
    let agent = agent.unwrap_or_else(
        || json!({ "capabilities": { "canSave": false, "reason": null }, "folders": [] }),
    );
    json!({
        "context": { "accountId": account.id, "username": account.username },
        "state": if raw.is_null() { "default" } else if agent["folders"].is_array() && raw["version"] == 1 { "saved" } else { "invalid" },
        "revision": crate::session::sha256_hex(&raw.to_string()),
        "limit": 100,
        "updatedAt": raw["updatedAt"],
        "capabilities": agent["capabilities"],
        "folders": agent["folders"],
    })
}

async fn leech_agent(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
    request: Value,
) -> Result<Value, ApiError> {
    state
        .forward_agent_json(
            Some(caller),
            Method::POST,
            &format!("/accounts/{}/leech-protection", account.username),
            Some(request),
        )
        .await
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
    let raw = leech_raw(&state, &account)?;
    // The agent refuses a record that is no longer canonical; the page then shows it for review.
    let agent = match leech_agent(&state, &caller, &account, json!({ "op": "status" })).await {
        Ok(v) => Some(v),
        Err(e) if e.status == StatusCode::PRECONDITION_FAILED && !raw.is_null() => None,
        Err(e) => return Err(e),
    };
    Ok(json_response(leech_view(&account, &raw, agent)))
}

/// Saves one folder or removes it, then the agent renders the folder file.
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
    let mut keys: Vec<&str> = parsed.keys().map(String::as_str).collect();
    keys.sort_unstable();
    let expected = parsed
        .get("expectedRevision")
        .and_then(Value::as_str)
        .filter(|r| r.len() == 64)
        .ok_or_else(|| {
            ApiError::unchanged(ErrorCode::Validation, "the exact read revision is required")
        })?;
    let folder = match keys.as_slice() {
        ["expectedRevision", "folder"] => Some(
            leech_agent(
                &state,
                &caller,
                &account,
                json!({ "op": "check", "folder": parsed["folder"] }),
            )
            .await?["folder"]
                .take(),
        ),
        ["expectedRevision", "remove"] => None,
        _ => {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "a change takes expectedRevision and exactly one of folder or remove",
            ));
        }
    };
    let path = folder
        .as_ref()
        .map_or_else(|| parsed["remove"].clone(), |f| f["path"].clone());
    let raw = leech_raw(&state, &account)?;
    if crate::session::sha256_hex(&raw.to_string()) != expected {
        return Err(ApiError::unchanged(
            ErrorCode::Conflict,
            "saved leech protection settings changed; read them before saving",
        ));
    }
    let current: Vec<Value> = if raw.is_null() {
        Vec::new()
    } else {
        raw["folders"]
            .as_array()
            .cloned()
            .filter(|_| raw["version"] == 1)
            .ok_or_else(|| {
                ApiError::unchanged(
                    ErrorCode::PreconditionFailed,
                    "saved leech protection settings require review before changing them",
                )
            })?
    };
    if folder.is_none() && !current.iter().any(|f| f["path"] == path) {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "the folder is not saved",
        ));
    }
    let mut folders: Vec<Value> = current
        .into_iter()
        .filter(|f| f["path"] != path)
        .chain(folder.clone())
        .collect();
    folders.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
    if folders.len() > 100 {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "at most 100 folders are saved",
        ));
    }
    let record =
        json!({ "version": 1, "folders": folders, "updatedAt": crate::session::now_iso_utc() });
    state
        .store
        .write_setting_json(&leech_rel(&account), &record, 0o600)
        .map_err(ApiError::from_xpanel)?;
    let mut detail = std::collections::BTreeMap::new();
    detail.insert("path".to_owned(), path.clone());
    if let Some(f) = &folder {
        for k in ["maxLogins", "disableUsers"] {
            detail.insert(k.to_owned(), f[k].clone());
        }
        detail.insert("alert".to_owned(), json!(!f["alertEmail"].is_null()));
    }
    let action = if folder.is_some() {
        "account.leech_protection.saved"
    } else {
        "account.leech_protection.removed"
    };
    account_audit(
        &state,
        &caller,
        &account,
        action,
        detail,
        xpanel_core::AuditOutcome::Ok,
    )
    .await;
    let applied = leech_agent(&state, &caller, &account, json!({ "op": "apply", "path": path })).await.map_err(|_| {
        ApiError::from_xpanel(xpanel_core::XpanelError::with_detail(
            ErrorCode::ServiceUnavailable,
            "the settings were saved but the folder could not be updated; read them before retrying",
            [("stateChanged".to_owned(), json!(true)), ("verificationRequired".to_owned(), json!(true))].into_iter().collect(),
        ))
    })?;
    Ok(json_response(leech_view(&account, &record, Some(applied))))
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
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!("/accounts/{}/cloudflare", account.username),
            None,
        )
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
    let query =
        ensure_allowed_single_query(q.as_deref(), &["domain"], "exactly one domain is required")?;
    let domain = query
        .get("domain")
        .map(|d| d.trim().to_ascii_lowercase())
        .filter(|d| {
            !d.is_empty()
                && d.len() <= 253
                && d.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
        })
        .ok_or_else(|| {
            ApiError::unchanged(ErrorCode::Validation, "exactly one domain is required")
        })?;
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::GET,
            &format!(
                "/accounts/{}/cloudflare/zone?domain={domain}",
                account.username
            ),
            None,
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
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/cloudflare/purge", account.username),
            Some(Value::Object(parsed)),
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
    if body.len() > 1024 {
        return Err(ApiError::unchanged(
            ErrorCode::LimitExceeded,
            "the diagnostic request is too large",
        ));
    }
    let parsed = parse_json_object(&body)?;
    let _permit = NetworkToolsPermit::admit(&account.id)?;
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

const NETWORK_TOOLS_RUNS_PER_MINUTE: usize = 10;

/// Per account: start times of its recent diagnostics and whether one is running.
type NetworkToolsRuns = std::collections::HashMap<String, (Vec<std::time::Instant>, bool)>;

static NETWORK_TOOLS_RUNS: std::sync::LazyLock<std::sync::Mutex<NetworkToolsRuns>> =
    std::sync::LazyLock::new(Default::default);

/// In-process admission: one diagnostic at a time and at most ten per rolling minute for each
/// account, so the server is never a scanner. Dropping the permit ends the run.
struct NetworkToolsPermit(String);

impl NetworkToolsPermit {
    fn admit(account_id: &str) -> Result<Self, ApiError> {
        let window = std::time::Duration::from_secs(60);
        let now = std::time::Instant::now();
        let mut runs = NETWORK_TOOLS_RUNS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (started, running) = runs.entry(account_id.to_owned()).or_default();
        if *running {
            return Err(ApiError::unchanged(
                ErrorCode::Conflict,
                "another network diagnostic is already running for this account",
            ));
        }
        started.retain(|t| now.duration_since(*t) < window);
        if started.len() >= NETWORK_TOOLS_RUNS_PER_MINUTE {
            let wait = window.saturating_sub(now.duration_since(started[0]));
            let mut err = ApiError::unchanged(
                ErrorCode::LimitExceeded,
                format!(
                    "at most {NETWORK_TOOLS_RUNS_PER_MINUTE} network diagnostics can run per minute"
                ),
            );
            err.detail
                .insert("retryAfterSeconds".to_owned(), json!(wait.as_secs().max(1)));
            return Err(err);
        }
        started.push(now);
        *running = true;
        Ok(Self(account_id.to_owned()))
    }
}

impl Drop for NetworkToolsPermit {
    fn drop(&mut self) {
        let mut runs = NETWORK_TOOLS_RUNS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, running)) = runs.get_mut(&self.0) {
            *running = false;
        }
    }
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
    let res = crate::api_shell::read(
        &state,
        &caller,
        crate::api_shell::DeveloperSurface::Account,
        &headers,
        meta.as_deref(),
        &parsed,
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
    Ok(json_response(xpanel_contract::openapi::document(
        xpanel_contract::Surface::Account,
    )))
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
    let res = crate::api_shell::call(
        &state,
        &caller,
        xpanel_cli::functions::CliApiCommand::Xuapi,
        &headers,
        meta.as_deref(),
        &parsed,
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

/// The audit name of a change of the account's own programs, with the name of what it changes;
/// none for an operation that does not exist. The request also holds environment values, which the
/// log must not have.
fn runtime_audit(
    asked: &Map<String, Value>,
) -> Option<(String, std::collections::BTreeMap<String, Value>)> {
    let action = format!("account.runtime.{}", asked.get("op")?.as_str()?);
    xpanel_core::audit::audit_label_msgid(&action)?;
    let inside = ["app", "worker", "container"]
        .iter()
        .find_map(|key| asked.get(*key)?.get("name"));
    let name = (asked.get("name").or(inside))
        .or_else(|| asked.get("service"))
        .and_then(Value::as_str);
    let named = name.map(|name| ("name".to_owned(), json!(name)));
    Some((action, named.into_iter().collect()))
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
    // Background runs (dependency installs, a web app's fetch and build) are accepted, not done.
    let background = matches!(
        parsed.get("op").and_then(Value::as_str),
        Some("app.deps" | "webapp.stage" | "webapp.deploy" | "webapp.redeploy")
    );
    let audited = runtime_audit(&parsed);
    let res = state
        .forward_agent_json(
            Some(&caller),
            Method::POST,
            &format!("/accounts/{}/runtime", account.username),
            Some(Value::Object(parsed)),
        )
        .await;
    if let Some((action, mut detail)) = audited {
        let outcome = crate::audit_outcome(&res, &mut detail);
        account_audit(&state, &caller, &account, &action, detail, outcome).await;
    }
    let res = res?;
    Ok(if background {
        json_status(res, StatusCode::ACCEPTED)
    } else {
        json_response(res)
    })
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
    let view = crate::applications::view(&state, &caller, &account).await?;
    Ok(json_response(view))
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
    let parsed = Value::Object(parse_json_object(&body)?);
    let res = crate::applications::change(&state, &caller, &account, &parsed).await?;
    agent_reply(&state, &caller, &headers, res, StatusCode::OK).await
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_runtime_change_is_recorded_by_name_without_its_environment() {
        let read = |asked: Value| runtime_audit(asked.as_object().unwrap());
        for (asked, name) in [
            (
                json!({ "op": "worker.save", "worker": { "name": "queue", "env": { "DB_URL": "hidden" } } }),
                "queue",
            ),
            (
                json!({ "op": "container.run", "container": { "name": "web", "env": {} } }),
                "web",
            ),
            (json!({ "op": "app.start", "name": "blog" }), "blog"),
            (json!({ "op": "cache.flush", "service": "redis" }), "redis"),
        ] {
            let (action, detail) = read(asked.clone()).unwrap();
            assert_eq!(
                action,
                format!("account.runtime.{}", asked["op"].as_str().unwrap())
            );
            assert_eq!(detail, [("name".to_owned(), json!(name))].into());
        }
        assert_eq!(read(json!({ "op": "container.prune" })).unwrap().1.len(), 0);
        assert!(read(json!({ "op": "made.up", "name": "x" })).is_none());
    }
}
