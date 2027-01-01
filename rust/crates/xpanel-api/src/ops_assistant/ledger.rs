//! The server writer lease protects the compare-and-swap. No bearer credential,
//! raw agent response or executable request is persisted in the journal.
use super::{actions::unavailable, conflict, module, now, trigger};
use crate::{AppState, routes::ApiError};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Sha256;
use std::collections::BTreeMap;
use uuid::Uuid;

const FILE: &str = "ops-assistant.json";
const MAX_HISTORY: usize = 200;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Mode {
    Denied,
    Suggestion,
    Approval,
    Automatic,
}

impl Mode {
    pub fn executable(self) -> bool {
        matches!(self, Self::Approval | Self::Automatic)
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Rule {
    pub mode: Mode,
    pub revision: u64,
    pub operator: String,
    pub locale: xpanel_core::Locale,
}

impl Rule {
    pub fn proposals_scheduled(&self, action: &str) -> bool {
        self.mode == Mode::Approval && trigger(action) == "condition" && !self.operator.is_empty()
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Review {
    pub id: Uuid,
    pub owner: Option<String>,
    pub action: String,
    pub revision: u64,
    pub digest: String,
    pub impact: Value,
    pub created: i64,
    pub expires: i64,
    pub undo: Option<Uuid>,
}
impl Review {
    pub fn current(&self, rule: &Rule) -> bool {
        self.revision == rule.revision
            && rule.mode.executable()
            && (self.undo.is_some() || rule.mode == Mode::Approval)
    }

    pub fn view(&self, session: &str) -> Value {
        json!({"preview":self.id,"action":self.action,"expiresAt":self.expires,
        "rollbackOf":self.undo,"impact":self.impact,"canApprove":self.matches(session)})
    }
    pub fn matches(&self, session: &str) -> bool {
        self.owner.as_deref().is_none_or(|owner| owner == session)
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Undo {
    pub action: String,
    pub snapshot: Value,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Entry {
    pub id: Uuid,
    pub at: i64,
    pub action: String,
    pub mode: Mode,
    pub revision: u64,
    pub status: String,
    pub previous: Option<Mode>,
    pub metrics: Value,
    pub advice: Option<super::delegation::Advice>,
    pub rollback: Option<Undo>,
    pub undo_of: Option<Uuid>,
}

impl Entry {
    pub fn new(action: &str, rule: &Rule, status: &str) -> Self {
        Self {
            id: Uuid::new_v4(),
            at: now(),
            action: action.to_owned(),
            mode: rule.mode,
            revision: rule.revision,
            status: status.to_owned(),
            previous: None,
            metrics: json!({}),
            advice: None,
            rollback: None,
            undo_of: None,
        }
    }
    fn unresolved(&self) -> bool {
        matches!(self.status.as_str(), "running" | "unconfirmed" | "verify")
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) struct Ledger {
    pub generation: u64,
    pub last_local_copy: Option<i64>,
    pub policies: BTreeMap<String, Rule>,
    pub pending: Vec<Review>,
    pub history: Vec<Entry>,
    pub checked: BTreeMap<String, i64>,
}

// Imported server settings cannot grant unattended actions on another server.
#[derive(Serialize, Deserialize)]
struct Signed {
    // Verify the exact bytes that were written, before parsing any metrics.
    data: String,
    signature: String,
}

fn signature(key: &[u8], data: &str) -> Result<String, ApiError> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).map_err(|_| unavailable())?;
    mac.update(b"xpanel.ops-assistant.ledger\0");
    mac.update(data.as_bytes());
    Ok(hex::encode(mac.finalize().into_bytes()))
}

impl Signed {
    fn seal(key: &[u8], book: &Ledger) -> Result<Self, ApiError> {
        let data = serde_json::to_string(book).map_err(|_| unavailable())?;
        let signature = signature(key, &data)?;
        Ok(Self { data, signature })
    }

    fn open(&self, key: &[u8]) -> Result<Ledger, ApiError> {
        if !crate::csrf::constant_time_eq(
            signature(key, &self.data)?.as_bytes(),
            self.signature.as_bytes(),
        ) {
            return Err(unavailable());
        }
        serde_json::from_str(&self.data).map_err(|_| unavailable())
    }
}

fn read(state: &AppState) -> Result<Ledger, ApiError> {
    let Some(signed) = state
        .store
        .server_settings()
        .read_if_exists::<Signed>(FILE)
        .map_err(|_| unavailable())?
    else {
        return Ok(Ledger::default());
    };
    signed.open(state.server_secret().as_bytes())
}

/// Signs the saved ledger with `new` when `old` signed it.
pub(crate) fn sign_again(
    store: &xpanel_state::StateStore,
    old: &str,
    new: &str,
) -> xpanel_core::Result<()> {
    let settings = store.server_settings();
    let Some(saved) = settings.read_if_exists::<Signed>(FILE)? else {
        return Ok(());
    };
    if let Ok(book) = saved.open(old.as_bytes())
        && let Ok(signed) = Signed::seal(new.as_bytes(), &book)
    {
        settings.write_json(FILE, &signed)?;
    }
    Ok(())
}

impl Ledger {
    pub async fn load(state: &AppState) -> Result<Self, ApiError> {
        let state = state.clone();
        let mut book = tokio::task::spawn_blocking(move || read(&state))
            .await
            .map_err(|_| unavailable())??;
        book.expire(now());
        Ok(book)
    }

    pub async fn save(&mut self, state: &AppState) -> Result<(), ApiError> {
        let state = state.clone();
        let expected = self.generation;
        self.generation = expected.checked_add(1).ok_or_else(unavailable)?;
        let data = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut lease = state
                .store
                .acquire_writer_lease()
                .map_err(|_| unavailable())?;
            if read(&state)?.generation != expected {
                return Err(conflict());
            }
            let signed = Signed::seal(state.server_secret().as_bytes(), &data)?;
            state
                .store
                .server_settings()
                .write_json_under(&mut lease, FILE, &signed)
                .map_err(|_| unavailable())
        })
        .await
        .map_err(|_| unavailable())?
    }

    pub fn rule(&self, state: &AppState, id: &str) -> Rule {
        let mut rule = self.policies.get(id).cloned().unwrap_or(Rule {
            mode: Mode::Approval,
            revision: 0,
            operator: String::new(),
            locale: xpanel_core::Locale::En,
        });
        if !state.config.ops_actions.iter().any(|a| a == id) || module(id).is_none() {
            rule.mode = Mode::Denied;
        }
        rule
    }
    pub fn record(&mut self, entry: Entry) -> Result<(), ApiError> {
        if self.history.len() >= MAX_HISTORY {
            let at = self
                .history
                .iter()
                .rposition(|e| {
                    // A pending or unverified reversal still needs the source snapshot.
                    !e.unresolved()
                        && entry.undo_of != Some(e.id)
                        && !self.pending.iter().any(|p| p.undo == Some(e.id))
                        && !self
                            .history
                            .iter()
                            .any(|h| h.unresolved() && h.undo_of == Some(e.id))
                })
                .ok_or_else(unavailable)?;
            self.history.remove(at);
        }
        self.history.insert(0, entry);
        Ok(())
    }
    pub fn blocked(&self, action: &str) -> bool {
        self.history.iter().any(|e| {
            e.unresolved()
                && (e.action == action || super::inverse(&e.action).as_deref() == Some(action))
        })
    }

    pub fn expire(&mut self, at: i64) {
        let mut expired = Vec::new();
        self.pending.retain(|p| {
            if p.expires <= at || p.created > at {
                expired.push(p.clone());
                false
            } else {
                true
            }
        });
        for p in expired {
            let mut e = Entry::new(
                &p.action,
                &Rule {
                    mode: Mode::Approval,
                    revision: p.revision,
                    operator: String::new(),
                    locale: xpanel_core::Locale::En,
                },
                "expired",
            );
            e.id = p.id;
            e.at = p.expires;
            let _ = self.record(e);
        }
    }

    pub fn views(&self, state: &AppState, session: &str) -> (Vec<Value>, Vec<Value>, Vec<Value>) {
        let policies = super::catalog(state)
            .into_iter()
            .map(|action| {
                let rule = self.rule(state, action);
                json!({"action":action,"mode":rule.mode,"revision":rule.revision,
            "module":module(action),"trigger":trigger(action),
            "proposalsScheduled":rule.proposals_scheduled(action),
            "granted":state.config.ops_actions.iter().any(|a|a==action)})
            })
            .collect();
        let pending = self
            .pending
            .iter()
            .filter(|p| p.current(&self.rule(state, &p.action)))
            .map(|p| p.view(session))
            .collect();
        let history=self.history.iter().map(|entry|{
            let rule=self.rule(state,&entry.action);
            let rollback=if entry.status=="policy" && entry.revision==rule.revision && state.config.ops_actions.contains(&entry.action){
                Some("policy")
            }else{
                entry.rollback.as_ref().filter(|r|self.rule(state,&r.action).mode.executable() && rule.mode.executable() && !self.blocked(&r.action)).map(|r|r.action.as_str())
            };
            json!({"id":entry.id,"at":entry.at,"action":entry.action,"status":entry.status,"mode":entry.mode,
            "metrics":entry.metrics,"advice":entry.advice,"rollback":rollback,"previousMode":entry.previous,"revision":entry.revision,"rollbackOf":entry.undo_of})
        }).collect();
        (policies, pending, history)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggestions_round_trip_without_authorizing_reviews_or_reversals() {
        let mode = serde_json::from_str::<Mode>(r#""suggestion""#).unwrap();
        assert_eq!(mode, Mode::Suggestion);
        assert_eq!(json!(mode), "suggestion");
        assert!(serde_json::from_str::<Mode>(r#""suggested""#).is_err());
        let mut rule = Rule {
            mode,
            operator: String::new(),
            revision: 3,
            locale: xpanel_core::Locale::En,
        };
        let mut review = Review {
            id: Uuid::new_v4(),
            owner: None,
            action: "archive-logs".into(),
            revision: rule.revision,
            digest: String::new(),
            impact: Value::Null,
            created: 0,
            expires: 60,
            undo: None,
        };
        for undo in [None, Some(Uuid::new_v4())] {
            review.undo = undo;
            for mode in [
                Mode::Denied,
                Mode::Suggestion,
                Mode::Automatic,
                Mode::Approval,
            ] {
                rule.mode = mode;
                assert_eq!(
                    review.current(&rule),
                    mode == Mode::Approval || (mode == Mode::Automatic && undo.is_some())
                );
                rule.revision += 1;
                assert!(!review.current(&rule));
                rule.revision -= 1;
            }
        }
    }

    #[test]
    fn ledger_requires_unchanged_bytes_and_the_same_server() {
        let local = Uuid::new_v4();
        let other = Uuid::new_v4();
        let book = Ledger {
            generation: 1,
            ..Ledger::default()
        };
        let mut signed = Signed::seal(local.as_bytes(), &book).unwrap();
        assert_eq!(signed.open(local.as_bytes()).unwrap().generation, 1);
        assert!(signed.open(other.as_bytes()).is_err());
        signed.data.push(' ');
        assert!(signed.open(local.as_bytes()).is_err());
    }

    #[test]
    fn an_unresolved_reversal_keeps_its_source_through_history_rotation() {
        let rule = Rule {
            mode: Mode::Approval,
            revision: 0,
            operator: String::new(),
            locale: xpanel_core::Locale::En,
        };
        let mut book = Ledger::default();
        let source = Entry::new("flood-protect", &rule, "acknowledged");
        let id = source.id;
        book.record(source).unwrap();
        for _ in 1..MAX_HISTORY {
            book.record(Entry::new("mail-check", &rule, "completed"))
                .unwrap();
        }
        let mut undo = Entry::new("flood-protect", &rule, "running");
        undo.undo_of = Some(id);
        book.record(undo).unwrap();
        assert_eq!(book.history.last().unwrap().id, id);
        book.history[0].status = "verify".into();
        book.record(Entry::new("mail-check", &rule, "completed"))
            .unwrap();
        assert_eq!(book.history.last().unwrap().id, id);
        book.history[1].status = "acknowledged".into();
        book.record(Entry::new("mail-check", &rule, "completed"))
            .unwrap();
        assert!(!book.history.iter().any(|entry| entry.id == id));
    }

    #[test]
    fn expired_or_future_dated_approvals_do_not_survive_reload() {
        let mut book = Ledger::default();
        for (created, expires) in [(1, 50), (100, 160), (51, 101)] {
            book.pending.push(Review {
                id: Uuid::new_v4(),
                owner: None,
                action: "backup".into(),
                revision: 1,
                digest: String::new(),
                impact: Value::Null,
                created,
                expires,
                undo: None,
            });
        }
        book.expire(60);
        assert_eq!(book.pending.len(), 1);
        assert_eq!(book.pending[0].created, 51);
        assert_eq!(book.history.len(), 2);
        assert!(book.history.iter().all(|e| e.status == "expired"));
    }
}
