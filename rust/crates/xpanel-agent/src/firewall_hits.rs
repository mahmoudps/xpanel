//! Counts what the firewall refuses. Each gate has one counter for everything and one short list
//! of who was refused where; the agent reads and empties both every minute.

use std::net::IpAddr;

use serde_json::Value;

use crate::compiler::nft_chain;
use crate::executor::LinuxHostExecutor;
use crate::firewall_services::{NFT_TABLE, nft_binary};
use crate::protection_history::{GATES, Hour, Refusal, SEEN};

/// Refusals a gate writes down by address in one second; its counter counts every one.
pub(crate) const NAMED_PER_SECOND: u32 = 200;

fn list_name(gate: &str, version: u8) -> String {
    format!("xpn_{gate}_v{version}")
}

/// The counters and the lists, for the ruleset.
pub(crate) fn sets() -> String {
    let mut out = String::new();
    for gate in std::iter::once(SEEN).chain(GATES) {
        out.push_str(&format!("  counter xpc_{gate} {{ }}\n"));
    }
    for gate in GATES {
        for (version, kind) in [(4, "ipv4_addr"), (6, "ipv6_addr")] {
            out.push_str(&format!(
                "  set {} {{ type {kind} . inet_proto . inet_service; flags dynamic,timeout; timeout 300s; size 4096; }}\n",
                list_name(gate, version)
            ));
        }
    }
    out
}

/// One chain for each gate: it counts, writes down who, and drops. `reject_blocked` answers the
/// refused program as the rule that sent it there asks.
pub(crate) fn refuse_chains() -> String {
    let mut out = String::new();
    let chain = |name: &str, gate: &str, verdict: &str| {
        let mut body = vec![format!("counter name \"xpc_{gate}\"")];
        for (version, source) in [(4, "ip saddr"), (6, "ip6 saddr")] {
            body.push(format!(
                "meta l4proto {{ tcp, udp }} limit rate {NAMED_PER_SECOND}/second burst {NAMED_PER_SECOND} packets update @{} {{ {source} . meta l4proto . th dport counter }}",
                list_name(gate, version)
            ));
        }
        body.push(verdict.to_owned());
        nft_chain(name, "", &body)
    };
    for gate in GATES {
        out.push_str(&chain(&format!("refuse_{gate}"), gate, "drop"));
    }
    out.push_str(&chain("reject_blocked", "blocked", "reject"));
    out
}

pub(crate) fn items(stdout: &str) -> Vec<Value> {
    serde_json::from_str::<Value>(stdout)
        .ok()
        .and_then(|mut v| v["nftables"].as_array_mut().map(std::mem::take))
        .unwrap_or_default()
}

/// `nft -j reset counters`: what the counters named `<prefix><name>` counted since the last time.
fn counters(stdout: &str, prefix: &str) -> Vec<(String, u64)> {
    items(stdout)
        .iter()
        .filter_map(|item| {
            let counter = item.get("counter")?;
            let gate = counter["name"].as_str()?.strip_prefix(prefix)?;
            Some((gate.to_owned(), counter["packets"].as_u64()?))
        })
        .collect()
}

/// `nft -j -n list set` of one gate's list, in which protocols and ports are numbers.
fn refusals(gate: &str, stdout: &str) -> Vec<Refusal> {
    let items = items(stdout);
    let Some(set) = items.iter().find_map(|item| item.get("set")) else {
        return Vec::new();
    };
    let elements = set["elem"].as_array().map_or(&[][..], Vec::as_slice);
    elements
        .iter()
        .filter_map(|element| {
            let element = element.get("elem")?;
            let parts = element["val"]["concat"].as_array()?;
            let [address, protocol, port] = parts.as_slice() else {
                return None;
            };
            let address: IpAddr = address.as_str()?.parse().ok()?;
            Some(Refusal {
                gate: gate.to_owned(),
                address: address.to_string(),
                port: u16::try_from(port.as_u64()?).ok()?,
                protocol: match protocol.as_u64()? {
                    6 => "tcp",
                    17 => "udp",
                    _ => return None,
                }
                .to_owned(),
                country: None,
                hits: element["counter"]["packets"].as_u64()?,
            })
        })
        .filter(|r| r.hits > 0)
        .collect()
}

pub(crate) async fn nft(executor: &LinuxHostExecutor, args: &[&str]) -> Option<String> {
    let argv: Vec<String> = std::iter::once(nft_binary())
        .chain(args.iter().copied())
        .map(str::to_owned)
        .collect();
    let out = executor.run_command(&argv).await.ok()?;
    out.ok.then_some(out.stdout)
}

/// Whether a command loads the firewall anew, which empties the counters and the lists.
pub(crate) fn loads_table(argv: &[String]) -> bool {
    matches!(argv, [nft, flag, file]
        if nft.ends_with("/nft") && flag == "-f" && file.ends_with("nftables.conf"))
}

/// What the firewall counted since the last call. Empty while its table is not loaded.
#[derive(Default)]
pub(crate) struct Collected {
    pub hour: Hour,
    /// The counters of [`crate::outgoing`].
    pub outgoing: Vec<(String, u64)>,
    /// Those of [`crate::bad_addresses`].
    pub known: Vec<(String, u64)>,
}

pub(crate) async fn collect(executor: &LinuxHostExecutor) -> Collected {
    let mut hour = Hour::default();
    let Some(stdout) = nft(
        executor,
        &["-j", "reset", "counters", "table", "inet", NFT_TABLE],
    )
    .await
    else {
        return Collected::default();
    };
    hour.gates = counters(&stdout, "xpc_").into_iter().collect();
    let outgoing = counters(&stdout, "xpo_");
    let known = counters(&stdout, "xpb_");
    for gate in GATES {
        if hour.gates.get(gate).is_none_or(|n| *n == 0) {
            continue;
        }
        for version in [4, 6] {
            let list = list_name(gate, version);
            let Some(stdout) = nft(
                executor,
                &["-j", "-n", "list", "set", "inet", NFT_TABLE, &list],
            )
            .await
            else {
                continue;
            };
            let rows = refusals(gate, &stdout);
            if !rows.is_empty() {
                nft(executor, &["flush", "set", "inet", NFT_TABLE, &list]).await;
                hour.refusals.extend(rows);
            }
        }
    }
    Collected {
        hour,
        outgoing,
        known,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_the_kernel_counted() {
        let counted = counters(
            r#"{"nftables":[{"metainfo":{"version":"1.0.9"}},
              {"counter":{"family":"inet","name":"xpc_seen","table":"xpanel","handle":1,"packets":90,"bytes":5400}},
              {"counter":{"family":"inet","name":"other","table":"xpanel","handle":3,"packets":7,"bytes":5}},
              {"counter":{"family":"inet","name":"xpc_closed","table":"xpanel","handle":2,"packets":12,"bytes":700}}]}"#,
            "xpc_",
        );
        assert_eq!(
            counted,
            [("seen".to_owned(), 90), ("closed".to_owned(), 12)]
        );

        let rows = refusals(
            "closed",
            r#"{"nftables":[{"metainfo":{}},{"set":{"family":"inet","name":"xpn_closed_v4","table":"xpanel",
              "type":["ipv4_addr","inet_proto","inet_service"],"elem":[
              {"elem":{"val":{"concat":["192.0.2.7",6,23]},"timeout":300,"expires":280,"counter":{"packets":9,"bytes":540}}},
              {"elem":{"val":{"concat":["192.0.2.9",17,53]},"expires":280,"counter":{"packets":2,"bytes":90}}},
              {"elem":{"val":{"concat":["192.0.2.8",17,161]},"counter":{"packets":0,"bytes":0}}}]}}]}"#,
        );
        let seen: Vec<_> = rows
            .iter()
            .map(|r| (r.address.as_str(), r.protocol.as_str(), r.port, r.hits))
            .collect();
        assert_eq!(
            seen,
            [("192.0.2.7", "tcp", 23, 9), ("192.0.2.9", "udp", 53, 2)]
        );
        assert!(refusals("closed", "").is_empty() && counters("not json", "xpc_").is_empty());
    }

    #[test]
    fn every_gate_counts_before_it_refuses() {
        let chains = refuse_chains();
        for gate in GATES {
            assert!(sets().contains(&format!("counter xpc_{gate} {{ }}")));
            let chain = chains
                .split(&format!("chain refuse_{gate} {{"))
                .nth(1)
                .unwrap();
            let chain = &chain[..chain.find("  }\n").unwrap()];
            assert!(chain.contains(&format!("xpc_{gate}")) && chain.trim_end().ends_with("drop"));
        }
        assert!(chains.contains("    reject\n"));
    }
}
