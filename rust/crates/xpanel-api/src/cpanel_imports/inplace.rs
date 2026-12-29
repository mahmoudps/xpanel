//! Accounts an in-place migration adopted where they lie (SERVER-MIGRATION.md 18.4.2), put into
//! xPanel's state through the import: a record of origin `inplace` holds the reader's plan, the
//! account gets the uid and home its adoption gave its system user, and the import's host steps
//! run without its restore, since the account's files, mail and databases are in place already.

use std::path::{Component, Path};

use axum::http::Method;
use serde_json::{Value, json};
use uuid::Uuid;
use xpanel_core::{Account, ErrorCode, Result, XpanelError};
use xpanel_state::{
    IpOwnerKind, IpRole, MutationOptions, ServerIpEntry, ServerSettings, StateStore,
    StateStoreConfig,
};

use super::{
    DOC_LOCK, applications, carry, invalid, list_ref, only_keys, project, read_all, revision,
    running, set_running, unchanged, write_all,
};
use crate::AppState;
use crate::routes::{ApiError, CallerContext};

pub(super) const ORIGIN: &str = "inplace";

/// What an adopted account keeps from its adoption.
pub(super) struct Adopted {
    pub(super) uid: u32,
    pub(super) home_base: String,
}

/// The adoption an import record names; `None` for a record of another origin.
pub(super) fn adopted(rec: &Value) -> Result<Option<Adopted>> {
    if rec["origin"] != ORIGIN {
        return Ok(None);
    }
    let uid = rec["inplace"]["uid"]
        .as_u64()
        .and_then(|u| u32::try_from(u).ok());
    match (uid, rec["inplace"]["homeBase"].as_str()) {
        (Some(uid), Some(base)) => Ok(Some(Adopted {
            uid,
            home_base: base.to_owned(),
        })),
        _ => Err(unchanged(
            ErrorCode::PreconditionFailed,
            "the in-place import names no uid and home",
        )),
    }
}

/// The run and the account a request names, checked.
fn names(params: &Value) -> Result<(&str, &str)> {
    let run = params["run"]
        .as_str()
        .filter(|r| Uuid::parse_str(r).is_ok_and(|u| u.hyphenated().to_string() == *r))
        .ok_or_else(|| unchanged(ErrorCode::NotFound, "no migration run has this id"))?;
    let user = params["user"]
        .as_str()
        .filter(|u| xpanel_os::validate::validate_username(u).is_ok_and(|v| v == *u))
        .ok_or_else(|| invalid("the account name is not one this server gives"))?;
    Ok((run, user))
}

fn position(imports: &[Value], run: &str, user: &str) -> Option<usize> {
    imports
        .iter()
        .position(|r| r["origin"] == ORIGIN && r["run"] == run && r["targetUsername"] == user)
}

fn busy() -> XpanelError {
    XpanelError::new(ErrorCode::ServiceUnavailable, "the import records are busy")
}

/// The record of the account `user` that the run `run` put into state, as a page shows it.
pub(crate) fn find(store: &StateStore, run: &str, user: &str) -> Result<Option<Value>> {
    let _guard = DOC_LOCK.lock().map_err(|_| busy())?;
    let imports = read_all(store)?;
    Ok(position(&imports, run, user).map(|at| project(&imports[at])))
}

/// The home base of `home`, the account's home its adoption gave it: `<base>/<user>`, absolute
/// and plain.
fn home_base<'a>(home: &'a str, user: &str) -> Result<&'a str> {
    let path = Path::new(home);
    let plain = path.is_absolute()
        && !home.ends_with('/')
        && path
            .components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)));
    match (plain, path.file_name(), path.parent()) {
        (true, Some(name), Some(base)) if name == user && base != Path::new("/") => {
            base.to_str().ok_or_else(|| invalid("home must be UTF-8"))
        }
        _ => Err(invalid(format!(
            "home must be the absolute path <home base>/{user}"
        ))),
    }
}

enum Next {
    /// The record waits for its import.
    Import(Value),
    /// Nothing is left to save in state.
    Done(Value),
}

/// `transfers.inplace_imports.import`: puts the account `user` the run `run` adopted into
/// xPanel's state from the reader's plan (`body.read`), with the uid (`body.uid`) and home
/// (`body.home`) its adoption gave it. Once more for the same run and account it saves nothing
/// again: an account already in state is answered as it is (`resumed` while its import's host
/// steps are not finished yet).
pub(crate) fn import(store: &StateStore, actor: &str, params: &Value) -> Result<Value> {
    let (run, user) = names(params)?;
    let body = &params["body"];
    only_keys(body, &["uid", "home", "read"])?;
    let uid = body["uid"]
        .as_u64()
        .and_then(|u| u32::try_from(u).ok())
        .ok_or_else(|| invalid("uid is the number the adoption gave the account"))?;
    let base = home_base(body["home"].as_str().unwrap_or_default(), user)?;
    let read = &body["read"];
    only_keys(read, &["plan", "unmapped"])?;
    let plan = read["plan"].clone();
    if !plan.is_object() || plan["account"]["username"] != user {
        return Err(invalid("the plan read is not this account's"));
    }
    let unmapped = match &read["unmapped"] {
        Value::Null => json!([]),
        list @ Value::Array(_) => list.clone(),
        _ => return Err(invalid("unmapped is a list")),
    };
    let next = {
        let _guard = DOC_LOCK.lock().map_err(|_| busy())?;
        let mut imports = read_all(store)?;
        let now = crate::session::now_iso_utc();
        let at = match position(&imports, run, user) {
            Some(at) => at,
            None => {
                imports.push(json!({
                    "id": Uuid::new_v4().to_string(), "origin": ORIGIN, "run": run,
                    "filename": null, "source": null, "actor": actor,
                    "createdAt": now, "updatedAt": now, "state": "review", "targetUsername": user,
                    "bytes": null, "received": 0, "sha256": null, "plan": null, "conflicts": [],
                    "unmapped": [], "result": null, "error": null, "createdAccountId": null,
                }));
                imports.len() - 1
            }
        };
        let rec = &mut imports[at];
        let id = rec["id"].as_str().unwrap_or_default().to_owned();
        if running(&id) {
            return Err(unchanged(
                ErrorCode::Conflict,
                "the account is being put into xPanel's state now",
            ));
        }
        let made = match rec["createdAccountId"].as_str() {
            Some(aid) => store.get_account_by_id(aid)?,
            None => None,
        };
        let next = match (rec["state"].as_str(), made) {
            (Some("imported"), _) => Next::Done(json!({ "cpanelImport": project(rec) })),
            (Some("importing" | "failed"), Some(account)) => {
                rec["state"] = json!("importing");
                rec["error"] = Value::Null;
                rec["updatedAt"] = json!(now);
                Next::Done(json!({
                    "account": Account::from(&account),
                    "cpanelImport": project(rec),
                    "resumed": true,
                }))
            }
            (Some("review" | "importing" | "failed"), None) => {
                rec["state"] = json!("review");
                rec["plan"] = plan;
                rec["unmapped"] = unmapped;
                rec["inplace"] = json!({ "uid": uid, "homeBase": base });
                rec["createdAccountId"] = Value::Null;
                rec["result"] = Value::Null;
                rec["error"] = Value::Null;
                rec["updatedAt"] = json!(now);
                Next::Import(rec.clone())
            }
            _ => {
                return Err(unchanged(
                    ErrorCode::Conflict,
                    "the account's in-place import cannot go on from where it stands",
                ));
            }
        };
        write_all(store, &imports)?;
        if matches!(&next, Next::Done(out) if out["resumed"] == true) {
            set_running(&id, true);
        }
        next
    };
    let rec = match next {
        Next::Done(out) => return Ok(out),
        Next::Import(rec) => rec,
    };
    // The server serves the account's mail routing already, so it stays; nothing is cleaned up.
    let mut request = params.clone();
    request["id"] = rec["id"].clone();
    request["body"] = json!({
        "expectedRevision": revision(&rec),
        "planFromSource": true,
        "cleanup": [],
        "importMailRouting": list_ref(&rec["plan"]["mail"]).next().is_some(),
    });
    super::import(store, &request)
}

/// Puts the accounts a run will adopt (`requests`: the `run`, `user` and `body` of each one's
/// import) into a throw-away state below `folder`, through the import itself, and answers each
/// refusal (`user`, `message`). The engine asks while the old panel still serves, so a refusal
/// costs no downtime. The folder may hold password hashes: it is the caller's private one, and
/// the state in it is removed again.
pub fn rehearse(folder: &Path, requests: &[Value]) -> Result<Vec<Value>> {
    let root = folder.join("state-rehearsal");
    let made = std::fs::create_dir(&root).map_err(|e| {
        XpanelError::new(
            ErrorCode::ServiceUnavailable,
            format!("cannot create {}: {e}", root.display()),
        )
    });
    let refused = made.and_then(|()| rehearse_in(&root, requests));
    let _ = std::fs::remove_dir_all(&root);
    refused
}

/// Settings any store takes, for one that serves no host.
pub(crate) fn rehearsal_settings() -> ServerSettings {
    ServerSettings {
        hostname: "panel.example.test".to_owned(),
        nameservers: ["ns1.example.test", "ns2.example.test"]
            .map(str::to_owned)
            .to_vec(),
        admin_email: "admin@example.test".to_owned(),
        ..crate::default_server_settings()
    }
}

fn rehearse_in(root: &Path, requests: &[Value]) -> Result<Vec<Value>> {
    let store = StateStore::new(StateStoreConfig {
        root: root.to_path_buf(),
        state_gid: None,
    });
    // The installed panel reads the server's own addresses; any shared one serves here.
    let shared = ServerIpEntry {
        id: Uuid::new_v4().to_string(),
        address: "192.0.2.1".to_owned(),
        version: 4,
        prefix_length: 24,
        interface_name: "lo".to_owned(),
        role: IpRole::Shared,
        owner_kind: IpOwnerKind::Root,
        owner_id: None,
        ptr_hostname: None,
        is_primary: true,
        notes: String::new(),
        reserved: None,
        public_address: None,
        releasing: None,
    };
    let opts = MutationOptions::default();
    store.save_server_settings(&rehearsal_settings(), None, &opts)?;
    store.save_ip_pool(&[shared], &opts)?;
    let service = xpanel_os::service_password::hash(&crate::auth::random_token_b64url(32));
    let mut refused = Vec::new();
    for request in requests {
        let mut params = request.clone();
        params["_servicePasswordHash"] = json!(service);
        params["_initialPasswordHash"] = json!("$argon2id$v=19$m=65536,t=3,p=4$c2FsdHNhbHQ$aGFzaA");
        params["_observedPhp"] = json!({});
        if let Err(e) = import(&store, "root", &params) {
            refused.push(json!({ "user": request["user"], "message": e.message }));
        }
    }
    Ok(refused)
}

/// An account the run saved, as the host's answer to its apply names it.
pub(crate) struct Saved {
    pub(crate) id: String,
    username: String,
    home: String,
}

/// The accounts `users` that the run `run` saved in state.
pub(crate) fn accounts(store: &StateStore, run: &str, users: &[String]) -> Result<Vec<Saved>> {
    let _guard = DOC_LOCK.lock().map_err(|_| busy())?;
    let imports = read_all(store)?;
    let saved = |user: &String| {
        let aid = position(&imports, run, user)
            .and_then(|at| imports[at]["createdAccountId"].as_str())
            .map(|aid| store.get_account_by_id(aid))
            .transpose()?
            .flatten()
            .ok_or_else(|| {
                unchanged(
                    ErrorCode::NotFound,
                    format!("the run put no account {user} into state"),
                )
            })?;
        Ok(Saved {
            id: aid.id,
            username: aid.username,
            home: aid.home,
        })
    };
    users.iter().map(saved).collect()
}

/// What the host did not take of `accounts` in the apply that answered `applied`, each with its
/// account. The marks on a home (labels, the web server's access) follow its folders and are the
/// health pages' to show.
pub(crate) fn not_served(accounts: &[Saved], applied: &Value) -> Vec<String> {
    list_ref(&applied["accountUnitFailures"])
        .filter_map(|f| {
            let owner = accounts.iter().find(|a| f["username"] == a.username)?;
            let unit = f["unit"].as_str().filter(|u| *u != owner.home)?;
            let message = f["message"].as_str().unwrap_or_default();
            Some(format!("{}: {unit}: {message}", owner.username))
        })
        .collect()
}

/// The import record `id` with all it holds.
fn whole(store: &StateStore, id: &str) -> std::result::Result<Value, ApiError> {
    read_all(store)
        .map_err(ApiError::from_xpanel)?
        .into_iter()
        .find(|r| r["id"] == id)
        .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "cPanel import not found"))
}

/// Installs the certificates the old panel served, from `pairs`, and binds them in the saved
/// account, once: as the SSL page installs one, but an expired one too, and bound as a restore's
/// are. One the host refuses (a key not its own) is named not carried, and the account goes on.
/// Returns the record.
pub(crate) async fn certificates(
    state: &AppState,
    caller: &CallerContext,
    id: &str,
    pairs: &[Value],
) -> std::result::Result<Value, ApiError> {
    let rec = whole(&state.store, id)?;
    let plan = &rec["plan"];
    if list_ref(&plan["certificates"]).next().is_none() || !rec["result"]["certificates"].is_null()
    {
        return Ok(project(&rec));
    }
    let username = plan["account"]["username"].as_str().unwrap_or_default();
    let mut installed = Vec::new();
    for pair in pairs {
        let body = json!({
            "domain": pair["domain"],
            "fullchainPem": pair["fullchainPem"],
            "privateKeyPem": pair["privateKeyPem"],
        });
        let path = format!("/accounts/{username}/certificates/install?carried=true");
        if let Ok(prepared) = state
            .forward_agent_json(Some(caller), Method::POST, &path, Some(body))
            .await
        {
            installed
                .push(json!({ "domain": pair["domain"], "certificate": prepared["certificate"] }));
        }
    }
    let done = state
        .store_mutate(
            caller,
            "transfers.inplace_imports.certificates",
            json!({ "id": id, "certificates": installed }),
        )
        .await?;
    Ok(done["cpanelImport"].clone())
}

/// The end of an adopted account's import once the host serves it: its leech protection, its
/// webmail data, its suspension in state and the record's completion with the mapping. Its files,
/// mail and databases are where the adoption left them: nothing is restored. Returns the record.
pub(crate) async fn finish(
    state: &AppState,
    caller: &CallerContext,
    id: &str,
) -> std::result::Result<Value, ApiError> {
    let rec = whole(&state.store, id)?;
    let plan = &rec["plan"];
    let username = plan["account"]["username"].as_str().unwrap_or_default();
    let mut applied = 0;
    for folder in list_ref(&plan["leechProtection"]) {
        state
            .forward_agent_json(
                Some(caller),
                Method::POST,
                &format!("/accounts/{username}/leech-protection"),
                Some(json!({ "op": "apply", "path": folder["path"] })),
            )
            .await?;
        applied += 1;
    }
    let mut report = carry::Report::new(username);
    // Whole each time: the host knows what it brought before.
    carry::webmail(state, &rec, &mut report).await;
    carry::error_pages(state, caller, &rec, &mut report).await;
    applications::register(state, caller, &rec, applications::From::Here, &mut report).await;
    let mut mapping = json!({});
    report.append_to(&mut mapping);
    let done = state
        .store_mutate(
            caller,
            "transfers.inplace_imports.settle",
            json!({ "id": id, "restore": {}, "leechApplied": applied, "mapping": mapping["mapping"] }),
        )
        .await?;
    if plan["account"]["suspended"] == true
        && let Err(e) = crate::live_transfer::end_account_processes(state, username).await
    {
        tracing::warn!(
            username,
            error = e.message,
            "what runs as the account was not ended"
        );
    }
    Ok(done["cpanelImport"].clone())
}

/// `transfers.inplace_imports.settle`: suspends the account when its panel did and completes its
/// import record.
pub(crate) fn settle(store: &StateStore, params: &Value) -> Result<Value> {
    let id = params["id"].as_str().unwrap_or_default();
    let rec = read_all(store)?
        .into_iter()
        .find(|r| r["id"] == id)
        .ok_or_else(|| unchanged(ErrorCode::NotFound, "cPanel import not found"))?;
    if rec["plan"]["account"]["suspended"] == true
        && let Some(aid) = rec["createdAccountId"].as_str()
    {
        let opts = MutationOptions::by_administrator();
        store.suspend_account(aid, "suspended at the source server", &opts)?;
    }
    super::complete(store, params)
}

/// `transfers.inplace_imports.forget`: takes the account the run put into state out of it again,
/// with its record. Its files, mail and databases stay where they are: with the next apply the host
/// stops serving the account as xPanel's and nothing else. Without a record of this run nothing changes.
pub(crate) fn forget(store: &StateStore, params: &Value) -> Result<Value> {
    let (run, user) = names(params)?;
    let _guard = DOC_LOCK.lock().map_err(|_| busy())?;
    let mut imports = read_all(store)?;
    let Some(at) = position(&imports, run, user) else {
        return Ok(json!({ "forgotten": false, "accountId": null }));
    };
    if imports[at]["id"].as_str().is_some_and(running) {
        return Err(unchanged(
            ErrorCode::Conflict,
            "the account is being put into xPanel's state now",
        ));
    }
    let aid = imports[at]["createdAccountId"].as_str().map(str::to_owned);
    if let Some(aid) = &aid
        && store.get_account_by_id(aid)?.is_some()
    {
        store.delete_account(aid, &MutationOptions::default())?;
    }
    imports.remove(at);
    write_all(store, &imports)?;
    Ok(json!({ "forgotten": true, "accountId": aid }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use xpanel_core::Limit;
    use xpanel_state::{NewAccount, NewFeatureList};

    const RUN: &str = "6f1c2b9e-1d2a-4c3b-8a4d-5e6f7a8b9c0d";
    // No system user holds this number on a test machine.
    const UID: u64 = 47_321;

    fn store(dir: &crate::test_dir::TestDir) -> StateStore {
        let store = StateStore::new(StateStoreConfig {
            root: dir.to_path_buf(),
            state_gid: None,
        });
        let opts = MutationOptions::default();
        store
            .save_server_settings(&rehearsal_settings(), None, &opts)
            .unwrap();
        store
            .create_feature_list(
                &NewFeatureList {
                    name: "default".to_owned(),
                    owner_id: None,
                    disabled: Vec::new(),
                },
                &opts,
            )
            .unwrap();
        store
            .save_ip_pool(
                &[ServerIpEntry {
                    id: Uuid::new_v4().to_string(),
                    address: "192.0.2.10".to_owned(),
                    version: 4,
                    prefix_length: 24,
                    interface_name: "eth0".to_owned(),
                    role: IpRole::Shared,
                    owner_kind: IpOwnerKind::Root,
                    owner_id: None,
                    ptr_hostname: None,
                    is_primary: true,
                    notes: String::new(),
                    reserved: None,
                    public_address: None,
                    releasing: None,
                }],
                &opts,
            )
            .unwrap();
        store
    }

    /// The reader's plan of bob, whose database is on this server already.
    fn read() -> Value {
        json!({
            "plan": {
                "sourceUsername": "bob",
                "account": {
                    "username": "bob", "primaryDomain": "bob.example.test",
                    "contactEmail": "bob@bob.example.test", "sourcePlan": "default",
                    "shell": "none", "suspended": false,
                },
                "domains": [{ "name": "bob.example.test", "docRoot": "public_html" }],
                "databases": [{ "name": "bob_wp", "sourceName": "bob_wp" }],
                "dbUsers": [], "mailboxes": [], "dnsZones": [],
            },
            "unmapped": [],
        })
    }

    /// The request the route makes, with what the API adds before the operation.
    fn request(body: Value) -> Value {
        json!({
            "run": RUN, "user": "bob", "body": body,
            "_servicePasswordHash": xpanel_os::service_password::hash("unknown-to-anyone"),
            "_initialPasswordHash": "$argon2id$v=19$m=65536,t=3,p=4$c2FsdHNhbHQ$aGFzaA",
            "_observedPhp": {},
        })
    }

    fn body() -> Value {
        json!({ "uid": UID, "home": "/srv/home/bob", "read": read() })
    }

    #[test]
    fn an_import_beside_a_domain_of_another_account_is_named_at_review() {
        let dir = crate::test_dir::TestDir::new("xpanel-import-names-beside");
        let store = store(&dir);
        import(&store, "root", &request(body())).unwrap();
        let review = |name: &str| {
            let mut read = json!({
                "unmapped": [],
                "plan": {
                    "account": { "username": "carol" }, "warnings": [],
                    "domains": [{ "name": name }],
                },
            });
            let taken = !super::super::conflicts(&store, "x", &read["plan"])
                .unwrap()
                .is_empty();
            super::super::name_warnings(&store, &mut read).unwrap();
            let codes: Vec<String> = list_ref(&read["unmapped"])
                .filter_map(|w| w["code"].as_str().map(str::to_owned))
                .collect();
            (taken, codes)
        };
        assert_eq!(review("bob.example.test"), (true, vec![]));
        assert_eq!(review("www.bob.example.test"), (true, vec![]));
        let named = vec!["domain-overlap".to_owned()];
        assert_eq!(review("shop.bob.example.test"), (false, named.clone()));
        assert_eq!(review("example.test"), (false, named));
        assert_eq!(review("carol.example.test"), (false, vec![]));
    }

    #[test]
    fn the_tasks_of_a_closed_account_are_switched_on_once_the_import_closed_it() {
        use super::super::{CRON_COMMENT, complete, plan_named};
        let dir = crate::test_dir::TestDir::new("xpanel-import-tasks");
        let store = store(&dir);
        let opts = MutationOptions::default();
        let (plan_id, _) = plan_named(&store, "gold", &json!({}), &opts).unwrap();
        let tasks = json!([
            { "schedule": "@daily", "command": "php ran.php" },
            { "schedule": "@daily", "command": "php off.php", "held": "cron-off-at-source" },
        ]);
        let enabled = |user: &str, suspended: bool| {
            let new = NewAccount {
                username: user.to_owned(),
                primary_domain: format!("{user}.example"),
                plan_id: plan_id.clone(),
                owner_id: None,
                contact_email: format!("{user}@{user}.example"),
                ipv4: None,
                ipv6: None,
                extra_ips: None,
                shell: xpanel_core::ShellAccess::None,
                home_base: None,
                php: crate::default_php_settings(&store),
            };
            let aid = store.create_account(&new, &opts).unwrap().0.id;
            for job in list_ref(&tasks) {
                let (at, command) = (&job["schedule"], &job["command"]);
                let (at, command) = (at.as_str().unwrap(), command.as_str().unwrap());
                store
                    .create_cron_job(&aid, at, command, CRON_COMMENT, false, None, &opts)
                    .unwrap();
            }
            let plan = json!({ "account": { "suspended": suspended }, "cronJobs": tasks });
            let rec = json!({ "id": user, "state": "importing", "createdAccountId": aid, "plan": plan, "result": {} });
            write_all(&store, &[rec]).unwrap();
            complete(&store, &json!({ "id": user, "restore": {} })).unwrap();
            let jobs = store.list_cron_jobs(Some(&aid)).unwrap();
            jobs.into_iter()
                .filter(|j| j.enabled)
                .map(|j| j.command)
                .collect::<Vec<_>>()
        };
        assert_eq!(enabled("closed", true), ["php ran.php"]);
        assert!(enabled("open", false).is_empty());
    }

    #[test]
    fn a_folder_with_a_password_is_named_where_openlitespeed_serves_the_sites() {
        for (engine, named) in [
            (xpanel_core::Engine::Apache, 0),
            (xpanel_core::Engine::Openlitespeed, 1),
        ] {
            let dir = crate::test_dir::TestDir::new("xpanel-import-password-engine");
            let store = store(&dir);
            let mut settings = rehearsal_settings();
            settings.engine = engine;
            let opts = MutationOptions::default();
            store.save_server_settings(&settings, None, &opts).unwrap();
            let mut read = json!({ "unmapped": [], "plan": {
                "warnings": [], "passwordFolders": ["public_html/staff", ""],
            } });
            super::super::password_warning(&store, &mut read).unwrap();
            let lines: Vec<&Value> = list_ref(&read["unmapped"]).collect();
            assert_eq!(lines.len(), named, "{engine:?}");
            for line in lines {
                assert_eq!(line["code"], "protected-directory-open");
                let message = line["message"].as_str().unwrap();
                assert!(message.contains(" in public_html/staff, the home: "));
            }
        }
    }

    #[test]
    fn a_site_that_had_a_slash_after_its_document_root_is_saved_with_it() {
        let dir = crate::test_dir::TestDir::new("xpanel-inplace-slash");
        let store = store(&dir);
        let mut body = body();
        let slashes = [true, false];
        let sites = ["bob.example.test", "carol.example.test"];
        body["read"]["plan"]["domains"] = json!([
            { "name": sites[0], "docRoot": "public_html", "docRootSlash": slashes[0] },
            { "name": sites[1], "docRoot": "carol", "docRootSlash": slashes[1], "kind": "addon" },
        ]);
        import(&store, "root", &request(body)).unwrap();
        let saved = sites.map(|name| {
            let site = store.get_domain(name).unwrap().unwrap().site;
            site.is_some_and(|s| s.doc_root_slash == Some(true))
        });
        assert_eq!(saved, slashes);
    }

    #[test]
    fn a_conversion_on_a_server_without_a_feature_list_gives_the_new_plan_a_default_one() {
        let dir = crate::test_dir::TestDir::new("xpanel-inplace-feature-list");
        let store = store(&dir);
        let opts = MutationOptions::default();
        for list in store.list_feature_lists(Some(None)).unwrap() {
            store.delete_feature_list(&list.id, &opts).unwrap();
        }
        import(&store, "root", &request(body())).unwrap();
        let lists = store.list_feature_lists(Some(None)).unwrap();
        assert_eq!(
            (lists.len(), lists[0].name.as_str(), lists[0].disabled.len()),
            (1, "default", 0)
        );
        let account = store.get_account("bob").unwrap().unwrap();
        let plan = store.get_plan(&account.plan_id).unwrap().unwrap();
        assert_eq!(plan.feature_list_id, lists[0].id);
    }

    #[test]
    fn an_adopted_account_needs_no_plan_name_and_keeps_what_it_holds_past_its_limits() {
        let dir = crate::test_dir::TestDir::new("xpanel-inplace-limits");
        let store = store(&dir);
        let mut body = body();
        let plan = &mut body["read"]["plan"];
        plan["account"]["sourcePlan"] = Value::Null;
        plan["account"]["diskQuotaMb"] = json!(10);
        plan["account"]["caps"] = json!({ "databases": 1, "mailboxes": 3 });
        plan["databases"] = json!([
            { "name": "bob_wp", "sourceName": "bob_wp" },
            { "name": "bob_shop", "sourceName": "bob_shop" },
        ]);
        plan["home"] = json!({ "usedMb": 26, "roomMb": 1050 });
        plan["domains"][0]["phpWorkers"] = json!(100);
        import(&store, "root", &request(body)).unwrap();
        let account = store.get_account("bob").unwrap().unwrap();
        let plan = store.get_plan(&account.plan_id).unwrap().unwrap();
        assert_eq!(plan.name, "bob");
        assert_eq!(plan.caps.databases, Limit::Bounded(1));
        let own = xpanel_state::validate::effective_plan(&plan, &account);
        assert_eq!(own.caps.databases, Limit::Bounded(2));
        assert_eq!(own.caps.mailboxes, Limit::Bounded(3));
        assert_eq!(own.resources.disk_mb, Limit::Bounded(1050));
        // The source shows the size of the pool and sets no limit on it.
        assert_eq!(own.caps.php_workers, Limit::Bounded(100));
        let domains = store.list_domains(Some(&account.id)).unwrap();
        assert_eq!(domains[0].php.fpm.max_children, 100);
        assert_eq!(store.list_databases(Some(&account.id)).unwrap().len(), 2);
    }

    #[test]
    fn a_moved_login_keeps_its_ftp_name_unless_another_login_here_has_it() {
        let dir = crate::test_dir::TestDir::new("xpanel-import-ftp-names");
        let store = store(&dir);
        let moved = |user: &str, uid: u64| {
            let domain = format!("{user}.example.test");
            let mut read = read();
            let plan = &mut read["plan"];
            plan["sourceUsername"] = json!(user);
            plan["account"]["username"] = json!(user);
            plan["account"]["primaryDomain"] = json!(domain);
            plan["domains"][0]["name"] = json!(domain);
            plan["databases"] = json!([]);
            plan["ftpAccounts"] = [user, "site_up"]
                .map(|name| json!({ "login": format!("{name}@{domain}"), "sourceLogin": name, "ftpLogin": name, "ftpDir": "" }))
                .into();
            let mut params =
                request(json!({ "uid": uid, "home": format!("/home/{user}"), "read": read }));
            params["user"] = json!(user);
            let made = import(&store, "root", &params).unwrap();
            let mapping = made["cpanelImport"]["result"]["mapping"].clone();
            [user, "site_up"].map(|name| {
                let login = format!("{name}@{domain}");
                let held = store.get_service_user_by_login(&login).unwrap().unwrap();
                let row = list_ref(&mapping)
                    .find(|m| m["kind"] == "ftp" && m["subject"] == name)
                    .unwrap();
                (held.ftp_login, row["xpanel"].clone(), row["note"].clone())
            })
        };
        let kept = |name: &str| (Some(name.to_owned()), json!(name), Value::Null);
        assert_eq!(moved("ann", UID + 1), [kept("ann"), kept("site_up")]);
        assert_eq!(
            moved("bob", UID),
            [
                kept("bob"),
                (
                    None,
                    json!("site_up@bob.example.test"),
                    json!(
                        "ftp-account-renamed: the FTP name \"site_up\" belongs to another login here"
                    )
                )
            ]
        );
    }

    /// The plan here of `user`, fetched from another server with `account` over what the reader says.
    fn plan_of_fetched(store: &StateStore, user: &str, account: Value) -> xpanel_state::Plan {
        let mut plan = read()["plan"].take();
        plan["sourceUsername"] = json!(user);
        plan["account"]["username"] = json!(user);
        plan["account"]["primaryDomain"] = json!(format!("{user}.example.test"));
        for (key, value) in account.as_object().unwrap() {
            plan["account"][key] = value.clone();
        }
        plan["domains"][0]["name"] = json!(format!("{user}.example.test"));
        plan["databases"] = json!([]);
        // The imports that run are known by their id to every test of this process.
        let id = Uuid::new_v4().to_string();
        let rec = json!({ "id": id, "origin": "ssh", "state": "review", "targetUsername": user, "plan": plan });
        write_all(store, std::slice::from_ref(&rec)).unwrap();
        let mut params = request(json!({
            "expectedRevision": super::super::revision(&rec), "action": "import", "planFromSource": true,
        }));
        params["id"] = json!(id);
        super::super::import(store, &params).unwrap();
        let account = store.get_account(user).unwrap().unwrap();
        store.get_plan(&account.plan_id).unwrap().unwrap()
    }

    #[test]
    fn a_fetched_account_whose_source_names_no_plan_gets_the_default_one() {
        let dir = crate::test_dir::TestDir::new("xpanel-import-no-plan");
        let store = store(&dir);
        for user in ["bob", "ann"] {
            let plan = plan_of_fetched(&store, user, json!({ "sourcePlan": null }));
            assert_eq!(plan.name, "default");
        }
        let plans = store.list_plans(None).unwrap();
        assert_eq!(plans.iter().filter(|p| p.name == "default").count(), 1);
    }

    #[test]
    fn limits_a_source_does_not_state_are_named_once_and_a_larger_php_pool_is_kept() {
        let dir = crate::test_dir::TestDir::new("xpanel-import-unstated");
        let store = store(&dir);
        let caps = |workers: Value| {
            json!({
                "addonDomains": 1, "aliasDomains": 1, "subdomains": 1, "mailboxes": 1, "forwarders": 1,
                "mailingLists": 1, "ftpAccounts": 1, "databases": 1, "phpWorkers": workers,
            })
        };
        let said = |workers: Value, pools: &[u64]| {
            let domains: Vec<Value> = pools.iter().map(|n| json!({ "phpWorkers": n })).collect();
            let mut read = json!({ "unmapped": [], "plan": { "warnings": [], "domains": domains, "account": {
                "username": "bob", "sourcePlan": "gold", "diskQuotaMb": 500, "caps": caps(workers),
            } } });
            super::super::limits_warning(&store, &mut read).unwrap();
            read["plan"]["warnings"].take()
        };
        let line = |values: &str| {
            json!([{
                "code": "limits-not-stated",
                "message": "the old server states no value for some limits, so they are those of the plan gold here; change them in the plan, or for this account alone with this command:",
                "snippet": format!("xwhmapi account set-limits bob {values}"),
            }])
        };
        let rest = r#"'resources:={"bandwidthMbMonth":102400,"memoryMb":2048,"maxProcesses":64,"cpuPercent":100}'"#;
        assert_eq!(
            said(json!(null), &[5, 8]),
            line(&format!(r#"{rest} 'caps:={{"phpWorkers":8}}'"#))
        );
        assert_eq!(said(json!(null), &[5, 30]), line(rest));
        assert_eq!(said(json!(4), &[5, 30]), line(rest));

        let limits = |workers: u64| json!({ "phpWorkers": workers });
        assert_eq!(
            super::super::carry::stated_limits(
                &json!({ "domains": [limits(30), limits(5000)] }),
                Limit::Bounded(8)
            ),
            std::collections::BTreeMap::from([("phpWorkers", Limit::Bounded(1024))])
        );
    }

    #[test]
    fn an_account_whose_source_sets_no_limits_has_none_and_the_shared_plan_keeps_its_own() {
        let dir = crate::test_dir::TestDir::new("xpanel-import-no-limits");
        let store = store(&dir);
        let free = json!("unlimited");
        let plan = plan_of_fetched(
            &store,
            "bob",
            json!({
                "sourcePlan": null, "diskQuotaMb": free, "bandwidthMbMonth": free,
                "resources": { "memoryMb": free, "cpuPercent": free, "maxProcesses": free },
                "caps": { "phpWorkers": free, "databases": free },
            }),
        );
        let ours = crate::default_resource_limits();
        assert_eq!((plan.name.as_str(), &plan.resources), ("default", &ours));
        let account = store.get_account("bob").unwrap().unwrap();
        let own = xpanel_state::validate::effective_plan(&plan, &account);
        for limit in [
            own.resources.disk_mb,
            own.resources.bandwidth_mb_month,
            own.resources.memory_mb,
            own.resources.cpu_percent,
            own.resources.max_processes,
            own.caps.php_workers,
            own.caps.databases,
        ] {
            assert_eq!(limit, Limit::Unlimited);
        }
    }

    #[test]
    fn a_fetched_account_with_features_and_no_plan_does_not_get_those_of_a_plan_called_default() {
        let dir = crate::test_dir::TestDir::new("xpanel-import-own-features");
        let store = store(&dir);
        let cron = |on: bool| json!([{ "sourceName": "manage_crontab", "xpanelName": "cron-jobs", "enabled": on }]);
        let off = |plan: &xpanel_state::Plan| {
            let lists = store.list_feature_lists(None).unwrap();
            let list = lists.into_iter().find(|f| f.id == plan.feature_list_id);
            list.unwrap().disabled
        };
        let plan = plan_of_fetched(
            &store,
            "ann",
            json!({ "sourcePlan": "Default", "features": cron(false) }),
        );
        assert_eq!(off(&plan), ["cron-jobs"]);
        let plan = plan_of_fetched(
            &store,
            "bob",
            json!({ "sourcePlan": null, "features": cron(true) }),
        );
        assert_eq!((plan.name.as_str(), off(&plan).len()), ("bob", 0));
    }

    #[test]
    fn a_rehearsal_answers_each_account_the_import_would_refuse_and_leaves_nothing() {
        let dir = crate::test_dir::TestDir::new("xpanel-inplace-rehearsal");
        let request = |user: &str, domain: &str, uid: u64| {
            let mut read = read();
            read["plan"]["account"]["username"] = json!(user);
            read["plan"]["account"]["primaryDomain"] = json!(domain);
            read["plan"]["domains"][0]["name"] = json!(domain);
            read["plan"]["databases"] = json!([]);
            let body = json!({ "uid": uid, "home": format!("/home/{user}"), "read": read });
            json!({ "run": RUN, "user": user, "body": body })
        };
        let requests = [
            request("bob", "bob.example.test", UID),
            request("eve", "bob.example.test", UID + 1),
            request("ann", "ann.example.test", UID + 2),
        ];
        let refused = rehearse(&dir, &requests).unwrap();
        assert_eq!(refused.len(), 1, "{refused:?}");
        assert_eq!(refused[0]["user"], "eve");
        assert!(!refused[0]["message"].as_str().unwrap().is_empty());
        assert_eq!(std::fs::read_dir(&*dir).unwrap().count(), 0);
    }

    #[test]
    fn an_adopted_account_is_saved_with_its_uid_and_home_and_answered_once_in_state() {
        let dir = crate::test_dir::TestDir::new("xpanel-inplace-import");
        let store = store(&dir);
        // The accounts the run put in state before it: a server may hold any number of them.
        let earlier: Vec<Value> = (0..200)
            .map(|n| json!({ "id": Uuid::new_v4().to_string(), "origin": ORIGIN, "run": RUN, "targetUsername": format!("u{n}"), "state": "imported" }))
            .collect();
        write_all(&store, &earlier).unwrap();
        // Without `_mariadbNames`: the account's database is the one MariaDB holds already.
        let made = import(&store, "root", &request(body())).unwrap();
        let account = store.get_account("bob").unwrap().unwrap();
        assert_eq!((account.uid, account.gid), (UID as u32, UID as u32));
        assert_eq!(account.home, "/srv/home/bob");
        assert_eq!(made["account"]["id"], account.id.as_str());
        let rec = &made["cpanelImport"];
        assert_eq!(
            (
                rec["origin"].as_str(),
                rec["run"].as_str(),
                rec["state"].as_str()
            ),
            (Some(ORIGIN), Some(RUN), Some("importing"))
        );
        // Nothing of an archive: the files, mail and databases are where they lie.
        assert!(rec["sha256"].is_null() && rec["filename"].is_null());
        let mapping = rec["result"]["mapping"].as_array().unwrap();
        for (kind, subject) in [
            ("account", "bob"),
            ("domain", "bob.example.test"),
            ("database", "bob_wp"),
        ] {
            assert!(
                mapping
                    .iter()
                    .any(|m| m["kind"] == kind && m["subject"] == subject && m["account"] == "bob"),
                "{kind} {subject}: {mapping:?}"
            );
        }
        assert_eq!(store.list_databases(Some(&account.id)).unwrap().len(), 1);
        // The transfer workspace does not list the run's record.
        assert!(super::super::list(&store).unwrap().is_empty());

        // Again, while its host steps are not finished: the same account, nothing saved twice.
        super::super::stop(rec["id"].as_str().unwrap());
        let again = import(&store, "root", &request(body())).unwrap();
        assert_eq!(again["resumed"], true);
        assert_eq!(again["account"]["id"], account.id.as_str());
        assert_eq!(store.list_stored_accounts(None).unwrap().len(), 1);
        let id = again["cpanelImport"]["id"].as_str().unwrap().to_owned();
        super::super::complete(
            &store,
            &json!({ "id": id, "restore": {}, "leechApplied": 0, "mapping": [] }),
        )
        .unwrap();
        let done = import(&store, "root", &request(body())).unwrap();
        assert_eq!(done["cpanelImport"]["state"], "imported");
        assert!(done.get("account").is_none());
        assert_eq!(
            find(&store, RUN, "bob").unwrap().unwrap()["result"]["mapping"],
            rec["result"]["mapping"]
        );
    }

    #[test]
    fn an_adopted_account_is_refused_without_its_own_home_uid_or_plan() {
        let dir = crate::test_dir::TestDir::new("xpanel-inplace-refused");
        let store = store(&dir);
        let mut other = read();
        other["plan"]["account"]["username"] = json!("carol");
        for body in [
            json!({ "uid": UID, "home": "/srv/home/carol", "read": read() }),
            json!({ "uid": UID, "home": "/srv/home/../bob", "read": read() }),
            json!({ "uid": UID, "home": "/bob", "read": read() }),
            json!({ "uid": UID, "home": "srv/bob", "read": read() }),
            json!({ "uid": -1, "home": "/srv/home/bob", "read": read() }),
            json!({ "uid": 19_999, "home": "/srv/home/bob", "read": read() }),
            json!({ "uid": UID, "home": "/srv/home/bob", "read": other }),
            json!({ "uid": UID, "home": "/srv/home/bob", "read": read(), "more": 1 }),
        ] {
            assert!(
                import(&store, "root", &request(body.clone())).is_err(),
                "{body}"
            );
            assert!(store.get_account("bob").unwrap().is_none(), "{body}");
        }
        let mut bad = request(body());
        bad["run"] = json!("not-a-run");
        assert_eq!(
            import(&store, "root", &bad).unwrap_err().code,
            ErrorCode::NotFound
        );
    }

    #[test]
    fn forgetting_an_adopted_account_takes_only_it_out_of_state() {
        let dir = crate::test_dir::TestDir::new("xpanel-inplace-forget");
        let store = store(&dir);
        let names = json!({ "run": RUN, "user": "bob" });
        assert_eq!(forget(&store, &names).unwrap()["forgotten"], false);
        let made = import(&store, "root", &request(body())).unwrap();
        let id = made["cpanelImport"]["id"].as_str().unwrap().to_owned();
        // A run of this process still putting it into state keeps it.
        assert_eq!(
            forget(&store, &names).unwrap_err().code,
            ErrorCode::Conflict
        );
        super::super::stop(&id);
        let gone = forget(&store, &names).unwrap();
        assert_eq!(gone["forgotten"], true);
        assert_eq!(gone["accountId"], made["account"]["id"]);
        assert!(store.get_account("bob").unwrap().is_none());
        assert!(find(&store, RUN, "bob").unwrap().is_none());
        // Another run's account of the same name is not this run's to forget.
        assert_eq!(
            forget(
                &store,
                &json!({ "run": Uuid::new_v4().to_string(), "user": "bob" })
            )
            .unwrap()["forgotten"],
            false
        );
    }
}
