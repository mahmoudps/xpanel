//! Rollback (section 18.5): each step's undo, newest first, then the `before` checks taken again.
//! The run reads `rollback-failed` while it runs, so a rollback that stops part-way says so.

use std::fs;
use std::path::{Path, PathBuf};

use super::machine::Engine;
use super::model::{Phase, RunState, StepState, Undo};
use super::parts::Pass;
use super::snapshot;
use super::system::{
    XPANEL_PATHS, XPANEL_START, exists, ident, is_database_unit, literal, move_path,
    quarantine_target, run_ok, sql, unique, unit_state, valid_unit,
};
use crate::error::{LifecycleError, Result};
use crate::units::{COORDINATOR_UNIT_NAMES, MANAGED_UNIT_NAMES};

/// Why the run cannot be rolled back, or None when it can.
pub fn refusal(engine: &Engine<'_>) -> Result<Option<&'static str>> {
    let run = engine.journal.run(engine.id())?;
    let steps = engine.journal.steps(engine.id())?;
    Ok(match run.state {
        RunState::Failed => Some("the run ended before the cutover: nothing on the server changed"),
        RunState::RolledBack => Some("the run is already rolled back"),
        RunState::Cleaned => Some("the cleanup removed the quarantine and the package cache"),
        _ if steps.iter().any(|s| s.phase == Phase::Cleanup) => {
            Some("the cleanup removed the quarantine and the package cache")
        }
        _ if !steps.iter().any(|s| s.undo != Undo::None) => {
            Some("nothing on the server changed yet")
        }
        _ => None,
    })
}

/// Rolls the run back; the caller holds the lock.
pub fn roll_back(engine: &Engine<'_>) -> Result<RunState> {
    if let Some(reason) = refusal(engine)? {
        return Err(LifecycleError::attention("INPLACE_NO_ROLLBACK", reason));
    }
    let (journal, id) = (engine.journal, engine.id());
    snapshot::verify(
        engine.host,
        &engine.ctx.snapshot,
        &journal.snapshot_files(id)?,
    )?;
    journal.set_state(id, RunState::RollbackFailed)?;
    let mut left = Vec::new();
    for step in journal.steps(id)?.iter().rev() {
        if step.undo == Undo::None
            || !matches!(
                step.state,
                StepState::Started | StepState::Done | StepState::Failed
            )
        {
            continue;
        }
        match undo(engine, &step.undo) {
            Ok(()) => journal.set_step(id, &step.name, StepState::Undone, None, None)?,
            Err(e) => {
                journal.set_step(
                    id,
                    &step.name,
                    StepState::Failed,
                    None,
                    Some(&format!("rollback: {e}")),
                )?;
                left.push(step.name.clone());
            }
        }
    }
    let differ = match engine.check(Pass::BeforeAgain) {
        Ok(failures) => failures,
        Err(e) => vec![e.to_string()],
    };
    let state = if left.is_empty() && differ.is_empty() {
        RunState::RolledBack
    } else {
        RunState::RollbackFailed
    };
    journal.set_state(id, state)?;
    Ok(state)
}

fn undo(engine: &Engine<'_>, undo: &Undo) -> Result<()> {
    let (host, dir, id) = (engine.host, &engine.ctx.snapshot, engine.id());
    match undo {
        Undo::None => Ok(()),
        Undo::Rename { from, to } => rename_back(engine, from, to),
        Undo::Restore { paths } => snapshot::restore(host, dir, id, paths),
        Undo::Units { units } => restore_units(engine, units),
        Undo::Packages { .. } => engine
            .planner()
            .packager()?
            .reinstall(host, &snapshot::package_files(host, dir)?),
        Undo::Owners { paths } => paths
            .iter()
            .try_for_each(|p| snapshot::restore_owners(host, dir, &recorded_as(engine, p)?, p)),
        Undo::Install => remove_install(engine),
        Undo::Adoption { account, change } => {
            engine.parts.unadopt(host, &engine.ctx, account, change)
        }
        Undo::Database {
            from,
            to,
            tables,
            definitions,
            grants,
        } => undo_database(engine, from, to, tables, definitions, grants),
    }
}

/// Where the snapshot recorded what now lies at `path`: before the run's renames moved it.
fn recorded_as(engine: &Engine<'_>, path: &Path) -> Result<PathBuf> {
    let mut best: Option<(PathBuf, PathBuf)> = None;
    for step in engine.journal.steps(engine.id())? {
        if let Undo::Rename { from, to } = step.undo
            && path.starts_with(&to)
            && best
                .as_ref()
                .is_none_or(|(_, t)| to.as_os_str().len() > t.as_os_str().len())
        {
            best = Some((from, to));
        }
    }
    Ok(match best {
        Some((from, to)) => from.join(path.strip_prefix(&to).unwrap_or(Path::new(""))),
        None => path.to_path_buf(),
    })
}

/// Ends each recreated definition in the client's input; a definition never holds it.
pub const DELIMITER: &str = "$xpanel_inplace$";

/// Puts a database the adoption moved back under its old name: `from` again, the tables renamed
/// back from `to`, the definitions created again, the grants applied. `to` is dropped once no
/// table of its own is left. Run again, it does only what is left.
fn undo_database(
    engine: &Engine<'_>,
    from: &str,
    to: &str,
    tables: &[String],
    definitions: &[String],
    grants: &[String],
) -> Result<()> {
    let host = engine.host;
    let rows = sql(
        host,
        &format!(
            "SELECT 'table', TABLE_NAME, '' FROM information_schema.TABLES WHERE TABLE_SCHEMA = {to} \
             AND TABLE_TYPE = 'BASE TABLE' UNION ALL SELECT 'trigger', TRIGGER_NAME, \
             EVENT_OBJECT_TABLE FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = {to};\n",
            to = literal(to)
        ),
    )?;
    let there: Vec<&str> = rows
        .iter()
        .filter(|r| r.first().is_some_and(|k| k == "table"))
        .filter_map(|r| r.get(1).map(String::as_str))
        .collect();
    let moving: Vec<&String> = tables
        .iter()
        .filter(|t| there.contains(&t.as_str()))
        .collect();
    let mut s = format!("CREATE DATABASE IF NOT EXISTS {};\n", ident(from));
    // A table with triggers cannot move to another database: its triggers are made again below.
    for r in &rows {
        if let [kind, name, table] = &r[..]
            && kind == "trigger"
            && moving.contains(&table)
        {
            s.push_str(&format!(
                "DROP TRIGGER IF EXISTS {}.{};\n",
                ident(to),
                ident(name)
            ));
        }
    }
    if !moving.is_empty() {
        let pairs: Vec<String> = moving
            .iter()
            .map(|t| format!("{}.{} TO {}.{}", ident(to), ident(t), ident(from), ident(t)))
            .collect();
        s.push_str(&format!("RENAME TABLE {};\n", pairs.join(", ")));
    }
    s.push_str(&format!("USE {};\nDELIMITER {DELIMITER}\n", ident(from)));
    for d in definitions {
        let body = d.trim_start();
        let rest = &body[body.len().min(6)..];
        let replace = rest
            .trim_start()
            .get(..10)
            .is_some_and(|w| w.eq_ignore_ascii_case("OR REPLACE"));
        if replace {
            s.push_str(body);
        } else {
            s.push_str(&format!("CREATE OR REPLACE{rest}"));
        }
        s.push_str(&format!("{DELIMITER}\n"));
    }
    s.push_str("DELIMITER ;\n");
    for g in grants {
        s.push_str(&format!("{g};\n"));
    }
    if moving.len() == there.len() {
        s.push_str(&format!("DROP DATABASE IF EXISTS {};\n", ident(to)));
    }
    sql(host, &s).map(|_| ())
}

/// Moves what is at a server path now into the run's `<run>.replaced` quarantine.
fn set_aside(engine: &Engine<'_>, path: &Path) -> Result<()> {
    let aside = unique(
        engine.host,
        &quarantine_target(engine.host, &format!("{}.replaced", engine.id()), path)?,
    );
    move_path(engine.host, path, &aside)
}

/// Renames `to` back to `from`. What a reinstalled package put at `from` meanwhile is set aside.
fn rename_back(engine: &Engine<'_>, from: &Path, to: &Path) -> Result<()> {
    let host = engine.host;
    if !exists(host, to) {
        if exists(host, from) {
            return Ok(());
        }
        return Err(LifecycleError::attention(
            "INPLACE_UNDO_LOST",
            format!("neither {} nor {} is there", from.display(), to.display()),
        ));
    }
    if exists(host, from) {
        set_aside(engine, from)?;
    }
    if let Some(parent) = from.parent() {
        fs::create_dir_all(host.path(parent)).map_err(LifecycleError::io_with(format!(
            "create {}",
            parent.display()
        )))?;
    }
    fs::rename(host.path(to), host.path(from)).map_err(LifecycleError::io_with(format!(
        "move {} back to {}",
        to.display(),
        from.display()
    )))
}

/// Sets each unit back as `units.json` recorded it: enabled or not, running or not. A unit that
/// was not there is stopped and disabled.
fn restore_units(engine: &Engine<'_>, units: &[String]) -> Result<()> {
    let host = engine.host;
    let recorded = snapshot::units(host, &engine.ctx.snapshot)?;
    run_ok(host, &["systemctl", "daemon-reload"])?;
    for name in units {
        let Some(was) = recorded.iter().find(|r| &r.unit == name) else {
            continue;
        };
        let now = unit_state(host, name)?;
        if !was.loaded() {
            if now.loaded() {
                if now.running() {
                    run_ok(host, &["systemctl", "stop", name])?;
                }
                if now.is_enabled() {
                    run_ok(host, &["systemctl", "disable", name])?;
                }
            }
            continue;
        }
        match was.enabled.as_str() {
            "enabled" if !now.is_enabled() => {
                run_ok(host, &["systemctl", "enable", name])?;
            }
            "disabled" if now.is_enabled() => {
                run_ok(host, &["systemctl", "disable", name])?;
            }
            "masked" if now.enabled != "masked" => {
                run_ok(host, &["systemctl", "mask", name])?;
            }
            _ => {}
        }
        if was.running() && is_database_unit(name) {
            // The database server is never restarted: it kept running through the cutover.
            if !now.running() {
                run_ok(host, &["systemctl", "start", name])?;
            }
        } else if was.running() {
            run_ok(host, &["systemctl", "restart", name])?;
        } else if now.running() {
            run_ok(host, &["systemctl", "stop", name])?;
        }
    }
    Ok(())
}

/// Stops and disables xPanel's units, then sets aside its unit files, its links in
/// `/usr/local/bin` and the folders its installer made.
fn remove_install(engine: &Engine<'_>) -> Result<()> {
    let host = engine.host;
    let unit_dir = Path::new("/etc/systemd/system");
    let mut names: Vec<String> = Vec::new();
    for u in XPANEL_START
        .iter()
        .rev()
        .chain(MANAGED_UNIT_NAMES)
        .chain(COORDINATOR_UNIT_NAMES)
    {
        if !names.iter().any(|n| n == u) {
            names.push((*u).to_owned());
        }
    }
    let mut files: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = fs::read_dir(host.path(unit_dir)) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with("xpanel") {
                files.push(unit_dir.join(&name));
                if valid_unit(&name).is_ok() && !names.contains(&name) {
                    names.push(name);
                }
            }
        }
    }
    files.sort();
    // A slice goes last: stopping it stops what runs in it.
    names.sort_by_key(|n| n.ends_with(".slice"));
    for name in &names {
        let state = unit_state(host, name)?;
        if !state.loaded() {
            continue;
        }
        if state.running() {
            run_ok(host, &["systemctl", "stop", name])?;
        }
        if state.is_enabled() {
            run_ok(host, &["systemctl", "disable", name])?;
        }
    }
    let bin = Path::new("/usr/local/bin");
    if let Ok(entries) = fs::read_dir(host.path(bin)) {
        for e in entries.flatten() {
            if fs::read_link(e.path()).is_ok_and(|t| t.starts_with("/opt/xpanel")) {
                files.push(bin.join(e.file_name()));
            }
        }
    }
    files.extend(XPANEL_PATHS.iter().map(PathBuf::from));
    for path in files {
        if exists(host, &path) {
            set_aside(engine, &path)?;
        }
    }
    run_ok(host, &["systemctl", "daemon-reload"]).map(|_| ())
}
