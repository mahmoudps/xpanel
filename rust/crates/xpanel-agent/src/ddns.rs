//! Server dynamic DNS client: the saved records (`server/ddns.json`, root-only 0600, it
//! holds provider credentials), the check settings, and the cycle that reads this server's public
//! address and sends it to each record's provider: a zone on this server, Cloudflare or a
//! dyndns2 service. A record is sent only when the address differs from the one it last accepted;
//! the outcome of every record is kept in `server/ddns-status.json`.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use time::OffsetDateTime;
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_state::dynamic_dns::{has_cname, matching_records, relative_name};
use xpanel_state::monitoring_alerts::https_target;
use xpanel_state::{DnsRecord, DnsRecordType, MutationOptions, StateStore};

use crate::alerts::{HttpsRequest, SendError};
use crate::crypto_util::{base64_encode, sha256_hex};
use crate::error::xpanel_err;
use crate::schedulers::iso;
use crate::state_store::{atomic_write_json, atomic_write_root_only, read_json_if_exists};

pub const DDNS_FILE: &str = "ddns.json";
pub const DDNS_STATUS_FILE: &str = "ddns-status.json";
/// The scheduler wakes every minute; a cycle runs once `intervalMinutes` have passed.
pub const DDNS_INTERVAL_SECS: u64 = 60;
const RECORD_LIMIT: usize = 16;
const CLOUDFLARE_API: &str = "https://api.cloudflare.com/client/v4";
const PROVIDERS: [&str; 3] = ["local", "cloudflare", "dyndns2"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DdnsRecord {
    pub id: String,
    pub hostname: String,
    pub provider: String,
    pub server: String,
    pub username: String,
    pub secret: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DdnsSettings {
    pub interval_minutes: u32,
    pub ip_source: String,
    pub records: Vec<DdnsRecord>,
}

impl Default for DdnsSettings {
    fn default() -> Self {
        Self {
            interval_minutes: 10,
            ip_source: "https://api.ipify.org".to_owned(),
            records: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DdnsStatus {
    pub checked_at: Option<String>,
    pub ip: Option<String>,
    /// Per record: `{ip, at}` once accepted, or `{error, at}`.
    pub records: BTreeMap<String, Value>,
}

static FILE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static CYCLE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn invalid(reason: &str, message: &str) -> XpanelError {
    let mut err = xpanel_err(ErrorCode::Validation, message);
    err.detail.insert("reason".to_owned(), json!(reason));
    err.detail.insert("stateChanged".to_owned(), json!(false));
    err
}

fn line_ok(v: &str, max: usize) -> bool {
    v.chars().count() <= max && !v.chars().any(char::is_control)
}

fn https_ok(v: &str) -> bool {
    v.len() <= 2000 && https_target(v).is_some()
}

/// One record from the request; an empty or omitted secret keeps `previous`'s.
fn record_of(
    body: &Map<String, Value>,
    id: &str,
    previous: Option<&DdnsRecord>,
) -> Result<DdnsRecord> {
    const KEYS: [&str; 6] = [
        "expectedRevision",
        "hostname",
        "provider",
        "server",
        "username",
        "secret",
    ];
    if body.keys().any(|k| !KEYS.contains(&k.as_str())) {
        return Err(invalid(
            "ddns_record_invalid",
            "unknown field in the record",
        ));
    }
    let text = |k: &str| body.get(k).and_then(Value::as_str).unwrap_or("");
    let provider = text("provider");
    if !PROVIDERS.contains(&provider) {
        return Err(invalid(
            "ddns_provider_invalid",
            "the provider is local, cloudflare or dyndns2",
        ));
    }
    let hostname = xpanel_core::validation::validate_domain_name(text("hostname"))
        .map_err(|_| invalid("ddns_hostname_invalid", "a host name is required"))?;
    let mut secret = text("secret").to_owned();
    if secret.is_empty() {
        secret = previous.map(|p| p.secret.clone()).unwrap_or_default();
    }
    if !line_ok(&secret, 256) {
        return Err(invalid(
            "ddns_secret_invalid",
            "credentials are one line of at most 256 characters",
        ));
    }
    if provider != "local" && secret.is_empty() {
        return Err(invalid(
            "ddns_secret_invalid",
            "this provider needs credentials",
        ));
    }
    let (server, username) = if provider == "dyndns2" {
        let (server, username) = (text("server"), text("username"));
        if !https_ok(server) {
            return Err(invalid(
                "ddns_server_invalid",
                "the update URL must be an https URL",
            ));
        }
        if username.is_empty() || username.contains(':') || !line_ok(username, 128) {
            return Err(invalid(
                "ddns_secret_invalid",
                "a user name without a colon is required",
            ));
        }
        (server.to_owned(), username.to_owned())
    } else {
        (String::new(), String::new())
    };
    Ok(DdnsRecord {
        id: id.to_owned(),
        hostname,
        provider: provider.to_owned(),
        server,
        username,
        secret: if provider == "local" {
            String::new()
        } else {
            secret
        },
    })
}

fn check(state: &DdnsSettings) -> Result<()> {
    if !(5..=1440).contains(&state.interval_minutes) {
        return Err(invalid(
            "ddns_interval_invalid",
            "the check interval is 5 to 1440 minutes",
        ));
    }
    if !https_ok(&state.ip_source) {
        return Err(invalid(
            "ddns_source_invalid",
            "the address source must be an https URL",
        ));
    }
    if state.records.len() > RECORD_LIMIT {
        return Err(invalid("ddns_invalid", "at most 16 records"));
    }
    let mut names = std::collections::BTreeSet::new();
    if !state
        .records
        .iter()
        .all(|r| names.insert(r.hostname.clone()))
    {
        return Err(invalid(
            "ddns_hostname_invalid",
            "each host name may be listed once",
        ));
    }
    Ok(())
}

/// The saved settings and their revision: the digest of the file as saved, or of nothing.
pub fn load(server_dir: &Path) -> Result<(DdnsSettings, String)> {
    let path = server_dir.join(DDNS_FILE);
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => Some(raw),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => {
            return Err(xpanel_err(
                ErrorCode::ServiceUnavailable,
                "the dynamic DNS settings cannot be read",
            ));
        }
    };
    let revision = sha256_hex(format!("ddns:{}", raw.as_deref().unwrap_or("")).as_bytes());
    let state = match raw {
        None => DdnsSettings::default(),
        Some(raw) => serde_json::from_str::<DdnsSettings>(&raw)
            .ok()
            .filter(|s| check(s).is_ok())
            .ok_or_else(|| {
                let mut err = xpanel_err(
                    ErrorCode::PreconditionFailed,
                    "the saved setting is invalid; restore it before changing it",
                );
                err.detail
                    .insert("reason".to_owned(), json!("server_setting_invalid"));
                err
            })?,
    };
    Ok((state, revision))
}

fn expected(body: &Map<String, Value>, current: &str) -> Result<()> {
    let given = body
        .get("expectedRevision")
        .and_then(Value::as_str)
        .filter(|r| r.len() == 64 && r.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| invalid("revision_required", "the observed revision is required"))?;
    if given != current {
        let mut err = xpanel_err(
            ErrorCode::Conflict,
            "the dynamic DNS settings changed; reload before saving",
        );
        err.detail.insert("stateChanged".to_owned(), json!(false));
        return Err(err);
    }
    Ok(())
}

fn save(server_dir: &Path, state: &DdnsSettings) -> Result<String> {
    check(state)?;
    let text = serde_json::to_string_pretty(state).unwrap_or_default() + "\n";
    atomic_write_root_only(&server_dir.join(DDNS_FILE), text.as_bytes())?;
    Ok(sha256_hex(format!("ddns:{text}").as_bytes()))
}

fn public_record(r: &DdnsRecord) -> Value {
    json!({
        "id": r.id,
        "hostname": r.hostname,
        "provider": r.provider,
        "server": r.server,
        "username": r.username,
        "secret": "",
        "secretSet": !r.secret.is_empty(),
    })
}

pub fn read_status(server_dir: &Path) -> DdnsStatus {
    read_json_if_exists(&server_dir.join(DDNS_STATUS_FILE))
        .ok()
        .flatten()
        .unwrap_or_default()
}

fn new_id() -> String {
    let seed = format!(
        "{}:{:?}",
        uuid::Uuid::new_v4(),
        std::time::SystemTime::now()
    );
    sha256_hex(seed.as_bytes())[..12].to_owned()
}

/// `/host/ddns` and `/host/ddns/{id}`: the record list, create, update and delete.
pub fn records(server_dir: &Path, method: &str, id: Option<&str>, body: &Value) -> Result<Value> {
    let _guard = FILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (state, revision) = load(server_dir)?;
    if method == "GET" && id.is_none() {
        let rows: Vec<Value> = state.records.iter().map(public_record).collect();
        return Ok(
            json!({ "revision": revision, "rows": rows, "status": read_status(server_dir) }),
        );
    }
    let empty = Map::new();
    let body = body.as_object().unwrap_or(&empty);
    expected(body, &revision)?;
    let position = id.map(|id| state.records.iter().position(|r| r.id == id));
    let mut next = state.clone();
    let id = match (method, position) {
        ("POST", None) => {
            if state.records.len() >= RECORD_LIMIT {
                let mut err = xpanel_err(ErrorCode::LimitExceeded, "the list is full");
                err.detail
                    .insert("reason".to_owned(), json!("host_tool_limit"));
                return Err(err);
            }
            let row = record_of(body, &new_id(), None)?;
            next.records.push(row.clone());
            Some(row.id)
        }
        ("PUT", Some(Some(at))) => {
            let row = record_of(body, &state.records[at].id, Some(&state.records[at]))?;
            next.records[at] = row.clone();
            Some(row.id)
        }
        ("DELETE", Some(Some(at))) => {
            next.records.remove(at);
            None
        }
        _ => {
            let mut err = xpanel_err(ErrorCode::NotFound, "no saved item has that id");
            err.detail
                .insert("reason".to_owned(), json!("host_tool_unknown"));
            return Err(err);
        }
    };
    let revision = save(server_dir, &next)?;
    let mut out = json!({ "revision": revision, "reconcile": null });
    if let Some(id) = id {
        out["id"] = json!(id);
    }
    Ok(out)
}

/// `/host/ddns-settings`: the check interval and the address source.
pub fn settings(server_dir: &Path, method: &str, body: &Value) -> Result<Value> {
    let _guard = FILE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (state, revision) = load(server_dir)?;
    if method == "GET" {
        return Ok(
            json!({ "revision": revision, "intervalMinutes": state.interval_minutes, "ipSource": state.ip_source }),
        );
    }
    let empty = Map::new();
    let body = body.as_object().unwrap_or(&empty);
    if body
        .keys()
        .any(|k| !["expectedRevision", "intervalMinutes", "ipSource"].contains(&k.as_str()))
    {
        return Err(invalid(
            "ddns_invalid",
            "only intervalMinutes and ipSource are saved here",
        ));
    }
    expected(body, &revision)?;
    let interval = body
        .get("intervalMinutes")
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        })
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| {
            invalid(
                "ddns_interval_invalid",
                "the check interval is 5 to 1440 minutes",
            )
        })?;
    let source = body
        .get("ipSource")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let next = DdnsSettings {
        interval_minutes: interval,
        ip_source: source.to_owned(),
        records: state.records,
    };
    Ok(json!({ "revision": save(server_dir, &next)?, "reconcile": null }))
}

/// What a cycle needs from the host: HTTPS through curl, and a reconcile after a zone edit.
pub trait DdnsHost {
    fn https(
        &self,
        req: &HttpsRequest<'_>,
    ) -> impl std::future::Future<Output = std::result::Result<(u16, String), SendError>> + Send;
    fn apply(&self) -> impl std::future::Future<Output = Result<()>> + Send;
}

/// The provider request for one record, with its credentials only in the headers.
pub fn dyndns2_request(record: &DdnsRecord, ip: &str) -> (String, Vec<(String, String)>) {
    let sep = if record.server.contains('?') {
        '&'
    } else {
        '?'
    };
    let url = format!(
        "{}{sep}hostname={}&myip={ip}",
        record.server, record.hostname
    );
    let basic = base64_encode(format!("{}:{}", record.username, record.secret).as_bytes());
    (
        url,
        vec![("Authorization".to_owned(), format!("Basic {basic}"))],
    )
}

pub fn cloudflare_headers(record: &DdnsRecord, with_body: bool) -> Vec<(String, String)> {
    let mut headers = vec![
        (
            "Authorization".to_owned(),
            format!("Bearer {}", record.secret),
        ),
        ("Accept".to_owned(), "application/json".to_owned()),
    ];
    if with_body {
        headers.push(("Content-Type".to_owned(), "application/json".to_owned()));
    }
    headers
}

async fn cloudflare_call<H: DdnsHost>(
    host: &H,
    record: &DdnsRecord,
    method: &str,
    path: &str,
    body: Option<&Value>,
) -> std::result::Result<Value, &'static str> {
    let text = body.map(Value::to_string);
    let headers = cloudflare_headers(record, body.is_some());
    let url = format!("{CLOUDFLARE_API}{path}");
    let req = HttpsRequest {
        method,
        url: &url,
        headers: &headers,
        body: text.as_deref(),
    };
    let (_, answer) = host
        .https(&req)
        .await
        .map_err(|_| "ddns_provider_unreachable")?;
    serde_json::from_str::<Value>(&answer)
        .ok()
        .filter(|v| v["success"] == json!(true))
        .ok_or("ddns_provider_refused")
}

fn first_id(v: &Value) -> Option<String> {
    v["result"][0]["id"]
        .as_str()
        .filter(|id| {
            !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric())
        })
        .map(str::to_owned)
}

async fn update_cloudflare<H: DdnsHost>(
    host: &H,
    record: &DdnsRecord,
    ip: &str,
    rtype: &str,
) -> std::result::Result<(), &'static str> {
    let labels: Vec<&str> = record.hostname.split('.').collect();
    let mut zone_id = None;
    for start in 0..labels.len().saturating_sub(1) {
        let found = cloudflare_call(
            host,
            record,
            "GET",
            &format!("/zones?name={}", labels[start..].join(".")),
            None,
        )
        .await?;
        zone_id = first_id(&found);
        if zone_id.is_some() {
            break;
        }
    }
    let zone_id = zone_id.ok_or("ddns_zone_unknown")?;
    let rows = cloudflare_call(
        host,
        record,
        "GET",
        &format!(
            "/zones/{zone_id}/dns_records?type={rtype}&name={}",
            record.hostname
        ),
        None,
    )
    .await?;
    let body = json!({ "type": rtype, "name": record.hostname, "content": ip, "ttl": 300 });
    match first_id(&rows) {
        Some(existing) => {
            cloudflare_call(
                host,
                record,
                "PATCH",
                &format!("/zones/{zone_id}/dns_records/{existing}"),
                Some(&body),
            )
            .await?
        }
        None => {
            cloudflare_call(
                host,
                record,
                "POST",
                &format!("/zones/{zone_id}/dns_records"),
                Some(&body),
            )
            .await?
        }
    };
    Ok(())
}

async fn update_dyndns2<H: DdnsHost>(
    host: &H,
    record: &DdnsRecord,
    ip: &str,
) -> std::result::Result<(), &'static str> {
    let (url, headers) = dyndns2_request(record, ip);
    let req = HttpsRequest {
        method: "GET",
        url: &url,
        headers: &headers,
        body: None,
    };
    let (_, answer) = host
        .https(&req)
        .await
        .map_err(|_| "ddns_provider_unreachable")?;
    let word = answer.split_whitespace().next().unwrap_or("");
    if word == "good" || word == "nochg" {
        Ok(())
    } else {
        Err("ddns_provider_refused")
    }
}

/// A zone on this server: the longest zone the name is in, one address record set to `ip`.
async fn update_local<H: DdnsHost>(
    host: &H,
    store: &StateStore,
    record: &DdnsRecord,
    ip: &str,
    rtype: &str,
) -> std::result::Result<(), &'static str> {
    let zones = store.list_zones(None).map_err(|_| "ddns_zone_unknown")?;
    let mut zone = zones
        .into_iter()
        .filter(|z| record.hostname == z.name || record.hostname.ends_with(&format!(".{}", z.name)))
        .max_by_key(|z| z.name.len())
        .ok_or("ddns_zone_unknown")?;
    let found: Vec<String> = matching_records(&zone, &record.hostname, rtype)
        .iter()
        .map(|r| r.id.clone())
        .collect();
    if found.len() > 1 || has_cname(&zone, &record.hostname) {
        return Err("ddns_record_ambiguous");
    }
    let name = relative_name(&zone.name, &record.hostname);
    match found.first() {
        Some(id) => zone
            .records
            .iter_mut()
            .filter(|r| &r.id == id)
            .for_each(|r| r.content = ip.to_owned()),
        None => zone.records.push(DnsRecord {
            id: uuid::Uuid::new_v4().to_string(),
            zone: zone.name.clone(),
            name,
            r#type: if rtype == "A" {
                DnsRecordType::A
            } else {
                DnsRecordType::Aaaa
            },
            ttl: 300,
            content: ip.to_owned(),
            priority: None,
        }),
    }
    zone.serial = if zone.serial == u32::MAX {
        1
    } else {
        zone.serial + 1
    };
    store
        .upsert_zone(&zone, &MutationOptions::default())
        .map_err(|_| "ddns_zone_write_failed")?;
    host.apply().await.map_err(|_| "ddns_reconcile_failed")
}

/// One check: skipped until its interval passes unless forced; `None` when no record is saved.
pub async fn run_cycle<H: DdnsHost>(
    store: &StateStore,
    host: &H,
    now: OffsetDateTime,
    force: bool,
) -> Result<Option<DdnsStatus>> {
    let _cycle = CYCLE_LOCK.lock().await;
    let server_dir = store.server_settings().base_dir().to_path_buf();
    let (state, _) = load(&server_dir)?;
    if state.records.is_empty() {
        return Ok(None);
    }
    let status = read_status(&server_dir);
    let due = status
        .checked_at
        .as_deref()
        .and_then(|at| {
            OffsetDateTime::parse(at, &time::format_description::well_known::Rfc3339).ok()
        })
        .is_none_or(|at| now - at >= time::Duration::minutes(i64::from(state.interval_minutes)));
    if !due && !force {
        return Ok(Some(status));
    }
    let at = iso(now);
    let mut next = DdnsStatus {
        checked_at: Some(at.clone()),
        ip: None,
        records: status.records.clone(),
    };
    let source = HttpsRequest {
        method: "GET",
        url: &state.ip_source,
        headers: &[],
        body: None,
    };
    let ip = match host.https(&source).await {
        Ok((200..=299, text)) => text.trim().parse::<IpAddr>().ok(),
        _ => None,
    };
    let Some(ip) = ip else {
        atomic_write_json(&server_dir.join(DDNS_STATUS_FILE), &next, 0o640)?;
        return Ok(Some(next));
    };
    let ip = ip.to_string();
    let rtype = if ip.contains(':') { "AAAA" } else { "A" };
    next.ip = Some(ip.clone());
    next.records
        .retain(|id, _| state.records.iter().any(|r| &r.id == id));
    for record in &state.records {
        if status
            .records
            .get(&record.id)
            .and_then(|v| v["ip"].as_str())
            == Some(ip.as_str())
        {
            continue;
        }
        let outcome = match record.provider.as_str() {
            "local" => update_local(host, store, record, &ip, rtype).await,
            "cloudflare" => update_cloudflare(host, record, &ip, rtype).await,
            _ => update_dyndns2(host, record, &ip).await,
        };
        let row = match outcome {
            Ok(()) => json!({ "ip": ip, "at": at }),
            Err(reason) => json!({ "error": reason, "at": at }),
        };
        next.records.insert(record.id.clone(), row);
    }
    atomic_write_json(&server_dir.join(DDNS_STATUS_FILE), &next, 0o640)?;
    Ok(Some(next))
}

/// The host side of a cycle: curl for HTTPS, the reconciler for a zone on this server.
pub struct AgentDdnsHost<'a>(pub &'a crate::routes::AgentAppState);

impl DdnsHost for AgentDdnsHost<'_> {
    async fn https(&self, req: &HttpsRequest<'_>) -> std::result::Result<(u16, String), SendError> {
        crate::alerts::https_request(&self.0.executor, req).await
    }

    async fn apply(&self) -> Result<()> {
        let outcome = self
            .0
            .reconciler
            .reconcile_async(
                false,
                "system:ddns",
                crate::ports::LiveEventScope::default(),
            )
            .await?;
        if outcome.status == "failed" {
            return Err(crate::routes::apply_failure(&outcome));
        }
        Ok(())
    }
}

/// The scheduled tick and `POST /host/ddns/check` (forced).
pub async fn tick(st: &crate::routes::AgentAppState, force: bool) -> Result<Option<DdnsStatus>> {
    let store = crate::autossl::open_store(st);
    run_cycle(&store, &AgentDdnsHost(st), OffsetDateTime::now_utc(), force).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct FakeHost {
        address: &'static str,
        calls: Mutex<Vec<String>>,
    }

    impl DdnsHost for FakeHost {
        async fn https(
            &self,
            req: &HttpsRequest<'_>,
        ) -> std::result::Result<(u16, String), SendError> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("{} {}", req.method, req.url));
            if req.url.starts_with("https://ip.example.net") {
                return Ok((200, format!("{}\n", self.address)));
            }
            if req.url.starts_with("https://dyn.example.net") {
                return Ok((200, "good 198.51.100.7".to_owned()));
            }
            Ok((403, r#"{"success":false}"#.to_owned()))
        }

        async fn apply(&self) -> Result<()> {
            Ok(())
        }
    }

    fn temp() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("xpanel-ddns-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join(xpanel_state::paths::SERVER_DIR)).unwrap();
        dir
    }

    #[test]
    fn records_are_saved_root_only_and_never_shown() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp();
        let ext = dir.join(xpanel_state::paths::SERVER_DIR);
        let view = records(&ext, "GET", None, &json!({})).unwrap();
        let rev = view["revision"].as_str().unwrap().to_owned();
        let body = json!({ "expectedRevision": rev, "hostname": "home.example.com", "provider": "dyndns2",
            "server": "https://dyn.example.net/nic/update", "username": "me", "secret": "s3cret" });
        let made = records(&ext, "POST", None, &body).unwrap();
        let id = made["id"].as_str().unwrap().to_owned();
        let file = ext.join(DDNS_FILE);
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let saved: DdnsSettings =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(saved.records[0].secret, "s3cret");
        assert_eq!(saved.records[0].id, id);
        let view = records(&ext, "GET", None, &json!({})).unwrap();
        assert!(!view.to_string().contains("s3cret"));
        assert_eq!(view["rows"][0]["secretSet"], json!(true));

        // A stale revision is refused; an empty secret keeps the saved one.
        let stale = records(
            &ext,
            "PUT",
            Some(&id),
            &json!({ "expectedRevision": rev, "hostname": "home.example.com", "provider": "local" }),
        );
        assert_eq!(stale.unwrap_err().code, ErrorCode::Conflict);
        let rev = view["revision"].as_str().unwrap();
        let put = json!({ "expectedRevision": rev, "hostname": "home.example.com", "provider": "dyndns2",
            "server": "https://dyn.example.net/nic/update", "username": "me2", "secret": "" });
        records(&ext, "PUT", Some(&id), &put).unwrap();
        let saved: DdnsSettings =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(
            (
                saved.records[0].username.as_str(),
                saved.records[0].secret.as_str()
            ),
            ("me2", "s3cret")
        );

        let rev = settings(&ext, "GET", &json!({})).unwrap()["revision"]
            .as_str()
            .unwrap()
            .to_owned();
        let http = settings(
            &ext,
            "PUT",
            &json!({ "expectedRevision": rev, "intervalMinutes": 5, "ipSource": "http://ip.example.net" }),
        );
        assert_eq!(http.unwrap_err().code, ErrorCode::Validation);
        settings(&ext, "PUT", &json!({ "expectedRevision": rev, "intervalMinutes": "15", "ipSource": "https://ip.example.net" })).unwrap();
        assert_eq!(
            settings(&ext, "GET", &json!({})).unwrap()["intervalMinutes"],
            json!(15)
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn provider_credentials_travel_only_in_the_stdin_config() {
        assert_eq!(
            crate::alerts::CURL_ARGV,
            ["/usr/bin/curl", "-q", "--config", "-"]
        );
        let dyn2 = DdnsRecord {
            id: "a".into(),
            hostname: "home.example.com".into(),
            provider: "dyndns2".into(),
            server: "https://dyn.example.net/nic/update".into(),
            username: "me".into(),
            secret: "p@ss".into(),
        };
        let (url, headers) = dyndns2_request(&dyn2, "198.51.100.7");
        assert_eq!(
            url,
            "https://dyn.example.net/nic/update?hostname=home.example.com&myip=198.51.100.7"
        );
        let req = HttpsRequest {
            method: "GET",
            url: &url,
            headers: &headers,
            body: None,
        };
        let config = crate::alerts::curl_config(
            &req,
            "dyn.example.net",
            443,
            "198.51.100.1".parse().unwrap(),
        );
        assert!(config.contains(&format!(
            "header = \"Authorization: Basic {}\"",
            base64_encode(b"me:p@ss")
        )));
        assert!(!config.contains("p@ss") && !url.contains("p@ss"));
        assert!(config.contains("request = \"GET\"") && !config.contains("data-binary"));

        let cf = DdnsRecord {
            provider: "cloudflare".into(),
            secret: "cf-TOKEN".into(),
            ..dyn2
        };
        let headers = cloudflare_headers(&cf, true);
        let body = r#"{"type":"A"}"#;
        let req = HttpsRequest {
            method: "PATCH",
            url: "https://api.cloudflare.com/client/v4/zones/z/dns_records/r",
            headers: &headers,
            body: Some(body),
        };
        let config = crate::alerts::curl_config(
            &req,
            "api.cloudflare.com",
            443,
            "104.16.132.229".parse().unwrap(),
        );
        assert!(config.contains("header = \"Authorization: Bearer cf-TOKEN\""));
        assert!(
            config.contains("request = \"PATCH\"")
                && config.contains("data-binary = \"{\\\"type\\\":\\\"A\\\"}\"")
        );
        assert!(
            config.contains("resolve = \"api.cloudflare.com:443:104.16.132.229\"")
                && config.contains("max-redirs = 0")
        );
    }

    #[tokio::test]
    async fn a_cycle_sends_only_changed_addresses_and_records_errors() {
        let dir = temp();
        let ext = dir.join(xpanel_state::paths::SERVER_DIR);
        let store = StateStore::new(xpanel_state::StateStoreConfig {
            root: dir.clone(),
            state_gid: None,
        });
        let state = DdnsSettings {
            interval_minutes: 10,
            ip_source: "https://ip.example.net/".into(),
            records: vec![
                DdnsRecord {
                    id: "dyn".into(),
                    hostname: "home.example.com".into(),
                    provider: "dyndns2".into(),
                    server: "https://dyn.example.net/nic/update".into(),
                    username: "me".into(),
                    secret: "x".into(),
                },
                DdnsRecord {
                    id: "cf".into(),
                    hostname: "cf.example.org".into(),
                    provider: "cloudflare".into(),
                    server: String::new(),
                    username: String::new(),
                    secret: "t".into(),
                },
                DdnsRecord {
                    id: "loc".into(),
                    hostname: "nowhere.example.net".into(),
                    provider: "local".into(),
                    server: String::new(),
                    username: String::new(),
                    secret: String::new(),
                },
            ],
        };
        save(&ext, &state).unwrap();
        let host = FakeHost {
            address: "198.51.100.7",
            calls: Mutex::new(Vec::new()),
        };
        let t0 = OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap();
        let done = run_cycle(&store, &host, t0, false).await.unwrap().unwrap();
        assert_eq!(done.ip.as_deref(), Some("198.51.100.7"));
        assert_eq!(done.records["dyn"]["ip"], json!("198.51.100.7"));
        assert_eq!(done.records["cf"]["error"], json!("ddns_provider_refused"));
        assert_eq!(done.records["loc"]["error"], json!("ddns_zone_unknown"));
        assert_eq!(read_status(&ext), done);

        // Not due yet: nothing is sent. Forced: the accepted record is skipped, the others retried.
        host.calls.lock().unwrap().clear();
        run_cycle(&store, &host, t0 + time::Duration::minutes(1), false)
            .await
            .unwrap();
        assert!(host.calls.lock().unwrap().is_empty());
        run_cycle(&store, &host, t0 + time::Duration::minutes(2), true)
            .await
            .unwrap();
        let calls = host.calls.lock().unwrap().clone();
        assert!(
            calls.iter().all(|c| !c.contains("dyn.example.net")),
            "{calls:?}"
        );
        assert!(
            calls.iter().any(|c| c.contains("api.cloudflare.com")),
            "{calls:?}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
