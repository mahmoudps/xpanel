//! Pre-flight of a reviewed transfer: what this server must hold before anything moves. A
//! blocking problem stops the run; a warning names what was not certain. A fact that could not
//! be read is a warning that says so, never a pass.

use std::collections::BTreeSet;

use axum::http::Method;
use serde_json::{Value, json};

use crate::AppState;
use crate::routes::CallerContext;
use crate::transfer_sessions::{Review, Session};

/// Where homes land and where one account's archive waits between copy and restore.
const HOME: &str = "/home";
const STAGING: &str = "/var/lib/xpanel/transfers";

/// What this server holds, as read for one check.
#[derive(Debug, Default)]
pub(crate) struct Facts {
    /// Mounted filesystems as `(mount, available bytes)`; `None` when they could not be read.
    pub filesystems: Option<Vec<(String, u64)>>,
    /// PHP versions with PHP-FPM installed; `None` when they could not be read.
    pub php: Option<BTreeSet<String>>,
    /// PHP versions this system's package source builds that are not installed yet.
    pub php_installable: BTreeSet<String>,
    /// PostgreSQL runs here; `None` when it could not be asked.
    pub postgresql: Option<bool>,
    pub local_version: String,
    /// Available in the saved allocation pool. Host interface binding is not observed here.
    pub dedicated_ipv4: Option<usize>,
    pub shared_only_plans: BTreeSet<String>,
}

fn mount_of<'a>(filesystems: &'a [(String, u64)], path: &str) -> Option<&'a (String, u64)> {
    filesystems
        .iter()
        .filter(|(m, _)| {
            path == m
                || m == "/"
                || path
                    .strip_prefix(m.as_str())
                    .is_some_and(|r| r.starts_with('/'))
        })
        .max_by_key(|(m, _)| m.len())
}

fn problem(code: &str, message: String, fix: &str) -> Value {
    json!({ "code": code, "message": message, "fix": fix })
}

pub(crate) fn gib(bytes: u64) -> String {
    format!("{:.1} GiB", bytes as f64 / f64::from(1u32 << 30))
}

/// The checks, pure: the session's reviewed accounts against the facts.
pub(crate) fn evaluate(session: &Session, review: &Review, facts: &Facts) -> Value {
    let mut blocking = Vec::new();
    let mut warnings = Vec::new();
    // A retry copies only what is not moved yet; a moved account already holds its space here.
    let chosen: BTreeSet<&str> = review
        .accounts
        .iter()
        .map(|a| a.source.as_str())
        .filter(|a| session.progress.get(*a).is_none_or(|p| p.phase != "done"))
        .collect();
    let accounts: Vec<_> = session
        .inventory
        .iter()
        .flat_map(|i| i.accounts.iter())
        .filter(|a| chosen.contains(a.username.as_str()))
        .collect();
    let mut dedicated = 0;
    for account in review
        .accounts
        .iter()
        .filter(|a| chosen.contains(a.source.as_str()))
    {
        match account.dedicated_ipv4 {
            Some(true) => {
                dedicated += 1;
                if facts.shared_only_plans.contains(&account.plan) {
                    blocking.push(problem(
                        "dedicated_plan",
                        format!(
                            "the plan for {} does not allow a dedicated IPv4 address",
                            account.source
                        ),
                        "map the account to a plan that allows a dedicated IPv4 address",
                    ));
                }
            }
            None => warnings.push(problem(
                "ip_unverified",
                format!(
                    "the source did not report the IPv4 role of {}",
                    account.source
                ),
                "check whether the account needs a dedicated address before starting",
            )),
            Some(false) => {}
        }
        match account.primary_zone_ttl {
            None => warnings.push(problem(
                "dns_unverified",
                format!(
                    "the source reported no address or mail record TTL for {}",
                    account.source
                ),
                "check the authoritative DNS service before switching traffic",
            )),
            Some(ttl) if ttl > 3600 => warnings.push(problem(
                "dns_ttl",
                format!(
                    "the saved primary zone of {} has a TTL above one hour",
                    account.source
                ),
                "lower the TTL in advance and allow cached records to expire",
            )),
            _ => {}
        }
    }
    if dedicated > 0 && facts.dedicated_ipv4.is_none_or(|free| free < dedicated) {
        blocking.push(problem(
            "dedicated_ipv4",
            if facts.dedicated_ipv4.is_some() {
                "the destination pool has too few free dedicated IPv4 addresses".to_owned()
            } else {
                "the destination dedicated IPv4 pool could not be read".to_owned()
            },
            "check the address pool or select fewer accounts",
        ));
    }
    let total = accounts
        .iter()
        .fold(0_u64, |total, a| total.saturating_add(a.disk_bytes));
    let largest = accounts.iter().map(|a| a.disk_bytes).max().unwrap_or(0);
    // A tenth more than the source uses, for logs and growth during the copy.
    let need = |b: u64| b.saturating_add(b / 10);
    match &facts.filesystems {
        None => warnings.push(problem(
            "disk_unverified",
            "the free space of this server could not be read".to_owned(),
            "check the free space under /home before starting",
        )),
        Some(fs) => {
            let home = mount_of(fs, HOME);
            let staging = mount_of(fs, STAGING);
            let mut wanted: Vec<(&(String, u64), u64)> = Vec::new();
            if let Some(h) = home {
                wanted.push((h, need(total)));
            }
            if let Some(s) = staging {
                match wanted.iter_mut().find(|(m, _)| m.0 == s.0) {
                    Some(w) => w.1 = w.1.saturating_add(need(largest)),
                    None => wanted.push((s, need(largest))),
                }
            }
            if home.is_none() || staging.is_none() {
                warnings.push(problem(
                    "disk_unverified",
                    "a filesystem required for the transfer could not be found".to_owned(),
                    "check the free space under /home before starting",
                ));
            }
            for ((mount, free), want) in wanted {
                if *free < want {
                    blocking.push(problem(
                        "disk_space",
                        format!(
                            "{mount} has {} free; the transfer needs {}",
                            gib(*free),
                            gib(want)
                        ),
                        "free space there or select fewer accounts",
                    ));
                }
            }
        }
    }
    // No PHP version stops a move. The run installs each missing version this system builds
    // before the first account; one it cannot have leaves its sites on the nearest installed
    // version, and the line names it.
    let wanted_php: BTreeSet<&str> = accounts
        .iter()
        .flat_map(|a| a.php_versions.iter().map(String::as_str))
        .collect();
    match &facts.php {
        None if !wanted_php.is_empty() => warnings.push(problem(
            "php_unverified",
            "the installed PHP versions could not be read".to_owned(),
            "check that every PHP version the sites use is installed",
        )),
        Some(installed) => {
            let mut other = None;
            let users: Vec<&str> = accounts
                .iter()
                .filter(|a| {
                    let choice = a.php_versions.iter().find_map(|v| {
                        let here = installed.iter().chain(&facts.php_installable);
                        xpanel_os::validate::php_other_choice(v, here.map(String::as_str))
                    });
                    other = other.or(choice);
                    choice.is_some()
                })
                .map(|a| a.username.as_str())
                .collect();
            if let Some(other) = other {
                warnings.push(problem(
                    "php_ended",
                    format!(
                        "PHP {} gets no more fixes from its makers and is meant for sites of {}; the other choice is PHP {other}",
                        xpanel_os::validate::PHP_FROM_SOURCE,
                        users.join(", ")
                    ),
                    "after the transfer, set the other version for the sites that work with it",
                ));
            }
            for v in wanted_php.iter().filter(|v| !installed.contains(**v)) {
                let users: Vec<&str> = accounts
                    .iter()
                    .filter(|a| a.php_versions.iter().any(|p| p == v))
                    .map(|a| a.username.as_str())
                    .collect();
                let users = users.join(", ");
                if facts.php_installable.contains(*v) {
                    warnings.push(problem(
                        "php_install",
                        format!(
                            "PHP {v} is not installed here; the transfer installs it before the accounts; used by {users}"
                        ),
                        "nothing to do; to install it now use Software, PHP versions",
                    ));
                    continue;
                }
                let on = xpanel_os::validate::nearest_php_version(
                    v,
                    installed.iter().map(String::as_str),
                );
                warnings.push(problem(
                    "php_not_built",
                    match on {
                        Some(on) => format!(
                            "PHP {v} is not built for this system; sites of {users} will run on PHP {on}, the nearest version installed here"
                        ),
                        None => format!(
                            "PHP {v} is not built for this system and no PHP is installed here; sites of {users} will not run PHP"
                        ),
                    },
                    "test those sites after the transfer",
                ));
            }
        }
        None => {}
    }
    let using = |wanted: fn(Option<u64>) -> bool| -> String {
        let names: Vec<&str> = accounts
            .iter()
            .filter(|a| wanted(a.postgresql_databases))
            .map(|a| a.username.as_str())
            .collect();
        names.join(", ")
    };
    let users = using(|count| count.is_some_and(|n| n > 0));
    if !users.is_empty() && facts.postgresql != Some(true) {
        blocking.push(problem(
            "postgresql_missing",
            if facts.postgresql.is_some() {
                format!("PostgreSQL does not run on this server; {users} use it")
            } else {
                format!("PostgreSQL on this server could not be checked; {users} use it")
            },
            "install and start PostgreSQL here, or select other accounts",
        ));
    }
    if !users.is_empty() {
        warnings.push(problem(
            "postgresql_rights",
            format!("rights one PostgreSQL user gave another do not move; {users} use PostgreSQL"),
            "grant them again on this server after the transfer",
        ));
    }
    let silent = using(|count| count.is_none());
    if !silent.is_empty() {
        warnings.push(problem(
            "postgresql_unverified",
            format!("the source did not say whether {silent} use PostgreSQL databases"),
            "upgrade xPanel on the source first; an earlier version leaves those databases behind",
        ));
    }
    if let Some(src) = &session.source
        && crate::server_nodes::same_major(&facts.local_version, &src.version).is_err()
    {
        blocking.push(problem(
            "version_mismatch",
            format!(
                "the source runs xPanel {}, this server {}",
                src.version, facts.local_version
            ),
            "upgrade the older server to the same major version",
        ));
    }
    json!({
        "blocking": blocking,
        "warnings": warnings,
        "accounts": accounts.len(),
        "diskBytes": total,
        "checkedAt": crate::session::now_iso_utc(),
    })
}

/// Reads the facts from the host agent and runs the checks.
pub(crate) async fn check(state: &AppState, caller: &CallerContext, session: &Session) -> Value {
    let disk = state
        .forward_agent_json(Some(caller), Method::GET, "/host/monitoring/disk", None)
        .await
        .ok();
    let filesystems = disk
        .as_ref()
        .filter(|d| d["filesystems"]["state"] == "read")
        .map(|d| {
            d["filesystems"]["items"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|f| {
                    Some((
                        f["mount"].as_str()?.to_owned(),
                        f["availableBytes"].as_u64()?,
                    ))
                })
                .collect()
        });
    let php = state
        .forward_agent_json(Some(caller), Method::GET, "/host/php/manage", None)
        .await
        .ok()
        .filter(|p| p["state"] == "read");
    let php_installable = php
        .iter()
        .flat_map(|p| p["installable"].as_array().into_iter().flatten())
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    let php = php.map(|p| {
        p["versions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|v| v["fpmInstalled"] == true)
            .filter_map(|v| v["version"].as_str().map(str::to_owned))
            .collect()
    });
    let postgresql = state
        .forward_agent_json(
            Some(caller),
            Method::GET,
            "/host/databases/postgresql",
            None,
        )
        .await
        .ok()
        .and_then(|p| p["running"].as_bool());
    let review = crate::transfer_sessions::build_review(session);
    let mut shared_only_plans = BTreeSet::new();
    let dedicated_ipv4 = if review
        .accounts
        .iter()
        .any(|a| a.dedicated_ipv4 == Some(true))
    {
        state.store.read_snapshot().ok().map(|snap| {
            shared_only_plans.extend(
                snap.plans
                    .iter()
                    .filter(|p| !p.dedicated_ip)
                    .map(|p| p.name.clone()),
            );
            let ctx = xpanel_state::account_moves::IpContext {
                account_id: None,
                owner_id: None,
                plan_dedicated_ip: true,
                reseller: None,
                pool: snap.ip_pool.as_deref().unwrap_or_default(),
                accounts: &snap.accounts,
                domains: &snap.domains,
                mail: snap.mail_ip_config.as_ref(),
            };
            ctx.unallocated_dedicated()
                .filter(|e| e.version == 4)
                .count()
        })
    } else {
        None
    };
    let facts = Facts {
        filesystems,
        php,
        php_installable,
        postgresql,
        dedicated_ipv4,
        shared_only_plans,
        local_version: xpanel_os::panel_release::version(),
    };
    evaluate(session, &review, &facts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_deepest_mount_holds_a_path() {
        let fs = vec![
            ("/".to_owned(), 10),
            ("/home".to_owned(), 20),
            ("/homes".to_owned(), 30),
        ];
        assert_eq!(mount_of(&fs, "/home").unwrap().1, 20);
        assert_eq!(mount_of(&fs, "/home/alice").unwrap().1, 20);
        assert_eq!(mount_of(&fs, "/var/lib/xpanel/transfers").unwrap().1, 10);
        assert!(mount_of(&[("/data".to_owned(), 1)], "/home").is_none());
    }

    #[test]
    fn preflight_counts_dedicated_addresses_and_flags_only_observed_high_ttls() {
        let session: Session = serde_json::from_value(json!({
            "id":"s","actor":"root","createdAt":"","updatedAt":"","state":"reviewed",
            "auth":{"kind":"api-token","url":"https://source.test:2087","tokenId":"t","tlsFingerprint":null},
            "source":null, "inventory":{"accounts":[
                {"username":"bob","uid":20000,"primaryDomain":"bob.test","domains":["bob.test"],
                 "plan":"Pro","diskBytes":5,"databases":[],"postgresqlDatabases":0,"mailboxes":0,"phpVersions":[],
                 "dedicatedIpv4":true,"primaryZoneTtl":7200},
                {"username":"carol","uid":20001,"primaryDomain":"carol.test","domains":["carol.test"],
                 "plan":"Pro","diskBytes":5,"databases":[],"postgresqlDatabases":0,"mailboxes":0,"phpVersions":[],
                 "dedicatedIpv4":true,"primaryZoneTtl":300}
            ],"plans":[{"name":"Pro"}]},
            "local":{"usernames":[],"domains":[],"uids":[],"plans":["Pro"]},
            "selection":{"accounts":["bob","carol"],"plans":[]},
            "conflicts":[],"resolutions":{},"reviewDigest":null,"log":[],"error":null
        })).unwrap();
        let mut review = crate::transfer_sessions::build_review(&session);
        let mut facts = Facts {
            filesystems: Some(vec![("/".to_owned(), 1000)]),
            dedicated_ipv4: Some(1),
            ..Facts::default()
        };
        let res = evaluate(&session, &review, &facts);
        assert_eq!(res["blocking"][0]["code"], "dedicated_ipv4");
        assert_eq!(res["warnings"][0]["code"], "dns_ttl");
        assert_eq!(res["warnings"].as_array().unwrap().len(), 1);
        facts.dedicated_ipv4 = Some(2);
        assert_eq!(evaluate(&session, &review, &facts)["blocking"], json!([]));
        facts.shared_only_plans.insert("Pro".to_owned());
        assert_eq!(
            evaluate(&session, &review, &facts)["blocking"][0]["code"],
            "dedicated_plan"
        );
        facts.dedicated_ipv4 = None;
        facts.shared_only_plans.clear();
        review.accounts[0].primary_zone_ttl = None;
        let unavailable = evaluate(&session, &review, &facts);
        assert_eq!(unavailable["blocking"][0]["code"], "dedicated_ipv4");
        assert_eq!(unavailable["warnings"][0]["code"], "dns_unverified");
    }

    #[test]
    fn postgresql_databases_need_postgresql_here() {
        let account = |name: &str, count: Value| {
            json!({ "username": name, "uid": 20000, "primaryDomain": format!("{name}.test"),
                "domains": [format!("{name}.test")], "plan": "Pro", "diskBytes": 1, "databases": [],
                "postgresqlDatabases": count, "mailboxes": 0, "phpVersions": [] })
        };
        let codes = |count: Value, postgresql: Option<bool>| {
            let session: Session = serde_json::from_value(json!({
                "id": "s", "actor": "root", "createdAt": "", "updatedAt": "", "state": "reviewed",
                "auth": { "kind": "api-token", "url": "https://source.test:2087", "tokenId": "t", "tlsFingerprint": null },
                "source": null, "inventory": { "accounts": [account("bob", count)], "plans": [{ "name": "Pro" }] },
                "local": { "usernames": [], "domains": [], "uids": [], "plans": ["Pro"] },
                "selection": { "accounts": ["bob"], "plans": [] },
                "conflicts": [], "resolutions": {}, "reviewDigest": null, "log": [], "error": null,
            }))
            .unwrap();
            let facts = Facts {
                filesystems: Some(vec![("/".to_owned(), 1 << 40)]),
                local_version: env!("CARGO_PKG_VERSION").to_owned(),
                postgresql,
                ..Facts::default()
            };
            let out = evaluate(
                &session,
                &crate::transfer_sessions::build_review(&session),
                &facts,
            );
            let has = |list: &str, code: &str| {
                out[list]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|p| p["code"] == code)
            };
            (
                has("blocking", "postgresql_missing"),
                has("warnings", "postgresql_unverified"),
                has("warnings", "postgresql_rights"),
            )
        };
        assert_eq!(codes(json!(2), Some(true)), (false, false, true));
        assert_eq!(codes(json!(2), Some(false)), (true, false, true));
        assert_eq!(codes(json!(2), None), (true, false, true));
        assert_eq!(codes(json!(0), Some(false)), (false, false, false));
        assert_eq!(codes(Value::Null, Some(false)), (false, true, false));
    }

    #[test]
    fn a_missing_php_version_is_a_notice_that_says_what_happens_never_a_block() {
        let account = |name: &str, php: &[&str]| {
            serde_json::json!({ "username": name, "uid": 20000, "primaryDomain": format!("{name}.test"),
                "domains": [format!("{name}.test")], "plan": "Pro", "diskBytes": 1,
                "databases": [], "mailboxes": 0, "phpVersions": php })
        };
        let mut session: Session = serde_json::from_value(serde_json::json!({
            "id": "s", "actor": "root", "createdAt": "", "updatedAt": "", "state": "reviewed",
            "auth": { "kind": "api-token", "url": "https://source.test:2087", "tokenId": "t", "tlsFingerprint": null },
            "source": null, "inventory": { "accounts": [
                account("bob", &["8.3", "7.2"]), account("carol", &["5.6", "8.6"])], "plans": [{ "name": "Pro" }] },
            "local": { "usernames": [], "domains": [], "uids": [], "plans": ["Pro"] },
            "selection": { "accounts": ["bob", "carol"], "plans": [] },
            "conflicts": [], "resolutions": {}, "reviewDigest": null, "log": [], "error": null,
        }))
        .unwrap();
        let set = |v: &[&str]| v.iter().map(|s| (*s).to_owned()).collect::<BTreeSet<_>>();
        let mut facts = Facts {
            filesystems: Some(vec![("/".to_owned(), 1 << 40)]),
            local_version: env!("CARGO_PKG_VERSION").to_owned(),
            php: Some(set(&["7.4", "8.3"])),
            php_installable: set(&["7.2", "8.4"]),
            ..Facts::default()
        };
        let run = |facts: &Facts| {
            evaluate(
                &session,
                &crate::transfer_sessions::build_review(&session),
                facts,
            )
        };
        let out = run(&facts);
        assert_eq!(out["blocking"], serde_json::json!([]), "{out}");
        let line = |code: &str, start: &str| {
            out["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .find(|w| w["code"] == code && w["message"].as_str().unwrap().starts_with(start))
                .unwrap_or_else(|| panic!("{code} {start}: {out}"))["message"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        assert_eq!(
            line("php_install", "PHP 7.2 "),
            "PHP 7.2 is not installed here; the transfer installs it before the accounts; used by bob"
        );
        assert!(line("php_not_built", "PHP 5.6 ").contains("sites of carol will run on PHP 7.4"));
        assert!(line("php_not_built", "PHP 8.6 ").contains("sites of carol will run on PHP 8.3"));

        assert!(!out["warnings"].to_string().contains("php_ended"));

        facts.php = None;
        let unread = run(&facts);
        assert_eq!(unread["blocking"], serde_json::json!([]));
        assert!(
            unread["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|w| w["code"] == "php_unverified")
        );

        facts.php = Some(set(&["8.3"]));
        facts.php_installable = set(&["5.4", "5.6"]);
        session.inventory = serde_json::from_value(serde_json::json!({ "accounts": [
            account("bob", &["5.3", "8.3"]), account("carol", &["5.4"])], "plans": [] }))
        .unwrap();
        let old = evaluate(
            &session,
            &crate::transfer_sessions::build_review(&session),
            &facts,
        );
        let ended: Vec<&Value> = old["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|w| w["code"] == "php_ended")
            .collect();
        assert_eq!(ended.len(), 1);
        assert_eq!(
            ended[0]["message"],
            "PHP 5.4 gets no more fixes from its makers and is meant for sites of bob, carol; the other choice is PHP 5.6"
        );
    }

    #[test]
    fn a_retry_needs_space_only_for_the_accounts_not_moved_yet() {
        let gib = 1u64 << 30;
        let account = |name: &str| {
            serde_json::json!({ "username": name, "uid": 20000, "primaryDomain": format!("{name}.test"),
                "domains": [format!("{name}.test")], "plan": "Pro", "diskBytes": 10 * gib,
                "databases": [], "mailboxes": 0, "phpVersions": [] })
        };
        let mut session: Session = serde_json::from_value(serde_json::json!({
            "id": "s", "actor": "root", "createdAt": "", "updatedAt": "", "state": "failed",
            "auth": { "kind": "api-token", "url": "https://source.test:2087", "tokenId": "t", "tlsFingerprint": null },
            "source": null, "inventory": { "accounts": [account("bob"), account("carol")], "plans": [{ "name": "Pro" }] },
            "local": { "usernames": [], "domains": [], "uids": [], "plans": ["Pro"] },
            "selection": { "accounts": ["bob", "carol"], "plans": [] },
            "conflicts": [], "resolutions": {}, "reviewDigest": null, "log": [], "error": null,
        }))
        .unwrap();
        let facts = Facts {
            filesystems: Some(vec![("/".to_owned(), 25 * gib)]),
            local_version: env!("CARGO_PKG_VERSION").to_owned(),
            ..Facts::default()
        };
        let blocked = |s: &Session| {
            evaluate(s, &crate::transfer_sessions::build_review(s), &facts)["blocking"]
                .as_array()
                .unwrap()
                .len()
        };
        assert_eq!(
            blocked(&session),
            1,
            "both accounts need 22 GiB plus 11 GiB staging on one 25 GiB disk"
        );
        session.progress.insert(
            "bob".to_owned(),
            crate::transfer_sessions::Progress {
                target_username: "bob".to_owned(),
                phase: "done".to_owned(),
                error: None,
                phase_started_at: None,
                bytes: None,
                copied: None,
                history: Vec::new(),
                meter: None,
            },
        );
        assert_eq!(
            blocked(&session),
            0,
            "carol alone needs 11 GiB plus 11 GiB staging"
        );
    }
}
