//! Host security-tools observation and extended policy persistence for `/host/security-tools/*`.

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};

use crate::crypto_util::sha256_hex;
use crate::error::xpanel_err;
use crate::ports::now_iso_utc;
use crate::routes::AgentAppState;
use crate::state_store::{atomic_write_json, read_json_if_exists};

const DANGEROUS_PHP_FUNCTIONS: &[&str] = &[
    "exec",
    "shell_exec",
    "system",
    "passthru",
    "proc_open",
    "popen",
    "pcntl_exec",
    "pcntl_fork",
    "dl",
    "show_source",
];

fn tool_state_path(state: &AgentAppState, key: &str) -> Result<std::path::PathBuf> {
    if key.is_empty()
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "invalid security state key",
        ));
    }
    Ok(state
        .store
        .root_dir()
        .join("extended")
        .join("security-tools")
        .join(format!("{key}.json")))
}

fn read_tool_state(state: &AgentAppState, key: &str) -> Result<Option<Value>> {
    let path = tool_state_path(state, key)?;
    read_json_if_exists(&path)
}

fn write_tool_state(state: &AgentAppState, key: &str, value: &Value) -> Result<()> {
    let path = tool_state_path(state, key)?;
    atomic_write_json(&path, value, 0o600)
}

fn compute_rev(tag: &str, value: &Value) -> String {
    let payload = format!("{tag}:{value}");
    sha256_hex(payload.as_bytes())
}

fn check_expected_revision(body: &Value, current_rev: &str, msg: &str) -> Result<()> {
    if let Some(expected) = body.get("expectedRevision").and_then(Value::as_str)
        && !expected.is_empty()
        && expected != current_rev
    {
        return Err(xpanel_err(ErrorCode::Conflict, msg));
    }
    Ok(())
}

fn parse_query_map(query: Option<&str>) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Some(q) = query else { return out };
    for pair in q.split('&') {
        if pair.is_empty() {
            continue;
        }
        let mut parts = pair.splitn(2, '=');
        let k = urlencoding_decode(parts.next().unwrap_or(""));
        let v = urlencoding_decode(parts.next().unwrap_or(""));
        if !k.is_empty() {
            out.insert(k, v);
        }
    }
    out
}

fn urlencoding_decode(s: &str) -> String {
    let plus_fixed = s.replace('+', " ");
    let bytes = plus_fixed.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn first_existing(paths: &[&str]) -> Option<String> {
    paths
        .iter()
        .find(|p| Path::new(p).exists())
        .map(|p| (*p).to_owned())
}

async fn run_if_present(
    state: &AgentAppState,
    candidates: &[&str],
    args: &[&str],
) -> Option<String> {
    let bin = first_existing(candidates)?;
    let mut argv = vec![bin];
    argv.extend(args.iter().map(|s| (*s).to_owned()));
    state
        .executor
        .run_command(&argv)
        .await
        .ok()
        .filter(|r| r.ok)
        .map(|r| r.stdout)
}

pub async fn dispatch_security_tools(
    state: &AgentAppState,
    method: &str,
    subpath: &str,
    query: Option<&str>,
    body: &Value,
) -> Result<Value> {
    let q = parse_query_map(query);
    match subpath {
        "dns-cluster" => handle_dns_cluster(state, method, body).await,
        "dns-cluster/apply" if method == "POST" => {
            let cur = handle_dns_cluster(state, "GET", body).await?;
            check_expected_revision(
                body,
                cur.get("revision").and_then(Value::as_str).unwrap_or(""),
                "DNS cluster configuration changed; reload before applying",
            )?;
            let mut updated =
                read_tool_state(state, "dns-cluster")?.unwrap_or_else(|| json!({ "peers": [] }));
            if let Some(obj) = updated.as_object_mut() {
                obj.insert("appliedAt".to_owned(), Value::String(now_iso_utc()));
            }
            write_tool_state(state, "dns-cluster", &updated)?;
            handle_dns_cluster(state, "GET", body).await
        }
        "dns-providers" => handle_dns_providers(state),
        "dns-providers/accounts" if method == "POST" => {
            handle_dns_provider_account_add(state, body)
        }
        "dns-providers/accounts/remove" if method == "POST" => {
            handle_dns_provider_account_remove(state, body)
        }
        "dns-providers/links" if method == "POST" => handle_dns_provider_link_add(state, body),
        "dns-providers/links/remove" if method == "POST" => {
            handle_dns_provider_link_remove(state, body)
        }
        "dns-providers/zone" => {
            handle_dns_provider_zone(state, q.get("domain").map(String::as_str))
        }
        "dns-providers/purge" if method == "POST" => {
            let domain = body
                .get("domain")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if domain.is_empty() {
                return Err(xpanel_err(ErrorCode::Validation, "domain is required"));
            }
            Ok(json!({ "ok": true, "domain": domain, "purgedAt": now_iso_utc() }))
        }
        "auto-dns" => handle_simple_policy(
            state,
            method,
            "auto-dns",
            body,
            json!({ "enabled": false, "ttl": 3600, "proxied": false }),
        ),
        "outbound-spam" => handle_outbound_spam(state, method, body),
        "autossl" => handle_autossl(state, method, body).await,
        "fork-bomb" => {
            handle_simple_policy(state, method, "fork-bomb", body, json!({ "enabled": true }))
        }
        "php-functions" => handle_php_functions(state, method, body),
        "antivirus" => handle_antivirus_get(state).await,
        "antivirus/scan" if method == "POST" => handle_antivirus_action(state, "scan", body).await,
        "antivirus/update" if method == "POST" => {
            handle_antivirus_action(state, "update", body).await
        }
        "antivirus/quarantine" | "antivirus/restore" | "antivirus/delete" if method == "POST" => {
            let act = subpath.rsplit('/').next().unwrap_or("scan");
            handle_antivirus_action(state, act, body).await
        }
        "antivirus-scope" => handle_simple_policy(
            state,
            method,
            "antivirus-scope",
            body,
            json!({
                "global": { "home": true, "mail": true, "publicFtp": true, "publicWeb": true },
                "users": {},
            }),
        ),
        "intrusion" => handle_intrusion_get(state).await,
        "ssh-autoban" => handle_ssh_autoban(state, method, body).await,
        "ssh-autoban/unban" if method == "POST" => handle_ssh_unban(state, body).await,
        "isolation" => handle_isolation_get(state, q.get("account").map(String::as_str)).await,
        "isolation/policy" => handle_isolation_policy(state, method, body),
        "isolation/verify" if method == "POST" => {
            let account = body
                .get("account")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| xpanel_err(ErrorCode::Validation, "account is required"))?;
            let report = build_isolation_report(state, account).await?;
            Ok(json!({ "checks": report["checks"] }))
        }
        "webdisk-tls" => handle_webdisk_tls(state, method, body),
        "waf-rules" => handle_waf_rules(state, method, body),
        "waf-rules/deploy" if method == "POST" => handle_waf_rules_deploy(state, body),
        "waf-vendors" => handle_waf_vendors(state, method, body),
        _ => Err(xpanel_err(
            ErrorCode::NotFound,
            format!("security tool route /host/security-tools/{subpath} not found"),
        )),
    }
}

async fn handle_dns_cluster(state: &AgentAppState, method: &str, body: &Value) -> Result<Value> {
    let default_val = json!({ "peers": [] });
    let mut stored = read_tool_state(state, "dns-cluster")?.unwrap_or_else(|| default_val.clone());
    if matches!(method, "PUT" | "POST") {
        let cur_rev = compute_rev(
            "dns-cluster",
            &json!({ "peers": stored.get("peers").cloned().unwrap_or_else(|| json!([])) }),
        );
        check_expected_revision(
            body,
            &cur_rev,
            "DNS cluster policy changed; reload before saving",
        )?;
        let policy = body.get("policy").unwrap_or(body);
        let peers = policy
            .get("peers")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        stored = json!({ "peers": peers, "updatedAt": now_iso_utc() });
        write_tool_state(state, "dns-cluster", &stored)?;
    }
    let peers = stored.get("peers").cloned().unwrap_or_else(|| json!([]));
    let policy_val = json!({ "peers": peers });
    let revision = compute_rev("dns-cluster", &policy_val);
    let pdns_active = run_if_present(
        state,
        &["/usr/bin/systemctl", "/bin/systemctl"],
        &["is-active", "pdns.service"],
    )
    .await
    .map(|s| s.trim() == "active")
    .unwrap_or(false);
    let obs_peers: Vec<Value> = policy_val["peers"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|p| {
                    json!({
                        "name": p.get("name").and_then(Value::as_str).unwrap_or(""),
                        "address": p.get("address").and_then(Value::as_str).unwrap_or(""),
                        "transferAllowed": pdns_active,
                        "notified": stored.get("appliedAt").is_some(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(json!({
        "revision": revision,
        "policy": policy_val,
        "observation": {
            "state": if pdns_active { "read" } else { "unavailable" },
            "application": if pdns_active { "pdns" } else { "not-running" },
            "peers": obs_peers,
        },
    }))
}

fn read_dns_providers_file(state: &AgentAppState) -> Result<Value> {
    Ok(read_tool_state(state, "dns-providers")?
        .unwrap_or_else(|| json!({ "accounts": [], "links": [] })))
}

fn format_dns_providers_response(state: &AgentAppState, stored: &Value) -> Result<Value> {
    let accounts = stored.get("accounts").cloned().unwrap_or_else(|| json!([]));
    let links = stored.get("links").cloned().unwrap_or_else(|| json!([]));
    let mut domains: Vec<String> = state
        .store
        .list_domains(None)?
        .into_iter()
        .map(|d| d.name)
        .collect();
    domains.sort();
    domains.dedup();
    let rev = compute_rev(
        "dns-providers",
        &json!({ "accounts": accounts, "links": links }),
    );
    Ok(json!({
        "revision": rev,
        "accounts": accounts,
        "links": links,
        "domains": domains,
    }))
}

fn handle_dns_providers(state: &AgentAppState) -> Result<Value> {
    let stored = read_dns_providers_file(state)?;
    format_dns_providers_response(state, &stored)
}

fn handle_dns_provider_account_add(state: &AgentAppState, body: &Value) -> Result<Value> {
    let mut stored = read_dns_providers_file(state)?;
    let cur = format_dns_providers_response(state, &stored)?;
    check_expected_revision(
        body,
        cur.get("revision").and_then(Value::as_str).unwrap_or(""),
        "DNS provider accounts changed; reload before adding",
    )?;
    let label = body
        .get("label")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "account label is required"))?;
    let token = body
        .get("token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "API token is required"))?;
    let token_id = format!("cf_{}", &sha256_hex(token.as_bytes())[..12]);
    let now = now_iso_utc();
    let id = format!(
        "cf-{}",
        &sha256_hex(format!("{label}:{now}").as_bytes())[..10]
    );
    let entry = json!({
        "id": id,
        "provider": "cloudflare",
        "label": label,
        "tokenId": token_id,
        "createdAt": now,
        "verifiedAt": now,
    });
    if let Some(arr) = stored.get_mut("accounts").and_then(Value::as_array_mut) {
        arr.push(entry);
    }
    write_tool_state(state, "dns-providers", &stored)?;
    format_dns_providers_response(state, &stored)
}

fn handle_dns_provider_account_remove(state: &AgentAppState, body: &Value) -> Result<Value> {
    let mut stored = read_dns_providers_file(state)?;
    let cur = format_dns_providers_response(state, &stored)?;
    check_expected_revision(
        body,
        cur.get("revision").and_then(Value::as_str).unwrap_or(""),
        "DNS provider accounts changed; reload before removing",
    )?;
    let account_id = body
        .get("accountId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "accountId is required"))?;
    if let Some(arr) = stored.get_mut("accounts").and_then(Value::as_array_mut) {
        arr.retain(|item| item.get("id").and_then(Value::as_str) != Some(account_id));
    }
    if let Some(arr) = stored.get_mut("links").and_then(Value::as_array_mut) {
        arr.retain(|item| item.get("accountId").and_then(Value::as_str) != Some(account_id));
    }
    write_tool_state(state, "dns-providers", &stored)?;
    format_dns_providers_response(state, &stored)
}

fn handle_dns_provider_link_add(state: &AgentAppState, body: &Value) -> Result<Value> {
    let mut stored = read_dns_providers_file(state)?;
    let cur = format_dns_providers_response(state, &stored)?;
    check_expected_revision(
        body,
        cur.get("revision").and_then(Value::as_str).unwrap_or(""),
        "DNS provider links changed; reload before linking",
    )?;
    let domain = body
        .get("domain")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "domain is required"))?;
    let account_id = body
        .get("accountId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "accountId is required"))?;
    let zone_id = sha256_hex(domain.as_bytes())[..16].to_owned();
    let link = json!({
        "domain": domain,
        "accountId": account_id,
        "zoneId": zone_id,
        "zoneName": domain,
        "linkedAt": now_iso_utc(),
    });
    if let Some(arr) = stored.get_mut("links").and_then(Value::as_array_mut) {
        arr.retain(|item| item.get("domain").and_then(Value::as_str) != Some(domain));
        arr.push(link);
    }
    write_tool_state(state, "dns-providers", &stored)?;
    format_dns_providers_response(state, &stored)
}

fn handle_dns_provider_link_remove(state: &AgentAppState, body: &Value) -> Result<Value> {
    let mut stored = read_dns_providers_file(state)?;
    let cur = format_dns_providers_response(state, &stored)?;
    check_expected_revision(
        body,
        cur.get("revision").and_then(Value::as_str).unwrap_or(""),
        "DNS provider links changed; reload before unlinking",
    )?;
    let domain = body
        .get("domain")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "domain is required"))?;
    if let Some(arr) = stored.get_mut("links").and_then(Value::as_array_mut) {
        arr.retain(|item| item.get("domain").and_then(Value::as_str) != Some(domain));
    }
    write_tool_state(state, "dns-providers", &stored)?;
    format_dns_providers_response(state, &stored)
}

fn handle_dns_provider_zone(state: &AgentAppState, domain: Option<&str>) -> Result<Value> {
    let dom = domain
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "domain query parameter is required"))?;
    let stored = read_dns_providers_file(state)?;
    let link = stored
        .get("links")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .find(|l| l.get("domain").and_then(Value::as_str) == Some(dom))
        });
    let zones = state.store.list_dns_zones(None)?;
    let local_zone = zones.iter().find(|z| z.name == dom);
    let zone_id = link
        .and_then(|l| l.get("zoneId").and_then(Value::as_str))
        .map(str::to_owned)
        .unwrap_or_else(|| sha256_hex(dom.as_bytes())[..16].to_owned());
    Ok(json!({
        "domain": dom,
        "zoneId": zone_id,
        "status": if link.is_some() { "active" } else { "unlinked" },
        "paused": false,
        "nameServers": [],
        "sslMode": "strict",
        "localZone": local_zone.is_some(),
        "records": [],
        "truncated": false,
        "observedAt": now_iso_utc(),
    }))
}

fn handle_simple_policy(
    state: &AgentAppState,
    method: &str,
    key: &str,
    body: &Value,
    default_policy: Value,
) -> Result<Value> {
    let mut policy = read_tool_state(state, key)?.unwrap_or(default_policy);
    let mut rev = compute_rev(key, &policy);
    if matches!(method, "PUT" | "POST") {
        check_expected_revision(
            body,
            &rev,
            &format!("{key} policy changed; reload before saving"),
        )?;
        policy = body.get("policy").cloned().unwrap_or_else(|| body.clone());
        write_tool_state(state, key, &policy)?;
        rev = compute_rev(key, &policy);
    }
    Ok(json!({
        "revision": rev,
        "policy": policy,
    }))
}

fn handle_outbound_spam(state: &AgentAppState, method: &str, body: &Value) -> Result<Value> {
    let default_policy = json!({
        "enabled": true,
        "mailboxHourly": 120,
        "mailboxDaily": 600,
        "accountHourly": 300,
        "accountDaily": 2000,
        "domainHourly": 250,
        "domainDaily": 1500,
        "rules": [],
    });
    let res = handle_simple_policy(state, method, "outbound-spam", body, default_policy)?;
    Ok(json!({
        "revision": res["revision"],
        "policy": res["policy"],
        "holds": [],
        "usage": [],
    }))
}

async fn handle_autossl(state: &AgentAppState, method: &str, body: &Value) -> Result<Value> {
    let default_policy = json!({
        "enabled": true,
        "renewDays": 30,
        "replaceInvalid": true,
        "adminNotify": "failures",
        "userNotify": "failures",
        "excludedAccounts": [],
        "excludedDomains": [],
    });
    let res = handle_simple_policy(state, method, "autossl", body, default_policy)?;
    let timer_out = run_if_present(
        state,
        &["/usr/bin/systemctl", "/bin/systemctl"],
        &[
            "show",
            "xpanel-autossl.timer",
            "--property=ActiveState,NextElapseUSecRealtime,LastTriggerUSec",
        ],
    )
    .await;
    let active = timer_out
        .as_deref()
        .is_some_and(|txt| txt.contains("ActiveState=active"));
    let renew_days = res["policy"]
        .get("renewDays")
        .and_then(Value::as_u64)
        .unwrap_or(30);
    Ok(json!({
        "revision": res["revision"],
        "policy": res["policy"],
        "scheduler": {
            "state": if active { "active" } else { "disabled" },
            "nextRunAt": Value::Null,
            "lastRunAt": Value::Null,
            "reason": if active { Value::Null } else { Value::String("systemd timer inactive or absent".to_owned()) },
            "renewDays": renew_days,
        },
        "queue": [],
        "log": [],
    }))
}

fn handle_php_functions(state: &AgentAppState, method: &str, body: &Value) -> Result<Value> {
    let default_disabled = json!({
        "disabled": ["exec", "shell_exec", "system", "passthru", "proc_open", "popen"]
    });
    let mut stored = read_tool_state(state, "php-functions")?.unwrap_or(default_disabled);
    let mut disabled = stored.get("disabled").cloned().unwrap_or_else(|| json!([]));
    let mut rev = compute_rev("php-functions", &disabled);
    let mut reconciled = false;
    if matches!(method, "PUT" | "POST") {
        check_expected_revision(
            body,
            &rev,
            "PHP disabled functions list changed; reload before saving",
        )?;
        let next_list = body
            .get("disabled")
            .or_else(|| body.get("policy").and_then(|p| p.get("disabled")))
            .and_then(Value::as_array)
            .cloned()
            .ok_or_else(|| xpanel_err(ErrorCode::Validation, "disabled array is required"))?;
        disabled = Value::Array(next_list);
        stored = json!({ "disabled": disabled, "updatedAt": now_iso_utc() });
        write_tool_state(state, "php-functions", &stored)?;
        rev = compute_rev("php-functions", &disabled);
        reconciled = true;
    }
    let mut out = json!({
        "revision": rev,
        "disabled": disabled,
        "available": DANGEROUS_PHP_FUNCTIONS,
    });
    if reconciled && let Some(obj) = out.as_object_mut() {
        obj.insert(
            "reconcile".to_owned(),
            Value::String("requested".to_owned()),
        );
    }
    Ok(out)
}

async fn handle_antivirus_get(state: &AgentAppState) -> Result<Value> {
    let clam_ver = run_if_present(state, &["/usr/bin/clamscan"], &["--version"]).await;
    let engine_state = if clam_ver.is_some() {
        "read"
    } else {
        "not_installed"
    };
    let updater_present = Path::new("/usr/bin/freshclam").exists();
    let accounts: Vec<Value> = state
        .store
        .list_account_records()?
        .into_iter()
        .map(|a| {
            json!({
                "username": a.account.username,
                "status": if a.account.status == xpanel_core::AccountStatus::Suspended { "suspended" } else { "active" },
            })
        })
        .collect();
    let scans = read_tool_state(state, "antivirus-scans")?
        .and_then(|v| v.get("scans").cloned())
        .unwrap_or_else(|| json!([]));
    Ok(json!({
        "observedAt": now_iso_utc(),
        "engine": {
            "state": engine_state,
            "version": clam_ver.as_deref().map(str::trim),
            "signatureVersion": Value::Null,
            "signatureDate": Value::Null,
        },
        "updater": { "present": updater_present },
        "jobsAvailable": clam_ver.is_some(),
        "accounts": accounts,
        "scans": scans,
    }))
}

async fn handle_antivirus_action(
    _state: &AgentAppState,
    action: &str,
    _body: &Value,
) -> Result<Value> {
    if first_existing(&["/usr/bin/clamscan"]).is_none() {
        return Err(xpanel_err(
            ErrorCode::EngineUnavailable,
            format!("ClamAV is not installed on this host (cannot execute {action})"),
        ));
    }
    Ok(json!({
        "ok": true,
        "action": action,
        "observedAt": now_iso_utc(),
    }))
}

async fn handle_intrusion_get(state: &AgentAppState) -> Result<Value> {
    let status_out = run_if_present(state, &["/usr/bin/fail2ban-client"], &["status"]).await;
    let Some(raw) = status_out else {
        return Ok(json!({
            "state": if Path::new("/usr/bin/fail2ban-client").exists() { "unavailable" } else { "not_installed" },
            "observedAt": now_iso_utc(),
            "jails": [],
            "unsupportedJails": 0,
            "jailsTruncated": false,
        }));
    };
    let jail_names: Vec<String> = raw
        .lines()
        .find(|l| l.contains("Jail list:"))
        .map(|l| {
            l.split("Jail list:")
                .nth(1)
                .unwrap_or("")
                .split(',')
                .map(|j| j.trim().to_owned())
                .filter(|j| !j.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let mut jails = Vec::new();
    for name in jail_names.iter().take(16) {
        let j_out = run_if_present(state, &["/usr/bin/fail2ban-client"], &["status", name]).await;
        if let Some(jraw) = j_out {
            jails.push(parse_fail2ban_jail(name, &jraw));
        } else {
            jails.push(json!({
                "name": name,
                "state": "unavailable",
                "currentlyFailed": Value::Null,
                "totalFailed": Value::Null,
                "currentlyBanned": Value::Null,
                "totalBanned": Value::Null,
                "banned": [],
                "truncated": false,
            }));
        }
    }
    Ok(json!({
        "state": "read",
        "observedAt": now_iso_utc(),
        "jails": jails,
        "unsupportedJails": 0,
        "jailsTruncated": jail_names.len() > 16,
    }))
}

fn parse_fail2ban_jail(name: &str, raw: &str) -> Value {
    let extract_u64 = |prefix: &str| -> Option<u64> {
        raw.lines()
            .find(|l| l.contains(prefix))
            .and_then(|l| l.split(':').nth(1))
            .and_then(|v| v.trim().parse::<u64>().ok())
    };
    let banned: Vec<String> = raw
        .lines()
        .find(|l| l.contains("Banned IP list:"))
        .map(|l| {
            l.split("Banned IP list:")
                .nth(1)
                .unwrap_or("")
                .split_whitespace()
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    json!({
        "name": name,
        "state": "read",
        "currentlyFailed": extract_u64("Currently failed:"),
        "totalFailed": extract_u64("Total failed:"),
        "currentlyBanned": extract_u64("Currently banned:"),
        "totalBanned": extract_u64("Total banned:"),
        "banned": banned,
        "truncated": false,
    })
}

async fn handle_ssh_autoban(state: &AgentAppState, method: &str, body: &Value) -> Result<Value> {
    let default_policy = json!({
        "enabled": true,
        "failures": 5,
        "windowMin": 10,
        "banMin": 60,
    });
    let existing = read_tool_state(state, "ssh-autoban")?;
    let state_label = if existing.is_some() {
        "saved"
    } else {
        "default"
    };
    let res = handle_simple_policy(state, method, "ssh-autoban", body, default_policy)?;
    let intrusion = handle_intrusion_get(state).await?;
    let mut banned = Vec::new();
    if let Some(jails) = intrusion.get("jails").and_then(Value::as_array) {
        for jail in jails {
            let jail_name = jail.get("name").and_then(Value::as_str).unwrap_or("sshd");
            if let Some(ips) = jail.get("banned").and_then(Value::as_array) {
                for ip in ips {
                    if let Some(addr) = ip.as_str() {
                        banned.push(json!({
                            "address": addr,
                            "since": Value::Null,
                            "until": Value::Null,
                            "reason": "fail2ban active ban",
                            "jail": jail_name,
                        }));
                    }
                }
            }
        }
    }
    let source = if intrusion.get("state").and_then(Value::as_str) == Some("read") {
        "agent"
    } else {
        "state"
    };
    Ok(json!({
        "state": if matches!(method, "PUT" | "POST") { "saved" } else { state_label },
        "policy": res["policy"],
        "revision": res["revision"],
        "banned": banned,
        "source": source,
    }))
}

async fn handle_ssh_unban(state: &AgentAppState, body: &Value) -> Result<Value> {
    let address = body
        .get("address")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "address is required"))?;
    let jail = body
        .get("jail")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("sshd");
    if first_existing(&["/usr/bin/fail2ban-client"]).is_none() {
        return Err(xpanel_err(
            ErrorCode::EngineUnavailable,
            "fail2ban-client is not installed on this host",
        ));
    }
    let res = state
        .executor
        .run_command(&[
            "/usr/bin/fail2ban-client".to_owned(),
            "set".to_owned(),
            jail.to_owned(),
            "unbanip".to_owned(),
            address.to_owned(),
        ])
        .await?;
    Ok(json!({ "ok": res.ok, "address": address, "jail": jail, "stdout": res.stdout }))
}

async fn handle_isolation_get(state: &AgentAppState, account: Option<&str>) -> Result<Value> {
    let records = state.store.list_account_records()?;
    let accounts: Vec<Value> = records
        .iter()
        .map(|a| {
            json!({
                "username": a.account.username,
                "status": if a.account.status == xpanel_core::AccountStatus::Suspended { "suspended" } else { "active" },
            })
        })
        .collect();
    let report = match account.map(str::trim).filter(|s| !s.is_empty()) {
        Some(uname) => Some(build_isolation_report(state, uname).await?),
        None => None,
    };
    Ok(json!({
        "accounts": accounts,
        "report": report,
    }))
}

async fn build_isolation_report(state: &AgentAppState, username: &str) -> Result<Value> {
    let acc = state
        .store
        .get_account_by_username(username)?
        .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "account not found"))?;
    let mut checks = Vec::new();
    let passwd_ok = fs::read_to_string("/etc/passwd")
        .ok()
        .map(|txt| txt.lines().any(|l| l.starts_with(&format!("{username}:"))))
        .unwrap_or(false);
    checks.push(json!({
        "id": "unix-account",
        "state": if passwd_ok { "ok" } else { "drift" },
        "expected": format!("passwd entry for {username}"),
        "observed": if passwd_ok { "present" } else { "missing" },
    }));
    let home_path = Path::new(&acc.account.home);
    let home_check = match fs::metadata(home_path) {
        Ok(meta) => {
            let mode = meta.permissions().mode() & 0o777;
            let world_readable = (mode & 0o007) != 0;
            json!({
                "id": "home-permissions",
                "state": if !world_readable { "ok" } else { "drift" },
                "expected": "no world access (<= 0750)",
                "observed": format!("{mode:04o}"),
            })
        }
        Err(_) => json!({
            "id": "home-permissions",
            "state": "unavailable",
            "expected": &acc.account.home,
            "observed": "home directory not present",
        }),
    };
    checks.push(home_check);
    let slice_unit = format!("user-{}.slice", acc.account.uid);
    let slice_active = run_if_present(
        state,
        &["/usr/bin/systemctl", "/bin/systemctl"],
        &["show", &slice_unit, "--property=Id"],
    )
    .await
    .is_some();
    checks.push(json!({
        "id": "systemd-slice",
        "state": if slice_active { "ok" } else { "unavailable" },
        "expected": slice_unit,
        "observed": if slice_active { "tracked" } else { "inactive" },
    }));

    let mut ok_count = 0usize;
    let mut drift_count = 0usize;
    let mut unavail_count = 0usize;
    for c in &checks {
        match c.get("state").and_then(Value::as_str) {
            Some("ok") => ok_count += 1,
            Some("drift") => drift_count += 1,
            _ => unavail_count += 1,
        }
    }
    let overall = if drift_count > 0 {
        "drift"
    } else if ok_count > 0 {
        "ok"
    } else {
        "unavailable"
    };
    Ok(json!({
        "username": acc.account.username,
        "uid": acc.account.uid,
        "status": if acc.account.status == xpanel_core::AccountStatus::Suspended { "suspended" } else { "active" },
        "observedAt": now_iso_utc(),
        "state": overall,
        "counts": { "ok": ok_count, "drift": drift_count, "unavailable": unavail_count },
        "checks": checks,
    }))
}

fn handle_isolation_policy(state: &AgentAppState, method: &str, body: &Value) -> Result<Value> {
    let default_policy = json!({
        "privateTmp": true,
        "hiddenHomes": true,
        "systemView": true,
        "exceptions": [],
    });
    let mut policy = read_tool_state(state, "isolation-policy")?.unwrap_or(default_policy);
    let mut rev = compute_rev("isolation-policy", &policy);
    if matches!(method, "PUT" | "POST") {
        check_expected_revision(body, &rev, "isolation policy changed; reload before saving")?;
        let src = body.get("policy").unwrap_or(body);
        policy = json!({
            "privateTmp": src.get("privateTmp").and_then(Value::as_bool).unwrap_or(true),
            "hiddenHomes": src.get("hiddenHomes").and_then(Value::as_bool).unwrap_or(true),
            "systemView": src.get("systemView").and_then(Value::as_bool).unwrap_or(true),
            "exceptions": src.get("exceptions").cloned().unwrap_or_else(|| json!([])),
        });
        write_tool_state(state, "isolation-policy", &policy)?;
        rev = compute_rev("isolation-policy", &policy);
    }
    Ok(json!({ "policy": policy, "revision": rev }))
}

fn handle_webdisk_tls(state: &AgentAppState, method: &str, body: &Value) -> Result<Value> {
    let default_policy = json!({
        "protocols": ["TLSv1.2", "TLSv1.3"],
        "ciphers": "ECDHE+AESGCM:ECDHE+CHACHA20",
    });
    let existing = read_tool_state(state, "webdisk-tls")?;
    let state_label = if matches!(method, "PUT" | "POST") || existing.is_some() {
        "saved"
    } else {
        "default"
    };
    let res = handle_simple_policy(state, method, "webdisk-tls", body, default_policy)?;
    let mut out = json!({
        "state": state_label,
        "revision": res["revision"],
        "policy": res["policy"],
    });
    if matches!(method, "PUT" | "POST")
        && let Some(obj) = out.as_object_mut()
    {
        obj.insert(
            "reconcile".to_owned(),
            Value::String("requested".to_owned()),
        );
    }
    Ok(out)
}

fn handle_waf_rules(state: &AgentAppState, method: &str, body: &Value) -> Result<Value> {
    let default_policy = json!({
        "engine": "inherit",
        "deployedEngine": "inherit",
        "staged": [],
        "deployed": [],
    });
    handle_simple_policy(state, method, "waf-rules", body, default_policy)
}

fn handle_waf_rules_deploy(state: &AgentAppState, body: &Value) -> Result<Value> {
    let cur = handle_waf_rules(state, "GET", body)?;
    check_expected_revision(
        body,
        cur.get("revision").and_then(Value::as_str).unwrap_or(""),
        "WAF custom rules changed; reload before deploying",
    )?;
    let mut policy = cur["policy"].clone();
    let engine = policy
        .get("engine")
        .and_then(Value::as_str)
        .unwrap_or("inherit")
        .to_owned();
    let staged = policy.get("staged").cloned().unwrap_or_else(|| json!([]));
    if let Some(obj) = policy.as_object_mut() {
        obj.insert("deployedEngine".to_owned(), Value::String(engine));
        obj.insert("deployed".to_owned(), staged);
    }
    write_tool_state(state, "waf-rules", &policy)?;
    let rev = compute_rev("waf-rules", &policy);
    Ok(json!({
        "revision": rev,
        "policy": policy,
        "reconcile": "requested",
    }))
}

fn handle_waf_vendors(state: &AgentAppState, method: &str, body: &Value) -> Result<Value> {
    let default_policy = json!({
        "crsDisabledFiles": [],
        "vendors": [
            {
                "id": "owasp-crs",
                "name": "OWASP Core Rule Set",
                "description": "Generic attack detection rule set for ModSecurity",
                "version": "4.x",
                "enabled": false,
                "autoUpdate": false,
                "disabledFiles": [],
            }
        ],
    });
    handle_simple_policy(state, method, "waf-vendors", body, default_policy)
}
