//! cPanel IP Blocker: per-account address blocks that every site of the account refuses at the
//! nginx edge (`deny` lines rendered by the agent). Input is an address, a CIDR block, a range
//! `a.b.c.d-e.f.g.h` or `a.b.c.d-e`, or an IPv4 prefix such as `10.`; a range becomes the exact
//! covering CIDR blocks. Loopback is refused: the edge reaches the backend through it.

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_os::validate::{
    CidrVal, IpAddrVal, IpVersion, cidr_contains, format_cidr, parse_cidr, parse_ip,
};
use xpanel_state::StateStore;
use xpanel_state::validate::panel_config_revision;

/// The renderer's bound on `deny` lines per account.
pub const MAX_ENTRIES: usize = 1000;
/// Blocks one range may expand to; any IPv4 range fits in 62.
const RANGE_BLOCKS: usize = 64;
/// Addresses taken from one host name.
pub const MAX_RESOLVED: usize = 16;

fn bits(version: IpVersion) -> u32 {
    match version {
        IpVersion::V4 => 32,
        IpVersion::V6 => 128,
    }
}

fn host_mask(version: IpVersion, prefix: u32) -> u128 {
    let host = bits(version) - prefix;
    if host == 128 {
        u128::MAX
    } else {
        (1u128 << host) - 1
    }
}

/// A plain address of one family: no zone id and no IPv4-mapped IPv6 form.
fn address(text: &str) -> Option<IpAddrVal> {
    let ip = parse_ip(text)?;
    let plain = match ip.version {
        IpVersion::V4 => !text.contains(':'),
        IpVersion::V6 => !text.contains('.') && !text.contains('%'),
    };
    plain.then_some(ip)
}

fn block(version: IpVersion, value: u128, prefix: u32) -> String {
    format_cidr(CidrVal {
        version,
        value,
        prefix: prefix as u8,
    })
}

/// Smallest list of CIDR blocks that covers exactly `start..=end`.
fn range_blocks(version: IpVersion, mut start: u128, end: u128) -> Vec<String> {
    let mut out = Vec::new();
    loop {
        let mut prefix = bits(version);
        while prefix > 0 {
            let wider = host_mask(version, prefix - 1);
            if start & wider != 0 || start.checked_add(wider).is_none_or(|last| last > end) {
                break;
            }
            prefix -= 1;
        }
        out.push(block(version, start, prefix));
        let last = start | host_mask(version, prefix);
        if last >= end || out.len() > RANGE_BLOCKS {
            return out;
        }
        start = last + 1;
    }
}

fn protected(version: IpVersion, start: u128, end: u128) -> bool {
    match version {
        IpVersion::V4 => start <= 0x7fff_ffff && end >= 0x7f00_0000,
        IpVersion::V6 => start <= 1 && end >= 1,
    }
}

fn finish(
    version: IpVersion,
    start: u128,
    end: u128,
) -> std::result::Result<Vec<String>, &'static str> {
    if start > end {
        return Err("range");
    }
    if protected(version, start, end) {
        return Err("protected_address");
    }
    let blocks = range_blocks(version, start, end);
    if blocks.len() > RANGE_BLOCKS {
        return Err("too_many");
    }
    Ok(blocks)
}

/// Canonical blocks for one input, or the field code of the refusal
/// (`address`, `range`, `too_many`, `protected_address`).
pub fn parse_input(input: &str) -> std::result::Result<Vec<String>, &'static str> {
    let value = input.trim();
    if value.is_empty()
        || value.len() > 100
        || !value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() || matches!(b, b'.' | b':' | b'/' | b'-'))
    {
        return Err("address");
    }
    if let Some(head) = value.strip_suffix('.')
        && !head.is_empty()
        && head.split('.').count() <= 3
    {
        let octets: Vec<&str> = head.split('.').collect();
        let padded = format!("{}{}", head, ".0".repeat(4 - octets.len()));
        let base = address(&padded)
            .filter(|ip| ip.version == IpVersion::V4)
            .ok_or("address")?;
        let span = host_mask(IpVersion::V4, octets.len() as u32 * 8);
        return finish(IpVersion::V4, base.value, base.value | span);
    }
    if let Some((left, right)) = value.split_once('-') {
        let start = address(left).ok_or("address")?;
        if right.contains('-') {
            return Err("address");
        }
        if start.version == IpVersion::V4
            && !right.contains('.')
            && let Ok(last) = right.parse::<u8>()
            && (right == "0" || !right.starts_with('0'))
        {
            let end = (start.value & !0xff) | u128::from(last);
            return finish(IpVersion::V4, start.value, end);
        }
        let end = address(right)
            .filter(|ip| ip.version == start.version)
            .ok_or("address")?;
        return finish(start.version, start.value, end.value);
    }
    let (ip_text, prefix_text) = match value.split_once('/') {
        Some((ip, prefix)) => (ip, Some(prefix)),
        None => (value, None),
    };
    let ip = address(ip_text).ok_or("address")?;
    let prefix = match prefix_text {
        None => bits(ip.version),
        Some(p) => p
            .parse::<u32>()
            .ok()
            .filter(|n| *n <= bits(ip.version) && (p == "0" || !p.starts_with('0')))
            .ok_or("address")?,
    };
    let start = ip.value & !host_mask(ip.version, prefix);
    finish(ip.version, start, start | host_mask(ip.version, prefix))
}

/// An address or CIDR block only (the traffic monitor's block action): no range or host name.
pub fn parse_address_or_cidr(input: &str) -> std::result::Result<Vec<String>, &'static str> {
    let value = input.trim();
    if value.contains('-') || value.ends_with('.') {
        return Err("address");
    }
    parse_input(value)
}

/// Blocks for an IP Blocker input; a host name blocks the addresses it resolves to now, as cPanel does.
pub async fn resolve_input(input: &str) -> Result<Vec<String>> {
    match parse_input(input) {
        Ok(blocks) => Ok(blocks),
        Err("address") => {
            let name =
                xpanel_core::validation::validate_domain_name(&input.trim().to_ascii_lowercase())
                    .map_err(|_| {
                    field_error(
                        "use an address, a range, a CIDR block or a host name",
                        "add",
                        "address",
                    )
                })?;
            let lookup = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                tokio::net::lookup_host((name.as_str(), 0)),
            )
            .await;
            let addresses: Vec<String> = match lookup {
                Ok(Ok(found)) => found.map(|a| a.ip().to_string()).collect(),
                _ => Vec::new(),
            };
            if addresses.is_empty() {
                return Err(field_error(
                    "the host name could not be resolved",
                    "add",
                    "unresolved",
                ));
            }
            let mut blocks = Vec::new();
            for address in addresses.iter().take(MAX_RESOLVED) {
                let one = parse_input(address).map_err(|code| {
                    field_error(
                        "the host name resolves to an address that cannot be blocked",
                        "add",
                        if code == "protected_address" {
                            code
                        } else {
                            "address"
                        },
                    )
                })?;
                for block in one {
                    if !blocks.contains(&block) {
                        blocks.push(block);
                    }
                }
            }
            Ok(blocks)
        }
        Err(code) => Err(field_error(
            "the address or range cannot be blocked",
            "add",
            code,
        )),
    }
}

fn first_last(entry: &str) -> (String, String) {
    match parse_cidr(entry) {
        Some(c) => {
            let last = c.value | host_mask(c.version, u32::from(c.prefix));
            (
                block(c.version, c.value, bits(c.version)),
                block(c.version, last, bits(c.version)),
            )
        }
        None => (entry.to_owned(), entry.to_owned()),
    }
}

/// Whether one of the saved blocks covers the address `ip`.
pub fn covers(entries: &[&str], ip: &str) -> bool {
    parse_ip(ip).is_some_and(|ip| {
        entries
            .iter()
            .filter_map(|e| parse_cidr(e))
            .any(|block| cidr_contains(block, ip))
    })
}

fn revision(aid: &str, entries: &[String]) -> String {
    panel_config_revision(&format!("ip-blocker-{aid}"), &json!(entries))
}

/// `GET /api/account/ip-blocker` (`IpBlockerView`).
pub fn view(store: &StateStore, aid: &str) -> Result<Value> {
    let extras = store.get_web_extras(aid)?;
    let entries: Vec<Value> = extras
        .ip_blocker
        .iter()
        .map(|entry| {
            let (first, last) = first_last(entry);
            json!({ "entry": entry, "first": first, "last": last })
        })
        .collect();
    Ok(json!({
        "revision": revision(aid, &extras.ip_blocker),
        "limit": MAX_ENTRIES,
        "updatedAt": extras.updated_at,
        "entries": entries,
    }))
}

pub(crate) fn field_error(message: &str, field: &str, code: &str) -> XpanelError {
    XpanelError::with_detail(
        ErrorCode::Validation,
        message,
        [
            ("stateChanged".to_owned(), json!(false)),
            (
                "fields".to_owned(),
                json!([{ "field": field, "code": code }]),
            ),
        ]
        .into(),
    )
}

pub enum Change {
    Add(Vec<String>),
    Remove(String),
}

/// Saves one add or remove against the read revision; the caller applies the generation.
pub fn change(store: &StateStore, aid: &str, expected: &str, change: Change) -> Result<Value> {
    let mut extras = store.get_web_extras(aid)?;
    if revision(aid, &extras.ip_blocker) != expected {
        return Err(XpanelError::new(
            ErrorCode::Conflict,
            "saved blocks changed; read them before saving",
        ));
    }
    match change {
        Change::Remove(entry) => {
            if !extras.ip_blocker.contains(&entry) {
                return Err(field_error(
                    "the entry is not a saved block",
                    "remove",
                    "not_found",
                ));
            }
            extras.ip_blocker.retain(|e| *e != entry);
        }
        Change::Add(entries) => {
            let mut added = Vec::new();
            for entry in entries {
                if !extras.ip_blocker.contains(&entry) && !added.contains(&entry) {
                    added.push(entry);
                }
            }
            if added.is_empty() {
                return Err(field_error(
                    "the address or range is already blocked",
                    "add",
                    "duplicate",
                ));
            }
            extras.ip_blocker.extend(added);
            if extras.ip_blocker.len() > MAX_ENTRIES {
                return Err(field_error(
                    &format!("at most {MAX_ENTRIES} blocks are saved"),
                    "add",
                    "too_many",
                ));
            }
        }
    }
    extras.updated_at = xpanel_state::now_iso_utc();
    store.save_web_extras(&extras)?;
    view(store, aid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inputs_become_the_exact_covering_blocks() {
        assert_eq!(parse_input("203.0.113.5").unwrap(), ["203.0.113.5"]);
        assert_eq!(parse_input("203.0.113.77/24").unwrap(), ["203.0.113.0/24"]);
        assert_eq!(
            parse_input("203.0.113.1-203.0.113.6").unwrap(),
            [
                "203.0.113.1",
                "203.0.113.2/31",
                "203.0.113.4/31",
                "203.0.113.6"
            ]
        );
        assert_eq!(parse_input("203.0.113.0-255").unwrap(), ["203.0.113.0/24"]);
        assert_eq!(parse_input("10.").unwrap(), ["10.0.0.0/8"]);
        assert_eq!(parse_input("10.5.").unwrap(), ["10.5.0.0/16"]);
        assert_eq!(parse_input("2001:db8::1/32").unwrap(), ["2001:db8::/32"]);
        assert_eq!(parse_input("0.0.0.0-126.255.255.255").unwrap().len(), 7);
        assert_eq!(
            parse_input("2001:db8::-2001:db8::3").unwrap(),
            ["2001:db8::/126"]
        );
    }

    #[test]
    fn a_block_covers_its_addresses_only() {
        let blocks = ["203.0.113.4/31", "2001:db8::/126"];
        assert!(covers(&blocks, "203.0.113.5") && covers(&blocks, "2001:db8::3"));
        assert!(!covers(&blocks, "203.0.113.6") && !covers(&blocks, "-"));
    }

    #[test]
    fn loopback_bad_text_and_reversed_ranges_are_refused() {
        assert_eq!(parse_input("127.0.0.1"), Err("protected_address"));
        assert_eq!(parse_input("0.0.0.0/0"), Err("protected_address"));
        assert_eq!(parse_input("::1"), Err("protected_address"));
        assert_eq!(parse_input("203.0.113.9-203.0.113.1"), Err("range"));
        assert_eq!(parse_input("203.0.113.1; deny all"), Err("address"));
        assert_eq!(parse_input("::ffff:203.0.113.1"), Err("address"));
        assert_eq!(parse_input("203.0.113.1/33"), Err("address"));
        assert_eq!(parse_input("example.com"), Err("address"));
        assert_eq!(parse_address_or_cidr("203.0.113.1-5"), Err("address"));
        assert_eq!(parse_address_or_cidr("10."), Err("address"));
        assert_eq!(
            first_last("203.0.113.0/24"),
            ("203.0.113.0".into(), "203.0.113.255".into())
        );
    }
}
