//! DNS-01, the proof a wildcard certificate needs: a TXT record in a zone this server answers for,
//! or in one of a connected Cloudflare account. Any other zone is refused before the authority is
//! asked.
//!
//! What is placed is written down first, so a record left by a run that ended halfway is removed
//! at the next one.

use std::collections::BTreeSet;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_acme::{ChallengeType, Proof, Proofs};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_state::dynamic_dns::relative_name;
use xpanel_state::{
    DnsRecord, DnsRecordType, Domain, MutationOptions, StateStore, atomic_write_json,
    read_json_if_exists,
};

use crate::cloudflare;
use crate::dns_host::{HostRun, bare, dig_argv, parse_dig};
use crate::error::xpanel_err;
use crate::executor::CommandResult;
use crate::routes::AgentAppState;

/// The records placed now, relative to the server scope.
const PLACED_FILE: &str = "server/security-tools/acme-records.json";
const LABEL: &str = "_acme-challenge";
const TTL: u32 = 60;
/// How long the name servers may take to answer with a new record.
const SEEN_WITHIN: Duration = Duration::from_secs(120);
const ASK_AGAIN: Duration = Duration::from_secs(3);
const ANSWER_WITHIN: Duration = Duration::from_secs(3);

/// What the proof of a name needs of the host.
pub(crate) trait ZoneHost: HostRun {
    fn store(&self) -> StateStore;
    fn addresses(&self, server: &str) -> impl Future<Output = BTreeSet<IpAddr>> + Send;
    /// The TXT answer of one name server, as it came.
    fn texts(&self, server: IpAddr, name: &str) -> impl Future<Output = Option<Vec<u8>>> + Send;
    fn cloudflare(
        &self,
        token: &str,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> impl Future<Output = Result<Value>> + Send;
    /// Makes this server answer with the stored zones.
    fn publish(&self) -> impl Future<Output = Result<()>> + Send;
}

impl HostRun for AgentAppState {
    async fn run(&self, argv: Vec<String>) -> CommandResult {
        HostRun::run(self.executor.as_ref(), argv).await
    }

    async fn read(&self, path: &str) -> Option<String> {
        HostRun::read(self.executor.as_ref(), path).await
    }
}

impl ZoneHost for AgentAppState {
    fn store(&self) -> StateStore {
        crate::autossl::open_store(self)
    }

    async fn addresses(&self, server: &str) -> BTreeSet<IpAddr> {
        let found = tokio::net::lookup_host((server, 53)).await;
        found.into_iter().flatten().map(|at| at.ip()).collect()
    }

    async fn texts(&self, server: IpAddr, name: &str) -> Option<Vec<u8>> {
        ask_texts(SocketAddr::new(server, 53), name).await.ok()
    }

    async fn cloudflare(
        &self,
        token: &str,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value> {
        let address = cloudflare::address().await?;
        let body = body.map(|b| b.to_string());
        cloudflare::api_call(
            &self.executor,
            address,
            token,
            method,
            path,
            body.as_deref(),
        )
        .await
    }

    async fn publish(&self) -> Result<()> {
        self.reconciler
            .reconcile_async(false, "system:autossl", Default::default())
            .await
            .map(|_| ())
    }
}

/// A question for the TXT records of `name`, sent straight to one name server: a resolver would
/// keep the answer from before the record, and `dig` comes with the DNS role alone.
fn question(name: &str, id: u16) -> Option<Vec<u8>> {
    let mut packet = id.to_be_bytes().to_vec();
    // One question and one additional record: the EDNS size below.
    packet.extend([0, 0, 0, 1, 0, 0, 0, 0, 0, 1]);
    for label in name.split('.') {
        packet.push(
            u8::try_from(label.len())
                .ok()
                .filter(|n| (1..64).contains(n))?,
        );
        packet.extend(label.as_bytes());
    }
    packet.extend([0, 0, 16, 0, 1]);
    packet.extend([0, 0, 41, 4, 208, 0, 0, 0, 0, 0, 0]);
    Some(packet)
}

async fn ask_texts(server: SocketAddr, name: &str) -> std::io::Result<Vec<u8>> {
    let id = uuid::Uuid::new_v4().as_u128() as u16;
    let packet = question(name, id).ok_or(std::io::ErrorKind::InvalidInput)?;
    let any: SocketAddr = match server {
        SocketAddr::V4(_) => ([0, 0, 0, 0], 0).into(),
        SocketAddr::V6(_) => ([0u16; 8], 0).into(),
    };
    let socket = tokio::net::UdpSocket::bind(any).await?;
    socket.connect(server).await?;
    socket.send(&packet).await?;
    let mut answer = vec![0; 1232];
    let received = tokio::time::timeout(ANSWER_WITHIN, socket.recv(&mut answer)).await??;
    answer.truncate(received);
    if !answer.starts_with(&id.to_be_bytes()) {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(answer)
}

/// Whether the answer holds a TXT record with exactly this text.
fn holds(answer: &[u8], text: &str) -> bool {
    let record: Vec<u8> = std::iter::once(text.len() as u8)
        .chain(text.bytes())
        .collect();
    answer.windows(record.len()).any(|part| part == record)
}

/// `dig` with the resolver of this server, which follows the delegation, or at one name server.
pub(crate) fn dig(server: Option<IpAddr>, name: &str, kind: &str) -> Vec<String> {
    let mut argv = dig_argv(name, kind);
    match server {
        Some(server) => argv[1] = format!("@{server}"),
        None => argv.retain(|a| a != "@127.0.0.1" && a != "+norecurse"),
    }
    argv
}

/// A zone whose records this server can change.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Zone {
    name: String,
    /// Its name servers, as the internet is told.
    servers: Vec<String>,
    /// The id at Cloudflare and the token for it; none for a zone of this server.
    cloudflare: Option<(String, String)>,
}

fn refused(message: String) -> XpanelError {
    let mut e = xpanel_err(ErrorCode::PreconditionFailed, message);
    e.detail
        .insert("reason".into(), json!("wildcard_dns_elsewhere"));
    e.detail.insert("stateChanged".into(), json!(false));
    e
}

fn owned(store: &StateStore, account: &str) -> Result<Vec<String>> {
    let domains = store.list_domains(Some(account))?;
    Ok(domains.into_iter().map(|d| d.name).collect())
}

/// The zone that holds the names of `domain`, when its records are this server's to change.
pub(crate) async fn find_zone(host: &impl ZoneHost, domain: &Domain) -> Result<Zone> {
    let store = host.store();
    let owned = owned(&store, &domain.account_id)?;
    let mut above = Some(domain.name.as_str());
    while let Some(name) = above.filter(|name| name.contains('.')) {
        if let Ok((id, token)) = cloudflare::linked_zone(store.root(), &owned, name) {
            let zone = host
                .cloudflare(&token, "GET", &format!("/zones/{id}"), None)
                .await?;
            let servers = zone["name_servers"].as_array().into_iter().flatten();
            let servers: Vec<String> = servers.filter_map(Value::as_str).map(bare).collect();
            if zone["status"] != "active" || servers.is_empty() {
                return Err(refused(format!(
                    "the zone {name} is not active at Cloudflare yet; finish its setup there, then request the certificate again"
                )));
            }
            return Ok(Zone {
                name: name.to_owned(),
                servers,
                cloudflare: Some((id, token)),
            });
        }
        let (_, answers) = parse_dig(&host.run(dig(None, name, "NS")).await, "NS");
        if !answers.is_empty() {
            let servers = answers.iter().filter_map(|a| a.first());
            let servers = servers.map(|s| bare(s)).collect();
            return hosted_zone(host, &store, domain, name, servers).await;
        }
        above = name.split_once('.').map(|(_, rest)| rest);
    }
    Err(refused(format!(
        "this server found no name servers for {}; connect the domain to Cloudflare in xWHM, or host its DNS here",
        domain.name
    )))
}

/// The first name server and the contact a start of authority names: they tell one server's zone
/// from another's of the same name.
pub(crate) fn authority(out: &CommandResult) -> Option<Vec<String>> {
    let (_, answers) = parse_dig(out, "SOA");
    let names = answers.first()?.get(..2)?;
    Some(names.iter().map(|name| bare(name)).collect())
}

/// A zone of this server that the internet is really sent to: a name server of it answers with the
/// same start of authority as this server does.
async fn hosted_zone(
    host: &impl ZoneHost,
    store: &StateStore,
    domain: &Domain,
    name: &str,
    servers: Vec<String>,
) -> Result<Zone> {
    let own = store.get_zone(name)?.is_some_and(|zone| {
        let owner = zone.account_id.as_deref();
        zone.replica.is_none() && owner.is_none_or(|id| id == domain.account_id)
    });
    if own && let Some(mine) = authority(&host.run(dig_argv(name, "SOA")).await) {
        for server in &servers {
            for address in reachable(host, store, server).await? {
                let theirs = host.run(dig(Some(address), name, "SOA")).await;
                if authority(&theirs).as_ref() == Some(&mine) {
                    return Ok(Zone {
                        name: name.to_owned(),
                        servers,
                        cloudflare: None,
                    });
                }
            }
        }
    }
    Err(refused(format!(
        "a wildcard certificate needs a record in the DNS of {name}, which is at {}: neither this server nor a connected Cloudflare account; connect the domain to Cloudflare in xWHM, or host its DNS here",
        servers.join(", ")
    )))
}

/// The addresses of a name server as this server reaches them: behind 1:1 NAT its own public one
/// may not lead back here.
pub(crate) async fn reachable(
    host: &impl ZoneHost,
    store: &StateStore,
    server: &str,
) -> Result<BTreeSet<IpAddr>> {
    let pool = store.get_ip_pool()?;
    let here = |address: IpAddr| {
        let public = address.to_string();
        pool.iter()
            .find(|ip| ip.public_address.as_deref() == Some(public.as_str()))
            .and_then(|ip| ip.address.parse().ok())
            .unwrap_or(address)
    };
    Ok(host.addresses(server).await.into_iter().map(here).collect())
}

/// A record placed for the authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Placed {
    account_id: String,
    zone: String,
    at_cloudflare: bool,
    name: String,
    text: String,
}

fn placed_records(store: &StateStore) -> Result<Vec<Placed>> {
    Ok(read_json_if_exists(&store.root().join(PLACED_FILE))?.unwrap_or_default())
}

fn save_placed(store: &StateStore, placed: &[Placed]) -> Result<()> {
    let file = store.root().join(PLACED_FILE);
    if !placed.is_empty() {
        return atomic_write_json(&file, placed, 0o600, None);
    }
    match std::fs::remove_file(&file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(xpanel_err(
            ErrorCode::ServiceUnavailable,
            format!("remove {}: {e}", file.display()),
        )),
        _ => Ok(()),
    }
}

/// The proofs of one order in `zone`.
pub(crate) struct ZoneProofs<'a, H> {
    host: &'a H,
    zone: Zone,
    account_id: String,
}

impl<'a, H: ZoneHost> ZoneProofs<'a, H> {
    pub(crate) fn new(host: &'a H, zone: Zone, domain: &Domain) -> Self {
        Self {
            host,
            zone,
            account_id: domain.account_id.clone(),
        }
    }

    async fn write(&self, placed: &[Placed]) -> Result<()> {
        if let Some((id, token)) = &self.zone.cloudflare {
            for record in placed {
                let body = json!({
                    "type": "TXT", "name": record.name, "content": format!("\"{}\"", record.text), "ttl": TTL,
                });
                let path = format!("/zones/{id}/dns_records");
                self.host
                    .cloudflare(token, "POST", &path, Some(body))
                    .await?;
            }
            return Ok(());
        }
        let store = self.host.store();
        let mut zone = store
            .get_zone(&self.zone.name)?
            .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "DNS zone not found"))?;
        for record in placed {
            let name = relative_name(&zone.name, &record.name);
            if (zone.records.iter()).any(|r| r.name == name && r.r#type == DnsRecordType::Cname) {
                return Err(xpanel_err(
                    ErrorCode::Conflict,
                    format!(
                        "{} is an alias (CNAME) in the DNS of this server; remove it, then request the certificate again",
                        record.name
                    ),
                ));
            }
            zone.records.push(DnsRecord {
                id: uuid::Uuid::new_v4().to_string(),
                zone: zone.name.clone(),
                name,
                r#type: DnsRecordType::Txt,
                ttl: TTL,
                content: record.text.clone(),
                priority: None,
            });
        }
        zone.serial = zone.serial.wrapping_add(1).max(1);
        store.upsert_zone(&zone, &MutationOptions::default())?;
        self.host.publish().await
    }

    /// Waits until every name server of the zone answers with every record.
    async fn wait(&self, placed: &[Placed]) -> std::result::Result<(), String> {
        let store = self.host.store();
        let until = tokio::time::Instant::now() + SEEN_WITHIN;
        let mut behind = self.zone.servers.clone();
        loop {
            let mut still = Vec::new();
            for server in behind {
                let addresses = reachable(self.host, &store, &server)
                    .await
                    .map_err(|e| e.message)?;
                if !self.answers(&addresses, placed).await {
                    still.push(server);
                }
            }
            if still.is_empty() {
                return Ok(());
            }
            if tokio::time::Instant::now() >= until {
                return Err(format!(
                    "the name servers {} did not answer with the new record of {} in 2 minutes; bring its zone up to date there, then request the certificate again",
                    still.join(", "),
                    self.zone.name
                ));
            }
            behind = still;
            tokio::time::sleep(ASK_AGAIN).await;
        }
    }

    /// Whether a name server answers with every record at each address that answers at all: this
    /// server may have no way to its IPv6 one.
    async fn answers(&self, addresses: &BTreeSet<IpAddr>, placed: &[Placed]) -> bool {
        let mut answered = false;
        for address in addresses {
            let mut silent = false;
            for record in placed {
                match self.host.texts(*address, &record.name).await {
                    Some(answer) if !holds(&answer, &record.text) => return false,
                    Some(_) => {}
                    None => silent = true,
                }
            }
            answered |= !silent;
        }
        answered
    }
}

impl<H: ZoneHost> Proofs for ZoneProofs<'_, H> {
    fn kind(&self) -> ChallengeType {
        ChallengeType::Dns01
    }

    async fn place(&mut self, proofs: &[Proof]) -> std::result::Result<(), String> {
        let placed: Vec<Placed> = proofs
            .iter()
            .map(|proof| Placed {
                account_id: self.account_id.clone(),
                zone: self.zone.name.clone(),
                at_cloudflare: self.zone.cloudflare.is_some(),
                name: format!("{LABEL}.{}", proof.name.trim_start_matches("*.")),
                text: proof.dns_value.clone(),
            })
            .collect();
        let store = self.host.store();
        let written = async {
            let mut all = placed_records(&store)?;
            all.extend(placed.iter().cloned());
            save_placed(&store, &all)?;
            self.write(&placed).await
        };
        written.await.map_err(|e| e.message)?;
        self.wait(&placed).await
    }

    async fn remove(&mut self) {
        remove_placed(self.host).await;
    }
}

/// Removes every record written down as placed. One that cannot be removed now stays written down
/// for the next run.
pub(crate) async fn remove_placed(host: &impl ZoneHost) {
    let store = host.store();
    let placed = match placed_records(&store) {
        Ok(placed) if placed.is_empty() => return,
        Ok(placed) => placed,
        Err(e) => {
            tracing::warn!(error = %e.message, "the list of records placed for certificates cannot be read");
            return;
        }
    };
    let mut left = Vec::new();
    for record in &placed {
        let removed = match record.at_cloudflare {
            true => remove_at_cloudflare(host, &store, record).await,
            false => remove_here(&store, record),
        };
        if let Err(e) = removed {
            tracing::warn!(name = %record.name, error = %e.message, "a record placed for a certificate is not removed yet");
            left.push(record.clone());
        }
    }
    let here: Vec<&Placed> = placed.iter().filter(|r| !r.at_cloudflare).collect();
    if !here.is_empty()
        && let Err(e) = host.publish().await
    {
        // The stored zone is clean already; the next change of any site brings it to the servers.
        tracing::warn!(error = %e.message, "the DNS without the records of a certificate is not applied yet");
    }
    if let Err(e) = save_placed(&store, &left) {
        tracing::warn!(error = %e.message, "the list of records placed for certificates is not saved");
    }
}

fn remove_here(store: &StateStore, record: &Placed) -> Result<()> {
    let Some(mut zone) = store.get_zone(&record.zone)? else {
        return Ok(());
    };
    let name = relative_name(&zone.name, &record.name);
    let before = zone.records.len();
    zone.records
        .retain(|r| r.r#type != DnsRecordType::Txt || r.name != name || r.content != record.text);
    if zone.records.len() < before {
        zone.serial = zone.serial.wrapping_add(1).max(1);
        store.upsert_zone(&zone, &MutationOptions::default())?;
    }
    Ok(())
}

async fn remove_at_cloudflare(
    host: &impl ZoneHost,
    store: &StateStore,
    record: &Placed,
) -> Result<()> {
    let owned = owned(store, &record.account_id)?;
    let (id, token) = cloudflare::linked_zone(store.root(), &owned, &record.zone)?;
    let path = format!("/zones/{id}/dns_records");
    let found = format!("{path}?type=TXT&name={}&per_page=100", record.name);
    let found = host.cloudflare(&token, "GET", &found, None).await?;
    for row in found.as_array().into_iter().flatten() {
        let text = row["content"].as_str().unwrap_or_default();
        if text.trim_matches('"') == record.text
            && let Some(row) = row["id"].as_str()
        {
            let row = format!("{path}/{row}");
            host.cloudflare(&token, "DELETE", &row, None).await?;
        }
    }
    Ok(())
}

/// Whether a run that ended halfway left records behind.
pub(crate) fn has_placed(root: &Path) -> bool {
    root.join(PLACED_FILE).exists()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    const TOKEN: &str = "cf-token-0123456789abcdef0123456789abcdef";
    const ZONE: &str = "0123456789abcdef0123456789abcdef";

    /// Name servers and a Cloudflare account that write down what they are asked.
    #[derive(Default)]
    struct FakeZones {
        store: Option<StateStore>,
        /// The answers of `dig`, by its arguments from the server on.
        dig: Vec<(&'static str, &'static str)>,
        /// How often the name servers still answer without the record.
        behind: Mutex<usize>,
        published: Mutex<Vec<Vec<String>>>,
        calls: Mutex<Vec<String>>,
        records: Mutex<Vec<Value>>,
    }

    impl HostRun for FakeZones {
        async fn run(&self, argv: Vec<String>) -> CommandResult {
            let asked = argv.join(" ");
            let found = self.dig.iter().find(|(q, _)| {
                let mut words = q.split(' ');
                words.all(|w| argv.iter().any(|a| a == w))
                    && (q.contains('@') || !asked.contains('@'))
            });
            CommandResult {
                ok: true,
                code: 0,
                stdout: format!(
                    ";; ->>HEADER<<- opcode: QUERY, status: NOERROR, id: 1\n{}\n",
                    found.map_or("", |(_, answer)| answer)
                ),
                stderr: String::new(),
            }
        }

        async fn read(&self, _path: &str) -> Option<String> {
            None
        }
    }

    impl ZoneHost for FakeZones {
        fn store(&self) -> StateStore {
            self.store.clone().unwrap()
        }

        async fn addresses(&self, server: &str) -> BTreeSet<IpAddr> {
            let address = if server == "ns1.a.test" {
                "192.0.2.10"
            } else {
                "198.51.100.53"
            };
            BTreeSet::from([address.parse().unwrap()])
        }

        async fn texts(&self, _server: IpAddr, name: &str) -> Option<Vec<u8>> {
            let mut behind = self.behind.lock().unwrap();
            if *behind > 0 {
                *behind -= 1;
                return Some(Vec::new());
            }
            let stored = self.texts_of(name);
            let texts = stored.iter().flat_map(|t| {
                std::iter::once(t.len() as u8)
                    .chain(t.bytes())
                    .collect::<Vec<_>>()
            });
            Some(texts.collect())
        }

        async fn cloudflare(
            &self,
            token: &str,
            method: &str,
            path: &str,
            body: Option<Value>,
        ) -> Result<Value> {
            assert_eq!(token, TOKEN);
            self.calls.lock().unwrap().push(format!("{method} {path}"));
            let mut records = self.records.lock().unwrap();
            Ok(match method {
                "POST" => {
                    let mut record = body.unwrap();
                    record["id"] = json!(format!("r{}", records.len()));
                    records.push(record);
                    Value::Null
                }
                "DELETE" => {
                    records.retain(|r| !path.ends_with(r["id"].as_str().unwrap()));
                    Value::Null
                }
                _ if path.contains("dns_records") => json!(*records),
                _ => json!({ "status": "active", "name_servers": ["ns.cloudflare.test"] }),
            })
        }

        async fn publish(&self) -> Result<()> {
            let texts = self.texts_of("_acme-challenge.a.test");
            self.published.lock().unwrap().push(texts);
            Ok(())
        }
    }

    impl FakeZones {
        /// The TXT records of a name, here and at Cloudflare.
        fn texts_of(&self, name: &str) -> Vec<String> {
            let zone = self.store().get_zone("a.test").unwrap();
            let here = zone
                .into_iter()
                .flat_map(|z| z.records)
                .filter(|r| r.r#type == DnsRecordType::Txt && format!("{}.a.test", r.name) == name);
            let there = self.records.lock().unwrap();
            let there = there.iter().filter(|r| r["name"] == name);
            here.map(|r| r.content)
                .chain(there.map(|r| r["content"].as_str().unwrap().trim_matches('"').to_owned()))
                .collect()
        }
    }

    struct Site {
        host: FakeZones,
        domain: Domain,
        dir: crate::test_dir::TestDir,
        _state: (std::sync::Arc<AgentAppState>, xpanel_db::client::Db),
    }

    /// The site a.test of one account, with a zone of its own here.
    fn site(dig: &[(&'static str, &'static str)]) -> Site {
        let dir = crate::test_dir::TestDir::new("xpanel-acme-dns");
        let state = crate::routes::tests::test_state(&dir);
        crate::routes::tests::test_domains(&dir, &["a.test".to_owned()]);
        let store = crate::autossl::open_store(&state.0);
        let domain = store.get_domain("a.test").unwrap().unwrap();
        let zone = xpanel_state::DnsZoneState {
            id: "88888888-8888-4888-8888-888888888888".into(),
            account_id: Some(domain.account_id.clone()),
            name: "a.test".into(),
            serial: 7,
            records: vec![],
            replica: None,
        };
        store
            .upsert_zone(&zone, &MutationOptions::default())
            .unwrap();
        let host = FakeZones {
            store: Some(store),
            dig: dig.to_vec(),
            ..FakeZones::default()
        };
        Site {
            host,
            domain,
            dir,
            _state: state,
        }
    }

    fn proofs() -> Vec<Proof> {
        let proof = |name: &str, value: &str| Proof {
            name: name.into(),
            token: String::new(),
            answer: String::new(),
            dns_value: value.into(),
        };
        vec![
            proof("a.test", "first-value-of-forty-three-letters-0000000001"),
            proof("*.a.test", "other-value-of-forty-three-letters-0000000002"),
        ]
    }

    const NS: (&str, &str) = ("a.test NS", "a.test. 300 IN NS ns1.a.test.");
    const MINE: (&str, &str) = (
        "@127.0.0.1 a.test SOA",
        "a.test. 300 IN SOA ns1.a.test. root.a.test. 7 1 1 1 1",
    );
    const SERVED: (&str, &str) = (
        "@192.0.2.10 a.test SOA",
        "a.test. 300 IN SOA ns1.a.test. root.a.test. 7 1 1 1 1",
    );

    #[tokio::test(start_paused = true)]
    async fn the_record_stands_in_the_zone_here_only_while_it_is_needed() {
        let site = site(&[NS, MINE, SERVED]);
        let zone = find_zone(&site.host, &site.domain).await.unwrap();
        assert_eq!(zone.servers, ["ns1.a.test"]);
        *site.host.behind.lock().unwrap() = 2;
        let mut records = ZoneProofs::new(&site.host, zone, &site.domain);
        records.place(&proofs()).await.unwrap();
        assert!(has_placed(&site.dir));
        assert_eq!(site.host.texts_of("_acme-challenge.a.test").len(), 2);
        records.remove().await;
        assert!(!has_placed(&site.dir));
        // Published with both, then without them.
        let published = site.host.published.lock().unwrap().clone();
        assert_eq!(published.iter().map(Vec::len).collect::<Vec<_>>(), [2, 0]);
        let zone = site.host.store().get_zone("a.test").unwrap().unwrap();
        assert!(zone.serial > 8, "{}", zone.serial);
    }

    #[tokio::test(start_paused = true)]
    async fn name_servers_that_stay_behind_are_named_and_the_record_goes() {
        let site = site(&[NS, MINE, SERVED]);
        let zone = find_zone(&site.host, &site.domain).await.unwrap();
        *site.host.behind.lock().unwrap() = usize::MAX;
        let mut records = ZoneProofs::new(&site.host, zone, &site.domain);
        let said = records.place(&proofs()).await.unwrap_err();
        assert!(said.contains("ns1.a.test"), "{said}");
        // The agent was stopped before it removed them: the next run does.
        drop(records);
        assert!(has_placed(&site.dir));
        remove_placed(&site.host).await;
        assert!(site.host.texts_of("_acme-challenge.a.test").is_empty());
        assert!(!has_placed(&site.dir));
    }

    #[tokio::test]
    async fn a_zone_elsewhere_is_refused_with_its_name_servers() {
        // The zone is here too, but the internet is sent to other name servers.
        let away = ("a.test NS", "a.test. 300 IN NS ns.other.test.");
        let theirs = (
            "@198.51.100.53 a.test SOA",
            "a.test. 300 IN SOA ns.other.test. root.other.test. 9 1 1 1 1",
        );
        let away = site(&[away, MINE, theirs]);
        let refused = find_zone(&away.host, &away.domain).await.unwrap_err();
        assert!(refused.message.contains("ns.other.test"), "{refused}");
        assert_eq!(refused.detail["reason"], "wildcard_dns_elsewhere");
        // Another account's zone is not this one's to change.
        let mut other = site(&[NS, MINE, SERVED]);
        other.domain.account_id = "99999999-9999-4999-8999-999999999999".into();
        let refused = find_zone(&other.host, &other.domain).await.unwrap_err();
        assert_eq!(refused.detail["reason"], "wildcard_dns_elsewhere");
    }

    #[tokio::test]
    async fn a_connected_cloudflare_zone_takes_the_record_and_loses_it() {
        let site = site(&[]);
        let linked = json!({
            "accounts": [{ "id": "c1", "token": TOKEN }],
            "links": [{ "domain": "a.test", "accountId": "c1", "zoneId": ZONE }],
        });
        let file = site.dir.join(cloudflare::PROVIDERS_FILE);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, linked.to_string()).unwrap();
        let zone = find_zone(&site.host, &site.domain).await.unwrap();
        assert_eq!(zone.servers, ["ns.cloudflare.test"]);
        site.host.records.lock().unwrap().push(json!({
            "id": "kept", "name": "_acme-challenge.a.test", "content": "\"of another program\"",
        }));
        let mut records = ZoneProofs::new(&site.host, zone, &site.domain);
        records.place(&proofs()).await.unwrap();
        assert_eq!(site.host.records.lock().unwrap().len(), 3);
        records.remove().await;
        let left = site.host.records.lock().unwrap().clone();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0]["id"], "kept");
        assert!(site.host.published.lock().unwrap().is_empty());
        assert!(!has_placed(&site.dir));
    }

    #[tokio::test]
    async fn one_name_server_is_asked_for_the_texts_of_a_name() {
        let server = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let at = server.local_addr().unwrap();
        let answer = tokio::spawn(async move {
            let mut asked = [0u8; 512];
            let (n, from) = server.recv_from(&mut asked).await.unwrap();
            let mut answer = asked[..n].to_vec();
            answer.extend(b"\x05hello");
            server.send_to(&answer, from).await.unwrap();
            asked[..n].to_vec()
        });
        let texts = ask_texts(at, "_acme-challenge.a.test").await.unwrap();
        assert!(holds(&texts, "hello"));
        assert!(!holds(&texts, "hell"));
        let asked = answer.await.unwrap();
        assert_eq!(&asked[2..12], &[0, 0, 0, 1, 0, 0, 0, 0, 0, 1]);
        assert_eq!(
            &asked[12..42],
            b"\x0f_acme-challenge\x01a\x04test\x00\x00\x10\x00\x01\x00\x00"
        );
        assert!(question(&"a".repeat(64), 1).is_none());
    }
}
