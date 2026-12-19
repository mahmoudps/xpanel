//! A model can select a position in the reviewed grant set. The API alone
//! resolves that position to a capability and constructs the native request.
use super::{
    Actor, ApiError, AppState, Ledger, Mode, dispatch, hermes, measurements, now, perform_one,
    permit, queue, schedule, trigger, unavailable, unverified,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Advice {
    pub text: String,
    pub action: Option<String>,
    pub decision: String,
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

fn select(choices: &[String], text: String, index: Option<usize>) -> Result<Advice, ApiError> {
    let action = index
        .map(|i| {
            choices
                .get(i)
                .filter(|a| a.as_str() != "hermes-review")
                .cloned()
                .ok_or_else(unavailable)
        })
        .transpose()?;
    Ok(Advice {
        text,
        decision: if action.is_some() { "deferred" } else { "none" }.into(),
        action,
    })
}

pub(super) async fn analyze(
    state: &AppState,
    actor: &Actor<'_>,
    reviewed: Grants,
) -> Result<Advice, ApiError> {
    let book = Ledger::load(state).await?;
    if grants(state, &book) != reviewed {
        return Err(super::conflict());
    }
    let secure = actor
        .web
        .is_some_and(|(_, m)| m.trusted_ingress && m.is_tls && m.cli_peer.is_none());
    let summary = measurements(state, &book, secure).await;
    // Never collect a separate host diagnostic under the model's grant.
    let host = book
        .history
        .iter()
        .find(|e| e.action == "linux-health")
        .filter(|e| {
            e.status == "completed"
                && (0..=300).contains(&(summary.measured_at - e.at))
                && book.rule(state, "linux-health").mode != Mode::Denied
        })
        .map_or(&Value::Null, |e| &e.metrics);
    let actions: Vec<_> = reviewed.into_iter().map(|(id, _, _)| id).collect();
    let (text, index) = hermes::advise(&summary, host, &actions, actor.locale).await?;
    select(&actions, text, index)
}

fn disposition(mode: Mode, trigger: &str, interactive: bool) -> &'static str {
    match mode {
        Mode::Denied => "deferred",
        _ if trigger == "request" && !interactive => "review",
        Mode::Approval => "queued",
        Mode::Automatic => "executed",
    }
}

fn worker_allowed(rule: &super::Rule, action: &str, principal: &str) -> bool {
    match rule.mode {
        Mode::Denied => false,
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
    let rule = permit(state, book, action)?;
    // A worker cannot borrow another administrator's unattended permission.
    if !schedule::authorized(state, actor.principal).await?
        || (actor.web.is_none() && !worker_allowed(&rule, action, actor.principal))
    {
        return Ok("deferred");
    }
    let when = trigger(action);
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
    let decision = disposition(rule.mode, when, actor.web.is_some());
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
    fn only_a_reviewed_position_can_select_a_non_recursive_action() {
        let ids = vec!["mail-check".into(), "hermes-review".into()];
        let text = "restart:nginx.service".to_owned();
        assert_eq!(select(&ids, text.clone(), None).unwrap().action, None);
        assert_eq!(
            select(&ids, text.clone(), Some(0))
                .unwrap()
                .action
                .as_deref(),
            Some("mail-check")
        );
        assert!(select(&ids, text.clone(), Some(1)).is_err());
        assert!(select(&ids, text, Some(2)).is_err());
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
