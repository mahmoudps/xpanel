//! Firewall ban management (`nftables` `xpanel_banned` / `xpanel_banned6`)
//! and systemd service manager (`/host/firewall/bans*`, `/host/service-manager*`).

use crate::crypto_util::sha256_hex;
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::LinuxHostExecutor;
use crate::host_jobs::job_summary;
use crate::ports::{AgentDbPort, DurableJobRecord, now_iso_utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use xpanel_core::{AuditOutcome, ErrorCode, Result, StoredMessage};
use xpanel_db::NewAuditEntry;

const NFT_BINARY: &str = "/usr/sbin/nft";
const NFT_TABLE: &str = "xpanel";
const BAN_SETS: [&str; 2] = ["xpanel_banned", "xpanel_banned6"];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BanEntry {
    pub address: String,
    pub timeout_sec: Option<u64>,
    pub expires_sec: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BanObservation {
    pub state: String,
    pub bans: Vec<BanEntry>,
    pub observed_at: String,
}

fn canonical_ip_cidr(raw: &str) -> Option<String> {
    let ip: IpAddr = raw.trim().parse().ok()?;
    match ip {
        IpAddr::V4(v4) => Some(format!("{v4}/32")),
        IpAddr::V6(v6) => Some(format!("{v6}/128")),
    }
}

pub fn parse_ban_set(stdout: &str) -> Option<Vec<BanEntry>> {
    let doc: serde_json::Value = serde_json::from_str(stdout).ok()?;
    let items = doc.get("nftables")?.as_array()?;
    let set = items.iter().find_map(|item| item.get("set"))?;
    let elems = set
        .get("elem")
        .and_then(|e| e.as_array())
        .map_or(&[][..], Vec::as_slice);
    let mut out = Vec::new();
    for raw in elems {
        let (val_str, timeout_sec, expires_sec) = if let Some(s) = raw.as_str() {
            (s.to_string(), None, None)
        } else {
            let elem = raw.get("elem")?;
            let val = elem.get("val").and_then(|v| v.as_str())?.to_string();
            let timeout = elem.get("timeout").and_then(|v| v.as_u64());
            let expires = elem.get("expires").and_then(|v| v.as_u64());
            (val, timeout, expires)
        };
        let address = canonical_ip_cidr(&val_str)?;
        out.push(BanEntry {
            address,
            timeout_sec,
            expires_sec,
        });
        if out.len() > 10_000 {
            return None;
        }
    }
    Some(out)
}

/// What the kernel filters now, read from the table the panel loads, whatever is saved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FirewallObservation {
    /// `read`, or `unavailable` when nftables did not answer; the rest is false then.
    pub state: &'static str,
    /// Incoming traffic no rule accepts is dropped.
    pub filtering: bool,
    /// Packet and connection limits per address are loaded.
    pub traffic_limits: bool,
    /// Banned addresses are refused.
    pub bans: bool,
    pub observed_at: String,
}

/// Reads `nft -j list chain inet xpanel input`; `None` when the output is not that chain.
fn input_chain(stdout: &str) -> Option<(bool, bool, bool)> {
    let doc: serde_json::Value = serde_json::from_str(stdout).ok()?;
    let items = doc["nftables"].as_array()?;
    let chain = items.iter().find_map(|item| item.get("chain"))?;
    let rules: String = items
        .iter()
        .filter_map(|item| item.get("rule"))
        .map(ToString::to_string)
        .collect();
    Some((
        chain["policy"] == "drop",
        rules.contains("\"@xp_"),
        rules.contains("\"@xpanel_banned\""),
    ))
}

pub async fn observe_firewall(executor: &LinuxHostExecutor) -> FirewallObservation {
    let answer = executor
        .run_command(
            &[
                nft_binary(),
                "-j",
                "list",
                "chain",
                "inet",
                NFT_TABLE,
                "input",
            ]
            .map(str::to_owned),
        )
        .await;
    let seen = match &answer {
        Ok(out) if out.ok => input_chain(&out.stdout),
        // nftables answered that the table is not loaded: nothing is filtered.
        Ok(out) if out.stderr.contains("No such file or directory") => Some((false, false, false)),
        _ => None,
    };
    let (filtering, traffic_limits, bans) = seen.unwrap_or_default();
    FirewallObservation {
        state: if seen.is_some() {
            "read"
        } else {
            "unavailable"
        },
        filtering,
        traffic_limits,
        bans,
        observed_at: now_iso_utc(),
    }
}

fn nft_binary() -> &'static str {
    if std::path::Path::new(NFT_BINARY).exists() {
        NFT_BINARY
    } else {
        "/usr/bin/nft"
    }
}

pub async fn read_bans(executor: &LinuxHostExecutor) -> BanObservation {
    let observed_at = now_iso_utc();
    let mut bans = Vec::new();
    let nft = nft_binary();
    for set_name in BAN_SETS {
        let Ok(res) = executor
            .run_command(&[
                nft.to_string(),
                "-j".to_string(),
                "list".to_string(),
                "set".to_string(),
                "inet".to_string(),
                NFT_TABLE.to_string(),
                set_name.to_string(),
            ])
            .await
        else {
            return BanObservation {
                state: "unavailable".to_string(),
                bans: Vec::new(),
                observed_at,
            };
        };
        if !res.ok {
            return BanObservation {
                state: "unavailable".to_string(),
                bans: Vec::new(),
                observed_at,
            };
        }
        let Some(parsed) = parse_ban_set(&res.stdout) else {
            return BanObservation {
                state: "unavailable".to_string(),
                bans: Vec::new(),
                observed_at,
            };
        };
        bans.extend(parsed);
    }
    bans.sort_by(|a, b| a.address.cmp(&b.address));
    BanObservation {
        state: "read".to_string(),
        bans,
        observed_at,
    }
}

pub async fn unban_addresses(
    executor: &LinuxHostExecutor,
    addresses: &[String],
) -> Result<serde_json::Value> {
    if addresses.is_empty() || addresses.len() > 64 {
        return Err(xpanel_err_detail(
            ErrorCode::Validation,
            "1 to 64 IP addresses are required",
            &[("stateChanged", serde_json::json!(false))],
        ));
    }
    let mut wanted = BTreeSet::new();
    for raw in addresses {
        let Some(canon) = canonical_ip_cidr(raw) else {
            return Err(xpanel_err_detail(
                ErrorCode::Validation,
                "1 to 64 IP addresses are required",
                &[("stateChanged", serde_json::json!(false))],
            ));
        };
        wanted.insert(canon);
    }
    let before = read_bans(executor).await;
    if before.state != "read" {
        return Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "the live ban sets could not be read; nothing was unbanned",
            &[("stateChanged", serde_json::json!(false))],
        ));
    }
    let banned_set: BTreeSet<&str> = before.bans.iter().map(|b| b.address.as_str()).collect();
    let missing: Vec<&str> = wanted
        .iter()
        .map(String::as_str)
        .filter(|addr| !banned_set.contains(addr))
        .collect();
    if !missing.is_empty() {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            "these addresses are not banned now; reload before retrying",
            &[
                ("stateChanged", serde_json::json!(false)),
                ("missing", serde_json::json!(missing)),
            ],
        ));
    }

    let nft = if std::path::Path::new(NFT_BINARY).exists() {
        NFT_BINARY
    } else {
        "/usr/bin/nft"
    };
    let mut v4 = Vec::new();
    let mut v6 = Vec::new();
    for addr in &wanted {
        if let Some(bare) = addr.strip_suffix("/32") {
            v4.push(bare.to_string());
        } else if let Some(bare) = addr.strip_suffix("/128") {
            v6.push(bare.to_string());
        }
    }
    if !v4.is_empty() {
        let _ = executor
            .run_command(&[
                nft.to_string(),
                "delete".to_string(),
                "element".to_string(),
                "inet".to_string(),
                NFT_TABLE.to_string(),
                BAN_SETS[0].to_string(),
                format!("{{ {} }}", v4.join(", ")),
            ])
            .await;
    }
    if !v6.is_empty() {
        let _ = executor
            .run_command(&[
                nft.to_string(),
                "delete".to_string(),
                "element".to_string(),
                "inet".to_string(),
                NFT_TABLE.to_string(),
                BAN_SETS[1].to_string(),
                format!("{{ {} }}", v6.join(", ")),
            ])
            .await;
    }

    let after = read_bans(executor).await;
    if after.state != "read" {
        return Err(xpanel_err_detail(
            ErrorCode::ServiceUnavailable,
            "the unban result could not be read back",
            &[
                ("stateChanged", serde_json::json!(true)),
                ("unknownOutcome", serde_json::json!(true)),
                ("verificationRequired", serde_json::json!(true)),
            ],
        ));
    }
    let still_set: BTreeSet<&str> = after.bans.iter().map(|b| b.address.as_str()).collect();
    let unbanned: Vec<String> = wanted
        .iter()
        .filter(|a| !still_set.contains(a.as_str()))
        .cloned()
        .collect();
    let still_banned: Vec<String> = wanted
        .iter()
        .filter(|a| still_set.contains(a.as_str()))
        .cloned()
        .collect();
    Ok(serde_json::json!({
        "unbanned": unbanned,
        "stillBanned": still_banned,
        "after": after,
    }))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceManagerRow {
    pub unit: String,
    pub load: Option<String>,
    pub active: Option<String>,
    pub sub: Option<String>,
    pub boot: Option<String>,
    pub restart: bool,
    pub boot_editable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceManagerView {
    pub state: String,
    pub observed_at: String,
    pub revision: Option<String>,
    pub boot_time: Option<u64>,
    pub units: Vec<ServiceManagerRow>,
    pub manage: bool,
}

const MANAGED_SERVICES: &[&str] = &[
    "nginx.service",
    "apache2.service",
    "httpd.service",
    "mariadb.service",
    "mysql.service",
    "postgresql.service",
    "redis-server.service",
    "redis.service",
    "valkey.service",
    "postfix.service",
    "dovecot.service",
    "pure-ftpd.service",
    "pdns.service",
    "opendkim.service",
    "cron.service",
    "cronie.service",
    "ssh.service",
    "sshd.service",
];

// Recovery may only restart a failed service the operator already enabled.
// It must never activate a disabled daemon or change its boot configuration.
const RECOVERY_SERVICES: &[&str] = &[
    "crond.service",
    "chrony.service",
    "chronyd.service",
    "systemd-timesyncd.service",
    "rsyslog.service",
    "syslog-ng.service",
    "prometheus-node-exporter.service",
    "node_exporter.service",
];

impl ServiceManagerRow {
    fn allows(&self, action: &str) -> bool {
        if self.load.as_deref() != Some("loaded") || self.boot.is_none() {
            return false;
        }
        let managed = MANAGED_SERVICES.contains(&self.unit.as_str());
        match action {
            "restart" => {
                managed
                    || (RECOVERY_SERVICES.contains(&self.unit.as_str())
                        && self.active.as_deref() == Some("failed")
                        && self.boot.as_deref() == Some("enabled"))
            }
            "enable" | "disable" => {
                managed && matches!(self.boot.as_deref(), Some("enabled" | "disabled"))
            }
            _ => false,
        }
    }
}

fn is_valid_unit_name(unit: &str) -> bool {
    !unit.is_empty()
        && unit.len() <= 128
        && unit.ends_with(".service")
        && unit
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'@'))
}

fn parse_boot_time(proc_stat: Option<&str>) -> Option<u64> {
    let text = proc_stat?;
    let line = text.lines().find(|l| l.starts_with("btime "))?;
    line.strip_prefix("btime ")?.trim().parse::<u64>().ok()
}

pub async fn read_service_manager(executor: &LinuxHostExecutor) -> ServiceManagerView {
    let observed_at = now_iso_utc();
    let boot_time = parse_boot_time(
        executor
            .read_file("/proc/stat")
            .await
            .ok()
            .flatten()
            .as_deref(),
    );

    let units_res = executor
        .run_command(&[
            "/usr/bin/systemctl".to_string(),
            "list-units".to_string(),
            "--type=service".to_string(),
            "--all".to_string(),
            "--plain".to_string(),
            "--no-legend".to_string(),
            "--no-pager".to_string(),
        ])
        .await;
    let files_res = executor
        .run_command(&[
            "/usr/bin/systemctl".to_string(),
            "list-unit-files".to_string(),
            "--plain".to_string(),
            "--no-legend".to_string(),
            "--no-pager".to_string(),
            // With `--type` systemd reads the units of every type and systemctl drops the others.
            "--".to_string(),
            "*.service".to_string(),
        ])
        .await;

    let (Ok(u), Ok(f)) = (units_res, files_res) else {
        return ServiceManagerView {
            state: "unavailable".to_string(),
            observed_at,
            revision: None,
            boot_time,
            units: Vec::new(),
            manage: false,
        };
    };
    if !u.ok
        || !f.ok
        || u.stdout.len() >= executor.max_output_bytes
        || f.stdout.len() >= executor.max_output_bytes
    {
        return ServiceManagerView {
            state: "unavailable".to_string(),
            observed_at,
            revision: None,
            boot_time,
            units: Vec::new(),
            manage: false,
        };
    }

    let mut rows = BTreeMap::<String, ServiceManagerRow>::new();
    for line in u.stdout.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 4 && is_valid_unit_name(parts[0]) {
            rows.insert(
                parts[0].to_string(),
                ServiceManagerRow {
                    unit: parts[0].to_string(),
                    load: Some(parts[1].to_string()),
                    active: Some(parts[2].to_string()),
                    sub: Some(parts[3].to_string()),
                    boot: None,
                    restart: false,
                    boot_editable: false,
                },
            );
        }
    }
    for line in f.stdout.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 2 && is_valid_unit_name(parts[0]) {
            let entry = rows
                .entry(parts[0].to_string())
                .or_insert_with(|| ServiceManagerRow {
                    unit: parts[0].to_string(),
                    load: None,
                    active: None,
                    sub: None,
                    boot: None,
                    restart: false,
                    boot_editable: false,
                });
            entry.boot = Some(parts[1].to_owned());
            entry.restart = entry.allows("restart");
            entry.boot_editable = entry.allows("enable");
        }
    }

    let units: Vec<ServiceManagerRow> = rows.into_values().collect();
    let rev = sha256_hex(
        serde_json::json!({ "units": units, "bootTime": boot_time })
            .to_string()
            .as_bytes(),
    );
    ServiceManagerView {
        state: "read".to_string(),
        observed_at,
        revision: Some(rev),
        boot_time,
        units,
        manage: true,
    }
}

/// What the operator is told when the host refused the action: the job alone would hide it.
fn action_failed(action: &str, unit: Option<&str>, why: &str) -> xpanel_core::XpanelError {
    let unit = unit.unwrap_or_default();
    let message = match action {
        "reboot" => format!("the server did not restart ({why})"),
        "enable" => format!("{unit} was not set to start at boot ({why})"),
        "disable" => format!("{unit} still starts at boot ({why})"),
        _ => format!("{unit} did not restart ({why})"),
    };
    xpanel_err(ErrorCode::ConfigTestFailed, message)
}

pub async fn execute_service_manager_action(
    executor: &LinuxHostExecutor,
    db: &dyn AgentDbPort,
    actor: &str,
    action: &str,
    unit: Option<&str>,
    expected_revision: &str,
) -> Result<serde_json::Value> {
    let observed = read_service_manager(executor).await;
    if observed.state != "read" {
        return Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "service inventory could not be verified",
            &[("stateChanged", serde_json::json!(false))],
        ));
    }
    if observed.revision.as_deref() != Some(expected_revision) {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            "service state changed; refresh before trying again",
            &[("stateChanged", serde_json::json!(false))],
        ));
    }

    if action == "reboot" {
        if observed.boot_time.is_none() {
            return Err(xpanel_err_detail(
                ErrorCode::PreconditionFailed,
                "boot time must be observable before reboot",
                &[("stateChanged", serde_json::json!(false))],
            ));
        }
    } else {
        let Some(u) = unit else {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "unit is required for service action",
            ));
        };
        let Some(row) = observed
            .units
            .iter()
            .find(|row| row.unit == u && row.allows(action))
        else {
            return Err(xpanel_err_detail(
                ErrorCode::Forbidden,
                "this service action is not in the reviewed allowlist",
                &[("stateChanged", serde_json::json!(false))],
            ));
        };
        if (action == "enable" && row.boot.as_deref() == Some("enabled"))
            || (action == "disable" && row.boot.as_deref() == Some("disabled"))
        {
            return Err(xpanel_err_detail(
                ErrorCode::Conflict,
                "service already has the requested boot state",
                &[("stateChanged", serde_json::json!(false))],
            ));
        }
    }

    let mut detail = BTreeMap::new();
    detail.insert("action".into(), serde_json::json!(action));
    detail.insert("verificationRequired".into(), serde_json::json!(true));
    db.append_audit(NewAuditEntry {
        actor: actor.to_string(),
        action: "services.manager.requested".to_string(),
        target: unit.unwrap_or("server").to_string(),
        detail,
        outcome: AuditOutcome::Ok,
        principal_id: None,
        ip: None,
    })
    .await?;

    let job_id = uuid::Uuid::new_v4().to_string();
    let kind = format!("services.manager.{action}");
    let (summary, detail) = job_summary(
        &StoredMessage::new(
            "{action, select, reboot {Reboot the server} enable {Start {unit} at boot} disable {Stop starting {unit} at boot} other {Restart {unit}}}",
            serde_json::json!({ "action": action, "unit": unit.unwrap_or_default() }),
        ),
        serde_json::json!({ "action": action, "unit": unit }),
    );
    let job = DurableJobRecord {
        id: job_id.clone(),
        kind: kind.clone(),
        reference_code: None,
        status: "running".to_string(),
        actor: actor.to_string(),
        account_id: None,
        attempt: 1,
        max_attempts: 1,
        idempotency_key: None,
        request_fingerprint: Some(expected_revision.to_string()),
        summary,
        detail,
        checkpoint: None,
        fencing_token: None,
        lease_owner: Some("xpanel-agent".to_string()),
        lease_expires_at: None,
        needs_attention: false,
        cancel_requested: false,
        error: None,
        failure_class: None,
        created_at: now_iso_utc(),
        updated_at: now_iso_utc(),
    };
    let (mut saved, _) = db.enqueue_durable_job(job).await?;

    let cmd_res = if action == "reboot" {
        executor
            .run_command(&[
                "/usr/sbin/shutdown".to_string(),
                "-r".to_string(),
                "+0".to_string(),
            ])
            .await
    } else {
        executor
            .run_command(&[
                "/usr/bin/systemctl".to_string(),
                action.to_string(),
                "--".to_string(),
                unit.unwrap().to_string(),
            ])
            .await
    };

    let failure = match cmd_res {
        Ok(r) if r.ok => None,
        Ok(r) => Some(action_failed(action, unit, r.stderr.trim())),
        Err(e) => Some(action_failed(action, unit, &e.message)),
    };
    saved.status = if failure.is_none() {
        "succeeded"
    } else {
        "failed"
    }
    .to_string();
    saved.error = failure.as_ref().map(|e| e.message.clone());
    saved.updated_at = now_iso_utc();
    let _ = db.update_durable_job(saved.clone()).await;
    if let Some(failure) = failure {
        return Err(failure);
    }

    Ok(serde_json::json!({
        "action": action,
        "unit": unit,
        "outcome": if action == "reboot" { "attempted" } else { "submitted" },
        "verificationRequired": true,
        "job": {
            "id": saved.id,
            "kind": saved.kind,
            "status": saved.status,
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_action_names_the_unit_and_the_reason() {
        let unit = Some("cron.service");
        for (action, message) in [
            ("restart", "cron.service did not restart (unit is masked)"),
            (
                "enable",
                "cron.service was not set to start at boot (unit is masked)",
            ),
            (
                "disable",
                "cron.service still starts at boot (unit is masked)",
            ),
        ] {
            let failure = action_failed(action, unit, "unit is masked");
            assert_eq!(failure.message, message);
            assert!(
                xpanel_core::translator(xpanel_core::Locale::Ar)
                    .translation(message)
                    .is_some(),
                "{message}"
            );
        }
    }

    #[test]
    fn the_kernel_chain_says_what_filters() {
        let chain = |policy: &str, rules: &str| {
            format!(
                r#"{{"nftables":[{{"metainfo":{{"version":"1.0.9"}}}},{{"chain":{{"family":"inet","table":"xpanel","name":"input","type":"filter","hook":"input","prio":0,"policy":"{policy}"}}}}{rules}]}}"#
            )
        };
        let banned = r#",{"rule":{"expr":[{"match":{"op":"==","left":{"payload":{"protocol":"ip","field":"saddr"}},"right":"@xpanel_banned"}},{"drop":null}]}}"#;
        let limited = r#",{"rule":{"expr":[{"set":{"op":"update","elem":{"payload":{"protocol":"ip","field":"saddr"}},"set":"@xp_tcp_ip"}}]}}"#;
        assert_eq!(input_chain(&chain("drop", "")), Some((true, false, false)));
        assert_eq!(
            input_chain(&chain("accept", &format!("{banned}{limited}"))),
            Some((false, true, true))
        );
        assert_eq!(input_chain(r#"{"nftables":[]}"#), None);
        assert_eq!(input_chain("nft: command not found"), None);
    }

    fn failed(unit: &str) -> ServiceManagerRow {
        ServiceManagerRow {
            unit: unit.to_owned(),
            load: Some("loaded".to_owned()),
            active: Some("failed".to_owned()),
            sub: Some("failed".to_owned()),
            boot: Some("enabled".to_owned()),
            // A cached capability must never authorize a changed service.
            restart: true,
            boot_editable: true,
        }
    }

    #[test]
    fn recovery_services_require_a_current_loaded_enabled_failure() {
        for unit in RECOVERY_SERVICES {
            let row = failed(unit);
            assert!(row.allows("restart"));
            for action in [
                "enable",
                "disable",
                "stop",
                "start",
                "reboot",
                "restart --force",
            ] {
                assert!(!row.allows(action));
            }
            for active in [Some("active"), Some("inactive"), Some("activating"), None] {
                let mut changed = row.clone();
                changed.active = active.map(str::to_owned);
                assert!(!changed.allows("restart"));
            }
            for boot in [Some("disabled"), Some("masked"), Some("static"), None] {
                let mut changed = row.clone();
                changed.boot = boot.map(str::to_owned);
                assert!(!changed.allows("restart"));
            }
            let mut unloaded = row;
            unloaded.load = Some("not-found".into());
            assert!(!unloaded.allows("restart"));
        }
    }

    #[test]
    fn service_recovery_does_not_authorize_other_units_or_expand_boot_edits() {
        assert!(failed("crond.service").allows("restart"));
        for unit in [
            "xpanel-agent.service",
            "systemd-networkd.service",
            "NetworkManager.service",
            "crond@user.service",
            "crond.service --now",
            "worker.service",
        ] {
            assert!(!failed(unit).allows("restart"));
        }
        let mut managed = failed("nginx.service");
        managed.active = Some("active".into());
        assert!(managed.allows("restart"));
        assert!(managed.allows("disable"));
        assert!(!managed.allows("reboot"));
    }
}
