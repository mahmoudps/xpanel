//! Calling another xPanel server's transfer source routes over HTTPS with its root API token:
//! its inventory, its account packages, and the download of a package's artifacts.
//!
//! The token travels only in a curl configuration on standard input, never as an argument. With
//! a saved TLS pin the source certificate is read first and accepted only by its SHA-256
//! fingerprint; curl then pins the public key of that certificate, so the request reaches only
//! the server that holds it (a pinned certificate may be self-signed). Without a pin the system
//! certificate authorities decide. Redirects are never followed and the reply is bounded.

use std::time::Duration;

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};
use xpanel_os::crypto::{base64_decode, base64_encode, sha256};

use crate::error::xpanel_err;
use crate::executor::LinuxHostExecutor;

pub const INVENTORY_PATH: &str = "/api/transfers/source/inventory";
const PACKAGE_PREFIX: &str = "/api/transfers/source/accounts/";
pub(crate) const CURL: &str = "/usr/bin/curl";
pub(crate) const OPENSSL: &str = "/usr/bin/openssl";
/// A package manifest carries the account's whole desired state; 64 MiB bounds it.
pub const MAX_REPLY_BYTES: usize = 64 * 1024 * 1024;
const TIMEOUT_SECS: u64 = 60;
/// One artifact download may take hours on a slow link.
const DOWNLOAD_TIMEOUT_SECS: u64 = 6 * 60 * 60;
pub(crate) const STATUS_MARK: &str = "\nxpanel-transfer-status:";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceRequest {
    /// `https://host[:port][/prefix]`, without a trailing slash.
    pub base: String,
    pub host: String,
    pub port: u16,
    pub token: String,
    pub pin: Option<String>,
}

fn invalid(message: &str) -> xpanel_core::XpanelError {
    xpanel_err(ErrorCode::Validation, message)
}

fn unreachable_source() -> xpanel_core::XpanelError {
    xpanel_err(
        ErrorCode::PreconditionFailed,
        "the source could not be reached over an authenticated HTTPS channel",
    )
}

/// Upper-case colon-separated SHA-256 hex, as the pin is saved.
pub fn is_tls_pin(value: &str) -> bool {
    let parts: Vec<&str> = value.split(':').collect();
    parts.len() == 32
        && parts
            .iter()
            .all(|p| p.len() == 2 && p.bytes().all(|b| matches!(b, b'0'..=b'9' | b'A'..=b'F')))
}

/// An xPanel API token: `xp_` and 43 base64url characters.
pub fn is_source_token(value: &str) -> bool {
    value.strip_prefix("xp_").is_some_and(|rest| {
        rest.len() == 43
            && rest
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    })
}

/// `https://host[:port][/prefix]` without a trailing slash, its host and its port.
fn parse_origin(raw: &str) -> Result<(String, String, u16)> {
    let url = url::Url::parse(raw).map_err(|_| invalid("invalid source url"))?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(invalid(
            "the source url must be https without credentials, query or fragment",
        ));
    }
    let host = match url.host() {
        Some(url::Host::Domain(d)) if xpanel_core::validation::is_source_host(d) => d.to_owned(),
        Some(url::Host::Ipv4(ip)) => ip.to_string(),
        _ => {
            return Err(invalid(
                "the source url needs a DNS name or an IPv4 address",
            ));
        }
    };
    let port = url.port_or_known_default().unwrap_or(443);
    let path = url.path().trim_end_matches('/');
    if path
        .bytes()
        .any(|b| !(b.is_ascii_alphanumeric() || b"/-._~".contains(&b)))
    {
        return Err(invalid("the source url path is invalid"));
    }
    let base = match url.port() {
        Some(p) => format!("https://{host}:{p}{path}"),
        None => format!("https://{host}{path}"),
    };
    Ok((base, host, port))
}

pub fn parse_request(body: &Value) -> Result<SourceRequest> {
    let (base, host, port) = parse_origin(
        body["url"]
            .as_str()
            .ok_or_else(|| invalid("the source url is required"))?,
    )?;
    let token = body["token"]
        .as_str()
        .filter(|t| is_source_token(t))
        .ok_or_else(|| invalid("the source credential is not an xPanel API token"))?
        .to_owned();
    let pin = match &body["tlsFingerprint"] {
        Value::Null => None,
        Value::String(p) if is_tls_pin(p) => Some(p.clone()),
        _ => return Err(invalid("invalid TLS fingerprint")),
    };
    Ok(SourceRequest {
        base,
        host,
        port,
        token,
        pin,
    })
}

/// The DER bodies of the PEM blocks labelled `label`, in order.
pub fn pem_blocks(text: &str, label: &str) -> Vec<Vec<u8>> {
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(&begin) {
        let after = &rest[at + begin.len()..];
        let Some(stop) = after.find(&end) else { break };
        let b64: String = after[..stop].split_whitespace().collect();
        if let Some(der) = base64_decode(&b64) {
            out.push(der);
        }
        rest = &after[stop + end.len()..];
    }
    out
}

/// `AB:CD:…` of the SHA-256 of a certificate's DER.
pub fn cert_fingerprint(der: &[u8]) -> String {
    sha256(der)
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

/// What one call asks of the source: a JSON route (`Reply`) or an artifact written to a file.
pub enum Call<'a> {
    Reply {
        method: &'a str,
        path: &'a str,
        /// A JSON request body; a POST without one sends `{}`.
        body: Option<&'a str>,
    },
    Download {
        path: &'a str,
        output: &'a str,
        max_bytes: u64,
        /// Bytes `output` holds from an interrupted download; curl asks for the rest.
        from: u64,
    },
}

/// Only the source routes a destination uses: the inventory and an account's package.
pub fn is_source_path(method: &str, path: &str) -> bool {
    if path == INVENTORY_PATH {
        return method == "GET";
    }
    let Some(rest) = path.strip_prefix(PACKAGE_PREFIX) else {
        return false;
    };
    let mut parts = rest.split('/');
    let (Some(user), Some("package")) = (parts.next(), parts.next()) else {
        return false;
    };
    let id = parts.next();
    let artifact = parts.next();
    let user_ok = xpanel_core::validation::validate_username(user).is_ok();
    let id_ok = |i: &str| uuid::Uuid::parse_str(i).is_ok_and(|u| u.hyphenated().to_string() == i);
    user_ok
        && parts.next().is_none()
        && match (method, id, artifact) {
            ("POST", None, None) => true,
            ("GET" | "DELETE", Some(i), None) => id_ok(i),
            ("GET", Some(i), Some(a)) => id_ok(i) && crate::transfer_tasks::is_artifact_name(a),
            ("DELETE", Some(i), Some(a)) => id_ok(i) && a == crate::transfer_tasks::ARCHIVE,
            _ => false,
        }
}

/// The curl configuration, given on standard input: it carries the token.
pub fn curl_config(req: &SourceRequest, spki_pin: Option<&str>, call: &Call<'_>) -> String {
    let (method, path) = match call {
        Call::Reply { method, path, .. } => (*method, *path),
        Call::Download { path, .. } => ("GET", *path),
    };
    let data = match call {
        Call::Reply { body: Some(b), .. } => b,
        _ => "{}",
    };
    let mut lines = vec![
        format!("url = \"{}{path}\"", req.base),
        format!("header = \"Authorization: Bearer {}\"", req.token),
        "proto = \"=https\"".to_owned(),
        "connect-timeout = 10".to_owned(),
        "silent".to_owned(),
        "show-error".to_owned(),
    ];
    match call {
        Call::Reply { .. } => {
            lines.push("header = \"Accept: application/json\"".to_owned());
            lines.push(format!("max-filesize = {MAX_REPLY_BYTES}"));
            lines.push(format!("max-time = {TIMEOUT_SECS}"));
            lines.push(format!(
                "write-out = \"{}%{{http_code}} %{{content_type}}\"",
                STATUS_MARK.replace('\n', "\\n")
            ));
        }
        Call::Download {
            output,
            max_bytes,
            from,
            ..
        } => {
            if *from > 0 {
                lines.push(format!("continue-at = {from}"));
            }
            lines.push("header = \"Accept: application/octet-stream\"".to_owned());
            lines.push(format!("output = \"{output}\""));
            lines.push(format!("max-filesize = {max_bytes}"));
            lines.push(format!("max-time = {DOWNLOAD_TIMEOUT_SECS}"));
            lines.push("fail".to_owned());
        }
    }
    match method {
        "POST" => {
            lines.push("request = \"POST\"".to_owned());
            lines.push("header = \"Content-Type: application/json\"".to_owned());
            // Quoted, so a leading '@' never names a file; JSON text has no raw line breaks.
            lines.push(format!(
                "data-binary = \"{}\"",
                data.replace('\\', "\\\\").replace('"', "\\\"")
            ));
        }
        "DELETE" => lines.push("request = \"DELETE\"".to_owned()),
        _ => {}
    }
    if let Some(pin) = spki_pin {
        lines.push(format!("pinnedpubkey = \"sha256//{pin}\""));
        // The pinned key decides; a pinned certificate may be self-signed.
        lines.push("insecure".to_owned());
    }
    lines.join("\n") + "\n"
}

/// Splits curl's output into the reply body, its status and its content type.
pub fn parse_reply(stdout: &str) -> Option<(u16, String, String)> {
    let at = stdout.rfind(STATUS_MARK)?;
    let (body, tail) = stdout.split_at(at);
    let tail = &tail[STATUS_MARK.len()..];
    let (code, ctype) = tail.trim().split_once(' ').unwrap_or((tail.trim(), ""));
    Some((code.parse().ok()?, ctype.trim().to_owned(), body.to_owned()))
}

/// The DER of the leaf certificate the server at `address` presents for `name`; nothing is sent to
/// it.
pub(crate) async fn presented_leaf(address: &str, name: &str, port: u16) -> Result<Vec<u8>> {
    let address = if address.contains(':') {
        format!("[{address}]")
    } else {
        address.to_owned()
    };
    // `s_client` has no limit of its own: a server out of reach held the caller for minutes.
    let shown = LinuxHostExecutor::with_limits(20_000, 256 * 1024)
        .run_command_input(
            &[
                OPENSSL,
                "s_client",
                "-connect",
                &format!("{address}:{port}"),
                "-servername",
                name,
                "-showcerts",
            ]
            .map(str::to_owned),
            None,
            Some(b""),
        )
        .await
        .map_err(|_| unreachable_source())?;
    pem_blocks(&shown.stdout, "CERTIFICATE")
        .into_iter()
        .next()
        .ok_or_else(unreachable_source)
}

/// The SPKI pin of the certificate the source presents, when its fingerprint is the saved one.
pub(crate) async fn spki_pin(
    executor: &LinuxHostExecutor,
    host: &str,
    port: u16,
    pin: &str,
) -> Result<String> {
    let leaf = presented_leaf(host, host, port).await?;
    if cert_fingerprint(&leaf) != pin {
        return Err(xpanel_err(
            ErrorCode::Forbidden,
            "the source certificate does not match the saved TLS fingerprint",
        ));
    }
    let pem = format!(
        "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
        base64_encode(&leaf)
    );
    let key = executor
        .run_command_input(
            &[OPENSSL, "x509", "-noout", "-pubkey"].map(str::to_owned),
            None,
            Some(pem.as_bytes()),
        )
        .await?;
    let spki = pem_blocks(&key.stdout, "PUBLIC KEY")
        .into_iter()
        .next()
        .ok_or_else(unreachable_source)?;
    Ok(base64_encode(&sha256(&spki)))
}

async fn spki_of(executor: &LinuxHostExecutor, req: &SourceRequest) -> Result<Option<String>> {
    match &req.pin {
        Some(pin) => Ok(Some(spki_pin(executor, &req.host, req.port, pin).await?)),
        None => Ok(None),
    }
}

/// One JSON route of the source: `{ status, contentType, body }` exactly as the source answered.
/// The body names the route by `method` and `path`, besides the source reference.
pub async fn call(body: &Value) -> Result<Value> {
    let req = parse_request(body)?;
    let method = body["method"].as_str().unwrap_or_default();
    let path = body["path"].as_str().unwrap_or_default();
    // An artifact is downloaded to a file, never answered.
    if !is_source_path(method, path) || (method == "GET" && path.split('/').count() == 9) {
        return Err(invalid("not a transfer source route"));
    }
    // Only a package request carries options (a live package and the one it follows).
    let payload = match &body["payload"] {
        Value::Null => None,
        v @ Value::Object(o) if method == "POST" && o.len() <= 2 => Some(v.to_string()),
        _ => return Err(invalid("a package request body is a small JSON object")),
    };
    let executor =
        LinuxHostExecutor::with_limits((TIMEOUT_SECS + 5) * 1000, MAX_REPLY_BYTES + 4096);
    let spki = spki_of(&executor, &req).await?;
    let config = curl_config(
        &req,
        spki.as_deref(),
        &Call::Reply {
            method,
            path,
            body: payload.as_deref(),
        },
    );
    let out = executor
        .run_command_input(
            &[CURL, "-q", "--config", "-"].map(str::to_owned),
            None,
            Some(config.as_bytes()),
        )
        .await
        .map_err(|_| unreachable_source())?;
    let (status, content_type, reply) = parse_reply(&out.stdout)
        .filter(|_| out.ok)
        .ok_or_else(unreachable_source)?;
    Ok(json!({ "status": status, "contentType": content_type, "body": reply }))
}

/// The curl call for `http://<domain>/` at the server `pinned`, following the site's own redirects,
/// and both forms of the name.
pub(crate) fn pinned_request(
    domain: &str,
    pinned: &str,
    output: &[&str],
) -> (Vec<String>, [String; 2]) {
    let twin = domain
        .strip_prefix("www.")
        .map_or_else(|| format!("www.{domain}"), str::to_owned);
    let own = [domain.to_owned(), twin];
    let mut argv: Vec<String> = [
        CURL,
        "-q",
        "-sS",
        "-k",
        "-L",
        "--max-redirs",
        "5",
        // A source behind NAT names a public address that may not answer from here.
        "--connect-timeout",
        "5",
        "--max-time",
        "15",
    ]
    .iter()
    .chain(output)
    .map(|arg| (*arg).to_owned())
    .collect();
    // Both forms of the name are asked at that server, wherever they point now.
    for (name, port) in own.iter().flat_map(|name| [(name, 80), (name, 443)]) {
        argv.push("--connect-to".to_owned());
        argv.push(format!("{name}:{port}:{pinned}:{port}"));
    }
    // A redirect to another site is the answer; that site is not opened.
    argv.extend(["--connect-to".to_owned(), "::127.0.0.1:1".to_owned()]);
    // Plain HTTP first, following the site's own redirects: a server without the site's
    // certificate answers HTTPS with its default page, which two servers would share.
    argv.push(format!("http://{domain}/"));
    (argv, own)
}

/// What a site answers at `http://<domain>/`, its own redirects followed, for the check of a moved
/// account. `via` is `here` (the name
/// resolved to this server) or the source server's host name or address, which is asked
/// directly, so the comparison holds wherever the name points now. Certificates are not checked:
/// the probe compares content, and a moved site may not hold its certificate here yet.
/// `{ status, title, bytes, finalUrl }`; no answer is `status: null`.
pub async fn site_probe(body: &Value) -> Result<Value> {
    let domain = body["domain"]
        .as_str()
        .and_then(|d| xpanel_core::validation::validate_domain_name(d).ok())
        .ok_or_else(|| invalid("a domain name is required"))?;
    let via = body["via"]
        .as_str()
        .ok_or_else(|| invalid("via is here or the source host"))?;
    let address = match via {
        "here" => "127.0.0.1".to_owned(),
        host => match host.parse::<std::net::IpAddr>() {
            Ok(ip) => ip.to_string(),
            Err(_) => {
                let name = xpanel_core::validation::validate_domain_name(host)
                    .map_err(|_| invalid("via is here or the source host"))?;
                let found = tokio::net::lookup_host((name.as_str(), 443)).await;
                match found.ok().and_then(|mut a| a.next()) {
                    Some(a) => a.ip().to_string(),
                    None => return Ok(no_answer()),
                }
            }
        },
    };
    let pinned = if address.contains(':') {
        format!("[{address}]")
    } else {
        address
    };
    let output = [
        "--max-filesize",
        "262144",
        "-o",
        "-",
        "-w",
        "\n%{http_code} %{size_download} %{url_effective}",
    ];
    let (argv, own) = pinned_request(&domain, &pinned, &output);
    let own = own.each_ref().map(String::as_str);
    let executor = LinuxHostExecutor::with_limits(20_000, 300_000);
    Ok(match executor.run_command(&argv).await {
        // 63: the page is larger than the limit; its status and address are read all the same.
        Ok(o) => page_answer(&o.stdout, o.ok || o.code == 63, &own),
        Err(_) => no_answer(),
    })
}

/// The answer in curl's output. A request that did not finish counts only when the site, whose
/// names are `own`, had sent it on to another one.
fn page_answer(stdout: &str, finished: bool, own: &[&str]) -> Value {
    let (page, tail) = stdout.rsplit_once('\n').unwrap_or(("", stdout));
    let mut parts = tail.trim().splitn(3, ' ');
    let status = parts
        .next()
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|s| *s > 0);
    let bytes = parts.next().and_then(|s| s.parse::<u64>().ok());
    let final_url = parts.next().map(str::to_owned);
    let sent_on = || {
        let host = final_url.as_deref()?.split_once("://")?.1;
        let host = host.split(['/', '?', '#']).next()?.to_ascii_lowercase();
        Some(!own.contains(&host.as_str()))
    };
    if !finished && sent_on() != Some(true) {
        return no_answer();
    }
    json!({ "status": status, "title": page_title(page), "bytes": bytes, "finalUrl": final_url })
}

fn no_answer() -> Value {
    json!({ "status": null, "title": null, "bytes": null, "finalUrl": null })
}

/// The page's `<title>`, whitespace collapsed, at most 200 characters.
pub fn page_title(page: &str) -> Option<String> {
    let lower = page.to_ascii_lowercase();
    let open = lower.find("<title")?;
    let start = open + lower[open..].find('>')? + 1;
    let end = start + lower[start..].find("</title")?;
    let title: String = page[start..end]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    Some(title.chars().take(200).collect())
}

/// How a download that did not finish goes on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Next {
    /// The connection or the source's panel failed: ask for the rest.
    Continue,
    /// The source cannot send a part: start again.
    Restart,
    /// The source refused: asking again gives the same answer.
    Stop,
}

/// curl's exit code: 33 is "no range support", 22 is an HTTP error, which is final below 500.
fn next_after(code: i32, stderr: &str) -> Next {
    match code {
        33 => Next::Restart,
        22 if !stderr.contains("error: 5") => Next::Stop,
        // Over the signed size, a wrong pinned key or a full disk.
        23 | 63 | 90 => Next::Stop,
        _ => Next::Continue,
    }
}

/// Pauses between attempts that brought nothing new: about two minutes, longer than a panel
/// restart or upgrade on the source.
const DOWNLOAD_PAUSES: [u64; 5] = [2, 5, 15, 40, 60];

/// Downloads one package artifact into `output` (a file in a root-only folder), going on from
/// the bytes it holds after an interruption; curl stops past `max_bytes`. The caller checks the
/// signed size and digest before using it.
pub async fn download(req: &SourceRequest, path: &str, output: &str, max_bytes: u64) -> Result<()> {
    let deadline = std::time::Instant::now() + Duration::from_secs(DOWNLOAD_TIMEOUT_SECS);
    let held = || std::fs::metadata(output).map_or(0, |m| m.len());
    let mut idle = 0;
    loop {
        let from = held();
        if from >= max_bytes {
            return Ok(());
        }
        let (code, stderr) = match download_once(req, path, output, max_bytes, from).await {
            Ok(None) => return Ok(()),
            Ok(Some(failed)) => failed,
            // A source that does not answer now may be restarting.
            Err(e) if from == 0 => return Err(e),
            Err(_) => (7, String::new()),
        };
        let refused = || {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                "the source refused or interrupted the artifact download",
            )
        };
        match next_after(code, &stderr) {
            Next::Stop => return Err(refused()),
            Next::Restart => {
                let _ = std::fs::remove_file(output);
            }
            Next::Continue if held() > from => idle = 0,
            Next::Continue => {}
        }
        let pause = DOWNLOAD_PAUSES.get(idle).copied().ok_or_else(refused)?;
        if std::time::Instant::now() >= deadline {
            return Err(refused());
        }
        idle += 1;
        tokio::time::sleep(Duration::from_secs(pause)).await;
    }
}

/// One curl run: `None` when it finished, else its exit code and message.
async fn download_once(
    req: &SourceRequest,
    path: &str,
    output: &str,
    max_bytes: u64,
    from: u64,
) -> Result<Option<(i32, String)>> {
    if !is_source_path("GET", path) || path.split('/').count() != 9 {
        return Err(invalid("not a transfer artifact route"));
    }
    let executor = LinuxHostExecutor::with_limits((DOWNLOAD_TIMEOUT_SECS + 5) * 1000, 64 * 1024);
    let spki = spki_of(&executor, req).await?;
    let config = curl_config(
        req,
        spki.as_deref(),
        &Call::Download {
            path,
            output,
            max_bytes,
            from,
        },
    );
    let out = executor
        .run_command_input(
            &[CURL, "-q", "--config", "-"].map(str::to_owned),
            None,
            Some(config.as_bytes()),
        )
        .await
        .map_err(|_| unreachable_source())?;
    Ok((!out.ok).then_some((out.code, out.stderr)))
}

// ---- Linked nodes ------------------------------------------------------------------------------

pub const NODE_PEER_PREFIX: &str = "/api/server/nodes/peer/";
/// A peer answer is a small JSON document; a config push carries at most 2 MiB of files.
const NODE_REPLY_BYTES: usize = 4 * 1024 * 1024;
const NODE_BODY_BYTES: usize = 2 * 1024 * 1024 + 4096;
const NODE_TIMEOUT_SECS: u64 = 60;
/// A live step suspends or releases an account and applies it on the source, and a freeze
/// waits up to 30 seconds for the account's queued mail.
const LIVE_STEP_TIMEOUT_SECS: u64 = 280;

/// The peer routes of the link protocol, the shared bans, the configuration cluster and a live transfer's source
/// steps, and nothing else.
pub fn is_node_peer_path(method: &str, path: &str) -> bool {
    match path.strip_prefix(NODE_PEER_PREFIX) {
        Some("identity" | "config/export" | "bans") => method == "GET",
        Some(
            "join"
            | "pin"
            | "unlink"
            | "config/apply"
            | "config/rollback"
            | "migration-grant"
            | "migration-grant/revoke",
        ) => method == "POST",
        Some(rest) => method == "POST" && is_live_step(rest),
        None => false,
    }
}

/// `live/<username>/<freeze|cutover|revert>`.
fn is_live_step(rest: &str) -> bool {
    let mut parts = rest.split('/');
    matches!(
        (parts.next(), parts.next(), parts.next(), parts.next()),
        (Some("live"), Some(user), Some("freeze" | "cutover" | "revert"), None)
            if xpanel_core::validation::validate_username(user).is_ok()
    )
}

/// One call to a linked node, always over its pinned certificate. `{ outcome }` is `answered`
/// with the node's `status` and JSON `body` (null when the reply was not JSON),
/// `fingerprint_mismatch` when the presented certificate is not the pinned one (nothing was
/// sent), or `node_unreachable`.
pub async fn node_call(body: &Value) -> Result<Value> {
    let req = parse_request(body)?;
    let pin = req
        .pin
        .clone()
        .ok_or_else(|| invalid("a linked node is reached only over its pinned certificate"))?;
    let method = body["method"].as_str().unwrap_or_default();
    let path = body["path"].as_str().unwrap_or_default();
    if !is_node_peer_path(method, path) {
        return Err(invalid("not a linked node peer route"));
    }
    let payload = match &body["payload"] {
        Value::Null => None,
        v @ Value::Object(_) if method == "POST" => Some(v.to_string()),
        _ => return Err(invalid("a peer request body is a JSON object")),
    };
    if payload.as_ref().is_some_and(|p| p.len() > NODE_BODY_BYTES) {
        return Err(invalid("the peer request body is too large"));
    }
    let timeout = match path.strip_prefix(NODE_PEER_PREFIX) {
        Some(rest) if is_live_step(rest) => LIVE_STEP_TIMEOUT_SECS,
        _ => NODE_TIMEOUT_SECS,
    };
    let executor = LinuxHostExecutor::with_limits((timeout + 5) * 1000, NODE_REPLY_BYTES + 4096);
    let spki = match spki_pin(&executor, &req.host, req.port, &pin).await {
        Ok(k) => k,
        Err(e) if e.code == ErrorCode::Forbidden => {
            return Ok(json!({ "outcome": "fingerprint_mismatch" }));
        }
        Err(_) => return Ok(json!({ "outcome": "node_unreachable" })),
    };
    let mut config = curl_config(
        &req,
        Some(&spki),
        &Call::Reply {
            method,
            path,
            body: payload.as_deref(),
        },
    );
    config.push_str(&format!("max-filesize = {NODE_REPLY_BYTES}\n"));
    if timeout != NODE_TIMEOUT_SECS {
        config.push_str(&format!("max-time = {timeout}\n"));
    }
    let out = executor
        .run_command_input(
            &[CURL, "-q", "--config", "-"].map(str::to_owned),
            None,
            Some(config.as_bytes()),
        )
        .await;
    let Some((status, _, reply)) = out
        .ok()
        .filter(|o| o.ok)
        .and_then(|o| parse_reply(&o.stdout))
    else {
        return Ok(json!({ "outcome": "node_unreachable" }));
    };
    let parsed: Value = serde_json::from_str(&reply).unwrap_or(Value::Null);
    Ok(json!({ "outcome": "answered", "status": status, "body": parsed }))
}

/// The SHA-256 of the certificate a node presents, lowercase hex, without sending it anything:
/// root compares it with the node's own copy before re-pinning. Null when none was read.
pub async fn observe(body: &Value) -> Result<Value> {
    let (_, host, port) = parse_origin(
        body["url"]
            .as_str()
            .ok_or_else(|| invalid("the node url is required"))?,
    )?;
    let fingerprint = presented_leaf(&host, &host, port)
        .await
        .ok()
        .map(|der| hex_fingerprint(&der));
    Ok(json!({ "fingerprint": fingerprint }))
}

/// Lowercase SHA-256 hex of a certificate's DER, the form a node link pins.
pub fn hex_fingerprint(der: &[u8]) -> String {
    sha256(der).iter().map(|b| format!("{b:02x}")).collect()
}

/// The fingerprint of the certificate xWHM serves, which linked nodes pin for this server.
/// Read from the file nginx serves, so it needs no handshake. Null when it cannot be read.
pub async fn management_certificate() -> Value {
    let fingerprint = async {
        let conf = tokio::fs::read_to_string(crate::service_detail::MANAGEMENT_INGRESS_CONF)
            .await
            .ok()?;
        let (cert, _) = crate::service_detail::listener_tls_paths(&conf, 2087)
            .into_iter()
            .next()?;
        let pem = tokio::fs::read_to_string(cert?).await.ok()?;
        pem_blocks(&pem, "CERTIFICATE")
            .into_iter()
            .next()
            .map(|der| hex_fingerprint(&der))
    }
    .await;
    json!({ "fingerprint": fingerprint })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_title_is_read_whatever_its_case_and_spacing() {
        assert_eq!(
            page_title("<html><TITLE lang=en>\n My  Shop </TITLE>").as_deref(),
            Some("My Shop")
        );
        assert_eq!(page_title("<title></title>").as_deref(), Some(""));
        assert_eq!(page_title("<h1>no title</h1>"), None);
        assert_eq!(page_title("<title>open"), None);
    }

    #[test]
    fn a_redirect_to_another_site_is_an_answer_and_a_request_that_broke_off_is_none() {
        let own = ["a.example", "www.a.example"];
        let done = page_answer("<title>A</title>\n200 16 http://a.example/", true, &own);
        assert_eq!(done["status"], 200);
        assert_eq!(done["title"], "A");
        let sent_on = page_answer("\n301 0 https://B.example/new?x=1", false, &own);
        assert_eq!(sent_on["status"], 301);
        assert_eq!(sent_on["finalUrl"], "https://B.example/new?x=1");
        for broken in [
            "\n301 0 https://WWW.a.example/",
            "\n000 0 http://a.example/",
            "",
        ] {
            assert_eq!(page_answer(broken, false, &own), no_answer(), "{broken}");
        }
    }

    const TOKEN: &str = "xp_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    fn pin() -> String {
        vec!["0A"; 32].join(":")
    }

    #[test]
    fn requests_are_https_with_a_token_and_an_optional_pin() {
        let req = parse_request(&json!({
            "url": "https://Source.Example.com:2087/", "token": TOKEN, "tlsFingerprint": pin(),
        }))
        .unwrap();
        assert_eq!(req.base, "https://source.example.com:2087");
        assert_eq!((req.host.as_str(), req.port), ("source.example.com", 2087));
        assert_eq!(req.pin, Some(pin()));
        let plain = parse_request(
            &json!({ "url": "https://203.0.113.9", "token": TOKEN, "tlsFingerprint": null }),
        )
        .unwrap();
        assert_eq!(
            (plain.base.as_str(), plain.port),
            ("https://203.0.113.9", 443)
        );
        for bad in [
            json!({ "url": "http://source.example.com", "token": TOKEN }),
            json!({ "url": "https://u:p@source.example.com", "token": TOKEN }),
            json!({ "url": "https://source.example.com/?x=1", "token": TOKEN }),
            json!({ "url": "https://source.example.com", "token": "xp_short" }),
            json!({ "url": "https://source.example.com", "token": TOKEN, "tlsFingerprint": "aa:bb" }),
        ] {
            assert!(parse_request(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_token_is_only_in_the_configuration_on_stdin() {
        let req = parse_request(&json!({ "url": "https://source.example.com:2087", "token": TOKEN, "tlsFingerprint": pin() })).unwrap();
        let inventory = Call::Reply {
            method: "GET",
            path: INVENTORY_PATH,
            body: None,
        };
        let config = curl_config(&req, Some("c2hhMjU2"), &inventory);
        assert!(config.contains(&format!("header = \"Authorization: Bearer {TOKEN}\"")));
        assert!(
            config.contains(
                "url = \"https://source.example.com:2087/api/transfers/source/inventory\""
            )
        );
        assert!(config.contains("pinnedpubkey = \"sha256//c2hhMjU2\"\ninsecure\n"));
        assert!(config.contains("proto = \"=https\""));
        assert!(!config.contains("location") && !config.contains("request ="));
        let unpinned = curl_config(&req, None, &inventory);
        assert!(!unpinned.contains("insecure") && !unpinned.contains("pinnedpubkey"));
        let start = curl_config(
            &req,
            None,
            &Call::Reply {
                method: "POST",
                path: "/api/transfers/source/accounts/carol/package",
                body: None,
            },
        );
        assert!(start.contains("request = \"POST\"\n") && start.contains("data-binary = \"{}\"\n"));
        let artifact = "/api/transfers/source/accounts/carol/package/0b0e6f53-2f7e-4c5e-9a43-9e1c7c2b1f00/account.tar.gz";
        let download = curl_config(
            &req,
            None,
            &Call::Download {
                path: artifact,
                output: "/var/lib/xpanel/transfers/incoming/x/account.tar.gz.part",
                max_bytes: 4096,
                from: 1024,
            },
        );
        assert!(download.contains("continue-at = 1024\n"));
        assert!(
            download.contains(
                "output = \"/var/lib/xpanel/transfers/incoming/x/account.tar.gz.part\"\n"
            )
        );
        assert!(download.contains("max-filesize = 4096\n") && download.contains("\nfail\n"));
        assert!(!download.contains("write-out"));
    }

    #[test]
    fn an_interrupted_download_goes_on_and_a_refused_one_stops() {
        let http = |status: u16| format!("curl: (22) The requested URL returned error: {status}");
        assert_eq!(
            next_after(18, "transfer closed with 10 bytes remaining"),
            Next::Continue
        );
        assert_eq!(next_after(56, ""), Next::Continue);
        assert_eq!(next_after(22, &http(502)), Next::Continue);
        assert_eq!(next_after(22, &http(404)), Next::Stop);
        assert_eq!(next_after(90, ""), Next::Stop);
        assert_eq!(next_after(33, ""), Next::Restart);
    }

    #[test]
    fn only_the_transfer_source_routes_are_called() {
        let id = "0b0e6f53-2f7e-4c5e-9a43-9e1c7c2b1f00";
        let package = "/api/transfers/source/accounts/carol/package";
        assert!(is_source_path("GET", INVENTORY_PATH));
        assert!(is_source_path("POST", package));
        assert!(is_source_path("GET", &format!("{package}/{id}")));
        assert!(is_source_path("DELETE", &format!("{package}/{id}")));
        assert!(is_source_path(
            "GET",
            &format!("{package}/{id}/account.tar.gz")
        ));
        for (method, path) in [
            ("POST", INVENTORY_PATH.to_owned()),
            ("GET", package.to_owned()),
            ("POST", format!("{package}/{id}")),
            ("GET", format!("{package}/{id}/../../x")),
            ("GET", format!("{package}/{id}/home.tar.gz")),
            ("GET", format!("{package}/NOTAUUID")),
            ("GET", "/api/accounts".to_owned()),
            (
                "GET",
                "/api/transfers/source/accounts/Carol/package".to_owned(),
            ),
        ] {
            assert!(!is_source_path(method, &path), "{method} {path}");
        }
    }

    #[test]
    fn replies_and_certificates_are_parsed() {
        let out = format!("{{\"accounts\":[]}}{STATUS_MARK}200 application/json; charset=utf-8");
        assert_eq!(
            parse_reply(&out),
            Some((
                200,
                "application/json; charset=utf-8".to_owned(),
                "{\"accounts\":[]}".to_owned()
            ))
        );
        assert_eq!(parse_reply("no marker"), None);
        let der = b"certificate der bytes".to_vec();
        let text = format!(
            "depth=0 CN = x\n-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
            base64_encode(&der)
        );
        let blocks = pem_blocks(&text, "CERTIFICATE");
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0], der);
        let fp = cert_fingerprint(&der);
        assert!(is_tls_pin(&fp), "{fp}");
    }
    #[test]
    fn a_node_call_reaches_only_peer_routes_with_its_body_on_stdin() {
        assert!(is_node_peer_path("GET", "/api/server/nodes/peer/identity"));
        assert!(is_node_peer_path(
            "POST",
            "/api/server/nodes/peer/config/apply"
        ));
        assert!(!is_node_peer_path(
            "POST",
            "/api/server/nodes/peer/identity"
        ));
        assert!(is_node_peer_path("GET", "/api/server/nodes/peer/bans"));
        assert!(!is_node_peer_path("GET", "/api/server/nodes"));
        assert!(!is_node_peer_path("POST", "/api/server/nodes/peer/../link"));
        assert!(is_node_peer_path(
            "POST",
            "/api/server/nodes/peer/live/carol/freeze"
        ));
        assert!(is_node_peer_path(
            "POST",
            "/api/server/nodes/peer/live/carol/revert"
        ));
        for bad in [
            "/api/server/nodes/peer/live/carol/delete",
            "/api/server/nodes/peer/live/../x/freeze",
            "/api/server/nodes/peer/live/carol/freeze/x",
            "/api/server/nodes/peer/live/Carol!/cutover",
        ] {
            assert!(!is_node_peer_path("POST", bad), "{bad}");
        }
        assert!(!is_node_peer_path(
            "GET",
            "/api/server/nodes/peer/live/carol/freeze"
        ));
        let req = parse_request(&json!({ "url": "https://node.example.com:2087", "token": TOKEN, "tlsFingerprint": pin() })).unwrap();
        let config = curl_config(
            &req,
            Some("c2hhMjU2"),
            &Call::Reply {
                method: "POST",
                path: "/api/server/nodes/peer/join",
                body: Some(r#"{"token":"x\"y"}"#),
            },
        );
        assert!(
            config.contains(r#"data-binary = "{\"token\":\"x\\\"y\"}""#),
            "{config}"
        );
        assert!(config.contains("pinnedpubkey = \"sha256//c2hhMjU2\"\ninsecure\n"));
        assert_eq!(hex_fingerprint(b"x").len(), 64);
        assert_eq!(
            hex_fingerprint(b"x").to_uppercase(),
            cert_fingerprint(b"x").replace(':', "")
        );
    }

    #[tokio::test]
    async fn a_node_call_without_a_pin_or_off_the_peer_routes_sends_nothing() {
        let unpinned = json!({ "url": "https://node.example.com:2087", "token": TOKEN, "tlsFingerprint": null, "method": "GET", "path": "/api/server/nodes/peer/identity" });
        assert!(node_call(&unpinned).await.is_err());
        let off = json!({ "url": "https://node.example.com:2087", "token": TOKEN, "tlsFingerprint": pin(), "method": "GET", "path": "/api/server/nodes" });
        assert!(node_call(&off).await.is_err());
        let array = json!({ "url": "https://node.example.com:2087", "token": TOKEN, "tlsFingerprint": pin(), "method": "POST", "path": "/api/server/nodes/peer/pin", "payload": [] });
        assert!(node_call(&array).await.is_err());
    }
}
