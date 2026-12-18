//! Standalone reverse-proxy projects of one account: proxy-only sites on their own host names,
//! saved by the account owner in the account's state folder and rendered by
//! the agent into the account's nginx site file. This module owns the saved record and its checks;
//! the API writes it and the compiler reads it through the same parser.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

use crate::time_util::parse_iso_millis;
use crate::types::{HostHeaderMode, ProxyHeader, ProxyOptions};
use crate::validate::{
    AddressClass, UpstreamHostKind, assert_proxy_options, classify_ip, is_domain_name,
    is_proxy_rule_path, parse_upstream,
};

pub const PROJECTS_MAX: usize = 32;
pub const RULES_MAX: usize = 32;
pub const DOMAINS_MAX: usize = 16;
pub const NAME_MAX: usize = 64;
pub const NOTE_MAX: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProxyProjectsFile {
    pub rules_version: u8,
    pub projects: Vec<ProxyProject>,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProxyProject {
    pub id: String,
    pub account_id: String,
    pub name: String,
    pub domains: Vec<String>,
    pub note: String,
    pub ssl: ProxyProjectSsl,
    pub cache: bool,
    pub gzip: bool,
    pub rules: Vec<ProxyProjectRule>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProxyProjectSsl {
    pub enabled: bool,
    pub certificate_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProxyProjectRule {
    pub id: String,
    pub path: String,
    pub target: String,
    /// The public address a host name target resolved to when it was saved: nginx connects to it
    /// and never resolves the name again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_address: Option<String>,
    pub websocket: bool,
    pub host_header: HostHeaderMode,
    pub headers: Vec<ProxyHeader>,
}

impl ProxyProjectRule {
    pub fn options(&self) -> ProxyOptions {
        ProxyOptions {
            websocket: self.websocket,
            host_header: self.host_header,
            headers: self.headers.clone(),
        }
    }
}

pub fn is_uuid(v: &str) -> bool {
    let b = v.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_digit() || (b'a'..=b'f').contains(c),
        })
}

/// Printable text: no control characters.
pub fn is_plain_text(v: &str) -> bool {
    !v.chars().any(|c| c.is_control())
}

pub fn is_timestamp(v: &str) -> bool {
    v.len() <= 40 && parse_iso_millis(v).is_some()
}

/// The saved record, or `None` for anything but a canonical one.
pub fn parse_file(raw: &Value) -> Option<ProxyProjectsFile> {
    let file: ProxyProjectsFile = serde_json::from_value(raw.clone()).ok()?;
    let mut ids = BTreeSet::new();
    let valid = file.rules_version == 1
        && file.projects.len() <= PROJECTS_MAX
        && is_timestamp(&file.updated_at)
        && file
            .projects
            .iter()
            .all(|p| ids.insert(p.id.as_str()) && valid_project(p));
    valid.then_some(file)
}

fn valid_project(p: &ProxyProject) -> bool {
    let mut paths = BTreeSet::new();
    let mut names = BTreeSet::new();
    is_uuid(&p.id)
        && is_uuid(&p.account_id)
        && (1..=NAME_MAX).contains(&p.name.chars().count())
        && is_plain_text(&p.name)
        && p.note.chars().count() <= NOTE_MAX
        && is_plain_text(&p.note)
        && (1..=DOMAINS_MAX).contains(&p.domains.len())
        && p.domains
            .iter()
            .all(|d| is_domain_name(d) && names.insert(d.as_str()))
        && p.ssl.certificate_id.as_deref().is_none_or(is_uuid)
        && (1..=RULES_MAX).contains(&p.rules.len())
        && p.rules
            .iter()
            .all(|r| paths.insert(r.path.as_str()) && valid_rule(r))
        && is_timestamp(&p.created_at)
        && is_timestamp(&p.updated_at)
}

fn valid_rule(r: &ProxyProjectRule) -> bool {
    let Ok(upstream) = parse_upstream(&r.target, "proxy rule target") else {
        return false;
    };
    is_uuid(&r.id)
        && is_proxy_rule_path(&r.path)
        && upstream.path.is_empty()
        && assert_proxy_options(&r.options()).is_ok_and(|o| o == r.options())
        && match &r.pinned_address {
            None => true,
            Some(pinned) => {
                upstream.host_kind == UpstreamHostKind::Name
                    && classify_ip(pinned) == AddressClass::Public
            }
        }
}

/// Who owns each host name on this server: an account's sites and DNS zones, and the server's own
/// names (its hostname, management hosts and WHM domain forwards, owner `None`). A proxy project
/// may take a name only when the most specific owned name equal to it or above it is its own
/// account's, or when nobody owns any.
#[derive(Debug, Clone, Default)]
pub struct NameOwners(BTreeMap<String, Option<String>>);

impl NameOwners {
    /// Adds a name (a leading `*.` counts as the name itself); a name two owners claim belongs to
    /// the server, so neither account's project can take it.
    pub fn add(&mut self, name: &str, owner: Option<&str>) {
        let name = name.trim().trim_end_matches('.').to_ascii_lowercase();
        let name = name.strip_prefix("*.").unwrap_or(&name).to_owned();
        if name.is_empty() {
            return;
        }
        let owner = owner.map(str::to_owned);
        let slot = self.0.entry(name).or_insert_with(|| owner.clone());
        if *slot != owner {
            *slot = None;
        }
    }

    /// Whether `name` equals or sits under a name owned by anyone but `account_id`.
    pub fn taken_from(&self, name: &str, account_id: &str) -> bool {
        let mut rest = name;
        loop {
            if let Some(owner) = self.0.get(rest) {
                return owner.as_deref() != Some(account_id);
            }
            match rest.split_once('.') {
                Some((_, parent)) => rest = parent,
                None => return false,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_most_specific_owner_decides_a_name() {
        let mut owners = NameOwners::default();
        owners.add("victim.com", Some("a"));
        owners.add("*.Shop.Example.org", Some("b"));
        owners.add("panel.host.net", None);
        owners.add("own.victim.com", Some("b"));
        assert!(owners.taken_from("victim.com", "b"));
        assert!(owners.taken_from("shop.victim.com", "b"));
        assert!(!owners.taken_from("shop.victim.com", "a"));
        assert!(!owners.taken_from("api.own.victim.com", "b"));
        assert!(owners.taken_from("api.own.victim.com", "a"));
        assert!(!owners.taken_from("x.shop.example.org", "b"));
        assert!(owners.taken_from("panel.host.net", "a"));
        assert!(owners.taken_from("a.panel.host.net", "a"));
        assert!(!owners.taken_from("notvictim.com", "b"));
        assert!(!owners.taken_from("host.net", "b"));
        owners.add("own.victim.com", Some("c"));
        assert!(owners.taken_from("own.victim.com", "b"));
    }

    fn record() -> Value {
        json!({
            "rulesVersion": 1,
            "updatedAt": "2026-12-16T10:00:00.000Z",
            "projects": [{
                "id": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
                "accountId": "44444444-4444-4444-8444-444444444444",
                "name": "API",
                "domains": ["api.example.com"],
                "note": "",
                "ssl": { "enabled": false, "certificateId": null },
                "cache": true,
                "gzip": true,
                "rules": [{
                    "id": "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
                    "path": "/",
                    "target": "https://backend.example.net",
                    "pinnedAddress": "203.0.113.7",
                    "websocket": true,
                    "hostHeader": "client",
                    "headers": []
                }],
                "createdAt": "2026-12-16T10:00:00.000Z",
                "updatedAt": "2026-12-16T10:00:00.000Z"
            }]
        })
    }

    #[test]
    fn canonical_records_parse_and_anything_else_is_refused() {
        let file = parse_file(&record()).expect("canonical record");
        assert_eq!(
            file.projects[0].rules[0].pinned_address.as_deref(),
            Some("203.0.113.7")
        );
        assert_eq!(serde_json::to_value(&file).unwrap(), record());

        let mut extra = record();
        extra["projects"][0]["owner"] = json!("x");
        assert!(parse_file(&extra).is_none(), "unknown keys are refused");
        let mut private_pin = record();
        private_pin["projects"][0]["rules"][0]["pinnedAddress"] = json!("10.0.0.5");
        assert!(
            parse_file(&private_pin).is_none(),
            "a pin is a public address"
        );
        let mut upper = record();
        upper["projects"][0]["domains"] = json!(["API.example.com"]);
        assert!(parse_file(&upper).is_none(), "domains are canonical");
        let mut no_rules = record();
        no_rules["projects"][0]["rules"] = json!([]);
        assert!(parse_file(&no_rules).is_none(), "a project keeps one rule");
        let mut path = record();
        path["projects"][0]["rules"][0]["target"] = json!("https://backend.example.net/x");
        assert!(parse_file(&path).is_none(), "targets carry no path");
    }
}
