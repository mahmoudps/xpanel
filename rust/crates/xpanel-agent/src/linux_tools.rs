//! Linux system tools: the server time zone, the swap file, names in `/etc/hosts` and RAM disks.
//! The saved file keeps what the panel set; every view reads the host, so a change made outside
//! the panel shows as it is.

use std::collections::BTreeMap;
use std::fs;
use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;

use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, i18n::StoredMessage};
use xpanel_os::validate::normalize_hostname;

use crate::error::xpanel_err;
use crate::host_call::{self as call, HostCall, argv, invalid, new_id, refused, run, save, saved};
use crate::host_jobs::{JobPlan, JobStep};
use crate::ports::now_iso_millis_utc;
use crate::routes::AgentAppState;

const FILE: &str = "linux-tools.json";
const ZONEINFO: &str = "/usr/share/zoneinfo";
const SWAP_FILE: &str = "/var/swapfile";
const SWAP_UNIT: &str = "var-swapfile.swap";
const SWAP_UNIT_PATH: &str = "/etc/systemd/system/var-swapfile.swap";
const SWAP_UNIT_LINK: &str = "/etc/systemd/system/swap.target.wants/var-swapfile.swap";
const SWAP_MIN_MB: u64 = 256;
const SWAP_MAX_MB: u64 = 32_768;
/// The swap file never takes the last free gigabyte of its filesystem.
const DISK_RESERVE_MB: u64 = 1024;
const HOSTS_PATH: &str = "/etc/hosts";
const HOSTS_BEGIN: &str = "# BEGIN xPanel hosts";
const HOSTS_END: &str = "# END xPanel hosts";
const HOSTS_MAX: usize = 200;
const RAM_ROOT: &str = "/mnt/ram-";
const RAM_DISKS_MAX: usize = 8;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct LinuxTools {
    timezone: Option<String>,
    swap_mb: Option<u64>,
    hosts: Vec<HostName>,
    ram_disks: Vec<RamDisk>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct HostName {
    id: String,
    ip: String,
    domain: String,
    remark: String,
    enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RamDisk {
    id: String,
    name: String,
    size_mb: u64,
}

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    Router::new()
        .route(
            "/host/timezone",
            call::get(timezone_view).merge(call::put(timezone_set)),
        )
        .route(
            "/host/swap",
            call::get(swap_view).merge(call::put(swap_set)),
        )
        .route(
            "/host/hosts-file",
            call::get(hosts_view).merge(call::post(hosts_add)),
        )
        .route(
            "/host/hosts-file/{id}",
            call::put(hosts_edit).merge(call::delete(hosts_remove)),
        )
        .route(
            "/host/ram-disks",
            call::get(ram_view).merge(call::post(ram_add)),
        )
        .route(
            "/host/ram-disks/{id}",
            call::post(ram_mount).merge(call::delete(ram_remove)),
        )
}

fn load(op: &HostCall) -> Result<LinuxTools> {
    Ok(saved(&op.state, FILE)?.unwrap_or_default())
}

// Time zone

async fn read_timezone(op: &HostCall) -> Result<String> {
    let ask = [
        "/usr/bin/timedatectl",
        "show",
        "--property=Timezone",
        "--value",
    ];
    let zone = run(
        &op.state,
        argv(ask),
        "the server time zone could not be read",
    )
    .await?;
    Ok(zone.trim().to_owned())
}

/// The zones of `tzdata`'s own list, with UTC first.
fn zones() -> Vec<String> {
    let mut names: Vec<String> = ["tzdata.zi", "zone1970.tab"]
        .iter()
        .find_map(|file| fs::read_to_string(Path::new(ZONEINFO).join(file)).ok())
        .map(|text| parse_zones(&text))
        .unwrap_or_default();
    names.sort();
    names.dedup();
    names.retain(|zone| zone != "UTC" && Path::new(ZONEINFO).join(zone).is_file());
    names.insert(0, "UTC".to_owned());
    names
}

/// `Z <name> …` and `L <target> <name>` of `tzdata.zi`, or the third column of `zone1970.tab`.
fn parse_zones(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            match words.next()? {
                "Z" => words.next(),
                "L" => words.nth(1),
                code if code.starts_with(|c: char| c.is_ascii_uppercase())
                    && line.contains('\t') =>
                {
                    words.nth(1)
                }
                _ => None,
            }
        })
        .filter(|zone| zone.contains('/') && !zone.starts_with("Etc/"))
        .map(str::to_owned)
        .collect()
}

/// The zone the server uses as the list names it, and the list with that zone in it: `Etc/UTC` is
/// listed as UTC, and a zone the list leaves out is still the one in use.
fn current_zone(read: &str, mut zones: Vec<String>) -> (String, Vec<String>) {
    let zone = match read {
        "Etc/UTC" | "Etc/UCT" | "Etc/Universal" | "Etc/Zulu" => "UTC",
        other => other,
    };
    if !zone.is_empty() && !zones.iter().any(|known| known == zone) {
        zones.push(zone.to_owned());
    }
    (zone.to_owned(), zones)
}

async fn timezone_view(op: HostCall) -> Result<Value> {
    let (timezone, zones) = current_zone(&read_timezone(&op).await?, zones());
    Ok(json!({
        "timezone": timezone,
        "zones": zones,
        "observedAt": now_iso_millis_utc(),
    }))
}

async fn timezone_set(op: HostCall) -> Result<Value> {
    let zone = op.body["timezone"].as_str().unwrap_or("");
    if !zones().iter().any(|known| known == zone) {
        return Err(invalid(
            "timezone_unknown",
            "choose a time zone from the list",
        ));
    }
    let set = ["/usr/bin/timedatectl", "set-timezone", zone];
    run(
        &op.state,
        argv(set),
        "the server time zone could not be changed",
    )
    .await?;
    if read_timezone(&op).await? != zone {
        return Err(xpanel_err(
            ErrorCode::ServiceUnavailable,
            "the server time zone could not be changed",
        ));
    }
    let mut tools = load(&op)?;
    tools.timezone = Some(zone.to_owned());
    save(&op.state, FILE, &tools)?;
    timezone_view(op).await
}

// Swap

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct SwapArea {
    path: String,
    kind: String,
    size_mb: u64,
    used_mb: u64,
    managed: bool,
}

fn parse_swaps(text: &str) -> Vec<SwapArea> {
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let row: Vec<&str> = line.split_whitespace().collect();
            Some(SwapArea {
                path: (*row.first()?).to_owned(),
                kind: (*row.get(1)?).to_owned(),
                size_mb: row.get(2)?.parse::<u64>().ok()?.div_ceil(1024),
                used_mb: row.get(3)?.parse::<u64>().ok()?.div_ceil(1024),
                managed: row[0] == SWAP_FILE,
            })
        })
        .collect()
}

fn read_swaps() -> Result<Vec<SwapArea>> {
    fs::read_to_string("/proc/swaps")
        .map(|text| parse_swaps(&text))
        .map_err(|_| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                "the swap areas of the server could not be read",
            )
        })
}

fn free_mb(path: &str) -> Option<u64> {
    let stat = nix::sys::statvfs::statvfs(path).ok()?;
    Some(stat.blocks_available() as u64 * stat.fragment_size() as u64 / (1024 * 1024))
}

async fn swap_view(op: HostCall) -> Result<Value> {
    let areas = read_swaps()?;
    Ok(json!({
        "sizeMb": areas.iter().find(|a| a.managed).map_or(0, |a| a.size_mb),
        "savedMb": load(&op)?.swap_mb,
        "areas": areas,
        "file": SWAP_FILE,
        "minMb": SWAP_MIN_MB,
        "maxMb": SWAP_MAX_MB,
        "freeMb": free_mb("/var"),
        "observedAt": now_iso_millis_utc(),
    }))
}

/// Replaces the panel's swap file. Other swap areas stay as they are. Every step leaves the host
/// without a half-made area, and the unit brings the file back after a restart.
fn swap_steps(size_mb: u64, active: bool, exists: bool) -> Vec<JobStep> {
    let title = |text: &'static str| StoredMessage::new(text, json!({}));
    let mut steps = Vec::new();
    let mut add = |id: &str, text: &'static str, command: Vec<String>, secs: u64| {
        steps.push(JobStep::new(id, title(text), command, secs));
    };
    if active {
        // Moving swapped pages back to memory can take minutes.
        add(
            "off",
            "Stop using the current swap file",
            argv(["/usr/sbin/swapoff", SWAP_FILE]),
            600,
        );
    }
    if exists {
        let remove = argv(["/usr/bin/rm", "--force", "--", SWAP_FILE]);
        add("remove", "Remove the current swap file", remove, 60);
    }
    if size_mb == 0 {
        // `systemctl disable` fails when the unit is already gone; `rm --force` does not.
        let unit = [
            "/usr/bin/rm",
            "--force",
            "--",
            SWAP_UNIT_LINK,
            SWAP_UNIT_PATH,
        ];
        add(
            "disable",
            "Stop using the swap file at start",
            argv(unit),
            30,
        );
    } else {
        // `dd` and not `fallocate`: XFS, the EL default, refuses swap on preallocated extents.
        let (from, to) = ("if=/dev/zero".to_owned(), format!("of={SWAP_FILE}"));
        let count = format!("count={size_mb}");
        let write = [
            "/usr/bin/dd",
            &from,
            &to,
            "bs=1M",
            &count,
            "conv=fsync",
            "status=none",
        ];
        add("write", "Write the swap file", argv(write), 1800);
        add(
            "mode",
            "Keep the swap file private",
            argv(["/usr/bin/chmod", "600", SWAP_FILE]),
            30,
        );
        add(
            "format",
            "Prepare the swap file",
            argv(["/usr/sbin/mkswap", SWAP_FILE]),
            120,
        );
        if Path::new("/usr/sbin/restorecon").exists() {
            // `swapfile_t` on EL; mkswap sets it too, except on older releases.
            let label = argv(["/usr/bin/chcon", "-t", "swapfile_t", "--", SWAP_FILE]);
            steps.push(
                JobStep::new("label", title("Label the swap file"), label, 30)
                    .with_ok_codes(&[0, 1]),
            );
        }
        let on = argv(["/usr/sbin/swapon", SWAP_FILE]);
        steps.push(JobStep::new(
            "on",
            title("Start using the swap file"),
            on,
            60,
        ));
    }
    let reload = argv(["/usr/bin/systemctl", "daemon-reload"]);
    steps.push(JobStep::new(
        "reload",
        title("Reload the system manager"),
        reload,
        60,
    ));
    if size_mb > 0 {
        let enable = argv(["/usr/bin/systemctl", "enable", SWAP_UNIT]);
        let text = "Use the swap file at every start";
        steps.push(JobStep::new("enable", title(text), enable, 60));
    }
    steps
}

async fn swap_set(op: HostCall) -> Result<Value> {
    let size_mb = op.body["sizeMb"]
        .as_u64()
        .filter(|mb| *mb == 0 || (SWAP_MIN_MB..=SWAP_MAX_MB).contains(mb))
        .ok_or_else(|| {
            invalid(
                "swap_size",
                "the swap file is 0 to remove it, or from 256 to 32768 MB",
            )
        })?;
    let current = read_swaps()?.into_iter().find(|a| a.managed);
    let exists = Path::new(SWAP_FILE).exists();
    if exists && current.is_none() && load(&op)?.swap_mb.is_none() {
        return Err(refused(
            ErrorCode::Conflict,
            "swap_file_foreign",
            "/var/swapfile exists and was not made by the panel; move it first",
        ));
    }
    let held = if exists {
        fs::metadata(SWAP_FILE).map_or(0, |m| m.len() / (1024 * 1024))
    } else {
        0
    };
    if size_mb > 0 && free_mb("/var").is_none_or(|free| free + held < size_mb + DISK_RESERVE_MB) {
        return Err(refused(
            ErrorCode::PreconditionFailed,
            "swap_disk_space",
            "there is not enough free disk space for this swap file",
        ));
    }
    if size_mb > 0 {
        let unit = format!(
            "# Managed by xPanel: swap file\n[Unit]\nDescription=xPanel swap file\n\n[Swap]\nWhat={SWAP_FILE}\n\n[Install]\nWantedBy=swap.target\n"
        );
        crate::state_store::atomic_write_bytes(Path::new(SWAP_UNIT_PATH), unit.as_bytes(), 0o644)?;
    }
    let mut tools = load(&op)?;
    tools.swap_mb = Some(size_mb);
    save(&op.state, FILE, &tools)?;
    let plan = JobPlan {
        kind: "server.swap".to_owned(),
        summary: StoredMessage::new(
            "{size, plural, =0 {Remove the swap file} other {Set the swap file to # MB}}",
            json!({ "size": size_mb }),
        ),
        account_id: None,
        detail: json!({ "sizeMb": size_mb }),
        steps: swap_steps(size_mb, current.is_some(), exists),
        on_failure: vec![],
        verify: Some(Box::new(move || {
            Box::pin(async move {
                let held = read_swaps()
                    .map_err(|e| e.message)?
                    .iter()
                    .find(|a| a.managed)
                    .map_or(0, |a| a.size_mb);
                // The area is one page smaller than its file.
                if held.abs_diff(size_mb) <= 1 {
                    Ok(json!({ "sizeMb": held }))
                } else {
                    Err("the server does not use the requested swap file".to_owned())
                }
            })
        })),
    };
    let job = op.state.jobs.submit(plan, &op.caller.actor).await?;
    Ok(json!({ "job": job }))
}

// Names in /etc/hosts

/// What the administrator wrote stays as it is; only the marked block is the panel's.
fn with_hosts_block(text: &str, hosts: &[HostName]) -> String {
    let mut kept = Vec::new();
    let mut inside = false;
    // Without its end mark the block would reach to the last line of the file.
    let closed = text
        .split_once(HOSTS_BEGIN)
        .is_some_and(|(_, rest)| rest.contains(HOSTS_END));
    for line in text.lines() {
        match line.trim() {
            HOSTS_BEGIN => inside = closed,
            HOSTS_END => inside = false,
            _ if !inside => kept.push(line),
            _ => {}
        }
    }
    while kept.last().is_some_and(|line| line.trim().is_empty()) {
        kept.pop();
    }
    let mut out = kept.join("\n");
    out.push('\n');
    let rows = hosts_rows(hosts);
    if !rows.is_empty() {
        out.push_str(&format!(
            "\n{HOSTS_BEGIN}\n{}\n{HOSTS_END}\n",
            rows.join("\n")
        ));
    }
    out
}

fn hosts_rows(hosts: &[HostName]) -> Vec<String> {
    hosts
        .iter()
        .filter(|h| h.enabled)
        .map(|h| format!("{} {}", h.ip, h.domain))
        .collect()
}

/// The lines the marked block holds now.
fn panel_rows(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .skip_while(|line| *line != HOSTS_BEGIN)
        .skip(1)
        .take_while(|line| *line != HOSTS_END)
        .map(str::to_owned)
        .collect()
}

/// Every other line of the file, for the reader.
fn foreign_hosts(text: &str) -> Vec<String> {
    with_hosts_block(text, &[])
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_owned)
        .collect()
}

fn read_hosts_file() -> Result<String> {
    fs::read_to_string(HOSTS_PATH).map_err(|_| {
        xpanel_err(
            ErrorCode::ServiceUnavailable,
            "the hosts file of the server could not be read",
        )
    })
}

async fn hosts_view(op: HostCall) -> Result<Value> {
    let (tools, text) = (load(&op)?, read_hosts_file()?);
    let applied = panel_rows(&text) == hosts_rows(&tools.hosts);
    Ok(json!({
        "rows": tools.hosts,
        "application": if applied { "applied" } else { "drift" },
        "other": foreign_hosts(&text),
        "observedAt": now_iso_millis_utc(),
    }))
}

fn parse_host(body: &Value, id: String) -> Result<HostName> {
    let ip: IpAddr = body["ip"]
        .as_str()
        .and_then(|raw| raw.trim().parse().ok())
        .ok_or_else(|| invalid("hosts_ip", "an IPv4 or IPv6 address is required"))?;
    let domain = body["domain"]
        .as_str()
        .and_then(|raw| normalize_hostname(raw.trim(), "domain").ok())
        .filter(|name| name != "localhost")
        .ok_or_else(|| invalid("hosts_domain", "a domain name is required"))?;
    Ok(HostName {
        id,
        ip: ip.to_string(),
        domain,
        remark: call::plain_text(body, "remark", 200)?,
        enabled: body["enabled"] != json!(false),
    })
}

/// Saves the list and applies it: the server's configuration writes the block into the file.
async fn change_hosts(
    op: &HostCall,
    change: impl FnOnce(&mut Vec<HostName>) -> Result<()>,
) -> Result<()> {
    let previous = load(op)?;
    let mut tools = previous.clone();
    change(&mut tools.hosts)?;
    let mut seen = std::collections::BTreeSet::new();
    if !tools
        .hosts
        .iter()
        .filter(|h| h.enabled)
        .all(|h| seen.insert((h.domain.clone(), h.ip.contains(':'))))
    {
        return Err(refused(
            ErrorCode::Conflict,
            "hosts_duplicate",
            "this domain already has an address in the list",
        ));
    }
    op.save_and_apply(FILE, &previous, &tools).await
}

/// A hosts file with the saved list in the panel's block. The same text goes into the template
/// cloud-init writes the file from at every boot, where it manages the file.
pub(crate) fn with_saved_hosts(state_root: Option<&Path>, text: &str) -> Result<String> {
    let path = xpanel_state::paths::server_file(FILE);
    let tools: LinuxTools = match state_root {
        Some(root) => crate::state_store::read_json_if_exists(&root.join(path))?,
        None => None,
    }
    .unwrap_or_default();
    Ok(with_hosts_block(text, &tools.hosts))
}

fn unknown() -> xpanel_core::XpanelError {
    refused(
        ErrorCode::NotFound,
        "entry_unknown",
        "this entry no longer exists",
    )
}

async fn hosts_add(op: HostCall) -> Result<Value> {
    let entry = parse_host(&op.body, new_id())?;
    let id = entry.id.clone();
    change_hosts(&op, |hosts| {
        if hosts.len() >= HOSTS_MAX {
            return Err(refused(
                ErrorCode::Conflict,
                "list_full",
                "the list is full",
            ));
        }
        hosts.push(entry);
        Ok(())
    })
    .await?;
    Ok(json!({ "id": id }))
}

async fn hosts_edit(op: HostCall) -> Result<Value> {
    let entry = parse_host(&op.body, op.param("id").to_owned())?;
    change_hosts(&op, |hosts| {
        let row = hosts
            .iter_mut()
            .find(|h| h.id == entry.id)
            .ok_or_else(unknown)?;
        *row = entry;
        Ok(())
    })
    .await?;
    Ok(json!({ "id": op.param("id") }))
}

async fn hosts_remove(op: HostCall) -> Result<Value> {
    let id = op.param("id").to_owned();
    change_hosts(&op, |hosts| {
        let before = hosts.len();
        hosts.retain(|h| h.id != id);
        if hosts.len() == before {
            Err(unknown())
        } else {
            Ok(())
        }
    })
    .await?;
    Ok(json!({ "id": id }))
}

// RAM disks

/// Mounted RAM disks of the panel with their used bytes, from `/proc/self/mounts`.
fn parse_ram_mounts(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split(' ');
            let (_, path, kind) = (words.next()?, words.next()?, words.next()?);
            (kind == "tmpfs" && path.starts_with(RAM_ROOT))
                .then(|| (path[RAM_ROOT.len()..].to_owned(), path.to_owned()))
        })
        .collect()
}

fn ram_mounts() -> Result<BTreeMap<String, String>> {
    fs::read_to_string("/proc/self/mounts")
        .map(|text| parse_ram_mounts(&text))
        .map_err(|_| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                "the mounted disks of the server could not be read",
            )
        })
}

fn memory_mb() -> Option<u64> {
    let text = fs::read_to_string("/proc/meminfo").ok()?;
    let line = text.lines().find(|l| l.starts_with("MemTotal:"))?;
    Some(line.split_whitespace().nth(1)?.parse::<u64>().ok()? / 1024)
}

async fn ram_view(op: HostCall) -> Result<Value> {
    let mounted = ram_mounts()?;
    let disks: Vec<Value> = load(&op)?
        .ram_disks
        .iter()
        .map(|disk| {
            let used = mounted
                .get(&disk.name)
                .and_then(|path| nix::sys::statvfs::statvfs(path.as_str()).ok())
                .map(|s| (s.blocks() - s.blocks_free()) * s.fragment_size());
            json!({
                "id": disk.id,
                "name": disk.name,
                "sizeMb": disk.size_mb,
                "path": format!("{RAM_ROOT}{}", disk.name),
                "mounted": mounted.contains_key(&disk.name),
                "usedBytes": used,
            })
        })
        .collect();
    Ok(json!({ "rows": disks, "memoryMb": memory_mb(), "observedAt": now_iso_millis_utc() }))
}

async fn mount(op: &HostCall, disk: &RamDisk) -> Result<()> {
    let path = format!("{RAM_ROOT}{}", disk.name);
    fs::create_dir_all(&path)
        .map_err(|e| xpanel_err(ErrorCode::ServiceUnavailable, e.to_string()))?;
    let options = format!("size={}m,mode=0755,nosuid,nodev", disk.size_mb);
    let mount = [
        "/usr/bin/mount",
        "-t",
        "tmpfs",
        "-o",
        &options,
        "tmpfs",
        &path,
    ];
    run(&op.state, argv(mount), "the RAM disk could not be mounted").await?;
    if !ram_mounts()?.contains_key(&disk.name) {
        return Err(xpanel_err(
            ErrorCode::ServiceUnavailable,
            "the RAM disk could not be mounted",
        ));
    }
    Ok(())
}

async fn ram_add(op: HostCall) -> Result<Value> {
    let name = op.body["name"].as_str().unwrap_or("").to_owned();
    let plain = name.len() <= 31
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    if !plain {
        return Err(invalid(
            "ram_disk_name",
            "a RAM disk name has up to 31 lower-case letters and digits and starts with a letter",
        ));
    }
    // Half of the memory for all RAM disks together leaves the server room to work.
    let mut tools = load(&op)?;
    let held: u64 = tools.ram_disks.iter().map(|d| d.size_mb).sum();
    let room = memory_mb().unwrap_or(0) / 2;
    let size_mb = op.body["sizeMb"]
        .as_u64()
        .filter(|mb| *mb >= 16 && held + mb <= room)
        .ok_or_else(|| {
            invalid(
                "ram_disk_size",
                "a RAM disk has at least 16 MB, and all of them together at most half of the memory",
            )
        })?;
    if tools.ram_disks.len() >= RAM_DISKS_MAX {
        return Err(refused(
            ErrorCode::Conflict,
            "list_full",
            "the list is full",
        ));
    }
    if Path::new(&format!("{RAM_ROOT}{name}")).exists() {
        return Err(refused(
            ErrorCode::Conflict,
            "ram_disk_exists",
            "this RAM disk name is already in use",
        ));
    }
    let disk = RamDisk {
        id: new_id(),
        name,
        size_mb,
    };
    mount(&op, &disk).await?;
    let id = disk.id.clone();
    tools.ram_disks.push(disk);
    save(&op.state, FILE, &tools)?;
    Ok(json!({ "id": id }))
}

/// A RAM disk is empty after a restart of the server, so it is mounted again only on request.
async fn ram_mount(op: HostCall) -> Result<Value> {
    let tools = load(&op)?;
    let id = op.param("id");
    let disk = tools
        .ram_disks
        .iter()
        .find(|d| d.id == id)
        .ok_or_else(unknown)?;
    if !ram_mounts()?.contains_key(&disk.name) {
        mount(&op, disk).await?;
    }
    Ok(json!({ "id": id }))
}

async fn ram_remove(op: HostCall) -> Result<Value> {
    if op
        .body
        .as_object()
        .is_some_and(|body| body.keys().any(|k| k != "expectedRevision"))
    {
        return Err(invalid(
            "field_unknown",
            "a RAM disk removal takes no field but expectedRevision",
        ));
    }
    let mut tools = load(&op)?;
    let id = op.param("id").to_owned();
    let disk = tools
        .ram_disks
        .iter()
        .find(|d| d.id == id)
        .ok_or_else(unknown)?;
    let path = format!("{RAM_ROOT}{}", disk.name);
    if ram_mounts()?.contains_key(&disk.name) {
        let unmount = ["/usr/bin/umount", &path];
        run(
            &op.state,
            argv(unmount),
            "the RAM disk is in use and was not removed",
        )
        .await?;
    }
    // Only an empty mount point goes; a file written below it while unmounted stays.
    let _ = fs::remove_dir(&path);
    tools.ram_disks.retain(|d| d.id != id);
    save(&op.state, FILE, &tools)?;
    Ok(json!({ "id": id }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(ip: &str, domain: &str, enabled: bool) -> HostName {
        HostName {
            id: new_id(),
            ip: ip.to_owned(),
            domain: domain.to_owned(),
            remark: String::new(),
            enabled,
        }
    }

    #[test]
    fn the_saved_list_reaches_the_text_the_configuration_writes() {
        let root = std::env::temp_dir().join(format!("xpanel-hosts-{}", new_id()));
        let file = root.join(xpanel_state::paths::server_file(FILE));
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let tools = LinuxTools {
            hosts: vec![name("192.0.2.1", "a.test", true)],
            ..Default::default()
        };
        fs::write(&file, serde_json::to_vec(&tools).unwrap()).unwrap();
        assert_eq!(
            with_saved_hosts(Some(&root), "127.0.0.1 localhost\n").unwrap(),
            format!("127.0.0.1 localhost\n\n{HOSTS_BEGIN}\n192.0.2.1 a.test\n{HOSTS_END}\n")
        );
        fs::remove_dir_all(&root).unwrap();
        // Without a saved list the text has no block.
        assert_eq!(
            with_saved_hosts(None, "127.0.0.1 localhost\n").unwrap(),
            "127.0.0.1 localhost\n"
        );
    }

    #[test]
    fn the_hosts_block_never_touches_the_lines_of_the_administrator() {
        let own = "127.0.0.1 localhost\n# mine\n10.0.0.1 db\n";
        let hosts = [
            name("192.0.2.1", "a.test", true),
            name("192.0.2.2", "b.test", false),
        ];
        let text = with_hosts_block(own, &hosts);
        assert!(text.starts_with(own));
        assert!(text.contains("192.0.2.1 a.test") && !text.contains("b.test"));
        assert_eq!(
            with_hosts_block(&text, &hosts),
            text,
            "a second write changes nothing"
        );
        assert_eq!(with_hosts_block(&text, &[]), own);
        assert_eq!(panel_rows(&text), hosts_rows(&hosts));
        assert!(panel_rows(own).is_empty());
        let open = format!("{HOSTS_BEGIN}\n192.0.2.1 a.test\n{own}");
        assert!(with_hosts_block(&open, &[]).ends_with(own));
        assert_eq!(foreign_hosts(&text), ["127.0.0.1 localhost", "10.0.0.1 db"]);
        // The template cloud-init writes the file from is text like any other: it takes the block.
        let template = "## template:jinja\n127.0.0.1 {{fqdn}} {{hostname}}\n";
        let kept = with_hosts_block(template, &hosts);
        assert!(kept.starts_with(template), "{kept}");
        assert!(kept.contains("192.0.2.1"), "{kept}");
        assert_eq!(with_hosts_block(&kept, &hosts), kept);
    }

    #[test]
    fn swap_areas_and_ram_disks_are_read_from_the_kernel() {
        let swaps = "Filename Type Size Used Priority\n/dev/sda2 partition 2097148 1024 -2\n/var/swapfile file 1048572 0 -3\n";
        let areas = parse_swaps(swaps);
        assert_eq!(
            (areas[0].size_mb, areas[0].used_mb, areas[0].managed),
            (2048, 1, false)
        );
        assert_eq!((areas[1].size_mb, areas[1].managed), (1024, true));
        let mounts = "tmpfs /mnt/ram-cache tmpfs rw 0 0\n/dev/sda1 /mnt/ram-x ext4 rw 0 0\ntmpfs /run tmpfs rw 0 0\n";
        assert_eq!(
            parse_ram_mounts(mounts).into_keys().collect::<Vec<_>>(),
            ["cache"]
        );
    }

    #[test]
    fn a_swap_change_stops_the_old_file_before_it_writes_the_next() {
        let ids = |size, active, exists| {
            swap_steps(size, active, exists)
                .iter()
                .map(|s| s.id.clone())
                .filter(|id| id != "label")
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ids(1024, true, true),
            [
                "off", "remove", "write", "mode", "format", "on", "reload", "enable"
            ]
        );
        assert_eq!(ids(0, true, true), ["off", "remove", "disable", "reload"]);
    }

    #[test]
    fn the_zone_in_use_is_always_in_the_list() {
        let listed = || vec!["UTC".to_owned(), "Asia/Gaza".to_owned()];
        assert_eq!(
            current_zone("Etc/UTC", listed()),
            ("UTC".to_owned(), listed())
        );
        let (zone, zones) = current_zone("Etc/GMT-3", listed());
        assert_eq!(zone, "Etc/GMT-3");
        assert!(zones.contains(&zone));
    }

    #[test]
    fn zones_come_from_both_forms_of_the_tzdata_list() {
        assert_eq!(
            parse_zones(
                "# version 2026a\nZ Asia/Gaza 2:17 - LMT\nL Europe/Berlin Arctic/Longyearbyen\nR x 1 2\n"
            ),
            ["Asia/Gaza", "Arctic/Longyearbyen"]
        );
        assert_eq!(
            parse_zones("PS\t+3130+03428\tAsia/Gaza\tGaza\n"),
            ["Asia/Gaza"]
        );
    }
}
