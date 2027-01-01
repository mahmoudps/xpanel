//! What an account settles for the mail of each of its domains: the MTA-STS policy for mail that
//! comes in, whether the reports of other mail servers are collected, and the text that ends each
//! message sent. One file per account, `mail/domains.json`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::mail_policy::is_host;
use crate::mta_sts::{MAX_AGE, MAX_MX, Mode, Policy};

/// The address in front of the domain that takes the reports of other mail servers.
pub const REPORTS: &str = "mail-reports";
/// The mail user of an account that keeps the collected reports until they are read.
const REPORTS_BOX: &str = "reports.xpanel.invalid";
pub const REPORTS_QUOTA_MB: u64 = 128;
/// A policy holds one day at least, so that a mistake is over soon, and one year at most.
pub const MIN_HOLD: u32 = 86_400;
pub const FOOTER_MAX: usize = 4000;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct MailDomains {
    pub domains: BTreeMap<String, MailDomain>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct MailDomain {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tls: Option<TlsPolicy>,
    pub reports: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub footer: Option<Footer>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TlsPolicy {
    /// `none` once it was switched off: senders that kept the former one learn it this way.
    pub mode: Mode,
    /// The mail servers, for a domain whose DNS zone is elsewhere.
    #[serde(default)]
    pub mx: Vec<String>,
    /// Seconds a sender keeps the policy.
    pub max_age: u32,
    /// When a policy that was switched off can go, in seconds since 1970.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ends: Option<u64>,
    /// Until when others may keep a policy this one took the place of, in seconds since 1970.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Footer {
    pub enabled: bool,
    pub text: String,
}

impl MailDomain {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Whether the values are ones the renderers take; `Err` names the field.
    pub fn check(&self) -> Result<(), &'static str> {
        if let Some(tls) = &self.tls {
            if !(MIN_HOLD..=MAX_AGE).contains(&tls.max_age) {
                return Err("maxAge");
            }
            if tls.mx.len() > MAX_MX || !tls.mx.iter().all(|name| is_host(name)) {
                return Err("mx");
            }
        }
        if let Some(footer) = &self.footer {
            let text = &footer.text;
            let clean = !text.chars().any(|c| c.is_control() && c != '\n');
            if text.len() > FOOTER_MAX || !clean || (footer.enabled && text.trim().is_empty()) {
                return Err("text");
            }
        }
        Ok(())
    }

    /// The policy that is published now, over the mail servers `zone` names when it is here.
    pub fn policy(&self, zone: Vec<String>, now: u64) -> Option<Policy> {
        let tls = self.tls.as_ref()?;
        if tls.mode == Mode::None && tls.ends.is_none_or(|ends| ends <= now) {
            return None;
        }
        let mx = if zone.is_empty() {
            tls.mx.clone()
        } else {
            zone
        };
        (tls.mode == Mode::None || !mx.is_empty()).then_some(Policy {
            mode: tls.mode,
            mx,
            max_age: tls.max_age,
        })
    }
}

/// `mta-sts.<domain>`, where the policy is served.
pub fn policy_host(domain: &str) -> String {
    format!("mta-sts.{domain}")
}

/// `mail-reports@<domain>`.
pub fn report_address(domain: &str) -> String {
    format!("{REPORTS}@{domain}")
}

/// The hidden mail user behind the report addresses of an account's domains. It has the account's
/// id, which stays when the user name changes.
pub fn report_box(account_id: &str) -> String {
    format!("in@{account_id}.{REPORTS_BOX}")
}

/// A mail server as an MX record of `zone` names it, without the final dot.
pub fn mx_name(content: &str, zone: &str) -> Option<String> {
    let content = content.trim().to_ascii_lowercase();
    let zone = zone.trim_end_matches('.');
    let name = match content.strip_suffix('.') {
        Some(name) => name.to_owned(),
        None if content.contains('.') => content,
        None => format!("{content}.{zone}"),
    };
    is_host(&name).then_some(name)
}

/// The mail servers `zone` names for a domain, the first choice first: `mx` holds the owner, the
/// content and the preference of its MX records.
pub fn mail_servers<'r>(
    domain: &str,
    zone: &str,
    mx: impl Iterator<Item = (&'r str, &'r str, Option<u16>)>,
) -> Vec<String> {
    let owner = match domain.strip_suffix(zone) {
        Some("") => "@",
        Some(label) if label.ends_with('.') => label.trim_end_matches('.'),
        _ => return Vec::new(),
    };
    let own = mx.filter(|(name, ..)| name.eq_ignore_ascii_case(owner));
    let mut names: Vec<(u16, String)> = own
        .filter_map(|(_, content, first)| Some((first.unwrap_or(10), mx_name(content, zone)?)))
        .collect();
    names.sort();
    let mut servers: Vec<String> = Vec::new();
    for (_, name) in names {
        if !servers.contains(&name) && servers.len() < MAX_MX {
            servers.push(name);
        }
    }
    servers
}

/// The `_mta-sts` record of a policy. Its id follows the text, so a change of the mail servers in
/// the zone is a new policy without anybody saying so.
pub fn policy_record(policy: &Policy) -> String {
    let digest = Sha256::digest(policy.text().as_bytes());
    let id: String = digest[..10].iter().map(|b| format!("{b:02x}")).collect();
    format!("v=STSv1; id={id}")
}

/// `existing`, a record that names who gets reports, with `address` among them. `fresh` is the
/// record where there is none.
fn with_receiver(existing: Option<&str>, fresh: &str, address: &str) -> String {
    let ours = format!("mailto:{address}");
    let record = existing.map_or(fresh, |r| r.trim().trim_end_matches(';').trim_end());
    let is_rua = |tag: &str| {
        let key = tag.split('=').next().unwrap_or_default();
        key.trim().eq_ignore_ascii_case("rua")
    };
    let mut tags: Vec<String> = record.split(';').map(str::to_owned).collect();
    match tags.iter_mut().find(|tag| is_rua(tag)) {
        Some(tag) if tag.to_ascii_lowercase().contains(&ours) => {}
        Some(tag) => {
            let more = tag.contains("mailto:") || tag.contains("https:");
            *tag = format!("{}{}{ours}", tag.trim_end(), if more { "," } else { "" });
        }
        None => tags.push(format!(" rua={ours}")),
    }
    tags.join(";")
}

/// The `_smtp._tls` record that asks for TLS reports.
pub fn tls_report_record(existing: Option<&str>, domain: &str) -> String {
    with_receiver(existing, "v=TLSRPTv1", &report_address(domain))
}

/// The `_dmarc` record that asks for DMARC reports; the policy in it stays as it is.
pub fn dmarc_record(existing: Option<&str>, domain: &str) -> String {
    with_receiver(existing, "v=DMARC1; p=none", &report_address(domain))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn domain(mode: Mode, ends: Option<u64>) -> MailDomain {
        MailDomain {
            tls: Some(TlsPolicy {
                mode,
                mx: vec!["mx.other.test".into()],
                max_age: MIN_HOLD,
                ends,
                held: None,
            }),
            ..MailDomain::default()
        }
    }

    #[test]
    fn a_policy_follows_the_zone_and_is_taken_back_before_it_goes() {
        let zone = || vec!["mail.a.test".to_owned()];
        let on = domain(Mode::Testing, None);
        assert_eq!(on.policy(zone(), 5).unwrap().mx, ["mail.a.test"]);
        assert_eq!(on.policy(vec![], 5).unwrap().mx, ["mx.other.test"]);
        let off = domain(Mode::None, Some(10));
        assert_eq!(off.policy(zone(), 9).unwrap().mode, Mode::None);
        assert_eq!(off.policy(zone(), 10), None);
        let record = |mx: &str| policy_record(&on.policy(vec![mx.into()], 5).unwrap());
        assert_eq!(record("mail.a.test"), record("mail.a.test"));
        assert_ne!(record("mail.a.test"), record("mx2.a.test"));
        let said = [record("mail.a.test")];
        assert_eq!(crate::mta_sts::record_id(&said).unwrap().len(), 20);
    }

    #[test]
    fn a_report_address_joins_the_record_there_is() {
        let ours = "mailto:mail-reports@a.test";
        assert_eq!(
            dmarc_record(None, "a.test"),
            format!("v=DMARC1; p=none; rua={ours}")
        );
        let strict = "v=DMARC1; p=reject; rua=mailto:me@a.test; adkim=s;";
        let joined = dmarc_record(Some(strict), "a.test");
        assert_eq!(
            joined,
            format!("v=DMARC1; p=reject; rua=mailto:me@a.test,{ours}; adkim=s")
        );
        assert_eq!(dmarc_record(Some(&joined), "a.test"), joined);
        assert_eq!(
            tls_report_record(None, "a.test"),
            format!("v=TLSRPTv1; rua={ours}")
        );
    }

    #[test]
    fn names_of_mail_servers_are_read_as_the_zone_means_them() {
        assert_eq!(mx_name("mail", "a.test").unwrap(), "mail.a.test");
        assert_eq!(mx_name("MX.b.test.", "a.test").unwrap(), "mx.b.test");
        assert_eq!(mx_name("mx.b.test", "a.test").unwrap(), "mx.b.test");
        assert_eq!(mx_name(".", "a.test"), None);
    }

    #[test]
    fn settings_out_of_range_are_named() {
        let mut d = domain(Mode::Enforce, None);
        assert_eq!(d.check(), Ok(()));
        d.tls.as_mut().unwrap().max_age = 60;
        assert_eq!(d.check(), Err("maxAge"));
        d.tls = None;
        let footer = |enabled, text: &str| {
            Some(Footer {
                enabled,
                text: text.to_owned(),
            })
        };
        d.footer = footer(true, " \n");
        assert_eq!(d.check(), Err("text"));
        d.footer = footer(true, "شركة المثال\nسجل 123");
        assert_eq!(d.check(), Ok(()));
        assert!(serde_json::from_str::<MailDomain>(r#"{"other":1}"#).is_err());
    }
}
