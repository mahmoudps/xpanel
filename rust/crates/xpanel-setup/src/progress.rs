//! How far an install is, read from what `scripts/install.sh` and the package manager print. The
//! share comes from finished stages and handled packages, never from the clock.

use std::time::Duration;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Kind {
    /// The installer's own dry run: every choice is checked and nothing changes.
    Plan,
    Install,
    /// The certificate alone, for a panel that already runs.
    Certificate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RunState {
    Running,
    Succeeded,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum StageId {
    Prepare,
    Packages,
    Programs,
    Services,
    Certificate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum StageState {
    Waiting,
    Running,
    Done,
    Failed,
    Skipped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Packages {
    pub done: u32,
    pub total: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Stage {
    pub id: StageId,
    pub state: StageState,
    pub seconds: Option<u64>,
    #[serde(skip)]
    started: Duration,
}

/// Each stage with its share of the whole: the packages take nearly all of an install.
const STAGES: [(StageId, f64); 5] = [
    (StageId::Prepare, 5.0),
    (StageId::Packages, 80.0),
    (StageId::Programs, 4.0),
    (StageId::Services, 6.0),
    (StageId::Certificate, 5.0),
];

/// The status `scripts/install.sh` ends with when only the certificate is missing.
const CERTIFICATE_MISSING: i32 = 4;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Run {
    pub id: u64,
    pub kind: Kind,
    pub state: RunState,
    pub started_at: u64,
    pub seconds: u64,
    pub percent: f64,
    pub stages: Vec<Stage>,
    pub packages: Option<Packages>,
    pub error: Option<String>,
    pub certificate_missing: bool,
    /// Packages the finished transactions announced, and the steps taken on them so far.
    #[serde(skip)]
    announced: u32,
    #[serde(skip)]
    steps: u32,
    /// The best explanation so far, with how much a line of its kind explains.
    #[serde(skip)]
    reason: Option<(u8, String)>,
}

impl Run {
    pub fn new(id: u64, kind: Kind, certificate: bool, started_at: u64) -> Self {
        let stages = STAGES
            .iter()
            .map(|(id, _)| Stage {
                id: *id,
                state: match (kind, id) {
                    (Kind::Certificate, StageId::Certificate) => StageState::Running,
                    (Kind::Certificate, _) => StageState::Done,
                    (_, StageId::Prepare) => StageState::Running,
                    (_, StageId::Certificate) if !certificate => StageState::Skipped,
                    _ => StageState::Waiting,
                },
                seconds: None,
                started: Duration::ZERO,
            })
            .collect();
        let mut run = Self {
            id,
            kind,
            state: RunState::Running,
            started_at,
            seconds: 0,
            percent: 0.0,
            stages,
            packages: None,
            error: None,
            certificate_missing: false,
            announced: 0,
            steps: 0,
            reason: None,
        };
        run.measure();
        run
    }

    fn enter(&mut self, id: StageId, at: Duration) {
        let Some(next) = self.stages.iter().position(|s| s.id == id) else {
            return;
        };
        for (index, stage) in self.stages.iter_mut().enumerate() {
            if index < next && stage.state == StageState::Running {
                stage.state = StageState::Done;
                stage.seconds = Some(at.saturating_sub(stage.started).as_secs());
            } else if index == next && stage.state == StageState::Waiting {
                stage.state = StageState::Running;
                stage.started = at;
            }
        }
    }

    /// Takes one line of the output, `at` after the start.
    pub fn line(&mut self, text: &str, at: Duration) {
        self.seconds = at.as_secs();
        if let Some(mark) = text.strip_prefix('[').and_then(|t| t.split_once("/6]")) {
            match mark.0 {
                "2" => self.enter(StageId::Packages, at),
                "3" | "4" => self.enter(StageId::Programs, at),
                "5" | "5b" | "6" => self.enter(StageId::Services, at),
                "6b" => self.enter(StageId::Certificate, at),
                _ => {}
            }
        } else if let Some(count) = newly_installed(text) {
            self.announced += count;
        } else if ["Get:", "Unpacking ", "Setting up "]
            .iter()
            .any(|step| text.starts_with(step))
            && self.running(StageId::Packages)
        {
            // apt fetches, unpacks and sets up each package; the list downloads end before its count.
            if self.announced > 0 {
                self.steps += 1;
            }
        } else if let Some((done, total)) = dnf_fetched(text) {
            // dnf counts for itself: a third of a transaction is fetching, the rest installing.
            self.announced = self.announced.max(total);
            self.steps = self.steps.max(done);
        } else if let Some((done, total)) = dnf_step(text) {
            self.announced = self.announced.max(total);
            self.steps = self.steps.max(total + done * 2);
        }
        if let Some(rank) = explains(text)
            && self.reason.as_ref().is_none_or(|(held, _)| rank >= *held)
        {
            let words = text.trim().trim_start_matches("Detail: ").to_owned();
            self.reason = Some((rank, words));
        }
        self.measure();
    }

    fn running(&self, id: StageId) -> bool {
        self.stages
            .iter()
            .any(|s| s.id == id && s.state == StageState::Running)
    }

    fn measure(&mut self) {
        // A first small transaction (a tool the installer needs) is no measure of the whole.
        let share = f64::from(self.steps) / f64::from(3 * self.announced.max(100));
        let mut percent = 0.0;
        for (stage, (_, weight)) in self.stages.iter().zip(STAGES) {
            percent += match stage.state {
                StageState::Done | StageState::Skipped => weight,
                StageState::Running if stage.id == StageId::Packages => {
                    weight * share.clamp(0.0, 1.0)
                }
                _ => 0.0,
            };
        }
        if self.announced > 0 {
            self.packages = Some(Packages {
                done: (self.steps / 3).min(self.announced),
                total: self.announced,
            });
        }
        self.percent = self.percent.max(percent.min(99.0));
    }

    /// The program ended with `code`; none when a signal ended it.
    pub fn end(&mut self, code: Option<i32>, at: Duration) {
        self.seconds = at.as_secs();
        let good = code == Some(0);
        self.certificate_missing = !good
            && (self.kind == Kind::Certificate
                || self.kind == Kind::Install && code == Some(CERTIFICATE_MISSING));
        self.state = if good {
            RunState::Succeeded
        } else {
            RunState::Failed
        };
        for stage in &mut self.stages {
            if stage.state == StageState::Running {
                stage.state = if good {
                    StageState::Done
                } else {
                    StageState::Failed
                };
                stage.seconds = Some(at.saturating_sub(stage.started).as_secs());
            } else if good && stage.state == StageState::Waiting {
                stage.state = StageState::Done;
            }
        }
        if good {
            self.percent = 100.0;
        } else {
            self.error = self.reason.take().map(|(_, text)| text);
        }
    }
}

/// `0 upgraded, 210 newly installed, 0 to remove …`: how many packages apt handles now.
fn newly_installed(text: &str) -> Option<u32> {
    let (before, after) = text.split_once(" upgraded, ")?;
    let (new, _) = after.split_once(" newly installed")?;
    Some(before.trim().parse::<u32>().ok()? + new.trim().parse::<u32>().ok()?)
}

/// `(12/340): nginx-1.28.0-1.el10.x86_64.rpm      2.1 MB/s | 1.1 MB     00:00`.
fn dnf_fetched(text: &str) -> Option<(u32, u32)> {
    let (count, _) = text.strip_prefix('(')?.split_once("): ")?;
    let (done, total) = count.split_once('/')?;
    Some((done.parse().ok()?, total.parse().ok()?))
}

/// `  Installing       : nginx-1.28.0-1.el10.x86_64      12/340`.
fn dnf_step(text: &str) -> Option<(u32, u32)> {
    let (what, _) = text.split_once(" : ")?;
    if !matches!(what.trim(), "Installing" | "Upgrading") {
        return None;
    }
    let (done, total) = text.split_whitespace().last()?.split_once('/')?;
    Some((done.parse().ok()?, total.parse().ok()?))
}

/// How well a line says why a run failed: the certificate authority's own words first, then the
/// installer's, the package manager's and a program's error code. Failing all, the last line.
fn explains(text: &str) -> Option<u8> {
    let line = text.trim();
    if line.is_empty() {
        return None;
    }
    if line.starts_with("Detail: ") {
        return Some(4);
    }
    if line.starts_with("ERROR: ") {
        return Some(3);
    }
    if line.starts_with("E: ") || line.starts_with("Error: ") {
        return Some(2);
    }
    let code = line.split(": ").next()?;
    let named = code.len() > 5
        && code.contains('_')
        && code.bytes().all(|b| b.is_ascii_uppercase() || b == b'_')
        && !code.ends_with("_OK");
    Some(u8::from(named))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    fn feed(run: &mut Run, lines: &[&str]) {
        for (n, line) in lines.iter().enumerate() {
            let before = run.percent;
            run.line(line, at(n as u64));
            assert!(run.percent >= before, "{line} moved the bar back");
        }
    }

    #[test]
    fn the_share_follows_the_packages_and_never_goes_back() {
        let mut run = Run::new(1, Kind::Install, true, 0);
        feed(
            &mut run,
            &[
                "[0/6] Preparing",
                "[1/6] Creating",
                "[2/6] Installing packages via apt-get...",
                "Get:1 http://archive.example.test noble InRelease",
                "0 upgraded, 1 newly installed, 0 to remove and 0 not upgraded.",
                "Get:1 http://archive.example.test acl",
                "Unpacking acl (2.3) ...",
                "Setting up acl (2.3) ...",
            ],
        );
        assert!(
            run.percent < 7.0,
            "one small tool is not the whole: {}",
            run.percent
        );
        run.line(
            "0 upgraded, 209 newly installed, 0 to remove and 0 not upgraded.",
            at(9),
        );
        for n in 0..209 {
            run.line(&format!("Get:{n} pool/p{n}"), at(10));
        }
        for _ in 0..104 {
            run.line("Unpacking p (1) ...", at(20));
        }
        assert_eq!(
            run.packages,
            Some(Packages {
                done: 105,
                total: 210
            })
        );
        assert!((44.0..47.0).contains(&run.percent), "{}", run.percent);
        feed(
            &mut run,
            &[
                "[3/6] Installing",
                "[5/6] Writing",
                "[5b/6] Enforcing",
                "[6/6] Finalizing",
            ],
        );
        assert!(run.running(StageId::Services));
        run.line("[6b/6] Getting the certificate", at(60));
        assert!(run.running(StageId::Certificate));
        assert_eq!(run.percent, 95.0);
        run.end(Some(0), at(70));
        assert_eq!((run.state, run.percent), (RunState::Succeeded, 100.0));
        assert!(run.stages.iter().all(|s| s.state == StageState::Done));
    }

    #[test]
    fn a_failure_names_its_stage_and_gives_the_best_reason() {
        let mut run = Run::new(1, Kind::Install, true, 0);
        feed(
            &mut run,
            &[
                "[2/6] Installing",
                "E: Failed to fetch http://archive.example.test",
                "ERROR: apt-get failed",
                "HTTP_OK: fine",
            ],
        );
        run.end(Some(100), at(5));
        assert_eq!(run.error.as_deref(), Some("ERROR: apt-get failed"));
        assert!(!run.certificate_missing);
        let mut unknown = Run::new(2, Kind::Install, true, 0);
        feed(
            &mut unknown,
            &[
                "Traceback (most recent call last):",
                "AttributeError: no x",
                "",
            ],
        );
        unknown.end(Some(1), at(1));
        assert_eq!(unknown.error.as_deref(), Some("AttributeError: no x"));
        assert_eq!(run.stages[1].state, StageState::Failed);
        assert_eq!(run.stages[2].state, StageState::Waiting);
    }

    #[test]
    fn a_refused_certificate_is_no_failed_install() {
        let mut run = Run::new(1, Kind::Install, true, 0);
        feed(
            &mut run,
            &[
                "[6/6] Finalizing",
                "[6b/6] Getting",
                "CERTIFICATE_NOT_ISSUED: the certificate authority refused panel.example.com",
                "  Detail: DNS problem: NXDOMAIN looking up A for panel.example.com",
            ],
        );
        run.end(Some(4), at(50));
        assert!(run.certificate_missing);
        assert_eq!(
            run.error.as_deref(),
            Some("DNS problem: NXDOMAIN looking up A for panel.example.com")
        );
        let again = Run::new(2, Kind::Certificate, true, 0);
        assert_eq!(again.percent, 95.0);
        assert!(again.running(StageId::Certificate));
        let mut later = Run::new(3, Kind::Install, false, 0);
        later.end(Some(0), at(1));
        assert_eq!(later.stages[4].state, StageState::Skipped);
    }

    #[test]
    fn dnf_counts_its_own_steps() {
        let mut run = Run::new(1, Kind::Install, false, 0);
        feed(
            &mut run,
            &[
                "[2/6] Installing",
                "(150/300): nginx-1.28.0-1.el10.x86_64.rpm      2.1 MB/s | 1.1 MB     00:00",
            ],
        );
        let fetched = run.percent;
        assert!((22.0..25.0).contains(&fetched), "{fetched}");
        feed(
            &mut run,
            &["  Installing       : nginx-1.28.0-1.el10.x86_64      150/300"],
        );
        assert_eq!(
            run.packages,
            Some(Packages {
                done: 200,
                total: 300
            })
        );
        assert!(run.percent > fetched + 30.0);
    }
}
