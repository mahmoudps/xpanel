//! Database size limits: a MariaDB database over its limit keeps reads, deletes and drops, so its
//! owner can shrink it, and loses every privilege that adds data until it is under the limit again.
//!
//! Limits are root desired state in a panel file. The locks are this module's own record; the
//! compiler narrows the grants of a locked database, and the reconcile that follows a lock change
//! revokes or restores the privileges on the server.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{Value, json};
use xpanel_core::{AuditOutcome, ErrorCode, Result};
use xpanel_db::NewAuditEntry;

use crate::crypto_util::sha256_hex;
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::ports::{StateSnapshot, now_iso_millis_utc};
use crate::routes::AgentAppState;
use crate::state_store::{atomic_write_json, read_json_if_exists};

pub const DB_QUOTA_LIMITS: &str = "server/panel/db-quotas.json";
pub const DB_QUOTA_LOCKS: &str = "server/panel/db-quota-locks.json";
pub const DB_QUOTA_INTERVAL_SECS: u64 = 300;
const LIMIT_MAX_MB: u64 = 16_777_216;
/// What a database over its limit keeps.
const KEPT: [&str; 6] = [
    "SELECT",
    "DELETE",
    "DROP",
    "LOCK TABLES",
    "SHOW VIEW",
    "EXECUTE",
];

/// Saved limits in MiB by database name; a file that does not validate counts as no limits.
pub fn read_limits(root: &Path) -> BTreeMap<String, u64> {
    let raw: Option<Value> = read_json_if_exists(&root.join(DB_QUOTA_LIMITS))
        .ok()
        .flatten();
    let Some(limits) = raw
        .as_ref()
        .and_then(|v| v.get("limits"))
        .and_then(Value::as_object)
    else {
        return BTreeMap::new();
    };
    let parsed: Option<BTreeMap<String, u64>> = limits
        .iter()
        .map(|(k, v)| {
            v.as_u64()
                .filter(|n| (1..=LIMIT_MAX_MB).contains(n))
                .map(|n| (k.clone(), n))
        })
        .collect();
    parsed.unwrap_or_default()
}

pub fn read_locks(root: &Path) -> BTreeSet<String> {
    let raw: Option<Value> = read_json_if_exists(&root.join(DB_QUOTA_LOCKS))
        .ok()
        .flatten();
    raw.as_ref()
        .and_then(|v| v.get("locked"))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Saved privileges reduced to what a locked database keeps.
pub fn kept_privileges(privileges: Vec<String>) -> Vec<String> {
    privileges
        .into_iter()
        .filter(|p| KEPT.contains(&p.as_str()))
        .collect()
}

fn revision(limits: &BTreeMap<String, u64>) -> String {
    sha256_hex(format!("db-quotas:{}", json!(limits)).as_bytes())
}

pub fn sizes_sql(names: &[&str]) -> Result<String> {
    let quoted: Vec<String> = names
        .iter()
        .map(|n| xpanel_os::db::quote_string(n))
        .collect::<Result<_>>()?;
    Ok(format!(
        "SELECT s.schema_name, COALESCE(SUM(t.data_length + t.index_length), 0) FROM information_schema.schemata s LEFT JOIN information_schema.tables t ON t.table_schema = s.schema_name WHERE s.schema_name IN ({}) GROUP BY s.schema_name;",
        quoted.join(", ")
    ))
}

pub fn parse_sizes(stdout: &str) -> BTreeMap<String, u64> {
    stdout
        .lines()
        .filter_map(|l| {
            let (name, size) = l.split_once('\t')?;
            Some((name.to_owned(), size.trim().parse().ok()?))
        })
        .collect()
}

/// The locks after a measurement: a database is locked while its size is over its limit, and
/// names of databases that no longer exist are dropped.
pub fn next_locks(
    databases: &[&str],
    limits: &BTreeMap<String, u64>,
    sizes: &BTreeMap<String, u64>,
) -> BTreeSet<String> {
    databases
        .iter()
        .filter(|name| {
            limits.get(**name).is_some_and(|mb| {
                sizes.get(**name).copied().unwrap_or(0) > mb.saturating_mul(1024 * 1024)
            })
        })
        .map(|n| (*n).to_owned())
        .collect()
}

fn live_databases(snapshot: &StateSnapshot) -> Vec<(&str, &str)> {
    snapshot
        .databases
        .iter()
        .filter(|d| (d.engine.is_empty() || d.engine == "mariadb") && d.trashed_at.is_none())
        .map(|d| (d.name.as_str(), d.account_id.as_str()))
        .collect()
}

async fn measure(st: &AgentAppState, names: &[&str]) -> Option<BTreeMap<String, u64>> {
    if names.is_empty() {
        return Some(BTreeMap::new());
    }
    let sql = sizes_sql(names).ok()?;
    st.executor
        .run_mariadb(&sql)
        .await
        .ok()
        .map(|out| parse_sizes(&out))
}

fn report(
    snapshot: &StateSnapshot,
    limits: &BTreeMap<String, u64>,
    locks: &BTreeSet<String>,
    sizes: Option<&BTreeMap<String, u64>>,
) -> Value {
    let rows: Vec<Value> = live_databases(snapshot)
        .into_iter()
        .map(|(name, account_id)| {
            let account = snapshot
                .accounts
                .iter()
                .find(|a| a.account.id == account_id)
                .map(|a| a.account.username.clone())
                .unwrap_or_default();
            json!({
                "database": name,
                "account": account,
                // A database MariaDB did not report was not measured, so its size is unknown.
                "sizeBytes": sizes.and_then(|s| s.get(name).copied()),
                "limitMb": limits.get(name),
                "locked": locks.contains(name),
            })
        })
        .collect();
    json!({
        "revision": revision(limits),
        "observedAt": now_iso_millis_utc(),
        "state": if sizes.is_some() { "read" } else { "unavailable" },
        "rows": rows,
    })
}

/// `GET /host/databases/quota`.
pub async fn view(st: &AgentAppState) -> Result<Value> {
    let snapshot = st.store.live().read_snapshot()?;
    let root = st.store.root_dir();
    let names: Vec<&str> = live_databases(&snapshot)
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    let sizes = measure(st, &names).await;
    Ok(report(
        &snapshot,
        &read_limits(root),
        &read_locks(root),
        sizes.as_ref(),
    ))
}

/// Measures, updates the locks and reconciles once when one changed. Idle with no limits and no
/// locks: no SQL runs at all. Returns the outcome line for the scheduler ledger.
pub async fn enforce(st: &AgentAppState, actor: &str) -> Result<String> {
    let snapshot = st.store.read_snapshot()?;
    let root = st.store.root_dir();
    let limits = read_limits(root);
    let locks = read_locks(root);
    if limits.is_empty() && locks.is_empty() {
        return Ok("no limits".to_owned());
    }
    let names: Vec<&str> = live_databases(&snapshot)
        .into_iter()
        .map(|(n, _)| n)
        .collect();
    let Some(sizes) = measure(st, &names).await else {
        return Err(xpanel_err(
            ErrorCode::EngineUnavailable,
            "database sizes could not be read from MariaDB",
        ));
    };
    let next = next_locks(&names, &limits, &sizes);
    if next == locks {
        return Ok(format!("{} locked", next.len()));
    }
    // The record is durable before the grants change, so any reconcile in between keeps it.
    atomic_write_json(
        &root.join(DB_QUOTA_LOCKS),
        &json!({ "locked": next.iter().collect::<Vec<_>>() }),
        0o640,
    )?;
    let known: BTreeSet<&str> = names.iter().copied().collect();
    for (name, locked) in next.difference(&locks).map(|n| (n, true)).chain(
        locks
            .difference(&next)
            .filter(|n| known.contains(n.as_str()))
            .map(|n| (n, false)),
    ) {
        let _ = st
            .db
            .append_audit(NewAuditEntry {
                actor: actor.to_owned(),
                action: if locked {
                    "database.quota.locked"
                } else {
                    "database.quota.unlocked"
                }
                .to_owned(),
                target: format!("database:{name}"),
                detail: BTreeMap::from([("limitMb".to_owned(), json!(limits.get(name)))]),
                outcome: AuditOutcome::Ok,
                principal_id: None,
                ip: None,
            })
            .await;
    }
    let outcome = st
        .reconciler
        .reconcile_async(false, actor, Default::default())
        .await?;
    if let Some(why) = outcome.databases_waiting {
        return Err(xpanel_err(ErrorCode::ServiceUnavailable, why));
    }
    Ok(format!("{} locked", next.len()))
}

/// `PUT /host/databases/quota` `{ database, limitMb | null, expectedRevision }`: saves one limit,
/// enforces it at once and returns the view.
pub async fn put(st: &AgentAppState, body: &Value) -> Result<Value> {
    let invalid = |msg: &str| xpanel_err(ErrorCode::Validation, msg);
    let database = body
        .get("database")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("database is required"))?;
    let limit = match body.get("limitMb") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_u64()
                .filter(|n| (1..=LIMIT_MAX_MB).contains(n))
                .ok_or_else(|| {
                    invalid("limitMb must be a whole number of MiB from 1 to 16777216, or null")
                })?,
        ),
    };
    let snapshot = st.store.read_snapshot()?;
    if !live_databases(&snapshot)
        .iter()
        .any(|(n, _)| *n == database)
    {
        return Err(xpanel_err(
            ErrorCode::NotFound,
            "no MariaDB database of that name",
        ));
    }
    let root = st.store.root_dir();
    let mut limits = read_limits(root);
    if body.get("expectedRevision").and_then(Value::as_str) != Some(revision(&limits).as_str()) {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            "database limits changed; reload before saving",
            &[("stateChanged", json!(false))],
        ));
    }
    match limit {
        Some(mb) => limits.insert(database.to_owned(), mb),
        None => limits.remove(database),
    };
    atomic_write_json(
        &root.join(DB_QUOTA_LIMITS),
        &json!({ "limits": limits }),
        0o640,
    )?;
    // The limit is saved; a failed enforcement is retried by the scheduler and shows in its run.
    let _ = enforce(st, "system:database-quota").await;
    view(st).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_database_over_its_limit_is_locked_and_unlocked_under_it() {
        let mib = 1024 * 1024;
        let limits = BTreeMap::from([("a_db".to_owned(), 10), ("b_db".to_owned(), 10)]);
        let sizes = BTreeMap::from([("a_db".to_owned(), 11 * mib), ("b_db".to_owned(), 10 * mib)]);
        let locks = next_locks(&["a_db", "b_db", "c_db"], &limits, &sizes);
        assert_eq!(locks, BTreeSet::from(["a_db".to_owned()]));
        let shrunk = BTreeMap::from([("a_db".to_owned(), 9 * mib)]);
        assert!(next_locks(&["a_db"], &limits, &shrunk).is_empty());
        // A removed database leaves no lock behind.
        assert!(next_locks(&[], &limits, &sizes).is_empty());
    }

    #[test]
    fn a_locked_database_keeps_only_read_and_shrink_rights() {
        let saved = [
            "SELECT",
            "INSERT",
            "UPDATE",
            "DELETE",
            "CREATE",
            "DROP",
            "ALTER",
            "LOCK TABLES",
        ]
        .map(str::to_owned)
        .to_vec();
        assert_eq!(
            kept_privileges(saved),
            ["SELECT", "DELETE", "DROP", "LOCK TABLES"]
        );
    }

    #[test]
    fn sizes_are_queried_with_quoted_names_and_parsed() {
        let sql = sizes_sql(&["a_db", "b_db"]).unwrap();
        assert!(sql.contains("IN ('a_db', 'b_db')"), "{sql}");
        // A database without tables is measured as 0 bytes, not left out.
        assert!(
            sql.contains("information_schema.schemata s LEFT JOIN information_schema.tables t"),
            "{sql}"
        );
        let parsed = parse_sizes("a_db\t4096\nb_db\t0\nbroken\n");
        assert_eq!(
            parsed,
            BTreeMap::from([("a_db".to_owned(), 4096), ("b_db".to_owned(), 0)])
        );
    }

    #[test]
    fn limits_and_locks_read_from_their_panel_files() {
        let dir = crate::test_dir::TestDir::new("xpanel-dbq");
        std::fs::create_dir_all(dir.join("server/panel")).unwrap();
        std::fs::write(dir.join(DB_QUOTA_LIMITS), r#"{"limits":{"a_db":5}}"#).unwrap();
        std::fs::write(dir.join(DB_QUOTA_LOCKS), r#"{"locked":["a_db"]}"#).unwrap();
        assert_eq!(read_limits(&dir), BTreeMap::from([("a_db".to_owned(), 5)]));
        assert_eq!(read_locks(&dir), BTreeSet::from(["a_db".to_owned()]));
        std::fs::write(dir.join(DB_QUOTA_LIMITS), r#"{"limits":{"a_db":0}}"#).unwrap();
        assert!(read_limits(&dir).is_empty());
    }
}
