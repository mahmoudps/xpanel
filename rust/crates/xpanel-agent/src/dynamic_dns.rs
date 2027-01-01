//! `/nic/update`: the dyndns2 protocol ddclient and routers speak. The API forwards the request's
//! Basic credentials, query and client address; this module checks the credential against the
//! account registry (`xpanel_state::dynamic_dns`, hash only), changes the account's own zone
//! record, applies it through the reconciler and answers `good` only after the apply succeeded.
//! Answers: `good <ip>`, `nochg <ip>`, `badauth`, `nohost`, `notfqdn`, `abuse`, `911`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::IpAddr;
use std::sync::{LazyLock, Mutex};

use serde::Deserialize;
use serde_json::json;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use xpanel_core::{AccountStatus, Result};
use xpanel_state::dynamic_dns::{
    self, DynamicDnsEntry, has_cname, is_credential_id, is_hostname, is_secret, matching_records,
    relative_name, sha256_hex,
};
use xpanel_state::{DnsRecord, DnsZoneState, MutationOptions, StateStore};

use crate::crypto_util::{base64_decode, base64_encode, constant_time_eq};
use crate::ports::PrincipalRecord;

const FAILED_AUTH_LIMIT: u32 = 10;
const FAILED_AUTH_WINDOW_MS: i64 = 300_000;
const FAILED_AUTH_SOURCES: usize = 4096;
const CHANGE_SPACING_MS: i64 = 60_000;

/// What the API forwards of one `GET /nic/update`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NicRequest {
    pub authorization: Option<String>,
    pub query: String,
    pub remote_address: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NicAnswer {
    pub status: u16,
    pub text: String,
}

fn answer(status: u16, text: impl Into<String>) -> NicAnswer {
    NicAnswer {
        status,
        text: text.into(),
    }
}

/// Failed sign-ins per client address, and the credentials with an update in flight.
#[derive(Default)]
pub struct NicGuard {
    failed: HashMap<String, (u32, i64)>,
    busy: HashSet<String>,
}

pub static NIC_GUARD: LazyLock<Mutex<NicGuard>> = LazyLock::new(|| Mutex::new(NicGuard::default()));

/// What the protocol needs from the host besides the state files.
pub trait NicHost {
    fn principal(
        &self,
        id: &str,
    ) -> impl std::future::Future<Output = Result<Option<PrincipalRecord>>> + Send;
    /// Applies the account's zone to the host; an error is a failed or rolled-back apply.
    fn apply(&self, account_id: &str) -> impl std::future::Future<Output = Result<()>> + Send;
    fn audit(
        &self,
        entry: &DynamicDnsEntry,
        ip: &str,
    ) -> impl std::future::Future<Output = ()> + Send;
}

fn ms(at: OffsetDateTime) -> i64 {
    (at.unix_timestamp_nanos() / 1_000_000) as i64
}

fn iso_ms(at: OffsetDateTime) -> String {
    let at = at.to_offset(time::UtcOffset::UTC);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        at.year(),
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute(),
        at.second(),
        at.millisecond()
    )
}

fn credentials(authorization: Option<&str>) -> Option<(String, String)> {
    let encoded = authorization?.strip_prefix("Basic ")?;
    if encoded.is_empty() || encoded.len() > 256 {
        return None;
    }
    let decoded = base64_decode(encoded)?;
    if base64_encode(&decoded) != encoded || !decoded.iter().all(|b| (0x21..=0x7e).contains(b)) {
        return None;
    }
    let text = String::from_utf8(decoded).ok()?;
    let (id, secret) = text.split_once(':')?;
    (is_credential_id(id) && is_secret(secret)).then(|| (id.to_owned(), secret.to_owned()))
}

/// `None` when the query is not exactly one `hostname` and at most one `myip`.
fn query_of(query: &str) -> Option<(String, Option<String>)> {
    let pairs: Vec<(String, String)> = url::form_urlencoded::parse(query.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let count = |key: &str| pairs.iter().filter(|(k, _)| k == key).count();
    if pairs.iter().any(|(k, _)| k != "hostname" && k != "myip")
        || count("hostname") != 1
        || count("myip") > 1
    {
        return None;
    }
    let get = |key: &str| pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
    Some((get("hostname")?, get("myip")))
}

enum Refusal {
    NoHost,
    Busy,
}

/// The owner is still the same live account with dynamic DNS in its plan.
async fn owner_ok<H: NicHost>(
    store: &StateStore,
    host: &H,
    entry: &DynamicDnsEntry,
) -> std::result::Result<(), Refusal> {
    let acc = store
        .get_account_by_id(&entry.account_id)
        .map_err(|_| Refusal::Busy)?
        .ok_or(Refusal::NoHost)?;
    if acc.username != entry.account_username
        || acc.created_at != entry.account_created_at
        || acc.status != AccountStatus::Active
    {
        return Err(Refusal::NoHost);
    }
    let principal = host
        .principal(&entry.principal_id)
        .await
        .map_err(|_| Refusal::Busy)?;
    let principal_ok = principal.is_some_and(|p| {
        p.id == entry.principal_id
            && !p.disabled
            && p.kind == "user"
            && p.account_id.as_deref() == Some(acc.id.as_str())
            && p.username == acc.username
    });
    let plan = store.get_plan(&acc.plan_id).map_err(|_| Refusal::Busy)?;
    let list = match plan {
        Some(p) => store
            .get_feature_list(&p.feature_list_id)
            .map_err(|_| Refusal::Busy)?,
        None => None,
    };
    if !principal_ok || list.is_none_or(|l| l.disabled.iter().any(|d| d == "dynamic-dns")) {
        return Err(Refusal::NoHost);
    }
    Ok(())
}

/// The bound zone: same id and owner, one record at most, no CNAME at the name.
fn bound_zone(
    store: &StateStore,
    entry: &DynamicDnsEntry,
) -> std::result::Result<DnsZoneState, Refusal> {
    let zone = store
        .get_zone(&entry.zone)
        .map_err(|_| Refusal::Busy)?
        .filter(|z| {
            z.id == entry.zone_id && z.account_id.as_deref() == Some(entry.account_id.as_str())
        })
        .ok_or(Refusal::NoHost)?;
    let found = matching_records(&zone, &entry.hostname, &entry.record_type);
    if found.len() > 1
        || found.iter().any(|r| r.id != entry.record_id)
        || has_cname(&zone, &entry.hostname)
    {
        return Err(Refusal::Busy);
    }
    Ok(zone)
}

/// Rewrites this credential in the registry, only if it still equals `seen`.
fn rewrite(
    store: &StateStore,
    seen: &DynamicDnsEntry,
    next: &DynamicDnsEntry,
) -> std::result::Result<(), Refusal> {
    let mut lease = store.acquire_writer_lease().map_err(|_| Refusal::Busy)?;
    let rows = dynamic_dns::read(store).map_err(|_| Refusal::Busy)?;
    if !rows.iter().any(|e| e == seen) {
        return Err(Refusal::Busy);
    }
    let rows = rows
        .into_iter()
        .map(|e| if e.id == next.id { next.clone() } else { e })
        .collect();
    dynamic_dns::write(store, &mut lease, rows).map_err(|_| Refusal::Busy)?;
    drop(lease);
    Ok(())
}

async fn publish<H: NicHost>(
    store: &StateStore,
    host: &H,
    entry: &DynamicDnsEntry,
    ip: &str,
    now: OffsetDateTime,
) -> std::result::Result<NicAnswer, Refusal> {
    owner_ok(store, host, entry).await?;
    let zone = bound_zone(store, entry)?;
    let found = matching_records(&zone, &entry.hostname, &entry.record_type);
    let unchanged = found.len() == 1
        && found[0]
            .content
            .parse::<IpAddr>()
            .ok()
            .map(|a| a.to_string())
            .as_deref()
            == Some(ip);
    if entry.pending_ip.as_deref().is_some_and(|p| p != ip) {
        return Err(Refusal::Busy);
    }
    if unchanged && entry.pending_ip.is_none() {
        return Ok(answer(200, format!("nochg {ip}")));
    }
    let mut pending = entry.clone();
    if !unchanged {
        let recent = entry.pending_ip.is_none()
            && entry
                .last_changed_at
                .as_deref()
                .and_then(|at| OffsetDateTime::parse(at, &Rfc3339).ok())
                .is_some_and(|at| ms(now) - ms(at) < CHANGE_SPACING_MS);
        if recent {
            return Ok(answer(429, "abuse"));
        }
        // The attempt is saved before the zone: a crash cannot skip the spacing or read as nochg.
        pending.last_changed_at = Some(iso_ms(now));
        pending.pending_ip = Some(ip.to_owned());
        rewrite(store, entry, &pending)?;
        let mut next = zone.clone();
        let record = DnsRecord {
            id: entry.record_id.clone(),
            zone: zone.name.clone(),
            name: relative_name(&zone.name, &entry.hostname),
            r#type: dynamic_dns::record_type(&entry.record_type).ok_or(Refusal::Busy)?,
            ttl: found.first().map_or(300, |r| r.ttl),
            content: ip.to_owned(),
            priority: None,
        };
        if found.is_empty() {
            next.records.push(record);
        } else {
            next.records
                .iter_mut()
                .filter(|r| r.id == entry.record_id)
                .for_each(|r| *r = record.clone());
        }
        next.serial = if zone.serial == u32::MAX {
            1
        } else {
            zone.serial + 1
        };
        // Checked again right before the write: the zone may have changed meanwhile.
        if bound_zone(store, entry)? != zone {
            return Err(Refusal::Busy);
        }
        store
            .upsert_zone(&next, &MutationOptions::default())
            .map_err(|_| Refusal::Busy)?;
    }
    host.apply(&entry.account_id)
        .await
        .map_err(|_| Refusal::Busy)?;
    let done = DynamicDnsEntry {
        pending_ip: None,
        ..pending.clone()
    };
    rewrite(store, &pending, &done)?;
    host.audit(entry, ip).await;
    Ok(answer(200, format!("good {ip}")))
}

/// One dyndns2 update.
pub async fn update<H: NicHost>(
    store: &StateStore,
    host: &H,
    guard: &Mutex<NicGuard>,
    req: &NicRequest,
    now: OffsetDateTime,
) -> NicAnswer {
    let at = ms(now);
    let source = req
        .remote_address
        .as_deref()
        .and_then(|a| a.parse::<IpAddr>().ok())
        .map_or_else(|| "unknown".to_owned(), |a| a.to_string());
    {
        let mut g = guard.lock().unwrap_or_else(|p| p.into_inner());
        g.failed.retain(|_, (_, until)| *until > at);
        let blocked = g
            .failed
            .get(&source)
            .is_some_and(|(n, _)| *n >= FAILED_AUTH_LIMIT)
            || (g.failed.len() >= FAILED_AUTH_SOURCES && !g.failed.contains_key(&source));
        if blocked {
            return answer(429, "abuse");
        }
    }
    let bad_auth = || {
        let mut g = guard.lock().unwrap_or_else(|p| p.into_inner());
        let slot = g
            .failed
            .entry(source.clone())
            .or_insert((0, at + FAILED_AUTH_WINDOW_MS));
        slot.0 += 1;
        answer(401, "badauth")
    };
    let Some((id, secret)) = credentials(req.authorization.as_deref()) else {
        return bad_auth();
    };
    let Ok(rows) = dynamic_dns::read(store) else {
        return answer(503, "911");
    };
    let entry = rows.into_iter().find(|e| e.id == id);
    let stored = entry
        .as_ref()
        .map_or("0".repeat(64), |e| e.secret_hash.clone());
    if !constant_time_eq(sha256_hex(&secret).as_bytes(), stored.as_bytes()) {
        return bad_auth();
    }
    let Some(entry) = entry else {
        return bad_auth();
    };
    let Some((hostname, myip)) = query_of(&req.query) else {
        return answer(200, "notfqdn");
    };
    if !is_hostname(&hostname) {
        return answer(200, "notfqdn");
    }
    if hostname != entry.hostname {
        return answer(200, "nohost");
    }
    let ip = myip
        .or_else(|| req.remote_address.clone())
        .and_then(|raw| raw.parse::<IpAddr>().ok())
        .filter(|a| a.is_ipv4() == (entry.record_type == "A"));
    let Some(ip) = ip.map(|a| a.to_string()) else {
        return answer(200, "notfqdn");
    };
    if !guard
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .busy
        .insert(id.clone())
    {
        return answer(503, "911");
    }
    let out = publish(store, host, &entry, &ip, now).await;
    guard
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .busy
        .remove(&id);
    match out {
        Ok(done) => done,
        Err(Refusal::NoHost) => answer(200, "nohost"),
        Err(Refusal::Busy) => answer(503, "911"),
    }
}

/// The host side: principals from the control database, the reconciler, the audit log.
pub struct AgentNicHost<'a>(pub &'a crate::routes::AgentAppState);

impl NicHost for AgentNicHost<'_> {
    async fn principal(&self, id: &str) -> Result<Option<PrincipalRecord>> {
        self.0.db.get_principal(id).await
    }

    async fn apply(&self, account_id: &str) -> Result<()> {
        let scope = crate::ports::LiveEventScope {
            account_id: Some(account_id.to_owned()),
            reseller_id: None,
        };
        self.0
            .reconciler
            .reconcile_async(false, "system:dynamic-dns", scope)
            .await?;
        Ok(())
    }

    async fn audit(&self, entry: &DynamicDnsEntry, ip: &str) {
        let detail = BTreeMap::from([
            ("type".to_owned(), json!(entry.record_type)),
            ("address".to_owned(), json!(ip)),
        ]);
        let _ = self
            .0
            .db
            .append_audit(xpanel_db::NewAuditEntry {
                actor: entry.account_username.clone(),
                action: "dns.dynamic.updated".to_owned(),
                target: format!("dns:{}", entry.hostname),
                detail,
                outcome: xpanel_core::AuditOutcome::Ok,
                principal_id: Some(entry.principal_id.clone()),
                ip: None,
            })
            .await;
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use xpanel_core::{FpmMode, Limit, PhpHandler, PlanCaps, ResourceLimits, ShellAccess};
    use xpanel_state::{
        DnsRecordType, FpmSettings, NewAccount, NewFeatureList, NewPlan, PhpSettings,
        StateStoreConfig,
    };

    const SECRET: &str = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQ";
    const ID: &str = "ddns_AAAAAAAAAAAAAAAAAAAAAA";

    struct Host {
        principal: PrincipalRecord,
        applied: Mutex<u32>,
    }

    impl NicHost for Host {
        async fn principal(&self, id: &str) -> Result<Option<PrincipalRecord>> {
            Ok((id == self.principal.id).then(|| self.principal.clone()))
        }
        async fn apply(&self, _: &str) -> Result<()> {
            *self.applied.lock().unwrap() += 1;
            Ok(())
        }
        async fn audit(&self, _: &DynamicDnsEntry, _: &str) {}
    }

    /// A store that holds the account alice with its site alice.example.com.
    pub(crate) fn account_store() -> (
        crate::test_dir::TestDir,
        StateStore,
        xpanel_state::StoredAccount,
    ) {
        let dir = crate::test_dir::TestDir::new("xpanel-nic");
        let store = StateStore::new(StateStoreConfig {
            root: dir.to_path_buf(),
            state_gid: None,
        });
        let opts = MutationOptions::default();
        store
            .save_server_settings(
                &serde_json::from_value(serde_json::json!({
                    "hostname": "panel.example.test",
                    "nameservers": ["ns1.example.test", "ns2.example.test"],
                    "adminEmail": "admin@example.test",
                    "engine": "apache", "apacheMpm": "itk", "panelPort": 2087, "sshPort": 22,
                    "nginx": { "workerProcesses": "auto", "workerConnections": 1024, "workerRlimitNofile": 65535, "multiAccept": true, "keepaliveTimeoutSec": 65 },
                    "apache": { "startServers": 2, "minSpareServers": 2, "maxSpareServers": 5, "maxRequestWorkers": 150, "maxConnectionsPerChild": 1000, "serverLimit": 150 },
                    "backendPort": 8080, "backendTlsPort": 8443,
                }))
                .unwrap(),
                None,
                &opts,
            )
            .expect("server settings");
        let fl = store
            .create_feature_list(
                &NewFeatureList {
                    name: "all".into(),
                    owner_id: None,
                    disabled: vec![],
                },
                &opts,
            )
            .unwrap();
        let bounded = Limit::Bounded(10);
        let plan = store
            .create_plan(
                &NewPlan {
                    name: "basic".into(),
                    owner_id: None,
                    feature_list_id: fl.id,
                    resources: ResourceLimits {
                        disk_mb: Limit::Unlimited,
                        bandwidth_mb_month: Limit::Unlimited,
                        io_read_bps: Limit::Unlimited,
                        io_write_bps: Limit::Unlimited,
                        io_read_iops: Limit::Unlimited,
                        io_write_iops: Limit::Unlimited,
                        memory_mb: Limit::Unlimited,
                        max_processes: Limit::Unlimited,
                        cpu_percent: Limit::Unlimited,
                    },
                    caps: PlanCaps {
                        addon_domains: bounded,
                        alias_domains: bounded,
                        subdomains: bounded,
                        mailboxes: bounded,
                        forwarders: bounded,
                        mailing_lists: bounded,
                        ftp_accounts: bounded,
                        databases: bounded,
                        php_workers: bounded,
                    },
                    dedicated_ip: false,
                    shell: ShellAccess::None,
                    default_mailbox_quota_mb: bounded,
                    enforce_bandwidth: None,
                    updated_at: None,
                    updated_by: None,
                },
                &opts,
            )
            .unwrap();
        let (acc, _) = store
            .create_account(
                &NewAccount {
                    username: "alice".into(),
                    primary_domain: "alice.example.com".into(),
                    plan_id: plan.id,
                    owner_id: None,
                    contact_email: "alice@example.com".into(),
                    ipv4: Some("192.0.2.10".into()),
                    ipv6: None,
                    extra_ips: None,
                    shell: ShellAccess::None,
                    home_base: None,
                    php: PhpSettings {
                        version: "8.3".into(),
                        handler: PhpHandler::Fpm,
                        fpm: FpmSettings {
                            mode: FpmMode::Ondemand,
                            max_children: 4,
                            start_servers: 2,
                            min_spare_servers: 1,
                            max_spare_servers: 3,
                            max_requests: 500,
                            process_idle_timeout_sec: 10,
                        },
                        ini: BTreeMap::new(),
                        disabled_functions: Vec::new(),
                        slow_log_seconds: None,
                    },
                },
                &opts,
            )
            .unwrap();
        (dir, store, acc)
    }

    fn seeded() -> (crate::test_dir::TestDir, StateStore, Host) {
        let (dir, store, acc) = account_store();
        let opts = MutationOptions::default();
        let zone = DnsZoneState {
            id: uuid::Uuid::new_v4().to_string(),
            account_id: Some(acc.id.clone()),
            name: "dyn.example.com".into(),
            serial: 7,
            records: vec![],
            replica: None,
        };
        store.upsert_zone(&zone, &opts).unwrap();
        let principal_id = uuid::Uuid::new_v4().to_string();
        let at = "2026-12-16T00:00:00.000Z".to_owned();
        let entry = DynamicDnsEntry {
            id: ID.into(),
            account_id: acc.id.clone(),
            account_username: "alice".into(),
            account_created_at: acc.created_at.clone(),
            principal_id: principal_id.clone(),
            zone: zone.name.clone(),
            zone_id: zone.id.clone(),
            hostname: "home.dyn.example.com".into(),
            record_type: "A".into(),
            record_id: uuid::Uuid::new_v4().to_string(),
            description: String::new(),
            secret_hash: sha256_hex(SECRET),
            created_at: at.clone(),
            updated_at: at,
            last_changed_at: None,
            pending_ip: None,
        };
        let mut lease = store.acquire_writer_lease().unwrap();
        dynamic_dns::write(&store, &mut lease, vec![entry]).unwrap();
        drop(lease);
        let host = Host {
            principal: PrincipalRecord {
                id: principal_id,
                username: "alice".into(),
                kind: "user".into(),
                account_id: Some(acc.id),
                disabled: false,
            },
            applied: Mutex::new(0),
        };
        (dir, store, host)
    }

    fn request(secret: &str, query: &str) -> NicRequest {
        NicRequest {
            authorization: Some(format!(
                "Basic {}",
                base64_encode(format!("{ID}:{secret}").as_bytes())
            )),
            query: query.into(),
            remote_address: Some("203.0.113.9".into()),
        }
    }

    #[tokio::test]
    async fn the_dyndns2_answers_follow_the_saved_credential_and_change_the_zone() {
        let (_dir, store, host) = seeded();
        let guard = Mutex::new(NicGuard::default());
        let t0 = OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap();
        let wrong = "x".repeat(43);
        let bad = update(
            &store,
            &host,
            &guard,
            &request(&wrong, "hostname=home.dyn.example.com"),
            t0,
        )
        .await;
        assert_eq!(bad, answer(401, "badauth"));
        let none = update(&store, &host, &guard, &NicRequest::default(), t0).await;
        assert_eq!(none, answer(401, "badauth"));
        let other = update(
            &store,
            &host,
            &guard,
            &request(SECRET, "hostname=www.dyn.example.com"),
            t0,
        )
        .await;
        assert_eq!(other, answer(200, "nohost"));
        let extra = update(
            &store,
            &host,
            &guard,
            &request(SECRET, "hostname=home.dyn.example.com&x=1"),
            t0,
        )
        .await;
        assert_eq!(extra, answer(200, "notfqdn"));
        assert_eq!(*host.applied.lock().unwrap(), 0);

        let good = update(
            &store,
            &host,
            &guard,
            &request(SECRET, "hostname=home.dyn.example.com&myip=198.51.100.20"),
            t0,
        )
        .await;
        assert_eq!(good, answer(200, "good 198.51.100.20"));
        let zone = store.get_zone("dyn.example.com").unwrap().unwrap();
        assert_eq!(zone.serial, 8);
        let rec = &zone.records[0];
        assert_eq!(
            (rec.name.as_str(), rec.r#type, rec.content.as_str()),
            ("home", DnsRecordType::A, "198.51.100.20")
        );
        let saved = dynamic_dns::read(&store).unwrap();
        assert_eq!(
            (
                saved[0].pending_ip.as_deref(),
                saved[0].last_changed_at.is_some()
            ),
            (None, true)
        );
        assert_eq!(*host.applied.lock().unwrap(), 1);

        let same = update(
            &store,
            &host,
            &guard,
            &request(SECRET, "hostname=home.dyn.example.com&myip=198.51.100.20"),
            t0,
        )
        .await;
        assert_eq!(same, answer(200, "nochg 198.51.100.20"));
        // A new address within a minute is throttled; the client address is used without myip.
        let soon = update(
            &store,
            &host,
            &guard,
            &request(SECRET, "hostname=home.dyn.example.com"),
            t0 + time::Duration::seconds(5),
        )
        .await;
        assert_eq!(soon, answer(429, "abuse"));
        let later = update(
            &store,
            &host,
            &guard,
            &request(SECRET, "hostname=home.dyn.example.com"),
            t0 + time::Duration::minutes(2),
        )
        .await;
        assert_eq!(later, answer(200, "good 203.0.113.9"));
        assert_eq!(
            store.get_zone("dyn.example.com").unwrap().unwrap().records[0].content,
            "203.0.113.9"
        );

        for _ in 0..FAILED_AUTH_LIMIT {
            update(
                &store,
                &host,
                &guard,
                &request(&wrong, "hostname=home.dyn.example.com"),
                t0,
            )
            .await;
        }
        let locked = update(
            &store,
            &host,
            &guard,
            &request(SECRET, "hostname=home.dyn.example.com"),
            t0,
        )
        .await;
        assert_eq!(locked, answer(429, "abuse"));
    }
}
