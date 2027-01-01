//! Whether a domain that an account adds is its own. A name is proven when it is below a domain
//! the account already has, when it already leads to this server, or by a TXT record that only
//! the holder of its zone can write. The server administrator adds any name.
//!
//! A name often leads here long after its account gave it up. While another account had it within
//! the last year, only the TXT record proves it.
//!
//! It begins by writing down what an account added without a proof; the administrator then
//! decides whether a proof is needed.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::routing::MethodFilter;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::{Duration, OffsetDateTime};
use xpanel_core::Result;
use xpanel_os::validate::validate_domain_name;

use crate::crypto_util::sha256_hex;
use crate::host_call::{self as call, HostCall, invalid, revision, save, saved};
use crate::network_tools::{dig_argv, parse_dig};
use crate::outgoing::Mode;
use crate::ports::StateSnapshot;
use crate::routes::AgentAppState;
use crate::schedulers::iso;
use crate::state_store::{atomic_write_json, read_json_if_exists};

const FILE: &str = "security-tools/domain-proof.json";
const RECORD: &str = "/var/lib/xpanel/svc/domain-proof.json";
const LABEL: &str = "_xpanel-proof";
const KEEP: usize = 300;
/// How long a name is remembered as one another account had.
const REMEMBER: Duration = Duration::days(365);

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Policy {
    /// `block` refuses a name without a proof.
    mode: Mode,
}

/// A name an account asked for without a proof.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Unproven {
    name: String,
    /// The id of the account.
    account: String,
    at: String,
    /// It was added all the same, as nothing was refused yet.
    added: bool,
}

/// The account that has or had a name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Holder {
    account: String,
    /// When the name was first found gone from the account.
    left: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Record {
    /// Makes the value of a record impossible to guess from the outside.
    key: String,
    unproven: Vec<Unproven>,
    /// Kept while the proof is not off.
    held: BTreeMap<String, Holder>,
}

static RECORD_LOCK: Mutex<()> = Mutex::new(());

impl Record {
    /// The record with a key, made when there is none yet.
    fn open() -> Result<Self> {
        let mut record: Self = read_json_if_exists(Path::new(RECORD))?.unwrap_or_default();
        if record.key.is_empty() {
            record.key = format!("{}{}", uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
            record.write()?;
        }
        Ok(record)
    }

    fn write(&self) -> Result<()> {
        atomic_write_json(Path::new(RECORD), self, 0o600)
    }

    /// What the record of `name` holds when `account` asks: another account needs another one.
    fn value(&self, account: &str, name: &str) -> String {
        let digest = sha256_hex(format!("{}\n{account}\n{name}", self.key).as_bytes());
        format!("xpanel-proof={}", &digest[..40])
    }

    /// Follows who has which name now.
    fn follow(&mut self, snapshot: &StateSnapshot, now: OffsetDateTime) {
        let mut before = std::mem::take(&mut self.held);
        for d in &snapshot.domains {
            before.remove(&d.name);
            let holder = Holder {
                account: d.account_id.clone(),
                left: None,
            };
            self.held.insert(d.name.clone(), holder);
        }
        let forgotten = iso(now - REMEMBER);
        for (name, mut holder) in before {
            let left = holder.left.get_or_insert_with(|| iso(now));
            if *left > forgotten {
                self.held.insert(name, holder);
            }
        }
    }

    /// Whether another account has or had `name`, a name above it or one below it.
    fn was_of_another(&self, account: &str, name: &str) -> bool {
        let below = |name: &str, of: &str| {
            let rest = name.strip_suffix(of);
            rest.is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
        };
        self.held
            .iter()
            .filter(|(_, holder)| holder.account != account)
            .any(|(held, _)| below(name, held) || below(held, name))
    }

    fn note(&mut self, name: &str, account: &str, added: bool, now: OffsetDateTime) {
        self.unproven
            .retain(|u| u.name != name || u.account != account);
        self.unproven.insert(
            0,
            Unproven {
                name: name.to_owned(),
                account: account.to_owned(),
                at: iso(now),
                added,
            },
        );
        self.unproven.truncate(KEEP);
    }
}

/// The records of one type of a name; none when nobody answers.
async fn records(state: &AgentAppState, name: &str, rtype: &str) -> Vec<String> {
    let answer = state.executor.run_command(&dig_argv(name, rtype)).await;
    let Ok(answer) = answer else {
        return Vec::new();
    };
    let parsed = parse_dig(answer.code, &answer.stdout, rtype);
    serde_json::from_value(parsed["records"].clone()).unwrap_or_default()
}

fn is_below_own(snapshot: &StateSnapshot, account: &str, name: &str) -> bool {
    snapshot
        .domains
        .iter()
        .filter(|d| d.account_id == account)
        .any(|d| name.strip_suffix(&d.name).is_some_and(|l| l.ends_with('.')))
}

/// Whether an address the world reaches this server at is among `found`.
fn leads_here(snapshot: &StateSnapshot, found: &[String]) -> bool {
    snapshot.ip_pool.iter().any(|ip| {
        let public = ip.public_address.as_ref().unwrap_or(&ip.address);
        found.contains(public)
    })
}

/// How a name is proven: `own`, `address` or `record`.
async fn proof(
    state: &AgentAppState,
    snapshot: &StateSnapshot,
    account: &str,
    name: &str,
    value: &str,
    was_of_another: bool,
) -> Option<&'static str> {
    if is_below_own(snapshot, account, name) {
        return Some("own");
    }
    let label = format!("{LABEL}.{name}");
    let (a, aaaa, txt) = tokio::join!(
        records(state, name, "A"),
        records(state, name, "AAAA"),
        records(state, &label, "TXT")
    );
    if !was_of_another && (leads_here(snapshot, &a) || leads_here(snapshot, &aaaa)) {
        return Some("address");
    }
    txt.iter().any(|t| t.trim() == value).then_some("record")
}

/// Asked before a domain is added: whether it may be, and by which record it can be proven.
async fn check(op: HostCall) -> Result<Value> {
    let text = |key: &str| op.body[key].as_str().unwrap_or_default();
    let account = text("account");
    let snapshot = op.assert_account(account, "domain-proof.check").await?;
    let name = validate_domain_name(text("name"))?;
    let policy: Policy = saved(&op.state, FILE)?.unwrap_or_default();
    if policy.mode == Mode::Off {
        return Ok(json!({ "allowed": true }));
    }
    let (value, was_of_another) = {
        let _guard = RECORD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut record = Record::open()?;
        record.follow(&snapshot, OffsetDateTime::now_utc());
        (
            record.value(account, &name),
            record.was_of_another(account, &name),
        )
    };
    let proven = proof(&op.state, &snapshot, account, &name, &value, was_of_another).await;
    let allowed = proven.is_some() || policy.mode == Mode::Watch;
    if proven.is_none() {
        let _guard = RECORD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut record = Record::open()?;
        record.note(&name, account, allowed, OffsetDateTime::now_utc());
        record.write()?;
    }
    Ok(json!({
        "allowed": allowed,
        "proven": proven,
        "record": { "name": format!("{LABEL}.{name}"), "type": "TXT", "value": value },
    }))
}

/// Writes down who has which name, as long as a proof is asked for.
pub(crate) fn note_holders(state: &AgentAppState) -> Result<()> {
    let policy: Policy = saved(state, FILE)?.unwrap_or_default();
    if policy.mode == Mode::Off {
        return Ok(());
    }
    let snapshot = state.store.read_snapshot()?;
    let _guard = RECORD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut record = Record::open()?;
    let before = record.held.clone();
    record.follow(&snapshot, OffsetDateTime::now_utc());
    if record.held == before {
        return Ok(());
    }
    record.write()
}

async fn view(op: HostCall) -> Result<Value> {
    let policy: Policy = saved(&op.state, FILE)?.unwrap_or_default();
    let record: Record = read_json_if_exists(Path::new(RECORD))?.unwrap_or_default();
    let snapshot = op.state.store.read_snapshot()?;
    let unproven: Vec<Value> = record
        .unproven
        .iter()
        .map(|u| {
            let account = snapshot.accounts.iter().find(|a| a.account.id == u.account);
            json!({ "name": u.name, "at": u.at, "added": u.added,
                "account": account.map(|a| &a.account.username) })
        })
        .collect();
    Ok(json!({ "revision": revision(&policy), "policy": policy, "unproven": unproven }))
}

async fn update(op: HostCall) -> Result<Value> {
    let previous: Policy = saved(&op.state, FILE)?.unwrap_or_default();
    let next: Policy = op.policy(&previous)?;
    if next.mode == Mode::Block && !Path::new("/usr/bin/dig").exists() {
        return Err(invalid(
            "dig_missing",
            "dig is not installed on this server, so no proof could be read",
        ));
    }
    save(&op.state, FILE, &next)?;
    note_holders(&op.state)?;
    view(op).await
}

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    const BASE: &str = "/host/security-tools/domain-proof";
    Router::new()
        .route(BASE, call::get(view).merge(call::put(update)))
        .route(
            "/host/domain-proof/check",
            call::of_account(MethodFilter::POST, check),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::IpPoolEntry;

    #[test]
    fn a_value_belongs_to_one_account_and_one_name() {
        let record = Record {
            key: "k".to_owned(),
            ..Default::default()
        };
        let value = record.value("a1", "example.com");
        assert_eq!(value, record.value("a1", "example.com"));
        assert_ne!(value, record.value("a2", "example.com"));
        assert_ne!(value, record.value("a1", "example.org"));
        assert!(value.starts_with("xpanel-proof=") && value.len() == 53);
    }

    #[test]
    fn a_name_asked_for_again_stands_once_and_first() {
        let mut record = Record::default();
        let now = OffsetDateTime::UNIX_EPOCH;
        record.note("a.example", "a1", false, now);
        record.note("b.example", "a1", true, now);
        record.note("a.example", "a1", true, now);
        let names: Vec<_> = record.unproven.iter().map(|u| u.name.as_str()).collect();
        assert_eq!(names, ["a.example", "b.example"]);
        assert!(record.unproven[0].added);
    }

    #[test]
    fn a_name_another_account_had_needs_the_record() {
        let having = |names: &[(&str, &str)]| StateSnapshot {
            domains: names
                .iter()
                .map(|(name, account)| {
                    let mut d = crate::staging::tests::domain("d", name, "addon", "public_html");
                    d.account_id = (*account).to_owned();
                    d
                })
                .collect(),
            ..Default::default()
        };
        let start = OffsetDateTime::UNIX_EPOCH;
        let mut record = Record::default();
        record.follow(
            &having(&[("shop.example", "a1"), ("b.example", "a2")]),
            start,
        );
        record.follow(&having(&[("b.example", "a2")]), start + Duration::days(1));
        for name in ["shop.example", "www.shop.example", "b.example"] {
            assert!(record.was_of_another("a3", name), "{name}");
        }
        assert!(!record.was_of_another("a1", "shop.example"));
        assert!(!record.was_of_another("a3", "myshop.example"));
        // Another account cannot take what is above a name either.
        record.follow(
            &having(&[("en.blog.example", "a1")]),
            start + Duration::days(2),
        );
        assert!(record.was_of_another("a3", "blog.example"));
        record.follow(
            &having(&[("en.blog.example", "a1")]),
            start + Duration::days(367),
        );
        assert!(!record.was_of_another("a3", "shop.example"));
        assert!(record.was_of_another("a3", "blog.example"));
    }

    #[test]
    fn an_address_counts_as_the_world_sees_it() {
        let entry = |address: &str, public: Option<&str>| -> IpPoolEntry {
            let entry = json!({ "address": address, "version": 4, "publicAddress": public });
            serde_json::from_value(entry).unwrap()
        };
        let snapshot = StateSnapshot {
            ip_pool: vec![
                entry("10.0.0.5", Some("192.0.2.5")),
                entry("192.0.2.9", None),
            ],
            ..Default::default()
        };
        let here = |found: &str| leads_here(&snapshot, &[found.to_owned()]);
        assert!(here("192.0.2.5") && here("192.0.2.9"));
        assert!(!here("10.0.0.5") && !here("192.0.2.7"));
    }
}
