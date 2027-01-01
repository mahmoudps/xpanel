//! One file over HTTPS from outside, for an address somebody else chose: only from public addresses,
//! never through a redirect or a proxy, bounded in size and time.

use std::io::Read as _;
use std::net::IpAddr;

use url::Url;
use xpanel_core::Result;
use xpanel_core::validation::is_public;

use crate::executor::LinuxHostExecutor;

pub(crate) enum Fetched {
    Body(Vec<u8>),
    /// The name leads to an address inside, or to none.
    NotPublic,
    /// The server answered with something else than the file.
    Status(u16),
    Failed,
}

/// `target` must be an `https` address; its certificate is checked as any browser would.
pub(crate) async fn get(target: &Url, max: u64, seconds: u32) -> Result<Fetched> {
    let host = target.host_str().unwrap_or("");
    let port = target.port_or_known_default().unwrap_or(443);
    let found: Vec<IpAddr> = tokio::net::lookup_host((host.trim_matches(['[', ']']), port))
        .await
        .map(|all| all.map(|a| a.ip()).collect())
        .unwrap_or_default();
    let public = found.iter().all(|ip| is_public(*ip));
    let Some(address) = found.first().filter(|_| public) else {
        return Ok(Fetched::NotPublic);
    };
    let directory = crate::host_call::scratch("fetch")?;
    let output = directory.0.join("download");
    let shown = match address {
        IpAddr::V6(v6) => format!("[{v6}]"),
        IpAddr::V4(v4) => v4.to_string(),
    };
    // The address that was checked is the one that is asked. An older curl does not hold an answer
    // of unknown length to `--max-filesize`; the kernel does.
    let command = [
        "/usr/bin/prlimit",
        &format!("--fsize={}", max + 1),
        "/usr/bin/curl",
        "-q",
        "--silent",
        "--show-error",
        "--noproxy",
        "*",
        "--proto",
        "=https",
        "--max-time",
        &seconds.to_string(),
        "--max-filesize",
        &max.to_string(),
        "--write-out",
        "%{http_code}",
        "--resolve",
        &format!("{host}:{port}:{shown}"),
        "--output",
        &output.display().to_string(),
        "--",
        target.as_str(),
    ]
    .map(str::to_owned);
    let limit = u64::from(seconds) * 1000 + 10_000;
    let done = LinuxHostExecutor::with_limits(limit, 4096)
        .run_command(&command)
        .await?;
    let status = done.stdout.trim().parse().unwrap_or(0);
    Ok(match status {
        200 if done.ok => {
            let mut body = Vec::new();
            let read = std::fs::File::open(&output)
                .and_then(|file| file.take(max + 1).read_to_end(&mut body));
            if read.is_ok() && !body.is_empty() && body.len() as u64 <= max {
                Fetched::Body(body)
            } else {
                Fetched::Failed
            }
        }
        0 | 200 => Fetched::Failed,
        other => Fetched::Status(other),
    })
}
