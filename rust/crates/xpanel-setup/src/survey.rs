//! What the server is, measured before anything is asked, and the choices that suit it.

use std::collections::BTreeMap;
use std::fs;
use std::net::{IpAddr, ToSocketAddrs};
use std::path::Path;
use std::process::Command;

use nix::sys::statvfs::statvfs;
use serde::Serialize;
use serde_json::{Value, json};
use xpanel_lifecycle::inplace::model::{Detection, Panel, PortUse};
use xpanel_lifecycle::inplace::panels;
use xpanel_lifecycle::inplace::system::SystemHost;
use xpanel_os::{assert_modsecurity_packaged, profile_for_release, read_os_release};

use crate::choices::{Choices, Offer, is_panel_name};

const MIB: u64 = 1024 * 1024;
const GIB: u64 = 1024 * MIB;
/// Under this the whole hosting stack leaves nothing for the sites; a 2 GB server reports a little less.
const MEMORY_FOR_EVERYTHING: u64 = 1800 * MIB;
/// A 1 GB server reports a little less than 1 GB.
const MEMORY_LEAST: u64 = 900 * MIB;
/// The packages and one release take under 4 GB, measured on fresh servers.
const DISK_LEAST: u64 = 5 * GIB;
const DISK_COMFORTABLE: u64 = 15 * GIB;
const CONTROLLERS: [&str; 4] = ["cpu", "memory", "io", "pids"];
/// Programs the installer sets up itself, so one that already runs is taken over with its settings.
const TAKEN_OVER: [&str; 13] = [
    "nginx",
    "apache2",
    "httpd",
    "mariadbd",
    "mysqld",
    "postgres",
    "redis-server",
    "master",
    "dovecot",
    "exim4",
    "pdns_server",
    "named",
    "pure-ftpd",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum State {
    Ok,
    Warn,
    Bad,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Check {
    pub id: &'static str,
    pub state: State,
    pub reason: &'static str,
    pub facts: BTreeMap<&'static str, Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Survey {
    pub release: String,
    pub system: String,
    pub processors: usize,
    pub memory_bytes: u64,
    pub disk_free_bytes: u64,
    pub addresses: Vec<IpAddr>,
    pub checks: Vec<Check>,
    pub suggested: Choices,
    pub hostname_source: &'static str,
    pub php_versions: Vec<String>,
    pub unavailable: Vec<&'static str>,
}

impl Survey {
    pub fn refuses(&self) -> bool {
        self.checks.iter().any(|c| c.state == State::Bad)
    }

    pub fn offer(&self) -> Offer {
        Offer {
            addresses: self.addresses.clone(),
            php: self.php_versions.clone(),
            modsecurity: !self.unavailable.contains(&"modsecurity"),
        }
    }
}

/// The filesystem that holds `/home`, and whether it counts what each account uses.
pub struct Home {
    pub kind: String,
    pub quota: bool,
}

/// What the measurements read, apart from judging it, so the judgement is tested without a server.
pub struct Facts {
    pub release: String,
    pub system: String,
    pub supported: bool,
    pub php_versions: Vec<String>,
    pub php_default: String,
    pub modsecurity: bool,
    pub panel: Option<(String, bool)>,
    pub processors: usize,
    pub memory_bytes: u64,
    pub disk_free_bytes: u64,
    pub home: Home,
    pub missing_controllers: Vec<&'static str>,
    pub ports: Vec<PortUse>,
    pub assigned: Vec<IpAddr>,
    pub reached: Option<IpAddr>,
    pub hostname: Option<(String, &'static str)>,
}

fn check(id: &'static str, state: State, reason: &'static str, facts: Value) -> Check {
    let facts = match facts {
        Value::Object(map) => map
            .into_iter()
            .filter_map(|(key, value)| {
                [
                    "system",
                    "name",
                    "totalBytes",
                    "freeBytes",
                    "ports",
                    "address",
                ]
                .into_iter()
                .find(|known| *known == key)
                .map(|known| (known, value))
            })
            .collect(),
        _ => BTreeMap::new(),
    };
    Check {
        id,
        state,
        reason,
        facts,
    }
}

pub fn judge(facts: Facts) -> Survey {
    let mut checks = Vec::new();
    let system = json!({ "system": facts.system });
    checks.push(if facts.supported {
        check("system", State::Ok, "supported", system)
    } else {
        check("system", State::Bad, "unsupported", system)
    });
    checks.push(match &facts.panel {
        None => check("panel", State::Ok, "clean", json!({})),
        Some((name, true)) => check("panel", State::Bad, "xpanel", json!({ "name": name })),
        Some((name, false)) => check("panel", State::Bad, "other", json!({ "name": name })),
    });
    let memory = json!({ "totalBytes": facts.memory_bytes });
    checks.push(match facts.memory_bytes {
        m if m < MEMORY_LEAST => check("memory", State::Bad, "tooSmall", memory),
        m if m < MEMORY_FOR_EVERYTHING => check("memory", State::Warn, "small", memory),
        _ => check("memory", State::Ok, "enough", memory),
    });
    let disk = json!({ "freeBytes": facts.disk_free_bytes });
    checks.push(match facts.disk_free_bytes {
        d if d < DISK_LEAST => check("disk", State::Bad, "full", disk),
        d if d < DISK_COMFORTABLE => check("disk", State::Warn, "small", disk),
        _ => check("disk", State::Ok, "enough", disk),
    });
    let home = json!({ "name": facts.home.kind });
    checks.push(match facts.home.kind.as_str() {
        "ext4" => check("home", State::Ok, "ready", home),
        "xfs" if facts.home.quota => check("home", State::Ok, "ready", home),
        // The installer turns the limits on for ext4. XFS takes them only as it is mounted.
        "xfs" => check("home", State::Warn, "unmounted", home),
        _ => check("home", State::Bad, "unsupported", home),
    });
    checks.push(if facts.missing_controllers.is_empty() {
        check("cgroups", State::Ok, "ready", json!({}))
    } else {
        check(
            "cgroups",
            State::Bad,
            "missing",
            json!({ "name": facts.missing_controllers.join(", ") }),
        )
    });
    checks.push(judge_ports(&facts.ports));
    // The panel listens on its own addresses, so one the provider only forwards here cannot carry it.
    let translated = facts.reached.filter(|a| !facts.assigned.contains(a));
    checks.push(match (facts.assigned.first(), translated) {
        (Some(address), _) => check(
            "address",
            State::Ok,
            "assigned",
            json!({ "address": address }),
        ),
        (None, Some(address)) => check(
            "address",
            State::Bad,
            "translated",
            json!({ "address": address }),
        ),
        (None, None) => check("address", State::Bad, "none", json!({})),
    });

    // The address this page was opened at is the one that surely works.
    let mut addresses = facts.assigned.clone();
    addresses.sort_by_key(|a| (Some(*a) != facts.reached, a.is_ipv6()));
    let first = addresses
        .first()
        .map(ToString::to_string)
        .unwrap_or_default();
    let roomy = facts.memory_bytes >= MEMORY_FOR_EVERYTHING;
    let (hostname, hostname_source) = facts
        .hostname
        .map_or((String::new(), "none"), |(name, source)| (name, source));
    let email = hostname
        .split_once('.')
        .map(|(_, domain)| {
            if domain.contains('.') {
                domain
            } else {
                hostname.as_str()
            }
        })
        .map(|domain| format!("admin@{domain}"))
        .unwrap_or_default();
    Survey {
        suggested: Choices {
            certificate: true,
            addresses: addresses.iter().take(4).map(ToString::to_string).collect(),
            email,
            // Only the person can accept them.
            accept_terms: false,
            php: facts.php_default,
            mail: roomy,
            dns: false,
            dns_address: first,
            ftp: roomy,
            mariadb: true,
            modsecurity: false,
            hostname,
        },
        hostname_source,
        release: facts.release,
        system: facts.system,
        processors: facts.processors,
        memory_bytes: facts.memory_bytes,
        disk_free_bytes: facts.disk_free_bytes,
        addresses,
        checks,
        php_versions: facts.php_versions,
        unavailable: if facts.modsecurity {
            Vec::new()
        } else {
            vec!["modsecurity"]
        },
    }
}

fn judge_ports(ports: &[PortUse]) -> Check {
    let used: Vec<&PortUse> = ports
        .iter()
        .filter(|p| {
            !matches!(
                p.program.as_str(),
                "systemd-resolve" | "sshd" | "xpanel-setup"
            )
        })
        .collect();
    let named = |list: &[&PortUse]| {
        let mut ports: Vec<String> = list.iter().map(|p| p.port.to_string()).collect();
        let mut names: Vec<&str> = list.iter().map(|p| p.program.as_str()).collect();
        ports.dedup();
        names.sort_unstable();
        names.dedup();
        json!({ "ports": ports.join(", "), "name": names.join(", ") })
    };
    let foreign: Vec<&PortUse> = used
        .iter()
        .copied()
        .filter(|p| !TAKEN_OVER.contains(&p.program.as_str()))
        .collect();
    if !foreign.is_empty() {
        check("ports", State::Bad, "taken", named(&foreign))
    } else if !used.is_empty() {
        check("ports", State::Warn, "known", named(&used))
    } else {
        check("ports", State::Ok, "free", json!({}))
    }
}

/// Reads the server. `reached` is the address the browser used.
pub fn measure(release: &str, reached: Option<IpAddr>) -> Survey {
    let os = read_os_release().ok();
    let profile = os.as_ref().and_then(|os| profile_for_release(os).ok());
    let detection = panels::detect(&SystemHost).ok();
    let php_versions: Vec<String> = profile
        .as_ref()
        .map(|p| p.php_versions().iter().map(|v| (*v).to_owned()).collect())
        .unwrap_or_default();
    // As `PHP_DEFAULT` of scripts/install.sh: 8.3 where the package source builds it, else the system's own.
    let php_default = php_versions
        .iter()
        .find(|v| *v == "8.3")
        .or(php_versions.last())
        .cloned()
        .unwrap_or_default();
    let assigned = assigned_addresses();
    let hostname = suggest_name(&assigned, reached);
    judge(Facts {
        release: release.to_owned(),
        system: os.map_or_else(|| "Linux".to_owned(), |os| os.pretty_name),
        supported: profile.is_some() && std::env::consts::ARCH == "x86_64",
        php_versions,
        php_default,
        modsecurity: profile
            .as_ref()
            .is_some_and(|p| assert_modsecurity_packaged(p).is_ok()),
        panel: installed_panel(detection.as_ref()),
        processors: std::thread::available_parallelism().map_or(1, usize::from),
        memory_bytes: memory_total(&fs::read_to_string("/proc/meminfo").unwrap_or_default()),
        disk_free_bytes: free_bytes("/"),
        home: filesystem_of(
            &fs::read_to_string("/proc/mounts").unwrap_or_default(),
            "/home",
        ),
        missing_controllers: missing_controllers(
            &fs::read_to_string("/sys/fs/cgroup/cgroup.controllers").unwrap_or_default(),
        ),
        ports: detection.map(|d| d.ports).unwrap_or_default(),
        assigned,
        reached,
        hostname,
    })
}

/// The panel that runs here, and whether it is xPanel itself.
fn installed_panel(detection: Option<&Detection>) -> Option<(String, bool)> {
    if let Ok(target) = fs::read_link("/opt/xpanel/current")
        && Path::new("/var/lib/xpanel/control.db").exists()
    {
        let release = target.file_name().map(|n| n.to_string_lossy().into_owned());
        return Some((release.unwrap_or_default(), true));
    }
    detection
        .filter(|d| d.panel != Panel::Generic)
        .map(|d| (d.panel.label().to_owned(), false))
}

fn memory_total(meminfo: &str) -> u64 {
    meminfo
        .lines()
        .find_map(|line| line.strip_prefix("MemTotal:"))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|kib| kib.parse::<u64>().ok())
        .map_or(0, |kib| kib * 1024)
}

fn free_bytes(path: &str) -> u64 {
    statvfs(path).map_or(0, |fs| fs.blocks_available() * fs.fragment_size())
}

/// The type of the filesystem that holds `path`: the longest mount point above it, the last one mounted there.
fn filesystem_of(mounts: &str, path: &str) -> Home {
    mounts
        .lines()
        .filter_map(|line| {
            let mut cols = line.split_whitespace().skip(1);
            Some((cols.next()?, cols.next()?, cols.next()?))
        })
        .filter(|(at, ..)| Path::new(path).starts_with(at))
        .max_by_key(|(at, ..)| at.len())
        .map_or_else(
            || Home {
                kind: "unknown".to_owned(),
                quota: false,
            },
            |(_, kind, options)| Home {
                kind: kind.to_owned(),
                quota: options
                    .split(',')
                    .any(|o| matches!(o, "usrquota" | "uquota" | "quota")),
            },
        )
}

fn missing_controllers(offered: &str) -> Vec<&'static str> {
    let offered: Vec<&str> = offered.split_whitespace().collect();
    CONTROLLERS
        .into_iter()
        .filter(|wanted| !offered.contains(wanted))
        .collect()
}

pub fn is_public(address: &IpAddr) -> bool {
    match address {
        IpAddr::V4(a) => {
            let [first, second, ..] = a.octets();
            !(a.is_private()
                || a.is_loopback()
                || a.is_link_local()
                || a.is_unspecified()
                || a.is_broadcast()
                || a.is_multicast()
                || first == 0
                || first >= 240
                || (first == 100 && (64..128).contains(&second)))
        }
        IpAddr::V6(a) => {
            !(a.is_loopback()
                || a.is_unspecified()
                || a.is_multicast()
                || a.is_unique_local()
                || a.is_unicast_link_local()
                || a.to_ipv4_mapped().is_some())
        }
    }
}

/// The public addresses of this server's interfaces.
fn assigned_addresses() -> Vec<IpAddr> {
    interface_addresses(is_public)
}

/// Where the terminal says to open the page: the public addresses, IPv4 first, or on a server that
/// has none, as behind a provider's translation, the private ones.
pub fn page_addresses() -> Vec<IpAddr> {
    let mut found = assigned_addresses();
    if found.is_empty() {
        found = interface_addresses(|a| matches!(a, IpAddr::V4(v4) if v4.is_private()));
    }
    found.sort_by_key(IpAddr::is_ipv6);
    found
}

fn interface_addresses(wanted: fn(&IpAddr) -> bool) -> Vec<IpAddr> {
    let Ok(all) = nix::ifaddrs::getifaddrs() else {
        return Vec::new();
    };
    let mut found: Vec<IpAddr> = all
        .filter_map(|i| i.address)
        .filter_map(|a| {
            a.as_sockaddr_in()
                .map(|v4| IpAddr::V4(v4.ip()))
                .or_else(|| a.as_sockaddr_in6().map(|v6| IpAddr::V6(v6.ip())))
        })
        .filter(wanted)
        .collect();
    found.sort_unstable();
    found.dedup();
    found
}

/// The three names the panel answers on.
pub fn three_names(name: &str) -> [String; 3] {
    [
        name.to_owned(),
        format!("whm.{name}"),
        format!("mail.{name}"),
    ]
}

pub fn addresses_of(name: &str) -> Vec<IpAddr> {
    let mut found: Vec<IpAddr> = (name, 0)
        .to_socket_addrs()
        .map(|all| all.map(|a| a.ip()).collect())
        .unwrap_or_default();
    found.sort_unstable();
    found.dedup();
    found
}

/// A name for the panel: `panel.` before the server's domain, or the server's own name, whichever
/// already points here; else the server's own. A provider's name for the address counts only when
/// all three names point here, which such a name rarely does.
fn suggest_name(assigned: &[IpAddr], reached: Option<IpAddr>) -> Option<(String, &'static str)> {
    let here = |name: &str| {
        three_names(name).iter().all(|n| {
            addresses_of(n)
                .iter()
                .any(|a| assigned.contains(a) || Some(*a) == reached)
        })
    };
    let own = answer("hostname", &["-f"])
        .map(|n| n.to_ascii_lowercase())
        .filter(|n| is_panel_name(n) && !is_inside_only(n));
    let candidates = |name: &str| {
        let domain = match name.split_once('.') {
            Some((_, rest)) if rest.contains('.') => rest,
            _ => name,
        };
        [format!("panel.{domain}"), name.to_owned()]
    };
    if let Some(own) = &own {
        let [panel, same] = candidates(own);
        // A bare domain is the owner's website, so the panel gets a name beside it.
        let name = if here(&panel) || (!here(&same) && same.matches('.').count() == 1) {
            panel
        } else {
            same
        };
        return Some((name, "server"));
    }
    let reverse = assigned.first().or(reached.as_ref()).and_then(|a| {
        answer("getent", &["hosts", &a.to_string()])
            .and_then(|line| line.split_whitespace().nth(1).map(str::to_ascii_lowercase))
    })?;
    candidates(&reverse)
        .into_iter()
        .find(|n| is_panel_name(n) && here(n))
        .map(|n| (n, "reverse-dns"))
}

/// Names only a private network knows, as cloud servers have by default.
fn is_inside_only(name: &str) -> bool {
    [
        ".local",
        ".localdomain",
        ".internal",
        ".lan",
        ".home",
        ".invalid",
        ".localhost",
        ".test",
        ".example",
        ".arpa",
    ]
    .iter()
    .any(|suffix| name.ends_with(suffix))
}

fn answer(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !text.is_empty()).then_some(text)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn facts() -> Facts {
        Facts {
            release: "0.1.260".to_owned(),
            system: "Ubuntu 26.04 LTS".to_owned(),
            supported: true,
            php_versions: vec!["8.5".to_owned()],
            php_default: "8.5".to_owned(),
            modsecurity: true,
            panel: None,
            processors: 4,
            memory_bytes: 8 * GIB,
            disk_free_bytes: 100 * GIB,
            home: Home {
                kind: "ext4".to_owned(),
                quota: false,
            },
            missing_controllers: Vec::new(),
            ports: Vec::new(),
            assigned: vec![
                "2001:db8::10".parse().unwrap(),
                "203.0.113.10".parse().unwrap(),
            ],
            reached: Some("203.0.113.10".parse().unwrap()),
            hostname: Some(("panel.example.com".to_owned(), "server")),
        }
    }

    fn reason(survey: &Survey, id: &str) -> (State, &'static str) {
        let found = survey.checks.iter().find(|c| c.id == id).unwrap();
        (found.state, found.reason)
    }

    #[test]
    fn a_good_server_gets_every_field_filled_but_the_terms() {
        let survey = judge(facts());
        assert!(!survey.refuses());
        let chosen = &survey.suggested;
        assert_eq!(
            chosen.addresses[0], "203.0.113.10",
            "the address the page was opened at leads"
        );
        assert_eq!(chosen.email, "admin@example.com");
        assert!(chosen.mail && chosen.mariadb && chosen.ftp && !chosen.accept_terms);
        let accepted = Choices {
            accept_terms: true,
            addresses: vec!["203.0.113.10".to_owned()],
            ..chosen.clone()
        };
        accepted.arguments(&survey.offer()).unwrap();
    }

    #[test]
    fn a_small_server_starts_with_less() {
        let survey = judge(Facts {
            memory_bytes: 960 * MIB,
            ..facts()
        });
        assert_eq!(reason(&survey, "memory"), (State::Warn, "small"));
        assert!(!survey.suggested.mail && survey.suggested.mariadb);
        assert!(!survey.refuses());
    }

    #[test]
    fn what_stops_an_install_is_named() {
        let port = |port, program: &str| PortUse {
            port,
            program: program.to_owned(),
        };
        type Change = (&'static str, &'static str, fn(&mut Facts));
        let changes: [Change; 9] = [
            ("system", "unsupported", |f| f.supported = false),
            ("panel", "other", |f| {
                f.panel = Some(("Plesk".to_owned(), false))
            }),
            ("panel", "xpanel", |f| {
                f.panel = Some(("0.1.250".to_owned(), true))
            }),
            ("memory", "tooSmall", |f| f.memory_bytes = 512 * MIB),
            ("disk", "full", |f| f.disk_free_bytes = GIB),
            ("home", "unsupported", |f| f.home.kind = "btrfs".to_owned()),
            ("cgroups", "missing", |f| f.missing_controllers = vec!["io"]),
            ("address", "translated", |f| f.assigned.clear()),
            ("address", "none", |f| {
                f.assigned.clear();
                f.reached = None;
            }),
        ];
        for (id, why, change) in changes {
            let mut bad = facts();
            change(&mut bad);
            let survey = judge(bad);
            assert_eq!(reason(&survey, id), (State::Bad, why));
            assert!(survey.refuses());
        }
        let taken = judge(Facts {
            ports: vec![port(80, "caddy"), port(53, "systemd-resolve")],
            ..facts()
        });
        assert_eq!(reason(&taken, "ports"), (State::Bad, "taken"));
        let known = judge(Facts {
            ports: vec![port(80, "nginx")],
            ..facts()
        });
        assert_eq!(reason(&known, "ports"), (State::Warn, "known"));
    }

    #[test]
    fn xfs_needs_its_mount_option_before_accounts_can_be_limited() {
        let home = |quota| Home {
            kind: "xfs".to_owned(),
            quota,
        };
        let bare = judge(Facts {
            home: home(false),
            ..facts()
        });
        assert_eq!(reason(&bare, "home"), (State::Warn, "unmounted"));
        let mounted = judge(Facts {
            home: home(true),
            ..facts()
        });
        assert_eq!(reason(&mounted, "home"), (State::Ok, "ready"));
    }

    #[test]
    fn the_system_files_are_read_as_the_kernel_writes_them() {
        assert_eq!(
            memory_total("MemTotal:        3038992 kB\nMemFree: 1 kB\n"),
            3_038_992 * 1024
        );
        let mounts =
            "/dev/sda1 / ext4 rw 0 0\n/dev/sdb /home xfs rw 0 0\ntmpfs /homer tmpfs rw 0 0\n";
        let home = filesystem_of(mounts, "/home");
        assert_eq!((home.kind.as_str(), home.quota), ("xfs", false));
        assert!(
            filesystem_of(
                "/dev/sdb /home xfs rw,relatime,usrquota,noquota 0 0\n",
                "/home"
            )
            .quota
        );
        assert_eq!(
            filesystem_of("/dev/sda1 / ext4 rw 0 0\n", "/home").kind,
            "ext4"
        );
        assert_eq!(
            missing_controllers("cpuset cpu io memory hugetlb pids rdma\n"),
            Vec::<&str>::new()
        );
        assert_eq!(missing_controllers("cpu pids"), ["memory", "io"]);
    }

    #[test]
    fn private_and_special_addresses_are_not_public() {
        for inside in [
            "10.0.0.4",
            "172.16.0.4",
            "192.168.1.2",
            "127.0.0.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "fe80::1",
            "fd00::1",
            "::1",
        ] {
            assert!(!is_public(&inside.parse().unwrap()), "{inside}");
        }
        for public in ["203.0.113.10", "2001:db8::10"] {
            assert!(is_public(&public.parse().unwrap()), "{public}");
        }
    }
}
