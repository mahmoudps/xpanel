//! SSL storage and certificate material.
//!
//! Each account has a store of private keys, signing requests and certificates, and root has
//! one for the server (the cPanel and WHM SSL Storage Managers). A store is one root-only JSON
//! file (`store.json`, mode 0600, in a 0700 folder under `/etc/xpanel/ssl`). The same module
//! checks certificate material before it is installed on a domain or the mail services, and
//! writes the installed pair to `/etc/xpanel/ssl/<certificate id>/`, the paths the web and mail
//! configuration read.
//!
//! All cryptography runs in `/usr/bin/openssl`. Key material reaches it on stdin only, never in
//! argv, and no error message carries key text.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

use serde_json::{Map, Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_state::autossl::parse_iso_ms;
use xpanel_state::validate::validate_domain_name;
use xpanel_state::{Domain, StateStore, atomic_write_json, now_iso_utc, read_json_if_exists};

use crate::crypto_util::{base64_decode, sha256_hex};
use crate::ports::now_iso_millis_utc;

pub const OPENSSL: &str = "/usr/bin/openssl";
pub const SSL_KEY_TYPES: [&str; 4] = [
    "rsa-2048",
    "rsa-4096",
    "ecdsa-prime256v1",
    "ecdsa-secp384r1",
];
pub const DEFAULT_KEY_TYPE: &str = "rsa-2048";
const KINDS: [&str; 3] = ["keys", "csrs", "certificates"];
const MAX_ITEMS: usize = 50;
const MAX_PEM_BYTES: usize = 16 * 1024;
const MAX_NAMES: usize = 100;
const MAX_DAYS: u64 = 3650;
const DEFAULT_DAYS: u64 = 365;
const MAX_CHAIN: usize = 10;
const MAX_MATERIAL_BYTES: usize = 64 * 1024;
const MAX_REQUIRED_NAMES: usize = 20;
const KEY_LABELS: [&str; 3] = ["PRIVATE KEY", "RSA PRIVATE KEY", "EC PRIVATE KEY"];
const EC_CURVES: [&str; 2] = ["prime256v1", "secp384r1"];

/// One store change at a time in this agent: every change rewrites the whole file.
static STORE_LOCK: Mutex<()> = Mutex::new(());

/// A refusal the clients localize by `reason`; nothing was changed.
fn refuse(code: ErrorCode, reason: &str, message: impl Into<String>) -> XpanelError {
    let mut detail = BTreeMap::new();
    detail.insert("stateChanged".to_owned(), Value::Bool(false));
    detail.insert("reason".to_owned(), Value::String(reason.to_owned()));
    XpanelError::with_detail(code, message, detail)
}

fn invalid(reason: &str, message: impl Into<String>) -> XpanelError {
    refuse(ErrorCode::Validation, reason, message)
}

fn io_err(e: std::io::Error) -> XpanelError {
    XpanelError::new(
        ErrorCode::ServiceUnavailable,
        format!("SSL storage I/O failed: {}", e.kind()),
    )
}

/// Runs openssl with `input` on stdin and returns stdout; the caller maps a failure to its
/// refusal, so openssl's own messages never reach a client.
fn openssl(args: &[&str], input: &str) -> std::result::Result<String, ()> {
    let mut child = Command::new(OPENSSL)
        .env_clear()
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| ())?;
    let mut stdin = child.stdin.take().ok_or(())?;
    let data = input.as_bytes().to_vec();
    // A separate writer keeps a large input from blocking against unread output.
    let writer = std::thread::spawn(move || stdin.write_all(&data));
    let out = child.wait_with_output().map_err(|_| ())?;
    let written = writer.join().map_err(|_| ())?;
    if !out.status.success() || written.is_err() {
        return Err(());
    }
    String::from_utf8(out.stdout).map_err(|_| ())
}

/// Whether the certificate chain in `file` ends at an authority this server trusts, or at one of
/// the file `roots`.
pub(crate) fn trusted(file: &str, roots: Option<&str>) -> bool {
    let mut args = vec!["verify", "-purpose", "sslserver", "-untrusted", file];
    args.extend(roots.map(|r| ["-CAfile", r]).into_iter().flatten());
    args.push(file);
    openssl(&args, "").is_ok()
}

// ---- PEM -----------------------------------------------------------------------------------

/// RFC 7468 strict text: only BEGIN/END lines and canonical base64, rewrapped at 64 columns.
fn pem_blocks(text: &str, reason: &str) -> Result<Vec<(String, String)>> {
    let mut blocks = Vec::new();
    let mut current: Option<(String, String)> = None;
    for raw in text.split('\n') {
        let line = raw.trim_end_matches([' ', '\t', '\r']);
        match current.as_mut() {
            None => {
                if line.is_empty() {
                    continue;
                }
                let label = line
                    .strip_prefix("-----BEGIN ")
                    .and_then(|l| l.strip_suffix("-----"))
                    .filter(|l| {
                        !l.is_empty()
                            && l.split(' ').all(|w| {
                                !w.is_empty()
                                    && w.bytes()
                                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
                            })
                    })
                    .ok_or_else(|| invalid(reason, "the text must contain only PEM blocks"))?;
                current = Some((label.to_owned(), String::new()));
            }
            Some((label, body)) => {
                if line == format!("-----END {label}-----") {
                    let bytes = base64_decode(body)
                        .filter(|b| !b.is_empty())
                        .ok_or_else(|| invalid(reason, "a PEM block contains invalid base64"))?;
                    let canonical = crate::crypto_util::base64_encode(&bytes);
                    if &canonical != body {
                        return Err(invalid(reason, "a PEM block contains invalid base64"));
                    }
                    let wrapped: Vec<&str> = canonical
                        .as_bytes()
                        .chunks(64)
                        .map(|c| std::str::from_utf8(c).unwrap_or_default())
                        .collect();
                    blocks.push((
                        label.clone(),
                        format!(
                            "-----BEGIN {label}-----\n{}\n-----END {label}-----\n",
                            wrapped.join("\n")
                        ),
                    ));
                    current = None;
                    continue;
                }
                let lower = line.to_ascii_lowercase();
                if lower.starts_with("proc-type:") || lower.starts_with("dek-info:") {
                    return Err(invalid(
                        "key_encrypted",
                        "the private key is passphrase-protected; remove the passphrase first",
                    ));
                }
                if line.is_empty()
                    || line.len() > 76
                    || !line
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
                {
                    return Err(invalid(reason, "a PEM block contains invalid base64"));
                }
                body.push_str(line);
            }
        }
    }
    if current.is_some() {
        return Err(invalid(reason, "a PEM block is not terminated"));
    }
    Ok(blocks)
}

fn single_block(text: &str, labels: &[&str], reason: &str) -> Result<String> {
    if text.len() > MAX_PEM_BYTES {
        return Err(invalid("too_large", "the PEM text exceeds 16 KiB"));
    }
    let blocks = pem_blocks(text, reason)?;
    if blocks.iter().any(|(l, _)| l == "ENCRYPTED PRIVATE KEY") {
        return Err(invalid(
            "key_encrypted",
            "the private key is passphrase-protected; remove the passphrase first",
        ));
    }
    match blocks.as_slice() {
        [(label, pem)] if labels.contains(&label.as_str()) => Ok(pem.clone()),
        _ => Err(invalid(
            reason,
            format!("the text must be exactly one {} PEM block", labels[0]),
        )),
    }
}

/// SHA-256 of the DER SubjectPublicKeyInfo inside a `PUBLIC KEY` PEM block of openssl output. The
/// block's marks are whole lines: a name in the certificate may hold the same words.
fn spki_sha256(output: &str) -> Option<String> {
    let body: String = output
        .lines()
        .skip_while(|l| *l != "-----BEGIN PUBLIC KEY-----")
        .skip(1)
        .take_while(|l| *l != "-----END PUBLIC KEY-----")
        .collect();
    base64_decode(&body)
        .filter(|der| !der.is_empty())
        .map(|der| sha256_hex(&der))
}

// ---- Parsing -------------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ParsedKey {
    pub pem: String,
    pub public_key_sha256: String,
    pub rsa: bool,
    pub bits: u32,
    pub curve: Option<String>,
}

/// The key's size in `openssl pkey -text_pub` output: `Public-Key: (2048 bit)`, which openssl
/// 1.1.1 writes as `RSA Public-Key: (2048 bit)`.
pub(crate) fn key_bits(info: &str) -> Option<u32> {
    info.lines()
        .find_map(|l| {
            let l = l.trim();
            l.strip_prefix("RSA ")
                .unwrap_or(l)
                .strip_prefix("Public-Key: (")
        })?
        .split(' ')
        .next()?
        .parse()
        .ok()
}

/// An unencrypted RSA or EC private key, normalized to PKCS #8.
pub fn parse_key(text: &str) -> Result<ParsedKey> {
    let block = single_block(text, &KEY_LABELS, "key_format")?;
    let unreadable = || invalid("key_format", "the private key could not be read");
    let pem = openssl(&["pkey", "-passin", "pass:"], &block).map_err(|_| unreadable())?;
    let info = openssl(&["pkey", "-pubout", "-text_pub"], &pem).map_err(|_| unreadable())?;
    let public_key_sha256 = spki_sha256(&info).ok_or_else(unreadable)?;
    let bits = key_bits(&info).ok_or_else(unreadable)?;
    let rsa = info.lines().any(|l| l.trim_start().starts_with("Modulus:"));
    let curve = info
        .lines()
        .find_map(|l| l.trim().strip_prefix("ASN1 OID: "))
        .map(str::to_owned);
    if !rsa && curve.is_none() {
        return Err(invalid(
            "key_strength",
            "only RSA and EC P-256 or P-384 keys are supported",
        ));
    }
    Ok(ParsedKey {
        pem,
        public_key_sha256,
        rsa,
        bits,
        curve,
    })
}

fn key_is_strong(key: &ParsedKey, max_rsa_bits: u32) -> bool {
    if key.rsa {
        (2048..=max_rsa_bits).contains(&key.bits)
    } else {
        key.curve.as_deref().is_some_and(|c| EC_CURVES.contains(&c))
    }
}

#[derive(Debug, Clone)]
pub struct ParsedCertificate {
    pub pem: String,
    pub subject: String,
    pub issuer: String,
    pub common_name: Option<String>,
    pub issuer_name: Option<String>,
    pub names: Vec<String>,
    pub addresses: Vec<String>,
    /// A subjectAltName entry other than a DNS name (IP, email, URI).
    pub other_names: bool,
    pub ca: bool,
    pub not_before: String,
    pub not_after: String,
    pub fingerprint_sha256: String,
    pub public_key_sha256: String,
}

impl ParsedCertificate {
    pub fn self_signed(&self) -> bool {
        self.subject == self.issuer
    }

    /// Marked as an authority and not a site certificate. A certificate that signed itself and
    /// names a host is a site certificate even with the mark: `openssl req -x509` sets it by default.
    pub fn authority_only(&self) -> bool {
        self.ca && !(self.self_signed() && !self.names.is_empty())
    }
}

/// The value of one attribute of an RFC 2253 name (`CN=a,O=b`), unescaped.
fn rdn_value(name: &str, attr: &str) -> Option<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut escaped = false;
    for c in name.chars() {
        if escaped {
            cur.push(c);
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == ',' {
            parts.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    parts.push(cur);
    parts
        .into_iter()
        .find_map(|p| p.strip_prefix(&format!("{attr}=")).map(str::to_owned))
}

/// Lowercase DNS names, first occurrence kept.
fn dns_names<'a>(values: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for v in values {
        let n = v.trim().to_ascii_lowercase();
        if !n.is_empty() && !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

/// The lines under one `X509v3 ...:` extension heading of openssl's text output.
fn extension_value(text: &str, heading: &str) -> Option<String> {
    let mut lines = text.lines();
    lines.find(|l| l.trim_start().starts_with(heading))?;
    let mut value = Vec::new();
    for l in lines {
        if !l.starts_with(' ') {
            break;
        }
        let t = l.trim();
        if t.starts_with("X509v3 ") || t.is_empty() {
            break;
        }
        value.push(t.to_owned());
    }
    Some(value.join(", "))
}

/// One X.509 certificate.
pub fn parse_certificate(block: &str) -> Result<ParsedCertificate> {
    let unreadable = || invalid("certificate_format", "the certificate could not be read");
    let out = openssl(
        &[
            "x509",
            "-noout",
            "-subject",
            "-issuer",
            "-startdate",
            "-enddate",
            "-fingerprint",
            "-sha256",
            "-ext",
            "subjectAltName,basicConstraints",
            "-nameopt",
            "RFC2253,-esc_msb",
            "-pubkey",
        ],
        block,
    )
    .map_err(|_| unreadable())?;
    let field = |prefix: &str| {
        out.lines()
            .find_map(|l| l.strip_prefix(prefix))
            .map(str::to_owned)
    };
    let subject = field("subject=").ok_or_else(unreadable)?;
    let issuer = field("issuer=").ok_or_else(unreadable)?;
    let not_before = field("notBefore=")
        .and_then(|v| crate::autossl::openssl_date_to_iso(&v))
        .ok_or_else(unreadable)?;
    let not_after = field("notAfter=")
        .and_then(|v| crate::autossl::openssl_date_to_iso(&v))
        .ok_or_else(unreadable)?;
    let fingerprint_sha256 = out
        .lines()
        .find_map(|l| l.split_once("Fingerprint=").map(|(_, f)| f))
        .map(|f| f.replace(':', "").to_ascii_lowercase())
        .filter(|f| f.len() == 64)
        .ok_or_else(unreadable)?;
    let public_key_sha256 = spki_sha256(&out).ok_or_else(unreadable)?;
    let san = extension_value(&out, "X509v3 Subject Alternative Name").unwrap_or_default();
    let entries: Vec<&str> = san
        .split(',')
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .collect();
    let other_names = entries.iter().any(|e| !e.starts_with("DNS:"));
    let names = dns_names(entries.iter().filter_map(|e| e.strip_prefix("DNS:")));
    let addresses = entries.iter().filter_map(|e| e.strip_prefix("IP Address:"));
    let addresses = addresses.map(str::to_owned).collect();
    let ca = extension_value(&out, "X509v3 Basic Constraints")
        .is_some_and(|v| v.split(',').any(|p| p.trim() == "CA:TRUE"));
    Ok(ParsedCertificate {
        pem: block.to_owned(),
        common_name: rdn_value(&subject, "CN"),
        issuer_name: rdn_value(&issuer, "CN").or_else(|| rdn_value(&issuer, "O")),
        subject,
        issuer,
        names,
        addresses,
        other_names,
        ca,
        not_before,
        not_after,
        fingerprint_sha256,
        public_key_sha256,
    })
}

#[derive(Debug, Clone)]
pub struct ParsedRequest {
    pub pem: String,
    pub common_name: Option<String>,
    pub names: Vec<String>,
    pub public_key_sha256: String,
}

/// A PKCS #10 request whose SHA-256 self-signature verifies.
pub fn parse_request(text: &str) -> Result<ParsedRequest> {
    let block = single_block(text, &["CERTIFICATE REQUEST"], "certificate_format")?;
    let unreadable = || {
        invalid(
            "certificate_format",
            "the certificate signing request could not be read",
        )
    };
    let out = openssl(
        &[
            "req",
            "-noout",
            "-verify",
            "-subject",
            "-nameopt",
            "RFC2253,-esc_msb",
            "-pubkey",
            "-text",
        ],
        &block,
    )
    .map_err(|_| unreadable())?;
    let sha256 = out
        .lines()
        .filter_map(|l| l.trim().strip_prefix("Signature Algorithm: "))
        .all(|a| a == "sha256WithRSAEncryption" || a == "ecdsa-with-SHA256");
    if !sha256 {
        return Err(unreadable());
    }
    let subject = out
        .lines()
        .find_map(|l| l.strip_prefix("subject="))
        .ok_or_else(unreadable)?;
    let san = extension_value(&out, "X509v3 Subject Alternative Name").unwrap_or_default();
    Ok(ParsedRequest {
        public_key_sha256: spki_sha256(&out).ok_or_else(unreadable)?,
        common_name: rdn_value(subject, "CN"),
        names: dns_names(san.split(',').filter_map(|e| e.trim().strip_prefix("DNS:"))),
        pem: block,
    })
}

// ---- Requests ------------------------------------------------------------------------------

fn host_name(value: &Value) -> Result<String> {
    let raw = value
        .as_str()
        .ok_or_else(|| invalid("names", "every name must be a host name"))?
        .trim()
        .to_ascii_lowercase();
    let bad = |_| invalid("names", "every name must be a valid host name");
    match raw.strip_prefix("*.") {
        Some(rest) => validate_domain_name(rest)
            .map(|n| format!("*.{n}"))
            .map_err(bad),
        None => validate_domain_name(&raw).map_err(bad),
    }
}

/// 1 to 100 host names; the first is the common name.
fn parse_names(value: Option<&Value>) -> Result<Vec<String>> {
    let list = value
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty() && a.len() <= MAX_NAMES)
        .ok_or_else(|| invalid("names", "list 1 to 100 host names"))?;
    let mut names: Vec<String> = Vec::new();
    for v in list {
        let n = host_name(v)?;
        if !names.contains(&n) {
            names.push(n);
        }
    }
    if names[0].len() > 64 {
        return Err(invalid(
            "names",
            "the first name is the common name and must be at most 64 characters",
        ));
    }
    Ok(names)
}

fn subject_text(s: &str) -> bool {
    (1..=64).contains(&s.chars().count())
        && s.trim() == s
        && s.chars()
            .all(|c| c.is_alphanumeric() || " .,'&()_@-".contains(c))
}

/// The `-subj` value: optional distinguished-name fields, then the common name.
fn parse_subject(value: Option<&Value>, common_name: &str) -> Result<String> {
    let bad = |m: &str| invalid("subject", m.to_owned());
    let empty = Map::new();
    let fields = match value {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(m)) => m,
        Some(_) => return Err(bad("subject must be an object")),
    };
    const FIELDS: [(&str, &str); 5] = [
        ("country", "C"),
        ("state", "ST"),
        ("locality", "L"),
        ("organization", "O"),
        ("organizationalUnit", "OU"),
    ];
    if fields
        .keys()
        .any(|k| k != "email" && !FIELDS.iter().any(|(n, _)| n == k))
    {
        return Err(bad("unsupported subject field"));
    }
    let mut subj = String::new();
    for (name, short) in FIELDS {
        let Some(v) = fields.get(name).filter(|v| v.as_str() != Some("")) else {
            continue;
        };
        let text = v.as_str().unwrap_or_default();
        let ok = if name == "country" {
            text.len() == 2 && text.bytes().all(|b| b.is_ascii_uppercase())
        } else {
            subject_text(text)
        };
        if !ok {
            return Err(bad(if name == "country" {
                "the country is a two-letter ISO 3166 code"
            } else {
                "subject fields use letters, digits, spaces and . , ' & ( ) _ @ - only, up to 64 characters"
            }));
        }
        subj.push_str(&format!("/{short}={text}"));
    }
    subj.push_str(&format!("/CN={common_name}"));
    if let Some(v) = fields.get("email").filter(|v| v.as_str() != Some("")) {
        let email = v.as_str().unwrap_or_default();
        let valid = email.split_once('@').is_some_and(|(l, d)| {
            (1..=64).contains(&l.len())
                && (1..=190).contains(&d.len())
                && l.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._%-".contains(&b))
                && d.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
        });
        if !valid {
            return Err(bad("the contact email is not a valid address"));
        }
        subj.push_str(&format!("/emailAddress={email}"));
    }
    Ok(subj)
}

/// A friendly name; the item id stays the file identity.
fn parse_label(value: Option<&Value>) -> Result<Option<String>> {
    let text = match value {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(s)) if s.is_empty() => return Ok(None),
        Some(Value::String(s)) => s.as_str(),
        Some(_) => "\u{0}",
    };
    let mut chars = text.chars();
    let ok = text.chars().count() <= 64
        && text.trim() == text
        && chars.next().is_some_and(char::is_alphanumeric)
        && chars.all(|c| c.is_alphanumeric() || " .,'&()_-".contains(c));
    if ok {
        Ok(Some(text.to_owned()))
    } else {
        Err(invalid(
            "label",
            "the name uses letters, digits, spaces and . , ' & ( ) _ - only, up to 64 characters",
        ))
    }
}

fn only(body: &Map<String, Value>, keys: &[&str]) -> Result<()> {
    if body.keys().any(|k| !keys.contains(&k.as_str())) {
        return Err(invalid("field", "unsupported SSL storage field"));
    }
    Ok(())
}

fn valid_item_id(id: &str) -> bool {
    let b = id.as_bytes();
    !b.is_empty()
        && b.len() <= 64
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_' || *c == b'-')
}

/// `example_com_1a2b3c4d`: a readable slug of the first name or label and a random suffix.
fn new_item_id(base: &str) -> String {
    let lowered = base.to_ascii_lowercase();
    let base = lowered
        .strip_prefix("*.")
        .map(|r| format!("wildcard.{r}"))
        .unwrap_or(lowered);
    let mut slug = String::new();
    for c in base.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.ends_with('_') {
            slug.push('_');
        }
    }
    let slug: String = slug.trim_matches('_').chars().take(40).collect();
    let slug = if slug.is_empty() { "item".into() } else { slug };
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    format!("{slug}_{}", &suffix[..8])
}

fn generate_key(key_type: &str) -> Result<String> {
    let args: [&str; 5] = match key_type {
        "rsa-2048" => [
            "genpkey",
            "-algorithm",
            "RSA",
            "-pkeyopt",
            "rsa_keygen_bits:2048",
        ],
        "rsa-4096" => [
            "genpkey",
            "-algorithm",
            "RSA",
            "-pkeyopt",
            "rsa_keygen_bits:4096",
        ],
        "ecdsa-prime256v1" => [
            "genpkey",
            "-algorithm",
            "EC",
            "-pkeyopt",
            "ec_paramgen_curve:P-256",
        ],
        "ecdsa-secp384r1" => [
            "genpkey",
            "-algorithm",
            "EC",
            "-pkeyopt",
            "ec_paramgen_curve:P-384",
        ],
        _ => return Err(invalid("key_strength", "unsupported key type")),
    };
    openssl(&args, "").map_err(|_| {
        refuse(
            ErrorCode::PreconditionFailed,
            "openssl_unavailable",
            "openssl did not produce a private key",
        )
    })
}

/// A fresh key and its self-signed certificate for `names`, valid for 30 days.
#[cfg(test)]
pub(crate) fn test_pair(names: &[&str]) -> (String, String) {
    test_pair_for(names, 30)
}

#[cfg(test)]
pub(crate) fn test_pair_for(names: &[&str], days: u64) -> (String, String) {
    let key = generate_key("ecdsa-prime256v1").unwrap();
    let names: Vec<String> = names.iter().map(|n| (*n).to_owned()).collect();
    let cert = sign_request(&key, &format!("/CN={}", names[0]), &names, Some(days)).unwrap();
    (key, cert)
}

/// A signing request, or with `days` a self-signed certificate, for the stored key.
fn sign_request(
    key_pem: &str,
    subject: &str,
    names: &[String],
    days: Option<u64>,
) -> Result<String> {
    let san = format!(
        "subjectAltName={}",
        names
            .iter()
            .map(|n| format!("DNS:{n}"))
            .collect::<Vec<_>>()
            .join(",")
    );
    let days_text = days.map(|d| d.to_string()).unwrap_or_default();
    let mut args = vec![
        "req",
        "-new",
        "-key",
        "/dev/stdin",
        "-subj",
        subject,
        "-utf8",
        "-sha256",
        "-batch",
        "-addext",
        &san,
    ];
    if days.is_some() {
        args.extend([
            "-x509",
            "-days",
            &days_text,
            // openssl's own section for a site (CA:FALSE). Added on the command line it would
            // stand beside the CA:TRUE of the default section in openssl 1.1.1.
            "-extensions",
            "v3_req",
        ]);
    }
    openssl(&args, key_pem).map_err(|_| {
        refuse(
            ErrorCode::PreconditionFailed,
            "openssl_unavailable",
            "openssl did not produce the requested PEM",
        )
    })
}

// ---- Store ---------------------------------------------------------------------------------

/// The store folder of one account, or of the server when `account_id` is `None`.
pub fn store_dir(ssl_dir: &Path, account_id: Option<&str>) -> PathBuf {
    match account_id {
        Some(id) => ssl_dir.join("accounts").join(id),
        None => ssl_dir.join("host"),
    }
}

fn read_store(base: &Path) -> Result<Map<String, Value>> {
    let mut doc: Map<String, Value> =
        read_json_if_exists(&base.join("store.json"))?.unwrap_or_default();
    for kind in KINDS {
        if !doc.get(kind).is_some_and(Value::is_array) {
            doc.insert(kind.to_owned(), json!([]));
        }
    }
    Ok(doc)
}

fn write_store(base: &Path, doc: &Map<String, Value>) -> Result<()> {
    fs::create_dir_all(base).map_err(io_err)?;
    fs::set_permissions(base, fs::Permissions::from_mode(0o700)).map_err(io_err)?;
    atomic_write_json(&base.join("store.json"), doc, 0o600, None)
}

fn items<'a>(doc: &'a Map<String, Value>, kind: &str) -> &'a Vec<Value> {
    static EMPTY: Vec<Value> = Vec::new();
    doc.get(kind).and_then(Value::as_array).unwrap_or(&EMPTY)
}

fn items_mut<'a>(doc: &'a mut Map<String, Value>, kind: &str) -> &'a mut Vec<Value> {
    if !doc.get(kind).is_some_and(Value::is_array) {
        doc.insert(kind.to_owned(), json!([]));
    }
    match doc.get_mut(kind) {
        Some(Value::Array(a)) => a,
        _ => unreachable!("the collection was just set to an array"),
    }
}

fn item_id(item: &Value) -> &str {
    item.get("id").and_then(Value::as_str).unwrap_or_default()
}

/// The metadata the pages list; the PEM text stays out of every list.
fn listed(item: &Value) -> Value {
    let mut out = item.clone();
    if let Some(o) = out.as_object_mut() {
        o.remove("pem");
    }
    out
}

fn view(base: &Path, doc: &Map<String, Value>) -> Value {
    let list = |kind: &str| Value::Array(items(doc, kind).iter().map(listed).collect());
    json!({
        "directory": if base.join("store.json").is_file() { "ready" } else { "absent" },
        "keyTypes": SSL_KEY_TYPES,
        "defaultKeyType": DEFAULT_KEY_TYPE,
        "keys": list("keys"),
        "csrs": list("csrs"),
        "certificates": list("certificates"),
        "limits": { "maxItems": MAX_ITEMS, "truncated": false },
    })
}

fn key_item(id: &str, label: Option<&str>, modified_at: &str, key: &ParsedKey) -> Value {
    json!({
        "id": id,
        "label": label,
        "modifiedAt": modified_at,
        "valid": true,
        "publicKeySha256": key.public_key_sha256,
        "keyType": if key.rsa { "rsa" } else { "ec" },
        "bits": key.bits,
        "curve": key.curve,
        "pem": key.pem,
    })
}

fn csr_item(id: &str, label: Option<&str>, modified_at: &str, csr: &ParsedRequest) -> Value {
    json!({
        "id": id,
        "label": label,
        "modifiedAt": modified_at,
        "valid": true,
        "publicKeySha256": csr.public_key_sha256,
        "commonName": csr.common_name,
        "names": csr.names,
        "pem": csr.pem,
    })
}

fn certificate_item(
    id: &str,
    label: Option<&str>,
    modified_at: &str,
    cert: &ParsedCertificate,
) -> Value {
    json!({
        "id": id,
        "label": label,
        "modifiedAt": modified_at,
        "valid": true,
        "publicKeySha256": cert.public_key_sha256,
        "commonName": cert.common_name,
        "names": cert.names,
        "issuer": cert.issuer_name,
        "selfSigned": cert.self_signed(),
        "notBefore": cert.not_before,
        "notAfter": cert.not_after,
        "fingerprintSha256": cert.fingerprint_sha256,
        "pem": cert.pem,
    })
}

fn kind_of(segment: &str) -> Result<&'static str> {
    KINDS
        .into_iter()
        .find(|k| *k == segment)
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "SSL collection not found"))
}

fn body_object(body: &Value) -> Result<&Map<String, Value>> {
    body.as_object()
        .ok_or_else(|| invalid("field", "SSL storage request must be an object"))
}

/// The store routes: list, view one item with its PEM, create or import, rename, delete.
pub fn store_route(
    base: &Path,
    method: &str,
    kind: Option<&str>,
    id: Option<&str>,
    body: &Value,
) -> Result<Value> {
    let _guard = STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(i) = id
        && !valid_item_id(i)
    {
        return Err(XpanelError::new(ErrorCode::NotFound, "SSL item not found"));
    }
    let kind = kind.map(kind_of).transpose()?;
    let mut doc = read_store(base)?;
    match (method, kind, id) {
        ("GET", None, None) => Ok(view(base, &doc)),
        ("GET", Some(k), None) => Ok(json!({ k: view(base, &doc)[k] })),
        ("GET", Some(k), Some(i)) => {
            let item = items(&doc, k)
                .iter()
                .find(|x| item_id(x) == i)
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "SSL item not found"))?;
            Ok(json!({ "kind": k, "item": listed(item), "pem": item["pem"] }))
        }
        ("POST", Some(k), None) => {
            let changed = create(&mut doc, k, body_object(body)?)?;
            write_store(base, &doc)?;
            let mut out = view(base, &doc);
            out["application"] = json!({ "status": "created", "changed": changed });
            Ok(out)
        }
        ("PATCH", Some(k), Some(i)) => {
            let fields = body_object(body)?;
            only(fields, &["label"])?;
            if !fields.contains_key("label") {
                return Err(invalid("label", "a name, or null to clear it, is required"));
            }
            let label = parse_label(fields.get("label"))?;
            let item = items_mut(&mut doc, k)
                .iter_mut()
                .find(|x| item_id(x) == i)
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "SSL item not found"))?;
            item["label"] = json!(label);
            write_store(base, &doc)?;
            let mut out = view(base, &doc);
            out["application"] =
                json!({ "status": "labelled", "changed": [{ "kind": k, "id": i }] });
            Ok(out)
        }
        ("DELETE", Some(k), Some(i)) => {
            let fields = body_object(body)?;
            only(fields, &["modifiedAt"])?;
            let seen = fields
                .get("modifiedAt")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("field", "modifiedAt must be the time the item was read"))?;
            let list = items_mut(&mut doc, k);
            let pos = list
                .iter()
                .position(|x| item_id(x) == i)
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "SSL item not found"))?;
            if list[pos].get("modifiedAt").and_then(Value::as_str) != Some(seen) {
                return Err(refuse(
                    ErrorCode::Conflict,
                    "changed",
                    "the stored item changed; read it before deleting",
                ));
            }
            list.remove(pos);
            write_store(base, &doc)?;
            let mut out = view(base, &doc);
            out["application"] =
                json!({ "status": "removed", "changed": [{ "kind": k, "id": i }] });
            Ok(out)
        }
        _ => Err(XpanelError::new(
            ErrorCode::NotFound,
            "SSL operation not found",
        )),
    }
}

fn ensure_capacity(doc: &Map<String, Value>, kind: &str) -> Result<()> {
    if items(doc, kind).len() >= MAX_ITEMS {
        return Err(refuse(
            ErrorCode::PreconditionFailed,
            "capacity",
            "the store holds at most 50 items of each kind",
        ));
    }
    Ok(())
}

fn ensure_free_id(doc: &Map<String, Value>, kind: &str, id: &str) -> Result<()> {
    if items(doc, kind).iter().any(|x| item_id(x) == id) {
        return Err(refuse(
            ErrorCode::Conflict,
            "exists",
            format!("a stored item {id} already exists in {kind}"),
        ));
    }
    Ok(())
}

/// Creates or imports items; returns what was added as `{ kind, id }` rows.
fn create(
    doc: &mut Map<String, Value>,
    kind: &str,
    body: &Map<String, Value>,
) -> Result<Vec<Value>> {
    let now = now_iso_millis_utc();
    let label = parse_label(body.get("label"))?;
    if body.contains_key("pem") && kind != "csrs" {
        only(body, &["pem", "label"])?;
        let pem = body.get("pem").and_then(Value::as_str).unwrap_or_default();
        ensure_capacity(doc, kind)?;
        let (id, item) = if kind == "keys" {
            let key = parse_key(pem)?;
            if !key_is_strong(&key, 8192) {
                return Err(invalid(
                    "key_strength",
                    "only RSA keys of 2048 to 8192 bits and EC P-256 or P-384 keys are supported",
                ));
            }
            let base = label
                .clone()
                .unwrap_or_else(|| format!("{}{}", if key.rsa { "rsa" } else { "ec" }, key.bits));
            let id = new_item_id(&base);
            let item = key_item(&id, label.as_deref(), &now, &key);
            (id, item)
        } else {
            let block = single_block(pem, &["CERTIFICATE"], "certificate_format")?;
            let cert = parse_certificate(&block)?;
            if cert.authority_only() {
                return Err(invalid(
                    "leaf_ca",
                    "store the site certificate, not a certificate authority",
                ));
            }
            let base = label
                .clone()
                .or_else(|| cert.names.first().cloned())
                .or_else(|| cert.common_name.clone())
                .unwrap_or_else(|| "certificate".into());
            let id = new_item_id(&base);
            let item = certificate_item(&id, label.as_deref(), &now, &cert);
            (id, item)
        };
        items_mut(doc, kind).push(item);
        return Ok(vec![json!({ "kind": kind, "id": id })]);
    }

    let allowed: &[&str] = match kind {
        "keys" => &["keyType", "label"],
        "csrs" => &["keyId", "keyType", "names", "subject", "label"],
        _ => &["keyId", "keyType", "names", "subject", "days", "label"],
    };
    only(body, allowed)?;
    if body.contains_key("keyId") && body.contains_key("keyType") {
        return Err(invalid("key", "choose a stored key or a new key type"));
    }
    let request = if kind == "keys" {
        None
    } else {
        let names = parse_names(body.get("names"))?;
        let subject = parse_subject(body.get("subject"), &names[0])?;
        let days = if kind == "certificates" {
            let d = match body.get("days") {
                None | Some(Value::Null) => DEFAULT_DAYS,
                Some(v) => v
                    .as_u64()
                    .filter(|d| (1..=MAX_DAYS).contains(d))
                    .ok_or_else(|| {
                        invalid(
                            "days",
                            "a self-signed certificate is valid for 1 to 3650 days",
                        )
                    })?,
            };
            Some(d)
        } else {
            None
        };
        Some((names, subject, days))
    };

    let mut changed = Vec::new();
    let (key_id, key) = match body.get("keyId") {
        Some(v) => {
            let id = v
                .as_str()
                .filter(|i| valid_item_id(i))
                .ok_or_else(|| invalid("key", "a stored key id is required"))?;
            let pem = items(doc, "keys")
                .iter()
                .find(|x| item_id(x) == id)
                .and_then(|x| x.get("pem").and_then(Value::as_str))
                .ok_or_else(|| {
                    refuse(
                        ErrorCode::NotFound,
                        "key_missing",
                        "the stored key was not found",
                    )
                })?;
            (id.to_owned(), parse_key(pem)?)
        }
        None => {
            let key_type = match body.get("keyType") {
                None | Some(Value::Null) => DEFAULT_KEY_TYPE,
                Some(v) => v
                    .as_str()
                    .filter(|t| SSL_KEY_TYPES.contains(t))
                    .ok_or_else(|| invalid("key_strength", "unsupported key type"))?,
            };
            ensure_capacity(doc, "keys")?;
            let base = label
                .clone()
                .or_else(|| request.as_ref().map(|(n, _, _)| n[0].clone()))
                .unwrap_or_else(|| key_type.to_owned());
            let id = new_item_id(&base);
            let key = parse_key(&generate_key(key_type)?)?;
            changed.push((
                "keys",
                id.clone(),
                key_item(&id, label.as_deref(), &now, &key),
            ));
            (id, key)
        }
    };

    if let Some((names, subject, days)) = request {
        ensure_capacity(doc, kind)?;
        ensure_free_id(doc, kind, &key_id)?;
        let pem = sign_request(&key.pem, &subject, &names, days)?;
        let mut sorted = names.clone();
        sorted.sort();
        let (item, mut produced, public_key) = if kind == "csrs" {
            let csr = parse_request(&pem)?;
            let item = csr_item(&key_id, label.as_deref(), &now, &csr);
            (item, csr.names, csr.public_key_sha256)
        } else {
            let cert = parse_certificate(&pem)?;
            let item = certificate_item(&key_id, label.as_deref(), &now, &cert);
            (item, cert.names, cert.public_key_sha256)
        };
        produced.sort();
        // The output must be signed by the stored key and carry the requested names.
        if public_key != key.public_key_sha256 || produced != sorted {
            return Err(XpanelError::new(
                ErrorCode::ServiceUnavailable,
                "openssl produced a request that does not match the key and names",
            ));
        }
        changed.push((kind, key_id.clone(), item));
    }

    let mut rows = Vec::new();
    for (k, id, item) in changed {
        items_mut(doc, k).push(item);
        rows.push(json!({ "kind": k, "id": id }));
    }
    Ok(rows)
}

/// A stored certificate and the stored private key whose public key it carries.
pub fn store_material(base: &Path, certificate_id: &str) -> Result<(String, String)> {
    let _guard = STORE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !valid_item_id(certificate_id) {
        return Err(refuse(
            ErrorCode::NotFound,
            "certificate_missing",
            "stored certificate not found",
        ));
    }
    let doc = read_store(base)?;
    let cert = items(&doc, "certificates")
        .iter()
        .find(|x| item_id(x) == certificate_id)
        .ok_or_else(|| {
            refuse(
                ErrorCode::NotFound,
                "certificate_missing",
                "stored certificate not found",
            )
        })?;
    let spki = cert.get("publicKeySha256").and_then(Value::as_str);
    let key = items(&doc, "keys")
        .iter()
        .find(|k| spki.is_some() && k.get("publicKeySha256").and_then(Value::as_str) == spki)
        .ok_or_else(|| {
            refuse(
                ErrorCode::NotFound,
                "key_missing",
                "no stored private key matches this certificate",
            )
        })?;
    let pem = |v: &Value| {
        v.get("pem")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    Ok((pem(cert), pem(key)))
}

// ---- Installed material --------------------------------------------------------------------

/// Validated material: the leaf first, then its issuers in order.
#[derive(Debug, Clone)]
pub struct CheckedMaterial {
    pub fullchain_pem: String,
    pub private_key_pem: String,
    pub leaf: ParsedCertificate,
    /// Sorted DNS names of the leaf.
    pub names: Vec<String>,
    /// The end date of each certificate, the leaf first.
    ends: Vec<String>,
}

/// Whether `parent` signed `child`, with openssl's issuer and CA checks. Their dates are the
/// caller's to judge: a site may bring an expired certificate with its chain.
fn issued_by(child: &ParsedCertificate, parent: &ParsedCertificate) -> bool {
    if child.issuer != parent.subject || !parent.ca {
        return false;
    }
    let dir = std::env::temp_dir().join(format!("xpanel-ssl-{}", uuid::Uuid::new_v4().simple()));
    let checked = (|| {
        fs::create_dir(&dir).ok()?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).ok()?;
        // Only the public issuer certificate is written; openssl wants its trust anchor in a file.
        let ca = dir.join("issuer.pem");
        fs::write(&ca, &parent.pem).ok()?;
        let ca_arg = ca.to_string_lossy().into_owned();
        openssl(
            &[
                "verify",
                "-partial_chain",
                "-no_check_time",
                // The one trust anchor: with it openssl loads none of the system's.
                "-trusted",
                &ca_arg,
            ],
            &child.pem,
        )
        .ok()
    })();
    let _ = fs::remove_dir_all(&dir);
    checked.is_some()
}

/// The chain and key checks of a manual install: those of [`check_carried_material`], and no
/// certificate of the chain has expired.
pub fn check_material(fullchain: &str, private_key: &str, now_ms: i64) -> Result<CheckedMaterial> {
    let material = check_carried_material(fullchain, private_key, now_ms)?;
    if let Some(end) =
        (material.ends.iter()).find(|end| parse_iso_ms(end).is_none_or(|end| now_ms >= end))
    {
        return Err(invalid(
            "expired",
            format!("the certificate expired at {end}"),
        ));
    }
    Ok(material)
}

/// The checks of a certificate a site brings from its old server: format, order, a DNS-only
/// subjectAltName list and a key that matches the site certificate. An expired one passes: a
/// proxy before the site may accept it, and the site would answer no HTTPS without it.
pub fn check_carried_material(
    fullchain: &str,
    private_key: &str,
    now_ms: i64,
) -> Result<CheckedMaterial> {
    if fullchain.len() + private_key.len() > MAX_MATERIAL_BYTES {
        return Err(invalid("too_large", "certificate material exceeds 64 KiB"));
    }
    let blocks = pem_blocks(&fullchain.replace("\r\n", "\n"), "certificate_format")?;
    if blocks.is_empty() || blocks.iter().any(|(l, _)| l != "CERTIFICATE") {
        return Err(invalid(
            "certificate_format",
            "the certificate fields accept only CERTIFICATE blocks",
        ));
    }
    if blocks.len() > MAX_CHAIN {
        return Err(invalid(
            "too_large",
            "a certificate chain holds at most 10 certificates",
        ));
    }
    let key_blocks = pem_blocks(&private_key.replace("\r\n", "\n"), "key_format")?;
    if key_blocks.iter().any(|(l, _)| l == "ENCRYPTED PRIVATE KEY") {
        return Err(invalid(
            "key_encrypted",
            "the private key is passphrase-protected; remove the passphrase before installing it",
        ));
    }
    let [(key_label, key_pem)] = key_blocks.as_slice() else {
        return Err(invalid(
            "key_format",
            "the private key field must contain exactly one private key block",
        ));
    };
    if !KEY_LABELS.contains(&key_label.as_str()) {
        return Err(invalid(
            "key_format",
            "the private key field must contain exactly one private key block",
        ));
    }

    let mut chain = Vec::with_capacity(blocks.len());
    for (_, pem) in &blocks {
        chain.push(parse_certificate(pem)?);
    }
    let mut prints: Vec<&str> = chain
        .iter()
        .map(|c| c.fingerprint_sha256.as_str())
        .collect();
    prints.sort_unstable();
    prints.dedup();
    if prints.len() != chain.len() {
        return Err(invalid(
            "certificate_format",
            "the chain repeats a certificate",
        ));
    }
    let leaf = chain[0].clone();
    if leaf.authority_only() || (leaf.ca && chain.len() > 1) {
        return Err(invalid(
            "leaf_ca",
            "the first certificate must be the site certificate, not a certificate authority",
        ));
    }
    let not_before = parse_iso_ms(&leaf.not_before);
    let (Some(not_before), Some(_)) = (not_before, parse_iso_ms(&leaf.not_after)) else {
        return Err(invalid(
            "certificate_format",
            "certificate validity dates could not be read",
        ));
    };
    if now_ms < not_before {
        return Err(invalid(
            "not_yet_valid",
            format!("the certificate is not valid until {}", leaf.not_before),
        ));
    }
    for (i, pair) in chain.windows(2).enumerate() {
        if !issued_by(&pair[0], &pair[1]) {
            return Err(invalid(
                "chain_order",
                format!(
                    "certificate {} did not issue certificate {}; list the chain from the site certificate up to the root",
                    i + 2,
                    i + 1
                ),
            ));
        }
    }
    if leaf.names.is_empty() || leaf.other_names {
        return Err(invalid(
            "names",
            "the certificate must list only DNS subject alternative names",
        ));
    }
    let mut names = Vec::with_capacity(leaf.names.len());
    for n in &leaf.names {
        match host_name(&Value::String(n.clone())) {
            Ok(name) => names.push(name),
            // Some panels write `localhost` into the ones they sign for a site themselves.
            Err(_) if leaf.self_signed() => {}
            Err(e) => return Err(e),
        }
    }
    names.sort();
    names.dedup();
    if names.is_empty() {
        return Err(invalid("names", "every name must be a valid host name"));
    }
    if names.len() > MAX_NAMES {
        return Err(invalid(
            "names",
            "the certificate lists more than 100 DNS names",
        ));
    }

    let key = parse_key(key_pem)?;
    if key.public_key_sha256 != leaf.public_key_sha256 {
        return Err(invalid(
            "key_mismatch",
            "the private key does not match the site certificate",
        ));
    }
    if !key_is_strong(&key, u32::MAX) {
        return Err(invalid(
            "key_strength",
            "only RSA keys of 2048 bits or more and EC P-256 or P-384 keys are supported",
        ));
    }
    let fullchain_pem: String = chain.iter().map(|c| c.pem.as_str()).collect();
    Ok(CheckedMaterial {
        fullchain_pem,
        private_key_pem: key.pem,
        leaf,
        names,
        ends: chain.into_iter().map(|c| c.not_after).collect(),
    })
}

/// Whether a certificate name list covers `host`: an exact name or a one-label wildcard.
pub fn names_cover(names: &[String], host: &str) -> bool {
    names.iter().any(|n| match n.strip_prefix("*.") {
        Some(rest) => host
            .split_once('.')
            .is_some_and(|(label, parent)| !label.is_empty() && parent == rest),
        None => n == host,
    })
}

/// The account that serves `name`: the one of the most specific saved domain the name equals
/// or sits under, so `www.`, `mail.` and `*.` of a domain go with it unless another account
/// saved the longer name.
fn name_owner<'a>(name: &str, domains: &'a [Domain]) -> Option<&'a str> {
    let mut rest = name.strip_prefix("*.").unwrap_or(name);
    loop {
        if let Some(d) = domains.iter().find(|d| d.name == rest) {
            return Some(d.account_id.as_str());
        }
        rest = rest.split_once('.')?.1;
    }
}

/// Every name to cover and every certificate name belongs to the account.
fn check_ownership(
    material: &CheckedMaterial,
    domain: &str,
    required: &[String],
    account_id: &str,
    domains: &[Domain],
) -> Result<()> {
    let foreign = |name: &str| {
        let mut detail = BTreeMap::new();
        detail.insert("stateChanged".to_owned(), Value::Bool(false));
        detail.insert("reason".to_owned(), json!("name_owner"));
        detail.insert("name".to_owned(), json!(name));
        XpanelError::with_detail(
            ErrorCode::Forbidden,
            "every certificate name must belong to this account",
            detail,
        )
    };
    for name in std::iter::once(domain).chain(required.iter().map(String::as_str)) {
        if name_owner(name, domains) != Some(account_id) {
            return Err(foreign(name));
        }
        if !names_cover(&material.names, name) {
            return Err(invalid(
                "names",
                format!("the certificate does not cover {name}"),
            ));
        }
    }
    for name in &material.names {
        if name_owner(name, domains) != Some(account_id) {
            return Err(foreign(name));
        }
    }
    Ok(())
}

/// Writes the pair as `<ssl_dir>/<id>/fullchain.pem` and `privkey.pem`, root-only, in a fresh
/// folder; a partly written pair is removed again.
pub fn write_certificate_files(ssl_dir: &Path, id: &str, fullchain: &str, key: &str) -> Result<()> {
    if !crate::ports::is_valid_uuid(id) {
        return Err(XpanelError::new(
            ErrorCode::Validation,
            "a fresh certificate identity is required",
        ));
    }
    let dir = ssl_dir.join(id);
    fs::create_dir_all(ssl_dir).map_err(io_err)?;
    fs::create_dir(&dir).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            XpanelError::new(ErrorCode::Conflict, "the certificate folder already exists")
        } else {
            io_err(e)
        }
    })?;
    let written = (|| -> std::io::Result<()> {
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        for (name, content) in [("fullchain.pem", fullchain), ("privkey.pem", key)] {
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(dir.join(name))?;
            f.write_all(content.as_bytes())?;
            f.sync_all()?;
        }
        Ok(())
    })();
    if let Err(e) = written {
        let _ = fs::remove_dir_all(&dir);
        return Err(io_err(e));
    }
    Ok(())
}

fn now_ms() -> i64 {
    parse_iso_ms(&now_iso_utc()).unwrap_or_default()
}

fn acknowledgement(id: &str, material: &CheckedMaterial) -> Value {
    json!({
        "certificate": {
            "id": id,
            "names": material.names,
            "notBefore": material.leaf.not_before,
            "notAfter": material.leaf.not_after,
            "fingerprintSha256": material.leaf.fingerprint_sha256,
        }
    })
}

/// The pasted chain and key, or a stored certificate with its stored key and an optional CA
/// bundle; never both.
fn material_from(body: &Map<String, Value>, store_base: &Path) -> Result<(String, String)> {
    let text = |k: &str| body.get(k).and_then(Value::as_str);
    match text("storeCertificateId") {
        Some(id) => {
            if body.contains_key("fullchainPem") || body.contains_key("privateKeyPem") {
                return Err(invalid(
                    "field",
                    "choose a stored certificate with an optional CA bundle, or paste the certificate chain and key",
                ));
            }
            let bundle = match body.get("caBundlePem") {
                None | Some(Value::Null) => "",
                Some(Value::String(s)) => s.as_str(),
                Some(_) => return Err(invalid("field", "the CA bundle must be PEM text")),
            };
            let (cert, key) = store_material(store_base, id)?;
            Ok((format!("{cert}{bundle}"), key))
        }
        None => {
            if body.contains_key("caBundlePem") || body.contains_key("storeCertificateId") {
                return Err(invalid(
                    "field",
                    "choose a stored certificate with an optional CA bundle, or paste the certificate chain and key",
                ));
            }
            match (text("fullchainPem"), text("privateKeyPem")) {
                (Some(c), Some(k)) if !c.trim().is_empty() && !k.trim().is_empty() => {
                    Ok((c.to_owned(), k.to_owned()))
                }
                _ => Err(invalid(
                    "field",
                    "the certificate chain and private key are required",
                )),
            }
        }
    }
}

/// Checks material for a domain of `account_id` and writes it under a new certificate id. The
/// caller records the certificate and binds the domain; the files alone change nothing served.
/// One `carried` from the site's old server may have expired.
pub fn prepare_domain_certificate(
    store: &StateStore,
    ssl_dir: &Path,
    account_id: &str,
    body: &Value,
    carried: bool,
) -> Result<Value> {
    let fields = body_object(body)?;
    only(
        fields,
        &[
            "domain",
            "fullchainPem",
            "privateKeyPem",
            "requiredNames",
            "storeCertificateId",
            "caBundlePem",
        ],
    )?;
    let domain = fields
        .get("domain")
        .and_then(Value::as_str)
        .map(|d| d.trim().to_ascii_lowercase())
        .ok_or_else(|| invalid("field", "a certificate domain is required"))?;
    let required = match fields.get("requiredNames") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(a)) if a.len() <= MAX_REQUIRED_NAMES => {
            let mut out = Vec::with_capacity(a.len());
            for v in a {
                let n = v
                    .as_str()
                    .and_then(|s| validate_domain_name(s).ok())
                    .ok_or_else(|| {
                        invalid("names", "a chosen name to cover is not a valid host name")
                    })?;
                if !out.contains(&n) {
                    out.push(n);
                }
            }
            out
        }
        Some(_) => return Err(invalid("names", "choose at most 20 names to cover")),
    };
    let domains = store.list_domains(None)?;
    if !domains
        .iter()
        .any(|d| d.account_id == account_id && d.name == domain)
    {
        return Err(refuse(ErrorCode::NotFound, "domain", "domain not found"));
    }
    let (fullchain, key) = material_from(fields, &store_dir(ssl_dir, Some(account_id)))?;
    let check = if carried {
        check_carried_material
    } else {
        check_material
    };
    let mut material = check(&fullchain, &key, now_ms())?;
    if carried && material.leaf.self_signed() {
        let own = |n: &String| name_owner(n, &domains) == Some(account_id);
        material.names.retain(own);
    }
    check_ownership(&material, &domain, &required, account_id, &domains)?;
    let id = uuid::Uuid::new_v4().to_string();
    write_certificate_files(
        ssl_dir,
        &id,
        &material.fullchain_pem,
        &material.private_key_pem,
    )?;
    Ok(acknowledgement(&id, &material))
}

/// A certificate from the server store for a service. Only the mail services take one: Postfix
/// and Dovecot serve the certificate that covers the server hostname, and `mailUses` says whether
/// that is this one. The panel listener keeps its own TLS lifecycle and FTP takes none.
pub fn prepare_service_certificate(
    store: &StateStore,
    ssl_dir: &Path,
    certificate_id: &str,
    body: &Value,
) -> Result<Value> {
    let fields = body_object(body)?;
    only(fields, &["service", "caBundlePem"])?;
    match fields.get("service").and_then(Value::as_str) {
        Some("mail") => {}
        Some("panel") => {
            return Err(refuse(
                ErrorCode::PreconditionFailed,
                "service_install_unavailable",
                "the panel listener certificate is managed by its own TLS lifecycle, not by the store",
            ));
        }
        Some("ftp") => {
            return Err(refuse(
                ErrorCode::PreconditionFailed,
                "service_install_unavailable",
                "FTP does not take a TLS certificate in this product",
            ));
        }
        _ => return Err(invalid("field", "service must be mail, panel or ftp")),
    }
    let bundle = match fields.get("caBundlePem") {
        None | Some(Value::Null) => "",
        Some(Value::String(s)) => s.as_str(),
        Some(_) => return Err(invalid("field", "the CA bundle must be PEM text")),
    };
    let (cert, key) = store_material(&store_dir(ssl_dir, None), certificate_id)?;
    let material = check_material(&format!("{cert}{bundle}"), &key, now_ms())?;
    if material.leaf.self_signed() {
        return Err(invalid(
            "self_signed",
            "mail clients refuse self-signed certificates; install one a certificate authority issued",
        ));
    }
    let hostname = store
        .get_server_settings()?
        .map(|s| s.settings.hostname)
        .filter(|h| h.contains('.'))
        .ok_or_else(|| {
            refuse(
                ErrorCode::PreconditionFailed,
                "hostname_unset",
                "the server hostname is not set",
            )
        })?;
    if !names_cover(&material.names, &hostname) {
        return Err(invalid(
            "names",
            format!("the certificate does not cover the server hostname {hostname}"),
        ));
    }
    let id = uuid::Uuid::new_v4().to_string();
    write_certificate_files(
        ssl_dir,
        &id,
        &material.fullchain_pem,
        &material.private_key_pem,
    )?;
    let saved: Vec<crate::ports::CertificateRecord> =
        serde_json::from_value(json!(store.read_snapshot()?.certificates)).map_err(|e| {
            XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!("read the saved certificates: {e}"),
            )
        })?;
    let mut certs = crate::compiler::to_os_certificates(&saved);
    certs.retain(|c| crate::autossl::pair_on_disk(&c.id));
    certs.push(xpanel_os::types::Certificate {
        id: id.clone(),
        account_id: None,
        names: material.names.clone(),
        source: xpanel_os::types::CertificateSource::Upload,
        challenge: None,
        not_after: material.leaf.not_after.clone(),
        auto_renew: false,
    });
    let panel = crate::mail_certificate::panel_certificate();
    let chosen = xpanel_os::mail::mail_hostname_tls(&hostname, &certs, panel.as_ref(), now_ms());
    let mut out = acknowledgement(&id, &material);
    out["mailUses"] = json!(chosen.is_some_and(|pair| pair.cert_file.contains(&id)));
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn the_key_size_is_read_from_every_openssl() {
        assert_eq!(key_bits("x\nPublic-Key: (2048 bit)\nModulus:"), Some(2048));
        assert_eq!(key_bits("x\nRSA Public-Key: (4096 bit)\n"), Some(4096));
        assert_eq!(key_bits("Modulus:"), None);
    }

    #[test]
    fn the_key_is_read_from_its_own_block_whatever_a_name_holds() {
        let block = "-----BEGIN PUBLIC KEY-----\nAAEC\nAwQF\n-----END PUBLIC KEY-----\n";
        let key = Some(sha256_hex(&[0, 1, 2, 3, 4, 5]));
        assert_eq!(
            spki_sha256(&format!("subject=CN=example.com\n{block}")),
            key
        );
        for name in ["-----END PUBLIC KEY-----", "-----BEGIN PUBLIC KEY-----"] {
            assert_eq!(spki_sha256(&format!("subject=CN={name}\n{block}")), key);
        }
        assert_eq!(spki_sha256("subject=CN=-----END PUBLIC KEY-----\n"), None);
    }

    #[test]
    fn generated_key_request_and_certificate_share_one_key() {
        let base = crate::test_dir::TestDir::new("xpanel-ssl-test");
        let made = store_route(
            &base,
            "POST",
            Some("certificates"),
            None,
            &json!({ "keyType": "ecdsa-prime256v1", "names": ["example.com", "www.example.com"], "days": 30 }),
        )
        .unwrap();
        assert_eq!(made["application"]["changed"].as_array().unwrap().len(), 2);
        let key = &made["keys"][0];
        let cert = &made["certificates"][0];
        assert_eq!(key["keyType"], "ec");
        assert_eq!(key["curve"], "prime256v1");
        assert_eq!(cert["publicKeySha256"], key["publicKeySha256"]);
        assert_eq!(cert["selfSigned"], true);
        assert_eq!(cert["names"], json!(["example.com", "www.example.com"]));
        assert!(!made.to_string().contains("PRIVATE KEY"));
        let mode = fs::metadata(base.join("store.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);

        let id = key["id"].as_str().unwrap();
        let csr = store_route(
            &base,
            "POST",
            Some("csrs"),
            None,
            &json!({ "keyId": id, "names": ["example.com"], "subject": { "country": "SA", "organization": "Acme Co" } }),
        )
        .unwrap();
        assert_eq!(csr["csrs"][0]["id"], id);
        assert_eq!(csr["csrs"][0]["commonName"], "example.com");
        let shown = store_route(&base, "GET", Some("keys"), Some(id), &json!({})).unwrap();
        assert!(
            shown["pem"]
                .as_str()
                .unwrap()
                .starts_with("-----BEGIN PRIVATE KEY-----\n")
        );

        let (cert_pem, key_pem) = store_material(&base, id).unwrap();
        assert_eq!(
            parse_key(&key_pem).unwrap().public_key_sha256,
            cert["publicKeySha256"]
        );
        assert!(cert_pem.contains("BEGIN CERTIFICATE"));
    }

    #[test]
    fn delete_needs_the_read_time_and_labels_are_checked() {
        let base = crate::test_dir::TestDir::new("xpanel-ssl-test");
        let made = store_route(
            &base,
            "POST",
            Some("keys"),
            None,
            &json!({ "keyType": "ecdsa-secp384r1", "label": "Main key" }),
        )
        .unwrap();
        let key = &made["keys"][0];
        assert_eq!(key["bits"], 384);
        assert_eq!(key["label"], "Main key");
        let id = key["id"].as_str().unwrap();
        let bad = store_route(
            &base,
            "PATCH",
            Some("keys"),
            Some(id),
            &json!({ "label": " lead" }),
        )
        .unwrap_err();
        assert_eq!(bad.code, ErrorCode::Validation);
        let stale = store_route(
            &base,
            "DELETE",
            Some("keys"),
            Some(id),
            &json!({ "modifiedAt": "2000-01-01T00:00:00.000Z" }),
        )
        .unwrap_err();
        assert_eq!(stale.code, ErrorCode::Conflict);
        let gone = store_route(
            &base,
            "DELETE",
            Some("keys"),
            Some(id),
            &json!({ "modifiedAt": key["modifiedAt"] }),
        )
        .unwrap();
        assert!(gone["keys"].as_array().unwrap().is_empty());
    }

    #[test]
    fn material_checks_refuse_a_foreign_key_a_repeat_and_an_expired_leaf() {
        let base = crate::test_dir::TestDir::new("xpanel-ssl-test");
        let made = store_route(
            &base,
            "POST",
            Some("certificates"),
            None,
            &json!({ "keyType": "ecdsa-prime256v1", "names": ["a.example.com"] }),
        )
        .unwrap();
        let id = made["keys"][0]["id"].as_str().unwrap().to_owned();
        let (cert, key) = store_material(&base, &id).unwrap();
        let other = generate_key("ecdsa-prime256v1").unwrap();
        let now = now_ms();
        assert!(check_material(&cert, &key, now).is_ok());
        let err = check_material(&cert, &other, now).unwrap_err();
        assert_eq!(err.detail["reason"], "key_mismatch");
        let err = check_material(&format!("{cert}{cert}"), &key, now).unwrap_err();
        assert_eq!(err.detail["reason"], "certificate_format");
        let err = check_material(&cert, &key, now + 400 * 86_400_000).unwrap_err();
        assert_eq!(err.detail["reason"], "expired");
        // One a site brings from its old server passes expired, and only that.
        let later = now + 400 * 86_400_000;
        assert!(check_carried_material(&cert, &key, later).is_ok());
        let err = check_carried_material(&cert, &other, later).unwrap_err();
        assert_eq!(err.detail["reason"], "key_mismatch");
        let ca = parse_certificate(&cert).unwrap();
        assert!(!issued_by(&ca, &ca), "a site certificate is no issuer");
    }

    /// A CA certificate and a site certificate it signed, with the site key.
    pub(crate) fn issued_chain(dir: &Path, cn: &str, name: &str) -> (String, String, String) {
        issued_chain_ending(dir, cn, name, ["-days", "10"])
    }

    /// [`issued_chain`] with openssl's arguments for the end of the site certificate.
    fn issued_chain_ending(
        dir: &Path,
        cn: &str,
        name: &str,
        end: [&str; 2],
    ) -> (String, String, String) {
        let ca_key = generate_key("ecdsa-prime256v1").unwrap();
        let ca = openssl(
            &[
                "req",
                "-new",
                "-x509",
                "-key",
                "/dev/stdin",
                "-subj",
                &format!("/CN={cn}"),
                "-days",
                "30",
                // openssl's own settings mark it as an authority; 1.1.1 would write the mark twice.
                "-addext",
                "keyUsage=critical,keyCertSign",
            ],
            &ca_key,
        )
        .unwrap();
        let (ca_file, ca_key_file) = (dir.join(format!("{cn}.pem")), dir.join(format!("{cn}.key")));
        fs::write(&ca_file, &ca).unwrap();
        fs::write(&ca_key_file, &ca_key).unwrap();
        let names_file = dir.join(format!("{cn}.names"));
        fs::write(&names_file, format!("subjectAltName=DNS:{name}\n")).unwrap();
        let leaf_key = generate_key("ecdsa-prime256v1").unwrap();
        let csr = sign_request(&leaf_key, &format!("/CN={name}"), &[name.into()], None).unwrap();
        let leaf = openssl(
            &[
                "x509",
                "-req",
                "-CA",
                &ca_file.to_string_lossy(),
                "-CAkey",
                &ca_key_file.to_string_lossy(),
                end[0],
                end[1],
                "-CAcreateserial",
                "-extfile",
                &names_file.to_string_lossy(),
            ],
            &csr,
        )
        .unwrap();
        (leaf, ca, leaf_key)
    }

    #[test]
    fn chain_order_follows_the_issuers() {
        let dir = crate::test_dir::TestDir::new("xpanel-ssl-test");
        let (leaf, ca, key) = issued_chain(&dir, "Root One", "a.example.com");
        // The same subject with another key: only the signature check tells them apart.
        let (_, other_ca, _) = issued_chain(&dir, "Root One", "a.example.com");
        let now = now_ms();
        let ok = check_material(&format!("{leaf}{ca}"), &key, now).unwrap();
        assert_eq!(ok.names, vec!["a.example.com".to_owned()]);
        assert!(!ok.leaf.self_signed());
        let err = check_material(&format!("{leaf}{other_ca}"), &key, now).unwrap_err();
        assert_eq!(err.detail["reason"], "chain_order");
        let err = check_material(&format!("{ca}{leaf}"), &key, now).unwrap_err();
        assert_eq!(err.detail["reason"], "leaf_ca");
    }

    #[test]
    fn an_expired_certificate_is_carried_with_the_chain_that_issued_it() {
        let dir = crate::test_dir::TestDir::new("xpanel-ssl-test");
        // It ends as it begins, so openssl's own clock finds it expired too.
        let (leaf, ca, key) =
            issued_chain_ending(&dir, "Root Two", "a.example.com", ["-days", "0"]);
        let (_, other_ca, _) = issued_chain(&dir, "Root Two", "a.example.com");
        let now = now_ms() + 1000;
        let chain = format!("{leaf}{ca}");
        let carried = check_carried_material(&chain, &key, now).unwrap();
        assert_eq!(carried.names, vec!["a.example.com".to_owned()]);
        let err = check_carried_material(&format!("{leaf}{other_ca}"), &key, now).unwrap_err();
        assert_eq!(err.detail["reason"], "chain_order");
        let err = check_material(&chain, &key, now).unwrap_err();
        assert_eq!(err.detail["reason"], "expired");
        // A manual install refuses an expired issuer as well.
        let (leaf, ca, key) =
            issued_chain_ending(&dir, "Root Three", "a.example.com", ["-days", "90"]);
        let later = now_ms() + 60 * 86_400_000;
        let err = check_material(&format!("{leaf}{ca}"), &key, later).unwrap_err();
        assert_eq!(err.detail["reason"], "expired");
    }

    #[test]
    fn a_self_signed_certificate_of_the_panel_is_marked_once_as_no_authority() {
        let key = generate_key("ecdsa-prime256v1").unwrap();
        let names = ["a.example.com".to_owned()];
        let pem = sign_request(&key, "/CN=a.example.com", &names, Some(30)).unwrap();
        let text = openssl(&["x509", "-noout", "-text"], &pem).unwrap();
        assert_eq!(text.matches("Basic Constraints").count(), 1, "{text}");
        let ok = check_material(&pem, &key, now_ms()).unwrap();
        assert!(!ok.leaf.ca && ok.leaf.self_signed());
        assert_eq!(ok.names, names);
    }

    #[test]
    fn a_self_signed_site_certificate_may_carry_the_authority_mark() {
        let key = generate_key("ecdsa-prime256v1").unwrap();
        let made = |extensions: &[&str]| {
            let mut args = vec![
                "req",
                "-new",
                "-x509",
                "-key",
                "/dev/stdin",
                "-subj",
                "/CN=shop.example.com",
                "-days",
                "30",
                "-addext",
                "basicConstraints=critical,CA:TRUE",
            ];
            for e in extensions {
                args.extend(["-addext", e]);
            }
            openssl(&args, &key).unwrap()
        };
        let site = made(&["subjectAltName=DNS:shop.example.com,DNS:www.shop.example.com"]);
        let ok = check_material(&site, &key, now_ms()).unwrap();
        assert!(ok.leaf.ca && ok.leaf.self_signed());
        assert_eq!(ok.names, vec!["shop.example.com", "www.shop.example.com"]);
        // An authority that names no host stays refused as a site certificate.
        let err = check_material(&made(&[]), &key, now_ms()).unwrap_err();
        assert_eq!(err.detail["reason"], "leaf_ca");
    }

    #[test]
    fn wildcards_cover_one_label_and_owners_follow_saved_domains() {
        let names = vec!["*.example.com".to_owned(), "example.com".to_owned()];
        assert!(names_cover(&names, "www.example.com"));
        assert!(names_cover(&names, "example.com"));
        assert!(!names_cover(&names, "a.b.example.com"));
        assert_eq!(rdn_value("CN=a\\,b,O=Acme", "CN").as_deref(), Some("a,b"));
        assert_eq!(rdn_value("CN=a\\,b,O=Acme", "O").as_deref(), Some("Acme"));
    }

    #[test]
    fn pem_text_is_strict() {
        assert!(
            pem_blocks(
                "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
                "c"
            )
            .is_ok()
        );
        assert!(
            pem_blocks(
                "junk\n-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
                "c"
            )
            .is_err()
        );
        assert!(
            pem_blocks(
                "-----BEGIN CERTIFICATE-----\nAA*A\n-----END CERTIFICATE-----\n",
                "c"
            )
            .is_err()
        );
        assert!(pem_blocks("-----BEGIN CERTIFICATE-----\nAAAA\n", "c").is_err());
        let enc = pem_blocks("-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\n-----END RSA PRIVATE KEY-----\n", "k").unwrap_err();
        assert_eq!(enc.detail["reason"], "key_encrypted");
    }
}
