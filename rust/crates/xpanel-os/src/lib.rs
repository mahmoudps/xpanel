//! Supported Linux OS detection (`ubuntu-22.04`, `ubuntu-24.04`, `almalinux-8/9/10`,
//! `rocky-8/9/10`, `centos-stream-9/10`) and host service configuration renderers.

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
pub mod mail_sieve_read;
pub mod mail_spam;
pub mod nfs;
pub mod os_release;
pub mod pages;
pub mod panel_names;
pub mod panel_release;
pub mod pg_scram;
pub mod profiles;
pub mod proxy_projects;
pub mod server_roles;
pub mod service_password;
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
    Debian,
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

pub use os_release::{
    DefaultOsDetector, classify_release, parse_os_release, read_os_release, read_os_release_with,
    supported_os_matrix,
};
pub use profiles::{
    PHP_REPOSITORY_BUILD, access_probe_argv, acme_dir_action, acme_traverse_acl_argv,
    acme_traverse_probe_argv, apache_mpm_actions, apache_mpm_files, apache_userdir_file,
    apt_profile, apt_profile_for_os, assert_modsecurity_packaged, detect_os, dnf_profile,
    dnf_profile_for_os, install_bundle, install_configuration, install_files, install_plan,
    install_warnings, itk_available, php_install_plan, profile_for_raw, profile_for_release,
    profile_for_supported_os, release_features, resolve_install_options, stock_awstats_files,
};
pub use types::{
    AccountEdgePolicyExt, AccountRef, AccountRenderExt, AcmeChallengeType, ApacheWorkers,
    Certificate, CertificateSource, ConfigTest, DefaultSitePolicy, DefaultSiteResponse, Domain,
    DovecotSyntax, EdgeExtras, FirewallAction, FirewallProtocol, FirewallRule, FirewallRuleKind,
    FpmSettings, GzipSettings, HostAction, HostHeaderMode, HostTuning, InstallWarning,
    InstallWarningCode, ModsecurityRuleEngine, ModsecuritySettings, NginxHttp2Style, NginxWorkers,
    OsBinaries, OsPaths, PackageManager, PackageRole, PassivePorts, PhpFunctionException,
    PhpSettings, ProxyHeader, ProxyOptions, RatePer, RecordInput, ReleaseFeature,
    ReleaseSourceBuild, ResolvedInstallOptions, ServerFtpSettings, ServerSettings,
    ServerSshSettings, ServerWebSettings, ServiceRole, ShellJailException, ShellJailPolicy,
    SiteDenyRule, SiteExpiryReminder, SiteOptions, SiteTraffic, SqlEngine, SupportedOsEntry,
    SystemdVerb, TlsProtocol, VendorRuleFile, WafGlobalPolicy, WafRateLimit, WafSitePolicy,
    WebIncludes, WorkerProcesses, XpanelOsProfile, ZoneRecord, ZoneRecordType,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{create_database, create_user, quote_ident};
    use crate::dns::{DefaultZoneOptions, default_zone_records, quote_txt, render_bind_zone};
    use crate::systemd::{
        CronJobInput, CronMail, account_slice_name, render_account_slice, render_cron_units,
    };
    use crate::validate::SUPPORTED_PHP_VERSIONS;
    use xpanel_core::{Account, AccountStatus, ErrorCode, Limit, ResourceLimits, ShellAccess};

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
                "ID=ubuntu\nVERSION_ID=\"26.04\"\nVERSION_CODENAME=resolute\n",
                SupportedOsId::Ubuntu,
                "26.04",
            ),
            (
                "ID=debian\nVERSION_ID=\"12\"\nVERSION_CODENAME=bookworm\n",
                SupportedOsId::Debian,
                "12",
            ),
            (
                "ID=debian\nVERSION_ID=\"13\"\nVERSION_CODENAME=trixie\n",
                SupportedOsId::Debian,
                "13",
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

    fn release_profile(raw: &str) -> XpanelOsProfile {
        profile_for_raw(raw).unwrap()
    }

    #[test]
    fn unsupported_debian_and_ubuntu_releases_are_refused() {
        for raw in [
            "ID=debian\nVERSION_ID=\"11\"\nVERSION_CODENAME=bullseye\n",
            "ID=debian\nVERSION_CODENAME=forky\n",
            "ID=debian\nVERSION_ID=\"13\"\nVERSION_CODENAME=bookworm\n",
            "ID=ubuntu\nVERSION_ID=\"25.10\"\nVERSION_CODENAME=questing\n",
        ] {
            let err = profile_for_raw(raw).unwrap_err();
            assert_eq!(err.code, ErrorCode::UnsupportedOs, "{raw}");
        }
        let matrix = supported_os_matrix();
        let versions = |id| {
            matrix
                .iter()
                .find(|e| e.id == id)
                .map(|e| e.versions.clone())
                .unwrap()
        };
        assert_eq!(versions(SupportedOsId::Ubuntu), ["22.04", "24.04", "26.04"]);
        assert_eq!(versions(SupportedOsId::Debian), ["12", "13"]);
    }

    #[test]
    fn each_debian_family_release_follows_its_own_archive() {
        let jammy = release_profile("ID=ubuntu\nVERSION_ID=\"22.04\"\n");
        let noble = release_profile("ID=ubuntu\nVERSION_ID=\"24.04\"\n");
        let resolute = release_profile("ID=ubuntu\nVERSION_ID=\"26.04\"\n");
        let bookworm = release_profile("ID=debian\nVERSION_ID=\"12\"\n");
        let trixie = release_profile("ID=debian\nVERSION_ID=\"13\"\n");
        let pg = |p: &XpanelOsProfile| p.paths.postgresql_data_dir.clone();
        assert_eq!(pg(&jammy), "/var/lib/postgresql/14/main");
        assert_eq!(pg(&noble), "/var/lib/postgresql/16/main");
        assert_eq!(pg(&resolute), "/var/lib/postgresql/18/main");
        assert_eq!(pg(&bookworm), "/var/lib/postgresql/15/main");
        assert_eq!(pg(&trixie), "/var/lib/postgresql/17/main");

        // Socket-activated SSH is Ubuntu's default from 22.10; Debian keeps ssh.service.
        let socket = |p: &XpanelOsProfile| p.ssh_socket_unit.clone();
        assert_eq!(socket(&jammy), None);
        assert_eq!(socket(&noble).as_deref(), Some("ssh.socket"));
        assert_eq!(socket(&resolute).as_deref(), Some("ssh.socket"));
        assert_eq!(socket(&bookworm), None);
        assert_eq!(socket(&trixie), None);

        // Debian has no add-apt-repository; the Sury source comes from the installer.
        for p in [&bookworm, &trixie] {
            assert_eq!(p.bin.add_apt_repository, None);
            assert!(
                !p.bootstrap_packages
                    .iter()
                    .any(|n| n == "software-properties-common")
            );
        }
        let plan = |p: &XpanelOsProfile| -> Vec<String> {
            php_install_plan(p, &[p.php_versions()[0].to_string()])
                .unwrap()
                .into_iter()
                .filter_map(|a| match a {
                    HostAction::Exec { argv, .. } => Some(argv.join(" ")),
                    _ => None,
                })
                .collect()
        };
        assert!(
            plan(&noble)
                .iter()
                .any(|c| c.ends_with("-n ppa:ondrej/php"))
        );
        assert!(plan(&resolute).iter().any(|c| c.ends_with("-n universe")));
        assert!(!plan(&resolute).iter().any(|c| c.contains("ppa:")));
        assert!(
            !plan(&bookworm)
                .iter()
                .any(|c| c.contains("add-apt-repository"))
        );

        // The PPA and Sury build every version. A server installed without Sury's repository gets
        // it as the missing part of the next release.
        for (p, sury) in [
            (&jammy, false),
            (&noble, false),
            (&resolute, true),
            (&bookworm, true),
            (&trixie, true),
        ] {
            assert_eq!(p.php_versions(), &SUPPORTED_PHP_VERSIONS[1..]);
            let sources: Vec<String> = release_features(p)
                .unwrap()
                .into_iter()
                .flat_map(|f| f.builds)
                .map(|b| format!("{} {}", b.id, b.path))
                .collect();
            let wanted = "php-repository /etc/apt/sources.list.d/php.sources".to_string();
            assert_eq!(sources, if sury { vec![wanted] } else { vec![] });
        }

        // dig comes from bind9-dnsutils; the dnsutils name left Ubuntu 26.04 and Debian 13.
        for p in [&jammy, &noble, &resolute, &bookworm, &trixie] {
            let dns = p.role_packages(PackageRole::Powerdns);
            assert!(dns.iter().any(|n| n == "bind9-dnsutils"));
            assert!(!dns.iter().any(|n| n == "dnsutils"));
        }
        let webalizer = |p: &XpanelOsProfile| {
            p.role_packages(PackageRole::WebStats)
                .iter()
                .any(|n| n == "webalizer")
        };
        assert!(webalizer(&jammy) && webalizer(&noble) && webalizer(&bookworm));
        assert!(!webalizer(&resolute) && !webalizer(&trixie));
    }

    #[test]
    fn apache_on_every_apt_system_reads_xpanel_s_sites_whatever_main_file_was_there() {
        let opts = InstallOptions {
            engine: Engine::Apache,
            php_versions: vec!["8.3".to_string()],
            with_mail: false,
            with_dns: false,
            with_ftp: false,
            apache_mpm: None,
            with_mod_security: None,
        };
        for raw in [
            "ID=ubuntu\nVERSION_ID=\"22.04\"\n",
            "ID=ubuntu\nVERSION_ID=\"26.04\"\n",
            "ID=debian\nVERSION_ID=\"13\"\n",
        ] {
            let p = release_profile(raw);
            let files = install_files(&p, &opts, None).unwrap();
            let main = files
                .iter()
                .find(|f| f.path == "/etc/apache2/apache2.conf")
                .unwrap_or_else(|| panic!("{raw}"));
            for line in [
                "IncludeOptional /etc/apache2/mods-enabled/*.load\n",
                "Include /etc/apache2/ports.conf\n",
                "IncludeOptional /etc/apache2/conf-enabled/*.conf\n",
                "IncludeOptional /etc/apache2/sites-enabled/*.conf\n",
                "User ${APACHE_RUN_USER}\n",
            ] {
                assert!(main.content.contains(line), "{raw}: {line}");
            }
            assert!(!main.content.contains("conf.d"), "{raw}");
            assert!(!main.content.contains("\nListen"), "{raw}");
        }
    }

    #[test]
    fn mail_installs_on_every_apt_system_in_the_dovecot_syntax_it_ships() {
        let opts = InstallOptions {
            engine: Engine::Apache,
            php_versions: vec!["8.5".to_string()],
            with_mail: true,
            with_dns: true,
            with_ftp: true,
            apache_mpm: None,
            with_mod_security: None,
        };
        for (raw, syntax) in [
            ("ID=ubuntu\nVERSION_ID=\"24.04\"\n", DovecotSyntax::Unnamed),
            ("ID=ubuntu\nVERSION_ID=\"26.04\"\n", DovecotSyntax::Named),
            ("ID=debian\nVERSION_ID=\"12\"\n", DovecotSyntax::Unnamed),
            ("ID=debian\nVERSION_ID=\"13\"\n", DovecotSyntax::Named),
        ] {
            let p = release_profile(raw);
            assert_eq!(p.dovecot_syntax(), syntax, "{raw}");
            assert!(
                p.role_packages(PackageRole::Dovecot)
                    .contains(&"dovecot-fts-xapian".to_string()),
                "{raw}"
            );
            assert_eq!(p.role_packages(PackageRole::Postfix), ["postfix"], "{raw}");
            let features = release_features(&p).unwrap();
            assert!(features.iter().any(|f| f.id == "mail"), "{raw}");
            assert!(install_plan(&p, &opts, None).is_ok(), "{raw}");
        }
    }

    fn profile_of(
        family: OsFamily,
        id: SupportedOsId,
        version: &str,
        major: u16,
    ) -> XpanelOsProfile {
        profile_for_supported_os(&SupportedOs {
            family,
            id,
            version_id: version.to_string(),
            major,
            codename: if family == OsFamily::Debian {
                "noble".to_string()
            } else {
                String::new()
            },
        })
        .unwrap()
    }

    #[test]
    fn jammy_refuses_modsecurity_its_archive_does_not_build() {
        let jammy = profile_for_supported_os(&SupportedOs {
            family: OsFamily::Debian,
            id: SupportedOsId::Ubuntu,
            version_id: "22.04".to_string(),
            major: 22,
            codename: "jammy".to_string(),
        })
        .unwrap();
        let noble = profile_of(OsFamily::Debian, SupportedOsId::Ubuntu, "24.04", 24);
        let opts = |with: bool| InstallOptions {
            engine: Engine::Apache,
            php_versions: vec!["8.3".to_string()],
            with_mail: false,
            with_dns: false,
            with_ftp: false,
            apache_mpm: Some(ApacheMpm::Itk),
            with_mod_security: Some(with),
        };
        let refusal = install_plan(&jammy, &opts(true), None).unwrap_err();
        assert_eq!(refusal.code, xpanel_core::ErrorCode::EngineUnavailable);
        assert_eq!(
            refusal.message,
            "ModSecurity for nginx is not packaged for Ubuntu 22.04"
        );
        assert!(install_plan(&jammy, &opts(false), None).is_ok());
        assert!(install_plan(&noble, &opts(true), None).is_ok());
        assert!(assert_modsecurity_packaged(&noble).is_ok());

        // The release names no ModSecurity feature where nothing can install it.
        let has = |p: &XpanelOsProfile| {
            release_features(p)
                .unwrap()
                .iter()
                .any(|f| f.id == "modsecurity")
        };
        assert!(!has(&jammy));
        assert!(has(&noble));
    }

    #[test]
    fn an_access_probe_asks_the_shell_test_with_the_path_as_an_argument() {
        let argv = access_probe_argv("nginx", &["-x", "-r"], "/var/lib/xpanel/acme").unwrap();
        assert_eq!(
            argv[..5],
            ["/usr/sbin/runuser", "-u", "nginx", "--", "/bin/sh"]
        );
        // Past runuser: the shell's own test, which asks the kernel and so reads ACLs.
        let shell = |path: &str| {
            let mut probe = access_probe_argv("nginx", &["-x", "-r"], path).unwrap();
            let rest = probe.split_off(5);
            std::process::Command::new("/bin/sh")
                .args(&rest[..])
                .status()
                .unwrap()
                .success()
        };
        let dir = std::env::temp_dir();
        assert!(shell(dir.to_str().unwrap()));
        let marker = dir.join("xpanel-access-probe-marker");
        let _ = std::fs::remove_file(&marker);
        assert!(!shell(&format!("$(touch {})", marker.display())));
        assert!(
            !marker.exists(),
            "the path is an argument, never shell text"
        );
        assert!(access_probe_argv("nginx", &["-f"], "/etc").is_err());
        assert!(access_probe_argv("nginx", &[], "/etc").is_err());
        assert!(access_probe_argv("ngi nx", &["-r"], "/etc").is_err());
    }

    #[test]
    fn the_installer_grants_the_acme_acl_to_the_nginx_user_of_every_profile() {
        let installer = include_str!("../../../../scripts/install.sh");
        for raw in [
            "ID=ubuntu\nVERSION_ID=\"24.04\"\n",
            "ID=ubuntu\nVERSION_ID=\"26.04\"\n",
            "ID=debian\nVERSION_ID=\"13\"\n",
            "ID=rocky\nVERSION_ID=\"9.5\"\n",
        ] {
            let user = release_profile(raw).paths.nginx_user;
            let grant = format!("setfacl -m u:{user}:x /var/lib/xpanel\n");
            assert!(installer.contains(&grant), "{raw}");
        }
    }

    #[test]
    fn each_system_lists_the_php_versions_its_package_source_builds() {
        let ubuntu = profile_of(OsFamily::Debian, SupportedOsId::Ubuntu, "24.04", 24);
        let rocky = profile_of(OsFamily::Rhel, SupportedOsId::Rocky, "9.5", 9);
        assert_eq!(ubuntu.php_versions().first(), Some(&"5.6"));
        assert_eq!(ubuntu.php_versions().last(), Some(&"8.6"));
        assert_eq!(ubuntu.php_versions().len(), 13);
        assert_eq!(rocky.php_versions().first(), Some(&"7.4"));
        assert_eq!(rocky.php_versions().last(), Some(&"8.6"));
        assert_eq!(rocky.php_versions().len(), 8);

        // Every listed version has a package set, an FPM unit and a pool folder.
        for p in [&ubuntu, &rocky] {
            for v in p.php_versions() {
                assert!(!p.php_packages(v).unwrap().is_empty(), "{v}");
                assert!(p.php_fpm_service(v).is_ok(), "{v}");
                assert!(p.php_fpm_pool_dir(v).is_ok(), "{v}");
            }
        }

        // A version the system does not build is refused in words an operator reads.
        let refusal = rocky.php_packages("5.6").unwrap_err();
        assert_eq!(
            refusal.message,
            "PHP 5.6 is not built for this system: its package source builds PHP 7.4 to 8.6"
        );
        assert!(php_install_plan(&rocky, &["7.3".to_string()]).is_err());
        assert!(php_install_plan(&ubuntu, &["5.6".to_string()]).is_ok());
        assert!(ubuntu.php_packages("9.0").is_err());

        // The release names a feature for each version this system builds, no other.
        let features = |p: &XpanelOsProfile| -> Vec<String> {
            release_features(p)
                .unwrap()
                .into_iter()
                .filter_map(|f| f.id.strip_prefix("php-").map(str::to_owned))
                .collect()
        };
        assert_eq!(features(&rocky), rocky.php_versions());
        assert_eq!(features(&ubuntu), ubuntu.php_versions());
    }

    #[test]
    fn the_php_built_from_source_is_offered_beside_the_packaged_ones_and_never_by_an_installer() {
        let script = include_str!("../../../../scripts/php-source/build.sh");
        assert!(script.contains(&format!(
            "PHP_SOURCE_VERSION=\"{}\"\n",
            validate::PHP_FROM_SOURCE_BUILD
        )));
        for p in [
            profile_of(OsFamily::Debian, SupportedOsId::Ubuntu, "24.04", 24),
            profile_of(OsFamily::Rhel, SupportedOsId::Rocky, "9.5", 9),
        ] {
            let version = validate::PHP_FROM_SOURCE;
            let all = p.installable_php_versions();
            assert_eq!(all.last(), Some(&version));
            assert_eq!(&all[..all.len() - 1], p.php_versions());
            assert!(!p.php_versions().contains(&version));
            assert!(p.php_packages(version).is_err());
            assert!(php_install_plan(&p, &[version.to_string()]).is_err());
            // The build puts its files where the packaged versions have theirs.
            for path in [p.php_binary(version), p.php_fpm_binary(version)] {
                assert!(script.contains(&format!("=\"{}\"\n", path.unwrap())));
            }
            assert!(script.contains(&format!("=\"{}\"\n", p.php_source_package())));
            let ini = p.php_ini_file(version).unwrap();
            let folder = ini.strip_suffix("/php.ini").unwrap();
            assert!(script.contains(&format!("PHP_CONFIG=\"{folder}\"\n")));
        }
        let needs = |version: &str, major| {
            profile_of(OsFamily::Rhel, SupportedOsId::Rocky, version, major)
                .php_source_build_packages()
        };
        assert!(needs("9.5", 9).contains(&"libmcrypt-devel".to_string()));
        let ten = needs("10.1", 10);
        assert!(ten.contains(&"zlib-ng-compat-devel".to_string()));
        assert!(!ten.contains(&"libmcrypt-devel".to_string()));
    }

    #[test]
    fn enterprise_linux_8_is_almalinux_and_rocky_with_its_own_packages() {
        let el8 = release_profile("ID=almalinux\nVERSION_ID=\"8.10\"\nPLATFORM_ID=platform:el8\n");
        assert_eq!(el8.major, 8);
        let refused =
            parse_os_release("ID=centos\nVERSION_ID=\"8\"\n").and_then(|r| classify_release(&r));
        assert_eq!(refused.unwrap_err().code, ErrorCode::UnsupportedOs);

        assert_eq!(el8.role_packages(PackageRole::Caldav), ["radicale3"]);
        assert!(assert_modsecurity_packaged(&el8).is_err());
        assert!(!el8.systemd_is_current());
        let el9 = release_profile("ID=rocky\nVERSION_ID=\"9.5\"\n");
        assert!(el9.systemd_is_current() && assert_modsecurity_packaged(&el9).is_ok());

        // Remi builds every version for 8, some modules under the name of their PECL build.
        assert_eq!(el8.php_versions().len(), 13);
        let has = |v: &str, name: &str| el8.php_packages(v).unwrap().iter().any(|n| n == name);
        assert!(has("5.6", "php56-php-pecl-jsonc") && has("5.6", "php56-php-pecl-libsodium"));
        assert!(has("7.1", "php71-php-json") && has("7.1", "php71-php-pecl-libsodium"));
        assert!(has("7.2", "php72-php-sodium") && has("8.3", "php83-php-sodium"));

        // The installer enables the module streams the plan does.
        let installer = include_str!("../../../../scripts/install.sh");
        let line = format!(
            "MODULE_STREAMS=({})\n",
            profiles::EL8_MODULE_STREAMS.join(" ")
        );
        assert!(installer.contains(&line));
    }

    #[test]
    fn php_package_sets_follow_what_each_version_builds_in() {
        let ubuntu = profile_of(OsFamily::Debian, SupportedOsId::Ubuntu, "24.04", 24);
        let rocky = profile_of(OsFamily::Rhel, SupportedOsId::Rocky, "9.5", 9);
        let has = |p: &XpanelOsProfile, v: &str, name: &str| {
            p.php_packages(v).unwrap().iter().any(|n| n == name)
        };
        // json is its own package below 8.0, opcache below 8.5.
        for v in ["5.6", "7.0", "7.4"] {
            assert!(has(&ubuntu, v, &format!("php{v}-json")), "{v}");
            assert!(has(&ubuntu, v, &format!("php{v}-opcache")), "{v}");
            assert!(has(&ubuntu, v, &format!("php{v}-fpm")), "{v}");
        }
        for v in ["8.0", "8.4"] {
            assert!(!has(&ubuntu, v, &format!("php{v}-json")), "{v}");
            assert!(has(&ubuntu, v, &format!("php{v}-opcache")), "{v}");
        }
        for v in ["8.5", "8.6"] {
            assert!(!has(&ubuntu, v, &format!("php{v}-json")), "{v}");
            assert!(!has(&ubuntu, v, &format!("php{v}-opcache")), "{v}");
            assert!(has(&ubuntu, v, &format!("php{v}-zip")), "{v}");
        }
        assert!(has(&rocky, "7.4", "php74-php-json"));
        assert!(has(&rocky, "7.4", "php74-php-opcache"));
        assert!(has(&rocky, "7.4", "php74-php-pecl-zip"));
        assert!(!has(&rocky, "8.4", "php84-php-json"));
        assert!(has(&rocky, "8.4", "php84-php-opcache"));
        assert!(!has(&rocky, "8.5", "php85-php-opcache"));
        assert!(has(&rocky, "8.5", "php85-php-pecl-zip"));
        assert!(!has(&rocky, "8.6", "php86-php-opcache"));
        assert!(!has(&rocky, "8.6", "php86-php-pecl-zip"));
        assert!(has(&rocky, "8.6", "php86-php-zip"));
        assert_eq!(
            rocky.php_fpm_binary("8.6").unwrap(),
            "/opt/remi/php86/root/usr/sbin/php-fpm"
        );
        assert_eq!(
            ubuntu.php_fpm_binary("5.6").unwrap(),
            "/usr/sbin/php-fpm5.6"
        );

        // OpenLiteSpeed's PHP keeps its own range.
        assert!(ubuntu.lsphp_packages("8.3").is_ok());
        assert_eq!(
            ubuntu.lsphp_packages("5.6").unwrap_err().message,
            "OpenLiteSpeed's PHP is offered for PHP 7.4 to 8.4, not 5.6"
        );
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
        let files = install_files(&profile_for_supported_os(&os).unwrap(), &opts, None).unwrap();
        assert!(!files.is_empty());
        assert!(!files.iter().any(|f| f.path.ends_with("userdir.conf")));
        assert!(
            apache_userdir_file(&profile_for_supported_os(&os).unwrap())
                .unwrap()
                .is_none()
        );

        // On EL the stock rules for /home/*/public_html give way to each site's own. The agent
        // writes the stub with the Apache base, so it is not an install-only file.
        let el = SupportedOs {
            family: OsFamily::Rhel,
            id: SupportedOsId::Rocky,
            version_id: "9.5".to_string(),
            major: 9,
            codename: String::new(),
        };
        let files = install_files(&profile_for_supported_os(&el).unwrap(), &opts, None).unwrap();
        assert!(!files.iter().any(|f| f.path.ends_with("userdir.conf")));
        // The header would win over the character set a page names itself.
        let main = files
            .iter()
            .find(|f| f.path == "/etc/httpd/conf/httpd.conf")
            .unwrap();
        assert!(!main.content.contains("AddDefaultCharset"));
        let userdir = apache_userdir_file(&profile_for_supported_os(&el).unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(userdir.path, "/etc/httpd/conf.d/userdir.conf");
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
            true,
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
        // A closed account waits for its running job no longer than a change waits for the step.
        assert!(cron[0].content.contains("\nTimeoutStopSec=10s\n"));
        let unbounded = CronJobInput {
            id: "backup".to_string(),
            schedule: "0 2 * * *".to_string(),
            command: "echo ok".to_string(),
            enabled: true,
            description: None,
            max_runtime_sec: None,
            mail: CronMail::Never,
        };
        let plain = render_cron_units(&acct, &unbounded, "", &guard, true).unwrap();
        assert!(!plain[0].content.contains("TimeoutStartSec"));
        let notify = "xpanel-cron-notify@alice:backup.service\n";
        assert!(cron[0].content.contains(&format!(
            "\nOnFailure={notify}OnSuccess={notify}\n[Service]"
        )));
        assert!(!plain[0].content.contains("notify"));
        let always = CronJobInput {
            mail: CronMail::Always,
            ..unbounded.clone()
        };
        let old = render_cron_units(&acct, &always, "", &guard, false).unwrap();
        assert!(!old[0].content.contains("OnSuccess"));
        assert!(old[0].content.contains(
            "\nExecStopPost=+/bin/sh -c '[ \"$$SERVICE_RESULT\" != success ] || exec /usr/bin/systemctl --no-block start xpanel-cron-notify@alice:backup.service'\n"
        ));
        let too_long = CronJobInput {
            max_runtime_sec: Some(604_801),
            ..unbounded
        };
        assert!(render_cron_units(&acct, &too_long, "", &guard, true).is_err());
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
