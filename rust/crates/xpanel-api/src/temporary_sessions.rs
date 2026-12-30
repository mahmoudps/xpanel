//! What the session of a temporary administrator link may read.
//!
//! Such a session changes nothing, and it reads only what is named here: a route nobody added is
//! refused. A route that hands out a key, a password, a backup, a file, a raw log, or a script or
//! command the administrator wrote stays off the list; the test below names each of them.

use axum::http::Method;
use xpanel_contract::Surface;

/// The contract's read operations a temporary session opens, by module.
const READS: &[(&str, &[&str])] = &[
    ("access", &["get"]),
    (
        "accounts",
        &[
            "admin_get",
            "certificates_list",
            "disk_quotas",
            "enhancements_list",
            "get",
            "health_list",
            "list",
            "operation",
            "preflight_list",
            "rearrange_get",
            "skeleton_get",
            "ssl_certificates_get",
            "ssl_csrs_get",
            "ssl_list",
            "web_templates_get",
        ],
    ),
    (
        "admin",
        &["favorites_get", "notifications_inbox", "preferences_get"],
    ),
    (
        "alerting",
        &[
            "alerts_list",
            "channels_list",
            "deliveries_list",
            "policy_get",
            "rules_get",
        ],
    ),
    ("analytics", &["io", "websites"]),
    ("audit", &["get", "integrity"]),
    (
        "backups",
        &[
            "accounts_get",
            "destinations_list",
            "files_get",
            "files_list",
            "schedule_get",
            "snapshots_list",
            "workspace_destination_lifecycle",
            "workspace_destination_space",
            "workspace_destinations_retention_list",
            "workspace_list",
            "workspace_removed_list",
            "workspace_runs_get",
            "workspace_runs_list",
        ],
    ),
    ("cache", &["get"]),
    ("catalog", &["get"]),
    ("certificate-workspace", &["get", "get_item"]),
    ("databases", &["list", "remote_hosts_get"]),
    (
        "dns",
        &["dnssec_get", "templates_get", "zone_file_get", "zones_get"],
    ),
    ("domains", &["custom_config_get", "list"]),
    ("events", &["recent"]),
    ("feature-lists", &["list"]),
    (
        "firewall",
        &[
            "bans_list",
            "get",
            "history_get",
            "prefix_lists_get",
            "staged_list",
        ],
    ),
    ("generations", &["get"]),
    ("hooks", &["list"]),
    ("ips", &["list", "ranges_get", "usage"]),
    ("jobs", &["get", "get_item", "log_list"]),
    (
        "mail",
        &[
            "boxtrapper_get",
            "boxtrapper_list",
            "domain_forwarders_list",
            "filters_list",
            "forwarders_list",
            "ips_get",
            "mailing_lists_list",
            "mailing_lists_moderation_get",
            "spam_settings_get",
        ],
    ),
    ("plans", &["list"]),
    ("plugins", &["list"]),
    (
        "resellers",
        &["acl_lists", "list", "usage_list", "web_stats_locks"],
    ),
    ("search", &["get"]),
    ("security", &["ssh", "ssh_keys_list", "workspace"]),
    (
        "server",
        &[
            "account_enhancements_get",
            "account_templates_list",
            "announcements_list",
            "antivirus_get",
            "application_projects_list",
            "application_projects_log",
            "cluster_get",
            "composer_list",
            "configuration_health_list",
            "databases_access_hosts_get",
            "databases_engines",
            "databases_names",
            "databases_overview",
            "databases_phpmyadmin_access_get",
            "databases_postgresql",
            "databases_quota_get",
            "databases_servers",
            "databases_service_mongodb",
            "databases_service_mongodb_config_get",
            "databases_service_mongodb_log",
            "databases_service_mysql",
            "databases_service_mysql_config_get",
            "databases_service_mysql_log",
            "databases_service_postgresql",
            "databases_service_postgresql_config_get",
            "databases_service_postgresql_hba_get",
            "databases_service_postgresql_log",
            "databases_service_postgresql_versions",
            "databases_service_redis",
            "databases_service_redis_config_get",
            "databases_service_redis_log",
            "databases_service_redis_versions",
            "databases_settings_get",
            "databases_slow_queries",
            "databases_tuning_get",
            "databases_upgrade",
            "databases_use_get",
            "databases_users",
            "databases_web_clients",
            "db_profiles_get",
            "default_index_get",
            "default_index_list",
            "default_site_list",
            "default_site_requests_list",
            "demo_mode_get",
            "dns_cleanup_scan",
            "dns_cluster_get",
            "dns_nameserver_report_list",
            "dns_tools_get",
            "dns_tools_list",
            "domain_forwards_list",
            "drift_list",
            "error_reporting_get",
            "file_sharing_get",
            "file_sharing_links_list",
            "ftp_log_activity_list",
            "ftp_settings_get",
            "host_daemon_profile_get",
            "host_daemons_list",
            "host_daemons_log",
            "host_ddns_records_list",
            "host_ddns_settings_get",
            "host_directories_list",
            "host_frp_client_get",
            "host_frp_client_log",
            "host_frp_server_get",
            "host_frp_server_log",
            "host_frp_tunnels_list",
            "host_hooks_list",
            "host_hooks_log",
            "host_hosts_entries_list",
            "host_log_cleanup_preview",
            "host_php_guardian_get",
            "host_ram_disks_list",
            "host_scripts_log",
            "host_swap_get",
            "host_tasks_log",
            "host_timezone_get",
            "host_triggers_list",
            "host_triggers_log",
            "host_watchdog_get",
            "info_list",
            "inplace_runs_get",
            "inplace_runs_list",
            "integrations_get",
            "intrusion_get",
            "ips_overview_list",
            "isolation_get",
            "isolation_policy_get",
            "logs_database",
            "logs_retention",
            "logs_security_analysis",
            "mail_auth_status",
            "mail_log_delivery_list",
            "mail_log_monitor_list",
            "mail_maintenance_jobs_list",
            "mail_maintenance_list",
            "mail_marketing",
            "mail_quality_list",
            "mail_queue_list",
            "mail_relayers",
            "mail_send_limits_get",
            "mail_sent_summary",
            "mail_server_get",
            "mailing_lists_list",
            "mailx_backups_list",
            "mailx_get",
            "maintenance_schedule_get",
            "metrics",
            "metrics_export_get",
            "monitoring_get",
            "nginx_proxy",
            "nginx_proxy_domain",
            "nodes_get",
            "notification_templates",
            "overview_list",
            "panel_backups_list",
            "panel_branding_get",
            "panel_branding_list",
            "panel_developer_functions_list",
            "panel_developer_list",
            "panel_developer_openapi_list",
            "panel_languages_catalog_list",
            "panel_languages_list",
            "panel_settings_list",
            "panel_tls_get",
            "panel_whmcs_activity_list",
            "panel_whmcs_list",
            "php_fpm_summary_list",
            "php_get",
            "plan_features_plugins_list",
            "registered_apps",
            "remote_service_ips_get",
            "repair_areas_get",
            "repair_get",
            "resolvers_get",
            "role_profile_get",
            "schedulers_list",
            "sec_admin_group_get",
            "sec_antivirus_scope_get",
            "sec_auto_dns_get",
            "sec_autossl_get",
            "sec_cleaner_get",
            "sec_cleaner_site_get",
            "sec_cleaner_trace_get",
            "sec_cloudflare_waf_get",
            "sec_compiler_access_get",
            "sec_dns_cluster_get",
            "sec_dns_cluster_verify",
            "sec_dns_providers",
            "sec_dns_providers_records",
            "sec_dns_providers_zone",
            "sec_external_auth_get",
            "sec_flood_get",
            "sec_fork_bomb_get",
            "sec_outbound_spam_get",
            "sec_php_functions_get",
            "sec_process_killer_get",
            "sec_reputation_get",
            "sec_security_questions_get",
            "sec_sign_in_get",
            "sec_sign_in_lockouts",
            "sec_site_cookies_get",
            "sec_smtp_restrictions_get",
            "sec_traceroute_get",
            "sec_waf_get",
            "sec_waf_rules_get",
            "sec_waf_sensor_get",
            "sec_waf_sites_get",
            "sec_waf_vendors_get",
            "sec_webdisk_tls_get",
            "security_access_summary_list",
            "server_health_list",
            "server_limits_list",
            "server_observation_get",
            "service_manager_list",
            "service_selection_get",
            "services_certificates",
            "services_change_log",
            "services_dns",
            "services_dns_zone_check",
            "services_ftp",
            "services_list",
            "services_openlitespeed",
            "services_package_check",
            "services_pear",
            "services_process_log",
            "services_source_builds",
            "settings_get",
            "settings_index",
            "site_software_get",
            "site_software_instances",
            "software_addon_config_get",
            "software_addon_services",
            "software_center_get",
            "software_center_list",
            "software_containers",
            "software_containers_accounts",
            "software_containers_detail",
            "software_containers_engine",
            "software_containers_policy",
            "software_containers_scope",
            "software_containers_search",
            "software_containers_stack_logs",
            "software_deployments",
            "software_one_click",
            "ssh_autoban_get",
            "ssh_get",
            "ssl_certificates_get",
            "ssl_csrs_get",
            "ssl_list",
            "support_list",
            "system_mail_get",
            "terminal_list",
            "themes_list",
            "trusted_proxies_get",
            "trusted_proxies_list",
            "tuning_get",
            "tweak_settings_get",
            "update_preferences_get",
            "updates_get",
            "upgrade",
            "upgrade_packages",
            "upgrade_status",
            "web_stack_list",
        ],
    ),
    ("service-users", &["list"]),
    ("setup", &["wizard_list"]),
    (
        "transfers",
        &[
            "convert_addon",
            "cpanel_imports_inbox_get",
            "cpanel_imports_report_get",
            "cpanel_imports_switch_get",
            "server_settings_get",
            "sessions_list",
        ],
    ),
    (
        "web-features",
        &[
            "directory_privacy_get",
            "error_pages_get",
            "handlers_get",
            "hotlink_protection_get",
            "indexes_get",
            "mime_types_get",
            "redirects_get",
        ],
    ),
    ("web-stats", &["get"]),
];

/// The reads outside the contract that the interface itself needs.
const INTERFACE_READS: &[&str] = &[
    "/api/auth/context",
    "/api/auth/me",
    "/api/auth/ui-preferences",
    "/api/server/account-trash",
    "/api/ws",
];

/// Whether a temporary session may make this request: a read on the list, or its own sign-out.
pub fn may(method: &Method, path: &str) -> bool {
    if !matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS) {
        return path == "/api/auth/logout";
    }
    INTERFACE_READS.contains(&path)
        || (path.starts_with("/api/auth/ui-themes/") && path.ends_with("/tokens.css"))
        || xpanel_contract::route(Surface::Server, "GET", path).is_some_and(listed)
}

fn listed(op: &xpanel_contract::Operation) -> bool {
    READS
        .iter()
        .any(|(module, names)| *module == op.module && names.contains(&op.fn_name))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reads that hand out more than a view: each new read of the contract joins this list or
    /// the one above.
    const REFUSED: &[&str] = &[
        "accounts.ssl_keys_get",
        "audit.export",
        "backups.files_get_item",
        "backups.workspace_credentials",
        "databases.export",
        "firewall.export_list",
        "plugins.package",
        "server.config_export",
        "server.databases_processes",
        "server.databases_root_password_get",
        "server.ftp_log_raw",
        "server.host_saved_commands_list",
        "server.host_scripts_list",
        "server.host_tasks_list",
        "server.logs_raw",
        "server.logs_raw_download",
        "server.mailx_backup_get",
        "server.nodes_peer_identity",
        "server.panel_access_get",
        "server.panel_access_temporary_activity",
        "server.panel_access_temporary_list",
        "server.panel_backups_download",
        "server.panel_whmcs_module_list",
        "server.root_password_list",
        "server.sec_cleaner_file_get",
        "server.sec_panel_access_get",
        "server.services_web_status",
        "server.ssl_keys_get",
        "server.support_bundle_list",
        "server.theme_package",
        "transfers.credentials_list",
        "transfers.source_accounts_package_artifact",
        "transfers.source_accounts_package_get",
        "transfers.source_inventory",
        "transfers.ssh_key",
    ];

    #[test]
    fn every_read_of_the_contract_is_either_opened_or_refused_by_name() {
        let reads: Vec<_> = xpanel_contract::operations(Surface::Server)
            .iter()
            .filter(|op| op.method == "GET")
            .collect();
        let unsorted: Vec<&str> = reads
            .iter()
            .filter(|op| listed(op) == REFUSED.contains(&op.id.as_str()))
            .map(|op| op.id.as_str())
            .collect();
        assert_eq!(unsorted, [""; 0]);
        let known = |id: &str| reads.iter().any(|op| op.id == id);
        for (module, names) in READS {
            for name in *names {
                assert!(known(&format!("{module}.{name}")), "{module}.{name}");
            }
        }
        for id in REFUSED {
            assert!(known(id), "{id}");
        }
    }

    #[test]
    fn only_reads_on_the_list_and_the_sign_out_pass() {
        for path in ["/api/accounts", "/api/auth/me", "/api/server/server-health"] {
            assert!(may(&Method::GET, path), "{path}");
        }
        for path in [
            "/api/server/panel-backups/panel-backup.tar.zst",
            "/api/accounts/alice/ssl/keys/0123456789abcdef0123456789abcdef",
            "/api/auth/api-tokens",
            "/api/auth/sessions",
            "/api/server/not-in-the-contract",
            "/share/a",
        ] {
            assert!(!may(&Method::GET, path), "{path}");
        }
        assert!(may(&Method::POST, "/api/auth/logout"));
        assert!(!may(&Method::POST, "/api/accounts"));
        assert!(!may(&Method::DELETE, "/api/accounts/alice"));
    }
}
