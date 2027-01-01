//! AutoSSL: issues and renews Let's Encrypt certificates for hosted domains.
//!
//! Orders go through `xpanel-acme`. HTTP-01 tokens are written into the challenge directory every
//! vhost already serves at `/.well-known/acme-challenge/`; a wildcard is proved with a DNS record
//! (`acme_dns`). The issued pair replaces the one in `/etc/xpanel/ssl/<id>/` only once it is
//! complete, the certificate record is stored in desired state, and the web server is reconciled.

use std::collections::BTreeSet;
use std::net::IpAddr;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use xpanel_acme::{AUTHORITY_HOST, Engine, Request, WebRoot};
use xpanel_core::{AccountStatus, ErrorCode, Result, XpanelError};
use xpanel_os::mail_domains::{MailDomains, policy_host};
use xpanel_os::web::{
    DEFAULT_TLS_CERT, DEFAULT_TLS_KEY, XP_ACME_DIR, XP_SSL_DIR, cert_covers, pair_intact,
};
use xpanel_state::autossl::{
    AUTOSSL_INTERVAL_MS, AUTOSSL_POLICY_FILE, AUTOSSL_RUN_FILE, AutoSslReason, next_run_ms,
    parse_iso_ms,
};
use xpanel_state::paths::AccountSetting;
use xpanel_state::{
    AcmeChallenge, CertificateSource, Domain, DomainPatch, MutationOptions, NewCertificate,
    ServerIpEntry, StateStore, StateStoreConfig, StoredAccount, StoredCertificate,
    atomic_write_json, now_iso_utc, read_json_if_exists,
};

use crate::acme_dns::{self, Zone, ZoneProofs};
use crate::error::xpanel_err;
use crate::executor::LinuxHostExecutor;
use crate::routes::AgentAppState;

const OPENSSL: &str = "/usr/bin/openssl";
/// The account the certificates of sites are ordered with.
const ACME_STORE: &str = "/etc/xpanel/acme/sites";
/// Where releases up to 0.1.284 kept it.
const CERTBOT_STORE: &str = "/etc/xpanel/certbot";

/// Makes the server's own certificate again when it is lost or damaged, self-signed as `install.sh` makes it:
/// nginx starts with no site at all while a file that its settings name is missing.
pub async fn ensure_default_certificate(executor: &LinuxHostExecutor) -> Result<()> {
    if !Path::new("/etc/xpanel").is_dir() || pair_intact(DEFAULT_TLS_CERT, DEFAULT_TLS_KEY) {
        return Ok(());
    }
    let folder = DEFAULT_TLS_KEY.trim_end_matches("/privkey.pem");
    for path in [XP_SSL_DIR, folder] {
        executor
            .run_action(&crate::executor::HostAction::EnsureDir {
                path: path.to_owned(),
                mode: 0o755,
                owner: "root".to_owned(),
                group: "root".to_owned(),
            })
            .await?;
    }
    let made = executor.run_command(&default_certificate_argv()).await?;
    if !made.ok {
        return Err(xpanel_err(
            ErrorCode::ServiceUnavailable,
            format!(
                "the server's own certificate could not be made: {}",
                made.stderr.trim()
            ),
        ));
    }
    for (path, mode) in [(DEFAULT_TLS_KEY, "0600"), (DEFAULT_TLS_CERT, "0644")] {
        let argv = ["/usr/bin/chmod", mode, "--", path].map(str::to_owned);
        executor.run_command(&argv).await?;
    }
    tracing::warn!("the server's own certificate was missing or damaged and is made again");
    Ok(())
}

fn default_certificate_argv() -> Vec<String> {
    [
        OPENSSL,
        "req",
        "-x509",
        "-newkey",
        "ec",
        "-pkeyopt",
        "ec_paramgen_curve:prime256v1",
        "-nodes",
        "-days",
        "3650",
        "-subj",
        "/CN=xpanel-default",
        "-keyout",
        DEFAULT_TLS_KEY,
        "-out",
        DEFAULT_TLS_CERT,
    ]
    .map(str::to_owned)
    .to_vec()
}

/// How long one question may take whether requests for a name arrive here.
const PROOF_SECS: u64 = 5;
/// How many new certificates wait for one reload of the web server, and how long the first of
/// them waits when the authority answers slowly.
const APPLY_EVERY: usize = 25;
const APPLY_WITHIN: Duration = Duration::from_secs(120);

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;
/// A wildcard certificate that cannot be renewed as one stays until this long before its end; then
/// the domain gets one for its own names.
const WILDCARD_KEPT_MS: i64 = 10 * DAY_MS;

/// Saved AutoSSL policy, with the defaults the xWHM page shows when nothing is saved.
#[derive(Debug, Clone)]
pub struct AutoSslPolicy {
    pub enabled: bool,
    pub renew_days: i64,
    /// Whether an uploaded certificate is replaced when it is due.
    pub replace_uploads: bool,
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
            replace_uploads: v.is_none_or(|p| p["replaceInvalid"] != false),
            excluded_accounts: strings("excludedAccounts"),
            excluded_domains: strings("excludedDomains"),
        }
    }
}

/// Why a domain gets no certificate work in this run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Skip(AutoSslReason),
    Issue { reuse_id: Option<String> },
}

/// The domain fields the due-check reads.
pub struct DomainRef<'a> {
    pub name: &'a str,
    pub account_id: &'a str,
    pub suspended: bool,
    /// The certificate it is served with, where one is chosen.
    pub certificate_id: Option<&'a str>,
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
        return Decision::Skip(AutoSslReason::Suspended);
    }
    if policy
        .excluded_accounts
        .contains(&account_username.to_ascii_lowercase())
        || policy.excluded_accounts.contains(domain.account_id)
        || policy
            .excluded_domains
            .contains(&domain.name.to_ascii_lowercase())
    {
        return Decision::Skip(AutoSslReason::Excluded);
    }
    let covering: Vec<&StoredCertificate> =
        certs.iter().filter(|c| covers(c, domain.name)).collect();
    // A good wildcard does not renew the certificate that the domain is served with.
    let own = covering
        .iter()
        .find(|c| domain.certificate_id == Some(c.id.as_str()));
    if own
        .map_or(&covering[..], std::slice::from_ref)
        .iter()
        .any(|c| files_present(c) && !renewal_due(c, policy, now_ms))
    {
        return Decision::Skip(AutoSslReason::Valid);
    }
    if !policy.replace_uploads
        && covering
            .iter()
            .any(|c| c.source == CertificateSource::Upload && files_present(c))
    {
        return Decision::Skip(AutoSslReason::UploadKept);
    }
    // Renew an AutoSSL certificate in place; never overwrite an uploaded one, nor the wildcard of
    // the domain above.
    let reuse_id = covering
        .iter()
        .find(|c| c.source == CertificateSource::Acme && is_of(c, domain.name))
        .map(|c| c.id.clone());
    Decision::Issue { reuse_id }
}

/// Whether the end of a certificate is within the renewal window. The window never takes more than
/// two thirds of its lifetime: a short one would be ordered anew at every run.
fn renewal_due(c: &StoredCertificate, policy: &AutoSslPolicy, now_ms: i64) -> bool {
    let Some(end) = parse_iso_ms(&c.not_after) else {
        return true;
    };
    let start = c.not_before.as_deref().and_then(parse_iso_ms);
    let window = policy.renew_days * DAY_MS;
    end - now_ms <= start.map_or(window, |start| window.min((end - start) * 2 / 3))
}

/// Whether the certificate was made for this domain, not only covers it with a wildcard.
fn is_of(c: &StoredCertificate, domain: &str) -> bool {
    c.names.iter().any(|n| n == domain)
}

fn wildcard_of(domain: &str) -> String {
    format!("*.{domain}")
}

fn has_wildcard(c: &StoredCertificate, domain: &str) -> bool {
    c.names.contains(&wildcard_of(domain))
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

/// True when the scheduled run is due: policy enabled and the time after the last full run came.
pub fn scheduled_run_due(state: &AgentAppState, now_ms: i64) -> Result<bool> {
    let root = state.store.root_dir();
    if !read_policy(root)?.enabled {
        return Ok(false);
    }
    let last = read_json_if_exists::<Value>(&server_path(root, AUTOSSL_RUN_FILE))?;
    let next = last.as_ref().and_then(next_run_ms);
    // A run that ended after now ran while the clock was ahead: nothing waits for it.
    Ok(next.is_none_or(|t| now_ms >= t || t - now_ms > AUTOSSL_INTERVAL_MS))
}

/// Last run summary for the xWHM AutoSSL page.
pub fn read_last_run(state: &AgentAppState) -> Result<Option<Value>> {
    read_json_if_exists(&server_path(state.store.root_dir(), AUTOSSL_RUN_FILE))
}

/// What the name servers say of a name now.
enum Lookup {
    /// Its addresses; none when the name does not exist.
    Addresses(BTreeSet<IpAddr>),
    /// The name servers of its domain, or the resolver of this server, do not answer.
    NoAnswer,
}

/// What a request for a certificate needs beside the stored state.
trait CertificateHost: Sync {
    fn lookup(&self, name: &str) -> impl Future<Output = Lookup> + Send;
    /// Whether another server at this address, such as a proxy, sends what it is asked for the
    /// name on to this one.
    fn passes_on(&self, name: &str, address: IpAddr) -> impl Future<Output = bool> + Send;
    /// The zone whose records can prove a wildcard of the domain.
    fn zone(&self, domain: &Domain) -> impl Future<Output = Result<Zone>> + Send;
    /// One order at the authority, proved over HTTP or, for a wildcard, in the zone of its domain.
    fn order(
        &self,
        names: &[String],
        zone: Option<(&Domain, Zone)>,
    ) -> impl Future<Output = std::result::Result<Issued, xpanel_acme::Error>> + Send;
    fn install(
        &self,
        id: &str,
        issued: &Issued,
    ) -> impl Future<Output = Result<InstalledFiles>> + Send;
    /// Serves the installed certificates.
    fn apply(&self) -> impl Future<Output = Value> + Send;
}

impl CertificateHost for AgentAppState {
    async fn lookup(&self, name: &str) -> Lookup {
        match tokio::net::lookup_host((name, 80)).await {
            Ok(found) => Lookup::Addresses(found.map(|sa| sa.ip()).collect()),
            // The C library's words for EAI_AGAIN; the error carries no code.
            Err(e) if e.to_string().contains("Temporary failure") => Lookup::NoAnswer,
            Err(_) => Lookup::Addresses(BTreeSet::new()),
        }
    }

    async fn passes_on(&self, name: &str, address: IpAddr) -> bool {
        // The name is a customer's: it must not lead a request of this server into its own network.
        if !xpanel_os::validate::is_public_address(&address) {
            return false;
        }
        let (file, word) = (random_word(), random_word());
        let path = Path::new(XP_ACME_DIR).join(&file);
        // nginx reads it as its own user.
        let written = std::fs::write(&path, &word)
            .and_then(|()| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)));
        let answer = match written {
            Ok(()) => {
                LinuxHostExecutor::with_limits((PROOF_SECS + 5) * 1000, 4096)
                    .run_command(&proof_argv(name, address, &file))
                    .await
            }
            Err(e) => Err(xpanel_err(ErrorCode::ServiceUnavailable, e.to_string())),
        };
        let _ = std::fs::remove_file(&path);
        match answer {
            Ok(answer) => answer.ok && answer.stdout == word,
            Err(e) => {
                tracing::warn!(%name, error = %e.message, "not known whether requests for the name arrive here");
                false
            }
        }
    }

    async fn zone(&self, domain: &Domain) -> Result<Zone> {
        acme_dns::find_zone(self, domain).await
    }

    async fn order(
        &self,
        names: &[String],
        zone: Option<(&Domain, Zone)>,
    ) -> std::result::Result<Issued, xpanel_acme::Error> {
        let engine = Engine::new(ACME_STORE, CERTBOT_STORE);
        let key = xpanel_acme::new_key()?;
        let request = Request {
            names,
            key_pem: &key,
            profile: None,
        };
        let chain = match zone {
            Some((domain, zone)) => {
                let mut records = ZoneProofs::new(self, zone, domain);
                engine.order(&request, &mut records).await?
            }
            None => {
                engine
                    .order(&request, &mut WebRoot::new(XP_ACME_DIR))
                    .await?
            }
        };
        Ok(Issued { chain, key })
    }

    async fn install(&self, id: &str, issued: &Issued) -> Result<InstalledFiles> {
        install_files(self, id, issued).await
    }

    async fn apply(&self) -> Value {
        apply_web_config(self).await
    }
}

fn random_word() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// Asks the server at `address`, and no other, for a file of the challenge folder as the authority
/// does: over plain HTTP, and over HTTPS where the name itself redirects there.
fn proof_argv(name: &str, address: IpAddr, file: &str) -> Vec<String> {
    let address = match address {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => format!("[{v6}]"),
    };
    let mut argv = [
        crate::transfer_source::CURL,
        "-q",
        "--silent",
        "--fail",
        "--insecure",
        "--location",
        "--max-redirs",
        "2",
        "--proto",
        "=http,https",
        "--noproxy",
        "*",
        "--max-filesize",
        "64",
        "--max-time",
    ]
    .map(str::to_owned)
    .to_vec();
    argv.push(PROOF_SECS.to_string());
    for port in [80, 443] {
        argv.push("--connect-to".to_owned());
        argv.push(format!("{name}:{port}:{address}:{port}"));
    }
    // A redirect to another name or port ends at a closed port of this server.
    argv.extend(["--connect-to", "::127.0.0.1:1", "--"].map(str::to_owned));
    argv.push(format!("http://{name}/.well-known/acme-challenge/{file}"));
    argv
}

/// Why a request brought no certificate.
enum Refused {
    /// The host could not do its part for this name; the next one is asked for.
    Name(XpanelError),
    /// The authority refused this name, in its own words.
    Order(String),
    /// The authority did not finish in time.
    Timeout,
    /// The authority takes no requests from this server until this time (epoch milliseconds).
    Authority(i64),
    /// The resolver of this server does not answer, for any name.
    Resolver,
}

impl From<XpanelError> for Refused {
    fn from(e: XpanelError) -> Self {
        Self::Name(e)
    }
}

impl From<xpanel_acme::Error> for Refused {
    fn from(e: xpanel_acme::Error) -> Self {
        match e {
            xpanel_acme::Error::Authority(said) => match authority_resumes(&said, now_ms()) {
                Some(until) => Self::Authority(until),
                None => Self::Order(said),
            },
            xpanel_acme::Error::Timeout => Self::Timeout,
            xpanel_acme::Error::Host(said) => {
                Self::Name(xpanel_err(ErrorCode::ServiceUnavailable, said))
            }
        }
    }
}

impl Refused {
    fn reason(&self) -> AutoSslReason {
        match self {
            Self::Name(_) => AutoSslReason::Failed,
            Self::Order(_) => AutoSslReason::RequestRefused,
            Self::Timeout => AutoSslReason::RequestTimeout,
            Self::Authority(_) => AutoSslReason::RateLimited,
            Self::Resolver => AutoSslReason::ResolverSilent,
        }
    }

    /// When AutoSSL goes on, where no other name can get a certificate now.
    fn stops_until(&self) -> Option<i64> {
        match self {
            Self::Authority(until) => Some(*until),
            Self::Resolver => Some(now_ms() + HOUR_MS),
            _ => None,
        }
    }

    /// What was said, without the words around it.
    fn detail(self) -> String {
        match self {
            Self::Order(said) => said,
            other => other.into_error().message,
        }
    }

    fn into_error(self) -> XpanelError {
        match self {
            Self::Name(e) => e,
            Self::Order(said) => xpanel_err(
                ErrorCode::ServiceUnavailable,
                format!("certificate request failed: {said}"),
            ),
            Self::Timeout => xpanel_err(
                ErrorCode::ServiceUnavailable,
                "the certificate authority did not finish the request in 5 minutes; request the certificate again, or leave it to the next AutoSSL run",
            ),
            Self::Authority(until) => {
                let time = iso_of(until);
                xpanel_err(
                    ErrorCode::ServiceUnavailable,
                    format!(
                        "the certificate authority takes no more requests from this server until {time}; request the certificate again then"
                    ),
                )
            }
            Self::Resolver => xpanel_err(
                ErrorCode::ServiceUnavailable,
                "the DNS resolver of this server does not answer; correct it on the Networking page of xWHM, then request the certificate again",
            ),
        }
    }
}

fn now_ms() -> i64 {
    parse_iso_ms(&now_iso_utc()).unwrap_or_default()
}

fn iso_of(ms: i64) -> String {
    time::OffsetDateTime::from_unix_timestamp(ms / 1000)
        .map(xpanel_state::format_iso_utc)
        .unwrap_or_default()
}

/// When the authority takes requests from this server again, if what it `said` is a limit of the
/// server. A limit of one name or one set of names leaves the others free. An hour at least:
/// the allowance comes back a request at a time, and a run is worth more than one.
fn authority_resumes(said: &str, now_ms: i64) -> Option<i64> {
    let line = said.lines().find(|l| {
        [
            "too many new orders",
            "too many new registrations",
            "Service busy",
        ]
        .iter()
        .any(|limit| l.contains(limit))
    })?;
    let at = line
        .split_once("retry after ")
        .and_then(|(_, at)| at.get(..19))
        .and_then(|at| parse_iso_ms(&format!("{}Z", at.replace(' ', "T"))));
    Some(at.unwrap_or(now_ms).max(now_ms + HOUR_MS))
}

/// The addresses of a name. A lookup that finds none is the name's own fault while the
/// authority's name, which always has addresses, is found: with `myhostname` in
/// `/etc/nsswitch.conf` a silent resolver answers like one that knows no such name.
async fn addresses(
    host: &impl CertificateHost,
    name: &str,
) -> std::result::Result<Option<BTreeSet<IpAddr>>, Refused> {
    let found = match host.lookup(name).await {
        Lookup::Addresses(found) if !found.is_empty() => return Ok(Some(found)),
        Lookup::Addresses(none) => Some(none),
        _ => None,
    };
    match host.lookup(AUTHORITY_HOST).await {
        Lookup::Addresses(known) if !known.is_empty() => Ok(found),
        _ => Err(Refused::Resolver),
    }
}

/// Whether requests for a name arrive here, as those of the authority must: each of its addresses
/// is one it is served on, or the first other one passes them on.
async fn arrives_here(
    host: &impl CertificateHost,
    name: &str,
    found: &BTreeSet<IpAddr>,
    served_ips: &BTreeSet<IpAddr>,
) -> bool {
    match found.difference(served_ips).next() {
        Some(other) => host.passes_on(name, *other).await,
        None => !found.is_empty(),
    }
}

/// The names of one request.
enum Names {
    /// Those whose requests arrive here, and the `www.` alias when it is left out although visitors
    /// may use it: it leads elsewhere, or its name servers are silent.
    Request {
        names: Vec<String>,
        left_out: Vec<String>,
        /// Those of `names` that serve mail: the one mail programs are given, and the one that
        /// serves the policy for incoming mail.
        mail: Vec<String>,
    },
    /// The domain itself is not reached here, so the authority would refuse it.
    Skip(AutoSslReason, BTreeSet<IpAddr>),
}

async fn names_to_request(
    host: &impl CertificateHost,
    domain: &Domain,
    for_mail: Vec<String>,
    served_ips: &BTreeSet<IpAddr>,
) -> std::result::Result<Names, Refused> {
    match addresses(host, &domain.name).await? {
        None => return Ok(Names::Skip(AutoSslReason::DnsNoAnswer, BTreeSet::new())),
        Some(found) if found.is_empty() => {
            return Ok(Names::Skip(AutoSslReason::DnsNoAddress, found));
        }
        Some(found) if !arrives_here(host, &domain.name, &found, served_ips).await => {
            return Ok(Names::Skip(AutoSslReason::DnsNotPointingHere, found));
        }
        Some(_) => {}
    }
    let mut names = vec![domain.name.clone()];
    let mut left_out = Vec::new();
    if !domain.name.starts_with("www.") {
        let www = format!("www.{}", domain.name);
        match addresses(host, &www).await? {
            Some(found) if found.is_empty() => {}
            Some(found) if arrives_here(host, &www, &found, served_ips).await => names.push(www),
            _ => left_out.push(www),
        }
    }
    // One that points elsewhere is another mail server's: nothing is missing here. A proxy in front
    // of sites passes no mail on.
    let here = |f: BTreeSet<IpAddr>| !f.is_empty() && f.is_subset(served_ips);
    let mut mail = Vec::new();
    for name in for_mail {
        if addresses(host, &name).await?.is_some_and(here) {
            mail.push(name);
        }
    }
    names.extend(mail.clone());
    Ok(Names::Request {
        names,
        left_out,
        mail,
    })
}

/// `mail.<domain>`, the name mail programs are given, when the domain has mailboxes, and
/// `mta-sts.<domain>` while it publishes a policy for incoming mail. Without one that is a site of
/// its own, which has a certificate of its own.
fn mail_hosts(store: &StateStore, domain: &Domain) -> Result<Vec<String>> {
    let users = store.list_service_users(Some(&domain.account_id))?;
    let has_mailboxes = users.iter().any(|user| {
        let at = user.login.split_once('@');
        user.services.email && at.is_some_and(|(_, d)| d.eq_ignore_ascii_case(&domain.name))
    });
    let saved: Option<MailDomains> =
        store.read_account_setting(&domain.account_id, AccountSetting::MailDomains)?;
    let has_policy = saved.is_some_and(|s| {
        let set = s.domains.get(&domain.name.to_ascii_lowercase());
        set.is_some_and(|d| d.tls.is_some())
    });
    let mut names = Vec::new();
    names.extend(has_mailboxes.then(|| format!("mail.{}", domain.name)));
    names.extend(has_policy.then(|| policy_host(&domain.name)));
    let mut out = Vec::new();
    for name in names {
        let valid = xpanel_core::validation::validate_domain_name(&name).is_ok();
        if valid && store.get_domain(&name)?.is_none() {
            out.push(name);
        }
    }
    Ok(out)
}

/// The AutoSSL certificate of a domain that lacks a name it should hold: the one for mail, or the
/// wildcard of a domain that serves every subdomain. A domain with an uploaded certificate has
/// none: a new one in its place would take the uploaded one away.
fn incomplete(
    store: &StateStore,
    domain: &Domain,
    certs: &[StoredCertificate],
) -> Result<Option<String>> {
    let own = [
        domain.name.clone(),
        format!("www.{}", domain.name),
        format!("mail.{}", domain.name),
        policy_host(&domain.name),
        wildcard_of(&domain.name),
    ];
    let mut covering = certs.iter().filter(|c| covers(c, &domain.name));
    // One with names of other sites too would lose them.
    let first = covering
        .clone()
        .next()
        .filter(|c| c.names.iter().all(|n| own.contains(n)));
    let Some(first) = first else {
        return Ok(None);
    };
    if covering.any(|c| c.source != CertificateSource::Acme) {
        return Ok(None);
    }
    let lacks = (domain.wildcard && !has_wildcard(first, &domain.name))
        || (mail_hosts(store, domain)?.iter()).any(|name| !certs.iter().any(|c| covers(c, name)));
    Ok(lacks.then(|| first.id.clone()))
}

/// A new key and the chain the authority issued for it.
struct Issued {
    chain: String,
    key: String,
}

struct InstalledFiles {
    cert_path: String,
    key_path: String,
    not_before: Option<String>,
    not_after: String,
    fingerprint: Option<String>,
}

async fn install_files(state: &AgentAppState, id: &str, issued: &Issued) -> Result<InstalledFiles> {
    let dir = Path::new(XP_SSL_DIR).join(id);
    let io = |e: std::io::Error| {
        xpanel_err(
            ErrorCode::ServiceUnavailable,
            format!("install certificate: {e}"),
        )
    };
    std::fs::create_dir_all(&dir).map_err(io)?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).map_err(io)?;
    let cert_path = dir.join("fullchain.pem");
    let key_path = dir.join("privkey.pem");
    let beside = |file: &Path| file.with_extension("pem.new");
    let pair = [(&key_path, &issued.key), (&cert_path, &issued.chain)];
    // Both are complete beside the old pair before either takes its place.
    for (file, text) in pair {
        let mut new = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(beside(file))
            .map_err(io)?;
        std::io::Write::write_all(&mut new, text.as_bytes())
            .and_then(|()| new.sync_all())
            .map_err(io)?;
    }
    if !pair_intact(
        &beside(&cert_path).to_string_lossy(),
        &beside(&key_path).to_string_lossy(),
    ) {
        return Err(xpanel_err(
            ErrorCode::ServiceUnavailable,
            "the certificate authority sent no readable certificate; the one in place stays",
        ));
    }
    for (file, _) in pair {
        std::fs::rename(beside(file), file).map_err(io)?;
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
            "-dates".to_string(),
            "-fingerprint".to_string(),
            "-sha256".to_string(),
        ])
        .await?;
    let date = |name: &str| {
        let mut lines = out.stdout.lines();
        lines
            .find(|l| l.starts_with(name))
            .and_then(openssl_date_to_iso)
    };
    let not_after = date("notAfter=").ok_or_else(|| {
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
        not_before: date("notBefore="),
        not_after,
        fingerprint,
    })
}

/// Whether the files of the saved certificate `id` are on this server and whole.
pub(crate) fn pair_on_disk(id: &str) -> bool {
    xpanel_os::web::cert_paths(id).is_ok_and(|(cert, key)| pair_intact(&cert, &key))
}

fn files_present(c: &StoredCertificate) -> bool {
    pair_intact(&c.cert_path, &c.key_path)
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

/// The addresses the DNS of a domain must name: where it is bound, as the internet sees it.
fn public_ips<'a>(bound: [Option<&'a str>; 2], pool: &'a [ServerIpEntry]) -> Vec<&'a str> {
    bound
        .into_iter()
        .flatten()
        .map(|a| {
            pool.iter()
                .find(|ip| ip.address == a)
                .and_then(|ip| ip.public_address.as_deref())
                .unwrap_or(a)
        })
        .collect()
}

/// Applies the stored state, then reloads nginx and the mail services: a renewed certificate keeps
/// its file paths, so the rendered configuration is unchanged and reconcile alone would leave the
/// old one served.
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
    let done = async {
        state.executor.run_action(&reload).await?;
        crate::mail_certificate::reload(state).await
    };
    match done.await {
        Ok(()) => json!({ "state": "applied" }),
        Err(e) => json!({ "state": "failed", "error": e.message }),
    }
}

/// What one request is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Purpose {
    /// The domain needs a certificate.
    Due,
    /// Its owner asks for every subdomain too, so no other certificate will do.
    Wildcard,
    /// Its certificate is good and only lacks a name.
    MoreNames,
}

/// An order for the domain and all its subdomains, proved in its DNS zone.
async fn order_wildcard(
    host: &impl CertificateHost,
    domain: &Domain,
    names: &[String],
) -> std::result::Result<Issued, Refused> {
    let zone = host.zone(domain).await?;
    crate::job_progress::phase("order");
    Ok(host.order(names, Some((domain, zone))).await?)
}

/// Requests, installs and records a certificate for one domain. Returns the result row; a
/// domain whose names do not point here comes back `skipped` without contacting the CA.
async fn issue_for(
    host: &impl CertificateHost,
    store: &StateStore,
    domain: &Domain,
    acc: &StoredAccount,
    reuse_id: Option<String>,
    purpose: Purpose,
) -> std::result::Result<Value, Refused> {
    let certs = store.list_certificates(Some(&domain.account_id))?;
    let current = certs.iter().find(|c| Some(&c.id) == reuse_id.as_ref());
    let id = (reuse_id.clone()).unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    crate::job_progress::phase("names");
    let mut left_out = Vec::new();
    let held = current.is_some_and(|c| has_wildcard(c, &domain.name));
    if purpose == Purpose::Wildcard || held || domain.wildcard {
        let names = vec![domain.name.clone(), wildcard_of(&domain.name)];
        match order_wildcard(host, domain, &names).await {
            Ok(issued) => {
                return serve(
                    host,
                    store,
                    domain,
                    acc,
                    &id,
                    names,
                    AcmeChallenge::Dns01,
                    &issued,
                )
                .await;
            }
            Err(e)
                if purpose == Purpose::Wildcard
                    || e.stops_until().is_some()
                    || matches!(e, Refused::Timeout) =>
            {
                return Err(e);
            }
            Err(e) => {
                let said = e.detail();
                tracing::warn!(domain = %domain.name, %said, "no wildcard certificate");
                let left = |c: &StoredCertificate| {
                    parse_iso_ms(&c.not_after).unwrap_or_default() - now_ms()
                };
                if held && current.is_some_and(|c| files_present(c) && left(c) > WILDCARD_KEPT_MS) {
                    return Ok(json!({
                        "domain": domain.name,
                        "username": acc.username,
                        "outcome": "skipped",
                        "reason": AutoSslReason::WildcardKept,
                        "error": said,
                    }));
                }
                left_out.push(wildcard_of(&domain.name));
            }
        }
    }
    let pool = store.get_ip_pool()?;
    let bound = [
        domain.ipv4.as_deref().or(Some(&acc.ipv4)),
        domain.ipv6.as_deref().or(acc.ipv6.as_deref()),
    ];
    let served = served_ips(bound, &pool);
    let expected = public_ips(bound, &pool);
    let has = |name: &String| current.is_some_and(|c| covers(c, name));
    let asked = names_to_request(host, domain, mail_hosts(store, domain)?, &served).await?;
    let (mut names, mut mail) = match asked {
        Names::Request { mail, .. } if purpose == Purpose::MoreNames && mail.iter().all(has) => {
            return Ok(skipped_row(
                &domain.name,
                &acc.username,
                AutoSslReason::Valid,
            ));
        }
        Names::Request {
            names,
            left_out: elsewhere,
            mail,
        } => {
            left_out.extend(elsewhere);
            (names, mail)
        }
        Names::Skip(reason, found) => {
            return Ok(json!({
                "domain": domain.name,
                "username": acc.username,
                "outcome": "skipped",
                "reason": reason,
                "found": found,
                "expected": expected,
            }));
        }
    };
    crate::job_progress::phase("order");
    let mut ordered = host.order(&names, None).await.map_err(Refused::from);
    // A name for mail that the authority does not reach must not cost the site its certificate, nor
    // the policy name the mail programs theirs.
    while purpose != Purpose::MoreNames
        && let Err(Refused::Order(said)) = &ordered
        && let Some(name) = mail.pop()
    {
        tracing::warn!(%name, %said, "the certificate is requested without a name for mail");
        names.retain(|n| *n != name);
        left_out.push(name);
        ordered = host.order(&names, None).await.map_err(Refused::from);
    }
    let issued = ordered?;
    let http = AcmeChallenge::Http01;
    let mut row = serve(host, store, domain, acc, &id, names, http, &issued).await?;
    row["leftOut"] = json!(left_out);
    row["expected"] = json!(expected);
    Ok(row)
}

/// Installs an issued certificate and gives it to its domain.
#[allow(clippy::too_many_arguments)]
async fn serve(
    host: &impl CertificateHost,
    store: &StateStore,
    domain: &Domain,
    acc: &StoredAccount,
    id: &str,
    names: Vec<String>,
    challenge: AcmeChallenge,
    issued: &Issued,
) -> std::result::Result<Value, Refused> {
    let account = Some(domain.account_id.clone());
    let files = keep(host, store, id, account, &names, challenge, issued).await?;
    if domain.certificate_id.as_deref() != Some(id) {
        store.update_domain(
            &domain.id,
            &DomainPatch {
                certificate_id: Some(Some(id.to_owned())),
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
        "leftOut": [],
        "expected": [],
        "certificateId": id,
        "notAfter": files.not_after,
    }))
}

/// Installs the files of an issued certificate and records it.
async fn keep(
    host: &impl CertificateHost,
    store: &StateStore,
    id: &str,
    account_id: Option<String>,
    names: &[String],
    challenge: AcmeChallenge,
    issued: &Issued,
) -> Result<InstalledFiles> {
    crate::job_progress::phase("install");
    let files = host.install(id, issued).await?;
    store.upsert_certificate(
        &NewCertificate {
            id: Some(id.to_owned()),
            account_id,
            names: names.to_vec(),
            source: CertificateSource::Acme,
            challenge: Some(challenge),
            not_before: files.not_before.clone(),
            not_after: files.not_after.clone(),
            auto_renew: true,
            cert_path: files.cert_path.clone(),
            key_path: files.key_path.clone(),
            chain_path: None,
            fingerprint_sha256: files.fingerprint.clone(),
        },
        &MutationOptions::default(),
    )?;
    Ok(files)
}

/// The steps of one domain's certificate request (`ssl.issue`), in the order [`issue`] enters them.
pub const ISSUE_STEPS: &[&str] = &["names", "order", "install", "reload"];

/// One domain's certificate request, checked; it holds the AutoSSL slot until [`issue`] ends.
pub struct IssueRequest {
    store: StateStore,
    acc: StoredAccount,
    domain: Domain,
    reuse_id: Option<String>,
    purpose: Purpose,
}

/// Refuses at once a request for a domain that is not the account's, a suspended account or
/// domain, a certificate that is not an AutoSSL one of the domain, or a request while another
/// AutoSSL request runs. `*.example.com` asks for a certificate of `example.com` with all its
/// subdomains. `certificate_id` names the AutoSSL certificate to renew in place.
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
    let asked = domain_name.trim().to_ascii_lowercase();
    let (wanted, purpose) = match asked.strip_prefix("*.") {
        Some(domain) => (domain, Purpose::Wildcard),
        None => (asked.as_str(), Purpose::Due),
    };
    let domain = store
        .list_domains(Some(account_id))?
        .into_iter()
        .find(|d| d.name == wanted)
        .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "domain not found on this account"))?;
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
            if !is_of(cert, wanted) {
                return Err(xpanel_err(
                    ErrorCode::Validation,
                    "the certificate is not one of this domain",
                ));
            }
            Some(cert.id.clone())
        }
        None => certs
            .iter()
            .find(|c| c.source == CertificateSource::Acme && is_of(c, wanted))
            .map(|c| c.id.clone()),
    };
    if !try_start_run() {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            "an AutoSSL run is already in progress",
        ));
    }
    Ok(IssueRequest {
        store,
        acc,
        domain,
        reuse_id,
        purpose,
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
        purpose,
    } = request;
    crate::job_progress::item(Some(&domain.name));
    acme_dns::remove_placed(state).await;
    let outcome = issue_for(state, &store, &domain, &acc, reuse_id, purpose).await;
    finish_run();
    let row = outcome.map_err(Refused::into_error)?;
    if let Some(said) = row["error"].as_str() {
        return Err(xpanel_err(ErrorCode::PreconditionFailed, said));
    }
    if row["outcome"] != "issued" {
        return Err(not_pointing_here(&domain.name, &row));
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

/// The refusal of a name whose DNS does not lead here, from its row: what the DNS says now and what
/// it must say.
fn not_pointing_here(name: &str, row: &Value) -> XpanelError {
    let list = |key: &str| {
        let addresses = row[key].as_array().into_iter().flatten();
        let addresses: Vec<&str> = addresses.filter_map(Value::as_str).collect();
        addresses.join(", ")
    };
    let (found, expected) = (list("found"), list("expected"));
    let message = if row["reason"] == json!(AutoSslReason::DnsNoAnswer) {
        format!(
            "the name servers of {name} do not answer; correct its DNS, then request the certificate again"
        )
    } else if found.is_empty() {
        format!("{name} has no address; point it to {expected}, then request the certificate again")
    } else {
        format!(
            "{name} points to {found}, which does not pass requests on to this server; point it to {expected}, then request the certificate again"
        )
    };
    xpanel_err(ErrorCode::Validation, message)
}

/// Requests, installs and records the certificate of one WHM domain forward. No account or hosted
/// site owns the name, so the record has no account; requests for the name must arrive at the
/// forward's own address. `reuse_id` renews that certificate in place.
async fn issue_forward_cert(
    host: &impl CertificateHost,
    store: &StateStore,
    forward: &xpanel_state::domain_forwards::DomainForward,
    reuse_id: Option<String>,
) -> std::result::Result<Value, Refused> {
    let ip: IpAddr = forward
        .ip
        .parse()
        .map_err(|_| xpanel_err(ErrorCode::Validation, "the forward address is invalid"))?;
    let resolved = addresses(host, &forward.domain).await?.unwrap_or_default();
    if !arrives_here(host, &forward.domain, &resolved, &BTreeSet::from([ip])).await {
        return Err(Refused::Name(xpanel_err(
            ErrorCode::Validation,
            format!("{} does not resolve to {}", forward.domain, forward.ip),
        )));
    }
    let id = reuse_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let names = vec![forward.domain.clone()];
    crate::job_progress::phase("order");
    let issued = host.order(&names, None).await?;
    let files = keep(
        host,
        store,
        &id,
        None,
        &names,
        AcmeChallenge::Http01,
        &issued,
    )
    .await?;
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
    let outcome = issue_forward_cert(state, &store, forward, reuse_id).await;
    finish_run();
    let certificate = outcome.map_err(Refused::into_error)?;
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
    if !policy.enabled && !manual {
        return Ok(json!({ "state": "disabled", "startedAt": now_iso_utc() }));
    }
    acme_dns::remove_placed(state).await;
    let record = run_for(state, &store, &policy, account_id, manual).await?;
    if account_id.is_none() {
        let path: PathBuf = server_path(&root, AUTOSSL_RUN_FILE);
        atomic_write_json(&path, &record, 0o640, None)?;
    }
    Ok(record)
}

/// The run itself, up to its last domain or to the first answer that stops every request.
async fn run_for(
    host: &impl CertificateHost,
    store: &StateStore,
    policy: &AutoSslPolicy,
    account_id: Option<&str>,
    manual: bool,
) -> Result<Value> {
    let started = now_iso_utc();
    let now_ms = parse_iso_ms(&started).unwrap_or_default();
    let mut results = Vec::new();
    let mut stopped = None;
    let mut not_reached = 0;
    let (mut issued, mut refused) = (0, 0);
    // Issued certificates the web server does not serve yet.
    let mut waiting = 0;
    let mut applied = tokio::time::Instant::now();
    let mut reconcile = json!({ "state": "not-needed" });
    // Good certificates that lack a name, with the place of the domain's row.
    let mut lacking = Vec::new();
    let mut domains = store.live().list_domains(account_id)?;
    // A domain goes before its subdomains: its new wildcard may be all they need.
    domains.sort_by_key(|d| d.name.matches('.').count());
    let count = domains.len() as u64;
    for (done, domain) in domains.into_iter().enumerate() {
        // A manual run is a job: it shows the domain it checks and how many are left.
        crate::job_progress::units(done as u64, Some(count), "domains");
        crate::job_progress::item(Some(&domain.name));
        let Some(acc) = store.get_account_by_id(&domain.account_id)? else {
            continue;
        };
        let certs = store.list_certificates(Some(&domain.account_id))?;
        let decision = decide(
            &DomainRef {
                name: &domain.name,
                account_id: &domain.account_id,
                suspended: domain.suspended,
                certificate_id: domain.certificate_id.as_deref(),
            },
            acc.status == AccountStatus::Active,
            policy,
            &acc.username,
            &certs,
            now_ms,
            &files_present,
        );
        let reuse_id = match decision {
            Decision::Skip(reason) => {
                if reason == AutoSslReason::Valid
                    && let Some(id) = incomplete(store, &domain, &certs)?
                {
                    lacking.push((results.len(), domain.clone(), acc.clone(), id));
                }
                results.push(skipped_row(&domain.name, &acc.username, reason));
                continue;
            }
            Decision::Issue { reuse_id } => reuse_id,
        };
        match issue_for(host, store, &domain, &acc, reuse_id, Purpose::Due).await {
            Ok(row) if row["outcome"] == "issued" => {
                issued += 1;
                waiting += 1;
                results.push(row);
            }
            Ok(row) => {
                refused += 1;
                results.push(row);
            }
            Err(e) => {
                refused += 1;
                stopped = e.stops_until().map(|until| (e.reason(), until));
                results.push(failed_row(&domain.name, Some(&acc.username), e));
            }
        }
        if stopped.is_some() {
            not_reached = count - done as u64 - 1;
            break;
        }
        if waiting == APPLY_EVERY || (waiting > 0 && applied.elapsed() >= APPLY_WITHIN) {
            reconcile = host.apply().await;
            waiting = 0;
            applied = tokio::time::Instant::now();
        }
    }
    // Forward certificates renew with the full run; a forward without one is issued only on request.
    if account_id.is_none() && stopped.is_none() {
        let certs = store.list_certificates(None)?;
        for forward in crate::compiler::read_domain_forwards(Some(store.root()))? {
            let Some(cert) = forward_certificate(&certs, &forward.domain)
                .filter(|c| c.source == CertificateSource::Acme)
            else {
                continue;
            };
            if files_present(cert) && !renewal_due(cert, policy, now_ms) {
                continue;
            }
            match issue_forward_cert(host, store, &forward, Some(cert.id.clone())).await {
                Ok(c) => {
                    issued += 1;
                    waiting += 1;
                    results.push(json!({ "domain": forward.domain, "username": null, "outcome": "issued", "names": c["names"], "certificateId": c["id"], "notAfter": c["notAfter"] }));
                }
                Err(e) => {
                    refused += 1;
                    stopped = e.stops_until().map(|until| (e.reason(), until));
                    results.push(failed_row(&forward.domain, None, e));
                    if stopped.is_some() {
                        break;
                    }
                }
            }
        }
    }
    // Last, so that a limit of the authority takes no certificate from a site that has none.
    for (row, domain, acc, id) in lacking {
        if stopped.is_some() {
            break;
        }
        crate::job_progress::item(Some(&domain.name));
        match issue_for(host, store, &domain, &acc, Some(id), Purpose::MoreNames).await {
            Ok(done) => {
                let new = u64::from(done["outcome"] == "issued");
                issued += new;
                waiting += new as usize;
                results[row] = done;
            }
            // The certificate it has stays good, so nothing of the site failed.
            Err(e) => {
                stopped = e.stops_until().map(|until| (e.reason(), until));
                let said = e.detail();
                tracing::warn!(domain = %domain.name, %said, "the certificate still lacks a name");
            }
        }
        if waiting == APPLY_EVERY || (waiting > 0 && applied.elapsed() >= APPLY_WITHIN) {
            reconcile = host.apply().await;
            waiting = 0;
            applied = tokio::time::Instant::now();
        }
    }
    if waiting > 0 {
        reconcile = host.apply().await;
    }
    Ok(json!({
        "startedAt": started,
        "finishedAt": now_iso_utc(),
        "scope": account_id,
        "manual": manual,
        "counts": { "issued": issued, "refused": refused, "notReached": not_reached },
        "results": results,
        "reconcile": reconcile,
        "stopped": stopped.map(|(reason, _)| reason),
        "resumeAt": stopped.map(|(_, at)| iso_of(at)),
    }))
}

fn skipped_row(domain: &str, username: &str, reason: AutoSslReason) -> Value {
    json!({ "domain": domain, "username": username, "outcome": "skipped", "reason": reason })
}

fn failed_row(domain: &str, username: Option<&str>, refused: Refused) -> Value {
    json!({
        "domain": domain,
        "username": username,
        "outcome": "failed",
        "reason": refused.reason(),
        "error": refused.detail(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn domain(name: &str) -> DomainRef<'_> {
        DomainRef {
            name,
            account_id: "a1",
            suspended: false,
            certificate_id: None,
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

    /// An authority, a resolver and a web server that write down what they are asked.
    #[derive(Default)]
    struct FakeHost {
        /// Names that point to another server.
        elsewhere: Vec<String>,
        /// Those of them whose server passes requests on to this one.
        proxied: Vec<String>,
        /// Names whose name servers do not answer; `*` when the resolver itself does not.
        silent: Vec<String>,
        /// The silent ones answer like names that do not exist, as with `myhostname`.
        unknown: bool,
        /// What the authority answers from this order on, counted from 1.
        refuses: Option<(usize, &'static str)>,
        /// A name the authority does not reach.
        unreached: Option<&'static str>,
        /// Whether the DNS of the names is this server's to change.
        zone: bool,
        lookups: Mutex<Vec<String>>,
        orders: Mutex<Vec<String>>,
        order_takes: Duration,
        /// How many orders were done at each reload of the web server.
        applied_at: Mutex<Vec<usize>>,
    }

    impl CertificateHost for FakeHost {
        async fn lookup(&self, name: &str) -> Lookup {
            self.lookups.lock().unwrap().push(name.to_owned());
            if self.silent.iter().any(|s| s == "*" || s == name) {
                return if self.unknown {
                    Lookup::Addresses(BTreeSet::new())
                } else {
                    Lookup::NoAnswer
                };
            }
            let elsewhere = self.elsewhere.iter().any(|s| s == name);
            let address = if elsewhere {
                "198.51.100.9"
            } else {
                "192.0.2.10"
            };
            Lookup::Addresses(BTreeSet::from([address.parse().unwrap()]))
        }

        async fn passes_on(&self, name: &str, address: IpAddr) -> bool {
            assert_eq!(address.to_string(), "198.51.100.9");
            self.proxied.iter().any(|s| s == name)
        }

        async fn zone(&self, domain: &Domain) -> Result<Zone> {
            let elsewhere = || xpanel_err(ErrorCode::PreconditionFailed, "the DNS is elsewhere");
            assert!(!domain.name.starts_with("*."));
            self.zone.then(Zone::default).ok_or_else(elsewhere)
        }

        async fn order(
            &self,
            names: &[String],
            zone: Option<(&Domain, Zone)>,
        ) -> std::result::Result<Issued, xpanel_acme::Error> {
            let wildcard = names.iter().any(|n| n.starts_with("*."));
            assert_eq!(wildcard, zone.is_some(), "{names:?}");
            tokio::time::sleep(self.order_takes).await;
            let mut orders = self.orders.lock().unwrap();
            orders.push(names.last().unwrap().clone());
            let unreached = self.unreached.is_some_and(|n| names.iter().any(|a| a == n));
            let said = self
                .refuses
                .filter(|(from, _)| orders.len() >= *from)
                .map(|(_, said)| said)
                .or(unreached.then_some("192.0.2.10: Invalid response: 404"));
            match said {
                Some(said) => Err(xpanel_acme::Error::Authority(said.to_owned())),
                None => Ok(Issued {
                    chain: String::new(),
                    key: String::new(),
                }),
            }
        }

        async fn install(&self, id: &str, _issued: &Issued) -> Result<InstalledFiles> {
            Ok(InstalledFiles {
                cert_path: format!("{XP_SSL_DIR}/{id}/fullchain.pem"),
                key_path: format!("{XP_SSL_DIR}/{id}/privkey.pem"),
                not_before: None,
                not_after: "2099-01-01T00:00:00.000Z".to_owned(),
                fingerprint: None,
            })
        }

        async fn apply(&self) -> Value {
            let orders = self.orders.lock().unwrap().len();
            self.applied_at.lock().unwrap().push(orders);
            json!({ "state": "applied" })
        }
    }

    /// A full run over this many sites of one account.
    async fn run_over(sites: usize, host: &FakeHost) -> Value {
        let dir = crate::test_dir::TestDir::new("xpanel-autossl");
        let (state, _db) = crate::routes::tests::test_state(&dir);
        let names: Vec<String> = (0..sites).map(|n| format!("s{n:03}.test")).collect();
        crate::routes::tests::test_domains(&dir, &names);
        let policy = AutoSslPolicy::from_value(None);
        run_for(host, &open_store(&state), &policy, None, false)
            .await
            .unwrap()
    }

    /// The state of `run_over` with a mailbox at the first `with_mail` sites, and what its runs do.
    struct MailSites {
        store: StateStore,
        _state: (std::sync::Arc<AgentAppState>, xpanel_db::client::Db),
        _dir: crate::test_dir::TestDir,
    }

    impl MailSites {
        fn new(sites: usize, with_mail: usize) -> Self {
            let dir = crate::test_dir::TestDir::new("xpanel-autossl-mail");
            let state = crate::routes::tests::test_state(&dir);
            let names: Vec<String> = (0..sites).map(|n| format!("s{n:03}.test")).collect();
            crate::routes::tests::test_domains(&dir, &names);
            let store = open_store(&state.0);
            for name in &names[..with_mail] {
                let mailbox = json!({
                    "accountId": "11111111-1111-4111-8111-111111111111", "login": format!("info@{name}"),
                    "passwordHash": format!("$6$salt$salt${}", "a".repeat(86)),
                    "services": { "email": true, "ftp": false, "webdisk": false },
                    "mailboxQuotaMb": 100, "ftpDir": "public_html",
                });
                let mailbox = serde_json::from_value(mailbox).unwrap();
                store
                    .create_service_user(&mailbox, &MutationOptions::default())
                    .unwrap();
            }
            Self {
                store,
                _state: state,
                _dir: dir,
            }
        }

        async fn run(&self, host: &FakeHost) -> Value {
            let policy = AutoSslPolicy::from_value(None);
            run_for(host, &self.store, &policy, None, false)
                .await
                .unwrap()
        }

        /// Makes the site serve every subdomain.
        fn is_wildcard(&self, site: &str) {
            let domain = self.store.get_domain(site).unwrap().unwrap();
            let patch = DomainPatch {
                wildcard: Some(true),
                ..DomainPatch::default()
            };
            self.store
                .update_domain(&domain.id, &patch, &MutationOptions::default())
                .unwrap();
        }

        /// Saves a certificate with files, valid for long, and gives it to the site.
        fn has(&self, dir: &Path, site: &str, source: CertificateSource, names: &[&str]) {
            self.has_until(dir, site, source, names, "2099-01-01T00:00:00.000Z");
        }

        fn has_until(
            &self,
            dir: &Path,
            site: &str,
            source: CertificateSource,
            names: &[&str],
            not_after: &str,
        ) {
            let file = |name: &str, kind: &str| {
                let path = dir.join(format!("{site}-{name}"));
                let pem = format!("-----BEGIN {kind}-----\nMAA=\n-----END {kind}-----\n");
                std::fs::write(&path, pem).unwrap();
                path.to_string_lossy().into_owned()
            };
            let domain = self.store.get_domain(site).unwrap().unwrap();
            let id = uuid::Uuid::new_v4().to_string();
            let acme = source == CertificateSource::Acme;
            let certificate = NewCertificate {
                id: Some(id.clone()),
                account_id: Some(domain.account_id.clone()),
                names: names.iter().map(|n| (*n).to_owned()).collect(),
                source,
                challenge: acme.then_some(if names.iter().any(|n| n.starts_with("*.")) {
                    AcmeChallenge::Dns01
                } else {
                    AcmeChallenge::Http01
                }),
                not_before: None,
                not_after: not_after.to_owned(),
                auto_renew: acme,
                cert_path: file("fullchain.pem", "CERTIFICATE"),
                key_path: file("privkey.pem", "PRIVATE KEY"),
                chain_path: None,
                fingerprint_sha256: None,
            };
            let options = MutationOptions::default();
            self.store
                .upsert_certificate(&certificate, &options)
                .unwrap();
            let patch = DomainPatch {
                certificate_id: Some(Some(id)),
                ..DomainPatch::default()
            };
            self.store
                .update_domain(&domain.id, &patch, &options)
                .unwrap();
        }
    }

    #[tokio::test]
    async fn a_site_with_mailboxes_gets_its_name_for_mail_too() {
        // The third site has no mailbox; the mail of the second one is served elsewhere.
        let host = FakeHost {
            elsewhere: vec!["mail.s001.test".to_owned()],
            ..FakeHost::default()
        };
        let run = MailSites::new(3, 2).run(&host).await;
        let names = |n: usize| run["results"][n]["names"].clone();
        assert_eq!(
            names(0),
            json!(["s000.test", "www.s000.test", "mail.s000.test"])
        );
        assert_eq!(names(1), json!(["s001.test", "www.s001.test"]));
        assert_eq!(names(2), json!(["s002.test", "www.s002.test"]));
        assert_eq!(run["results"][1]["leftOut"], json!([]));

        // The site has its certificate without the name the authority does not reach.
        let host = FakeHost {
            unreached: Some("mail.s000.test"),
            ..FakeHost::default()
        };
        let run = MailSites::new(1, 1).run(&host).await;
        assert_eq!(host.orders.lock().unwrap().len(), 2);
        let row = &run["results"][0];
        assert_eq!(row["outcome"], "issued");
        assert_eq!(row["names"], json!(["s000.test", "www.s000.test"]));
        assert_eq!(row["leftOut"], json!(["mail.s000.test"]));
    }

    #[tokio::test]
    async fn a_domain_with_a_policy_gets_the_name_that_serves_it() {
        let sites = MailSites::new(2, 1);
        let account = "11111111-1111-4111-8111-111111111111";
        let policy = json!({ "domains": { "s000.test": { "tls": { "mode": "testing", "maxAge": 86400 } } } });
        sites
            .store
            .write_account_setting(account, AccountSetting::MailDomains, &policy)
            .unwrap();
        // Refused with the name of the policy: the mail programs still get theirs.
        let host = FakeHost {
            unreached: Some("mta-sts.s000.test"),
            ..FakeHost::default()
        };
        let run = sites.run(&host).await;
        let row = &run["results"][0];
        assert_eq!(
            row["names"],
            json!(["s000.test", "www.s000.test", "mail.s000.test"])
        );
        assert_eq!(row["leftOut"], json!(["mta-sts.s000.test"]));
        let run = sites.run(&FakeHost::default()).await;
        let names = &run["results"][0]["names"];
        assert_eq!(names[3], "mta-sts.s000.test", "{run}");
        assert_eq!(
            run["results"][1]["names"],
            json!(["s001.test", "www.s001.test"])
        );
    }

    #[tokio::test]
    async fn a_good_certificate_gets_the_name_for_mail_after_the_sites_that_have_none() {
        use CertificateSource::{Acme, Upload};
        let sites = MailSites::new(5, 5);
        let files = crate::test_dir::TestDir::new("xpanel-autossl-files");
        sites.has(&files, "s000.test", Acme, &["s000.test", "www.s000.test"]);
        sites.has(&files, "s001.test", Upload, &["s001.test"]);
        sites.has(&files, "s002.test", Acme, &["s002.test", "mail.s002.test"]);
        sites.has(&files, "s003.test", Acme, &["s003.test", "shop.test"]);
        // Only the last site has no certificate.
        let host = FakeHost::default();
        let run = sites.run(&host).await;
        assert_eq!(
            *host.orders.lock().unwrap(),
            ["mail.s004.test", "mail.s000.test"]
        );
        let outcomes = |run: &Value| -> Vec<String> {
            let rows = run["results"].as_array().unwrap();
            let outcomes = rows
                .iter()
                .map(|r| r["outcome"].as_str().unwrap().to_owned());
            outcomes.collect()
        };
        assert_eq!(
            outcomes(&run),
            ["issued", "skipped", "skipped", "skipped", "issued"]
        );
        assert_eq!(run["counts"]["issued"], 2);

        // Refused: the site keeps the certificate it has, and no request goes without the name.
        let sites = MailSites::new(1, 1);
        sites.has(&files, "s000.test", Acme, &["s000.test"]);
        let host = FakeHost {
            unreached: Some("mail.s000.test"),
            ..FakeHost::default()
        };
        let run = sites.run(&host).await;
        assert_eq!(host.orders.lock().unwrap().len(), 1);
        assert_eq!(run["results"][0]["reason"], "valid");
        assert_eq!(run["counts"]["refused"], 0);
        // The name leads elsewhere: nothing is requested.
        let host = FakeHost {
            elsewhere: vec!["mail.s000.test".to_owned()],
            ..FakeHost::default()
        };
        let run = sites.run(&host).await;
        assert!(host.orders.lock().unwrap().is_empty());
        assert_eq!(run["results"][0]["reason"], "valid");
        // A limit of the authority is told, and when the run goes on.
        let host = FakeHost {
            refuses: Some((1, NEW_ORDERS)),
            ..FakeHost::default()
        };
        assert_eq!(sites.run(&host).await["stopped"], "rate-limited");
    }

    /// What the authority answers when it refuses an order.
    const NEW_ORDERS: &str = "too many new orders (300) from this account in the last 3h0m0s, retry after 2098-12-25 18:00:00 UTC: see https://letsencrypt.org/docs/rate-limits/#new-orders-per-account";
    const ONE_NAME: &str = "too many certificates (5) already issued for this exact set of identifiers in the last 168h0m0s, retry after 2098-12-25 18:00:00 UTC: see https://letsencrypt.org/docs/rate-limits/#new-certificates-per-exact-set-of-identifiers";

    #[tokio::test]
    async fn a_domain_that_serves_every_subdomain_gets_a_wildcard_where_its_dns_is_here() {
        let sites = MailSites::new(2, 1);
        sites.is_wildcard("s000.test");
        let host = FakeHost {
            zone: true,
            ..FakeHost::default()
        };
        let run = sites.run(&host).await;
        let row = &run["results"][0];
        assert_eq!(row["names"], json!(["s000.test", "*.s000.test"]));
        assert_eq!(row["leftOut"], json!([]));
        assert_eq!(
            *host.orders.lock().unwrap(),
            ["*.s000.test", "www.s001.test"]
        );
        // Its names are not looked up: the DNS record proves them.
        assert!(
            !host
                .lookups
                .lock()
                .unwrap()
                .contains(&"s000.test".to_owned())
        );
        let saved = sites.store.list_certificates(None).unwrap();
        let of = |name: &str| saved.iter().find(|c| is_of(c, name)).unwrap().challenge;
        assert_eq!(of("s000.test"), Some(AcmeChallenge::Dns01));
        assert_eq!(of("s001.test"), Some(AcmeChallenge::Http01));

        // Elsewhere it gets the names that lead here, and the row tells what is missing.
        let sites = MailSites::new(1, 0);
        sites.is_wildcard("s000.test");
        let host = FakeHost::default();
        let row = &sites.run(&host).await["results"][0];
        assert_eq!(row["names"], json!(["s000.test", "www.s000.test"]));
        assert_eq!(row["leftOut"], json!(["*.s000.test"]));
    }

    #[tokio::test]
    async fn a_certificate_grows_to_the_wildcard_and_does_not_shrink_while_it_is_good() {
        use CertificateSource::Acme;
        let files = crate::test_dir::TestDir::new("xpanel-autossl-wildcard");
        let sites = MailSites::new(1, 0);
        sites.is_wildcard("s000.test");
        sites.has(&files, "s000.test", Acme, &["s000.test", "www.s000.test"]);
        let host = FakeHost {
            zone: true,
            ..FakeHost::default()
        };
        assert_eq!(sites.run(&host).await["results"][0]["outcome"], "issued");
        assert_eq!(*host.orders.lock().unwrap(), ["*.s000.test"]);
        // No DNS here: the good certificate stays, and nothing is ordered.
        let sites = MailSites::new(1, 0);
        sites.is_wildcard("s000.test");
        sites.has(&files, "s000.test", Acme, &["s000.test", "www.s000.test"]);
        let host = FakeHost::default();
        assert_eq!(sites.run(&host).await["results"][0]["reason"], "valid");
        assert!(host.orders.lock().unwrap().is_empty());

        // A wildcard due for renewal, whose DNS moved away.
        let ends_in = |days: i64| iso_of(now_ms() + days * DAY_MS);
        for (days, outcome) in [(20, "skipped"), (5, "issued")] {
            let sites = MailSites::new(1, 0);
            let names = ["s000.test", "*.s000.test"];
            sites.has_until(&files, "s000.test", Acme, &names, &ends_in(days));
            let host = FakeHost::default();
            let run = sites.run(&host).await;
            let row = &run["results"][0];
            assert_eq!(row["outcome"], outcome, "{days}");
            if outcome == "skipped" {
                assert_eq!(row["reason"], "wildcard-kept");
                assert_eq!(row["error"], "the DNS is elsewhere");
                assert!(host.orders.lock().unwrap().is_empty());
            } else {
                assert_eq!(row["leftOut"], json!(["*.s000.test"]));
            }
        }
    }

    #[tokio::test]
    async fn a_run_stops_when_the_authority_takes_no_more_orders() {
        let host = FakeHost {
            refuses: Some((3, NEW_ORDERS)),
            ..FakeHost::default()
        };
        let run = run_over(6, &host).await;
        assert_eq!(host.orders.lock().unwrap().len(), 3);
        // The two it got are served.
        assert_eq!(*host.applied_at.lock().unwrap(), [3]);
        let rows = run["results"].as_array().unwrap();
        let outcomes: Vec<&str> = rows.iter().filter_map(|r| r["outcome"].as_str()).collect();
        assert_eq!(outcomes, ["issued", "issued", "failed"]);
        assert_eq!(
            run["counts"],
            json!({ "issued": 2, "refused": 1, "notReached": 3 })
        );
        assert_eq!(run["stopped"], "rate-limited");
        assert_eq!(run["resumeAt"], "2098-12-25T18:00:00.000Z");
        assert_eq!(rows[2]["reason"], "rate-limited");
    }

    #[test]
    fn the_run_after_a_limit_waits_an_hour_at_least() {
        let now = parse_iso_ms("2098-12-25T17:59:30Z").unwrap();
        assert_eq!(authority_resumes(NEW_ORDERS, now), Some(now + HOUR_MS));
        assert_eq!(
            authority_resumes("Service busy; retry later.", now),
            Some(now + HOUR_MS)
        );
        assert_eq!(authority_resumes(ONE_NAME, now), None);
    }

    #[tokio::test]
    async fn a_limit_of_one_name_leaves_the_others_and_is_told() {
        let host = FakeHost {
            refuses: Some((1, ONE_NAME)),
            ..FakeHost::default()
        };
        let run = run_over(3, &host).await;
        assert_eq!(host.orders.lock().unwrap().len(), 3);
        assert_eq!(run["stopped"], Value::Null);
        assert_eq!(run["counts"]["refused"], 3);
        let row = &run["results"][0];
        assert_eq!(row["reason"], "request-refused");
        let said = row["error"].as_str().unwrap();
        assert!(said.starts_with("too many certificates (5)"), "{said}");
    }

    #[tokio::test]
    async fn a_run_stops_when_the_resolver_of_the_server_does_not_answer() {
        for unknown in [false, true] {
            let host = FakeHost {
                silent: vec!["*".to_owned()],
                unknown,
                ..FakeHost::default()
            };
            let run = run_over(6, &host).await;
            assert_eq!(*host.lookups.lock().unwrap(), ["s000.test", AUTHORITY_HOST]);
            assert!(host.orders.lock().unwrap().is_empty());
            assert_eq!(run["stopped"], "resolver-silent");
            assert_eq!(run["results"][0]["reason"], "resolver-silent");
        }
    }

    #[tokio::test]
    async fn a_domain_whose_name_servers_do_not_answer_is_named_and_the_run_goes_on() {
        let host = FakeHost {
            silent: vec!["s001.test".to_owned()],
            ..FakeHost::default()
        };
        let run = run_over(3, &host).await;
        assert_eq!(host.orders.lock().unwrap().len(), 2);
        assert_eq!(run["stopped"], Value::Null);
        assert_eq!(run["results"][1]["reason"], "dns-no-answer");
        // A name that does not exist.
        let host = FakeHost {
            unknown: true,
            ..host
        };
        let run = run_over(3, &host).await;
        assert_eq!(run["stopped"], Value::Null);
        assert_eq!(run["results"][1]["reason"], "dns-no-address");
    }

    #[tokio::test]
    async fn a_name_that_points_elsewhere_is_told_with_both_addresses() {
        let host = FakeHost {
            elsewhere: vec!["s000.test".to_owned(), "www.s001.test".to_owned()],
            ..FakeHost::default()
        };
        let run = run_over(2, &host).await;
        let row = &run["results"][0];
        assert_eq!(row["reason"], "dns-not-pointing-here");
        assert_eq!(
            (&row["found"], &row["expected"]),
            (&json!(["198.51.100.9"]), &json!(["192.0.2.10"]))
        );
        assert_eq!(
            not_pointing_here("s000.test", row).message,
            "s000.test points to 198.51.100.9, which does not pass requests on to this server; point it to 192.0.2.10, then request the certificate again"
        );
        // The other one has its certificate, without the name visitors would be warned at.
        let row = &run["results"][1];
        assert_eq!(row["names"], json!(["s001.test"]));
        assert_eq!(row["leftOut"], json!(["www.s001.test"]));
        assert_eq!(
            run["counts"],
            json!({ "issued": 1, "refused": 1, "notReached": 0 })
        );
    }

    #[tokio::test]
    async fn a_site_behind_a_proxy_gets_a_certificate_when_its_requests_arrive_here() {
        let behind = |n: usize| [format!("s{n:03}.test"), format!("www.s{n:03}.test")];
        let host = FakeHost {
            elsewhere: (0..3)
                .flat_map(behind)
                .chain(["mail.s000.test".to_owned()])
                .collect(),
            proxied: [&behind(0)[..], &behind(1)[..1]].concat(),
            ..FakeHost::default()
        };
        let run = MailSites::new(3, 1).run(&host).await;
        let rows = &run["results"];
        // The proxy passes no mail on: the name for mail stays out.
        assert_eq!(rows[0]["names"], json!(["s000.test", "www.s000.test"]));
        assert_eq!(rows[1]["names"], json!(["s001.test"]));
        assert_eq!(rows[1]["leftOut"], json!(["www.s001.test"]));
        assert_eq!(rows[2]["reason"], "dns-not-pointing-here");
    }

    #[tokio::test]
    async fn the_proof_asks_only_the_public_address_of_the_name() {
        let argv = proof_argv("a.test", "2606:4700::9".parse().unwrap(), "f00");
        let pins: Vec<&str> = argv
            .windows(2)
            .filter(|w| w[0] == "--connect-to")
            .map(|w| w[1].as_str())
            .collect();
        // The last one takes every other name and port, also those of a redirect.
        assert_eq!(
            pins,
            [
                "a.test:80:[2606:4700::9]:80",
                "a.test:443:[2606:4700::9]:443",
                "::127.0.0.1:1"
            ]
        );
        assert_eq!(
            argv.last().unwrap(),
            "http://a.test/.well-known/acme-challenge/f00"
        );
        let dir = crate::test_dir::TestDir::new("xpanel-autossl-proof");
        let (state, _db) = crate::routes::tests::test_state(&dir);
        for inner in ["127.0.0.1", "10.0.0.5", "169.254.169.254", "::1", "fd00::5"] {
            assert!(!state.passes_on("a.test", inner.parse().unwrap()).await);
        }
    }

    #[tokio::test]
    async fn a_long_run_serves_its_certificates_on_the_way() {
        let host = FakeHost::default();
        run_over(60, &host).await;
        assert_eq!(*host.applied_at.lock().unwrap(), [25, 50, 60]);
    }

    #[tokio::test(start_paused = true)]
    async fn slow_orders_are_served_after_two_minutes() {
        let host = FakeHost {
            order_takes: Duration::from_secs(40),
            ..FakeHost::default()
        };
        run_over(7, &host).await;
        assert_eq!(*host.applied_at.lock().unwrap(), [3, 6, 7]);
    }

    #[test]
    fn the_command_for_the_servers_own_certificate_makes_both_files() {
        let dir = crate::test_dir::TestDir::new("xpanel-default-cert");
        let here = |path: &str| {
            let name = Path::new(path).file_name().unwrap();
            dir.join(name).to_string_lossy().into_owned()
        };
        let argv: Vec<String> = default_certificate_argv()
            .into_iter()
            .map(|a| match a.as_str() {
                DEFAULT_TLS_KEY | DEFAULT_TLS_CERT => here(&a),
                _ => a,
            })
            .collect();
        let made = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        let read = |path| std::fs::read_to_string(here(path)).unwrap();
        assert!(read(DEFAULT_TLS_KEY).contains("PRIVATE KEY"));
        assert!(read(DEFAULT_TLS_CERT).contains("BEGIN CERTIFICATE"));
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
            Decision::Skip(AutoSslReason::Valid)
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
        // An expiring upload is replaced by a new certificate, never overwritten.
        assert_eq!(
            decide(&d, true, &p, "u", std::slice::from_ref(&upload), now, &yes),
            Decision::Issue { reuse_id: None }
        );
        // Where root turned that off, it stays until its owner replaces it.
        let keep = AutoSslPolicy::from_value(Some(&json!({ "replaceInvalid": false })));
        assert_eq!(
            decide(
                &d,
                true,
                &keep,
                "u",
                std::slice::from_ref(&upload),
                now,
                &yes
            ),
            Decision::Skip(AutoSslReason::UploadKept)
        );
        assert_eq!(
            decide(&d, true, &keep, "u", &[upload], now, &no),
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
            Decision::Skip(AutoSslReason::Suspended)
        );

        let excl =
            AutoSslPolicy::from_value(Some(&json!({ "excludedDomains": ["S1.example.test"] })));
        assert_eq!(
            decide(&d, true, &excl, "u", &[], now, &yes),
            Decision::Skip(AutoSslReason::Excluded)
        );
        let excl_acc = AutoSslPolicy::from_value(Some(&json!({ "excludedAccounts": ["u"] })));
        assert_eq!(
            decide(&d, true, &excl_acc, "u", &[], now, &yes),
            Decision::Skip(AutoSslReason::Excluded)
        );
    }

    #[test]
    fn a_short_certificate_is_renewed_after_a_third_of_its_life() {
        let p = AutoSslPolicy::from_value(None);
        let end = "2027-01-07T00:00:00.000Z";
        let mut short = cert("c1", &["a.test"], end, CertificateSource::Acme);
        short.not_before = Some("2027-01-01T00:00:00.000Z".into());
        let at = |day: &str| parse_iso_ms(day).unwrap();
        assert!(!renewal_due(&short, &p, at("2027-01-02T00:00:00Z")));
        assert!(renewal_due(&short, &p, at("2027-01-03T00:00:01Z")));
        // A longer one follows the window of the policy.
        short.not_before = Some("2026-10-09T00:00:00.000Z".into());
        assert!(renewal_due(&short, &p, at("2026-12-20T00:00:00Z")));
        assert!(!renewal_due(&short, &p, at("2026-12-01T00:00:00Z")));
    }

    #[test]
    fn the_wildcard_of_the_domain_above_is_not_renewed_for_a_subdomain() {
        let p = AutoSslPolicy::from_value(None);
        let now = parse_iso_ms("2027-01-01T00:00:00Z").unwrap();
        let near = "2027-01-10T00:00:00.000Z";
        let above = cert(
            "w",
            &["example.test", "*.example.test"],
            near,
            CertificateSource::Acme,
        );
        let shop = domain("shop.example.test");
        assert_eq!(
            decide(&shop, true, &p, "u", &[above], now, &|_| true),
            Decision::Issue { reuse_id: None }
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
            Decision::Skip(AutoSslReason::Valid)
        );
    }
}
