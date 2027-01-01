//! What a removed account leaves on the host: its units, databases, DKIM keys, system user, home,
//! logs and web statistics.
//! Its backup archives stay, out of its name.
//! The account is gone from the saved state before any of it runs, so its names are free again as
//! soon as [`release`] ends; the files of its home are removed after that, under another name.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::Mutex;
use xpanel_core::{ErrorCode, Result};

use crate::error::xpanel_err;
use crate::host_info::resolve_home_quota_filesystem;
use crate::job_progress;
use crate::routes::{AgentAppState, MIN_MANAGED_ACCOUNT_UID};

/// One request removes at most this many accounts, as one bulk action of the API does.
const MAX_ACCOUNTS: usize = 25;
pub const JOB_KIND: &str = "account.delete";
pub const JOB_STEPS: &[&str] = &["retire", "removal"];

/// A home whose account is gone, beside the homes of its base until its files are removed.
const REMOVED_HOME_PREFIX: &str = ".xpanel-removed-";

/// One removal of old homes at a time: two would trip over the same folders.
static REMOVING_HOMES: Mutex<()> = Mutex::const_new(());

/// A removed account, checked against the host before anything is touched.
#[derive(Debug)]
pub struct RemovedAccount {
    pub username: String,
    uid: u32,
    has_user: bool,
    has_group: bool,
    home: String,
    /// What the API listed of the account: its `id`, `domains`, `databases` and `dbUsers`.
    names: Value,
}

pub fn validate_cleanup_id(id: u32, kind: &str) -> Result<()> {
    if id < MIN_MANAGED_ACCOUNT_UID || id == 65_534 {
        return Err(xpanel_err(
            ErrorCode::Forbidden,
            format!(
                "refusing host cleanup for non-account Linux {kind} {id} (< {MIN_MANAGED_ACCOUNT_UID})"
            ),
        ));
    }
    Ok(())
}

/// `{ "id", "uid", "home", "domains", "databases", "dbUsers" }` of the account `username`, which
/// must no longer be in the saved state.
pub fn removed_account(
    state: &AgentAppState,
    username: &str,
    listed: &Value,
) -> Result<RemovedAccount> {
    xpanel_core::validation::validate_username(username)?;
    assert_not_saved(state, username)?;
    let read = |e: nix::Error| xpanel_err(ErrorCode::PreconditionFailed, e.to_string());
    let requested = listed["uid"].as_u64().unwrap_or(0) as u32;
    if requested != 0 {
        validate_cleanup_id(requested, "uid")?;
    }
    let user = nix::unistd::User::from_name(username).map_err(read)?;
    if let Some(user) = &user {
        validate_cleanup_id(user.uid.as_raw(), "uid")?;
    }
    let group = nix::unistd::Group::from_name(username).map_err(read)?;
    if let Some(group) = &group {
        validate_cleanup_id(group.gid.as_raw(), "gid")?;
    }
    let home = listed["home"].as_str().unwrap_or("").to_owned();
    if !home.is_empty() && !crate::ports::is_account_home(&home, username) {
        return Err(xpanel_err(ErrorCode::Validation, "invalid account home"));
    }
    Ok(RemovedAccount {
        username: username.to_owned(),
        uid: user.as_ref().map_or(requested, |u| u.uid.as_raw()),
        has_user: user.is_some(),
        has_group: group.is_some(),
        home,
        names: listed.clone(),
    })
}

/// `{ "accounts": [{ "username", … }] }`, every one checked before the first is touched.
pub fn removed_accounts(state: &AgentAppState, body: &Value) -> Result<Vec<RemovedAccount>> {
    let listed = body["accounts"]
        .as_array()
        .filter(|a| (1..=MAX_ACCOUNTS).contains(&a.len()))
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::Validation,
                format!("accounts lists 1 to {MAX_ACCOUNTS} removed accounts"),
            )
        })?;
    listed
        .iter()
        .map(|a| removed_account(state, a["username"].as_str().unwrap_or(""), a))
        .collect()
}

fn assert_not_saved(state: &AgentAppState, username: &str) -> Result<()> {
    if state.store.get_account_by_username(username)?.is_some() {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            "refusing host cleanup while account remains in desired state",
        ));
    }
    Ok(())
}

/// The names the API listed below `key`.
fn names<'a>(listed: &'a Value, key: &str) -> impl Iterator<Item = &'a str> {
    listed[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

/// What a removed account leaves in MariaDB, as `DROP` statements and user names. Its own
/// records are gone by then, so the names are the caller's list of them (`databases`,
/// `dbUsers`), less any name another account's state holds.
fn account_leftovers<'a>(
    listed: &'a Value,
    held_databases: &BTreeSet<String>,
    held_users: &BTreeSet<String>,
) -> (Vec<String>, Vec<&'a str>) {
    let statements = names(listed, "databases")
        .filter(|name| !held_databases.contains(*name))
        .filter_map(|name| xpanel_os::db::drop_database(name).ok())
        .flatten()
        .collect();
    let users = names(listed, "dbUsers")
        .filter(|name| !held_users.contains(*name) && xpanel_os::db::assert_db_user(name).is_ok())
        .collect();
    (statements, users)
}

/// How the name of each unit made for the account begins. A username holds no `-`, so none of them
/// begins the name of another account's unit.
pub(crate) fn unit_prefixes(username: &str) -> [String; 8] {
    [
        format!("xpanel-php-fpm-{username}-"),
        format!("xpanel-cron-{username}-"),
        format!("xpanel-caldav-{username}."),
        format!("xpanel-webdisk-{username}-"),
        format!("xpanel-webdiskd-{username}-"),
        format!("xpanel-app-{username}-"),
        format!("xpanel-appproxy-{username}-"),
        format!("xpanel-worker-{username}-"),
    ]
}

/// When each persistent timer of the account last ran: systemd keeps it after the unit is gone, and
/// a task of a new account of that name would start with it.
pub(crate) fn timer_stamps(stamps: &Path, username: &str) -> Vec<String> {
    let prefixes = unit_prefixes(username);
    std::fs::read_dir(stamps)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let unit = name.to_str().and_then(|n| n.strip_prefix("stamp-"));
            unit.is_some_and(|unit| prefixes.iter().any(|p| unit.starts_with(p)))
        })
        .map(|entry| entry.path().to_string_lossy().into_owned())
        .collect()
}

/// What the host keeps per account name, outside its home: the mail file the system made with the
/// user, the account's log folder (site and PHP-FPM logs, held archives) and its archive staging.
pub(crate) fn account_leavings(username: &str) -> [(&'static str, String); 3] {
    // The system's name for it leads through a link on Enterprise Linux.
    let spool = std::fs::canonicalize("/var/mail").unwrap_or_else(|_| "/var/mail".into());
    [
        ("system mail", spool.join(username).display().to_string()),
        ("logs", xpanel_os::account_logs::account_dir(username)),
        (
            "staged site log archives",
            format!(
                "{}/{username}",
                crate::log_rotation::LOG_ARCHIVE_STAGING_DIR
            ),
        ),
    ]
}

/// Moves a home out of the account's name inside its base, where its files wait for
/// [`remove_old_homes`].
fn set_home_aside(home: &str) -> std::io::Result<()> {
    let base = Path::new(home).parent().unwrap_or(Path::new("/"));
    let aside = base.join(format!("{REMOVED_HOME_PREFIX}{}", uuid::Uuid::new_v4()));
    match std::fs::rename(home, aside) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        done => done,
    }
}

/// Removes every home set aside in `base`, one a stopped agent left there too.
async fn remove_old_homes(state: &AgentAppState, base: &Path) -> Result<()> {
    let _one = REMOVING_HOMES.lock().await;
    let Ok(entries) = std::fs::read_dir(base) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.starts_with(REMOVED_HOME_PREFIX))
        {
            state
                .executor
                .remove_path(&entry.path().to_string_lossy())
                .await?;
        }
    }
    Ok(())
}

/// Whether `setquota` answered that the filesystem has no quotas, and so no limit to remove.
fn holds_no_quota(stderr: &str) -> bool {
    stderr.contains("has no quota enabled")
}

/// Frees the account's names: stops its units, drops its databases and removes its system user,
/// group and logs, and sets its home and archives aside. No generation applies meanwhile, so a new account of
/// the same name is created only on a host without the old one. Every step is idempotent, so a
/// failed cleanup is reported and can be run again.
async fn release(state: &AgentAppState, account: &RemovedAccount) -> Vec<String> {
    // A database being loaded would be made again after it is dropped here.
    let until = Instant::now() + Duration::from_secs(60);
    let _slot = match crate::website_backups::hold_when_free(&account.username, until).await {
        Ok(slot) => slot,
        Err(e) => return vec![format!("databases: {}", e.message)],
    };
    let _applies = state.reconciler.hold_applies().await;
    let RemovedAccount { username, home, .. } = account;
    if let Err(e) = assert_not_saved(state, username) {
        return vec![e.message];
    }
    let mut failures: Vec<String> = Vec::new();

    let mut units: Vec<String> = Vec::new();
    if account.uid >= MIN_MANAGED_ACCOUNT_UID {
        units.push(format!("xpanel-{}.slice", account.uid));
        units.push(format!("user-{}.slice", account.uid));
    }
    if let Ok(rd) = std::fs::read_dir("/etc/systemd/system") {
        let prefixes = unit_prefixes(username);
        for entry in rd.flatten() {
            if let Some(name) = entry.file_name().to_str()
                && prefixes.iter().any(|p| name.starts_with(p))
            {
                units.push(name.to_string());
            }
        }
    }
    // Sockets first: a visitor would start the service of an open one again.
    units.sort_by_key(|u| !u.ends_with(".socket"));
    for unit in &units {
        for verb in ["stop", "disable"] {
            let argv = ["/usr/bin/systemctl", verb, "--", unit].map(str::to_owned);
            let _ = state.executor.run_command(&argv).await;
        }
    }
    for stamp in timer_stamps(Path::new(crate::host_ops::TIMER_STAMPS), username) {
        if let Err(e) = state.executor.remove_path(&stamp).await {
            failures.push(format!("scheduled task times: {}", e.message));
        }
    }
    // An FTP session runs in no unit of the account, and userdel refuses a user with processes.
    if account.has_user && account.uid >= MIN_MANAGED_ACCOUNT_UID {
        let argv = ["/usr/bin/kill", "-KILL", "--", "-1"].map(str::to_owned);
        let _ = state.executor.run_command_as(&argv, Some(username)).await;
    }

    let (statements, users) = match state.store.read_snapshot() {
        Ok(snap) => {
            let domains: Vec<&str> = names(&account.names, "domains").collect();
            let held = crate::reconciler::mail_domains(&snap);
            if let Err(e) = crate::opendkim::forget_domains(&state.executor, &domains, &held).await
            {
                failures.push(format!("DKIM keys: {}", e.message));
            }
            account_leftovers(
                &account.names,
                &snap.databases.into_iter().map(|d| d.name).collect(),
                &snap.database_users.into_iter().map(|u| u.name).collect(),
            )
        }
        Err(e) => {
            failures.push(format!("databases: {}", e.message));
            Default::default()
        }
    };
    if !statements.is_empty()
        && let Err(e) = state.executor.run_mariadb(&statements.join("\n")).await
    {
        failures.push(format!("databases: {}", e.message));
    }
    if let Err(e) = state.executor.drop_mariadb_users(&users).await {
        failures.push(format!("database users: {}", e.message));
    }
    if let Err(e) = crate::postgres::drop_account(&state.executor, username).await {
        failures.push(format!("postgresql: {}", e.message));
    }

    // the quota sits on the filesystem holding the home, which need not be /
    let mut quota_fs = None;
    if account.has_user && Path::new("/usr/sbin/setquota").exists() {
        let base = if home.is_empty() { "/home" } else { home };
        match resolve_home_quota_filesystem(&state.executor, base).await {
            Ok(fs) => quota_fs = Some(fs),
            Err(e) => failures.push(format!("disk quota: {}", e.message)),
        }
    }
    let mut run_step = async |label: &str, argv: &[&str]| {
        let argv: Vec<String> = argv.iter().map(|a| (*a).to_owned()).collect();
        match state.executor.run_command(&argv).await {
            Ok(res) if res.ok || holds_no_quota(&res.stderr) => {}
            Ok(res) => failures.push(format!("{label}: {}", res.stderr.trim())),
            Err(e) => failures.push(format!("{label}: {}", e.message)),
        }
    };
    if let Some(fs) = quota_fs {
        run_step(
            "disk quota",
            &[
                "/usr/sbin/setquota",
                "-u",
                username,
                "0",
                "0",
                "0",
                "0",
                &fs,
            ],
        )
        .await;
    }
    if account.has_user {
        run_step("linux user", &["/usr/sbin/userdel", username]).await;
    }
    // userdel usually removes the private group too; only a group left behind is deleted.
    let group_left = std::fs::read_to_string("/etc/group").is_ok_and(|g| {
        g.lines()
            .any(|l| l.split(':').next() == Some(username.as_str()))
    });
    if account.has_group && group_left {
        run_step("linux group", &["/usr/sbin/groupdel", username]).await;
    }
    // A home that cannot be renamed (its own mount) is emptied where it is.
    if !home.is_empty()
        && set_home_aside(home).is_err()
        && let Err(e) = state.executor.remove_path(home).await
    {
        failures.push(format!("home directory: {}", e.message));
    }
    // A later account that reuses the name or uid must not inherit this one's logs and mail.
    for (label, dir) in account_leavings(username) {
        if let Err(e) = state.executor.remove_path(&dir).await {
            failures.push(format!("{label}: {}", e.message));
        }
    }
    if let Some(id) = account.names["id"].as_str() {
        let stats = crate::web_stats::StatsPaths::host();
        if let Err(e) = crate::web_stats::forget_account(&stats, id, username).await {
            failures.push(format!("web statistics: {}", e.message));
        }
    }
    if let Err(e) = crate::removed_backups::set_aside(&state.backup_root, username) {
        failures.push(format!("backup archives: {e}"));
    }
    failures
}

/// Removes everything the accounts left, as the job that calls it reports, and answers the names
/// removed. One account's failure does not stop the others; the error names each.
pub async fn run(state: &AgentAppState, accounts: Vec<RemovedAccount>) -> Result<Value> {
    let count = accounts.len() as u64;
    let mut failed: Vec<(String, Vec<String>)> = Vec::new();
    job_progress::phase("retire");
    for (done, account) in accounts.iter().enumerate() {
        job_progress::units(done as u64, Some(count), "accounts");
        job_progress::item(Some(&account.username));
        let failures = release(state, account).await;
        if !failures.is_empty() {
            failed.push((account.username.clone(), failures));
        }
    }
    job_progress::units(count, Some(count), "accounts");
    job_progress::phase("removal");
    let mut bases: Vec<&Path> = accounts
        .iter()
        .filter_map(|a| Path::new(&a.home).parent())
        .collect();
    bases.sort_unstable();
    bases.dedup();
    for base in bases {
        job_progress::item(base.to_str());
        if let Err(e) = remove_old_homes(state, base).await {
            for account in accounts
                .iter()
                .filter(|a| Path::new(&a.home).parent() == Some(base))
            {
                failed.push((
                    account.username.clone(),
                    vec![format!("home directory: {}", e.message)],
                ));
            }
        }
    }
    job_progress::item(None);
    let cleaned: Vec<&str> = accounts
        .iter()
        .map(|a| a.username.as_str())
        .filter(|name| !failed.iter().any(|(f, _)| f == name))
        .collect();
    let Some((username, failures)) = failed.first() else {
        return Ok(json!({ "cleaned": cleaned }));
    };
    let failures = failures.join("; ");
    let mut err = xpanel_err(
        ErrorCode::ServiceUnavailable,
        format!("account {username} was only partly removed from the server: {failures}"),
    );
    err.detail.insert("cleaned".to_owned(), json!(cleaned));
    err.detail.insert(
        "failed".to_owned(),
        failed
            .iter()
            .map(|(username, failures)| json!({ "username": username, "reasons": failures }))
            .collect(),
    );
    Err(err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_filesystem_without_quotas_has_no_limit_to_remove() {
        assert!(holds_no_quota(
            "setquota: Mountpoint (or device) / not found or has no quota enabled.\n\
             setquota: Not all specified mountpoints are using quota.\n"
        ));
        assert!(!holds_no_quota("setquota: user bob does not exist.\n"));
    }

    #[test]
    fn a_home_set_aside_frees_its_name_and_keeps_its_files_until_they_are_removed() {
        let base = crate::test_dir::TestDir::new("xpanel-home-aside");
        let home = base.join("alice");
        std::fs::create_dir_all(home.join("public_html")).unwrap();
        set_home_aside(home.to_str().unwrap()).unwrap();
        assert!(!home.exists());
        let left: Vec<String> = std::fs::read_dir(&*base)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(left.len(), 1);
        assert!(left[0].starts_with(REMOVED_HOME_PREFIX));
        assert!(base.join(&left[0]).join("public_html").is_dir());
        // A home that is already gone is no failure: the cleanup runs again after one.
        set_home_aside(home.to_str().unwrap()).unwrap();
    }

    #[test]
    fn a_removed_account_leaves_the_names_its_state_held_whatever_their_prefix() {
        let listed = serde_json::json!({
            "databases": ["psrc1_shop", "alice_wp", "wordpress", "mysql", "bad..name"],
            "dbUsers": ["psrc1_shopuser", "alice_wp", "shared", "root"],
        });
        // Another account's state holds `wordpress` and `shared`: they stay.
        let held_databases = ["wordpress".to_owned()].into();
        let held_users = ["shared".to_owned()].into();
        let (statements, users) = account_leftovers(&listed, &held_databases, &held_users);
        let dropped: Vec<&str> = statements
            .iter()
            .filter(|s| s.starts_with("DROP DATABASE"))
            .map(String::as_str)
            .collect();
        assert_eq!(
            dropped,
            [
                "DROP DATABASE IF EXISTS `psrc1_shop`;",
                "DROP DATABASE IF EXISTS `alice_wp`;"
            ]
        );
        assert_eq!(users, ["psrc1_shopuser", "alice_wp"]);
    }

    #[test]
    fn the_task_times_of_a_removed_account_go_and_those_of_a_longer_name_stay() {
        let stamps = crate::test_dir::TestDir::new("xpanel-stamps");
        for name in [
            "stamp-xpanel-cron-alice-job1.timer",
            "stamp-xpanel-cron-alice2-job1.timer",
            "stamp-xpanel-cron-bob-job1.timer",
            "stamp-logrotate.timer",
        ] {
            std::fs::write(stamps.join(name), "").unwrap();
        }
        assert_eq!(
            timer_stamps(&stamps, "alice"),
            [stamps
                .join("stamp-xpanel-cron-alice-job1.timer")
                .to_string_lossy()]
        );
        assert!(timer_stamps(&stamps.join("none"), "alice").is_empty());
    }

    #[test]
    fn account_cleanup_removes_what_is_kept_under_the_account_name() {
        let [(_, mail), dirs @ ..] = account_leavings("charlie");
        assert!(mail.ends_with("mail/charlie"), "{mail}");
        let dirs: Vec<String> = dirs.into_iter().map(|(_, d)| d).collect();
        assert_eq!(
            dirs,
            [
                "/var/log/xpanel/accounts/charlie",
                "/var/lib/xpanel-log-archive/charlie",
            ]
        );
    }
}
