//! The phases of a run in order, each a journal step with its undo (section 18.3): preflight,
//! snapshot, stage, cutover, verify. A resumed run walks the same steps and skips each one done; a
//! dry run walks the same plan and prints each action instead of taking it.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use super::journal::{Journal, RunOptions, RunRow, StepRow, plan_json};
use super::model::Pass;
use super::model::{
    Account, CheckState, Host, Mapping, Panel, PanelFacts, Phase, Plan, RunState, StepState, Undo,
};
use super::panels::valid_user;
use super::parts::{Adoption, AdoptionList, Parts, RunCtx};
use super::system::{
    CRON_SPOOL, DATA_PATHS, DATABASE_STOP, DNF_CONFIG, DNS_UNITS, FTP_UNITS, JOURNAL_DIR,
    JOURNAL_FILE, MAIL_QUEUE, MAIL_UNITS, MYSQL_DATA, PROGRAM_STOP, Packager, QUARANTINE_BASE,
    ROOT_CRONTABS, ROOT_SHELL_FILES, SCHEDULER_UNITS, SETTINGS, SHELL_FILES, SNAPSHOT_BASE,
    SSHD_CONFIG, START_SERVERS, START_SITES, SYSTEM_UNITS, TEMP_DIR, UnitState, WEB_UNITS,
    WORK_BASE, XPANEL_PATHS, XPANEL_START, end_programs, exists, expand, forget_alternatives,
    guard, is_database_server_package, is_database_server_source, is_database_unit, is_setting,
    is_trigger_unit, last_line, move_path, nginx_answers_later, now, outermost,
    overlaid_alternatives, php_links, php_units, private_dir, put_links, quarantine_target,
    queued_in, queued_letters, replace_file, run, run_ok, same_filesystem, say, server_path,
    settle, sign_in_note, stand_in, unit_state, valid_database, valid_package, valid_unit,
    without_updates, xpanel_php_units,
};
use super::{
    addresses, built, checks, cleanup, database, held, later, lock, panels, restart, rollback,
    snapshot,
};
use crate::error::{LifecycleError, Result};
use crate::tls;

/// The crontab of `user` on Debian and on EL.
fn crontabs(user: &str) -> [PathBuf; 2] {
    let spool = Path::new(CRON_SPOOL);
    [spool.join("crontabs").join(user), spool.join(user)]
}

/// What `apply` was asked.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApplyRequest {
    pub run_id: Option<String>,
    pub dry_run: bool,
    pub cleanup_after_verify: bool,
    pub no_auto_rollback: bool,
    pub installer_args: Vec<String>,
}

pub enum Applied {
    /// What a run would do, in order; nothing changed.
    DryRun(Value),
    /// The run's id; the journal holds where it stands.
    Run(String),
}

pub fn run_ctx(id: &str, dry_run: bool) -> RunCtx {
    RunCtx {
        id: id.to_owned(),
        snapshot: Path::new(SNAPSHOT_BASE).join(id),
        quarantine: Path::new(QUARANTINE_BASE).join(id),
        work: Path::new(WORK_BASE).join(id),
        dry_run,
    }
}

/// A run id given on the command line: a UUID, as the engine names its runs.
pub fn valid_run_id(id: &str) -> Result<()> {
    uuid::Uuid::parse_str(id).map(|_| ()).map_err(|_| {
        LifecycleError::usage(
            "INPLACE_INVALID_RUN_ID",
            format!("{id} is not the id of an in-place run"),
        )
    })
}

pub(super) fn to_json<T: serde::Serialize>(value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(LifecycleError::json_with("write a step's detail"))
}

fn from_json<T: serde::de::DeserializeOwned>(text: Option<&str>) -> Result<T> {
    serde_json::from_str(text.unwrap_or("null"))
        .map_err(LifecycleError::json_with("read a step's detail"))
}

fn push_unique(list: &mut Vec<String>, name: &str) {
    if !list.iter().any(|u| u == name) {
        list.push(name.to_owned());
    }
}

/// The units the cutover touches: the panel's monitor, its own daemons and the shared servers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnitGroups {
    pub monitor: Vec<String>,
    pub panel: Vec<String>,
    /// The shared servers the cutover stops, in its order (after the scheduler and the panel's
    /// daemons): mail, web, PHP-FPM, FTP, DNS, then the accounts' own services.
    pub frozen: Vec<String>,
    /// Every shared server whose state the snapshot records: the scheduler, `frozen`, and the
    /// servers xPanel starts.
    pub shared: Vec<String>,
}

impl UnitGroups {
    /// Every one, in the order a rollback sets them back: the shared servers, then the panel's
    /// daemons, and its monitor last.
    pub fn restore_order(&self) -> Vec<String> {
        let mut all = Vec::new();
        for u in self.shared.iter().chain(&self.panel).chain(&self.monitor) {
            push_unique(&mut all, u);
        }
        all
    }
}

/// The packages the cutover removes and those the snapshot holds again (`name=version`).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Packages {
    pub remove: Vec<String>,
    pub cached: Vec<String>,
}

impl Packages {
    /// The names of all that leave the server.
    fn names(&self) -> Vec<String> {
        let name = |c: &String| c.split_once('=').map_or(c.as_str(), |(n, _)| n).to_owned();
        self.cached.iter().map(name).collect()
    }
}

/// `text` of a shell's file with every line that only reads a file which is gone made a command
/// that does nothing, since such a line may be all that an `if` holds. None when there is none.
fn without_gone_files(host: &dyn Host, text: &str) -> Option<String> {
    let gone = |line: &str| {
        let read = line
            .strip_prefix(". ")
            .or_else(|| line.strip_prefix("source "))?;
        let file = Path::new(read.trim().trim_matches(['"', '\'']));
        (file.is_absolute() && !exists(host, file)).then_some(())
    };
    let mut changed = false;
    let lines = text.split_inclusive('\n').map(|line| {
        let own = line.trim();
        if gone(own).is_none() {
            return line.to_owned();
        }
        changed = true;
        line.replacen(own, &format!(": # {own}"), 1)
    });
    let out: String = lines.collect();
    changed.then_some(out)
}

/// One step of the cutover with its undo, decided before it runs.
pub struct Planned<'p> {
    pub name: String,
    pub undo: Undo,
    pub act: Act<'p>,
}

pub enum Act<'p> {
    ProbeBefore,
    /// Each unit in order; the scheduler is only stopped, every other one also disabled.
    StopUnits(Vec<(UnitState, bool)>),
    /// Takes HestiaCP's SFTP jail out of OpenSSH's settings.
    SshSettings,
    /// Takes the exclusions of the old panel out of dnf's settings: they keep xPanel's own servers out.
    PackageSettings,
    /// Takes the old panel's lines out of root's schedule: what they call lies in the quarantine.
    RootSchedule,
    /// Empties the lines of root's shell files that read a file which left with the old panel, and
    /// takes cPanel's blocks out of those every shell reads: each sign-in, and each command over SSH,
    /// would print an error or find no program.
    RootShell,
    Quarantine {
        from: PathBuf,
        to: PathBuf,
    },
    /// Keeps a queue folder of a mail service that was off out of xPanel's mail service.
    OldMail {
        from: PathBuf,
        to: PathBuf,
    },
    /// Puts the addresses aaPanel's own list blocks into the firewall tool that stays.
    BlockedAddresses,
    /// Nothing: the snapshot holds what later steps change, and the step's undo puts it back.
    Recorded,
    /// Renames the data folder of the server the panel built into the system MariaDB's place.
    DatabaseData,
    RemovePackages(Vec<String>),
    /// Fetches every package and installs those that touch nothing of the old panel, which still
    /// serves; these links of its programs step aside meanwhile.
    PackagesAhead(Vec<(PathBuf, PathBuf)>, Vec<String>),
    Install,
    /// Lays the packages' files again where the panel had put links of its own in their place.
    PackageFiles,
    /// Opens the ports of xPanel's services in the firewall tools that stay: ufw, firewalld and CSF.
    Firewall,
    Adopt(&'p Account, Adoption),
    StartUnits,
    /// The adopted account into xPanel's state, once its services run.
    State(&'p Account),
    Serve(Vec<&'p Account>),
    /// The panel's own certificate, where the installer options ask for one.
    Certificate,
}

/// What the plan says the run does, read the same way by a run, its resume and a dry run.
pub struct Planner<'a> {
    pub host: &'a dyn Host,
    pub parts: &'a dyn Parts,
    pub plan: &'a Plan,
    pub id: &'a str,
}

impl Planner<'_> {
    pub fn facts(&self) -> Result<&'static PanelFacts> {
        self.parts.facts(self.plan.detection.panel)
    }

    pub fn packager(&self) -> Result<Packager> {
        Packager::of(&self.plan.detection.os.id)
    }

    /// What the run never moves or removes: homes, mail folders, adopted trees, databases' data,
    /// xPanel's own files, and the engine's own journal (and, at the cutover, its snapshot).
    pub fn protected(&self, cleanup: bool) -> Vec<PathBuf> {
        let mut kept: Vec<PathBuf> = Vec::new();
        for a in &self.plan.inventory.accounts {
            kept.push(a.home.clone());
            if valid_user(&a.user) {
                kept.push(Path::new("/home").join(&a.user));
            }
            kept.extend(a.mailboxes.iter().map(|m| m.maildir.clone()));
        }
        // A folder retired after its logs or webmail is removed only once the cleanup says so.
        let deferred: Vec<&Path> = self
            .plan
            .retired
            .deferred
            .iter()
            .map(|d| d.path.as_path())
            .collect();
        kept.extend(
            self.plan
                .adopted
                .iter()
                .filter_map(|i| i.path.clone())
                .filter(|p| !(cleanup && deferred.contains(&p.as_path()))),
        );
        kept.extend(self.plan.backups.iter().cloned());
        if !cleanup {
            // A mail store outside the homes is kept until the verification passed (G1).
            kept.extend(self.plan.mail_roots.iter().cloned());
        }
        kept.extend(DATA_PATHS.iter().chain(XPANEL_PATHS).map(PathBuf::from));
        kept.push(PathBuf::from("/etc/letsencrypt"));
        if cleanup {
            kept.push(PathBuf::from(JOURNAL_FILE));
            let retired = &self.plan.retired.paths;
            // A certificate that stays where it lies is one the sites may still serve.
            for a in &self.plan.inventory.accounts {
                for c in &a.certificates {
                    kept.extend(
                        (c.path.iter())
                            .filter(|p| !retired.iter().any(|r| p.starts_with(r)))
                            .cloned(),
                    );
                }
            }
        } else {
            kept.push(PathBuf::from(JOURNAL_DIR));
            kept.push(PathBuf::from(SNAPSHOT_BASE));
        }
        kept
    }

    /// The engine's own checks of the plan, before anything is written.
    pub fn check_plan(&self) -> Result<()> {
        if !self.plan.refusals.is_empty() {
            let codes: Vec<&str> = self.plan.refusals.iter().map(|n| n.code.as_str()).collect();
            return Err(LifecycleError::prerequisite(
                "INPLACE_REFUSED",
                format!(
                    "this server cannot be migrated in place: {}",
                    codes.join(", ")
                ),
            ));
        }
        self.packager()?;
        let groups = self.unit_groups()?;
        for u in groups.restore_order() {
            valid_unit(&u)?;
        }
        for p in &self.plan.retired.packages {
            valid_package(p)?;
            // A server that the panel built has no package here: what leaves then only keeps the new one out.
            let replaced = self.plan.detection.built_database.is_some();
            if is_database_server_package(p) && (!replaced || panels::stack::kept(p)) {
                return Err(LifecycleError::prerequisite(
                    "INPLACE_PROTECTED_PACKAGE",
                    format!("{p} is the database server's: the migration keeps it"),
                ));
            }
        }
        for db in &self.plan.retired.databases {
            if !valid_database(db) {
                return Err(LifecycleError::prerequisite(
                    "INPLACE_INVALID_DATABASE",
                    format!("{db} is not a valid database name"),
                ));
            }
        }
        let protected = self.protected(false);
        for p in self.quarantine_paths()? {
            guard(&p, &protected)?;
        }
        for p in &self.plan.retired.package_sources {
            if is_database_server_source(self.host, p) {
                return Err(LifecycleError::prerequisite(
                    "INPLACE_PROTECTED_SOURCE",
                    format!(
                        "{} is the database server's package source, which the server keeps",
                        p.display()
                    ),
                ));
            }
        }
        for a in &self.plan.inventory.accounts {
            if !valid_user(&a.user) {
                return Err(LifecycleError::prerequisite(
                    "INPLACE_INVALID_USER",
                    format!("{} is not a valid account name", a.user),
                ));
            }
            server_path(&a.home)?;
        }
        for item in &self.plan.adopted {
            if let Some(p) = &item.path {
                server_path(p)?;
            }
        }
        for p in self.plan.mail_roots.iter().chain(&self.plan.backups) {
            server_path(p)?;
        }
        Ok(())
    }

    pub fn unit_groups(&self) -> Result<UnitGroups> {
        let facts = self.facts()?;
        let mut g = UnitGroups::default();
        // The facts leave out `.service`; the plan and the snapshot name a unit in full.
        let full = |u: &str| match u.rsplit_once('.') {
            Some(_) => u.to_owned(),
            None => format!("{u}.service"),
        };
        for u in facts.monitor_units {
            push_unique(&mut g.monitor, &full(u));
        }
        for u in facts
            .named_units()
            .chain(self.plan.retired.units.iter().map(String::as_str))
            .map(full)
        {
            if !g.monitor.contains(&u) {
                push_unique(&mut g.panel, &u);
            }
        }
        g.panel.sort_by_key(|u| !is_trigger_unit(u));
        let php = php_units(self.host);
        let mine = |u: &str| g.monitor.iter().chain(&g.panel).any(|m| m == u);
        let mut frozen = Vec::new();
        for u in MAIL_UNITS
            .iter()
            .chain(WEB_UNITS)
            .copied()
            .chain(php.iter().map(String::as_str))
            .chain(FTP_UNITS.iter().copied())
            .chain(DNS_UNITS.iter().copied())
            .chain(self.plan.services.iter().map(|s| s.unit.as_str()))
        {
            if !mine(u) {
                push_unique(&mut frozen, u);
            }
        }
        let mut shared = Vec::new();
        for u in SCHEDULER_UNITS
            .iter()
            .copied()
            .chain(frozen.iter().map(String::as_str))
            .chain(START_SERVERS.iter().copied())
            .chain(START_SITES.iter().copied())
            .chain(SYSTEM_UNITS.iter().copied())
        {
            if !mine(u) {
                push_unique(&mut shared, u);
            }
        }
        g.frozen = frozen;
        g.shared = shared;
        Ok(g)
    }

    /// The accounts' own crontabs, moved aside at the cutover so no job runs twice: from cron and
    /// from xPanel's units (O5).
    pub fn account_crontabs(&self) -> Vec<PathBuf> {
        self.plan
            .inventory
            .accounts
            .iter()
            .map(Account::source_login)
            .filter(|login| valid_user(login))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .flat_map(crontabs)
            .filter(|p| exists(self.host, p))
            .collect()
    }

    /// Every settings path the snapshot's archive keeps, without one inside another.
    pub fn archive_paths(&self) -> Result<Vec<PathBuf>> {
        let facts = self.facts()?;
        let mut paths = Vec::new();
        for s in facts.settings {
            paths.extend(expand(self.host, Path::new(s))?);
        }
        let listed = self
            .plan
            .inventory
            .settings_files
            .iter()
            .cloned()
            .chain(SETTINGS.iter().map(PathBuf::from))
            .chain(overlaid_alternatives(self.host)?)
            .chain(
                self.plan
                    .inventory
                    .accounts
                    .iter()
                    .flat_map(|a| a.certificates.iter().filter_map(|c| c.path.clone())),
            );
        for p in listed {
            server_path(&p)?;
            paths.push(p);
        }
        Ok(outermost(paths))
    }

    /// The trees whose owners the snapshot records: what the plan adopts where it lies.
    pub fn adopted_trees(&self) -> Vec<PathBuf> {
        let mut trees: Vec<PathBuf> = self
            .plan
            .adopted
            .iter()
            .filter_map(|i| i.path.clone())
            .filter(|p| exists(self.host, p))
            .collect();
        trees.sort();
        trees.dedup();
        trees
    }

    /// What the cutover moves of the old panel, without one inside another: its folders, and its
    /// package sources, whose packages need the panel that is gone.
    pub fn quarantine_paths(&self) -> Result<Vec<PathBuf>> {
        let mut paths = Vec::new();
        let retired = &self.plan.retired;
        for p in retired.paths.iter().chain(&retired.package_sources) {
            server_path(p)?;
            paths.push(p.clone());
        }
        Ok(outermost(paths))
    }

    /// The settings a rollback restores from the archive: what it holds, except what comes back
    /// whole with the quarantine's renames, and the system's settings the server has none of,
    /// which go when the run made them.
    pub fn restore_paths(&self, archived: &[PathBuf]) -> Result<Vec<PathBuf>> {
        let moved = self.quarantine_paths()?;
        let missing = SETTINGS
            .iter()
            .map(PathBuf::from)
            .filter(|s| !exists(self.host, s));
        Ok(archived
            .iter()
            .cloned()
            .chain(missing)
            .filter(|a| !moved.iter().any(|m| a.starts_with(m)))
            .collect())
    }

    pub fn packages(&self) -> Result<Packages> {
        let packager = self.packager()?;
        let installed = packager.installed(self.host, &self.plan.retired.packages)?;
        // What their removal takes with it (a mail client that needs Exim) comes back with them.
        let taken = packager.removal_takes(self.host, &self.plan.retired.packages)?;
        let with = packager.installed(self.host, &taken)?;
        Ok(Packages {
            remove: installed.iter().map(|(n, _)| n.clone()).collect(),
            cached: installed
                .iter()
                .chain(&with)
                .map(|(n, v)| format!("{n}={v}"))
                .collect(),
        })
    }

    /// The cutover's steps. `known` gives the undo a journaled step already holds, so a resumed
    /// run keeps the quarantine targets it wrote.
    pub fn cutover<'p>(
        &self,
        units: &[UnitState],
        packages: &Packages,
        archived: &[PathBuf],
        adoptions: &'p [(&'p Account, Vec<Adoption>)],
        known: &dyn Fn(&str) -> Result<Option<Undo>>,
    ) -> Result<Vec<Planned<'p>>> {
        let groups = self.unit_groups()?;
        let state = |u: &String| units.iter().find(|s| &s.unit == u && s.loaded()).cloned();
        let scheduler: Vec<String> = SCHEDULER_UNITS
            .iter()
            .filter(|u| groups.shared.iter().any(|s| s == *u))
            .map(|u| (*u).to_owned())
            .collect();
        let built = self.plan.detection.built_database.as_ref();
        let stop: Vec<(UnitState, bool)> = groups
            .monitor
            .iter()
            .map(|u| (u, true))
            .chain(scheduler.iter().map(|u| (u, false)))
            .chain(groups.panel.iter().map(|u| (u, true)))
            .chain(groups.frozen.iter().map(|u| {
                let kept = self
                    .plan
                    .services
                    .iter()
                    .any(|s| s.unit == *u && !s.outdated);
                (u, !kept)
            }))
            // A server the panel built goes with it, after all that asks it.
            .chain(
                (groups.shared.iter())
                    .filter(|u| built.is_some() && is_database_unit(u))
                    .map(|u| (u, true)),
            )
            .filter_map(|(u, disable)| state(u).map(|s| (s, disable)))
            .collect();
        let restore: Vec<PathBuf> = match known(SETTINGS_STEP)? {
            Some(Undo::Restore { paths }) => paths,
            _ => self.restore_paths(archived)?,
        };
        let mut steps = vec![Planned {
            name: "probe-before".into(),
            undo: Undo::None,
            act: Act::ProbeBefore,
        }];
        // A run that is past these steps has no use for the packages, and no longer has the records of
        // aaPanel in their place.
        let ahead = known("stop-units")?.is_none();
        let fetched = known(PACKAGES_AHEAD)?;
        if ahead || fetched.is_some() {
            let links = match fetched {
                Some(Undo::PackagesAhead { links }) => links,
                _ if self.plan.detection.panel.installs_ahead() => {
                    php_links(self.host, &self.plan.retired)
                }
                _ => Vec::new(),
            };
            steps.push(Planned {
                name: PACKAGES_AHEAD.into(),
                undo: Undo::PackagesAhead {
                    links: links.clone(),
                },
                act: Act::PackagesAhead(links, packages.names()),
            });
        }
        if self.plan.detection.panel == Panel::Aapanel {
            let name = "blocked-addresses";
            if known(name)?.is_some() || (ahead && !panels::aapanel::blocked(self.host)?.is_empty())
            {
                steps.push(Planned {
                    name: name.into(),
                    undo: Undo::Restore {
                        paths: vec!["/etc/ufw".into(), "/etc/firewalld".into()],
                    },
                    act: Act::BlockedAddresses,
                });
            }
        }
        steps.extend([
            Planned {
                name: "stop-units".into(),
                undo: Undo::Units {
                    units: groups.restore_order(),
                },
                act: Act::StopUnits(stop),
            },
            // Undone after the old panel's folders and packages came back, xPanel and the packages
            // fetched ahead are gone and its agent changes nothing any more: what then differs from
            // the snapshot is put right.
            Planned {
                name: SETTINGS_STEP.into(),
                undo: Undo::Restore { paths: restore },
                act: Act::Recorded,
            },
        ]);
        let database_users = Planned {
            name: "database-users".into(),
            undo: Undo::DatabaseUsers,
            act: Act::Recorded,
        };
        // Its undo asks the database server that runs when the step is undone: where another one
        // takes the data over, that is the new one, so the step follows the install.
        let users_later = match built {
            None => {
                steps.push(database_users);
                None
            }
            Some(b) => {
                steps.push(Planned {
                    name: "database-data".into(),
                    undo: Undo::DatabaseData {
                        from: b.data.clone(),
                        to: MYSQL_DATA.into(),
                    },
                    act: Act::DatabaseData,
                });
                Some(database_users)
            }
        };
        let moved = self
            .account_crontabs()
            .into_iter()
            .chain(self.quarantine_paths()?);
        for from in moved {
            let name = format!("quarantine {}", from.display());
            let undo = match known(&name)? {
                Some(undo) => undo,
                None if exists(self.host, &from) => Undo::Rename {
                    to: quarantine_target(self.host, self.id, &from)?,
                    from: from.clone(),
                },
                None => continue,
            };
            let Undo::Rename { from, to } = undo.clone() else {
                continue;
            };
            steps.push(Planned {
                name,
                undo,
                act: Act::Quarantine { from, to },
            });
        }
        // xPanel's Postfix would send all that one switched off had kept, however old.
        let ran = (units.iter()).any(|u| u.unit == "postfix.service" && u.running());
        let waiting = !ran && known("install")?.is_none() && queued_letters(self.host)? > 0;
        for from in MAIL_QUEUE.map(PathBuf::from) {
            let name = format!("old-mail {}", from.display());
            let undo = match known(&name)? {
                Some(undo) => undo,
                None if waiting && queued_in(self.host, &from)? > 0 => Undo::Rename {
                    // Not in the run's own folder, which the cleanup removes.
                    to: quarantine_target(self.host, &format!("{}.mail", self.id), &from)?,
                    from,
                },
                None => continue,
            };
            let Undo::Rename { from, to } = undo.clone() else {
                continue;
            };
            steps.push(Planned {
                name,
                undo,
                act: Act::OldMail { from, to },
            });
        }
        // The undo of these is that of `settings`, which puts `/etc` and the schedules back.
        steps.push(Planned {
            name: "root-schedule".into(),
            undo: Undo::None,
            act: Act::RootSchedule,
        });
        if self.plan.detection.panel == Panel::Hestia {
            steps.push(Planned {
                name: "ssh-settings".into(),
                undo: Undo::None,
                act: Act::SshSettings,
            });
        }
        if matches!(
            self.plan.detection.panel,
            Panel::Cpanel | Panel::Directadmin | Panel::Aapanel
        ) {
            steps.push(Planned {
                name: "package-settings".into(),
                undo: Undo::None,
                act: Act::PackageSettings,
            });
        }
        steps.push(Planned {
            name: "remove-packages".into(),
            undo: Undo::Packages {
                packages: packages.names(),
            },
            act: Act::RemovePackages(packages.remove.clone()),
        });
        steps.push(Planned {
            name: "root-shell".into(),
            undo: Undo::None,
            act: Act::RootShell,
        });
        steps.push(Planned {
            name: "install".into(),
            undo: Undo::Install,
            act: Act::Install,
        });
        if self.plan.detection.panel == Panel::Aapanel {
            steps.push(Planned {
                name: "package-files".into(),
                undo: Undo::None,
                act: Act::PackageFiles,
            });
        }
        // The undo of `settings` puts its rules back, and that of `stop-units` loads them.
        if (self.plan.detection.stack.firewall.iter()).any(|f| match f.as_str() {
            "ufw" | "csf" => true,
            // CyberPanel's goes with it.
            "firewalld" => !self.plan.retired.packages.contains(f),
            _ => false,
        }) {
            steps.push(Planned {
                name: "firewall".into(),
                undo: Undo::None,
                act: Act::Firewall,
            });
        }
        steps.extend(users_later);
        for (account, changes) in adoptions {
            for change in changes {
                steps.push(Planned {
                    name: format!("adopt {} {}", account.user, change.name),
                    undo: change.undo.clone(),
                    act: Act::Adopt(account, change.clone()),
                });
            }
        }
        steps.push(Planned {
            name: "start-units".into(),
            undo: Undo::None,
            act: Act::StartUnits,
        });
        for (at, group) in adoptions.chunks(SERVED_AT_ONCE).enumerate() {
            for (account, _) in group {
                steps.push(Planned {
                    name: format!("state {}", account.user),
                    undo: Undo::State {
                        account: account.user.clone(),
                    },
                    act: Act::State(account),
                });
            }
            steps.push(Planned {
                name: format!("{SERVE_STEP} {}", at + 1),
                undo: Undo::None,
                act: Act::Serve(group.iter().map(|(account, _)| *account).collect()),
            });
        }
        // Last: every site answers by now, and a refusal (a name that does not point here yet) is
        // no reason to take the conversion back.
        steps.push(Planned {
            name: "certificate".into(),
            undo: Undo::None,
            act: Act::Certificate,
        });
        Ok(steps)
    }

    /// The settings paths the archive would hold now, as a dry run shows them.
    fn archived(&self) -> Result<Vec<PathBuf>> {
        Ok(self
            .archive_paths()?
            .into_iter()
            .filter(|p| exists(self.host, p))
            .collect())
    }
}

/// Whether the step had the host serve accounts. A run of an earlier release did so in the step
/// that saved each one, which then holds the mapping rows of its import.
pub fn serves(step: &StepRow) -> bool {
    step.name.starts_with(SERVE_STEP)
        || step.detail.is_some() && matches!(step.undo, Undo::State { .. })
}

/// The ports of xPanel and of the services the installer sets up, as `ufw allow` takes them: xPanel
/// opens them in its own table, and ufw keeps shut what it does not know.
fn opened_ports(installer: &[String]) -> Vec<&'static str> {
    let has = |option: &str| installer.iter().any(|o| o == option);
    let mut rules = vec!["80,443,2078,2080,2083,2087,2096/tcp"];
    if has("--with-mail") {
        rules.push("25,465,587,993,995/tcp");
    }
    if has("--with-dns") {
        rules.push("53");
    }
    if has("--with-ftp") {
        rules.extend(["21/tcp", "30000:35000/tcp"]);
    }
    rules
}

/// The options that open `rules` ([`opened_ports`]) in firewalld.
fn firewalld_ports(rules: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    for rule in rules {
        let (ports, kinds) = match rule.split_once('/') {
            Some((ports, kind)) => (ports, vec![kind]),
            None => (*rule, vec!["tcp", "udp"]),
        };
        for port in ports.split(',') {
            let port = port.replace(':', "-");
            out.extend((kinds.iter()).map(|kind| format!("--add-port={port}/{kind}")));
        }
    }
    out
}

const CSF_SETTINGS: &str = "/etc/csf/csf.conf";
/// The steps that have the host serve the accounts saved before them, by number.
const SERVE_STEP: &str = "serve-accounts";

/// The step that brings the packages of the install while the old panel still serves.
pub const PACKAGES_AHEAD: &str = "packages-ahead";
pub const SETTINGS_STEP: &str = "settings";
/// How many accounts one apply brings to the host: the agent ends an activation after ten minutes
/// (`ACTIVATION_DEADLINE`), and each account brings its folders, units and tests.
const SERVED_AT_ONCE: usize = 100;

/// CSF's settings with the ports of `rules` ([`opened_ports`]) among those it lets in, for IPv4 and
/// IPv6. A rule without a protocol counts for TCP and UDP.
fn csf_with(text: &str, rules: &[&str]) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let kind = match line.split('=').next().map(str::trim) {
            Some("TCP_IN" | "TCP6_IN") => "tcp",
            Some("UDP_IN" | "UDP6_IN") => "udp",
            _ => {
                out.push_str(line);
                continue;
            }
        };
        let [name, value, rest] = line.splitn(3, '"').collect::<Vec<_>>()[..] else {
            out.push_str(line);
            continue;
        };
        let mut open: Vec<&str> = value.split(',').map(str::trim).collect();
        open.retain(|p| !p.is_empty());
        for rule in rules {
            let (ports, of) = rule.split_once('/').unwrap_or((rule, kind));
            for port in ports.split(',').filter(|_| of == kind) {
                if !open.contains(&port) {
                    open.push(port);
                }
            }
        }
        out.push_str(&format!("{name}\"{}\"{rest}", open.join(",")));
    }
    out
}

fn check_change(host: &dyn Host, account: &Account, changes: &[Adoption]) -> Result<()> {
    let invalid = || {
        LifecycleError::prerequisite(
            "INPLACE_INVALID_ADOPTION",
            format!("the adoption of {} lists an invalid change", account.user),
        )
    };
    for (i, c) in changes.iter().enumerate() {
        let named = !c.name.is_empty()
            && c.name.len() <= 200
            && !c.name.chars().any(char::is_control)
            && !changes[..i].iter().any(|o| o.name == c.name);
        if !named {
            return Err(invalid());
        }
        match &c.undo {
            Undo::None => {}
            Undo::Rename { from, to } => {
                server_path(from)?;
                server_path(to)?;
                // A rename across filesystems would be a copy: stop before anything changes.
                if !same_filesystem(host, from, to)? {
                    return Err(LifecycleError::prerequisite(
                        "INPLACE_CROSS_FILESYSTEM",
                        format!(
                            "{} and {} are on different filesystems",
                            from.display(),
                            to.display()
                        ),
                    ));
                }
            }
            Undo::Restore { paths } | Undo::Owners { paths } => {
                for p in paths {
                    server_path(p)?;
                }
            }
            Undo::Units { units } => {
                for u in units {
                    valid_unit(u)?;
                }
            }
            Undo::Packages { packages } => {
                for p in packages {
                    valid_package(p)?;
                }
            }
            Undo::Adoption { account: a, change } => {
                if a != &account.user || change != &c.name {
                    return Err(invalid());
                }
            }
            Undo::Database(m) => {
                let table = |t: &String| !t.is_empty() && t.len() <= 64 && !t.contains('\0');
                let statement = |text: &str, head: &str| {
                    text.get(..head.len())
                        .is_some_and(|h| h.eq_ignore_ascii_case(head))
                        && !text.contains(database::DELIMITER)
                };
                // A grant names no password or hash, and is one statement.
                let plain = |g: &String| {
                    let g = g.to_ascii_uppercase();
                    !g.contains("IDENTIFIED") && !g.contains("PASSWORD") && !g.contains(';')
                };
                let ok = valid_database(&m.from)
                    && valid_database(&m.to)
                    && m.from != m.to
                    && database::charset_word(&m.charset).is_ok()
                    && database::charset_word(&m.collation).is_ok()
                    && m.tables.iter().all(table)
                    && m.definitions
                        .iter()
                        .all(|d| table(&d.name) && statement(&d.text, "CREATE "))
                    && m.grants.iter().all(|g| statement(g, "GRANT ") && plain(g));
                if !ok {
                    return Err(invalid());
                }
            }
            Undo::Install
            | Undo::PackagesAhead { .. }
            | Undo::DatabaseData { .. }
            | Undo::DatabaseUsers
            | Undo::State { .. } => return Err(invalid()),
        }
    }
    Ok(())
}

/// The mapping report with the rows each account's import gave: a row of the report for the same
/// item stays as it is, taking the import's note when it has none and both say the same; every
/// other row of the import joins the report.
pub fn with_import_rows(mut rows: Vec<Mapping>, imported: Vec<Mapping>) -> Vec<Mapping> {
    for m in imported {
        let same_item =
            |r: &&mut Mapping| r.account == m.account && r.kind == m.kind && r.subject == m.subject;
        match rows.iter_mut().find(same_item) {
            Some(r) => {
                if r.note.is_none() && r.state == m.state {
                    r.note = m.note;
                }
            }
            None => rows.push(m),
        }
    }
    rows
}

/// A run with its journal.
pub struct Engine<'a> {
    pub host: &'a dyn Host,
    pub parts: &'a dyn Parts,
    pub journal: &'a Journal,
    pub run: RunRow,
    pub ctx: RunCtx,
}

impl<'a> Engine<'a> {
    pub fn load(
        host: &'a dyn Host,
        parts: &'a dyn Parts,
        journal: &'a Journal,
        id: &str,
    ) -> Result<Self> {
        let run = journal.run(id)?;
        Ok(Engine {
            host,
            parts,
            journal,
            ctx: run_ctx(&run.id, false),
            run,
        })
    }

    pub fn planner(&self) -> Planner<'_> {
        Planner {
            host: self.host,
            parts: self.parts,
            plan: &self.run.plan,
            id: &self.run.id,
        }
    }

    pub fn id(&self) -> &str {
        &self.run.id
    }

    /// Runs one step: skipped when done; written as started with its undo before it acts; done
    /// with its detail, or failed with its error. Returns the step's detail.
    pub fn step(
        &self,
        phase: Phase,
        name: &str,
        undo: &Undo,
        act: impl FnOnce() -> Result<Option<String>>,
    ) -> Result<Option<String>> {
        if let Some(row) = self.journal.step(self.id(), name)?
            && row.state == StepState::Done
        {
            return Ok(row.detail);
        }
        self.journal.begin(self.id(), phase, name, undo)?;
        say(self.host, name);
        match act() {
            Ok(detail) => {
                settle(self.host);
                self.journal.finish(self.id(), name, detail.as_deref())?;
                Ok(detail)
            }
            Err(e) => {
                say(self.host, &format!("{name} failed: {e}"));
                self.journal.fail(self.id(), name, &e.to_string())?;
                Err(e)
            }
        }
    }

    fn known(&self, name: &str) -> Result<Option<Undo>> {
        Ok(self.journal.step(self.id(), name)?.map(|s| s.undo))
    }

    fn enter(&self, phase: Phase) -> Result<()> {
        if self.journal.run(self.id())?.phase < phase {
            self.journal.set_phase(self.id(), phase)?;
        }
        Ok(())
    }

    /// Removes the stage's files, which hold the sites' keys, of a run that ended without converting.
    pub fn drop_stage(&self) {
        let work = &self.ctx.work;
        if let Err(e) = fs::remove_dir_all(self.host.path(work))
            && e.kind() != std::io::ErrorKind::NotFound
        {
            say(
                self.host,
                &format!("{} stays and holds keys: {e}", work.display()),
            );
        }
    }

    /// Goes on from where the run stands to its end: verified, failed before the cutover, rolled
    /// back, or stopped for the operator (`--no-auto-rollback`).
    pub fn drive(&self) -> Result<RunState> {
        let mut state = self.journal.run(self.id())?.state;
        if state == RunState::Running {
            let ready = self
                .preflight()
                .and_then(|_| self.snapshot())
                .and_then(|_| self.stage());
            if ready.is_err() {
                snapshot::give_reserve(self.host);
                self.journal.set_state(self.id(), RunState::Failed)?;
                self.drop_stage();
                return Ok(RunState::Failed);
            }
            restart::keep(self.host, self.id());
            state = match self.cutover().and_then(|_| self.verify()) {
                Ok(()) => {
                    snapshot::give_reserve(self.host);
                    self.journal.set_state(self.id(), RunState::Verified)?;
                    RunState::Verified
                }
                Err(_) if self.run.options.no_auto_rollback => RunState::Running,
                Err(_) => rollback::roll_back(self)?,
            };
        }
        if state == RunState::Verified && self.run.options.cleanup_after_verify {
            state = cleanup::clean(self, false)?.0;
        }
        Ok(state)
    }

    fn preflight(&self) -> Result<()> {
        self.enter(Phase::Preflight)?;
        self.step(Phase::Preflight, "preflight", &Undo::None, || {
            self.planner().check_plan().map(|_| None)
        })
        .map(|_| ())
    }

    fn snapshot(&self) -> Result<()> {
        self.enter(Phase::Snapshot)?;
        let (host, dir, planner) = (self.host, &self.ctx.snapshot, self.planner());
        let none = Undo::None;
        self.step(Phase::Snapshot, "snapshot-space", &none, || {
            private_dir(host, Path::new(SNAPSHOT_BASE))?;
            private_dir(host, dir)?;
            snapshot::check_space(host, dir, self.run.plan.needed_bytes)?;
            snapshot::keep_reserve(host)?;
            Ok(None)
        })?;
        self.step(Phase::Snapshot, "snapshot-archive", &none, || {
            let held = snapshot::archive(host, dir, &planner.archive_paths()?)?;
            to_json(&held).map(Some)
        })?;
        self.step(Phase::Snapshot, "snapshot-units", &none, || {
            let run = match self.run.plan.detection.panel {
                Panel::Aapanel => panels::aapanel::running_units(host)?,
                _ => Vec::new(),
            };
            let units = planner.unit_groups()?.restore_order();
            let states = snapshot::record_units(host, dir, &units, &run)?;
            if self.run.plan.detection.panel == Panel::Cyberpanel {
                snapshot::record_watchdogs(host, dir)?;
            }
            snapshot::record_programs(host, dir)?;
            Ok(Some(format!("{} units", states.len())))
        })?;
        self.step(Phase::Snapshot, "snapshot-kernel", &none, || {
            snapshot::record_kernel(host, dir).map(|()| None)
        })?;
        self.step(Phase::Snapshot, "snapshot-packages", &none, || {
            let packages = planner.packages()?;
            let mut cached: Vec<(String, String)> = packages
                .cached
                .iter()
                .filter_map(|c| c.split_once('='))
                .map(|(n, v)| (n.to_owned(), v.to_owned()))
                .collect();
            snapshot::record_packages(host, dir, planner.packager()?)?;
            if planner.packager()? == Packager::Apt
                && self.run.plan.detection.built_database.is_some()
            {
                // The system's own client programs: those of the new server take their place.
                let mut names = snapshot::recorded_packages(host, dir)?;
                names.retain(|(name, installed)| *installed && panels::stack::kept(name));
                let names: Vec<String> = names.into_iter().map(|(name, _)| name).collect();
                cached.extend(planner.packager()?.installed(host, &names)?);
            }
            let moved = planner.quarantine_paths()?;
            let own = planner.facts()?.packages;
            let own = |name: &str| own.iter().any(|g| panels::glob_match(g, name));
            snapshot::hold_packages(host, dir, planner.packager()?, &cached, own, &moved)?;
            to_json(&packages).map(Some)
        })?;
        self.step(Phase::Snapshot, "snapshot-owners", &none, || {
            let users: Vec<&str> = (self.run.plan.inventory.accounts.iter())
                .map(Account::source_login)
                .collect();
            let users = snapshot::account_users(host, &users)?;
            let own = [JOURNAL_DIR, SNAPSHOT_BASE, TEMP_DIR].map(PathBuf::from);
            let files = snapshot::record_owners(host, dir, &planner.adopted_trees(), &users, &own)?;
            snapshot::record_folders(host, dir, &self.run.plan.inventory.accounts)?;
            Ok(Some(format!("{files} files outside the adopted trees")))
        })?;
        self.step(Phase::Snapshot, "snapshot-database-users", &none, || {
            let users =
                snapshot::record_database_users(host, dir, &self.run.plan.inventory.accounts)?;
            Ok(Some(format!("{users} users")))
        })?;
        self.step(Phase::Snapshot, "snapshot-manifest", &none, || {
            let files = snapshot::seal(host, dir)?;
            self.journal.save_snapshot_files(self.id(), &files)?;
            Ok(Some(format!("{} files", files.len())))
        })?;
        Ok(())
    }

    fn stage(&self) -> Result<()> {
        self.enter(Phase::Stage)?;
        self.step(Phase::Stage, "stage", &Undo::None, || {
            private_dir(self.host, &self.ctx.work)?;
            let args = &self.run.options.installer_args;
            (self.parts.stage(self.host, &self.ctx, &self.run.plan, args)).map(|()| None)
        })?;
        for account in &self.run.plan.inventory.accounts {
            self.adoption(account)?;
        }
        self.step(Phase::Stage, "rehearse-state", &Undo::None, || {
            self.parts
                .rehearse(self.host, &self.ctx, &self.run.plan)
                .map(|()| None)
        })?;
        Ok(())
    }

    /// The changes adopting an account makes, decided in the stage and kept by the journal with
    /// what deciding them found.
    fn adoption(&self, account: &Account) -> Result<Vec<Adoption>> {
        let name = format!("adoption {}", account.user);
        let detail = self.step(Phase::Stage, &name, &Undo::None, || {
            let list = self
                .parts
                .adoption(self.host, &self.ctx, &self.run.plan, account)?;
            check_change(self.host, account, &list.changes)?;
            to_json(&list).map(Some)
        })?;
        from_json::<AdoptionList>(detail.as_deref()).map(|l| l.changes)
    }

    fn cutover(&self) -> Result<()> {
        self.enter(Phase::Cutover)?;
        let planner = self.planner();
        let units = snapshot::units(self.host, &self.ctx.snapshot)?;
        let packages: Packages = from_json(
            self.journal
                .step(self.id(), "snapshot-packages")?
                .and_then(|s| s.detail)
                .as_deref(),
        )?;
        let adoptions = self
            .run
            .plan
            .inventory
            .accounts
            .iter()
            .map(|a| Ok((a, self.adoption(a)?)))
            .collect::<Result<Vec<_>>>()?;
        let archived: Vec<PathBuf> = from_json(
            self.journal
                .step(self.id(), "snapshot-archive")?
                .and_then(|s| s.detail)
                .as_deref(),
        )?;
        let steps =
            planner.cutover(&units, &packages, &archived, &adoptions, &|n| self.known(n))?;
        for planned in steps {
            self.step(Phase::Cutover, &planned.name, &planned.undo, || {
                self.act(&planned.act)
            })?;
        }
        Ok(())
    }

    /// Ends what still runs of a panel that starts its servers itself, or whose units leave them
    /// running after a stop (`KillMode=none` of OpenLiteSpeed, which counts down before it ends).
    /// A restart of the server in the middle of the cutover starts them again, from their boot
    /// scripts not moved yet.
    fn end_programs(&self) -> Result<()> {
        let folders = match self.run.plan.detection.panel {
            Panel::Aapanel => panels::aapanel::PROGRAMS,
            Panel::Cyberpanel => panels::cyberpanel::PROGRAMS,
            _ => return Ok(()),
        };
        let quarantine = &self.ctx.quarantine;
        end_programs(self.host, quarantine, folders, PROGRAM_STOP, DATABASE_STOP)
    }

    fn act(&self, act: &Act<'_>) -> Result<Option<String>> {
        let host = self.host;
        match act {
            Act::ProbeBefore => {
                let checks = self.parts.probe(host, &self.run.plan, Pass::Before)?;
                self.journal.save_checks(self.id(), Pass::Before, &checks)?;
                Ok(Some(format!("{} checks", checks.len())))
            }
            Act::StopUnits(units) => {
                // First, or it starts again what stops here.
                if self.run.plan.detection.panel == Panel::Cyberpanel {
                    panels::cyberpanel::stop_watchdogs(host)?;
                }
                let monitor = self.planner().unit_groups()?.monitor;
                for (u, disable) in units {
                    // A stop leaves the check it is at running, which starts what stops here.
                    let watches = monitor.contains(&u.unit) && u.running();
                    if watches {
                        run_ok(host, &["systemctl", "kill", "--signal=KILL", &u.unit])?;
                    }
                    run_ok(host, &["systemctl", "stop", &u.unit])?;
                    if watches {
                        run(host, &["systemctl", "reset-failed", &u.unit])?;
                    }
                    if *disable && u.is_enabled() {
                        run_ok(host, &["systemctl", "disable", &u.unit])?;
                    }
                }
                if let Some(root) = self.planner().facts()?.unmount.map(Path::new) {
                    let mut left = panels::mounts(host);
                    left.retain(|m| m.starts_with(root) && m != root);
                    // The deepest first.
                    left.sort();
                    for m in left.iter().rev() {
                        run_ok(host, &["umount", &m.to_string_lossy()])?;
                    }
                }
                self.end_programs()?;
                let held = panels::held_ports(host)?;
                if !held.is_empty() {
                    let held: Vec<String> = held
                        .iter()
                        .map(|u| format!("{} by {}", u.port, u.program))
                        .collect();
                    return Err(LifecycleError::attention(
                        "INPLACE_PORT_HELD",
                        format!(
                            "ports xPanel needs are still held once the old panel's services stopped: {}; stop that program and run again",
                            held.join(", ")
                        ),
                    ));
                }
                Ok(None)
            }
            Act::Quarantine { from, to } => {
                // `systemctl disable` took the links that gave the unit its other names.
                if !exists(host, from) && (exists(host, to) || is_setting(from)) {
                    return Ok(None);
                }
                guard(from, &self.planner().protected(false))?;
                move_path(host, from, to)?;
                Ok(None)
            }
            Act::OldMail { from, to } => {
                if !exists(host, to) {
                    move_path(host, from, to)?;
                }
                let (from, kept) = (from.display(), to.display());
                let note = panels::notice(
                    "old-mail-kept",
                    format!(
                        "{} files of the old mail queue are kept in {kept}, and none is sent: the mail service was off. To send them: cp -a {kept}/. {from}/ && postsuper -s && postqueue -f. To delete them: rm -r {kept}",
                        queued_in(host, to)?
                    ),
                    Some(&to.to_string_lossy()),
                );
                to_json(&[note]).map(Some)
            }
            Act::Recorded => Ok(None),
            Act::SshSettings => {
                let file = Path::new(SSHD_CONFIG);
                let Ok(text) = std::fs::read_to_string(host.path(file)) else {
                    return Ok(None);
                };
                if let Some(settings) = panels::hestia::without_sftp_jail(&text) {
                    replace_file(host, file, &settings)?;
                }
                run_ok(host, &["systemctl", "try-reload-or-restart", "ssh.service"])?;
                Ok(None)
            }
            Act::PackageSettings => {
                let file = Path::new(DNF_CONFIG);
                if let Ok(text) = std::fs::read_to_string(host.path(file))
                    && let Some(settings) = panels::cpanel::without_exclusions(&text)
                {
                    replace_file(host, file, &settings)?;
                }
                for file in expand(host, Path::new("/etc/pam.d/*"))? {
                    if let Ok(text) = std::fs::read_to_string(host.path(&file))
                        && let Some(settings) = panels::cpanel::without_login_guard(&text)
                    {
                        replace_file(host, &file, &settings)?;
                    }
                }
                forget_alternatives(host, &self.run.plan.retired.paths)?;
                Ok(None)
            }
            Act::RootShell => {
                for file in ROOT_SHELL_FILES.map(Path::new) {
                    if let Ok(text) = std::fs::read_to_string(host.path(file))
                        && let Some(settings) = without_gone_files(host, &text)
                    {
                        replace_file(host, file, &settings)?;
                    }
                }
                for file in SHELL_FILES.map(Path::new) {
                    if let Ok(text) = std::fs::read_to_string(host.path(file))
                        && let Some(settings) = panels::cpanel::without_shell_blocks(&text)
                    {
                        replace_file(host, file, &settings)?;
                    }
                }
                Ok(None)
            }
            Act::RootSchedule => {
                let plan = &self.run.plan;
                // One who gets no account keeps its crontab: an administrator's has the panel's too.
                let others = (plan.notices.iter())
                    .filter(|n| n.code == panels::WITHOUT_DOMAIN)
                    .filter_map(|n| n.subject.as_deref().filter(|user| valid_user(user)));
                let tabs = ROOT_CRONTABS.into_iter().chain(["/etc/crontab"]);
                let tabs = tabs.map(PathBuf::from);
                for tab in tabs.chain(others.flat_map(crontabs)) {
                    let Ok(text) = std::fs::read_to_string(host.path(&tab)) else {
                        continue;
                    };
                    let kept: String = text
                        .split_inclusive('\n')
                        .filter(|l| !plan.retired.panel_cron(l))
                        .collect();
                    if kept != text {
                        replace_file(host, &tab, &kept)?;
                    }
                }
                Ok(None)
            }
            Act::RemovePackages(names) => {
                let packager = self.planner().packager()?;
                let left: Vec<String> = packager
                    .installed(host, names)?
                    .into_iter()
                    .map(|(n, _)| n)
                    .collect();
                let held = self.ctx.snapshot.join(snapshot::PACKAGES);
                held::retire(host, &held, packager, &left)?;
                Ok(Some(format!("{} packages", left.len())))
            }
            Act::DatabaseData => {
                if let Some(built) = &self.run.plan.detection.built_database {
                    self.end_programs()?;
                    let packager = self.planner().packager()?;
                    built::take(host, packager, built, &self.ctx.quarantine)?;
                }
                Ok(None)
            }
            Act::PackagesAhead(links, gone) => {
                let detection = &self.run.plan.detection;
                if let Some(built) = &detection.built_database {
                    built::offer_ahead(host, &detection.os, built)?;
                }
                stand_in(host, links)?;
                let options = &self.run.options.installer_args;
                let done = self.planner().packager()?.without_services(host, || {
                    self.parts
                        .packages_ahead(host, &self.run.plan, options, gone)
                });
                put_links(host, links)?;
                done.map(|()| None)
            }
            Act::PackageFiles if self.planner().packager()? == Packager::Dnf => Ok(None),
            Act::PackageFiles => {
                let gone = panels::aapanel::replaced_files(host, &self.run.plan.retired);
                let laid = Packager::lay_again(host, &gone)?;
                Ok(Some(laid.join(", ")))
            }
            Act::BlockedAddresses => {
                panels::aapanel::keep_blocked(host, &self.run.plan.detection).map(|()| None)
            }
            Act::Firewall => {
                let rules = opened_ports(&self.run.options.installer_args);
                let uses = |tool: &str| {
                    let tools = &self.run.plan.detection.stack.firewall;
                    tools.iter().any(|f| f == tool)
                };
                if uses("ufw") {
                    for rule in &rules {
                        run_ok(host, &["ufw", "allow", rule])?;
                    }
                }
                if uses("firewalld") {
                    let mut argv = vec!["firewall-cmd", "-q", "--permanent"];
                    let ports = firewalld_ports(&rules);
                    argv.extend(ports.iter().map(String::as_str));
                    run_ok(host, &argv)?;
                    run_ok(host, &["firewall-cmd", "-q", "--reload"])?;
                }
                if uses("csf") {
                    let file = Path::new(CSF_SETTINGS);
                    let text = std::fs::read_to_string(host.path(file))
                        .map_err(LifecycleError::io_with(format!("read {CSF_SETTINGS}")))?;
                    replace_file(host, file, csf_with(&text, &rules))?;
                    run_ok(host, &["csf", "-r"])?;
                }
                Ok(None)
            }
            Act::Install => {
                // Not CyberPanel's: xPanel's own OpenLiteSpeed runs from the same folder after a first try.
                if self.run.plan.detection.panel == Panel::Aapanel {
                    self.end_programs()?;
                }
                addresses::keep(host, &self.run.plan.addresses)?;
                let packager = self.planner().packager()?;
                nginx_answers_later(host, packager)?;
                let detection = &self.run.plan.detection;
                let accounts = &self.run.plan.inventory.accounts;
                // It answers visitors while the other packages come, which takes minutes. Enterprise
                // Linux's package starts nothing. Enabled, nginx answers after a restart in the
                // middle too. Without this answer the conversion goes on all the same.
                if detection.panel.installs_ahead() {
                    packager.install(host, "nginx")?;
                    run(host, &["systemctl", "enable", "--now", "nginx.service"])?;
                    later::answer_https(host, &self.ctx, accounts)?;
                }
                // A run that an earlier release began has no such step, and reads the sources now.
                let fetched =
                    (self.journal.steps(self.id())?.iter()).any(|s| s.name == PACKAGES_AHEAD);
                if let Some(built) = &detection.built_database {
                    if !fetched {
                        built::offer(host, &detection.os, built)?;
                    }
                    built::prepare(host, &detection.os)?;
                }
                let mut options = self.run.options.installer_args.clone();
                if fetched {
                    options.push("--packages-fetched".to_owned());
                }
                let notices = (self.parts).install(host, &self.ctx, &self.run.plan, &options)?;
                later::answer_https(host, &self.ctx, accounts)?;
                to_json(&notices).map(Some)
            }
            Act::Adopt(account, change) => {
                let notices = self
                    .parts
                    .adopt(host, &self.ctx, &self.run.plan, account, change)?;
                to_json(&notices).map(Some)
            }
            Act::StartUnits => {
                run_ok(host, &["systemctl", "daemon-reload"])?;
                // Before the agent starts: it builds nothing while the mark lies there.
                later::hand_over(host)?;
                let start_stopped = |u: &str| -> Result<()> {
                    let s = unit_state(host, u)?;
                    if s.loaded() && s.is_enabled() && !s.running() {
                        run_ok(host, &["systemctl", "start", u])?;
                    }
                    Ok(())
                };
                for u in START_SERVERS {
                    start_stopped(u)?;
                }
                for u in XPANEL_START {
                    if unit_state(host, u)?.loaded() {
                        run_ok(host, &["systemctl", "start", u])?;
                    }
                }
                // The web servers have no address to listen on until xPanel's agent writes their
                // base files from the server settings; its first apply starts each server it
                // configured.
                let notices =
                    self.parts
                        .settings(host, &self.run.plan, &self.run.options.installer_args)?;
                self.parts.compile(host)?;
                let php = xpanel_php_units(host);
                for u in php
                    .iter()
                    .map(String::as_str)
                    .chain(START_SITES.iter().copied())
                {
                    start_stopped(u)?;
                }
                // Those of the accounts that ran before; a customer's program that does not start
                // is no reason to take the conversion back.
                let before = snapshot::units(host, &self.ctx.snapshot)?;
                for s in self.run.plan.services.iter().filter(|s| !s.outdated) {
                    if before.iter().any(|b| b.unit == s.unit && b.running()) {
                        run(host, &["systemctl", "start", &s.unit])?;
                    }
                }
                to_json(&notices).map(Some)
            }
            Act::State(account) => {
                self.parts.state(host, &self.ctx, account)?;
                Ok(None)
            }
            Act::Serve(accounts) => {
                let rows = self.parts.serve(host, &self.ctx, accounts)?;
                to_json(&rows).map(Some)
            }
            Act::Certificate => {
                later::end(host)?;
                let options = tls::management_options(&self.run.options.installer_args);
                // The name alone asks for no certificate.
                if options.len() < 2 {
                    return Ok(None);
                }
                let mut argv = vec!["/opt/xpanel/bin/xpanel-ctl", "tls", "apply"];
                argv.extend(options.iter().map(String::as_str));
                let out = run(host, &argv)?;
                if out.ok() {
                    // Mail takes the same certificate; the checks that follow ask its ports.
                    let left = self.parts.compile(host).err();
                    return Ok(
                        left.map(|e| format!("mail does not use the panel's certificate yet: {e}"))
                    );
                }
                let reason = last_line(&out.stderr);
                let command = argv.join(" ");
                Ok(Some(format!(
                    "the panel has no certificate yet: {reason}; put that right, then run this command: {command}"
                )))
            }
        }
    }

    /// The mapping rows the accounts' imports gave, as the steps that ended them recorded them.
    fn imported_rows(&self) -> Result<Vec<Mapping>> {
        let mut out = Vec::new();
        for s in self.journal.steps(self.id())? {
            if s.state == StepState::Done && serves(&s) {
                out.extend(from_json::<Vec<Mapping>>(s.detail.as_deref())?);
            }
        }
        Ok(out)
    }

    fn verify(&self) -> Result<()> {
        self.enter(Phase::Verify)?;
        self.step(Phase::Verify, "verify", &Undo::None, || {
            let failures = self.check(Pass::After)?;
            if failures.is_empty() {
                Ok(Some("every critical check passed".to_owned()))
            } else {
                Err(LifecycleError::attention(
                    "INPLACE_VERIFY_FAILED",
                    format!("critical checks failed: {}", failures.join(", ")),
                ))
            }
        })?;
        self.step(Phase::Verify, "tasks", &Undo::None, || {
            let (resumed, refused) = checks::resume_tasks(self.host, &self.run.plan)?;
            if resumed > 0 {
                self.map(Pass::After)?;
            }
            Ok((resumed > 0 || !refused.is_empty()).then(|| {
                let mut said = format!("{resumed} scheduled tasks run again");
                if !refused.is_empty() {
                    said.push_str("; still paused: ");
                    said.push_str(&refused.join("; "));
                }
                said
            }))
        })?;
        // The scheduled run passed before the accounts came, and the next is hours away. A site
        // without a certificate redirects to HTTPS again once it has one.
        self.step(Phase::Verify, "site-certificates", &Undo::None, || {
            let argv = [
                checks::XWHMAPI,
                "--no-wait",
                "POST",
                "/api/server/ssl/autossl/run",
            ];
            let out = run(self.host, &argv)?;
            Ok((!out.ok()).then(|| {
                format!(
                    "AutoSSL did not start: {}; run {}",
                    last_line(&out.stderr),
                    argv.join(" ")
                )
            }))
        })
        .map(|_| ())
    }

    /// Takes a pass of the checks, compares it with the `before` pass and records both it and the
    /// mapping report. Returns each critical failure by name.
    pub fn check(&self, pass: Pass) -> Result<Vec<String>> {
        let before = self.journal.checks_of(self.id(), Pass::Before)?;
        let renewed = matches!(
            self.journal.run(self.id())?.state,
            RunState::Verified | RunState::Cleaned
        );
        // The first answers of services that started a moment ago can come too late: one slow page
        // is no reason to undo a conversion, or to call a return failed.
        let mut pauses = [10, 30].into_iter();
        let (compared, mut failures) = loop {
            let mut now = self.parts.probe(self.host, &self.run.plan, pass)?;
            now.extend(checks::inner_pages_again(self.host, pass, &before));
            let mut compared = checks::compare(pass, &before, now);
            if renewed {
                checks::accept_renewed(&mut compared);
            }
            let failures: Vec<String> = compared
                .iter()
                .filter(|c| c.critical && c.state == CheckState::Failed)
                .map(|c| format!("{} {}", c.kind, c.subject))
                .collect();
            let pause = pauses.next().filter(|_| !failures.is_empty());
            let Some(seconds) = pause else {
                break (compared, failures);
            };
            say(
                self.host,
                &format!("asking again in {seconds} s: {}", failures.join(", ")),
            );
            if self.host.root() == Path::new("/") {
                std::thread::sleep(std::time::Duration::from_secs(seconds));
            }
        };
        self.journal.save_checks(self.id(), pass, &compared)?;
        if pass != Pass::BeforeAgain {
            failures.extend(self.map(pass)?);
        }
        Ok(failures)
    }

    /// Records the mapping report as the servers are now, and returns its critical rows by name.
    fn map(&self, pass: Pass) -> Result<Vec<String>> {
        // What the report reads from the servers itself decides for its kinds; an import's row
        // about one is a note. Only the import knows a mailing list.
        let read = self.parts.mapping(self.host, &self.run.plan)?;
        let imported = self.imported_rows()?;
        let lists = imported.iter().filter(|m| m.kind == "mailing-list");
        let failures = read
            .iter()
            .chain(lists)
            .filter(|m| checks::is_critical(m))
            .map(|m| format!("{} {} of {}", m.kind, m.subject, m.account))
            .collect();
        let rows = with_import_rows(read, imported);
        self.journal.save_mapping(self.id(), pass, &rows)?;
        Ok(failures)
    }

    /// The quarantine folders the run's renames wrote into.
    pub fn quarantine_folders(&self) -> Result<Vec<PathBuf>> {
        let mut folders = Vec::new();
        for s in self.journal.steps(self.id())? {
            if let (true, Undo::Rename { to, .. }) = (s.name.starts_with("quarantine "), &s.undo) {
                folders.push(quarantine_folder(to, self.id()));
            }
        }
        folders.sort();
        folders.dedup();
        Ok(folders)
    }
}

/// The run's own quarantine folder (named by its id) that holds a quarantine target.
pub fn quarantine_folder(to: &Path, id: &str) -> PathBuf {
    to.ancestors()
        .find(|a| a.file_name().is_some_and(|n| n == id))
        .map_or_else(|| Path::new(QUARANTINE_BASE).join(id), Path::to_path_buf)
}

pub fn apply(host: &dyn Host, parts: &dyn Parts, req: &ApplyRequest) -> Result<Applied> {
    if req.dry_run {
        return dry_run(host, parts, req).map(Applied::DryRun);
    }
    let _lock = lock::acquire(host)?;
    let journal = Journal::open(host)?;
    without_updates(host, || {
        let id = match &req.run_id {
            Some(id) => resume(host, &journal, id, req)?,
            None => start(host, parts, &journal, req)?,
        };
        say(host, &format!("run {id}"));
        let engine = Engine::load(host, parts, &journal, &id)?;
        sign_in_note(host, true);
        let driven = engine.drive();
        restart::leave(host);
        let state = driven?;
        let open = matches!(state, RunState::Running | RunState::RollbackFailed);
        sign_in_note(host, open);
        Ok(Applied::Run(id))
    })
}

fn start(
    host: &dyn Host,
    parts: &dyn Parts,
    journal: &Journal,
    req: &ApplyRequest,
) -> Result<String> {
    if let Some(open) = journal.open_run()? {
        return Err(LifecycleError::attention(
            "INPLACE_RUN_OPEN",
            format!(
                "run {id} is not finished: go on with apply --run-id {id} or roll it back",
                id = open.id
            ),
        ));
    }
    let detection = parts.detect(host)?;
    let plan = parts.plan(host, &detection, &req.installer_args)?;
    let (_, digest) = plan_json(&plan)?;
    let id = uuid::Uuid::new_v4().to_string();
    let at = now();
    journal.create_run(&RunRow {
        id: id.clone(),
        created: at.clone(),
        updated: at,
        panel: plan.detection.panel,
        panel_version: plan.detection.panel_version.clone(),
        system: format!("{} {}", plan.detection.os.id, plan.detection.os.version_id),
        options: RunOptions {
            cleanup_after_verify: req.cleanup_after_verify,
            no_auto_rollback: req.no_auto_rollback,
            installer_args: req.installer_args.clone(),
        },
        plan,
        plan_sha256: digest,
        phase: Phase::Preflight,
        state: RunState::Running,
    })?;
    Ok(id)
}

/// Whether the server started anew while a step brought packages. What their scripts wrote last
/// may be lost then, and the package database still holds them for installed (seen: Postfix with
/// an empty `master.cf`), so such a run only goes back.
pub fn restarted_in_install(host: &dyn Host, steps: &[StepRow]) -> bool {
    let stat = fs::read_to_string(host.path(Path::new("/proc/stat"))).unwrap_or_default();
    let started = (stat.lines())
        .find_map(|l| l.strip_prefix("btime "))
        .and_then(|t| t.trim().parse::<i64>().ok());
    steps.iter().any(|s| {
        s.state == StepState::Started
            && matches!(s.name.as_str(), PACKAGES_AHEAD | "install")
            && OffsetDateTime::parse(&s.started_at, &Rfc3339)
                .is_ok_and(|at| started.is_some_and(|boot| at.unix_timestamp() < boot))
    })
}

/// A resumed run keeps its plan and installer options; an option given again is added.
fn resume(host: &dyn Host, journal: &Journal, id: &str, req: &ApplyRequest) -> Result<String> {
    valid_run_id(id)?;
    let run = journal.run(id)?;
    match run.state {
        RunState::Running if restarted_in_install(host, &journal.steps(id)?) => {
            return Err(LifecycleError::attention(
                "INPLACE_RESTARTED_IN_INSTALL",
                format!(
                    "the server restarted while packages were being installed, so files written last may be empty: go back with rollback {id}, then start the conversion again"
                ),
            ));
        }
        RunState::Running | RunState::Verified => {}
        RunState::RollbackFailed => {
            return Err(LifecycleError::attention(
                "INPLACE_ROLLBACK_OPEN",
                format!("run {id} stopped in its rollback: finish it with rollback {id}"),
            ));
        }
        _ => {
            return Err(LifecycleError::previous_failure(
                "INPLACE_RUN_ENDED",
                format!("run {id} has ended; start a new run"),
            ));
        }
    }
    if !req.installer_args.is_empty() && req.installer_args != run.options.installer_args {
        return Err(LifecycleError::usage(
            "INPLACE_INSTALLER_OPTIONS_FIXED",
            "a resumed run keeps the installer options it started with",
        ));
    }
    let options = RunOptions {
        cleanup_after_verify: run.options.cleanup_after_verify || req.cleanup_after_verify,
        no_auto_rollback: run.options.no_auto_rollback || req.no_auto_rollback,
        installer_args: run.options.installer_args.clone(),
    };
    if options != run.options {
        journal.set_options(id, &options)?;
    }
    Ok(id.to_owned())
}

/// Removes a dry run's own folder when it ends.
struct DryWork(PathBuf);

impl Drop for DryWork {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn dry_run(host: &dyn Host, parts: &dyn Parts, req: &ApplyRequest) -> Result<Value> {
    if req.run_id.is_some() {
        return Err(LifecycleError::usage(
            "INPLACE_DRY_RUN_NEW",
            "a dry run plans a new run and takes no run id",
        ));
    }
    let detection = parts.detect(host)?;
    let plan = parts.plan(host, &detection, &req.installer_args)?;
    if !plan.refusals.is_empty() {
        return Ok(json!({ "plan": plan, "refused": true, "actions": [] }));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let planner = Planner {
        host,
        parts,
        plan: &plan,
        id: &id,
    };
    planner.check_plan()?;
    let ctx = run_ctx(&id, true);
    snapshot::check_space(host, &ctx.snapshot, plan.needed_bytes)?;
    private_dir(host, Path::new(JOURNAL_DIR))?;
    private_dir(host, &ctx.work)?;
    let _work = DryWork(host.path(&ctx.work));
    parts.stage(host, &ctx, &plan, &req.installer_args)?;
    let mut notices = Vec::new();
    let adoptions = plan
        .inventory
        .accounts
        .iter()
        .map(|a| {
            let list = parts.adoption(host, &ctx, &plan, a)?;
            check_change(host, a, &list.changes)?;
            notices.extend(list.notices);
            Ok((a, list.changes))
        })
        .collect::<Result<Vec<_>>>()?;
    parts.rehearse(host, &ctx, &plan)?;
    let before = parts.probe(host, &plan, Pass::Before)?;
    let groups = planner.unit_groups()?;
    let units = groups
        .restore_order()
        .iter()
        .map(|u| unit_state(host, u))
        .collect::<Result<Vec<_>>>()?;
    let packages = planner.packages()?;
    let archived = planner.archived()?;
    let mut actions = vec![
        json!({ "phase": "snapshot", "step": "snapshot-archive", "paths": archived }),
        json!({ "phase": "snapshot", "step": "snapshot-units", "units": groups.restore_order() }),
        json!({ "phase": "snapshot", "step": "snapshot-packages", "packages": packages }),
        json!({ "phase": "snapshot", "step": "snapshot-owners", "paths": planner.adopted_trees() }),
        json!({ "phase": "snapshot", "step": "snapshot-database-users" }),
        json!({ "phase": "snapshot", "step": "snapshot-manifest" }),
        json!({ "phase": "stage", "step": "stage" }),
    ];
    let steps = planner.cutover(&units, &packages, &archived, &adoptions, &|_| Ok(None))?;
    let mut quarantine = Vec::new();
    for planned in &steps {
        let mut action = json!({ "phase": "cutover", "step": planned.name, "undo": planned.undo });
        match &planned.act {
            Act::StopUnits(units) => {
                action["stop"] = json!(units.iter().map(|(u, _)| &u.unit).collect::<Vec<_>>());
                action["pause"] = json!(
                    units
                        .iter()
                        .filter(|(_, disable)| !disable)
                        .map(|(u, _)| &u.unit)
                        .collect::<Vec<_>>()
                );
            }
            Act::Quarantine { to, .. } => quarantine.push(quarantine_folder(to, &id)),
            Act::RemovePackages(names) => action["packages"] = json!(names),
            Act::Install => action["installerArgs"] = json!(req.installer_args),
            _ => {}
        }
        actions.push(action);
    }
    actions.push(json!({ "phase": "verify", "step": "verify" }));
    actions.push(json!({ "phase": "verify", "step": "tasks" }));
    if req.cleanup_after_verify {
        quarantine.sort();
        quarantine.dedup();
        let lists = cleanup::removals(&planner, &ctx, &quarantine, true, &[])?;
        for r in lists.removals {
            actions.push(json!({ "phase": "cleanup", "step": "remove", "removal": r }));
        }
        for r in lists.kept {
            actions.push(json!({ "phase": "cleanup", "step": "keep", "kept": r }));
        }
        actions.push(json!({ "phase": "cleanup", "step": "verify-final" }));
    }
    Ok(json!({
        "plan": plan,
        "refused": false,
        "notices": notices,
        "checks": before,
        "actions": actions,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inplace::model::{Check, MappingState};

    fn check(subject: &str, state: CheckState, before: Option<&str>, after: Option<&str>) -> Check {
        Check {
            kind: "site".into(),
            subject: subject.into(),
            state,
            critical: true,
            before: before.map(Into::into),
            after: after.map(Into::into),
            detail: None,
        }
    }

    #[test]
    fn a_pass_is_judged_against_the_answers_before_the_cutover() {
        let before = vec![
            check("same.test", CheckState::Passed, Some("200"), None),
            check("moved.test", CheckState::Passed, Some("200"), None),
            check("gone.test", CheckState::Passed, Some("200"), None),
            check("unknown.test", CheckState::NotProbed, None, None),
        ];
        let now = vec![
            check("same.test", CheckState::Passed, None, Some("200")),
            check("moved.test", CheckState::Passed, None, Some("500")),
            check("unknown.test", CheckState::Passed, None, Some("200")),
            check("portal", CheckState::Passed, None, Some("200")),
        ];
        let out = checks::compare(Pass::After, &before, now);
        let state = |s: &str| out.iter().find(|c| c.subject == s).unwrap().state;
        assert_eq!(state("same.test"), CheckState::Passed);
        assert_eq!(state("moved.test"), CheckState::Failed);
        assert_eq!(state("gone.test"), CheckState::Failed);
        assert_eq!(state("unknown.test"), CheckState::NotProbed);
        assert_eq!(state("portal"), CheckState::Passed);
        let same = out.iter().find(|c| c.subject == "same.test").unwrap();
        assert_eq!(same.before.as_deref(), Some("200"));
    }

    #[test]
    fn nested_paths_collapse_to_the_outermost() {
        let kept = outermost(vec![
            "/etc/nginx/conf.d".into(),
            "/etc/nginx".into(),
            "/etc/passwd".into(),
            "/etc/nginx".into(),
        ]);
        assert_eq!(
            kept,
            vec![PathBuf::from("/etc/nginx"), PathBuf::from("/etc/passwd")]
        );
    }

    #[test]
    fn a_quarantine_folder_is_found_from_its_rename() {
        let id = "0b9e0d3c-2f57-4c7e-9d4e-6f2f1c1b1a10";
        assert_eq!(
            quarantine_folder(
                &Path::new(QUARANTINE_BASE).join(id).join("usr/local/cpanel"),
                id
            ),
            Path::new(QUARANTINE_BASE).join(id)
        );
        assert_eq!(
            quarantine_folder(
                &Path::new("/data/.xpanel-inplace-quarantine")
                    .join(id)
                    .join("panel/x"),
                id
            ),
            Path::new("/data/.xpanel-inplace-quarantine").join(id)
        );
        assert!(valid_run_id(id).is_ok());
        assert!(valid_run_id("../etc").is_err());
    }

    fn row(kind: &str, subject: &str, state: MappingState, note: Option<&str>) -> Mapping {
        Mapping {
            account: "bob".into(),
            kind: kind.into(),
            subject: subject.into(),
            source: None,
            xpanel: None,
            state,
            note: note.map(Into::into),
        }
    }

    #[test]
    fn the_imports_rows_join_the_report_without_overriding_what_the_servers_show() {
        let live = vec![
            row("database", "bob_wp", MappingState::Converted, None),
            row("limit", "MAXPOP", MappingState::Same, Some("read here")),
            row("domain", "a.test", MappingState::Same, None),
        ];
        let imported = vec![
            row(
                "database",
                "bob_wp",
                MappingState::Converted,
                Some("database-renamed: the old name could not be kept here"),
            ),
            row("limit", "MAXPOP", MappingState::Same, Some("import note")),
            row(
                "domain",
                "a.test",
                MappingState::NotCarried,
                Some("not here"),
            ),
            row("owner", "root", MappingState::Same, None),
        ];
        let rows = with_import_rows(live, imported);
        let notes: Vec<(&str, MappingState, Option<&str>)> = rows
            .iter()
            .map(|r| (r.kind.as_str(), r.state, r.note.as_deref()))
            .collect();
        assert_eq!(
            notes,
            [
                (
                    "database",
                    MappingState::Converted,
                    Some("database-renamed: the old name could not be kept here")
                ),
                ("limit", MappingState::Same, Some("read here")),
                ("domain", MappingState::Same, None),
                ("owner", MappingState::Same, None),
            ]
        );
    }

    #[test]
    fn csf_gets_xpanels_ports_once_and_keeps_its_own() {
        let text = "# TCP_IN is a list\nTESTING = \"0\"\nTCP_IN = \"22,80,2222\"\nTCP_OUT = \"80\"\nUDP_IN = \"\"\n";
        let rules = ["80,2083/tcp", "53", "30000:35000/tcp"];
        let opened = csf_with(text, &rules);
        assert_eq!(
            opened,
            "# TCP_IN is a list\nTESTING = \"0\"\nTCP_IN = \"22,80,2222,2083,53,30000:35000\"\nTCP_OUT = \"80\"\nUDP_IN = \"53\"\n"
        );
        assert_eq!(csf_with(&opened, &rules), opened, "run again");
        let firewalld = [
            "--add-port=80/tcp",
            "--add-port=2083/tcp",
            "--add-port=53/tcp",
            "--add-port=53/udp",
            "--add-port=30000-35000/tcp",
        ];
        assert_eq!(firewalld_ports(&rules), firewalld);
    }
}
