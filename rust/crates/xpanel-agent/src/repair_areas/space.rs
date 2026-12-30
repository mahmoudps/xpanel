//! Space that can be freed: old logs, the package cache, old kernels, what customers threw away
//! more than a month ago, and large archives left inside websites. An archive goes to the trash
//! of its account, everything else is gone afterwards.

use std::collections::BTreeSet;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use xpanel_core::protocol::AccountFileRequest;
use xpanel_core::{ErrorCode, OsFamily, Result};

use super::{Found, NAMES, Need, Outcome, Step, Undo, failed, patient};
use crate::host_call::HostCall;
use crate::ports::AccountRecord;
use crate::routes::AgentAppState;
use crate::site_cleaner::{accounts, helper, roots_of, snapshot};

/// Less than this is not worth a line.
const LITTLE: u64 = 10 << 20;
/// The journal keeps this much when it is cleaned.
const JOURNAL_KEPT: u64 = 64 << 20;
const TRASH_DAYS: u64 = 30;
/// An archive is forgotten when it is this large and this many days old.
const ARCHIVE: &str = "+50M";
const ARCHIVE_DAYS: &str = "+30";
const ARCHIVES: usize = 50;
const ARCHIVE_NAMES: [&str; 11] = [
    "*.zip",
    "*.tar",
    "*.tar.gz",
    "*.tgz",
    "*.tar.zst",
    "*.rar",
    "*.7z",
    "*.sql",
    "*.sql.gz",
    "*.wpress",
    "*.jpa",
];
const APT_GET: &str = "/usr/bin/apt-get";

/// The disks the server's data lies on, as one: `total` and `used` bytes.
pub(super) fn disk() -> Value {
    let (mut seen, mut total, mut used) = (BTreeSet::new(), 0u64, 0u64);
    for place in ["/", "/var", "/home"] {
        let Ok(meta) = std::fs::metadata(place) else {
            continue;
        };
        if let Ok(fs) = nix::sys::statvfs::statvfs(place)
            && seen.insert(meta.dev())
        {
            let block = fs.fragment_size();
            total += fs.blocks() * block;
            used += (fs.blocks() - fs.blocks_free()) * block;
        }
    }
    json!({ "total": total, "used": used })
}

fn step(kind: &str, what: &str, bytes: u64, count: Option<u64>) -> Step {
    Step {
        bytes: Some(bytes),
        count,
        chosen: true,
        ..Step::new(kind, what, Need::Offer)
    }
}

async fn logs(state: &Arc<AgentAppState>) -> Result<Vec<Step>> {
    let rows = crate::log_cleanup::rows(&HostCall::internal(state.clone())).await?;
    let steps = rows.iter().filter_map(|row| {
        let id = row["id"].as_str()?;
        let kept = if id == "journal" { JOURNAL_KEPT } else { 0 };
        let bytes = row["bytes"].as_u64()?.saturating_sub(kept);
        (bytes >= LITTLE).then(|| Step {
            // Emptied while the websites still write to them.
            chosen: id != "site",
            ..step("logs", id, bytes, row["files"].as_u64())
        })
    });
    Ok(steps.collect())
}

fn cache_folder(family: OsFamily) -> &'static str {
    match family {
        OsFamily::Debian => "/var/cache/apt/archives",
        OsFamily::Rhel => "/var/cache/dnf",
    }
}

/// The kernels apt itself calls unneeded: neither the running nor the newest one.
fn old_kernels(simulated: &str) -> Vec<String> {
    let kernel = |name: &&str| {
        ["image", "headers", "modules"].iter().any(|part| {
            name.strip_prefix("linux-")
                .and_then(|n| n.strip_prefix(part))
                .is_some_and(|n| n.contains(|c: char| c.is_ascii_digit()))
        })
    };
    let removed = simulated.lines().filter_map(|l| l.strip_prefix("Remv "));
    let names = removed.filter_map(|l| l.split_whitespace().next());
    names.filter(kernel).map(str::to_owned).collect()
}

async fn simulated(state: &AgentAppState, words: &[&str], names: &[String]) -> Option<String> {
    let mut argv: Vec<String> = [APT_GET, "-s", "-o", "Debug::NoLocking=true"]
        .map(str::to_owned)
        .into();
    argv.extend(words.iter().map(|w| (*w).to_owned()));
    argv.extend(names.iter().cloned());
    let done = state.executor.run_command(&argv).await.ok()?;
    done.ok.then_some(done.stdout)
}

async fn kernels(state: &AgentAppState) -> Option<Step> {
    // dnf keeps three kernels by itself.
    if state.os.family != OsFamily::Debian {
        return None;
    }
    let names = old_kernels(&simulated(state, &["autoremove"], &[]).await?);
    if names.is_empty() {
        return None;
    }
    let mut argv: Vec<String> = [
        "/usr/bin/dpkg-query",
        "-W",
        "-f",
        "${Installed-Size}\\n",
        "--",
    ]
    .map(str::to_owned)
    .into();
    argv.extend(names.iter().cloned());
    let sizes = state.executor.run_command(&argv).await.ok()?.stdout;
    let kilobytes: u64 = sizes.lines().filter_map(|l| l.parse::<u64>().ok()).sum();
    Some(Step {
        names: names.iter().take(NAMES).cloned().collect(),
        facts: json!({ "packages": names }),
        ..step("kernels", "", kilobytes * 1024, Some(names.len() as u64))
    })
}

/// What an account threw away more than [`TRASH_DAYS`] days ago.
async fn trash(state: &AgentAppState, acc: &AccountRecord, end: OffsetDateTime) -> Option<Step> {
    let folder = format!("{}/.trash", acc.account.home.trim_end_matches('/'));
    if !Path::new(&folder).is_dir() {
        return None;
    }
    let listed = helper(state, acc, AccountFileRequest::ListTrash)
        .await
        .ok()?;
    let old = |item: &&Value| {
        let at = item["deletedAt"].as_str().unwrap_or_default();
        OffsetDateTime::parse(at, &Rfc3339).is_ok_and(|at| at < end)
    };
    let items: Vec<String> = listed["items"]
        .as_array()?
        .iter()
        .filter(old)
        .filter_map(|i| Some(format!("{folder}/{}.item", i["id"].as_str()?)))
        .collect();
    if items.is_empty() {
        return None;
    }
    let user = &acc.account.username;
    let bytes = state.executor.file_bytes(&items, Some(user)).await?;
    (bytes >= LITTLE).then(|| step("trash", user, bytes, Some(items.len() as u64)))
}

/// Large archives nobody touched for a month, inside the websites of an account.
async fn archives(state: &AgentAppState, acc: &AccountRecord, roots: &[String]) -> Vec<Step> {
    let home = format!("{}/", acc.account.home.trim_end_matches('/'));
    let mut argv = vec!["/usr/bin/find".to_owned()];
    argv.extend(roots.iter().map(|r| format!("{home}{r}")));
    let rules = [
        "-xdev",
        "-type",
        "f",
        "-size",
        ARCHIVE,
        "-mtime",
        ARCHIVE_DAYS,
        "(",
    ];
    argv.extend(rules.map(str::to_owned));
    for (at, name) in ARCHIVE_NAMES.iter().enumerate() {
        if at > 0 {
            argv.push("-o".to_owned());
        }
        argv.extend(["-iname", *name].map(str::to_owned));
    }
    argv.extend([")", "-printf", "%s %p\\n"].map(str::to_owned));
    let user = &acc.account.username;
    let Ok(found) = patient(state).run_command_as(&argv, Some(user)).await else {
        return Vec::new();
    };
    let read = |line: &str| {
        let (bytes, path) = line.split_once(' ')?;
        let path = path.strip_prefix(&home)?;
        Some(Step {
            chosen: false,
            undo: true,
            facts: json!({ "account": user, "path": path }),
            ..step(
                "archive",
                &format!("{user}/{path}"),
                bytes.parse().ok()?,
                None,
            )
        })
    };
    found.stdout.lines().filter_map(read).collect()
}

pub(super) async fn look(state: &Arc<AgentAppState>) -> Result<Found> {
    let mut steps = logs(state).await?;
    let cache = vec![cache_folder(state.os.family).to_owned()];
    if let Some(bytes) = state.executor.file_bytes(&cache, None).await
        && bytes >= LITTLE
    {
        steps.push(step("package-cache", "", bytes, None));
    }
    steps.extend(kernels(state).await);
    let snapshot = snapshot(state)?;
    let end = OffsetDateTime::now_utc() - time::Duration::days(TRASH_DAYS as i64);
    let mut left = Vec::new();
    for acc in accounts(&snapshot) {
        steps.extend(trash(state, &acc, end).await);
        let roots = roots_of(&snapshot, &acc);
        if !roots.is_empty() {
            left.extend(archives(state, &acc, &roots).await);
        }
    }
    left.sort_by_key(|s| std::cmp::Reverse(s.bytes));
    left.truncate(ARCHIVES);
    steps.extend(left);
    Ok(Found::new(steps, disk()))
}

fn account(state: &AgentAppState, name: &str) -> Result<AccountRecord> {
    let all = accounts(&snapshot(state)?);
    let found = all.into_iter().find(|a| a.account.username == name);
    found.ok_or_else(|| failed("gone", name))
}

pub(super) async fn act(state: &Arc<AgentAppState>, step: &Step) -> Result<Outcome> {
    // A package manager that is stopped halfway leaves its work half done.
    let exec = &patient(state);
    let run = |argv: Vec<String>| async move {
        let done = exec.run_command(&argv).await?;
        if done.ok {
            Ok(())
        } else {
            Err(failed("not_removed", done.stderr.trim()))
        }
    };
    let words = |all: &[&str]| all.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>();
    match step.kind.as_str() {
        "logs" => {
            let mut call = HostCall::internal(state.clone());
            call.body = json!({ "categories": [step.what] });
            let done = crate::log_cleanup::clean(call).await?;
            Ok(Outcome {
                bytes: done["freedBytes"].as_u64(),
                ..Outcome::default()
            })
        }
        "package-cache" => {
            run(match state.os.family {
                OsFamily::Debian => words(&[APT_GET, "clean"]),
                OsFamily::Rhel => words(&["/usr/bin/dnf", "clean", "packages"]),
            })
            .await?;
            Ok(Outcome::default())
        }
        "kernels" => {
            let known = step.facts["packages"].as_array().into_iter().flatten();
            let known: Vec<String> = known
                .filter_map(|n| n.as_str().map(str::to_owned))
                .collect();
            // Asked again: a new kernel may have come, or the server started from another one.
            let now = simulated(state, &["autoremove"], &[]).await;
            let now = old_kernels(&now.unwrap_or_default());
            let names: Vec<String> = known.into_iter().filter(|n| now.contains(n)).collect();
            if names.is_empty() {
                return Ok(Outcome::default());
            }
            let trial = simulated(state, &["remove", "--"], &names).await;
            let removed = trial.as_deref().unwrap_or_default().lines();
            let removed = removed.filter(|l| l.starts_with("Remv ")).count();
            if removed != names.len() {
                return Err(failed("others_need_it", &names.join(" ")));
            }
            let mut argv = words(&[
                "/usr/bin/env",
                "DEBIAN_FRONTEND=noninteractive",
                APT_GET,
                "remove",
                "-y",
                "--",
            ]);
            argv.extend(names);
            run(argv).await?;
            Ok(Outcome::default())
        }
        "trash" => {
            let acc = account(state, &step.what)?;
            let request = AccountFileRequest::EmptyTrash {
                older_than_days: Some(TRASH_DAYS),
            };
            helper(state, &acc, request).await?;
            Ok(Outcome::default())
        }
        _ => {
            let acc = account(state, step.fact("account"))?;
            let request = AccountFileRequest::Trash {
                path: step.fact("path").to_owned(),
            };
            let trashed = helper(state, &acc, request).await?;
            Ok(Outcome {
                undo: Some(Undo::Trash {
                    account: acc.account.username.clone(),
                    trash_id: trashed["id"].as_str().unwrap_or_default().to_owned(),
                }),
                ..Outcome::default()
            })
        }
    }
}

pub(super) async fn put_back(state: &AgentAppState, name: &str, trash_id: &str) -> Result<()> {
    let acc = account(state, name)?;
    let request = AccountFileRequest::Restore {
        trash_id: trash_id.to_owned(),
        overwrite: false,
    };
    let done = helper(state, &acc, request).await;
    done.map(|_| ()).map_err(|e| match e.code {
        ErrorCode::NotFound => failed("gone", name),
        ErrorCode::Conflict => failed("place_taken", name),
        _ => e,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_kernels_of_what_apt_would_remove_are_taken() {
        let said = "NOTE: This is only a simulation!\n\
            Remv linux-modules-6.8.0-31-generic [6.8.0-31.31]\n\
            Remv linux-image-6.8.0-31-generic [6.8.0-31.31]\n\
            Remv linux-headers-6.8.0-31 [6.8.0-31.31]\n\
            Remv linux-image-generic [6.8.0]\n\
            Remv libfoo1 [1.2]\n\
            Inst bar [1] (2)\n";
        assert_eq!(
            old_kernels(said),
            [
                "linux-modules-6.8.0-31-generic",
                "linux-image-6.8.0-31-generic",
                "linux-headers-6.8.0-31"
            ]
        );
    }

    #[test]
    fn disks_that_are_one_count_once() {
        let disk = disk();
        let root = nix::sys::statvfs::statvfs("/").unwrap();
        let size = root.blocks() * root.fragment_size();
        assert!(disk["total"].as_u64().unwrap() >= size);
        assert!(disk["used"].as_u64() <= disk["total"].as_u64());
    }
}
