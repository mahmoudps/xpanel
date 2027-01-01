//! The site cleaner: it looks for what intruders left in the websites, every night in the files
//! that changed and once a week in all of them, and takes it out: the publisher's original comes
//! back, or the added lines go, or the file leaves the website. Whatever it changes stays for
//! [`KEEP_DAYS`] days and can be put back.
//!
//! Root never opens a customer's file: the confined helper reads and writes as the account. What
//! was found and kept is history of this server, not configuration, one file for each account.

mod arrival;
mod clean;
mod database;
mod originals;
mod pages;
mod programs;
mod rules;
mod scan;
mod trace;
mod update;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::{Duration, OffsetDateTime};
use xpanel_core::protocol::{AccountFileRequest, MAX_FILE_MODE};
use xpanel_core::{AccountStatus, ErrorCode, Limit, Result};

use crate::host_call::{self as call, HostCall, invalid, refused, save, saved};
use crate::ports::{AccountRecord, DomainRecord, StateSnapshot};
use crate::routes::AgentAppState;
use crate::schedulers::iso;
use crate::state_store::{atomic_write_json, read_json_if_exists};
use crate::work_place::{Turn, WorkPlace};

const FILE: &str = "security-tools/site-cleaner.json";
const DIR: &str = "/var/lib/xpanel/svc/cleaner";
pub(crate) const KEEP_DAYS: i64 = 30;
/// All files are read again after this long; six days and a half, so that a night is not missed.
const FULL_AFTER: Duration = Duration::hours(156);
/// The nightly check leaves the rest for the next night after this long.
const NIGHT: Duration = Duration::hours(4);

/// What the operator chose.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Policy {
    /// Look every night.
    nightly: bool,
    /// Take out by itself what is certain.
    clean: bool,
    /// Read new files as they arrive.
    #[serde(default = "yes")]
    arrival: bool,
}

fn yes() -> bool {
    true
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            nightly: true,
            clean: false,
            arrival: true,
        }
    }
}

/// One thing found in a website.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Found {
    id: String,
    /// The website's folder inside the home.
    root: String,
    /// The file inside `root`, or the table of the database.
    path: String,
    reason: String,
    /// No honest website holds this; otherwise a person looks at it.
    certain: bool,
    line: u64,
    cuts: Vec<(usize, usize)>,
    whole: bool,
    sha256: String,
    bytes: u64,
    mode: u32,
    changed_at: i64,
    found_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origin: Option<Origin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    script: Option<database::Script>,
    /// The administrator's rules that name the file, and what the first says of itself.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    rules: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

impl Found {
    /// What an update leaves on the list of kept originals: the folder of the program.
    fn updated(program: &programs::Program, path: &str) -> Self {
        Self {
            id: String::new(),
            root: program.root.clone(),
            path: path.to_owned(),
            reason: "old-version".to_owned(),
            certain: false,
            line: 1,
            cuts: Vec::new(),
            whole: false,
            sha256: String::new(),
            bytes: 0,
            mode: 0,
            changed_at: 0,
            found_at: String::new(),
            origin: None,
            script: None,
            rules: Vec::new(),
            note: None,
        }
    }
}

/// The published program a file belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Origin {
    software: originals::Software,
    /// The file inside the program.
    path: String,
    /// The program has a file of this name; otherwise somebody put it there.
    known: bool,
}

/// Something the operator said is not harmful, as long as it stays the same.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Honest {
    found: Found,
    at: String,
    actor: String,
}

/// What was there before a cleaning; `held` in the account's quarantine folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Original {
    id: String,
    found: Found,
    /// `original`, `cut`, `taken`, `script` or `updated`.
    way: String,
    /// The digest of what stands there since, or the version of an update.
    after: Option<String>,
    at: String,
    keep_until: String,
    actor: String,
    /// The program that was `updated`, with the version that is kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    program: Option<programs::Program>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Day {
    found: u64,
    cleaned: u64,
}

/// Everything known of one account.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Record {
    checked_at: Option<String>,
    full_at: Option<String>,
    /// When the last complete look began, in seconds.
    since: i64,
    files: u64,
    failed: Option<String>,
    /// When a look last found something new and certain.
    noticed_at: Option<String>,
    found: Vec<Found>,
    honest: Vec<Honest>,
    originals: Vec<Original>,
    days: BTreeMap<String, Day>,
    last: Option<clean::Outcome>,
    programs: Vec<programs::Program>,
    /// The administrator's rules the files were read with, and how far.
    rules: Option<rules::Reading>,
    /// When a WordPress got new secret keys, by its folder inside the home.
    renewed: BTreeMap<String, String>,
}

impl Record {
    fn path(account: &str) -> PathBuf {
        PathBuf::from(DIR).join(format!("{account}.json"))
    }

    fn read(account: &str) -> Result<Self> {
        Ok(read_json_if_exists(&Self::path(account))?.unwrap_or_default())
    }

    fn write(&self, account: &str) -> Result<()> {
        atomic_write_json(&Self::path(account), self, 0o600)
    }

    fn today(&mut self) -> &mut Day {
        let now = OffsetDateTime::now_utc();
        let oldest = (now - Duration::days(KEEP_DAYS)).date().to_string();
        self.days.retain(|day, _| *day > oldest);
        self.days.entry(now.date().to_string()).or_default()
    }
}

// ---- One piece of work at a time -------------------------------------------------------------

/// `check`, `clean` or `update`, with the account it is at.
static PLACE: WorkPlace = WorkPlace::new();

/// Held from the reading of a record to its writing, where new files may be written down beside
/// the work that holds [`PLACE`].
static WRITES: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) use arrival::spawn as watch_arrivals;

fn turn(kind: &'static str, total: usize) -> Result<Turn> {
    PLACE.take(kind, total).ok_or_else(|| {
        refused(
            ErrorCode::Conflict,
            "cleaner_busy",
            "the site cleaner is at work; try again when it is done",
        )
    })
}

/// The mode a file of `mode` may be written with: the helper gives nothing to other users.
fn allowed(mode: u32) -> u32 {
    match mode & MAX_FILE_MODE {
        0 => MAX_FILE_MODE,
        mode => mode,
    }
}

/// `path` inside `folder`; an empty part is no part.
fn joined(folder: &str, path: &str) -> String {
    match (folder, path) {
        ("", _) => path.to_owned(),
        (_, "") => folder.to_owned(),
        _ => format!("{folder}/{path}"),
    }
}

// ---- Websites ---------------------------------------------------------------------------------

/// The folder of a website inside the home of its account.
fn root_of(acc: &AccountRecord, domain: &DomainRecord) -> Option<String> {
    let home = format!("{}/", acc.account.home.trim_end_matches('/'));
    let root = domain.doc_root.strip_prefix(&home)?.trim_matches('/');
    (!root.is_empty()).then(|| root.to_owned())
}

/// The folders to look into: one inside another is looked at once.
pub(crate) fn roots_of(snapshot: &StateSnapshot, acc: &AccountRecord) -> Vec<String> {
    let own = snapshot
        .domains
        .iter()
        .filter(|d| d.account_id == acc.account.id);
    let mut roots: Vec<String> = own.filter_map(|d| root_of(acc, d)).collect();
    roots.sort_unstable();
    roots.dedup();
    let all = roots.clone();
    roots.retain(|root| {
        let within = |other: &String| root.starts_with(&format!("{other}/"));
        !all.iter().any(within)
    });
    roots
}

/// The website a file belongs to: the one with the longest folder around it, and of those that
/// share a folder the first by name.
fn site_of<'a>(
    snapshot: &'a StateSnapshot,
    acc: &AccountRecord,
    root: &str,
    path: &str,
) -> Option<&'a DomainRecord> {
    let file = format!("{root}/{path}");
    snapshot
        .domains
        .iter()
        .filter(|d| d.account_id == acc.account.id)
        .filter_map(|d| Some((d, root_of(acc, d)?)))
        .filter(|(_, own)| file.starts_with(&format!("{own}/")))
        .max_by(|(a, x), (b, y)| x.len().cmp(&y.len()).then_with(|| b.name.cmp(&a.name)))
        .map(|(d, _)| d)
}

pub(crate) fn accounts(snapshot: &StateSnapshot) -> Vec<AccountRecord> {
    let mut all = snapshot.accounts.clone();
    all.retain(|a| a.account.status != AccountStatus::Terminating);
    all.sort_by(|a, b| a.account.username.cmp(&b.account.username));
    all
}

pub(crate) fn snapshot(state: &AgentAppState) -> Result<StateSnapshot> {
    Ok(state.store.read_snapshot()?.live())
}

/// The website a request names, with its account.
fn named(
    state: &AgentAppState,
    name: &str,
) -> Result<(StateSnapshot, AccountRecord, DomainRecord)> {
    let snapshot = snapshot(state)?;
    let unknown = || refused(ErrorCode::NotFound, "unknown_website", "website not found");
    let domain = snapshot
        .domains
        .iter()
        .find(|d| d.name == name)
        .cloned()
        .ok_or_else(unknown)?;
    let account = accounts(&snapshot)
        .into_iter()
        .find(|a| a.account.id == domain.account_id)
        .ok_or_else(unknown)?;
    Ok((snapshot, account, domain))
}

/// One operation of the confined helper as the account. All its places may be taken for a moment.
pub(crate) async fn helper(
    state: &AgentAppState,
    acc: &AccountRecord,
    request: AccountFileRequest,
) -> Result<Value> {
    let runner = state.file_runner.as_deref().ok_or_else(|| {
        refused(
            ErrorCode::PreconditionFailed,
            "files_unavailable",
            "the confined file helper is not available on this server",
        )
    })?;
    let mut tries = 0;
    loop {
        let done = runner
            .execute_request(acc, &acc.account.home, Limit::Unlimited, request.clone())
            .await;
        match done {
            Err(e) if e.code == ErrorCode::ServiceUnavailable && tries < 30 => {
                tries += 1;
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
            done => return done,
        }
    }
}

// ---- What the pages read ----------------------------------------------------------------------

fn policy(state: &AgentAppState) -> Result<Policy> {
    Ok(saved(state, FILE)?.unwrap_or_default())
}

/// The state of one website, the worst first.
fn site_state(record: &Record, here: impl Fn(&Found) -> bool) -> (&'static str, usize) {
    let certain = record.found.iter().filter(|f| f.certain && here(f)).count();
    let unsure = record.found.iter().filter(|f| here(f)).count();
    if certain > 0 {
        ("infected", certain)
    } else if unsure > 0 {
        ("look", unsure)
    } else if (record.originals.iter()).any(|o| o.program.is_none() && here(&o.found)) {
        ("cleaned", 0)
    } else if record.checked_at.is_some() {
        ("clean", 0)
    } else {
        ("unchecked", 0)
    }
}

fn overview(state: &AgentAppState) -> Result<Value> {
    let snapshot = snapshot(state)?;
    let policy = policy(state)?;
    let now = OffsetDateTime::now_utc();
    let mut sites = Vec::new();
    let mut days: BTreeMap<String, Day> = (0..KEEP_DAYS)
        .map(|n| ((now - Duration::days(n)).date().to_string(), Day::default()))
        .collect();
    let mut checked: Option<String> = None;
    for acc in accounts(&snapshot) {
        let record = Record::read(&acc.account.id)?;
        for (day, count) in &record.days {
            if let Some(all) = days.get_mut(day) {
                all.found += count.found;
                all.cleaned += count.cleaned;
            }
        }
        if record.checked_at > checked {
            checked.clone_from(&record.checked_at);
        }
        let own = |d: &&DomainRecord| d.account_id == acc.account.id && root_of(&acc, d).is_some();
        for domain in snapshot.domains.iter().filter(own) {
            let here = |f: &Found| {
                site_of(&snapshot, &acc, &f.root, &f.path).is_some_and(|d| d.id == domain.id)
            };
            let (state, count) = site_state(&record, here);
            sites.push(json!({
                "domain": domain.name, "account": acc.account.username, "state": state,
                "count": count, "checkedAt": record.checked_at, "failed": record.failed,
            }));
        }
    }
    let days: Vec<Value> = days
        .iter()
        .map(|(day, n)| json!({ "day": day, "found": n.found, "cleaned": n.cleaned }))
        .collect();
    Ok(json!({
        "revision": call::revision(&policy),
        "policy": policy,
        "work": PLACE.now(),
        "arrival": arrival::watch(),
        "checkedAt": checked,
        "nextAt": policy.nightly.then(|| crate::nightly::next_night(now)),
        "sites": sites,
        "days": days,
    }))
}

async fn view(op: HostCall) -> Result<Value> {
    overview(&op.state)
}

async fn update(op: HostCall) -> Result<Value> {
    let previous = policy(&op.state)?;
    let next: Policy = op.policy(&previous)?;
    save(&op.state, FILE, &next)?;
    if next.arrival != previous.arrival {
        arrival::changed();
    }
    overview(&op.state)
}

fn asked<'a>(op: &'a HostCall, name: &str) -> Result<&'a str> {
    let given = op.query.get(name).map(String::as_str);
    given
        .or_else(|| op.body[name].as_str())
        .filter(|v| !v.is_empty())
        .ok_or_else(|| invalid(&format!("{name}_required"), &format!("{name} is required")))
}

/// Everything about one website.
async fn site(op: HostCall) -> Result<Value> {
    let (snapshot, acc, domain) = named(&op.state, asked(&op, "domain")?)?;
    let record = Record::read(&acc.account.id)?;
    let here =
        |f: &Found| site_of(&snapshot, &acc, &f.root, &f.path).is_some_and(|d| d.id == domain.id);
    let (state, _) = site_state(&record, here);
    let mut found: Vec<&Found> = record.found.iter().filter(|f| here(f)).collect();
    found.sort_by_key(|f| (!f.certain, f.path.clone()));
    let shown = |f: &Found| {
        json!({ "id": f.id, "path": f.path, "reason": f.reason, "certain": f.certain,
            "line": f.line, "bytes": f.bytes, "changedAt": iso_of(f.changed_at),
            "foundAt": f.found_at, "way": clean::way(f), "rules": f.rules, "note": f.note })
    };
    let honest = record.honest.iter().filter(|h| here(&h.found));
    let originals = record.originals.iter().rev().filter(|o| here(&o.found));
    Ok(json!({
        "domain": domain.name,
        "account": acc.account.username,
        "state": state,
        "checkedAt": record.checked_at,
        "fullAt": record.full_at,
        "files": record.files,
        "failed": record.failed,
        "found": found.into_iter().map(shown).collect::<Vec<_>>(),
        "honest": honest.map(|h| json!({ "id": h.found.id, "path": h.found.path,
            "reason": h.found.reason, "at": h.at, "actor": h.actor })).collect::<Vec<_>>(),
        "originals": originals.map(|o| json!({ "id": o.id, "path": o.found.path,
            "reason": o.found.reason, "way": o.way, "at": o.at, "keepUntil": o.keep_until,
            "actor": o.actor, "program": o.program, "version": o.after.as_ref()
                .filter(|_| o.program.is_some()) })).collect::<Vec<_>>(),
        "last": record.last.as_ref().filter(|last| last.domain == domain.name),
    }))
}

fn iso_of(seconds: i64) -> Option<String> {
    OffsetDateTime::from_unix_timestamp(seconds).ok().map(iso)
}

async fn file(op: HostCall) -> Result<Value> {
    let (_, acc, domain) = named(&op.state, asked(&op, "domain")?)?;
    let record = Record::read(&acc.account.id)?;
    let found = find(&record, asked(&op, "id")?)?;
    clean::preview(&op.state, &acc, &domain, found).await
}

fn find<'a>(record: &'a Record, id: &str) -> Result<&'a Found> {
    let found = record.found.iter().find(|f| f.id == id);
    found.ok_or_else(|| {
        refused(
            ErrorCode::NotFound,
            "unknown_file",
            "this is no longer on the list; load it again",
        )
    })
}

async fn how_it_got_in(op: HostCall) -> Result<Value> {
    let (snapshot, acc, domain) = named(&op.state, asked(&op, "domain")?)?;
    trace::read(&snapshot, &acc, &domain)
}

// ---- What the pages ask for -------------------------------------------------------------------

/// Looks into one account, or all of them, in the background.
async fn check(op: HostCall) -> Result<Value> {
    let snapshot = snapshot(&op.state)?;
    let mut all = accounts(&snapshot);
    if let Some(name) = op.body["account"].as_str() {
        all.retain(|a| a.account.username == name);
        if all.is_empty() {
            return Err(refused(
                ErrorCode::NotFound,
                "unknown_account",
                "account not found",
            ));
        }
    }
    let turn = turn("check", all.len())?;
    let state = op.state.clone();
    tokio::spawn(async move { look(&state, &turn, all, true, None).await });
    overview(&op.state)
}

/// Looks into the accounts one after another; `until` stops it between two of them.
async fn look(
    state: &Arc<AgentAppState>,
    turn: &Turn,
    all: Vec<AccountRecord>,
    everything: bool,
    until: Option<OffsetDateTime>,
) {
    for (done, acc) in all.iter().enumerate() {
        if until.is_some_and(|end| OffsetDateTime::now_utc() >= end) {
            break;
        }
        turn.at(&acc.account.username, done);
        if let Err(e) = scan::account(state, acc, everything).await {
            tracing::warn!(account = %acc.account.username, error = %e.message, "site check failed");
        }
    }
}

async fn start_clean(op: HostCall) -> Result<Value> {
    let (snapshot, acc, domain) = named(&op.state, asked(&op, "domain")?)?;
    let record = Record::read(&acc.account.id)?;
    let here =
        |f: &Found| site_of(&snapshot, &acc, &f.root, &f.path).is_some_and(|d| d.id == domain.id);
    // Without a choice of files, only what is certain.
    let wanted: Vec<Found> = match op.body["ids"].as_array() {
        Some(ids) => {
            let ids = ids.iter().filter_map(Value::as_str);
            ids.map(|id| find(&record, id).cloned())
                .collect::<Result<_>>()?
        }
        None => record
            .found
            .iter()
            .filter(|f| f.certain && here(f))
            .cloned()
            .collect(),
    };
    if wanted.is_empty() || !wanted.iter().all(here) {
        return Err(invalid(
            "nothing_to_clean",
            "this website has none of these",
        ));
    }
    let turn = turn("clean", wanted.len())?;
    turn.at(&acc.account.username, 0);
    let (state, actor) = (op.state.clone(), op.caller.actor.clone());
    tokio::spawn(async move {
        let done = clean::website(&state, &turn, &snapshot, &acc, &domain, wanted, &actor).await;
        if let Err(e) = done {
            tracing::warn!(domain = %domain.name, error = %e.message, "website not cleaned");
        }
    });
    overview(&op.state)
}

/// The WordPress a request names by its folder inside the website's; one inside another website
/// belongs to that one.
fn program_of(
    op: &HostCall,
    slug: Option<&str>,
) -> Result<(
    StateSnapshot,
    AccountRecord,
    DomainRecord,
    programs::Program,
)> {
    let (snapshot, acc, domain) = named(&op.state, asked(op, "domain")?)?;
    let install = op.body["install"].as_str().unwrap_or_default();
    let record = Record::read(&acc.account.id)?;
    let mine = |p: &&programs::Program| {
        p.install == install
            && p.slug.as_deref() == slug
            && site_of(&snapshot, &acc, &p.root, &joined(&p.install, "index.php"))
                .is_some_and(|d| d.id == domain.id)
    };
    let program = record.programs.iter().find(mine).cloned().ok_or_else(|| {
        refused(
            ErrorCode::NotFound,
            "unknown_program",
            "this website has no such program; check it again",
        )
    })?;
    Ok((snapshot, acc, domain, program))
}

/// Gives a WordPress or one of its plugins the version its publisher gives now, in the
/// background; the website then tells how it went.
async fn start_update(op: HostCall) -> Result<Value> {
    let (snapshot, acc, domain, program) = program_of(&op, op.body["slug"].as_str())?;
    let turn = turn("update", 1)?;
    turn.at(&acc.account.username, 0);
    let (state, actor) = (op.state.clone(), op.caller.actor.clone());
    tokio::spawn(async move {
        let _turn = turn;
        let done = update::program(&state, &snapshot, &acc, &domain, &program, &actor).await;
        if let Err(e) = &done {
            tracing::warn!(domain = %domain.name, error = %e.message, "program not updated");
        }
        let _one = WRITES.lock().await;
        let told = Record::read(&acc.account.id).and_then(|mut record| {
            let left = done.err().map(|e| clean::Left {
                path: program.folder(),
                reason: clean::reason_of(&e),
            });
            record.last = Some(clean::Outcome {
                domain: domain.name.clone(),
                at: iso(OffsetDateTime::now_utc()),
                cleaned: 0,
                left: left.into_iter().collect(),
                program: Some(program.name.clone()),
            });
            record.write(&acc.account.id)
        });
        if let Err(e) = told {
            tracing::warn!(domain = %domain.name, error = %e.message, "outcome not written");
        }
    });
    overview(&op.state)
}

/// Signs everybody out of a WordPress.
async fn new_keys(op: HostCall) -> Result<Value> {
    let (snapshot, acc, domain, program) = program_of(&op, None)?;
    let _turn = turn("update", 1)?;
    update::keys(&op.state, &acc, &program.folder()).await?;
    trace::read(&snapshot, &acc, &domain)
}

/// Says that something found is not harmful, or takes that back.
async fn keep(op: HostCall) -> Result<Value> {
    let (_, acc, _) = named(&op.state, asked(&op, "domain")?)?;
    let id = asked(&op, "id")?.to_owned();
    let honest = op.body["honest"]
        .as_bool()
        .ok_or_else(|| invalid("honest_required", "honest is required"))?;
    let _turn = turn("clean", 1)?;
    let _one = WRITES.lock().await;
    let mut record = Record::read(&acc.account.id)?;
    if honest {
        let found = find(&record, &id)?.clone();
        record.found.retain(|f| f.id != id);
        record.honest.push(Honest {
            found,
            at: iso(OffsetDateTime::now_utc()),
            actor: op.caller.actor.clone(),
        });
    } else if let Some(at) = record.honest.iter().position(|h| h.found.id == id) {
        let back = record.honest.remove(at);
        record.found.push(back.found);
    }
    record.write(&acc.account.id)?;
    Ok(json!({ "ok": true }))
}

async fn restore(op: HostCall) -> Result<Value> {
    let (_, acc, _) = named(&op.state, asked(&op, "domain")?)?;
    let _turn = turn("clean", 1)?;
    clean::restore(&op.state, &acc, asked(&op, "id")?).await?;
    Ok(json!({ "ok": true }))
}

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    const BASE: &str = "/host/security-tools/cleaner";
    Router::new()
        .route(BASE, call::get(view).merge(call::put(update)))
        .route(
            &format!("{BASE}/rules"),
            call::get(rules::view).merge(call::put(rules::update)),
        )
        .route(&format!("{BASE}/site"), call::get(site))
        .route(&format!("{BASE}/file"), call::get(file))
        .route(&format!("{BASE}/trace"), call::get(how_it_got_in))
        .route(&format!("{BASE}/check"), call::post(check))
        .route(&format!("{BASE}/clean"), call::post(start_clean))
        .route(&format!("{BASE}/keep"), call::post(keep))
        .route(&format!("{BASE}/keys"), call::post(new_keys))
        .route(&format!("{BASE}/update"), call::post(start_update))
        .route(&format!("{BASE}/restore"), call::post(restore))
}

/// The night: what was kept long enough goes, then the accounts, the one looked at longest ago
/// first, so that a server with more than one night's work comes round to all of them.
pub(crate) async fn nightly(state: &Arc<AgentAppState>) -> Result<()> {
    let policy = policy(state)?;
    let mut all = accounts(&snapshot(state)?);
    let Ok(turn) = turn("check", all.len()) else {
        return Ok(());
    };
    let checked = |a: &AccountRecord| {
        let record = Record::read(&a.account.id).unwrap_or_default();
        record.checked_at.unwrap_or_default()
    };
    all.sort_by_cached_key(checked);
    let state = state.clone();
    tokio::spawn(async move {
        for acc in &all {
            clean::forget_old(&state, acc).await;
        }
        originals::forget_old();
        if !policy.nightly {
            return;
        }
        let until = OffsetDateTime::now_utc() + NIGHT;
        look(&state, &turn, all.clone(), false, Some(until)).await;
        if policy.clean {
            for acc in &all {
                clean::certain(&state, &turn, acc).await;
            }
        }
    });
    Ok(())
}

/// What the weekly report of an account says about the code of its websites.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Week {
    pub cleaned: u64,
    /// Files that are harmful for certain and still stand there.
    pub waiting: usize,
    /// Programs their publisher has a newer version of.
    pub updates: usize,
}

/// The days since `since` of one account; `None` when nobody looked at its websites yet.
pub(crate) fn week(account: &str, since: time::Date) -> Option<Week> {
    let record = Record::read(account).ok()?;
    record.checked_at?;
    let since = since.to_string();
    let days = record.days.range(since..);
    Some(Week {
        cleaned: days.map(|(_, day)| day.cleaned).sum(),
        waiting: record.found.iter().filter(|f| f.certain).count(),
        updates: record.programs.iter().filter(|p| p.is_old()).count(),
    })
}

/// What a look found that nobody was told of yet.
pub(crate) struct Notice {
    pub account: String,
    /// When the look that found it ended.
    pub at: String,
    /// The files of which it is certain.
    pub files: Vec<String>,
}

/// The accounts in which a look found something new and certain, for the alerts.
pub(crate) fn notices(snapshot: &StateSnapshot) -> Vec<Notice> {
    let read = |acc: &AccountRecord| {
        let record = Record::read(&acc.account.id).ok()?;
        let certain = record.found.iter().filter(|f| f.certain);
        Some(Notice {
            account: acc.account.id.clone(),
            at: record.noticed_at?,
            files: certain.map(|f| format!("{}/{}", f.root, f.path)).collect(),
        })
    };
    let all = snapshot.accounts.iter().filter_map(read);
    all.filter(|n| !n.files.is_empty()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(root: &str, path: &str, certain: bool) -> Found {
        Found {
            id: path.to_owned(),
            root: root.to_owned(),
            path: path.to_owned(),
            reason: "hidden-code".to_owned(),
            certain,
            line: 1,
            cuts: Vec::new(),
            whole: true,
            sha256: String::new(),
            bytes: 1,
            mode: 0o640,
            changed_at: 0,
            found_at: String::new(),
            origin: None,
            script: None,
            rules: Vec::new(),
            note: None,
        }
    }

    #[test]
    fn a_website_shows_the_worst_of_what_is_known() {
        let mut record = Record::default();
        assert_eq!(site_state(&record, |_| true), ("unchecked", 0));
        record.checked_at = Some("2026-12-30T02:00:00Z".to_owned());
        assert_eq!(site_state(&record, |_| true), ("clean", 0));
        record.originals.push(Original {
            id: "o".to_owned(),
            found: found("www", "a.php", true),
            way: "taken".to_owned(),
            after: None,
            at: String::new(),
            keep_until: String::new(),
            actor: "admin".to_owned(),
            program: None,
        });
        assert_eq!(site_state(&record, |_| true), ("cleaned", 0));
        record.found.push(found("www", "b.php", false));
        assert_eq!(site_state(&record, |_| true), ("look", 1));
        record.found.push(found("www", "c.php", true));
        assert_eq!(site_state(&record, |_| true), ("infected", 1));
        assert_eq!(site_state(&record, |_| false), ("clean", 0));
    }

    #[test]
    fn days_older_than_a_month_leave_the_count() {
        let mut record = Record::default();
        record.days.insert("2020-01-01".to_owned(), Day::default());
        record.today().found += 2;
        assert_eq!(record.days.len(), 1);
    }

    #[test]
    fn a_file_is_written_with_a_mode_the_helper_takes() {
        let modes = [0o644, 0o600, 0o777, 0o4755, 0o004, 0o100_640].map(allowed);
        assert_eq!(modes, [0o640, 0o600, 0o640, 0o640, 0o640, 0o640]);
    }
}
