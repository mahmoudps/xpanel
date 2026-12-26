//! Package-manager observations for the active software center rows. The log contains
//! structured package events and the reason of a failed package only: repository URLs and
//! installer script output may be private.

use std::collections::HashMap;
use std::os::unix::process::ExitStatusExt;
use std::process::ExitStatus;
use std::sync::{Arc, LazyLock};

use regex::Regex;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Child;
use tokio::sync::Notify;

use super::{HostJobRunner, JobPlan, Live};

pub(super) struct Transaction {
    components: Vec<String>,
    packages: Vec<String>,
    action: &'static str,
    pub(super) phase: &'static str,
    pub(super) percent: Option<u8>,
    /// Why the first package that failed did.
    failure: Option<String>,
    interrupt: Arc<Notify>,
}

impl Transaction {
    pub(super) fn from_plan(plan: &JobPlan) -> Option<Self> {
        let action = match plan.kind.as_str() {
            "packages.install" => "install",
            "packages.remove" => "remove",
            _ => return None,
        };
        Some(Self {
            components: serde_json::from_value(plan.detail["componentIds"].clone()).ok()?,
            packages: serde_json::from_value(plan.detail["packages"].clone()).ok()?,
            action,
            phase: "queued",
            percent: None,
            failure: None,
            interrupt: Arc::new(Notify::new()),
        })
    }

    pub(super) fn overlaps(&self, other: &Self) -> bool {
        self.components
            .iter()
            .any(|id| other.components.contains(id))
            || self
                .packages
                .iter()
                .any(|name| other.packages.contains(name))
    }

    pub(super) fn interrupt(&self) {
        self.interrupt.notify_one();
    }
}

impl HostJobRunner {
    pub(crate) fn active_packages(&self) -> HashMap<String, Value> {
        let mut active = HashMap::new();
        for (id, live) in self.live.lock().expect("job map").iter() {
            let Some(tx) = &live.transaction else {
                continue;
            };
            let job = json!({
                "id": id, "action": tx.action, "phase": tx.phase, "progress": tx.percent,
                "cancelRequested": live.cancel
            });
            for component in &tx.components {
                active.insert(component.clone(), job.clone());
            }
        }
        active
    }

    pub(super) fn package_step<'a>(&'a self, id: &'a str) -> Option<PackageStep<'a>> {
        let mut jobs = self.live.lock().expect("job map");
        let tx = jobs.get_mut(id)?.transaction.as_mut()?;
        tx.phase = "starting";
        Some(PackageStep {
            runner: self,
            id,
            interrupt: tx.interrupt.clone(),
        })
    }
}

/// Passed only to a reviewed software-center transaction.
pub struct PackageStep<'a> {
    runner: &'a HostJobRunner,
    id: &'a str,
    interrupt: Arc<Notify>,
}

impl PackageStep<'_> {
    /// Ask the manager itself to stop. Never signal dpkg, rpm or maintainer scripts in
    /// mid-write. If it defers or ignores the interrupt, verify the actual result.
    pub(super) async fn wait(&self, child: &mut Child) -> std::io::Result<(ExitStatus, bool)> {
        tokio::select! {
            status = child.wait() => status.map(|s| (s, false)),
            () = self.interrupt.notified() => {
                let sent = child.id().and_then(|id| i32::try_from(id).ok()).is_some_and(|pid| {
                    // The unreaped direct child owns this pid until wait completes.
                    unsafe { libc::kill(pid, libc::SIGINT) == 0 }
                });
                let status = child.wait().await?;
                let interrupted = sent && (status.signal() == Some(libc::SIGINT) || status.code() == Some(130));
                Ok((status, interrupted))
            }
        }
    }

    /// The first reason the manager gave for a package that failed.
    pub(super) fn failure(&self) -> Option<String> {
        let jobs = self.runner.live.lock().expect("job map");
        jobs.get(self.id)?.transaction.as_ref()?.failure.clone()
    }

    /// Keep a bounded partial record per pipe and drain even after the log tail fills.
    pub(super) async fn read(&self, mut pipe: impl AsyncRead + Unpin) {
        let mut buffer = [0; 4096];
        let mut line = Vec::new();
        while let Ok(n) = pipe.read(&mut buffer).await {
            if n == 0 {
                break;
            }
            for &byte in &buffer[..n] {
                if byte == b'\n' || byte == b'\r' {
                    self.record(&line);
                    line.clear();
                } else if line.len() <= buffer.len() {
                    line.push(byte);
                }
            }
        }
        self.record(&line);
    }

    fn record(&self, bytes: &[u8]) {
        if bytes.is_empty() || bytes.len() > 4096 {
            return;
        }
        let Ok(line) = std::str::from_utf8(bytes) else {
            return;
        };
        let Some(event) = parse(line.trim()) else {
            return;
        };
        let mut jobs = self.runner.live.lock().expect("job map");
        if let Some(Live {
            transaction: Some(tx),
            log,
            ..
        }) = jobs.get_mut(self.id)
        {
            if let Some(percent) = event.percent {
                tx.phase = event.phase;
                tx.percent = Some(percent);
            }
            super::append_tail(log, &event.text);
            if tx.failure.is_none() {
                tx.failure = event.failure;
            }
        }
    }
}

#[derive(Debug, PartialEq)]
struct Event {
    phase: &'static str,
    percent: Option<u8>,
    text: String,
    failure: Option<String>,
}

fn parse(line: &str) -> Option<Event> {
    // APT::Status-Fd: operation:package[:architecture]:percentage:free text. An unpack that
    // fails names the archive in place of the package, and its text is dpkg's own reason.
    static APT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"^(dlstatus|pmstatus|pmerror):([a-zA-Z0-9+_.%~/-]*(?::[a-z][a-z0-9-]*)?):([0-9]+(?:\.[0-9]+)?):(.*)$"
    ).unwrap()
    });
    // DNF 4 puts n/m at the end of a transaction line. Downloads and DNF 5
    // use a leading (n/m) or [n/m]. Do not interpret versions or URLs as counts.
    static DNF: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"^(?:[\[(]\s*([0-9]+)/\s*([0-9]+)[\])]\s*|(?:Installing|Upgrading|Erasing|Verifying|Cleanup|Preparing|Running scriptlet)\s*:\s*[^/]*?\s+([0-9]+)/([0-9]+)$)"
    ).unwrap()
    });
    if let Some(parts) = APT.captures(line) {
        let value = parts[3].parse::<f64>().ok()?;
        if !(0.0..=100.0).contains(&value) {
            return None;
        }
        let phase = if &parts[1] == "dlstatus" {
            "download"
        } else {
            "transaction"
        };
        let package = parts[2].rsplit('/').next().unwrap_or_default();
        let failed = &parts[1] == "pmerror";
        let failure = failed.then(|| format!("{package}: {}", parts[4].trim()));
        return Some(Event {
            phase,
            percent: (!failed).then_some(value as u8),
            text: match &failure {
                Some(why) => format!("{why}\n"),
                None => format!("{} {package} {}%\n", &parts[1], &parts[3]),
            },
            failure,
        });
    }
    if let Some(parts) = DNF.captures(line) {
        let i = if parts.get(1).is_some() { 1 } else { 3 };
        let n = parts[i].parse::<u32>().ok()?;
        let total = parts[i + 1].parse::<u32>().ok()?;
        if total == 0 || n > total {
            return None;
        }
        let (phase, label) = if line.starts_with('(') {
            ("download", "Downloading")
        } else if i == 3 {
            ("transaction", line.split_once(':')?.0.trim())
        } else {
            ("transaction", "Package")
        };
        return Some(Event {
            phase,
            percent: Some((u64::from(n) * 100 / u64::from(total)) as u8),
            text: format!("{label} {n}/{total}\n"),
            failure: None,
        });
    }
    for action in [
        "Setting up ",
        "Removing ",
        "Unpacking ",
        "Processing triggers for ",
    ] {
        if let Some(rest) = line.strip_prefix(action) {
            let package = rest.split_whitespace().next()?;
            if package
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"+.-_:".contains(&c))
            {
                return Some(Event {
                    phase: "transaction",
                    percent: None,
                    text: format!("{action}{package}\n"),
                    failure: None,
                });
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apt_reports_separate_phases_and_drops_free_text() {
        let event = parse("dlstatus:1:42.9:private repository URL").unwrap();
        assert_eq!((event.phase, event.percent), ("download", Some(42)));
        assert_eq!(
            parse("pmstatus:zip:amd64:10.0:arbitrary text")
                .unwrap()
                .text,
            "pmstatus zip:amd64 10.0%\n"
        );
        assert_eq!(
            parse("Setting up zip (3.0) ...").unwrap().text,
            "Setting up zip\n"
        );
        assert!(parse("pmstatus:zip:100.1:bad").is_none());
        assert!(parse("unstructured script output").is_none());
    }

    #[test]
    fn a_package_that_fails_keeps_its_reason() {
        let event = parse(
            "pmerror:/var/cache/apt/archives/ncdu_1.19-0.1_amd64.deb:42.8571:trying to overwrite '/usr/bin/ncdu', which is also in package other 1.0",
        )
        .unwrap();
        let why = "ncdu_1.19-0.1_amd64.deb: trying to overwrite '/usr/bin/ncdu', which is also in package other 1.0";
        assert_eq!(event.failure.as_deref(), Some(why));
        assert_eq!((event.text, event.percent), (format!("{why}\n"), None));
    }

    #[test]
    fn dnf_counts_only_valid_transaction_and_download_records() {
        for line in [
            "[2/5] package",
            "Installing  : git-2.0.x86_64   2/5",
            "(2/5): archive.rpm",
        ] {
            assert_eq!(parse(line).unwrap().percent, Some(40));
        }
        for line in ["[1/0]", "[5/4]", "https://example.test/1/3", "year 1/2"] {
            assert!(parse(line).is_none());
        }
    }
}
