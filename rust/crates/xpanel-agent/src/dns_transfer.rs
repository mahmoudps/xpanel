//! Zone transfers to secondary nameservers. The applied peers and the Remote Service IPs
//! nameservers become one PowerDNS drop-in of the generation; what is reported comes from the
//! running server's own settings, never from the saved list.

use std::collections::BTreeSet;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::validation::{cidr_contains, parse_cidr};
use xpanel_core::{ErrorCode, Result};
use xpanel_os::XpanelOsProfile;

use crate::dns_host::{HostRun, current_config_argv};
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::{ConfigTestSpec, HostAction, LinuxHostExecutor};
use crate::reconciler::RenderedConfigFile;
use crate::state_store::read_json_if_exists;

/// The saved peers, with the ones last applied, under `security-tools/` of the server scope.
pub const STATE_KEY: &str = "dns-cluster";
const PDNS_SERVER: &str = "/usr/sbin/pdns_server";
pub const DROP_IN: &str = "xpanel-cluster.conf";
/// Where a pdns.conf this product wrote reads its drop-ins.
const INCLUDE_DIR: &str = "/etc/powerdns/xpanel.d";
/// The first line of the pdns.conf the installer writes; any other file belongs to the admin.
const INSTALLED_HEADER: &str = "# Managed by xPanel fresh BIND installation";
const MAX_PEERS: usize = 16;
/// PowerDNS always answers its own host.
const LOOPBACK: [&str; 2] = ["127.0.0.0/8", "::1"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Peer {
    pub name: String,
    pub address: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Saved {
    pub peers: Vec<Peer>,
    /// The peers the generation renders; a saved change waits here until it is applied.
    #[serde(default)]
    pub applied: Vec<Peer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied_at: Option<String>,
}

fn invalid(message: &str) -> xpanel_core::XpanelError {
    xpanel_err_detail(
        ErrorCode::Validation,
        message,
        &[("stateChanged", json!(false))],
    )
}

/// At most 16 distinct peers, each a lowercase host name and one unicast address.
pub fn parse_peers(value: &Value) -> Result<Vec<Peer>> {
    let peers: Vec<Peer> = serde_json::from_value(value.clone())
        .map_err(|_| invalid("peers must be a list of entries with a name and an address"))?;
    if peers.len() > MAX_PEERS {
        return Err(invalid("at most 16 secondary nameservers can be listed"));
    }
    for p in &peers {
        if !crate::dns_host::is_zone(&p.name) {
            return Err(invalid(
                "the peer name must be a lowercase fully qualified host name",
            ));
        }
        let unicast = p.address.parse::<std::net::IpAddr>().is_ok_and(|ip| {
            ip.to_string() == p.address
                && !ip.is_unspecified()
                && !ip.is_loopback()
                && !ip.is_multicast()
                && match ip {
                    std::net::IpAddr::V4(v4) => v4.octets()[0] != 0 && v4.octets()[0] < 224,
                    std::net::IpAddr::V6(v6) => v6.to_ipv4_mapped().is_none(),
                }
        });
        if !unicast {
            return Err(invalid("the peer address must be one unicast IP address"));
        }
    }
    let names: BTreeSet<_> = peers.iter().map(|p| &p.name).collect();
    let addresses: BTreeSet<_> = peers.iter().map(|p| &p.address).collect();
    if names.len() != peers.len() || addresses.len() != peers.len() {
        return Err(invalid("peer names and addresses must be distinct"));
    }
    Ok(peers)
}

/// The saved peers; a file that does not parse is refused, never read as an empty list.
pub fn read_saved(root: &Path) -> Result<Saved> {
    let rel = xpanel_state::paths::server_file(&format!("security-tools/{STATE_KEY}.json"));
    Ok(read_json_if_exists(&root.join(rel))?.unwrap_or_default())
}

fn remote_nameservers(root: &Path) -> Result<Vec<String>> {
    Ok(
        read_json_if_exists::<xpanel_os::validate::RemoteServiceIps>(
            &root.join(xpanel_state::paths::server_file("remote-service-ips.json")),
        )?
        .map(|r| xpanel_os::validate::validate_remote_service_ips(&r))
        .transpose()?
        .map(|r| r.nameservers)
        .unwrap_or_default(),
    )
}

/// `key=value` lines of PowerDNS settings; a later line wins.
fn setting<'t>(text: &'t str, key: &str) -> Option<&'t str> {
    text.lines()
        .filter_map(|l| l.split('#').next()?.split_once('='))
        .filter(|(k, _)| k.trim() == key)
        .map(|(_, v)| v.trim())
        .next_back()
}

fn entries(value: &str) -> BTreeSet<&str> {
    value
        .split([',', ' ', '\t'])
        .filter(|v| !v.is_empty())
        .collect()
}

/// Loopback, the peers in their order, then the nameservers not already listed.
fn transfer_list(peers: &[Peer], nameservers: &[String]) -> Vec<String> {
    let mut out: Vec<String> = LOOPBACK.iter().map(|s| (*s).to_owned()).collect();
    for address in peers.iter().map(|p| &p.address).chain(nameservers) {
        if !out.contains(address) {
            out.push(address.clone());
        }
    }
    out
}

/// The drop-in: transfers for loopback, the peers and the nameservers, NOTIFY to the peers.
/// Nothing is rendered while there is nobody to transfer to.
pub fn render(peers: &[Peer], nameservers: &[String]) -> Option<String> {
    if peers.is_empty() && nameservers.is_empty() {
        return None;
    }
    let mut out = format!(
        "# Managed by xPanel: zone transfers to secondary nameservers. Manual edits are overwritten.\nallow-axfr-ips={}\n",
        transfer_list(peers, nameservers).join(",")
    );
    if !peers.is_empty() {
        let notify: Vec<&str> = peers.iter().map(|p| p.address.as_str()).collect();
        out.push_str(&format!("primary=yes\nalso-notify={}\n", notify.join(",")));
    }
    Some(out)
}

/// The drop-in directory a pdns.conf reads, when it is under the PowerDNS configuration.
fn include_dir(conf: &str) -> Option<String> {
    let dir = setting(conf, "include-dir")?.trim_end_matches('/');
    (["/etc/powerdns/", "/etc/pdns/"]
        .iter()
        .any(|p| dir.starts_with(p))
        && !dir.contains(".."))
    .then(|| dir.to_owned())
}

/// The installer's pdns.conf with the drop-in directory added; `None` for an admin's own file.
fn with_include_dir(conf: &str) -> Option<String> {
    conf.starts_with(INSTALLED_HEADER).then(|| {
        format!(
            "{}\ninclude-dir={INCLUDE_DIR}\n",
            conf.trim_end_matches('\n')
        )
    })
}

fn refuse(message: &str, reason: &str) -> xpanel_core::XpanelError {
    xpanel_err_detail(
        ErrorCode::PreconditionFailed,
        message,
        &[("stateChanged", json!(false)), ("reason", json!(reason))],
    )
}

/// Makes the pdns.conf the installer wrote read the drop-in directory. An admin's own file is
/// never edited: without an include-dir there, transfers cannot be managed.
pub async fn ensure_include_dir(executor: &LinuxHostExecutor, os: &XpanelOsProfile) -> Result<()> {
    if !Path::new(PDNS_SERVER).exists() {
        return Err(xpanel_err_detail(
            ErrorCode::EngineUnavailable,
            "PowerDNS is not installed on this server",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("powerdns_not_installed")),
            ],
        ));
    }
    let path = &os.paths.powerdns_conf;
    let conf = executor
        .read_file(path)
        .await?
        .ok_or_else(|| refuse("pdns.conf could not be read", "powerdns_unreadable"))?;
    if include_dir(&conf).is_some() {
        return Ok(());
    }
    if setting(&conf, "include-dir").is_some() {
        return Err(refuse(
            "pdns.conf reads its include-dir from outside the PowerDNS configuration directory",
            "include_dir_not_admitted",
        ));
    }
    let next = with_include_dir(&conf).ok_or_else(|| {
        refuse(
            "pdns.conf is not managed by xPanel and has no include-dir; add one to apply these peers",
            "include_dir_missing",
        )
    })?;
    executor
        .run_action(&HostAction::EnsureDir {
            path: INCLUDE_DIR.to_owned(),
            mode: 0o755,
            owner: "root".to_owned(),
            group: "root".to_owned(),
        })
        .await?;
    executor
        .write_file(path, &next, 0o644, "root", "root")
        .await?;
    let checked = executor.run_test(&config_test()).await;
    if checked.as_ref().is_ok_and(|r| r.ok) {
        return Ok(());
    }
    executor
        .write_file(path, &conf, 0o644, "root", "root")
        .await?;
    Err(refuse(
        "PowerDNS refused the drop-in directory; pdns.conf was put back",
        "powerdns_config_refused",
    ))
}

fn config_test() -> ConfigTestSpec {
    ConfigTestSpec {
        name: "powerdns".to_owned(),
        argv: vec![PDNS_SERVER.to_owned(), "--config=check".to_owned()],
        inputs: Vec::new(),
    }
}

/// Whether the saved state needs a drop-in, so pdns.conf must read the directory.
pub fn needed(root: &Path) -> Result<bool> {
    Ok(!read_saved(root)?.applied.is_empty() || !remote_nameservers(root)?.is_empty())
}

/// The drop-in of the applied peers, PowerDNS's own check of it and the restart that loads it
/// (PowerDNS reads these settings only at start).
pub fn compile(
    root: &Path,
    os: &XpanelOsProfile,
    files: &mut Vec<RenderedConfigFile>,
    tests: &mut Vec<ConfigTestSpec>,
    post_actions: &mut Vec<HostAction>,
) -> Result<()> {
    let Some(dir) = std::fs::read_to_string(&os.paths.powerdns_conf)
        .ok()
        .and_then(|conf| include_dir(&conf))
    else {
        return Ok(());
    };
    let path = format!("{dir}/{DROP_IN}");
    let content = render(&read_saved(root)?.applied, &remote_nameservers(root)?);
    if content.is_none() && !Path::new(&path).exists() {
        return Ok(());
    }
    if let Some(content) = content {
        files.push(RenderedConfigFile {
            path: path.clone(),
            content,
            mode: 0o644,
            owner: "root".to_owned(),
            group: "root".to_owned(),
        });
    }
    tests.push(config_test());
    post_actions.push(HostAction::RestartOnChange {
        unit: format!(
            "{}.service",
            os.service_unit(xpanel_os::types::ServiceRole::Powerdns)
        ),
        inputs: vec![path],
    });
    Ok(())
}

/// What the running server allows, beside the saved peers. `application` is `applied` only when
/// the running transfer and notify lists are exactly the saved ones.
fn describe(saved: &Saved, nameservers: &[String], running: Option<&str>) -> Value {
    let Some(text) = running else {
        return json!({
            "state": "unavailable",
            "application": "unavailable",
            "peers": saved.peers.iter().map(|p| json!({
                "name": p.name, "address": p.address, "transferAllowed": null, "notified": null,
            })).collect::<Vec<_>>(),
            "nameservers": nameservers.iter().map(|n| json!({ "network": n, "transferAllowed": null })).collect::<Vec<_>>(),
        });
    };
    // Absent from the differences means PowerDNS runs with its default: loopback only.
    let allowed = setting(text, "allow-axfr-ips").map_or_else(|| LOOPBACK.into(), entries);
    let on = |key: &str| setting(text, key).is_some_and(|v| matches!(v, "yes" | "true" | "on"));
    let disabled = on("disable-axfr");
    let notified = if on("primary") || on("master") {
        setting(text, "also-notify")
            .map(entries)
            .unwrap_or_default()
    } else {
        BTreeSet::new()
    };
    let admits = |address: &str| {
        !disabled
            && address.parse().is_ok_and(|ip| {
                allowed
                    .iter()
                    .filter_map(|n| parse_cidr(n))
                    .any(|n| cidr_contains(&n, &ip))
            })
    };
    let expected = transfer_list(&saved.peers, nameservers);
    let exact = (saved.peers.is_empty() && nameservers.is_empty()
        || allowed == expected.iter().map(String::as_str).collect())
        && notified == saved.peers.iter().map(|p| p.address.as_str()).collect()
        && (!disabled || expected.len() == LOOPBACK.len());
    let application = match exact {
        true if saved.peers.is_empty() => "single_node",
        true => "applied",
        false if saved.peers != saved.applied => "pending",
        false => "drift",
    };
    json!({
        "state": "read",
        "application": application,
        "peers": saved.peers.iter().map(|p| json!({
            "name": p.name,
            "address": p.address,
            "transferAllowed": admits(&p.address),
            "notified": notified.contains(p.address.as_str()),
        })).collect::<Vec<_>>(),
        "nameservers": nameservers.iter().map(|n| json!({
            "network": n,
            "transferAllowed": !disabled && allowed.contains(n.as_str()),
        })).collect::<Vec<_>>(),
    })
}

/// Reads the running server's settings through its control socket.
pub async fn observe<H: HostRun>(host: &H, root: &Path, saved: &Saved) -> Result<Value> {
    let running = host.run(current_config_argv()).await;
    Ok(describe(
        saved,
        &remote_nameservers(root)?,
        running.ok.then_some(running.stdout.as_str()),
    ))
}

/// The refusal when PowerDNS runs without the applied peers after the restart.
pub fn unproven() -> xpanel_core::XpanelError {
    xpanel_err(
        ErrorCode::ServiceUnavailable,
        "PowerDNS does not run with these peers after the change; the previous peers were put back",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(name: &str, address: &str) -> Peer {
        Peer {
            name: name.into(),
            address: address.into(),
        }
    }

    #[test]
    fn peers_are_distinct_unicast_hosts() {
        let ok = json!([{ "name": "ns2.example.net", "address": "198.51.100.53" }, { "name": "ns3.example.net", "address": "2001:db8::53" }]);
        assert_eq!(parse_peers(&ok).unwrap().len(), 2);
        for bad in [
            json!([{ "name": "ns2", "address": "198.51.100.53" }]),
            json!([{ "name": "NS2.example.net", "address": "198.51.100.53" }]),
            json!([{ "name": "ns2.example.net", "address": "127.0.0.1" }]),
            json!([{ "name": "ns2.example.net", "address": "0.0.0.0" }]),
            json!([{ "name": "ns2.example.net", "address": "198.51.100.0/24" }]),
            json!([{ "name": "ns2.example.net", "address": "2001:DB8::53" }]),
            json!([{ "name": "ns2.example.net", "address": "198.51.100.53\nlaunch=" }]),
            json!([{ "name": "ns2.example.net", "address": "198.51.100.53", "port": 53 }]),
            json!([{ "name": "a.example.net", "address": "198.51.100.53" }, { "name": "b.example.net", "address": "198.51.100.53" }]),
            json!({}),
        ] {
            assert!(parse_peers(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_drop_in_admits_peers_and_nameservers_and_notifies_only_peers() {
        assert_eq!(render(&[], &[]), None);
        let only_remote = render(&[], &["203.0.113.0/28".into()]).unwrap();
        assert!(only_remote.ends_with("allow-axfr-ips=127.0.0.0/8,::1,203.0.113.0/28\n"));
        let both = render(
            &[peer("ns2.example.net", "198.51.100.53")],
            &["198.51.100.53".into(), "203.0.113.9".into()],
        )
        .unwrap();
        assert!(both.ends_with(
            "allow-axfr-ips=127.0.0.0/8,::1,198.51.100.53,203.0.113.9\nprimary=yes\nalso-notify=198.51.100.53\n"
        ));
    }

    #[test]
    fn only_the_installers_settings_file_gets_the_drop_in_directory() {
        let ours = "# Managed by xPanel fresh BIND installation v1.\nlaunch=bind\nallow-axfr-ips=127.0.0.1\n";
        let next = with_include_dir(ours).unwrap();
        assert!(next.ends_with("allow-axfr-ips=127.0.0.1\ninclude-dir=/etc/powerdns/xpanel.d\n"));
        assert_eq!(include_dir(&next).as_deref(), Some(INCLUDE_DIR));
        assert_eq!(with_include_dir("launch=gmysql\n"), None);
        assert_eq!(
            include_dir("include-dir=/etc/powerdns/pdns.d/ # vendor\n").as_deref(),
            Some("/etc/powerdns/pdns.d")
        );
        assert_eq!(include_dir("# include-dir=/etc/powerdns/pdns.d\n"), None);
        assert_eq!(include_dir("include-dir=/srv/pdns\n"), None);
    }

    #[test]
    fn a_peer_counts_as_applied_only_when_the_running_server_says_so() {
        let ns2 = peer("ns2.example.net", "198.51.100.53");
        let mut saved = Saved {
            peers: vec![ns2.clone()],
            ..Default::default()
        };
        let view = |saved: &Saved, running| describe(saved, &[], running);
        assert_eq!(view(&saved, None)["application"], "unavailable");
        assert_eq!(view(&saved, None)["peers"][0]["notified"], Value::Null);
        let fresh = "launch=bind\nallow-axfr-ips=127.0.0.1\n";
        assert_eq!(view(&saved, Some(fresh))["application"], "pending");
        assert_eq!(
            view(&saved, Some(fresh))["peers"][0]["transferAllowed"],
            false
        );
        saved.applied = saved.peers.clone();
        assert_eq!(view(&saved, Some(fresh))["application"], "drift");

        let running = render(&saved.applied, &[]).unwrap();
        let applied = view(&saved, Some(&running));
        assert_eq!(applied["application"], "applied");
        assert_eq!(applied["peers"][0]["transferAllowed"], true);
        assert_eq!(applied["peers"][0]["notified"], true);
        // NOTIFY needs primary mode, whatever the list says.
        let secondary = running.replace("primary=yes", "primary=no");
        assert_eq!(
            view(&saved, Some(&secondary))["peers"][0]["notified"],
            false
        );
        assert_eq!(view(&saved, Some(&secondary))["application"], "drift");

        // A removed peer is still served until the change is applied.
        saved.peers.clear();
        assert_eq!(view(&saved, Some(&running))["application"], "pending");
        saved.applied.clear();
        assert_eq!(view(&saved, Some(fresh))["application"], "single_node");
    }
}
