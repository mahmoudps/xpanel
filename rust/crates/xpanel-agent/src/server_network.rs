//! The host network as the kernel and resolver report it: interfaces and addresses from
//! `ip -j addr`, the main IPv4 and IPv6 routes from `ip -j route`, the resolvers from
//! `/etc/resolv.conf` (or `resolvectl` behind the systemd-resolved stub) and the static
//! hostname. Each section is `read` only when its source answered. The timers view joins
//! `systemctl list-timers` with the entry names of `/etc/cron.d`.

use serde_json::{Value, json};

use crate::dns_host::HostRun;
use crate::ports::{IpPoolEntry, now_iso_millis_utc};

const IP: &str = "/usr/sbin/ip";
const RESOLVECTL: &str = "/usr/bin/resolvectl";
const MAX_RESOLVERS: usize = 16;

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|p| (*p).to_owned()).collect()
}

fn unavailable() -> Value {
    json!({ "state": "unavailable", "items": [] })
}

/// `ip -j addr show`.
pub fn parse_interfaces(text: &str) -> Option<Vec<Value>> {
    let rows: Vec<Value> = serde_json::from_str(text).ok()?;
    rows.iter()
        .map(|r| {
            let addresses: Vec<Value> = r["addr_info"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|i| {
                            let family = match i["family"].as_str()? {
                                "inet" => 4,
                                "inet6" => 6,
                                _ => return None,
                            };
                            Some(json!({
                                "family": family,
                                "address": i["local"].as_str()?,
                                "prefixLength": i["prefixlen"].as_u64()?,
                                "scope": i["scope"].as_str().unwrap_or("global"),
                            }))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let flag = |name: &str| {
                r["flags"]
                    .as_array()
                    .is_some_and(|f| f.iter().any(|f| f == name))
            };
            let loopback = r["link_type"] == "loopback" || flag("LOOPBACK");
            // A driver that sets no state (loopback, tunnels) reads UNKNOWN; the kernel
            // (Documentation/networking/operstates) then counts a running interface as up.
            let state = match r["operstate"].as_str() {
                Some("UNKNOWN") if flag("LOWER_UP") => "UP",
                other => other.unwrap_or("UNKNOWN"),
            };
            Some(json!({
                "name": r["ifname"].as_str()?,
                "operstate": state,
                "mtu": r["mtu"].as_u64(),
                "loopback": loopback,
                "addresses": addresses,
            }))
        })
        .collect()
}

/// `ip -j route show table main`.
pub fn parse_routes(text: &str) -> Option<Vec<Value>> {
    let rows: Vec<Value> = serde_json::from_str(text).ok()?;
    rows.iter()
        .map(|r| {
            Some(json!({
                "destination": r["dst"].as_str()?,
                "gateway": r["gateway"].as_str(),
                "device": r["dev"].as_str(),
                "metric": r["metric"].as_u64(),
            }))
        })
        .collect()
}

/// `nameserver` lines of resolv.conf, as valid addresses.
pub fn parse_resolv_conf(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| l.trim().strip_prefix("nameserver"))
        .filter_map(|v| {
            v.split_whitespace()
                .next()?
                .parse::<std::net::IpAddr>()
                .ok()
        })
        .map(|ip| ip.to_string())
        .take(MAX_RESOLVERS)
        .collect()
}

/// `resolvectl dns`: `Global: a b` and `Link 2 (eth0): a b` lines.
pub fn parse_resolvectl(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let Some((_, list)) = line
            .split_once(':')
            .filter(|(h, _)| h.starts_with("Global") || h.starts_with("Link"))
        else {
            continue;
        };
        for v in list.split_whitespace() {
            let addr = v.split('#').next().unwrap_or(v);
            if let Ok(ip) = addr.parse::<std::net::IpAddr>()
                && !out.contains(&ip.to_string())
            {
                out.push(ip.to_string());
            }
        }
    }
    out.truncate(MAX_RESOLVERS);
    out
}

fn host_key(name: &str) -> String {
    name.trim_end_matches('.').to_ascii_lowercase()
}

/// `match`, `short-name` (the static hostname is the first label of the saved one), `differs`,
/// or `unverified` when either side is missing.
pub fn compare_hostname(observed: Option<&str>, saved: Option<&str>) -> &'static str {
    match (observed.map(host_key), saved.map(host_key)) {
        (Some(o), Some(s)) if o == s => "match",
        (Some(o), Some(s)) if s.starts_with(&format!("{o}.")) => "short-name",
        (Some(_), Some(_)) => "differs",
        _ => "unverified",
    }
}

/// Each saved pool address against the observed interfaces: `configured` on its interface,
/// `other-interface`, `missing`, or `unverified` when the interfaces could not be read.
pub fn compare_pool(interfaces: &Value, pool: &[IpPoolEntry]) -> Vec<Value> {
    let observed: Option<Vec<(String, std::net::IpAddr)>> =
        (interfaces["state"] == "read").then(|| {
            interfaces["items"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|i| {
                    let name = i["name"].as_str().unwrap_or_default().to_owned();
                    i["addresses"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(move |a| {
                            Some((name.clone(), a["address"].as_str()?.parse().ok()?))
                        })
                })
                .collect()
        });
    pool.iter()
        .map(|entry| {
            let want = entry.interface_name.as_deref().unwrap_or("");
            let status = match (&observed, entry.address.parse::<std::net::IpAddr>()) {
                (None, _) | (_, Err(_)) => "unverified",
                (Some(seen), Ok(addr)) => {
                    let hits: Vec<&String> = seen
                        .iter()
                        .filter(|(_, a)| *a == addr)
                        .map(|(n, _)| n)
                        .collect();
                    if hits.is_empty() {
                        "missing"
                    } else if hits.iter().any(|n| *n == want) {
                        "configured"
                    } else {
                        "other-interface"
                    }
                }
            };
            json!({ "address": entry.address, "interfaceName": want, "status": status })
        })
        .collect()
}

/// The resolvers this host uses. Behind the systemd-resolved stub (a symlinked resolv.conf the
/// confined read refuses, or one that names only 127.0.0.53) the upstreams come from `resolvectl`.
async fn observe_resolvers<R: HostRun>(run: &R) -> Value {
    let listed = run
        .read("/etc/resolv.conf")
        .await
        .map(|text| parse_resolv_conf(&text));
    if let Some(list) = &listed
        && !list.iter().all(|r| r == "127.0.0.53")
    {
        return json!({ "state": "read", "value": list });
    }
    let out = run.run(argv(&[RESOLVECTL, "dns"])).await;
    if out.ok {
        return json!({ "state": "read", "value": parse_resolvectl(&out.stdout) });
    }
    match listed {
        Some(list) if list.is_empty() => json!({ "state": "read", "value": list }),
        _ => json!({ "state": "unavailable", "value": [] }),
    }
}

pub async fn observe<R: HostRun>(run: &R) -> Value {
    let section =
        |out: crate::executor::CommandResult, parse: fn(&str) -> Option<Vec<Value>>| match out
            .ok
            .then(|| parse(&out.stdout))
            .flatten()
        {
            Some(items) => json!({ "state": "read", "items": items }),
            None => unavailable(),
        };
    let interfaces = section(
        run.run(argv(&[IP, "-j", "addr", "show"])).await,
        parse_interfaces,
    );
    let routes4 = section(
        run.run(argv(&[IP, "-j", "-4", "route", "show", "table", "main"]))
            .await,
        parse_routes,
    );
    let routes6 = section(
        run.run(argv(&[IP, "-j", "-6", "route", "show", "table", "main"]))
            .await,
        parse_routes,
    );
    let resolvers = observe_resolvers(run).await;
    let hostname = run
        .read("/etc/hostname")
        .await
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    json!({
        "observedAt": now_iso_millis_utc(),
        "hostname": { "state": if hostname.is_some() { "read" } else { "unavailable" }, "value": hostname },
        "resolvers": resolvers,
        "interfaces": interfaces,
        "routes4": routes4,
        "routes6": routes6,
    })
}

const CRON_DIR_LIMIT: usize = 512;

/// A CLOCK_REALTIME microsecond count as ISO 8601; 0 and null mean never.
fn usec_iso(value: &Value) -> Option<String> {
    let us = value.as_i64().filter(|v| *v > 0)?;
    let at = time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(us) * 1000).ok()?;
    Some(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        at.year(),
        at.month() as u8,
        at.day(),
        at.hour(),
        at.minute(),
        at.second(),
        at.millisecond()
    ))
}

/// `systemctl list-timers --all --output=json`; `activates` is one unit or, on older systemd, a list.
/// A timer systemd lists without one starts the service of its own name (systemd.timer(5)).
pub fn parse_timers(text: &str) -> Option<Vec<Value>> {
    let rows: Vec<Value> = serde_json::from_str(text).ok()?;
    rows.iter()
        .map(|t| {
            let unit = t["unit"].as_str()?;
            let mut activates = match &t["activates"] {
                Value::String(u) => u.clone(),
                Value::Array(list) => list
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", "),
                _ => String::new(),
            };
            if activates.is_empty() {
                activates = format!("{}.service", unit.trim_end_matches(".timer"));
            }
            Some(json!({
                "unit": unit,
                "activates": activates,
                "next": usec_iso(&t["next"]),
                "last": usec_iso(&t["last"]),
            }))
        })
        .collect()
}

/// Entry names of a cron drop-in folder: `absent` when it does not exist.
pub fn cron_directory(dir: &std::path::Path) -> Value {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return json!({ "state": "absent", "items": [] });
        }
        Err(_) => return unavailable(),
    };
    let mut items: Vec<(String, &str)> = entries
        .filter_map(|e| {
            let e = e.ok()?;
            let name = e.file_name().into_string().ok()?;
            let kind = if e.file_type().ok()?.is_file() {
                "file"
            } else {
                "other"
            };
            Some((name, kind))
        })
        .filter(|(n, _)| !n.starts_with('.'))
        .collect();
    items.sort();
    let truncated = items.len() > CRON_DIR_LIMIT;
    items.truncate(CRON_DIR_LIMIT);
    json!({
        "state": "read",
        "truncated": truncated,
        "items": items.into_iter().map(|(name, kind)| json!({ "name": name, "kind": kind })).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::executor::CommandResult;

    #[test]
    fn timers_carry_iso_times_and_cron_d_names_are_listed() {
        let timers = parse_timers(r#"[{"next":1765879200000000,"left":1,"last":0,"passed":null,"unit":"logrotate.timer","activates":"logrotate.service"},{"next":null,"last":1765879260500000,"unit":"old.timer","activates":["a.service","b.service"]},{"next":null,"last":0,"unit":"job.timer","activates":""}]"#).unwrap();
        assert_eq!(
            timers[0],
            json!({ "unit": "logrotate.timer", "activates": "logrotate.service", "next": "2025-12-16T10:00:00.000Z", "last": null })
        );
        assert_eq!(timers[1]["last"], "2025-12-16T10:01:00.500Z");
        assert_eq!(timers[1]["activates"], "a.service, b.service");
        assert_eq!(timers[2]["activates"], "job.service");

        let root = crate::test_dir::TestDir::new("xpanel-crond");
        let dir = root.join("cron.d");
        assert_eq!(cron_directory(&dir)["state"], "absent");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("xpanel"), "").unwrap();
        std::fs::write(dir.join(".placeholder"), "").unwrap();
        let listed = cron_directory(&dir);
        assert_eq!(
            listed["items"],
            json!([{ "name": "sub", "kind": "other" }, { "name": "xpanel", "kind": "file" }])
        );
    }

    struct Resolved {
        resolv_conf: Option<&'static str>,
        resolvectl: Option<&'static str>,
    }

    impl HostRun for Resolved {
        async fn run(&self, _argv: Vec<String>) -> CommandResult {
            CommandResult {
                ok: self.resolvectl.is_some(),
                code: i32::from(self.resolvectl.is_none()),
                stdout: self.resolvectl.unwrap_or_default().to_owned(),
                stderr: String::new(),
            }
        }
        async fn read(&self, _path: &str) -> Option<String> {
            self.resolv_conf.map(str::to_owned)
        }
    }

    #[tokio::test]
    async fn resolvers_behind_the_systemd_stub_come_from_resolvectl() {
        let upstream = Some("Global:\nLink 2 (eth0): 185.12.64.1 185.12.64.2\n");
        let symlinked = Resolved {
            resolv_conf: None,
            resolvectl: upstream,
        };
        let stub = Resolved {
            resolv_conf: Some("nameserver 127.0.0.53\n"),
            resolvectl: upstream,
        };
        let plain = Resolved {
            resolv_conf: Some("nameserver 9.9.9.9\n"),
            resolvectl: None,
        };
        let unknown = Resolved {
            resolv_conf: None,
            resolvectl: None,
        };
        let both = json!({ "state": "read", "value": ["185.12.64.1", "185.12.64.2"] });
        assert_eq!(observe_resolvers(&symlinked).await, both);
        assert_eq!(observe_resolvers(&stub).await, both);
        assert_eq!(observe_resolvers(&plain).await["value"], json!(["9.9.9.9"]));
        assert_eq!(observe_resolvers(&unknown).await["state"], "unavailable");
    }

    #[test]
    fn ip_json_and_resolvers_are_parsed() {
        let addr = r#"[{"ifindex":1,"ifname":"lo","flags":["LOOPBACK","UP","LOWER_UP"],"mtu":65536,"operstate":"UNKNOWN","link_type":"loopback","addr_info":[{"family":"inet","local":"127.0.0.1","prefixlen":8,"scope":"host"}]},
            {"ifindex":2,"ifname":"eth0","flags":["UP"],"mtu":1500,"operstate":"UP","link_type":"ether","addr_info":[{"family":"inet","local":"198.51.100.20","prefixlen":24,"scope":"global"},{"family":"inet6","local":"fe80::1","prefixlen":64,"scope":"link"}]}]"#;
        let items = parse_interfaces(addr).unwrap();
        assert_eq!(
            (&items[0]["loopback"], &items[0]["operstate"]),
            (&json!(true), &json!("UP"))
        );
        assert_eq!(
            items[1]["addresses"][0],
            json!({ "family": 4, "address": "198.51.100.20", "prefixLength": 24, "scope": "global" })
        );
        assert_eq!(items[1]["addresses"][1]["family"], 6);
        let routes = parse_routes(r#"[{"dst":"default","gateway":"198.51.100.1","dev":"eth0","protocol":"static"},{"dst":"198.51.100.0/24","dev":"eth0","metric":100}]"#).unwrap();
        assert_eq!(
            routes[0],
            json!({ "destination": "default", "gateway": "198.51.100.1", "device": "eth0", "metric": null })
        );
        assert_eq!(routes[1]["metric"], 100);
        assert_eq!(
            parse_resolv_conf("# x\nnameserver 9.9.9.9\nnameserver bad\nnameserver 2620:fe::fe\n"),
            ["9.9.9.9", "2620:fe::fe"]
        );
        assert_eq!(
            parse_resolvectl(
                "Global: 1.1.1.1#cloudflare-dns.com\nLink 2 (eth0): 9.9.9.9 1.1.1.1\n"
            ),
            ["1.1.1.1", "9.9.9.9"]
        );
        assert!(parse_interfaces("not json").is_none());

        assert_eq!(
            compare_hostname(Some("host1"), Some("host1.example.test.")),
            "short-name"
        );
        assert_eq!(
            compare_hostname(Some("Host1.example.test"), Some("host1.example.test")),
            "match"
        );
        assert_eq!(
            compare_hostname(Some("other"), Some("host1.example.test")),
            "differs"
        );
        assert_eq!(
            compare_hostname(None, Some("host1.example.test")),
            "unverified"
        );
        let ifaces = json!({ "state": "read", "items": items });
        let entry = |address: &str, iface: &str| IpPoolEntry {
            address: address.into(),
            version: 4,
            is_primary: false,
            role: None,
            interface_name: Some(iface.into()),
            public_address: None,
        };
        let pool = compare_pool(
            &ifaces,
            &[
                entry("198.51.100.20", "eth0"),
                entry("198.51.100.20", "eth1"),
                entry("198.51.100.21", "eth0"),
            ],
        );
        let states: Vec<&str> = pool.iter().map(|p| p["status"].as_str().unwrap()).collect();
        assert_eq!(states, ["configured", "other-interface", "missing"]);
        assert_eq!(
            compare_pool(&unavailable(), &[entry("198.51.100.20", "eth0")])[0]["status"],
            "unverified"
        );
    }
}
