//! The repair center: eight areas of the server, looked at every night and when asked. An area
//! says what it can repair, one step for each thing; a step keeps what it changes, looks again
//! afterwards and is written down, and can be taken back where that is possible.
//!
//! What was found and done is history of this server, not configuration. The server gives codes
//! and numbers and the page has the words.

mod databases;
mod dns;
mod folders;
mod mail;
mod packages;
mod panel;
mod services;
mod sites;
mod space;

use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::{Duration, OffsetDateTime};
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::error::xpanel_err_detail;
use crate::executor::LinuxHostExecutor;
use crate::host_call::{self as call, HostCall, invalid, new_id, refused, save, saved};
use crate::routes::AgentAppState;
use crate::schedulers::iso;
use crate::state_store::{atomic_write_json, read_json_if_exists};
use crate::work_place::{Turn, WorkPlace};

const FILE: &str = "repair-center.json";
const DIR: &str = "/var/lib/xpanel/svc/repair";
/// Copies and undo lists stay this long.
const KEEP_DAYS: i64 = 30;
/// As many past repairs as the page shows. Older ones are forgotten, unless they still keep a
/// copy or can be taken back.
const HISTORY: usize = 200;
/// A large table, a large home or the removal of a package may take this long.
const PATIENCE: std::time::Duration = std::time::Duration::from_secs(60 * 60);
/// As many names as one step lists.
const NAMES: usize = 100;

/// `check` or `repair`, with the area it is at.
static PLACE: WorkPlace = WorkPlace::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Area {
    Databases,
    Packages,
    Folders,
    Dns,
    Space,
    Panel,
    Sites,
    Mail,
}

const AREAS: [Area; 8] = [
    Area::Databases,
    Area::Packages,
    Area::Folders,
    Area::Dns,
    Area::Space,
    Area::Panel,
    Area::Sites,
    Area::Mail,
];

impl Area {
    fn name(self) -> &'static str {
        match self {
            Self::Databases => "databases",
            Self::Packages => "packages",
            Self::Folders => "folders",
            Self::Dns => "dns",
            Self::Space => "space",
            Self::Panel => "panel",
            Self::Sites => "sites",
            Self::Mail => "mail",
        }
    }

    fn named(name: &str) -> Result<Self> {
        let found = AREAS.into_iter().find(|a| a.name() == name);
        found.ok_or_else(|| invalid("unknown_area", "the repair center has no such area"))
    }
}

/// How pressing a step is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Need {
    /// Customers feel it now.
    Now,
    /// Something is wrong.
    Soon,
    /// Nothing is wrong: this may be done.
    Offer,
}

/// One thing an area can do, or only show.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Step {
    /// The kind and what it is done to, so that it is the same step after the next look.
    id: String,
    kind: String,
    what: String,
    need: Need,
    #[serde(skip_serializing_if = "Option::is_none")]
    count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bytes: Option<u64>,
    /// The first of what is counted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    names: Vec<String>,
    /// Safe enough to be part of the repair unless the operator leaves it out.
    chosen: bool,
    /// Whether this server can do it; if not, the page says what helps.
    can: bool,
    /// Whether it can be taken back.
    undo: bool,
    /// What the step needs to be done, and what the page may say of it.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    facts: Value,
}

impl Step {
    fn new(kind: &str, what: impl Into<String>, need: Need) -> Self {
        let what = what.into();
        Self {
            id: format!("{kind}:{what}"),
            kind: kind.to_owned(),
            what,
            need,
            count: None,
            bytes: None,
            names: Vec::new(),
            chosen: need != Need::Offer,
            can: true,
            undo: false,
            facts: Value::Null,
        }
    }

    fn fact(&self, key: &str) -> &str {
        self.facts[key].as_str().unwrap_or_default()
    }
}

/// What the last look at an area found.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Found {
    checked_at: Option<String>,
    steps: Vec<Step>,
    facts: Value,
    /// Why the area could not be looked at.
    failed: Option<String>,
}

impl Found {
    fn new(steps: Vec<Step>, facts: Value) -> Self {
        Self {
            steps,
            facts,
            ..Self::default()
        }
    }

    fn path(area: Area) -> PathBuf {
        PathBuf::from(DIR).join(format!("{}.json", area.name()))
    }

    fn read(area: Area) -> Result<Self> {
        Ok(read_json_if_exists(&Self::path(area))?.unwrap_or_default())
    }

    fn write(&self, area: Area) -> Result<()> {
        atomic_write_json(&Self::path(area), self, 0o600)
    }

    fn state(&self) -> &'static str {
        let has = |need| self.steps.iter().any(|s| s.need == need);
        match (&self.failed, &self.checked_at) {
            (Some(_), _) | (_, None) => "unread",
            _ if has(Need::Now) => "now",
            _ if has(Need::Soon) => "soon",
            _ if has(Need::Offer) => "offer",
            _ => "good",
        }
    }
}

/// How a step is taken back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
enum Undo {
    /// The removed DNS record.
    Record { zone: String, record: Value },
    /// Owners and modes, one line for each file, in the kept folder of the repair.
    Files,
    /// A file in the account's trash.
    Trash {
        account: String,
        #[serde(rename = "trashId")]
        trash_id: String,
    },
}

/// What a step did.
#[derive(Debug, Default)]
struct Outcome {
    count: Option<u64>,
    bytes: Option<u64>,
    undo: Option<Undo>,
    /// Rows a table lost, or the job that did the work.
    facts: Value,
}

/// One repair that ended.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Done {
    id: String,
    at: String,
    actor: String,
    area: Area,
    kind: String,
    what: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bytes: Option<u64>,
    /// Why it did not work; nothing when it did.
    #[serde(skip_serializing_if = "Option::is_none")]
    failed: Option<String>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    facts: Value,
    /// The folder that holds what was there before.
    #[serde(skip_serializing_if = "Option::is_none")]
    kept: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    undo: Option<Undo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    undone_at: Option<String>,
}

fn history_path() -> PathBuf {
    PathBuf::from(DIR).join("done.json")
}

/// The past repairs, the newest first.
fn history() -> Result<Vec<Done>> {
    Ok(read_json_if_exists(&history_path())?.unwrap_or_default())
}

fn write_history(mut all: Vec<Done>) -> Result<()> {
    shorten(&mut all);
    atomic_write_json(&history_path(), &all, 0o600)
}

fn shorten(all: &mut Vec<Done>) {
    let mut at = 0;
    all.retain(|d| {
        at += 1;
        at <= HISTORY || d.kept.is_some() || (d.undo.is_some() && d.undone_at.is_none())
    });
}

/// The folder in which one repair keeps what was there before.
fn kept(id: &str) -> PathBuf {
    PathBuf::from(DIR).join("kept").join(id)
}

fn make_kept(id: &str) -> Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let folder = kept(id);
    let made = std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&folder);
    made.map_err(|e| failed("keep_failed", &e.to_string()))?;
    Ok(folder)
}

/// The executor for work on much at once.
fn patient(state: &AgentAppState) -> LinuxHostExecutor {
    let mut patient = state.executor.for_file_listing();
    patient.timeout = PATIENCE;
    patient
}

/// A step that did not work, with the code the page has words for.
fn failed(reason: &str, evidence: &str) -> XpanelError {
    tracing::warn!(reason, evidence, "repair step failed");
    xpanel_err_detail(
        ErrorCode::ServiceUnavailable,
        "this repair did not work",
        &[("reason", json!(reason))],
    )
}

fn reason_of(e: &XpanelError) -> String {
    let given = e.detail.get("reason").and_then(Value::as_str);
    given.unwrap_or("failed").to_owned()
}

fn usual_hour() -> u8 {
    4
}

fn is_usual_hour(hour: &u8) -> bool {
    *hour == usual_hour()
}

/// What happens every night.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Night {
    check: bool,
    /// Installs the security updates, at `updates_hour`; the server is never restarted.
    updates: bool,
    /// UTC. Not written while it is the usual one: a release before this one refuses the field.
    #[serde(default = "usual_hour", skip_serializing_if = "is_usual_hour")]
    updates_hour: u8,
    /// Owner and mode of customers' files.
    folders: bool,
    /// Removes only what fills again by itself.
    space: bool,
}

impl Default for Night {
    fn default() -> Self {
        Self {
            check: true,
            updates: false,
            updates_hour: usual_hour(),
            folders: false,
            space: false,
        }
    }
}

impl Night {
    fn takes(&self, step: &Step) -> bool {
        step.can
            && match step.kind.as_str() {
                "files-owner" | "files-open" => self.folders,
                "package-cache" | "kernels" => self.space,
                "logs" => self.space && matches!(step.what.as_str(), "web" | "journal"),
                _ => false,
            }
    }
}

fn night(state: &AgentAppState) -> Result<Night> {
    Ok(saved(state, FILE)?.unwrap_or_default())
}

/// Whether the security updates are installed each day, and at which hour (UTC).
/// [`crate::security_updates`] does it.
pub(crate) fn daily_updates(state: &AgentAppState) -> Result<(bool, u8)> {
    let night = night(state)?;
    Ok((night.updates, night.updates_hour))
}

pub(crate) fn save_daily_updates(state: &AgentAppState, enabled: bool, hour: u8) -> Result<()> {
    let night = Night {
        updates: enabled,
        updates_hour: hour,
        ..night(state)?
    };
    save(state, FILE, &night)
}

// ---- Looking and doing ------------------------------------------------------------------------

/// Looks at one area. `asked` reads more than a night does: a person waits for the answer, and
/// the next night comes anyway.
async fn look(state: &Arc<AgentAppState>, area: Area, asked: bool) -> Found {
    let before = Found::read(area).unwrap_or_default();
    let found = async {
        let services = services::steps(state, area).await?;
        let stopped = |kind: &str| services.iter().any(|s| s.kind == kind);
        let down = stopped("service-start") || stopped("service-port");
        let mut found = match area {
            Area::Databases => databases::look(state, asked, down).await?,
            Area::Packages => packages::look(state).await?,
            Area::Folders => folders::look(state, &before).await?,
            Area::Dns => dns::look(state, down).await?,
            Area::Space => space::look(state).await?,
            Area::Panel => panel::look(state).await?,
            Area::Sites => sites::look(state).await?,
            Area::Mail => mail::look(state).await?,
        };
        found.steps.splice(0..0, services);
        Ok::<_, XpanelError>(found)
    };
    let mut found = found.await.unwrap_or_else(|e| {
        tracing::warn!(area = area.name(), error = %e.message, "area not checked");
        Found {
            failed: Some(reason_of(&e)),
            ..before.clone()
        }
    });
    found.checked_at = Some(iso(OffsetDateTime::now_utc()));
    if let Err(e) = found.write(area) {
        tracing::warn!(area = area.name(), error = %e.message, "check not written");
    }
    found
}

async fn act(
    state: &Arc<AgentAppState>,
    area: Area,
    step: &Step,
    id: &str,
    actor: &str,
) -> Result<Outcome> {
    if step.kind == "service-start" {
        return services::start(state, step).await;
    }
    match area {
        Area::Databases => databases::act(state, step, id).await,
        Area::Packages => packages::act(state, step, actor).await,
        Area::Folders => folders::act(state, step, id).await,
        Area::Dns => dns::act(state, step, actor).await,
        Area::Space => space::act(state, step).await,
        Area::Panel => panel::act(state, step, id).await,
        Area::Sites => sites::act(state, step).await,
        Area::Mail => mail::act(state, step).await,
    }
}

/// Does the steps one after another and writes down each; one that fails does not stop the rest.
async fn repair(
    state: &Arc<AgentAppState>,
    turn: &Turn,
    area: Area,
    steps: Vec<Step>,
    actor: &str,
) {
    let mut worked = Vec::new();
    for (done, step) in steps.iter().enumerate() {
        turn.at(area.name(), done);
        let id = new_id();
        let outcome = act(state, area, step, &id, actor).await;
        let failed = outcome.as_ref().err().map(reason_of);
        if failed.is_none() {
            worked.push(step.id.clone());
        }
        let outcome = outcome.unwrap_or_default();
        let folder = kept(&id);
        let entry = Done {
            at: iso(OffsetDateTime::now_utc()),
            actor: actor.to_owned(),
            area,
            kind: step.kind.clone(),
            what: step.what.clone(),
            count: outcome.count.or(step.count),
            bytes: outcome.bytes.or(step.bytes),
            failed,
            facts: outcome.facts,
            kept: folder.exists().then(|| folder.display().to_string()),
            undo: outcome.undo,
            undone_at: None,
            id,
        };
        let told = history().and_then(|mut all| {
            all.insert(0, entry);
            write_history(all)
        });
        if let Err(e) = told {
            tracing::warn!(error = %e.message, "repair not written down");
        }
    }
    turn.at(area.name(), steps.len());
    match area {
        // A look that reads much: each step has looked at its own result.
        Area::Databases | Area::Folders | Area::Space => {
            let left = Found::read(area).and_then(|mut found| {
                found.steps.retain(|s| !worked.contains(&s.id));
                if area == Area::Space {
                    found.facts = space::disk();
                }
                found.write(area)
            });
            if let Err(e) = left {
                tracing::warn!(error = %e.message, "repaired steps still listed");
            }
        }
        _ => {
            look(state, area, false).await;
        }
    }
}

// ---- What the page asks for -------------------------------------------------------------------

fn overview(state: &AgentAppState) -> Result<Value> {
    let night = night(state)?;
    let mut areas = Vec::new();
    for area in AREAS {
        let found = Found::read(area)?;
        let mut row = json!(found);
        row["id"] = json!(area);
        row["state"] = json!(found.state());
        areas.push(row);
    }
    let done = history()?.into_iter().take(HISTORY).map(|d| {
        let undo = d.undo.is_some() && d.undone_at.is_none();
        let mut row = json!(d);
        row["undo"] = json!(undo);
        row
    });
    Ok(json!({
        "areas": areas,
        "done": done.collect::<Vec<_>>(),
        "work": PLACE.now(),
        "night": night,
        "nightRevision": call::revision(&night),
        "nextNight": crate::nightly::next_night(OffsetDateTime::now_utc()),
        "keepDays": KEEP_DAYS,
    }))
}

async fn view(op: HostCall) -> Result<Value> {
    overview(&op.state)
}

/// Saves what happens every night: `{ policy, expectedRevision }`.
async fn save_night(op: HostCall) -> Result<Value> {
    let next = op.policy(&night(&op.state)?)?;
    save(&op.state, FILE, &next)?;
    overview(&op.state)
}

fn turn(kind: &'static str, total: usize) -> Result<Turn> {
    PLACE.take(kind, total).ok_or_else(|| {
        refused(
            ErrorCode::Conflict,
            "repair_busy",
            "the repair center is at work; try again when it is done",
        )
    })
}

/// Looks at one area, or at all of them, in the background.
async fn check(op: HostCall) -> Result<Value> {
    let areas = match op.body["area"].as_str() {
        Some(name) => vec![Area::named(name)?],
        None => AREAS.to_vec(),
    };
    let turn = turn("check", areas.len())?;
    let state = op.state.clone();
    tokio::spawn(async move { look_at(&state, &turn, &areas, true).await });
    overview(&op.state)
}

async fn look_at(state: &Arc<AgentAppState>, turn: &Turn, areas: &[Area], asked: bool) {
    for (done, area) in areas.iter().enumerate() {
        turn.at(area.name(), done);
        look(state, *area, asked).await;
    }
}

/// Repairs `{ area, steps }` in the background: the steps by their ids, or without them every
/// step that is safe by itself.
async fn apply(op: HostCall) -> Result<Value> {
    let area = Area::named(op.body["area"].as_str().unwrap_or_default())?;
    let found = Found::read(area)?;
    let wanted: Option<Vec<&str>> = op.body["steps"]
        .as_array()
        .map(|ids| ids.iter().filter_map(Value::as_str).collect());
    let takes = |s: &&Step| match &wanted {
        Some(ids) => ids.contains(&s.id.as_str()),
        None => s.chosen && s.can,
    };
    let steps: Vec<Step> = found.steps.iter().filter(takes).cloned().collect();
    if wanted.is_some_and(|ids| ids.len() != steps.len()) {
        return Err(refused(
            ErrorCode::Conflict,
            "steps_changed",
            "this area was checked again since; load the list and choose again",
        ));
    }
    if steps.is_empty() || steps.iter().any(|s| !s.can) {
        return Err(invalid(
            "nothing_to_repair",
            "there is nothing here that this server can repair",
        ));
    }
    let turn = turn("repair", steps.len())?;
    turn.at(area.name(), 0);
    let (state, actor) = (op.state.clone(), op.caller.actor.clone());
    tokio::spawn(async move { repair(&state, &turn, area, steps, &actor).await });
    overview(&op.state)
}

/// Why a repair stays, in words: nobody reads a list for this one.
fn not_undone(mut e: XpanelError) -> XpanelError {
    match reason_of(&e).as_str() {
        "gone" => e.message = "what was repaired is no longer there".to_owned(),
        "place_taken" => e.message = "another file has taken its place".to_owned(),
        "files_changed" => {
            e.message = "the files changed since the repair, so they stay as they are".to_owned();
        }
        _ => {}
    }
    e
}

/// Takes one repair back: `{ id }`.
async fn undo(op: HostCall) -> Result<Value> {
    let id = op.body["id"].as_str().unwrap_or_default();
    let _turn = turn("repair", 1)?;
    let mut all = history()?;
    let gone = || {
        refused(
            ErrorCode::NotFound,
            "unknown_repair",
            "this repair can no longer be taken back",
        )
    };
    let at = all.iter().position(|d| d.id == id).ok_or_else(gone)?;
    let entry = &all[at];
    if entry.undone_at.is_some() {
        return Err(gone());
    }
    let back = match entry.undo.clone().ok_or_else(gone)? {
        Undo::Record { zone, record } => dns::put_back(&op.state, &zone, &record).await,
        Undo::Files => folders::put_back(&kept(id)).await,
        Undo::Trash { account, trash_id } => space::put_back(&op.state, &account, &trash_id).await,
    };
    back.map_err(not_undone)?;
    all[at].undone_at = Some(iso(OffsetDateTime::now_utc()));
    let (state, area) = (op.state.clone(), all[at].area);
    write_history(all)?;
    // The area shows again what was repaired, once somebody or the night looks.
    if area == Area::Dns {
        look(&state, area, false).await;
    }
    overview(&op.state)
}

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    const BASE: &str = "/host/repair";
    Router::new()
        .route(&format!("{BASE}/areas"), call::get(view))
        .route(&format!("{BASE}/night"), call::post(save_night))
        .route(&format!("{BASE}/check"), call::post(check))
        .route(&format!("{BASE}/apply"), call::post(apply))
        .route(&format!("{BASE}/undo"), call::post(undo))
}

// ---- The night and the alerts -----------------------------------------------------------------

/// Copies older than [`KEEP_DAYS`] go, and with them the way back.
fn forget_old() -> Result<()> {
    let end = iso(OffsetDateTime::now_utc() - Duration::days(KEEP_DAYS));
    let mut all = history()?;
    for old in all.iter_mut().filter(|d| d.at < end) {
        old.undo = None;
        let folder = kept(&old.id);
        match std::fs::remove_dir_all(&folder) {
            Err(e) if folder.exists() => {
                tracing::warn!(repair = %old.id, error = %e, "kept copy not removed");
            }
            _ => old.kept = None,
        }
    }
    write_history(all)
}

/// The night looks at every area and does what the operator chose for it.
pub(crate) async fn nightly(state: &Arc<AgentAppState>) -> Result<()> {
    forget_old()?;
    let night = night(state)?;
    if !(night.check || night.folders || night.space) {
        return Ok(());
    }
    let Ok(turn) = turn("check", AREAS.len()) else {
        return Ok(());
    };
    let state = state.clone();
    tokio::spawn(async move {
        let wanted: Vec<Area> = AREAS
            .into_iter()
            .filter(|a| match a {
                Area::Folders => night.check || night.folders,
                Area::Space => night.check || night.space,
                _ => night.check,
            })
            .collect();
        look_at(&state, &turn, &wanted, false).await;
        for area in wanted {
            let steps = Found::read(area).unwrap_or_default().steps;
            let steps: Vec<Step> = steps.into_iter().filter(|s| night.takes(s)).collect();
            if !steps.is_empty() {
                repair(&state, &turn, area, steps, "system").await;
            }
        }
    });
    Ok(())
}

/// What customers feel now and nobody repaired yet, as area and thing, for the alerts.
pub(crate) fn needs() -> Vec<(&'static str, String)> {
    let mut all = Vec::new();
    for area in AREAS {
        let found = Found::read(area).unwrap_or_default();
        let now = found.steps.into_iter().filter(|s| s.need == Need::Now);
        all.extend(now.map(|s| (area.name(), s.what)));
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(needs: &[Need]) -> Found {
        let steps = needs.iter().map(|n| Step::new("k", format!("{n:?}"), *n));
        Found {
            checked_at: Some("2026-12-30T02:00:00Z".to_owned()),
            ..Found::new(steps.collect(), Value::Null)
        }
    }

    #[test]
    fn an_area_is_as_pressing_as_its_most_pressing_step() {
        assert_eq!(Found::default().state(), "unread");
        assert_eq!(found(&[]).state(), "good");
        assert_eq!(found(&[Need::Offer]).state(), "offer");
        assert_eq!(found(&[Need::Offer, Need::Soon]).state(), "soon");
        assert_eq!(found(&[Need::Soon, Need::Now]).state(), "now");
    }

    #[test]
    fn the_night_does_only_what_was_chosen_and_fills_again() {
        let step = |kind: &str, what: &str| Step::new(kind, what, Need::Soon);
        let all = Night {
            check: true,
            updates: true,
            updates_hour: 4,
            folders: true,
            space: true,
        };
        let takes = |kind, what| all.takes(&step(kind, what));
        assert!(takes("files-owner", "alice"));
        assert!(takes("logs", "web") && takes("kernels", ""));
        // Sign-in and mail logs, customers' files and everything else wait for a person.
        assert!(!takes("logs", "system") && !takes("trash", "alice"));
        assert!(!takes("updates-other", "") && !takes("table-repair", "a.b"));
        // Those have an hour of their own.
        assert!(!takes("updates-security", ""));
    }

    #[test]
    fn a_choice_saved_before_the_hour_existed_keeps_its_updates() {
        let saved = json!({ "check": true, "updates": true, "folders": false, "space": false });
        let night: Night = serde_json::from_value(saved.clone()).unwrap();
        assert!(night.updates && night.updates_hour == 4);
        assert_eq!(serde_json::to_value(&night).unwrap(), saved);
    }

    #[test]
    fn a_long_history_forgets_only_what_keeps_nothing() {
        let done = |n: usize, kept: bool, undo: bool| {
            let mut row = json!({ "id": n.to_string(), "at": "", "actor": "", "area": "dns",
                "kind": "k", "what": "" });
            if kept {
                row["kept"] = json!("/kept");
            }
            if undo {
                row["undo"] = json!({ "kind": "files" });
            }
            serde_json::from_value::<Done>(row).unwrap()
        };
        let mut all: Vec<Done> = (0..HISTORY + 9)
            .map(|n| done(n, n == HISTORY + 3, n == HISTORY + 5))
            .collect();
        shorten(&mut all);
        assert_eq!(all.len(), HISTORY + 2);
        let last: Vec<&str> = all[HISTORY..].iter().map(|d| d.id.as_str()).collect();
        assert_eq!(last, ["203", "205"]);
        all[HISTORY + 1].undone_at = Some(String::new());
        shorten(&mut all);
        assert_eq!(all.len(), HISTORY + 1, "what was taken back keeps nothing");
    }

    #[test]
    fn a_step_keeps_its_name_over_two_looks() {
        let step = Step::new("files-owner", "alice", Need::Soon);
        assert_eq!(step.id, "files-owner:alice");
        assert!(step.chosen && !Step::new("trash", "a", Need::Offer).chosen);
        let back: Step = serde_json::from_value(json!(step)).unwrap();
        assert_eq!(back, step);
    }
}
