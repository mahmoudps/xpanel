//! Shared domain models, database ports, and live event contracts for `xpanel-agent`.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use xpanel_core::{
    Account, AccountStatus, ApacheMpm, DomainKind, Engine, Id, Limit, PhpHandler, PlanCaps,
    ResourceLimits, Result, SiteType,
};
use xpanel_db::{AuditFileRecord, NewAuditEntry};
use xpanel_state::GenerationStatus;
use xpanel_state::types::{GenerationIdentity, PartialPlanCaps};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub fn now_iso_utc() -> String {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_string())
}

pub fn now_iso_millis_utc() -> String {
    let dt = OffsetDateTime::now_utc();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        dt.year(),
        dt.month() as u8,
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second(),
        dt.millisecond()
    )
}

pub fn now_compact_stamp() -> String {
    let dt = OffsetDateTime::now_utc();
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        dt.year(),
        dt.month() as u8,
        dt.day(),
        dt.hour(),
        dt.minute(),
        dt.second()
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrincipalRecord {
    pub id: Id,
    pub username: String,
    pub kind: String,
    #[serde(default)]
    pub account_id: Option<Id>,
    #[serde(default)]
    pub disabled: bool,
}

impl PrincipalRecord {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResellerRecord {
    pub id: Id,
    pub username: String,
    #[serde(default)]
    pub contact_email: Option<String>,
    #[serde(default)]
    pub acl: Vec<String>,
    #[serde(default)]
    pub allow_overselling: bool,
    #[serde(default)]
    pub limits: Option<serde_json::Value>,
    #[serde(default)]
    pub suspended: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanRecord {
    pub id: Id,
    pub name: String,
    /// The reseller that owns it; none for root's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_id: Option<Id>,
    pub feature_list_id: Id,
    pub resources: ResourceLimits,
    pub caps: PlanCaps,
    #[serde(default)]
    pub enforce_bandwidth: bool,
    #[serde(default)]
    pub shell: Option<xpanel_core::ShellAccess>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeatureListRecord {
    pub id: Id,
    pub name: String,
    /// The reseller that owns it; none for root's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_id: Option<Id>,
    #[serde(default)]
    pub disabled: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DomainPhpConfig {
    pub handler: PhpHandler,
    pub version: String,
    #[serde(default)]
    pub fpm: xpanel_os::FpmSettings,
    #[serde(default)]
    pub ini: BTreeMap<String, String>,
    /// PHP functions this site may not call beside those the server disables for every site.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_functions: Vec<String>,
    /// A page that runs longer than this many seconds is named in the slow log; none is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slow_log_seconds: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DomainRecord {
    pub id: Id,
    pub account_id: Id,
    pub name: String,
    pub kind: DomainKind,
    #[serde(default)]
    pub parent_id: Option<Id>,
    pub doc_root: String,
    pub site_type: SiteType,
    #[serde(default)]
    pub upstream: Option<String>,
    #[serde(default)]
    pub redirect: Option<xpanel_os::types::DomainRedirect>,
    #[serde(default)]
    pub php: Option<DomainPhpConfig>,
    #[serde(default)]
    pub wildcard: bool,
    #[serde(default)]
    pub wildcard_doc_root: Option<String>,
    #[serde(default)]
    pub certificate_id: Option<Id>,
    #[serde(default)]
    pub suspended: bool,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub path_quota_mb: Option<Limit>,
    #[serde(default)]
    pub index_files: Option<Vec<String>>,
    #[serde(default)]
    pub ipv4: Option<String>,
    #[serde(default)]
    pub ipv6: Option<String>,
    #[serde(default)]
    pub proxy: Option<xpanel_os::ProxyOptions>,
    #[serde(default)]
    pub force_https: Option<bool>,
    #[serde(default)]
    pub site: Option<xpanel_os::SiteOptions>,
}

impl DomainRecord {
    /// The folder the site's visitors reach; a wildcard's own folder is not part of it.
    pub fn served_folder(&self) -> String {
        xpanel_os::types::served_folder(&self.doc_root, self.site.as_ref())
    }

    /// The site's document root, then the folder its wildcard has of its own.
    pub fn doc_roots(&self) -> impl Iterator<Item = &String> {
        std::iter::once(&self.doc_root).chain(&self.wildcard_doc_root)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceCapabilities {
    #[serde(default)]
    pub email: bool,
    #[serde(default)]
    pub ftp: bool,
    #[serde(default)]
    pub webdisk: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceUserRecord {
    pub id: Id,
    pub account_id: Id,
    pub login: String,
    #[serde(default)]
    pub local_part: Option<String>,
    #[serde(default)]
    pub domain_id: Option<Id>,
    #[serde(default)]
    pub services: ServiceCapabilities,
    #[serde(default, alias = "mailboxQuotaMb")]
    pub mail_quota_mb: Option<Limit>,
    #[serde(default)]
    pub ftp_dir: Option<String>,
    #[serde(default)]
    pub webdisk_read_only: Option<bool>,
    /// The second name the login has for FTP.
    #[serde(default)]
    pub ftp_login: Option<String>,
    #[serde(default)]
    pub password_hash: Option<String>,
    #[serde(default)]
    pub mail_access: xpanel_state::MailAccess,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseRecord {
    pub id: Id,
    pub account_id: Id,
    pub name: String,
    pub engine: String,
    #[serde(default)]
    pub trashed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_schedule: Option<xpanel_state::SnapshotSchedule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseGrantEntry {
    pub database_id: Id,
    #[serde(default)]
    pub privileges: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseUserRecord {
    pub id: Id,
    pub account_id: Id,
    pub name: String,
    #[serde(default)]
    pub engine: String,
    #[serde(default)]
    pub auth_plugin: Option<String>,
    #[serde(default)]
    pub auth_string: Option<String>,
    #[serde(default)]
    pub grants: Vec<DatabaseGrantEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DnsRecordEntry {
    #[serde(default)]
    pub id: Option<Id>,
    pub name: String,
    #[serde(rename = "type")]
    pub record_type: String,
    pub content: String,
    #[serde(default = "default_ttl")]
    pub ttl: u32,
    #[serde(default)]
    pub priority: Option<u16>,
}

const fn default_ttl() -> u32 {
    3600
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DnsZoneRecord {
    pub id: Id,
    #[serde(default)]
    pub account_id: Option<Id>,
    pub name: String,
    #[serde(default)]
    pub serial: u64,
    #[serde(default)]
    pub records: Vec<DnsRecordEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CertificateRecord {
    pub id: Id,
    #[serde(default)]
    pub account_id: Option<Id>,
    pub names: Vec<String>,
    #[serde(default)]
    pub source: Option<xpanel_os::CertificateSource>,
    #[serde(default)]
    pub challenge: Option<xpanel_os::AcmeChallengeType>,
    pub not_after: String,
    #[serde(default)]
    pub auto_renew: Option<bool>,
    #[serde(default)]
    pub cert_path: Option<String>,
    #[serde(default)]
    pub key_path: Option<String>,
    #[serde(default)]
    pub fingerprint_sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CronJobRecord {
    pub id: Id,
    pub account_id: Id,
    pub schedule: String,
    pub command: String,
    #[serde(default)]
    pub comment: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub max_runtime_sec: Option<u64>,
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhpFunctionException {
    pub account: String,
    pub functions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerSettingsRecord {
    pub hostname: String,
    #[serde(default)]
    pub nameservers: Vec<String>,
    #[serde(default)]
    pub admin_email: Option<String>,
    pub engine: Engine,
    pub apache_mpm: ApacheMpm,
    #[serde(default = "default_panel_port")]
    pub panel_port: u16,
    #[serde(default = "default_ssh_port")]
    pub ssh_port: u16,
    #[serde(default)]
    pub nginx: Option<xpanel_os::NginxWorkers>,
    #[serde(default)]
    pub apache: Option<xpanel_os::ApacheWorkers>,
    #[serde(default = "default_backend_port")]
    pub backend_port: u16,
    #[serde(default = "default_backend_tls_port")]
    pub backend_tls_port: u16,
    #[serde(default)]
    pub default_site: Option<xpanel_os::DefaultSitePolicy>,
    #[serde(default)]
    pub default_php_version: Option<String>,
    #[serde(default)]
    pub php_function_exceptions: Vec<PhpFunctionException>,
    #[serde(default)]
    pub php_ini: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default)]
    pub php_pool_defaults: Option<xpanel_os::FpmSettings>,
    #[serde(default)]
    pub web: Option<xpanel_os::ServerWebSettings>,
    #[serde(default)]
    pub ssh: Option<serde_json::Value>,
    #[serde(default)]
    pub ftp: Option<serde_json::Value>,
    #[serde(default)]
    pub edge: Option<serde_json::Value>,
    #[serde(default)]
    pub default_ttl: Option<u64>,
    #[serde(default)]
    pub host_tuning: Option<xpanel_os::HostTuning>,
}

const fn default_panel_port() -> u16 {
    2087
}

const fn default_ssh_port() -> u16 {
    22
}

const fn default_backend_port() -> u16 {
    8080
}

const fn default_backend_tls_port() -> u16 {
    8443
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerRecord {
    pub settings: ServerSettingsRecord,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpPoolEntry {
    pub address: String,
    pub version: u8,
    #[serde(default)]
    pub is_primary: bool,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface_name: Option<String>,
    /// The address the world reaches this one at behind 1:1 NAT.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_address: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtendedAccountFields {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trash: Option<xpanel_state::AccountTrash>,
    #[serde(default)]
    pub limits: Option<AccountOverrides>,
    #[serde(default)]
    pub bandwidth_limited_month: Option<String>,
    #[serde(default)]
    pub bandwidth_relief_date: Option<String>,
    #[serde(default)]
    pub database_remote_access: Option<Vec<RemoteAccessHostEntry>>,
    #[serde(default)]
    pub suspend_effects: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logs: Option<xpanel_state::AccountLogSettings>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountOverrides {
    #[serde(default)]
    pub resources: Option<PartialResourceLimits>,
    #[serde(default)]
    pub caps: Option<PartialPlanCaps>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PartialResourceLimits {
    #[serde(default)]
    pub disk_mb: Option<Limit>,
    #[serde(default)]
    pub bandwidth_mb_month: Option<Limit>,
    #[serde(default)]
    pub io_read_bps: Option<Limit>,
    #[serde(default)]
    pub io_write_bps: Option<Limit>,
    #[serde(default)]
    pub io_read_iops: Option<Limit>,
    #[serde(default)]
    pub io_write_iops: Option<Limit>,
    #[serde(default)]
    pub memory_mb: Option<Limit>,
    #[serde(default)]
    pub max_processes: Option<Limit>,
    #[serde(default)]
    pub cpu_percent: Option<Limit>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteAccessHostEntry {
    pub host: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountRecord {
    #[serde(flatten)]
    pub account: Account,
    #[serde(flatten)]
    pub extra: ExtendedAccountFields,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AccountRestore {
    pub account_id: String,
    pub revision: u64,
}

impl AccountRestore {
    pub fn project(
        &self,
        status: &mut xpanel_core::AccountStatus,
        trash: &mut Option<xpanel_state::AccountTrash>,
    ) -> xpanel_core::Result<()> {
        let prior = trash
            .as_ref()
            .filter(|t| {
                t.restoring_revision == Some(self.revision)
                    && *status == xpanel_core::AccountStatus::Suspended
            })
            .ok_or_else(|| {
                xpanel_core::XpanelError::new(
                    xpanel_core::ErrorCode::Conflict,
                    "stale account restoration",
                )
            })?;
        if !prior.was_suspended {
            *status = xpanel_core::AccountStatus::Active;
        }
        *trash = None;
        Ok(())
    }
}

impl AccountRecord {
    pub fn effective_resources(&self, plan: &PlanRecord) -> ResourceLimits {
        let mut r = plan.resources.clone();
        if let Some(ov) = self
            .extra
            .limits
            .as_ref()
            .and_then(|l| l.resources.as_ref())
        {
            if let Some(v) = ov.disk_mb {
                r.disk_mb = v;
            }
            if let Some(v) = ov.bandwidth_mb_month {
                r.bandwidth_mb_month = v;
            }
            if let Some(v) = ov.io_read_bps {
                r.io_read_bps = v;
            }
            if let Some(v) = ov.io_write_bps {
                r.io_write_bps = v;
            }
            if let Some(v) = ov.io_read_iops {
                r.io_read_iops = v;
            }
            if let Some(v) = ov.io_write_iops {
                r.io_write_iops = v;
            }
            if let Some(v) = ov.memory_mb {
                r.memory_mb = v;
            }
            if let Some(v) = ov.max_processes {
                r.max_processes = v;
            }
            if let Some(v) = ov.cpu_percent {
                r.cpu_percent = v;
            }
        }
        r
    }

    pub fn effective_caps(&self, plan: &PlanRecord) -> PlanCaps {
        let caps = &plan.caps;
        let Some(own) = self.extra.limits.as_ref().and_then(|l| l.caps.as_ref()) else {
            return caps.clone();
        };
        PlanCaps {
            addon_domains: own.addon_domains.unwrap_or(caps.addon_domains),
            alias_domains: own.alias_domains.unwrap_or(caps.alias_domains),
            subdomains: own.subdomains.unwrap_or(caps.subdomains),
            mailboxes: own.mailboxes.unwrap_or(caps.mailboxes),
            forwarders: own.forwarders.unwrap_or(caps.forwarders),
            mailing_lists: own.mailing_lists.unwrap_or(caps.mailing_lists),
            ftp_accounts: own.ftp_accounts.unwrap_or(caps.ftp_accounts),
            databases: own.databases.unwrap_or(caps.databases),
            php_workers: own.php_workers.unwrap_or(caps.php_workers),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StateSnapshot {
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub checksum: String,
    #[serde(default)]
    pub accounts: Vec<AccountRecord>,
    #[serde(default)]
    pub plans: Vec<PlanRecord>,
    #[serde(default)]
    pub resellers: Vec<ResellerRecord>,
    #[serde(default)]
    pub feature_lists: Vec<FeatureListRecord>,
    #[serde(default)]
    pub domains: Vec<DomainRecord>,
    #[serde(default)]
    pub service_users: Vec<ServiceUserRecord>,
    #[serde(default)]
    pub databases: Vec<DatabaseRecord>,
    #[serde(default)]
    pub database_users: Vec<DatabaseUserRecord>,
    #[serde(default)]
    pub zones: Vec<DnsZoneRecord>,
    #[serde(default)]
    pub certificates: Vec<CertificateRecord>,
    #[serde(default)]
    pub cron_jobs: Vec<CronJobRecord>,
    #[serde(default)]
    pub server: Option<ServerRecord>,
    #[serde(default)]
    pub firewall: Option<serde_json::Value>,
    #[serde(default)]
    pub ip_pool: Vec<IpPoolEntry>,
    #[serde(default)]
    pub mail_routing: Option<serde_json::Value>,
    /// Outbound mail source addresses (`mail-ips.json`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mail_ip_config: Option<xpanel_state::types::MailIpConfig>,
    /// Response headers and cache paths of the sites, by domain id (`paths::account_userdata`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub site_responses: BTreeMap<Id, xpanel_os::types::SiteResponses>,
    /// Application processes and Python environments per account (`paths::account_runtime`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub runtimes: BTreeMap<Id, crate::account_runtime::RuntimeRegistry>,
}

impl StateSnapshot {
    /// This snapshot without the accounts in the Trash and everything they own. The mail routing,
    /// one document for every account here, stays whole.
    pub fn live(mut self) -> Self {
        let trashed: std::collections::BTreeSet<String> = self
            .accounts
            .extract_if(.., |a| a.extra.trash.is_some())
            .map(|a| a.account.id)
            .collect();
        if trashed.is_empty() {
            return self;
        }
        self.domains.retain(|d| !trashed.contains(&d.account_id));
        self.service_users
            .retain(|u| !trashed.contains(&u.account_id));
        self.databases.retain(|d| !trashed.contains(&d.account_id));
        self.database_users
            .retain(|u| !trashed.contains(&u.account_id));
        self.cron_jobs.retain(|c| !trashed.contains(&c.account_id));
        self.runtimes.retain(|id, _| !trashed.contains(id));
        self.zones
            .retain(|z| z.account_id.as_ref().is_none_or(|a| !trashed.contains(a)));
        self.certificates
            .retain(|c| c.account_id.as_ref().is_none_or(|a| !trashed.contains(a)));
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigGenerationRecord {
    pub id: u64,
    pub checksum: String,
    pub status: GenerationStatus,
    pub actor: String,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tested_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activated_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rolled_back_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DurableJobRecord {
    pub id: String,
    pub kind: String,
    #[serde(default)]
    pub reference_code: Option<String>,
    pub status: String,
    pub actor: String,
    #[serde(default)]
    pub account_id: Option<String>,
    #[serde(default)]
    pub attempt: u32,
    #[serde(default = "default_one")]
    pub max_attempts: u32,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub request_fingerprint: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub detail: serde_json::Value,
    #[serde(default)]
    pub checkpoint: Option<serde_json::Value>,
    #[serde(default)]
    pub fencing_token: Option<u64>,
    #[serde(default)]
    pub lease_owner: Option<String>,
    #[serde(default)]
    pub lease_expires_at: Option<String>,
    #[serde(default)]
    pub needs_attention: bool,
    #[serde(default)]
    pub cancel_requested: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub failure_class: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

const fn default_one() -> u32 {
    1
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostMetricsObservation {
    pub load1: Option<f64>,
    pub load5: Option<f64>,
    pub load15: Option<f64>,
    pub memory_total_bytes: Option<u64>,
    pub memory_available_bytes: Option<u64>,
    pub swap_total_bytes: Option<u64>,
    pub swap_free_bytes: Option<u64>,
    pub disk_total_bytes: Option<u64>,
    pub disk_used_bytes: Option<u64>,
    pub disk_available_bytes: Option<u64>,
    pub cpu_percent: Option<f64>,
    pub processes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traffic: Option<xpanel_db::repos::metrics::TrafficCounters>,
}

impl HostMetricsObservation {
    pub fn has_any(&self) -> bool {
        self.load1.is_some()
            || self.memory_total_bytes.is_some()
            || self.disk_total_bytes.is_some()
            || self.cpu_percent.is_some()
            || self.processes.is_some()
            || self.traffic.is_some()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveEventScope {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<Id>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reseller_id: Option<Id>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveEvent {
    pub id: Id,
    pub at: String,
    pub kind: String,
    pub scope: LiveEventScope,
    pub data: serde_json::Value,
}

/// Abstract operational database port implemented by `JsonAgentDb` (and adaptable to `xpanel-db`).
pub trait AgentDbPort: Send + Sync {
    fn get_principal(&self, id: &str) -> BoxFuture<'_, Result<Option<PrincipalRecord>>>;
    fn latest_active_generation(&self) -> BoxFuture<'_, Result<Option<ConfigGenerationRecord>>>;
    fn get_generation(&self, id: u64) -> BoxFuture<'_, Result<Option<ConfigGenerationRecord>>>;
    fn list_generations(&self, limit: usize) -> BoxFuture<'_, Result<Vec<ConfigGenerationRecord>>>;
    fn generation_identities(&self) -> BoxFuture<'_, Result<Vec<GenerationIdentity>>>;
    fn remove_generations(&self, ids: Vec<u64>) -> BoxFuture<'_, Result<()>>;
    fn create_generation(
        &self,
        checksum: &str,
        actor: &str,
    ) -> BoxFuture<'_, Result<ConfigGenerationRecord>>;
    fn mark_tested(&self, id: u64) -> BoxFuture<'_, Result<ConfigGenerationRecord>>;
    fn activate_generation(&self, id: u64) -> BoxFuture<'_, Result<ConfigGenerationRecord>>;
    fn mark_failed(&self, id: u64, error: &str) -> BoxFuture<'_, Result<ConfigGenerationRecord>>;
    fn mark_rolled_back(&self, id: u64) -> BoxFuture<'_, Result<ConfigGenerationRecord>>;
    fn append_audit(&self, entry: NewAuditEntry) -> BoxFuture<'_, Result<AuditFileRecord>>;
    /// Tops up what the database keeps free inside its own files for a full disk.
    fn keep_room(&self) -> BoxFuture<'_, Result<()>>;
    fn audit_log_readable(&self) -> BoxFuture<'_, bool>;
    fn list_upgrade_audit(&self, limit: usize) -> BoxFuture<'_, Result<Vec<AuditFileRecord>>>;
    fn record_host_metrics(
        &self,
        at: &str,
        observation: &HostMetricsObservation,
    ) -> BoxFuture<'_, Result<()>>;
    /// Deletes the samples from before `older_than_iso`, and of those of an account from before
    /// `thin_before_iso` all but one per quarter of an hour.
    fn prune_metrics_history(
        &self,
        older_than_iso: &str,
        thin_before_iso: &str,
    ) -> BoxFuture<'_, Result<()>>;
    /// Records one pass over the accounts: each account's id with its sample.
    fn record_account_metrics(
        &self,
        at: &str,
        samples: Vec<(Id, serde_json::Value)>,
    ) -> BoxFuture<'_, Result<()>>;
    fn get_durable_job(&self, id: &str) -> BoxFuture<'_, Result<Option<DurableJobRecord>>>;
    /// Takes over the sign-ins of another server's control database, a copy of which lies at `lost`.
    fn take_sign_ins(&self, _lost: std::path::PathBuf) -> BoxFuture<'_, Result<()>> {
        Box::pin(async {
            Err(xpanel_core::XpanelError::new(
                xpanel_core::ErrorCode::ServiceUnavailable,
                "the control database is not available",
            ))
        })
    }
    /// Writes a whole copy of the control database, as of one moment, to the new private file `to`.
    fn copy_database(&self, _to: std::path::PathBuf) -> BoxFuture<'_, Result<()>> {
        Box::pin(async {
            Err(xpanel_core::XpanelError::new(
                xpanel_core::ErrorCode::ServiceUnavailable,
                "the control database is not available",
            ))
        })
    }
    /// The operational log signals of the alert sources; only the SQLite store records them.
    fn alert_signals(
        &self,
        _after_audit_id: Option<i64>,
        _actions: &'static [&'static str],
        _lockouts_after: String,
        _failures_since: String,
    ) -> BoxFuture<'_, Result<xpanel_db::repos::Signals>> {
        Box::pin(async {
            Err(xpanel_core::XpanelError::new(
                xpanel_core::ErrorCode::ServiceUnavailable,
                "the operational log is not available",
            ))
        })
    }
    fn list_durable_jobs(
        &self,
        kind_prefix: Option<&str>,
        status: Option<&str>,
        limit: usize,
    ) -> BoxFuture<'_, Result<Vec<DurableJobRecord>>>;
    fn enqueue_durable_job(
        &self,
        job: DurableJobRecord,
    ) -> BoxFuture<'_, Result<(DurableJobRecord, bool)>>;
    fn update_durable_job(&self, job: DurableJobRecord) -> BoxFuture<'_, Result<DurableJobRecord>>;
    /// Whether a sign-in has this user name. Only the control database holds sign-ins.
    fn login_exists(&self, _username: &str) -> BoxFuture<'_, Result<bool>> {
        Box::pin(async { Ok(false) })
    }
    /// Gives the account's own sign-in, when it has one, its other user name.
    fn rename_account_login(&self, _account_id: &str, _to: &str) -> BoxFuture<'_, Result<()>> {
        Box::pin(async { Ok(()) })
    }
    fn host_operation_in_flight(&self) -> BoxFuture<'_, Result<bool>>;
    fn current_schema_version(&self) -> BoxFuture<'_, Result<usize>>;
    fn reindex_from_state(&self, snapshot: &StateSnapshot) -> BoxFuture<'_, Result<()>>;
}

pub fn is_valid_uuid(value: &str) -> bool {
    uuid::Uuid::parse_str(value).is_ok()
}

pub fn is_valid_username(value: &str) -> bool {
    xpanel_core::validation::validate_username(value).is_ok()
}

pub fn is_account_home(home: &str, username: &str) -> bool {
    is_valid_username(username) && xpanel_core::validation::is_account_home(home, username)
}

pub fn is_valid_domain_name(input: &str) -> Result<String> {
    let trimmed = input.trim().trim_end_matches('.').to_ascii_lowercase();
    if trimmed.is_empty() || trimmed.len() > 253 || !trimmed.contains('.') {
        return Err(xpanel_core::XpanelError::new(
            xpanel_core::ErrorCode::Validation,
            "invalid domain name",
        ));
    }
    for label in trimmed.split('.') {
        let b = label.as_bytes();
        if b.is_empty()
            || b.len() > 63
            || !b[0].is_ascii_alphanumeric()
            || !b[b.len() - 1].is_ascii_alphanumeric()
            || !b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-')
        {
            return Err(xpanel_core::XpanelError::new(
                xpanel_core::ErrorCode::Validation,
                "invalid domain label",
            ));
        }
    }
    Ok(trimmed)
}

pub fn is_active_account_status(status: AccountStatus) -> bool {
    matches!(status, AccountStatus::Active)
}

#[cfg(test)]
mod tests {
    use super::{is_account_home, is_valid_username};

    #[test]
    fn username_and_account_home_delegate_strictly_to_core_validation() {
        assert!(is_valid_username("alice"));
        assert!(is_valid_username("xpa1"));
        assert!(!is_valid_username("root"));
        assert!(!is_valid_username("bin"));
        assert!(!is_valid_username("sys"));
        assert!(!is_valid_username("xpanel"));
        assert!(!is_valid_username("www-data"));

        assert!(is_account_home("/home/alice", "alice"));
        assert!(is_account_home("/home2/alice", "alice"));
        assert!(!is_account_home("/etc", "alice"));
        assert!(!is_account_home("/bin", "bin"));
        assert!(!is_account_home("/root", "root"));
        assert!(!is_account_home("/tmp/alice", "alice"));
        assert!(!is_account_home("/var/lib/xpanel/alice", "alice"));
        assert!(!is_account_home("/home/alice/../bob", "bob"));
        assert!(!is_account_home("/home/root", "root"));
    }
}
