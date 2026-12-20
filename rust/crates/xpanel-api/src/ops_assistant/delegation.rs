//! A model can select a position in the reviewed grant set. The API alone
//! resolves that position to a capability and constructs the native request.
use super::{
    Actor, ApiError, AppState, Ledger, Mode, dispatch, evidence::Evidence, hermes, measurements,
    now, perform_one, permit, queue, schedule, trigger, unavailable, unverified,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Advice {
    pub text: String,
    pub action: Option<String>,
    pub decision: String,
    /// `local` or the provider that wrote the text. Only the local model wrote older entries.
    #[serde(default = "local_engine")]
    pub engine: String,
    /// Why the connected provider did not write it.
    #[serde(default)]
    pub fallback: Option<String>,
}

fn local_engine() -> String {
    hermes::LOCAL.to_owned()
}

type Grants = Vec<(String, Mode, u64)>;

pub(super) fn grants(state: &AppState, book: &Ledger) -> Grants {
    state
        .config
        .ops_actions
        .iter()
        .filter(|id| id.as_str() != "hermes-review")
        .filter_map(|id| {
            let rule = book.rule(state, id);
            (rule.mode != Mode::Denied).then(|| (id.clone(), rule.mode, rule.revision))
        })
        .collect()
}

pub(super) async fn status(state: &AppState, book: &Ledger, at: i64) -> Value {
    let rule = book.rule(state, "hermes-review");
    if !rule.mode.executable() || state.config.offline_mode {
        return json!({"state":"disabled"});
    }
    let automatic = rule.mode == Mode::Automatic;
    let worker = automatic.then_some(rule.operator.as_str());
    let evidence = Evidence::collect(book, &grants(state, book), worker, at);
    let provider = crate::assistant::hermes_provider(state).await;
    let status = if book.blocked("hermes-review") {
        "blocked"
    } else if automatic
        && !schedule::authorized(state, &rule.operator)
            .await
            .unwrap_or(false)
    {
        "revoked"
    } else if provider.is_some() || hermes::ready().await {
        "ready"
    } else {
        "unavailable"
    };
    let next = book
        .checked
        .get("hermes-review")
        .filter(|_| automatic && !book.pending.iter().any(|r| r.action == "hermes-review"))
        .map(|last| last.saturating_add(schedule::interval("hermes-review")));
    let engine = provider.map(|(id, model)| json!({"provider":id,"model":model}));
    json!({"state":status,"sources":evidence.count(),"eligibleAt":next,"engine":engine})
}

fn select(choices: &[String], reply: hermes::Reply) -> Result<Advice, ApiError> {
    let action = reply
        .index
        .map(|i| {
            choices
                .get(i)
                .filter(|a| a.as_str() != "hermes-review")
                .cloned()
                .ok_or_else(unavailable)
        })
        .transpose()?;
    Ok(Advice {
        text: reply.text,
        engine: reply.engine.to_owned(),
        fallback: reply.fallback.map(str::to_owned),
        decision: if action.is_some() { "deferred" } else { "none" }.into(),
        action,
    })
}

pub(super) async fn analyze(
    state: &AppState,
    actor: &Actor<'_>,
    reviewed: Grants,
) -> Result<Advice, ApiError> {
    if state.config.offline_mode {
        return Err(unavailable());
    }
    let book = Ledger::load(state).await?;
    if !book.rule(state, "hermes-review").mode.executable() || grants(state, &book) != reviewed {
        return Err(super::conflict());
    }
    let secure = actor
        .web
        .is_some_and(|(_, m)| m.trusted_ingress && m.is_tls && m.cli_peer.is_none());
    let summary = measurements(state, &book, secure).await;
    // Never collect a separate host diagnostic under the model's grant.
    let worker = actor.web.is_none().then_some(actor.principal);
    let evidence = Evidence::collect(&book, &reviewed, worker, summary.measured_at);
    let mut actions = Vec::new();
    let mut effects = Vec::new();
    for (id, mode, _) in reviewed {
        if !schedule::due(&book, &id, summary.measured_at)
            || worker
                .is_some_and(|principal| !worker_allowed(&book.rule(state, &id), &id, principal))
        {
            continue;
        }
        effects.push(effect(mode, trigger(&id), worker.is_none()));
        actions.push(id);
    }
    let reply = hermes::advise(
        state,
        actor.principal,
        &summary,
        &evidence,
        &actions,
        &effects,
        actor.locale,
    )
    .await?;
    select(&actions, reply)
}

fn disposition(mode: Mode, trigger: &str, interactive: bool) -> &'static str {
    match mode {
        Mode::Denied => "deferred",
        Mode::Suggestion => "suggested",
        _ if trigger == "request" && !interactive => "review",
        Mode::Approval => "queued",
        Mode::Automatic => "executed",
    }
}

fn effect(mode: Mode, trigger: &str, interactive: bool) -> &'static str {
    match disposition(mode, trigger, interactive) {
        "executed" => "automatic",
        "queued" => "approval",
        _ => "review",
    }
}

fn worker_allowed(rule: &super::Rule, action: &str, principal: &str) -> bool {
    match rule.mode {
        Mode::Denied => false,
        Mode::Suggestion => true,
        Mode::Automatic => rule.operator == principal,
        Mode::Approval if trigger(action) == "condition" => {
            rule.proposals_scheduled(action) && rule.operator == principal
        }
        Mode::Approval => true,
    }
}

async fn apply(
    state: &AppState,
    actor: &Actor<'_>,
    book: &mut Ledger,
    action: &str,
) -> Result<&'static str, ApiError> {
    if action == "hermes-review" || !schedule::due(book, action, now()) {
        return Ok("deferred");
    }
    let rule = book.rule(state, action);
    // A worker cannot borrow another administrator's unattended permission.
    if !schedule::authorized(state, actor.principal).await?
        || (actor.web.is_none() && !worker_allowed(&rule, action, actor.principal))
    {
        return Ok("deferred");
    }
    let when = trigger(action);
    let decision = disposition(rule.mode, when, actor.web.is_some());
    // Advice never probes the target, opens a review or dispatches the action.
    if !rule.mode.executable() {
        return Ok(decision);
    }
    permit(state, book, action)?;
    if when == "condition"
        && !schedule::condition(
            state,
            &Actor {
                web: None,
                ..*actor
            },
            action,
            book,
        )
        .await?
    {
        return Ok("deferred");
    }
    match decision {
        "queued" => {
            let owner = if when == "request" {
                Some(actor.owner.ok_or_else(unavailable)?.to_owned())
            } else {
                None
            };
            queue(state, actor, book, action, owner, None).await?;
        }
        "executed" => {
            let (plan, _) = dispatch::prepare(state, actor, action, None).await?;
            perform_one(state, actor, book, action, plan, None).await?;
        }
        _ => {}
    }
    Ok(decision)
}

pub(super) async fn follow(
    state: &AppState,
    actor: &Actor<'_>,
    book: &mut Ledger,
    result: &mut Value,
) -> Result<(), ApiError> {
    let event = book
        .history
        .first()
        .filter(|e| e.action == "hermes-review")
        .ok_or_else(unverified)?;
    let id = event.id;
    let Some(action) = event.advice.as_ref().and_then(|a| a.action.clone()) else {
        return Ok(());
    };
    // The model decision is durable before dispatch. A crash never replays it.
    let decision = match apply(state, actor, book, &action).await {
        Ok(value) => value,
        Err(err) => {
            // Preserve a child operation's unconfirmed outcome and its retry block.
            if book
                .history
                .first()
                .is_some_and(|e| e.id != id && e.action == action)
            {
                return Err(err);
            }
            "deferred"
        }
    };
    let advice = book
        .history
        .iter_mut()
        .find(|e| e.id == id)
        .and_then(|e| e.advice.as_mut())
        .ok_or_else(unverified)?;
    advice.decision = decision.into();
    book.save(state).await.map_err(|_| unverified())?;
    result["decision"] = json!(decision);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_background_model_cannot_schedule_a_conditional_proposal_for_another_operator() {
        let mut rule = super::super::Rule {
            mode: Mode::Approval,
            revision: 0,
            operator: String::new(),
            locale: xpanel_core::Locale::En,
        };
        assert!(!worker_allowed(&rule, "mail-retry", "grantor"));
        assert!(worker_allowed(&rule, "mail-check", "grantor"));
        rule.operator = "grantor".into();
        assert!(!worker_allowed(&rule, "mail-retry", "other"));
        assert!(worker_allowed(&rule, "mail-retry", "grantor"));
    }

    #[test]
    fn advisory_choices_only_offer_review_for_every_trigger() {
        let rule = super::super::Rule {
            mode: Mode::Suggestion,
            revision: 1,
            operator: String::new(),
            locale: xpanel_core::Locale::En,
        };
        assert!(!rule.mode.executable());
        for id in ["mail-retry", "analyze-logs", "backup"] {
            assert!(worker_allowed(&rule, id, "operator"));
            for interactive in [true, false] {
                assert_eq!(effect(rule.mode, trigger(id), interactive), "review");
                assert_eq!(
                    disposition(rule.mode, trigger(id), interactive),
                    "suggested"
                );
            }
        }
    }

    #[test]
    fn only_a_reviewed_position_can_select_a_non_recursive_action() {
        let ids = vec!["mail-check".into(), "hermes-review".into()];
        let reply = |index| hermes::Reply {
            text: "restart:nginx.service".into(),
            index,
            engine: hermes::LOCAL,
            fallback: None,
        };
        assert_eq!(select(&ids, reply(None)).unwrap().action, None);
        assert_eq!(
            select(&ids, reply(Some(0))).unwrap().action.as_deref(),
            Some("mail-check")
        );
        assert!(select(&ids, reply(Some(1))).is_err());
        assert!(select(&ids, reply(Some(2))).is_err());
    }

    #[test]
    fn older_entries_name_the_local_model() {
        let old = json!({"text":"ok","action":null,"decision":"none"});
        let advice: Advice = serde_json::from_value(old).unwrap();
        assert_eq!((advice.engine.as_str(), advice.fallback), ("local", None));
    }

    #[test]
    fn delegated_choices_still_need_their_own_permission_and_transport() {
        for interactive in [true, false] {
            for trigger in ["condition", "scheduled", "request"] {
                assert_eq!(disposition(Mode::Denied, trigger, interactive), "deferred");
                let request = trigger == "request" && !interactive;
                assert_eq!(
                    disposition(Mode::Approval, trigger, interactive),
                    if request { "review" } else { "queued" }
                );
                assert_eq!(
                    disposition(Mode::Automatic, trigger, interactive),
                    if request { "review" } else { "executed" }
                );
            }
        }
    }
}
