//! What the firewall decides about a new connection, in the order the connection meets it. The
//! rules the kernel loads and the answer of the address test both come from this one plan, so the
//! screen never says something else than the server does.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Serialize;
use xpanel_core::Result;
use xpanel_os::types::ServerSettings;
use xpanel_state::types::{
    CountryMode, CountryScope, DoorMode, FirewallAction, FirewallProtocol, FirewallRule,
    FirewallRuleKind, StoredFirewallState,
};
use xpanel_state::validate::{
    ParsedCidr, ParsedIp, cidr_contains, format_cidr, parse_cidr_str, parse_port_spec,
};

/// The ports of the three panels: where they answer, and where they answer while they move.
#[derive(Debug, Clone, Default)]
pub(crate) struct PanelPorts {
    pub admin: BTreeSet<u16>,
    pub panel: BTreeSet<u16>,
    pub webmail: BTreeSet<u16>,
}

impl PanelPorts {
    pub fn all(&self) -> BTreeSet<u16> {
        self.admin
            .iter()
            .chain(&self.panel)
            .chain(&self.webmail)
            .copied()
            .collect()
    }
}

/// Networks no country owns: the server's own, and the ones behind a router.
pub(crate) const PRIVATE_NETWORKS: [&str; 8] = [
    "10.0.0.0/8",
    "100.64.0.0/10",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "fc00::/7",
    "fe80::/10",
];
// shortcut: a set this long loads in seconds on one processor; name fewer countries past it.
pub(crate) const COUNTRY_NETWORKS_MAX: usize = 100_000;

/// A service of the server and who enters. `ports` are as nftables writes them.
#[derive(Debug, Clone)]
pub(crate) struct Door {
    pub id: &'static str,
    pub ports: Vec<String>,
    /// Everybody enters, whatever is saved.
    pub fixed: bool,
    pub mode: DoorMode,
    pub sources: Vec<ParsedCidr>,
}

impl Door {
    pub fn has(&self, port: u16) -> bool {
        self.ports.iter().any(|spec| in_ports(spec, port))
    }
}

pub(crate) struct Countries {
    pub mode: CountryMode,
    pub ports: Vec<String>,
    /// IPv4 and IPv6 networks; `None` while the country database is missing, and then nobody is
    /// refused by country.
    pub networks: Option<[Vec<String>; 2]>,
}

pub(crate) struct Plan {
    pub enabled: bool,
    pub block_ping: bool,
    pub every_port: bool,
    pub rules: Vec<FirewallRule>,
    /// Entries of the address lists the rules name, IPv4 and IPv6.
    pub lists: BTreeMap<String, [Vec<ParsedCidr>; 2]>,
    pub doors: Vec<Door>,
    pub countries: Option<Countries>,
    pub trusted: Vec<ParsedCidr>,
    /// Ports outside the doors that something on the server opens.
    pub passages: Vec<Passage>,
}

/// A port a customer or another tool of the server opened: a database for named addresses, shared
/// folders, a program of an account. `reason` is the word the screens translate.
#[derive(Debug, Clone)]
pub(crate) struct Passage {
    pub port: u16,
    pub udp: bool,
    /// Everybody when `None`.
    pub sources: Option<Vec<ParsedCidr>>,
    pub reason: &'static str,
}

/// SSH, and the old port of it while a move proves the new one.
pub(crate) fn ssh_ports(settings: &ServerSettings) -> Vec<u16> {
    let previous = settings
        .ssh
        .as_ref()
        .and_then(|ssh| ssh.previous_port)
        .filter(|p| *p != settings.ssh_port);
    std::iter::once(settings.ssh_port).chain(previous).collect()
}

/// Where an address that failed too many sign-ins is refused.
pub(crate) fn banned_ports(settings: &ServerSettings, panels: &PanelPorts) -> BTreeSet<u16> {
    let mail = crate::ssh_autoban::MAIL_PORTS;
    ssh_ports(settings)
        .into_iter()
        .chain(panels.all())
        .chain(mail)
        .collect()
}

fn doors(
    firewall: &StoredFirewallState,
    settings: &ServerSettings,
    panels: &PanelPorts,
) -> Vec<Door> {
    let words = |ports: &[u16]| ports.iter().map(u16::to_string).collect::<Vec<_>>();
    let mut admin = panels.admin.clone();
    admin.insert(settings.panel_port);
    let mut ftp = vec!["21".to_owned()];
    match &settings.ftp {
        Some(f) if !f.enabled => {}
        Some(f) => ftp.push(format!("{}-{}", f.passive_ports.min, f.passive_ports.max)),
        None => ftp.push("30000-35000".to_owned()),
    }
    let own: Vec<(&'static str, Vec<String>)> = vec![
        ("ssh", words(&ssh_ports(settings))),
        ("admin", words(&admin.into_iter().collect::<Vec<_>>())),
        (
            "panel",
            words(&panels.panel.iter().copied().collect::<Vec<_>>()),
        ),
        (
            "webmail",
            words(&panels.webmail.iter().copied().collect::<Vec<_>>()),
        ),
        ("mail", words(&[465, 587, 993, 995])),
        ("files", words(&[2078, 2080])),
        ("ftp", ftp),
    ];
    let mut out = vec![
        door("web", words(&[80, 443]), None),
        door("delivery", words(&[25]), None),
        door("dns", words(&[53]), None),
    ];
    let mut taken: BTreeSet<String> = out.iter().flat_map(|d| d.ports.clone()).collect();
    for (id, ports) in own {
        // Two services on one port share the door of the first, and a website stays open.
        let ports: Vec<String> = ports
            .into_iter()
            .filter(|p| taken.insert(p.clone()))
            .collect();
        if !ports.is_empty() {
            out.push(door(id, ports, Some(firewall)));
        }
    }
    out
}

fn door(id: &'static str, ports: Vec<String>, firewall: Option<&StoredFirewallState>) -> Door {
    let saved = firewall.and_then(|f| f.doors.get(id));
    Door {
        id,
        ports,
        fixed: firewall.is_none(),
        mode: saved.map_or(DoorMode::Open, |d| d.mode),
        sources: saved
            .into_iter()
            .flat_map(|d| &d.sources)
            .filter_map(|s| parse_cidr_str(s))
            .collect(),
    }
}

/// The networks of the countries a rule names, from the installed database.
pub(crate) fn country_networks(
    codes: &[String],
    database: &Path,
) -> Result<Option<[Vec<String>; 2]>> {
    let Ok(db) = std::fs::read(database) else {
        return Ok(None);
    };
    let codes: BTreeSet<String> = codes.iter().cloned().collect();
    let mut out = [Vec::new(), Vec::new()];
    for network in xpanel_os::geoip::Reader::new(&db)?.networks(&codes)? {
        out[usize::from(network.contains(':'))].push(network);
    }
    let count = out[0].len() + out[1].len();
    if count > COUNTRY_NETWORKS_MAX {
        return Err(xpanel_core::XpanelError::with_detail(
            xpanel_core::ErrorCode::Validation,
            "these countries have too many networks for the firewall; name fewer of them",
            [
                ("reason".to_owned(), serde_json::json!("too_many_networks")),
                ("networks".to_owned(), serde_json::json!(count)),
            ]
            .into(),
        ));
    }
    Ok(Some(out))
}

impl Plan {
    /// `firewall` is valid; `panels` are the ports of the saved panel binding.
    pub fn new(
        firewall: &StoredFirewallState,
        settings: &ServerSettings,
        panels: &PanelPorts,
        database: &Path,
    ) -> Result<Self> {
        let enabled = firewall.enabled.unwrap_or(!firewall.rules.is_empty());
        let rules: Vec<FirewallRule> = firewall
            .rules
            .iter()
            .filter(|r| enabled && r.enabled)
            .cloned()
            .collect();
        let mut lists = BTreeMap::new();
        for name in rules.iter().filter_map(|r| r.list.as_deref()) {
            let Some(list) = firewall.prefix_lists.iter().find(|l| l.name == name) else {
                continue;
            };
            let mut sets = [Vec::new(), Vec::new()];
            for cidr in list.entries.iter().filter_map(|e| parse_cidr_str(e)) {
                sets[usize::from(cidr.version == 6)].push(cidr);
            }
            lists.insert(name.to_owned(), sets);
        }
        let doors = doors(firewall, settings, panels);
        let countries = match firewall.countries.as_ref().filter(|_| enabled) {
            None => None,
            Some(policy) => Some(Countries {
                mode: policy.mode,
                ports: doors
                    .iter()
                    .filter(|d| !d.fixed || (d.id == "web" && policy.scope == CountryScope::Sites))
                    .flat_map(|d| d.ports.clone())
                    .filter(|p| p != "80")
                    .collect(),
                networks: country_networks(&policy.codes, database)?,
            }),
        };
        Ok(Self {
            enabled,
            block_ping: firewall.block_ping.unwrap_or(false),
            every_port: firewall.every_port,
            rules,
            lists,
            doors,
            countries,
            trusted: firewall
                .trusted
                .iter()
                .filter_map(|t| parse_cidr_str(t))
                .collect(),
            passages: Vec::new(),
        })
    }

    /// Who signs in to run the server enters here; no flood limit and no timed block touches it.
    pub fn operator_ports(&self) -> BTreeSet<u16> {
        self.doors
            .iter()
            .filter(|d| matches!(d.id, "ssh" | "admin" | "panel" | "webmail"))
            .flat_map(|d| &d.ports)
            .filter_map(|p| p.parse().ok())
            .collect()
    }

    /// Whether a rule governs every port of an address, before anything else is asked.
    pub fn is_gate_rule(&self, rule: &FirewallRule) -> bool {
        self.every_port
            && rule.protocol.is_none()
            && matches!(
                rule.kind,
                FirewallRuleKind::Ip | FirewallRuleKind::PrefixList
            )
    }

    fn rule_covers(&self, rule: &FirewallRule, ip: ParsedIp) -> bool {
        match rule.kind {
            FirewallRuleKind::PrefixList => rule
                .list
                .as_ref()
                .and_then(|name| self.lists.get(name))
                .is_some_and(|sets| sets.iter().flatten().any(|c| cidr_contains(*c, ip))),
            _ => rule
                .source
                .as_deref()
                .and_then(parse_cidr_str)
                .is_none_or(|c| cidr_contains(c, ip)),
        }
    }

    pub fn port_matches(rule: &FirewallRule, port: u16, udp: bool) -> bool {
        let protocol = match rule.protocol {
            None | Some(FirewallProtocol::Both) => true,
            Some(FirewallProtocol::Tcp) => !udp,
            Some(FirewallProtocol::Udp) => udp,
        };
        protocol && rule.port.as_deref().is_none_or(|spec| in_ports(spec, port))
    }

    fn is_trusted(&self, ip: ParsedIp) -> bool {
        self.trusted.iter().any(|c| cidr_contains(*c, ip))
    }

    pub fn door_at(&self, port: u16) -> Option<&Door> {
        self.doors.iter().find(|d| d.has(port))
    }

    /// The rules that open a port no door has, for whoever they name.
    pub fn opening_rules(&self) -> impl Iterator<Item = &FirewallRule> {
        self.rules.iter().filter(|rule| {
            rule.kind == FirewallRuleKind::Port
                && rule.action == FirewallAction::Accept
                && !rule
                    .port
                    .as_deref()
                    .and_then(parse_port_spec)
                    .is_some_and(|(from, to)| from == to && self.door_at(from).is_some())
        })
    }

    /// What a new connection from `ip` to `port` meets, step by step, up to the one that decides.
    /// `now` is what the kernel holds at this moment.
    pub fn test(&self, ip: ParsedIp, port: u16, udp: bool, now: &LiveSets) -> Vec<Step> {
        let mut steps = Vec::new();
        let trusted = self.is_trusted(ip);
        if now.by_hand.iter().any(|c| cidr_contains(*c, ip)) {
            steps.push(Step::refused("blocked", "hand_block"));
            return steps;
        }
        if now.banned.iter().any(|c| cidr_contains(*c, ip))
            && now.banned_ports.contains(&port)
            && !udp
        {
            steps.push(Step::refused("blocked", "sign_in_ban"));
            return steps;
        }
        if now.held.iter().any(|c| cidr_contains(*c, ip))
            && !self.operator_ports().contains(&port)
            && !trusted
        {
            steps.push(Step::refused("blocked", "flood_block"));
            return steps;
        }
        if now.known && !trusted && (now.known_sign_in || !self.operator_ports().contains(&port)) {
            steps.push(Step::refused("known", "bad_address"));
            return steps;
        }
        let passage = self
            .passages
            .iter()
            .filter(|p| p.port == port && p.udp == udp)
            .find(|p| {
                p.sources
                    .as_ref()
                    .is_none_or(|s| s.iter().any(|c| cidr_contains(*c, ip)))
            });
        if !self.enabled {
            // Off, only the database port has a guard of its own.
            steps.push(if port == 3306 && !udp && passage.is_none() {
                Step::refused("closed", "database")
            } else {
                Step::passed("closed", "firewall_off")
            });
            return steps;
        }
        for rule in self.rules.iter().filter(|r| self.is_gate_rule(r)) {
            if self.rule_covers(rule, ip) {
                if rule.action == FirewallAction::Accept {
                    break;
                }
                steps.push(Step::by_rule(rule));
                return steps;
            }
        }
        steps.push(Step::passed(
            "blocked",
            if trusted { "trusted" } else { "none" },
        ));
        steps.push(Step::passed(
            "flood",
            if trusted { "trusted" } else { "within" },
        ));
        let entry = |door: &Door| {
            let enters = match door.mode {
                DoorMode::Open => true,
                DoorMode::Closed => false,
                DoorMode::Chosen => door.sources.iter().any(|c| cidr_contains(*c, ip)),
            };
            enters.then(|| Step::passed("closed", "door").at(door.id))
        };
        let door = self.door_at(port).filter(|_| !udp || port == 53);
        let first = door.filter(|d| !self.every_port && first_doors(d));
        if let Some(step) = first.and_then(entry) {
            steps.push(step);
            return steps;
        }
        for rule in &self.rules {
            let governs = matches!(
                rule.kind,
                FirewallRuleKind::Port | FirewallRuleKind::Ip | FirewallRuleKind::PrefixList
            );
            if governs && self.rule_covers(rule, ip) && Self::port_matches(rule, port, udp) {
                steps.push(Step::by_rule(rule));
                return steps;
            }
        }
        if let Some(countries) = &self.countries
            && !udp
            && countries.ports.iter().any(|spec| in_ports(spec, port))
        {
            let listed = countries.networks.as_ref().map(|sets| {
                sets[usize::from(ip.version == 6)]
                    .iter()
                    .filter_map(|n| parse_cidr_str(n))
                    .any(|c| cidr_contains(c, ip))
            });
            let private = PRIVATE_NETWORKS
                .iter()
                .filter_map(|n| parse_cidr_str(n))
                .any(|c| cidr_contains(c, ip));
            let refused = !trusted
                && match (countries.mode, listed) {
                    (_, None) => false,
                    (CountryMode::Block, Some(listed)) => listed,
                    (CountryMode::Allow, Some(listed)) => !listed && !private,
                };
            if refused {
                steps.push(Step::refused("country", "country"));
                return steps;
            }
            steps.push(Step::passed("country", "none"));
        }
        steps.push(match door {
            Some(door) => {
                entry(door).unwrap_or_else(|| Step::refused("closed", "door").at(door.id))
            }
            None => match passage {
                Some(passage) => Step::passed("closed", passage.reason),
                None => Step::refused("closed", "no_rule"),
            },
        });
        steps
    }

    /// The lines of the `input` chain that decide by country. They stand after the operator's own
    /// rules, so an address or a port those accept enters from any country.
    pub fn country_lines(&self) -> Vec<String> {
        let Some((countries, networks)) = self
            .countries
            .as_ref()
            .and_then(|c| Some((c, c.networks.as_ref()?)))
        else {
            return Vec::new();
        };
        let ports = countries.ports.join(", ");
        let mut out = Vec::new();
        for (family, index) in [("ip", 0), ("ip6", 1)] {
            let set = COUNTRY_SETS[index];
            let trusted = crate::traffic_limits::TRUSTED_SETS[index];
            let named = !networks[index].is_empty();
            let matches = match countries.mode {
                CountryMode::Block if named => format!("{family} saddr @{set}"),
                CountryMode::Block => continue,
                CountryMode::Allow => format!("{family} saddr != @{set}"),
            };
            out.push(format!(
                "tcp dport {{ {ports} }} ct state new {matches} {family} saddr != @{trusted} goto refuse_country"
            ));
        }
        out
    }

    /// The members of the two country sets. Private networks are nobody's country, so a rule that
    /// lets named countries in lets them in too.
    pub fn country_sets(&self) -> [Vec<String>; 2] {
        let Some((countries, networks)) = self
            .countries
            .as_ref()
            .and_then(|c| Some((c, c.networks.as_ref()?)))
        else {
            return Default::default();
        };
        let mut sets = networks.clone();
        if countries.mode == CountryMode::Allow {
            for network in PRIVATE_NETWORKS {
                sets[usize::from(network.contains(':'))].push(network.to_owned());
            }
        }
        sets
    }

    /// The accept lines of the doors `which` takes, in the order of the doors.
    pub fn door_lines(&self, which: impl Fn(&Door) -> bool) -> Vec<String> {
        let mut out = Vec::new();
        for door in self.doors.iter().filter(|d| which(d)) {
            let ports = door.ports.join(", ");
            let name = door.id;
            match door.mode {
                DoorMode::Open => out.push(format!(
                    "tcp dport {{ {ports} }} accept comment \"xpanel: {name}\""
                )),
                DoorMode::Closed => {}
                DoorMode::Chosen => {
                    for (family, version) in [("ip", 4), ("ip6", 6)] {
                        let sources: Vec<String> = door
                            .sources
                            .iter()
                            .filter(|c| c.version == version)
                            .map(|c| format_cidr(*c))
                            .collect();
                        if !sources.is_empty() {
                            out.push(format!(
                                "tcp dport {{ {ports} }} {family} saddr @{} accept comment \"xpanel: {name}\"",
                                door_set(name, version)
                            ));
                        }
                    }
                }
            }
        }
        out
    }

    /// The address sets of the doors with chosen addresses: name, family and entries.
    pub fn door_sets(&self) -> Vec<(String, u8, Vec<String>)> {
        let mut out = Vec::new();
        for door in self.doors.iter().filter(|d| d.mode == DoorMode::Chosen) {
            for version in [4, 6] {
                let entries: Vec<String> = door
                    .sources
                    .iter()
                    .filter(|c| c.version == version)
                    .map(|c| format_cidr(*c))
                    .collect();
                if !entries.is_empty() {
                    out.push((door_set(door.id, version), version, entries));
                }
            }
        }
        out
    }
}

pub(crate) const COUNTRY_SETS: [&str; 2] = ["xp_country_ip", "xp_country_ip6"];

fn door_set(id: &str, version: u8) -> String {
    format!("xp_door_{id}_v{version}")
}

/// The doors rules saved before `every_port` never closed.
pub(crate) fn first_doors(door: &Door) -> bool {
    matches!(door.id, "web" | "ssh" | "admin" | "panel" | "webmail")
}

fn in_ports(spec: &str, port: u16) -> bool {
    parse_port_spec(spec).is_some_and(|(from, to)| (from..=to).contains(&port))
}

/// The addresses the kernel refuses at this moment.
#[derive(Default)]
pub(crate) struct LiveSets {
    pub banned: Vec<ParsedCidr>,
    pub banned_ports: BTreeSet<u16>,
    pub held: Vec<ParsedCidr>,
    pub by_hand: Vec<ParsedCidr>,
    /// Whether a list of bad addresses refuses the address that is asked for, and whether on the
    /// ports of SSH and the panel too.
    pub known: bool,
    pub known_sign_in: bool,
}

/// One gate a connection met. `gate` and `reason` are the words the screens translate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Step {
    pub gate: &'static str,
    pub passed: bool,
    pub reason: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub door: Option<&'static str>,
}

impl Step {
    fn passed(gate: &'static str, reason: &'static str) -> Self {
        Self {
            gate,
            passed: true,
            reason,
            rule: None,
            door: None,
        }
    }

    fn refused(gate: &'static str, reason: &'static str) -> Self {
        Self {
            passed: false,
            ..Self::passed(gate, reason)
        }
    }

    fn by_rule(rule: &FirewallRule) -> Self {
        let passed = rule.action == FirewallAction::Accept;
        Self {
            passed,
            rule: Some(rule.id.clone()),
            ..Self::passed(if passed { "closed" } else { "blocked" }, "rule")
        }
    }

    fn at(self, door: &'static str) -> Self {
        Self {
            door: Some(door),
            ..self
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use xpanel_state::validate::{parse_ip_str, validate_stored_firewall_state};

    use super::*;

    fn settings() -> ServerSettings {
        let snapshot: crate::ports::StateSnapshot = serde_json::from_value(json!({
            "server": { "settings": {
                "hostname": "srv.example.test", "nameservers": ["ns1.example.test"],
                "adminEmail": null, "engine": "apache", "apacheMpm": "itk",
                "panelPort": 2087, "sshPort": 22, "backendPort": 8080, "backendTlsPort": 8443
            }}
        }))
        .unwrap();
        crate::compiler::to_os_server_settings(&snapshot.server.unwrap().settings)
    }

    fn plan(change: Value) -> Plan {
        let mut raw = json!({ "enabled": true, "blockPing": false, "prefixLists": [], "rules": [], "everyPort": true });
        for (key, value) in change.as_object().unwrap() {
            raw[key] = value.clone();
        }
        let firewall = serde_json::from_value(raw).unwrap();
        let panels = PanelPorts {
            admin: [2087].into(),
            panel: [2083].into(),
            webmail: [2096].into(),
        };
        Plan::new(
            &validate_stored_firewall_state(&firewall).unwrap(),
            &settings(),
            &panels,
            Path::new("/nonexistent"),
        )
        .unwrap()
    }

    fn enters(plan: &Plan, ip: &str, port: u16) -> bool {
        let steps = plan.test(parse_ip_str(ip).unwrap(), port, false, &LiveSets::default());
        steps.last().unwrap().passed
    }

    fn rule(id: &str, kind: &str, action: &str, port: Value, source: Value) -> Value {
        let protocol = if port.is_null() {
            Value::Null
        } else {
            json!("tcp")
        };
        json!({ "id": id, "kind": kind, "action": action, "protocol": protocol, "port": port,
            "source": source, "forwardTo": null, "list": null, "comment": "", "enabled": true })
    }

    #[test]
    fn a_blocked_address_is_refused_everywhere_and_an_exception_above_it_enters() {
        let rules = json!([
            rule("office", "ip", "accept", Value::Null, json!("198.51.100.7")),
            rule("bad", "ip", "drop", Value::Null, json!("198.51.100.0/24")),
        ]);
        let now = plan(json!({ "rules": rules }));
        for port in [22, 80, 443, 2083, 2087, 993, 9999] {
            assert!(!enters(&now, "198.51.100.9", port), "{port}");
        }
        assert!(enters(&now, "198.51.100.7", 443) && enters(&now, "203.0.113.1", 443));

        // Rules from before keep off the websites and the sign-in ports until they are told.
        let before = plan(json!({ "rules": rules, "everyPort": false }));
        for port in [22, 80, 443, 2083, 2087] {
            assert!(enters(&before, "198.51.100.9", port), "{port}");
        }
        assert!(!enters(&before, "198.51.100.9", 993));
    }

    #[test]
    fn a_door_lets_in_everybody_the_chosen_or_nobody() {
        let p = plan(json!({ "doors": {
            "ssh": { "mode": "chosen", "sources": ["203.0.113.0/24", "2001:db8::/32"] },
            "ftp": { "mode": "closed" },
        }}));
        assert!(enters(&p, "203.0.113.9", 22) && enters(&p, "2001:db8::1", 22));
        assert!(!enters(&p, "198.51.100.1", 22));
        assert!(!enters(&p, "203.0.113.9", 21) && !enters(&p, "203.0.113.9", 30_500));
        for port in [25, 53, 80, 443, 2083, 2087, 2096, 465, 2078] {
            assert!(enters(&p, "198.51.100.1", port), "{port}");
        }
        assert!(!enters(&p, "198.51.100.1", 3306) && !enters(&p, "198.51.100.1", 8088));

        let lines = p.door_lines(|_| true).join("\n");
        assert!(lines.contains("tcp dport { 22 } ip saddr @xp_door_ssh_v4 accept"));
        assert!(!lines.contains("21"), "{lines}");
        assert_eq!(p.door_sets()[0].2, ["203.0.113.0/24"]);
    }

    #[test]
    fn the_test_names_what_decided() {
        let p = plan(json!({
            "trusted": ["192.0.2.4"],
            "rules": [rule("db", "port", "accept", json!("3306"), json!("192.0.2.0/24"))],
        }));
        let live = LiveSets {
            banned: vec![parse_cidr_str("203.0.113.5").unwrap()],
            banned_ports: [22, 2087].into(),
            held: vec![
                parse_cidr_str("203.0.113.6").unwrap(),
                parse_cidr_str("192.0.2.4").unwrap(),
            ],
            by_hand: vec![parse_cidr_str("2001:db8:4a::/64").unwrap()],
            ..Default::default()
        };
        let ask = |ip: &str, port| {
            p.test(parse_ip_str(ip).unwrap(), port, false, &live)
                .pop()
                .unwrap()
        };
        assert_eq!(ask("203.0.113.5", 22).reason, "sign_in_ban");
        assert!(
            ask("203.0.113.5", 443).passed,
            "a sign-in ban leaves the websites open"
        );
        assert_eq!(ask("203.0.113.6", 443).reason, "flood_block");
        assert_eq!(ask("2001:db8:4a::9", 2087).reason, "hand_block");
        assert!(
            ask("203.0.113.6", 2087).passed,
            "a timed block never closes the panel"
        );
        assert!(
            ask("192.0.2.4", 443).passed,
            "a trusted address is never held"
        );
        assert_eq!(ask("192.0.2.9", 3306).rule.as_deref(), Some("db"));
        assert_eq!(ask("198.51.100.1", 3306).reason, "no_rule");
        assert_eq!(ask("198.51.100.1", 443).door, Some("web"));
    }

    #[test]
    fn countries_leave_certificates_mail_and_private_networks_alone() {
        let countries = |mode: CountryMode, scope| Plan {
            countries: Some(Countries {
                mode,
                ports: plan(json!({}))
                    .doors
                    .iter()
                    .filter(|d| !d.fixed || (d.id == "web" && scope))
                    .flat_map(|d| d.ports.clone())
                    .filter(|p| p != "80")
                    .collect(),
                networks: Some([vec!["198.51.100.0/24".to_owned()], Vec::new()]),
            }),
            ..plan(json!({ "trusted": ["203.0.113.9"] }))
        };
        let block = countries(CountryMode::Block, true);
        assert!(!enters(&block, "198.51.100.1", 443) && !enters(&block, "198.51.100.1", 22));
        for port in [80, 25, 53] {
            assert!(enters(&block, "198.51.100.1", port), "{port}");
        }
        assert_eq!(
            block.country_lines().len(),
            1,
            "no IPv6 network, no IPv6 rule"
        );
        assert!(block.country_sets()[0].len() == 1);

        let allow = countries(CountryMode::Allow, false);
        assert!(enters(&allow, "198.51.100.1", 22) && !enters(&allow, "203.0.113.1", 22));
        assert!(enters(&allow, "203.0.113.1", 443), "sign-in ports only");
        assert!(enters(&allow, "203.0.113.9", 22), "trusted");
        assert!(
            enters(&allow, "10.1.2.3", 22),
            "a private network has no country"
        );
        assert_eq!(allow.country_lines().len(), 2);
        assert!(allow.country_sets()[1].contains(&"fc00::/7".to_owned()));
    }
}
