//! Supported Linux OS detection (`ubuntu-22.04`, `ubuntu-24.04`, `almalinux-9/10`,
//! `rocky-9/10`, `centos-stream-9/10`) and host service configuration renderers.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use xpanel_core::{ApacheMpm, Engine, OsFamily, Result};

pub mod account_config;
pub mod account_logs;
pub mod crypto;
pub mod db;
pub mod dns;
pub mod dns_cluster;
pub mod geoip;
pub mod git;
pub mod host_tuning;
pub mod mail;
pub mod mail_policy;
pub mod mail_routing;
pub mod mail_sieve;
pub mod mail_spam;
pub mod nfs;
pub mod os_release;
pub mod panel_release;
pub mod pg_scram;
pub mod profiles;
pub mod proxy_projects;
pub mod server_roles;
pub mod systemd;
pub mod time_util;
pub mod types;
pub mod validate;
pub mod web;
pub mod web_backend;
pub mod web_stats;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SupportedOsId {
    Ubuntu,
    Centos,
    Almalinux,
    Rocky,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OsRelease {
    pub id: String,
    pub id_like: Vec<String>,
    pub version_id: String,
    pub version_codename: String,
    pub name: String,
    pub pretty_name: String,
    pub platform_id: String,
    pub fields: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SupportedOs {
    pub family: OsFamily,
    pub id: SupportedOsId,
    pub version_id: String,
    pub major: u16,
    pub codename: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallOptions {
    pub engine: Engine,
    pub php_versions: Vec<String>,
    pub with_mail: bool,
    pub with_dns: bool,
    pub with_ftp: bool,
    #[serde(default)]
    pub apache_mpm: Option<ApacheMpm>,
    #[serde(default)]
    pub with_mod_security: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderedFile {
    pub path: String,
    pub content: String,
    pub mode: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallBundle {
    pub actions: Vec<types::HostAction>,
    pub files: Vec<RenderedFile>,
    pub warnings: Vec<types::InstallWarning>,
}

pub trait OsDetector {
    fn parse_os_release(&self, raw: &str) -> Result<OsRelease>;
    fn classify_release(&self, release: &OsRelease) -> Result<SupportedOs>;
}

pub trait ServiceConfigRenderer {
    fn render_web_config(
        &self,
        os: &SupportedOs,
        opts: &InstallOptions,
    ) -> Result<Vec<RenderedFile>>;
}

pub use os_release::{
    DefaultOsDetector, classify_release, parse_os_release, read_os_release, read_os_release_with,
    supported_os_matrix,
};
pub use profiles::{
    acme_dir_action, acme_traverse_acl_argv, acme_traverse_probe_argv, apache_mpm_actions,
    apache_mpm_files, apt_profile, apt_profile_for_os, detect_os, dnf_profile, dnf_profile_for_os,
    install_bundle, install_configuration, install_files, install_plan, install_warnings,
    itk_available, php_install_plan, profile_for_raw, profile_for_release,
    profile_for_supported_os, release_features, resolve_install_options, stock_awstats_files,
};
pub use types::{
    AccountEdgePolicyExt, AccountRef, AccountRenderExt, AcmeChallengeType, ApacheWorkers,
    Certificate, CertificateSource, ConfigTest, DefaultSitePolicy, DefaultSiteResponse, Domain,
    EdgeExtras, FirewallAction, FirewallProtocol, FirewallRule, FirewallRuleKind, FpmSettings,
    GzipSettings, HostAction, HostHeaderMode, HostTuning, InstallWarning, InstallWarningCode,
    ModsecurityRuleEngine, ModsecuritySettings, NginxHttp2Style, NginxWorkers, OsBinaries, OsPaths,
    PackageManager, PackageRole, PassivePorts, PhpFunctionException, PhpSettings, ProxyHeader,
    ProxyOptions, RatePer, RecordInput, ReleaseFeature, ReleaseSourceBuild, ResolvedInstallOptions,
    ServerFtpSettings, ServerSettings, ServerSshSettings, ServerWebSettings, ServiceRole,
    ShellJailException, ShellJailPolicy, SiteDenyRule, SiteExpiryReminder, SiteOptions,
    SiteTraffic, SqlEngine, SupportedOsEntry, SystemdVerb, TlsProtocol, VendorRuleFile,
    WafGlobalPolicy, WafRateLimit, WafSitePolicy, WebIncludes, WorkerProcesses, XpanelOsProfile,
    ZoneRecord, ZoneRecordType,
};
pub use validate::CoreNameValidator;
pub use web_backend::XpanelServiceConfigRenderer;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{
        PostgresProvisionInput, create_database, create_user, quote_ident,
        render_postgres_provision_sql,
    };
    use crate::dns::{
        DefaultZoneOptions, default_zone_records, pdns_rrsets, quote_txt, render_bind_zone,
    };
    use crate::systemd::{
        CronJobInput, CronMail, account_slice_name, render_account_slice, render_cron_units,
    };
    use xpanel_core::{Account, AccountStatus, Limit, ResourceLimits, ShellAccess};

    fn sample_account() -> Account {
        Account {
            id: "acc_1".to_string(),
            username: "alice".to_string(),
            uid: 1001,
            gid: 1001,
            home: "/home/alice".to_string(),
            primary_domain: "acme.example".to_string(),
            plan_id: "plan_1".to_string(),
            owner_id: None,
            status: AccountStatus::Active,
            suspend_reason: None,
            contact_email: "admin@acme.example".to_string(),
            ipv4: "192.0.2.10".to_string(),
            ipv6: None,
            shell: ShellAccess::None,
            created_at: "2026-01-01T00:00:00Z".to_string(),
        }
    }

    fn sample_limits() -> ResourceLimits {
        ResourceLimits {
            disk_mb: Limit::Bounded(10240),
            bandwidth_mb_month: Limit::Unlimited,
            io_read_bps: Limit::Unlimited,
            io_write_bps: Limit::Unlimited,
            io_read_iops: Limit::Unlimited,
            io_write_iops: Limit::Unlimited,
            memory_mb: Limit::Bounded(1024),
            max_processes: Limit::Bounded(128),
            cpu_percent: Limit::Bounded(200),
        }
    }

    #[test]
    fn os_detection_and_profiles_cover_supported_matrix() {
        let detector = DefaultOsDetector;
        for (raw, expected_id, expected_ver) in [
            (
                "ID=ubuntu\nVERSION_ID=\"22.04\"\nVERSION_CODENAME=jammy\n",
                SupportedOsId::Ubuntu,
                "22.04",
            ),
            (
                "ID=ubuntu\nVERSION_ID=\"24.04\"\nVERSION_CODENAME=noble\n",
                SupportedOsId::Ubuntu,
                "24.04",
            ),
            (
                "ID=\"almalinux\"\nVERSION_ID=\"9.4\"\n",
                SupportedOsId::Almalinux,
                "9.4",
            ),
            (
                "ID=\"rocky\"\nVERSION_ID=\"9.4\"\n",
                SupportedOsId::Rocky,
                "9.4",
            ),
            (
                "ID=\"centos\"\nNAME=\"CentOS Stream\"\nVERSION_ID=\"9\"\n",
                SupportedOsId::Centos,
                "9",
            ),
        ] {
            let rel = detector.parse_os_release(raw).unwrap();
            let os = detector.classify_release(&rel).unwrap();
            assert_eq!(os.id, expected_id);
            assert_eq!(os.version_id, expected_ver);
            let prof = profile_for_supported_os(&os).unwrap();
            assert!(!prof.service_unit(ServiceRole::Nginx).is_empty());
        }
    }

    #[test]
    fn web_render_trait_produces_engine_configs() {
        let os = SupportedOs {
            family: OsFamily::Debian,
            id: SupportedOsId::Ubuntu,
            version_id: "24.04".to_string(),
            major: 24,
            codename: "noble".to_string(),
        };
        let opts = InstallOptions {
            engine: Engine::Apache,
            php_versions: vec!["8.3".to_string()],
            with_mail: true,
            with_dns: true,
            with_ftp: true,
            apache_mpm: Some(ApacheMpm::Itk),
            with_mod_security: Some(true),
        };
        let files = XpanelServiceConfigRenderer
            .render_web_config(&os, &opts)
            .unwrap();
        assert!(!files.is_empty());
        assert!(!files.iter().any(|f| f.path.ends_with("userdir.conf")));

        // On EL the stock rules for /home/*/public_html give way to each site's own.
        let el = SupportedOs {
            family: OsFamily::Rhel,
            id: SupportedOsId::Rocky,
            version_id: "9.5".to_string(),
            major: 9,
            codename: String::new(),
        };
        let files = XpanelServiceConfigRenderer
            .render_web_config(&el, &opts)
            .unwrap();
        let userdir = files
            .iter()
            .find(|f| f.path == "/etc/httpd/conf.d/userdir.conf")
            .unwrap();
        assert!(
            !userdir.content.contains("<Directory"),
            "{}",
            userdir.content
        );
    }

    #[test]
    fn dns_db_and_systemd_renderers_produce_valid_configs() {
        assert_eq!(quote_txt("v=spf1 ~all").unwrap(), "\"v=spf1 ~all\"");
        let zone = default_zone_records(&DefaultZoneOptions {
            zone: "acme.example".to_string(),
            ipv4: "192.0.2.10".to_string(),
            ipv6: None,
            nameservers: vec!["ns1.acme.example".to_string()],
            hostmaster: "hostmaster@acme.example".to_string(),
            serial: Some(2026010101),
            mx_host: None,
            with_mail: true,
            spf_extra: None,
        })
        .unwrap();
        assert!(!pdns_rrsets("acme.example", &zone).unwrap().is_empty());
        assert!(
            render_bind_zone("acme.example", &zone)
                .unwrap()
                .contains("$ORIGIN acme.example.")
        );

        assert_eq!(quote_ident("alice_app").unwrap(), "`alice_app`");
        assert!(!create_database("alice_app", None, None).unwrap().is_empty());
        assert!(
            !create_user("alice_u", "localhost", "secret123", false)
                .unwrap()
                .is_empty()
        );
        assert!(
            !render_postgres_provision_sql(&PostgresProvisionInput {
                db: "alice_pg".to_string(),
                role: "alice_pgu".to_string(),
                encoding: "UTF8".to_string(),
            })
            .unwrap()
            .is_empty()
        );

        let acct = sample_account();
        let lim = sample_limits();
        assert_eq!(account_slice_name("alice").unwrap(), "xpanel-alice.slice");
        let slice_file = render_account_slice(&acct, &lim, None, None).unwrap();
        assert!(slice_file.content.contains("MemoryMax=1024M"));
        let guard = ["/guard".to_string(), "--".to_string()];
        let cron = render_cron_units(
            &acct,
            &CronJobInput {
                id: "backup".to_string(),
                schedule: "0 2 * * *".to_string(),
                command: "echo \"$HOME\" $(date +%F)".to_string(),
                enabled: true,
                description: None,
                max_runtime_sec: Some(600),
                mail: CronMail::Always,
            },
            "Slice=xpanel-20001.slice",
            &guard,
        )
        .unwrap();
        assert!(cron[0].content.contains(
            "\nExecStart=/guard -- /bin/sh -l /etc/xpanel/accounts/alice/cron/backup.command\n"
        ));
        assert!(cron[0].content.ends_with("\nSlice=xpanel-20001.slice\n"));
        assert_eq!(
            (
                cron[2].path.as_str(),
                cron[2].content.as_str(),
                cron[2].mode
            ),
            (
                "/etc/xpanel/accounts/alice/cron/backup.command",
                "echo \"$HOME\" $(date +%F)\n",
                0o640
            )
        );
        assert!(cron[0].content.contains("\nTimeoutStartSec=600s\n"));
        let unbounded = CronJobInput {
            id: "backup".to_string(),
            schedule: "0 2 * * *".to_string(),
            command: "echo ok".to_string(),
            enabled: true,
            description: None,
            max_runtime_sec: None,
            mail: CronMail::Never,
        };
        let plain = render_cron_units(&acct, &unbounded, "", &guard).unwrap();
        assert!(!plain[0].content.contains("TimeoutStartSec"));
        let notify = "xpanel-cron-notify@alice:backup.service\n";
        assert!(cron[0].content.contains(&format!(
            "\nOnFailure={notify}OnSuccess={notify}\n[Service]"
        )));
        assert!(!plain[0].content.contains("notify"));
        let too_long = CronJobInput {
            max_runtime_sec: Some(604_801),
            ..unbounded
        };
        assert!(render_cron_units(&acct, &too_long, "", &guard).is_err());
    }

    #[test]
    fn a_published_zone_file_reads_back_with_its_soa_timers() {
        use crate::dns::{parse_bind_zone, published_zone_records};
        let record = |name: &str, record_type, content: &str| ZoneRecord {
            zone: "acme.example".into(),
            name: name.into(),
            record_type,
            ttl: 300,
            content: content.into(),
            priority: None,
        };
        let saved = vec![
            record("@", ZoneRecordType::Ns, "ns1.host.example."),
            record("www", ZoneRecordType::A, "192.0.2.10"),
        ];
        let records = published_zone_records("acme.example", 7, Some("ns1.host.example"), saved);
        let text = render_bind_zone("acme.example", &records).unwrap();
        let parsed = parse_bind_zone(&text, "acme.example").unwrap();
        assert_eq!(
            render_bind_zone("acme.example", &parsed.records).unwrap(),
            text
        );
        assert!(parsed.skipped.is_empty());
        // Record TTLs stay bounded even though SOA timers may be longer.
        assert_eq!(crate::dns::parse_bind_ttl("1209600"), None);
        assert_eq!(crate::dns::parse_bind_ttl("1w"), Some(604_800));
    }

    #[test]
    fn rejects_sieve_header_injection() {
        use crate::mail_sieve::{
            FilterAction, FilterMatch, FilterTest, MailFilter, MatchOp, render_sieve_script,
        };

        let render = |header: &str| {
            render_sieve_script(
                &[MailFilter {
                    name: "r1".to_string(),
                    match_kind: FilterMatch::All,
                    tests: vec![FilterTest::Header {
                        header: header.to_string(),
                        op: MatchOp::Contains,
                        value: "YES".to_string(),
                        not: false,
                    }],
                    actions: vec![FilterAction::Discard],
                    enabled: true,
                }],
                None,
                false,
            )
        };

        assert!(render("X-Spam-Status").is_ok());
        for bad in [
            "X-Test\" \"x\" {\n  discard;\n} #",
            "X-Bad\\Header",
            "X-Bad{Brace}",
            "X-Bad;Semi",
            "X Bad Space",
            "X-Bad:Colon",
            "",
        ] {
            assert!(
                render(bad).is_err(),
                "expected injection payload {bad:?} to be rejected"
            );
        }
        let too_long = "X-".to_string() + &"a".repeat(77);
        assert!(render(&too_long).is_err());
    }

    #[test]
    fn rejects_container_guard_iface_injection() {
        use crate::systemd::render_container_guard;

        assert!(render_container_guard("br0").is_ok());
        assert!(render_container_guard("lxc-br.0_1").is_ok());
        for bad in [
            "br0\" accept;\n#",
            "br0;drop",
            "br0{evil}",
            "br0 eth0",
            "br0\neth0",
            "iface_exceeding15",
            ".",
            "..",
            "",
        ] {
            assert!(
                render_container_guard(bad).is_err(),
                "expected injection payload {bad:?} to be rejected"
            );
        }
    }

    #[test]
    fn acme_challenge_type_serde_uses_hyphenated_names() {
        assert_eq!(
            serde_json::to_string(&AcmeChallengeType::Http01).unwrap(),
            "\"http-01\""
        );
        assert_eq!(
            serde_json::to_string(&AcmeChallengeType::Dns01).unwrap(),
            "\"dns-01\""
        );
        assert_eq!(
            serde_json::from_str::<AcmeChallengeType>("\"http-01\"").unwrap(),
            AcmeChallengeType::Http01
        );
        assert_eq!(
            serde_json::from_str::<AcmeChallengeType>("\"dns-01\"").unwrap(),
            AcmeChallengeType::Dns01
        );
        assert!(serde_json::from_str::<AcmeChallengeType>("\"http01\"").is_err());
        assert!(serde_json::from_str::<AcmeChallengeType>("\"dns01\"").is_err());
    }
}
