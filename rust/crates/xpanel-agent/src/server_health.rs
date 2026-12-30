//! The server health report: one read-only summary of fixed checks, each graded on its own.
//!
//! Every host read is independent; a read that fails is `unavailable`, never `ok`. The check ids,
//! reasons and evidence are the ones the panel's Server Health and Alerts pages read.

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::MetadataExt;
use std::sync::OnceLock;

use serde::Serialize;
use serde_json::{Value, json};
use time::OffsetDateTime;
use xpanel_core::domain_names::overlaps;

use crate::executor::LinuxHostExecutor;
use crate::host_info::HostServiceStatus;
use crate::ports::{CertificateRecord, StateSnapshot};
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
pub const REASONS: [&str; 68] = [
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
    "service_stopped",
    "service_unanswered",
    "service_unchecked",
    "service_port_held",
    "pool_socket_missing",
    "databases_waiting",
    "drift_none",
    "drift_found",
    "change_not_applied",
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
    "cert_lost",
    "panel_cert_lost",
    "cert_unread",
    "reboot_required",
    "reboot_not_required",
    "reboot_unread",
    "bandwidth_ok",
    "bandwidth_warning",
    "bandwidth_problem",
    "bandwidth_unread",
    "separation_ok",
    "separation_warning",
    "separation_unread",
    "name_of_account",
    "name_of_server",
    "service_open",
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

/// How long a service is down before it counts as stopped: a change, a package update or a restart
/// takes one down for less.
pub(crate) const STOPPED_AFTER_SECS: u64 = 120;

/// The units in this `systemctl show` answer that the server starts at boot and that have been down
/// for [`STOPPED_AFTER_SECS`], each with the units that start it on demand. One systemd starts again
/// and again without success is down; one that starts, stops or was disabled is not. One that has
/// not run since the server started, as one just installed, counts from `watched_since`.
fn down_units(shown: &str, now_secs: u64, watched_since: u64) -> Vec<Vec<&str>> {
    shown
        .trim()
        .split("\n\n")
        .filter_map(|block| {
            let value = |key: &str| {
                block
                    .lines()
                    .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
                    .unwrap_or("")
            };
            let at_boot = match value("UnitFileState") {
                // The second is an instance the server makes and starts at each boot.
                "enabled" | "enabled-runtime" => true,
                "generated" => !value("WantedBy").is_empty(),
                _ => false,
            };
            let down_since = match value("ActiveState") {
                "inactive" => "InactiveEnterTimestampMonotonic",
                "activating" if value("NRestarts") != "0" => "ActiveExitTimestampMonotonic",
                _ => return None,
            };
            let since = match value(down_since).parse::<u64>().ok()? / 1_000_000 {
                0 => watched_since,
                since => since,
            };
            (value("LoadState") == "loaded"
                && at_boot
                && now_secs.saturating_sub(since) >= STOPPED_AFTER_SECS)
                .then(|| value("TriggeredBy").split_whitespace().collect())
        })
        .collect()
}

/// The seconds of the clock systemd stamps its units with.
pub(crate) fn monotonic_secs() -> u64 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is a valid timespec the call writes to.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    u64::try_from(now.tv_sec).unwrap_or(0)
}

/// The ids of the services that should run and do not: a unit started at boot that is down, unless
/// a socket or timer that starts it on demand is active.
pub(crate) async fn stopped_services(
    executor: &LinuxHostExecutor,
    rows: &[HostServiceStatus],
) -> BTreeSet<String> {
    static WATCHED_SINCE: OnceLock<u64> = OnceLock::new();
    let watched_since = *WATCHED_SINCE.get_or_init(monotonic_secs);
    let mut stopped = BTreeSet::new();
    for row in rows.iter().filter(|r| r.state == "inactive") {
        let Some(unit) = &row.unit else { continue };
        let show = [
            "/usr/bin/systemctl",
            "show",
            "--property=LoadState,ActiveState,UnitFileState,WantedBy,TriggeredBy,NRestarts,\
             InactiveEnterTimestampMonotonic,ActiveExitTimestampMonotonic",
            "--",
            unit,
        ]
        .map(str::to_owned);
        let Ok(shown) = executor.run_command(&show).await else {
            continue;
        };
        for triggers in down_units(&shown.stdout, monotonic_secs(), watched_since) {
            let mut on_demand = false;
            if !triggers.is_empty() {
                let argv: Vec<String> = ["/usr/bin/systemctl", "is-active", "--quiet", "--"]
                    .iter()
                    .chain(&triggers)
                    .map(|a| (*a).to_owned())
                    .collect();
                on_demand = executor.run_command(&argv).await.is_ok_and(|r| r.ok);
            }
            if !on_demand {
                stopped.insert(row.id.clone());
                break;
            }
        }
    }
    stopped
}

/// The program that listens on `port`, from the output of `ss -H -l -t -n -p`: its name and process.
fn port_holder(shown: &str, port: u16) -> Option<(String, u32)> {
    shown.lines().find_map(|line| {
        let local = line.split_whitespace().nth(3)?;
        if local.rsplit_once(':')?.1.parse() != Ok(port) {
            return None;
        }
        let (name, rest) = line.split_once("users:((\"")?.1.split_once("\",pid=")?;
        let pid = rest.split(',').next()?.parse().ok()?;
        Some((name.to_owned(), pid))
    })
}

/// The services of `rows` that do not run while another program listens on their port, with who
/// that is.
pub(crate) async fn held_ports(
    executor: &LinuxHostExecutor,
    rows: &[HostServiceStatus],
    stopped: &BTreeSet<String>,
) -> BTreeMap<String, Value> {
    let down: Vec<_> = crate::host_watch::WATCHED_SERVICES
        .iter()
        .filter(|(id, ..)| {
            rows.iter()
                .any(|r| r.id == *id && (r.state == "failed" || stopped.contains(&r.id)))
        })
        .collect();
    if down.is_empty() {
        return BTreeMap::new();
    }
    let mut argv = crate::panel_binding::ss_argv();
    argv.push("-p".to_owned());
    let Ok(shown) = executor.run_command(&argv).await else {
        return BTreeMap::new();
    };
    down.into_iter()
        .filter_map(|(id, _, port)| {
            let (name, pid) = port_holder(&shown.stdout, *port)?;
            let owner = std::fs::metadata(format!("/proc/{pid}"))
                .ok()
                .and_then(|m| nix::unistd::User::from_uid(m.uid().into()).ok().flatten())
                .map_or_else(|| "-".to_owned(), |u| u.name);
            Some((
                (*id).to_owned(),
                json!({ "port": port, "program": name, "user": owner, "process": pid }),
            ))
        })
        .collect()
}

/// What is known of the services beside the state of their units.
#[derive(Default)]
pub struct ServiceFindings<'a> {
    /// The ids of those that should run and do not.
    pub stopped: BTreeSet<String>,
    /// The ids of those that give no answer.
    pub unanswered: Vec<&'a str>,
    /// What listens on the port of one that does not run, by its id.
    pub held: BTreeMap<String, Value>,
    /// The PHP pools whose socket is gone, as (account, version).
    pub socketless: Vec<(String, String)>,
    /// Why MariaDB did not take the saved databases, while they wait for it.
    pub untaken: Option<&'a str>,
}

/// Grades the services: one that failed and each of the findings is a problem.
pub fn services_check(
    rows: Option<&[HostServiceStatus]>,
    found: &ServiceFindings<'_>,
) -> HealthCheck {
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
    let mut items: Vec<HealthItem> = rows
        .iter()
        .filter_map(|r| match r.state.as_str() {
            "failed" | "inactive" if found.held.contains_key(&r.id) => Some(item(
                &r.label,
                HealthState::Problem,
                "service_port_held",
                found.held[&r.id].clone(),
                &format!(
                    "unit={} does not run and its port is in use",
                    r.unit.as_deref().unwrap_or("-")
                ),
                None,
            )),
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
            "inactive" if found.stopped.contains(&r.id) => Some(item(
                &r.label,
                HealthState::Problem,
                "service_stopped",
                json!({ "unit": r.unit }),
                &format!(
                    "unit={} starts at boot and does not run",
                    r.unit.as_deref().unwrap_or("-")
                ),
                None,
            )),
            "active" if found.unanswered.contains(&r.id.as_str()) => Some(item(
                &r.label,
                HealthState::Problem,
                "service_unanswered",
                json!({ "unit": r.unit }),
                "it runs and does not answer the watchdog",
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
    items.extend(found.socketless.iter().map(|(user, version)| {
        item(
            &format!("PHP {version} ({user})"),
            HealthState::Problem,
            "pool_socket_missing",
            json!({}),
            "the web server finds no socket of this pool",
            None,
        )
    }));
    let failed = items.iter().any(|i| i.state == HealthState::Problem);
    items.extend(found.untaken.map(|why| {
        item(
            "MariaDB",
            HealthState::Problem,
            "databases_waiting",
            json!({}),
            why,
            None,
        )
    }));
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
            HealthState::Problem if failed => "services_failed",
            HealthState::Problem => "databases_waiting",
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
    if r.items.is_empty()
        && let Some(why) = &r.not_applied
    {
        return listed(check(
            "drift",
            HealthState::Problem,
            "change_not_applied",
            facts,
            why,
        ));
    }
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

/// The saved certificates and, by the panel's name, its own one while the files of that are lost.
pub fn certificates_check(
    certs: &[CertificateRecord],
    now: OffsetDateTime,
    on_disk: &dyn Fn(&str) -> bool,
    panel_lost: Option<&str>,
) -> HealthCheck {
    let window = (CERTIFICATE_EXPIRY_DAYS * 86_400) as f64;
    let mut items: Vec<HealthItem> = certs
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
            if !on_disk(&c.id) {
                return Some(item(
                    name,
                    HealthState::Problem,
                    "cert_lost",
                    facts,
                    &evidence,
                    None,
                ));
            }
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
    let n = |reason| items.iter().filter(|i| i.reason == reason).count();
    let (expiring, expired, lost) = (n("cert_expiring"), n("cert_expired"), n("cert_lost"));
    items.extend(panel_lost.map(|name| {
        item(
            name,
            HealthState::Problem,
            "panel_cert_lost",
            json!({}),
            "the files of the panel's own certificate are lost or damaged",
            None,
        )
    }));
    let facts = json!({
        "saved": certs.len(), "expiring": expiring, "expired": expired, "lost": lost,
        "days": CERTIFICATE_EXPIRY_DAYS,
    });
    let evidence = format!(
        "{} saved certificates; {expiring} expire within {CERTIFICATE_EXPIRY_DAYS} days; {expired} expired; {lost} without files",
        certs.len(),
    );
    if certs.is_empty() && items.is_empty() {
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

/// What one account shares with another: the sites that stand on, below or above a name of another
/// account or of the server, and the server-wide Redis where it answers every account. Each keeps
/// working; the page names it, so that the administrator can decide.
pub fn separation_check(
    snapshot: Option<&StateSnapshot>,
    server: &[String],
    shared_redis: Option<&str>,
) -> HealthCheck {
    let Some(state) = snapshot else {
        return check(
            "separation",
            HealthState::Unavailable,
            "separation_unread",
            json!({}),
            "the saved accounts could not be read",
        );
    };
    let username = |id: &str| {
        state
            .accounts
            .iter()
            .find(|a| a.account.id == id)
            .map_or("-", |a| a.account.username.as_str())
    };
    let sites: Vec<(&str, &str, bool)> = state
        .domains
        .iter()
        .map(|d| (d.name.as_str(), d.account_id.as_str(), d.wildcard))
        .collect();
    let mut items: Vec<HealthItem> = overlaps(&sites, server)
        .iter()
        .map(|o| {
            let account = username(&o.account_id);
            let (reason, facts, evidence) = match &o.holder {
                Some(holder) => {
                    let holder = username(holder);
                    (
                        "name_of_account",
                        json!({ "account": account, "held": o.held, "holder": holder }),
                        format!("site of {account}; {} belongs to {holder}", o.held),
                    )
                }
                None => (
                    "name_of_server",
                    json!({ "account": account, "held": o.held }),
                    format!("site of {account}; {} is a name of this server", o.held),
                ),
            };
            item(
                &o.name,
                HealthState::Warning,
                reason,
                facts,
                &evidence,
                None,
            )
        })
        .collect();
    let names = items.len();
    if let Some(address) = shared_redis {
        items.push(item(
            "Redis",
            HealthState::Warning,
            "service_open",
            json!({ "address": address }),
            &format!("{address} answers without a password"),
            None,
        ));
    }
    let services = items.len() - names;
    let facts = json!({ "names": names, "services": services });
    let evidence = format!(
        "{names} sites stand on a name of another holder, {services} services answer every account"
    );
    if items.is_empty() {
        return listed(check(
            "separation",
            HealthState::Ok,
            "separation_ok",
            facts,
            &evidence,
        ));
    }
    aggregate("separation", items, facts, &evidence, |_| {
        "separation_warning".to_owned()
    })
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

/// Reads the services of the host and grades them.
pub async fn services(st: &crate::routes::AgentAppState) -> HealthCheck {
    let services = crate::host_info::read_host_services(&st.executor)
        .await
        .ok();
    let rows = services.as_deref().unwrap_or_default();
    let stopped = stopped_services(&st.executor, rows).await;
    let held = held_ports(&st.executor, rows, &stopped).await;
    let unanswered = crate::host_watch::unanswered_now(
        st.store.root_dir(),
        std::path::Path::new(crate::host_watch::HOST_WATCH_STATE),
        crate::host_watch::now_ms(),
    )
    .await;
    let waiting = st.reconciler.waiting.get();
    let socketless = crate::host_watch::pools_without_socket(st, &waiting.pools).await;
    services_check(
        services.as_deref(),
        &ServiceFindings {
            stopped,
            unanswered,
            held,
            socketless,
            untaken: waiting.databases.as_ref().map(|w| w.message.as_str()),
        },
    )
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
    let services = services(st).await;
    let drift = st.reconciler.settled_drift().await.ok();
    let snapshot = st.store.live().read_snapshot().ok();
    let server_names = crate::compiler::server_names(
        snapshot
            .as_ref()
            .and_then(|s| s.server.as_ref())
            .map(|s| &s.settings.hostname),
        Some(st.store.root_dir()),
    );
    let shared_redis = crate::db_redis::open_to_accounts(st).await;
    let bandwidth = st.bandwidth.report().await.ok();
    let reboot = crate::system_updates::reboot_required(&st.executor, st.os.family).await;
    let [memory, swap] = memory_checks(meminfo.as_deref());
    let [disk, inode] = disk_checks(space.as_deref(), inodes.as_deref());
    let certs = match &snapshot {
        Some(s) => certificates_check(
            &s.certificates,
            observed,
            &crate::autossl::pair_on_disk,
            crate::service_detail::panel_certificate_lost().as_deref(),
        ),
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
            services,
            drift_check(drift.as_ref()),
            certs,
            reboot_check(reboot),
            bandwidth_check(bandwidth.as_ref()),
            separation_check(
                snapshot.as_ref().filter(|_| server_names.is_ok()),
                server_names.as_deref().unwrap_or_default(),
                shared_redis.as_deref(),
            ),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    #[test]
    fn a_service_that_should_run_and_does_not_is_a_problem() {
        let row = |id: &str, state: &str| HostServiceStatus {
            id: id.into(),
            label: id.into(),
            unit: Some(format!("{id}.service")),
            state: state.into(),
            fpm: None,
        };
        let rows = [
            row("nginx", "active"),
            row("mariadb", "inactive"),
            row("redis", "inactive"),
            row("postfix", "active"),
            row("pdns", "inactive"),
        ];
        let findings = ServiceFindings {
            stopped: BTreeSet::from(["mariadb".to_owned(), "pdns".to_owned()]),
            unanswered: vec!["postfix"],
            held: BTreeMap::from([("pdns".to_owned(), json!({ "port": 53 }))]),
            socketless: vec![("alice".to_owned(), "8.3".to_owned())],
            untaken: None,
        };
        let found = services_check(Some(&rows), &findings);
        assert_eq!(
            (found.state, found.reason.as_str()),
            (HealthState::Problem, "services_failed")
        );
        let seen: Vec<_> = found
            .items
            .iter()
            .flatten()
            .map(|i| (i.name.as_str(), i.reason.as_str()))
            .collect();
        assert_eq!(
            seen,
            [
                ("PHP 8.3 (alice)", "pool_socket_missing"),
                ("mariadb", "service_stopped"),
                ("pdns", "service_port_held"),
                ("postfix", "service_unanswered"),
            ]
        );
        let findings = ServiceFindings {
            socketless: Vec::new(),
            ..findings
        };
        for fine in [&rows[..1], &rows[2..3]] {
            let check = services_check(Some(fine), &findings);
            assert_eq!(check.state, HealthState::Ok);
        }
    }

    #[test]
    fn the_program_on_a_port_is_named() {
        let shown = "LISTEN 0 5 0.0.0.0:2525 0.0.0.0:* users:((\"other\",pid=7,fd=3))\n\
                     LISTEN 0 5 0.0.0.0:25 0.0.0.0:* users:((\"python3\",pid=4242,fd=3))\n\
                     LISTEN 0 5 [::]:53 [::]:*\n";
        assert_eq!(port_holder(shown, 25), Some(("python3".to_owned(), 4242)));
        assert_eq!(port_holder(shown, 53), None);
        assert_eq!(port_holder(shown, 21), None);
    }

    #[test]
    fn only_a_unit_started_at_boot_that_stays_down_is_stopped() {
        let unit = |active: &str, file: &str, wanted: &str, trigger: &str, since: u64| {
            format!(
                "TriggeredBy={trigger}\nWantedBy={wanted}\nLoadState=loaded\nActiveState={active}\n\
                 UnitFileState={file}\nNRestarts=0\nInactiveEnterTimestampMonotonic={}\n\n",
                since * 1_000_000
            )
        };
        let looping = |last_ran: u64| {
            format!(
                "WantedBy=multi-user.target\nLoadState=loaded\nActiveState=activating\n\
                 UnitFileState=enabled\nNRestarts=981\nInactiveEnterTimestampMonotonic=9998000000\n\
                 ActiveExitTimestampMonotonic={}\n\n",
                last_ran * 1_000_000
            )
        };
        let boot = "multi-user.target";
        let down = |shown: &str| down_units(shown, 10_000, 9_000).len();
        let just_installed = unit("inactive", "enabled", boot, "", 0);
        assert!(down_units(&just_installed, 10_000, 9_950).is_empty());
        assert_eq!(down(&unit("inactive", "enabled", boot, "", 9_000)), 1);
        assert_eq!(down(&unit("inactive", "enabled", boot, "", 0)), 1);
        assert_eq!(down(&unit("inactive", "generated", boot, "", 9_000)), 1);
        assert_eq!(
            down(&unit("inactive", "enabled-runtime", boot, "", 9_000)),
            1
        );
        assert_eq!(down(&looping(9_000)), 1);
        assert_eq!(down(&looping(9_950)), 0);
        for fine in [
            // An update or a change has just taken it down, or is about to start it.
            unit("inactive", "enabled", boot, "", 9_950),
            unit("activating", "enabled", boot, "", 9_000),
            unit("deactivating", "enabled", boot, "", 9_000),
            // Stopped and disabled by the administrator, or never set to start.
            unit("inactive", "disabled", "", "", 9_000),
            unit("inactive", "generated", "", "", 9_000),
            unit("active", "enabled", boot, "", 9_000),
        ] {
            assert_eq!(down(&fine), 0, "{fine}");
        }
        let two = unit("active", "enabled", boot, "", 1)
            + &unit("inactive", "enabled", boot, "docker.socket", 9_000);
        assert_eq!(down_units(&two, 10_000, 9_000), [["docker.socket"]]);
    }

    #[test]
    fn a_certificate_past_its_end_or_without_its_files_is_reported() {
        let cert = |end: &str| -> CertificateRecord {
            serde_json::from_value(json!({
                "id": "c1", "names": ["blog.example.test"], "source": "upload", "notAfter": end,
            }))
            .unwrap()
        };
        let certs = [
            cert("2025-12-01T00:00:00.000Z"),
            cert("2027-06-01T00:00:00.000Z"),
        ];
        let now = datetime!(2026-12-23 0:00 UTC);
        let reasons = |on_disk: bool| -> Vec<String> {
            let check = certificates_check(&certs, now, &|_| on_disk, None);
            assert_eq!(check.state, HealthState::Problem);
            let items = check.items.unwrap();
            items.into_iter().map(|i| i.reason).collect()
        };
        assert_eq!(reasons(true), ["cert_expired"]);
        assert_eq!(reasons(false), ["cert_lost", "cert_lost"]);
        // The panel's own certificate is no saved one.
        let check = certificates_check(&[], now, &|_| true, Some("panel.example.test"));
        assert_eq!(check.state, HealthState::Problem);
        let item = &check.items.unwrap()[0];
        assert_eq!(
            (item.name.as_str(), item.reason.as_str()),
            ("panel.example.test", "panel_cert_lost")
        );
    }

    #[test]
    fn a_saved_change_the_server_refused_is_shown_until_it_is_applied() {
        let shown = |not_applied: Option<&str>| {
            let check = drift_check(Some(&DriftReport {
                has_drift: false,
                manifest_missing: false,
                generation_id: Some(7),
                managed_files: 3,
                items: Vec::new(),
                not_applied: not_applied.map(str::to_owned),
            }));
            (check.state, check.reason)
        };
        assert_eq!(shown(None), (HealthState::Ok, "drift_none".to_owned()));
        assert_eq!(
            shown(Some("a unit did not stop")),
            (HealthState::Problem, "change_not_applied".to_owned())
        );
    }

    #[test]
    fn databases_that_wait_are_shown_with_the_services() {
        let rows = |state: &str| {
            [HostServiceStatus {
                id: "mariadb".to_owned(),
                label: "MariaDB".to_owned(),
                unit: Some("mariadb.service".to_owned()),
                state: state.to_owned(),
                fpm: None,
            }]
        };
        let shown = |state: &str, untaken| {
            let check = services_check(
                Some(&rows(state)),
                &ServiceFindings {
                    untaken,
                    ..Default::default()
                },
            );
            let items = check.items.unwrap().len();
            (check.state, check.reason, items)
        };
        let (ok, problem) = (HealthState::Ok, HealthState::Problem);
        assert_eq!(shown("active", None), (ok, "services_ok".to_owned(), 0));
        assert_eq!(
            shown("active", Some("hangs")),
            (problem, "databases_waiting".to_owned(), 1)
        );
        assert_eq!(
            shown("failed", Some("down")),
            (problem, "services_failed".to_owned(), 2)
        );
    }

    #[test]
    fn what_an_account_shares_with_another_is_listed_by_name() {
        let (a, b) = ("a".repeat(8), "b".repeat(8));
        let site = |account: &str, name: &str| json!({ "id": name, "accountId": account, "name": name, "kind": "primary", "siteType": "php", "docRoot": "/home/x/public_html" });
        let account = |id: &str, name: &str| {
            json!({
                "id": id, "username": name, "uid": 2001, "gid": 2001, "home": format!("/home/{name}"),
                "primaryDomain": format!("{name}.test"), "planId": "p", "ownerId": null,
                "status": "active", "suspendReason": null, "contactEmail": "a@a.test",
                "ipv4": "192.0.2.1", "shell": "none", "createdAt": "2026-12-01T00:00:00Z",
            })
        };
        let state: StateSnapshot = serde_json::from_value(json!({
            "accounts": [account(&a, "alice"), account(&b, "bob")],
            "domains": [
                site(&a, "alice.test"), site(&b, "shop.alice.test"), site(&b, "panel.test"),
            ],
        }))
        .unwrap();
        let check = separation_check(
            Some(&state),
            &["panel.test".to_owned()],
            Some("127.0.0.1:6379"),
        );
        assert_eq!(
            (check.state, check.reason.as_str()),
            (HealthState::Warning, "separation_warning")
        );
        let items: Vec<_> = check
            .items
            .iter()
            .flatten()
            .map(|i| (i.name.as_str(), i.reason.as_str(), &i.facts))
            .collect();
        assert_eq!(
            items,
            [
                (
                    "Redis",
                    "service_open",
                    &json!({ "address": "127.0.0.1:6379" })
                ),
                (
                    "panel.test",
                    "name_of_server",
                    &json!({ "account": "bob", "held": "panel.test" })
                ),
                (
                    "shop.alice.test",
                    "name_of_account",
                    &json!({ "account": "bob", "held": "alice.test", "holder": "alice" })
                ),
            ]
        );
        assert_eq!(
            separation_check(None, &[], None).reason,
            "separation_unread"
        );
        let none = separation_check(Some(&StateSnapshot::default()), &[], None);
        assert_eq!(none.reason, "separation_ok");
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
