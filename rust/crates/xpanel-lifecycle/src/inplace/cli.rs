//! `xpanel-ctl inplace detect|plan|apply|status|verify|rollback|cleanup` (section 18.1). Every
//! `--json` answer is a `LifecycleOutcome`; its `details` keep the model's own shapes.

use std::path::Path;

use serde_json::{Value, json};
use xpanel_os::db::PANEL_SIGN_IN;

use super::cleanup;
use super::journal::{Journal, RunRow, StepRow};
use super::lock;
use super::machine::{Applied, ApplyRequest, Engine, apply, restarted_in_install, valid_run_id};
use super::model::{CheckState, Detection, Host, Notice, Panel, Pass, RunState, StepState, Undo};
use super::parts::Parts;
use super::restart;
use super::rollback;
use super::snapshot;
use super::system::{
    beside_quarantine, exists, mib, others_in, own_program, set_aside_list, set_aside_paths,
    without_updates,
};
use crate::error::{
    EXIT_ATTENTION, EXIT_OK, EXIT_PREREQUISITE, EXIT_PREVIOUS_FAILURE, LifecycleError, Result,
};
use crate::tls;
use crate::transition::LifecycleOutcome;

pub const USAGE: &str = "\
Usage: xpanel-ctl inplace <command> [options]

Turns this server, running another control panel or none, into an xPanel server in place.

Commands:
  detect [--json]                      What the server runs (changes nothing)
  plan [--json] [-- <installer options>]
                                       The read-only preflight and the whole plan
  apply [--run-id ID] [--dry-run] [--cleanup-after-verify] [--no-auto-rollback] [-- <installer options>]
                                       Snapshot, stage, cut over and verify; --run-id goes on with a run
  status [ID] [--json]                 Every run, or one run with its steps and checks
  verify ID [--json]                   Run the checks again and record them
  rollback ID [--json]                 Put back what the run changed, newest first
  after-restart ID [--json]            Go on with a run that a restart cut, or back where it cannot go on;
                                       the server's own start runs it
  cleanup ID [--dry-run] [--json]      Remove the quarantined panel, then the final checks
";

#[derive(Debug, Default)]
struct Args {
    command: String,
    id: Option<String>,
    json: bool,
    run_id: Option<String>,
    dry_run: bool,
    cleanup_after_verify: bool,
    no_auto_rollback: bool,
    installer_args: Vec<String>,
}

fn usage(message: impl Into<String>) -> LifecycleError {
    LifecycleError::usage("INPLACE_USAGE", message)
}

fn parse(args: &[String]) -> Result<Args> {
    let mut a = Args::default();
    let mut positionals = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "--" => {
                a.installer_args = args[i + 1..].to_vec();
                break;
            }
            "--json" => a.json = true,
            "--dry-run" => a.dry_run = true,
            "--cleanup-after-verify" => a.cleanup_after_verify = true,
            "--no-auto-rollback" => a.no_auto_rollback = true,
            "--run-id" => {
                i += 1;
                a.run_id = Some(
                    args.get(i)
                        .cloned()
                        .ok_or_else(|| usage("--run-id needs a run id"))?,
                );
            }
            _ if arg.starts_with("--run-id=") => a.run_id = Some(arg[9..].to_owned()),
            _ if arg.starts_with('-') => {
                return Err(usage(format!("unknown option {arg}")));
            }
            _ => positionals.push(arg.to_owned()),
        }
        i += 1;
    }
    let mut positionals = positionals.into_iter();
    a.command = positionals.next().unwrap_or_else(|| "help".to_owned());
    a.id = positionals.next();
    if positionals.next().is_some() {
        return Err(usage("too many arguments"));
    }
    let allowed: &[&str] = match a.command.as_str() {
        "help" | "detect" | "status" | "verify" | "rollback" | "after-restart" => &["json"],
        "plan" => &["json", "installer"],
        "apply" => &[
            "json",
            "run-id",
            "dry-run",
            "cleanup-after-verify",
            "no-auto-rollback",
            "installer",
        ],
        "cleanup" => &["json", "dry-run"],
        other => return Err(usage(format!("unknown command {other}"))),
    };
    for (given, name) in [
        (a.run_id.is_some(), "run-id"),
        (a.dry_run, "dry-run"),
        (a.cleanup_after_verify, "cleanup-after-verify"),
        (a.no_auto_rollback, "no-auto-rollback"),
        (!a.installer_args.is_empty(), "installer"),
    ] {
        if given && !allowed.contains(&name) {
            return Err(usage(format!("{} does not take that option", a.command)));
        }
    }
    let needs_id = matches!(
        a.command.as_str(),
        "verify" | "rollback" | "after-restart" | "cleanup"
    );
    match (&a.id, needs_id) {
        (None, true) => return Err(usage(format!("{} needs a run id", a.command))),
        (Some(_), false) if a.command != "status" => return Err(usage("too many arguments")),
        _ => {}
    }
    if let Some(id) = a.id.as_ref().or(a.run_id.as_ref()) {
        valid_run_id(id)?;
    }
    Ok(a)
}

/// Names, set to `1`, a machine that may be lost.
pub const TRIAL_ENV: &str = "XPANEL_CONVERSION_TRIAL";

/// Where a whole conversion and its way back have passed, by the system's `ID` and the number before
/// its first point, or all of it on Ubuntu. docs/CONVERT.md names the versions of the panels.
const PASSED: [(Panel, &str, &str); 14] = [
    (Panel::Hestia, "ubuntu", "22.04"),
    (Panel::Hestia, "ubuntu", "24.04"),
    (Panel::Hestia, "ubuntu", "26.04"),
    (Panel::Hestia, "debian", "12"),
    (Panel::Hestia, "debian", "13"),
    (Panel::Cyberpanel, "ubuntu", "22.04"),
    (Panel::Cyberpanel, "ubuntu", "24.04"),
    (Panel::Cyberpanel, "ubuntu", "26.04"),
    (Panel::Cyberpanel, "almalinux", "8"),
    (Panel::Cyberpanel, "almalinux", "9"),
    (Panel::Cyberpanel, "almalinux", "10"),
    (Panel::Cyberpanel, "rocky", "8"),
    (Panel::Directadmin, "almalinux", "9"),
    (Panel::Cloudpanel, "ubuntu", "24.04"),
];

/// A real conversion is open where one has [`PASSED`], and for aaPanel, whose plan refuses every shape
/// that was not tried. Any other starts on a machine that may be lost only. The plan, the dry run and
/// every command about a run that has begun stay open.
pub fn trial_only(
    args: &[String],
    trial: Option<&str>,
    host: &dyn Host,
    parts: &dyn Parts,
) -> Result<()> {
    let Ok(a) = parse(args) else {
        return Ok(());
    };
    if a.command != "apply" || a.dry_run || a.run_id.is_some() || trial == Some("1") {
        return Ok(());
    }
    // A cut run hides the old panel, and the engine then names that run and how it goes on.
    if let Some(journal) = Journal::open_existing(host)?
        && journal.open_run()?.is_some()
    {
        return Ok(());
    }
    let Detection { panel, os, .. } = parts.detect(host)?;
    let passed = |&(tried, id, version): &(Panel, &str, &str)| {
        let major = os.version_id.split('.').next();
        tried == panel && os.id == id && (os.version_id == version || major == Some(version))
    };
    if panel == Panel::Aapanel || PASSED.iter().any(passed) {
        return Ok(());
    }
    Err(LifecycleError::prerequisite(
        "INPLACE_TRIAL_ONLY",
        format!(
            "no conversion of a server with {} on {} {} has passed yet, so this release only plans it: add --dry-run. {}. Set {TRIAL_ENV}=1 on a test machine you can lose. Nothing was changed",
            panel.label(),
            os.id,
            os.version_id,
            super::panels::MOVE_INSTEAD
        ),
    ))
}

/// Whether a command needs root: every one but `help`. A command that does not parse is answered
/// with its usage error first.
pub fn needs_root(args: &[String]) -> bool {
    parse(args).is_ok_and(|a| a.command != "help")
}

fn outcome(
    code: &str,
    kind: &str,
    exit_code: i32,
    message: &str,
    details: Value,
) -> LifecycleOutcome {
    LifecycleOutcome {
        exit_code,
        code: code.to_owned(),
        outcome: kind.to_owned(),
        message: message.to_owned(),
        details,
    }
}

/// The answer for a run by where it stands.
fn state_outcome(state: RunState) -> (&'static str, &'static str, i32, &'static str) {
    match state {
        RunState::Verified => (
            "INPLACE_VERIFIED",
            "committed",
            EXIT_OK,
            "xPanel serves this server and every critical check passed",
        ),
        RunState::Cleaned => (
            "INPLACE_CLEANED",
            "committed",
            EXIT_OK,
            "the old panel is removed and the final checks passed",
        ),
        RunState::RolledBack => (
            "INPLACE_ROLLED_BACK",
            "blocked",
            EXIT_PREVIOUS_FAILURE,
            "the run was rolled back and the server is as it was",
        ),
        RunState::RollbackFailed => (
            "INPLACE_ROLLBACK_FAILED",
            "attention",
            EXIT_ATTENTION,
            "the rollback did not finish: the run's steps name what is left",
        ),
        RunState::Failed => (
            "INPLACE_FAILED",
            "blocked",
            EXIT_PREREQUISITE,
            "the run stopped before the cutover and the server is as it was",
        ),
        RunState::Running => (
            "INPLACE_STOPPED",
            "attention",
            EXIT_ATTENTION,
            "the run stopped for the operator: go on with apply --run-id or roll it back",
        ),
    }
}

pub fn summary(journal: &Journal, run: &RunRow) -> Result<Value> {
    let checks = journal.checks(&run.id)?;
    let last = checks.last().map(|(p, _)| *p);
    let count = |s: CheckState| {
        checks
            .iter()
            .filter(|(p, c)| Some(*p) == last && c.state == s)
            .count()
    };
    Ok(json!({
        "id": run.id,
        "panel": run.panel,
        "panelVersion": run.panel_version,
        "createdAt": run.created,
        "updatedAt": run.updated,
        "phase": run.phase,
        "state": run.state,
        "checks": {
            "passed": count(CheckState::Passed),
            "failed": count(CheckState::Failed),
            "notProbed": count(CheckState::NotProbed),
        },
        "accounts": run.plan.inventory.accounts.len(),
    }))
}

fn possible(reason: Option<&str>) -> Value {
    json!({ "possible": reason.is_none(), "reason": reason })
}

/// A run with its options, plan, steps, checks and mapping report, and what can be done next.
pub fn detail(host: &dyn Host, parts: &dyn Parts, journal: &Journal, id: &str) -> Result<Value> {
    let run = journal.run(id)?;
    let engine = Engine::load(host, parts, journal, id)?;
    let checks: Vec<Value> = journal
        .checks(id)?
        .into_iter()
        .map(|(pass, check)| {
            let mut v = json!(check);
            v["pass"] = json!(pass);
            v
        })
        .collect();
    let cleanup_reason = match run.state {
        RunState::Verified => None,
        RunState::Cleaned => Some("the old panel is already removed"),
        _ => Some("the cleanup runs only after the verification passed"),
    };
    let mut warnings = run.plan.notices.clone();
    let mut steps = json!(journal.steps(id)?);
    for step in steps.as_array_mut().into_iter().flatten() {
        // A step's own notices join the run's; the rows of an import are in the mapping.
        let Some(list) = step["detail"].as_str().filter(|d| d.starts_with('[')) else {
            continue;
        };
        warnings.extend(serde_json::from_str::<Vec<Notice>>(list).unwrap_or_default());
        step["detail"] = Value::Null;
    }
    let mut aside = Vec::new();
    for folder in beside_quarantine(host, &format!("{id}.replaced"))? {
        let (mib, others) = (mib(host, &folder)?, others_in(host, &folder)?);
        aside.push(json!({ "path": folder, "mib": mib, "others": others }));
    }
    Ok(json!({
        "run": summary(journal, &run)?,
        "options": run.options,
        "plan": run.plan,
        "warnings": warnings,
        "steps": steps,
        "checks": checks,
        "mapping": journal.mapping(id)?,
        "cleanup": possible(cleanup_reason),
        "resume": possible(restarted_in_install(host, &journal.steps(id)?).then_some(RESTARTED)),
        "rollback": possible(rollback::refusal(&engine)?),
        "setAside": set_aside_paths(host, id),
        "setAsideFolders": aside,
    }))
}

fn table(rows: &[Vec<String>]) -> String {
    let widths: Vec<usize> = (0..rows.first().map_or(0, Vec::len))
        .map(|c| rows.iter().map(|r| r[c].chars().count()).max().unwrap_or(0))
        .collect();
    rows.iter()
        .map(|r| {
            let line: Vec<String> = r
                .iter()
                .zip(&widths)
                .map(|(cell, w)| format!("{cell:<w$}"))
                .collect();
            format!("{}\n", line.join("  ").trim_end())
        })
        .collect()
}

fn s(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "-".to_owned(),
        other => other.to_string(),
    }
}

fn runs_text(runs: &[Value]) -> String {
    if runs.is_empty() {
        return "No in-place runs.\n".to_owned();
    }
    let mut rows = vec![
        [
            "ID", "PANEL", "STATE", "PHASE", "UPDATED", "ACCOUNTS", "CHECKS",
        ]
        .map(String::from)
        .to_vec(),
    ];
    for r in runs {
        rows.push(vec![
            s(&r["id"]),
            s(&r["panel"]),
            s(&r["state"]),
            s(&r["phase"]),
            s(&r["updatedAt"]),
            s(&r["accounts"]),
            format!(
                "{} passed, {} failed, {} not probed",
                r["checks"]["passed"], r["checks"]["failed"], r["checks"]["notProbed"]
            ),
        ]);
    }
    table(&rows)
}

fn detail_text(d: &Value) -> String {
    let run = &d["run"];
    let mut out = format!(
        "Run {}  {} {}  state {}  phase {}\n\n",
        s(&run["id"]),
        s(&run["panel"]),
        s(&run["panelVersion"]),
        s(&run["state"]),
        s(&run["phase"])
    );
    let mut rows = vec![
        ["SEQ", "PHASE", "STEP", "STATE", "UNDO", "ERROR"]
            .map(String::from)
            .to_vec(),
    ];
    for st in d["steps"].as_array().into_iter().flatten() {
        rows.push(vec![
            s(&st["seq"]),
            s(&st["phase"]),
            s(&st["name"]),
            s(&st["state"]),
            s(&st["undo"]["kind"]),
            s(&st["error"]),
        ]);
    }
    out.push_str(&table(&rows));
    let steps = d["steps"].as_array().into_iter().flatten();
    if let Some(why) = steps
        .filter(|st| st["name"] == "certificate")
        .find_map(|st| st["detail"].as_str())
    {
        out.push_str(&format!("\n{why}\n"));
    }
    let critical = critical_text(&d["plan"]);
    if !critical.is_empty() {
        out.push_str(&format!("\n{critical}"));
    }
    let failed: Vec<Vec<String>> = d["checks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["state"] != "passed")
        .map(|c| {
            vec![
                s(&c["pass"]),
                s(&c["kind"]),
                s(&c["subject"]),
                s(&c["state"]),
                s(&c["detail"]),
            ]
        })
        .collect();
    if !failed.is_empty() {
        out.push_str("\nChecks not passed:\n");
        let mut rows = vec![
            ["PASS", "KIND", "SUBJECT", "STATE", "DETAIL"]
                .map(String::from)
                .to_vec(),
        ];
        rows.extend(failed);
        out.push_str(&table(&rows));
    }
    let lost = d["mapping"].as_array().into_iter().flatten();
    let lost = lost.filter(|m| m["state"] == "not-carried").map(|m| {
        format!(
            "{} {} of {}  {}",
            s(&m["kind"]),
            s(&m["subject"]),
            s(&m["account"]),
            s(&m["note"])
        )
    });
    out.push_str(&warnings_text(
        notices(&d["warnings"]).chain(lost).collect(),
    ));
    let aside: Vec<&str> = d["setAside"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !aside.is_empty() {
        out.push_str(&format!(
            "\nSet aside by the rollback, kept in the quarantine folder {}.replaced:\n",
            s(&run["id"])
        ));
        for path in aside {
            out.push_str(&format!("  {path}\n"));
        }
    }
    for what in ["rollback", "cleanup"] {
        if let Some(reason) = d[what]["reason"].as_str() {
            out.push_str(&format!("\n{what}: not possible: {reason}"));
        }
    }
    out.push('\n');
    out
}

const RESTARTED: &str = "the server restarted while packages were being installed, so files written last may be empty; go back, which took about two minutes in the trials and brings the old sites back, then start the conversion anew";

/// Where a return put xPanel's own files, with the command that removes them unless files of
/// others are among them; nothing without any.
fn aside_text(d: &Value) -> String {
    let folders: Vec<&Value> = d["setAsideFolders"]
        .as_array()
        .into_iter()
        .flatten()
        .collect();
    if folders.is_empty() {
        return String::new();
    }
    let quoted = |path: &str| format!("'{}'", path.replace('\'', r"'\''"));
    let paths: Vec<String> = folders.iter().map(|f| quoted(&s(&f["path"]))).collect();
    let paths = paths.join(" ");
    let mib: u64 = folders.iter().filter_map(|f| f["mib"].as_u64()).sum();
    let others: Vec<String> = (folders.iter())
        .filter_map(|f| others_text(&f["others"]))
        .collect();
    if !others.is_empty() {
        let others = others.join("; ");
        return format!(
            "\nWhat the return moved aside lies in {paths} ({mib} MiB). Not all of it is xPanel's own: {others}. Look at these before you remove anything there.\n"
        );
    }
    let list = quoted(&set_aside_list(&s(&d["run"]["id"])).to_string_lossy());
    format!(
        "\nxPanel's own files lie in {paths} ({mib} MiB) and nothing uses them. To remove them: rm -rf {paths} {list}\n"
    )
}

/// How many files of others a folder holds, their size, where the first one was, and where the
/// backups among them are.
fn others_text(others: &Value) -> Option<String> {
    let (files, mib) = (others["files"].as_u64()?, others["mib"].as_u64()?);
    // Quoted with escapes: a customer chose the name.
    let first = s(&others["first"]);
    let backups = others["backups"].as_str().map_or(String::new(), |place| {
        format!("; backups made after the conversion are in {place:?}, and the old panel does not know them")
    });
    Some(format!(
        "files: {files} ({mib} MiB), the first was {first:?}{backups}"
    ))
}

/// What the operator can do next with a run, as commands to copy. `busy`: one runs now.
fn next_text(d: &Value, busy: bool) -> String {
    if busy {
        return "\nAn in-place command changes this server now: wait until it has ended.\n"
            .to_owned();
    }
    let ctl = own_program();
    let id = s(&d["run"]["id"]);
    let line = |what: &str, command: &str| format!("  {what:<27}{ctl} inplace {command}{id}\n");
    let back = if d["rollback"]["possible"] == true {
        line("Go back to the old panel:", "rollback ")
    } else {
        String::new()
    };
    match d["run"]["state"].as_str() {
        Some("running") if d["resume"]["possible"] == false => {
            format!("\nThis run is not finished and cannot go on: {RESTARTED}.\n{back}")
        }
        Some("running") => format!(
            "\nThis run is not finished, and nothing works on it now.\n{}{back}",
            line("Go on with it:", "apply --run-id=")
        ),
        Some("rollback-failed") => format!(
            "\nThe way back is not finished, and nothing works on it now.\n{}",
            line("Go on with it:", "rollback ")
        ),
        Some("verified") if d["run"]["phase"] == "cleanup" => {
            format!("\n{}", line("Finish the clean-up:", "cleanup "))
        }
        Some("verified") => format!("\n{back}{}", line("Remove the old panel:", "cleanup ")),
        Some("rolled-back") => aside_text(d),
        _ => String::new(),
    }
}

/// Runs an `inplace` command. Returns the outcome and its text for a terminal.
pub fn run(
    args: &[String],
    host: &dyn Host,
    parts: &dyn Parts,
) -> Result<(LifecycleOutcome, String)> {
    let a = parse(args)?;
    if a.command == "help" {
        return command(a, host, parts);
    }
    super::panels::write_database_sign_in(host)?;
    let done = command(a, host, parts);
    // A run that is not at its end needs the sign-in again, after the old panel moved too.
    let open = |r: &RunRow| {
        matches!(
            r.state,
            RunState::Running | RunState::Verified | RunState::RollbackFailed
        )
    };
    let runs = Journal::open_existing(host).and_then(|j| j.map_or(Ok(Vec::new()), |j| j.runs()));
    if runs.is_ok_and(|runs| !runs.iter().any(open)) {
        match std::fs::remove_file(host.path(Path::new(PANEL_SIGN_IN))) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(LifecycleError::io(format!("remove {PANEL_SIGN_IN}"), e));
            }
            _ => {}
        }
    }
    done
}

fn command(a: Args, host: &dyn Host, parts: &dyn Parts) -> Result<(LifecycleOutcome, String)> {
    let pretty = |v: &Value| serde_json::to_string_pretty(v).unwrap_or_default() + "\n";
    match a.command.as_str() {
        "help" => Ok((
            outcome("HELP", "read", EXIT_OK, USAGE, json!({ "usage": USAGE })),
            USAGE.to_owned(),
        )),
        "detect" => {
            let d = json!(parts.detect(host)?);
            let text = pretty(&d);
            Ok((
                outcome("INPLACE_DETECTED", "read", EXIT_OK, "the server is read", d),
                text,
            ))
        }
        "plan" => {
            let detection = parts.detect(host)?;
            let p = json!(parts.plan(host, &detection, &a.installer_args)?);
            let text = pretty(&p);
            Ok((
                outcome(
                    "INPLACE_PLANNED",
                    "planned",
                    EXIT_OK,
                    "the plan is ready",
                    p,
                ),
                text,
            ))
        }
        "status" => {
            let Some(journal) = Journal::open_existing(host)? else {
                return match a.id {
                    Some(id) => Err(LifecycleError::usage(
                        "INPLACE_RUN_NOT_FOUND",
                        format!("no in-place run has the id {id}"),
                    )),
                    None => Ok((
                        outcome(
                            "INPLACE_STATUS",
                            "read",
                            EXIT_OK,
                            "the runs are read",
                            json!({ "runs": [] }),
                        ),
                        runs_text(&[]),
                    )),
                };
            };
            match a.id {
                Some(id) => {
                    let d = detail(host, parts, &journal, &id)?;
                    let text = detail_text(&d) + &next_text(&d, lock::is_held(host));
                    Ok((
                        outcome("INPLACE_STATUS", "read", EXIT_OK, "the run is read", d),
                        text,
                    ))
                }
                None => {
                    let runs = journal
                        .runs()?
                        .iter()
                        .map(|r| summary(&journal, r))
                        .collect::<Result<Vec<_>>>()?;
                    let mut text = runs_text(&runs);
                    if let Some(run) = journal.open_run()? {
                        let d = detail(host, parts, &journal, &run.id)?;
                        text.push_str(&next_text(&d, lock::is_held(host)));
                    }
                    Ok((
                        outcome(
                            "INPLACE_STATUS",
                            "read",
                            EXIT_OK,
                            "the runs are read",
                            json!({ "runs": runs }),
                        ),
                        text,
                    ))
                }
            }
        }
        "apply" => {
            let req = ApplyRequest {
                run_id: a.run_id,
                dry_run: a.dry_run,
                cleanup_after_verify: a.cleanup_after_verify,
                no_auto_rollback: a.no_auto_rollback,
                installer_args: a.installer_args,
            };
            match apply(host, parts, &req)? {
                Applied::DryRun(d) => {
                    let text = dry_text(&d);
                    let (code, kind, exit, message) = if d["refused"] == true {
                        (
                            "INPLACE_REFUSED",
                            "blocked",
                            EXIT_PREREQUISITE,
                            "this server cannot be migrated in place",
                        )
                    } else {
                        (
                            "INPLACE_DRY_RUN",
                            "planned",
                            EXIT_OK,
                            "the dry run changed nothing",
                        )
                    };
                    Ok((outcome(code, kind, exit, message, d), text))
                }
                Applied::Run(id) => {
                    let journal = Journal::open(host)?;
                    let (done, mut text) = after_action(host, parts, &journal, &id)?;
                    if done.exit_code == EXIT_OK {
                        let args = journal.run(&id)?.options.installer_args;
                        text.push_str(&closing_note(host, parts, &args));
                    }
                    Ok((done, text))
                }
            }
        }
        "verify" => {
            let id = a.id.unwrap_or_default();
            let _lock = lock::acquire(host)?;
            let journal = Journal::open(host)?;
            let engine = Engine::load(host, parts, &journal, &id)?;
            let run = journal.run(&id)?;
            let cut_over = journal
                .steps(&id)?
                .iter()
                .any(|s| s.undo != Undo::None && s.state != StepState::Undone);
            let pass = match run.state {
                RunState::Cleaned => super::model::Pass::Final,
                RunState::Verified | RunState::Running if cut_over => super::model::Pass::After,
                _ => {
                    return Err(LifecycleError::attention(
                        "INPLACE_NOTHING_TO_VERIFY",
                        "only a run past its cutover is verified",
                    ));
                }
            };
            let failures = engine.check(pass)?;
            let d = detail(host, parts, &journal, &id)?;
            let (code, kind, exit, message) = if failures.is_empty() {
                (
                    "INPLACE_VERIFY_PASSED",
                    "read",
                    EXIT_OK,
                    "every critical check passed".to_owned(),
                )
            } else {
                (
                    "INPLACE_VERIFY_FAILED",
                    "attention",
                    EXIT_ATTENTION,
                    format!("critical checks failed: {}", failures.join(", ")),
                )
            };
            let text = format!("{}\n{message}\n", detail_text(&d));
            Ok((outcome(code, kind, exit, &message, d), text))
        }
        "rollback" => {
            let id = a.id.unwrap_or_default();
            let _lock = lock::acquire(host)?;
            // The journal does not open on a full disk.
            snapshot::give_reserve(host);
            let journal = Journal::open(host)?;
            let engine = Engine::load(host, parts, &journal, &id)?;
            let back = without_updates(host, || rollback::roll_back(&engine));
            restart::leave(host);
            back?;
            after_action(host, parts, &journal, &id)
        }
        "after-restart" => {
            let id = a.id.unwrap_or_default();
            let mut next = Args {
                json: a.json,
                ..Args::default()
            };
            restart::services_up(host)?;
            if restart::goes_back(host, &id)? {
                (next.command, next.id) = ("rollback".to_owned(), Some(id));
            } else {
                (next.command, next.run_id) = ("apply".to_owned(), Some(id));
            }
            command(next, host, parts)
        }
        "cleanup" => {
            let id = a.id.unwrap_or_default();
            let journal;
            let _lock;
            if a.dry_run {
                journal = Journal::open_existing(host)?.ok_or_else(|| {
                    LifecycleError::usage(
                        "INPLACE_RUN_NOT_FOUND",
                        format!("no in-place run has the id {id}"),
                    )
                })?;
            } else {
                _lock = lock::acquire(host)?;
                journal = Journal::open(host)?;
            }
            let engine = Engine::load(host, parts, &journal, &id)?;
            let (_, lists) = if a.dry_run {
                cleanup::clean(&engine, true)?
            } else {
                without_updates(host, || cleanup::clean(&engine, false))?
            };
            if a.dry_run {
                let mut d = detail(host, parts, &journal, &id)?;
                d["removals"] = json!(lists.removals);
                d["kept"] = json!(lists.kept);
                let line = |r: &cleanup::Removal| {
                    let v = json!(r);
                    let target = ["path", "unit", "database", "user"]
                        .iter()
                        .find_map(|k| v[k].as_str().map(str::to_owned))
                        .unwrap_or_default();
                    let size = r.mib.map(|m| format!("{m} MiB"));
                    let reason = r.reason.map(|why| match others_text(&v["others"]) {
                        Some(others) => format!("{why}: {others}"),
                        None => why.to_owned(),
                    });
                    match size.or(reason) {
                        Some(note) => format!("  {:<16} {target}  ({note})\n", r.kind),
                        None => format!("  {:<16} {target}\n", r.kind),
                    }
                };
                let mut text = String::from("The cleanup removes, in this order:\n");
                text.extend(lists.removals.iter().map(line));
                if !lists.kept.is_empty() {
                    text.push_str("It keeps:\n");
                    text.extend(lists.kept.iter().map(line));
                }
                return Ok((
                    outcome(
                        "INPLACE_CLEANUP_PLANNED",
                        "planned",
                        EXIT_OK,
                        "the cleanup changed nothing",
                        d,
                    ),
                    text,
                ));
            }
            after_action(host, parts, &journal, &id)
        }
        _ => Err(usage(format!("unknown command {}", a.command))),
    }
}

/// What an installation ends with: the certificate that is missing, and the first sign-in.
fn closing_note(host: &dyn Host, parts: &dyn Parts, installer_args: &[String]) -> String {
    // The name alone asks for no certificate.
    let certificate = if tls::management_options(installer_args).len() < 2 {
        "later"
    } else if exists(host, Path::new(tls::PATH_STATUS)) {
        "issued"
    } else {
        "refused"
    };
    match parts.closing_note(host, installer_args, certificate) {
        Ok(said) => format!("\n{said}"),
        Err(e) => format!("\nThe installer's closing words are missing: {e}\n"),
    }
}

fn after_action(
    host: &dyn Host,
    parts: &dyn Parts,
    journal: &Journal,
    id: &str,
) -> Result<(LifecycleOutcome, String)> {
    let d = detail(host, parts, journal, id)?;
    let state = journal.run(id)?.state;
    let (mut code, mut kind, mut exit, message) = state_outcome(state);
    let mut message = message.to_owned();
    let mut warnings = d["warnings"].as_array().into_iter().flatten();
    if state == RunState::RolledBack && warnings.any(|w| w["code"] == rollback::VERSIONS) {
        message.push_str(", except for the packages named above");
    }
    let left = |s: &StepRow| s.state == StepState::Failed && s.undo != Undo::None;
    if state == RunState::RollbackFailed && !journal.steps(id)?.iter().any(left) {
        let differ: Vec<String> = journal
            .checks_of(id, Pass::BeforeAgain)?
            .iter()
            .filter(|c| c.critical && c.state == CheckState::Failed)
            .map(|c| format!("{} {}", c.kind, c.subject))
            .collect();
        if !differ.is_empty() {
            message = format!(
                "every step is taken back, but these do not answer as before: {}; put them right, then run the rollback again to close the run",
                differ.join(", ")
            );
        }
    }
    let last_check = |s: &StepRow| s.name == "verify-final" && s.state == StepState::Failed;
    if state == RunState::Verified
        && let Some(step) = journal.steps(id)?.into_iter().find(last_check)
    {
        (code, kind, exit) = ("INPLACE_VERIFY_FAILED", "attention", EXIT_ATTENTION);
        let error = step.error.unwrap_or_default();
        let failed = error
            .split_once("failed: ")
            .map_or(&*error, |(_, names)| names);
        message = format!(
            "the old panel is removed, but these do not pass: {failed}; put them right, then run the cleanup again to close the run"
        );
    }
    let text = format!("{}\n{message}\n{}", detail_text(&d), next_text(&d, false));
    Ok((outcome(code, kind, exit, &message, d), text))
}

fn notices(list: &Value) -> impl Iterator<Item = String> + '_ {
    let list = list.as_array().into_iter().flatten();
    list.map(|n| format!("{}  {}", s(&n["code"]), s(&n["message"])))
}

/// The warnings of a plan or a run, one a line with the lines it names under it, equal ones once
/// with their number; nothing when there are none.
fn warnings_text(lines: Vec<String>) -> String {
    let mut once: Vec<(String, usize)> = Vec::new();
    for line in lines {
        match once.iter_mut().find(|(known, _)| *known == line) {
            Some((_, times)) => *times += 1,
            None => once.push((line, 1)),
        }
    }
    let mut out = String::new();
    for (line, times) in once {
        if out.is_empty() {
            out.push_str("\nWarnings (they stop nothing):\n");
        }
        let times = if times == 1 {
            String::new()
        } else {
            format!("  ({times} times)")
        };
        let (line, named) = line.split_once('\n').unwrap_or((&line, ""));
        out.push_str(&format!("  {line}{times}\n"));
        for name in named.lines() {
            out.push_str(&format!("      {name}\n"));
        }
    }
    out
}

/// What a plan refuses, one a line; nothing when it refuses nothing.
fn critical_text(plan: &Value) -> String {
    let lines: Vec<String> = notices(&plan["refusals"]).collect();
    if lines.is_empty() {
        return String::new();
    }
    format!(
        "Critical (the run does not start until each is solved):\n  {}\n",
        lines.join("\n  ")
    )
}

fn dry_text(d: &Value) -> String {
    let warnings = notices(&d["plan"]["notices"]).chain(notices(&d["notices"]));
    let warnings = warnings_text(warnings.collect());
    if d["refused"] == true {
        return critical_text(&d["plan"]) + &warnings;
    }
    let mut rows = vec![["PHASE", "STEP", "UNDO"].map(String::from).to_vec()];
    for a in d["actions"].as_array().into_iter().flatten() {
        let named = |verb: &str, r: &Value| {
            let target = ["path", "unit", "database", "user"]
                .iter()
                .find_map(|k| r.get(*k).map(s))
                .unwrap_or_default();
            format!("{verb} {} {target}", s(&r["kind"]))
        };
        let step = if a["removal"].is_object() {
            named("remove", &a["removal"])
        } else if a["kept"].is_object() {
            format!(
                "{} ({})",
                named("keep", &a["kept"]),
                s(&a["kept"]["reason"])
            )
        } else {
            s(&a["step"])
        };
        rows.push(vec![s(&a["phase"]), step, s(&a["undo"]["kind"])]);
    }
    format!(
        "The run would take these steps, in order:\n{}{warnings}",
        table(&rows)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn equal_warnings_are_one_line_with_their_number() {
        let lines = ["a", "b", "a", "a"].map(String::from).to_vec();
        assert_eq!(
            warnings_text(lines),
            "\nWarnings (they stop nothing):\n  a  (3 times)\n  b\n"
        );
        assert_eq!(
            warnings_text(["a:\nx 1\ny", "a:\nx 1\ny"].map(String::from).to_vec()),
            "\nWarnings (they stop nothing):\n  a:  (2 times)\n      x 1\n      y\n"
        );
        assert_eq!(warnings_text(Vec::new()), "");
    }

    #[test]
    fn options_belong_to_their_commands() {
        let id = "0b9e0d3c-2f57-4c7e-9d4e-6f2f1c1b1a10";
        let a = parse(&args(&[
            "apply",
            "--run-id",
            id,
            "--no-auto-rollback",
            "--",
            "--with-mail",
            "--json",
        ]))
        .unwrap();
        assert_eq!(a.run_id.as_deref(), Some(id));
        assert!(a.no_auto_rollback && !a.json);
        assert_eq!(a.installer_args, args(&["--with-mail", "--json"]));
        assert!(parse(&args(&["rollback"])).is_err());
        assert!(parse(&args(&["rollback", id, "--dry-run"])).is_err());
        assert!(parse(&args(&["cleanup", id, "--dry-run", "--json"])).is_ok());
        assert!(parse(&args(&["verify", "../../etc"])).is_err());
        assert!(parse(&args(&["detect", "extra"])).is_err());
        assert!(parse(&args(&["remove"])).is_err());
        assert!(needs_root(&args(&["status"])));
        assert!(!needs_root(&args(&["help"])));
        assert!(!needs_root(&args(&[])));
        assert!(!needs_root(&args(&["remove"])));
    }
}
