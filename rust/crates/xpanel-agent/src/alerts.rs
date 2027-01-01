//! Alerts: the rule catalog applied to what the server records (`alerts::sources`), one alert per
//! fingerprint with its lifecycle (`alerts::engine`), and delivery to each recipient's channels by
//! local mail, Telegram, SMS, Slack, Discord, ntfy, a signed webhook or the notifications of a
//! browser (`alerts::web_push`), with quiet hours, an hourly limit, digests and retries
//! (`alerts::delivery`). The pass runs every minute (`alerts::pipeline`); the routes are in
//! `alerts::service`.
//!
//! HTTPS goes through curl with a fixed argv; the URL, headers and body travel in a config on its
//! standard input, so a bot token or signature never shows in the process list. Every address the
//! host name resolves to must be public, and curl is pinned to the checked address.

pub mod delivery;
pub mod engine;
pub mod message;
pub mod model;
pub mod pipeline;
pub mod service;
pub mod sources;
pub mod web_push;

use std::path::Path;

use serde_json::{Value, json};
use time::OffsetDateTime;
use xpanel_core::{ErrorCode, Locale, Result};

use crate::crypto_util::{Sha256, sha256_hex};
use crate::error::xpanel_err;
use crate::state_store::read_json_if_exists;
use xpanel_state::monitoring_alerts::https_target;

pub const ALERTS_INTERVAL_SECS: u64 = xpanel_state::monitoring_alerts::PIPELINE_EVERY_SECS;
pub const BACKOFF_SECS: [i64; 6] = [0, 30, 120, 300, 900, 1800];
pub const MAX_ATTEMPTS: u32 = BACKOFF_SECS.len() as u32;

pub(crate) fn notice_id(parts: &[&str]) -> String {
    let text = serde_json::to_string(parts).unwrap_or_default();
    format!("aln_{}", &sha256_hex(text.as_bytes())[..24])
}

/// The default language of the panel, which its own messages use.
pub(crate) fn panel_locale(server_dir: &Path) -> Locale {
    let saved = read_json_if_exists::<Value>(&server_dir.join("panel/languages.json"));
    match saved {
        Ok(Some(v)) if v["defaultLocale"] == Locale::Ar.as_str() => Locale::Ar,
        _ => Locale::En,
    }
}

pub(crate) fn in_panel_language(server_dir: &Path, subject: &str, text: &str) -> (String, String) {
    message::in_language(panel_locale(server_dir), subject, text)
}

/// A stable delivery error code and the HTTP status when one was received.
pub type SendError = (&'static str, Option<u16>);

/// How notices leave the host; tests replace it.
pub trait AlertTransport {
    /// Hands one message for one address to the local MTA.
    fn email(
        &self,
        to: &str,
        subject: &str,
        text: &str,
    ) -> impl Future<Output = std::result::Result<(), SendError>> + Send;
    /// POSTs over HTTPS and returns the HTTP status and the response body.
    fn post(
        &self,
        url: &str,
        body: &[u8],
        headers: &[(String, String)],
    ) -> impl Future<Output = std::result::Result<(u16, String), SendError>> + Send;
}

fn hmac_sha256_hex(key: &[u8], message: &[u8]) -> String {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        let mut h = Sha256::new();
        h.update(key);
        block[..32].copy_from_slice(&h.finalize());
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let (mut inner, mut outer) = (Sha256::new(), Sha256::new());
    inner.update(&block.map(|b| b ^ 0x36));
    inner.update(message);
    outer.update(&block.map(|b| b ^ 0x5c));
    outer.update(&inner.finalize());
    outer.finalize_hex()
}

/// `t=<unix>,v1=<hex hmac of "<unix>.<body>">`, as the webhook receivers verify.
pub fn webhook_signature(secret: &str, timestamp: i64, body: &str) -> Option<String> {
    (secret.len() >= 32).then(|| {
        format!(
            "t={timestamp},v1={}",
            hmac_sha256_hex(secret.as_bytes(), format!("{timestamp}.{body}").as_bytes())
        )
    })
}

/// Local mail through the MTA and HTTPS through curl pinned to a checked public address.
pub struct HostTransport<'a> {
    pub executor: &'a crate::executor::LinuxHostExecutor,
    pub sender: String,
}

/// A quoted curl config value: backslash and double quote escaped, nothing on a new line.
fn quoted(v: &str) -> String {
    let mut out = String::with_capacity(v.len() + 2);
    out.push('"');
    for c in v.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The only argv curl runs with: everything else, secrets included, is in the stdin config.
pub const CURL_ARGV: [&str; 4] = ["/usr/bin/curl", "-q", "--config", "-"];

/// One HTTPS request through curl, pinned to a checked public address.
pub struct HttpsRequest<'a> {
    pub method: &'a str,
    pub url: &'a str,
    pub headers: &'a [(String, String)],
    pub body: Option<&'a str>,
}

/// The curl config for `req` pinned to `address`; it carries every secret, so it goes on stdin.
pub fn curl_config(
    req: &HttpsRequest<'_>,
    host: &str,
    port: u16,
    address: std::net::IpAddr,
) -> String {
    curl_config_bounded(req, host, port, address, 10, 65_536)
}

/// [`curl_config`] with its own time limit in seconds and response size limit in bytes.
pub fn curl_config_bounded(
    req: &HttpsRequest<'_>,
    host: &str,
    port: u16,
    address: std::net::IpAddr,
    max_secs: u32,
    max_bytes: u64,
) -> String {
    let pinned = match address {
        std::net::IpAddr::V6(a) => format!("[{a}]"),
        std::net::IpAddr::V4(a) => a.to_string(),
    };
    let mut lines = vec![
        format!("url = {}", quoted(req.url)),
        format!("resolve = {}", quoted(&format!("{host}:{port}:{pinned}"))),
        "proto = \"=https\"".to_owned(),
        format!("request = {}", quoted(req.method)),
        format!("max-time = {max_secs}"),
        "max-redirs = 0".to_owned(),
        format!("max-filesize = {max_bytes}"),
        "silent".to_owned(),
        "user-agent = \"xPanel\"".to_owned(),
        "write-out = \"%{stderr}xpanel-status=%{http_code}\\n\"".to_owned(),
    ];
    lines.extend(
        req.headers
            .iter()
            .map(|(k, v)| format!("header = {}", quoted(&format!("{k}: {v}")))),
    );
    if let Some(body) = req.body {
        lines.push(format!("data-binary = {}", quoted(body)));
    }
    lines.join("\n") + "\n"
}

/// The curl config of a GET whose address the administrator chose, inside a private network or on
/// this server itself.
pub(crate) fn plain_curl_config(
    url: &str,
    headers: &[(String, String)],
    max_secs: u32,
    max_bytes: u64,
) -> String {
    let mut lines = vec![
        format!("url = {}", quoted(url)),
        "proto = \"=http,https\"".to_owned(),
        "noproxy = \"*\"".to_owned(),
        format!("max-time = {max_secs}"),
        "max-redirs = 0".to_owned(),
        format!("max-filesize = {max_bytes}"),
        "silent".to_owned(),
        "user-agent = \"xPanel\"".to_owned(),
        "write-out = \"%{stderr}xpanel-status=%{http_code}\\n\"".to_owned(),
    ];
    lines.extend(
        headers
            .iter()
            .map(|(k, v)| format!("header = {}", quoted(&format!("{k}: {v}")))),
    );
    lines.join("\n") + "\n"
}

/// Checks that every address of `host` is public and returns the one to pin.
pub async fn public_address(
    host: &str,
    port: u16,
) -> std::result::Result<std::net::IpAddr, SendError> {
    let found: Vec<std::net::IpAddr> = match host.parse::<std::net::IpAddr>() {
        Ok(ip) => vec![ip],
        Err(_) => tokio::net::lookup_host((host, port))
            .await
            .map_err(|_| ("unreachable", None))?
            .map(|a| a.ip())
            .collect(),
    };
    let first = *found.first().ok_or(("unreachable", None))?;
    if !found
        .iter()
        .all(|ip| xpanel_core::validation::is_public(*ip))
    {
        return Err(("address_not_public", None));
    }
    Ok(first)
}

/// Runs curl with the config on stdin and returns the HTTP status it reports and the body.
pub async fn curl_send(
    executor: &crate::executor::LinuxHostExecutor,
    config: &str,
) -> std::result::Result<(u16, String), SendError> {
    let argv = CURL_ARGV.map(str::to_owned);
    let res = executor
        .run_command_input(&argv, None, Some(config.as_bytes()))
        .await
        .map_err(|_| ("unreachable", None))?;
    let status = res
        .stderr
        .lines()
        .find_map(|l| l.strip_prefix("xpanel-status="))
        .and_then(|s| s.trim().parse::<u16>().ok())
        .filter(|s| *s > 0);
    match (status, res.code) {
        (Some(s), _) => Ok((s, res.stdout)),
        (None, 28) => Err(("timed_out", None)),
        (None, 7) => Err(("refused", None)),
        _ => Err(("unreachable", None)),
    }
}

/// GETs `url` with curl pinned to a checked public address, within `max_secs` and `max_bytes`.
pub async fn https_get_bounded(
    executor: &crate::executor::LinuxHostExecutor,
    url: &str,
    max_secs: u32,
    max_bytes: u64,
) -> std::result::Result<(u16, String), SendError> {
    let (host, port) = https_target(url).ok_or(("address_not_public", None))?;
    let address = public_address(&host, port).await?;
    let req = HttpsRequest {
        method: "GET",
        url,
        headers: &[],
        body: None,
    };
    curl_send(
        executor,
        &curl_config_bounded(&req, &host, port, address, max_secs, max_bytes),
    )
    .await
}

/// Sends `req` with curl and returns the HTTP status and the response body.
pub async fn https_request(
    executor: &crate::executor::LinuxHostExecutor,
    req: &HttpsRequest<'_>,
) -> std::result::Result<(u16, String), SendError> {
    let (host, port) = https_target(req.url).ok_or(("address_not_public", None))?;
    let address = public_address(&host, port).await?;
    curl_send(executor, &curl_config(req, &host, port, address)).await
}

impl AlertTransport for HostTransport<'_> {
    async fn email(
        &self,
        to: &str,
        subject: &str,
        text: &str,
    ) -> std::result::Result<(), SendError> {
        crate::schedulers::send_alert(self.executor, &self.sender, to, subject, text)
            .await
            .map_err(|e| match e.code {
                ErrorCode::Validation => ("invalid_address", None),
                _ => ("mail_refused", None),
            })
    }

    async fn post(
        &self,
        url: &str,
        body: &[u8],
        headers: &[(String, String)],
    ) -> std::result::Result<(u16, String), SendError> {
        // curl reads its config as text, so a body that is not text comes to it in a file.
        let folder;
        let file;
        let body = match std::str::from_utf8(body) {
            Ok(text) if !text.contains('\0') => text,
            _ => {
                folder =
                    crate::host_call::scratch("alert-push").map_err(|_| ("unreachable", None))?;
                let path = folder.0.join("body");
                std::fs::write(&path, body).map_err(|_| ("unreachable", None))?;
                file = format!("@{}", path.display());
                &file
            }
        };
        let req = HttpsRequest {
            method: "POST",
            url,
            headers,
            body: Some(body),
        };
        https_request(self.executor, &req).await
    }
}

/// The server name alerts carry, from the saved hostname; mail comes from `xpanel@<name>`.
pub(crate) fn server_name(st: &crate::routes::AgentAppState) -> String {
    st.store
        .get_server_settings()
        .ok()
        .flatten()
        .map(|s| s.hostname.to_ascii_lowercase())
        .filter(|h| {
            h.contains('.')
                && h.len() <= 253
                && h.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        })
        .unwrap_or_else(|| "localhost".to_owned())
}

/// The panel as its alert messages name it: its server, its language, where it opens and the key
/// that signs browser notifications.
pub struct Panel {
    pub server: String,
    pub locale: Locale,
    /// `https://<name>:<port>` of xWHM and of xPanel, `None` without a name.
    pub xwhm: Option<String>,
    pub xpanel: Option<String>,
    pub push_key: Option<web_push::PushKey>,
}

impl Panel {
    pub(crate) fn of_host(root: &Path, server: String) -> Self {
        let (xwhm, xpanel) = crate::panel_binding::panel_links();
        Self {
            server,
            locale: panel_locale(&root.join(xpanel_state::paths::SERVER_DIR)),
            xwhm,
            xpanel,
            push_key: web_push::PushKey::read(root).unwrap_or_else(|e| {
                tracing::warn!(error = %e.message, "browser notifications have no key");
                None
            }),
        }
    }

    /// The panel an owner signs in to and its page of alerts there.
    pub(crate) fn alerts_page(&self, owner: &model::Owner) -> (Option<&str>, &'static str) {
        if owner.is_account() {
            (self.xpanel.as_deref(), "/alerts")
        } else {
            (self.xwhm.as_deref(), "/whm/monitoring/alerts")
        }
    }
}

pub(crate) fn host_transport(st: &crate::routes::AgentAppState) -> (HostTransport<'_>, String) {
    let server = server_name(st);
    let transport = HostTransport {
        executor: &st.executor,
        sender: sender_of(&server),
    };
    (transport, server)
}

/// The panel's own sender address on `server`.
fn sender_of(server: &str) -> String {
    if server.contains('.') {
        format!("xpanel@{server}")
    } else {
        "xpanel@localhost.localdomain".to_owned()
    }
}

/// `POST /host/resellers/email`: one plain-text message per recipient from the panel sender,
/// so no recipient sees another's address. A refused hand-off fails only its own recipient.
pub async fn send_reseller_email(
    st: &crate::routes::AgentAppState,
    body: &serde_json::Value,
) -> Result<serde_json::Value> {
    let subject = body["subject"].as_str().unwrap_or_default();
    let text = body["text"].as_str().unwrap_or_default();
    let recipients = body["recipients"].as_array().cloned().unwrap_or_default();
    if subject.trim().is_empty() || text.trim().is_empty() || recipients.is_empty() {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "subject, text and recipients are required",
        ));
    }
    let sender = sender_of(&server_name(st));
    let (mut sent, mut failed) = (Vec::new(), Vec::new());
    for r in &recipients {
        let username = r["username"].as_str().unwrap_or_default();
        let to = r["to"].as_str().unwrap_or_default();
        match crate::schedulers::send_alert(&st.executor, &sender, to, subject, text).await {
            Ok(()) => sent.push(username.to_owned()),
            Err(e) => failed.push(serde_json::json!({
                "username": username,
                "error": if e.code == ErrorCode::Validation { "invalid_address" } else { "unreachable" },
            })),
        }
    }
    Ok(serde_json::json!({ "sent": sent, "failed": failed }))
}

/// One pass on the host; `force_conditions` evaluates the condition sources now.
pub async fn tick(st: &crate::routes::AgentAppState, force_conditions: bool) -> Result<String> {
    let full = keep_disk_room(st).await.unwrap_or_else(|e| {
        tracing::warn!(error = %e.message, "the room for a full disk was not kept");
        false
    });
    let (transport, server) = host_transport(st);
    pipeline::run(
        st,
        &transport,
        &Panel::of_host(st.store.root_dir(), server),
        // The room given back is there for this alert, so its check does not wait for its turn.
        force_conditions || full,
        OffsetDateTime::now_utc(),
    )
    .await
}

/// Keeps the room for a full disk, on the disk and inside the database; `true` when the disk is
/// full and the room was given back now.
async fn keep_disk_room(st: &crate::routes::AgentAppState) -> Result<bool> {
    let unread = |e: std::io::Error| {
        crate::error::xpanel_err(xpanel_core::ErrorCode::ServiceUnavailable, e.to_string())
    };
    let dir = std::path::Path::new(crate::DEFAULT_CONTROL_DB_PATH)
        .parent()
        .expect("the control database lies in a folder");
    let free = crate::disk_room::free_bytes(dir).map_err(unread)?;
    if crate::disk_room::spare(free) {
        st.db.keep_room().await?;
    }
    crate::disk_room::tick(dir, free).map_err(unread)
}

/// Mails one message to the server's administrator address through the local MTA.
pub async fn admin_mail(
    st: &crate::routes::AgentAppState,
    subject: &str,
    text: &str,
) -> Result<Value> {
    let to = st
        .store
        .get_server_settings()?
        .and_then(|s| s.admin_email)
        .filter(|e| !e.is_empty());
    let Some(to) = to else {
        let mut err = crate::error::xpanel_err(
            xpanel_core::ErrorCode::PreconditionFailed,
            "the server has no administrator address",
        );
        err.detail
            .insert("reason".to_owned(), json!("contact_unavailable"));
        err.detail.insert("stateChanged".to_owned(), json!(false));
        return Err(err);
    };
    let (transport, _) = host_transport(st);
    crate::schedulers::send_alert(&st.executor, &transport.sender, &to, subject, text).await?;
    Ok(json!({ "sentTo": to }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_mail_follows_the_default_language_of_the_panel() {
        let dir = crate::test_dir::TestDir::new("mail-language");
        let subject = "[xPanel] Test message from h.example.test";
        let text =
            "This is a test message from xPanel on h.example.test, sent 2026-12-16 10:00 UTC.\n";
        let say = || in_panel_language(&dir, subject, text);
        assert_eq!(say(), (subject.to_owned(), text.to_owned()));
        std::fs::create_dir_all(dir.join("panel")).unwrap();
        std::fs::write(
            dir.join("panel/languages.json"),
            r#"{"defaultLocale":"ar"}"#,
        )
        .unwrap();
        let (subject, text) = say();
        assert!(
            subject.starts_with("[xPanel] ") && !subject.contains("Test message"),
            "{subject}"
        );
        assert!(text.contains("2026-12-16 10:00 UTC"), "{text}");
        assert!(!text.starts_with("This"), "{text}");
        // What is not one of the panel's own messages stays as it was written.
        assert_eq!(
            in_panel_language(&dir, "Mine", "a\nb\n"),
            ("Mine".into(), "a\nb\n".into())
        );
    }

    #[test]
    fn https_posts_carry_secrets_only_in_the_stdin_config() {
        // RFC 4231 test case 2.
        assert_eq!(
            hmac_sha256_hex(b"Jefe", b"what do ya want for nothing?"),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        assert!(webhook_signature("short", 1, "{}").is_none());
        assert_eq!(
            xpanel_state::integrations::https_host("https://api.telegram.org/bot1:x/sendMessage"),
            Some(("api.telegram.org".to_owned(), 443))
        );
        assert_eq!(
            xpanel_state::integrations::https_host("https://[2001:db8::1]:8443/x"),
            Some(("2001:db8::1".to_owned(), 8443))
        );
        for bad in [
            "http://a.example/x",
            "https://u:p@a.example/",
            "https://a.example/#x",
            "https://a.example/\nx",
        ] {
            assert!(
                xpanel_state::integrations::https_host(bad).is_none(),
                "{bad}"
            );
        }
        let config = curl_config(
            &HttpsRequest {
                method: "POST",
                url: "https://api.telegram.org/bot123:SECRET/sendMessage",
                headers: &[("content-type".to_owned(), "application/json".to_owned())],
                body: Some(r#"{"text":"a \"b\" \\ c"}"#),
            },
            "api.telegram.org",
            443,
            "149.154.167.220".parse().unwrap(),
        );
        assert!(config.contains("url = \"https://api.telegram.org/bot123:SECRET/sendMessage\"\n"));
        assert!(config.contains("resolve = \"api.telegram.org:443:149.154.167.220\"\n"));
        assert!(config.contains(r#"data-binary = "{\"text\":\"a \\\"b\\\" \\\\ c\"}""#));
        assert!(config.contains("max-redirs = 0") && config.contains("proto = \"=https\""));
        assert!(config.contains("request = \"POST\""));
        let read = curl_config(
            &HttpsRequest {
                method: "GET",
                url: "https://api.example/x",
                headers: &[],
                body: None,
            },
            "api.example",
            443,
            "192.0.2.1".parse().unwrap(),
        );
        assert!(read.contains("request = \"GET\"") && !read.contains("data-binary"));
    }
}
