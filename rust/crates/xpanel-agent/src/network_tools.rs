//! Read-only network diagnostics an account owner runs from the server
//! (`POST /accounts/{username}/network-tools/{dns|ping|traceroute|port}`). Every command is a
//! fixed argv without a shell. A ping, trace route or port check goes only to a public address:
//! a host name is resolved once, every answer is checked, and one checked literal is used.
//! Missing programs and output that does not parse are refused, never synthesized.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::executor::LinuxHostExecutor;

pub const DNS_RECORD_TYPES: [&str; 8] = ["A", "AAAA", "MX", "TXT", "CNAME", "NS", "SOA", "CAA"];
pub const DNS_MAX_RECORDS: usize = 50;
pub const DNS_RECORD_MAX_CHARS: usize = 2048;
pub const PING_MAX_TRANSMITTED: u64 = 20;
pub const TRACEROUTE_MAX_HOPS: usize = 20;
const PORT_TIMEOUT: Duration = Duration::from_millis(3000);
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(5);

// The executor clears the environment and sets LC_ALL=C, so every summary is untranslated.
// iputils ping(8): -n numeric, 4 probes, 2 s per reply, 10 s overall.
const PING_ARGV: [&str; 8] = ["/usr/bin/ping", "-n", "-c", "4", "-W", "2", "-w", "10"];
// traceroute(8): -n numeric, one probe per hop, 2 s wait, 20 hops; probes go out in parallel.
const TRACEROUTE_ARGV: [&str; 8] = [
    "/usr/bin/traceroute",
    "-n",
    "-q",
    "1",
    "-w",
    "2",
    "-m",
    "20",
];
// dig(1) against the server's resolvers: the header comment carries the status.
const DIG_ARGV: [&str; 7] = [
    "/usr/bin/dig",
    "+time=2",
    "+tries=2",
    "+noall",
    "+comments",
    "+answer",
    "-t",
];

/// One diagnostic, its fields checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Dns { name: String, rtype: String },
    Ping { host: String },
    Traceroute { host: String },
    Port { host: String, port: u16 },
}

fn refuse(message: &str) -> XpanelError {
    let mut e = XpanelError::new(ErrorCode::Validation, message);
    e.detail.insert("stateChanged".into(), json!(false));
    e
}

fn precondition(message: String) -> XpanelError {
    let mut e = XpanelError::new(ErrorCode::PreconditionFailed, message);
    e.detail.insert("stateChanged".into(), json!(false));
    e
}

/// A lowercase name without its final dot when it matches: LDH labels, the last one starting
/// with a letter, so an address-like or option-like value never reads as a name. `service`
/// also admits `_` for labels such as `_dmarc`.
fn normalized_name(value: &str, service: bool) -> Option<String> {
    if value.len() > 254 {
        return None;
    }
    let name = value.to_ascii_lowercase();
    let name = name.strip_suffix('.').unwrap_or(&name).to_owned();
    let labels: Vec<&str> = name.split('.').collect();
    let ok = (1..=253).contains(&name.len())
        && labels.len() >= 2
        && labels.iter().enumerate().all(|(i, l)| {
            let b = l.as_bytes();
            let last = i == labels.len() - 1;
            let inner = |c: &u8| {
                c.is_ascii_lowercase()
                    || c.is_ascii_digit()
                    || *c == b'-'
                    || (service && !last && *c == b'_')
            };
            let edge = |c: u8| {
                c.is_ascii_lowercase() || c.is_ascii_digit() || (service && !last && c == b'_')
            };
            (1..=63).contains(&b.len())
                && b.iter().all(inner)
                && edge(b[0])
                && edge(b[b.len() - 1])
                && (!last || b[0].is_ascii_lowercase())
        });
    ok.then_some(name)
}

/// A plain IPv4 or IPv6 literal (no zone, no brackets), in canonical form.
pub fn canonical_ip(value: &str) -> Option<IpAddr> {
    if value.len() > 45 || value.contains('%') {
        return None;
    }
    value.parse().ok()
}

/// Exact keys per tool; a host is an IP literal or a host name, never an option.
pub fn parse_request(tool: &str, raw: &Value) -> Result<Request> {
    let keys: &[&str] = match tool {
        "dns" => &["name", "type"],
        "ping" | "traceroute" => &["host"],
        "port" => &["host", "port"],
        _ => {
            return Err(XpanelError::new(
                ErrorCode::NotFound,
                "unsupported network tool",
            ));
        }
    };
    let obj = raw
        .as_object()
        .filter(|o| o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k)))
        .ok_or_else(|| refuse("the diagnostic request has unsupported fields"))?;
    let text = |k: &str| obj.get(k).and_then(Value::as_str).unwrap_or_default();
    if tool == "dns" {
        let name = normalized_name(text("name"), true);
        let rtype = text("type");
        return match name {
            Some(name) if DNS_RECORD_TYPES.contains(&rtype) => Ok(Request::Dns {
                name,
                rtype: rtype.to_owned(),
            }),
            _ => Err(refuse("enter a domain name and a supported record type")),
        };
    }
    let host = canonical_ip(text("host"))
        .map(|ip| ip.to_string())
        .or_else(|| normalized_name(text("host"), false))
        .ok_or_else(|| refuse("enter a host name or an IP address"))?;
    Ok(match tool {
        "ping" => Request::Ping { host },
        "traceroute" => Request::Traceroute { host },
        _ => {
            let port = obj
                .get("port")
                .and_then(Value::as_u64)
                .and_then(|p| u16::try_from(p).ok())
                .filter(|p| *p >= 1)
                .ok_or_else(|| refuse("the port must be 1 to 65535"))?;
            Request::Port { host, port }
        }
    })
}

fn tool_of(request: &Request) -> &'static str {
    match request {
        Request::Dns { .. } => "dns",
        Request::Ping { .. } => "ping",
        Request::Traceroute { .. } => "traceroute",
        Request::Port { .. } => "port",
    }
}

/// The checked request, echoed in the answer.
pub fn query(request: &Request) -> Value {
    match request {
        Request::Dns { name, rtype } => json!({ "name": name, "type": rtype }),
        Request::Ping { host } | Request::Traceroute { host } => json!({ "host": host }),
        Request::Port { host, port } => json!({ "host": host, "port": port }),
    }
}

fn in_net(ip: IpAddr, net: IpAddr, prefix: u32) -> bool {
    match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(n)) => {
            let mask = u32::MAX.checked_shl(32 - prefix).unwrap_or(0);
            u32::from(a) & mask == u32::from(n) & mask
        }
        (IpAddr::V6(a), IpAddr::V6(n)) => {
            let mask = u128::MAX.checked_shl(128 - prefix).unwrap_or(0);
            u128::from(a) & mask == u128::from(n) & mask
        }
        _ => false,
    }
}

/// Outside every loopback, private, link-local, shared, documentation, multicast and reserved
/// range (RFC 6890 special-purpose registries); an IPv4-mapped address never is.
pub fn is_public(ip: IpAddr) -> bool {
    const V4: [([u8; 4], u32); 15] = [
        ([0, 0, 0, 0], 8),
        ([10, 0, 0, 0], 8),
        ([100, 64, 0, 0], 10),
        ([127, 0, 0, 0], 8),
        ([169, 254, 0, 0], 16),
        ([172, 16, 0, 0], 12),
        ([192, 0, 0, 0], 24),
        ([192, 0, 2, 0], 24),
        ([192, 88, 99, 0], 24),
        ([192, 168, 0, 0], 16),
        ([198, 18, 0, 0], 15),
        ([198, 51, 100, 0], 24),
        ([203, 0, 113, 0], 24),
        ([224, 0, 0, 0], 4),
        ([240, 0, 0, 0], 4),
    ];
    const V6: [(u128, u32); 13] = [
        (0, 96),
        (0x0064_ff9b_0000_0000_0000_0000_0000_0000, 96),
        (0x0064_ff9b_0001_0000_0000_0000_0000_0000, 48),
        (0x0100_0000_0000_0000_0000_0000_0000_0000, 64),
        (0x2001_0000_0000_0000_0000_0000_0000_0000, 23),
        (0x2001_0db8_0000_0000_0000_0000_0000_0000, 32),
        (0x2002_0000_0000_0000_0000_0000_0000_0000, 16),
        (0x3fff_0000_0000_0000_0000_0000_0000_0000, 20),
        (0x5f00_0000_0000_0000_0000_0000_0000_0000, 16),
        (0xfc00_0000_0000_0000_0000_0000_0000_0000, 7),
        (0xfe80_0000_0000_0000_0000_0000_0000_0000, 10),
        (0xfec0_0000_0000_0000_0000_0000_0000_0000, 10),
        (0xff00_0000_0000_0000_0000_0000_0000_0000, 8),
    ];
    match ip {
        IpAddr::V4(_) => !V4
            .iter()
            .any(|(n, p)| in_net(ip, IpAddr::V4(Ipv4Addr::from(*n)), *p)),
        IpAddr::V6(v6) => {
            v6.to_ipv4_mapped().is_none()
                && !V6
                    .iter()
                    .any(|(n, p)| in_net(ip, IpAddr::V6(Ipv6Addr::from(*n)), *p))
        }
    }
}

/// Where a diagnostic may go: one checked public literal, IPv4 first.
#[derive(Debug, PartialEq, Eq)]
pub enum Target {
    Address(IpAddr),
    Refused,
    Unresolved,
}

/// Every answer must be public: a name mixing public and other answers is refused.
pub fn choose_target(found: &[IpAddr]) -> Target {
    if found.is_empty() {
        return Target::Unresolved;
    }
    if !found.iter().all(|ip| is_public(*ip)) {
        return Target::Refused;
    }
    Target::Address(
        found
            .iter()
            .find(|ip| ip.is_ipv4())
            .copied()
            .unwrap_or(found[0]),
    )
}

async fn resolve(host: &str) -> Vec<IpAddr> {
    if let Some(ip) = canonical_ip(host) {
        return vec![ip];
    }
    match tokio::time::timeout(RESOLVE_TIMEOUT, tokio::net::lookup_host((host, 0))).await {
        Ok(Ok(addrs)) => addrs.map(|a| a.ip()).collect(),
        _ => Vec::new(),
    }
}

fn argv(prefix: &[&str], last: &[String]) -> Vec<String> {
    prefix
        .iter()
        .map(|s| (*s).to_owned())
        .chain(last.iter().cloned())
        .collect()
}

pub fn ping_argv(address: IpAddr) -> Vec<String> {
    argv(&PING_ARGV, &[address.to_string()])
}

pub fn traceroute_argv(address: IpAddr) -> Vec<String> {
    argv(&TRACEROUTE_ARGV, &[address.to_string()])
}

pub fn dig_argv(name: &str, rtype: &str) -> Vec<String> {
    argv(&DIG_ARGV, &[rtype.to_owned(), name.to_owned()])
}

/// The iputils summary: counts, then the round trip line only when a reply arrived.
pub fn parse_ping(stdout: &str) -> Option<Value> {
    static COUNTS: OnceLock<Regex> = OnceLock::new();
    static RTT: OnceLock<Regex> = OnceLock::new();
    let counts = COUNTS.get_or_init(|| {
        Regex::new(r"(?m)^(\d{1,3}) packets transmitted, (\d{1,3}) received(?:, \+\d{1,3} duplicates)?(?:, \+\d{1,3} corrupted)?(?:, \+(\d{1,3}) errors)?, (\d{1,3}(?:\.\d+)?)% packet loss(?:, time \d+ms)?$").unwrap()
    }).captures(stdout)?;
    let rtt = RTT
        .get_or_init(|| {
            Regex::new(r"(?m)^rtt min/avg/max/mdev = (\d+\.\d{3})/(\d+\.\d{3})/(\d+\.\d{3})/\d+\.\d{3} ms(?:, pipe \d+)?$").unwrap()
        })
        .captures(stdout);
    let n = |i: usize| {
        counts
            .get(i)
            .map_or(Some(0), |m| m.as_str().parse::<u64>().ok())
    };
    let (transmitted, received, errors) = (n(1)?, n(2)?, n(3)?);
    let loss: f64 = counts[4].parse().ok()?;
    let expected =
        (transmitted.saturating_sub(received)) as f64 * 100.0 / transmitted.max(1) as f64;
    if !(1..=PING_MAX_TRANSMITTED).contains(&transmitted)
        || received > transmitted
        || (loss - expected).abs() > 0.01
        || (received > 0) != rtt.is_some()
    {
        return None;
    }
    let rtt = match rtt {
        None => Value::Null,
        Some(c) => {
            let ms = |i: usize| c[i].parse::<f64>().ok();
            let (min, avg, max) = (ms(1)?, ms(2)?, ms(3)?);
            if !(min <= avg && avg <= max) {
                return None;
            }
            json!({ "minMs": min, "avgMs": avg, "maxMs": max })
        }
    };
    Some(json!({
        "transmitted": transmitted, "received": received, "errors": errors,
        "lossPercent": loss, "rtt": rtt,
    }))
}

/// traceroute -n -q 1: an optional header naming the target, then one line per hop. A hop that
/// is not public (the server's own network) is shown without its address.
pub fn parse_traceroute(stdout: &str, target: IpAddr) -> Option<Value> {
    static HEADER: OnceLock<Regex> = OnceLock::new();
    static HOP: OnceLock<Regex> = OnceLock::new();
    let header = HEADER.get_or_init(|| {
        Regex::new(r"^traceroute to \S+ \((\S+)\), 20 hops max, \d{1,5} byte packets$").unwrap()
    });
    let hop_re = HOP.get_or_init(|| {
        Regex::new(r"^ ?(\d{1,2})  (?:\*|(\S+)  (\d{1,6}\.\d{3}) ms)(?: (!\S{0,8}))?$").unwrap()
    });
    let mut lines: Vec<&str> = stdout.lines().filter(|l| !l.is_empty()).collect();
    if let Some(c) = lines.first().and_then(|l| header.captures(l)) {
        if canonical_ip(&c[1]) != Some(target) {
            return None;
        }
        lines.remove(0);
    }
    let mut hops = Vec::new();
    for line in lines {
        let c = hop_re.captures(line)?;
        if c[1].parse::<usize>().ok()? != hops.len() + 1 || hops.len() >= TRACEROUTE_MAX_HOPS {
            return None;
        }
        let address = match c.get(2) {
            None => None,
            Some(m) => Some(canonical_ip(m.as_str())?),
        };
        let non_public = address.is_some_and(|a| !is_public(a));
        hops.push(json!({
            "hop": hops.len() + 1,
            "address": if non_public { None } else { address.map(|a| a.to_string()) },
            "nonPublic": non_public,
            "rttMs": c.get(3).and_then(|m| m.as_str().parse::<f64>().ok()),
            "note": c.get(4).map(|m| m.as_str()),
        }));
    }
    let last = hops.last()?;
    let reached = last["address"] == target.to_string().as_str();
    Some(json!({ "hops": hops, "reached": reached }))
}

/// The text of a TXT answer: its quoted strings joined, escapes decoded.
fn txt_text(rdata: &str) -> String {
    let mut out = Vec::new();
    let mut chars = rdata.chars().peekable();
    let mut quoted = false;
    while let Some(c) = chars.next() {
        match c {
            '"' => quoted = !quoted,
            '\\' if quoted => {
                let digits: String = std::iter::from_fn(|| chars.next_if(char::is_ascii_digit))
                    .take(3)
                    .collect();
                if digits.len() == 3 {
                    out.push(digits.parse::<u8>().unwrap_or(b'?'));
                } else if let Some(next) = digits.chars().next().or_else(|| chars.next()) {
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(next.encode_utf8(&mut buf).as_bytes());
                }
            }
            c if quoted => {
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
            _ => {}
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// One answer in zone-file presentation, names without their final dot.
fn present(rtype: &str, rdata: &str) -> String {
    let undot = |s: &str| s.strip_suffix('.').unwrap_or(s).to_owned();
    match rtype {
        "TXT" => txt_text(rdata),
        "CNAME" | "NS" => undot(rdata),
        "MX" => {
            let mut p = rdata.split_whitespace();
            format!(
                "{} {}",
                p.next().unwrap_or_default(),
                undot(p.next().unwrap_or_default())
            )
        }
        "SOA" => rdata
            .split_whitespace()
            .enumerate()
            .map(|(i, f)| if i < 2 { undot(f) } else { f.to_owned() })
            .collect::<Vec<_>>()
            .join(" "),
        _ => rdata.to_owned(),
    }
}

fn clean(value: &str) -> String {
    let text: String = value
        .chars()
        .map(|c| if c.is_control() { '\u{FFFD}' } else { c })
        .collect();
    if text.chars().count() > DNS_RECORD_MAX_CHARS {
        let mut cut: String = text.chars().take(DNS_RECORD_MAX_CHARS).collect();
        cut.push('…');
        cut
    } else {
        text
    }
}

/// What the server's resolvers say to each question, a name and a record type, as [`parse_dig`]
/// reads it. A few are asked at a time; one without an answer after `limit` in all timed out.
pub(crate) async fn look_up_all(
    executor: &LinuxHostExecutor,
    questions: &[(String, &'static str)],
    limit: Duration,
) -> Vec<Value> {
    let deadline = tokio::time::Instant::now() + limit;
    let asked = questions.iter().map(|(name, rtype)| async move {
        let argv = dig_argv(name, rtype);
        match tokio::time::timeout_at(deadline, executor.run_command(&argv)).await {
            Ok(Ok(out)) => parse_dig(out.code, &out.stdout, rtype),
            _ => parse_dig(9, "", rtype),
        }
    });
    crate::dns_host::at_most(asked.collect()).await
}

/// dig output: the header status and the answers of the asked type (a CNAME chain is skipped).
pub fn parse_dig(code: i32, stdout: &str, rtype: &str) -> Value {
    static STATUS: OnceLock<Regex> = OnceLock::new();
    let status = STATUS
        .get_or_init(|| Regex::new(r"->>HEADER<<- opcode: \w+, status: ([A-Z]+),").unwrap())
        .captures(stdout)
        .map(|c| c[1].to_owned());
    let failed = |s: &str| json!({ "status": s, "records": [], "truncated": false });
    match (code, status.as_deref()) {
        (9, _) => return failed("timeout"),
        (0, Some("NOERROR")) => {}
        (0, Some("NXDOMAIN")) => return failed("nxdomain"),
        (0, Some("SERVFAIL")) => return failed("servfail"),
        (0, Some("REFUSED")) => return failed("refused"),
        _ => return failed("failed"),
    }
    let answers: Vec<String> = stdout
        .lines()
        .filter(|l| !l.starts_with(';') && !l.trim().is_empty())
        .filter_map(|l| {
            let mut rest = l.trim();
            let mut fields = Vec::new();
            for _ in 0..4 {
                let (field, tail) = rest.split_once(char::is_whitespace)?;
                fields.push(field);
                rest = tail.trim_start();
            }
            (fields[3].eq_ignore_ascii_case(rtype)).then(|| present(rtype, rest.trim_end()))
        })
        .collect();
    let records: Vec<String> = answers
        .iter()
        .take(DNS_MAX_RECORDS)
        .map(|a| clean(a))
        .collect();
    let truncated =
        answers.len() > DNS_MAX_RECORDS || records.iter().zip(&answers).any(|(r, a)| r != a);
    json!({
        "status": if records.is_empty() { "nodata" } else { "answer" },
        "records": records,
        "truncated": truncated,
    })
}

async fn port_state(address: IpAddr, port: u16) -> Result<&'static str> {
    match tokio::time::timeout(
        PORT_TIMEOUT,
        tokio::net::TcpStream::connect(SocketAddr::new(address, port)),
    )
    .await
    {
        Err(_) => Ok("filtered"),
        Ok(Ok(_)) => Ok("open"),
        Ok(Err(e)) => match e.kind() {
            std::io::ErrorKind::ConnectionRefused => Ok("closed"),
            std::io::ErrorKind::HostUnreachable
            | std::io::ErrorKind::NetworkUnreachable
            | std::io::ErrorKind::TimedOut => Ok("filtered"),
            _ => Err(precondition(format!("the port check could not run: {e}"))),
        },
    }
}

async fn run_checked(
    executor: &LinuxHostExecutor,
    tool: &str,
    argv: &[String],
) -> Result<(i32, String)> {
    if !std::path::Path::new(&argv[0]).exists() {
        return Err(precondition(format!(
            "{tool} is not installed on this server"
        )));
    }
    let run = executor.run_command(argv).await?;
    Ok((run.code, run.stdout))
}

/// Runs one diagnostic for the account and answers
/// `{context, query, outcome, target, result, observedAt}`.
pub async fn run(
    executor: &LinuxHostExecutor,
    account_id: &str,
    tool: &str,
    raw: &Value,
) -> Result<Value> {
    let request = parse_request(tool, raw)?;
    let (outcome, target, result) = match &request {
        Request::Dns { name, rtype } => {
            let (code, stdout) = run_checked(executor, "dig", &dig_argv(name, rtype)).await?;
            ("completed", Value::Null, parse_dig(code, &stdout, rtype))
        }
        Request::Ping { host } | Request::Traceroute { host } | Request::Port { host, .. } => {
            let address = match choose_target(&resolve(host).await) {
                Target::Address(a) => a,
                // Nothing is sent when an answer is not public or the name does not resolve.
                Target::Refused => {
                    return Ok(answer(
                        &request,
                        account_id,
                        "refused",
                        Value::Null,
                        Value::Null,
                    ));
                }
                Target::Unresolved => {
                    return Ok(answer(
                        &request,
                        account_id,
                        "unresolved",
                        Value::Null,
                        Value::Null,
                    ));
                }
            };
            let target = json!({ "address": address.to_string(), "family": if address.is_ipv4() { 4 } else { 6 } });
            let result = match &request {
                Request::Port { port, .. } => {
                    let started = Instant::now();
                    let state = port_state(address, *port).await?;
                    json!({ "state": state, "elapsedMs": started.elapsed().as_millis() as u64 })
                }
                Request::Ping { .. } => {
                    let (code, stdout) = run_checked(executor, "ping", &ping_argv(address)).await?;
                    // ping(8) exits 1 when some or all replies are missing; 2 is an error.
                    (code == 0 || code == 1)
                        .then(|| parse_ping(&stdout))
                        .flatten()
                        .ok_or_else(|| {
                            precondition("the ping output could not be verified".into())
                        })?
                }
                _ => {
                    let (code, stdout) =
                        run_checked(executor, "traceroute", &traceroute_argv(address)).await?;
                    (code == 0)
                        .then(|| parse_traceroute(&stdout, address))
                        .flatten()
                        .ok_or_else(|| {
                            precondition("the traceroute output could not be verified".into())
                        })?
                }
            };
            ("completed", target, result)
        }
    };
    Ok(answer(&request, account_id, outcome, target, result))
}

fn answer(
    request: &Request,
    account_id: &str,
    outcome: &str,
    target: Value,
    result: Value,
) -> Value {
    json!({
        "context": { "accountId": account_id, "tool": tool_of(request) },
        "query": query(request),
        "outcome": outcome,
        "target": target,
        "result": result,
        "observedAt": xpanel_state::now_iso_utc(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn requests_take_exact_keys_and_never_an_option_as_a_host() {
        assert_eq!(
            parse_request(
                "dns",
                &json!({ "name": "_dmarc.Example.COM.", "type": "TXT" })
            )
            .unwrap(),
            Request::Dns {
                name: "_dmarc.example.com".into(),
                rtype: "TXT".into()
            }
        );
        assert_eq!(
            parse_request("port", &json!({ "host": "203.0.114.9", "port": 443 })).unwrap(),
            Request::Port {
                host: "203.0.114.9".into(),
                port: 443
            }
        );
        for (tool, body) in [
            ("ping", json!({ "host": "-f" })),
            ("ping", json!({ "host": "example.com; id" })),
            ("ping", json!({ "host": "localhost" })),
            ("ping", json!({ "host": "fe80::1%eth0" })),
            ("ping", json!({ "host": "example.com", "count": 100 })),
            ("traceroute", json!({ "target": "example.com" })),
            ("port", json!({ "host": "example.com", "port": 0 })),
            ("port", json!({ "host": "example.com", "port": 70000 })),
            ("dns", json!({ "name": "example.com", "type": "ANY" })),
            ("dns", json!({ "name": "_x.example._com", "type": "A" })),
        ] {
            assert!(parse_request(tool, &body).is_err(), "{tool} {body}");
        }
        assert_eq!(
            parse_request("shell", &json!({})).unwrap_err().code,
            ErrorCode::NotFound
        );
    }

    #[test]
    fn only_public_answers_are_targets() {
        for addr in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "192.0.2.1",
            "224.0.0.1",
            "255.255.255.255",
            "::1",
            "::",
            "fe80::1",
            "fd00::1",
            "2001:db8::1",
            "::ffff:8.8.8.8",
            "64:ff9b::808:808",
            "2002::1",
            "ff02::1",
        ] {
            assert!(!is_public(ip(addr)), "{addr}");
        }
        for addr in ["8.8.8.8", "1.1.1.1", "2606:4700:4700::1111", "203.0.114.9"] {
            assert!(is_public(ip(addr)), "{addr}");
        }
        assert_eq!(choose_target(&[]), Target::Unresolved);
        assert_eq!(
            choose_target(&[ip("8.8.8.8"), ip("10.0.0.1")]),
            Target::Refused
        );
        assert_eq!(
            choose_target(&[ip("2606:4700:4700::1111"), ip("1.1.1.1")]),
            Target::Address(ip("1.1.1.1"))
        );
    }

    #[test]
    fn argv_is_fixed_and_ends_with_the_checked_literal() {
        assert_eq!(
            ping_argv(ip("8.8.8.8")).join(" "),
            "/usr/bin/ping -n -c 4 -W 2 -w 10 8.8.8.8"
        );
        assert_eq!(
            traceroute_argv(ip("2606:4700:4700::1111")).join(" "),
            "/usr/bin/traceroute -n -q 1 -w 2 -m 20 2606:4700:4700::1111"
        );
        assert_eq!(
            dig_argv("example.com", "MX").join(" "),
            "/usr/bin/dig +time=2 +tries=2 +noall +comments +answer -t MX example.com"
        );
    }

    #[test]
    fn ping_summary_is_parsed_or_refused() {
        let ok = "PING 8.8.8.8 (8.8.8.8) 56(84) bytes of data.\n\n--- 8.8.8.8 ping statistics ---\n4 packets transmitted, 3 received, 25% packet loss, time 3004ms\nrtt min/avg/max/mdev = 10.100/11.200/12.300/0.800 ms\n";
        assert_eq!(
            parse_ping(ok).unwrap(),
            json!({ "transmitted": 4, "received": 3, "errors": 0, "lossPercent": 25.0,
                    "rtt": { "minMs": 10.1, "avgMs": 11.2, "maxMs": 12.3 } })
        );
        let lost = "4 packets transmitted, 0 received, +4 errors, 100% packet loss, time 3004ms\n";
        assert_eq!(parse_ping(lost).unwrap()["rtt"], Value::Null);
        assert_eq!(parse_ping(lost).unwrap()["errors"], json!(4));
        assert!(parse_ping("4 packets transmitted, 3 received, 50% packet loss\n").is_none());
        assert!(parse_ping("garbage").is_none());
    }

    #[test]
    fn traceroute_hides_non_public_hops() {
        let out = "traceroute to 8.8.8.8 (8.8.8.8), 20 hops max, 60 byte packets\n 1  10.0.0.1  0.512 ms\n 2  *\n 3  8.8.8.8  9.100 ms\n";
        let parsed = parse_traceroute(out, ip("8.8.8.8")).unwrap();
        assert_eq!(parsed["reached"], json!(true));
        assert_eq!(parsed["hops"][0]["address"], Value::Null);
        assert_eq!(parsed["hops"][0]["nonPublic"], json!(true));
        assert_eq!(parsed["hops"][1]["rttMs"], Value::Null);
        assert_eq!(parsed["hops"][2]["rttMs"], json!(9.1));
        assert!(parse_traceroute(out, ip("1.1.1.1")).is_none());
        assert!(parse_traceroute(" 2  8.8.8.8  1.000 ms\n", ip("8.8.8.8")).is_none());
    }

    #[test]
    fn dig_answers_carry_the_status_and_records() {
        let out = ";; ->>HEADER<<- opcode: QUERY, status: NOERROR, id: 1\n;; flags: qr rd ra; QUERY: 1, ANSWER: 2\n\nexample.com.\t300\tIN\tMX\t10 mail.example.com.\nexample.com.\t300\tIN\tTXT\t\"v=spf1 \" \"-all\"\n";
        assert_eq!(
            parse_dig(0, out, "MX"),
            json!({ "status": "answer", "records": ["10 mail.example.com"], "truncated": false })
        );
        assert_eq!(parse_dig(0, out, "TXT")["records"], json!(["v=spf1 -all"]));
        assert_eq!(parse_dig(0, out, "A")["status"], json!("nodata"));
        let nx = ";; ->>HEADER<<- opcode: QUERY, status: NXDOMAIN, id: 2\n";
        assert_eq!(parse_dig(0, nx, "A")["status"], json!("nxdomain"));
        assert_eq!(parse_dig(9, "", "A")["status"], json!("timeout"));
        assert_eq!(parse_dig(1, "", "A")["status"], json!("failed"));
    }
}
