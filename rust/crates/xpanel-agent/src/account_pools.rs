//! The restart of the accounts' PHP pools one change wrote. A change of the server's PHP writes
//! the pool of every account, so they restart several at a time, and what does not fit in the
//! time of the change restarts after it.

use std::collections::BTreeMap;
use std::future::Future;
use std::time::Duration;

use futures::StreamExt;
use tokio::time::Instant;
use xpanel_core::{Result, XpanelError};

use crate::executor::HostAction;

/// What the pools may take of one change, which holds back every other change.
pub const POOLS_TIME: Duration = Duration::from_secs(60);
const MOST_AT_ONCE: usize = 8;
/// How many pools of each PHP version show whether a change breaks PHP for everyone.
const FIRST: usize = 3;

/// As many as the server has processors: a pool that starts keeps one busy.
pub fn at_once() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(MOST_AT_ONCE))
}

/// A pool to restart, by the action that does it.
#[derive(Clone, Copy)]
pub struct Pool<'a> {
    pub unit: &'a str,
    pub version: &'a str,
    /// Whether a failure can be the change's fault: the pool ran before it, or is new. One that
    /// was down already says nothing.
    pub tells: bool,
    pub action: &'a HostAction,
}

#[derive(Default)]
pub struct Restarted<'a> {
    pub failed: Vec<(Pool<'a>, XpanelError, Duration)>,
    /// The pools there was no time for.
    pub left: Vec<Pool<'a>>,
    /// The change itself breaks PHP: none of the first pools of a version came back.
    pub refused: Option<XpanelError>,
}

enum End {
    Ran,
    Failed(XpanelError, Duration),
    Left,
}

/// Every one of the first pools of a version failed. One pool alone may be its account's fault.
fn broken_version(
    first: &BTreeMap<&str, usize>,
    failed: &[(Pool<'_>, XpanelError, Duration)],
) -> Option<XpanelError> {
    first.iter().find_map(|(version, tried)| {
        let mut of_it = failed.iter().filter(|(p, _, _)| p.version == *version);
        let (_, err, _) = of_it.next()?;
        let tried = (*tried).min(FIRST);
        (tried > 1 && of_it.count() + 1 == tried).then(|| err.clone())
    })
}

async fn within(
    pool: Pool<'_>,
    until: Instant,
    restart: impl Future<Output = Result<()>>,
) -> (Pool<'_>, End) {
    let began = Instant::now();
    if began >= until {
        return (pool, End::Left);
    }
    match restart.await {
        Ok(()) => (pool, End::Ran),
        Err(err) => (pool, End::Failed(err, began.elapsed())),
    }
}

pub async fn restart<'a, F>(
    pools: Vec<Pool<'a>>,
    at_once: usize,
    restart: impl Fn(Pool<'a>) -> F,
) -> Restarted<'a>
where
    F: Future<Output = Result<()>>,
{
    let began = Instant::now();
    let mut out = Restarted::default();
    let mut tried: BTreeMap<&str, usize> = BTreeMap::new();
    let (first, rest) = pools.into_iter().partition(|p| {
        if !p.tells {
            return false;
        }
        let count = tried.entry(p.version).or_default();
        *count = (*count + 1).min(FIRST + 1);
        *count <= FIRST
    });
    // The time of the activation bounds the first ones: their answer decides over the change.
    let whole = began + crate::reconciler::ACTIVATION_DEADLINE;
    batch(first, at_once, whole, &restart, &mut out).await;
    out.refused = broken_version(&tried, &out.failed);
    if out.refused.is_none() {
        batch(rest, at_once, began + POOLS_TIME, &restart, &mut out).await;
    }
    out
}

async fn batch<'a, F>(
    pools: Vec<Pool<'a>>,
    at_once: usize,
    until: Instant,
    restart: &impl Fn(Pool<'a>) -> F,
    out: &mut Restarted<'a>,
) where
    F: Future<Output = Result<()>>,
{
    // A future does nothing before its turn.
    let runs: Vec<_> = pools
        .into_iter()
        .map(|pool| within(pool, until, restart(pool)))
        .collect();
    let mut ends = futures::stream::iter(runs).buffer_unordered(at_once);
    while let Some((pool, end)) = ends.next().await {
        match end {
            End::Ran => {}
            End::Failed(err, took) => out.failed.push((pool, err, took)),
            End::Left => out.left.push(pool),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::xpanel_err;
    use std::cell::Cell;
    use std::collections::BTreeSet;
    use xpanel_core::ErrorCode;

    fn actions(count: usize) -> Vec<HostAction> {
        (0..count)
            .map(|i| HostAction::RestartOnChange {
                unit: format!("xpanel-php-fpm-user{i:03}-8.3.service"),
                inputs: Vec::new(),
            })
            .collect()
    }

    fn pools(actions: &[HostAction]) -> Vec<Pool<'_>> {
        actions
            .iter()
            .map(|action| match action {
                HostAction::RestartOnChange { unit, .. } => Pool {
                    unit,
                    version: unit
                        .rsplit_once('-')
                        .unwrap()
                        .1
                        .trim_end_matches(".service"),
                    tells: true,
                    action,
                },
                _ => unreachable!(),
            })
            .collect()
    }

    /// 360 pools of five seconds each are half an hour of work for one processor.
    #[tokio::test(start_paused = true)]
    async fn the_pools_of_a_whole_server_end_within_the_time_of_one_change() {
        for (at_once, count, seconds, all) in
            [(1, 360, 5, false), (8, 360, 5, false), (2, 360, 0, true)]
        {
            let actions = actions(count);
            let (running, most, ran) = (Cell::new(0), Cell::new(0), Cell::new(0));
            let began = Instant::now();
            let done = restart(pools(&actions), at_once, |_| async {
                running.set(running.get() + 1);
                most.set(most.get().max(running.get()));
                tokio::time::sleep(Duration::from_secs(seconds)).await;
                running.set(running.get() - 1);
                ran.set(ran.get() + 1);
                Ok(())
            })
            .await;
            let took = began.elapsed();
            assert!(
                took < crate::reconciler::ACTIVATION_DEADLINE / 5,
                "{took:?}"
            );
            assert_eq!(most.get(), at_once);
            assert!(done.failed.is_empty());
            assert_eq!(done.left.is_empty(), all);
            // None is lost: each one ran or is named as left.
            let left: BTreeSet<&str> = done.left.iter().map(|p| p.unit).collect();
            assert_eq!(ran.get() + left.len(), count);
        }
    }

    /// Restarts `pools`, of which those with an index in `broken` fail; also the restarts tried.
    async fn with_broken<'a>(pools: Vec<Pool<'a>>, broken: &[usize]) -> (Restarted<'a>, usize) {
        let broken: BTreeSet<&str> = broken.iter().map(|i| pools[*i].unit).collect();
        let tried = Cell::new(0);
        let done = restart(pools, 4, |pool| {
            tried.set(tried.get() + 1);
            let fails = broken.contains(pool.unit);
            async move {
                if fails {
                    return Err(xpanel_err(ErrorCode::ConfigTestFailed, "refused"));
                }
                Ok(())
            }
        })
        .await;
        (done, tried.get())
    }

    #[tokio::test(start_paused = true)]
    async fn two_broken_accounts_do_not_hold_the_others_and_a_broken_change_stops_early() {
        let twenty = actions(20);
        for broken in [&[0, 1][..], &[0, 19], &[18, 19]] {
            let (done, _) = with_broken(pools(&twenty), broken).await;
            assert!(done.refused.is_none(), "{broken:?}");
            assert_eq!(done.failed.len(), 2);
        }
        let all: Vec<usize> = (0..20).collect();
        for broken in [&[0, 1, 2][..], &all[..]] {
            let (done, _) = with_broken(pools(&twenty), broken).await;
            assert!(done.refused.is_some(), "{broken:?}");
            assert_eq!(done.failed.len(), 3, "the other pools were left alone");
        }

        // Pools that were down before the change say nothing of it.
        let mut down = pools(&twenty);
        for pool in &mut down[..3] {
            pool.tells = false;
        }
        assert!(with_broken(down, &[0, 1, 2]).await.0.refused.is_none());
        let few = actions(2);
        let mut down = pools(&few);
        for pool in &mut down {
            pool.tells = false;
        }
        assert!(with_broken(down, &[0, 1]).await.0.refused.is_none());

        // A setting that breaks one version is found among the pools of another.
        let mut two = pools(&twenty);
        for pool in &mut two[10..] {
            pool.version = "8.4";
        }
        assert!(with_broken(two, &all[10..]).await.0.refused.is_some());

        // With two accounts both failing is the change; one alone may be the account.
        assert!(with_broken(pools(&few), &[0, 1]).await.0.refused.is_some());
        assert!(with_broken(pools(&few), &[0]).await.0.refused.is_none());
        let one = actions(1);
        assert!(with_broken(pools(&one), &[0]).await.0.refused.is_none());
    }
}
