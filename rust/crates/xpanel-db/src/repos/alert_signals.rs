//! What the alert pipeline reads from the operational log: audit rows of chosen actions after a
//! saved id, lockouts that started after a saved time, and failed sign-ins of the last minutes
//! grouped by address. Each read is one indexed query with a bound.

use rusqlite::params;
use serde::{Deserialize, Serialize};
use xpanel_core::Result;

use crate::client::Db;
use crate::errors::SqliteResultExt;

/// Rows each read returns at most; a read that reaches it moves its cursor to the last row only.
pub const SIGNAL_ROWS: usize = 200;
/// Addresses the failed sign-in count reports at most, busiest first.
pub const FAILURE_ADDRESSES: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuditSignal {
    pub id: i64,
    pub at: String,
    pub actor: String,
    pub action: String,
    pub target: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LockoutSignal {
    pub username: Option<String>,
    pub ip: Option<String>,
    pub failures: i64,
    pub locked_until: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FailureSignal {
    pub ip: String,
    pub count: u64,
    /// Up to five of the names tried, in name order.
    pub usernames: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Signals {
    pub audit: Vec<AuditSignal>,
    /// The highest audit id read, or the newest in the log when nothing was asked yet.
    pub audit_cursor: i64,
    pub lockouts: Vec<LockoutSignal>,
    pub failures: Vec<FailureSignal>,
}

/// With no `after_audit_id`, nothing is returned and the cursor starts at the newest row, so the
/// first read does not replay history; lockouts and failures are bounded by the given times.
pub fn read_signals(
    db: &Db,
    after_audit_id: Option<i64>,
    actions: &[&str],
    lockouts_after: &str,
    failures_since: &str,
) -> Result<Signals> {
    db.with_conn(|conn| {
        let newest: i64 = conn
            .query_row("SELECT COALESCE(MAX(id), 0) FROM audit_log", [], |r| {
                r.get(0)
            })
            .map_db()?;
        let mut out = Signals {
            audit_cursor: newest,
            ..Signals::default()
        };
        if let Some(after) = after_audit_id {
            let list = serde_json::to_string(actions).unwrap_or_else(|_| "[]".to_owned());
            let mut stmt = conn
                .prepare(
                    "SELECT id, at, actor, action, target FROM audit_log
                     WHERE id > ?1 AND action IN (SELECT value FROM json_each(?2))
                     ORDER BY id LIMIT ?3",
                )
                .map_db()?;
            out.audit = stmt
                .query_map(params![after, list, SIGNAL_ROWS as i64], |r| {
                    Ok(AuditSignal {
                        id: r.get(0)?,
                        at: r.get(1)?,
                        actor: r.get(2)?,
                        action: r.get(3)?,
                        target: r.get(4)?,
                    })
                })
                .map_db()?
                .collect::<std::result::Result<_, _>>()
                .map_db()?;
            out.audit_cursor = match out.audit.last() {
                Some(last) if out.audit.len() == SIGNAL_ROWS => last.id,
                _ => newest.max(after),
            };
        }
        let mut stmt = conn
            .prepare(
                "SELECT username, ip, failures, locked_until, created_at FROM lockouts
                 WHERE created_at > ?1 ORDER BY created_at LIMIT ?2",
            )
            .map_db()?;
        out.lockouts = stmt
            .query_map(params![lockouts_after, SIGNAL_ROWS as i64], |r| {
                Ok(LockoutSignal {
                    username: r.get(0)?,
                    ip: r.get(1)?,
                    failures: r.get(2)?,
                    locked_until: r.get(3)?,
                    created_at: r.get(4)?,
                })
            })
            .map_db()?
            .collect::<std::result::Result<_, _>>()
            .map_db()?;
        let mut stmt = conn
            .prepare(
                "SELECT ip, COUNT(*), (SELECT json_group_array(username) FROM (
                     SELECT DISTINCT username FROM login_attempts b
                     WHERE b.ip = a.ip AND b.success = 0 AND b.at >= ?1
                     ORDER BY username LIMIT 5))
                 FROM login_attempts a WHERE success = 0 AND at >= ?1
                 GROUP BY ip ORDER BY COUNT(*) DESC, ip LIMIT ?2",
            )
            .map_db()?;
        out.failures = stmt
            .query_map(params![failures_since, FAILURE_ADDRESSES as i64], |r| {
                let names: String = r.get(2)?;
                Ok(FailureSignal {
                    ip: r.get(0)?,
                    count: r.get::<_, i64>(1)?.max(0) as u64,
                    usernames: serde_json::from_str(&names).unwrap_or_default(),
                })
            })
            .map_db()?
            .collect::<std::result::Result<_, _>>()
            .map_db()?;
        Ok(out)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repos::lockouts::{LoginSurface, record_login_attempt};

    fn audit(db: &Db, action: &str) {
        let entry = crate::NewAuditEntry {
            actor: "root".into(),
            action: action.into(),
            target: "x".into(),
            detail: Default::default(),
            outcome: xpanel_core::AuditOutcome::Ok,
            principal_id: None,
            ip: None,
        };
        db.transaction(|tx| crate::repos::audit::append_audit_tx(tx, &entry))
            .unwrap();
    }

    #[test]
    fn signals_start_at_the_present_then_read_after_their_cursors() {
        let db = Db::open_test().unwrap();
        audit(&db, "reconcile.failed");
        let first = read_signals(&db, None, &["reconcile.failed"], "", "").unwrap();
        assert!(first.audit.is_empty());
        assert!(first.audit_cursor > 0);
        audit(&db, "account.created");
        audit(&db, "reconcile.failed");
        let next = read_signals(
            &db,
            Some(first.audit_cursor),
            &["reconcile.failed"],
            "9999",
            "0000",
        )
        .unwrap();
        assert_eq!(next.audit.len(), 1);
        assert_eq!(next.audit[0].action, "reconcile.failed");
        assert_eq!(next.audit_cursor, first.audit_cursor + 2);
        for name in ["b", "a", "a"] {
            record_login_attempt(
                &db,
                LoginSurface::Panel,
                name,
                "203.0.113.9",
                false,
                None,
                None,
            )
            .unwrap();
        }
        record_login_attempt(
            &db,
            LoginSurface::Panel,
            "c",
            "203.0.113.9",
            true,
            None,
            None,
        )
        .unwrap();
        let failures = read_signals(&db, None, &[], "9999", "0000")
            .unwrap()
            .failures;
        assert_eq!(
            failures,
            vec![FailureSignal {
                ip: "203.0.113.9".into(),
                count: 3,
                usernames: vec!["a".into(), "b".into()],
            }]
        );
    }
}
