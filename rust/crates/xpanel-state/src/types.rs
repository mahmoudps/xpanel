//! Complete desired-state, panel, security, generation, and server-scope state types.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use xpanel_core::{
    Account, AccountStatus, ApacheMpm, Engine, EntryPoint, FpmMode, Id, Limit, PhpHandler,
    PlanCaps, ResourceLimits, ShellAccess, SiteType, authz::ResellerAcl,
};

// ---------------------------------------------------------------------------
// Core Server, Firewall & UID Allocator
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NginxWorkers {
    /// Either `"auto"` or a positive integer `1..=1024`.
    pub worker_processes: serde_json::Value,
    pub worker_connections: u64,
    pub worker_rlimit_nofile: u64,
    pub multi_accept: bool,
    pub keepalive_timeout_sec: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApacheWorkers {
    pub start_servers: u64,
    pub min_spare_servers: u64,
    pub max_spare_servers: u64,
    pub max_request_workers: u64,
    pub max_connections_per_child: u64,
    pub server_limit: u64,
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
pub struct ServerWebGzip {
    pub enabled: bool,
    pub level: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerWebIncludes {
    pub apache_pre_main: String,
    pub apache_pre_vhost: String,
    pub apache_post_vhost: String,
    pub nginx_http: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerWebSettings {
    pub timeout_sec: u64,
    pub client_max_body_mb: u64,
    pub tls_protocols: Vec<String>,
    pub tls_ciphers: String,
    pub gzip: ServerWebGzip,
    pub directory_index: Vec<String>,
    pub rlimit_mem_mb: Option<u64>,
    pub rlimit_cpu_sec: Option<u64>,
    pub includes: ServerWebIncludes,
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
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

/// The policy the host renders while `server.json` holds no `ssh` block.
impl Default for ServerSshSettings {
    fn default() -> Self {
        Self {
            password_auth: false,
            pubkey_auth: true,
            root_login: "prohibit-password".to_owned(),
            previous_port: None,
            login_alarm: false,
            jail: ShellJailPolicy::default(),
        }
    }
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
    /// Server-wide php.ini values per PHP version, inherited by every pool of that version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub php_ini: Option<BTreeMap<String, BTreeMap<String, String>>>,
    /// PHP-FPM process settings for pools whose domains keep the built-in defaults.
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredServerSettings {
    pub settings: ServerSettings,
    pub setup_completed_at: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FirewallAction {
    Accept,
    Drop,
    Reject,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrefixList {
    pub name: String,
    pub entries: Vec<String>,
}

/// Who reaches a service of the server: everybody, the addresses in `sources`, or nobody.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DoorMode {
    Open,
    Chosen,
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FirewallDoor {
    pub mode: DoorMode,
    /// Kept while the door is open or closed, so choosing them again brings them back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CountryMode {
    /// The named countries are refused.
    Block,
    /// Only the named countries are let in.
    Allow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CountryScope {
    /// The ports people sign in at.
    SignIn,
    /// Those and the websites. Port 80, mail delivery and DNS answer every country: certificates
    /// are renewed, and mail and names are asked for, from anywhere.
    Sites,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CountryPolicy {
    pub mode: CountryMode,
    pub scope: CountryScope,
    pub codes: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredFirewallState {
    pub rules: Vec<FirewallRule>,
    pub prefix_lists: Vec<PrefixList>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_ping: Option<bool>,
    /// By the id of the service; a service that is not named is open.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub doors: BTreeMap<String, FirewallDoor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub countries: Option<CountryPolicy>,
    /// Addresses no limit, country rule or automatic block holds back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trusted: Vec<String>,
    /// The rules hold on the ports of the websites, the panels and SSH too. Rules saved before
    /// that was so keep to the other ports, so no update of the panel locks anybody out.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub every_port: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FirewallState {
    pub rules: Vec<FirewallRule>,
    pub prefix_lists: Vec<PrefixList>,
    pub enabled: bool,
    pub block_ping: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub doors: BTreeMap<String, FirewallDoor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub countries: Option<CountryPolicy>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trusted: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub every_port: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FirewallPendingChange {
    pub id: String,
    pub deadline: String,
    pub actor: String,
    pub session_ip: String,
    /// Revalidated by the privileged agent when the deadline expires.
    #[serde(default)]
    pub principal_id: String,
    /// One-way binding to the initiating login or programmatic identity.
    #[serde(default)]
    pub confirmation_owner: String,
    /// While writing a replacement, the old unconfirmed rules may still be on disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacing_revision: Option<String>,
    pub applied_revision: String,
    pub previous: FirewallState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_flood: Option<SecFloodPolicy>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UidAllocation {
    pub uid: u32,
    pub username: String,
    pub allocated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UidAllocatorState {
    pub next_uid: u32,
    pub allocated: Vec<UidAllocation>,
}

impl Default for UidAllocatorState {
    fn default() -> Self {
        Self {
            next_uid: 20_000,
            allocated: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// Feature Lists, Plans & Resellers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeatureList {
    pub id: Id,
    pub name: String,
    pub owner_id: Option<Id>,
    pub disabled: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewFeatureList {
    pub name: String,
    pub owner_id: Option<Id>,
    pub disabled: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FeatureListPatch {
    pub name: Option<String>,
    pub disabled: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub id: Id,
    pub name: String,
    pub owner_id: Option<Id>,
    pub feature_list_id: Id,
    pub resources: ResourceLimits,
    pub caps: PlanCaps,
    pub dedicated_ip: bool,
    pub shell: ShellAccess,
    pub default_mailbox_quota_mb: Limit,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enforce_bandwidth: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_by: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewPlan {
    pub name: String,
    pub owner_id: Option<Id>,
    pub feature_list_id: Id,
    pub resources: ResourceLimits,
    pub caps: PlanCaps,
    pub dedicated_ip: bool,
    pub shell: ShellAccess,
    pub default_mailbox_quota_mb: Limit,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enforce_bandwidth: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_by: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanPatch {
    pub name: Option<String>,
    pub feature_list_id: Option<Id>,
    pub resources: Option<PartialResourceLimits>,
    pub caps: Option<PartialPlanCaps>,
    pub dedicated_ip: Option<bool>,
    pub enforce_bandwidth: Option<bool>,
    pub shell: Option<ShellAccess>,
    pub default_mailbox_quota_mb: Option<Limit>,
    pub updated_at: Option<String>,
    pub updated_by: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PartialResourceLimits {
    pub disk_mb: Option<Limit>,
    pub bandwidth_mb_month: Option<Limit>,
    pub io_read_bps: Option<Limit>,
    pub io_write_bps: Option<Limit>,
    pub io_read_iops: Option<Limit>,
    pub io_write_iops: Option<Limit>,
    pub memory_mb: Option<Limit>,
    pub max_processes: Option<Limit>,
    pub cpu_percent: Option<Limit>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PartialPlanCaps {
    pub addon_domains: Option<Limit>,
    pub alias_domains: Option<Limit>,
    pub subdomains: Option<Limit>,
    pub mailboxes: Option<Limit>,
    pub forwarders: Option<Limit>,
    pub mailing_lists: Option<Limit>,
    pub ftp_accounts: Option<Limit>,
    pub databases: Option<Limit>,
    pub php_workers: Option<Limit>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResellerOversell {
    pub disk: bool,
    pub bandwidth: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StoredResellerOversell {
    PerResource(ResellerOversell),
    UniformBool(bool),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResellerPackageLimit {
    pub plan_id: Id,
    pub max_accounts: Limit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredReseller {
    pub id: Id,
    pub username: String,
    pub acl: Vec<String>,
    pub max_accounts: Limit,
    pub total_disk_mb: Limit,
    pub total_bandwidth_mb: Limit,
    pub oversell: StoredResellerOversell,
    pub nameservers: Vec<String>,
    pub delegated_ips: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_limits: Option<Vec<ResellerPackageLimit>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contact_email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspended: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reseller {
    pub id: Id,
    pub username: String,
    pub acl: Vec<String>,
    pub max_accounts: Limit,
    pub total_disk_mb: Limit,
    pub total_bandwidth_mb: Limit,
    pub oversell: ResellerOversell,
    pub nameservers: Vec<String>,
    pub delegated_ips: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_limits: Option<Vec<ResellerPackageLimit>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contact_email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspended: Option<bool>,
}

impl Reseller {
    pub fn holds(&self, acl: ResellerAcl) -> bool {
        self.acl.iter().any(|a| a == acl.as_str())
    }

    /// The totals its accounts' allocations may pass: both with the `allow-oversell` privilege,
    /// or the ones root opened on its limits. What the accounts really use is held to them then.
    pub fn may_oversell(&self) -> ResellerOversell {
        let both = self.holds(ResellerAcl::AllowOversell);
        ResellerOversell {
            disk: both || self.oversell.disk,
            bandwidth: both || self.oversell.bandwidth,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewReseller {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<Id>,
    pub username: String,
    pub acl: Vec<String>,
    pub max_accounts: Limit,
    pub total_disk_mb: Limit,
    pub total_bandwidth_mb: Limit,
    pub oversell: ResellerOversell,
    pub nameservers: Vec<String>,
    pub delegated_ips: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_limits: Option<Vec<ResellerPackageLimit>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_ip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contact_email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspended: Option<bool>,
}

/// A present field, `null` included: serde maps a JSON `null` to the outer `None` otherwise.
fn present<'de, D, T>(d: D) -> std::result::Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResellerPatch {
    pub acl: Option<Vec<String>>,
    pub max_accounts: Option<Limit>,
    pub total_disk_mb: Option<Limit>,
    pub total_bandwidth_mb: Option<Limit>,
    pub oversell: Option<ResellerOversell>,
    pub nameservers: Option<Vec<String>>,
    pub delegated_ips: Option<Vec<String>>,
    /// `Some(None)` (JSON `null`) clears `package_limits`; `None` (absent) leaves unchanged.
    #[serde(default, deserialize_with = "present")]
    pub package_limits: Option<Option<Vec<ResellerPackageLimit>>>,
    /// `Some(None)` (JSON `null`) clears `shared_ip`; `None` (absent) leaves unchanged.
    #[serde(default, deserialize_with = "present")]
    pub shared_ip: Option<Option<String>>,
    /// `Some(None)` (JSON `null`) clears `contact_email`; `None` (absent) leaves unchanged.
    #[serde(default, deserialize_with = "present")]
    pub contact_email: Option<Option<String>>,
    pub suspended: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResellerAclList {
    pub name: String,
    pub acl: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResellerUsage {
    pub accounts: usize,
    pub disk_mb: Limit,
    pub bandwidth_mb: Limit,
}

impl ResellerUsage {
    /// What one more account on `plan` takes of its owner's totals.
    pub const fn of_new_account(plan: &Plan) -> Self {
        Self {
            accounts: 1,
            disk_mb: plan.resources.disk_mb,
            bandwidth_mb: plan.resources.bandwidth_mb_month,
        }
    }

    /// What a change from `before` to `self` takes more, nothing for a total it does not raise.
    pub fn more_than(&self, before: &Self) -> Self {
        let more = |after, before| match (after, before) {
            (_, Limit::Unlimited) => Limit::Bounded(0),
            (Limit::Unlimited, _) => Limit::Unlimited,
            (Limit::Bounded(after), Limit::Bounded(before)) => {
                Limit::Bounded(after.saturating_sub(before))
            }
        };
        Self {
            accounts: self.accounts.saturating_sub(before.accounts),
            disk_mb: more(self.disk_mb, before.disk_mb),
            bandwidth_mb: more(self.bandwidth_mb, before.bandwidth_mb),
        }
    }
}

// ---------------------------------------------------------------------------
// Accounts & Limits
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseRemoteAccessEntry {
    pub host: String,
    pub comment: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HomeMove {
    pub to: String,
    /// The account's other user name, while its name changes; no account can take it meanwhile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    pub resume_status: AccountStatus,
    pub resume_reason: Option<String>,
    pub resume_suspended_at: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountLimits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resources: Option<BTreeMap<String, Option<Limit>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caps: Option<BTreeMap<String, Option<Limit>>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountLogSettings {
    pub archive: bool,
    pub remove_previous_month_archive: bool,
    pub retention_days: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountTrash {
    /// Fences the confirmation of one in-flight restore. The panel remains
    /// suspended until the host acknowledges the new configuration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restoring_revision: Option<u64>,
    pub moved_at: String,
    pub was_suspended: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredAccount {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trash: Option<AccountTrash>,
    pub id: Id,
    pub username: String,
    pub uid: u32,
    pub gid: u32,
    pub home: String,
    pub primary_domain: String,
    pub plan_id: Id,
    pub owner_id: Option<Id>,
    pub status: AccountStatus,
    pub suspend_reason: Option<String>,
    pub suspended_at: Option<String>,
    pub contact_email: String,
    pub ipv4: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipv6: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_ips: Option<Vec<String>>,
    pub shell: ShellAccess,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database_remote_access: Option<Vec<DatabaseRemoteAccessEntry>>,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bandwidth_limited_month: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<AccountLimits>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bandwidth_relief_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logs: Option<AccountLogSettings>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspend_locked: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_move: Option<HomeMove>,
    /// The earlier user name while the change of it is still checked: the way back needs it, so no
    /// other account can take it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_username: Option<String>,
}

impl From<&StoredAccount> for Account {
    fn from(a: &StoredAccount) -> Self {
        Self {
            id: a.id.clone(),
            username: a.username.clone(),
            uid: a.uid,
            gid: a.gid,
            home: a.home.clone(),
            primary_domain: a.primary_domain.clone(),
            plan_id: a.plan_id.clone(),
            owner_id: a.owner_id.clone(),
            status: a.status,
            suspend_reason: a.suspend_reason.clone(),
            contact_email: a.contact_email.clone(),
            ipv4: a.ipv4.clone(),
            ipv6: a.ipv6.clone(),
            shell: a.shell,
            created_at: a.created_at.clone(),
        }
    }
}

impl From<StoredAccount> for Account {
    fn from(a: StoredAccount) -> Self {
        Self::from(&a)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccountFilter {
    /// `None` = all; `Some(None)` = root-owned; `Some(Some(id))` = reseller-owned.
    pub owner_id: Option<Option<Id>>,
    pub status: Option<AccountStatus>,
    pub plan_id: Option<Id>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewAccount {
    pub username: String,
    pub primary_domain: String,
    pub plan_id: Id,
    pub owner_id: Option<Id>,
    pub contact_email: String,
    #[serde(default)]
    pub ipv4: Option<String>,
    #[serde(default)]
    pub ipv6: Option<Option<String>>,
    #[serde(default)]
    pub extra_ips: Option<Vec<String>>,
    pub shell: ShellAccess,
    #[serde(default)]
    pub home_base: Option<String>,
    pub php: PhpSettings,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountPatch {
    pub contact_email: Option<String>,
    pub shell: Option<ShellAccess>,
}

// ---------------------------------------------------------------------------
// Domains, PHP, Site Options & Custom Config (userdata)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FpmSettings {
    pub mode: FpmMode,
    pub max_children: u64,
    pub start_servers: u64,
    pub min_spare_servers: u64,
    pub max_spare_servers: u64,
    pub max_requests: u64,
    pub process_idle_timeout_sec: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhpSettings {
    pub version: String,
    pub handler: PhpHandler,
    pub fpm: FpmSettings,
    pub ini: BTreeMap<String, String>,
    /// PHP functions this site may not call beside those the server disables for every site: its old
    /// server kept them from it. An administrator frees one for the account.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_functions: Vec<String>,
    /// A page that runs longer than this many seconds is named in the slow log; none is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slow_log_seconds: Option<u32>,
}

/// What a site serves with, as the web configuration takes it.
pub use xpanel_os::types::{
    DomainRedirect, ProxyHeader, ProxyOptions, SiteDenyRule, SiteExpiryReminder, SiteOptions,
    SiteResponses, SiteTraffic,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Domain {
    pub id: Id,
    pub account_id: Id,
    pub name: String,
    pub kind: xpanel_core::DomainKind,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewDomain {
    pub account_id: Id,
    pub name: String,
    pub kind: xpanel_core::DomainKind,
    pub parent_id: Option<Id>,
    pub doc_root: String,
    pub site_type: SiteType,
    pub upstream: Option<String>,
    pub redirect: Option<DomainRedirect>,
    pub php: PhpSettings,
    pub wildcard: bool,
    #[serde(default)]
    pub wildcard_doc_root: Option<String>,
    pub certificate_id: Option<Id>,
    pub suspended: bool,
    pub expires_at: Option<String>,
    pub path_quota_mb: Limit,
    #[serde(default)]
    pub index_files: Option<Vec<String>>,
    #[serde(default)]
    pub ipv4: Option<String>,
    #[serde(default)]
    pub ipv6: Option<String>,
    #[serde(default)]
    pub proxy: Option<ProxyOptions>,
    #[serde(default)]
    pub force_https: Option<bool>,
    #[serde(default)]
    pub site: Option<SiteOptions>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DomainPatch {
    pub doc_root: Option<String>,
    pub site_type: Option<SiteType>,
    pub upstream: Option<Option<String>>,
    pub redirect: Option<Option<DomainRedirect>>,
    pub php: Option<PhpSettings>,
    pub wildcard: Option<bool>,
    /// `Some(None)` (JSON `null`): the wildcard serves the site's folder; `None` (absent) leaves unchanged.
    #[serde(default, deserialize_with = "present")]
    pub wildcard_doc_root: Option<Option<String>>,
    pub certificate_id: Option<Option<Id>>,
    pub suspended: Option<bool>,
    pub expires_at: Option<Option<String>>,
    pub path_quota_mb: Option<Limit>,
    pub index_files: Option<Option<Vec<String>>>,
    pub force_https: Option<Option<bool>>,
    pub proxy: Option<Option<ProxyOptions>>,
    pub site: Option<Option<SiteOptions>>,
    pub ipv4: Option<Option<String>>,
    pub ipv6: Option<Option<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DomainCustomConfig {
    pub domain_id: Id,
    pub account_id: Id,
    pub domain_name: String,
    #[serde(flatten)]
    pub responses: SiteResponses,
    pub updated_at: String,
    pub updated_by: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewDomainCustomConfig {
    pub domain_id: Id,
    #[serde(default)]
    pub account_id: Option<Id>,
    #[serde(default)]
    pub domain_name: Option<String>,
    #[serde(flatten)]
    pub responses: SiteResponses,
    #[serde(default)]
    pub updated_by: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
}

// ---------------------------------------------------------------------------
// Service Users (Mailboxes / FTP / WebDisk)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceUserServices {
    pub email: bool,
    pub ftp: bool,
    pub webdisk: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceUser {
    pub id: Id,
    pub account_id: Id,
    pub login: String,
    pub services: ServiceUserServices,
    pub mailbox_quota_mb: Limit,
    pub ftp_dir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webdisk_read_only: Option<bool>,
    /// The second name this login has for FTP: the one it had on the server it came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ftp_login: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredServiceUser {
    pub id: Id,
    pub account_id: Id,
    pub domain_id: Id,
    pub local_part: String,
    pub login: String,
    pub password_hash: String,
    pub services: ServiceUserServices,
    pub mailbox_quota_mb: Limit,
    pub ftp_dir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webdisk_read_only: Option<bool>,
    /// The second name this login has for FTP: the one it had on the server it came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ftp_login: Option<String>,
    #[serde(default, skip_serializing_if = "crate::MailAccess::is_empty")]
    pub mail_access: crate::MailAccess,
}

/// The Web Disk server of one login and folder: the compiler names its socket with this id, and
/// the sign-in answer sends each login to it.
pub fn webdisk_instance_id(subject: &str, dir: &str, read_only: bool) -> String {
    let mut payload = Vec::with_capacity(subject.len() + dir.len() + 4);
    payload.extend_from_slice(subject.as_bytes());
    payload.push(0);
    payload.extend_from_slice(dir.as_bytes());
    payload.push(0);
    payload.extend_from_slice(if read_only { b"ro" } else { b"rw" });
    crate::atomic::sha256_hex(&payload)[..12].to_string()
}

impl StoredServiceUser {
    /// Whether the login is one of the FTP accounts the plan limits. The one the account itself
    /// signs in with is not: no panel counts it.
    pub fn is_limited_ftp(&self, username: &str) -> bool {
        self.services.ftp && self.ftp_login.as_deref() != Some(username)
    }
}

impl From<&StoredServiceUser> for ServiceUser {
    fn from(u: &StoredServiceUser) -> Self {
        Self {
            id: u.id.clone(),
            account_id: u.account_id.clone(),
            login: u.login.clone(),
            services: u.services,
            mailbox_quota_mb: u.mailbox_quota_mb,
            ftp_dir: u.ftp_dir.clone(),
            webdisk_read_only: u.webdisk_read_only,
            ftp_login: u.ftp_login.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewServiceUser {
    #[serde(default)]
    pub id: Option<Id>,
    pub account_id: Id,
    pub login: String,
    pub password_hash: String,
    pub services: ServiceUserServices,
    pub mailbox_quota_mb: Limit,
    pub ftp_dir: String,
    #[serde(default)]
    pub webdisk_read_only: Option<bool>,
    #[serde(default)]
    pub ftp_login: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceUserPatch {
    pub services: Option<ServiceUserServices>,
    pub mailbox_quota_mb: Option<Limit>,
    pub ftp_dir: Option<String>,
    pub webdisk_read_only: Option<Option<bool>>,
    #[serde(default)]
    pub remove_ftp_login: bool,
    pub password_hash: Option<String>,
}

// ---------------------------------------------------------------------------
// Databases & Users (MariaDB + PostgreSQL)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DatabaseEngine {
    Mariadb,
    Postgresql,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SnapshotInterval {
    Daily,
    Weekly,
}

/// How often the server takes a snapshot of a database, and how many of those it keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotSchedule {
    pub every: SnapshotInterval,
    pub keep: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Database {
    pub id: Id,
    pub account_id: Id,
    pub engine: DatabaseEngine,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    pub trashed_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_schedule: Option<SnapshotSchedule>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseGrant {
    pub database_id: Id,
    pub privileges: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseUser {
    pub id: Id,
    pub account_id: Id,
    pub name: String,
    pub grants: Vec<DatabaseGrant>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredDatabaseUser {
    pub id: Id,
    pub account_id: Id,
    pub name: String,
    pub auth_plugin: String,
    pub auth_string: String,
    pub grants: Vec<DatabaseGrant>,
}

impl From<&StoredDatabaseUser> for DatabaseUser {
    fn from(u: &StoredDatabaseUser) -> Self {
        Self {
            id: u.id.clone(),
            account_id: u.account_id.clone(),
            name: u.name.clone(),
            grants: u.grants.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewDatabaseUser {
    pub account_id: Id,
    pub name: String,
    pub auth_string: String,
    #[serde(default)]
    pub auth_plugin: Option<String>,
    #[serde(default)]
    pub initial_grant: Option<DatabaseGrant>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PostgresqlUser {
    pub id: Id,
    pub account_id: Id,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredPostgresqlUser {
    pub id: Id,
    pub account_id: Id,
    pub name: String,
    pub auth_plugin: String,
    pub auth_string: String,
}

impl From<&StoredPostgresqlUser> for PostgresqlUser {
    fn from(u: &StoredPostgresqlUser) -> Self {
        Self {
            id: u.id.clone(),
            account_id: u.account_id.clone(),
            name: u.name.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// Certificates, DNS Zones & Cron Jobs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CertificateSource {
    Acme,
    Upload,
    SelfSigned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AcmeChallenge {
    #[serde(rename = "http-01")]
    Http01,
    #[serde(rename = "dns-01")]
    Dns01,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredCertificate {
    pub id: Id,
    pub account_id: Option<Id>,
    pub names: Vec<String>,
    pub source: CertificateSource,
    pub challenge: Option<AcmeChallenge>,
    pub not_before: Option<String>,
    pub not_after: String,
    pub auto_renew: bool,
    pub cert_path: String,
    pub key_path: String,
    pub chain_path: Option<String>,
    pub fingerprint_sha256: Option<String>,
    pub last_error: Option<String>,
    pub renewed_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewCertificate {
    #[serde(default)]
    pub id: Option<Id>,
    pub account_id: Option<Id>,
    pub names: Vec<String>,
    pub source: CertificateSource,
    #[serde(default)]
    pub challenge: Option<AcmeChallenge>,
    #[serde(default)]
    pub not_before: Option<String>,
    pub not_after: String,
    #[serde(default)]
    pub auto_renew: bool,
    pub cert_path: String,
    pub key_path: String,
    #[serde(default)]
    pub chain_path: Option<String>,
    #[serde(default)]
    pub fingerprint_sha256: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum DnsRecordType {
    A,
    Aaaa,
    Cname,
    Mx,
    Txt,
    Ns,
    Srv,
    Caa,
    Ptr,
    Ds,
    Tlsa,
    Sshfp,
    Naptr,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DnsRecord {
    pub id: Id,
    #[serde(default)]
    pub zone: String,
    pub name: String,
    pub r#type: DnsRecordType,
    pub ttl: u32,
    pub content: String,
    pub priority: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DnsZoneReplica {
    pub peer: String,
    pub digest: String,
    pub at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DnsZoneState {
    pub id: Id,
    pub account_id: Option<Id>,
    pub name: String,
    pub serial: u32,
    pub records: Vec<DnsRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replica: Option<DnsZoneReplica>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CronJobState {
    pub id: Id,
    pub account_id: Id,
    pub schedule: String,
    pub command: String,
    pub comment: String,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_runtime_sec: Option<u32>,
}

// ---------------------------------------------------------------------------
// IP Pool, IPv6 Ranges, Mail IP Config & Mail Routing
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IpRole {
    Shared,
    Dedicated,
    Mail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IpOwnerKind {
    Root,
    Reseller,
    Account,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpReleasingHold {
    pub account_id: Id,
    pub since: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerIpEntry {
    pub id: Id,
    pub address: String,
    pub version: u8,
    pub prefix_length: u8,
    pub interface_name: String,
    pub role: IpRole,
    pub owner_kind: IpOwnerKind,
    pub owner_id: Option<Id>,
    pub ptr_hostname: Option<String>,
    pub is_primary: bool,
    pub notes: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserved: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub releasing: Option<IpReleasingHold>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ipv6Range {
    pub id: Id,
    pub cidr: String,
    pub owner_kind: IpOwnerKind,
    pub owner_id: Option<Id>,
    pub notes: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MailOutboundMode {
    ServerDefault,
    AccountIp,
    DomainIp,
    CustomMap,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DomainMailIpOverride {
    pub domain_name: String,
    pub ipv4: Option<String>,
    pub ipv6: Option<String>,
    pub helo_hostname: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailIpConfig {
    pub mode: MailOutboundMode,
    pub default_ipv4: Option<String>,
    pub default_ipv6: Option<String>,
    pub default_helo: Option<String>,
    pub domain_overrides: Vec<DomainMailIpOverride>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailRoutingState {
    pub forwarders: Vec<serde_json::Value>,
    pub domain_forwarders: Vec<serde_json::Value>,
    pub default_addresses: Vec<serde_json::Value>,
    pub filters: Vec<serde_json::Value>,
    pub vacations: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub autoresponders: Option<Vec<serde_json::Value>>,
    /// distribution lists: the address fans out to its members, or reaches its hidden gate user
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mailing_lists: Option<Vec<serde_json::Value>>,
    /// account Spam Filters settings and mailbox spam preferences
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spam_policies: Option<Vec<serde_json::Value>>,
}

impl MailRoutingState {
    /// Every list of records, for a change that treats them alike.
    pub fn lists_mut(&mut self) -> impl Iterator<Item = &mut Vec<serde_json::Value>> {
        [
            &mut self.forwarders,
            &mut self.domain_forwarders,
            &mut self.default_addresses,
            &mut self.filters,
            &mut self.vacations,
        ]
        .into_iter()
        .chain(&mut self.autoresponders)
        .chain(&mut self.mailing_lists)
        .chain(&mut self.spam_policies)
    }

    /// Adds the records of `more` after the ones held.
    pub fn append(&mut self, more: Self) {
        self.forwarders.extend(more.forwarders);
        self.domain_forwarders.extend(more.domain_forwarders);
        self.default_addresses.extend(more.default_addresses);
        self.filters.extend(more.filters);
        self.vacations.extend(more.vacations);
        for (held, added) in [
            (&mut self.autoresponders, more.autoresponders),
            (&mut self.mailing_lists, more.mailing_lists),
            (&mut self.spam_policies, more.spam_policies),
        ] {
            if let Some(added) = added.filter(|rows| !rows.is_empty()) {
                held.get_or_insert_with(Vec::new).extend(added);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Complete Desired-State Snapshot
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StateSnapshot {
    pub checksum: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    pub server: Option<StoredServerSettings>,
    pub firewall: StoredFirewallState,
    pub uid_allocator: UidAllocatorState,
    pub feature_lists: Vec<FeatureList>,
    pub plans: Vec<Plan>,
    pub resellers: Vec<StoredReseller>,
    pub accounts: Vec<StoredAccount>,
    pub domains: Vec<Domain>,
    pub service_users: Vec<StoredServiceUser>,
    pub databases: Vec<Database>,
    pub database_users: Vec<StoredDatabaseUser>,
    pub certificates: Vec<StoredCertificate>,
    pub zones: Vec<DnsZoneState>,
    pub cron_jobs: Vec<CronJobState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain_custom_configs: Option<Vec<DomainCustomConfig>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip_pool: Option<Vec<ServerIpEntry>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ipv6_ranges: Option<Vec<Ipv6Range>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acl_lists: Option<Vec<ResellerAclList>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mail_ip_config: Option<MailIpConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mail_routing: Option<MailRoutingState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub postgresql_databases: Option<Vec<Database>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub postgresql_users: Option<Vec<StoredPostgresqlUser>>,
}

// ---------------------------------------------------------------------------
// Generation Tracking, Manifests, Rollback & Config Drift
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppliedGenerationState {
    pub generation_id: u64,
    pub status: crate::GenerationStatus,
    pub state_checksum: String,
    pub files_checksum: String,
    pub state_revision: Option<u64>,
    pub actor: String,
    pub activated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GenerationIdentity {
    pub id: u64,
    pub status: crate::GenerationStatus,
    pub checksum: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnedFileEntry {
    pub path: String,
    pub sha256: String,
    pub mode: u32,
    pub owner: String,
    pub group: String,
    pub size_bytes: u64,
    pub logical_owner: String,
    pub service: String,
    pub dependent_units: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordedConfigTestResult {
    pub name: String,
    pub argv: Vec<String>,
    pub ok: bool,
    pub code: i32,
    pub tested_config_checksum: String,
    pub at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GenerationManifest {
    pub schema_version: u32,
    pub generation_id: u64,
    pub state_checksum: String,
    pub files_checksum: String,
    pub created_at: String,
    pub actor: String,
    pub files: Vec<OwnedFileEntry>,
    pub managed_units: Vec<String>,
    pub test_results: Vec<RecordedConfigTestResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effects_checksum: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_action_hashes: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigDriftReason {
    Missing,
    ContentMismatch,
    MetadataMismatch,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileMetaExpectation {
    pub mode: u32,
    pub owner: String,
    pub group: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigDriftItem {
    pub path: String,
    pub reason: ConfigDriftReason,
    pub expected_sha256: String,
    pub observed_sha256: Option<String>,
    pub expected_meta: FileMetaExpectation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_meta: Option<FileMetaExpectation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigDriftReport {
    pub has_drift: bool,
    pub manifest_missing: bool,
    pub generation_id: Option<u64>,
    pub checked_at: String,
    pub items: Vec<ConfigDriftItem>,
}

// ---------------------------------------------------------------------------
// Panel Settings, Branding, Access Gate, Security, Sign-In, External Auth & Team
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BrandingAssetKind {
    Logo,
    Favicon,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrandingAsset {
    pub sha256: String,
    pub content_type: String,
    pub bytes: u64,
    pub width: u32,
    pub height: u32,
    pub uploaded_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelBrandingFields {
    pub company_name: String,
    pub product_name: String,
    pub footer_text: String,
    pub support_url: String,
    pub support_email: String,
    pub default_theme: String,
    pub default_density: String,
}

impl Default for PanelBrandingFields {
    fn default() -> Self {
        Self {
            company_name: String::new(),
            product_name: String::new(),
            footer_text: String::new(),
            support_url: String::new(),
            support_email: String::new(),
            default_theme: "light".to_owned(),
            default_density: "comfortable".to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelBrandingValue {
    pub company_name: String,
    pub product_name: String,
    pub footer_text: String,
    pub support_url: String,
    pub support_email: String,
    pub default_theme: String,
    pub default_density: String,
    pub logo: Option<BrandingAsset>,
    pub favicon: Option<BrandingAsset>,
}

impl Default for PanelBrandingValue {
    fn default() -> Self {
        Self {
            company_name: String::new(),
            product_name: String::new(),
            footer_text: String::new(),
            support_url: String::new(),
            support_email: String::new(),
            default_theme: "light".to_owned(),
            default_density: "comfortable".to_owned(),
            logo: None,
            favicon: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelBrandingRecord {
    pub version: u32,
    pub company_name: String,
    pub product_name: String,
    pub footer_text: String,
    pub support_url: String,
    pub support_email: String,
    pub default_theme: String,
    pub default_density: String,
    pub logo: Option<BrandingAsset>,
    pub favicon: Option<BrandingAsset>,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelBrandingView {
    pub state: String,
    pub branding: Option<PanelBrandingValue>,
    pub updated_at: Option<String>,
    pub revision: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelSettingsFields {
    pub offline_mode: bool,
    pub offline_message: String,
    /// API answers carry a `Server-Timing` header.
    pub developer_mode: bool,
    /// Remote hosts a site may proxy to; empty keeps every proxy on this server.
    pub reverse_proxy_allowed_hosts: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelSettingsRecord {
    pub version: u32,
    pub offline_mode: bool,
    pub offline_message: String,
    pub developer_mode: bool,
    pub reverse_proxy_allowed_hosts: Vec<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelSettingsView {
    pub state: String,
    pub settings: Option<PanelSettingsFields>,
    pub updated_at: Option<String>,
    pub revision: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecAccessEntry {
    pub cidr: String,
    pub note: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecPanelAccessListeners {
    pub xpanel: Vec<SecAccessEntry>,
    pub xwhm: Vec<SecAccessEntry>,
    pub xmail: Vec<SecAccessEntry>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecPanelAccessPolicy {
    pub listeners: SecPanelAccessListeners,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UnauthResponseKind {
    NotFound,
    Forbidden,
    Blank,
    Redirect,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelGateEntrance {
    pub path: String,
    pub listeners: Vec<EntryPoint>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelGateResponse {
    pub kind: UnauthResponseKind,
    pub url: Option<String>,
}

impl Default for PanelGateResponse {
    fn default() -> Self {
        Self {
            kind: UnauthResponseKind::NotFound,
            url: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelGateBasicAuth {
    pub username: String,
    pub password_hash: String,
    pub listeners: Vec<EntryPoint>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelGatePolicy {
    pub entrance: Option<PanelGateEntrance>,
    pub response: PanelGateResponse,
    pub basic_auth: Option<PanelGateBasicAuth>,
    pub stopped: Vec<EntryPoint>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelTemporaryLogin {
    pub id: String,
    pub token_hash: String,
    pub note: String,
    pub issuer_id: String,
    pub issuer: String,
    pub created_at: String,
    pub expires_at: String,
    pub used_at: Option<String>,
    pub revoked_at: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelTemporaryLogins {
    pub logins: Vec<PanelTemporaryLogin>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecWafPolicy {
    pub requests_per_second: Option<u32>,
    pub burst: Option<u32>,
    pub denied_response: u16,
    pub deny_ips: Vec<String>,
    pub deny_paths: Vec<String>,
    pub deny_user_agents: Vec<String>,
    pub modsecurity: bool,
}

impl Default for SecWafPolicy {
    fn default() -> Self {
        Self {
            requests_per_second: None,
            burst: None,
            denied_response: 403,
            deny_ips: Vec::new(),
            deny_paths: Vec::new(),
            deny_user_agents: Vec::new(),
            modsecurity: true,
        }
    }
}

/// How tightly the automatic limits hold. The one catalogue of their numbers: the forms, the
/// packet filter and nginx all read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FloodLevel {
    Light,
    Balanced,
    Strict,
}

impl FloodLevel {
    pub const ALL: [Self; 3] = [Self::Light, Self::Balanced, Self::Strict];

    /// Every number of the level.
    pub fn limits(self) -> SecFloodPolicy {
        let of = |light, balanced, strict| {
            Some(match self {
                Self::Light => light,
                Self::Balanced => balanced,
                Self::Strict => strict,
            })
        };
        SecFloodPolicy {
            enabled: true,
            network_reviewed: true,
            adaptive: true,
            level: Some(self),
            udp_packets_per_second: of(240, 120, 60),
            web_requests_per_second: of(90, 45, 20),
            web_request_burst: of(180, 90, 40),
            connections_per_address: of(480, 240, 120),
            new_connections_per_second: of(120, 60, 30),
            new_connections_burst: of(240, 120, 60),
            ping_per_second: of(50, 25, 10),
            web_connections_per_address: of(200, 100, 50),
            network_connections_per_second: of(1200, 600, 300),
            sign_in_per_minute: of(60, 30, 12),
            quiet_seconds: of(10, 20, 60),
            block_minutes: of(0, 10, 60),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SecFloodPolicy {
    pub enabled: bool,
    /// Packet controls stored before host enforcement remain dormant until an operator saves them.
    #[serde(default)]
    pub network_reviewed: bool,
    /// Every number left empty comes from the level.
    #[serde(default)]
    pub adaptive: bool,
    /// Saved without one, the numbers are the balanced ones and what came with the levels (the
    /// four last fields) stays off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<FloodLevel>,
    pub udp_packets_per_second: Option<u32>,
    pub web_requests_per_second: Option<u32>,
    pub web_request_burst: Option<u32>,
    pub connections_per_address: Option<u32>,
    pub new_connections_per_second: Option<u32>,
    pub new_connections_burst: Option<u32>,
    pub ping_per_second: Option<u32>,
    pub web_connections_per_address: Option<u32>,
    /// New connections of one network, a /24 or a /48, together.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network_connections_per_second: Option<u32>,
    /// Requests of one address to the sign-in pages of the sites.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in_per_minute: Option<u32>,
    /// How long an address that passed a limit is held back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quiet_seconds: Option<u32>,
    /// How long an address that does not stop is refused on every port; 0 never blocks one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_minutes: Option<u32>,
}

impl SecFloodPolicy {
    /// Resolve controls once for the operator's preview and both packet and HTTP filters.
    /// Keep explicit choices in saved state, including a zero-sized burst.
    pub fn effective(&self) -> Self {
        if !self.enabled {
            return Self::default();
        }
        if !self.network_reviewed {
            return Self {
                enabled: self.web_connections_per_address.is_some(),
                web_connections_per_address: self.web_connections_per_address,
                ..Self::default()
            };
        }
        let mut policy = self.clone();
        if self.adaptive {
            let level = self.level.unwrap_or(FloodLevel::Balanced).limits();
            policy.ping_per_second = self.ping_per_second.or(level.ping_per_second);
            policy.connections_per_address = self
                .connections_per_address
                .or(level.connections_per_address);
            policy.new_connections_per_second = self
                .new_connections_per_second
                .or(level.new_connections_per_second);
            policy.new_connections_burst =
                self.new_connections_burst.or(level.new_connections_burst);
            policy.udp_packets_per_second =
                self.udp_packets_per_second.or(level.udp_packets_per_second);
            policy.web_connections_per_address = self
                .web_connections_per_address
                .or(level.web_connections_per_address);
            policy.web_requests_per_second = self
                .web_requests_per_second
                .or(level.web_requests_per_second);
            policy.web_request_burst = self.web_request_burst.or(level.web_request_burst);
            if self.level.is_some() {
                policy.network_connections_per_second = self
                    .network_connections_per_second
                    .or(level.network_connections_per_second);
                policy.sign_in_per_minute = self.sign_in_per_minute.or(level.sign_in_per_minute);
                policy.quiet_seconds = self.quiet_seconds.or(level.quiet_seconds);
                policy.block_minutes = self.block_minutes.or(level.block_minutes);
            }
        }
        policy
    }

    /// The same limits for a release that knows no level: the numbers of the level are written out,
    /// and what came with the levels is left out.
    pub fn without_level(&self) -> Self {
        let own = if self.level.is_some() && self.enabled && self.network_reviewed {
            self.effective()
        } else {
            self.clone()
        };
        let mut policy = Self {
            level: None,
            network_connections_per_second: None,
            sign_in_per_minute: None,
            quiet_seconds: None,
            block_minutes: None,
            ..own
        };
        // That release refuses limits that are on and hold no number.
        let nothing = Self {
            enabled: policy.enabled,
            network_reviewed: policy.network_reviewed,
            ..Self::default()
        };
        policy.enabled &= policy != nothing;
        policy
    }

    /// The limits while the server is under attack: of each saved number and the strict one, the
    /// tighter.
    pub fn under_attack(&self) -> Self {
        let own = self.effective();
        let strict = FloodLevel::Strict.limits();
        let lower = |own: Option<u32>, strict: Option<u32>| {
            strict.map(|limit| own.map_or(limit, |own| own.min(limit)))
        };
        let longer = |own: Option<u32>, strict: Option<u32>| {
            strict.map(|time| own.map_or(time, |own| own.max(time)))
        };
        Self {
            udp_packets_per_second: lower(
                own.udp_packets_per_second,
                strict.udp_packets_per_second,
            ),
            web_requests_per_second: lower(
                own.web_requests_per_second,
                strict.web_requests_per_second,
            ),
            web_request_burst: lower(own.web_request_burst, strict.web_request_burst),
            connections_per_address: lower(
                own.connections_per_address,
                strict.connections_per_address,
            ),
            new_connections_per_second: lower(
                own.new_connections_per_second,
                strict.new_connections_per_second,
            ),
            new_connections_burst: lower(own.new_connections_burst, strict.new_connections_burst),
            ping_per_second: lower(own.ping_per_second, strict.ping_per_second),
            web_connections_per_address: lower(
                own.web_connections_per_address,
                strict.web_connections_per_address,
            ),
            network_connections_per_second: lower(
                own.network_connections_per_second,
                strict.network_connections_per_second,
            ),
            sign_in_per_minute: lower(own.sign_in_per_minute, strict.sign_in_per_minute),
            quiet_seconds: longer(own.quiet_seconds, strict.quiet_seconds),
            block_minutes: longer(own.block_minutes, strict.block_minutes),
            ..strict
        }
    }
}

/// The time the server is held as under attack: strict limits for everybody, and a check of the
/// browser of every visitor. It ends by itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AttackMode {
    /// Milliseconds since 1970, both.
    pub started_ms: i64,
    pub until_ms: i64,
    pub actor: String,
    /// Visitors prove they use a browser before a site answers them.
    pub check_visitors: bool,
    /// 32 random bytes in hex, new for each time: what the cookie of a visitor who did is signed
    /// with. No answer of the API carries it.
    pub secret: String,
    /// Sites whose visitors are not asked, for the programs that read them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open_sites: Vec<String>,
}

/// How a site meets the rules of the web application firewall.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WafLevel {
    Off,
    /// Requests are checked and written down, and none is stopped.
    Watch,
    Normal,
    /// The second paranoia level of the OWASP rules.
    Strict,
    /// The sensor of the site learns what is usual there first, then stops attacks by itself.
    Adaptive,
}

/// A rule one site does without: on `path` or everywhere, for `field` or the whole request.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WafException {
    pub rule: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// One part of the request as the rules name it: `ARGS:text`, `REQUEST_COOKIES:cart`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecWafSiteEntry {
    pub account_id: Id,
    pub modsecurity: bool,
    /// Without one the site follows the mode of the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<WafLevel>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exceptions: Vec<WafException>,
    /// Whether the cookies of the site are protected; without one it follows the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cookies: Option<bool>,
    /// Whether AI crawlers are kept out; without one it follows the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_ai_crawlers: Option<bool>,
}

impl SecWafSiteEntry {
    /// A site that does what the server does.
    pub fn as_server(account_id: Id) -> Self {
        Self {
            account_id,
            modsecurity: true,
            level: None,
            exceptions: Vec::new(),
            cookies: None,
            block_ai_crawlers: None,
        }
    }

    /// Such a site takes no entry.
    pub fn follows_server(&self) -> bool {
        *self == Self::as_server(self.account_id.clone())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecWafSites {
    pub sites: BTreeMap<String, SecWafSiteEntry>,
    /// Every site without a level of its own has a sensor.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub adaptive: bool,
    /// The cookies of every site without a choice of its own are protected.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cookies: bool,
    /// Every site without a choice of its own keeps AI crawlers out.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub block_ai_crawlers: bool,
}

impl SecWafSites {
    pub fn blocks_ai_crawlers(&self, site: &str, account_id: &str) -> bool {
        self.of(site, account_id)
            .and_then(|own| own.block_ai_crawlers)
            .unwrap_or(self.block_ai_crawlers)
    }

    /// The entry of a site; one saved for the account that had the name before says nothing.
    pub fn of(&self, site: &str, account_id: &str) -> Option<&SecWafSiteEntry> {
        self.sites.get(site).filter(|s| s.account_id == account_id)
    }

    /// `None` where the site follows the mode of the server.
    pub fn level(&self, site: &str, account_id: &str) -> Option<WafLevel> {
        match self.of(site, account_id) {
            Some(own) if own.level.is_some() => own.level,
            Some(own) if !own.modsecurity => Some(WafLevel::Off),
            _ => self.adaptive.then_some(WafLevel::Adaptive),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecCompilerAccessPolicy {
    pub restricted: bool,
    pub account_ids: Vec<Id>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecRecord<T> {
    pub version: u32,
    pub policy: T,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FailureLimit {
    pub attempts: u32,
    pub window_min: u32,
    pub duration_min: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignInLockoutConfig {
    pub username: FailureLimit,
    pub ip: FailureLimit,
    pub ip_allow: Vec<String>,
    pub ip_deny: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PasswordStrengthPerService {
    pub panel: Option<u8>,
    pub ssh: Option<u8>,
    pub email: Option<u8>,
    pub ftp: Option<u8>,
    pub database: Option<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PasswordStrengthPolicy {
    pub default: u8,
    pub per_service: PasswordStrengthPerService,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignInSessionLimits {
    pub idle_min: u32,
    pub absolute_hours: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignInPolicy {
    pub lockout: SignInLockoutConfig,
    pub password_strength: PasswordStrengthPolicy,
    pub session: SignInSessionLimits,
}

impl Default for SignInPolicy {
    fn default() -> Self {
        Self {
            lockout: SignInLockoutConfig {
                username: FailureLimit {
                    attempts: 5,
                    window_min: 15,
                    duration_min: 15,
                },
                // One address can be a whole office, so it takes more failures than one name.
                ip: FailureLimit {
                    attempts: 25,
                    window_min: 15,
                    duration_min: 15,
                },
                ip_allow: Vec::new(),
                ip_deny: Vec::new(),
            },
            password_strength: PasswordStrengthPolicy {
                default: 40,
                per_service: PasswordStrengthPerService {
                    panel: None,
                    ssh: None,
                    email: None,
                    ftp: None,
                    database: None,
                },
            },
            session: SignInSessionLimits {
                idle_min: 30,
                absolute_hours: 24,
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignInPolicyRecord {
    pub version: u32,
    pub lockout: SignInLockoutConfig,
    pub password_strength: PasswordStrengthPolicy,
    pub session: SignInSessionLimits,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignInPolicyView {
    pub state: String,
    pub policy: Option<SignInPolicy>,
    pub updated_at: Option<String>,
    pub revision: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub struct ExternalAuthEntryPoints {
    pub xpanel: bool,
    pub xwhm: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalAuthProvider {
    pub id: String,
    pub label: String,
    pub issuer: String,
    pub client_id: String,
    pub client_secret: String,
    pub entry_points: ExternalAuthEntryPoints,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalAuthFile {
    pub version: u32,
    pub providers: Vec<ExternalAuthProvider>,
}

impl Default for ExternalAuthFile {
    fn default() -> Self {
        Self {
            version: 1,
            providers: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TeamMemberStatus {
    Active,
    Suspended,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamMember {
    pub id: Id,
    pub username: String,
    pub roles: Vec<xpanel_core::TeamRole>,
    pub contact_email: String,
    pub notes: String,
    pub expires_at: Option<String>,
    pub expiry_reason: Option<String>,
    pub status: TeamMemberStatus,
    pub suspend_reason: Option<String>,
    pub created_at: String,
    pub created_by: String,
    pub updated_at: String,
    pub updated_by: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamFile {
    pub version: u32,
    pub members: Vec<TeamMember>,
}

impl Default for TeamFile {
    fn default() -> Self {
        Self {
            version: 1,
            members: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// Extended Features State Types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilesystemQuotaState {
    pub filesystem: String,
    pub quota_initialized: bool,
    pub status: String,
    pub initialized_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DnsTemplateRecord {
    pub r#type: String,
    pub name: String,
    pub ttl: u32,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DnsTemplate {
    pub name: String,
    pub records: Vec<DnsTemplateRecord>,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupDestination {
    pub id: Id,
    pub name: String,
    /// `s3`, `backblaze` (S3-compatible), `sftp`, `rsync` (over SSH), `ftp` (FTPS or FTP) or
    /// `local` (a directory on this server); `backup_target::transport` checks each kind.
    pub protocol: String,
    /// `https://host[:port]` for S3, `host` or `sftp://host[:port]` for SFTP, `host` or
    /// `ssh://host[:port]` for rsync, `ftps://host[:port]` or `ftp://host[:port]` for FTP, and
    /// empty for a local directory.
    pub host: String,
    /// The S3 bucket; empty for the other kinds.
    pub bucket_or_path: String,
    pub enabled: bool,
    pub retention_days: u32,
    pub updated_at: String,
    #[serde(default)]
    pub region: Option<String>,
    /// The folder archives go under: a key prefix for S3, a remote directory for SFTP, rsync and
    /// FTP, and an absolute directory for a local destination.
    #[serde(default)]
    pub path_prefix: String,
    /// The SFTP, rsync or FTP login.
    #[serde(default)]
    pub username: Option<String>,
    /// The root-only credential profile on the server that signs or logs in.
    #[serde(default)]
    pub credential_ref: Option<String>,
    #[serde(default)]
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupSchedule {
    pub enabled: bool,
    pub frequency: String,
    /// `compressed`: one whole archive per account each run, compressed with `compress`.
    /// `uncompressed`: the same as a plain `.tar`.
    #[serde(default = "default_backup_kind", deserialize_with = "backup_kind")]
    pub kind: String,
    /// Applies retention after every run, even when the account's archive or an upload failed;
    /// otherwise only after the account's archive was made and sent everywhere.
    #[serde(default)]
    pub strict_retention: bool,
    /// Five UTC cron fields; when set, they decide when the schedule runs.
    #[serde(default)]
    pub cron: Option<String>,
    /// Newest archives kept per account.
    pub retention_count: u32,
    /// Newest archives kept per account on this server alone, when the destinations hold the rest;
    /// 0 keeps here what the retention counts keep everywhere.
    #[serde(default)]
    pub local_count: u32,
    /// Additionally keeps the newest archive of each of the last N ISO weeks.
    #[serde(default)]
    pub retention_weekly: u32,
    /// Additionally keeps the newest archive of each of the last N calendar months.
    #[serde(default)]
    pub retention_monthly: u32,
    /// `gzip` or `zstd`.
    #[serde(default = "default_backup_compress")]
    pub compress: String,
    pub selected_account_ids: Vec<Id>,
    pub destination_ids: Vec<Id>,
    pub include_databases: bool,
    pub include_mail: bool,
    /// Copies the account's rendered DNS zone files into the archive.
    #[serde(default = "default_true")]
    pub include_dns: bool,
    /// Also writes a control snapshot of the panel state on each scheduled run.
    #[serde(default = "default_true")]
    pub include_control: bool,
    pub updated_at: String,
}

fn default_backup_kind() -> String {
    "compressed".to_owned()
}

/// A schedule saved as `incremental` makes whole archives: the repository of a destination keeps
/// only what changed.
fn backup_kind<'de, D: serde::Deserializer<'de>>(from: D) -> Result<String, D::Error> {
    let kind = String::deserialize(from)?;
    Ok(if kind == "incremental" {
        default_backup_kind()
    } else {
        kind
    })
}

fn default_backup_compress() -> String {
    "gzip".to_owned()
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebExtrasConfig {
    pub account_id: Id,
    pub ip_blocker: Vec<String>,
    pub updated_at: String,
}

/// One domain that follows a primary domain rename.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DomainMove {
    pub id: Id,
    pub from: String,
    pub to: String,
}

/// What renaming an account's primary domain changes: the primary and every subdomain under it
/// move to the new name, with their service users and DNS zones.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrimaryRename {
    pub account_id: Id,
    pub previous: String,
    pub name: String,
    /// The primary first, then its subdomains.
    pub moves: Vec<DomainMove>,
    /// Every state file (root-relative) the rename writes or removes.
    pub files: Vec<String>,
}
