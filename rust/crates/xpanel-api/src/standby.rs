//! The standby server. This server keeps a closed copy of the accounts of a linked server, its
//! primary, and serves them once root switches over.
//!
//! A round asks the primary for each account over the transfer routes: the first package is whole,
//! each later one holds what changed since (`base`) and is applied over the copy. An account whose
//! set-up changed is copied whole again, and the copy it replaces goes only once the new package
//! is here. A copy is held closed like the one a live transfer makes: its sites do not answer, its
//! scheduled tasks are off, and mail for it goes to the primary (`EdgeArriving` and `EdgeMoved`).
//! The primary goes on answering for the DNS zones; their records wait in the copy's file.
//!
//! The switch opens the copies, takes the zones over with this server's addresses and has the
//! members of the DNS cluster take them from here. A primary that answers is closed first and
//! gives what changed last, so nothing is lost; one that does not answer loses what it took since
//! the last round, which the plan shows. When it comes back, [`fence`] closes the accounts there
//! before they serve anything old. The return opens them on the primary again as they were.
//!
//! Files: `server/standby.json`, and `server/standby/<user>.json` for each copy (mode 0600). A
//! server without a standby reads one absent file a minute.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::http::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use xpanel_core::progress::{Outcome, Tracker};
use xpanel_core::{Account, ErrorCode, Locale, Result, StoredMessage, XpanelError};
use xpanel_db::repos::jobs::JobStatus;
use xpanel_db::repos::{jobs, principals};
use xpanel_state::{
    DnsRecord, DnsRecordType, DnsZoneState, MutationOptions, StateStore, StoredAccount,
};

use crate::AppState;
use crate::live_transfer as live;
use crate::routes::{ApiError, CallerContext};
use crate::server_nodes as nodes;
use crate::session::{format_ms_iso, now_iso_utc, now_ms, parse_iso_ms};
use crate::transfer_runs::{self as runs, Source};

const SETUP: &str = "standby.json";
const COPIES: &str = "standby";
/// The slot of the one run that builds accounts here at a time, transfers included.
const SLOT: &str = "standby";
const JOB_KINDS: &str = "standby.";
const TICK: Duration = Duration::from_secs(60);
const MAX_HOURS: u32 = 7 * 24;
const LOOKUP: Duration = Duration::from_secs(3);

type Api<T> = std::result::Result<T, ApiError>;

/// Serializes the read-change-write of the set-up.
static LOCK: Mutex<()> = Mutex::new(());
/// Root stopped the running job: it ends after its current account.
static STOP: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Setup {
    /// The linked server this one follows.
    node: String,
    enabled: bool,
    every_hours: u32,
    /// `None`: every account the primary has, the ones it gets later too.
    accounts: Option<BTreeSet<String>>,
    /// The root whose name the rounds run under.
    by: String,
    last_run_at: Option<String>,
    last_error: Option<String>,
    job: Option<String>,
    /// Copies whose account the primary no longer has.
    gone: BTreeSet<String>,
    /// Set while accounts of the primary are served here: no round runs then.
    switched_at: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Stage {
    /// Closed, and brought up to date by every round.
    Following,
    /// Served here.
    Switched,
    /// Closed again after the primary took the account back. It holds what changed here, so no
    /// round overwrites it.
    Returned,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Copy {
    username: String,
    stage: Stage,
    account_id: Option<String>,
    /// The package on the primary that the copy holds in whole; `None` while one is applied.
    base: Option<String>,
    digest: Option<String>,
    /// The account's address on the primary.
    ipv4: String,
    zones: Vec<Zone>,
    /// The tasks to switch on here, by their ids here and on the primary.
    tasks: Vec<(String, String)>,
    /// The account was suspended on the primary, so it is served suspended.
    suspended: bool,
    /// When the primary began to read the account for the newest whole copy here.
    synced_at: Option<String>,
    /// What of the sites, databases and mailboxes of the copy did not answer as on the primary;
    /// `None` until they were asked.
    differs: Option<Vec<String>>,
    error: Option<String>,
    /// The name the primary holds the account closed under.
    session: Option<String>,
    switched_at: Option<String>,
    /// The primary has not confirmed yet that it closed the account.
    fence: bool,
    /// The primary was asked to serve the account again, and its answer is not saved yet.
    asked_back: bool,
    /// The primary serves the account again, and this copy of it is still open.
    taken_back: bool,
    /// The owner signs in on the primary with a second step, which stays there.
    two_factor: bool,
    /// Kinds of settings the account has on the primary that no copy carries.
    left_behind: Vec<String>,
    /// The zones this server held before the switch, for the return.
    kept_zones: Vec<DnsZoneState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Zone {
    name: String,
    records: Vec<Record>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    name: String,
    r#type: DnsRecordType,
    ttl: u32,
    content: String,
    priority: Option<u16>,
}

impl Copy {
    fn new(username: &str) -> Self {
        Self {
            username: username.to_owned(),
            stage: Stage::Following,
            account_id: None,
            base: None,
            digest: None,
            ipv4: String::new(),
            zones: Vec::new(),
            tasks: Vec::new(),
            suspended: false,
            synced_at: None,
            differs: None,
            error: None,
            session: None,
            switched_at: None,
            fence: false,
            asked_back: false,
            taken_back: false,
            two_factor: false,
            left_behind: Vec::new(),
            kept_zones: Vec::new(),
        }
    }

    /// The copy can serve: an account is here and holds one package in whole.
    fn whole(&self) -> bool {
        self.account_id.is_some() && self.base.is_some()
    }
}

fn api(e: XpanelError) -> ApiError {
    ApiError::from_xpanel(e)
}

fn refuse(code: ErrorCode, message: &str, reason: &str) -> ApiError {
    nodes::api(code, message, Some(reason))
}

fn failed(message: impl Into<String>) -> ApiError {
    api(XpanelError::new(ErrorCode::PreconditionFailed, message))
}

// ---- The files ---------------------------------------------------------------------------------

fn read_setup(store: &StateStore) -> Result<Option<Setup>> {
    store.server_settings().read_if_exists(SETUP)
}

fn change_setup(store: &StateStore, step: impl FnOnce(&mut Setup)) -> Result<()> {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(mut setup) = read_setup(store)? else {
        return Ok(());
    };
    step(&mut setup);
    store
        .server_settings()
        .write_json_with_mode(SETUP, &setup, 0o600)
}

fn copy_file(username: &str) -> Result<String> {
    xpanel_core::validation::validate_username(username)?;
    Ok(format!("{COPIES}/{username}.json"))
}

fn read_copy(store: &StateStore, username: &str) -> Result<Option<Copy>> {
    store
        .server_settings()
        .read_if_exists(&copy_file(username)?)
}

fn save_copy(store: &StateStore, copy: &Copy) -> Result<()> {
    store
        .server_settings()
        .write_json_with_mode(&copy_file(&copy.username)?, copy, 0o600)
}

fn read_copies(store: &StateStore) -> Result<Vec<Copy>> {
    let mut copies: Vec<Copy> = store.server_settings().list_files(COPIES)?;
    copies.sort_by(|a, b| a.username.cmp(&b.username));
    Ok(copies)
}

/// What an account is made of here, without its records in DNS: those wait in the copy's file, so
/// a change of them alone copies nothing again.
fn digest_of(bundle: &Value) -> String {
    let mut rest = bundle.clone();
    if let Some(o) = rest.as_object_mut() {
        o.remove("zones");
    }
    live::state_digest(&rest)
}

fn zones_of(bundle: &Value) -> Result<Vec<Zone>> {
    serde_json::from_value(bundle["zones"].clone()).map_err(|_| {
        XpanelError::new(
            ErrorCode::PreconditionFailed,
            "the DNS records of the account cannot be read here",
        )
    })
}

// ---- State changes -----------------------------------------------------------------------------

/// `standby.open`: the copy of `username` answers, and this server holds its zones, with its own
/// address in place of the primary's. What it held of them before is kept for the return.
pub(crate) fn open(store: &StateStore, params: &Value, opts: &MutationOptions) -> Result<Value> {
    let (mut copy, acc) = held(store, params)?;
    let now = now_iso_utc();
    let nameservers = store
        .get_server_settings()?
        .map(|s| s.settings.nameservers)
        .unwrap_or_default();
    let mut before = Vec::new();
    for zone in &copy.zones {
        let existing = store.get_zone(&zone.name)?;
        if existing
            .as_ref()
            .and_then(|z| z.account_id.as_ref())
            .is_some_and(|owner| *owner != acc.id)
        {
            return Err(XpanelError::new(
                ErrorCode::PreconditionFailed,
                format!("the DNS zone {} belongs to another account here", zone.name),
            ));
        }
        before.push(existing);
    }
    // A second try after a failed one finds its own zones: the first record is the true one.
    if copy.kept_zones.is_empty() {
        copy.kept_zones = before
            .iter()
            .flatten()
            .filter(|z| z.account_id.is_none())
            .cloned()
            .collect();
        save_copy(store, &copy)?;
    }
    for (zone, existing) in copy.zones.iter().zip(before) {
        // A zone the cluster already serves here keeps its name servers; another one names ours.
        let clustered = copy.kept_zones.iter().any(|z| z.name == zone.name);
        let serial = existing.as_ref().map_or(0, |z| z.serial);
        store.upsert_zone(
            &DnsZoneState {
                id: existing.map_or_else(|| uuid::Uuid::new_v4().to_string(), |z| z.id),
                account_id: Some(acc.id.clone()),
                name: zone.name.clone(),
                serial: live::next_serial(serial, &now),
                records: records_here(
                    zone,
                    &copy.ipv4,
                    &acc.ipv4,
                    if clustered { &[] } else { &nameservers },
                ),
                replica: None,
            },
            opts,
        )?;
    }
    live::clear_moved(store, &acc.id)?;
    live::open_copy(store, &acc.id)?;
    Ok(json!({ "_accountId": acc.id }))
}

/// `standby.close`: the copy is closed again and its zones are what they were before the switch.
pub(crate) fn close(store: &StateStore, params: &Value, opts: &MutationOptions) -> Result<Value> {
    let (mut copy, acc) = held(store, params)?;
    let host = params["primary"].as_str().unwrap_or_default();
    live::hold_copy(store, &acc.id)?;
    live::write_moved(store, &acc.id, Some(&copy.ipv4), host)?;
    for zone in &copy.zones {
        let ours = store
            .get_zone(&zone.name)?
            .is_some_and(|z| z.account_id.as_deref() == Some(acc.id.as_str()));
        if !ours {
            continue;
        }
        match copy.kept_zones.iter().find(|z| z.name == zone.name) {
            Some(kept) => store.upsert_zone(kept, opts).map(|_| ())?,
            None => store.delete_zone(&zone.name, opts)?,
        }
    }
    copy.kept_zones = Vec::new();
    save_copy(store, &copy)?;
    Ok(json!({ "_accountId": acc.id }))
}

fn held(store: &StateStore, params: &Value) -> Result<(Copy, StoredAccount)> {
    let missing = || {
        nodes::refuse(
            ErrorCode::PreconditionFailed,
            "there is no copy of this account here",
            Some("copy_missing"),
        )
    };
    let copy =
        read_copy(store, params["username"].as_str().unwrap_or_default())?.ok_or_else(missing)?;
    let acc = account_of(store, &copy)?.ok_or_else(missing)?;
    Ok((copy, acc))
}

fn account_of(store: &StateStore, copy: &Copy) -> Result<Option<StoredAccount>> {
    match &copy.account_id {
        Some(id) => store.get_account_by_id(id),
        None => Ok(None),
    }
}

/// The records of `zone` with address `to` where the primary's `from` was. `nameservers`, when
/// any, replace the ones at the top of the zone.
fn records_here(zone: &Zone, from: &str, to: &str, nameservers: &[String]) -> Vec<DnsRecord> {
    let record = |r: &Record| DnsRecord {
        id: uuid::Uuid::new_v4().to_string(),
        zone: zone.name.clone(),
        name: r.name.clone(),
        r#type: r.r#type,
        ttl: r.ttl,
        content: r.content.clone(),
        priority: r.priority,
    };
    let replaced = |r: &&Record| !(r.r#type == DnsRecordType::Ns && r.name == "@");
    let mut records: Vec<DnsRecord> = if nameservers.is_empty() {
        zone.records.iter().map(record).collect()
    } else {
        zone.records.iter().filter(replaced).map(record).collect()
    };
    records.extend(nameservers.iter().map(|ns| {
        record(&Record {
            name: "@".to_owned(),
            r#type: DnsRecordType::Ns,
            ttl: 86_400,
            content: format!("{}.", ns.trim_end_matches('.')),
            priority: None,
        })
    }));
    live::moved_zone_records(&records, from, to)
}

// ---- The primary -------------------------------------------------------------------------------

struct Run<'a> {
    state: &'a AppState,
    caller: &'a CallerContext,
    node: Value,
    src: Source,
}

/// The primary as a transfer source, under the permission it gave this server.
fn source(state: &AppState, node: &Value) -> Api<Source> {
    let id = node["id"].as_str().unwrap_or_default();
    let auth = crate::migration_grants::session_auth(&state.store, id).map_err(api)?;
    let token = auth["tokenId"].as_str().unwrap_or_default();
    let sealed = crate::transfer_sessions::sealed_token(&state.store, token)
        .map_err(api)?
        .ok_or_else(|| failed("the stored source credential no longer exists"))?;
    Ok(Source {
        url: auth["url"].as_str().unwrap_or_default().to_owned(),
        token: crate::session::unseal_transfer_token(&sealed, state.server_secret())?,
        tls: auth["tlsFingerprint"].as_str().map(str::to_owned),
        hostname: node["hostname"].as_str().unwrap_or_default().to_owned(),
    })
}

impl Run<'_> {
    fn host(&self) -> &str {
        self.node["hostname"].as_str().unwrap_or_default()
    }

    async fn inventory(&self) -> Api<Value> {
        let call = json!({
            "url": self.src.url, "token": self.src.token, "tlsFingerprint": self.src.tls,
            "method": "GET", "path": "/api/transfers/source/inventory",
        });
        let reply = self
            .state
            .forward_agent_json(
                Some(self.caller),
                Method::POST,
                "/transfers/source-call",
                Some(call),
            )
            .await?;
        crate::transfer_sessions::read_inventory_reply(&reply).map_err(api)
    }

    /// A package of the account as it is now, or of what changed since `base`.
    async fn package(&self, username: &str, base: Option<&str>) -> Api<Value> {
        let mut request = json!({ "live": true });
        if let Some(base) = base {
            request["base"] = json!(base);
        }
        let mut started = None;
        let made = runs::package_on_source(
            self.state,
            self.caller,
            &self.src,
            username,
            Some(&request),
            &mut started,
        )
        .await;
        if let (Err(_), Some(id)) = (&made, &started) {
            self.discard(username, id).await;
        }
        made
    }

    /// Removes a package from the primary. One it no longer has is gone already.
    async fn discard(&self, username: &str, package: &str) {
        let path = runs::package_path(username, Some(package));
        let _ = runs::source_call(self.state, self.caller, &self.src, "DELETE", &path, None).await;
    }

    /// The archive is here: the primary keeps only the list the next package follows.
    async fn drop_archive(&self, username: &str, package: &str) {
        let path = runs::package_path(username, Some(package));
        let path = format!("{path}/{}", runs::ARTIFACTS[0]);
        let _ = runs::source_call(self.state, self.caller, &self.src, "DELETE", &path, None).await;
    }

    async fn fetch(&self, username: &str, manifest: &Value) -> Api<String> {
        let task = json!({
            "kind": "fetch", "username": username, "url": self.src.url, "token": self.src.token,
            "tlsFingerprint": self.src.tls, "source": username, "package": manifest["package"],
            "artifacts": manifest["artifacts"],
        });
        let (id, _) = runs::host_task(self.state, self.caller, task).await?;
        Ok(id)
    }

    /// Brings a fetched package into the account; the host removes the fetched files.
    async fn restore(
        &self,
        acc: &StoredAccount,
        manifest: &Value,
        fetched: &str,
        changes: bool,
    ) -> Api<Value> {
        let databases: Vec<Value> = ["databases", "postgresqlDatabases"]
            .iter()
            .flat_map(|engine| manifest["bundle"][*engine].as_array().into_iter().flatten())
            .map(|d| json!({ "source": d["name"], "target": d["name"] }))
            .collect();
        let mut task = json!({
            "kind": "restore", "username": acc.username, "fetch": fetched, "databases": databases,
        });
        if changes {
            task["incremental"] = json!(true);
        }
        let (_, restored) = runs::host_task(self.state, self.caller, task).await?;
        runs::bind_carried(self.state, self.caller, &acc.id, &restored).await?;
        // The copy keeps them running, so its pages can be checked before a switch needs them.
        let bundle = &manifest["bundle"];
        for (service, why) in
            runs::start_caches(self.state, self.caller, &acc.username, bundle).await
        {
            tracing::warn!(
                username = acc.username,
                service,
                "no cache in the copy: {why}"
            );
        }
        Ok(restored)
    }

    /// The owner signs in here with the password the primary has now.
    async fn follow_login(&self, acc: &StoredAccount, manifest: &Value) -> Api<()> {
        let db = self.state.require_db()?;
        let (id, login) = (
            acc.id.clone(),
            manifest["bundle"]["account"]["login"].clone(),
        );
        tokio::task::spawn_blocking(move || {
            let here = principals::find_principal_by_account_id(&db, &id)?
                .map(|owner| json!({ "passwordHash": owner.password_hash }));
            runs::follow_password(&db, &id, &here.unwrap_or_default(), &login)
        })
        .await
        .map_err(|_| failed("the account's panel login was not saved"))?
        .map_err(api)
    }
}

/// Removes a copy that never served, without the events an administrator hooked to accounts.
async fn remove_copy(state: &AppState, caller: &CallerContext, acc: &StoredAccount) -> Api<()> {
    let made = json!({ "standby": true });
    crate::routes::xwhm::take_back_account(state, caller, &Account::from(acc), made)
        .await
        .map(|_| ())
}

/// Brings the copy of one account up to date, or makes it.
async fn sync_account(run: &Run<'_>, username: &str) -> Api<Copy> {
    let store = &run.state.store;
    let mut copy = read_copy(store, username)
        .map_err(api)?
        .unwrap_or_else(|| Copy::new(username));
    if copy.stage != Stage::Following {
        return Ok(copy);
    }
    let here = store.get_account(username).map_err(api)?;
    if here
        .as_ref()
        .is_some_and(|a| copy.account_id.as_deref() != Some(a.id.as_str()))
    {
        return Err(refuse(
            ErrorCode::Conflict,
            "this server has its own account of this name",
            "account_here",
        ));
    }
    let old = copy.base.clone();
    let mut read_at = now_iso_utc();
    let mut changes = None;
    if let (Some(base), Some(acc)) = (&old, &here) {
        match run.package(username, Some(base)).await {
            Ok(m) if copy.digest.as_deref() == Some(digest_of(&m["bundle"]).as_str()) => {
                changes = Some((m, acc.clone()));
            }
            // The set-up changed: the whole account is copied again.
            Ok(m) => {
                let id = m["package"].as_str().unwrap_or_default();
                run.discard(username, id).await;
            }
            // The primary may have lost what the changes are counted from. One that does not
            // answer fails the whole package below as well.
            Err(e) => tracing::info!(username, "the copy is made anew: {}", e.message),
        }
    }
    let manifest = match &changes {
        Some((m, _)) => m.clone(),
        None => {
            read_at = now_iso_utc();
            run.package(username, None).await?
        }
    };
    let package = manifest["package"].as_str().unwrap_or_default().to_owned();
    let bundle = &manifest["bundle"];
    let brought: Api<()> = async {
        let zones = zones_of(bundle).map_err(api)?;
        let fetched = run.fetch(username, &manifest).await?;
        // From here until the package is in, the copy is neither the old one nor the new one.
        copy.base = None;
        save_copy(store, &copy).map_err(api)?;
        let acc = match changes.take() {
            Some((_, acc)) => {
                run.restore(&acc, &manifest, &fetched, true).await?;
                acc
            }
            None => {
                if let Some(old) = &here {
                    remove_copy(run.state, run.caller, old).await?;
                }
                let imported = run
                    .state
                    .store_mutate(
                        run.caller,
                        "transfers.accounts.import",
                        json!({
                            "source": username, "target": username, "plan": bundle["plan"]["name"],
                            "createPlan": true, "dedicatedIpv4": false, "droppedDomains": [],
                            "live": true, "standby": run.host(), "bundle": bundle,
                        }),
                    )
                    .await;
                // A refused apply may leave the saved account behind: the next round removes it.
                let made = store.get_account(username).map_err(api)?;
                copy.account_id = made.as_ref().map(|a| a.id.clone());
                save_copy(store, &copy).map_err(api)?;
                let imported = imported?;
                let acc = made.ok_or_else(|| failed("the copied account could not be read"))?;
                copy.tasks = imported["result"]["cronWaiting"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|t| {
                        let id = |key: &str| t[key].as_str().map(str::to_owned);
                        Some((id("id")?, id("source")?))
                    })
                    .collect();
                let restored = run.restore(&acc, &manifest, &fetched, false).await?;
                let source = Some(run.host());
                let checks = crate::transfer_verify::SourcePages::default()
                    .verify(
                        run.state,
                        run.caller,
                        &acc,
                        &imported["result"],
                        &restored,
                        bundle,
                        source,
                    )
                    .await;
                let open = checks["checks"].as_array().into_iter().flatten();
                copy.differs = Some(
                    open.filter(|c| c["state"] != "passed")
                        .filter_map(|c| c["detail"].as_str().map(str::to_owned))
                        .collect(),
                );
                acc
            }
        };
        run.follow_login(&acc, &manifest).await?;
        copy.digest = Some(digest_of(bundle));
        copy.zones = zones;
        bundle["account"]["ipv4"]
            .as_str()
            .unwrap_or_default()
            .clone_into(&mut copy.ipv4);
        copy.suspended = bundle["account"]["suspended"] == true;
        copy.two_factor = bundle["account"]["login"]["twoFactor"] == true;
        let left = &bundle["account"]["leftBehind"];
        copy.left_behind = serde_json::from_value(left.clone()).unwrap_or_default();
        copy.synced_at = Some(read_at);
        copy.base = Some(package.clone());
        copy.error = None;
        save_copy(store, &copy).map_err(api)
    }
    .await;
    if let Err(e) = brought {
        run.discard(username, &package).await;
        return Err(e);
    }
    run.drop_archive(username, &package).await;
    if let Some(old) = old {
        run.discard(username, &old).await;
    }
    Ok(copy)
}

// ---- Switching over ----------------------------------------------------------------------------

async fn primary_answers(state: &AppState, node: &Value) -> bool {
    nodes::call_node(state, node, "GET", "/api/server/nodes/peer/identity", None)
        .await
        .is_ok()
}

/// Asks the primary to close the account and to send its visitors here. Asking again finishes what
/// an earlier request began.
async fn fence(state: &AppState, node: &Value, copy: &mut Copy) -> Api<()> {
    let store = &state.store;
    let Some(acc) = account_of(store, copy).map_err(api)? else {
        return Err(failed("there is no copy of this account here"));
    };
    let ask = async |step: &str, body: Value| {
        let path = format!("/api/server/nodes/peer/live/{}/{step}", copy.username);
        nodes::call_node(state, node, "POST", &path, Some(body)).await
    };
    let done = match ask("freeze", json!({ "session": copy.session })).await {
        Ok(_) => {
            let to = json!({ "session": copy.session, "ipv4": acc.ipv4 });
            let cut = ask("cutover", to).await?;
            cut["cutover"] == true
        }
        // An account the primary suspended or removed since serves nothing there.
        Err(e) => match nodes::reason_of(&e).as_str() {
            "account_not_active" | "account_not_found" => true,
            _ => return Err(e),
        },
    };
    if !done {
        return Err(failed("the primary server did not confirm the switch"));
    }
    copy.fence = false;
    save_copy(store, copy).map_err(api)
}

/// The primary closes the account and gives what changed since the last round.
async fn last_changes(run: &Run<'_>, copy: &mut Copy, session: &str) -> Api<Value> {
    let store = &run.state.store;
    let body = json!({ "session": session });
    let closed = live::step(run.state, &run.node, &copy.username, "freeze", body).await?;
    let base = copy.base.clone();
    let manifest = run.package(&copy.username, base.as_deref()).await?;
    let package = manifest["package"].as_str().unwrap_or_default().to_owned();
    let brought: Api<()> = async {
        if copy.digest.as_deref() != Some(digest_of(&manifest["bundle"]).as_str()) {
            return Err(failed(
                "the account changed on the primary server during the switch; start the switch again",
            ));
        }
        let acc = account_of(store, copy)
            .map_err(api)?
            .ok_or_else(|| failed("there is no copy of this account here"))?;
        let zones = zones_of(&manifest["bundle"]).map_err(api)?;
        let fetched = run.fetch(&copy.username, &manifest).await?;
        copy.base = None;
        save_copy(store, copy).map_err(api)?;
        run.restore(&acc, &manifest, &fetched, true).await?;
        run.follow_login(&acc, &manifest).await?;
        copy.zones = zones;
        copy.synced_at = Some(now_iso_utc());
        copy.base = Some(package.clone());
        save_copy(store, copy).map_err(api)
    }
    .await;
    if let Err(e) = brought {
        run.discard(&copy.username, &package).await;
        return Err(e);
    }
    run.drop_archive(&copy.username, &package).await;
    if let Some(old) = base {
        run.discard(&copy.username, &old).await;
    }
    Ok(closed["tasksRan"].clone())
}

/// Serves one account here. `run` is given when the primary answers: the account is then closed
/// there first, and goes on there when anything fails before it is open here.
async fn switch_account(
    state: &AppState,
    caller: &CallerContext,
    node: &Value,
    run: Option<&Run<'_>>,
    username: &str,
) -> Api<()> {
    let store = &state.store;
    let mut copy = match run {
        Some(run) => sync_account(run, username).await?,
        None => read_copy(store, username)
            .map_err(api)?
            .ok_or_else(|| failed("there is no copy of this account here"))?,
    };
    if copy.stage != Stage::Following {
        return Ok(());
    }
    let acc = account_of(store, &copy)
        .map_err(api)?
        .filter(|_| copy.whole())
        .ok_or_else(|| {
            refuse(
                ErrorCode::PreconditionFailed,
                "there is no whole copy of this account here",
                "copy_missing",
            )
        })?;
    let session = uuid::Uuid::new_v4().to_string();
    copy.session = Some(session.clone());
    save_copy(store, &copy).map_err(api)?;
    // A suspended account serves nothing on the primary, so nothing is closed there.
    let closing = run.filter(|_| !copy.suspended);
    let mut ran = Value::Null;
    if let Some(run) = closing {
        match last_changes(run, &mut copy, &session).await {
            Ok(times) => ran = times,
            Err(e) => {
                live::take_back(state, node, username, &session).await;
                return Err(e);
            }
        }
    }
    let named = json!({ "accountId": acc.id, "username": username, "primary": node["hostname"] });
    if let Err(e) = state
        .store_mutate(caller, "standby.open", named.clone())
        .await
    {
        if let Err(e) = state.store_mutate(caller, "standby.close", named).await {
            tracing::warn!(username, "the copy was not closed again: {}", e.message);
        }
        if closing.is_some() {
            live::take_back(state, node, username, &session).await;
        }
        return Err(e);
    }
    // This server has the account from here on: nothing below hands it back.
    copy = read_copy(store, username).map_err(api)?.unwrap_or(copy);
    copy.stage = Stage::Switched;
    copy.switched_at = Some(now_iso_utc());
    copy.fence = !copy.suspended;
    save_copy(store, &copy).map_err(api)?;
    let since = copy.switched_at.clone();
    change_setup(store, |s| s.switched_at = s.switched_at.take().or(since)).map_err(api)?;
    if copy.suspended {
        let body = json!({ "reason": "suspended at the source server" });
        let suspend = json!({ "caller": caller, "accountId": acc.id, "body": body, "moved": true });
        state
            .store_mutate(caller, "accounts.suspend", suspend)
            .await?;
    } else if !copy.tasks.is_empty() {
        if ran.is_object() {
            let pairs = copy.tasks.iter().map(|(h, s)| (s.as_str(), h.as_str()));
            let times = live::times_there(&ran, pairs);
            live::save_task_times(state, caller, &acc.username, times).await?;
        }
        switch_tasks(state, caller, &acc.id, &copy, true).await?;
    }
    if closing.is_some()
        && let Err(e) = fence(state, node, &mut copy).await
    {
        // The minute's tick goes on asking.
        tracing::warn!(
            username,
            "the primary did not confirm the switch: {}",
            e.message
        );
    }
    Ok(())
}

async fn switch_tasks(
    state: &AppState,
    caller: &CallerContext,
    account: &str,
    copy: &Copy,
    enabled: bool,
) -> Api<()> {
    let ids: Vec<&String> = copy.tasks.iter().map(|(here, _)| here).collect();
    if ids.is_empty() {
        return Ok(());
    }
    let named = json!({ "accountId": account, "jobs": ids, "enabled": enabled });
    state
        .store_mutate(caller, "transfers.accounts.tasks", named)
        .await
        .map(|_| ())
}

/// The primary serves the account again as it was at the switch. The copy is closed and keeps what
/// changed here.
async fn return_account(
    state: &AppState,
    caller: &CallerContext,
    node: &Value,
    username: &str,
) -> Api<()> {
    let store = &state.store;
    let Some(mut copy) = read_copy(store, username).map_err(api)? else {
        return Ok(());
    };
    if copy.stage != Stage::Switched {
        return Ok(());
    }
    if copy.fence {
        fence(state, node, &mut copy).await?;
    }
    let acc = account_of(store, &copy)
        .map_err(api)?
        .ok_or_else(|| failed("there is no copy of this account here"))?;
    if !copy.suspended && !copy.taken_back {
        switch_tasks(state, caller, &acc.id, &copy, false).await?;
        let ran = state
            .forward_agent_json(
                Some(caller),
                Method::GET,
                &format!("/host/accounts/{username}/task-times"),
                None,
            )
            .await;
        let mut release = json!({ "session": copy.session });
        if let Ok(ran) = ran {
            let pairs = copy.tasks.iter().map(|(h, s)| (h.as_str(), s.as_str()));
            release["tasksRan"] = live::times_there(&ran, pairs);
        }
        let before = std::mem::replace(&mut copy.asked_back, true);
        save_copy(store, &copy).map_err(api)?;
        if let Err(e) = live::give_back(state, node, username, release, before).await {
            // A primary that refused holds the account as it did. One whose answer did not come may have taken it.
            copy.asked_back = before || nodes::reason_of(&e) == "node_unreachable";
            save_copy(store, &copy).map_err(api)?;
            // The copy stays the account in use, and its tasks with it.
            switch_tasks(state, caller, &acc.id, &copy, true).await?;
            return Err(e);
        }
        // Until the copy is closed as well it stays a switched one, so the next return closes it.
        copy.asked_back = false;
        copy.taken_back = true;
        save_copy(store, &copy).map_err(api)?;
    }
    let named = json!({ "accountId": acc.id, "username": username, "primary": node["hostname"] });
    state.store_mutate(caller, "standby.close", named).await?;
    let mut copy = read_copy(store, username).map_err(api)?.unwrap_or(copy);
    copy.stage = Stage::Returned;
    copy.taken_back = false;
    save_copy(store, &copy).map_err(api)
}

/// Ends the copy of one account: one that never served goes, any other account stays.
async fn forget_copy(
    state: &AppState,
    caller: &CallerContext,
    run: Option<&Run<'_>>,
    username: &str,
) -> Api<()> {
    let store = &state.store;
    let Some(copy) = read_copy(store, username).map_err(api)? else {
        return Ok(());
    };
    if copy.stage == Stage::Following
        && let Some(acc) = account_of(store, &copy).map_err(api)?
    {
        remove_copy(state, caller, &acc).await?;
    }
    if let (Some(run), Some(base)) = (run, &copy.base) {
        run.discard(username, base).await;
    }
    let file = copy_file(username).map_err(api)?;
    store.server_settings().remove(&file).map_err(api)
}

// ---- The jobs ----------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Work {
    Sync,
    Switch,
    Return,
    Stop,
}

impl Work {
    fn kind(self) -> &'static str {
        match self {
            Self::Sync => "standby.sync",
            Self::Switch => "standby.switch",
            Self::Return => "standby.return",
            Self::Stop => "standby.stop",
        }
    }

    fn summary(self) -> &'static str {
        match self {
            Self::Sync => "Copy the accounts of {server} to this standby server",
            Self::Switch => "Switch the accounts of {server} over to this server",
            Self::Return => "Return the accounts to {server}",
            Self::Stop => "Stop following {server}",
        }
    }

    fn done(self) -> &'static str {
        match self {
            Self::Sync => "server.standby.synced",
            Self::Switch => "server.standby.switched",
            Self::Return => "server.standby.returned",
            Self::Stop => "server.standby.stopped",
        }
    }
}

/// Starts `work` in the background and answers its job. One run at a time builds accounts here.
fn begin(state: &AppState, caller: &CallerContext, setup: &Setup, work: Work) -> Api<Value> {
    let db = state.require_db()?;
    let node = nodes::node(&state.store, &setup.node).map_err(api)?;
    if !runs::set_running(SLOT, true) {
        return Err(refuse(
            ErrorCode::Conflict,
            "another transfer is running; wait for it to finish",
            "transfer_running",
        ));
    }
    STOP.store(false, Ordering::Relaxed);
    let id = uuid::Uuid::new_v4().to_string();
    let summary = StoredMessage::new(work.summary(), json!({ "server": node["hostname"] }));
    let tracker = Tracker::new(&[], OffsetDateTime::now_utc());
    let opened = jobs::enqueue_durable_job(
        &db,
        &jobs::EnqueueDurableJobInput {
            id: Some(id.clone()),
            kind: work.kind().to_owned(),
            actor: caller.username().to_owned(),
            summary: Some(summary.render(Locale::En)),
            detail: BTreeMap::from([
                (jobs::SUMMARY_MESSAGE_KEY.to_owned(), json!(summary)),
                ("meter".to_owned(), json!(tracker.progress())),
                ("progress".to_owned(), json!(0)),
                ("cancellable".to_owned(), json!(true)),
                ("cancelRequested".to_owned(), json!(false)),
            ]),
            max_attempts: Some(1),
            ..Default::default()
        },
    )
    .and_then(|_| jobs::update_job_progress(&db, &id, 0, None).map(|_| ()))
    .and_then(|()| change_setup(&state.store, |s| s.job = Some(id.clone())));
    if let Err(e) = opened {
        runs::set_running(SLOT, false);
        return Err(api(e));
    }
    let (state, caller, setup, job) = (state.clone(), caller.clone(), setup.clone(), id.clone());
    tokio::spawn(async move {
        let mut meter = Meter {
            state: &state,
            job: &job,
            tracker,
        };
        let ended = perform(&state, &caller, &setup, &node, work, &mut meter).await;
        runs::set_running(SLOT, false);
        settle(&state, &caller, &node, work, meter, ended).await;
    });
    Ok(json!({ "job": { "id": id } }))
}

struct Meter<'a> {
    state: &'a AppState,
    job: &'a str,
    tracker: Tracker,
}

impl Meter<'_> {
    fn at(&mut self, done: usize, total: usize, item: Option<&str>) {
        let now = OffsetDateTime::now_utc();
        self.tracker.item(item, now);
        self.tracker
            .units(done as u64, Some(total as u64), "accounts", now);
        let Some(db) = self.state.db.as_deref() else {
            return;
        };
        let saved = jobs::get_job(db, self.job).and_then(|row| {
            let Some(row) = row else { return Ok(()) };
            let percent = self.tracker.progress().percent.unwrap_or(0).min(99);
            let mut detail = row.detail;
            detail.insert("meter".to_owned(), json!(self.tracker.progress()));
            detail.insert("progress".to_owned(), json!(percent));
            jobs::update_job_progress(db, self.job, i64::from(percent), None)?;
            jobs::update_job_detail(db, self.job, &detail)
        });
        if let Err(e) = saved {
            tracing::warn!(
                job = self.job,
                "the job's progress was not saved: {}",
                e.message
            );
        }
    }
}

#[derive(Debug, Default)]
struct Ended {
    accounts: usize,
    /// The accounts left out, with the reason of each.
    failed: BTreeMap<String, String>,
    stopped: bool,
    /// The members of the DNS cluster that did not take the zones.
    members: Vec<String>,
}

async fn perform(
    state: &AppState,
    caller: &CallerContext,
    setup: &Setup,
    node: &Value,
    work: Work,
    meter: &mut Meter<'_>,
) -> Api<Ended> {
    let store = &state.store;
    let answers = work != Work::Return && primary_answers(state, node).await;
    let run = match (work, answers) {
        (Work::Sync, _) | (Work::Switch | Work::Stop, true) => match source(state, node) {
            Ok(src) => Some(Run {
                state,
                caller,
                node: node.clone(),
                src,
            }),
            Err(_) if work == Work::Stop => None,
            Err(e) => return Err(e),
        },
        _ => None,
    };
    let copies = read_copies(store).map_err(api)?;
    let names: Vec<String> = match (work, &run) {
        (Work::Sync, Some(run)) => {
            let here: BTreeSet<&str> = copies.iter().map(|c| c.username.as_str()).collect();
            let (wanted, gone) = to_copy(&run.inventory().await?, setup.accounts.as_ref(), &here);
            let versions = wanted.iter().flat_map(|(_, php)| php.iter().cloned());
            for left in
                runs::install_php_versions(state, caller, &versions.collect(), &Value::Null, None)
                    .await
            {
                tracing::info!("standby: {}", left.line);
            }
            change_setup(store, |s| s.gone = gone).map_err(api)?;
            wanted.into_iter().map(|(name, _)| name).collect()
        }
        _ => copies.iter().map(|c| c.username.clone()).collect(),
    };
    let mut ended = Ended {
        accounts: names.len(),
        ..Ended::default()
    };
    for (n, name) in names.iter().enumerate() {
        if STOP.load(Ordering::Relaxed) {
            ended.stopped = true;
            break;
        }
        meter.at(n, names.len(), Some(name));
        let outcome = match (work, &run) {
            (Work::Sync, Some(run)) => sync_account(run, name).await.map(|_| ()),
            (Work::Switch, run) => switch_account(state, caller, node, run.as_ref(), name).await,
            (Work::Return, _) => return_account(state, caller, node, name).await,
            (_, run) => forget_copy(state, caller, run.as_ref(), name).await,
        };
        if let Err(e) = outcome {
            let why: String = e.message.chars().take(300).collect();
            if let Ok(Some(mut copy)) = read_copy(store, name) {
                copy.error = Some(why.clone());
                save_copy(store, &copy).map_err(api)?;
            } else if work == Work::Sync {
                let mut copy = Copy::new(name);
                copy.error = Some(why.clone());
                save_copy(store, &copy).map_err(api)?;
            }
            ended.failed.insert(name.clone(), why);
        }
    }
    meter.at(names.len() - ended.failed.len(), names.len(), None);
    if work == Work::Switch {
        let zones: Vec<String> = read_copies(store)
            .map_err(api)?
            .into_iter()
            .filter(|c| c.stage == Stage::Switched)
            .flat_map(|c| c.zones)
            .map(|z| z.name)
            .collect();
        if !zones.is_empty() {
            ended.members = crate::routes::xwhm::take_over_zones(state, caller, &zones).await;
        }
    }
    if work == Work::Return
        && !read_copies(store)
            .map_err(api)?
            .iter()
            .any(|c| c.stage == Stage::Switched)
    {
        change_setup(store, |s| s.switched_at = None).map_err(api)?;
    }
    if work == Work::Stop && ended.failed.is_empty() && !ended.stopped {
        store.server_settings().remove(SETUP).map_err(api)?;
    }
    Ok(ended)
}

/// The accounts a round copies with the PHP versions they use, and the copies whose account the
/// primary no longer has.
fn to_copy(
    inventory: &Value,
    chosen: Option<&BTreeSet<String>>,
    here: &BTreeSet<&str>,
) -> (Vec<(String, Vec<String>)>, BTreeSet<String>) {
    let there: Vec<(String, Vec<String>)> = inventory["accounts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| {
            let name = a["username"].as_str()?;
            xpanel_core::validation::validate_username(name).ok()?;
            let php = serde_json::from_value(a["phpVersions"].clone()).unwrap_or_default();
            Some((name.to_owned(), php))
        })
        .collect();
    let gone = here
        .iter()
        .filter(|h| !there.iter().any(|(name, _)| name == *h))
        .map(|h| (*h).to_owned())
        .collect();
    let wanted = there
        .into_iter()
        .filter(|(name, _)| chosen.is_none_or(|c| c.contains(name)))
        .collect();
    (wanted, gone)
}

async fn settle(
    state: &AppState,
    caller: &CallerContext,
    node: &Value,
    work: Work,
    meter: Meter<'_>,
    ended: Api<Ended>,
) {
    let (outcome, error, detail) = match &ended {
        Err(e) => (Outcome::Failed, Some(e.message.clone()), json!({})),
        Ok(e) if !e.failed.is_empty() => (
            Outcome::Failed,
            Some(format!(
                "{} of {} accounts were left out; each one names why",
                e.failed.len(),
                e.accounts
            )),
            json!({ "accounts": e.failed }),
        ),
        Ok(e) if !e.members.is_empty() => (
            Outcome::Failed,
            Some(format!(
                "the accounts are served here, but these DNS cluster members did not take the zones: {}",
                e.members.join(", ")
            )),
            json!({ "members": e.members }),
        ),
        Ok(e) if e.stopped => (Outcome::Cancelled, None, json!({})),
        Ok(_) => (Outcome::Succeeded, None, json!({})),
    };
    let saved = change_setup(&state.store, |s| {
        s.last_error.clone_from(&error);
        if work == Work::Sync {
            s.last_run_at = Some(now_iso_utc());
        }
    });
    if let Err(e) = saved {
        tracing::warn!("the end of the standby run was not saved: {}", e.message);
    }
    let accounts = ended.as_ref().map_or(0, |e| e.accounts - e.failed.len());
    nodes::audit(
        state,
        Some(caller),
        work.done(),
        nodes::host_of(node),
        json!({ "accounts": accounts, "error": error }),
        error.is_none(),
    )
    .await;
    if let Some(db) = state.db.as_deref() {
        let mut extra = vec![("result", json!({ "accounts": accounts }))];
        if let Some(message) = &error {
            extra.push((
                "failure",
                json!({ "code": ErrorCode::PreconditionFailed, "message": message, "detail": detail }),
            ));
        }
        let last = Some(meter.tracker.progress().clone());
        if let Err(e) = runs::end_job(db, meter.job, last, outcome, error.as_deref(), &extra) {
            tracing::warn!(
                job = meter.job,
                "the standby job was not ended: {}",
                e.message
            );
        }
    }
    state.publish_state_change(caller, work.kind(), &[]);
}

/// A stop of job `id`: `false` when it is none of ours, else it ends after its current account.
pub(crate) fn stop_job(state: &AppState, id: &str) -> Api<bool> {
    let Some(db) = state.db.as_deref() else {
        return Ok(false);
    };
    let row = jobs::get_job(db, id).map_err(api)?;
    let Some(mut row) = row.filter(|r| r.kind.starts_with(JOB_KINDS)) else {
        return Ok(false);
    };
    if !matches!(row.status, JobStatus::Queued | JobStatus::Running) {
        return Err(api(XpanelError::new(
            ErrorCode::Conflict,
            "only a running job can be stopped",
        )));
    }
    STOP.store(true, Ordering::Relaxed);
    row.detail.insert("cancelRequested".to_owned(), json!(true));
    jobs::update_job_detail(db, id, &row.detail).map_err(api)?;
    Ok(true)
}

/// Ends the jobs a restart cut off. A copy that was being written has no `base`, so the next round
/// makes it anew; a switch that had opened an account goes on being told to the primary.
fn settle_interrupted(state: &AppState) {
    let Some(db) = state.db.as_deref() else {
        return;
    };
    let running = jobs::JobQuery {
        status: Some(JobStatus::Running),
        kind_prefix: Some(JOB_KINDS.to_owned()),
        limit: Some(500),
        ..jobs::JobQuery::default()
    };
    let why = "the panel restarted during this run; start it again";
    let extra = [("failureClass", json!("unknown_outcome"))];
    for row in jobs::list_jobs(db, &running).unwrap_or_default() {
        if let Err(e) = runs::end_job(db, &row.id, None, Outcome::Failed, Some(why), &extra) {
            tracing::warn!(job = %row.id, "an interrupted standby job was not settled: {}", e.message);
        }
    }
}

// ---- The minute's tick -------------------------------------------------------------------------

/// When the next round is due; `None` when none is.
fn next_run(setup: &Setup) -> Option<i64> {
    if !setup.enabled || setup.switched_at.is_some() {
        return None;
    }
    let last = setup.last_run_at.as_deref().and_then(parse_iso_ms);
    Some(last.map_or(0, |at| at + i64::from(setup.every_hours) * 3_600_000))
}

pub(crate) fn spawn(state: AppState, mut shutdown: tokio::sync::watch::Receiver<bool>) {
    settle_interrupted(&state);
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + TICK, TICK);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = ticker.tick() => {}
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        return;
                    }
                    continue;
                }
            }
            crate::LISTENER_ENTRY_POINT
                .scope(xpanel_core::EntryPoint::Xwhm, tick(&state))
                .await;
        }
    });
}

async fn tick(state: &AppState) {
    let store = &state.store;
    let setup = match read_setup(store) {
        Ok(Some(setup)) => setup,
        Ok(None) => return,
        Err(e) => {
            tracing::warn!("the standby set-up was not read: {}", e.message);
            return;
        }
    };
    if runs::is_running(SLOT) {
        return;
    }
    if setup.switched_at.is_some() {
        close_primary(state, &setup).await;
    } else if next_run(&setup).is_some_and(|at| at <= now_ms()) {
        let Some(caller) = crate::token_access::root_caller(state, &setup.by).await else {
            tracing::warn!("the root who set the standby server up cannot run its rounds");
            return;
        };
        if let Err(e) = begin(state, &caller, &setup, Work::Sync) {
            tracing::info!("the standby round waits: {}", e.message);
        }
    }
}

/// A primary that came back after the switch closes the accounts served here.
async fn close_primary(state: &AppState, setup: &Setup) {
    let store = &state.store;
    let open = read_copies(store).unwrap_or_default();
    let mut open = open
        .into_iter()
        .filter(|c| c.stage == Stage::Switched && c.fence)
        .peekable();
    if open.peek().is_none() {
        return;
    }
    let Ok(node) = nodes::node(store, &setup.node) else {
        return;
    };
    for mut copy in open {
        if let Err(e) = fence(state, &node, &mut copy).await {
            if nodes::reason_of(&e) == "node_unreachable" {
                return;
            }
            tracing::warn!(username = %copy.username, "the primary did not close the account: {}", e.message);
        }
    }
}

// ---- The routes --------------------------------------------------------------------------------

/// `GET /api/server/standby`.
pub(crate) fn view(state: &AppState) -> Api<Value> {
    let store = &state.store;
    let setup = read_setup(store).map_err(api)?;
    let granted = crate::migration_grants::received_view(store).map_err(api)?;
    let linked: Vec<Value> = nodes::nodes(store)
        .map_err(api)?
        .iter()
        .map(|n| {
            let id = n["id"].as_str().unwrap_or_default();
            json!({ "id": id, "hostname": n["hostname"], "grantExpiresAt": granted.get(id).map(|g| &g["expiresAt"]) })
        })
        .collect();
    let copies: Vec<Value> = read_copies(store)
        .map_err(api)?
        .iter()
        .map(|c| {
            json!({
                "username": c.username, "accountId": c.account_id, "stage": c.stage, "whole": c.whole(),
                "suspended": c.suspended, "syncedAt": c.synced_at, "differs": c.differs, "error": c.error,
                "switchedAt": c.switched_at, "primaryOpen": c.stage == Stage::Switched && c.fence,
                "zones": c.zones.len(),
                "gone": setup.as_ref().is_some_and(|s| s.gone.contains(&c.username)),
            })
        })
        .collect();
    let next = setup.as_ref().and_then(next_run);
    Ok(json!({
        "setup": setup.as_ref().map(|s| json!({
            "node": s.node,
            "hostname": linked.iter().find(|n| n["id"] == s.node.as_str()).map(|n| &n["hostname"]),
            "enabled": s.enabled, "everyHours": s.every_hours, "accounts": s.accounts,
            "lastRunAt": s.last_run_at, "lastError": s.last_error, "switchedAt": s.switched_at,
            "nextRunAt": next.map(|at| format_ms_iso(at.max(now_ms()))),
            "job": s.job, "running": runs::is_running(SLOT),
        })),
        "copies": copies,
        "nodes": linked,
    }))
}

fn person(caller: &CallerContext) -> Api<()> {
    if caller.is_root() && caller.in_person() {
        return Ok(());
    }
    Err(ApiError::unchanged(
        ErrorCode::Forbidden,
        "a direct root session is required",
    ))
}

fn must_setup(store: &StateStore) -> Api<Setup> {
    read_setup(store).map_err(api)?.ok_or_else(|| {
        refuse(
            ErrorCode::NotFound,
            "this server follows no other server",
            "standby_missing",
        )
    })
}

/// `PUT /api/server/standby`: the server to follow, how often, and which accounts.
pub(crate) async fn save(state: &AppState, caller: &CallerContext, body: &Value) -> Api<Value> {
    person(caller)?;
    nodes::exact(body, &["node", "enabled", "everyHours"], &["accounts"]).map_err(api)?;
    let store = &state.store;
    let invalid = |m: &str| api(XpanelError::new(ErrorCode::Validation, m));
    let node = nodes::node(store, body["node"].as_str().unwrap_or_default()).map_err(api)?;
    let enabled = body["enabled"]
        .as_bool()
        .ok_or_else(|| invalid("enabled must be true or false"))?;
    let every_hours = body["everyHours"]
        .as_u64()
        .and_then(|h| u32::try_from(h).ok())
        .filter(|h| (1..=MAX_HOURS).contains(h))
        .ok_or_else(|| invalid("everyHours is a number of hours from 1 to 168"))?;
    let accounts = serde_json::from_value::<Option<BTreeSet<String>>>(body["accounts"].clone())
        .ok()
        .filter(|a| {
            a.as_ref().is_none_or(|names| {
                !names.is_empty()
                    && names
                        .iter()
                        .all(|n| xpanel_core::validation::validate_username(n).is_ok())
            })
        })
        .ok_or_else(|| invalid("accounts is a list of usernames, or null for every account"))?;
    if enabled {
        source(state, &node)?;
    }
    let id = node["id"].as_str().unwrap_or_default().to_owned();
    {
        let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let before = read_setup(store).map_err(api)?;
        if before.as_ref().is_some_and(|b| b.node != id) {
            return Err(refuse(
                ErrorCode::Conflict,
                "this server follows another server; stop that first",
                "standby_exists",
            ));
        }
        let setup = Setup {
            node: id,
            enabled,
            every_hours,
            accounts,
            by: caller.username().to_owned(),
            ..before.unwrap_or(Setup {
                node: String::new(),
                enabled,
                every_hours,
                accounts: None,
                by: String::new(),
                last_run_at: None,
                last_error: None,
                job: None,
                gone: BTreeSet::new(),
                switched_at: None,
            })
        };
        store
            .server_settings()
            .write_json_with_mode(SETUP, &setup, 0o600)
            .map_err(api)?;
    }
    nodes::audit(
        state,
        Some(caller),
        "server.standby.saved",
        nodes::host_of(&node),
        json!({ "enabled": enabled, "everyHours": every_hours }),
        true,
    )
    .await;
    state.publish_state_change(caller, "standby.save", &[]);
    view(state)
}

/// `POST /api/server/standby/sync`: a round now.
pub(crate) fn sync(state: &AppState, caller: &CallerContext) -> Api<Value> {
    person(caller)?;
    let setup = must_setup(&state.store)?;
    if setup.switched_at.is_some() {
        return Err(refuse(
            ErrorCode::Conflict,
            "the accounts are served here now; there is nothing to copy",
            "standby_switched",
        ));
    }
    begin(state, caller, &setup, Work::Sync)
}

/// `DELETE /api/server/standby`: removes the copies that never served and ends the set-up. The
/// accounts served here stay, and this server stops telling the primary to close them.
pub(crate) fn stop(state: &AppState, caller: &CallerContext) -> Api<Value> {
    person(caller)?;
    let setup = must_setup(&state.store)?;
    begin(state, caller, &setup, Work::Stop)
}

fn digest(plan: &Value) -> String {
    hex::encode(Sha256::digest(plan.to_string().as_bytes()))
}

/// `GET /api/server/standby/switch`: what a switch would do now, observed and not changed.
pub(crate) async fn switch_plan(state: &AppState) -> Api<Value> {
    let store = &state.store;
    let setup = must_setup(store)?;
    let node = nodes::node(store, &setup.node).map_err(api)?;
    let answers = primary_answers(state, &node).await;
    let copies: Vec<Copy> = read_copies(store)
        .map_err(api)?
        .into_iter()
        .filter(|c| c.stage == Stage::Following)
        .collect();
    let (ours, members) = addresses(store)?;
    let places = places(&copies, &ours).await;
    let now = now_ms();
    let mut bound = Vec::new();
    let accounts: Vec<Value> = copies
        .iter()
        .map(|c| {
            bound.push(json!([c.username, c.whole(), c.synced_at]));
            let behind = c
                .synced_at
                .as_deref()
                .and_then(parse_iso_ms)
                .map(|at| (now - at).max(0) / 1000);
            let zones: Vec<Value> = c
                .zones
                .iter()
                .map(|z| json!({ "name": z.name, "nameServers": place_of(z, &places) }))
                .collect();
            json!({
                "username": c.username, "ready": c.whole(), "suspended": c.suspended,
                "twoFactorLeft": c.two_factor, "leftBehind": c.left_behind, "syncedAt": c.synced_at, "secondsBehind": behind, "zones": zones,
            })
        })
        .collect();
    let slowest = copies
        .iter()
        .flat_map(|c| c.zones.iter().map(move |z| (c, z)))
        .flat_map(|(c, z)| z.records.iter().filter(|r| r.content == c.ipv4))
        .map(|r| r.ttl)
        .max();
    let ready = accounts.iter().filter(|a| a["ready"] == true).count();
    Ok(json!({
        "primary": node["hostname"], "primaryAnswers": answers, "accounts": accounts, "ready": ready,
        "slowestTtl": slowest, "members": members,
        "digest": digest(&json!([setup.node, answers, bound])),
    }))
}

/// The addresses that answer DNS for this server: its own and those of its cluster members, with
/// how many members there are.
fn addresses(store: &StateStore) -> Api<(BTreeSet<String>, usize)> {
    let snap = store.read_snapshot().map_err(api)?;
    let mut ours: BTreeSet<String> = snap.accounts.iter().map(|a| a.ipv4.clone()).collect();
    ours.extend(snap.ip_pool.iter().flatten().map(|e| e.address.clone()));
    let cluster = crate::dns_cluster::saved(store).map_err(api)?;
    if !cluster.enabled {
        return Ok((ours, 0));
    }
    let of = |m: &Value| m["address"].as_str().map(str::to_owned);
    ours.extend(cluster.members.iter().filter_map(of));
    Ok((ours, cluster.members.len()))
}

fn name_servers(zone: &Zone) -> impl Iterator<Item = String> + '_ {
    zone.records
        .iter()
        .filter(|r| r.r#type == DnsRecordType::Ns && r.name == "@")
        .map(|r| r.content.trim_end_matches('.').to_ascii_lowercase())
}

/// Whether each name server of the zones is at one of `ours`; `None` when its name did not resolve.
async fn places(copies: &[Copy], ours: &BTreeSet<String>) -> BTreeMap<String, Option<bool>> {
    let names: BTreeSet<String> = copies
        .iter()
        .flat_map(|c| c.zones.iter().flat_map(name_servers))
        .collect();
    let lookups = names.into_iter().map(|name| async move {
        let found = tokio::time::timeout(LOOKUP, tokio::net::lookup_host((name.as_str(), 53)))
            .await
            .ok()
            .and_then(std::result::Result::ok)
            .map(|mut at| at.any(|a| ours.contains(&a.ip().to_string())));
        (name, found)
    });
    futures::StreamExt::collect(futures::StreamExt::buffer_unordered(
        futures::stream::iter(lookups),
        8,
    ))
    .await
}

/// `here` when a name server of the zone answers from this server or its cluster, `elsewhere` when
/// none does, `unknown` when that could not be read.
fn place_of(zone: &Zone, places: &BTreeMap<String, Option<bool>>) -> &'static str {
    let found: Vec<Option<bool>> = name_servers(zone)
        .map(|n| places.get(&n).copied().flatten())
        .collect();
    if found.contains(&Some(true)) {
        "here"
    } else if found.is_empty() || found.contains(&None) {
        "unknown"
    } else {
        "elsewhere"
    }
}

/// A plan is confirmed by its digest: what changed since it was read is shown first.
fn confirm(body: &Value, plan: &Value) -> Api<()> {
    nodes::exact(body, &["plan"], &[]).map_err(api)?;
    if body["plan"] == plan["digest"] {
        return Ok(());
    }
    Err(refuse(
        ErrorCode::Conflict,
        "this plan is no longer current; check again",
        "plan_changed",
    ))
}

/// `POST /api/server/standby/switch` `{plan}`.
pub(crate) async fn switch(state: &AppState, caller: &CallerContext, body: &Value) -> Api<Value> {
    person(caller)?;
    let plan = switch_plan(state).await?;
    confirm(body, &plan)?;
    if plan["ready"] == 0 {
        return Err(refuse(
            ErrorCode::PreconditionFailed,
            "there is no whole copy to switch to",
            "copy_missing",
        ));
    }
    begin(state, caller, &must_setup(&state.store)?, Work::Switch)
}

/// `GET /api/server/standby/return`: what going back to the primary would do now.
pub(crate) async fn return_plan(state: &AppState) -> Api<Value> {
    let store = &state.store;
    let setup = must_setup(store)?;
    let node = nodes::node(store, &setup.node).map_err(api)?;
    let accounts: Vec<Value> = read_copies(store)
        .map_err(api)?
        .iter()
        .filter(|c| c.stage == Stage::Switched)
        .map(|c| json!({ "username": c.username, "switchedAt": c.switched_at }))
        .collect();
    let answers = primary_answers(state, &node).await;
    Ok(json!({
        "primary": node["hostname"], "primaryAnswers": answers, "accounts": accounts,
        "digest": digest(&json!([setup.node, answers, accounts])),
    }))
}

/// `POST /api/server/standby/return` `{plan}`.
pub(crate) async fn go_back(state: &AppState, caller: &CallerContext, body: &Value) -> Api<Value> {
    person(caller)?;
    let plan = return_plan(state).await?;
    confirm(body, &plan)?;
    if plan["primaryAnswers"] != true {
        return Err(refuse(
            ErrorCode::PreconditionFailed,
            "the node could not be reached",
            "node_unreachable",
        ));
    }
    begin(state, caller, &must_setup(&state.store)?, Work::Return)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zone() -> Zone {
        let record = |name: &str, kind, content: &str| Record {
            name: name.to_owned(),
            r#type: kind,
            ttl: 14_400,
            content: content.to_owned(),
            priority: None,
        };
        Zone {
            name: "shop.example".to_owned(),
            records: vec![
                record("@", DnsRecordType::Ns, "ns1.old.example."),
                record("sub", DnsRecordType::Ns, "ns.other.example."),
                record("@", DnsRecordType::A, "192.0.2.10"),
                record("api", DnsRecordType::A, "198.51.100.7"),
                record("@", DnsRecordType::Txt, "v=spf1 ip4:192.0.2.10 -all"),
            ],
        }
    }

    #[test]
    fn a_zone_taken_over_names_this_server_where_it_named_the_primary() {
        let here = records_here(&zone(), "192.0.2.10", "203.0.113.5", &[]);
        let at = |name: &str, kind: DnsRecordType| {
            let found = here.iter().find(|r| r.name == name && r.r#type == kind);
            found.map(|r| (r.content.as_str(), r.ttl))
        };
        assert_eq!(at("@", DnsRecordType::A), Some(("203.0.113.5", 300)));
        assert_eq!(at("api", DnsRecordType::A), Some(("198.51.100.7", 14_400)));
        assert_eq!(
            at("@", DnsRecordType::Txt),
            Some(("v=spf1 ip4:203.0.113.5 -all", 300))
        );
        assert_eq!(at("@", DnsRecordType::Ns).unwrap().0, "ns1.old.example.");
        // A zone the cluster did not serve here answers with this server's name servers.
        let own = ["ns1.new.example".to_owned()];
        let here = records_here(&zone(), "192.0.2.10", "203.0.113.5", &own);
        let servers: Vec<_> = here
            .iter()
            .filter(|r| r.r#type == DnsRecordType::Ns)
            .map(|r| (r.name.as_str(), r.content.as_str()))
            .collect();
        assert_eq!(
            servers,
            [("sub", "ns.other.example."), ("@", "ns1.new.example.")]
        );
    }

    #[test]
    fn a_change_of_dns_alone_does_not_copy_the_account_again() {
        let bundle = |zones: Value, mailboxes: Value| json!({ "account": { "suspended": false }, "plan": {}, "zones": zones, "mailboxes": mailboxes });
        let first = digest_of(&bundle(json!([]), json!([])));
        assert_eq!(
            first,
            digest_of(&bundle(json!([{ "name": "a" }]), json!([])))
        );
        assert_ne!(
            first,
            digest_of(&bundle(json!([]), json!([{ "login": "a@b" }])))
        );
    }

    #[test]
    fn a_round_copies_the_chosen_accounts_and_names_the_copies_left_alone() {
        let inventory = json!({ "accounts": [
            { "username": "alpha", "phpVersions": ["8.3"] },
            { "username": "beta", "phpVersions": [] },
            { "username": "../etc", "phpVersions": [] },
        ] });
        let here = BTreeSet::from(["alpha", "old"]);
        let (all, gone) = to_copy(&inventory, None, &here);
        let names: Vec<_> = all.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["alpha", "beta"]);
        assert_eq!(gone, BTreeSet::from(["old".to_owned()]));
        let chosen = BTreeSet::from(["beta".to_owned()]);
        assert_eq!(to_copy(&inventory, Some(&chosen), &here).0.len(), 1);
    }

    #[test]
    fn a_round_is_due_after_its_hours_and_never_while_the_accounts_are_served_here() {
        let mut setup = Setup {
            node: "n".into(),
            enabled: true,
            every_hours: 6,
            accounts: None,
            by: "root".into(),
            last_run_at: None,
            last_error: None,
            job: None,
            gone: BTreeSet::new(),
            switched_at: None,
        };
        assert_eq!(next_run(&setup), Some(0));
        setup.last_run_at = Some("2026-12-31T00:00:00.000Z".into());
        assert_eq!(next_run(&setup), parse_iso_ms("2026-12-31T06:00:00.000Z"));
        setup.switched_at = Some("2026-12-31T03:00:00.000Z".into());
        assert_eq!(next_run(&setup), None);
        setup.switched_at = None;
        setup.enabled = false;
        assert_eq!(next_run(&setup), None);
    }

    #[test]
    fn the_plan_says_where_the_name_servers_of_a_zone_answer() {
        let places = |found| BTreeMap::from([("ns1.old.example".to_owned(), found)]);
        assert_eq!(place_of(&zone(), &places(Some(true))), "here");
        assert_eq!(place_of(&zone(), &places(Some(false))), "elsewhere");
        assert_eq!(place_of(&zone(), &places(None)), "unknown");
    }

    #[test]
    fn a_switch_takes_the_zones_and_the_return_puts_back_what_was_here() {
        const ALICE: &str = "44444444-4444-4444-8444-444444444444";
        let dir = crate::test_dir::TestDir::new("xpanel-standby");
        let store = StateStore::from_root(&*dir);
        let opts = MutationOptions::default();
        let file = dir.join(xpanel_state::paths::account_file("alice"));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let record = json!({
            "id": ALICE, "username": "alice", "uid": 20_001, "gid": 20_001, "home": "/home/alice",
            "primaryDomain": "shop.example", "planId": ALICE, "ownerId": null, "status": "active",
            "suspendReason": null, "contactEmail": "alice@example.test", "ipv4": "203.0.113.5",
            "ipv6": null, "shell": "none", "createdAt": "2026-01-01T00:00:00Z",
        });
        std::fs::write(&file, record.to_string()).unwrap();

        let params = json!({ "username": "alice", "primary": "old.example.test" });
        let missing = open(&store, &params, &opts).unwrap_err();
        assert_eq!(missing.detail["reason"], json!("copy_missing"));

        let mut copy = Copy::new("alice");
        copy.account_id = Some(ALICE.to_owned());
        copy.ipv4 = "192.0.2.10".to_owned();
        copy.zones = vec![
            zone(),
            Zone {
                name: "new.example".to_owned(),
                ..zone()
            },
        ];
        save_copy(&store, &copy).unwrap();
        // The cluster sent the first zone here before; nobody serves the second one yet.
        let sent = DnsZoneState {
            id: uuid::Uuid::new_v4().to_string(),
            account_id: None,
            name: "shop.example".to_owned(),
            serial: 7,
            records: vec![],
            replica: None,
        };
        store.upsert_zone(&sent, &opts).unwrap();
        let sent = store.get_zone("shop.example").unwrap().unwrap();
        live::hold_copy(&store, ALICE).unwrap();
        let arriving = xpanel_state::paths::AccountSetting::EdgeArriving;
        let closed = || {
            let rel = store.account_setting_path(ALICE, arriving).unwrap();
            dir.join(rel.unwrap()).exists()
        };

        // A second try after an interrupted one keeps the first record of what was here.
        for _ in 0..2 {
            open(&store, &params, &opts).unwrap();
            assert!(!closed());
            for name in ["shop.example", "new.example"] {
                let served = store.get_zone(name).unwrap().unwrap();
                assert_eq!(served.account_id.as_deref(), Some(ALICE));
                assert!(served.serial > sent.serial);
                let main = |r: &&DnsRecord| r.name == "@" && r.r#type == DnsRecordType::A;
                let main = served.records.iter().find(main).unwrap();
                assert_eq!(main.content, "203.0.113.5");
            }
            let kept = read_copy(&store, "alice").unwrap().unwrap().kept_zones;
            assert_eq!(kept, std::slice::from_ref(&sent));
        }

        close(&store, &params, &opts).unwrap();
        assert!(closed());
        let back = store.get_zone("shop.example").unwrap().unwrap();
        assert_eq!((back.account_id, back.records), (None, sent.records));
        assert!(store.get_zone("new.example").unwrap().is_none());
        let kept = read_copy(&store, "alice").unwrap().unwrap().kept_zones;
        assert!(kept.is_empty());

        // A zone of another account here is never taken.
        const BOB: &str = "55555555-5555-4555-8555-555555555555";
        let mut bob = record.clone();
        for (key, value) in [
            ("id", BOB),
            ("username", "bob"),
            ("home", "/home/bob"),
            ("primaryDomain", "bob.example"),
        ] {
            bob[key] = json!(value);
        }
        bob["uid"] = json!(20_002);
        bob["gid"] = json!(20_002);
        let file = dir.join(xpanel_state::paths::account_file("bob"));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, bob.to_string()).unwrap();
        let mut other = store.get_zone("shop.example").unwrap().unwrap();
        other.account_id = Some(BOB.to_owned());
        store.upsert_zone(&other, &opts).unwrap();
        assert!(open(&store, &params, &opts).is_err());
        assert!(closed() && store.get_zone("new.example").unwrap().is_none());
    }
}
