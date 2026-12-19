//! WHM Configuration Cluster: this server is the master of the linked nodes root chose as
//! members. A version is an immutable snapshot of chosen portable configuration files; a push
//! applies it to one member at a time through that member's own validators, and the member keeps
//! what each file held before, so a push can be rolled back there exactly. Only the master knows
//! its members; a member that leaves keeps what it received.
//!
//! Master: `server/cluster/state.json`. Member: `server/cluster/received.json`.
//! Both are mode 0600. A section is the raw saved file; `null` is a file on its defaults, and
//! rolling back to `null` removes the file rather than writing defaults.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_state::StateStore;

use crate::AppState;
use crate::routes::{ApiError, CallerContext};
use crate::server_nodes::{self as nodes, api, exact, host_of};
use crate::session::{now_iso_utc, sha256_hex};

const STATE: &str = "cluster/state.json";
const RECEIVED: &str = "cluster/received.json";
const APPLY_PATH: &str = "/api/server/nodes/peer/config/apply";
const ROLLBACK_PATH: &str = "/api/server/nodes/peer/config/rollback";
const MAX_VERSIONS: usize = 20;
const MAX_RECEIVED: usize = 20;
const MAX_MEMBERS: usize = 64;

type Api<T> = std::result::Result<T, ApiError>;

static LOCK: Mutex<()> = Mutex::new(());
/// Versions whose push this process drives now; a saved `pushing` outside it was interrupted.
static PUSHING: Mutex<BTreeSet<u64>> = Mutex::new(BTreeSet::new());

fn xp(e: XpanelError) -> ApiError {
    ApiError::from_xpanel(e)
}

fn invalid(message: &str) -> ApiError {
    ApiError::unchanged(ErrorCode::Validation, message)
}

/// A portable configuration file: nothing in it names an address, a certificate or a
/// credential of one server.
pub struct Section {
    pub id: &'static str,
    pub file: &'static str,
    pub mode: u32,
    pub valid: fn(&Value) -> bool,
}

pub const SECTIONS: [Section; 4] = [
    Section {
        id: "tweak-settings",
        file: crate::tweak_settings::FILE,
        mode: 0o640,
        valid: crate::tweak_settings::is_valid_file,
    },
    Section {
        id: "update-preferences",
        file: crate::UPDATE_PREFERENCES_FILE,
        mode: 0o600,
        valid: |v| update_preferences(v).is_ok() && v.as_object().is_some_and(|o| o.len() == 4),
    },
    Section {
        id: "maintenance-schedule",
        file: crate::server_network::MAINTENANCE,
        mode: 0o600,
        valid: crate::server_network::is_valid_maintenance_file,
    },
    Section {
        id: "sign-in-policy",
        file: "panel/sign-in-policy.json",
        mode: 0o600,
        valid: valid_sign_in_policy,
    },
];

fn section(id: &str) -> Option<&'static Section> {
    SECTIONS.iter().find(|s| s.id == id)
}

/// The update preferences as they are saved: tier, updates, security patches, major delay.
pub fn update_preferences(body: &Value) -> Result<Value> {
    let bad = |m: &str| XpanelError::new(ErrorCode::Validation, m);
    let tier = body
        .get("tier")
        .and_then(Value::as_str)
        .filter(|t| matches!(*t, "long-term" | "stable" | "release" | "current" | "edge"))
        .ok_or_else(|| bad("valid update tier is required"))?;
    let updates = body
        .get("updates")
        .and_then(Value::as_str)
        .filter(|u| matches!(*u, "automatic" | "manual"))
        .ok_or_else(|| bad("updates must be automatic or manual"))?;
    let security_patches = body
        .get("securityPatches")
        .and_then(Value::as_bool)
        .ok_or_else(|| bad("securityPatches boolean is required"))?;
    let major_delay_days = body
        .get("majorDelayDays")
        .and_then(Value::as_u64)
        .filter(|&d| d <= 365)
        .ok_or_else(|| bad("majorDelayDays must be between 0 and 365"))?;
    Ok(json!({
        "tier": tier,
        "updates": updates,
        "securityPatches": security_patches,
        "majorDelayDays": major_delay_days,
    }))
}

fn valid_sign_in_policy(v: &Value) -> bool {
    serde_json::from_value::<xpanel_state::types::SignInPolicyRecord>(v.clone()).is_ok_and(|r| {
        r.version == 1
            && xpanel_state::atomic::parse_iso_utc(&r.updated_at, "updatedAt").is_ok()
            && xpanel_state::validate::validate_sign_in_policy(&xpanel_state::types::SignInPolicy {
                lockout: r.lockout,
                password_strength: r.password_strength,
                session: r.session,
            })
            .is_ok()
    })
}

fn read_section(store: &StateStore, s: &Section) -> Result<Option<Value>> {
    store.server_settings().read_value_if_exists(s.file)
}

/// Writes one file to `next`, or back to no file at all.
fn write_section(store: &StateStore, s: &Section, next: Option<&Value>) -> Result<()> {
    match next {
        Some(v) => store
            .server_settings()
            .write_json_with_mode(s.file, v, s.mode),
        None => store.server_settings().remove(s.file),
    }
}

fn content_revision(v: Option<&Value>) -> String {
    sha256_hex(&serde_json::to_string(&v).unwrap_or_default())
}

pub fn digest_of(sections: &BTreeMap<String, Value>) -> String {
    let pairs: Vec<Value> = sections.iter().map(|(k, v)| json!([k, v])).collect();
    sha256_hex(&Value::Array(pairs).to_string())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Push {
    state: String,
    at: String,
    reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Version {
    number: u64,
    created_at: String,
    actor: String,
    note: String,
    sections: BTreeMap<String, Value>,
    digest: String,
    pushes: BTreeMap<String, Push>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Doc {
    version: u8,
    members: Vec<String>,
    next: u64,
    versions: Vec<Version>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Kept {
    before: Option<Value>,
    after: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Applied {
    master: String,
    version: u64,
    digest: String,
    applied_at: String,
    sections: BTreeMap<String, Kept>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Received {
    version: u8,
    applied: Vec<Applied>,
}

fn review(what: &str) -> XpanelError {
    XpanelError::with_detail(
        ErrorCode::PreconditionFailed,
        format!("the saved {what} needs review"),
        BTreeMap::from([("stateChanged".to_owned(), json!(false))]),
    )
}

fn read_doc(store: &StateStore) -> Result<Doc> {
    match store.server_settings().read_value_if_exists(STATE)? {
        None => Ok(Doc {
            version: 1,
            members: Vec::new(),
            next: 1,
            versions: Vec::new(),
        }),
        Some(raw) => serde_json::from_value::<Doc>(raw)
            .ok()
            .filter(|d| d.version == 1)
            .ok_or_else(|| review("cluster state")),
    }
}

fn read_received(store: &StateStore) -> Result<Received> {
    match store.server_settings().read_value_if_exists(RECEIVED)? {
        None => Ok(Received {
            version: 1,
            applied: Vec::new(),
        }),
        Some(raw) => serde_json::from_value::<Received>(raw)
            .ok()
            .filter(|d| d.version == 1)
            .ok_or_else(|| review("received cluster configuration")),
    }
}

fn change_doc<T>(store: &StateStore, step: impl FnOnce(&mut Doc) -> Result<T>) -> Result<T> {
    let _g = LOCK
        .lock()
        .map_err(|_| XpanelError::new(ErrorCode::ServiceUnavailable, "cluster lock"))?;
    let mut doc = read_doc(store)?;
    let out = step(&mut doc)?;
    store.server_settings().write_json(STATE, &doc)?;
    Ok(out)
}

fn change_received<T>(
    store: &StateStore,
    step: impl FnOnce(&mut Received) -> Result<T>,
) -> Result<T> {
    let _g = LOCK
        .lock()
        .map_err(|_| XpanelError::new(ErrorCode::ServiceUnavailable, "cluster lock"))?;
    let mut doc = read_received(store)?;
    let out = step(&mut doc)?;
    store.server_settings().write_json(RECEIVED, &doc)?;
    Ok(out)
}

fn is_pushing(number: u64) -> bool {
    PUSHING.lock().is_ok_and(|p| p.contains(&number))
}

/// `GET /api/server/cluster`: members among the linked nodes, and each version with the state
/// of its push to every member. A push this process no longer drives reads `interrupted`.
pub fn view(store: &StateStore) -> Result<Value> {
    let doc = read_doc(store)?;
    let links = nodes::nodes(store)?;
    let revision = sha256_hex(&json!([doc.members, doc.next]).to_string());
    let versions: Vec<Value> = doc
        .versions
        .iter()
        .rev()
        .map(|v| {
            let running = is_pushing(v.number);
            let pushes: BTreeMap<&String, Value> = v
                .pushes
                .iter()
                .map(|(id, p)| {
                    let state = if p.state == "pushing" && !running {
                        "interrupted"
                    } else {
                        p.state.as_str()
                    };
                    (id, json!({ "state": state, "at": p.at, "reason": p.reason }))
                })
                .collect();
            json!({
                "number": v.number, "createdAt": v.created_at, "actor": v.actor, "note": v.note,
                "digest": v.digest, "sections": v.sections.keys().collect::<Vec<_>>(), "pushes": pushes,
            })
        })
        .collect();
    Ok(json!({
        "revision": revision,
        "sections": SECTIONS.iter().map(|s| s.id).collect::<Vec<_>>(),
        "members": doc.members.iter().filter(|m| links.iter().any(|n| n["id"] == m.as_str())).collect::<Vec<_>>(),
        "nodes": links.iter().map(|n| json!({ "id": n["id"], "label": n["label"], "hostname": n["hostname"] })).collect::<Vec<_>>(),
        "versions": versions,
    }))
}

// ---- Migration: a destination pulls the source's settings ------------------------------------

/// `GET peer/config/export`: every portable section as this server holds it, for a node this
/// server granted migration to.
pub fn export(store: &StateStore, from: &Value) -> Api<Value> {
    let id = from["id"].as_str().unwrap_or_default();
    if !crate::migration_grants::view(store)
        .map_err(xp)?
        .contains_key(id)
    {
        return Err(api(
            ErrorCode::Forbidden,
            "this server has not granted migration to that node",
            Some("migration_grant_missing"),
        ));
    }
    let sections = SECTIONS
        .iter()
        .map(|s| {
            Ok((
                s.id.to_owned(),
                read_section(store, s)?.unwrap_or(Value::Null),
            ))
        })
        .collect::<Result<BTreeMap<String, Value>>>()
        .map_err(xp)?;
    Ok(json!({ "digest": digest_of(&sections), "sections": sections }))
}

/// The source's sections beside this server's, and what was last taken from that source.
pub fn compare(store: &StateStore, source: &Value, export: &Value) -> Api<Value> {
    let sections = export["sections"].as_object().cloned().unwrap_or_default();
    let rows = SECTIONS
        .iter()
        .map(|s| {
            let there = sections.get(s.id).filter(|v| !v.is_null());
            let here = read_section(store, s)?;
            Ok(json!({
                "id": s.id,
                "changed": content_revision(there) != content_revision(here.as_ref()),
                "valid": there.is_none_or(|v| (s.valid)(v)),
                "sourceDefault": there.is_none(),
            }))
        })
        .collect::<Result<Vec<_>>>()
        .map_err(xp)?;
    let id = source["id"].as_str().unwrap_or_default();
    let last = read_received(store)
        .map_err(xp)?
        .applied
        .last()
        .filter(|l| l.master == id)
        .map(|l| json!({ "version": l.version, "appliedAt": l.applied_at, "sections": l.sections.keys().collect::<Vec<_>>() }));
    Ok(json!({ "digest": export["digest"], "sections": rows, "lastApplied": last }))
}

/// Applies the chosen sections of the source's export here, kept for an exact rollback.
pub async fn take(
    state: &AppState,
    caller: &CallerContext,
    source: &Value,
    export: &Value,
    chosen: &[String],
) -> Api<Value> {
    let all = export["sections"].as_object().cloned().unwrap_or_default();
    let picked: BTreeMap<String, Value> = chosen
        .iter()
        .map(|id| {
            all.get(id)
                .map(|v| (id.clone(), v.clone()))
                .ok_or_else(|| invalid("a chosen section is not in the source's export"))
        })
        .collect::<Api<_>>()?;
    if picked.is_empty() {
        return Err(invalid("choose at least one section"));
    }
    let version = u64::try_from(crate::session::now_ms()).unwrap_or(1).max(1);
    let body = json!({ "version": version, "digest": digest_of(&picked), "sections": picked });
    let mut out = apply(state, caller, source, &body).await?;
    out["version"] = json!(version);
    Ok(out)
}

/// `PUT /api/server/cluster/members`: every new member must answer under the link credential.
pub async fn put_members(state: &AppState, caller: &CallerContext, body: &Value) -> Api<Value> {
    let store = &state.store;
    exact(body, &["members", "expectedRevision"], &[]).map_err(xp)?;
    let members: Vec<String> = body["members"]
        .as_array()
        .filter(|m| m.len() <= MAX_MEMBERS)
        .map(|m| {
            m.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .filter(|m: &Vec<String>| {
            m.len() == body["members"].as_array().map_or(0, Vec::len)
                && m.iter().collect::<BTreeSet<_>>().len() == m.len()
        })
        .ok_or_else(|| invalid("members must be a list of linked nodes"))?;
    if body["expectedRevision"] != view(store).map_err(xp)?["revision"] {
        return Err(ApiError::unchanged(
            ErrorCode::Conflict,
            "the cluster changed since it was read; reload before saving",
        ));
    }
    let current = read_doc(store).map_err(xp)?.members;
    for id in &members {
        let node = nodes::node(store, id).map_err(xp)?;
        if current.contains(id) {
            continue;
        }
        if let Err(e) = nodes::call_node(state, &node, "GET", nodes::IDENTITY_PATH, None).await {
            if nodes::reason_of(&e) == "auth_refused" {
                return Err(api(
                    ErrorCode::Forbidden,
                    "the node credential lacks the privileges a member needs",
                    Some("insufficient_privileges"),
                ));
            }
            return Err(e);
        }
    }
    let count = members.len();
    change_doc(store, |d| {
        d.members = members;
        Ok(())
    })
    .map_err(xp)?;
    nodes::audit(
        state,
        Some(caller),
        "cluster.members.saved",
        "server:cluster".to_owned(),
        json!({ "members": count }),
        true,
    )
    .await;
    view(store).map_err(xp)
}

/// `POST /api/server/cluster/versions`: a snapshot of the chosen files as they are saved here.
pub async fn create_version(state: &AppState, caller: &CallerContext, body: &Value) -> Api<Value> {
    let store = &state.store;
    exact(body, &["sections", "note"], &[]).map_err(xp)?;
    let ids: Vec<&str> = body["sections"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if ids.is_empty()
        || ids.len() != body["sections"].as_array().map_or(0, Vec::len)
        || ids.iter().collect::<BTreeSet<_>>().len() != ids.len()
    {
        return Err(invalid("choose at least one configuration section"));
    }
    let note = body["note"]
        .as_str()
        .filter(|n| n.chars().count() <= 200 && !n.chars().any(char::is_control))
        .ok_or_else(|| invalid("the note is one line of at most 200 characters"))?;
    let mut sections = BTreeMap::new();
    for id in &ids {
        let s = section(id).ok_or_else(|| {
            api(
                ErrorCode::Validation,
                "unknown configuration section",
                Some("section_unknown"),
            )
        })?;
        let raw = read_section(store, s).map_err(xp)?;
        if raw.as_ref().is_some_and(|v| !(s.valid)(v)) {
            let mut e = api(
                ErrorCode::PreconditionFailed,
                "a chosen file fails validation here; fix it before pushing",
                Some("section_invalid"),
            );
            e.detail.insert("section".to_owned(), json!(id));
            return Err(e);
        }
        sections.insert((*id).to_owned(), raw.unwrap_or(Value::Null));
    }
    let digest = digest_of(&sections);
    let number = change_doc(store, |d| {
        let number = d.next;
        d.next += 1;
        d.versions.push(Version {
            number,
            created_at: now_iso_utc(),
            actor: caller.username().to_owned(),
            note: note.to_owned(),
            sections,
            digest: digest.clone(),
            pushes: BTreeMap::new(),
        });
        let excess = d.versions.len().saturating_sub(MAX_VERSIONS);
        d.versions.drain(..excess);
        Ok(number)
    })
    .map_err(xp)?;
    nodes::audit(
        state,
        Some(caller),
        "cluster.version.created",
        format!("cluster-version:{number}"),
        json!({ "sections": ids, "digest": digest }),
        true,
    )
    .await;
    view(store).map_err(xp)
}

fn mark(store: &StateStore, number: u64, member: &str, state: &str, reason: Option<String>) {
    let _ = change_doc(store, |d| {
        if let Some(v) = d.versions.iter_mut().find(|v| v.number == number) {
            v.pushes.insert(
                member.to_owned(),
                Push {
                    state: state.to_owned(),
                    at: now_iso_utc(),
                    reason,
                },
            );
        }
        Ok(())
    });
}

/// `POST /api/server/cluster/versions/{n}/push`: starts the push and answers 202; members are
/// done one at a time, each marked before and after its call.
pub async fn push(
    state: &AppState,
    caller: &CallerContext,
    number: u64,
    body: &Value,
) -> Api<Value> {
    let store = &state.store;
    exact(body, &["members"], &[]).map_err(xp)?;
    let doc = read_doc(store).map_err(xp)?;
    let version = doc
        .versions
        .iter()
        .find(|v| v.number == number)
        .cloned()
        .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "cluster version not found"))?;
    let asked = body["members"]
        .as_array()
        .filter(|m| !m.is_empty() && m.len() <= MAX_MEMBERS)
        .ok_or_else(|| invalid("choose at least one member"))?;
    let mut chosen = Vec::new();
    for id in asked {
        let id = id.as_str().unwrap_or_default();
        if !doc.members.iter().any(|m| m == id) {
            return Err(api(
                ErrorCode::Validation,
                "only cluster members receive a push",
                Some("not_a_member"),
            ));
        }
        chosen.push(nodes::node(store, id).map_err(xp)?);
    }
    let claimed = PUSHING.lock().is_ok_and(|mut p| p.insert(number));
    if !claimed {
        return Err(ApiError::unchanged(
            ErrorCode::Conflict,
            "this version is being pushed",
        ));
    }
    nodes::audit(
        state,
        Some(caller),
        "cluster.push.started",
        format!("cluster-version:{number}"),
        json!({ "members": chosen.len() }),
        true,
    )
    .await;
    let (state2, caller2) = (state.clone(), caller.clone());
    let payload =
        json!({ "version": number, "digest": version.digest, "sections": version.sections });
    tokio::spawn(async move {
        for member in &chosen {
            let id = member["id"].as_str().unwrap_or_default();
            mark(&state2.store, number, id, "pushing", None);
            let outcome =
                nodes::call_node(&state2, member, "POST", APPLY_PATH, Some(payload.clone())).await;
            let reason = outcome.as_ref().err().map(nodes::reason_of);
            let applied = reason.is_none();
            mark(
                &state2.store,
                number,
                id,
                if applied { "applied" } else { "failed" },
                reason.clone(),
            );
            nodes::audit(
                &state2,
                Some(&caller2),
                if applied {
                    "cluster.push.applied"
                } else {
                    "cluster.push.failed"
                },
                host_of(member),
                json!({ "version": number, "reason": reason }),
                applied,
            )
            .await;
        }
        if let Ok(mut p) = PUSHING.lock() {
            p.remove(&number);
        }
    });
    view(store).map_err(xp)
}

/// `POST /api/server/cluster/versions/{n}/rollback`: the member restores what its files held
/// before this push; it refuses with `local_changes` unless root chose to overwrite.
pub async fn rollback_member(
    state: &AppState,
    caller: &CallerContext,
    number: u64,
    body: &Value,
) -> Api<Value> {
    let store = &state.store;
    exact(body, &["member", "overwrite"], &[]).map_err(xp)?;
    let (Some(member), Some(overwrite)) = (body["member"].as_str(), body["overwrite"].as_bool())
    else {
        return Err(invalid("a member and overwrite are required"));
    };
    let version = read_doc(store)
        .map_err(xp)?
        .versions
        .into_iter()
        .find(|v| v.number == number)
        .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "cluster version not found"))?;
    let node = nodes::node(store, member).map_err(xp)?;
    if !version.pushes.contains_key(member) {
        return Err(api(
            ErrorCode::PreconditionFailed,
            "this version was not pushed to that member",
            Some("not_pushed"),
        ));
    }
    nodes::call_node(
        state,
        &node,
        "POST",
        ROLLBACK_PATH,
        Some(json!({ "version": number, "overwrite": overwrite })),
    )
    .await?;
    mark(store, number, member, "rolled_back", None);
    nodes::audit(
        state,
        Some(caller),
        "cluster.push.rolled_back",
        host_of(&node),
        json!({ "version": number, "overwrite": overwrite }),
        true,
    )
    .await;
    view(store).map_err(xp)
}

// ---- Member side -------------------------------------------------------------------------------

/// Writes `items` in order; when one fails, the ones already written go back to `before` in
/// reverse order, so a failed push leaves the member as it was.
pub fn write_in_order<T>(items: &[T], mut write: impl FnMut(&T, bool) -> Result<()>) -> Result<()> {
    for (at, item) in items.iter().enumerate() {
        if let Err(e) = write(item, true) {
            for done in items[..at].iter().rev() {
                let _ = write(done, false);
            }
            return Err(e);
        }
    }
    Ok(())
}

struct Prepared {
    section: &'static Section,
    before: Option<Value>,
    next: Option<Value>,
}

/// `POST /api/server/nodes/peer/config/apply` from the master. Every file validates before the
/// first one changes, and what each held is saved before it does.
pub async fn apply(
    state: &AppState,
    caller: &CallerContext,
    master: &Value,
    body: &Value,
) -> Api<Value> {
    let store = &state.store;
    exact(body, &["version", "digest", "sections"], &[]).map_err(xp)?;
    let version = body["version"]
        .as_u64()
        .filter(|v| *v >= 1)
        .ok_or_else(|| invalid("a version is required"))?;
    let digest = body["digest"]
        .as_str()
        .filter(|d| nodes::is_hex64(d))
        .ok_or_else(|| invalid("a digest is required"))?;
    let incoming: BTreeMap<String, Value> = body["sections"]
        .as_object()
        .map(|o| o.clone().into_iter().collect())
        .ok_or_else(|| invalid("sections are required"))?;
    if digest_of(&incoming) != digest {
        return Err(api(
            ErrorCode::PreconditionFailed,
            "the pushed configuration does not match its digest",
            Some("digest_mismatch"),
        ));
    }
    let master_id = master["id"].as_str().unwrap_or_default();
    let received = read_received(store).map_err(xp)?;
    if received
        .applied
        .last()
        .is_some_and(|l| l.master == master_id && l.version == version && l.digest == digest)
    {
        return Ok(json!({ "applied": true, "repeated": true }));
    }
    let mut prepared = Vec::new();
    for (id, value) in &incoming {
        let s = section(id).ok_or_else(|| {
            let mut e = api(
                ErrorCode::PreconditionFailed,
                "this server does not know that configuration section",
                Some("section_unknown"),
            );
            e.detail.insert("section".to_owned(), json!(id));
            e
        })?;
        let next = Some(value.clone()).filter(|v| !v.is_null());
        if next.as_ref().is_some_and(|v| !(s.valid)(v)) {
            let mut e = api(
                ErrorCode::PreconditionFailed,
                "a pushed file fails validation here; nothing was changed",
                Some("section_invalid"),
            );
            e.detail.insert("section".to_owned(), json!(id));
            return Err(e);
        }
        prepared.push(Prepared {
            section: s,
            before: read_section(store, s).map_err(xp)?,
            next,
        });
    }
    // What each file held is saved first: a crash between files still leaves a way back.
    let entry = Applied {
        master: master_id.to_owned(),
        version,
        digest: digest.to_owned(),
        applied_at: now_iso_utc(),
        sections: prepared
            .iter()
            .map(|p| {
                (
                    p.section.id.to_owned(),
                    Kept {
                        before: p.before.clone(),
                        after: content_revision(p.next.as_ref()),
                    },
                )
            })
            .collect(),
    };
    change_received(store, |d| {
        d.applied.push(entry);
        let excess = d.applied.len().saturating_sub(MAX_RECEIVED);
        d.applied.drain(..excess);
        Ok(())
    })
    .map_err(xp)?;
    let written = write_in_order(&prepared, |p, forward| {
        write_section(
            store,
            p.section,
            if forward {
                p.next.as_ref()
            } else {
                p.before.as_ref()
            },
        )
    });
    if let Err(e) = written {
        let _ = change_received(store, |d| {
            d.applied.pop();
            Ok(())
        });
        return Err(xp(e));
    }
    nodes::audit(
        state,
        Some(caller),
        "cluster.config.applied",
        host_of(master),
        json!({ "version": version, "digest": digest, "sections": incoming.keys().collect::<Vec<_>>() }),
        true,
    )
    .await;
    Ok(json!({ "applied": true, "repeated": false }))
}

/// `POST /api/server/nodes/peer/config/rollback` from the master: only the newest push here can
/// go back, and a file changed since it refuses unless `overwrite`.
pub async fn rollback(
    state: &AppState,
    caller: &CallerContext,
    master: &Value,
    body: &Value,
) -> Api<Value> {
    let store = &state.store;
    exact(body, &["version", "overwrite"], &[]).map_err(xp)?;
    let (Some(version), Some(overwrite)) = (body["version"].as_u64(), body["overwrite"].as_bool())
    else {
        return Err(invalid("a version and overwrite are required"));
    };
    let latest = read_received(store)
        .map_err(xp)?
        .applied
        .last()
        .cloned()
        .filter(|l| l.master == master["id"].as_str().unwrap_or_default() && l.version == version)
        .ok_or_else(|| {
            api(
                ErrorCode::PreconditionFailed,
                "only the newest push on this server can be rolled back",
                Some("not_latest"),
            )
        })?;
    let mut restore = Vec::new();
    for (id, kept) in &latest.sections {
        let s = section(id).ok_or_else(|| {
            api(
                ErrorCode::PreconditionFailed,
                "this server no longer knows that configuration section",
                Some("section_unknown"),
            )
        })?;
        let current = read_section(store, s).map_err(xp)?;
        if content_revision(current.as_ref()) != kept.after && !overwrite {
            let mut e = api(
                ErrorCode::Conflict,
                "this server changed the file after the push",
                Some("local_changes"),
            );
            e.detail.insert("section".to_owned(), json!(id));
            return Err(e);
        }
        restore.push(Prepared {
            section: s,
            before: current,
            next: kept.before.clone(),
        });
    }
    write_in_order(&restore, |p, forward| {
        write_section(
            store,
            p.section,
            if forward {
                p.next.as_ref()
            } else {
                p.before.as_ref()
            },
        )
    })
    .map_err(xp)?;
    change_received(store, |d| {
        d.applied.pop();
        Ok(())
    })
    .map_err(xp)?;
    nodes::audit(
        state,
        Some(caller),
        "cluster.config.rolled_back",
        host_of(master),
        json!({ "version": version, "overwrite": overwrite }),
        true,
    )
    .await;
    Ok(json!({ "rolledBack": true }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_write_restores_the_written_files_in_reverse_order() {
        let mut log = Vec::new();
        let out = write_in_order(&[1, 2, 3, 4], |n, forward| {
            log.push((*n, forward));
            if *n == 3 && forward {
                return Err(XpanelError::new(ErrorCode::ServiceUnavailable, "disk"));
            }
            Ok(())
        });
        assert!(out.is_err());
        assert_eq!(
            log,
            vec![(1, true), (2, true), (3, true), (2, false), (1, false)]
        );
        let mut all = Vec::new();
        write_in_order(&["a", "b"], |n, f| {
            all.push((*n, f));
            Ok(())
        })
        .unwrap();
        assert_eq!(all, vec![("a", true), ("b", true)]);
    }

    #[test]
    fn the_digest_binds_every_section_and_value() {
        let a = BTreeMap::from([("tweak-settings".to_owned(), json!({ "x": 1 }))]);
        let mut b = a.clone();
        b.insert("sign-in-policy".to_owned(), Value::Null);
        assert_ne!(digest_of(&a), digest_of(&b));
        assert_eq!(digest_of(&a), digest_of(&a.clone()));
    }

    #[test]
    fn sections_validate_with_their_own_rules() {
        let prefs = section("update-preferences").unwrap();
        assert!((prefs.valid)(
            &json!({ "tier": "stable", "updates": "manual", "securityPatches": true, "majorDelayDays": 0 })
        ));
        assert!(!(prefs.valid)(
            &json!({ "tier": "stable", "updates": "manual", "securityPatches": true, "majorDelayDays": 0, "owner": "x" })
        ));
        assert!(!(prefs.valid)(&json!({ "tier": "nightly" })));
        let maint = section("maintenance-schedule").unwrap();
        assert!((maint.valid)(&json!({ "updater": "30 2 * * *" })));
        assert!(!(maint.valid)(&json!({ "updater": "30 2 * * 7" })));
        let tweaks = section("tweak-settings").unwrap();
        assert!((tweaks.valid)(&json!({})));
        assert!(!(tweaks.valid)(&json!({ "unknown.key": 1 })));
        assert!(!(section("sign-in-policy").unwrap().valid)(
            &json!({ "version": 1 })
        ));
        assert!(section("hostname").is_none());
    }
}
