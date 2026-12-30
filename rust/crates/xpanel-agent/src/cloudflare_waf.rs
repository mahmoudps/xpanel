//! The sites whose zone is at Cloudflare, protected on both sides together: whom this server
//! blocks is refused at Cloudflare already, the attack mode raises Cloudflare too, and the server
//! learns the visitor's own address from Cloudflare's networks.
//!
//! Everything it changes at Cloudflare it can put back: one rule of its own, known by
//! [`RULE_REF`], and settings whose former values are kept.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;

use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_state::paths::server_file;
use xpanel_state::types::{
    CountryMode, CountryScope, FirewallAction, FirewallRuleKind, SecRecord, SecWafPolicy,
    StoredFirewallState,
};
use xpanel_state::validate::{format_cidr, parse_cidr_str};

use crate::cloudflare::{self, PROVIDERS_FILE, is_token, zone_ids_named};
use crate::crypto_util::sha256_hex;
use crate::host_call::{self as call, HostCall, invalid, refused, save};
use crate::ports::StateSnapshot;
use crate::routes::AgentAppState;
use crate::state_store::read_json_if_exists;

const FILE: &str = "security-tools/cloudflare-waf.json";
const RULE_REF: &str = "xpanel_blocked";
const RULE_NAME: &str = "Visitors the hosting server blocks (kept by xPanel)";
/// Cloudflare takes 4096 characters in one rule.
const EXPRESSION_MAX: usize = 4000;
/// More names than this and the rule covers the zone.
const NAMES_MAX: usize = 1200;
const MINUTE: i64 = 60_000;
const NETWORKS_AGE: i64 = 24 * 60 * MINUTE;
/// After Cloudflare refused, the next try waits.
const RETRY: i64 = 10 * MINUTE;
const RECORD_PAGES: u32 = 5;
const EVENTS: usize = 200;

/// The settings of a zone the protection stands on, and what this server sets where they are weak.
/// `full` asks HTTPS of this server and accepts any certificate of it, so no name of the zone
/// that is hosted here stops working.
const SETTINGS: [(&str, &str, &[&str]); 5] = [
    ("ssl", "full", &["full", "strict"]),
    ("always_use_https", "on", &["on"]),
    ("min_tls_version", "1.2", &["1.2", "1.3"]),
    ("browser_check", "on", &["on"]),
    (
        "security_level",
        "medium",
        &["low", "medium", "high", "under_attack"],
    ),
];

/// One change of the file and of Cloudflare at a time.
static CHANGING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Fronts {
    /// By the id of the zone.
    zones: BTreeMap<String, Zone>,
    /// Cloudflare's own addresses, asked for once a day.
    networks: Vec<String>,
    networks_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Zone {
    name: String,
    /// The saved account at Cloudflare whose token reaches the zone.
    account_id: String,
    connected_at: i64,
    /// What a setting was before it was changed here, and what it was changed to.
    former: BTreeMap<String, (String, String)>,
    /// The security level before the attack mode raised it.
    calm_level: Option<String>,
    /// What the rule holds now: a digest, its counts, and whether everything found room.
    sent: String,
    sent_at: i64,
    addresses: usize,
    left_out: usize,
    countries: usize,
    error: Option<String>,
    error_at: i64,
    /// Sites that answer only what comes through Cloudflare.
    only: BTreeSet<String>,
}

impl Fronts {
    pub fn only_through(&self, site: &str) -> bool {
        self.zones.values().any(|z| z.only.contains(site))
    }

    /// The networks whose word for a visitor's address counts; none while nothing is connected.
    pub fn networks(&self) -> Vec<String> {
        if self.zones.is_empty() {
            Vec::new()
        } else {
            self.networks.clone()
        }
    }

    fn zone_of(&self, site: &str) -> Option<(&String, &Zone)> {
        self.zones
            .iter()
            .filter(|(_, zone)| is_inside(site, &zone.name))
            .max_by_key(|(_, zone)| zone.name.len())
    }
}

pub fn read(root: &Path) -> Result<Fronts> {
    Ok(read_json_if_exists(&root.join(server_file(FILE)))?.unwrap_or_default())
}

fn is_inside(name: &str, zone: &str) -> bool {
    name == zone
        || name
            .strip_suffix(zone)
            .is_some_and(|rest| rest.ends_with('.'))
}

/// One saved account at Cloudflare.
struct Api<'a> {
    state: &'a AgentAppState,
    address: IpAddr,
    token: String,
}

impl<'a> Api<'a> {
    async fn new(state: &'a AgentAppState, account_id: &str) -> Result<Self> {
        let token = tokens(state.store.root_dir())?
            .remove(account_id)
            .ok_or_else(no_account)?;
        Ok(Self {
            state,
            address: cloudflare::address().await?,
            token,
        })
    }

    async fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        let body = body.map(Value::to_string);
        let run = &self.state.executor;
        cloudflare::api_call(
            run,
            self.address,
            &self.token,
            method,
            path,
            body.as_deref(),
        )
        .await
    }

    async fn set(&self, zone: &str, setting: &str, value: &str) -> Result<()> {
        let path = format!("/zones/{zone}/settings/{setting}");
        let answer = self
            .call("PATCH", &path, Some(&json!({ "value": value })))
            .await?;
        if answer["value"] == value {
            Ok(())
        } else {
            Err(cloudflare::unrecognized())
        }
    }

    async fn setting(&self, zone: &str, setting: &str) -> Result<String> {
        let path = format!("/zones/{zone}/settings/{setting}");
        let answer = self.call("GET", &path, None).await?;
        let value = answer["value"].as_str().filter(|v| v.len() <= 32);
        Ok(value.ok_or_else(cloudflare::unrecognized)?.to_owned())
    }

    async fn records(&self, zone: &str) -> Result<Vec<Record>> {
        let mut out = Vec::new();
        for page in 1..=RECORD_PAGES {
            let path = format!("/zones/{zone}/dns_records?per_page=100&page={page}");
            let answer = self.call("GET", &path, None).await?;
            let rows = answer.as_array().ok_or_else(cloudflare::unrecognized)?;
            out.extend(rows.iter().filter_map(Record::read));
            if rows.len() < 100 {
                break;
            }
        }
        Ok(out)
    }

    /// The rule set for the administrator's own rules, and our rule in it. `None` where the zone
    /// has none yet.
    async fn own_rule(&self, zone: &str) -> Result<Option<(String, Option<String>)>> {
        let path = format!("/zones/{zone}/rulesets/phases/http_request_firewall_custom/entrypoint");
        let set = match self.call("GET", &path, None).await {
            Ok(set) => set,
            Err(e) if e.detail.get("providerStatus") == Some(&json!(404)) => return Ok(None),
            Err(e) => return Err(e),
        };
        let id = set["id"].as_str().ok_or_else(cloudflare::unrecognized)?;
        let rules = set["rules"].as_array().into_iter().flatten();
        let ours = rules
            .filter(|r| r["ref"] == RULE_REF)
            .find_map(|r| r["id"].as_str());
        Ok(Some((id.to_owned(), ours.map(str::to_owned))))
    }

    /// Puts the rule in place, or takes it away where there is nobody to refuse.
    async fn write_rule(&self, zone: &str, expression: Option<&str>) -> Result<()> {
        let rule = expression.map(|expression| {
            json!({
                "ref": RULE_REF, "description": RULE_NAME, "action": "block", "enabled": true,
                "expression": expression,
            })
        });
        let sets = format!("/zones/{zone}/rulesets");
        match (self.own_rule(zone).await?, rule) {
            (None | Some((_, None)), None) => {}
            (None, Some(rule)) => {
                let set = json!({
                    "name": "Custom rules", "kind": "zone",
                    "phase": "http_request_firewall_custom", "rules": [rule],
                });
                self.call("POST", &sets, Some(&set)).await?;
            }
            (Some((set, None)), Some(rule)) => {
                let path = format!("{sets}/{set}/rules");
                self.call("POST", &path, Some(&rule)).await?;
            }
            (Some((set, Some(id))), Some(rule)) => {
                let path = format!("{sets}/{set}/rules/{id}");
                self.call("PATCH", &path, Some(&rule)).await?;
            }
            (Some((set, Some(id))), None) => {
                let path = format!("{sets}/{set}/rules/{id}");
                self.call("DELETE", &path, None).await?;
            }
        }
        Ok(())
    }
}

/// An address or name record of a zone.
struct Record {
    id: String,
    name: String,
    kind: String,
    content: String,
    proxied: bool,
}

impl Record {
    fn read(row: &Value) -> Option<Self> {
        let text = |field: &str| row[field].as_str().map(str::to_owned);
        let kind = text("type").filter(|t| ["A", "AAAA", "CNAME"].contains(&t.as_str()))?;
        Some(Self {
            id: text("id")?,
            name: text("name")?.to_ascii_lowercase(),
            content: text("content")?.to_ascii_lowercase(),
            proxied: row["proxied"] == true,
            kind,
        })
    }

    /// Whether it leads to this server, itself or through a name of the zone.
    fn is_here(&self, all: &[Record], own: &BTreeSet<IpAddr>, depth: u8) -> bool {
        match self.content.parse::<IpAddr>() {
            Ok(ip) => own.contains(&ip),
            Err(_) => {
                depth < 4
                    && all
                        .iter()
                        .any(|r| r.name == self.content && r.is_here(all, own, depth + 1))
            }
        }
    }
}

fn no_account() -> XpanelError {
    refused(
        ErrorCode::PreconditionFailed,
        "no_account",
        "no Cloudflare account with a usable API token is saved for this; connect one under DNS providers",
    )
}

/// The tokens of the saved accounts, by the id of the account.
fn tokens(root: &Path) -> Result<BTreeMap<String, String>> {
    let file: Value = read_json_if_exists(&root.join(PROVIDERS_FILE))?.unwrap_or_default();
    let accounts = file["accounts"].as_array().into_iter().flatten();
    Ok(accounts
        .filter_map(|a| Some((a["id"].as_str()?, a["token"].as_str()?)))
        .filter(|(_, token)| is_token(token))
        .map(|(id, token)| (id.to_owned(), token.to_owned()))
        .collect())
}

/// The public addresses the world reaches this server at.
fn own_addresses(snapshot: &StateSnapshot) -> BTreeSet<IpAddr> {
    let pool = snapshot.ip_pool.iter();
    pool.filter_map(|ip| {
        let address = ip.public_address.as_ref().unwrap_or(&ip.address);
        address.parse().ok()
    })
    .collect()
}

/// The names of this server inside `zone`, each with its `www.`.
fn names_in(snapshot: &StateSnapshot, zone: &str) -> BTreeSet<String> {
    let inside = snapshot
        .domains
        .iter()
        .filter(|d| is_inside(&d.name, zone))
        .flat_map(|d| {
            let www = (!d.name.starts_with("www.")).then(|| format!("www.{}", d.name));
            let any = d.wildcard.then(|| format!("*.{}", d.name));
            [Some(d.name.clone()), www, any]
        });
    inside.flatten().collect()
}

/// Whom the rule at Cloudflare refuses.
#[derive(Default)]
struct Refused {
    /// The most important first: what does not fit is left out from the end.
    addresses: Vec<String>,
    countries: Option<(CountryMode, Vec<String>)>,
    trusted: Vec<String>,
}

struct Expression {
    text: String,
    addresses: usize,
    countries: usize,
}

/// `None` where nobody is refused.
fn expression(names: &BTreeSet<String>, zone: &str, whom: &Refused) -> Option<Expression> {
    let quoted: Vec<String> = names.iter().map(|n| format!("\"{n}\"")).collect();
    let quoted = quoted.join(" ");
    let hosts = if quoted.len() <= NAMES_MAX && !quoted.contains('*') {
        format!("http.host in {{{quoted}}}")
    } else {
        format!("(http.host eq \"{zone}\" or ends_with(http.host, \".{zone}\"))")
    };
    let mut parts = Vec::new();
    let mut countries = 0;
    if let Some((mode, codes)) = whom.countries.as_ref().filter(|(_, c)| !c.is_empty()) {
        let list: Vec<String> = codes.iter().map(|c| format!("\"{c}\"")).collect();
        let list = format!("ip.src.country in {{{}}}", list.join(" "));
        let refuses = match mode {
            CountryMode::Block => list,
            CountryMode::Allow => format!("not {list}"),
        };
        countries = codes.len();
        parts.push(if whom.trusted.is_empty() {
            format!("({refuses})")
        } else {
            let trusted = whom.trusted.join(" ");
            format!("({refuses} and not ip.src in {{{trusted}}})")
        });
    }
    let mut room = EXPRESSION_MAX
        .saturating_sub(hosts.len() + parts.iter().map(String::len).sum::<usize>() + 40);
    let mut fits = Vec::new();
    for address in &whom.addresses {
        if address.len() + 1 > room {
            break;
        }
        room -= address.len() + 1;
        fits.push(address.as_str());
    }
    if !fits.is_empty() {
        parts.push(format!("ip.src in {{{}}}", fits.join(" ")));
    }
    (!parts.is_empty()).then(|| Expression {
        text: format!("{hosts} and ({})", parts.join(" or ")),
        addresses: fits.len(),
        countries,
    })
}

/// Everybody this server refuses on its websites, whom a person blocked first.
async fn whom_refused(state: &AgentAppState, zone: &str) -> Result<Refused> {
    let root = state.store.root_dir();
    let mut firewall: StoredFirewallState =
        read_json_if_exists(&root.join("server/firewall.json"))?.unwrap_or_default();
    let enabled = firewall.enabled != Some(false);
    let by_hand = crate::firewall_services::read_blocks(&state.executor).await;
    let waf: Option<SecRecord<SecWafPolicy>> =
        read_json_if_exists(&root.join("server/sec-waf.json"))?;
    let on_websites = |ports: Option<&String>| {
        ports.is_none_or(|p| p.split(',').any(|p| ["80", "443"].contains(&p.trim())))
    };
    let mut addresses: Vec<String> = Vec::new();
    addresses.extend(
        by_hand
            .bans
            .into_iter()
            .filter(|b| b.reason == "hand")
            .map(|b| b.address),
    );
    if enabled {
        addresses.extend(
            firewall
                .rules
                .iter()
                .filter(|r| r.enabled && r.kind == FirewallRuleKind::Ip)
                .filter(|r| r.action != FirewallAction::Accept && on_websites(r.port.as_ref()))
                .filter_map(|r| r.source.clone()),
        );
    }
    addresses.extend(waf.into_iter().flat_map(|w| w.policy.deny_ips));
    addresses.extend(crate::waf_sensor::held_long(|site| is_inside(site, zone)));
    let plain = |list: Vec<String>| {
        let mut seen = BTreeSet::new();
        list.into_iter()
            .filter_map(|a| parse_cidr_str(&a))
            .filter(|c| xpanel_os::validate::is_public_address(&c.first_ip()))
            .map(format_cidr)
            .filter(|a| seen.insert(a.clone()))
            .collect::<Vec<_>>()
    };
    Ok(Refused {
        addresses: plain(addresses),
        countries: firewall
            .countries
            .take()
            .filter(|c| enabled && c.scope == CountryScope::Sites)
            .map(|c| (c.mode, c.codes)),
        trusted: plain(firewall.trusted),
    })
}

/// The reason of a refusal in one word, as the page names it.
fn reason_of(e: &XpanelError) -> String {
    match (
        e.detail.get("reason").and_then(Value::as_str),
        e.detail.get("providerStatus").and_then(Value::as_u64),
    ) {
        (_, Some(401 | 403)) => "token_rights".to_owned(),
        (Some(reason), _) => reason.to_owned(),
        _ => "provider_response_invalid".to_owned(),
    }
}

/// Sends whom this server refuses to one zone, where that changed.
async fn push(state: &AgentAppState, id: &str, zone: &mut Zone, now: i64) -> Result<bool> {
    let whom = whom_refused(state, &zone.name).await?;
    let names = names_in(&state.store.read_snapshot()?, &zone.name);
    let made = expression(&names, &zone.name, &whom);
    let text = made.as_ref().map(|e| e.text.as_str());
    let digest = sha256_hex(text.unwrap_or_default().as_bytes());
    if digest == zone.sent {
        return Ok(false);
    }
    let api = Api::new(state, &zone.account_id).await?;
    api.write_rule(id, text).await?;
    zone.sent = digest;
    zone.sent_at = now;
    zone.addresses = made.as_ref().map_or(0, |e| e.addresses);
    zone.countries = made.as_ref().map_or(0, |e| e.countries);
    zone.left_out = whom.addresses.len() - zone.addresses;
    Ok(true)
}

/// Raises the zone with the server and puts it back after.
async fn follow_attack(state: &AgentAppState, id: &str, zone: &mut Zone, on: bool) -> Result<()> {
    if on == zone.calm_level.is_some() {
        return Ok(());
    }
    let api = Api::new(state, &zone.account_id).await?;
    if on {
        let level = api.setting(id, "security_level").await?;
        api.set(id, "security_level", "under_attack").await?;
        zone.calm_level = Some(level);
    } else if let Some(level) = zone.calm_level.clone() {
        // Somebody who changed it at Cloudflare meanwhile keeps the choice.
        if api.setting(id, "security_level").await? == "under_attack" {
            api.set(id, "security_level", &level).await?;
        }
        zone.calm_level = None;
    }
    Ok(())
}

/// Cloudflare's networks from its own list; anything else in the answer is refused.
fn networks_in(answer: &Value) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for field in ["ipv4_cidrs", "ipv6_cidrs"] {
        for net in answer[field].as_array().into_iter().flatten() {
            let net = net.as_str().and_then(parse_cidr_str);
            let net = net.filter(|n| {
                n.prefix >= if n.version == 6 { 24 } else { 10 }
                    && xpanel_os::validate::is_public_address(&n.first_ip())
            });
            out.push(format_cidr(net.ok_or_else(cloudflare::unrecognized)?));
        }
    }
    if !(5..=200).contains(&out.len()) {
        return Err(cloudflare::unrecognized());
    }
    out.sort();
    Ok(out)
}

/// True where the web server has to learn of other networks.
async fn refresh_networks(state: &AgentAppState, all: &mut Fronts, now: i64) -> Result<bool> {
    let Some(zone) = all.zones.values().next() else {
        return Ok(false);
    };
    if now - all.networks_at < NETWORKS_AGE {
        return Ok(false);
    }
    let api = Api::new(state, &zone.account_id).await?;
    let networks = networks_in(&api.call("GET", "/ips", None).await?)?;
    all.networks_at = now;
    let changed = networks != all.networks;
    all.networks = networks;
    Ok(changed)
}

pub(crate) async fn tick(state: &Arc<AgentAppState>, now: i64) -> Result<String> {
    let root = state.store.root_dir();
    if read(root)?.zones.is_empty() {
        return Ok(String::new());
    }
    // A change by hand is under way; the next minute sees its result.
    let Ok(_changing) = CHANGING.try_lock() else {
        return Ok(String::new());
    };
    let mut all = read(root)?;
    let before = all.clone();
    let attack = crate::waf::active_attack(root)?;
    let mut sent = 0;
    for (id, zone) in &mut all.zones {
        if zone.error.is_some() && now - zone.error_at < RETRY {
            continue;
        }
        let raised = attack.as_ref().is_some_and(|a| {
            // The check would also stop the programs that read an open site.
            a.check_visitors && !a.open_sites.iter().any(|site| is_inside(site, &zone.name))
        });
        let done = match follow_attack(state, id, zone, raised).await {
            Ok(()) => push(state, id, zone, now).await,
            Err(e) => Err(e),
        };
        match done {
            Ok(pushed) => {
                sent += usize::from(pushed);
                zone.error = None;
            }
            Err(e) => {
                tracing::warn!(zone = zone.name, error = %e, "Cloudflare did not take the blocked visitors");
                zone.error = Some(reason_of(&e));
                zone.error_at = now;
            }
        }
    }
    let learned = refresh_networks(state, &mut all, now).await;
    if all != before {
        save(state, FILE, &all)?;
    }
    if learned? {
        state
            .reconciler
            .reconcile_async(false, "system:cloudflare-networks", Default::default())
            .await?;
    }
    Ok(match sent {
        0 => String::new(),
        n => format!("; {n} Cloudflare zones updated"),
    })
}

// What the administrator sees and does

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    const BASE: &str = "/host/security-tools/cloudflare-waf";
    Router::new()
        .route(BASE, call::get(view))
        .route(&format!("{BASE}/connect"), call::post(connect))
        .route(&format!("{BASE}/disconnect"), call::post(disconnect))
        .route(&format!("{BASE}/fix"), call::post(fix))
        .route(&format!("{BASE}/only"), call::post(set_only))
}

fn hosted_site(state: &AgentAppState, asked: Option<&str>) -> Result<String> {
    let site = asked.unwrap_or_default();
    let domains = state.store.list_domains(None)?;
    if domains.iter().any(|d| d.name == site) {
        return Ok(site.to_owned());
    }
    Err(refused(
        ErrorCode::NotFound,
        "domain_unknown",
        "this domain is not hosted on this server",
    ))
}

/// A zone found at Cloudflare: its id, name and account.
type Found = (String, String, String);

/// The zone of `site`: a connected one, one linked under DNS providers, or one that a saved
/// token reaches by its name, the closest first.
async fn find_zone(state: &AgentAppState, all: &Fronts, site: &str) -> Result<Option<Found>> {
    if let Some((id, zone)) = all.zone_of(site) {
        return Ok(Some((
            id.clone(),
            zone.name.clone(),
            zone.account_id.clone(),
        )));
    }
    let root = state.store.root_dir();
    let file: Value = read_json_if_exists(&root.join(PROVIDERS_FILE))?.unwrap_or_default();
    let links = file["links"].as_array().into_iter().flatten();
    let linked = links
        .filter_map(|l| {
            let name = l["zoneName"].as_str().filter(|n| is_inside(site, n))?;
            Some((l["zoneId"].as_str()?, name, l["accountId"].as_str()?))
        })
        .max_by_key(|(_, name, _)| name.len());
    if let Some((id, name, account)) = linked {
        return Ok(Some((id.to_owned(), name.to_owned(), account.to_owned())));
    }
    let labels: Vec<&str> = site.split('.').collect();
    let names: Vec<String> = (0..labels.len().saturating_sub(1))
        .map(|from| labels[from..].join("."))
        .collect();
    for account in tokens(root)?.into_keys() {
        let api = Api::new(state, &account).await?;
        for name in &names {
            let path = format!("/zones?name={name}&per_page=5");
            // A token without the right to this account's zones finds nothing.
            let Ok(zones) = api.call("GET", &path, None).await else {
                break;
            };
            if let [id] = zone_ids_named(&zones, name).as_slice() {
                return Ok(Some((id.clone(), name.clone(), account)));
            }
        }
    }
    Ok(None)
}

/// The zone as Cloudflare has it now, beside what the protection stands on.
struct Live {
    status: String,
    /// Each setting, or why it could not be read.
    settings: Vec<(&'static str, std::result::Result<String, String>)>,
    records: Vec<Record>,
    /// Names of the zone that Cloudflare sends to another server.
    elsewhere: Vec<String>,
}

impl Live {
    async fn read(api: &Api<'_>, id: &str, own: &BTreeSet<IpAddr>) -> Result<Self> {
        let path = format!("/zones/{id}");
        let (zone, records, settings) = tokio::join!(
            api.call("GET", &path, None),
            api.records(id),
            futures::future::join_all(SETTINGS.map(|(setting, _, _)| async move {
                let value = api.setting(id, setting).await;
                (setting, value.map_err(|e| reason_of(&e)))
            })),
        );
        let (zone, records) = (zone?, records?);
        let elsewhere: BTreeSet<&String> = records
            .iter()
            .filter(|r| r.proxied && !r.is_here(&records, own, 0))
            .map(|r| &r.name)
            .collect();
        Ok(Self {
            status: zone["status"].as_str().unwrap_or("unknown").to_owned(),
            elsewhere: elsewhere.into_iter().cloned().collect(),
            settings,
            records,
        })
    }

    /// The records visitors of `site` come by.
    fn of_site(&self, site: &str) -> Vec<&Record> {
        let www = format!("www.{site}");
        let of = |r: &&Record| r.name == site || r.name == www;
        self.records.iter().filter(of).collect()
    }

    fn is_proxied(&self, site: &str) -> bool {
        let records = self.of_site(site);
        !records.is_empty() && records.iter().all(|r| r.proxied)
    }

    fn checks(&self, site: &str) -> Vec<Value> {
        let records = self.of_site(site);
        let mut out = vec![json!({
            "id": "proxied",
            "state": if self.is_proxied(site) { "good" } else if records.is_empty() { "missing" } else { "weak" },
            "names": records.iter().filter(|r| !r.proxied).map(|r| &r.name).collect::<BTreeSet<_>>(),
        })];
        for ((id, wanted, good), (_, now)) in SETTINGS.iter().zip(&self.settings) {
            out.push(match now {
                Ok(now) => json!({
                    "id": id, "now": now, "wanted": wanted,
                    "state": if good.contains(&now.as_str()) { "good" } else { "weak" },
                }),
                Err(reason) => json!({ "id": id, "state": "unknown", "reason": reason }),
            });
        }
        out
    }
}

/// What Cloudflare stopped for `site` in the last day, newest first.
async fn events(api: &Api<'_>, id: &str, site: &str) -> Value {
    let now = time::OffsetDateTime::now_utc();
    let day = now - time::Duration::hours(23);
    let query = "query($zone:String!,$from:Time!,$to:Time!,$hosts:[String!],$n:Int!){viewer{zones(filter:{zoneTag:$zone}){firewallEventsAdaptive(filter:{datetime_geq:$from,datetime_leq:$to,clientRequestHTTPHost_in:$hosts},limit:$n,orderBy:[datetime_DESC]){action clientIP clientCountryName clientRequestPath datetime source}}}}";
    let body = json!({ "query": query, "variables": {
        "zone": id, "from": crate::schedulers::iso(day), "to": crate::schedulers::iso(now),
        "hosts": [site, format!("www.{site}")], "n": EVENTS,
    }});
    let sent = cloudflare::api_text(
        &api.state.executor,
        api.address,
        &api.token,
        "POST",
        "/graphql",
        Some(&body.to_string()),
    )
    .await;
    let answer = sent
        .ok()
        .and_then(|(_, text)| serde_json::from_str::<Value>(&text).ok())
        .unwrap_or_default();
    let rows = answer["data"]["viewer"]["zones"][0]["firewallEventsAdaptive"].as_array();
    let Some(rows) = rows else {
        return json!({ "state": "unavailable" });
    };
    let short = |row: &Value, field: &str| -> String {
        let text = row[field].as_str().unwrap_or_default();
        text.chars().filter(|c| !c.is_control()).take(200).collect()
    };
    json!({
        "state": "read", "count": rows.len(), "more": rows.len() >= EVENTS,
        "rows": rows.iter().take(20).map(|row| json!({
            "at": short(row, "datetime"), "action": short(row, "action"),
            "address": short(row, "clientIP"), "country": short(row, "clientCountryName"),
            "path": short(row, "clientRequestPath"), "source": short(row, "source"),
        })).collect::<Vec<_>>(),
    })
}

async fn view(op: HostCall) -> Result<Value> {
    let root = op.state.store.root_dir();
    let all = read(root)?;
    let accounts = tokens(root)?.len();
    let Some(asked) = op.query.get("site") else {
        // For the list of sites, without asking Cloudflare.
        let snapshot = op.state.store.read_snapshot()?;
        let sites: serde_json::Map<String, Value> = snapshot
            .domains
            .iter()
            .filter_map(|d| {
                let (_, zone) = all.zone_of(&d.name)?;
                Some((
                    d.name.clone(),
                    json!({
                        "zone": zone.name, "error": zone.error,
                        "only": zone.only.contains(&d.name),
                    }),
                ))
            })
            .collect();
        return Ok(json!({ "accounts": accounts, "sites": sites }));
    };
    let site = hosted_site(&op.state, Some(asked))?;
    show(&op.state, &all, &site).await
}

async fn show(state: &AgentAppState, all: &Fronts, site: &str) -> Result<Value> {
    let accounts = tokens(state.store.root_dir())?.len();
    let mut out = json!({ "site": site, "accounts": accounts, "state": "no_account" });
    if accounts == 0 {
        return Ok(out);
    }
    let Some((id, name, account)) = find_zone(state, all, site).await? else {
        out["state"] = json!("no_zone");
        return Ok(out);
    };
    let api = Api::new(state, &account).await?;
    let own = own_addresses(&state.store.read_snapshot()?);
    let (live, events) = tokio::join!(Live::read(&api, &id, &own), events(&api, &id, site));
    let connected = all.zones.get(&id);
    out["state"] = json!(if connected.is_some() {
        "connected"
    } else {
        "found"
    });
    out["zone"] = json!(name);
    match live {
        Ok(live) => {
            out["active"] = json!(live.status == "active");
            out["checks"] = json!(live.checks(site));
            out["elsewhere"] = json!(live.elsewhere.iter().take(20).collect::<Vec<_>>());
            out["proxied"] = json!(live.is_proxied(site));
        }
        Err(e) => out["reason"] = json!(reason_of(&e)),
    }
    out["events"] = events;
    if let Some(zone) = connected {
        out["blocking"] = json!({
            "addresses": zone.addresses, "leftOut": zone.left_out, "countries": zone.countries,
            "sentAt": zone.sent_at, "error": zone.error, "attack": zone.calm_level.is_some(),
        });
        out["only"] = json!(zone.only.contains(site));
        out["changed"] = json!(zone.former.keys().collect::<Vec<_>>());
        out["connectedAt"] = json!(zone.connected_at);
    }
    Ok(out)
}

/// Sets what is weak, keeping what was there before.
async fn strengthen(api: &Api<'_>, id: &str, zone: &mut Zone, setting: &str) -> Result<()> {
    let known = SETTINGS.iter().find(|(name, _, _)| *name == setting);
    let (_, wanted, good) =
        known.ok_or_else(|| invalid("setting_unknown", "this setting is not one of the checks"))?;
    let now = api.setting(id, setting).await?;
    if good.contains(&now.as_str()) {
        return Ok(());
    }
    api.set(id, setting, wanted).await?;
    let first = zone.former.get(setting).map(|(first, _)| first.clone());
    let kept = (first.unwrap_or(now), (*wanted).to_owned());
    zone.former.insert(setting.to_owned(), kept);
    Ok(())
}

/// Everything at once: the zone is found and kept, whom this server blocks is sent, weak settings
/// are set where no other server depends on them, and the visitor's address is taken from
/// Cloudflare.
async fn connect(op: HostCall) -> Result<Value> {
    let _changing = CHANGING.lock().await;
    let state = &op.state;
    let root = state.store.root_dir();
    let site = hosted_site(state, op.body["site"].as_str())?;
    let mut all = read(root)?;
    if tokens(root)?.is_empty() {
        return Err(no_account());
    }
    let Some((id, name, account_id)) = find_zone(state, &all, &site).await? else {
        return Err(refused(
            ErrorCode::NotFound,
            "zone_not_found",
            "no saved Cloudflare account has the zone of this site",
        ));
    };
    let now = xpanel_os::time_util::now_epoch_millis();
    let api = Api::new(state, &account_id).await?;
    let own = own_addresses(&state.store.read_snapshot()?);
    let live = Live::read(&api, &id, &own).await?;
    if live.status != "active" {
        return Err(refused(
            ErrorCode::PreconditionFailed,
            "zone_pending",
            "this zone is not active at Cloudflare yet: the name servers of the domain must be the ones Cloudflare gave",
        ));
    }
    let mut zone = all.zones.remove(&id).unwrap_or_else(|| Zone {
        name,
        account_id,
        connected_at: now,
        ..Default::default()
    });
    // The rule first: a token without the right to write rules changes nothing else.
    zone.sent.clear();
    push(state, &id, &mut zone, now)
        .await
        .map_err(with_rights)?;
    zone.error = None;
    if live.elsewhere.is_empty() {
        for (setting, _, _) in SETTINGS {
            // What the token may not change shows as a check that is still weak.
            if let Err(e) = strengthen(&api, &id, &mut zone, setting).await {
                tracing::warn!(setting, error = %e, "a Cloudflare setting was left as it is");
            }
        }
    }
    all.zones.insert(id, zone);
    save(state, FILE, &all)?;
    refresh_networks(state, &mut all, now).await?;
    save(state, FILE, &all)?;
    op.apply().await?;
    show(state, &all, &site).await
}

fn with_rights(mut e: XpanelError) -> XpanelError {
    if reason_of(&e) == "token_rights" {
        e.message = "the saved Cloudflare token may not do this; it needs Zone WAF Edit, Zone Settings Edit, DNS Edit and Zone Read".to_owned();
        e.detail.insert("reason".to_owned(), json!("token_rights"));
    }
    e
}

/// The connected zone of the site a request names.
fn connected(op: &HostCall, all: &Fronts) -> Result<(String, String)> {
    let site = hosted_site(&op.state, op.body["site"].as_str())?;
    let id = all.zone_of(&site).map(|(id, _)| id.clone());
    let id = id.ok_or_else(|| {
        refused(
            ErrorCode::PreconditionFailed,
            "not_connected",
            "this site is not connected to Cloudflare here",
        )
    })?;
    Ok((site, id))
}

/// Takes the rule away and puts the settings back that still are what they were set to here.
async fn disconnect(op: HostCall) -> Result<Value> {
    let _changing = CHANGING.lock().await;
    let state = &op.state;
    let mut all = read(state.store.root_dir())?;
    let (site, id) = connected(&op, &all)?;
    let mut zone = all.zones.remove(&id).unwrap_or_default();
    // An account that is gone cannot be asked; the server lets go of the zone all the same.
    if tokens(state.store.root_dir())?.contains_key(&zone.account_id) {
        let api = Api::new(state, &zone.account_id).await?;
        follow_attack(state, &id, &mut zone, false).await?;
        api.write_rule(&id, None).await.map_err(with_rights)?;
        for (setting, (former, ours)) in &zone.former {
            if api.setting(&id, setting).await? == *ours {
                api.set(&id, setting, former).await?;
            }
        }
    }
    save(state, FILE, &all)?;
    op.apply().await?;
    show(state, &all, &site).await
}

/// Makes one weak check good.
async fn fix(op: HostCall) -> Result<Value> {
    let _changing = CHANGING.lock().await;
    let state = &op.state;
    let mut all = read(state.store.root_dir())?;
    let (site, id) = connected(&op, &all)?;
    let mut zone = all.zones.get(&id).cloned().unwrap_or_default();
    let api = Api::new(state, &zone.account_id).await?;
    let check = op.body["check"].as_str().unwrap_or_default();
    if check == "proxied" {
        let own = own_addresses(&state.store.read_snapshot()?);
        let live = Live::read(&api, &id, &own).await?;
        for record in live.of_site(&site) {
            if record.proxied || !record.is_here(&live.records, &own, 0) {
                continue;
            }
            let path = format!("/zones/{id}/dns_records/{}", record.id);
            let body = json!({ "type": record.kind, "proxied": true });
            let sent = api.call("PATCH", &path, Some(&body)).await;
            sent.map_err(with_rights)?;
        }
    } else {
        strengthen(&api, &id, &mut zone, check)
            .await
            .map_err(with_rights)?;
        all.zones.insert(id, zone);
        save(state, FILE, &all)?;
    }
    show(state, &all, &site).await
}

/// Answers a site only through Cloudflare, or to everybody again.
async fn set_only(op: HostCall) -> Result<Value> {
    let _changing = CHANGING.lock().await;
    let state = &op.state;
    let mut all = read(state.store.root_dir())?;
    let (site, id) = connected(&op, &all)?;
    let on = op.body["on"]
        .as_bool()
        .ok_or_else(|| invalid("on_required", "on must be true or false"))?;
    if on {
        let zone = all.zones.get(&id).cloned().unwrap_or_default();
        let api = Api::new(state, &zone.account_id).await?;
        let own = own_addresses(&state.store.read_snapshot()?);
        let live = Live::read(&api, &id, &own).await?;
        if !live.is_proxied(&site) || all.networks.is_empty() {
            return Err(refused(
                ErrorCode::PreconditionFailed,
                "not_proxied",
                "every record of this site must go through Cloudflare first, or its visitors would be refused",
            ));
        }
    }
    if let Some(zone) = all.zones.get_mut(&id) {
        if on {
            zone.only.insert(site.clone());
        } else {
            zone.only.remove(&site);
        }
    }
    save(state, FILE, &all)?;
    op.apply().await?;
    show(state, &all, &site).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> BTreeSet<String> {
        list.iter().map(|n| (*n).to_owned()).collect()
    }

    #[test]
    fn the_rule_names_only_what_is_hosted_here_and_fits_the_limit() {
        let own = names(&["shop.test", "www.shop.test"]);
        assert!(expression(&own, "shop.test", &Refused::default()).is_none());
        let few = Refused {
            addresses: vec!["192.0.2.9".to_owned(), "2001:db8::/64".to_owned()],
            countries: Some((CountryMode::Allow, vec!["PS".to_owned()])),
            trusted: vec!["198.51.100.4".to_owned()],
        };
        assert_eq!(
            expression(&own, "shop.test", &few).unwrap().text,
            "http.host in {\"shop.test\" \"www.shop.test\"} and ((not ip.src.country in {\"PS\"} and not ip.src in {198.51.100.4}) or ip.src in {192.0.2.9 2001:db8::/64})"
        );
        let many = Refused {
            addresses: (0..2000)
                .map(|n| format!("192.0.{}.{}", n / 250, n % 250))
                .collect(),
            ..Default::default()
        };
        let full = expression(&own, "shop.test", &many).unwrap();
        assert!(
            full.text.len() <= 4096 && full.addresses > 200,
            "{}",
            full.text.len()
        );
        assert!(full.text.contains("192.0.0.0 "), "the first ones stay");
        // A name with a star has no place in a list of names.
        let any = expression(&names(&["*.shop.test"]), "shop.test", &few).unwrap();
        assert!(
            any.text.starts_with(
                "(http.host eq \"shop.test\" or ends_with(http.host, \".shop.test\"))"
            )
        );
    }

    #[test]
    fn a_site_belongs_to_the_closest_connected_zone() {
        let mut all = Fronts::default();
        assert!(all.networks().is_empty());
        all.networks = vec!["192.0.2.0/24".to_owned()];
        for (id, name) in [("a", "shop.test"), ("b", "eu.shop.test")] {
            let zone = Zone {
                name: name.to_owned(),
                ..Default::default()
            };
            all.zones.insert(id.to_owned(), zone);
        }
        let of = |site: &str| all.zone_of(site).map(|(id, _)| id.as_str());
        assert_eq!(of("www.eu.shop.test"), Some("b"));
        assert_eq!(of("shop.test"), Some("a"));
        assert_eq!(of("myshop.test"), None);
        assert_eq!(all.networks(), ["192.0.2.0/24"]);
    }

    #[test]
    fn a_record_leads_here_by_its_address_or_through_a_name() {
        let record = |name: &str, kind: &str, content: &str| {
            Record::read(&json!({ "id": "1", "name": name, "type": kind, "content": content, "proxied": true }))
                .unwrap()
        };
        let all = [
            record("shop.test", "A", "192.0.2.1"),
            record("www.shop.test", "CNAME", "shop.test"),
            record("old.shop.test", "A", "198.51.100.7"),
            record("loop.shop.test", "CNAME", "loop.shop.test"),
        ];
        let own = BTreeSet::from(["192.0.2.1".parse().unwrap()]);
        let here: Vec<bool> = all.iter().map(|r| r.is_here(&all, &own, 0)).collect();
        assert_eq!(here, [true, true, false, false]);
        assert!(
            Record::read(&json!({ "id": "1", "name": "x", "type": "MX", "content": "y" }))
                .is_none()
        );
    }

    #[test]
    fn only_a_list_of_real_networks_is_taken_from_cloudflare() {
        let list = |v4: &[&str]| json!({ "ipv4_cidrs": v4, "ipv6_cidrs": ["2606:4700::/32"] });
        let good = [
            "104.16.0.0/13",
            "172.64.0.0/13",
            "162.158.0.0/15",
            "173.245.48.0/20",
        ];
        assert_eq!(networks_in(&list(&good)).unwrap().len(), 5);
        for bad in ["0.0.0.0/0", "10.0.0.0/12", "text"] {
            let mut all = good.to_vec();
            all.push(bad);
            assert!(networks_in(&list(&all)).is_err(), "{bad}");
        }
        assert!(networks_in(&json!({})).is_err());
    }
}
