//! DNS cluster: zone copies between xPanel servers over a pinned HTTPS channel.
//!
//! The panel saves the members and seals each member's token; it unseals the tokens it needs
//! and hands them to the routes here for one request. A token travels only in the curl
//! configuration on standard input, never as an argument, and curl sends it only after the
//! member's public key matched the saved SHA-256 SPKI pin (a pinned member may be self-signed).
//! What each member last did is kept in `server/dns/cluster-runtime.json`, which holds no
//! secret and rebuilds from nothing.
//!
//! The same module answers the calls other members make to this server (`peer`): it lists the
//! zones this server is the source of, hands out their rendered text, and applies or removes a
//! member's copy. Who holds a zone decides whether a copy lands: an account zone, a zone this
//! server is the source of, or another member's copy is never overwritten, even when forced.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_os::ZoneRecordType;
use xpanel_os::crypto::{base64_encode, sha256_hex};
use xpanel_os::dns::parse_bind_zone;
use xpanel_os::dns_cluster::{
    MAX_ZONE_BYTES, PROTOCOL, member_address, member_name, member_pin, member_port, member_role,
    member_token,
};
use xpanel_state::{
    DnsRecord, DnsRecordType, DnsZoneReplica, DnsZoneState, MutationOptions, StateStore,
};

use crate::executor::LinuxHostExecutor;
use crate::routes::AgentAppState;

pub const RUNTIME: &str = "dns/cluster-runtime.json";
pub const PEER_PREFIX: &str = "/api/cluster/dns/";
/// Zone writes and removals one member gets per pass; a longer list is carried by the next run.
pub const PASS_LIMIT: usize = 64;
const MAX_REPLY_BYTES: usize = 2 * 1024 * 1024;
const CALL_SECS: u64 = 15;
const COMMIT_SECS: u64 = 180;
const CURL: &str = "/usr/bin/curl";
const STATUS_MARK: &str = "\nxpanel-cluster-status:";

/// One synchronisation or reset at a time; a second answers `cluster_sync_running`.
static BUSY: AtomicBool = AtomicBool::new(false);

fn unchanged(code: ErrorCode, message: &str, reason: Option<&str>) -> XpanelError {
    let mut err = XpanelError::new(code, message);
    err.detail.insert("stateChanged".to_owned(), json!(false));
    if let Some(r) = reason {
        err.detail.insert("reason".to_owned(), json!(r));
    }
    err
}

fn invalid(message: &str) -> XpanelError {
    unchanged(ErrorCode::Validation, message, None)
}

/// A member as one call needs it: where it is, the key it must present and the token it issued us.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub name: String,
    pub address: String,
    pub port: u16,
    pub pin: String,
    pub token: String,
    pub role: String,
}

impl Member {
    pub fn parse(v: &Value) -> Result<Self> {
        Ok(Self {
            name: member_name(&v["name"])?,
            address: member_address(&v["address"])?,
            port: member_port(&v["port"])?,
            pin: member_pin(&v["pin"])?,
            token: member_token(&v["token"])?,
            role: member_role(&v["role"])?,
        })
    }
}

/// The curl configuration, given on standard input: it carries the token and the request body.
/// The name is the TLS server name and the Host header, the connection goes to the saved
/// address, and the request is sent only after the presented key matched the pin.
pub fn curl_config(m: &Member, method: &str, path: &str, body: Option<&str>, secs: u64) -> String {
    let host = if m.address.contains(':') {
        format!("[{}]", m.address)
    } else {
        m.address.clone()
    };
    let pin: Vec<u8> = (0..m.pin.len())
        .step_by(2)
        .filter_map(|i| u8::from_str_radix(&m.pin[i..i + 2], 16).ok())
        .collect();
    let mut lines = vec![
        format!("url = \"https://{}:{}{path}\"", m.name, m.port),
        format!("resolve = \"{}:{}:{host}\"", m.name, m.port),
        format!("request = \"{method}\""),
        format!("header = \"Authorization: Bearer {}\"", m.token),
        "header = \"Accept: application/json\"".to_owned(),
        "proto = \"=https\"".to_owned(),
        "tlsv1.2".to_owned(),
        format!("pinnedpubkey = \"sha256//{}\"", base64_encode(&pin)),
        // The pinned key decides; a member's certificate may be self-signed.
        "insecure".to_owned(),
        format!("max-filesize = {MAX_REPLY_BYTES}"),
        format!("max-time = {secs}"),
        "connect-timeout = 10".to_owned(),
        "silent".to_owned(),
        "show-error".to_owned(),
        format!(
            "write-out = \"{}%{{http_code}}\"",
            STATUS_MARK.replace('\n', "\\n")
        ),
    ];
    if let Some(b) = body {
        lines.push("header = \"Content-Type: application/json\"".to_owned());
        // Quoted, so a leading '@' never names a file; JSON text has no raw line breaks.
        lines.push(format!(
            "data-binary = \"{}\"",
            b.replace('\\', "\\\\").replace('"', "\\\"")
        ));
    }
    lines.join("\n") + "\n"
}

/// What a curl exit code says about the member.
pub fn failure_of_exit(code: i32) -> &'static str {
    match code {
        28 => "timeout",
        90 => "pin_mismatch",
        35 | 51 | 53 | 54 | 58 | 59 | 60 | 66 | 77 | 80 | 82 | 83 | 91 => "tls_failed",
        63 => "bad_response",
        _ => "unreachable",
    }
}

/// The status and the JSON body of a member's reply.
pub fn parse_reply(stdout: &str) -> std::result::Result<(u16, Value), &'static str> {
    let at = stdout.rfind(STATUS_MARK).ok_or("bad_response")?;
    let status: u16 = stdout[at + STATUS_MARK.len()..]
        .trim()
        .parse()
        .map_err(|_| "bad_response")?;
    let text = stdout[..at].trim();
    let body = if text.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(text).map_err(|_| "bad_response")?
    };
    Ok((status, body))
}

// ---------------------------------------------------------------------------
// Zone copies
// ---------------------------------------------------------------------------

/// A zone as the source serves it: the records without the SOA, its serial, and their digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZoneCopy {
    pub zone: String,
    pub serial: u32,
    pub digest: String,
    pub records: Vec<(String, DnsRecordType, u32, String, Option<u16>)>,
}

fn type_name(t: DnsRecordType) -> String {
    serde_json::to_value(t)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// The record set a member serves: ids and SOA excluded, so both ends of a copy hash alike.
pub fn records_digest<'a>(
    records: impl Iterator<Item = (&'a str, String, u32, Option<u16>, &'a str)>,
) -> String {
    let mut lines: Vec<String> = records
        .map(|(name, kind, ttl, prio, content)| {
            let prio = prio.map(|p| p.to_string()).unwrap_or_default();
            format!("{name}\t{kind}\t{ttl}\t{prio}\t{content}")
        })
        .collect();
    lines.sort();
    sha256_hex(lines.join("\n").as_bytes())
}

pub fn zone_digest(z: &DnsZoneState) -> String {
    records_digest(z.records.iter().map(|r| {
        (
            r.name.as_str(),
            type_name(r.r#type),
            r.ttl,
            r.priority,
            r.content.as_str(),
        )
    }))
}

/// Parses a rendered zone under the rules of a zone import; a record the state cannot hold refuses.
pub fn zone_copy_from_text(zone: &str, text: &str) -> Result<ZoneCopy> {
    if text.len() > MAX_ZONE_BYTES {
        return Err(invalid("the zone text is too large"));
    }
    let parsed = parse_bind_zone(text, zone)?;
    if !parsed.skipped.is_empty() {
        return Err(invalid(
            "the zone text holds records this server cannot store",
        ));
    }
    let soa: Vec<_> = parsed
        .records
        .iter()
        .filter(|r| r.record_type == ZoneRecordType::Soa)
        .collect();
    if soa.len() != 1 {
        return Err(invalid("the zone text must hold exactly one SOA record"));
    }
    let serial = soa[0]
        .content
        .split_whitespace()
        .nth(2)
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|s| *s >= 1)
        .ok_or_else(|| invalid("the zone SOA serial is invalid"))?;
    let mut records = Vec::new();
    for r in parsed
        .records
        .iter()
        .filter(|r| r.record_type != ZoneRecordType::Soa)
    {
        let kind: DnsRecordType = serde_json::from_value(json!(r.record_type.as_str()))
            .map_err(|_| invalid("the zone text holds records this server cannot store"))?;
        records.push((r.name.clone(), kind, r.ttl, r.content.clone(), r.priority));
    }
    let digest = records_digest(
        records
            .iter()
            .map(|(n, k, t, c, p)| (n.as_str(), type_name(*k), *t, *p, c.as_str())),
    );
    Ok(ZoneCopy {
        zone: parsed.zone,
        serial,
        digest,
        records,
    })
}

/// RFC 1982 serial arithmetic: is `a` strictly behind `b`?
pub fn serial_behind(a: u32, b: u32) -> bool {
    let (a, b) = (u64::from(a), u64::from(b));
    a != b && ((a < b && b - a < 1 << 31) || (a > b && a - b > 1 << 31))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Write,
    Unchanged,
    Conflict(&'static str),
}

/// Who holds a zone decides whether a copy lands.
pub fn decide(
    current: Option<&DnsZoneState>,
    peer: &str,
    serial: u32,
    digest: &str,
    force: bool,
) -> Decision {
    let Some(cur) = current else {
        return Decision::Write;
    };
    let Some(rep) = cur.replica.as_ref().filter(|_| cur.account_id.is_none()) else {
        return Decision::Conflict("owned_locally");
    };
    if rep.peer != peer {
        return Decision::Conflict("other_origin");
    }
    if !force && zone_digest(cur) != rep.digest {
        return Decision::Conflict("modified_here");
    }
    if digest == rep.digest && serial == cur.serial {
        return Decision::Unchanged;
    }
    if force {
        return Decision::Write;
    }
    if serial == cur.serial {
        return Decision::Conflict("same_serial");
    }
    if serial_behind(serial, cur.serial) {
        Decision::Conflict("older_serial")
    } else {
        Decision::Write
    }
}

pub fn decide_removal(current: Option<&DnsZoneState>, peer: &str) -> Decision {
    let Some(cur) = current else {
        return Decision::Unchanged;
    };
    let Some(rep) = cur.replica.as_ref().filter(|_| cur.account_id.is_none()) else {
        return Decision::Conflict("owned_locally");
    };
    if rep.peer != peer {
        Decision::Conflict("other_origin")
    } else if zone_digest(cur) == rep.digest {
        Decision::Write
    } else {
        Decision::Conflict("modified_here")
    }
}

/// Applies one member's copy; the decision is taken again on the zone as it is right before the write.
pub fn apply_copy(
    store: &StateStore,
    peer: &str,
    copy: &ZoneCopy,
    force: bool,
    at: &str,
) -> Result<Decision> {
    let held = store.get_zone(&copy.zone)?;
    let first = decide(held.as_ref(), peer, copy.serial, &copy.digest, force);
    if first != Decision::Write {
        return Ok(first);
    }
    let next = DnsZoneState {
        id: held
            .as_ref()
            .map_or_else(|| uuid::Uuid::new_v4().to_string(), |h| h.id.clone()),
        account_id: None,
        name: copy.zone.clone(),
        serial: copy.serial,
        records: copy
            .records
            .iter()
            .map(|(name, kind, ttl, content, priority)| DnsRecord {
                id: uuid::Uuid::new_v4().to_string(),
                zone: copy.zone.clone(),
                name: name.clone(),
                r#type: *kind,
                ttl: *ttl,
                content: content.clone(),
                priority: *priority,
            })
            .collect(),
        replica: Some(DnsZoneReplica {
            peer: peer.to_owned(),
            digest: copy.digest.clone(),
            at: at.to_owned(),
        }),
    };
    let fresh = store.get_zone(&copy.zone)?;
    if fresh != held {
        let again = decide(fresh.as_ref(), peer, copy.serial, &copy.digest, force);
        if again != Decision::Write {
            return Ok(again);
        }
    }
    store.upsert_zone(&next, &MutationOptions::default())?;
    Ok(Decision::Write)
}

/// Gives a copy that another member sent to `peer`, which took that member's place: its zones come
/// from there now. A zone this server holds itself stays its own.
fn give_copy(store: &StateStore, peer: &str, zone: &str) -> Result<()> {
    match store.get_zone(zone)? {
        Some(mut held) if held.account_id.is_none() => match &mut held.replica {
            Some(copy) if copy.peer != peer => {
                copy.peer = peer.to_owned();
                store.upsert_zone(&held, &MutationOptions::default())?;
                Ok(())
            }
            _ => Ok(()),
        },
        _ => Ok(()),
    }
}

pub fn remove_copy(store: &StateStore, peer: &str, zone: &str) -> Result<Decision> {
    let decision = decide_removal(store.get_zone(zone)?.as_ref(), peer);
    if decision == Decision::Write {
        store.delete_zone(zone, &MutationOptions::default())?;
    }
    Ok(decision)
}

// ---------------------------------------------------------------------------
// Host
// ---------------------------------------------------------------------------

/// The host effects of a pass: member calls, rendered zones, DNSSEC keys, reconcile, SOA probes.
pub trait ClusterHost: Sync {
    fn call(
        &self,
        m: &Member,
        method: &'static str,
        path: &str,
        body: Option<Value>,
        secs: u64,
    ) -> impl Future<Output = std::result::Result<(u16, Value), &'static str>> + Send;
    /// The zone file PowerDNS serves, because it carries the serial and the records state does not.
    fn zone_text(&self, zone: &str) -> impl Future<Output = Option<String>> + Send;
    /// A signed zone is withheld: a member without its keys would answer unsigned under a
    /// published DS. None: the key store could not be read.
    fn signed(&self, zone: &str) -> impl Future<Output = Option<bool>> + Send;
    fn apply(&self) -> impl Future<Output = bool> + Send;
    /// The SOA serial the member answers on port 53, without recursion.
    fn soa_serial(&self, address: &str, zone: &str) -> impl Future<Output = Option<u32>> + Send;
    fn now(&self) -> String;
}

pub struct AgentClusterHost<'a>(pub &'a AgentAppState);

impl ClusterHost for AgentClusterHost<'_> {
    async fn call(
        &self,
        m: &Member,
        method: &'static str,
        path: &str,
        body: Option<Value>,
        secs: u64,
    ) -> std::result::Result<(u16, Value), &'static str> {
        let text = body.map(|b| b.to_string());
        let config = curl_config(m, method, path, text.as_deref(), secs);
        let executor = LinuxHostExecutor::with_limits((secs + 5) * 1000, MAX_REPLY_BYTES + 4096);
        let out = executor
            .run_command_input(
                &[CURL, "-q", "--config", "-"].map(str::to_owned),
                None,
                Some(config.as_bytes()),
            )
            .await
            .map_err(|_| "unreachable")?;
        if !out.ok {
            return Err(failure_of_exit(out.code));
        }
        parse_reply(&out.stdout)
    }

    async fn zone_text(&self, zone: &str) -> Option<String> {
        let zone = xpanel_core::validation::validate_domain_name(zone).ok()?;
        tokio::fs::read_to_string(format!("{}/{zone}.zone", crate::compiler::ZONE_DIR))
            .await
            .ok()
    }

    async fn signed(&self, zone: &str) -> Option<bool> {
        let run = |argv: Vec<String>| async move { self.0.executor.run_command(&argv).await };
        let config = run(crate::dns_host::current_config_argv()).await.ok()?;
        if !config.ok {
            return None;
        }
        let configured = config.stdout.lines().any(|l| {
            l.trim()
                .strip_prefix("bind-dnssec-db")
                .and_then(|r| r.trim_start().strip_prefix('='))
                .is_some_and(|v| !v.trim().is_empty())
        });
        if !configured {
            return Some(false);
        }
        let listed = run(crate::dns_host::list_keys_argv(zone)).await.ok()?;
        if !listed.ok {
            return None;
        }
        crate::dns_host::parse_key_list(&listed.stdout, zone)
            .ok()
            .map(|k| !k.is_empty())
    }

    async fn apply(&self) -> bool {
        let scope = crate::ports::LiveEventScope {
            account_id: None,
            reseller_id: None,
        };
        self.0
            .reconciler
            .reconcile_async(false, "system:dns-cluster", scope)
            .await
            .is_ok()
    }

    async fn soa_serial(&self, address: &str, zone: &str) -> Option<u32> {
        let argv = [
            crate::mail_quality::DIG,
            "+norec",
            "+short",
            "+time=2",
            "+tries=1",
            &format!("@{address}"),
            zone,
            "SOA",
        ]
        .map(str::to_owned);
        let out = self.0.executor.run_command(&argv).await.ok()?;
        out.stdout
            .lines()
            .next()?
            .split_whitespace()
            .nth(2)?
            .parse()
            .ok()
    }

    fn now(&self) -> String {
        crate::ports::now_iso_millis_utc()
    }
}

// ---------------------------------------------------------------------------
// Runtime
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ZoneAck {
    pub serial: u32,
    pub digest: String,
    pub state: String,
    pub reason: Option<String>,
    pub at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemberRuntime {
    pub state: String,
    pub failures: u64,
    pub failure_code: Option<String>,
    pub last_attempt_at: Option<String>,
    pub last_success_at: Option<String>,
    pub outage_since: Option<String>,
    /// The last pass stopped at the pass limit; the next run carries on.
    pub pending: bool,
    pub zones: BTreeMap<String, ZoneAck>,
}

impl Default for MemberRuntime {
    fn default() -> Self {
        Self {
            state: "never_contacted".into(),
            failures: 0,
            failure_code: None,
            last_attempt_at: None,
            last_success_at: None,
            outage_since: None,
            pending: true,
            zones: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Runtime {
    pub members: BTreeMap<String, MemberRuntime>,
}

/// An unreadable runtime rebuilds from nothing, which only repeats pushes.
pub fn read_runtime(store: &StateStore) -> Runtime {
    store
        .server_settings()
        .read_value_if_exists(RUNTIME)
        .ok()
        .flatten()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

fn save_runtime(store: &StateStore, runtime: &Runtime) -> Result<()> {
    store.server_settings().write_json(RUNTIME, runtime)
}

/// `GET /host/dns-cluster`: what each member last did, the zones that did not land, and this
/// server's own pin (null when it cannot be read).
pub fn view(store: &StateStore, pin: Option<String>) -> Value {
    let runtime = read_runtime(store);
    let mut members = Map::new();
    let mut conflicts = Vec::new();
    for (name, m) in &runtime.members {
        members.insert(
            name.clone(),
            json!({
                "state": m.state, "failures": m.failures, "failureCode": m.failure_code,
                "lastCheckAt": m.last_attempt_at, "lastSuccessAt": m.last_success_at,
                "outageSince": m.outage_since, "pending": m.pending, "zones": m.zones.len(),
            }),
        );
        for (zone, ack) in m.zones.iter().filter(|(_, a)| a.state != "synced") {
            if conflicts.len() < 500 {
                conflicts.push(json!({
                    "member": name, "zone": zone, "state": ack.state, "reason": ack.reason,
                    "serial": ack.serial, "observedAt": ack.at,
                }));
            }
        }
    }
    json!({ "members": members, "conflicts": conflicts, "pin": pin })
}

/// The SPKI pin of the certificate xWHM serves, which members pin for this server.
pub async fn local_pin(executor: &LinuxHostExecutor) -> Option<String> {
    let conf = tokio::fs::read_to_string(crate::service_detail::MANAGEMENT_INGRESS_CONF)
        .await
        .ok()?;
    let (cert, _) = crate::service_detail::listener_tls_paths(&conf, 2087)
        .into_iter()
        .next()?;
    let cert = tokio::fs::read_to_string(cert?).await.ok()?;
    let key = executor
        .run_command_input(
            &["/usr/bin/openssl", "x509", "-noout", "-pubkey"].map(str::to_owned),
            None,
            Some(cert.as_bytes()),
        )
        .await
        .ok()
        .filter(|o| o.ok)?;
    let spki = crate::transfer_source::pem_blocks(&key.stdout, "PUBLIC KEY")
        .into_iter()
        .next()?;
    Some(sha256_hex(&spki))
}

// ---------------------------------------------------------------------------
// Passes
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncRequest {
    pub push: bool,
    pub zone: Option<String>,
    pub include_missing: bool,
    pub force: bool,
    /// The zones this server takes from the one the members hold their copies of: nothing else is
    /// pushed with them.
    pub take_over: Option<BTreeSet<String>>,
}

impl SyncRequest {
    pub fn parse(v: &Value) -> Result<Self> {
        let zone = match &v["zone"] {
            Value::Null => None,
            z => Some(
                z.as_str()
                    .and_then(|z| xpanel_core::validation::validate_domain_name(z).ok())
                    .ok_or_else(|| invalid("the zone name is invalid"))?,
            ),
        };
        let push = match v["mode"].as_str() {
            Some("push") => true,
            Some("pull") => false,
            _ => return Err(invalid("the mode must be push or pull")),
        };
        let (Some(include_missing), Some(force)) =
            (v["includeMissing"].as_bool(), v["force"].as_bool())
        else {
            return Err(invalid("includeMissing and force must be true or false"));
        };
        if force && !(push && zone.is_some()) {
            return Err(invalid("overwriting needs one zone pushed to one member"));
        }
        let take_over = match &v["takeOver"] {
            Value::Null => None,
            zones => Some(
                serde_json::from_value::<BTreeSet<String>>(zones.clone())
                    .ok()
                    .filter(|z| push && zone.is_none() && !z.is_empty() && z.len() <= PASS_LIMIT)
                    .ok_or_else(|| invalid("a take-over names the zones it pushes"))?,
            ),
        };
        Ok(Self {
            push,
            zone,
            include_missing,
            force,
            take_over,
        })
    }
}

struct LocalZone {
    zone: String,
    serial: u32,
    digest: String,
    text: String,
}

/// Zones this server is the source of, as PowerDNS serves them. A copy held for another member
/// is never sent on. `names` holds every source zone, so a file that is missing for now never
/// reads as a removal.
async fn local_zones<H: ClusterHost>(
    store: &StateStore,
    host: &H,
) -> Result<(Vec<LocalZone>, BTreeSet<String>)> {
    let mut zones = Vec::new();
    let mut names = BTreeSet::new();
    for z in store
        .list_zones(None)?
        .into_iter()
        .filter(|z| z.replica.is_none())
    {
        names.insert(z.name.clone());
        let Some(text) = host.zone_text(&z.name).await else {
            continue;
        };
        if let Ok(copy) = zone_copy_from_text(&z.name, &text) {
            zones.push(LocalZone {
                zone: z.name,
                serial: copy.serial,
                digest: copy.digest,
                text,
            });
        }
    }
    Ok((zones, names))
}

struct Pass<'a, H: ClusterHost> {
    host: &'a H,
    threshold: u64,
}

impl<H: ClusterHost> Pass<'_, H> {
    fn failed(&self, m: &Member, state: &mut MemberRuntime, code: &'static str) {
        state.failures += 1;
        state.failure_code = Some(code.to_owned());
        state.outage_since.get_or_insert_with(|| self.host.now());
        state.pending = true;
        state.state = if state.failures >= self.threshold {
            "auto_disabled"
        } else {
            match code {
                "pin_mismatch" | "unauthorized" | "refused" => code,
                _ => "outage",
            }
        }
        .to_owned();
        tracing::warn!(member = %m.name, failure = code, "dns cluster member call failed");
    }

    fn succeeded(&self, state: &mut MemberRuntime) {
        state.state = "ok".into();
        state.failures = 0;
        state.failure_code = None;
        state.last_success_at = Some(self.host.now());
        state.outage_since = None;
    }

    /// The reply, or None after recording a member failure.
    async fn command(
        &self,
        m: &Member,
        state: &mut MemberRuntime,
        method: &'static str,
        path: &str,
        body: Option<Value>,
        secs: u64,
    ) -> Option<(u16, Value)> {
        state.last_attempt_at = Some(self.host.now());
        let path = format!("{PEER_PREFIX}{path}");
        match self.host.call(m, method, &path, body, secs).await {
            Err(code) => {
                self.failed(m, state, code);
                None
            }
            Ok((status, body)) => {
                let code = match status {
                    401 => Some("unauthorized"),
                    403 => Some("refused"),
                    0 | 500.. => Some("peer_error"),
                    _ => None,
                };
                match code {
                    Some(c) => {
                        self.failed(m, state, c);
                        None
                    }
                    None => Some((status, body)),
                }
            }
        }
    }

    async fn hello(&self, m: &Member, state: &mut MemberRuntime) -> bool {
        match self
            .command(m, state, "GET", "hello", None, CALL_SECS)
            .await
        {
            Some((200, b)) if b["protocol"] == PROTOCOL => {
                self.succeeded(state);
                true
            }
            Some(_) => {
                self.failed(m, state, "bad_response");
                false
            }
            None => false,
        }
    }

    async fn push(
        &self,
        store: &StateStore,
        m: &Member,
        state: &mut MemberRuntime,
        req: &SyncRequest,
    ) -> Result<Value> {
        let mut out = Outcome::new(&m.name);
        let (all, names) = local_zones(store, self.host).await?;
        let local: Vec<&LocalZone> = all
            .iter()
            .filter(|z| req.zone.as_ref().is_none_or(|n| *n == z.zone))
            .filter(|z| req.take_over.as_ref().is_none_or(|t| t.contains(&z.zone)))
            .collect();
        let at = self.host.now();
        let mut work = Vec::new();
        for z in &local {
            match state.zones.get(&z.zone) {
                Some(a) if a.digest == z.digest && a.serial == z.serial && a.state == "synced" => {
                    out.unchanged += 1
                }
                _ => work.push(*z),
            }
        }
        let removals: Vec<String> = if req.zone.is_some() || req.take_over.is_some() {
            Vec::new()
        } else {
            state
                .zones
                .retain(|z, a| names.contains(z) || a.state != "dnssec_signed");
            state
                .zones
                .keys()
                .filter(|z| !names.contains(*z))
                .cloned()
                .collect()
        };
        state.pending = work.len() + removals.len() > PASS_LIMIT;
        let (mut changed, mut sent) = (false, false);
        let mut spent = 0;
        let ack = |z: &LocalZone, st: &str, reason: Option<String>| ZoneAck {
            serial: z.serial,
            digest: z.digest.clone(),
            state: st.into(),
            reason,
            at: at.clone(),
        };
        for z in work {
            if spent >= PASS_LIMIT {
                break;
            }
            spent += 1;
            match self.host.signed(&z.zone).await {
                Some(false) => {}
                signed => {
                    if signed.is_some() {
                        state
                            .zones
                            .insert(z.zone.clone(), ack(z, "dnssec_signed", None));
                    } else {
                        state.pending = true;
                    }
                    out.withheld.push(z.zone.clone());
                    continue;
                }
            }
            let mut body = json!({ "serial": z.serial, "text": z.text, "force": req.force });
            if req.take_over.is_some() {
                body["takeOver"] = json!(true);
            }
            sent = true;
            let Some((status, reply)) = self
                .command(
                    m,
                    state,
                    "PUT",
                    &format!("zones/{}", z.zone),
                    Some(body),
                    CALL_SECS,
                )
                .await
            else {
                return Ok(out.failed(state));
            };
            let outcome = reply["outcome"].as_str().unwrap_or("");
            if status == 200 && (outcome == "written" || outcome == "unchanged") {
                state.zones.insert(z.zone.clone(), ack(z, "synced", None));
                if outcome == "written" {
                    out.written += 1;
                    changed = true;
                } else {
                    out.unchanged += 1;
                }
            } else if let (409, Some(reason)) = (status, reply["reason"].as_str()) {
                state
                    .zones
                    .insert(z.zone.clone(), ack(z, "conflict", Some(reason.into())));
                out.conflict(&z.zone, reason);
            } else {
                state.zones.insert(z.zone.clone(), ack(z, "rejected", None));
                out.conflict(&z.zone, "rejected");
            }
        }
        for zone in removals {
            if spent >= PASS_LIMIT {
                break;
            }
            spent += 1;
            sent = true;
            let Some((status, reply)) = self
                .command(
                    m,
                    state,
                    "DELETE",
                    &format!("zones/{zone}"),
                    None,
                    CALL_SECS,
                )
                .await
            else {
                return Ok(out.failed(state));
            };
            if status == 200 {
                state.zones.remove(&zone);
                out.removed += 1;
                changed = true;
            } else {
                let reason = reply["reason"].as_str().map(str::to_owned);
                out.conflict(&zone, reason.as_deref().unwrap_or("rejected"));
                if let Some(a) = state.zones.get_mut(&zone) {
                    a.state = "conflict".into();
                    a.reason = reason;
                    a.at = at.clone();
                }
            }
        }
        if changed {
            let Some((status, reply)) = self
                .command(m, state, "POST", "commit", Some(json!({})), COMMIT_SECS)
                .await
            else {
                return Ok(out.failed(state));
            };
            if status != 200 || reply["outcome"] != "applied" {
                self.failed(m, state, "reconcile_failed");
                return Ok(out.failed(state));
            }
        }
        // A pass with nothing to send proves nothing about the member, so it asks whether it is there.
        if sent {
            self.succeeded(state);
        } else if !self.hello(m, state).await {
            return Ok(out.failed(state));
        }
        if let (Some(zone), Some(z)) = (&req.zone, local.first())
            && out.withheld.is_empty()
        {
            let serial = self.host.soa_serial(&m.address, zone).await;
            out.verified =
                json!({ "zone": zone, "serial": serial, "inSync": serial == Some(z.serial) });
        }
        Ok(out.done(state))
    }

    async fn pull(
        &self,
        store: &StateStore,
        m: &Member,
        state: &mut MemberRuntime,
        req: &SyncRequest,
    ) -> Result<Value> {
        let mut out = Outcome::new(&m.name);
        let Some((_, listed)) = self
            .command(m, state, "GET", "zones", None, CALL_SECS)
            .await
        else {
            return Ok(out.failed(state));
        };
        let Some(rows) = listed["zones"].as_array() else {
            self.failed(m, state, "bad_response");
            return Ok(out.failed(state));
        };
        let at = self.host.now();
        let mut changed = false;
        let mut spent = 0;
        state.pending = false;
        for row in rows {
            let (Some(zone), Some(serial)) = (
                row["zone"]
                    .as_str()
                    .and_then(|z| xpanel_core::validation::validate_domain_name(z).ok()),
                row["serial"].as_u64().and_then(|s| u32::try_from(s).ok()),
            ) else {
                continue;
            };
            if row["origin"] != "local" || req.zone.as_ref().is_some_and(|z| *z != zone) {
                continue;
            }
            let held = store.get_zone(&zone)?;
            if held.is_none() && !req.include_missing {
                continue;
            }
            if let Some(h) = &held
                && h.replica.as_ref().is_some_and(|r| r.peer == m.name)
                && h.serial == serial
            {
                out.unchanged += 1;
                continue;
            }
            if spent >= PASS_LIMIT {
                state.pending = true;
                break;
            }
            spent += 1;
            let Some((status, reply)) = self
                .command(m, state, "GET", &format!("zones/{zone}"), None, CALL_SECS)
                .await
            else {
                return Ok(out.failed(state));
            };
            let Some(text) = reply["text"].as_str().filter(|_| status == 200) else {
                out.conflict(&zone, "rejected");
                continue;
            };
            match zone_copy_from_text(&zone, text)
                .and_then(|copy| apply_copy(store, &m.name, &copy, false, &at))
            {
                Ok(Decision::Write) => {
                    out.written += 1;
                    changed = true;
                }
                Ok(Decision::Unchanged) => out.unchanged += 1,
                Ok(Decision::Conflict(reason)) => out.conflict(&zone, reason),
                Err(_) => out.conflict(&zone, "rejected"),
            }
        }
        if changed && !self.host.apply().await {
            self.failed(m, state, "reconcile_failed");
            return Ok(out.failed(state));
        }
        self.succeeded(state);
        Ok(out.done(state))
    }
}

struct Outcome {
    member: String,
    written: u64,
    removed: u64,
    unchanged: u64,
    conflicts: Vec<Value>,
    withheld: Vec<String>,
    verified: Value,
}

impl Outcome {
    fn new(member: &str) -> Self {
        Self {
            member: member.to_owned(),
            written: 0,
            removed: 0,
            unchanged: 0,
            conflicts: Vec::new(),
            withheld: Vec::new(),
            verified: Value::Null,
        }
    }

    fn conflict(&mut self, zone: &str, reason: &str) {
        self.conflicts
            .push(json!({ "zone": zone, "reason": reason }));
    }

    fn done(self, state: &MemberRuntime) -> Value {
        json!({
            "member": self.member, "state": state.state, "written": self.written, "removed": self.removed,
            "unchanged": self.unchanged, "conflicts": self.conflicts, "withheld": self.withheld,
            "failure": null, "verified": self.verified, "skipped": null, "pending": state.pending,
        })
    }

    fn failed(self, state: &MemberRuntime) -> Value {
        let mut v = self.done(state);
        v["failure"] = json!(state.failure_code);
        v
    }
}

fn skipped(m: &Member, state: &MemberRuntime, why: &str) -> Value {
    let mut v = Outcome::new(&m.name).done(state);
    v["skipped"] = json!(why);
    v
}

fn members_of(v: &Value) -> Result<Vec<Member>> {
    v.as_array()
        .filter(|l| l.len() <= 16)
        .ok_or_else(|| invalid("members must be a list"))?
        .iter()
        .map(Member::parse)
        .collect()
}

fn threshold_of(v: &Value) -> Result<u64> {
    v.as_u64()
        .filter(|t| (1..=1000).contains(t))
        .ok_or_else(|| invalid("the failure threshold must be 1 to 1000"))
}

/// Held by the route for one synchronisation or reset.
pub struct Exclusive;

impl Exclusive {
    pub fn enter() -> Result<Self> {
        if BUSY.swap(true, Ordering::AcqRel) {
            return Err(unchanged(
                ErrorCode::Conflict,
                "a cluster synchronisation is already running",
                Some("cluster_sync_running"),
            ));
        }
        Ok(Self)
    }
}

impl Drop for Exclusive {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Release);
    }
}

/// `POST /host/dns-cluster/sync`: `{ mode, zone, includeMissing, force, failureThreshold, members }`
/// with the members the panel selected and their unsealed tokens.
pub async fn sync<H: ClusterHost>(store: &StateStore, host: &H, body: &Value) -> Result<Value> {
    let req = SyncRequest::parse(body)?;
    let members = members_of(&body["members"])?;
    let pass = Pass {
        host,
        threshold: threshold_of(&body["failureThreshold"])?,
    };
    let mut runtime = read_runtime(store);
    // A member removed and added back starts clean: what the old one acknowledged proves nothing.
    if body["all"] == true {
        runtime
            .members
            .retain(|n, _| members.iter().any(|m| m.name == *n));
    }
    let mut outcomes = Vec::new();
    for m in &members {
        let state = runtime.members.entry(m.name.clone()).or_default();
        let skip = if m.role == "standalone" {
            Some("standalone")
        } else if state.state == "auto_disabled" {
            Some("auto_disabled")
        } else if !req.push && m.role == "write-only" {
            Some("write_only")
        } else {
            None
        };
        outcomes.push(match skip {
            Some(why) => skipped(m, state, why),
            None if req.push => pass.push(store, m, state, &req).await?,
            None => pass.pull(store, m, state, &req).await?,
        });
    }
    save_runtime(store, &runtime)?;
    Ok(json!({
        "observedAt": host.now(), "mode": if req.push { "push" } else { "pull" }, "members": outcomes,
    }))
}

/// `POST /host/dns-cluster/hello`: proves a member's address, pin and token before the panel saves them.
pub async fn hello<H: ClusterHost>(host: &H, body: &Value) -> Result<Value> {
    let m = Member::parse(&body["member"])?;
    let refused = |reason: &str, message: &str| {
        Err(unchanged(
            ErrorCode::PreconditionFailed,
            message,
            Some(reason),
        ))
    };
    match host
        .call(&m, "GET", &format!("{PEER_PREFIX}hello"), None, CALL_SECS)
        .await
    {
        Err("pin_mismatch") => refused(
            "pin_mismatch",
            "the member presented a different key than the pin",
        ),
        Err("tls_failed") => refused("tls_failed", "the TLS handshake with the member failed"),
        Err(_) => refused("member_unreachable", "the member could not be reached"),
        Ok((401, _)) => refused("token_invalid", "the member refused the token"),
        Ok((200, b)) if b["protocol"] == PROTOCOL => {
            Ok(json!({ "member": m.name, "outcome": "verified" }))
        }
        Ok((200, _)) => refused(
            "protocol_mismatch",
            "the member speaks a different cluster protocol",
        ),
        Ok((_, b)) => {
            let code = b["code"]
                .as_str()
                .filter(|c| c.len() <= 64 && c.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'))
                .unwrap_or("member_refused")
                .to_owned();
            refused(&code, "the member refused the call")
        }
    }
}

/// `POST /host/dns-cluster/reset`: clears a member's failures and proves it again with one hello.
pub async fn reset<H: ClusterHost>(store: &StateStore, host: &H, body: &Value) -> Result<Value> {
    let m = Member::parse(&body["member"])?;
    let pass = Pass {
        host,
        threshold: threshold_of(&body["failureThreshold"])?,
    };
    let mut runtime = read_runtime(store);
    let state = runtime.members.entry(m.name.clone()).or_default();
    *state = MemberRuntime {
        zones: std::mem::take(&mut state.zones),
        ..MemberRuntime::default()
    };
    let reachable = pass.hello(&m, state).await;
    let summary = json!({ "member": m.name, "outcome": "reset", "state": state.state, "reachable": reachable });
    save_runtime(store, &runtime)?;
    Ok(summary)
}

/// `POST /host/dns-cluster/peer`: one call another member made, after the panel matched its token
/// and address. Answers `(status, body)` for the member.
pub async fn peer<H: ClusterHost>(store: &StateStore, host: &H, body: &Value) -> (u16, Value) {
    let reply = |status: u16, code: &str| (status, json!({ "code": code }));
    let Ok(from) = member_name(&body["peer"]) else {
        return reply(422, "peer_invalid");
    };
    let zone = match &body["zone"] {
        Value::Null => None,
        z => match z
            .as_str()
            .and_then(|z| xpanel_core::validation::validate_domain_name(z).ok())
        {
            Some(z) => Some(z),
            None => return reply(422, "zone_invalid"),
        },
    };
    match (body["op"].as_str().unwrap_or(""), zone) {
        ("zones", None) => {
            let Ok((local, _)) = local_zones(store, host).await else {
                return reply(503, "zones_unreadable");
            };
            let Ok(all) = store.list_zones(None) else {
                return reply(503, "zones_unreadable");
            };
            let rows: Vec<Value> =
                local
                    .iter()
                    .map(|z| json!({ "zone": z.zone, "serial": z.serial, "origin": "local" }))
                    .chain(all.iter().filter(|z| z.replica.is_some()).map(
                        |z| json!({ "zone": z.name, "serial": z.serial, "origin": "replica" }),
                    ))
                    .take(5000)
                    .collect();
            (200, json!({ "zones": rows }))
        }
        ("zone", Some(zone)) => {
            match store.get_zone(&zone) {
                Ok(Some(z)) if z.replica.is_none() => {}
                Ok(_) => return reply(404, "zone_not_held"),
                Err(_) => return reply(503, "zones_unreadable"),
            }
            if host.signed(&zone).await != Some(false) {
                return reply(409, "dnssec_signed");
            }
            match host
                .zone_text(&zone)
                .await
                .and_then(|t| zone_copy_from_text(&zone, &t).ok().map(|c| (c, t)))
            {
                Some((copy, text)) => (
                    200,
                    json!({ "zone": zone, "serial": copy.serial, "text": text }),
                ),
                None => reply(404, "zone_not_published"),
            }
        }
        ("put", Some(zone)) => {
            let (Some(text), Some(serial), Some(force)) = (
                body["text"].as_str(),
                body["serial"].as_u64(),
                body["force"].as_bool(),
            ) else {
                return reply(422, "body_invalid");
            };
            let Ok(copy) = zone_copy_from_text(&zone, text) else {
                return (
                    422,
                    json!({ "outcome": "rejected", "code": "zone_invalid" }),
                );
            };
            if u64::from(copy.serial) != serial {
                return reply(422, "serial_mismatch");
            }
            // Only a member this server let in calls here, and it names the take-over itself.
            let take_over = body["takeOver"] == true;
            let given = match take_over {
                true => give_copy(store, &from, &zone),
                false => Ok(()),
            };
            match given
                .and_then(|()| apply_copy(store, &from, &copy, force || take_over, &host.now()))
            {
                Ok(Decision::Conflict(reason)) => {
                    (409, json!({ "outcome": "conflict", "reason": reason }))
                }
                Ok(Decision::Write) => (200, json!({ "outcome": "written" })),
                Ok(Decision::Unchanged) => (200, json!({ "outcome": "unchanged" })),
                Err(e) if e.code == ErrorCode::Validation => (
                    422,
                    json!({ "outcome": "rejected", "code": "zone_invalid" }),
                ),
                Err(_) => reply(503, "zone_not_saved"),
            }
        }
        ("delete", Some(zone)) => match remove_copy(store, &from, &zone) {
            Ok(Decision::Conflict(reason)) => {
                (409, json!({ "outcome": "conflict", "reason": reason }))
            }
            Ok(Decision::Write) => (200, json!({ "outcome": "removed" })),
            Ok(Decision::Unchanged) => (200, json!({ "outcome": "unchanged" })),
            Err(_) => reply(503, "zone_not_saved"),
        },
        ("commit", None) => {
            let applied = host.apply().await;
            (
                200,
                json!({ "outcome": if applied { "applied" } else { "failed" } }),
            )
        }
        _ => reply(404, "route_unknown"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    const TOKEN: &str = "xpdc_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    fn member(role: &str) -> Member {
        Member::parse(&json!({
            "name": "ns2.example.com", "address": "192.0.2.2", "port": 2087,
            "pin": "0a".repeat(32), "token": TOKEN, "role": role,
        }))
        .unwrap()
    }

    #[derive(Default)]
    struct Fake {
        calls: Mutex<Vec<(String, String, Value)>>,
        replies: Mutex<Vec<std::result::Result<(u16, Value), &'static str>>>,
        texts: BTreeMap<String, String>,
        signed: BTreeMap<String, bool>,
        applied: Mutex<u32>,
        apply_ok: bool,
    }

    impl ClusterHost for Fake {
        async fn call(
            &self,
            _: &Member,
            method: &'static str,
            path: &str,
            body: Option<Value>,
            _: u64,
        ) -> std::result::Result<(u16, Value), &'static str> {
            self.calls.lock().unwrap().push((
                method.into(),
                path.into(),
                body.unwrap_or(Value::Null),
            ));
            let mut r = self.replies.lock().unwrap();
            if !r.is_empty() {
                return r.remove(0);
            }
            Ok(match path.rsplit('/').next() {
                Some("commit") => (200, json!({ "outcome": "applied" })),
                Some("hello") => (200, json!({ "protocol": 1 })),
                _ => (200, json!({ "outcome": "written" })),
            })
        }
        async fn zone_text(&self, zone: &str) -> Option<String> {
            self.texts.get(zone).cloned()
        }
        async fn signed(&self, zone: &str) -> Option<bool> {
            Some(self.signed.get(zone).copied().unwrap_or(false))
        }
        async fn apply(&self) -> bool {
            *self.applied.lock().unwrap() += 1;
            self.apply_ok
        }
        async fn soa_serial(&self, _: &str, _: &str) -> Option<u32> {
            Some(7)
        }
        fn now(&self) -> String {
            "2026-12-16T00:00:00.000Z".into()
        }
    }

    fn text(serial: u32, ip: &str) -> String {
        format!(
            "$ORIGIN example.com.\n$TTL 3600\n@ 3600 IN SOA ns1.example.com. hostmaster.example.com. {serial} 3600 1800 1209600 3600\n@ 3600 IN NS ns1.example.com.\n@ 3600 IN A {ip}\nwww 300 IN CNAME example.com.\n@ 3600 IN MX 10 mail.example.com.\n"
        )
    }

    fn store() -> (crate::test_dir::TestDir, StateStore) {
        let dir = crate::test_dir::TestDir::new("xpanel-dnsc");
        let store = StateStore::new(xpanel_state::StateStoreConfig {
            root: dir.to_path_buf(),
            state_gid: None,
        });
        (dir, store)
    }

    fn local(store: &StateStore, name: &str) {
        let zone = DnsZoneState {
            id: uuid::Uuid::new_v4().to_string(),
            account_id: None,
            name: name.into(),
            serial: 1,
            records: vec![],
            replica: None,
        };
        store
            .upsert_zone(&zone, &MutationOptions::default())
            .unwrap();
    }

    #[test]
    fn the_token_and_the_body_are_only_in_the_configuration_on_stdin() {
        let m = member("synchronize");
        let config = curl_config(
            &m,
            "PUT",
            "/api/cluster/dns/zones/example.com",
            Some(r#"{"text":"a \"b\" \\ c"}"#),
            15,
        );
        assert!(config.contains(
            "url = \"https://ns2.example.com:2087/api/cluster/dns/zones/example.com\"\n"
        ));
        assert!(config.contains("resolve = \"ns2.example.com:2087:192.0.2.2\"\n"));
        assert!(config.contains(&format!("header = \"Authorization: Bearer {TOKEN}\"\n")));
        assert!(config.contains("proto = \"=https\"\n"));
        assert!(config.contains(&format!(
            "pinnedpubkey = \"sha256//{}\"\ninsecure\n",
            base64_encode(&[0x0a; 32])
        )));
        assert!(config.contains(r#"data-binary = "{\"text\":\"a \\\"b\\\" \\\\ c\"}""#));
        assert!(config.contains("max-filesize = 2097152\nmax-time = 15\n"));
        assert!(!config.contains("location"));
        let mut v6 = m.clone();
        v6.address = "2001:db8::2".into();
        assert!(
            curl_config(&v6, "GET", "/x", None, 5)
                .contains("resolve = \"ns2.example.com:2087:[2001:db8::2]\"\n")
        );
        assert_eq!(failure_of_exit(90), "pin_mismatch");
        assert_eq!(failure_of_exit(28), "timeout");
        assert_eq!(failure_of_exit(60), "tls_failed");
        assert_eq!(failure_of_exit(7), "unreachable");
        assert_eq!(
            parse_reply(&format!("{{\"outcome\":\"written\"}}{STATUS_MARK}200")),
            Ok((200, json!({ "outcome": "written" })))
        );
        assert_eq!(
            parse_reply(&format!("{STATUS_MARK}401")),
            Ok((401, Value::Null))
        );
        assert_eq!(parse_reply("<html>"), Err("bad_response"));
        assert!(Member::parse(&json!({ "name": "ns2", "address": "192.0.2.2", "port": 2087, "pin": "0a".repeat(32), "token": TOKEN, "role": "synchronize" })).is_err());
        assert!(Member::parse(&json!({ "name": "ns2.example.com", "address": "192.0.2.2", "port": 2087, "pin": "0A".repeat(32), "token": TOKEN, "role": "synchronize" })).is_err());
    }

    #[test]
    fn copies_land_only_on_zones_the_member_holds_here() {
        let (_dir, store) = store();
        let copy = zone_copy_from_text("example.com", &text(5, "192.0.2.10")).unwrap();
        assert_eq!((copy.serial, copy.records.len()), (5, 4));
        let at = "2026-12-16T00:00:00.000Z";
        assert_eq!(
            apply_copy(&store, "ns2.example.com", &copy, false, at).unwrap(),
            Decision::Write
        );
        let held = store.get_zone("example.com").unwrap().unwrap();
        assert_eq!(held.replica.as_ref().unwrap().digest, zone_digest(&held));
        assert_eq!(
            apply_copy(&store, "ns2.example.com", &copy, false, at).unwrap(),
            Decision::Unchanged
        );
        assert_eq!(
            apply_copy(&store, "ns3.example.com", &copy, true, at).unwrap(),
            Decision::Conflict("other_origin")
        );
        // A server that takes the other one's place has its copies from then on.
        give_copy(&store, "ns3.example.com", "example.com").unwrap();
        assert_eq!(
            decide_removal(
                store.get_zone("example.com").unwrap().as_ref(),
                "ns2.example.com"
            ),
            Decision::Conflict("other_origin")
        );
        give_copy(&store, "ns2.example.com", "example.com").unwrap();
        assert_eq!(store.get_zone("example.com").unwrap().unwrap(), held);
        let older = zone_copy_from_text("example.com", &text(4, "192.0.2.11")).unwrap();
        assert_eq!(
            apply_copy(&store, "ns2.example.com", &older, false, at).unwrap(),
            Decision::Conflict("older_serial")
        );
        let same = zone_copy_from_text("example.com", &text(5, "192.0.2.11")).unwrap();
        assert_eq!(
            apply_copy(&store, "ns2.example.com", &same, false, at).unwrap(),
            Decision::Conflict("same_serial")
        );
        assert_eq!(
            apply_copy(&store, "ns2.example.com", &same, true, at).unwrap(),
            Decision::Write
        );
        // An edit made here is never overwritten unless forced, and blocks a removal.
        let mut edited = store.get_zone("example.com").unwrap().unwrap();
        edited.records[0].ttl = 60;
        store
            .upsert_zone(&edited, &MutationOptions::default())
            .unwrap();
        let newer = zone_copy_from_text("example.com", &text(9, "192.0.2.12")).unwrap();
        assert_eq!(
            apply_copy(&store, "ns2.example.com", &newer, false, at).unwrap(),
            Decision::Conflict("modified_here")
        );
        assert_eq!(
            remove_copy(&store, "ns2.example.com", "example.com").unwrap(),
            Decision::Conflict("modified_here")
        );
        assert_eq!(
            apply_copy(&store, "ns2.example.com", &newer, true, at).unwrap(),
            Decision::Write
        );
        assert_eq!(
            remove_copy(&store, "ns2.example.com", "example.com").unwrap(),
            Decision::Write
        );
        assert!(store.get_zone("example.com").unwrap().is_none());
        // A zone this server is the source of is never replaced.
        local(&store, "example.com");
        assert_eq!(
            apply_copy(&store, "ns2.example.com", &newer, true, at).unwrap(),
            Decision::Conflict("owned_locally")
        );
        assert!(serial_behind(u32::MAX, 1) && !serial_behind(1, u32::MAX) && serial_behind(4, 5));
        assert!(zone_copy_from_text("example.com", "@ IN A 192.0.2.1\n").is_err());
    }

    #[tokio::test]
    async fn a_push_sends_source_zones_withholds_signed_ones_and_commits_once() {
        let (_dir, store) = store();
        local(&store, "example.com");
        local(&store, "signed.example");
        let mut fake = Fake {
            texts: BTreeMap::from([
                ("example.com".to_owned(), text(5, "192.0.2.10")),
                (
                    "signed.example".to_owned(),
                    text(5, "192.0.2.10").replace("example.com", "signed.example"),
                ),
            ]),
            signed: BTreeMap::from([("signed.example".into(), true)]),
            apply_ok: true,
            ..Fake::default()
        };
        let m = member("synchronize");
        let wire = |m: &Member| json!({ "name": m.name, "address": m.address, "port": m.port, "pin": m.pin, "token": m.token, "role": m.role });
        let req = |m: &Member| {
            json!({ "mode": "push", "zone": null, "includeMissing": false, "force": false,
            "failureThreshold": 3, "all": true, "members": [wire(m)] })
        };
        let out = sync(&store, &fake, &req(&m)).await.unwrap();
        let r = &out["members"][0];
        assert_eq!(
            (r["written"].clone(), r["state"].clone()),
            (json!(1), json!("ok")),
            "{out}"
        );
        assert_eq!(r["withheld"], json!(["signed.example"]));
        let calls = fake.calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 2);
        assert_eq!(
            (calls[0].0.as_str(), calls[0].1.as_str()),
            ("PUT", "/api/cluster/dns/zones/example.com")
        );
        assert_eq!(
            (calls[0].2["serial"].clone(), calls[0].2["force"].clone()),
            (json!(5), json!(false))
        );
        assert_eq!(
            (calls[1].0.as_str(), calls[1].1.as_str()),
            ("POST", "/api/cluster/dns/commit")
        );
        // Nothing moved: the member is still asked, and one that is down is not in step.
        fake.calls.lock().unwrap().clear();
        let out = sync(&store, &fake, &req(&m)).await.unwrap();
        assert_eq!(out["members"][0]["unchanged"], 1);
        assert_eq!(out["members"][0]["failure"], Value::Null);
        let calls = fake.calls.lock().unwrap().clone();
        assert_eq!(
            calls
                .iter()
                .map(|c| (c.0.as_str(), c.1.as_str()))
                .collect::<Vec<_>>(),
            [("GET", "/api/cluster/dns/hello")]
        );
        fake.replies.lock().unwrap().push(Err("unreachable"));
        let out = sync(&store, &fake, &req(&m)).await.unwrap();
        assert_eq!(out["members"][0]["failure"], "unreachable");
        assert_eq!(out["members"][0]["pending"], true);
        let out = sync(&store, &fake, &req(&m)).await.unwrap();
        assert_eq!(out["members"][0]["state"], "ok");
        assert_eq!(
            read_runtime(&store).members["ns2.example.com"].zones["signed.example"].state,
            "dnssec_signed"
        );
        // A wrong key three times turns the member off until root resets it.
        fake.texts
            .insert("example.com".into(), text(6, "192.0.2.10"));
        for _ in 0..3 {
            fake.replies.lock().unwrap().push(Err("pin_mismatch"));
            let out = sync(&store, &fake, &req(&m)).await.unwrap();
            assert_eq!(out["members"][0]["failure"], "pin_mismatch");
        }
        let out = sync(&store, &fake, &req(&m)).await.unwrap();
        assert_eq!(out["members"][0]["skipped"], "auto_disabled");
        let back = reset(
            &store,
            &fake,
            &json!({ "member": wire(&m), "failureThreshold": 3 }),
        )
        .await
        .unwrap();
        assert_eq!(
            (back["state"].clone(), back["reachable"].clone()),
            (json!("ok"), json!(true))
        );
        assert_eq!(read_runtime(&store).members["ns2.example.com"].failures, 0);
        // A conflict on the member is reported per zone, and nothing is committed.
        fake.calls.lock().unwrap().clear();
        fake.replies.lock().unwrap().push(Ok((
            409,
            json!({ "outcome": "conflict", "reason": "owned_locally" }),
        )));
        let out = sync(&store, &fake, &req(&m)).await.unwrap();
        assert_eq!(
            out["members"][0]["conflicts"],
            json!([{ "zone": "example.com", "reason": "owned_locally" }])
        );
        assert_eq!(fake.calls.lock().unwrap().len(), 1);
        let v = view(&store, None);
        assert_eq!(v["conflicts"][0]["reason"], "owned_locally");
        assert_eq!(v["members"]["ns2.example.com"]["state"], "ok");
        assert!(!v.to_string().contains(TOKEN));
        // Standalone members are never contacted; write-only members are never pulled from.
        fake.calls.lock().unwrap().clear();
        let mut alone = req(&member("standalone"));
        assert_eq!(
            sync(&store, &fake, &alone).await.unwrap()["members"][0]["skipped"],
            "standalone"
        );
        alone["members"][0]["role"] = json!("write-only");
        alone["mode"] = json!("pull");
        assert_eq!(
            sync(&store, &fake, &alone).await.unwrap()["members"][0]["skipped"],
            "write_only"
        );
        assert!(fake.calls.lock().unwrap().is_empty());
        // A removed member's record goes with the next full pass.
        let mut none = req(&m);
        none["members"] = json!([]);
        sync(&store, &fake, &none).await.unwrap();
        assert!(read_runtime(&store).members.is_empty());
    }

    #[tokio::test]
    async fn a_pull_saves_copies_reconciles_and_answers_peers() {
        let (_dir, store) = store();
        local(&store, "mine.example");
        let fake = Fake {
            apply_ok: true,
            ..Fake::default()
        };
        fake.replies.lock().unwrap().extend([
            Ok((200, json!({ "zones": [
                { "zone": "example.com", "serial": 5, "origin": "local" },
                { "zone": "mine.example", "serial": 9, "origin": "local" },
                { "zone": "other.example", "serial": 2, "origin": "replica" },
            ] }))),
            Ok((200, json!({ "zone": "example.com", "serial": 5, "text": text(5, "192.0.2.10") }))),
            Ok((200, json!({ "zone": "mine.example", "serial": 9, "text": text(9, "192.0.2.10").replace("example.com", "mine.example") }))),
        ]);
        let m = member("synchronize");
        let body = json!({ "mode": "pull", "zone": null, "includeMissing": true, "force": false, "failureThreshold": 3,
            "members": [{ "name": m.name, "address": m.address, "port": m.port, "pin": m.pin, "token": m.token, "role": m.role }] });
        let out = sync(&store, &fake, &body).await.unwrap();
        let r = &out["members"][0];
        assert_eq!(r["written"], 1, "{out}");
        assert_eq!(
            r["conflicts"],
            json!([{ "zone": "mine.example", "reason": "owned_locally" }])
        );
        assert_eq!(*fake.applied.lock().unwrap(), 1);
        assert_eq!(
            store
                .get_zone("example.com")
                .unwrap()
                .unwrap()
                .replica
                .unwrap()
                .peer,
            "ns2.example.com"
        );
        // Peers: this server lists its source zones and replicas, and serves only its own zones.
        let peer_fake = Fake {
            texts: BTreeMap::from([(
                "mine.example".into(),
                text(9, "192.0.2.1").replace("example.com", "mine.example"),
            )]),
            apply_ok: true,
            ..Fake::default()
        };
        let (st, list) = peer(
            &store,
            &peer_fake,
            &json!({ "peer": "ns3.example.com", "op": "zones", "zone": null }),
        )
        .await;
        assert_eq!(st, 200);
        assert_eq!(
            list["zones"],
            json!([{ "zone": "mine.example", "serial": 9, "origin": "local" }, { "zone": "example.com", "serial": 5, "origin": "replica" }])
        );
        let (st, _) = peer(
            &store,
            &peer_fake,
            &json!({ "peer": "ns3.example.com", "op": "zone", "zone": "example.com" }),
        )
        .await;
        assert_eq!(st, 404);
        let (st, z) = peer(
            &store,
            &peer_fake,
            &json!({ "peer": "ns3.example.com", "op": "zone", "zone": "mine.example" }),
        )
        .await;
        assert_eq!((st, z["serial"].clone()), (200, json!(9)));
        let put = |zone: &str, serial: u32, t: String| json!({ "peer": "ns3.example.com", "op": "put", "zone": zone, "serial": serial, "text": t, "force": false });
        let (st, r) = peer(
            &store,
            &peer_fake,
            &put("example.com", 6, text(6, "192.0.2.10")),
        )
        .await;
        assert_eq!((st, r["reason"].clone()), (409, json!("other_origin")));
        let (st, r) = peer(
            &store,
            &peer_fake,
            &put(
                "new.example",
                3,
                text(4, "192.0.2.10").replace("example.com", "new.example"),
            ),
        )
        .await;
        assert_eq!((st, r["code"].clone()), (422, json!("serial_mismatch")));
        let (st, r) = peer(
            &store,
            &peer_fake,
            &put(
                "new.example",
                4,
                text(4, "192.0.2.10").replace("example.com", "new.example"),
            ),
        )
        .await;
        assert_eq!((st, r["outcome"].clone()), (200, json!("written")));
        let (st, r) = peer(
            &store,
            &peer_fake,
            &json!({ "peer": "ns3.example.com", "op": "delete", "zone": "new.example" }),
        )
        .await;
        assert_eq!((st, r["outcome"].clone()), (200, json!("removed")));
        let (st, r) = peer(
            &store,
            &peer_fake,
            &json!({ "peer": "ns3.example.com", "op": "commit", "zone": null }),
        )
        .await;
        assert_eq!((st, r["outcome"].clone()), (200, json!("applied")));
        let (st, _) = peer(
            &store,
            &peer_fake,
            &json!({ "peer": "ns3.example.com", "op": "zone", "zone": "../etc" }),
        )
        .await;
        assert_eq!(st, 422);
    }

    #[tokio::test]
    async fn hello_names_the_failed_step_and_never_the_token() {
        let fake = Fake::default();
        let body = json!({ "member": { "name": "ns2.example.com", "address": "192.0.2.2", "port": 2087, "pin": "0a".repeat(32), "token": TOKEN, "role": "synchronize" } });
        for (reply, reason) in [
            (Err("pin_mismatch"), "pin_mismatch"),
            (Err("timeout"), "member_unreachable"),
            (
                Ok((401, json!({ "code": "token_invalid" }))),
                "token_invalid",
            ),
            (
                Ok((403, json!({ "code": "address_not_allowed" }))),
                "address_not_allowed",
            ),
            (Ok((200, json!({ "protocol": 2 }))), "protocol_mismatch"),
        ] {
            fake.replies.lock().unwrap().push(reply);
            let err = hello(&fake, &body).await.unwrap_err();
            assert_eq!(err.detail["reason"], reason);
            assert!(!format!("{err:?}").contains(TOKEN));
        }
        fake.replies.lock().unwrap().push(Ok((
            200,
            json!({ "protocol": 1, "member": "ns1.example.com" }),
        )));
        assert_eq!(hello(&fake, &body).await.unwrap()["outcome"], "verified");
        assert_eq!(fake.calls.lock().unwrap()[0].1, "/api/cluster/dns/hello");
    }
}
