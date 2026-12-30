//! What others say about this server and its domains, asked every night: whether a list of mail
//! senders to refuse holds an address that mail leaves from, and when the registration of a hosted
//! domain ends, as its registry publishes it (RDAP).
//!
//! The answers are history of this server, not configuration. The registries of many countries
//! publish no date; such a domain stays without one.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration as Wait;

use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};
use xpanel_core::validation::is_public_ip;
use xpanel_core::{DomainKind, Result};
use xpanel_state::types::{MailIpConfig, MailOutboundMode};

use crate::executor::LinuxHostExecutor;
use crate::host_call::{self as call, HostCall};
use crate::mail_quality::{self, Lookups};
use crate::ports::StateSnapshot;
use crate::routes::AgentAppState;
use crate::schedulers::iso;
use crate::site_cleaner::snapshot;
use crate::state_store::{atomic_write_json, read_json_if_exists};
use crate::waf_vendors::fetch;

const FILE: &str = "/var/lib/xpanel/svc/reputation.json";
/// The registry of each ending, as IANA publishes it.
const DIRECTORY: &str = "https://data.iana.org/rdap/dns.json";
const ANSWER_MAX: u64 = 1024 * 1024;
/// A person waits for the answer, the night does not.
const ASKED: Wait = Wait::from_secs(25);
const BY_NIGHT: Wait = Wait::from_secs(180);
/// As many domains as one night asks for, with a pause between two: registries refuse a rush.
const DOMAINS: usize = 200;
const PAUSE: Wait = Wait::from_millis(500);
/// A date is asked for again every week, and every night once it is this near.
const AGAIN: Duration = Duration::days(7);
const NEAR: Duration = Duration::days(45);

static WRITING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Seen {
    checked_at: Option<String>,
    addresses: BTreeMap<String, Address>,
    domains: BTreeMap<String, Registration>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Address {
    listed: Vec<String>,
    /// Lists that gave no answer the last time; what they said before still stands in `listed`.
    unread: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Registration {
    ends: Option<String>,
    asked_at: String,
}

fn read() -> Seen {
    read_json_if_exists(Path::new(FILE))
        .ok()
        .flatten()
        .unwrap_or_default()
}

fn time_of(text: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(text, &Rfc3339).ok()
}

// ---- Addresses ----------------------------------------------------------------------------------

/// The addresses mail leaves this server from, as the internet sees them.
fn sending(snapshot: &StateSnapshot) -> BTreeSet<IpAddr> {
    let unsaved = MailIpConfig {
        mode: MailOutboundMode::ServerDefault,
        default_ipv4: None,
        default_ipv6: None,
        default_helo: None,
        domain_overrides: Vec::new(),
    };
    let config = snapshot.mail_ip_config.as_ref().unwrap_or(&unsaved);
    let routes = crate::compiler::outbound_routes(snapshot, config, "");
    let of_domains = routes.into_iter().flat_map(|r| [Some(r.ipv4), r.ipv6]);
    // Notices of the server itself leave from here even when it hosts no domain.
    let own = snapshot.ip_pool.iter().filter(|ip| ip.is_primary);
    let bound = of_domains
        .flatten()
        .chain(own.map(|ip| ip.address.clone()))
        .collect::<BTreeSet<_>>();
    let seen_as = |address: String| {
        let nat = snapshot.ip_pool.iter().find(|ip| ip.address == address);
        nat.and_then(|ip| ip.public_address.clone())
            .unwrap_or(address)
    };
    bound
        .into_iter()
        .map(seen_as)
        .filter(|a| is_public_ip(a))
        .filter_map(|a| a.parse().ok())
        .collect()
}

/// What the lists say now. A list that does not answer takes nothing back.
fn merged(before: Option<&Address>, listed: Vec<&str>, unread: Vec<&str>) -> Address {
    let still = before
        .into_iter()
        .flat_map(|b| &b.listed)
        .filter(|list| unread.contains(&list.as_str()));
    let listed: BTreeSet<String> = listed
        .into_iter()
        .map(str::to_owned)
        .chain(still.cloned())
        .collect();
    Address {
        listed: listed.into_iter().collect(),
        unread: unread.into_iter().map(str::to_owned).collect(),
    }
}

async fn look_at_addresses(
    executor: &LinuxHostExecutor,
    snapshot: &StateSnapshot,
    time: Wait,
) -> Result<()> {
    let _held = WRITING.lock().await;
    let mut seen = read();
    let mut dns = Lookups::new(executor, time);
    let mut addresses = BTreeMap::new();
    for ip in sending(snapshot) {
        let said = mail_quality::listings(&mut dns, &ip).await;
        let name = ip.to_string();
        let now = merged(seen.addresses.get(&name), said.listed, said.unread);
        addresses.insert(name, now);
    }
    seen.addresses = addresses;
    seen.checked_at = Some(iso(OffsetDateTime::now_utc()));
    atomic_write_json(Path::new(FILE), &seen, 0o600)
}

// ---- Domains ------------------------------------------------------------------------------------

/// The hosted domains somebody registered. A subdomain belongs to one of them.
fn registered(snapshot: &StateSnapshot) -> BTreeSet<String> {
    let own = |d: &&crate::ports::DomainRecord| d.kind != DomainKind::Subdomain;
    let hosted = snapshot.domains.iter().filter(own);
    hosted.map(|d| d.name.to_ascii_lowercase()).collect()
}

/// The registry of each ending: `com`, `https://rdap.verisign.com/com/v1/`.
fn registries(directory: &Value) -> BTreeMap<String, String> {
    let mut all = BTreeMap::new();
    for service in directory["services"].as_array().into_iter().flatten() {
        let addresses = service[1].as_array().into_iter().flatten();
        let secure = |a: &&str| a.starts_with("https://");
        let Some(address) = addresses.filter_map(Value::as_str).find(secure) else {
            continue;
        };
        let endings = service[0].as_array().into_iter().flatten();
        for ending in endings.filter_map(Value::as_str) {
            all.insert(ending.to_ascii_lowercase(), address.to_owned());
        }
    }
    all
}

/// Where the date of a domain may be asked for: at the registry of its ending, for the domain and
/// then for the names above it, since an account may host `shop.example.com` as its own domain.
fn questions(domain: &str, registries: &BTreeMap<String, String>) -> Vec<String> {
    let Some((_, ending)) = domain.rsplit_once('.') else {
        return Vec::new();
    };
    let Some(registry) = registries
        .get(ending)
        .filter(|_| mail_quality::is_name(domain))
    else {
        return Vec::new();
    };
    let above = std::iter::successors(Some(domain), |name| name.split_once('.').map(|(_, r)| r));
    above
        .take_while(|name| name.contains('.'))
        .take(3)
        .map(|name| format!("{}/domain/{name}", registry.trim_end_matches('/')))
        .collect()
}

/// The end of the registration in a registry's answer.
fn end_in(answer: &Value) -> Option<String> {
    let events = answer["events"].as_array()?;
    let end = events.iter().find(|e| e["eventAction"] == "expiration")?;
    time_of(end["eventDate"].as_str()?).map(|at| iso(at.to_offset(time::UtcOffset::UTC)))
}

/// The domains to ask for now, those not asked for longest first.
fn due(
    hosted: &BTreeSet<String>,
    known: &BTreeMap<String, Registration>,
    now: OffsetDateTime,
) -> Vec<String> {
    let mut due: Vec<(&str, &String)> = hosted
        .iter()
        .filter_map(|name| {
            let Some(last) = known.get(name) else {
                return Some(("", name));
            };
            let near = last.ends.as_deref().and_then(time_of);
            let near = near.is_some_and(|end| end - now < NEAR);
            let again = if near { Duration::hours(12) } else { AGAIN };
            time_of(&last.asked_at)
                .is_none_or(|at| at + again <= now)
                .then_some((last.asked_at.as_str(), name))
        })
        .collect();
    due.sort();
    let names = due.into_iter().map(|(_, name)| name.clone());
    names.take(DOMAINS).collect()
}

async fn look_at_domains(snapshot: &StateSnapshot) -> Result<()> {
    let hosted = registered(snapshot);
    let due = due(&hosted, &read().domains, OffsetDateTime::now_utc());
    let mut answers = BTreeMap::new();
    if !due.is_empty() {
        let directory = fetch(DIRECTORY, ANSWER_MAX).await?;
        let registries = registries(&serde_json::from_slice(&directory).unwrap_or_default());
        for domain in due {
            let mut ends = None;
            for question in questions(&domain, &registries) {
                let answer = fetch(&question, ANSWER_MAX).await;
                tokio::time::sleep(PAUSE).await;
                ends = answer
                    .ok()
                    .and_then(|body| end_in(&serde_json::from_slice(&body).ok()?));
                if ends.is_some() {
                    break;
                }
            }
            answers.insert(domain, ends);
        }
    }
    let _held = WRITING.lock().await;
    let mut seen = read();
    seen.domains.retain(|name, _| hosted.contains(name));
    for (domain, ends) in answers {
        let known = seen.domains.entry(domain).or_default();
        known.asked_at = iso(OffsetDateTime::now_utc());
        // A registry that did not answer tonight takes the date it gave before not back.
        known.ends = ends.or(known.ends.take());
    }
    atomic_write_json(Path::new(FILE), &seen, 0o600)
}

// ---- Night, alerts and page ---------------------------------------------------------------------

pub(crate) async fn nightly(state: &AgentAppState) -> Result<()> {
    let snapshot = snapshot(state)?;
    look_at_addresses(&state.executor, &snapshot, BY_NIGHT).await?;
    look_at_domains(&snapshot).await
}

/// Each address and the list that holds it; `None` before the first look.
pub(crate) fn listed() -> Option<Vec<String>> {
    let seen = read();
    seen.checked_at?;
    let each = seen.addresses.iter();
    let named = each.flat_map(|(ip, a)| a.listed.iter().map(move |list| format!("{ip}: {list}")));
    Some(named.collect())
}

/// The end of each registration that is known.
pub(crate) fn ends() -> BTreeMap<String, OffsetDateTime> {
    let known = read().domains.into_iter();
    known
        .filter_map(|(name, r)| Some((name, time_of(r.ends.as_deref()?)?)))
        .collect()
}

fn view(state: &AgentAppState) -> Result<Value> {
    let snapshot = snapshot(state)?;
    let seen = read();
    let hosted = registered(&snapshot);
    let account = |name: &str| {
        let domain = snapshot.domains.iter().find(|d| d.name == name)?;
        let of = |a: &&crate::ports::AccountRecord| a.account.id == domain.account_id;
        let account = snapshot.accounts.iter().find(of)?;
        Some(account.account.username.clone())
    };
    let mut domains: Vec<(&String, &String)> = seen
        .domains
        .iter()
        .filter(|(name, _)| hosted.contains(*name))
        .filter_map(|(name, r)| Some((r.ends.as_ref()?, name)))
        .collect();
    domains.sort();
    Ok(json!({
        "checkedAt": seen.checked_at,
        "addresses": seen.addresses.iter().map(|(ip, a)| json!({
            "address": ip, "listed": a.listed, "unread": a.unread,
        })).collect::<Vec<_>>(),
        "domains": domains.iter().map(|(ends, name)| json!({
            "domain": name, "account": account(name), "ends": ends,
        })).collect::<Vec<_>>(),
        // Their registry publishes no date, or nobody asked it yet.
        "withoutDate": hosted.len() - domains.len(),
    }))
}

/// Asks the lists again: somebody had an address taken off one.
async fn check(op: HostCall) -> Result<Value> {
    let snapshot = snapshot(&op.state)?;
    look_at_addresses(&op.state.executor, &snapshot, ASKED).await?;
    view(&op.state)
}

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    Router::new()
        .route(
            "/host/security-tools/reputation",
            call::get(|op: HostCall| async move { view(&op.state) }),
        )
        .route("/host/security-tools/reputation/check", call::post(check))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> OffsetDateTime {
        time_of(text).unwrap()
    }

    #[test]
    fn a_list_without_an_answer_takes_nothing_back() {
        let before = Address {
            listed: vec!["a.example".into(), "b.example".into()],
            unread: vec![],
        };
        let now = merged(Some(&before), vec!["c.example"], vec!["a.example"]);
        assert_eq!(now.listed, ["a.example", "c.example"]);
        assert_eq!(now.unread, ["a.example"]);
        assert_eq!(merged(Some(&before), vec![], vec![]), Address::default());
    }

    #[test]
    fn a_domain_is_asked_for_at_the_registry_of_its_ending() {
        let directory = json!({ "services": [
            [["com", "net"], ["http://old.example/", "https://rdap.example/v1/"]],
            [["ps"], ["http://only-plain.example/"]],
        ]});
        let all = registries(&directory);
        assert_eq!(
            questions("shop.example.com", &all),
            [
                "https://rdap.example/v1/domain/shop.example.com",
                "https://rdap.example/v1/domain/example.com"
            ]
        );
        assert!(questions("example.ps", &all).is_empty());
        assert!(questions("a b.com", &all).is_empty());
        assert!(questions("com", &all).is_empty());
    }

    #[test]
    fn the_end_is_read_from_the_events_of_an_answer() {
        let answer = json!({ "events": [
            { "eventAction": "registration", "eventDate": "1995-08-14T04:00:00Z" },
            { "eventAction": "expiration", "eventDate": "2027-08-13T06:00:00+02:00" },
        ]});
        assert_eq!(end_in(&answer).as_deref(), Some("2027-08-13T04:00:00Z"));
        assert_eq!(end_in(&json!({ "errorCode": 404 })), None);
    }

    #[test]
    fn a_near_end_is_asked_for_every_night_and_a_far_one_every_week() {
        let now = at("2026-12-30T02:00:00Z");
        let known = |ends: Option<&str>, asked_at: &str| Registration {
            ends: ends.map(str::to_owned),
            asked_at: asked_at.to_owned(),
        };
        let yesterday = "2026-12-29T02:00:00Z";
        let all = BTreeMap::from([
            (
                "near.com".to_owned(),
                known(Some("2027-01-20T00:00:00Z"), yesterday),
            ),
            (
                "far.com".to_owned(),
                known(Some("2027-11-20T00:00:00Z"), yesterday),
            ),
            ("silent.ps".to_owned(), known(None, "2026-12-20T02:00:00Z")),
        ]);
        let mut hosted: BTreeSet<String> = all.keys().cloned().collect();
        hosted.insert("new.com".to_owned());
        assert_eq!(
            due(&hosted, &all, now),
            ["new.com", "silent.ps", "near.com"]
        );
    }
}
