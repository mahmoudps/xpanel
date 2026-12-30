//! Per-source traffic limits for the existing inet input chain. The kernel owns
//! the buckets and the short quiet periods. No address history is persisted.
use std::collections::BTreeSet;

use xpanel_state::types::SecFloodPolicy;

#[derive(Default)]
pub(crate) struct TrafficLimits {
    pub sets: String,
    pub packets: Vec<String>,
    pub connections: Vec<String>,
}

impl TrafficLimits {
    /// `fronts` pass the visitors of many addresses on, and no limit of one address fits them.
    pub fn render(
        policy: &SecFloodPolicy,
        management: &BTreeSet<u16>,
        ping_blocked: bool,
        fronts: &[String],
    ) -> Self {
        let mut out = Self::default();
        if !policy.enabled || !policy.network_reviewed {
            return out;
        }
        let ports = [21, 25, 53, 80, 443, 465, 587, 993, 995, 2078, 2080]
            .into_iter()
            .filter(|port| !management.contains(port))
            .map(|p| p.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        for (family, kind, echo) in [("ip", "ipv4_addr", "icmp"), ("ip6", "ipv6_addr", "icmpv6")] {
            let source = format!("{family} saddr");
            let mut rate = |rules: &mut Vec<String>,
                            name: &str,
                            scope: &str,
                            per_second: u32,
                            burst: u32| {
                let meter = format!("xp_{name}_{family}");
                let quiet = format!("{meter}_quiet");
                out.sets.push_str(&format!("  set {meter} {{ type {kind}; flags dynamic,timeout; timeout 60s; size 65536; }}\n"));
                let cooldown = if policy.adaptive {
                    out.sets.push_str(&format!("  set {quiet} {{ type {kind}; flags dynamic,timeout; timeout 20s; size 65536; }}\n"));
                    rules.push(format!("{scope} {source} @{quiet} counter drop"));
                    format!(" add @{quiet} {{ {source} }}")
                } else {
                    String::new()
                };
                // A zero burst leaves only the current packet in the bucket.
                let capacity = burst.max(1);
                rules.push(format!(
                    "{scope} update @{meter} {{ {source} limit rate over {per_second}/second burst {capacity} packets }}{cooldown} counter drop"
                ));
            };
            if !ping_blocked && let Some(n) = policy.ping_per_second {
                rate(
                    &mut out.packets,
                    "echo",
                    &format!("{echo} type echo-request"),
                    n,
                    n,
                );
            }
            if let Some(n) = policy.udp_packets_per_second {
                rate(
                    &mut out.packets,
                    "udp",
                    "udp dport { 53, 443 } ct direction original",
                    n,
                    n,
                );
            }
            if ports.is_empty() {
                continue;
            }
            let own: Vec<&str> = fronts
                .iter()
                .map(String::as_str)
                .filter(|f| f.contains(':') == (family == "ip6"))
                .collect();
            let besides = if own.is_empty() {
                String::new()
            } else {
                format!("{source} != {{ {} }} ", own.join(", "))
            };
            let tcp = format!(
                "tcp dport {{ {ports} }} {besides}ct state new tcp flags & (syn | ack) == syn"
            );
            if let Some(n) = policy.new_connections_per_second {
                rate(
                    &mut out.connections,
                    "tcp",
                    &tcp,
                    n,
                    policy.new_connections_burst.unwrap_or(n),
                );
            }
            if let Some(n) = policy.connections_per_address {
                // Conntrack releases entries as connections close. A timeout is invalid with ct count.
                let set = format!("xp_open_{family}");
                out.sets.push_str(&format!(
                    "  set {set} {{ type {kind}; flags dynamic; size 65536; }}\n"
                ));
                out.connections.push(format!(
                    "{tcp} add @{set} {{ {source} ct count over {n} }} counter drop"
                ));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_packet_values_do_not_enable_filters_on_upgrade() {
        let saved: SecFloodPolicy = serde_json::from_str(
            r#"{"enabled":true,"pingPerSecond":5,"connectionsPerAddress":20,"webConnectionsPerAddress":30}"#,
        ).unwrap();
        for policy in [&saved, &saved.effective()] {
            let limits = TrafficLimits::render(policy, &BTreeSet::new(), false, &[]);
            assert!(
                limits.sets.is_empty()
                    && limits.connections.is_empty()
                    && limits.packets.is_empty()
            );
        }
        assert_eq!(saved.effective().web_connections_per_address, Some(30));
    }

    #[test]
    fn adaptive_limits_expire_by_layer_and_address_family() {
        let policy = SecFloodPolicy {
            network_reviewed: true,
            enabled: true,
            adaptive: true,
            ..Default::default()
        }
        .effective();
        let limits = TrafficLimits::render(&policy, &BTreeSet::from([22, 443, 2087]), false, &[]);
        assert_eq!(limits.sets.matches("timeout 20s;").count(), 6);
        for family in ["ip", "ip6"] {
            assert!(
                limits
                    .packets
                    .iter()
                    .any(|r| r.contains(&format!("add @xp_echo_{family}_quiet")))
            );
            assert!(
                limits
                    .packets
                    .iter()
                    .any(|r| r.contains(&format!("add @xp_udp_{family}_quiet")))
            );
            assert!(
                limits
                    .connections
                    .iter()
                    .any(|r| r.contains(&format!("add @xp_tcp_{family}_quiet")))
            );
            assert!(
                limits
                    .connections
                    .iter()
                    .any(|r| r.contains(&format!("{family} saddr ct count over 240")))
            );
        }
        assert!(limits.connections.iter().all(|r| !r.contains("443")
            && !r.contains("2087")
            && !r.contains("22")
            && r.contains("ct state new")));
        assert!(
            !limits
                .packets
                .iter()
                .any(|r| r.contains("neighbor") || r.contains("unreachable"))
        );
        assert!(limits.sets.lines().all(|r| r.contains("size 65536")));
    }

    #[test]
    fn manual_limits_do_not_install_quiet_sets_or_duplicate_a_ping_block() {
        let policy = SecFloodPolicy {
            network_reviewed: true,
            enabled: true,
            ping_per_second: Some(2),
            new_connections_per_second: Some(12),
            new_connections_burst: Some(0),
            ..Default::default()
        };
        let limits = TrafficLimits::render(&policy, &BTreeSet::new(), true, &["192.0.2.4".into()]);
        assert!(limits.packets.is_empty());
        assert_eq!(limits.connections.len(), 2);
        // The old server of a moved account passes the visitors of many addresses on.
        assert!(limits.connections[0].contains(" ip saddr != { 192.0.2.4 } ct state new "));
        assert!(!limits.connections[1].contains("!="));
        assert!(limits.connections[0].contains("over 12/second burst 1 packets"));
        assert!(!limits.sets.contains("quiet"));
        assert!(
            TrafficLimits::render(&SecFloodPolicy::default(), &BTreeSet::new(), false, &[])
                .sets
                .is_empty()
        );
    }
}
