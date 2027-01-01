//! Domain and configuration contracts for OS profiles, installers, and service renderers.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use xpanel_core::{
    ApacheMpm, DomainKind, Engine, FpmMode, Id, Limit, OsFamily, PhpHandler, SiteType,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PackageManager {
    Apt,
    Dnf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ServiceRole {
    Nginx,
    Apache,
    Openlitespeed,
    Mariadb,
    Postgresql,
    Postfix,
    Dovecot,
    Opendkim,
    Powerdns,
    Redis,
    Ftp,
    Sshd,
    Nftables,
}

impl ServiceRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Nginx => "nginx",
            Self::Apache => "apache",
            Self::Openlitespeed => "openlitespeed",
            Self::Mariadb => "mariadb",
            Self::Postgresql => "postgresql",
            Self::Postfix => "postfix",
            Self::Dovecot => "dovecot",
            Self::Opendkim => "opendkim",
            Self::Powerdns => "powerdns",
            Self::Redis => "redis",
            Self::Ftp => "ftp",
            Self::Sshd => "sshd",
            Self::Nftables => "nftables",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PackageRole {
    Nginx,
    Apache,
    Openlitespeed,
    Mariadb,
    Postgresql,
    Postfix,
    Dovecot,
    Opendkim,
    Powerdns,
    Redis,
    Ftp,
    Sshd,
    Nftables,
    ApacheItk,
    ApacheSuexec,
    ApacheFcgi,
    Quota,
    Modsecurity,
    WebStats,
    Webdav,
    Caldav,
}

impl From<ServiceRole> for PackageRole {
    fn from(r: ServiceRole) -> Self {
        match r {
            ServiceRole::Nginx => Self::Nginx,
            ServiceRole::Apache => Self::Apache,
            ServiceRole::Openlitespeed => Self::Openlitespeed,
            ServiceRole::Mariadb => Self::Mariadb,
            ServiceRole::Postgresql => Self::Postgresql,
            ServiceRole::Postfix => Self::Postfix,
            ServiceRole::Dovecot => Self::Dovecot,
            ServiceRole::Opendkim => Self::Opendkim,
            ServiceRole::Powerdns => Self::Powerdns,
            ServiceRole::Redis => Self::Redis,
            ServiceRole::Ftp => Self::Ftp,
            ServiceRole::Sshd => Self::Sshd,
            ServiceRole::Nftables => Self::Nftables,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OsPaths {
    pub apache_root: String,
    pub apache_vhost_dir: String,
    pub apache_modules_conf: String,
    pub apache_user: String,
    pub apache_ctl: String,
    pub nginx_root: String,
    pub nginx_vhost_dir: String,
    pub nginx_user: String,
    pub ols_root: String,
    pub suexec_docroot: String,
    pub systemd_dir: String,
    pub nftables_conf: String,
    pub sshd_config: String,
    pub powerdns_conf: String,
    pub postfix_dir: String,
    pub dovecot_dir: String,
    pub apache_main_conf: String,
    pub apache_ports_conf: String,
    pub apache_ssl_conf: Option<String>,
    pub apache_welcome_conf: Option<String>,
    pub apache_userdir_conf: Option<String>,
    pub apache_sites_available_dir: Option<String>,
    pub apache_log_dir: String,
    pub nginx_log_dir: String,
    pub suexec_config_file: Option<String>,
    pub sshd_config_dir: String,
    pub powerdns_conf_dir: String,
    pub postgresql_data_dir: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OsBinaries {
    pub env: String,
    pub systemctl: String,
    pub nginx: String,
    pub apt_get: Option<String>,
    pub add_apt_repository: Option<String>,
    pub a2enmod: Option<String>,
    pub a2dismod: Option<String>,
    pub a2disconf: Option<String>,
    pub a2dissite: Option<String>,
    pub adduser: Option<String>,
    pub dnf: Option<String>,
    pub postgresql_setup: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SystemdVerb {
    Start,
    Stop,
    Restart,
    Reload,
    Enable,
    Disable,
    #[serde(rename = "reset-failed")]
    ResetFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SqlEngine {
    Mariadb,
    Postgresql,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum HostAction {
    EnsureGroup {
        name: String,
        gid: u32,
    },
    EnsureUser {
        name: String,
        uid: u32,
        gid: u32,
        home: String,
        shell: String,
    },
    DeleteUser {
        name: String,
    },
    EnsureDir {
        path: String,
        mode: u32,
        owner: String,
        group: String,
    },
    RemovePath {
        path: String,
    },
    #[serde(rename_all = "camelCase")]
    SiteQuota {
        path: String,
        project_id: u32,
        limit_mb: u64,
    },
    SystemdDaemonReload,
    Systemd {
        verb: SystemdVerb,
        unit: String,
    },
    SystemdSetProperty {
        unit: String,
        properties: BTreeMap<String, String>,
    },
    #[serde(rename_all = "camelCase")]
    Exec {
        argv: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run_as_user: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        creates: Option<String>,
    },
    Sql {
        engine: SqlEngine,
        statements: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigTest {
    pub name: String,
    pub argv: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedInstallOptions {
    pub engine: Engine,
    pub php_versions: Vec<String>,
    pub with_mail: bool,
    pub with_dns: bool,
    pub with_ftp: bool,
    pub apache_mpm: ApacheMpm,
    pub with_mod_security: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub with_mariadb: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SupportedOsEntry {
    pub id: crate::SupportedOsId,
    pub name: String,
    pub versions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseSourceBuild {
    pub id: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseFeature {
    pub id: String,
    pub packages: Vec<String>,
    pub selected_by: Vec<String>,
    pub builds: Vec<ReleaseSourceBuild>,
    pub daemons_off: Vec<String>,
}

/// The settings syntax of the Dovecot a system ships, as `XpanelOsProfile::dovecot_syntax`
/// gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DovecotSyntax {
    /// Dovecot 2.3: `driver` and `args` in unnamed `passdb` and `userdb` blocks, `%Lu`
    /// variables, and plugin settings inside `plugin {}`.
    Unnamed,
    /// Dovecot 2.4: named `passdb`, `userdb`, `sieve_script` and `quota` blocks,
    /// `%{user | lower}` variables, and plugin settings at the top level.
    Named,
}

/// Complete OS profile matching `XpanelOsProfile` from `packages/os/src/types.ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct XpanelOsProfile {
    pub family: OsFamily,
    pub id: crate::SupportedOsId,
    pub version_id: String,
    pub major: u16,
    pub codename: String,
    pub package_manager: PackageManager,
    pub bootstrap_packages: Vec<String>,
    pub extra_system_users: Vec<String>,
    pub packages: BTreeMap<PackageRole, Vec<String>>,
    pub services: BTreeMap<ServiceRole, String>,
    pub php_fpm_socket_dir: String,
    pub ssh_socket_unit: Option<String>,
    pub paths: OsPaths,
    pub bin: OsBinaries,
}

// ---- Web / Edge / Domain / Server settings ------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HostHeaderMode {
    Client,
    Upstream,
    /// Any other saved word: the record loads, and `assert_proxy_options` refuses it.
    #[serde(untagged)]
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyHeader {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyOptions {
    pub websocket: bool,
    pub host_header: HostHeaderMode,
    #[serde(default)]
    pub headers: Vec<ProxyHeader>,
}

impl Default for ProxyOptions {
    fn default() -> Self {
        Self {
            websocket: true,
            host_header: HostHeaderMode::Client,
            headers: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FpmSettings {
    pub mode: FpmMode,
    pub max_children: u32,
    pub start_servers: u32,
    pub min_spare_servers: u32,
    pub max_spare_servers: u32,
    pub max_requests: u32,
    pub process_idle_timeout_sec: u32,
}

impl Default for FpmSettings {
    fn default() -> Self {
        Self {
            mode: FpmMode::Ondemand,
            max_children: 4,
            start_servers: 2,
            min_spare_servers: 1,
            max_spare_servers: 3,
            max_requests: 500,
            process_idle_timeout_sec: 10,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhpSettings {
    pub version: String,
    pub handler: PhpHandler,
    pub fpm: FpmSettings,
    #[serde(default)]
    pub ini: BTreeMap<String, String>,
    /// PHP functions this site may not call beside those the server disables for every site: its old
    /// server kept them from it. An administrator frees one for the account.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_functions: Vec<String>,
    /// A page that runs longer than this many seconds is named in the slow log; none is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slow_log_seconds: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DomainRedirect {
    /// A whole URL, or `//host/path`, which keeps the http or https the visitor came with.
    pub to: String,
    pub code: u16,
    /// The path and query of the request are added to `to`, as `Redirect` and
    /// `return … $request_uri` add them; otherwise every request goes to `to` itself.
    #[serde(default)]
    pub keep_path: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteDenyRule {
    pub name: String,
    pub directory: String,
    pub extensions: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteTraffic {
    pub site_connections: Option<u64>,
    pub ip_connections: Option<u64>,
    pub rate_kb_per_connection: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteExpiryReminder {
    pub address: String,
    pub days: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_directory: Option<String>,
    /// PHP opens files only in the site's folder and the account's temporary folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_basedir: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visitor_log_off: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny_rules: Option<Vec<SiteDenyRule>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traffic: Option<SiteTraffic>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_by_owner: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expiry_reminder: Option<SiteExpiryReminder>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// PHP reads its document root with `/` at the end, as on the server the site came from. Only
    /// a conversion or a move sets it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_root_slash: Option<bool>,
}

/// What a site adds to its answers, and the pages it never answers from the cache.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SiteResponses {
    pub custom_headers: BTreeMap<String, String>,
    pub cache_bypass_paths: Vec<String>,
}

/// The folder a site serves: its run directory inside the document root, or the document root when
/// it has none. The document root stays the project's folder for Composer, staging, backups and
/// the disk limit.
pub fn served_folder(doc_root: &str, site: Option<&SiteOptions>) -> String {
    match site.and_then(|s| s.run_directory.as_deref()) {
        Some(run) => format!("{}/{run}", doc_root.trim_end_matches('/')),
        None => doc_root.to_owned(),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountEdgePolicyExt {
    #[serde(default)]
    pub deny: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_epoch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moved_to: Option<String>,
    /// The account is the copy a live transfer makes, closed until the switch.
    #[serde(default)]
    pub arriving: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Domain {
    pub id: Id,
    pub account_id: Id,
    pub name: String,
    pub kind: DomainKind,
    pub parent_id: Option<Id>,
    pub doc_root: String,
    pub site_type: SiteType,
    pub upstream: Option<String>,
    pub redirect: Option<DomainRedirect>,
    pub php: PhpSettings,
    pub wildcard: bool,
    /// The folder `*.<name>` serves, when it is not the site's own; only with `wildcard`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wildcard_doc_root: Option<String>,
    pub certificate_id: Option<Id>,
    pub suspended: bool,
    pub expires_at: Option<String>,
    pub path_quota_mb: Limit,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_files: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipv4: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipv6: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<ProxyOptions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force_https: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<SiteOptions>,
}

/// Extended account metadata needed by edge/bandwidth/probe renderers alongside `xpanel_core::Account`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountRenderExt {
    #[serde(flatten)]
    pub account: xpanel_core::Account,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bandwidth_limited_month: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_ips: Vec<String>,
}

impl From<xpanel_core::Account> for AccountRenderExt {
    fn from(account: xpanel_core::Account) -> Self {
        Self {
            account,
            bandwidth_limited_month: None,
            extra_ips: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CertificateSource {
    Acme,
    Upload,
    SelfSigned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AcmeChallengeType {
    #[serde(rename = "http-01")]
    Http01,
    #[serde(rename = "dns-01")]
    Dns01,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Certificate {
    pub id: Id,
    pub account_id: Option<Id>,
    pub names: Vec<String>,
    pub source: CertificateSource,
    pub challenge: Option<AcmeChallengeType>,
    pub not_after: String,
    pub auto_renew: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DefaultSiteResponse {
    Reject,
    Redirect,
    Site,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DefaultSitePolicy {
    pub response: DefaultSiteResponse,
    pub redirect_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    pub refuse_https: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TlsProtocol {
    #[serde(rename = "TLSv1.2")]
    TlsV1_2,
    #[serde(rename = "TLSv1.3")]
    TlsV1_3,
}

impl TlsProtocol {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TlsV1_2 => "TLSv1.2",
            Self::TlsV1_3 => "TLSv1.3",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GzipSettings {
    pub enabled: bool,
    pub level: u8,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebIncludes {
    pub apache_pre_main: String,
    pub apache_pre_vhost: String,
    pub apache_post_vhost: String,
    pub nginx_http: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerWebSettings {
    pub timeout_sec: u64,
    /// The largest upload to a site, in MiB: nginx, the web engine behind it and every PHP pool
    /// take it from here.
    pub client_max_body_mb: u64,
    pub tls_protocols: Vec<TlsProtocol>,
    pub tls_ciphers: String,
    pub gzip: GzipSettings,
    pub directory_index: Vec<String>,
    pub rlimit_mem_mb: Option<u64>,
    pub rlimit_cpu_sec: Option<u64>,
    pub includes: WebIncludes,
}

impl Default for ServerWebSettings {
    fn default() -> Self {
        Self {
            timeout_sec: 300,
            client_max_body_mb: 128,
            tls_protocols: vec![TlsProtocol::TlsV1_2, TlsProtocol::TlsV1_3],
            tls_ciphers: "HIGH:!aNULL:!MD5".to_string(),
            gzip: GzipSettings {
                enabled: true,
                level: 1,
            },
            directory_index: vec![
                "index.php".to_string(),
                "index.html".to_string(),
                "index.htm".to_string(),
            ],
            rlimit_mem_mb: None,
            rlimit_cpu_sec: None,
            includes: WebIncludes::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum WorkerProcesses {
    Auto(String),
    Count(u32),
}

impl std::fmt::Display for WorkerProcesses {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Auto(s) => f.write_str(s),
            Self::Count(n) => write!(f, "{n}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NginxWorkers {
    pub worker_processes: WorkerProcesses,
    pub worker_connections: u32,
    pub worker_rlimit_nofile: u32,
    pub multi_accept: bool,
    pub keepalive_timeout_sec: u32,
}

impl Default for NginxWorkers {
    fn default() -> Self {
        Self {
            worker_processes: WorkerProcesses::Auto("auto".to_string()),
            worker_connections: 2048,
            worker_rlimit_nofile: 8192,
            multi_accept: true,
            keepalive_timeout_sec: 30,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApacheWorkers {
    pub start_servers: u32,
    pub min_spare_servers: u32,
    pub max_spare_servers: u32,
    pub max_request_workers: u32,
    pub max_connections_per_child: u32,
    pub server_limit: u32,
}

impl Default for ApacheWorkers {
    fn default() -> Self {
        Self {
            start_servers: 5,
            min_spare_servers: 2,
            max_spare_servers: 10,
            max_request_workers: 50,
            max_connections_per_child: 1000,
            server_limit: 50,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NginxHttp2Style {
    Listen,
    Directive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ModsecurityRuleEngine {
    On,
    DetectionOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VendorRuleFile {
    pub vendor: String,
    /// The archive the file came from.
    pub archive_sha256: String,
    pub file: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModsecuritySettings {
    pub engine_conf: String,
    /// The files of the OWASP rules in use, in load order; none leaves their setup out too.
    pub owasp_files: Vec<String>,
    pub rule_engine: ModsecurityRuleEngine,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vendor_files: Option<Vec<VendorRuleFile>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_rules: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WafGlobalPolicy {
    #[serde(default)]
    pub deny_ips: Vec<String>,
    #[serde(default)]
    pub deny_paths: Vec<String>,
    #[serde(default)]
    pub deny_user_agents: Vec<String>,
    #[serde(default)]
    pub trusted_ips: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny_status: Option<u16>,
    /// Requests of one visitor in a minute to the sign-in pages of all sites together.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in_per_minute: Option<u32>,
    /// Connections that send or take their data drop by drop are closed.
    #[serde(default)]
    pub close_slow: bool,
    /// The server is under attack and visitors prove they use a browser first.
    #[serde(default)]
    pub check_visitors: bool,
    /// The networks of the delivery service in front of the sites, whose word for the visitor's
    /// address counts.
    #[serde(default)]
    pub fronts: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RatePer {
    Second,
    Minute,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WafRateLimit {
    pub requests: u32,
    pub per: RatePer,
    pub burst: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nodelay: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WafSitePolicy {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub deny_ips: Vec<String>,
    #[serde(default)]
    pub deny_paths: Vec<String>,
    #[serde(default)]
    pub deny_user_agents: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit: Option<WafRateLimit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conn_limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modsecurity: Option<bool>,
    /// How the attack rules act on this site; `None` follows the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<SiteRules>,
    /// The rules the site does without.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rule_exceptions: Vec<RuleException>,
    /// Visitors of this site are not asked for a browser while the server is under attack.
    #[serde(default)]
    pub open_to_programs: bool,
    /// The sensor of the site holds visitors off it.
    #[serde(default)]
    pub holds_visitors: bool,
    /// Browsers keep the cookies of the site from scripts and from the plain connection.
    #[serde(default)]
    pub guard_cookies: bool,
    /// The crawlers of [`crate::ai_crawlers`] get no page of the site.
    #[serde(default)]
    pub blocks_ai_crawlers: bool,
    /// Only requests that come through the networks in front of the server are answered.
    #[serde(default)]
    pub only_through_front: bool,
}

/// A rule left out on one path, or for one part of the request as the rules name it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleException {
    pub rule: u32,
    pub path: Option<String>,
    pub field: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SiteRules {
    /// Written down, never stopped.
    Watch,
    Stop,
    /// Stopped, by the rules that are wrong more often too.
    Strict,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EdgeExtras {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modsecurity: Option<ModsecuritySettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waf: Option<WafGlobalPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trusted_proxies: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub real_ip_header: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_cache_max_mb: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipv6: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http2: Option<NginxHttp2Style>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssl_reject_handshake: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nginx_module_includes: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolvers: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhpFunctionException {
    pub account: String,
    pub functions: Vec<String>,
    pub reason: String,
    pub granted_at: String,
    pub granted_by: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PassivePorts {
    pub min: u16,
    pub max: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerFtpSettings {
    pub enabled: bool,
    pub tls: String,
    pub tls_cipher_suite: String,
    pub anonymous: bool,
    pub anonymous_uploads: bool,
    pub max_idle_minutes: u64,
    pub max_connections: u64,
    pub max_connections_per_ip: u64,
    pub passive_ports: PassivePorts,
    pub broken_clients: bool,
    pub listing_limit: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellJailException {
    pub username: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellJailPolicy {
    pub private_tmp: bool,
    pub hidden_homes: bool,
    pub system_view: bool,
    pub exceptions: Vec<ShellJailException>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerSshSettings {
    pub password_auth: bool,
    pub pubkey_auth: bool,
    pub root_login: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_port: Option<u16>,
    pub login_alarm: bool,
    pub jail: ShellJailPolicy,
}

/// Kernel, journal and OPcache values xPanel renders on the host. An unset value keeps the system's own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct HostTuning {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub swappiness: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub somaxconn: Option<u64>,
    #[serde(
        with = "xpanel_core::exact_integer",
        skip_serializing_if = "Option::is_none"
    )]
    pub file_max: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub journal_max_use_mib: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opcache_memory_mib: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opcache_files: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerSettings {
    pub hostname: String,
    pub nameservers: Vec<String>,
    pub admin_email: String,
    pub engine: Engine,
    pub apache_mpm: ApacheMpm,
    pub panel_port: u16,
    pub ssh_port: u16,
    pub nginx: NginxWorkers,
    pub apache: ApacheWorkers,
    pub backend_port: u16,
    pub backend_tls_port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_site: Option<DefaultSitePolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_php_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub php_function_exceptions: Option<Vec<PhpFunctionException>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub php_ini: Option<BTreeMap<String, BTreeMap<String, String>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub php_pool_defaults: Option<FpmSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web: Option<ServerWebSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ftp: Option<ServerFtpSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh: Option<ServerSshSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_ttl: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_tuning: Option<HostTuning>,
}

// ---- Firewall ----------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FirewallAction {
    Accept,
    Drop,
    Reject,
}

impl FirewallAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Accept => "accept",
            Self::Drop => "drop",
            Self::Reject => "reject",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FirewallRuleKind {
    Port,
    Ip,
    Forward,
    Icmp,
    PrefixList,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FirewallProtocol {
    Tcp,
    Udp,
    Both,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FirewallRule {
    pub id: Id,
    pub kind: FirewallRuleKind,
    pub action: FirewallAction,
    pub protocol: Option<FirewallProtocol>,
    pub port: Option<String>,
    pub source: Option<String>,
    pub forward_to: Option<String>,
    pub list: Option<String>,
    pub comment: String,
    pub enabled: bool,
}

// ---- Account Ref (for mail/ftp/systemd) --------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountRef {
    pub username: String,
    pub uid: u32,
    pub gid: u32,
    pub home: String,
}

impl From<&xpanel_core::Account> for AccountRef {
    fn from(a: &xpanel_core::Account) -> Self {
        Self {
            username: a.username.clone(),
            uid: a.uid,
            gid: a.gid,
            home: a.home.clone(),
        }
    }
}

// ---- DNS / PowerDNS / BIND ---------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum ZoneRecordType {
    Soa,
    Ns,
    A,
    Aaaa,
    Cname,
    Mx,
    Txt,
    Srv,
    Caa,
    Ptr,
    Ds,
    Tlsa,
    Sshfp,
    Naptr,
}

impl ZoneRecordType {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Soa => "SOA",
            Self::Ns => "NS",
            Self::A => "A",
            Self::Aaaa => "AAAA",
            Self::Cname => "CNAME",
            Self::Mx => "MX",
            Self::Txt => "TXT",
            Self::Srv => "SRV",
            Self::Caa => "CAA",
            Self::Ptr => "PTR",
            Self::Ds => "DS",
            Self::Tlsa => "TLSA",
            Self::Sshfp => "SSHFP",
            Self::Naptr => "NAPTR",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_uppercase().as_str() {
            "SOA" => Some(Self::Soa),
            "NS" => Some(Self::Ns),
            "A" => Some(Self::A),
            "AAAA" => Some(Self::Aaaa),
            "CNAME" => Some(Self::Cname),
            "MX" => Some(Self::Mx),
            "TXT" => Some(Self::Txt),
            "SRV" => Some(Self::Srv),
            "CAA" => Some(Self::Caa),
            "PTR" => Some(Self::Ptr),
            "DS" => Some(Self::Ds),
            "TLSA" => Some(Self::Tlsa),
            "SSHFP" => Some(Self::Sshfp),
            "NAPTR" => Some(Self::Naptr),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoneRecord {
    pub zone: String,
    pub name: String,
    #[serde(rename = "type")]
    pub record_type: ZoneRecordType,
    pub ttl: u32,
    pub content: String,
    pub priority: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordInput {
    pub zone: String,
    pub name: String,
    #[serde(rename = "type")]
    pub record_type: String,
    pub ttl: u32,
    pub content: String,
    #[serde(default)]
    pub priority: Option<u16>,
}

// ---- Validation status helper ------------------------------------------------------------------
