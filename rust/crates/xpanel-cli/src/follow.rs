//! Follows the job a call starts until it ends: its progress goes to standard error, as a list of
//! steps on a terminal (`view`) and one line per step otherwise, or to standard output as one
//! JSON object a line with `--json`; the result and the exit status are the job's own.

mod view;

pub(crate) use view::plain;

use crate::{
    ActAs, CliApiCommand, CliApiMethod, CliCall, CliIo, CliResponse, CliTransportError,
    EXIT_CANCELLED, EXIT_FAILED, EXIT_INTERRUPTED, EXIT_OK, EXIT_REFUSED, encode_uri_component,
};
use serde_json::{Value, json};
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;
use tokio::time::Instant;

/// How often a running job is read again; the server keeps one row a job, so this stays light.
const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// How long the panel may stay away while a job runs: an update of xPanel restarts it under its own job.
const PANEL_AWAY: Duration = Duration::from_secs(600);

/// Whether the reply says the call started a job.
pub(crate) fn started_job(status: u16, reply: &Value) -> bool {
    status == 202 && reply.pointer("/job/id").is_some_and(Value::is_string)
}

/// Whether `job watch` read the job it follows.
pub(crate) fn watched_job(call: &CliCall, reply: &Value) -> bool {
    call.watch && reply.pointer("/job/id").is_some_and(Value::is_string)
}

/// How following a job ended.
pub(crate) enum Followed {
    /// The job ended: its exit status, its HTTP status and its result or reason.
    Ended(i32, u64, Value),
    /// Ctrl-C stopped following; the job goes on.
    Interrupted,
    /// The job's state could not be read.
    Lost,
}

/// Follows the job `reply` names and writes what it answered; `interrupt` is Ctrl-C.
pub(crate) async fn follow<I, T, Fut, S>(
    call: &CliCall,
    reply: Value,
    io: &mut I,
    transport: &mut T,
    interrupt: Pin<&mut S>,
) -> i32
where
    I: CliIo + ?Sized,
    T: FnMut(CliCall) -> Fut,
    Fut: Future<Output = Result<CliResponse, CliTransportError>>,
    S: Future,
{
    let (exit, status, payload) = match to_end(call, reply, io, transport, interrupt).await {
        Followed::Ended(exit, status, payload) => (exit, status, payload),
        Followed::Interrupted => return EXIT_INTERRUPTED,
        Followed::Lost => return EXIT_FAILED,
    };
    let key = if exit == EXIT_OK { "data" } else { "error" };
    let document = json!({ "status": status, key: payload });
    let text = if call.json {
        serde_json::to_string(&document)
    } else {
        serde_json::to_string_pretty(&document)
    };
    io.write_stdout(text.unwrap_or_else(|_| "{}".to_owned()).as_bytes());
    io.write_stdout(b"\n");
    exit
}

/// Shows the progress of the job `reply` names until it ends, `interrupt` comes or its state
/// cannot be read any more.
pub(crate) async fn to_end<I, T, Fut, S>(
    call: &CliCall,
    mut reply: Value,
    io: &mut I,
    transport: &mut T,
    mut interrupt: Pin<&mut S>,
) -> Followed
where
    I: CliIo + ?Sized,
    T: FnMut(CliCall) -> Fut,
    Fut: Future<Output = Result<CliResponse, CliTransportError>>,
    S: Future,
{
    let command = call.command;
    let mut job = reply["job"].take();
    let id = job["id"].as_str().unwrap_or_default().to_owned();
    let base = match command {
        CliApiCommand::Xuapi => "/api/account/jobs",
        CliApiCommand::Xwhmapi => "/api/jobs",
    };
    let read = CliCall {
        command,
        act_as: call.act_as.clone(),
        method: CliApiMethod::Get,
        path: format!("{base}/{}", encode_uri_component(&id)),
        body: None,
        wait: false,
        json: false,
        watch: false,
    };
    let mut view = (!call.json && io.stderr_terminal().is_some()).then(|| {
        // A job watched from its middle began before this call: its times are not known here.
        view::View::new((!call.watch).then(Instant::now))
    });
    let mut shown = String::new();
    let mut first = true;
    let mut away: Option<Instant> = None;
    loop {
        match (&mut view, io.stderr_terminal()) {
            (Some(view), Some(terminal)) => {
                io.write_stderr(&view.draw(&job, terminal, Instant::now()));
            }
            _ => show(io, call.json, &job, &mut shown),
        }
        if finished(&job) {
            break;
        }
        let delay = if first { Duration::ZERO } else { POLL_INTERVAL };
        first = false;
        let read_once = async {
            tokio::time::sleep(delay).await;
            transport(read.clone()).await
        };
        let answer = tokio::select! {
            answer = read_once => answer,
            // Ctrl-C ends the wait between two reads; the job itself goes on.
            _ = &mut interrupt => {
                interrupted(io, command, call.act_as.as_ref(), &id, view.is_some());
                return Followed::Interrupted;
            }
        };
        let why = match answer {
            Ok(res) if (200..300).contains(&res.status) => {
                let next = serde_json::from_slice::<Value>(&res.body)
                    .map_or(Value::Null, |mut v| v["job"].take());
                if !next.is_object() {
                    return lost(io, command, &id, "the reply holds no job");
                }
                away = None;
                job = next;
                continue;
            }
            // Too many calls at once say nothing about the job either.
            Ok(res) if matches!(res.status, 429 | 502..=504) => format!("HTTP {}", res.status),
            Ok(res) => return lost(io, command, &id, &format!("HTTP {}", res.status)),
            Err(err) => err.message,
        };
        let since = *away.get_or_insert_with(|| {
            if let Some(view) = &mut view {
                view.leave();
            }
            io.write_stderr(&format!(
                "{}: the panel does not answer ({why}); waiting for it to come back\n",
                command.as_str()
            ));
            Instant::now()
        });
        if since.elapsed() >= PANEL_AWAY {
            return lost(io, command, &id, &why);
        }
    }

    match job["status"].as_str() {
        Some("succeeded") => {
            // The start reply's own fields (zones restored at once) plus what the job answered.
            reply.as_object_mut().map(|o| o.remove("job"));
            merge(&mut reply, job["result"].take());
            Followed::Ended(EXIT_OK, 200, reply)
        }
        Some("cancelled") => Followed::Ended(
            EXIT_CANCELLED,
            409,
            json!({
                "code": "CANCELLED",
                "message": job["error"].as_str().unwrap_or("stopped before it finished"),
                "jobId": id,
            }),
        ),
        _ => match job["failure"].take() {
            Value::Object(failure) => {
                let status = failure.get("status").and_then(Value::as_u64).unwrap_or(500);
                let exit = if (400..500).contains(&status) {
                    EXIT_REFUSED
                } else {
                    EXIT_FAILED
                };
                Followed::Ended(exit, status, Value::Object(failure))
            }
            _ => Followed::Ended(
                EXIT_FAILED,
                500,
                json!({
                    "code": "JOB_FAILED",
                    "message": job["error"].as_str().unwrap_or("the job failed"),
                    "jobId": id,
                }),
            ),
        },
    }
}

fn finished(job: &Value) -> bool {
    matches!(
        job["status"].as_str(),
        Some("succeeded" | "failed" | "cancelled")
    )
}

/// The command that runs `verb` on job `id` as this call did, for the reader to type.
fn job_command(command: CliApiCommand, act_as: Option<&ActAs>, verb: &str, id: &str) -> String {
    let who = act_as.map_or(String::new(), |a| {
        format!(" --{}={}", a.kind.as_str(), a.name)
    });
    format!("{}{who} job {verb} {id}", command.as_str())
}

/// Ctrl-C stopped the wait: the job goes on, and the reader learns how to follow or stop it.
fn interrupted<I: CliIo + ?Sized>(
    io: &mut I,
    command: CliApiCommand,
    act_as: Option<&ActAs>,
    id: &str,
    terminal: bool,
) {
    // The terminal wrote ^C on the line the cursor was on.
    if terminal {
        io.write_stderr("\n");
    }
    io.write_stderr(&format!(
        "{}: stopped following job {id}; the job goes on.\n  Follow it again: {}\n  Stop it: {}\n",
        command.as_str(),
        job_command(command, act_as, "watch", id),
        job_command(command, act_as, "stop", id),
    ));
}

/// The job's state could not be read: the work may still run, so the outcome is unknown.
fn lost<I: CliIo + ?Sized>(io: &mut I, command: CliApiCommand, id: &str, why: &str) -> Followed {
    io.write_stderr(&format!(
        "{}: the job's state could not be read ({why}); it may still be running: job {id}\n",
        command.as_str()
    ));
    Followed::Lost
}

/// Writes the job's progress when it changed: a line for each step, or a JSON object.
fn show<I: CliIo + ?Sized>(io: &mut I, json: bool, job: &Value, shown: &mut String) {
    let line = describe(job);
    if json {
        if line != *shown {
            let event = json!({
                "event": "progress",
                "job": {
                    "id": job["id"],
                    "kind": job["kind"],
                    "status": job["status"],
                    "meter": job["meter"],
                },
            });
            io.write_stdout(event.to_string().as_bytes());
            io.write_stdout(b"\n");
            line.clone_into(shown);
        }
        return;
    }
    // One line a step: counts and bytes change too often for a log.
    let running_step = job["steps"]
        .as_array()
        .and_then(|steps| steps.iter().find(|s| s["state"] == "running"))
        .and_then(|s| s["id"].as_str());
    let step = format!(
        "{} {}",
        job["status"].as_str().unwrap_or_default(),
        job.pointer("/meter/phase")
            .and_then(Value::as_str)
            .or(running_step)
            .unwrap_or_default()
    );
    if step != *shown {
        io.write_stderr(&format!("{line}\n"));
        step.clone_into(shown);
    }
}

/// One line of what the job is doing, from what the server measured; nothing is estimated here.
fn describe(job: &Value) -> String {
    let title = job["summary"].as_str().unwrap_or("job");
    let status = job["status"].as_str().unwrap_or("queued");
    let meter = &job["meter"];
    match status {
        "succeeded" => return format!("{title}: done"),
        "cancelled" => return format!("{title}: stopped"),
        "failed" => {
            let why = job["error"].as_str().unwrap_or("failed");
            return format!("{title}: failed: {why}");
        }
        _ => {}
    }
    // A host job has no meter: its running step and the share it reports stand for them.
    let step = job["steps"]
        .as_array()
        .and_then(|steps| steps.iter().find(|s| s["state"] == "running"))
        .and_then(|s| s["title"].as_str());
    let mut parts = vec![match meter["phase"].as_str().or(step) {
        Some(phase) => view::label(phase).to_owned(),
        None => status.to_owned(),
    }];
    let percent = percent(job);
    if let Some(percent) = percent {
        parts[0].push_str(&format!(" {percent}%"));
    }
    parts.extend(units(meter));
    if let Some(item) = meter["item"].as_str() {
        parts.push(item.to_owned());
    }
    parts.extend(moved(meter));
    format!("{title}: {}", parts.join(" · "))
}

/// The measured share; a host job reports its own.
fn percent(job: &Value) -> Option<u64> {
    job.pointer("/meter/percent")
        .and_then(Value::as_u64)
        .or_else(|| {
            job["progress"]
                .as_u64()
                .filter(|p| *p > 0 && job["meter"].is_null())
        })
}

/// `1 of 3 accounts`.
fn units(meter: &Value) -> Option<String> {
    let (done, unit) = (meter["done"].as_u64()?, meter["unit"].as_str()?);
    Some(match meter["total"].as_u64() {
        Some(total) => format!("{} of {} {unit}", grouped(done), grouped(total)),
        None => format!("{} {unit}", grouped(done)),
    })
}

/// `12,480`
fn grouped(count: u64) -> String {
    let digits = count.to_string();
    let mut out = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// The bytes of the phase, their rate and the time left, as far as they are measured.
fn moved(meter: &Value) -> Vec<String> {
    let mut parts = Vec::new();
    if let Some(bytes) = meter["bytes"].as_u64() {
        parts.push(match meter["bytesTotal"].as_u64() {
            Some(total) => format!("{} of {}", size(bytes), size(total)),
            None => size(bytes),
        });
    }
    if let Some(rate) = meter["rate"].as_u64() {
        parts.push(format!("{}/s", size(rate)));
    }
    if let Some(eta) = meter["etaSeconds"].as_u64() {
        parts.push(format!("{} left", duration(eta)));
    }
    parts
}

fn size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

pub(crate) fn duration(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m {}s", seconds / 60, seconds % 60),
        _ => format!("{}h {}m", seconds / 3600, seconds % 3600 / 60),
    }
}

/// Puts `add` over `base`, object fields one by one; a missing result keeps what is there.
fn merge(base: &mut Value, add: Value) {
    match (base, add) {
        (_, Value::Null) => {}
        (Value::Object(into), Value::Object(from)) => {
            for (key, value) in from {
                merge(into.entry(key).or_insert(Value::Null), value);
            }
        }
        (into, value) => *into = value,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Map;

    #[test]
    fn describes_only_what_the_server_measured() {
        let job = json!({
            "summary": "Back up 3 accounts",
            "status": "running",
            "meter": {
                "phase": "accounts", "percent": 33, "done": 1, "total": 3, "unit": "accounts",
                "item": "alice", "bytes": 1_572_864, "rate": 524_288, "etaSeconds": 75,
            },
        });
        assert_eq!(
            describe(&job),
            "Back up 3 accounts: Backing up accounts 33% · 1 of 3 accounts · alice · 1.5 MiB · 512.0 KiB/s · 1m 15s left"
        );
        let unmeasured = json!({ "summary": "Restore files", "status": "running", "meter": { "phase": "files" } });
        assert_eq!(describe(&unmeasured), "Restore files: Restoring files");
        let failed = json!({ "summary": "Restore files", "status": "failed", "error": "Disk quota exceeded" });
        assert_eq!(
            describe(&failed),
            "Restore files: failed: Disk quota exceeded"
        );
    }

    #[test]
    fn a_host_job_shows_its_running_step_and_share() {
        let job = json!({
            "summary": "Install packages",
            "status": "running",
            "progress": 40,
            "meter": null,
            "steps": [
                { "id": "download", "title": "Download", "state": "succeeded" },
                { "id": "transaction", "title": "Install", "state": "running" },
            ],
        });
        assert_eq!(describe(&job), "Install packages: Install 40%");
        let queued = json!({ "summary": "Install packages", "status": "queued", "progress": 0, "steps": [] });
        assert_eq!(describe(&queued), "Install packages: queued");
    }

    #[tokio::test]
    async fn ctrl_c_tells_how_to_follow_or_stop_the_job_again() {
        let mut io = Recorder::default();
        let as_user = ActAs {
            kind: crate::ActAsKind::User,
            name: "alice".to_owned(),
        };
        interrupted(&mut io, CliApiCommand::Xuapi, Some(&as_user), "j-1", true);
        assert_eq!(
            io.stderr,
            "\nxuapi: stopped following job j-1; the job goes on.\n  Follow it again: xuapi --user=alice job watch j-1\n  Stop it: xuapi --user=alice job stop j-1\n"
        );
        let mut io = Recorder::default();
        interrupted(&mut io, CliApiCommand::Xwhmapi, None, "j-2", false);
        assert!(io.stderr.contains("Stop it: xwhmapi job stop j-2\n"));

        let call = CliCall {
            command: CliApiCommand::Xwhmapi,
            act_as: None,
            method: CliApiMethod::Post,
            path: "/api/backups".to_owned(),
            body: None,
            wait: true,
            json: false,
            watch: false,
        };
        let mut never = |_: CliCall| std::future::pending();
        let pressed = std::pin::pin!(std::future::ready(()));
        let reply = json!({ "job": { "id": "j-3" } });
        let exit = follow(&call, reply, &mut io, &mut never, pressed).await;
        assert_eq!(exit, EXIT_INTERRUPTED);
    }

    #[derive(Default)]
    struct Recorder {
        stderr: String,
    }

    impl CliIo for Recorder {
        fn write_stdout(&mut self, _: &[u8]) {}
        fn write_stderr(&mut self, text: &str) {
            self.stderr.push_str(text);
        }
        fn read_stdin(&mut self) -> std::io::Result<String> {
            Ok(String::new())
        }
        fn default_account(&self) -> Option<String> {
            None
        }
        fn stderr_terminal(&self) -> Option<crate::Terminal> {
            None
        }
        fn ask(&mut self, _: &str) -> Option<String> {
            None
        }
    }

    #[test]
    fn keeps_the_fields_the_start_reply_answered() {
        let mut reply = json!({ "restored": { "zones": ["example.com"] } });
        merge(
            &mut reply,
            json!({ "file": "a.tar.zst", "restored": { "databases": ["alice_wp"] } }),
        );
        assert_eq!(
            reply,
            json!({ "file": "a.tar.zst", "restored": { "zones": ["example.com"], "databases": ["alice_wp"] } })
        );
        let mut empty = Value::Object(Map::new());
        merge(&mut empty, Value::Null);
        assert_eq!(empty, json!({}));
    }

    #[test]
    fn sizes_and_durations_read_plainly() {
        assert_eq!(size(512), "512 B");
        assert_eq!(size(1536), "1.5 KiB");
        assert_eq!(duration(42), "42s");
        assert_eq!(duration(3725), "1h 2m");
    }
}
