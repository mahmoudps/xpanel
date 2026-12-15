//! Host telemetry, service status, quota, reseller usage, web stats,
//! website analytics, and cgroup resource observation mappers.

use crate::display::{format_isolated_bytes, isolate_ltr};
use crate::i18n::{Locale, MessageValue, translator};
use crate::validation::is_uuid;
use crate::{ErrorCode, Limit, Result, XpanelError};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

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

fn agent_f64(obj: &serde_json::Map<String, Value>, key: &str) -> Option<f64> {
    let v = obj.get(key)?.as_f64()?;
    (v.is_finite() && v >= 0.0).then_some(v)
}

fn agent_u64(obj: &serde_json::Map<String, Value>, key: &str) -> Option<u64> {
    let v = obj.get(key)?;
    if let Some(u) = v.as_u64() {
        return Some(u);
    }
    let f = v.as_f64()?;
    if f.is_finite() && f >= 0.0 && f.fract() == 0.0 && f <= (u64::MAX as f64) {
        Some(f as u64)
    } else {
        None
    }
}

fn agent_text(obj: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    let s = obj.get(key)?.as_str()?;
    if !s.is_empty()
        && s.chars().count() <= 200
        && !s.chars().any(|c| {
            let code = c as u32;
            code <= 0x1f || code == 0x7f
        })
    {
        Some(s.to_string())
    } else {
        None
    }
}

pub fn map_agent_host_info(info: &Value) -> Option<DashboardHostSample> {
    let record = info.as_object()?;
    let load = record.get("load").and_then(Value::as_object);
    let memory = record.get("memory").and_then(Value::as_object);
    let disk = record.get("disk").and_then(Value::as_object);
    let inodes = record.get("inodes").and_then(Value::as_object);
    let identity = record.get("identity").and_then(Value::as_object);

    let mem_sample = memory.and_then(|m| {
        Some(MemorySample {
            total_bytes: agent_u64(m, "totalBytes")?,
            available_bytes: agent_u64(m, "availableBytes")?,
        })
    });

    let disk_sample = disk.and_then(|d| {
        let mount = d.get("mount")?.as_str()?;
        if !mount.starts_with('/') || mount.len() > 200 {
            return None;
        }
        Some(DiskSample {
            mount: mount.to_string(),
            total_bytes: agent_u64(d, "totalBytes")?,
            used_bytes: agent_u64(d, "usedBytes")?,
            available_bytes: agent_u64(d, "availableBytes")?,
        })
    });

    let inode_mount = inodes.and_then(|i| agent_text(i, "mount"));
    let home_on_root = record.get("homeOnRoot").and_then(Value::as_bool) == Some(true)
        || inode_mount.as_deref() == Some("/");

    let inodes_sample = inodes.and_then(|i| {
        let mount = inode_mount?;
        if !mount.starts_with('/') {
            return None;
        }
        let total = agent_u64(i, "total")?;
        let used = agent_u64(i, "used")?;
        if used > total {
            return None;
        }
        Some(InodeSample {
            mount,
            total,
            used,
            home_on_root: home_on_root.then_some(true),
        })
    });

    let uptime_seconds = identity
        .and_then(|id| agent_f64(id, "uptimeSeconds"))
        .map(|u| u.floor() as u64);
    let cores = identity
        .and_then(|id| agent_u64(id, "cores"))
        .and_then(|c| (1..=4096).contains(&c).then_some(c as u32));

    let config_checks = record.get("configChecks").and_then(Value::as_object);
    let config_check = |name: &str| -> Option<ConfigCheckSample> {
        let check = config_checks?.get(name)?.as_object()?;
        let ok = check.get("ok")?.as_bool()?;
        let at = agent_text(check, "at")?;
        OffsetDateTime::parse(&at, &Rfc3339).ok()?;
        Some(ConfigCheckSample { ok, at })
    };

    let sampled_at =
        agent_text(record, "sampledAt").filter(|s| OffsetDateTime::parse(s, &Rfc3339).is_ok());

    let enforced_limits = identity
        .and_then(|id| id.get("enforcedLimits"))
        .and_then(Value::as_object)
        .and_then(|lim| {
            Some(EnforcedLimits {
                cpu: lim.get("cpu")?.as_bool()?,
                memory: lim.get("memory")?.as_bool()?,
                io: lim.get("io")?.as_bool()?,
                pids: lim.get("pids")?.as_bool()?,
            })
        });

    let observed_limits = identity
        .and_then(|id| id.get("observedLimits"))
        .and_then(Value::as_object)
        .and_then(|obs| {
            let checked = agent_u64(obs, "checkedAccounts")?;
            let unread = agent_u64(obs, "unavailableAccounts")?;
            let raw_gaps = obs.get("gaps")?.as_array()?;
            let mut gaps = Vec::with_capacity(raw_gaps.len());
            for g in raw_gaps {
                gaps.push(AccountLimitGap::parse(g.as_str()?)?);
            }
            let status_str = obs.get("status")?.as_str()?;
            let status = match status_str {
                "unavailable" => HostLimitObservationStatus::Unavailable,
                "verified" if checked > 0 && unread == 0 && gaps.is_empty() => {
                    HostLimitObservationStatus::Verified
                }
                "gaps" if checked > 0 && unread == 0 && !gaps.is_empty() => {
                    HostLimitObservationStatus::Gaps
                }
                _ => return None,
            };
            Some(HostLimitObservation {
                status,
                checked_accounts: checked,
                unavailable_accounts: unread,
                gaps,
            })
        });

    Some(DashboardHostSample {
        hostname: identity.and_then(|id| agent_text(id, "hostname")),
        load1: load.and_then(|l| agent_f64(l, "load1")),
        load5: load.and_then(|l| agent_f64(l, "load5")),
        load15: load.and_then(|l| agent_f64(l, "load15")),
        cores,
        cpu_model: identity.and_then(|id| agent_text(id, "model")),
        memory: mem_sample,
        disk: disk_sample,
        inodes: inodes_sample,
        system: identity.and_then(|id| agent_text(id, "system")),
        kernel: identity.and_then(|id| agent_text(id, "kernel")),
        uptime_seconds,
        engine: identity.and_then(|id| agent_text(id, "engine")),
        panel_version: identity.and_then(|id| agent_text(id, "version")),
        panel_domain: identity.and_then(|id| agent_text(id, "panelDomain")),
        sampled_at,
        nginx_test: config_check("nginx"),
        apache_test: config_check("apache"),
        enforced_limits,
        observed_limits,
    })
}

pub fn map_agent_services(payload: &Value) -> Option<Vec<MappedHostService>> {
    let services = payload.as_object()?.get("services")?.as_array()?;
    let mut out = Vec::new();
    for row in services {
        let Some(service) = row.as_object() else {
            continue;
        };
        let Some(label) = service.get("label").and_then(Value::as_str) else {
            continue;
        };
        if label.is_empty() || label.chars().count() > 80 {
            continue;
        }
        let state = service.get("state").and_then(Value::as_str).unwrap_or("");
        let installed = matches!(state, "active" | "inactive" | "failed");
        let checked = installed || state == "not-installed";
        let unit = service
            .get("unit")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        out.push(MappedHostService {
            name: label.to_string(),
            unit,
            version: String::new(),
            active: state == "active",
            enabled: None,
            rss_mb: None,
            role: String::new(),
            installed,
            checked,
        });
    }
    Some(out)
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

pub fn remaining_bytes(used_bytes: u64, disk_mb: Limit) -> Result<Option<u64>> {
    Ok(quota_bytes(disk_mb)?.map(|cap| cap.saturating_sub(used_bytes)))
}

pub fn assert_upload_within_quota(
    used_bytes: u64,
    incoming_bytes: u64,
    disk_mb: Limit,
) -> Result<()> {
    let Some(cap) = quota_bytes(disk_mb)? else {
        return Ok(());
    };
    if (used_bytes as u128) + (incoming_bytes as u128) > (cap as u128) {
        let mut detail = BTreeMap::new();
        detail.insert("what".to_string(), Value::String("disk".to_string()));
        detail.insert("usedBytes".to_string(), Value::Number(used_bytes.into()));
        detail.insert(
            "incomingBytes".to_string(),
            Value::Number(incoming_bytes.into()),
        );
        detail.insert("limitBytes".to_string(), Value::Number(cap.into()));
        detail.insert(
            "remainingBytes".to_string(),
            Value::Number(cap.saturating_sub(used_bytes).into()),
        );
        return Err(XpanelError::with_detail(
            ErrorCode::LimitExceeded,
            format!(
                "upload of {incoming_bytes} bytes exceeds the disk quota ({used_bytes} of {cap} bytes used)"
            ),
            detail,
        ));
    }
    Ok(())
}

pub fn usage_percent(used_bytes: u64, disk_mb: Limit) -> Result<Option<f64>> {
    let Some(cap) = quota_bytes(disk_mb)? else {
        return Ok(None);
    };
    if cap == 0 {
        return Ok(Some(if used_bytes == 0 { 0.0 } else { 100.0 }));
    }
    Ok(Some(
        ((used_bytes as f64 / cap as f64) * 10_000.0).round() / 100.0,
    ))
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

fn quantity_state(input: Option<&Value>) -> ResourceQuantityState {
    match input {
        None | Some(Value::Null) => ResourceQuantityState {
            value: None,
            availability: QuantityAvailability::Missing,
        },
        Some(Value::String(s)) if s == "unlimited" => ResourceQuantityState {
            value: Some(LimitOrFloat::Unlimited("unlimited".to_string())),
            availability: QuantityAvailability::Known,
        },
        Some(Value::Number(n)) => {
            if let Some(f) = n.as_f64()
                && f.is_finite()
                && (0.0..=9_007_199_254_740_991.0).contains(&f)
            {
                let v = if f == 0.0 { 0.0 } else { f };
                ResourceQuantityState {
                    value: Some(LimitOrFloat::Number(v)),
                    availability: QuantityAvailability::Known,
                }
            } else {
                ResourceQuantityState {
                    value: None,
                    availability: QuantityAvailability::Invalid,
                }
            }
        }
        _ => ResourceQuantityState {
            value: None,
            availability: QuantityAvailability::Invalid,
        },
    }
}

pub fn resolve_resource_usage(
    used_input: Option<&Value>,
    limit_input: Option<&Value>,
) -> ResourceUsage {
    let used = quantity_state(used_input);
    let limit = quantity_state(limit_input);
    if used.availability != QuantityAvailability::Known
        || limit.availability != QuantityAvailability::Known
    {
        return ResourceUsage::Unavailable { used, limit };
    }
    if matches!(limit.value, Some(LimitOrFloat::Unlimited(_))) {
        return ResourceUsage::Unlimited { used, limit };
    }
    if matches!(used.value, Some(LimitOrFloat::Unlimited(_))) {
        return ResourceUsage::UnboundedAllocation {
            used,
            limit,
            threshold: ResourceThreshold::Critical,
        };
    }
    let (Some(LimitOrFloat::Number(used_val)), Some(LimitOrFloat::Number(limit_val))) =
        (&used.value, &limit.value)
    else {
        return ResourceUsage::Unavailable { used, limit };
    };
    let used_val = *used_val;
    let limit_val = *limit_val;
    if limit_val == 0.0 {
        return ResourceUsage::ZeroLimit {
            used,
            limit,
            exceeded: used_val > 0.0,
        };
    }
    let ratio = used_val / limit_val;
    let percent_raw = ratio * 100.0;
    let percent = percent_raw.is_finite().then_some(percent_raw);
    let fill_percent = (ratio * 100.0).min(100.0);
    let threshold = if ratio >= 0.95 {
        ResourceThreshold::Critical
    } else if ratio >= 0.8 {
        ResourceThreshold::Warn
    } else {
        ResourceThreshold::Ok
    };
    ResourceUsage::Bounded {
        used,
        limit,
        used_value: used_val,
        limit_value: limit_val,
        percent,
        fill_percent,
        threshold,
    }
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

pub fn utc_minute(iso: &str) -> String {
    let prefix: String = iso.chars().take(16).collect();
    format!("{} UTC", prefix.replace('T', " "))
}

pub fn measured_total_text(total: Option<&MeasuredTotal>, locale: Locale) -> String {
    let t = translator(locale);
    let Some(total) = total else {
        return t.t("Unavailable");
    };
    if total.state != MeasuredTotalState::Read || total.observed_at.is_none() {
        return t.t("Unavailable on this host");
    }
    let observed_at = total.observed_at.as_deref().unwrap_or("");
    let Some(bytes) = total.bytes else {
        let mut values = BTreeMap::new();
        values.insert(
            "time".to_string(),
            MessageValue::Str(isolate_ltr(&utc_minute(observed_at))),
        );
        return t.t_with("Not measured, observed {time}", &values);
    };
    let mut values = BTreeMap::new();
    values.insert(
        "size".to_string(),
        MessageValue::Str(format_isolated_bytes(bytes as f64, false)),
    );
    values.insert(
        "time".to_string(),
        MessageValue::Str(isolate_ltr(&utc_minute(observed_at))),
    );
    let value = t.t_with("{size}, observed {time}", &values);
    if total.unmeasured > 0 {
        let mut count_vals = BTreeMap::new();
        count_vals.insert(
            "count".to_string(),
            MessageValue::Int(total.unmeasured as i64),
        );
        let tail = t.t_with(
            "{count, plural, one {({count} account not measured)} other {({count} accounts not measured)}}",
            &count_vals,
        );
        format!("{value} {tail}")
    } else {
        value
    }
}

// ---- Monitoring Alerts (`packages/core/src/monitoring-alerts.ts`) ---------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitoringAlertRow {
    pub id: &'static str,
    pub title: &'static str,
    pub unit: Option<&'static str>,
}

pub const MONITORING_ALERT_ROWS: [MonitoringAlertRow; 10] = [
    MonitoringAlertRow {
        id: "load",
        title: "Load per processor",
        unit: Some("per processor"),
    },
    MonitoringAlertRow {
        id: "memory",
        title: "Available memory",
        unit: Some("% available"),
    },
    MonitoringAlertRow {
        id: "swap",
        title: "Swap use",
        unit: Some("% used"),
    },
    MonitoringAlertRow {
        id: "disk-space",
        title: "Disk space per filesystem",
        unit: Some("% used"),
    },
    MonitoringAlertRow {
        id: "disk-inodes",
        title: "Inodes per filesystem",
        unit: Some("% used"),
    },
    MonitoringAlertRow {
        id: "services",
        title: "Failed services",
        unit: None,
    },
    MonitoringAlertRow {
        id: "drift",
        title: "Configuration drift",
        unit: None,
    },
    MonitoringAlertRow {
        id: "certificates",
        title: "Certificates expiring",
        unit: Some("days left"),
    },
    MonitoringAlertRow {
        id: "reboot",
        title: "Reboot required",
        unit: None,
    },
    MonitoringAlertRow {
        id: "bandwidth",
        title: "Monthly bandwidth per account",
        unit: Some("% of plan limit"),
    },
];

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

fn supplied_count(v: Option<&Value>) -> Option<f64> {
    let f = v?.as_f64()?;
    if f.is_finite() && (0.0..=9_007_199_254_740_991.0).contains(&f) {
        Some(f)
    } else {
        None
    }
}

fn supplied_instant(v: Option<&Value>) -> Option<String> {
    let s = v?.as_str()?;
    if !s.is_empty() && s.len() <= 64 && OffsetDateTime::parse(s, &Rfc3339).is_ok() {
        Some(s.to_string())
    } else {
        None
    }
}

fn parse_top_entries(value: Option<&Value>) -> Option<Vec<WebsiteTopEntry>> {
    let arr = value?.as_array()?;
    if arr.len() > 500 {
        return None;
    }
    let mut entries = Vec::with_capacity(arr.len());
    for item in arr {
        let row = item.as_object()?;
        let key = row.get("key")?.as_str()?;
        if key.is_empty() || key.chars().count() > 2048 {
            return None;
        }
        let requests = supplied_count(row.get("requests"))?;
        let bytes = supplied_count(row.get("bytes"))?;
        let errors5xx = match row.get("errors5xx") {
            None => None,
            Some(v) => Some(supplied_count(Some(v))?),
        };
        let country = match row.get("country") {
            None => None,
            Some(v) => {
                let s = v.as_str()?;
                if s.len() != 2 || !s.bytes().all(|b| b.is_ascii_uppercase()) {
                    return None;
                }
                Some(s.to_string())
            }
        };
        entries.push(WebsiteTopEntry {
            key: key.to_string(),
            requests,
            bytes,
            errors5xx,
            country,
        });
    }
    Some(entries)
}

pub fn parse_website_analytics_snapshot(
    input: &Value,
    expected_domain: Option<&str>,
    expected_account_id: Option<&str>,
) -> Option<WebsiteAnalyticsSnapshot> {
    let row = input.as_object()?;
    let domain = row.get("domain")?.as_str()?;
    if domain.is_empty() || domain.chars().count() > 253 {
        return None;
    }
    let account_id = match row.get("accountId")? {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        _ => return None,
    };
    if expected_domain.is_some_and(|exp| exp != domain) {
        return None;
    }
    if expected_account_id.is_some_and(|exp| account_id.as_deref() != Some(exp)) {
        return None;
    }
    let at = supplied_instant(row.get("at"))?;
    let totals_obj = row.get("totals")?.as_object()?;
    let totals = WebsiteAnalyticsTotals {
        requests: supplied_count(totals_obj.get("requests"))?,
        bytes: supplied_count(totals_obj.get("bytes"))?,
        unique_visitors: supplied_count(totals_obj.get("uniqueVisitors"))?,
        cache_hit_ratio_percent: supplied_count(totals_obj.get("cacheHitRatioPercent"))?,
        error_rate_percent: supplied_count(totals_obj.get("errorRatePercent"))?,
        avg_request_time_ms: supplied_count(totals_obj.get("avgRequestTimeMs"))?,
        p95_request_time_ms: supplied_count(totals_obj.get("p95RequestTimeMs"))?,
        avg_upstream_time_ms: supplied_count(totals_obj.get("avgUpstreamTimeMs"))?,
        status2xx: supplied_count(totals_obj.get("status2xx"))?,
        status3xx: supplied_count(totals_obj.get("status3xx"))?,
        status4xx: supplied_count(totals_obj.get("status4xx"))?,
        status5xx: supplied_count(totals_obj.get("status5xx"))?,
    };
    if totals.cache_hit_ratio_percent > 100.0 || totals.error_rate_percent > 100.0 {
        return None;
    }
    let raw_series = row.get("series")?.as_array()?;
    if raw_series.len() > 2000 {
        return None;
    }
    let mut series = Vec::with_capacity(raw_series.len());
    for item in raw_series {
        let b = item.as_object()?;
        series.push(WebsiteTrafficBucket {
            at: supplied_instant(b.get("at"))?,
            requests: supplied_count(b.get("requests"))?,
            bytes: supplied_count(b.get("bytes"))?,
            status2xx: supplied_count(b.get("status2xx"))?,
            status3xx: supplied_count(b.get("status3xx"))?,
            status4xx: supplied_count(b.get("status4xx"))?,
            status5xx: supplied_count(b.get("status5xx"))?,
            cache_hit: supplied_count(b.get("cacheHit"))?,
            cache_miss: supplied_count(b.get("cacheMiss"))?,
            cache_bypass: supplied_count(b.get("cacheBypass"))?,
            avg_request_time_ms: supplied_count(b.get("avgRequestTimeMs"))?,
            p95_request_time_ms: supplied_count(b.get("p95RequestTimeMs"))?,
            avg_upstream_time_ms: supplied_count(b.get("avgUpstreamTimeMs"))?,
        });
    }
    let top_paths = parse_top_entries(row.get("topPaths"))?;
    let top_referrers = parse_top_entries(row.get("topReferrers"))?;
    let top_client_ips = parse_top_entries(row.get("topClientIps"))?;
    let analog = if row.get("analog").and_then(Value::as_str) == Some("off") {
        Some("off".to_string())
    } else {
        None
    };

    Some(WebsiteAnalyticsSnapshot {
        domain: domain.to_string(),
        account_id,
        at,
        totals,
        series,
        top_paths,
        top_referrers,
        top_client_ips,
        analog,
    })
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

fn ws_instant(v: Option<&Value>) -> Option<String> {
    let s = v?.as_str()?;
    if s.len() <= 40 && OffsetDateTime::parse(s, &Rfc3339).is_ok() {
        Some(s.to_string())
    } else {
        None
    }
}

fn ws_month(v: Option<&Value>) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let s = v?.as_str()?;
    let re = RE.get_or_init(|| Regex::new(r"^\d{4}-(0[1-9]|1[0-2])$").expect("valid month re"));
    re.is_match(s).then(|| s.to_string())
}

fn ws_site(v: Option<&Value>) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let s = v?.as_str()?;
    let re = RE.get_or_init(|| Regex::new(r"^[a-z0-9*.-]+$").expect("valid site re"));
    (!s.is_empty() && s.len() <= 253 && re.is_match(s)).then(|| s.to_string())
}

fn ws_key(v: Option<&Value>, max: usize) -> Option<String> {
    let s = v?.as_str()?;
    if !s.is_empty()
        && s.chars().count() <= max
        && !s.chars().any(|c| {
            let code = c as u32;
            code <= 0x1f || code == 0x7f
        })
    {
        Some(s.to_string())
    } else {
        None
    }
}

fn ws_count(v: Option<&Value>) -> Option<u64> {
    v?.as_u64()
}

fn ws_run(v: Option<&Value>) -> Option<Option<WebStatsRun>> {
    let val = v?;
    if val.is_null() {
        return Some(None);
    }
    let obj = val.as_object()?;
    let state = match obj.get("state")?.as_str()? {
        "updated" => WebStatsRunState::Updated,
        "failed" => WebStatsRunState::Failed,
        "unavailable" => WebStatsRunState::Unavailable,
        "not-entitled" => WebStatsRunState::NotEntitled,
        "not-selected" => WebStatsRunState::NotSelected,
        _ => return None,
    };
    let at = ws_instant(obj.get("at"))?;
    let reason = match obj.get("reason") {
        None => None,
        Some(r) => Some(ws_key(Some(r), 200)?),
    };
    Some(Some(WebStatsRun { state, at, reason }))
}

fn ws_engine_list(v: Option<&Value>) -> Option<Vec<WebStatsGenerator>> {
    let arr = v?.as_array()?;
    if arr.len() > 3 {
        return None;
    }
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        out.push(match item.as_str()? {
            "analog" => WebStatsGenerator::Analog,
            "awstats" => WebStatsGenerator::Awstats,
            "webalizer" => WebStatsGenerator::Webalizer,
            _ => return None,
        });
    }
    Some(out)
}

fn ws_scheme_state(v: Option<&Value>) -> Option<WebStatsSchemeState> {
    let obj = v?.as_object()?;
    Some(WebStatsSchemeState {
        awstats: ws_run(obj.get("awstats"))?,
        webalizer: ws_run(obj.get("webalizer"))?,
        dropped_lines: ws_count(obj.get("droppedLines"))?,
        lost_bytes: ws_count(obj.get("lostBytes"))?,
        pending_bytes: ws_count(obj.get("pendingBytes"))?,
    })
}

fn ws_month_totals(v: Option<&Value>) -> Option<WebStatsMonthTotals> {
    let obj = v?.as_object()?;
    let last_update = match obj.get("lastUpdate")? {
        Value::Null => None,
        other => Some(ws_instant(Some(other))?),
    };
    Some(WebStatsMonthTotals {
        month: ws_month(obj.get("month"))?,
        visits: ws_count(obj.get("visits"))?,
        unique: ws_count(obj.get("unique"))?,
        pages: ws_count(obj.get("pages"))?,
        hits: ws_count(obj.get("hits"))?,
        bytes: ws_count(obj.get("bytes"))?,
        last_update,
    })
}

fn ws_report(v: Option<&Value>) -> Option<WebStatsReport> {
    let totals = ws_month_totals(v)?;
    let obj = v?.as_object()?;

    type WebStatsRow4U = (String, u64, u64, u64, u64);

    let parse_rows_4u =
        |field: &str, check_key: fn(&Value) -> Option<String>| -> Option<Vec<WebStatsRow4U>> {
            let arr = obj.get(field)?.as_array()?;
            if arr.len() > WEB_STATS_ROWS_MAX {
                return None;
            }
            arr.iter()
                .map(|r| {
                    let row = r.as_array()?;
                    if row.len() != 5 {
                        return None;
                    }
                    Some((
                        check_key(&row[0])?,
                        row[1].as_u64()?,
                        row[2].as_u64()?,
                        row[3].as_u64()?,
                        row[4].as_u64()?,
                    ))
                })
                .collect()
        };

    let parse_rows_3u = |field: &str,
                         check_key: fn(&Value) -> Option<String>|
     -> Option<Vec<(String, u64, u64, u64)>> {
        let arr = obj.get(field)?.as_array()?;
        if arr.len() > WEB_STATS_ROWS_MAX {
            return None;
        }
        arr.iter()
            .map(|r| {
                let row = r.as_array()?;
                if row.len() != 4 {
                    return None;
                }
                Some((
                    check_key(&row[0])?,
                    row[1].as_u64()?,
                    row[2].as_u64()?,
                    row[3].as_u64()?,
                ))
            })
            .collect()
    };

    let parse_rows_2u =
        |field: &str, check_key: fn(&Value) -> Option<String>| -> Option<Vec<(String, u64, u64)>> {
            let arr = obj.get(field)?.as_array()?;
            if arr.len() > WEB_STATS_ROWS_MAX {
                return None;
            }
            arr.iter()
                .map(|r| {
                    let row = r.as_array()?;
                    if row.len() != 3 {
                        return None;
                    }
                    Some((check_key(&row[0])?, row[1].as_u64()?, row[2].as_u64()?))
                })
                .collect()
        };

    let parse_rows_1u =
        |field: &str, check_key: fn(&Value) -> Option<String>| -> Option<Vec<(String, u64)>> {
            let arr = obj.get(field)?.as_array()?;
            if arr.len() > WEB_STATS_ROWS_MAX {
                return None;
            }
            arr.iter()
                .map(|r| {
                    let row = r.as_array()?;
                    if row.len() != 2 {
                        return None;
                    }
                    Some((check_key(&row[0])?, row[1].as_u64()?))
                })
                .collect()
        };

    fn check_day(v: &Value) -> Option<String> {
        static RE: OnceLock<Regex> = OnceLock::new();
        let s = v.as_str()?;
        let re = RE.get_or_init(|| Regex::new(r"^\d{4}-\d{2}-\d{2}$").expect("valid day re"));
        re.is_match(s).then(|| s.to_string())
    }
    fn check_key_64(v: &Value) -> Option<String> {
        ws_key(Some(v), 64)
    }
    fn check_key_512(v: &Value) -> Option<String> {
        ws_key(Some(v), 512)
    }
    fn check_status(v: &Value) -> Option<String> {
        let s = v.as_str()?;
        (s.len() == 3 && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.to_string())
    }

    let raw_hours = obj.get("hours")?.as_array()?;
    if raw_hours.len() > WEB_STATS_ROWS_MAX {
        return None;
    }
    let mut hours = Vec::with_capacity(raw_hours.len());
    for r in raw_hours {
        let row = r.as_array()?;
        if row.len() != 4 {
            return None;
        }
        let h = row[0].as_u64()?;
        if h >= 24 {
            return None;
        }
        hours.push((h, row[1].as_u64()?, row[2].as_u64()?, row[3].as_u64()?));
    }

    Some(WebStatsReport {
        month: totals.month,
        visits: totals.visits,
        unique: totals.unique,
        pages: totals.pages,
        hits: totals.hits,
        bytes: totals.bytes,
        last_update: totals.last_update,
        days: parse_rows_4u("days", check_day)?,
        hours,
        countries: parse_rows_3u("countries", check_key_64)?,
        os: parse_rows_1u("os", check_key_64)?,
        browsers: parse_rows_1u("browsers", check_key_64)?,
        status: parse_rows_2u("status", check_status)?,
        urls: parse_rows_4u("urls", check_key_512)?,
        referrers: parse_rows_2u("referrers", check_key_512)?,
        robots: parse_rows_2u("robots", check_key_64)?,
    })
}

pub fn parse_web_stats_view(
    raw: &Value,
    owner_account_id: &str,
    owner_username: Option<&str>,
) -> Option<WebStatsView> {
    let obj = raw.as_object()?;
    let ctx_obj = obj.get("context")?.as_object()?;
    let account_id = ctx_obj.get("accountId")?.as_str()?;
    let username = ctx_obj.get("username")?.as_str()?;
    if account_id != owner_account_id || owner_username.is_some_and(|u| u != username) {
        return None;
    }
    let observed_at = ws_instant(obj.get("observedAt"))?;
    let engines_obj = obj.get("engines")?.as_object()?;
    let parse_avail = |k: &str| -> Option<WebStatsEngineAvailability> {
        let e = engines_obj.get(k)?.as_object()?;
        Some(WebStatsEngineAvailability {
            installed: e.get("installed")?.as_bool()?,
            entitled: e.get("entitled")?.as_bool()?,
        })
    };
    let engines = WebStatsViewEngines {
        analog: parse_avail("analog")?,
        awstats: parse_avail("awstats")?,
        webalizer: parse_avail("webalizer")?,
    };
    let geoip_obj = obj.get("geoip")?.as_object()?;
    let geoip = WebStatsGeoipInfo {
        installed: geoip_obj.get("installed")?.as_bool()?,
        month: match geoip_obj.get("month")? {
            Value::Null => None,
            v => Some(ws_month(Some(v))?),
        },
        source: ws_key(geoip_obj.get("source"), 100)?,
    };
    let choice_obj = obj.get("choice")?.as_object()?;
    let choice = WebStatsChoiceInfo {
        choosable: ws_engine_list(choice_obj.get("choosable"))?,
        revision: match choice_obj.get("revision")? {
            Value::Null => None,
            Value::String(s)
                if s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) =>
            {
                Some(s.clone())
            }
            _ => return None,
        },
    };
    let sched_obj = obj.get("schedule")?.as_object()?;
    let interval_hours = match sched_obj.get("intervalHours")? {
        Value::Null => None,
        v => {
            let f = v.as_f64()?;
            if f.is_finite() && f > 0.0 {
                Some(f)
            } else {
                return None;
            }
        }
    };
    let schedule = WebStatsScheduleInfo {
        interval_hours,
        last_run_at: match sched_obj.get("lastRunAt")? {
            Value::Null => None,
            v => Some(ws_instant(Some(v))?),
        },
        next_run_at: match sched_obj.get("nextRunAt")? {
            Value::Null => None,
            v => Some(ws_instant(Some(v))?),
        },
    };
    let raw_sites = obj.get("sites")?.as_array()?;
    if raw_sites.len() > 2000 {
        return None;
    }
    let mut sites = Vec::with_capacity(raw_sites.len());
    for s in raw_sites {
        let s_obj = s.as_object()?;
        let site = ws_site(s_obj.get("site"))?;
        let raw_names = s_obj.get("names")?.as_array()?;
        if raw_names.len() > 100 {
            return None;
        }
        let mut names = Vec::with_capacity(raw_names.len());
        for n in raw_names {
            names.push(ws_site(Some(n))?);
        }
        let selected = ws_engine_list(s_obj.get("selected"))?;
        let schemes_obj = s_obj.get("schemes")?.as_object()?;
        sites.push(WebStatsSiteEntry {
            site,
            names,
            selected,
            schemes: WebStatsSiteSchemes {
                http: ws_scheme_state(schemes_obj.get("http"))?,
                https: ws_scheme_state(schemes_obj.get("https"))?,
            },
        });
    }
    let selection = match obj.get("selection")? {
        Value::Null => None,
        v => {
            let sel = v.as_object()?;
            let site = ws_site(sel.get("site"))?;
            if !sites.iter().any(|s| s.site == site) {
                return None;
            }
            let scheme = match sel.get("scheme")?.as_str()? {
                "http" => WebStatsScheme::Http,
                "https" => WebStatsScheme::Https,
                _ => return None,
            };
            Some(WebStatsSelection {
                site,
                scheme,
                month: ws_month(sel.get("month"))?,
            })
        }
    };
    let raw_months = obj.get("months")?.as_array()?;
    if raw_months.len() > 24 {
        return None;
    }
    let mut months = Vec::with_capacity(raw_months.len());
    for m in raw_months {
        months.push(ws_month_totals(Some(m))?);
    }
    let report = match obj.get("report")? {
        Value::Null => None,
        v => Some(ws_report(Some(v))?),
    };

    Some(WebStatsView {
        context: WebStatsViewContext {
            account_id: account_id.to_string(),
            username: username.to_string(),
        },
        observed_at,
        engines,
        geoip,
        schedule,
        choice,
        sites,
        selection,
        months,
        report,
    })
}

pub fn parse_web_stats_host_status(raw: &Value) -> Option<WebStatsHostStatus> {
    let obj = raw.as_object()?;
    let eng = obj.get("engines")?.as_object()?;
    let engines = WebStatsHostEngines {
        awstats: eng.get("awstats")?.as_bool()?,
        webalizer: eng.get("webalizer")?.as_bool()?,
    };
    let geo = obj.get("geoip")?.as_object()?;
    let geoip = WebStatsHostGeoip {
        installed: geo.get("installed")?.as_bool()?,
        month: match geo.get("month")? {
            Value::Null => None,
            v => Some(ws_month(Some(v))?),
        },
    };
    let last_run_at = match obj.get("lastRunAt")? {
        Value::Null => None,
        v => Some(ws_instant(Some(v))?),
    };
    let next_run_at = match obj.get("nextRunAt")? {
        Value::Null => None,
        v => Some(ws_instant(Some(v))?),
    };
    let running = obj.get("running")?.as_bool()?;
    let bandwidth = match obj.get("bandwidth")? {
        Value::Null => None,
        v => {
            let bw = v.as_object()?;
            Some(WebStatsHostBandwidth {
                last_collected_at: match bw.get("lastCollectedAt")? {
                    Value::Null => None,
                    ts => Some(ws_instant(Some(ts))?),
                },
                pending_bytes: ws_count(bw.get("pendingBytes"))?,
            })
        }
    };
    static USER_RE: OnceLock<Regex> = OnceLock::new();
    let user_re =
        USER_RE.get_or_init(|| Regex::new(r"^[a-z][a-z0-9]{0,15}$").expect("valid user re"));
    let raw_behind = obj.get("behind")?.as_array()?;
    if raw_behind.len() > 200 {
        return None;
    }
    let mut behind = Vec::with_capacity(raw_behind.len());
    for item in raw_behind {
        let r = item.as_object()?;
        let username = r.get("username")?.as_str()?;
        if !user_re.is_match(username) {
            return None;
        }
        let minutes = match r.get("minutes")? {
            Value::Null => None,
            v => Some(ws_count(Some(v))?),
        };
        behind.push(WebStatsBehindAccount {
            username: username.to_string(),
            minutes,
            pending_bytes: ws_count(r.get("pendingBytes"))?,
        });
    }
    Some(WebStatsHostStatus {
        engines,
        geoip,
        last_run_at,
        next_run_at,
        running,
        bandwidth,
        behind,
    })
}

pub fn web_stats_run_label(run: Option<&WebStatsRun>, locale: Locale) -> String {
    let msgid = match run {
        None => "Not generated yet",
        Some(r) => match r.state {
            WebStatsRunState::Updated => "Updated",
            WebStatsRunState::Failed => "Last run failed",
            WebStatsRunState::Unavailable => "Not installed on this server",
            WebStatsRunState::NotSelected => "Turned off for this site",
            WebStatsRunState::NotEntitled => "Not included in your plan",
        },
    };
    translator(locale).t(msgid)
}

pub fn webalizer_report_href(site: &str, scheme: WebStatsScheme) -> String {
    let encoded: String = url::form_urlencoded::byte_serialize(site.as_bytes()).collect();
    format!(
        "/api/account/web-stats/webalizer/{}/{encoded}/index.html",
        scheme.as_str()
    )
}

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

fn obs_invalid(path: &str) -> XpanelError {
    let mut detail = BTreeMap::new();
    detail.insert("path".to_string(), Value::String(path.to_string()));
    XpanelError::with_detail(
        ErrorCode::Validation,
        "invalid resource observation",
        detail,
    )
}

#[derive(Clone, Copy)]
enum RateKind {
    Cpu,
    Io,
}

#[derive(Clone, Copy)]
struct ObsFieldDef {
    name: &'static str,
    unit: &'static str,
    basis: &'static str,
    integer: bool,
    maximum: Option<f64>,
    rate: Option<RateKind>,
    deferred: bool,
    latency: bool,
}

const HOST_OBS_DEFS: [ObsFieldDef; 6] = [
    ObsFieldDef {
        name: "cpuBusyPercent",
        unit: "percent",
        basis: "whole-host-excluding-idle-and-iowait",
        integer: false,
        maximum: Some(100.0),
        rate: Some(RateKind::Cpu),
        deferred: false,
        latency: false,
    },
    ObsFieldDef {
        name: "memoryUsedBytes",
        unit: "bytes",
        basis: "host-memtotal-minus-memavailable",
        integer: true,
        maximum: None,
        rate: None,
        deferred: false,
        latency: false,
    },
    ObsFieldDef {
        name: "memoryTotalBytes",
        unit: "bytes",
        basis: "host-memtotal",
        integer: true,
        maximum: None,
        rate: None,
        deferred: false,
        latency: false,
    },
    ObsFieldDef {
        name: "loadAvg1m",
        unit: "load",
        basis: "host-loadavg-1m",
        integer: false,
        maximum: None,
        rate: None,
        deferred: false,
        latency: false,
    },
    ObsFieldDef {
        name: "ioPressureSomeAvg10",
        unit: "percent",
        basis: "host-io-psi-some-avg10",
        integer: false,
        maximum: Some(100.0),
        rate: None,
        deferred: false,
        latency: false,
    },
    ObsFieldDef {
        name: "ioPressureFullAvg10",
        unit: "percent",
        basis: "host-io-psi-full-avg10",
        integer: false,
        maximum: Some(100.0),
        rate: None,
        deferred: false,
        latency: false,
    },
];

const ACCOUNT_OBS_DEFS: [ObsFieldDef; 7] = [
    ObsFieldDef {
        name: "cpuPercent",
        unit: "percent",
        basis: "cgroup-usage-of-one-core",
        integer: false,
        maximum: None,
        rate: Some(RateKind::Cpu),
        deferred: false,
        latency: false,
    },
    ObsFieldDef {
        name: "memoryCurrentBytes",
        unit: "bytes",
        basis: "cgroup-memory-current",
        integer: true,
        maximum: None,
        rate: None,
        deferred: false,
        latency: false,
    },
    ObsFieldDef {
        name: "pidsCurrent",
        unit: "count",
        basis: "cgroup-pids-current",
        integer: true,
        maximum: None,
        rate: None,
        deferred: false,
        latency: false,
    },
    ObsFieldDef {
        name: "readBytesPerSec",
        unit: "bytes/second",
        basis: "cgroup-read-byte-delta",
        integer: false,
        maximum: None,
        rate: Some(RateKind::Io),
        deferred: false,
        latency: false,
    },
    ObsFieldDef {
        name: "writeBytesPerSec",
        unit: "bytes/second",
        basis: "cgroup-write-byte-delta",
        integer: false,
        maximum: None,
        rate: Some(RateKind::Io),
        deferred: false,
        latency: false,
    },
    ObsFieldDef {
        name: "readIops",
        unit: "operations/second",
        basis: "cgroup-read-operation-delta",
        integer: false,
        maximum: None,
        rate: Some(RateKind::Io),
        deferred: false,
        latency: false,
    },
    ObsFieldDef {
        name: "writeIops",
        unit: "operations/second",
        basis: "cgroup-write-operation-delta",
        integer: false,
        maximum: None,
        rate: Some(RateKind::Io),
        deferred: false,
        latency: false,
    },
];

const DEFERRED_OBS_DEFS: [ObsFieldDef; 4] = [
    ObsFieldDef {
        name: "diskUsedBytes",
        unit: "bytes",
        basis: "disk-provider-not-integrated",
        integer: true,
        maximum: None,
        rate: None,
        deferred: true,
        latency: false,
    },
    ObsFieldDef {
        name: "bandwidthBytesPerSec",
        unit: "bytes/second",
        basis: "bandwidth-provider-not-integrated",
        integer: false,
        maximum: None,
        rate: None,
        deferred: true,
        latency: false,
    },
    ObsFieldDef {
        name: "mailboxUsedBytes",
        unit: "bytes",
        basis: "mail-provider-not-integrated",
        integer: true,
        maximum: None,
        rate: None,
        deferred: true,
        latency: false,
    },
    ObsFieldDef {
        name: "aggregateAwaitMs",
        unit: "milliseconds",
        basis: "device-latency-provider-not-integrated",
        integer: false,
        maximum: None,
        rate: None,
        deferred: true,
        latency: true,
    },
];

fn obs_record<'a>(
    input: &'a Value,
    keys: &[&str],
    path: &str,
) -> Result<&'a serde_json::Map<String, Value>> {
    let obj = input.as_object().ok_or_else(|| obs_invalid(path))?;
    if obj.len() != keys.len() || !keys.iter().all(|k| obj.contains_key(*k)) {
        return Err(obs_invalid(path));
    }
    Ok(obj)
}

fn obs_list<'a>(
    input: &'a Value,
    path: &str,
    max: usize,
    budget: &mut usize,
) -> Result<&'a [Value]> {
    let arr = input.as_array().ok_or_else(|| obs_invalid(path))?;
    if arr.len() > max {
        return Err(obs_invalid(&format!("{path}.length")));
    }
    if arr.len() > *budget {
        return Err(obs_invalid(&format!("{path}.budget")));
    }
    *budget -= arr.len();
    Ok(arr.as_slice())
}

fn obs_natural(input: &Value, path: &str, min: u64) -> Result<u64> {
    let n = input.as_u64().ok_or_else(|| obs_invalid(path))?;
    if n < min || n > 9_007_199_254_740_991 {
        return Err(obs_invalid(path));
    }
    Ok(n)
}

fn obs_uuid(input: &Value, path: &str) -> Result<String> {
    let s = input.as_str().ok_or_else(|| obs_invalid(path))?;
    if s == s.to_ascii_lowercase() && is_uuid(s) {
        Ok(s.to_string())
    } else {
        Err(obs_invalid(path))
    }
}

fn obs_uint64_str(input: &Value, path: &str) -> Result<String> {
    let s = input.as_str().ok_or_else(|| obs_invalid(path))?;
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^(0|[1-9][0-9]{0,19})$").expect("valid uint64 re"));
    if !re.is_match(s) || s.parse::<u64>().is_err() {
        return Err(obs_invalid(path));
    }
    Ok(s.to_string())
}

fn obs_read_span(input: &Value, path: &str) -> Result<ResourceReadSpan> {
    let obj = obs_record(input, &["startedMonotonicUs", "finishedMonotonicUs"], path)?;
    let started = obs_natural(
        &obj["startedMonotonicUs"],
        &format!("{path}.startedMonotonicUs"),
        0,
    )?;
    let finished = obs_natural(
        &obj["finishedMonotonicUs"],
        &format!("{path}.finishedMonotonicUs"),
        0,
    )?;
    if finished < started {
        return Err(obs_invalid(path));
    }
    Ok(ResourceReadSpan {
        started_monotonic_us: started,
        finished_monotonic_us: finished,
    })
}

fn obs_source_identity(
    input: &Value,
    path: &str,
    budget: &mut usize,
) -> Result<ResourceSourceIdentity> {
    let obj = obs_record(
        input,
        &["bootId", "onlineCpuIds", "cgroup", "ioDevices"],
        path,
    )?;
    let boot_id = if obj["bootId"].is_null() {
        None
    } else {
        Some(obs_uuid(&obj["bootId"], &format!("{path}.bootId"))?)
    };

    let online_cpu_ids = if obj["onlineCpuIds"].is_null() {
        None
    } else {
        let items = obs_list(
            &obj["onlineCpuIds"],
            &format!("{path}.onlineCpuIds"),
            RESOURCE_MAX_CPU_IDS_PER_IDENTITY,
            budget,
        )?;
        if items.is_empty() {
            return Err(obs_invalid(&format!("{path}.onlineCpuIds")));
        }
        let mut ids = Vec::with_capacity(items.len());
        for (idx, item) in items.iter().enumerate() {
            let id = obs_natural(item, &format!("{path}.onlineCpuIds.{idx}"), 0)?;
            if let Some(&prev) = ids.last()
                && id <= prev
            {
                return Err(obs_invalid(&format!("{path}.onlineCpuIds")));
            }
            ids.push(id);
        }
        Some(ids)
    };

    let cgroup = if obj["cgroup"].is_null() {
        None
    } else {
        let grp = obs_record(
            &obj["cgroup"],
            &["device", "inode"],
            &format!("{path}.cgroup"),
        )?;
        Some(CgroupIdentity {
            device: obs_uint64_str(&grp["device"], &format!("{path}.cgroup.device"))?,
            inode: obs_uint64_str(&grp["inode"], &format!("{path}.cgroup.inode"))?,
        })
    };

    let io_devices = if obj["ioDevices"].is_null() {
        None
    } else {
        static DEV_RE: OnceLock<Regex> = OnceLock::new();
        let dev_re = DEV_RE.get_or_init(|| {
            Regex::new(r"^(0|[1-9][0-9]{0,9}):(0|[1-9][0-9]{0,9})$").expect("valid dev re")
        });
        let items = obs_list(
            &obj["ioDevices"],
            &format!("{path}.ioDevices"),
            RESOURCE_MAX_IO_DEVICES_PER_IDENTITY,
            budget,
        )?;
        let mut devs: Vec<String> = Vec::with_capacity(items.len());
        for (idx, item) in items.iter().enumerate() {
            let s = item
                .as_str()
                .ok_or_else(|| obs_invalid(&format!("{path}.ioDevices.{idx}")))?;
            if s.len() > 21 || !dev_re.is_match(s) {
                return Err(obs_invalid(&format!("{path}.ioDevices.{idx}")));
            }
            let (maj, min) = s.split_once(':').expect("colon guaranteed");
            if maj.parse::<u32>().is_err() || min.parse::<u32>().is_err() {
                return Err(obs_invalid(&format!("{path}.ioDevices.{idx}")));
            }
            if let Some(prev) = devs.last()
                && s <= prev.as_str()
            {
                return Err(obs_invalid(&format!("{path}.ioDevices")));
            }
            devs.push(s.to_string());
        }
        Some(devs)
    };

    Ok(ResourceSourceIdentity {
        boot_id,
        online_cpu_ids,
        cgroup,
        io_devices,
    })
}

fn obs_baseline(
    input: &Value,
    path: &str,
    budget: &mut usize,
) -> Result<Option<ResourceRateBaseline>> {
    if input.is_null() {
        return Ok(None);
    }
    let obj = obs_record(input, &["producerEpoch", "monotonicUs", "identity"], path)?;
    Ok(Some(ResourceRateBaseline {
        producer_epoch: obs_uuid(&obj["producerEpoch"], &format!("{path}.producerEpoch"))?,
        monotonic_us: obs_natural(&obj["monotonicUs"], &format!("{path}.monotonicUs"), 0)?,
        identity: obs_source_identity(&obj["identity"], &format!("{path}.identity"), budget)?,
    }))
}

fn obs_field(input: &Value, def: &ObsFieldDef, path: &str) -> Result<ResourceFieldObservation> {
    let obj = obs_record(input, &["value", "availability", "unit", "basis"], path)?;
    if obj["unit"].as_str() != Some(def.unit) || obj["basis"].as_str() != Some(def.basis) {
        return Err(obs_invalid(path));
    }
    let avail_str = obj["availability"]
        .as_str()
        .ok_or_else(|| obs_invalid(path))?;
    if avail_str == "known" {
        if def.deferred {
            return Err(obs_invalid(path));
        }
        let val = obj["value"].as_f64().ok_or_else(|| obs_invalid(path))?;
        if !val.is_finite() || val < 0.0 {
            return Err(obs_invalid(path));
        }
        if def.integer && (val.fract() != 0.0 || val > 9_007_199_254_740_991.0) {
            return Err(obs_invalid(path));
        }
        if let Some(max) = def.maximum
            && val > max
        {
            return Err(obs_invalid(path));
        }
        return Ok(ResourceFieldObservation {
            value: Some(val),
            availability: FieldAvailability::Known,
            unit: def.unit.to_string(),
            basis: def.basis.to_string(),
        });
    }
    if !obj["value"].is_null() {
        return Err(obs_invalid(path));
    }
    let availability = match avail_str {
        "not-sampled" => FieldAvailability::NotSampled,
        "warming-up" => FieldAvailability::WarmingUp,
        "counter-reset" => FieldAvailability::CounterReset,
        "missing" => FieldAvailability::Missing,
        "invalid" => FieldAvailability::Invalid,
        "unsupported" => FieldAvailability::Unsupported,
        "no-operations" => FieldAvailability::NoOperations,
        "stale" => FieldAvailability::Stale,
        _ => return Err(obs_invalid(path)),
    };
    if availability == FieldAvailability::NoOperations && !def.latency {
        return Err(obs_invalid(path));
    }
    if matches!(
        availability,
        FieldAvailability::WarmingUp | FieldAvailability::CounterReset
    ) && def.rate.is_none()
    {
        return Err(obs_invalid(path));
    }
    Ok(ResourceFieldObservation {
        value: None,
        availability,
        unit: def.unit.to_string(),
        basis: def.basis.to_string(),
    })
}

fn obs_fields(
    input: &Value,
    defs: &[ObsFieldDef],
    path: &str,
) -> Result<BTreeMap<String, ResourceFieldObservation>> {
    let keys: Vec<&str> = defs.iter().map(|d| d.name).collect();
    let obj = obs_record(input, &keys, path)?;
    let mut out = BTreeMap::new();
    for def in defs {
        out.insert(
            def.name.to_string(),
            obs_field(&obj[def.name], def, &format!("{path}.{}", def.name))?,
        );
    }
    Ok(out)
}

fn rate_unavailability(
    producer_epoch: &str,
    read_span: &ResourceReadSpan,
    identity: &ResourceSourceIdentity,
    previous: Option<&ResourceRateBaseline>,
    kind: RateKind,
    is_account: bool,
) -> Option<&'static str> {
    if identity.boot_id.is_none()
        || (matches!(kind, RateKind::Cpu) && identity.online_cpu_ids.is_none())
        || (is_account && identity.cgroup.is_none())
        || (matches!(kind, RateKind::Io) && identity.io_devices.is_none())
    {
        return Some("missing");
    }
    let Some(prev) = previous else {
        return Some("warming-up");
    };
    if prev.producer_epoch != producer_epoch
        || prev.identity.boot_id != identity.boot_id
        || (is_account && prev.identity.cgroup != identity.cgroup)
        || (matches!(kind, RateKind::Cpu)
            && prev.identity.online_cpu_ids != identity.online_cpu_ids)
        || (matches!(kind, RateKind::Io) && prev.identity.io_devices != identity.io_devices)
    {
        return Some("counter-reset");
    }
    if prev.monotonic_us > read_span.started_monotonic_us
        || prev.monotonic_us >= read_span.finished_monotonic_us
    {
        return Some("invalid");
    }
    None
}

pub fn parse_resource_observation_snapshot(input: &Value) -> Result<ResourceObservationSnapshot> {
    let mut budget = RESOURCE_MAX_TOTAL_ARRAY_ENTRIES;
    let obj = obs_record(
        input,
        &[
            "version",
            "observedAt",
            "producer",
            "readSpan",
            "configuration",
            "host",
            "accounts",
            "deferred",
        ],
        "$",
    )?;
    if obj["version"].as_u64() != Some(1) {
        return Err(obs_invalid("$.version"));
    }
    let observed_at = obj["observedAt"]
        .as_str()
        .ok_or_else(|| obs_invalid("$.observedAt"))?;
    static OBS_AT_RE: OnceLock<Regex> = OnceLock::new();
    let obs_at_re = OBS_AT_RE.get_or_init(|| {
        Regex::new(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z$").expect("valid obs at re")
    });
    if !obs_at_re.is_match(observed_at) || OffsetDateTime::parse(observed_at, &Rfc3339).is_err() {
        return Err(obs_invalid("$.observedAt"));
    }

    let prod_obj = obs_record(
        &obj["producer"],
        &["epoch", "sequence", "intervalMs", "staleAfterMs"],
        "$.producer",
    )?;
    if prod_obj["intervalMs"].as_u64() != Some(RESOURCE_SAMPLE_INTERVAL_MS)
        || prod_obj["staleAfterMs"].as_u64() != Some(RESOURCE_LIVE_STALE_AFTER_MS)
    {
        return Err(obs_invalid("$.producer"));
    }
    let producer = ResourceProducerInfo {
        epoch: obs_uuid(&prod_obj["epoch"], "$.producer.epoch")?,
        sequence: obs_natural(&prod_obj["sequence"], "$.producer.sequence", 1)?,
        interval_ms: RESOURCE_SAMPLE_INTERVAL_MS,
        stale_after_ms: RESOURCE_LIVE_STALE_AFTER_MS,
    };

    let read_span = obs_read_span(&obj["readSpan"], "$.readSpan")?;

    let cfg_obj = obs_record(
        &obj["configuration"],
        &["revision", "accountIds"],
        "$.configuration",
    )?;
    let revision = cfg_obj["revision"]
        .as_str()
        .ok_or_else(|| obs_invalid("$.configuration.revision"))?;
    if revision.len() != 64
        || !revision
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(obs_invalid("$.configuration.revision"));
    }
    let raw_cfg_ids = obs_list(
        &cfg_obj["accountIds"],
        "$.configuration.accountIds",
        RESOURCE_MAX_ACCOUNTS,
        &mut budget,
    )?;
    let mut cfg_ids = Vec::with_capacity(raw_cfg_ids.len());
    let mut cfg_set = BTreeSet::new();
    for (idx, item) in raw_cfg_ids.iter().enumerate() {
        let id = obs_uuid(item, &format!("$.configuration.accountIds.{idx}"))?;
        if !cfg_set.insert(id.clone()) {
            return Err(obs_invalid("$.configuration.accountIds"));
        }
        cfg_ids.push(id);
    }

    let host_obj = obs_record(
        &obj["host"],
        &["readSpan", "identity", "previous", "fields"],
        "$.host",
    )?;
    let host_read_span = obs_read_span(&host_obj["readSpan"], "$.host.readSpan")?;
    let host_identity = obs_source_identity(&host_obj["identity"], "$.host.identity", &mut budget)?;
    let host_previous = obs_baseline(&host_obj["previous"], "$.host.previous", &mut budget)?;
    if host_identity.cgroup.is_some()
        || host_identity.io_devices.is_some()
        || host_previous
            .as_ref()
            .is_some_and(|p| p.identity.cgroup.is_some() || p.identity.io_devices.is_some())
    {
        return Err(obs_invalid("$.host"));
    }
    let host = HostResourceObservation {
        read_span: host_read_span,
        identity: host_identity,
        previous: host_previous,
        fields: obs_fields(&host_obj["fields"], &HOST_OBS_DEFS, "$.host.fields")?,
    };

    let raw_accounts = obs_list(
        &obj["accounts"],
        "$.accounts",
        RESOURCE_MAX_ACCOUNTS,
        &mut budget,
    )?;
    let mut accounts = Vec::with_capacity(raw_accounts.len());
    let mut actual_ids = BTreeSet::new();
    let mut seen_cgroups = BTreeSet::new();
    let mut boot_id = host.identity.boot_id.clone();

    for (idx, item) in raw_accounts.iter().enumerate() {
        let apath = format!("$.accounts.{idx}");
        let a_obj = obs_record(
            item,
            &[
                "readSpan",
                "identity",
                "previous",
                "fields",
                "accountId",
                "cgroupAvailability",
            ],
            &apath,
        )?;
        let a_span = obs_read_span(&a_obj["readSpan"], &format!("{apath}.readSpan"))?;
        let a_ident = obs_source_identity(
            &a_obj["identity"],
            &format!("{apath}.identity"),
            &mut budget,
        )?;
        let a_prev = obs_baseline(
            &a_obj["previous"],
            &format!("{apath}.previous"),
            &mut budget,
        )?;
        let cg_avail = match a_obj["cgroupAvailability"].as_str() {
            Some("present") => CgroupAvailability::Present,
            Some("missing") => CgroupAvailability::Missing,
            Some("unsupported") => CgroupAvailability::Unsupported,
            _ => return Err(obs_invalid(&format!("{apath}.cgroupAvailability"))),
        };
        let present = cg_avail == CgroupAvailability::Present;
        if present != a_ident.cgroup.is_some()
            || (!present && (a_prev.is_some() || a_ident.io_devices.is_some()))
        {
            return Err(obs_invalid(&apath));
        }
        let account_id = obs_uuid(&a_obj["accountId"], &format!("{apath}.accountId"))?;
        if !actual_ids.insert(account_id.clone()) {
            return Err(obs_invalid("$.accounts"));
        }
        if let Some(cur_boot) = &a_ident.boot_id {
            if let Some(prev_boot) = &boot_id
                && cur_boot != prev_boot
            {
                return Err(obs_invalid(&format!("{apath}.identity.bootId")));
            }
            boot_id = Some(cur_boot.clone());
        }
        if let Some(cg) = &a_ident.cgroup
            && !seen_cgroups.insert((cg.device.clone(), cg.inode.clone()))
        {
            return Err(obs_invalid(&format!("{apath}.identity.cgroup")));
        }

        let a_fields = obs_fields(
            &a_obj["fields"],
            &ACCOUNT_OBS_DEFS,
            &format!("{apath}.fields"),
        )?;
        accounts.push(AccountResourceObservation {
            account_id,
            cgroup_availability: cg_avail,
            read_span: a_span,
            identity: a_ident,
            previous: a_prev,
            fields: a_fields,
        });
    }

    if actual_ids != cfg_set {
        return Err(obs_invalid("$.accounts"));
    }

    // Validate readSpan bounds and rate availability for host + accounts.
    if host.read_span.started_monotonic_us < read_span.started_monotonic_us
        || host.read_span.finished_monotonic_us > read_span.finished_monotonic_us
    {
        return Err(obs_invalid("$.host.readSpan"));
    }
    for def in &HOST_OBS_DEFS {
        let obs = &host.fields[def.name];
        if let Some(kind) = def.rate
            && obs.availability == FieldAvailability::Known
            && rate_unavailability(
                &producer.epoch,
                &host.read_span,
                &host.identity,
                host.previous.as_ref(),
                kind,
                false,
            )
            .is_some()
        {
            return Err(obs_invalid(&format!("$.host.fields.{}", def.name)));
        }
    }

    for (idx, acc) in accounts.iter().enumerate() {
        let apath = format!("$.accounts.{idx}");
        if acc.read_span.started_monotonic_us < read_span.started_monotonic_us
            || acc.read_span.finished_monotonic_us > read_span.finished_monotonic_us
        {
            return Err(obs_invalid(&format!("{apath}.readSpan")));
        }
        for def in &ACCOUNT_OBS_DEFS {
            let obs = &acc.fields[def.name];
            if acc.cgroup_availability != CgroupAvailability::Present {
                let expected = match acc.cgroup_availability {
                    CgroupAvailability::Missing => FieldAvailability::Missing,
                    CgroupAvailability::Unsupported => FieldAvailability::Unsupported,
                    CgroupAvailability::Present => unreachable!(),
                };
                if obs.availability != expected || obs.value.is_some() {
                    return Err(obs_invalid(&format!("{apath}.fields.{}", def.name)));
                }
            }
            if let Some(kind) = def.rate
                && obs.availability == FieldAvailability::Known
            {
                if rate_unavailability(
                    &producer.epoch,
                    &acc.read_span,
                    &acc.identity,
                    acc.previous.as_ref(),
                    kind,
                    true,
                )
                .is_some()
                {
                    return Err(obs_invalid(&format!("{apath}.fields.{}", def.name)));
                }
                if matches!(kind, RateKind::Io)
                    && acc.identity.io_devices.as_ref().is_some_and(Vec::is_empty)
                    && obs.value != Some(0.0)
                {
                    return Err(obs_invalid(&format!("{apath}.fields.{}", def.name)));
                }
            }
        }
    }

    if let (Some(used), Some(total)) = (
        host.fields.get("memoryUsedBytes").and_then(|f| f.value),
        host.fields.get("memoryTotalBytes").and_then(|f| f.value),
    ) && used > total
    {
        return Err(obs_invalid("$.host.fields.memoryUsedBytes"));
    }

    let deferred = obs_fields(&obj["deferred"], &DEFERRED_OBS_DEFS, "$.deferred")?;

    Ok(ResourceObservationSnapshot {
        version: 1,
        observed_at: observed_at.to_string(),
        producer,
        read_span,
        configuration: ResourceConfigurationBinding {
            revision: revision.to_string(),
            account_ids: cfg_ids,
        },
        host,
        accounts,
        deferred,
    })
}

pub fn assert_resource_configuration_binding(
    snapshot: &ResourceObservationSnapshot,
    expected: &ResourceConfigurationBinding,
) -> Result<()> {
    let mut left: Vec<&str> = snapshot
        .configuration
        .account_ids
        .iter()
        .map(String::as_str)
        .collect();
    let mut right: Vec<&str> = expected.account_ids.iter().map(String::as_str).collect();
    left.sort_unstable();
    right.sort_unstable();
    if snapshot.configuration.revision != expected.revision || left != right {
        return Err(obs_invalid("$.configuration"));
    }
    Ok(())
}

fn stale_fields(
    input: &BTreeMap<String, ResourceFieldObservation>,
) -> BTreeMap<String, ResourceFieldObservation> {
    input
        .iter()
        .map(|(k, v)| {
            let next = if v.availability == FieldAvailability::Known {
                ResourceFieldObservation {
                    value: None,
                    availability: FieldAvailability::Stale,
                    unit: v.unit.clone(),
                    basis: v.basis.clone(),
                }
            } else {
                v.clone()
            };
            (k.clone(), next)
        })
        .collect()
}

pub fn project_resource_observation_for_live(
    input: &Value,
    clock_producer_epoch: &str,
    clock_monotonic_us: u64,
) -> Result<LiveResourceObservation> {
    let mut snapshot = parse_resource_observation_snapshot(input)?;
    if clock_producer_epoch != clock_producer_epoch.to_ascii_lowercase()
        || !is_uuid(clock_producer_epoch)
    {
        return Err(obs_invalid("$.clock.producerEpoch"));
    }
    let same_epoch = clock_producer_epoch == snapshot.producer.epoch;
    if same_epoch && clock_monotonic_us < snapshot.read_span.finished_monotonic_us {
        return Err(obs_invalid("$.clock.monotonicUs"));
    }
    let age_ms = if same_epoch {
        Some((clock_monotonic_us - snapshot.read_span.finished_monotonic_us) as f64 / 1_000.0)
    } else {
        None
    };
    let is_expired = |span: &ResourceReadSpan| -> bool {
        !same_epoch
            || clock_monotonic_us.saturating_sub(span.finished_monotonic_us)
                >= RESOURCE_LIVE_STALE_AFTER_MS * 1_000
    };
    let host_expired = is_expired(&snapshot.host.read_span);
    let account_expired: Vec<bool> = snapshot
        .accounts
        .iter()
        .map(|a| is_expired(&a.read_span))
        .collect();

    if !host_expired && !account_expired.iter().any(|&b| b) {
        return Ok(LiveResourceObservation {
            freshness: ObservationFreshness::Fresh,
            age_ms,
            snapshot,
        });
    }

    if host_expired {
        snapshot.host.fields = stale_fields(&snapshot.host.fields);
    }
    for (idx, acc) in snapshot.accounts.iter_mut().enumerate() {
        if account_expired[idx] {
            acc.fields = stale_fields(&acc.fields);
        }
    }
    snapshot.deferred = stale_fields(&snapshot.deferred);

    Ok(LiveResourceObservation {
        freshness: ObservationFreshness::Stale,
        age_ms,
        snapshot,
    })
}
