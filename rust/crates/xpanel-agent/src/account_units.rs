//! The systemd units that belong to one account, and what an activation does when one of them
//! does not start. Every generation holds the units of all accounts, so a container that ends or
//! a cache that cannot start would otherwise stop the changes of everyone else. Such a failure
//! is recorded instead, and the health pages of the account and of the server show it. A folder or
//! a file inside an account's home follows the same rule: the account can make either fail.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use xpanel_core::{Result, XpanelError};
use xpanel_lifecycle::safe_path;
use xpanel_state::atomic::atomic_write_json;

use crate::account_pools::Pool;
use crate::executor::{HostAction, LinuxHostExecutor};
use crate::ports::is_valid_username;
use crate::unit_states::UnitStates;

const UNIT_DIR: &str = "/etc/systemd/system";
const RECORD: &str = "generations/account-units.json";
const MAX_MESSAGE_CHARS: usize = 500;
/// What the units that fail may take of one activation. Past it, a unit nothing changed is left
/// for a later one, so units that hang cannot use up the activation's deadline.
const FAILING_TIME: Duration = Duration::from_secs(60);

/// The unit families the compiler renders for each account, by the word after `xpanel-`. A
/// scheduled task counts by its timer only: its service ends with the exit code of the
/// account's own command.
const FAMILIES: [&str; 12] = [
    "app",
    "appproxy",
    "caldav",
    "cron",
    "ctr",
    "ctrns",
    "ctrproxy",
    "memcached",
    "php-fpm",
    "redis",
    "webdisk",
    "webdiskd",
];
pub const PHP_POOL: &str = "php-fpm";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountUnit<'a> {
    pub family: &'static str,
    pub username: &'a str,
    /// The object's own part of the name, or the username when the account has one such unit.
    pub name: &'a str,
}

/// The account a unit belongs to, or `None` for a unit the server shares.
pub fn account_unit(unit: &str) -> Option<AccountUnit<'_>> {
    let (stem, suffix) = unit.strip_prefix("xpanel-")?.rsplit_once('.')?;
    let (family, rest) = FAMILIES.iter().find_map(|family| {
        let rest = stem.strip_prefix(family)?.strip_prefix('-')?;
        Some((*family, rest))
    })?;
    if family == "cron" && suffix != "timer" {
        return None;
    }
    // A username holds no dash.
    let (username, name) = rest.split_once('-').unwrap_or((rest, rest));
    is_valid_username(username).then_some(AccountUnit {
        family,
        username,
        name,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnitFailure {
    pub username: String,
    /// The unit, or the path of what could not be done inside the home.
    pub unit: String,
    pub message: String,
    /// The path is a file's, so a folder there does not end the failure.
    #[serde(default)]
    pub file: bool,
    /// The path is a part of the configuration that the saved settings do not render to.
    #[serde(default)]
    pub settings: bool,
}

fn failure(unit: &str, username: &str, message: &str) -> UnitFailure {
    UnitFailure {
        username: username.to_owned(),
        unit: unit.to_owned(),
        message: message.chars().take(MAX_MESSAGE_CHARS).collect(),
        file: false,
        settings: false,
    }
}

/// The refusal of a change for what failed in `username`, which it names when several accounts
/// change together.
pub fn of_one(changing: &BTreeSet<&str>, username: &str, mut err: XpanelError) -> XpanelError {
    if changing.len() > 1 {
        err.message = format!("{username}: {}", err.message);
    }
    err
}

/// The failures of account units one activation went past.
pub struct AccountUnitFailures<'a> {
    usernames: BTreeSet<&'a str>,
    /// The accounts whose own change is being applied: one, or those saved together.
    changing: BTreeSet<&'a str>,
    changed_files: &'a BTreeSet<&'a str>,
    /// New PHP pools whose sites leave a pool that runs.
    replacing: BTreeSet<&'a str>,
    failed: BTreeMap<String, UnitFailure>,
    failing_time: Duration,
}

impl<'a> AccountUnitFailures<'a> {
    pub fn new(
        usernames: impl Iterator<Item = &'a str>,
        changing: impl IntoIterator<Item = &'a str>,
        changed_files: &'a BTreeSet<&'a str>,
    ) -> Self {
        Self {
            usernames: usernames.collect(),
            changing: changing.into_iter().collect(),
            changed_files,
            replacing: BTreeSet::new(),
            failed: BTreeMap::new(),
            failing_time: Duration::ZERO,
        }
    }

    /// Refuses the change when one of these pools does not start, whoever makes it: the pool it
    /// replaces still runs, and the sites go on with that one.
    pub fn replacing(mut self, pools: BTreeSet<&'a str>) -> Self {
        self.replacing = pools;
        self
    }

    /// Says of a pool in [`Self::replacing`] what its failure means for the sites.
    pub fn explained(&self, unit: &str, err: XpanelError) -> XpanelError {
        match account_unit(unit) {
            Some(pool) if self.replacing.contains(unit) => {
                let (version, username) = (pool.name, pool.username);
                let message = format!(
                    "PHP {version} did not start for the account {username}, so its sites stay on the PHP version they had: {}",
                    err.message
                );
                XpanelError { message, ..err }
            }
            _ => err,
        }
    }

    /// The account unit an action runs, and whether this activation wrote what it runs from.
    fn owned<'b>(&self, action: &'b HostAction) -> Option<(&'b str, AccountUnit<'b>, bool)> {
        let (unit, inputs): (_, &[String]) = match action {
            HostAction::Systemd { unit, .. } => (unit, &[]),
            HostAction::RestartOnChange { unit, inputs } => (unit, inputs),
            HostAction::OpenSocket { service, .. } => (service, &[]),
            _ => return None,
        };
        let owner = account_unit(unit).filter(|u| self.usernames.contains(u.username))?;
        let written = self
            .changed_files
            .contains(format!("{UNIT_DIR}/{unit}").as_str())
            || inputs
                .iter()
                .any(|p| self.changed_files.contains(p.as_str()));
        Some((unit, owner, written))
    }

    /// The restart of a PHP pool that this activation wrote, of another account or of several
    /// changing ones: these run together. Every other step of a pool runs in its place.
    pub fn changed_pool<'b>(&self, action: &'b HostAction) -> Option<Pool<'b>> {
        if !matches!(action, HostAction::RestartOnChange { .. }) {
            return None;
        }
        let (unit, owner, true) = self.owned(action)? else {
            return None;
        };
        let alone = self.changing.len() == 1 && self.changing.contains(owner.username);
        (owner.family == PHP_POOL && !alone).then_some(Pool {
            unit,
            version: owner.name,
            tells: true,
            action,
        })
    }

    /// Whether an action runs a unit of an account whose own change is being applied. Only such a
    /// one is waited for as long as it may take: a unit of another account that hangs would hold
    /// this change.
    pub fn is_of_the_change(&self, action: &HostAction) -> bool {
        self.owned(action)
            .is_some_and(|(_, unit, _)| self.changing.contains(unit.username))
    }

    /// Whether to leave a unit that does not run, and that nothing changed, for a later
    /// activation.
    pub fn leave(&mut self, action: &HostAction) -> bool {
        if self.failing_time < FAILING_TIME {
            return false;
        }
        let Some((unit, owner, false)) = self.owned(action) else {
            return false;
        };
        let message = "not started: other units that fail took the time of this change";
        self.failed
            .entry(unit.to_owned())
            .or_insert_with(|| failure(unit, owner.username, message));
        true
    }

    /// Decides over a post action that failed: `Ok` records it and lets the activation go on.
    /// It still stops for a unit the server shares and for a unit the account's own change just
    /// wrote: that change is refused and undone. Whether a change breaks PHP for everyone is
    /// decided by [`crate::account_pools::restart`].
    pub fn pass(&mut self, action: &HostAction, err: XpanelError, took: Duration) -> Result<()> {
        let Some((unit, owner, written)) = self.owned(action) else {
            return Err(err);
        };
        if written && (self.changing.contains(owner.username) || self.replacing.contains(unit)) {
            return Err(of_one(&self.changing, owner.username, err));
        }
        tracing::warn!(account = owner.username, unit, error = %err.message, "a unit of one account did not start; the change goes on");
        self.failing_time += took;
        self.failed
            .entry(unit.to_owned())
            .or_insert_with(|| failure(unit, owner.username, &err.message));
        Ok(())
    }

    pub fn into_list(self) -> Vec<UnitFailure> {
        self.failed.into_values().collect()
    }
}

/// What one account's home may take of an activation with steps that fail or hang.
const FAILING_HOME_TIME: Duration = Duration::from_secs(10);

/// The steps inside the homes of accounts one activation went past.
pub struct HomeFailures<'a> {
    /// The homes with their accounts.
    homes: Vec<(&'a str, &'a str)>,
    changing: BTreeSet<&'a str>,
    actor: &'a str,
    failed: BTreeMap<String, UnitFailure>,
    time: BTreeMap<&'a str, Duration>,
}

impl<'a> HomeFailures<'a> {
    pub fn new(
        homes: impl Iterator<Item = (&'a str, &'a str)>,
        changing: impl IntoIterator<Item = &'a str>,
        actor: &'a str,
    ) -> Self {
        Self {
            homes: homes.collect(),
            changing: changing.into_iter().collect(),
            actor,
            failed: BTreeMap::new(),
            time: BTreeMap::new(),
        }
    }

    fn owner(&self, path: &str) -> Option<&'a str> {
        self.homes
            .iter()
            .filter(|(home, _)| Path::new(path).starts_with(home))
            .max_by_key(|(home, _)| home.len())
            .map(|(_, username)| *username)
    }

    /// The path an action works on, when that is inside an account's home. The home itself is
    /// not: the account cannot replace it, so a failure there is the server's.
    pub fn path_of<'b>(&self, action: &'b HostAction) -> Option<&'b str> {
        let path = match action {
            HostAction::LabelAccountDirs { home, .. } | HostAction::LetEngineRead { home, .. } => {
                home
            }
            HostAction::EnsureDir { path, .. } | HostAction::MakeAccountDir { path, .. }
                if !self.homes.iter().any(|(home, _)| home == path) =>
            {
                path
            }
            _ => return None,
        };
        self.owner(path).map(|_| path.as_str())
    }

    /// Whether to leave a step because the home it is in used up its time.
    pub fn leave(&mut self, path: &str) -> bool {
        let Some(username) = self.owner(path) else {
            return false;
        };
        if self
            .time
            .get(username)
            .is_none_or(|t| *t < FAILING_HOME_TIME)
        {
            return false;
        }
        let message = "not done: other steps in this home took the time of this change";
        self.failed
            .entry(path.to_owned())
            .or_insert_with(|| failure(path, username, message));
        true
    }

    /// Decides over a step at `path` that failed: `Ok` records it and lets the activation go on.
    /// It still stops for a path outside every home, for a step the account's own change brought
    /// (`new`), and for every change the account itself makes, which then says what is wrong. An
    /// administrator can always change an account whose home is broken, to suspend it for one.
    pub fn pass(&mut self, path: &str, new: bool, err: XpanelError, took: Duration) -> Result<()> {
        let Some(username) = self.owner(path) else {
            return Err(err);
        };
        if self.changing.contains(username) && (new || self.actor == username) {
            return Err(of_one(&self.changing, username, err));
        }
        tracing::warn!(account = username, path, error = %err.message, "a step inside one account's home failed; the change goes on");
        *self.time.entry(username).or_default() += took;
        self.failed
            .entry(path.to_owned())
            .or_insert_with(|| failure(path, username, &err.message));
        Ok(())
    }

    /// [`Self::pass`] for a file that could not be written or removed.
    pub fn pass_file(&mut self, path: &str, new: bool, err: XpanelError) -> Result<()> {
        self.pass(path, new, err, Duration::ZERO)?;
        if let Some(failed) = self.failed.get_mut(path) {
            failed.file = true;
        }
        Ok(())
    }

    pub fn into_list(self) -> Vec<UnitFailure> {
        self.failed.into_values().collect()
    }
}

/// Whether the last activation went past a step inside a home, which the next one tries again.
pub fn home_step_failed(state_root: &Path) -> bool {
    let mut recorded = recorded(state_root).into_iter();
    recorded.any(|f| f.is_path() && !f.settings)
}

impl UnitFailure {
    /// A part of an account's configuration, named by its file, that does not render.
    pub fn of_settings(path: &str, username: &str, message: &str) -> Self {
        Self {
            file: true,
            settings: true,
            ..failure(path, username, message)
        }
    }

    pub fn is_path(&self) -> bool {
        self.unit.starts_with('/')
    }

    /// Whether the account made the folder that was missing since.
    fn put_right(&self) -> bool {
        self.is_path() && !self.file && safe_path::folder(Path::new(&self.unit), false).is_ok()
    }
}

fn record_path(state_root: &Path) -> PathBuf {
    state_root.join(RECORD)
}

/// Keeps what the last activation went past, in place of the one before it.
pub fn save(state_root: &Path, failures: &[UnitFailure]) -> Result<()> {
    atomic_write_json(&record_path(state_root), failures, 0o600, None)
}

/// Adds a unit that failed after its activation.
pub fn record(state_root: &Path, unit: &str, message: &str) -> Result<()> {
    let Some(owner) = account_unit(unit) else {
        return Ok(());
    };
    let mut failures = recorded(state_root);
    failures.retain(|f| f.unit != unit);
    failures.push(failure(unit, owner.username, message));
    save(state_root, &failures)
}

pub fn recorded(state_root: &Path) -> Vec<UnitFailure> {
    std::fs::read(record_path(state_root))
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default()
}

/// The account units that do not run now, from systemd's list of units and the failures the last
/// activation recorded.
fn failing(listed: &str, recorded: Vec<UnitFailure>) -> Vec<UnitFailure> {
    let mut active = BTreeSet::new();
    let mut found = BTreeMap::new();
    for line in listed.lines() {
        let mut columns = line.split_whitespace();
        let (Some(unit), Some(load), Some(state)) =
            (columns.next(), columns.next(), columns.next())
        else {
            continue;
        };
        if state == "active" {
            active.insert(unit);
        } else if (state == "failed" || load == "bad-setting")
            && let Some(owner) = account_unit(unit)
        {
            let message = format!("systemd: {load} {state}");
            found.insert(unit.to_owned(), failure(unit, owner.username, &message));
        }
    }
    for f in recorded {
        if !active.contains(f.unit.as_str()) {
            found.insert(f.unit.clone(), f);
        }
    }
    found.into_values().collect()
}

/// `None` when systemd did not answer.
pub async fn read(executor: &LinuxHostExecutor, state_root: &Path) -> Option<Vec<UnitFailure>> {
    let answer = executor
        .run_command(&UnitStates::activity_question())
        .await
        .ok()
        .filter(|r| r.ok)?;
    let mut recorded = recorded(state_root);
    recorded.retain(|f| !f.put_right());
    Some(failing(&answer.stdout, recorded))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::xpanel_err;
    use xpanel_core::ErrorCode;

    fn start(unit: &str) -> HostAction {
        HostAction::Systemd {
            verb: "start".to_owned(),
            unit: unit.to_owned(),
        }
    }

    fn refused() -> XpanelError {
        xpanel_err(ErrorCode::ConfigTestFailed, "systemctl start failed")
    }

    #[test]
    fn a_unit_names_its_account_and_a_shared_one_none() {
        for (unit, family, username, name) in [
            (
                "xpanel-ctr-alice-shop-db.service",
                "ctr",
                "alice",
                "shop-db",
            ),
            ("xpanel-ctrns-alice.service", "ctrns", "alice", "alice"),
            (
                "xpanel-ctrproxy-alice-web.socket",
                "ctrproxy",
                "alice",
                "web",
            ),
            (
                "xpanel-php-fpm-alice-8.3.service",
                "php-fpm",
                "alice",
                "8.3",
            ),
            (
                "xpanel-memcached-alice.service",
                "memcached",
                "alice",
                "alice",
            ),
            ("xpanel-cron-alice-3ae0.timer", "cron", "alice", "3ae0"),
        ] {
            assert_eq!(
                account_unit(unit),
                Some(AccountUnit {
                    family,
                    username,
                    name
                })
            );
        }
        for unit in [
            "nginx.service",
            "xpanel-api.service",
            "xpanel-task-alice.timer",
            "xpanel-cron-alice-3ae0.service",
            "xpanel-podclean-alice.service",
            "xpanel-app-restart@xpanel-app-alice-shop.service",
        ] {
            assert_eq!(account_unit(unit), None, "{unit}");
        }
    }

    #[test]
    fn one_accounts_unit_is_recorded_and_a_shared_one_stops_the_activation() {
        let changed = BTreeSet::from(["/etc/systemd/system/xpanel-ctr-alice-bad.service"]);
        let mut failures =
            AccountUnitFailures::new(["alice", "bob"].into_iter(), Some("bob"), &changed);
        for unit in [
            "xpanel-ctr-alice-bad.service",
            "xpanel-cron-alice-3ae0.timer",
        ] {
            failures
                .pass(&start(unit), refused(), Duration::ZERO)
                .unwrap();
        }
        for unit in [
            "nginx.service",
            "xpanel-api.service",
            "xpanel-ctr-carol-web.service",
        ] {
            assert!(
                failures
                    .pass(&start(unit), refused(), Duration::ZERO)
                    .is_err(),
                "{unit}"
            );
        }
        let exec = HostAction::Exec {
            argv: vec!["/usr/sbin/nft".to_owned()],
            run_as_user: None,
        };
        assert!(failures.pass(&exec, refused(), Duration::ZERO).is_err());
        let list = failures.into_list();
        assert_eq!(
            list.iter()
                .map(|f| (f.username.as_str(), f.unit.as_str()))
                .collect::<Vec<_>>(),
            [
                ("alice", "xpanel-cron-alice-3ae0.timer"),
                ("alice", "xpanel-ctr-alice-bad.service"),
            ]
        );
    }

    #[test]
    fn an_accounts_own_change_is_refused_and_its_older_failure_is_not() {
        let changed = BTreeSet::from(["/etc/systemd/system/xpanel-ctr-alice-new.service"]);
        let mut failures = AccountUnitFailures::new(["alice"].into_iter(), Some("alice"), &changed);
        assert!(
            failures
                .pass(
                    &start("xpanel-ctr-alice-new.service"),
                    refused(),
                    Duration::ZERO
                )
                .is_err()
        );
        failures
            .pass(
                &start("xpanel-ctr-alice-old.service"),
                refused(),
                Duration::ZERO,
            )
            .unwrap();
    }

    #[test]
    fn only_a_unit_of_the_changing_account_is_waited_for_longer() {
        let none = BTreeSet::new();
        let users = || ["alice", "bob"].into_iter();
        let failures = AccountUnitFailures::new(users(), Some("alice"), &none);
        assert!(failures.is_of_the_change(&start("xpanel-ctr-alice-web.service")));
        assert!(!failures.is_of_the_change(&start("xpanel-ctr-bob-web.service")));
        assert!(!failures.is_of_the_change(&start("nginx.service")));
        let failures = AccountUnitFailures::new(users(), None, &none);
        assert!(!failures.is_of_the_change(&start("xpanel-ctr-alice-web.service")));
    }

    #[test]
    fn only_the_restart_of_a_written_pool_runs_with_the_others() {
        let unit = "xpanel-php-fpm-alice-8.3.service";
        let file = format!("{UNIT_DIR}/{unit}");
        let changed = BTreeSet::from([file.as_str()]);
        let failures = AccountUnitFailures::new(["alice"].into_iter(), None, &changed);
        let restart = HostAction::RestartOnChange {
            unit: unit.to_owned(),
            inputs: Vec::new(),
        };
        assert!(failures.changed_pool(&restart).is_some());
        for verb in ["enable", "stop", "disable"] {
            let step = HostAction::Systemd {
                verb: verb.to_owned(),
                unit: unit.to_owned(),
            };
            assert!(failures.changed_pool(&step).is_none(), "{verb}");
        }
    }

    #[test]
    fn the_changed_php_pools_of_two_accounts_are_recorded() {
        let pool = |user: &str| HostAction::RestartOnChange {
            unit: format!("xpanel-php-fpm-{user}-8.3.service"),
            inputs: vec![format!("/etc/xpanel/accounts/{user}/php-fpm/8.3.conf")],
        };
        let changed = BTreeSet::from([
            "/etc/xpanel/accounts/alice/php-fpm/8.3.conf",
            "/etc/xpanel/accounts/bob/php-fpm/8.3.conf",
        ]);
        let users = || ["alice", "bob"].into_iter();
        let mut failures = AccountUnitFailures::new(users(), None, &changed);
        for user in ["alice", "bob"] {
            failures
                .pass(&pool(user), refused(), Duration::ZERO)
                .unwrap();
        }
        assert_eq!(failures.into_list().len(), 2);
        // A pool that replaces one that runs refuses the change of anyone, and says what follows.
        let unit = "xpanel-php-fpm-bob-8.3.service";
        let mut failures =
            AccountUnitFailures::new(users(), None, &changed).replacing(BTreeSet::from([unit]));
        let why = failures.explained(unit, refused());
        assert!(
            why.message
                .starts_with("PHP 8.3 did not start for the account bob, so its sites stay on"),
            "{why}"
        );
        assert!(failures.pass(&pool("bob"), why, Duration::ZERO).is_err());
        failures
            .pass(&pool("alice"), refused(), Duration::ZERO)
            .unwrap();
        // The change of one of them is still refused for its own pool.
        let mut failures = AccountUnitFailures::new(users(), Some("bob"), &changed);
        assert!(
            failures
                .pass(&pool("bob"), refused(), Duration::ZERO)
                .is_err()
        );
    }

    #[test]
    fn accounts_saved_together_are_each_refused_by_name_and_their_pools_restart_together() {
        let changed = BTreeSet::from([
            "/etc/systemd/system/xpanel-php-fpm-alice-8.3.service",
            "/etc/systemd/system/xpanel-cron-bob-3ae0.timer",
        ]);
        let users = || ["alice", "bob", "carol"].into_iter();
        let mut failures = AccountUnitFailures::new(users(), ["alice", "bob"], &changed);
        let pool = HostAction::RestartOnChange {
            unit: "xpanel-php-fpm-alice-8.3.service".to_owned(),
            inputs: Vec::new(),
        };
        assert!(failures.changed_pool(&pool).is_some());
        assert!(failures.is_of_the_change(&pool));
        for (step, name) in [
            (pool, "alice"),
            (start("xpanel-cron-bob-3ae0.timer"), "bob"),
        ] {
            let err = failures.pass(&step, refused(), Duration::ZERO).unwrap_err();
            assert_eq!(err.message, format!("{name}: systemctl start failed"));
        }
        let step = start("xpanel-cron-carol-3ae0.timer");
        failures.pass(&step, refused(), Duration::ZERO).unwrap();

        let homes = [("/home/alice", "alice"), ("/home/bob", "bob")].into_iter();
        let err = HomeFailures::new(homes, ["alice", "bob"], "root")
            .pass("/home/bob/web", true, refused(), Duration::ZERO)
            .unwrap_err();
        assert_eq!(err.message, "bob: systemctl start failed");
    }

    #[test]
    fn a_broken_home_stops_only_the_change_of_its_own_account() {
        let homes = || [("/home/alice", "alice"), ("/home/bob", "bob")].into_iter();
        let root = "/home/alice/web/a.test/public_html";
        let pass = |changing, actor, path: &str, new| {
            HomeFailures::new(homes(), changing, actor)
                .pass(path, new, refused(), Duration::ZERO)
                .is_ok()
        };
        assert!(pass(Some("bob"), "bob", root, false), "another account");
        assert!(pass(None, "root", root, true), "the administrator");
        assert!(pass(Some("alice"), "root", root, false), "to suspend her");
        assert!(!pass(Some("alice"), "root", root, true), "her new site");
        assert!(!pass(Some("alice"), "alice", root, false), "her own change");
        for outside in ["/home/alicex/a", "/etc/nginx", "/home"] {
            assert!(!pass(Some("bob"), "bob", outside, false), "{outside}");
        }

        let mut failures = HomeFailures::new(homes(), None, "root");
        let step = HostAction::MakeAccountDir {
            path: root.to_owned(),
            user: "alice".to_owned(),
        };
        assert_eq!(failures.path_of(&step), Some(root));
        let home = HostAction::MakeAccountDir {
            path: "/home/alice".to_owned(),
            user: "alice".to_owned(),
        };
        assert_eq!(failures.path_of(&home), None, "the home itself");
        assert!(!failures.leave(root));
        failures
            .pass(root, false, refused(), FAILING_HOME_TIME)
            .unwrap();
        assert!(failures.leave("/home/alice/tmp"));
        assert!(!failures.leave("/home/bob/tmp"));
        let list = failures.into_list();
        assert_eq!(list.len(), 2);
        assert!(list.iter().all(|f| f.is_path() && f.username == "alice"));
    }

    #[test]
    fn a_folder_ends_the_failure_of_a_folder_and_not_of_a_file() {
        let home = crate::test_dir::TestDir::new("xpanel-home-failures");
        let path = home.to_str().unwrap().to_owned();
        let base = home.parent().unwrap().to_str().unwrap();
        let mut failures = HomeFailures::new([(base, "alice")].into_iter(), None, "root");
        failures
            .pass(&path, false, refused(), Duration::ZERO)
            .unwrap();
        assert!(failures.failed[&path].put_right());
        let link = home.join("logs").to_str().unwrap().to_owned();
        std::os::unix::fs::symlink("/usr", &link).unwrap();
        failures
            .pass(&link, false, refused(), Duration::ZERO)
            .unwrap();
        assert!(
            !failures.failed[&link].put_right(),
            "a link out of the home"
        );
        let mut failures = HomeFailures::new([(base, "alice")].into_iter(), None, "root");
        failures.pass_file(&path, false, refused()).unwrap();
        assert!(!failures.failed[&path].put_right());
    }

    #[test]
    fn units_that_hang_cannot_use_up_the_time_of_a_change() {
        let changed = BTreeSet::from(["/etc/systemd/system/xpanel-ctr-bob-new.service"]);
        let mut failures = AccountUnitFailures::new(["alice", "bob"].into_iter(), None, &changed);
        let slow = start("xpanel-ctr-alice-slow.service");
        assert!(!failures.leave(&slow));
        failures.pass(&slow, refused(), FAILING_TIME).unwrap();
        assert!(failures.leave(&start("xpanel-ctr-alice-next.service")));
        for unit in ["xpanel-ctr-bob-new.service", "nginx.service"] {
            assert!(!failures.leave(&start(unit)), "{unit}");
        }
        assert_eq!(failures.into_list().len(), 2);
    }

    #[test]
    fn a_recorded_failure_ends_when_the_unit_runs_and_a_later_crash_is_seen() {
        let dir = crate::test_dir::TestDir::new("xpanel-account-units");
        let record = |unit: &str| failure(unit, "alice", "no such image");
        save(
            &dir.join(""),
            &[
                record("xpanel-ctr-alice-back.service"),
                record("xpanel-ctr-alice-bad.service"),
            ],
        )
        .unwrap();
        let listed = "xpanel-ctr-alice-back.service loaded active running x\n\
                      xpanel-ctr-alice-late.service loaded failed failed x\n\
                      xpanel-podclean-alice.service loaded failed failed x\n\
                      nginx.service loaded failed failed x\n";
        let found = failing(listed, recorded(&dir.join("")));
        assert_eq!(
            found
                .iter()
                .map(|f| (f.unit.as_str(), f.message.as_str()))
                .collect::<Vec<_>>(),
            [
                ("xpanel-ctr-alice-bad.service", "no such image"),
                ("xpanel-ctr-alice-late.service", "systemd: loaded failed"),
            ]
        );
    }
}
