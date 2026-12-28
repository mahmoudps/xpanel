//! Server-level database administration kept in the desired state: Additional MySQL Access
//! Hosts and their push to every account, Tweak Settings: SQL, the Database Map Tool and the
//! PostgreSQL account roles. Each change here is applied to the host by `store_mutate` before
//! the reply is sent.

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::OpenOptionsExt;

use serde_json::{Map, Value, json};
use xpanel_core::{AccountStatus, ErrorCode, Result, XpanelError};
use xpanel_os::db::{TWEAK_AUTOTUNE_LIMITS, TWEAK_INNODB_BY_RAM};
use xpanel_os::validate::db_grant_pattern;
use xpanel_state::validate::{
    assert_mariadb_name, assert_mariadb_user_name, panel_config_revision,
    parse_database_remote_entries,
};
use xpanel_state::{
    DatabaseGrant, DatabaseRemoteAccessEntry, MutationOptions, NewDatabaseUser, StateStore,
    now_iso_utc,
};

const ACCESS_HOSTS_FILE: &str = "panel/db-access-hosts.json";
const ACCESS_HOSTS_NAMESPACE: &str = "db-access-hosts";
const TWEAKS_FILE: &str = "tweak-settings.json";
const TWEAKS_NAMESPACE: &str = "tweak-settings";
const MAX_MAPPED_NAMES: usize = 100;

fn err(code: ErrorCode, message: impl Into<String>) -> XpanelError {
    XpanelError::new(code, message)
}

fn with_reason(code: ErrorCode, message: &str, pairs: &[(&str, &str)]) -> XpanelError {
    let detail: BTreeMap<String, Value> = pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), Value::String((*v).to_owned())))
        .collect();
    XpanelError::with_detail(code, message, detail)
}

/// The body has exactly these keys, so a misspelt field is refused rather than ignored.
fn exact<'a>(body: &'a Value, keys: &[&str]) -> Option<&'a Map<String, Value>> {
    let obj = body.as_object()?;
    (obj.len() == keys.len() && keys.iter().all(|k| obj.contains_key(*k))).then_some(obj)
}

fn applied(mut view: Value) -> Value {
    view["application"] = json!({ "status": "applied" });
    view
}

// --- Additional MySQL Access Hosts ------------------------------------------------------------

fn read_access_hosts(store: &StateStore) -> Result<(Value, Vec<DatabaseRemoteAccessEntry>)> {
    let raw = store
        .server_settings()
        .read_value_if_exists(ACCESS_HOSTS_FILE)?
        .unwrap_or(Value::Null);
    let hosts = match raw.get("hosts") {
        Some(list) => parse_database_remote_entries(
            &serde_json::from_value::<Vec<DatabaseRemoteAccessEntry>>(list.clone())
                .map_err(|_| err(ErrorCode::Validation, "the saved access hosts are invalid"))?,
        )?,
        None => Vec::new(),
    };
    Ok((raw, hosts))
}

fn access_hosts_view(raw: &Value, hosts: &[DatabaseRemoteAccessEntry]) -> Value {
    json!({
        "revision": panel_config_revision(ACCESS_HOSTS_NAMESPACE, raw),
        "hosts": hosts,
    })
}

pub fn access_hosts_get(store: &StateStore) -> Result<Value> {
    let (raw, hosts) = read_access_hosts(store)?;
    Ok(access_hosts_view(&raw, &hosts))
}

pub fn access_hosts_put(store: &StateStore, body: &Value) -> Result<Value> {
    let obj = exact(body, &["hosts", "expectedRevision"]).ok_or_else(|| {
        err(
            ErrorCode::Validation,
            "exactly hosts and expectedRevision are required",
        )
    })?;
    let rows = obj
        .get("hosts")
        .and_then(Value::as_array)
        .filter(|rows| {
            rows.iter()
                .all(|r| exact(r, &["host", "comment"]).is_some())
        })
        .ok_or_else(|| {
            err(
                ErrorCode::Validation,
                "hosts must be a list of host and comment",
            )
        })?;
    let (raw, current) = read_access_hosts(store)?;
    if obj.get("expectedRevision").and_then(Value::as_str)
        != Some(panel_config_revision(ACCESS_HOSTS_NAMESPACE, &raw).as_str())
    {
        return Err(err(
            ErrorCode::Conflict,
            "the access hosts changed since they were loaded; reload and try again",
        ));
    }
    let now = now_iso_utc();
    let mut entries = Vec::with_capacity(rows.len());
    for row in rows {
        let host = row["host"].as_str().unwrap_or_default().to_owned();
        let created_at = current
            .iter()
            .find(|e| e.host == host)
            .map_or_else(|| now.clone(), |e| e.created_at.clone());
        entries.push(DatabaseRemoteAccessEntry {
            comment: row["comment"].as_str().unwrap_or_default().to_owned(),
            host,
            created_at,
        });
    }
    let mut hosts = parse_database_remote_entries(&entries)?;
    hosts.sort_by(|a, b| a.host.cmp(&b.host));
    let saved = json!({ "hosts": hosts });
    store
        .server_settings()
        .write_json_with_mode(ACCESS_HOSTS_FILE, &saved, 0o640)?;
    Ok(access_hosts_view(&saved, &hosts))
}

/// Adds every saved access host to each active account's remote access list. The host apply
/// that follows (`store_mutate`) creates the matching MariaDB users and grants.
pub fn access_hosts_push(store: &StateStore, opts: &MutationOptions) -> Result<Value> {
    let (_, hosts) = read_access_hosts(store)?;
    if hosts.is_empty() {
        return Err(err(
            ErrorCode::PreconditionFailed,
            "save at least one access host before pushing",
        ));
    }
    let mut accounts = Vec::new();
    for acc in store.list_stored_accounts(None)? {
        if acc.status != AccountStatus::Active {
            continue;
        }
        let mut list = acc.database_remote_access.clone().unwrap_or_default();
        let added: Vec<String> = hosts
            .iter()
            .filter(|h| !list.iter().any(|e| e.host == h.host))
            .map(|h| h.host.clone())
            .collect();
        let state = if added.is_empty() {
            "unchanged"
        } else {
            list.extend(hosts.iter().filter(|h| added.contains(&h.host)).cloned());
            match store.set_database_remote_access(&acc.id, list, opts) {
                Ok(_) => "applied",
                Err(_) => "failed",
            }
        };
        let added = if state == "applied" {
            added
        } else {
            Vec::new()
        };
        accounts.push(json!({ "account": acc.username, "state": state, "added": added }));
    }
    Ok(json!({ "observedAt": now_iso_utc(), "accounts": accounts, "pending": [] }))
}

// --- Tweak Settings: SQL ----------------------------------------------------------------------

fn settings_view(raw: &Value) -> Value {
    let read = |(key, default): (&str, bool)| match raw {
        Value::Null => Value::Bool(default),
        Value::Object(map) => map.get(key).cloned().unwrap_or(Value::Bool(default)),
        _ => Value::Null,
    };
    json!({
        "revision": panel_config_revision(TWEAKS_NAMESPACE, raw),
        "state": if raw.is_null() || raw.is_object() { "read" } else { "invalid" },
        "autotuneLimits": read(TWEAK_AUTOTUNE_LIMITS),
        "innodbBufferPoolByRam": read(TWEAK_INNODB_BY_RAM),
    })
}

fn read_tweaks(store: &StateStore) -> Result<Value> {
    Ok(store
        .server_settings()
        .read_value_if_exists(TWEAKS_FILE)?
        .unwrap_or(Value::Null))
}

pub fn settings_get(store: &StateStore) -> Result<Value> {
    Ok(settings_view(&read_tweaks(store)?))
}

/// Saves the two SQL keys; other Tweak Settings keys stay as saved. The host apply renders the
/// MariaDB drop-in from them.
pub fn settings_put(store: &StateStore, body: &Value) -> Result<Value> {
    let obj = exact(
        body,
        &[
            "autotuneLimits",
            "innodbBufferPoolByRam",
            "expectedRevision",
        ],
    )
    .filter(|o| o["autotuneLimits"].is_boolean() && o["innodbBufferPoolByRam"].is_boolean())
    .ok_or_else(|| {
        err(
            ErrorCode::Validation,
            "exactly autotuneLimits, innodbBufferPoolByRam and expectedRevision are required",
        )
    })?;
    let raw = read_tweaks(store)?;
    if obj["expectedRevision"].as_str()
        != Some(panel_config_revision(TWEAKS_NAMESPACE, &raw).as_str())
    {
        return Err(err(
            ErrorCode::Conflict,
            "the settings changed since they were loaded; reload and try again",
        ));
    }
    let mut next = match raw {
        Value::Null => Map::new(),
        Value::Object(map) => map,
        _ => {
            return Err(err(
                ErrorCode::PreconditionFailed,
                "the saved Tweak Settings file needs review before it can be changed",
            ));
        }
    };
    next.insert(
        TWEAK_AUTOTUNE_LIMITS.0.to_owned(),
        obj["autotuneLimits"].clone(),
    );
    next.insert(
        TWEAK_INNODB_BY_RAM.0.to_owned(),
        obj["innodbBufferPoolByRam"].clone(),
    );
    let saved = Value::Object(next);
    store
        .server_settings()
        .write_json_with_mode(TWEAKS_FILE, &saved, 0o640)?;
    Ok(applied(settings_view(&saved)))
}

// --- Database Map Tool ------------------------------------------------------------------------

/// A server-only MariaDB user as the host reports it for adoption.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AdoptedUser {
    pub name: String,
    pub auth_plugin: String,
    pub auth_string: String,
    pub grants: BTreeMap<String, Vec<String>>,
}

fn name_list(obj: &Map<String, Value>, key: &str) -> Result<Vec<String>> {
    let bad = || {
        err(
            ErrorCode::Validation,
            format!("{key} must be a list of at most {MAX_MAPPED_NAMES} distinct names"),
        )
    };
    let list = obj.get(key).and_then(Value::as_array).ok_or_else(bad)?;
    let names: Vec<String> = list
        .iter()
        .map(|v| {
            v.as_str()
                .filter(|s| (1..=80).contains(&s.len()))
                .map(str::to_owned)
        })
        .collect::<Option<_>>()
        .ok_or_else(bad)?;
    let distinct: BTreeSet<&String> = names.iter().collect();
    if names.len() > MAX_MAPPED_NAMES || distinct.len() != names.len() {
        return Err(bad());
    }
    Ok(names)
}

/// The validated request of the Database Map Tool: the account and the names to assign to it.
pub fn map_request(body: &Value) -> Result<(String, Vec<String>, Vec<String>)> {
    let obj = exact(body, &["account", "databases", "users"]).ok_or_else(|| {
        err(
            ErrorCode::Validation,
            "exactly account, databases and users are required",
        )
    })?;
    let account = obj["account"]
        .as_str()
        .ok_or_else(|| err(ErrorCode::Validation, "account must be a username"))?
        .to_owned();
    let (databases, users) = (name_list(obj, "databases")?, name_list(obj, "users")?);
    if databases.is_empty() && users.is_empty() {
        return Err(err(
            ErrorCode::Validation,
            "name at least one database or user",
        ));
    }
    Ok((account, databases, users))
}

/// Refuses a database (`kind` "databases") or database user (`kind` "users") name that an import
/// or a transfer saves when MariaDB here already holds it, whatever its capitals, or was not
/// read (`held` is the host's `/host/databases/names`). A schema left under the account's own
/// prefix is held too: the build fills only names nobody has.
pub(crate) fn assert_kept_name_free(held: &Value, kind: &str, name: &str) -> Result<()> {
    let Some(names) = held[kind].as_array() else {
        return Err(err(
            ErrorCode::ServiceUnavailable,
            "MariaDB did not answer, so a database name kept from the source could not be checked",
        ));
    };
    if names
        .iter()
        .filter_map(Value::as_str)
        .any(|n| n.eq_ignore_ascii_case(name))
    {
        return Err(err(
            ErrorCode::Conflict,
            format!("MariaDB on this server already holds {name}; nothing was changed"),
        ));
    }
    Ok(())
}

/// The database and database user names of an import's plan that have no room, as the review's
/// conflicts: the saved state holds the name, or an import read before this one and not built
/// yet (`earlier`, their plans) names it too. Capitals make no difference, as in the store.
pub(crate) fn plan_name_conflicts(
    store: &StateStore,
    plan: &Value,
    earlier: &[Value],
) -> Result<Vec<Value>> {
    let names = |plan: &Value, key: &str| -> Vec<String> {
        plan[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x["name"].as_str().map(str::to_owned))
            .collect()
    };
    let saved_databases = store
        .list_databases(None)?
        .into_iter()
        .chain(store.list_postgresql_databases(None)?)
        .map(|d| d.name);
    let saved_users = store
        .list_stored_database_users(None)?
        .into_iter()
        .map(|u| u.name);
    let mut out = Vec::new();
    for (key, kind, saved) in [
        ("databases", "database", saved_databases.collect::<Vec<_>>()),
        ("dbUsers", "database-user", saved_users.collect()),
    ] {
        let here: BTreeSet<String> = saved.iter().map(|n| n.to_ascii_lowercase()).collect();
        let waiting: BTreeSet<String> = earlier
            .iter()
            .flat_map(|p| names(p, key))
            .map(|n| n.to_ascii_lowercase())
            .collect();
        for name in names(plan, key) {
            let low = name.to_ascii_lowercase();
            if here.contains(&low) {
                out.push(json!({ "kind": kind, "value": name }));
            } else if waiting.contains(&low) {
                out.push(json!({ "kind": kind, "value": name, "pending": true }));
            }
        }
    }
    Ok(out)
}

/// What the map changes: the account, each new database's grant pattern, and the users with
/// their grants as database names. Everything is checked here, before the first change.
#[derive(Debug, PartialEq, Eq)]
pub struct MapPlan {
    pub account_id: String,
    pub databases: Vec<String>,
    pub users: Vec<MappedUser>,
}

/// An adopted user with its grants keyed by database name.
#[derive(Debug, PartialEq, Eq)]
pub struct MappedUser {
    pub user: AdoptedUser,
    pub grants: BTreeMap<String, Vec<String>>,
}

pub fn map_plan(
    store: &StateStore,
    body: &Value,
    observed: &[String],
    adopted: &[AdoptedUser],
) -> Result<MapPlan> {
    let (username, databases, users) = map_request(body)?;
    let acc = store
        .get_account(&username)?
        .ok_or_else(|| err(ErrorCode::NotFound, "account not found"))?;
    if acc.status == AccountStatus::Terminating {
        return Err(err(
            ErrorCode::PreconditionFailed,
            "this account is being removed",
        ));
    }
    let saved_dbs = store.list_databases(None)?;
    let saved_pg = store.list_postgresql_databases(None)?;
    for name in &databases {
        if saved_dbs.iter().any(|d| &d.name == name) || saved_pg.iter().any(|d| &d.name == name) {
            return Err(with_reason(
                ErrorCode::Conflict,
                "this database already belongs to an account",
                &[("reason", "database_name_taken"), ("name", name)],
            ));
        }
        store.kept_name(&acc, assert_mariadb_name(name)?)?;
        if !observed.contains(name) {
            return Err(with_reason(
                ErrorCode::NotFound,
                "this database is not on the server",
                &[("reason", "database_not_observed"), ("name", name)],
            ));
        }
    }
    let saved_users = store.list_stored_database_users(None)?;
    for name in &users {
        if saved_users.iter().any(|u| &u.name == name) {
            return Err(with_reason(
                ErrorCode::Conflict,
                "this database user already belongs to an account",
                &[("reason", "already_owned"), ("name", name)],
            ));
        }
        store.kept_name(&acc, assert_mariadb_user_name(name)?)?;
    }
    if adopted.len() != users.len() || adopted.iter().zip(&users).any(|(a, n)| &a.name != n) {
        return Err(err(
            ErrorCode::ServiceUnavailable,
            "the database users could not be read",
        ));
    }
    // The account's databases after the map, by grant pattern.
    let mut owned: BTreeMap<String, String> = BTreeMap::new();
    for name in saved_dbs
        .iter()
        .filter(|d| d.account_id == acc.id)
        .map(|d| &d.name)
        .chain(&databases)
    {
        owned.insert(db_grant_pattern(name)?, name.clone());
        // `db_name` with bare underscores also names this database (each `_` matches any one
        // character); the saved grant uses the escaped pattern, which narrows it on reconcile.
        owned.insert(name.clone(), name.clone());
    }
    let mut planned = Vec::new();
    for user in adopted {
        // Reconciling a saved user removes grants it does not list, so a grant the map
        // cannot keep refuses the whole request.
        let mut grants = BTreeMap::new();
        for (pattern, privileges) in &user.grants {
            let Some(db) = owned.get(pattern) else {
                return Err(with_reason(
                    ErrorCode::PreconditionFailed,
                    "this database user has grants outside the account",
                    &[
                        ("reason", "database_user_grants_outside_account"),
                        ("name", &user.name),
                    ],
                ));
            };
            grants.insert(db.clone(), privileges.clone());
        }
        planned.push(MappedUser {
            user: user.clone(),
            grants,
        });
    }
    Ok(MapPlan {
        account_id: acc.id,
        databases,
        users: planned,
    })
}

/// Saves the plan: the databases first, then each user with its grants.
pub fn map_apply(
    store: &StateStore,
    body: &Value,
    plan: MapPlan,
    opts: &MutationOptions,
) -> Result<Value> {
    let mut changed = false;
    let result = (|| -> Result<()> {
        for name in &plan.databases {
            store.keep_database(&plan.account_id, name, opts)?;
            changed = true;
        }
        let by_name: BTreeMap<String, String> = store
            .list_databases(Some(&plan.account_id))?
            .into_iter()
            .map(|d| (d.name, d.id))
            .collect();
        for MappedUser { user, grants } in &plan.users {
            let saved = store.keep_database_user(
                &NewDatabaseUser {
                    account_id: plan.account_id.clone(),
                    name: user.name.clone(),
                    auth_string: user.auth_string.clone(),
                    auth_plugin: Some(user.auth_plugin.clone()),
                    initial_grant: None,
                },
                opts,
            )?;
            changed = true;
            let grants = grants
                .iter()
                .filter_map(|(db, privileges)| {
                    by_name.get(db).map(|id| DatabaseGrant {
                        database_id: id.clone(),
                        privileges: privileges.clone(),
                    })
                })
                .collect();
            store.set_database_user_grants(&saved.id, grants, opts)?;
        }
        Ok(())
    })();
    if let Err(e) = result {
        if !changed {
            return Err(e);
        }
        let mut detail = BTreeMap::new();
        detail.insert("stateChanged".to_owned(), Value::Bool(true));
        detail.insert("verificationRequired".to_owned(), Value::Bool(true));
        detail.insert("reason".to_owned(), json!(e.code.as_str()));
        return Err(XpanelError::with_detail(
            ErrorCode::ServiceUnavailable,
            "part of the map was saved; review the account before retrying",
            detail,
        ));
    }
    let users: Vec<&String> = plan.users.iter().map(|m| &m.user.name).collect();
    Ok(applied(json!({
        "account": body["account"],
        "databases": plan.databases,
        "users": users,
    })))
}

// --- Configure PostgreSQL ---------------------------------------------------------------------

/// xPanel names every role `<username>_<suffix>`, so the role cPanel names after the account
/// is `<username>_owner` here.
pub fn account_role_name(username: &str) -> String {
    format!("{username}_owner")
}

/// Creates `<username>_owner` for each account without a role. Its password stays unknown
/// (a random verifier) until the owner sets one on the PostgreSQL page.
pub fn create_account_roles(
    store: &StateStore,
    verifier: impl Fn() -> String,
    opts: &MutationOptions,
) -> Result<Value> {
    let (mut created, mut failed) = (Vec::new(), Vec::new());
    for acc in store.accounts_without_postgresql_role()? {
        match store.create_postgresql_user(
            &acc.id,
            &account_role_name(&acc.username),
            &verifier(),
            opts,
        ) {
            Ok(_) => created.push(acc.username),
            Err(_) => failed.push(acc.username),
        }
    }
    Ok(applied(json!({ "created": created, "failed": failed })))
}

pub(crate) const PMA_FILE: &str = "panel/phpmyadmin-access.json";
const PMA_NAMESPACE: &str = "phpmyadmin-access";
/// Ports of the panel, mail and database services; phpMyAdmin never takes one of them.
const RESERVED_PORTS: &[u64] = &[
    21, 22, 25, 53, 80, 110, 143, 443, 465, 587, 993, 995, 2078, 2079, 2080, 2082, 2083, 2086,
    2087, 2095, 2096, 3306, 5432, 6379, 27017,
];

fn pma_defaults() -> Value {
    json!({ "publicAccess": false, "httpPort": 8008, "httpsPort": 8009, "phpVersion": null, "basicAuth": null })
}

/// The saved access file, when it reads as one: exactly its keys with sane values.
fn pma_parse(raw: &Value) -> Option<&Map<String, Value>> {
    let obj = exact(
        raw,
        &[
            "publicAccess",
            "httpPort",
            "httpsPort",
            "phpVersion",
            "basicAuth",
        ],
    )?;
    let port = |v: &Value| v.as_u64().is_some_and(|p| (1..=65535).contains(&p));
    let ok = obj["publicAccess"].is_boolean()
        && port(&obj["httpsPort"])
        && (obj["httpPort"].is_null() || port(&obj["httpPort"]))
        && obj["httpPort"] != obj["httpsPort"]
        && (obj["phpVersion"].is_null() || obj["phpVersion"].is_string())
        && (obj["basicAuth"].is_null()
            || exact(&obj["basicAuth"], &["user", "hash"]).is_some_and(|a| {
                a["user"].as_str().is_some_and(pma_user_ok)
                    && a["hash"].as_str().is_some_and(|h| h.starts_with("$6$"))
            }));
    ok.then_some(obj)
}

fn pma_user_ok(user: &str) -> bool {
    (1..=32).contains(&user.len())
        && user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn pma_raw(store: &StateStore) -> Result<Value> {
    Ok(store
        .server_settings()
        .read_value_if_exists(PMA_FILE)?
        .unwrap_or(Value::Null))
}

fn pma_view(raw: &Value, host: &Value) -> Value {
    let defaults = pma_defaults();
    let value = if raw.is_null() {
        defaults.as_object()
    } else {
        pma_parse(raw)
    };
    json!({
        "revision": panel_config_revision(PMA_NAMESPACE, raw),
        "state": if value.is_some() { "read" } else { "invalid" },
        "publicAccess": value.is_some_and(|v| v["publicAccess"] == true),
        "httpPort": value.map_or(Value::Null, |v| v["httpPort"].clone()),
        "httpsPort": value.map_or(Value::Null, |v| v["httpsPort"].clone()),
        "phpVersion": value.map_or(Value::Null, |v| v["phpVersion"].clone()),
        "basicAuthUser": value.map_or(Value::Null, |v| v["basicAuth"]["user"].clone()),
        "host": host,
        "actions": { "save": host["installed"] == true },
    })
}

/// phpMyAdmin access as saved, with what the host offers (`host` from the agent).
pub fn phpmyadmin_access_get(store: &StateStore, host: &Value) -> Result<Value> {
    Ok(pma_view(&pma_raw(store)?, host))
}

/// Saves phpMyAdmin access; the host apply renders the nginx server, the PHP-FPM pool and the
/// sign-on files from it. `password_hash` is the SHA-512-crypt of a new access password.
pub fn phpmyadmin_access_put(
    store: &StateStore,
    body: &Value,
    host: &Value,
    password_hash: Option<&str>,
) -> Result<Value> {
    let obj = exact(
        body,
        &[
            "publicAccess",
            "httpPort",
            "httpsPort",
            "phpVersion",
            "basicAuthUser",
            "basicAuthPassword",
            "expectedRevision",
        ],
    )
    .filter(|o| o["publicAccess"].is_boolean() && o["expectedRevision"].is_string())
    .ok_or_else(|| {
        err(
            ErrorCode::Validation,
            "the phpMyAdmin access fields are required",
        )
    })?;
    if host["installed"] != true {
        return Err(with_reason(
            ErrorCode::PreconditionFailed,
            "phpMyAdmin is not installed on this server; install it from the Software center first",
            &[("reason", "phpmyadmin_not_installed")],
        ));
    }
    let settings = store.get_server_settings()?.map(|s| s.settings);
    let taken: Vec<u64> = settings
        .iter()
        .flat_map(|s| [s.panel_port, s.ssh_port, s.backend_port, s.backend_tls_port])
        .map(u64::from)
        .collect();
    let allowed: Option<Vec<u64>> = host["allowedPorts"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_u64).collect());
    let port = |v: &Value| -> Result<u64> {
        let p = v
            .as_u64()
            .filter(|p| {
                (1..=65535).contains(p) && !RESERVED_PORTS.contains(p) && !taken.contains(p)
            })
            .ok_or_else(|| {
                with_reason(
                    ErrorCode::Validation,
                    "choose a free port that no panel or mail service uses",
                    &[("reason", "phpmyadmin_port_reserved")],
                )
            })?;
        if allowed.as_ref().is_some_and(|a| !a.contains(&p)) {
            return Err(with_reason(
                ErrorCode::Validation,
                "on this system nginx may bind only the listed ports",
                &[("reason", "phpmyadmin_port_selinux")],
            ));
        }
        Ok(p)
    };
    let https_port = port(&obj["httpsPort"])?;
    let http_port = match &obj["httpPort"] {
        Value::Null => None,
        v => Some(port(v)?),
    };
    if http_port == Some(https_port) {
        return Err(err(ErrorCode::Validation, "the two ports must differ"));
    }
    let php_version = &obj["phpVersion"];
    if !php_version.is_null()
        && !host["phpVersions"]
            .as_array()
            .is_some_and(|v| v.contains(php_version))
    {
        let supported: Vec<&str> = host["supportedPhp"]
            .as_array()
            .map(|all| all.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        if let (Some(version), Some(lowest), Some(highest)) =
            (php_version.as_str(), supported.first(), supported.last())
            && !supported.contains(&version)
        {
            return Err(with_reason(
                ErrorCode::Validation,
                &format!(
                    "phpMyAdmin on this server runs on PHP {lowest} to {highest}, not PHP {version}"
                ),
                &[("reason", "phpmyadmin_php_unsupported")],
            ));
        }
        return Err(with_reason(
            ErrorCode::Validation,
            "this PHP version has no PHP-FPM on the server",
            &[("reason", "phpmyadmin_php_missing")],
        ));
    }
    let raw = pma_raw(store)?;
    if obj["expectedRevision"].as_str() != Some(panel_config_revision(PMA_NAMESPACE, &raw).as_str())
    {
        return Err(err(
            ErrorCode::Conflict,
            "the phpMyAdmin access settings changed since they were loaded; reload and try again",
        ));
    }
    let current = pma_parse(&raw)
        .map(|c| c["basicAuth"].clone())
        .unwrap_or(Value::Null);
    let basic_auth = match obj["basicAuthUser"].as_str() {
        None if obj["basicAuthUser"].is_null() => Value::Null,
        Some(user) if pma_user_ok(user) => match (password_hash, current["hash"].as_str()) {
            (Some(hash), _) | (None, Some(hash)) => json!({ "user": user, "hash": hash }),
            (None, None) => {
                return Err(with_reason(
                    ErrorCode::Validation,
                    "a password is required for the access user",
                    &[("reason", "phpmyadmin_password_required")],
                ));
            }
        },
        _ => {
            return Err(with_reason(
                ErrorCode::Validation,
                "the access user name is not accepted",
                &[("reason", "phpmyadmin_user_rejected")],
            ));
        }
    };
    let next = json!({
        "publicAccess": obj["publicAccess"],
        "httpPort": http_port,
        "httpsPort": https_port,
        "phpVersion": php_version,
        "basicAuth": basic_auth,
    });
    store.server_settings().write_json(PMA_FILE, &next)?;
    let mut view = pma_view(&next, host);
    view["application"] = json!({ "status": "applied" });
    Ok(view)
}

// ---- MongoDB archive upload -----------------------------------------------------------------

/// Where an archive waits for the agent, under the server scope; the agent reads the same path.
const MONGODB_UPLOAD_DIR: &str = "transfers/mongodb";
pub(crate) const MONGODB_CHUNK_BYTES: u64 = 4 * 1024 * 1024;
const MONGODB_UPLOAD_MAX_BYTES: u64 = 20 * 1024 * 1024 * 1024;

/// The one upload in progress. A new upload replaces it; a restart of the API forgets it, and
/// its partial file is replaced by the next one.
struct MongodbUpload {
    id: String,
    filename: String,
    bytes: u64,
}

static MONGODB_UPLOAD: std::sync::Mutex<Option<MongodbUpload>> = std::sync::Mutex::new(None);

fn upload_io(e: std::io::Error) -> XpanelError {
    XpanelError::with_detail(
        ErrorCode::ServiceUnavailable,
        format!("the upload could not be stored: {e}"),
        [("stateChanged".to_owned(), json!(false))].into(),
    )
}

fn upload_busy() -> XpanelError {
    err(ErrorCode::ServiceUnavailable, "the upload record is busy")
}

/// Removes every file this upload folder holds: only one upload lives at a time.
fn clear_uploads(dir: &std::path::Path) {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

fn free_bytes(dir: &std::path::Path) -> Option<u64> {
    let s = nix::sys::statvfs::statvfs(dir).ok()?;
    Some(s.blocks_available() as u64 * s.fragment_size() as u64)
}

/// `POST services/mongodb/import`: announces an archive of `bytes` bytes named `filename`.
pub fn mongodb_upload_start(store: &StateStore, body: &Value) -> Result<Value> {
    let o = exact(body, &["filename", "bytes"]).ok_or_else(|| {
        err(
            ErrorCode::Validation,
            "exactly filename and bytes are required",
        )
    })?;
    let filename = o["filename"]
        .as_str()
        .filter(|f| {
            (4..=255).contains(&f.len())
                && f.ends_with(".gz")
                && !f.contains(['/', '\\'])
                && !f.chars().any(char::is_control)
        })
        .ok_or_else(|| err(ErrorCode::Validation, "choose a .gz mongodump archive"))?;
    let bytes = o["bytes"]
        .as_u64()
        .filter(|b| (1..=MONGODB_UPLOAD_MAX_BYTES).contains(b))
        .ok_or_else(|| {
            err(
                ErrorCode::LimitExceeded,
                "the archive must be 1 byte to 20 GiB",
            )
        })?;
    let dir = store.server_settings().resolve_rel(MONGODB_UPLOAD_DIR)?;
    xpanel_state::atomic::ensure_state_dir(&dir, store.state_gid())?;
    let mut active = MONGODB_UPLOAD.lock().map_err(|_| upload_busy())?;
    clear_uploads(&dir);
    if free_bytes(&dir).is_none_or(|free| free < bytes.saturating_mul(2)) {
        return Err(with_reason(
            ErrorCode::PreconditionFailed,
            "the server needs twice the archive size free to take it",
            &[("reason", "disk_space_low")],
        ));
    }
    let id = uuid::Uuid::new_v4().to_string();
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(dir.join(format!("{id}.part")))
        .map_err(upload_io)?;
    *active = Some(MongodbUpload {
        id: id.clone(),
        filename: filename.to_owned(),
        bytes,
    });
    Ok(json!({ "id": id, "chunkBytes": MONGODB_CHUNK_BYTES }))
}

/// `PUT services/mongodb/import/<id>`: one base64 chunk at `offset`. When the last byte lands it
/// returns the finished upload `{ id, filename }` for the agent to take.
pub fn mongodb_upload_put(
    store: &StateStore,
    id: &str,
    body: &Value,
) -> Result<(Value, Option<Value>)> {
    use base64::Engine;
    use std::io::Write;
    let o = exact(body, &["offset", "data"]).ok_or_else(|| {
        err(
            ErrorCode::Validation,
            "exactly offset and data are required",
        )
    })?;
    let offset = o["offset"]
        .as_u64()
        .ok_or_else(|| err(ErrorCode::Validation, "offset is required"))?;
    let data = o["data"]
        .as_str()
        .filter(|d| !d.is_empty() && d.len() as u64 <= MONGODB_CHUNK_BYTES.div_ceil(3) * 4)
        .and_then(|d| base64::engine::general_purpose::STANDARD.decode(d).ok())
        .ok_or_else(|| {
            err(
                ErrorCode::Validation,
                "data must be one base64 chunk of at most 4 MiB",
            )
        })?;
    let mut active = MONGODB_UPLOAD.lock().map_err(|_| upload_busy())?;
    let upload = active.as_ref().filter(|u| u.id == id).ok_or_else(|| {
        with_reason(
            ErrorCode::NotFound,
            "this upload is no longer open; start it again",
            &[("reason", "mongodb_import_expired")],
        )
    })?;
    let dir = store.server_settings().resolve_rel(MONGODB_UPLOAD_DIR)?;
    let part = dir.join(format!("{id}.part"));
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&part)
        .map_err(upload_io)?;
    let size = f.metadata().map_err(upload_io)?.len();
    if size != offset {
        let mut e = err(
            ErrorCode::Conflict,
            format!("the upload continues at byte {size}"),
        );
        e.detail.insert("stateChanged".to_owned(), json!(false));
        e.detail.insert("received".to_owned(), json!(size));
        return Err(e);
    }
    let received = size + data.len() as u64;
    if received > upload.bytes {
        return Err(err(
            ErrorCode::Validation,
            "the chunk runs past the announced archive size",
        ));
    }
    f.write_all(&data).map_err(upload_io)?;
    f.sync_data().map_err(upload_io)?;
    if received < upload.bytes {
        return Ok((json!({ "received": received, "complete": false }), None));
    }
    std::fs::rename(&part, dir.join(format!("{id}.archive.gz"))).map_err(upload_io)?;
    let done = json!({ "id": id, "filename": upload.filename });
    *active = None;
    Ok((
        json!({ "received": received, "complete": true }),
        Some(done),
    ))
}

/// Removes a finished upload the agent did not take.
pub fn mongodb_upload_discard(store: &StateStore, id: &str) {
    if let Ok(dir) = store.server_settings().resolve_rel(MONGODB_UPLOAD_DIR) {
        let _ = std::fs::remove_file(dir.join(format!("{id}.archive.gz")));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_requests_are_exact_bounded_and_distinct() {
        let ok = map_request(&json!({ "account": "al", "databases": ["al_a"], "users": [] }));
        assert_eq!(ok.unwrap(), ("al".into(), vec!["al_a".into()], vec![]));
        for bad in [
            json!({ "account": "al", "databases": [], "users": [] }),
            json!({ "account": "al", "databases": ["al_a", "al_a"], "users": [] }),
            json!({ "account": "al", "databases": ["al_a"] }),
            json!({ "account": "al", "databases": ["al_a"], "users": [], "x": 1 }),
            json!({ "account": "al", "databases": [""], "users": [] }),
        ] {
            assert!(map_request(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn settings_view_reports_defaults_and_invalid_files() {
        let v = settings_view(&Value::Null);
        assert_eq!(v["state"], "read");
        assert_eq!(v["autotuneLimits"], true);
        assert_eq!(v["innodbBufferPoolByRam"], false);
        let v = settings_view(&json!({ "sql.innodbBufferPoolByRam": true }));
        assert_eq!(v["innodbBufferPoolByRam"], true);
        let v = settings_view(&json!([1]));
        assert_eq!(v["state"], "invalid");
        assert!(v["autotuneLimits"].is_null());
    }

    #[test]
    fn a_saved_name_needs_a_read_mariadb_that_does_not_hold_it() {
        let held = json!({
            "databases": ["mysql", "wordpress", "alice_left"],
            "users": ["root", "shop"],
        });
        assert!(assert_kept_name_free(&held, "databases", "psrc1_shop").is_ok());
        assert!(assert_kept_name_free(&held, "users", "wordpress").is_ok());
        // Capitals make no other name, and a schema left under the account's own prefix is
        // held like any other.
        for (kind, name) in [
            ("databases", "wordpress"),
            ("databases", "WordPress"),
            ("databases", "alice_left"),
            ("users", "Shop"),
        ] {
            let taken = assert_kept_name_free(&held, kind, name).unwrap_err();
            assert_eq!(taken.code, ErrorCode::Conflict, "{name}");
        }
        // With MariaDB unread no name passes.
        for name in ["wordpress", "alice_wp"] {
            let unread = assert_kept_name_free(&Value::Null, "databases", name);
            assert_eq!(unread.unwrap_err().code, ErrorCode::ServiceUnavailable);
        }
    }

    #[test]
    fn account_roles_carry_the_account_prefix() {
        assert_eq!(account_role_name("alice"), "alice_owner");
    }
}
