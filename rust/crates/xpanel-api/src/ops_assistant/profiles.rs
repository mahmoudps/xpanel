//! A single operator choice for the current host grant set. Diagnostics stay
//! active for proposals. Only the automatic profile can apply changes on its own.
use super::{
    Actor, ApiError, AppState, Change, Ledger, Mode, Rule, conflict, denied, record_policy, trigger,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    mode: Mode,
    confirm: String,
    revisions: BTreeMap<String, u64>,
}

fn target(profile: Mode, action: &str) -> (Mode, bool) {
    match (profile, trigger(action)) {
        (Mode::Suggestion | Mode::Approval, "scheduled") => (Mode::Automatic, false),
        (Mode::Approval, "condition") => (Mode::Approval, true),
        _ => (profile, false),
    }
}

fn matches(profile: Mode, action: &str, rule: &Rule) -> bool {
    rule.revision != 0 && target(profile, action) == (rule.mode, rule.proposals_scheduled(action))
}

pub(super) fn current(state: &AppState, book: &Ledger) -> Value {
    let grants = &state.config.ops_actions;
    if !grants.is_empty() {
        for mode in [
            Mode::Automatic,
            Mode::Approval,
            Mode::Suggestion,
            Mode::Denied,
        ] {
            if grants
                .iter()
                .all(|id| matches(mode, id, &book.rule(state, id)))
            {
                return json!(mode);
            }
        }
    }
    json!("custom")
}

impl Selection {
    pub(super) async fn apply(
        self,
        state: &AppState,
        actor: &Actor<'_>,
        book: &mut Ledger,
    ) -> Result<Value, ApiError> {
        let grants = &state.config.ops_actions;
        if self.confirm != "all" || grants.is_empty() {
            return Err(denied());
        }
        // Check the whole snapshot before writing even the first audit event.
        if self.revisions.len() != grants.len()
            || grants
                .iter()
                .any(|id| self.revisions.get(id) != Some(&book.rule(state, id).revision))
        {
            return Err(conflict());
        }
        let mut updated = 0;
        for action in grants {
            let rule = book.rule(state, action);
            if matches(self.mode, action, &rule) {
                continue;
            }
            let (mode, proposals) = target(self.mode, action);
            let change = Change {
                action: action.clone(),
                confirm: action.clone(),
                mode,
                revision: rule.revision,
                schedule_proposals: proposals.then_some(true),
            };
            record_policy(state, actor, book, change).await?;
            updated += 1;
        }
        if updated == 0 {
            return Err(conflict());
        }
        Ok(json!({"mode": self.mode, "updated":updated}))
    }
}
