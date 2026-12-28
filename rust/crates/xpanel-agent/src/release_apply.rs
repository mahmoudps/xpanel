//! Applies the configuration when the agent starts. On another release it does so as a job, so what
//! the release renders differently reaches the server without waiting for the next change. On the
//! same release it applies what was saved while the agent was away, and only a refusal is a job.
//!
//! The upgrade itself is finished by then: a configuration the host refuses is rolled back by the
//! reconciler, ends its job as failed with the reason and is tried again later, and the release
//! stays. Before that the release puts its own units and panel site in place, and starts the panel
//! again when a unit changed: the release before made the update and wrote its own. A unit of one account that does not start is passed, as in every change that is not that
//! account's own. The jobs are the record of what was applied; there is no second state file.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::{oneshot, watch};
use xpanel_core::Result;
use xpanel_lifecycle::error::LifecycleError;
use xpanel_lifecycle::tls::ensure_ingress_include;
use xpanel_lifecycle::transition::{LifecyclePaths, run_systemctl, settle_host_files};

use crate::job_progress::{JobSpec, TrackedJobs};
use crate::ports::{AgentDbPort, BoxFuture, LiveEvent, LiveEventScope};
use crate::routes::AgentAppState;

pub const JOB_KIND: &str = "system.configuration";
const ACTOR: &str = "system:release";
/// The upgrade that started this agent holds its barrier for some seconds more, and so does a server
/// that still starts its services.
const WHILE_FENCED: Duration = Duration::from_secs(5);
const RETRY: Duration = Duration::from_secs(3600);
/// A server that takes longer than this to start has a unit that hangs, and the configuration no
/// longer waits for it.
const STARTS_WITHIN: Duration = Duration::from_secs(600);

/// True while the server starts: a service that the configuration reloads may not be up yet. The
/// target is active once every service has started or failed. The state of the whole system would
/// also wait for the missed tasks of the accounts, which systemd makes up for at the start.
fn still_starting(services_target: &str, waited: Duration) -> bool {
    waited < STARTS_WITHIN && matches!(services_target.trim(), "inactive" | "activating")
}

async fn services_target() -> String {
    tokio::task::spawn_blocking(|| {
        let show = ["show", "--property=ActiveState", "--value"];
        run_systemctl(
            &LifecyclePaths::default(),
            &[&show[..], &["multi-user.target"]].concat(),
        )
    })
    .await
    .ok()
    .and_then(|state| state.ok())
    .unwrap_or_default()
}

/// Runs `apply`, as a job unless the newest such job applied `release`. A server without an applied
/// configuration has nothing to renew: its setup applies the first one.
async fn apply_once<F>(
    db: &dyn AgentDbPort,
    jobs: &Arc<TrackedJobs>,
    release: &str,
    apply: F,
) -> Result<()>
where
    F: Future<Output = Result<Value>> + Send + 'static,
{
    let mut apply: BoxFuture<'static, Result<Value>> = Box::pin(apply);
    if db.latest_active_generation().await?.is_none() {
        return Ok(());
    }
    let last = db.list_durable_jobs(Some(JOB_KIND), None, 1).await?;
    if last
        .first()
        .is_some_and(|j| j.status == "succeeded" && j.detail["result"]["release"] == release)
    {
        match apply.await {
            Ok(_) => return Ok(()),
            Err(e) => apply = Box::pin(std::future::ready(Err(e))),
        }
    }
    let spec = JobSpec {
        kind: JOB_KIND,
        account_id: None,
        actor: ACTOR.to_owned(),
        summary: format!("Apply the configuration of release {release}"),
        steps: &[],
        cancellable: false,
    };
    let release = release.to_owned();
    jobs.run(spec, async move {
        let outcome = apply.await?;
        Ok(json!({ "release": release, "outcome": outcome }))
    })
    .await?;
    Ok(())
}

/// True when the panel starts again, with the units of this release.
async fn own_units() -> std::result::Result<bool, String> {
    tokio::task::spawn_blocking(|| {
        let paths = LifecyclePaths::default();
        // A server brought back from a backup has another secret than the one nginx sends.
        if ensure_ingress_include()? {
            run_systemctl(&paths, &["try-reload-or-restart", "nginx.service"])?;
        }
        let changed = settle_host_files(&paths)?;
        if changed {
            // The agent last: its stop ends this systemctl, which asks for one service at a time.
            let services = ["xpanel-api.service", "xpanel-agent.service"];
            run_systemctl(&paths, &["restart", "--no-block", services[0], services[1]])?;
        }
        Ok(changed)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e: LifecycleError| e.to_string())
}

/// Ends once the configuration of the installed release is applied. `units_in_place` is told when the
/// panel no longer starts again for units of this release, and dropped when it does.
pub async fn run(
    state: Arc<AgentAppState>,
    mut shutdown: watch::Receiver<bool>,
    units_in_place: oneshot::Sender<()>,
) {
    let mut units_in_place = Some(units_in_place);
    let Some(release) = xpanel_os::panel_release::installed() else {
        return;
    };
    let began = tokio::time::Instant::now();
    loop {
        let fenced = state.fenced.load(Ordering::SeqCst)
            || state.lifecycle.is_fenced()
            || still_starting(&services_target().await, began.elapsed());
        let wait = match crate::try_enter_writer_async(&state.admission).await {
            Ok(_writer_guard) if !fenced => {
                match own_units().await {
                    Ok(true) => return,
                    Ok(false) => {}
                    Err(e) => {
                        tracing::warn!(release, error = %e, "the units of this release were not put in place");
                    }
                }
                if let Some(told) = units_in_place.take() {
                    let _ = told.send(());
                }
                let reconciler = state.reconciler.clone();
                let apply = async move {
                    let scope = LiveEventScope {
                        account_id: None,
                        reseller_id: None,
                    };
                    Ok(json!(
                        reconciler.reconcile_async(false, ACTOR, scope).await?
                    ))
                };
                let jobs = state.backups.tracked();
                let applied = apply_once(state.db.as_ref(), &jobs, &release, apply).await;
                // What a page asked of the server meanwhile may have come back empty.
                state.reconciler.emit_event(LiveEvent {
                    id: uuid::Uuid::new_v4().to_string(),
                    at: crate::ports::now_iso_utc(),
                    kind: "agent.changed".to_owned(),
                    scope: LiveEventScope::default(),
                    data: json!({}),
                });
                match applied {
                    Ok(()) => return,
                    Err(e) => {
                        tracing::warn!(release, error = %e.message, "the configuration of this release was not applied; it is tried again in an hour");
                        RETRY
                    }
                }
            }
            _ => WHILE_FENCED,
        };
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = shutdown.changed() => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::xpanel_err;
    use crate::state_store::LocalAgentDb;
    use std::sync::atomic::AtomicUsize;
    use xpanel_core::ErrorCode;

    #[test]
    fn the_configuration_waits_for_the_services_of_a_server_that_starts() {
        let soon = Duration::from_secs(3);
        assert!(still_starting("inactive\n", soon));
        assert!(still_starting("activating", soon));
        for state in ["active\n", "deactivating", ""] {
            assert!(!still_starting(state, soon), "{state}");
        }
        assert!(!still_starting("inactive", STARTS_WITHIN), "a unit hangs");
    }

    #[tokio::test]
    async fn every_start_applies_the_configuration_and_only_a_release_or_a_refusal_is_a_job() {
        let dir = crate::test_dir::TestDir::new("xpanel-release-apply");
        let db: Arc<dyn AgentDbPort> =
            Arc::new(LocalAgentDb::new(std::path::Path::new(":memory:"), &dir));
        let jobs = TrackedJobs::new(db.clone());
        let applied = Arc::new(AtomicUsize::new(0));
        let start = |release: &'static str, works: bool| {
            let (db, jobs, applied) = (db.clone(), jobs.clone(), applied.clone());
            async move {
                let apply = async move {
                    applied.fetch_add(1, Ordering::SeqCst);
                    if works {
                        Ok(json!({ "status": "applied" }))
                    } else {
                        Err(xpanel_err(ErrorCode::ConfigTestFailed, "nginx -t failed"))
                    }
                };
                apply_once(db.as_ref(), &jobs, release, apply).await
            }
        };

        start("0.1.9", true).await.unwrap();
        assert_eq!(applied.load(Ordering::SeqCst), 0, "nothing is set up yet");

        let first = db
            .create_generation(&"a".repeat(64), "root")
            .await
            .unwrap()
            .id;
        db.mark_tested(first).await.unwrap();
        db.activate_generation(first).await.unwrap();
        let newest = || async { db.list_durable_jobs(Some(JOB_KIND), None, 9).await.unwrap() };
        start("0.1.9", true).await.unwrap();
        assert_eq!(newest().await.len(), 1);
        // A later start of the same release applies what was saved meanwhile, without a job.
        start("0.1.9", true).await.unwrap();
        assert_eq!(applied.load(Ordering::SeqCst), 2);
        assert_eq!(newest().await.len(), 1);
        // One the host refuses is told as a failed job and tried again.
        assert!(start("0.1.9", false).await.is_err());
        assert_eq!(newest().await[0].status, "failed");
        start("0.1.9", true).await.unwrap();
        assert_eq!(newest().await.len(), 3);
        assert_eq!(applied.load(Ordering::SeqCst), 4);

        assert!(start("0.1.10", false).await.is_err());
        let last = newest().await;
        assert_eq!(last[0].status, "failed");
        assert_eq!(last[0].error.as_deref(), Some("nginx -t failed"));
        start("0.1.10", true).await.unwrap();
        assert_eq!(applied.load(Ordering::SeqCst), 6);

        // Going back to the release before is another release again.
        start("0.1.9", true).await.unwrap();
        assert_eq!(newest().await.len(), 6);
    }
}
