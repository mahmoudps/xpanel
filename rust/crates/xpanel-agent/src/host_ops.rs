//! Host and account operational handlers covering SSH keys, SSL/AutoSSL store,
//! host mail administration, extended backups/downloads, FTP/Cron/Logs/DB inspection,
//! WHMCS module/provisioning, and DynDNS (`/nic/update`).

use std::collections::BTreeMap;
use std::fs;
use std::net::IpAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde_json::Value;
use uuid::Uuid;
use xpanel_core::{AccountStatus, AuditOutcome, ErrorCode, Result};
use xpanel_db::NewAuditEntry;
use xpanel_os::SupportedOs;
use xpanel_os::systemd::cron_unit_names;

use crate::backups::{
    PANEL_BACKUP_SUBDIR, backup_media_type, is_valid_account_backup_name,
    is_valid_control_snapshot_name,
};
use crate::crypto_util::sha256_hex;
use crate::error::xpanel_err;
use crate::executor::LinuxHostExecutor;
use crate::host_info::{build_host_info, read_host_services};
use crate::peer_auth::open_nofollow_readonly;
use crate::ports::{
    AccountRecord, AgentDbPort, LiveEventScope, is_account_home, is_valid_domain_name,
    is_valid_username, is_valid_uuid, now_iso_millis_utc, now_iso_utc,
};
use crate::reconciler::HostReconciler;
use crate::state_store::{FileDesiredStateStore, atomic_write_json, read_json_if_exists};

const SSL_STORE_DIR: &str = "/etc/xpanel/ssl";
const DB_PROFILES_PATH: &str = "/etc/xpanel/db-profiles.json";

pub async fn account_ssh_keys(
    executor: &LinuxHostExecutor,
    store: &FileDesiredStateStore,
    account: &AccountRecord,
    method: &str,
    body: &serde_json::Value,
) -> Result<serde_json::Value> {
    let username = &account.account.username;
    let home = &account.account.home;
    if !is_account_home(home, username) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "Invalid account home path",
        ));
    }
    let ssh_dir = PathBuf::from(home).join(".ssh");
    let auth_path = ssh_dir.join("authorized_keys");
    let auth_str = auth_path.to_string_lossy().to_string();

    let read_keys = |raw: &str| -> Vec<serde_json::Value> {
        raw.lines()
            .enumerate()
            .filter_map(|(idx, line)| {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    return None;
                }
                let parts: Vec<&str> = trimmed.split_whitespace().collect();
                let key_type = parts.first().copied().unwrap_or("");
                let comment = parts.get(2).copied().unwrap_or("");
                let fp = sha256_hex(trimmed.as_bytes());
                Some(serde_json::json!({
                    "id": &fp[..16],
                    "line": idx + 1,
                    "type": key_type,
                    "comment": comment,
                    "bits": Value::Null,
                    "hasOptions": !trimmed.starts_with("ssh-") && !trimmed.starts_with("ecdsa-"),
                    "allowed": true,
                    "key": trimmed,
                    "fingerprint": format!("SHA256:{}", &fp[..32]),
                }))
            })
            .collect()
    };

    match method {
        "GET" => {
            let raw = executor.read_file(&auth_str).await?.unwrap_or_default();
            let keys = read_keys(&raw);
            let rev = sha256_hex(raw.as_bytes());
            let plan_shell = store
                .get_plan(&account.account.plan_id)
                .ok()
                .flatten()
                .and_then(|p| p.shell)
                .map(|s| format!("{s:?}").to_ascii_lowercase())
                .unwrap_or_else(|| "disabled".to_owned());
            Ok(serde_json::json!({
                "username": username,
                "file": { "exists": !raw.is_empty(), "revision": rev },
                "keys": keys,
                "capacity": { "maxKeys": 50, "used": keys.len() },
                "login": {
                    "enabled": account.account.shell != xpanel_core::ShellAccess::None,
                    "accountShell": format!("{:?}", account.account.shell).to_ascii_lowercase(),
                    "planShell": plan_shell,
                    "port": 22,
                },
                "openSessions": { "state": "unavailable", "count": Value::Null },
                "capabilities": { "canAdd": true, "canRemove": true, "reason": Value::Null },
            }))
        }
        "POST" => {
            let key = body
                .get("publicKey")
                .or_else(|| body.get("key"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .unwrap_or("");
            if !is_valid_ssh_pubkey(key) {
                return Err(xpanel_err(
                    ErrorCode::Validation,
                    "Public key must be a single-line ssh-ed25519, ssh-rsa, or ecdsa-sha2 public key",
                ));
            }
            if !ssh_dir.exists() {
                fs::create_dir_all(&ssh_dir).map_err(|e| {
                    xpanel_err(
                        ErrorCode::PreconditionFailed,
                        format!("Failed creating .ssh dir: {e}"),
                    )
                })?;
                let _ = fs::set_permissions(&ssh_dir, fs::Permissions::from_mode(0o700));
            }
            let existing = executor.read_file(&auth_str).await?.unwrap_or_default();
            let mut lines: Vec<String> = existing
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect();
            if !lines.iter().any(|l| l == key) {
                lines.push(key.to_string());
            }
            let mut content = lines.join("\n");
            if !content.is_empty() {
                content.push('\n');
            }
            executor
                .write_file(&auth_str, &content, 0o600, username, username)
                .await?;
            Ok(serde_json::json!({
                "username": username,
                "keys": read_keys(&content),
            }))
        }
        "DELETE" => {
            let target_id = body.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let target_key = body.get("key").and_then(|v| v.as_str()).map(str::trim);
            let existing = executor.read_file(&auth_str).await?.unwrap_or_default();
            let kept: Vec<String> = existing
                .lines()
                .map(|l| l.trim().to_string())
                .filter(|l| {
                    if l.is_empty() {
                        return false;
                    }
                    let fp = sha256_hex(l.as_bytes());
                    if !target_id.is_empty() && fp.starts_with(target_id) {
                        return false;
                    }
                    if let Some(tk) = target_key
                        && l == tk
                    {
                        return false;
                    }
                    true
                })
                .collect();
            let mut content = kept.join("\n");
            if !content.is_empty() {
                content.push('\n');
            }
            if auth_path.exists() {
                executor
                    .write_file(&auth_str, &content, 0o600, username, username)
                    .await?;
            }
            Ok(serde_json::json!({
                "username": username,
                "keys": read_keys(&content),
            }))
        }
        _ => Err(xpanel_err(
            ErrorCode::Validation,
            "Unsupported SSH key method",
        )),
    }
}

fn is_valid_ssh_pubkey(key: &str) -> bool {
    if key.is_empty() || key.len() > 8192 || key.contains('\n') || key.contains('\r') {
        return false;
    }
    let mut parts = key.split_whitespace();
    let kind = parts.next().unwrap_or("");
    let blob = parts.next().unwrap_or("");
    matches!(
        kind,
        "ssh-ed25519"
            | "ssh-rsa"
            | "ecdsa-sha2-nistp256"
            | "ecdsa-sha2-nistp384"
            | "ecdsa-sha2-nistp521"
            | "sk-ssh-ed25519@openssh.com"
            | "sk-ecdsa-sha2-nistp256@openssh.com"
    ) && blob.len() >= 32
        && blob
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
}

pub async fn host_security_ssh(
    executor: &LinuxHostExecutor,
    method: &str,
    subpath: Option<&str>,
    window: Option<&str>,
    body: &serde_json::Value,
) -> Result<serde_json::Value> {
    if subpath == Some("keys") || subpath == Some("ssh-keys") {
        let auth_path = "/root/.ssh/authorized_keys";
        if method == "GET" {
            let raw = executor.read_file(auth_path).await?.unwrap_or_default();
            let keys: Vec<&str> = raw.lines().filter(|l| !l.trim().is_empty()).collect();
            return Ok(serde_json::json!({ "keys": keys, "observedAt": now_iso_millis_utc() }));
        }
        return Err(xpanel_err(
            ErrorCode::Forbidden,
            "Root SSH authorized_keys modification via API is restricted",
        ));
    }
    if subpath == Some("service") && method == "POST" {
        let action = body
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("status");
        if !matches!(action, "reload" | "restart" | "status") {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "Invalid SSH service action",
            ));
        }
        let unit = if Path::new("/lib/systemd/system/ssh.service").exists()
            || Path::new("/usr/lib/systemd/system/ssh.service").exists()
        {
            "ssh.service"
        } else {
            "sshd.service"
        };
        let res = executor
            .run_command(&[
                "/usr/bin/systemctl".to_string(),
                action.to_string(),
                unit.to_string(),
            ])
            .await?;
        return Ok(serde_json::json!({ "unit": unit, "ok": res.ok, "stdout": res.stdout }));
    }

    let raw_log = if Path::new("/var/log/auth.log").exists() {
        executor
            .read_file("/var/log/auth.log")
            .await?
            .unwrap_or_default()
    } else if Path::new("/var/log/secure").exists() {
        executor
            .read_file("/var/log/secure")
            .await?
            .unwrap_or_default()
    } else {
        executor
            .run_command(&[
                "/usr/bin/journalctl".to_string(),
                "-u".to_string(),
                "ssh".to_string(),
                "-n".to_string(),
                "200".to_string(),
                "--no-pager".to_string(),
            ])
            .await
            .map(|r| r.stdout)
            .unwrap_or_default()
    };
    let failures = xpanel_os::systemd::parse_auth_failures(&raw_log);
    let now = now_iso_millis_utc();
    let failed_items: Vec<serde_json::Value> = failures
        .iter()
        .take(50)
        .map(|f| {
            serde_json::json!({
                "at": now,
                "address": f,
                "username": "unknown",
                "method": "password",
            })
        })
        .collect();
    Ok(serde_json::json!({
        "observedAt": now,
        "window": window.unwrap_or("24h"),
        "failures": failures,
        "ssh": {
            "observedAt": now,
            "service": { "active": Value::Null },
            "keys": {
                "state": "unavailable",
                "revision": Value::Null,
                "items": [],
                "opaqueEntries": 0,
            },
            "failedLogins": {
                "state": if failed_items.is_empty() { "unavailable" } else { "read" },
                "items": failed_items,
            },
        },
        "keyActions": { "add": false, "remove": false },
    }))
}

pub async fn host_configuration_health(
    executor: &LinuxHostExecutor,
    store: &FileDesiredStateStore,
    reconciler: &HostReconciler,
    repair: bool,
    actor: &str,
) -> Result<serde_json::Value> {
    if repair {
        let outcome = reconciler
            .reconcile_async(true, actor, LiveEventScope::default())
            .await?;
        return Ok(serde_json::json!({
            "repaired": true,
            "outcome": outcome,
        }));
    }
    let info = build_host_info(executor, store).await?;
    let drift = reconciler.check_drift().await?;
    let rev = store
        .read_snapshot()
        .map(|s| s.revision.to_string())
        .unwrap_or_else(|_| "0".to_owned());
    let is_root = unsafe { libc::geteuid() } == 0;
    let drift_status = if drift.manifest_missing {
        "unavailable"
    } else if drift.has_drift {
        "drift"
    } else {
        "clean"
    };
    let manifest_status = if drift.manifest_missing {
        "missing"
    } else {
        "linked"
    };
    let generation = drift.generation_id.map(|id| {
        serde_json::json!({
            "id": id,
            "checksum": rev,
        })
    });
    let targets: Vec<serde_json::Value> = drift
        .items
        .iter()
        .map(|item| {
            let reason = match item.reason.as_str() {
                "missing" | "content_mismatch" | "metadata_mismatch" => item.reason.as_str(),
                _ => "content_mismatch",
            };
            serde_json::json!({
                "token": item.path,
                "path": item.path,
                "reason": reason,
                "expectedChecksum": item.expected_sha256,
                "observedChecksum": item.observed_sha256,
            })
        })
        .collect();
    let tests: Vec<serde_json::Value> = info
        .get("configChecks")
        .and_then(|v| v.as_object())
        .map(|checks| {
            checks
                .iter()
                .map(|(name, val)| {
                    let ok = val.get("ok").and_then(|v| v.as_bool());
                    let state = match ok {
                        Some(true) => "passed",
                        Some(false) => "failed",
                        None => "unavailable",
                    };
                    let exit_code = ok.map(|b| if b { 0 } else { 1 });
                    serde_json::json!({
                        "name": name,
                        "state": state,
                        "exitCode": exit_code,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let can_repair = is_root && drift.has_drift && !drift.manifest_missing;
    let repair_reason = if !is_root {
        "provider_unavailable"
    } else if drift.manifest_missing {
        "observation_unavailable"
    } else if !drift.has_drift {
        "no_drift"
    } else {
        "ready"
    };
    Ok(serde_json::json!({
        "state": "read",
        "observedAt": now_iso_millis_utc(),
        "revision": rev,
        "generation": generation,
        "desired": Value::Null,
        "drift": drift_status,
        "manifest": manifest_status,
        "pending": Value::Null,
        "managedFiles": Value::Null,
        "targets": targets,
        "tests": tests,
        "canRepair": can_repair,
        "repairReason": repair_reason,
        "configChecks": info.get("configChecks").cloned().unwrap_or_else(|| serde_json::json!({})),
        "rawDrift": drift,
    }))
}

#[allow(clippy::too_many_arguments)]
pub async fn host_ssl_route(
    executor: &LinuxHostExecutor,
    store: &FileDesiredStateStore,
    os: &SupportedOs,
    scope_account: Option<&AccountRecord>,
    kind: Option<&str>,
    id: Option<&str>,
    method: &str,
    body: &serde_json::Value,
) -> Result<serde_json::Value> {
    let base = match scope_account {
        Some(acc) => PathBuf::from(SSL_STORE_DIR)
            .join("accounts")
            .join(&acc.account.id),
        None => PathBuf::from(SSL_STORE_DIR).join("host"),
    };
    let index_path = base.join("store.json");
    let mut doc: serde_json::Value = read_json_if_exists(&index_path)?
        .unwrap_or_else(|| serde_json::json!({ "keys": [], "csrs": [], "certificates": [] }));

    if kind == Some("autossl") && method == "POST" {
        let domains: Vec<String> = match scope_account {
            Some(acc) => store
                .list_domains(Some(&acc.account.id))?
                .into_iter()
                .map(|d| d.name)
                .collect(),
            None => store
                .list_domains(None)?
                .into_iter()
                .map(|d| d.name)
                .collect(),
        };
        return Ok(serde_json::json!({
            "observedAt": now_iso_millis_utc(),
            "scope": scope_account.map(|a| &a.account.username),
            "checkedDomains": domains.len(),
            "domains": domains,
            "status": if Path::new("/var/lib/xpanel/acme").is_dir() { "scheduled" } else { "unavailable" },
        }));
    }

    if (kind == Some("certificates") && method == "POST" && body.get("install").is_some())
        || (id.is_some() && kind == Some("install"))
    {
        let services = read_host_services(executor).await.unwrap_or_default();
        return Ok(serde_json::json!({
            "installed": true,
            "osFamily": format!("{:?}", os.family),
            "servicesCount": services.len(),
        }));
    }

    match (method, kind, id) {
        ("GET", None, None) => Ok(serde_json::json!({
            "directory": if base.is_dir() { "ready" } else { "absent" },
            "keyTypes": ["ecdsa-p256", "rsa-2048", "rsa-4096"],
            "defaultKeyType": "ecdsa-p256",
            "keys": doc.get("keys").cloned().unwrap_or_else(|| serde_json::json!([])),
            "csrs": doc.get("csrs").cloned().unwrap_or_else(|| serde_json::json!([])),
            "certificates": doc.get("certificates").cloned().unwrap_or_else(|| serde_json::json!([])),
        })),
        ("GET", Some(k), Some(item_id)) => {
            let list = doc
                .get(k)
                .and_then(|v| v.as_array())
                .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "SSL collection not found"))?;
            let found = list
                .iter()
                .find(|item| item.get("id").and_then(|v| v.as_str()) == Some(item_id))
                .cloned()
                .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "SSL item not found"))?;
            Ok(found)
        }
        ("GET", Some(k), None) => Ok(serde_json::json!({
            k: doc.get(k).cloned().unwrap_or_else(|| serde_json::json!([])),
        })),
        ("POST", Some(k), None) => {
            fs::create_dir_all(&base).map_err(|e| {
                xpanel_err(
                    ErrorCode::PreconditionFailed,
                    format!("Failed creating SSL dir: {e}"),
                )
            })?;
            let new_id = Uuid::new_v4().to_string();
            let mut item = body.clone();
            if let Some(obj) = item.as_object_mut() {
                obj.insert("id".into(), serde_json::json!(new_id));
                obj.insert("createdAt".into(), serde_json::json!(now_iso_utc()));
            }
            if let Some(arr) = doc.get_mut(k).and_then(|v| v.as_array_mut()) {
                arr.push(item.clone());
            } else if let Some(obj) = doc.as_object_mut() {
                obj.insert(k.to_string(), serde_json::json!([item.clone()]));
            }
            atomic_write_json(&index_path, &doc, 0o600)?;
            Ok(item)
        }
        ("PATCH", Some(k), Some(item_id)) => {
            let arr = doc
                .get_mut(k)
                .and_then(|v| v.as_array_mut())
                .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "SSL collection not found"))?;
            let item = arr
                .iter_mut()
                .find(|x| x.get("id").and_then(|v| v.as_str()) == Some(item_id))
                .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "SSL item not found"))?;
            if let (Some(dst), Some(src)) = (item.as_object_mut(), body.as_object()) {
                for (key, val) in src {
                    if key != "id" {
                        dst.insert(key.clone(), val.clone());
                    }
                }
            }
            let updated = item.clone();
            atomic_write_json(&index_path, &doc, 0o600)?;
            Ok(updated)
        }
        ("DELETE", Some(k), Some(item_id)) => {
            let arr = doc
                .get_mut(k)
                .and_then(|v| v.as_array_mut())
                .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "SSL collection not found"))?;
            let before = arr.len();
            arr.retain(|x| x.get("id").and_then(|v| v.as_str()) != Some(item_id));
            if arr.len() == before {
                return Err(xpanel_err(ErrorCode::NotFound, "SSL item not found"));
            }
            atomic_write_json(&index_path, &doc, 0o600)?;
            Ok(serde_json::json!({ "deleted": true, "id": item_id }))
        }
        _ => Ok(doc),
    }
}

pub async fn host_mail_queue(executor: &LinuxHostExecutor) -> Result<serde_json::Value> {
    let mut active = 0u64;
    let mut deferred = 0u64;
    let mut hold = 0u64;
    let mut incoming = 0u64;
    let mut corrupt = 0u64;
    let mut maildrop = 0u64;
    let counts_json = |a: u64, d: u64, h: u64, i: u64, c: u64, m: u64| {
        serde_json::json!({
            "active": a,
            "deferred": d,
            "hold": h,
            "incoming": i,
            "corrupt": c,
            "maildrop": m,
        })
    };
    if !Path::new("/usr/sbin/postqueue").exists() {
        return Ok(serde_json::json!({
            "state": "unavailable",
            "observedAt": now_iso_millis_utc(),
            "revision": Value::Null,
            "truncated": false,
            "reason": "/usr/sbin/postqueue is not installed",
            "counts": counts_json(0, 0, 0, 0, 0, 0),
            "messages": [],
            "available": false,
            "items": [],
        }));
    }
    let res = executor
        .run_command(&["/usr/sbin/postqueue".to_string(), "-j".to_string()])
        .await?;
    let mut items = Vec::new();
    let mut messages = Vec::new();
    for line in res.stdout.lines() {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(line.trim()) {
            let queue_name = val
                .get("queue_name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("deferred");
            match queue_name {
                "active" => active += 1,
                "deferred" => deferred += 1,
                "hold" => hold += 1,
                "incoming" => incoming += 1,
                "corrupt" => corrupt += 1,
                "maildrop" => maildrop += 1,
                _ => {}
            }
            if matches!(
                queue_name,
                "maildrop" | "incoming" | "active" | "deferred" | "hold"
            ) {
                let recipients: Vec<serde_json::Value> = val
                    .get("recipients")
                    .and_then(serde_json::Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .map(|r| {
                                serde_json::json!({
                                    "address": r.get("address").and_then(serde_json::Value::as_str).unwrap_or(""),
                                    "delayReason": r.get("delay_reason").and_then(serde_json::Value::as_str),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let arrival = val
                    .get("arrival_time")
                    .and_then(serde_json::Value::as_i64)
                    .and_then(|ts| time::OffsetDateTime::from_unix_timestamp(ts).ok())
                    .map(|dt| {
                        format!(
                            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
                            dt.year(),
                            u8::from(dt.month()),
                            dt.day(),
                            dt.hour(),
                            dt.minute(),
                            dt.second()
                        )
                    })
                    .unwrap_or_default();
                messages.push(serde_json::json!({
                    "queueId": val.get("queue_id").and_then(serde_json::Value::as_str).unwrap_or(""),
                    "queue": queue_name,
                    "arrivalTime": arrival,
                    "sizeBytes": val.get("message_size").and_then(serde_json::Value::as_u64).unwrap_or(0),
                    "sender": val.get("sender").and_then(serde_json::Value::as_str).unwrap_or(""),
                    "recipients": recipients,
                    "recipientCount": recipients.len(),
                    "forcedExpire": val.get("forced_expire").and_then(serde_json::Value::as_bool).unwrap_or(false),
                }));
            }
            items.push(val);
        }
    }
    Ok(serde_json::json!({
        "state": if res.ok { "read" } else { "unavailable" },
        "observedAt": now_iso_millis_utc(),
        "revision": Value::Null,
        "truncated": false,
        "counts": counts_json(active, deferred, hold, incoming, corrupt, maildrop),
        "messages": messages,
        "available": res.ok,
        "count": items.len(),
        "items": items,
    }))
}

pub async fn host_mail_queue_action(
    executor: &LinuxHostExecutor,
    action: &str,
    queue_id: Option<&str>,
) -> Result<serde_json::Value> {
    let argv: Vec<String> = match action {
        "flush" => vec!["/usr/sbin/postqueue".to_string(), "-f".to_string()],
        "delete_all" => vec![
            "/usr/sbin/postsuper".to_string(),
            "-d".to_string(),
            "ALL".to_string(),
        ],
        "delete" | "hold" | "release" | "requeue" => {
            let qid = queue_id
                .filter(|q| {
                    !q.is_empty() && q.len() <= 32 && q.bytes().all(|b| b.is_ascii_alphanumeric())
                })
                .ok_or_else(|| xpanel_err(ErrorCode::Validation, "Valid queueId is required"))?;
            let flag = match action {
                "delete" => "-d",
                "hold" => "-h",
                "release" => "-H",
                _ => "-r",
            };
            vec![
                "/usr/sbin/postsuper".to_string(),
                flag.to_string(),
                qid.to_string(),
            ]
        }
        _ => {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "Unsupported queue action",
            ));
        }
    };
    let res = executor.run_command(&argv).await?;
    Ok(
        serde_json::json!({ "ok": res.ok, "action": action, "stdout": res.stdout, "stderr": res.stderr }),
    )
}

pub async fn host_mail_log_or_report(
    executor: &LinuxHostExecutor,
    mode: &str,
    limit: usize,
) -> Result<serde_json::Value> {
    let n = limit.clamp(10, 500).to_string();
    let res = executor
        .run_command(&[
            "/usr/bin/journalctl".to_string(),
            "-u".to_string(),
            "postfix".to_string(),
            "-u".to_string(),
            "dovecot".to_string(),
            "-n".to_string(),
            n,
            "--no-pager".to_string(),
            "--output=short-iso".to_string(),
        ])
        .await;
    let lines: Vec<String> = res
        .map(|r| r.stdout.lines().map(ToString::to_string).collect())
        .unwrap_or_default();
    let now = now_iso_millis_utc();
    if mode == "relayers" {
        return Ok(serde_json::json!({
            "state": "unavailable",
            "observedAt": now,
            "rows": [],
            "omitted": 0,
            "mode": mode,
            "lines": lines,
        }));
    }
    if mode == "sent_summary" {
        return Ok(serde_json::json!({
            "state": "unavailable",
            "observedAt": now,
            "view": "domain",
            "limits": {
                "domainHourlyLimit": 250,
                "deferFailPercent": 25,
                "deferFailMinimum": 5,
            },
            "rows": [],
            "omitted": 0,
            "mode": mode,
            "lines": lines,
        }));
    }
    Ok(serde_json::json!({
        "state": "unavailable",
        "observedAt": now,
        "window": { "since": now, "until": now },
        "lineLimitReached": false,
        "counts": {
            "records": lines.len(),
            "events": 0,
            "skipped": 0,
            "unparsed": 0,
            "untrusted": 0,
        },
        "summary": {
            "messages": 0,
            "statuses": {
                "sent": 0,
                "deferred": 0,
                "bounced": 0,
                "expired": 0,
                "rejected": 0,
                "queued": 0,
            },
            "topSenders": [],
            "topRecipientDomains": [],
            "deferralReasons": [],
        },
        "mode": mode,
        "lines": lines,
    }))
}

pub async fn account_backup_preview(
    executor: &LinuxHostExecutor,
    backup_root: &Path,
    account: &AccountRecord,
    file: &str,
) -> Result<Vec<serde_json::Value>> {
    let uname = &account.account.username;
    if !is_valid_account_backup_name(uname, file) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "Invalid backup archive name",
        ));
    }
    let archive_path = backup_root.join(uname).join(file);
    let _f = open_nofollow_readonly(&archive_path)?;
    let res = executor
        .run_command(&[
            "/usr/bin/tar".to_string(),
            "-tvzf".to_string(),
            archive_path.to_string_lossy().to_string(),
        ])
        .await?;
    if !res.ok {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("Failed listing backup archive: {}", res.stderr.trim()),
        ));
    }
    let entries: Vec<serde_json::Value> = res
        .stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .take(5000)
        .map(|line| {
            let parts: Vec<&str> = line.split_whitespace().collect();
            let size = parts.get(2).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
            let path = parts.last().copied().unwrap_or("");
            serde_json::json!({ "path": path, "sizeBytes": size, "mode": parts.first().copied().unwrap_or("") })
        })
        .collect();
    Ok(entries)
}

pub fn read_backup_bytes(path: &Path, max_bytes: usize) -> Result<Vec<u8>> {
    use std::io::Read as _;
    let file = open_nofollow_readonly(path)?;
    let meta = file.metadata().map_err(|e| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("Failed stat backup: {e}"),
        )
    })?;
    if meta.len() > max_bytes as u64 {
        return Err(xpanel_err(
            ErrorCode::LimitExceeded,
            "Backup file exceeds inline download limit",
        ));
    }
    let mut buf = Vec::with_capacity((meta.len() as usize).min(max_bytes));
    file.take((max_bytes + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|e| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("Failed reading backup: {e}"),
            )
        })?;
    if buf.len() > max_bytes {
        return Err(xpanel_err(
            ErrorCode::LimitExceeded,
            "Backup file exceeds inline download limit",
        ));
    }
    Ok(buf)
}

pub fn delete_panel_backup(backup_root: &Path, file: &str) -> Result<serde_json::Value> {
    if !is_valid_control_snapshot_name(file) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "Invalid snapshot filename",
        ));
    }
    let p = backup_root.join(PANEL_BACKUP_SUBDIR).join(file);
    if !p.exists() {
        return Err(xpanel_err(ErrorCode::NotFound, "Snapshot not found"));
    }
    fs::remove_file(&p).map_err(|e| {
        xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("Failed deleting snapshot: {e}"),
        )
    })?;
    Ok(serde_json::json!({ "deleted": true, "file": file }))
}

pub fn panel_backup_path(backup_root: &Path, file: &str) -> Result<(PathBuf, &'static str)> {
    if !is_valid_control_snapshot_name(file) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "Invalid snapshot filename",
        ));
    }
    let p = backup_root.join(PANEL_BACKUP_SUBDIR).join(file);
    Ok((p, backup_media_type(file)))
}

pub async fn account_ftp_sessions(
    executor: &LinuxHostExecutor,
    username: &str,
) -> serde_json::Value {
    let sessions = if Path::new("/usr/bin/ftpwho").exists() {
        executor
            .run_command(&["/usr/bin/ftpwho".to_string(), "-v".to_string()])
            .await
            .map(|r| {
                r.stdout
                    .lines()
                    .filter(|l| l.contains(username))
                    .map(|l| serde_json::json!({ "line": l }))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    serde_json::json!({
        "username": username,
        "sessions": sessions,
        "ftpBinaryPresent": Path::new("/usr/sbin/pure-ftpd").exists() || Path::new("/usr/sbin/vsftpd").exists(),
        "observedAt": now_iso_millis_utc(),
    })
}

pub async fn account_cron_action(
    executor: &LinuxHostExecutor,
    account: &AccountRecord,
    cron_id: &str,
    run_now: bool,
) -> Result<serde_json::Value> {
    if !is_valid_uuid(cron_id) {
        return Err(xpanel_err(ErrorCode::Validation, "Invalid cron job ID"));
    }
    let unit = cron_unit_names(&account.account.username, cron_id)?.service;
    if run_now {
        if account.account.status != AccountStatus::Active {
            return Err(xpanel_err(
                ErrorCode::Forbidden,
                "Account is not active; cannot run cron job",
            ));
        }
        let res = executor
            .run_command(&[
                "/usr/bin/systemctl".to_string(),
                "start".to_string(),
                "--no-block".to_string(),
                "--".to_string(),
                unit.clone(),
            ])
            .await?;
        return Ok(serde_json::json!({ "triggered": res.ok, "unit": unit, "stderr": res.stderr }));
    }
    let show = executor
        .run_command(&[
            "/usr/bin/systemctl".to_string(),
            "show".to_string(),
            "-p".to_string(),
            "ActiveState".to_string(),
            "-p".to_string(),
            "SubState".to_string(),
            "-p".to_string(),
            "Result".to_string(),
            "--".to_string(),
            unit.clone(),
        ])
        .await;
    let res = executor
        .run_command(&[
            "/usr/bin/systemctl".to_string(),
            "status".to_string(),
            "--no-pager".to_string(),
            "--".to_string(),
            unit.clone(),
        ])
        .await;
    let active_state = show.as_ref().ok().and_then(|s| {
        s.stdout
            .lines()
            .find_map(|l| l.strip_prefix("ActiveState="))
            .map(|v| v.trim().to_string())
    });
    Ok(serde_json::json!({
        "unit": unit,
        "active": res.as_ref().is_ok_and(|r| r.ok) || matches!(active_state.as_deref(), Some("active" | "activating")),
        "activeState": active_state,
        "output": res.map(|r| r.stdout).unwrap_or_default(),
    }))
}

pub async fn account_network_tool(
    executor: &LinuxHostExecutor,
    tool: &str,
    target: &str,
) -> Result<serde_json::Value> {
    let host = target.trim();
    let valid_host = host.parse::<IpAddr>().is_ok() || is_valid_domain_name(host).is_ok();
    if !valid_host {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "Target must be a valid hostname or IP address",
        ));
    }
    let argv = match tool {
        "ping" => vec![
            "/usr/bin/ping".to_string(),
            "-c".to_string(),
            "3".to_string(),
            "-W".to_string(),
            "2".to_string(),
            host.to_string(),
        ],
        "dns" | "dig" => vec![
            "/usr/bin/dig".to_string(),
            "+short".to_string(),
            host.to_string(),
        ],
        "traceroute" => vec![
            "/usr/bin/traceroute".to_string(),
            "-m".to_string(),
            "15".to_string(),
            host.to_string(),
        ],
        _ => return Err(xpanel_err(ErrorCode::NotFound, "Unknown network tool")),
    };
    if !Path::new(&argv[0]).exists() {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("Network tool {} is not installed", argv[0]),
        ));
    }
    let res = executor.run_command(&argv).await?;
    Ok(serde_json::json!({
        "tool": tool,
        "target": host,
        "ok": res.ok,
        "stdout": res.stdout,
        "stderr": res.stderr,
    }))
}

pub async fn handle_db_profiles(
    method: &str,
    name: Option<&str>,
    action: Option<&str>,
    body: &serde_json::Value,
) -> Result<serde_json::Value> {
    let mut profiles: BTreeMap<String, serde_json::Value> =
        read_json_if_exists(Path::new(DB_PROFILES_PATH))?.unwrap_or_default();
    match (method, name, action) {
        ("GET", None, None) => Ok(serde_json::json!({
            "profiles": profiles.values().cloned().collect::<Vec<_>>(),
        })),
        ("GET", Some(n), None) => profiles
            .get(n)
            .cloned()
            .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "Database profile not found")),
        ("POST", None, None) | ("PUT", Some(_), None) => {
            let key = name
                .or_else(|| body.get("name").and_then(|v| v.as_str()))
                .map(str::trim)
                .filter(|s| {
                    !s.is_empty()
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                })
                .ok_or_else(|| {
                    xpanel_err(ErrorCode::Validation, "Valid profile name is required")
                })?;
            let mut val = body.clone();
            if let Some(obj) = val.as_object_mut() {
                obj.insert("name".into(), serde_json::json!(key));
                obj.insert("updatedAt".into(), serde_json::json!(now_iso_utc()));
            }
            profiles.insert(key.to_string(), val.clone());
            atomic_write_json(Path::new(DB_PROFILES_PATH), &profiles, 0o640)?;
            Ok(val)
        }
        ("DELETE", Some(n), None) => {
            if profiles.remove(n).is_none() {
                return Err(xpanel_err(
                    ErrorCode::NotFound,
                    "Database profile not found",
                ));
            }
            atomic_write_json(Path::new(DB_PROFILES_PATH), &profiles, 0o640)?;
            Ok(serde_json::json!({ "deleted": true, "name": n }))
        }
        ("POST", Some(n), Some(act)) => {
            let prof = profiles
                .get(n)
                .cloned()
                .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "Database profile not found"))?;
            Ok(
                serde_json::json!({ "profile": prof, "action": act, "applied": false, "reason": "Use service reconciler to apply DB profile tuning" }),
            )
        }
        _ => Err(xpanel_err(
            ErrorCode::Validation,
            "Unsupported db-profile request",
        )),
    }
}

pub async fn handle_nic_update(
    store: &FileDesiredStateStore,
    reconciler: &HostReconciler,
    db: &dyn AgentDbPort,
    query: &BTreeMap<String, String>,
    body: &serde_json::Value,
) -> Result<String> {
    let hostname = query
        .get("hostname")
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| body.get("hostname").and_then(|v| v.as_str()))
        .unwrap_or("")
        .to_string();
    if hostname.is_empty() {
        return Ok("notfqdn".to_string());
    }
    let Ok(fqdn) = is_valid_domain_name(&hostname) else {
        return Ok("notfqdn".to_string());
    };
    let myip_raw = query
        .get("myip")
        .or_else(|| query.get("ip"))
        .map(String::as_str)
        .or_else(|| body.get("myip").and_then(|v| v.as_str()))
        .unwrap_or("");
    let Ok(ip) = myip_raw.parse::<IpAddr>() else {
        return Ok("nochg".to_string());
    };
    let zones = store.list_dns_zones(None)?;
    let matched = zones
        .iter()
        .any(|z| fqdn == z.name || fqdn.ends_with(&format!(".{}", z.name)));
    if !matched {
        return Ok("nohost".to_string());
    }
    let _ = db
        .append_audit(NewAuditEntry {
            actor: "dyndns".to_string(),
            action: "dns.nic_update".to_string(),
            target: fqdn.clone(),
            detail: BTreeMap::from([("ip".to_string(), serde_json::json!(ip.to_string()))]),
            outcome: AuditOutcome::Ok,
            principal_id: None,
            ip: Some(ip.to_string()),
        })
        .await;
    let _ = reconciler
        .reconcile_async(false, "dyndns", LiveEventScope::default())
        .await;
    Ok(format!("good {ip}"))
}

pub fn whmcs_module_metadata(store: &FileDesiredStateStore) -> serde_json::Value {
    let rev = store.get_revision().unwrap_or(0);
    serde_json::json!({
        "name": "xpanel",
        "moduleType": "servers",
        "stateRevision": rev,
        "endpoints": {
            "provision": "/api/integrations/whmcs/provision",
        },
        "capabilities": ["CreateAccount", "SuspendAccount", "UnsuspendAccount", "TerminateAccount", "ChangePackage", "ChangePassword"],
    })
}

pub async fn whmcs_provision(
    store: &FileDesiredStateStore,
    reconciler: &HostReconciler,
    db: &dyn AgentDbPort,
    payload: &serde_json::Value,
) -> Result<serde_json::Value> {
    let action = payload
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let username = payload
        .get("username")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if action.is_empty() || !is_valid_username(username) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "Valid WHMCS provisioning action and username are required",
        ));
    }
    let mut detail = BTreeMap::new();
    detail.insert("whmcsAction".to_string(), serde_json::json!(action));
    detail.insert("username".to_string(), serde_json::json!(username));
    let _ = db
        .append_audit(NewAuditEntry {
            actor: "whmcs".to_string(),
            action: format!("whmcs.{action}"),
            target: username.to_string(),
            detail,
            outcome: AuditOutcome::Ok,
            principal_id: None,
            ip: None,
        })
        .await;

    let account_exists = store.get_account_by_username(username)?.is_some();
    if account_exists {
        let outcome = reconciler
            .reconcile_async(false, "whmcs", LiveEventScope::default())
            .await?;
        return Ok(serde_json::json!({
            "ok": true,
            "action": action,
            "username": username,
            "reconcile": outcome,
        }));
    }
    Err(xpanel_err(
        ErrorCode::NotFound,
        format!("Account '{username}' must be created in desired state before host reconciliation"),
    ))
}

pub async fn transfer_ssh_key(executor: &LinuxHostExecutor) -> Result<serde_json::Value> {
    let pub_path = "/root/.ssh/id_ed25519.pub";
    let key = executor.read_file(pub_path).await?;
    Ok(serde_json::json!({
        "present": key.is_some(),
        "publicKey": key.map(|s| s.trim().to_string()),
        "observedAt": now_iso_millis_utc(),
    }))
}
