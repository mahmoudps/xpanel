//! PowerDNS host operations for the BIND backend: DNSSEC keys through pdnsutil, the published
//! versus saved zone comparison, nameserver and zone checks against the local authoritative
//! listener, the zone catalog cleanup and the system resolvers. Every command has a fixed argv;
//! zone and host names are checked lowercase names, so none can become an option or a path.

use std::collections::BTreeSet;
use std::future::Future;

use futures::StreamExt;
use serde::Serialize;
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::crypto_util::{base64_decode, hex_encode, sha256_bytes};
use crate::error::xpanel_err;
use crate::executor::{CommandResult, LinuxHostExecutor};
use crate::ports::now_iso_utc;

pub const PDNSUTIL: &str = "/usr/bin/pdnsutil";
pub const PDNS_CONTROL: &str = "/usr/bin/pdns_control";
pub const DIG: &str = "/usr/bin/dig";
/// The tools ask only the server's own authoritative listener, never a recursive resolver.
pub const SERVER: &str = "127.0.0.1";
pub const PAGE_SIZE: usize = 25;
const NS_PER_ZONE_MAX: usize = 16;
const NS_HOSTS_PER_PAGE_MAX: usize = 32;
const MESSAGES_MAX: usize = 20;
/// Parallel host queries of one page.
const QUERIES_AT_ONCE: usize = 8;
pub const RESOLV_CONF: &str = "/etc/resolv.conf";
/// NetworkManager rewrites resolv.conf unless told not to.
pub const NM_DNS_NONE: &str = "/etc/NetworkManager/conf.d/90-xpanel-dns.conf";

/// Runs a fixed argv and reads files on the host; tests script both and record the argv.
pub trait HostRun: Sync {
    fn run(&self, argv: Vec<String>) -> impl Future<Output = CommandResult> + Send;
    fn read(&self, path: &str) -> impl Future<Output = Option<String>> + Send;
}

impl HostRun for LinuxHostExecutor {
    async fn run(&self, argv: Vec<String>) -> CommandResult {
        let ran = match argv.as_slice() {
            [program, .., dashes, unit] if program == "/usr/bin/systemctl" && dashes == "--" => {
                self.for_unit(unit).run_command(&argv).await
            }
            _ => self.run_command(&argv).await,
        };
        ran.unwrap_or_else(|e| CommandResult {
            ok: false,
            code: -1,
            stdout: String::new(),
            stderr: e.message,
        })
    }

    async fn read(&self, path: &str) -> Option<String> {
        self.read_file(path).await.ok().flatten()
    }
}

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|p| (*p).to_owned()).collect()
}

fn labels_ok(v: &str, underscore: bool) -> bool {
    v.len() <= 253
        && v.split('.').all(|l| {
            !l.is_empty()
                && l.len() <= 63
                && !l.starts_with('-')
                && !l.ends_with(['-', '_'])
                && l.bytes().all(|b| {
                    b.is_ascii_lowercase()
                        || b.is_ascii_digit()
                        || b == b'-'
                        || (underscore && b == b'_')
                })
        })
}

/// A lowercase ASCII (punycode) zone name of two or more labels, without a trailing dot.
pub fn is_zone(v: &str) -> bool {
    v.contains('.') && labels_ok(v, false)
}

/// A lowercase host name of LDH or underscore labels, without a trailing dot.
pub fn is_host(v: &str) -> bool {
    labels_ok(v, true)
}

pub(crate) fn bare(name: &str) -> String {
    name.trim_end_matches('.').to_ascii_lowercase()
}

/// A refusal that changed nothing, with the reason the page explains.
fn refuse(code: ErrorCode, message: &str, reason: &str) -> XpanelError {
    let mut e = xpanel_err(code, message);
    e.detail.insert("stateChanged".into(), Value::Bool(false));
    e.detail.insert("reason".into(), json!(reason));
    e
}

/// A failure after the host may already have changed.
fn unverified(message: &str, reason: &str) -> XpanelError {
    let mut e = xpanel_err(ErrorCode::ServiceUnavailable, message);
    e.detail.insert("stateChanged".into(), Value::Bool(true));
    e.detail
        .insert("verificationRequired".into(), Value::Bool(true));
    e.detail.insert("reason".into(), json!(reason));
    e
}

fn unrecognized(what: &str) -> XpanelError {
    refuse(
        ErrorCode::ServiceUnavailable,
        &format!("PowerDNS {what} could not be read"),
        "dnssec_observation_unrecognized",
    )
}

// ---- DNSSEC ---------------------------------------------------------------------------------

/// An RFC 8624 signing algorithm: the panel's short name, the DNSSEC mnemonic, the number.
#[derive(Debug, PartialEq, Eq)]
pub struct Algorithm {
    pub short: &'static str,
    pub name: &'static str,
    pub number: u8,
}

/// Algorithm 13 is the default; SHA-1 and DSA algorithms are not offered.
pub const ALGORITHMS: [Algorithm; 5] = [
    Algorithm {
        short: "ecdsa256",
        name: "ECDSAP256SHA256",
        number: 13,
    },
    Algorithm {
        short: "ecdsa384",
        name: "ECDSAP384SHA384",
        number: 14,
    },
    Algorithm {
        short: "ed25519",
        name: "ED25519",
        number: 15,
    },
    Algorithm {
        short: "rsasha256",
        name: "RSASHA256",
        number: 8,
    },
    Algorithm {
        short: "rsasha512",
        name: "RSASHA512",
        number: 10,
    },
];

/// The short name or the mnemonic the page shows.
pub fn algorithm(v: &str) -> Option<&'static Algorithm> {
    ALGORITHMS.iter().find(|a| a.short == v || a.name == v)
}

const VERBS: [&str; 5] = ["activate", "deactivate", "publish", "unpublish", "remove"];
/// RFC 9276: NSEC3 with no extra iterations and no salt; the second flag is opt-out.
const NSEC3_PLAIN: &str = "1 0 0 -";
const NSEC3_OPT_OUT: &str = "1 1 0 -";
const MAX_KEYS: usize = 6;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DnssecRequest {
    Read,
    Enable {
        algorithm: &'static Algorithm,
        split: bool,
    },
    Disable,
    AddKey {
        ksk: bool,
        algorithm: &'static Algorithm,
        active: bool,
    },
    Key {
        verb: &'static str,
        key_id: u32,
    },
    Nsec {
        nsec3: bool,
        opt_out: bool,
    },
    RolloverStart {
        key_id: u32,
    },
    RolloverFinish {
        key_id: u32,
        new_key_id: u32,
    },
}

impl DnssecRequest {
    /// The audit action of a change.
    pub fn action(&self) -> String {
        match self {
            Self::Read => "read".into(),
            Self::Enable { .. } => "enable".into(),
            Self::Disable => "disable".into(),
            Self::AddKey { .. } => "add_key".into(),
            Self::Key { verb, .. } => format!("key_{verb}"),
            Self::Nsec { .. } => "nsec".into(),
            Self::RolloverStart { .. } => "rollover_start".into(),
            Self::RolloverFinish { .. } => "rollover_finish".into(),
        }
    }
}

/// One request with exactly the fields its operation takes.
pub fn parse_dnssec_request(body: &Value) -> Result<DnssecRequest> {
    let bad = || {
        refuse(
            ErrorCode::Validation,
            "unsupported DNSSEC request",
            "dnssec_request_invalid",
        )
    };
    let obj = body.as_object().ok_or_else(bad)?;
    let keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    let has = |want: &[&str]| keys.len() == want.len() && want.iter().all(|k| obj.contains_key(*k));
    let id = |k: &str| {
        obj.get(k)
            .and_then(Value::as_u64)
            .filter(|v| (1..=999_999_999).contains(v))
            .map(|v| v as u32)
            .ok_or_else(bad)
    };
    let alg = || {
        obj.get("algorithm")
            .and_then(Value::as_str)
            .and_then(algorithm)
            .ok_or_else(bad)
    };
    let flag = |k: &str| obj.get(k).and_then(Value::as_bool).ok_or_else(bad);
    let text = |k: &str| obj.get(k).and_then(Value::as_str).unwrap_or("");
    match text("op") {
        "read" if has(&["op"]) => Ok(DnssecRequest::Read),
        "disable" if has(&["op"]) => Ok(DnssecRequest::Disable),
        "enable" if has(&["op", "algorithm", "layout"]) => Ok(DnssecRequest::Enable {
            algorithm: alg()?,
            split: match text("layout") {
                "csk" => false,
                "split" => true,
                _ => return Err(bad()),
            },
        }),
        "add-key" if has(&["op", "type", "algorithm", "active"]) => Ok(DnssecRequest::AddKey {
            ksk: match text("type") {
                "ksk" => true,
                "zsk" => false,
                _ => return Err(bad()),
            },
            algorithm: alg()?,
            active: flag("active")?,
        }),
        "key" if has(&["op", "verb", "keyId"]) => Ok(DnssecRequest::Key {
            verb: VERBS
                .into_iter()
                .find(|v| *v == text("verb"))
                .ok_or_else(bad)?,
            key_id: id("keyId")?,
        }),
        "nsec" if has(&["op", "mode", "optOut"]) => {
            let nsec3 = match text("mode") {
                "nsec" => false,
                "nsec3" => true,
                _ => return Err(bad()),
            };
            let opt_out = flag("optOut")?;
            if opt_out && !nsec3 {
                return Err(bad());
            }
            Ok(DnssecRequest::Nsec { nsec3, opt_out })
        }
        "rollover-start" if has(&["op", "keyId"]) => Ok(DnssecRequest::RolloverStart {
            key_id: id("keyId")?,
        }),
        "rollover-finish" if has(&["op", "keyId", "newKeyId"]) => {
            Ok(DnssecRequest::RolloverFinish {
                key_id: id("keyId")?,
                new_key_id: id("newKeyId")?,
            })
        }
        _ => Err(bad()),
    }
}

pub fn list_keys_argv(zone: &str) -> Vec<String> {
    argv(&[PDNSUTIL, "list-keys", zone])
}

pub fn show_zone_argv(zone: &str) -> Vec<String> {
    argv(&[PDNSUTIL, "show-zone", zone])
}

/// RSA keys get 2048 bits (RFC 8624); the curve algorithms have a fixed size.
pub fn add_key_argv(zone: &str, ksk: bool, alg: &Algorithm, active: bool) -> Vec<String> {
    let mut out = argv(&[
        PDNSUTIL,
        "add-zone-key",
        zone,
        if ksk { "ksk" } else { "zsk" },
        if active { "active" } else { "inactive" },
        "published",
    ]);
    if alg.short.starts_with("rsa") {
        out.push("2048".into());
    }
    out.push(alg.short.into());
    out
}

pub fn key_argv(verb: &str, zone: &str, id: u32) -> Vec<String> {
    argv(&[PDNSUTIL, &format!("{verb}-zone-key"), zone, &id.to_string()])
}

/// The effective settings; only the key store line is kept because others can hold secrets.
pub fn current_config_argv() -> Vec<String> {
    argv(&[PDNS_CONTROL, "current-config", "diff"])
}

/// The local authoritative answer with its signatures, for one apex type.
pub fn dnssec_dig_argv(zone: &str, kind: &str) -> Vec<String> {
    argv(&[
        DIG,
        "@127.0.0.1",
        zone,
        kind,
        "+dnssec",
        "+norecurse",
        "+noall",
        "+answer",
        "+nosplit",
        "+time=2",
        "+tries=1",
    ])
}

pub fn purge_argv(zone: &str) -> Vec<String> {
    argv(&[PDNS_CONTROL, "purge", &format!("{zone}$")])
}

/// The BIND backend reads NSEC3 settings when it loads the zone.
pub fn bind_reload_argv(zone: &str) -> Vec<String> {
    argv(&[PDNS_CONTROL, "bind-reload-now", zone])
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Ds {
    pub key_tag: u16,
    pub algorithm: u8,
    pub digest_type: u8,
    pub digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyView {
    pub id: u32,
    #[serde(rename = "type")]
    pub kind: String,
    pub active: bool,
    pub published: bool,
    pub bits: u32,
    pub algorithm: String,
    pub tag: u16,
    /// RDATA of the DNSKEY the local server publishes for this key, until then null.
    pub dnskey: Option<String>,
    pub ds: Vec<Ds>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Nsec {
    pub mode: &'static str,
    pub opt_out: bool,
    pub narrow: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DnssecView {
    pub zone: String,
    pub store: &'static str,
    pub served: bool,
    pub signing: &'static str,
    pub nsec: Option<Nsec>,
    pub keys: Vec<KeyView>,
    pub publication: &'static str,
    pub dnskey_ttl: Option<u32>,
    pub observed_at: String,
}

/// `pdnsutil list-keys`: `zone TYPE [Act|Inact] [Pub|Unpub] bits algorithm id location tag`
/// per key after a header.
pub fn parse_key_list(stdout: &str, zone: &str) -> Result<Vec<KeyView>> {
    let mut keys: Vec<KeyView> = Vec::new();
    for line in stdout.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let w: Vec<&str> = line.split_whitespace().collect();
        if bare(w[0]) != zone {
            if line.starts_with("Zone ") || line.bytes().all(|b| b == b'-') {
                continue;
            }
            return Err(unrecognized("key list"));
        }
        let mut at = 2;
        let mut state = |on: &str, off: &str| match w.get(at) {
            Some(v) if *v == on => {
                at += 1;
                true
            }
            Some(v) if *v == off => {
                at += 1;
                false
            }
            _ => false,
        };
        let active = state("Act", "Inact");
        let published = state("Pub", "Unpub");
        let rest = &w[at.min(w.len())..];
        let num = |v: &str, max: u64| v.parse::<u64>().ok().filter(|n| (1..=max).contains(n));
        let kind = w.get(1).copied().unwrap_or("");
        if rest.len() != 5
            || !["KSK", "ZSK", "CSK"].contains(&kind)
            || num(rest[0], 999_999).is_none()
            || !(2..=32).contains(&rest[1].len())
            || !rest[1]
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-')
            || num(rest[2], 999_999_999).is_none()
            || rest[4].parse::<u16>().is_err()
        {
            return Err(unrecognized("key list"));
        }
        let id = rest[2].parse().unwrap_or(0);
        if keys.iter().any(|k| k.id == id) {
            return Err(unrecognized("key list"));
        }
        keys.push(KeyView {
            id,
            kind: kind.into(),
            active,
            published,
            bits: rest[0].parse().unwrap_or(0),
            algorithm: rest[1].into(),
            tag: rest[4].parse().unwrap_or(0),
            dnskey: None,
            ds: Vec::new(),
        });
    }
    keys.sort_by_key(|k| k.id);
    Ok(keys)
}

/// `pdnsutil show-zone`: `Zone has NSEC semantics` or
/// `Zone has [NARROW ]hashed NSEC3 semantics, configuration: 1 F I S`.
pub fn parse_nsec(stdout: &str) -> Option<Nsec> {
    for line in stdout.lines().map(str::trim) {
        if line == "Zone has NSEC semantics" {
            return Some(Nsec {
                mode: "nsec",
                opt_out: false,
                narrow: false,
            });
        }
        let (narrow, rest) = match line
            .strip_prefix("Zone has NARROW hashed NSEC3 semantics, configuration: ")
        {
            Some(r) => (true, r),
            None => match line.strip_prefix("Zone has hashed NSEC3 semantics, configuration: ") {
                Some(r) => (false, r),
                None => continue,
            },
        };
        let p: Vec<&str> = rest.split_whitespace().collect();
        if p.len() == 4 && p[0] == "1" && (p[1] == "0" || p[1] == "1") {
            return Some(Nsec {
                mode: "nsec3",
                opt_out: p[1] == "1",
                narrow,
            });
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishedKey {
    pub ttl: u32,
    pub flags: u16,
    pub algorithm: u8,
    pub key: String,
}

fn answer_lines(stdout: &str) -> impl Iterator<Item = Vec<&str>> {
    stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with(';'))
        .map(|l| l.split_whitespace().collect())
}

/// `dig +noall +answer +nosplit` DNSKEY lines at the apex, and whether an RRSIG covers them.
pub fn parse_dnskeys(stdout: &str, zone: &str) -> Result<(Vec<PublishedKey>, bool)> {
    let (mut keys, mut signed) = (Vec::new(), false);
    for w in answer_lines(stdout) {
        if w.len() < 5 || bare(w[0]) != zone || w[2] != "IN" {
            return Err(unrecognized("DNSKEY answer"));
        }
        if w[3] == "RRSIG" {
            signed |= w[4] == "DNSKEY";
            continue;
        }
        let key_ok = w
            .get(7)
            .is_some_and(|k| base64_decode(k).is_some_and(|b| !b.is_empty()));
        if w[3] != "DNSKEY"
            || w.len() != 8
            || !matches!(w[4], "256" | "257")
            || w[5] != "3"
            || !key_ok
        {
            return Err(unrecognized("DNSKEY answer"));
        }
        keys.push(PublishedKey {
            ttl: w[1].parse().map_err(|_| unrecognized("DNSKEY answer"))?,
            flags: w[4].parse().unwrap_or(0),
            algorithm: w[6].parse().map_err(|_| unrecognized("DNSKEY answer"))?,
            key: w[7].into(),
        });
    }
    Ok((keys, signed))
}

/// Whether the SOA answer carries its RRSIG; None when no SOA came back (zone not served).
pub fn parse_soa_signed(stdout: &str, zone: &str) -> Result<Option<bool>> {
    let lines: Vec<Vec<&str>> = answer_lines(stdout).collect();
    if lines.iter().any(|w| {
        w.len() < 5 || bare(w[0]) != zone || w[2] != "IN" || !matches!(w[3], "SOA" | "RRSIG")
    }) {
        return Err(unrecognized("SOA answer"));
    }
    if !lines.iter().any(|w| w[3] == "SOA") {
        return Ok(None);
    }
    Ok(Some(lines.iter().any(|w| w[3] == "RRSIG" && w[4] == "SOA")))
}

fn dnskey_rdata(k: &PublishedKey) -> Vec<u8> {
    let mut out = vec![(k.flags >> 8) as u8, (k.flags & 0xff) as u8, 3, k.algorithm];
    out.extend(base64_decode(&k.key).unwrap_or_default());
    out
}

/// RFC 4034 appendix B key tag.
pub fn key_tag(k: &PublishedKey) -> u16 {
    let mut sum: u32 = 0;
    for (i, b) in dnskey_rdata(k).iter().enumerate() {
        sum += if i & 1 == 1 {
            u32::from(*b)
        } else {
            u32::from(*b) << 8
        };
    }
    ((sum + ((sum >> 16) & 0xffff)) & 0xffff) as u16
}

/// The RFC 4509 SHA-256 DS record of a published key-signing key.
pub fn ds_record(zone: &str, k: &PublishedKey) -> Ds {
    let mut data = Vec::new();
    for label in zone.split('.') {
        data.push(label.len() as u8);
        data.extend(label.as_bytes());
    }
    data.push(0);
    data.extend(dnskey_rdata(k));
    Ds {
        key_tag: key_tag(k),
        algorithm: k.algorithm,
        digest_type: 2,
        digest: hex_encode(&sha256_bytes(&data)).to_ascii_uppercase(),
    }
}

/// Reads the zone's key store, signing state and publication; changes nothing.
pub async fn read_dnssec_view<R: HostRun>(run: &R, zone: &str) -> Result<DnssecView> {
    let config = run.run(current_config_argv()).await;
    if !config.ok {
        return Err(refuse(
            ErrorCode::ServiceUnavailable,
            "the DNS server is not answering",
            "dns_service_unavailable",
        ));
    }
    let soa = run.run(dnssec_dig_argv(zone, "SOA")).await;
    let signed_soa = if soa.ok {
        parse_soa_signed(&soa.stdout, zone)?
    } else {
        None
    };
    let mut view = DnssecView {
        zone: zone.into(),
        store: "unconfigured",
        served: signed_soa.is_some(),
        signing: "unsigned",
        nsec: None,
        keys: Vec::new(),
        publication: "none",
        dnskey_ttl: None,
        observed_at: now_iso_utc(),
    };
    let configured = config.stdout.lines().any(|l| {
        l.trim()
            .strip_prefix("bind-dnssec-db")
            .and_then(|r| r.trim_start().strip_prefix('='))
            .is_some_and(|v| !v.trim().is_empty())
    });
    if !configured {
        return Ok(view);
    }
    view.store = "ready";
    let listed = run.run(list_keys_argv(zone)).await;
    if !listed.ok {
        return Err(refuse(
            ErrorCode::ServiceUnavailable,
            "the DNSSEC key store could not be read",
            "dnssec_key_store_unreadable",
        ));
    }
    view.keys = parse_key_list(&listed.stdout, zone)?;
    if view.keys.is_empty() {
        return Ok(view);
    }
    let shown = run.run(show_zone_argv(zone)).await;
    if !shown.ok {
        return Err(refuse(
            ErrorCode::ServiceUnavailable,
            "the DNSSEC zone settings could not be read",
            "dnssec_key_store_unreadable",
        ));
    }
    view.nsec = parse_nsec(&shown.stdout);
    let answer = run.run(dnssec_dig_argv(zone, "DNSKEY")).await;
    let (published, signed) = if answer.ok {
        parse_dnskeys(&answer.stdout, zone)?
    } else {
        (Vec::new(), false)
    };
    for key in &mut view.keys {
        let number = algorithm(&key.algorithm).map(|a| a.number);
        if let Some(m) = published
            .iter()
            .find(|p| key_tag(p) == key.tag && number.is_none_or(|n| n == p.algorithm))
        {
            key.dnskey = Some(format!("{} 3 {} {}", m.flags, m.algorithm, m.key));
            if m.flags == 257 {
                key.ds = vec![ds_record(zone, m)];
            }
        }
    }
    let expected = view.keys.iter().filter(|k| k.published).count();
    let current = expected == published.len()
        && view
            .keys
            .iter()
            .filter(|k| k.published)
            .all(|k| k.dnskey.is_some());
    view.signing = if signed_soa == Some(true) && signed && current {
        "signed"
    } else {
        "pending"
    };
    view.publication = if current { "current" } else { "pending" };
    view.dnskey_ttl = published.iter().map(|p| p.ttl).max();
    Ok(view)
}

/// Refusals that keep a signed zone verifiable.
pub fn assert_dnssec_change(view: &DnssecView, req: &DnssecRequest) -> Result<()> {
    let pre = |m: &str, r: &str| Err(refuse(ErrorCode::PreconditionFailed, m, r));
    if view.store != "ready" {
        return pre(
            "this DNS server has no DNSSEC key store configured",
            "dnssec_key_store_unavailable",
        );
    }
    if !view.served {
        return pre(
            "the zone is not served by the local DNS server",
            "zone_not_published",
        );
    }
    let key = |id: u32| {
        view.keys.iter().find(|k| k.id == id).ok_or_else(|| {
            refuse(
                ErrorCode::NotFound,
                "DNSSEC key not found",
                "dnssec_key_not_found",
            )
        })
    };
    let enable = matches!(req, DnssecRequest::Enable { .. });
    if enable && !view.keys.is_empty() {
        return pre("the zone already has DNSSEC keys", "dnssec_already_enabled");
    }
    if !enable && view.keys.is_empty() {
        return pre("DNSSEC is not enabled for this zone", "dnssec_not_enabled");
    }
    match req {
        DnssecRequest::Key { verb, key_id } => {
            let target = key(*key_id)?;
            let signer_left = view
                .keys
                .iter()
                .any(|k| k.id != target.id && k.active && k.kind != "ZSK");
            if matches!(*verb, "deactivate" | "remove") && target.active && !signer_left {
                return pre(
                    "the zone needs another active signing key first; turn DNSSEC off instead",
                    "last_active_key",
                );
            }
            if *verb == "unpublish" && target.active {
                return pre(
                    "an active key must stay published",
                    "active_key_unpublished",
                );
            }
            if *verb == "activate" && !target.published {
                return pre("publish the key before activating it", "key_unpublished");
            }
        }
        DnssecRequest::RolloverStart { key_id } => {
            if view.keys.len() >= MAX_KEYS {
                return pre(
                    "the zone already holds the maximum of 6 keys",
                    "dnssec_key_limit",
                );
            }
            if !key(*key_id)?.active {
                return pre("only an active key can be rolled over", "key_inactive");
            }
        }
        DnssecRequest::RolloverFinish { key_id, new_key_id } => {
            let (old, next) = (key(*key_id)?, key(*new_key_id)?);
            if old.id == next.id
                || old.kind != next.kind
                || old.algorithm != next.algorithm
                || !old.active
                || !next.published
            {
                return pre(
                    "the keys are not a started rollover pair",
                    "rollover_mismatch",
                );
            }
            if view.publication != "current" {
                return pre(
                    "the new key is not published by the DNS server yet",
                    "rollover_unpublished",
                );
            }
        }
        DnssecRequest::AddKey { .. } if view.keys.len() >= MAX_KEYS => {
            return pre(
                "the zone already holds the maximum of 6 keys",
                "dnssec_key_limit",
            );
        }
        _ => {}
    }
    Ok(())
}

/// The key store, which pdnsutil wrote, must show the change; publication may trail the
/// server's key cache.
fn change_visible(
    before: &DnssecView,
    after: &DnssecView,
    req: &DnssecRequest,
    added: &[u32],
) -> bool {
    let key = |id: u32| after.keys.iter().find(|k| k.id == id);
    match req {
        DnssecRequest::Read => true,
        DnssecRequest::Enable { .. }
        | DnssecRequest::AddKey { .. }
        | DnssecRequest::RolloverStart { .. } => {
            added.iter().all(|id| key(*id).is_some())
                && after.keys.len() == before.keys.len() + added.len()
        }
        DnssecRequest::Disable => after.keys.is_empty(),
        DnssecRequest::Nsec { nsec3, opt_out } => after
            .nsec
            .as_ref()
            .is_some_and(|n| (n.mode == "nsec3") == *nsec3 && n.opt_out == *opt_out),
        DnssecRequest::Key { verb, key_id } => match (*verb, key(*key_id)) {
            ("remove", found) => found.is_none(),
            ("activate", Some(k)) => k.active,
            ("deactivate", Some(k)) => !k.active,
            ("publish", Some(k)) => k.published,
            ("unpublish", Some(k)) => !k.published,
            _ => false,
        },
        DnssecRequest::RolloverFinish { key_id, new_key_id } => {
            let zsk = before
                .keys
                .iter()
                .any(|k| k.id == *key_id && k.kind == "ZSK");
            key(*new_key_id).is_some_and(|k| k.active)
                && if zsk {
                    key(*key_id).is_some_and(|k| !k.active)
                } else {
                    key(*key_id).is_none()
                }
        }
    }
}

/// Applies one checked change with pdnsutil, purges the zone's cached answers and reads the
/// result back. Returns the new view and the ids of keys it added.
pub async fn run_dnssec_change<R: HostRun>(
    run: &R,
    zone: &str,
    req: &DnssecRequest,
) -> Result<(DnssecView, Vec<u32>)> {
    let before = read_dnssec_view(run, zone).await?;
    assert_dnssec_change(&before, req)?;
    let mut steps: Vec<Vec<String>> = Vec::new();
    let mut adds: Vec<(bool, &Algorithm, bool)> = Vec::new();
    match req {
        DnssecRequest::Read => return Ok((before, Vec::new())),
        DnssecRequest::Enable { algorithm, split } => {
            adds.push((true, algorithm, true));
            if *split {
                adds.push((false, algorithm, true));
            }
        }
        DnssecRequest::Disable => steps.push(argv(&[PDNSUTIL, "disable-dnssec", zone])),
        DnssecRequest::AddKey {
            ksk,
            algorithm,
            active,
        } => adds.push((*ksk, algorithm, *active)),
        DnssecRequest::Key { verb, key_id } => steps.push(key_argv(verb, zone, *key_id)),
        DnssecRequest::Nsec {
            nsec3: true,
            opt_out,
        } => steps.push(argv(&[
            PDNSUTIL,
            "set-nsec3",
            zone,
            if *opt_out { NSEC3_OPT_OUT } else { NSEC3_PLAIN },
        ])),
        DnssecRequest::Nsec { .. } => steps.push(argv(&[PDNSUTIL, "unset-nsec3", zone])),
        DnssecRequest::RolloverStart { key_id } => {
            // A ZSK is pre-published inactive (RFC 6781 4.1.1.1); a KSK or CSK signs beside the
            // old one (double signature).
            let old = before
                .keys
                .iter()
                .find(|k| k.id == *key_id)
                .expect("asserted above");
            let alg = algorithm(&old.algorithm).ok_or_else(|| {
                refuse(
                    ErrorCode::PreconditionFailed,
                    "the key uses an algorithm this panel does not offer",
                    "algorithm_unsupported",
                )
            })?;
            let zsk = old.kind == "ZSK";
            adds.push((!zsk, alg, !zsk));
        }
        DnssecRequest::RolloverFinish { key_id, new_key_id } => {
            if before
                .keys
                .iter()
                .any(|k| k.id == *key_id && k.kind == "ZSK")
            {
                steps.push(key_argv("activate", zone, *new_key_id));
                steps.push(key_argv("deactivate", zone, *key_id));
            } else {
                steps.push(key_argv("remove", zone, *key_id));
            }
        }
    }
    let mut changed = false;
    let mut added = Vec::new();
    let failed = |changed: bool| {
        if changed {
            unverified(
                "the DNSSEC change was only partly applied",
                "dnssec_change_partial",
            )
        } else {
            refuse(
                ErrorCode::ServiceUnavailable,
                "PowerDNS refused the DNSSEC change",
                "dnssec_change_refused",
            )
        }
    };
    for (ksk, alg, active) in adds {
        let out = run.run(add_key_argv(zone, ksk, alg, active)).await;
        if !out.ok {
            return Err(failed(changed));
        }
        changed = true;
        let id = out.stdout.trim().parse::<u32>().ok().filter(|v| *v > 0);
        added.push(id.ok_or_else(|| {
            unverified(
                "PowerDNS added a key without reporting its id",
                "dnssec_change_unverified",
            )
        })?);
    }
    if matches!(req, DnssecRequest::Nsec { .. } | DnssecRequest::Disable) {
        steps.push(bind_reload_argv(zone));
    }
    steps.push(purge_argv(zone));
    for step in steps {
        if !run.run(step).await.ok {
            return Err(failed(changed));
        }
        changed = true;
    }
    let after = read_dnssec_view(run, zone).await.map_err(|_| {
        unverified(
            "the DNSSEC change was applied but could not be read back",
            "dnssec_change_unverified",
        )
    })?;
    if !change_visible(&before, &after, req, &added) {
        return Err(unverified(
            "the DNSSEC key store does not show the change",
            "dnssec_change_unverified",
        ));
    }
    Ok((after, added))
}

// ---- DNS tools ------------------------------------------------------------------------------

/// A saved zone the tools name: the state serial and its saved apex nameservers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedZone {
    pub name: String,
    pub serial: u64,
    pub ns: Vec<String>,
}

/// The saved zones xPanel renders, in name order.
pub fn saved_zones(zones: &[crate::ports::DnsZoneRecord]) -> Vec<SavedZone> {
    let mut out: Vec<SavedZone> = zones
        .iter()
        .filter(|z| is_zone(&z.name))
        .map(|z| {
            let ns: BTreeSet<String> = z
                .records
                .iter()
                .filter(|r| r.record_type.eq_ignore_ascii_case("NS") && r.name == "@")
                .map(|r| bare(&r.content))
                .filter(|h| is_host(h))
                .collect();
            SavedZone {
                name: z.name.clone(),
                serial: z.serial,
                ns: ns.into_iter().collect(),
            }
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// The requested page of `total` rows: (page, pages, first index).
pub fn page_of(total: usize, requested: Option<&str>) -> Result<(usize, usize, usize)> {
    let pages = total.div_ceil(PAGE_SIZE).max(1);
    let page = requested
        .and_then(|p| p.parse::<usize>().ok())
        .filter(|p| (1..=pages).contains(p))
        .ok_or_else(|| {
            refuse(
                ErrorCode::Validation,
                &format!("page must be 1..{pages}"),
                "page_invalid",
            )
        })?;
    Ok((page, pages, (page - 1) * PAGE_SIZE))
}

pub fn dig_argv(name: &str, kind: &str) -> Vec<String> {
    argv(&[
        DIG,
        "@127.0.0.1",
        name,
        kind,
        "+norecurse",
        "+noall",
        "+comments",
        "+answer",
        "+nosplit",
        "+time=2",
        "+tries=1",
    ])
}

/// Runs host queries a few at a time and keeps their order. The futures are made first, so
/// the stream holds no closure.
pub(crate) async fn at_most<T>(futures: Vec<impl Future<Output = T>>) -> Vec<T> {
    futures::stream::iter(futures)
        .buffered(QUERIES_AT_ONCE)
        .collect()
        .await
}

/// The answer state of a dig query and the RDATA words of its answers of `kind`.
pub fn parse_dig(out: &CommandResult, kind: &str) -> (&'static str, Vec<Vec<String>>) {
    let status = out
        .stdout
        .lines()
        .find_map(|l| l.split("status: ").nth(1))
        .map(|s| s.split(',').next().unwrap_or("").trim());
    let answers: Vec<Vec<String>> = answer_lines(&out.stdout)
        .filter(|w| w.len() > 4 && w[2] == "IN" && w[3] == kind)
        .map(|w| w[4..].iter().map(|s| (*s).to_owned()).collect())
        .collect();
    let state = match status {
        Some("NOERROR") if !answers.is_empty() => "answered",
        Some("NOERROR") => "no-data",
        Some("NXDOMAIN") => "nxdomain",
        Some("REFUSED") => "refused",
        Some("SERVFAIL") => "servfail",
        None if out.code == 9 => "no-response",
        _ => "unavailable",
    };
    (state, answers)
}

/// The SOA serial in a rendered zone file: the `@ ttl IN SOA mname rname serial ...` line.
pub fn zone_file_serial(content: &str, zone: &str) -> Option<u64> {
    content.lines().find_map(|l| {
        let w: Vec<&str> = l.split_whitespace().collect();
        (w.len() >= 7 && w[2] == "IN" && w[3] == "SOA" && (w[0] == "@" || bare(w[0]) == zone))
            .then(|| w[6].parse().ok())
            .flatten()
    })
}

async fn live_soa<R: HostRun>(run: &R, zone: &str) -> (&'static str, Option<u64>) {
    let (state, answers) = parse_dig(&run.run(dig_argv(zone, "SOA")).await, "SOA");
    match answers
        .first()
        .and_then(|a| a.get(2))
        .and_then(|s| s.parse::<u64>().ok())
    {
        Some(serial) if state == "answered" => (state, Some(serial)),
        _ if state == "answered" => ("unavailable", None),
        _ => (state, None),
    }
}

/// `reachable` when PowerDNS answers its control socket, `unavailable` without pdns_control.
pub async fn control_state<R: HostRun>(run: &R) -> &'static str {
    let out = run.run(argv(&[PDNS_CONTROL, "rping"])).await;
    match (out.ok, out.code) {
        (true, _) if out.stdout.contains("PONG") => "reachable",
        (_, -1) => "unavailable",
        _ => "unreachable",
    }
}

async fn compare_one<R: HostRun>(run: &R, z: &SavedZone, zone_dir: &str) -> Value {
    let (file, file_serial) = match run.read(&format!("{zone_dir}/{}.zone", z.name)).await {
        None => ("missing", None),
        Some(text) => match zone_file_serial(&text, &z.name) {
            Some(s) => ("parsed", Some(s)),
            None => ("malformed", None),
        },
    };
    let (state, serial) = live_soa(run, &z.name).await;
    let (ns_state, ns) = parse_dig(&run.run(dig_argv(&z.name, "NS")).await, "NS");
    let mut live_ns: Vec<String> = ns
        .iter()
        .filter_map(|w| w.first())
        .map(|h| bare(h))
        .collect();
    live_ns.sort();
    live_ns.dedup();
    let ns_state = if ns_state == "answered" && !live_ns.iter().all(|h| is_host(h)) {
        "unavailable"
    } else {
        ns_state
    };
    if ns_state != "answered" {
        live_ns.clear();
    }
    let mut drift = Vec::new();
    if state != "answered" {
        drift.push("not-answered");
    }
    if file != "parsed" {
        drift.push("file-not-parsed");
    }
    if let (Some(l), Some(f)) = (serial, file_serial)
        && l != f
    {
        drift.push("serial-differs-from-file");
    }
    // xPanel serials are YYYYMMDDnn and never wrap, so plain order is RFC 1982 order here.
    if serial.is_some_and(|l| l < z.serial) {
        drift.push("serial-behind-saved");
    }
    if ns_state != "answered" {
        drift.push("ns-not-answered");
    } else if live_ns != z.ns {
        drift.push("ns-differs");
    }
    json!({
        "zone": z.name,
        "saved": { "stateSerial": z.serial, "file": file, "fileSerial": file_serial, "ns": z.ns },
        "live": { "state": state, "serial": serial, "nsState": ns_state, "ns": live_ns },
        "drift": drift,
    })
}

/// Published (the local authoritative answer) against saved (state serial, rendered zone file
/// and saved apex NS) for one page of zones.
pub async fn compare_zones<R: HostRun>(
    run: &R,
    all: &[SavedZone],
    page: Option<&str>,
    zone_dir: &str,
) -> Result<Value> {
    let (page, pages, start) = page_of(all.len(), page)?;
    let control = control_state(run).await;
    let rows = at_most(
        all.iter()
            .skip(start)
            .take(PAGE_SIZE)
            .map(|z| compare_one(run, z, zone_dir))
            .collect(),
    )
    .await;
    Ok(json!({
        "observedAt": now_iso_utc(), "server": SERVER, "control": control,
        "page": page, "pages": pages, "total": all.len(), "zones": rows,
    }))
}

async fn host_addresses<R: HostRun>(run: &R, host: &str) -> (&'static str, Vec<String>) {
    let (s4, a4) = parse_dig(&run.run(dig_argv(host, "A")).await, "A");
    let (s6, a6) = parse_dig(&run.run(dig_argv(host, "AAAA")).await, "AAAA");
    let found: Vec<String> = a4
        .iter()
        .chain(&a6)
        .filter_map(|w| w.first())
        .filter(|a| a.parse::<std::net::IpAddr>().is_ok())
        .map(|a| a.to_ascii_lowercase())
        .take(16)
        .collect();
    let state = if !found.is_empty() {
        "answered"
    } else if s4 == "nxdomain" || s6 == "nxdomain" {
        "nxdomain"
    } else if [s4, s6]
        .iter()
        .all(|s| matches!(*s, "no-data" | "answered"))
    {
        "no-data"
    } else if s4 != "no-data" && s4 != "answered" {
        s4
    } else {
        s6
    };
    (state, found)
}

/// Saved apex nameservers of one page of zones, resolved through the local listener only:
/// `answers` when one is this server and it serves the zone.
pub async fn check_nameservers<R: HostRun>(
    run: &R,
    all: &[SavedZone],
    page: Option<&str>,
    local: &BTreeSet<String>,
) -> Result<Value> {
    let (page, pages, start) = page_of(all.len(), page)?;
    let zones: Vec<&SavedZone> = all.iter().skip(start).take(PAGE_SIZE).collect();
    let mut hosts: Vec<String> = zones
        .iter()
        .flat_map(|z| z.ns.iter().take(NS_PER_ZONE_MAX).cloned())
        .collect();
    hosts.sort();
    hosts.dedup();
    hosts.truncate(NS_HOSTS_PER_PAGE_MAX);
    let found = at_most(hosts.iter().map(|h| host_addresses(run, h)).collect()).await;
    let resolved: Vec<(String, (&str, Vec<String>))> = hosts.into_iter().zip(found).collect();
    let soas: Vec<&str> = at_most(zones.iter().map(|z| live_soa(run, &z.name)).collect())
        .await
        .into_iter()
        .map(|(state, _)| state)
        .collect();
    let rows: Vec<Value> = zones
        .iter()
        .zip(soas)
        .map(|(z, soa)| {
            let nameservers: Vec<Value> = z
                .ns
                .iter()
                .take(NS_PER_ZONE_MAX)
                .map(|host| {
                    let Some((_, (state, found))) = resolved.iter().find(|(h, _)| h == host) else {
                        return json!({ "host": host, "state": "unavailable", "addresses": [], "result": "not-checked" });
                    };
                    let addresses: Vec<Value> = found
                        .iter()
                        .map(|a| json!({ "address": a, "thisServer": local.contains(a) }))
                        .collect();
                    let ours = found.iter().any(|a| local.contains(a));
                    let result = match *state {
                        "answered" if ours && soa == "answered" => "answers",
                        "answered" if ours => "no-answer",
                        "answered" => "other-server",
                        "nxdomain" | "no-data" => "not-resolved",
                        "refused" => "not-local",
                        _ => "unavailable",
                    };
                    json!({ "host": host, "state": state, "addresses": addresses, "result": result })
                })
                .collect();
            json!({ "zone": z.name, "soa": soa, "nameservers": nameservers, "truncated": z.ns.len() > NS_PER_ZONE_MAX })
        })
        .collect();
    Ok(json!({
        "observedAt": now_iso_utc(), "server": SERVER,
        "page": page, "pages": pages, "total": all.len(), "zones": rows,
    }))
}

/// `pdnsutil check-zone` of one zone: it exits 1 when it found errors, which is a finished check.
pub fn parse_zone_check(zone: &str, out: &CommandResult) -> Value {
    let text = format!("{}\n{}", out.stdout, out.stderr);
    let messages: Vec<String> = text
        .lines()
        .filter(|l| l.starts_with("[Error]") || l.starts_with("[Warning]"))
        .take(MESSAGES_MAX)
        .map(|l| l.chars().take(300).collect())
        .collect();
    let summary = text.lines().find_map(|l| {
        let rest = l.strip_prefix("Checked ")?;
        let (records, rest) = rest.split_once(" records of '")?;
        let (name, rest) = rest.split_once("', ")?;
        let (errors, rest) = rest.split_once(" errors, ")?;
        let warnings = rest.strip_suffix(" warnings.")?;
        (bare(name) == zone).then_some((
            records.parse::<u64>().ok()?,
            errors.parse::<u64>().ok()?,
            warnings.parse::<u64>().ok()?,
        ))
    });
    let state = match summary {
        Some((_, 0, _)) if out.ok => "passed",
        Some((_, e, _)) if !out.ok && e > 0 && out.code == 1 => "failed",
        _ => "unavailable",
    };
    let (records, errors, warnings) = match summary.filter(|_| state != "unavailable") {
        Some((r, e, w)) => (json!(r), json!(e), json!(w)),
        None => (Value::Null, Value::Null, Value::Null),
    };
    json!({ "zone": zone, "state": state, "records": records, "errors": errors, "warnings": warnings, "messages": messages })
}

async fn check_one<R: HostRun>(run: &R, zone: &str) -> Value {
    parse_zone_check(zone, &run.run(argv(&[PDNSUTIL, "check-zone", zone])).await)
}

/// Checks one page of saved zones with pdnsutil; read-only.
pub async fn check_zones<R: HostRun>(
    run: &R,
    all: &[SavedZone],
    page: Option<&str>,
) -> Result<Value> {
    let (page, pages, start) = page_of(all.len(), page)?;
    let rows = at_most(
        all.iter()
            .skip(start)
            .take(PAGE_SIZE)
            .map(|z| check_one(run, &z.name))
            .collect(),
    )
    .await;
    Ok(json!({
        "observedAt": now_iso_utc(), "server": SERVER,
        "page": page, "pages": pages, "total": all.len(), "zones": rows,
    }))
}

/// The IPv4 addresses the local listener gives `name`.
pub async fn lookup<R: HostRun>(run: &R, name: &str) -> Result<Value> {
    if !is_host(name) {
        return Err(refuse(
            ErrorCode::Validation,
            "a host name is required",
            "host_invalid",
        ));
    }
    let (state, answers) = parse_dig(&run.run(dig_argv(name, "A")).await, "A");
    let addresses: Vec<&String> = answers.iter().filter_map(|w| w.first()).collect();
    Ok(json!({ "name": name, "state": state, "addresses": addresses }))
}

// ---- Catalog cleanup ------------------------------------------------------------------------

/// Duplicate and unsaved stanzas of the PowerDNS catalog, and zone files no saved zone renders.
pub fn scan_catalog(
    catalog: Option<&str>,
    saved: &[String],
    files: &[String],
    truncated: bool,
) -> Value {
    let mut seen = BTreeSet::new();
    let mut duplicates = BTreeSet::new();
    let mut stanzas = 0;
    for line in catalog.unwrap_or("").lines() {
        let Some(name) = line
            .trim()
            .strip_prefix("zone \"")
            .and_then(|r| r.split_once('"'))
            .filter(|(_, rest)| rest.trim_start().starts_with('{'))
            .map(|(n, _)| n.to_owned())
        else {
            continue;
        };
        stanzas += 1;
        if !seen.insert(name.clone()) {
            duplicates.insert(name);
        }
    }
    let orphan_stanzas: Vec<&String> = seen.iter().filter(|n| !saved.contains(n)).collect();
    let mut orphan_files: Vec<&String> = files
        .iter()
        .filter(|f| {
            f.strip_suffix(".zone")
                .is_some_and(|z| !saved.iter().any(|s| s == z))
        })
        .collect();
    orphan_files.sort();
    json!({
        "observedAt": now_iso_utc(),
        "catalog": if catalog.is_some() { "read" } else { "absent" },
        "stanzas": stanzas,
        "duplicates": duplicates,
        "orphanStanzas": orphan_stanzas,
        "orphanFiles": orphan_files,
        "truncated": truncated,
    })
}

/// The zone files in `dir`: plain `<zone>.zone` names only, at most `max`.
pub fn list_zone_files(dir: &str, max: usize) -> (Vec<String>, bool) {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (out, false);
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if e.file_type().is_ok_and(|t| t.is_file())
            && name.strip_suffix(".zone").is_some_and(is_zone)
        {
            if out.len() == max {
                return (out, true);
            }
            out.push(name);
        }
    }
    out.sort();
    (out, false)
}

// ---- System resolvers -----------------------------------------------------------------------

/// A primary and a secondary resolver, a tertiary optional: distinct IPv4 or IPv6 addresses.
pub fn validate_resolvers(raw: &Value) -> Result<Vec<String>> {
    let list = raw
        .as_array()
        .filter(|a| (2..=3).contains(&a.len()))
        .ok_or_else(|| {
            refuse(
                ErrorCode::Validation,
                "a primary and a secondary resolver are required, a tertiary is optional",
                "resolver_count",
            )
        })?;
    let mut out = Vec::new();
    for item in list {
        let ip: std::net::IpAddr = item
            .as_str()
            .and_then(|s| s.trim().parse().ok())
            .ok_or_else(|| {
                refuse(
                    ErrorCode::Validation,
                    "each resolver must be an IPv4 or IPv6 address",
                    "resolver_invalid",
                )
            })?;
        let ip = ip.to_string();
        if out.contains(&ip) {
            return Err(refuse(
                ErrorCode::Validation,
                "each resolver may be listed once",
                "resolver_duplicate",
            ));
        }
        out.push(ip);
    }
    Ok(out)
}

/// resolv.conf(5): the saved nameservers in order; search, domain, options and sortlist lines
/// of the live file stay.
pub fn render_resolv_conf(resolvers: &[String], previous: Option<&str>) -> String {
    let mut lines = vec!["# Managed by xPanel: WHM Resolver Configuration".to_owned()];
    lines.extend(resolvers.iter().map(|r| format!("nameserver {r}")));
    lines.extend(
        previous
            .unwrap_or("")
            .lines()
            .filter(|l| {
                let w = l.trim_start();
                ["search", "domain", "options", "sortlist"].iter().any(|k| {
                    w.strip_prefix(k)
                        .is_some_and(|r| r.starts_with([' ', '\t']))
                })
            })
            .map(str::to_owned),
    );
    lines.join("\n") + "\n"
}

pub const NM_DNS_NONE_CONTENT: &str = "# Managed by xPanel: resolv.conf is rendered from WHM Resolver Configuration\n[main]\ndns=none\n";

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// Answers by the argv joined with spaces; records every argv it was given.
    #[derive(Default)]
    struct Fake {
        answers: Mutex<HashMap<String, Vec<CommandResult>>>,
        files: HashMap<String, String>,
        calls: Mutex<Vec<String>>,
    }

    fn ok(stdout: &str) -> CommandResult {
        CommandResult {
            ok: true,
            code: 0,
            stdout: stdout.into(),
            stderr: String::new(),
        }
    }

    impl Fake {
        fn answer(&self, cmd: &str, out: CommandResult) {
            self.answers
                .lock()
                .unwrap()
                .entry(cmd.into())
                .or_default()
                .push(out);
        }
        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl HostRun for Fake {
        async fn run(&self, argv: Vec<String>) -> CommandResult {
            let cmd = argv.join(" ");
            self.calls.lock().unwrap().push(cmd.clone());
            let mut map = self.answers.lock().unwrap();
            match map.get_mut(&cmd) {
                Some(list) if list.len() > 1 => list.remove(0),
                Some(list) => list[0].clone(),
                None => CommandResult {
                    ok: false,
                    code: 1,
                    stdout: String::new(),
                    stderr: "no answer".into(),
                },
            }
        }
        async fn read(&self, path: &str) -> Option<String> {
            self.files.get(path).cloned()
        }
    }

    const KSK: &str =
        "mdsswUyr3DPW132mOi8V9xESWE8jTo0dxCjjnopKl+GqJxpVXckHAeF+KkxLbxILfDLUT0rAK9iUzy1L53eKGQ==";
    const SOA_SIGNED: &str = "example.com. 3600 IN SOA ns1.example.net. hostmaster.example.com. 2026121601 3600 1800 1209600 3600\nexample.com. 3600 IN RRSIG SOA 13 2 3600 x y 1 example.com. sig\n";

    fn signed_host(fake: &Fake, keys_after: &str) {
        fake.answer(
            "/usr/bin/pdns_control current-config diff",
            ok("bind-dnssec-db=/var/lib/powerdns/dnssec.db\n"),
        );
        fake.answer(
            &dnssec_dig_argv("example.com", "SOA").join(" "),
            ok(SOA_SIGNED),
        );
        fake.answer("/usr/bin/pdnsutil list-keys example.com", ok(""));
        fake.answer("/usr/bin/pdnsutil list-keys example.com", ok(keys_after));
        fake.answer(
            "/usr/bin/pdnsutil show-zone example.com",
            ok("Zone has NSEC semantics\n"),
        );
        fake.answer(
            &dnssec_dig_argv("example.com", "DNSKEY").join(" "),
            ok(&format!("example.com. 3600 IN DNSKEY 257 3 13 {KSK}\nexample.com. 3600 IN RRSIG DNSKEY 13 2 3600 x y 1 example.com. sig\n")),
        );
    }

    #[test]
    fn requests_take_exactly_their_fields_and_the_page_mnemonic() {
        let enable = parse_dnssec_request(
            &json!({ "op": "enable", "algorithm": "ECDSAP256SHA256", "layout": "csk" }),
        )
        .unwrap();
        assert_eq!(
            enable,
            DnssecRequest::Enable {
                algorithm: &ALGORITHMS[0],
                split: false
            }
        );
        for bad in [
            json!({ "op": "enable", "algorithm": "RSASHA1", "layout": "csk" }),
            json!({ "op": "disable", "confirm": "x" }),
            json!({ "op": "key", "verb": "rm", "keyId": 1 }),
            json!({ "op": "nsec", "mode": "nsec", "optOut": true }),
            json!({ "op": "key", "verb": "remove", "keyId": 0 }),
        ] {
            assert!(parse_dnssec_request(&bad).is_err(), "{bad}");
        }
        assert_eq!(
            add_key_argv("example.com", true, &ALGORITHMS[3], true),
            argv(&[
                PDNSUTIL,
                "add-zone-key",
                "example.com",
                "ksk",
                "active",
                "published",
                "2048",
                "rsasha256"
            ])
        );
        assert!(
            !is_zone("-x.com") && !is_zone("com") && !is_zone("Ex.com") && is_zone("xn--b.example")
        );
    }

    /// Printed by pdnsutil 4.7.3, 4.9.20 and 5.0.2, which agree, for a split signed zone with a key
    /// waiting for its rollover and one taken out of the zone.
    #[test]
    fn the_output_of_the_real_pdnsutil_is_read() {
        let listed = "\
Zone                          Type Act Pub Size    Algorithm       ID   Location    Keytag
------------------------------------------------------------------------------------------
example.com                   ZSK  Act Pub 256     ECDSAP256SHA256 2    cryptokeys  15447
example.com                   ZSK      Pub 256     ECDSAP256SHA256 3    cryptokeys  58356
example.com                   KSK  Act Pub 256     ECDSAP256SHA256 1    cryptokeys  49988
example.com                   CSK          2048    RSASHA256       4    cryptokeys  45303
";
        let keys = parse_key_list(listed, "example.com").unwrap();
        let seen: Vec<_> = keys
            .iter()
            .map(|k| (k.id, k.kind.as_str(), k.active, k.published, k.bits, k.tag))
            .collect();
        assert_eq!(
            seen,
            [
                (1, "KSK", true, true, 256, 49988),
                (2, "ZSK", true, true, 256, 15447),
                (3, "ZSK", false, true, 256, 58356),
                (4, "CSK", false, false, 2048, 45303),
            ]
        );
        let shown = |line: &str| {
            parse_nsec(&format!(
                "This is a Master zone\nMetadata items: None\n{line}\nkeys: \n"
            ))
            .map(|n| (n.mode, n.opt_out))
        };
        assert_eq!(shown("Zone has NSEC semantics"), Some(("nsec", false)));
        let nsec3 = "Zone has hashed NSEC3 semantics, configuration: 1 1 0 -";
        assert_eq!(shown(nsec3), Some(("nsec3", true)));
        assert_eq!(shown("Zone is not actively secured"), None);
    }

    #[test]
    fn key_tag_and_ds_follow_rfc_4034_and_4509() {
        // RFC 6605 section 6.1: the ECDSA P-256 example KSK of example.net.
        let key = PublishedKey { ttl: 3600, flags: 257, algorithm: 13, key: "GojIhhXUN/u4v54ZQqGSnyhWJwaubCvTmeexv7bR6edbkrSqQpF64cYbcB7wNcP+e+MAnLr+Wi9xMWyQLc8NAA==".into() };
        assert_eq!(key_tag(&key), 55648);
        let ds = ds_record("example.net", &key);
        assert_eq!(
            ds.digest,
            "B4C8C1FE2E7477127B27115656AD6256F424625BF5C1E2770CE6D6E37DF61D17"
        );
    }

    #[tokio::test]
    async fn enabling_adds_a_csk_purges_and_reads_back_the_signed_zone() {
        let fake = Fake::default();
        let tag = key_tag(&PublishedKey {
            ttl: 0,
            flags: 257,
            algorithm: 13,
            key: KSK.into(),
        });
        signed_host(
            &fake,
            &format!("example.com CSK Act Pub 256 ECDSAP256SHA256 7 cryptokeys {tag}\n"),
        );
        fake.answer(
            "/usr/bin/pdnsutil add-zone-key example.com ksk active published ecdsa256",
            ok("7\n"),
        );
        fake.answer("/usr/bin/pdns_control purge example.com$", ok("1"));
        let req = parse_dnssec_request(
            &json!({ "op": "enable", "algorithm": "ecdsa256", "layout": "csk" }),
        )
        .unwrap();
        let (view, added) = run_dnssec_change(&fake, "example.com", &req).await.unwrap();
        assert_eq!(added, vec![7]);
        assert_eq!(
            (view.signing, view.publication, view.dnskey_ttl),
            ("signed", "current", Some(3600))
        );
        assert_eq!(view.keys[0].ds.len(), 1);
        let calls = fake.calls();
        let add = calls
            .iter()
            .position(|c| c.contains("add-zone-key"))
            .unwrap();
        let purge = calls
            .iter()
            .position(|c| c.ends_with("purge example.com$"))
            .unwrap();
        assert!(add < purge, "{calls:?}");
        assert!(calls.iter().all(|c| !c.contains("disable-dnssec")));
    }

    #[tokio::test]
    async fn the_last_signing_key_is_never_removed_and_refusals_change_nothing() {
        let fake = Fake::default();
        signed_host(&fake, "");
        fake.answer(
            "/usr/bin/pdnsutil list-keys example.com",
            ok("example.com CSK Act Pub 256 ECDSAP256SHA256 7 cryptokeys 1\n"),
        );
        let req = DnssecRequest::Key {
            verb: "remove",
            key_id: 7,
        };
        let mut calls = Vec::new();
        for _ in 0..1 {
            let err = run_dnssec_change(&fake, "example.com", &req).await;
            calls = fake.calls();
            assert!(err.is_err());
        }
        assert!(
            calls.iter().all(|c| !c.contains("remove-zone-key")),
            "{calls:?}"
        );
    }

    #[tokio::test]
    async fn an_unconfigured_key_store_reads_unsigned() {
        let fake = Fake::default();
        fake.answer(
            "/usr/bin/pdns_control current-config diff",
            ok("launch=bind\n"),
        );
        fake.answer(
            &dnssec_dig_argv("example.com", "SOA").join(" "),
            ok("example.com. 3600 IN SOA a. b. 1 2 3 4 5\n"),
        );
        let view = read_dnssec_view(&fake, "example.com").await.unwrap();
        assert_eq!(
            (view.store, view.served, view.signing),
            ("unconfigured", true, "unsigned")
        );
    }

    #[tokio::test]
    async fn compare_reports_drift_from_file_and_listener() {
        let mut fake = Fake::default();
        fake.files.insert("/z/example.com.zone".into(), "$ORIGIN example.com.\n@\t3600\tIN\tSOA\tns1.example.net. hostmaster.example.com. 5 3600 1800 1209600 3600\n".into());
        fake.answer("/usr/bin/pdns_control rping", ok("PONG\n"));
        fake.answer(&dig_argv("example.com", "SOA").join(" "), ok(";; ->>HEADER<<- opcode: QUERY, status: NOERROR, id: 1\nexample.com. 3600 IN SOA ns1.example.net. h. 4 1 2 3 4\n"));
        fake.answer(&dig_argv("example.com", "NS").join(" "), ok(";; ->>HEADER<<- opcode: QUERY, status: NOERROR, id: 2\nexample.com. 3600 IN NS NS2.example.net.\n"));
        let zones = vec![SavedZone {
            name: "example.com".into(),
            serial: 5,
            ns: vec!["ns1.example.net".into()],
        }];
        let out = compare_zones(&fake, &zones, Some("1"), "/z").await.unwrap();
        assert_eq!(out["control"], "reachable");
        assert_eq!(
            out["zones"][0]["drift"],
            json!([
                "serial-differs-from-file",
                "serial-behind-saved",
                "ns-differs"
            ])
        );
        assert_eq!(out["zones"][0]["live"]["ns"], json!(["ns2.example.net"]));
        assert!(compare_zones(&fake, &zones, Some("2"), "/z").await.is_err());
    }

    #[tokio::test]
    async fn nameservers_on_this_server_answer() {
        let fake = Fake::default();
        fake.answer(&dig_argv("ns1.example.com", "A").join(" "), ok(";; ->>HEADER<<- opcode: QUERY, status: NOERROR, id: 1\nns1.example.com. 60 IN A 192.0.2.10\n"));
        fake.answer(
            &dig_argv("ns1.example.com", "AAAA").join(" "),
            ok(";; ->>HEADER<<- opcode: QUERY, status: NOERROR, id: 1\n"),
        );
        fake.answer(&dig_argv("example.com", "SOA").join(" "), ok(";; ->>HEADER<<- opcode: QUERY, status: NOERROR, id: 1\nexample.com. 1 IN SOA a. b. 9 1 2 3 4\n"));
        fake.answer(
            &dig_argv("ns2.example.org", "A").join(" "),
            ok(";; ->>HEADER<<- opcode: QUERY, status: REFUSED, id: 1\n"),
        );
        fake.answer(
            &dig_argv("ns2.example.org", "AAAA").join(" "),
            ok(";; ->>HEADER<<- opcode: QUERY, status: REFUSED, id: 1\n"),
        );
        let zones = vec![SavedZone {
            name: "example.com".into(),
            serial: 9,
            ns: vec!["ns1.example.com".into(), "ns2.example.org".into()],
        }];
        let local: BTreeSet<String> = ["192.0.2.10".to_owned()].into();
        let out = check_nameservers(&fake, &zones, Some("1"), &local)
            .await
            .unwrap();
        assert_eq!(out["zones"][0]["nameservers"][0]["result"], "answers");
        assert_eq!(out["zones"][0]["nameservers"][1]["result"], "not-local");
    }

    #[test]
    fn zone_checks_cleanup_scan_and_resolv_conf() {
        let failed = CommandResult {
            ok: false,
            code: 1,
            stdout:
                "[Error] bad CNAME\nChecked 4 records of 'example.com', 1 errors, 0 warnings.\n"
                    .into(),
            stderr: String::new(),
        };
        let row = parse_zone_check("example.com", &failed);
        assert_eq!(
            (row["state"].as_str(), row["errors"].as_u64()),
            (Some("failed"), Some(1))
        );
        assert_eq!(row["messages"], json!(["[Error] bad CNAME"]));
        let scan = scan_catalog(
            Some(
                "zone \"a.com\" {\n  type master;\n};\nzone \"a.com\" {\n};\nzone \"old.com\" {\n};\n",
            ),
            &["a.com".into()],
            &["a.com.zone".into(), "old.com.zone".into()],
            false,
        );
        assert_eq!(
            (
                scan["duplicates"].clone(),
                scan["orphanStanzas"].clone(),
                scan["orphanFiles"].clone()
            ),
            (
                json!(["a.com"]),
                json!(["old.com"]),
                json!(["old.com.zone"])
            )
        );
        let conf = render_resolv_conf(
            &["192.0.2.1".into(), "2001:db8::1".into()],
            Some("nameserver 127.0.0.53\nsearch lan\noptions edns0\n"),
        );
        assert_eq!(
            conf,
            "# Managed by xPanel: WHM Resolver Configuration\nnameserver 192.0.2.1\nnameserver 2001:db8::1\nsearch lan\noptions edns0\n"
        );
        assert!(validate_resolvers(&json!(["192.0.2.1"])).is_err());
        assert!(validate_resolvers(&json!(["192.0.2.1", "192.0.2.1"])).is_err());
        assert!(validate_resolvers(&json!(["192.0.2.1", "x"])).is_err());
    }
}
