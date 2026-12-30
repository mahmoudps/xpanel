//! SSH auto-ban: every minute the agent counts sshd authentication failures inside the policy
//! window, with those of the mail services when the policy says so, and adds each address over the
//! threshold to the firewall ban sets (`xpanel_banned`/`xpanel_banned6`, which drop SSH, the panel
//! ports and the ports mail programs sign in at) with an nftables timeout of the ban length. Panel bans are kept in `ssh-autoban-bans.json` so a firewall
//! generation swap, which empties the sets, is healed on the next pass, and a manual unban
//! is not undone by the same failures. Addresses inside the xWHM panel-access allowlist are never
//! banned, and every firewall generation puts the running bans back right after `nft -f`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_os::validate::{
    CidrVal, IpAddrVal, cidr_contains, format_ip, is_loopback, parse_cidr, parse_ip,
};

use crate::journal::{End, Journal};
use crate::traffic_limits::HAND_SETS;

pub const MAX_FAILURES: u32 = 500;
pub const MAX_WINDOW_MIN: u32 = 1440;
pub const MAX_BAN_MIN: u32 = 10080;
const MAX_BANS: usize = 1000;
/// What one pass, each minute, may spend on the journal.
pub const PASS_TIME: Duration = Duration::from_secs(5);
/// The most addresses one pass counts: a few megabytes.
const MAX_ADDRESSES: usize = 50_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Policy {
    pub enabled: bool,
    pub failures: u32,
    pub window_min: u32,
    pub ban_min: u32,
    /// Whether refused mail sign-ins count too. An office behind one address can hold a phone with
    /// an old password, so an administrator chooses it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mail_sign_ins: bool,
}

pub const DEFAULT_POLICY: Policy = Policy {
    enabled: false,
    failures: 5,
    window_min: 10,
    ban_min: 60,
    mail_sign_ins: false,
};

/// The ports mail programs sign in at: POP3, IMAP, submission and ManageSieve.
pub const MAIL_PORTS: [u16; 7] = [110, 143, 465, 587, 993, 995, 4190];

/// Only the policy fields, each inside its bound; `mailSignIns` may be left out.
pub fn parse_policy(value: &Value) -> Result<Policy> {
    let invalid = || {
        XpanelError::new(
            ErrorCode::Validation,
            format!(
                "policy takes enabled, failures (1-{MAX_FAILURES}), windowMin (1-{MAX_WINDOW_MIN}), banMin (1-{MAX_BAN_MIN}) and mailSignIns"
            ),
        )
    };
    let obj = value.as_object().ok_or_else(invalid)?;
    let mail = obj
        .get("mailSignIns")
        .map(|v| v.as_bool().ok_or_else(invalid));
    let mail = mail.transpose()?;
    if obj.len() != 4 + usize::from(mail.is_some()) {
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
        mail_sign_ins: mail.unwrap_or(false),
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
    /// What an administrator blocked for a while, on every port and whatever the guard is set to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub by_hand: Vec<Ban>,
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

/// The set of a block by hand and its element: an IPv6 address stands for its /64.
fn hand_set_for(address: &str) -> (&'static str, &str) {
    let index = usize::from(address.contains(':'));
    (
        HAND_SETS[index],
        address.strip_suffix("/64").unwrap_or(address),
    )
}

/// Puts a block by hand, named as the ledger names it, into its set or takes it out.
pub fn hand_argv(verb: &str, address: &str, seconds: Option<i64>) -> Vec<String> {
    let (set, element) = hand_set_for(address);
    let ends = seconds.map_or(String::new(), |s| format!(" timeout {}s", s.max(1)));
    let element = format!("{{ {element}{ends} }}");
    [
        "/usr/sbin/nft",
        verb,
        "element",
        "inet",
        "xpanel",
        set,
        &element,
    ]
    .map(str::to_owned)
    .to_vec()
}

/// `nft add element` commands that put every running ban back with the seconds it has left,
/// one per set; run right after a firewall generation swap, which empties the sets.
pub fn restore_argvs(ledger: &Ledger, now: i64) -> Vec<Vec<String>> {
    let mut by_set = BTreeMap::<&'static str, Vec<String>>::new();
    let bans = ledger
        .bans
        .iter()
        .filter_map(|b| Some((b, set_for(&b.address)?)));
    let by_hand = ledger.by_hand.iter().map(|b| {
        let (set, ip) = hand_set_for(&b.address);
        (b, (set, ip.to_owned()))
    });
    for (ban, (set, ip)) in bans.chain(by_hand).filter(|(b, _)| b.until > now) {
        by_set
            .entry(set)
            .or_default()
            .push(format!("{ip} timeout {}s", ban.until - now));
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

/// The restore commands for the saved policy and ledger under the state root. While the policy is
/// off only what an administrator blocked comes back; an unreadable file gives none, and the next
/// pass heals the sets within a minute.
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
    let mut ledger = ledger.unwrap_or_default();
    if !enabled {
        ledger.bans.clear();
    }
    restore_argvs(&ledger, now)
}

/// What picks the lines of the root sshd: an account's own program can take the name `sshd`, and not the unit or root.
/// OpenSSH 9.8 and later sign in from `sshd-session`; Debian names the unit `ssh`, EL `sshd`. A server whose socket
/// starts one sshd for each connection names it `ssh@...`, which only its slice picks.
pub(crate) const SSHD_LINES: [&str; 11] = [
    "_SYSTEMD_UNIT=ssh.service",
    "_SYSTEMD_UNIT=sshd.service",
    "_UID=0",
    "_COMM=sshd",
    "_COMM=sshd-session",
    "+",
    "_SYSTEMD_SLICE=system-ssh.slice",
    "_SYSTEMD_SLICE=system-sshd.slice",
    "_UID=0",
    "_COMM=sshd",
    "_COMM=sshd-session",
];

/// What the root sshd wrote inside the window, and with `mail` what Dovecot's log process and the
/// SMTP servers of Postfix wrote; Debian names their unit `postfix@-`, EL `postfix`.
fn journal_args(window_min: u32, mail: bool) -> Vec<String> {
    let since = format!("-{window_min}min");
    let mut args = vec!["--reverse", "--since", &since];
    args.extend(["-o", "short-unix", "-q", "--no-pager"]);
    args.extend(SSHD_LINES);
    if mail {
        args.extend(["+", "_SYSTEMD_UNIT=dovecot.service", "_UID=0", "_COMM=log"]);
        args.extend(["+", "_SYSTEMD_UNIT=postfix.service"]);
        args.extend(["_SYSTEMD_UNIT=postfix@-.service", "_COMM=smtpd"]);
    }
    args.into_iter().map(str::to_owned).collect()
}

/// The address of a refused sign-in and how many it was: the last address of its message, which is
/// the connection's own. Dovecot writes one line for all tries of a connection.
fn refused(message: &str) -> Option<(IpAddrVal, usize)> {
    static FORMS: OnceLock<Regex> = OnceLock::new();
    let forms = FORMS.get_or_init(|| {
        Regex::new(concat!(
            r"^(?:Failed (?:password|keyboard-interactive/pam) for .* from (\S+) port \d{1,5} ssh2",
            r"|Invalid user .* from (\S+) port \d{1,5}",
            r"|error: PAM: .* for .* from (\S+)",
            r"|warning: [^\[\]]+\[([^\]]+)\]: SASL \S+ authentication failed:.*",
            r"|(?:imap|pop3|submission|managesieve)-login: .*?",
            r"\(auth failed, (?<times>\d{1,4}) attempts .* rip=([^,\s]+), lip=.*)$",
        ))
        .expect("static regex")
    });
    // Postfix could not ask: that says nothing of the password.
    if message.contains("Connection lost to authentication server")
        || message.contains("Temporary authentication failure")
    {
        return None;
    }
    let found = forms.captures(message)?;
    let times = found.name("times");
    let address = found.iter().skip(1).flatten().last()?;
    let times = times.map_or(Some(1), |n| n.as_str().parse().ok())?;
    Some((parse_ip(address.as_str())?, times))
}

/// The refusals of one address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refused {
    pub times: usize,
    /// Unix seconds of the newest one.
    pub last: i64,
}

pub type Refusals = BTreeMap<String, Refused>;

/// One line of the journal: its time, the host, the process and the message.
fn count(refusals: &mut Refusals, line: &str) {
    let Some((head, message)) = line.split_once("]: ") else {
        return;
    };
    let at = head.split_once('.').and_then(|(at, _)| at.parse().ok());
    let found = refused(message).map(|(address, times)| (format_ip(address), times));
    if let (Some(at), Some((address, times))) = (at, found)
        && (refusals.len() < MAX_ADDRESSES || refusals.contains_key(&address))
    {
        let refused = refusals
            .entry(address)
            .or_insert(Refused { times: 0, last: at });
        refused.times += times;
        refused.last = refused.last.max(at);
    }
}

/// The refusals inside the window, and whether the journal could be read. The newest lines come
/// first: when there are more than `time` is enough for, the addresses that try now are counted
/// and the oldest part of the window is not.
pub async fn read_refusals(
    journal: &Journal<'_>,
    policy: &Policy,
    time: Duration,
) -> (Refusals, bool) {
    let deadline = Instant::now() + time;
    let mut refusals = Refusals::new();
    let mut take = |line: &str| {
        count(&mut refusals, line);
        Instant::now() < deadline
    };
    let args = journal_args(policy.window_min, policy.mail_sign_ins);
    let end = journal.each(args, &mut take).await;
    (refusals, !matches!(end, End::Failed(_)))
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Pass {
    /// Addresses to add to the ban sets now, with the seconds left.
    pub add: Vec<(String, i64)>,
    /// Addresses to remove from the ban sets (policy turned off, or a full list).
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
    refusals: &Refusals,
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
        by_hand: ledger
            .by_hand
            .iter()
            .filter(|b| b.until > now)
            .cloned()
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
    let allowed = |address: &str| {
        parse_ip(address).is_some_and(|ip| allowlist.iter().any(|c| cidr_contains(*c, ip)))
    };
    // An address that is allowed by now is let in again.
    let mut remove: Vec<String> = Vec::new();
    next.bans.retain(|ban| {
        let keep = !allowed(&ban.address);
        if !keep && live.contains(&ban.address) {
            remove.push(ban.address.clone());
        }
        keep
    });
    // A generation swap empties the sets: put back every panel ban still running.
    let mut add: Vec<(String, i64)> = next
        .bans
        .iter()
        .filter(|b| !live.contains(&b.address))
        .map(|b| (b.address.clone(), b.until - now))
        .collect();
    let ban_secs = i64::from(policy.ban_min) * 60;
    let mut over: Vec<(&String, &Refused)> = refusals
        .iter()
        .filter(|(address, refused)| {
            refused.times >= policy.failures as usize
                && !live.contains(*address)
                && !next.bans.iter().any(|b| b.address == **address)
                && next
                    .cutoffs
                    .get(*address)
                    .is_none_or(|at| *at <= window_start)
                && parse_ip(address).is_some_and(|ip| !is_loopback(ip))
                && !allowed(address)
        })
        .collect();
    over.sort_by_key(|(_, refused)| std::cmp::Reverse(refused.last));
    for (address, refused) in over {
        // In a full list an address that tried after the oldest ban began takes its place: many
        // addresses must not keep the list closed for the next one. Of the bans of one pass the
        // last is the address refused longest ago.
        if next.bans.len() >= MAX_BANS
            && let Some(oldest) = (0..next.bans.len())
                .rev()
                .min_by_key(|&n| next.bans[n].since)
        {
            if next.bans[oldest].since >= refused.last {
                break;
            }
            let ban = next.bans.remove(oldest);
            if live.contains(&ban.address) {
                remove.push(ban.address);
            } else {
                add.retain(|(address, _)| *address != ban.address);
            }
        }
        add.push((address.clone(), ban_secs));
        next.bans.push(Ban {
            address: address.clone(),
            since: now,
            until: now + ban_secs,
            failures: refused.times,
        });
    }
    Pass {
        add,
        remove,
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

/// Writes down a block an administrator asked for. It takes the place of an earlier one.
pub fn record_block(ledger: &mut Ledger, address: &str, now: i64, seconds: i64) -> Result<()> {
    ledger
        .by_hand
        .retain(|b| b.address != address && b.until > now);
    if ledger.by_hand.len() >= MAX_BANS {
        return Err(XpanelError::new(
            ErrorCode::Validation,
            format!("at most {MAX_BANS} addresses can be blocked for a while"),
        ));
    }
    ledger.by_hand.push(Ban {
        address: address.to_owned(),
        since: now,
        until: now + seconds,
        failures: 0,
    });
    Ok(())
}

/// Forgets a panel ban and stops its old failures from banning the address again. The intrusion
/// page and the list of blocks write the same address with and without its length.
pub fn record_unban(ledger: &mut Ledger, address: &str, now: i64) {
    ledger.by_hand.retain(|b| b.address != address);
    let host = address
        .strip_suffix("/32")
        .or_else(|| address.strip_suffix("/128"))
        .unwrap_or(address);
    if let Some((_, canon)) = set_for(host) {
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

    fn refusals(log: &str) -> Refusals {
        let mut refusals = Refusals::new();
        log.lines()
            .for_each(|line| count(&mut refusals, &format!("999990.123456 mx sshd[7]: {line}")));
        refusals
    }

    #[tokio::test]
    async fn an_address_that_tries_now_is_counted_behind_any_number_of_other_lines() {
        let dir = crate::test_dir::TestDir::new("xpanel-ssh-guard");
        let executor = crate::executor::LinuxHostExecutor::default();
        let file = dir.join("journal");
        let journal = Journal::of_file(&executor, &file);
        let refused = |ip: &str, n: usize| {
            format!(
                "999990.123456 mx sshd[7]: Failed password for invalid user u{n} from {ip} port 4022 ssh2\n"
            )
        };
        // Newest first, as the journal is asked for it.
        let mut log = refused("203.0.113.9", 0).repeat(3);
        log.extend((0..40_000).map(|n| refused(&format!("10.0.{}.{}", n / 250, n % 250), n)));
        log.push_str(&refused("203.0.113.8", 0).repeat(3));
        assert!(log.len() > crate::executor::DEFAULT_MAX_OUTPUT_BYTES);
        std::fs::write(&file, log).unwrap();
        // Longer than a pass, so that a busy machine does not cut the read short.
        let time = Duration::from_secs(60);
        let (refusals, read) = read_refusals(&journal, &policy(true), time).await;
        assert!(read && refusals.len() == 40_002);
        let live = BTreeSet::new();
        let pass = plan(
            &policy(true),
            &refusals,
            &live,
            &Ledger::default(),
            &[],
            1_000_000,
        );
        let banned: Vec<&str> = pass.add.iter().map(|(a, _)| a.as_str()).collect();
        assert_eq!(banned, ["203.0.113.8", "203.0.113.9"]);

        let missing = Journal::of_file(&executor, &dir.join("missing"));
        assert!(!read_refusals(&missing, &policy(true), time).await.1);
    }

    fn policy(enabled: bool) -> Policy {
        Policy {
            enabled,
            failures: 3,
            window_min: 10,
            ban_min: 60,
            mail_sign_ins: false,
        }
    }

    #[test]
    fn a_refused_mail_sign_in_counts_to_the_address_of_its_connection() {
        let tries = refusals(
            "imap-login: Disconnected: Connection closed (auth failed, 3 attempts in 6 secs): user=<a@b.test>, rip=192.0.2.9, lip=x (auth failed, 9 attempts in 2 secs)>, method=PLAIN, rip=203.0.113.5, lip=198.51.100.1, TLS, session=<x>\n\
pop3-login: Login aborted: Connection closed (auth failed, 1 attempts in 2 secs) (auth_failed): user=<x>, method=PLAIN, rip=2001:db8::5, lip=2001:db8::1, TLS, session=<y>\n\
warning: mail.example.net[203.0.113.5]: SASL LOGIN authentication failed: UGFzc3dvcmQ6, sasl_username=a@b.test\n\
warning: unknown[203.0.113.6]: SASL PLAIN authentication failed: Connection lost to authentication server\n\
warning: unknown[203.0.113.8]: SASL PLAIN authentication failed:\n\
imap-login: Disconnected: Connection closed (no auth attempts in 0 secs): user=<>, rip=203.0.113.7, lip=198.51.100.1, session=<z>\n",
        );
        let times = |ip: &str| tries.get(ip).map(|r| r.times);
        assert_eq!(times("2001:db8::5"), Some(1));
        assert_eq!(times("203.0.113.5"), Some(4));
        // Postfix 3.6 names no reason, and the journal drops the space before it.
        assert_eq!(times("203.0.113.8"), Some(1));
        assert_eq!(tries.len(), 3, "{tries:?}");
    }

    #[test]
    fn the_mail_services_are_read_only_when_the_policy_says_so() {
        assert!(!journal_args(10, false).contains(&"_SYSTEMD_UNIT=dovecot.service".to_owned()));
        assert!(journal_args(10, true).contains(&"_COMM=smtpd".to_owned()));
        let saved = json!({"enabled": true, "failures": 5, "windowMin": 10, "banMin": 60});
        assert!(!parse_policy(&saved).unwrap().mail_sign_ins);
        // A release that does not know the choice reads what is saved without it.
        assert_eq!(json!(parse_policy(&saved).unwrap()), saved);
        let mut with = saved.clone();
        with["mailSignIns"] = json!(true);
        assert!(parse_policy(&with).unwrap().mail_sign_ins);
        with["mailSignIns"] = json!("yes");
        assert!(parse_policy(&with).is_err());
    }

    #[test]
    fn addresses_over_the_threshold_are_banned_with_the_ban_length() {
        let pass = plan(
            &policy(true),
            &refusals(LOG),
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
            plan(
                &policy(true),
                &refusals(LOG),
                &live,
                &pass.ledger,
                &[],
                1_000_060
            )
            .add
            .is_empty()
        );
        let healed = plan(
            &policy(true),
            &Refusals::new(),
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
                &Refusals::new(),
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
    fn a_full_list_takes_the_address_that_tries_now_for_its_oldest_ban() {
        let refused = |last| Refused { times: 3, last };
        let mut refusals: Refusals = (0..1_500)
            .map(|n| (format!("10.0.{}.{}", n / 250, n % 250), refused(1_000 + n)))
            .collect();
        refusals.insert("203.0.113.9".to_owned(), refused(5_000));
        let on = policy(true);
        let live = |ledger: &Ledger| ledger.bans.iter().map(|b| b.address.clone()).collect();
        let first = plan(
            &on,
            &refusals,
            &BTreeSet::new(),
            &Ledger::default(),
            &[],
            5_010,
        );
        assert_eq!((first.add.len(), first.ledger.bans.len()), (1_000, 1_000));
        assert_eq!(first.add[0].0, "203.0.113.9");
        assert_eq!(first.add[1].0, "10.0.5.249");

        // The other 501 tried before these bans began: they wait.
        let same = plan(
            &on,
            &refusals,
            &live(&first.ledger),
            &first.ledger,
            &[],
            5_070,
        );
        assert!(same.add.is_empty() && same.remove.is_empty());

        refusals.insert("203.0.113.10".to_owned(), refused(5_100));
        let next = plan(
            &on,
            &refusals,
            &live(&first.ledger),
            &first.ledger,
            &[],
            5_130,
        );
        assert_eq!(next.add, [("203.0.113.10".to_owned(), 3_600)]);
        assert_eq!(next.remove, ["10.0.2.1"]);
        assert_eq!(next.ledger.bans.len(), 1_000);

        // The one that made room does not come back for its old refusals.
        let after = plan(
            &on,
            &refusals,
            &live(&next.ledger),
            &next.ledger,
            &[],
            5_190,
        );
        assert!(after.add.is_empty() && after.remove.is_empty());
    }

    #[test]
    fn a_refused_sign_in_counts_to_the_address_of_its_connection() {
        let read = |line: &str| refused(line).map(|(address, _)| format_ip(address));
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
                assert_eq!(read(&line).as_deref(), Some(connection), "{line}");
            }
        }
        for other in [
            "Accepted password for root from 203.0.113.9 port 4022 ssh2",
            "Connection closed by invalid user Failed password from 203.0.113.9 port 1 [preauth]",
            "Invalid user a from 198.51.100.7 from host.example.test port 4022",
        ] {
            assert!(read(other).is_none(), "{other}");
        }
    }

    #[test]
    fn a_manual_unban_and_turning_the_policy_off_lift_panel_bans() {
        let ledger = plan(
            &policy(true),
            &refusals(LOG),
            &BTreeSet::new(),
            &Ledger::default(),
            &[],
            1_000_000,
        )
        .ledger;
        let live = BTreeSet::from(["203.0.113.9".to_owned()]);
        let off = plan(
            &policy(false),
            &refusals(LOG),
            &live,
            &ledger,
            &[],
            1_000_060,
        );
        assert_eq!(off.remove, vec!["203.0.113.9".to_owned()]);
        assert!(off.add.is_empty() && off.ledger.bans.is_empty());

        // The host refused the removal: the ban stays recorded and the next pass retries it.
        let mut refused = off.ledger.clone();
        keep_unremoved(&mut refused, &ledger, "203.0.113.9");
        assert_eq!(refused.bans, ledger.bans);
        let retry = plan(
            &policy(false),
            &Refusals::new(),
            &live,
            &refused,
            &[],
            1_000_120,
        );
        assert_eq!(retry.remove, vec!["203.0.113.9".to_owned()]);

        // As the intrusion page writes the address, and as the live ban list does.
        for address in ["203.0.113.9", "203.0.113.9/32"] {
            let mut ledger = ledger.clone();
            record_unban(&mut ledger, address, 1_000_100);
            assert!(ledger.bans.is_empty(), "{address}");
            assert!(
                plan(
                    &policy(true),
                    &refusals(LOG),
                    &BTreeSet::new(),
                    &ledger,
                    &[],
                    1_000_120
                )
                .add
                .is_empty(),
                "{address}"
            );
        }
        let mut six = Ledger::default();
        record_unban(&mut six, "2001:db8::9/128", 1_000_100);
        assert!(six.cutoffs.contains_key("2001:db8::9"));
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
            &refusals(LOG),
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
        // One that was banned before it was allowed is let in at once.
        let ban = |address: &str| Ban {
            address: address.to_owned(),
            since: 999_000,
            until: 1_009_000,
            failures: 9,
        };
        let banned = Ledger {
            bans: vec![ban("203.0.113.7"), ban("192.0.2.9")],
            ..Ledger::default()
        };
        let live = ["203.0.113.7", "192.0.2.9"].map(str::to_owned).into();
        let pass = plan(&p, &Refusals::new(), &live, &banned, &allow, 1_000_000);
        assert_eq!(pass.remove, ["203.0.113.7"]);
        assert_eq!(pass.ledger.bans.len(), 1);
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
            ..Ledger::default()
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
    fn a_block_by_hand_outlives_the_guard_until_its_end_or_an_unban() {
        let mut ledger = Ledger::default();
        for (address, seconds) in [
            ("203.0.113.9", 60),
            ("203.0.113.9", 3600),
            ("2001:db8:4a::/64", 7200),
        ] {
            record_block(&mut ledger, address, 1_000_000, seconds).unwrap();
        }
        assert_eq!(
            ledger.by_hand.len(),
            2,
            "the later one takes the place of the first"
        );
        // The guard is off, and its own bans go; these stay.
        let off = plan(
            &policy(false),
            &Refusals::new(),
            &BTreeSet::new(),
            &ledger,
            &[],
            1_000_060,
        );
        assert_eq!(off.ledger.by_hand, ledger.by_hand);
        let argvs = restore_argvs(&off.ledger, 1_000_060);
        let sets: Vec<_> = argvs
            .iter()
            .map(|a| (a[5].as_str(), a[6].as_str()))
            .collect();
        assert_eq!(
            sets,
            [
                ("xp_hand_ip", "{ 203.0.113.9 timeout 3540s }"),
                ("xp_hand_ip6", "{ 2001:db8:4a:: timeout 7140s }"),
            ]
        );
        record_unban(&mut ledger, "2001:db8:4a::/64", 1_000_100);
        assert_eq!(ledger.by_hand.len(), 1);
        let over = plan(
            &policy(false),
            &Refusals::new(),
            &BTreeSet::new(),
            &ledger,
            &[],
            1_003_600,
        );
        assert!(over.ledger.by_hand.is_empty());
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
