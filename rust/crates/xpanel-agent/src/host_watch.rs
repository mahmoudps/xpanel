//! Service watchdog and PHP-FPM guardian: probes the watched host services on loopback and pings
//! the PHP-FPM pools of active accounts, restarting through the reviewed restart path within an
//! hourly budget and mailing root when a service keeps failing.
//!
//! Settings are root desired state in two small panel files; the probe state and the last events
//! live in one file under `/var/lib/xpanel/svc`. A server without saved settings has every service
//! watched and none restarted. With nothing enabled a tick reads two small files and does nothing
//! else.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use xpanel_core::{AccountStatus, AuditOutcome, ErrorCode, PhpHandler, Result, SiteType};
use xpanel_db::NewAuditEntry;

use crate::crypto_util::sha256_hex;
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::HostAction;
use crate::routes::AgentAppState;
use crate::state_store::{atomic_write_json, read_json_if_exists};

pub const HOST_WATCH_STATE: &str = "/var/lib/xpanel/svc/host-watch.json";
pub const WATCHDOG_FILE: &str = "server/service-watchdog.json";
pub const GUARDIAN_FILE: &str = "server/php-guardian.json";
pub const HOST_WATCH_INTERVAL_SECS: u64 = 60;
const EVENTS_KEPT: usize = 200;
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const HOUR_MS: i64 = 3_600_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Probe {
    Http,
    Smtp,
    Imap,
    Mysql,
    Ftp,
    Dns,
}

/// Keyed by the host service id the restart path knows; each says how its protocol answers.
pub const WATCHED_SERVICES: [(&str, Probe, u16); 6] = [
    ("nginx", Probe::Http, 80),
    ("postfix", Probe::Smtp, 25),
    ("dovecot", Probe::Imap, 143),
    ("mariadb", Probe::Mysql, 3306),
    ("pdns", Probe::Dns, 53),
    ("pure-ftpd", Probe::Ftp, 21),
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchdogService {
    pub enabled: bool,
    pub auto_restart: bool,
    pub interval_sec: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Watchdog {
    pub budget_per_hour: u32,
    pub services: BTreeMap<String, WatchdogService>,
}

impl Default for Watchdog {
    fn default() -> Self {
        Self {
            budget_per_hour: 2,
            services: WATCHED_SERVICES
                .iter()
                .map(|(id, ..)| {
                    let service = WatchdogService {
                        enabled: true,
                        auto_restart: false,
                        interval_sec: 120,
                    };
                    ((*id).to_owned(), service)
                })
                .collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Guardian {
    pub enabled: bool,
    pub interval_sec: u32,
    pub timeout_sec: u32,
}

impl Default for Guardian {
    fn default() -> Self {
        Self {
            enabled: false,
            interval_sec: 300,
            timeout_sec: 5,
        }
    }
}

fn invalid(reason: &str, message: &str) -> xpanel_core::XpanelError {
    xpanel_err_detail(
        ErrorCode::Validation,
        message,
        &[("reason", json!(reason)), ("stateChanged", json!(false))],
    )
}

fn whole(v: Option<&Value>, min: u64, max: u64, reason: &str, what: &str) -> Result<u32> {
    v.and_then(Value::as_u64)
        .filter(|n| (min..=max).contains(n))
        .map(|n| n as u32)
        .ok_or_else(|| invalid(reason, &format!("{what} must be from {min} to {max}")))
}

fn flag(v: Option<&Value>) -> bool {
    v.and_then(Value::as_bool).unwrap_or(false)
}

pub fn validate_watchdog_service(row: &Value) -> Result<WatchdogService> {
    Ok(WatchdogService {
        enabled: flag(row.get("enabled")),
        auto_restart: flag(row.get("autoRestart")),
        interval_sec: whole(
            row.get("intervalSec"),
            60,
            3600,
            "watchdog_interval_invalid",
            "the probe interval",
        )?,
    })
}

pub fn validate_watchdog(raw: &Value) -> Result<Watchdog> {
    let services = raw
        .get("services")
        .and_then(Value::as_object)
        .ok_or_else(|| invalid("watchdog_invalid", "the watchdog settings are invalid"))?;
    let mut out = BTreeMap::new();
    for (id, row) in services {
        if !WATCHED_SERVICES.iter().any(|(s, _, _)| s == id) {
            return Err(invalid("watchdog_invalid", "an unknown service was named"));
        }
        out.insert(id.clone(), validate_watchdog_service(row)?);
    }
    Ok(Watchdog {
        budget_per_hour: whole(
            raw.get("budgetPerHour"),
            1,
            12,
            "watchdog_budget_invalid",
            "the restart budget",
        )?,
        services: out,
    })
}

pub fn validate_guardian(raw: &Value) -> Result<Guardian> {
    Ok(Guardian {
        enabled: flag(raw.get("enabled")),
        interval_sec: whole(
            raw.get("intervalSec"),
            60,
            3600,
            "guardian_interval_invalid",
            "the check interval",
        )?,
        timeout_sec: whole(
            raw.get("timeoutSec"),
            1,
            30,
            "guardian_timeout_invalid",
            "the timeout",
        )?,
    })
}

fn read_saved<T: Default>(root: &Path, rel: &str, validate: fn(&Value) -> Result<T>) -> T {
    read_json_if_exists::<Value>(&root.join(rel))
        .ok()
        .flatten()
        .and_then(|v| validate(&v).ok())
        .unwrap_or_default()
}

pub fn read_watchdog(root: &Path) -> Watchdog {
    read_saved(root, WATCHDOG_FILE, validate_watchdog)
}

pub fn read_guardian(root: &Path) -> Guardian {
    read_saved(root, GUARDIAN_FILE, validate_guardian)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchEntry {
    pub failing: bool,
    pub next_at: i64,
    pub restarts: Vec<i64>,
    pub alerted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchEvent {
    pub at: String,
    pub target: String,
    pub kind: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchState {
    #[serde(default)]
    pub services: BTreeMap<String, WatchEntry>,
    #[serde(default)]
    pub pools: BTreeMap<String, i64>,
    #[serde(default)]
    pub events: Vec<WatchEvent>,
}

fn iso_ms(ms: i64) -> String {
    time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
        .map(crate::schedulers::iso)
        .unwrap_or_default()
}

fn push_event(events: &mut Vec<WatchEvent>, at: i64, target: &str, kind: &str) {
    events.push(WatchEvent {
        at: iso_ms(at),
        target: target.to_owned(),
        kind: kind.to_owned(),
    });
    if events.len() > EVENTS_KEPT {
        events.drain(..events.len() - EVENTS_KEPT);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NextStep {
    Nothing,
    Restart,
    /// The service stopped answering and is not restarted by itself: mail root once.
    AlertFailure,
    /// The hourly restart budget is spent: mail root once.
    AlertBudget,
}

/// Records one probe result of a due service and says what to do next. Each restart inside the
/// hour doubles the wait before the next probe, so a crash loop backs off by itself.
pub fn on_probe(
    state: &mut WatchState,
    id: &str,
    row: &WatchdogService,
    budget: u32,
    ok: bool,
    at: i64,
) -> NextStep {
    let WatchState {
        services, events, ..
    } = state;
    let entry = services.entry(id.to_owned()).or_default();
    let interval_ms = i64::from(row.interval_sec) * 1000;
    entry.next_at = at + interval_ms;
    if ok {
        if entry.failing {
            push_event(events, at, id, "recovered");
        }
        entry.failing = false;
        entry.alerted = false;
        return NextStep::Nothing;
    }
    if !entry.failing {
        push_event(events, at, id, "failure");
    }
    entry.failing = true;
    if !row.auto_restart {
        if entry.alerted {
            return NextStep::Nothing;
        }
        entry.alerted = true;
        push_event(events, at, id, "alert");
        return NextStep::AlertFailure;
    }
    entry.restarts.retain(|t| (0..HOUR_MS).contains(&(at - t)));
    if entry.restarts.len() >= budget as usize {
        if entry.alerted {
            return NextStep::Nothing;
        }
        entry.alerted = true;
        push_event(events, at, id, "alert");
        return NextStep::AlertBudget;
    }
    entry.next_at = at + interval_ms * (1_i64 << entry.restarts.len().min(12));
    NextStep::Restart
}

async fn banner(port: u16, send: Option<&[u8]>, expect: fn(&[u8]) -> bool) -> bool {
    let attempt = async {
        let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .ok()?;
        if let Some(bytes) = send {
            s.write_all(bytes).await.ok()?;
        }
        let mut buf = [0u8; 64];
        let n = s.read(&mut buf).await.ok()?;
        Some(expect(&buf[..n]))
    };
    matches!(
        tokio::time::timeout(PROBE_TIMEOUT, attempt).await,
        Ok(Some(true))
    )
}

/// Any reply carrying the query id proves the DNS daemon answers.
async fn dns_answers(port: u16) -> bool {
    let attempt = async {
        let sock = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.ok()?;
        let query = [0x78, 0x70, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 1];
        sock.send_to(&query, ("127.0.0.1", port)).await.ok()?;
        let mut buf = [0u8; 512];
        let n = sock.recv(&mut buf).await.ok()?;
        Some(n >= 2 && buf[..2] == [0x78, 0x70])
    };
    matches!(
        tokio::time::timeout(PROBE_TIMEOUT, attempt).await,
        Ok(Some(true))
    )
}

pub async fn probe_service(probe: Probe, port: u16) -> bool {
    match probe {
        Probe::Smtp | Probe::Ftp => {
            banner(port, None, |b| {
                b.starts_with(b"220 ") || b.starts_with(b"220-")
            })
            .await
        }
        // The kernel still takes connections for a server that hangs, so only its first packet
        // counts: the greeting (protocol 10) or an error, such as too many connections.
        Probe::Mysql => banner(port, None, |b| matches!(b.get(4), Some(10 | 0xff))).await,
        Probe::Imap => {
            banner(port, None, |b| {
                b.starts_with(b"* OK") || b.starts_with(b"* PREAUTH")
            })
            .await
        }
        Probe::Http => {
            banner(
                port,
                Some(b"HEAD / HTTP/1.0\r\nHost: localhost\r\n\r\n"),
                |b| b.starts_with(b"HTTP/"),
            )
            .await
        }
        Probe::Dns => dns_answers(port).await,
    }
}

fn fcgi_record(kind: u8, content: &[u8]) -> Vec<u8> {
    let len = content.len() as u16;
    let mut out = vec![1, kind, 0, 1, (len >> 8) as u8, (len & 0xff) as u8, 0, 0];
    out.extend_from_slice(content);
    out
}

/// A minimal FastCGI request for the pool's ping path: a worker that writes anything back on
/// stdout is alive.
pub fn fpm_ping_request() -> Vec<u8> {
    let ping = xpanel_os::web_backend::FPM_PING_PATH;
    let mut params = Vec::new();
    for (k, v) in [
        ("REQUEST_METHOD", "GET"),
        ("SCRIPT_NAME", ping),
        ("SCRIPT_FILENAME", ping),
        ("QUERY_STRING", ""),
    ] {
        params.extend_from_slice(&[k.len() as u8, v.len() as u8]);
        params.extend_from_slice(k.as_bytes());
        params.extend_from_slice(v.as_bytes());
    }
    let mut out = fcgi_record(1, &[0, 1, 0, 0, 0, 0, 0, 0]);
    out.extend(fcgi_record(4, &params));
    out.extend(fcgi_record(4, &[]));
    out.extend(fcgi_record(5, &[]));
    out
}

async fn ping_pool(socket: &str, timeout: Duration) -> bool {
    let attempt = async {
        let mut s = tokio::net::UnixStream::connect(socket).await.ok()?;
        s.write_all(&fpm_ping_request()).await.ok()?;
        let mut buf = [0u8; 8];
        let n = s.read(&mut buf).await.ok()?;
        Some(n >= 2 && buf[1] == 6)
    };
    matches!(tokio::time::timeout(timeout, attempt).await, Ok(Some(true)))
}

fn alert_text(id: &str, step: &str, restarts: usize) -> (String, String) {
    match step {
        "failure" => (
            format!("xPanel watchdog: {id} does not answer"),
            format!(
                "{id} failed its probe. Its automatic restart is off, so it was left as it is.\n"
            ),
        ),
        "budget" => (
            format!("xPanel watchdog: {id} keeps failing"),
            format!(
                "{id} failed its probe again after {restarts} restarts this hour. No further restart will be tried until the budget clears.\n"
            ),
        ),
        "config_test_failed" => (
            format!("xPanel watchdog: {id} was not restarted"),
            format!("{id} failed its probe and its configuration test, so it was not restarted.\n"),
        ),
        _ => (
            format!("xPanel watchdog: {id} was not restarted"),
            format!("{id} failed its probe and the restart did not complete.\n"),
        ),
    }
}

pub(crate) async fn alert_root(st: &AgentAppState, subject: &str, text: &str) {
    let host = st
        .store
        .get_server_settings()
        .ok()
        .flatten()
        .map(|s| s.hostname)
        .unwrap_or_default();
    if !host.is_empty() {
        let (subject, text) = crate::alerts::in_panel_language(
            &st.store.root_dir().join(xpanel_state::paths::SERVER_DIR),
            subject,
            text,
        );
        let _ = crate::schedulers::send_alert(
            &st.executor,
            &format!("xpanel@{host}"),
            &format!("root@{host}"),
            &subject,
            &text,
        )
        .await;
    }
}

/// PHP-FPM pools of active accounts' PHP sites, as `(username, version)`.
fn active_pools(st: &AgentAppState) -> Result<BTreeSet<(String, String)>> {
    let snapshot = st.store.read_snapshot()?;
    let owners: BTreeMap<&str, &str> = snapshot
        .accounts
        .iter()
        .filter(|a| a.account.status == AccountStatus::Active)
        .map(|a| (a.account.id.as_str(), a.account.username.as_str()))
        .collect();
    Ok(snapshot
        .domains
        .iter()
        .filter(|d| d.site_type == SiteType::Php)
        .filter_map(|d| {
            let php = d.php.as_ref().filter(|p| p.handler == PhpHandler::Fpm)?;
            Some((
                (*owners.get(d.account_id.as_str())?).to_owned(),
                php.version.clone(),
            ))
        })
        .collect())
}

/// One run over the due services and pools.
pub async fn tick(
    st: &std::sync::Arc<AgentAppState>,
    state_path: &Path,
    at: i64,
) -> Result<String> {
    let root = st.store.root_dir();
    let watchdog = read_watchdog(root);
    let guardian = read_guardian(root);
    let watched: Vec<(&str, Probe, u16, &WatchdogService)> = WATCHED_SERVICES
        .iter()
        .filter_map(|(id, probe, port)| {
            let row = watchdog.services.get(*id).filter(|r| r.enabled)?;
            installed(id).then_some((*id, *probe, *port, row))
        })
        .collect();
    if watched.is_empty() && !guardian.enabled {
        return Ok("nothing watched".to_owned());
    }
    let mut state: WatchState = read_json_if_exists(state_path)
        .ok()
        .flatten()
        .unwrap_or_default();
    let mut failing = 0;
    for (id, probe, port, row) in watched {
        if state
            .services
            .get(id)
            .is_some_and(|e| e.waits(row.interval_sec, at))
        {
            continue;
        }
        // One lost answer on a busy server is no failure.
        let ok = probe_service(probe, port).await || probe_service(probe, port).await;
        // The services of a server that has just started are still starting: ask again at the next run.
        if !ok && crate::server_health::monotonic_secs() < crate::server_health::STOPPED_AFTER_SECS
        {
            continue;
        }
        failing += usize::from(!ok);
        match on_probe(&mut state, id, row, watchdog.budget_per_hour, ok, at) {
            NextStep::Nothing => {}
            NextStep::AlertFailure => {
                let (subject, text) = alert_text(id, "failure", 0);
                alert_root(st, &subject, &text).await;
            }
            NextStep::AlertBudget => {
                let restarts = state.services.get(id).map_or(0, |e| e.restarts.len());
                let (subject, text) = alert_text(id, "budget", restarts);
                alert_root(st, &subject, &text).await;
            }
            NextStep::Restart => {
                match crate::host_info::restart_host_service(&st.executor, id, &st.os).await {
                    Ok(_) => {
                        if let Some(e) = state.services.get_mut(id) {
                            e.restarts.push(at);
                        }
                        push_event(&mut state.events, at, id, "restart");
                    }
                    Err(err) => {
                        let kind = if err.code == ErrorCode::ConfigTestFailed {
                            "config_test_failed"
                        } else {
                            "restart_failed"
                        };
                        push_event(&mut state.events, at, id, kind);
                        let first = state.services.get_mut(id).is_some_and(|e| {
                            let first = !e.alerted;
                            e.alerted = true;
                            first
                        });
                        if first {
                            let (subject, text) = alert_text(id, kind, 0);
                            alert_root(st, &subject, &text).await;
                        }
                    }
                }
            }
        }
    }
    if guardian.enabled {
        let pools = active_pools(st)?;
        state
            .pools
            .retain(|k, _| pools.iter().any(|(u, v)| *k == format!("{u}:{v}")));
        for (user, version) in pools {
            let key = format!("{user}:{version}");
            let interval_ms = i64::from(guardian.interval_sec) * 1000;
            let next = state.pools.get(&key).copied().unwrap_or(0);
            if (at + 1..=at + interval_ms).contains(&next) {
                continue;
            }
            state.pools.insert(key.clone(), at + interval_ms);
            let Ok(paths) = xpanel_os::web_backend::fpm_paths(&user, &version) else {
                continue;
            };
            if ping_pool(
                &paths.socket,
                Duration::from_secs(guardian.timeout_sec.into()),
            )
            .await
            {
                continue;
            }
            failing += 1;
            push_event(&mut state.events, at, &key, "failure");
            let open = crate::compiler::open_fpm_socket(&paths);
            let restart = HostAction::Systemd {
                verb: "restart".to_owned(),
                unit: paths.unit,
            };
            let restarted = st.executor.run_action(&open).await.is_ok()
                && st.executor.run_action(&restart).await.is_ok();
            push_event(
                &mut state.events,
                at,
                &key,
                if restarted {
                    "restart"
                } else {
                    "restart_failed"
                },
            );
        }
    }
    if let Some(dir) = state_path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("cannot create {}: {e}", dir.display()),
            )
        })?;
    }
    atomic_write_json(state_path, &state, 0o600)?;
    let stamp = iso_ms(at);
    for event in state.events.iter().filter(|e| e.at == stamp) {
        let point = match event.kind.as_str() {
            "failure" => "service.failure",
            "recovered" => "service.recovery",
            _ => continue,
        };
        if WATCHED_SERVICES
            .iter()
            .any(|(id, _, _)| *id == event.target)
        {
            crate::lifecycle_hooks::service_event(st, point, &event.target, "watchdog");
        }
    }
    Ok(format!("{failing} failing"))
}

fn revision<T: Serialize>(tag: &str, value: &T) -> String {
    sha256_hex(format!("{tag}:{}", json!(value)).as_bytes())
}

/// A watched service that is not on this host is neither probed nor reported as down.
fn installed(id: &str) -> bool {
    crate::mail_policy::service_installed(id)
}

impl WatchEntry {
    /// Whether the next probe is still to come. One later than the longest wait [`on_probe`] sets
    /// was saved while the clock ran ahead.
    fn waits(&self, interval_sec: u32, at: i64) -> bool {
        let longest = i64::from(interval_sec) * 1000 * (1_i64 << self.restarts.len().min(12));
        (at + 1..=at + longest).contains(&self.next_at)
    }

    /// The last probe's answer, or `None` when the service is not watched now or its next probe is
    /// overdue: that answer says nothing about the present.
    fn failing_now(&self, row: Option<&WatchdogService>, now: i64) -> Option<bool> {
        let current = self.next_at + 2 * HOST_WATCH_INTERVAL_SECS as i64 * 1000;
        (row.is_some_and(|r| r.enabled) && now <= current).then_some(self.failing)
    }
}

/// The watched services whose last probe failed and that still give no answer: a service may have
/// started since that probe.
pub async fn unanswered_now(root: &Path, state_path: &Path, now: i64) -> Vec<&'static str> {
    let failing = unanswered(root, state_path, now);
    let mut still = Vec::new();
    for (id, probe, port) in WATCHED_SERVICES {
        if failing.contains(&id) && !probe_service(probe, port).await {
            still.push(id);
        }
    }
    still
}

/// The PHP pools of active accounts without a socket, as (account, version), but for the units of
/// `waiting`, which are still to start. Asked twice: a pool that restarts makes its socket anew.
pub async fn pools_without_socket(
    st: &AgentAppState,
    waiting: &BTreeSet<String>,
) -> Vec<(String, String)> {
    let engine = st
        .store
        .live()
        .read_snapshot()
        .ok()
        .and_then(|s| s.server.map(|s| s.settings.engine));
    if engine != Some(xpanel_core::Engine::Apache) {
        return Vec::new();
    }
    let mut gone: Vec<_> = active_pools(st)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(user, version)| {
            let paths = xpanel_os::web_backend::fpm_paths(&user, &version).ok()?;
            (!waiting.contains(&paths.unit)).then_some((user, version, paths.socket))
        })
        .collect();
    let missing = |socket: &str| !Path::new(socket).exists();
    gone.retain(|(.., socket)| missing(socket));
    if !gone.is_empty() {
        tokio::time::sleep(Duration::from_secs(3)).await;
        gone.retain(|(.., socket)| missing(socket));
    }
    gone.into_iter()
        .map(|(user, version, _)| (user, version))
        .collect()
}

/// The watched services that did not answer their last probe.
fn unanswered(root: &Path, state_path: &Path, now: i64) -> Vec<&'static str> {
    let watchdog = read_watchdog(root);
    let state: WatchState = read_json_if_exists(state_path)
        .ok()
        .flatten()
        .unwrap_or_default();
    WATCHED_SERVICES
        .iter()
        .map(|(id, ..)| *id)
        .filter(|id| {
            let entry = state.services.get(*id);
            entry.and_then(|e| e.failing_now(watchdog.services.get(*id), now)) == Some(true)
        })
        .collect()
}

/// `GET /host/watchdog`: the saved settings, every watchable service with its live probe state,
/// and every event kept, the newest first.
pub fn watchdog_view(root: &Path, state_path: &Path, now: i64) -> Value {
    let watchdog = read_watchdog(root);
    let state: WatchState = read_json_if_exists(state_path)
        .ok()
        .flatten()
        .unwrap_or_default();
    let services: Vec<Value> = WATCHED_SERVICES
        .iter()
        .map(|(id, probe, port)| {
            let row = watchdog.services.get(*id);
            let entry = state.services.get(*id);
            json!({
                "id": id,
                "installed": installed(id),
                "probe": probe,
                "port": port,
                "enabled": row.is_some_and(|r| r.enabled),
                "autoRestart": row.is_some_and(|r| r.auto_restart),
                "intervalSec": row.map_or(60, |r| r.interval_sec),
                "failing": entry.and_then(|e| e.failing_now(row, now)),
                "nextProbeAt": entry.map(|e| iso_ms(e.next_at)),
                "restartsLastHour": entry.map(|e| e.restarts.iter().filter(|t| now - **t < HOUR_MS).count()),
            })
        })
        .collect();
    let events: Vec<&WatchEvent> = state.events.iter().rev().collect();
    json!({
        "budgetPerHour": watchdog.budget_per_hour,
        "services": services,
        "events": events,
        "revision": revision("service-watchdog", &watchdog),
    })
}

pub fn guardian_view(root: &Path, state_path: &Path) -> Value {
    let guardian = read_guardian(root);
    let state: WatchState = read_json_if_exists(state_path)
        .ok()
        .flatten()
        .unwrap_or_default();
    let events: Vec<&WatchEvent> = state
        .events
        .iter()
        .rev()
        .filter(|e| e.target.contains(':'))
        .collect();
    json!({
        "enabled": guardian.enabled,
        "intervalSec": guardian.interval_sec,
        "timeoutSec": guardian.timeout_sec,
        "events": events,
        "revision": revision("php-guardian", &guardian),
    })
}

fn check_revision(body: &Value, current: &str, what: &str) -> Result<()> {
    if body.get("expectedRevision").and_then(Value::as_str) == Some(current) {
        return Ok(());
    }
    Err(xpanel_err_detail(
        ErrorCode::Conflict,
        format!("the {what} changed; reload before saving"),
        &[("stateChanged", json!(false))],
    ))
}

async fn audit(st: &AgentAppState, actor: &str, action: &str, target: &str, detail: Value) {
    let detail = detail
        .as_object()
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    let _ = st
        .db
        .append_audit(NewAuditEntry {
            actor: actor.to_owned(),
            action: action.to_owned(),
            target: target.to_owned(),
            detail,
            outcome: AuditOutcome::Ok,
            principal_id: None,
            ip: None,
        })
        .await;
}

/// `PUT /host/watchdog` (all settings) or `PUT /host/watchdog/{service}` (one service row).
pub async fn put_watchdog(
    st: &AgentAppState,
    actor: &str,
    service: Option<&str>,
    body: &Value,
) -> Result<Value> {
    let root = st.store.root_dir();
    let current = read_watchdog(root);
    check_revision(
        body,
        &revision("service-watchdog", &current),
        "watchdog settings",
    )?;
    let next = match service {
        None => validate_watchdog(body)?,
        Some(id) => {
            if !WATCHED_SERVICES.iter().any(|(s, _, _)| *s == id) {
                return Err(xpanel_err(
                    ErrorCode::NotFound,
                    "that service is not watchable",
                ));
            }
            let mut next = current.clone();
            next.services
                .insert(id.to_owned(), validate_watchdog_service(body)?);
            next
        }
    };
    atomic_write_json(&root.join(WATCHDOG_FILE), &next, 0o640)?;
    let enabled: Vec<&String> = next
        .services
        .iter()
        .filter(|(_, r)| r.enabled)
        .map(|(k, _)| k)
        .collect();
    audit(
        st,
        actor,
        "server.watchdog.updated",
        "server:watchdog",
        json!({ "enabled": enabled }),
    )
    .await;
    Ok(watchdog_view(root, Path::new(HOST_WATCH_STATE), now_ms()))
}

/// `PUT /host/php-guardian`.
pub async fn put_guardian(st: &AgentAppState, actor: &str, body: &Value) -> Result<Value> {
    let root = st.store.root_dir();
    check_revision(
        body,
        &revision("php-guardian", &read_guardian(root)),
        "PHP-FPM guardian",
    )?;
    let next = validate_guardian(body)?;
    atomic_write_json(&root.join(GUARDIAN_FILE), &next, 0o640)?;
    audit(
        st,
        actor,
        "server.php_guardian.updated",
        "server:php-guardian",
        json!({ "enabled": next.enabled }),
    )
    .await;
    Ok(guardian_view(root, Path::new(HOST_WATCH_STATE)))
}

pub fn now_ms() -> i64 {
    (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(auto: bool) -> WatchdogService {
        WatchdogService {
            enabled: true,
            auto_restart: auto,
            interval_sec: 60,
        }
    }

    #[tokio::test]
    async fn a_service_answers_with_the_greeting_of_its_protocol() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        for (probe, said, answers) in [
            (
                Probe::Mysql,
                &b"k\0\0\0\n5.5.5-10.11.14-MariaDB\0"[..],
                true,
            ),
            (
                Probe::Mysql,
                b"\x17\0\0\0\xff\x10\x04Too many connections",
                true,
            ),
            (Probe::Mysql, b"", false),
            (Probe::Ftp, b"220---------- Welcome\r\n", true),
            (Probe::Ftp, b"421 Too many users\r\n", false),
            (Probe::Smtp, b"220 mail ESMTP\r\n", true),
            (Probe::Imap, b"220 mail ESMTP\r\n", false),
        ] {
            let serve = async {
                let (mut client, _) = listener.accept().await.unwrap();
                client.write_all(said).await.unwrap();
            };
            let (answered, ()) = tokio::join!(probe_service(probe, port), serve);
            assert_eq!(answered, answers, "{probe:?} {said:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_hung_server_whose_port_is_open_does_not_answer() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        for probe in [Probe::Mysql, Probe::Ftp, Probe::Smtp, Probe::Http] {
            assert!(!probe_service(probe, port).await, "{probe:?}");
        }
    }

    #[test]
    fn every_service_is_watched_and_none_restarted_until_root_says_otherwise() {
        let dir = crate::test_dir::TestDir::new("watch-default");
        let watchdog = read_watchdog(&dir);
        assert_eq!(watchdog.services.len(), WATCHED_SERVICES.len());
        assert!(
            watchdog
                .services
                .values()
                .all(|s| s.enabled && !s.auto_restart)
        );
    }

    #[test]
    fn a_failing_service_restarts_within_budget_then_alerts_once() {
        let mut st = WatchState::default();
        let t = 1_000_000;
        assert_eq!(
            on_probe(&mut st, "nginx", &row(true), 2, false, t),
            NextStep::Restart
        );
        st.services.get_mut("nginx").unwrap().restarts.push(t);
        // Backoff: the next probe waits twice the interval after one restart.
        assert_eq!(
            on_probe(&mut st, "nginx", &row(true), 2, false, t + 1),
            NextStep::Restart
        );
        assert_eq!(st.services["nginx"].next_at, t + 1 + 120_000);
        st.services.get_mut("nginx").unwrap().restarts.push(t + 1);
        assert_eq!(
            on_probe(&mut st, "nginx", &row(true), 2, false, t + 2),
            NextStep::AlertBudget
        );
        assert_eq!(
            on_probe(&mut st, "nginx", &row(true), 2, false, t + 3),
            NextStep::Nothing
        );
        // The budget clears after an hour.
        assert_eq!(
            on_probe(&mut st, "nginx", &row(true), 2, false, t + HOUR_MS + 5),
            NextStep::Restart
        );
        let kinds: Vec<&str> = st.events.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(kinds, ["failure", "alert"]);
    }

    #[test]
    fn a_probe_waits_its_interval_and_not_for_a_clock_that_ran_ahead() {
        let mut entry = WatchEntry {
            next_at: 60_000,
            ..Default::default()
        };
        assert!(entry.waits(60, 0) && entry.waits(60, 59_999));
        assert!(!entry.waits(60, 60_000));
        entry.next_at = 172_800_000;
        assert!(!entry.waits(60, 0));
        entry.restarts = vec![0, 0];
        entry.next_at = 240_000;
        assert!(entry.waits(60, 0));
    }

    #[test]
    fn the_views_show_every_event_kept_newest_first() {
        let dir = crate::test_dir::TestDir::new("watch-events");
        let path = dir.join("watch.json");
        let mut state = WatchState::default();
        for second in 0..EVENTS_KEPT as i64 + 6 {
            let target = if second % 2 == 0 { "nginx" } else { "fpm:shop" };
            push_event(&mut state.events, second * 1000, target, "failure");
        }
        atomic_write_json(&path, &state, 0o600).unwrap();
        let events = watchdog_view(&dir, &path, 0)["events"].clone();
        assert_eq!(events.as_array().unwrap().len(), EVENTS_KEPT);
        assert_eq!(events[0]["at"], json!(iso_ms(205_000)));
        let pools = guardian_view(&dir, &path)["events"].clone();
        assert_eq!(pools.as_array().unwrap().len(), EVENTS_KEPT / 2);
    }

    #[test]
    fn recovery_is_recorded_and_clears_the_alert() {
        let mut st = WatchState::default();
        let steps = [(false, 10), (false, 15), (true, 20)]
            .map(|(ok, at)| on_probe(&mut st, "postfix", &row(false), 2, ok, at));
        // Without a restart of its own, a failure is told once.
        assert_eq!(
            steps,
            [NextStep::AlertFailure, NextStep::Nothing, NextStep::Nothing]
        );
        assert!(!st.services["postfix"].failing);
        let kinds: Vec<&str> = st.events.iter().map(|e| e.kind.as_str()).collect();
        assert_eq!(kinds, ["failure", "alert", "recovered"]);
    }

    #[test]
    fn a_probe_result_counts_only_while_the_service_is_watched_and_probed() {
        let dir = crate::test_dir::TestDir::new("watch-now");
        std::fs::create_dir_all(dir.join("server")).unwrap();
        let path = dir.join("watch.json");
        let mut state = WatchState::default();
        on_probe(&mut state, "nginx", &row(false), 2, false, 0);
        atomic_write_json(&path, &state, 0o600).unwrap();
        let watch = |enabled: bool| {
            let mut settings = Watchdog::default();
            let service = WatchdogService {
                enabled,
                ..row(false)
            };
            settings.services.insert("nginx".into(), service);
            atomic_write_json(&dir.join(WATCHDOG_FILE), &settings, 0o640).unwrap();
        };
        let shown = |now| watchdog_view(&dir, &path, now)["services"][0]["failing"].clone();
        watch(true);
        assert_eq!(unanswered(&dir, &path, 60_000), ["nginx"]);
        assert_eq!(shown(60_000), json!(true));
        // The probe that was due did not come.
        assert!(unanswered(&dir, &path, HOUR_MS).is_empty());
        assert_eq!(shown(HOUR_MS), json!(null));
        watch(false);
        assert!(unanswered(&dir, &path, 60_000).is_empty());
        assert_eq!(shown(60_000), json!(null));
    }

    #[test]
    fn settings_validate_known_services_and_bounds() {
        let ok = validate_watchdog(&json!({
            "budgetPerHour": 3,
            "services": { "nginx": { "enabled": true, "autoRestart": true, "intervalSec": 120 } }
        }))
        .unwrap();
        assert_eq!(ok.services["nginx"].interval_sec, 120);
        assert!(
            validate_watchdog(&json!({ "budgetPerHour": 3, "services": { "sshd": {} } })).is_err()
        );
        assert!(validate_watchdog(&json!({ "budgetPerHour": 0, "services": {} })).is_err());
        assert!(
            validate_guardian(&json!({ "enabled": true, "intervalSec": 30, "timeoutSec": 5 }))
                .is_err()
        );
    }

    #[test]
    fn the_fpm_ping_is_a_well_formed_fastcgi_request() {
        let req = fpm_ping_request();
        assert_eq!(&req[..8], &[1, 1, 0, 1, 0, 8, 0, 0]);
        assert_eq!(&req[req.len() - 8..], &[1, 5, 0, 1, 0, 0, 0, 0]);
        let ping = xpanel_os::web_backend::FPM_PING_PATH.as_bytes();
        assert!(req.windows(ping.len()).any(|w| w == ping));
    }
}
