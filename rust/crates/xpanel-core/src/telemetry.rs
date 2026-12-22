//! Host telemetry, service status, quota, reseller usage, web stats,
//! website analytics, and cgroup resource observation mappers.

use crate::{ErrorCode, Limit, Result, XpanelError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

// ---- Host Dashboard Mappers (`packages/core/src/host-dashboard.ts`) -------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccountLimitGap {
    Memory,
    Pids,
    Io,
    Cpu,
    Disk,
}

impl AccountLimitGap {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "memory" => Some(Self::Memory),
            "pids" => Some(Self::Pids),
            "io" => Some(Self::Io),
            "cpu" => Some(Self::Cpu),
            "disk" => Some(Self::Disk),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HostLimitObservationStatus {
    Verified,
    Gaps,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostLimitObservation {
    pub status: HostLimitObservationStatus,
    pub checked_accounts: u64,
    pub unavailable_accounts: u64,
    pub gaps: Vec<AccountLimitGap>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemorySample {
    pub total_bytes: u64,
    pub available_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiskSample {
    pub mount: String,
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub available_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InodeSample {
    pub mount: String,
    pub total: u64,
    pub used: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_on_root: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigCheckSample {
    pub ok: bool,
    pub at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnforcedLimits {
    pub cpu: bool,
    pub memory: bool,
    pub io: bool,
    pub pids: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardHostSample {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load1: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load5: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load15: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cores: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<MemorySample>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk: Option<DiskSample>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inodes: Option<InodeSample>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kernel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uptime_seconds: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel_domain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sampled_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nginx_test: Option<ConfigCheckSample>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apache_test: Option<ConfigCheckSample>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enforced_limits: Option<EnforcedLimits>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_limits: Option<HostLimitObservation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MappedHostService {
    pub name: String,
    pub unit: String,
    pub version: String,
    pub active: bool,
    pub enabled: Option<bool>,
    pub rss_mb: Option<u64>,
    pub role: String,
    pub installed: bool,
    pub checked: bool,
}

// ---- Quota & Resource Usage (`rules/quota.ts`, `rules/resource-usage.ts`, `reseller-usage.ts`)

pub const BYTES_PER_MB: u64 = 1024 * 1024;
pub const MAX_DISK_MB: u64 = 9_007_199_254_740_991 / BYTES_PER_MB; // floor(MAX_SAFE_INTEGER / 1MiB)

pub fn quota_bytes(disk_mb: Limit) -> Result<Option<u64>> {
    match disk_mb {
        Limit::Unlimited => Ok(None),
        Limit::Bounded(mb) => {
            if mb > MAX_DISK_MB {
                return Err(XpanelError::new(
                    ErrorCode::Validation,
                    format!(
                        "disk limit must be an integer of MB between 0 and {MAX_DISK_MB}, or \"unlimited\""
                    ),
                ));
            }
            Ok(Some(mb * BYTES_PER_MB))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ResourceQuantity {
    Number(f64),
    Unlimited,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResourceThreshold {
    Ok,
    Warn,
    Critical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum QuantityAvailability {
    Known,
    Missing,
    Invalid,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceQuantityState {
    pub value: Option<LimitOrFloat>,
    pub availability: QuantityAvailability,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum LimitOrFloat {
    Unlimited(String),
    Number(f64),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum ResourceUsage {
    Unavailable {
        used: ResourceQuantityState,
        limit: ResourceQuantityState,
    },
    Unlimited {
        used: ResourceQuantityState,
        limit: ResourceQuantityState,
    },
    UnboundedAllocation {
        used: ResourceQuantityState,
        limit: ResourceQuantityState,
        threshold: ResourceThreshold,
    },
    ZeroLimit {
        used: ResourceQuantityState,
        limit: ResourceQuantityState,
        exceeded: bool,
    },
    Bounded {
        used: ResourceQuantityState,
        limit: ResourceQuantityState,
        #[serde(rename = "usedValue")]
        used_value: f64,
        #[serde(rename = "limitValue")]
        limit_value: f64,
        percent: Option<f64>,
        #[serde(rename = "fillPercent")]
        fill_percent: f64,
        threshold: ResourceThreshold,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MeasuredTotalState {
    Read,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MeasuredTotal {
    pub state: MeasuredTotalState,
    pub bytes: Option<u64>,
    pub observed_at: Option<String>,
    pub unmeasured: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrafficMeasuredTotal {
    pub state: MeasuredTotalState,
    pub bytes: Option<u64>,
    pub observed_at: Option<String>,
    pub unmeasured: u64,
    pub month: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResellerUsageObservation {
    pub accounts: u64,
    pub disk: MeasuredTotal,
    pub traffic: TrafficMeasuredTotal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountUsageObservation {
    pub disk: MeasuredTotal,
    pub traffic: MeasuredTotal,
}

// ---- Website Analytics (`packages/core/src/website-analytics.ts`) --------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WebsiteAnalyticsWindow {
    #[serde(rename = "1h")]
    OneHour,
    #[serde(rename = "24h")]
    TwentyFourHours,
    #[serde(rename = "7d")]
    SevenDays,
    #[serde(rename = "30d")]
    ThirtyDays,
}

pub const WEBSITE_ANALYTICS_WINDOWS: [WebsiteAnalyticsWindow; 4] = [
    WebsiteAnalyticsWindow::OneHour,
    WebsiteAnalyticsWindow::TwentyFourHours,
    WebsiteAnalyticsWindow::SevenDays,
    WebsiteAnalyticsWindow::ThirtyDays,
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebsiteTrafficBucket {
    pub at: String,
    pub requests: f64,
    pub bytes: f64,
    pub status2xx: f64,
    pub status3xx: f64,
    pub status4xx: f64,
    pub status5xx: f64,
    pub cache_hit: f64,
    pub cache_miss: f64,
    pub cache_bypass: f64,
    pub avg_request_time_ms: f64,
    pub p95_request_time_ms: f64,
    pub avg_upstream_time_ms: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebsiteTopEntry {
    pub key: String,
    pub requests: f64,
    pub bytes: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub errors5xx: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebsiteAnalyticsTotals {
    pub requests: f64,
    pub bytes: f64,
    pub unique_visitors: f64,
    pub cache_hit_ratio_percent: f64,
    pub error_rate_percent: f64,
    pub avg_request_time_ms: f64,
    pub p95_request_time_ms: f64,
    pub avg_upstream_time_ms: f64,
    pub status2xx: f64,
    pub status3xx: f64,
    pub status4xx: f64,
    pub status5xx: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebsiteAnalyticsSnapshot {
    pub domain: String,
    pub account_id: Option<String>,
    pub at: String,
    pub totals: WebsiteAnalyticsTotals,
    pub series: Vec<WebsiteTrafficBucket>,
    pub top_paths: Vec<WebsiteTopEntry>,
    pub top_referrers: Vec<WebsiteTopEntry>,
    pub top_client_ips: Vec<WebsiteTopEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analog: Option<String>,
}

// ---- Web Stats (`packages/core/src/web-stats.ts`) -------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WebStatsEngine {
    Awstats,
    Webalizer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WebStatsGenerator {
    Analog,
    Awstats,
    Webalizer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WebStatsScheme {
    Http,
    Https,
}

impl WebStatsScheme {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WebStatsRunState {
    Updated,
    Failed,
    Unavailable,
    NotEntitled,
    NotSelected,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebStatsRun {
    pub state: WebStatsRunState,
    pub at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebStatsSchemeState {
    pub awstats: Option<WebStatsRun>,
    pub webalizer: Option<WebStatsRun>,
    pub dropped_lines: u64,
    pub lost_bytes: u64,
    pub pending_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebStatsMonthTotals {
    pub month: String,
    pub visits: u64,
    pub unique: u64,
    pub pages: u64,
    pub hits: u64,
    pub bytes: u64,
    pub last_update: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebStatsReport {
    pub month: String,
    pub visits: u64,
    pub unique: u64,
    pub pages: u64,
    pub hits: u64,
    pub bytes: u64,
    pub last_update: Option<String>,
    pub days: Vec<(String, u64, u64, u64, u64)>,
    pub hours: Vec<(u64, u64, u64, u64)>,
    pub countries: Vec<(String, u64, u64, u64)>,
    pub os: Vec<(String, u64)>,
    pub browsers: Vec<(String, u64)>,
    pub status: Vec<(String, u64, u64)>,
    pub urls: Vec<(String, u64, u64, u64, u64)>,
    pub referrers: Vec<(String, u64, u64)>,
    pub robots: Vec<(String, u64, u64)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebStatsEngineAvailability {
    pub installed: bool,
    pub entitled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebStatsViewContext {
    pub account_id: String,
    pub username: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebStatsViewEngines {
    pub analog: WebStatsEngineAvailability,
    pub awstats: WebStatsEngineAvailability,
    pub webalizer: WebStatsEngineAvailability,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebStatsGeoipInfo {
    pub installed: bool,
    pub month: Option<String>,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebStatsScheduleInfo {
    pub interval_hours: Option<f64>,
    pub last_run_at: Option<String>,
    pub next_run_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebStatsChoiceInfo {
    pub choosable: Vec<WebStatsGenerator>,
    pub revision: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebStatsSiteSchemes {
    pub http: WebStatsSchemeState,
    pub https: WebStatsSchemeState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebStatsSiteEntry {
    pub site: String,
    pub names: Vec<String>,
    pub selected: Vec<WebStatsGenerator>,
    pub schemes: WebStatsSiteSchemes,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebStatsSelection {
    pub site: String,
    pub scheme: WebStatsScheme,
    pub month: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebStatsView {
    pub context: WebStatsViewContext,
    pub observed_at: String,
    pub engines: WebStatsViewEngines,
    pub geoip: WebStatsGeoipInfo,
    pub schedule: WebStatsScheduleInfo,
    pub choice: WebStatsChoiceInfo,
    pub sites: Vec<WebStatsSiteEntry>,
    pub selection: Option<WebStatsSelection>,
    pub months: Vec<WebStatsMonthTotals>,
    pub report: Option<WebStatsReport>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebStatsHostEngines {
    pub awstats: bool,
    pub webalizer: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebStatsHostGeoip {
    pub installed: bool,
    pub month: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebStatsHostBandwidth {
    pub last_collected_at: Option<String>,
    pub pending_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebStatsBehindAccount {
    pub username: String,
    pub minutes: Option<u64>,
    pub pending_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebStatsHostStatus {
    pub engines: WebStatsHostEngines,
    pub geoip: WebStatsHostGeoip,
    pub last_run_at: Option<String>,
    pub next_run_at: Option<String>,
    pub running: bool,
    pub bandwidth: Option<WebStatsHostBandwidth>,
    pub behind: Vec<WebStatsBehindAccount>,
}

pub const WEB_STATS_ROWS_MAX: usize = 31;

// ---- Resource Observations (`packages/core/src/rules/resource-observations.ts`) -------------

pub const RESOURCE_SAMPLE_INTERVAL_MS: u64 = 5_000;
pub const RESOURCE_LIVE_STALE_AFTER_MS: u64 = 15_000;
pub const RESOURCE_MAX_ACCOUNTS: usize = 10_000;
pub const RESOURCE_MAX_CPU_IDS_PER_IDENTITY: usize = 8_192;
pub const RESOURCE_MAX_IO_DEVICES_PER_IDENTITY: usize = 4_096;
pub const RESOURCE_MAX_TOTAL_ARRAY_ENTRIES: usize = 250_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResourceUnavailableReason {
    NotSampled,
    WarmingUp,
    CounterReset,
    Missing,
    Invalid,
    Unsupported,
    NoOperations,
    Stale,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FieldAvailability {
    Known,
    NotSampled,
    WarmingUp,
    CounterReset,
    Missing,
    Invalid,
    Unsupported,
    NoOperations,
    Stale,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceFieldObservation {
    pub value: Option<f64>,
    pub availability: FieldAvailability,
    pub unit: String,
    pub basis: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CgroupIdentity {
    pub device: String,
    pub inode: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceSourceIdentity {
    pub boot_id: Option<String>,
    pub online_cpu_ids: Option<Vec<u64>>,
    pub cgroup: Option<CgroupIdentity>,
    pub io_devices: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceReadSpan {
    pub started_monotonic_us: u64,
    pub finished_monotonic_us: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceRateBaseline {
    pub producer_epoch: String,
    pub monotonic_us: u64,
    pub identity: ResourceSourceIdentity,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceConfigurationBinding {
    pub revision: String,
    pub account_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceProducerInfo {
    pub epoch: String,
    pub sequence: u64,
    pub interval_ms: u64,
    pub stale_after_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostResourceObservation {
    pub read_span: ResourceReadSpan,
    pub identity: ResourceSourceIdentity,
    pub previous: Option<ResourceRateBaseline>,
    pub fields: BTreeMap<String, ResourceFieldObservation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CgroupAvailability {
    Present,
    Missing,
    Unsupported,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountResourceObservation {
    pub account_id: String,
    pub cgroup_availability: CgroupAvailability,
    pub read_span: ResourceReadSpan,
    pub identity: ResourceSourceIdentity,
    pub previous: Option<ResourceRateBaseline>,
    pub fields: BTreeMap<String, ResourceFieldObservation>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceObservationSnapshot {
    pub version: u64,
    pub observed_at: String,
    pub producer: ResourceProducerInfo,
    pub read_span: ResourceReadSpan,
    pub configuration: ResourceConfigurationBinding,
    pub host: HostResourceObservation,
    pub accounts: Vec<AccountResourceObservation>,
    pub deferred: BTreeMap<String, ResourceFieldObservation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ObservationFreshness {
    Fresh,
    Stale,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveResourceObservation {
    pub freshness: ObservationFreshness,
    pub age_ms: Option<f64>,
    pub snapshot: ResourceObservationSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CanonicalIoAnalyticsUnavailable {
    pub available: bool,
    pub snapshot: Option<Value>,
    pub reason: String,
    pub field_reasons: BTreeMap<String, String>,
    pub observed_at: Option<String>,
}
