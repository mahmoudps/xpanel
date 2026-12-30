//! Fair use of MariaDB. How many connections a database user may hold at once and how long one of
//! its statements may run, for every account or for one: MariaDB enforces both itself, so a website
//! that runs wild fills its own share and never the server. With `measure`, MariaDB also counts how
//! long it worked for each user; the counts of the last night and of today are what the page shows.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;

use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};
use xpanel_os::db::quote_string;

use crate::error::xpanel_err;
use crate::host_call::{self as call, HostCall};
use crate::ports::{StateSnapshot, now_iso_millis_utc};
use crate::routes::AgentAppState;
use crate::state_store::{atomic_write_json, read_json_if_exists};

const POLICY: &str = "panel/db-use.json";
const COUNTS: &str = "/var/lib/xpanel/svc/db-use.json";
pub(crate) const INTERVAL_SECS: u64 = 300;
const MOST_CONNECTIONS: u32 = 10_000;
const MOST_SECONDS: u32 = 86_400;
const OUT_OF_RANGE: &str =
    "a user may hold 1 to 10000 connections, and a statement may run 1 to 86400 seconds";

/// One change at a time reads and writes the saved limits.
static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// `None` is no limit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Limits {
    connections: Option<u32>,
    seconds: Option<u32>,
}

impl Limits {
    fn hold(self) -> bool {
        self.connections
            .is_none_or(|n| (1..=MOST_CONNECTIONS).contains(&n))
            && self.seconds.is_none_or(|n| (1..=MOST_SECONDS).contains(&n))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Policy {
    /// The limits of every account without its own.
    connections: Option<u32>,
    seconds: Option<u32>,
    measure: bool,
    /// The accounts with limits of their own, by username.
    #[serde(default)]
    accounts: BTreeMap<String, Limits>,
}

impl Policy {
    fn everyone(&self) -> Limits {
        Limits {
            connections: self.connections,
            seconds: self.seconds,
        }
    }

    fn of(&self, account: &str) -> Limits {
        let own = self.accounts.get(account).copied();
        own.unwrap_or_else(|| self.everyone())
    }
}

/// What MariaDB did for one user: seconds of work, rows it read, statements it stopped for running
/// too long. MariaDB counts one stopped statement more than once, so only zero or not is told.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Work {
    seconds: f64,
    rows: u64,
    stopped: u64,
}

impl Work {
    fn and(self, other: Self) -> Self {
        Self {
            seconds: self.seconds + other.seconds,
            rows: self.rows.saturating_add(other.rows),
            stopped: self.stopped.saturating_add(other.stopped),
        }
    }
}

/// The counts of the day before, kept when the counters start again at night.
#[derive(Default, Serialize, Deserialize)]
struct Counts {
    /// When the kept counts began, and when they ended.
    from: Option<String>,
    until: Option<String>,
    #[serde(default)]
    users: HashMap<String, Work>,
}

/// What the running server says.
#[derive(Default)]
struct Seen {
    /// The limits of a user at each host it signs in from.
    limits: Vec<(String, String, Limits)>,
    /// Connections and those at work.
    now: HashMap<String, (u64, u64)>,
    work: HashMap<String, Work>,
    most: u64,
    measured: bool,
    up_secs: i64,
}

/// The MariaDB users of every account, by name.
fn users(snapshot: &StateSnapshot) -> BTreeMap<&str, &str> {
    let accounts: HashMap<&str, &str> = snapshot
        .accounts
        .iter()
        .map(|a| (a.account.id.as_str(), a.account.username.as_str()))
        .collect();
    snapshot
        .database_users
        .iter()
        .filter(|u| u.engine.is_empty() || u.engine == "mariadb")
        .filter_map(|u| Some((u.name.as_str(), *accounts.get(u.account_id.as_str())?)))
        .collect()
}

fn read_sql(users: &BTreeMap<&str, &str>) -> Result<String> {
    let mut sql = String::from(
        "SELECT 'server', @@max_connections, @@userstat, (SELECT VARIABLE_VALUE FROM information_schema.GLOBAL_STATUS WHERE VARIABLE_NAME = 'UPTIME');\n\
         SELECT 'now', USER, COUNT(*), SUM(COMMAND <> 'Sleep') FROM information_schema.PROCESSLIST GROUP BY USER;\n\
         SELECT 'work', USER, BUSY_TIME, ROWS_READ, MAX_STATEMENT_TIME_EXCEEDED FROM information_schema.USER_STATISTICS;\n",
    );
    if !users.is_empty() {
        let names: Vec<String> = users
            .keys()
            .map(|name| quote_string(name))
            .collect::<Result<_>>()?;
        sql.push_str(&format!(
            "SELECT 'limit', User, Host, max_user_connections, max_statement_time FROM mysql.user WHERE User IN ({});\n",
            names.join(", ")
        ));
    }
    Ok(sql)
}

fn parse(out: &str) -> Seen {
    let mut seen = Seen::default();
    let limit = |raw: &str| raw.parse::<f64>().ok().map(|n| n as u32).filter(|n| *n > 0);
    for line in out.lines() {
        match line.split('\t').collect::<Vec<_>>()[..] {
            ["server", most, measured, up] => {
                seen.most = most.parse().unwrap_or(0);
                seen.measured = measured == "1";
                seen.up_secs = up.parse().unwrap_or(0);
            }
            ["now", user, all, busy] => {
                let count = |raw: &str| raw.parse().unwrap_or(0);
                seen.now.insert(user.to_owned(), (count(all), count(busy)));
            }
            ["work", user, seconds, rows, stopped] => {
                let work = Work {
                    seconds: seconds.parse().unwrap_or(0.0),
                    rows: rows.parse().unwrap_or(0),
                    stopped: stopped.parse().unwrap_or(0),
                };
                seen.work.insert(user.to_owned(), work);
            }
            ["limit", user, host, connections, seconds] => {
                let limits = Limits {
                    connections: limit(connections),
                    seconds: limit(seconds),
                };
                seen.limits.push((user.to_owned(), host.to_owned(), limits));
            }
            _ => {}
        }
    }
    seen
}

async fn look(state: &AgentAppState, users: &BTreeMap<&str, &str>) -> Result<Seen> {
    Ok(parse(&state.executor.run_mariadb(&read_sql(users)?).await?))
}

/// The statements that bring the server to what is saved; none when it is there.
fn changes(policy: &Policy, users: &BTreeMap<&str, &str>, seen: &Seen) -> Result<Vec<String>> {
    let mut sql = Vec::new();
    for (user, host, has) in &seen.limits {
        let Some(account) = users.get(user.as_str()) else {
            continue;
        };
        let wants = policy.of(account);
        if wants != *has {
            sql.push(format!(
                "ALTER USER {}@{} WITH MAX_USER_CONNECTIONS {} MAX_STATEMENT_TIME {};",
                quote_string(user)?,
                quote_string(host)?,
                wants.connections.unwrap_or(0),
                wants.seconds.unwrap_or(0)
            ));
        }
    }
    if policy.measure != seen.measured {
        sql.push(format!(
            "SET GLOBAL userstat = {};",
            u8::from(policy.measure)
        ));
    }
    Ok(sql)
}

/// Brings the server to what is saved. A server where nothing was ever saved is left as it is.
pub(crate) async fn enforce(state: &AgentAppState) -> Result<String> {
    let Some(policy) = call::saved::<Policy>(state, POLICY)? else {
        return Ok("no limits".to_owned());
    };
    let snapshot = state.store.read_snapshot()?;
    let users = users(&snapshot);
    let sql = changes(&policy, &users, &look(state, &users).await?)?;
    if !sql.is_empty() {
        state.executor.run_mariadb(&sql.join("\n")).await?;
    }
    Ok(format!("{} changed", sql.len()))
}

fn iso_ago(secs: i64) -> String {
    crate::server_health::iso_millis(
        time::OffsetDateTime::now_utc() - time::Duration::seconds(secs),
    )
}

/// Starts the counts of a new day, and keeps those of the day that ends.
pub(crate) async fn nightly(state: &AgentAppState) -> Result<()> {
    if !call::saved::<Policy>(state, POLICY)?.is_some_and(|p| p.measure) {
        return Ok(());
    }
    let last: Counts = read_json_if_exists(Path::new(COUNTS))?.unwrap_or_default();
    let seen = look(state, &BTreeMap::new()).await?;
    let started = iso_ago(seen.up_secs);
    let counts = Counts {
        // A server that started since then began to count when it started.
        from: Some(last.until.filter(|at| *at > started).unwrap_or(started)),
        until: Some(now_iso_millis_utc()),
        users: seen.work,
    };
    atomic_write_json(Path::new(COUNTS), &counts, 0o600)?;
    state.executor.run_mariadb("FLUSH USER_STATISTICS;").await?;
    Ok(())
}

/// The accounts that have a MariaDB user, the busiest first.
fn rows(
    policy: &Policy,
    users: &BTreeMap<&str, &str>,
    seen: Option<&Seen>,
    kept: &Counts,
) -> Vec<Value> {
    let mut of: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (user, account) in users {
        of.entry(account).or_default().push(user);
    }
    let measured = seen.is_some_and(|s| s.measured);
    let mut rows: Vec<(f64, u64, Value)> = of
        .into_iter()
        .map(|(account, users)| {
            let limits = policy.of(account);
            let work = users.iter().fold(Work::default(), |sum, user| {
                [seen.and_then(|s| s.work.get(*user)), kept.users.get(*user)]
                    .into_iter()
                    .flatten()
                    .fold(sum, |sum, work| sum.and(*work))
            });
            let now = |user: &&str| {
                seen.and_then(|s| s.now.get(*user))
                    .copied()
                    .unwrap_or_default()
            };
            let all: u64 = users.iter().map(|user| now(user).0).sum();
            // The limit is that of one user, so one user at its limit is what a website feels.
            let full = users.iter().any(|user| {
                limits
                    .connections
                    .is_some_and(|most| now(user).0 >= u64::from(most))
            });
            let row = json!({
                "account": account,
                "users": users.len(),
                "connections": seen.map(|_| all),
                "running": seen.map(|_| users.iter().map(|user| now(user).1).sum::<u64>()),
                "full": full,
                "limits": limits,
                "own": policy.accounts.contains_key(account),
                "seconds": measured.then(|| (work.seconds * 10.0).round() / 10.0),
                "rowsRead": measured.then_some(work.rows),
                "stopped": measured.then_some(work.stopped > 0),
            });
            (work.seconds, all, row)
        })
        .collect();
    rows.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.cmp(&a.1)));
    rows.into_iter().map(|(_, _, row)| row).collect()
}

async fn view_of(state: &AgentAppState) -> Result<Value> {
    let policy: Policy = call::saved(state, POLICY)?.unwrap_or_default();
    let snapshot = state.store.live().read_snapshot()?;
    let users = users(&snapshot);
    let seen = look(state, &users).await.ok();
    let kept: Counts = if policy.measure {
        read_json_if_exists(Path::new(COUNTS))?.unwrap_or_default()
    } else {
        Counts::default()
    };
    let since = seen
        .as_ref()
        .filter(|s| s.measured)
        .map(|s| kept.from.clone().unwrap_or_else(|| iso_ago(s.up_secs)));
    let total: Option<u64> = seen
        .as_ref()
        .map(|s| s.now.values().map(|(all, _)| all).sum());
    let waiting = match &seen {
        Some(seen) => changes(&policy, &users, seen)?.len(),
        None => 0,
    };
    Ok(json!({
        "revision": call::revision(&policy),
        "state": if seen.is_some() { "read" } else { "unavailable" },
        "observedAt": now_iso_millis_utc(),
        "rows": rows(&policy, &users, seen.as_ref(), &kept),
        "policy": policy,
        "server": { "connections": total, "mostConnections": seen.as_ref().map(|s| s.most) },
        "since": since,
        "waiting": call::saved::<Policy>(state, POLICY)?.map_or(0, |_| waiting),
    }))
}

async fn view(op: HostCall) -> Result<Value> {
    view_of(&op.state).await
}

/// Saves the limits, sets them at once and returns the view.
async fn keep(op: &HostCall, previous: &Policy, next: Policy) -> Result<Value> {
    if !next.everyone().hold() || !next.accounts.values().all(|limits| limits.hold()) {
        return Err(xpanel_err(ErrorCode::Validation, OUT_OF_RANGE));
    }
    let snapshot = op.state.store.read_snapshot()?;
    let known: BTreeSet<&str> = snapshot
        .accounts
        .iter()
        .map(|a| a.account.username.as_str())
        .collect();
    let new = |name: &&String| !previous.accounts.contains_key(*name);
    if next
        .accounts
        .keys()
        .filter(new)
        .any(|name| !known.contains(name.as_str()))
    {
        return Err(xpanel_err(ErrorCode::NotFound, "no such account"));
    }
    let next = Policy {
        // An account that left takes its limits with it.
        accounts: next
            .accounts
            .into_iter()
            .filter(|(name, _)| known.contains(name.as_str()))
            .collect(),
        ..next
    };
    call::save(&op.state, POLICY, &next)?;
    // Saved is saved: a server that is down gets the limits from the next round.
    let _ = enforce(&op.state).await;
    view_of(&op.state).await
}

/// `{ policy, expectedRevision }`.
async fn save(op: HostCall) -> Result<Value> {
    let _held = ONE.lock().await;
    let previous: Policy = call::saved(&op.state, POLICY)?.unwrap_or_default();
    let next = op.policy(&previous)?;
    keep(&op, &previous, next).await
}

/// `{ account, connections, seconds }` gives one account limits of its own, where null is no
/// limit; `{ account, own: false }` gives it those of every account again.
async fn save_account(op: HostCall) -> Result<Value> {
    let _held = ONE.lock().await;
    let previous: Policy = call::saved(&op.state, POLICY)?.unwrap_or_default();
    let mut next = previous.clone();
    let mut body = op.body.clone();
    let account = body["account"].take();
    let account = account
        .as_str()
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "name the account"))?;
    if body["own"].as_bool() == Some(false) {
        next.accounts.remove(account);
    } else {
        let limits = json!({ "connections": body["connections"], "seconds": body["seconds"] });
        let limits = serde_json::from_value(limits)
            .map_err(|_| xpanel_err(ErrorCode::Validation, OUT_OF_RANGE))?;
        next.accounts.insert(account.to_owned(), limits);
    }
    keep(&op, &previous, next).await
}

async fn slow_queries(op: HostCall) -> Result<Value> {
    let snapshot = op.state.store.live().read_snapshot()?;
    crate::slow_queries::view(&op.state, &users(&snapshot)).await
}

/// The slow queries of one account: only its own users, and never the name of another account.
pub(crate) async fn account_slow_queries(state: &AgentAppState, username: &str) -> Result<Value> {
    let snapshot = state.store.read_snapshot()?;
    let mut own = users(&snapshot);
    own.retain(|_, account| *account == username);
    crate::slow_queries::view(state, &own).await
}

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    Router::new()
        .route(
            "/host/databases/use",
            call::get(view).merge(call::put(save)),
        )
        .route("/host/databases/use/account", call::post(save_account))
        .route("/host/databases/slow-queries", call::get(slow_queries))
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUT: &str = "server\t151\t0\t7200\nnow\tcedar_wp\t4\t1\nnow\troot\t1\t1\n\
        limit\tcedar_wp\tlocalhost\t0\t0.000000\nlimit\tcedar_shop\tlocalhost\t4\t60.000000\n\
        limit\tharbor_wp\tlocalhost\t4\t60.000000\nlimit\tsomebody\tlocalhost\t0\t0.000000\n";

    fn people() -> BTreeMap<&'static str, &'static str> {
        BTreeMap::from([
            ("cedar_wp", "cedar"),
            ("cedar_shop", "cedar"),
            ("harbor_wp", "harbor"),
        ])
    }

    fn policy() -> Policy {
        Policy {
            connections: Some(4),
            seconds: Some(60),
            measure: true,
            accounts: BTreeMap::from([("harbor".to_owned(), Limits::default())]),
        }
    }

    #[test]
    fn only_the_users_that_differ_are_changed_and_never_somebody_else() {
        let sql = changes(&policy(), &people(), &parse(OUT)).unwrap();
        assert_eq!(
            sql,
            [
                "ALTER USER 'cedar_wp'@'localhost' WITH MAX_USER_CONNECTIONS 4 MAX_STATEMENT_TIME 60;",
                "ALTER USER 'harbor_wp'@'localhost' WITH MAX_USER_CONNECTIONS 0 MAX_STATEMENT_TIME 0;",
                "SET GLOBAL userstat = 1;",
            ]
        );
    }

    #[test]
    fn an_account_shows_the_work_of_all_its_users_and_which_is_full() {
        let out = "server\t151\t1\t7200\nnow\tcedar_wp\t4\t1\nnow\tcedar_shop\t1\t0\n\
            work\tcedar_wp\t12.5\t900\t0\nwork\tcedar_shop\t1.5\t100\t2\n";
        let kept = Counts {
            users: HashMap::from([(
                "cedar_wp".to_owned(),
                Work {
                    seconds: 6.0,
                    rows: 50,
                    stopped: 0,
                },
            )]),
            ..Counts::default()
        };
        let all = rows(&policy(), &people(), Some(&parse(out)), &kept);
        assert_eq!(all[0]["account"], "cedar");
        assert_eq!(
            (&all[0]["seconds"], &all[0]["rowsRead"], &all[0]["stopped"]),
            (&json!(20.0), &json!(1050), &json!(true))
        );
        assert_eq!(
            (&all[0]["connections"], &all[0]["running"], &all[0]["full"]),
            (&json!(5), &json!(1), &json!(true))
        );
        assert_eq!(
            (&all[1]["own"], &all[1]["full"]),
            (&json!(true), &json!(false))
        );
    }

    #[test]
    fn work_nobody_measured_is_unknown_and_not_zero() {
        let all = rows(&policy(), &people(), Some(&parse(OUT)), &Counts::default());
        assert!(all.iter().all(|row| row["seconds"].is_null()));
        let down = rows(&policy(), &people(), None, &Counts::default());
        assert!(down.iter().all(|row| row["connections"].is_null()));
    }

    #[test]
    fn a_limit_of_nothing_is_refused() {
        let limits = |connections, seconds| {
            Limits {
                connections,
                seconds,
            }
            .hold()
        };
        assert!(limits(None, None) && limits(Some(1), Some(86_400)));
        assert!(!limits(Some(0), None) && !limits(None, Some(86_401)));
    }
}
