//! One piece of long work at a time, such as a look at every website: who holds the place, what
//! it is at, and how far it is. The place is free again however the work ends.

use std::sync::{Mutex, MutexGuard};

use serde::Serialize;
use time::OffsetDateTime;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Work {
    pub kind: &'static str,
    /// The account or the part of the server it is at.
    pub at: Option<String>,
    pub started_at: String,
    pub done: usize,
    pub total: usize,
}

pub(crate) struct WorkPlace(Mutex<Option<Work>>);

impl WorkPlace {
    pub const fn new() -> Self {
        Self(Mutex::new(None))
    }

    fn held(&self) -> MutexGuard<'_, Option<Work>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn now(&self) -> Option<Work> {
        self.held().clone()
    }

    /// `None` while other work holds the place.
    pub fn take(&'static self, kind: &'static str, total: usize) -> Option<Turn> {
        let mut place = self.held();
        if place.is_some() {
            return None;
        }
        *place = Some(Work {
            kind,
            at: None,
            started_at: crate::schedulers::iso(OffsetDateTime::now_utc()),
            done: 0,
            total,
        });
        Some(Turn(self))
    }
}

/// Holds the place; dropping it gives the place back.
pub(crate) struct Turn(&'static WorkPlace);

impl Turn {
    pub fn at(&self, name: &str, done: usize) {
        if let Some(work) = self.0.held().as_mut() {
            work.at = Some(name.to_owned());
            work.done = done;
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        *self.0.held() = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_piece_of_work_holds_the_place_until_it_ends() {
        static PLACE: WorkPlace = WorkPlace::new();
        let turn = PLACE.take("check", 3).unwrap();
        turn.at("alice", 1);
        let now = PLACE.now().unwrap();
        assert_eq!(
            (now.at.as_deref(), now.done, now.total),
            (Some("alice"), 1, 3)
        );
        assert!(PLACE.take("clean", 1).is_none());
        drop(turn);
        assert!(PLACE.now().is_none());
        drop(PLACE.take("clean", 1).unwrap());
    }
}
