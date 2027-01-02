//! Rollback (section 18.5): each step's undo, newest first, then the `before` checks taken again.
//! The run reads `rollback-failed` while it runs, so a rollback that stops part-way says so.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use super::journal::StepRow;
use super::machine::{Engine, PACKAGES_AHEAD, SETTINGS_STEP, serves, to_json};
use super::model::{DatabaseMove, Host, Notice, Panel, Pass, Phase, RunState, StepState, Undo};
use super::panels::{cloudpanel, cyberpanel, stack};
use super::system::{
    INSTALL_LEAVES, Packager, RPM_KEY, UnitState, XPANEL_START, exists, is_database_unit,
    is_setting, is_trigger_unit, loaded_units, needed_anew, put_links, quota_file,
    relink_alternatives, run, run_input, run_ok, say, set_aside, settle, sign_in_note, sql,
    unit_state, valid_unit, xpanel_paths,
};
use super::{built, database, later, restart, snapshot};
use crate::error::{LifecycleError, Result};
use crate::safe_path;
use crate::units::{COORDINATOR_UNIT_NAMES, MANAGED_UNIT_NAMES};

const HOSTNAME: &str = "/etc/hostname";
/// The step that compares the packages after a rollback, and the code of its notice.
pub const VERSIONS: &str = "package-versions";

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
    snapshot::give_reserve(engine.host);
    snapshot::verify(
        engine.host,
        &engine.ctx.snapshot,
        &journal.snapshot_files(id)?,
    )?;
    journal.set_state(id, RunState::RollbackFailed)?;
    restart::keep(engine.host, id);
    sign_in_note(engine.host, true);
    let mut left = Vec::new();
    let mut stopped = false;
    for step in &way_back(journal.steps(id)?) {
        if step.undo == Undo::None
            || !matches!(
                step.state,
                StepState::Started | StepState::Done | StepState::Failed
            )
        {
            continue;
        }
        say(engine.host, &format!("back: {}", step.name));
        match undo(engine, &step.undo) {
            // The step that ended the run still says why.
            Ok(()) => {
                settle(engine.host);
                journal.set_step(
                    id,
                    &step.name,
                    StepState::Undone,
                    None,
                    step.error
                        .as_deref()
                        .filter(|e| !e.starts_with("rollback: ")),
                )?;
            }
            Err(e) => {
                say(engine.host, &format!("back: {} failed: {e}", step.name));
                journal.set_step(
                    id,
                    &step.name,
                    StepState::Failed,
                    None,
                    Some(&format!("rollback: {e}")),
                )?;
                left.push(step.name.clone());
                // Nothing may start on the old place of the data, and no package go, without it.
                stopped = matches!(step.undo, Undo::Install | Undo::DatabaseData { .. })
                    && data_waits(engine)?;
                if stopped {
                    say(
                        engine.host,
                        "the way back stops here: the data of the old database server is not in its place yet, and every step before this one waits for it",
                    );
                    break;
                }
            }
        }
    }
    let differ = if stopped {
        Vec::new()
    } else {
        later::unmark(engine.host)?;
        compare_versions(engine)?;
        engine.check(Pass::BeforeAgain)?
    };
    let state = if left.is_empty() && differ.is_empty() {
        RunState::RolledBack
    } else {
        RunState::RollbackFailed
    };
    journal.set_state(id, state)?;
    if state == RunState::RolledBack {
        engine.drop_stage();
    }
    sign_in_note(engine.host, state != RunState::RolledBack);
    Ok(state)
}

/// The run's steps in the order their undoes run: newest first, but the packages fetched ahead go
/// before the settings come back and the old panel starts. rpm takes a settings file away with the
/// package that owns it, one too that the server had without that package.
fn way_back(mut steps: Vec<StepRow>) -> Vec<StepRow> {
    steps.reverse();
    let at = |name: &str| steps.iter().position(|s| s.name == name);
    if let (Some(settings), Some(ahead)) = (at(SETTINGS_STEP), at(PACKAGES_AHEAD))
        && settings < ahead
    {
        steps[settings..=ahead].rotate_right(1);
    }
    steps
}

/// Names the packages that are not back at their version: a source drops the older one of its own
/// packages, and a kernel the server may run on stays.
fn compare_versions(engine: &Engine<'_>) -> Result<()> {
    let packager = engine.planner().packager()?;
    let other = snapshot::other_versions(engine.host, &engine.ctx.snapshot, packager)?;
    let notice = (!other.is_empty()).then(|| Notice {
        code: VERSIONS.into(),
        message: format!(
            "these packages are not at the version they had before the run: {}",
            other.join(", ")
        ),
        subject: None,
    });
    let (journal, id) = (engine.journal, engine.id());
    journal.begin(id, Phase::Cutover, VERSIONS, &Undo::None)?;
    let list = to_json(&notice.into_iter().collect::<Vec<_>>())?;
    journal.finish(id, VERSIONS, Some(&list))
}

fn undo(engine: &Engine<'_>, undo: &Undo) -> Result<()> {
    let (host, dir, id) = (engine.host, &engine.ctx.snapshot, engine.id());
    match undo {
        Undo::None => Ok(()),
        Undo::Rename { from, to } => rename_back(engine, from, to),
        Undo::Restore { paths } => {
            snapshot::restore(host, dir, id, paths)?;
            // The running name is the management name after a restart, and no longer resolves.
            let name = Path::new(HOSTNAME);
            if paths.iter().any(|p| name.starts_with(p)) && host.path(name).exists() {
                run_ok(host, &["hostname", "-F", HOSTNAME])?;
            }
            relink_alternatives(host)
        }
        Undo::Units { units } => {
            // The package that went last made the list of libraries without those of the old panel.
            let retired = &engine.run.plan.retired.paths;
            if retired.iter().any(|p| p.starts_with("/etc/ld.so.conf.d")) {
                run_ok(host, &["ldconfig"])?;
            }
            let mut restored = restore_units(engine, units);
            if engine.run.plan.detection.panel == Panel::Cloudpanel {
                let accounts = &engine.run.plan.inventory.accounts;
                restored = restored.and(cloudpanel::start_applications(host, accounts));
            }
            // Written for CyberPanel only.
            match fs::read_to_string(host.path(&dir.join(snapshot::WATCHDOGS))) {
                Ok(watchdogs) => restored.and(cyberpanel::start_watchdogs(host, &watchdogs)),
                Err(_) => restored,
            }
        }
        Undo::Packages { .. } => {
            let packager = engine.planner().packager()?;
            if packager == Packager::Apt && engine.run.plan.detection.built_database.is_some() {
                snapshot::drop_newer_database(host, dir)?;
            }
            snapshot::return_packages(host, dir, engine.id(), packager)?;
            // One the install or the system's own update took away, which no snapshot holds.
            let before = snapshot::recorded_packages(host, dir)?;
            let gone = || -> Result<Vec<String>> {
                let now = packager.records(host)?;
                let gone = before.iter().filter(|p| p.1 && !now.contains(p));
                Ok(gone.map(|(name, _)| name.clone()).collect())
            };
            snapshot::return_lost(host, dir, packager, &gone()?)?;
            let running = fs::read_to_string(host.path(Path::new("/proc/sys/kernel/osrelease")))
                .unwrap_or_default();
            let mut gone = gone()?;
            gone.retain(|name| !other_kernel(name, running.trim()));
            if gone.is_empty() {
                return Ok(());
            }
            Err(LifecycleError::attention(
                "INPLACE_PACKAGES_LOST",
                format!("not installed again: {}", gone.join(", ")),
            ))
        }
        Undo::Owners { paths } => {
            let steps = engine.journal.steps(engine.id())?;
            let paths: Vec<_> = (paths.iter())
                .map(|p| (recorded_as(&steps, p), p.clone()))
                .collect();
            snapshot::restore_owners(host, dir, &paths)
        }
        Undo::Install => remove_install(engine),
        // Its links last: the packages' alternatives take what lies in their place with them.
        Undo::PackagesAhead { links } => {
            let packager = engine.planner().packager()?;
            // An entry of the server's own for a source that xPanel adds was switched off.
            let sources = match packager {
                Packager::Dnf => DNF_SOURCES.map(PathBuf::from).to_vec(),
                Packager::Apt => vec!["/etc/apt".into()],
            };
            // The older versions come from the sources and the module streams the server had.
            snapshot::restore(host, dir, id, &sources)?;
            let raised = snapshot::other_versions(host, dir, packager)?;
            remove_installed(engine)?;
            snapshot::restore(host, dir, id, &sources)?;
            // A run that ended here changed no other setting, but its packages took theirs along, and
            // a server that was not stopped runs on without them.
            snapshot::restore_gone(host, dir, id)?;
            let steps = engine.journal.steps(id)?;
            if !raised.is_empty() && !steps.iter().any(|s| matches!(s.undo, Undo::Units { .. })) {
                let names = raised.iter().filter_map(|p| p.split(' ').next());
                restore_units(
                    engine,
                    &names.map(|n| format!("{n}.service")).collect::<Vec<_>>(),
                )?;
            }
            put_links(host, links)
        }
        Undo::DatabaseData { from, to } => {
            built::give_back(host, engine.planner().packager()?, id, from, to)
        }
        Undo::Adoption { account, change } => {
            engine.parts.unadopt(host, &engine.ctx, account, change)
        }
        Undo::Database(m) => undo_database(engine, m),
        Undo::DatabaseUsers => snapshot::restore_database_users(host, dir),
        Undo::State { account } => {
            engine.parts.unstate(host, &engine.ctx, account)?;
            // The first account is the last to go: one apply takes them all off the host.
            let steps = engine.journal.steps(id)?;
            let mut accounts = steps
                .iter()
                .filter(|s| matches!(s.undo, Undo::State { .. }));
            let last = accounts.next().is_some_and(|s| s.undo == *undo);
            if last && steps.iter().any(serves) {
                let accounts = &engine.run.plan.inventory.accounts;
                if let Err(e) = later::answer_return(host, &engine.ctx, accounts) {
                    say(
                        host,
                        &format!("the sites do not say \"later\" on the way back: {e}"),
                    );
                }
                engine.parts.withdraw(host, &engine.ctx)?;
            }
            Ok(())
        }
    }
}

/// Where dnf keeps its package sources, the module streams chosen and the keys.
const DNF_SOURCES: [&str; 3] = ["/etc/yum.repos.d", "/etc/dnf/modules.d", "/etc/pki/rpm-gpg"];

/// Whether the run took over the data of a database server the panel built, and that server cannot
/// have it back yet.
fn data_waits(engine: &Engine<'_>) -> Result<bool> {
    for step in engine.journal.steps(engine.id())? {
        if let Undo::DatabaseData { from, to } = &step.undo
            && built::waits(engine.host, from, to)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether a package belongs to one kernel release, and not to the one the server runs. A package
/// that names no release (`linux-image-virtual`, which brings the updates) belongs to none.
fn other_kernel(package: &str, running: &str) -> bool {
    // `6.8.0-147` of `linux-image-6.8.0-147-generic`, `6.12.48+deb13` of Debian's.
    fn release(name: &str) -> Option<(&str, Option<&str>)> {
        let mut parts = name.split('-').skip_while(|p| {
            !p.starts_with(|c: char| c.is_ascii_digit()) || p.matches('.').count() < 2
        });
        let version = parts.next()?;
        let build = parts.next().filter(|p| p.parse::<u32>().is_ok());
        Some((version, build))
    }
    package.starts_with("linux-")
        && release(running).is_some_and(|now| release(package).is_some_and(|r| r != now))
}

/// Where the snapshot recorded what now lies at `path`: before the run's renames moved it.
fn recorded_as(steps: &[StepRow], path: &Path) -> PathBuf {
    let mut best: Option<(&PathBuf, &PathBuf)> = None;
    for step in steps {
        if let Undo::Rename { from, to } = &step.undo
            && path.starts_with(to)
            && best
                .as_ref()
                .is_none_or(|(_, t)| to.as_os_str().len() > t.as_os_str().len())
        {
            best = Some((from, to));
        }
    }
    match best {
        Some((from, to)) => from.join(path.strip_prefix(to).unwrap_or(Path::new(""))),
        None => path.to_path_buf(),
    }
}

/// Puts a database the adoption moved back under its old name, as the adoption's own put-back
/// does it ([`database::put_back`]); the new database is dropped once no table of its own is left.
/// Run again, it does only what is left.
fn undo_database(engine: &Engine<'_>, m: &DatabaseMove) -> Result<()> {
    let host = engine.host;
    let refused = |e: xpanel_core::XpanelError| {
        LifecycleError::attention("INPLACE_DATABASE_NOT_PUT_BACK", e.message)
    };
    let query = database::tables_query(m).map_err(refused)?;
    let now = database::tables_of(m, &sql(host, &query)?);
    for input in database::put_back(m, &now).map_err(refused)? {
        sql(host, &input)?;
    }
    let after = database::tables_of(m, &sql(host, &query)?);
    sql(host, &database::drop_moved(m, &after).map_err(refused)?).map(|_| ())
}

/// Renames `to` back to `from`. What a reinstalled package put at `from` meanwhile is set aside.
fn rename_back(engine: &Engine<'_>, from: &Path, to: &Path) -> Result<()> {
    let host = engine.host;
    if !exists(host, to) {
        if exists(host, from) || is_setting(from) {
            return Ok(());
        }
        return Err(LifecycleError::attention(
            "INPLACE_UNDO_LOST",
            format!("neither {} nor {} is there", from.display(), to.display()),
        ));
    }
    if exists(host, from) {
        set_aside(host, engine.id(), from)?;
    }
    let moved = safe_path::entry(&host.path(to), false).and_then(|(_to_dir, now)| {
        let (_from_dir, old) = safe_path::entry(&host.path(from), true)?;
        fs::rename(now, old)
    });
    moved.map_err(LifecycleError::io_with(format!(
        "move {} back to {}",
        to.display(),
        from.display()
    )))
}

/// Sets each unit back as `units.json` recorded it: enabled or not, running or not. A unit that
/// was not there is stopped and disabled. One that fails keeps none of the others down.
fn restore_units(engine: &Engine<'_>, units: &[String]) -> Result<()> {
    let host = engine.host;
    let recorded = snapshot::units(host, &engine.ctx.snapshot)?;
    run_ok(host, &["systemctl", "daemon-reload"])?;
    let mut failed = None;
    for name in units {
        if let Some(was) = recorded.iter().find(|r| &r.unit == name)
            && let Err(e) = restore_unit(host, name, was)
        {
            failed.get_or_insert(e);
        }
    }
    failed.map_or(Ok(()), Err)
}

fn restore_unit(host: &dyn Host, name: &str, was: &UnitState) -> Result<()> {
    let mut now = unit_state(host, name)?;
    // A mask the run left (the installer's runtime one through the package install, a
    // package script's) goes first: a masked unit is neither enabled nor started.
    if now.enabled.starts_with("masked") && now.enabled != was.enabled {
        if now.enabled == "masked-runtime" {
            run_ok(host, &["systemctl", "unmask", "--runtime", name])?;
        } else {
            run_ok(host, &["systemctl", "unmask", name])?;
        }
        now = unit_state(host, name)?;
    }
    if !was.loaded() {
        if now.loaded() {
            if now.running() {
                run_ok(host, &["systemctl", "stop", name])?;
            }
            if now.is_enabled() {
                run_ok(host, &["systemctl", "disable", name])?;
            }
        }
        return Ok(());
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
    if was.running() && (is_database_unit(name) || is_trigger_unit(name)) {
        // The database server is never restarted: it kept running through the cutover.
        if !now.running() {
            run_ok(host, &["systemctl", "start", name])?;
        }
    } else if was.running() {
        run_ok(host, &["systemctl", "restart", name])?;
    } else if now.running() {
        run_ok(host, &["systemctl", "stop", name])?;
    }
    if was.active == "active" && !unit_state(host, name)?.running() {
        // After a power cut a program can take the process of its old number for itself and end
        // with success. Its stop clears that number, so the second start is a real one.
        run_ok(host, &["systemctl", "start", name])?;
        if !unit_state(host, name)?.running() {
            return Err(LifecycleError::attention(
                "INPLACE_UNIT_NOT_RUNNING",
                format!("{name} ran before the conversion and does not stay running now"),
            ));
        }
    }
    Ok(())
}

/// Stops and disables xPanel's units and every other unit the server lacked, then sets aside its
/// unit files, its links in `/usr/local/bin` and what it put in the system's folders, turns off
/// the disk quotas it turned on, sets back the kernel settings it changed, takes away the packages
/// it installed with what they leave, and sets back the folders whose mode it changed or that it
/// made.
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
                // A template is no unit: `systemctl` refuses it, and its instances are listed below.
                if !name.contains("@.") && valid_unit(&name).is_ok() && !names.contains(&name) {
                    names.push(name);
                }
            }
        }
    }
    // The unit this rollback runs in, the panel's own terminal for one, stays: stopping it would
    // end the rollback half way.
    let own = fs::read_to_string(host.path(Path::new("/proc/self/cgroup"))).unwrap_or_default();
    for name in loaded_units(host, "xpanel*")? {
        if !names.contains(&name) && !own.split(['/', '\n']).any(|part| part == name) {
            names.push(name);
        }
    }
    files.sort();
    // A slice goes last: stopping it stops what runs in it.
    names.sort_by_key(|n| n.ends_with(".slice"));
    for name in &names {
        // One that runs on after its unit file went is not loaded, and still has to stop.
        let state = unit_state(host, name)?;
        if state.running() {
            run_ok(host, &["systemctl", "stop", name])?;
        }
        if state.is_enabled() {
            run_ok(host, &["systemctl", "disable", name])?;
        }
    }
    stop_added_units(engine)?;
    // Before nginx's folder leaves or an nginx of the old panel reads it. One that runs on, as the
    // old panel had it, says "later" until it starts again with its own settings.
    let keys = later::drop_keys(host);
    // Before the packages go: the purge of a database server's removes its data folder.
    for step in engine.journal.steps(engine.id())? {
        if let Undo::DatabaseData { from, to } = &step.undo {
            built::give_back(host, engine.planner().packager()?, engine.id(), from, to)?;
        }
    }
    // An enabled unit whose file went first leaves its link: `disable` no longer finds it.
    if let Ok(entries) = fs::read_dir(host.path(unit_dir)) {
        for wants in entries.flatten() {
            let folder = wants.file_name().to_string_lossy().into_owned();
            let links = fs::read_dir(wants.path()).into_iter().flatten().flatten();
            files.extend(
                links
                    .filter(|l| l.file_name().to_string_lossy().starts_with("xpanel"))
                    .filter(|_| folder.ends_with(".wants") || folder.ends_with(".requires"))
                    .map(|l| unit_dir.join(&folder).join(l.file_name())),
            );
        }
    }
    let bin = Path::new("/usr/local/bin");
    if let Ok(entries) = fs::read_dir(host.path(bin)) {
        for e in entries.flatten() {
            let link = fs::read_link(e.path()).is_ok_and(|t| t.starts_with("/opt/xpanel"));
            // `php`, which the agent writes to run the server's default version.
            let mut head = [0; b"#!/bin/sh\n# Managed by xPanel".len()];
            let read = fs::File::open(e.path()).and_then(|mut f| f.read_exact(&mut head));
            if link || (read.is_ok() && head == *b"#!/bin/sh\n# Managed by xPanel") {
                files.push(bin.join(e.file_name()));
            }
        }
    }
    files.extend(xpanel_paths(host));
    for path in files {
        if exists(host, &path) {
            set_aside(host, engine.id(), &path)?;
        }
    }
    run_ok(host, &["systemctl", "daemon-reload"])?;
    stop_quotas(engine)?;
    // The kernel keeps them until the next restart, whatever the files say.
    for setting in snapshot::kernel_before(host, &engine.ctx.snapshot)? {
        run_ok(host, &["sysctl", "-q", "-w", &setting])?;
    }
    remove_installed(engine)?;
    let accounts = engine.run.plan.inventory.accounts.iter();
    let leaves = INSTALL_LEAVES.iter().map(PathBuf::from);
    for path in leaves.chain(accounts.flat_map(snapshot::application_leaves)) {
        if exists(host, &path) && snapshot::lacked(host, &engine.ctx.snapshot, &path)? {
            set_aside(host, engine.id(), &path)?;
        }
    }
    snapshot::restore_folders(host, &engine.ctx.snapshot)?;
    keys.map(|_| ())
}

/// Turns off the user quotas xPanel's quota setup turned on, while the tool is still installed:
/// `/etc/fstab` without its options counts from the next restart only, and until then the accounts
/// would be held to xPanel's limits. Quotas the server had stay on.
fn stop_quotas(engine: &Engine<'_>) -> Result<()> {
    let host = engine.host;
    let file = quota_file(host)?;
    if !exists(host, &file) || !snapshot::lacked(host, &engine.ctx.snapshot, &file)? {
        return Ok(());
    }
    let mount = file.parent().unwrap_or(Path::new("/")).to_string_lossy();
    run_ok(host, &["quotaoff", "--user", &mount])?;
    // Quotas that are off hold nobody, and `/etc/fstab` leaves the option out at the next restart:
    // util-linux 2.39 drops the `=` of an empty value, which the kernel then refuses.
    let _ = run(host, &["mount", "-o", "remount,usrjquota=", &mount])?;
    set_aside(host, engine.id(), &file)
}

/// Stops and disables each recorded unit the server lacked before the run, while its unit file is
/// still there: the purge of its package removes the file, and a server its package's scripts
/// left running (PowerDNS on Ubuntu 22.04) would run on without a unit, holding its ports. The
/// firewall's unit too: once xPanel's drop-in for it is gone, a stop empties the tables of ufw and
/// of every other program.
fn stop_added_units(engine: &Engine<'_>) -> Result<()> {
    let host = engine.host;
    for was in snapshot::units(host, &engine.ctx.snapshot)? {
        if was.loaded() && was.unit != "nftables.service" {
            continue;
        }
        let now = unit_state(host, &was.unit)?;
        if now.running() && !was.running() {
            run_ok(host, &["systemctl", "stop", &was.unit])?;
        }
        if now.is_enabled() && !was.is_enabled() {
            run_ok(host, &["systemctl", "disable", &was.unit])?;
        }
    }
    Ok(())
}

/// Takes away each package the run installed, as the snapshot's package list shows: with its
/// settings files where the server held no trace of it, else as it was left. The old panel's
/// packages then install again where xPanel's servers held their place (Postfix for Exim,
/// Pure-FTPd for vsftpd). The database server's packages stay: it runs through the rollback. A
/// signing key the run made rpm trust goes too; dnf does not list those.
///
/// What the install only brought to a newer version goes back in between: dpkg refuses the older
/// one beside a package it breaks (Ubuntu's php-common and PHP 8.0), and what only the newer one
/// needed can go once it is gone.
fn remove_installed(engine: &Engine<'_>) -> Result<()> {
    take_brought(engine)?;
    let packager = engine.planner().packager()?;
    if packager == Packager::Apt {
        snapshot::set_sources_aside(engine.host, &engine.ctx.snapshot, engine.id())?;
    }
    snapshot::return_versions(engine.host, &engine.ctx.snapshot, packager)?;
    take_brought(engine)
}

/// Takes away each package the snapshot's list lacks and no other one needs anew. A database
/// server's stays, except the one that took the place of a server the panel built.
fn take_brought(engine: &Engine<'_>) -> Result<()> {
    let host = engine.host;
    if data_waits(engine)? {
        return Err(LifecycleError::attention(
            "INPLACE_DATABASE_AWAY",
            "no package goes while the data of the old database server is not back in its place",
        ));
    }
    let replaced = engine.run.plan.detection.built_database.is_some();
    let before = snapshot::recorded_packages(host, &engine.ctx.snapshot)?;
    let packager = engine.planner().packager()?;
    let (mut purge, mut leave) = (Vec::new(), Vec::new());
    for (name, installed) in packager.records(host)? {
        if stack::kept(&name) && !replaced {
            continue;
        }
        match before.iter().find(|(n, _)| *n == name) {
            Some((_, false)) if installed => leave.push(name),
            Some(_) => {}
            // Of one whose purge was cut off the settings files are left.
            None => purge.push(name),
        }
    }
    let (keys, mut purge): (Vec<String>, Vec<String>) =
        purge.into_iter().partition(|n| n.starts_with(RPM_KEY));
    let names = [&leave[..], &purge].concat();
    let needs = snapshot::recorded_needs(host, &engine.ctx.snapshot)?;
    let stay = needed_anew(&needs, &packager.needs(host)?, &names);
    leave.retain(|n| !stay.contains(n));
    purge.retain(|n| !stay.contains(n));
    // The purge of a database server asks whether the data goes too, and an old answer may say yes.
    let keep: String = (purge.iter())
        .filter(|n| packager == Packager::Apt && n.starts_with("mariadb-server"))
        .map(|n| format!("{n} {n}/postrm_remove_databases boolean false\n"))
        .collect();
    if !keep.is_empty() {
        run_input(host, &["debconf-set-selections"], keep.as_bytes())?;
    }
    packager.take_back(host, &leave, "--remove")?;
    packager.take_back(host, &purge, "--purge")?;
    packager.erase(host, &keys)
}

#[cfg(test)]
mod tests {
    use super::other_kernel;

    #[test]
    fn only_a_package_of_a_kernel_the_server_does_not_run_may_stay_away() {
        for (package, running, other) in [
            ("linux-image-6.8.0-147-generic", "6.8.0-155-generic", true),
            ("linux-tools-6.8.0-147", "6.8.0-155-generic", true),
            ("linux-hwe-6.8-headers-6.8.0-57", "6.8.0-155-generic", true),
            ("linux-headers-6.8.0-155", "6.8.0-155-generic", false),
            ("linux-image-virtual", "6.8.0-155-generic", false),
            ("linux-libc-dev", "6.8.0-155-generic", false),
            (
                "linux-headers-6.12.48+deb13-common",
                "6.12.48+deb13-amd64",
                false,
            ),
            (
                "linux-image-6.12.41+deb13-amd64",
                "6.12.48+deb13-amd64",
                true,
            ),
            ("php-6.8.0-147", "6.8.0-155-generic", false),
            ("linux-image-6.8.0-147-generic", "", false),
        ] {
            assert_eq!(other_kernel(package, running), other, "{package} {running}");
        }
    }
}
