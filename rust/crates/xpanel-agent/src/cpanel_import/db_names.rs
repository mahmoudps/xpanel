//! Which MariaDB database and user names an import keeps as they were written.
//!
//! A site's own configuration names its database and its database user, so a name stays as the
//! source wrote it wherever this server has room for it. The rule is the state store's
//! (`keep_database`, `keep_database_user`); here it is answered ahead, for the review, so a name
//! with no room moves into the target's prefix with a notice instead of an import that fails.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};
use xpanel_os::validate as v;

use super::{Notice, ReadResult, clip};
use crate::error::xpanel_err;
use crate::executor::LinuxHostExecutor;
use crate::state_store::FileDesiredStateStore;

/// Whether `name` may stay as it is written: MariaDB can hold it, as a database or as a user
/// when `what` says so, and it is no name this server reserves.
pub(super) fn holds(what: &str, name: &str) -> bool {
    v::mariadb_name_keeps(name)
        && match what {
            "database-user" => v::assert_mariadb_user_name(name).is_ok(),
            _ => v::db_grant_pattern(name).is_ok(),
        }
}

/// `<target>_<rest>`, a name as the panel makes one, or why it is none. A rest that is too long, or
/// makes a name MariaDB uses itself, is cut, and a digest of the whole of it keeps two such names
/// apart.
pub(super) fn prefixed(
    what: &str,
    target: &str,
    rest: &str,
    max: usize,
) -> std::result::Result<String, String> {
    made(what, target, rest, max).or_else(|why| {
        let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
        let digest = crate::crypto_util::sha256_hex(rest.as_bytes());
        (1..rest.len())
            .rev()
            .filter(|_| rest.bytes().all(plain))
            .map(|at| format!("{}_{}", rest[..at].trim_end_matches('_'), &digest[..6]))
            .find_map(|cut| made(what, target, &cut, max).ok())
            .ok_or(why)
    })
}

fn made(what: &str, target: &str, rest: &str, max: usize) -> std::result::Result<String, String> {
    let name = v::assert_db_name_owned(target, &format!("{target}_{rest}"))
        .map_err(|e| clip(&e.message, 200))?;
    if name.len() > max {
        return Err(format!("it is longer than {max} characters"));
    }
    if what == "database-user" {
        v::assert_mariadb_user_name(&name).map_err(|e| clip(&e.message, 200))?;
        if !v::mariadb_name_keeps(&name) {
            return Err("MariaDB uses that name itself".to_owned());
        }
    }
    Ok(name)
}

/// The names this server has: its accounts, and every database and database user that the saved
/// state or MariaDB itself holds. Each is in lowercase: names here differ by more than capitals.
#[derive(Default)]
pub struct ServerNames {
    pub accounts: BTreeSet<String>,
    pub databases: BTreeSet<String>,
    pub users: BTreeSet<String>,
    /// False when MariaDB did not answer, so what it holds is not known.
    pub mariadb_read: bool,
    /// MariaDB's event scheduler is on, so an imported event fires.
    pub events_run: bool,
    /// The largest upload to a site, in MiB.
    pub upload_mb: u64,
    /// The character set and the SQL mode MariaDB gives a connection that names none, where it
    /// answered.
    pub database_defaults: Option<(String, String)>,
    /// The server's own addresses, and those the world reaches them at.
    pub addresses: BTreeSet<String>,
}

impl ServerNames {
    pub async fn read(store: &FileDesiredStateStore, executor: &LinuxHostExecutor) -> Result<Self> {
        let snap = store.read_snapshot()?;
        let mut out = Self {
            accounts: snap
                .accounts
                .into_iter()
                .map(|a| a.account.username)
                .collect(),
            databases: snap.databases.iter().map(|d| lower(&d.name)).collect(),
            users: snap.database_users.iter().map(|u| lower(&u.name)).collect(),
            mariadb_read: false,
            events_run: false,
            upload_mb: snap
                .server
                .and_then(|s| s.settings.web)
                .unwrap_or_default()
                .client_max_body_mb,
            database_defaults: crate::mariadb_ops::connection_defaults(executor).await.ok(),
            addresses: snap
                .ip_pool
                .into_iter()
                .flat_map(|ip| [Some(ip.address), ip.public_address])
                .flatten()
                .collect(),
        };
        let names = crate::mariadb_ops::names_held(executor).await;
        let scheduler = crate::mariadb_ops::event_scheduler_on(executor).await;
        if let (Ok((databases, users)), Ok(on)) = (names, scheduler) {
            out.mariadb_read = true;
            out.events_run = on;
            out.databases.extend(databases.iter().map(|n| lower(n)));
            out.users.extend(users.iter().map(|n| lower(n)));
        }
        Ok(out)
    }

    /// Why this server has no room for `name` of an account `target`, as a notice says it. A
    /// name the saved state or MariaDB holds has none whoever's prefix it carries: a schema
    /// left under the target's own prefix is not this archive's to fill.
    fn refuses(&self, target: &str, name: &str, held: &BTreeSet<String>) -> Option<String> {
        if held.contains(&lower(name)) {
            return Some("this server already has that name".to_owned());
        }
        let head = lower(name.split('_').next().unwrap_or_default());
        (head != target && self.accounts.contains(&head))
            .then(|| format!("names that start with {head} are that account's"))
    }
}

fn lower(name: &str) -> String {
    name.to_ascii_lowercase()
}

/// Takes a database that the sites of another account of the source use too out of the plan when
/// that account brought it already (`moved`): the server has it once, as the source had, and the
/// sites of this account go on using it there with the same database users. It counts as brought
/// when each of its database users is there too.
pub(super) fn leave_shared(read: &mut ReadResult, moved: &Value) {
    let plan = &mut read.plan;
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let mut notes = Vec::new();
    let mut left = false;
    for db in list(&plan["databases"]) {
        let uses = |user: &Value| {
            let mut grants = user["grants"].as_array().into_iter().flatten();
            grants.any(|g| g["database"] == db["name"])
        };
        let users: Vec<Value> = list(&plan["dbUsers"]).into_iter().filter(uses).collect();
        let there = |user: &Value, held: &Value| {
            let held = held["users"].as_array().into_iter().flatten();
            let mut same = held.filter(|h| h["sourceName"] == user["sourceName"]);
            same.next().cloned()
        };
        let Some(held) = list(moved).into_iter().find(|m| {
            m["sourceName"] == db["sourceName"]
                && (m["shared"] == true || db["shared"] == true)
                && users.iter().all(|u| there(u, m).is_some())
        }) else {
            continue;
        };
        left = true;
        let text = |v: &Value| clip(v.as_str().unwrap_or_default(), 80);
        let account = text(&held["account"]);
        let mut renamed = false;
        let mut name = |code: &str, v: &Value| {
            if v["name"] != v["sourceName"] {
                renamed = true;
                notes.push((code.to_owned(), format!(
                    "{} is {} here, in the account {account}, which brought it; use the new name in the site's configuration",
                    text(&v["sourceName"]),
                    text(&v["name"])
                )));
            }
        };
        name("database-renamed", &held);
        for user in &users {
            name(
                "database-user-renamed",
                &there(user, &held).unwrap_or_default(),
            );
        }
        if !renamed {
            notes.push(("database-shared".to_owned(), format!(
                "{} is in the account {account} here, which brought it; the sites of this account go on using it there with the same database user",
                text(&db["name"])
            )));
        }
        if let Some(all) = plan["databases"].as_array_mut() {
            all.retain(|d| d["name"] != db["name"]);
        }
        if let Some(all) = plan["dbUsers"].as_array_mut() {
            all.retain_mut(|user| {
                let Some(grants) = user["grants"].as_array_mut() else {
                    return true;
                };
                let before = grants.len();
                grants.retain(|g| g["database"] != db["name"]);
                before == grants.len() || !grants.is_empty()
            });
        }
    }
    // The other account's list opens the addresses its database users had.
    if left && list(&plan["dbUsers"]).is_empty() {
        plan["remoteDbHosts"] = json!([]);
        let opened = |n: &Value| n["code"] == "remote-mysql-hosts-imported";
        read.unmapped.retain(|n| !opened(n));
        if let Some(warnings) = plan["warnings"].as_array_mut() {
            warnings.retain(|n| !opened(n));
        }
    }
    for (code, message) in notes {
        read.note("review", &code, message);
    }
}

/// Moves each database and database user name of a read plan that this server has no room for
/// into the target's prefix, in place of the source account's when it carries that one, with the
/// notice that tells the reader to use the new name.
pub(super) fn settle(read: &mut ReadResult, server: &ServerNames) -> Result<()> {
    let target = read.plan["account"]["username"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let source = format!(
        "{}_",
        read.plan["sourceUsername"].as_str().unwrap_or_default()
    );
    let named = |list: &Value| list.as_array().is_some_and(|l| !l.is_empty());
    if !server.mariadb_read && (named(&read.plan["databases"]) || named(&read.plan["dbUsers"])) {
        return Err(xpanel_err(
            ErrorCode::ServiceUnavailable,
            "MariaDB did not answer, so the database names this archive keeps could not be checked",
        ));
    }
    let mut notes = Vec::new();
    // Old name of a moved database to its new one; `None` when it has no name here.
    let mut moved: BTreeMap<String, Option<String>> = BTreeMap::new();
    for (key, what, held, max) in [
        ("databases", "database", &server.databases, 64),
        (
            "dbUsers",
            "database-user",
            &server.users,
            xpanel_core::rules::DB_USER_MAX,
        ),
    ] {
        let Some(list) = read.plan[key].as_array_mut() else {
            continue;
        };
        // Every name the archive wrote, and the names settled so far: a moved name takes
        // neither, and of two names that differ only in capitals the second one moves.
        let written: BTreeSet<String> = list
            .iter()
            .filter_map(|x| x["name"].as_str().map(lower))
            .collect();
        let mut settled: BTreeSet<String> = BTreeSet::new();
        list.retain_mut(|item| {
            let name = item["name"].as_str().unwrap_or_default().to_owned();
            let why = server.refuses(&target, &name, held).or_else(|| {
                settled.contains(&lower(&name)).then(|| {
                    "another name of this archive differs from it only in capitals".to_owned()
                })
            });
            let Some(why) = why else {
                settled.insert(lower(&name));
                return true;
            };
            let mut place = |rest: &str| {
                let n = prefixed(what, &target, rest, max)?;
                let low = lower(&n);
                if held.contains(&low) || written.contains(&low) || !settled.insert(low) {
                    Err("this server already has that name too".to_owned())
                } else {
                    Ok(n)
                }
            };
            let new = match name.strip_prefix(&source).map(&mut place) {
                Some(Ok(n)) => Ok(n),
                _ => place(&name),
            };
            let (code, message) = match &new {
                Ok(n) => (
                    "renamed",
                    format!(
                        "{} is {} here, since {why}; use the new name in the site's configuration",
                        clip(&name, 80),
                        clip(n, 80)
                    ),
                ),
                Err(e) => (
                    "skipped",
                    format!("{} cannot be mapped to a valid name: {e}", clip(&name, 80)),
                ),
            };
            notes.push(json!({ "code": format!("{what}-{code}"), "message": message }));
            if what == "database" {
                moved.insert(name, new.clone().ok());
            }
            match new {
                Ok(n) => {
                    item["name"] = json!(n);
                    true
                }
                Err(_) => false,
            }
        });
    }
    // A grant follows its database to the new name, and goes with a database that has none.
    for user in read.plan["dbUsers"].as_array_mut().into_iter().flatten() {
        if let Some(grants) = user["grants"].as_array_mut() {
            grants.retain_mut(
                |g| match moved.get(g["database"].as_str().unwrap_or_default()) {
                    None => true,
                    Some(Some(new)) => {
                        g["database"] = json!(new);
                        true
                    }
                    Some(None) => false,
                },
            );
        }
    }
    for note in notes {
        let [code, message] = ["code", "message"].map(|k| note[k].as_str().unwrap_or_default());
        read.note("skipped", code, message);
    }
    scheduler_notice(read, server);
    Ok(())
}

/// Names the databases whose scheduled events would not fire here, and where to turn the event
/// scheduler on. The import never changes that server setting itself.
fn scheduler_notice(read: &mut ReadResult, server: &ServerNames) {
    let scheduled: Vec<&str> = read.plan["databases"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| d["events"] == true)
        .filter_map(|d| d["name"].as_str())
        .collect();
    if server.events_run || scheduled.is_empty() {
        return;
    }
    let names = clip(&scheduled.join(", "), 400);
    let text = format!(
        "{names}: their scheduled events are imported but do not run, since this server's event scheduler is off; to run them, add this on the Configuration file tab of Database servers and save the file:"
    );
    let lines = ["[mysqld]", "event_scheduler = ON"];
    read.note(
        "partial",
        "database-events-off",
        Notice::with(text, &lines, 100),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(accounts: &[&str], databases: &[&str], users: &[&str]) -> ServerNames {
        let set = |l: &[&str]| l.iter().map(|s| lower(s)).collect();
        ServerNames {
            accounts: set(accounts),
            databases: set(databases),
            users: set(users),
            mariadb_read: true,
            events_run: true,
            upload_mb: 128,
            database_defaults: None,
            ..ServerNames::default()
        }
    }

    fn read(databases: &[&str], users: &[(&str, &str)]) -> ReadResult {
        ReadResult {
            plan: json!({
                "account": { "username": "psrc1ftp" },
                "databases": databases.iter().map(|d| json!({ "sourceName": d, "name": d })).collect::<Vec<_>>(),
                "dbUsers": users.iter().map(|(u, d)| json!({
                    "sourceName": u, "name": u,
                    "grants": [{ "database": d, "privileges": ["SELECT"] }],
                })).collect::<Vec<_>>(),
                "warnings": [],
            }),
            unmapped: Vec::new(),
            certificates: Vec::new(),
            dkim: BTreeMap::new(),
            user_ini: Vec::new(),
        }
    }

    #[test]
    fn imported_events_name_where_to_turn_the_scheduler_on_while_it_is_off() {
        let mut r = read(&["psrc1_shop", "psrc1_logs"], &[]);
        r.plan["databases"][0]["events"] = json!(true);
        let mut off = server(&[], &[], &[]);
        off.events_run = false;
        settle(&mut r, &off).unwrap();
        assert_eq!(codes(&r), ["database-events-off"]);
        assert_eq!(
            r.plan["warnings"][0]["message"],
            "psrc1_shop: their scheduled events are imported but do not run, since this server's event scheduler is off; to run them, add this on the Configuration file tab of Database servers and save the file:"
        );
        for notice in [&r.plan["warnings"][0], &r.unmapped[0]] {
            assert_eq!(notice["snippet"], "[mysqld]\nevent_scheduler = ON");
        }
        assert_eq!(r.unmapped[0]["tag"], "partial");
        // With the scheduler on, or without events, there is nothing to say.
        let mut r = read(&["psrc1_shop"], &[]);
        r.plan["databases"][0]["events"] = json!(true);
        settle(&mut r, &server(&[], &[], &[])).unwrap();
        assert!(codes(&r).is_empty());
        let mut r = read(&["psrc1_shop"], &[]);
        settle(&mut r, &off).unwrap();
        assert!(codes(&r).is_empty());
    }

    fn codes(read: &ReadResult) -> Vec<&str> {
        read.plan["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|w| w["code"].as_str())
            .collect()
    }

    #[test]
    fn a_name_that_is_too_long_here_is_cut_and_stays_apart_from_its_neighbour() {
        // MariaDB grants on a name with each `_` escaped, which has to fit in 64 characters.
        let long = "a_database_with_a_very_long_name_of_sixty_characters_in_all1";
        assert!(!holds("database", &format!("{long}2")));
        let [one, two] = ["2", "3"]
            .map(|last| prefixed("database", "shop", &format!("{long}{last}"), 64).unwrap());
        assert!(one.starts_with("shop_a_database_with_a_very"), "{one}");
        assert!(holds("database", &one) && holds("database", &two));
        assert_ne!(one, two);
        // A name that fails for another reason is still refused.
        assert!(prefixed("database", "shop", "a b", 64).is_err());
    }

    #[test]
    fn a_shared_database_stays_with_the_account_that_brought_it() {
        let two_sites = || {
            let mut r = read(
                &["shop_live", "blog"],
                &[("shop_app", "shop_live"), ("both", "shop_live")],
            );
            r.plan["databases"][0]["shared"] = json!(true);
            r.plan["remoteDbHosts"] = json!(["192.0.2.7"]);
            let blog = json!({ "database": "blog", "privileges": ["SELECT"] });
            let grants = r.plan["dbUsers"][1]["grants"].as_array_mut().unwrap();
            grants.push(blog);
            r
        };
        let same = |name: &str| json!({ "sourceName": name, "name": name });
        let mut moved = json!([{ "sourceName": "shop_live", "name": "shop_live",
            "account": "alice", "users": [same("shop_app"), same("both")] }]);
        let mut r = two_sites();
        leave_shared(&mut r, &moved);
        assert_eq!(r.plan["databases"], json!([same("blog")]));
        // The user of the account's own database too stays, without a grant on the other one.
        assert_eq!(r.plan["dbUsers"][0]["sourceName"], "both");
        assert_eq!(r.plan["dbUsers"][0]["grants"][0]["database"], "blog");
        assert_eq!(r.plan["dbUsers"].as_array().map(Vec::len), Some(1));
        assert_eq!(r.plan["remoteDbHosts"], json!(["192.0.2.7"]));
        assert_eq!(codes(&r), ["database-shared"]);
        assert_eq!(
            r.plan["warnings"][0]["message"],
            "shop_live is in the account alice here, which brought it; the sites of this account go on using it there with the same database user"
        );
        // A name it does not keep there is named with the new one.
        moved[0]["name"] = json!("alice_shop_live");
        let mut r = two_sites();
        leave_shared(&mut r, &moved);
        assert_eq!(codes(&r), ["database-renamed"]);
        // Without the users its sites sign in with, or with no word that it is the same database,
        // it is one of its own.
        for other in ["users", "shared"] {
            let mut r = two_sites();
            let mut moved = moved.clone();
            if other == "users" {
                moved[0]["users"] = json!([same("shop_app")]);
            } else {
                r.plan["databases"][0] = same("shop_live");
            }
            leave_shared(&mut r, &moved);
            assert_eq!(r.plan["databases"].as_array().map(Vec::len), Some(2));
            assert!(codes(&r).is_empty());
        }
        // The word of either account is enough, and the last database takes the addresses along.
        let mut r = read(&["shop_live"], &[("shop_app", "shop_live")]);
        r.plan["remoteDbHosts"] = json!(["192.0.2.7"]);
        r.note("review", "remote-mysql-hosts-imported", "192.0.2.7");
        moved[0]["shared"] = json!(true);
        moved[0]["name"] = json!("shop_live");
        leave_shared(&mut r, &moved);
        assert_eq!(r.plan["dbUsers"], json!([]));
        assert_eq!(r.plan["remoteDbHosts"], json!([]));
        assert_eq!(codes(&r), ["database-shared"]);
        assert_eq!(r.unmapped.len(), 1);
    }

    #[test]
    fn a_name_the_server_has_room_for_stays_as_the_source_wrote_it() {
        let mut r = read(
            &["psrc1_shop", "wordpress"],
            &[("psrc1_shopuser", "psrc1_shop")],
        );
        settle(
            &mut r,
            &server(&["alice"], &["alice_wp", "mysql"], &["root"]),
        )
        .unwrap();
        assert_eq!(r.plan["databases"][0]["name"], "psrc1_shop");
        assert_eq!(r.plan["databases"][1]["name"], "wordpress");
        assert_eq!(r.plan["dbUsers"][0]["name"], "psrc1_shopuser");
        assert_eq!(r.plan["dbUsers"][0]["grants"][0]["database"], "psrc1_shop");
        assert!(codes(&r).is_empty() && r.unmapped.is_empty());
    }

    #[test]
    fn a_name_of_another_account_or_one_the_server_has_moves_into_the_prefix() {
        // `psrc1` is an account here, `wordpress` a database of another one, `app` a schema
        // made by hand, `shopuser` a MariaDB user nobody's state names.
        let mut r = read(
            &["psrc1_shop", "wordpress", "app", "free"],
            &[
                ("psrc1_shopuser", "psrc1_shop"),
                ("shopuser", "wordpress"),
                ("free", "free"),
            ],
        );
        let s = server(
            &["alice", "psrc1"],
            &["wordpress", "app", "mysql"],
            &["shopuser", "root"],
        );
        settle(&mut r, &s).unwrap();
        let names = |key: &str| -> Vec<String> {
            r.plan[key]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x["name"].as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(
            names("databases"),
            [
                "psrc1ftp_psrc1_shop",
                "psrc1ftp_wordpress",
                "psrc1ftp_app",
                "free"
            ]
        );
        assert_eq!(
            names("dbUsers"),
            ["psrc1ftp_psrc1_shopuser", "psrc1ftp_shopuser", "free"]
        );
        // The source name stays, so the restore still finds each dump.
        assert_eq!(r.plan["databases"][0]["sourceName"], "psrc1_shop");
        let grants: Vec<&str> = r.plan["dbUsers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|u| u["grants"][0]["database"].as_str().unwrap())
            .collect();
        assert_eq!(
            grants,
            ["psrc1ftp_psrc1_shop", "psrc1ftp_wordpress", "free"]
        );
        assert_eq!(
            codes(&r),
            [
                "database-renamed",
                "database-renamed",
                "database-renamed",
                "database-user-renamed",
                "database-user-renamed"
            ]
        );
        let first = r.plan["warnings"][0]["message"].as_str().unwrap();
        assert_eq!(
            first,
            "psrc1_shop is psrc1ftp_psrc1_shop here, since names that start with psrc1 are that \
             account's; use the new name in the site's configuration"
        );
        assert!(r.plan["warnings"][1]["message"].as_str().unwrap().contains(
            "wordpress is psrc1ftp_wordpress here, since this server already has that name;"
        ));
        assert_eq!(r.unmapped.len(), 5);
    }

    #[test]
    fn a_name_of_the_old_account_moves_only_when_that_account_is_here_and_says_so() {
        let archive = || {
            let mut r = read(&["pwp1_wp"], &[("pwp1_wpuser", "pwp1_wp")]);
            r.plan["sourceUsername"] = json!("pwp1");
            r.plan["account"]["username"] = json!("wp1");
            r
        };
        let mut free = archive();
        settle(&mut free, &server(&["alice"], &[], &[])).unwrap();
        assert_eq!(free.plan["databases"][0]["name"], "pwp1_wp");
        assert_eq!(free.plan["dbUsers"][0]["name"], "pwp1_wpuser");
        assert!(codes(&free).is_empty());

        // The new account's name takes the place of the old one, not a place before it.
        let mut taken = archive();
        settle(&mut taken, &server(&["pwp1"], &[], &[])).unwrap();
        assert_eq!(taken.plan["databases"][0]["name"], "wp1_wp");
        assert_eq!(taken.plan["dbUsers"][0]["name"], "wp1_wpuser");
        assert_eq!(taken.plan["dbUsers"][0]["grants"][0]["database"], "wp1_wp");
        assert_eq!(codes(&taken), ["database-renamed", "database-user-renamed"]);
        assert_eq!(
            taken.plan["warnings"][0]["message"],
            "pwp1_wp is wp1_wp here, since names that start with pwp1 are that account's; use the \
             new name in the site's configuration"
        );

        // With that name taken too, the whole old name follows the new account's.
        let mut both = archive();
        settle(&mut both, &server(&["pwp1"], &["wp1_wp"], &[])).unwrap();
        assert_eq!(both.plan["databases"][0]["name"], "wp1_pwp1_wp");
    }

    #[test]
    fn a_name_with_no_room_under_the_prefix_either_is_left_out_with_its_grants() {
        // A name that is not plain is not cut either.
        let long = format!("{}-d", "d".repeat(58));
        let mut r = read(&[&long, "shop"], &[("u1", &long), ("u2", "shop")]);
        let s = server(&[], &[&long, "shop", "psrc1ftp_shop"], &[]);
        settle(&mut r, &s).unwrap();
        assert!(r.plan["databases"].as_array().unwrap().is_empty());
        for user in r.plan["dbUsers"].as_array().unwrap() {
            assert!(user["grants"].as_array().unwrap().is_empty());
        }
        assert_eq!(codes(&r), ["database-skipped", "database-skipped"]);
    }

    #[test]
    fn every_name_is_asked_of_the_server_and_an_unread_mariadb_settles_none() {
        // A schema left under the target's own prefix is not this archive's to fill: the
        // archive's database of that name moves, as any other taken name does.
        let mut own = read(
            &["psrc1ftp_wp", "psrc1ftp_new"],
            &[("psrc1ftp_wp", "psrc1ftp_wp")],
        );
        let s = server(&[], &["psrc1ftp_wp"], &["psrc1ftp_wp"]);
        settle(&mut own, &s).unwrap();
        assert_eq!(own.plan["databases"][0]["name"], "psrc1ftp_psrc1ftp_wp");
        assert_eq!(own.plan["databases"][1]["name"], "psrc1ftp_new");
        assert_eq!(own.plan["dbUsers"][0]["name"], "psrc1ftp_psrc1ftp_wp");
        assert_eq!(
            own.plan["dbUsers"][0]["grants"][0]["database"],
            "psrc1ftp_psrc1ftp_wp"
        );
        assert_eq!(codes(&own), ["database-renamed", "database-user-renamed"]);

        let unread = ServerNames::default();
        for mut plan in [read(&["wordpress"], &[]), read(&["psrc1ftp_wp"], &[])] {
            let err = settle(&mut plan, &unread).unwrap_err();
            assert_eq!(err.code, ErrorCode::ServiceUnavailable);
        }
        settle(&mut read(&[], &[]), &unread).unwrap();
    }

    #[test]
    fn names_that_differ_only_in_capitals_are_one_name() {
        // `bob` is an account here and holds `bob_shop`; MariaDB holds `Legacy` by hand.
        let mut r = read(&["Bob_Shop", "LEGACY", "Wp", "wp"], &[("BOB_app", "Wp")]);
        let s = server(&["bob"], &["bob_shop", "Legacy"], &[]);
        settle(&mut r, &s).unwrap();
        let names: Vec<&str> = r.plan["databases"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            ["psrc1ftp_Bob_Shop", "psrc1ftp_LEGACY", "Wp", "psrc1ftp_wp"]
        );
        assert_eq!(r.plan["dbUsers"][0]["name"], "psrc1ftp_BOB_app");
        assert_eq!(r.plan["dbUsers"][0]["grants"][0]["database"], "Wp");
        assert!(
            r.plan["warnings"][2]["message"]
                .as_str()
                .unwrap()
                .contains("another name of this archive differs from it only in capitals")
        );
    }

    #[test]
    fn a_kept_name_is_one_mariadb_can_hold_as_written() {
        for name in [
            "wordpress",
            "psrc1_shop",
            "WP_Main",
            "9lives",
            "my-shop",
            "Stock-Cap.v2",
        ] {
            assert!(
                holds("database", name) && holds("database-user", name),
                "{name}"
            );
        }
        for name in ["", "_x", ".x", "a..b", "a.", "a/b", "mysql", "SYS"] {
            assert!(!holds("database", name), "{name}");
        }
        // A default MariaDB opens `test` and `test_...` to everyone, and no account may take
        // the head of the others.
        for name in ["test", "Test_Shop", "xpanel_data", "root_db", "admin"] {
            assert!(
                !holds("database", name) && !holds("database-user", name),
                "{name}"
            );
        }
        for name in [
            "root",
            "PUBLIC",
            "event_scheduler",
            "mariadb.sys",
            "shop.definer",
            &"u".repeat(33),
        ] {
            assert!(!holds("database-user", name), "{name}");
        }
        assert_eq!(
            prefixed("database", "alice", "mysql", 64).unwrap(),
            "alice_mysql"
        );
        // MariaDB's own `event_scheduler` is no name for a user here, so it is cut too.
        let user = prefixed("database-user", "event", "scheduler", 32).unwrap();
        assert!(user.starts_with("event_schedule_"), "{user}");
        assert!(prefixed("database", "alice", "a.b", 64).is_err());
    }
}
