//! Outgoing connections of the accounts. A website connects to the web, to name servers and to
//! what its administrator allowed; anything else is written down first, and refused only once the
//! administrator had a day of it to look at. Mail ports are the business of [`crate::host_access`].

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;
use xpanel_core::{ErrorCode, Result};
use xpanel_state::validate::{format_cidr, parse_cidr_str};

use crate::compiler::nft_chain;
use crate::executor::LinuxHostExecutor;
use crate::firewall_hits::{NAMED_PER_SECOND, items, nft};
use crate::firewall_services::NFT_TABLE;
use crate::host_call::{self as call, HostCall, invalid, refused, revision, saved};
use crate::ports::StateSnapshot;
use crate::routes::AgentAppState;
use crate::schedulers::iso;
use crate::state_store::{atomic_write_json, read_json_if_exists};

const FILE: &str = "security-tools/outgoing.json";
const RECORD: &str = "/var/lib/xpanel/svc/outgoing.json";
/// How long an administrator watches before anything may be refused. Minutes are counted in which
/// the firewall wrote down: neither a clock that jumps nor a firewall that is off makes a day.
pub(crate) const WATCH_MINUTES: u32 = 24 * 60;
const KEEP_DAYS: i64 = 30;
const ROWS: usize = 2000;
const ANSWER_ROWS: usize = 300;
const MAX_ALLOWED: usize = 200;
const ACCOUNTS: &str = "xpo_accounts";
/// The whole server, beside the ids of accounts.
const SERVER: &str = "";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Mode {
    Off,
    #[default]
    Watch,
    Block,
}

/// A destination that is never written down or refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Allowed {
    /// An address or a network; every one when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    address: Option<String>,
    /// Every port when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    port: Option<u16>,
    /// The id of an account; every one when left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    account: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    mode: Mode,
    /// Accounts with a mode of their own, by id.
    #[serde(default)]
    accounts: BTreeMap<String, Mode>,
    #[serde(default)]
    allowed: Vec<Allowed>,
}

impl Policy {
    fn of(&self, account: &str) -> Mode {
        self.accounts.get(account).copied().unwrap_or(self.mode)
    }

    fn check(&mut self) -> Result<()> {
        if self.allowed.len() > MAX_ALLOWED {
            return Err(invalid(
                "outgoing_allowed_full",
                "at most 200 allowed destinations can be saved",
            ));
        }
        for allowed in &mut self.allowed {
            if let Some(address) = &mut allowed.address {
                *address = parse_cidr_str(address).map(format_cidr).ok_or_else(|| {
                    invalid(
                        "outgoing_address",
                        "an allowed destination needs an IP address or a network",
                    )
                })?;
            }
            if allowed.address.is_none() && allowed.port.is_none() || allowed.port == Some(0) {
                return Err(invalid(
                    "outgoing_allowed",
                    "an allowed destination names an address, a port or both",
                ));
            }
        }
        Ok(())
    }
}

/// One destination an account asked for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Row {
    /// The id of the account.
    account: String,
    address: String,
    port: u16,
    protocol: String,
    /// Refused, or only written down.
    refused: bool,
    hits: u64,
    first: String,
    last: String,
}

/// What was seen, and how long each scope was watched. It is a history and no setting.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Record {
    /// The minutes the server was watched, and each account that was once left out of it.
    #[serde(default)]
    watched: BTreeMap<String, u32>,
    #[serde(default)]
    rows: Vec<Row>,
}

static RECORD_LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    Router::new().route(
        "/host/security-tools/outgoing",
        call::get(view).merge(call::put(change)),
    )
}

fn list_name(verdict: &str, version: u8) -> String {
    format!("xpo_{verdict}_v{version}")
}

/// The part of the firewall table about outgoing connections.
#[derive(Debug, Default)]
pub(crate) struct Rules {
    pub sets: String,
    pub chains: String,
    /// The line of the `output` chain that leads here.
    pub jump: Option<String>,
}

/// The saved policy as rules; a file that does not hold stops the generation.
pub(crate) fn rules(state_root: &Path, snapshot: &StateSnapshot) -> Result<Rules> {
    let path = state_root.join(xpanel_state::paths::server_file(FILE));
    let policy = read_json_if_exists::<Policy>(&path)?.unwrap_or_default();
    let uids: BTreeMap<&str, u32> = snapshot
        .accounts
        .iter()
        .map(|a| (a.account.id.as_str(), a.account.uid))
        .collect();
    Ok(render(&policy, &uids))
}

fn render(policy: &Policy, uids: &BTreeMap<&str, u32>) -> Rules {
    let own: BTreeMap<u32, Mode> = policy
        .accounts
        .iter()
        .filter(|(_, mode)| **mode != policy.mode)
        .filter_map(|(id, mode)| Some((*uids.get(id.as_str())?, *mode)))
        .collect();
    if uids.is_empty() || policy.mode == Mode::Off && own.is_empty() {
        return Rules::default();
    }
    // Only the accounts of the panel: a person who signs in to the server with a user of its own
    // is none of them.
    let accounts: Vec<String> = uids.values().map(u32::to_string).collect();
    let mut out = Rules {
        sets: format!(
            "  set {ACCOUNTS} {{ type uid; elements = {{ {} }}; }}\n",
            accounts.join(", ")
        ),
        jump: Some(format!(
            "oif != \"lo\" ct state new meta skuid @{ACCOUNTS} jump outgoing"
        )),
        ..Default::default()
    };
    let mut body = vec![
        "meta l4proto != { tcp, udp } return".to_owned(),
        "tcp dport { 25, 53, 80, 443, 465, 587 } return".to_owned(),
        "udp dport { 53, 123, 443 } return".to_owned(),
    ];
    for allowed in &policy.allowed {
        let mut line = Vec::new();
        if let Some(account) = &allowed.account {
            // The account is gone, and its rule with it.
            let Some(uid) = uids.get(account.as_str()) else {
                continue;
            };
            line.push(format!("meta skuid {uid}"));
        }
        if let Some(address) = &allowed.address {
            let family = if address.contains(':') { "ip6" } else { "ip" };
            line.push(format!("{family} daddr {address}"));
        }
        line.extend(allowed.port.map(|port| format!("th dport {port}")));
        line.push("return".to_owned());
        body.push(line.join(" "));
    }
    let verdict = |mode| match mode {
        Mode::Off => "return",
        Mode::Watch => "goto outgoing_watched",
        Mode::Block => "goto outgoing_refused",
    };
    for mode in [Mode::Off, Mode::Watch, Mode::Block] {
        let named: Vec<String> = own
            .iter()
            .filter(|(_, m)| **m == mode)
            .map(|(uid, _)| uid.to_string())
            .collect();
        if !named.is_empty() {
            body.push(format!(
                "meta skuid {{ {} }} {}",
                named.join(", "),
                verdict(mode)
            ));
        }
    }
    body.push(verdict(policy.mode).to_owned());
    for (name, end) in [
        ("watched", None),
        ("refused", Some("reject with icmpx type admin-prohibited")),
    ] {
        out.sets.push_str(&format!("  counter xpo_{name} {{ }}\n"));
        let mut lines = vec![format!("counter name \"xpo_{name}\"")];
        for (version, kind, daddr) in [(4, "ipv4_addr", "ip daddr"), (6, "ipv6_addr", "ip6 daddr")]
        {
            let list = list_name(name, version);
            out.sets.push_str(&format!(
                "  set {list} {{ type uid . {kind} . inet_proto . inet_service; flags dynamic,timeout; timeout 300s; size 4096; }}\n"
            ));
            lines.push(format!(
                "limit rate {NAMED_PER_SECOND}/second burst {NAMED_PER_SECOND} packets update @{list} {{ meta skuid . {daddr} . meta l4proto . th dport counter }}"
            ));
        }
        lines.extend(end.map(str::to_owned));
        out.chains
            .push_str(&nft_chain(&format!("outgoing_{name}"), "", &lines));
    }
    out.chains.push_str(&nft_chain("outgoing", "", &body));
    out
}

/// One destination as the kernel wrote it down.
struct Seen {
    uid: u32,
    address: IpAddr,
    port: u16,
    protocol: &'static str,
    refused: bool,
    hits: u64,
}

/// `nft -j -n list set` of one list, in which users, protocols and ports are numbers.
fn read_list(stdout: &str, refused: bool) -> Vec<Seen> {
    let items = items(stdout);
    let Some(set) = items.iter().find_map(|item| item.get("set")) else {
        return Vec::new();
    };
    let elements = set["elem"].as_array().map_or(&[][..], Vec::as_slice);
    elements
        .iter()
        .filter_map(|element| {
            let element = element.get("elem")?;
            let [uid, address, protocol, port] = element["val"]["concat"].as_array()?.as_slice()
            else {
                return None;
            };
            Some(Seen {
                uid: u32::try_from(uid.as_u64()?).ok()?,
                address: address.as_str()?.parse().ok()?,
                port: u16::try_from(port.as_u64()?).ok()?,
                protocol: match protocol.as_u64()? {
                    6 => "tcp",
                    17 => "udp",
                    _ => return None,
                },
                refused,
                hits: element["counter"]["packets"].as_u64().filter(|n| *n > 0)?,
            })
        })
        .collect()
}

/// What was read before the table was loaded anew, until the next minute writes it down.
static READ: Mutex<Vec<Seen>> = Mutex::new(Vec::new());

/// Reads and empties the lists; `counted` are the counters of the table since the last time.
pub(crate) async fn collect(executor: &LinuxHostExecutor, counted: &[(String, u64)]) {
    let mut out = Vec::new();
    for (name, refused) in [("watched", false), ("refused", true)] {
        if !counted.iter().any(|(n, hits)| n == name && *hits > 0) {
            continue;
        }
        for version in [4, 6] {
            let list = list_name(name, version);
            let argv = ["-j", "-n", "list", "set", "inet", NFT_TABLE, &list];
            let Some(stdout) = nft(executor, &argv).await else {
                continue;
            };
            let seen = read_list(&stdout, refused);
            if !seen.is_empty() {
                nft(executor, &["flush", "set", "inet", NFT_TABLE, &list]).await;
                out.extend(seen);
            }
        }
    }
    let mut read = READ.lock().unwrap_or_else(|e| e.into_inner());
    read.extend(out);
}

impl Record {
    fn add(&mut self, seen: Vec<Seen>, ids: &BTreeMap<u32, String>, now: OffsetDateTime) {
        let at = iso(now);
        for one in seen {
            let Some(account) = ids.get(&one.uid) else {
                continue;
            };
            let address = one.address.to_string();
            let known = self.rows.iter_mut().find(|r| {
                r.account == *account
                    && r.address == address
                    && r.port == one.port
                    && r.protocol == one.protocol
                    && r.refused == one.refused
            });
            match known {
                Some(row) => {
                    row.hits += one.hits;
                    row.last.clone_from(&at);
                }
                None => self.rows.push(Row {
                    account: account.clone(),
                    address,
                    port: one.port,
                    protocol: one.protocol.to_owned(),
                    refused: one.refused,
                    hits: one.hits,
                    first: at.clone(),
                    last: at.clone(),
                }),
            }
        }
        let oldest = iso(now - time::Duration::days(KEEP_DAYS));
        self.rows.retain(|r| r.last > oldest);
        // The newest stay: a program that tries many addresses must not hide what comes after it.
        self.rows
            .sort_by(|a, b| b.last.cmp(&a.last).then(b.hits.cmp(&a.hits)));
        self.rows.truncate(ROWS);
    }

    /// Counts one more minute for every scope that is watched, and starts anew with the ones that
    /// are off. Answers whether anything changed.
    fn follow(&mut self, policy: &Policy, accounts: &BTreeSet<&str>, loaded: bool) -> bool {
        let before = self.watched.clone();
        self.watched
            .retain(|scope, _| scope == SERVER || accounts.contains(scope.as_str()));
        let of_accounts = accounts.iter().map(|id| (*id, policy.of(id)));
        for (scope, mode) in std::iter::once((SERVER, policy.mode)).chain(of_accounts) {
            // An account that was never off is watched with the server.
            if scope != SERVER
                && policy.mode != Mode::Off
                && mode != Mode::Off
                && !self.watched.contains_key(scope)
            {
                continue;
            }
            let minutes = self.watched.entry(scope.to_owned()).or_default();
            if mode == Mode::Off {
                *minutes = 0;
            } else if loaded && *minutes < WATCH_MINUTES {
                *minutes += 1;
            }
        }
        self.watched != before
    }

    fn minutes(&self, scope: &str) -> u32 {
        let own = self.watched.get(scope);
        own.or_else(|| self.watched.get(SERVER))
            .copied()
            .unwrap_or(0)
    }
}

/// When a scope that was watched for `minutes` until now may refuse.
pub(crate) fn ready_at(minutes: u32, now: OffsetDateTime) -> String {
    let left = WATCH_MINUTES.saturating_sub(minutes);
    iso(now + time::Duration::minutes(left.into()))
}

fn read_record() -> Result<Record> {
    Ok(read_json_if_exists(Path::new(RECORD))?.unwrap_or_default())
}

/// Writes down what the accounts asked for since the last minute. `loaded` says whether the table
/// carries the rules now.
pub(crate) fn write_down(root: &Path, snapshot: &StateSnapshot, loaded: bool) -> Result<()> {
    let seen = std::mem::take(&mut *READ.lock().unwrap_or_else(|e| e.into_inner()));
    let policy: Policy = read_json_if_exists(&root.join(xpanel_state::paths::server_file(FILE)))?
        .unwrap_or_default();
    let ids: BTreeMap<u32, String> = snapshot
        .accounts
        .iter()
        .map(|a| (a.account.uid, a.account.id.clone()))
        .collect();
    let _guard = RECORD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut record = read_record()?;
    let accounts = ids.values().map(String::as_str).collect();
    let changed = record.follow(&policy, &accounts, loaded);
    if changed || !seen.is_empty() {
        record.add(seen, &ids, OffsetDateTime::now_utc());
        atomic_write_json(Path::new(RECORD), &record, 0o600)?;
    }
    Ok(())
}

async fn view(op: HostCall) -> Result<Value> {
    let policy: Policy = saved(&op.state, FILE)?.unwrap_or_default();
    let record = read_record()?;
    let snapshot = op.state.store.read_snapshot()?;
    let names: BTreeMap<&str, &str> = snapshot
        .accounts
        .iter()
        .map(|a| (a.account.id.as_str(), a.account.username.as_str()))
        .collect();
    let loaded = nft(
        &op.state.executor,
        &["-j", "list", "chain", "inet", NFT_TABLE, "outgoing"],
    )
    .await
    .is_some();
    let wanted = names.keys().any(|id| policy.of(id) != Mode::Off);
    let now = OffsetDateTime::now_utc();
    let ready = |mode: Mode, minutes: u32| (mode != Mode::Off).then(|| ready_at(minutes, now));
    // The mode of the server is also that of every account without one of its own.
    let with_server = names
        .keys()
        .filter(|id| !policy.accounts.contains_key(**id))
        .map(|id| record.minutes(id));
    let least = with_server.fold(record.minutes(SERVER), u32::min);
    let accounts: Vec<Value> = names
        .iter()
        .map(|(id, username)| {
            let hits = |refused: bool| -> u64 {
                let rows = record.rows.iter();
                rows.filter(|r| r.account == *id && r.refused == refused)
                    .map(|r| r.hits)
                    .sum()
            };
            json!({
                "id": id, "username": username, "mode": policy.of(id),
                "ownMode": policy.accounts.get(*id),
                "readyAt": ready(policy.of(id), record.minutes(id)),
                "watched": hits(false), "refused": hits(true),
            })
        })
        .collect();
    let country = country_reader();
    let account = op.query.get("account");
    let rows: Vec<Value> = record
        .rows
        .iter()
        .filter(|r| {
            account.is_none_or(|a| {
                r.account == *a || names.get(r.account.as_str()) == Some(&a.as_str())
            })
        })
        .take(ANSWER_ROWS)
        .map(|r| {
            let mut row = json!(r);
            row["username"] = json!(names.get(r.account.as_str()));
            row["country"] = json!(country(&r.address));
            row
        })
        .collect();
    Ok(json!({
        "revision": revision(&policy),
        "policy": policy,
        "application": match (wanted, loaded) {
            (true, true) | (false, false) => "applied",
            _ => "drift",
        },
        "readyAt": ready(policy.mode, least),
        "accounts": accounts,
        "rows": rows,
        "observedAt": iso(now),
    }))
}

fn country_reader() -> impl Fn(&str) -> Option<String> {
    let database = std::fs::read(xpanel_os::geoip::GEOIP_DATABASE).ok();
    move |address| {
        let reader = xpanel_os::geoip::Reader::new(database.as_deref()?).ok()?;
        reader.country(address.parse().ok()?)
    }
}

/// Refuses to block what was not watched long enough, whether an account is named or follows the
/// server. What already blocks may stay.
fn check_ready(
    previous: &Policy,
    next: &Policy,
    record: &Record,
    accounts: &BTreeSet<&str>,
) -> Result<()> {
    let of_accounts = accounts
        .iter()
        .map(|id| (*id, previous.of(id), next.of(id)));
    let scopes = std::iter::once((SERVER, previous.mode, next.mode)).chain(of_accounts);
    for (scope, before, after) in scopes {
        if after != Mode::Block || before == Mode::Block {
            continue;
        }
        if before == Mode::Off || record.minutes(scope) < WATCH_MINUTES {
            return Err(refused(
                ErrorCode::PreconditionFailed,
                "outgoing_watch_first",
                "outgoing connections are watched for 24 hours before they can be refused",
            ));
        }
    }
    Ok(())
}

async fn change(op: HostCall) -> Result<Value> {
    let previous: Policy = saved(&op.state, FILE)?.unwrap_or_default();
    let mut next: Policy = op.policy(&previous)?;
    next.check()?;
    let snapshot = op.state.store.read_snapshot()?;
    let known: BTreeSet<&str> = snapshot
        .accounts
        .iter()
        .map(|a| a.account.id.as_str())
        .collect();
    next.accounts.retain(|id, _| known.contains(id.as_str()));
    next.allowed
        .retain(|a| a.account.as_deref().is_none_or(|id| known.contains(id)));
    check_ready(&previous, &next, &read_record()?, &known)?;
    op.save_and_apply(FILE, &previous, &next).await?;
    view(op).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> OffsetDateTime {
        OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339).unwrap()
    }

    fn policy(value: Value) -> Policy {
        let mut policy: Policy = serde_json::from_value(value).unwrap();
        policy.check().unwrap();
        policy
    }

    #[test]
    fn a_server_starts_with_the_watch_and_refuses_nothing() {
        let one = BTreeMap::from([("a", 1001)]);
        let rules = render(&Policy::default(), &one);
        let body = &rules.chains[rules.chains.find("chain outgoing {").unwrap()..];
        assert!(
            body.trim_end().ends_with("goto outgoing_watched\n  }"),
            "{body}"
        );
        assert!(!body.contains("goto outgoing_refused"));
        assert!(
            rules
                .sets
                .contains("set xpo_accounts { type uid; elements = { 1001 }; }")
        );
        assert_eq!(
            rules.jump.unwrap(),
            "oif != \"lo\" ct state new meta skuid @xpo_accounts jump outgoing"
        );
        for nothing in [
            render(&policy(json!({ "mode": "off" })), &one),
            render(&Policy::default(), &BTreeMap::new()),
        ] {
            assert!(nothing.jump.is_none() && nothing.sets.is_empty() && nothing.chains.is_empty());
        }
    }

    #[test]
    fn an_account_has_a_mode_and_destinations_of_its_own() {
        let uids = BTreeMap::from([("a", 1001), ("b", 1002), ("c", 1003)]);
        let saved = policy(json!({
            "mode": "watch",
            "accounts": { "a": "off", "b": "block", "c": "watch", "gone": "block" },
            "allowed": [
                { "address": "203.0.113.7", "port": 3306, "account": "b" },
                { "address": "2001:db8::/32" },
                { "port": 22 },
                { "port": 23, "account": "gone" },
            ],
        }));
        let rules = render(&saved, &uids);
        let body = &rules.chains[rules.chains.find("chain outgoing {").unwrap()..];
        let lines: Vec<&str> = body.lines().map(str::trim).collect();
        assert_eq!(
            lines[4..10],
            [
                "meta skuid 1002 ip daddr 203.0.113.7 th dport 3306 return",
                "ip6 daddr 2001:db8::/32 return",
                "th dport 22 return",
                "meta skuid { 1001 } return",
                "meta skuid { 1002 } goto outgoing_refused",
                "goto outgoing_watched",
            ],
            "{body}"
        );
        for wrong in [
            json!({}),
            json!({ "port": 0 }),
            json!({ "address": "example.com" }),
        ] {
            let mut policy: Policy =
                serde_json::from_value(json!({ "mode": "watch", "allowed": [wrong] })).unwrap();
            assert!(policy.check().is_err());
        }
    }

    #[test]
    fn nothing_is_refused_before_a_day_of_the_watch() {
        let accounts = BTreeSet::from(["a", "b"]);
        let watch = Policy::default();
        let block = policy(json!({ "mode": "block" }));
        let one = policy(json!({ "mode": "watch", "accounts": { "a": "block" } }));
        let without = policy(json!({ "mode": "watch", "accounts": { "a": "off" } }));
        let mut record = Record::default();
        let watched = |record: &mut Record, policy: &Policy, minutes: u32| {
            (0..minutes).for_each(|_| _ = record.follow(policy, &accounts, true));
        };
        let may = |record: &Record, before: &Policy, next: &Policy| {
            check_ready(before, next, record, &accounts).is_ok()
        };
        watched(&mut record, &watch, WATCH_MINUTES - 1);
        // A minute in which the firewall is not loaded does not count.
        assert!(!record.follow(&watch, &accounts, false));
        assert!(!may(&record, &watch, &block) && !may(&record, &watch, &one));
        watched(&mut record, &watch, 1);
        assert!(may(&record, &watch, &block) && may(&record, &watch, &one));
        assert!(
            !record.follow(&watch, &accounts, true),
            "nothing more to count"
        );

        // An account that was off is not watched, whatever the server was: not by its own name,
        // not when it follows the server, and not after a short watch.
        watched(&mut record, &without, 1);
        assert!(!may(&record, &without, &one) && !may(&record, &without, &block));
        let rest = policy(json!({ "mode": "block", "accounts": { "a": "off" } }));
        assert!(may(&record, &without, &rest));
        assert!(!may(&record, &rest, &block));
        watched(&mut record, &watch, 1);
        assert!(!may(&record, &watch, &one) && !may(&record, &watch, &block));
        watched(&mut record, &watch, WATCH_MINUTES - 1);
        assert!(may(&record, &watch, &block));

        let off = policy(json!({ "mode": "off" }));
        watched(&mut record, &off, 1);
        assert!(!may(&record, &off, &block) && !may(&record, &watch, &one));
        let now = at("2026-12-31T12:00:00Z");
        assert_eq!(ready_at(record.minutes("b"), now), "2027-01-01T12:00:00Z");
        assert_eq!(ready_at(WATCH_MINUTES, now), "2026-12-31T12:00:00Z");
    }

    #[test]
    fn what_the_kernel_wrote_down_is_kept_by_account_and_destination() {
        // As nft 1.0.9 printed it.
        let listed = r#"{"nftables": [{"metainfo": {"version": "1.0.9"}}, {"set": {"family": "inet",
            "name": "xpo_watched_v4", "table": "xpanel", "type": ["uid", "ipv4_addr", "inet_proto", "inet_service"],
            "elem": [{"elem": {"val": {"concat": [1001, "192.0.2.9", 6, 22]}, "timeout": 300, "expires": 297,
            "counter": {"packets": 3, "bytes": 180}}},
            {"elem": {"val": {"concat": [4321, "192.0.2.9", 6, 22]}, "counter": {"packets": 1, "bytes": 60}}}]}}]}"#;
        let ids = BTreeMap::from([(1001, "a".to_owned())]);
        let mut record = Record::default();
        record.add(read_list(listed, false), &ids, at("2026-12-30T10:00:00Z"));
        record.add(read_list(listed, false), &ids, at("2026-12-30T10:01:00Z"));
        let [row] = record.rows.as_slice() else {
            panic!("{:?}", record.rows)
        };
        assert_eq!((row.hits, row.port, row.protocol.as_str()), (6, 22, "tcp"));
        assert!(row.first < row.last);
        record.add(Vec::new(), &ids, at("2027-02-01T10:00:00Z"));
        assert!(record.rows.is_empty());
        assert!(read_list("", true).is_empty());
    }
}
