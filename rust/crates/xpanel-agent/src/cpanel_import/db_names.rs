//! Which MariaDB database and user names an import keeps as they were written.
//!
//! A site's own configuration names its database and its database user, so a name stays as the
//! source wrote it wherever this server has room for it. The rule is the state store's
//! (`keep_database`, `keep_database_user`); here it is answered ahead, for the review, so a name
//! with no room becomes `<target>_<name>` with a notice instead of an import that fails.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};
use xpanel_os::validate as v;

use super::{ReadResult, clip};
use crate::error::xpanel_err;
use crate::executor::LinuxHostExecutor;
use crate::state_store::FileDesiredStateStore;

/// Whether MariaDB can hold `name` as it is written: a database, or a user when `what` says so.
pub(super) fn holds(what: &str, name: &str) -> bool {
    match what {
        "database-user" => v::assert_mariadb_user_name(name).is_ok(),
        _ => v::db_grant_pattern(name).is_ok(),
    }
}

/// `<target>_<rest>`, a name as the panel makes one, or why it is none.
pub(super) fn prefixed(
    what: &str,
    target: &str,
    rest: &str,
    max: usize,
) -> std::result::Result<String, String> {
    let name = v::assert_db_name_owned(target, &format!("{target}_{rest}"))
        .map_err(|e| clip(&e.message, 200))?;
    if name.len() > max {
        return Err(format!("it is longer than {max} characters"));
    }
    if what == "database-user" {
        v::assert_mariadb_user_name(&name).map_err(|e| clip(&e.message, 200))?;
    }
    Ok(name)
}

/// The names this server has: its accounts, and every database and database user that the saved
/// state or MariaDB itself holds.
#[derive(Default)]
pub struct ServerNames {
    pub accounts: BTreeSet<String>,
    pub databases: BTreeSet<String>,
    pub users: BTreeSet<String>,
    /// False when MariaDB did not answer, so what it holds is not known.
    pub mariadb_read: bool,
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
            databases: snap.databases.into_iter().map(|d| d.name).collect(),
            users: snap.database_users.into_iter().map(|u| u.name).collect(),
            mariadb_read: false,
        };
        if let Ok((databases, users)) = crate::mariadb_ops::names_held(executor).await {
            out.mariadb_read = true;
            out.databases.extend(databases);
            out.users.extend(users);
        }
        Ok(out)
    }

    /// Why this server has no room for the kept `name` of an account `target`, as a notice says
    /// it. The account's own `<target>_` names are the panel's and are not asked here.
    fn refuses(&self, target: &str, name: &str, held: &BTreeSet<String>) -> Option<String> {
        if name.starts_with(&format!("{target}_")) {
            return None;
        }
        let head = name.split('_').next().unwrap_or_default();
        if head != target && self.accounts.contains(head) {
            return Some(format!("names that start with {head} are that account's"));
        }
        held.contains(name)
            .then(|| "this server already has that name".to_owned())
    }
}

/// Moves each kept database and database user name of a read plan that this server has no room
/// for into the target's prefix, with the notice that tells the reader to use the new name.
pub(super) fn settle(read: &mut ReadResult, server: &ServerNames) -> Result<()> {
    let target = read.plan["account"]["username"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let kept = |list: &Value| {
        list.as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x["name"].as_str())
            .any(|n| !n.starts_with(&format!("{target}_")))
    };
    if !server.mariadb_read && (kept(&read.plan["databases"]) || kept(&read.plan["dbUsers"])) {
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
        let mut taken: BTreeSet<String> = list
            .iter()
            .filter_map(|x| x["name"].as_str().map(str::to_owned))
            .collect();
        list.retain_mut(|item| {
            let name = item["name"].as_str().unwrap_or_default().to_owned();
            let Some(why) = server.refuses(&target, &name, held) else {
                return true;
            };
            let new = prefixed(what, &target, &name, max).and_then(|n| {
                if held.contains(&n) || !taken.insert(n.clone()) {
                    Err("this server already has that name too".to_owned())
                } else {
                    Ok(n)
                }
            });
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
        read.unmapped
            .push(json!({ "tag": "skipped", "code": note["code"], "message": note["message"] }));
        if let Some(warnings) = read.plan["warnings"].as_array_mut() {
            warnings.push(note);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(accounts: &[&str], databases: &[&str], users: &[&str]) -> ServerNames {
        let set = |l: &[&str]| l.iter().map(|s| (*s).to_owned()).collect();
        ServerNames {
            accounts: set(accounts),
            databases: set(databases),
            users: set(users),
            mariadb_read: true,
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
        }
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
    fn a_name_with_no_room_under_the_prefix_either_is_left_out_with_its_grants() {
        let long = "d".repeat(60);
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
    fn the_target_s_own_prefix_is_the_panel_s_and_an_unread_mariadb_keeps_no_name() {
        // `<target>_x` is a name the panel makes for this account: it is not asked.
        let mut own = read(&["psrc1ftp_wp"], &[("psrc1ftp_wp", "psrc1ftp_wp")]);
        let unread = ServerNames::default();
        settle(&mut own, &unread).unwrap();
        assert!(codes(&own).is_empty());
        let mut kept = read(&["wordpress"], &[]);
        let err = settle(&mut kept, &unread).unwrap_err();
        assert_eq!(err.code, ErrorCode::ServiceUnavailable);
    }

    #[test]
    fn a_kept_name_is_one_mariadb_can_hold_as_written() {
        for name in ["wordpress", "psrc1_shop", "WP_Main", "9lives"] {
            assert!(
                holds("database", name) && holds("database-user", name),
                "{name}"
            );
        }
        for name in ["", "_x", "shop-db", "a.b", "mysql", "SYS"] {
            assert!(!holds("database", name), "{name}");
        }
        for name in ["root", "PUBLIC", "event_scheduler", &"u".repeat(33)] {
            assert!(!holds("database-user", name), "{name}");
        }
        assert_eq!(
            prefixed("database", "alice", "mysql", 64).unwrap(),
            "alice_mysql"
        );
        assert!(prefixed("database", "alice", &"d".repeat(60), 64).is_err());
        assert!(prefixed("database-user", "event", "scheduler", 32).is_err());
        assert!(prefixed("database", "alice", "a.b", 64).is_err());
    }
}
