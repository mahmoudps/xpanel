//! Timed evaluations use the granting root identity, never an HTTP credential.
//! The existing lifecycle writer fence and host permission checks still apply.
use super::{
    Actor, ApiError, AppState, Entry, Ledger, Mode, Rule, audit, dispatch, native, now, perform,
    queue, trigger, unavailable,
};
use serde_json::{Value, json};
use std::time::Duration;
use xpanel_core::EntryPoint;
use xpanel_db::repos::principals::{PrincipalKind, get_principal};

pub(crate) async fn spawn(state: AppState, mut shutdown: tokio::sync::watch::Receiver<bool>) {
    if !state.config.ops_assistant
        || state.config.ops_actions.is_empty()
        || state.config.offline_mode
        || !state
            .config
            .listeners
            .iter()
            .any(|l| l.entry_point == EntryPoint::Xwhm)
    {
        return;
    }
    // Publish the initial choices before serving the first dashboard. A lifecycle
    // barrier or an unavailable root leaves the ledger intact for the next tick.
    if state.config.ops_autonomous && tick(&state, false).await.is_err() {
        tracing::warn!("operations policy initialization deferred");
    }
    tokio::spawn(async move {
        let mut ticks = tokio::time::interval(Duration::from_secs(60));
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        ticks.tick().await;
        loop {
            tokio::select! {
                _=shutdown.changed()=>return,
                _=ticks.tick()=>{}
            }
            if *shutdown.borrow() {
                return;
            }
            if tick(&state, true).await.is_err() {
                tracing::warn!("operations evaluation unavailable")
            }
        }
    });
}

async fn tick(state: &AppState, evaluate: bool) -> Result<(), ApiError> {
    let Ok(_lock) = state.ops_lock.try_lock() else {
        return Ok(());
    };
    let adm = state.admission.clone();
    let _lease = tokio::task::spawn_blocking(move || {
        adm.assert_writes_allowed()?;
        adm.try_enter_writer()
    })
    .await
    .map_err(|_| unavailable())?
    .map_err(|_| unavailable())?;
    let mut book = Ledger::load(state).await?;
    super::provisioning::apply(state, &mut book).await?;
    if evaluate && !book.policies.is_empty() {
        cycle(state, &mut book, None).await?;
    }
    Ok(())
}

pub(super) fn interval(action: &str) -> i64 {
    match action {
        "verify-archive"
        | "local-backup"
        | "restore-missing-config"
        | "renew-panel-tls"
        | "quarantine-temp" => 86400,
        "panel-certificate" | "linux-health" | "flood-check" => 240,
        "mail-retry" => 3600,
        s if s.starts_with("restart:") => 3600,
        _ => 900,
    }
}

pub(super) fn due(book: &Ledger, action: &str, t: i64) -> bool {
    !book.blocked(action)
        && !book.pending.iter().any(|p| p.action == action)
        && book
            .checked
            .get(action)
            .is_none_or(|last| t.saturating_sub(*last) >= interval(action))
}

fn needs_copy(s: &super::Summary, t: i64, last_copy: Option<i64>) -> bool {
    s.backup_at.is_some_and(|at| {
        at > 0 && t.saturating_sub(at) > 86400 && last_copy.is_none_or(|copy| copy < at)
    }) && s
        .resources_at
        .is_some_and(|at| at > 0 && (0..=300).contains(&t.saturating_sub(at)))
        && s.disk_percent.is_some_and(|n| n < 90)
}

pub(super) async fn condition(
    state: &AppState,
    actor: &Actor<'_>,
    action: &str,
    book: &Ledger,
) -> Result<bool, ApiError> {
    if !book.rule(state, action).mode.executable() {
        return Ok(false);
    }
    match action {
        "local-backup" => {
            let store = state.store.clone();
            let plan =
                tokio::task::spawn_blocking(move || store.server_settings().get_backup_schedule())
                    .await
                    .map_err(|_| unavailable())?
                    .map_err(|_| unavailable())?;
            // A 24-hour gap is expected on weekly, monthly and custom calendars.
            if !plan.enabled
                || plan.cron.is_some()
                || !matches!(plan.frequency.as_str(), "daily" | "hourly")
            {
                return Ok(false);
            }
            Ok(needs_copy(
                &super::collect::collect(state, false).await,
                now(),
                book.last_local_copy,
            ))
        }
        "renew-panel-tls" => {
            let view = dispatch::host(state, actor, "/host/services/certificates", None).await?;
            let metrics = dispatch::panel_certificate(&view)?;
            Ok(metrics["listeners"] == 7
                && metrics["expiresAt"]
                    .as_i64()
                    .is_some_and(|at| at <= now() + 14 * 86400))
        }
        "quarantine-temp" => {
            let sample = super::collect::collect(state, false).await;
            Ok(sample
                .resources_at
                .is_some_and(|at| (0..=300).contains(&(now() - at)))
                && sample.disk_percent.is_some_and(|n| n >= 90))
        }
        "mail-retry" | "restore-missing-config" => {
            let mail = action == "mail-retry";
            let (_, view) = native::worker_prepare(
                state,
                actor,
                if mail { "mail-check" } else { "drift-check" },
            )
            .await?;
            Ok(if mail {
                view["deferred"] == 1
            } else {
                view["files"] == 1 && view["missing"] == 1
            })
        }
        id if id.starts_with("restart:") => {
            let view = dispatch::host(state, actor, "/host/service-manager", None).await?;
            Ok(dispatch::failed_service(&view, &id["restart:".len()..]))
        }
        // Without a provider there is nobody to ask, so the timer records nothing.
        "hermes-review" => Ok(crate::assistant::hermes_provider(state).await.is_some()),
        _ => Ok(trigger(action) == "scheduled"),
    }
}

pub(super) async fn authorized(state: &AppState, principal: &str) -> Result<bool, ApiError> {
    let db = state.require_db()?;
    let id = principal.to_owned();
    Ok(tokio::task::spawn_blocking(move || {
        get_principal(&db, &id).is_ok_and(|p| {
            p.is_some_and(|p| {
                p.kind == PrincipalKind::Root && !p.disabled && !p.force_password_change
            })
        })
    })
    .await
    .unwrap_or(false))
}

// A one-time cycle can evaluate a conditional approval without granting the timer a principal.
fn evaluator<'a>(rule: &'a Rule, action: &str, requested: Option<&'a str>) -> Option<&'a str> {
    match (rule.mode, trigger(action)) {
        (Mode::Denied | Mode::Suggestion, _) | (_, "request") | (Mode::Approval, "scheduled") => {
            None
        }
        _ if rule.operator.is_empty() => requested,
        _ => Some(&rule.operator),
    }
}

fn phase(id: &str) -> u8 {
    match (id, trigger(id)) {
        ("hermes-review", _) => 1,
        (_, "condition") => 2,
        _ => 0,
    }
}

// Limit cycles to one host mutation. A missing observation never justifies a repair.
pub(super) async fn cycle(
    state: &AppState,
    book: &mut Ledger,
    requested: Option<&Actor<'_>>,
) -> Result<Value, ApiError> {
    if state.config.offline_mode {
        return Err(unavailable());
    }
    let mut queued = 0;
    let mut executed = 0;
    let mut unavailable_count = 0;
    let mut changed = false;
    // Refresh authorized host evidence before the model reads this cycle.
    let mut actions: Vec<_> = state.config.ops_actions.iter().collect();
    actions.sort_by_key(|name| phase(name));
    for action in actions {
        let trigger = trigger(action);
        let rule = book.rule(state, action);
        let Some(principal) = evaluator(&rule, action, requested.map(|actor| actor.principal))
        else {
            continue;
        };
        if (changed
            && (trigger == "condition" || action == "hermes-review")
            && rule.mode == Mode::Automatic)
            || !due(book, action, now())
        {
            continue;
        }
        let authorized = authorized(state, principal).await?;
        if !authorized {
            unavailable_count += 1;
            continue;
        }
        let actor = Actor {
            principal,
            name: "system:ops",
            owner: None,
            locale: rule.locale,
            web: None,
        };
        let needed = condition(state, &actor, action, book).await;
        if matches!(needed, Ok(false)) {
            continue;
        }
        if needed.is_err() {
            unavailable_count += 1;
            unavailable_entry(state, book, &actor, action, &rule).await?;
            continue;
        }
        if rule.mode == Mode::Approval {
            match queue(state, &actor, book, action, None, None).await {
                Ok(_) => queued += 1,
                Err(err) if err.status == axum::http::StatusCode::PRECONDITION_FAILED => {
                    unavailable_entry(state, book, &actor, action, &rule).await?;
                    unavailable_count += 1;
                }
                Err(err) => return Err(err),
            }
        } else {
            let Ok((plan, _)) = dispatch::prepare(state, &actor, action, None).await else {
                unavailable_entry(state, book, &actor, action, &rule).await?;
                unavailable_count += 1;
                continue;
            };
            changed |= trigger == "condition";
            match perform(state, &actor, book, action, plan, None).await {
                Ok(result) if result["status"] == "unavailable" => unavailable_count += 1,
                Ok(result) => {
                    executed += 1;
                    if result["decision"] == "executed" {
                        executed += 1;
                        changed |= book
                            .history
                            .first()
                            .is_none_or(|e| super::trigger(&e.action) == "condition");
                    } else if result["decision"] == "queued" {
                        queued += 1;
                    }
                }
                Err(err)
                    if trigger == "scheduled"
                        && book
                            .history
                            .first()
                            .is_some_and(|e| e.status == "unavailable" && e.action == *action) =>
                {
                    let _ = err;
                    unavailable_count += 1
                }
                Err(err) => return Err(err),
            }
        }
    }
    Ok(json!({"queued":queued,"executed":executed,"unavailable":unavailable_count}))
}

async fn unavailable_entry(
    state: &AppState,
    book: &mut Ledger,
    actor: &Actor<'_>,
    action: &str,
    rule: &Rule,
) -> Result<(), ApiError> {
    let entry = Entry::new(action, rule, "unavailable");
    audit(
        state,
        actor,
        action,
        "unavailable",
        entry.id,
        rule.mode,
        None,
    )
    .await?;
    book.checked.insert(action.to_owned(), entry.at);
    book.record(entry)?;
    book.save(state).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheduled_evidence_precedes_the_review_and_conditional_recovery() {
        for id in [
            "mail-check",
            "linux-health",
            "analyze-logs",
            "flood-check",
            "review-security",
        ] {
            assert!(phase(id) < phase("hermes-review"));
        }
        for id in ["mail-retry", "restart:nginx.service", "local-backup"] {
            assert!(phase("hermes-review") < phase(id));
        }
        assert_eq!(interval("flood-check"), 240);
    }

    #[test]
    fn suggestions_are_never_evaluated_even_during_an_explicit_cycle() {
        let rule = Rule {
            operator: "prior".into(),
            locale: xpanel_core::Locale::En,
            revision: 3,
            mode: Mode::Suggestion,
        };
        for id in [
            "mail-retry",
            "restart:nginx.service",
            "backup",
            "analyze-logs",
            "hermes-review",
        ] {
            assert_eq!(evaluator(&rule, id, Some("root")), None);
            assert_eq!(evaluator(&rule, id, None), None);
            assert!(!rule.proposals_scheduled(id));
        }
    }

    #[test]
    fn one_time_evaluation_preserves_an_unscheduled_conditional_approval() {
        let mut rule = Rule {
            operator: String::new(),
            locale: xpanel_core::Locale::En,
            revision: 0,
            mode: Mode::Approval,
        };
        assert_eq!(evaluator(&rule, "mail-retry", None), None);
        assert_eq!(
            evaluator(&rule, "mail-retry", Some("operator")),
            Some("operator")
        );
        assert!(!rule.proposals_scheduled("mail-retry"));
        rule.operator = "grantor".into();
        assert_eq!(evaluator(&rule, "mail-retry", None), Some("grantor"));
        assert_eq!(evaluator(&rule, "mail-check", None), None);
        assert_eq!(evaluator(&rule, "backup", Some("operator")), None);
        rule.mode = Mode::Denied;
        assert_eq!(evaluator(&rule, "mail-retry", Some("operator")), None);
        rule.mode = Mode::Automatic;
        assert_eq!(evaluator(&rule, "mail-check", None), Some("grantor"));
        assert!(!rule.proposals_scheduled("mail-retry"));
    }

    #[test]
    fn only_a_failed_enabled_service_is_a_recovery_candidate() {
        let mut view = json!({"state":"read","manage":true,"units":[{"unit":"nginx.service","load":"loaded","active":"failed","boot":"enabled","restart":true}]});
        assert!(dispatch::failed_service(&view, "nginx.service"));
        assert!(!dispatch::failed_service(&view, "postfix.service"));
        view["units"][0]["active"] = json!("inactive");
        assert!(!dispatch::failed_service(&view, "nginx.service"));
        view["units"][0]["active"] = json!("failed");
        view["units"][0]["boot"] = json!("disabled");
        assert!(!dispatch::failed_service(&view, "nginx.service"));
    }
    #[test]
    fn no_copy_on_missing_stale_or_critical_disk_evidence() {
        let data: Value = serde_json::from_str(include_str!(
            "../../../../../tests/ui/fixtures/ops-assistant.json"
        ))
        .unwrap();
        let mut summary: super::super::Summary =
            serde_json::from_value(data["summary"].clone()).unwrap();
        let t = summary.measured_at;
        summary.backup_at = Some(t - 86401);
        summary.disk_percent = Some(89);
        summary.resources_at = Some(t);
        assert!(needs_copy(&summary, t, None));
        assert!(!needs_copy(&summary, t, Some(t - 1)));
        assert!(needs_copy(&summary, t, Some(t - 86402)));
        summary.disk_percent = Some(90);
        assert!(!needs_copy(&summary, t, None));
        summary.disk_percent = Some(80);
        summary.resources_at = Some(t - 301);
        assert!(!needs_copy(&summary, t, None));
        summary.resources_at = Some(t);
        summary.backup_at = None;
        assert!(!needs_copy(&summary, t, None));
    }

    #[test]
    fn evaluations_cannot_retry_unconfirmed_work_or_skip_a_cooldown() {
        let mut book = Ledger::default();
        let action = "restart:nginx.service";
        assert!(due(&book, action, 10));
        book.checked.insert(action.into(), 10);
        assert!(!due(&book, action, 3609));
        assert!(due(&book, action, 3610));
        let rule = Rule {
            operator: String::new(),
            locale: xpanel_core::Locale::En,
            revision: 1,
            mode: Mode::Automatic,
        };
        book.record(Entry::new(action, &rule, "running")).unwrap();
        assert!(!due(&book, action, 86400));
        book.history[0].status = "unconfirmed".into();
        assert!(!due(&book, action, 86400));
    }
}
