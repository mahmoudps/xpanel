//! The measurements of the server as OpenMetrics 1.0 text, for Prometheus, Zabbix and whatever else
//! reads it. One read costs a few files of `/proc`, one question to systemd and the size of each
//! disk; what a reader wants per second, it works out from two reads.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;

use xpanel_core::AccountStatus;

use crate::host_info::{logical_cpus, parse_diskstats, parse_loadavg, parse_meminfo_kb};
use crate::routes::AgentAppState;

/// The file systems of disks. The others hold no data of the server, and a network one that does
/// not answer would hold the read up.
const DISK_TYPES: [&str; 8] = [
    "ext2", "ext3", "ext4", "xfs", "btrfs", "zfs", "vfat", "f2fs",
];
const SECTOR_BYTES: u64 = 512;
/// The fields of a `cpu` line of `/proc/stat`. The guest times after them are in the first two.
const CPU_MODES: [&str; 8] = [
    "user", "nice", "system", "idle", "iowait", "irq", "softirq", "steal",
];

#[derive(Default)]
struct Text(String);

impl Text {
    /// One family: `kind` is `gauge`, `counter` or `info`, and the name ends with its unit.
    /// `rows` are the labels and the value; a family without rows is left out.
    fn family<L: AsRef<str>>(
        &mut self,
        name: &str,
        kind: &str,
        unit: &str,
        help: &str,
        rows: impl IntoIterator<Item = (Vec<(&'static str, L)>, f64)>,
    ) {
        let suffix = match kind {
            "counter" => "_total",
            "info" => "_info",
            _ => "",
        };
        let mut rows = rows
            .into_iter()
            .filter(|(_, value)| value.is_finite())
            .peekable();
        if rows.peek().is_none() {
            return;
        }
        let out = &mut self.0;
        let _ = writeln!(out, "# TYPE {name} {kind}");
        if !unit.is_empty() {
            let _ = writeln!(out, "# UNIT {name} {unit}");
        }
        let _ = writeln!(out, "# HELP {name} {help}");
        for (labels, value) in rows {
            let _ = write!(out, "{name}{suffix}");
            for (i, (label, text)) in labels.iter().enumerate() {
                let open = if i == 0 { '{' } else { ',' };
                let _ = write!(out, "{open}{label}=\"{}\"", escaped(text.as_ref()));
            }
            let close = if labels.is_empty() { "" } else { "}" };
            let _ = writeln!(out, "{close} {value}");
        }
    }

    fn one(&mut self, name: &str, unit: &str, help: &str, value: Option<f64>) {
        let rows = value.map(|v| (Vec::<(&'static str, &str)>::new(), v));
        self.family(name, "gauge", unit, help, rows);
    }

    fn end(mut self) -> String {
        self.0.push_str("# EOF\n");
        self.0
    }
}

fn escaped(text: &str) -> String {
    text.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

/// The words `cpu` counts in `/proc/stat`, in seconds; `ticks` are in one second.
fn cpu_seconds(stat: &str, ticks: f64) -> Vec<(Vec<(&'static str, &'static str)>, f64)> {
    let Some(line) = stat.lines().find_map(|l| l.strip_prefix("cpu ")) else {
        return Vec::new();
    };
    CPU_MODES
        .into_iter()
        .zip(line.split_ascii_whitespace())
        .filter_map(|(mode, n)| Some((vec![("mode", mode)], n.parse::<f64>().ok()? / ticks)))
        .collect()
}

/// The received and sent bytes of each interface that leads out of the server.
fn network_bytes(net_dev: &str) -> Vec<(String, f64, f64)> {
    net_dev
        .lines()
        .filter_map(|line| {
            let (name, counts) = line.split_once(':')?;
            let counts: Vec<f64> = counts
                .split_ascii_whitespace()
                .map_while(|n| n.parse().ok())
                .collect();
            let name = name.trim();
            let inside = name == "lo"
                || ["veth", "br-", "docker", "podman"]
                    .iter()
                    .any(|p| name.starts_with(p));
            (!inside && counts.len() >= 9).then(|| (name.to_owned(), counts[0], counts[8]))
        })
        .collect()
}

/// The first place each disk is mounted at.
fn mounts(mountinfo: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    mountinfo
        .lines()
        .filter_map(|line| {
            let (left, right) = line.split_once(" - ")?;
            let mut left = left.split(' ').skip(2);
            let (device, _, place) = (left.next()?, left.next()?, left.next()?);
            let kind = right.split(' ').next()?;
            (DISK_TYPES.contains(&kind) && seen.insert(device.to_owned())).then(|| {
                // The kernel writes a space, a tab, a line end and a backslash as octal.
                place
                    .replace("\\040", " ")
                    .replace("\\011", "\t")
                    .replace("\\012", "\n")
                    .replace("\\134", "\\")
            })
        })
        .collect()
}

struct Disk {
    place: String,
    size: f64,
    available: f64,
    files: f64,
    files_free: f64,
}

fn disks() -> Vec<Disk> {
    let mountinfo = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    mounts(&mountinfo)
        .into_iter()
        .filter_map(|place| {
            let fs = nix::sys::statvfs::statvfs(place.as_str()).ok()?;
            let block = fs.fragment_size() as f64;
            Some(Disk {
                size: fs.blocks() as f64 * block,
                available: fs.blocks_available() as f64 * block,
                files: fs.files() as f64,
                files_free: fs.files_free() as f64,
                place,
            })
        })
        .collect()
}

/// What `/proc` and the disks say.
fn of_the_host(out: &mut Text) {
    let read = |path: &str| fs::read_to_string(path).unwrap_or_default();
    if let Ok(load) = parse_loadavg(&read("/proc/loadavg")) {
        let loads = [("1m", load.load1), ("5m", load.load5), ("15m", load.load15)];
        out.family(
            "xpanel_load_average",
            "gauge",
            "",
            "Processes that run or wait, on average.",
            loads.map(|(over, value)| (vec![("over", over)], value)),
        );
    }
    let cpus = logical_cpus(&read("/proc/cpuinfo")).map(|n| n as f64);
    out.one("xpanel_cpus", "", "Logical processors.", cpus);
    let stat = read("/proc/stat");
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64;
    out.family(
        "xpanel_cpu_seconds",
        "counter",
        "seconds",
        "Time of all processors by what they did.",
        cpu_seconds(&stat, ticks),
    );
    let started = stat
        .lines()
        .find_map(|l| l.strip_prefix("btime ")?.trim().parse().ok());
    out.one(
        "xpanel_boot_time_seconds",
        "seconds",
        "When the server started, in Unix time.",
        started,
    );
    let meminfo = read("/proc/meminfo");
    for (name, key, help) in [
        ("xpanel_memory_size_bytes", "MemTotal", "Memory."),
        (
            "xpanel_memory_available_bytes",
            "MemAvailable",
            "Memory that programs can still take.",
        ),
        ("xpanel_swap_size_bytes", "SwapTotal", "Swap space."),
        ("xpanel_swap_free_bytes", "SwapFree", "Swap space not used."),
    ] {
        let value = parse_meminfo_kb(&meminfo, key).map(|n| n as f64);
        out.one(name, "bytes", help, value);
    }
    let disks = disks();
    let mut of_disks = |name: &str, unit: &str, help: &str, value: fn(&Disk) -> f64| {
        let rows = disks
            .iter()
            .map(|d| (vec![("mountpoint", d.place.as_str())], value(d)));
        out.family(name, "gauge", unit, help, rows);
    };
    of_disks(
        "xpanel_filesystem_size_bytes",
        "bytes",
        "Size of the file system.",
        |d| d.size,
    );
    of_disks(
        "xpanel_filesystem_available_bytes",
        "bytes",
        "Space that is left for accounts.",
        |d| d.available,
    );
    of_disks(
        "xpanel_filesystem_files",
        "",
        "Files the file system can hold; 0 where it has no limit.",
        |d| d.files,
    );
    of_disks(
        "xpanel_filesystem_files_free",
        "",
        "Files it can still hold.",
        |d| d.files_free,
    );
    let diskstats = read("/proc/diskstats");
    let measured = parse_diskstats(&diskstats);
    let moved: Vec<(&str, [f64; 2])> = diskstats
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_ascii_whitespace().collect();
            let name = fields.get(2).filter(|name| measured.contains_key(**name))?;
            let bytes =
                |i: usize| Some((fields.get(i)?.parse::<u64>().ok()? * SECTOR_BYTES) as f64);
            Some((*name, [bytes(5)?, bytes(9)?]))
        })
        .collect();
    for (i, name, help) in [
        (0, "xpanel_disk_read_bytes", "Read from the disk."),
        (1, "xpanel_disk_written_bytes", "Written to the disk."),
    ] {
        let rows = moved
            .iter()
            .map(|(disk, bytes)| (vec![("device", *disk)], bytes[i]));
        out.family(name, "counter", "bytes", help, rows);
    }
    out.family(
        "xpanel_disk_busy_seconds",
        "counter",
        "seconds",
        "Time the disk had work.",
        measured
            .iter()
            .map(|(disk, d)| (vec![("device", disk)], d.busy_ms as f64 / 1000.0)),
    );
    let network = network_bytes(&read("/proc/net/dev"));
    for (name, help, sent) in [
        ("xpanel_network_received_bytes", "Received.", false),
        ("xpanel_network_sent_bytes", "Sent.", true),
    ] {
        let rows = network.iter().map(|(link, received, out)| {
            (
                vec![("interface", link)],
                if sent { *out } else { *received },
            )
        });
        out.family(name, "counter", "bytes", help, rows);
    }
}

pub(crate) async fn read(state: &AgentAppState) -> String {
    let mut out = Text::default();
    out.family(
        "xpanel_build",
        "info",
        "",
        "The release of xPanel that runs.",
        [(
            vec![("version", xpanel_os::panel_release::version().as_str())],
            1.0,
        )],
    );
    let host = tokio::task::spawn_blocking(|| {
        let mut out = Text::default();
        of_the_host(&mut out);
        out.0
    });
    let (host, services, restart) = tokio::join!(
        host,
        crate::host_info::read_services(&state.executor),
        crate::system_updates::reboot_required(&state.executor, state.os.family),
    );
    out.0.push_str(&host.unwrap_or_default());
    let rows = services.map(|s| s.rows).unwrap_or_default();
    // A service that is not installed or that nothing uses is no service that is down.
    let known = rows
        .iter()
        .filter(|r| matches!(r.state.as_str(), "active" | "inactive" | "failed"));
    out.family(
        "xpanel_service_up",
        "gauge",
        "",
        "Whether a service of the server runs.",
        known.map(|r| {
            let up = r.state == "active";
            (vec![("service", r.id.as_str())], f64::from(u8::from(up)))
        }),
    );
    out.one(
        "xpanel_restart_required",
        "",
        "Whether an installed update waits for a restart of the server.",
        restart.map(|needed| f64::from(u8::from(needed))),
    );
    if let Ok(snapshot) = state.store.live().read_snapshot() {
        let mut accounts = BTreeMap::from([("active", 0.0), ("suspended", 0.0)]);
        for account in &snapshot.accounts {
            let status = match account.account.status {
                AccountStatus::Active => "active",
                AccountStatus::Suspended => "suspended",
                _ => continue,
            };
            *accounts.entry(status).or_default() += 1.0;
        }
        out.family(
            "xpanel_accounts",
            "gauge",
            "",
            "Hosting accounts.",
            accounts.into_iter().map(|(s, n)| (vec![("status", s)], n)),
        );
        let sites = snapshot.domains.len() as f64;
        out.one("xpanel_websites", "", "Websites.", Some(sites));
    }
    out.end()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rules of the format that a reader refuses a whole answer for.
    fn assert_openmetrics(text: &str) {
        assert!(
            text.ends_with("\n# EOF\n") && !text.contains('\r'),
            "{text}"
        );
        let mut seen = BTreeSet::new();
        let (mut family, mut kind) = (String::new(), String::new());
        for line in text.lines().filter(|l| *l != "# EOF") {
            if let Some(rest) = line.strip_prefix("# TYPE ") {
                let (name, of) = rest.split_once(' ').unwrap();
                assert!(seen.insert(name.to_owned()), "{name} comes twice");
                assert!(
                    !name.ends_with("_total") && !name.ends_with("_info"),
                    "{name}"
                );
                (family, kind) = (name.to_owned(), of.to_owned());
            } else if let Some(rest) = line.strip_prefix("# UNIT ") {
                let (name, unit) = rest.split_once(' ').unwrap();
                assert!(
                    name == family && name.ends_with(&format!("_{unit}")),
                    "{line}"
                );
            } else if let Some(rest) = line.strip_prefix("# HELP ") {
                assert!(rest.starts_with(&format!("{family} ")), "{line}");
            } else {
                let suffix = match kind.as_str() {
                    "counter" => "_total",
                    "info" => "_info",
                    _ => "",
                };
                let (name, value) = line.rsplit_once(' ').unwrap();
                let name = name.split('{').next().unwrap();
                assert_eq!(name, format!("{family}{suffix}"));
                assert!(value.parse::<f64>().is_ok(), "{line}");
            }
        }
    }

    #[test]
    fn the_text_keeps_the_rules_of_the_format() {
        let mut out = Text::default();
        out.family(
            "xpanel_build",
            "info",
            "",
            "Release.",
            [(vec![("version", "a\"b\\c\nd")], 1.0)],
        );
        out.family(
            "xpanel_empty",
            "gauge",
            "",
            "Left out.",
            [(vec![("a", "b")], f64::NAN)],
        );
        of_the_host(&mut out);
        let text = out.end();
        assert_openmetrics(&text);
        assert!(
            text.contains(r#"xpanel_build_info{version="a\"b\\c\nd"} 1"#),
            "{text}"
        );
        assert!(!text.contains("xpanel_empty"));
        assert!(
            text.contains("xpanel_cpu_seconds_total{mode=\"idle\"}"),
            "{text}"
        );
    }

    #[test]
    fn counters_come_from_the_kernel_and_disks_count_once() {
        let cpu = cpu_seconds("cpu  200 0 100 5000 0 0 0 0 7 7\ncpu0 1 1\n", 100.0);
        assert_eq!(cpu.len(), 8);
        assert_eq!(cpu[0], (vec![("mode", "user")], 2.0));
        let net = "Inter-| Receive\n face |bytes\n    lo: 5 0 0 0 0 0 0 0 5 0\n  eth0: 1000 2 0 0 0 0 0 0 3000 4 0 0 0 0 0 0\n";
        assert_eq!(network_bytes(net), [("eth0".to_owned(), 1000.0, 3000.0)]);
        let info = "22 1 8:1 / / rw - ext4 /dev/sda1 rw\n23 22 8:1 /home /srv/x rw shared:1 - ext4 /dev/sda1 rw\n24 22 0:5 / /proc rw - proc proc rw\n25 22 8:2 / /mnt/a\\040b rw - xfs /dev/sda2 rw\n";
        assert_eq!(mounts(info), ["/", "/mnt/a b"]);
    }
}
