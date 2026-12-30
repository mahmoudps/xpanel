//! Per-source traffic limits of the host's packet filter. The kernel owns the buckets, the short
//! quiet periods and the timed blocks; none of them is saved.

use xpanel_state::types::SecFloodPolicy;

/// The ports a flood is measured on. SSH and the panels have their own guard against guessing.
const LIMITED_PORTS: [u16; 11] = [21, 25, 53, 80, 443, 465, 587, 993, 995, 2078, 2080];
/// Quiet seconds of a policy saved without them.
const QUIET_SECONDS: u32 = 20;
/// Addresses the kernel remembers in one set.
const SET_SIZE: u32 = 65_536;
/// The addresses no limit holds back, by family.
pub(crate) const TRUSTED_SETS: [&str; 2] = ["xp_trusted_ip", "xp_trusted_ip6"];
/// The addresses refused for a while on every port, by family.
pub(crate) const HELD_SETS: [&str; 2] = ["xp_held_ip", "xp_held_ip6"];
/// The addresses an administrator blocked for a while on every port, by family.
pub(crate) const HAND_SETS: [&str; 2] = ["xp_hand_ip", "xp_hand_ip6"];

/// The sets of the blocks by hand, and the rules that refuse who is in them.
pub(crate) fn by_hand(refuse: &str) -> (String, [String; 2]) {
    let sets = FAMILIES
        .iter()
        .map(|f| {
            format!(
                "  set {} {{ type {}; flags timeout; size {SET_SIZE}; }}\n",
                HAND_SETS[f.index], f.kind
            )
        })
        .collect();
    let rules = [0, 1].map(|at| format!("{} @{} {refuse}", FAMILIES[at].source, HAND_SETS[at]));
    (sets, rules)
}

#[derive(Default)]
pub(crate) struct TrafficLimits {
    pub sets: String,
    /// Echo and UDP packets can already belong to a tracked flow: before established traffic.
    pub packets: Vec<String>,
    /// New connections only.
    pub connections: Vec<String>,
    /// Attempts of the addresses blocked for a while, before the kernel tracks them.
    pub held: Vec<String>,
}

struct Family {
    name: &'static str,
    index: usize,
    kind: &'static str,
    echo: &'static str,
    /// One visitor: an IPv4 address, or the /64 an IPv6 network gives one customer.
    source: &'static str,
    /// One network: a /24, or the /48 one IPv6 site gets.
    network: &'static str,
}

const FAMILIES: [Family; 2] = [
    Family {
        name: "ip",
        index: 0,
        kind: "ipv4_addr",
        echo: "icmp",
        source: "ip saddr",
        network: "ip saddr & 255.255.255.0",
    },
    Family {
        name: "ip6",
        index: 1,
        kind: "ipv6_addr",
        echo: "icmpv6",
        source: "ip6 saddr & ffff:ffff:ffff:ffff::",
        network: "ip6 saddr & ffff:ffff:ffff::",
    },
];

impl TrafficLimits {
    /// `management` are the ports no limit is set on, and `refuse` is what a rule does with a
    /// packet over its limit.
    pub fn render(
        policy: &SecFloodPolicy,
        management: &std::collections::BTreeSet<u16>,
        ping_blocked: bool,
        refuse: &str,
    ) -> Self {
        let mut out = Self::default();
        if !policy.enabled || !policy.network_reviewed {
            return out;
        }
        let ports = LIMITED_PORTS
            .into_iter()
            .filter(|port| !management.contains(port))
            .map(|p| p.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        let tcp = format!("tcp dport {{ {ports} }} ct state new tcp flags & (syn | ack) == syn");
        let block = policy
            .block_minutes
            .filter(|minutes| policy.adaptive && *minutes > 0);
        for family in &FAMILIES {
            if !ping_blocked && let Some(n) = policy.ping_per_second {
                let scope = format!("{} type echo-request", family.echo);
                let rules = rate(
                    &mut out.sets,
                    policy,
                    family,
                    "echo",
                    &scope,
                    (n, n),
                    refuse,
                );
                out.packets.extend(rules);
            }
            if let Some(n) = policy.udp_packets_per_second {
                let scope = "udp dport { 53, 443 } ct direction original";
                let rules = rate(&mut out.sets, policy, family, "udp", scope, (n, n), refuse);
                out.packets.extend(rules);
            }
            if ports.is_empty() {
                continue;
            }
            let Family {
                name,
                kind,
                source,
                network,
                ..
            } = family;
            if let Some(n) = policy.new_connections_per_second {
                // An address that goes on while it is held back is no browser: it is blocked.
                if let Some(minutes) = block {
                    let held = HELD_SETS[family.index];
                    out.sets.push_str(&format!("  set {held} {{ type {kind}; flags dynamic,timeout; timeout {}s; size {SET_SIZE}; }}\n", minutes * 60));
                    out.sets.push_str(&format!("  set xp_over_{name} {{ type {kind}; flags dynamic,timeout; timeout 60s; size {SET_SIZE}; }}\n"));
                    let (rate, burst) = ((n / 6).max(2), n.saturating_mul(2).max(20));
                    out.connections.push(format!(
                        "{tcp} {source} @xp_tcp_{name}_quiet update @xp_over_{name} {{ {source} limit rate over {rate}/second burst {burst} packets }} add @{held} {{ {source} }}"
                    ));
                    // Only what opens something here: answers to the server's own connections pass,
                    // so nobody cuts it off from a third server by writing that one's address.
                    out.held.extend([
                        format!(
                            "{source} @{held} tcp flags & (fin | syn | rst | ack) == syn {refuse}"
                        ),
                        format!("{source} @{held} udp dport {{ 53, 443 }} {refuse}"),
                    ]);
                }
                let burst = policy.new_connections_burst.unwrap_or(n);
                let rules = rate(
                    &mut out.sets,
                    policy,
                    family,
                    "tcp",
                    &tcp,
                    (n, burst),
                    refuse,
                );
                out.connections.extend(rules);
            }
            if let Some(n) = policy.network_connections_per_second {
                let set = format!("xp_net_{name}");
                out.sets.push_str(&format!("  set {set} {{ type {kind}; flags dynamic,timeout; timeout 60s; size {SET_SIZE}; }}\n"));
                out.connections.push(format!(
                    "{tcp} update @{set} {{ {network} limit rate over {n}/second burst {} packets }} {refuse}",
                    n.saturating_mul(2)
                ));
            }
            if let Some(n) = policy.connections_per_address {
                // Conntrack releases entries as connections close. A timeout is invalid with ct count.
                let set = format!("xp_open_{name}");
                out.sets.push_str(&format!(
                    "  set {set} {{ type {kind}; flags dynamic; size {SET_SIZE}; }}\n"
                ));
                out.connections.push(format!(
                    "{tcp} add @{set} {{ {source} ct count over {n} }} {refuse}"
                ));
            }
        }
        out
    }
}

/// One bucket for each visitor, and with the automatic limits a short time without any.
fn rate(
    sets: &mut String,
    policy: &SecFloodPolicy,
    family: &Family,
    name: &str,
    scope: &str,
    (per_second, burst): (u32, u32),
    refuse: &str,
) -> Vec<String> {
    let Family { kind, source, .. } = family;
    let meter = format!("xp_{name}_{}", family.name);
    let quiet = format!("{meter}_quiet");
    let mut rules = Vec::new();
    sets.push_str(&format!(
        "  set {meter} {{ type {kind}; flags dynamic,timeout; timeout 60s; size {SET_SIZE}; }}\n"
    ));
    let cooldown = if policy.adaptive {
        let seconds = policy.quiet_seconds.unwrap_or(QUIET_SECONDS);
        sets.push_str(&format!("  set {quiet} {{ type {kind}; flags dynamic,timeout; timeout {seconds}s; size {SET_SIZE}; }}\n"));
        rules.push(format!("{scope} {source} @{quiet} {refuse}"));
        format!(" add @{quiet} {{ {source} }}")
    } else {
        String::new()
    };
    // A zero burst leaves only the current packet in the bucket.
    let capacity = burst.max(1);
    rules.push(format!(
        "{scope} update @{meter} {{ {source} limit rate over {per_second}/second burst {capacity} packets }}{cooldown} {refuse}"
    ));
    rules
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use xpanel_state::types::FloodLevel;

    use super::*;

    fn render(policy: &SecFloodPolicy, management: &[u16], ping_blocked: bool) -> TrafficLimits {
        let management: BTreeSet<u16> = management.iter().copied().collect();
        TrafficLimits::render(policy, &management, ping_blocked, "goto refused")
    }

    fn automatic(level: Option<FloodLevel>) -> SecFloodPolicy {
        SecFloodPolicy {
            network_reviewed: true,
            enabled: true,
            adaptive: true,
            level,
            ..Default::default()
        }
        .effective()
    }

    #[test]
    fn stored_packet_values_do_not_enable_filters_on_upgrade() {
        let saved: SecFloodPolicy = serde_json::from_str(
            r#"{"enabled":true,"pingPerSecond":5,"connectionsPerAddress":20,"webConnectionsPerAddress":30}"#,
        ).unwrap();
        for policy in [&saved, &saved.effective(), &SecFloodPolicy::default()] {
            let limits = render(policy, &[], false);
            assert!(
                limits.sets.is_empty()
                    && limits.connections.is_empty()
                    && limits.packets.is_empty()
                    && limits.held.is_empty()
            );
        }
        assert_eq!(saved.effective().web_connections_per_address, Some(30));
    }

    #[test]
    fn automatic_limits_expire_by_layer_and_address_family() {
        // Saved before the levels: the same numbers, and nothing that came with them.
        let limits = render(&automatic(None), &[22, 443, 2087], false);
        assert_eq!(limits.sets.matches("timeout 20s;").count(), 6);
        assert!(limits.held.is_empty() && !limits.sets.contains("xp_net_"));
        for (family, source) in [
            ("ip", "ip saddr"),
            ("ip6", "ip6 saddr & ffff:ffff:ffff:ffff::"),
        ] {
            let has = |rules: &[String], text: &str| rules.iter().any(|r| r.contains(text));
            assert!(has(
                &limits.packets,
                &format!("add @xp_echo_{family}_quiet")
            ));
            assert!(has(&limits.packets, &format!("add @xp_udp_{family}_quiet")));
            assert!(has(
                &limits.connections,
                &format!("add @xp_tcp_{family}_quiet")
            ));
            assert!(has(
                &limits.connections,
                &format!("{{ {source} ct count over 240 }}")
            ));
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
    fn an_address_that_goes_on_is_blocked_and_answers_to_the_server_still_pass() {
        let limits = render(&automatic(Some(FloodLevel::Balanced)), &[22, 2087], false);
        assert!(
            limits
                .sets
                .contains("set xp_held_ip { type ipv4_addr; flags dynamic,timeout; timeout 600s;")
        );
        // The block is measured before the quiet time drops the packet.
        let over = limits
            .connections
            .iter()
            .position(|r| r.contains("add @xp_held_ip {"))
            .unwrap();
        let quiet = limits
            .connections
            .iter()
            .position(|r| r.ends_with("@xp_tcp_ip_quiet goto refused"))
            .unwrap();
        assert!(over < quiet);
        assert_eq!(limits.held.len(), 4);
        assert!(
            limits
                .held
                .iter()
                .all(|r| r.contains("== syn goto") || r.contains("udp dport { 53, 443 }"))
        );
        assert!(
            limits
                .connections
                .iter()
                .any(|r| r.contains("{ ip saddr & 255.255.255.0 limit rate over 600/second"))
        );

        // The light level holds back and never blocks.
        let light = render(&automatic(Some(FloodLevel::Light)), &[], false);
        assert!(light.held.is_empty() && light.sets.contains("timeout 10s;"));
    }

    #[test]
    fn manual_limits_do_not_install_quiet_sets_or_duplicate_a_ping_block() {
        let policy = SecFloodPolicy {
            network_reviewed: true,
            enabled: true,
            ping_per_second: Some(2),
            new_connections_per_second: Some(12),
            new_connections_burst: Some(0),
            block_minutes: Some(10),
            ..Default::default()
        };
        let limits = render(&policy, &[], true);
        assert!(limits.packets.is_empty());
        assert_eq!(limits.connections.len(), 2);
        assert!(limits.connections[0].contains("over 12/second burst 1 packets"));
        assert!(!limits.sets.contains("quiet") && limits.held.is_empty());
    }
}
