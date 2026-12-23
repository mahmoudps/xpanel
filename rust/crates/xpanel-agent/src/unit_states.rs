//! What systemd holds of the units a generation runs, read with one question. One `systemctl`
//! run per unit makes every change take seconds on a server with hundreds of accounts.

use std::collections::BTreeMap;

#[derive(Debug, PartialEq, Eq)]
struct UnitState {
    /// The unit's own name; the name asked may be an alias.
    id: String,
    active: String,
    file: String,
    stale: bool,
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

    /// Takes what each unit does now from a fresh answer, after a step that can end units but
    /// enables none and writes no unit file. Without an answer nothing is known any more.
    pub fn refresh_activity(&mut self, answer: Option<&str>) {
        let Some(answer) = answer else {
            self.0 = None;
            return;
        };
        let active: BTreeMap<&str, &str> = answer
            .lines()
            .filter_map(|line| {
                let mut columns = line.split_whitespace();
                Some((columns.next()?, columns.nth(1)?))
            })
            .collect();
        for unit in self.0.iter_mut().flat_map(BTreeMap::values_mut) {
            unit.active = active
                .get(unit.id.as_str())
                .copied()
                .unwrap_or_default()
                .to_owned();
        }
    }

    /// Whether the manager may still run one of the units from an older file than the one on disk.
    pub fn any_stale(&self) -> bool {
        self.0
            .as_ref()
            .is_none_or(|units| units.values().any(|u| u.stale))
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
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::UnitStates;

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
        // A restart or reload always runs, and so does anything about a unit in another state.
        assert!(!states.already("restart", "mysql") && !states.already("reload", "mysql"));
        for verb in ["enable", "disable", "start", "stop"] {
            assert!(!states.already(verb, "c.service"), "{verb}");
            assert!(!states.already(verb, "not-asked.service"), "{verb}");
        }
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
