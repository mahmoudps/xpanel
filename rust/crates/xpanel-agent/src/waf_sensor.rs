//! The sensor of a site: it measures what is usual there, tells a rule that is wrong about the
//! site from an attack, and holds a visitor who attacks off that one site.
//!
//! It raises the protection by itself. Lowering it, an exception that stays, is the
//! administrator's: the sensor only shows what it saw. While a site is learned nothing is stopped
//! by the rules, so what was found harmless then stays open until somebody decides.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::Permissions;
use std::net::IpAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};
use xpanel_os::types::SiteRules;
use xpanel_os::web::{HELD_DIR, visitor_key};
use xpanel_state::paths::server_file;
use xpanel_state::types::{StoredFirewallState, WafException, WafLevel};
use xpanel_state::validate::{
    ParsedCidr, cidr_contains, parse_cidr_str, parse_ip_str, validate_waf_exception,
};

use crate::error::xpanel_err;
use crate::host_call::{self as call, HostCall, invalid, refused, save};
use crate::protection_history::HISTORY_DIR;
use crate::routes::AgentAppState;
use crate::state_store::{atomic_write_json, read_json_if_exists};
use crate::waf_events::Seen;

const FILE: &str = "security-tools/waf-sensor.json";
const MINUTE: i64 = 60_000;
const DAY: i64 = 24 * 60 * MINUTE;

/// Learning ends once both are reached, or after [`LEARN_DAYS_MAX`] on a quiet site.
const LEARN_REQUESTS: u64 = 1000;
const LEARN_DAYS: i64 = 3;
const LEARN_DAYS_MAX: i64 = 7;

/// Attacks are weighed over this many minutes.
const WINDOW: i64 = 10;
/// The points that hold a visitor off, in one window and on at least [`HOLD_PATHS`] paths: a
/// program that looks for a way in tries many, a person repeats one form.
const HOLD_POINTS: u32 = 12;
const HOLD_PATHS: usize = 3;
/// The first time, the second, and every one after it.
const HOLD_MINUTES: [i64; 3] = [10, 60, 24 * 60];
/// A visitor is new again after this long without an attack.
const FORGET: i64 = 7 * DAY;

/// The sensor raises itself at this many attacks in a window, from this many visitors.
const RAISE_ATTACKS: u32 = 50;
const RAISE_VISITORS: usize = 5;
const RAISE_TIMES_USUAL: f64 = 5.0;
const CALM_MINUTES: i64 = 30;

/// Answers a visitor got from the site before its word counts as an ordinary visitor's.
const FINE_ANSWERS: u32 = 5;
const ORDINARY_VISITORS: usize = 3;
/// One person alone, as the owner of a small site is.
const STEADY_ANSWERS: u32 = 30;
const STEADY_DAYS: u8 = 2;

const PAIRS: usize = 60;
const PAIR_PATHS: usize = 20;
const PAIR_VISITORS: usize = 50;
const VISITORS: usize = 400;
const VISITOR_PATHS: usize = 8;
const CROWD: usize = 4096;
const LOG: usize = 60;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    /// The rules write down and stop nothing.
    #[default]
    Learning,
    Guarding,
    /// More attacks than usual: visitors are held off sooner and longer.
    Raised,
}

/// What the sensor decided for one site.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Sensor {
    account_id: String,
    pub phase: Phase,
    /// Milliseconds since 1970, both: when the phase and when the learning began.
    since: i64,
    started: i64,
    /// Whether the learning was over before the site was raised.
    learned: bool,
    /// Found harmless while the site was learned; open until the administrator decides.
    pub open: BTreeSet<WafException>,
    /// The administrator called these attacks: rule and field.
    attacks: BTreeSet<String>,
    log: Vec<Entry>,
}

/// One thing the sensor did, newest last.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    at: i64,
    /// `learning`, `guarding`, `raised`, `calm`, `held` or `released`.
    what: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    minutes: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    count: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Sensors {
    sites: BTreeMap<String, Sensor>,
}

impl Sensors {
    pub fn of(&self, site: &str, account_id: &str) -> Option<&Sensor> {
        self.sites.get(site).filter(|s| s.account_id == account_id)
    }

    /// Forgets the sensors of other sites. While no rules run, `sites` is empty: what a sensor has
    /// learned waits for them, and one that still learns begins again, or its days would pass
    /// without a look at anybody.
    fn keep(&mut self, sites: &BTreeMap<String, String>, rules_run: bool) {
        self.sites.retain(|site, sensor| {
            if rules_run {
                sites.contains_key(site)
            } else {
                sensor.phase != Phase::Learning
            }
        });
    }
}

impl Sensor {
    pub fn rules(&self) -> SiteRules {
        match self.phase {
            Phase::Learning => SiteRules::Watch,
            Phase::Guarding | Phase::Raised => SiteRules::Stop,
        }
    }

    fn note(&mut self, now: i64, what: &str, count: Option<u64>) {
        self.log.push(Entry {
            at: now,
            what: what.to_owned(),
            address: None,
            minutes: None,
            count,
        });
        let over = self.log.len().saturating_sub(LOG);
        self.log.drain(..over);
    }

    fn enter(&mut self, phase: Phase, now: i64) {
        self.phase = phase;
        self.since = now;
    }
}

/// What a site met, written beside the history of the protection.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Evidence {
    /// Requests and attacks since the learning began.
    requests: u64,
    attacks: u64,
    /// By rule and field.
    pairs: BTreeMap<String, Pair>,
    /// By [`visitor_key`].
    visitors: BTreeMap<String, Visitor>,
    /// Attacks and visitors of each minute of the last window.
    minutes: Vec<(i64, u32, BTreeSet<String>)>,
    /// Attacks in a usual window.
    usual: f64,
    weighed: i64,
    /// The last minute of a raised site that was not calm.
    loud: i64,
}

/// One rule and the part of the request it matched.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Pair {
    rule: u32,
    field: Option<String>,
    message: String,
    kind: String,
    hits: u64,
    paths: BTreeMap<String, u64>,
    /// More paths than are kept.
    everywhere: bool,
    visitors: BTreeSet<String>,
    last: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Visitor {
    /// The last address seen of it, whole.
    address: String,
    /// Requests the site answered well, and on how many days.
    fine: u32,
    days: u8,
    day: i64,
    hits: u64,
    kinds: BTreeSet<String>,
    paths: BTreeSet<String>,
    points: Vec<(i64, u32)>,
    strikes: u8,
    held_until: i64,
    last: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Verdict {
    /// Ordinary visitors meet the rule: it is wrong about this site.
    Harmless,
    Attack,
    Unclear,
}

/// Attacks a person does not make by accident.
fn is_grave(kind: &str) -> bool {
    matches!(kind, "scanner" | "file" | "command" | "php" | "script")
}

impl Visitor {
    fn is_held(&self, now: i64) -> bool {
        self.held_until > now
    }

    fn is_ordinary(&self, now: i64) -> bool {
        self.fine >= FINE_ANSWERS
            && self.strikes == 0
            && !self.is_held(now)
            && self.kinds.len() <= 2
            && !self.kinds.iter().any(|k| is_grave(k))
    }

    /// Almost all it asks for is in order, as with a person who works in the site's own
    /// administration.
    fn is_mostly_fine(&self) -> bool {
        self.fine >= FINE_ANSWERS && u64::from(self.fine) >= self.hits * 5
    }

    fn is_steady(&self) -> bool {
        self.fine >= STEADY_ANSWERS && self.days >= STEADY_DAYS && self.kinds.len() == 1
    }

    fn answered(&mut self, count: u32, now: i64) {
        self.fine = self.fine.saturating_add(count);
        if self.day != now / DAY {
            self.day = now / DAY;
            self.days = self.days.saturating_add(1);
        }
    }
}

fn pair_key(rule: u32, field: Option<&str>) -> String {
    match field {
        Some(field) => format!("{rule} {field}"),
        None => rule.to_string(),
    }
}

impl Pair {
    /// The narrowest exceptions that let the harmless requests through.
    fn exceptions(&self) -> Vec<WafException> {
        let of = |path: Option<&String>| WafException {
            rule: self.rule,
            path: path.cloned(),
            field: self.field.clone(),
        };
        // One field of a form that stands on many pages; without a field the rule stays on the
        // rest of the site.
        if self.field.is_some() && (self.everywhere || self.paths.len() > 3) {
            return vec![of(None)];
        }
        self.paths
            .keys()
            .map(|path| of(Some(path)))
            .filter(|e| validate_waf_exception(e).is_ok())
            .collect()
    }

    fn is_covered(&self, own: &[WafException]) -> bool {
        let wanted = self.exceptions();
        !wanted.is_empty() && wanted.iter().all(|e| covers(own, e))
    }
}

impl Evidence {
    fn meet(&mut self, seen: &Seen, crowd: &Crowd, now: i64) {
        let hit = &seen.hit;
        let key = visitor_key(&hit.address).to_owned();
        self.attacks += 1;
        let visitor = self.visitors.entry(key.clone()).or_insert_with(|| {
            let mut new = Visitor::default();
            if let Some(fine) = crowd.get(&key) {
                new.answered(*fine, now);
            }
            new
        });
        visitor.address.clone_from(&hit.address);
        visitor.hits += 1;
        visitor.last = now;
        if visitor.paths.len() < VISITOR_PATHS {
            visitor.paths.insert(hit.path.clone());
        }
        // One request that several rules name is one attack of its gravest kind.
        let mut weight = 1;
        for one in &seen.matched {
            let kind = crate::waf_events::kind_of(one.rule);
            visitor.kinds.insert(kind.to_owned());
            weight = weight.max(if is_grave(kind) { 3 } else { 1 });
            let id = pair_key(one.rule, one.field.as_deref());
            if self.pairs.len() >= PAIRS && !self.pairs.contains_key(&id) {
                let oldest = self.pairs.iter().min_by_key(|(_, p)| p.last);
                if let Some(oldest) = oldest.map(|(id, _)| id.clone()) {
                    self.pairs.remove(&oldest);
                }
            }
            let pair = self.pairs.entry(id).or_insert_with(|| Pair {
                rule: one.rule,
                field: one.field.clone(),
                message: one.message.clone(),
                kind: kind.to_owned(),
                ..Default::default()
            });
            pair.hits += 1;
            pair.last = now;
            if pair.paths.len() < PAIR_PATHS || pair.paths.contains_key(&hit.path) {
                *pair.paths.entry(hit.path.clone()).or_default() += 1;
            } else {
                pair.everywhere = true;
            }
            if pair.visitors.len() < PAIR_VISITORS {
                pair.visitors.insert(key.clone());
            }
        }
        visitor.points.push((now, weight));
        let minute = now / MINUTE;
        if self.minutes.last().is_none_or(|(at, _, _)| *at != minute) {
            self.minutes.push((minute, 0, BTreeSet::new()));
        }
        if let Some((_, attacks, visitors)) = self.minutes.last_mut() {
            *attacks += 1;
            visitors.insert(key);
        }
    }

    /// Lets go of what no longer counts.
    fn age(&mut self, now: i64) {
        self.minutes
            .retain(|(at, _, _)| *at > now / MINUTE - WINDOW);
        for visitor in self.visitors.values_mut() {
            visitor.points.retain(|(at, _)| *at > now - WINDOW * MINUTE);
        }
        self.visitors
            .retain(|_, v| v.is_held(now) || v.last > now - FORGET);
        while self.visitors.len() > VISITORS {
            let oldest = self.visitors.iter().filter(|(_, v)| !v.is_held(now));
            let Some(key) = oldest.min_by_key(|(_, v)| v.last).map(|(k, _)| k.clone()) else {
                break;
            };
            self.visitors.remove(&key);
        }
    }

    /// Attacks in the last window, and from how many visitors.
    fn pressure(&self) -> (u32, usize) {
        let visitors: BTreeSet<&String> = self.minutes.iter().flat_map(|(_, _, v)| v).collect();
        (self.minutes.iter().map(|(_, n, _)| n).sum(), visitors.len())
    }

    fn verdict(&self, pair: &Pair, trusted: &Trusted, now: i64) -> Verdict {
        let met: Vec<&Visitor> = pair
            .visitors
            .iter()
            .filter_map(|key| self.visitors.get(key))
            .collect();
        if met.iter().any(|v| trusted.has(&v.address)) {
            return Verdict::Harmless;
        }
        if is_grave(&pair.kind) {
            return Verdict::Attack;
        }
        let ordinary = met.iter().filter(|v| v.is_ordinary(now)).count();
        if ordinary >= ORDINARY_VISITORS && ordinary * 5 >= met.len() * 4
            || ordinary == met.len() && met.iter().any(|v| v.is_steady())
        {
            Verdict::Harmless
        } else if ordinary * 2 < met.len() && met.iter().any(|v| v.strikes > 0) {
            Verdict::Attack
        } else {
            Verdict::Unclear
        }
    }

    /// Holds off who attacked enough in this window; answers their keys and for how long.
    fn hold(&mut self, phase: Phase, trusted: &Trusted, now: i64) -> Vec<(String, i64)> {
        let raised = phase == Phase::Raised;
        let mut held = Vec::new();
        for (key, visitor) in &mut self.visitors {
            let points: u32 = visitor.points.iter().map(|(_, points)| points).sum();
            let needed = match (raised, visitor.is_mostly_fine()) {
                (true, false) => HOLD_POINTS / 2,
                (false, true) => HOLD_POINTS * 2,
                _ => HOLD_POINTS,
            };
            let grave = visitor.kinds.iter().any(|k| is_grave(k));
            if visitor.is_held(now)
                || points < needed
                // What is usual on the site is not known yet.
                || phase == Phase::Learning && (!grave || visitor.is_mostly_fine())
                || visitor.paths.len() < HOLD_PATHS
                || trusted.has(&visitor.address)
            {
                continue;
            }
            let step = usize::from(visitor.strikes) + usize::from(raised);
            let minutes = HOLD_MINUTES[step.min(HOLD_MINUTES.len() - 1)];
            visitor.strikes = visitor.strikes.saturating_add(1);
            visitor.held_until = now + minutes * MINUTE;
            visitor.points.clear();
            visitor.paths.clear();
            held.push((key.clone(), minutes));
        }
        held
    }

    fn harmless(&self, sensor: &Sensor, trusted: &Trusted, now: i64) -> BTreeSet<WafException> {
        self.pairs
            .iter()
            .filter(|(key, _)| !sensor.attacks.contains(*key))
            .filter(|(_, pair)| self.verdict(pair, trusted, now) == Verdict::Harmless)
            .flat_map(|(_, pair)| pair.exceptions())
            .collect()
    }

    /// Moves the sensor on. True where the web server has to learn of it.
    fn step(&mut self, sensor: &mut Sensor, trusted: &Trusted, now: i64) -> bool {
        let (attacks, visitors) = self.pressure();
        if sensor.phase == Phase::Raised {
            if f64::from(attacks) >= (self.usual * 2.0).max(f64::from(RAISE_ATTACKS) / 5.0) {
                self.loud = now;
            }
            if now - self.loud < CALM_MINUTES * MINUTE {
                return false;
            }
            sensor.note(now, "calm", None);
            sensor.enter(
                if sensor.learned {
                    Phase::Guarding
                } else {
                    Phase::Learning
                },
                now,
            );
            return !sensor.learned;
        }
        if attacks >= RAISE_ATTACKS
            && visitors >= RAISE_VISITORS
            && f64::from(attacks) >= self.usual * RAISE_TIMES_USUAL
        {
            let learning = sensor.phase == Phase::Learning;
            if learning {
                sensor.open = self.harmless(sensor, trusted, now);
            }
            sensor.note(now, "raised", Some(u64::from(attacks)));
            sensor.enter(Phase::Raised, now);
            self.loud = now;
            return learning;
        }
        // What is usual follows slowly, one window at a time.
        if now - self.weighed >= WINDOW * MINUTE {
            let share = if self.weighed == 0 { 1.0 } else { 0.05 };
            self.usual += (f64::from(attacks) - self.usual) * share;
            self.weighed = now;
        }
        let days = (now - sensor.started) / DAY;
        let learned =
            days >= LEARN_DAYS_MAX || days >= LEARN_DAYS && self.requests >= LEARN_REQUESTS;
        if sensor.phase == Phase::Learning && learned {
            self.guard(sensor, trusted, now);
            return true;
        }
        false
    }

    fn guard(&self, sensor: &mut Sensor, trusted: &Trusted, now: i64) {
        sensor.open = self.harmless(sensor, trusted, now);
        sensor.learned = true;
        sensor.enter(Phase::Guarding, now);
        sensor.note(now, "guarding", Some(self.requests));
    }
}

/// Whom no sensor holds off: the addresses the firewall trusts.
struct Trusted(Vec<ParsedCidr>);

impl Trusted {
    fn read(root: &Path) -> Result<Self> {
        let saved = read_json_if_exists::<StoredFirewallState>(&root.join("server/firewall.json"))?;
        let list = saved.map(|f| f.trusted).unwrap_or_default();
        Ok(Self(
            list.iter().filter_map(|t| parse_cidr_str(t)).collect(),
        ))
    }

    fn has(&self, address: &str) -> bool {
        parse_ip_str(address).is_some_and(|ip| self.0.iter().any(|net| cidr_contains(*net, ip)))
    }
}

/// Visitors a site answered well today, before a rule names them.
type Crowd = HashMap<String, u32>;

#[derive(Default)]
struct Watched {
    evidence: Evidence,
    crowd: Crowd,
    crowd_day: i64,
    /// Not written down yet.
    changed: bool,
    /// Requests alone wait: losing the count of some costs nothing.
    counted: bool,
    written: i64,
}

/// The sites with a sensor, read from disk once.
static WATCHED: LazyLock<Mutex<BTreeMap<String, Watched>>> = LazyLock::new(Default::default);

fn watched() -> MutexGuard<'static, BTreeMap<String, Watched>> {
    WATCHED.lock().unwrap_or_else(|e| e.into_inner())
}

fn evidence_dir() -> PathBuf {
    Path::new(HISTORY_DIR).join("sites")
}

pub fn read(root: &Path) -> Result<Sensors> {
    Ok(read_json_if_exists(&root.join(server_file(FILE)))?.unwrap_or_default())
}

/// Whether `own`, the exceptions of a site, already let through what `wanted` would.
fn covers(own: &[WafException], wanted: &WafException) -> bool {
    own.iter().any(|e| {
        e.rule == wanted.rule
            && (e.path.is_none() || e.path == wanted.path)
            && (e.field.is_none() || e.field == wanted.field)
    })
}

/// Counts what `site` answered, from lines of its own log: how many requests came, and which
/// visitors it answered well.
pub fn read_requests(site: &str, lines: &[u8], now: i64) {
    #[derive(Deserialize)]
    struct Line {
        ip: String,
        status: u16,
    }
    let mut all = watched();
    let Some(one) = all.get_mut(site) else {
        return;
    };
    if one.crowd_day != now / DAY {
        one.crowd.clear();
        one.crowd_day = now / DAY;
    }
    let mut fine: HashMap<String, u32> = HashMap::new();
    for line in lines.split(|b| *b == b'\n') {
        let Ok(line) = serde_json::from_slice::<Line>(line) else {
            continue;
        };
        one.evidence.requests += 1;
        // A site whose visitors are not written down says nothing about them.
        if (200..400).contains(&line.status) && line.ip.parse::<IpAddr>().is_ok() {
            *fine.entry(visitor_key(&line.ip).to_owned()).or_default() += 1;
        }
    }
    for (key, count) in fine {
        if let Some(visitor) = one.evidence.visitors.get_mut(&key) {
            visitor.answered(count, now);
        }
        let room = one.crowd.len() < CROWD;
        match one.crowd.get_mut(&key) {
            Some(seen) => *seen = seen.saturating_add(count),
            None if room => {
                one.crowd.insert(key, count);
            }
            None => {}
        }
    }
    one.counted = true;
}

/// Makes the folder of a site hold one file for each visitor that is held off now.
fn write_holds(dir: &Path, held: &BTreeSet<&str>) -> std::io::Result<()> {
    if held.is_empty() && !dir.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(dir)?;
    // The web server looks for the files as its own user.
    for folder in [dir.parent(), Some(dir)].into_iter().flatten() {
        std::fs::set_permissions(folder, Permissions::from_mode(0o755))?;
    }
    for file in std::fs::read_dir(dir)? {
        let file = file?;
        if !file
            .file_name()
            .to_str()
            .is_some_and(|name| held.contains(name))
        {
            std::fs::remove_file(file.path())?;
        }
    }
    for key in held {
        let file = dir.join(key);
        if !file.exists() {
            std::fs::write(file, "")?;
        }
    }
    Ok(())
}

fn held_keys(evidence: &Evidence, now: i64) -> BTreeSet<&str> {
    let held = evidence.visitors.iter().filter(|(_, v)| v.is_held(now));
    held.map(|(key, _)| key.as_str()).collect()
}

/// Who is held off the sites that `is_wanted` names for an hour or longer, the worst first.
pub fn held_long(is_wanted: impl Fn(&str) -> bool) -> Vec<String> {
    let now = xpanel_os::time_util::now_epoch_millis();
    let all = watched();
    let mut held: Vec<(u8, String)> = all
        .iter()
        .filter(|(site, _)| is_wanted(site))
        .flat_map(|(_, one)| &one.evidence.visitors)
        .filter(|(_, v)| v.is_held(now) && v.strikes > 1)
        .map(|(key, v)| {
            let net = if key.ends_with(':') { "/64" } else { "" };
            (v.strikes, format!("{}{net}", v.address))
        })
        .collect();
    held.sort_by_key(|(strikes, _)| std::cmp::Reverse(*strikes));
    held.into_iter().map(|(_, address)| address).collect()
}

fn unwritten(e: std::io::Error) -> xpanel_core::XpanelError {
    xpanel_err(
        ErrorCode::ServiceUnavailable,
        format!("the list of visitors held off a site could not be written: {e}"),
    )
}

/// Whether the attack rules run here. Only they tell a sensor what a visitor sent.
fn rules_run(state: &AgentAppState) -> Result<bool> {
    Ok(crate::host_security_tools::modsecurity_state(state)?["state"] == "verified")
}

/// The sites that have a sensor now, with their accounts.
fn adaptive_sites(state: &AgentAppState) -> Result<BTreeMap<String, String>> {
    if !rules_run(state)? {
        return Ok(BTreeMap::new());
    }
    let chosen = crate::waf::site_choices(state.store.root_dir())?;
    let domains = state.store.read_snapshot()?.domains;
    Ok(domains
        .into_iter()
        .filter(|d| d.kind != xpanel_core::DomainKind::Alias)
        .filter(|d| chosen.level(&d.name, &d.account_id) == Some(WafLevel::Adaptive))
        .map(|d| (d.name, d.account_id))
        .collect())
}

/// One minute of every sensor. True where the web server has to learn of it.
fn minute(state: &AgentAppState, seen: &[Seen], now: i64) -> Result<bool> {
    let root = state.store.root_dir();
    let running = rules_run(state)?;
    let sites = adaptive_sites(state)?;
    let chosen = crate::waf::site_choices(root)?;
    let trusted = Trusted::read(root)?;
    let mut sensors = read(root)?;
    let before = sensors.clone();
    let mut reload = false;
    let mut all = watched();

    all.retain(|site, _| sites.contains_key(site));
    sensors.keep(&sites, running);
    if let Ok(folders) = std::fs::read_dir(HELD_DIR) {
        for folder in folders.flatten() {
            let name = folder.file_name();
            if !name.to_str().is_some_and(|site| sites.contains_key(site)) {
                std::fs::remove_dir_all(folder.path()).map_err(unwritten)?;
            }
        }
    }
    for (site, account_id) in &sites {
        let file = evidence_dir().join(format!("{site}.json"));
        let sensor = sensors.sites.entry(site.clone()).or_default();
        let new = &sensor.account_id != account_id;
        if new {
            *sensor = Sensor {
                account_id: account_id.clone(),
                started: now,
                since: now,
                ..Default::default()
            };
            sensor.note(now, "learning", None);
        }
        let one = all.entry(site.clone()).or_insert_with(|| Watched {
            evidence: if new {
                Evidence::default()
            } else {
                read_json_if_exists(&file)
                    .ok()
                    .flatten()
                    .unwrap_or_default()
            },
            changed: new,
            ..Default::default()
        });
        for seen in seen.iter().filter(|s| &s.hit.site == site) {
            one.evidence.meet(seen, &one.crowd, now);
            one.changed = true;
        }
        one.evidence.age(now);
        // What the administrator allowed needs no decision any more.
        let own = chosen
            .of(site, account_id)
            .map_or(&[][..], |s| &s.exceptions);
        if !own.is_empty() {
            sensor.open.retain(|e| !covers(own, e));
            let pairs = one.evidence.pairs.len();
            one.evidence.pairs.retain(|_, pair| !pair.is_covered(own));
            one.changed |= one.evidence.pairs.len() != pairs;
        }
        for (key, minutes) in one.evidence.hold(sensor.phase, &trusted, now) {
            let address = one.evidence.visitors[&key].address.clone();
            sensor.note(now, "held", None);
            if let Some(entry) = sensor.log.last_mut() {
                entry.address = Some(address);
                entry.minutes = Some(minutes);
            }
        }
        reload |= one.evidence.step(sensor, &trusted, now);
        write_holds(
            &Path::new(HELD_DIR).join(site),
            &held_keys(&one.evidence, now),
        )
        .map_err(unwritten)?;
        if one.changed || one.counted && now - one.written > 30 * MINUTE {
            std::fs::create_dir_all(evidence_dir()).map_err(unwritten)?;
            atomic_write_json(&file, &one.evidence, 0o600)?;
            (one.changed, one.counted, one.written) = (false, false, now);
        }
    }
    drop(all);
    if sensors != before {
        save(state, FILE, &sensors)?;
    }
    Ok(reload)
}

pub(crate) async fn tick(state: &Arc<AgentAppState>, seen: Vec<Seen>, now: i64) -> Result<bool> {
    let agent = state.clone();
    let reload = tokio::task::spawn_blocking(move || minute(&agent, &seen, now))
        .await
        .map_err(|e| xpanel_err(ErrorCode::ServiceUnavailable, e.to_string()))??;
    if reload {
        state
            .reconciler
            .reconcile_async(false, "system:waf-sensor", Default::default())
            .await?;
    }
    Ok(reload)
}

// What the administrator sees and decides

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    const BASE: &str = "/host/security-tools/waf-sensor";
    Router::new()
        .route(BASE, call::get(view))
        .route(&format!("{BASE}/decide"), call::post(decide))
        .route(&format!("{BASE}/release"), call::post(release))
        .route(&format!("{BASE}/phase"), call::post(set_phase))
}

fn summary(sensor: &Sensor, evidence: &Evidence, seen: &Look, now: i64) -> Value {
    let trusted = &seen.trusted;
    let (attacks, visitors) = evidence.pressure();
    json!({
        "phase": sensor.phase,
        "since": sensor.since,
        "started": sensor.started,
        "requests": evidence.requests,
        "attacks": evidence.attacks,
        "now": attacks,
        "nowVisitors": visitors,
        "usual": evidence.usual.round(),
        "held": held_keys(evidence, now).len(),
        "waiting": evidence
            .pairs
            .iter()
            .filter(|(key, pair)| {
                !sensor.attacks.contains(*key)
                    && !pair.is_covered(&seen.own)
                    && evidence.verdict(pair, trusted, now) == Verdict::Harmless
            })
            .count(),
    })
}

/// What a view is measured against: whom the firewall trusts, and what the site is allowed.
struct Look {
    trusted: Trusted,
    own: Vec<WafException>,
}

fn detail(sensor: &Sensor, evidence: &Evidence, seen: &Look, now: i64) -> Value {
    let trusted = &seen.trusted;
    let mut out = summary(sensor, evidence, seen, now);
    out["learning"] = json!({
        "requests": LEARN_REQUESTS, "days": LEARN_DAYS, "daysMax": LEARN_DAYS_MAX,
    });
    let mut held: Vec<(&String, &Visitor)> = evidence
        .visitors
        .iter()
        .filter(|(_, v)| v.is_held(now))
        .collect();
    held.sort_by_key(|(_, v)| std::cmp::Reverse(v.held_until));
    out["heldVisitors"] = json!(
        held.iter()
            .map(|(_, v)| json!({
                "address": v.address, "until": v.held_until, "times": v.strikes, "hits": v.hits,
                "kinds": v.kinds,
            }))
            .collect::<Vec<_>>()
    );
    let mut pairs: Vec<(&String, &Pair)> = evidence
        .pairs
        .iter()
        .filter(|(_, pair)| !pair.is_covered(&seen.own))
        .collect();
    pairs.sort_by_key(|(_, p)| std::cmp::Reverse(p.hits));
    out["found"] = json!(
        pairs
            .iter()
            .map(|(key, pair)| {
                let met = pair
                    .visitors
                    .iter()
                    .filter_map(|k| evidence.visitors.get(k));
                let exceptions = pair.exceptions();
                json!({
                    "id": key, "rule": pair.rule, "field": pair.field, "message": pair.message,
                    "kind": pair.kind, "hits": pair.hits, "last": pair.last,
                    "paths": pair.paths.keys().take(10).collect::<Vec<_>>(),
                    "pathCount": pair.paths.len(), "morePaths": pair.everywhere,
                    "visitors": pair.visitors.len(),
                    "ordinary": met.filter(|v| v.is_ordinary(now)).count(),
                    "trusted": pair
                        .visitors
                        .iter()
                        .filter_map(|k| evidence.visitors.get(k))
                        .any(|v| trusted.has(&v.address)),
                    "verdict": if sensor.attacks.contains(*key) {
                        Verdict::Attack
                    } else {
                        evidence.verdict(pair, trusted, now)
                    },
                    "decided": sensor.attacks.contains(*key),
                    "open": !exceptions.is_empty()
                        && exceptions.iter().all(|e| sensor.open.contains(e)),
                    "exceptions": exceptions,
                })
            })
            .collect::<Vec<_>>()
    );
    out["log"] = json!(sensor.log.iter().rev().collect::<Vec<_>>());
    out
}

async fn view(op: HostCall) -> Result<Value> {
    let now = xpanel_os::time_util::now_epoch_millis();
    let root = op.state.store.root_dir();
    let (sites, sensors) = (adaptive_sites(&op.state)?, read(root)?);
    let chosen = crate::waf::site_choices(root)?;
    let mut look = Look {
        trusted: Trusted::read(root)?,
        own: Vec::new(),
    };
    let all = watched();
    let nothing = Watched::default();
    let mut of = |site: &str, account: &str, show: fn(&Sensor, &Evidence, &Look, i64) -> Value| {
        let sensor = sensors.of(site, account).cloned().unwrap_or_default();
        let own = chosen.of(site, account).map(|s| s.exceptions.clone());
        look.own = own.unwrap_or_default();
        let evidence = &all.get(site).unwrap_or(&nothing).evidence;
        show(&sensor, evidence, &look, now)
    };
    let os = &op.state.os;
    let mut out = json!({
        "cookiesAvailable": xpanel_os::profiles::guards_cookies(&os.version_id),
        "observedAt": now,
        "rulesRun": rules_run(&op.state)?,
    });
    match op.query.get("site") {
        Some(site) => {
            out["site"] = json!(site);
            out["sensor"] = sites
                .get(site)
                .map_or(Value::Null, |account| of(site, account, detail));
        }
        None => {
            out["sites"] = sites
                .iter()
                .map(|(site, account)| (site.clone(), of(site, account, summary)))
                .collect::<serde_json::Map<_, _>>()
                .into();
        }
    }
    Ok(out)
}

/// Changes the sensor and the evidence of one site together, then answers its view.
async fn change(
    op: HostCall,
    edit: impl FnOnce(&HostCall, &mut Sensor, &mut Evidence, &Trusted, i64) -> Result<bool>,
) -> Result<Value> {
    let now = xpanel_os::time_util::now_epoch_millis();
    let site = op.body["site"].as_str().unwrap_or_default().to_owned();
    let root = op.state.store.root_dir().to_owned();
    if !rules_run(&op.state)? {
        return Err(refused(
            ErrorCode::PreconditionFailed,
            "rules_off",
            "the attack rules do not run on this server, so no website has a sensor",
        ));
    }
    let account = adaptive_sites(&op.state)?.remove(&site).ok_or_else(|| {
        refused(
            ErrorCode::NotFound,
            "no_sensor",
            "this site has no sensor; choose the adaptive protection for it first",
        )
    })?;
    let trusted = Trusted::read(&root)?;
    let reload = {
        let mut all = watched();
        let mut sensors = read(&root)?;
        let known = sensors.of(&site, &account).is_some();
        let (Some(sensor), Some(one), true) =
            (sensors.sites.get_mut(&site), all.get_mut(&site), known)
        else {
            return Err(refused(
                ErrorCode::PreconditionFailed,
                "sensor_starting",
                "the sensor of this site starts within a minute; try again then",
            ));
        };
        let reload = edit(&op, sensor, &mut one.evidence, &trusted, now)?;
        one.changed = true;
        write_holds(
            &Path::new(HELD_DIR).join(&site),
            &held_keys(&one.evidence, now),
        )
        .map_err(unwritten)?;
        save(&op.state, FILE, &sensors)?;
        reload
    };
    if reload {
        op.apply().await?;
    }
    let mut op = op;
    op.query = HashMap::from([("site".to_owned(), site)]);
    view(op).await
}

/// The administrator calls what a rule found an attack, or takes that back. Allowing it is an
/// exception of the site, saved with its other choices.
async fn decide(op: HostCall) -> Result<Value> {
    change(op, |op, sensor, evidence, _, _| {
        let id = op.body["id"].as_str().unwrap_or_default();
        let Some(pair) = evidence.pairs.get(id) else {
            return Err(refused(
                ErrorCode::NotFound,
                "entry_unknown",
                "the sensor no longer keeps this",
            ));
        };
        match op.body["attack"].as_bool() {
            Some(true) => {
                sensor.attacks.insert(id.to_owned());
                let open = sensor.open.len();
                for exception in pair.exceptions() {
                    sensor.open.remove(&exception);
                }
                Ok(sensor.open.len() != open)
            }
            Some(false) => {
                sensor.attacks.remove(id);
                Ok(false)
            }
            None => Err(invalid("attack_required", "attack must be true or false")),
        }
    })
    .await
}

async fn release(op: HostCall) -> Result<Value> {
    change(op, |op, sensor, evidence, _, now| {
        let address = op.body["address"].as_str().unwrap_or_default();
        let held = evidence.visitors.get_mut(visitor_key(address));
        let Some(visitor) = held.filter(|v| v.is_held(now)) else {
            return Err(refused(
                ErrorCode::NotFound,
                "not_held",
                "this visitor is not held off the site",
            ));
        };
        visitor.held_until = 0;
        visitor.strikes = 0;
        sensor.note(now, "released", None);
        if let Some(entry) = sensor.log.last_mut() {
            entry.address = Some(address.to_owned());
        }
        Ok(false)
    })
    .await
}

/// Ends the learning now, or starts it again from nothing.
async fn set_phase(op: HostCall) -> Result<Value> {
    change(op, |op, sensor, evidence, trusted, now| {
        match op.body["phase"].as_str() {
            Some("guarding") if sensor.phase == Phase::Learning => {
                evidence.guard(sensor, trusted, now);
            }
            Some("learning") => {
                let attacks = std::mem::take(&mut sensor.attacks);
                *sensor = Sensor {
                    account_id: std::mem::take(&mut sensor.account_id),
                    started: now,
                    since: now,
                    log: std::mem::take(&mut sensor.log),
                    attacks,
                    ..Default::default()
                };
                sensor.note(now, "learning", None);
                *evidence = Evidence::default();
            }
            Some("guarding") => return Ok(false),
            _ => {
                return Err(invalid(
                    "phase_invalid",
                    "phase must be learning or guarding",
                ));
            }
        }
        Ok(true)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protection_history::WafHit;
    use crate::waf_events::Matched;

    const NOW: i64 = 1_800_000_000_000;

    fn seen(address: &str, path: &str, rule: u32, field: Option<&str>) -> Seen {
        Seen {
            hit: WafHit {
                site: "shop.test".to_owned(),
                path: path.to_owned(),
                address: address.to_owned(),
                country: None,
                method: "POST".to_owned(),
                rule,
                field: None,
                message: String::new(),
                kind: crate::waf_events::kind_of(rule).to_owned(),
                stopped: false,
                hits: 1,
                last: String::new(),
            },
            matched: vec![Matched {
                rule,
                field: field.map(str::to_owned),
                message: "text".to_owned(),
            }],
        }
    }

    fn nobody() -> Trusted {
        Trusted(Vec::new())
    }

    fn learning() -> Sensor {
        Sensor {
            started: NOW,
            since: NOW,
            ..Default::default()
        }
    }

    const SQL: u32 = 942_100;
    const SCANNER: u32 = 913_100;

    #[test]
    fn a_rule_that_ordinary_visitors_meet_is_wrong_and_one_that_programs_meet_is_not() {
        let mut met = Evidence::default();
        let mut crowd = Crowd::new();
        for n in 1..=3 {
            let address = format!("192.0.2.{n}");
            crowd.insert(address.clone(), 9);
            met.meet(
                &seen(&address, "/post", SQL, Some("ARGS:text")),
                &crowd,
                NOW,
            );
        }
        met.meet(&seen("198.51.100.7", "/x", SCANNER, None), &crowd, NOW);
        let of = |met: &Evidence, key: &str, trusted: &Trusted| {
            met.verdict(&met.pairs[key], trusted, NOW)
        };
        assert_eq!(of(&met, "942100 ARGS:text", &nobody()), Verdict::Harmless);
        assert_eq!(of(&met, "913100", &nobody()), Verdict::Attack);
        // The administrator's own address says so for any rule.
        let own = Trusted(vec![parse_cidr_str("198.51.100.0/24").unwrap()]);
        assert_eq!(of(&met, "913100", &own), Verdict::Harmless);
        let sensor = learning();
        let open = met.harmless(&sensor, &nobody(), NOW);
        let wanted = WafException {
            rule: SQL,
            path: Some("/post".to_owned()),
            field: Some("ARGS:text".to_owned()),
        };
        assert_eq!(open, BTreeSet::from([wanted.clone()]));
        assert!(covers(std::slice::from_ref(&wanted), &wanted));
        // Visitors nobody has seen before decide nothing.
        let mut new = Evidence::default();
        for n in 1..=3 {
            let address = format!("192.0.2.{n}");
            new.meet(&seen(&address, "/post", SQL, None), &Crowd::new(), NOW);
        }
        assert_eq!(of(&new, "942100", &nobody()), Verdict::Unclear);
    }

    #[test]
    fn who_looks_for_a_way_in_is_held_longer_each_time_and_a_person_with_a_form_is_not() {
        let mut met = Evidence::default();
        let attack = |met: &mut Evidence, now: i64| {
            for path in ["/a", "/b", "/c", "/d"] {
                met.meet(&seen("192.0.2.9", path, SCANNER, None), &Crowd::new(), now);
            }
        };
        for _ in 0..40 {
            met.meet(&seen("192.0.2.1", "/form", SQL, None), &Crowd::new(), NOW);
        }
        let own = Trusted(vec![parse_cidr_str("192.0.2.9").unwrap()]);
        let mut now = NOW;
        for minutes in [10, 60, 1440, 1440] {
            attack(&mut met, now);
            assert!(met.hold(Phase::Guarding, &own, now).is_empty());
            let held = met.hold(Phase::Guarding, &nobody(), now);
            assert_eq!(held, [("192.0.2.9".to_owned(), minutes)]);
            assert_eq!(held_keys(&met, now), BTreeSet::from(["192.0.2.9"]));
            assert!(met.hold(Phase::Guarding, &nobody(), now).is_empty());
            now += (minutes + 1) * MINUTE;
            met.age(now);
            assert!(held_keys(&met, now).is_empty());
        }
    }

    #[test]
    fn without_rules_nothing_is_learned_and_nothing_learned_is_lost() {
        let mut sensors = Sensors::default();
        let mut known = learning();
        known.enter(Phase::Guarding, NOW);
        sensors.sites.insert("known.example".to_owned(), known);
        sensors.sites.insert("new.example".to_owned(), learning());
        sensors.keep(&BTreeMap::new(), false);
        assert_eq!(sensors.sites.keys().collect::<Vec<_>>(), ["known.example"]);
        sensors.keep(&BTreeMap::new(), true);
        assert!(sensors.sites.is_empty());
    }

    #[test]
    fn a_site_is_guarded_once_it_is_known_and_raised_while_it_is_attacked() {
        let mut met = Evidence {
            requests: LEARN_REQUESTS,
            ..Default::default()
        };
        let mut sensor = learning();
        assert!(!met.step(&mut sensor, &nobody(), NOW));
        assert_eq!(sensor.rules(), SiteRules::Watch);
        let mut now = NOW + LEARN_DAYS * DAY;
        assert!(met.step(&mut sensor, &nobody(), now));
        assert_eq!(
            (sensor.phase, sensor.rules()),
            (Phase::Guarding, SiteRules::Stop)
        );

        for n in 0..RAISE_ATTACKS {
            let address = format!("192.0.2.{}", n % 8);
            met.meet(&seen(&address, "/", SQL, None), &Crowd::new(), now);
        }
        // The rules stop already: only visitors are held off sooner.
        assert!(!met.step(&mut sensor, &nobody(), now));
        assert_eq!(sensor.phase, Phase::Raised);
        now += (WINDOW + CALM_MINUTES) * MINUTE;
        met.age(now);
        met.step(&mut sensor, &nobody(), now);
        assert_eq!(sensor.phase, Phase::Guarding);
        let did: Vec<&str> = sensor.log.iter().map(|e| e.what.as_str()).collect();
        assert_eq!(did, ["guarding", "raised", "calm"]);

        // A quiet site is not learned for ever, and one attacked meanwhile stops at once.
        let mut quiet = learning();
        assert!(Evidence::default().step(&mut quiet, &nobody(), NOW + LEARN_DAYS_MAX * DAY));
        let mut attacked = learning();
        for n in 0..RAISE_ATTACKS {
            let address = format!("192.0.2.{}", n % 8);
            met.meet(&seen(&address, "/", SQL, None), &Crowd::new(), now);
        }
        assert!(met.step(&mut attacked, &nobody(), now));
        assert_eq!(attacked.rules(), SiteRules::Stop);
    }

    #[test]
    fn a_folder_holds_one_file_for_each_visitor_held_off() {
        let root = std::env::temp_dir().join(format!("xpanel-held-{}", uuid::Uuid::new_v4()));
        let dir = root.join("held/shop.test");
        write_holds(&dir, &BTreeSet::new()).unwrap();
        assert!(!dir.exists());
        write_holds(&dir, &BTreeSet::from(["192.0.2.9", "2001:db8:1:2:"])).unwrap();
        write_holds(&dir, &BTreeSet::from(["192.0.2.7"])).unwrap();
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|f| f.unwrap().file_name())
            .collect();
        assert_eq!(names, ["192.0.2.7"]);
        assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o755);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_log_of_a_site_tells_whom_it_answered_well() {
        let name = "log.shop.test";
        watched().insert(name.to_owned(), Watched::default());
        let line = |ip: &str, status: u16| format!("{{\"ip\":\"{ip}\",\"status\":{status}}}\n");
        let log = [
            line("192.0.2.1", 200),
            line("192.0.2.1", 304),
            line("192.0.2.1", 404),
            line("-", 200),
            "broken\n".to_owned(),
        ];
        read_requests(name, log.concat().as_bytes(), NOW);
        read_requests("other.test", log.concat().as_bytes(), NOW);
        let all = watched();
        assert!(!all.contains_key("other.test"));
        assert_eq!(all[name].evidence.requests, 4);
        assert_eq!(all[name].crowd, Crowd::from([("192.0.2.1".to_owned(), 2)]));
    }
}
