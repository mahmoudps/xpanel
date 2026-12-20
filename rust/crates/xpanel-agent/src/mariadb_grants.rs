//! Exact MariaDB privileges for panel-managed database users.
//!
//! `GRANT` only ever adds rights, so the desired grants are compared with what `SHOW GRANTS`
//! reports and the difference is revoked or granted. Narrowing a user's privileges, removing a
//! grant and trashing a database all take effect on the server this way.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use xpanel_os::db::{MARIADB_PRIVILEGES, normalize_privileges, quote_ident, quote_string};
use xpanel_os::validate::db_grant_pattern;

use crate::ports::{AccountRecord, DatabaseRecord, DatabaseUserRecord};

/// The privileges one user at one host should hold, keyed by database grant pattern
/// (the database name with `_` escaped, as MariaDB reports it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserGrants {
    pub user: String,
    pub host: String,
    pub grants: BTreeMap<String, Vec<String>>,
}

/// What a saved user of `acc` should hold, for each host it signs in from: this server and the
/// account's remote-access entries. `dbs` are the account's MariaDB databases by id.
pub fn desired(
    acc: &AccountRecord,
    user: &DatabaseUserRecord,
    dbs: &BTreeMap<&str, &DatabaseRecord>,
    quota_locks: &BTreeSet<String>,
) -> Vec<UserGrants> {
    let mut hosts = vec!["localhost".to_owned()];
    for r in acc.extra.database_remote_access.iter().flatten() {
        if let Some(h) = mariadb_host(r.host.trim())
            && !hosts.contains(&h)
        {
            hosts.push(h);
        }
    }
    let mut grants = BTreeMap::new();
    for grant in &user.grants {
        // Retain every desired grant, but converge to no effective grants on any host until the
        // account itself is restored.
        if acc.extra.trash.is_none()
            && let Some(db) = dbs.get(grant.database_id.as_str())
            && db.trashed_at.is_none()
            && let Ok(pattern) = db_grant_pattern(&db.name)
            && let Ok(privs) = normalize_privileges(
                (!grant.privileges.is_empty()).then_some(grant.privileges.as_slice()),
            )
        {
            let privs: Vec<String> = privs.iter().map(|p| (*p).to_string()).collect();
            // A database over its size limit keeps only the rights to read and shrink it.
            let privs = if quota_locks.contains(&db.name) {
                crate::db_quota::kept_privileges(privs)
            } else {
                privs
            };
            if !privs.is_empty() {
                grants.insert(pattern, privs);
            }
        }
    }
    hosts
        .into_iter()
        .map(|host| UserGrants {
            user: user.name.clone(),
            host,
            grants: grants.clone(),
        })
        .collect()
}

#[derive(Debug, Default, PartialEq, Eq)]
struct HeldGrants {
    global: bool,
    databases: BTreeMap<String, (BTreeSet<String>, bool)>,
}

fn privilege_set(list: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for raw in list.split(',') {
        let p = raw.trim().to_ascii_uppercase();
        match p.as_str() {
            "" | "USAGE" => {}
            "ALL" | "ALL PRIVILEGES" => {
                out.extend(MARIADB_PRIVILEGES.iter().map(|s| (*s).to_owned()));
                out.insert("DELETE HISTORY".to_owned());
            }
            _ => {
                out.insert(p);
            }
        }
    }
    out
}

/// Reads a backtick-quoted identifier at the start of `s`, returning it and the rest.
fn take_ident(s: &str) -> Option<(String, &str)> {
    let mut chars = s.strip_prefix('`')?.char_indices().peekable();
    let mut out = String::new();
    while let Some((i, c)) = chars.next() {
        if c == '`' {
            if chars.peek().map(|&(_, n)| n) == Some('`') {
                chars.next();
                out.push('`');
            } else {
                return Some((out, &s[i + 2..]));
            }
        } else {
            out.push(c);
        }
    }
    None
}

/// Parses `SHOW GRANTS` lines (raw, one statement per line) into the grants each
/// `(user, host)` holds. Table, column, proxy and role grants are not panel-managed and skipped.
fn parse_show_grants(output: &str) -> BTreeMap<(String, String), HeldGrants> {
    let mut held: BTreeMap<(String, String), HeldGrants> = BTreeMap::new();
    for line in output.lines() {
        let Some(rest) = line.trim().strip_prefix("GRANT ") else {
            continue;
        };
        let Some((privs, rest)) = rest.split_once(" ON ") else {
            continue;
        };
        let Some((object, rest)) = rest.split_once(" TO ") else {
            continue;
        };
        let Some((user, after_user)) = take_ident(rest) else {
            continue;
        };
        let Some((host, after_host)) = after_user.strip_prefix('@').and_then(take_ident) else {
            continue;
        };
        let entry = held.entry((user, host)).or_default();
        let grant_option = after_host.contains("WITH GRANT OPTION");
        if object == "*.*" {
            entry.global |= !privilege_set(privs).is_empty() || grant_option;
            continue;
        }
        let Some((db, table)) = take_ident(object) else {
            continue;
        };
        if table != ".*" || privs.contains('(') {
            continue;
        }
        let slot = entry.databases.entry(db).or_default();
        slot.0.extend(privilege_set(privs));
        slot.1 |= grant_option;
    }
    held
}

/// What each `(user, host)` holds, by database name; `*` stands for a right over every database.
pub fn held_by_user(
    show_grants: &str,
) -> BTreeMap<(String, String), BTreeMap<String, Vec<String>>> {
    parse_show_grants(show_grants)
        .into_iter()
        .map(|(user, held)| {
            let everywhere = held.global.then(|| ("*".to_owned(), Vec::new()));
            let databases = held
                .databases
                .into_iter()
                .map(|(pattern, (privileges, _))| {
                    (pattern.replace('\\', ""), privileges.into_iter().collect())
                });
            (user, everywhere.into_iter().chain(databases).collect())
        })
        .collect()
}

/// The database grants one user holds at one host, for adopting a server-only user. `None` when
/// the user holds a global right or a grant option, which the panel does not manage.
pub fn database_grants_of(show_grants: &str) -> Option<BTreeMap<String, Vec<String>>> {
    let mut out = BTreeMap::new();
    for held in parse_show_grants(show_grants).into_values() {
        if held.global {
            return None;
        }
        for (db, (privileges, grant_option)) in held.databases {
            if grant_option {
                return None;
            }
            let list: Vec<String> = privileges
                .into_iter()
                .filter(|p| MARIADB_PRIVILEGES.contains(&p.as_str()))
                .collect();
            if !list.is_empty() {
                out.insert(db, list);
            }
        }
    }
    Some(out)
}

fn valid_privilege_name(p: &str) -> bool {
    !p.is_empty() && p.bytes().all(|b| b.is_ascii_uppercase() || b == b' ')
}

/// The statements that bring each user's grants to exactly the desired set.
pub fn grant_changes(desired: &[UserGrants], show_grants: &str) -> Vec<String> {
    let held = parse_show_grants(show_grants);
    let empty = HeldGrants::default();
    let mut stmts = Vec::new();
    for want in desired {
        let (Ok(user), Ok(host)) = (quote_string(&want.user), quote_string(&want.host)) else {
            continue;
        };
        let target = format!("{user}@{host}");
        let have = held
            .get(&(want.user.clone(), want.host.clone()))
            .unwrap_or(&empty);
        if have.global {
            stmts.push(format!(
                "REVOKE ALL PRIVILEGES, GRANT OPTION ON *.* FROM {target};"
            ));
        }
        let wanted: BTreeMap<&str, BTreeSet<String>> = want
            .grants
            .iter()
            .map(|(pat, privs)| (pat.as_str(), privilege_set(&privs.join(","))))
            .collect();
        for (pat, (privs, grant_option)) in &have.databases {
            let Ok(object) = quote_ident(pat) else {
                continue;
            };
            match wanted.get(pat.as_str()) {
                None => stmts.push(format!(
                    "REVOKE ALL PRIVILEGES ON {object}.* FROM {target};"
                )),
                Some(keep) => {
                    let removed: Vec<&str> = privs
                        .difference(keep)
                        .map(String::as_str)
                        .filter(|p| valid_privilege_name(p))
                        .collect();
                    if !removed.is_empty() {
                        stmts.push(format!(
                            "REVOKE {} ON {object}.* FROM {target};",
                            removed.join(", ")
                        ));
                    }
                }
            }
            if *grant_option {
                stmts.push(format!("REVOKE GRANT OPTION ON {object}.* FROM {target};"));
            }
        }
        for (pat, keep) in &wanted {
            let Ok(object) = quote_ident(pat) else {
                continue;
            };
            let current = have.databases.get(*pat).map(|(p, _)| p);
            let missing: Vec<&str> = keep
                .iter()
                .filter(|p| current.is_none_or(|c| !c.contains(*p)))
                .map(String::as_str)
                .filter(|p| valid_privilege_name(p))
                .collect();
            if !missing.is_empty() {
                stmts.push(format!(
                    "GRANT {} ON {object}.* TO {target};",
                    missing.join(", ")
                ));
            }
        }
    }
    stmts
}

/// The statement that reports what one user holds at one host.
pub fn show_grants_statement(user: &str, host: &str) -> Option<String> {
    Some(format!(
        "SHOW GRANTS FOR {}@{};",
        quote_string(user).ok()?,
        quote_string(host).ok()?
    ))
}

/// The query that reports every user's current grants.
pub fn show_grants_query(desired: &[UserGrants]) -> Vec<String> {
    desired
        .iter()
        .filter_map(|u| show_grants_statement(&u.user, &u.host))
        .collect()
}

/// The MariaDB account host for a remote-access entry: MariaDB has no CIDR prefix, so an
/// IPv4 network becomes `address/netmask`; exact addresses stay as they are.
pub fn mariadb_host(entry: &str) -> Option<String> {
    let Some((ip, prefix)) = entry.split_once('/') else {
        return Some(entry.to_owned());
    };
    let addr: std::net::Ipv4Addr = ip.parse().ok()?;
    let bits: u32 = prefix.parse().ok().filter(|b| (1..=32).contains(b))?;
    let mask = std::net::Ipv4Addr::from(u32::MAX << (32 - bits));
    Some(format!("{addr}/{mask}"))
}

/// Lists the hosts each of `users` exists at.
pub fn user_hosts_query(users: &[&str]) -> Option<String> {
    let quoted: Vec<String> = users.iter().filter_map(|u| quote_string(u).ok()).collect();
    (!quoted.is_empty()).then(|| {
        format!(
            "SELECT User, Host FROM mysql.user WHERE User IN ({});",
            quoted.join(", ")
        )
    })
}

/// `DROP USER` for every `(user, host)` row of the query output that `keep` rejects.
pub fn drop_rows(rows: &str, keep: impl Fn(&str, &str) -> bool) -> Vec<String> {
    rows.lines()
        .filter_map(|line| line.split_once('\t'))
        .filter(|(user, host)| !keep(user, host))
        .filter_map(|(user, host)| {
            Some(format!(
                "DROP USER IF EXISTS {}@{};",
                quote_string(user).ok()?,
                quote_string(host).ok()?
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn want(grants: &[(&str, &[&str])]) -> Vec<UserGrants> {
        vec![UserGrants {
            user: "alice_u".into(),
            host: "localhost".into(),
            grants: grants
                .iter()
                .map(|(p, v)| ((*p).to_owned(), v.iter().map(|s| (*s).to_owned()).collect()))
                .collect(),
        }]
    }

    const HELD: &str = "GRANT USAGE ON *.* TO `alice_u`@`localhost` IDENTIFIED BY PASSWORD '*AB'\n\
        GRANT SELECT, INSERT, UPDATE ON `alice\\_app`.* TO `alice_u`@`localhost`\n\
        GRANT ALL PRIVILEGES ON `alice\\_old`.* TO `alice_u`@`localhost`\n\
        GRANT SELECT ON `alice\\_app`.`t1` TO `alice_u`@`localhost`";

    #[test]
    fn narrowing_revokes_dropped_privileges_and_databases() {
        let stmts = grant_changes(&want(&[("alice\\_app", &["SELECT"])]), HELD);
        assert_eq!(
            stmts,
            vec![
                "REVOKE INSERT, UPDATE ON `alice\\_app`.* FROM 'alice_u'@'localhost';",
                "REVOKE ALL PRIVILEGES ON `alice\\_old`.* FROM 'alice_u'@'localhost';",
            ]
        );
    }

    #[test]
    fn widening_grants_only_what_is_missing_and_settled_state_is_quiet() {
        let wanted = want(&[("alice\\_app", &["SELECT", "INSERT", "UPDATE", "DELETE"])]);
        let held = HELD.replace(
            "GRANT ALL PRIVILEGES ON `alice\\_old`.* TO `alice_u`@`localhost`\n",
            "",
        );
        assert_eq!(
            grant_changes(&wanted, &held),
            vec!["GRANT DELETE ON `alice\\_app`.* TO 'alice_u'@'localhost';"]
        );
        let settled = held.replace(
            "SELECT, INSERT, UPDATE ON",
            "SELECT, INSERT, UPDATE, DELETE ON",
        );
        assert!(grant_changes(&wanted, &settled).is_empty());
    }

    #[test]
    fn remote_hosts_use_netmasks_and_stale_hosts_are_dropped() {
        assert_eq!(
            mariadb_host("198.51.100.0/24").unwrap(),
            "198.51.100.0/255.255.255.0"
        );
        assert_eq!(mariadb_host("203.0.113.7").unwrap(), "203.0.113.7");
        assert_eq!(mariadb_host("2001:db8::1").unwrap(), "2001:db8::1");
        let rows = "alice_u\tlocalhost\nalice_u\t203.0.113.7\n";
        assert_eq!(
            drop_rows(rows, |_, h| h == "localhost"),
            vec!["DROP USER IF EXISTS 'alice_u'@'203.0.113.7';"]
        );
        assert_eq!(
            user_hosts_query(&["alice_u"]).unwrap(),
            "SELECT User, Host FROM mysql.user WHERE User IN ('alice_u');"
        );
    }

    #[test]
    fn adopted_users_keep_database_grants_and_refuse_global_rights() {
        let only_db = "GRANT USAGE ON *.* TO `al_u`@`localhost` IDENTIFIED BY PASSWORD '*AB'\nGRANT SELECT, INSERT ON `al\\_shop`.* TO `al_u`@`localhost`\n";
        let grants = database_grants_of(only_db).unwrap();
        assert_eq!(
            grants.get("al\\_shop"),
            Some(&vec!["INSERT".to_owned(), "SELECT".to_owned()])
        );
        assert!(
            database_grants_of("GRANT ALL PRIVILEGES ON *.* TO `al_u`@`localhost`\n").is_none()
        );
        assert!(
            database_grants_of(
                "GRANT SELECT ON `al\\_shop`.* TO `al_u`@`localhost` WITH GRANT OPTION\n"
            )
            .is_none()
        );
    }

    #[test]
    fn held_grants_are_named_by_database() {
        let held = held_by_user(&format!(
            "{HELD}\nGRANT ALL PRIVILEGES ON *.* TO `ops`@`%` WITH GRANT OPTION"
        ));
        let alice = &held[&("alice_u".to_owned(), "localhost".to_owned())];
        assert_eq!(alice["alice_app"], ["INSERT", "SELECT", "UPDATE"]);
        assert!(alice.contains_key("alice_old") && !alice.contains_key("*"));
        assert!(held[&("ops".to_owned(), "%".to_owned())].contains_key("*"));
    }

    #[test]
    fn global_rights_and_unknown_users_are_handled() {
        let stmts = grant_changes(
            &want(&[("alice\\_app", &["ALL"])]),
            "GRANT SELECT ON *.* TO `alice_u`@`localhost` WITH GRANT OPTION",
        );
        assert_eq!(
            stmts[0],
            "REVOKE ALL PRIVILEGES, GRANT OPTION ON *.* FROM 'alice_u'@'localhost';"
        );
        assert!(stmts[1].starts_with("GRANT ") && stmts[1].contains("DELETE HISTORY"));
        assert_eq!(
            show_grants_query(&want(&[])),
            vec!["SHOW GRANTS FOR 'alice_u'@'localhost';"]
        );
    }
}
