//! Long backup and restore work runs as a job: a row in the jobs table that is saved as running
//! when the work starts, carries the work's live progress (`detail.meter`, the shared
//! `xpanel_core::progress` model) and ends with the work's reply (`detail.result`) or its error
//! (`detail.failure`: the status, code, message and detail a request would have answered).
//! The API announces every row change as a `job.changed` event, so pages and the CLI follow a job
//! without holding a request open for as long as an archive takes.
//!
//! Work reports through the free functions of this module ([`phase`], [`item`], [`units`],
//! [`bytes`], [`watch_size`]). They find the job of the task that runs them, so shared helpers
//! report into whichever job calls them and do nothing outside a job.

use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use time::OffsetDateTime;
use tokio::sync::Notify;
use xpanel_core::progress::{Outcome, Tracker};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_db::repos::jobs::AGENT_KIND_PREFIXES;

use crate::ports::{AgentDbPort, DurableJobRecord, now_iso_utc};

/// How often a running job's progress is saved at most, besides phase and item changes.
const SAVE_INTERVAL: Duration = Duration::from_secs(1);
/// How often [`watch_size`] reads the size of a file a child process writes.
const WATCH_INTERVAL: Duration = Duration::from_secs(1);
/// The jobs that run now. One left behind by a crash stops counting after a day.
pub async fn running(db: &dyn AgentDbPort) -> Result<Vec<DurableJobRecord>> {
    let since = crate::schedulers::iso(OffsetDateTime::now_utc() - time::Duration::days(1));
    let mut jobs = db.list_durable_jobs(None, Some("running"), 500).await?;
    jobs.retain(|j| j.updated_at > since);
    Ok(jobs)
}

/// The kinds whose work goes on in the panel once the host's part has ended: an import ends when
/// its record is settled. The host leaves such a row running, enters the last step of its plan and
/// saves how its own part ended as `detail.ended`; the panel ends the row.
pub const PANEL_ENDS: &str = "restore.cpanel-import";

/// `e` as a job keeps it: what its request would have answered.
fn failure(e: &XpanelError) -> Value {
    let mut failure = json!(e);
    failure["status"] = json!(e.status());
    failure
}

/// What a job is, before it runs.
#[derive(Debug, Clone)]
pub struct JobSpec {
    /// `backup.account`, `backup.run`, `restore.home`: the first word is in [`AGENT_KIND_PREFIXES`].
    pub kind: &'static str,
    pub account_id: Option<String>,
    pub actor: String,
    /// One English line for logs and the jobs list.
    pub summary: String,
    /// The planned steps in order; see `xpanel_core::progress::Tracker::phase`.
    pub steps: &'static [&'static str],
    /// Whether the work stops early when asked ([`cancel_requested`]).
    pub cancellable: bool,
}

struct Live {
    tracker: Mutex<Tracker>,
    cancel: AtomicBool,
    changed: Notify,
    failure: Mutex<Option<String>>,
}

tokio::task_local! {
    static CURRENT: Arc<Live>;
}

fn with_tracker(f: impl FnOnce(&mut Tracker, OffsetDateTime)) {
    let _ = CURRENT.try_with(|live| {
        f(
            &mut live.tracker.lock().expect("job tracker"),
            OffsetDateTime::now_utc(),
        );
        live.changed.notify_one();
    });
}

/// Enters a phase of the current job (a step of its plan or a finer activity).
pub fn phase(id: &str) {
    with_tracker(|t, now| t.phase(id, now));
}

/// Ends the running step, failed or done, while the job goes on with the others.
pub fn end_step(failed: bool) {
    with_tracker(|t, now| t.end_step(failed, now));
}

/// Names the account, database or file the current job works on now.
pub fn item(name: Option<&str>) {
    with_tracker(|t, now| t.item(name, now));
}

/// Items done of `total` (`accounts`, `databases`, `files`).
pub fn units(done: u64, total: Option<u64>, unit: &str) {
    with_tracker(|t, now| t.units(done, total, unit, now));
}

/// The file the current job works on now, the `done`th of `total`. Thousands may pass in a second:
/// what is saved is the last one.
pub fn file(done: u64, total: Option<u64>, path: &str) {
    with_tracker(|t, now| {
        t.units(done, total, "files", now);
        t.item(Some(path), now);
    });
}

/// Bytes the current phase has moved, of `total` when it is known.
pub fn bytes(done: u64, total: Option<u64>) {
    with_tracker(|t, now| t.bytes(done, total, now));
}

/// Ends the current job as failed with `reason` although its work answers a result: a run whose
/// archives partly failed keeps what it did.
pub fn fail_with(reason: impl Into<String>) {
    let reason = reason.into();
    let _ = CURRENT.try_with(|live| *live.failure.lock().expect("job failure") = Some(reason));
}

/// Whether someone asked the current job to stop.
pub fn cancel_requested() -> bool {
    CURRENT
        .try_with(|live| live.cancel.load(Ordering::Acquire))
        .unwrap_or(false)
}

/// Ends once someone asked the current job to stop; never outside a job.
pub async fn stop_asked() {
    while !cancel_requested() {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
}

/// The current job's work ran to its end although a stop was asked after its last stop point:
/// the job ends by its outcome instead of as cancelled.
pub fn finished_before_stop() {
    let _ = CURRENT.try_with(|live| live.cancel.store(false, Ordering::Release));
}

/// Runs blocking `work` off the async workers as a part of the current job, so what it reports
/// reaches that job. An error means that `work` panicked.
pub async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> std::result::Result<T, tokio::task::JoinError> {
    let live = CURRENT.try_with(Arc::clone).ok();
    tokio::task::spawn_blocking(move || match live {
        Some(live) => CURRENT.sync_scope(live, work),
        None => work(),
    })
    .await
}

/// Runs `work` beside the current job's own, so what it reports reaches that job.
pub fn spawn<F>(work: F) -> tokio::task::JoinHandle<F::Output>
where
    F: Future<Output: Send> + Send + 'static,
{
    match CURRENT.try_with(Arc::clone) {
        Ok(live) => tokio::spawn(CURRENT.scope(live, work)),
        Err(_) => tokio::spawn(work),
    }
}

/// Runs `work` while reporting the size of the file at `path` as the bytes of the current phase:
/// what a child process (tar, a dump) has written so far.
pub async fn watch_size<F: Future>(path: &Path, total: Option<u64>, work: F) -> F::Output {
    watch_bytes(|| file_size(path), total, work).await
}

/// The size of the file at `path`. A link itself is read, never what it points to, because the
/// file may lie in an account's home.
pub fn file_size(path: &Path) -> Option<u64> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    meta.is_file().then_some(meta.len())
}

/// How far a running `cat` has read the file at `path`; nothing while none reads it.
pub fn read_by_cat(path: &Path) -> Option<u64> {
    let path = std::fs::canonicalize(path).ok()?;
    for process in std::fs::read_dir("/proc").ok()?.flatten() {
        let process = process.path();
        if std::fs::read(process.join("comm")).is_ok_and(|name| name == b"cat\n")
            && let Ok(files) = std::fs::read_dir(process.join("fd"))
        {
            for file in files.flatten() {
                if std::fs::read_link(file.path()).is_ok_and(|open| open == path) {
                    let info = process.join("fdinfo").join(file.file_name());
                    let info = std::fs::read_to_string(info).ok()?;
                    return info
                        .strip_prefix("pos:")?
                        .lines()
                        .next()?
                        .trim()
                        .parse()
                        .ok();
                }
            }
        }
    }
    None
}

/// How much the running program whose command line has all of `words` has written so far; nothing
/// while none runs.
pub fn written_by(words: &[&str]) -> Option<u64> {
    for process in std::fs::read_dir("/proc").ok()?.flatten() {
        let process = process.path();
        let Ok(line) = std::fs::read(process.join("cmdline")) else {
            continue;
        };
        let given: Vec<&[u8]> = line.split(|b| *b == 0).collect();
        // The programs that started it, `systemd-run` among them, have the same words and write
        // nothing themselves.
        if words.iter().all(|w| given.contains(&w.as_bytes()))
            && let Ok(io) = std::fs::read_to_string(process.join("io"))
            && let Some(written) = io.lines().find_map(|l| l.strip_prefix("wchar: "))
            && let Ok(written @ 4096..) = written.trim().parse()
        {
            return Some(written);
        }
    }
    None
}

/// Runs `work` while reporting what `written` measures as the bytes of the current phase.
pub async fn watch_bytes<F: Future>(
    written: impl Fn() -> Option<u64>,
    total: Option<u64>,
    work: F,
) -> F::Output {
    if CURRENT.try_with(|_| ()).is_err() {
        return work.await;
    }
    let mut work = std::pin::pin!(work);
    let mut tick = tokio::time::interval(WATCH_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            out = &mut work => return out,
            _ = tick.tick() => {
                if let Some(done) = written() {
                    bytes(done, total);
                }
            }
        }
    }
}

/// The jobs of this agent that run now, for cancellation.
pub struct TrackedJobs {
    db: Arc<dyn AgentDbPort>,
    live: Mutex<HashMap<String, (Arc<Live>, bool)>>,
}

impl TrackedJobs {
    pub fn new(db: Arc<dyn AgentDbPort>) -> Arc<Self> {
        Arc::new(Self {
            db,
            live: Mutex::new(HashMap::new()),
        })
    }

    /// Saves the job as running, runs `work` in the background and answers the job at once.
    pub async fn start<F>(self: &Arc<Self>, spec: JobSpec, work: F) -> Result<DurableJobRecord>
    where
        F: Future<Output = Result<Value>> + Send + 'static,
    {
        let (job, live) = self.open(&spec).await?;
        let this = self.clone();
        let answer = job.clone();
        tokio::spawn(async move {
            let _ = this.drive(job, live, work).await;
        });
        Ok(answer)
    }

    /// Runs `work` as a job here and answers its outcome (the scheduler waits for its runs).
    pub async fn run<F>(self: &Arc<Self>, spec: JobSpec, work: F) -> Result<Value>
    where
        F: Future<Output = Result<Value>> + Send + 'static,
    {
        let (job, live) = self.open(&spec).await?;
        self.drive(job, live, work).await
    }

    /// Asks a running job to stop. `None` when the job is not one of these.
    pub fn cancel(&self, id: &str) -> Option<Result<()>> {
        let live = self.live.lock().expect("tracked jobs");
        let (job, cancellable) = live.get(id)?;
        if !cancellable {
            return Some(Err(XpanelError::new(
                ErrorCode::PreconditionFailed,
                "this job cannot be stopped once it has started",
            )));
        }
        job.cancel.store(true, Ordering::Release);
        job.changed.notify_one();
        Some(Ok(()))
    }

    /// A job row of these kinds that is still running belonged to an agent that stopped: its
    /// outcome is unknown, and it is recorded so instead of showing as running for ever. A restore
    /// that left a copy of what it was replacing (`kept`) names it.
    pub async fn settle_interrupted(&self, kept: &[crate::recovery::RecoveryCopy]) {
        for prefix in AGENT_KIND_PREFIXES {
            let Ok(rows) = self
                .db
                .list_durable_jobs(Some(prefix), Some("running"), 500)
                .await
            else {
                continue;
            };
            for mut job in rows {
                const STOPPED: &str = "The agent stopped while this job ran; check the result before you run it again";
                if job.kind.starts_with(PANEL_ENDS) {
                    // The host's part ended before the stop: the panel's own part goes on.
                    if job.detail["ended"].is_string() {
                        continue;
                    }
                    let mut e = XpanelError::new(ErrorCode::ServiceUnavailable, STOPPED);
                    e.detail
                        .insert("verificationRequired".to_owned(), json!(true));
                    job.detail["failure"] = failure(&e);
                    job.detail["failureClass"] = json!("unknown_outcome");
                    job.detail["ended"] = json!("failed");
                } else {
                    job.status = "failed".to_owned();
                    let copy = kept.iter().find(|copy| {
                        job.kind.starts_with("restore.")
                            && job.account_id.as_ref() == Some(&copy.account_id)
                            && copy.created_at >= job.created_at
                    });
                    job.error = Some(copy.map_or_else(|| STOPPED.to_owned(), |copy| {
                        format!("The agent stopped while this restore ran; what it was replacing is kept in the recovery copy {}", copy.id)
                    }));
                    job.failure_class = Some("unknown_outcome".to_owned());
                }
                job.updated_at = now_iso_utc();
                if let Err(e) = self.db.update_durable_job(job).await {
                    tracing::warn!(error = %e.message, "an interrupted job was not settled");
                }
            }
        }
    }

    async fn open(&self, spec: &JobSpec) -> Result<(DurableJobRecord, Arc<Live>)> {
        let now = OffsetDateTime::now_utc();
        let tracker = Tracker::new(spec.steps, now);
        let at = now_iso_utc();
        let job = DurableJobRecord {
            id: uuid::Uuid::new_v4().to_string(),
            kind: spec.kind.to_owned(),
            reference_code: None,
            status: "queued".to_owned(),
            actor: spec.actor.clone(),
            account_id: spec.account_id.clone(),
            attempt: 1,
            max_attempts: 1,
            idempotency_key: None,
            request_fingerprint: None,
            summary: Some(spec.summary.clone()),
            detail: json!({
                "meter": tracker.progress(),
                "progress": 0,
                "cancellable": spec.cancellable,
                "cancelRequested": false,
            }),
            checkpoint: None,
            fencing_token: None,
            lease_owner: None,
            lease_expires_at: None,
            needs_attention: false,
            cancel_requested: false,
            error: None,
            failure_class: None,
            created_at: at.clone(),
            updated_at: at,
        };
        let (mut job, _) = self.db.enqueue_durable_job(job).await?;
        job.status = "running".to_owned();
        let job = self.db.update_durable_job(job).await?;
        let live = Arc::new(Live {
            tracker: Mutex::new(tracker),
            cancel: AtomicBool::new(false),
            changed: Notify::new(),
            failure: Mutex::new(None),
        });
        self.live
            .lock()
            .expect("tracked jobs")
            .insert(job.id.clone(), (live.clone(), spec.cancellable));
        Ok((job, live))
    }

    async fn drive<F>(&self, job: DurableJobRecord, live: Arc<Live>, work: F) -> Result<Value>
    where
        F: Future<Output = Result<Value>> + Send + 'static,
    {
        let stop = Arc::new(Notify::new());
        let saver = tokio::spawn(save_while_running(
            self.db.clone(),
            job.clone(),
            live.clone(),
            stop.clone(),
        ));
        // A panic in the work ends the job as failed instead of leaving it running.
        let outcome = match tokio::spawn(CURRENT.scope(live.clone(), work)).await {
            Ok(out) => out,
            Err(_) => Err(XpanelError::new(
                ErrorCode::ServiceUnavailable,
                "the job stopped unexpectedly",
            )),
        };
        stop.notify_one();
        let mut job = saver.await.unwrap_or(job);
        self.live.lock().expect("tracked jobs").remove(&job.id);
        let cancelled = live.cancel.load(Ordering::Acquire);
        let reported = live.failure.lock().expect("job failure").take();
        let ended = match (&outcome, cancelled, &reported) {
            (Err(_), _, _) | (Ok(_), false, Some(_)) => Outcome::Failed,
            (Ok(_), true, _) => Outcome::Cancelled,
            (Ok(_), false, None) => Outcome::Succeeded,
        };
        let status = match ended {
            Outcome::Succeeded => "succeeded",
            Outcome::Failed => "failed",
            Outcome::Cancelled => "cancelled",
        };
        let panel_ends = job.kind.starts_with(PANEL_ENDS);
        let meter = {
            let mut tracker = live.tracker.lock().expect("job tracker");
            let now = OffsetDateTime::now_utc();
            if !panel_ends {
                tracker.finish(ended, now);
            } else if ended == Outcome::Succeeded
                && let Some(last) = tracker.progress().steps.last().map(|s| s.id.clone())
            {
                tracker.phase(&last, now);
            }
            tracker.progress().clone()
        };
        if let Value::Object(detail) = &mut job.detail {
            detail.insert("meter".to_owned(), json!(meter));
            detail.insert("cancelRequested".to_owned(), json!(cancelled));
            match &outcome {
                Ok(result) => {
                    detail.insert("result".to_owned(), result.clone());
                }
                Err(e) => {
                    detail.insert("failure".to_owned(), failure(e));
                }
            }
            if panel_ends {
                detail.insert("ended".to_owned(), json!(status));
                detail.insert("cancellable".to_owned(), json!(false));
            }
        }
        if !panel_ends {
            job.status = status.to_owned();
            job.error = match (&outcome, ended) {
                (Err(e), _) => Some(e.message.clone()),
                (Ok(_), Outcome::Failed) => reported,
                _ => None,
            };
        }
        job.updated_at = now_iso_utc();
        if let Err(e) = self.db.update_durable_job(job).await {
            tracing::warn!(error = %e.message, "a finished job was not saved");
        }
        outcome
    }
}

/// Saves the job's progress while it runs, soon after each change and at most once per
/// [`SAVE_INTERVAL`]. Answers the job as last saved.
async fn save_while_running(
    db: Arc<dyn AgentDbPort>,
    mut job: DurableJobRecord,
    live: Arc<Live>,
    stop: Arc<Notify>,
) -> DurableJobRecord {
    loop {
        tokio::select! {
            _ = stop.notified() => return job,
            _ = live.changed.notified() => {}
        }
        let cancelled = live.cancel.load(Ordering::Acquire);
        let meter = {
            let mut tracker = live.tracker.lock().expect("job tracker");
            let asked = job.detail["cancelRequested"] != json!(cancelled);
            tracker
                .take()
                .or_else(|| asked.then(|| tracker.progress().clone()))
        };
        if let Some(meter) = meter
            && let Value::Object(detail) = &mut job.detail
        {
            detail.insert("progress".to_owned(), json!(meter.percent.unwrap_or(0)));
            detail.insert("meter".to_owned(), json!(meter));
            detail.insert("cancelRequested".to_owned(), json!(cancelled));
            job.updated_at = now_iso_utc();
            match db.update_durable_job(job.clone()).await {
                Ok(saved) => job = saved,
                Err(e) => {
                    tracing::warn!(job = %job.id, error = %e.message, "job progress was not saved")
                }
            }
            // A burst of changes is saved at most once per interval.
            tokio::select! {
                _ = stop.notified() => return job,
                _ = tokio::time::sleep(SAVE_INTERVAL) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state_store::LocalAgentDb;

    fn spec(cancellable: bool) -> JobSpec {
        JobSpec {
            kind: "backup.account",
            account_id: None,
            actor: "root".to_owned(),
            summary: "Account backup of alice".to_owned(),
            steps: &["databases", "archive", "store"],
            cancellable,
        }
    }

    fn scratch() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("xpanel-jobs-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    async fn db() -> (std::path::PathBuf, Arc<dyn AgentDbPort>) {
        let dir = scratch();
        let db: Arc<dyn AgentDbPort> =
            Arc::new(LocalAgentDb::new(std::path::Path::new(":memory:"), &dir));
        (dir, db)
    }

    #[test]
    fn the_jobs_of_the_agent_are_known_to_a_change_of_the_release() {
        for kind in [
            crate::account_cleanup::JOB_KIND,
            crate::release_apply::JOB_KIND,
            PANEL_ENDS,
        ] {
            assert!(xpanel_db::repos::jobs::is_cut_by_a_restart(kind), "{kind}");
        }
    }

    #[test]
    fn the_place_a_cat_has_reached_in_a_file_is_read() {
        let path = std::env::temp_dir().join(format!("xpanel-cat-{}", uuid::Uuid::new_v4()));
        std::fs::write(&path, vec![b'x'; 4 << 20]).unwrap();
        assert_eq!(read_by_cat(&path), None);
        // Nobody empties the pipe, so cat stops on its way.
        let mut cat = std::process::Command::new("cat")
            .arg(&path)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut read = None;
        for _ in 0..100 {
            read = read_by_cat(&path).filter(|read| *read > 0);
            if read.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        cat.kill().unwrap();
        cat.wait().unwrap();
        assert!(read.is_some_and(|read| read < 4 << 20), "{read:?}");
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn a_job_runs_in_the_background_and_ends_with_its_reply() {
        let (_dir, db) = db().await;
        let jobs = TrackedJobs::new(db.clone());
        let gate = Arc::new(Notify::new());
        let open = gate.clone();
        let job = jobs
            .start(spec(false), async move {
                phase("databases");
                units(1, Some(2), "databases");
                open.notified().await;
                phase("store");
                bytes(50, Some(100));
                Ok(json!({ "backup": { "file": "a.tar.gz" } }))
            })
            .await
            .unwrap();
        assert_eq!(job.status, "running");
        // The phase is saved while the work still waits.
        let mut seen = None;
        for _ in 0..50 {
            let row = db.get_durable_job(&job.id).await.unwrap().unwrap();
            if row.detail["meter"]["phase"] == "databases" {
                seen = Some(row);
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let row = seen.expect("the running phase was saved");
        assert_eq!(row.status, "running");
        assert_eq!(row.detail["progress"], 50);
        gate.notify_one();
        let done = wait_final(&db, &job.id).await;
        assert_eq!(done.status, "succeeded");
        assert_eq!(done.detail["result"]["backup"]["file"], "a.tar.gz");
        let steps: Vec<&str> = done.detail["meter"]["steps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["state"].as_str().unwrap())
            .collect();
        assert_eq!(steps, ["done", "skipped", "done"]);
        assert!(done.detail["meter"]["rate"].is_null());
        let _ = std::fs::remove_dir_all(_dir);
    }

    #[tokio::test]
    async fn an_import_job_stays_open_for_the_panel_and_says_how_the_hosts_part_ended() {
        let (_dir, db) = db().await;
        let jobs = TrackedJobs::new(db.clone());
        let import = || JobSpec {
            kind: "restore.cpanel-import",
            steps: &["mail", "finishing"],
            ..spec(true)
        };
        let rows = || db.list_durable_jobs(Some(PANEL_ENDS), None, 10);
        jobs.run(import(), async {
            phase("mail");
            Ok(json!({ "home": 1 }))
        })
        .await
        .unwrap();
        let row = rows().await.unwrap().remove(0);
        assert_eq!(row.status, "running");
        assert_eq!(row.detail["ended"], "succeeded");
        assert_eq!(row.detail["result"]["home"], 1);
        assert_eq!(row.detail["cancellable"], false);
        assert_eq!(row.detail["meter"]["phase"], "finishing");
        assert_eq!(row.detail["meter"]["steps"][0]["state"], "done");

        let refused = XpanelError::new(ErrorCode::LimitExceeded, "too large");
        let _ = jobs.run(import(), async { Err(refused) }).await;
        let failed = rows().await.unwrap();
        let failed = failed.iter().find(|r| r.id != row.id).unwrap();
        assert_eq!((failed.status.as_str(), &failed.error), ("running", &None));
        assert_eq!(failed.detail["ended"], "failed");
        assert_eq!(failed.detail["failure"]["message"], "too large");

        // A restart of the host ends only its own part, and only where that had not ended.
        let (cut, _) = jobs.open(&import()).await.unwrap();
        TrackedJobs::new(db.clone()).settle_interrupted(&[]).await;
        let cut = db.get_durable_job(&cut.id).await.unwrap().unwrap();
        assert_eq!(cut.status, "running");
        assert_eq!(cut.detail["ended"], "failed");
        assert_eq!(
            cut.detail["failure"]["detail"]["verificationRequired"],
            true
        );
        let kept = db.get_durable_job(&row.id).await.unwrap().unwrap();
        assert_eq!(kept.detail["ended"], "succeeded");
        let _ = std::fs::remove_dir_all(_dir);
    }

    #[tokio::test]
    async fn a_failed_or_panicking_job_is_saved_as_failed_with_its_reason() {
        let (_dir, db) = db().await;
        let jobs = TrackedJobs::new(db.clone());
        let out = jobs
            .run(spec(false), async {
                phase("archive");
                Err(XpanelError::new(ErrorCode::LimitExceeded, "too large"))
            })
            .await;
        assert!(out.is_err());
        let rows = db
            .list_durable_jobs(Some("backup."), None, 10)
            .await
            .unwrap();
        assert_eq!(rows[0].status, "failed");
        assert_eq!(rows[0].error.as_deref(), Some("too large"));
        assert_eq!(rows[0].detail["failure"]["code"], "LIMIT_EXCEEDED");
        assert_eq!(rows[0].detail["meter"]["steps"][1]["state"], "failed");

        jobs.run(spec(false), async {
            fail_with("1 of 2 archives failed");
            Ok(json!({ "state": "partial" }))
        })
        .await
        .unwrap();
        let rows = db
            .list_durable_jobs(Some("backup."), Some("failed"), 10)
            .await
            .unwrap();
        let partial = rows
            .iter()
            .find(|r| r.detail["result"]["state"] == "partial")
            .unwrap();
        assert_eq!(partial.error.as_deref(), Some("1 of 2 archives failed"));

        let job = jobs
            .start(spec(false), async {
                panic!("boom");
            })
            .await
            .unwrap();
        let failed = wait_final(&db, &job.id).await;
        assert_eq!(failed.status, "failed");
        assert_eq!(
            failed.error.as_deref(),
            Some("the job stopped unexpectedly")
        );
        let _ = std::fs::remove_dir_all(_dir);
    }

    #[tokio::test]
    async fn a_cancellable_job_stops_when_asked_and_others_refuse() {
        let (_dir, db) = db().await;
        let jobs = TrackedJobs::new(db.clone());
        let job = jobs
            .start(spec(true), async {
                while !cancel_requested() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Ok(json!({ "stopped": true }))
            })
            .await
            .unwrap();
        assert!(jobs.cancel("not-a-job").is_none());
        jobs.cancel(&job.id).unwrap().unwrap();
        let done = wait_final(&db, &job.id).await;
        assert_eq!(done.status, "cancelled");
        assert_eq!(done.detail["cancelRequested"], true);
        assert_eq!(done.detail["result"]["stopped"], true);

        let gate = Arc::new(Notify::new());
        let open = gate.clone();
        let fixed = jobs
            .start(spec(false), async move {
                open.notified().await;
                Ok(Value::Null)
            })
            .await
            .unwrap();
        assert!(jobs.cancel(&fixed.id).unwrap().is_err());
        gate.notify_one();
        assert_eq!(wait_final(&db, &fixed.id).await.status, "succeeded");
        let _ = std::fs::remove_dir_all(_dir);
    }

    #[tokio::test]
    async fn a_stop_point_ends_an_archive_cancelled_with_nothing_kept() {
        assert!(crate::backups::stop_point("stopped as asked outside a job").is_ok());
        let (_dir, db) = db().await;
        let jobs = TrackedJobs::new(db.clone());
        let gate = Arc::new(Notify::new());
        let open = gate.clone();
        let job = jobs
            .start(spec(true), async move {
                phase("databases");
                open.notified().await;
                // The work maps a stop to its true end state, as the account backup route does.
                match crate::backups::stop_point("stopped as asked before the archive") {
                    Err(e) if crate::backups::is_stopped(&e) => Ok(json!({ "backup": null })),
                    Err(e) => Err(e),
                    Ok(()) => Ok(json!({ "backup": "made" })),
                }
            })
            .await
            .unwrap();
        jobs.cancel(&job.id).unwrap().unwrap();
        gate.notify_one();
        let done = wait_final(&db, &job.id).await;
        assert_eq!(done.status, "cancelled");
        assert!(done.error.is_none());
        assert_eq!(done.detail["result"]["backup"], Value::Null);
        assert_eq!(done.detail["meter"]["steps"][0]["state"], "skipped");
        let _ = std::fs::remove_dir_all(_dir);
    }

    #[tokio::test]
    async fn a_fetch_stops_only_once_the_source_exports_nothing_more() {
        let (_dir, db) = db().await;
        let jobs = TrackedJobs::new(db.clone());
        let exported = Arc::new(AtomicBool::new(false));
        let ended = exported.clone();
        let job = jobs
            .start(spec(true), async move {
                let copy = std::future::pending::<Result<()>>();
                match crate::cpanel_fetch::or_stopped(&ended, copy).await {
                    Err(e) if crate::backups::is_stopped(&e) => Ok(json!({ "archive": null })),
                    other => other.map(|()| Value::Null),
                }
            })
            .await
            .unwrap();
        jobs.cancel(&job.id).unwrap().unwrap();
        tokio::time::sleep(Duration::from_millis(700)).await;
        let row = db.get_durable_job(&job.id).await.unwrap().unwrap();
        assert_eq!(row.status, "running");
        exported.store(true, Ordering::Release);
        let done = wait_final(&db, &job.id).await;
        assert_eq!(done.status, "cancelled");
        let _ = std::fs::remove_dir_all(_dir);
    }

    #[tokio::test]
    async fn a_stop_the_work_could_no_longer_take_leaves_the_job_succeeded() {
        let (_dir, db) = db().await;
        let jobs = TrackedJobs::new(db.clone());
        let gate = Arc::new(Notify::new());
        let open = gate.clone();
        let job = jobs
            .start(spec(true), async move {
                open.notified().await;
                assert!(cancel_requested());
                // The archive was published before the stop reached it.
                finished_before_stop();
                Ok(json!({ "backup": "made" }))
            })
            .await
            .unwrap();
        jobs.cancel(&job.id).unwrap().unwrap();
        gate.notify_one();
        let done = wait_final(&db, &job.id).await;
        assert_eq!(done.status, "succeeded");
        assert_eq!(done.detail["result"]["backup"], "made");
        let _ = std::fs::remove_dir_all(_dir);
    }

    #[tokio::test]
    async fn reports_outside_a_job_do_nothing_and_a_running_row_is_settled() {
        phase("archive");
        bytes(1, None);
        assert!(!cancel_requested());
        let (_dir, db) = db().await;
        let jobs = TrackedJobs::new(db.clone());
        let (job, _) = jobs.open(&spec(false)).await.unwrap();
        jobs.settle_interrupted(&[]).await;
        let row = db.get_durable_job(&job.id).await.unwrap().unwrap();
        assert_eq!(row.status, "failed");
        assert_eq!(row.failure_class.as_deref(), Some("unknown_outcome"));
        let _ = std::fs::remove_dir_all(_dir);
    }

    #[tokio::test]
    async fn watch_size_reports_what_a_writer_has_written() {
        let (_dir, db) = db().await;
        let jobs = TrackedJobs::new(db.clone());
        let files = scratch();
        let file = files.join("archive.tar");
        let path = file.clone();
        let out = jobs
            .run(spec(false), async move {
                phase("archive");
                let reported = || CURRENT.with(|l| l.tracker.lock().unwrap().progress().bytes);
                let written = watch_size(&path, None, async {
                    std::fs::write(&path, vec![0u8; 4096]).unwrap();
                    for _ in 0..1000 {
                        if json!(reported()) == json!(4096) {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                    7
                })
                .await;
                Ok(json!({ "written": written, "bytes": reported() }))
            })
            .await
            .unwrap();
        assert_eq!(out, json!({ "written": 7, "bytes": 4096 }));
        let _ = std::fs::remove_dir_all(files);
        let _ = std::fs::remove_dir_all(_dir);
    }

    async fn wait_final(db: &Arc<dyn AgentDbPort>, id: &str) -> DurableJobRecord {
        for _ in 0..200 {
            let row = db.get_durable_job(id).await.unwrap().unwrap();
            if !matches!(row.status.as_str(), "queued" | "running") {
                return row;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the job did not end");
    }
}
