//! Cleanup (section 18.3, phase 5): once a run is verified, removes the quarantined panel, the
//! package cache, the old panel's package sources, its lines in root's schedule, its unit files,
//! its own databases and the emptied mail stores. It never removes a backup archive, MariaDB's
//! package source, an account's database, a mail store that still holds a message, or a panel
//! database whose customers' rows are not carried: it lists what it keeps. Every removal is checked
//! against what the migration keeps before any is made; the final checks decide whether the run is
//! `cleaned`.

use std::fs;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::machine::{Engine, Planner};
use super::model::{Host, Mapping, MappingState, Pass, Phase, Plan, Retired, RunState, Undo};
use super::parts::RunCtx;
use super::snapshot::PACKAGES;
use super::system::{
    ROOT_CRONTABS, START_SERVERS, START_SITES, UNIT_FOLDERS, XPANEL_START, exists, expand, guard,
    ident, is_database_server_source, run_ok, sql, valid_database, valid_unit, walk,
};
use crate::error::{LifecycleError, Result};

/// One thing the cleanup removes, or keeps with its `reason`. `kind` is `unit`, `cron-lines`,
/// `package-source`, `database`, `package-cache`, `stage-files`, `quarantine`, `mail-root` or
/// `backup`; one of `path`, `unit` and `database` names it.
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
}

/// What the cleanup removes, in order, and what it keeps.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Lists {
    pub removals: Vec<Removal>,
    pub kept: Vec<Removal>,
}

impl Removal {
    fn path(kind: &'static str, path: PathBuf) -> Self {
        Removal {
            kind,
            path: Some(path),
            unit: None,
            database: None,
            reason: None,
        }
    }

    fn database(name: String) -> Self {
        Removal {
            kind: "database",
            path: None,
            unit: None,
            database: Some(name),
            reason: None,
        }
    }

    fn kept(self, reason: &'static str) -> Self {
        Removal {
            reason: Some(reason),
            ..self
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

/// The files that still define a unit: its own and its links in `*.wants` folders.
fn unit_files(host: &dyn Host, unit: &str) -> Vec<PathBuf> {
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

/// Whether a mail store still holds a message: a file in a Maildir's `cur` or `new` folder.
fn holds_mail(host: &dyn Host, root: &Path) -> Result<bool> {
    let real = host.path(root);
    if fs::symlink_metadata(&real).is_err() {
        return Ok(false);
    }
    let mut found = false;
    walk(&real, |rel, meta| {
        let in_mail = rel
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|n| n == "cur" || n == "new");
        found |= meta.is_file() && in_mail;
        Ok(())
    })?;
    Ok(found)
}

/// Whether the last verification carried a panel database's customers' rows: at least one row
/// whose source is the database or one of its tables, none of them `not-carried`.
fn rows_carried(database: &str, mapping: &[Mapping]) -> bool {
    let table = format!("{database}.");
    let rows: Vec<&Mapping> = mapping
        .iter()
        .filter(|m| {
            m.source
                .as_deref()
                .is_some_and(|s| s == database || s.starts_with(&table))
        })
        .collect();
    !rows.is_empty() && rows.iter().all(|m| m.state != MappingState::NotCarried)
}

/// What the cleanup removes, in the order it removes it, and what it keeps. `mapping` is the last
/// verification's report. A dry run of `apply` lists the run's own folders as the run would have
/// made them (`planned`).
pub fn removals(
    planner: &Planner<'_>,
    ctx: &RunCtx,
    quarantine: &[PathBuf],
    planned: bool,
    mapping: &[Mapping],
) -> Result<Lists> {
    let (host, plan, facts) = (planner.host, planner.plan, planner.facts()?);
    let mut lists = Lists::default();
    let list = &mut lists.removals;
    let mut units: Vec<String> = Vec::new();
    for u in facts
        .monitor_units
        .iter()
        .chain(facts.units)
        .copied()
        .chain(plan.retired.units.iter().map(String::as_str))
    {
        // The servers xPanel runs now keep their units, whoever installed them first.
        let served = START_SERVERS.contains(&u) || START_SITES.contains(&u);
        if !units.iter().any(|n| n == u) && !served && !XPANEL_START.contains(&u) {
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
                reason: None,
            });
        }
    }
    for tab in ROOT_CRONTABS {
        let path = Path::new(tab);
        if fs::read_to_string(host.path(path))
            .is_ok_and(|t| t.lines().any(|l| plan.retired.panel_cron(l)))
        {
            list.push(Removal::path("cron-lines", path.to_path_buf()));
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
    for d in databases {
        let customers = plan.retired.customer_databases.iter().any(|c| c == &d);
        if customers && !rows_carried(&d, mapping) {
            lists
                .kept
                .push(Removal::database(d).kept("its customers' rows are not shown carried"));
        } else {
            lists.removals.push(Removal::database(d));
        }
    }
    let list = &mut lists.removals;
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
    for root in &plan.mail_roots {
        if !exists(host, root) {
            continue;
        }
        let mail = Removal::path("mail-root", root.clone());
        if guard(root, &[]).is_err() {
            // A folder of the system such as `/var/mail` stays; the adoption emptied it.
            lists.kept.push(mail.kept("it is a folder of the system"));
        } else if planned || holds_mail(host, root)? {
            lists.kept.push(mail.kept("it still holds mail"));
        } else {
            lists.removals.push(mail);
        }
    }
    for backup in &plan.backups {
        if exists(host, backup) {
            lists.kept.push(
                Removal::path("backup", backup.clone()).kept("a backup archive is never removed"),
            );
        }
    }
    for d in &plan.retired.deferred {
        if !exists(host, &d.path) {
            continue;
        }
        let item = Removal::path("deferred", d.path.clone());
        match deferred_wait(host, plan, mapping, &d.after, planned) {
            Some(reason) => lists.kept.push(item.kept(reason)),
            None => lists.removals.push(item),
        }
    }
    Ok(lists)
}

/// Why a folder the plan retires only after something else is not removed yet; None once it may
/// be: its sites' logs are renamed out of it (`log`), or the webmail and address books it held
/// are carried (`webmail`).
fn deferred_wait(
    host: &dyn Host,
    plan: &Plan,
    mapping: &[Mapping],
    after: &str,
    planned: bool,
) -> Option<&'static str> {
    match after {
        "log" => {
            let left = plan
                .inventory
                .accounts
                .iter()
                .flat_map(|a| &a.logs)
                .any(|l| exists(host, l));
            (planned || left).then_some("it still holds sites' logs")
        }
        "webmail" => {
            let lost = mapping.iter().any(|m| {
                matches!(m.kind.as_str(), "webmail" | "dav") && m.state == MappingState::NotCarried
            });
            (planned || lost).then_some("its webmail data is not shown carried")
        }
        _ => Some("the plan names nothing that lets it go"),
    }
}

/// Refuses the whole list when one removal falls on what the migration keeps.
fn check(planner: &Planner<'_>, list: &[Removal]) -> Result<()> {
    let host = planner.host;
    // Removing a path can harm only what is there: a mailbox the cutover moved away is not.
    let mut protected = planner.protected(true);
    protected.retain(|p| exists(host, p));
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
            if r.kind == "package-source" && is_database_server_source(host, path) {
                return Err(LifecycleError::prerequisite(
                    "INPLACE_PROTECTED_SOURCE",
                    format!(
                        "{} is the database server's package source, which the server keeps",
                        path.display()
                    ),
                ));
            }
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

fn remove_tree(host: &dyn Host, path: &Path) -> Result<()> {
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
fn remove_cron_lines(host: &dyn Host, path: &Path, retired: &Retired) -> Result<()> {
    let real = host.path(path);
    let text = fs::read_to_string(&real)
        .map_err(LifecycleError::io_with(format!("read {}", path.display())))?;
    let kept: String = text
        .lines()
        .filter(|l| !retired.panel_cron(l))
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
        ("cron-lines", Some(path), _, _) => {
            remove_cron_lines(host, path, &engine.planner().plan.retired)
        }
        ("database", _, _, Some(db)) => {
            sql(host, &format!("DROP DATABASE IF EXISTS {};\n", ident(db))).map(|_| ())
        }
        (_, Some(path), _, _) => remove_tree(host, path),
        _ => Ok(()),
    }
}

/// Removes the old panel (or, with `dry_run`, only lists what it would remove). Returns the run's
/// state after the final checks, and the lists.
pub fn clean(engine: &Engine<'_>, dry_run: bool) -> Result<(RunState, Lists)> {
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
    let mapping = engine.journal.mapping(engine.id())?;
    let lists = removals(
        &planner,
        &engine.ctx,
        &engine.quarantine_folders()?,
        false,
        &mapping,
    )?;
    check(&planner, &lists.removals)?;
    if dry_run {
        return Ok((RunState::Verified, lists));
    }
    engine.journal.set_phase(engine.id(), Phase::Cleanup)?;
    for r in &lists.removals {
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
    Ok((state, lists))
}
