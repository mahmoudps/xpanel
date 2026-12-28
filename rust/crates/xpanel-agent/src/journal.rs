//! Reading the journal, one line at a time. What counts lines reads each of them and goes on
//! where its last run stopped (`Journal::window`); a page shows the newest lines and says when
//! older ones were left out (`Journal::newest`). Neither keeps more than a bounded part.
//!
//! A `journalctl` call that limits a `--since` window with `--lines` also passes `--reverse`.
//! Without it, journalctl steps back that many entries through the whole retained journal before
//! it applies `--since`: six minutes of mail cost 870 ms of CPU on a 684 MB journal, and 10 ms
//! read in reverse, for the same lines.

use std::time::Duration;

use time::OffsetDateTime;
use tokio::time::Instant;

use crate::executor::LinuxHostExecutor;

/// What one run may spend on new lines: journald takes in far fewer in the minute between two.
pub const RUN_TIME: Duration = Duration::from_secs(20);
const RUN_LINES: usize = 500_000;
/// The most text one page is made of.
const PAGE_BYTES: usize = 16 * 1024 * 1024;

pub struct Journal<'a> {
    executor: &'a LinuxHostExecutor,
    program: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum End {
    All,
    /// `take` ended the read.
    Stopped,
    /// The exit code, or -1.
    Failed(i32),
}

impl<'a> Journal<'a> {
    pub fn new(executor: &'a LinuxHostExecutor) -> Self {
        let program = vec!["/usr/bin/journalctl".to_owned()];
        Self { executor, program }
    }

    /// A journal whose every read answers with the lines of `file`.
    #[cfg(test)]
    pub fn of_file(executor: &'a LinuxHostExecutor, file: &std::path::Path) -> Self {
        let cat = format!("cat '{}'", file.display());
        let program = ["/bin/sh", "-c", &cat].map(str::to_owned).to_vec();
        Self { executor, program }
    }

    /// Hands each line to `take` as it is printed and keeps none. `take` answers false to end the
    /// read, and the command with it; that line counts as not read.
    pub async fn each(
        &self,
        args: Vec<String>,
        take: &mut (dyn FnMut(&str) -> bool + Send),
    ) -> End {
        let argv = [self.program.clone(), args].concat();
        let ended = tokio::sync::Notify::new();
        let mut open = true;
        let mut line = |text: &str| {
            if open && !take(text) {
                open = false;
                ended.notify_one();
            }
        };
        let done = tokio::select! {
            biased;
            () = ended.notified() => None,
            done = self.executor.run_command_lines_as(&argv, None, &mut line) => Some(done),
        };
        match done {
            _ if !open => End::Stopped,
            Some(Ok(done)) if done.ok => End::All,
            Some(Ok(done)) => End::Failed(done.code),
            _ => End::Failed(-1),
        }
    }

    /// Hands each entry that `matches` name to `line` with the second it was logged in, oldest
    /// first, from `since` up to `until`, both whole seconds. Answers with the second the next run
    /// begins at: `until`, or an earlier one when this run had no time for all of them. `None`:
    /// nothing could be read.
    pub async fn window(
        &self,
        matches: Vec<String>,
        since: OffsetDateTime,
        until: OffsetDateTime,
        line: &mut (dyn FnMut(OffsetDateTime, &str) + Send),
    ) -> Option<OffsetDateTime> {
        self.window_within((RUN_TIME, RUN_LINES), matches, since, until, line)
            .await
    }

    async fn window_within(
        &self,
        (time, most): (Duration, usize),
        matches: Vec<String>,
        since: OffsetDateTime,
        until: OffsetDateTime,
        line: &mut (dyn FnMut(OffsetDateTime, &str) + Send),
    ) -> Option<OffsetDateTime> {
        let mut args = vec![
            format!("--since={}", journal_time(since)),
            format!("--until={}", journal_time(until)),
            "--output=short-iso".to_owned(),
            "--utc".to_owned(),
            "--no-pager".to_owned(),
        ];
        args.extend(matches);
        let deadline = Instant::now() + time;
        let (mut second, mut count) = (since, 0);
        let mut take = |text: &str| {
            // The second and further lines of one entry carry no time.
            let Some(at) = logged_at(text).filter(|at| *at < until) else {
                return true;
            };
            if at > second {
                second = at;
                // Only between two seconds: the next run begins with a whole one.
                if count >= most || Instant::now() >= deadline {
                    return false;
                }
            }
            count += 1;
            line(at, text);
            true
        };
        match self.each(args, &mut take).await {
            End::All => Some(until),
            End::Stopped => Some(second),
            // What was read before the fault is read: the next run goes on behind it.
            End::Failed(_) => (second > since).then(|| second + time::Duration::SECOND),
        }
    }

    /// The newest `lines` lines of what `args` select, oldest first, and whether older ones were
    /// left out; `None` when the journal cannot be read.
    pub async fn newest(&self, mut args: Vec<String>, lines: usize) -> Option<(String, bool)> {
        args.insert(0, "--reverse".to_owned());
        args.insert(1, format!("--lines={lines}"));
        let (mut kept, mut bytes) = (Vec::new(), 0);
        let mut take = |text: &str| {
            bytes += text.len() + 1;
            let fits = bytes <= PAGE_BYTES;
            if fits {
                kept.push(text.to_owned());
            }
            fits
        };
        let end = self.each(args, &mut take).await;
        let cut = end == End::Stopped || kept.len() >= lines;
        kept.reverse();
        (!matches!(end, End::Failed(_))).then(|| (kept.join("\n"), cut))
    }
}

/// systemd.time(7): "YYYY-MM-DD HH:MM:SS UTC" is an absolute time.
pub fn journal_time(at: OffsetDateTime) -> String {
    let iso = xpanel_state::format_iso_utc(at);
    format!("{} {} UTC", &iso[..10], &iso[11..19])
}

/// The time a line of `--output=short-iso` begins with.
pub fn logged_at(line: &str) -> Option<OffsetDateTime> {
    let at = line.split(' ').next()?;
    OffsetDateTime::parse(at, &time::format_description::well_known::Rfc3339)
        .or_else(|_| {
            OffsetDateTime::parse(
                at,
                time::macros::format_description!(
                    "[year]-[month]-[day]T[hour]:[minute]:[second][offset_hour sign:mandatory][offset_minute]"
                ),
            )
        })
        .ok()
}

/// The journalctl matches of Postfix's lines, by fields journald sets itself: the unit of its
/// daemons, which Debian runs as an instance, and the user of its daemons and queue tools. A
/// program chooses the identifier and the facility of the lines it writes.
pub fn postfix_matches() -> Vec<String> {
    let mut matches = POSTFIX_UNITS.map(|u| format!("_SYSTEMD_UNIT={u}")).to_vec();
    if let Ok(Some(user)) = nix::unistd::User::from_name("postfix") {
        matches.extend(["+".to_owned(), format!("_UID={}", user.uid)]);
    }
    matches
}

const POSTFIX_UNITS: [&str; 2] = ["postfix.service", "postfix@-.service"];

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    const TEN: OffsetDateTime = datetime!(2026-12-16 10:00 UTC);

    /// Three megabytes: a hundred seconds with 300 lines each.
    fn long_journal(dir: &crate::test_dir::TestDir) -> std::path::PathBuf {
        let file = dir.join("journal");
        let text: String = (0..30_000)
            .map(|n| {
                let (minute, second) = (n / 300 / 60, n / 300 % 60);
                let pad = "x".repeat(50);
                format!("2026-12-16T10:{minute:02}:{second:02}+0000 mx app[1]: line {n} {pad}\n")
            })
            .collect();
        assert!(text.len() > crate::executor::DEFAULT_MAX_OUTPUT_BYTES);
        std::fs::write(&file, text).unwrap();
        file
    }

    #[tokio::test]
    async fn runs_that_stop_early_read_each_line_of_the_window_once() {
        let dir = crate::test_dir::TestDir::new("xpanel-journal-window");
        let executor = LinuxHostExecutor::default();
        let file = long_journal(&dir);
        let journal = Journal::of_file(&executor, &file);
        let until = TEN + time::Duration::minutes(5);

        let mut read = 0;
        let all = journal
            .window(vec![], TEN, until, &mut |_, _| read += 1)
            .await;
        assert_eq!((all, read), (Some(until), 30_000));

        // The file answers every run with all lines: those before `next` are left out here.
        let (mut next, mut seen, mut runs) = (TEN, Vec::new(), 0);
        while next < until {
            let from = next;
            let mut line = |at: OffsetDateTime, text: &str| {
                if at >= from {
                    seen.push(text.split(' ').nth(4).unwrap().parse::<usize>().unwrap());
                }
            };
            let most = 7_000 + (from - TEN).whole_seconds() as usize * 300;
            let budget = (RUN_TIME, most);
            next = journal
                .window_within(budget, vec![], from, until, &mut line)
                .await
                .unwrap();
            assert!(next > from);
            runs += 1;
        }
        assert_eq!(runs, 5);
        assert!(seen.iter().copied().eq(0..30_000));
    }

    #[tokio::test]
    async fn a_run_without_time_ends_after_one_second_of_lines_and_ends_the_command() {
        let executor = LinuxHostExecutor::default();
        let mut journal = Journal::new(&executor);
        // Lines without an end, a new second with each thousand.
        let endless = "i=0; while :; do s=$((i / 1000)); printf '2026-12-16T10:%02d:%02d+0000 mx app[1]: x\\n' $((s / 60)) $((s % 60)); i=$((i + 1)); done";
        journal.program = ["/bin/sh", "-c", endless].map(str::to_owned).to_vec();
        let until = TEN + time::Duration::minutes(50);
        let mut read = 0;
        let budget = (Duration::ZERO, RUN_LINES);
        let next = journal
            .window_within(budget, vec![], TEN, until, &mut |_, _| read += 1)
            .await;
        assert_eq!((next, read), (Some(TEN + time::Duration::SECOND), 1000));
    }

    #[tokio::test]
    async fn a_run_goes_on_behind_a_fault_of_the_journal() {
        let executor = LinuxHostExecutor::default();
        let mut journal = Journal::new(&executor);
        let until = TEN + time::Duration::minutes(5);
        for (script, next) in [
            ("exit 1", None),
            (
                "echo 2026-12-16T10:00:07+0000 mx app[1]: x; exit 1",
                Some(8),
            ),
        ] {
            journal.program = ["/bin/sh", "-c", script].map(str::to_owned).to_vec();
            let end = journal.window(vec![], TEN, until, &mut |_, _| {}).await;
            assert_eq!(end, next.map(|s| TEN + time::Duration::seconds(s)));
        }
    }

    #[tokio::test]
    async fn a_page_gets_the_newest_lines_in_journal_order() {
        let dir = crate::test_dir::TestDir::new("xpanel-journal-page");
        let executor = LinuxHostExecutor::default();
        let file = dir.join("journal");
        std::fs::write(&file, "c\nb\na\n").unwrap();
        let journal = Journal::of_file(&executor, &file);
        assert_eq!(
            journal.newest(vec![], 5).await,
            Some(("a\nb\nc".to_owned(), false))
        );
        assert!(journal.newest(vec![], 3).await.unwrap().1);

        // More text than one page takes: the oldest part is left out, and said to be.
        let line = "x".repeat(1023) + "\n";
        std::fs::write(&file, line.repeat(17 * 1024)).unwrap();
        let (text, cut) = journal.newest(vec![], 20_000).await.unwrap();
        assert_eq!((text.lines().count(), cut), (16 * 1024, true));
    }

    #[test]
    fn a_line_tells_its_time_in_the_form_of_each_system() {
        for at in ["2026-12-16T10:00:00+0000", "2026-12-16T10:00:00+00:00"] {
            assert_eq!(logged_at(&format!("{at} mx app[1]: x")), Some(TEN));
        }
        assert_eq!(logged_at("-- Boot 0123 --"), None);
        assert_eq!(logged_at("    a further line"), None);
    }
}
