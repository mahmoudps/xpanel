//! Live host observation: every few seconds the agent samples cheap host facts and emits one
//! `host.changed` event per facet whose value changed since the last sample. The event names
//! only the facet; an open page refetches through its own authorized API. Each sample reads a
//! few small `/proc` files and spool directories and runs two short read-only commands.

use std::collections::BTreeMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use tokio::sync::watch;

use crate::executor::LinuxHostExecutor;
use crate::host_ops::{count_ssh_sessions, ssh_unit};
use crate::ports::{LiveEvent, LiveEventScope, now_iso_utc};
use crate::routes::AgentAppState;

pub const HOST_OBSERVE_INTERVAL_SECS: u64 = 10;
pub const HOST_CHANGED: &str = "host.changed";
const POSTFIX_QUEUES: [&str; 5] = ["maildrop", "incoming", "active", "deferred", "hold"];
const POSTFIX_SPOOL: &str = "/var/spool/postfix";

/// One sample: a fingerprint per facet. A facet that cannot be read has no entry.
pub type Sample = BTreeMap<&'static str, u64>;

fn fingerprint<T: Hash>(value: &T) -> u64 {
    let mut h = DefaultHasher::new();
    value.hash(&mut h);
    h.finish()
}

/// The facets whose fingerprint differs between two samples. A facet that appears or
/// disappears counts as changed; the first sample (no previous one) reports nothing.
pub fn changed_facets(previous: Option<&Sample>, next: &Sample) -> Vec<&'static str> {
    let Some(previous) = previous else {
        return Vec::new();
    };
    let mut out: Vec<&'static str> = next
        .iter()
        .filter(|(facet, value)| previous.get(*facet) != Some(value))
        .map(|(facet, _)| *facet)
        .collect();
    out.extend(previous.keys().filter(|f| !next.contains_key(*f)));
    out.sort_unstable();
    out.dedup();
    out
}

pub fn host_changed_event(facet: &str) -> LiveEvent {
    LiveEvent {
        id: uuid::Uuid::new_v4().to_string(),
        at: now_iso_utc(),
        kind: HOST_CHANGED.to_owned(),
        scope: LiveEventScope::default(),
        data: serde_json::json!({ "facet": facet }),
    }
}

/// Load averages, available memory (MiB) and free root disk space (MiB).
fn metrics_fingerprint() -> Option<u64> {
    let load = std::fs::read_to_string("/proc/loadavg").ok()?;
    let load: Vec<&str> = load.split_whitespace().take(3).collect();
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    let available_kib = meminfo
        .lines()
        .find_map(|l| l.strip_prefix("MemAvailable:"))
        .and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok())?;
    let root = nix::sys::statvfs::statvfs("/").ok()?;
    let free_mib = root.blocks_available() as u64 * root.fragment_size() as u64 / (1024 * 1024);
    Some(fingerprint(&(load, available_kib / 1024, free_mib)))
}

/// File count and newest change time of each Postfix queue directory (two levels deep, as the
/// hashed deferred queue is laid out). No spool reads as one constant value.
fn mail_queue_fingerprint(spool: &Path) -> u64 {
    fn walk(dir: &Path, depth: u8, acc: &mut (u64, i64)) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                if depth > 0 {
                    walk(&entry.path(), depth - 1, acc);
                }
            } else {
                acc.0 += 1;
                acc.1 = acc.1.max(std::os::unix::fs::MetadataExt::mtime(&meta));
            }
        }
    }
    let per_queue: Vec<(u64, i64)> = POSTFIX_QUEUES
        .iter()
        .map(|q| {
            let mut acc = (0, 0);
            walk(&spool.join(q), 2, &mut acc);
            acc
        })
        .collect();
    fingerprint(&per_queue)
}

async fn command_fingerprint(executor: &LinuxHostExecutor, argv: &[&str]) -> Option<u64> {
    let argv: Vec<String> = argv.iter().map(|a| (*a).to_owned()).collect();
    let res = executor.run_command(&argv).await.ok()?;
    res.ok.then(|| fingerprint(&res.stdout))
}

pub async fn sample(executor: &LinuxHostExecutor) -> Sample {
    let mut out = Sample::new();
    if let Some(v) = metrics_fingerprint() {
        out.insert("metrics", v);
    }
    if let Some(v) = command_fingerprint(
        executor,
        &[
            "/usr/bin/systemctl",
            "list-units",
            "--type=service",
            "--all",
            "--no-legend",
            "--plain",
            "--no-pager",
        ],
    )
    .await
    {
        out.insert("services", v);
    }
    // The newest journal cursor of the SSH unit changes with every sign-in or failure.
    let cursor = command_fingerprint(
        executor,
        &[
            "/usr/bin/journalctl",
            "--unit",
            ssh_unit(),
            "--lines=1",
            "--show-cursor",
            "--quiet",
            "--no-pager",
            "--output=cat",
        ],
    )
    .await;
    if let Some(cursor) = cursor {
        out.insert("ssh", fingerprint(&(cursor, count_ssh_sessions())));
    }
    out.insert(
        "mailQueue",
        mail_queue_fingerprint(Path::new(POSTFIX_SPOOL)),
    );
    out
}

pub fn spawn(
    state: Arc<AgentAppState>,
    mut shutdown: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(HOST_OBSERVE_INTERVAL_SECS));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut previous: Option<Sample> = None;
        loop {
            tokio::select! {
                _ = ticker.tick() => {}
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        return;
                    }
                    continue;
                }
            }
            if state.fenced.load(Ordering::SeqCst) || state.lifecycle.is_fenced() {
                continue;
            }
            // Nobody listens: skip the sample and start fresh when somebody does.
            if state.reconciler.events_tx.receiver_count() == 0 {
                previous = None;
                continue;
            }
            let next = sample(&state.executor).await;
            for facet in changed_facets(previous.as_ref(), &next) {
                state.reconciler.emit_event(host_changed_event(facet));
            }
            previous = Some(next);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_of(pairs: &[(&'static str, u64)]) -> Sample {
        pairs.iter().copied().collect()
    }

    #[test]
    fn only_changed_facets_are_reported() {
        let first = sample_of(&[("metrics", 1), ("ssh", 2), ("mailQueue", 3)]);
        assert!(changed_facets(None, &first).is_empty());
        assert!(changed_facets(Some(&first), &first.clone()).is_empty());
        let next = sample_of(&[("metrics", 1), ("ssh", 9), ("mailQueue", 3)]);
        assert_eq!(changed_facets(Some(&first), &next), vec!["ssh"]);
        let lost = sample_of(&[("metrics", 1), ("mailQueue", 4)]);
        assert_eq!(
            changed_facets(Some(&first), &lost),
            vec!["mailQueue", "ssh"]
        );
    }

    #[test]
    fn event_names_the_facet_only_and_has_global_scope() {
        let ev = host_changed_event("ssh");
        assert_eq!(ev.kind, "host.changed");
        assert_eq!(ev.scope, LiveEventScope::default());
        assert_eq!(ev.data, serde_json::json!({ "facet": "ssh" }));
    }

    #[test]
    fn mail_queue_fingerprint_follows_queue_files() {
        let dir = std::env::temp_dir().join(format!("xpanel-observe-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let empty = mail_queue_fingerprint(&dir);
        assert_eq!(empty, mail_queue_fingerprint(&dir));
        let deferred = dir.join("deferred/A");
        std::fs::create_dir_all(&deferred).unwrap();
        std::fs::write(deferred.join("A1B2C3D4E5"), b"x").unwrap();
        let one = mail_queue_fingerprint(&dir);
        assert_ne!(empty, one);
        std::fs::remove_file(deferred.join("A1B2C3D4E5")).unwrap();
        assert_eq!(empty, mail_queue_fingerprint(&dir));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
