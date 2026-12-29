//! Server tuning: the configuration wizard's sizing. `plan` is the one place that turns what the
//! host reports (cores, memory, swap, disks, services, current values) and what the operator
//! wants (workload, site count, safety margin) into a recommended value for each setting, with
//! its reason. It is pure: the routes read the facts, and apply each chosen item through the
//! settings path that already owns it. The study behind every rule is in
//! `docs/decisions/server-configuration-wizard.md`.

use std::collections::BTreeMap;

use axum::http::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use xpanel_core::{Engine, ErrorCode, FpmMode, Result, XpanelError};
use xpanel_state::validate::panel_config_revision;
use xpanel_state::{ApacheWorkers, FpmSettings, HostTuning, NginxWorkers, StateStore};

use crate::AppState;
use crate::routes::{ApiError, CallerContext};

const MIB: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Workload {
    SmallSites,
    Wordpress,
    AppHosting,
    MailHeavy,
}

/// What the operator chose in the wizard's Goals step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Goals {
    pub workload: Workload,
    pub site_count: u64,
    pub safety_margin_percent: u64,
}

pub const SITE_COUNT_MAX: u64 = 10_000;
pub const MARGIN_MIN: u64 = 10;
pub const MARGIN_MAX: u64 = 50;

impl Goals {
    pub fn parse(raw: &Value) -> Result<Self> {
        let goals: Goals = serde_json::from_value(raw.clone()).map_err(|_| {
            XpanelError::new(
                ErrorCode::Validation,
                "goals need workload, siteCount and safetyMarginPercent",
            )
        })?;
        if !(1..=SITE_COUNT_MAX).contains(&goals.site_count) {
            return Err(XpanelError::new(
                ErrorCode::Validation,
                format!("siteCount must be between 1 and {SITE_COUNT_MAX}"),
            ));
        }
        if !(MARGIN_MIN..=MARGIN_MAX).contains(&goals.safety_margin_percent) {
            return Err(XpanelError::new(
                ErrorCode::Validation,
                format!("safetyMarginPercent must be between {MARGIN_MIN} and {MARGIN_MAX}"),
            ));
        }
        Ok(goals)
    }
}

/// The facts the sizing reads. `None` is a value the host did not report.
#[derive(Debug, Clone, Default)]
pub struct Facts {
    pub cores: Option<u64>,
    pub memory_mib: Option<u64>,
    pub swap_mib: Option<u64>,
    pub root_total_mib: Option<u64>,
    pub root_available_mib: Option<u64>,
    pub root_hdd: Option<bool>,
    /// Service id to its state (`active`, `inactive`, `failed`, `not-installed`, `unknown`).
    pub services: BTreeMap<String, String>,
    pub sysctl: BTreeMap<String, Option<u64>>,
    /// Whether the merged journald configuration was read, and its `SystemMaxUse=`.
    pub journal_read: bool,
    pub journal_max_use: Option<String>,
    /// MariaDB's effective values, when it answered.
    pub database: Option<Map<String, Value>>,
    pub engine: Option<Engine>,
    pub nginx: Option<NginxWorkers>,
    pub apache: Option<ApacheWorkers>,
    pub pool: Option<FpmSettings>,
    /// The saved kernel, journal and OPcache values.
    pub host: HostTuning,
    pub opcache_memory_mib: Option<u64>,
    pub opcache_files: Option<u64>,
    /// The running Redis: its memory limit (0 is unlimited), its use and its eviction policy.
    pub redis_max_bytes: Option<u64>,
    pub redis_used_mib: Option<u64>,
    pub redis_evicts: bool,
    pub firewall_enabled: Option<bool>,
    pub ssh_ban_enabled: Option<bool>,
    pub backups_enabled: Option<bool>,
}

impl Facts {
    /// The agent's `/host/tuning/profile` answer; anything missing or of the wrong shape stays
    /// unknown.
    pub fn from_profile(p: &Value) -> Self {
        let mib = |v: &Value| v.as_u64().map(|b| b / MIB);
        let root = &p["disks"]["root"];
        Facts {
            cores: p["cpu"]["cores"].as_u64().filter(|c| *c > 0),
            memory_mib: mib(&p["memory"]["totalBytes"]).filter(|m| *m > 0),
            swap_mib: mib(&p["memory"]["swapTotalBytes"]),
            root_total_mib: mib(&root["totalBytes"]),
            root_available_mib: mib(&root["availableBytes"]),
            root_hdd: root["type"].as_str().map(|t| t == "hdd"),
            services: p["services"]
                .as_object()
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                        .collect()
                })
                .unwrap_or_default(),
            sysctl: ["vm.swappiness", "net.core.somaxconn", "fs.file-max"]
                .iter()
                .map(|k| ((*k).to_owned(), whole(&p["sysctl"][*k])))
                .collect(),
            journal_read: p["journal"]["read"] == json!(true),
            journal_max_use: p["journal"]["systemMaxUse"].as_str().map(str::to_owned),
            database: p["database"]["variables"].as_object().cloned(),
            opcache_memory_mib: p["opcache"]["memoryMib"].as_u64(),
            opcache_files: p["opcache"]["files"].as_u64(),
            redis_max_bytes: p["redis"]["maxMemoryBytes"].as_u64(),
            redis_used_mib: mib(&p["redis"]["usedMemoryBytes"]),
            redis_evicts: p["redis"]["policy"]
                .as_str()
                .is_some_and(|policy| policy != "noeviction"),
            ..Facts::default()
        }
    }

    fn service(&self, id: &str) -> Option<&str> {
        self.services.get(id).map(String::as_str)
    }

    fn installed(&self, id: &str) -> Option<bool> {
        match self.service(id)? {
            "active" | "inactive" | "failed" => Some(true),
            "not-installed" => Some(false),
            _ => None,
        }
    }
}

/// A whole number, or the text of one above 2^53 (`fs.file-max`), which a browser would round.
fn whole(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

/// One row of the plan.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    pub id: &'static str,
    pub group: &'static str,
    pub setting: &'static str,
    pub current: Value,
    pub recommended: Value,
    pub unit: Option<&'static str>,
    /// `change`, `keep`, `unknown` (an input is missing: nothing changes), or `advisory` (xPanel
    /// does not manage this setting yet; the operator acts on it).
    pub state: &'static str,
    /// An i18n message key with its values.
    pub reason: Reason,
    pub managed: bool,
    /// Where the operator changes an advisory setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Reason {
    pub key: &'static str,
    pub params: Map<String, Value>,
}

fn reason(key: &'static str, params: Value) -> Reason {
    Reason {
        key,
        params: params.as_object().cloned().unwrap_or_default(),
    }
}

/// The memory left for services once the system, the panel and the operator's safety margin are
/// set aside, split by workload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    pub reserved_mib: u64,
    pub spendable_mib: u64,
    pub database_mib: u64,
    pub php_mib: u64,
    pub web_mib: u64,
    pub cache_mib: u64,
}

/// The kernel, systemd, sshd and the panel's own daemons (about 110 MiB measured).
const SYSTEM_RESERVE_MIB: u64 = 384;
/// Postfix, Dovecot and the spam filter on a mail-heavy server.
const MAIL_RESERVE_MIB: u64 = 256;

/// Shares of the spendable memory in percent: database, PHP, web server, cache. The rest stays
/// free for the page cache, which serves static files and the database's reads.
fn shares(w: Workload) -> (u64, u64, u64, u64) {
    match w {
        Workload::SmallSites => (25, 45, 15, 5),
        Workload::Wordpress => (30, 45, 10, 10),
        Workload::AppHosting => (35, 35, 10, 10),
        Workload::MailHeavy => (25, 30, 10, 5),
    }
}

pub fn budget(memory_mib: u64, goals: &Goals) -> Budget {
    let mail = if goals.workload == Workload::MailHeavy {
        MAIL_RESERVE_MIB
    } else {
        0
    };
    // Never more than half the memory, so a small server still has a budget to spend.
    let reserved = (SYSTEM_RESERVE_MIB + mail).min(memory_mib / 2);
    let spendable = (memory_mib - reserved) * (100 - goals.safety_margin_percent) / 100;
    let (db, php, web, cache) = shares(goals.workload);
    Budget {
        reserved_mib: reserved,
        spendable_mib: spendable,
        database_mib: spendable * db / 100,
        php_mib: spendable * php / 100,
        web_mib: spendable * web / 100,
        cache_mib: spendable * cache / 100,
    }
}

/// Average PHP-FPM worker memory by workload (MiB).
fn php_worker_mib(w: Workload) -> u64 {
    match w {
        Workload::SmallSites | Workload::MailHeavy => 40,
        Workload::Wordpress => 64,
        Workload::AppHosting => 96,
    }
}

/// One site in this many is assumed busy at the same time.
fn busy_site_ratio(w: Workload) -> u64 {
    match w {
        Workload::SmallSites | Workload::MailHeavy => 8,
        Workload::Wordpress => 4,
        Workload::AppHosting => 2,
    }
}

/// An Apache worker behind nginx with PHP in FPM (MiB).
const APACHE_WORKER_MIB: u64 = 15;
/// A busy MariaDB connection's per-thread buffers (MiB).
const DB_CONNECTION_MIB: u64 = 4;

fn round_down(v: u64, step: u64) -> u64 {
    v / step * step
}

struct Builder {
    items: Vec<Item>,
}

impl Builder {
    #[allow(clippy::too_many_arguments)]
    fn push(
        &mut self,
        id: &'static str,
        group: &'static str,
        setting: &'static str,
        current: Value,
        recommended: Option<Value>,
        unit: Option<&'static str>,
        why: Reason,
        managed: bool,
        link: Option<&'static str>,
    ) {
        let (recommended, state) = match recommended {
            None => (Value::Null, "unknown"),
            Some(r) if current.is_null() && managed => (r, "unknown"),
            Some(r) if r == current => (r, "keep"),
            Some(r) if !managed => (r, "advisory"),
            Some(r) => (r, "change"),
        };
        self.items.push(Item {
            id,
            group,
            setting,
            current,
            recommended,
            unit,
            state,
            reason: why,
            managed,
            link,
        });
    }
}

fn memory_unknown() -> Reason {
    reason("tuning.reason.memoryUnknown", json!({}))
}

/// The plan for these facts and goals: every setting the wizard reviews, in display order.
pub fn plan(f: &Facts, goals: &Goals) -> Vec<Item> {
    let mut b = Builder { items: Vec::new() };
    let budget = f.memory_mib.map(|m| budget(m, goals));
    let cores = f.cores;
    web_server(&mut b, f, budget.as_ref(), cores);
    php_fpm(&mut b, f, budget.as_ref(), cores, goals);
    database(&mut b, f, budget.as_ref(), goals);
    cache(&mut b, f, budget.as_ref());
    kernel(&mut b, f);
    swap_and_logs(&mut b, f);
    security_and_backups(&mut b, f);
    b.items
}

fn web_server(b: &mut Builder, f: &Facts, budget: Option<&Budget>, cores: Option<u64>) {
    let nginx = f.nginx.as_ref();
    let mem = f.memory_mib;
    b.push(
        "nginx.workerProcesses",
        "web",
        "worker_processes",
        nginx.map_or(Value::Null, |n| n.worker_processes.clone()),
        Some(json!("auto")),
        None,
        reason(
            "tuning.reason.nginxWorkerProcesses",
            json!({ "cores": cores }),
        ),
        true,
        None,
    );
    let connections = mem.map(|m| match m {
        m if m < 2048 => 1024u64,
        m if m < 8192 => 2048,
        _ => 4096,
    });
    b.push(
        "nginx.workerConnections",
        "web",
        "worker_connections",
        nginx.map_or(Value::Null, |n| json!(n.worker_connections)),
        connections.map(|c| json!(c)),
        Some("connections"),
        match mem {
            Some(m) => reason(
                "tuning.reason.nginxWorkerConnections",
                json!({ "memoryMib": m }),
            ),
            None => memory_unknown(),
        },
        true,
        None,
    );
    b.push(
        "nginx.workerRlimitNofile",
        "web",
        "worker_rlimit_nofile",
        nginx.map_or(Value::Null, |n| json!(n.worker_rlimit_nofile)),
        connections.map(|c| json!((c * 4).max(8192))),
        Some("files"),
        reason("tuning.reason.nginxRlimit", json!({})),
        true,
        None,
    );
    if f.engine != Some(Engine::Apache) {
        return;
    }
    let apache = f.apache.as_ref();
    let workers = match (budget, cores) {
        (Some(bud), Some(c)) => {
            Some((bud.web_mib / APACHE_WORKER_MIB).clamp(25, (c * 50).clamp(25, 1000)))
        }
        _ => None,
    };
    b.push(
        "apache.maxRequestWorkers",
        "web",
        "MaxRequestWorkers",
        apache.map_or(Value::Null, |a| json!(a.max_request_workers)),
        workers.map(|w| json!(w)),
        Some("processes"),
        match (budget, cores) {
            (Some(bud), Some(c)) => reason(
                "tuning.reason.apacheWorkers",
                json!({ "webMib": bud.web_mib, "workerMib": APACHE_WORKER_MIB, "cores": c }),
            ),
            _ => memory_unknown(),
        },
        true,
        None,
    );
    let spare = cores.map(|c| {
        let min = c.clamp(2, 16);
        (min, min, (min * 4).max(10))
    });
    b.push(
        "apache.spareServers",
        "web",
        "StartServers / MinSpareServers / MaxSpareServers",
        apache.map_or(Value::Null, |a| {
            json!(format!(
                "{} / {} / {}",
                a.start_servers, a.min_spare_servers, a.max_spare_servers
            ))
        }),
        spare.map(|(s, mn, mx)| json!(format!("{s} / {mn} / {mx}"))),
        None,
        reason("tuning.reason.apacheSpare", json!({ "cores": cores })),
        true,
        None,
    );
}

/// The recommended pool for these facts, or `None` when memory or cores are unknown.
fn recommended_pool(
    f: &Facts,
    budget: Option<&Budget>,
    cores: Option<u64>,
    goals: &Goals,
) -> Option<(FpmMode, u64)> {
    let (bud, c) = (budget?, cores?);
    let total = (bud.php_mib / php_worker_mib(goals.workload)).max(1);
    let busy = goals
        .site_count
        .div_ceil(busy_site_ratio(goals.workload))
        .max(1);
    let per_pool = (total / busy).clamp(2, (c * 8).clamp(4, 64));
    let mode = if goals.workload == Workload::AppHosting && goals.site_count <= c {
        FpmMode::Dynamic
    } else {
        FpmMode::Ondemand
    };
    let _ = f;
    Some((mode, per_pool))
}

fn mode_name(m: FpmMode) -> &'static str {
    match m {
        FpmMode::Ondemand => "ondemand",
        FpmMode::Dynamic => "dynamic",
        FpmMode::Static => "static",
    }
}

fn php_fpm(b: &mut Builder, f: &Facts, budget: Option<&Budget>, cores: Option<u64>, g: &Goals) {
    let pool = f.pool.as_ref();
    let rec = recommended_pool(f, budget, cores, g);
    b.push(
        "php.mode",
        "php",
        "pm",
        pool.map_or(Value::Null, |p| json!(mode_name(p.mode))),
        rec.map(|(m, _)| json!(mode_name(m))),
        None,
        reason(
            if rec.is_some_and(|(m, _)| m == FpmMode::Dynamic) {
                "tuning.reason.phpModeDynamic"
            } else {
                "tuning.reason.phpModeOndemand"
            },
            json!({ "sites": g.site_count }),
        ),
        true,
        None,
    );
    b.push(
        "php.maxChildren",
        "php",
        "pm.max_children",
        pool.map_or(Value::Null, |p| json!(p.max_children)),
        rec.map(|(_, n)| json!(n)),
        Some("processes"),
        match budget {
            Some(bud) => reason(
                "tuning.reason.phpMaxChildren",
                json!({
                    "phpMib": bud.php_mib,
                    "workerMib": php_worker_mib(g.workload),
                    "sites": g.site_count,
                    "busyRatio": busy_site_ratio(g.workload),
                }),
            ),
            None => memory_unknown(),
        },
        true,
        None,
    );
    b.push(
        "php.maxRequests",
        "php",
        "pm.max_requests",
        pool.map_or(Value::Null, |p| json!(p.max_requests)),
        Some(json!(500)),
        Some("requests"),
        reason("tuning.reason.phpMaxRequests", json!({})),
        true,
        None,
    );
    let mem = f.memory_mib;
    let heavy = matches!(g.workload, Workload::Wordpress | Workload::AppHosting);
    b.push(
        "php.opcacheMemory",
        "php",
        "opcache.memory_consumption",
        json!(f.opcache_memory_mib),
        mem.map(|m| {
            json!(match m {
                m if m < 2048 => 64,
                m if m >= 8192 && heavy => 256,
                _ => 128,
            })
        }),
        Some("MiB"),
        match mem {
            Some(m) => reason("tuning.reason.opcacheMemory", json!({ "memoryMib": m })),
            None => memory_unknown(),
        },
        true,
        None,
    );
    b.push(
        "php.opcacheFiles",
        "php",
        "opcache.max_accelerated_files",
        json!(f.opcache_files),
        Some(json!(if heavy || g.site_count >= 50 {
            20000
        } else {
            10000
        })),
        Some("files"),
        reason(
            "tuning.reason.opcacheFiles",
            json!({ "sites": g.site_count }),
        ),
        true,
        None,
    );
}

/// The settings of the MariaDB tuning drop-in the wizard writes, with their recommended values.
pub fn database_settings(f: &Facts, goals: &Goals) -> Option<BTreeMap<&'static str, u64>> {
    let mem = f.memory_mib?;
    let bud = budget(mem, goals);
    let pool_mib = round_down(bud.database_mib, 128).max(128).min(mem * 3 / 4);
    let per_site = match goals.workload {
        Workload::SmallSites | Workload::MailHeavy => 2,
        Workload::Wordpress => 3,
        Workload::AppHosting => 4,
    };
    let by_sites = 50 + goals.site_count * per_site;
    let by_memory = (bud.database_mib / DB_CONNECTION_MIB).max(50);
    let tmp_mib = round_down(bud.database_mib / 32, 16).clamp(16, 256);
    Some(BTreeMap::from([
        ("innodb_buffer_pool_size", pool_mib * MIB),
        ("max_connections", by_sites.min(by_memory).clamp(50, 2000)),
        ("tmp_table_size", tmp_mib * MIB),
        ("max_heap_table_size", tmp_mib * MIB),
        (
            "table_open_cache",
            (200 + goals.site_count * 20).clamp(400, 8000),
        ),
    ]))
}

fn database(b: &mut Builder, f: &Facts, budget: Option<&Budget>, g: &Goals) {
    if f.installed("mariadb") == Some(false) {
        return;
    }
    let rec = database_settings(f, g);
    let cur = |name: &str| {
        f.database
            .as_ref()
            .and_then(|d| d.get(name))
            .cloned()
            .unwrap_or(Value::Null)
    };
    let as_mib = |v: Value| v.as_u64().map_or(Value::Null, |n| json!(n / MIB));
    let db_mib = budget.map(|bud| bud.database_mib);
    b.push(
        "db.innodbBufferPool",
        "database",
        "innodb_buffer_pool_size",
        as_mib(cur("innodb_buffer_pool_size")),
        rec.as_ref()
            .map(|r| json!(r["innodb_buffer_pool_size"] / MIB)),
        Some("MiB"),
        match db_mib {
            Some(m) => reason(
                "tuning.reason.innodbBufferPool",
                json!({ "databaseMib": m }),
            ),
            None => memory_unknown(),
        },
        true,
        None,
    );
    b.push(
        "db.maxConnections",
        "database",
        "max_connections",
        cur("max_connections"),
        rec.as_ref().map(|r| json!(r["max_connections"])),
        Some("connections"),
        match db_mib {
            Some(m) => reason(
                "tuning.reason.maxConnections",
                json!({ "sites": g.site_count, "databaseMib": m, "connectionMib": DB_CONNECTION_MIB }),
            ),
            None => memory_unknown(),
        },
        true,
        None,
    );
    b.push(
        "db.tmpTableSize",
        "database",
        "tmp_table_size / max_heap_table_size",
        as_mib(cur("tmp_table_size")),
        rec.as_ref().map(|r| json!(r["tmp_table_size"] / MIB)),
        Some("MiB"),
        reason(
            "tuning.reason.tmpTableSize",
            json!({ "databaseMib": db_mib }),
        ),
        true,
        None,
    );
    b.push(
        "db.tableOpenCache",
        "database",
        "table_open_cache",
        cur("table_open_cache"),
        rec.as_ref().map(|r| json!(r["table_open_cache"])),
        Some("tables"),
        reason(
            "tuning.reason.tableOpenCache",
            json!({ "sites": g.site_count }),
        ),
        true,
        None,
    );
}

fn cache(b: &mut Builder, f: &Facts, budget: Option<&Budget>) {
    if f.service("redis") != Some("active") {
        return;
    }
    // Never below what the cache holds now, plus a quarter.
    let held = f.redis_used_mib.unwrap_or(0) * 5 / 4;
    b.push(
        "cache.redisMaxmemory",
        "cache",
        "maxmemory (Redis)",
        json!(f.redis_max_bytes.map(|bytes| bytes / MIB)),
        budget.map(|bud| json!(bud.cache_mib.max(64).max(held))),
        Some("MiB"),
        match budget {
            Some(_) if f.redis_evicts => reason("tuning.reason.redisMaxmemory", json!({})),
            Some(_) => reason("tuning.reason.redisNoEviction", json!({})),
            None => memory_unknown(),
        },
        true,
        None,
    );
}

fn kernel(b: &mut Builder, f: &Facts) {
    let cur = |k: &str| f.sysctl.get(k).copied().flatten();
    let swappiness = cur("vm.swappiness");
    // Without swap the kernel has nowhere to swap to, so the value changes nothing.
    let (recommended, why) = if f.swap_mib == Some(0) {
        (json!(swappiness), "tuning.reason.swappinessNoSwap")
    } else {
        (json!(10), "tuning.reason.swappiness")
    };
    b.push(
        "kernel.swappiness",
        "kernel",
        "vm.swappiness",
        json!(swappiness),
        Some(recommended),
        None,
        reason(why, json!({})),
        true,
        None,
    );
    let somaxconn = cur("net.core.somaxconn");
    b.push(
        "kernel.somaxconn",
        "kernel",
        "net.core.somaxconn",
        json!(somaxconn),
        somaxconn.map(|v| json!(v.max(4096))),
        None,
        reason("tuning.reason.somaxconn", json!({})),
        true,
        None,
    );
    let file_max = cur("fs.file-max");
    b.push(
        "kernel.fileMax",
        "kernel",
        "fs.file-max",
        json!(file_max.map(|v| v.to_string())),
        file_max.map(|v| json!(v.max(262_144).to_string())),
        None,
        reason("tuning.reason.fileMax", json!({})),
        true,
        None,
    );
}

/// The size `SystemMaxUse=` names, in MiB (`K`, `M`, `G`, `T` suffixes, 1024-based).
pub fn journal_size_mib(raw: &str) -> Option<u64> {
    let t = raw.trim();
    let (num, mult) = match t.chars().last()? {
        'K' | 'k' => (&t[..t.len() - 1], 1),
        'M' | 'm' => (&t[..t.len() - 1], 1024),
        'G' | 'g' => (&t[..t.len() - 1], 1024 * 1024),
        'T' | 't' => (&t[..t.len() - 1], 1024 * 1024 * 1024),
        _ => (t, 0),
    };
    let n: u64 = num.parse().ok()?;
    Some(if mult == 0 { n / MIB } else { n * mult / 1024 })
}

/// Swap for a server by the Red Hat table: twice the memory up to 2 GiB, the memory up to
/// 8 GiB, then 4 GiB. No hibernation on servers.
pub fn recommended_swap_mib(memory_mib: u64) -> u64 {
    match memory_mib {
        m if m <= 2048 => m * 2,
        m if m <= 8192 => m,
        _ => 4096,
    }
}

fn swap_and_logs(b: &mut Builder, f: &Facts) {
    let swap = match (f.memory_mib, f.root_available_mib) {
        // Never more than a tenth of the free disk.
        (Some(m), Some(free)) => Some(recommended_swap_mib(m).min(free / 10)),
        (Some(m), None) => Some(recommended_swap_mib(m)),
        _ => None,
    };
    let swap_state = match (f.swap_mib, swap) {
        (Some(cur), Some(rec)) if cur >= rec => Some(json!(cur)),
        (_, r) => r.map(|r| json!(r)),
    };
    b.push(
        "swap.size",
        "swap",
        "swap",
        json!(f.swap_mib),
        swap_state,
        Some("MiB"),
        match f.memory_mib {
            Some(m) => reason(
                if f.root_hdd == Some(true) {
                    "tuning.reason.swapHdd"
                } else {
                    "tuning.reason.swap"
                },
                json!({ "memoryMib": m }),
            ),
            None => memory_unknown(),
        },
        false,
        Some("/whm/server/setup"),
    );
    let rec = f
        .root_total_mib
        .map(|t| round_down(t / 20, 64).clamp(256, 2048));
    // Unset means journald's own limit: a tenth of the file system, at most 4 GiB.
    let current = if !f.journal_read {
        None
    } else {
        match &f.journal_max_use {
            Some(raw) => journal_size_mib(raw),
            None => f.root_total_mib.map(|t| (t / 10).min(4096)),
        }
    };
    let recommended = match (current, rec) {
        (Some(c), Some(r)) if c <= r => Some(json!(c)),
        (_, r) => r.map(|r| json!(r)),
    };
    b.push(
        "logs.journalMaxUse",
        "logs",
        "SystemMaxUse (journald)",
        json!(current),
        recommended,
        Some("MiB"),
        reason(
            if f.journal_max_use.is_none() && f.journal_read {
                "tuning.reason.journalDefault"
            } else {
                "tuning.reason.journal"
            },
            json!({ "rootMib": f.root_total_mib }),
        ),
        true,
        None,
    );
}

fn security_and_backups(b: &mut Builder, f: &Facts) {
    for (id, group, setting, current, key, link) in [
        (
            "security.firewall",
            "security",
            "firewall",
            f.firewall_enabled,
            "tuning.reason.firewall",
            "/whm/security/firewall",
        ),
        (
            "security.sshBan",
            "security",
            "SSH auto-ban",
            f.ssh_ban_enabled,
            "tuning.reason.sshBan",
            "/whm/security/intrusion",
        ),
        (
            "backups.schedule",
            "backups",
            "backup schedule",
            f.backups_enabled,
            "tuning.reason.backups",
            "/whm/backups",
        ),
    ] {
        b.push(
            id,
            group,
            setting,
            json!(current),
            current.map(|_| json!(true)),
            None,
            reason(key, json!({})),
            false,
            Some(link),
        );
    }
}

/// The renderer's own check of the nginx workers (the state validator copies them as given).
fn validate_nginx(n: &NginxWorkers) -> Result<()> {
    let os: xpanel_os::NginxWorkers = serde_json::from_value(json!(n)).map_err(|e| {
        XpanelError::new(ErrorCode::Validation, format!("invalid nginx workers: {e}"))
    })?;
    xpanel_os::validate::validate_nginx_workers(&os).map(|_| ())
}

/// The renderer's own check of the Apache workers.
fn validate_apache(a: &ApacheWorkers) -> Result<()> {
    let os: xpanel_os::ApacheWorkers = serde_json::from_value(json!(a)).map_err(|e| {
        XpanelError::new(
            ErrorCode::Validation,
            format!("invalid Apache workers: {e}"),
        )
    })?;
    xpanel_os::validate::validate_apache_workers(&os).map(|_| ())
}

/// The Apache workers with the chosen plan rows applied to `current`.
pub fn apache_from_plan(mut a: ApacheWorkers, items: &[Item]) -> Option<ApacheWorkers> {
    for item in items {
        match item.id {
            "apache.maxRequestWorkers" => {
                let n = item.recommended.as_u64()?;
                a.max_request_workers = n;
                a.server_limit = n;
            }
            "apache.spareServers" => {
                let parts: Vec<u64> = item
                    .recommended
                    .as_str()?
                    .split(" / ")
                    .map(|p| p.parse().ok())
                    .collect::<Option<_>>()?;
                let [s, mn, mx] = parts[..] else { return None };
                a.start_servers = s;
                a.min_spare_servers = mn;
                a.max_spare_servers = mx.min(a.max_request_workers);
            }
            _ => {}
        }
    }
    Some(a)
}

/// The nginx workers with the chosen plan rows applied to `current`.
pub fn nginx_from_plan(mut n: NginxWorkers, items: &[Item]) -> Option<NginxWorkers> {
    for item in items {
        match item.id {
            "nginx.workerProcesses" => n.worker_processes = json!(item.recommended.as_str()?),
            "nginx.workerConnections" => n.worker_connections = item.recommended.as_u64()?,
            "nginx.workerRlimitNofile" => n.worker_rlimit_nofile = item.recommended.as_u64()?,
            _ => {}
        }
    }
    Some(n)
}

/// The pool defaults with the chosen plan rows applied to `current`. `chosen` empty means every
/// PHP row in `items` (used by the tests).
pub fn pool_from_plan(
    mut p: FpmSettings,
    items: &[Item],
    chosen: &[&str],
    f: &Facts,
    g: &Goals,
) -> Option<FpmSettings> {
    let picked = |id: &str| chosen.is_empty() || chosen.contains(&id);
    for item in items.iter().filter(|i| picked(i.id)) {
        match item.id {
            "php.mode" => {
                p.mode = match item.recommended.as_str()? {
                    "dynamic" => FpmMode::Dynamic,
                    _ => FpmMode::Ondemand,
                }
            }
            "php.maxChildren" => p.max_children = item.recommended.as_u64()?,
            "php.maxRequests" => p.max_requests = item.recommended.as_u64()?,
            _ => {}
        }
    }
    // Spare counts follow the children so a dynamic pool stays ordered; ondemand ignores them.
    if p.mode == FpmMode::Dynamic {
        let quarter = (p.max_children / 4).max(1);
        p.min_spare_servers = quarter;
        p.start_servers = quarter;
        p.max_spare_servers = (p.max_children / 2).max(quarter);
    }
    if p.mode == FpmMode::Ondemand && p.process_idle_timeout_sec == 0 {
        p.process_idle_timeout_sec = 10;
    }
    let _ = (f, g);
    Some(p)
}

// --- Reading the facts, applying chosen rows and reverting ---------------------------------------

static APPLY_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The last wizard run, kept beside the database tuning rollback copy (under `server/`).
const RUN_FILE: &str = "panel/server-tuning.json";
const PLAN_NAMESPACE: &str = "server-tuning-plan";
const RUN_NAMESPACE: &str = "server-tuning-run";

fn api(code: ErrorCode, message: impl Into<String>) -> ApiError {
    ApiError::unchanged(code, message)
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> std::result::Result<T, ApiError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| api(ErrorCode::ServiceUnavailable, "server tuning worker failed"))?
        .map_err(ApiError::from_xpanel)
}

/// The desired-state half of the facts, and the number of sites the server hosts.
fn state_facts(store: &StateStore, f: &mut Facts) -> Result<u64> {
    if let Some(s) = store.get_server_settings()? {
        f.host = s.settings.host_tuning.clone().unwrap_or_default();
        f.engine = Some(s.settings.engine);
        f.nginx = Some(s.settings.nginx.clone());
        f.apache = Some(s.settings.apache.clone());
        f.pool = Some(
            s.settings
                .php_pool_defaults
                .clone()
                .unwrap_or_else(crate::server_php::built_in_pool),
        );
    }
    let fw = store.get_firewall_state()?;
    f.firewall_enabled = Some(fw.enabled.unwrap_or(!fw.rules.is_empty()));
    f.ssh_ban_enabled = Some(
        store
            .server_settings()
            .read_value_if_exists("security-tools/ssh-autoban.json")?
            .is_some_and(|v| v["enabled"] == json!(true)),
    );
    f.backups_enabled = Some(store.server_settings().get_backup_schedule()?.enabled);
    Ok(store.live().list_domains(None)?.len() as u64)
}

/// What the wizard reads: the agent's host profile, the desired state and the facts built from
/// both. A host that cannot be read leaves its facts unknown.
async fn read_facts(
    state: &AppState,
    caller: &CallerContext,
) -> std::result::Result<(Value, Facts, u64), ApiError> {
    let profile = state
        .forward_agent_json(Some(caller), Method::GET, "/host/tuning/profile", None)
        .await
        .unwrap_or(Value::Null);
    let mut facts = Facts::from_profile(&profile);
    let store = state.store.clone();
    let (facts, sites) = blocking(move || {
        let sites = state_facts(&store, &mut facts)?;
        Ok((facts, sites))
    })
    .await?;
    Ok((profile, facts, sites))
}

fn plan_revision(goals: &Goals, items: &[Item]) -> String {
    let rows: Vec<Value> = items
        .iter()
        .map(|i| json!([i.id, i.current, i.recommended]))
        .collect();
    panel_config_revision(PLAN_NAMESPACE, &json!({ "goals": goals, "rows": rows }))
}

fn plan_view(goals: &Goals, facts: &Facts, items: &[Item]) -> Value {
    json!({
        "goals": goals,
        "budget": facts.memory_mib.map(|m| {
            let b = budget(m, goals);
            json!({
                "memoryMib": m,
                "reservedMib": b.reserved_mib,
                "spendableMib": b.spendable_mib,
                "databaseMib": b.database_mib,
                "phpMib": b.php_mib,
                "webMib": b.web_mib,
                "cacheMib": b.cache_mib,
            })
        }),
        "items": items,
        "revision": plan_revision(goals, items),
    })
}

fn read_run(store: &StateStore) -> Result<Option<Value>> {
    store.server_settings().read_value_if_exists(RUN_FILE)
}

fn run_view(run: Option<Value>) -> Value {
    match run {
        Some(r) => {
            let revision = panel_config_revision(RUN_NAMESPACE, &r);
            let mut r = r;
            r["revision"] = json!(revision);
            r
        }
        None => Value::Null,
    }
}

fn default_goals(sites: u64) -> Goals {
    Goals {
        workload: Workload::SmallSites,
        site_count: sites.clamp(1, SITE_COUNT_MAX),
        safety_margin_percent: 20,
    }
}

/// `GET /api/server/tuning`: the host profile, the goals to start from, the plan for them and
/// the last run.
pub(crate) async fn view(
    state: &AppState,
    caller: &CallerContext,
) -> std::result::Result<Value, ApiError> {
    let (profile, facts, sites) = read_facts(state, caller).await?;
    let store = state.store.clone();
    let run = blocking(move || read_run(&store)).await?;
    let goals = run
        .as_ref()
        .and_then(|r| Goals::parse(&r["goals"]).ok())
        .unwrap_or_else(|| default_goals(sites));
    let items = plan(&facts, &goals);
    Ok(json!({
        "profile": if profile.is_null() { json!({ "state": "unavailable" }) } else { profile },
        "siteCount": sites,
        "plan": plan_view(&goals, &facts, &items),
        "lastRun": run_view(run),
    }))
}

/// `POST /api/server/tuning/plan`: exactly `{goals}`.
pub(crate) async fn plan_for(
    state: &AppState,
    caller: &CallerContext,
    body: &Map<String, Value>,
) -> std::result::Result<Value, ApiError> {
    if body.len() != 1 || !body.contains_key("goals") {
        return Err(api(ErrorCode::Validation, "exactly goals is required"));
    }
    let goals = Goals::parse(&body["goals"]).map_err(ApiError::from_xpanel)?;
    let (_, facts, _) = read_facts(state, caller).await?;
    let items = plan(&facts, &goals);
    Ok(plan_view(&goals, &facts, &items))
}

/// The `name = value` rows of the tuning drop-in the agent wrote.
pub fn dropin_settings(content: Option<&str>) -> Map<String, Value> {
    let mut out = Map::new();
    for line in content.unwrap_or_default().lines() {
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        let (name, value) = (name.trim(), value.trim());
        if name.is_empty() || name.starts_with('#') || name.starts_with('[') {
            continue;
        }
        let v = match value.parse::<u64>() {
            Ok(n) => json!(n),
            Err(_) => match value.parse::<f64>() {
                Ok(n) => json!(n),
                Err(_) => continue,
            },
        };
        out.insert(name.to_owned(), v);
    }
    out
}

/// What one apply changes, checked in full before the first change.
struct Changes {
    nginx: Option<(NginxWorkers, NginxWorkers)>,
    apache: Option<(ApacheWorkers, ApacheWorkers)>,
    pool: Option<(FpmSettings, FpmSettings)>,
    host: Option<(HostTuning, HostTuning)>,
    /// The Redis memory limit in bytes, before and after.
    redis: Option<(u64, u64)>,
    /// The drop-in settings to write and the drop-in revision they replace.
    database: Option<(Map<String, Value>, String)>,
}

impl Changes {
    fn server_changed(&self) -> bool {
        self.nginx.is_some() || self.apache.is_some() || self.host.is_some()
    }

    /// Saves the chosen server sections in one generation, or puts the previous ones back.
    async fn put_server(
        &self,
        state: &AppState,
        caller: &CallerContext,
        back: bool,
    ) -> std::result::Result<Value, ApiError> {
        fn side<T>(pair: Option<&(T, T)>, back: bool) -> Option<&T> {
            pair.map(|(before, after)| if back { before } else { after })
        }
        put_server(
            state,
            caller,
            side(self.nginx.as_ref(), back),
            side(self.apache.as_ref(), back),
            side(self.host.as_ref(), back),
        )
        .await
    }
}

fn changes(
    facts: &Facts,
    goals: &Goals,
    items: &[Item],
    chosen: &[&str],
    profile: &Value,
) -> std::result::Result<Changes, ApiError> {
    for id in chosen {
        let item = items
            .iter()
            .find(|i| i.id == *id)
            .ok_or_else(|| api(ErrorCode::Validation, format!("unknown tuning item: {id}")))?;
        if !item.managed || item.state != "change" {
            return Err(api(
                ErrorCode::Validation,
                format!("tuning item {id} has no change to apply"),
            ));
        }
    }
    let picked: Vec<Item> = items
        .iter()
        .filter(|i| chosen.contains(&i.id))
        .cloned()
        .collect();
    let invalid = |e: XpanelError| api(ErrorCode::Validation, e.message);
    let nginx = match (
        picked.iter().any(|i| i.id.starts_with("nginx.")),
        &facts.nginx,
    ) {
        (true, Some(cur)) => {
            let next = nginx_from_plan(cur.clone(), &picked)
                .ok_or_else(|| api(ErrorCode::Validation, "the nginx rows are incomplete"))?;
            validate_nginx(&next).map_err(invalid)?;
            Some((cur.clone(), next))
        }
        _ => None,
    };
    let apache = match (
        picked.iter().any(|i| i.id.starts_with("apache.")),
        &facts.apache,
    ) {
        (true, Some(cur)) => {
            let next = apache_from_plan(cur.clone(), &picked)
                .ok_or_else(|| api(ErrorCode::Validation, "the Apache rows are incomplete"))?;
            validate_apache(&next).map_err(invalid)?;
            Some((cur.clone(), next))
        }
        _ => None,
    };
    let pool = match (
        picked
            .iter()
            .any(|i| i.id.starts_with("php.") && !i.id.starts_with("php.opcache")),
        &facts.pool,
    ) {
        (true, Some(cur)) => {
            let next = pool_from_plan(cur.clone(), items, chosen, facts, goals)
                .ok_or_else(|| api(ErrorCode::Validation, "the PHP rows are incomplete"))?;
            xpanel_state::validate::validate_fpm(&next, xpanel_core::Limit::Unlimited)
                .map_err(invalid)?;
            Some((cur.clone(), next))
        }
        _ => None,
    };
    let mut host = (facts.host.clone(), facts.host.clone());
    let mut redis = None;
    for item in &picked {
        // A kernel value keeps its last setting when its line goes, so the value in use now is
        // the one a revert writes back.
        let (before, next, live) = match item.id {
            "kernel.swappiness" => (&mut host.0.swappiness, &mut host.1.swappiness, true),
            "kernel.somaxconn" => (&mut host.0.somaxconn, &mut host.1.somaxconn, true),
            "kernel.fileMax" => (&mut host.0.file_max, &mut host.1.file_max, true),
            "logs.journalMaxUse" => (
                &mut host.0.journal_max_use_mib,
                &mut host.1.journal_max_use_mib,
                false,
            ),
            "php.opcacheMemory" => (
                &mut host.0.opcache_memory_mib,
                &mut host.1.opcache_memory_mib,
                false,
            ),
            "php.opcacheFiles" => (&mut host.0.opcache_files, &mut host.1.opcache_files, false),
            "cache.redisMaxmemory" => {
                redis = facts
                    .redis_max_bytes
                    .zip(item.recommended.as_u64().map(|mib| mib * MIB));
                continue;
            }
            _ => continue,
        };
        if live {
            *before = whole(&item.current);
        }
        *next = whole(&item.recommended);
    }
    let host = (host.0 != host.1).then_some(host);
    let database = if picked.iter().any(|i| i.id.starts_with("db.")) {
        let rec = database_settings(facts, goals)
            .ok_or_else(|| api(ErrorCode::PreconditionFailed, "server memory is unknown"))?;
        let drop_in = &profile["database"]["dropIn"];
        let revision = drop_in["revision"].as_str().ok_or_else(|| {
            api(
                ErrorCode::PreconditionFailed,
                "the MariaDB tuning file could not be read; nothing was changed",
            )
        })?;
        let mut settings = dropin_settings(drop_in["content"].as_str());
        for item in &picked {
            let names: &[&str] = match item.id {
                "db.innodbBufferPool" => &["innodb_buffer_pool_size"],
                "db.maxConnections" => &["max_connections"],
                "db.tmpTableSize" => &["tmp_table_size", "max_heap_table_size"],
                "db.tableOpenCache" => &["table_open_cache"],
                _ => &[],
            };
            for n in names {
                settings.insert((*n).to_owned(), json!(rec[n]));
            }
        }
        Some((settings, revision.to_owned()))
    } else {
        None
    };
    Ok(Changes {
        nginx,
        apache,
        pool,
        host,
        redis,
        database,
    })
}

async fn put_server(
    state: &AppState,
    caller: &CallerContext,
    nginx: Option<&NginxWorkers>,
    apache: Option<&ApacheWorkers>,
    host: Option<&HostTuning>,
) -> std::result::Result<Value, ApiError> {
    let mut body = Map::new();
    body.insert("markSetupComplete".into(), json!(false));
    if let Some(n) = nginx {
        body.insert("nginx".into(), json!(n));
    }
    if let Some(a) = apache {
        body.insert("apache".into(), json!(a));
    }
    if let Some(h) = host {
        body.insert("hostTuning".into(), json!(h));
    }
    state
        .store_mutate(caller, "server.settings.put", Value::Object(body))
        .await
}

async fn put_pool(
    state: &AppState,
    caller: &CallerContext,
    expected: &FpmSettings,
    next: &FpmSettings,
) -> std::result::Result<Value, ApiError> {
    let mut body = json!(next);
    body["expectedRevision"] = json!(panel_config_revision("php-pool-defaults", &json!(expected)));
    state
        .store_mutate(
            caller,
            "server.php.dispatch",
            json!({ "caller": caller, "method": "PUT", "path": "pool-defaults", "body": body }),
        )
        .await
}

async fn put_redis(
    state: &AppState,
    caller: &CallerContext,
    from: u64,
    to: u64,
) -> std::result::Result<(), ApiError> {
    let reply = state
        .forward_agent_json(
            Some(caller),
            Method::POST,
            "/host/databases/services/redis/memory",
            Some(json!({ "maxMemoryBytes": to, "expectedBytes": from })),
        )
        .await?;
    if reply["maxMemoryBytes"].as_u64() != Some(to) {
        return Err(api(
            ErrorCode::ServiceUnavailable,
            "the Redis memory limit was not confirmed",
        ));
    }
    Ok(())
}

async fn db_rollback(
    state: &AppState,
    caller: &CallerContext,
    revision: &str,
) -> std::result::Result<Value, ApiError> {
    let reply = state
        .forward_agent_json(
            Some(caller),
            Method::POST,
            "/host/databases/tuning/rollback",
            Some(json!({ "expectedRevision": revision })),
        )
        .await?;
    if reply["rolledBack"] != true {
        return Err(api(
            ErrorCode::ServiceUnavailable,
            "database rollback was not confirmed",
        ));
    }
    Ok(reply)
}

async fn audit(
    state: &AppState,
    caller: &CallerContext,
    action: &str,
    res: &std::result::Result<Value, ApiError>,
    mut detail: BTreeMap<String, Value>,
) {
    let outcome = crate::audit_outcome(res, &mut detail);
    let _ = state
        .emit_audit(
            xpanel_db::NewAuditEntry {
                actor: caller.username().to_owned(),
                action: action.to_owned(),
                target: "server:tuning".to_owned(),
                detail,
                outcome,
                principal_id: Some(caller.principal_id().to_owned()),
                ip: caller.ip.clone(),
            },
            None,
        )
        .await;
}

/// `POST /api/server/tuning/apply`: exactly `{goals, items, expectedRevision}`. The plan is made
/// again here from fresh facts; the request names rows, never values. Rows go through the path
/// that owns them: the MariaDB tuning drop-in (agent, restart and read-back), the server settings
/// (nginx and Apache workers) and the PHP pool defaults, each applied to the host before the
/// next. A failed step takes back the steps before it.
pub(crate) async fn apply(
    state: &AppState,
    caller: &CallerContext,
    body: &Map<String, Value>,
) -> std::result::Result<Value, ApiError> {
    let ids: Vec<String> = body
        .get("items")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let mut detail = BTreeMap::from([("items".to_owned(), json!(ids))]);
    let _guard = APPLY_LOCK.lock().await;
    let res = apply_inner(state, caller, body, &ids).await;
    if let Ok(run) = &res {
        detail.insert("runId".into(), run["id"].clone());
    }
    audit(
        state,
        caller,
        "server.tuning.apply",
        &res,
        std::mem::take(&mut detail),
    )
    .await;
    res
}

/// Puts the database drop-in back after a later step failed, and says so on the error.
/// The steps of one apply that reached the host.
#[derive(Default)]
struct Done {
    database: Option<String>,
    redis: bool,
    server: bool,
}

/// Takes back the steps before a failed one; `rolledBack` says whether all of them came back.
async fn undo(
    state: &AppState,
    caller: &CallerContext,
    c: &Changes,
    done: &Done,
    mut err: ApiError,
) -> ApiError {
    let mut back = true;
    if done.server {
        back &= c.put_server(state, caller, true).await.is_ok();
    }
    if let Some((before, after)) = c.redis.filter(|_| done.redis) {
        back &= put_redis(state, caller, after, before).await.is_ok();
    }
    if let Some(rev) = &done.database {
        back &= db_rollback(state, caller, rev).await.is_ok();
    }
    err.detail.insert("rolledBack".into(), json!(back));
    err
}

async fn apply_inner(
    state: &AppState,
    caller: &CallerContext,
    body: &Map<String, Value>,
    ids: &[String],
) -> std::result::Result<Value, ApiError> {
    if body.len() != 3
        || !body.contains_key("goals")
        || body.get("items").is_none_or(|v| !v.is_array())
        || body.get("expectedRevision").is_none_or(|v| !v.is_string())
    {
        return Err(api(
            ErrorCode::Validation,
            "exactly goals, items and expectedRevision are required",
        ));
    }
    if ids.is_empty() || ids.len() != body["items"].as_array().map_or(0, Vec::len) {
        return Err(api(
            ErrorCode::Validation,
            "choose at least one row to apply",
        ));
    }
    if ids.iter().collect::<std::collections::BTreeSet<_>>().len() != ids.len() {
        return Err(api(
            ErrorCode::Validation,
            "choose each tuning row only once",
        ));
    }
    let goals = Goals::parse(&body["goals"]).map_err(ApiError::from_xpanel)?;
    let (profile, facts, _) = read_facts(state, caller).await?;
    let items = plan(&facts, &goals);
    if body["expectedRevision"].as_str() != Some(plan_revision(&goals, &items).as_str()) {
        return Err(api(
            ErrorCode::Conflict,
            "the server changed since the plan was made; review the new plan",
        ));
    }
    let chosen: Vec<&str> = ids.iter().map(String::as_str).collect();
    let c = changes(&facts, &goals, &items, &chosen, &profile)?;

    let mut done = Done::default();
    if let Some((settings, revision)) = &c.database {
        let res = state
            .forward_agent_json(
                Some(caller),
                Method::POST,
                "/host/databases/tuning/apply",
                Some(json!({ "settings": settings, "expectedRevision": revision })),
            )
            .await?;
        done.database = Some(
            res["revision"]
                .as_str()
                .filter(|rev| !rev.is_empty() && res["applied"] == true)
                .ok_or_else(|| {
                    api(
                        ErrorCode::ServiceUnavailable,
                        "database tuning was not confirmed",
                    )
                })?
                .to_owned(),
        );
    }
    if let Some((before, after)) = c.redis {
        if let Err(e) = put_redis(state, caller, before, after).await {
            return Err(undo(state, caller, &c, &done, e).await);
        }
        done.redis = true;
    }
    if c.server_changed() {
        if let Err(e) = c.put_server(state, caller, false).await {
            return Err(undo(state, caller, &c, &done, e).await);
        }
        done.server = true;
    }
    if let Some((before, next)) = &c.pool
        && let Err(e) = put_pool(state, caller, before, next).await
    {
        return Err(undo(state, caller, &c, &done, e).await);
    }

    let rows: Vec<Value> = items
        .iter()
        .filter(|i| chosen.contains(&i.id))
        .map(|i| json!({ "id": i.id, "setting": i.setting, "group": i.group, "before": i.current, "after": i.recommended, "unit": i.unit }))
        .collect();
    let run = json!({
        "id": uuid::Uuid::new_v4().to_string(),
        "appliedAt": xpanel_state::now_iso_utc(),
        "actor": caller.username(),
        "goals": goals,
        "items": rows,
        "before": {
            "nginx": c.nginx.as_ref().map(|(b, _)| json!(b)),
            "apache": c.apache.as_ref().map(|(b, _)| json!(b)),
            "pool": c.pool.as_ref().map(|(b, _)| json!(b)),
            "host": c.host.as_ref().map(|(b, _)| json!(b)),
            "redisBytes": c.redis.map(|(b, _)| b),
        },
        "after": {
            "nginx": c.nginx.as_ref().map(|(_, n)| json!(n)),
            "apache": c.apache.as_ref().map(|(_, n)| json!(n)),
            "pool": c.pool.as_ref().map(|(_, n)| json!(n)),
            "host": c.host.as_ref().map(|(_, n)| json!(n)),
            "redisBytes": c.redis.map(|(_, n)| n),
            "databaseRevision": done.database,
        },
        "reverted": null,
    });
    let store = state.store.clone();
    let saved = run.clone();
    blocking(move || {
        store
            .server_settings()
            .write_json_with_mode(RUN_FILE, &saved, 0o600)
    })
    .await?;
    Ok(run_view(Some(run)))
}

fn parse_part<T: serde::de::DeserializeOwned>(v: &Value) -> Option<T> {
    serde_json::from_value(v.clone()).ok()
}

/// `POST /api/server/tuning/revert`: exactly `{expectedRevision}` of the last run. Every part the
/// run changed must still hold the value the run wrote; otherwise nothing is reverted.
pub(crate) async fn revert(
    state: &AppState,
    caller: &CallerContext,
    body: &Map<String, Value>,
) -> std::result::Result<Value, ApiError> {
    let _guard = APPLY_LOCK.lock().await;
    let res = revert_inner(state, caller, body).await;
    let detail = BTreeMap::from([(
        "runId".to_owned(),
        res.as_ref().map_or(Value::Null, |r| r["id"].clone()),
    )]);
    audit(state, caller, "server.tuning.revert", &res, detail).await;
    res
}

async fn revert_inner(
    state: &AppState,
    caller: &CallerContext,
    body: &Map<String, Value>,
) -> std::result::Result<Value, ApiError> {
    let expected = body
        .get("expectedRevision")
        .and_then(Value::as_str)
        .filter(|_| body.len() == 1)
        .ok_or_else(|| {
            api(
                ErrorCode::Validation,
                "exactly expectedRevision is required",
            )
        })?;
    let store = state.store.clone();
    let run = blocking(move || read_run(&store))
        .await?
        .ok_or_else(|| api(ErrorCode::PreconditionFailed, "no tuning run to revert"))?;
    if panel_config_revision(RUN_NAMESPACE, &run) != expected {
        return Err(api(
            ErrorCode::Conflict,
            "the tuning run changed since it was read; reload and try again",
        ));
    }
    if !run["reverted"].is_null() {
        return Err(api(
            ErrorCode::PreconditionFailed,
            "this tuning run was already reverted",
        ));
    }
    let (profile, facts, _) = read_facts(state, caller).await?;
    let changed = || {
        api(
            ErrorCode::Conflict,
            "a setting this run changed was changed again since; review it on its own page",
        )
    };
    let after = &run["after"];
    let before = &run["before"];
    let same = |part: &str, cur: Value| after[part].is_null() || after[part] == cur;
    if !same("nginx", json!(facts.nginx))
        || !same("apache", json!(facts.apache))
        || !same("pool", json!(facts.pool))
        || !same("host", json!(facts.host))
        || !same("redisBytes", json!(facts.redis_max_bytes))
    {
        return Err(changed());
    }
    let db_rev = after["databaseRevision"].as_str();
    if let Some(rev) = db_rev
        && profile["database"]["dropIn"]["revision"].as_str() != Some(rev)
    {
        return Err(changed());
    }
    let nginx: Option<NginxWorkers> = parse_part(&before["nginx"]);
    let apache: Option<ApacheWorkers> = parse_part(&before["apache"]);
    let host: Option<HostTuning> = parse_part(&before["host"]);
    if nginx.is_some() || apache.is_some() || host.is_some() {
        put_server(
            state,
            caller,
            nginx.as_ref(),
            apache.as_ref(),
            host.as_ref(),
        )
        .await?;
    }
    if let (Some(from), Some(to)) = (after["redisBytes"].as_u64(), before["redisBytes"].as_u64()) {
        put_redis(state, caller, from, to).await?;
    }
    if let (Some(prev), Some(cur)) = (
        parse_part::<FpmSettings>(&before["pool"]),
        facts.pool.as_ref(),
    ) {
        put_pool(state, caller, cur, &prev).await?;
    }
    if let Some(rev) = db_rev {
        db_rollback(state, caller, rev).await?;
    }
    let mut run = run;
    run["reverted"] = json!({ "at": xpanel_state::now_iso_utc(), "actor": caller.username() });
    let store = state.store.clone();
    let saved = run.clone();
    blocking(move || {
        store
            .server_settings()
            .write_json_with_mode(RUN_FILE, &saved, 0o600)
    })
    .await?;
    Ok(run_view(Some(run)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(memory_mib: u64, cores: u64) -> Facts {
        Facts {
            cores: Some(cores),
            memory_mib: Some(memory_mib),
            swap_mib: Some(0),
            root_total_mib: Some(memory_mib * 40),
            root_available_mib: Some(memory_mib * 30),
            root_hdd: Some(false),
            services: BTreeMap::from([
                ("mariadb".to_owned(), "active".to_owned()),
                ("redis".to_owned(), "not-installed".to_owned()),
            ]),
            sysctl: BTreeMap::from([
                ("vm.swappiness".to_owned(), Some(60)),
                ("net.core.somaxconn".to_owned(), Some(4096)),
                ("fs.file-max".to_owned(), Some(9_223_372_036_854_775_807)),
            ]),
            journal_read: true,
            journal_max_use: None,
            database: Some(
                json!({
                    "innodb_buffer_pool_size": 134_217_728u64,
                    "max_connections": 151,
                    "tmp_table_size": 16_777_216u64,
                    "max_heap_table_size": 16_777_216u64,
                    "table_open_cache": 2000,
                })
                .as_object()
                .cloned()
                .unwrap(),
            ),
            engine: Some(Engine::Apache),
            nginx: Some(serde_json::from_value(json!(xpanel_os::NginxWorkers::default())).unwrap()),
            apache: Some(
                serde_json::from_value(json!(xpanel_os::ApacheWorkers::default())).unwrap(),
            ),
            pool: Some(serde_json::from_value(json!(xpanel_os::FpmSettings::default())).unwrap()),
            firewall_enabled: Some(true),
            ssh_ban_enabled: Some(false),
            backups_enabled: Some(false),
            ..Facts::default()
        }
    }

    fn goals(workload: Workload, sites: u64) -> Goals {
        Goals {
            workload,
            site_count: sites,
            safety_margin_percent: 20,
        }
    }

    fn rec(items: &[Item], id: &str) -> Value {
        items
            .iter()
            .find(|i| i.id == id)
            .unwrap_or_else(|| panic!("{id} missing"))
            .recommended
            .clone()
    }

    /// The validators that guard the existing settings paths accept what the plan writes.
    fn assert_valid(f: &Facts, g: &Goals) {
        let items = plan(f, g);
        let n = nginx_from_plan(f.nginx.clone().unwrap(), &items).unwrap();
        validate_nginx(&n).unwrap();
        let a = apache_from_plan(f.apache.clone().unwrap(), &items).unwrap();
        validate_apache(&a).unwrap();
        let p = pool_from_plan(f.pool.clone().unwrap(), &items, &[], f, g).unwrap();
        xpanel_state::validate::validate_fpm(&p, xpanel_core::Limit::Unlimited).unwrap();
        let db = database_settings(f, g).unwrap();
        assert!(db["innodb_buffer_pool_size"] >= 128 * MIB);
        assert!(db["innodb_buffer_pool_size"].is_multiple_of(128 * MIB));
        assert!(db["innodb_buffer_pool_size"] <= f.memory_mib.unwrap() * MIB * 3 / 4);
    }

    #[test]
    fn one_core_one_gigabyte_gets_sane_small_values() {
        // A 1 GB VPS reports about 960 MiB.
        let f = facts(960, 1);
        let g = goals(Workload::SmallSites, 10);
        let b = budget(960, &g);
        assert_eq!(b.reserved_mib, 384);
        assert_eq!(b.spendable_mib, 460);
        let items = plan(&f, &g);
        assert_eq!(rec(&items, "nginx.workerConnections"), json!(1024));
        assert_eq!(rec(&items, "nginx.workerRlimitNofile"), json!(8192));
        assert_eq!(rec(&items, "apache.maxRequestWorkers"), json!(25));
        assert_eq!(rec(&items, "php.mode"), json!("ondemand"));
        assert_eq!(rec(&items, "php.maxChildren"), json!(2));
        assert_eq!(rec(&items, "db.innodbBufferPool"), json!(128));
        assert_eq!(rec(&items, "db.maxConnections"), json!(50));
        assert_eq!(rec(&items, "db.tmpTableSize"), json!(16));
        assert_eq!(rec(&items, "php.opcacheMemory"), json!(64));
        assert_eq!(rec(&items, "swap.size"), json!(1920));
        assert_valid(&f, &g);
    }

    #[test]
    fn two_cores_four_gigabytes() {
        let f = facts(3900, 2);
        let g = goals(Workload::Wordpress, 40);
        let items = plan(&f, &g);
        assert_eq!(rec(&items, "nginx.workerConnections"), json!(2048));
        assert_eq!(rec(&items, "db.innodbBufferPool"), json!(768));
        assert_eq!(rec(&items, "db.maxConnections"), json!(170));
        // 1265 MiB for PHP at 64 MiB a worker is 19; ten busy sites share it.
        assert_eq!(rec(&items, "php.maxChildren"), json!(2));
        assert_eq!(rec(&items, "swap.size"), json!(3900));
        assert_valid(&f, &g);
    }

    #[test]
    fn eight_cores_sixteen_gigabytes() {
        let f = facts(15_900, 8);
        let g = goals(Workload::SmallSites, 100);
        let items = plan(&f, &g);
        assert_eq!(rec(&items, "nginx.workerConnections"), json!(4096));
        assert_eq!(rec(&items, "nginx.workerRlimitNofile"), json!(16384));
        assert_eq!(rec(&items, "db.innodbBufferPool"), json!(3072));
        assert_eq!(rec(&items, "db.maxConnections"), json!(250));
        assert_eq!(rec(&items, "db.tmpTableSize"), json!(96));
        assert_eq!(rec(&items, "apache.maxRequestWorkers"), json!(124));
        assert_eq!(rec(&items, "php.maxChildren"), json!(10));
        assert_eq!(rec(&items, "php.opcacheMemory"), json!(128));
        assert_eq!(rec(&items, "swap.size"), json!(4096));
        assert_valid(&f, &g);
    }

    #[test]
    fn sixteen_cores_sixty_four_gigabytes() {
        let f = facts(64_000, 16);
        let g = goals(Workload::AppHosting, 12);
        let items = plan(&f, &g);
        assert_eq!(rec(&items, "php.mode"), json!("dynamic"));
        // 17,812 MiB for PHP supports 185 workers of 96 MiB across six busy pools.
        assert_eq!(budget(64_000, &g).php_mib, 17_812);
        assert_eq!(rec(&items, "php.maxChildren"), json!(30));
        assert_eq!(rec(&items, "db.innodbBufferPool"), json!(17_792));
        assert_eq!(rec(&items, "db.tmpTableSize"), json!(256));
        assert_eq!(rec(&items, "apache.maxRequestWorkers"), json!(339));
        assert_eq!(rec(&items, "php.opcacheMemory"), json!(256));
        assert_valid(&f, &g);
    }

    #[test]
    fn the_kernel_rows_keep_the_exact_file_limit_and_leave_swappiness_without_swap() {
        let mut f = facts(4096, 2);
        let row = |f: &Facts, id: &str| {
            plan(f, &goals(Workload::SmallSites, 5))
                .into_iter()
                .find(|i| i.id == id)
                .unwrap()
        };
        let files = row(&f, "kernel.fileMax");
        assert_eq!(
            (files.state, &files.current),
            ("keep", &json!("9223372036854775807"))
        );
        assert_eq!(whole(&files.recommended), Some(i64::MAX as u64));
        let swappiness = row(&f, "kernel.swappiness");
        assert_eq!(
            (swappiness.state, swappiness.reason.key),
            ("keep", "tuning.reason.swappinessNoSwap")
        );
        f.swap_mib = Some(2048);
        let swappiness = row(&f, "kernel.swappiness");
        assert_eq!(
            (swappiness.state, swappiness.recommended),
            ("change", json!(10))
        );
    }

    #[test]
    fn a_fact_the_host_did_not_report_changes_nothing() {
        let mut f = facts(4096, 2);
        f.memory_mib = None;
        f.database = None;
        let items = plan(&f, &goals(Workload::SmallSites, 5));
        for id in [
            "nginx.workerConnections",
            "php.maxChildren",
            "db.innodbBufferPool",
            "db.maxConnections",
            "swap.size",
        ] {
            let item = items.iter().find(|i| i.id == id).unwrap();
            assert_eq!(item.state, "unknown", "{id}");
        }
        // MariaDB did not answer: its rows are unknown even where the memory is known.
        let mut f = facts(4096, 2);
        f.database = None;
        let items = plan(&f, &goals(Workload::SmallSites, 5));
        assert_eq!(
            items
                .iter()
                .find(|i| i.id == "db.maxConnections")
                .unwrap()
                .state,
            "unknown"
        );
    }

    #[test]
    fn advisory_rows_never_count_as_changes() {
        let items = plan(&facts(2048, 2), &goals(Workload::MailHeavy, 3));
        for i in items.iter().filter(|i| !i.managed) {
            assert!(
                matches!(i.state, "advisory" | "keep" | "unknown"),
                "{}",
                i.id
            );
        }
        assert!(!items.iter().any(|i| i.id == "cache.redisMaxmemory"));
    }

    #[test]
    fn the_redis_limit_never_goes_below_what_the_cache_holds() {
        let mut f = facts(2048, 2);
        f.services.insert("redis".into(), "active".into());
        let redis = |f: &Facts| {
            plan(f, &goals(Workload::SmallSites, 5))
                .into_iter()
                .find(|i| i.id == "cache.redisMaxmemory")
                .unwrap()
        };
        assert_eq!(redis(&f).state, "unknown", "Redis did not answer");
        f.redis_max_bytes = Some(0);
        f.redis_used_mib = Some(800);
        let row = redis(&f);
        assert_eq!(
            (row.state, row.recommended),
            ("change", json!(1000)),
            "a quarter above its use"
        );
        assert_eq!(row.reason.key, "tuning.reason.redisNoEviction");
    }

    #[test]
    fn goals_and_journal_sizes_are_checked() {
        assert!(
            Goals::parse(
                &json!({"workload": "wordpress", "siteCount": 0, "safetyMarginPercent": 20})
            )
            .is_err()
        );
        assert!(
            Goals::parse(
                &json!({"workload": "wordpress", "siteCount": 5, "safetyMarginPercent": 90})
            )
            .is_err()
        );
        assert!(
            Goals::parse(&json!({"workload": "games", "siteCount": 5, "safetyMarginPercent": 20}))
                .is_err()
        );
        assert!(
            Goals::parse(
                &json!({"workload": "mail-heavy", "siteCount": 5, "safetyMarginPercent": 20})
            )
            .is_ok()
        );
        assert_eq!(journal_size_mib("2G"), Some(2048));
        assert_eq!(journal_size_mib("500M"), Some(500));
        assert_eq!(journal_size_mib("x"), None);
    }
}
