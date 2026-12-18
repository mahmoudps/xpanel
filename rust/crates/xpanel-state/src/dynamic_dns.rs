//! Account dynamic DNS credentials: one registry the API manages and the agent's `/nic/update`
//! (dyndns2) reads. Only the SHA-256 of each secret is saved; the secret is shown once.

use std::net::IpAddr;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::store::StateStore;
use crate::types::{DnsRecord, DnsRecordType, DnsZoneState};

/// The registry, relative to `<state root>/server`, saved 0600.
pub const REGISTRY_FILE: &str = "dynamic-dns.json";
/// Credentials per hosting account.
pub const LIMIT: usize = 25;
const MAX_ENTRIES: usize = 10_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DynamicDnsEntry {
    pub id: String,
    pub account_id: String,
    pub account_username: String,
    pub account_created_at: String,
    pub principal_id: String,
    pub zone: String,
    pub zone_id: String,
    pub hostname: String,
    #[serde(rename = "type")]
    pub record_type: String,
    pub record_id: String,
    pub description: String,
    pub secret_hash: String,
    pub created_at: String,
    pub updated_at: String,
    pub last_changed_at: Option<String>,
    /// The address saved to the zone but not yet confirmed applied to the host.
    pub pending_ip: Option<String>,
}

pub fn sha256_hex(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

/// `ddns_` and 22 base64url characters (16 random bytes).
pub fn is_credential_id(value: &str) -> bool {
    value.len() == 27
        && value.starts_with("ddns_")
        && value[5..]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// 43 base64url characters (32 random bytes).
pub fn is_secret(value: &str) -> bool {
    value.len() == 43
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A lowercase full DNS name with at least two labels.
pub fn is_hostname(value: &str) -> bool {
    value.len() <= 253
        && value.contains('.')
        && value.split('.').all(|label| {
            let b = label.as_bytes();
            !b.is_empty()
                && b.len() <= 63
                && b.iter()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
                && b[0] != b'-'
                && b[b.len() - 1] != b'-'
        })
}

/// Plain one-line text of at most 200 characters, trimmed.
pub fn description(value: &str) -> Result<String> {
    let bad = value.chars().count() > 200
        || value.chars().any(|c| {
            c.is_control()
                || matches!(c, '<' | '>' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        });
    if bad {
        return Err(XpanelError::new(
            ErrorCode::Validation,
            "description must be plain text of at most 200 characters",
        ));
    }
    Ok(value.trim().to_owned())
}

/// The record name inside its zone: `@` for the apex.
pub fn relative_name(zone: &str, hostname: &str) -> String {
    if hostname == zone {
        "@".to_owned()
    } else {
        hostname[..hostname.len() - zone.len() - 1].to_owned()
    }
}

pub fn record_type(value: &str) -> Option<DnsRecordType> {
    match value {
        "A" => Some(DnsRecordType::A),
        "AAAA" => Some(DnsRecordType::Aaaa),
        _ => None,
    }
}

/// The address records at `hostname` of `record_type`.
pub fn matching_records<'a>(
    zone: &'a DnsZoneState,
    hostname: &str,
    record_type: &str,
) -> Vec<&'a DnsRecord> {
    let name = relative_name(&zone.name, hostname);
    let rtype = self::record_type(record_type);
    zone.records
        .iter()
        .filter(|r| r.name == name && Some(r.r#type) == rtype)
        .collect()
}

/// A CNAME at the name would make an address record there invalid.
pub fn has_cname(zone: &DnsZoneState, hostname: &str) -> bool {
    let name = relative_name(&zone.name, hostname);
    zone.records
        .iter()
        .any(|r| r.name == name && r.r#type == DnsRecordType::Cname)
}

fn uuid_ok(value: &str) -> bool {
    uuid::Uuid::parse_str(value).is_ok() && value.len() == 36
}

fn stamp_ok(value: &str) -> bool {
    OffsetDateTime::parse(value, &Rfc3339).is_ok()
}

fn family_ok(ip: &str, rtype: &str) -> bool {
    ip.parse::<IpAddr>()
        .is_ok_and(|addr| addr.to_string() == ip && addr.is_ipv4() == (rtype == "A"))
        && record_type(rtype).is_some()
}

fn entry_ok(e: &DynamicDnsEntry) -> bool {
    is_credential_id(&e.id)
        && [&e.account_id, &e.principal_id, &e.zone_id, &e.record_id]
            .iter()
            .all(|v| uuid_ok(v))
        && xpanel_core::validation::validate_username(&e.account_username).is_ok()
        && [&e.account_created_at, &e.created_at, &e.updated_at]
            .iter()
            .all(|v| stamp_ok(v))
        && e.last_changed_at.as_deref().is_none_or(stamp_ok)
        && is_hostname(&e.zone)
        && is_hostname(&e.hostname)
        && (e.hostname == e.zone || e.hostname.ends_with(&format!(".{}", e.zone)))
        && record_type(&e.record_type).is_some()
        && e.secret_hash.len() == 64
        && e.secret_hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && description(&e.description).is_ok_and(|d| d == e.description)
        && e.pending_ip
            .as_deref()
            .is_none_or(|ip| family_ok(ip, &e.record_type))
}

fn inspect() -> XpanelError {
    XpanelError::new(
        ErrorCode::ServiceUnavailable,
        "the dynamic DNS registry requires inspection",
    )
}

/// Every credential, checked: unique ids and one credential per host name and record type.
pub fn parse(rows: Vec<DynamicDnsEntry>) -> Result<Vec<DynamicDnsEntry>> {
    if rows.len() > MAX_ENTRIES {
        return Err(inspect());
    }
    let mut ids = std::collections::BTreeSet::new();
    let mut targets = std::collections::BTreeSet::new();
    for e in &rows {
        if !entry_ok(e)
            || !ids.insert(e.id.clone())
            || !targets.insert(format!("{}:{}", e.hostname, e.record_type))
        {
            return Err(inspect());
        }
    }
    Ok(rows)
}

pub fn read(store: &StateStore) -> Result<Vec<DynamicDnsEntry>> {
    let raw: Option<Vec<DynamicDnsEntry>> = store
        .server_settings()
        .read_if_exists(REGISTRY_FILE)
        .map_err(|_| inspect())?;
    parse(raw.unwrap_or_default())
}

/// Saves the registry 0600 and reads it back; a mismatch means the write needs inspection.
/// Saves the registry under `lease`, which the caller took before reading what it changes.
pub fn write(
    store: &StateStore,
    lease: &mut crate::lock::FileWriterLease,
    rows: Vec<DynamicDnsEntry>,
) -> Result<()> {
    let rows = parse(rows)?;
    store
        .server_settings()
        .write_json_under(lease, REGISTRY_FILE, &rows)?;
    if read(store)? != rows {
        let mut err = XpanelError::new(
            ErrorCode::ServiceUnavailable,
            "the dynamic DNS registry write requires inspection",
        );
        err.detail.insert("stateChanged".to_owned(), json!(true));
        return Err(err);
    }
    Ok(())
}

/// The credentials of one hosting account's lifetime: a recreated account never inherits them.
pub fn owned_by<'a>(
    rows: &'a [DynamicDnsEntry],
    account_id: &str,
    username: &str,
    created_at: &str,
) -> Vec<&'a DynamicDnsEntry> {
    rows.iter()
        .filter(|e| {
            e.account_id == account_id
                && e.account_username == username
                && e.account_created_at == created_at
        })
        .collect()
}

/// Opaque: it changes on every saved change, a rotation included.
pub fn revision(rows: &[&DynamicDnsEntry]) -> String {
    sha256_hex(&serde_json::to_string(rows).unwrap_or_default())
}

/// What the account owner sees: never the hash.
pub fn public_entry(e: &DynamicDnsEntry) -> Value {
    json!({
        "id": e.id,
        "hostname": e.hostname,
        "zone": e.zone,
        "type": e.record_type,
        "description": e.description,
        "createdAt": e.created_at,
        "updatedAt": e.updated_at,
        "lastChangedAt": e.last_changed_at,
        "pending": e.pending_ip.is_some(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_ids_and_addresses_follow_the_dyndns2_contract() {
        assert!(is_hostname("home.example.com") && !is_hostname("example"));
        assert!(!is_hostname("Home.example.com") && !is_hostname("-a.example.com"));
        assert!(is_credential_id("ddns_AAAAAAAAAAAAAAAAAAAAAA"));
        assert!(!is_credential_id("ddns_AAAA") && !is_credential_id("ddns_AAAAAAAAAAAAAAAAAAAAA!"));
        assert_eq!(relative_name("example.com", "example.com"), "@");
        assert_eq!(relative_name("example.com", "a.b.example.com"), "a.b");
        assert!(family_ok("192.0.2.1", "A") && !family_ok("192.0.2.1", "AAAA"));
        assert!(family_ok("2001:db8::1", "AAAA") && !family_ok("2001:0db8::1", "AAAA"));
        assert!(description("<b>").is_err());
        assert_eq!(description("  home router ").unwrap(), "home router");
    }
}
