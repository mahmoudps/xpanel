//! Mail quality page (WHM): the hosted mail domains and the server's sending identity, and the
//! check targets the agent resolves with DNS (`/host/mail-quality/check`).

use std::collections::BTreeSet;
use std::net::IpAddr;

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_state::{
    DnsRecord, DnsRecordType, DnsZoneState, MailOutboundMode, MutationOptions, StateSnapshot,
    StateStore,
};

pub const MAX_CHECK: usize = 50;
const MAX_DOMAINS: usize = 2000;

/// Private, loopback, link-local, CGNAT and multicast ranges; such a sender has no public PTR.
fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => {
            let o = a.octets();
            !(a.is_private()
                || a.is_loopback()
                || a.is_link_local()
                || a.is_multicast()
                || a.is_unspecified()
                || o[0] == 0
                || o[0] == 100 && (o[1] & 0xc0) == 64
                || o[0] >= 224)
        }
        IpAddr::V6(a) => {
            let s = a.segments()[0];
            !(a.is_loopback()
                || a.is_unspecified()
                || a.is_multicast()
                || (s & 0xfe00) == 0xfc00
                || (s & 0xffc0) == 0xfe80)
        }
    }
}

fn hostname(snapshot: &StateSnapshot) -> String {
    snapshot
        .server
        .as_ref()
        .map(|s| s.settings.hostname.to_ascii_lowercase())
        .unwrap_or_else(|| "localhost.localdomain".to_string())
}

/// The server's public addresses, NAT public address first.
fn server_addresses(snapshot: &StateSnapshot) -> Vec<(String, u8)> {
    let mut out = Vec::new();
    for ip in snapshot.ip_pool.iter().flatten() {
        if let Some(public) = &ip.public_address {
            out.push((public.clone(), ip.version));
        }
        out.push((ip.address.clone(), ip.version));
    }
    out
}

/// `GET /api/server/mail-quality`: hosted mail domains and the server's sending identity.
pub fn overview(store: &StateStore) -> Result<Value> {
    let snapshot = store.read_snapshot()?;
    let host = hostname(&snapshot);
    let helo = snapshot
        .mail_ip_config
        .as_ref()
        .and_then(|c| c.default_helo.clone())
        .unwrap_or_else(|| host.clone());
    let addresses: Vec<Value> = server_addresses(&snapshot)
        .into_iter()
        .map(|(a, v)| json!({ "address": a, "version": v, "public": a.parse().is_ok_and(is_public) }))
        .collect();
    let mut rows: Vec<Value> = Vec::new();
    for dom in &snapshot.domains {
        let name = dom.name.to_ascii_lowercase();
        let suffix = format!("@{name}");
        let mailboxes = snapshot
            .service_users
            .iter()
            .filter(|u| {
                u.account_id == dom.account_id
                    && u.services.email
                    && u.login.to_ascii_lowercase().ends_with(&suffix)
            })
            .count();
        let account = snapshot.accounts.iter().find(|a| a.id == dom.account_id);
        let zone = snapshot.zones.iter().any(|z| {
            name.eq_ignore_ascii_case(&z.name)
                || name.ends_with(&format!(".{}", z.name.to_ascii_lowercase()))
        });
        rows.push(json!({ "domain": name, "account": account.map_or("", |a| a.username.as_str()), "mailboxes": mailboxes, "zone": zone }));
    }
    rows.sort_by(|a, b| a["domain"].as_str().cmp(&b["domain"].as_str()));
    let truncated = rows.len() > MAX_DOMAINS;
    rows.truncate(MAX_DOMAINS);
    Ok(
        json!({ "hostname": host, "helo": helo, "addresses": addresses, "domains": rows, "truncated": truncated, "maxCheck": MAX_CHECK }),
    )
}

/// `POST /api/server/mail-quality/check`: the check targets of the requested hosted domains, with
/// the addresses and HELO name each domain sends with under the saved outbound mail IP mode.
pub fn targets(store: &StateStore, body: &Value) -> Result<Value> {
    let requested: Vec<String> = body["domains"]
        .as_array()
        .filter(|d| (1..=MAX_CHECK).contains(&d.len()))
        .and_then(|d| {
            d.iter()
                .map(|v| v.as_str().map(str::to_ascii_lowercase))
                .collect::<Option<_>>()
        })
        .ok_or_else(|| {
            XpanelError::new(
                ErrorCode::Validation,
                format!("choose 1 to {MAX_CHECK} domains to check"),
            )
        })?;
    let snapshot = store.read_snapshot()?;
    let host = hostname(&snapshot);
    let pool = server_addresses(&snapshot);
    let primary = |v: u8| {
        snapshot
            .ip_pool
            .iter()
            .flatten()
            .filter(|ip| ip.version == v)
            .max_by_key(|ip| ip.is_primary)
            .map(|ip| {
                ip.public_address
                    .clone()
                    .unwrap_or_else(|| ip.address.clone())
            })
    };
    let mut local: BTreeSet<String> = pool.iter().map(|(a, _)| a.clone()).collect();
    local.extend(snapshot.accounts.iter().map(|a| a.ipv4.clone()));
    let mut out = Vec::new();
    for name in requested.iter().collect::<BTreeSet<_>>() {
        let dom = snapshot
            .domains
            .iter()
            .find(|d| d.name.eq_ignore_ascii_case(name))
            .ok_or_else(|| {
                XpanelError::new(
                    ErrorCode::Validation,
                    "only domains hosted on this server can be checked",
                )
            })?;
        let acc = snapshot.accounts.iter().find(|a| a.id == dom.account_id);
        let cfg = snapshot.mail_ip_config.as_ref();
        let (mut v4, mut v6, mut helo) = (
            cfg.and_then(|c| c.default_ipv4.clone())
                .or_else(|| primary(4)),
            cfg.and_then(|c| c.default_ipv6.clone())
                .or_else(|| primary(6)),
            cfg.and_then(|c| c.default_helo.clone())
                .unwrap_or_else(|| host.clone()),
        );
        match (cfg.map(|c| &c.mode), acc) {
            (Some(&MailOutboundMode::AccountIp), Some(a)) => {
                v4 = Some(a.ipv4.clone());
                v6 = a.ipv6.clone().or(v6);
                helo = format!("mail.{name}");
            }
            (Some(&MailOutboundMode::DomainIp), Some(a)) => {
                v4 = dom.ipv4.clone().or_else(|| Some(a.ipv4.clone()));
                v6 = dom.ipv6.clone().or_else(|| a.ipv6.clone()).or(v6);
                helo = format!("mail.{name}");
            }
            _ => {}
        }
        if let Some(o) = cfg.and_then(|c| {
            c.domain_overrides
                .iter()
                .find(|o| o.domain_name.eq_ignore_ascii_case(name))
        }) {
            v4 = o.ipv4.clone().or(v4);
            v6 = o.ipv6.clone().or(v6);
            helo = o.helo_hostname.clone().unwrap_or(helo);
        }
        let sending: Vec<String> = [v4, v6]
            .into_iter()
            .flatten()
            .filter(|a| a.parse().is_ok_and(is_public))
            .collect();
        out.push(json!({ "domain": name, "sending": sending, "helo": helo.to_ascii_lowercase(), "hostname": host, "local": local }));
    }
    Ok(json!({ "targets": out }))
}

/// The zone record owner relative to `domain`: `@` for the apex.
fn owner(name: &str, domain: &str) -> String {
    let n = name.trim_end_matches('.').to_ascii_lowercase();
    if n == "@" || n == domain {
        return "@".to_string();
    }
    n.strip_suffix(&format!(".{domain}"))
        .map_or(n.clone(), str::to_owned)
}

/// `POST /api/dns/email-auth/batch`: publishes the DKIM key the host signs with and, where the
/// zone has none, an SPF record for the primary IPv4 address and a quarantine DMARC policy.
/// `material` is the verified public key of each domain the route read from the agent.
pub fn email_auth_batch(
    store: &StateStore,
    params: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    let domains: Vec<String> = params["domains"]
        .as_array()
        .map(|d| {
            d.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let ipv4 = match params["ipv4"].as_str() {
        Some(a) => Some(
            a.parse::<std::net::Ipv4Addr>()
                .map_err(|_| {
                    XpanelError::new(ErrorCode::Validation, "SPF IPv4 address is invalid")
                })?
                .to_string(),
        ),
        None => store
            .read_snapshot()?
            .ip_pool
            .iter()
            .flatten()
            .find(|ip| ip.version == 4 && ip.is_primary)
            .map(|ip| ip.address.clone()),
    };
    let mut zones = Vec::new();
    let mut provisioned = Vec::new();
    for domain in &domains {
        let material = &params["material"][domain];
        let (Some(selector), Some(pem)) = (
            material["selector"].as_str(),
            material["publicKeyPem"].as_str(),
        ) else {
            return Err(XpanelError::new(
                ErrorCode::PreconditionFailed,
                "verified DKIM signing material is unavailable",
            ));
        };
        let key: String = pem
            .lines()
            .filter(|l| !l.starts_with("-----"))
            .collect::<Vec<_>>()
            .concat();
        if !pem.contains("BEGIN PUBLIC KEY")
            || key.len() < 300
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'=')
            || !selector
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(XpanelError::new(
                ErrorCode::PreconditionFailed,
                "verified DKIM signing material is unavailable",
            ));
        }
        // a hosted domain without a zone gets one, owned by the domain's account
        let mut zone = match store.get_zone(domain)? {
            Some(z) => z,
            None => {
                let owner = store.get_domain(domain)?.ok_or_else(|| {
                    XpanelError::new(
                        ErrorCode::NotFound,
                        format!("DNS zone \"{domain}\" not found"),
                    )
                })?;
                DnsZoneState {
                    id: uuid::Uuid::new_v4().to_string(),
                    account_id: Some(owner.account_id),
                    name: domain.clone(),
                    serial: 0,
                    records: Vec::new(),
                    replica: None,
                }
            }
        };
        let dkim_name = format!("{selector}._domainkey");
        let txt = |r: &DnsRecord, name: &str| {
            r.r#type == DnsRecordType::Txt && owner(&r.name, domain) == name
        };
        let spf = zone
            .records
            .iter()
            .find(|r| txt(r, "@") && r.content.to_ascii_lowercase().starts_with("v=spf1"))
            .map(|r| r.content.clone());
        let dmarc = zone
            .records
            .iter()
            .find(|r| txt(r, "_dmarc"))
            .map(|r| r.content.clone());
        let dkim = format!("v=DKIM1; k=rsa; p={key}");
        let old = zone.records.iter().find(|r| txt(r, &dkim_name)).cloned();
        zone.records.retain(|r| !txt(r, &dkim_name));
        let record = |name: &str, content: &str, id: Option<String>, ttl: u32| DnsRecord {
            id: id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            zone: zone.name.clone(),
            name: name.to_string(),
            r#type: DnsRecordType::Txt,
            ttl,
            content: content.to_string(),
            priority: None,
        };
        let mut added = vec![record(
            &dkim_name,
            &dkim,
            old.as_ref().map(|r| r.id.clone()),
            old.as_ref().map_or(14400, |r| r.ttl),
        )];
        let spf = match spf {
            Some(s) => s,
            None => {
                let ip = ipv4.as_deref().ok_or_else(|| {
                    XpanelError::new(
                        ErrorCode::PreconditionFailed,
                        "a primary IPv4 address is required to publish SPF",
                    )
                })?;
                let s = format!("v=spf1 a mx ip4:{ip} ~all");
                added.push(record("@", &s, None, 14400));
                s
            }
        };
        let dmarc = match dmarc {
            Some(d) => d,
            None => {
                let d = format!("v=DMARC1; p=quarantine; rua=mailto:postmaster@{domain}");
                added.push(record("_dmarc", &d, None, 14400));
                d
            }
        };
        zone.records.extend(added);
        zone.serial = zone.serial.saturating_add(1);
        zones.push(zone);
        provisioned.push(json!({ "domain": domain, "spf": spf, "dkim": dkim, "dmarc": dmarc }));
    }
    // every domain is checked before any zone changes
    for zone in &zones {
        store.upsert_zone(zone, opts)?;
    }
    Ok(json!({ "provisioned": provisioned, "nativeApplied": true }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_owner_is_relative_to_the_domain() {
        assert_eq!(owner("example.com.", "example.com"), "@");
        assert_eq!(owner("_dmarc.example.com", "example.com"), "_dmarc");
        assert_eq!(owner("x._domainkey", "example.com"), "x._domainkey");
    }

    #[test]
    fn reserved_ranges_are_not_public() {
        for ip in [
            "10.0.0.1",
            "100.64.1.1",
            "127.0.0.1",
            "192.168.1.1",
            "fe80::1",
            "fd00::1",
        ] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
        assert!(is_public("192.0.2.1".parse().unwrap()));
        assert!(is_public("2001:db8::1".parse().unwrap()));
    }
}
