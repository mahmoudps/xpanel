//! Another user name for an account: what of the saved state carries the name, and the change of
//! all of it in one journaled write. The host's part is the agent's (`account_rename` there).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::os::unix::fs::MetadataExt as _;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use xpanel_core::{ErrorCode, Id, Result, XpanelError};

use crate::MutationOptions;
use crate::account_moves::{refused, to_json};
use crate::paths;
use crate::store::{StateStore, collect_rel_files_in_dir};
use crate::types::{
    Database, DatabaseEngine, Domain, HomeMove, StoredAccount, StoredDatabaseUser,
    StoredPostgresqlUser,
};
use crate::validate::{
    assert_mariadb_name, assert_mariadb_user_name, assert_postgresql_name,
    assert_postgresql_role_name, validate_account_file, validate_database_file,
    validate_database_user_file, validate_domain_file, validate_home,
    validate_postgresql_database_file, validate_postgresql_user_file, validate_username,
};

/// The server settings that name an account, a home or a database, below the server's folder.
const SERVER_FILES: [&str; 11] = [
    "daemons.json",
    crate::dynamic_dns::REGISTRY_FILE,
    crate::mail_outbound::USAGE_FILE,
    "panel/db-quota-locks.json",
    "panel/db-quotas.json",
    "panel/db-use.json",
    "security-tools/antivirus-quarantine.json",
    "security-tools/antivirus-scope.json",
    "security-tools/isolation-policy.json",
    crate::mail_outbound::POLICY_FILE,
    "security-tools/process-killer.json",
];

/// A user name with its home.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountName {
    pub username: String,
    pub home: String,
}

/// A database or a database user that takes the new prefix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseName {
    pub engine: DatabaseEngine,
    pub user: bool,
    pub from: String,
    pub to: String,
}

/// An account's change of name. Its way back is the same change turned round.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NameChange {
    pub account_id: Id,
    pub from: AccountName,
    pub to: AccountName,
    pub databases: Vec<DatabaseName>,
}

impl NameChange {
    pub fn back(&self) -> Self {
        Self {
            account_id: self.account_id.clone(),
            from: self.to.clone(),
            to: self.from.clone(),
            databases: self
                .databases
                .iter()
                .map(|d| DatabaseName {
                    from: d.to.clone(),
                    to: d.from.clone(),
                    ..d.clone()
                })
                .collect(),
        }
    }

    /// The old and new name of each database and database user of one engine. Without an engine
    /// they are those a text can mean only one way: a name that MariaDB keeps and PostgreSQL
    /// gives up is left as it is written.
    pub fn names(&self, engine: Option<DatabaseEngine>, kept: &BTreeSet<String>) -> Pairs {
        self.databases
            .iter()
            .filter(|d| engine.is_none_or(|e| e == d.engine))
            .filter(|d| engine.is_some() || !kept.contains(&d.from))
            .map(|d| (d.from.clone(), d.to.clone()))
            .collect()
    }

    /// `text` with the new home and the new names in it; None when it holds none of the old.
    pub fn text(&self, text: &str, names: &Pairs) -> Option<String> {
        let homes = [self.from.home.clone()];
        let moved = rehome(text, &homes, &self.to.home);
        let named = replace_names(moved.as_deref().unwrap_or(text), names);
        named.or(moved)
    }
}

/// Old names with their new ones.
pub type Pairs = BTreeMap<String, String>;

/// `text` with each absolute path below one of `old_homes` naming `new_home` instead;
/// None when it names none. A folder is matched whole, never as part of a longer name.
pub fn rehome(text: &str, old_homes: &[String], new_home: &str) -> Option<String> {
    let in_name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-');
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut changed = false;
    while let Some(c) = rest.chars().next() {
        let starts_path = match out.chars().next_back() {
            // `file:///home/bob`, and never the host of `https://home/bob`.
            Some('/') => out.ends_with("//"),
            before => before.is_none_or(|p| !in_name(p)),
        };
        let tail = old_homes
            .iter()
            .filter(|old| starts_path && old.as_str() != new_home)
            .filter_map(|old| rest.strip_prefix(old.as_str()))
            .find(|tail| tail.chars().next().is_none_or(|n| !in_name(n)));
        match tail {
            Some(tail) => {
                out.push_str(new_home);
                rest = tail;
                changed = true;
            }
            None => {
                out.push(c);
                rest = &rest[c.len_utf8()..];
            }
        }
    }
    changed.then_some(out)
}

/// `text` with each name of `names` that stands in it as a whole word replaced by its new one; None
/// when it holds none. A file name such as `/shop_db.sql` is no database.
pub fn replace_names(text: &str, names: &Pairs) -> Option<String> {
    let in_name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
    let mut out = String::with_capacity(text.len());
    let mut changed = false;
    let mut rest = text;
    while !rest.is_empty() {
        let end = rest.find(|c| !in_name(c)).unwrap_or(rest.len());
        let (word, after) = rest.split_at(end);
        let of_a_file = out.ends_with('/') && after.starts_with('.');
        match names.get(word).filter(|_| !of_a_file) {
            Some(new) => {
                out.push_str(new);
                changed = true;
            }
            None => out.push_str(word),
        }
        let next = after.chars().next().map_or(0, char::len_utf8);
        out.push_str(&after[..next]);
        rest = &after[next..];
    }
    changed.then_some(out)
}

/// `value` with `text` applied to its strings and the names of its fields. `username` is the old
/// and new user name, for the files in which a string of that text can be nothing else.
fn rewrite(
    value: Value,
    text: &dyn Fn(&str) -> Option<String>,
    username: Option<(&str, &str)>,
) -> Value {
    let one = |s: String| match username {
        Some((from, to)) if s == from => to.to_owned(),
        _ => text(&s).unwrap_or(s),
    };
    match value {
        Value::String(s) => Value::String(one(s)),
        Value::Array(items) => items
            .into_iter()
            .map(|v| rewrite(v, text, username))
            .collect(),
        Value::Object(fields) => {
            // A mail limit names its target by a scope: a plan may be called as the account is.
            let other =
                (fields.get("scope").and_then(Value::as_str)).is_some_and(|s| s != "account");
            let inner = if other { None } else { username };
            fields
                .into_iter()
                .map(|(k, v)| (one(k), rewrite(v, text, inner)))
                .collect()
        }
        other => other,
    }
}

fn typed<T: serde::de::DeserializeOwned>(value: &Value) -> Result<T> {
    serde_json::from_value(value.clone())
        .map_err(|e| XpanelError::new(ErrorCode::Validation, e.to_string()))
}

/// A file of the account under its new name.
enum Moved {
    Json(Value),
    Bytes(Vec<u8>),
}

impl StateStore {
    /// Refuses a user name that another account, a system user or a database of another account
    /// has, or that an account is giving up or taking at this moment. `renaming` is the account
    /// the name is for, when it exists already.
    pub fn assert_username_free(
        &self,
        username: &str,
        renaming: Option<&str>,
        system_users: bool,
    ) -> Result<()> {
        let conflict = |message: String| XpanelError::new(ErrorCode::Conflict, message);
        let accounts = self.list_stored_accounts(None)?;
        if let Some(taken) = accounts.iter().find(|a| a.username == username) {
            return Err(conflict(if taken.trash.is_some() {
                format!(
                    "account \"{username}\" is in the Trash; restore it or delete it permanently first"
                )
            } else {
                format!("account \"{username}\" already exists")
            }));
        }
        if accounts
            .iter()
            .flat_map(|a| {
                [
                    a.home_move.as_ref().and_then(|m| m.username.as_deref()),
                    a.held_username.as_deref(),
                ]
            })
            .any(|held| held == Some(username))
        {
            return Err(conflict(format!(
                "the user name of an account is changing from or to \"{username}\" now; try again when that has ended"
            )));
        }
        if system_users {
            crate::store::assert_no_system_user(username)?;
        }
        // `<username>` and `<username>_...` become this account's names, so no saved MariaDB
        // name of another account may be one of them already.
        if let Some((_, name)) = self.mariadb_name_under(username, renaming)? {
            return Err(conflict(format!(
                "{name}, a MariaDB name another account holds, starts with \"{username}\"; choose another username"
            )));
        }
        Ok(())
    }

    /// What the change of an account's user name to `username` takes with it, checked against the
    /// rules of every name; nothing is written. With `keep_databases` the MariaDB names stay as they are;
    /// PostgreSQL names always carry the account's name.
    pub fn plan_account_rename(
        &self,
        id: &str,
        username: &str,
        keep_databases: bool,
    ) -> Result<NameChange> {
        let account = self
            .get_account_by_id(id)?
            .ok_or_else(|| refused(ErrorCode::NotFound, "account not found", None))?;
        let to = validate_username(username).map_err(|e| e.on_field("username"))?;
        if to == account.username {
            return Err(refused(
                ErrorCode::Validation,
                "the account already has this user name",
                Some("name_unchanged"),
            ));
        }
        self.assert_username_free(&to, Some(&account.id), true)
            .map_err(|e| e.on_field("username"))?;
        let prefix = format!("{}_", account.username);
        let mut databases = Vec::new();
        let mut held: BTreeSet<(bool, bool, String)> = BTreeSet::new();
        let mut names = Vec::new();
        for d in self.list_databases(None)? {
            names.push((DatabaseEngine::Mariadb, false, d.account_id, d.name));
        }
        for u in self.list_stored_database_users(None)? {
            names.push((DatabaseEngine::Mariadb, true, u.account_id, u.name));
        }
        for d in self.list_postgresql_databases(None)? {
            names.push((DatabaseEngine::Postgresql, false, d.account_id, d.name));
        }
        for u in self.list_stored_postgresql_users(None)? {
            names.push((DatabaseEngine::Postgresql, true, u.account_id, u.name));
        }
        for (engine, user, _, name) in &names {
            held.insert((
                *engine == DatabaseEngine::Mariadb,
                *user,
                name.to_ascii_lowercase(),
            ));
        }
        for (engine, user, owner, from) in names {
            let Some(rest) = from.strip_prefix(&prefix) else {
                continue;
            };
            if owner != account.id || (keep_databases && engine == DatabaseEngine::Mariadb) {
                continue;
            }
            let new = format!("{to}_{rest}");
            let checked = match (engine, user) {
                (DatabaseEngine::Mariadb, false) => assert_mariadb_name(&new),
                (DatabaseEngine::Mariadb, true) => assert_mariadb_user_name(&new),
                (DatabaseEngine::Postgresql, false) => assert_postgresql_name(&to, &new),
                (DatabaseEngine::Postgresql, true) => assert_postgresql_role_name(&to, &new),
            };
            checked.map_err(|e| {
                let why = e.message;
                refused(
                    ErrorCode::Validation,
                    format!("{from} cannot be named {new}: {why}"),
                    Some("database_name"),
                )
                .on_field("username")
            })?;
            if held.contains(&(
                engine == DatabaseEngine::Mariadb,
                user,
                new.to_ascii_lowercase(),
            )) {
                return Err(refused(
                    ErrorCode::Conflict,
                    format!("{from} cannot be named {new}: that name is taken"),
                    Some("database_name"),
                )
                .on_field("username"));
            }
            databases.push(DatabaseName {
                engine,
                user,
                from,
                to: new,
            });
        }
        let base = account
            .home
            .strip_suffix(&format!("/{}", account.username))
            .ok_or_else(|| {
                refused(
                    ErrorCode::PreconditionFailed,
                    "the account home is not a canonical account home",
                    Some("account_busy"),
                )
            })?;
        let home = validate_home(&format!("{base}/{to}"), Some(&to))?;
        Ok(NameChange {
            account_id: account.id,
            from: AccountName {
                username: account.username,
                home: account.home,
            },
            to: AccountName { username: to, home },
            databases,
        })
    }

    /// Stops an account, whose mail then waits, for the time its name changes. Its other name is
    /// taken until [`Self::release_username`].
    pub fn begin_account_rename(&self, change: &NameChange) -> Result<StoredAccount> {
        self.begin_move(
            &change.account_id,
            &change.to.home,
            Some(&change.to.username),
            "Changing the user name",
        )
    }

    /// Gives a stopped account its new name in every file of the saved state, in one journaled
    /// write. It stays stopped, with its old name held for the way back.
    pub fn rename_account(&self, change: &NameChange) -> Result<StoredAccount> {
        let opts = self.pinned(&MutationOptions::default())?;
        let mut account = self
            .get_account_by_id(&change.account_id)?
            .ok_or_else(|| refused(ErrorCode::NotFound, "account not found", None))?;
        if account.username == change.to.username {
            return Ok(account);
        }
        let stopped = account
            .home_move
            .as_ref()
            .is_some_and(|m| m.username.as_ref() == Some(&change.to.username));
        if !stopped || account.username != change.from.username {
            return Err(refused(
                ErrorCode::Conflict,
                "the account changed since its new name was planned",
                Some("account_busy"),
            ));
        }
        if self.get_account(&change.to.username)?.is_some() {
            return Err(refused(
                ErrorCode::Conflict,
                "another account has the new user name now",
                Some("username_taken"),
            ));
        }
        account.username.clone_from(&change.to.username);
        account.home.clone_from(&change.to.home);
        if let Some(HomeMove { to, username, .. }) = &mut account.home_move {
            to.clone_from(&change.from.home);
            *username = Some(change.from.username.clone());
        }
        let account = validate_account_file(&account)?;
        let account_rel = paths::account_file(&account.username);

        let root = self.root().to_path_buf();
        let (old_dir, new_dir) = (
            paths::account_dir(&change.from.username),
            paths::account_dir(&change.to.username),
        );
        let mut old = Vec::new();
        collect_rel_files_in_dir(&root, &self.path_for(&old_dir)?, &mut old)?;
        let kept = self.kept_database_names(change)?;
        let any = change.names(None, &kept);
        let mut files: BTreeMap<String, (Moved, u32)> = BTreeMap::new();
        for rel in &old {
            let inner = rel
                .strip_prefix(&format!("{old_dir}/"))
                .unwrap_or(rel.as_str());
            let engine = database_engine_of(inner);
            let own = engine.map(|e| change.names(Some(e), &kept));
            let names = own.as_ref().unwrap_or(&any);
            let (bytes, mode) = self.file_bytes(rel)?;
            let moved = match serde_json::from_slice::<Value>(&bytes) {
                Ok(value) => Moved::Json(rewrite(value, &|text| change.text(text, names), None)),
                Err(_) => Moved::Bytes(bytes),
            };
            let inner = match engine {
                Some(_) => renamed_file(inner, names),
                None => inner.to_owned(),
            };
            files.insert(format!("{new_dir}/{inner}"), (moved, mode));
        }
        let mode = files.get(&account_rel).map_or(0o600, |(_, mode)| *mode);
        files.insert(account_rel, (Moved::Json(to_json(&account)?), mode));
        assert_readable(&files, &account)?;

        let mut writes: Vec<(String, Moved, u32)> = files
            .into_iter()
            .map(|(rel, (moved, mode))| (rel, moved, mode))
            .collect();
        let mut backups = old;
        let username = Some((change.from.username.as_str(), change.to.username.as_str()));
        for file in SERVER_FILES {
            let rel = paths::server_file(file);
            let Some(saved) = self.read_json_value(&rel)? else {
                continue;
            };
            let new = rewrite(saved.clone(), &|text| change.text(text, &any), username);
            if new != saved {
                let mode = self.file_bytes(&rel)?.1;
                backups.push(rel.clone());
                writes.push((rel, Moved::Json(new), mode));
            }
        }
        let mut uids = self.get_uid_allocator()?;
        let own = uids
            .allocated
            .iter_mut()
            .find(|a| a.uid == account.uid && a.username == change.from.username);
        if let Some(allocation) = own {
            allocation.username.clone_from(&account.username);
            let rel = paths::UID_ALLOCATOR_FILE.to_owned();
            let mode = self.file_bytes(&rel)?.1;
            backups.push(rel.clone());
            writes.push((rel, Moved::Json(to_json(&uids)?), mode));
        }

        self.run_locked_mutation_value("rename-account", &opts, |lease| {
            let refs: Vec<&str> = backups.iter().map(String::as_str).collect();
            lease.record_intent("rename-account", vec![new_dir.clone()], &refs)?;
            let done = writes
                .iter()
                .try_for_each(|(rel, moved, mode)| {
                    let path = self.path_for(rel)?;
                    match moved {
                        Moved::Json(value) => lease.write_state_json(&path, value, *mode),
                        Moved::Bytes(bytes) => lease.write_state_bytes(&path, bytes, *mode),
                    }
                })
                .and_then(|()| self.path_for(&old_dir))
                .and_then(|path| lease.remove_state_path(&path));
            if let Err(err) = done {
                let _ = lease.rollback_intent();
                return Err(err);
            }
            Ok(())
        })?;
        Ok(account)
    }

    /// The names of the account's databases and database users that do not change.
    pub fn kept_database_names(&self, change: &NameChange) -> Result<BTreeSet<String>> {
        let id = Some(change.account_id.as_str());
        let changing = |engine, user, name: &str| {
            change
                .databases
                .iter()
                .any(|d| d.engine == engine && d.user == user && d.from == name)
        };
        let databases = self
            .list_databases(id)?
            .into_iter()
            .map(|d| (false, d.name));
        let users = self.list_stored_database_users(id)?.into_iter();
        Ok(databases
            .chain(users.map(|u| (true, u.name)))
            .filter(|(user, name)| !changing(DatabaseEngine::Mariadb, *user, name))
            .map(|(_, name)| name)
            .collect())
    }

    fn file_bytes(&self, rel: &str) -> Result<(Vec<u8>, u32)> {
        let path = self.path_for(rel)?;
        let unreadable = |e: std::io::Error| {
            XpanelError::new(
                ErrorCode::ServiceUnavailable,
                format!("failed to read {}: {e}", path.display()),
            )
        };
        let mode = fs::metadata(&path).map_err(unreadable)?.mode() & 0o777;
        Ok((fs::read(&path).map_err(unreadable)?, mode))
    }
}

/// The engine whose records the file `inner` of an account's folder is one of.
fn database_engine_of(inner: &str) -> Option<DatabaseEngine> {
    [
        (paths::DatabaseEngine::Mariadb, DatabaseEngine::Mariadb),
        (
            paths::DatabaseEngine::Postgresql,
            DatabaseEngine::Postgresql,
        ),
    ]
    .into_iter()
    .find(|(dir, _)| inner.starts_with(&format!("{}/", paths::databases_dir(*dir))))
    .map(|(_, engine)| engine)
}

/// `databases/mariadb/users/<name>.json` under the name the record in it takes.
fn renamed_file(inner: &str, names: &Pairs) -> String {
    let (folder, file) = inner.rsplit_once('/').unwrap_or(("", inner));
    match file.strip_suffix(".json").and_then(|name| names.get(name)) {
        Some(new) => format!("{folder}/{new}.json"),
        None => inner.to_owned(),
    }
}

/// Reads the records under their new name as every later reader does, before any is written.
fn assert_readable(files: &BTreeMap<String, (Moved, u32)>, account: &StoredAccount) -> Result<()> {
    let below = |dir: String| {
        files.iter().filter_map(move |(rel, (moved, _))| {
            let name = rel.strip_prefix(&dir)?.strip_prefix('/')?;
            match moved {
                Moved::Json(value) if !name.contains('/') => Some(value),
                _ => None,
            }
        })
    };
    let user = &account.username;
    for value in below(paths::account_domains_dir(user)) {
        validate_domain_file(&typed::<Domain>(value)?, account)?;
    }
    let mut by_id = BTreeMap::new();
    for value in below(paths::account_databases_dir(
        user,
        paths::DatabaseEngine::Mariadb,
    )) {
        let database = validate_database_file(&typed::<Database>(value)?, account)?;
        by_id.insert(database.id.clone(), database);
    }
    for value in below(paths::account_database_users_dir(
        user,
        paths::DatabaseEngine::Mariadb,
    )) {
        validate_database_user_file(&typed::<StoredDatabaseUser>(value)?, account, &by_id)?;
    }
    let mut owners = BTreeSet::new();
    for value in below(paths::account_database_users_dir(
        user,
        paths::DatabaseEngine::Postgresql,
    )) {
        owners.insert(
            validate_postgresql_user_file(&typed::<StoredPostgresqlUser>(value)?, account)?.name,
        );
    }
    for value in below(paths::account_databases_dir(
        user,
        paths::DatabaseEngine::Postgresql,
    )) {
        validate_postgresql_database_file(&typed::<Database>(value)?, account, &owners)?;
    }
    Ok(())
}
