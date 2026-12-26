//! SSH auto-ban: every minute the agent counts sshd authentication failures inside the policy
//! window and adds each address over the threshold to the firewall ban sets
//! (`xpanel_banned`/`xpanel_banned6`, which drop SSH and the panel ports) with an nftables
//! timeout of the ban length. Panel bans are kept in `ssh-autoban-bans.json` so a firewall
//! generation swap, which empties the sets, is healed on the next pass, and a manual unban
//! is not undone by the same failures. Addresses inside the xWHM panel-access allowlist are never
//! banned, and every firewall generation puts the running bans back right after `nft -f`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_os::validate::{
    CidrVal, IpAddrVal, cidr_contains, format_ip, is_loopback, parse_cidr, parse_ip,
};

pub const MAX_FAILURES: u32 = 500;
pub const MAX_WINDOW_MIN: u32 = 1440;
pub const MAX_BAN_MIN: u32 = 10080;
const MAX_BANS: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Policy {
    pub enabled: bool,
    pub failures: u32,
    pub window_min: u32,
    pub ban_min: u32,
}

pub const DEFAULT_POLICY: Policy = Policy {
    enabled: false,
    failures: 5,
    window_min: 10,
    ban_min: 60,
};

/// Only the four policy fields, each inside its bound.
pub fn parse_policy(value: &Value) -> Result<Policy> {
    let invalid = || {
        XpanelError::new(
            ErrorCode::Validation,
            format!(
                "policy takes enabled, failures (1-{MAX_FAILURES}), windowMin (1-{MAX_WINDOW_MIN}) and banMin (1-{MAX_BAN_MIN})"
            ),
        )
    };
    let obj = value.as_object().ok_or_else(invalid)?;
    if obj.len() != 4 {
        return Err(invalid());
    }
    let bounded = |key: &str, max: u32| {
        obj.get(key)
            .and_then(Value::as_u64)
            .filter(|n| (1..=u64::from(max)).contains(n))
            .map(|n| n as u32)
    };
    Ok(Policy {
        enabled: obj
            .get("enabled")
            .and_then(Value::as_bool)
            .ok_or_else(invalid)?,
        failures: bounded("failures", MAX_FAILURES).ok_or_else(invalid)?,
        window_min: bounded("windowMin", MAX_WINDOW_MIN).ok_or_else(invalid)?,
        ban_min: bounded("banMin", MAX_BAN_MIN).ok_or_else(invalid)?,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ban {
    pub address: String,
    /// Unix seconds.
    pub since: i64,
    pub until: i64,
    pub failures: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ledger {
    pub bans: Vec<Ban>,
    /// Manual unban time per address: failures before it no longer count.
    pub cutoffs: BTreeMap<String, i64>,
}

fn set_for(address: &str) -> Option<(&'static str, String)> {
    let ip = parse_ip(address)?;
    let canon = format_ip(ip);
    Some((
        if canon.contains(':') {
            "xpanel_banned6"
        } else {
            "xpanel_banned"
        },
        canon,
    ))
}

pub fn ban_argv(address: &str, seconds: i64) -> Option<Vec<String>> {
    let (set, ip) = set_for(address)?;
    Some(
        [
            "/usr/sbin/nft",
            "add",
            "element",
            "inet",
            "xpanel",
            set,
            &format!("{{ {ip} timeout {}s }}", seconds.max(1)),
        ]
        .map(str::to_owned)
        .to_vec(),
    )
}

pub fn unban_argv(address: &str) -> Option<Vec<String>> {
    let (set, ip) = set_for(address)?;
    Some(
        [
            "/usr/sbin/nft",
            "delete",
            "element",
            "inet",
            "xpanel",
            set,
            &format!("{{ {ip} }}"),
        ]
        .map(str::to_owned)
        .to_vec(),
    )
}

/// `nft add element` commands that put every running ban back with the seconds it has left,
/// one per family; run right after a firewall generation swap, which empties the sets.
pub fn restore_argvs(ledger: &Ledger, now: i64) -> Vec<Vec<String>> {
    let mut by_set = BTreeMap::<&'static str, Vec<String>>::new();
    for ban in ledger.bans.iter().filter(|b| b.until > now) {
        if let Some((set, ip)) = set_for(&ban.address) {
            by_set
                .entry(set)
                .or_default()
                .push(format!("{ip} timeout {}s", ban.until - now));
        }
    }
    by_set
        .into_iter()
        .map(|(set, elements)| {
            [
                "/usr/sbin/nft",
                "add",
                "element",
                "inet",
                "xpanel",
                set,
                &format!("{{ {} }}", elements.join(", ")),
            ]
            .map(str::to_owned)
            .to_vec()
        })
        .collect()
}

/// The restore commands for the saved policy and ledger under the state root; none while the
/// policy is off or a file is unreadable (the next pass then heals the sets within a minute).
pub fn restore_argvs_from_root(root: &std::path::Path, now: i64) -> Vec<Vec<String>> {
    let read = |name: &str| -> Option<Value> {
        let path = root.join("server/security-tools").join(name);
        serde_json::from_slice(&std::fs::read(path).ok()?).ok()
    };
    let enabled = read("ssh-autoban.json")
        .and_then(|v| parse_policy(&v).ok())
        .is_some_and(|p| p.enabled);
    let ledger: Option<Ledger> =
        read("ssh-autoban-bans.json").and_then(|v| serde_json::from_value(v).ok());
    match ledger {
        Some(ledger) if enabled => restore_argvs(&ledger, now),
        _ => Vec::new(),
    }
}

/// What the root sshd wrote inside the window; Debian names the unit `ssh`, EL `sshd`.
pub fn journal_argv(window_min: u32) -> Vec<String> {
    [
        "/usr/bin/journalctl",
        "-u",
        "ssh.service",
        "-u",
        "sshd.service",
        "--since",
        &format!("-{window_min}min"),
        "-o",
        "cat",
        "-q",
        "--no-pager",
        "_UID=0",
        "_COMM=sshd",
        "_COMM=sshd-session",
    ]
    .map(str::to_owned)
    .to_vec()
}

/// The address of each refused sign-in: the last one of its line, which is the connection's own.
fn refused_addresses(journal: &str) -> impl Iterator<Item = IpAddrVal> + '_ {
    static FORMS: OnceLock<Regex> = OnceLock::new();
    let forms = FORMS.get_or_init(|| {
        Regex::new(concat!(
            r"^(?:Failed (?:password|keyboard-interactive/pam) for .* from (\S+) port \d{1,5} ssh2",
            r"|Invalid user .* from (\S+) port \d{1,5}",
            r"|error: PAM: .* for .* from (\S+))$",
        ))
        .expect("static regex")
    });
    journal.lines().filter_map(|line| {
        let address = forms.captures(line)?.iter().skip(1).flatten().next()?;
        parse_ip(address.as_str())
    })
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Pass {
    /// Addresses to add to the ban sets now, with the seconds left.
    pub add: Vec<(String, i64)>,
    /// Addresses to remove from the ban sets (policy turned off).
    pub remove: Vec<String>,
    pub ledger: Ledger,
}

/// The xWHM panel-access CIDRs (`server/sec-panel-access.json`): the operator's own
/// networks, which auto-ban never bans. A missing or unreadable file allows nothing extra.
pub fn allowlist_from_panel_access(saved: Option<&Value>) -> Vec<CidrVal> {
    let policy = saved.map(|v| v.get("policy").unwrap_or(v));
    policy
        .and_then(|p| p.pointer("/listeners/xwhm"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|e| e.get("cidr").and_then(Value::as_str))
        .filter_map(parse_cidr)
        .collect()
}

/// One enforcement pass, without side effects: what to ban, re-add or remove, and the next ledger.
pub fn plan(
    policy: &Policy,
    journal: &str,
    live: &BTreeSet<String>,
    ledger: &Ledger,
    allowlist: &[CidrVal],
    now: i64,
) -> Pass {
    let window_start = now - i64::from(policy.window_min) * 60;
    let mut next = Ledger {
        bans: ledger
            .bans
            .iter()
            .filter(|b| b.until > now)
            .cloned()
            .collect(),
        cutoffs: ledger
            .cutoffs
            .iter()
            .filter(|(_, at)| **at > now - i64::from(MAX_WINDOW_MIN) * 60)
            .map(|(k, v)| (k.clone(), *v))
            .collect(),
    };
    if !policy.enabled {
        let remove = next
            .bans
            .iter()
            .map(|b| b.address.clone())
            .filter(|a| live.contains(a))
            .collect();
        next.bans.clear();
        return Pass {
            add: Vec::new(),
            remove,
            ledger: next,
        };
    }
    // A generation swap empties the sets: put back every panel ban still running.
    let mut add: Vec<(String, i64)> = next
        .bans
        .iter()
        .filter(|b| !live.contains(&b.address))
        .map(|b| (b.address.clone(), b.until - now))
        .collect();
    let mut counts = BTreeMap::<String, usize>::new();
    for ip in refused_addresses(journal) {
        let address = format_ip(ip);
        if is_loopback(ip)
            || allowlist.iter().any(|c| cidr_contains(*c, ip))
            || next
                .cutoffs
                .get(&address)
                .is_some_and(|at| *at > window_start)
        {
            continue;
        }
        *counts.entry(address).or_insert(0) += 1;
    }
    let ban_secs = i64::from(policy.ban_min) * 60;
    for (address, failures) in counts {
        if failures < policy.failures as usize
            || live.contains(&address)
            || next.bans.iter().any(|b| b.address == address)
            || next.bans.len() >= MAX_BANS
        {
            continue;
        }
        add.push((address.clone(), ban_secs));
        next.bans.push(Ban {
            address,
            since: now,
            until: now + ban_secs,
            failures,
        });
    }
    Pass {
        add,
        remove: Vec::new(),
        ledger: next,
    }
}

/// The next ledger after the host refused to remove `address` from the ban sets: its ban stays
/// recorded, so the intrusion page still lists it and the next pass removes it again.
pub fn keep_unremoved(next: &mut Ledger, before: &Ledger, address: &str) {
    if let Some(ban) = before.bans.iter().find(|b| b.address == address) {
        next.bans.push(ban.clone());
    }
}

/// Forgets a panel ban and stops its old failures from banning the address again.
pub fn record_unban(ledger: &mut Ledger, address: &str, now: i64) {
    if let Some((_, canon)) = set_for(address) {
        ledger.bans.retain(|b| b.address != canon);
        ledger.cutoffs.insert(canon, now);
    }
}

fn iso(secs: i64) -> String {
    time::OffsetDateTime::from_unix_timestamp(secs)
        .ok()
        .and_then(|t| {
            t.format(&time::format_description::well_known::Rfc3339)
                .ok()
        })
        .unwrap_or_default()
}

/// The panel bans as the intrusion page lists them.
pub fn ban_entries(ledger: &Ledger, policy: &Policy) -> Vec<Value> {
    ledger
        .bans
        .iter()
        .map(|b| {
            json!({
                "address": b.address,
                "since": iso(b.since),
                "until": iso(b.until),
                "reason": format!("ssh-autoban ({} failures / {}m)", policy.failures, policy.window_min),
                "jail": "xpanel",
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = "Failed password for root from 203.0.113.9 port 4022 ssh2\n\
Failed password for root from 203.0.113.9 port 4023 ssh2\n\
Invalid user admin from 203.0.113.9 port 4024\n\
Failed password for root from 127.0.0.1 port 1 ssh2\n\
Failed password for root from 127.0.0.1 port 2 ssh2\n\
Failed password for root from 127.0.0.1 port 3 ssh2\n\
Failed password for bob from 2001:db8::7 port 9 ssh2\n";

    fn policy(enabled: bool) -> Policy {
        Policy {
            enabled,
            failures: 3,
            window_min: 10,
            ban_min: 60,
        }
    }

    #[test]
    fn addresses_over_the_threshold_are_banned_with_the_ban_length() {
        let pass = plan(
            &policy(true),
            LOG,
            &BTreeSet::new(),
            &Ledger::default(),
            &[],
            1_000_000,
        );
        assert_eq!(pass.add, vec![("203.0.113.9".to_owned(), 3600)]);
        assert_eq!(pass.ledger.bans[0].until, 1_003_600);
        assert_eq!(
            ban_argv("203.0.113.9", 3600).unwrap(),
            [
                "/usr/sbin/nft",
                "add",
                "element",
                "inet",
                "xpanel",
                "xpanel_banned",
                "{ 203.0.113.9 timeout 3600s }"
            ]
        );
        assert_eq!(unban_argv("2001:db8::7").unwrap()[5], "xpanel_banned6");
        assert!(ban_argv("203.0.113.9 } ; flush", 1).is_none());

        // Already in the live set: nothing to add. After a swap empties the set: put back.
        let live = BTreeSet::from(["203.0.113.9".to_owned()]);
        assert!(
            plan(&policy(true), LOG, &live, &pass.ledger, &[], 1_000_060)
                .add
                .is_empty()
        );
        let healed = plan(
            &policy(true),
            "",
            &BTreeSet::new(),
            &pass.ledger,
            &[],
            1_000_600,
        );
        assert_eq!(healed.add, vec![("203.0.113.9".to_owned(), 3000)]);
        // Expired bans drop out of the ledger.
        assert!(
            plan(
                &policy(true),
                "",
                &BTreeSet::new(),
                &pass.ledger,
                &[],
                1_003_600
            )
            .ledger
            .bans
            .is_empty()
        );
    }

    #[test]
    fn a_refused_sign_in_counts_to_the_address_of_its_connection() {
        let read = |line: &str| refused_addresses(line).map(format_ip).collect::<Vec<_>>();
        for (name, connection) in [
            ("root", "203.0.113.9"),
            ("invalid user a from 198.51.100.7", "203.0.113.9"),
            (
                "invalid user a from 198.51.100.7 port 22 ssh2",
                "2001:db8::7",
            ),
        ] {
            let name = format!("{name} from {connection}");
            for line in [
                format!("Failed password for {name} port 4022 ssh2"),
                format!("Failed keyboard-interactive/pam for {name} port 4022 ssh2"),
                format!("Invalid user {name} port 4022"),
                format!("error: PAM: Authentication failure for {name}"),
            ] {
                assert_eq!(read(&line), [connection], "{line}");
            }
        }
        for other in [
            "Accepted password for root from 203.0.113.9 port 4022 ssh2",
            "Connection closed by invalid user Failed password from 203.0.113.9 port 1 [preauth]",
            "Invalid user a from 198.51.100.7 from host.example.test port 4022",
        ] {
            assert!(read(other).is_empty(), "{other}");
        }
    }

    #[test]
    fn a_manual_unban_and_turning_the_policy_off_lift_panel_bans() {
        let mut ledger = plan(
            &policy(true),
            LOG,
            &BTreeSet::new(),
            &Ledger::default(),
            &[],
            1_000_000,
        )
        .ledger;
        let live = BTreeSet::from(["203.0.113.9".to_owned()]);
        let off = plan(&policy(false), LOG, &live, &ledger, &[], 1_000_060);
        assert_eq!(off.remove, vec!["203.0.113.9".to_owned()]);
        assert!(off.add.is_empty() && off.ledger.bans.is_empty());

        // The host refused the removal: the ban stays recorded and the next pass retries it.
        let mut refused = off.ledger.clone();
        keep_unremoved(&mut refused, &ledger, "203.0.113.9");
        assert_eq!(refused.bans, ledger.bans);
        let retry = plan(&policy(false), "", &live, &refused, &[], 1_000_120);
        assert_eq!(retry.remove, vec!["203.0.113.9".to_owned()]);

        record_unban(&mut ledger, "203.0.113.9", 1_000_100);
        assert!(ledger.bans.is_empty());
        assert!(
            plan(
                &policy(true),
                LOG,
                &BTreeSet::new(),
                &ledger,
                &[],
                1_000_120
            )
            .add
            .is_empty()
        );
    }

    #[test]
    fn allowlisted_addresses_over_the_threshold_are_never_banned() {
        let saved = json!({ "version": 1, "policy": { "listeners": {
            "xpanel": [], "xmail": [],
            "xwhm": [{ "cidr": "203.0.113.0/24", "note": "office" }, { "cidr": "2001:db8::/32", "note": "" }],
        } } });
        let allow = allowlist_from_panel_access(Some(&saved));
        assert_eq!(allow.len(), 2);
        let mut p = policy(true);
        p.failures = 1;
        let pass = plan(
            &p,
            LOG,
            &BTreeSet::new(),
            &Ledger::default(),
            &allow,
            1_000_000,
        );
        assert!(
            pass.add.is_empty() && pass.ledger.bans.is_empty(),
            "{pass:?}"
        );
        assert!(allowlist_from_panel_access(None).is_empty());
    }

    #[test]
    fn running_bans_are_restored_with_the_time_they_have_left() {
        let ledger = Ledger {
            bans: vec![
                Ban {
                    address: "203.0.113.9".into(),
                    since: 0,
                    until: 1_000_600,
                    failures: 5,
                },
                Ban {
                    address: "198.51.100.2".into(),
                    since: 0,
                    until: 1_000_060,
                    failures: 5,
                },
                Ban {
                    address: "2001:db8::7".into(),
                    since: 0,
                    until: 1_003_600,
                    failures: 5,
                },
                Ban {
                    address: "192.0.2.1".into(),
                    since: 0,
                    until: 999_000,
                    failures: 5,
                },
            ],
            cutoffs: BTreeMap::new(),
        };
        let argvs = restore_argvs(&ledger, 1_000_000);
        assert_eq!(argvs.len(), 2);
        assert_eq!(argvs[0][5], "xpanel_banned");
        assert_eq!(
            argvs[0][6],
            "{ 203.0.113.9 timeout 600s, 198.51.100.2 timeout 60s }"
        );
        assert_eq!(argvs[1][5], "xpanel_banned6");
        assert_eq!(argvs[1][6], "{ 2001:db8::7 timeout 3600s }");
        assert!(restore_argvs(&Ledger::default(), 0).is_empty());
    }

    #[test]
    fn the_policy_is_bounded() {
        let ok = json!({ "enabled": true, "failures": 5, "windowMin": 10, "banMin": 60 });
        assert!(parse_policy(&ok).unwrap().enabled);
        for bad in [
            json!({ "enabled": true, "failures": 0, "windowMin": 10, "banMin": 60 }),
            json!({ "enabled": true, "failures": 5, "windowMin": 1441, "banMin": 60 }),
            json!({ "enabled": "yes", "failures": 5, "windowMin": 10, "banMin": 60 }),
            json!({ "enabled": true, "failures": 5, "windowMin": 10, "banMin": 60, "x": 1 }),
        ] {
            assert!(parse_policy(&bad).is_err(), "{bad}");
        }
    }
}
