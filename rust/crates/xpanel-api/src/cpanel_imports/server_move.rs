//! Moving the accounts of a source server: what each of them is here already, and how the queue
//! imports one as soon as it was read. The queue runs in the panel, so it goes on when the page or
//! the command that started it is gone.

use super::*;
use xpanel_state::StoredAccount;

type Result<T> = xpanel_core::Result<T>;

/// A source that is away or a full disk fails every account that is left.
pub(super) const FAILURES_IN_A_ROW: usize = 3;
pub(super) const NOT_STARTED: &str = msgid(
    "not started: three accounts before it failed in a row; move it again once their cause is gone",
);

/// How the accounts are imported once they were read; `None` when they wait for a review.
pub(super) fn import_with(body: &Value) -> Result<Option<Value>> {
    let Some(with) = body.get("importWith") else {
        return Ok(None);
    };
    only_keys(
        with,
        &["planId", "planFromSource", "importMailRouting", "cleanup"],
    )?;
    let mut out = match chosen_plan(with)? {
        Some(plan) => json!({ "planId": plan }),
        None => json!({ "planFromSource": true }),
    };
    out["importMailRouting"] = match &with["importMailRouting"] {
        Value::Null => json!(true),
        choice @ Value::Bool(_) => choice.clone(),
        _ => return Err(invalid("importMailRouting is true or false")),
    };
    out["cleanup"] = match &with["cleanup"] {
        Value::Null => json!("all"),
        choice if *choice == "all" || *choice == "none" => choice.clone(),
        _ => return Err(invalid("cleanup is all or none")),
    };
    Ok(Some(out))
}

/// The request that imports the read record `rec` as its `importWith` says.
pub(super) fn import_request(rec: &Value) -> Value {
    let mut body = rec["importWith"].clone();
    body["action"] = json!("import");
    body["expectedRevision"] = json!(revision(rec));
    if body["cleanup"] == "none" {
        body["cleanup"] = json!([]);
    }
    // The choice is refused for a backup that holds no mail routing.
    if list_ref(&rec["plan"]["mail"]).next().is_none() {
        body["importMailRouting"] = json!(false);
    }
    json!({ "id": rec["id"], "body": body })
}

/// Whether `rec` was fetched over SSH from the account `user` of the source at `endpoint`.
fn is_of(rec: &Value, endpoint: &Value, user: &Value) -> bool {
    let ssh = &rec["ssh"];
    ssh["host"] == endpoint["host"] && ssh["port"] == endpoint["port"] && ssh["cpanelUser"] == *user
}

/// An imported account stays one while it is synced.
pub(super) fn is_done(rec: &Value) -> bool {
    rec["state"] == "imported" || rec["state"] == "syncing"
}

/// The records of other accounts of the source that `rec` was fetched from, each with whether it
/// stands before `rec`.
fn others_of_source<'a>(
    imports: &'a [Value],
    rec: &'a Value,
) -> impl Iterator<Item = (&'a Value, bool)> {
    let ssh = &rec["ssh"];
    let mut before = true;
    imports.iter().filter_map(move |r| {
        before &= r["id"] != rec["id"];
        let other = ssh.is_object()
            && r["ssh"]["cpanelUser"] != ssh["cpanelUser"]
            && is_of(r, ssh, &r["ssh"]["cpanelUser"]);
        other.then_some((r, before))
    })
}

/// The databases that accounts moved from the source of `rec` brought and still have, with their
/// database users: what an account whose sites use one of them too leaves there.
pub(super) fn moved_databases(store: &StateStore, rec: &Value) -> Result<Vec<Value>> {
    let imports = read_all(store)?;
    let accounts = store.list_stored_accounts(None)?;
    let mut out = Vec::new();
    for (other, _) in others_of_source(&imports, rec).filter(|(r, _)| is_done(r)) {
        let Some(account) = created(other, &accounts) else {
            continue;
        };
        let databases = store.list_databases(Some(&account.id))?;
        let users = store.list_stored_database_users(Some(&account.id))?;
        for db in list_ref(&other["plan"]["databases"]) {
            let here = |d: &xpanel_state::Database| db["name"] == d.name.as_str();
            if !databases.iter().any(|d| here(d) && d.trashed_at.is_none()) {
                continue;
            }
            let held: Vec<Value> = list_ref(&other["plan"]["dbUsers"])
                .filter(|u| list_ref(&u["grants"]).any(|g| g["database"] == db["name"]))
                .filter(|u| users.iter().any(|h| u["name"] == h.name.as_str()))
                .map(|u| json!({ "sourceName": u["sourceName"], "name": u["name"] }))
                .collect();
            out.push(json!({
                "sourceName": db["sourceName"], "name": db["name"], "shared": db["shared"] == true,
                "account": account.username, "users": held,
            }));
        }
    }
    Ok(out)
}

/// Where another account of the source stands that has a database of `rec` too.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Holder {
    /// It is being imported, or comes first: whether it brings the database is not settled.
    AtWork,
    /// It is here and brought it.
    Here,
}

pub(super) fn shared_with(store: &StateStore, rec: &Value) -> Result<Option<Holder>> {
    let shares = |other: &Value| {
        list_ref(&rec["plan"]["databases"]).any(|d| {
            list_ref(&other["plan"]["databases"]).any(|o| {
                d["sourceName"] == o["sourceName"] && (d["shared"] == true || o["shared"] == true)
            })
        })
    };
    let imports = read_all(store)?;
    let accounts = store.list_stored_accounts(None)?;
    let mut holder = None;
    for (other, before) in others_of_source(&imports, rec).filter(|(r, _)| shares(r)) {
        let first = before && other["state"] == "review" && other["importWith"].is_object();
        if is_running(other) && (first || other["state"] == "importing") {
            return Ok(Some(Holder::AtWork));
        }
        if is_done(other) && created(other, &accounts).is_some() {
            holder = Some(Holder::Here);
        }
    }
    Ok(holder)
}

fn is_running(rec: &Value) -> bool {
    rec["id"].as_str().is_some_and(running)
}

/// The record that came furthest with the account, the newest of equals.
fn furthest<'a>(
    imports: &'a [Value],
    accounts: &[StoredAccount],
    endpoint: &Value,
    user: &Value,
) -> Option<&'a Value> {
    imports
        .iter()
        .filter(|rec| is_of(rec, endpoint, user))
        .max_by_key(|rec| {
            if is_done(rec) && created(rec, accounts).is_some() {
                3
            } else if is_running(rec) {
                2
            } else {
                u8::from(is_ready(rec))
            }
        })
}

/// The account the import made, unless it is gone or in the trash.
pub(super) fn created<'a>(rec: &Value, accounts: &'a [StoredAccount]) -> Option<&'a StoredAccount> {
    accounts
        .iter()
        .find(|a| rec["createdAccountId"] == a.id.as_str() && a.trash.is_none())
}

fn standing(
    imports: &[Value],
    accounts: &[StoredAccount],
    endpoint: &Value,
    user: &Value,
    target: Option<&str>,
) -> Value {
    let rec = furthest(imports, accounts, endpoint, user);
    let said = |state: &str, reason: Value| {
        let id = rec.map_or(Value::Null, |r| r["id"].clone());
        json!({ "state": state, "reason": reason, "importId": id })
    };
    if let Some(rec) = rec {
        if is_done(rec) && created(rec, accounts).is_some() {
            return said("moved", Value::Null);
        }
        if is_running(rec) {
            return said("moving", Value::Null);
        }
    }
    let name = target
        .or_else(|| rec?["targetUsername"].as_str())
        .or(user.as_str())
        .unwrap_or_default();
    if let Err(refused) = xpanel_os::validate::validate_username(name) {
        return said("taken", json!(refused.message));
    }
    if let Some(holder) = accounts.iter().find(|a| a.username == name) {
        // An import that was cut short leaves the account it created for a review.
        let cut_short = rec
            .filter(|r| r["createdAccountId"] == holder.id.as_str())
            .and_then(|r| r["error"].as_str());
        return said(
            "taken",
            json!(if holder.trash.is_some() {
                format!(
                    "an account named {name} is in the trash here; restore it or remove it for good first"
                )
            } else if let Some(why) = cut_short {
                why.to_owned()
            } else {
                format!(
                    "an account named {name} is here, and no import from this source made it; give this one another name"
                )
            }),
        );
    }
    match rec {
        None => Value::Null,
        Some(rec) if is_done(rec) => said(
            "removed",
            json!(msgid(
                "it was imported from this source before, and its account here is gone"
            )),
        ),
        Some(rec) if rec["state"] == "review" => said("fetched", Value::Null),
        Some(rec) => said("failed", rec["error"].clone()),
    }
}

/// Says of each account in the `inventory` of the source at `endpoint` what it is here already.
/// `target` is the name the only chosen account gets here.
pub(crate) fn add_standings(
    store: &StateStore,
    endpoint: &Value,
    target: Option<&str>,
    inventory: &mut Value,
) -> Result<()> {
    // The list also ends the records that a restart of the panel left at work.
    list(store)?;
    let imports = read_all(store)?;
    let accounts = store.list_stored_accounts(None)?;
    for row in inventory["accounts"].as_array_mut().into_iter().flatten() {
        row["standing"] = standing(&imports, &accounts, endpoint, &row["user"], target);
    }
    Ok(())
}

/// Puts the account of `source` into the queue again from the archive an earlier fetch left;
/// `None` when there is none.
pub(super) fn requeue(
    imports: &mut [Value],
    source: &Value,
    with: &Value,
    queue: &Value,
    now: &str,
) -> Result<Option<Value>> {
    let user = &source["cpanelUser"];
    if imports
        .iter()
        .any(|r| is_of(r, source, user) && is_running(r))
    {
        return Err(unchanged(ErrorCode::Conflict, source_plan::PLAN_CHANGED));
    }
    let ready = |r: &&mut Value| is_of(r, source, user) && is_ready(r);
    Ok(imports.iter_mut().rev().find(ready).map(|rec| {
        rec["state"] = json!("queued");
        rec["error"] = Value::Null;
        rec["importWith"] = with.clone();
        rec["queue"] = queue.clone();
        rec["seconds"] = Value::Null;
        rec["updatedAt"] = json!(now);
        rec.clone()
    }))
}

/// Removes the records of earlier tries that failed before the account was read, and gives their
/// jobs: the new record goes on with their log.
pub(super) fn clear_failed(
    store: &StateStore,
    imports: &mut Vec<Value>,
    source: &Value,
) -> Result<Vec<Value>> {
    let failed = |r: &Value| {
        is_of(r, source, &source["cpanelUser"]) && r["state"] == "failed" && !is_ready(r)
    };
    let mut jobs = Vec::new();
    for rec in imports.iter().filter(|r| failed(r)) {
        remove_archive(store, rec["id"].as_str().unwrap_or_default())?;
        jobs.extend(list_ref(&rec["jobIds"]).cloned());
    }
    imports.retain(|r| !failed(r));
    Ok(jobs)
}

/// `transfers.cpanel_imports.stop`: takes the accounts of a source that did not start yet out of
/// the queue. Those at work end; one fetched before waits for its import again.
pub(crate) fn stop_queue(store: &StateStore, params: &Value) -> Result<Value> {
    only_keys(params, &["host", "port"])?;
    let (host, port) = source_plan::address(params)?;
    let _guard = DOC_LOCK.lock().map_err(|_| {
        XpanelError::new(ErrorCode::ServiceUnavailable, "the import records are busy")
    })?;
    let mut imports = read_all(store)?;
    let mut stopped = Vec::new();
    for rec in imports.iter_mut().filter(|r| {
        r["state"] == "queued" && r["ssh"]["host"] == host.as_str() && r["ssh"]["port"] == port
    }) {
        stopped.push(rec["id"].as_str().unwrap_or_default().to_owned());
        if rec["plan"].is_object() {
            rec["state"] = json!("review");
        }
    }
    imports.retain(|r| r["state"] != "queued" || !stopped.iter().any(|id| r["id"] == *id));
    write_all(store, &imports)?;
    for id in &stopped {
        set_running(id, false);
    }
    Ok(json!({ "stopped": stopped.len() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_account_is_what_its_furthest_record_and_the_accounts_here_say() {
        let dir = crate::test_dir::TestDir::new("xpanel-server-move");
        let store = StateStore::new(xpanel_state::StateStoreConfig {
            root: dir.to_path_buf(),
            state_gid: None,
        });
        let endpoint = json!({ "host": "old.test", "port": 22 });
        let rec = |id: &str, user: &str, state: &str, more: Value| {
            let mut rec = json!({ "id": id, "state": state, "error": null, "createdAccountId": null,
                "ssh": { "host": "old.test", "port": 22, "cpanelUser": user } });
            for (k, v) in more.as_object().unwrap() {
                rec[k] = v.clone();
            }
            rec
        };
        let elsewhere = json!({ "ssh": { "host": "old.test", "port": 2222, "cpanelUser": "new" } });
        let imports = vec![
            rec("a", "gone", "imported", json!({ "createdAccountId": "x" })),
            rec("b", "read", "failed", json!({ "error": "no room" })),
            rec("c", "read", "review", json!({ "plan": {} })),
            rec(
                "d",
                "tried",
                "failed",
                json!({ "error": "no room", "plan": {} }),
            ),
            rec("e", "tried", "failed", json!({ "error": "no answer" })),
            rec("f", "new", "imported", elsewhere),
        ];
        write_all(&store, &imports).unwrap();
        let users = ["gone", "read", "tried", "new", "admin"];
        let mut inventory = json!({ "accounts": users.map(|u| json!({ "user": u })) });
        add_standings(&store, &endpoint, None, &mut inventory).unwrap();
        let said: Vec<_> = list_ref(&inventory["accounts"])
            .map(|r| {
                let s = &r["standing"];
                (s["state"].as_str(), s["importId"].as_str())
            })
            .collect();
        assert_eq!(
            said,
            [
                (Some("removed"), Some("a")),
                (Some("fetched"), Some("c")),
                (Some("failed"), Some("d")),
                (None, None),
                (Some("taken"), None),
            ]
        );
        assert_eq!(inventory["accounts"][2]["standing"]["reason"], "no room");
        let records = list(&store).unwrap();
        let gone = records.iter().find(|r| r["id"] == "a").unwrap();
        assert_eq!(gone["createdAccountId"], Value::Null);
        assert_eq!(read_all(&store).unwrap()[0]["createdAccountId"], "x");
    }

    #[test]
    fn an_account_waits_for_the_one_that_brings_its_shared_database() {
        let dir = crate::test_dir::TestDir::new("xpanel-shared-database");
        let store = StateStore::from_root(&*dir);
        let rec = |id: &str, state: &str, database: &str, shared: bool| {
            json!({ "id": id, "state": state, "importWith": {},
                "ssh": { "host": "old.test", "port": 22, "cpanelUser": id },
                "plan": { "databases": [{ "sourceName": database, "name": database, "shared": shared }] } })
        };
        let first = "shared-database-first";
        let stands = |state: &str, database: &str, shared: bool, at_work: bool| {
            let second = rec("second", "review", "shop", true);
            let imports = [rec(first, state, database, shared), second.clone()];
            write_all(&store, &imports).unwrap();
            set_running(first, at_work);
            let holder = shared_with(&store, &second).unwrap();
            // The one that comes first never waits for the other, which waits for it.
            set_running("second", true);
            assert_eq!(shared_with(&store, &imports[0]).unwrap(), None);
            set_running("second", false);
            set_running(first, false);
            holder
        };
        for state in ["review", "importing"] {
            let holder = stands(state, "shop", true, true);
            assert_eq!(holder, Some(Holder::AtWork), "{state}");
        }
        // The word of one of them is enough that it is the same database.
        assert_eq!(
            stands("importing", "shop", false, true),
            Some(Holder::AtWork)
        );
        // One that ended without an account brought nothing, and another name is another database.
        assert_eq!(stands("failed", "shop", true, false), None);
        assert_eq!(stands("imported", "shop", true, false), None);
        assert_eq!(stands("importing", "blog", true, true), None);
    }

    #[test]
    fn a_move_imports_an_archive_that_is_here_and_leaves_out_what_a_backup_does_not_hold() {
        let source = json!({ "host": "old.test", "port": 22, "cpanelUser": "bob" });
        let with = import_with(&json!({ "importWith": { "planId": "gold", "cleanup": "none" } }))
            .unwrap()
            .unwrap();
        let mut imports = vec![
            json!({ "id": "a", "state": "failed", "ssh": source, "error": "x",
            "plan": { "mail": [] }, "jobIds": ["1"] }),
        ];
        let queued = requeue(&mut imports, &source, &with, &json!("q"), "now")
            .unwrap()
            .unwrap();
        assert_eq!(imports[0], queued);
        assert_eq!(
            (&queued["state"], &queued["error"]),
            (&json!("queued"), &Value::Null)
        );
        let mut request = import_request(&queued)["body"].take();
        request.as_object_mut().unwrap().remove("expectedRevision");
        assert_eq!(
            request,
            json!({ "action": "import", "planId": "gold", "importMailRouting": false, "cleanup": [] })
        );
    }
}
