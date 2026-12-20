//! Apply the host administrator's initial grants under the same writer fence
//! and audit rules as xWHM. A saved decision always wins over a default.
use super::{Actor, ApiError, AppState, Change, Ledger, Mode, record_policy, unavailable};
use xpanel_core::Locale;
use xpanel_db::repos::principals::{PrincipalKind, find_principal_by_username};

fn initial(book: &Ledger, action: &str) -> bool {
    !book.policies.contains_key(action) && !book.blocked(action) && book.pending.is_empty()
}

pub(super) async fn apply(state: &AppState, book: &mut Ledger) -> Result<(), ApiError> {
    if !state.config.ops_autonomous {
        return Ok(());
    }
    let missing: Vec<_> = state
        .config
        .ops_actions
        .iter()
        .filter(|id| initial(book, id))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let db = state.require_db()?;
    let root = tokio::task::spawn_blocking(move || find_principal_by_username(&db, "root"))
        .await
        .map_err(|_| unavailable())?
        .map_err(|_| unavailable())?
        .filter(|r| r.kind == PrincipalKind::Root && !r.disabled && !r.force_password_change)
        .ok_or_else(unavailable)?;
    let actor = Actor {
        principal: &root.id,
        name: "system:ops",
        owner: None,
        locale: Locale::Ar,
        web: None,
    };
    for action in missing {
        let change = Change {
            action: action.clone(),
            mode: Mode::Automatic,
            revision: 0,
            confirm: action.clone(),
            schedule_proposals: None,
        };
        record_policy(state, &actor, book, change).await?;
    }
    book.save(state).await
}

#[cfg(test)]
mod tests {
    use super::super::{Entry, Rule, grants, ops_action_ids};
    use super::*;

    #[test]
    fn installer_catalog_round_trips_through_the_grant_parser() {
        let names = ops_action_ids().into_iter().collect::<Vec<_>>();
        assert!(names.contains(&"hermes-review"));
        assert_eq!(grants(&names.join(",")), names);
    }

    #[test]
    fn no_initial_grant_over_a_saved_rule_or_uncertain_host_effect() {
        let mut book = Ledger::default();
        for mode in [
            Mode::Approval,
            Mode::Denied,
            Mode::Suggestion,
            Mode::Automatic,
        ] {
            let rule = Rule {
                mode,
                revision: 1,
                operator: String::new(),
                locale: Locale::En,
            };
            book.policies.insert("backup".into(), rule);
            assert!(!initial(&book, "backup"));
        }
        let rule = book.policies["backup"].clone();
        assert!(initial(&book, "enable:dns.service"));
        book.record(Entry::new("disable:dns.service", &rule, "unconfirmed"))
            .unwrap();
        assert!(!initial(&book, "enable:dns.service"));
        assert!(!initial(&book, "disable:dns.service"));
    }
}
