//! What an applied change left for later: the PHP pools of accounts that did not restart within
//! the time one change may take, and the databases when their server did not take them. Nothing
//! is undone for them. A saved change the server refused is kept here too. The record is a file, so a restart of the agent does not lose it.

use std::collections::BTreeSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, watch};
use xpanel_core::{Result, XpanelError};
use xpanel_state::atomic::atomic_write_json;

use crate::error::xpanel_err;
use crate::executor::{HostAction, LinuxHostExecutor, MARIADB_STOPPED};
use crate::routes::AgentAppState;

/// The name on every supported system.
const MARIADB_UNIT: &str = "mariadb";
const RECORD: &str = "generations/waiting.json";
/// How often a part that could not be done is tried again.
const RETRY: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Waiting {
    /// The units of the pools that still run their configuration from before.
    pub pools: BTreeSet<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub databases: Option<WaitingDatabases>,
    /// Why the server refused what is saved; the sites still run as before that change.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
}

/// The saved databases, users and rights MariaDB did not take yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitingDatabases {
    pub message: String,
    pub since: String,
}

/// Every generation starts MariaDB and holds all databases, whatever its change is about.
pub fn is_database_step(action: &HostAction) -> bool {
    match action {
        HostAction::Sql { .. } | HostAction::MariadbGrants { .. } => true,
        HostAction::Systemd { verb, unit } => verb == "start" && unit == MARIADB_UNIT,
        _ => false,
    }
}

/// Runs the database steps among `actions` for at most `time` and returns why they did not end.
pub async fn apply_databases<'a, F>(
    actions: &'a [HostAction],
    time: Duration,
    run: impl Fn(&'a HostAction) -> F,
) -> Option<String>
where
    F: Future<Output = Result<()>>,
{
    let steps = async {
        for action in actions.iter().filter(|a| is_database_step(a)) {
            run(action).await.map_err(|err| match action {
                HostAction::Systemd { .. } => {
                    tracing::warn!(error = %err.message, "MariaDB did not start");
                    xpanel_err(err.code, MARIADB_STOPPED)
                }
                _ => err,
            })?;
        }
        Ok::<(), XpanelError>(())
    };
    match tokio::time::timeout(time, steps).await {
        Ok(ended) => ended.err().map(|err| err.message),
        Err(_) => Some(format!(
            "MariaDB did not take the databases within {} s",
            time.as_secs()
        )),
    }
}

pub struct WaitingRecord {
    path: PathBuf,
    now: Mutex<Waiting>,
    added: Notify,
}

impl WaitingRecord {
    pub fn open(state_root: &Path) -> Self {
        let path = state_root.join(RECORD);
        let now = std::fs::read(&path)
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default();
        Self {
            path,
            now: Mutex::new(now),
            added: Notify::new(),
        }
    }

    pub fn get(&self) -> Waiting {
        self.now
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn update(&self, change: impl FnOnce(&mut Waiting)) -> Result<()> {
        let mut now = self.now.lock().unwrap_or_else(PoisonError::into_inner);
        let mut next = now.clone();
        change(&mut next);
        if next != *now {
            atomic_write_json(&self.path, &next, 0o600, None)?;
            *now = next;
        }
        Ok(())
    }

    pub fn add_pools(&self, units: impl IntoIterator<Item = String>) -> Result<()> {
        self.update(|w| w.pools.extend(units))?;
        self.added.notify_one();
        Ok(())
    }

    /// Before a unit is stopped or removed: a restart that waits would start it again.
    pub fn forget_pool(&self, unit: &str) -> Result<()> {
        self.update(|w| {
            w.pools.remove(unit);
        })
    }

    /// What the last run of the database steps left, `None` when MariaDB took all of them.
    pub fn set_databases(&self, failed: Option<String>) -> Result<()> {
        self.update(|w| {
            w.databases = failed.map(|message| WaitingDatabases {
                message,
                since: w
                    .databases
                    .take()
                    .map_or_else(crate::ports::now_iso_utc, |before| before.since),
            });
        })
    }

    /// How the last apply of what is saved ended, `None` when the server took it.
    pub fn set_refused(&self, why: Option<String>) {
        if let Err(e) = self.update(|w| w.refused = why) {
            tracing::warn!(error = %e.message, "how the last apply ended was not recorded");
        }
    }

    fn holds_pool(&self, unit: &str) -> bool {
        self.now
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pools
            .contains(unit)
    }
}

async fn restart_pool(state: &AgentAppState, executor: &LinuxHostExecutor, unit: String) {
    let waiting = &state.reconciler.waiting;
    if state.fenced.load(Ordering::SeqCst) || state.lifecycle.is_fenced() {
        return;
    }
    let Ok(_writer_guard) = crate::try_enter_writer_async(&state.admission).await else {
        return;
    };
    if !waiting.holds_pool(&unit) {
        return;
    }
    let restart = HostAction::Systemd {
        verb: "restart".to_owned(),
        unit: unit.clone(),
    };
    if let Err(err) = executor.run_action(&restart).await {
        tracing::warn!(unit, error = %err.message, "a PHP pool did not restart");
        let root = state.store.root_dir();
        if let Err(err) = crate::account_units::record(root, &unit, &err.message) {
            tracing::warn!(unit, error = %err.message, "its failure was not recorded");
        }
    }
    if let Err(err) = waiting.forget_pool(&unit) {
        tracing::warn!(unit, error = %err.message, "the restart was not recorded");
    }
}

/// Restarts the pools that wait, as many at once as a change does.
async fn restart_pools(state: &AgentAppState) {
    let executor = state.executor.for_unit_job();
    let pools = state.reconciler.waiting.get().pools;
    let runs: Vec<_> = pools
        .into_iter()
        .map(|unit| restart_pool(state, &executor, unit))
        .collect();
    futures::stream::iter(runs)
        .buffer_unordered(crate::account_pools::at_once())
        .collect::<()>()
        .await;
}

/// Gives MariaDB the databases that wait, once it answers.
async fn send_databases(state: &AgentAppState) {
    if state.reconciler.waiting.get().databases.is_none()
        || state.fenced.load(Ordering::SeqCst)
        || state.lifecycle.is_fenced()
        || state.executor.run_mariadb("SELECT 1;").await.is_err()
    {
        return;
    }
    let Ok(_writer_guard) = crate::try_enter_writer_async(&state.admission).await else {
        return;
    };
    if let Err(err) = state.reconciler.apply_waiting_databases().await {
        tracing::warn!(error = %err.message, "the databases that wait were not applied");
    }
}

/// Does what waits as soon as a change leaves something, and again after an interruption.
pub async fn run(state: Arc<AgentAppState>, mut shutdown: watch::Receiver<bool>) {
    loop {
        tokio::select! {
            () = async {
                restart_pools(&state).await;
                send_databases(&state).await;
            } => {}
            _ = shutdown.changed() => return,
        }
        tokio::select! {
            () = state.reconciler.waiting.added.notified() => {}
            () = tokio::time::sleep(RETRY) => {}
            _ = shutdown.changed() => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use xpanel_core::ErrorCode;

    #[test]
    fn a_pool_that_waits_is_kept_over_a_restart_until_it_ran_or_was_stopped() {
        let dir = crate::test_dir::TestDir::new("xpanel-waiting");
        std::fs::create_dir_all(dir.join("generations")).unwrap();
        let pool = |user: &str| format!("xpanel-php-fpm-{user}-8.3.service");
        let record = WaitingRecord::open(&dir);
        record.add_pools([pool("alice"), pool("bob")]).unwrap();
        record.forget_pool(&pool("alice")).unwrap();
        let again = WaitingRecord::open(&dir);
        assert!(again.holds_pool(&pool("bob")));
        assert!(!again.holds_pool(&pool("alice")));
    }

    #[tokio::test(start_paused = true)]
    async fn the_databases_wait_when_their_server_fails_or_hangs() {
        let systemd = |verb: &str| HostAction::Systemd {
            verb: verb.to_owned(),
            unit: MARIADB_UNIT.to_owned(),
        };
        let steps = [
            HostAction::SystemdDaemonReload,
            systemd("enable"),
            systemd("start"),
            HostAction::Sql {
                engine: "mariadb".to_owned(),
                statements: Vec::new(),
            },
            HostAction::MariadbGrants { users: Vec::new() },
        ];
        let time = Duration::from_secs(60);
        let ran = Mutex::new(0);
        let count = |_: &HostAction| *ran.lock().unwrap() += 1;
        let taken = apply_databases(&steps, time, |a| {
            count(a);
            async { Ok(()) }
        });
        assert_eq!(taken.await, None);
        assert_eq!(*ran.lock().unwrap(), 3, "only the database steps");
        let stopped = apply_databases(&steps, time, |a| {
            count(a);
            async { Err(XpanelError::new(ErrorCode::PreconditionFailed, "down")) }
        });
        assert_eq!(stopped.await.as_deref(), Some(MARIADB_STOPPED));
        assert_eq!(*ran.lock().unwrap(), 4, "the first failure ends them");
        let refused = apply_databases(&steps, time, |a| async move {
            match a {
                HostAction::Systemd { .. } => Ok(()),
                _ => Err(XpanelError::new(ErrorCode::PreconditionFailed, "refused")),
            }
        });
        assert_eq!(refused.await.as_deref(), Some("refused"));
        let hung = apply_databases(&steps, time, |_| std::future::pending());
        assert!(hung.await.unwrap().contains("60 s"));

        // The record keeps when they began to wait, and is empty once they are taken.
        let dir = crate::test_dir::TestDir::new("xpanel-waiting-databases");
        std::fs::create_dir_all(dir.join("generations")).unwrap();
        let record = WaitingRecord::open(&dir);
        record.set_databases(Some("down".to_owned())).unwrap();
        let first = record.get().databases.unwrap();
        record.set_databases(Some("locked".to_owned())).unwrap();
        let again = WaitingRecord::open(&dir).get().databases.unwrap();
        assert_eq!(
            (again.message.as_str(), again.since),
            ("locked", first.since)
        );
        record.set_databases(None).unwrap();
        assert_eq!(WaitingRecord::open(&dir).get(), Waiting::default());
    }
}
