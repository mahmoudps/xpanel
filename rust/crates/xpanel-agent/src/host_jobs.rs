//! The agent's background host job runner.
//!
//! Work that outlasts one request (package installs and removals, the MariaDB upgrade,
//! application installs) is submitted as a plan: a fixed list of argv steps with a fixed
//! environment and a per-step timeout. One worker runs the queue in order, so a 1 vCPU host
//! never runs two package transactions at once. Jobs are persisted in the agent database's
//! durable job table, which `/api/jobs` reads; the bounded log tail, the step states and the
//! verification are kept in the job's detail. A job that was queued or running when the agent
//! stopped is marked failed with "interrupted by restart" when it starts again.

mod package_lock;
mod packages;
use package_lock::PackageLocks;
pub use packages::PackageStep;
use packages::Transaction;

use std::collections::HashMap;
use std::os::unix::process::ExitStatusExt;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nix::sys::signal::Signal;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::mpsc;
use xpanel_core::progress::{Progress, ProgressStep, StepState};
use xpanel_core::{ErrorCode, Locale, Result, StoredMessage};
use xpanel_db::repos::jobs::{SUMMARY_MESSAGE_KEY, recorded_log};

use crate::error::{account_busy, xpanel_err};
use crate::executor::LinuxHostExecutor;
use crate::ports::{AgentDbPort, BoxFuture, DurableJobRecord, is_valid_username, now_iso_utc};

/// Marks the jobs this runner owns in their detail, so recovery never touches other jobs.
pub const RUNNER_MARK: &str = "host-jobs";
/// The error of a job that a stop of the agent ended.
pub const INTERRUPTED: &str = "interrupted by restart";
/// Bytes of command output kept per job.
pub const LOG_TAIL_BYTES: usize = 64 * 1024;
/// Jobs that may wait in the queue; a full queue refuses new work instead of growing.
const QUEUE_CAPACITY: usize = 16;
/// Jobs that accounts start for themselves wait in a queue of their own, one of each account, and
/// run this many at a time: the server's own work never waits for them.
const ACCOUNT_QUEUE_CAPACITY: usize = 64;
const ACCOUNT_WORKERS: usize = 3;
const PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";
/// Noninteractive package manager environment (apt, needrestart, apt-listchanges).
pub const PACKAGE_ENV: &[(&str, &str)] = &[
    ("DEBIAN_FRONTEND", "noninteractive"),
    ("NEEDRESTART_MODE", "l"),
    ("APT_LISTCHANGES_FRONTEND", "none"),
];

/// One command of a plan. `stdin` carries secrets and is never persisted or logged.
#[derive(Clone, Debug, PartialEq)]
pub struct JobStep {
    pub id: String,
    pub title: StoredMessage,
    pub argv: Vec<String>,
    pub env: &'static [(&'static str, &'static str)],
    pub timeout: Duration,
    pub run_as: Option<String>,
    pub stdin: Option<Vec<u8>>,
    /// Exit codes that count as success (`[0]` unless the step says otherwise).
    pub ok_codes: &'static [i32],
    /// A recovery step runs only when this plan step was attempted.
    pub after: Option<&'static str>,
    /// The step writes only in a folder of the job's own: when it fails, the server is as it was.
    pub own_folder: bool,
}

impl JobStep {
    pub fn new(id: &str, title: StoredMessage, argv: Vec<String>, timeout_secs: u64) -> Self {
        Self {
            id: id.to_owned(),
            title,
            argv,
            env: &[],
            timeout: Duration::from_secs(timeout_secs),
            run_as: None,
            stdin: None,
            ok_codes: &[0],
            after: None,
            own_folder: false,
        }
    }

    pub fn in_own_folder(mut self) -> Self {
        self.own_folder = true;
        self
    }

    pub fn after(mut self, step: &'static str) -> Self {
        self.after = Some(step);
        self
    }

    pub fn with_ok_codes(mut self, codes: &'static [i32]) -> Self {
        self.ok_codes = codes;
        self
    }

    pub fn with_env(mut self, env: &'static [(&'static str, &'static str)]) -> Self {
        self.env = env;
        self
    }

    pub fn as_user(mut self, user: &str) -> Self {
        self.run_as = Some(user.to_owned());
        self
    }

    pub fn with_stdin(mut self, input: Vec<u8>) -> Self {
        self.stdin = Some(input);
        self
    }
}

/// A job's summary and detail: the detail keeps the summary's message, so each reader is served it
/// in their own language, and the summary is its English rendering.
pub fn job_summary(summary: &StoredMessage, detail: Value) -> (Option<String>, Value) {
    let mut detail = match detail {
        Value::Object(m) => m,
        _ => serde_json::Map::new(),
    };
    detail.insert(SUMMARY_MESSAGE_KEY.to_owned(), json!(summary));
    (Some(summary.render(Locale::En)), Value::Object(detail))
}

/// Re-observes the host after the last step; `Err` fails the job with that reason.
pub type Verify =
    Box<dyn FnOnce() -> BoxFuture<'static, std::result::Result<Value, String>> + Send>;

/// Runs once the job left its steps, whatever their outcome.
pub type After = Option<BoxFuture<'static, ()>>;

type Queued = (String, JobPlan, After);

pub struct JobPlan {
    pub kind: String,
    pub summary: StoredMessage,
    pub account_id: Option<String>,
    /// Reviewed parameters without secrets.
    pub detail: Value,
    pub steps: Vec<JobStep>,
    /// Steps that bring the host back to its previous state after a failed step or a failed
    /// verification. They run in order and stop at the first that does not succeed.
    pub on_failure: Vec<JobStep>,
    pub verify: Option<Verify>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepOutput {
    pub code: Option<i32>,
    pub output: String,
    pub timed_out: bool,
    pub interrupted: bool,
}

pub trait StepRunner: Send + Sync {
    fn run<'a>(
        &'a self,
        step: &'a JobStep,
        package: Option<PackageStep<'a>>,
    ) -> BoxFuture<'a, StepOutput>;
}

/// Runs a step as its own process group with a cleared environment and a hard deadline.
pub struct HostStepRunner;

const CAPTURE_BYTES: usize = 1024 * 1024;

async fn read_bounded<R: tokio::io::AsyncRead + Unpin>(
    pipe: Option<R>,
    package: Option<&PackageStep<'_>>,
) -> Vec<u8> {
    let mut out = Vec::new();
    if let Some(p) = pipe {
        if let Some(stream) = package {
            stream.read(p).await;
        } else {
            let _ = p.take(CAPTURE_BYTES as u64).read_to_end(&mut out).await;
        }
    }
    out
}

impl StepRunner for HostStepRunner {
    fn run<'a>(
        &'a self,
        step: &'a JobStep,
        package: Option<PackageStep<'a>>,
    ) -> BoxFuture<'a, StepOutput> {
        Box::pin(async move {
            let failed = |message: String| StepOutput {
                code: None,
                output: message,
                timed_out: false,
                interrupted: false,
            };
            if let Err(e) = LinuxHostExecutor::validate_argv(&step.argv) {
                return failed(e.message);
            }
            let mut argv = Vec::new();
            if let Some(user) = &step.run_as {
                if !is_valid_username(user) {
                    return failed("invalid account user".to_owned());
                }
                argv.extend(["/usr/sbin/runuser", "-u", user, "--"].map(str::to_owned));
            }
            argv.extend(step.argv.iter().cloned());
            let argv = crate::systemd_run::host_argv(&argv);
            let mut cmd = Command::from(crate::executor::host_program(&argv[0]));
            cmd.args(&argv[1..])
                .env_clear()
                .env("PATH", PATH)
                .env("LC_ALL", "C")
                .env("LANG", "C")
                .stdin(if step.stdin.is_some() {
                    Stdio::piped()
                } else {
                    Stdio::null()
                })
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .process_group(0)
                .kill_on_drop(true);
            for (k, v) in step.env {
                cmd.env(k, v);
            }
            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => return failed(format!("the command could not be started: {e}")),
            };
            let pid = child.id();
            let input = step.stdin.clone();
            let stdin = child.stdin.take();
            let write = async move {
                if let (Some(mut pipe), Some(bytes)) = (stdin, input) {
                    let _ = pipe.write_all(&bytes).await;
                }
            };
            let (out, err) = (child.stdout.take(), child.stderr.take());
            let wait = async {
                match package.as_ref() {
                    Some(stream) => stream.wait(&mut child).await,
                    None => child.wait().await.map(|status| (status, false)),
                }
            };
            let run = async {
                let ((), o, e, status) = tokio::join!(
                    write,
                    read_bounded(out, package.as_ref()),
                    read_bounded(err, package.as_ref()),
                    wait
                );
                (o, e, status)
            };
            match tokio::time::timeout(step.timeout, run).await {
                Ok((o, e, status)) => {
                    let mut output = String::from_utf8_lossy(&o).into_owned();
                    output.push_str(&String::from_utf8_lossy(&e));
                    let Ok((status, interrupted)) = status else {
                        return failed("the command's exit status was unavailable".to_owned());
                    };
                    if let Some(stream) = &package {
                        let why = stream.failure().filter(|_| !status.success());
                        output = why.unwrap_or_else(|| format!("Package manager: {status}"));
                        output.push('\n');
                    }
                    if let Some(signal) = status.signal() {
                        let name = Signal::try_from(signal)
                            .map_or_else(|_| signal.to_string(), |s| s.as_str().to_owned());
                        output.push_str(&format!("\nended by signal {name}\n"));
                    }
                    StepOutput {
                        code: status.code(),
                        output,
                        timed_out: false,
                        interrupted,
                    }
                }
                Err(_) => {
                    if let Some(pid) = pid.and_then(|p| i32::try_from(p).ok()) {
                        // The step runs as its own process group; stop every process in it.
                        unsafe {
                            libc::kill(-pid, libc::SIGKILL);
                        }
                    }
                    StepOutput {
                        code: None,
                        output: format!(
                            "the step did not finish within {} seconds",
                            step.timeout.as_secs()
                        ),
                        timed_out: true,
                        interrupted: false,
                    }
                }
            }
        })
    }
}

#[derive(Default)]
struct Live {
    log: String,
    cancel: bool,
    transaction: Option<Transaction>,
    /// The account that started it for itself.
    own_of: Option<String>,
}

pub struct HostJobRunner {
    db: Arc<dyn AgentDbPort>,
    tx: mpsc::Sender<Queued>,
    accounts: mpsc::Sender<Queued>,
    live: Arc<Mutex<HashMap<String, Live>>>,
    submission: tokio::sync::Mutex<()>,
    fenced: Arc<dyn Fn() -> bool + Send + Sync>,
    locks: PackageLocks,
}

/// Keeps the last `LOG_TAIL_BYTES` of the text, cut at a character boundary.
fn tail(text: &str) -> &str {
    if text.len() <= LOG_TAIL_BYTES {
        return text;
    }
    let mut start = text.len() - LOG_TAIL_BYTES;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

fn append_tail(log: &mut String, text: &str) {
    log.push_str(text);
    if log.len() > 2 * LOG_TAIL_BYTES {
        *log = tail(log).to_owned();
    }
}

fn last_line(text: &str) -> &str {
    text.lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
}

fn is_runner_job(job: &DurableJobRecord) -> bool {
    job.detail.get("runner").and_then(Value::as_str) == Some(RUNNER_MARK)
}

impl HostJobRunner {
    /// Includes queued jobs. A submitted job may start after its request released the runtime lock.
    pub(crate) fn is_idle(&self) -> bool {
        self.live.lock().is_ok_and(|jobs| jobs.is_empty())
    }

    /// Starts the workers. `fenced` reports the lifecycle fence; a fenced runner starts
    /// no step.
    pub fn start(
        db: Arc<dyn AgentDbPort>,
        steps: Arc<dyn StepRunner>,
        fenced: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Arc<Self> {
        Self::start_with_locks(db, steps, fenced, PackageLocks::default())
    }

    fn start_with_locks(
        db: Arc<dyn AgentDbPort>,
        steps: Arc<dyn StepRunner>,
        fenced: Arc<dyn Fn() -> bool + Send + Sync>,
        locks: PackageLocks,
    ) -> Arc<Self> {
        let (tx, queue) = mpsc::channel(QUEUE_CAPACITY);
        let (accounts, account_queue) = mpsc::channel(ACCOUNT_QUEUE_CAPACITY);
        let runner = Arc::new(Self {
            db,
            tx,
            accounts,
            live: Arc::new(Mutex::new(HashMap::new())),
            submission: tokio::sync::Mutex::new(()),
            fenced,
            locks,
        });
        runner.work(queue, &steps, 1);
        runner.work(account_queue, &steps, ACCOUNT_WORKERS);
        runner
    }

    /// Runs what a queue brings, `workers` jobs at a time.
    fn work(
        self: &Arc<Self>,
        queue: mpsc::Receiver<Queued>,
        steps: &Arc<dyn StepRunner>,
        workers: usize,
    ) {
        let queue = Arc::new(tokio::sync::Mutex::new(queue));
        for _ in 0..workers {
            let (runner, queue, steps) = (Arc::downgrade(self), queue.clone(), steps.clone());
            tokio::spawn(async move {
                loop {
                    let next = queue.lock().await.recv().await;
                    let (Some((id, plan, after)), Some(runner)) = (next, runner.upgrade()) else {
                        break;
                    };
                    runner.execute(&id, plan, steps.as_ref()).await;
                    if let Some(after) = after {
                        after.await;
                    }
                }
            });
        }
    }

    /// Marks the jobs a previous agent process left queued or running as failed.
    pub async fn recover(&self) -> Result<usize> {
        let mut count = 0;
        for status in ["running", "queued"] {
            for mut job in self.db.list_durable_jobs(None, Some(status), 500).await? {
                if !is_runner_job(&job) {
                    continue;
                }
                job.status = "failed".to_owned();
                job.error = Some(INTERRUPTED.to_owned());
                job.failure_class = Some("unknown_outcome".to_owned());
                job.updated_at = now_iso_utc();
                self.db.update_durable_job(job).await?;
                count += 1;
            }
        }
        Ok(count)
    }

    /// Persists the plan as a queued job and hands it to the worker.
    pub async fn submit(&self, plan: JobPlan, actor: &str) -> Result<DurableJobRecord> {
        self.submit_then(plan, actor, None).await
    }

    /// `submit` for work an account starts for itself: at most one of each account is queued or
    /// running, apart from the server's own jobs.
    pub async fn submit_own(&self, plan: JobPlan, actor: &str) -> Result<DurableJobRecord> {
        let own_of = plan.account_id.clone();
        self.enqueue(plan, actor, None, own_of).await
    }

    /// `submit`, with work that must also follow a failed or cancelled job.
    pub async fn submit_then(
        &self,
        plan: JobPlan,
        actor: &str,
        after: After,
    ) -> Result<DurableJobRecord> {
        self.enqueue(plan, actor, after, None).await
    }

    async fn enqueue(
        &self,
        plan: JobPlan,
        actor: &str,
        after: After,
        own_of: Option<String>,
    ) -> Result<DurableJobRecord> {
        if (self.fenced)() {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                "the lifecycle fence is active; no job was queued",
            ));
        }
        let transaction = Transaction::from_plan(&plan);
        // Keep the overlap check and the durable enqueue together across concurrent requests.
        let _submission = if transaction.is_some() || own_of.is_some() {
            Some(self.submission.lock().await)
        } else {
            None
        };
        {
            let live = self.live.lock().expect("job map");
            if let Some(tx) = &transaction
                && live
                    .values()
                    .filter_map(|live| live.transaction.as_ref())
                    .any(|active| active.overlaps(tx))
            {
                return Err(xpanel_err(
                    ErrorCode::Conflict,
                    "a job for these packages is already queued or running",
                ));
            }
            if own_of.is_some() && live.values().any(|live| live.own_of == own_of) {
                return Err(account_busy());
            }
        }
        let queue = if own_of.is_some() {
            &self.accounts
        } else {
            &self.tx
        };
        let permit = queue.try_reserve().map_err(|_| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                "the host job queue is full; no job was queued",
            )
        })?;
        let (summary, mut detail) = job_summary(&plan.summary, plan.detail.clone());
        detail["runner"] = json!(RUNNER_MARK);
        detail["steps"] = json!(Self::step_rows(&plan.steps));
        let now = now_iso_utc();
        let job = DurableJobRecord {
            id: uuid::Uuid::new_v4().to_string(),
            kind: plan.kind.clone(),
            reference_code: None,
            status: "queued".to_owned(),
            actor: actor.to_owned(),
            account_id: plan.account_id.clone(),
            attempt: 1,
            max_attempts: 1,
            idempotency_key: None,
            request_fingerprint: None,
            summary,
            detail,
            checkpoint: None,
            fencing_token: None,
            lease_owner: None,
            lease_expires_at: None,
            needs_attention: false,
            cancel_requested: false,
            error: None,
            failure_class: None,
            created_at: now.clone(),
            updated_at: now,
        };
        let (saved, _) = self.db.enqueue_durable_job(job).await?;
        self.live.lock().expect("job map").insert(
            saved.id.clone(),
            Live {
                transaction,
                own_of,
                ..Live::default()
            },
        );
        permit.send((saved.id.clone(), plan, after));
        Ok(saved)
    }

    /// Stop before the next step, or ask a running package manager to interrupt safely.
    pub async fn cancel(&self, id: &str) -> Result<DurableJobRecord> {
        let job = self
            .db
            .get_durable_job(id)
            .await?
            .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "Job not found"))?;
        if !is_runner_job(&job) {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                "this job runs as one request and cannot be cancelled",
            ));
        }
        let mut live = self.live.lock().expect("job map");
        match live.get_mut(id) {
            Some(entry) if matches!(job.status.as_str(), "queued" | "running") => {
                if let Some(tx) = &entry.transaction {
                    if tx.phase == "verifying" {
                        return Err(xpanel_err(
                            ErrorCode::PreconditionFailed,
                            "the package transaction has finished and is being verified",
                        ));
                    }
                    if !entry.cancel {
                        tx.interrupt();
                        append_tail(&mut entry.log, "Cancellation requested\n");
                    }
                }
                entry.cancel = true;
                let mut job = job;
                job.cancel_requested = true;
                Ok(job)
            }
            _ => Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("the job is already {}", job.status),
            )),
        }
    }

    /// The job's log: the live output while it runs, the saved tail afterwards. What the panel
    /// itself says in it is in the reader's language; the output of a program stays as it is.
    pub fn log_text(&self, job: &DurableJobRecord, locale: Locale) -> String {
        if let Some(entry) = self.live.lock().expect("job map").get(&job.id) {
            return tail(&entry.log).to_owned();
        }
        let output = job.detail["log"].as_str().unwrap_or_default();
        let error = job.error.as_deref();
        if output.is_empty() {
            recorded_log(&job.detail, error, locale)
        } else if error.is_some_and(|e| !output.contains(e)) {
            let end = if output.ends_with('\n') { "" } else { "\n" };
            format!("{output}{end}{}", recorded_log(&Value::Null, error, locale))
        } else {
            output.to_owned()
        }
    }

    fn step_rows(steps: &[JobStep]) -> Vec<Value> {
        steps
            .iter()
            .map(|s| {
                json!({ "id": s.id, "title": s.title.render(Locale::En), "titleMessage": s.title, "state": "pending", "exitCode": Value::Null,
                        "startedAt": Value::Null, "finishedAt": Value::Null })
            })
            .collect()
    }

    fn append(&self, id: &str, text: &str) {
        if let Some(entry) = self.live.lock().expect("job map").get_mut(id) {
            append_tail(&mut entry.log, text);
        }
    }

    fn cancelled(&self, id: &str) -> bool {
        self.live
            .lock()
            .expect("job map")
            .get(id)
            .is_some_and(|e| e.cancel)
    }

    async fn save(&self, job: &mut DurableJobRecord, rows: &[Value], progress: usize) {
        let meter = meter(job, rows, progress);
        if let Value::Object(m) = &mut job.detail {
            m.insert("steps".to_owned(), json!(rows));
            m.insert("progress".to_owned(), json!(progress));
            m.insert("meter".to_owned(), json!(meter));
            // Every runner job stops before its next step, a package transaction at once.
            m.insert("cancellable".to_owned(), json!(true));
            m.insert("cancelRequested".to_owned(), json!(self.cancelled(&job.id)));
        }
        job.updated_at = now_iso_utc();
        if let Err(e) = self.db.update_durable_job(job.clone()).await {
            tracing::warn!(job = %job.id, error = %e.message, "host job state was not saved");
        }
    }

    /// Waits before a package step while another program holds one of Debian's package locks, as
    /// the system's own daily update does for minutes: apt-get and dpkg fail at once on most of
    /// them. The step's outcome when it must not start: the wait was cancelled or met its limit.
    async fn wait_for_locks(&self, id: &str, step: &JobStep) -> Option<StepOutput> {
        if !step.env.iter().any(|(k, _)| *k == "DEBIAN_FRONTEND") {
            return None;
        }
        let ended = |output: String, interrupted: bool| {
            Some(StepOutput {
                code: None,
                output,
                timed_out: false,
                interrupted,
            })
        };
        let started = tokio::time::Instant::now();
        let mut said = String::new();
        while let Some(held) = self.locks.holder() {
            if self.cancelled(id) {
                return ended(String::new(), true);
            }
            if started.elapsed() >= self.locks.limit {
                return ended(
                    format!(
                        "another package job ({}, process {}) still holds the package lock after 10 minutes; start this job again once it ended",
                        held.program, held.pid
                    ),
                    false,
                );
            }
            let line = format!(
                "Waiting for another package job to end: {} (process {}) holds {}\n",
                held.program, held.pid, held.lock
            );
            if line != said {
                self.append(id, &line);
                said = line;
            }
            tokio::time::sleep(self.locks.poll).await;
        }
        None
    }

    async fn run_step(&self, id: &str, step: &JobStep, steps: &dyn StepRunner) -> StepOutput {
        let shown = if step.run_as.is_some() {
            format!(
                "$ (as {}) {}\n",
                step.run_as.as_deref().unwrap_or(""),
                step.argv.join(" ")
            )
        } else {
            format!("$ {}\n", step.argv.join(" "))
        };
        self.append(id, &shown);
        let out = match self.wait_for_locks(id, step).await {
            Some(ended) => ended,
            None => steps.run(step, self.package_step(id)).await,
        };
        self.append(id, &out.output);
        if !out.output.ends_with('\n') && !out.output.is_empty() {
            self.append(id, "\n");
        }
        out
    }

    async fn execute(&self, id: &str, plan: JobPlan, steps: &dyn StepRunner) {
        let Ok(Some(mut job)) = self.db.get_durable_job(id).await else {
            self.live.lock().expect("job map").remove(id);
            tracing::warn!(job = %id, "queued host job is missing from the database");
            return;
        };
        let mut rows = Self::step_rows(&plan.steps);
        let total = plan.steps.len().max(1);
        let mut outcome: std::result::Result<(), (String, bool)> = Ok(());
        if self.cancelled(id) {
            outcome = Err(("cancelled before it started".to_owned(), true));
        } else if (self.fenced)() {
            outcome = Err((
                "the lifecycle fence is active; the job did not start".to_owned(),
                false,
            ));
        } else {
            job.status = "running".to_owned();
            self.save(&mut job, &rows, 0).await;
        }
        let mut changed = false;
        for (i, step) in plan.steps.iter().enumerate() {
            if outcome.is_err() {
                break;
            }
            if self.cancelled(id) {
                outcome = Err((format!("cancelled before step {}", step.id), true));
                break;
            }
            if (self.fenced)() {
                outcome = Err((
                    format!("the lifecycle fence became active before step {}", step.id),
                    false,
                ));
                break;
            }
            rows[i]["state"] = json!("running");
            rows[i]["startedAt"] = json!(now_iso_utc());
            self.save(&mut job, &rows, i * 100 / total).await;
            let run = self.run_step(id, step, steps);
            tokio::pin!(run);
            let out = loop {
                tokio::select! {
                    output = &mut run => break output,
                    () = tokio::time::sleep(Duration::from_secs(1)), if plan.kind.starts_with("packages.") => {
                        let percent = self.live.lock().expect("job map").get(id)
                            .and_then(|live| live.transaction.as_ref()).and_then(|tx| tx.percent);
                        let progress = usize::from(percent.unwrap_or_default().min(99));
                        if job.detail["progress"] != progress || job.detail["cancelRequested"] != self.cancelled(id) {
                            self.save(&mut job, &rows, progress).await;
                        }
                    }
                }
            };
            changed |= !step.own_folder;
            let ok = out.code.is_some_and(|c| step.ok_codes.contains(&c));
            rows[i]["state"] = json!(if ok { "succeeded" } else { "failed" });
            rows[i]["exitCode"] = json!(out.code);
            rows[i]["finishedAt"] = json!(now_iso_utc());
            if out.interrupted {
                outcome = Err(("the package manager was interrupted".to_owned(), true));
            } else if !ok {
                let why = if out.timed_out {
                    out.output.clone()
                } else {
                    let line = last_line(&out.output);
                    match out.code {
                        Some(code) => format!("exit code {code}: {line}"),
                        None => line.to_owned(),
                    }
                };
                outcome = Err((format!("step {} failed: {why}", step.id), false));
            }
        }
        for row in &mut rows {
            if row["state"] == "pending" && outcome.is_err() {
                row["state"] = json!("skipped");
            }
        }
        let mut verification = Value::Null;
        if outcome.is_ok()
            && let Some(verify) = plan.verify
        {
            if let Some(tx) = self
                .live
                .lock()
                .expect("job map")
                .get_mut(id)
                .and_then(|live| live.transaction.as_mut())
            {
                tx.phase = "verifying";
                tx.percent = None;
            }
            match verify().await {
                Ok(detail) => verification = json!({ "ok": true, "detail": detail }),
                Err(reason) => {
                    verification = json!({ "ok": false, "detail": { "reason": reason } });
                    outcome = Err((format!("verification failed: {reason}"), false));
                }
            }
        }
        let mut recovery = Value::Null;
        if outcome.is_err() && changed {
            let attempted = |name: &str| {
                plan.steps.iter().zip(&rows).any(|(s, r)| {
                    s.id == name && r["state"] != "pending" && r["state"] != "skipped"
                })
            };
            let mut ran = Vec::new();
            let mut ok = true;
            for step in &plan.on_failure {
                if step.after.is_some_and(|a| !attempted(a)) {
                    continue;
                }
                let out = self.run_step(id, step, steps).await;
                ran.push(step.id.clone());
                if !out.code.is_some_and(|c| step.ok_codes.contains(&c)) {
                    self.append(id, &format!("recovery step {} did not succeed\n", step.id));
                    ok = false;
                    break;
                }
            }
            if !ran.is_empty() {
                recovery = json!({ "steps": ran, "ok": ok });
            }
        }
        let log = self.log_text(&job, Locale::En);
        if let Value::Object(m) = &mut job.detail {
            m.insert("logBytes".to_owned(), json!(log.len()));
            m.insert("log".to_owned(), json!(log));
            m.insert("verification".to_owned(), verification);
            m.insert("recovery".to_owned(), recovery);
        }
        match outcome {
            Ok(()) => job.status = "succeeded".to_owned(),
            Err((reason, true)) => {
                job.status = "cancelled".to_owned();
                job.error = Some(reason);
            }
            Err((reason, false)) => {
                job.status = "failed".to_owned();
                job.failure_class = Some(
                    if changed {
                        "unknown_outcome"
                    } else {
                        "permanent"
                    }
                    .to_owned(),
                );
                job.error = Some(reason);
            }
        }
        let progress = if job.status == "succeeded" { 100 } else { 0 };
        // Who reads that the job ended may start the account's next one at once.
        if let Some(live) = self.live.lock().expect("job map").get_mut(id) {
            live.own_of = None;
        }
        self.save(&mut job, &rows, progress).await;
        self.live.lock().expect("job map").remove(id);
    }
}

#[cfg(test)]
pub mod testing {
    use super::*;

    /// Records each step and answers with a scripted exit code by step id (0 by default).
    #[derive(Default)]
    pub struct RecordingRunner {
        pub calls: Mutex<Vec<JobStep>>,
        pub fail: Mutex<HashMap<String, i32>>,
    }

    impl StepRunner for RecordingRunner {
        fn run<'a>(
            &'a self,
            step: &'a JobStep,
            _package: Option<PackageStep<'a>>,
        ) -> BoxFuture<'a, StepOutput> {
            self.calls.lock().unwrap().push(step.clone());
            let code = self
                .fail
                .lock()
                .unwrap()
                .get(&step.id)
                .copied()
                .unwrap_or(0);
            Box::pin(async move {
                StepOutput {
                    code: Some(code),
                    output: format!("ran {}\n", step.id),
                    timed_out: false,
                    interrupted: false,
                }
            })
        }
    }

    /// Waits until the job leaves queued and running.
    pub async fn settle(db: &Arc<dyn AgentDbPort>, id: &str) -> DurableJobRecord {
        for _ in 0..400 {
            let job = db.get_durable_job(id).await.unwrap().unwrap();
            if !matches!(job.status.as_str(), "queued" | "running") {
                return job;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("job {id} did not settle");
    }
}

/// The job's progress in the shared model, from the runner's own step rows. A share is given only
/// where it is measured: the package manager's own percent while it works, the steps done of a
/// plan of several, all of it once the job succeeded. A one-step job shows work going on without
/// a share until it ends.
fn meter(job: &DurableJobRecord, rows: &[Value], progress: usize) -> Progress {
    let steps: Vec<ProgressStep> = rows
        .iter()
        .map(|row| ProgressStep {
            id: row["id"].as_str().unwrap_or_default().to_owned(),
            state: match row["state"].as_str() {
                Some("running") => StepState::Running,
                Some("succeeded") => StepState::Done,
                Some("failed") => StepState::Failed,
                Some("skipped") => StepState::Skipped,
                _ => StepState::Pending,
            },
            finished_at: row["finishedAt"].as_str().map(str::to_owned),
        })
        .collect();
    let total = steps.len() as u64;
    let done = steps.iter().filter(|s| s.state == StepState::Done).count() as u64;
    let phase = steps
        .iter()
        .find(|s| s.state == StepState::Running)
        .map(|s| s.id.clone());
    let several = total > 1;
    let percent = if job.status == "succeeded" {
        Some(100)
    } else if phase.is_some() && job.kind.starts_with("packages.") {
        u8::try_from(progress.min(99)).ok()
    } else if several {
        u8::try_from(done * 100 / total).ok()
    } else {
        None
    };
    Progress {
        phase,
        done: several.then_some(done),
        total: several.then_some(total),
        unit: several.then(|| "steps".to_owned()),
        percent,
        // The first save is when the job starts running; later saves keep that time.
        started_at: job
            .detail
            .pointer("/meter/startedAt")
            .and_then(Value::as_str)
            .map_or_else(now_iso_utc, str::to_owned),
        updated_at: now_iso_utc(),
        steps,
        ..Progress::default()
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{RecordingRunner, settle};
    use super::*;
    use crate::db_adapter::SqliteAgentDb;
    use std::sync::atomic::{AtomicBool, Ordering};
    use xpanel_db::client::Db;

    fn db() -> Arc<dyn AgentDbPort> {
        Arc::new(SqliteAgentDb::from_db(Db::open_test().unwrap(), None))
    }

    fn plan(steps: Vec<JobStep>, on_failure: Vec<JobStep>) -> JobPlan {
        JobPlan {
            kind: "packages.install".to_owned(),
            summary: StoredMessage::new(
                "{action, select, install {Install {packages}} other {Remove {packages}}}",
                json!({ "action": "install", "packages": "git" }),
            ),
            account_id: None,
            detail: json!({ "packages": ["git"] }),
            steps,
            on_failure,
            verify: None,
        }
    }

    fn step(id: &str) -> JobStep {
        JobStep::new(
            id,
            StoredMessage::new("Run the test step", json!({})),
            vec!["/usr/bin/true".to_owned(), id.to_owned()],
            5,
        )
        .with_env(PACKAGE_ENV)
    }

    #[tokio::test]
    async fn runs_steps_in_order_and_saves_log_and_states() {
        let db = db();
        let rec = Arc::new(RecordingRunner::default());
        let runner = HostJobRunner::start(db.clone(), rec.clone(), Arc::new(|| false));
        let job = runner
            .submit(plan(vec![step("a"), step("b")], vec![]), "root")
            .await
            .unwrap();
        assert_eq!(job.status, "queued");
        let done = settle(&db, &job.id).await;
        assert_eq!(done.status, "succeeded");
        let ids: Vec<_> = rec
            .calls
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.id.clone())
            .collect();
        assert_eq!(ids, ["a", "b"]);
        assert_eq!(done.detail["runner"], RUNNER_MARK);
        assert_eq!(done.detail["steps"][1]["state"], "succeeded");
        assert!(
            done.detail["log"]
                .as_str()
                .unwrap()
                .contains("$ /usr/bin/true b")
        );
        assert_eq!(done.detail["packages"][0], "git");
        // The shared meter: every step done, all of the share, and the job can be stopped.
        assert_eq!(done.detail["meter"]["percent"], 100);
        assert_eq!(done.detail["meter"]["done"], 2);
        assert_eq!(done.detail["meter"]["unit"], "steps");
        assert_eq!(done.detail["meter"]["steps"][1]["state"], "done");
        assert_eq!(done.detail["cancellable"], true);
    }

    #[tokio::test]
    async fn a_failed_step_fails_the_job_and_runs_recovery() {
        let db = db();
        let rec = Arc::new(RecordingRunner::default());
        rec.fail.lock().unwrap().insert("a".to_owned(), 100);
        let runner = HostJobRunner::start(db.clone(), rec.clone(), Arc::new(|| false));
        let job = runner
            .submit(
                plan(vec![step("a"), step("b")], vec![step("restart")]),
                "root",
            )
            .await
            .unwrap();
        let done = settle(&db, &job.id).await;
        assert_eq!(done.status, "failed");
        assert!(
            done.error
                .as_deref()
                .unwrap()
                .starts_with("step a failed: exit code 100")
        );
        assert_eq!(done.detail["steps"][1]["state"], "skipped");
        // A failed plan keeps the share of the steps it finished, none here.
        assert_eq!(done.detail["meter"]["percent"], 0);
        assert_eq!(done.detail["meter"]["steps"][0]["state"], "failed");
        let ids: Vec<_> = rec
            .calls
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.id.clone())
            .collect();
        assert_eq!(ids, ["a", "restart"]);
        assert_eq!(done.failure_class.as_deref(), Some("unknown_outcome"));
    }

    #[tokio::test]
    async fn a_step_that_fails_in_its_own_folder_leaves_a_known_outcome() {
        let db = db();
        let rec = Arc::new(RecordingRunner::default());
        rec.fail.lock().unwrap().insert("b".to_owned(), 22);
        let runner = HostJobRunner::start(db.clone(), rec, Arc::new(|| false));
        for (first, class) in [
            (step("a").in_own_folder(), "permanent"),
            (step("a"), "unknown_outcome"),
        ] {
            let steps = vec![first, step("b").in_own_folder()];
            let job = runner.submit(plan(steps, vec![]), "root").await.unwrap();
            let done = settle(&db, &job.id).await;
            assert_eq!(done.status, "failed");
            assert_eq!(done.failure_class.as_deref(), Some(class));
        }
    }

    #[tokio::test]
    async fn a_fenced_runner_refuses_and_starts_no_step() {
        let db = db();
        let fence = Arc::new(AtomicBool::new(true));
        let flag = fence.clone();
        let rec = Arc::new(RecordingRunner::default());
        let runner = HostJobRunner::start(
            db,
            rec.clone(),
            Arc::new(move || flag.load(Ordering::SeqCst)),
        );
        let err = runner
            .submit(plan(vec![step("a")], vec![]), "root")
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::PreconditionFailed);
        assert!(rec.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_job_keeps_its_summary_message_beside_the_english_summary() {
        let db = db();
        let runner = HostJobRunner::start(
            db.clone(),
            Arc::new(RecordingRunner::default()),
            Arc::new(|| false),
        );
        let job = runner
            .submit(plan(vec![step("install")], vec![]), "root")
            .await
            .unwrap();
        let done = settle(&db, &job.id).await;
        assert_eq!(done.summary.as_deref(), Some("Install git"));
        let message: StoredMessage =
            serde_json::from_value(done.detail[SUMMARY_MESSAGE_KEY].clone()).unwrap();
        assert_eq!(message.render(Locale::Ar), "تثبيت git");
    }

    #[test]
    fn every_message_the_agent_marks_has_arabic() {
        fn sources(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    sources(&path, out);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    out.push(path);
                }
            }
        }
        let mut files = Vec::new();
        sources(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut files,
        );
        let missing: Vec<String> = files
            .iter()
            .flat_map(|f| {
                xpanel_core::i18n::untranslated_marked_messages(
                    &std::fs::read_to_string(f).unwrap(),
                )
                .into_iter()
                .map(move |id| format!("{}: {id}", f.display()))
            })
            .collect();
        assert!(
            missing.is_empty(),
            "add these to backend_ar.json: {missing:#?}"
        );
    }

    #[tokio::test]
    async fn restart_marks_left_over_jobs_failed() {
        let db = db();
        let rec = Arc::new(RecordingRunner::default());
        let first = HostJobRunner::start(db.clone(), rec.clone(), Arc::new(|| true));
        // A queued job whose agent stopped before the worker took it.
        let mut job = DurableJobRecord {
            detail: json!({ "runner": RUNNER_MARK }),
            ..first.submit_record_for_test()
        };
        job.status = "queued".to_owned();
        let (saved, _) = db.enqueue_durable_job(job).await.unwrap();
        let second = HostJobRunner::start(db.clone(), rec, Arc::new(|| false));
        assert_eq!(second.recover().await.unwrap(), 1);
        let after = db.get_durable_job(&saved.id).await.unwrap().unwrap();
        assert_eq!(after.status, "failed");
        assert_eq!(after.error.as_deref(), Some("interrupted by restart"));
    }

    #[tokio::test]
    async fn a_failed_verification_rolls_back_only_what_was_attempted() {
        let db = db();
        let rec = Arc::new(RecordingRunner::default());
        let runner = HostJobRunner::start(db.clone(), rec.clone(), Arc::new(|| false));
        let mut p = plan(
            vec![step("stop"), step("install"), step("start")],
            vec![
                step("undo-never").after("upgrade"),
                step("undo-install").after("install"),
                step("undo-start"),
            ],
        );
        p.verify = Some(Box::new(|| {
            Box::pin(async { Err("version 8 did not answer".to_owned()) })
        }));
        let job = runner.submit(p, "root").await.unwrap();
        let done = settle(&db, &job.id).await;
        assert_eq!(done.status, "failed");
        assert_eq!(done.detail["verification"]["ok"], false);
        assert_eq!(
            done.detail["recovery"],
            json!({ "steps": ["undo-install", "undo-start"], "ok": true })
        );

        // A step failure stops the plan; recovery stops at its own first failure.
        rec.calls.lock().unwrap().clear();
        rec.fail.lock().unwrap().insert("install".to_owned(), 1);
        rec.fail
            .lock()
            .unwrap()
            .insert("undo-install".to_owned(), 1);
        let p = plan(
            vec![step("stop"), step("install"), step("start")],
            vec![step("undo-install").after("install"), step("undo-start")],
        );
        let job = runner.submit(p, "root").await.unwrap();
        let done = settle(&db, &job.id).await;
        assert_eq!(
            done.detail["recovery"],
            json!({ "steps": ["undo-install"], "ok": false })
        );
        let ids: Vec<_> = rec
            .calls
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.id.clone())
            .collect();
        assert_eq!(ids, ["stop", "install", "undo-install"]);
    }

    #[tokio::test]
    async fn a_step_ended_by_a_signal_names_it() {
        let db = db();
        let runner = HostJobRunner::start(db.clone(), Arc::new(HostStepRunner), Arc::new(|| false));
        let mut killed = step("reload-pools");
        killed.argv = ["/bin/sh", "-c", "echo at work; kill -TERM $$"]
            .map(str::to_owned)
            .to_vec();
        let job = runner
            .submit(plan(vec![killed], vec![]), "root")
            .await
            .unwrap();
        let error = settle(&db, &job.id).await.error.unwrap();
        assert_eq!(error, "step reload-pools failed: ended by signal SIGTERM");
        assert_eq!(
            xpanel_core::translator(Locale::Ar)
                .translation(&error)
                .unwrap(),
            "فشلت الخطوة reload-pools: أنهتها الإشارة SIGTERM"
        );
    }

    #[tokio::test]
    async fn a_running_package_stream_is_bounded_and_can_be_interrupted() {
        let db = db();
        let runner = HostJobRunner::start(db.clone(), Arc::new(HostStepRunner), Arc::new(|| false));
        let package_plan = || {
            // Emit a status after a long line, then wait for the real interrupt path.
            let mut command = step("install-packages");
            command.argv = vec![
                "/usr/bin/python3".into(),
                "-c".into(),
                format!(
                    "import signal,time; signal.signal(signal.SIGINT,signal.SIG_DFL); print('x'*{}); print('pmstatus:git:57.5:' + 'p'*100,flush=True); time.sleep(5)",
                    CAPTURE_BYTES + 1
                ),
            ];
            let mut p = plan(vec![command], vec![]);
            p.detail["componentIds"] = json!(["git"]);
            p
        };
        let job = runner.submit(package_plan(), "root").await.unwrap();
        assert_eq!(runner.active_packages()["git"]["id"], job.id);
        assert_eq!(
            runner
                .submit(package_plan(), "root")
                .await
                .unwrap_err()
                .code,
            ErrorCode::Conflict
        );
        tokio::time::timeout(Duration::from_secs(1), async {
            while runner.active_packages()["git"]["progress"] != 57 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let log = runner.log_text(&job, Locale::En);
        assert!(log.contains("pmstatus git 57.5%"));
        assert!(!log.contains(&"p".repeat(100)));
        assert!(log.len() <= LOG_TAIL_BYTES);
        assert!(runner.cancel(&job.id).await.unwrap().cancel_requested);
        let done = settle(&db, &job.id).await;
        assert_eq!(done.status, "cancelled");
        assert_eq!(done.detail["cancelRequested"], true);
        assert!(
            done.detail["log"]
                .as_str()
                .unwrap()
                .contains("Cancellation requested")
        );
        // The result is saved before the live entry goes.
        tokio::time::timeout(Duration::from_secs(1), async {
            while !runner.active_packages().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_package_step_waits_for_the_lock_of_another_program() {
        let dir = crate::test_dir::TestDir::new("xpanel-package-locks");
        let lock = dir.join("lists-lock");
        std::fs::write(&lock, "").unwrap();
        // Holds the lock from another process, as apt-get does, until it is stopped.
        let hold = || {
            let script = "import fcntl,sys,time; f=open(sys.argv[1],'a'); fcntl.lockf(f,fcntl.LOCK_EX); print('held',flush=True); time.sleep(30)";
            let mut child = std::process::Command::new("/usr/bin/python3")
                .args(["-c", script])
                .arg(&lock)
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut said = [0; 4];
            std::io::Read::read_exact(child.stdout.as_mut().unwrap(), &mut said).unwrap();
            child
        };
        let start = |limit: u64| {
            let (db, rec) = (db(), Arc::new(RecordingRunner::default()));
            let locks = PackageLocks {
                paths: vec![dir.join("missing"), lock.clone()],
                limit: Duration::from_millis(limit),
                poll: Duration::from_millis(10),
            };
            let runner =
                HostJobRunner::start_with_locks(db.clone(), rec.clone(), Arc::new(|| false), locks);
            (db, rec, runner)
        };
        let waiting = |pid: u32| {
            let at = lock.display();
            format!("Waiting for another package job to end: python3 (process {pid}) holds {at}\n")
        };

        // It says what it waits for and starts once the lock is free.
        let mut holder = hold();
        let (jobs, rec, runner) = start(60_000);
        let job = runner
            .submit(plan(vec![step("install")], vec![]), "root")
            .await
            .unwrap();
        let line = waiting(holder.id());
        while !runner.log_text(&job, Locale::En).contains(&line) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(rec.calls.lock().unwrap().is_empty());
        holder.kill().unwrap();
        holder.wait().unwrap();
        let done = settle(&jobs, &job.id).await;
        assert_eq!(done.status, "succeeded");
        assert_eq!(
            done.detail["log"]
                .as_str()
                .unwrap()
                .matches(line.trim_end())
                .count(),
            1
        );
        assert_eq!(rec.calls.lock().unwrap().len(), 1);

        // At the limit the job fails with the reason, and a step that changes no package never waits.
        let mut holder = hold();
        let (jobs, rec, runner) = start(30);
        let mut other = plan(vec![step("reload").with_env(&[])], vec![]);
        other.detail = json!({ "packages": ["zip"] });
        let other = runner.submit(other, "root").await.unwrap();
        let job = runner
            .submit(plan(vec![step("install")], vec![]), "root")
            .await
            .unwrap();
        assert_eq!(settle(&jobs, &other.id).await.status, "succeeded");
        let failed = settle(&jobs, &job.id).await;
        assert_eq!(failed.status, "failed");
        let why = format!(
            "step install failed: another package job (python3, process {}) still holds the package lock after 10 minutes; start this job again once it ended",
            holder.id()
        );
        assert_eq!(failed.error.as_deref(), Some(why.as_str()));
        assert_eq!(rec.calls.lock().unwrap().len(), 1);

        // Cancelling ends the wait.
        let (jobs, rec, runner) = start(60_000);
        let job = runner
            .submit(plan(vec![step("install")], vec![]), "root")
            .await
            .unwrap();
        while !runner.log_text(&job, Locale::En).contains("Waiting for") {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        runner.cancel(&job.id).await.unwrap();
        assert_eq!(settle(&jobs, &job.id).await.status, "cancelled");
        assert!(rec.calls.lock().unwrap().is_empty());
        holder.kill().unwrap();
        holder.wait().unwrap();
    }

    #[tokio::test]
    async fn cancel_stops_a_queued_job() {
        let db = db();
        let rec = Arc::new(RecordingRunner::default());
        let runner = HostJobRunner::start(db.clone(), rec.clone(), Arc::new(|| false));
        // Hold the worker on a first job so the second one waits in the queue.
        let gate = Arc::new(tokio::sync::Notify::new());
        let held = gate.clone();
        let mut first = plan(vec![step("a")], vec![]);
        first.verify = Some(Box::new(move || {
            Box::pin(async move {
                held.notified().await;
                Ok(json!({}))
            })
        }));
        assert!(runner.is_idle());
        let a = runner.submit(first, "root").await.unwrap();
        assert!(!runner.is_idle());
        let b = runner
            .submit(plan(vec![step("b")], vec![]), "root")
            .await
            .unwrap();
        runner.cancel(&b.id).await.unwrap();
        gate.notify_one();
        assert_eq!(settle(&db, &a.id).await.status, "succeeded");
        assert_eq!(settle(&db, &b.id).await.status, "cancelled");
        let ids: Vec<_> = rec
            .calls
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.id.clone())
            .collect();
        assert_eq!(ids, ["a"]);
    }

    #[tokio::test]
    async fn accounts_and_the_server_never_wait_for_each_other() {
        let db = db();
        let rec = Arc::new(RecordingRunner::default());
        let runner = HostJobRunner::start(db.clone(), rec, Arc::new(|| false));
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let held = |account: Option<&str>| {
            let gate = gate.clone();
            let mut plan = plan(vec![step("a")], vec![]);
            plan.account_id = account.map(str::to_owned);
            plan.verify = Some(Box::new(move || {
                Box::pin(async move {
                    gate.acquire().await.unwrap().forget();
                    Ok(json!({}))
                })
            }));
            plan
        };
        let own = |account: &str| {
            let mut plan = plan(vec![step("b")], vec![]);
            plan.account_id = Some(account.to_owned());
            plan
        };
        let server = runner.submit(held(None), "root").await.unwrap();
        // The server's worker is taken, and an account's own work runs all the same.
        let [a1, a2, a3, a4] = [1, 2, 3, 4].map(|n| uuid::Uuid::from_u128(n).to_string());
        let bob = runner.submit_own(own(&a1), "bob").await.unwrap();
        assert_eq!(settle(&db, &bob.id).await.status, "succeeded");
        gate.add_permits(1);
        assert_eq!(settle(&db, &server.id).await.status, "succeeded");

        // One job of each account at a time, and the server's work passes all of them.
        let mut waiting = Vec::new();
        for account in [&a1, &a2, &a3, &a4] {
            let job = runner.submit_own(held(Some(account)), "bob").await;
            waiting.push(job.unwrap());
        }
        let again = runner.submit_own(own(&a4), "bob").await.unwrap_err();
        assert_eq!(again.code, account_busy().code);
        let next = plan(vec![step("c")], vec![]);
        let next = runner.submit(next, "root").await.unwrap();
        assert_eq!(settle(&db, &next.id).await.status, "succeeded");
        // They pass the gate in any order.
        gate.add_permits(waiting.len());
        for job in &waiting {
            assert_eq!(settle(&db, &job.id).await.status, "succeeded");
        }
    }

    impl HostJobRunner {
        fn submit_record_for_test(&self) -> DurableJobRecord {
            DurableJobRecord {
                id: uuid::Uuid::new_v4().to_string(),
                kind: "packages.install".to_owned(),
                reference_code: None,
                status: "queued".to_owned(),
                actor: "root".to_owned(),
                account_id: None,
                attempt: 1,
                max_attempts: 1,
                idempotency_key: None,
                request_fingerprint: None,
                summary: Some("left over".to_owned()),
                detail: json!({}),
                checkpoint: None,
                fencing_token: None,
                lease_owner: None,
                lease_expires_at: None,
                needs_attention: false,
                cancel_requested: false,
                error: None,
                failure_class: None,
                created_at: now_iso_utc(),
                updated_at: now_iso_utc(),
            }
        }
    }
}
