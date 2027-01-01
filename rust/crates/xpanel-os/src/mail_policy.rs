//! Server mail policy: the twelve saved sections of the WHM mail pages (inbound spam, greylisting,
//! scanner startup, country filter, SMTP relay, BCC copies, bulk-sending limits, outbound holds,
//! Postfix and Dovecot server settings, domain routing, extra main.cf parameters and the encryption
//! other domains ask for).
//!
//! Each section is saved as one file under `server/mailx/<section>.json`; a section without a
//! file is not managed and its parameters keep the host value. The renderer turns the saved
//! sections into main.cf parameters (merged into the managed main.cf block), owned lookup tables,
//! the Dovecot server file and the spam filter's own files.

use std::collections::{BTreeMap, BTreeSet};
use std::net::{Ipv4Addr, Ipv6Addr};

use serde_json::{Map, Value, json};

use crate::RenderedFile;
use crate::types::{DovecotSyntax, XpanelOsProfile};

pub const SECTIONS: [&str; 12] = [
    "spam",
    "relay",
    "bcc",
    "marketing",
    "server",
    "routing",
    "spamd",
    "country",
    "advanced",
    "greylist",
    "outbound",
    "delivery",
];

pub fn is_section(name: &str) -> bool {
    SECTIONS.contains(&name)
}

/// The saved file of one section, relative to the server scope.
pub fn section_path(section: &str) -> String {
    format!("mailx/{section}.json")
}

pub const MARKER: &str =
    "# Managed by xPanel mail policy. Changes here are replaced on the next apply.";

const LIMIT_BLOCKED_DOMAINS: usize = 500;
const LIMIT_BCC_RULES: usize = 500;
const LIMIT_ROUTING_DOMAINS: usize = 2000;
const LIMIT_ALLOWED_IPS: usize = 32;
const LIMIT_ADVANCED_KEYS: usize = 64;
const LIMIT_COUNTRIES: usize = 249;
const LIMIT_GREYLIST_DOMAINS: usize = 5000;
const LIMIT_OUTBOUND_SENDERS: usize = 5000;
const RBL_MAX: usize = 16;

/// The policy a section has while it is not saved.
pub fn defaults(section: &str) -> Value {
    match section {
        "spam" => {
            json!({ "enabled": true, "rejectScore": 15, "headerScore": 6, "greylistScore": 4, "blockedDomains": [] })
        }
        "relay" => json!({ "enabled": false, "host": null, "port": 587, "username": null }),
        "bcc" => json!({ "alwaysBcc": null, "recipient": [], "sender": [] }),
        // Postfix defaults (postconf(5)): no client rate limits, 1000 recipients, no delay, concurrency 20, 60s window.
        "marketing" => {
            json!({ "messageRateLimit": 0, "recipientRateLimit": 0, "recipientsPerMessage": 1000, "destinationRateDelay": 0, "destinationConcurrency": 20, "rateWindow": 60 })
        }
        "server" => {
            json!({ "postfix": {}, "dovecot": {}, "rbl": null, "certificates": { "smtp": null, "submission": null, "imap": null } })
        }
        "routing" | "greylist" => json!({ "domains": [] }),
        // spamd(1) defaults: loopback only, one child, 200 connections per child, 30 s TCP and 300 s child timeouts.
        "spamd" => {
            json!({ "allowedIps": ["127.0.0.1", "::1"], "maxConnPerChild": 200, "children": 1, "timeoutTcp": 30, "timeoutChild": 300 })
        }
        "country" => json!({ "blocked": [] }),
        "advanced" => json!({ "postfix": {} }),
        "outbound" => json!({ "senders": [], "uids": [] }),
        "delivery" => json!({ "mtaSts": false }),
        _ => Value::Null,
    }
}

type Checked<T> = std::result::Result<T, String>;

fn bad<T>(field: &str) -> Checked<T> {
    Err(field.to_string())
}

fn exact<'a>(v: &'a Value, keys: &[&str], field: &str) -> Checked<&'a Map<String, Value>> {
    match v.as_object() {
        Some(o) if o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k)) => Ok(o),
        _ => bad(field),
    }
}

fn flag(v: &Value, field: &str) -> Checked<bool> {
    v.as_bool().ok_or_else(|| field.to_string())
}

fn int(v: &Value, min: i64, max: i64, field: &str) -> Checked<i64> {
    v.as_i64()
        .filter(|n| (min..=max).contains(n))
        .ok_or_else(|| field.to_string())
}

/// Scores use half steps so the rendered rspamd and SpamAssassin text is exact.
fn score(v: &Value, field: &str) -> Checked<f64> {
    match v.as_f64() {
        Some(n) if n > 0.0 && n <= 100.0 && (n * 2.0).fract() == 0.0 => Ok(n),
        _ => bad(field),
    }
}

fn list<'a>(v: &'a Value, max: usize, field: &str) -> Checked<&'a Vec<Value>> {
    match v.as_array() {
        Some(a) if a.len() <= max => Ok(a),
        _ => bad(field),
    }
}

fn unique(items: &[String], field: &str) -> Checked<()> {
    let set: BTreeSet<&String> = items.iter().collect();
    if set.len() == items.len() {
        Ok(())
    } else {
        bad(field)
    }
}

fn strings(
    v: &Value,
    max: usize,
    field: &str,
    valid: impl Fn(&str) -> bool,
) -> Checked<Vec<String>> {
    let out = list(v, max, field)?
        .iter()
        .map(|i| match i.as_str() {
            Some(s) if valid(s) => Ok(s.to_string()),
            _ => bad(field),
        })
        .collect::<Checked<Vec<String>>>()?;
    unique(&out, field)?;
    Ok(out)
}

fn is_label(l: &str) -> bool {
    !l.is_empty()
        && l.len() <= 63
        && l.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !l.starts_with('-')
        && !l.ends_with('-')
}

/// A lowercase dotted host name.
pub fn is_host(v: &str) -> bool {
    let labels: Vec<&str> = v.split('.').collect();
    v.len() <= 253
        && labels.len() >= 2
        && labels
            .iter()
            .all(|l| is_label(l) && !(l.starts_with("xn--") && l.len() < 5))
}

/// A lowercase mailbox address whose local part cannot read as an option or a path.
pub fn is_address(v: &str) -> bool {
    let Some((local, domain)) = v.split_once('@') else {
        return false;
    };
    let lb = local.as_bytes();
    (3..=254).contains(&v.len())
        && !local.is_empty()
        && local.len() <= 64
        && (lb[0].is_ascii_lowercase() || lb[0].is_ascii_digit())
        && local.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'+' | b'-')
        })
        && !local.ends_with('.')
        && !local.contains("..")
        && is_host(domain)
}

fn is_ipv4(v: &str) -> bool {
    v.parse::<Ipv4Addr>().is_ok_and(|a| a.to_string() == v)
}

fn is_ipv6(v: &str) -> bool {
    !v.bytes().any(|b| b.is_ascii_uppercase()) && v.parse::<Ipv6Addr>().is_ok()
}

fn prefix(v: &str, max: u32) -> bool {
    (v == "0" || !v.starts_with('0')) && v.parse::<u32>().is_ok_and(|n| n <= max)
}

/// mynetworks syntax (postconf(5)): a.b.c.d/n or [ipv6]/n.
pub fn is_cidr(v: &str) -> bool {
    let Some((net, len)) = v.rsplit_once('/') else {
        return false;
    };
    match net.strip_prefix('[').and_then(|n| n.strip_suffix(']')) {
        Some(v6) => is_ipv6(v6) && prefix(len, 128),
        None => is_ipv4(net) && prefix(len, 32),
    }
}

fn count(v: &str, min: u64, max: u64) -> bool {
    (v == "0" || !v.starts_with('0'))
        && v.len() <= 10
        && v.bytes().all(|b| b.is_ascii_digit())
        && v.parse::<u64>().is_ok_and(|n| (min..=max).contains(&n))
}

/// Lists keep one canonical form (", " separated) so a value reads back unchanged.
fn list_of(v: &str, min: usize, max: usize, item: impl Fn(&str) -> bool) -> bool {
    let parts: Vec<&str> = if v.is_empty() {
        vec![]
    } else {
        v.split(", ").collect()
    };
    let set: BTreeSet<&&str> = parts.iter().collect();
    (min..=max).contains(&parts.len()) && parts.iter().all(|p| item(p)) && set.len() == parts.len()
}

/// TLS protocol floors as exclusion lists, which every supported Postfix release reads.
pub const TLS_PROTOCOLS: [(&str, &str); 4] = [
    ("TLSv1", "!SSLv2, !SSLv3"),
    ("TLSv1.1", "!SSLv2, !SSLv3, !TLSv1"),
    ("TLSv1.2", "!SSLv2, !SSLv3, !TLSv1, !TLSv1.1"),
    ("TLSv1.3", "!SSLv2, !SSLv3, !TLSv1, !TLSv1.1, !TLSv1.2"),
];

fn protocol_floor(v: &str) -> Option<usize> {
    TLS_PROTOCOLS.iter().position(|(_, p)| *p == v)
}

/// Postfix keys the server section edits directly; `smtpd_client_restrictions` and
/// `mailbox_size_limit` are rendered from `rbl` and `message_size_limit`.
pub const SERVER_POSTFIX_KEYS: [&str; 25] = [
    "myhostname",
    "mydomain",
    "myorigin",
    "smtpd_banner",
    "inet_interfaces",
    "inet_protocols",
    "mynetworks",
    "smtpd_helo_required",
    "smtpd_tls_protocols",
    "smtpd_tls_mandatory_protocols",
    "smtpd_tls_ciphers",
    "smtpd_tls_mandatory_ciphers",
    "smtpd_tls_exclude_ciphers",
    "smtp_tls_security_level",
    "smtp_tls_protocols",
    "smtp_tls_mandatory_protocols",
    "smtp_tls_ciphers",
    "tls_preempt_cipherlist",
    "message_size_limit",
    "smtpd_client_connection_rate_limit",
    "smtpd_client_connection_count_limit",
    "smtpd_client_event_limit_exceptions",
    "default_destination_recipient_limit",
    "smtp_destination_concurrency_limit",
    "default_process_limit",
];

fn server_postfix_valid(key: &str, v: &str) -> bool {
    let ip = |s: &str| is_ipv4(s) || is_ipv6(s);
    match key {
        "myhostname" | "mydomain" => is_host(v),
        "myorigin" => ["$myhostname", "$mydomain", "/etc/mailname"].contains(&v) || is_host(v),
        // RFC 5321 4.2: the greeting starts with the server's name.
        "smtpd_banner" => v.strip_prefix("$myhostname ESMTP").is_some_and(|rest| {
            rest.is_empty()
                || rest.strip_prefix(' ').is_some_and(|r| {
                    let words: Vec<&str> = r.split(' ').collect();
                    words.len() <= 6
                        && words.iter().all(|w| {
                            (1..=32).contains(&w.len())
                                && w.bytes()
                                    .all(|b| b.is_ascii_alphanumeric() || b"$()._/-".contains(&b))
                        })
                })
        }),
        "inet_interfaces" => v == "all" || v == "loopback-only" || list_of(v, 1, 16, ip),
        "inet_protocols" => ["all", "ipv4", "ipv6", "ipv4, ipv6"].contains(&v),
        "mynetworks" => list_of(v, 1, 64, is_cidr),
        "smtpd_helo_required" | "tls_preempt_cipherlist" => v == "yes" || v == "no",
        "smtpd_tls_protocols"
        | "smtpd_tls_mandatory_protocols"
        | "smtp_tls_protocols"
        | "smtp_tls_mandatory_protocols" => protocol_floor(v).is_some(),
        "smtpd_tls_ciphers" | "smtpd_tls_mandatory_ciphers" | "smtp_tls_ciphers" => {
            v == "medium" || v == "high"
        }
        "smtpd_tls_exclude_ciphers" => list_of(v, 0, 32, |i| {
            (1..=32).contains(&i.len())
                && i.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'-')
        }),
        "smtp_tls_security_level" => ["none", "may", "encrypt"].contains(&v),
        "message_size_limit" => count(v, 1_048_576, 2_147_483_647),
        "smtpd_client_connection_rate_limit" => count(v, 0, 1_000_000),
        "smtpd_client_connection_count_limit" => count(v, 0, 10_000),
        "smtpd_client_event_limit_exceptions" => v == "$mynetworks" || list_of(v, 0, 64, is_cidr),
        "default_destination_recipient_limit" => count(v, 1, 100_000),
        "smtp_destination_concurrency_limit" => count(v, 1, 1000),
        "default_process_limit" => count(v, 1, 10_000),
        _ => false,
    }
}

const SERVER_DOVECOT_KEYS: [&str; 4] = [
    "protocols",
    "ssl_min_protocol",
    "ssl_cipher_list",
    "ssl_prefer_server_ciphers",
];

fn server_dovecot_valid(key: &str, v: &str) -> bool {
    match key {
        // lmtp carries every delivery, so it always stays; one mail-client protocol remains.
        "protocols" => {
            let items: Vec<&str> = v.split(' ').collect();
            let set: BTreeSet<&&str> = items.iter().collect();
            set.len() == items.len()
                && items
                    .iter()
                    .all(|i| ["imap", "pop3", "lmtp", "sieve"].contains(i))
                && items.contains(&"lmtp")
                && (items.contains(&"imap") || items.contains(&"pop3"))
        }
        "ssl_min_protocol" => ["TLSv1", "TLSv1.1", "TLSv1.2", "TLSv1.3"].contains(&v),
        "ssl_cipher_list" => {
            (1..=512).contains(&v.len())
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"!:+@._-".contains(&b))
        }
        "ssl_prefer_server_ciphers" => v == "yes" || v == "no",
        _ => false,
    }
}

/// main.cf parameters other sections or the managed block own; the advanced editor never sets them.
const OWNED_KEYS: [&str; 42] = [
    "relayhost",
    "smtp_sasl_auth_enable",
    "smtp_sasl_password_maps",
    "smtp_sasl_security_options",
    "smtp_sasl_tls_security_options",
    "smtp_tls_policy_maps",
    "always_bcc",
    "recipient_bcc_maps",
    "sender_bcc_maps",
    "smtpd_data_restrictions",
    "header_checks",
    "cleanup_service_name",
    "smtpd_client_message_rate_limit",
    "smtpd_client_recipient_rate_limit",
    "smtpd_recipient_limit",
    "default_destination_rate_delay",
    "default_destination_concurrency_limit",
    "anvil_rate_time_unit",
    "smtpd_client_restrictions",
    "mailbox_size_limit",
    "relay_domains",
    "relay_recipient_maps",
    "virtual_mailbox_domains",
    "virtual_alias_domains",
    "virtual_mailbox_maps",
    "virtual_alias_maps",
    "virtual_transport",
    "transport_maps",
    "recipient_delimiter",
    "smtpd_sasl_auth_enable",
    "smtpd_sasl_type",
    "smtpd_sasl_path",
    "smtpd_sender_login_maps",
    "smtpd_recipient_restrictions",
    "smtpd_milters",
    "non_smtpd_milters",
    "milter_protocol",
    "milter_default_action",
    "smtpd_tls_cert_file",
    "smtpd_tls_key_file",
    "smtpd_tls_security_level",
    "smtpd_tls_auth_only",
];

/// Extra main.cf parameters the advanced editor may set: not owned elsewhere and not one that
/// runs programs, selects delivery agents or moves Postfix's own files and identities.
pub fn is_advanced_key(key: &str) -> bool {
    let denied_parts = ["command", "transport"];
    let denied_suffix = [
        "_directory",
        "_directories",
        "_path",
        "_owner",
        "_group",
        "_privs",
        "_environment",
    ];
    let denied_prefix = ["multi_instance_", "maillog_file", "tls_config_"];
    let denied = [
        "alias_maps",
        "alias_database",
        "luser_relay",
        "allow_mail_to_files",
        "allow_mail_to_commands",
        "sendmail_path",
        "master_service_disable",
        "default_database_type",
        "sender_dependent_default_transport_maps",
    ];
    let b = key.as_bytes();
    (2..=64).contains(&key.len())
        && b[0].is_ascii_lowercase()
        && key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        && !SERVER_POSTFIX_KEYS.contains(&key)
        && !OWNED_KEYS.contains(&key)
        && !denied_parts.iter().any(|p| key.contains(p))
        && !denied_suffix.iter().any(|s| key.ends_with(s))
        && !denied_prefix.iter().any(|p| key.starts_with(p))
        && !denied.contains(&key)
}

/// One printable line without edge spaces, so the value cannot open a new parameter.
pub fn is_advanced_value(v: &str) -> bool {
    v.len() <= 1024
        && v.bytes().all(|b| (0x20..=0x7e).contains(&b))
        && !v.starts_with(' ')
        && !v.ends_with(' ')
}

/// postmap(5) input: the password is the rest of the line, so no control characters or edge spaces.
pub fn is_relay_password(v: &str) -> bool {
    (1..=256).contains(&v.len()) && is_advanced_value(v)
}

fn settings_of(
    v: &Value,
    keys: &[&str],
    valid: impl Fn(&str, &str) -> bool,
    field: &str,
) -> Checked<Map<String, Value>> {
    let o = v.as_object().ok_or_else(|| field.to_string())?;
    if o.keys().any(|k| !keys.contains(&k.as_str())) {
        return bad(field);
    }
    // canonical key order, so an equal policy always serializes (and hashes) the same
    let mut out = Map::new();
    for key in keys {
        if let Some(item) = o.get(*key) {
            match item.as_str() {
                Some(s) if valid(key, s) => {
                    out.insert((*key).to_string(), json!(s));
                }
                _ => return bad(key),
            }
        }
    }
    Ok(out)
}

fn certificate(v: &Value, field: &str) -> Checked<Value> {
    match v {
        Value::Null => Ok(Value::Null),
        Value::String(s)
            if (1..=64).contains(&s.len())
                && s != "default"
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') =>
        {
            Ok(json!(s))
        }
        _ => bad(field),
    }
}

fn bcc_rules(v: &Value) -> Checked<Vec<Value>> {
    let mut seen = BTreeSet::new();
    list(v, LIMIT_BCC_RULES, "rules")?
        .iter()
        .map(|item| {
            let r = exact(item, &["match", "copyTo"], "rule")?;
            let m = r["match"].as_str().unwrap_or("");
            let domain_key = m.strip_prefix('@').is_some_and(is_host);
            if !domain_key && !is_address(m) {
                return bad("match");
            }
            let copy = r["copyTo"]
                .as_str()
                .filter(|c| is_address(c))
                .ok_or("copyTo")?;
            if m == copy {
                return bad("copyTo");
            }
            if !seen.insert(m.to_string()) {
                return bad("match");
            }
            Ok(json!({ "match": m, "copyTo": copy }))
        })
        .collect()
}

/// Validates one section's policy and returns it in canonical form; the error names the field.
pub fn parse(section: &str, v: &Value) -> Checked<Value> {
    match section {
        "spam" => {
            let r = exact(
                v,
                &[
                    "enabled",
                    "rejectScore",
                    "headerScore",
                    "greylistScore",
                    "blockedDomains",
                ],
                "spam",
            )?;
            let reject = score(&r["rejectScore"], "rejectScore")?;
            let header = score(&r["headerScore"], "headerScore")?;
            let grey = match &r["greylistScore"] {
                Value::Null => None,
                g => Some(score(g, "greylistScore")?),
            };
            if header >= reject || grey.is_some_and(|g| g >= header) {
                return bad("scoreOrder");
            }
            Ok(json!({
                "enabled": flag(&r["enabled"], "enabled")?,
                "rejectScore": r["rejectScore"], "headerScore": r["headerScore"], "greylistScore": r["greylistScore"],
                "blockedDomains": strings(&r["blockedDomains"], LIMIT_BLOCKED_DOMAINS, "blockedDomains", is_host)?,
            }))
        }
        "relay" => {
            let r = exact(v, &["enabled", "host", "port", "username"], "relay")?;
            let enabled = flag(&r["enabled"], "enabled")?;
            let host = match &r["host"] {
                Value::Null => None,
                Value::String(h) if is_host(h) => Some(h.clone()),
                _ => return bad("host"),
            };
            // smtp(8) port 465 needs the global smtp_tls_wrappermode; STARTTLS ports only.
            let port = int(&r["port"], 1, 65535, "port")?;
            if port == 465 {
                return bad("port");
            }
            let username = match &r["username"] {
                Value::Null => None,
                Value::String(u)
                    if (1..=128).contains(&u.len())
                        && u.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._@+=-".contains(&b)) =>
                {
                    Some(u.clone())
                }
                _ => return bad("username"),
            };
            if enabled && host.is_none() {
                return bad("host");
            }
            Ok(json!({ "enabled": enabled, "host": host, "port": port, "username": username }))
        }
        "delivery" => {
            let r = exact(v, &["mtaSts"], "delivery")?;
            Ok(json!({ "mtaSts": flag(&r["mtaSts"], "mtaSts")? }))
        }
        "bcc" => {
            let r = exact(v, &["alwaysBcc", "recipient", "sender"], "bcc")?;
            let always = match &r["alwaysBcc"] {
                Value::Null => Value::Null,
                Value::String(a) if is_address(a) => json!(a),
                _ => return bad("alwaysBcc"),
            };
            Ok(
                json!({ "alwaysBcc": always, "recipient": bcc_rules(&r["recipient"])?, "sender": bcc_rules(&r["sender"])? }),
            )
        }
        "marketing" => {
            let r = exact(
                v,
                &[
                    "messageRateLimit",
                    "recipientRateLimit",
                    "recipientsPerMessage",
                    "destinationRateDelay",
                    "destinationConcurrency",
                    "rateWindow",
                ],
                "marketing",
            )?;
            Ok(json!({
                "messageRateLimit": int(&r["messageRateLimit"], 0, 1_000_000, "messageRateLimit")?,
                "recipientRateLimit": int(&r["recipientRateLimit"], 0, 1_000_000, "recipientRateLimit")?,
                "recipientsPerMessage": int(&r["recipientsPerMessage"], 1, 100_000, "recipientsPerMessage")?,
                "destinationRateDelay": int(&r["destinationRateDelay"], 0, 3600, "destinationRateDelay")?,
                "destinationConcurrency": int(&r["destinationConcurrency"], 1, 1000, "destinationConcurrency")?,
                "rateWindow": int(&r["rateWindow"], 60, 86400, "rateWindow")?,
            }))
        }
        "server" => {
            let r = exact(v, &["postfix", "dovecot", "rbl", "certificates"], "server")?;
            let postfix = settings_of(
                &r["postfix"],
                &SERVER_POSTFIX_KEYS,
                server_postfix_valid,
                "postfix",
            )?;
            let dovecot = settings_of(
                &r["dovecot"],
                &SERVER_DOVECOT_KEYS,
                server_dovecot_valid,
                "dovecot",
            )?;
            let rbl = match &r["rbl"] {
                Value::Null => Value::Null,
                z => json!(strings(z, RBL_MAX, "rbl", is_host)?),
            };
            // the mandatory floor never sits below the opportunistic one
            let floor = |k: &str| {
                postfix
                    .get(k)
                    .and_then(Value::as_str)
                    .and_then(protocol_floor)
            };
            if let (Some(general), Some(mandatory)) = (
                floor("smtpd_tls_protocols"),
                floor("smtpd_tls_mandatory_protocols"),
            ) && mandatory < general
            {
                return bad("smtpd_tls_mandatory_protocols");
            }
            // mynetworks clients relay without signing in: wider than /8 (IPv4) or /16 (IPv6) is an open relay
            if let Some(nets) = postfix.get("mynetworks").and_then(Value::as_str)
                && nets.split(", ").any(|n| {
                    let len: u32 = n
                        .rsplit_once('/')
                        .and_then(|(_, l)| l.parse().ok())
                        .unwrap_or(0);
                    len < if n.starts_with('[') { 16 } else { 8 }
                })
            {
                return bad("mynetworks");
            }
            let c = exact(
                &r["certificates"],
                &["smtp", "submission", "imap"],
                "certificates",
            )?;
            Ok(json!({
                "postfix": postfix, "dovecot": dovecot, "rbl": rbl,
                "certificates": {
                    "smtp": certificate(&c["smtp"], "certificates.smtp")?,
                    "submission": certificate(&c["submission"], "certificates.submission")?,
                    "imap": certificate(&c["imap"], "certificates.imap")?,
                },
            }))
        }
        "routing" => {
            let r = exact(v, &["domains"], "routing")?;
            let mut rows: Vec<Value> = list(&r["domains"], LIMIT_ROUTING_DOMAINS, "domains")?
                .iter()
                .map(|item| {
                    let keys: &[&str] = if item.get("auto").is_some() {
                        &["domain", "mode", "auto"]
                    } else {
                        &["domain", "mode"]
                    };
                    let row = exact(item, keys, "domain")?;
                    let mode = row["mode"]
                        .as_str()
                        .filter(|m| ["local", "backup", "remote"].contains(m))
                        .ok_or("mode")?;
                    let auto = row.get("auto").map_or(Ok(false), |a| flag(a, "auto"))?;
                    // a local row without auto is the default, so it is never stored
                    if mode == "local" && !auto {
                        return bad("mode");
                    }
                    let domain = row["domain"]
                        .as_str()
                        .filter(|d| is_host(d))
                        .ok_or("domain")?;
                    Ok(json!({ "domain": domain, "mode": mode, "auto": auto }))
                })
                .collect::<Checked<_>>()?;
            rows.sort_by(|a, b| a["domain"].as_str().cmp(&b["domain"].as_str()));
            if rows.windows(2).any(|w| w[0]["domain"] == w[1]["domain"]) {
                return bad("domain");
            }
            Ok(json!({ "domains": rows }))
        }
        "spamd" => {
            let r = exact(
                v,
                &[
                    "allowedIps",
                    "maxConnPerChild",
                    "children",
                    "timeoutTcp",
                    "timeoutChild",
                ],
                "spamd",
            )?;
            let ips = strings(&r["allowedIps"], LIMIT_ALLOWED_IPS, "allowedIps", |i| {
                is_ipv4(i)
                    || is_ipv6(i)
                    || is_cidr(i)
                    || i.rsplit_once('/')
                        .is_some_and(|(a, l)| is_ipv6(a) && prefix(l, 128))
            })?;
            Ok(json!({
                "allowedIps": ips,
                "maxConnPerChild": int(&r["maxConnPerChild"], 1, 100_000, "maxConnPerChild")?,
                "children": int(&r["children"], 1, 64, "children")?,
                "timeoutTcp": int(&r["timeoutTcp"], 0, 3600, "timeoutTcp")?,
                "timeoutChild": int(&r["timeoutChild"], 1, 86400, "timeoutChild")?,
            }))
        }
        "country" => {
            let r = exact(v, &["blocked"], "country")?;
            let mut blocked = strings(&r["blocked"], LIMIT_COUNTRIES, "blocked", |c| {
                c.len() == 2 && c.bytes().all(|b| b.is_ascii_uppercase())
            })?;
            blocked.sort();
            Ok(json!({ "blocked": blocked }))
        }
        "advanced" => {
            let r = exact(v, &["postfix"], "advanced")?;
            let p = r["postfix"]
                .as_object()
                .filter(|p| p.len() <= LIMIT_ADVANCED_KEYS)
                .ok_or("postfix")?;
            let mut out = Map::new();
            let sorted: BTreeMap<&String, &Value> = p.iter().collect();
            for (k, val) in sorted {
                if !is_advanced_key(k) {
                    return bad("key");
                }
                let s = val
                    .as_str()
                    .filter(|s| is_advanced_value(s))
                    .ok_or("value")?;
                out.insert(k.clone(), json!(s));
            }
            Ok(json!({ "postfix": out }))
        }
        "greylist" => {
            let r = exact(v, &["domains"], "greylist")?;
            let mut domains = strings(&r["domains"], LIMIT_GREYLIST_DOMAINS, "domains", is_host)?;
            domains.sort();
            Ok(json!({ "domains": domains }))
        }
        "outbound" => {
            let r = exact(v, &["senders", "uids"], "outbound")?;
            let mut senders = strings(&r["senders"], LIMIT_OUTBOUND_SENDERS, "senders", |s| {
                is_address(s) || is_host(s)
            })?;
            senders.sort();
            let mut uids = list(&r["uids"], LIMIT_OUTBOUND_SENDERS, "uids")?
                .iter()
                .map(|u| int(u, 1000, 2_147_483_647, "uids"))
                .collect::<Checked<Vec<i64>>>()?;
            uids.sort_unstable();
            if uids.windows(2).any(|w| w[0] == w[1]) {
                return bad("uids");
            }
            Ok(json!({ "senders": senders, "uids": uids }))
        }
        _ => bad("section"),
    }
}

pub const LIMIT_ARCHIVE_DOMAINS: usize = 200;
pub const RETENTION_MAX_DAYS: i64 = 3650;

/// An account's archive rules: per own domain, the mailbox that receives a copy of incoming
/// and/or outgoing mail and how many days the copies are kept (0 keeps them).
pub fn parse_archive(v: &Value) -> Checked<Value> {
    let r = exact(v, &["domains"], "archive")?;
    let mut rows: Vec<Value> = list(&r["domains"], LIMIT_ARCHIVE_DOMAINS, "domains")?
        .iter()
        .map(|item| {
            let row = exact(
                item,
                &["domain", "mailbox", "incoming", "outgoing", "retentionDays"],
                "domain",
            )?;
            let domain = row["domain"]
                .as_str()
                .filter(|d| is_host(d))
                .ok_or("domain")?;
            let mailbox = row["mailbox"]
                .as_str()
                .filter(|m| is_address(m) && m.ends_with(&format!("@{domain}")))
                .ok_or("mailbox")?;
            Ok(json!({
                "domain": domain, "mailbox": mailbox,
                "incoming": flag(&row["incoming"], "incoming")?,
                "outgoing": flag(&row["outgoing"], "outgoing")?,
                "retentionDays": int(&row["retentionDays"], 0, RETENTION_MAX_DAYS, "retentionDays")?,
            }))
        })
        .collect::<Checked<_>>()?;
    rows.sort_by(|a, b| a["domain"].as_str().cmp(&b["domain"].as_str()));
    if rows.windows(2).any(|w| w[0]["domain"] == w[1]["domain"]) {
        return bad("domain");
    }
    Ok(json!({ "domains": rows }))
}

/// Whether an account's archive row can be served: the account is active and still owns the
/// domain and the archive mailbox (`eligible`), or the first reason it cannot.
pub fn archive_admission(active: bool, owns_domain: bool, has_mailbox: bool) -> &'static str {
    match (active, owns_domain, has_mailbox) {
        (false, _, _) => "account-inactive",
        (_, false, _) => "domain-missing",
        (_, _, false) => "mailbox-missing",
        _ => "eligible",
    }
}

/// The saved sections a render reads.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MailPolicy {
    pub sections: BTreeMap<String, Value>,
    pub relay_password: Option<String>,
    /// Each account's parsed archive policy, by account id.
    pub archives: BTreeMap<String, Value>,
    /// The networks of the blocked countries, resolved by the agent from the installed GeoIP
    /// database; `None` while no country is blocked.
    pub country: Option<CountryTable>,
    /// The saved spam settings of the account of each domain that has some.
    pub account_spam: BTreeMap<String, Value>,
}

impl MailPolicy {
    /// The domains whose mail another server keeps: their saved mode is `remote` or `backup`.
    pub fn elsewhere(&self) -> BTreeSet<&str> {
        self.sections
            .get("routing")
            .and_then(|r| r["domains"].as_array())
            .into_iter()
            .flatten()
            .filter(|row| row["mode"] != "local")
            .filter_map(|row| row["domain"].as_str())
            .collect()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CountryTable {
    /// The database release the networks come from (`YYYY-MM`).
    pub month: String,
    pub networks: Vec<String>,
}

pub const COUNTRY_TABLE: &str = "country_block";
const COUNTRY_REJECT: &str = "REJECT 5.7.1 Mail from this network location is not accepted here";

/// The table's first line after the marker: the blocked countries and the database month, so a
/// status read compares it without walking the database.
pub fn country_header(blocked: &[String], month: &str) -> String {
    format!("# xpanel-country {month} {}", blocked.join(","))
}

impl MailPolicy {
    pub fn is_empty(&self) -> bool {
        self.sections.is_empty() && self.archives.is_empty()
    }
    fn get(&self, section: &str) -> Option<&Value> {
        self.sections.get(section)
    }
}

/// The spam filter the host runs, observed when the generation is compiled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpamEngine {
    Rspamd,
    /// `dir` holds `local.cf`; `unit` is `spamassassin.service` or `spamd.service`.
    SpamAssassin {
        dir: String,
        unit: String,
    },
}

/// rspamd's milter proxy worker (MILTER_README address).
pub const RSPAMD_MILTER: &str = "inet:localhost:11332";
pub const RSPAMD_WORKER: &str = "/etc/rspamd/local.d/worker-normal.inc";
pub const RSPAMD_SETTINGS: &str = "/etc/rspamd/local.d/settings.conf";
/// Where rspamd takes orders. The packaged port answers every user of the server without a
/// password, with the history of everyone's mail; this socket answers rspamd's own user and root.
pub const RSPAMD_CONTROLLER: &str = "/run/rspamd/xpanel-controller.sock";
/// The private Redis of the filter: what it delays, what it learned and what it saw.
pub const SPAM_STORE_UNIT: &str = "xpanel-spam-store.service";
const SPAM_STORE_SOCKET: &str = "/run/xpanel-spam/store.sock";
const SPAM_STORE_MB: u32 = 64;
const RSPAMD_LOCAL: &str = "/etc/rspamd/local.d";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyFile {
    pub section: &'static str,
    pub file: RenderedFile,
    pub group: &'static str,
}

/// The cleanup(8) of the mail this server's own programs send.
const PROGRAMS_CLEANUP: &str = "xpanel-programs";

/// What the saved sections render. `settings` are merged into the managed main.cf block by key.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PolicyRender {
    pub settings: Vec<(&'static str, String, String)>,
    /// Lines of the managed master.cf block.
    pub master: Vec<String>,
    pub files: Vec<PolicyFile>,
    /// Certificate ids: `smtp` for every smtpd service, `submission` for the mail-client ports.
    pub smtp_certificate: Option<String>,
    pub submission_certificate: Option<String>,
    /// The server section's Dovecot settings under the names the policy saves (Dovecot 2.3's),
    /// with the mail-client certificate as `ssl_cert` and `ssl_key`.
    pub dovecot: Vec<(String, String)>,
    /// The spam filter's files changed by this render need its configuration test and a reload.
    pub engine_files: bool,
    /// The scanner startup settings changed, so the scanner restarts instead of reloading.
    pub engine_restart: bool,
    /// Archive rows left out because an administrator BCC rule already copies that domain:
    /// (account id, domain, `incoming` or `outgoing`).
    pub archive_conflicts: Vec<(String, String, &'static str)>,
}

fn policy_file(
    section: &'static str,
    path: String,
    lines: &[String],
    mode: u32,
    group: &'static str,
) -> PolicyFile {
    let body: String = lines.iter().map(|l| format!("{l}\n")).collect();
    PolicyFile {
        section,
        file: RenderedFile {
            path,
            content: format!("{MARKER}\n{body}"),
            mode,
        },
        group,
    }
}

fn half(v: &Value) -> String {
    let n = v.as_f64().unwrap_or(0.0);
    if n.fract() == 0.0 {
        format!("{n:.1}")
    } else {
        n.to_string()
    }
}

fn strs(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Closes rspamd's controller to the accounts and gives the filter its private store. Without a
/// Redis, rspamd delays and learns nothing.
pub fn rspamd_private_files() -> [PolicyFile; 2] {
    [
        (
            "worker-controller.inc",
            format!("bind_socket = \"{RSPAMD_CONTROLLER} mode=0600 owner=_rspamd\";"),
        ),
        ("redis.conf", format!("servers = \"{SPAM_STORE_SOCKET}\";")),
    ]
    .map(|(name, line)| {
        let path = format!("{RSPAMD_LOCAL}/{name}");
        policy_file("spam", path, &[line], 0o644, "root")
    })
}

/// The unit of the filter's store; `program` is the installed Redis or Valkey server. It has no
/// port, so no account reaches it, and what the filter learned survives a restart.
pub fn spam_store_unit(program: &str) -> String {
    format!(
        "# Generated by xPanel. Manual edits are overwritten.\n\
[Unit]\n\
Description=xPanel memory of the spam filter\n\
Before=rspamd.service\n\n\
[Service]\n\
User=_rspamd\n\
Group=_rspamd\n\
RuntimeDirectory=xpanel-spam\n\
RuntimeDirectoryMode=0700\n\
StateDirectory=xpanel-spam\n\
StateDirectoryMode=0700\n\
ExecStart={program} --port 0 --unixsocket {SPAM_STORE_SOCKET} --unixsocketperm 700 --maxmemory {SPAM_STORE_MB}mb --maxmemory-policy allkeys-lru --save \"900 1\" --appendonly no --dir /var/lib/xpanel-spam --daemonize no --logfile \"\"\n\
Restart=on-failure\n\
RestartSec=2s\n\
MemoryMax={}M\n\
NoNewPrivileges=yes\n\
CapabilityBoundingSet=\n\
ProtectSystem=strict\n\
ProtectHome=yes\n\
PrivateTmp=yes\n\
PrivateDevices=yes\n\
ProtectKernelTunables=yes\n\
ProtectKernelModules=yes\n\
ProtectControlGroups=yes\n\
RestrictNamespaces=yes\n\
RestrictRealtime=yes\n\
LockPersonality=yes\n\
RestrictAddressFamilies=AF_UNIX\n\
SystemCallArchitectures=native\n\n\
[Install]\n\
WantedBy=multi-user.target\n",
        // A save forks the server, and the copy holds what changes meanwhile.
        SPAM_STORE_MB * 2
    )
}

/// rspamd's settings rules. One rule at most applies to a message, so each domain has one with
/// everything it needs: the scores of its account's own settings, and whether first mail from
/// unknown senders is delayed. `accounts` count only while the server policy `spam` filters.
/// A message for several domains follows one of them: an account's own scores come first, and a
/// switched-off account still has spam marked, which only the other mailboxes act on.
fn rspamd_rules(
    spam: Option<&Value>,
    greylist: &[String],
    accounts: &BTreeMap<String, Value>,
) -> Vec<String> {
    const NO_DELAY: &str = "symbols_disabled = [\"GREYLIST_CHECK\", \"GREYLIST_SAVE\"];";
    let on = spam.is_some_and(|s| s["enabled"] == true);
    // rspamd delays whatever it would mark, so leaving a domain out takes the two symbols away.
    let delays = spam.is_none() || spam.is_some_and(|s| on && !s["greylistScore"].is_null());
    let own = |d: &str| accounts.get(d).filter(|_| on);
    let mut domains: BTreeSet<&str> = greylist.iter().map(String::as_str).collect();
    if on {
        domains.extend(accounts.keys().map(String::as_str));
    }
    let mut lines = Vec::new();
    for (i, d) in domains.into_iter().enumerate() {
        let always = greylist.iter().any(|g| g == d);
        let filtered = own(d).is_some_and(|a| a["enabled"] == true);
        let mut actions = Vec::new();
        let mut delayed = always;
        if let Some(a) = own(d) {
            let score = |k: &str| if filtered { half(&a[k]) } else { "null".into() };
            let mark = if filtered {
                half(&a["addHeaderScore"])
            } else {
                spam.map_or("null".into(), |s| half(&s["headerScore"]))
            };
            actions.push(format!("reject = {};", score("rejectScore")));
            actions.push(format!(
                "\"rewrite subject\" = {};",
                score("rewriteSubjectScore")
            ));
            actions.push(format!("\"add header\" = {mark};"));
            if !always {
                actions.push(format!("greylist = {};", score("greylistScore")));
                let never = crate::mail_spam::NEVER_SCORE;
                let asked = a["greylistScore"].as_f64().is_some_and(|n| n < never);
                delayed = filtered && delays && asked;
            }
        }
        if always {
            // a negative score delays every message of the domain, whatever its spam score
            actions.push("greylist = -100.0;".into());
        }
        lines.extend([
            format!("xpanel_domain_{} {{", i + 1),
            format!("  priority = {};", if filtered { "high" } else { "medium" }),
            format!("  rcpt = \"@{d}\";"),
            "  apply {".into(),
            format!("    actions {{ {} }}", actions.join(" ")),
        ]);
        if !delayed {
            lines.push(format!("    {NO_DELAY}"));
        }
        lines.extend(["  }".into(), "}".into()]);
    }
    if !delays && !greylist.is_empty() {
        // The delay runs for the domains above only.
        lines.extend([
            "xpanel_others {".into(),
            "  priority = low;".into(),
            "  rcpt = \"/@/\";".into(),
            format!("  apply {{ {NO_DELAY} }}"),
            "}".into(),
        ]);
    }
    lines
}

/// Has rspamd look past `fronts`, servers that pass mail on to this one: it asks who gave the message
/// to them, so SPF and the block lists judge its sender and not the server in between.
pub fn passed_on_mail(fronts: &[String]) -> PolicyFile {
    let list: Vec<String> = fronts.iter().map(|f| format!("\"{f}\"")).collect();
    let rule = format!(
        "rules {{ XPANEL_PASSED_ON {{ strategy = \"ip_map\"; ip_map = [{}]; }} }}",
        list.join(", ")
    );
    let lines = if fronts.is_empty() {
        vec!["enabled = false;".to_owned()]
    } else {
        vec!["enabled = true;".to_owned(), rule]
    };
    let path = format!("{RSPAMD_LOCAL}/external_relay.conf");
    policy_file("fronts", path, &lines, 0o644, "root")
}

/// Port 25 clients: trusted and authenticated clients first, then the country table (`country`
/// is its path), then one reject_rbl_client per zone.
pub fn rbl_restrictions(zones: &[String], country: Option<&str>) -> String {
    if zones.is_empty() && country.is_none() {
        return String::new();
    }
    let mut items = vec![
        "permit_mynetworks".to_string(),
        "permit_sasl_authenticated".to_string(),
    ];
    items.extend(country.map(|t| format!("check_client_access cidr:{t}")));
    items.extend(zones.iter().map(|z| format!("reject_rbl_client {z}")));
    items.join(", ")
}

/// One saved Dovecot server setting as the host's Dovecot reads it.
fn dovecot_server_line(syntax: DovecotSyntax, key: &str, value: &str) -> String {
    let (key, value) = match (syntax, key) {
        (DovecotSyntax::Unnamed, _) => (key, value),
        (DovecotSyntax::Named, "ssl_prefer_server_ciphers") => (
            "ssl_server_prefer_ciphers",
            if value == "yes" { "server" } else { "client" },
        ),
        (DovecotSyntax::Named, "ssl_cert") => {
            ("ssl_server_cert_file", value.trim_start_matches('<'))
        }
        (DovecotSyntax::Named, "ssl_key") => ("ssl_server_key_file", value.trim_start_matches('<')),
        (DovecotSyntax::Named, _) => (key, value),
    };
    format!("{key} = {value}")
}

/// Renders every saved section. `maps` is the policy table directory, `dovecot` the host whose
/// Dovecot gets the server section's file (none for a preview, which reads `dovecot` settings),
/// `recipients` the known recipients of each backup MX domain.
pub fn render(
    policy: &MailPolicy,
    maps: &str,
    dovecot: Option<&XpanelOsProfile>,
    engine: Option<&SpamEngine>,
    recipients: &BTreeMap<String, Vec<String>>,
) -> PolicyRender {
    let mut out = PolicyRender::default();
    let mut set =
        |section: &'static str, k: &str, v: String| out.settings.push((section, k.to_string(), v));
    let mut files: Vec<PolicyFile> = Vec::new();
    if let Some(relay) = policy.get("relay") {
        let host = relay["host"].as_str();
        let active = relay["enabled"] == true && host.is_some();
        let next = host
            .filter(|_| active)
            .map(|h| format!("[{h}]:{}", relay["port"]))
            .unwrap_or_default();
        let auth = active && relay["username"].is_string() && policy.relay_password.is_some();
        set("relay", "relayhost", next.clone());
        set(
            "relay",
            "smtp_sasl_auth_enable",
            if auth { "yes" } else { "no" }.into(),
        );
        set(
            "relay",
            "smtp_sasl_password_maps",
            if auth {
                format!("texthash:{maps}/relay_sasl")
            } else {
                String::new()
            },
        );
        set("relay", "smtp_sasl_security_options", "noanonymous".into());
        set(
            "relay",
            "smtp_sasl_tls_security_options",
            "noanonymous".into(),
        );
        let sasl = match (auth, relay["username"].as_str(), &policy.relay_password) {
            (true, Some(u), Some(p)) => vec![format!("{next} {u}:{p}")],
            _ => vec![],
        };
        files.push(policy_file(
            "relay",
            format!("{maps}/relay_sasl"),
            &sasl,
            0o600,
            "root",
        ));
        let tls = if active {
            vec![format!("{next} encrypt")]
        } else {
            vec![]
        };
        files.push(policy_file(
            "relay",
            format!("{maps}/relay_tls_policy"),
            &tls,
            0o640,
            "postfix",
        ));
    }
    // The relay requires TLS through its own policy entry, which is read first; other destinations
    // follow the policy of their domain when the server asks for it, and else keep the global level.
    let relay = policy.get("relay");
    let delivery = policy.get("delivery");
    for section in ["relay", "delivery"] {
        if policy.get(section).is_none() {
            continue;
        }
        let relayed = relay.is_some_and(|r| r["enabled"] == true && r["host"].is_string());
        let asked = delivery.is_some_and(|d| d["mtaSts"] == true);
        let tables = [
            relayed.then(|| format!("texthash:{maps}/relay_tls_policy")),
            asked.then(|| crate::mta_sts::POSTFIX_MAP.to_owned()),
        ];
        let tables: Vec<String> = tables.into_iter().flatten().collect();
        set(section, "smtp_tls_policy_maps", tables.join(" "));
    }
    if delivery.is_some_and(|d| d["mtaSts"] == true) {
        // A policy asks for a certificate that is trusted, and Postfix trusts nobody by itself.
        let own = policy
            .get("advanced")
            .map(|a| &a["postfix"]["smtp_tls_CAfile"]);
        if let Some(os) = dovecot.filter(|_| own.is_none_or(Value::is_null)) {
            set(
                "delivery",
                "smtp_tls_CAfile",
                os.trusted_authorities().into(),
            );
        }
    }
    // archive rules join the administrator's BCC tables and never override one of its rules
    let archiving = policy.archives.values().any(|a| {
        a["domains"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|r| r["incoming"] == true || r["outgoing"] == true)
    });
    let bcc = policy.get("bcc");
    if bcc.is_some() || archiving {
        let tag = if bcc.is_some() { "bcc" } else { "archive" };
        if let Some(bcc) = bcc {
            set(
                "bcc",
                "always_bcc",
                bcc["alwaysBcc"].as_str().unwrap_or("").to_string(),
            );
        }
        set(
            tag,
            "recipient_bcc_maps",
            format!("texthash:{maps}/recipient_bcc"),
        );
        set(
            tag,
            "sender_bcc_maps",
            format!("texthash:{maps}/sender_bcc"),
        );
        for (key, name, direction) in [
            ("recipient", "recipient_bcc", "incoming"),
            ("sender", "sender_bcc", "outgoing"),
        ] {
            let mut rows: Vec<(String, String)> = bcc
                .and_then(|b| b[key].as_array())
                .into_iter()
                .flatten()
                .map(|r| {
                    (
                        r["match"].as_str().unwrap_or("").to_string(),
                        r["copyTo"].as_str().unwrap_or("").to_string(),
                    )
                })
                .collect();
            for (account, archive) in &policy.archives {
                for row in archive["domains"].as_array().into_iter().flatten() {
                    if row[direction] != true {
                        continue;
                    }
                    let domain = row["domain"].as_str().unwrap_or("");
                    let key = format!("@{domain}");
                    if rows.iter().any(|(m, _)| *m == key) {
                        out.archive_conflicts.push((
                            account.clone(),
                            domain.to_string(),
                            direction,
                        ));
                    } else {
                        rows.push((key, row["mailbox"].as_str().unwrap_or("").to_string()));
                    }
                }
            }
            let lines: Vec<String> = rows.iter().map(|(m, c)| format!("{m} {c}")).collect();
            files.push(policy_file(
                tag,
                format!("{maps}/{name}"),
                &lines,
                0o640,
                "postfix",
            ));
        }
    }
    if let Some(m) = policy.get("marketing") {
        set(
            "marketing",
            "smtpd_client_message_rate_limit",
            m["messageRateLimit"].to_string(),
        );
        set(
            "marketing",
            "smtpd_client_recipient_rate_limit",
            m["recipientRateLimit"].to_string(),
        );
        set(
            "marketing",
            "smtpd_recipient_limit",
            m["recipientsPerMessage"].to_string(),
        );
        set(
            "marketing",
            "default_destination_rate_delay",
            format!("{}s", m["destinationRateDelay"]),
        );
        set(
            "marketing",
            "default_destination_concurrency_limit",
            m["destinationConcurrency"].to_string(),
        );
        set(
            "marketing",
            "anvil_rate_time_unit",
            format!("{}s", m["rateWindow"]),
        );
    }
    if let Some(o) = policy.get("outbound") {
        set(
            "outbound",
            "smtpd_data_restrictions",
            // A sender can write any address of its own: the name it signed in with is held too.
            format!(
                "check_sender_access texthash:{maps}/outbound_hold, check_sasl_access regexp:{maps}/outbound_hold_login"
            ),
        );
        set(
            "outbound",
            "cleanup_service_name",
            format!("${{{{$process_name}} == {{pickup}} ? {{{PROGRAMS_CLEANUP}}} : {{cleanup}}}}"),
        );
        out.master.extend([
            format!("{PROGRAMS_CLEANUP} unix n - n - 0 cleanup"),
            format!("  -o header_checks=regexp:{maps}/outbound_hold_local"),
        ]);
        let held = strs(&o["senders"]);
        let senders: Vec<String> = held.iter().map(|s| format!("{s} HOLD")).collect();
        // A login is looked up whole only, so a domain needs a pattern.
        let logins: Vec<String> = held
            .iter()
            .map(|s| {
                let whole = if s.contains('@') { "" } else { "[^@]+@" };
                let name = s.replace('.', "\\.").replace('+', "\\+");
                format!("/^{whole}{name}$/ HOLD")
            })
            .collect();
        // pickup(8) adds this Received line, so a script's mail is held by its account UID, which a
        // sender cannot choose. Mail from another server can carry the same line: only what this
        // server's programs send is checked.
        let uids: Vec<String> = o["uids"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|u| format!("/^Received: by [^ ]+ \\(Postfix, from userid {u}\\)/ HOLD"))
            .collect();
        files.push(policy_file(
            "outbound",
            format!("{maps}/outbound_hold"),
            &senders,
            0o640,
            "postfix",
        ));
        files.push(policy_file(
            "outbound",
            format!("{maps}/outbound_hold_login"),
            &logins,
            0o640,
            "postfix",
        ));
        files.push(policy_file(
            "outbound",
            format!("{maps}/outbound_hold_local"),
            &uids,
            0o640,
            "postfix",
        ));
    }
    let server = policy.get("server");
    if let Some(s) = server {
        for (k, v) in s["postfix"].as_object().into_iter().flatten() {
            set("server", k, v.as_str().unwrap_or("").to_string());
        }
        if s["postfix"].get("message_size_limit").is_some() {
            // local(8) refuses to start with a mailbox limit below the message limit
            set("server", "mailbox_size_limit", "0".into());
        }
        if s["rbl"].is_array() {
            set(
                "server",
                "smtpd_client_restrictions",
                rbl_restrictions(&strs(&s["rbl"]), None),
            );
        }
        out.smtp_certificate = s["certificates"]["smtp"].as_str().map(str::to_owned);
        out.submission_certificate = s["certificates"]["submission"].as_str().map(str::to_owned);
        let mut pairs: Vec<(String, String)> = s["dovecot"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string()))
            .collect();
        if let Some(Ok((cert, key))) = s["certificates"]["imap"]
            .as_str()
            .map(crate::web::cert_paths)
        {
            pairs.push(("ssl_cert".to_string(), format!("<{cert}")));
            pairs.push(("ssl_key".to_string(), format!("<{key}")));
        }
        if let Some(os) = dovecot {
            let lines: Vec<String> = pairs
                .iter()
                .map(|(k, v)| dovecot_server_line(os.dovecot_syntax(), k, v))
                .collect();
            // sorts after the reconciler's own conf.d files, so it wins
            files.push(policy_file(
                "server",
                format!("{}/conf.d/99-xpanel-server.conf", os.paths.dovecot_dir),
                &lines,
                0o644,
                "root",
            ));
        }
        out.dovecot = pairs;
    }
    if let Some(c) = policy.get("country") {
        let blocked = strs(&c["blocked"]);
        let zones = server.map(|s| strs(&s["rbl"])).unwrap_or_default();
        let table = format!("{maps}/{COUNTRY_TABLE}");
        // the compiler refuses a blocked country without a resolved table, so none is guessed here
        let country = policy.country.as_ref().filter(|_| !blocked.is_empty());
        set(
            "country",
            "smtpd_client_restrictions",
            rbl_restrictions(&zones, country.map(|_| table.as_str())),
        );
        if let Some(t) = country {
            let mut lines = vec![country_header(&blocked, &t.month)];
            lines.extend(t.networks.iter().map(|n| format!("{n} {COUNTRY_REJECT}")));
            files.push(policy_file("country", table, &lines, 0o640, "postfix"));
        }
    }
    if let Some(r) = policy.get("routing") {
        let backup: Vec<String> = r["domains"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| row["mode"] == "backup")
            .filter_map(|row| row["domain"].as_str().map(str::to_owned))
            .collect();
        set(
            "routing",
            "relay_domains",
            format!("texthash:{maps}/relay_domains"),
        );
        // only the known recipients of a backup domain are accepted, so it never accepts mail it would bounce later
        set(
            "routing",
            "relay_recipient_maps",
            format!("texthash:{maps}/relay_recipients"),
        );
        let domains: Vec<String> = backup.iter().map(|d| format!("{d} OK")).collect();
        let known: Vec<String> = backup
            .iter()
            .flat_map(|d| recipients.get(d).cloned().unwrap_or_default())
            .map(|k| format!("{k} OK"))
            .collect();
        files.push(policy_file(
            "routing",
            format!("{maps}/relay_domains"),
            &domains,
            0o640,
            "postfix",
        ));
        files.push(policy_file(
            "routing",
            format!("{maps}/relay_recipients"),
            &known,
            0o640,
            "postfix",
        ));
    }
    if let Some(a) = policy.get("advanced") {
        for (k, v) in a["postfix"].as_object().into_iter().flatten() {
            set("advanced", k, v.as_str().unwrap_or("").to_string());
        }
    }
    let engine_start = files.len();
    let greylist = policy
        .get("greylist")
        .map(|g| strs(&g["domains"]))
        .unwrap_or_default();
    match engine {
        Some(SpamEngine::Rspamd) => {
            let root = |name: &str| format!("{RSPAMD_LOCAL}/{name}");
            if let Some(spam) = policy.get("spam") {
                let on = spam["enabled"] == true;
                let action = |v: &Value| {
                    if on && !v.is_null() {
                        half(v)
                    } else {
                        "null".into()
                    }
                };
                files.push(policy_file(
                    "spam",
                    root("actions.conf"),
                    &[
                        format!("reject = {};", action(&spam["rejectScore"])),
                        format!("add_header = {};", action(&spam["headerScore"])),
                        format!("greylist = {};", action(&spam["greylistScore"])),
                    ],
                    0o644,
                    "root",
                ));
                let blocked = if on {
                    strs(&spam["blockedDomains"])
                } else {
                    vec![]
                };
                files.push(policy_file(
                    "spam",
                    root("xpanel_blocked_domains.map"),
                    &blocked,
                    0o644,
                    "root",
                ));
                // the mailbox auto-delete rule reads the stars of x-spam-level
                files.push(policy_file(
                    "spam",
                    root("milter_headers.conf"),
                    &["use = [\"x-spam-status\", \"x-spam-level\"];".into()],
                    0o644,
                    "root",
                ));
                files.push(policy_file(
                    "spam",
                    root("multimap.conf"),
                    &[
                        "XPANEL_BLOCKED_SENDER_DOMAIN {".into(),
                        "  type = \"from\";".into(),
                        "  filter = \"email:domain\";".into(),
                        format!("  map = \"{}\";", root("xpanel_blocked_domains.map")),
                        "  prefilter = true;".into(),
                        "  action = \"reject\";".into(),
                        "  description = \"Sender domains blocked by the server administrator\";"
                            .into(),
                        "}".into(),
                    ],
                    0o644,
                    "root",
                ));
            }
            let greylisted = policy.get("greylist").is_some();
            if greylisted || policy.get("spam").is_some() {
                let section = if greylisted { "greylist" } else { "spam" };
                let delays = policy.get("spam").map_or(!greylist.is_empty(), |spam| {
                    spam["enabled"] == true
                        && (!spam["greylistScore"].is_null() || !greylist.is_empty())
                });
                files.push(policy_file(
                    section,
                    root("greylist.conf"),
                    &[
                        format!("enabled = {delays};"),
                        // Unset, it is the server's score, and no domain is delayed below that.
                        "greylist_min_score = -100;".into(),
                    ],
                    0o644,
                    "root",
                ));
                files.push(policy_file(
                    section,
                    RSPAMD_SETTINGS.into(),
                    &rspamd_rules(policy.get("spam"), &greylist, &policy.account_spam),
                    0o644,
                    "root",
                ));
            }
            if let Some(d) = policy.get("spamd") {
                files.push(policy_file(
                    "spamd",
                    RSPAMD_WORKER.into(),
                    &[
                        format!("count = {};", d["children"]),
                        format!("max_tasks = {};", d["maxConnPerChild"]),
                        format!("task_timeout = {}s;", d["timeoutChild"]),
                    ],
                    0o644,
                    "root",
                ));
                out.engine_restart = true;
            }
        }
        Some(SpamEngine::SpamAssassin { dir, unit }) => {
            if let Some(spam) = policy.get("spam") {
                let lines = if spam["enabled"] == true {
                    let mut l = vec![format!("required_score {}", half(&spam["headerScore"]))];
                    l.extend(
                        strs(&spam["blockedDomains"])
                            .into_iter()
                            .map(|d| format!("blacklist_from *@{d}")),
                    );
                    l
                } else {
                    vec![]
                };
                files.push(policy_file(
                    "spam",
                    format!("{dir}/90-xpanel.cf"),
                    &lines,
                    0o644,
                    "root",
                ));
            }
            if let Some(d) = policy.get("spamd") {
                // spamd(1): without --allowed-ips only 127.0.0.1 may connect, so an empty list names every address
                let ips = strs(&d["allowedIps"]);
                let allowed = if ips.is_empty() {
                    "0.0.0.0/0,::/0".to_string()
                } else {
                    ips.join(",")
                };
                let options = format!(
                    "--create-prefs --helper-home-dir --max-children={} --max-conn-per-child={} --timeout-tcp={} --timeout-child={} --allowed-ips={allowed}",
                    d["children"], d["maxConnPerChild"], d["timeoutTcp"], d["timeoutChild"]
                );
                let base = format!("/etc/systemd/system/{unit}.d");
                files.push(policy_file(
                    "spamd",
                    format!("{base}/xpanel-startup.env"),
                    &[
                        format!("OPTIONS=\"{options}\""),
                        format!("SPAMDOPTIONS=\"{options}\""),
                    ],
                    0o644,
                    "root",
                ));
                files.push(policy_file(
                    "spamd",
                    format!("{base}/90-xpanel-startup.conf"),
                    &[
                        "[Service]".into(),
                        format!("EnvironmentFile=-{base}/xpanel-startup.env"),
                    ],
                    0o644,
                    "root",
                ));
                out.engine_restart = true;
            }
        }
        None => {}
    }
    out.engine_files = files.len() > engine_start;
    out.files = files;
    out
}

pub const DOVEADM: &str = "/usr/bin/doveadm";
pub const RSPAMC: &str = "/usr/bin/rspamc";
pub const SA_LEARN: &str = "/usr/bin/sa-learn";

/// doveadm-expunge(1): removes the INBOX messages saved before the cutoff in one named
/// mailbox; never `-A` or a user mask. doveadm runs the expunge as the mailbox's own user.
pub fn archive_expunge_argv(mailbox: &str, days: i64) -> Option<Vec<String>> {
    (is_address(mailbox) && (1..=RETENTION_MAX_DAYS).contains(&days)).then(|| {
        [
            DOVEADM,
            "expunge",
            "-u",
            mailbox,
            "mailbox",
            "INBOX",
            "savedbefore",
        ]
        .map(str::to_owned)
        .into_iter()
        .chain([format!("{days}d")])
        .collect()
    })
}

/// The Maildir folder a training run reads: the inbox (`cur`) for ham, the Junk folder
/// (Maildir++ `.Junk/cur`) for spam. `home` is the account's home directory.
pub fn learn_folder(home: &str, mailbox: &str, spam: bool) -> Option<String> {
    let (local, domain) = mailbox.split_once('@')?;
    let home_ok = home.starts_with('/')
        && home.len() > 1
        && !home.ends_with('/')
        && home.split('/').skip(1).all(is_path_part);
    (home_ok && is_address(mailbox)).then(|| {
        let junk = if spam { ".Junk/" } else { "" };
        format!("{home}/mail/{domain}/{local}/{junk}cur")
    })
}

fn is_path_part(p: &str) -> bool {
    !p.is_empty()
        && p != "."
        && p != ".."
        && p.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// rspamc(1) `learn_spam`/`learn_ham` or sa-learn(1) `--spam`/`--ham` over one folder. sa-learn
/// runs as the hosting account and trains the Bayes store in that account's `home`; rspamc speaks
/// to the `controller` socket (the packaged port without one), which no account may use, over
/// copies of the account's messages.
pub fn learn_argv(
    engine: &SpamEngine,
    spam: bool,
    home: &str,
    folder: &str,
    controller: Option<&str>,
) -> Vec<String> {
    match engine {
        SpamEngine::Rspamd => {
            let mut argv = vec![RSPAMC.to_owned()];
            argv.extend(controller.iter().flat_map(|c| ["-h".into(), c.to_string()]));
            argv.push(if spam { "learn_spam" } else { "learn_ham" }.to_owned());
            argv.push(folder.to_owned());
            argv
        }
        SpamEngine::SpamAssassin { .. } => vec![
            "/usr/bin/env".to_owned(),
            format!("HOME={home}"),
            SA_LEARN.to_owned(),
            if spam { "--spam" } else { "--ham" }.to_owned(),
            folder.to_owned(),
        ],
    }
}

/// Per-section state of a saved section that needs the spam filter: unavailable without one.
pub fn needs_engine(section: &str, engine: Option<&SpamEngine>) -> bool {
    match section {
        "spam" | "spamd" => engine.is_none(),
        "greylist" => engine != Some(&SpamEngine::Rspamd),
        _ => false,
    }
}

/// One rendered value that saving a policy would change.
pub fn preview(
    before: &PolicyRender,
    after: &PolicyRender,
    routing: (&Value, &Value),
) -> Vec<Value> {
    let flatten = |r: &PolicyRender, rows: &Value| -> BTreeMap<(String, String), String> {
        let mut m = BTreeMap::new();
        for (_, k, v) in &r.settings {
            m.insert(("postfix".to_string(), k.clone()), v.clone());
        }
        if let Some(c) = &r.smtp_certificate {
            m.insert(("postfix".into(), "smtpd_tls_cert_file".into()), c.clone());
        }
        if let Some(c) = &r.submission_certificate {
            m.insert(("submission".into(), "certificate".into()), c.clone());
        }
        for (k, v) in &r.dovecot {
            m.insert(("dovecot".into(), k.clone()), v.clone());
        }
        for row in rows["domains"].as_array().into_iter().flatten() {
            m.insert(
                (
                    "routing".into(),
                    row["domain"].as_str().unwrap_or("").into(),
                ),
                row["mode"].as_str().unwrap_or("").into(),
            );
        }
        m
    };
    let (a, b) = (flatten(before, routing.0), flatten(after, routing.1));
    let keys: BTreeSet<&(String, String)> = a.keys().chain(b.keys()).collect();
    keys.into_iter()
        .filter(|k| a.get(*k) != b.get(*k))
        .map(|k| json!({ "target": k.0, "key": k.1, "before": a.get(k), "after": b.get(k) }))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SupportedOs, SupportedOsId, profiles::profile_for_supported_os};
    use xpanel_core::OsFamily;

    #[test]
    fn only_a_server_in_front_is_looked_past() {
        let conf = |fronts: &[&str]| {
            let fronts: Vec<String> = fronts.iter().map(|f| (*f).to_owned()).collect();
            passed_on_mail(&fronts).file.content
        };
        let some = conf(&["192.0.2.4", "2001:db8::/64"]);
        assert!(some.contains("enabled = true;\n"), "{some}");
        assert!(
            some.contains(r#"ip_map = ["192.0.2.4", "2001:db8::/64"];"#),
            "{some}"
        );
        assert!(conf(&[]).ends_with("\nenabled = false;\n"));
    }

    fn os(id: SupportedOsId, version_id: &str, major: u16, codename: &str) -> XpanelOsProfile {
        profile_for_supported_os(&SupportedOs {
            family: OsFamily::Debian,
            id,
            version_id: version_id.to_string(),
            major,
            codename: codename.to_string(),
        })
        .unwrap()
    }

    fn sample_os() -> XpanelOsProfile {
        os(SupportedOsId::Ubuntu, "24.04", 24, "noble")
    }

    #[test]
    fn mail_is_elsewhere_for_every_mode_but_local() {
        let row =
            |domain: &str, mode: &str| json!({ "domain": domain, "mode": mode, "auto": true });
        let rows = [
            row("a.test", "local"),
            row("b.test", "backup"),
            row("c.test", "remote"),
        ];
        let saved = policy(&[("routing", json!({ "domains": rows }))]);
        assert_eq!(saved.elsewhere(), BTreeSet::from(["b.test", "c.test"]));
        assert!(MailPolicy::default().elsewhere().is_empty());
    }

    #[test]
    fn dovecot_server_settings_follow_the_host_dovecot_and_the_preview_keeps_saved_names() {
        let server = json!({ "postfix": {}, "dovecot": { "protocols": "imap lmtp", "ssl_prefer_server_ciphers": "yes", "ssl_min_protocol": "TLSv1.2" }, "rbl": null, "certificates": { "smtp": null, "submission": null, "imap": "abc" } });
        let p = policy(&[("server", server)]);
        let content = |o: &XpanelOsProfile| {
            let r = render(&p, "/m", Some(o), None, &BTreeMap::new());
            let f = r.files.iter().find(|f| f.section == "server").unwrap();
            assert_eq!(f.file.path, "/etc/dovecot/conf.d/99-xpanel-server.conf");
            f.file.content.clone()
        };
        assert!(content(&sample_os()).ends_with(
            "protocols = imap lmtp\nssl_min_protocol = TLSv1.2\nssl_prefer_server_ciphers = yes\nssl_cert = </etc/xpanel/ssl/abc/fullchain.pem\nssl_key = </etc/xpanel/ssl/abc/privkey.pem\n"
        ));
        assert!(content(&os(SupportedOsId::Debian, "13", 13, "trixie")).ends_with(
            "protocols = imap lmtp\nssl_min_protocol = TLSv1.2\nssl_server_prefer_ciphers = server\nssl_server_cert_file = /etc/xpanel/ssl/abc/fullchain.pem\nssl_server_key_file = /etc/xpanel/ssl/abc/privkey.pem\n"
        ));
        let preview = render(&p, "/m", None, None, &BTreeMap::new());
        assert!(preview.files.is_empty());
        assert!(
            preview
                .dovecot
                .contains(&("ssl_prefer_server_ciphers".to_string(), "yes".to_string()))
        );
    }

    fn policy(items: &[(&str, Value)]) -> MailPolicy {
        MailPolicy {
            account_spam: Default::default(),
            sections: items
                .iter()
                .map(|(k, v)| (k.to_string(), parse(k, v).unwrap()))
                .collect(),
            relay_password: Some("s3cret pass".into()),
            archives: BTreeMap::new(),
            country: None,
        }
    }

    #[test]
    fn blocked_countries_render_a_cidr_table_before_the_rbl_zones() {
        let server = json!({ "postfix": {}, "dovecot": {}, "rbl": ["zen.spamhaus.org"], "certificates": { "smtp": null, "submission": null, "imap": null } });
        let mut p = policy(&[
            ("server", server),
            ("country", json!({ "blocked": ["DE", "AA"] })),
        ]);
        p.country = Some(CountryTable {
            month: "2026-12".into(),
            networks: vec!["128.0.0.0/2".into(), "[c000:0:0:0:0:0:0:0]/2".into()],
        });
        let r = render(
            &p,
            "/etc/postfix/xpanel/mailx",
            Some(&sample_os()),
            None,
            &BTreeMap::new(),
        );
        let last = r
            .settings
            .iter()
            .rev()
            .find(|(_, k, _)| k == "smtpd_client_restrictions")
            .unwrap();
        assert_eq!(last.0, "country");
        assert_eq!(
            last.2,
            "permit_mynetworks, permit_sasl_authenticated, check_client_access cidr:/etc/postfix/xpanel/mailx/country_block, reject_rbl_client zen.spamhaus.org"
        );
        let table = r.files.iter().find(|f| f.section == "country").unwrap();
        assert_eq!(table.file.path, "/etc/postfix/xpanel/mailx/country_block");
        assert_eq!((table.file.mode, table.group), (0o640, "postfix"));
        assert_eq!(
            table.file.content.lines().skip(1).collect::<Vec<_>>(),
            [
                "# xpanel-country 2026-12 AA,DE",
                "128.0.0.0/2 REJECT 5.7.1 Mail from this network location is not accepted here",
                "[c000:0:0:0:0:0:0:0]/2 REJECT 5.7.1 Mail from this network location is not accepted here",
            ]
        );
        // nothing blocked: the restriction keeps only the zones and no table is written
        let p = policy(&[("country", json!({ "blocked": [] }))]);
        let r = render(&p, "/m", None, None, &BTreeMap::new());
        assert!(r.files.is_empty());
        assert_eq!(
            r.settings,
            [(
                "country",
                "smtpd_client_restrictions".to_owned(),
                String::new()
            )]
        );
    }

    #[test]
    fn archive_rules_join_the_bcc_maps_without_overriding_an_administrator_rule() {
        let archive = |domain: &str, mailbox: &str| {
            parse_archive(&json!({ "domains": [{ "domain": domain, "mailbox": mailbox, "incoming": true, "outgoing": true, "retentionDays": 30 }] }))
                .unwrap()
        };
        assert_eq!(
            parse_archive(
                &json!({ "domains": [{ "domain": "a.example", "mailbox": "x@b.example", "incoming": true, "outgoing": false, "retentionDays": 0 }] })
            ),
            Err("mailbox".into())
        );
        let mut p = MailPolicy::default();
        p.archives
            .insert("acc-1".into(), archive("a.example", "keep@a.example"));
        let out = render(&p, "/m", None, None, &BTreeMap::new());
        assert!(out.settings.contains(&(
            "archive",
            "recipient_bcc_maps".into(),
            "texthash:/m/recipient_bcc".into()
        )));
        assert!(!out.settings.iter().any(|(_, k, _)| k == "always_bcc"));
        let file = |o: &PolicyRender, name: &str| {
            o.files
                .iter()
                .find(|f| f.file.path == format!("/m/{name}"))
                .map(|f| f.file.content.clone())
                .unwrap()
        };
        assert!(file(&out, "recipient_bcc").ends_with("\n@a.example keep@a.example\n"));
        assert!(file(&out, "sender_bcc").ends_with("\n@a.example keep@a.example\n"));
        p.sections.insert(
            "bcc".into(),
            parse("bcc", &json!({ "alwaysBcc": null, "recipient": [{ "match": "@a.example", "copyTo": "audit@c.example" }], "sender": [] })).unwrap(),
        );
        let out = render(&p, "/m", None, None, &BTreeMap::new());
        assert!(file(&out, "recipient_bcc").ends_with("\n@a.example audit@c.example\n"));
        assert!(file(&out, "sender_bcc").ends_with("\n@a.example keep@a.example\n"));
        assert_eq!(
            out.archive_conflicts,
            [("acc-1".to_string(), "a.example".to_string(), "incoming")]
        );
    }

    #[test]
    fn retention_and_training_argv_name_one_mailbox() {
        assert_eq!(
            archive_expunge_argv("keep@a.example", 30).unwrap(),
            [
                "/usr/bin/doveadm",
                "expunge",
                "-u",
                "keep@a.example",
                "mailbox",
                "INBOX",
                "savedbefore",
                "30d"
            ]
        );
        assert!(archive_expunge_argv("keep@a.example", 0).is_none());
        assert!(archive_expunge_argv("-A@a.example", 3).is_none());
        let folder = learn_folder("/home/alice", "info@a.example", true).unwrap();
        assert_eq!(folder, "/home/alice/mail/a.example/info/.Junk/cur");
        assert!(learn_folder("/home/../etc", "info@a.example", true).is_none());
        assert!(learn_folder("/home/alice", "../x@a.example", false).is_none());
        assert_eq!(
            learn_argv(&SpamEngine::Rspamd, false, "/home/alice", "/f", None),
            ["/usr/bin/rspamc", "learn_ham", "/f"]
        );
        let socket = Some(RSPAMD_CONTROLLER);
        assert_eq!(
            learn_argv(&SpamEngine::Rspamd, true, "/home/alice", "/f", socket),
            [
                "/usr/bin/rspamc",
                "-h",
                "/run/rspamd/xpanel-controller.sock",
                "learn_spam",
                "/f"
            ]
        );
        let sa = SpamEngine::SpamAssassin {
            dir: "/etc/spamassassin".into(),
            unit: "spamd.service".into(),
        };
        assert_eq!(
            learn_argv(&sa, true, "/home/alice", "/f", None),
            [
                "/usr/bin/env",
                "HOME=/home/alice",
                "/usr/bin/sa-learn",
                "--spam",
                "/f"
            ]
        );
    }

    #[test]
    fn defaults_parse_for_every_section() {
        for s in SECTIONS {
            assert_eq!(parse(s, &defaults(s)), Ok(defaults(s)), "{s}");
        }
    }

    #[test]
    fn parse_refuses_bad_values() {
        let spam = json!({ "enabled": true, "rejectScore": 5, "headerScore": 6, "greylistScore": null, "blockedDomains": [] });
        assert_eq!(parse("spam", &spam), Err("scoreOrder".into()));
        let relay =
            json!({ "enabled": true, "host": "smtp.example.com", "port": 465, "username": null });
        assert_eq!(parse("relay", &relay), Err("port".into()));
        let server = json!({ "postfix": { "mynetworks": "10.0.0.0/7" }, "dovecot": {}, "rbl": null, "certificates": { "smtp": null, "submission": null, "imap": null } });
        assert_eq!(parse("server", &server), Err("mynetworks".into()));
        let server = json!({ "postfix": { "myhostname": "bad host\nrelayhost = x" }, "dovecot": {}, "rbl": null, "certificates": { "smtp": null, "submission": null, "imap": null } });
        assert_eq!(parse("server", &server), Err("myhostname".into()));
        for key in [
            "sendmail_path",
            "mailbox_command",
            "relayhost",
            "smtpd_milters",
            "queue_directory",
        ] {
            assert!(!is_advanced_key(key), "{key}");
        }
        assert!(is_advanced_key("smtputf8_enable"));
        assert_eq!(
            parse(
                "advanced",
                &json!({ "postfix": { "smtputf8_enable": "no\nx = y" } })
            ),
            Err("value".into())
        );
        assert_eq!(
            parse(
                "routing",
                &json!({ "domains": [{ "domain": "a.example", "mode": "local" }] })
            ),
            Err("mode".into())
        );
    }

    #[test]
    fn a_domain_on_the_greylist_waits_whatever_its_mail_scores() {
        let list = ("greylist", json!({ "domains": ["a.example"] }));
        let spam = |on: bool, score: Value| {
            let mut spam = defaults("spam");
            spam["enabled"] = json!(on);
            spam["greylistScore"] = score;
            ("spam", spam)
        };
        let conf = |items: &[(&str, Value)]| {
            let engine = Some(&SpamEngine::Rspamd);
            render(&policy(items), "/m", None, engine, &BTreeMap::new())
                .files
                .into_iter()
                .find(|f| f.file.path.ends_with("/greylist.conf"))
                .map(|f| f.file.content)
        };
        for (items, on) in [
            (vec![list.clone()], true),
            (vec![list.clone(), spam(true, Value::Null)], true),
            (vec![spam(true, json!(2))], true),
            (vec![spam(true, Value::Null)], false),
            (vec![list, spam(false, json!(4))], false),
        ] {
            let text = conf(&items).unwrap();
            assert!(
                text.ends_with(&format!("enabled = {on};\ngreylist_min_score = -100;\n")),
                "{text}"
            );
        }
        assert_eq!(conf(&[("spamd", defaults("spamd"))]), None);
    }

    #[test]
    fn render_writes_relay_limits_routing_and_rspamd_files() {
        let p = policy(&[
            (
                "relay",
                json!({ "enabled": true, "host": "smtp.example.net", "port": 587, "username": "user@example.net" }),
            ),
            (
                "marketing",
                json!({ "messageRateLimit": 100, "recipientRateLimit": 200, "recipientsPerMessage": 50, "destinationRateDelay": 1, "destinationConcurrency": 5, "rateWindow": 3600 }),
            ),
            (
                "server",
                json!({ "postfix": { "message_size_limit": "52428800", "smtpd_client_connection_rate_limit": "30" }, "dovecot": { "ssl_min_protocol": "TLSv1.2" }, "rbl": ["zen.spamhaus.org"], "certificates": { "smtp": null, "submission": "abc", "imap": "abc" } }),
            ),
            (
                "routing",
                json!({ "domains": [{ "domain": "backup.example", "mode": "backup" }] }),
            ),
            (
                "spam",
                json!({ "enabled": true, "rejectScore": 15, "headerScore": 6.5, "greylistScore": null, "blockedDomains": ["spam.example"] }),
            ),
        ]);
        let mut recipients = BTreeMap::new();
        recipients.insert(
            "backup.example".to_string(),
            vec!["info@backup.example".to_string()],
        );
        let r = render(
            &p,
            "/etc/postfix/xpanel/mailx",
            Some(&sample_os()),
            Some(&SpamEngine::Rspamd),
            &recipients,
        );
        let get = |k: &str| {
            r.settings
                .iter()
                .find(|(_, key, _)| key == k)
                .map(|(_, _, v)| v.as_str())
        };
        assert_eq!(get("relayhost"), Some("[smtp.example.net]:587"));
        assert_eq!(
            get("smtp_sasl_password_maps"),
            Some("texthash:/etc/postfix/xpanel/mailx/relay_sasl")
        );
        assert_eq!(get("smtpd_client_message_rate_limit"), Some("100"));
        assert_eq!(get("anvil_rate_time_unit"), Some("3600s"));
        assert_eq!(get("mailbox_size_limit"), Some("0"));
        assert_eq!(
            get("smtpd_client_restrictions"),
            Some(
                "permit_mynetworks, permit_sasl_authenticated, reject_rbl_client zen.spamhaus.org"
            )
        );
        assert_eq!(
            get("relay_domains"),
            Some("texthash:/etc/postfix/xpanel/mailx/relay_domains")
        );
        let file = |p: &str| r.files.iter().find(|f| f.file.path == p).unwrap();
        let sasl = file("/etc/postfix/xpanel/mailx/relay_sasl");
        assert_eq!((sasl.file.mode, sasl.group), (0o600, "root"));
        assert!(
            sasl.file
                .content
                .ends_with("[smtp.example.net]:587 user@example.net:s3cret pass\n")
        );
        assert!(
            file("/etc/postfix/xpanel/mailx/relay_recipients")
                .file
                .content
                .contains("info@backup.example OK\n")
        );
        let dovecot = &file("/etc/dovecot/conf.d/99-xpanel-server.conf")
            .file
            .content;
        assert!(dovecot.contains(
            "ssl_min_protocol = TLSv1.2\nssl_cert = </etc/xpanel/ssl/abc/fullchain.pem\n"
        ));
        assert!(
            file("/etc/rspamd/local.d/actions.conf")
                .file
                .content
                .contains("add_header = 6.5;\ngreylist = null;\n")
        );
        assert_eq!(r.submission_certificate.as_deref(), Some("abc"));
        assert!(r.engine_files && !r.engine_restart);
        let keys: BTreeSet<&String> = r.settings.iter().map(|(_, k, _)| k).collect();
        assert_eq!(
            keys.len(),
            r.settings.len(),
            "every main.cf key is rendered once"
        );
    }

    #[test]
    fn a_held_account_is_known_by_its_user_only_in_what_this_servers_programs_send() {
        let held = json!({ "senders": ["a.b+c@x.example", "shop.example"], "uids": [20002] });
        let p = policy(&[("outbound", held)]);
        let out = render(&p, "/etc/postfix/x", None, None, &BTreeMap::new());
        let settings: Vec<(&str, &str)> = out
            .settings
            .iter()
            .map(|(_, k, v)| (k.as_str(), v.as_str()))
            .collect();
        assert_eq!(
            settings,
            [
                (
                    "smtpd_data_restrictions",
                    "check_sender_access texthash:/etc/postfix/x/outbound_hold, check_sasl_access regexp:/etc/postfix/x/outbound_hold_login"
                ),
                (
                    "cleanup_service_name",
                    "${{$process_name} == {pickup} ? {xpanel-programs} : {cleanup}}"
                ),
            ]
        );
        assert_eq!(
            out.master,
            [
                "xpanel-programs unix n - n - 0 cleanup",
                "  -o header_checks=regexp:/etc/postfix/x/outbound_hold_local",
            ]
        );
        let table = |name: &str| {
            let of = |f: &&PolicyFile| f.file.path.ends_with(name);
            &out.files.iter().find(of).unwrap().file.content
        };
        assert!(table("/outbound_hold").ends_with("\na.b+c@x.example HOLD\nshop.example HOLD\n"));
        assert!(
            table("/outbound_hold_login")
                .ends_with("\n/^a\\.b\\+c@x\\.example$/ HOLD\n/^[^@]+@shop\\.example$/ HOLD\n")
        );
        assert!(
            table("/outbound_hold_local")
                .ends_with("\n/^Received: by [^ ]+ \\(Postfix, from userid 20002\\)/ HOLD\n")
        );
    }

    fn rule<'a>(lines: &'a [String], domain: &str) -> &'a [String] {
        let at = lines
            .iter()
            .position(|l| l == &format!("  rcpt = \"@{domain}\";"))
            .unwrap();
        let end = lines[at..].iter().position(|l| l == "}").unwrap();
        &lines[at - 1..at + end]
    }

    #[test]
    fn every_domain_has_one_rule_with_its_accounts_scores_and_its_delay() {
        const NO_DELAY: &str = "    symbols_disabled = [\"GREYLIST_CHECK\", \"GREYLIST_SAVE\"];";
        let own = |change: Value| {
            let current = crate::mail_spam::account_defaults(None);
            crate::mail_spam::account_settings(&current, change.as_object().unwrap()).unwrap()
        };
        let accounts: BTreeMap<String, Value> = [
            (
                "own.example",
                json!({ "addHeaderScore": 3, "rejectScore": 20, "rewriteSubjectScore": 4.5 }),
            ),
            ("never.example", json!({ "greylistScore": 100 })),
            ("off.example", json!({ "enabled": false })),
        ]
        .map(|(d, change)| (d.to_owned(), own(change)))
        .into();
        let greylist = ["own.example".to_owned(), "slow.example".to_owned()];
        let spam = defaults("spam");

        let lines = rspamd_rules(Some(&spam), &greylist, &accounts);
        assert_eq!(lines.iter().filter(|l| l.contains("rcpt = ")).count(), 4);
        assert_eq!(
            rule(&lines, "own.example"),
            [
                "  priority = high;",
                "  rcpt = \"@own.example\";",
                "  apply {",
                "    actions { reject = 20.0; \"rewrite subject\" = 4.5; \"add header\" = 3.0; greylist = -100.0; }",
                "  }"
            ]
        );
        assert_eq!(
            rule(&lines, "slow.example")[3],
            "    actions { greylist = -100.0; }"
        );
        assert_eq!(rule(&lines, "never.example")[4], NO_DELAY);
        // Spam to a switched-off account stays marked: other mailboxes may get the same message.
        assert_eq!(
            rule(&lines, "off.example"),
            [
                "  priority = medium;",
                "  rcpt = \"@off.example\";",
                "  apply {",
                "    actions { reject = null; \"rewrite subject\" = null; \"add header\" = 6.0; greylist = null; }",
                NO_DELAY,
                "  }"
            ]
        );

        // The server delays nothing by itself: only the domains that asked for it are delayed.
        let mut calm = spam.clone();
        calm["greylistScore"] = Value::Null;
        let lines = rspamd_rules(Some(&calm), &greylist, &accounts);
        assert!(lines.contains(&"  rcpt = \"/@/\";".to_owned()));
        assert_eq!(rule(&lines, "slow.example").len(), 5);
        assert!(
            !rspamd_rules(Some(&spam), &greylist, &accounts).contains(&"xpanel_others {".into())
        );

        // A server that filters nothing, or never saved its policy, takes no account's scores.
        let mut off = spam.clone();
        off["enabled"] = json!(false);
        assert_eq!(
            rspamd_rules(Some(&off), &[], &accounts),
            Vec::<String>::new()
        );
        assert_eq!(rspamd_rules(None, &[], &accounts), Vec::<String>::new());
    }

    #[test]
    fn the_filters_controller_and_store_answer_no_account() {
        let [controller, redis] = rspamd_private_files();
        assert_eq!(
            controller.file.path,
            "/etc/rspamd/local.d/worker-controller.inc"
        );
        assert!(controller.file.content.ends_with(
            "bind_socket = \"/run/rspamd/xpanel-controller.sock mode=0600 owner=_rspamd\";\n"
        ));
        assert!(
            redis
                .file
                .content
                .ends_with("servers = \"/run/xpanel-spam/store.sock\";\n")
        );
        let unit = spam_store_unit("/usr/bin/valkey-server");
        assert!(unit.contains("ExecStart=/usr/bin/valkey-server --port 0 --unixsocket /run/xpanel-spam/store.sock --unixsocketperm 700 --maxmemory 64mb "));
        assert!(unit.contains("\nUser=_rspamd\n") && unit.contains("\nMemoryMax=128M\n"));
    }

    #[test]
    fn engine_sections_render_nothing_without_a_filter() {
        let p = policy(&[
            ("spam", defaults("spam")),
            ("greylist", json!({ "domains": ["a.example"] })),
        ]);
        let r = render(&p, "/m", None, None, &BTreeMap::new());
        assert!(r.files.is_empty() && !r.engine_files);
        assert!(needs_engine(
            "greylist",
            Some(&SpamEngine::SpamAssassin {
                dir: "/etc/spamassassin".into(),
                unit: "spamd.service".into()
            })
        ));
    }

    #[test]
    fn preview_lists_changed_values() {
        let before = render(&MailPolicy::default(), "/m", None, None, &BTreeMap::new());
        let p = policy(&[(
            "server",
            json!({ "postfix": { "myhostname": "mail.example.com" }, "dovecot": {}, "rbl": null, "certificates": { "smtp": null, "submission": null, "imap": null } }),
        )]);
        let after = render(&p, "/m", None, None, &BTreeMap::new());
        let changes = preview(&before, &after, (&Value::Null, &Value::Null));
        assert_eq!(
            changes,
            vec![
                json!({ "target": "postfix", "key": "myhostname", "before": null, "after": "mail.example.com" })
            ]
        );
    }
}
