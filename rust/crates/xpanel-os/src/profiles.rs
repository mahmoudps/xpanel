//! Distribution profiles (`ubuntu-22.04/24.04/26.04`, `debian-12/13`, `almalinux-8/9/10`,
//! `rocky-8/9/10`, `centos-stream-9/10`), package/install planner, and ACME helpers.

use std::collections::{BTreeMap, BTreeSet};
use xpanel_core::{ApacheMpm, Engine, ErrorCode, OsFamily, Result, XpanelError};

use crate::os_release::{classify_release, parse_os_release, read_os_release};
use crate::types::{
    DovecotSyntax, HostAction, InstallWarning, InstallWarningCode, OsBinaries, OsPaths,
    PackageManager, PackageRole, ReleaseFeature, ReleaseSourceBuild, ResolvedInstallOptions,
    ServiceRole, SystemdVerb, XpanelOsProfile,
};
use crate::validate::{
    LSPHP_VERSIONS, PHP_FROM_SOURCE, SUPPORTED_PHP_VERSIONS, XPANEL_FPM_SOCKET_DIR,
    assert_absolute_path, assert_package_name, assert_php_version, assert_php_version_list,
    assert_safe_argv, assert_system_user, assert_trusted_package_url, assert_unit_name,
    php_compact, php_module_built_in, remi_json_module, remi_sodium_module, remi_zip_module,
};
use crate::{InstallBundle, InstallOptions, OsRelease, RenderedFile, SupportedOs, SupportedOsId};

pub const ONDREJ_PHP_PPA: &str = "ppa:ondrej/php";
const EPEL_BASE: &str = "https://dl.fedoraproject.org/pub/epel";
const REMI_BASE: &str = "https://rpms.remirepo.net/enterprise";
/// The oldest PHP the Remi repository builds for Enterprise Linux 9 and later; for 8 it builds every known version.
const REMI_OLDEST_PHP: &str = "7.4";
/// The module streams of Enterprise Linux 8 xPanel runs on: its default ones are years older (MariaDB 10.3,
/// nginx 1.14, PostgreSQL 10, PHP 7.2). scripts/install.sh enables the same.
pub(crate) const EL8_MODULE_STREAMS: &[&str] = &[
    "nginx:1.24",
    "mariadb:10.11",
    "postgresql:16",
    "redis:6",
    "php:8.2",
];
const DPKG_LOCK_TIMEOUT_SEC: u32 = 600;
pub const DISTRO_DAEMONS_OFF: &[&str] = &["lighttpd"];

pub const ACME_PARENT: &str = "/var/lib/xpanel";
pub const ACME_DIR: &str = "/var/lib/xpanel/acme";

const APT_PHP_MODULES: &[&str] = &[
    "fpm", "cgi", "cli", "common", "mysql", "curl", "gd", "mbstring", "xml", "zip", "intl",
    "bcmath", "soap", "opcache", "readline", "sqlite3",
];

const DNF_PHP_MODULES: &[&str] = &[
    "fpm", "cli", "common", "mysqlnd", "pdo", "gd", "mbstring", "xml", "intl", "bcmath", "soap",
    "opcache", "process", "pecl-zip", "sodium", "pear",
];

/// The packages of LiteSpeed's PHP beside its first one. On Debian `common` holds the others.
const DEBIAN_LSPHP_MODULES: &[&str] = &[
    "common", "mysql", "curl", "intl", "opcache", "sqlite3", "json",
];
const RHEL_LSPHP_MODULES: &[&str] = &[
    "common", "mysqlnd", "pdo", "gd", "mbstring", "xml", "intl", "bcmath", "soap", "opcache",
    "process", "zip", "sodium", "json",
];

/// Apache's modules on Debian and Ubuntu, whose package turns few of them on: what xPanel's own
/// configuration needs, and what a site's `.htaccess` can use and other panels turn on for it. On
/// Enterprise Linux the package loads all of them.
pub const DEBIAN_APACHE_MODULES: &[&str] = &[
    "access_compat",
    "actions",
    "alias",
    "auth_basic",
    "auth_digest",
    "authn_anon",
    "authn_core",
    "authn_dbm",
    "authn_file",
    "authz_core",
    "authz_dbm",
    "authz_groupfile",
    "authz_host",
    "authz_owner",
    "authz_user",
    "autoindex",
    "brotli",
    "cgi",
    "deflate",
    "dir",
    "env",
    "expires",
    "fcgid",
    "filter",
    "headers",
    "include",
    "mime",
    "negotiation",
    "proxy",
    "proxy_fcgi",
    "remoteip",
    "rewrite",
    "setenvif",
    "ssl",
    "substitute",
    "suexec",
];
const DEBIAN_DISABLED_MODULES: &[&str] = &["status"];
const DEBIAN_DISABLED_CONFS: &[&str] = &["serve-cgi-bin"];
const DEBIAN_DISABLED_SITES: &[&str] = &["000-default"];

const BASE_ROLES: &[PackageRole] = &[
    PackageRole::Mariadb,
    PackageRole::Postgresql,
    PackageRole::Redis,
    PackageRole::Sshd,
    PackageRole::Nftables,
    PackageRole::Quota,
    PackageRole::Acme,
    PackageRole::WebStats,
    PackageRole::Webdav,
    PackageRole::Caldav,
];

/// The database services every server starts. Redis is not one: each account runs its own from
/// the same program, and the administrator starts the server-wide one where something needs it.
const DATA_SERVICES: &[ServiceRole] = &[ServiceRole::Mariadb, ServiceRole::Postgresql];

fn str_vec(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

fn postgresql_major(os: &SupportedOs) -> Result<u16> {
    match (os.id, os.version_id.as_str()) {
        (SupportedOsId::Ubuntu, "22.04") => Ok(14),
        (SupportedOsId::Ubuntu, "24.04") => Ok(16),
        (SupportedOsId::Ubuntu, "26.04") => Ok(18),
        (SupportedOsId::Debian, "12") => Ok(15),
        (SupportedOsId::Debian, "13") => Ok(17),
        _ => Err(XpanelError::new(
            ErrorCode::UnsupportedOs,
            format!(
                "no PostgreSQL release is known for {:?} {}",
                os.id, os.version_id
            ),
        )),
    }
}

/// Webalizer left Ubuntu 26.04 and Debian 13; AWStats remains their web statistics.
fn ships_webalizer(os: &SupportedOs) -> bool {
    !matches!(
        (os.id, os.version_id.as_str()),
        (SupportedOsId::Ubuntu, "26.04") | (SupportedOsId::Debian, "13")
    )
}

/// What `scripts/install.sh --add-php-repository` makes on a server that an earlier release
/// installed without Sury's repository.
pub const PHP_REPOSITORY_BUILD: &str = "php-repository";

/// Debian and Ubuntu 26.04 take PHP from Sury's own repository; the PPA builds for Ubuntu 22.04 and
/// 24.04 only (its resolute index was empty on 2026-12-27).
fn php_from_sury(p: &XpanelOsProfile) -> bool {
    p.id == SupportedOsId::Debian || (p.id == SupportedOsId::Ubuntu && p.version_id == "26.04")
}

pub fn apt_profile_for_os(os: &SupportedOs) -> Result<XpanelOsProfile> {
    if os.family != OsFamily::Debian {
        return Err(XpanelError::new(
            ErrorCode::UnsupportedOs,
            format!("{:?} {} does not use apt", os.id, os.version_id),
        ));
    }
    let pg_major = postgresql_major(os)?;
    let ubuntu = os.id == SupportedOsId::Ubuntu;
    let mut packages = BTreeMap::new();
    packages.insert(PackageRole::Nginx, str_vec(&["nginx"]));
    packages.insert(PackageRole::Apache, str_vec(&["apache2"]));
    packages.insert(
        PackageRole::Openlitespeed,
        str_vec(&["openlitespeed", "acl"]),
    );
    packages.insert(PackageRole::Mariadb, str_vec(&["mariadb-server"]));
    packages.insert(PackageRole::Postgresql, str_vec(&["postgresql"]));
    packages.insert(PackageRole::Postfix, str_vec(&["postfix"]));
    packages.insert(PackageRole::Opendkim, str_vec(&["opendkim"]));
    packages.insert(
        PackageRole::Dovecot,
        str_vec(&[
            "dovecot-core",
            "dovecot-imapd",
            "dovecot-pop3d",
            "dovecot-lmtpd",
            "dovecot-sieve",
            "dovecot-managesieved",
            "dovecot-fts-xapian",
        ]),
    );
    packages.insert(
        PackageRole::Powerdns,
        str_vec(&[
            "pdns-server",
            "pdns-backend-bind",
            "bind9-utils",
            "bind9-dnsutils",
        ]),
    );
    packages.insert(PackageRole::Redis, str_vec(&["redis-server"]));
    // Its scripts call update-inetd, which it does not ask for: a server with xinetd lacks it.
    packages.insert(PackageRole::Ftp, str_vec(&["pure-ftpd", "update-inetd"]));
    packages.insert(PackageRole::Sshd, str_vec(&["openssh-server", "sudo"]));
    packages.insert(PackageRole::Nftables, str_vec(&["nftables"]));
    packages.insert(PackageRole::ApacheItk, str_vec(&["libapache2-mpm-itk"]));
    packages.insert(
        PackageRole::ApacheSuexec,
        str_vec(&["apache2-suexec-custom"]),
    );
    packages.insert(PackageRole::ApacheFcgi, str_vec(&["libapache2-mod-fcgid"]));
    packages.insert(PackageRole::Quota, str_vec(&["quota"]));
    packages.insert(PackageRole::Acme, str_vec(&["certbot"]));
    // Jammy builds libmodsecurity3 but no nginx connector: libnginx-mod-http-modsecurity starts with noble.
    if os.version_id != "22.04" {
        packages.insert(
            PackageRole::Modsecurity,
            str_vec(&["libnginx-mod-http-modsecurity", "modsecurity-crs"]),
        );
    }
    packages.insert(
        PackageRole::WebStats,
        if ships_webalizer(os) {
            str_vec(&["awstats", "webalizer", "libgeoip2-perl"])
        } else {
            str_vec(&["awstats", "libgeoip2-perl"])
        },
    );
    packages.insert(
        PackageRole::Webdav,
        str_vec(&["lighttpd", "lighttpd-mod-webdav"]),
    );
    packages.insert(PackageRole::Caldav, str_vec(&["python3-radicale"]));

    let mut services = BTreeMap::new();
    services.insert(ServiceRole::Nginx, "nginx".to_string());
    services.insert(ServiceRole::Apache, "apache2".to_string());
    services.insert(ServiceRole::Openlitespeed, "lshttpd".to_string());
    services.insert(ServiceRole::Mariadb, "mariadb".to_string());
    services.insert(ServiceRole::Postgresql, "postgresql".to_string());
    services.insert(ServiceRole::Postfix, "postfix".to_string());
    services.insert(ServiceRole::Dovecot, "dovecot".to_string());
    services.insert(ServiceRole::Opendkim, "opendkim".to_string());
    services.insert(ServiceRole::Powerdns, "pdns".to_string());
    services.insert(ServiceRole::Redis, "redis-server".to_string());
    services.insert(ServiceRole::Ftp, "pure-ftpd".to_string());
    services.insert(ServiceRole::Sshd, "ssh".to_string());
    services.insert(ServiceRole::Nftables, "nftables".to_string());

    // add-apt-repository enables Ubuntu's universe and the PHP PPA; Debian 13 no longer ships it.
    let mut bootstrap_packages = str_vec(if ubuntu {
        &[
            "software-properties-common",
            "ca-certificates",
            "gnupg",
            "adduser",
            "acl",
            "openssl",
            "zstd",
            "logrotate",
            "python3",
        ]
    } else {
        &[
            "ca-certificates",
            "gnupg",
            "adduser",
            "acl",
            "openssl",
            "zstd",
            "logrotate",
            "python3",
        ]
    });
    // PHP programs name zones such as `US/Eastern` and `PRC`; the older systems have them in tzdata.
    if !matches!(os.version_id.as_str(), "22.04" | "12") {
        bootstrap_packages.push("tzdata-legacy".to_string());
    }

    Ok(XpanelOsProfile {
        family: OsFamily::Debian,
        id: os.id,
        version_id: os.version_id.clone(),
        major: os.major,
        codename: os.codename.clone(),
        package_manager: PackageManager::Apt,
        bootstrap_packages,
        extra_system_users: str_vec(&["nginx"]),
        packages,
        services,
        php_fpm_socket_dir: XPANEL_FPM_SOCKET_DIR.to_string(),
        // Ubuntu enables socket activation on new installs since 22.10; Debian keeps ssh.service.
        ssh_socket_unit: (ubuntu && os.version_id != "22.04").then(|| "ssh.socket".to_string()),
        paths: OsPaths {
            apache_root: "/etc/apache2".to_string(),
            apache_vhost_dir: "/etc/apache2/sites-enabled".to_string(),
            apache_modules_conf: "/etc/apache2/mods-enabled".to_string(),
            apache_user: "www-data".to_string(),
            // The program itself: `apachectl` is a link to it, and the .htaccess check runs no link.
            apache_ctl: "/usr/sbin/apache2ctl".to_string(),
            nginx_root: "/etc/nginx".to_string(),
            nginx_vhost_dir: "/etc/nginx/conf.d".to_string(),
            nginx_user: "nginx".to_string(),
            ols_root: "/usr/local/lsws".to_string(),
            suexec_docroot: "/home".to_string(),
            systemd_dir: "/etc/systemd/system".to_string(),
            nftables_conf: "/etc/nftables.conf".to_string(),
            sshd_config: "/etc/ssh/sshd_config".to_string(),
            powerdns_conf: "/etc/powerdns/pdns.conf".to_string(),
            postfix_dir: "/etc/postfix".to_string(),
            dovecot_dir: "/etc/dovecot".to_string(),
            apache_main_conf: "/etc/apache2/apache2.conf".to_string(),
            apache_ports_conf: "/etc/apache2/ports.conf".to_string(),
            apache_ssl_conf: None,
            apache_welcome_conf: None,
            apache_userdir_conf: None,
            apache_sites_available_dir: Some("/etc/apache2/sites-available".to_string()),
            apache_log_dir: "/var/log/apache2".to_string(),
            nginx_log_dir: "/var/log/nginx".to_string(),
            suexec_config_file: Some("/etc/apache2/suexec/www-data".to_string()),
            sshd_config_dir: "/etc/ssh/sshd_config.d".to_string(),
            powerdns_conf_dir: "/etc/powerdns".to_string(),
            postgresql_data_dir: format!("/var/lib/postgresql/{pg_major}/main"),
        },
        bin: OsBinaries {
            env: "/usr/bin/env".to_string(),
            systemctl: "/usr/bin/systemctl".to_string(),
            nginx: "/usr/sbin/nginx".to_string(),
            apt_get: Some("/usr/bin/apt-get".to_string()),
            add_apt_repository: ubuntu.then(|| "/usr/bin/add-apt-repository".to_string()),
            a2enmod: Some("/usr/sbin/a2enmod".to_string()),
            a2dismod: Some("/usr/sbin/a2dismod".to_string()),
            a2disconf: Some("/usr/sbin/a2disconf".to_string()),
            a2dissite: Some("/usr/sbin/a2dissite".to_string()),
            adduser: Some("/usr/sbin/adduser".to_string()),
            dnf: None,
            postgresql_setup: None,
        },
    })
}

pub fn apt_profile(release: &OsRelease) -> Result<XpanelOsProfile> {
    let os = classify_release(release)?;
    apt_profile_for_os(&os)
}

pub fn dnf_profile_for_os(os: &SupportedOs) -> Result<XpanelOsProfile> {
    if os.family != OsFamily::Rhel {
        return Err(XpanelError::new(
            ErrorCode::UnsupportedOs,
            format!("{:?} {} does not use dnf", os.id, os.version_id),
        ));
    }
    let redis_pkg = if os.major >= 10 { "valkey" } else { "redis" };
    // The installed package's own name: 10 has zlib-ng in the place of zlib.
    let zlib = if os.major >= 10 {
        "zlib-ng-compat-devel"
    } else {
        "zlib-devel"
    };
    let mut web_stats = vec!["perl-GeoIP2", "gd-devel", "libpng-devel", zlib, "make"];
    if os.major <= 9 {
        web_stats.push("awstats");
    } else {
        web_stats.extend_from_slice(&[
            "perl-interpreter",
            "perl-vars",
            "perl-Time-Local",
            "perl-Socket",
            "perl-Encode",
            "perl-PathTools",
            "perl-JSON-XS",
            "perl-Try-Tiny",
        ]);
    }

    let mut packages = BTreeMap::new();
    packages.insert(PackageRole::Nginx, str_vec(&["nginx"]));
    packages.insert(PackageRole::Apache, str_vec(&["httpd", "mod_ssl"]));
    packages.insert(
        PackageRole::Openlitespeed,
        str_vec(&["openlitespeed", "acl"]),
    );
    packages.insert(PackageRole::Mariadb, str_vec(&["mariadb-server"]));
    packages.insert(PackageRole::Postgresql, str_vec(&["postgresql-server"]));
    packages.insert(PackageRole::Postfix, str_vec(&["postfix"]));
    packages.insert(PackageRole::Opendkim, str_vec(&["opendkim"]));
    let mut dovecot = str_vec(&[
        "dovecot",
        "dovecot-pigeonhole",
        "dovecot-devel",
        "xapian-core-devel",
        "libicu-devel",
        "sqlite-devel",
        "gcc-c++",
        "make",
        "autoconf",
        "automake",
        "libtool",
    ]);
    if os.major == 8 {
        // The search index plugin is C++20, newer than the compiler of version 8.
        dovecot.push("gcc-toolset-14-gcc-c++".to_owned());
    }
    packages.insert(PackageRole::Dovecot, dovecot);
    packages.insert(PackageRole::Powerdns, str_vec(&["pdns", "bind-utils"]));
    packages.insert(PackageRole::Redis, str_vec(&[redis_pkg]));
    packages.insert(PackageRole::Ftp, str_vec(&["pure-ftpd"]));
    packages.insert(PackageRole::Sshd, str_vec(&["openssh-server", "sudo"]));
    packages.insert(PackageRole::Nftables, str_vec(&["nftables"]));
    packages.insert(
        PackageRole::ApacheItk,
        str_vec(&[
            "httpd-devel",
            "libcap-devel",
            "redhat-rpm-config",
            "gcc",
            "make",
        ]),
    );
    packages.insert(PackageRole::ApacheSuexec, str_vec(&["httpd"]));
    packages.insert(PackageRole::ApacheFcgi, str_vec(&["mod_fcgid"]));
    packages.insert(PackageRole::Quota, str_vec(&["quota"]));
    packages.insert(PackageRole::Acme, str_vec(&["certbot"]));
    // Neither Enterprise Linux 8 nor its EPEL builds the nginx connector.
    if os.major >= 9 {
        packages.insert(
            PackageRole::Modsecurity,
            // The distribution's rule set needs the Apache module; a rule vendor brings one instead.
            str_vec(&["nginx-mod-modsecurity"]),
        );
    }
    packages.insert(PackageRole::WebStats, str_vec(&web_stats));
    packages.insert(
        PackageRole::Webdav,
        str_vec(&["lighttpd", "lighttpd-mod_webdav"]),
    );
    packages.insert(
        PackageRole::Caldav,
        str_vec(&[if os.major == 8 {
            "radicale3"
        } else {
            "python3-radicale3"
        }]),
    );

    let mut services = BTreeMap::new();
    services.insert(ServiceRole::Nginx, "nginx".to_string());
    services.insert(ServiceRole::Apache, "httpd".to_string());
    services.insert(ServiceRole::Openlitespeed, "lshttpd".to_string());
    services.insert(ServiceRole::Mariadb, "mariadb".to_string());
    services.insert(ServiceRole::Postgresql, "postgresql".to_string());
    services.insert(ServiceRole::Postfix, "postfix".to_string());
    services.insert(ServiceRole::Dovecot, "dovecot".to_string());
    services.insert(ServiceRole::Opendkim, "opendkim".to_string());
    services.insert(ServiceRole::Powerdns, "pdns".to_string());
    services.insert(ServiceRole::Redis, redis_pkg.to_string());
    services.insert(ServiceRole::Ftp, "pure-ftpd".to_string());
    services.insert(ServiceRole::Sshd, "sshd".to_string());
    services.insert(ServiceRole::Nftables, "nftables".to_string());

    Ok(XpanelOsProfile {
        family: OsFamily::Rhel,
        id: os.id,
        version_id: os.version_id.clone(),
        major: os.major,
        codename: String::new(),
        package_manager: PackageManager::Dnf,
        bootstrap_packages: str_vec(&[
            "dnf-plugins-core",
            "acl",
            "policycoreutils-python-utils",
            "openssl",
            "zstd",
            "python3-dnf-plugin-post-transaction-actions",
            "logrotate",
        ]),
        extra_system_users: Vec::new(),
        packages,
        services,
        php_fpm_socket_dir: XPANEL_FPM_SOCKET_DIR.to_string(),
        ssh_socket_unit: None,
        paths: OsPaths {
            apache_root: "/etc/httpd".to_string(),
            apache_vhost_dir: "/etc/httpd/conf.d".to_string(),
            apache_modules_conf: "/etc/httpd/conf.modules.d".to_string(),
            apache_user: "apache".to_string(),
            apache_ctl: "/usr/sbin/apachectl".to_string(),
            nginx_root: "/etc/nginx".to_string(),
            nginx_vhost_dir: "/etc/nginx/conf.d".to_string(),
            nginx_user: "nginx".to_string(),
            ols_root: "/usr/local/lsws".to_string(),
            suexec_docroot: "/var/www".to_string(),
            systemd_dir: "/etc/systemd/system".to_string(),
            nftables_conf: "/etc/sysconfig/nftables.conf".to_string(),
            sshd_config: "/etc/ssh/sshd_config".to_string(),
            powerdns_conf: "/etc/pdns/pdns.conf".to_string(),
            postfix_dir: "/etc/postfix".to_string(),
            dovecot_dir: "/etc/dovecot".to_string(),
            apache_main_conf: "/etc/httpd/conf/httpd.conf".to_string(),
            apache_ports_conf: "/etc/httpd/conf/httpd.conf".to_string(),
            apache_ssl_conf: Some("/etc/httpd/conf.d/ssl.conf".to_string()),
            apache_welcome_conf: Some("/etc/httpd/conf.d/welcome.conf".to_string()),
            apache_userdir_conf: Some("/etc/httpd/conf.d/userdir.conf".to_string()),
            apache_sites_available_dir: None,
            apache_log_dir: "/var/log/httpd".to_string(),
            nginx_log_dir: "/var/log/nginx".to_string(),
            suexec_config_file: None,
            sshd_config_dir: "/etc/ssh/sshd_config.d".to_string(),
            powerdns_conf_dir: "/etc/pdns".to_string(),
            postgresql_data_dir: "/var/lib/pgsql/data".to_string(),
        },
        bin: OsBinaries {
            env: "/usr/bin/env".to_string(),
            systemctl: "/usr/bin/systemctl".to_string(),
            nginx: "/usr/sbin/nginx".to_string(),
            apt_get: None,
            add_apt_repository: None,
            a2enmod: None,
            a2dismod: None,
            a2disconf: None,
            a2dissite: None,
            adduser: None,
            dnf: Some("/usr/bin/dnf".to_string()),
            postgresql_setup: Some("/usr/bin/postgresql-setup".to_string()),
        },
    })
}

pub fn dnf_profile(release: &OsRelease) -> Result<XpanelOsProfile> {
    let os = classify_release(release)?;
    dnf_profile_for_os(&os)
}

pub fn profile_for_supported_os(os: &SupportedOs) -> Result<XpanelOsProfile> {
    match os.family {
        OsFamily::Debian => apt_profile_for_os(os),
        OsFamily::Rhel => dnf_profile_for_os(os),
    }
}

pub fn profile_for_release(release: &OsRelease) -> Result<XpanelOsProfile> {
    let os = classify_release(release)?;
    profile_for_supported_os(&os)
}

pub fn profile_for_raw(raw_os_release: &str) -> Result<XpanelOsProfile> {
    let release = parse_os_release(raw_os_release)?;
    profile_for_release(&release)
}

pub fn detect_os() -> Result<XpanelOsProfile> {
    let release = read_os_release()?;
    profile_for_release(&release)
}

/// The distribution package of a curated extension; Remi names some PECL builds its own way.
pub fn extension_package(family: OsFamily, version: &str, key: &str) -> String {
    match family {
        OsFamily::Debian => format!("php{version}-{key}"),
        OsFamily::Rhel => {
            let remi = match key {
                "mysql" => "mysqlnd",
                "zip" => remi_zip_module(version),
                "redis" => "pecl-redis5",
                "imagick" => "pecl-imagick-im7",
                "xdebug" => "pecl-xdebug3",
                other => other,
            };
            format!("php{}-php-{remi}", version.replace('.', ""))
        }
    }
}

/// The packages that may bring a module, named as `php -m` prints it, the likeliest first: it has a
/// package of its own or shares one, and Remi packs many as PECL builds.
pub fn extension_packages(family: OsFamily, version: &str, module: &str) -> Vec<String> {
    let own = module.replace('_', "-");
    let key = match module {
        "mysql" | "mysqli" | "pdo_mysql" => "mysql",
        "pdo_pgsql" => "pgsql",
        "pdo_odbc" => "odbc",
        "pdo_dblib" | "mssql" | "sybase_ct" if family == OsFamily::Debian => "sybase",
        "pdo_firebird" => "interbase",
        _ => own.as_str(),
    };
    let mut out = vec![extension_package(family, version, key)];
    if family == OsFamily::Rhel {
        let scl = format!("php{}-php", version.replace('.', ""));
        out.push(format!("{scl}-{own}"));
        out.push(format!("{scl}-pecl-{own}"));
        // Each PHP has the last build of this one that still runs on it.
        if module == "redis" {
            out.extend(["6", "4"].map(|n| format!("{scl}-pecl-redis{n}")));
        }
    }
    out
}

impl XpanelOsProfile {
    pub fn service_unit(&self, role: ServiceRole) -> &str {
        self.services.get(&role).map(String::as_str).unwrap_or("")
    }

    pub fn role_packages(&self, role: PackageRole) -> &[String] {
        self.packages.get(&role).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Whether systemd has `LoadCredential=` (247) and `OnSuccess=` (249): Enterprise Linux 8 ships 239.
    pub fn systemd_is_current(&self) -> bool {
        !(self.family == OsFamily::Rhel && self.major == 8)
    }

    /// Whether crypt(3), with which Dovecot and Pure-FTPd check a password, knows yescrypt
    /// (libxcrypt 4.3): Enterprise Linux 8 ships 4.1.
    pub fn crypt_reads_yescrypt(&self) -> bool {
        !(self.family == OsFamily::Rhel && self.major == 8)
    }

    /// Whether a mount can refuse links (`nosymfollow`, Linux 5.10): on Enterprise Linux 8 the
    /// `mount` program drops the option without an error.
    pub fn mounts_follow_no_links(&self) -> bool {
        !(self.family == OsFamily::Rhel && self.major == 8)
    }

    /// The Python that has Radicale and the folder of its libraries outside the interpreter's own.
    pub fn caldav_python(&self) -> (&'static str, Option<&'static str>) {
        if self.family == OsFamily::Rhel && self.major == 8 {
            (
                "/usr/bin/python3.12",
                Some("/usr/lib/radicale/.local/lib/python3.12/site-packages"),
            )
        } else {
            ("/usr/bin/python3", None)
        }
    }

    /// Ubuntu 26.04 and Debian 13 ship Dovecot 2.4; every other supported system ships 2.3.
    pub fn dovecot_syntax(&self) -> DovecotSyntax {
        match (self.id, self.version_id.as_str()) {
            (SupportedOsId::Ubuntu, "26.04") | (SupportedOsId::Debian, "13") => {
                DovecotSyntax::Named
            }
            _ => DovecotSyntax::Unnamed,
        }
    }

    /// The PHP versions this system's package source builds, oldest first: every known version
    /// from the Ubuntu PPA, the Sury repository and Remi on Enterprise Linux 8, PHP 7.4 and later
    /// from Remi on 9 and 10.
    pub fn php_versions(&self) -> &'static [&'static str] {
        let at = |v: &str| {
            SUPPORTED_PHP_VERSIONS
                .iter()
                .position(|known| *known == v)
                .unwrap_or(0)
        };
        match self.family {
            OsFamily::Rhel if self.major >= 9 => &SUPPORTED_PHP_VERSIONS[at(REMI_OLDEST_PHP)..],
            _ => &SUPPORTED_PHP_VERSIONS[at(PHP_FROM_SOURCE) + 1..],
        }
    }

    /// Every version this system can have: those of its package source, oldest first, and last the
    /// one it builds from the release's own sources, so that no list starts with it.
    pub fn installable_php_versions(&self) -> Vec<&'static str> {
        [self.php_versions(), &[PHP_FROM_SOURCE]].concat()
    }

    /// The one package a server builds PHP 5.4 as, named like the PHP-FPM packages of the others.
    pub fn php_source_package(&self) -> &'static str {
        match self.family {
            OsFamily::Debian => "php5.4-fpm",
            OsFamily::Rhel => "php54-php-fpm",
        }
    }

    /// What that build needs from the system: the compiler, and the libraries PHP 5.4 is linked to.
    pub fn php_source_build_packages(&self) -> Vec<String> {
        let names: &[&str] = match self.family {
            OsFamily::Debian => &[
                "build-essential",
                "bzip2",
                "ca-certificates",
                "curl",
                "libcurl4-openssl-dev",
                "libfreetype-dev",
                "libicu-dev",
                "libjpeg-dev",
                "libmcrypt-dev",
                "libonig-dev",
                "libpng-dev",
                "libsqlite3-dev",
                "libssl-dev",
                "libsystemd-dev",
                "libxml2-dev",
                "patch",
                "php-common",
                "pkg-config",
                "zlib1g-dev",
            ],
            OsFamily::Rhel => &[
                "bzip2",
                "curl",
                "freetype-devel",
                "gcc",
                "gcc-c++",
                "gettext-devel",
                "libcurl-devel",
                "libicu-devel",
                "libjpeg-turbo-devel",
                "libpng-devel",
                "libxml2-devel",
                "make",
                "oniguruma-devel",
                "openssl-devel",
                "patch",
                "rpm-build",
                "sqlite-devel",
                "systemd-devel",
            ],
        };
        // From 10 on zlib's headers are those of its successor, and of mcrypt only the library is in
        // the enabled repositories: the build takes its headers itself.
        let own: &[&str] = match self.family {
            OsFamily::Debian => &[],
            OsFamily::Rhel if self.major >= 10 => &["libmcrypt", "zlib-ng-compat-devel"],
            OsFamily::Rhel => &["libmcrypt-devel", "zlib-devel"],
        };
        let all = names.iter().chain(own);
        all.map(|name| (*name).to_string()).collect()
    }

    /// A version this system can install, or the refusal an operator reads.
    pub fn php_version_built_here(&self, version: &str) -> Result<&'static str> {
        let ver = assert_php_version(version)?;
        let built = self.php_versions();
        if built.contains(&ver) {
            return Ok(ver);
        }
        let first = built.first().copied().unwrap_or_default();
        let last = built.last().copied().unwrap_or_default();
        Err(XpanelError::new(
            ErrorCode::Validation,
            format!(
                "PHP {ver} is not built for this system: its package source builds PHP {first} to {last}"
            ),
        ))
    }

    /// The packages of one version. `json` is its own package below PHP 8.0 and `opcache` below
    /// 8.5; later versions build them in. Remi names some of them after their PECL build.
    pub fn php_packages(&self, version: &str) -> Result<Vec<String>> {
        let ver = self.php_version_built_here(version)?;
        let module = |m: &&'static str| -> Option<&'static str> {
            match *m {
                m if php_module_built_in(ver, m) => None,
                "pecl-zip" => Some(remi_zip_module(ver)),
                "sodium" => Some(remi_sodium_module(ver)),
                m => Some(m),
            }
        };
        let json = (!php_module_built_in(ver, "json")).then_some("json");
        match self.family {
            OsFamily::Debian => {
                let mut pkgs: Vec<String> = APT_PHP_MODULES
                    .iter()
                    .filter_map(module)
                    .map(|m| format!("php{ver}-{m}"))
                    .collect();
                pkgs.push("php-pear".to_string());
                pkgs.extend(json.map(|m| format!("php{ver}-{m}")));
                Ok(pkgs)
            }
            OsFamily::Rhel => {
                let scl = format!("php{}", php_compact(ver)?);
                let mut pkgs: Vec<String> = DNF_PHP_MODULES
                    .iter()
                    .filter_map(module)
                    .map(|m| format!("{scl}-php-{m}"))
                    .collect();
                pkgs.extend(json.map(|_| format!("{scl}-php-{}", remi_json_module(ver))));
                Ok(pkgs)
            }
        }
    }

    pub fn php_fpm_service(&self, version: &str) -> Result<String> {
        let ver = assert_php_version(version)?;
        Ok(match self.family {
            OsFamily::Debian => format!("php{ver}-fpm"),
            OsFamily::Rhel => format!("php{}-php-fpm", php_compact(ver)?),
        })
    }

    pub fn php_fpm_pool_dir(&self, version: &str) -> Result<String> {
        let ver = assert_php_version(version)?;
        Ok(match self.family {
            OsFamily::Debian => format!("/etc/php/{ver}/fpm/pool.d"),
            OsFamily::Rhel => format!("/etc/opt/remi/php{}/php-fpm.d", php_compact(ver)?),
        })
    }

    pub fn php_binary(&self, version: &str) -> Result<String> {
        let ver = assert_php_version(version)?;
        Ok(match self.family {
            OsFamily::Debian => format!("/usr/bin/php{ver}"),
            OsFamily::Rhel => format!("/opt/remi/php{}/root/usr/bin/php", php_compact(ver)?),
        })
    }

    pub fn php_fpm_binary(&self, version: &str) -> Result<String> {
        let ver = assert_php_version(version)?;
        Ok(match self.family {
            OsFamily::Debian => format!("/usr/sbin/php-fpm{ver}"),
            OsFamily::Rhel => format!("/opt/remi/php{}/root/usr/sbin/php-fpm", php_compact(ver)?),
        })
    }

    pub fn php_ini_file(&self, version: &str) -> Result<String> {
        let ver = assert_php_version(version)?;
        Ok(match self.family {
            OsFamily::Debian => format!("/etc/php/{ver}/fpm/php.ini"),
            OsFamily::Rhel => format!("/etc/opt/remi/php{}/php.ini", php_compact(ver)?),
        })
    }

    pub fn lsphp_packages(&self, version: &str) -> Result<Vec<String>> {
        if !LSPHP_VERSIONS.contains(&version) {
            return Err(XpanelError::new(
                ErrorCode::Validation,
                format!(
                    "OpenLiteSpeed's PHP is offered for PHP {} to {}, not {version}",
                    LSPHP_VERSIONS[0],
                    LSPHP_VERSIONS[LSPHP_VERSIONS.len() - 1]
                ),
            ));
        }
        let name = format!("lsphp{}", php_compact(version)?);
        let modules = match self.family {
            OsFamily::Debian => DEBIAN_LSPHP_MODULES,
            OsFamily::Rhel => RHEL_LSPHP_MODULES,
        };
        let modules = modules.iter().filter(|m| !php_module_built_in(version, m));
        Ok(std::iter::once(name.clone())
            .chain(modules.map(|m| format!("{name}-{m}")))
            .collect())
    }

    /// The command line PHP beside [`Self::lsphp_binary`], which tells the modules both load:
    /// `lsphp -m` prints its usage.
    pub fn lsphp_cli(&self, version: &str) -> Result<String> {
        let c = php_compact(version)?;
        Ok(format!("/usr/local/lsws/lsphp{c}/bin/php"))
    }

    pub fn lsphp_binary(&self, version: &str) -> Result<String> {
        let c = php_compact(version)?;
        Ok(format!("/usr/local/lsws/lsphp{c}/bin/lsphp"))
    }
}

// ---- Install planner ----------------------------------------------------------------------------

pub fn itk_available(profile: &XpanelOsProfile) -> bool {
    !profile.role_packages(PackageRole::ApacheItk).is_empty()
}

pub fn resolve_install_options(
    raw: &InstallOptions,
    with_mariadb: Option<bool>,
) -> Result<ResolvedInstallOptions> {
    let php_versions = assert_php_version_list(&raw.php_versions)?;
    let apache_mpm = raw.apache_mpm.unwrap_or(ApacheMpm::Itk);
    let with_mod_security = raw.with_mod_security.unwrap_or(false);
    Ok(ResolvedInstallOptions {
        engine: raw.engine,
        php_versions,
        with_mail: raw.with_mail,
        with_dns: raw.with_dns,
        with_ftp: raw.with_ftp,
        apache_mpm,
        with_mod_security,
        with_mariadb,
    })
}

/// Refuses ModSecurity on a system whose repositories build no nginx connector for it.
pub fn assert_modsecurity_packaged(p: &XpanelOsProfile) -> Result<()> {
    if p.role_packages(PackageRole::Modsecurity).is_empty() {
        return Err(XpanelError::new(
            ErrorCode::EngineUnavailable,
            format!(
                "ModSecurity for nginx is not packaged for {:?} {}",
                p.id, p.version_id
            ),
        ));
    }
    Ok(())
}

fn assert_profile(p: &XpanelOsProfile) -> Result<()> {
    let ok = (p.family == OsFamily::Debian && p.package_manager == PackageManager::Apt)
        || (p.family == OsFamily::Rhel
            && p.package_manager == PackageManager::Dnf
            && (8..=10).contains(&p.major));
    if ok {
        Ok(())
    } else {
        Err(XpanelError::new(
            ErrorCode::UnsupportedOs,
            "not an xPanel OS profile",
        ))
    }
}

fn assert_mpm_available(p: &XpanelOsProfile, mpm: ApacheMpm) -> Result<()> {
    if mpm == ApacheMpm::Itk && !itk_available(p) {
        return Err(XpanelError::new(
            ErrorCode::EngineUnavailable,
            format!(
                "Apache mpm_itk is not packaged for {:?} {}",
                p.id, p.version_id
            ),
        ));
    }
    Ok(())
}

fn assert_engine_available(p: &XpanelOsProfile, o: &ResolvedInstallOptions) -> Result<()> {
    if o.engine == Engine::Openlitespeed {
        // The distribution repositories ship no OpenLiteSpeed; the installer adds no vendor
        // repository. A host with the LiteSpeed repository switches through the web stack.
        return Err(XpanelError::with_detail(
            ErrorCode::EngineUnavailable,
            "OpenLiteSpeed is not in this OS's repositories: install with Apache, then build the OpenLiteSpeed stack once the LiteSpeed repository is configured",
            BTreeMap::from([("reason".to_string(), serde_json::json!("host_gated"))]),
        ));
    }
    assert_mpm_available(p, o.apache_mpm)?;
    Ok(())
}

fn prepare(
    profile: &XpanelOsProfile,
    options: &InstallOptions,
    with_mariadb: Option<bool>,
) -> Result<ResolvedInstallOptions> {
    assert_profile(profile)?;
    let o = resolve_install_options(options, with_mariadb)?;
    assert_engine_available(profile, &o)?;
    if o.with_mod_security {
        assert_modsecurity_packaged(profile)?;
    }
    Ok(o)
}

fn require_bin<'a>(path: &'a Option<String>, name: &str) -> Result<&'a str> {
    let p = path.as_deref().ok_or_else(|| {
        XpanelError::new(
            ErrorCode::UnsupportedOs,
            format!("{name} is not available on this OS profile"),
        )
    })?;
    assert_absolute_path(p)
}

fn exec_action(argv: Vec<String>, creates: Option<&str>) -> Result<HostAction> {
    let clean = assert_safe_argv(&argv)?;
    let creates_clean = match creates {
        Some(c) => Some(assert_absolute_path(c)?.to_string()),
        None => None,
    };
    Ok(HostAction::Exec {
        argv: clean,
        run_as_user: None,
        creates: creates_clean,
    })
}

fn systemd_action(verb: SystemdVerb, unit: &str) -> Result<HostAction> {
    Ok(HostAction::Systemd {
        verb,
        unit: assert_unit_name(unit)?.to_string(),
    })
}

fn unique_strings(xs: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(xs.len());
    for x in xs {
        if seen.insert(x.clone()) {
            out.push(x);
        }
    }
    out
}

fn without_strings(xs: Vec<String>, drop: &[String]) -> Vec<String> {
    xs.into_iter().filter(|x| !drop.contains(x)).collect()
}

fn collect_role_packages(p: &XpanelOsProfile, roles: &[PackageRole]) -> Vec<String> {
    roles
        .iter()
        .flat_map(|r| p.role_packages(*r).iter().cloned())
        .collect()
}

fn collect_php_packages(p: &XpanelOsProfile, versions: &[String]) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for v in versions {
        out.extend(p.php_packages(v)?);
    }
    Ok(out)
}

fn apt_update_action(p: &XpanelOsProfile) -> Result<HostAction> {
    let bin = require_bin(&p.bin.apt_get, "apt-get")?;
    exec_action(
        vec![
            p.bin.env.clone(),
            "DEBIAN_FRONTEND=noninteractive".to_string(),
            "NEEDRESTART_MODE=l".to_string(),
            bin.to_string(),
            "update".to_string(),
        ],
        None,
    )
}

fn apt_install_actions(p: &XpanelOsProfile, names: &[String]) -> Result<Vec<HostAction>> {
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let bin = require_bin(&p.bin.apt_get, "apt-get")?;
    let mut argv = vec![
        p.bin.env.clone(),
        "DEBIAN_FRONTEND=noninteractive".to_string(),
        "NEEDRESTART_MODE=l".to_string(),
        bin.to_string(),
        "-y".to_string(),
        "-o".to_string(),
        format!("DPkg::Lock::Timeout={DPKG_LOCK_TIMEOUT_SEC}"),
        "-o".to_string(),
        "Dpkg::Options::=--force-confdef".to_string(),
        "-o".to_string(),
        "Dpkg::Options::=--force-confold".to_string(),
        "install".to_string(),
        "--no-install-recommends".to_string(),
    ];
    for n in names {
        argv.push(assert_package_name(OsFamily::Debian, n)?.to_string());
    }
    Ok(vec![exec_action(argv, None)?])
}

fn dnf_install_actions(
    p: &XpanelOsProfile,
    names: &[String],
    urls: &[String],
) -> Result<Vec<HostAction>> {
    if names.is_empty() && urls.is_empty() {
        return Ok(Vec::new());
    }
    let bin = require_bin(&p.bin.dnf, "dnf")?;
    let mut argv = vec![
        bin.to_string(),
        "install".to_string(),
        "-y".to_string(),
        "--setopt=install_weak_deps=False".to_string(),
    ];
    for n in names {
        argv.push(assert_package_name(OsFamily::Rhel, n)?.to_string());
    }
    for u in urls {
        argv.push(assert_trusted_package_url(u)?.to_string());
    }
    Ok(vec![exec_action(argv, None)?])
}

/// Ubuntu's universe and, where it builds for the release, the PHP PPA. The Sury PHP source is
/// added by scripts/install.sh, which checks its signing key against a pinned fingerprint before
/// apt trusts it.
fn debian_repos(p: &XpanelOsProfile, php: bool) -> Result<Vec<HostAction>> {
    let mut actions = vec![apt_update_action(p)?];
    actions.extend(apt_install_actions(p, &p.bootstrap_packages)?);
    if p.id == SupportedOsId::Ubuntu {
        let add_repo_bin = require_bin(&p.bin.add_apt_repository, "add-apt-repository")?;
        let base_add = vec![
            p.bin.env.clone(),
            "LC_ALL=C.UTF-8".to_string(),
            add_repo_bin.to_string(),
            "-y".to_string(),
            "-n".to_string(),
        ];
        let mut univ = base_add.clone();
        univ.push("universe".to_string());
        actions.push(exec_action(univ, None)?);
        if php && !php_from_sury(p) {
            let mut ppa = base_add;
            ppa.push(ONDREJ_PHP_PPA.to_string());
            actions.push(exec_action(ppa, None)?);
        }
    }
    actions.push(apt_update_action(p)?);
    Ok(actions)
}

fn rhel_repos(p: &XpanelOsProfile, php: bool) -> Result<Vec<HostAction>> {
    let dnf_bin = require_bin(&p.bin.dnf, "dnf")?;
    let (epel_names, epel_urls) = if p.id == SupportedOsId::Centos {
        let mut urls = vec![format!(
            "{EPEL_BASE}/epel-release-latest-{}.noarch.rpm",
            p.major
        )];
        if p.major == 9 {
            urls.push(format!("{EPEL_BASE}/epel-next-release-latest-9.noarch.rpm"));
        }
        (Vec::new(), urls)
    } else {
        (vec!["epel-release".to_string()], Vec::new())
    };
    let mut actions = dnf_install_actions(p, &p.bootstrap_packages, &[])?;
    actions.push(exec_action(
        vec![
            dnf_bin.to_string(),
            "config-manager".to_string(),
            "--set-enabled".to_string(),
            if p.major == 8 { "powertools" } else { "crb" }.to_string(),
        ],
        None,
    )?);
    actions.extend(dnf_install_actions(p, &epel_names, &epel_urls)?);
    if php {
        actions.extend(dnf_install_actions(
            p,
            &[],
            &[format!("{REMI_BASE}/remi-release-{}.rpm", p.major)],
        )?);
    }
    Ok(actions)
}

fn engine_roles(o: &ResolvedInstallOptions) -> Vec<PackageRole> {
    let mut roles = vec![PackageRole::Apache];
    if o.apache_mpm == ApacheMpm::Itk {
        roles.push(PackageRole::ApacheItk);
    }
    roles.push(PackageRole::ApacheSuexec);
    roles.push(PackageRole::ApacheFcgi);
    if o.with_mod_security {
        roles.push(PackageRole::Modsecurity);
    }
    roles
}

fn optional_roles(o: &ResolvedInstallOptions) -> Vec<ServiceRole> {
    let mut roles = Vec::new();
    if o.with_mail {
        roles.push(ServiceRole::Postfix);
        roles.push(ServiceRole::Opendkim);
        roles.push(ServiceRole::Dovecot);
    }
    if o.with_dns {
        roles.push(ServiceRole::Powerdns);
    }
    if o.with_ftp {
        roles.push(ServiceRole::Ftp);
    }
    roles
}

fn base_roles(o: &ResolvedInstallOptions) -> Vec<PackageRole> {
    BASE_ROLES
        .iter()
        .copied()
        .filter(|r| o.with_mariadb != Some(false) || *r != PackageRole::Mariadb)
        .collect()
}

fn data_services(o: &ResolvedInstallOptions) -> Vec<ServiceRole> {
    DATA_SERVICES
        .iter()
        .copied()
        .filter(|r| o.with_mariadb != Some(false) || *r != ServiceRole::Mariadb)
        .collect()
}

fn distro_fpm_off(p: &XpanelOsProfile, versions: &[String]) -> Result<Vec<HostAction>> {
    let mut out = Vec::new();
    for v in versions {
        let svc = p.php_fpm_service(v)?;
        out.push(systemd_action(SystemdVerb::Stop, &svc)?);
        out.push(systemd_action(SystemdVerb::Disable, &svc)?);
    }
    Ok(out)
}

fn distro_daemons_off() -> Result<Vec<HostAction>> {
    let mut out = Vec::new();
    for &unit in DISTRO_DAEMONS_OFF {
        out.push(systemd_action(SystemdVerb::Stop, unit)?);
        out.push(systemd_action(SystemdVerb::Disable, unit)?);
        // A unit that crashed on install (nginx holds its port) stays failed until cleared.
        out.push(systemd_action(SystemdVerb::ResetFailed, unit)?);
    }
    Ok(out)
}

fn service_actions(p: &XpanelOsProfile, o: &ResolvedInstallOptions) -> Result<Vec<HostAction>> {
    // The first generation enables the web server of the engine in use: both take one port.
    let mut enabled = vec![ServiceRole::Nginx];
    enabled.extend(data_services(o));
    enabled.push(ServiceRole::Nftables);
    enabled.extend(optional_roles(o));

    let mut out = Vec::new();
    for r in enabled {
        out.push(systemd_action(SystemdVerb::Enable, p.service_unit(r))?);
    }
    for r in data_services(o) {
        out.push(systemd_action(SystemdVerb::Start, p.service_unit(r))?);
    }
    Ok(out)
}

pub fn apache_mpm_actions(profile: &XpanelOsProfile, mpm: ApacheMpm) -> Result<Vec<HostAction>> {
    assert_profile(profile)?;
    assert_mpm_available(profile, mpm)?;
    if profile.family == OsFamily::Rhel {
        return Ok(Vec::new());
    }
    let en = require_bin(&profile.bin.a2enmod, "a2enmod")?;
    let dis = require_bin(&profile.bin.a2dismod, "a2dismod")?;
    let mut actions = vec![
        exec_action(
            vec![
                dis.to_string(),
                "mpm_event".to_string(),
                "mpm_worker".to_string(),
            ],
            None,
        )?,
        exec_action(vec![en.to_string(), "mpm_prefork".to_string()], None)?,
    ];
    if mpm == ApacheMpm::Itk {
        actions.push(exec_action(
            vec![en.to_string(), "mpm_itk".to_string()],
            None,
        )?);
    }
    Ok(actions)
}

pub fn apache_mpm_files(profile: &XpanelOsProfile, mpm: ApacheMpm) -> Result<Vec<RenderedFile>> {
    assert_profile(profile)?;
    assert_mpm_available(profile, mpm)?;
    if profile.family == OsFamily::Debian {
        return Ok(Vec::new());
    }
    let path = assert_absolute_path(&format!(
        "{}/00-mpm.conf",
        profile.paths.apache_modules_conf
    ))?
    .to_string();
    let mut content = String::from(
        "# Managed by xPanel: Apache MPM selection.\nLoadModule mpm_prefork_module modules/mod_mpm_prefork.so\n",
    );
    if mpm == ApacheMpm::Itk {
        content.push_str("LoadModule mpm_itk_module modules/mpm_itk.so\n");
    }
    Ok(vec![RenderedFile {
        path,
        content,
        mode: 0o644,
    }])
}

fn apache_module_actions(p: &XpanelOsProfile) -> Result<Vec<HostAction>> {
    if p.family != OsFamily::Debian {
        return Ok(Vec::new());
    }
    let mut en = vec![require_bin(&p.bin.a2enmod, "a2enmod")?.to_string()];
    en.extend(DEBIAN_APACHE_MODULES.iter().map(|s| (*s).to_string()));
    let mut dismod = vec![require_bin(&p.bin.a2dismod, "a2dismod")?.to_string()];
    dismod.extend(DEBIAN_DISABLED_MODULES.iter().map(|s| (*s).to_string()));
    let mut disconf = vec![require_bin(&p.bin.a2disconf, "a2disconf")?.to_string()];
    disconf.extend(DEBIAN_DISABLED_CONFS.iter().map(|s| (*s).to_string()));
    let mut dissite = vec![require_bin(&p.bin.a2dissite, "a2dissite")?.to_string()];
    dissite.extend(DEBIAN_DISABLED_SITES.iter().map(|s| (*s).to_string()));
    Ok(vec![
        exec_action(en, None)?,
        exec_action(dismod, None)?,
        exec_action(disconf, None)?,
        exec_action(dissite, None)?,
    ])
}

fn system_user_actions(p: &XpanelOsProfile) -> Result<Vec<HostAction>> {
    if p.extra_system_users.is_empty() {
        return Ok(Vec::new());
    }
    let adduser = require_bin(&p.bin.adduser, "adduser")?;
    let mut out = Vec::new();
    for name in unique_strings(p.extra_system_users.clone()) {
        assert_system_user(&name, "system user")?;
        out.push(exec_action(
            vec![
                adduser.to_string(),
                "--system".to_string(),
                "--group".to_string(),
                "--no-create-home".to_string(),
                "--home".to_string(),
                "/nonexistent".to_string(),
                "--shell".to_string(),
                "/usr/sbin/nologin".to_string(),
                "--quiet".to_string(),
                name,
            ],
            None,
        )?);
    }
    Ok(out)
}

fn configuration_actions(
    p: &XpanelOsProfile,
    o: &ResolvedInstallOptions,
) -> Result<Vec<HostAction>> {
    let mut out = Vec::new();
    if p.family == OsFamily::Debian {
        out.extend(apache_mpm_actions(p, o.apache_mpm)?);
        out.extend(apache_module_actions(p)?);
    } else {
        let pg_setup = require_bin(&p.bin.postgresql_setup, "postgresql-setup")?;
        out.push(exec_action(
            vec![pg_setup.to_string(), "--initdb".to_string()],
            Some(&format!("{}/PG_VERSION", p.paths.postgresql_data_dir)),
        )?);
    }
    out.extend(distro_fpm_off(p, &o.php_versions)?);
    out.extend(distro_daemons_off()?);
    out.extend(service_actions(p, o)?);
    Ok(out)
}

pub fn install_plan(
    profile: &XpanelOsProfile,
    options: &InstallOptions,
    with_mariadb: Option<bool>,
) -> Result<Vec<HostAction>> {
    let o = prepare(profile, options, with_mariadb)?;
    let mut actions = Vec::new();
    if profile.family == OsFamily::Debian {
        let nginx = unique_strings(collect_role_packages(profile, &[PackageRole::Nginx]));
        let engine = without_strings(
            unique_strings(collect_role_packages(profile, &engine_roles(&o))),
            &nginx,
        );
        let mut combined_drop = nginx.clone();
        combined_drop.extend(engine.clone());
        let mut rest_roles = base_roles(&o);
        for r in optional_roles(&o) {
            rest_roles.push(r.into());
        }
        let mut rest_raw = collect_role_packages(profile, &rest_roles);
        rest_raw.extend(collect_php_packages(profile, &o.php_versions)?);
        let rest = without_strings(unique_strings(rest_raw), &combined_drop);

        actions.extend(debian_repos(profile, !o.php_versions.is_empty())?);
        actions.extend(system_user_actions(profile)?);
        actions.extend(apt_install_actions(profile, &nginx)?);
        actions.push(systemd_action(
            SystemdVerb::Stop,
            profile.service_unit(ServiceRole::Nginx),
        )?);
        actions.extend(apt_install_actions(profile, &engine)?);
        actions.push(systemd_action(
            SystemdVerb::Stop,
            profile.service_unit(ServiceRole::Apache),
        )?);
        actions.extend(apt_install_actions(profile, &rest)?);
        for r in optional_roles(&o) {
            actions.push(systemd_action(SystemdVerb::Stop, profile.service_unit(r))?);
        }
        actions.extend(configuration_actions(profile, &o)?);
    } else {
        let mut roles = vec![PackageRole::Nginx];
        roles.extend(engine_roles(&o));
        roles.extend(base_roles(&o));
        for r in optional_roles(&o) {
            roles.push(r.into());
        }
        let mut all_pkgs = collect_role_packages(profile, &roles);
        all_pkgs.extend(collect_php_packages(profile, &o.php_versions)?);
        let all = unique_strings(all_pkgs);

        actions.extend(rhel_repos(profile, !o.php_versions.is_empty())?);
        if profile.major == 8 {
            let mut argv = str_vec(&[
                require_bin(&profile.bin.dnf, "dnf")?,
                "module",
                "enable",
                "-y",
            ]);
            argv.extend(str_vec(EL8_MODULE_STREAMS));
            actions.push(exec_action(argv, None)?);
        }
        actions.extend(system_user_actions(profile)?);
        actions.extend(dnf_install_actions(profile, &all, &[])?);
        actions.extend(configuration_actions(profile, &o)?);
    }
    Ok(actions)
}

fn root_file(path: &str, lines: &[&str]) -> Result<RenderedFile> {
    Ok(RenderedFile {
        path: assert_absolute_path(path)?.to_string(),
        content: format!("{}\n", lines.join("\n")),
        mode: 0o644,
    })
}

/// The stub that replaces the distribution's per-user web folder rules, where the system ships
/// them. The stock file limits `.htaccess` below every `/home/*/public_html`: a site nested in
/// another site's folder then answers 500 on the outer file's `Options` line. The agent writes it
/// with the rest of the Apache base, so a server installed before the stub existed gets it too.
pub fn apache_userdir_file(profile: &XpanelOsProfile) -> Result<Option<RenderedFile>> {
    profile
        .paths
        .apache_userdir_conf
        .as_deref()
        .map(|path| {
            root_file(
                path,
                &[
                    "# Managed by xPanel: per-user web folders are off and each site sets its own rules.",
                    "# Kept in place so that httpd package updates do not restore the stock file.",
                ],
            )
        })
        .transpose()
}

const NO_LISTEN_NOTE: &[&str] = &[
    "# Nginx owns ports 80 and 443. Apache listens only on the loopback backend ports",
    "# declared in xPanel's base configuration, so this file carries no Listen directive.",
];

/// The awstats package's own files, kept in place but empty: its CGI is not published, and its
/// cron jobs and log-rotation hook would run against the stock configuration (on Debian every ten
/// minutes, mailing root "SiteDomain parameter not defined"). Reports are generated per account.
pub fn stock_awstats_files(p: &XpanelOsProfile) -> Result<Vec<RenderedFile>> {
    if !p
        .role_packages(PackageRole::WebStats)
        .iter()
        .any(|pkg| pkg == "awstats")
    {
        return Ok(Vec::new());
    }
    const KEPT: &str =
        "# Kept in place so that awstats package updates do not restore the stock file.";
    let script = |path: &str| -> Result<RenderedFile> {
        Ok(RenderedFile {
            path: assert_absolute_path(path)?.to_string(),
            content: format!(
                "#!/bin/sh\n# Managed by xPanel: awstats reports are generated per account.\n{KEPT}\nexit 0\n"
            ),
            mode: 0o755,
        })
    };
    match p.family {
        OsFamily::Rhel => {
            let dir = assert_absolute_path(&p.paths.apache_vhost_dir)?.trim_end_matches('/');
            Ok(vec![
                root_file(
                    &format!("{dir}/awstats.conf"),
                    &[
                        "# Managed by xPanel: the AWStats CGI is not published; reports are generated per account and shown in the panel.",
                        KEPT,
                    ],
                )?,
                script("/etc/cron.hourly/awstats")?,
            ])
        }
        OsFamily::Debian => Ok(vec![
            root_file(
                "/etc/cron.d/awstats",
                &[
                    "# Managed by xPanel: awstats reports are generated per account.",
                    KEPT,
                ],
            )?,
            script("/etc/logrotate.d/httpd-prerotate/awstats")?,
        ]),
    }
}

pub fn install_files(
    profile: &XpanelOsProfile,
    options: &InstallOptions,
    with_mariadb: Option<bool>,
) -> Result<Vec<RenderedFile>> {
    let o = prepare(profile, options, with_mariadb)?;
    let suexec = match &profile.paths.suexec_config_file {
        None => Vec::new(),
        Some(path) => {
            let docroot = assert_absolute_path(&profile.paths.suexec_docroot)?;
            vec![root_file(path, &[docroot, "public_html"])?]
        }
    };
    if profile.family == OsFamily::Rhel {
        let mut files = apache_mpm_files(profile, o.apache_mpm)?;
        let user = assert_system_user(&profile.paths.apache_user, "apacheUser")?;
        let root = assert_absolute_path(&profile.paths.apache_root)?;
        let mod_glob = format!(
            "\"{}/*.conf\"",
            assert_absolute_path(&profile.paths.apache_modules_conf)?.trim_end_matches('/')
        );
        let vhost_glob = format!(
            "\"{}/*.conf\"",
            assert_absolute_path(&profile.paths.apache_vhost_dir)?.trim_end_matches('/')
        );
        let err_log = format!(
            "\"{}\"",
            assert_absolute_path(&format!("{}/error_log", profile.paths.apache_log_dir))?
        );
        let acc_log = format!(
            "\"{}\"",
            assert_absolute_path(&format!("{}/access_log", profile.paths.apache_log_dir))?
        );
        let main_lines = [
            "# Managed by xPanel: Apache main configuration.".to_string(),
            NO_LISTEN_NOTE[0].to_string(),
            NO_LISTEN_NOTE[1].to_string(),
            format!("ServerRoot \"{root}\""),
            format!("Include {mod_glob}"),
            format!("User {user}"),
            format!("Group {user}"),
            "ServerAdmin root@localhost".to_string(),
            "<Directory />".to_string(),
            "    AllowOverride None".to_string(),
            "    Require all denied".to_string(),
            "</Directory>".to_string(),
            "DocumentRoot \"/var/www/html\"".to_string(),
            "<Files \".ht*\">".to_string(),
            "    Require all denied".to_string(),
            "</Files>".to_string(),
            format!("ErrorLog {err_log}"),
            "LogLevel warn".to_string(),
            "<IfModule log_config_module>".to_string(),
            "    LogFormat \"%h %l %u %t \\\"%r\\\" %>s %b \\\"%{Referer}i\\\" \\\"%{User-Agent}i\\\"\" combined".to_string(),
            format!("    CustomLog {acc_log} combined"),
            "</IfModule>".to_string(),
            "<IfModule mime_module>".to_string(),
            "    TypesConfig /etc/mime.types".to_string(),
            "</IfModule>".to_string(),
            "EnableSendfile on".to_string(),
            format!("IncludeOptional {vhost_glob}"),
        ];
        files.push(RenderedFile {
            path: assert_absolute_path(&profile.paths.apache_main_conf)?.to_string(),
            content: format!("{}\n", main_lines.join("\n")),
            mode: 0o644,
        });
        if let Some(ssl_conf) = &profile.paths.apache_ssl_conf {
            files.push(root_file(
                ssl_conf,
                &[
                    "# Managed by xPanel: mod_ssl globals only.",
                    NO_LISTEN_NOTE[0],
                    NO_LISTEN_NOTE[1],
                    "SSLSessionCache shmcb:/run/httpd/sslcache(512000)",
                    "SSLSessionCacheTimeout 300",
                ],
            )?);
        }
        if let Some(welcome) = &profile.paths.apache_welcome_conf {
            files.push(root_file(
                welcome,
                &[
                    "# Managed by xPanel: the distribution test page is disabled.",
                    "# Kept in place so that httpd package updates do not restore the stock file.",
                ],
            )?);
        }
        files.extend(suexec);
        Ok(files)
    } else {
        let mut files = vec![
            debian_apache_main(profile)?,
            root_file(
                &profile.paths.apache_ports_conf,
                &["# Managed by xPanel.", NO_LISTEN_NOTE[0], NO_LISTEN_NOTE[1]],
            )?,
        ];
        files.extend(suexec);
        Ok(files)
    }
}

/// Debian's Apache main configuration as the apache2 package ships it, without its comments: what
/// xPanel's sites need is in it whatever the server held before (a panel's own file loads no
/// `sites-enabled`).
fn debian_apache_main(profile: &XpanelOsProfile) -> Result<RenderedFile> {
    let dir = |path: &str| -> Result<String> {
        Ok(assert_absolute_path(path)?
            .trim_end_matches('/')
            .to_string())
    };
    let root = dir(&profile.paths.apache_root)?;
    let modules = dir(&profile.paths.apache_modules_conf)?;
    let sites = dir(&profile.paths.apache_vhost_dir)?;
    let ports = assert_absolute_path(&profile.paths.apache_ports_conf)?;
    let lines = [
        "# Managed by xPanel: Apache main configuration.".to_string(),
        NO_LISTEN_NOTE[0].to_string(),
        NO_LISTEN_NOTE[1].to_string(),
        "DefaultRuntimeDir ${APACHE_RUN_DIR}".to_string(),
        "PidFile ${APACHE_PID_FILE}".to_string(),
        "Timeout 300".to_string(),
        "KeepAlive On".to_string(),
        "MaxKeepAliveRequests 100".to_string(),
        "KeepAliveTimeout 5".to_string(),
        "User ${APACHE_RUN_USER}".to_string(),
        "Group ${APACHE_RUN_GROUP}".to_string(),
        "HostnameLookups Off".to_string(),
        "ErrorLog ${APACHE_LOG_DIR}/error.log".to_string(),
        "LogLevel warn".to_string(),
        format!("IncludeOptional {modules}/*.load"),
        format!("IncludeOptional {modules}/*.conf"),
        format!("Include {ports}"),
        "<Directory />".to_string(),
        "    Options FollowSymLinks".to_string(),
        "    AllowOverride None".to_string(),
        "    Require all denied".to_string(),
        "</Directory>".to_string(),
        "<Directory /usr/share>".to_string(),
        "    AllowOverride None".to_string(),
        "    Require all granted".to_string(),
        "</Directory>".to_string(),
        "<Directory /var/www/>".to_string(),
        "    Options Indexes FollowSymLinks".to_string(),
        "    AllowOverride None".to_string(),
        "    Require all granted".to_string(),
        "</Directory>".to_string(),
        "AccessFileName .htaccess".to_string(),
        "<FilesMatch \"^\\.ht\">".to_string(),
        "    Require all denied".to_string(),
        "</FilesMatch>".to_string(),
        "LogFormat \"%v:%p %h %l %u %t \\\"%r\\\" %>s %O \\\"%{Referer}i\\\" \\\"%{User-Agent}i\\\"\" vhost_combined".to_string(),
        "LogFormat \"%h %l %u %t \\\"%r\\\" %>s %O \\\"%{Referer}i\\\" \\\"%{User-Agent}i\\\"\" combined".to_string(),
        "LogFormat \"%h %l %u %t \\\"%r\\\" %>s %O\" common".to_string(),
        "LogFormat \"%{Referer}i -> %U\" referer".to_string(),
        "LogFormat \"%{User-agent}i\" agent".to_string(),
        format!("IncludeOptional {root}/conf-enabled/*.conf"),
        format!("IncludeOptional {sites}/*.conf"),
    ];
    Ok(RenderedFile {
        path: assert_absolute_path(&profile.paths.apache_main_conf)?.to_string(),
        content: format!("{}\n", lines.join("\n")),
        mode: 0o644,
    })
}

pub fn install_warnings(
    profile: &XpanelOsProfile,
    options: &InstallOptions,
    with_mariadb: Option<bool>,
) -> Result<Vec<InstallWarning>> {
    let o = prepare(profile, options, with_mariadb)?;
    let mut w = vec![InstallWarning {
        code: InstallWarningCode::EdgeNotStarted,
        message: format!(
            "{} and {} are installed and enabled but left stopped; the reconciler starts them after the first config generation passes its tests",
            profile.service_unit(ServiceRole::Nginx),
            profile.service_unit(ServiceRole::Apache),
        ),
    }];
    let opt_units: Vec<&str> = optional_roles(&o)
        .into_iter()
        .map(|r| profile.service_unit(r))
        .collect();
    if !opt_units.is_empty() {
        w.push(InstallWarning {
            code: InstallWarningCode::ServicesNotStarted,
            message: format!(
                "{} are installed and enabled but left stopped until the reconciler writes their configuration",
                opt_units.join(", ")
            ),
        });
    }
    if o.apache_mpm == ApacheMpm::Prefork {
        w.push(InstallWarning {
            code: InstallWarningCode::ApacheSharedIdentity,
            message: format!(
                "Apache children run as {}, not the account UID; per-account FPM pools and suexec keep PHP and CGI isolated",
                profile.paths.apache_user
            ),
        });
    }
    if profile.family == OsFamily::Rhel {
        w.push(InstallWarning {
            code: InstallWarningCode::SelinuxUnmanaged,
            message: "SELinux booleans and file contexts for /home vhosts, the backend port and FPM sockets are not set by this plan".to_string(),
        });
        w.push(InstallWarning {
            code: InstallWarningCode::FirewalldConflict,
            message: "firewalld must be disabled once the xPanel nftables ruleset is loaded"
                .to_string(),
        });
        w.push(InstallWarning {
            code: InstallWarningCode::SuexecDocrootFixed,
            message: format!(
                "EL suexec only runs CGI below its compiled docroot {}",
                profile.paths.suexec_docroot
            ),
        });
    }
    if let Some(sock) = &profile.ssh_socket_unit {
        w.push(InstallWarning {
            code: InstallWarningCode::SshSocketActivation,
            message: format!(
                "SSH listens through {sock}; port changes need daemon-reload and a restart of that socket"
            ),
        });
    }
    if profile.id == SupportedOsId::Ubuntu && o.with_dns {
        w.push(InstallWarning {
            code: InstallWarningCode::ResolvedStubPort53,
            message: "systemd-resolved holds 127.0.0.53:53; PowerDNS must bind explicit public addresses or the stub listener must be disabled".to_string(),
        });
    }
    Ok(w)
}

pub fn install_configuration(
    profile: &XpanelOsProfile,
    options: &InstallOptions,
    with_mariadb: Option<bool>,
) -> Result<(Vec<HostAction>, Vec<RenderedFile>)> {
    let o = prepare(profile, options, with_mariadb)?;
    Ok((
        configuration_actions(profile, &o)?,
        install_files(profile, options, with_mariadb)?,
    ))
}

pub fn install_bundle(
    profile: &XpanelOsProfile,
    options: &InstallOptions,
    with_mariadb: Option<bool>,
) -> Result<InstallBundle> {
    Ok(InstallBundle {
        actions: install_plan(profile, options, with_mariadb)?,
        files: install_files(profile, options, with_mariadb)?,
        warnings: install_warnings(profile, options, with_mariadb)?,
    })
}

pub fn php_install_plan(profile: &XpanelOsProfile, versions: &[String]) -> Result<Vec<HostAction>> {
    assert_profile(profile)?;
    let vs = assert_php_version_list(versions)?;
    if vs.is_empty() {
        return Ok(Vec::new());
    }
    let packages = unique_strings(collect_php_packages(profile, &vs)?);
    let mut actions = if profile.family == OsFamily::Debian {
        let mut a = debian_repos(profile, true)?;
        a.extend(apt_install_actions(profile, &packages)?);
        a
    } else {
        let mut a = rhel_repos(profile, true)?;
        a.extend(dnf_install_actions(profile, &packages, &[])?);
        a
    };
    actions.extend(distro_fpm_off(profile, &vs)?);
    Ok(actions)
}

pub fn release_features(p: &XpanelOsProfile) -> Result<Vec<ReleaseFeature>> {
    let el = p.family == OsFamily::Rhel;
    let mut out = vec![
        ReleaseFeature {
            id: "tools".to_string(),
            packages: p.bootstrap_packages.clone(),
            selected_by: Vec::new(),
            builds: Vec::new(),
            daemons_off: Vec::new(),
        },
        ReleaseFeature {
            id: "web-server".to_string(),
            packages: unique_strings(collect_role_packages(
                p,
                &[
                    PackageRole::Nginx,
                    PackageRole::Apache,
                    PackageRole::ApacheItk,
                    PackageRole::ApacheSuexec,
                    PackageRole::ApacheFcgi,
                ],
            )),
            selected_by: Vec::new(),
            builds: Vec::new(),
            daemons_off: Vec::new(),
        },
        ReleaseFeature {
            id: "core-services".to_string(),
            packages: unique_strings(collect_role_packages(
                p,
                &[
                    PackageRole::Postgresql,
                    PackageRole::Redis,
                    PackageRole::Sshd,
                    PackageRole::Nftables,
                    PackageRole::Quota,
                    PackageRole::Acme,
                ],
            )),
            selected_by: Vec::new(),
            builds: Vec::new(),
            daemons_off: Vec::new(),
        },
        ReleaseFeature {
            id: "web-stats".to_string(),
            packages: p.role_packages(PackageRole::WebStats).to_vec(),
            selected_by: Vec::new(),
            builds: if el {
                let mut b = vec![ReleaseSourceBuild {
                    id: "webalizer".to_string(),
                    path: "/usr/bin/webalizer".to_string(),
                }];
                if p.major >= 10 {
                    b.push(ReleaseSourceBuild {
                        id: "awstats".to_string(),
                        path: "/usr/share/awstats/wwwroot/cgi-bin/awstats.pl".to_string(),
                    });
                }
                b
            } else {
                Vec::new()
            },
            daemons_off: Vec::new(),
        },
        ReleaseFeature {
            id: "web-disk".to_string(),
            packages: p.role_packages(PackageRole::Webdav).to_vec(),
            selected_by: Vec::new(),
            builds: Vec::new(),
            daemons_off: str_vec(DISTRO_DAEMONS_OFF),
        },
        ReleaseFeature {
            id: "calendars".to_string(),
            packages: p.role_packages(PackageRole::Caldav).to_vec(),
            selected_by: Vec::new(),
            builds: Vec::new(),
            daemons_off: Vec::new(),
        },
        ReleaseFeature {
            id: "mariadb".to_string(),
            packages: p.role_packages(PackageRole::Mariadb).to_vec(),
            selected_by: p.role_packages(PackageRole::Mariadb).to_vec(),
            builds: Vec::new(),
            daemons_off: Vec::new(),
        },
        ReleaseFeature {
            id: "mail".to_string(),
            packages: unique_strings(collect_role_packages(
                p,
                &[
                    PackageRole::Postfix,
                    PackageRole::Opendkim,
                    PackageRole::Dovecot,
                ],
            )),
            selected_by: p
                .role_packages(PackageRole::Dovecot)
                .iter()
                .take(1)
                .cloned()
                .collect(),
            builds: if el {
                vec![ReleaseSourceBuild {
                    id: "fts-xapian".to_string(),
                    path: "/usr/lib64/dovecot/lib21_fts_xapian_plugin.so".to_string(),
                }]
            } else {
                Vec::new()
            },
            daemons_off: Vec::new(),
        },
        ReleaseFeature {
            id: "dns".to_string(),
            packages: p.role_packages(PackageRole::Powerdns).to_vec(),
            selected_by: p
                .role_packages(PackageRole::Powerdns)
                .iter()
                .take(1)
                .cloned()
                .collect(),
            builds: Vec::new(),
            daemons_off: Vec::new(),
        },
        ReleaseFeature {
            id: "ftp".to_string(),
            packages: p.role_packages(PackageRole::Ftp).to_vec(),
            selected_by: p
                .role_packages(PackageRole::Ftp)
                .iter()
                .take(1)
                .cloned()
                .collect(),
            builds: Vec::new(),
            daemons_off: Vec::new(),
        },
    ];
    if !p.role_packages(PackageRole::Modsecurity).is_empty() {
        out.push(ReleaseFeature {
            id: "modsecurity".to_string(),
            packages: p.role_packages(PackageRole::Modsecurity).to_vec(),
            selected_by: p
                .role_packages(PackageRole::Modsecurity)
                .iter()
                .take(1)
                .cloned()
                .collect(),
            builds: Vec::new(),
            daemons_off: Vec::new(),
        });
    }
    if php_from_sury(p) {
        out.push(ReleaseFeature {
            id: "package-sources".to_string(),
            packages: Vec::new(),
            selected_by: Vec::new(),
            builds: vec![ReleaseSourceBuild {
                id: PHP_REPOSITORY_BUILD.to_string(),
                path: "/etc/apt/sources.list.d/php.sources".to_string(),
            }],
            daemons_off: Vec::new(),
        });
    }
    for &version in p.php_versions() {
        let pkgs = p.php_packages(version)?;
        let selected_by = pkgs.iter().take(1).cloned().collect();
        out.push(ReleaseFeature {
            id: format!("php-{version}"),
            packages: pkgs,
            selected_by,
            builds: Vec::new(),
            daemons_off: Vec::new(),
        });
    }
    Ok(out)
}

pub fn acme_traverse_acl_argv(nginx_user: &str) -> Result<Vec<String>> {
    let user = assert_system_user(nginx_user, "nginx user")?;
    Ok(vec![
        "/usr/bin/setfacl".to_string(),
        "-m".to_string(),
        format!("u:{user}:x"),
        ACME_PARENT.to_string(),
    ])
}

/// The argv that asks, as `user`, whether every check (`-r`, `-w`, `-x`) holds on `path`. The shell's
/// own `test` asks the kernel, ACLs included; rust-coreutils' `/usr/bin/test` (Ubuntu 26.04) reads the
/// mode bits only and refuses what an ACL grants.
pub fn access_probe_argv(user: &str, checks: &[&str], path: &str) -> Result<Vec<String>> {
    let user = assert_system_user(user, "probe user")?;
    if checks.is_empty() || checks.iter().any(|c| !matches!(*c, "-r" | "-w" | "-x")) {
        return Err(XpanelError::new(
            ErrorCode::Validation,
            format!("access checks must be -r, -w or -x: {checks:?}"),
        ));
    }
    let script = checks
        .iter()
        .map(|c| format!("test {c} \"$1\""))
        .collect::<Vec<_>>()
        .join(" && ");
    Ok([
        "/usr/sbin/runuser",
        "-u",
        user,
        "--",
        "/bin/sh",
        "-c",
        &script,
        "sh",
        path,
    ]
    .map(str::to_string)
    .to_vec())
}

pub fn acme_traverse_probe_argv(nginx_user: &str) -> Result<Vec<Vec<String>>> {
    Ok(vec![
        access_probe_argv(nginx_user, &["-x"], ACME_PARENT)?,
        access_probe_argv(nginx_user, &["-x", "-r"], ACME_DIR)?,
    ])
}

pub fn acme_dir_action() -> HostAction {
    HostAction::EnsureDir {
        path: ACME_DIR.to_string(),
        mode: 0o755,
        owner: "root".to_string(),
        group: "root".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The modules a `.htaccess` can use that each source turns on by itself, as read on
    /// 2026-12-28: cPanel's build of Apache with its default profile, Debian's package with what
    /// HestiaCP's installer adds, Plesk's and DirectAdmin's manuals (which name a part), aaPanel's
    /// build and Enterprise Linux's package. LiteSpeed, below CyberPanel, reads rewrite rules only.
    const HTACCESS_MODULES: [(&str, &str); 7] = [
        (
            "cPanel",
            "access_compat actions alias auth_basic authn_core authn_file authz_core \
             authz_groupfile authz_host authz_user autoindex deflate dir expires filter headers \
             include mime negotiation rewrite setenvif",
        ),
        (
            "HestiaCP",
            "access_compat actions alias auth_basic authn_core authn_file authz_core authz_host \
             authz_user autoindex deflate dir env filter headers mime negotiation rewrite setenvif",
        ),
        (
            "Plesk",
            "access_compat actions alias auth_basic auth_digest authn_anon authn_file authz_host \
             authz_user env mime",
        ),
        ("DirectAdmin", "deflate expires"),
        ("CyberPanel", "rewrite"),
        (
            "aaPanel",
            "access_compat alias auth_basic authn_core authn_file authz_core authz_groupfile \
             authz_host authz_user autoindex deflate dir env expires filter headers mime rewrite \
             setenvif",
        ),
        (
            "Enterprise Linux",
            "access_compat actions alias auth_basic auth_digest authn_anon authn_core authn_dbm \
             authn_file authz_core authz_dbm authz_groupfile authz_host authz_owner authz_user \
             autoindex brotli deflate dir env expires filter headers include mime negotiation \
             rewrite setenvif substitute",
        ),
    ];

    #[test]
    fn what_a_htaccess_could_use_on_another_panel_is_on_here() {
        let profile = profile_for_raw("ID=ubuntu\nVERSION_ID=\"24.04\"\n").unwrap();
        let actions = apache_module_actions(&profile).unwrap();
        let HostAction::Exec { argv: enabled, .. } = &actions[0] else {
            panic!("no a2enmod: {actions:?}");
        };
        for (panel, modules) in HTACCESS_MODULES {
            for module in modules.split_whitespace() {
                assert!(enabled.iter().any(|m| m == module), "{panel}: {module}");
            }
        }
        // Off: pages about the whole server, writing over HTTP, code in the server's own process,
        // a proxy to any address, and what only the server's own files can set up.
        for module in [
            "status",
            "info",
            "dav",
            "lua",
            "proxy_http",
            "userdir",
            "ext_filter",
            "speling",
        ] {
            assert!(!enabled.iter().any(|m| m == module), "{module}");
        }
    }

    #[test]
    fn an_install_enables_nginx_and_leaves_apache_to_the_first_generation() {
        for system in [
            "ID=debian\nVERSION_ID=\"13\"\n",
            "ID=almalinux\nVERSION_ID=\"9.6\"\n",
        ] {
            let profile = profile_for_raw(system).unwrap();
            let options = InstallOptions {
                engine: Engine::Apache,
                php_versions: vec!["8.3".to_owned()],
                with_mail: true,
                with_dns: true,
                with_ftp: true,
                apache_mpm: None,
                with_mod_security: None,
            };
            let plan = format!(
                "{:?}",
                install_plan(&profile, &options, Some(true)).unwrap()
            );
            let enabled = |role| {
                let unit = profile.service_unit(role);
                plan.contains(&format!(
                    "{:?}",
                    systemd_action(SystemdVerb::Enable, unit).unwrap()
                ))
            };
            assert!(enabled(ServiceRole::Nginx), "{system}");
            assert!(!enabled(ServiceRole::Apache), "{system}");
        }
    }

    #[test]
    fn packages_carry_the_name_they_have_once_installed() {
        for (version, zlib, other) in [
            ("9.6", "zlib-devel", "zlib-ng-compat-devel"),
            ("10.1", "zlib-ng-compat-devel", "zlib-devel"),
        ] {
            let system = format!("ID=almalinux\nVERSION_ID=\"{version}\"\n");
            let profile = profile_for_raw(&system).unwrap();
            let names = &profile.packages[&PackageRole::WebStats];
            assert!(names.iter().any(|n| n == zlib), "{version}: {names:?}");
            assert!(!names.iter().any(|n| n == other), "{version}: {names:?}");
        }
    }
}
