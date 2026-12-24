//! frp tunnels: a server that offers ports of this host to machines behind a router, and a client
//! that offers local ports through another frp server. The release is pinned by its digest, and
//! the tokens live only in root-owned files.

use std::path::Path;
use std::sync::Arc;

use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};
use xpanel_state::paths::server_file;

use crate::error::xpanel_err_detail;
use crate::executor::HostAction;
use crate::host_call::{
    self as call, HostCall, argv, invalid, new_id, refused, revision, run, saved, unit_log,
    unit_view,
};
use crate::host_daemons::{is_unit_word, switch_daemon};
use crate::ports::now_iso_millis_utc;
use crate::reconciler::RenderedConfigFile;
use crate::routes::AgentAppState;
use crate::state_store::read_json_if_exists;

const FILE: &str = "frp.json";
const VERSION: &str = "0.71.1";
const CONFIG_DIR: &str = "/etc/xpanel/frp";
const ARCHIVE: &str = "/var/lib/xpanel/frp.tar.gz";
const ARCHIVE_MAX: u64 = 64 * 1024 * 1024;
const BIN_DIR: &str = "/usr/local/bin";
const SERVER_UNIT: &str = "xpanel-frps.service";
const CLIENT_UNIT: &str = "xpanel-frpc.service";
const TUNNELS_MAX: usize = 50;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Server {
    enabled: bool,
    bind_port: u16,
    token: String,
    port_min: u16,
    port_max: u16,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Client {
    enabled: bool,
    server_addr: String,
    server_port: u16,
    token: String,
    proxies: Vec<Tunnel>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Tunnel {
    id: String,
    name: String,
    local_port: u16,
    remote_port: u16,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Frp {
    server: Server,
    client: Client,
}

impl Default for Frp {
    fn default() -> Self {
        Self {
            server: Server {
                enabled: false,
                bind_port: 7000,
                token: String::new(),
                port_min: 7100,
                port_max: 7199,
            },
            client: Client {
                enabled: false,
                server_addr: String::new(),
                server_port: 7000,
                token: String::new(),
                proxies: Vec::new(),
            },
        }
    }
}

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    Router::new()
        .route(
            "/host/frp-server",
            call::get(server_view).merge(call::put(server_save)),
        )
        .route(
            "/host/frp-client",
            call::get(client_view).merge(call::put(client_save)),
        )
        .route(
            "/host/frp-server/log",
            call::get(|op: HostCall| async move { unit_log(&op.state, SERVER_UNIT).await }),
        )
        .route(
            "/host/frp-client/log",
            call::get(|op: HostCall| async move { unit_log(&op.state, CLIENT_UNIT).await }),
        )
        .route(
            "/host/frp-tunnels",
            call::get(tunnels_view).merge(call::post(tunnel_save)),
        )
        .route(
            "/host/frp-tunnels/{id}",
            call::put(tunnel_save).merge(call::delete(tunnel_remove)),
        )
        .route("/host/frp-install", call::post(install))
}

fn load(op: &HostCall) -> Result<Frp> {
    Ok(saved(&op.state, FILE)?.unwrap_or_default())
}

fn installed() -> bool {
    ["frps", "frpc"]
        .iter()
        .all(|name| Path::new(BIN_DIR).join(name).is_file())
}

fn check(next: &Frp) -> Result<()> {
    let token = |token: &str| {
        token.len() <= 128
            && token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    };
    let Frp { server, client } = next;
    let length = if server.enabled { 16 } else { 0 };
    if !token(&server.token) || !token(&client.token) || server.token.len() < length {
        return Err(invalid(
            "frp_token",
            "a token has 16 to 128 letters, digits, hyphens or underscores",
        ));
    }
    let range = server.port_min..=server.port_max;
    if server.bind_port < 1024
        || server.port_min < 1024
        || range.is_empty()
        || server.port_max - server.port_min >= 1000
        || range.contains(&server.bind_port)
    {
        return Err(invalid(
            "frp_ports",
            "the tunnel ports are up to 1000 ports from 1024 up, without the service port",
        ));
    }
    let address = !client.server_addr.is_empty()
        && client.server_addr.len() <= 253
        && client
            .server_addr
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b':' | b'-'));
    if client.enabled && (!address || client.token.is_empty() || client.server_port == 0) {
        return Err(invalid(
            "frp_address",
            "the client needs the address, port and token of an frp server",
        ));
    }
    if client.proxies.len() > TUNNELS_MAX {
        return Err(refused(
            ErrorCode::Conflict,
            "list_full",
            "the list is full",
        ));
    }
    for (at, tunnel) in client.proxies.iter().enumerate() {
        if !is_unit_word(&tunnel.name) || tunnel.local_port == 0 || tunnel.remote_port == 0 {
            return Err(invalid(
                "frp_tunnel",
                "a tunnel needs a name of lowercase letters, digits or hyphens and two ports",
            ));
        }
        if client.proxies[..at].iter().any(|t| t.name == tunnel.name) {
            return Err(refused(
                ErrorCode::Conflict,
                "name_taken",
                "another entry already has this name",
            ));
        }
    }
    Ok(())
}

/// Every text in here was checked to hold no quote, backslash or control character.
fn server_config(server: &Server) -> String {
    format!(
        "bindPort = {}\nauth.method = \"token\"\nauth.token = \"{}\"\n\
         allowPorts = [{{ start = {}, end = {} }}]\nlog.to = \"console\"\n",
        server.bind_port, server.token, server.port_min, server.port_max
    )
}

fn client_config(client: &Client) -> String {
    let mut text = format!(
        "serverAddr = \"{}\"\nserverPort = {}\nauth.method = \"token\"\nauth.token = \"{}\"\n\
         log.to = \"console\"\n",
        client.server_addr, client.server_port, client.token
    );
    for tunnel in &client.proxies {
        text.push_str(&format!(
            "\n[[proxies]]\nname = \"{}\"\ntype = \"tcp\"\nlocalIP = \"127.0.0.1\"\n\
             localPort = {}\nremotePort = {}\n",
            tunnel.name, tunnel.local_port, tunnel.remote_port
        ));
    }
    text
}

/// The unit and root-only configuration of each side that is on.
pub(crate) fn append_generation(
    root: &Path,
    os_prof: &xpanel_os::XpanelOsProfile,
    files: &mut Vec<RenderedConfigFile>,
    pre_actions: &mut Vec<HostAction>,
    post_actions: &mut Vec<HostAction>,
) -> Result<bool> {
    let saved: Option<Frp> = read_json_if_exists(&root.join(server_file(FILE)))?;
    let Frp { server, client } = saved.unwrap_or_default();
    if !server.enabled && !client.enabled {
        return Ok(false);
    }
    pre_actions.push(HostAction::EnsureDir {
        path: CONFIG_DIR.to_owned(),
        mode: 0o700,
        owner: "root".to_owned(),
        group: "root".to_owned(),
    });
    let sides = [
        (server.enabled, SERVER_UNIT, "frps", server_config(&server)),
        (client.enabled, CLIENT_UNIT, "frpc", client_config(&client)),
    ];
    for (_, unit, program, config) in sides.into_iter().filter(|side| side.0) {
        let path = format!("{CONFIG_DIR}/{program}.toml");
        let (config_lines, config_path) =
            crate::compiler::unit_config(os_prof, program, "frp.toml", &path);
        let service = format!(
            "# Managed by xPanel — {program}\n\
             [Unit]\n\
             Description=xPanel {program} tunnels\n\
             After=network-online.target\n\
             Wants=network-online.target\n\n\
             [Service]\n\
             Type=simple\n\
             DynamicUser=yes\n\
             {config_lines}\n\
             ExecStart={BIN_DIR}/{program} -c {config_path}\n\
             Restart=on-failure\n\
             RestartSec=5\n\
             NoNewPrivileges=yes\n\
             ProtectSystem=strict\n\
             ProtectHome=yes\n\
             PrivateTmp=yes\n\n\
             [Install]\n\
             WantedBy=multi-user.target\n"
        );
        for (path, content, mode) in [
            (path, config, 0o600),
            (format!("/etc/systemd/system/{unit}"), service, 0o644),
        ] {
            files.push(RenderedConfigFile {
                path,
                content,
                mode,
                owner: "root".to_owned(),
                group: "root".to_owned(),
            });
        }
        post_actions.extend(switch_daemon(unit.to_owned(), true));
    }
    Ok(true)
}

/// Saves, applies, and restarts the side that changed, which reads its file only at start.
async fn change(op: &HostCall, next: Frp, unit: &str) -> Result<String> {
    let previous = load(op)?;
    op.require_revision(&revision(&previous))?;
    check(&next)?;
    if (next.server.enabled || next.client.enabled) && !installed() {
        return Err(refused(
            ErrorCode::PreconditionFailed,
            "frp_not_installed",
            "install frp on this server first",
        ));
    }
    op.save_and_apply(FILE, &previous, &next).await?;
    let on = if unit == SERVER_UNIT {
        next.server.enabled
    } else {
        next.client.enabled
    };
    if on {
        let restart = argv(["/usr/bin/systemctl", "restart", "--", unit]);
        let failed = "the service manager refused this action";
        run(&op.state, restart, failed).await?;
    }
    Ok(revision(&next))
}

/// The saved settings without a token; the page only learns whether one is saved.
fn public(all: &Frp, side: &str) -> Value {
    let mut policy = json!(all)[side].take();
    let token = policy["token"].take();
    policy["token"] = json!("");
    policy["tokenSet"] = json!(token.as_str().is_some_and(|t| !t.is_empty()));
    policy
}

async fn side_view(op: &HostCall, side: &str, unit: &str) -> Result<Value> {
    let all = load(op)?;
    Ok(json!({
        "revision": revision(&all),
        "policy": public(&all, side),
        "installed": installed(),
        "version": VERSION,
        "observed": unit_view(&op.state, unit).await?,
        "observedAt": now_iso_millis_utc(),
    }))
}

async fn server_view(op: HostCall) -> Result<Value> {
    side_view(&op, "server", SERVER_UNIT).await
}

async fn client_view(op: HostCall) -> Result<Value> {
    side_view(&op, "client", CLIENT_UNIT).await
}

/// The sent settings over the saved ones; an empty token keeps the saved one.
fn merged<T: Serialize + serde::de::DeserializeOwned>(previous: &T, sent: &Value) -> Result<T> {
    let mut fields = json!(previous);
    if let (Some(fields), Some(sent)) = (fields.as_object_mut(), sent.as_object()) {
        for (name, value) in sent {
            let keeps = name == "token" && value.as_str().is_none_or(str::is_empty);
            if fields.contains_key(name) && name != "proxies" && !keeps {
                fields.insert(name.clone(), value.clone());
            }
        }
    }
    serde_json::from_value(fields).map_err(|_| {
        invalid(
            "settings_invalid",
            "these settings are not complete or not valid",
        )
    })
}

async fn server_save(op: HostCall) -> Result<Value> {
    let mut next = load(&op)?;
    next.server = merged(&next.server, &op.body["policy"])?;
    change(&op, next, SERVER_UNIT).await?;
    side_view(&op, "server", SERVER_UNIT).await
}

async fn client_save(op: HostCall) -> Result<Value> {
    let mut next = load(&op)?;
    next.client = merged(&next.client, &op.body["policy"])?;
    change(&op, next, CLIENT_UNIT).await?;
    side_view(&op, "client", CLIENT_UNIT).await
}

async fn tunnels_view(op: HostCall) -> Result<Value> {
    let all = load(&op)?;
    Ok(json!({
        "revision": revision(&all),
        "rows": all.client.proxies,
        "clientEnabled": all.client.enabled,
    }))
}

async fn tunnel_save(op: HostCall) -> Result<Value> {
    let mut next = load(&op)?;
    let port = |name: &str| {
        let sent = op.body[name].as_u64().and_then(|p| u16::try_from(p).ok());
        sent.unwrap_or(0)
    };
    let known = op.param("id");
    let tunnel = Tunnel {
        id: if known.is_empty() {
            new_id()
        } else {
            known.to_owned()
        },
        name: op.body["name"].as_str().unwrap_or("").trim().to_owned(),
        local_port: port("localPort"),
        remote_port: port("remotePort"),
    };
    let id = tunnel.id.clone();
    match next.client.proxies.iter_mut().find(|t| t.id == id) {
        Some(row) => *row = tunnel,
        None if known.is_empty() => next.client.proxies.push(tunnel),
        None => return Err(unknown()),
    }
    let revision = change(&op, next, CLIENT_UNIT).await?;
    Ok(json!({ "id": id, "revision": revision }))
}

async fn tunnel_remove(op: HostCall) -> Result<Value> {
    let mut next = load(&op)?;
    let before = next.client.proxies.len();
    next.client.proxies.retain(|t| t.id != op.param("id"));
    if next.client.proxies.len() == before {
        return Err(unknown());
    }
    let revision = change(&op, next, CLIENT_UNIT).await?;
    Ok(json!({ "revision": revision }))
}

fn unknown() -> xpanel_core::XpanelError {
    refused(
        ErrorCode::NotFound,
        "entry_unknown",
        "this entry no longer exists",
    )
}

/// The name of the reviewed release for this processor and its SHA-256.
fn release() -> Result<(String, &'static str)> {
    let (arch, digest) = match std::env::consts::ARCH {
        "x86_64" => (
            "amd64",
            "1d9875210972a5d1a62b2dc4c48df45ab0af05d3ca1b5e494a014428259df803",
        ),
        "aarch64" => (
            "arm64",
            "8edf590b0c396fa42f9c147121a76af83cfc2002b08f5aef0ea1008c43482019",
        ),
        _ => {
            return Err(refused(
                ErrorCode::PreconditionFailed,
                "frp_processor",
                "no reviewed frp build exists for this processor",
            ));
        }
    };
    Ok((format!("frp_{VERSION}_linux_{arch}"), digest))
}

async fn install(op: HostCall) -> Result<Value> {
    let (name, digest) = release()?;
    let url = format!("https://github.com/fatedier/frp/releases/download/v{VERSION}/{name}.tar.gz");
    let result = fetch_release(&op, &url, &name, digest).await;
    let _ = std::fs::remove_file(ARCHIVE);
    result?;
    Ok(json!({ "installed": installed(), "version": VERSION }))
}

async fn fetch_release(op: &HostCall, url: &str, name: &str, digest: &str) -> Result<()> {
    let max = ARCHIVE_MAX.to_string();
    let download = argv([
        "/usr/bin/curl",
        "-q",
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--proto",
        "=https",
        "--max-time",
        "120",
        "--max-filesize",
        &max,
        "--output",
        ARCHIVE,
        "--",
        url,
    ]);
    let host = crate::executor::LinuxHostExecutor::with_limits(130_000, 4096);
    let done = host.run_command(&download).await?;
    if !done.ok {
        return Err(xpanel_err_detail(
            ErrorCode::ServiceUnavailable,
            "the frp release could not be downloaded",
            &[("output", json!(done.stderr.trim()))],
        ));
    }
    let bytes = std::fs::read(ARCHIVE).map_err(|e| {
        xpanel_err_detail(
            ErrorCode::ServiceUnavailable,
            "the frp release could not be downloaded",
            &[("output", json!(e.to_string()))],
        )
    })?;
    if crate::crypto_util::sha256_hex(&bytes) != digest {
        return Err(refused(
            ErrorCode::PreconditionFailed,
            "frp_digest",
            "the frp release does not match its reviewed digest",
        ));
    }
    let unpack = argv([
        "/usr/bin/tar",
        "--extract",
        "--gzip",
        &format!("--file={ARCHIVE}"),
        &format!("--directory={BIN_DIR}"),
        "--strip-components=1",
        "--no-same-owner",
        "--",
        &format!("{name}/frps"),
        &format!("{name}/frpc"),
    ]);
    let failed = "the frp release could not be unpacked";
    run(&op.state, unpack, failed).await.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_token_stays_and_never_leaves() {
        let mut all = Frp::default();
        all.server.token = "abcdefghijklmnop".to_owned();
        let sent = json!({ "enabled": true, "bindPort": 7001, "token": "" });
        let next: Server = merged(&all.server, &sent).unwrap();
        assert!(next.enabled && next.bind_port == 7001 && next.token == all.server.token);
        let shown = public(&all, "server");
        assert_eq!(
            (&shown["token"], &shown["tokenSet"]),
            (&json!(""), &json!(true))
        );
        assert!(!shown.to_string().contains("abcdefghijklmnop"));
    }

    #[test]
    fn an_open_server_or_a_range_over_its_own_port_is_refused() {
        let mut all = Frp::default();
        check(&all).unwrap();
        all.server.enabled = true;
        assert!(check(&all).is_err(), "no token");
        all.server.token = "abcdefghijklmnop".to_owned();
        check(&all).unwrap();
        all.server.port_min = 6999;
        assert!(check(&all).is_err(), "service port in the range");
    }
}
