//! Addresses others found to be bad: the public lists of their makers, the running bans of linked
//! servers, and the decisions of a CrowdSec the administrator already has. Each source is off
//! until it is chosen, counts for a day before it may refuse, and never closes the ports of SSH
//! and the panel unless the administrator's own addresses are named first.
//!
//! The addresses lie in one file for each source. Each is read in by itself right after the
//! firewall's own, at a restart of the server too, so a damaged one costs its source and nothing
//! else.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::routing::MethodFilter;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;
use xpanel_core::{ErrorCode, Result};
use xpanel_state::validate::{
    ParsedCidr, cidr_contains, format_cidr, parse_cidr_str, parse_ip_str,
};

use crate::compiler::nft_chain;
use crate::executor::LinuxHostExecutor;
use crate::firewall_hits::nft;
use crate::firewall_plan::PRIVATE_NETWORKS;
use crate::firewall_services::NFT_TABLE;
use crate::host_call::{self as call, HostCall, invalid, refused, revision, save, saved};
use crate::outgoing::{Mode, WATCH_MINUTES, ready_at};
use crate::routes::AgentAppState;
use crate::schedulers::iso;
use crate::state_store::{atomic_write_json, read_json_if_exists};

const FILE: &str = "security-tools/bad-addresses.json";
const KEY_FILE: &str = "security-tools/crowdsec-key.json";
const RECORD: &str = "/var/lib/xpanel/svc/bad-addresses.json";
/// One file for each source, named after it.
const FOLDER: &str = "/etc/xpanel/firewall";
const DAY: i64 = 86_400;
const MAX_ENTRIES: usize = 100_000;
const MAX_BYTES: u64 = 8 << 20;
const MAX_LINKED: usize = 2_000;
/// Reading a long list into the kernel costs work: addresses that only end wait this long.
const REWRITE_SECS: i64 = 600;
const LINKED: &str = "linked";
const CROWDSEC: &str = "crowdsec";
const CROWDSEC_URL: &str = "http://127.0.0.1:8080";

/// A public list, fetched by this server from its maker.
struct List {
    id: &'static str,
    maker: &'static str,
    urls: &'static [&'static str],
    /// Where the maker says what the list is and what it may be used for.
    terms: &'static str,
}

static LISTS: [List; 3] = [
    List {
        id: "spamhaus",
        maker: "The Spamhaus Project",
        urls: &[
            "https://www.spamhaus.org/drop/drop_v4.json",
            "https://www.spamhaus.org/drop/drop_v6.json",
        ],
        terms: "https://www.spamhaus.org/drop/terms/",
    },
    List {
        id: "blocklist_de",
        maker: "blocklist.de",
        urls: &["https://lists.blocklist.de/lists/all.txt"],
        terms: "https://www.blocklist.de/en/export.html",
    },
    List {
        id: "cins",
        maker: "CINS Army",
        urls: &["https://cinsscore.com/list/ci-badguys.txt"],
        terms: "https://cinsscore.com/",
    },
];

fn sources() -> impl Iterator<Item = &'static str> {
    LISTS.iter().map(|l| l.id).chain([LINKED, CROWDSEC])
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Policy {
    /// What each source does; one that is not named is off.
    sources: BTreeMap<String, Mode>,
    /// Whether the ports of SSH and the panel are closed to these addresses too.
    #[serde(default)]
    sign_in_ports: bool,
    #[serde(default = "crowdsec_url")]
    crowdsec_url: String,
}

fn crowdsec_url() -> String {
    CROWDSEC_URL.to_owned()
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            sources: BTreeMap::new(),
            sign_in_ports: false,
            crowdsec_url: crowdsec_url(),
        }
    }
}

impl Policy {
    fn of(&self, source: &str) -> Mode {
        self.sources.get(source).copied().unwrap_or(Mode::Off)
    }

    fn check(&mut self) -> Result<()> {
        if self.sources.keys().any(|id| !sources().any(|s| s == id)) {
            return Err(invalid("source_unknown", "this source is not known"));
        }
        self.sources.retain(|_, mode| *mode != Mode::Off);
        let url = url::Url::parse(self.crowdsec_url.trim()).ok();
        let host = url.as_ref().and_then(url::Url::host_str).unwrap_or("");
        let near = ["127.0.0.1", "[::1]", "localhost"].contains(&host);
        // The key goes with every request: outside this server only inside TLS.
        let url = url.filter(|u| {
            (u.scheme() == "https" || u.scheme() == "http" && near)
                && u.path() == "/"
                && u.query().is_none()
                && u.fragment().is_none()
                && u.username().is_empty()
                && u.password().is_none()
        });
        let Some(url) = url else {
            return Err(invalid(
                "crowdsec_url",
                "the CrowdSec address is https://host:port, or http:// on this server itself",
            ));
        };
        self.crowdsec_url = url.as_str().trim_end_matches('/').to_owned();
        Ok(())
    }
}

/// What is known of one source.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Known {
    /// The minutes it counted with the firewall loaded, up to a day of them.
    watched: u32,
    fetched_at: Option<String>,
    /// Unix seconds of the next fetch.
    next: i64,
    entries: usize,
    /// The date and the words the maker put into the list.
    made: Option<String>,
    note: Option<String>,
    /// Why the last fetch brought nothing; the list of before stays.
    error: Option<String>,
    hits: u64,
    last_hit: Option<String>,
}

/// A ban of a linked server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Shared {
    address: String,
    /// Unix seconds.
    until: i64,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    #[serde(default)]
    sources: BTreeMap<String, Known>,
    /// The bans of each linked server, by its name.
    #[serde(default)]
    linked: BTreeMap<String, Vec<Shared>>,
}

fn read_record() -> Result<Record> {
    Ok(read_json_if_exists(Path::new(RECORD))?.unwrap_or_default())
}

fn read_policy(root: &Path) -> Result<Policy> {
    let path = root.join(xpanel_state::paths::server_file(FILE));
    Ok(read_json_if_exists(&path)?.unwrap_or_default())
}

/// One change of the record or of what the firewall holds at a time.
static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
/// One round of asking others at a time. It is taken before [`TURN`], which is free meanwhile:
/// turning a source off never waits for a server that does not answer.
static FETCHING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    const BASE: &str = "/host/security-tools/bad-addresses";
    Router::new()
        .route(BASE, call::get(view).merge(call::put(change)))
        .route(&format!("{BASE}/fetch"), call::post(fetch_now))
        .route(&format!("{BASE}/crowdsec"), call::post(connect_crowdsec))
        .route(
            &format!("{BASE}/own-bans"),
            call::of_panel(MethodFilter::GET, own_bans),
        )
        .route(
            &format!("{BASE}/linked-bans"),
            call::of_panel(MethodFilter::POST, take_linked),
        )
}

// ---- The firewall ------------------------------------------------------------------------------

fn set_name(source: &str, version: u8) -> String {
    format!("xpb_{source}_v{version}")
}

/// The part of the firewall table about these addresses.
#[derive(Debug, Default)]
pub(crate) struct Rules {
    pub sets: String,
    pub chains: String,
    /// The line of the `input` chain that leads here, for new connections.
    pub jump: Option<String>,
}

/// The addresses that may always sign in to xWHM: these lists never refuse them.
fn panel_access(root: &Path) -> Vec<String> {
    let saved: Option<Value> =
        read_json_if_exists(&root.join("server/sec-panel-access.json")).unwrap_or(None);
    let allowed = crate::ssh_autoban::allowlist_from_panel_access(saved.as_ref());
    allowed
        .into_iter()
        .map(xpanel_os::validate::format_cidr)
        .collect()
}

/// What the administrator chose, for the ruleset.
#[derive(Debug, Default)]
pub(crate) struct Chosen {
    policy: Policy,
    spared: Vec<String>,
}

impl Chosen {
    pub fn read(root: &Path) -> Result<Self> {
        Ok(Self {
            policy: read_policy(root)?,
            spared: panel_access(root),
        })
    }

    pub fn rules(&self, operator_ports: &BTreeSet<u16>) -> Rules {
        render(&self.policy, &self.spared, operator_ports)
    }
}

fn render(policy: &Policy, spared: &[String], operator_ports: &BTreeSet<u16>) -> Rules {
    let mut out = Rules::default();
    for source in sources() {
        out.sets
            .push_str(&format!("  counter xpb_{source} {{ }}\n"));
        for (version, kind) in [(4, "ipv4_addr"), (6, "ipv6_addr")] {
            out.sets.push_str(&format!(
                "  set {} {{ type {kind}; flags interval; auto-merge; }}\n",
                set_name(source, version)
            ));
        }
    }
    let mut body: Vec<String> = ["ip", "ip6"]
        .iter()
        .zip(crate::traffic_limits::TRUSTED_SETS)
        .map(|(family, set)| format!("{family} saddr @{set} return"))
        .collect();
    body.extend(spared.iter().map(|network| {
        let family = if network.contains(':') { "ip6" } else { "ip" };
        format!("{family} saddr {network} return")
    }));
    if !policy.sign_in_ports && !operator_ports.is_empty() {
        let ports: Vec<String> = operator_ports.iter().map(u16::to_string).collect();
        body.push(format!("tcp dport {{ {} }} return", ports.join(", ")));
    }
    let before = body.len();
    // Those that only count come first: each counts what it knows, whoever refuses it after.
    for mode in [Mode::Watch, Mode::Block] {
        for source in sources().filter(|s| policy.of(s) == mode) {
            for (version, family) in [(4, "ip"), (6, "ip6")] {
                let end = if mode == Mode::Block {
                    " goto refuse_known"
                } else {
                    ""
                };
                body.push(format!(
                    "{family} saddr @{} counter name \"xpb_{source}\"{end}",
                    set_name(source, version)
                ));
            }
        }
    }
    if body.len() > before {
        out.chains = nft_chain("bad_addresses", "", &body);
        out.jump = Some("ct state new meta pkttype host jump bad_addresses".to_owned());
    }
    out
}

fn file_of(source: &str) -> PathBuf {
    Path::new(FOLDER).join(format!("{source}.nft"))
}

/// The command by which the firewall's unit reads the files in after its own.
pub(crate) fn read_in() -> String {
    format!(
        "/bin/sh -c 'for f in {FOLDER}/*.nft; do [ ! -e \"$$f\" ] || /usr/sbin/nft -f \"$$f\"; done'"
    )
}

/// Gives a table that was loaded anew its addresses back. A file the firewall cannot read goes,
/// and its source is asked again within the minute.
pub(crate) async fn reload(executor: &LinuxHostExecutor) {
    for source in sources() {
        let path = file_of(source);
        if !path.exists()
            || nft(executor, &["-f", &path.display().to_string()])
                .await
                .is_some()
        {
            continue;
        }
        tracing::warn!(source, "the addresses of a source could not be read in");
        let _ = std::fs::remove_file(path);
        LOADED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(source);
    }
}

/// The addresses of a source as the firewall reads them; the maker's words stay with them.
fn file_text(source: &str, addresses: &[ParsedCidr], note: Option<&str>) -> String {
    let mut out = String::from("# Written by xPanel.\n");
    if let Some(note) = note {
        let line: String = note.chars().filter(|c| !c.is_control()).collect();
        out.push_str(&format!("# {line}\n"));
    }
    for version in [4, 6] {
        let set = set_name(source, version);
        out.push_str(&format!("flush set inet {NFT_TABLE} {set}\n"));
        let own: Vec<String> = addresses
            .iter()
            .filter(|a| a.version == version)
            .map(|a| format_cidr(*a))
            .collect();
        if !own.is_empty() {
            out.push_str(&format!(
                "add element inet {NFT_TABLE} {set} {{ {} }}\n",
                own.join(", ")
            ));
        }
    }
    out
}

/// Writes the addresses down and gives them to the firewall. A firewall that is off or has no set
/// for them yet reads the file when it is loaded.
async fn load(
    executor: &LinuxHostExecutor,
    source: &str,
    addresses: &[ParsedCidr],
    note: Option<&str>,
) -> Result<()> {
    let path = file_of(source).display().to_string();
    let text = file_text(source, addresses, note);
    executor
        .write_file(&path, &text, 0o600, "root", "root")
        .await?;
    nft(executor, &["-f", &path]).await;
    Ok(())
}

// ---- Reading what others wrote -----------------------------------------------------------------

struct Read {
    addresses: Vec<ParsedCidr>,
    made: Option<String>,
    note: Option<String>,
}

fn overlaps(a: ParsedCidr, b: ParsedCidr) -> bool {
    let (wide, narrow) = if a.prefix <= b.prefix { (a, b) } else { (b, a) };
    parse_ip_str(&narrow.first_ip().to_string()).is_some_and(|ip| cidr_contains(wide, ip))
}

/// An address or network the firewall may refuse: public, and no larger than one maker can mean.
fn usable(network: ParsedCidr, private: &[ParsedCidr]) -> bool {
    let widest = if network.version == 4 { 8 } else { 16 };
    network.prefix >= widest
        && xpanel_core::validation::is_public_ip(&network.first_ip().to_string())
        && !private.iter().any(|p| overlaps(*p, network))
}

fn private_networks() -> Vec<ParsedCidr> {
    PRIVATE_NETWORKS
        .iter()
        .filter_map(|n| parse_cidr_str(n))
        .collect()
}

/// A list as its maker sends it: one address on a line, or one JSON object on a line as Spamhaus
/// writes them. `None` where it is something else.
fn parse_list(text: &str) -> Option<Read> {
    let private = private_networks();
    let mut read = Read {
        addresses: Vec::new(),
        made: None,
        note: None,
    };
    let (mut lines, mut wrong) = (0usize, 0usize);
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        let object = line
            .starts_with('{')
            .then(|| serde_json::from_str::<Value>(line).ok())
            .flatten();
        if let Some(about) = object.as_ref().filter(|o| o["type"] == "metadata") {
            let at = about["timestamp"].as_i64();
            read.made = at
                .and_then(|at| OffsetDateTime::from_unix_timestamp(at).ok())
                .map(iso);
            read.note = about["copyright"].as_str().map(str::to_owned);
            continue;
        }
        lines += 1;
        let network = match &object {
            Some(object) => object["cidr"].as_str().and_then(parse_cidr_str),
            None => parse_cidr_str(line),
        };
        match network {
            Some(network) if usable(network, &private) => read.addresses.push(network),
            Some(_) => {}
            None => wrong += 1,
        }
    }
    if read.addresses.is_empty() || wrong * 100 > lines || lines > MAX_ENTRIES {
        return None;
    }
    Some(read)
}

/// Whether a list is about as long as the one before it.
fn in_proportion(before: usize, now: usize) -> bool {
    before < 100 || (before / 4..=before * 4).contains(&now)
}

/// Whether networks together cover more of the internet than bad addresses can: such a list would
/// refuse visitors.
fn too_wide(addresses: &[ParsedCidr]) -> bool {
    [(4, 1.0 / 16.0), (6, 1.0 / 1024.0)]
        .iter()
        .any(|(version, most)| {
            let networks = addresses.iter().filter(|a| a.version == *version);
            let share: f64 = networks.map(|a| 0.5f64.powi(a.prefix.into())).sum();
            share > *most
        })
}

/// Fetches one list from its maker.
async fn download(list: &List) -> std::result::Result<Read, &'static str> {
    let mut all = Read {
        addresses: Vec::new(),
        made: None,
        note: None,
    };
    for url in list.urls {
        let body = match crate::waf_vendors::fetch(url, MAX_BYTES).await {
            Ok(body) => body,
            Err(e) => {
                tracing::warn!(list = list.id, error = %e, "a list of bad addresses was not fetched");
                return Err("unreachable");
            }
        };
        let read = std::str::from_utf8(&body).ok().and_then(parse_list);
        let read = read.ok_or("unreadable")?;
        all.addresses.extend(read.addresses);
        all.made = all.made.or(read.made);
        all.note = all.note.or(read.note);
    }
    if too_wide(&all.addresses) {
        return Err("out_of_proportion");
    }
    Ok(all)
}

/// Takes over what was fetched. A list that does not hold leaves the one of before in place.
async fn take_list(
    executor: &LinuxHostExecutor,
    list: &List,
    known: &mut Known,
    fetched: std::result::Result<Read, &'static str>,
    by_hand: bool,
    now: OffsetDateTime,
) -> Result<()> {
    // Between 23 and 25 hours, so that servers do not all ask at once.
    let random = (uuid::Uuid::new_v4().as_u128() % 7200) as i64;
    known.next = now.unix_timestamp() + DAY - 3600 + random;
    let all = match fetched {
        Ok(all) => all,
        Err(why) => {
            known.error = Some(why.to_owned());
            return Ok(());
        }
    };
    if !by_hand && !in_proportion(known.entries, all.addresses.len()) {
        known.error = Some("out_of_proportion".to_owned());
        return Ok(());
    }
    load(executor, list.id, &all.addresses, all.note.as_deref()).await?;
    known.entries = all.addresses.len();
    known.fetched_at = Some(iso(now));
    known.made = all.made;
    known.note = all.note;
    known.error = None;
    Ok(())
}

/// The length of time as CrowdSec writes it, `3h59m55.7s`, in seconds.
fn seconds(duration: &str) -> Option<i64> {
    let (sign, mut rest) = match duration.strip_prefix('-') {
        Some(rest) => (-1.0, rest),
        None => (1.0, duration),
    };
    let mut total = 0.0;
    while !rest.is_empty() {
        let digits = rest.find(|c: char| !c.is_ascii_digit() && c != '.')?;
        let number: f64 = rest[..digits].parse().ok()?;
        rest = &rest[digits..];
        let unit = rest
            .find(|c: char| c.is_ascii_digit())
            .unwrap_or(rest.len());
        total += number
            * match &rest[..unit] {
                "h" => 3600.0,
                "m" => 60.0,
                "s" => 1.0,
                "ms" => 1e-3,
                "us" | "µs" => 1e-6,
                "ns" => 1e-9,
                _ => return None,
            };
        rest = &rest[unit..];
    }
    Some((sign * total) as i64)
}

/// The running bans of CrowdSec by their number: two of them can name one address.
#[derive(Default)]
struct Decisions {
    /// The address and key they came from.
    from: Option<(String, String)>,
    /// The last answer was taken over. After one that was lost, everything is asked for again:
    /// CrowdSec tells each change once.
    current: bool,
    bans: HashMap<i64, (ParsedCidr, i64)>,
}

impl Decisions {
    /// `all` says that the answer names every running ban, and not only what changed.
    fn take(&mut self, answer: &Value, all: bool, now: i64) -> Option<()> {
        let private = private_networks();
        answer.as_object()?;
        if all {
            self.bans.clear();
        }
        // Either is null when there is none.
        let rows = |name: &str| answer[name].as_array().cloned().unwrap_or_default();
        for gone in rows("deleted") {
            gone["id"].as_i64().and_then(|id| self.bans.remove(&id));
        }
        for new in rows("new") {
            let scope = new["scope"].as_str().unwrap_or("").to_ascii_lowercase();
            if new["type"] != "ban" || new["simulated"] == true || scope != "ip" && scope != "range"
            {
                continue;
            }
            let network = new["value"].as_str().and_then(parse_cidr_str);
            let left = new["duration"].as_str().and_then(seconds);
            if let (Some(id), Some(network), Some(left)) = (new["id"].as_i64(), network, left)
                && left > 0
                && usable(network, &private)
                && self.bans.len() < MAX_ENTRIES
            {
                self.bans.insert(id, (network, now + left));
            }
        }
        self.current = true;
        Some(())
    }

    /// The bans that have not ended, whether CrowdSec answers or not.
    fn running(&mut self, now: i64) -> Vec<ParsedCidr> {
        self.bans.retain(|_, (_, until)| *until > now);
        self.bans.values().map(|(network, _)| *network).collect()
    }
}

static DECISIONS: Mutex<Option<Decisions>> = Mutex::new(None);

fn decisions() -> std::sync::MutexGuard<'static, Option<Decisions>> {
    DECISIONS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Asks CrowdSec what changed since the last minute, or for everything the first time.
async fn read_crowdsec(url: &str, key: &str) -> std::result::Result<(), &'static str> {
    let from = Some((url.to_owned(), key.to_owned()));
    let first = {
        let mut held = decisions();
        if held.as_ref().is_none_or(|d| d.from != from) {
            *held = Some(Decisions {
                from: from.clone(),
                ..Default::default()
            });
        }
        held.as_mut()
            .is_none_or(|d| !std::mem::take(&mut d.current))
    };
    let config = crate::alerts::plain_curl_config(
        &format!("{url}/v1/decisions/stream?startup={first}"),
        &[("X-Api-Key".to_owned(), key.to_owned())],
        20,
        2 * MAX_BYTES,
    );
    let executor = LinuxHostExecutor::with_limits(25_000, 2 * MAX_BYTES as usize);
    let (status, body) = crate::alerts::curl_send(&executor, &config)
        .await
        .map_err(|_| "unreachable")?;
    match status {
        200 => {}
        401 | 403 => return Err("key_refused"),
        _ => return Err("unreachable"),
    }
    let answer: Value = serde_json::from_str(&body).map_err(|_| "unreadable")?;
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let mut held = decisions();
    // Another service or key was linked meanwhile: this answer is not about it.
    let held = held.as_mut().filter(|d| d.from == from);
    held.and_then(|d| d.take(&answer, first, now))
        .ok_or("unreadable")
}

// ---- Every minute ------------------------------------------------------------------------------

/// What the counters of the table held, until the next minute; nothing of a source while the
/// table is not loaded.
static HITS: Mutex<BTreeMap<String, u64>> = Mutex::new(BTreeMap::new());

pub(crate) fn count(counted: Vec<(String, u64)>) {
    let mut hits = HITS.lock().unwrap_or_else(|e| e.into_inner());
    for (source, n) in counted {
        *hits.entry(source).or_default() += n;
    }
}

/// What the firewall holds of the sources whose addresses come and go, and since when.
static LOADED: Mutex<BTreeMap<&'static str, (Vec<ParsedCidr>, i64)>> = Mutex::new(BTreeMap::new());

/// Gives the firewall the addresses of now where they are others than those it holds.
async fn follow(
    executor: &LinuxHostExecutor,
    source: &'static str,
    mut addresses: Vec<ParsedCidr>,
    now: i64,
) -> Result<()> {
    addresses.sort_by_key(|a| (a.version, a.value, a.prefix));
    addresses.dedup();
    let wait = {
        let loaded = LOADED.lock().unwrap_or_else(|e| e.into_inner());
        loaded.get(source).is_some_and(|(held, at)| {
            let key = |a: &ParsedCidr| (a.version, a.value, a.prefix);
            let new = |a: &ParsedCidr| held.binary_search_by_key(&key(a), key).is_err();
            *held == addresses || now - at < REWRITE_SECS && !addresses.iter().any(new)
        })
    };
    if wait && file_of(source).exists() {
        return Ok(());
    }
    load(executor, source, &addresses, None).await?;
    let mut loaded = LOADED.lock().unwrap_or_else(|e| e.into_inner());
    loaded.insert(source, (addresses, now));
    Ok(())
}

pub const INTERVAL_SECS: u64 = 60;

pub(crate) async fn tick(state: &AgentAppState) -> Result<()> {
    let Ok(_one) = FETCHING.try_lock() else {
        return Ok(());
    };
    let asked = read_policy(state.store.root_dir())?;
    if asked.sources.is_empty() {
        HITS.lock().unwrap_or_else(|e| e.into_inner()).clear();
        return Ok(());
    }
    let begun = OffsetDateTime::now_utc().unix_timestamp();
    let mut record = read_record()?;
    let mut lists = Vec::new();
    for list in LISTS.iter().filter(|l| asked.of(l.id) != Mode::Off) {
        let known = record.sources.remove(list.id).unwrap_or_default();
        if known.next <= begun || !file_of(list.id).exists() && known.fetched_at.is_some() {
            lists.push((list, download(list).await));
        }
    }
    let crowdsec = match crowdsec_key(state)? {
        _ if asked.of(CROWDSEC) == Mode::Off => Ok(()),
        Some(key) => read_crowdsec(&asked.crowdsec_url, &key).await,
        None => Err("key_missing"),
    };

    let _turn = TURN.lock().await;
    let policy = read_policy(state.store.root_dir())?;
    if policy != asked {
        // The next minute asks for what is chosen now.
        return Ok(());
    }
    let at = OffsetDateTime::now_utc();
    let now = at.unix_timestamp();
    let mut record = read_record()?;
    let before = json!(record);
    for bans in record.linked.values_mut() {
        bans.retain(|b| b.until > now);
    }
    record.linked.retain(|_, bans| !bans.is_empty());
    for (list, fetched) in lists {
        let known = record.sources.entry(list.id.to_owned()).or_default();
        take_list(&state.executor, list, known, fetched, false, at).await?;
    }
    if policy.of(LINKED) != Mode::Off {
        let bans = record.linked.values().flatten();
        let addresses = bans
            .filter_map(|b| parse_cidr_str(&b.address))
            .collect::<Vec<_>>();
        let known = record.sources.entry(LINKED.to_owned()).or_default();
        known.entries = addresses.len();
        follow(&state.executor, LINKED, addresses, now).await?;
    }
    if policy.of(CROWDSEC) != Mode::Off {
        // A ban ends in its time whether CrowdSec answers or not.
        let addresses = decisions()
            .as_mut()
            .map(|d| d.running(now))
            .unwrap_or_default();
        let known = record.sources.entry(CROWDSEC.to_owned()).or_default();
        known.entries = addresses.len();
        known.error = crowdsec.err().map(str::to_owned);
        if known.error.is_none() {
            // The minute stands there only while something is wrong or new.
            known.fetched_at.get_or_insert_with(|| iso(at));
        }
        follow(&state.executor, CROWDSEC, addresses, now).await?;
    }
    let hits = std::mem::take(&mut *HITS.lock().unwrap_or_else(|e| e.into_inner()));
    for source in sources().filter(|s| policy.of(s) != Mode::Off) {
        let known = record.sources.entry(source.to_owned()).or_default();
        let Some(n) = hits.get(source) else {
            continue;
        };
        // It counts from its first addresses on.
        if known.entries > 0 || known.error.is_none() {
            known.watched = (known.watched + 1).min(WATCH_MINUTES);
        }
        if *n > 0 {
            known.hits += n;
            known.last_hit = Some(iso(at));
        }
    }
    if json!(record) != before {
        atomic_write_json(Path::new(RECORD), &record, 0o600)?;
    }
    Ok(())
}

fn crowdsec_key(state: &AgentAppState) -> Result<Option<String>> {
    let saved: Option<Value> = saved(state, KEY_FILE)?;
    Ok(saved.and_then(|v| v["key"].as_str().map(str::to_owned)))
}

/// Whether a source refuses an address now, for the address test: its id, and whether the ports of
/// SSH and the panel are closed to it too.
pub(crate) async fn refuses(state: &AgentAppState, address: &str) -> Option<(String, bool)> {
    let policy = read_policy(state.store.root_dir()).ok()?;
    let ip = parse_ip_str(address)?;
    let spared = panel_access(state.store.root_dir());
    let mut spared = spared.iter().filter_map(|n| parse_cidr_str(n));
    if spared.any(|n| cidr_contains(n, ip)) {
        return None;
    }
    let version = if ip.version == 4 { 4 } else { 6 };
    for source in sources().filter(|s| policy.of(s) == Mode::Block) {
        let set = set_name(source, version);
        let element = format!("{{ {address} }}");
        let argv = ["get", "element", "inet", NFT_TABLE, &set, &element];
        if nft(&state.executor, &argv).await.is_some() {
            return Some((source.to_owned(), policy.sign_in_ports));
        }
    }
    None
}

// ---- What the administrator sees and does ------------------------------------------------------

async fn view(op: HostCall) -> Result<Value> {
    show(&op.state).await
}

async fn show(state: &AgentAppState) -> Result<Value> {
    let policy = read_policy(state.store.root_dir())?;
    let record = read_record()?;
    let now = OffsetDateTime::now_utc();
    let rows: Vec<Value> = sources()
        .map(|id| {
            let known = record.sources.get(id).cloned().unwrap_or_default();
            let list = LISTS.iter().find(|l| l.id == id);
            json!({
                "id": id,
                "maker": list.map(|l| l.maker),
                "terms": list.map(|l| l.terms),
                "addresses": list.map(|l| l.urls),
                "mode": policy.of(id),
                "entries": known.entries,
                "fetchedAt": known.fetched_at,
                "nextAt": list
                    .filter(|_| policy.of(id) != Mode::Off)
                    .and_then(|_| OffsetDateTime::from_unix_timestamp(known.next).ok())
                    .filter(|at| at.unix_timestamp() > 0)
                    .map(iso),
                "made": known.made,
                "note": known.note,
                "error": known.error,
                "readyAt": (known.watched > 0).then(|| ready_at(known.watched, now)),
                "hits": known.hits,
                "lastHit": known.last_hit,
            })
        })
        .collect();
    let linked: Vec<Value> = record
        .linked
        .iter()
        .map(|(server, bans)| json!({ "server": server, "bans": bans.len() }))
        .collect();
    Ok(json!({
        "revision": revision(&policy),
        "policy": policy,
        "sources": rows,
        "linkedServers": linked,
        "crowdsecKeySaved": crowdsec_key(state)?.is_some(),
        "observedAt": iso(now),
    }))
}

/// Refuses what could shut the administrator out, and a block that was not watched for a day.
fn check_change(
    previous: &Policy,
    next: &Policy,
    record: &Record,
    own: &[ParsedCidr],
    client: Option<&str>,
) -> Result<()> {
    for (source, mode) in &next.sources {
        // Another CrowdSec is another source.
        let other = source == CROWDSEC && previous.crowdsec_url != next.crowdsec_url;
        let watched = record.sources.get(source).map_or(0, |k| k.watched);
        if *mode == Mode::Block
            && (other || previous.of(source) != Mode::Block && watched < WATCH_MINUTES)
        {
            return Err(refused(
                ErrorCode::PreconditionFailed,
                "bad_addresses_watch_first",
                "a source counts for 24 hours before it can refuse connections",
            ));
        }
    }
    if next.sign_in_ports && !previous.sign_in_ports {
        // The command line of the server itself has no address, and can always turn this off.
        let named = client.is_none_or(|client| {
            parse_ip_str(client).is_some_and(|ip| own.iter().any(|n| cidr_contains(*n, ip)))
        });
        if own.is_empty() || !named {
            return Err(refused(
                ErrorCode::PreconditionFailed,
                "own_address_first",
                "add the address you work from to the trusted addresses of the firewall first",
            ));
        }
    }
    Ok(())
}

async fn change(op: HostCall) -> Result<Value> {
    let turn = TURN.lock().await;
    let root = op.state.store.root_dir();
    let previous = read_policy(root)?;
    let mut next: Policy = op.policy(&previous)?;
    next.check()?;
    let mut own: Vec<ParsedCidr> = panel_access(root)
        .iter()
        .filter_map(|n| parse_cidr_str(n))
        .collect();
    let firewall: Option<xpanel_state::types::StoredFirewallState> =
        read_json_if_exists(&root.join("server/firewall.json"))?;
    let trusted = firewall.iter().flat_map(|f| &f.trusted);
    own.extend(trusted.filter_map(|t| parse_cidr_str(t)));
    let mut record = read_record()?;
    check_change(
        &previous,
        &next,
        &record,
        &own,
        op.body["clientAddress"].as_str(),
    )?;
    if next.crowdsec_url != previous.crowdsec_url {
        record.sources.remove(CROWDSEC);
    }
    if next.of(CROWDSEC) != Mode::Off && crowdsec_key(&op.state)?.is_none() {
        return Err(invalid(
            "crowdsec_key",
            "CrowdSec needs the key that cscli bouncers add gave",
        ));
    }
    follow_change(&op, &previous, &next, record).await?;
    drop(turn);
    // What was just chosen is fetched now, not within the next minute.
    tick(&op.state).await?;
    show(&op.state).await
}

/// Saves the policy, applies it and forgets what a source brought that is off now.
async fn follow_change(
    op: &HostCall,
    previous: &Policy,
    next: &Policy,
    mut record: Record,
) -> Result<()> {
    op.save_and_apply(FILE, previous, next).await?;
    for source in sources().filter(|s| next.of(s) == Mode::Off) {
        let _ = std::fs::remove_file(file_of(source));
        record.sources.remove(source);
        LOADED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(source);
    }
    if next.of(LINKED) == Mode::Off {
        record.linked.clear();
    }
    if next.of(CROWDSEC) == Mode::Off {
        *decisions() = None;
    }
    atomic_write_json(Path::new(RECORD), &record, 0o600)
}

/// `POST …/crowdsec`: `{ key, url? }` links a CrowdSec, which counts first like every source.
async fn connect_crowdsec(op: HostCall) -> Result<Value> {
    let key = call::plain_text(&op.body, "key", 256)?;
    if key.is_empty() {
        return Err(invalid(
            "crowdsec_key",
            "CrowdSec needs the key that cscli bouncers add gave",
        ));
    }
    let turn = TURN.lock().await;
    let previous = read_policy(op.state.store.root_dir())?;
    let mut next = previous.clone();
    if let Some(url) = op.body["url"].as_str().filter(|u| !u.trim().is_empty()) {
        next.crowdsec_url = url.to_owned();
    }
    next.check()?;
    let mut record = read_record()?;
    // Another service, or another key, is watched anew before it may refuse.
    let other = next.crowdsec_url != previous.crowdsec_url
        || crowdsec_key(&op.state)?.as_deref() != Some(key.as_str());
    if other || next.of(CROWDSEC) == Mode::Off {
        next.sources.insert(CROWDSEC.to_owned(), Mode::Watch);
        record.sources.remove(CROWDSEC);
    }
    save(&op.state, KEY_FILE, &json!({ "key": key }))?;
    *decisions() = None;
    follow_change(&op, &previous, &next, record).await?;
    drop(turn);
    tick(&op.state).await?;
    show(&op.state).await
}

/// `POST …/fetch`: one list again now, whatever its length is.
async fn fetch_now(op: HostCall) -> Result<Value> {
    let _one = FETCHING.lock().await;
    let id = op.body["list"].as_str().unwrap_or("");
    let chosen = || -> Result<&'static List> {
        let policy = read_policy(op.state.store.root_dir())?;
        LISTS
            .iter()
            .find(|l| l.id == id && policy.of(id) != Mode::Off)
            .ok_or_else(|| invalid("list_off", "this list is not turned on"))
    };
    let list = chosen()?;
    let known = read_record()?.sources.remove(id).unwrap_or_default();
    let now = OffsetDateTime::now_utc();
    // Spamhaus asks for an hour between two downloads.
    let format = &time::format_description::well_known::Rfc3339;
    let last = known.fetched_at.as_deref();
    let last = last.and_then(|at| OffsetDateTime::parse(at, format).ok());
    if last.is_some_and(|at| now - at < time::Duration::HOUR) {
        return Err(refused(
            ErrorCode::PreconditionFailed,
            "fetched_lately",
            "this list was fetched within the last hour",
        ));
    }
    let fetched = download(list).await;
    let _turn = TURN.lock().await;
    // It may have been turned off meanwhile.
    chosen()?;
    let mut record = read_record()?;
    let known = record.sources.entry(id.to_owned()).or_default();
    take_list(&op.state.executor, list, known, fetched, true, now).await?;
    atomic_write_json(Path::new(RECORD), &record, 0o600)?;
    show(&op.state).await
}

/// `GET …/own-bans`: the running bans this server made itself, for its linked servers. What it got
/// from others is not among them.
async fn own_bans(op: HostCall) -> Result<Value> {
    let ledger = crate::host_security_tools::autoban_ledger(&op.state)?;
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let bans: Vec<Value> = ledger
        .bans
        .iter()
        .chain(&ledger.by_hand)
        .filter(|b| b.until > now)
        .map(|b| json!({ "address": b.address, "left": b.until - now }))
        .collect();
    Ok(json!({ "bans": bans }))
}

/// The bans a linked server sent, as this server keeps them. The time left counts, not the clock
/// of the other server.
fn received(bans: &[Value], now: i64) -> Vec<Shared> {
    let private = private_networks();
    bans.iter()
        .filter_map(|ban| {
            let network = parse_cidr_str(ban["address"].as_str()?)?;
            let left = ban["left"].as_i64().filter(|left| *left > 0)?;
            let one = if network.version == 4 { 32 } else { 64 };
            (network.prefix >= one && usable(network, &private)).then(|| Shared {
                address: format_cidr(network),
                until: now + left.min(i64::from(crate::ssh_autoban::MAX_BAN_MIN) * 60),
            })
        })
        .take(MAX_LINKED)
        .collect()
}

/// `POST …/linked-bans`: what the API read from the linked servers. A server that did not answer is
/// not named with bans, and its last ones run out by themselves.
async fn take_linked(op: HostCall) -> Result<Value> {
    if read_policy(op.state.store.root_dir())?.of(LINKED) == Mode::Off {
        return Ok(json!({ "taken": 0 }));
    }
    let _turn = TURN.lock().await;
    let mut record = read_record()?;
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let servers = op.body["servers"].as_array().cloned().unwrap_or_default();
    let names: BTreeSet<&str> = servers.iter().filter_map(|s| s["name"].as_str()).collect();
    record
        .linked
        .retain(|name, _| names.contains(name.as_str()));
    let mut taken = 0;
    for server in &servers {
        let (Some(name), Some(bans)) = (server["name"].as_str(), server["bans"].as_array()) else {
            continue;
        };
        let bans = received(bans, now);
        taken += bans.len();
        record.linked.insert(name.to_owned(), bans);
    }
    atomic_write_json(Path::new(RECORD), &record, 0o600)?;
    Ok(json!({ "taken": taken }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(value: Value) -> Policy {
        let mut policy: Policy = serde_json::from_value(value).unwrap();
        policy.check().unwrap();
        policy
    }

    #[test]
    fn nothing_is_asked_or_refused_until_a_source_is_chosen() {
        let ports = BTreeSet::from([22, 2087]);
        let off = render(&Policy::default(), &[], &ports);
        assert!(off.jump.is_none() && off.chains.is_empty());
        // The files of the folder find their sets whatever is chosen.
        for source in sources() {
            assert!(
                off.sets
                    .contains(&format!("set {} {{", set_name(source, 4)))
            );
        }
        let watch = render(
            &policy(json!({ "sources": { "spamhaus": "watch", "cins": "off" } })),
            &["198.51.100.0/24".to_owned()],
            &ports,
        );
        assert!(!watch.chains.contains("refuse_known") && !watch.chains.contains("cins"));
        assert!(
            watch
                .chains
                .contains("ip saddr @xpb_spamhaus_v4 counter name \"xpb_spamhaus\"\n")
        );
        let block = render(
            &policy(json!({ "sources": { "spamhaus": "block", "cins": "watch" } })),
            &["198.51.100.0/24".to_owned()],
            &ports,
        );
        let at = |text: &str| block.chains.find(text).unwrap_or_else(|| panic!("{text}"));
        let first = at("ip saddr @xpb_cins_v4");
        for spared in [
            "ip saddr @xp_trusted_ip return",
            "ip6 saddr @xp_trusted_ip6 return",
            "ip saddr 198.51.100.0/24 return",
            "tcp dport { 22, 2087 } return",
        ] {
            assert!(at(spared) < first, "{spared}");
        }
        assert!(first < at("goto refuse_known"));
        let closed = render(
            &policy(json!({ "sources": { "spamhaus": "block" }, "signInPorts": true })),
            &[],
            &ports,
        );
        assert!(!closed.chains.contains("tcp dport"));
    }

    #[test]
    fn a_list_is_read_as_its_maker_writes_it() {
        let spamhaus = "{\"cidr\":\"1.10.16.0/20\",\"sblid\":\"SBL1\",\"rir\":\"apnic\"}\n\
            {\"cidr\":\"2001:678:254::/48\",\"sblid\":\"SBL2\",\"rir\":\"ripencc\"}\n\
            {\"type\":\"metadata\",\"timestamp\":1798378004,\"copyright\":\"(c) The maker\"}\n";
        let read = parse_list(spamhaus).unwrap();
        let text = file_text("spamhaus", &read.addresses, read.note.as_deref());
        assert_eq!(read.made.as_deref(), Some("2026-12-27T13:26:44Z"));
        assert_eq!(
            text,
            "# Written by xPanel.\n# (c) The maker\n\
             flush set inet xpanel xpb_spamhaus_v4\n\
             add element inet xpanel xpb_spamhaus_v4 { 1.10.16.0/20 }\n\
             flush set inet xpanel xpb_spamhaus_v6\n\
             add element inet xpanel xpb_spamhaus_v6 { 2001:678:254::/48 }\n"
        );
        // Private, reserved and far too wide networks are left out.
        let plain = "# a comment\n1.1.220.166\n10.0.0.0/8\n127.0.0.1\n192.168.4.4\n0.0.0.0/0\n172.0.0.0/8\n";
        assert_eq!(parse_list(plain).unwrap().addresses.len(), 1);
        for wrong in [
            "",
            "<html>\n<body>\n",
            "10.0.0.1\n",
            "1.1.1.1\nnot an address\n",
        ] {
            assert!(parse_list(wrong).is_none(), "{wrong}");
        }
        assert!(in_proportion(0, 9) && in_proportion(1768, 1800));
        assert!(!in_proportion(1768, 20) && !in_proportion(1768, 90_000));
        let networks = |list: std::ops::Range<u8>| -> Vec<ParsedCidr> {
            list.filter_map(|n| parse_cidr_str(&format!("{n}.0.0.0/8")))
                .collect()
        };
        assert!(!too_wide(&read.addresses) && !too_wide(&networks(20..30)));
        assert!(too_wide(&networks(20..90)));
    }

    #[test]
    fn a_source_refuses_after_a_day_and_never_the_administrator() {
        let known = Known {
            watched: WATCH_MINUTES,
            ..Default::default()
        };
        let short = Known {
            watched: WATCH_MINUTES - 1,
            ..Default::default()
        };
        let sources = [("cins", &known), ("crowdsec", &known), ("linked", &short)];
        let record = Record {
            sources: sources.map(|(id, k)| (id.to_owned(), k.clone())).into(),
            ..Default::default()
        };
        let watch = policy(json!({ "sources": { "cins": "watch" } }));
        let block = policy(json!({ "sources": { "cins": "block" } }));
        let other = policy(json!({ "sources": { "spamhaus": "block" } }));
        let check = |next: &Policy, own: &[ParsedCidr], client: Option<&str>| {
            check_change(&watch, next, &record, own, client).is_ok()
        };
        assert!(check(&block, &[], None) && !check(&other, &[], None));
        let early = policy(json!({ "sources": { "linked": "block" } }));
        assert!(!check(&early, &[], None));
        // A CrowdSec that blocks stays; another one is watched first.
        let linked = policy(json!({ "sources": { "crowdsec": "block" } }));
        let moved = policy(json!({ "sources": { "crowdsec": "block" },
            "crowdsecUrl": "https://other.example.com" }));
        assert!(check_change(&linked, &linked, &Record::default(), &[], None).is_ok());
        assert!(check_change(&linked, &moved, &record, &[], None).is_err());
        let ports = policy(json!({ "sources": { "cins": "watch" }, "signInPorts": true }));
        let own = [parse_cidr_str("198.51.100.0/24").unwrap()];
        assert!(!check(&ports, &[], None));
        assert!(!check(&ports, &own, Some("203.0.113.5")));
        assert!(check(&ports, &own, Some("198.51.100.7")) && check(&ports, &own, None));
    }

    #[test]
    fn crowdsec_decisions_come_go_and_end() {
        for (text, wanted) in [
            ("3h51m57.363171728s", Some(13_917)),
            ("-18897h25m52.8s", Some(-68_030_752)),
            ("500ms", Some(0)),
            ("3 hours", None),
            ("12", None),
        ] {
            assert_eq!(seconds(text), wanted, "{text}");
        }
        let ban = |id: i64, value: &str, kind: &str, scope: &str| {
            json!({ "id": id, "value": value, "type": kind, "scope": scope, "duration": "1h0m0s",
                    "origin": "crowdsec", "scenario": "x" })
        };
        let mut held = Decisions::default();
        let first = json!({ "deleted": null, "new": [
            ban(1, "1.2.3.4", "ban", "Ip"), ban(2, "1.2.3.4", "ban", "ip"),
            ban(3, "5.6.0.0/16", "ban", "Range"), ban(4, "9.9.9.9", "captcha", "Ip"),
            ban(5, "somebody", "ban", "username"), ban(6, "10.0.0.1", "ban", "Ip"),
        ] });
        held.take(&first, true, 1000).unwrap();
        assert_eq!(held.bans.len(), 3);
        // The other decision about the address still runs.
        held.take(
            &json!({ "new": null, "deleted": [ban(1, "1.2.3.4", "ban", "Ip")] }),
            false,
            1060,
        )
        .unwrap();
        assert!(held.bans.contains_key(&2) && held.bans[&2].1 == 4600);
        assert!(held.take(&json!("no"), true, 1060).is_none());
        assert_eq!(held.running(4599).len(), 2);
        assert!(held.running(4600).is_empty(), "a ban ends by itself");
        held.take(&first, true, 5000).unwrap();
        let all = json!({ "new": [ban(3, "5.6.0.0/16", "ban", "Range")], "deleted": null });
        held.take(&all, true, 5000).unwrap();
        assert_eq!(
            held.running(5000).len(),
            1,
            "a whole answer replaces what was known"
        );
        for (url, good) in [
            ("http://127.0.0.1:8080", true),
            ("https://crowdsec.example.com:8080/", true),
            ("http://crowdsec.example.com:8080", false),
            ("https://user@example.com", false),
            ("file:///etc/passwd", false),
        ] {
            let mut policy = Policy {
                crowdsec_url: url.to_owned(),
                ..Default::default()
            };
            assert_eq!(policy.check().is_ok(), good, "{url}");
        }
    }

    #[test]
    fn a_linked_server_gives_single_addresses_for_a_time() {
        let sent = json!([
            { "address": "1.2.3.4", "left": 60 },
            { "address": "2a01:4f8::/64", "left": 99_999_999 },
            { "address": "1.2.0.0/16", "left": 60 },
            { "address": "192.168.1.1", "left": 60 },
            { "address": "1.2.3.5", "left": -4 },
            { "address": 7 },
        ]);
        let kept = received(sent.as_array().unwrap(), 1000);
        assert_eq!(kept.len(), 2);
        assert_eq!((kept[0].address.as_str(), kept[0].until), ("1.2.3.4", 1060));
        assert_eq!(kept[1].until, 1000 + 10_080 * 60);
    }
}
