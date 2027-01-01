//! The administrator's own YARA rules. A program of its own reads the files with them, as the
//! account: what a rule says is for a person to judge, so nothing it names is ever taken out by
//! itself. The rules are the administrator's text; none come with the panel.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};

use super::{Found, Record, joined};
use crate::account_software::{AccountRun, account_command};
use crate::crypto_util::sha256_hex;
use crate::error::xpanel_err_detail;
use crate::executor::LinuxHostExecutor;
use crate::host_call::{self as call, HostCall, invalid, refused, save, saved};
use crate::ports::AccountRecord;
use crate::routes::AgentAppState;

const FILE: &str = "security-tools/site-rules.json";
/// Runs from the release itself; one from before it goes on without rules.
const PROGRAM: &str = "/opt/xpanel/current/rust/bin/xpanel-file-rules";
const MOST_RULES: usize = 512 * 1024;
/// The rules get this long for one account; the next night goes on where they stopped.
const SECONDS: u32 = 900;
const ANSWER: usize = 8 << 20;
pub(super) const REASON: &str = "own-rule";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Rules {
    rules: String,
    /// What the rules are called; read from them when they were saved.
    names: Vec<String>,
}

/// What an account's files were read with. While `next` stands, the files after it were not yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Reading {
    digest: String,
    roots: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    next: Option<Place>,
}

/// The last file that was read: the place of its website among the roots, and its path there.
/// Files are read in this order.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
struct Place {
    folder: usize,
    path: PathBuf,
}

/// The earlier findings a look that stopped at `next` did not come to. They stand until it does.
fn not_reached(earlier: &[Found], roots: &[String], next: &Place) -> Vec<Found> {
    let place = |f: &Found| {
        let folder = roots.iter().position(|root| *root == f.root)?;
        let path = PathBuf::from(&f.path);
        Some(Place { folder, path })
    };
    let rest = earlier.iter().filter(|f| f.reason == REASON);
    rest.filter(|f| place(f).is_some_and(|at| at > *next))
        .cloned()
        .collect()
}

impl Rules {
    fn digest(&self) -> String {
        sha256_hex(self.rules.as_bytes())
    }
}

fn read(state: &AgentAppState) -> Result<Rules> {
    Ok(saved(state, FILE)?.unwrap_or_default())
}

fn shown(rules: &Rules) -> Value {
    json!({ "revision": call::revision(rules), "policy": { "rules": rules.rules },
        "names": rules.names, "available": Path::new(PROGRAM).exists() })
}

pub(super) async fn view(op: HostCall) -> Result<Value> {
    Ok(shown(&read(&op.state)?))
}

fn unavailable() -> xpanel_core::XpanelError {
    refused(
        ErrorCode::PreconditionFailed,
        "rules_unavailable",
        "the program that reads files with rules is not in this release",
    )
}

/// What the program answers to `argv` with `request` on its input.
async fn ask(argv: &[String], seconds: u32, request: &Value) -> Result<Value> {
    let executor = LinuxHostExecutor::with_limits(u64::from(seconds + 30) * 1000, ANSWER);
    let input = request.to_string();
    let ended = executor
        .run_command_input(argv, None, Some(input.as_bytes()))
        .await?;
    let answer = ended.ok.then(|| serde_json::from_str(&ended.stdout).ok());
    answer.flatten().ok_or_else(|| {
        tracing::warn!(code = ended.code, stderr = %ended.stderr, "the rules were not read");
        refused(
            ErrorCode::ServiceUnavailable,
            "rules_not_read",
            "the files could not be read with the rules; the server's log tells more",
        )
    })
}

/// Reads the rules as nobody: they are only text, but the text of somebody else.
async fn check(rules: &str) -> Result<Vec<String>> {
    if !Path::new(PROGRAM).exists() {
        return Err(unavailable());
    }
    let argv = [
        "/usr/bin/systemd-run",
        "--quiet",
        "--wait",
        "--pipe",
        "--collect",
        "--property=DynamicUser=yes",
        "--property=ProtectHome=yes",
        "--property=PrivateNetwork=yes",
        "--property=MemoryMax=1G",
        "--property=RuntimeMaxSec=60s",
        "--",
        PROGRAM,
        "check",
    ];
    let answer = ask(&argv.map(str::to_owned), 60, &json!({ "rules": rules })).await?;
    if let Some(error) = answer["error"].as_str() {
        return Err(xpanel_err_detail(
            ErrorCode::Validation,
            "the rules hold a mistake",
            &[("reason", json!("rules_wrong")), ("error", json!(error))],
        ));
    }
    Ok(serde_json::from_value(answer["names"].clone()).unwrap_or_default())
}

pub(super) async fn update(op: HostCall) -> Result<Value> {
    op.require_revision(&call::revision(&read(&op.state)?))?;
    let text = op.body["policy"]["rules"]
        .as_str()
        .ok_or_else(|| invalid("rules_required", "rules is required"))?;
    if text.len() > MOST_RULES {
        return Err(refused(
            ErrorCode::LimitExceeded,
            "rules_too_long",
            "the rules may hold up to 512 KB",
        ));
    }
    let next = match text.trim() {
        "" => Rules::default(),
        _ => Rules {
            names: check(text).await?,
            rules: text.to_owned(),
        },
    };
    save(&op.state, FILE, &next)?;
    Ok(shown(&next))
}

/// What the rules find in the websites of an account, and how far they read them. Files that did
/// not change are read again only when the rules or the websites did.
pub(super) async fn look(
    state: &AgentAppState,
    acc: &AccountRecord,
    roots: &[String],
    before: &Record,
    since: i64,
    now: &str,
) -> Result<(Vec<Found>, Option<Reading>)> {
    let rules = read(state)?;
    if rules.rules.is_empty() || roots.is_empty() || !Path::new(PROGRAM).exists() {
        return Ok((Vec::new(), None));
    }
    let digest = rules.digest();
    let same = (before.rules.as_ref()).filter(|r| r.digest == digest && r.roots == roots);
    // The files after this place are read whenever they changed; none when all of them were.
    let from = match same {
        Some(reading) => reading.next.clone(),
        None => Some(Place::default()),
    };
    let home = acc.account.home.trim_end_matches('/');
    let place = |root: &str, path: &str| format!("{home}/{}", joined(root, path));
    let earlier = before.found.iter().filter(|f| f.reason == REASON);
    let run = AccountRun {
        unit: None,
        cwd: None,
        env: Vec::new(),
        max_secs: SECONDS + 15,
        properties: &["PrivateNetwork=yes", "MemoryMax=1G", "Nice=10"],
        writable_home: false,
    };
    let argv = account_command(acc, &run, &[PROGRAM.to_owned(), "scan".to_owned()])?;
    let request = json!({
        "rules": rules.rules,
        "folders": roots.iter().map(|root| place(root, "")).collect::<Vec<_>>(),
        "since": since,
        "from": from,
        "also": earlier.map(|f| place(&f.root, &f.path)).collect::<Vec<_>>(),
        "seconds": SECONDS,
    });
    let answer = ask(&argv, SECONDS, &request).await?;
    let mut found = Vec::new();
    for raw in answer["found"].as_array().into_iter().flatten() {
        let folder = raw["folder"].as_u64().and_then(|n| usize::try_from(n).ok());
        let Some(root) = folder.and_then(|n| roots.get(n)) else {
            continue;
        };
        found.push(found_by_rule(root, raw, now));
    }
    let next: Option<Place> = serde_json::from_value(answer["next"].clone()).unwrap_or(from);
    if let Some(next) = &next {
        for old in not_reached(&before.found, roots, next) {
            if !found
                .iter()
                .any(|f| (&f.root, &f.path) == (&old.root, &old.path))
            {
                found.push(old);
            }
        }
    }
    let roots = roots.to_vec();
    Ok((
        found,
        Some(Reading {
            digest,
            roots,
            next,
        }),
    ))
}

fn found_by_rule(root: &str, raw: &Value, now: &str) -> Found {
    let (mut found, _) = super::scan::found_of(root, "", raw, REASON, now);
    found.rules = serde_json::from_value(raw["rules"].clone()).unwrap_or_default();
    found.note = raw["description"].as_str().map(str::to_owned);
    // A rule names a file and never decides about it.
    (found.certain, found.whole) = (false, true);
    found
}

/// Adds what the rules found to what the panel found by itself; one entry for each file.
pub(super) fn join(all: &mut Vec<Found>, by_rule: Vec<Found>) {
    let mut places: BTreeMap<(String, String), usize> = (all.iter().enumerate())
        .map(|(at, f)| ((f.root.clone(), f.path.clone()), at))
        .collect();
    for found in by_rule {
        match places.get(&(found.root.clone(), found.path.clone())) {
            Some(at) => (all[*at].rules, all[*at].note) = (found.rules, found.note),
            None => {
                places.insert((found.root.clone(), found.path.clone()), all.len());
                all.push(found);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rule_names_a_file_and_never_decides_about_it() {
        let raw = json!({ "folder": 0, "path": "a/b.txt", "rules": ["marker"], "line": 4,
            "description": "Written for a test", "sha256": "1", "bytes": 9, "mode": 420,
            "changedAt": 7, "certain": true });
        let found = found_by_rule("www", &raw, "day 1");
        assert_eq!(
            (
                found.reason.as_str(),
                found.certain,
                found.line,
                found.changed_at
            ),
            (REASON, false, 4, 7)
        );
        assert_eq!(found.note.as_deref(), Some("Written for a test"));

        let mut own = found_by_rule("www", &json!({ "path": "own.php" }), "day 1");
        (own.reason, own.certain) = ("hidden-code".to_owned(), true);
        let mut all = vec![own];
        let again = json!({ "path": "own.php", "rules": ["marker"] });
        join(&mut all, vec![found, found_by_rule("www", &again, "day 1")]);
        assert_eq!(all.len(), 2);
        assert_eq!(
            (all[0].reason.as_str(), all[0].certain),
            ("hidden-code", true)
        );
        assert_eq!(all[0].rules, ["marker"]);
    }

    #[test]
    fn what_a_look_did_not_come_to_stands() {
        let of = |root: &str, path: &str| found_by_rule(root, &json!({ "path": path }), "day 1");
        let mut own = of("shop", "z.php");
        own.reason = "hidden-code".to_owned();
        let earlier = [
            of("www", "z.php"),
            of("shop", "a/b.php"),
            of("shop", "a.php"),
            of("gone", "z.php"),
            own,
        ];
        let roots = ["www", "shop"].map(str::to_owned);
        // The files of a folder come before a file whose name goes on after the folder's.
        let next = Place {
            folder: 1,
            path: "a/b.php".into(),
        };
        let kept = not_reached(&earlier, &roots, &next);
        let paths: Vec<&str> = kept.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["a.php"]);
        assert_eq!(not_reached(&earlier, &roots, &Place::default()).len(), 3);
    }
}
