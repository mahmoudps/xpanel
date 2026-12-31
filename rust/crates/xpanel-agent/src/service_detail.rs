//! WHM service detail pages, read from the host: the management TLS certificates, the PowerDNS
//! zone files against the saved zones, one zone's `pdnsutil check-zone`, the pure-ftpd settings
//! against the saved FTP policy, and the OpenLiteSpeed service with its start/stop controls.
//! Nothing here is inferred: a value that cannot be read is reported as such.

use std::path::Path;
use std::sync::{Mutex, PoisonError};

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};
use xpanel_os::web::{DEFAULT_TLS_CERT, DEFAULT_TLS_KEY, pair_intact};
use xpanel_state::autossl::parse_iso_ms;

use crate::dns_host::{HostRun, PDNS_CONTROL, PDNSUTIL};
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::host_info::HostServiceStatus;
use crate::ports::now_iso_millis_utc;
use crate::ssl_store::{ParsedCertificate, parse_certificate};

pub const MANAGEMENT_INGRESS_CONF: &str = "/etc/nginx/conf.d/xpanel-management.conf";
const MANAGEMENT_PORTS: [u16; 4] = [443, 2083, 2087, 2096];
const MANAGEMENT_CERT_DIR: &str = "/etc/xpanel/management-certificates/";
const MAX_CERTIFICATE_BYTES: u64 = 64 * 1024;
const MAX_CONFIG_BYTES: usize = 256 * 1024;
/// Less for a certificate that lives less than 90 days: the last third of its life.
const EXPIRY_WARNING_MS: i64 = 30 * 86_400_000;
const MAX_ZONE_ENTRIES: usize = 5000;
const MAX_ZONE_ROWS: usize = 2000;
const MAX_ZONE_FILE_BYTES: u64 = 1024 * 1024;
const MAX_ZONE_READ_BYTES: u64 = 16 * 1024 * 1024;
const OLS_ROOT: &str = "/usr/local/lsws";
const OLS_UNITS: [&str; 3] = ["lshttpd.service", "lsws.service", "openlitespeed.service"];
const SYSTEMCTL: &str = "/usr/bin/systemctl";

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|p| (*p).to_owned()).collect()
}

/// Control characters and bidi overrides become spaces, so host text cannot reorder a page.
fn clean(value: &str, max: usize) -> String {
    value
        .chars()
        .map(|c| {
            if c.is_control()
                || ('\u{2028}'..='\u{202e}').contains(&c)
                || ('\u{2066}'..='\u{2069}').contains(&c)
                || c == '\u{feff}'
            {
                ' '
            } else {
                c
            }
        })
        .collect::<String>()
        .trim()
        .chars()
        .take(max)
        .collect()
}

// ---- Certificates ---------------------------------------------------------------------------

/// nginx server blocks that listen on `port`, with their `ssl_certificate` and
/// `ssl_certificate_key` paths.
pub fn listener_tls_paths(config: &str, port: u16) -> Vec<(Option<String>, Option<String>)> {
    let bytes = config.as_bytes();
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(rel) = config[at..].find("server") {
        let start = at + rel;
        at = start + 6;
        let before_ok =
            start == 0 || !(bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_');
        let rest = config[at..].trim_start();
        if !before_ok || !rest.starts_with('{') {
            continue;
        }
        let open = config.len() - rest.len() + 1;
        let mut depth = 1;
        let mut end = open;
        for (i, c) in config[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                end = open + i;
                break;
            }
        }
        if depth != 0 {
            end = config.len();
        }
        let block = &config[open..end];
        at = end.max(at);
        let directives: Vec<Vec<&str>> = block
            .split([';', '{', '}'])
            .map(|d| d.split_whitespace().collect::<Vec<_>>())
            .filter(|w| !w.is_empty())
            .collect();
        let listens = directives.iter().any(|w| {
            w[0] == "listen"
                && w[1..]
                    .iter()
                    .any(|a| a.rsplit(':').next().is_some_and(|p| p == port.to_string()))
        });
        if !listens {
            continue;
        }
        let path = |name: &str| {
            directives
                .iter()
                .find(|w| w[0] == name && w.len() == 2)
                .map(|w| w[1].trim_matches(['"', '\'']).to_owned())
        };
        found.push((path("ssl_certificate"), path("ssl_certificate_key")));
    }
    found
}

/// The generation folder of a management certificate or key path, if it is one.
fn management_generation<'a>(path: &'a str, file: &str) -> Option<&'a str> {
    path.strip_prefix(MANAGEMENT_CERT_DIR)?
        .strip_suffix(file)?
        .strip_suffix('/')
        .filter(|g| {
            g.len() == 64
                && g.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
}

/// `true` when one of `names` (with a leading `*.` wildcard) covers `host`.
fn covers(names: &[String], host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    names.iter().any(|n| {
        let n = n.to_ascii_lowercase();
        n == host
            || n.strip_prefix("*.").is_some_and(|base| {
                host.split_once('.')
                    .is_some_and(|(label, rest)| !label.is_empty() && rest == base)
            })
    })
}

/// The certificate in `block`. The last one stays read: the panel's own is looked at every minute.
fn leaf(block: &str) -> Option<ParsedCertificate> {
    static LAST: Mutex<Option<ParsedCertificate>> = Mutex::new(None);
    leaf_after(
        &mut LAST.lock().unwrap_or_else(PoisonError::into_inner),
        block,
    )
}

/// [`leaf`], where `last` holds the certificate read before.
fn leaf_after(last: &mut Option<ParsedCertificate>, block: &str) -> Option<ParsedCertificate> {
    if last.as_ref().is_none_or(|c| c.pem != block) {
        *last = Some(parse_certificate(block).ok()?);
    }
    last.clone()
}

/// Leaf certificate facts only; the PEM itself is not returned. A private key beside the
/// certificates (pure-ftpd keeps both in one file) is not read as part of a block.
fn certificate_facts(pem: &str, hostname: Option<&str>, now_ms: i64) -> Option<Value> {
    let blocks: Vec<String> = pem
        .split_inclusive("-----END CERTIFICATE-----")
        .filter_map(|b| b.find("-----BEGIN CERTIFICATE-----").map(|at| &b[at..]))
        .map(|b| b.trim().to_owned())
        .collect();
    let leaf = leaf(blocks.first()?)?;
    let not_after_ms = parse_iso_ms(&leaf.not_after)?;
    parse_iso_ms(&leaf.not_before)?;
    let fingerprint = leaf
        .fingerprint_sha256
        .to_ascii_uppercase()
        .as_bytes()
        .chunks(2)
        .map(|c| String::from_utf8_lossy(c).into_owned())
        .collect::<Vec<_>>()
        .join(":");
    let names = leaf.names.iter().chain(&leaf.addresses);
    let names: Vec<String> = names.take(100).map(|n| clean(n, 253)).collect();
    Some(json!({
        "subject": clean(&leaf.subject, 512),
        "issuer": clean(&leaf.issuer, 512),
        "names": names,
        "notBefore": leaf.not_before,
        "notAfter": leaf.not_after,
        "daysLeft": (not_after_ms - now_ms).div_euclid(86_400_000),
        "fingerprint256": fingerprint,
        "chainLength": blocks.len(),
        "coversHostname": hostname.map(|h| covers(&names, h)),
    }))
}

fn warnings_for(
    certificate: Option<&Value>,
    key_present: Option<bool>,
    now_ms: i64,
) -> Vec<&'static str> {
    let mut out = Vec::new();
    if let Some(c) = certificate {
        let after = c["notAfter"].as_str().and_then(parse_iso_ms).unwrap_or(0);
        let before = c["notBefore"].as_str().and_then(parse_iso_ms).unwrap_or(0);
        if now_ms > after {
            out.push("expired");
        } else if after - now_ms <= EXPIRY_WARNING_MS.min((after - before) / 3) {
            out.push("expiring");
        }
        if now_ms < before {
            out.push("not-yet-valid");
        }
        if c["subject"] == c["issuer"] {
            out.push("self-signed");
        }
        if c["coversHostname"] == json!(false) {
            out.push("hostname-not-covered");
        }
    }
    if key_present == Some(false) {
        out.push("key-missing");
    }
    out
}

fn endpoint(id: &str, state: &str, reason: Option<&str>) -> Value {
    json!({
        "id": id, "ports": [], "configPath": Value::Null, "state": state, "reason": reason,
        "certPath": Value::Null, "keyPath": Value::Null, "keyPresent": Value::Null,
        "certificate": Value::Null, "warnings": [],
    })
}

/// The panel endpoint: the certificate pair every management listener serves.
pub fn panel_endpoint(config: Option<&str>, hostname: Option<&str>, now_ms: i64) -> Value {
    let mut out = endpoint("panel", "unavailable", None);
    out["configPath"] = json!(MANAGEMENT_INGRESS_CONF);
    let set = |out: &mut Value, state: &str, reason: Option<&str>| {
        out["state"] = json!(state);
        out["reason"] = json!(reason);
    };
    let Some(config) = config else {
        set(&mut out, "missing", Some("config_missing"));
        return out;
    };
    if config.len() > MAX_CONFIG_BYTES {
        set(&mut out, "unavailable", Some("too_large"));
        return out;
    }
    let mut ports = Vec::new();
    let mut pairs = std::collections::BTreeSet::new();
    for port in MANAGEMENT_PORTS {
        let found: Vec<_> = listener_tls_paths(config, port)
            .into_iter()
            .filter(|(cert, _)| cert.is_some())
            .collect();
        if !found.is_empty() {
            ports.push(port);
        }
        pairs.extend(found);
    }
    if pairs.is_empty() {
        set(&mut out, "unavailable", Some("listener_not_found"));
        return out;
    }
    out["ports"] = json!(ports);
    if pairs.len() > 1 {
        set(&mut out, "unavailable", Some("inconsistent_render"));
        return out;
    }
    let (cert, key) = pairs.into_iter().next().unwrap_or_default();
    let (cert, key) = (cert.unwrap_or_default(), key.unwrap_or_default());
    let generation = management_generation(&cert, "fullchain.pem");
    let own = generation.is_some() && generation == management_generation(&key, "privkey.pem");
    if !own && !stands_in(&cert, &key) {
        set(&mut out, "unavailable", Some("unexpected_path"));
        return out;
    }
    // Presence only; key material is never opened.
    let key_present = match std::fs::symlink_metadata(&key) {
        Ok(m) if m.file_type().is_file() => Some(true),
        Ok(_) => None,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(false),
        Err(_) => None,
    };
    out["certPath"] = json!(cert);
    out["keyPath"] = json!(key);
    out["keyPresent"] = json!(key_present);
    if std::fs::symlink_metadata(&cert).is_ok_and(|m| !m.file_type().is_file()) {
        set(&mut out, "unavailable", Some("unreadable"));
        return out;
    }
    read_certificate(&mut out, hostname, now_ms);
    out
}

/// Fills an endpoint from the file its `certPath` names: the certificate, or why there is none.
fn read_certificate(out: &mut Value, hostname: Option<&str>, now_ms: i64) {
    let path = out["certPath"].as_str().unwrap_or_default().to_owned();
    let key_present = out["keyPresent"].as_bool();
    let read = match std::fs::metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(("missing", "certificate_missing"))
        }
        Ok(m) if m.is_file() && m.len() > MAX_CERTIFICATE_BYTES => {
            Err(("unavailable", "too_large"))
        }
        Ok(m) if m.is_file() => {
            std::fs::read_to_string(&path).map_err(|_| ("unavailable", "unreadable"))
        }
        _ => Err(("unavailable", "unreadable")),
    }
    .and_then(|pem| {
        if !pem.contains("-----BEGIN CERTIFICATE-----") {
            return Err(("unavailable", "not_pem"));
        }
        certificate_facts(&pem, hostname, now_ms).ok_or(("unavailable", "unparsable"))
    });
    let certificate = read.as_ref().ok();
    out["warnings"] = json!(warnings_for(certificate, key_present, now_ms));
    match read {
        Ok(certificate) => {
            out["certificate"] = certificate;
            out["state"] = json!("observed");
            out["reason"] = Value::Null;
        }
        Err((state, reason)) => {
            out["state"] = json!(state);
            out["reason"] = json!(reason);
        }
    }
}

/// Whether the panel answers with the server's self-signed pair, which it does while the files of
/// its certificate are lost.
fn stands_in(cert: &str, key: &str) -> bool {
    (cert, key) == (DEFAULT_TLS_CERT, DEFAULT_TLS_KEY)
}

/// The panel's name while the files of its certificate are lost or damaged.
pub(crate) fn panel_certificate_lost() -> Option<String> {
    lost_certificate_of(&std::fs::read_to_string(MANAGEMENT_INGRESS_CONF).ok()?)
}

fn lost_certificate_of(config: &str) -> Option<String> {
    let (cert, key) = MANAGEMENT_PORTS.iter().find_map(|port| {
        let pairs = listener_tls_paths(config, *port).into_iter();
        pairs.filter_map(|(cert, key)| cert.zip(key)).next()
    })?;
    let whole = pair_intact(&cert, &key) && !stands_in(&cert, &key);
    let mut lines = config.lines().map(str::trim);
    let name = lines.find_map(|l| l.strip_prefix("server_name ")?.strip_suffix(';'));
    (!whole).then(|| name.unwrap_or("xPanel").to_owned())
}

/// The panel endpoint as this host serves it now.
pub fn observed_panel_endpoint(hostname: Option<&str>) -> Value {
    let config = std::fs::read_to_string(MANAGEMENT_INGRESS_CONF).ok();
    let now_ms = parse_iso_ms(&now_iso_millis_utc()).unwrap_or_default();
    panel_endpoint(config.as_deref(), hostname, now_ms)
}

pub(crate) const POSTCONF: &str = "/usr/sbin/postconf";
const DOVECONF: &str = "/usr/bin/doveconf";

/// One row for each certificate the mail submission and delivery ports serve: `main.cf` names the
/// file, and a `master.cf` service may name its own.
async fn postfix_certificates<R: HostRun>(run: &R) -> Vec<(Vec<u16>, String)> {
    let main = run
        .run(argv(&[POSTCONF, "-h", "smtpd_tls_cert_file"]))
        .await;
    let main = main.stdout.trim();
    let services = run.run(argv(&[POSTCONF, "-M"])).await;
    let mut by_file: Vec<(Vec<u16>, String)> = Vec::new();
    for service in crate::mail_server::parse_master(&services.stdout).unwrap_or_default() {
        let port = match service.service.rsplit(':').next().unwrap_or_default() {
            "smtp" | "25" => 25,
            "submission" | "587" => 587,
            "submissions" | "smtps" | "465" => 465,
            _ => continue,
        };
        let file = service
            .options
            .get("smtpd_tls_cert_file")
            .map_or(main, String::as_str);
        match by_file.iter_mut().find(|(_, f)| f == file) {
            Some((ports, _)) if ports.contains(&port) => {}
            Some((ports, _)) => ports.push(port),
            None => by_file.push((vec![port], file.to_owned())),
        }
    }
    by_file
}

/// The file Dovecot serves (`ssl_server_cert_file`; `ssl_cert` before 2.4) on the ports of its
/// protocols.
async fn dovecot_certificate<R: HostRun>(run: &R) -> Vec<(Vec<u16>, String)> {
    let protocols = run.run(argv(&[DOVECONF, "-h", "protocols"])).await;
    let mut ports = Vec::new();
    for protocol in protocols.stdout.split_whitespace() {
        match protocol {
            "imap" => ports.extend([143, 993]),
            "pop3" => ports.extend([110, 995]),
            _ => {}
        }
    }
    for setting in ["ssl_server_cert_file", "ssl_cert"] {
        let out = run.run(argv(&[DOVECONF, "-h", setting])).await;
        let file = out.stdout.trim().trim_start_matches('<');
        if out.ok && !file.is_empty() {
            return vec![(ports, file.to_owned())];
        }
    }
    Vec::new()
}

/// The certificate every TLS service of this server serves, read from the file its own
/// configuration names.
pub async fn certificates<R: HostRun>(
    run: &R,
    hostname: Option<&str>,
    services: &[HostServiceStatus],
    ftp_file: &str,
) -> Value {
    let now = now_iso_millis_utc();
    let now_ms = parse_iso_ms(&now).unwrap_or_default();
    let mut endpoints = vec![observed_panel_endpoint(hostname)];
    for id in ["postfix", "dovecot", "pure-ftpd"] {
        if services
            .iter()
            .any(|s| s.id == id && s.state == "not-installed")
        {
            endpoints.push(endpoint(id, "not-installed", None));
            continue;
        }
        let files = match id {
            "postfix" => postfix_certificates(run).await,
            "dovecot" => dovecot_certificate(run).await,
            _ => vec![(vec![21], ftp_file.to_owned())],
        };
        if files.is_empty() {
            endpoints.push(endpoint(id, "unavailable", Some("config_missing")));
        }
        for (ports, file) in files {
            let mut row = endpoint(id, "unavailable", None);
            row["ports"] = json!(ports);
            if file.is_empty() {
                row["state"] = json!("not-configured");
            } else {
                row["certPath"] = json!(file);
                read_certificate(&mut row, hostname, now_ms);
            }
            endpoints.push(row);
        }
    }
    json!({
        "kind": "certificates",
        "observedAt": now,
        "hostname": hostname,
        "endpoints": endpoints,
    })
}

// ---- DNS ------------------------------------------------------------------------------------

async fn dns_control<R: HostRun>(run: &R) -> Value {
    let rping = run.run(argv(&[PDNS_CONTROL, "rping"])).await;
    if rping.code == -1 {
        return json!({ "state": "unavailable", "version": Value::Null });
    }
    if !rping.ok {
        return json!({ "state": "unreachable", "version": Value::Null });
    }
    if rping.stdout.trim() != "PONG" {
        return json!({ "state": "unavailable", "version": Value::Null });
    }
    let out = run.run(argv(&[PDNS_CONTROL, "version"])).await;
    let v = out.stdout.trim();
    let valid = out.ok
        && (5..=64).contains(&v.len())
        && v.split('.').take(3).count() == 3
        && v.bytes().next().is_some_and(|b| b.is_ascii_digit())
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+~-".contains(&b));
    json!({ "state": "reachable", "version": if valid { json!(v) } else { Value::Null } })
}

/// The zone directory against the saved zones: each row says whether the file was parsed and its
/// SOA serial, next to the serial the panel saved.
pub async fn dns<R: HostRun>(
    run: &R,
    service: Option<HostServiceStatus>,
    saved: Option<Vec<(String, u64)>>,
    zone_dir: &Path,
) -> Value {
    let control = dns_control(run).await;
    let listing: Option<(Vec<(String, std::fs::Metadata)>, bool)> =
        match std::fs::read_dir(zone_dir) {
            Ok(entries) => {
                let mut out = Vec::new();
                let mut truncated = false;
                for entry in entries.flatten() {
                    if out.len() >= MAX_ZONE_ENTRIES {
                        truncated = true;
                        break;
                    }
                    if let Ok(meta) = entry.path().symlink_metadata() {
                        out.push((entry.file_name().to_string_lossy().into_owned(), meta));
                    }
                }
                Some((out, truncated))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some((Vec::new(), false)),
            Err(_) => None,
        };
    let directory = match (&listing, zone_dir.is_dir()) {
        (None, _) => "unavailable",
        (Some(_), false) => "missing",
        (Some(_), true) => "read",
    };
    let mut files = std::collections::BTreeMap::new();
    let mut other = 0usize;
    for (name, meta) in listing.as_ref().map(|l| l.0.as_slice()).unwrap_or_default() {
        match name
            .strip_suffix(".zone")
            .filter(|z| crate::dns_host::is_zone(z))
        {
            Some(zone) => {
                files.insert(zone.to_owned(), meta.clone());
            }
            None => other += 1,
        }
    }
    let desired: Option<std::collections::BTreeMap<String, u64>> = saved.map(|s| {
        s.into_iter()
            .filter(|(z, _)| crate::dns_host::is_zone(z))
            .collect()
    });
    let mut names: std::collections::BTreeSet<String> = files.keys().cloned().collect();
    if let Some(d) = &desired {
        names.extend(d.keys().cloned());
    }
    let mut budget = MAX_ZONE_READ_BYTES;
    let mut zones = Vec::new();
    for zone in names.iter().take(MAX_ZONE_ROWS) {
        let entry = files.get(zone);
        let mut file = if listing.is_some() {
            "missing"
        } else {
            "not-read"
        };
        let mut file_serial = None;
        if let Some(meta) = entry {
            file = if !meta.file_type().is_file() {
                "not-regular"
            } else if meta.len() > MAX_ZONE_FILE_BYTES {
                "too-large"
            } else if meta.len() > budget {
                "not-read"
            } else {
                budget -= meta.len();
                match std::fs::read_to_string(zone_dir.join(format!("{zone}.zone"))) {
                    Ok(text) => {
                        file_serial = crate::dns_host::zone_file_serial(&text, zone);
                        if file_serial.is_some() {
                            "parsed"
                        } else {
                            "malformed"
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => "missing",
                    Err(_) => "unreadable",
                }
            };
        }
        zones.push(json!({
            "zone": zone,
            "desired": desired.as_ref().map(|d| d.contains_key(zone)),
            "stateSerial": desired.as_ref().and_then(|d| d.get(zone)),
            "file": file,
            "fileSerial": file_serial,
            "sizeBytes": entry.map(std::fs::Metadata::len),
        }));
    }
    json!({
        "kind": "dns",
        "observedAt": now_iso_millis_utc(),
        "service": service,
        "control": control,
        "zoneDir": zone_dir.display().to_string(),
        "directory": directory,
        "savedState": if desired.is_some() { "read" } else { "unavailable" },
        "otherEntries": other,
        "truncated": listing.as_ref().is_some_and(|l| l.1) || names.len() > MAX_ZONE_ROWS,
        "zones": zones,
    })
}

/// `pdnsutil check-zone` of one zone, read-only.
pub async fn dns_zone_check<R: HostRun>(run: &R, zone: &str) -> Result<Value> {
    if !crate::dns_host::is_zone(zone) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "a valid zone name is required",
        ));
    }
    let out = run.run(argv(&[PDNSUTIL, "check-zone", zone])).await;
    let mut view = crate::dns_host::parse_zone_check(zone, &out);
    view["observedAt"] = json!(now_iso_millis_utc());
    Ok(view)
}

// ---- FTP ------------------------------------------------------------------------------------

/// Each saved pure-ftpd directive against the host file: one file per directive on Debian, the
/// lines of `pure-ftpd.conf` on EL.
pub async fn ftp<R: HostRun>(
    run: &R,
    service: Option<HostServiceStatus>,
    policy: Option<&xpanel_os::ServerFtpSettings>,
    ftp_accounts: Option<usize>,
    single_file: bool,
) -> Value {
    let directives = crate::compiler::pure_ftpd_directives(policy);
    let row = |name: &str, desired: &str, content: Option<Option<String>>| {
        let observed = content.clone().flatten().map(|c| clean(&c, 256));
        let state = match (&content, &observed) {
            (None, _) => "unreadable",
            (_, None) => "missing",
            (_, Some(o)) if o == desired => "match",
            _ => "drift",
        };
        json!({ "name": name, "desired": desired, "observed": observed, "state": state })
    };
    let mut settings = Vec::new();
    if single_file {
        let content = run.read(crate::compiler::PURE_FTPD_CONF_FILE).await;
        let lookup = |key: &str| {
            content.as_deref().and_then(|c| {
                c.lines().find_map(|l| {
                    let (k, v) = l.trim().split_once(char::is_whitespace)?;
                    (k == key).then(|| v.trim().to_owned())
                })
            })
        };
        for key in crate::compiler::PURE_FTPD_CONF_FILE_DIRECTIVES {
            if let Some((_, desired)) = directives.iter().find(|(k, _)| *k == key) {
                // A file that exists but cannot be read was already refused by `read`.
                settings.push(row(key, desired, Some(lookup(key))));
            }
        }
    } else {
        for (key, desired) in &directives {
            let path = format!("{}/{key}", crate::compiler::PURE_FTPD_CONF_DIR);
            settings.push(row(key, desired, Some(run.read(&path).await)));
        }
    }
    json!({
        "kind": "ftp",
        "observedAt": now_iso_millis_utc(),
        "service": service,
        "confDir": if single_file { crate::compiler::PURE_FTPD_CONF_FILE } else { crate::compiler::PURE_FTPD_CONF_DIR },
        "settings": settings,
        "ftpAccounts": ftp_accounts,
    })
}

// ---- OpenLiteSpeed --------------------------------------------------------------------------

/// The OpenLiteSpeed unit and binary as systemd and the filesystem report them.
pub async fn openlitespeed<R: HostRun>(run: &R, binary_present: bool) -> Value {
    let mut unit = None;
    let mut active = None;
    let mut enabled = None;
    for candidate in OLS_UNITS {
        let out = run
            .run(argv(&[
                SYSTEMCTL,
                "show",
                "--no-pager",
                "--property=Id,LoadState,ActiveState,UnitFileState",
                "--",
                candidate,
            ]))
            .await;
        if !out.ok {
            continue;
        }
        let prop = |name: &str| {
            out.stdout
                .lines()
                .find_map(|l| l.strip_prefix(name)?.strip_prefix('='))
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        };
        if prop("LoadState").is_some_and(|l| l != "not-found") {
            unit = Some(prop("Id").unwrap_or_else(|| candidate.to_owned()));
            active = prop("ActiveState");
            enabled = prop("UnitFileState");
            break;
        }
    }
    let installed = binary_present || unit.is_some();
    let state = match active.as_deref() {
        _ if !installed => "not_installed",
        Some("active") => "active",
        Some("failed") => "failed",
        _ => "inactive",
    };
    json!({
        "observedAt": now_iso_millis_utc(),
        "installed": installed,
        "state": state,
        "unit": unit,
        "active": active.as_deref().map(|a| a == "active"),
        "enabled": enabled.as_deref().map(|e| e == "enabled"),
        "binaryPath": format!("{OLS_ROOT}/bin/lshttpd"),
        "configPath": format!("{OLS_ROOT}/conf/httpd_config.conf"),
        "hostConnected": true,
    })
}

pub fn openlitespeed_binary_present() -> bool {
    Path::new(OLS_ROOT).join("bin/lshttpd").is_file()
}

/// `start`, `stop`, `restart`, `enable` or `disable` of the OpenLiteSpeed unit, confirmed by
/// reading systemd's state back.
pub async fn openlitespeed_action<R: HostRun>(
    run: &R,
    binary_present: bool,
    body: &Value,
) -> Result<Value> {
    let action = body
        .as_object()
        .filter(|o| o.len() == 1)
        .and_then(|o| o.get("action"))
        .and_then(Value::as_str)
        .filter(|a| ["start", "stop", "restart", "enable", "disable"].contains(a))
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::Validation,
                "action must be one of start, stop, restart, enable, disable",
            )
        })?;
    let before = openlitespeed(run, binary_present).await;
    let Some(unit) = before["unit"].as_str().map(str::to_owned) else {
        return Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "OpenLiteSpeed is not installed on this host",
            &[("reason", json!("openlitespeed_not_installed"))],
        ));
    };
    let out = run.run(argv(&[SYSTEMCTL, action, "--", &unit])).await;
    if !out.ok {
        return Err(xpanel_err_detail(
            ErrorCode::ServiceUnavailable,
            format!(
                "systemctl {action} failed for {unit}: {}",
                clean(&out.stderr, 200)
            ),
            &[
                ("reason", json!("ols_service_control_failed")),
                ("verificationRequired", json!(true)),
            ],
        ));
    }
    let after = openlitespeed(run, binary_present).await;
    let reached = match action {
        "stop" => after["active"] != json!(true),
        "enable" => after["enabled"] == json!(true),
        "disable" => after["enabled"] == json!(false),
        _ => after["active"] == json!(true),
    };
    if !reached {
        return Err(xpanel_err_detail(
            ErrorCode::ServiceUnavailable,
            format!("OpenLiteSpeed did not reach the expected state after {action}"),
            &[
                ("reason", json!("ols_control_unverified")),
                ("verificationRequired", json!(true)),
            ],
        ));
    }
    Ok(json!({ "action": action, "unit": unit, "service": after }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::executor::CommandResult;
    use std::collections::HashMap;
    use std::sync::Mutex;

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

    #[test]
    fn a_certificate_stays_read_until_another_is_there() {
        let (_, first) = crate::ssl_store::test_pair(&["panel.example.test"]);
        let (_, second) = crate::ssl_store::test_pair(&["mail.example.test"]);
        let mut last = None;
        let mut names = |pem: &str| leaf_after(&mut last, pem.trim()).unwrap().names;
        assert_eq!(names(&first), ["panel.example.test"]);
        assert_eq!(names(&second), ["mail.example.test"]);
        assert_eq!(names(&first), ["panel.example.test"]);
        // The same one is not read again: what is held comes back as it is.
        last.as_mut().unwrap().names = vec!["held".into()];
        assert_eq!(leaf_after(&mut last, first.trim()).unwrap().names, ["held"]);
        assert!(leaf("-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----").is_none());
    }

    #[test]
    fn listeners_name_their_certificate_pair() {
        let conf = "server {\n listen 2083 ssl;\n ssl_certificate /etc/xpanel/management-certificates/aa/fullchain.pem;\n ssl_certificate_key \"/k.pem\";\n location / { proxy_pass x; }\n}\nserver { listen [::]:2087 ssl; }\n";
        assert_eq!(
            listener_tls_paths(conf, 2083),
            vec![(
                Some("/etc/xpanel/management-certificates/aa/fullchain.pem".into()),
                Some("/k.pem".into())
            )]
        );
        assert_eq!(listener_tls_paths(conf, 2087), vec![(None, None)]);
        assert!(listener_tls_paths(conf, 443).is_empty());
    }

    #[test]
    fn the_panel_endpoint_refuses_unexpected_paths_and_reports_missing_files() {
        assert_eq!(panel_endpoint(None, None, 0)["reason"], "config_missing");
        let gen_a = "a".repeat(64);
        let conf = format!(
            "server {{ listen 2083 ssl; ssl_certificate /etc/xpanel/management-certificates/{gen_a}/fullchain.pem; ssl_certificate_key /etc/xpanel/management-certificates/{gen_a}/privkey.pem; }}"
        );
        let out = panel_endpoint(Some(&conf), Some("panel.example.test"), 0);
        assert_eq!(out["state"], "missing");
        assert_eq!(out["reason"], "certificate_missing");
        assert_eq!(out["ports"], json!([2083]));
        assert_eq!(out["keyPresent"], false);
        assert_eq!(out["warnings"], json!(["key-missing"]));
        let other = conf.replacen("/privkey.pem", "/../privkey.pem", 1);
        assert_eq!(
            panel_endpoint(Some(&other), None, 0)["reason"],
            "unexpected_path"
        );
        // The server's own pair stands in while the files of the panel's certificate are lost.
        assert_eq!(lost_certificate_of(""), None);
        let conf = conf.replacen(
            "listen 2083 ssl;",
            "listen 2083 ssl;\n server_name panel.example.test;\n",
            1,
        );
        let folder = format!("/etc/xpanel/management-certificates/{gen_a}");
        for served in [&folder, "/etc/xpanel/ssl/default"] {
            let conf = conf.replace(&folder, served);
            let lost = lost_certificate_of(&conf);
            assert_eq!(lost.as_deref(), Some("panel.example.test"), "{served}");
            assert_ne!(
                panel_endpoint(Some(&conf), None, 0)["reason"],
                "unexpected_path"
            );
        }
        assert!(covers(&["*.example.test".into()], "panel.example.test"));
        assert!(!covers(&["*.example.test".into()], "a.b.example.test"));
    }

    #[tokio::test]
    async fn mail_and_ftp_rows_read_the_certificate_each_service_names() {
        let dir = crate::test_dir::TestDir::new("xpanel-served-certificates");
        let make = |name: &str| {
            let (key, cert) = (
                dir.join(format!("{name}.key")),
                dir.join(format!("{name}.pem")),
            );
            let made = std::process::Command::new("openssl")
                .args(["req", "-x509", "-newkey", "ec", "-pkeyopt"])
                .args(["ec_paramgen_curve:prime256v1", "-nodes", "-days", "90"])
                .args(["-subj", &format!("/CN={name}.example.test")])
                .args([
                    "-addext",
                    &format!("subjectAltName=DNS:{name}.example.test"),
                ])
                .arg("-keyout")
                .arg(&key)
                .arg("-out")
                .arg(&cert)
                .output()
                .unwrap();
            assert!(made.status.success(), "{made:?}");
            cert.to_str().unwrap().to_owned()
        };
        let (mail, ftp) = (make("mail"), make("ftp"));
        // pure-ftpd's file holds the key first.
        let key = std::fs::read_to_string(dir.join("ftp.key")).unwrap();
        let joined = key.clone() + &std::fs::read_to_string(&ftp).unwrap();
        std::fs::write(&ftp, joined).unwrap();
        let fake = Fake::default();
        fake.answer(
            "/usr/sbin/postconf -h smtpd_tls_cert_file",
            ok(&format!("{mail}\n")),
        );
        fake.answer(
            "/usr/sbin/postconf -M",
            ok("smtp inet n - y - - smtpd\n587 inet n - n - - smtpd\n465 inet n - n - - smtpd -o smtpd_tls_cert_file=/nonexistent.pem\n"),
        );
        fake.answer("/usr/bin/doveconf -h protocols", ok("imap lmtp\n"));
        fake.answer("/usr/bin/doveconf -h ssl_cert", ok(&format!("<{mail}\n")));
        let out = certificates(&fake, Some("mail.example.test"), &[], &ftp).await;
        let rows = out["endpoints"].as_array().unwrap();
        let seen: Vec<_> = rows[1..]
            .iter()
            .map(|r| {
                (
                    r["id"].as_str().unwrap(),
                    r["ports"].clone(),
                    r["state"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            seen,
            [
                ("postfix", json!([25, 587]), "observed"),
                ("postfix", json!([465]), "missing"),
                ("dovecot", json!([143, 993]), "observed"),
                ("pure-ftpd", json!([21]), "observed"),
            ]
        );
        assert_eq!(rows[1]["certificate"]["issuer"], "CN=mail.example.test");
        assert_eq!(rows[1]["warnings"], json!(["self-signed"]));
        assert_eq!(
            rows[4]["warnings"],
            json!(["self-signed", "hostname-not-covered"])
        );
        assert!(!out.to_string().contains("PRIVATE KEY"));
        let absent = HostServiceStatus {
            id: "postfix".into(),
            label: "Postfix".into(),
            unit: None,
            state: "not-installed".into(),
            fpm: None,
        };
        let out = certificates(&fake, None, &[absent], &ftp).await;
        assert_eq!(out["endpoints"][1]["state"], "not-installed");
    }

    #[tokio::test]
    async fn dns_rows_compare_zone_files_with_saved_serials() {
        let dir = crate::test_dir::TestDir::new("xpanel-sd");
        std::fs::write(
            dir.join("a.example.test.zone"),
            "@ 3600 IN SOA ns1. host. 2026121601 1 2 3 4\n",
        )
        .unwrap();
        std::fs::write(dir.join("bad.example.test.zone"), "junk\n").unwrap();
        std::fs::write(dir.join("README"), "x").unwrap();
        let fake = Fake::default();
        fake.answer("/usr/bin/pdns_control rping", ok("PONG\n"));
        fake.answer("/usr/bin/pdns_control version", ok("4.9.1\n"));
        let saved = vec![
            ("a.example.test".to_owned(), 2026121601),
            ("c.example.test".to_owned(), 7),
        ];
        let out = dns(&fake, None, Some(saved), &dir).await;
        assert_eq!(
            out["control"],
            json!({ "state": "reachable", "version": "4.9.1" })
        );
        assert_eq!(
            (out["directory"].as_str(), out["otherEntries"].as_u64()),
            (Some("read"), Some(1))
        );
        let zones = out["zones"].as_array().unwrap();
        assert_eq!(zones[0]["file"], "parsed");
        assert_eq!(zones[0]["fileSerial"], 2026121601);
        assert_eq!(zones[0]["stateSerial"], 2026121601);
        assert_eq!(
            (zones[1]["file"].as_str(), zones[1]["desired"].as_bool()),
            (Some("malformed"), Some(false))
        );
        assert_eq!(
            (zones[2]["file"].as_str(), zones[2]["sizeBytes"].clone()),
            (Some("missing"), Value::Null)
        );
    }

    #[tokio::test]
    async fn ftp_rows_compare_each_directive_file() {
        let mut fake = Fake::default();
        fake.files
            .insert("/etc/pure-ftpd/conf/MaxIdleTime".into(), "15\n".into());
        fake.files
            .insert("/etc/pure-ftpd/conf/TLS".into(), "1\n".into());
        let out = ftp(&fake, None, None, Some(3), false).await;
        let rows = out["settings"].as_array().unwrap();
        let row = |n: &str| rows.iter().find(|r| r["name"] == n).unwrap().clone();
        assert_eq!(row("MaxIdleTime")["state"], "match");
        assert_eq!(
            (row("TLS")["state"].as_str(), row("TLS")["desired"].as_str()),
            (Some("drift"), Some("2"))
        );
        assert_eq!(row("AltLog")["state"], "missing");
        assert_eq!(out["ftpAccounts"], 3);
        fake.files.insert(
            "/etc/pure-ftpd/pure-ftpd.conf".into(),
            "# x\nMaxIdleTime 15\nTLS 2\n".into(),
        );
        let out = ftp(&fake, None, None, None, true).await;
        let rows = out["settings"].as_array().unwrap();
        assert_eq!(rows.len(), 15);
        assert!(
            rows.iter()
                .any(|r| r["name"] == "TLS" && r["state"] == "match")
        );
        assert!(out["ftpAccounts"].is_null());
    }

    #[tokio::test]
    async fn openlitespeed_actions_are_confirmed_by_systemd() {
        let fake = Fake::default();
        let show = "/usr/bin/systemctl show --no-pager --property=Id,LoadState,ActiveState,UnitFileState -- lshttpd.service";
        fake.answer(show, ok("Id=lshttpd.service\nLoadState=loaded\nActiveState=inactive\nUnitFileState=enabled\n"));
        fake.answer(
            show,
            ok("Id=lshttpd.service\nLoadState=loaded\nActiveState=active\nUnitFileState=enabled\n"),
        );
        fake.answer("/usr/bin/systemctl start -- lshttpd.service", ok(""));
        let out = openlitespeed_action(&fake, true, &json!({ "action": "start" }))
            .await
            .unwrap();
        assert_eq!(out["service"]["state"], "active");
        assert!(
            fake.calls
                .lock()
                .unwrap()
                .contains(&"/usr/bin/systemctl start -- lshttpd.service".to_owned())
        );
        // Still inactive after a restart: unconfirmed, never success.
        fake.answer(
            show,
            ok("Id=lshttpd.service\nLoadState=loaded\nActiveState=failed\nUnitFileState=enabled\n"),
        );
        fake.answer("/usr/bin/systemctl restart -- lshttpd.service", ok(""));
        let err = openlitespeed_action(&fake, true, &json!({ "action": "restart" }))
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::ServiceUnavailable);
        let none = Fake::default();
        assert_eq!(openlitespeed(&none, false).await["state"], "not_installed");
        let err = openlitespeed_action(&none, false, &json!({ "action": "start" }))
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::PreconditionFailed);
        assert!(
            openlitespeed_action(&none, false, &json!({ "action": "kill" }))
                .await
                .is_err()
        );
    }
}
