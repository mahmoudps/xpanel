//! Cleanup (section 18.3, phase 5): once a run is verified, removes the quarantined panel, the
//! package cache, the old panel's package sources, its lines in `/etc/rc.local`, that file where
//! the panel alone made it, its unit files, its own databases, the emptied mail stores, its system
//! users and xPanel's own files that the returns of earlier runs set aside. It never removes a
//! backup archive, MariaDB's package source, an account's database, a mail store that still holds a
//! message, letters that were never sent, a folder something is mounted below, one of a return that
//! holds anything not known as xPanel's or a package's, or a panel database whose customers' rows
//! are not carried: it lists what it keeps. Every removal is checked against what the migration
//! keeps before any is made; the final checks decide whether the run is `cleaned`.

use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::journal::Journal;
use super::machine::{Engine, Planner};
use super::model::{Host, Mapping, MappingState, Panel, Pass, Phase, Plan, RunState, Undo};
use super::panels::aapanel;
use super::panels::cyberpanel::{WATCHDOG_LINK, made_boot_file, start_line};
use super::panels::{mounts, passwd, valid_user};
use super::parts::RunCtx;
use super::snapshot::PACKAGES;
use super::system::{
    Others, Packager, START_SERVERS, START_SITES, UNIT_FOLDERS, XPANEL_START, beside_quarantine,
    exists, guard, ident, mib, others_in, run, run_ok, set_aside_list, sql, valid_database,
    valid_unit, walk,
};
use crate::error::{LifecycleError, Result};

/// One thing the cleanup removes, or keeps with its `reason`. `kind` is `unit`,
/// `boot-lines`, `link`, `database`, `package-cache`, `stage-files`, `quarantine`, `set-aside`,
/// `old-mail`, `mail-root`, `deferred`, `user` or `backup`; one of `path`, `unit`, `database` and
/// `user` names it. A dry run gives a path's size, and `others` the files a kept folder is kept for.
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
    pub user: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mib: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub others: Option<Others>,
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
            user: None,
            reason: None,
            mib: None,
            others: None,
        }
    }

    fn user(name: String) -> Self {
        Removal {
            kind: "user",
            path: None,
            unit: None,
            database: None,
            user: Some(name),
            reason: None,
            mib: None,
            others: None,
        }
    }

    fn database(name: String) -> Self {
        Removal {
            kind: "database",
            path: None,
            unit: None,
            database: Some(name),
            user: None,
            reason: None,
            mib: None,
            others: None,
        }
    }

    fn kept(self, reason: &'static str) -> Self {
        Removal {
            reason: Some(reason),
            ..self
        }
    }

    fn with(self, others: Others) -> Self {
        Removal {
            others: Some(others),
            ..self
        }
    }

    fn target(&self) -> String {
        self.path
            .as_ref()
            .map(|p| p.display().to_string())
            .or_else(|| self.unit.clone())
            .or_else(|| self.database.clone())
            .or_else(|| self.user.clone())
            .unwrap_or_default()
    }
}

/// The files that still define a unit: its own and its links in the `*.wants` and `*.requires`
/// folders.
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
            let folder = name.to_string_lossy();
            if folder.ends_with(".wants") || folder.ends_with(".requires") {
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

/// Whether a mail store still holds a customer's data: a message, which is a file in a Maildir's
/// `cur` or `new` folder, or a filter script of a mailbox whose filters the last verification does
/// not show carried.
pub(super) fn holds_mail(host: &dyn Host, root: &Path, mapping: &[Mapping]) -> Result<bool> {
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
        let filters = rel.extension().is_some_and(|x| x == "sieve");
        found |= meta.is_file() && (in_mail || (filters && !filters_carried(rel, mapping)));
        Ok(())
    })?;
    Ok(found)
}

/// Whether the last verification carried the filters and the autoresponder of the mailbox whose
/// script lies at `<domain>/<mailbox>/…`: at least one row names it, none of them `not-carried`.
fn filters_carried(script: &Path, mapping: &[Mapping]) -> bool {
    let mut parts = script.iter().filter_map(|p| p.to_str());
    let (Some(domain), Some(local)) = (parts.next(), parts.next()) else {
        return false;
    };
    let mailbox = format!("{local}@{domain}").to_lowercase();
    let mut rows = mapping
        .iter()
        .filter(|m| matches!(m.kind.as_str(), "mail-filter" | "autoresponder"))
        .filter(|m| m.subject.split(' ').next() == Some(mailbox.as_str()))
        .peekable();
    rows.peek().is_some() && rows.all(|m| m.state != MappingState::NotCarried)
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
        .copied()
        .chain(facts.named_units())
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
                user: None,
                reason: None,
                mib: None,
                others: None,
            });
        }
    }
    if plan.detection.panel == Panel::Cyberpanel {
        for file in START_FILES {
            if fs::read_to_string(host.path(Path::new(file)))
                .is_ok_and(|t| t.lines().any(start_line) || made_boot_file(&t))
            {
                list.push(Removal::path("boot-lines", file.into()));
            }
        }
        let [link, watchdog] = WATCHDOG_LINK.map(Path::new);
        if fs::read_link(host.path(link)).is_ok_and(|to| to == watchdog) {
            list.push(Removal::path("link", link.into()));
        }
    }
    if plan.detection.panel == Panel::Aapanel && !planned {
        for link in aapanel::dead_links(host, &plan.retired)? {
            list.push(Removal::path("link", link));
        }
    }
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
    let runs = Journal::open_existing(host)?.map_or(Ok(Vec::new()), |j| j.runs())?;
    for run in runs {
        for folder in beside_quarantine(host, &format!("{}.mail", run.id))? {
            if let Some(others) = others_in(host, &folder)? {
                let mail = Removal::path("old-mail", folder);
                let mail = mail.kept("letters that the old mail service had not sent");
                lists.kept.push(mail.with(others));
            }
        }
        if run.state != RunState::RolledBack {
            continue;
        }
        // What the return set aside: xPanel's files of that time, and all that had come to an old
        // path meanwhile.
        for folder in beside_quarantine(host, &format!("{}.replaced", run.id))? {
            let others = others_in(host, &folder)?;
            let aside = Removal::path("set-aside", folder);
            match others {
                Some(others) => {
                    let aside = aside.kept("it holds files that are not xPanel's own");
                    lists.kept.push(aside.with(others));
                }
                None => lists.removals.push(aside),
            }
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
        } else if planned || holds_mail(host, root, mapping)? {
            lists
                .kept
                .push(mail.kept("it still holds mail or mail filters"));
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
    // Last: the schedules and folders of these users are gone by then.
    let present = passwd(host);
    let named = match planner.packager()? {
        // dpkg refuses every package while a file setting names a user that is not there.
        Packager::Apt => {
            String::from_utf8_lossy(&run(host, &["dpkg-statoverride", "--list"])?.stdout)
                .into_owned()
        }
        Packager::Dnf => String::new(),
    };
    for user in &plan.retired.system_users {
        if !present.contains_key(user) {
            continue;
        }
        let item = Removal::user(user.clone());
        if named
            .lines()
            .any(|l| l.split(' ').take(2).any(|n| n == user))
        {
            lists
                .kept
                .push(item.kept("a file setting of the package manager names it"));
        } else {
            lists.removals.push(item);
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
    // `removals` lists a mail store only when it holds nothing of a customer any more, so neither
    // it nor an emptied mailbox folder in it is kept.
    let accounts = &planner.plan.inventory.accounts;
    let emptied = |p: &Path| {
        list.iter()
            .filter(|r| r.kind == "mail-root")
            .filter_map(|r| r.path.as_deref())
            .any(|root| {
                let mailbox = || {
                    (accounts.iter().flat_map(|a| &a.mailboxes)).any(|m| m.maildir.as_path() == p)
                };
                p == root || (p.starts_with(root) && mailbox())
            })
    };
    let mut protected = planner.protected(true);
    protected.retain(|p| exists(host, p) && !emptied(p));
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
        if let Some(user) = &r.user
            // Unlike an account's login, a service's own user may start with `_` (`_imunify`).
            && (!valid_user(user.strip_prefix('_').unwrap_or(user))
                || planner
                    .plan
                    .inventory
                    .accounts
                    .iter()
                    .any(|a| &a.user == user))
        {
            return Err(LifecycleError::prerequisite(
                "INPLACE_PROTECTED_USER",
                format!("the user {user} is not the old panel's own"),
            ));
        }
    }
    Ok(())
}

/// The first folder below `real` that something is mounted on. A bind mount has its source's
/// filesystem (a home in one of the old panel's jails), so the kernel's list is asked first.
fn mount_below(host: &dyn Host, real: &Path) -> Result<Option<PathBuf>> {
    let all = mounts(host);
    if all.is_empty() {
        return Err(LifecycleError::prerequisite(
            "INPLACE_MOUNTS_UNKNOWN",
            "the list of mounted folders (/proc/mounts) cannot be read",
        ));
    }
    let there = fs::canonicalize(real)
        .map_err(LifecycleError::io_with(format!("read {}", real.display())))?;
    if let Some(m) = all.into_iter().find(|m| host.path(m).starts_with(&there)) {
        return Ok(Some(m));
    }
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

/// Removes a file, or a folder with all it holds.
fn remove_tree(host: &dyn Host, path: &Path) -> Result<()> {
    let real = host.path(path);
    let Ok(meta) = fs::symlink_metadata(&real) else {
        return Ok(());
    };
    if meta.is_dir() && mount_below(host, &real)?.is_some() {
        return Err(LifecycleError::prerequisite(
            "INPLACE_MOUNT_BELOW",
            format!("something is mounted below {}", path.display()),
        ));
    }
    let gone = || {
        if meta.is_dir() {
            fs::remove_dir_all(&real)
        } else {
            fs::remove_file(&real)
        }
    };
    gone()
        .or_else(|e| {
            if e.kind() != ErrorKind::PermissionDenied {
                return Err(e);
            }
            // Root is refused only by `chattr +i` or `+a`, which cPanel sets on its logs.
            let name = real.to_string_lossy();
            let _ = run(host, &["chattr", "-R", "-f", "-i", "-a", name.as_ref()]);
            gone()
        })
        .map_err(LifecycleError::io_with(format!(
            "remove {}",
            path.display()
        )))
}

/// What the system runs at each start, a link on Enterprise Linux, and what root's shells do.
const START_FILES: [&str; 4] = [
    "/etc/rc.local",
    "/root/.bashrc",
    "/root/.cshrc",
    "/root/.tcshrc",
];

/// Takes the panel's lines out of one of the [`START_FILES`], or the file where the panel alone
/// made it. Written in place: the file keeps its mode, owner and SELinux type, and a link stays one.
fn remove_boot_lines(host: &dyn Host, path: &Path) -> Result<()> {
    let real = host.path(path);
    let text = fs::read_to_string(&real)
        .map_err(LifecycleError::io_with(format!("read {}", path.display())))?;
    if made_boot_file(&text) {
        return remove_tree(host, path);
    }
    let kept: String = text
        .split_inclusive('\n')
        .filter(|l| !start_line(l))
        .collect();
    fs::write(&real, kept).map_err(LifecycleError::io_with(format!("write {}", path.display())))
}

fn remove(engine: &Engine<'_>, r: &Removal) -> Result<()> {
    let host = engine.host;
    if let Some(user) = &r.user {
        // Without `-r`: such a user's home is an account's folder.
        if passwd(host).contains_key(user) {
            run_ok(host, &["userdel", user])?;
        }
        return Ok(());
    }
    match (r.kind, &r.path, &r.unit, &r.database) {
        ("unit", _, Some(unit), _) => {
            // `/lib` is a link to `/usr/lib`, so one file can be listed twice.
            for f in unit_files(host, unit) {
                remove_tree(host, &f)?;
            }
            run_ok(host, &["systemctl", "daemon-reload"]).map(|_| ())
        }
        ("boot-lines", Some(path), _, _) => remove_boot_lines(host, path),
        ("set-aside", Some(path), _, _) => {
            remove_tree(host, path)?;
            // `<run>.replaced` and its list `<run>.replaced.list`.
            let run = path.file_stem().unwrap_or_default().to_string_lossy();
            remove_tree(host, &set_aside_list(&run))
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
    let mut lists = removals(
        &planner,
        &engine.ctx,
        &engine.quarantine_folders()?,
        false,
        &mapping,
    )?;
    check(&planner, &lists.removals)?;
    if dry_run {
        for r in &mut lists.removals {
            if let Some(path) = r.path.as_deref().filter(|p| exists(engine.host, p)) {
                r.mib = Some(mib(engine.host, path)?).filter(|m| *m > 0);
            }
        }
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
