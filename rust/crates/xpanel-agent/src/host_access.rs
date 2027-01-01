//! Who may do what on the host besides signing in: what hosting accounts may not connect to (remote
//! mail ports and the metadata of the cloud, rules of the panel's own firewall table), the
//! traceroute tools, and the administrator group the
//! distribution grants elevation to (`sudo` on Debian and Ubuntu, `wheel` on EL).

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::sync::Arc;

use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{AccountStatus, ErrorCode, OsFamily, Result};
use xpanel_state::validate::{MAX_ACCOUNT_UID, MIN_ACCOUNT_UID};

use crate::host_call::{self as call, HostCall, invalid, refused, revision, save, saved};
use crate::ports::now_iso_millis_utc;
use crate::routes::AgentAppState;
use crate::state_store::read_json_if_exists;

const TRACEROUTE_FILE: &str = "security-tools/traceroute.json";
const NFT: &str = "/usr/sbin/nft";

/// A saved switch that puts rules into the `output` chain of the panel's firewall table.
struct FirewallSwitch {
    file: &'static str,
    /// What its rules carry in the running ruleset.
    comment: &'static str,
    /// Where nothing is saved.
    default: bool,
}

const SMTP: FirewallSwitch = FirewallSwitch {
    file: "security-tools/smtp-restrictions.json",
    comment: "xpanel: smtp restriction",
    default: false,
};
const METADATA: FirewallSwitch = FirewallSwitch {
    file: "security-tools/cloud-metadata.json",
    comment: "xpanel: cloud metadata",
    default: true,
};

/// Where a cloud answers with the identity of the server, its start-up script and often keys to the
/// customer's cloud account, each address from its maker's own page: most clouds, AWS containers,
/// Alibaba, Scaleway, the platform of Azure.
const METADATA_V4: &str =
    "168.63.129.16, 169.254.42.42, 169.254.169.254, 169.254.170.2, 169.254.170.23, 100.100.100.200";
/// AWS and its containers, Google, Oracle, Akamai, Scaleway, OpenStack.
const METADATA_V6: &str = "fd00:ec2::254, fd00:ec2::23, fd20:ce::254, fd00:c1::a9fe:a9fe, fd00:a9fe:a9fe::1, fd00:42::42, fe80::a9fe:a9fe";

/// Debian installs the real tools as `*.db` behind alternatives; EL installs plain names.
const TRACEROUTE_TOOLS: [&str; 8] = [
    "/usr/bin/traceroute",
    "/usr/bin/traceroute6",
    "/usr/bin/traceroute.db",
    "/usr/bin/traceroute6.db",
    "/usr/bin/tcptraceroute.db",
    "/usr/bin/tracepath",
    "/usr/bin/tracepath6",
    "/usr/sbin/traceroute",
];

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SwitchPolicy {
    enabled: bool,
}

/// `null` leaves the tools as the distribution installed them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TraceroutePolicy {
    allowed: Option<bool>,
}

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    Router::new()
        .route(
            "/host/security-tools/smtp-restrictions",
            call::get(|op| switch_view(op, &SMTP)).merge(call::put(|op| switch_save(op, &SMTP))),
        )
        .route(
            "/host/security-tools/cloud-metadata",
            call::get(|op| switch_view(op, &METADATA))
                .merge(call::put(|op| switch_save(op, &METADATA))),
        )
        .route(
            "/host/security-tools/traceroute",
            call::get(traceroute_view).merge(call::put(traceroute_save)),
        )
        .route(
            "/host/security-tools/admin-group",
            call::get(group_view).merge(call::post(group_change)),
        )
}

/// What the firewall refuses to hosting accounts on its way out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Refused {
    smtp: bool,
    metadata: bool,
}

impl Default for Refused {
    fn default() -> Self {
        Self {
            smtp: SMTP.default,
            metadata: METADATA.default,
        }
    }
}

impl Refused {
    /// A file that does not hold stops the generation instead of opening what it closed.
    pub(crate) fn read(state_root: &Path) -> Result<Self> {
        let on = |switch: &FirewallSwitch| {
            let path = state_root.join(xpanel_state::paths::server_file(switch.file));
            let saved = read_json_if_exists::<SwitchPolicy>(&path)?;
            Ok::<_, xpanel_core::XpanelError>(saved.map_or(switch.default, |p| p.enabled))
        };
        Ok(Self {
            smtp: on(&SMTP)?,
            metadata: on(&METADATA)?,
        })
    }

    pub(crate) fn rules(self, os: &xpanel_os::XpanelOsProfile) -> Vec<String> {
        let mut rules = Vec::new();
        if self.metadata {
            // A website has nginx, Apache or OpenLiteSpeed (`nobody`) ask for it too, through a
            // proxy to a name that leads there. Some clouds answer DNS at the same address.
            let who = format!(
                "meta skuid {{ {MIN_ACCOUNT_UID}-{MAX_ACCOUNT_UID}, 100000-4294967294, \"{}\", \"{}\", \"nobody\" }}",
                os.paths.nginx_user, os.paths.apache_user
            );
            for (family, addresses) in [("ip", METADATA_V4), ("ip6", METADATA_V6)] {
                rules.push(format!(
                    "{family} daddr {{ {addresses} }} {who} tcp dport != 53 reject with tcp reset comment \"{}\"",
                    METADATA.comment
                ));
            }
        }
        if self.smtp {
            // Local delivery stays open: every address of this host routes through `lo`. The mail
            // server and the other services sit below the account UID range.
            rules.push("oif \"lo\" accept".to_owned());
            rules.push(format!(
                "meta skuid {MIN_ACCOUNT_UID}-{MAX_ACCOUNT_UID} tcp dport {{ 25, 465, 587 }} reject with tcp reset comment \"{}\"",
                SMTP.comment
            ));
        }
        rules
    }
}

/// The running ruleset carries the rule, or it does not; the saved switch alone proves nothing.
fn ruleset_has(listing: &str, comment: &str) -> Option<bool> {
    let listing: Value = serde_json::from_str(listing).ok()?;
    Some(
        listing["nftables"]
            .as_array()?
            .iter()
            .any(|item| item["rule"]["comment"] == comment),
    )
}

fn saved_switch(op: &HostCall, switch: &FirewallSwitch) -> Result<SwitchPolicy> {
    Ok(saved(&op.state, switch.file)?.unwrap_or(SwitchPolicy {
        enabled: switch.default,
    }))
}

async fn switch_view(op: HostCall, switch: &'static FirewallSwitch) -> Result<Value> {
    let policy = saved_switch(&op, switch)?;
    let argv = [NFT, "-j", "list", "table", "inet", "xpanel"].map(str::to_owned);
    let active = if Path::new(NFT).is_file() {
        let listing = op.state.executor.run_command(&argv).await.ok();
        listing
            .filter(|r| r.ok)
            .and_then(|r| ruleset_has(&r.stdout, switch.comment))
    } else {
        None
    };
    Ok(json!({
        "revision": revision(&policy),
        "policy": policy,
        "active": active,
        "application": match active {
            None => "unavailable",
            Some(active) if active == policy.enabled => "applied",
            Some(_) => "drift",
        },
        "observedAt": now_iso_millis_utc(),
    }))
}

async fn switch_save(op: HostCall, switch: &'static FirewallSwitch) -> Result<Value> {
    let previous = saved_switch(&op, switch)?;
    let next: SwitchPolicy = op.policy(&previous)?;
    op.save_and_apply(switch.file, &previous, &next).await?;
    switch_view(op, switch).await
}

fn traceroute_mode(allowed: bool) -> u32 {
    if allowed { 0o755 } else { 0o700 }
}

/// The real tools with their modes; a link is never followed.
fn traceroute_tools() -> Vec<(&'static str, u32)> {
    TRACEROUTE_TOOLS
        .into_iter()
        .filter_map(|path| {
            let facts = fs::symlink_metadata(path).ok()?;
            (facts.is_file() && facts.uid() == 0).then_some((path, facts.mode() & 0o7777))
        })
        .collect()
}

fn apply_traceroute(policy: &TraceroutePolicy) -> Result<()> {
    let Some(allowed) = policy.allowed else {
        return Ok(());
    };
    let wanted = traceroute_mode(allowed);
    for (path, mode) in traceroute_tools() {
        if mode != wanted {
            fs::set_permissions(path, fs::Permissions::from_mode(wanted)).map_err(|e| {
                crate::error::xpanel_err(
                    ErrorCode::ServiceUnavailable,
                    format!("the traceroute tools could not be changed: {e}"),
                )
            })?;
        }
    }
    Ok(())
}

/// A package update installs the tools with its own mode, so the saved choice is applied nightly.
pub(crate) fn reapply_traceroute(state: &AgentAppState) -> Result<()> {
    apply_traceroute(&saved(state, TRACEROUTE_FILE)?.unwrap_or_default())
}

async fn traceroute_view(op: HostCall) -> Result<Value> {
    let policy: TraceroutePolicy = saved(&op.state, TRACEROUTE_FILE)?.unwrap_or_default();
    let tools = traceroute_tools();
    let application = match policy.allowed {
        _ if tools.is_empty() => "not_installed",
        None => "unmanaged",
        Some(allowed) if tools.iter().all(|(_, m)| *m == traceroute_mode(allowed)) => "applied",
        Some(_) => "drift",
    };
    let tools: Vec<Value> = tools
        .iter()
        .map(|(path, mode)| json!({ "path": path, "mode": format!("{mode:04o}") }))
        .collect();
    Ok(json!({
        "revision": revision(&policy),
        "policy": policy,
        "application": application,
        "tools": tools,
        "observedAt": now_iso_millis_utc(),
    }))
}

async fn traceroute_save(op: HostCall) -> Result<Value> {
    let previous: TraceroutePolicy = saved(&op.state, TRACEROUTE_FILE)?.unwrap_or_default();
    let next: TraceroutePolicy = op.policy(&previous)?;
    if next.allowed.is_none() {
        return Err(invalid(
            "traceroute_choice",
            "choose whether accounts may use traceroute",
        ));
    }
    apply_traceroute(&next)?;
    save(&op.state, TRACEROUTE_FILE, &next)?;
    traceroute_view(op).await
}

fn admin_group(state: &AgentAppState) -> &'static str {
    match state.os.family {
        OsFamily::Debian => "sudo",
        OsFamily::Rhel => "wheel",
    }
}

/// The members of `getent group <name>`: `name:password:GID:member,member`.
fn parse_group(line: &str, group: &str) -> Option<Vec<String>> {
    let fields: Vec<&str> = line.trim().split(':').collect();
    match fields.as_slice() {
        [name, _, gid, members] if *name == group && gid.parse::<u32>().is_ok() => Some(
            members
                .split(',')
                .filter(|m| !m.is_empty())
                .map(str::to_owned)
                .collect(),
        ),
        _ => None,
    }
}

/// `None` when the group does not exist.
async fn group_members(state: &AgentAppState, group: &str) -> Result<Option<Vec<String>>> {
    let argv = ["/usr/bin/getent", "group", group].map(str::to_owned);
    let entry = state.executor.run_command(&argv).await?;
    if !entry.ok && entry.stdout.trim().is_empty() {
        return Ok(None);
    }
    parse_group(&entry.stdout, group).map(Some).ok_or_else(|| {
        refused(
            ErrorCode::ServiceUnavailable,
            "group_unreadable",
            "the group entry could not be read",
        )
    })
}

async fn group_view(op: HostCall) -> Result<Value> {
    let group = admin_group(&op.state);
    let members = group_members(&op.state, group).await?;
    let accounts = op.state.store.list_account_records()?;
    let held = members.as_deref().unwrap_or_default();
    Ok(json!({
        "group": group,
        "state": if members.is_some() { "read" } else { "group_missing" },
        "members": held.iter().map(|name| json!({
            "username": name,
            "account": accounts.iter().any(|a| a.account.username == *name),
        })).collect::<Vec<_>>(),
        "accounts": accounts
            .iter()
            .filter(|a| a.account.status == AccountStatus::Active)
            .map(|a| json!({
                "username": a.account.username,
                "member": held.contains(&a.account.username),
            }))
            .collect::<Vec<_>>(),
        "observedAt": now_iso_millis_utc(),
    }))
}

/// Adds or removes one hosting account. Any other member was put there outside the panel and
/// stays as it is. The change is reported only when the group shows it.
async fn group_change(op: HostCall) -> Result<Value> {
    let username = op.body["username"].as_str().unwrap_or("");
    let wanted = match op.body["action"].as_str() {
        Some("add") => true,
        Some("remove") => false,
        _ => return Err(invalid("admin_group_action", "choose add or remove")),
    };
    let group = admin_group(&op.state);
    let account = op
        .state
        .store
        .get_account_by_username(username)?
        .ok_or_else(|| {
            refused(
                ErrorCode::Forbidden,
                "not_a_hosting_account",
                "only hosting accounts are managed here; other members stay as they are",
            )
        })?
        .account;
    if wanted && account.status != AccountStatus::Active {
        return Err(refused(
            ErrorCode::PreconditionFailed,
            "account_not_active",
            "only an active account can become an administrator",
        ));
    }
    if account.uid < MIN_ACCOUNT_UID {
        return Err(refused(
            ErrorCode::Forbidden,
            "system_account",
            "system accounts are never added to or removed from the administrator group",
        ));
    }
    let Some(before) = group_members(&op.state, group).await? else {
        return Err(refused(
            ErrorCode::PreconditionFailed,
            "group_missing",
            "the administrator group does not exist on this server",
        ));
    };
    if before.contains(&account.username) != wanted {
        let switch = if wanted { "-a" } else { "-d" };
        let argv = ["/usr/bin/gpasswd", switch, &account.username, group].map(str::to_owned);
        op.state.executor.run_command(&argv).await?;
        let after = group_members(&op.state, group).await?.unwrap_or_default();
        if after.contains(&account.username) != wanted {
            return Err(crate::error::xpanel_err_detail(
                ErrorCode::ServiceUnavailable,
                "the group change could not be verified; review the group before retrying",
                &[("verificationRequired", json!(true))],
            ));
        }
    }
    group_view(op).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_running_ruleset_decides_whether_a_switch_holds() {
        let with = r#"{"nftables":[{"rule":{"comment":"xpanel: smtp restriction"}}]}"#;
        assert_eq!(ruleset_has(with, SMTP.comment), Some(true));
        assert_eq!(ruleset_has(with, METADATA.comment), Some(false));
        let without = r#"{"nftables":[{"table":{}}]}"#;
        assert_eq!(ruleset_has(without, SMTP.comment), Some(false));
        assert_eq!(ruleset_has("", SMTP.comment), None);
    }

    #[test]
    fn the_metadata_addresses_are_addresses() {
        let all = |list: &str, v6: bool| {
            list.split(", ").all(|a| {
                a.parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_ipv6() == v6)
            })
        };
        assert!(all(METADATA_V4, false) && all(METADATA_V6, true));
    }

    #[test]
    fn group_members_come_from_one_exact_entry() {
        assert_eq!(
            parse_group("wheel:x:10:alice,bob\n", "wheel"),
            Some(vec!["alice".to_owned(), "bob".to_owned()])
        );
        assert_eq!(parse_group("sudo:x:27:\n", "sudo"), Some(Vec::new()));
        assert_eq!(parse_group("sudo:x:27:alice\n", "wheel"), None);
        assert_eq!(parse_group("", "wheel"), None);
    }
}
