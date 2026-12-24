//! The progress of a followed job on a terminal. A finished step keeps one line with its size and
//! time; only the running step is redrawn: its name, its share as a bar, and its figures. Times and
//! percentages end at one edge, so nothing moves sideways while the numbers change.

use super::{duration, moved, percent, size, units};
use crate::Terminal;
use serde_json::Value;
use tokio::time::Instant;

/// The names of the steps, as the panel shows them (`progress.phase` of its English catalogue).
const LABELS: &[(&str, &str)] = &[
    ("waiting", "Waiting for the running backup"),
    ("accounts", "Backing up accounts"),
    ("control", "Panel settings snapshot"),
    ("retention", "Removing expired remote archives"),
    ("upload", "Sending to destinations"),
    ("databases", "Databases"),
    ("archive", "Writing the archive"),
    ("store", "Saving the archive"),
    ("recovery", "Recovery archive of the current files"),
    ("files", "Restoring files"),
    ("verify", "Checking the restored files"),
    ("exporting", "Packing on the source server"),
    ("copying", "Copying to this server"),
    ("home", "Copying the home folder"),
    ("importing", "Importing"),
    ("reconciling", "Setting up services"),
    ("verifying", "Checking the sites"),
    ("freezing", "Freezing the source"),
    ("syncing", "Syncing the latest changes"),
    ("cutting-over", "Switching over"),
    ("extract", "Extracting the files"),
    ("check-archive", "Checking the archive"),
    ("read-archive", "Reading the archive's contents"),
    ("unpack", "Unpacking the archive"),
    ("certificates", "Installing the archive certificates"),
    ("dkim", "Mail signing keys"),
    ("mail", "Reading and counting the mail"),
    ("cleanup", "Moving the cleared items to the trash"),
    ("names", "Checking the names point here"),
    (
        "order",
        "Ordering and validating with the certificate authority",
    ),
    ("install", "Installing the certificate"),
    ("reload", "Reloading the web server"),
    ("release", "Checking the signed release"),
    ("snapshot", "Saving the current files"),
    ("apply", "Writing the application files"),
    ("readback", "Checking the written files"),
    ("commit", "Committing the change"),
    ("recover", "Restoring the previous files"),
    ("removal", "Deleting files"),
    ("retire", "Removing databases and system users"),
];
/// The widest a line gets: the eye follows it from the name to its time.
const WIDTH: usize = 68;
/// What stands before the text of every line: `  ✓  `.
const INDENT: usize = 5;

const BOLD: &str = "1";
const DIM: &str = "2";
const RED: &str = "31";
const GREEN: &str = "32";
const YELLOW: &str = "33";
const CYAN: &str = "36";

/// The words for a step; one without words keeps its own name.
pub(super) fn label(id: &str) -> &str {
    LABELS.iter().find(|(k, _)| *k == id).map_or(id, |l| l.1)
}

struct Running {
    id: String,
    /// `None` when the step had begun before this call looked.
    since: Option<Instant>,
    /// The bytes of the whole step, once the server knows them.
    bytes: Option<u64>,
}

pub(super) struct View {
    began: Option<Instant>,
    titled: bool,
    /// The steps whose line stays.
    settled: Vec<String>,
    running: Option<Running>,
    /// The redrawn lines, and how many of them stand above the cursor.
    live: String,
    lines: usize,
}

impl View {
    /// `began`: when the job started, if this call started it.
    pub(super) fn new(began: Option<Instant>) -> Self {
        Self {
            began,
            titled: false,
            settled: Vec::new(),
            running: None,
            live: String::new(),
            lines: 0,
        }
    }

    /// Something else was written: the lines above stay, and the next ones start below it.
    pub(super) fn leave(&mut self) {
        self.live.clear();
        self.lines = 0;
    }

    /// What to write for `job` as it is now; empty when nothing changed.
    pub(super) fn draw(&mut self, job: &Value, terminal: Terminal, now: Instant) -> String {
        let pen = Pen {
            width: WIDTH.min(terminal.columns.saturating_sub(1)).max(24),
            color: terminal.color,
        };
        let status = job["status"].as_str().unwrap_or("queued");
        let ended = matches!(status, "succeeded" | "failed" | "cancelled");
        let mut kept = String::new();
        if !self.titled {
            self.titled = true;
            let title = job["summary"].as_str().unwrap_or("job");
            kept = format!("\n  {}\n\n", pen.paint(BOLD, &cut(title, pen.width - 2)));
        }
        let steps = [&job["meter"]["steps"], &job["steps"]]
            .into_iter()
            .find_map(|s| s.as_array().filter(|s| !s.is_empty()));
        for step in steps.into_iter().flatten() {
            let id = step["id"].as_str().unwrap_or_default();
            let failed = match step["state"].as_str() {
                Some("done" | "succeeded") => false,
                Some("failed") => true,
                _ => continue,
            };
            if self.settled.iter().any(|s| s == id) {
                continue;
            }
            self.settled.push(id.to_owned());
            let timed = self.running.take_if(|r| r.id == id);
            let time = timed.as_ref().and_then(|r| r.since);
            let bytes = timed.and_then(|r| r.bytes).filter(|_| !failed);
            let right = format!(
                "{}{:>9}",
                bytes.map(size).unwrap_or_default(),
                time.map(|t| duration((now - t).as_secs()))
                    .unwrap_or_default()
            );
            let (mark, color) = if failed { ("✗", RED) } else { ("✓", GREEN) };
            let name = step["title"].as_str().unwrap_or_else(|| label(id));
            kept.push_str(&pen.row(mark, color, name, "", right.trim_end()));
        }
        let live = if ended {
            self.end(job, status, &pen, now)
        } else {
            self.now(job, steps, &pen, now)
        };
        if kept.is_empty() && live == self.live {
            return String::new();
        }
        let back = match self.lines {
            0 => String::new(),
            n => format!("\x1b[{n}A\r\x1b[J"),
        };
        self.lines = live.matches('\n').count();
        let out = format!("{back}{kept}{live}");
        self.live = live;
        out
    }

    /// The running step: its name and time, its share, its figures.
    fn now(&mut self, job: &Value, steps: Option<&Vec<Value>>, pen: &Pen, now: Instant) -> String {
        let meter = &job["meter"];
        let step = steps.and_then(|s| s.iter().find(|s| s["state"] == "running"));
        let phase = meter["phase"].as_str();
        let Some(id) = step.and_then(|s| s["id"].as_str()).or(phase) else {
            return pen.row("○", DIM, "Waiting to start", "", "");
        };
        if self.running.as_ref().is_none_or(|r| r.id != id) {
            // The first step seen began with the job; a later one began just now.
            let first = self.running.is_none() && self.settled.is_empty();
            self.running = Some(Running {
                id: id.to_owned(),
                since: if first { self.began } else { Some(now) },
                bytes: None,
            });
        }
        let running = self.running.as_mut().expect("set above");
        running.bytes = meter["bytesTotal"].as_u64().or(running.bytes);
        let time = running
            .since
            .map(|t| duration((now - t).as_secs()))
            .unwrap_or_default();
        let name = step
            .and_then(|s| s["title"].as_str())
            .unwrap_or_else(|| label(id));
        // Inside a step of the plan the work may name a finer activity.
        let about: Vec<&str> = phase
            .filter(|p| *p != id)
            .map(label)
            .into_iter()
            .chain(meter["item"].as_str())
            .collect();
        let mut out = pen.row("●", CYAN, name, &about.join(" · "), &time);
        if let Some(percent) = percent(job) {
            out.push_str(&pen.bar(percent));
        }
        let figures: Vec<String> = units(meter).into_iter().chain(moved(meter)).collect();
        if !figures.is_empty() {
            let line = cut(&figures.join("  ·  "), pen.width - INDENT);
            out.push_str(&format!("{:INDENT$}{}\n", "", pen.paint(DIM, &line)));
        }
        out
    }

    /// The last line: how the job ended, and after how long.
    fn end(&self, job: &Value, status: &str, pen: &Pen, now: Instant) -> String {
        let took = self
            .began
            .map(|t| format!(" in {}", duration((now - t).as_secs())))
            .unwrap_or_default();
        let (mark, color, words) = match status {
            "succeeded" => ("✓", GREEN, format!("Done{took}")),
            "cancelled" => ("■", YELLOW, "Stopped".to_owned()),
            _ => {
                let why = job["error"].as_str().unwrap_or("the job failed");
                ("✗", RED, format!("Failed: {}", plain(why)))
            }
        };
        format!(
            "\n  {}  {}\n\n",
            pen.paint(color, mark),
            pen.paint(BOLD, &words)
        )
    }
}

struct Pen {
    width: usize,
    color: bool,
}

impl Pen {
    fn paint(&self, code: &str, text: &str) -> String {
        if self.color && !text.is_empty() {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }

    /// `  ✓  name  about          right`, with `right` ending at the edge.
    fn row(&self, mark: &str, color: &str, name: &str, about: &str, right: &str) -> String {
        let room = self.width - INDENT;
        let end = if right.is_empty() {
            0
        } else {
            right.chars().count() + 2
        };
        let name = cut(name, room.saturating_sub(end));
        let mut left = room.saturating_sub(end + name.chars().count());
        // A name cut to a few letters says nothing.
        let about = if left > 8 {
            cut(about, left - 2)
        } else {
            String::new()
        };
        let mut line = format!("  {}  {name}", self.paint(color, mark));
        if !about.is_empty() {
            line.push_str(&format!("  {}", self.paint(DIM, &about)));
            left -= about.chars().count() + 2;
        }
        if !right.is_empty() {
            line.push_str(&" ".repeat(left + 2));
            line.push_str(&self.paint(DIM, right));
        }
        line.push('\n');
        line
    }

    /// The share of the step, its figure ending at the edge.
    fn bar(&self, percent: u64) -> String {
        let cells = self.width - INDENT - 6;
        let full = cells * usize::try_from(percent.min(100)).unwrap_or(100) / 100;
        format!(
            "{:INDENT$}{}{}{:>6}\n",
            "",
            self.paint(CYAN, &"━".repeat(full)),
            self.paint(DIM, &"─".repeat(cells - full)),
            format!("{percent}%")
        )
    }
}

/// A name or a reason may hold what a file name may hold: nothing of it steers the terminal.
fn plain(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

fn cut(text: &str, chars: usize) -> String {
    let text = plain(text);
    if text.chars().count() <= chars {
        return text;
    }
    let mut short: String = text.chars().take(chars.saturating_sub(1)).collect();
    short.push('…');
    short
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    const PLAIN: Terminal = Terminal {
        columns: 120,
        color: false,
    };

    fn fetch(states: [&str; 3], mut meter: Value) -> Value {
        meter["steps"] = json!([
            { "id": "copying", "state": states[0] },
            { "id": "home", "state": states[1] },
            { "id": "check-archive", "state": states[2] },
        ]);
        json!({ "summary": "Fetch an account archive", "status": "running", "meter": meter })
    }

    #[test]
    fn a_finished_step_stays_and_only_the_running_one_is_redrawn() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let mut view = View::new(Some(start));
        let copying = fetch(
            ["running", "pending", "pending"],
            json!({ "phase": "copying", "item": "alice", "percent": 50, "bytes": 1_048_576,
                    "bytesTotal": 2_097_152, "rate": 1_048_576, "etaSeconds": 1 }),
        );
        let first = view.draw(&copying, PLAIN, at(1));
        assert_eq!(
            first,
            format!(
                "\n  Fetch an account archive\n\n  ●  Copying to this server  alice{}1s\n     {}{}   50%\n     1.0 MiB of 2.0 MiB  ·  1.0 MiB/s  ·  1s left\n",
                " ".repeat(32),
                "━".repeat(28),
                "─".repeat(29),
            )
        );
        for line in first.lines().skip(3).take(2) {
            assert_eq!(line.chars().count(), WIDTH, "{line}");
        }
        assert_eq!(view.draw(&copying, PLAIN, at(1)), "");
        let home = fetch(
            ["done", "running", "pending"],
            json!({ "phase": "home", "item": "alice", "bytes": 512 }),
        );
        let next = view.draw(&home, PLAIN, at(4));
        assert!(
            next.starts_with("\x1b[3A\r\x1b[J  ✓  Copying to this server"),
            "{next}"
        );
        assert!(next.contains("2.0 MiB       4s\n  ●  Copying the home folder  alice"));
        assert!(next.ends_with("0s\n     512 B\n"), "{next}");
        let mut done = fetch(["done", "done", "done"], json!({}));
        done["status"] = json!("succeeded");
        let last = view.draw(&done, PLAIN, at(75));
        assert!(last.contains("  ✓  Copying the home folder"));
        assert!(!last.contains("Copying to this server"));
        assert!(last.ends_with("\n\n  ✓  Done in 1m 15s\n\n"), "{last}");
    }

    #[test]
    fn a_watched_job_claims_no_time_it_did_not_see() {
        let mut view = View::new(None);
        let job = fetch(["done", "running", "pending"], json!({ "phase": "home" }));
        let out = view.draw(&job, PLAIN, Instant::now());
        assert!(out.contains("  ✓  Copying to this server\n"), "{out}");
        let mut failed = fetch(["done", "failed", "skipped"], json!({}));
        failed["status"] = json!("failed");
        failed["error"] = json!("Disk quota\u{1b}[2J exceeded");
        let out = view.draw(&failed, PLAIN, Instant::now());
        assert!(out.contains("  ✗  Copying the home folder"), "{out}");
        assert!(
            out.ends_with("  ✗  Failed: Disk quota?[2J exceeded\n\n"),
            "{out}"
        );
    }

    #[test]
    fn a_narrow_terminal_never_wraps_a_redrawn_line() {
        let job = fetch(
            ["pending", "pending", "running"],
            json!({ "phase": "check-archive", "item": "a".repeat(200), "percent": 7,
                    "done": 7, "total": 100, "unit": "files", "bytes": 5_000_000_000_u64,
                    "bytesTotal": 9_000_000_000_u64, "rate": 99_000_000, "etaSeconds": 4000 }),
        );
        for columns in [10, 32, 40, 80, 300] {
            let terminal = Terminal {
                columns,
                color: false,
            };
            let out = View::new(None).draw(&job, terminal, Instant::now());
            let limit = WIDTH.min(columns.max(25) - 1);
            assert!(
                out.lines().all(|l| l.chars().count() <= limit),
                "{columns}: {out}"
            );
        }
    }

    #[test]
    fn color_adds_nothing_but_color() {
        let job = fetch(
            ["done", "running", "pending"],
            json!({ "phase": "home", "percent": 40, "bytes": 512 }),
        );
        let now = Instant::now();
        let color = Terminal {
            columns: 80,
            color: true,
        };
        let mut painted = View::new(None).draw(&job, color, now);
        for code in [BOLD, DIM, RED, GREEN, YELLOW, CYAN, "0"] {
            painted = painted.replace(&format!("\x1b[{code}m"), "");
        }
        assert_eq!(painted, View::new(None).draw(&job, PLAIN, now));
    }

    #[test]
    fn steps_have_the_words_the_panel_uses() {
        let file = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../apps/ui/src/lib/locales/en.json"
        );
        let catalogue: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        let ours: serde_json::Map<String, Value> = LABELS
            .iter()
            .map(|(id, words)| ((*id).to_owned(), json!(words)))
            .collect();
        assert_eq!(Value::Object(ours), catalogue["progress"]["phase"]);
    }
}
