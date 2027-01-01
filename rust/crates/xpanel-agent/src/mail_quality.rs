//! Mail quality checks of hosted domains: MX, SPF, DKIM, DMARC and reverse DNS (PTR confirmed
//! forward and matching the HELO name). Every lookup is one `dig` run with a fixed argv; a name
//! is validated before it reaches the argv and is passed after `-q`, so it never reads as an
//! option. Answers are memoized for the whole run, which has one deadline.

use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

use futures::future::{BoxFuture, FutureExt};
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::executor::LinuxHostExecutor;

pub const MAX_CHECK: usize = 50;
pub(crate) const DIG: &str = "/usr/bin/dig";
const TOTAL: Duration = Duration::from_secs(25);
const SPF_LOOKUPS: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Answer {
    Records(Vec<String>),
    Timeout,
    Failed,
}

/// One checked domain: where its mail should come from and go to.
#[derive(Debug, Clone)]
pub struct Target {
    pub domain: String,
    /// Public sending addresses of the domain.
    pub sending: Vec<IpAddr>,
    pub helo: String,
    pub hostname: String,
    /// Addresses of this server, for "the MX points here".
    pub local: Vec<IpAddr>,
}

pub(crate) fn is_name(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 253
        && !v.contains("..")
        && v.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && l.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
}

/// The character-strings of one TXT answer line, concatenated (RFC 7208 3.3).
fn txt_line(line: &str) -> String {
    let mut out = String::new();
    let mut quoted = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => quoted = !quoted,
            '\\' if quoted => {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            }
            _ if quoted => out.push(c),
            _ => {}
        }
    }
    out
}

pub(crate) struct Lookups<'a> {
    executor: &'a LinuxHostExecutor,
    memo: HashMap<String, Answer>,
    deadline: Instant,
    timed_out: bool,
}

impl<'a> Lookups<'a> {
    /// Lookups that share one deadline, `total` from now.
    pub(crate) fn new(executor: &'a LinuxHostExecutor, total: Duration) -> Self {
        Self {
            executor,
            memo: HashMap::new(),
            deadline: Instant::now() + total,
            timed_out: false,
        }
    }

    pub(crate) async fn dig(&mut self, kind: &str, name: &str) -> Answer {
        let key = format!("{kind} {name}");
        if let Some(a) = self.memo.get(&key) {
            return a.clone();
        }
        let answer = if Instant::now() >= self.deadline {
            self.timed_out = true;
            Answer::Timeout
        } else if kind == "PTR" {
            match name.parse::<IpAddr>() {
                Ok(ip) => self.run(vec!["-x".into(), ip.to_string()]).await,
                Err(_) => Answer::Failed,
            }
        } else if is_name(name) {
            self.run(vec!["-t".into(), kind.into(), "-q".into(), name.into()])
                .await
        } else {
            Answer::Failed
        };
        self.memo.insert(key, answer.clone());
        answer
    }

    async fn run(&self, tail: Vec<String>) -> Answer {
        let mut argv: Vec<String> = [DIG, "+noall", "+comments", "+answer", "+time=2", "+tries=1"]
            .map(str::to_owned)
            .into();
        argv.extend(tail);
        match self.executor.run_command(&argv).await {
            // dig exits 9 when no server answered
            Ok(r) if r.code == 9 => Answer::Timeout,
            Ok(r) if r.ok => records(&r.stdout),
            _ => Answer::Failed,
        }
    }

    pub(crate) async fn txt(&mut self, name: &str) -> Answer {
        match self.dig("TXT", name).await {
            Answer::Records(r) => Answer::Records(r.iter().map(|l| txt_line(l)).collect()),
            other => other,
        }
    }

    pub(crate) async fn addresses(&mut self, name: &str) -> Option<Vec<IpAddr>> {
        let mut out = Vec::new();
        for kind in ["A", "AAAA"] {
            match self.dig(kind, name).await {
                Answer::Records(r) => out.extend(r.iter().filter_map(|a| a.parse::<IpAddr>().ok())),
                _ => return None,
            }
        }
        Some(out)
    }
}

/// The data of the records `dig` was answered with. A server that could not find out says so in
/// the status, and an empty answer of its is no "there is none".
fn records(said: &str) -> Answer {
    let status = said
        .lines()
        .find_map(|l| Some(l.split_once(", status: ")?.1.split(',').next()?.trim()));
    if !matches!(status, Some("NOERROR" | "NXDOMAIN")) {
        return Answer::Failed;
    }
    // name, time to live, class and type stand before the data
    let data = |line: &str| {
        let mut rest = line.trim();
        for _ in 0..4 {
            rest = rest.split_once(char::is_whitespace)?.1.trim_start();
        }
        Some(rest.to_owned())
    };
    Answer::Records(
        said.lines()
            .filter(|l| !l.trim().is_empty() && !l.starts_with(';'))
            .filter_map(data)
            .take(64)
            .collect(),
    )
}

fn host(name: &str) -> String {
    name.trim_end_matches('.').to_ascii_lowercase()
}

fn lost_cause(a: &Answer) -> &'static str {
    if *a == Answer::Timeout {
        "lookup_timeout"
    } else {
        "lookup_failed"
    }
}

fn verdict(state: &str, cause: &str, detail: String) -> Value {
    let fix = match cause {
        "ok" | "lookup_failed" | "lookup_timeout" | "spf_not_decidable" | "address_listed"
        | "block_list_refused" => "",
        "dkim_key_unknown"
        | "no_server_address"
        | "ptr_missing"
        | "ptr_not_confirmed"
        | "ptr_hostname_mismatch" => "/whm/email/server",
        _ => "/whm/dns",
    };
    json!({ "state": state, "cause": cause, "fix": fix, "detail": detail })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Spf {
    Pass,
    Fail,
    SoftFail,
    Neutral,
    PermError,
    TempError,
    Undecided,
}

fn in_network(ip: IpAddr, net: &str, len: Option<u32>) -> Option<bool> {
    let net: IpAddr = net.parse().ok()?;
    Some(match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(n)) => {
            let len = len.unwrap_or(32).min(32);
            let mask = if len == 0 { 0 } else { u32::MAX << (32 - len) };
            u32::from(a) & mask == u32::from(n) & mask
        }
        (IpAddr::V6(a), IpAddr::V6(n)) => {
            let len = len.unwrap_or(128).min(128);
            let mask = if len == 0 {
                0
            } else {
                u128::MAX << (128 - len)
            };
            u128::from(a) & mask == u128::from(n) & mask
        }
        _ => false,
    })
}

/// RFC 7208 check_host() for one address, bounded to ten DNS-querying terms.
fn spf_eval<'a>(
    dns: &'a mut Lookups<'_>,
    domain: String,
    ip: IpAddr,
    budget: &'a mut usize,
) -> BoxFuture<'a, Spf> {
    async move {
        let records = match dns.txt(&domain).await {
            Answer::Records(r) => r,
            Answer::Timeout | Answer::Failed => return Spf::TempError,
        };
        let spf: Vec<&String> = records
            .iter()
            .filter(|r| {
                r.eq_ignore_ascii_case("v=spf1") || r.to_ascii_lowercase().starts_with("v=spf1 ")
            })
            .collect();
        if spf.len() != 1 {
            return if spf.is_empty() {
                Spf::Neutral
            } else {
                Spf::PermError
            };
        }
        let mut redirect = None;
        for word in spf[0].split_whitespace().skip(1) {
            let word = word.to_ascii_lowercase();
            if let Some(target) = word.strip_prefix("redirect=") {
                redirect = Some(target.to_string());
                continue;
            }
            if word.contains('=') {
                continue;
            }
            let (qualifier, term) = match word.chars().next() {
                Some(q @ ('+' | '-' | '~' | '?')) => (q, &word[1..]),
                _ => ('+', word.as_str()),
            };
            if term.contains('%') {
                return Spf::Undecided;
            }
            let (mech, arg) = term
                .split_once(':')
                .map_or((term, None), |(m, a)| (m, Some(a)));
            let (arg, cidr) =
                match arg.map(|a| a.split_once('/').map_or((a, None), |(h, c)| (h, Some(c)))) {
                    Some((h, c)) => (
                        Some(h),
                        c.and_then(|c| c.split('/').next()?.parse::<u32>().ok()),
                    ),
                    None => (None, term.split_once('/').and_then(|(_, c)| c.parse().ok())),
                };
            let mech = mech.split('/').next().unwrap_or(mech);
            if ["include", "a", "mx", "ptr", "exists"].contains(&mech) {
                *budget += 1;
                if *budget > SPF_LOOKUPS {
                    return Spf::PermError;
                }
            }
            let target = arg.map_or(domain.clone(), str::to_owned);
            let matched = match mech {
                "all" => true,
                "ip4" | "ip6" => match in_network(ip, arg.unwrap_or(""), cidr) {
                    Some(m) => m,
                    None => return Spf::PermError,
                },
                "a" => match dns.addresses(&target).await {
                    Some(list) => list
                        .iter()
                        .any(|a| in_network(ip, &a.to_string(), cidr) == Some(true)),
                    None => return Spf::TempError,
                },
                "mx" => match dns.dig("MX", &target).await {
                    Answer::Records(r) => {
                        let mut hit = false;
                        for line in r {
                            let mx = host(line.split_whitespace().nth(1).unwrap_or(""));
                            match dns.addresses(&mx).await {
                                Some(list) => {
                                    hit |= list
                                        .iter()
                                        .any(|a| in_network(ip, &a.to_string(), cidr) == Some(true))
                                }
                                None => return Spf::TempError,
                            }
                        }
                        hit
                    }
                    _ => return Spf::TempError,
                },
                "exists" => match dns.dig("A", &target).await {
                    Answer::Records(r) => !r.is_empty(),
                    _ => return Spf::TempError,
                },
                // discouraged by RFC 7208 5.5 and never published by this server
                "ptr" => false,
                "include" => match spf_eval(dns, target, ip, budget).await {
                    Spf::Pass => true,
                    Spf::Fail | Spf::SoftFail | Spf::Neutral => false,
                    other => {
                        return if other == Spf::Undecided {
                            other
                        } else {
                            Spf::PermError
                        };
                    }
                },
                _ => return Spf::PermError,
            };
            if matched {
                return match qualifier {
                    '-' => Spf::Fail,
                    '~' => Spf::SoftFail,
                    '?' => Spf::Neutral,
                    _ => Spf::Pass,
                };
            }
        }
        match redirect {
            Some(target) => {
                *budget += 1;
                if *budget > SPF_LOOKUPS {
                    return Spf::PermError;
                }
                spf_eval(dns, target, ip, budget).await
            }
            None => Spf::Neutral,
        }
    }
    .boxed()
}

async fn check_mx(dns: &mut Lookups<'_>, t: &Target) -> Value {
    let records = match dns.dig("MX", &t.domain).await {
        Answer::Records(r) => r,
        a => return verdict("unknown", lost_cause(&a), String::new()),
    };
    let hosts: Vec<String> = records
        .iter()
        .filter_map(|l| l.split_whitespace().nth(1).map(host))
        .collect();
    if hosts.is_empty() {
        return verdict("fail", "mx_missing", "No MX record is published".into());
    }
    let mut here = hosts.contains(&t.hostname);
    for h in &hosts {
        if !here && let Some(list) = dns.addresses(h).await {
            here = list.iter().any(|a| t.local.contains(a));
        }
    }
    let detail = hosts.join(", ");
    if here {
        verdict("pass", "ok", detail)
    } else {
        verdict("warn", "mx_elsewhere", detail)
    }
}

async fn check_spf(dns: &mut Lookups<'_>, t: &Target) -> Value {
    let records = match dns.txt(&t.domain).await {
        Answer::Records(r) => r,
        a => return verdict("unknown", lost_cause(&a), String::new()),
    };
    let spf: Vec<&String> = records
        .iter()
        .filter(|r| r.to_ascii_lowercase().starts_with("v=spf1"))
        .collect();
    match spf.len() {
        0 => return verdict("fail", "spf_missing", "No SPF record is published".into()),
        1 => {}
        _ => {
            return verdict(
                "fail",
                "spf_multiple",
                "More than one SPF record is published".into(),
            );
        }
    }
    if t.sending.is_empty() {
        return verdict("unknown", "no_server_address", spf[0].clone());
    }
    let mut results = Vec::new();
    for ip in &t.sending {
        let mut budget = 0;
        results.push((ip, spf_eval(dns, t.domain.clone(), *ip, &mut budget).await));
    }
    let detail = results
        .iter()
        .map(|(ip, r)| format!("{ip}: {r:?}").to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join(", ");
    let any = |s: &[Spf]| results.iter().any(|(_, r)| s.contains(r));
    if any(&[Spf::Fail, Spf::PermError]) {
        verdict("fail", "spf_fails", detail)
    } else if any(&[Spf::TempError]) {
        verdict("unknown", "lookup_failed", detail)
    } else if any(&[Spf::Undecided]) {
        verdict("unknown", "spf_not_decidable", detail)
    } else if any(&[Spf::SoftFail, Spf::Neutral]) {
        verdict("warn", "spf_not_authorized", detail)
    } else {
        verdict("pass", "ok", detail)
    }
}

fn pem_body(pem: &str) -> String {
    pem.lines()
        .filter(|l| !l.starts_with("-----"))
        .flat_map(|l| l.split_whitespace())
        .collect()
}

async fn check_dkim(dns: &mut Lookups<'_>, t: &Target) -> Value {
    let material = crate::opendkim::read_public_material(dns.executor, &t.domain)
        .await
        .ok()
        .flatten();
    let (Some(selector), Some(pem)) = (
        material.as_ref().and_then(|m| m["selector"].as_str()),
        material.as_ref().and_then(|m| m["publicKeyPem"].as_str()),
    ) else {
        return verdict(
            "unknown",
            "dkim_key_unknown",
            "No signing key is installed for this domain".into(),
        );
    };
    let name = format!("{selector}._domainkey.{}", t.domain);
    let records = match dns.txt(&name).await {
        Answer::Records(r) => r,
        a => return verdict("unknown", lost_cause(&a), name),
    };
    let keys: Vec<String> = records
        .iter()
        .filter_map(|r| {
            r.split(';')
                .find_map(|tag| tag.trim().strip_prefix("p="))
                .map(|p| p.split_whitespace().collect())
        })
        .collect();
    if keys.is_empty() {
        verdict("fail", "dkim_missing", name)
    } else if keys.contains(&pem_body(pem)) {
        verdict("pass", "ok", name)
    } else {
        verdict("fail", "dkim_mismatch", name)
    }
}

async fn check_dmarc(dns: &mut Lookups<'_>, t: &Target) -> Value {
    let records = match dns.txt(&format!("_dmarc.{}", t.domain)).await {
        Answer::Records(r) => r,
        a => return verdict("unknown", lost_cause(&a), String::new()),
    };
    let dmarc: Vec<&String> = records
        .iter()
        .filter(|r| r.trim_start().to_ascii_lowercase().starts_with("v=dmarc1"))
        .collect();
    if dmarc.len() != 1 {
        let cause = if dmarc.is_empty() {
            "dmarc_missing"
        } else {
            "dmarc_multiple"
        };
        return verdict("fail", cause, String::new());
    }
    let policy = dmarc[0]
        .split(';')
        .find_map(|tag| tag.trim().strip_prefix("p="))
        .map(|p| p.trim().to_ascii_lowercase());
    match policy.as_deref() {
        Some("reject" | "quarantine") => verdict("pass", "ok", dmarc[0].clone()),
        Some("none") => verdict("warn", "dmarc_monitoring", dmarc[0].clone()),
        _ => verdict("fail", "dmarc_invalid", dmarc[0].clone()),
    }
}

async fn check_ptr(dns: &mut Lookups<'_>, t: &Target) -> Value {
    if t.sending.is_empty() {
        return verdict("unknown", "no_server_address", String::new());
    }
    let (mut missing, mut unconfirmed, mut matched, mut lost) = (0, 0, 0, None);
    let mut detail = Vec::new();
    for ip in &t.sending {
        let names = match dns.dig("PTR", &ip.to_string()).await {
            Answer::Records(r) => r.iter().map(|n| host(n)).collect::<Vec<_>>(),
            a => {
                lost = Some(a);
                continue;
            }
        };
        let mut confirmed = Vec::new();
        for n in &names {
            if dns.addresses(n).await.is_some_and(|l| l.contains(ip)) {
                confirmed.push(n.clone());
            }
        }
        detail.push(format!(
            "{ip}: {}",
            if names.is_empty() {
                "-".into()
            } else {
                names.join(" ")
            }
        ));
        if names.is_empty() {
            missing += 1;
        } else if confirmed.is_empty() {
            unconfirmed += 1;
        } else if confirmed.contains(&t.helo) {
            matched += 1;
        }
    }
    let detail = detail.join(", ");
    if let Some(a) = lost {
        verdict("unknown", lost_cause(&a), detail)
    } else if missing > 0 {
        verdict("fail", "ptr_missing", detail)
    } else if unconfirmed > 0 {
        verdict("fail", "ptr_not_confirmed", detail)
    } else if matched < t.sending.len() {
        verdict("warn", "ptr_hostname_mismatch", detail)
    } else {
        verdict("pass", "ok", detail)
    }
}

/// The lists of sending addresses that Outlook, Gmail and most mail servers ask or follow, and
/// whether one holds IPv6 addresses.
const BLOCK_LISTS: [(&str, bool); 3] = [
    ("zen.spamhaus.org", true),
    ("bl.spamcop.net", false),
    ("psbl.surriel.com", false),
];

/// The name `ip` has in a block list: its parts from last to first.
fn listed_as(ip: &IpAddr, list: &str) -> String {
    let mut parts: Vec<String> = match ip {
        IpAddr::V4(ip) => ip.octets().map(|o| o.to_string()).into(),
        IpAddr::V6(ip) => ip
            .octets()
            .iter()
            .flat_map(|o| [format!("{:x}", o >> 4), format!("{:x}", o & 15)])
            .collect(),
    };
    parts.reverse();
    format!("{}.{list}", parts.join("."))
}

/// Whether a list's `answer` names the address, which it says with an address in 127.0.0.0/8.
/// `None` when that is not its answer: it refuses with 127.255.255.x, mostly a resolver that asks
/// for too many, and some resolvers put an address of their own in the place of "no such name".
fn is_listed(answer: &[String]) -> Option<bool> {
    let refused = |a: &String| a.starts_with("127.255.255.") || !a.starts_with("127.");
    (!answer.iter().any(refused)).then_some(!answer.is_empty())
}

/// What the block lists say about one address.
#[derive(Default)]
pub(crate) struct Listings {
    pub listed: Vec<&'static str>,
    pub unread: Vec<&'static str>,
    lost: Option<Answer>,
}

pub(crate) async fn listings(dns: &mut Lookups<'_>, ip: &IpAddr) -> Listings {
    let mut said = Listings::default();
    for (list, _) in BLOCK_LISTS.iter().filter(|(_, v6)| *v6 || ip.is_ipv4()) {
        match dns.dig("A", &listed_as(ip, list)).await {
            Answer::Records(answer) => match is_listed(&answer) {
                Some(true) => said.listed.push(*list),
                Some(false) => {}
                None => said.unread.push(*list),
            },
            a => {
                said.lost = Some(a);
                said.unread.push(*list);
            }
        }
    }
    said
}

async fn check_block_lists(dns: &mut Lookups<'_>, t: &Target) -> Value {
    if t.sending.is_empty() {
        return verdict("unknown", "no_server_address", String::new());
    }
    let (mut listed, mut unread) = (Vec::new(), Vec::new());
    let mut lost = None;
    for ip in &t.sending {
        let said = listings(dns, ip).await;
        listed.extend(said.listed.iter().map(|list| format!("{ip}: {list}")));
        unread.extend(said.unread);
        lost = said.lost.or(lost);
    }
    unread.dedup();
    if !listed.is_empty() {
        verdict("fail", "address_listed", listed.join(", "))
    } else if unread.is_empty() {
        verdict("pass", "ok", String::new())
    } else {
        let cause = lost.as_ref().map_or("block_list_refused", lost_cause);
        verdict("unknown", cause, unread.join(", "))
    }
}

fn ip_list(v: &Value, field: &str) -> Result<Vec<IpAddr>> {
    v.as_array()
        .filter(|a| a.len() <= 64)
        .ok_or_else(|| invalid(field))?
        .iter()
        .map(|a| {
            a.as_str()
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| invalid(field))
        })
        .collect()
}

fn invalid(field: &str) -> XpanelError {
    XpanelError::new(
        ErrorCode::Validation,
        format!("mail quality target {field} is invalid"),
    )
}

/// The targets the API built from the saved state.
pub fn parse_targets(body: &Value) -> Result<Vec<Target>> {
    let list = body["targets"]
        .as_array()
        .filter(|t| (1..=MAX_CHECK).contains(&t.len()))
        .ok_or_else(|| invalid("list"))?;
    list.iter()
        .map(|t| {
            let name = |k: &str| {
                t[k].as_str()
                    .map(host)
                    .filter(|n| is_name(n))
                    .ok_or_else(|| invalid(k))
            };
            Ok(Target {
                domain: name("domain")?,
                sending: ip_list(&t["sending"], "sending")?,
                helo: name("helo")?,
                hostname: name("hostname")?,
                local: ip_list(&t["local"], "local")?,
            })
        })
        .collect()
}

pub async fn run_checks(executor: &LinuxHostExecutor, targets: &[Target]) -> Result<Value> {
    if !std::path::Path::new(DIG).exists() {
        return Err(crate::error::host_gated(
            "dig is not installed on this server, so DNS checks cannot run",
        ));
    }
    let mut dns = Lookups::new(executor, TOTAL);
    let mut results = Vec::new();
    for t in targets {
        results.push(json!({
            "domain": t.domain,
            "mx": check_mx(&mut dns, t).await,
            "spf": check_spf(&mut dns, t).await,
            "dkim": check_dkim(&mut dns, t).await,
            "dmarc": check_dmarc(&mut dns, t).await,
            "ptr": check_ptr(&mut dns, t).await,
            "blockLists": check_block_lists(&mut dns, t).await,
        }));
    }
    Ok(json!({
        "checkedAt": xpanel_state::now_iso_utc(),
        "timedOut": dns.timed_out,
        "results": results,
    }))
}

/// The subscriber domains a campaign scan asks about.
pub fn parse_domains(body: &Value) -> Result<Vec<String>> {
    body["domains"]
        .as_array()
        .filter(|d| (1..=200).contains(&d.len()))
        .ok_or_else(|| invalid("list"))?
        .iter()
        .map(|d| {
            d.as_str()
                .map(host)
                .filter(|n| is_name(n))
                .ok_or_else(|| invalid("domain"))
        })
        .collect()
}

/// Domains no mail can reach: no MX, A or AAAA record in a full answer. A lookup that timed out
/// or failed leaves its domain out, so an unknown answer never suppresses an address.
pub async fn domains_without_mail(
    executor: &LinuxHostExecutor,
    domains: &[String],
) -> Result<Value> {
    if !std::path::Path::new(DIG).exists() {
        return Err(crate::error::host_gated(
            "dig is not installed on this server, so DNS checks cannot run",
        ));
    }
    let mut dns = Lookups::new(executor, TOTAL);
    let mut dead = Vec::new();
    'domains: for d in domains {
        for kind in ["MX", "A", "AAAA"] {
            if !matches!(dns.dig(kind, d).await, Answer::Records(r) if r.is_empty()) {
                continue 'domains;
            }
        }
        dead.push(d.clone());
    }
    Ok(json!({ "checked": domains.len(), "dead": dead, "timedOut": dns.timed_out }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn txt_answers_join_character_strings() {
        assert_eq!(
            txt_line(r#""v=spf1 ip4:192.0.2.1 " "-all""#),
            "v=spf1 ip4:192.0.2.1 -all"
        );
        assert_eq!(txt_line(r#""a\"b""#), "a\"b");
    }

    #[test]
    fn an_answer_is_read_with_its_status() {
        let said = |status: &str, lines: &str| {
            records(&format!(
                ";; Got answer:\n;; ->>HEADER<<- opcode: QUERY, status: {status}, id: 7\n;; flags: qr rd ra; QUERY: 1\n\n;; ANSWER SECTION:\n{lines}"
            ))
        };
        assert_eq!(said("NXDOMAIN", ""), Answer::Records(vec![]));
        assert_eq!(said("SERVFAIL", ""), Answer::Failed);
        assert_eq!(said("REFUSED", ""), Answer::Failed);
        assert_eq!(records(""), Answer::Failed);
        assert_eq!(
            said(
                "NOERROR",
                "a.example.\t\t300\tIN\tMX\t10 mx.example.\na.example. 300 IN TXT \"v=spf1  -all\" \"x\"\n"
            ),
            Answer::Records(vec![
                "10 mx.example.".to_owned(),
                "\"v=spf1  -all\" \"x\"".to_owned()
            ])
        );
    }

    #[test]
    fn an_address_is_asked_for_backwards_and_a_refused_question_is_no_answer() {
        let name = |ip: &str| listed_as(&ip.parse().unwrap(), "zen.spamhaus.org");
        assert_eq!(name("192.0.2.10"), "10.2.0.192.zen.spamhaus.org");
        let v6 = name("2001:db8::1");
        assert!(
            v6.starts_with("1.0.0.0.") && v6.ends_with(".8.b.d.0.1.0.0.2.zen.spamhaus.org"),
            "{v6}"
        );
        assert!(is_name(&v6));
        let says =
            |all: &[&str]| is_listed(&all.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>());
        assert_eq!(says(&[]), Some(false));
        assert_eq!(says(&["127.0.0.4", "127.0.0.10"]), Some(true));
        assert_eq!(says(&["127.255.255.254"]), None);
        assert_eq!(says(&["203.0.113.80"]), None, "a resolver's own page");
    }

    #[test]
    fn names_and_networks_are_checked() {
        assert!(is_name("_dmarc.example.com"));
        assert!(!is_name("a..b") && !is_name("a b.com") && !is_name(""));
        let ip: IpAddr = "192.0.2.10".parse().unwrap();
        assert_eq!(in_network(ip, "192.0.2.0", Some(24)), Some(true));
        assert_eq!(in_network(ip, "192.0.3.0", Some(24)), Some(false));
        assert_eq!(in_network(ip, "2001:db8::", Some(32)), Some(false));
        assert_eq!(
            pem_body("-----BEGIN PUBLIC KEY-----\nAB\nCD\n-----END PUBLIC KEY-----\n"),
            "ABCD"
        );
    }

    #[test]
    fn targets_reject_option_like_names() {
        let body = json!({ "targets": [{ "domain": "example.com", "sending": ["192.0.2.1"], "helo": "mail.example.com", "hostname": "srv.example.com", "local": [] }] });
        assert_eq!(parse_targets(&body).unwrap()[0].domain, "example.com");
        let bad = json!({ "targets": [{ "domain": "a b", "sending": [], "helo": "h.example", "hostname": "h.example", "local": [] }] });
        assert!(parse_targets(&bad).is_err());
        assert_eq!(
            parse_domains(&json!({ "domains": ["Shop.Test."] })).unwrap(),
            ["shop.test"]
        );
        assert!(parse_domains(&json!({ "domains": ["a b"] })).is_err());
        assert!(parse_domains(&json!({ "domains": [] })).is_err());
    }
}
