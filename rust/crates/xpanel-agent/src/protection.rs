//! The minute of the protection: it ends the attack mode in time and writes down what the firewall
//! and the website rules refused. Beside it, the answer to "what happens to this address?".

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::Path;
use std::sync::{Arc, LazyLock};

use serde::Deserialize;
use serde_json::{Value, json};
use time::OffsetDateTime;
use xpanel_core::{ErrorCode, Result};
use xpanel_os::types::ServerSettings;
use xpanel_state::types::{AttackMode, FirewallProtocol, StoredFirewallState};
use xpanel_state::validate::{ParsedCidr, parse_cidr_str, parse_ip_str};

use crate::error::xpanel_err;
use crate::firewall_plan::{LiveSets, PanelPorts, Plan, banned_ports};
use crate::ports::StateSnapshot;
use crate::protection_history::{Answer, HISTORY_DIR, History, Hour, Query, REQUESTS};
use crate::routes::AgentAppState;
use crate::state_store::read_json_if_exists;

pub const INTERVAL_SECS: u64 = 60;
const ATTACK_MODE: &str = "server/attack-mode.json";
const MARK: &str = "website-rules-read.json";

static HISTORY: LazyLock<History> = LazyLock::new(|| History::new(Path::new(HISTORY_DIR)));

pub async fn tick(state: Arc<AgentAppState>) -> Result<String> {
    let ended = end_attack(&state).await?;
    if let Err(e) = crate::domain_proof::note_holders(&state) {
        tracing::warn!(error = %e, "who has which domain was not written down");
    }
    let collected = crate::firewall_hits::collect(&state.executor).await;
    crate::bad_addresses::count(collected.known);
    let mut hour = collected.hour;
    crate::outgoing::collect(&state.executor, &collected.outgoing).await;
    let store = state.store.clone();
    let (counted, matched) = tokio::task::spawn_blocking(move || -> Result<(usize, Vec<_>)> {
        let now = OffsetDateTime::now_utc();
        let snapshot = store.read_snapshot()?;
        crate::outgoing::write_down(store.root_dir(), &snapshot, !collected.outgoing.is_empty())?;
        let sites = crate::waf_events::sites(&snapshot.domains);
        let matched = crate::waf_events::read_new(
            Path::new(xpanel_os::web::MODSEC_AUDIT_LOG),
            &Path::new(HISTORY_DIR).join(MARK),
            &sites,
            &crate::schedulers::iso(now),
        )?;
        for seen in &matched {
            *hour.gates.entry(seen.hit.gate().to_owned()).or_default() += seen.hit.hits;
        }
        hour.waf = matched.iter().map(|seen| seen.hit.clone()).collect();
        crate::waf_events::take_refused(
            Path::new(xpanel_os::web::NGINX_REFUSED_LOG),
            &sites,
            &crate::schedulers::iso(now),
            &mut hour,
        )?;
        if !hour.refusals.is_empty() || !hour.waf.is_empty() {
            name_countries(&mut hour);
        }
        let rows = hour.refusals.len() + hour.waf.len();
        HISTORY.add(now, hour)?;
        Ok((rows, matched))
    })
    .await
    .map_err(|e| xpanel_err(ErrorCode::ServiceUnavailable, e.to_string()))??;
    let now = xpanel_os::time_util::now_epoch_millis();
    let moved = crate::waf_sensor::tick(&state, matched, now).await?;
    let pushed = crate::cloudflare_waf::tick(&state, now).await?;
    Ok(format!(
        "{counted} refusals written down{}{}{pushed}",
        if ended { "; attack mode ended" } else { "" },
        if moved { "; site sensors moved on" } else { "" },
    ))
}

/// Writes down what the firewall refused since the last minute, before its table is loaded anew.
pub(crate) async fn write_down(executor: &crate::executor::LinuxHostExecutor) {
    let collected = crate::firewall_hits::collect(executor).await;
    crate::outgoing::collect(executor, &collected.outgoing).await;
    crate::bad_addresses::count(collected.known);
    let mut hour = collected.hour;
    let kept = tokio::task::spawn_blocking(move || {
        if !hour.refusals.is_empty() {
            name_countries(&mut hour);
        }
        HISTORY.add(OffsetDateTime::now_utc(), hour)
    })
    .await;
    if !matches!(kept, Ok(Ok(()))) {
        tracing::warn!("what the firewall refused in the last minute was not written down");
    }
}

/// Requests the websites got since the last count.
pub fn count_requests(now: OffsetDateTime, requests: u64) -> Result<()> {
    let gates = [(REQUESTS.to_owned(), requests)].into();
    HISTORY.add(
        now,
        Hour {
            gates,
            ..Default::default()
        },
    )
}

fn name_countries(hour: &mut Hour) {
    let Ok(db) = std::fs::read(xpanel_os::geoip::GEOIP_DATABASE) else {
        return;
    };
    let Ok(reader) = xpanel_os::geoip::Reader::new(&db) else {
        return;
    };
    let country = |address: &str| reader.country(address.parse::<IpAddr>().ok()?);
    for row in &mut hour.refusals {
        row.country = country(&row.address);
    }
    for row in &mut hour.waf {
        row.country = country(&row.address);
    }
}

/// Puts the usual limits back once the time of the attack mode is over. Its record goes last, so a
/// failed pass is tried again the next minute.
async fn end_attack(state: &AgentAppState) -> Result<bool> {
    let path = state.store.root_dir().join(ATTACK_MODE);
    let Some(mode) = read_json_if_exists::<AttackMode>(&path)? else {
        return Ok(false);
    };
    if mode.until_ms > xpanel_os::time_util::now_epoch_millis() {
        return Ok(false);
    }
    state
        .reconciler
        .reconcile_async(false, "system:attack-mode", Default::default())
        .await?;
    // A new attack mode may have started while the server was changing.
    if read_json_if_exists::<AttackMode>(&path)?.is_some_and(|m| m.until_ms == mode.until_ms) {
        std::fs::remove_file(&path)
            .map_err(|e| xpanel_err(ErrorCode::ServiceUnavailable, e.to_string()))?;
    }
    Ok(true)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct TestRequest {
    address: String,
    /// The administration's port when left out.
    port: Option<u16>,
    #[serde(default)]
    udp: bool,
    /// Rules that are not saved yet; the saved ones when left out.
    firewall: Option<StoredFirewallState>,
}

/// The saved rules as the kernel gets them, and what else the server opens.
struct Saved {
    snapshot: StateSnapshot,
    settings: ServerSettings,
    panels: PanelPorts,
}

impl Saved {
    fn read(state: &AgentAppState) -> Result<Self> {
        let snapshot = state.store.read_snapshot()?;
        let settings = snapshot
            .server
            .as_ref()
            .map(|s| crate::compiler::to_os_server_settings(&s.settings))
            .ok_or_else(|| {
                xpanel_err(
                    ErrorCode::PreconditionFailed,
                    "the server is not set up yet",
                )
            })?;
        let mut panels = crate::panel_binding::saved_firewall_ports()?;
        let os = xpanel_os::profile_for_supported_os(&state.os)?;
        let tls = crate::phpmyadmin::certificate(&snapshot, &settings.hostname);
        if let Some(view) = crate::phpmyadmin::observe(&os, state.store.root_dir(), None, tls) {
            panels.panel.extend(crate::phpmyadmin::ports(&view));
        }
        Ok(Self {
            snapshot,
            settings,
            panels,
        })
    }

    /// `firewall` takes the place of the saved rules.
    fn plan(&self, firewall: Option<&StoredFirewallState>, root: &Path) -> Result<Plan> {
        let firewall = match firewall {
            Some(rules) => xpanel_state::validate::validate_stored_firewall_state(rules)?,
            None => crate::compiler::stored_firewall(&self.snapshot, &self.settings)?,
        };
        let database = Path::new(xpanel_os::geoip::GEOIP_DATABASE);
        let mut plan = Plan::new(&firewall, &self.settings, &self.panels, database)?;
        plan.passages = crate::compiler::passages(&self.snapshot, Some(root))?;
        Ok(plan)
    }
}

/// What the kernel filters now, the doors of the server and whether a program answers at each.
pub(crate) async fn status(state: &AgentAppState) -> Result<Value> {
    let ss = crate::panel_binding::ss_argv();
    let (host, listening) = tokio::join!(
        crate::firewall_services::observe_firewall(&state.executor),
        state.executor.run_command(&ss),
    );
    let listening = listening
        .ok()
        .filter(|out| out.ok)
        .map(|out| crate::panel_binding::listening_ports(&out.stdout));
    let saved = Saved::read(state)?;
    let plan = saved.plan(None, state.store.root_dir())?;
    let answers = |has: &dyn Fn(u16) -> bool| {
        let ports = listening.as_ref()?;
        Some(ports.iter().any(|port| has(*port)))
    };
    let doors: Vec<Value> = plan
        .doors
        .iter()
        .map(|door| {
            json!({
                "id": door.id, "ports": door.ports, "fixed": door.fixed,
                "answers": answers(&|port| door.has(port)),
            })
        })
        .collect();
    // What else is open: by a rule, and by the server for its own programs. Only TCP ports are read.
    let opened: Vec<Value> = plan
        .opening_rules()
        .map(|rule| {
            let udp_only = rule.protocol == Some(FirewallProtocol::Udp);
            json!({
                "rule": rule.id,
                "answers": answers(&|port| Plan::port_matches(rule, port, false)).filter(|_| !udp_only),
            })
        })
        .collect();
    let passages: Vec<Value> = plan
        .passages
        .iter()
        .map(|p| {
            json!({
                "port": p.port, "udp": p.udp, "reason": p.reason,
                "sources": p.sources.as_ref().map(Vec::len),
                "answers": answers(&|port| port == p.port).filter(|_| !p.udp),
            })
        })
        .collect();
    let mut out = json!(host);
    out["doors"] = json!(doors);
    out["opened"] = json!(opened);
    out["passages"] = json!(passages);
    out["visitorCheck"] = json!(xpanel_os::profiles::checks_visitors(&state.os.version_id));
    out["countryDatabase"] = json!(Path::new(xpanel_os::geoip::GEOIP_DATABASE).exists());
    Ok(out)
}

/// What a new connection from an address meets, step by step, and the door it asked for.
pub(crate) async fn test(state: &AgentAppState, request: TestRequest) -> Result<Value> {
    let ip = parse_ip_str(request.address.trim())
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "an IP address is required"))?;
    let saved = Saved::read(state)?;
    let port = request
        .port
        .or_else(|| saved.panels.admin.first().copied())
        .unwrap_or(saved.settings.panel_port);
    // What the kernel holds now says nothing about rules that are not loaded.
    let now = if request.firewall.is_some() {
        LiveSets::default()
    } else {
        let known = crate::bad_addresses::refuses(state, request.address.trim()).await;
        LiveSets {
            known: known.is_some(),
            known_sign_in: known.is_some_and(|(_, sign_in)| sign_in),
            ..live_sets(state, &saved.settings, &saved.panels).await
        }
    };
    let root = state.store.root_dir().to_owned();
    tokio::task::spawn_blocking(move || {
        let plan = saved.plan(request.firewall.as_ref(), &root)?;
        let steps = plan.test(ip, port, request.udp, &now);
        let country = std::fs::read(xpanel_os::geoip::GEOIP_DATABASE)
            .ok()
            .and_then(|db| {
                let reader = xpanel_os::geoip::Reader::new(&db).ok()?;
                reader.country(request.address.trim().parse().ok()?)
            });
        Ok(json!({
            "port": port,
            "country": country,
            "door": plan.door_at(port).map(|d| d.id),
            "passed": steps.last().is_some_and(|s| s.passed),
            "steps": steps,
        }))
    })
    .await
    .map_err(|e| xpanel_err(ErrorCode::ServiceUnavailable, e.to_string()))?
}

async fn live_sets(
    state: &AgentAppState,
    settings: &ServerSettings,
    panels: &PanelPorts,
) -> LiveSets {
    let blocks = crate::firewall_services::read_blocks(&state.executor).await;
    let of = |reason: &str| -> Vec<ParsedCidr> {
        let why = blocks.bans.iter().filter(|b| b.reason == reason);
        why.filter_map(|b| parse_cidr_str(&b.address)).collect()
    };
    LiveSets {
        banned: of("sign_in"),
        banned_ports: banned_ports(settings, panels),
        held: of("flood"),
        by_hand: of("hand"),
        ..Default::default()
    }
}

/// What was stopped at each website in the `hours` before `now`.
pub(crate) async fn stopped(now: OffsetDateTime, hours: i64) -> BTreeMap<String, u64> {
    tokio::task::spawn_blocking(move || HISTORY.stopped(now, hours))
        .await
        .unwrap_or_default()
}

pub(crate) async fn history(query: Query) -> Result<Answer> {
    tokio::task::spawn_blocking(move || HISTORY.read(OffsetDateTime::now_utc(), &query))
        .await
        .map_err(|e| xpanel_err(ErrorCode::ServiceUnavailable, e.to_string()))?
}
