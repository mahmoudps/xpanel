//! Canonical JSON response builders for `xpanel-agent` account & host endpoints.

use serde_json::{Value, json};
use xpanel_core::Limit;

use crate::executor::LinuxHostExecutor;
use crate::host_info::read_host_services;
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
        .iter()
        .filter(|d| d.engine != "postgresql" && d.trashed_at.is_none())
        .count();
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
            "configuredSlice": format!("xpanel-{}.slice", acc.account.uid),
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
pub async fn build_account_server_info(
    executor: &LinuxHostExecutor,
    store: &FileDesiredStateStore,
    acc: &AccountRecord,
    os_id: &str,
) -> Value {
    let plan_name = store
        .get_plan(&acc.account.plan_id)
        .ok()
        .flatten()
        .map(|p| p.name)
        .unwrap_or_else(|| acc.account.plan_id.clone());
    let os_rel = read_os_release();
    let hostname = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|s| s.trim().to_owned());
    let (services, nginx, apache2, httpd, mariadb, postgresql, perl, python) = tokio::join!(
        read_host_services(executor),
        program_version(executor, "/usr/sbin/nginx", "-v"),
        program_version(executor, "/usr/sbin/apache2", "-v"),
        program_version(executor, "/usr/sbin/httpd", "-v"),
        program_version(executor, "/usr/bin/mariadb", "--version"),
        program_version(executor, "/usr/bin/psql", "--version"),
        program_version(executor, "/usr/bin/perl", "--version"),
        program_version(executor, "/usr/bin/python3", "--version"),
    );
    // An account reads which services run here, not which ones the server could have.
    let services = services.ok().map(|rows| {
        rows.into_iter()
            .filter(|s| s.state != "not-installed")
            .map(|s| json!({ "id": s.id, "label": s.label, "state": s.state }))
            .collect::<Vec<_>>()
    });
    json!({
        "context": { "accountId": acc.account.id },
        "plan": plan_name,
        "hostname": hostname,
        "panelVersion": xpanel_os::panel_release::installed(),
        "os": {
            "id": os_rel.0.unwrap_or_else(|| os_id.to_owned()),
            "version": os_rel.1.unwrap_or_default(),
            "arch": std::env::consts::ARCH,
            "kernel": read_kernel_release(),
        },
        "primaryDomain": acc.account.primary_domain,
        "versions": {
            "nginx": nginx,
            "apache": apache2.or(httpd),
            "mariadb": mariadb,
            "postgresql": postgresql,
            "perl": perl,
            "python": python,
        },
        "paths": {
            "sendmail": "/usr/sbin/sendmail",
            "perl": "/usr/bin/perl",
        },
        "services": services,
        "username": acc.account.username,
        "observedAt": now_iso_millis_utc(),
    })
}

async fn program_version(
    executor: &LinuxHostExecutor,
    program: &str,
    flag: &str,
) -> Option<String> {
    if !std::path::Path::new(program).exists() {
        return None;
    }
    let argv = [program.to_owned(), flag.to_owned()];
    let res = executor.run_command(&argv).await.ok()?;
    // nginx answers on standard error
    version_in(&format!("{} {}", res.stdout, res.stderr))
}

/// The first dotted number of a program's version answer; MariaDB clients before 11 name the
/// server release after `Distrib`.
fn version_in(text: &str) -> Option<String> {
    text.rsplit("Distrib ")
        .next()?
        .split(|c: char| !c.is_ascii_digit() && c != '.')
        .map(|word| word.trim_matches('.'))
        .find(|word| word.contains('.'))
        .map(str::to_owned)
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

/// One `xpanel_metrics` line of a site access log, as the log view shows it.
fn parse_access_line(line: &str) -> Option<Value> {
    let v: Value = serde_json::from_str(line).ok()?;
    let text = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("-").to_string();
    Some(json!({
        "time": text("time"),
        "host": text("host"),
        "ip": text("ip"),
        "method": text("method"),
        "uri": text("uri"),
        "status": v.get("status").and_then(Value::as_u64)?,
        "bytes": v.get("body_bytes").and_then(Value::as_u64).unwrap_or(0),
        "referer": text("referer"),
        "agent": text("agent"),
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

/// The bytes read from the end of a site log for its view.
pub const LOG_VIEW_MAX_BYTES: u64 = 256 * 1024;
/// The newest lines a site log view shows.
pub const LOG_VIEW_MAX_LINES: usize = 200;

/// Canonical payload for `/accounts/{username}/logs/{domainId}/{access|error}` (`AccountLogView`).
pub fn build_account_log_view(
    store: &FileDesiredStateStore,
    acc: &AccountRecord,
    domain_id: &str,
    kind: &str,
    site: &str,
    tail: &crate::log_security::LogTail,
) -> Value {
    let dom_name = store
        .list_domains(Some(&acc.account.id))
        .unwrap_or_default()
        .into_iter()
        .find(|d| d.id == domain_id)
        .map(|d| d.name)
        .unwrap_or_else(|| site.to_string());
    let lines: Vec<&str> = tail.text.lines().filter(|l| !l.trim().is_empty()).collect();
    let mut entries = Vec::new();
    let mut unparsed_lines = 0usize;
    // The newest lines in file order, oldest first; the page shows them newest first.
    for line in &lines[lines.len().saturating_sub(LOG_VIEW_MAX_LINES)..] {
        if kind == "access" {
            match parse_access_line(line) {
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
            "site": site,
            "kind": kind,
        },
        "file": {
            "exists": tail.exists,
            "sizeBytes": tail.size,
            "mtime": tail.mtime,
            "truncated": !tail.complete || lines.len() > LOG_VIEW_MAX_LINES,
        },
        "limits": {
            "maxBytes": LOG_VIEW_MAX_BYTES,
            "maxLines": LOG_VIEW_MAX_LINES,
            "linesDropped": lines.len().saturating_sub(LOG_VIEW_MAX_LINES),
        },
        "observedAt": now_iso_millis_utc(),
        "entries": entries,
        "unparsedLines": unparsed_lines,
    })
}

#[cfg(test)]
mod log_view_tests {
    use super::*;

    #[test]
    fn access_lines_come_from_the_metrics_log_newest_first() {
        let line = |uri: &str, status: u16| {
            json!({"time":"2026-12-17T10:00:00+00:00","host":"a.test","ip":"203.0.113.7","method":"GET","uri":uri,"status":status,"body_bytes":512,"bytes":700,"referer":"-","agent":"curl/8"}).to_string()
        };
        let first = parse_access_line(&line("/", 200)).unwrap();
        assert_eq!(first["bytes"], 512);
        assert_eq!(first["ip"], "203.0.113.7");
        assert!(
            parse_access_line("127.0.0.1 - - [17/Dec/2026] \"GET / HTTP/1.1\" 200 1").is_none()
        );
        let error = parse_error_log_line("2026/12/17 10:00:00 [warn] 12#12: *3 upstream timed out");
        assert_eq!(error["level"], "warn");
        assert_eq!(error["time"], "2026/12/17 10:00:00");
    }
}

#[cfg(test)]
mod tests {
    use super::version_in;

    #[test]
    fn versions_are_read_from_what_each_program_prints() {
        for (text, version) in [
            (" nginx version: nginx/1.26.3 (Ubuntu)", "1.26.3"),
            ("Server version: Apache/2.4.62 (AlmaLinux)", "2.4.62"),
            (
                "mariadb  Ver 15.1 Distrib 10.11.8-MariaDB, for debian-linux-gnu (x86_64)",
                "10.11.8",
            ),
            (
                "mariadb from 11.4.5-MariaDB, client 15.2 for Linux (x86_64)",
                "11.4.5",
            ),
            (
                "This is perl 5, version 40, subversion 1 (v5.40.1) built for x86_64",
                "5.40.1",
            ),
            ("Python 3.12.3", "3.12.3"),
        ] {
            assert_eq!(version_in(text).as_deref(), Some(version), "{text}");
        }
        assert_eq!(version_in("command not found"), None);
    }
}
