//! DNS cluster members as both ends check them: the panel before it saves a member, the host
//! agent before it calls one or answers one.

use std::net::IpAddr;

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};

/// The version of the member calls under `/api/cluster/dns/`.
pub const PROTOCOL: u64 = 1;
/// The largest rendered zone a member sends or takes.
pub const MAX_ZONE_BYTES: usize = 1024 * 1024;
const ROLES: [&str; 3] = ["standalone", "synchronize", "write-only"];
pub const TOKEN_PREFIX: &str = "xpdc_";

fn unchanged(code: ErrorCode, message: &str, reason: Option<&str>) -> XpanelError {
    let mut err = XpanelError::new(code, message);
    err.detail.insert("stateChanged".to_owned(), json!(false));
    if let Some(r) = reason {
        err.detail.insert("reason".to_owned(), json!(r));
    }
    err
}

fn invalid(message: &str) -> XpanelError {
    unchanged(ErrorCode::Validation, message, None)
}

/// Fully qualified, because the name is the TLS server name of the member.
pub fn member_name(v: &Value) -> Result<String> {
    v.as_str()
        .map(str::to_ascii_lowercase)
        .filter(|n| n.contains('.') && xpanel_core::validation::validate_domain_name(n).is_ok())
        .ok_or_else(|| invalid("the member name must be a full host name"))
}

pub fn member_address(v: &Value) -> Result<String> {
    v.as_str()
        .and_then(|a| a.parse::<IpAddr>().ok())
        .map(|a| a.to_string())
        .ok_or_else(|| invalid("the member address must be one IP address"))
}

pub fn member_port(v: &Value) -> Result<u16> {
    v.as_u64()
        .filter(|p| (1..=65535).contains(p))
        .map(|p| p as u16)
        .ok_or_else(|| invalid("the member port must be 1 to 65535"))
}

pub fn is_hex64(v: &str) -> bool {
    v.len() == 64
        && v.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// SHA-256 of the member's DER SubjectPublicKeyInfo, so a renewal that keeps the key keeps the pin.
pub fn member_pin(v: &Value) -> Result<String> {
    v.as_str()
        .filter(|p| is_hex64(p))
        .map(str::to_owned)
        .ok_or_else(|| invalid("the TLS pin must be 64 lowercase hexadecimal characters"))
}

pub fn is_token(v: &str) -> bool {
    v.strip_prefix(TOKEN_PREFIX).is_some_and(|t| {
        t.len() == 43
            && t.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    })
}

pub fn member_token(v: &Value) -> Result<String> {
    v.as_str()
        .filter(|t| is_token(t))
        .map(str::to_owned)
        .ok_or_else(|| invalid("the member token is not a cluster token"))
}

pub fn member_role(v: &Value) -> Result<String> {
    v.as_str()
        .filter(|r| ROLES.contains(r))
        .map(str::to_owned)
        .ok_or_else(|| invalid("the member role must be standalone, synchronize or write-only"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn members_are_checked_field_by_field() {
        assert_eq!(
            member_name(&json!("NS2.Example.com")).unwrap(),
            "ns2.example.com"
        );
        assert!(member_name(&json!("ns2")).is_err());
        assert_eq!(
            member_address(&json!("2001:db8:0::2")).unwrap(),
            "2001:db8::2"
        );
        assert!(member_address(&json!("192.0.2.2:53")).is_err());
        assert!(member_port(&json!(0)).is_err() && member_port(&json!(2087)).is_ok());
        assert!(
            member_pin(&json!("A".repeat(64))).is_err()
                && member_pin(&json!("a".repeat(64))).is_ok()
        );
        assert!(is_token(&format!("xpdc_{}", "-".repeat(43))) && !is_token("xpdc_short"));
        assert_eq!(
            member_token(&json!("xp_x")).unwrap_err().detail["stateChanged"],
            false
        );
        assert!(member_role(&json!("primary")).is_err());
    }
}
