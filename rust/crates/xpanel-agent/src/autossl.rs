//! AutoSSL: issues and renews Let's Encrypt certificates for hosted domains.
//!
//! Each certificate is a certbot lineage `xpanel-<certificate id>` kept in a private certbot
//! configuration (never the distro's `/etc/letsencrypt`, so the distro renewal timer does not
//! touch it). HTTP-01 tokens are written into the challenge directory every vhost already serves
//! at `/.well-known/acme-challenge/`. The issued files are copied to `/etc/xpanel/ssl/<id>/`, the
//! certificate record is stored in desired state, and the web server is reconciled.

use std::collections::BTreeSet;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use xpanel_core::{AccountStatus, ErrorCode, Result};
use xpanel_os::web::{XP_ACME_DIR, XP_SSL_DIR, cert_covers};
use xpanel_state::autossl::{
    AUTOSSL_INTERVAL_MS, AUTOSSL_POLICY_FILE, AUTOSSL_RUN_FILE, parse_iso_ms,
};
use xpanel_state::{
    AcmeChallenge, CertificateSource, Domain, DomainPatch, MutationOptions, NewCertificate,
    ServerIpEntry, StateStore, StateStoreConfig, StoredAccount, StoredCertificate,
    atomic_write_json, now_iso_utc, read_json_if_exists,
};

use crate::error::xpanel_err;
use crate::routes::AgentAppState;

const CERTBOT: &str = "/usr/bin/certbot";
const OPENSSL: &str = "/usr/bin/openssl";
const CERTBOT_CONFIG_DIR: &str = "/etc/xpanel/certbot";
const CERTBOT_WORK_DIR: &str = "/var/lib/xpanel/certbot-work";
const CERTBOT_LOGS_DIR: &str = "/var/log/xpanel/certbot";
const CERTBOT_WEBROOT: &str = "/var/lib/xpanel/certbot-webroot";

const DAY_MS: i64 = 86_400_000;

/// Saved AutoSSL policy, with the defaults the xWHM page shows when nothing is saved.
#[derive(Debug, Clone)]
pub struct AutoSslPolicy {
    pub enabled: bool,
    pub renew_days: i64,
    pub excluded_accounts: BTreeSet<String>,
    pub excluded_domains: BTreeSet<String>,
}

impl AutoSslPolicy {
    pub fn from_value(v: Option<&Value>) -> Self {
        let strings = |key: &str| -> BTreeSet<String> {
            v.and_then(|p| p.get(key))
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(|s| s.to_ascii_lowercase())
                        .collect()
                })
                .unwrap_or_default()
        };
        Self {
            enabled: v
                .and_then(|p| p.get("enabled"))
                .and_then(Value::as_bool)
                .unwrap_or(true),
            renew_days: v
                .and_then(|p| p.get("renewDays"))
                .and_then(Value::as_i64)
                .filter(|d| (1..=60).contains(d))
                .unwrap_or(30),
            excluded_accounts: strings("excludedAccounts"),
            excluded_domains: strings("excludedDomains"),
        }
    }
}

/// Why a domain gets no certificate work in this run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Skip(&'static str),
    Issue { reuse_id: Option<String> },
}

/// The domain fields the due-check reads.
pub struct DomainRef<'a> {
    pub name: &'a str,
    pub account_id: &'a str,
    pub suspended: bool,
}

/// Pure due-check: is there a covering certificate that stays valid beyond the renewal window?
pub fn decide(
    domain: &DomainRef<'_>,
    account_active: bool,
    policy: &AutoSslPolicy,
    account_username: &str,
    certs: &[StoredCertificate],
    now_ms: i64,
    files_present: &dyn Fn(&StoredCertificate) -> bool,
) -> Decision {
    if !account_active || domain.suspended {
        return Decision::Skip("suspended");
    }
    if policy
        .excluded_accounts
        .contains(&account_username.to_ascii_lowercase())
        || policy.excluded_accounts.contains(domain.account_id)
        || policy
            .excluded_domains
            .contains(&domain.name.to_ascii_lowercase())
    {
        return Decision::Skip("excluded");
    }
    let covering: Vec<&StoredCertificate> =
        certs.iter().filter(|c| covers(c, domain.name)).collect();
    let threshold = now_ms + policy.renew_days * DAY_MS;
    if covering
        .iter()
        .any(|c| files_present(c) && parse_iso_ms(&c.not_after).is_some_and(|t| t > threshold))
    {
        return Decision::Skip("valid");
    }
    // Renew an AutoSSL lineage in place; never overwrite an uploaded certificate.
    let reuse_id = covering
        .iter()
        .find(|c| c.source == CertificateSource::Acme)
        .map(|c| c.id.clone());
    Decision::Issue { reuse_id }
}

fn covers(c: &StoredCertificate, host: &str) -> bool {
    let probe = xpanel_os::Certificate {
        id: c.id.clone(),
        account_id: None,
        names: c.names.clone(),
        source: xpanel_os::CertificateSource::Acme,
        challenge: None,
        not_after: c.not_after.clone(),
        auto_renew: c.auto_renew,
    };
    cert_covers(&probe, host)
}

/// Converts openssl's `notAfter=Feb  4 10:14:11 2027 GMT` to `2027-02-04T10:14:11.000Z`.
pub fn openssl_date_to_iso(line: &str) -> Option<String> {
    let v = line.split_once('=').map_or(line, |(_, v)| v);
    let parts: Vec<&str> = v.split_whitespace().collect();
    let [mon, day, hms, year, ..] = parts.as_slice() else {
        return None;
    };
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let m = MONTHS.iter().position(|x| x == mon)? + 1;
    let d: u32 = day.parse().ok()?;
    let y: u32 = year.parse().ok()?;
    let mut hms_parts = hms.split(':');
    let (h, mi, s) = (
        hms_parts.next()?.parse::<u32>().ok()?,
        hms_parts.next()?.parse::<u32>().ok()?,
        hms_parts.next()?.parse::<u32>().ok()?,
    );
    Some(format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}.000Z"))
}

fn server_path(root: &Path, rel: &str) -> PathBuf {
    root.join(xpanel_state::paths::SERVER_DIR).join(rel)
}

pub(crate) fn open_store(state: &AgentAppState) -> StateStore {
    StateStore::new(StateStoreConfig {
        root: state.store.root_dir().to_path_buf(),
        state_gid: None,
    })
}

fn read_policy(root: &Path) -> Result<AutoSslPolicy> {
    let raw: Option<Value> = read_json_if_exists(&server_path(root, AUTOSSL_POLICY_FILE))?;
    Ok(AutoSslPolicy::from_value(raw.as_ref()))
}

static RUN_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Claims the single AutoSSL run slot; false when a run is already going.
pub fn try_start_run() -> bool {
    !RUN_ACTIVE.swap(true, std::sync::atomic::Ordering::SeqCst)
}

pub fn finish_run() {
    RUN_ACTIVE.store(false, std::sync::atomic::Ordering::SeqCst);
}

/// True when the scheduled run is due: policy enabled and no full run in the last interval.
pub fn scheduled_run_due(state: &AgentAppState, now_ms: i64) -> Result<bool> {
    let root = state.store.root_dir();
    if !read_policy(root)?.enabled {
        return Ok(false);
    }
    let last = read_json_if_exists::<Value>(&server_path(root, AUTOSSL_RUN_FILE))?.and_then(|r| {
        r.get("finishedAt")
            .and_then(Value::as_str)
            .and_then(parse_iso_ms)
    });
    Ok(last.is_none_or(|t| now_ms - t >= AUTOSSL_INTERVAL_MS))
}

/// Last run summary for the xWHM AutoSSL page.
pub fn read_last_run(state: &AgentAppState) -> Result<Option<Value>> {
    read_json_if_exists(&server_path(state.store.root_dir(), AUTOSSL_RUN_FILE))
}

/// Names to request for a domain: the domain and its `www.` alias, each only when it resolves to
/// an address this domain is served on. A name that does not point here would fail validation.
async fn names_to_request(domain: &Domain, served_ips: &BTreeSet<IpAddr>) -> Vec<String> {
    let mut names = vec![domain.name.clone()];
    if !domain.name.starts_with("www.") {
        names.push(format!("www.{}", domain.name));
    }
    let mut out = Vec::new();
    for name in names {
        let resolved: BTreeSet<IpAddr> = match tokio::net::lookup_host((name.as_str(), 80)).await {
            Ok(it) => it.map(|sa| sa.ip()).collect(),
            Err(_) => BTreeSet::new(),
        };
        if !resolved.is_empty() && resolved.iter().all(|ip| served_ips.contains(ip)) {
            out.push(name);
        }
    }
    out
}

fn ensure_webroot() -> Result<()> {
    let wk = Path::new(CERTBOT_WEBROOT).join(".well-known");
    std::fs::create_dir_all(&wk)
        .and_then(|_| std::fs::create_dir_all(XP_ACME_DIR))
        .and_then(|_| std::fs::create_dir_all(CERTBOT_LOGS_DIR))
        .map_err(|e| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                format!("ACME directories: {e}"),
            )
        })?;
    let link = wk.join("acme-challenge");
    if std::fs::read_link(&link).ok().as_deref() != Some(Path::new(XP_ACME_DIR)) {
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(XP_ACME_DIR, &link).map_err(|e| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                format!("ACME webroot link: {e}"),
            )
        })?;
    }
    Ok(())
}

async fn run_certbot(state: &AgentAppState, lineage: &str, names: &[String]) -> Result<()> {
    let mut argv: Vec<String> = [
        CERTBOT,
        "certonly",
        "--non-interactive",
        "--agree-tos",
        "--register-unsafely-without-email",
        "--webroot",
        "--webroot-path",
        CERTBOT_WEBROOT,
        "--cert-name",
        lineage,
        "--key-type",
        "ecdsa",
        "--force-renewal",
        "--config-dir",
        CERTBOT_CONFIG_DIR,
        "--work-dir",
        CERTBOT_WORK_DIR,
        "--logs-dir",
        CERTBOT_LOGS_DIR,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    for n in names {
        argv.push("-d".to_string());
        argv.push(n.clone());
    }
    let out = state.executor.run_command(&argv).await?;
    if out.ok {
        return Ok(());
    }
    let detail = out
        .stderr
        .lines()
        .chain(out.stdout.lines())
        .filter(|l| l.contains("Detail:") || l.contains("Error") || l.contains("error"))
        .take(3)
        .collect::<Vec<_>>()
        .join(" ");
    Err(xpanel_err(
        ErrorCode::ServiceUnavailable,
        format!("certificate request failed: {}", detail.trim()),
    ))
}

struct InstalledFiles {
    cert_path: String,
    key_path: String,
    not_after: String,
    fingerprint: Option<String>,
}

async fn install_files(state: &AgentAppState, id: &str, lineage: &str) -> Result<InstalledFiles> {
    let live = Path::new(CERTBOT_CONFIG_DIR).join("live").join(lineage);
    let dir = Path::new(XP_SSL_DIR).join(id);
    let io = |e: std::io::Error| {
        xpanel_err(
            ErrorCode::ServiceUnavailable,
            format!("install certificate: {e}"),
        )
    };
    std::fs::create_dir_all(&dir).map_err(io)?;
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).map_err(io)?;
    }
    let cert_path = dir.join("fullchain.pem");
    let key_path = dir.join("privkey.pem");
    for (src, dst) in [("fullchain.pem", &cert_path), ("privkey.pem", &key_path)] {
        // Write beside, then rename, so nginx never reads a half-written pair member.
        let tmp = dst.with_extension("pem.new");
        std::fs::copy(live.join(src), &tmp).map_err(io)?;
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600)).map_err(io)?;
        }
        std::fs::rename(&tmp, dst).map_err(io)?;
    }
    let cert_s = cert_path.to_string_lossy().to_string();
    let out = state
        .executor
        .run_command(&[
            OPENSSL.to_string(),
            "x509".to_string(),
            "-in".to_string(),
            cert_s.clone(),
            "-noout".to_string(),
            "-enddate".to_string(),
            "-fingerprint".to_string(),
            "-sha256".to_string(),
        ])
        .await?;
    let not_after = out
        .stdout
        .lines()
        .find(|l| l.starts_with("notAfter="))
        .and_then(openssl_date_to_iso)
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                "issued certificate has no readable expiry",
            )
        })?;
    let fingerprint = out
        .stdout
        .lines()
        .find_map(|l| l.split_once("Fingerprint="))
        .map(|(_, f)| f.replace(':', "").to_ascii_lowercase());
    Ok(InstalledFiles {
        cert_path: cert_s,
        key_path: key_path.to_string_lossy().to_string(),
        not_after,
        fingerprint,
    })
}

fn files_present(c: &StoredCertificate) -> bool {
    Path::new(&c.cert_path).is_file() && Path::new(&c.key_path).is_file()
}

/// The addresses a domain is reached at: the ones it is bound to (IPv4, IPv6) and, behind 1:1 NAT,
/// their public mappings, which are what its DNS publishes.
fn served_ips(bound: [Option<&str>; 2], pool: &[ServerIpEntry]) -> BTreeSet<IpAddr> {
    bound
        .into_iter()
        .flatten()
        .flat_map(|a| {
            let public = pool
                .iter()
                .find(|ip| ip.address == a)
                .and_then(|ip| ip.public_address.as_deref());
            std::iter::once(a).chain(public)
        })
        .filter_map(|s| s.parse().ok())
        .collect()
}

/// Applies the stored state, then reloads nginx: a renewed certificate keeps its file paths, so
/// the rendered configuration is unchanged and reconcile alone would leave the old one served.
async fn apply_web_config(state: &AgentAppState) -> Value {
    crate::job_progress::phase("reload");
    if let Err(e) = state
        .reconciler
        .reconcile_async(false, "system:autossl", Default::default())
        .await
    {
        return json!({ "state": "failed", "error": e.message });
    }
    let reload = crate::executor::HostAction::Systemd {
        verb: "reload".to_owned(),
        unit: "nginx.service".to_owned(),
    };
    match state.executor.run_action(&reload).await {
        Ok(()) => json!({ "state": "applied" }),
        Err(e) => json!({ "state": "failed", "error": e.message }),
    }
}

/// Requests, installs and records a certificate for one domain. Returns the result row; a
/// domain whose names do not point here comes back `skipped` without contacting the CA.
async fn issue_for(
    state: &AgentAppState,
    store: &StateStore,
    domain: &Domain,
    acc: &StoredAccount,
    reuse_id: Option<String>,
) -> Result<Value> {
    let pool = store.get_ip_pool()?;
    let bound = [
        domain.ipv4.as_deref().or(Some(&acc.ipv4)),
        domain.ipv6.as_deref().or(acc.ipv6.as_deref()),
    ];
    let served = served_ips(bound, &pool);
    crate::job_progress::phase("names");
    let names = names_to_request(domain, &served).await;
    if !names.iter().any(|n| n == &domain.name) {
        return Ok(json!({
            "domain": domain.name,
            "username": acc.username,
            "outcome": "skipped",
            "reason": "dns-not-pointing-here",
        }));
    }
    let id = reuse_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let lineage = format!("xpanel-{id}");
    // certbot places the order, answers the HTTP-01 challenge and waits for the CA in one run.
    crate::job_progress::phase("order");
    run_certbot(state, &lineage, &names).await?;
    crate::job_progress::phase("install");
    let files = install_files(state, &id, &lineage).await?;
    store.upsert_certificate(
        &NewCertificate {
            id: Some(id.clone()),
            account_id: Some(domain.account_id.clone()),
            names: names.clone(),
            source: CertificateSource::Acme,
            challenge: Some(AcmeChallenge::Http01),
            not_before: None,
            not_after: files.not_after.clone(),
            auto_renew: true,
            cert_path: files.cert_path,
            key_path: files.key_path,
            chain_path: None,
            fingerprint_sha256: files.fingerprint,
        },
        &MutationOptions::default(),
    )?;
    if domain.certificate_id.as_deref() != Some(id.as_str()) {
        store.update_domain(
            &domain.id,
            &DomainPatch {
                certificate_id: Some(Some(id.clone())),
                ..DomainPatch::default()
            },
            &MutationOptions::default(),
        )?;
    }
    Ok(json!({
        "domain": domain.name,
        "username": acc.username,
        "outcome": "issued",
        "names": names,
        "certificateId": id,
        "notAfter": files.not_after,
    }))
}

/// The steps of one domain's certificate request (`ssl.issue`), in the order [`issue`] enters them.
pub const ISSUE_STEPS: &[&str] = &["names", "order", "install", "reload"];

/// One domain's certificate request, checked; it holds the AutoSSL slot until [`issue`] ends.
pub struct IssueRequest {
    store: StateStore,
    acc: StoredAccount,
    domain: Domain,
    reuse_id: Option<String>,
}

/// Refuses at once a request for a domain that is not the account's, a wildcard, a suspended
/// account or domain, a certificate that is not an AutoSSL one of the account, or a request while
/// another AutoSSL request runs. `certificate_id` names the AutoSSL certificate to renew in place.
pub fn prepare_issue(
    state: &AgentAppState,
    account_id: &str,
    domain_name: &str,
    certificate_id: Option<&str>,
) -> Result<IssueRequest> {
    let store = open_store(state);
    let acc = store
        .get_account_by_id(account_id)?
        .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "account not found"))?;
    let wanted = domain_name.trim().to_ascii_lowercase();
    let domain = store
        .list_domains(Some(account_id))?
        .into_iter()
        .find(|d| d.name == wanted)
        .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "domain not found on this account"))?;
    if domain.name.starts_with("*.") {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "wildcard names need DNS validation, which AutoSSL does not do",
        ));
    }
    if acc.status != AccountStatus::Active || domain.suspended {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            "the account or domain is suspended",
        ));
    }
    let certs = store.list_certificates(Some(account_id))?;
    let reuse_id = match certificate_id {
        Some(cid) => {
            let cert = certs.iter().find(|c| c.id == cid).ok_or_else(|| {
                xpanel_err(ErrorCode::NotFound, "certificate not found on this account")
            })?;
            if cert.source != CertificateSource::Acme {
                return Err(xpanel_err(
                    ErrorCode::Validation,
                    "only AutoSSL certificates can be renewed here",
                ));
            }
            Some(cert.id.clone())
        }
        None => certs
            .iter()
            .find(|c| c.source == CertificateSource::Acme && covers(c, &domain.name))
            .map(|c| c.id.clone()),
    };
    if !try_start_run() {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            "an AutoSSL run is already in progress",
        ));
    }
    ensure_webroot().inspect_err(|_| finish_run())?;
    Ok(IssueRequest {
        store,
        acc,
        domain,
        reuse_id,
    })
}

/// Issues or renews the certificate of a prepared request now, whatever its expiry, then applies
/// the web configuration. Runs as a job, which it tells each step of [`ISSUE_STEPS`]; one ACME
/// order cannot be stopped halfway.
pub async fn issue(state: &AgentAppState, request: IssueRequest) -> Result<Value> {
    let IssueRequest {
        store,
        acc,
        domain,
        reuse_id,
    } = request;
    crate::job_progress::item(Some(&domain.name));
    let outcome = issue_for(state, &store, &domain, &acc, reuse_id).await;
    finish_run();
    let row = outcome?;
    if row["outcome"] != "issued" {
        return Err(xpanel_err(
            ErrorCode::Validation,
            format!("{} does not resolve to this server", domain.name),
        ));
    }
    let reconcile = apply_web_config(state).await;
    if reconcile["state"] != "applied" {
        return Err(xpanel_err(
            ErrorCode::ServiceUnavailable,
            "the certificate was issued but the web server configuration did not apply",
        ));
    }
    Ok(row)
}

/// Requests, installs and records the certificate of one WHM domain forward. No account or hosted
/// site owns the name, so the record has no account; the name must resolve to the forward's own
/// address. `reuse_id` renews that lineage in place.
async fn issue_forward_cert(
    state: &AgentAppState,
    store: &StateStore,
    forward: &xpanel_state::domain_forwards::DomainForward,
    reuse_id: Option<String>,
) -> Result<Value> {
    let ip: IpAddr = forward
        .ip
        .parse()
        .map_err(|_| xpanel_err(ErrorCode::Validation, "the forward address is invalid"))?;
    let resolved: BTreeSet<IpAddr> =
        match tokio::net::lookup_host((forward.domain.as_str(), 80)).await {
            Ok(it) => it.map(|sa| sa.ip()).collect(),
            Err(_) => BTreeSet::new(),
        };
    if resolved.is_empty() || resolved.iter().any(|r| *r != ip) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            format!("{} does not resolve to {}", forward.domain, forward.ip),
        ));
    }
    let id = reuse_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let lineage = format!("xpanel-{id}");
    let names = vec![forward.domain.clone()];
    crate::job_progress::phase("order");
    run_certbot(state, &lineage, &names).await?;
    crate::job_progress::phase("install");
    let files = install_files(state, &id, &lineage).await?;
    store.upsert_certificate(
        &NewCertificate {
            id: Some(id.clone()),
            account_id: None,
            names: names.clone(),
            source: CertificateSource::Acme,
            challenge: Some(AcmeChallenge::Http01),
            not_before: None,
            not_after: files.not_after.clone(),
            auto_renew: true,
            cert_path: files.cert_path,
            key_path: files.key_path,
            chain_path: None,
            fingerprint_sha256: files.fingerprint.clone(),
        },
        &MutationOptions::default(),
    )?;
    Ok(json!({
        "id": id,
        "names": names,
        "notAfter": files.not_after,
        "fingerprintSha256": files.fingerprint,
    }))
}

/// The certificate of a forward no account owns, by name.
fn forward_certificate<'a>(
    certs: &'a [StoredCertificate],
    domain: &str,
) -> Option<&'a StoredCertificate> {
    certs
        .iter()
        .find(|c| c.account_id.is_none() && c.names.iter().any(|n| n == domain))
}

/// `POST /host/domain-forwards/certificate`: issues or renews the certificate of one saved
/// forward now, then applies the web configuration so its HTTPS server is served.
pub async fn issue_forward(state: &AgentAppState, domain: &str) -> Result<Value> {
    let store = open_store(state);
    let forwards = crate::compiler::read_domain_forwards(Some(state.store.root_dir()))?;
    let forward = forwards
        .iter()
        .find(|f| f.domain == domain)
        .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "no forward exists for that domain"))?;
    let certs = store.list_certificates(None)?;
    let reuse_id = forward_certificate(&certs, domain)
        .filter(|c| c.source == CertificateSource::Acme)
        .map(|c| c.id.clone());
    if !try_start_run() {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            "an AutoSSL run is already in progress",
        ));
    }
    ensure_webroot().inspect_err(|_| finish_run())?;
    let outcome = issue_forward_cert(state, &store, forward, reuse_id).await;
    finish_run();
    let certificate = outcome?;
    if apply_web_config(state).await["state"] != "applied" {
        return Err(xpanel_err(
            ErrorCode::ServiceUnavailable,
            "the certificate was issued but the web server configuration did not apply",
        ));
    }
    Ok(json!({ "certificate": certificate }))
}

/// Runs AutoSSL for one account (by id) or for every account when `account_id` is `None`.
/// `manual` runs even when the scheduled policy is disabled.
pub async fn run(state: &AgentAppState, account_id: Option<&str>, manual: bool) -> Result<Value> {
    let store = open_store(state);
    let root = state.store.root_dir().to_path_buf();
    let policy = read_policy(&root)?;
    let started = now_iso_utc();
    if !policy.enabled && !manual {
        return Ok(json!({ "state": "disabled", "startedAt": started }));
    }
    ensure_webroot()?;
    let now_ms = parse_iso_ms(&started).unwrap_or_default();
    let mut results = Vec::new();
    let mut changed = false;
    let domains = store.live().list_domains(account_id)?;
    let count = domains.len() as u64;
    for (done, domain) in domains.into_iter().enumerate() {
        // A manual run is a job: it shows the domain it checks and how many are left.
        crate::job_progress::units(done as u64, Some(count), "domains");
        crate::job_progress::item(Some(&domain.name));
        if domain.name.starts_with("*.") {
            continue;
        }
        let Some(acc) = store.get_account_by_id(&domain.account_id)? else {
            continue;
        };
        let certs = store.list_certificates(Some(&domain.account_id))?;
        let decision = decide(
            &DomainRef {
                name: &domain.name,
                account_id: &domain.account_id,
                suspended: domain.suspended,
            },
            acc.status == AccountStatus::Active,
            &policy,
            &acc.username,
            &certs,
            now_ms,
            &files_present,
        );
        let reuse_id = match decision {
            Decision::Skip(reason) => {
                results.push(json!({ "domain": domain.name, "username": acc.username, "outcome": "skipped", "reason": reason }));
                continue;
            }
            Decision::Issue { reuse_id } => reuse_id,
        };
        match issue_for(state, &store, &domain, &acc, reuse_id).await {
            Ok(row) => {
                changed |= row["outcome"] == "issued";
                results.push(row);
            }
            Err(e) => results.push(json!({
                "domain": domain.name,
                "username": acc.username,
                "outcome": "failed",
                "error": e.message,
            })),
        }
    }
    // Forward certificates renew with the full run; a forward without one is issued only on request.
    if account_id.is_none() {
        let certs = store.list_certificates(None)?;
        for forward in crate::compiler::read_domain_forwards(Some(&root))? {
            let Some(cert) = forward_certificate(&certs, &forward.domain)
                .filter(|c| c.source == CertificateSource::Acme)
            else {
                continue;
            };
            let due = !files_present(cert)
                || parse_iso_ms(&cert.not_after)
                    .is_none_or(|t| t - now_ms <= policy.renew_days * DAY_MS);
            if !due {
                continue;
            }
            match issue_forward_cert(state, &store, &forward, Some(cert.id.clone())).await {
                Ok(c) => {
                    changed = true;
                    results.push(json!({ "domain": forward.domain, "username": null, "outcome": "issued", "names": c["names"], "certificateId": c["id"], "notAfter": c["notAfter"] }));
                }
                Err(e) => results.push(json!({ "domain": forward.domain, "username": null, "outcome": "failed", "error": e.message })),
            }
        }
    }
    let reconcile = if changed {
        apply_web_config(state).await
    } else {
        json!({ "state": "not-needed" })
    };
    let record = json!({
        "startedAt": started,
        "finishedAt": now_iso_utc(),
        "scope": account_id,
        "manual": manual,
        "results": results,
        "reconcile": reconcile,
    });
    if account_id.is_none() {
        let path: PathBuf = server_path(&root, AUTOSSL_RUN_FILE);
        atomic_write_json(&path, &record, 0o640, None)?;
    }
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn domain(name: &str) -> DomainRef<'_> {
        DomainRef {
            name,
            account_id: "a1",
            suspended: false,
        }
    }

    fn cert(
        id: &str,
        names: &[&str],
        not_after: &str,
        source: CertificateSource,
    ) -> StoredCertificate {
        StoredCertificate {
            id: id.into(),
            account_id: Some("a1".into()),
            names: names.iter().map(|s| s.to_string()).collect(),
            source,
            challenge: None,
            not_before: None,
            not_after: not_after.into(),
            auto_renew: true,
            cert_path: "/x".into(),
            key_path: "/y".into(),
            chain_path: None,
            fingerprint_sha256: None,
            last_error: None,
            renewed_at: None,
        }
    }

    #[test]
    fn a_domain_behind_nat_is_served_on_its_public_address_too() {
        let entry = |address: &str, public: Option<&str>| -> ServerIpEntry {
            serde_json::from_value(json!({
                "id": "11111111-1111-4111-8111-111111111111", "address": address, "version": 4,
                "prefixLength": 24, "interfaceName": "eth0", "role": "shared", "ownerKind": "root",
                "ownerId": null, "ptrHostname": null, "isPrimary": true, "notes": "",
                "publicAddress": public
            }))
            .unwrap()
        };
        let pool = [
            entry("10.0.0.5", Some("203.0.113.5")),
            entry("10.0.0.6", None),
        ];
        let ips = |v: &[&str]| {
            v.iter()
                .map(|s| s.parse().unwrap())
                .collect::<BTreeSet<IpAddr>>()
        };
        assert_eq!(
            served_ips([Some("10.0.0.5"), None], &pool),
            ips(&["10.0.0.5", "203.0.113.5"])
        );
        assert_eq!(
            served_ips([Some("10.0.0.6"), None], &pool),
            ips(&["10.0.0.6"])
        );
        assert_eq!(
            served_ips([Some("198.51.100.7"), Some("2001:db8::7")], &pool),
            ips(&["198.51.100.7", "2001:db8::7"])
        );
    }

    #[test]
    fn openssl_dates_convert_to_iso() {
        assert_eq!(
            openssl_date_to_iso("notAfter=Feb  4 10:14:11 2027 GMT").as_deref(),
            Some("2027-02-04T10:14:11.000Z")
        );
        assert_eq!(openssl_date_to_iso("notAfter=garbage"), None);
    }

    #[test]
    fn due_check_follows_renewal_window_and_policy() {
        let p = AutoSslPolicy::from_value(None);
        let now = parse_iso_ms("2027-01-01T00:00:00Z").unwrap();
        let yes = |_: &StoredCertificate| true;
        let no = |_: &StoredCertificate| false;
        let d = domain("s1.example.test");
        let far = cert(
            "c1",
            &["s1.example.test"],
            "2027-03-01T00:00:00.000Z",
            CertificateSource::Acme,
        );
        let near = cert(
            "c1",
            &["s1.example.test"],
            "2027-01-20T00:00:00.000Z",
            CertificateSource::Acme,
        );
        let upload = cert(
            "u1",
            &["s1.example.test"],
            "2027-01-20T00:00:00.000Z",
            CertificateSource::Upload,
        );

        assert_eq!(
            decide(&d, true, &p, "u", std::slice::from_ref(&far), now, &yes),
            Decision::Skip("valid")
        );
        // Missing files make a far-off expiry worthless.
        assert_eq!(
            decide(&d, true, &p, "u", &[far], now, &no),
            Decision::Issue {
                reuse_id: Some("c1".into())
            }
        );
        assert_eq!(
            decide(&d, true, &p, "u", &[near], now, &yes),
            Decision::Issue {
                reuse_id: Some("c1".into())
            }
        );
        // An expiring upload is replaced by a new lineage, never overwritten.
        assert_eq!(
            decide(&d, true, &p, "u", &[upload], now, &yes),
            Decision::Issue { reuse_id: None }
        );
        // One carried from an old server after its end is renewed at the next run, whatever the
        // window.
        for renew_days in [1, 30] {
            let p = AutoSslPolicy {
                renew_days,
                ..p.clone()
            };
            let carried = cert(
                "u2",
                &["s1.example.test"],
                "2026-12-31T00:00:00.000Z",
                CertificateSource::Upload,
            );
            assert_eq!(
                decide(&d, true, &p, "u", &[carried], now, &yes),
                Decision::Issue { reuse_id: None }
            );
        }
        assert_eq!(
            decide(&d, false, &p, "u", &[], now, &yes),
            Decision::Skip("suspended")
        );

        let excl =
            AutoSslPolicy::from_value(Some(&json!({ "excludedDomains": ["S1.example.test"] })));
        assert_eq!(
            decide(&d, true, &excl, "u", &[], now, &yes),
            Decision::Skip("excluded")
        );
        let excl_acc = AutoSslPolicy::from_value(Some(&json!({ "excludedAccounts": ["u"] })));
        assert_eq!(
            decide(&d, true, &excl_acc, "u", &[], now, &yes),
            Decision::Skip("excluded")
        );
    }

    #[test]
    fn wildcard_certificate_covers_subdomain() {
        let p = AutoSslPolicy::from_value(None);
        let now = parse_iso_ms("2027-01-01T00:00:00Z").unwrap();
        let wild = cert(
            "w",
            &["*.example.test"],
            "2027-06-01T00:00:00.000Z",
            CertificateSource::Upload,
        );
        assert_eq!(
            decide(
                &domain("shop.example.test"),
                true,
                &p,
                "u",
                &[wild],
                now,
                &|_| true
            ),
            Decision::Skip("valid")
        );
    }
}
