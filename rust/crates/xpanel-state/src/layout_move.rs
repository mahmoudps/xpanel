//! The one-time move of desired state into the scoped tree (`paths`): server, resellers and
//! accounts. The new agent runs it at start under the writer lease, before anything reads state;
//! the release upgrade runs it too while the API and the agent are stopped.
//!
//! It moves:
//! - the shared mail lists (`extended/mail/<list>.json`) and mailbox vacations
//!   (`extended/webmail/vacation/<mailbox>.json`) into the files of the accounts that own each
//!   record (`account_mail`);
//! - each runtime registry (`extended/runtime/<accountId>.json`) to `accounts/<username>/runtime.json`;
//! - each account's database folders (`databases/`, `db-users/`, `postgresql/{databases,users}/`)
//!   to `databases/{mariadb,postgresql}/` and their `users/`;
//! - the account settings kept under `extended/` by account id (`OLD_ACCOUNT_SETTINGS`, the
//!   installed applications and web feature records) into the account folder
//!   (`paths::AccountSetting`, `paths::account_web_app`, `paths::account_web_feature`);
//! - each mailbox's BoxTrapper settings (`extended/webmail/boxtrapper/<mailbox>.json`) to
//!   `mail/<domain>/mailboxes/<mailbox>/boxtrapper.json` of the account that owns its domain;
//! - the server records at the root (`server.json`, `firewall.json`, the IP files) and the ACL
//!   lists into the server scope (`paths::ServerRecord`, `paths::acl_list`);
//! - each reseller (`resellers/<id>.json`) to `resellers/<username>/reseller.json`;
//! - plans and feature lists into the folder of their owner (the server scope for root's), DNS
//!   zones and certificates into the folder of their account (the server scope when none owns
//!   them);
//! - the preferences of each sign-in into the scope of its owner (`paths::preference`): a user
//!   sign-in's account comes from `user_principals`, a team member's from the account's team,
//!   a mailbox's from the account whose service user it is;
//! - every other file under `extended/` into the server scope (`extended/server/<file>` to
//!   `server/<file>`, `extended/<path>` to `server/<path>`), retiring the files no release reads
//!   any more (`RETIRED_FILES`, `RETIRED_DIRS`).
//!
//! Order: recover any unfinished state write, copy the whole state root beside it (`cp -a`),
//! write and rename the new files, read every one back, then remove the old paths. Any failure
//! puts the copy back in place of the root and returns the error, so the upgrade aborts on the
//! old tree. A tree with nothing old left is not touched, so the move runs once.

use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::account_mail::{self, MAIL_FILE_MODE, MailOwners};
use crate::atomic::{
    atomic_write_json, list_json_files, list_subdirs, now_iso_utc, read_json_value_if_exists,
};
use crate::lock::{WriterLock, WriterLockOptions};
use crate::paths::{
    self, AccountSetting, DatabaseEngine, MailList, Preference, Scope, ServerRecord,
};
use crate::types::MailRoutingState;

/// The old paths this move retires, relative to the state root.
const OLD_MAIL_DIR: &str = "extended/mail";
const OLD_VACATION_DIR: &str = "extended/webmail/vacation";
const OLD_RUNTIME_DIR: &str = "extended/runtime";
const OLD_MARIADB_USERS: &str = "db-users";
const OLD_POSTGRESQL: &str = "postgresql";
/// Account settings saved as `<folder>/<account id>.json`, with the setting each becomes.
const OLD_ACCOUNT_SETTINGS: [(&str, AccountSetting); 12] = [
    ("extended/web/extras", AccountSetting::WebExtras),
    (OLD_APPS_DIR, AccountSetting::WebApps),
    ("extended/edge/cache", AccountSetting::EdgeCache),
    ("extended/edge/leech", AccountSetting::EdgeLeech),
    (
        "extended/edge/proxy-projects",
        AccountSetting::EdgeProxyProjects,
    ),
    ("extended/edge/proxy-rules", AccountSetting::EdgeProxyRules),
    ("extended/edge/moved", AccountSetting::EdgeMoved),
    ("extended/git", AccountSetting::Git),
    ("extended/accounts/team", AccountSetting::Team),
    ("extended/accounts/staging", AccountSetting::Staging),
    (
        "extended/accounts/announcement-dismissals",
        AccountSetting::AnnouncementDismissals,
    ),
    ("extended/mailx/archive", AccountSetting::MailArchive),
];
/// `<account id>.json` (the list) and `<account id>/<app id>.json` (one application).
const OLD_APPS_DIR: &str = "extended/apps";
/// `<account id>/<name>.json`.
const OLD_WEB_FEATURES_DIR: &str = "extended/web-features";
/// `<mailbox>.json`, naming its mailbox in the `mailbox` field.
const OLD_BOXTRAPPER_DIR: &str = "extended/webmail/boxtrapper";
/// The old server-scope root: what is left in it moves into `paths::SERVER_DIR`.
const OLD_SERVER_SETTINGS_DIR: &str = "extended";
/// Server records saved at the root, with the record each becomes.
const OLD_SERVER_RECORDS: [(&str, ServerRecord); 5] = [
    ("server.json", ServerRecord::Settings),
    ("firewall.json", ServerRecord::Firewall),
    ("ip-pool.json", ServerRecord::IpPool),
    ("ip-ranges.json", ServerRecord::Ipv6Ranges),
    ("mail-ips.json", ServerRecord::MailIps),
];
/// Folders at the root holding one JSON file per record.
const OLD_ACL_LISTS_DIR: &str = "acl-lists";
const OLD_PLANS_DIR: &str = "plans";
const OLD_FEATURE_LISTS_DIR: &str = "feature-lists";
const OLD_ZONES_DIR: &str = "zones";
const OLD_CERTIFICATES_DIR: &str = "certificates";
/// `<principal id>.json` of root and reseller sign-ins, with the preference each holds.
const OLD_ADMIN_PREFERENCES: [(&str, Preference); 3] = [
    ("extended/preferences", Preference::Admin),
    ("extended/admin/favorites", Preference::Favorites),
    ("extended/admin/notifications", Preference::Notifications),
];
/// `<kind>/<root|reseller|user>-<principal id>.json`, `<kind>/team-<member id>.json` and
/// `<kind>/mailbox-<sha256 of the address>.json`.
const OLD_PANEL_PREFERENCES_DIR: &str = "extended/panel/preferences";
/// Files no release reads any more: they stay only in the backup.
const RETIRED_FILES: [&str; 1] = ["extended/setup-wizard.json"];
/// Folders no release reads any more (written by the removed TypeScript services).
const RETIRED_DIRS: [&str; 2] = ["extended/ui-preferences", "private"];

/// What a completed move did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutMoveReport {
    /// The copy of the state root taken before anything changed.
    pub backup: PathBuf,
    /// Old files and folders read and removed.
    pub retired: Vec<String>,
    /// New files written or renamed into place, each read back.
    pub written: Vec<String>,
    /// Records the backup still holds that no existing account owns (left by removed accounts).
    pub dropped: usize,
}

fn unavailable(msg: impl Into<String>) -> XpanelError {
    XpanelError::new(ErrorCode::ServiceUnavailable, msg)
}

fn io(context: &str, path: &Path, e: std::io::Error) -> XpanelError {
    unavailable(format!("{context} {}: {e}", path.display()))
}

/// One new file: JSON split from an old list, or an old file renamed unchanged.
enum Target {
    Json(Value),
    Rename(PathBuf),
}

/// The new files and the old paths they replace.
#[derive(Default)]
struct Plan {
    targets: BTreeMap<String, Target>,
    retired_files: Vec<String>,
    /// Old folders removed once empty, deepest first.
    retired_dirs: Vec<String>,
    /// Owner of the old mail files, kept on the files split from them.
    mail_owner: Option<(u32, u32)>,
    dropped: usize,
}

impl Plan {
    /// Renames `source` to `rel`; two sources for one file, or a file already in place, stop
    /// the move rather than lose one of them.
    fn rename(&mut self, root: &Path, rel: String, source: PathBuf) -> Result<()> {
        if self.targets.contains_key(&rel) || fs::symlink_metadata(root.join(&rel)).is_ok() {
            return Err(unavailable(format!(
                "{rel} would receive {} but is already taken",
                source.display()
            )));
        }
        self.targets.insert(rel, Target::Rename(source));
        Ok(())
    }

    fn drop_file(&mut self, rel: String) {
        self.dropped += 1;
        self.retired_files.push(rel);
    }
}

/// Who owns what, read from the tree being moved.
struct Owners {
    /// `(account id, username)`.
    accounts: Pairs,
    /// `(reseller id, username)`.
    resellers: Pairs,
    /// `(user principal id, account id)`, from the control database.
    user_principals: BTreeMap<String, String>,
}

impl Owners {
    fn account(&self, id: &str) -> Option<&str> {
        self.accounts
            .iter()
            .find(|(aid, _)| aid == id)
            .map(|(_, u)| u.as_str())
    }

    fn reseller(&self, id: &str) -> Option<&str> {
        self.resellers
            .iter()
            .find(|(rid, _)| rid == id)
            .map(|(_, u)| u.as_str())
    }
}

/// `(account id, username)` pairs, or `(domain, account id)` pairs.
type Pairs = Vec<(String, String)>;
/// `(sha256 of the address, username, address)` of every mailbox sign-in.
type Mailboxes = Vec<(String, String, String)>;

fn account_index(root: &Path) -> Result<(Pairs, Pairs)> {
    let (mut accounts, mut domains) = (Vec::new(), Vec::new());
    for username in list_subdirs(&root.join(paths::ACCOUNTS_DIR))? {
        let Some(acc) = read_json_value_if_exists(&root.join(paths::account_file(&username)))?
        else {
            continue;
        };
        let Some(id) = acc.get("id").and_then(Value::as_str) else {
            return Err(unavailable(format!("account {username} has no id")));
        };
        for file in list_json_files(&root.join(paths::account_domains_dir(&username)))? {
            if let Some(name) = read_json_value_if_exists(&file)?
                .as_ref()
                .and_then(|d| d.get("name"))
                .and_then(Value::as_str)
            {
                domains.push((name.to_owned(), id.to_owned()));
            }
        }
        accounts.push((id.to_owned(), username));
    }
    Ok((accounts, domains))
}

fn note_owner(path: &Path, owner: &mut Option<(u32, u32)>) -> Result<()> {
    if owner.is_none() {
        let meta = fs::metadata(path).map_err(|e| io("stat", path, e))?;
        *owner = Some((meta.uid(), meta.gid()));
    }
    Ok(())
}

fn plan_mail(root: &Path, owners: &MailOwners, plan: &mut Plan) -> Result<()> {
    let mut lists: BTreeMap<MailList, Vec<Value>> = BTreeMap::new();
    for list in MailList::ALL {
        let rel = format!("{OLD_MAIL_DIR}/{}", list.file_name());
        if let Some(v) = read_json_value_if_exists(&root.join(&rel))? {
            note_owner(&root.join(&rel), &mut plan.mail_owner)?;
            let records = v
                .as_array()
                .cloned()
                .ok_or_else(|| unavailable(format!("{rel} is not a list")))?;
            lists.insert(list, records);
            plan.retired_files.push(rel);
        }
    }
    let mut vacations = Vec::new();
    for file in list_json_files(&root.join(OLD_VACATION_DIR))? {
        note_owner(&file, &mut plan.mail_owner)?;
        if let Some(v) = read_json_value_if_exists(&file)? {
            vacations.push(v);
        }
        let name = file
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        plan.retired_files
            .push(format!("{OLD_VACATION_DIR}/{name}"));
    }
    plan.retired_dirs.push(OLD_VACATION_DIR.to_owned());
    let mut take = |list| lists.remove(&list).unwrap_or_default();
    let routing = MailRoutingState {
        forwarders: take(MailList::Forwarders),
        domain_forwarders: take(MailList::DomainForwarders),
        default_addresses: take(MailList::DefaultAddresses),
        filters: take(MailList::Filters),
        vacations,
        autoresponders: Some(take(MailList::Autoresponders)),
        mailing_lists: Some(take(MailList::MailingLists)),
        spam_policies: Some(take(MailList::SpamPolicies)),
    };
    let split = account_mail::split(&routing, owners)?;
    plan.dropped += split.orphans.len();
    for (rel, value) in split.files {
        plan.targets.insert(rel, Target::Json(value));
    }
    Ok(())
}

fn plan_runtime(root: &Path, accounts: &[(String, String)], plan: &mut Plan) -> Result<()> {
    for file in list_json_files(&root.join(OLD_RUNTIME_DIR))? {
        let Some(id) = file.file_stem().and_then(|n| n.to_str()) else {
            continue;
        };
        let rel = format!("{OLD_RUNTIME_DIR}/{id}.json");
        match accounts.iter().find(|(aid, _)| aid == id) {
            Some((_, username)) => {
                plan.targets
                    .insert(paths::account_runtime(username), Target::Rename(file));
            }
            None => {
                plan.dropped += 1;
                plan.retired_files.push(rel);
            }
        }
    }
    plan.retired_dirs.push(OLD_RUNTIME_DIR.to_owned());
    Ok(())
}

fn plan_databases(root: &Path, username: &str, plan: &mut Plan) -> Result<()> {
    let acc = paths::account_dir(username);
    let moves = [
        (
            format!("{acc}/databases"),
            paths::account_databases_dir(username, DatabaseEngine::Mariadb),
        ),
        (
            format!("{acc}/{OLD_MARIADB_USERS}"),
            paths::account_database_users_dir(username, DatabaseEngine::Mariadb),
        ),
        (
            format!("{acc}/{OLD_POSTGRESQL}/databases"),
            paths::account_databases_dir(username, DatabaseEngine::Postgresql),
        ),
        (
            format!("{acc}/{OLD_POSTGRESQL}/users"),
            paths::account_database_users_dir(username, DatabaseEngine::Postgresql),
        ),
    ];
    for (old_dir, new_dir) in moves {
        for file in list_json_files(&root.join(&old_dir))? {
            let name = file
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            plan.targets
                .insert(format!("{new_dir}/{name}"), Target::Rename(file));
        }
    }
    for dir in [
        format!("{acc}/{OLD_POSTGRESQL}/databases"),
        format!("{acc}/{OLD_POSTGRESQL}/users"),
        format!("{acc}/{OLD_POSTGRESQL}"),
        format!("{acc}/{OLD_MARIADB_USERS}"),
    ] {
        plan.retired_dirs.push(dir);
    }
    Ok(())
}

fn file_stem(file: &Path) -> &str {
    file.file_stem()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
}

fn plan_account_settings(
    root: &Path,
    accounts: &[(String, String)],
    plan: &mut Plan,
) -> Result<()> {
    let username = |id: &str| {
        accounts
            .iter()
            .find(|(aid, _)| aid == id)
            .map(|(_, u)| u.clone())
    };
    for (old_dir, setting) in OLD_ACCOUNT_SETTINGS {
        for file in list_json_files(&root.join(old_dir))? {
            match username(file_stem(&file)) {
                Some(u) => {
                    plan.targets
                        .insert(paths::account_setting(&u, setting), Target::Rename(file));
                }
                None => {
                    plan.dropped += 1;
                    plan.retired_files
                        .push(format!("{old_dir}/{}.json", file_stem(&file)));
                }
            }
        }
        plan.retired_dirs.push(old_dir.to_owned());
    }
    type NewPath = fn(&str, &str) -> String;
    let per_account: [(&str, NewPath); 2] = [
        (OLD_APPS_DIR, paths::account_web_app),
        (OLD_WEB_FEATURES_DIR, paths::account_web_feature),
    ];
    for (old_dir, new_path) in per_account {
        for id in list_subdirs(&root.join(old_dir))? {
            for file in list_json_files(&root.join(old_dir).join(&id))? {
                match username(&id) {
                    Some(u) => {
                        plan.targets
                            .insert(new_path(&u, file_stem(&file)), Target::Rename(file));
                    }
                    None => {
                        plan.dropped += 1;
                        plan.retired_files
                            .push(format!("{old_dir}/{id}/{}.json", file_stem(&file)));
                    }
                }
            }
        }
        plan.retired_dirs.push(old_dir.to_owned());
    }
    Ok(())
}

fn plan_boxtrapper(root: &Path, owners: &MailOwners, plan: &mut Plan) -> Result<()> {
    for file in list_json_files(&root.join(OLD_BOXTRAPPER_DIR))? {
        let doc = read_json_value_if_exists(&file)?.unwrap_or_default();
        let target = doc
            .get("mailbox")
            .and_then(Value::as_str)
            .map(str::to_ascii_lowercase)
            .and_then(|mailbox| {
                let domain = mailbox.rsplit_once('@')?.1.to_owned();
                let username = owners.owner(&Value::Null, Some(&domain))?;
                Some(paths::account_mailbox_boxtrapper(
                    username, &domain, &mailbox,
                ))
            });
        match target {
            Some(rel) => {
                plan.targets.insert(rel, Target::Rename(file));
            }
            None => {
                plan.dropped += 1;
                plan.retired_files
                    .push(format!("{OLD_BOXTRAPPER_DIR}/{}.json", file_stem(&file)));
            }
        }
    }
    plan.retired_dirs.push(OLD_BOXTRAPPER_DIR.to_owned());
    Ok(())
}

/// Resellers in either layout: `resellers/<id>.json` (old) and `resellers/<username>/reseller.json`.
fn reseller_index(root: &Path) -> Result<Pairs> {
    let mut out = Vec::new();
    let dir = root.join(paths::RESELLERS_DIR);
    let old = list_json_files(&dir)?
        .into_iter()
        .map(|file| read_json_value_if_exists(&file));
    let new = list_subdirs(&dir)?
        .into_iter()
        .map(|username| read_json_value_if_exists(&root.join(paths::reseller_file(&username))));
    for doc in old.chain(new) {
        let Some(doc) = doc? else { continue };
        let field = |name: &str| doc.get(name).and_then(Value::as_str).map(str::to_owned);
        match (field("id"), field("username")) {
            (Some(id), Some(username)) => out.push((id, username)),
            _ => return Err(unavailable("a reseller record has no id or username")),
        }
    }
    Ok(out)
}

fn plan_server_records(root: &Path, plan: &mut Plan) -> Result<()> {
    for (old, record) in OLD_SERVER_RECORDS {
        let path = root.join(old);
        if path.exists() {
            plan.rename(root, paths::server_record(record), path)?;
        }
    }
    for file in list_json_files(&root.join(OLD_ACL_LISTS_DIR))? {
        let rel = paths::acl_list(file_stem(&file));
        plan.rename(root, rel, file)?;
    }
    plan.retired_dirs.push(OLD_ACL_LISTS_DIR.to_owned());
    Ok(())
}

fn plan_resellers(root: &Path, plan: &mut Plan) -> Result<()> {
    for file in list_json_files(&root.join(paths::RESELLERS_DIR))? {
        let username = read_json_value_if_exists(&file)?
            .and_then(|doc| {
                doc.get("username")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .ok_or_else(|| unavailable(format!("{} has no username", file.display())))?;
        let username = crate::validate::validate_username(&username)?;
        plan.rename(root, paths::reseller_file(&username), file)?;
    }
    Ok(())
}

/// Plans and feature lists go to the folder of their owner (`ownerId`); zones and
/// certificates to the folder of their account (`accountId`). A record whose owner is gone
/// stays only in the backup.
fn plan_owned_records(root: &Path, owners: &Owners, plan: &mut Plan) -> Result<()> {
    type NewPath = fn(Scope, &str) -> String;
    let groups: [(&str, &str, bool, NewPath); 4] = [
        (OLD_PLANS_DIR, "ownerId", true, paths::plan),
        (OLD_FEATURE_LISTS_DIR, "ownerId", true, paths::feature_list),
        (OLD_ZONES_DIR, "accountId", false, paths::zone),
        (OLD_CERTIFICATES_DIR, "accountId", false, paths::certificate),
    ];
    for (old_dir, owner_field, reseller_owned, new_path) in groups {
        for file in list_json_files(&root.join(old_dir))? {
            let doc = read_json_value_if_exists(&file)?.unwrap_or_default();
            let owner = doc.get(owner_field).and_then(Value::as_str);
            let scope = match owner {
                None => Some(Scope::Server),
                Some(id) if reseller_owned => owners.reseller(id).map(Scope::Reseller),
                Some(id) => owners.account(id).map(Scope::Account),
            };
            let stem = file_stem(&file).to_owned();
            match scope {
                Some(scope) => plan.rename(root, new_path(scope, &stem), file)?,
                None => plan.drop_file(format!("{old_dir}/{stem}.json")),
            }
        }
        plan.retired_dirs.push(old_dir.to_owned());
    }
    Ok(())
}

/// Every account's team member ids and mailbox addresses: where a team or mailbox sign-in's
/// preferences go.
fn sign_in_index(root: &Path, owners: &Owners, plan: &Plan) -> Result<(Pairs, Mailboxes)> {
    let (mut members, mut mailboxes) = (Vec::new(), Vec::new());
    for (_, username) in &owners.accounts {
        // The team file may move in this same run (`plan_account_settings`).
        let team_rel = paths::account_setting(username, AccountSetting::Team);
        let team = match plan.targets.get(&team_rel) {
            Some(Target::Rename(source)) => read_json_value_if_exists(source)?,
            Some(Target::Json(value)) => Some(value.clone()),
            None => read_json_value_if_exists(&root.join(&team_rel))?,
        }
        .unwrap_or_default();
        let ids = team["members"].as_array().into_iter().flatten();
        members.extend(
            ids.filter_map(|m| m["id"].as_str())
                .map(|id| (id.to_owned(), username.clone())),
        );
        for file in list_json_files(&root.join(paths::account_users_dir(username)))? {
            let user = read_json_value_if_exists(&file)?.unwrap_or_default();
            if let Some(login) = user["login"].as_str() {
                let address = login.to_ascii_lowercase();
                let hash = crate::atomic::sha256_hex(address.as_bytes());
                mailboxes.push((hash, username.clone(), address));
            }
        }
    }
    Ok((members, mailboxes))
}

fn plan_preferences(root: &Path, owners: &Owners, plan: &mut Plan) -> Result<()> {
    for (old_dir, preference) in OLD_ADMIN_PREFERENCES {
        for file in list_json_files(&root.join(old_dir))? {
            let id = file_stem(&file).to_owned();
            let scope = owners.reseller(&id).map_or(Scope::Server, Scope::Reseller);
            plan.rename(root, paths::preference(scope, preference, &id), file)?;
        }
        plan.retired_dirs.push(old_dir.to_owned());
    }
    let (members, mailboxes) = sign_in_index(root, owners, plan)?;
    let member_account = |id: &str| {
        members
            .iter()
            .find(|(mid, _)| mid == id)
            .map(|(_, u)| u.as_str())
    };
    for kind in list_subdirs(&root.join(OLD_PANEL_PREFERENCES_DIR))? {
        let old_dir = format!("{OLD_PANEL_PREFERENCES_DIR}/{kind}");
        for file in list_json_files(&root.join(&old_dir))? {
            let name = file_stem(&file).to_owned();
            let target = Preference::from_name(&kind).and_then(|pref| {
                let (who, id) = name.split_once('-')?;
                match who {
                    "root" => Some(paths::preference(Scope::Server, pref, id)),
                    "reseller" => owners
                        .reseller(id)
                        .map(|u| paths::preference(Scope::Reseller(u), pref, id)),
                    "user" => owners
                        .user_principals
                        .get(id)
                        .and_then(|aid| owners.account(aid))
                        .map(|u| paths::preference(Scope::Account(u), pref, id)),
                    "team" => {
                        member_account(id).map(|u| paths::preference(Scope::Account(u), pref, id))
                    }
                    "mailbox" => mailboxes.iter().find(|(hash, _, _)| hash == id).and_then(
                        |(_, u, address)| {
                            let domain = address.rsplit_once('@')?.1;
                            Some(paths::mailbox_preference(u, domain, address, pref))
                        },
                    ),
                    _ => None,
                }
            });
            match target {
                Some(rel) => plan.rename(root, rel, file)?,
                None => plan.drop_file(format!("{old_dir}/{name}.json")),
            }
        }
    }
    plan.retired_dirs.push(OLD_PANEL_PREFERENCES_DIR.to_owned());
    Ok(())
}

/// Every regular file under `dir`, relative to `root`.
fn files_under(root: &Path, dir: &Path, out: &mut Vec<String>) -> Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(io("list", dir, e)),
    };
    for entry in entries {
        let entry = entry.map_err(|e| io("list", dir, e))?;
        let path = entry.path();
        let kind = entry.file_type().map_err(|e| io("stat", &path, e))?;
        if kind.is_dir() {
            files_under(root, &path, out)?;
        } else if let Ok(rel) = path.strip_prefix(root) {
            out.push(rel.to_string_lossy().into_owned());
        }
    }
    Ok(())
}

/// What is left under `extended/` once the other groups are planned moves into the server
/// scope. A temporary file (a dot name) and the retired files stay only in the backup.
fn plan_server_settings(root: &Path, plan: &mut Plan) -> Result<()> {
    let claimed: Vec<PathBuf> = plan
        .targets
        .values()
        .filter_map(|t| match t {
            Target::Rename(source) => Some(source.clone()),
            Target::Json(_) => None,
        })
        .chain(plan.retired_files.iter().map(|rel| root.join(rel)))
        .collect();
    let claimed_dirs: Vec<PathBuf> = plan
        .retired_dirs
        .iter()
        .map(String::as_str)
        .chain(RETIRED_DIRS)
        .map(|rel| root.join(rel))
        .collect();
    let mut files = Vec::new();
    files_under(root, &root.join(OLD_SERVER_SETTINGS_DIR), &mut files)?;
    for rel in files {
        let path = root.join(&rel);
        if claimed.contains(&path) || claimed_dirs.iter().any(|d| path.starts_with(d)) {
            continue;
        }
        let temporary = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_none_or(|n| n.starts_with('.'));
        if temporary || RETIRED_FILES.contains(&rel.as_str()) {
            plan.retired_files.push(rel);
            continue;
        }
        let inner = rel
            .strip_prefix(OLD_SERVER_SETTINGS_DIR)
            .and_then(|r| r.strip_prefix('/'))
            .unwrap_or_default();
        let inner = inner.strip_prefix("server/").unwrap_or(inner);
        let inner = match inner {
            "plans/enhancements.json" => "enhancements.json",
            other => other,
        };
        plan.rename(root, paths::server_file(inner), path)?;
    }
    for dir in RETIRED_DIRS {
        plan.retired_dirs.push(dir.to_owned());
    }
    plan.retired_dirs.push(OLD_SERVER_SETTINGS_DIR.to_owned());
    Ok(())
}

fn build_plan(root: &Path, user_principals: &BTreeMap<String, String>) -> Result<Plan> {
    let (accounts, domains) = account_index(root)?;
    let owners = MailOwners::new(
        accounts.iter().map(|(id, u)| (id.as_str(), u.as_str())),
        domains.iter().map(|(d, id)| (d.as_str(), id.as_str())),
    );
    let mut plan = Plan::default();
    plan_mail(root, &owners, &mut plan)?;
    plan_runtime(root, &accounts, &mut plan)?;
    plan_account_settings(root, &accounts, &mut plan)?;
    plan_boxtrapper(root, &owners, &mut plan)?;
    for (_, username) in &accounts {
        plan_databases(root, username, &mut plan)?;
    }
    let owners = Owners {
        resellers: reseller_index(root)?,
        accounts,
        user_principals: user_principals.clone(),
    };
    plan_server_records(root, &mut plan)?;
    plan_resellers(root, &mut plan)?;
    plan_owned_records(root, &owners, &mut plan)?;
    plan_preferences(root, &owners, &mut plan)?;
    plan_server_settings(root, &mut plan)?;
    Ok(plan)
}

/// Creates the missing folders of `rel`'s parent with the mode and owner of the account folder
/// they sit in, or of the state root outside the account scope (as the store creates them), so
/// the new tree keeps today's least-privilege modes.
fn ensure_parent(root: &Path, rel: &str) -> Result<()> {
    let path = root.join(rel);
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    let template = paths::account_of(rel)
        .map_or_else(|| root.to_path_buf(), |u| root.join(paths::account_dir(u)));
    let meta = fs::metadata(&template).map_err(|e| io("stat", &template, e))?;
    let mut missing = Vec::new();
    let mut cursor = parent.to_path_buf();
    while !cursor.exists() {
        missing.push(cursor.clone());
        if !cursor.pop() {
            break;
        }
    }
    for dir in missing.iter().rev() {
        fs::DirBuilder::new()
            .mode(meta.mode() & 0o7777)
            .create(dir)
            .map_err(|e| io("create", dir, e))?;
        fs::set_permissions(dir, fs::Permissions::from_mode(meta.mode() & 0o7777))
            .map_err(|e| io("chmod", dir, e))?;
        std::os::unix::fs::lchown(dir, Some(meta.uid()), Some(meta.gid()))
            .map_err(|e| io("chown", dir, e))?;
    }
    Ok(())
}

fn apply(root: &Path, plan: &Plan) -> Result<Vec<String>> {
    let mut written = Vec::new();
    for (rel, target) in &plan.targets {
        let dest = crate::atomic::confined_state_path(root, rel)?;
        ensure_parent(root, rel)?;
        match target {
            Target::Json(value) => {
                atomic_write_json(&dest, value, MAIL_FILE_MODE, None)?;
                if let Some((uid, gid)) = plan.mail_owner {
                    std::os::unix::fs::lchown(&dest, Some(uid), Some(gid))
                        .map_err(|e| io("chown", &dest, e))?;
                }
                let back = read_json_value_if_exists(&dest)?;
                if back.as_ref() != Some(value) {
                    return Err(unavailable(format!("{rel} did not read back as written")));
                }
            }
            Target::Rename(source) => {
                let before = fs::read(source).map_err(|e| io("read", source, e))?;
                fs::rename(source, &dest).map_err(|e| io("move", source, e))?;
                let after = fs::read(&dest).map_err(|e| io("read back", &dest, e))?;
                if after != before {
                    return Err(unavailable(format!("{rel} did not read back as moved")));
                }
            }
        }
        written.push(rel.clone());
    }
    for rel in &plan.retired_files {
        let path = root.join(rel);
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io("remove", &path, e)),
        }
    }
    // Every JSON file of an old folder is moved and read back by now; what else it holds (a
    // stray temporary file) stays only in the backup.
    for rel in &plan.retired_dirs {
        let path = root.join(rel);
        match fs::remove_dir_all(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(io("remove the old folder", &path, e)),
        }
        // A parent the move emptied (`extended/edge` once its five folders are gone) goes too.
        let mut parent = Path::new(rel).parent();
        while let Some(dir) =
            parent.filter(|d| d.parent().is_some_and(|p| !p.as_os_str().is_empty()))
        {
            if fs::remove_dir(root.join(dir)).is_err() {
                break;
            }
            parent = dir.parent();
        }
    }
    Ok(written)
}

/// Whether any old path is left; the move is needed only then.
fn old_paths_left(root: &Path) -> Result<bool> {
    let mut left = MailList::ALL
        .iter()
        .any(|l| root.join(OLD_MAIL_DIR).join(l.file_name()).exists())
        || root.join(OLD_VACATION_DIR).exists()
        || root.join(OLD_RUNTIME_DIR).exists()
        || OLD_ACCOUNT_SETTINGS
            .iter()
            .any(|(dir, _)| root.join(dir).exists())
        || root.join(OLD_WEB_FEATURES_DIR).exists()
        || root.join(OLD_BOXTRAPPER_DIR).exists()
        || root.join(OLD_SERVER_SETTINGS_DIR).exists()
        || OLD_SERVER_RECORDS
            .iter()
            .any(|(old, _)| root.join(old).exists())
        || [
            OLD_ACL_LISTS_DIR,
            OLD_PLANS_DIR,
            OLD_FEATURE_LISTS_DIR,
            OLD_ZONES_DIR,
            OLD_CERTIFICATES_DIR,
        ]
        .iter()
        .chain(RETIRED_DIRS.iter())
        .any(|dir| root.join(dir).exists())
        || !list_json_files(&root.join(paths::RESELLERS_DIR))?.is_empty();
    for username in list_subdirs(&root.join(paths::ACCOUNTS_DIR))? {
        let acc = root.join(paths::account_dir(&username));
        left |= acc.join(OLD_MARIADB_USERS).exists()
            || acc.join(OLD_POSTGRESQL).exists()
            || !list_json_files(&acc.join("databases"))?.is_empty();
    }
    Ok(left)
}

fn backup_path(root: &Path) -> Result<PathBuf> {
    let name = root
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| unavailable("the state root has no folder name"))?;
    let stamp: String = now_iso_utc()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect();
    Ok(root.with_file_name(format!("{name}.layout-backup-{stamp}")))
}

/// Puts the copy taken before the move back in place of the state root.
/// Waits until no old path is left: a reader that starts beside the mover (the API starts as
/// soon as the agent does) must not read a half-moved tree. The move removes the old paths only
/// after the new files are written and read back.
pub fn wait_for_layout(root: &Path, deadline: std::time::Duration) -> Result<()> {
    let until = std::time::Instant::now() + deadline;
    loop {
        if !root.is_dir() || !old_paths_left(root)? {
            return Ok(());
        }
        if std::time::Instant::now() >= until {
            return Err(unavailable(format!(
                "the desired state in {} was not moved to the account layout within {} s",
                root.display(),
                deadline.as_secs()
            )));
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
}

pub fn restore_backup(root: &Path, backup: &Path) -> Result<()> {
    let failed = root.with_file_name(format!(
        "{}.layout-failed",
        backup
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("state")
    ));
    fs::rename(root, &failed).map_err(|e| io("set aside", root, e))?;
    if let Err(e) = fs::rename(backup, root) {
        let _ = fs::rename(&failed, root);
        return Err(io("restore", backup, e));
    }
    fs::remove_dir_all(&failed).map_err(|e| io("remove", &failed, e))
}

/// Moves the state under `root` into the scoped tree once. `user_principals` maps each user
/// sign-in (principal id) to its account id, from the control database: their preferences are
/// named by sign-in. `Ok(None)` when nothing old is left; on failure the old tree is back in
/// place and the error says why.
pub fn move_state_layout(
    root: &Path,
    user_principals: &BTreeMap<String, String>,
) -> Result<Option<LayoutMoveReport>> {
    if !root.is_dir() {
        return Ok(None);
    }
    // Held for the whole move, so no writer and no second mover sees a half-moved tree.
    // Taking it first rolls back an unfinished write, so its journal never names an old path.
    let _lease = WriterLock::new(root, WriterLockOptions::default()).acquire()?;
    if !old_paths_left(root)? {
        return Ok(None);
    }
    let backup = backup_path(root)?;
    let copied = Command::new("cp")
        .arg("-a")
        .arg("--")
        .arg(root)
        .arg(&backup)
        .status()
        .map_err(|e| io("copy", root, e))?;
    if !copied.success() {
        let _ = fs::remove_dir_all(&backup);
        return Err(unavailable(format!(
            "copying {} before the layout move failed",
            root.display()
        )));
    }
    // The copied lease would come back as a held lock when the backup is restored.
    let copied_lock = backup.join(crate::lock::LOCK_DIR);
    if copied_lock.exists() {
        fs::remove_dir_all(&copied_lock).map_err(|e| io("remove", &copied_lock, e))?;
    }
    let outcome = build_plan(root, user_principals).and_then(|plan| {
        let retired: Vec<String> = plan
            .retired_files
            .iter()
            .chain(&plan.retired_dirs)
            .filter(|rel| root.join(rel).exists())
            .cloned()
            .collect();
        let written = apply(root, &plan)?;
        if old_paths_left(root)? {
            return Err(unavailable(
                "old state paths are left after the layout move",
            ));
        }
        Ok(LayoutMoveReport {
            backup: backup.clone(),
            retired,
            written,
            dropped: plan.dropped,
        })
    });
    match outcome {
        Ok(report) if report.written.is_empty() && report.retired.is_empty() => {
            fs::remove_dir_all(&backup).map_err(|e| io("remove", &backup, e))?;
            Ok(None)
        }
        Ok(report) => Ok(Some(report)),
        Err(err) => match restore_backup(root, &backup) {
            Ok(()) => Err(err),
            Err(restore_err) => Err(unavailable(format!(
                "{}; restoring {} also failed: {}",
                err.message,
                backup.display(),
                restore_err.message
            ))),
        },
    }
}
