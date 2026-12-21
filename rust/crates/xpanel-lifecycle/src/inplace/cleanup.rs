//! Cleanup (section 18.3, phase 5): once a run is verified, removes the quarantined panel, the
//! package cache, the old panel's package sources, its lines in root's schedule, its unit files and
//! its own databases. Every removal is checked against what the migration keeps before any is
//! made; the final checks decide whether the run is `cleaned`.

use std::fs;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::machine::{Engine, Planner};
use super::model::{Phase, RunState, Undo};
use super::parts::{Pass, RunCtx};
use super::snapshot::PACKAGES;
use super::system::{
    ROOT_CRONTABS, START_ORDER, XPANEL_START, exists, expand, guard, run_ok, valid_unit,
};
use crate::error::{LifecycleError, Result};

/// One thing the cleanup removes. `kind` is `unit`, `cron-lines`, `package-source`, `database`,
/// `package-cache`, `stage-files` or `quarantine`; one of `path`, `unit` and `database` names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Removal {
    pub kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database: Option<String>,
}

impl Removal {
    fn path(kind: &'static str, path: PathBuf) -> Self {
        Removal {
            kind,
            path: Some(path),
            unit: None,
            database: None,
        }
    }

    fn target(&self) -> String {
        self.path
            .as_ref()
            .map(|p| p.display().to_string())
            .or_else(|| self.unit.clone())
            .or_else(|| self.database.clone())
            .unwrap_or_default()
    }
}

const UNIT_FOLDERS: &[&str] = &[
    "/etc/systemd/system",
    "/usr/lib/systemd/system",
    "/lib/systemd/system",
];

/// The files that still define a unit: its own and its links in `*.wants` folders.
fn unit_files(host: &dyn super::model::Host, unit: &str) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = UNIT_FOLDERS
        .iter()
        .map(|d| Path::new(d).join(unit))
        .filter(|p| exists(host, p))
        .collect();
    let etc = Path::new(UNIT_FOLDERS[0]);
    if let Ok(entries) = fs::read_dir(host.path(etc)) {
        for e in entries.flatten() {
            let name = e.file_name();
            if name.to_string_lossy().ends_with(".wants") {
                let link = etc.join(&name).join(unit);
                if exists(host, &link) {
                    files.push(link);
                }
            }
        }
    }
    files.sort();
    files
}

fn crontab_mark(planner: &Planner<'_>) -> Result<Option<String>> {
    Ok(planner
        .plan
        .retired
        .cron_mark
        .clone()
        .or_else(|| planner.facts().ok()?.cron_mark.map(str::to_owned))
        .filter(|m| !m.trim().is_empty()))
}

/// What the cleanup removes, in the order it removes it. A dry run of `apply` lists the run's own
/// folders as the run would have made them (`planned`).
pub fn removals(
    planner: &Planner<'_>,
    ctx: &RunCtx,
    quarantine: &[PathBuf],
    planned: bool,
) -> Result<Vec<Removal>> {
    let (host, plan, facts) = (planner.host, planner.plan, planner.facts()?);
    let mut list = Vec::new();
    let mut units: Vec<String> = Vec::new();
    for u in facts
        .monitor_units
        .iter()
        .chain(facts.units)
        .copied()
        .chain(plan.retired.units.iter().map(String::as_str))
    {
        // The servers xPanel runs now keep their units, whoever installed them first.
        if !units.iter().any(|n| n == u) && !START_ORDER.contains(&u) && !XPANEL_START.contains(&u)
        {
            units.push(u.to_owned());
        }
    }
    for unit in units {
        valid_unit(&unit)?;
        if !unit_files(host, &unit).is_empty() {
            list.push(Removal {
                kind: "unit",
                path: None,
                unit: Some(unit),
                database: None,
            });
        }
    }
    if let Some(mark) = crontab_mark(planner)? {
        for tab in ROOT_CRONTABS {
            let path = Path::new(tab);
            if fs::read_to_string(host.path(path))
                .is_ok_and(|t| t.lines().any(|l| l.contains(&mark)))
            {
                list.push(Removal::path("cron-lines", path.to_path_buf()));
            }
        }
    }
    let mut sources = Vec::new();
    for s in plan
        .retired
        .package_sources
        .iter()
        .cloned()
        .chain(facts.package_sources.iter().map(PathBuf::from))
    {
        sources.extend(expand(host, &s)?);
    }
    sources.sort();
    sources.dedup();
    list.extend(
        sources
            .into_iter()
            .map(|p| Removal::path("package-source", p)),
    );
    let mut databases: Vec<String> = Vec::new();
    for d in plan
        .retired
        .databases
        .iter()
        .map(String::as_str)
        .chain(facts.databases.iter().copied())
    {
        if !databases.iter().any(|n| n == d) {
            databases.push(d.to_owned());
        }
    }
    list.extend(databases.into_iter().map(|d| Removal {
        kind: "database",
        path: None,
        unit: None,
        database: Some(d),
    }));
    let present = |p: &Path| planned || exists(host, p);
    let cache = ctx.snapshot.join(PACKAGES);
    if present(&cache) {
        list.push(Removal::path("package-cache", cache));
    }
    if present(&ctx.work) {
        list.push(Removal::path("stage-files", ctx.work.clone()));
    }
    for q in quarantine {
        if present(q) {
            list.push(Removal::path("quarantine", q.clone()));
        }
    }
    Ok(list)
}

fn valid_database(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'-'))
}

/// Refuses the whole list when one removal falls on what the migration keeps.
fn check(planner: &Planner<'_>, list: &[Removal]) -> Result<()> {
    let protected = planner.protected(true);
    let account_databases: Vec<String> = planner
        .plan
        .inventory
        .accounts
        .iter()
        .flat_map(|a| a.databases.iter().map(|d| d.name.to_ascii_lowercase()))
        .collect();
    for r in list {
        if let Some(path) = &r.path {
            guard(path, &protected)?;
        }
        if let Some(unit) = &r.unit {
            for f in unit_files(planner.host, unit) {
                guard(&f, &protected)?;
            }
        }
        if let Some(db) = &r.database
            && (!valid_database(db) || account_databases.contains(&db.to_ascii_lowercase()))
        {
            return Err(LifecycleError::prerequisite(
                "INPLACE_PROTECTED_DATABASE",
                format!("the database {db} is not the old panel's own"),
            ));
        }
    }
    Ok(())
}

/// The first folder below `real` that is on another filesystem.
fn mount_below(real: &Path) -> Result<Option<PathBuf>> {
    let dev = fs::symlink_metadata(real)
        .map_err(LifecycleError::io_with(format!("read {}", real.display())))?
        .dev();
    let mut stack = vec![real.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = fs::read_dir(&dir)
            .map_err(LifecycleError::io_with(format!("read {}", dir.display())))?;
        for e in entries {
            let e = e.map_err(LifecycleError::io_with(format!("read {}", dir.display())))?;
            let meta = fs::symlink_metadata(e.path())
                .map_err(LifecycleError::io_with(format!("read {}", dir.display())))?;
            if meta.dev() != dev {
                return Ok(Some(e.path()));
            }
            if meta.is_dir() {
                stack.push(e.path());
            }
        }
    }
    Ok(None)
}

fn remove_tree(host: &dyn super::model::Host, path: &Path) -> Result<()> {
    let real = host.path(path);
    let Ok(meta) = fs::symlink_metadata(&real) else {
        return Ok(());
    };
    if !meta.is_dir() {
        return fs::remove_file(&real).map_err(LifecycleError::io_with(format!(
            "remove {}",
            path.display()
        )));
    }
    if mount_below(&real)?.is_some() {
        return Err(LifecycleError::prerequisite(
            "INPLACE_MOUNT_BELOW",
            format!("something is mounted below {}", path.display()),
        ));
    }
    fs::remove_dir_all(&real).map_err(LifecycleError::io_with(format!(
        "remove {}",
        path.display()
    )))
}

/// Takes the lines that hold the mark out of a crontab, keeping its mode and owner.
fn remove_cron_lines(host: &dyn super::model::Host, path: &Path, mark: &str) -> Result<()> {
    let real = host.path(path);
    let text = fs::read_to_string(&real)
        .map_err(LifecycleError::io_with(format!("read {}", path.display())))?;
    let kept: String = text
        .lines()
        .filter(|l| !l.contains(mark))
        .map(|l| format!("{l}\n"))
        .collect();
    if kept == text {
        return Ok(());
    }
    let meta =
        fs::metadata(&real).map_err(LifecycleError::io_with(format!("read {}", path.display())))?;
    let mut temp = real.as_os_str().to_owned();
    temp.push(".xpanel-inplace");
    let temp = PathBuf::from(temp);
    let context = || format!("write {}", path.display());
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temp)
        .and_then(|mut f| {
            use std::io::Write;
            f.write_all(kept.as_bytes())?;
            f.sync_all()
        })
        .and_then(|_| std::os::unix::fs::lchown(&temp, Some(meta.uid()), Some(meta.gid())))
        .and_then(|_| fs::set_permissions(&temp, fs::Permissions::from_mode(meta.mode() & 0o7777)))
        .and_then(|_| fs::rename(&temp, &real))
        .map_err(LifecycleError::io_with(context()))
}

fn remove(engine: &Engine<'_>, r: &Removal) -> Result<()> {
    let host = engine.host;
    match (r.kind, &r.path, &r.unit, &r.database) {
        ("unit", _, Some(unit), _) => {
            for f in unit_files(host, unit) {
                fs::remove_file(host.path(&f))
                    .map_err(LifecycleError::io_with(format!("remove {}", f.display())))?;
            }
            run_ok(host, &["systemctl", "daemon-reload"]).map(|_| ())
        }
        ("cron-lines", Some(path), _, _) => match crontab_mark(&engine.planner())? {
            Some(mark) => remove_cron_lines(host, path, &mark),
            None => Ok(()),
        },
        ("database", _, _, Some(db)) => {
            let client = if exists(host, Path::new("/usr/bin/mariadb")) {
                "mariadb"
            } else {
                "mysql"
            };
            let statement = format!("DROP DATABASE IF EXISTS `{}`", db.replace('`', "``"));
            run_ok(host, &[client, "--batch", "--execute", &statement]).map(|_| ())
        }
        (_, Some(path), _, _) => remove_tree(host, path),
        _ => Ok(()),
    }
}

/// Removes the old panel (or, with `dry_run`, only lists what it would remove). Returns the run's
/// state after the final checks, and the list.
pub fn clean(engine: &Engine<'_>, dry_run: bool) -> Result<(RunState, Vec<Removal>)> {
    let run = engine.journal.run(engine.id())?;
    match run.state {
        RunState::Verified => {}
        RunState::Cleaned => {
            return Err(LifecycleError::attention(
                "INPLACE_CLEANED",
                "the old panel is already removed",
            ));
        }
        _ => {
            return Err(LifecycleError::attention(
                "INPLACE_NOT_VERIFIED",
                "the cleanup runs only after the verification passed",
            ));
        }
    }
    let planner = engine.planner();
    let list = removals(&planner, &engine.ctx, &engine.quarantine_folders()?, false)?;
    check(&planner, &list)?;
    if dry_run {
        return Ok((RunState::Verified, list));
    }
    engine.journal.set_phase(engine.id(), Phase::Cleanup)?;
    for r in &list {
        let name = format!("remove {} {}", r.kind, r.target());
        engine.step(Phase::Cleanup, &name, &Undo::None, || {
            remove(engine, r).map(|_| None)
        })?;
    }
    let passed = engine
        .step(Phase::Cleanup, "verify-final", &Undo::None, || {
            let failures = engine.check(Pass::Final)?;
            if failures.is_empty() {
                Ok(Some("every critical check passed".to_owned()))
            } else {
                Err(LifecycleError::attention(
                    "INPLACE_VERIFY_FAILED",
                    format!("critical checks failed: {}", failures.join(", ")),
                ))
            }
        })
        .is_ok();
    let state = if passed {
        RunState::Cleaned
    } else {
        RunState::Verified
    };
    engine.journal.set_state(engine.id(), state)?;
    Ok((state, list))
}
