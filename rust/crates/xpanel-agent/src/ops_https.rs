//! One HTTPS request to each panel listener of this server, for the operations summary: whether it
//! answered, whether clients trust the certificate it presented, and until when that one is valid.
//! The names, ports and address are those of the saved panel binding.

use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use time::OffsetDateTime;
use tokio::sync::Mutex;
use xpanel_core::Result;

use crate::executor::LinuxHostExecutor;
use crate::ssl_store::OPENSSL;

const TIMEOUT_MS: u64 = 5_000;
const MAX_REPLY_BYTES: usize = 64 * 1024;
/// An open summary page reads again on every host sample and job change: a healthy answer serves
/// those reads for this long. A listener that does not answer is asked again each time.
const CACHE_TTL: Duration = Duration::from_secs(60);

static HEALTHY: Mutex<Option<(Instant, Value)>> = Mutex::const_new(None);

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|p| (*p).to_owned()).collect()
}

/// What `openssl s_client` shows of one exchange: whether the listener answered the request, and
/// whether its certificate verified for the name. A web server that fails (5xx) serves nobody.
fn exchange(shown: &str) -> (bool, Option<bool>) {
    let after = |mark: &str| {
        shown
            .lines()
            .find_map(|l| l.trim_start().strip_prefix(mark))
            .and_then(|rest| rest.split_whitespace().next())
    };
    let status = after("HTTP/1.1").and_then(|s| s.parse::<u16>().ok());
    (
        status.is_some_and(|s| (100..500).contains(&s)),
        after("Verify return code:").map(|code| code == "0"),
    )
}

async fn probe(run: &LinuxHostExecutor, address: IpAddr, host: &str, port: u16) -> Result<Value> {
    // An address of this server is reached through loopback; any other would leave it, and nothing
    // here can be listening on it.
    let shown = if UdpSocket::bind((address, 0)).is_ok() {
        let request =
            format!("GET /api/health HTTP/1.1\r\nHost: {host}:{port}\r\nConnection: close\r\n\r\n");
        let connect = SocketAddr::new(address, port).to_string();
        let client = argv(&[
            OPENSSL,
            "s_client",
            "-connect",
            &connect,
            "-servername",
            host,
            "-verify_hostname",
            host,
            "-ign_eof",
        ]);
        run.run_command_input(&client, None, Some(request.as_bytes()))
            .await?
            .stdout
    } else {
        String::new()
    };
    let dates = if shown.contains("-----BEGIN CERTIFICATE-----") {
        let read = argv(&[OPENSSL, "x509", "-noout", "-dates"]);
        run.run_command_input(&read, None, Some(shown.as_bytes()))
            .await?
            .stdout
    } else {
        String::new()
    };
    let date = |name: &str| {
        let line = dates.lines().find(|l| l.starts_with(name))?;
        let at = crate::autossl::openssl_date_to_iso(line)?;
        Some(xpanel_state::autossl::parse_iso_ms(&at)? / 1000)
    };
    let expires = date("notAfter=");
    let (https, trusted) = exchange(&shown);
    Ok(json!({
        "observedAt": OffsetDateTime::now_utc().unix_timestamp(),
        "https": https,
        "trusted": trusted.filter(|_| expires.is_some()),
        "startsAt": date("notBefore="),
        "expiresAt": expires,
    }))
}

/// `GET /host/ops/https`: `{ xpanel, xwhm, xmail }`.
pub async fn observe() -> Result<Value> {
    let (address, listeners) = crate::panel_binding::listeners()?;
    let mut healthy = HEALTHY.lock().await;
    if let Some((at, view)) = healthy.as_ref()
        && at.elapsed() < CACHE_TTL
    {
        return Ok(view.clone());
    }
    let run = LinuxHostExecutor::with_limits(TIMEOUT_MS, MAX_REPLY_BYTES);
    let seen = futures::future::try_join_all(
        listeners
            .iter()
            .map(|(_, host, port)| probe(&run, address, host, *port)),
    )
    .await?;
    let answered = seen.iter().all(|s| s["https"] == true);
    let view: Map<String, Value> = listeners
        .iter()
        .map(|(id, ..)| (*id).to_owned())
        .zip(seen)
        .collect();
    let view = Value::Object(view);
    *healthy = answered.then(|| (Instant::now(), view.clone()));
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};

    #[test]
    fn an_exchange_is_an_answer_with_the_verdict_on_its_certificate() {
        let shown = |code: &str, status: &str| {
            format!(
                "-----BEGIN CERTIFICATE-----\n---\nVerify return code: {code}\n---\n{status}\r\n\r\nVerify return code: 0 (ok)\n"
            )
        };
        for (code, status, seen) in [
            ("0 (ok)", "HTTP/1.1 200 OK", (true, Some(true))),
            // The panel's own refusal (an address rule) is an answer too.
            ("0 (ok)", "HTTP/1.1 403 Forbidden", (true, Some(true))),
            (
                "18 (self-signed certificate)",
                "HTTP/1.1 200 OK",
                (true, Some(false)),
            ),
            (
                "62 (hostname mismatch)",
                "HTTP/1.1 200 OK",
                (true, Some(false)),
            ),
            ("0 (ok)", "HTTP/1.1 502 Bad Gateway", (false, Some(true))),
            ("0 (ok)", "", (false, Some(true))),
        ] {
            assert_eq!(exchange(&shown(code, status)), seen, "{code} {status}");
        }
        assert_eq!(exchange("connect:errno=111\n"), (false, None));
    }

    #[tokio::test]
    async fn a_listener_is_asked_over_loopback_and_its_own_certificate_is_read() {
        let dir = crate::test_dir::TestDir::new("xpanel-ops-https");
        let (key, cert, page) = (dir.join("key.pem"), dir.join("cert.pem"), dir.join("api"));
        let made = Command::new(OPENSSL)
            .args(["req", "-x509", "-newkey", "ec", "-pkeyopt"])
            .args(["ec_paramgen_curve:prime256v1", "-nodes", "-days", "90"])
            .args(["-subj", "/CN=panel.example.test", "-addext"])
            .arg("subjectAltName=DNS:panel.example.test")
            .arg("-keyout")
            .arg(&key)
            .arg("-out")
            .arg(&cert)
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");
        // `-HTTP` serves the file with the status line it holds.
        std::fs::create_dir(&page).unwrap();
        std::fs::write(
            page.join("health"),
            "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{\"ok\":true}",
        )
        .unwrap();
        let mut server = Command::new(OPENSSL)
            .args(["s_server", "-accept", "127.0.0.1:0", "-HTTP"])
            .arg("-key")
            .arg(&key)
            .arg("-cert")
            .arg(&cert)
            .current_dir(&*dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let port: u16 = BufReader::new(server.stdout.take().unwrap())
            .lines()
            .map_while(std::io::Result::ok)
            .find_map(|l| l.strip_prefix("ACCEPT 127.0.0.1:")?.trim().parse().ok())
            .unwrap();
        let run = LinuxHostExecutor::with_limits(TIMEOUT_MS, MAX_REPLY_BYTES);
        let local = IpAddr::from([127, 0, 0, 1]);
        let seen = probe(&run, local, "panel.example.test", port).await;
        let _ = server.kill();
        let _ = server.wait();
        let gone = probe(&run, local, "panel.example.test", port).await;
        // TEST-NET-1 is no address of this server: nothing is sent to it.
        let elsewhere = probe(
            &run,
            IpAddr::from([192, 0, 2, 1]),
            "panel.example.test",
            port,
        )
        .await;

        let seen = seen.unwrap();
        let now = OffsetDateTime::now_utc().unix_timestamp();
        assert_eq!(
            (&seen["https"], &seen["trusted"]),
            (&json!(true), &json!(false))
        );
        let days = (seen["expiresAt"].as_i64().unwrap() - now) / 86_400;
        assert!((88..=90).contains(&days), "{seen}");
        for silent in [gone.unwrap(), elsewhere.unwrap()] {
            assert_eq!(silent["https"], false);
            assert!(silent["trusted"].is_null() && silent["expiresAt"].is_null());
            assert!((now - 30..=now + 30).contains(&silent["observedAt"].as_i64().unwrap()));
        }
    }
}
