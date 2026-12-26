//! Account health host checks for a bounded batch of saved accounts: the system user, the home
//! directory, disk usage against the plan, the mailbox directories and the PHP runtime of each
//! PHP site. A read that fails is `unavailable`, never `ok`. The API grades the checks saved
//! state answers alone and pages the accounts; the check ids and reasons are the ones the
//! Account health page reads.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;

use serde_json::{Value, json};
use xpanel_core::{Limit, PhpHandler, SiteType};

use crate::account_units::UnitFailure;
use crate::host_info::QuotaUsageRead;
use crate::ports::AccountRecord;
use crate::routes::AgentAppState;

/// One health request reads at most this many accounts; the API sends batches of this size.
pub const MAX_HEALTH_ACCOUNTS: usize = 50;
const MAX_ITEMS: usize = 25;
const PASSWD: &str = "/etc/passwd";
const MIB: u64 = 1024 * 1024;

/// What a directory check needs from `lstat`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirStat {
    pub dir: bool,
    pub uid: u32,
    pub gid: u32,
    pub mode: u32,
}

fn lstat(path: &str) -> Result<DirStat, ErrorKind> {
    std::fs::symlink_metadata(path)
        .map(|m| DirStat {
            dir: m.file_type().is_dir(),
            uid: m.uid(),
            gid: m.gid(),
            mode: m.mode(),
        })
        .map_err(|e| e.kind())
}

fn check(id: &str, state: &str, reason: &str, evidence: &str) -> Value {
    json!({ "id": id, "state": state, "reason": reason, "evidence": evidence })
}

fn item(name: &str, state: &str, reason: &str, evidence: &str) -> Value {
    json!({ "name": name, "state": state, "reason": reason, "evidence": evidence })
}

fn rank(state: &str) -> u8 {
    match state {
        "problem" => 0,
        "unavailable" => 1,
        _ => 2,
    }
}

/// The worst item decides the check; reasons are `<id>_ok`, `<id>_problem` or `<id>_unread`.
fn listed(id: &str, mut items: Vec<Value>, evidence: &str) -> Value {
    items.sort_by(|a, b| {
        let s = |v: &Value| rank(v["state"].as_str().unwrap_or_default());
        s(a).cmp(&s(b))
            .then_with(|| a["name"].as_str().cmp(&b["name"].as_str()))
    });
    let state = items
        .first()
        .and_then(|i| i["state"].as_str())
        .unwrap_or("ok")
        .to_owned();
    let word = match state.as_str() {
        "unavailable" => "unread",
        s => s,
    };
    let omitted = items.len().saturating_sub(MAX_ITEMS);
    items.truncate(MAX_ITEMS);
    let mut c = check(id, &state, &format!("{id}_{word}"), evidence);
    c["items"] = Value::Array(items);
    c["omitted"] = json!(omitted);
    c
}

pub fn system_user_check(acc: &AccountRecord, passwd: Option<&str>) -> Value {
    let a = &acc.account;
    let saved = format!("saved uid={} gid={} home={}", a.uid, a.gid, a.home);
    let Some(passwd) = passwd else {
        return check(
            "system-user",
            "unavailable",
            "passwd_unread",
            "/etc/passwd could not be read",
        );
    };
    let entry = passwd
        .lines()
        .map(|l| l.split(':').collect::<Vec<_>>())
        .find(|f| f.len() >= 7 && f[0] == a.username);
    match entry {
        None => check(
            "system-user",
            "problem",
            "system_user_missing",
            &format!("{saved}; /etc/passwd has no entry"),
        ),
        Some(f) if f[2] == a.uid.to_string() && f[3] == a.gid.to_string() && f[5] == a.home => {
            check("system-user", "ok", "system_user_ok", &saved)
        }
        Some(f) => check(
            "system-user",
            "problem",
            "system_user_mismatch",
            &format!("{saved}; host uid={} gid={} home={}", f[2], f[3], f[5]),
        ),
    }
}

pub fn home_check(acc: &AccountRecord, stat: Result<DirStat, ErrorKind>) -> Value {
    let a = &acc.account;
    let s = match stat {
        Err(ErrorKind::NotFound) => {
            return check(
                "home",
                "problem",
                "home_missing",
                &format!("{} does not exist", a.home),
            );
        }
        Err(kind) => {
            return check(
                "home",
                "unavailable",
                "home_unread",
                &format!("{} could not be read: {kind}", a.home),
            );
        }
        Ok(s) => s,
    };
    let evidence = format!(
        "{} uid={} gid={} mode={:o}",
        a.home,
        s.uid,
        s.gid,
        s.mode & 0o7777
    );
    let (state, reason) = if !s.dir {
        ("problem", "home_not_directory")
    } else if s.uid != a.uid || s.gid != a.gid {
        ("problem", "home_owner")
    } else if s.mode & 0o002 != 0 {
        ("problem", "home_world_writable")
    } else {
        ("ok", "home_ok")
    };
    check("home", state, reason, &evidence)
}

/// `limit` is the account's effective disk limit, `None` when its plan is not saved.
pub fn disk_check(username: &str, limit: Option<Limit>, usage: &QuotaUsageRead) -> Value {
    let Some(limit) = limit else {
        return check(
            "disk",
            "unavailable",
            "limit_unknown",
            "the account plan is not saved",
        );
    };
    if let (Limit::Bounded(mb), Some(false)) = (limit, usage.enforced) {
        return check(
            "disk",
            "problem",
            "limit_not_in_force",
            &format!("limit={mb} MiB; the filesystem enforces no user quota"),
        );
    }
    if usage.state != "read" {
        let why = usage.reason.as_deref().unwrap_or("quota_unavailable");
        return check(
            "disk",
            "unavailable",
            "usage_unread",
            &format!("repquota: {why}"),
        );
    }
    // repquota lists the users that own blocks; an account home always does.
    let Some(used) = usage
        .users
        .iter()
        .find(|u| u.username == username)
        .map(|u| u.used_bytes)
    else {
        return check(
            "disk",
            "unavailable",
            "usage_not_listed",
            "repquota does not list the account",
        );
    };
    let used_mib = used.div_ceil(MIB);
    match limit {
        Limit::Unlimited => check(
            "disk",
            "ok",
            "disk_unlimited",
            &format!("used={used_mib} MiB; limit=unlimited"),
        ),
        Limit::Bounded(mb) => {
            let evidence = format!("used={used_mib} MiB; limit={mb} MiB");
            if used > mb.saturating_mul(MIB) {
                check("disk", "problem", "over_quota", &evidence)
            } else {
                check("disk", "ok", "disk_ok", &evidence)
            }
        }
    }
}

/// Each mailbox address with the `lstat` of its Maildir. Dovecot creates a Maildir on its first
/// delivery, so one not created yet is not a problem.
pub fn mailboxes_check(
    acc: &AccountRecord,
    mailboxes: &[(String, Result<DirStat, ErrorKind>)],
) -> Value {
    let a = &acc.account;
    if mailboxes.is_empty() {
        return check("mailboxes", "ok", "mailboxes_none", "0 saved mailboxes");
    }
    let items = mailboxes
        .iter()
        .map(|(address, stat)| match stat {
            Err(ErrorKind::NotFound) => item(
                address,
                "ok",
                "maildir_not_created",
                "created on first delivery",
            ),
            Err(kind) => item(address, "unavailable", "maildir_unread", &kind.to_string()),
            Ok(s) => {
                let evidence = format!("uid={} gid={}", s.uid, s.gid);
                if !s.dir {
                    item(address, "problem", "maildir_not_directory", &evidence)
                } else if s.uid != a.uid || s.gid != a.gid {
                    item(address, "problem", "maildir_owner", &evidence)
                } else {
                    item(address, "ok", "maildir_ok", &evidence)
                }
            }
        })
        .collect();
    listed(
        "mailboxes",
        items,
        &format!("{} saved mailboxes under {}/mail", mailboxes.len(), a.home),
    )
}

/// Each PHP site with its handler, version and the `stat` of that runtime's binary (`None` when
/// the version has no binary on this host family).
pub struct PhpSite {
    pub domain: String,
    pub handler: PhpHandler,
    pub version: String,
    pub binary: Option<(String, Result<(), ErrorKind>)>,
}

/// The binary a site's saved handler and version run on, with its `stat`; `None` when this host
/// family has no such runtime.
pub(crate) fn php_runtime(
    profile: &xpanel_os::XpanelOsProfile,
    php: &crate::ports::DomainPhpConfig,
) -> Option<(String, Result<(), ErrorKind>)> {
    let binary = match php.handler {
        PhpHandler::Fpm => profile.php_fpm_binary(&php.version),
        PhpHandler::Cgi | PhpHandler::Suphp => profile.php_cgi_binary(&php.version),
        PhpHandler::Lsphp => profile.lsphp_binary(&php.version),
    }
    .ok()?;
    let found = std::fs::metadata(&binary).map(|_| ()).map_err(|e| e.kind());
    Some((binary, found))
}

pub fn php_check(sites: &[PhpSite]) -> Value {
    if sites.is_empty() {
        return check("php", "ok", "php_none", "0 PHP sites");
    }
    let items = sites
        .iter()
        .map(|s| {
            let handler = serde_json::to_value(s.handler)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default();
            let at = |bin: &str| format!("PHP {} {handler}: {bin}", s.version);
            match &s.binary {
                None => item(
                    &s.domain,
                    "problem",
                    "php_version_unsupported",
                    &format!("PHP {} {handler}", s.version),
                ),
                Some((bin, Ok(()))) => item(&s.domain, "ok", "php_installed", &at(bin)),
                Some((bin, Err(ErrorKind::NotFound))) => {
                    item(&s.domain, "problem", "php_version_missing", &at(bin))
                }
                Some((bin, Err(_))) => item(&s.domain, "unavailable", "php_unread", &at(bin)),
            }
        })
        .collect();
    listed("php", items, &format!("{} PHP sites", sites.len()))
}

/// The units of the account that do not run; `None` when systemd did not answer.
pub fn services_check(username: &str, failing: Option<&[UnitFailure]>) -> Value {
    let Some(failing) = failing else {
        return check(
            "services",
            "unavailable",
            "services_unread",
            "systemctl did not answer",
        );
    };
    let items: Vec<Value> = failing
        .iter()
        .filter(|f| f.username == username)
        .map(|f| {
            let reason = if f.settings {
                "settings_refused"
            } else if f.is_path() {
                "folder_blocked"
            } else {
                "service_failed"
            };
            item(&f.unit, "problem", reason, &f.message)
        })
        .collect();
    let evidence: Vec<&str> = items
        .iter()
        .take(MAX_ITEMS)
        .filter_map(|i| i["evidence"].as_str())
        .collect();
    let evidence = evidence.join("\n");
    listed("services", items, &evidence)
}

/// The host checks of the named saved accounts, in request order; an account no longer saved is
/// left out, as the API's batch is read from the same state.
pub async fn evaluate(st: &AgentAppState, names: &[String]) -> xpanel_core::Result<Value> {
    let passwd = std::fs::read_to_string(PASSWD).ok();
    let profile = xpanel_os::profile_for_supported_os(&st.os).ok();
    let failing = crate::account_units::read(&st.executor, st.store.root_dir()).await;
    let mut usage_by_parent: BTreeMap<String, QuotaUsageRead> = BTreeMap::new();
    let mut rows = Vec::with_capacity(names.len());
    for name in names {
        let Some(acc) = st.store.get_account_by_username(name)? else {
            continue;
        };
        let a = &acc.account;
        let limit = st
            .store
            .get_plan(&a.plan_id)?
            .map(|plan| acc.effective_resources(&plan).disk_mb);
        // Homes share a filesystem per parent folder; repquota reads each once.
        let parent = a.home.rsplit_once('/').map_or("/", |(p, _)| p).to_owned();
        if !usage_by_parent.contains_key(&parent) {
            let usage = crate::host_info::read_quota_usage(&st.executor, &a.home).await;
            usage_by_parent.insert(parent.clone(), usage);
        }
        let domains = st.store.list_domains(Some(&a.id))?;
        let domain_names: BTreeMap<&str, &str> = domains
            .iter()
            .map(|d| (d.id.as_str(), d.name.as_str()))
            .collect();
        let mailboxes: Vec<(String, Result<DirStat, ErrorKind>)> = st
            .store
            .list_service_users(&a.id)?
            .into_iter()
            .filter(|u| u.services.email)
            .filter_map(|u| {
                let (local, domain) = match (&u.local_part, &u.domain_id) {
                    (Some(l), Some(d)) => (l.clone(), domain_names.get(d.as_str())?.to_string()),
                    _ => {
                        let (l, d) = u.login.split_once('@')?;
                        (l.to_owned(), d.to_owned())
                    }
                };
                let stat = lstat(&format!("{}/mail/{domain}/{local}", a.home));
                Some((format!("{local}@{domain}"), stat))
            })
            .collect();
        let sites: Vec<PhpSite> = domains
            .iter()
            .filter(|d| d.site_type == SiteType::Php)
            .filter_map(|d| {
                let php = d.php.as_ref()?;
                let binary = profile.as_ref().and_then(|p| php_runtime(p, php));
                Some(PhpSite {
                    domain: d.name.clone(),
                    handler: php.handler,
                    version: php.version.clone(),
                    binary,
                })
            })
            .collect();
        let usage = &usage_by_parent[&parent];
        rows.push(json!({
            "username": a.username,
            "checks": [
                disk_check(&a.username, limit, usage),
                system_user_check(&acc, passwd.as_deref()),
                home_check(&acc, lstat(&a.home)),
                mailboxes_check(&acc, &mailboxes),
                php_check(&sites),
                services_check(&a.username, failing.as_deref()),
            ],
        }));
    }
    Ok(json!({ "accounts": rows }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_info::QuotaUserRow;

    fn account() -> AccountRecord {
        serde_json::from_value(json!({
            "id": "acc-1", "username": "alice", "uid": 1001, "gid": 1001, "home": "/home/alice",
            "primaryDomain": "alice.test", "planId": "plan-1", "ownerId": null, "status": "active",
            "suspendReason": null, "contactEmail": "a@alice.test", "ipv4": "192.0.2.1",
            "shell": "none", "createdAt": "2026-01-01T00:00:00Z"
        }))
        .unwrap()
    }

    fn dir(uid: u32, mode: u32) -> Result<DirStat, ErrorKind> {
        Ok(DirStat {
            dir: true,
            uid,
            gid: 1001,
            mode,
        })
    }

    #[test]
    fn a_unit_that_does_not_run_is_a_problem_of_its_own_account() {
        let failing = [
            UnitFailure {
                username: "bob".to_owned(),
                unit: "xpanel-ctr-bob-web.service".to_owned(),
                message: "no such image".to_owned(),
                file: false,
                settings: false,
            },
            UnitFailure::of_settings(
                "/etc/xpanel/accounts/carol/nginx/site.conf",
                "carol",
                "the site carol.example: a deny rule",
            ),
        ];
        let verdict = |user: &str, failing: Option<&[UnitFailure]>| {
            let c = services_check(user, failing);
            (
                c["reason"].as_str().unwrap().to_owned(),
                c["evidence"].as_str().unwrap().to_owned(),
            )
        };
        assert_eq!(
            verdict("bob", Some(&failing)),
            ("services_problem".to_owned(), "no such image".to_owned())
        );
        let carol = services_check("carol", Some(&failing));
        assert_eq!(carol["items"][0]["reason"], "settings_refused", "{carol}");
        assert_eq!(verdict("alice", Some(&failing)).0, "services_ok");
        assert_eq!(verdict("alice", None).0, "services_unread");
    }

    #[test]
    fn identity_and_home_are_graded_from_host_reads() {
        let acc = account();
        let ok = "root:x:0:0::/root:/bin/bash\nalice:x:1001:1001::/home/alice:/bin/false\n";
        assert_eq!(
            system_user_check(&acc, Some(ok))["reason"],
            "system_user_ok"
        );
        let moved = "alice:x:1001:1001::/srv/alice:/bin/false\n";
        let c = system_user_check(&acc, Some(moved));
        assert_eq!(
            (c["state"].as_str(), c["reason"].as_str()),
            (Some("problem"), Some("system_user_mismatch"))
        );
        assert_eq!(
            system_user_check(&acc, Some("root:x:0:0::/root:/bin/sh"))["reason"],
            "system_user_missing"
        );
        assert_eq!(system_user_check(&acc, None)["state"], "unavailable");

        assert_eq!(home_check(&acc, dir(1001, 0o40750))["reason"], "home_ok");
        assert_eq!(home_check(&acc, dir(0, 0o40750))["reason"], "home_owner");
        assert_eq!(
            home_check(&acc, dir(1001, 0o40777))["reason"],
            "home_world_writable"
        );
        assert_eq!(
            home_check(&acc, Err(ErrorKind::NotFound))["reason"],
            "home_missing"
        );
        assert_eq!(
            home_check(&acc, Err(ErrorKind::PermissionDenied))["state"],
            "unavailable"
        );
    }

    #[test]
    fn disk_is_graded_against_the_effective_limit_and_never_guessed() {
        let read = |used| QuotaUsageRead {
            state: "read".into(),
            reason: None,
            observed_at: String::new(),
            enforced: Some(true),
            users: vec![QuotaUserRow {
                username: "alice".into(),
                used_bytes: used,
            }],
        };
        let over = disk_check("alice", Some(Limit::Bounded(10)), &read(11 * MIB));
        assert_eq!(
            (over["state"].as_str(), over["reason"].as_str()),
            (Some("problem"), Some("over_quota"))
        );
        assert_eq!(
            disk_check("alice", Some(Limit::Bounded(10)), &read(MIB))["reason"],
            "disk_ok"
        );
        assert_eq!(
            disk_check("alice", Some(Limit::Unlimited), &read(MIB))["reason"],
            "disk_unlimited"
        );
        assert_eq!(
            disk_check("bob", Some(Limit::Bounded(10)), &read(MIB))["reason"],
            "usage_not_listed"
        );
        assert_eq!(
            disk_check("alice", None, &read(MIB))["reason"],
            "limit_unknown"
        );
        let unread = QuotaUsageRead {
            state: "unavailable".into(),
            reason: Some("quota_unavailable".into()),
            observed_at: String::new(),
            enforced: None,
            users: Vec::new(),
        };
        assert_eq!(
            disk_check("alice", Some(Limit::Bounded(10)), &unread)["state"],
            "unavailable"
        );
        // The report can still be read there, but nothing stops the account at its limit.
        let mut off = read(MIB);
        off.enforced = Some(false);
        let held = |limit| disk_check("alice", Some(limit), &off);
        assert_eq!(held(Limit::Bounded(10))["reason"], "limit_not_in_force");
        assert_eq!(held(Limit::Unlimited)["reason"], "disk_unlimited");
    }

    #[test]
    fn mailboxes_and_php_sites_list_the_worst_item_first() {
        let acc = account();
        let boxes = vec![
            ("info@alice.test".to_owned(), Err(ErrorKind::NotFound)),
            ("sales@alice.test".to_owned(), dir(0, 0o40700)),
            (
                "ops@alice.test".to_owned(),
                Err(ErrorKind::PermissionDenied),
            ),
        ];
        let c = mailboxes_check(&acc, &boxes);
        assert_eq!(
            (c["state"].as_str(), c["reason"].as_str()),
            (Some("problem"), Some("mailboxes_problem"))
        );
        assert_eq!(c["items"][0]["reason"], "maildir_owner");
        assert_eq!(c["items"][1]["state"], "unavailable");
        assert_eq!(c["items"][2]["reason"], "maildir_not_created");
        assert_eq!(mailboxes_check(&acc, &[])["reason"], "mailboxes_none");

        let site = |binary| PhpSite {
            domain: "alice.test".into(),
            handler: PhpHandler::Fpm,
            version: "8.3".into(),
            binary,
        };
        let bin = "/usr/sbin/php-fpm8.3".to_owned();
        assert_eq!(
            php_check(&[site(Some((bin.clone(), Ok(()))))])["reason"],
            "php_ok"
        );
        let missing = php_check(&[site(Some((bin, Err(ErrorKind::NotFound))))]);
        assert_eq!(missing["items"][0]["reason"], "php_version_missing");
        assert_eq!(php_check(&[site(None)])["state"], "problem");
        assert_eq!(php_check(&[])["reason"], "php_none");
    }
}
