//! Follows the job a call starts until it ends: its progress goes to standard error, as one
//! redrawn line on a terminal and one line per step otherwise, or to standard output as one
//! JSON object a line with `--json`; the result and the exit status are the job's own.

use crate::{
    CliApiCommand, CliApiMethod, CliCall, CliIo, CliResponse, CliTransportError, EXIT_CANCELLED,
    EXIT_FAILED, EXIT_OK, EXIT_REFUSED, encode_uri_component,
};
use serde_json::{Value, json};
use std::future::Future;
use std::time::Duration;

/// How often a running job is read again; the server keeps one row a job, so this stays light.
const POLL_INTERVAL: Duration = Duration::from_secs(1);
/// A redrawn line longer than a narrow terminal would wrap and break the redraw.
const LINE_CHARS: usize = 100;

/// Whether the reply says the call started a job.
pub(crate) fn started_job(status: u16, reply: &Value) -> bool {
    status == 202 && reply.pointer("/job/id").is_some_and(Value::is_string)
}

pub(crate) async fn follow<I, T, Fut>(
    call: &CliCall,
    mut reply: Value,
    io: &mut I,
    transport: &mut T,
) -> i32
where
    I: CliIo + ?Sized,
    T: FnMut(CliCall) -> Fut,
    Fut: Future<Output = Result<CliResponse, CliTransportError>>,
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
    };
    let redraw = !call.json && io.stderr_is_terminal();
    let mut shown = String::new();
    let mut first = true;
    loop {
        show(io, call.json, redraw, &job, &mut shown);
        if finished(&job) {
            break;
        }
        if !first {
            tokio::time::sleep(POLL_INTERVAL).await;
        }
        first = false;
        let next = match transport(read.clone()).await {
            Ok(res) if (200..300).contains(&res.status) => {
                serde_json::from_slice::<Value>(&res.body)
                    .map_or(Value::Null, |mut v| v["job"].take())
            }
            Ok(res) => return lost(io, command, &id, redraw, &format!("HTTP {}", res.status)),
            Err(err) => return lost(io, command, &id, redraw, &err.message),
        };
        if !next.is_object() {
            return lost(io, command, &id, redraw, "the reply holds no job");
        }
        job = next;
    }
    if redraw {
        io.write_stderr("\n");
    }

    let (exit, status, payload) = match job["status"].as_str() {
        Some("succeeded") => {
            // The start reply's own fields (zones restored at once) plus what the job answered.
            reply.as_object_mut().map(|o| o.remove("job"));
            merge(&mut reply, job["result"].take());
            (EXIT_OK, 200, reply)
        }
        Some("cancelled") => (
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
                (exit, status, Value::Object(failure))
            }
            _ => (
                EXIT_FAILED,
                500,
                json!({
                    "code": "JOB_FAILED",
                    "message": job["error"].as_str().unwrap_or("the job failed"),
                    "jobId": id,
                }),
            ),
        },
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

fn finished(job: &Value) -> bool {
    matches!(
        job["status"].as_str(),
        Some("succeeded" | "failed" | "cancelled")
    )
}

/// The job's state could not be read: the work may still run, so the outcome is unknown.
fn lost<I: CliIo + ?Sized>(
    io: &mut I,
    command: CliApiCommand,
    id: &str,
    redraw: bool,
    why: &str,
) -> i32 {
    if redraw {
        io.write_stderr("\n");
    }
    io.write_stderr(&format!(
        "{}: the job's state could not be read ({why}); it may still be running: job {id}\n",
        command.as_str()
    ));
    EXIT_FAILED
}

/// Writes the job's progress when it changed: a new line for each step, or the redrawn line.
fn show<I: CliIo + ?Sized>(io: &mut I, json: bool, redraw: bool, job: &Value, shown: &mut String) {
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
    if redraw {
        if line != *shown {
            let cut: String = line.chars().take(LINE_CHARS).collect();
            io.write_stderr(&format!("\r\x1b[2K{cut}"));
            line.clone_into(shown);
        }
        return;
    }
    // One line a step: counts and bytes change too often for a log.
    let step = format!(
        "{} {}",
        job["status"].as_str().unwrap_or_default(),
        job.pointer("/meter/phase")
            .and_then(Value::as_str)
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
    let mut parts = vec![match meter["phase"].as_str() {
        Some(phase) => phase.to_owned(),
        None => status.to_owned(),
    }];
    if let Some(percent) = meter["percent"].as_u64() {
        parts[0].push_str(&format!(" {percent}%"));
    }
    if let (Some(done), Some(unit)) = (meter["done"].as_u64(), meter["unit"].as_str()) {
        parts.push(match meter["total"].as_u64() {
            Some(total) => format!("{done} of {total} {unit}"),
            None => format!("{done} {unit}"),
        });
    }
    if let Some(item) = meter["item"].as_str() {
        parts.push(item.to_owned());
    }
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
    format!("{title}: {}", parts.join(" · "))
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

fn duration(seconds: u64) -> String {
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
            "summary": "Back up 3 accounts (manual)",
            "status": "running",
            "meter": {
                "phase": "accounts", "percent": 33, "done": 1, "total": 3, "unit": "accounts",
                "item": "alice", "bytes": 1_572_864, "rate": 524_288, "etaSeconds": 75,
            },
        });
        assert_eq!(
            describe(&job),
            "Back up 3 accounts (manual): accounts 33% · 1 of 3 accounts · alice · 1.5 MiB · 512.0 KiB/s · 1m 15s left"
        );
        let unmeasured = json!({ "summary": "Restore files", "status": "running", "meter": { "phase": "files" } });
        assert_eq!(describe(&unmeasured), "Restore files: files");
        let failed = json!({ "summary": "Restore files", "status": "failed", "error": "Disk quota exceeded" });
        assert_eq!(
            describe(&failed),
            "Restore files: failed: Disk quota exceeded"
        );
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
