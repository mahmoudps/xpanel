//! The addresses only the old panel adds to the server, at each start (cPanel's `ipaliases`,
//! DirectAdmin's `startips`). The system's own network settings do not know them, so they would be
//! gone at the first restart after the panel is. A unit of the server's own adds them from then
//! on, whatever program keeps the network here; it needs nothing of xPanel's. The rollback takes
//! it away with xPanel's other units.

use std::fs;
use std::net::IpAddr;
use std::path::Path;

use serde_json::Value;

use super::model::{ExtraAddress, Host};
use super::system::{expand, run_ok, write_public};
use crate::error::{LifecycleError, Result};

/// One `ip` command a line, for the administrator to change too.
const LIST: &str = "/etc/xpanel/addresses";
const UNIT_FILE: &str = "/etc/systemd/system/xpanel-addresses.service";
/// A network service that starts again takes away the addresses it does not know: the unit then
/// runs again, once the interfaces are up.
const UNIT: &str = "\
[Unit]
Description=Further addresses of this server
Wants=network-online.target
After=network-online.target networking.service NetworkManager-wait-online.service systemd-networkd-wait-online.service
PartOf=networking.service NetworkManager.service systemd-networkd.service
Before=nginx.service

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/usr/sbin/ip -force -batch /etc/xpanel/addresses

[Install]
WantedBy=multi-user.target
";

/// Those of `named`, the addresses the old panel adds, that the server holds now, as it holds
/// them. One it got from the network itself (DHCP, router advertisements) comes back without help.
pub fn held(host: &dyn Host, named: &[IpAddr]) -> Result<Vec<ExtraAddress>> {
    if named.is_empty() {
        return Ok(Vec::new());
    }
    let out = run_ok(host, &["ip", "-j", "address", "show"])?;
    let links: Vec<Value> = serde_json::from_slice(&out.stdout)
        .map_err(LifecycleError::json_with("read the server's addresses"))?;
    let mut found = Vec::new();
    for link in &links {
        let Some(interface) = link["ifname"].as_str().filter(|n| plain_name(n)) else {
            continue;
        };
        for a in link["addr_info"].as_array().into_iter().flatten() {
            let address = a["local"].as_str().and_then(|v| v.parse().ok());
            let prefix = a["prefixlen"].as_u64().and_then(|v| u8::try_from(v).ok());
            let (Some(address), Some(prefix)) = (address, prefix) else {
                continue;
            };
            if named.contains(&address) && a["dynamic"] != true {
                found.push(ExtraAddress {
                    address,
                    prefix,
                    interface: interface.to_owned(),
                    never_source: a["deprecated"] == true,
                });
            }
        }
    }
    Ok(found)
}

/// Where the system keeps the settings of its network, written by it or by the machine's provider.
const NETWORK_SETTINGS: [&str; 9] = [
    "/etc/NetworkManager/system-connections/*",
    "/run/NetworkManager/system-connections/*",
    "/etc/sysconfig/network-scripts/ifcfg-*",
    "/etc/netplan/*",
    "/run/netplan/*",
    "/etc/systemd/network/*",
    "/run/systemd/network/*",
    "/etc/network/interfaces",
    "/etc/network/interfaces.d/*",
];

/// Whether the system's own network settings name this address: it comes back without help.
pub fn in_network_settings(host: &dyn Host, address: IpAddr) -> Result<bool> {
    for pattern in NETWORK_SETTINGS {
        for file in expand(host, Path::new(pattern))? {
            let text = fs::read_to_string(host.path(&file)).unwrap_or_default();
            let mut words = text.split(|c: char| !c.is_ascii_hexdigit() && c != '.' && c != ':');
            if words.any(|w| w.parse::<IpAddr>().is_ok_and(|a| a == address)) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// The kernel takes any byte but `/` and white space in a name; `ip -batch` reads quotes and `#`.
fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
}

/// Adds the addresses now, where stopping the old panel took them away, and at every start.
pub fn keep(host: &dyn Host, addresses: &[ExtraAddress]) -> Result<()> {
    if addresses.is_empty() {
        return Ok(());
    }
    let lines: String = addresses.iter().map(command).collect();
    write_public(host, LIST, &lines)?;
    write_public(host, UNIT_FILE, UNIT)?;
    run_ok(host, &["systemctl", "daemon-reload"])?;
    let unit = "xpanel-addresses.service";
    run_ok(host, &["systemctl", "enable", "--now", unit]).map(|_| ())
}

fn command(a: &ExtraAddress) -> String {
    let source = if a.never_source {
        " preferred_lft 0"
    } else {
        ""
    };
    format!(
        "address replace {}/{} dev {}{source}\n",
        a.address, a.prefix, a.interface
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inplace::panels::fixture::Fixture;

    const LINKS: &str = r#"[
        {"ifname":"lo","addr_info":[{"family":"inet","local":"127.0.0.1","prefixlen":8}]},
        {"ifname":"eth0","addr_info":[
            {"family":"inet","local":"192.0.2.5","prefixlen":24,"dynamic":true},
            {"family":"inet","local":"192.0.2.6","prefixlen":32,"secondary":true},
            {"family":"inet","local":"192.0.2.9","prefixlen":24},
            {"family":"inet6","local":"2001:db8::6","prefixlen":64,"deprecated":true}]},
        {"ifname":"a\"b","addr_info":[{"family":"inet","local":"192.0.2.7","prefixlen":32}]}
    ]"#;

    #[test]
    fn the_old_panels_addresses_are_kept_as_the_server_holds_them() {
        let mut fx = Fixture::new();
        fx.answer(&["ip", "-j", "address", "show"], LINKS)
            .answer(&["systemctl"], "");
        let named: Vec<IpAddr> = [
            "192.0.2.5",
            "192.0.2.6",
            "192.0.2.7",
            "192.0.2.8",
            "2001:0db8:0:0:0:0:0:6",
        ]
        .map(|a| a.parse().unwrap())
        .to_vec();
        let held = held(&fx, &named).unwrap();
        keep(&fx, &held).unwrap();
        assert_eq!(
            fs::read_to_string(fx.path(Path::new(LIST))).unwrap(),
            "address replace 192.0.2.6/32 dev eth0\n\
             address replace 2001:db8::6/64 dev eth0 preferred_lft 0\n",
            "not the one of the network itself, one the panel does not name, one the server \
             lacks, or one of an interface whose name a line cannot hold"
        );
        assert_eq!(
            fs::read_to_string(fx.path(Path::new(UNIT_FILE))).unwrap(),
            UNIT
        );
        assert_eq!(
            fx.calls().last().unwrap()[1..],
            ["enable", "--now", "xpanel-addresses.service"]
        );
    }

    #[test]
    fn an_address_is_the_systems_when_its_network_settings_name_it() {
        let fx = Fixture::new();
        fx.file(
            "/etc/netplan/50-cloud-init.yaml",
            "      addresses: [192.0.2.5/24, \"2001:db8::5/64\"]\n      via: 192.0.2.1\n",
        )
        .file(
            "/etc/network/interfaces",
            "iface eth0 inet static\n address 192.0.2.60\n",
        );
        let known = |a: &str| in_network_settings(&fx, a.parse().unwrap()).unwrap();
        assert!(known("192.0.2.5") && known("2001:db8:0::5") && known("192.0.2.60"));
        assert!(!known("192.0.2.6"), "part of another one");
    }

    #[test]
    fn a_server_without_such_addresses_gets_no_unit() {
        let fx = Fixture::new();
        assert!(held(&fx, &[]).unwrap().is_empty());
        keep(&fx, &[]).unwrap();
        assert!(fx.calls().is_empty() && !fx.path(Path::new(UNIT_FILE)).exists());
    }
}
