//! The progress of a followed job on a terminal. A finished step keeps one line with its size and
//! time; only the running step is redrawn: its name, its share as a bar, its figures and the file
//! it works on, above the steps still to come. Times and percentages end at one edge, so nothing
//! moves sideways while the numbers change.

use super::{duration, moved, percent, size, units};
use crate::Terminal;
use serde_json::Value;
use std::time::Duration;
use tokio::time::Instant;

/// The names of the steps, as the panel shows them (`progress.phase` of its English catalogue).
const LABELS: &[(&str, &str)] = &[
    ("waiting", "Waiting for the running backup"),
    ("accounts", "Backing up accounts"),
    ("control", "Panel settings snapshot"),
    ("retention", "Removing expired remote archives"),
    ("upload", "Sending to destinations"),
    ("databases", "Databases"),
    ("database-copy", "Copying the database"),
    ("database-load", "Loading the database"),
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
    ("finishing", "Finishing and checking the sites"),
    ("cleanup", "Moving the cleared items to the trash"),
    ("names", "Checking the names point here"),
    (
        "order",
        "Ordering and validating with the certificate authority",
    ),
    ("install", "Installing the certificate"),
    ("reload", "Reloading the web server"),
    ("release", "Checking the signed release"),
    ("apply", "Writing the application files"),
    ("removal", "Deleting files"),
    ("retire", "Removing databases and system users"),
    ("fetch", "Fetching from the destination"),
    ("checksum", "Proving the archive"),
    ("copy", "Copying"),
    ("settings", "Settings"),
    ("software", "Software"),
    ("messages", "Bringing the messages"),
    ("nameSearch", "Finding what holds the name"),
    ("nameClose", "Closing the sites"),
    ("nameIdentity", "Renaming the system user"),
    ("nameHome", "Moving the home"),
    ("nameFolders", "Moving the other folders"),
    ("nameDatabases", "Renaming the databases"),
    ("nameFiles", "Rewriting the settings files"),
    ("nameState", "Saving the new name"),
    ("nameSignIn", "Changing the sign-in"),
    ("nameOpen", "Opening the sites"),
    ("nameVerify", "Checking the account"),
    ("nameReturn", "Returning to the old name"),
    ("updating", "Updating WordPress"),
    ("site-check", "Checking that the site loads"),
    ("app-download", "Downloading the application"),
    ("app-setup", "Setting up the application"),
    ("site-files", "Copying the files"),
    ("site-settings", "Changing the address in the settings"),
];
/// The widest a line gets: the eye follows it from the name to its time.
const WIDTH: usize = 68;
/// What stands before the text of every line: `  ✓  `.
const INDENT: usize = 5;

/// A copy that brought nothing new for this long is said to stand still.
const QUIET: Duration = Duration::from_secs(10);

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
    /// The bytes moved when they last changed, and when that was.
    moved: (Option<u64>, Instant),
}

pub(super) struct View {
    began: Option<Instant>,
    titled: bool,
    /// The steps whose line stays.
    settled: Vec<String>,
    running: Option<Running>,
    /// The account or database a path belongs to: what the job named before the path.
    subject: Option<String>,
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
            subject: None,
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
            columns: terminal.columns,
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
            return pen.row("○", DIM, "Waiting to start", "", "") + &pen.coming(steps);
        };
        if self.running.as_ref().is_none_or(|r| r.id != id) {
            // The first step seen began with the job; a later one began just now.
            let first = self.running.is_none() && self.settled.is_empty();
            self.running = Some(Running {
                id: id.to_owned(),
                since: if first { self.began } else { Some(now) },
                bytes: None,
                moved: (None, now),
            });
        }
        let item = meter["item"].as_str();
        let path = item.filter(|i| i.contains('/'));
        if path.is_none() {
            self.subject = item.map(str::to_owned);
        }
        let running = self.running.as_mut().expect("set above");
        let bytes = meter["bytes"].as_u64();
        if running.moved.0 != bytes {
            running.moved = (bytes, now);
        }
        let quiet = Some(now - running.moved.1).filter(|q| bytes.is_some() && *q >= QUIET);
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
            .chain(self.subject.as_deref())
            .collect();
        let mut out = pen.row("●", CYAN, name, &about.join(" · "), &time);
        if let Some(percent) = percent(job) {
            out.push_str(&pen.bar(percent));
        }
        // The rate and the time left were measured while the bytes still came.
        let shown = if quiet.is_some() { 1 } else { usize::MAX };
        let width = pen.width - INDENT;
        // Figures and a path take the whole terminal; what does not fit goes on the next line.
        let room = pen.columns.saturating_sub(INDENT + 1).max(width);
        let mut figures: Vec<String> = Vec::new();
        for figure in moved(meter).into_iter().take(shown).chain(units(meter)) {
            match figures.last_mut() {
                Some(line) if line.chars().count() + 5 + figure.chars().count() <= room => {
                    *line += &format!("  ·  {figure}");
                }
                _ => figures.push(cut(&figure, room)),
            }
        }
        for line in figures {
            out.push_str(&pen.line(DIM, &line));
        }
        if let Some(path) = path {
            out.push_str(&pen.line(DIM, &cut_path(path, room)));
        }
        if job["cancelRequested"] == true {
            let words = "Stopping at the next safe point";
            out.push_str(&pen.line(YELLOW, &cut(words, width)));
        } else if let Some(quiet) = quiet {
            let words = format!("No new data for {}", duration(quiet.as_secs()));
            out.push_str(&pen.line(YELLOW, &cut(&words, width)));
        }
        out + &pen.coming(steps)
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
        // How much was done, where the job counted it.
        let count = units(&job["meter"]).filter(|_| status == "succeeded");
        let count = count.map_or(String::new(), |c| pen.paint(DIM, &format!("  ·  {c}")));
        format!(
            "\n  {}  {}{count}\n\n",
            pen.paint(color, mark),
            pen.paint(BOLD, &words)
        )
    }
}

struct Pen {
    width: usize,
    columns: usize,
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

    /// A line under the running step.
    fn line(&self, color: &str, text: &str) -> String {
        format!("{:INDENT$}{}\n", "", self.paint(color, text))
    }

    /// The steps that wait for their turn.
    fn coming(&self, steps: Option<&Vec<Value>>) -> String {
        let waiting = steps.into_iter().flatten();
        waiting
            .filter(|s| s["state"] == "pending")
            .map(|s| {
                let name = s["title"]
                    .as_str()
                    .unwrap_or_else(|| label(s["id"].as_str().unwrap_or_default()));
                let line = format!("○  {}", cut(name, self.width - INDENT));
                format!("  {}\n", self.paint(DIM, &line))
            })
            .collect()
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
pub(crate) fn plain(text: &str) -> String {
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

/// A path too long for its line loses its middle: where it lies and its name both stay.
fn cut_path(path: &str, chars: usize) -> String {
    let path = plain(path);
    let long = path.chars().count();
    if long <= chars {
        return path;
    }
    let head = chars / 3;
    let tail = chars.saturating_sub(head + 1);
    path.chars()
        .take(head)
        .chain(['…'])
        .chain(path.chars().skip(long - tail))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
                "\n  Fetch an account archive\n\n  ●  Copying to this server  alice{}1s\n     {}{}   50%\n     1.0 MiB of 2.0 MiB  ·  1.0 MiB/s  ·  1s left\n  ○  Copying the home folder\n  ○  Checking the archive\n",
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
            next.starts_with("\x1b[5A\r\x1b[J  ✓  Copying to this server"),
            "{next}"
        );
        assert!(next.contains("2.0 MiB       4s\n  ●  Copying the home folder  alice"));
        assert!(
            next.ends_with("0s\n     512 B\n  ○  Checking the archive\n"),
            "{next}"
        );
        let mut done = fetch(
            ["done", "done", "done"],
            json!({ "done": 12_480, "unit": "files" }),
        );
        done["status"] = json!("succeeded");
        let last = view.draw(&done, PLAIN, at(75));
        assert!(last.contains("  ✓  Copying the home folder"));
        assert!(!last.contains("Copying to this server"));
        assert!(
            last.ends_with("\n\n  ✓  Done in 1m 15s  ·  12,480 files\n\n"),
            "{last}"
        );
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
            let limit = columns.max(25) - 1;
            assert!(
                out.lines().all(|l| l.chars().count() <= limit),
                "{columns}: {out}"
            );
            // Nothing measured is left out, on however many lines.
            for figure in ["94.4 MiB/s", "1h 6m left", "7 of 100 files"] {
                assert!(out.contains(figure), "{columns}: {out}");
            }
        }
    }

    #[test]
    fn the_file_on_its_way_has_its_own_line_and_a_still_copy_is_told() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let mut view = View::new(Some(start));
        let states = ["done", "running", "pending"];
        let account = json!({ "phase": "home", "item": "alice" });
        view.draw(&fetch(states, account), PLAIN, at(0));
        let mut job = fetch(
            states,
            json!({ "phase": "home", "item": "alice/public_html/img/a.jpg", "bytes": 512,
                    "rate": 512, "done": 1200, "unit": "files" }),
        );
        let out = view.draw(&job, PLAIN, at(2));
        assert!(
            out.contains("  ●  Copying the home folder  alice "),
            "{out}"
        );
        assert!(
            out.ends_with(
                "     512 B  ·  512 B/s  ·  1,200 files\n     alice/public_html/img/a.jpg\n  ○  Checking the archive\n"
            ),
            "{out}"
        );
        let out = view.draw(&job, PLAIN, at(14));
        assert!(
            out.contains("     512 B  ·  1,200 files\n     alice/public_html/img/a.jpg\n     No new data for 12s\n"),
            "{out}"
        );
        job["cancelRequested"] = json!(true);
        let out = view.draw(&job, PLAIN, at(15));
        assert!(
            out.contains("a.jpg\n     Stopping at the next safe point\n  ○"),
            "{out}"
        );
        assert_eq!(
            cut_path("alice/public_html/img/a.jpg", 16),
            "alice…/img/a.jpg"
        );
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
