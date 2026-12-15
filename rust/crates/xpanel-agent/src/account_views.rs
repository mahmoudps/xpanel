//! Canonical JSON response builders for `xpanel-agent` account & host endpoints.

use std::path::Path;

use serde_json::{Value, json};
use xpanel_core::Limit;

use crate::crypto_util::sha256_hex;
use crate::ports::{AccountRecord, PlanRecord, now_iso_millis_utc};
use crate::state_store::FileDesiredStateStore;

fn limit_to_json(limit: Limit) -> Value {
    match limit {
        Limit::Unlimited => json!("unlimited"),
        Limit::Bounded(n) => json!(n),
    }
}

/// Canonical payload for `/accounts/{username}/resources/live` (`LiveResourcesSnapshot`).
pub fn build_account_live_resources(
    store: &FileDesiredStateStore,
    acc: &AccountRecord,
    plan: Option<&PlanRecord>,
    raw_live: &Value,
) -> Value {
    let domains = store
        .list_domains(Some(&acc.account.id))
        .unwrap_or_default();
    let addon_domains = domains
        .iter()
        .filter(|d| format!("{:?}", d.kind).eq_ignore_ascii_case("addon"))
        .count();
    let mailboxes = store
        .list_service_users(&acc.account.id)
        .unwrap_or_default()
        .into_iter()
        .filter(|u| u.services.email)
        .count();
    let dbs = store
        .list_databases(&acc.account.id)
        .unwrap_or_default()
        .len();
    let plan_obj = plan.map(|p| {
        let eff = acc.effective_resources(p);
        json!({
            "name": p.name,
            "resources": {
                "diskMb": limit_to_json(eff.disk_mb),
                "bandwidthMbMonth": limit_to_json(eff.bandwidth_mb_month),
                "ioReadBps": limit_to_json(eff.io_read_bps),
                "ioWriteBps": limit_to_json(eff.io_write_bps),
                "ioReadIops": limit_to_json(eff.io_read_iops),
                "ioWriteIops": limit_to_json(eff.io_write_iops),
                "memoryMb": limit_to_json(eff.memory_mb),
                "maxProcesses": limit_to_json(eff.max_processes),
                "cpuPercent": limit_to_json(eff.cpu_percent),
                "phpWorkers": limit_to_json(p.caps.php_workers),
            },
            "caps": {
                "addonDomains": limit_to_json(p.caps.addon_domains),
                "subdomains": limit_to_json(p.caps.subdomains),
                "aliases": limit_to_json(p.caps.alias_domains),
                "mailboxes": limit_to_json(p.caps.mailboxes),
                "databases": limit_to_json(p.caps.databases),
                "ftpAccounts": limit_to_json(p.caps.ftp_accounts),
            },
        })
    });
    let usage = raw_live.get("usage").cloned().unwrap_or(Value::Null);
    json!({
        "observedAt": raw_live.get("observedAt").cloned().unwrap_or_else(|| json!(now_iso_millis_utc())),
        "state": if usage.is_null() { "unavailable" } else { "read" },
        "account": {
            "username": acc.account.username,
            "primaryDomain": acc.account.primary_domain,
            "configuredSlice": format!("xpanel-acct-{}.slice", acc.account.uid),
        },
        "plan": plan_obj,
        "usage": usage,
        "counts": {
            "addonDomains": addon_domains,
            "mailboxes": mailboxes,
            "mariadbDatabases": dbs,
        },
        "slice": raw_live.get("slice").cloned().unwrap_or(Value::Null),
        "limits": raw_live.get("limits").cloned().unwrap_or(Value::Null),
    })
}

/// Canonical payload for `/accounts/{username}/server-information` (`ServerInformationPayload`).
pub fn build_account_server_info(
    store: &FileDesiredStateStore,
    acc: &AccountRecord,
    os_id: &str,
    info: &Value,
) -> Value {
    let plan_name = store
        .get_plan(&acc.account.plan_id)
        .ok()
        .flatten()
        .map(|p| p.name)
        .unwrap_or_else(|| acc.account.plan_id.clone());
    let os_rel = read_os_release();
    let hostname = std::fs::read_to_string("/etc/hostname")
        .map(|s| s.trim().to_owned())
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "localhost".to_owned());
    let versions = info.get("version");
    json!({
        "context": { "accountId": acc.account.id },
        "plan": plan_name,
        "hostname": hostname,
        "panelVersion": env!("CARGO_PKG_VERSION"),
        "os": {
            "id": os_rel.0.unwrap_or_else(|| os_id.to_owned()),
            "version": os_rel.1.unwrap_or_default(),
            "arch": std::env::consts::ARCH,
            "kernel": read_kernel_release(),
        },
        "primaryDomain": acc.account.primary_domain,
        "versions": {
            "nginx": versions.and_then(|v| v.get("nginx")).cloned().unwrap_or(Value::Null),
            "apache": versions.and_then(|v| v.get("apache")).cloned().unwrap_or(Value::Null),
            "mariadb": versions.and_then(|v| v.get("mariadb")).cloned().unwrap_or(Value::Null),
            "postgresql": versions.and_then(|v| v.get("postgresql")).cloned().unwrap_or(Value::Null),
            "perl": Value::Null,
            "python": Value::Null,
        },
        "paths": {
            "sendmail": "/usr/sbin/sendmail",
            "perl": "/usr/bin/perl",
        },
        "services": [],
        "username": acc.account.username,
        "observedAt": now_iso_millis_utc(),
    })
}

fn read_os_release() -> (Option<String>, Option<String>) {
    let Ok(raw) = std::fs::read_to_string("/etc/os-release") else {
        return (None, None);
    };
    let mut id = None;
    let mut ver = None;
    for line in raw.lines() {
        if let Some((k, v)) = line.split_once('=') {
            let clean = v.trim().trim_matches('"').to_owned();
            if k.trim() == "ID" {
                id = Some(clean);
            } else if k.trim() == "VERSION_ID" {
                ver = Some(clean);
            }
        }
    }
    (id, ver)
}

fn read_kernel_release() -> String {
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| s.trim().to_owned())
        .unwrap_or_else(|_| "linux".to_owned())
}

/// Canonical payload for `/accounts/{username}/pgp` (`PgpView`).
pub fn build_account_pgp_view(store: &FileDesiredStateStore, acc: &AccountRecord) -> Value {
    let mailboxes: Vec<String> = store
        .list_service_users(&acc.account.id)
        .unwrap_or_default()
        .into_iter()
        .filter(|u| u.services.email)
        .map(|u| u.login)
        .collect();
    let rev = sha256_hex(format!("pgp:{}", acc.account.id).as_bytes());
    let has_gpg = Path::new("/usr/bin/gpg").exists();
    json!({
        "revision": rev,
        "keys": [],
        "mailboxes": mailboxes,
        "capabilities": {
            "generate": has_gpg,
            "import": has_gpg,
            "export": has_gpg,
            "delete": has_gpg,
        },
        "username": acc.account.username,
        "gpgPresent": has_gpg,
    })
}

/// Canonical payload for `/accounts/{username}/website-backups` (`WebsiteBackupView`).
pub fn build_account_website_backups(
    store: &FileDesiredStateStore,
    acc: &AccountRecord,
    archives: &[crate::backups::AccountBackupArchive],
) -> Value {
    let domains: Vec<Value> = store
        .list_domains(Some(&acc.account.id))
        .unwrap_or_default()
        .into_iter()
        .map(|d| json!({ "id": d.id, "name": d.name }))
        .collect();
    let databases: Vec<String> = store
        .list_databases(&acc.account.id)
        .unwrap_or_default()
        .into_iter()
        .map(|d| d.name)
        .collect();
    json!({
        "domains": domains,
        "databases": databases,
        "contactEmail": acc.account.contact_email,
        "job": Value::Null,
        "selected": Value::Null,
        "backups": archives,
    })
}

/// Canonical payload for `/accounts/{username}/database-insights` (`DatabaseInsightsResponse`).
pub fn build_account_db_insights(store: &FileDesiredStateStore, acc: &AccountRecord) -> Value {
    let dbs = store.list_databases(&acc.account.id).unwrap_or_default();
    let users: Vec<_> = store
        .read_snapshot()
        .map(|s| s.database_users)
        .unwrap_or_default()
        .into_iter()
        .filter(|u| u.account_id == acc.account.id)
        .collect();
    let db_rows: Vec<Value> = dbs
        .iter()
        .map(|d| {
            json!({
                "name": d.name,
                "server": Value::Null,
                "tables": Value::Null,
            })
        })
        .collect();
    let user_rows: Vec<Value> = users
        .iter()
        .map(|u| {
            json!({
                "name": u.name,
                "server": Value::Null,
                "hosts": Value::Null,
            })
        })
        .collect();
    json!({
        "context": {
            "accountId": acc.account.id,
            "username": acc.account.username,
        },
        "state": "unavailable",
        "observedAt": now_iso_millis_utc(),
        "limits": {
            "maxDatabases": 100,
            "maxUsers": 100,
            "tablesPerDatabase": 200,
        },
        "omitted": { "databases": 0, "users": 0 },
        "databases": db_rows,
        "users": user_rows,
    })
}

/// Canonical payload for `/accounts/{username}/site-publisher/{domainId}` (`SitePublisherView`).
pub fn build_site_publisher_view(
    store: &FileDesiredStateStore,
    acc: &AccountRecord,
    domain_id: &str,
) -> Value {
    let dom = store
        .list_domains(Some(&acc.account.id))
        .unwrap_or_default()
        .into_iter()
        .find(|d| d.id == domain_id);
    let dom_name = dom
        .as_ref()
        .map(|d| d.name.clone())
        .unwrap_or_else(|| acc.account.primary_domain.clone());
    let path = dom
        .as_ref()
        .map(|d| d.doc_root.clone())
        .unwrap_or_else(|| format!("{}/public_html", acc.account.home));
    let rev = sha256_hex(format!("pub:{domain_id}").as_bytes());
    json!({
        "context": {
            "accountId": acc.account.id,
            "domainId": domain_id,
            "domainName": dom_name,
            "path": path,
        },
        "revision": rev,
        "files": [],
        "recovery": { "status": "none", "createdAt": Value::Null },
        "capabilities": { "canPublish": false, "canRollback": false },
        "application": { "status": "read", "nativeQualified": false },
    })
}

/// Canonical payload for `/accounts/{username}/traffic-monitor` (`TrafficMonitorView`).
pub fn build_account_traffic_view(store: &FileDesiredStateStore, acc: &AccountRecord) -> Value {
    let domains: Vec<String> = store
        .list_domains(Some(&acc.account.id))
        .unwrap_or_default()
        .into_iter()
        .map(|d| d.name)
        .collect();
    let rev = sha256_hex(format!("traffic:{}", acc.account.id).as_bytes());
    json!({
        "context": {
            "username": acc.account.username,
            "domain": domains.first().cloned(),
            "domains": domains,
        },
        "state": "read",
        "observedAt": now_iso_millis_utc(),
        "summary": Value::Null,
        "dailyVisitors": [],
        "recentRequests": [],
        "topUserAgents": [],
        "topClientIps": [],
        "ipBlocker": { "available": false, "revision": rev, "blockedCount": 0 },
    })
}

fn parse_combined_access_line(line: &str, host: &str) -> Option<Value> {
    let (before_time, rest) = line.split_once(" [")?;
    let ip = before_time.split_whitespace().next()?;
    let (time, after_time) = rest.split_once("] \"")?;
    let (req, after_req) = after_time.split_once('"')?;
    let mut req_parts = req.split_whitespace();
    let method = req_parts.next()?;
    let uri = req_parts.next()?;
    let mut tail_parts = after_req.split_whitespace();
    let status: u16 = tail_parts.next()?.parse().ok()?;
    let bytes: u64 = tail_parts.next()?.parse().ok()?;
    let mut quoted = after_req.split('"');
    let _ = quoted.next();
    let referer = quoted.next().unwrap_or("-");
    let _ = quoted.next();
    let agent = quoted.next().unwrap_or("-");
    Some(json!({
        "time": time,
        "host": host,
        "ip": ip,
        "method": method,
        "uri": uri,
        "status": status,
        "bytes": bytes,
        "referer": referer,
        "agent": agent,
    }))
}

fn parse_error_log_line(line: &str) -> Value {
    if let Some((prefix, msg)) = line.split_once("] ")
        && let Some((ts, lvl)) = prefix.split_once(" [")
    {
        return json!({
            "time": ts.trim(),
            "level": lvl.trim(),
            "message": msg.trim(),
        });
    }
    json!({
        "time": Value::Null,
        "level": Value::Null,
        "message": line,
    })
}

/// Canonical payload for `/accounts/{username}/logs/{domainId}/{access|error}` (`AccountLogView`).
pub fn build_account_log_view(
    store: &FileDesiredStateStore,
    acc: &AccountRecord,
    domain_id: &str,
    kind: &str,
    raw: &str,
) -> Value {
    let dom = store
        .list_domains(Some(&acc.account.id))
        .unwrap_or_default()
        .into_iter()
        .find(|d| d.id == domain_id);
    let dom_name = dom
        .as_ref()
        .map(|d| d.name.clone())
        .unwrap_or_else(|| acc.account.primary_domain.clone());
    let mut entries = Vec::new();
    let mut unparsed_lines = 0usize;
    for line in raw.lines().rev().take(200).filter(|l| !l.trim().is_empty()) {
        if kind == "access" {
            match parse_combined_access_line(line, &dom_name) {
                Some(entry) => entries.push(entry),
                None => unparsed_lines += 1,
            }
        } else {
            entries.push(parse_error_log_line(line));
        }
    }
    json!({
        "context": {
            "accountId": acc.account.id,
            "domainId": domain_id,
            "domainName": dom_name,
            "site": dom_name,
            "kind": kind,
        },
        "file": {
            "exists": !raw.is_empty(),
            "sizeBytes": raw.len(),
            "mtime": Value::Null,
            "truncated": false,
        },
        "limits": { "maxBytes": 262144, "maxLines": 200, "linesDropped": 0 },
        "observedAt": now_iso_millis_utc(),
        "entries": entries,
        "unparsedLines": unparsed_lines,
    })
}

/// Canonical payload for `/accounts/{username}/applications` (`SwApplicationsView`).
pub fn build_account_applications_view(
    store: &FileDesiredStateStore,
    acc: &AccountRecord,
) -> Value {
    let domains: Vec<Value> = store
        .list_domains(Some(&acc.account.id))
        .unwrap_or_default()
        .into_iter()
        .map(|d| json!({ "id": d.id, "name": d.name }))
        .collect();
    let first_dom_id = domains
        .first()
        .and_then(|d| d.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("primary");
    json!({
        "context": {
            "accountId": acc.account.id,
            "username": acc.account.username,
        },
        "catalog": {
            "state": "unavailable",
            "reason": Value::Null,
            "revision": Value::Null,
            "sequence": Value::Null,
            "expiresAt": Value::Null,
            "applications": [],
        },
        "domains": domains,
        "instances": [],
        "selected": {
            "domainId": first_dom_id,
            "path": "/public_html",
            "state": "unavailable",
            "reason": Value::Null,
            "revision": Value::Null,
            "installation": Value::Null,
        },
    })
}

/// Canonical payload for `/accounts/{username}/runtime` (`AccountRuntimeView`).
pub fn build_account_runtime_view(store: &FileDesiredStateStore, acc: &AccountRecord) -> Value {
    let domains: Vec<Value> = store
        .list_domains(Some(&acc.account.id))
        .unwrap_or_default()
        .into_iter()
        .map(|d| json!({ "id": d.id, "name": d.name }))
        .collect();
    let rev = sha256_hex(format!("runtime:{}", acc.account.id).as_bytes());
    let has_node = Path::new("/usr/bin/node").exists();
    let has_python = Path::new("/usr/bin/python3").exists();
    json!({
        "context": {
            "accountId": acc.account.id,
            "username": acc.account.username,
            "home": acc.account.home,
        },
        "revision": rev,
        "plan": {
            "apps": false,
            "cache": false,
            "containers": false,
            "cacheMaxMb": 64,
            "memoryMb": Value::Null,
            "cpuPercent": Value::Null,
            "maxProcesses": Value::Null,
            "maxApps": 0,
            "maxContainers": 0,
        },
        "host": {
            "runtimes": [
                { "kind": "node", "available": has_node, "version": Value::Null, "reason": if has_node { Value::Null } else { json!("not_installed") } },
                { "kind": "python", "available": has_python, "version": Value::Null, "reason": if has_python { Value::Null } else { json!("not_installed") } },
            ],
            "cache": [
                { "service": "redis", "available": false, "version": Value::Null, "binary": Value::Null, "reason": "not_installed" },
                { "service": "memcached", "available": false, "version": Value::Null, "binary": Value::Null, "reason": "not_installed" },
            ],
            "containers": { "available": false, "version": Value::Null, "reason": "host_unavailable" },
        },
        "domains": domains,
        "apps": [],
        "cache": [],
        "containers": [],
        "stacks": [],
    })
}

/// Canonical payload for `/accounts/{username}/packages` (`AccountPackagesView`).
pub fn build_account_packages_view(acc: &AccountRecord) -> Value {
    let rev = sha256_hex(format!("packages:{}", acc.account.id).as_bytes());
    json!({
        "ecosystem": "pear",
        "library": format!("{}/php", acc.account.home),
        "includeSnippet": format!("set_include_path('{}/php:' . get_include_path());", acc.account.home),
        "phpVersion": "8.3",
        "engine": false,
        "requiredPackage": Value::Null,
        "revision": rev,
        "packages": [],
        "system": [],
        "results": [],
    })
}
