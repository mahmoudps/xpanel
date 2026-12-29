//! A root-only snapshot of Apache prefork/itk and the nginx edge.
//!
//! The HTTP status handler can also be selected by an account's distributed configuration.
//! Read the Apache scoreboard directly instead. No request URI or credential is sent to a listener.
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::net::IpAddr;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use xpanel_core::{Engine, OsFamily};
use xpanel_os::types::XpanelOsProfile;

use crate::dns_host::HostRun;
use crate::executor::HostAction;
use crate::ports::now_iso_millis_utc;

mod sysv;

pub(crate) const SCOREBOARD: &str = "/run/httpd-xpanel-status";

pub(crate) fn apache_include(profile: &XpanelOsProfile) -> String {
    format!("{}/000-xpanel-status.conf", profile.paths.apache_vhost_dir)
}

/// Takes the status and info modules out of the module files of an Enterprise Linux host: their
/// pages describe the whole server, and the panel reads the scoreboard itself. `None` where no
/// file loads one; on Debian and Ubuntu `a2dismod` does it.
pub(crate) fn unload_server_pages(profile: &XpanelOsProfile) -> Option<HostAction> {
    if profile.family != OsFamily::Rhel {
        return None;
    }
    let mut files: Vec<String> = std::fs::read_dir(&profile.paths.apache_modules_conf)
        .ok()?
        .flatten()
        .filter(|f| f.path().extension().is_some_and(|e| e == "conf"))
        .filter(|f| std::fs::read_to_string(f.path()).is_ok_and(|t| loads_server_pages(&t)))
        .map(|f| f.path().to_string_lossy().into_owned())
        .collect();
    if files.is_empty() {
        return None;
    }
    files.sort();
    let mut argv = ["/usr/bin/sed", "-i", "-E", UNLOAD_SERVER_PAGES]
        .map(str::to_owned)
        .to_vec();
    argv.append(&mut files);
    Some(HostAction::Exec {
        argv,
        run_as_user: None,
    })
}

/// Turns on the modules of [`DEBIAN_APACHE_MODULES`] a Debian or Ubuntu host lacks: one set up
/// before the list had them gets them with its next generation. `None` where none is missing.
///
/// [`DEBIAN_APACHE_MODULES`]: xpanel_os::profiles::DEBIAN_APACHE_MODULES
pub(crate) fn load_site_modules(profile: &XpanelOsProfile) -> Option<HostAction> {
    let enabled = std::path::Path::new(&profile.paths.apache_modules_conf);
    let a2enmod = profile.bin.a2enmod.clone()?;
    if !enabled.is_dir() {
        return None;
    }
    let missing: Vec<String> = xpanel_os::profiles::DEBIAN_APACHE_MODULES
        .iter()
        .filter(|m| !enabled.join(format!("{m}.load")).exists())
        .map(|m| (*m).to_owned())
        .collect();
    (!missing.is_empty()).then(|| HostAction::Exec {
        argv: [vec![a2enmod, "-q".to_owned()], missing].concat(),
        run_as_user: None,
    })
}

const UNLOAD_SERVER_PAGES: &str =
    r"s/^[[:space:]]*LoadModule[[:space:]]+(status|info)_module[[:space:]]/#&/I";

fn loads_server_pages(text: &str) -> bool {
    text.lines().any(|line| {
        let mut words = line.split_whitespace();
        words
            .next()
            .is_some_and(|w| w.eq_ignore_ascii_case("LoadModule"))
            && matches!(words.next(), Some("status_module" | "info_module"))
    })
}

pub(crate) async fn observe(run: &impl HostRun, engine: Option<Engine>, family: OsFamily) -> Value {
    let (apache, nginx) = tokio::join!(
        async {
            if engine == Some(Engine::Apache) {
                apache_status(run, family).await
            } else {
                None
            }
        },
        tokio::time::timeout(Duration::from_secs(2), nginx_status())
    );
    snapshot(engine, apache, nginx.ok().flatten())
}

fn snapshot(engine: Option<Engine>, apache: Option<Value>, nginx: Option<Value>) -> Value {
    let state = match (apache.is_some(), nginx.is_some()) {
        (false, false) => "unavailable",
        (false, true) if engine == Some(Engine::Openlitespeed) => "read",
        (true, true) => "read",
        _ => "partial",
    };
    json!({
        "state": state,
        "observedAt": now_iso_millis_utc(),
        "engine": engine,
        "apache": apache,
        "nginx": nginx,
    })
}

pub(crate) async fn nginx_status() -> Option<Value> {
    let mut socket = UnixStream::connect(xpanel_os::web::nginx_status_socket())
        .await
        .ok()?;
    if socket.peer_cred().ok()?.uid() != 0 {
        return None;
    }
    socket
        .write_all(b"GET /status HTTP/1.0\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .ok()?;
    let mut response = String::new();
    socket.take(4097).read_to_string(&mut response).await.ok()?;
    parse_nginx(&response)
}

fn parse_nginx(response: &str) -> Option<Value> {
    let (headers, body) = response.split_once("\r\n\r\n")?;
    let mut status = headers.lines().next()?.split_ascii_whitespace();
    if response.len() > 4096
        || !body.ends_with('\n')
        || !matches!(status.next()?, "HTTP/1.0" | "HTTP/1.1")
        || status.next()? != "200"
    {
        return None;
    }
    for line in headers.lines().skip(1) {
        let (key, value) = line.split_once(':')?;
        if key.eq_ignore_ascii_case("Content-Length")
            && value.trim().parse::<usize>().ok()? != body.len()
        {
            return None;
        }
    }
    let fields = body.split_ascii_whitespace().collect::<Vec<_>>();
    let [
        "Active",
        "connections:",
        active,
        "server",
        "accepts",
        "handled",
        "requests",
        accepted,
        handled,
        requests,
        "Reading:",
        reading,
        "Writing:",
        writing,
        "Waiting:",
        waiting,
    ] = fields.as_slice()
    else {
        return None;
    };
    let number = |v: &str| v.parse::<u64>().ok();
    Some(json!({
        "active": number(active)?, "accepted": number(accepted)?, "handled": number(handled)?,
        "requests": number(requests)?, "reading": number(reading)?, "writing": number(writing)?,
        "waiting": number(waiting)?,
    }))
}

// APR uses the same path hash in the POSIX name and the System V ftok project ID.
fn apr_hash() -> u32 {
    SCOREBOARD
        .bytes()
        .fold(0u32, |h, c| h.wrapping_mul(33).wrapping_add(u32::from(c)))
}

// APR's named POSIX shared memory backend gives ScoreBoardFile a slash-free name.
// See apr/shmem/unix/shm.c, make_shm_open_safe_name.
fn apr_object() -> String {
    let h = apr_hash();
    let (mut r, mut a) = (0u32, 63689u32);
    for c in SCOREBOARD.bytes().map(u32::from) {
        r = r.wrapping_mul(a).wrapping_add(c);
        a = a.wrapping_mul(378551);
    }
    format!("/dev/shm/ShM.{h:x}H{r:x}")
}

/// Apache's parent process and the program it runs.
async fn apache_parent(run: &impl HostRun, family: OsFamily) -> Option<(u32, &'static str)> {
    let (unit, binary) = match family {
        OsFamily::Debian => ("apache2.service", "/usr/sbin/apache2"),
        OsFamily::Rhel => ("httpd.service", "/usr/sbin/httpd"),
    };
    let main = run
        .run(
            [
                "/usr/bin/systemctl",
                "show",
                "--property=MainPID",
                "--value",
                "--",
                unit,
            ]
            .into_iter()
            .map(str::to_owned)
            .collect(),
        )
        .await;
    let pid = main.stdout.trim().parse::<u32>().ok()?;
    let runs = std::fs::read_link(format!("/proc/{pid}/exe")).ok()?;
    (main.ok && pid > 1 && runs == std::path::Path::new(binary)).then_some((pid, binary))
}

/// The configuration Apache serves with: its parent process, which a restart changes, and the
/// number a reload raises. With it, the processes of an earlier one that still end a request.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Serving {
    parent: u32,
    generation: u32,
    earlier: usize,
}

/// `None` where Apache does not run or its scoreboard cannot be read.
pub(crate) async fn serving(run: &impl HostRun, family: OsFamily) -> Option<Serving> {
    let (parent, _) = apache_parent(run, family).await?;
    let data = tokio::task::spawn_blocking(move || read_scoreboard(parent))
        .await
        .ok()??;
    let (generation, earlier) = generations(&data)?;
    Some(Serving {
        parent,
        generation,
        earlier,
    })
}

/// The time a reload that was asked for may take to begin.
const RELOAD_BEGINS: Duration = Duration::from_secs(10);
/// A process asks its PHP pool within moments of taking a request, and it takes none after the
/// reload began.
const REQUEST_PLACED: Duration = Duration::from_secs(3);
const LOOK_AGAIN: Duration = Duration::from_millis(100);

/// Waits until no request goes by the configuration Apache had before: what only that one names,
/// such as a PHP pool, can end then. `before` is what [`serving`] answered ahead of the reload.
pub(crate) async fn earlier_requests_end(
    run: &impl HostRun,
    family: OsFamily,
    before: Option<Serving>,
) {
    let Some(before) = before else {
        return tokio::time::sleep(REQUEST_PLACED).await;
    };
    let begun = tokio::time::Instant::now() + RELOAD_BEGINS;
    loop {
        let now = serving(run, family).await;
        let same = now
            .as_ref()
            .is_some_and(|now| (now.parent, now.generation) == (before.parent, before.generation));
        if !same || tokio::time::Instant::now() >= begun {
            break;
        }
        tokio::time::sleep(LOOK_AGAIN).await;
    }
    let placed = tokio::time::Instant::now() + REQUEST_PLACED;
    while tokio::time::Instant::now() < placed
        && serving(run, family).await.is_none_or(|now| now.earlier > 0)
    {
        tokio::time::sleep(LOOK_AGAIN).await;
    }
}

async fn apache_status(run: &impl HostRun, family: OsFamily) -> Option<Value> {
    let (pid, binary) = apache_parent(run, family).await?;
    let version = run.run(vec![binary.to_owned(), "-v".to_owned()]).await;
    let number = version
        .stdout
        .split_ascii_whitespace()
        .find_map(|s| s.strip_prefix("Apache/"))?;
    if !version.ok
        || number.len() <= 4
        || !number.starts_with("2.4.")
        || !number[4..].bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let (data, log) = tokio::task::spawn_blocking(move || {
        // The log first: a request that ends in between is still listed once.
        let log = format!("{}/access.log", xpanel_os::web::XP_APACHE_LOG_DIR);
        let log = File::open(log).and_then(log_tail).ok();
        (read_scoreboard(pid), log)
    })
    .await
    .ok()?;
    let now = u64::try_from(time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1000).ok()?;
    let mut view = parse_apache(&data?, now, number)?;
    view["ended"] = json!(log.map(|(at, tail)| ended_requests(at, &tail, now)));
    Some(view)
}

/// How long a finished request is answered. The log dates a request to the second.
const ENDED_US: i128 = 3_000_000 + 1_000_000;
const LOG_TAIL: u64 = 512 * 1024;
const LOG_TIME: &[time::format_description::BorrowedFormatItem<'_>] = time::macros::format_description!(
    "[day]/[month repr:short]/[year]:[hour]:[minute]:[second] [offset_hour sign:mandatory][offset_minute]"
);

/// The end of the access log of every site, and where in the file it begins.
fn log_tail(mut log: File) -> std::io::Result<(u64, Vec<u8>)> {
    let at = log.metadata()?.len().saturating_sub(LOG_TAIL);
    log.seek(SeekFrom::Start(at))?;
    let mut tail = Vec::new();
    log.take(LOG_TAIL).read_to_end(&mut tail)?;
    Ok((at, tail))
}

/// The requests that ended in the last seconds, the latest first. Most end within milliseconds, between
/// two samples of the scoreboard, and Apache keeps no more than 63 characters of a request there.
fn ended_requests(from: u64, tail: &[u8], now_us: u64) -> Vec<Value> {
    let mut requests = Vec::new();
    let whole = tail.iter().rposition(|b| *b == b'\n').unwrap_or(0);
    let mut at = from + whole as u64 + 1;
    for line in tail[..whole].rsplit(|b| *b == b'\n') {
        at -= line.len() as u64 + 1;
        // The first line of a tail has lost its beginning.
        if requests.len() == MAX_ROWS || (at == from && from > 0) {
            break;
        }
        let Some((ended_us, mut request)) = ended_request(&String::from_utf8_lossy(line)) else {
            continue;
        };
        if ended_us + ENDED_US < i128::from(now_us) {
            break;
        }
        request["id"] = json!(at);
        requests.push(request);
    }
    requests
}

/// One `xpanel_vhost` line: when the request ended, in microseconds, and what the page shows of it.
/// `None` for Apache's own requests to itself too.
fn ended_request(line: &str) -> Option<(i128, Value)> {
    let (client, rest) = line.split_once(' ')?;
    let (host, rest) = rest.split_once(' ')?;
    let (_, rest) = rest.split_once(" [")?;
    let (started, rest) = rest.split_once("] \"")?;
    // Apache writes a quote inside the request as `\"`.
    let mut escaped = false;
    let end = rest.bytes().position(|b| {
        let quote = b == b'"' && !escaped;
        escaped = b == b'\\' && !escaped;
        quote
    })?;
    let (request, rest) = (&rest[..end], &rest[end + 1..]);
    if rest.ends_with("(internal dummy connection)\"") {
        return None;
    }
    let took_us: u64 = rest.split_ascii_whitespace().nth(2)?.parse().ok()?;
    let started = time::OffsetDateTime::parse(started, LOG_TIME).ok()?;
    Some((
        started.unix_timestamp_nanos() / 1000 + i128::from(took_us),
        json!({
            "elapsedMs": took_us / 1000, "client": client, "virtualHost": host,
            "request": method_and_link(request),
        }),
    ))
}

fn method_and_link(request: &str) -> &str {
    request
        .rsplit_once(" HTTP/")
        .map_or(request, |(link, _)| link)
}

// Apache aligns the global, process and worker records at eight bytes
// (httpd/include/scoreboard.h and server/scoreboard.c). APR metadata is separate.
// Only the LP64 prefork layout with APR threads and times is accepted.
const HEADER: usize = 56;
const PROCESS: usize = 40;
const WORKER: usize = 336;
const MAX_SLOTS: usize = xpanel_os::validate::APACHE_SERVER_LIMIT_MAX as usize;
const MAX_ROWS: usize = 1000;

fn parent_maps(pid: u32) -> Option<String> {
    const LIMIT: usize = 512 * 1024;
    let mut maps = String::new();
    File::open(format!("/proc/{pid}/maps"))
        .ok()?
        .take((LIMIT + 1) as u64)
        .read_to_string(&mut maps)
        .ok()?;
    (maps.len() <= LIMIT && maps.ends_with('\n')).then_some(maps)
}

// A stale, ambiguous or malformed file mapping must never trigger a System V lookup.
fn file_mapping(maps: &str) -> Result<Option<(&str, u64)>, ()> {
    let object = apr_object();
    let mut matched = None;
    for line in maps.lines() {
        let mut fields = line.split_ascii_whitespace();
        let permissions = fields.nth(1);
        let offset = fields.next();
        let inode = fields.nth(1);
        let Some(path) = fields.next() else {
            continue;
        };
        if path != object && path != SCOREBOARD {
            continue;
        }
        if matched.is_some()
            || permissions != Some("rw-s")
            || offset != Some("00000000")
            || fields.next().is_some()
        {
            return Err(());
        }
        matched = Some((path, inode.ok_or(())?.parse::<u64>().map_err(|_| ())?));
    }
    Ok(matched)
}

fn read_scoreboard(pid: u32) -> Option<Vec<u8>> {
    let maps = parent_maps(pid)?;
    let Some((path, inode)) = file_mapping(&maps).ok()? else {
        return sysv::read(pid, &maps);
    };
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file()
        || metadata.uid() != 0
        || metadata.mode() & 0o077 != 0
        || metadata.ino() != inode
    {
        return None;
    }
    file_payload(file, metadata.len())
}

// APR mmap files prefix the Apache records with the total file size, including the prefix.
fn file_payload(mut file: impl Read, length: u64) -> Option<Vec<u8>> {
    let mut prefix = [0; 8];
    let size = length.checked_sub(prefix.len() as u64)?;
    if size > (HEADER + MAX_SLOTS * (PROCESS + WORKER)) as u64 {
        return None;
    }
    file.read_exact(&mut prefix).ok()?;
    if u64::from_ne_bytes(prefix) != length {
        return None;
    }
    let mut data = Vec::with_capacity(size as usize);
    file.take(size + 1).read_to_end(&mut data).ok()?;
    (data.len() as u64 == size).then_some(data)
}

fn word<const N: usize>(data: &[u8], at: usize) -> Option<[u8; N]> {
    data.get(at..at + N)?.try_into().ok()
}

fn field(bytes: &[u8]) -> Option<&str> {
    let end = bytes.iter().position(|c| *c == 0)?;
    std::str::from_utf8(&bytes[..end])
        .ok()
        .filter(|s| !s.is_empty())
}

/// The request of a worker record. Apache cuts it to the size of the field.
fn active_request(worker: &[u8; WORKER]) -> Option<String> {
    let request = field(&worker[152..216])?;
    let link = method_and_link(request);
    Some(if link.len() == 63 {
        format!("{link}…")
    } else {
        link.to_owned()
    })
}

fn prefork_slots(data: &[u8]) -> Option<usize> {
    let slots = u32::from_ne_bytes(word(data, 0)?) as usize;
    if !(1..=MAX_SLOTS).contains(&slots)
        || u32::from_ne_bytes(word(data, 4)?) != 1
        || data.len() != HEADER + slots * (PROCESS + WORKER)
    {
        return None;
    }
    Some(slots)
}

/// The configuration new requests are served with, and how many processes have an earlier one.
fn generations(data: &[u8]) -> Option<(u32, usize)> {
    let slots = prefork_slots(data)?;
    let now: [u8; 4] = word(data, 8)?;
    let (parents, []) = data[HEADER..HEADER + slots * PROCESS].as_chunks::<PROCESS>() else {
        return None;
    };
    let earlier = |p: &&[u8; PROCESS]| p[..4] != [0; 4] && p[4..8] != now;
    Some((
        u32::from_ne_bytes(now),
        parents.iter().filter(earlier).count(),
    ))
}

fn worker_status(code: u8) -> Option<char> {
    b".S_RWKLDCGI ".get(code as usize).copied().map(char::from)
}

fn parse_apache(data: &[u8], now_us: u64, version: &str) -> Option<Value> {
    let slots = prefork_slots(data)?;
    let generation = u32::from_ne_bytes(word(data, 8)?);
    let restart = u64::from_ne_bytes(word(data, 16)?);
    let elapsed = now_us.checked_sub(restart)?;
    if restart == 0 {
        return None;
    }
    let mut scoreboard = String::with_capacity(slots);
    let mut requests = Vec::new();
    let mut active = 0usize;
    let (mut busy, mut idle, mut count, mut bytes) = (0usize, 0usize, 0u64, 0u64);
    let (parents, workers) = data[HEADER..].split_at(slots * PROCESS);
    // The total length and the slot count were checked before the split.
    let (parents, []) = parents.as_chunks::<PROCESS>() else {
        return None;
    };
    let (workers, []) = workers.as_chunks::<WORKER>() else {
        return None;
    };
    for (slot, (parent, worker)) in parents.iter().zip(workers).enumerate() {
        let status = worker_status(worker[20])?;
        scoreboard.push(status);
        let pid = u32::from_ne_bytes(word(parent, 0)?);
        if pid > 0 && parent[8] == 0 {
            if status == '_' && u32::from_ne_bytes(word(parent, 4)?) == generation {
                idle += 1;
            } else if !matches!(status, '.' | 'S' | '_' | 'I' | ' ') {
                busy += 1;
            }
        }
        count = count.checked_add(u64::from_ne_bytes(word(worker, 32)?))?;
        bytes = bytes.checked_add(u64::from_ne_bytes(word(worker, 40)?))?;
        if pid == 0 || !matches!(status, 'R' | 'W' | 'L' | 'D') {
            continue;
        }
        active += 1;
        if active > MAX_ROWS {
            continue;
        }
        // While reading headers Apache may still have the *previous* request in this slot.
        let current = status != 'R';
        let request = current.then(|| active_request(worker)).flatten();
        let host = current
            .then(|| field(&worker[216..248]))
            .flatten()
            .filter(|s| {
                s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b".-:[]".contains(&c))
            })
            // nginx is in front: the port is Apache's own, never the one of the link.
            .map(|s| s.rsplit_once(':').map_or(s, |(name, _)| name));
        let client = if current {
            field(&worker[272..336]).and_then(|s| s.parse::<IpAddr>().ok())
        } else {
            None
        };
        let start = u64::from_ne_bytes(word(worker, 64)?);
        let age = (start > 0 && current)
            .then(|| now_us.checked_sub(start))
            .flatten()
            .map(|us| us / 1000);
        requests.push(json!({
            "slot": slot, "pid": pid, "mode": status, "elapsedMs": age, "client": client,
            "virtualHost": host, "request": request,
        }));
    }
    let rate = |total: u64| (elapsed > 0).then(|| total as f64 * 1_000_000.0 / elapsed as f64);
    Some(json!({
        "version": version, "uptimeSeconds": elapsed / 1_000_000,
        "busy": busy, "idle": idle, "scoreboard": scoreboard,
        "accesses": count, "bytes": bytes, "requestsPerSecond": rate(count),
        "bytesPerSecond": rate(bytes), "requests": requests, "activeRequests": active,
        "truncated": active > MAX_ROWS,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scoreboard(slots: usize) -> Vec<u8> {
        let size = HEADER + slots * (PROCESS + WORKER);
        let mut data = vec![0; size];
        data[..4].copy_from_slice(&(slots as u32).to_ne_bytes());
        data[4..8].copy_from_slice(&1u32.to_ne_bytes());
        data[16..24].copy_from_slice(&1_000_000u64.to_ne_bytes());
        data
    }

    #[test]
    fn a_process_of_an_earlier_configuration_counts_until_it_ends() {
        let mut data = scoreboard(3);
        data[8..12].copy_from_slice(&7u32.to_ne_bytes());
        for (slot, pid, generation) in [(0, 0u32, 6u32), (1, 41, 6), (2, 42, 7)] {
            let at = HEADER + slot * PROCESS;
            data[at..at + 4].copy_from_slice(&pid.to_ne_bytes());
            data[at + 4..at + 8].copy_from_slice(&generation.to_ne_bytes());
        }
        assert_eq!(generations(&data), Some((7, 1)));
        data[HEADER + PROCESS..HEADER + PROCESS + 4].fill(0);
        assert_eq!(generations(&data), Some((7, 0)));
        assert_eq!(generations(&data[1..]), None);
    }

    #[test]
    fn a_host_set_up_before_the_list_had_a_module_gets_it() {
        let dir = crate::test_dir::TestDir::new("xpanel-apache2-modules");
        let mut profile = xpanel_os::profile_for_raw("ID=ubuntu\nVERSION_ID=\"24.04\"\n").unwrap();
        profile.paths.apache_modules_conf = dir.to_string_lossy().into_owned();
        for module in xpanel_os::profiles::DEBIAN_APACHE_MODULES {
            if *module != "expires" {
                std::fs::write(dir.join(format!("{module}.load")), "").unwrap();
            }
        }
        let Some(HostAction::Exec { argv, .. }) = load_site_modules(&profile) else {
            panic!("nothing to turn on");
        };
        assert_eq!(argv, ["/usr/sbin/a2enmod", "-q", "expires"]);
        std::fs::write(dir.join("expires.load"), "").unwrap();
        assert!(load_site_modules(&profile).is_none(), "once is enough");
    }

    #[test]
    fn an_enterprise_linux_host_loads_no_server_wide_status_page() {
        let dir = crate::test_dir::TestDir::new("xpanel-httpd-modules");
        let base = dir.join("00-base.conf");
        std::fs::write(
            &base,
            "LoadModule setenvif_module modules/mod_setenvif.so\n\
             LoadModule status_module modules/mod_status.so\n  \
             LoadModule info_module modules/mod_info.so\n",
        )
        .unwrap();
        std::fs::write(dir.join("00-ssl.conf"), "LoadModule ssl_module x.so\n").unwrap();
        let mut profile = xpanel_os::profile_for_supported_os(&xpanel_os::SupportedOs {
            family: OsFamily::Rhel,
            id: xpanel_os::SupportedOsId::Almalinux,
            version_id: "9.6".to_owned(),
            major: 9,
            codename: String::new(),
        })
        .unwrap();
        profile.paths.apache_modules_conf = dir.to_string_lossy().into_owned();
        let Some(HostAction::Exec { argv, .. }) = unload_server_pages(&profile) else {
            panic!("the modules are taken out");
        };
        assert_eq!(argv.last().unwrap(), base.to_str().unwrap());
        let edit = std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .status();
        assert!(edit.unwrap().success());
        assert_eq!(
            std::fs::read_to_string(&base).unwrap(),
            "LoadModule setenvif_module modules/mod_setenvif.so\n\
             #LoadModule status_module modules/mod_status.so\n#  \
             LoadModule info_module modules/mod_info.so\n"
        );
        assert!(unload_server_pages(&profile).is_none(), "once is enough");
    }

    #[test]
    fn only_absent_file_mappings_allow_a_system_v_lookup() {
        let sysv = "1000-9000 rw-s 00000000 00:01 123 /SYSV7d000abc (deleted)\n";
        assert_eq!(file_mapping(sysv), Ok(None));
        let object = apr_object();
        for path in [object.as_str(), SCOREBOARD] {
            let file = format!("10000-11000 rw-s 00000000 00:02 91 {path}");
            assert_eq!(file_mapping(&file), Ok(Some((path, 91))));
            for invalid in [
                file.replace("rw-s", "rw-p"),
                file.replace("00000000", "00001000"),
                file.replace(" 91 ", " invalid "),
                format!("{file} (deleted)"),
                format!("{file}\n{file}"),
            ] {
                assert!(file_mapping(&format!("{sysv}{invalid}")).is_err());
            }
        }
    }

    #[test]
    fn mapped_apr_file_requires_exact_inline_length() {
        let payload = scoreboard(8);
        let mut file = 3072u64.to_ne_bytes().to_vec();
        file.extend_from_slice(&payload);
        assert_eq!(file.len(), 3072);
        assert_eq!(file_payload(&file[..], 3072).unwrap(), payload);
        assert!(file_payload(&file[..3071], 3072).is_none());
        assert!(file_payload(&file[..7], 7).is_none());
        file[..8].copy_from_slice(&3064u64.to_ne_bytes());
        assert!(file_payload(&file[..], 3072).is_none());
        assert!(file_payload(&file[..], 3064).is_none());
    }

    #[test]
    fn native_apache_payload_includes_the_last_prefork_slot() {
        let mut data = scoreboard(77);
        assert_eq!(data.len(), 29_008);
        data[8..12].copy_from_slice(&7u32.to_ne_bytes());
        let parent = &mut data[56 + 76 * 40..];
        parent[..4].copy_from_slice(&42u32.to_ne_bytes());
        parent[4..8].copy_from_slice(&7u32.to_ne_bytes());
        let worker = &mut data[29_008 - 336..];
        worker[20] = 2;
        worker[32..40].copy_from_slice(&8u64.to_ne_bytes());
        let view = parse_apache(&data, 3_000_000, "2.4.62").unwrap();
        assert_eq!(view["scoreboard"], format!("{}_", ".".repeat(76)));
        assert_eq!(view["idle"], 1);
        assert_eq!(view["uptimeSeconds"], 2);
        assert_eq!(view["accesses"], 8);
        assert_eq!(view["requestsPerSecond"], 4.0);
    }

    #[test]
    fn apache_counts_real_slots_and_omits_prior_requests() {
        // Linux APR + Apache prefork, 8 process slots and one thread per process.
        assert_eq!(apr_object(), "/dev/shm/ShM.cc64b87dH5976412d");
        let mut data = scoreboard(8);
        assert_eq!(data.len(), 3064);
        for (i, mode) in [2, 4, 3].into_iter().enumerate() {
            let at = HEADER + i * PROCESS;
            data[at..at + 4].copy_from_slice(&(42 + i as u32).to_ne_bytes());
            let row = &mut data[376 + i * WORKER..];
            row[20] = mode;
            row[32..40].copy_from_slice(&4u64.to_ne_bytes());
            row[40..48].copy_from_slice(&200u64.to_ne_bytes());
            row[64..72].copy_from_slice(&2_500_000u64.to_ne_bytes());
            let line = b"POST /forum/post.php?id=7 HTTP/1.1";
            row[152..152 + line.len()].copy_from_slice(line);
            row[216..233].copy_from_slice(b"example.test:8080");
            row[272..281].copy_from_slice(b"192.0.2.1");
        }
        let view = parse_apache(&data, 3_000_000, "2.4.66").unwrap();
        assert_eq!(view["scoreboard"], "_WR.....");
        assert_eq!(view["busy"], 2);
        assert_eq!(view["idle"], 1);
        assert_eq!(view["accesses"], 12);
        assert_eq!(view["requestsPerSecond"], 6.0);
        assert_eq!(view["bytesPerSecond"], 300.0);
        assert_eq!(view["requests"].as_array().unwrap().len(), 2);
        let row = &view["requests"][0];
        assert_eq!(row["pid"], 43);
        assert_eq!(row["elapsedMs"], 500);
        assert_eq!(row["client"], "192.0.2.1");
        assert_eq!(row["virtualHost"], "example.test");
        assert_eq!(row["request"], "POST /forum/post.php?id=7");
        for name in ["request", "virtualHost", "client", "elapsedMs"] {
            assert!(view["requests"][1][name].is_null());
        }
        // A link that fills Apache's field goes on.
        let line = [&b"GET /"[..], &[b'a'; 58]].concat();
        data[376 + WORKER + 152..][..63].copy_from_slice(&line);
        let view = parse_apache(&data, 3_000_000, "2.4.66").unwrap();
        assert_eq!(
            view["requests"][0]["request"],
            format!("GET /{}…", "a".repeat(58))
        );
    }

    #[test]
    fn finished_requests_come_from_the_log_with_their_whole_link() {
        let line = |time: &str, request: &str, took: &str, agent: &str| {
            format!(
                "192.0.2.1 example.test - - [28/Dec/2026:{time} +0200] \"{request}\" 200 688 {took} \"-\" \"{agent}\"\n"
            )
        };
        let link = format!("GET /vb/{}?t=7&p=8", "a".repeat(80));
        let old = line("20:34:10", "GET /old HTTP/1.1", "900", "Mozilla/5.0");
        let slow = line(
            "20:33:20",
            &format!("{link} HTTP/1.1"),
            "59000000",
            "Mozilla/5.0",
        );
        let own = line(
            "20:34:20",
            "OPTIONS * HTTP/1.0",
            "50",
            "Apache/2.4.58 (internal dummy connection)",
        );
        let odd = line("20:34:20", r#"GET /a\" b HTTP/1.1"#, "10440", "x");
        let log = format!("{old}{slow}{own}{odd}192.0.2.9 example.test - - [28/De");
        // 20:34:21 in the log's zone.
        let now = 1_798_482_861_000_000;
        let ended = ended_requests(100, log.as_bytes(), now);
        assert_eq!(
            json!(ended),
            json!([
                {"id": 100 + old.len() + slow.len() + own.len(), "elapsedMs": 10, "client": "192.0.2.1", "virtualHost": "example.test",
                 "request": r#"GET /a\" b"#},
                {"id": 100 + old.len(), "elapsedMs": 59_000,
                 "client": "192.0.2.1", "virtualHost": "example.test", "request": link},
            ])
        );
        // A tail that begins inside a line does not answer that line; a whole file does.
        assert_eq!(ended_requests(100, odd.as_bytes(), now).len(), 0);
        assert_eq!(ended_requests(0, odd.as_bytes(), now).len(), 1);
        assert!(ended_requests(0, b"", now).is_empty());
    }

    #[test]
    fn malformed_or_unsupported_apache_layout_never_looks_idle() {
        let mut data = scoreboard(1);
        assert!(parse_apache(&data[..64], 2_000_000, "2.4.66").is_none());
        assert!(parse_apache(&data[..data.len() - 1], 2_000_000, "2.4.66").is_none());
        assert!(parse_apache(&data, 999_999, "2.4.66").is_none());
        assert!(parse_apache(&data, 1_000_000, "2.4.66").unwrap()["requestsPerSecond"].is_null());
        data[4..8].copy_from_slice(&2u32.to_ne_bytes());
        assert!(parse_apache(&data, 2_000_000, "2.4.66").is_none());
        data[4..8].copy_from_slice(&1u32.to_ne_bytes());
        data[HEADER + PROCESS + 20] = 255;
        assert!(parse_apache(&data, 2_000_000, "2.4.66").is_none());
    }

    #[test]
    fn nginx_requires_a_complete_successful_response_and_does_not_infer_apache_data() {
        let raw = "HTTP/1.1 200 OK\r\n\r\nActive connections: 3 \nserver accepts handled requests\n 18 17 42 \nReading: 0 Writing: 1 Waiting: 2 \n";
        let counters = parse_nginx(raw).unwrap();
        assert_eq!(
            counters,
            json!({
                "active":3, "accepted":18, "handled":17, "requests":42, "reading":0, "writing":1, "waiting":2
            })
        );
        assert!(parse_nginx(&raw.replace("200", "503")).is_none());
        assert!(parse_nginx(&raw.replace("HTTP/1.1", "invalid")).is_none());
        assert!(parse_nginx(&raw.replace("200 OK", "200 OK\r\nContent-Length: 175")).is_none());
        assert!(parse_nginx(raw.trim_end()).is_none());
        assert!(parse_nginx(&raw.replace("Waiting: 2", "")).is_none());
        assert!(parse_nginx(&raw.replace("18", "n/a")).is_none());
        let view = snapshot(Some(Engine::Apache), None, Some(counters.clone()));
        assert_eq!(view["state"], "partial");
        assert!(view["apache"].is_null());
        let view = snapshot(Some(Engine::Openlitespeed), None, Some(counters));
        assert_eq!(view["state"], "read");
        assert!(view["apache"].is_null());
        assert_eq!(snapshot(None, None, None)["state"], "unavailable");
    }
}
