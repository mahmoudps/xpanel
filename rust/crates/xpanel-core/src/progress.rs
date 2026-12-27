//! The progress of a long job (a backup, a restore, a transfer): its planned steps, the phase and
//! item it works on now, how many items and bytes are done of how many, and the measured rate.
//!
//! Every figure is measured where the work happens. A total nobody knows stays `None`, so a reader
//! shows an indeterminate state with what is known instead of a guessed percentage; an ETA is given
//! only for bytes with a known total and a measured rate.

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

/// The longest `item` kept: a path or a name, shown isolated.
pub const MAX_ITEM_CHARS: usize = 256;
/// The rate is the bytes moved over about this window.
const RATE_WINDOW_MS: i128 = 10_000;
/// A rate needs at least this much time between its first sample and now.
const RATE_MIN_SPAN_MS: i128 = 1_000;
/// Samples closer together than this are one sample, so a fast copy keeps a short window.
const SAMPLE_SPACING_MS: i128 = 250;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StepState {
    Pending,
    Running,
    Done,
    Failed,
    Skipped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressStep {
    /// A stable step name (`databases`, `archive`, `store`); readers translate it.
    pub id: String,
    pub state: StepState,
    /// When a step that ran was done or failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
}

impl ProgressStep {
    fn end(&mut self, state: StepState, now: OffsetDateTime) {
        self.state = state;
        self.finished_at = Some(iso(now.replace_nanosecond(0).unwrap_or(now)));
    }
}

/// How a job ended, for its last progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Succeeded,
    Failed,
    Cancelled,
}

/// A measure not taken is left out, never sent as `null`: readers test for its presence.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    /// The planned steps in order; empty when the job has no fixed plan.
    pub steps: Vec<ProgressStep>,
    /// What the job does now: a step of the plan or a finer activity inside one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    /// The thing worked on now: an account, a database, a file. A technical value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
    /// Items done of `total`, counted in `unit` (`accounts`, `databases`, `files`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    /// Bytes the current phase has moved, of `bytes_total` when that is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_total: Option<u64>,
    /// Bytes per second over the last seconds of the current phase.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate: Option<u64>,
    /// The share of the bytes that a step of the plan moves itself. Else items done of `total` when
    /// it is known, then bytes of `bytes_total`; `None` is unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<u8>,
    /// Seconds left for the bytes of the current phase, at the measured rate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eta_seconds: Option<u64>,
    pub started_at: String,
    pub updated_at: String,
}

impl Progress {
    /// Whether this progress has a measured share; otherwise readers show an indeterminate state.
    pub fn determinate(&self) -> bool {
        self.percent.is_some()
    }
}

/// Keeps one job's [`Progress`] current. Time comes from the caller, so the rules are testable.
#[derive(Debug, Clone)]
pub struct Tracker {
    progress: Progress,
    /// `(milliseconds, bytes)` of the current phase, oldest first, over the rate window.
    samples: VecDeque<(i128, u64)>,
    dirty: bool,
}

fn iso(now: OffsetDateTime) -> String {
    now.format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_owned())
}

fn millis(now: OffsetDateTime) -> i128 {
    now.unix_timestamp_nanos() / 1_000_000
}

fn share(done: u64, total: u64) -> u8 {
    u8::try_from((u128::from(done.min(total)) * 100) / u128::from(total)).unwrap_or(100)
}

impl Tracker {
    pub fn new(steps: &[&str], now: OffsetDateTime) -> Self {
        let at = iso(now);
        Self {
            progress: Progress {
                steps: steps
                    .iter()
                    .map(|id| ProgressStep {
                        id: (*id).to_owned(),
                        state: StepState::Pending,
                        finished_at: None,
                    })
                    .collect(),
                started_at: at.clone(),
                updated_at: at,
                ..Progress::default()
            },
            samples: VecDeque::new(),
            dirty: true,
        }
    }

    /// Goes on with a progress saved earlier. Its rate starts again with the next byte count.
    pub fn resume(progress: Progress) -> Self {
        Self {
            progress,
            samples: VecDeque::new(),
            dirty: false,
        }
    }

    pub fn progress(&self) -> &Progress {
        &self.progress
    }

    /// Enters `phase`. A phase of the plan ends the running step and starts its own. The bytes,
    /// rate and ETA belong to one phase and start again; so does a share of items with a new step.
    pub fn phase(&mut self, phase: &str, now: OffsetDateTime) {
        if self.progress.phase.as_deref() == Some(phase) {
            return;
        }
        if let Some(index) = self.progress.steps.iter().position(|s| s.id == phase) {
            for step in &mut self.progress.steps[..index] {
                match step.state {
                    StepState::Running => step.end(StepState::Done, now),
                    StepState::Pending => step.state = StepState::Skipped,
                    _ => {}
                }
            }
            self.progress.steps[index].state = StepState::Running;
            self.progress.steps[index].finished_at = None;
            // `3 of 3 databases` says nothing about the certificates that come after them.
            if self.progress.total.take().is_some() {
                self.progress.done = None;
                self.progress.unit = None;
            }
        }
        self.progress.phase = Some(phase.to_owned());
        self.progress.bytes = None;
        self.progress.bytes_total = None;
        self.progress.rate = None;
        self.samples.clear();
        self.touch(now);
    }

    /// Ends the running step, for a job that goes on when a step failed: its last progress would
    /// put the failure on the step that ran last.
    pub fn end_step(&mut self, failed: bool, now: OffsetDateTime) {
        for step in &mut self.progress.steps {
            if step.state == StepState::Running {
                let ended = if failed {
                    StepState::Failed
                } else {
                    StepState::Done
                };
                step.end(ended, now);
            }
        }
        self.touch(now);
    }

    pub fn item(&mut self, item: Option<&str>, now: OffsetDateTime) {
        let item = item.map(|s| {
            let long = s.chars().count();
            if long <= MAX_ITEM_CHARS {
                return s.to_owned();
            }
            // A long path keeps its beginning and the name it ends with.
            let half = MAX_ITEM_CHARS / 2;
            let head = s.chars().take(half - 1);
            head.chain(['…'])
                .chain(s.chars().skip(long - half))
                .collect()
        });
        if self.progress.item != item {
            self.progress.item = item;
            self.touch(now);
        }
    }

    /// Items done of `total`; a `total` of `None` keeps the count without a share.
    pub fn units(&mut self, done: u64, total: Option<u64>, unit: &str, now: OffsetDateTime) {
        let unit = Some(unit.to_owned());
        if self.progress.done != Some(done)
            || self.progress.total != total
            || self.progress.unit != unit
        {
            self.progress.done = Some(done);
            self.progress.total = total;
            self.progress.unit = unit;
            self.touch(now);
        }
    }

    /// Bytes the current phase has moved, of `total` when that is known.
    pub fn bytes(&mut self, done: u64, total: Option<u64>, now: OffsetDateTime) {
        let at = millis(now);
        if self.samples.back().is_some_and(|(_, b)| done < *b) {
            // A phase that starts again from zero has a new rate.
            self.samples.clear();
            self.progress.rate = None;
        }
        if self
            .samples
            .back()
            .is_none_or(|(t, _)| at - t >= SAMPLE_SPACING_MS)
        {
            self.samples.push_back((at, done));
        }
        while self.samples.len() > 1
            && self
                .samples
                .get(1)
                .is_some_and(|(t, _)| at - t >= RATE_WINDOW_MS)
        {
            self.samples.pop_front();
        }
        if let Some((t0, b0)) = self.samples.front()
            && at - t0 >= RATE_MIN_SPAN_MS
        {
            self.progress.rate = u64::try_from((i128::from(done - b0) * 1000) / (at - t0)).ok();
        }
        self.progress.bytes = Some(done);
        self.progress.bytes_total = total.filter(|t| *t > 0);
        self.touch(now);
    }

    /// The last progress of a job: the running step ends with the job, steps that never ran are
    /// skipped, and nothing is moving any more.
    pub fn finish(&mut self, outcome: Outcome, now: OffsetDateTime) {
        for step in &mut self.progress.steps {
            match (step.state, outcome) {
                (StepState::Running, Outcome::Succeeded) => step.end(StepState::Done, now),
                (StepState::Running, Outcome::Failed) => step.end(StepState::Failed, now),
                (StepState::Running | StepState::Pending, _) => step.state = StepState::Skipped,
                _ => {}
            }
        }
        self.progress.rate = None;
        self.samples.clear();
        self.touch(now);
    }

    /// The progress to save when it changed since the last call.
    pub fn take(&mut self) -> Option<Progress> {
        if !self.dirty {
            return None;
        }
        self.dirty = false;
        Some(self.progress.clone())
    }

    fn touch(&mut self, now: OffsetDateTime) {
        let p = &mut self.progress;
        // The bytes of a finer activity inside a step are those of one item only.
        let whole_step = p
            .steps
            .iter()
            .any(|s| s.state == StepState::Running && Some(&s.id) == p.phase.as_ref());
        p.percent = match (p.done, p.total, p.bytes, p.bytes_total) {
            (_, _, Some(bytes), Some(total)) if whole_step => Some(share(bytes, total)),
            (Some(done), Some(total), _, _) if total > 0 => Some(share(done, total)),
            (_, _, Some(bytes), Some(total)) => Some(share(bytes, total)),
            _ => None,
        };
        p.eta_seconds = match (p.bytes, p.bytes_total, p.rate) {
            (Some(bytes), Some(total), Some(rate)) if rate > 0 && total >= bytes => {
                Some((total - bytes).div_ceil(rate))
            }
            _ => None,
        };
        p.updated_at = iso(now);
        self.dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::Duration;

    fn at(seconds: i64) -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(1_800_000_000).unwrap() + Duration::seconds(seconds)
    }

    fn states(t: &Tracker) -> Vec<StepState> {
        t.progress().steps.iter().map(|s| s.state).collect()
    }

    #[test]
    fn a_plan_phase_ends_the_running_step_and_skips_steps_that_never_ran() {
        let mut t = Tracker::new(&["databases", "archive", "store"], at(0));
        t.phase("databases", at(0));
        t.phase("store", at(5));
        use StepState::*;
        assert_eq!(states(&t), [Done, Skipped, Running]);
        // A finer activity keeps the plan as it is.
        t.phase("upload", at(6));
        assert_eq!(states(&t), [Done, Skipped, Running]);
        assert_eq!(t.progress().phase.as_deref(), Some("upload"));
        t.finish(Outcome::Succeeded, at(7));
        assert_eq!(states(&t), [Done, Skipped, Done]);
        // Each step that ran keeps the time it ended.
        let ended: Vec<_> = t.progress().steps.iter().map(|s| &s.finished_at).collect();
        assert_eq!(ended, [&Some(iso(at(5))), &None, &Some(iso(at(7)))]);
    }

    #[test]
    fn a_share_of_items_ends_with_its_step_and_a_plain_count_stays() {
        let mut t = Tracker::new(&["databases", "files", "verify"], at(0));
        t.phase("databases", at(0));
        t.units(3, Some(3), "databases", at(1));
        t.phase("dump", at(1));
        assert_eq!(t.progress().percent, Some(100));
        t.phase("files", at(2));
        let p = t.progress();
        assert_eq!((p.done, p.total, p.percent), (None, None, None));
        assert_eq!(p.unit, None);
        t.units(9, None, "files", at(3));
        t.phase("verify", at(4));
        assert_eq!(t.progress().done, Some(9));
    }

    #[test]
    fn the_bytes_of_a_step_lead_its_items_and_those_inside_one_item_do_not() {
        let mut t = Tracker::new(&["databases"], at(0));
        t.phase("databases", at(0));
        t.units(1, Some(3), "databases", at(1));
        t.bytes(80, Some(100), at(1));
        let p = t.progress();
        assert_eq!((p.done, p.total, p.percent), (Some(1), Some(3), Some(80)));
        t.phase("dump", at(2));
        t.bytes(80, Some(100), at(2));
        assert_eq!(t.progress().percent, Some(33));
    }

    #[test]
    fn a_failure_marks_the_running_step_and_skips_the_rest() {
        let mut t = Tracker::new(&["recovery", "files", "verify"], at(0));
        t.phase("files", at(1));
        t.finish(Outcome::Failed, at(2));
        use StepState::*;
        assert_eq!(states(&t), [Skipped, Failed, Skipped]);
        let mut c = Tracker::new(&["a", "b"], at(0));
        c.phase("a", at(1));
        c.finish(Outcome::Cancelled, at(2));
        assert_eq!(states(&c), [Skipped, Skipped]);
    }

    #[test]
    fn a_step_that_failed_stays_so_while_the_job_goes_on() {
        let mut t = Tracker::new(&["accounts", "control", "retention"], at(0));
        t.phase("accounts", at(1));
        t.end_step(true, at(2));
        t.phase("control", at(3));
        use StepState::*;
        assert_eq!(states(&t), [Failed, Running, Pending]);
        t.end_step(false, at(4));
        t.finish(Outcome::Failed, at(5));
        assert_eq!(states(&t), [Failed, Done, Skipped]);
    }

    #[test]
    fn a_long_path_keeps_its_beginning_and_its_name() {
        let mut t = Tracker::new(&[], at(0));
        let path = format!("alice/{}/photo.jpg", "é".repeat(400));
        t.item(Some(&path), at(0));
        let kept = t.progress().item.clone().unwrap();
        assert_eq!(kept.chars().count(), MAX_ITEM_CHARS);
        assert!(kept.starts_with("alice/") && kept.ends_with("é/photo.jpg"));
        t.item(Some("alice/photo.jpg"), at(1));
        assert_eq!(t.progress().item.as_deref(), Some("alice/photo.jpg"));
    }

    #[test]
    fn an_unknown_total_has_no_percent_and_no_eta() {
        let mut t = Tracker::new(&["archive"], at(0));
        t.phase("archive", at(0));
        t.bytes(10 << 20, None, at(0));
        t.bytes(30 << 20, None, at(2));
        let p = t.progress();
        assert_eq!(p.percent, None);
        assert_eq!(p.eta_seconds, None);
        assert_eq!(p.rate, Some(10 << 20));
        assert!(!p.determinate());
    }

    #[test]
    fn known_bytes_give_a_percent_and_an_eta_from_the_measured_rate() {
        let mut t = Tracker::new(&["store"], at(0));
        t.phase("store", at(0));
        t.bytes(0, Some(100), at(0));
        assert_eq!(t.progress().percent, Some(0));
        // No rate yet: one sample is not a measurement.
        assert_eq!(t.progress().eta_seconds, None);
        t.bytes(40, Some(100), at(4));
        let p = t.progress();
        assert_eq!(
            (p.percent, p.rate, p.eta_seconds),
            (Some(40), Some(10), Some(6))
        );
    }

    #[test]
    fn items_counted_against_a_total_lead_the_percent() {
        let mut t = Tracker::new(&[], at(0));
        t.units(3, Some(10), "accounts", at(1));
        t.phase("archive", at(1));
        t.bytes(50, Some(100), at(1));
        assert_eq!(t.progress().percent, Some(30));
        t.units(4, None, "databases", at(2));
        // Without a total the bytes of the phase are the measure.
        assert_eq!(t.progress().percent, Some(50));
    }

    #[test]
    fn a_new_phase_starts_its_bytes_and_rate_again() {
        let mut t = Tracker::new(&[], at(0));
        t.phase("archive", at(0));
        t.bytes(0, None, at(0));
        t.bytes(100, None, at(2));
        t.phase("store", at(3));
        let p = t.progress();
        assert_eq!((p.bytes, p.bytes_total, p.percent), (None, None, None));
        t.bytes(10, Some(100), at(3));
        // One sample of the new phase: the earlier rate is no measure of it.
        assert_eq!((t.progress().rate, t.progress().eta_seconds), (None, None));
        t.bytes(5, Some(100), at(4));
        assert_eq!(t.progress().bytes, Some(5));
    }

    #[test]
    fn the_rate_follows_the_last_seconds() {
        let mut t = Tracker::new(&[], at(0));
        t.phase("copy", at(0));
        for s in 0..=20 {
            // 1 byte per second for 10 s, then 100 bytes per second.
            let b = if s <= 10 { s } else { 10 + (s - 10) * 100 };
            t.bytes(u64::try_from(b).unwrap(), None, at(s));
        }
        assert_eq!(t.progress().rate, Some(100));
    }

    #[test]
    fn take_reports_each_change_once() {
        let mut t = Tracker::new(&["a"], at(0));
        assert!(t.take().is_some());
        assert!(t.take().is_none());
        t.bytes(5, None, at(1));
        assert_eq!(t.take().and_then(|p| p.bytes), Some(5));
        t.item(Some("alice"), at(2));
        assert!(t.take().is_some());
        t.item(Some("alice"), at(3));
        assert!(t.take().is_none());
    }

    #[test]
    fn a_fast_writer_keeps_a_short_sample_window() {
        let mut t = Tracker::new(&[], at(0));
        t.phase("copy", at(0));
        let start = at(0);
        for ms in 0..20_000i64 {
            t.bytes(
                u64::try_from(ms).unwrap() * 1000,
                None,
                start + Duration::milliseconds(ms),
            );
        }
        assert!(t.samples.len() <= 41, "{} samples", t.samples.len());
        assert_eq!(t.progress().rate, Some(1_000_000));
    }

    #[test]
    fn a_long_item_is_cut_and_the_wire_names_are_camel_case() {
        let mut t = Tracker::new(&["files"], at(0));
        t.item(Some(&"x".repeat(MAX_ITEM_CHARS + 10)), at(0));
        assert_eq!(
            t.progress()
                .item
                .as_deref()
                .map(|item| item.chars().count()),
            Some(MAX_ITEM_CHARS)
        );
        t.phase("files", at(0));
        t.bytes(1, Some(2), at(0));
        let wire = serde_json::to_value(t.progress()).unwrap();
        assert_eq!(
            wire["steps"][0],
            serde_json::json!({"id":"files","state":"running"})
        );
        assert_eq!(wire["bytesTotal"], 2);
        assert_eq!(wire["startedAt"], "2027-01-15T08:00:00Z");
        // A measure not taken yet is left out, and the wire reads back as it was.
        for unmeasured in ["rate", "etaSeconds", "done", "total", "unit"] {
            assert!(wire.get(unmeasured).is_none(), "{unmeasured}: {wire}");
        }
        let back: Progress = serde_json::from_value(wire).unwrap();
        assert_eq!(&back, t.progress());
    }
}
