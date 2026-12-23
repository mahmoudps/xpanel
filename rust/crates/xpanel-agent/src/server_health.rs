//! The server health report: one read-only summary of fixed checks, each graded on its own.
//!
//! Every host read is independent; a read that fails is `unavailable`, never `ok`. The check ids,
//! reasons and evidence are the ones the panel's Server Health and Alerts pages read.

use serde::Serialize;
use serde_json::{Value, json};
use time::OffsetDateTime;

use crate::host_info::HostServiceStatus;
use crate::ports::CertificateRecord;
use crate::reconciler::DriftReport;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Levels {
    pub warning: f64,
    pub problem: f64,
}

/// 5-minute load average per online processor.
pub const LOAD_PER_CORE: Levels = Levels {
    warning: 1.0,
    problem: 2.0,
};
/// MemAvailable as a percentage of MemTotal; below the value is worse.
pub const MEMORY_AVAILABLE_PERCENT: Levels = Levels {
    warning: 15.0,
    problem: 5.0,
};
pub const SWAP_USED_PERCENT: Levels = Levels {
    warning: 50.0,
    problem: 80.0,
};
/// used / (used + available), the way df(1) computes Use%.
pub const DISK_USED_PERCENT: Levels = Levels {
    warning: 85.0,
    problem: 95.0,
};
pub const INODE_USED_PERCENT: Levels = Levels {
    warning: 85.0,
    problem: 95.0,
};
/// A saved certificate whose notAfter is closer than this is expiring.
pub const CERTIFICATE_EXPIRY_DAYS: i64 = 14;
pub const BANDWIDTH_USED_PERCENT: Levels = Levels {
    warning: 80.0,
    problem: 100.0,
};
pub const CHECK_IDS: [&str; 10] = [
    "load",
    "memory",
    "swap",
    "disk-space",
    "disk-inodes",
    "services",
    "drift",
    "certificates",
    "reboot",
    "bandwidth",
];
const MAX_ITEMS: usize = 25;
/// Pseudo and read-only image filesystems are full by design; they are counted, not graded.
const UNGRADED_FILESYSTEMS: [&str; 7] = [
    "tmpfs", "devtmpfs", "ramfs", "squashfs", "overlay", "efivarfs", "iso9660",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HealthState {
    Problem,
    Warning,
    Unavailable,
    Ok,
}

impl HealthState {
    fn word(self) -> &'static str {
        match self {
            Self::Problem => "problem",
            Self::Warning => "warning",
            Self::Unavailable => "unavailable",
            Self::Ok => "ok",
        }
    }
}

/// Every reason a check or an item gives. The Server Health page has words for each one in both
/// languages (`monitoringLabels.healthReasons`).
pub const REASONS: [&str; 54] = [
    "load_ok",
    "load_high",
    "load_overloaded",
    "load_unread",
    "processors_unread",
    "memory_ok",
    "memory_low",
    "memory_exhausted",
    "memory_unread",
    "swap_none",
    "swap_ok",
    "swap_high",
    "swap_exhausted",
    "swap_unread",
    "filesystems_ok",
    "filesystems_warning",
    "filesystems_problem",
    "filesystems_unread",
    "space_ok",
    "space_high",
    "space_full",
    "no_inode_tables",
    "inodes_ok",
    "inodes_high",
    "inodes_full",
    "services_ok",
    "services_failed",
    "services_partial",
    "services_unread",
    "service_failed",
    "service_unchecked",
    "drift_none",
    "drift_found",
    "drift_unread",
    "no_generation",
    "manifest_missing",
    "file_missing",
    "file_metadata",
    "file_changed",
    "certificates_none",
    "certificates_ok",
    "certificates_warning",
    "certificates_problem",
    "certificates_unread",
    "cert_expiring",
    "cert_expired",
    "cert_unread",
    "reboot_required",
    "reboot_not_required",
    "reboot_unread",
    "bandwidth_ok",
    "bandwidth_warning",
    "bandwidth_problem",
    "bandwidth_unread",
];

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HealthItem {
    pub name: String,
    pub state: HealthState,
    pub reason: String,
    /// What was measured, by name; the page writes the sentence in the reader's language.
    pub facts: Value,
    /// The same in English, for the alert messages this server sends.
    #[serde(skip)]
    pub evidence: String,
    /// The measured value the item was graded on (percent used, or days left), for alert rules.
    #[serde(skip)]
    pub value: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HealthCheck {
    pub id: String,
    pub state: HealthState,
    pub reason: String,
    /// As [`HealthItem::facts`].
    pub facts: Value,
    /// As [`HealthItem::evidence`].
    #[serde(skip)]
    pub evidence: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub items: Option<Vec<HealthItem>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub omitted: Option<usize>,
    /// The measured scalar (load per processor, % available memory, % swap used), for alert rules.
    #[serde(skip)]
    pub value: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthReport {
    pub observed_at: String,
    pub host: &'static str,
    pub thresholds: Value,
    pub counts: Value,
    pub checks: Vec<HealthCheck>,
}

fn clean(text: &str, max: usize) -> String {
    let unsafe_char = |c: char| {
        c.is_control()
            || matches!(c, '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
    };
    let value: String = text
        .chars()
        .map(|c| if unsafe_char(c) { '?' } else { c })
        .collect();
    if value.chars().count() > max {
        value.chars().take(max - 3).collect::<String>() + "..."
    } else {
        value
    }
}

fn check(id: &str, state: HealthState, reason: &str, facts: Value, evidence: &str) -> HealthCheck {
    debug_assert!(REASONS.contains(&reason), "unlisted health reason {reason}");
    HealthCheck {
        id: id.to_owned(),
        state,
        reason: reason.to_owned(),
        facts,
        evidence: clean(evidence, 1024),
        items: None,
        omitted: None,
        value: None,
    }
}

fn listed(mut c: HealthCheck) -> HealthCheck {
    c.items = Some(Vec::new());
    c.omitted = Some(0);
    c
}

fn item(
    name: &str,
    state: HealthState,
    reason: &str,
    facts: Value,
    evidence: &str,
    value: Option<f64>,
) -> HealthItem {
    debug_assert!(REASONS.contains(&reason), "unlisted health reason {reason}");
    HealthItem {
        name: clean(name, 512),
        state,
        reason: reason.to_owned(),
        facts,
        evidence: clean(evidence, 256),
        value,
    }
}

fn round(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn above(v: f64, l: Levels) -> HealthState {
    if v >= l.problem {
        HealthState::Problem
    } else if v >= l.warning {
        HealthState::Warning
    } else {
        HealthState::Ok
    }
}

fn below(v: f64, l: Levels) -> HealthState {
    if v < l.problem {
        HealthState::Problem
    } else if v < l.warning {
        HealthState::Warning
    } else {
        HealthState::Ok
    }
}

/// `ok`, `<warning>` or `<problem>` by state.
fn graded(state: HealthState, ok: &str, warning: &str, problem: &str) -> String {
    match state {
        HealthState::Ok => ok,
        HealthState::Warning => warning,
        _ => problem,
    }
    .to_owned()
}

/// The reason `<prefix>_<state>`.
fn by_state(prefix: &str) -> impl Fn(HealthState) -> String {
    move |state| match state {
        HealthState::Unavailable => format!("{prefix}_unread"),
        _ => format!("{prefix}_{}", state.word()),
    }
}

/// The worst item decides the state, and the state the reason.
fn aggregate(
    id: &str,
    mut items: Vec<HealthItem>,
    facts: Value,
    evidence: &str,
    reason: impl Fn(HealthState) -> String,
) -> HealthCheck {
    items.sort_by(|a, b| a.state.cmp(&b.state).then_with(|| a.name.cmp(&b.name)));
    let state = items.first().map_or(HealthState::Ok, |i| i.state);
    let mut c = check(id, state, &reason(state), facts, evidence);
    c.omitted = Some(items.len().saturating_sub(MAX_ITEMS));
    items.truncate(MAX_ITEMS);
    c.items = Some(items);
    c
}

pub fn load_check(loadavg: Option<&str>, cpuinfo: Option<&str>) -> HealthCheck {
    let load: Option<Vec<f64>> = loadavg.and_then(|t| {
        let v: Vec<f64> = t
            .split_whitespace()
            .take(3)
            .filter_map(|x| x.parse().ok())
            .collect();
        (v.len() == 3 && v.iter().all(|x| x.is_finite() && *x >= 0.0)).then_some(v)
    });
    let cores = cpuinfo.map_or(0, |t| {
        t.lines()
            .filter(|l| l.split(':').next().is_some_and(|k| k.trim() == "processor"))
            .count()
    });
    let Some(load) = load.clone().filter(|_| cores > 0) else {
        let (reason, why) = if load.is_none() {
            ("load_unread", "/proc/loadavg could not be read")
        } else {
            ("processors_unread", "/proc/cpuinfo listed no processors")
        };
        return check("load", HealthState::Unavailable, reason, json!({}), why);
    };
    let per_core = round(load[1] / cores as f64);
    let state = above(per_core, LOAD_PER_CORE);
    let mut c = check(
        "load",
        state,
        &graded(state, "load_ok", "load_high", "load_overloaded"),
        json!({
            "load1": load[0], "load5": load[1], "load15": load[2],
            "processors": cores, "perProcessor": per_core,
        }),
        &format!(
            "load average 1m={} 5m={} 15m={}; processors={cores}; 5m per processor={per_core}",
            load[0], load[1], load[2]
        ),
    );
    c.value = Some(per_core);
    c
}

/// proc(5): /proc/meminfo reports sizes in kB.
fn meminfo_bytes(text: &str, key: &str) -> Option<u64> {
    text.lines().find_map(|l| {
        let rest = l.strip_prefix(key)?.strip_prefix(':')?.trim();
        let n = rest.strip_suffix(" kB")?.trim();
        (n.len() <= 15)
            .then(|| n.parse::<u64>().ok())
            .flatten()
            .map(|n| n * 1024)
    })
}

pub fn memory_checks(meminfo: Option<&str>) -> [HealthCheck; 2] {
    let read = |key| meminfo.and_then(|t| meminfo_bytes(t, key));
    let memory = match (read("MemTotal"), read("MemAvailable")) {
        (Some(total), Some(avail)) if total > 0 && avail <= total => {
            let percent = round(avail as f64 / total as f64 * 100.0);
            let state = below(percent, MEMORY_AVAILABLE_PERCENT);
            let mut c = check(
                "memory",
                state,
                &graded(state, "memory_ok", "memory_low", "memory_exhausted"),
                json!({ "availableBytes": avail, "totalBytes": total, "availablePercent": percent }),
                &format!("MemAvailable={avail} B of MemTotal={total} B ({percent}% available)"),
            );
            c.value = Some(percent);
            c
        }
        _ => check(
            "memory",
            HealthState::Unavailable,
            "memory_unread",
            json!({}),
            "/proc/meminfo MemTotal or MemAvailable could not be read",
        ),
    };
    let swap = match (read("SwapTotal"), read("SwapFree")) {
        (Some(0), Some(0)) => check(
            "swap",
            HealthState::Ok,
            "swap_none",
            json!({}),
            "SwapTotal=0 B; no swap is configured",
        ),
        (Some(total), Some(free)) if free <= total => {
            let percent = round((total - free) as f64 / total as f64 * 100.0);
            let state = above(percent, SWAP_USED_PERCENT);
            let mut c = check(
                "swap",
                state,
                &graded(state, "swap_ok", "swap_high", "swap_exhausted"),
                json!({ "usedBytes": total - free, "totalBytes": total, "usedPercent": percent }),
                &format!(
                    "swap used={} B of SwapTotal={total} B ({percent}% used)",
                    total - free
                ),
            );
            c.value = Some(percent);
            c
        }
        _ => check(
            "swap",
            HealthState::Unavailable,
            "swap_unread",
            json!({}),
            "/proc/meminfo SwapTotal or SwapFree could not be read",
        ),
    };
    [memory, swap]
}

/// `df -B1 -P -T` and `df -i -P` output, graded per filesystem.
pub fn disk_checks(space: Option<&str>, inodes: Option<&str>) -> [HealthCheck; 2] {
    let unread = |id| {
        check(
            id,
            HealthState::Unavailable,
            "filesystems_unread",
            json!({}),
            "df -B1 -P -T could not be read",
        )
    };
    let Some(space) = space else {
        return [unread("disk-space"), unread("disk-inodes")];
    };
    // Mount point, device, type, used, available.
    let rows: Vec<(String, String, String, u64, u64)> = space
        .lines()
        .skip(1)
        .filter_map(|l| {
            let c: Vec<&str> = l.split_whitespace().collect();
            (c.len() >= 7).then(|| {
                Some((
                    c[6..].join(" "),
                    c[0].to_owned(),
                    c[1].to_owned(),
                    c[3].parse().ok()?,
                    c[4].parse().ok()?,
                ))
            })?
        })
        .collect();
    let graded_fs: Vec<_> = rows
        .iter()
        .filter(|r| !UNGRADED_FILESYSTEMS.contains(&r.2.as_str()) && r.3 + r.4 > 0)
        .collect();
    let skipped = rows.len() - graded_fs.len();
    let space_items: Vec<HealthItem> = graded_fs
        .iter()
        .map(|(mount, dev, ty, used, avail)| {
            let percent = round(*used as f64 / (used + avail) as f64 * 100.0);
            let state = above(percent, DISK_USED_PERCENT);
            item(
                mount,
                state,
                &graded(state, "space_ok", "space_high", "space_full"),
                json!({
                    "device": dev, "type": ty, "usedBytes": used, "availableBytes": avail,
                    "usedPercent": percent,
                }),
                &format!("{dev} {ty}: used={used} B available={avail} B ({percent}% used)"),
                Some(percent),
            )
        })
        .collect();
    let disk = if space_items.is_empty() {
        check(
            "disk-space",
            HealthState::Unavailable,
            "filesystems_unread",
            json!({}),
            "df listed no gradable filesystem",
        )
    } else {
        aggregate(
            "disk-space",
            space_items,
            json!({ "graded": graded_fs.len(), "skipped": skipped }),
            &format!(
                "{} filesystems graded; {skipped} pseudo or image filesystems not graded",
                graded_fs.len()
            ),
            by_state("filesystems"),
        )
    };
    let Some(inodes) = inodes else {
        return [
            disk,
            check(
                "disk-inodes",
                HealthState::Unavailable,
                "filesystems_unread",
                json!({}),
                "df -i -P: inode counts could not be read",
            ),
        ];
    };
    let tables: Vec<(String, String, u64, u64)> = inodes
        .lines()
        .skip(1)
        .filter_map(|l| {
            let c: Vec<&str> = l.split_whitespace().collect();
            let mount = c.get(5..)?.join(" ");
            let (total, used) = (
                c.get(1)?.parse::<u64>().ok()?,
                c.get(2)?.parse::<u64>().ok()?,
            );
            let fs = graded_fs.iter().find(|r| r.0 == mount)?;
            (total > 0).then(|| (mount, fs.1.clone(), total, used))
        })
        .collect();
    let inode_items: Vec<HealthItem> = tables
        .iter()
        .map(|(mount, dev, total, used)| {
            let percent = round(*used as f64 / *total as f64 * 100.0);
            let state = above(percent, INODE_USED_PERCENT);
            item(
                mount,
                state,
                &graded(state, "inodes_ok", "inodes_high", "inodes_full"),
                json!({ "device": dev, "used": used, "total": total, "usedPercent": percent }),
                &format!("{dev}: inodes used={used} of {total} ({percent}% used)"),
                Some(percent),
            )
        })
        .collect();
    let inode = if inode_items.is_empty() {
        check(
            "disk-inodes",
            HealthState::Ok,
            "no_inode_tables",
            json!({}),
            "no graded filesystem reports a fixed inode table",
        )
    } else {
        aggregate(
            "disk-inodes",
            inode_items,
            json!({ "graded": tables.len(), "dynamic": graded_fs.len() - tables.len() }),
            &format!(
                "{} inode tables graded; {} filesystems allocate inodes dynamically",
                tables.len(),
                graded_fs.len() - tables.len()
            ),
            by_state("filesystems"),
        )
    };
    [disk, inode]
}

pub fn services_check(rows: Option<&[HostServiceStatus]>) -> HealthCheck {
    let Some(rows) = rows else {
        return check(
            "services",
            HealthState::Unavailable,
            "services_unread",
            json!({}),
            "systemctl show could not run",
        );
    };
    let count = |s: &str| rows.iter().filter(|r| r.state == s).count();
    let facts = json!({
        "total": rows.len(), "active": count("active"), "failed": count("failed"),
        "inactive": count("inactive"), "unused": count("unused"),
        "notInstalled": count("not-installed"), "unchecked": count("unchecked"),
    });
    let evidence = format!(
        "{} services: {} active, {} failed, {} inactive, {} not used, {} not installed, {} not checked",
        rows.len(),
        count("active"),
        count("failed"),
        count("inactive"),
        count("unused"),
        count("not-installed"),
        count("unchecked")
    );
    if count("unchecked") == rows.len() {
        return check(
            "services",
            HealthState::Unavailable,
            "services_unread",
            facts,
            &evidence,
        );
    }
    let items: Vec<HealthItem> = rows
        .iter()
        .filter_map(|r| match r.state.as_str() {
            "failed" => Some(item(
                &r.label,
                HealthState::Problem,
                "service_failed",
                json!({ "unit": r.unit }),
                &format!(
                    "unit={} ActiveState=failed",
                    r.unit.as_deref().unwrap_or("-")
                ),
                None,
            )),
            "unchecked" => Some(item(
                &r.label,
                HealthState::Unavailable,
                "service_unchecked",
                json!({}),
                "systemctl show did not answer",
                None,
            )),
            _ => None,
        })
        .collect();
    if items.is_empty() {
        return listed(check(
            "services",
            HealthState::Ok,
            "services_ok",
            facts,
            &evidence,
        ));
    }
    aggregate("services", items, facts, &evidence, |state| {
        match state {
            HealthState::Problem => "services_failed",
            _ => "services_partial",
        }
        .to_owned()
    })
}

pub fn drift_check(report: Option<&DriftReport>) -> HealthCheck {
    let Some(r) = report else {
        return check(
            "drift",
            HealthState::Unavailable,
            "drift_unread",
            json!({}),
            "configuration drift could not be read",
        );
    };
    let Some(generation) = r.generation_id else {
        return check(
            "drift",
            HealthState::Unavailable,
            "no_generation",
            json!({}),
            "no configuration generation is active",
        );
    };
    if r.manifest_missing {
        return check(
            "drift",
            HealthState::Problem,
            "manifest_missing",
            json!({ "generation": generation }),
            &format!("generation {generation}: the file manifest is missing"),
        );
    }
    let evidence = format!(
        "generation {generation}: {} managed files differ",
        r.items.len()
    );
    let facts = json!({ "generation": generation, "files": r.items.len() });
    if r.items.is_empty() {
        return listed(check(
            "drift",
            HealthState::Ok,
            "drift_none",
            facts,
            &evidence,
        ));
    }
    let items = r
        .items
        .iter()
        .map(|d| {
            let reason = match d.reason.as_str() {
                "missing" => "file_missing",
                "metadata_mismatch" => "file_metadata",
                _ => "file_changed",
            };
            item(
                &d.path,
                HealthState::Problem,
                reason,
                json!({}),
                &d.reason,
                None,
            )
        })
        .collect();
    aggregate("drift", items, facts, &evidence, |_| {
        "drift_found".to_owned()
    })
}

pub fn certificates_check(certs: &[CertificateRecord], now: OffsetDateTime) -> HealthCheck {
    let window = (CERTIFICATE_EXPIRY_DAYS * 86_400) as f64;
    let items: Vec<HealthItem> = certs
        .iter()
        .filter_map(|c| {
            let name = c.names.first().map_or("-", String::as_str);
            let source = c.source.as_ref().map_or_else(
                || "-".to_owned(),
                |s| {
                    serde_json::to_value(s)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_owned))
                        .unwrap_or_default()
                },
            );
            let evidence = format!(
                "notAfter={} source={source} autoRenew={} names={}",
                c.not_after,
                c.auto_renew.unwrap_or(false),
                c.names.join(",")
            );
            let facts = json!({
                "notAfter": c.not_after, "source": source,
                "autoRenew": c.auto_renew.unwrap_or(false), "names": c.names.join(", "),
            });
            let Ok(not_after) =
                OffsetDateTime::parse(&c.not_after, &time::format_description::well_known::Rfc3339)
            else {
                return Some(item(
                    name,
                    HealthState::Unavailable,
                    "cert_unread",
                    facts,
                    &evidence,
                    None,
                ));
            };
            let left = (not_after - now).as_seconds_f64();
            let days = Some(round(left / 86_400.0));
            if left <= 0.0 {
                Some(item(
                    name,
                    HealthState::Problem,
                    "cert_expired",
                    facts,
                    &evidence,
                    days,
                ))
            } else if left < window {
                Some(item(
                    name,
                    HealthState::Warning,
                    "cert_expiring",
                    facts,
                    &evidence,
                    days,
                ))
            } else {
                None
            }
        })
        .collect();
    let n = |s| items.iter().filter(|i| i.state == s).count();
    let facts = json!({
        "saved": certs.len(), "expiring": n(HealthState::Warning),
        "expired": n(HealthState::Problem), "days": CERTIFICATE_EXPIRY_DAYS,
    });
    let evidence = format!(
        "{} saved certificates; {} expire within {CERTIFICATE_EXPIRY_DAYS} days; {} expired",
        certs.len(),
        n(HealthState::Warning),
        n(HealthState::Problem)
    );
    if certs.is_empty() {
        return listed(check(
            "certificates",
            HealthState::Ok,
            "certificates_none",
            facts,
            &evidence,
        ));
    }
    if items.is_empty() {
        return listed(check(
            "certificates",
            HealthState::Ok,
            "certificates_ok",
            facts,
            &evidence,
        ));
    }
    aggregate(
        "certificates",
        items,
        facts,
        &evidence,
        by_state("certificates"),
    )
}

/// Whether an installed update waits for a restart of the server.
pub fn reboot_check(required: Option<bool>) -> HealthCheck {
    let (state, reason, evidence) = match required {
        None => (
            HealthState::Unavailable,
            "reboot_unread",
            "this host does not tell whether a restart is needed",
        ),
        Some(false) => (
            HealthState::Ok,
            "reboot_not_required",
            "no installed update waits for a restart",
        ),
        Some(true) => (
            HealthState::Warning,
            "reboot_required",
            "an installed update waits for a restart",
        ),
    };
    check("reboot", state, reason, json!({}), evidence)
}

/// Accounts graded against their plan's monthly bandwidth; an unmeasured account with a limit is
/// listed unavailable, never ok.
pub fn bandwidth_check(report: Option<&Value>) -> HealthCheck {
    let Some(r) = report.filter(|r| r["state"] != "unavailable") else {
        return check(
            "bandwidth",
            HealthState::Unavailable,
            "bandwidth_unread",
            json!({}),
            "bandwidth has not been measured on this host",
        );
    };
    let month = r["month"].as_str().unwrap_or("-");
    let accounts = r["accounts"].as_array().cloned().unwrap_or_default();
    let mut items = Vec::new();
    for row in &accounts {
        let Some(limit) = row["limitBytes"].as_u64() else {
            continue;
        };
        let user = row["username"].as_str().unwrap_or("-");
        let Some(used) = row["usedPercent"].as_f64() else {
            items.push(item(
                user,
                HealthState::Unavailable,
                "bandwidth_unread",
                json!({ "limitBytes": limit }),
                &format!("limit {limit} bytes; traffic not measured"),
                None,
            ));
            continue;
        };
        let state = above(used, BANDWIDTH_USED_PERCENT);
        if state != HealthState::Ok {
            let (mode, words) = if row["limited"] == true {
                ("limited", "limit page served")
            } else if row["enforced"] == true {
                ("enforced", "enforced")
            } else {
                ("open", "not enforced")
            };
            let total = row["totalBytes"].as_u64().unwrap_or(0);
            items.push(item(
                user,
                state,
                &format!("bandwidth_{}", state.word()),
                json!({
                    "usedBytes": total, "limitBytes": limit, "usedPercent": used, "month": month,
                    "mode": mode,
                }),
                &format!("{total} of {limit} bytes in {month}; {words} ({used}% used)"),
                Some(used),
            ));
        }
    }
    let limited = accounts.iter().filter(|a| a["limitBytes"].is_u64()).count();
    let serving = accounts.iter().filter(|a| a["limited"] == true).count();
    let facts = json!({
        "limited": limited, "unlimited": accounts.len() - limited, "month": month,
        "serving": serving,
    });
    let evidence = format!(
        "{limited} accounts with a monthly limit in {month}; {} unlimited; counted {}; {serving} serving the limit page",
        accounts.len() - limited,
        r["state"].as_str().unwrap_or("-"),
    );
    if items.is_empty() {
        return listed(check(
            "bandwidth",
            HealthState::Ok,
            "bandwidth_ok",
            facts,
            &evidence,
        ));
    }
    aggregate("bandwidth", items, facts, &evidence, by_state("bandwidth"))
}

/// `YYYY-MM-DDTHH:MM:SS.sssZ`, the form the panel's records use.
pub fn iso_millis(at: OffsetDateTime) -> String {
    at.to_offset(time::UtcOffset::UTC)
        .format(time::macros::format_description!(
            "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:3]Z"
        ))
        .unwrap_or_default()
}

fn levels(l: Levels) -> Value {
    json!({ "warning": l.warning, "problem": l.problem })
}

pub fn thresholds() -> Value {
    json!({
        "loadPerCore": levels(LOAD_PER_CORE),
        "memoryAvailablePercent": levels(MEMORY_AVAILABLE_PERCENT),
        "swapUsedPercent": levels(SWAP_USED_PERCENT),
        "diskUsedPercent": levels(DISK_USED_PERCENT),
        "inodeUsedPercent": levels(INODE_USED_PERCENT),
        "certificateExpiryDays": CERTIFICATE_EXPIRY_DAYS,
        "bandwidthUsedPercent": levels(BANDWIDTH_USED_PERCENT),
    })
}

pub fn report(observed: OffsetDateTime, checks: Vec<HealthCheck>) -> HealthReport {
    let n = |s| checks.iter().filter(|c| c.state == s).count();
    HealthReport {
        observed_at: iso_millis(observed),
        host: "read",
        thresholds: thresholds(),
        counts: json!({
            "ok": n(HealthState::Ok),
            "warning": n(HealthState::Warning),
            "problem": n(HealthState::Problem),
            "unavailable": n(HealthState::Unavailable),
        }),
        checks,
    }
}

async fn df(st: &crate::routes::AgentAppState, args: &[&str]) -> Option<String> {
    let mut argv = vec!["/usr/bin/df".to_owned()];
    argv.extend(args.iter().map(|a| (*a).to_owned()));
    st.executor
        .run_command(&argv)
        .await
        .ok()
        .filter(|r| r.ok)
        .map(|r| r.stdout)
}

/// Reads the host and grades every check, in the panel's order.
pub async fn evaluate(st: &crate::routes::AgentAppState) -> HealthReport {
    let observed = OffsetDateTime::now_utc();
    let read = |p: &str| std::fs::read_to_string(p).ok();
    let (loadavg, cpuinfo, meminfo) = (
        read("/proc/loadavg"),
        read("/proc/cpuinfo"),
        read("/proc/meminfo"),
    );
    let (space, inodes) = (
        df(st, &["-B1", "-P", "-T"]).await,
        df(st, &["-i", "-P"]).await,
    );
    let services = crate::host_info::read_host_services(&st.executor)
        .await
        .ok();
    let drift = st.reconciler.check_drift().await.ok();
    let certificates = st.store.live().read_snapshot().map(|s| s.certificates).ok();
    let bandwidth = st.bandwidth.report().await.ok();
    let reboot = crate::system_updates::reboot_required(&st.executor, st.os.family).await;
    let [memory, swap] = memory_checks(meminfo.as_deref());
    let [disk, inode] = disk_checks(space.as_deref(), inodes.as_deref());
    let certs = match certificates {
        Some(c) => certificates_check(&c, observed),
        None => check(
            "certificates",
            HealthState::Unavailable,
            "certificates_unread",
            json!({}),
            "the saved certificates could not be read",
        ),
    };
    report(
        observed,
        vec![
            load_check(loadavg.as_deref(), cpuinfo.as_deref()),
            memory,
            swap,
            disk,
            inode,
            services_check(services.as_deref()),
            drift_check(drift.as_ref()),
            certs,
            reboot_check(reboot),
            bandwidth_check(bandwidth.as_ref()),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    #[test]
    fn a_certificate_past_its_end_is_reported_expired() {
        let cert = |end: &str| -> CertificateRecord {
            serde_json::from_value(json!({
                "id": "c1", "names": ["blog.example.test"], "source": "upload", "notAfter": end,
            }))
            .unwrap()
        };
        let check = certificates_check(
            &[
                cert("2025-12-01T00:00:00.000Z"),
                cert("2027-06-01T00:00:00.000Z"),
            ],
            datetime!(2026-12-23 0:00 UTC),
        );
        assert_eq!(check.state, HealthState::Problem);
        let items = check.items.unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].reason, "cert_expired");
    }

    #[test]
    fn host_reads_are_graded_with_the_panel_ids_and_reasons() {
        let load = load_check(
            Some("2.50 3.00 1.00 1/100 123\n"),
            Some("processor\t: 0\nprocessor\t: 1\n"),
        );
        assert_eq!(
            (
                load.id.as_str(),
                load.state,
                load.reason.as_str(),
                load.value
            ),
            ("load", HealthState::Warning, "load_high", Some(1.5))
        );
        assert!(
            load.evidence
                .ends_with("processors=2; 5m per processor=1.5")
        );
        assert_eq!(
            load_check(None, Some("processor : 0")).state,
            HealthState::Unavailable
        );

        let [memory, swap] = memory_checks(Some(
            "MemTotal: 1000 kB\nMemAvailable: 100 kB\nSwapTotal: 0 kB\nSwapFree: 0 kB\n",
        ));
        assert_eq!(
            (memory.reason.as_str(), memory.value),
            ("memory_low", Some(10.0))
        );
        assert_eq!(
            (swap.state, swap.reason.as_str()),
            (HealthState::Ok, "swap_none")
        );

        let df = "Filesystem Type 1-byte-blocks Used Available Capacity Mounted on\n/dev/sda1 ext4 100 96 4 96% /\ntmpfs tmpfs 10 10 0 100% /run\n/dev/sdb1 xfs 100 10 90 10% /home\n";
        let inodes = "Filesystem Inodes IUsed IFree IUse% Mounted on\n/dev/sda1 1000 900 100 90% /\n/dev/sdb1 0 0 0 - /home\n";
        let [space, inode] = disk_checks(Some(df), Some(inodes));
        assert_eq!(
            (space.state, space.reason.as_str()),
            (HealthState::Problem, "filesystems_problem")
        );
        let items = space.items.as_ref().unwrap();
        assert_eq!(
            (items[0].name.as_str(), items[0].value, items.len()),
            ("/", Some(96.0), 2)
        );
        assert!(space.evidence.contains("2 filesystems graded; 1 pseudo"));
        assert_eq!(
            (inode.state, inode.items.as_ref().unwrap().len()),
            (HealthState::Warning, 1)
        );
        assert_eq!(disk_checks(None, None)[1].reason, "filesystems_unread");

        let reboot = reboot_check(Some(true));
        assert_eq!(
            (reboot.state, reboot.reason.as_str()),
            (HealthState::Warning, "reboot_required")
        );
        assert_eq!(reboot_check(None).reason, "reboot_unread");
        assert_eq!(bandwidth_check(None).reason, "bandwidth_unread");
        let bw = json!({ "state": "complete", "month": "2026-12", "accounts": [
            { "username": "alice", "limitBytes": 100, "usedPercent": 120.0, "totalBytes": 120, "limited": true, "enforced": true },
            { "username": "bob", "limitBytes": null, "usedPercent": null, "totalBytes": 5 }
        ]});
        let bw = bandwidth_check(Some(&bw));
        assert_eq!(
            (bw.state, bw.items.as_ref().unwrap()[0].reason.as_str()),
            (HealthState::Problem, "bandwidth_problem")
        );

        let r = report(datetime!(2026-12-16 10:00 UTC), vec![load, memory, swap]);
        assert_eq!(
            r.counts,
            json!({ "ok": 1, "warning": 2, "problem": 0, "unavailable": 0 })
        );
        let v = serde_json::to_value(&r).unwrap();
        assert_eq!(v["observedAt"], "2026-12-16T10:00:00.000Z");
        assert_eq!(v["thresholds"]["loadPerCore"]["problem"], 2.0);
        assert!(v["checks"][0].get("value").is_none());
        assert!(v["checks"][0].get("evidence").is_none());
        assert_eq!(v["checks"][0]["facts"]["perProcessor"], 1.5);
    }
}
