//! Host and account operational handlers covering SSH keys,
//! host mail administration, server backups/downloads, FTP/Cron/Logs/DB inspection,
//! and DynDNS (`/nic/update`).

use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use xpanel_core::{AccountStatus, ErrorCode, Result};
use xpanel_os::systemd::cron_unit_names;

use crate::backups::{PANEL_BACKUP_SUBDIR, backup_media_type, is_valid_control_snapshot_name};
use crate::crypto_util::sha256_hex;
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::LinuxHostExecutor;
use crate::host_info::build_host_info;
use crate::journal::Journal;
use crate::ports::{AccountRecord, is_account_home, is_valid_uuid, now_iso_millis_utc};
use crate::reconciler::{HostReconciler, MissingConfig};
use crate::state_store::FileDesiredStateStore;

const SSH_MAX_KEYS: usize = 100;
const SSH_MIN_RSA_BITS: u32 = 3072;
const SSH_ADDABLE: [&str; 5] = [
    "ssh-ed25519",
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
    "ssh-rsa",
];

/// One authorized_keys line per sshd(8) AUTHORIZED_KEYS FILE FORMAT: the key and whether an
/// options prefix (comma-separated, spaces only inside double quotes) comes before it.
fn parse_authorized_line(line: &str) -> Option<(crate::root_ssh_keys::PublicKey, bool)> {
    let l = line.trim_start_matches([' ', '\t']).replace('\t', " ");
    if l.is_empty() || l.starts_with('#') {
        return None;
    }
    if let Ok(k) = crate::root_ssh_keys::parse_public_key(&l) {
        return Some((k, false));
    }
    let mut quoted = false;
    let mut escaped = false;
    for (i, c) in l.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ' ' if !quoted => {
                return crate::root_ssh_keys::parse_public_key(l[i..].trim_start())
                    .ok()
                    .map(|k| (k, true));
            }
            _ => {}
        }
    }
    None
}

fn ssh_key_addable(k: &crate::root_ssh_keys::PublicKey) -> bool {
    SSH_ADDABLE.contains(&k.key_type.as_str())
        && (k.key_type != "ssh-rsa" || k.bits >= SSH_MIN_RSA_BITS)
}

/// The account owner's authorized_keys view the SSH and Git pages store after every call.
fn ssh_keys_view(
    store: &FileDesiredStateStore,
    account: &AccountRecord,
    raw: Option<&str>,
    directory: Option<&'static str>,
    status: &str,
) -> serde_json::Value {
    let content = raw.unwrap_or_default();
    let mut keys = Vec::new();
    let mut unrecognized = Vec::new();
    for (idx, line) in content.split('\n').enumerate() {
        let t = line.trim_matches([' ', '\t', '\r']);
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        match parse_authorized_line(t) {
            Some((k, has_options)) => keys.push(serde_json::json!({
                "line": idx + 1,
                "type": k.key_type,
                "fingerprint": k.fingerprint,
                "comment": k.comment,
                "bits": k.bits,
                "hasOptions": has_options,
                "allowed": ssh_key_addable(&k),
            })),
            None => unrecognized.push(idx + 1),
        }
    }
    let usable = matches!(directory, None | Some("directory"));
    let reason = if !usable {
        Value::from("directory_unmanageable")
    } else if keys.len() >= SSH_MAX_KEYS {
        Value::from("capacity")
    } else {
        Value::Null
    };
    let plan_shell = store
        .get_plan(&account.account.plan_id)
        .ok()
        .flatten()
        .and_then(|p| p.shell)
        .map(|s| format!("{s:?}").to_ascii_lowercase())
        .unwrap_or_else(|| "disabled".to_owned());
    let port = store
        .get_server_settings()
        .ok()
        .flatten()
        .map(|s| s.ssh_port);
    serde_json::json!({
        "context": { "accountId": account.account.id, "username": account.account.username },
        "username": account.account.username,
        "file": {
            "path": ".ssh/authorized_keys",
            "exists": raw.is_some(),
            "revision": sha256_hex(content.as_bytes()),
            "directory": { "exists": directory.is_some(), "kind": directory },
        },
        "capacity": { "maxKeys": SSH_MAX_KEYS, "used": keys.len() },
        "capabilities": {
            "canAdd": usable && keys.len() < SSH_MAX_KEYS,
            "canRemove": usable && !keys.is_empty(),
            "reason": reason,
        },
        "keys": keys,
        "unrecognizedLines": unrecognized,
        "login": {
            "enabled": account.account.shell != xpanel_core::ShellAccess::None,
            "accountShell": format!("{:?}", account.account.shell).to_ascii_lowercase(),
            "planShell": plan_shell,
            "port": port,
            "source": "saved-configuration",
        },
        "openSessions": { "state": "unavailable", "count": Value::Null },
        "application": { "status": status },
    })
}

fn path_kind(p: &Path) -> Option<&'static str> {
    let meta = fs::symlink_metadata(p).ok()?;
    let t = meta.file_type();
    Some(if t.is_symlink() {
        "symlink"
    } else if t.is_dir() {
        "directory"
    } else {
        "file"
    })
}

/// The key file after one add or remove, the outcome and the key's fingerprint; the request names
/// exactly its fields and the revision of `current`.
fn plan_ssh_change(
    current: &str,
    method: &str,
    body: &serde_json::Value,
) -> Result<(String, &'static str, String)> {
    let unchanged = |code, msg: &str| {
        crate::error::xpanel_err_detail(code, msg, &[("stateChanged", serde_json::json!(false))])
    };
    let fields: &[&str] = match method {
        "POST" => &["expectedRevision", "key"],
        "DELETE" => &["expectedRevision", "fingerprint"],
        _ => {
            return Err(unchanged(
                ErrorCode::Validation,
                "Unsupported SSH key method",
            ));
        }
    };
    let obj = body.as_object();
    if obj.is_none_or(|o| {
        o.len() != 2
            || fields
                .iter()
                .any(|f| !o.get(*f).is_some_and(serde_json::Value::is_string))
    }) {
        return Err(unchanged(
            ErrorCode::Validation,
            &format!("SSH key requests take only {}", fields.join(" and ")),
        ));
    }
    if body["expectedRevision"].as_str() != Some(sha256_hex(current.as_bytes()).as_str()) {
        return Err(unchanged(
            ErrorCode::Conflict,
            "the key file changed; read it before retrying",
        ));
    }
    let (next, status, fingerprint) = if method == "POST" {
        let key = crate::root_ssh_keys::parse_public_key(body["key"].as_str().unwrap_or_default())?;
        if !ssh_key_addable(&key) {
            return Err(unchanged(
                ErrorCode::Validation,
                "only ssh-ed25519, ecdsa-sha2-nistp256/384/521 and ssh-rsa keys of 3072 bits or more can be added",
            ));
        }
        let keys = listed_keys(current);
        if keys.len() >= SSH_MAX_KEYS {
            return Err(unchanged(
                ErrorCode::PreconditionFailed,
                "the key file holds the most keys allowed",
            ));
        }
        if keys.iter().any(|(_, k)| k.fingerprint == key.fingerprint) {
            return Err(unchanged(
                ErrorCode::Conflict,
                "this key is already authorized",
            ));
        }
        let sep = if current.is_empty() || current.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        (
            format!("{current}{sep}{}\n", key.canonical_line),
            "added",
            key.fingerprint,
        )
    } else {
        let fp = body["fingerprint"].as_str().unwrap_or_default();
        let drop: std::collections::BTreeSet<usize> = listed_keys(current)
            .into_iter()
            .filter(|(_, k)| k.fingerprint == fp)
            .map(|(i, _)| i)
            .collect();
        if drop.is_empty() {
            return Err(unchanged(ErrorCode::NotFound, "key not found"));
        }
        let kept: Vec<&str> = current
            .split('\n')
            .enumerate()
            .filter(|(i, _)| !drop.contains(i))
            .map(|(_, l)| l)
            .collect();
        (kept.join("\n"), "removed", fp.to_owned())
    };
    Ok((next, status, fingerprint))
}

fn listed_keys(content: &str) -> Vec<(usize, crate::root_ssh_keys::PublicKey)> {
    content
        .split('\n')
        .enumerate()
        .filter_map(|(i, l)| parse_authorized_line(l.trim_end_matches('\r')).map(|(k, _)| (i, k)))
        .collect()
}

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
    let unchanged = |code, msg: &str| {
        crate::error::xpanel_err_detail(code, msg, &[("stateChanged", serde_json::json!(false))])
    };
    let ssh_dir = PathBuf::from(home).join(".ssh");
    let auth_path = ssh_dir.join("authorized_keys");
    let auth_str = auth_path.to_string_lossy().to_string();
    let read = || async {
        // A symlinked directory or key file belongs to the account, so root never follows it.
        let dir = path_kind(&ssh_dir);
        let file = path_kind(&auth_path);
        let dir = if file.is_some_and(|k| k != "file") {
            Some("symlink")
        } else {
            dir
        };
        let raw = if dir == Some("directory") {
            executor.read_file(&auth_str).await?
        } else {
            None
        };
        Ok::<_, xpanel_core::XpanelError>((dir, raw))
    };
    let (dir, raw) = read().await?;
    if method == "GET" {
        return Ok(ssh_keys_view(store, account, raw.as_deref(), dir, "read"));
    }
    if !matches!(dir, None | Some("directory")) {
        return Err(unchanged(
            ErrorCode::PreconditionFailed,
            "the .ssh folder is not a plain directory, so keys cannot be changed here",
        ));
    }
    let current = raw.clone().unwrap_or_default();
    let (next, status, fingerprint) = plan_ssh_change(&current, method, body)?;
    if dir.is_none() {
        xpanel_lifecycle::safe_path::ensure_dir(
            &ssh_dir,
            0o700,
            account.account.uid,
            account.account.gid,
        )
        .map_err(|e| {
            unchanged(
                ErrorCode::PreconditionFailed,
                &format!("the .ssh folder could not be created: {e}"),
            )
        })?;
    }
    executor
        .write_file(&auth_str, &next, 0o600, username, username)
        .await?;
    // The change is reported only once a fresh read shows it.
    let (dir, raw) = read().await?;
    let saved = raw.clone().unwrap_or_default();
    let present = listed_keys(&saved)
        .iter()
        .any(|(_, k)| k.fingerprint == fingerprint);
    if saved != next || present != (status == "added") {
        return Err(crate::error::xpanel_err_detail(
            ErrorCode::ServiceUnavailable,
            "the key file write could not be verified; read it before retrying",
            &[
                ("stateChanged", serde_json::json!(true)),
                ("unknownOutcome", serde_json::json!(true)),
            ],
        ));
    }
    Ok(ssh_keys_view(store, account, raw.as_deref(), dir, status))
}

/// The latest 200 failed sshd logins of a `journalctl --output=json --reverse` read:
/// `Failed <method> for [invalid user ]<user> from <address> port <port> ssh2`.
pub fn sshd_failures(journal_json: &str) -> Vec<Value> {
    journal_json
        .lines()
        .rev()
        .filter_map(|line| {
            let v: Value = serde_json::from_str(line).ok()?;
            let micros: i128 = v["__REALTIME_TIMESTAMP"].as_str()?.parse().ok()?;
            let message = v["MESSAGE"].as_str()?;
            let rest = message.strip_prefix("Failed ")?;
            let (method, rest) = rest.split_once(" for ")?;
            let rest = rest.strip_prefix("invalid user ").unwrap_or(rest);
            let (username, rest) = rest.rsplit_once(" from ")?;
            let address = rest.split_whitespace().next()?.parse::<IpAddr>().ok()?;
            let at = time::OffsetDateTime::from_unix_timestamp_nanos(micros * 1000).ok()?;
            let clean = |t: &str| t.chars().filter(|c| !c.is_control()).take(64).collect::<String>();
            Some(serde_json::json!({
                "at": format!(
                    "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
                    at.year(), at.month() as u8, at.day(), at.hour(), at.minute(), at.second(), at.millisecond()
                ),
                "address": address.to_string(),
                "username": clean(username),
                "method": clean(method),
            }))
        })
        .take(200)
        .collect()
}

/// The SSH daemon's unit: Debian names it `ssh`, RHEL `sshd`.
pub(crate) fn ssh_unit() -> &'static str {
    if Path::new("/lib/systemd/system/ssh.service").exists()
        || Path::new("/usr/lib/systemd/system/ssh.service").exists()
    {
        "ssh.service"
    } else {
        "sshd.service"
    }
}

const SSH_COUNT_LINES: usize = 30_000;

/// Each sign-in attempt logs one Accepted or Failed line. `complete` is false when older lines
/// were left out.
async fn count_ssh_logins(journal: &Journal<'_>, args: Vec<String>) -> Result<Value> {
    let Some((lines, cut)) = journal.newest(args, SSH_COUNT_LINES).await else {
        return Err(xpanel_err(
            ErrorCode::EngineUnavailable,
            "the SSH journal could not be read",
        ));
    };
    let of = |start: &str| lines.lines().filter(|l| l.starts_with(start)).count();
    Ok(serde_json::json!({
        "accepted": of("Accepted "),
        "failed": of("Failed "),
        "complete": !cut,
    }))
}

/// One open session is one unprivileged OpenSSH worker: `sshd: user@pts/0` or
/// `sshd-session: user@notty`, never the `[priv]`, `[net]` or `[accepted]` helpers.
fn is_ssh_session_worker(status: &str, cmdline: &str) -> bool {
    let field = |name: &str| {
        status
            .lines()
            .find_map(|l| l.strip_prefix(name))
            .map(str::trim)
    };
    if !matches!(field("Name:"), Some("sshd" | "sshd-session")) {
        return false;
    }
    if field("PPid:")
        .and_then(|p| p.parse::<u32>().ok())
        .unwrap_or(0)
        <= 1
    {
        return false;
    }
    let cmd = cmdline.trim_end_matches('\0').replace('\0', " ");
    if ["[priv]", "[net]", "[accepted]", "[listener]"]
        .iter()
        .any(|m| cmd.contains(m))
    {
        return false;
    }
    let Some(rest) = cmd
        .strip_prefix("sshd-session: ")
        .or_else(|| cmd.strip_prefix("sshd: "))
    else {
        return false;
    };
    let user = rest.split(['@', ' ']).next().unwrap_or("");
    !user.is_empty()
        && user
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

pub(crate) fn count_ssh_sessions() -> Option<usize> {
    let mut n = 0;
    for entry in fs::read_dir("/proc").ok()?.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let dir = entry.path();
        let (Ok(status), Ok(cmdline)) = (
            fs::read_to_string(dir.join("status")),
            fs::read(dir.join("cmdline")),
        ) else {
            continue;
        };
        if is_ssh_session_worker(&status, &String::from_utf8_lossy(&cmdline)) {
            n += 1;
        }
    }
    Some(n)
}

/// How sshd lets people in now, from its effective configuration: `sshd -T` counts every file the
/// daemon reads, the panel's and the others. `None` when it did not answer.
fn ssh_sign_in(effective: &str) -> Option<Value> {
    let value = |key: &str| {
        effective
            .lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix(' '))
            .map(str::trim)
    };
    Some(serde_json::json!({
        "passwordAuth": value("passwordauthentication")? == "yes",
        "rootLogin": match value("permitrootlogin")? {
            // The older name of the same setting, which some versions print.
            "without-password" => "prohibit-password",
            other => other,
        },
    }))
}

/// The SSH page's host facts: the daemon's unit state, sign-in counts from its journal and
/// the open sessions. A journal that cannot be read is an error, never a zero count.
pub async fn ssh_counters(executor: &LinuxHostExecutor) -> Result<Value> {
    let unit = ssh_unit();
    let show = executor
        .run_command(&[
            "/usr/bin/systemctl".to_string(),
            "show".to_string(),
            unit.to_string(),
            "--property=ActiveState,SubState,UnitFileState".to_string(),
        ])
        .await
        .ok()
        .filter(|r| r.ok);
    let prop = |key: &str| {
        show.as_ref().and_then(|r| {
            r.stdout
                .lines()
                .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
                .filter(|v| !v.is_empty())
                .map(str::to_owned)
        })
    };
    let mut counts = Vec::new();
    for today in [true, false] {
        let mut args = vec![
            "--unit".to_string(),
            unit.to_string(),
            "--no-pager".to_string(),
            "--output=cat".to_string(),
        ];
        if today {
            args.extend(["--since".to_string(), "today".to_string()]);
        }
        counts.push(count_ssh_logins(&Journal::new(executor), args).await?);
    }
    let sessions = count_ssh_sessions();
    let effective = executor
        .run_command(&["/usr/sbin/sshd", "-T"].map(str::to_owned))
        .await
        .ok()
        .filter(|r| r.ok)
        .and_then(|r| ssh_sign_in(&r.stdout));
    Ok(serde_json::json!({
        "observedAt": now_iso_millis_utc(),
        "service": {
            "active": prop("ActiveState"),
            "substate": prop("SubState"),
            "enabled": prop("UnitFileState"),
        },
        "signIn": effective,
        "today": counts[0],
        "total": counts[1],
        "openSessions": match sessions {
            Some(n) => serde_json::json!({ "state": "read", "count": n }),
            None => serde_json::json!({ "state": "unavailable", "count": null }),
        },
    }))
}

pub async fn host_security_ssh(
    executor: &LinuxHostExecutor,
    keys: Value,
    window: Option<&str>,
) -> Result<serde_json::Value> {
    let hours = match window.unwrap_or("24h") {
        "1h" => 1,
        "7d" => 168,
        "30d" => 720,
        _ => 24,
    };
    let mut args = crate::ssh_autoban::SSHD_LINES.map(str::to_owned).to_vec();
    args.extend([
        format!("--since=-{hours}h"),
        "--output=json".to_string(),
        "--output-fields=MESSAGE".to_string(),
        "--no-pager".to_string(),
    ]);
    let journal = Journal::new(executor).newest(args, 5000).await;
    let failed_items = journal
        .as_ref()
        .map(|(lines, _)| sshd_failures(lines))
        .unwrap_or_default();
    let now = now_iso_millis_utc();
    Ok(serde_json::json!({
        "observedAt": now,
        "window": window.unwrap_or("24h"),
        "ssh": {
            "observedAt": now,
            "service": { "active": Value::Null },
            "keys": keys,
            "failedLogins": {
                "state": if journal.is_some() { "read" } else { "unavailable" },
                "items": failed_items,
            },
        },
        "keyActions": { "add": true, "remove": true },
    }))
}

pub async fn host_configuration_health(
    executor: &LinuxHostExecutor,
    store: &FileDesiredStateStore,
    reconciler: &HostReconciler,
) -> Result<serde_json::Value> {
    let info = build_host_info(executor, store).await?;
    let drift = reconciler.settled_drift().await?;
    let desired_revision = store.read_snapshot().ok().map(|s| s.revision);
    let rev = desired_revision.map_or_else(|| "0".to_owned(), |r| r.to_string());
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
        "desired": desired_revision.map(|revision| serde_json::json!({ "revision": revision })),
        "drift": drift_status,
        "manifest": manifest_status,
        "managedFiles": (!drift.manifest_missing).then_some(drift.managed_files),
        "targets": targets,
        "tests": tests,
        "canRepair": can_repair,
        "repairReason": repair_reason,
        "configChecks": info.get("configChecks").cloned().unwrap_or_else(|| serde_json::json!({})),
        "rawDrift": drift,
    }))
}

/// Bind the optional create-only request to a sole missing target in this generation.
fn configuration_repair_target(
    view: &Value,
    body: &Value,
) -> Result<(String, String, Option<MissingConfig>)> {
    let obj = body
        .as_object()
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "a JSON object is required"))?;
    let target = obj
        .get("target")
        .and_then(Value::as_str)
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "target is required"))?;
    let missing = match obj.get("expectedReason") {
        None => false,
        Some(reason) if reason == "missing" => true,
        Some(_) => return Err(xpanel_err(ErrorCode::Validation, "operation unavailable")),
    };
    let stale = obj.get("expectedGenerationId") != Some(&view["generation"]["id"])
        || obj.get("expectedGenerationChecksum") != Some(&view["generation"]["checksum"])
        || obj
            .get("expectedRevision")
            .is_some_and(|r| r != &view["revision"]);
    let conflict = || {
        xpanel_err_detail(
            ErrorCode::Conflict,
            "the configuration changed since it was read; read it again",
            &[("reason", serde_json::json!("REVISION_MISMATCH"))],
        )
    };
    if view["generation"].is_null() || stale {
        return Err(conflict());
    }
    let guard = if missing {
        if !matches!(view["targets"].as_array().map(Vec::as_slice), Some([entry])
            if entry["token"] == target && entry["path"] == target && entry["reason"] == "missing")
        {
            return Err(conflict());
        }
        Some(MissingConfig {
            generation: view["generation"]["id"].as_u64().ok_or_else(conflict)?,
            revision: view["revision"]
                .as_str()
                .and_then(|v| v.parse().ok())
                .filter(|n| *n > 0)
                .ok_or_else(conflict)?,
        })
    } else {
        None
    };
    if view["canRepair"] != true {
        return Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "this configuration cannot be repaired now",
            &[("reason", view["repairReason"].clone())],
        ));
    }
    let entry = view["targets"]
        .as_array()
        .and_then(|t| t.iter().find(|e| e["token"] == target))
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::NotFound,
                "the target is not a drifted managed file",
            )
        })?;
    Ok((
        entry["path"].as_str().unwrap_or_default().to_owned(),
        entry["expectedChecksum"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        guard,
    ))
}

/// Restores one drifted managed file, then reads the configuration again: the target must be
/// gone from the drift list, or the repair is reported as unverified.
pub async fn repair_configuration_target(
    executor: &LinuxHostExecutor,
    store: &FileDesiredStateStore,
    reconciler: &HostReconciler,
    body: &Value,
) -> Result<Value> {
    let before = host_configuration_health(executor, store, reconciler).await?;
    let (path, expected, guard) = configuration_repair_target(&before, body)?;
    reconciler
        .restore_managed_file(&path, &expected, guard)
        .await?;
    let view = host_configuration_health(executor, store, reconciler).await?;
    let still = view["targets"]
        .as_array()
        .is_some_and(|t| t.iter().any(|e| e["path"] == path.as_str()));
    if still
        || (guard.is_some()
            && (view["drift"] != "clean" || view["generation"] != before["generation"]))
    {
        return Err(xpanel_err_detail(
            ErrorCode::ServiceUnavailable,
            "the file was written but still differs from the active generation; review it on the server",
            &[
                ("stateChanged", serde_json::json!(true)),
                ("verificationRequired", serde_json::json!(true)),
            ],
        ));
    }
    Ok(serde_json::json!({ "outcome": "repaired", "path": path, "view": view }))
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

/// Where systemd keeps when a `Persistent=true` timer last ran: the time of the file.
pub const TIMER_STAMPS: &str = "/var/lib/systemd/timers";

fn stamp(stamps: &Path, username: &str, job: &str) -> Result<PathBuf> {
    let timer = cron_unit_names(username, job)?.timer;
    Ok(stamps.join(format!("stamp-{timer}")))
}

/// When each of `jobs` last ran here, in milliseconds since the epoch. A job that never had a
/// timer here is left out.
pub fn task_times(stamps: &Path, username: &str, jobs: &[String]) -> Result<Value> {
    let mut times = serde_json::Map::new();
    for job in jobs {
        let at = match fs::metadata(stamp(stamps, username, job)?).and_then(|m| m.modified()) {
            Ok(at) => at,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(xpanel_err(ErrorCode::ServiceUnavailable, e.to_string())),
        };
        let ms = at
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        times.insert(job.clone(), Value::from(u64::try_from(ms).unwrap_or(0)));
    }
    Ok(Value::Object(times))
}

/// Saves `times` (as `task_times` answers them) for the jobs of an account whose tasks are off:
/// each timer then goes on from there, so a run that was missed is made up once and one that was
/// made is not repeated. A task that is gone here is left out, and systemd takes no time of the
/// future.
pub fn set_task_times(stamps: &Path, username: &str, jobs: &[String], times: &Value) -> Result<()> {
    let failed = |e: std::io::Error| xpanel_err(ErrorCode::ServiceUnavailable, e.to_string());
    fs::create_dir_all(stamps).map_err(failed)?;
    for (job, at) in times.as_object().into_iter().flatten() {
        let Some(at) = at.as_u64().filter(|_| jobs.contains(job)) else {
            continue;
        };
        let at = (UNIX_EPOCH + Duration::from_millis(at)).min(SystemTime::now());
        fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(stamp(stamps, username, job)?)
            .and_then(|file| file.set_modified(at))
            .map_err(failed)?;
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_task_goes_on_from_its_last_run_on_the_other_server() {
        let dir = crate::test_dir::TestDir::new("xpanel-task-times");
        let stamps = dir.join("timers");
        let jobs = [
            "3ae0f5c4-6f0e-4d5e-8f43-0c8e5f0a1b2c",
            "8d1c7a90-2b3f-4f6a-9d6e-5a4b3c2d1e0f",
        ]
        .map(str::to_owned);
        let none = task_times(&stamps, "alice", &jobs).unwrap();
        assert_eq!(none, serde_json::json!({}), "no timer ran here yet");
        let ran = serde_json::json!({ jobs[0].as_str(): 1_766_000_000_123_u64 });
        set_task_times(&stamps, "alice", &jobs, &ran).unwrap();
        assert_eq!(task_times(&stamps, "alice", &jobs).unwrap(), ran);
        // The name systemd reads for the timer of the task.
        let stamp = format!("stamp-xpanel-cron-alice-{}.timer", jobs[0]);
        assert!(stamps.join(stamp).exists());

        // A clock ahead of this one gives the present, and a task that is not here is left out.
        let ahead = serde_json::json!({ jobs[1].as_str(): 9_999_999_999_999_u64 });
        set_task_times(&stamps, "alice", &jobs, &ahead).unwrap();
        let saved = task_times(&stamps, "alice", &jobs).unwrap();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        assert!(u128::from(saved[&jobs[1]].as_u64().unwrap()) <= now.as_millis());
        let gone = dir.join("gone");
        set_task_times(&gone, "alice", &jobs[1..], &ran).unwrap();
        assert_eq!(task_times(&gone, "alice", &jobs).unwrap(), none);
    }

    #[test]
    fn sshd_reports_its_effective_sign_in_settings() {
        let seen =
            ssh_sign_in("port 22\npasswordauthentication no\npermitrootlogin without-password\n");
        assert_eq!(
            seen,
            Some(serde_json::json!({ "passwordAuth": false, "rootLogin": "prohibit-password" }))
        );
        assert_eq!(ssh_sign_in("port 22\n"), None);
    }

    const K1: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAINi03cct7ntdqNGe/O18ZWujAesm5ZQBrCU82YgVyCWo laptop";
    const K1_FP: &str = "SHA256:11/Y0rGkg3DxIaiSvr2vuLO+y2rprJXAIs7ZJ7qC3hc";
    const K2: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFcFDS4wJdgnhty+yVvbxEx3HFwzz4kWKLIe5/yYsZ+4 ci";
    const K2_FP: &str = "SHA256:zYf2kFrq5F7uuBGTqLNyi4OjER4HZGuwRocmQ9DBzr4";
    const RSA_2048: &str = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQCiORli3d20ZrWWhikGcbVbwiNlr+HbQR8c3M/KIxV8/eKMSwErFzVzNAOMnsKJ77QaqVZrRUWzK33RnPZ2HpAI2vvILGqZyo0CkiDPWR3YPpDS+Uor8rH7Oporv0bnTqElRsdgxSBGJQuJH8TA7kvtMCEI5Rurp9vNJQledCpm8Mq+DihLVQZRHxfIc03mKknoDpXunMqAlVxrRic2QxEBs49zE1DG5LUv16KuPVnOozZVi71U0s8dG3a4fQGdkEkfiXiaBReVK7pQ2BYhE+0pyWH3HtFgoBz+A0++5KrpSaPBgVU/0ziQznYtQR4WmdDfS6zZ7jx3Tee3VLWWwPI1 old";

    fn req(current: &str, field: &str, value: &str) -> serde_json::Value {
        serde_json::json!({ "expectedRevision": sha256_hex(current.as_bytes()), field: value })
    }

    #[test]
    fn removal_matches_the_ssh_keygen_fingerprint_and_keeps_every_other_line() {
        let current = format!("# deploy keys\n{K1}\ncommand=\"/bin/true\",no-pty {K2}\n");
        let keys = listed_keys(&current);
        assert_eq!(keys.len(), 2);
        assert_eq!(
            (keys[0].1.fingerprint.as_str(), keys[0].1.bits),
            (K1_FP, 256)
        );
        assert_eq!(keys[1].1.fingerprint, K2_FP);
        assert!(
            parse_authorized_line(&format!("command=\"/bin/true\",no-pty {K2}"))
                .is_some_and(|(_, o)| o)
        );

        let (next, status, fp) =
            plan_ssh_change(&current, "DELETE", &req(&current, "fingerprint", K2_FP)).unwrap();
        assert_eq!((status, fp.as_str()), ("removed", K2_FP));
        assert_eq!(next, format!("# deploy keys\n{K1}\n"));

        // A fingerprint that is not in the file, a stale revision or an extra field change nothing.
        let err = plan_ssh_change(&next, "DELETE", &req(&next, "fingerprint", K2_FP)).unwrap_err();
        assert_eq!(err.code, ErrorCode::NotFound);
        let err =
            plan_ssh_change(&next, "DELETE", &req(&current, "fingerprint", K1_FP)).unwrap_err();
        assert_eq!(err.code, ErrorCode::Conflict);
        let mut extra = req(&next, "fingerprint", K1_FP);
        extra["id"] = serde_json::json!("x");
        assert_eq!(
            plan_ssh_change(&next, "DELETE", &extra).unwrap_err().code,
            ErrorCode::Validation
        );
        // Two fields of other names are refused as well.
        for (method, field) in [("POST", "label"), ("DELETE", "key")] {
            let other = req(&next, field, "x");
            let err = plan_ssh_change(&next, method, &other).unwrap_err();
            assert_eq!(err.code, ErrorCode::Validation);
        }
    }

    #[test]
    fn adding_appends_one_canonical_line_and_refuses_duplicates_and_short_rsa() {
        let current = K1.to_owned();
        let (next, status, fp) = plan_ssh_change(
            &current,
            "POST",
            &req(&current, "key", &format!("  {K2}  ")),
        )
        .unwrap();
        assert_eq!((status, fp.as_str()), ("added", K2_FP));
        assert_eq!(next, format!("{K1}\n{K2}\n"));
        let err = plan_ssh_change(&next, "POST", &req(&next, "key", K1)).unwrap_err();
        assert_eq!(err.code, ErrorCode::Conflict);
        let err = plan_ssh_change(&next, "POST", &req(&next, "key", RSA_2048)).unwrap_err();
        assert_eq!(err.code, ErrorCode::Validation);
    }

    use serde_json::json;

    fn view(can_repair: bool) -> Value {
        json!({
            "revision": "7",
            "generation": { "id": 4, "checksum": "7" },
            "canRepair": can_repair,
            "repairReason": if can_repair { "ready" } else { "no_drift" },
            "targets": [{ "token": "/etc/nginx/nginx.conf", "path": "/etc/nginx/nginx.conf", "expectedChecksum": "abc" }],
        })
    }

    #[test]
    fn ssh_session_workers_follow_the_openssh_process_names() {
        let st =
            |name: &str, ppid: u32| format!("Name:\t{name}\nPPid:\t{ppid}\nUid:\t1000\t1000\n");
        assert!(is_ssh_session_worker(
            &st("sshd", 900),
            "sshd: alice@pts/0\0"
        ));
        assert!(is_ssh_session_worker(
            &st("sshd-session", 900),
            "sshd-session: alice@notty\0"
        ));
        assert!(!is_ssh_session_worker(
            &st("sshd", 900),
            "sshd: alice [priv]\0"
        ));
        assert!(!is_ssh_session_worker(
            &st("sshd", 1),
            "sshd: /usr/sbin/sshd -D [listener] 0 of 10-100 startups\0"
        ));
        assert!(!is_ssh_session_worker(
            &st("bash", 900),
            "sshd: alice@pts/0\0"
        ));
    }

    #[tokio::test]
    async fn ssh_counts_follow_the_openssh_lines_and_say_when_older_ones_are_left_out() {
        let dir = crate::test_dir::TestDir::new("xpanel-ssh-counts");
        let executor = LinuxHostExecutor::default();
        let file = dir.join("journal");
        let journal = Journal::of_file(&executor, &file);
        let few = "Accepted publickey for root from 203.0.113.1 port 22 ssh2\nFailed password for x from 198.51.100.7 port 1 ssh2\nFailed password for y\nConnection closed\n";
        std::fs::write(&file, few).unwrap();
        assert_eq!(
            count_ssh_logins(&journal, vec![]).await.unwrap(),
            json!({ "accepted": 1, "failed": 2, "complete": true })
        );
        let failed =
            "Failed password for invalid user administrator from 198.51.100.7 port 51234 ssh2\n";
        let many = failed.repeat(SSH_COUNT_LINES);
        assert!(many.len() > crate::executor::DEFAULT_MAX_OUTPUT_BYTES);
        std::fs::write(&file, many).unwrap();
        assert_eq!(
            count_ssh_logins(&journal, vec![]).await.unwrap(),
            json!({ "accepted": 0, "failed": 30_000, "complete": false })
        );
    }

    #[test]
    fn failed_ssh_logins_come_from_the_journal() {
        let journal = [
            r#"{"__REALTIME_TIMESTAMP":"1765879200000000","MESSAGE":"Failed password for invalid user admin from 198.51.100.7 port 51234 ssh2"}"#,
            r#"{"__REALTIME_TIMESTAMP":"1765879260500000","MESSAGE":"Failed publickey for root from 2001:db8::7 port 22 ssh2"}"#,
            r#"{"__REALTIME_TIMESTAMP":"1765879270000000","MESSAGE":"Accepted publickey for root from 203.0.113.1 port 22 ssh2"}"#,
        ]
        .join("\n");
        let items = sshd_failures(&journal);
        assert_eq!(items.len(), 2);
        assert_eq!(
            items[0],
            json!({ "at": "2025-12-16T10:01:00.500Z", "address": "2001:db8::7", "username": "root", "method": "publickey" })
        );
        assert_eq!(items[1]["username"], "admin");
        assert_eq!(items[1]["address"], "198.51.100.7");
    }

    #[test]
    fn a_configuration_repair_names_the_generation_it_saw_and_one_drifted_target() {
        let body = json!({ "target": "/etc/nginx/nginx.conf", "expectedGenerationId": 4, "expectedGenerationChecksum": "7" });
        assert_eq!(
            configuration_repair_target(&view(true), &body).unwrap(),
            ("/etc/nginx/nginx.conf".to_owned(), "abc".to_owned(), None)
        );
        let mut stale = body.clone();
        stale["expectedGenerationId"] = json!(3);
        assert_eq!(
            configuration_repair_target(&view(true), &stale)
                .unwrap_err()
                .code,
            ErrorCode::Conflict
        );
        let mut revision = body.clone();
        revision["expectedRevision"] = json!("6");
        assert_eq!(
            configuration_repair_target(&view(true), &revision)
                .unwrap_err()
                .code,
            ErrorCode::Conflict
        );
        let mut other = body.clone();
        other["target"] = json!("/etc/passwd");
        assert_eq!(
            configuration_repair_target(&view(true), &other)
                .unwrap_err()
                .code,
            ErrorCode::NotFound
        );
        assert_eq!(
            configuration_repair_target(&view(false), &body)
                .unwrap_err()
                .code,
            ErrorCode::PreconditionFailed
        );
    }

    #[test]
    fn missing_config_requires_the_sole_drift_to_still_be_missing() {
        let mut view = view(true);
        let mut body = json!({"target":"/etc/nginx/nginx.conf", "expectedGenerationId":4,
            "expectedGenerationChecksum":"7","expectedRevision":"7","expectedReason":"missing"});
        view["targets"][0]["reason"] = json!("missing");
        assert_eq!(
            configuration_repair_target(&view, &body).unwrap().2,
            Some(MissingConfig {
                generation: 4,
                revision: 7
            })
        );
        for reason in [
            json!("content_mismatch"),
            json!("metadata_mismatch"),
            Value::Null,
        ] {
            view["targets"][0]["reason"] = reason;
            assert_eq!(
                configuration_repair_target(&view, &body).unwrap_err().code,
                ErrorCode::Conflict
            );
        }
        view["targets"][0]["reason"] = json!("missing");
        view["targets"]
            .as_array_mut()
            .unwrap()
            .push(json!({"path":"/other"}));
        assert_eq!(
            configuration_repair_target(&view, &body).unwrap_err().code,
            ErrorCode::Conflict
        );
        view["targets"] = json!([]);
        assert_eq!(
            configuration_repair_target(&view, &body).unwrap_err().code,
            ErrorCode::Conflict
        );
        for reason in [Value::Null, json!("content_mismatch")] {
            body["expectedReason"] = reason;
            assert_eq!(
                configuration_repair_target(&view, &body).unwrap_err().code,
                ErrorCode::Validation
            );
        }
    }
}
