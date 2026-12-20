//! Only a granted, versioned action can reach the operating system.
mod actions;
mod assessment;
mod collect;
mod delegation;
mod dispatch;
mod evidence;
mod hermes;
mod insights;
mod ledger;
mod native;
mod profiles;
mod provisioning;
mod schedule;
use crate::AppState;
use crate::routes::{
    ApiError, CallerContext, ensure_no_query, json_response, reader_locale,
    xwhm::require_root_admin,
};
use crate::session::{RequestMeta, sha256_hex};
use actions::{unavailable, unverified};
use assessment::{Endpoint, Summary};
use axum::{
    Extension,
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, Method},
    response::Response,
};
use dispatch::{Actor, Plan};
use ledger::{Entry, Ledger, Mode, Review, Rule, Undo};
pub(crate) use schedule::spawn;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use uuid::Uuid;
use xpanel_core::{AuditOutcome, EntryPoint, ErrorCode};

const MAX_ACTIONS: usize = 96;
const FIXED: &[(&str, &str)] = &[
    ("rebuild-index", "changes"),
    ("linux-health", "infrastructure"),
    ("hermes-review", "predictive"),
    ("backup", "backup"),
    ("local-backup", "backup"),
    ("verify-archive", "backup"),
    ("panel-certificate", "tls-dns"),
    ("renew-panel-tls", "tls-dns"),
    ("quarantine-temp", "infrastructure"),
    ("archive-logs", "logs"),
    ("repair:dpkg-configure", "infrastructure"),
    ("repair:apt-fix-broken", "infrastructure"),
    ("repair:dnf-cache-refresh", "infrastructure"),
    ("analyze-logs", "logs"),
    ("forecast-capacity", "predictive"),
    ("audit-changes", "changes"),
    ("review-security", "security"),
    ("review-accounts", "accounts"),
    ("assess-performance", "performance"),
];

fn now() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}
fn module(action: &str) -> Option<&'static str> {
    FIXED
        .iter()
        .find(|(id, _)| *id == action)
        .map(|(_, m)| *m)
        .or_else(|| native::module(action))
        .or_else(|| actions::valid(action).then_some("infrastructure"))
}
/// Fixed action identifiers for the local installer. Service capabilities come from xWHM.
pub fn ops_action_ids() -> BTreeSet<&'static str> {
    FIXED
        .iter()
        .map(|(id, _)| *id)
        .chain(native::ACTIONS.iter().copied())
        .collect()
}
fn catalog(state: &AppState) -> BTreeSet<&str> {
    ops_action_ids()
        .into_iter()
        .chain(state.config.ops_actions.iter().map(String::as_str))
        .collect()
}
fn inverse(id: &str) -> Option<String> {
    let (verb, unit) = id.split_once(':')?;
    match verb {
        "enable" => Some(format!("disable:{unit}")),
        "disable" => Some(format!("enable:{unit}")),
        _ => None,
    }
}

fn trigger(id: &str) -> &'static str {
    if insights::valid(id)
        || matches!(
            id,
            "panel-certificate"
                | "linux-health"
                | "hermes-review"
                | "verify-archive"
                | "mail-check"
                | "flood-check"
                | "drift-check"
                | "log-rotation-check"
        )
    {
        "scheduled"
    } else if matches!(
        id,
        "local-backup"
            | "mail-retry"
            | "restore-missing-config"
            | "renew-panel-tls"
            | "quarantine-temp"
    ) || id.starts_with("restart:")
    {
        "condition"
    } else {
        "request"
    }
}

pub(crate) fn enabled(state: &AppState, caller: &CallerContext) -> bool {
    state.config.ops_assistant
        && state.entry_point() == Some(EntryPoint::Xwhm)
        && caller.is_root()
        && caller.mfa_verified
        && !caller.force_password_change
        && caller.session_id.is_some()
        && caller.team.is_none()
        && caller.impersonator.is_none()
        && caller.api_token_id.is_none()
        && !caller.cli_peer
}

pub(crate) fn grants(raw: &str) -> Vec<String> {
    let mut ids: Vec<_> = raw.split(',').map(str::trim).map(str::to_owned).collect();
    if ids.len() > MAX_ACTIONS || !ids.iter().all(|id| module(id).is_some()) {
        return Vec::new();
    }
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn denied() -> ApiError {
    ApiError::unchanged(ErrorCode::Forbidden, "operation unavailable")
}
fn conflict() -> ApiError {
    ApiError::unchanged(ErrorCode::Conflict, "review the operation again")
}
async fn authorize(
    state: &AppState,
    headers: &HeaderMap,
    meta: &RequestMeta,
    query: Option<&str>,
    method: Method,
) -> Result<CallerContext, ApiError> {
    let caller = require_root_admin(
        state,
        headers,
        Some(meta),
        &method,
        meta.path.as_deref().unwrap_or_default(),
        "server.ops",
    )
    .await?;
    if !enabled(state, &caller) {
        return Err(denied());
    }
    ensure_no_query(query, "operation unavailable")?;
    Ok(caller)
}

fn session(caller: &CallerContext) -> Result<String, ApiError> {
    Ok(sha256_hex(caller.session_id.as_deref().ok_or_else(denied)?))
}

async fn measurements(state: &AppState, book: &Ledger, https: bool) -> Summary {
    let mut summary = collect::collect(state, https).await;
    // A configured certificate is not evidence that an HTTPS request succeeded.
    let rule = book.rule(state, "panel-certificate");
    if rule.mode.executable()
        && let Some(e) = book
            .history
            .iter()
            .find(|e| e.action == "panel-certificate")
        && e.status == "completed"
        && e.mode == rule.mode
        && e.revision == rule.revision
        && (0..=300).contains(&summary.measured_at.saturating_sub(e.at))
        && let Some(mask) = e.metrics["listeners"].as_u64()
    {
        for (i, p) in [&mut summary.xpanel, &mut summary.xwhm, &mut summary.xmail]
            .into_iter()
            .enumerate()
        {
            if mask & (1 << i) != 0 {
                p.expires_at = e.metrics["expiresAt"].as_i64();
                p.observed_at = Some(e.at)
            }
        }
    }
    summary
}

pub(crate) async fn report(
    State(state): State<AppState>,
    headers: HeaderMap,
    Extension(meta): Extension<RequestMeta>,
    RawQuery(q): RawQuery,
) -> Result<Response, ApiError> {
    let caller = authorize(&state, &headers, &meta, q.as_deref(), Method::GET).await?;
    let book = Ledger::load(&state).await?;
    let (policies, pending, history) = book.views(&state, &session(&caller)?);
    let summary = measurements(
        &state,
        &book,
        meta.trusted_ingress && meta.is_tls && meta.cli_peer.is_none(),
    )
    .await;
    let assessment =
        assessment::assess(&summary, now(), &assessment::Local(reader_locale(&headers)));
    let actions: Vec<_> = state
        .config
        .ops_actions
        .iter()
        .filter(|a| book.rule(&state, a).mode.executable())
        .collect();
    let hermes = delegation::status(&state, &book, summary.measured_at).await;
    Ok(json_response(
        json!({"summary":summary,"overall":assessment.overall,"checks":assessment.checks,
        "explanation":assessment.explanation,"actions":actions,"policies":policies,"pending":pending,"history":history,
        "hermes":hermes,"profile":profiles::current(&state, &book)}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    action: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    action: String,
    mode: Mode,
    revision: u64,
    confirm: String,
    #[serde(
        rename = "scheduleProposals",
        default,
        deserialize_with = "proposal_flag"
    )]
    schedule_proposals: Option<bool>,
}

// Missing is allowed. Explicit null must not be interpreted as a scheduling decision.
fn proposal_flag<'de, D: serde::Deserializer<'de>>(value: D) -> Result<Option<bool>, D::Error> {
    bool::deserialize(value).map(Some)
}

impl Change {
    fn apply(&self, old: &Rule, actor: &Actor<'_>) -> Result<(Rule, Entry), ApiError> {
        let conditional = trigger(&self.action) == "condition";
        let approval = conditional && self.mode == Mode::Approval;
        if self.schedule_proposals.is_some() && !approval {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "operation unavailable",
            ));
        }
        let previous = old.proposals_scheduled(&self.action);
        if self.revision != old.revision
            || (old.revision != 0
                && self.mode == old.mode
                && self.schedule_proposals.is_none_or(|on| on == previous))
        {
            return Err(conflict());
        }
        let rule = Rule {
            mode: self.mode,
            revision: self.revision.checked_add(1).ok_or_else(conflict)?,
            operator: if self.mode == Mode::Suggestion
                || (approval && self.schedule_proposals != Some(true))
            {
                String::new()
            } else {
                actor.principal.to_owned()
            },
            locale: actor.locale,
        };
        let mut entry = Entry::new(&self.action, &rule, "policy");
        entry.previous = Some(old.mode);
        if conditional && (old.mode == Mode::Approval || self.mode == Mode::Approval) {
            entry.metrics = json!({
                "previousProposals": previous,
                "scheduledProposals": rule.proposals_scheduled(&self.action),
            });
        }
        Ok((rule, entry))
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Run {
    action: String,
    revision: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Approval {
    preview: Uuid,
    confirm: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reject {
    preview: Uuid,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Revert {
    id: Uuid,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Acknowledge {
    id: Uuid,
    confirm: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cycle {}

fn parse<T: serde::de::DeserializeOwned>(bytes: &Bytes) -> Result<T, ApiError> {
    serde_json::from_slice(bytes)
        .map_err(|_| ApiError::unchanged(ErrorCode::Validation, "operation unavailable"))
}
fn permit(state: &AppState, book: &Ledger, action: &str) -> Result<Rule, ApiError> {
    let rule = book.rule(state, action);
    if !rule.mode.executable() {
        return Err(denied());
    }
    if book.blocked(action) {
        return Err(conflict());
    }
    Ok(rule)
}

async fn audit(
    state: &AppState,
    actor: &Actor<'_>,
    action: &str,
    event: &str,
    id: Uuid,
    mode: Mode,
    policy_metrics: Option<&Value>,
) -> Result<(), ApiError> {
    let mut detail = std::collections::BTreeMap::from([
        ("decision".into(), json!(id)),
        ("mode".into(), json!(mode)),
    ]);
    if let Some(metrics) = policy_metrics {
        for key in ["previousProposals", "scheduledProposals"] {
            if let Some(value) = metrics[key].as_bool() {
                detail.insert(key.into(), json!(value));
            }
        }
    }
    state
        .emit_audit(
            xpanel_db::NewAuditEntry {
                actor: actor.name.to_owned(),
                principal_id: Some(actor.principal.to_owned()),
                action: format!("ops.{event}"),
                target: format!("host:{action}"),
                detail,
                outcome: if matches!(event, "unconfirmed" | "unavailable") {
                    AuditOutcome::Failed
                } else {
                    AuditOutcome::Ok
                },
                ip: None,
            },
            None,
        )
        .await
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Policy {
    Single(Change),
    All(profiles::Selection),
}

async fn policy(
    state: &AppState,
    actor: &Actor<'_>,
    book: &mut Ledger,
    selection: Policy,
) -> Result<Value, ApiError> {
    let response = match selection {
        Policy::Single(change) => record_policy(state, actor, book, change).await?,
        Policy::All(selection) => selection.apply(state, actor, book).await?,
    };
    book.save(state).await?;
    Ok(response)
}

async fn record_policy(
    state: &AppState,
    actor: &Actor<'_>,
    book: &mut Ledger,
    change: Change,
) -> Result<Value, ApiError> {
    if change.confirm != change.action
        || !state.config.ops_actions.contains(&change.action)
        || module(&change.action).is_none()
    {
        return Err(denied());
    }
    let (rule, entry) = change.apply(&book.rule(state, &change.action), actor)?;
    let action = change.action;
    let response = json!({"action":action,"mode":rule.mode,"revision":rule.revision,
        "proposalsScheduled":rule.proposals_scheduled(&action)});
    audit(
        state,
        actor,
        &action,
        "policy",
        entry.id,
        rule.mode,
        Some(&entry.metrics),
    )
    .await?;
    let cancel: Vec<_> = book
        .pending
        .iter()
        .filter(|p| {
            p.action == action
                // A model review binds the full grant list, including suggestion-only choices.
                || p.action == "hermes-review"
                || p.undo.is_some_and(|id| {
                    book.history
                        .iter()
                        .any(|e| e.id == id && e.action == action)
                })
        })
        .cloned()
        .collect();
    for p in cancel {
        book.pending.retain(|item| item.id != p.id);
        let mut event = Entry::new(&p.action, &book.rule(state, &p.action), "revoked");
        event.id = p.id;
        book.record(event)?;
    }
    book.record(entry)?;
    book.policies.insert(action, rule);
    Ok(response)
}

fn rollback(book: &Ledger, state: &AppState, id: Uuid) -> Result<Undo, ApiError> {
    let source = book
        .history
        .iter()
        .find(|e| e.id == id)
        .ok_or_else(conflict)?;
    permit(state, book, &source.action)?;
    let undo = source.rollback.clone().ok_or_else(conflict)?;
    permit(state, book, &undo.action)?;
    Ok(undo)
}

async fn queue(
    state: &AppState,
    actor: &Actor<'_>,
    book: &mut Ledger,
    action: &str,
    owner: Option<String>,
    undo: Option<Uuid>,
) -> Result<Value, ApiError> {
    let rule = permit(state, book, action)?;
    if rule.mode != Mode::Approval && undo.is_none() {
        return Err(denied());
    }
    let snapshot = undo.map(|id| rollback(book, state, id)).transpose()?;
    let (plan, impact) =
        dispatch::prepare(state, actor, action, snapshot.as_ref().map(|u| &u.snapshot)).await?;
    let at = now();
    let review = Review {
        id: Uuid::new_v4(),
        owner: owner.clone(),
        action: action.to_owned(),
        revision: rule.revision,
        digest: plan.digest()?,
        impact,
        created: at,
        expires: at + if owner.is_some() { 60 } else { 3600 },
        undo,
    };
    book.pending
        .retain(|p| p.owner != owner || p.action != action);
    if book.pending.len() >= 64 {
        return Err(unavailable());
    }
    audit(state, actor, action, "queued", review.id, rule.mode, None).await?;
    let view = review.view(owner.as_deref().unwrap_or_default());
    book.pending.push(review);
    book.save(state).await?;
    Ok(view)
}

async fn perform(
    state: &AppState,
    actor: &Actor<'_>,
    book: &mut Ledger,
    action: &str,
    plan: Plan,
    approved: Option<&Review>,
) -> Result<Value, ApiError> {
    let mut result = perform_one(state, actor, book, action, plan, approved).await?;
    if action == "hermes-review" {
        delegation::follow(state, actor, book, &mut result).await?;
    }
    Ok(result)
}

async fn perform_one(
    state: &AppState,
    actor: &Actor<'_>,
    book: &mut Ledger,
    action: &str,
    plan: Plan,
    approved: Option<&Review>,
) -> Result<Value, ApiError> {
    let rule = permit(state, book, action)?;
    let mut entry = Entry::new(action, &rule, "running");
    if let Some(p) = approved {
        if p.expires <= now()
            || p.digest != plan.digest()?
            || p.action != action
            || !p.current(&rule)
        {
            return Err(conflict());
        }
        entry.id = p.id;
        entry.undo_of = p.undo;
        book.pending.retain(|item| item.id != p.id);
    } else if rule.mode != Mode::Automatic {
        return Err(denied());
    }
    let id = entry.id;
    audit(
        state,
        actor,
        action,
        if approved.is_some() {
            "approved"
        } else {
            "automatic"
        },
        id,
        rule.mode,
        None,
    )
    .await?;
    // Commit the single-use claim before touching the host. A crash or dropped
    // request leaves a durable block until a human checks the actual outcome.
    book.record(entry.clone())?;
    book.checked.insert(action.to_owned(), now());
    book.save(state).await?;
    let result = dispatch::execute(state, actor, action, plan).await;
    let read_only = insights::valid(action)
        || action.ends_with("-check")
        || matches!(
            action,
            "panel-certificate" | "verify-archive" | "linux-health" | "hermes-review"
        );
    let status = match &result {
        Ok(done) => done.status,
        Err(_) if read_only => "unavailable",
        Err(_) => "unconfirmed",
    };
    audit(state, actor, action, status, id, rule.mode, None)
        .await
        .map_err(|_| unverified())?;
    entry.at = now();
    entry.status = status.into();
    if let Ok(ref done) = result {
        if action == "local-backup" && done.status == "completed" {
            book.last_local_copy = Some(entry.at);
        }
        entry.metrics = done.metrics.clone();
        entry.advice = done.advice.clone();
        if let Some(source) = entry.undo_of {
            if let Some(prev) = book.history.iter_mut().find(|e| e.id == source) {
                // Traffic changes remain provisional until the confirmation window closes.
                if !native::reversible_traffic(action) || done.status == "completed" {
                    prev.rollback = None;
                }
                if done.status == "completed" {
                    prev.status = "rolled-back".into()
                }
            }
        } else {
            for older in &mut book.history {
                // Each quarantined inode has its own independent inverse.
                if (older.action == action && action != "quarantine-temp")
                    || inverse(action).as_deref() == Some(&older.action)
                {
                    older.rollback = None
                }
            }
            entry.rollback = done.rollback.clone();
        }
    }
    book.history[0] = entry;
    book.save(state).await.map_err(|_| unverified())?;
    match result {
        Ok(done) => Ok(json!({"status":done.status,"metrics":done.metrics})),
        Err(err) if read_only => Err(err),
        Err(_) => Err(unverified()),
    }
}

pub(crate) async fn command(
    State(state): State<AppState>,
    Path(command): Path<String>,
    headers: HeaderMap,
    Extension(meta): Extension<RequestMeta>,
    RawQuery(q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    let caller = authorize(&state, &headers, &meta, q.as_deref(), Method::POST).await?;
    let owner = session(&caller)?;
    let actor = Actor {
        owner: Some(&owner),
        principal: caller.principal_id(),
        name: caller.username(),
        locale: reader_locale(&headers),
        web: Some((&headers, &meta)),
    };
    let _guard = state.ops_lock.try_lock().map_err(|_| conflict())?;
    let mut book = Ledger::load(&state).await?;
    let out = match command.as_str() {
        "policy" => policy(&state, &actor, &mut book, parse(&body)?).await?,
        "cycle" => {
            let _: Cycle = parse(&body)?;
            schedule::cycle(&state, &mut book, Some(&actor)).await?
        }
        "preview" => {
            let Selection { action } = parse(&body)?;
            queue(
                &state,
                &actor,
                &mut book,
                &action,
                Some(owner.clone()),
                None,
            )
            .await?
        }
        "rollback" => {
            let Revert { id } = parse(&body)?;
            let undo = rollback(&book, &state, id)?;
            queue(
                &state,
                &actor,
                &mut book,
                &undo.action,
                Some(owner.clone()),
                Some(id),
            )
            .await?
        }
        "reject" => {
            let Reject { preview } = parse(&body)?;
            let at = book
                .pending
                .iter()
                .position(|p| p.id == preview && p.matches(&owner))
                .ok_or_else(conflict)?;
            let p = book.pending.remove(at);
            let rule = book.rule(&state, &p.action);
            audit(&state, &actor, &p.action, "rejected", p.id, rule.mode, None).await?;
            let mut entry = Entry::new(&p.action, &rule, "rejected");
            entry.id = p.id;
            book.checked.insert(p.action, now());
            book.record(entry)?;
            book.save(&state).await?;
            json!({"status":"rejected"})
        }
        "execute" => {
            let Approval { preview, confirm } = parse(&body)?;
            let rule = permit(&state, &book, &confirm)?;
            let review = book
                .pending
                .iter()
                .find(|p| {
                    p.id == preview && p.action == confirm && p.matches(&owner) && p.current(&rule)
                })
                .cloned()
                .ok_or_else(conflict)?;
            if review.owner.is_none()
                && !schedule::condition(&state, &Actor { web: None, ..actor }, &confirm, &book)
                    .await?
            {
                return Err(conflict());
            }
            let undo = review
                .undo
                .map(|id| rollback(&book, &state, id))
                .transpose()?;
            let (plan, _) =
                dispatch::prepare(&state, &actor, &confirm, undo.as_ref().map(|u| &u.snapshot))
                    .await?;
            perform(&state, &actor, &mut book, &confirm, plan, Some(&review)).await?
        }
        "run" => {
            let Run { action, revision } = parse(&body)?;
            let rule = permit(&state, &book, &action)?;
            if rule.mode != Mode::Automatic {
                return Err(denied());
            }
            if rule.revision != revision {
                return Err(conflict());
            }
            // Reject double submissions even when the first response was lost.
            if book.history.iter().any(|entry| {
                entry.action == action
                    && entry.revision == revision
                    && entry.mode == Mode::Automatic
                    && entry.status != "policy"
                    && now().saturating_sub(entry.at) < 60
            }) {
                return Err(conflict());
            }
            if trigger(&action) == "condition" {
                let worker = Actor { web: None, ..actor };
                if !schedule::due(&book, &action, now())
                    || !schedule::condition(&state, &worker, &action, &book).await?
                {
                    return Err(unavailable());
                }
            }
            let (plan, _) = dispatch::prepare(&state, &actor, &action, None).await?;
            perform(&state, &actor, &mut book, &action, plan, None).await?
        }
        "acknowledge" => {
            let Acknowledge { id, confirm } = parse(&body)?;
            let index = book
                .history
                .iter()
                .position(|e| {
                    e.id == id
                        && e.action == confirm
                        && matches!(e.status.as_str(), "unconfirmed" | "running" | "verify")
                })
                .ok_or_else(conflict)?;
            native::acknowledge_traffic(&state, &headers, &meta, &mut book.history, index).await?;
            let event = &mut book.history[index];
            audit(
                &state,
                &actor,
                &confirm,
                "acknowledged",
                id,
                event.mode,
                None,
            )
            .await?;
            event.status = "acknowledged".into();
            book.checked.insert(confirm, now());
            book.save(&state).await?;
            json!({"status":"acknowledged"})
        }
        _ => return Err(denied()),
    };
    Ok(json_response(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn operator() -> Actor<'static> {
        Actor {
            principal: "operator",
            name: "root",
            web: None,
            owner: None,
            locale: xpanel_core::Locale::En,
        }
    }

    fn approval() -> Rule {
        Rule {
            mode: Mode::Approval,
            revision: 0,
            operator: String::new(),
            locale: xpanel_core::Locale::En,
        }
    }

    #[test]
    fn conditional_proposal_schedule_requires_an_explicit_revision_checked_change() {
        let action = "mail-retry";
        let mut change: Change = serde_json::from_value(json!({
            "action":action,"mode":"approval","revision":0,"confirm":action,"scheduleProposals":true
        }))
        .unwrap();
        let (on, event) = change.apply(&approval(), &operator()).unwrap();
        assert_eq!(on.mode, Mode::Approval);
        assert_eq!(on.revision, 1);
        assert_eq!(on.operator, "operator");
        assert_eq!(event.previous, Some(Mode::Approval));
        assert_eq!(
            event.metrics,
            json!({"previousProposals":false,"scheduledProposals":true})
        );
        change.schedule_proposals = Some(false);
        assert!(change.apply(&on, &operator()).is_err()); // stale
        change.revision = on.revision;
        for flag in [None, Some(true)] {
            change.schedule_proposals = flag;
            assert!(change.apply(&on, &operator()).is_err());
        }
        change.schedule_proposals = Some(false);
        let (off, event) = change.apply(&on, &operator()).unwrap();
        assert_eq!(off.revision, 2);
        assert!(off.operator.is_empty());
        assert_eq!(
            event.metrics,
            json!({"previousProposals":true,"scheduledProposals":false})
        );
        change.revision = off.revision;
        change.schedule_proposals = event.metrics["previousProposals"].as_bool();
        let (restored, _) = change.apply(&off, &operator()).unwrap();
        assert!(restored.proposals_scheduled(action));
    }

    #[test]
    fn changing_modes_does_not_inherit_a_conditional_proposal_schedule() {
        let action = "mail-retry";
        let old = Rule {
            operator: "prior".into(),
            ..approval()
        };
        for mode in [Mode::Automatic, Mode::Suggestion, Mode::Denied] {
            let mut change: Change = serde_json::from_value(json!({
                "action":action,"mode":mode,"revision":0,"confirm":action
            }))
            .unwrap();
            let (next, exit) = change.apply(&old, &operator()).unwrap();
            if mode == Mode::Suggestion {
                assert!(next.operator.is_empty());
                assert!(!next.proposals_scheduled(action));
            } else {
                assert_eq!(next.operator, "operator");
            }
            assert_eq!(
                exit.metrics,
                json!({"previousProposals":true,"scheduledProposals":false})
            );
            change.revision = next.revision;
            change.mode = Mode::Approval;
            let (manual, enter) = change.apply(&next, &operator()).unwrap();
            assert!(manual.operator.is_empty());
            assert_eq!(
                enter.metrics,
                json!({"previousProposals":false,"scheduledProposals":false})
            );
            change.schedule_proposals = exit.metrics["previousProposals"].as_bool();
            let (restored, _) = change.apply(&next, &operator()).unwrap();
            assert!(restored.proposals_scheduled(action));
            assert_eq!(restored.operator, "operator");
        }
    }

    #[test]
    fn only_a_conditional_approval_accepts_a_boolean_proposal_flag() {
        for value in [Value::Null, json!(1), json!("true")] {
            assert!(
                serde_json::from_value::<Change>(json!({
                    "action":"mail-retry","mode":"approval","revision":0,
                    "confirm":"mail-retry","scheduleProposals":value
                }))
                .is_err()
            );
        }
        for (action, mode) in [
            ("mail-retry", Mode::Denied),
            ("mail-retry", Mode::Suggestion),
            ("mail-retry", Mode::Automatic),
            ("mail-check", Mode::Approval),
            ("backup", Mode::Approval),
        ] {
            let old = Rule {
                mode: if mode == Mode::Approval {
                    Mode::Denied
                } else {
                    Mode::Approval
                },
                ..approval()
            };
            for flag in [true, false] {
                let change: Change = serde_json::from_value(json!({
                    "action":action,"mode":mode,"revision":0,"confirm":action,"scheduleProposals":flag
                })).unwrap();
                assert!(change.apply(&old, &operator()).is_err());
            }
        }
    }

    #[test]
    fn one_invalid_grant_disables_all_execution() {
        for setting in [
            "",
            "backup,*",
            "rebuild-index,",
            "restart:*.service",
            "repair:any",
        ] {
            assert!(grants(setting).is_empty());
        }
        assert_eq!(
            grants("backup, rebuild-index,backup"),
            ["backup", "rebuild-index"]
        );
        let mut ids = (0..MAX_ACTIONS)
            .map(|n| format!("restart:host-{n}.service"))
            .collect::<Vec<_>>();
        assert_eq!(grants(&ids.join(",")).len(), MAX_ACTIONS);
        ids.push("backup".into());
        assert!(grants(&ids.join(",")).is_empty());
    }
    #[test]
    fn every_module_has_real_actions() {
        let ids = FIXED
            .iter()
            .map(|(id, _)| *id)
            .chain(native::ACTIONS.iter().copied())
            .collect::<BTreeSet<_>>();
        let modules = ids
            .iter()
            .map(|a| module(a).unwrap())
            .collect::<BTreeSet<_>>();
        assert_eq!(modules.len(), 10);
        assert!(ids.iter().all(|id| grants(id).len() == 1));
        assert_eq!(ids.len(), FIXED.len() + native::ACTIONS.len());
    }
}
