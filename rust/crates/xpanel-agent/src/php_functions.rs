//! The server-wide list of PHP functions no site may call. The generation renders it into every
//! PHP pool and virtual host; the view reads those files back.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{Value, json};
use xpanel_core::{Account, AccountStatus, Engine, ErrorCode, PhpHandler, Result, SiteType};
use xpanel_os::validate::{DANGEROUS_FUNCTIONS, PHP_EXCEPTION_FUNCTIONS, php_function_switch};

use crate::error::xpanel_err_detail;
use crate::ports::{DomainRecord, ServerSettingsRecord, now_iso_utc};
use crate::state_store::read_json_if_exists;

pub const STATE_KEY: &str = "php-functions";

/// The saved list; `None` when nothing was saved, so every function the server may allow is off.
pub fn read(root: &Path) -> Result<Option<Vec<String>>> {
    let rel = xpanel_state::paths::server_file(&format!("security-tools/{STATE_KEY}.json"));
    Ok(read_json_if_exists::<Value>(&root.join(rel))?.map(|saved| {
        let names = |key: &str, f: &str| {
            saved[key]
                .as_array()
                .is_some_and(|l| l.iter().any(|v| v == f))
        };
        // A list without `allowed` is older than the switches of these three: they stay off.
        let unasked =
            |f: &str| saved["allowed"].is_null() && matches!(f, "putenv" | "symlink" | "link");
        PHP_EXCEPTION_FUNCTIONS
            .iter()
            .filter(|f| names("disabled", f) || unasked(f))
            .map(|f| (*f).to_owned())
            .collect()
    }))
}

/// What is saved for the list: `allowed` shows which functions it was asked about.
pub fn saved(disabled: &[String]) -> Value {
    let allowed: Vec<&str> = PHP_EXCEPTION_FUNCTIONS
        .iter()
        .copied()
        .filter(|f| !disabled.iter().any(|d| d == f))
        .collect();
    json!({ "disabled": disabled, "allowed": allowed, "updatedAt": now_iso_utc() })
}

/// Distinct functions the server may switch, in their fixed order. The rest stay disabled
/// whatever is saved, so a list naming one is refused instead of pretending to free it.
pub fn parse(value: &Value) -> Result<Vec<String>> {
    let refused = || {
        xpanel_err_detail(
            ErrorCode::Validation,
            format!(
                "disabled must list distinct functions out of {}",
                PHP_EXCEPTION_FUNCTIONS.join(", ")
            ),
            &[("stateChanged", json!(false))],
        )
    };
    let names: Vec<String> = serde_json::from_value(value.clone()).map_err(|_| refused())?;
    let chosen: Vec<String> = PHP_EXCEPTION_FUNCTIONS
        .iter()
        .filter(|f| names.iter().any(|n| n == *f))
        .map(|f| (*f).to_owned())
        .collect();
    if chosen.len() != names.len() {
        return Err(refused());
    }
    Ok(chosen)
}

/// The functions no list can free.
pub fn always_disabled() -> Vec<&'static str> {
    DANGEROUS_FUNCTIONS
        .iter()
        .copied()
        .filter(|f| php_function_switch(f).is_none())
        .collect()
}

/// The functions with a switch that a rendered pool or virtual host disables; `None` without the line.
fn rendered(text: &str) -> Option<BTreeSet<&str>> {
    let line = text.lines().find(|l| {
        l.trim_start().starts_with("php_admin_value") && l.contains("disable_functions")
    })?;
    Some(
        line.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .filter(|w| php_function_switch(w).is_some())
            .collect(),
    )
}

/// Each PHP site file of the engine with the account it runs as and the PHP settings of its sites.
fn site_files(
    settings: &ServerSettingsRecord,
    accounts: &[Account],
    domains: &[DomainRecord],
) -> BTreeMap<String, (String, Vec<xpanel_os::PhpSettings>)> {
    let users: BTreeMap<&str, &str> = accounts
        .iter()
        .filter(|a| a.status != AccountStatus::Terminating)
        .map(|a| (a.id.as_str(), a.username.as_str()))
        .collect();
    let mut files = BTreeMap::<String, (String, Vec<_>)>::new();
    domains
        .iter()
        .filter(|d| d.site_type == SiteType::Php)
        .filter_map(|d| {
            let user = *users.get(d.account_id.as_str())?;
            let site = crate::compiler::to_os_domain(d);
            let handler = crate::compiler::served_php_handler(settings.engine, site.php.handler);
            let path = match settings.engine {
                Engine::Openlitespeed => {
                    format!("/usr/local/lsws/conf/vhosts/{}/vhconf.conf", site.name)
                }
                Engine::Apache if handler == PhpHandler::Fpm => {
                    xpanel_os::account_config::fpm_pool(user, &site.php.version)
                }
                Engine::Apache => return None,
            };
            Some((path, user, site.php))
        })
        .for_each(|(path, user, php)| {
            let file = files.entry(path).or_insert((user.to_owned(), Vec::new()));
            file.1.push(php);
        });
    files
}

/// Whether every PHP site file on the host disables exactly the list and what its sites' old server
/// kept from them, less its account's own exceptions.
pub fn observe(
    settings: &ServerSettingsRecord,
    accounts: &[Account],
    domains: &[DomainRecord],
    disabled: &[String],
    read: impl Fn(&str) -> Option<String>,
) -> Value {
    let (mut files, mut matching) = (0usize, 0usize);
    for (path, (user, sites)) in site_files(settings, accounts, domains) {
        let text = read(&path);
        let found = text.as_deref().map(rendered);
        // A suspended site's virtual host runs no PHP, so it has no list to compare.
        if found == Some(None) {
            continue;
        }
        files += 1;
        let freed = |f: &str| {
            settings
                .php_function_exceptions
                .iter()
                .any(|e| e.account == user && e.functions.iter().any(|x| x == f))
        };
        let own = crate::compiler::pool_disabled_functions(sites.iter());
        let expected: BTreeSet<&str> = DANGEROUS_FUNCTIONS
            .iter()
            .copied()
            .filter(|f| {
                php_function_switch(f).is_some_and(|s| {
                    (disabled.iter().any(|d| d == s) || own.iter().any(|d| d == f)) && !freed(s)
                })
            })
            .collect();
        matching += usize::from(found == Some(Some(expected)));
    }
    json!({
        "application": if files == 0 { "no_sites" } else if files == matching { "applied" } else { "drift" },
        "files": files,
        "matching": matching,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_switchable_functions_are_accepted_once_each() {
        assert_eq!(
            parse(&json!(["system", "exec"])).unwrap(),
            ["exec", "system"]
        );
        assert!(parse(&json!([])).unwrap().is_empty());
        for bad in [
            json!(["pcntl_fork"]),
            json!(["strlen"]),
            json!(["exec", "exec"]),
            json!("exec"),
            json!(null),
        ] {
            assert!(parse(&bad).is_err(), "{bad}");
        }
        for (name, fixed) in [("pcntl_fork", true), ("exec", false), ("proc_close", false)] {
            assert_eq!(always_disabled().contains(&name), fixed, "{name}");
        }
    }

    #[test]
    fn a_list_older_than_a_switch_leaves_its_function_off() {
        let dir = crate::test_dir::TestDir::new("xpanel-php-functions");
        let file = dir.join("server/security-tools/php-functions.json");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let read_back = |list: Value| {
            std::fs::write(&file, list.to_string()).unwrap();
            read(&dir).unwrap().unwrap()
        };
        assert_eq!(
            read_back(json!({ "disabled": ["exec"] })),
            ["exec", "putenv", "symlink", "link"]
        );
        let chosen = ["exec".to_owned(), "link".to_owned()];
        assert_eq!(read_back(saved(&chosen)), chosen);
        // Everything freed is a choice too.
        assert!(read_back(saved(&[])).is_empty());
    }

    #[test]
    fn the_applied_state_comes_from_the_rendered_site_files() {
        let settings: ServerSettingsRecord = serde_json::from_value(json!({
            "hostname": "srv.example.test", "engine": "apache", "apacheMpm": "prefork",
            "phpFunctionExceptions": [{ "account": "bob", "functions": ["exec"] }],
        }))
        .unwrap();
        let account = |id: &str, user: &str| -> Account {
            serde_json::from_value(json!({
                "id": id, "username": user, "uid": 1001, "gid": 1001, "home": format!("/home/{user}"),
                "primaryDomain": format!("{user}.test"), "planId": "p", "ownerId": null, "status": "active",
                "suspendReason": null, "contactEmail": "a@a.test", "ipv4": "192.0.2.1",
                "shell": "none", "createdAt": "2026-12-01T00:00:00Z"
            }))
            .unwrap()
        };
        let domain = |id: &str, name: &str| -> DomainRecord {
            serde_json::from_value(json!({
                "id": name, "accountId": id, "name": name, "kind": "primary",
                "docRoot": "/home/x/public_html", "siteType": "php",
                "php": { "version": "8.3", "handler": "fpm" }
            }))
            .unwrap()
        };
        let accounts = [account("a", "alice"), account("b", "bob")];
        let domains = [domain("a", "alice.test"), domain("b", "bob.test")];
        let disabled = vec!["exec".to_owned(), "system".to_owned()];
        let view = |alice: &'static str, bob: &'static str| {
            observe(&settings, &accounts, &domains, &disabled, |path| {
                let text = if path.contains("/alice/") { alice } else { bob };
                (!text.is_empty()).then(|| text.to_owned())
            })
        };
        let line = "php_admin_value[disable_functions] = \"exec,system,pcntl_fork\"\n";
        let without_exec = "php_admin_value[disable_functions] = \"system,pcntl_fork\"\n";
        assert_eq!(view(line, without_exec)["application"], "applied");
        assert_eq!(view(line, line)["application"], "drift");
        assert_eq!(view(line, "")["matching"], 1);
        // The old server kept a function from a site that every site may call here.
        let mut own = [domain("a", "alice.test")];
        own[0].php.as_mut().unwrap().disabled_functions = vec!["popen".to_owned()];
        let line = "php_admin_value[disable_functions] = \"exec,system,pcntl_fork,popen\"\n";
        let seen = |line: &str| {
            let read = |_: &str| Some(line.to_owned());
            observe(&settings, &accounts[..1], &own, &disabled, read)["application"].clone()
        };
        assert_eq!(seen(line), "applied");
        assert_eq!(seen(&line.replace(",popen", "")), "drift");
        // `proc_open` is allowed, and a file of an older release still keeps its companions off.
        let closed = "php_admin_value[disable_functions] = \"exec,system,proc_close,pcntl_fork\"\n";
        assert_eq!(view(closed, without_exec)["matching"], 1);
        assert_eq!(
            observe(&settings, &accounts, &[], &disabled, |_| None)["application"],
            "no_sites"
        );
    }
}
