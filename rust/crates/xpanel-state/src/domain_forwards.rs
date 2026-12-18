//! WHM Domain Forwarding: a domain no account hosts answers with a 301 to a URL. Each forward
//! owns one pool address, so its nginx server needs no hosted site; a certificate without an
//! account adds the same 301 on 443. The API saves the list, the agent renders and certifies it.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::validate::validate_domain_name;

/// Saved forwards, relative to the server scope.
pub const DOMAIN_FORWARDS_FILE: &str = "ops-domain-forwards.json";
pub const DOMAIN_FORWARDS_MAX: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DomainForward {
    pub domain: String,
    pub url: String,
    pub ip: String,
    pub created_at: String,
}

fn invalid(message: &str, reason: &str) -> XpanelError {
    let mut e = XpanelError::new(ErrorCode::Validation, message);
    e.detail.insert("stateChanged".into(), Value::Bool(false));
    e.detail
        .insert("reason".into(), Value::String(reason.into()));
    e
}

/// An http(s) URL that is safe inside an nginx `return` directive: quotes, `$`, `;`, braces and
/// whitespace are refused, never escaped into another target.
pub fn validate_forward_url(value: &str) -> Result<String> {
    let bad = || {
        invalid(
            "the forward target must be an http or https URL",
            "forward_url_invalid",
        )
    };
    if value.len() > 2000
        || !value.bytes().all(|b| (0x21..=0x7e).contains(&b))
        || value.contains(['"', '\'', '\\', '$', ';', '{', '}', '<', '>', '^', '`', '|'])
    {
        return Err(bad());
    }
    let rest = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"))
        .ok_or_else(bad)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => authority.split(':').next().unwrap_or_default(),
    };
    if host.is_empty() || authority.contains('@') {
        return Err(bad());
    }
    Ok(value.to_owned())
}

/// The saved list: nothing saved is empty; anything else must be canonical.
pub fn parse_forwards(raw: Option<&Value>) -> Result<Vec<DomainForward>> {
    let Some(raw) = raw else {
        return Ok(Vec::new());
    };
    let unreadable = || {
        invalid(
            "the saved domain forwards are invalid; restore them before changing them",
            "server_setting_invalid",
        )
    };
    let list: Vec<DomainForward> = raw
        .get("forwards")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .ok_or_else(unreadable)?;
    if list.len() > DOMAIN_FORWARDS_MAX {
        return Err(unreadable());
    }
    let mut seen = std::collections::BTreeSet::new();
    for f in &list {
        if validate_domain_name(&f.domain)? != f.domain
            || validate_forward_url(&f.url).is_err()
            || f.ip.parse::<std::net::Ipv4Addr>().is_err()
            || !seen.insert(f.domain.as_str())
        {
            return Err(unreadable());
        }
    }
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forward_urls_refuse_what_would_escape_the_return_directive() {
        assert!(validate_forward_url("https://example.org/landing?a=1").is_ok());
        assert!(validate_forward_url("http://[2001:db8::1]:8080/").is_ok());
        for bad in [
            "ftp://example.org",
            "https://",
            "https://user:pw@example.org/",
            "https://example.org/$host",
            "https://example.org/a;return",
            "https://example.org/ a",
            "https://example.org/\"x",
        ] {
            assert!(validate_forward_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn saved_forwards_must_be_canonical_and_unique() {
        let one = serde_json::json!({ "domain": "old.example.org", "url": "https://new.example.org/", "ip": "203.0.113.40", "createdAt": "2026-12-16T00:00:00.000Z" });
        assert_eq!(parse_forwards(None).unwrap(), vec![]);
        assert_eq!(
            parse_forwards(Some(&serde_json::json!({ "forwards": [one] })))
                .unwrap()
                .len(),
            1
        );
        assert!(parse_forwards(Some(&serde_json::json!({ "forwards": [one, one] }))).is_err());
        let mut v6 = one.clone();
        v6["ip"] = "2001:db8::1".into();
        assert!(parse_forwards(Some(&serde_json::json!({ "forwards": [v6] }))).is_err());
    }
}
