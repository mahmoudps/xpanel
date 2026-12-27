//! What systemd holds of the units a generation runs, read with one question. One `systemctl`
//! run per unit makes every change take seconds on a server with hundreds of accounts.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::executor::HostAction;

#[derive(Debug, PartialEq, Eq)]
struct UnitState {
    /// The unit's own name; the name asked may be an alias.
    id: String,
    active: String,
    file: String,
    stale: bool,
    /// The generation itself started the unit, on the files as they are now.
    fresh: bool,
}

/// `None` when systemd did not answer: nothing is known of any unit then.
pub struct UnitStates(Option<BTreeMap<String, UnitState>>);

impl UnitStates {
    pub fn question(units: &[String]) -> Vec<String> {
        [
            "/usr/bin/systemctl",
            "show",
            "--property=Id,ActiveState,UnitFileState,NeedDaemonReload",
            "--",
        ]
        .into_iter()
        .map(str::to_owned)
        .chain(units.iter().cloned())
        .collect()
    }

    /// The answer holds one block for each unit in the order asked. An alias answers under its
    /// own unit's name, so the order is what ties a block to a unit.
    pub fn read(units: &[String], answer: Option<&str>) -> Self {
        let blocks: Vec<&str> = answer
            .unwrap_or_default()
            .split("\n\n")
            .map(str::trim)
            .filter(|b| !b.is_empty())
            .collect();
        if answer.is_none() || blocks.len() != units.len() {
            return Self(None);
        }
        let value = |block: &str, key: &str| {
            block
                .lines()
                .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
                .unwrap_or_default()
                .to_owned()
        };
        Self(Some(
            units
                .iter()
                .cloned()
                .zip(blocks.into_iter().map(|block| UnitState {
                    id: value(block, "Id"),
                    active: value(block, "ActiveState"),
                    file: value(block, "UnitFileState"),
                    stale: value(block, "NeedDaemonReload") == "yes",
                    fresh: false,
                }))
                .collect(),
        ))
    }

    /// Every loaded unit with what it does now: one short answer at any number of units, where
    /// `show` costs a few milliseconds for each.
    pub fn activity_question() -> Vec<String> {
        [
            "/usr/bin/systemctl",
            "list-units",
            "--all",
            "--full",
            "--plain",
            "--no-legend",
        ]
        .map(str::to_owned)
        .to_vec()
    }

    /// The state of `units` right after a reload of the manager, when nothing is stale and `show`
    /// costs several milliseconds for each: `list` answers `activity_question` and `enabled`
    /// comes from `enabled_units`. The second value names the units these two do not tell of: one
    /// that is not loaded or goes by another name, and one of `switched` (the units a step
    /// enables or disables) without a link.
    pub fn listed(
        units: &BTreeSet<&str>,
        switched: &BTreeSet<&str>,
        list: &str,
        enabled: &BTreeSet<String>,
    ) -> (Self, Vec<String>) {
        let active = activity(list);
        let mut known = BTreeMap::new();
        let mut rest = Vec::new();
        for unit in units {
            let linked = enabled.contains(*unit);
            match active.get(unit) {
                Some(state) if linked || !switched.contains(unit) => {
                    let state = UnitState {
                        id: (*unit).to_owned(),
                        active: (*state).to_owned(),
                        file: if linked { "enabled" } else { "" }.to_owned(),
                        stale: false,
                        fresh: false,
                    };
                    known.insert((*unit).to_owned(), state);
                }
                _ => rest.push((*unit).to_owned()),
            }
        }
        (Self(Some(known)), rest)
    }

    /// Both answers as one; nothing is known when one of them is missing.
    pub fn and(self, other: Self) -> Self {
        Self(self.0.zip(other.0).map(|(mut all, more)| {
            all.extend(more);
            all
        }))
    }

    /// Takes what each unit does now from a fresh answer, after a step that can end units but
    /// enables none and writes no unit file. Without an answer nothing is known any more.
    pub fn refresh_activity(&mut self, answer: Option<&str>) {
        let Some(answer) = answer else {
            self.0 = None;
            return;
        };
        let active = activity(answer);
        for unit in self.0.iter_mut().flat_map(BTreeMap::values_mut) {
            unit.active = active
                .get(unit.id.as_str())
                .copied()
                .unwrap_or_default()
                .to_owned();
        }
    }

    /// Takes a start that went well, under every name the unit was asked by. One that ran before
    /// has not read its files again.
    pub fn started(&mut self, unit: &str) {
        let Some(units) = self.0.as_mut() else {
            return;
        };
        let Some(id) = units.get(unit).map(|state| state.id.clone()) else {
            return;
        };
        for state in units.values_mut().filter(|state| state.id == id) {
            if matches!(state.active.as_str(), "inactive" | "failed" | "") {
                state.active = "active".to_owned();
                state.fresh = true;
            }
        }
    }

    /// After a step that may write a file a started unit has read.
    pub fn files_changed(&mut self) {
        for unit in self.0.iter_mut().flat_map(BTreeMap::values_mut) {
            unit.fresh = false;
        }
    }

    /// Whether the manager may still run one of the units from an older file than the one on disk.
    pub fn any_stale(&self) -> bool {
        self.0
            .as_ref()
            .is_none_or(|units| units.values().any(|u| u.stale))
    }

    pub fn failed(&self, unit: &str) -> bool {
        let state = self.0.as_ref().and_then(|units| units.get(unit));
        state.is_some_and(|state| state.active == "failed")
    }

    /// Whether the unit is already as `verb` leaves it. Every state but the plain ones (static,
    /// generated, activating, failed) is left to systemctl itself.
    pub fn already(&self, verb: &str, unit: &str) -> bool {
        let Some(state) = self.0.as_ref().and_then(|units| units.get(unit)) else {
            return false;
        };
        match verb {
            "enable" => state.file == "enabled",
            "disable" => state.file == "disabled",
            "start" => state.active == "active",
            "stop" => state.active == "inactive",
            // The signal of a reload in the second of the start ends OpenLiteSpeed, and Apache 2.4.37
            // loses the one of a stop: systemd then waits 90 seconds for it.
            "reload" | "restart" => state.active == "active" && state.fresh,
            _ => false,
        }
    }
}

/// The steps that bring back what a change ends of `ends`: a unit that runs is started, one that
/// starts with the server is enabled. A socket comes before the service that takes it over, and
/// both before a timer. `list` answers `UnitStates::activity_question`. A run of a scheduled task
/// is left ended: its timer starts the next one.
pub fn way_back(ends: &BTreeSet<&str>, list: &str, enabled: &BTreeSet<String>) -> Vec<HostAction> {
    let active = activity(list);
    let mut units: Vec<&str> = ends
        .iter()
        .copied()
        .filter(|unit| !(unit.starts_with("xpanel-cron-") && unit.ends_with(".service")))
        .collect();
    units.sort_by_key(|unit| {
        [".socket", ".service", ".timer"]
            .iter()
            .position(|kind| unit.ends_with(kind))
    });
    let mut steps = Vec::new();
    for unit in units {
        let name = crate::web_engine::full_name(unit);
        let runs = active
            .get(name.as_str())
            .is_some_and(|state| ["active", "activating", "reloading"].contains(state));
        for (verb, wanted) in [("enable", enabled.contains(&name)), ("start", runs)] {
            if wanted {
                steps.push(HostAction::Systemd {
                    verb: verb.to_owned(),
                    unit: unit.to_owned(),
                });
            }
        }
    }
    steps
}

/// Unit and active state of each line of an answer to `UnitStates::activity_question`.
fn activity(answer: &str) -> BTreeMap<&str, &str> {
    answer
        .lines()
        .filter_map(|line| {
            let mut columns = line.split_whitespace();
            Some((columns.next()?, columns.nth(1)?))
        })
        .collect()
}

/// The units another unit of systemd's folder `root` starts, which is what makes one enabled.
pub fn enabled_units(root: &Path) -> BTreeSet<String> {
    let names = |dir: &Path| {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .collect::<Vec<_>>()
    };
    names(root)
        .iter()
        .filter(|dir| {
            dir.extension()
                .is_some_and(|kind| kind == "wants" || kind == "requires")
        })
        .flat_map(|dir| names(dir))
        .filter_map(|link| Some(link.file_name()?.to_str()?.to_owned()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{HostAction, UnitStates, enabled_units, way_back};
    use std::collections::BTreeSet;

    const ANSWER: &str = "Id=mariadb.service\nActiveState=active\nUnitFileState=enabled\nNeedDaemonReload=no\n\n\
        Id=b.service\nActiveState=inactive\nUnitFileState=disabled\nNeedDaemonReload=no\n\n\
        Id=c.service\nActiveState=failed\nUnitFileState=static\nNeedDaemonReload=no\n";

    fn units(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| (*n).to_owned()).collect()
    }

    #[test]
    fn a_unit_already_as_the_verb_leaves_it_needs_no_run() {
        let asked = units(&["mysql", "b.service", "c.service"]);
        let states = UnitStates::read(&asked, Some(ANSWER));
        assert!(states.already("enable", "mysql") && states.already("start", "mysql"));
        assert!(!states.already("disable", "mysql") && !states.already("stop", "mysql"));
        assert!(states.already("disable", "b.service") && states.already("stop", "b.service"));
        assert!(!states.already("enable", "b.service") && !states.already("start", "b.service"));
        // A restart of a unit that ran before always runs, and so does anything about a unit in
        // another state.
        assert!(!states.already("restart", "mysql") && !states.already("reload", "mysql"));
        for verb in ["enable", "disable", "start", "stop"] {
            assert!(!states.already(verb, "c.service"), "{verb}");
            assert!(!states.already(verb, "not-asked.service"), "{verb}");
        }
        assert!(states.failed("c.service"));
        assert!(!states.failed("mysql") && !states.failed("not-asked.service"));
    }

    #[test]
    fn after_a_reload_only_what_the_lists_leave_open_is_asked_for() {
        let dir = crate::test_dir::TestDir::new("xpanel-unit-links");
        let wants = dir.join("multi-user.target.wants");
        std::fs::create_dir_all(&wants).unwrap();
        std::fs::create_dir_all(dir.join("pool.service.d")).unwrap();
        std::fs::write(dir.join("pool.service.d/off.service"), "").unwrap();
        std::os::unix::fs::symlink("/nowhere/pool.service", wants.join("pool.service")).unwrap();
        let enabled = enabled_units(&dir);
        assert_eq!(enabled, BTreeSet::from(["pool.service".to_owned()]));
        let (known, rest) = UnitStates::listed(
            &BTreeSet::from(["mysql", "off.service", "pool.service", "pool.socket"]),
            &BTreeSet::from(["mysql", "off.service", "pool.service"]),
            "  pool.service loaded inactive dead    A pool\n\
               pool.socket  loaded active   running A socket\n\
               off.service  loaded inactive dead    Off\n",
            &enabled,
        );
        assert_eq!(rest, ["mysql", "off.service"]);
        let asked = "Id=mariadb.service\nActiveState=active\nUnitFileState=enabled\nNeedDaemonReload=no\n\n\
            Id=off.service\nActiveState=inactive\nUnitFileState=disabled\nNeedDaemonReload=no\n";
        let mut states = known.and(UnitStates::read(&rest, Some(asked)));
        assert!(states.already("enable", "pool.service") && states.already("stop", "pool.service"));
        assert!(!states.already("start", "pool.service") && states.already("start", "pool.socket"));
        assert!(states.already("start", "mysql") && states.already("disable", "off.service"));
        assert!(!states.any_stale());
        states.refresh_activity(Some("pool.service loaded active running A pool\n"));
        assert!(states.already("start", "pool.service") && !states.already("start", "pool.socket"));
        // Without an answer for the rest nothing is known of any unit.
        assert!(states.and(UnitStates::read(&rest, None)).any_stale());
    }

    #[test]
    fn what_a_refused_change_ended_comes_back_as_it_was() {
        let ends = BTreeSet::from([
            "pure-ftpd",
            "xpanel-caldav-a.service",
            "xpanel-caldav-a.socket",
            "xpanel-cron-a-1.service",
            "xpanel-cron-a-1.timer",
            "xpanel-php-fpm-a-8.4.service",
        ]);
        let list = "pure-ftpd.service loaded active running FTP\n\
                    xpanel-caldav-a.service loaded active running Calendar\n\
                    xpanel-caldav-a.socket loaded active running Calendar\n\
                    xpanel-cron-a-1.service loaded activating start Job\n\
                    xpanel-cron-a-1.timer loaded active waiting Job\n\
                    xpanel-php-fpm-a-8.4.service loaded inactive dead PHP\n";
        let enabled = ["pure-ftpd.service", "xpanel-cron-a-1.timer"];
        let steps: Vec<String> = way_back(&ends, list, &enabled.map(str::to_owned).into())
            .iter()
            .map(|step| match step {
                HostAction::Systemd { verb, unit } => format!("{verb} {unit}"),
                other => panic!("{other:?}"),
            })
            .collect();
        // The run of the task is not started a second time, and the idle pool stays idle.
        assert_eq!(
            steps,
            [
                "enable pure-ftpd",
                "start pure-ftpd",
                "start xpanel-caldav-a.socket",
                "start xpanel-caldav-a.service",
                "enable xpanel-cron-a-1.timer",
                "start xpanel-cron-a-1.timer",
            ]
        );
    }

    #[test]
    fn a_unit_that_has_just_started_needs_no_reload_and_no_restart() {
        let off =
            "Id=httpd.service\nActiveState=inactive\nUnitFileState=disabled\nNeedDaemonReload=no";
        let mut web = UnitStates::read(
            &units(&["httpd", "httpd.service"]),
            Some(&format!("{off}\n\n{off}\n")),
        );
        web.started("httpd");
        assert!(web.already("restart", "httpd.service") && web.already("reload", "httpd"));
        web.files_changed();
        assert!(!web.already("restart", "httpd.service"));

        let asked = units(&["mysql", "b.service", "c.service"]);
        let mut states = UnitStates::read(&asked, Some(ANSWER));
        // Not loaded any more, as an engine that is off.
        states.refresh_activity(Some("mariadb.service loaded active running MariaDB\n"));
        for unit in ["mysql", "b.service", "not-asked.service"] {
            states.started(unit);
        }
        assert!(states.already("reload", "b.service") && states.already("start", "b.service"));
        for verb in ["reload", "restart"] {
            assert!(!states.already(verb, "mysql"), "it ran before");
        }
        assert!(!states.already("reload", "c.service"));
        states.files_changed();
        assert!(!states.already("reload", "b.service"));
        assert!(states.already("start", "b.service"));
    }

    #[test]
    fn a_step_that_can_end_units_is_followed_by_what_they_do_now() {
        let asked = units(&["mysql", "b.service", "c.service"]);
        let mut states = UnitStates::read(&asked, Some(ANSWER));
        states.refresh_activity(Some(
            "mariadb.service loaded inactive dead    MariaDB database server\n\
             b.service       loaded active   running The b service\n",
        ));
        assert!(!states.already("start", "mysql") && states.already("stop", "mysql"));
        assert!(states.already("start", "b.service"));
        assert!(states.already("enable", "mysql") && states.already("disable", "b.service"));
        assert!(!states.already("start", "c.service") && !states.already("stop", "c.service"));
        states.refresh_activity(None);
        assert!(!states.already("enable", "mysql") && states.any_stale());
    }

    #[test]
    fn only_a_unit_on_an_older_file_needs_a_manager_reload() {
        let asked = units(&["a", "b", "c"]);
        assert!(!UnitStates::read(&asked, Some(ANSWER)).any_stale());
        let one_stale = ANSWER.replacen("NeedDaemonReload=no", "NeedDaemonReload=yes", 1);
        assert!(UnitStates::read(&asked, Some(&one_stale)).any_stale());
        assert!(!UnitStates::read(&[], Some("")).any_stale());
    }

    #[test]
    fn an_answer_that_does_not_fit_the_question_proves_nothing() {
        for states in [
            UnitStates::read(&units(&["a", "b"]), Some(ANSWER)),
            UnitStates::read(&units(&["a", "b", "c"]), None),
        ] {
            assert!(states.any_stale());
            assert!(!states.already("start", "a") && !states.already("stop", "b"));
        }
    }
}
