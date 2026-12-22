//! The host profile the server configuration wizard sizes from: CPU, memory, swap, the root and
//! home disks with their type, OS, kernel, virtualization, the services installed here, the kernel,
//! journal, OPcache and Redis values the wizard reviews, and the MariaDB values its drop-in manages.
//! Read-only: nothing here changes the host. A fact the host does not report is `null`, never a
//! guess, so the wizard shows it as unknown and leaves the setting alone.

use serde_json::{Value, json};
use xpanel_core::Result;

use crate::host_info::{parse_df, parse_meminfo};
use crate::ports::now_iso_millis_utc;
use crate::routes::AgentAppState;

/// Kernel values the wizard reviews, by the `/proc/sys` file that holds each.
const SYSCTLS: [(&str, &str); 3] = [
    ("vm.swappiness", "/proc/sys/vm/swappiness"),
    ("net.core.somaxconn", "/proc/sys/net/core/somaxconn"),
    ("fs.file-max", "/proc/sys/fs/file-max"),
];

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|p| (*p).to_owned()).collect()
}

/// The number of `processor` lines; zero means the file did not say.
pub fn parse_cores(cpuinfo: &str) -> Option<u64> {
    let n = cpuinfo
        .lines()
        .filter(|l| l.starts_with("processor"))
        .count() as u64;
    (n > 0).then_some(n)
}

fn meminfo_bytes(text: &str, key: &str) -> Option<u64> {
    text.lines()
        .find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))
        .and_then(|rest| rest.trim().strip_suffix("kB"))
        .and_then(|n| n.trim().parse::<u64>().ok())
        .and_then(|kb| kb.checked_mul(1024))
}

fn whole(text: &str) -> Option<u64> {
    let t = text.trim();
    (!t.is_empty() && t.len() <= 20 && t.bytes().all(|b| b.is_ascii_digit()))
        .then(|| t.parse().ok())
        .flatten()
}

/// The last `SystemMaxUse=` in the merged journald configuration, or `None` when none sets it
/// (journald then uses its built-in limit).
pub fn parse_journal_max_use(merged: &str) -> Option<String> {
    merged
        .lines()
        .filter_map(|l| l.trim().strip_prefix("SystemMaxUse="))
        .map(str::trim)
        .rfind(|v| !v.is_empty())
        .map(str::to_owned)
}

/// An OPcache value `php-fpm -i` prints as `name => local => master`.
pub fn parse_php_value(info: &str, name: &str) -> Option<u64> {
    let mut parts = info
        .lines()
        .map(|l| l.split(" => "))
        .find(|p| p.clone().next() == Some(name))?
        .skip(2);
    whole(parts.next()?)
}

/// The OPcache sizes new PHP-FPM masters start with; a running account uses them too, since its
/// unit restarts whenever the panel changes them.
async fn opcache(state: &AgentAppState) -> Value {
    let saved = crate::autossl::open_store(state)
        .get_server_settings()
        .ok()
        .flatten()
        .and_then(|s| s.settings.host_tuning)
        .unwrap_or_default();
    let observed = match observed_opcache(state).await {
        Some(v) => v,
        None => return Value::Null,
    };
    json!({
        "memoryMib": saved.opcache_memory_mib.or(observed.0),
        "files": saved.opcache_files.or(observed.1),
    })
}

async fn observed_opcache(state: &AgentAppState) -> Option<(Option<u64>, Option<u64>)> {
    let profile = xpanel_os::profile_for_supported_os(&state.os).ok()?;
    let version = crate::phpmyadmin::php_versions(&profile).pop()?;
    let binary = profile.php_fpm_binary(&version).ok()?;
    let info = state
        .executor
        .run_command(&[binary, "-i".into()])
        .await
        .ok()
        .filter(|r| r.ok)?
        .stdout;
    Some((
        parse_php_value(&info, "opcache.memory_consumption"),
        parse_php_value(&info, "opcache.max_accelerated_files"),
    ))
}

/// `1` from lsblk means a spinning disk, `0` a solid-state one.
pub fn parse_rotational(lsblk: &str) -> Option<bool> {
    match lsblk.lines().next().map(str::trim) {
        Some("1") => Some(true),
        Some("0") => Some(false),
        _ => None,
    }
}

fn first_version_line(out: &str) -> Option<String> {
    out.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|l| l.chars().take(120).collect())
}

async fn disk(state: &AgentAppState, mount: &str) -> Value {
    let df = state
        .executor
        .run_command(&argv(&["/usr/bin/df", "-B1", "-P", mount]))
        .await
        .ok()
        .filter(|r| r.ok)
        .and_then(|r| parse_df(&r.stdout).ok());
    let Some(df) = df else {
        return Value::Null;
    };
    let source = state
        .executor
        .run_command(&argv(&[
            "/usr/bin/findmnt",
            "-nro",
            "SOURCE",
            "--target",
            mount,
        ]))
        .await
        .ok()
        .filter(|r| r.ok)
        .map(|r| r.stdout.trim().to_owned())
        .filter(|s| s.starts_with("/dev/"));
    let rotational = match &source {
        Some(dev) => state
            .executor
            .run_command(&argv(&["/usr/bin/lsblk", "-ndo", "ROTA", dev]))
            .await
            .ok()
            .filter(|r| r.ok)
            .and_then(|r| parse_rotational(&r.stdout)),
        None => None,
    };
    json!({
        "mount": df.mount,
        "filesystem": df.filesystem,
        "totalBytes": df.total_bytes,
        "availableBytes": df.available_bytes,
        "type": match rotational { Some(true) => json!("hdd"), Some(false) => json!("ssd"), None => Value::Null },
    })
}

async fn version_of(state: &AgentAppState, candidates: &[&[&str]]) -> Option<String> {
    for cmd in candidates {
        if !std::path::Path::new(cmd[0]).exists() {
            continue;
        }
        if let Ok(res) = state.executor.run_command(&argv(cmd)).await {
            // nginx and Apache print their version on stderr.
            let text = if res.stdout.trim().is_empty() {
                res.stderr
            } else {
                res.stdout
            };
            if let Some(line) = first_version_line(&text) {
                return Some(line);
            }
        }
    }
    None
}

/// `GET /host/tuning/profile`.
pub async fn profile(state: &AgentAppState) -> Result<Value> {
    let ex = &state.executor;
    let uname = argv(&["/usr/bin/uname", "-r"]);
    let detect_virt = argv(&["/usr/bin/systemd-detect-virt"]);
    let journald = argv(&[
        "/usr/bin/systemd-analyze",
        "cat-config",
        "systemd/journald.conf",
    ]);
    let (cpuinfo, meminfo, os_release, kernel, virt, journal) = tokio::join!(
        ex.read_file("/proc/cpuinfo"),
        ex.read_file("/proc/meminfo"),
        ex.read_file(crate::executor::OS_RELEASE),
        ex.run_command(&uname),
        ex.run_command(&detect_virt),
        ex.run_command(&journald),
    );
    let meminfo = meminfo.ok().flatten();
    let memory = meminfo.as_deref().and_then(|m| parse_meminfo(m).ok());
    let swap_total = meminfo
        .as_deref()
        .and_then(|m| meminfo_bytes(m, "SwapTotal"));
    let os = os_release.ok().flatten().and_then(|t| {
        t.lines()
            .find_map(|l| l.strip_prefix("PRETTY_NAME="))
            .map(|v| v.trim_matches('"').to_owned())
    });
    let text_of = |r: Result<crate::executor::CommandResult>| {
        r.ok()
            .map(|r| r.stdout.trim().to_owned())
            .filter(|s| !s.is_empty() && s.len() <= 120)
    };
    // systemd-detect-virt exits 1 while printing `none` on bare metal.
    let virtualization = text_of(virt);
    let kernel = text_of(kernel);
    let journal = journal.ok().filter(|r| r.ok).map(|r| r.stdout);

    let mut sysctl = serde_json::Map::new();
    for (name, path) in SYSCTLS {
        let v = ex
            .read_file(path)
            .await
            .ok()
            .flatten()
            .and_then(|t| whole(&t));
        // Text, since `fs.file-max` is above 2^53 on a 64-bit kernel.
        sysctl.insert(name.to_owned(), json!(v.map(|v| v.to_string())));
    }

    let (root, home, services, db, opcache, redis, nginx_v, apache_v, redis_v) = tokio::join!(
        disk(state, "/"),
        disk(state, "/home"),
        crate::host_info::read_host_services(ex),
        crate::db_tuning::read(state),
        opcache(state),
        crate::db_redis::memory(state),
        version_of(state, &[&["/usr/sbin/nginx", "-v"]]),
        version_of(
            state,
            &[&["/usr/sbin/apache2", "-v"], &["/usr/sbin/httpd", "-v"]]
        ),
        version_of(state, &[&["/usr/bin/redis-server", "--version"]]),
    );
    let mut svc = serde_json::Map::new();
    if let Ok(rows) = services {
        for row in rows.iter().filter(|r| r.fpm.is_none()) {
            svc.insert(row.id.clone(), json!(row.state));
        }
    }
    let db = db.ok();
    let database = db.as_ref().map(|d| {
        json!({
            "state": d["state"],
            "version": d["version"],
            "variables": d["variables"],
            "dropIn": {
                "revision": d["dropIn"]["revision"],
                "content": d["dropIn"]["content"],
                "rollbackAvailable": d["dropIn"]["rollbackAvailable"],
            },
        })
    });
    let home_same = home["filesystem"] == root["filesystem"];
    Ok(json!({
        "observedAt": now_iso_millis_utc(),
        "cpu": { "cores": cpuinfo.ok().flatten().as_deref().and_then(parse_cores) },
        "memory": {
            "totalBytes": memory.as_ref().map(|m| m.total_bytes),
            "availableBytes": memory.as_ref().map(|m| m.available_bytes),
            "swapTotalBytes": swap_total,
        },
        "disks": {
            "root": root,
            "home": if home_same { Value::Null } else { home },
        },
        "os": { "name": os, "kernel": kernel, "virtualization": virtualization },
        "services": svc,
        "versions": { "nginx": nginx_v, "apache": apache_v, "redis": redis_v },
        "sysctl": sysctl,
        "journal": {
            "read": journal.is_some(),
            "systemMaxUse": journal.as_deref().and_then(parse_journal_max_use),
        },
        "opcache": opcache,
        "redis": redis,
        "database": database,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_text_is_read_only_when_it_says_something() {
        assert_eq!(
            parse_cores("processor\t: 0\nmodel name: x\nprocessor\t: 1\n"),
            Some(2)
        );
        assert_eq!(parse_cores("model name: x\n"), None);
        assert_eq!(
            meminfo_bytes("MemTotal: 2048 kB\nSwapTotal:    1024 kB\n", "SwapTotal"),
            Some(1024 * 1024)
        );
        assert_eq!(meminfo_bytes("MemTotal: 2048 kB\n", "SwapTotal"), None);
        assert_eq!(parse_rotational("0\n"), Some(false));
        assert_eq!(parse_rotational("1"), Some(true));
        assert_eq!(parse_rotational(""), None);
        assert_eq!(
            parse_journal_max_use(
                "# /etc/systemd/journald.conf\n[Journal]\n#SystemMaxUse=\nSystemMaxUse=2G\n# drop-in\nSystemMaxUse=500M\n"
            )
            .as_deref(),
            Some("500M")
        );
        assert_eq!(parse_journal_max_use("[Journal]\n#SystemMaxUse=\n"), None);
        let info = "opcache.max_accelerated_files => 10000 => 20000\nopcache.memory_consumption => 128 => 128\n";
        assert_eq!(
            parse_php_value(info, "opcache.max_accelerated_files"),
            Some(20_000)
        );
        assert_eq!(parse_php_value(info, "opcache.memory"), None);
        assert_eq!(whole("60\n"), Some(60));
        assert_eq!(whole("abc"), None);
    }
}
