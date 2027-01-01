//! Linked server nodes. Two xPanel servers link to each other: each side issues the other a
//! narrow API token (`nodes:read`, `nodes:write`) and pins the other's
//! management certificate, so every call proves both ends: the pin the callee, the token the
//! caller. The links are `server/managed-nodes.json`; the tokens the peers issued us are
//! sealed with the server secret in `server/node-credentials.json` (mode 0600) and only
//! travel, unsealed for one request, to the host agent, which sends them over the pinned channel
//! (`xpanel_agent::transfer_source::node_call`). No answer carries a token or a token id; the
//! only value root ever sees is the link code, a 30-minute token that can do nothing but `join`.

use std::collections::BTreeMap;
use std::sync::Mutex;

use axum::http::Method;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Sha256;
use xpanel_core::{AuditOutcome, ErrorCode, Result, XpanelError};
use xpanel_state::StateStore;

use crate::AppState;
use crate::routes::{ApiError, CallerContext};
use crate::session::{format_ms_iso, now_ms, parse_iso_ms};

const PATH: &str = "managed-nodes.json";
const SECRETS: &str = "node-credentials.json";
/// This server's id from before the first change of the server secret; without one it is derived.
const OWN_ID: &str = "node-id.json";
const SEAL_PURPOSE: &str = "node-link-token-seal";
const MAX_NODES: usize = 64;
const MAX_INVITATIONS: usize = 8;
const INVITATION_MS: i64 = 30 * 60_000;
const LINK_TOKEN_MS: i64 = 365 * 86_400_000;
/// How often a renewed management certificate is looked for.
pub const PIN_WATCH_SECS: u64 = 6 * 60 * 60;
const CODE_PREFIX: &str = "xpn1.";
pub const IDENTITY_PATH: &str = "/api/server/nodes/peer/identity";
const JOIN_PATH: &str = "/api/server/nodes/peer/join";
const PIN_PATH: &str = "/api/server/nodes/peer/pin";
const UNLINK_PATH: &str = "/api/server/nodes/peer/unlink";
/// Link and invitation tokens reach the peer routes only (`/api/server/nodes/peer/*`); reading
/// the accounts of a transfer needs a migration grant (`crate::migration_grants`).
const SCOPES: [&str; 2] = ["nodes:read", "nodes:write"];
const ROLES: [&str; 5] = ["web", "dns", "mail", "db", "all"];
const NODE_KEYS: [&str; 9] = [
    "fingerprint",
    "hostname",
    "id",
    "inboundTokenId",
    "label",
    "linkedAt",
    "port",
    "role",
    "version",
];

type Api<T> = std::result::Result<T, ApiError>;

/// One read-modify-write of the links and their credentials at a time.
static LOCK: Mutex<()> = Mutex::new(());

/// Every refusal here leaves the saved links unchanged.
pub(crate) fn refuse(code: ErrorCode, message: &str, reason: Option<&str>) -> XpanelError {
    let mut detail = BTreeMap::from([("stateChanged".to_owned(), json!(false))]);
    if let Some(r) = reason {
        detail.insert("reason".to_owned(), json!(r));
    }
    XpanelError::with_detail(code, message, detail)
}

pub(crate) fn api(code: ErrorCode, message: &str, reason: Option<&str>) -> ApiError {
    ApiError::from_xpanel(refuse(code, message, reason))
}

fn invalid(message: &str) -> XpanelError {
    refuse(ErrorCode::Validation, message, None)
}

/// The stable reason a refusal carries, for the audit trail and the verify answer.
pub fn reason_of(e: &ApiError) -> String {
    e.detail
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("node_unreachable")
        .to_owned()
}

pub fn is_node_id(v: &str) -> bool {
    v.len() == 21
        && v.starts_with("node_")
        && v[5..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_label(v: &str) -> bool {
    let mut chars = v.chars();
    chars.next().is_some_and(char::is_alphanumeric)
        && v.chars().count() <= 64
        && chars.all(|c| c.is_alphanumeric() || matches!(c, ' ' | '.' | '_' | '-'))
}

pub fn is_hex64(v: &str) -> bool {
    v.len() == 64
        && v.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_hostname(v: &str) -> bool {
    v.len() <= 253
        && v.split('.').count() >= 2
        && v.split('.').all(|l| {
            (1..=63).contains(&l.len())
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn is_version(v: &str) -> bool {
    let core = v.split(['-', '+']).next().unwrap_or("");
    let parts: Vec<&str> = core.split('.').collect();
    v.len() <= 60
        && parts.len() == 3
        && parts
            .iter()
            .all(|p| (1..=6).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit()))
}

fn is_stamp(v: &str) -> bool {
    v.len() == 24
        && v.ends_with('Z')
        && time::OffsetDateTime::parse(v, &time::format_description::well_known::Rfc3339).is_ok()
}

fn is_uuid(v: &str) -> bool {
    uuid::Uuid::parse_str(v).is_ok_and(|u| u.hyphenated().to_string() == v)
}

/// An xPanel API token: `xp_` and 43 base64url characters.
pub fn is_token(v: &str) -> bool {
    v.strip_prefix("xp_").is_some_and(|rest| {
        rest.len() == 43
            && rest
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    })
}

fn is_port(v: &Value) -> Option<u16> {
    v.as_u64()
        .filter(|p| (1..=65535).contains(p))
        .and_then(|p| u16::try_from(p).ok())
}

/// Upper-case colon-separated hex, the form the pinned channel compares.
pub fn colon_fingerprint(hex: &str) -> String {
    hex.as_bytes()
        .chunks(2)
        .map(|c| String::from_utf8_lossy(c).to_uppercase())
        .collect::<Vec<_>>()
        .join(":")
}

/// This server's node id, the one its linked servers know: derived from the server secret, and kept
/// as it was when that secret is changed.
pub fn self_id(store: &StateStore, server_secret: &str) -> Result<String> {
    let kept = store.server_settings().read_if_exists::<String>(OWN_ID)?;
    Ok(kept
        .filter(|id| is_node_id(id))
        .unwrap_or_else(|| derived_id(server_secret)))
}

/// Keeps the id this server has under `old_secret`.
pub fn keep_id(store: &StateStore, old_secret: &str) -> Result<()> {
    let id = self_id(store, old_secret)?;
    store.server_settings().write_json(OWN_ID, &id)
}

fn derived_id(server_secret: &str) -> String {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(server_secret.as_bytes())
        .expect("HMAC accepts any key length");
    mac.update(b"xpanel-node-id");
    format!("node_{}", &hex::encode(mac.finalize().into_bytes())[..16])
}

// ---- Identity and link codes -------------------------------------------------------------------

/// What a peer needs to reach and pin a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub id: String,
    pub hostname: String,
    pub port: u16,
    pub fingerprint: String,
    pub version: String,
}

impl Identity {
    pub fn to_json(&self) -> Value {
        json!({ "id": self.id, "hostname": self.hostname, "port": self.port,
                "fingerprint": self.fingerprint, "version": self.version })
    }
}

/// A peer's identity, checked strictly: exactly its five fields, each in its form.
pub fn parse_identity(v: &Value) -> Result<Identity> {
    let bad = || {
        refuse(
            ErrorCode::PreconditionFailed,
            "the node did not return a valid identity",
            Some("identity_mismatch"),
        )
    };
    let o = v.as_object().filter(|o| o.len() == 5).ok_or_else(bad)?;
    let s = |k: &str| o.get(k).and_then(Value::as_str).unwrap_or_default();
    let port = o.get("port").and_then(is_port).ok_or_else(bad)?;
    if !is_node_id(s("id"))
        || !is_hostname(s("hostname"))
        || !is_hex64(s("fingerprint"))
        || !is_version(s("version"))
    {
        return Err(bad());
    }
    Ok(Identity {
        id: s("id").to_owned(),
        hostname: s("hostname").to_owned(),
        port,
        fingerprint: s("fingerprint").to_owned(),
        version: s("version").to_owned(),
    })
}

fn major(v: &str) -> Option<&str> {
    v.split('.').next().filter(|m| !m.is_empty())
}

/// Both servers must run the same major release.
pub fn same_major(local: &str, remote: &str) -> Result<()> {
    if major(local).is_some() && major(local) == major(remote) {
        return Ok(());
    }
    let mut e = refuse(
        ErrorCode::PreconditionFailed,
        "both servers must run the same major xPanel version",
        Some("version_mismatch"),
    );
    e.detail.insert("local".to_owned(), json!(local));
    e.detail.insert("remote".to_owned(), json!(remote));
    Err(e)
}

/// The invitation shown once on the invited server: where it is, the certificate to pin and the
/// invitation token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkCode {
    pub hostname: String,
    pub port: u16,
    pub fingerprint: String,
    pub token: String,
}

pub fn encode_code(c: &LinkCode) -> String {
    let text = json!([c.hostname, c.port, c.fingerprint, c.token]).to_string();
    format!("{CODE_PREFIX}{}", URL_SAFE_NO_PAD.encode(text))
}

pub fn parse_code(v: &Value) -> Result<LinkCode> {
    let bad = || {
        refuse(
            ErrorCode::Validation,
            "paste the complete link code from the other server",
            Some("link_code_invalid"),
        )
    };
    let raw = v
        .as_str()
        .filter(|s| s.len() <= 512)
        .and_then(|s| s.strip_prefix(CODE_PREFIX))
        .ok_or_else(bad)?;
    let bytes = URL_SAFE_NO_PAD.decode(raw).map_err(|_| bad())?;
    let parts: Vec<Value> = serde_json::from_slice(&bytes).map_err(|_| bad())?;
    let [host, port, fingerprint, token] = parts.as_slice() else {
        return Err(bad());
    };
    let (host, fingerprint, token) = (
        host.as_str().unwrap_or_default(),
        fingerprint.as_str().unwrap_or_default(),
        token.as_str().unwrap_or_default(),
    );
    let port = is_port(port).ok_or_else(bad)?;
    if !is_hostname(host) || !is_hex64(fingerprint) || !is_token(token) {
        return Err(bad());
    }
    Ok(LinkCode {
        hostname: host.to_owned(),
        port,
        fingerprint: fingerprint.to_owned(),
        token: token.to_owned(),
    })
}

// ---- Saved links and credentials ---------------------------------------------------------------

/// The saved links, or None when the file needs review.
fn parse(raw: &Value) -> Option<Vec<Value>> {
    let o = raw.as_object().filter(|o| o.len() == 1)?;
    let nodes = o
        .get("nodes")?
        .as_array()
        .filter(|n| n.len() <= MAX_NODES)?;
    let mut ids = Vec::new();
    let mut hosts = Vec::new();
    for n in nodes {
        let m = n.as_object()?;
        let mut keys: Vec<&str> = m.keys().map(String::as_str).collect();
        keys.sort_unstable();
        if keys != NODE_KEYS {
            return None;
        }
        let s = |k: &str| m[k].as_str().unwrap_or("");
        let ok = is_node_id(s("id"))
            && !ids.contains(&s("id"))
            && is_label(s("label"))
            && is_hostname(s("hostname"))
            && !hosts.contains(&s("hostname"))
            && is_port(&m["port"]).is_some()
            && is_hex64(s("fingerprint"))
            && ROLES.contains(&s("role"))
            && is_version(s("version"))
            && is_stamp(s("linkedAt"))
            && is_uuid(s("inboundTokenId"));
        if !ok {
            return None;
        }
        ids.push(s("id"));
        hosts.push(s("hostname"));
    }
    Some(nodes.clone())
}

fn read(store: &StateStore) -> Result<(Option<Value>, Option<Vec<Value>>)> {
    let raw = store.server_settings().read_value_if_exists(PATH)?;
    let nodes = match &raw {
        Some(r) => parse(r),
        None => Some(Vec::new()),
    };
    Ok((raw, nodes))
}

fn revision(raw: Option<&Value>) -> String {
    crate::session::sha256_hex(
        &serde_json::to_string(&raw.cloned().unwrap_or(Value::Null)).unwrap_or_default(),
    )
}

fn needs_review() -> XpanelError {
    refuse(
        ErrorCode::PreconditionFailed,
        "the saved node links need review",
        None,
    )
}

/// The links, refusing when the file needs review.
pub fn nodes(store: &StateStore) -> Result<Vec<Value>> {
    read(store)?.1.ok_or_else(needs_review)
}

pub fn node(store: &StateStore, id: &str) -> Result<Value> {
    nodes(store)?
        .into_iter()
        .find(|n| n["id"] == id)
        .ok_or_else(|| {
            refuse(
                ErrorCode::NotFound,
                "the node is not linked",
                Some("node_not_linked"),
            )
        })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Invitation {
    token_id: String,
    expires_at: String,
}

/// The tokens peers issued us (sealed), the waiting link codes, and the certificate last
/// announced to every peer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Secrets {
    version: u8,
    tokens: BTreeMap<String, String>,
    invitations: Vec<Invitation>,
    announced: Option<String>,
}

impl Default for Secrets {
    fn default() -> Self {
        Self {
            version: 1,
            tokens: BTreeMap::new(),
            invitations: Vec::new(),
            announced: None,
        }
    }
}

fn read_secrets(store: &StateStore) -> Result<Secrets> {
    let Some(raw) = store.server_settings().read_value_if_exists(SECRETS)? else {
        return Ok(Secrets::default());
    };
    serde_json::from_value::<Secrets>(raw)
        .ok()
        .filter(|s| {
            s.version == 1
                && s.tokens
                    .iter()
                    .all(|(id, t)| is_node_id(id) && t.bytes().all(|b| b.is_ascii_hexdigit()))
                && s.invitations
                    .iter()
                    .all(|i| is_uuid(&i.token_id) && is_stamp(&i.expires_at))
                && s.announced.as_deref().is_none_or(is_hex64)
        })
        .ok_or_else(|| {
            refuse(
                ErrorCode::PreconditionFailed,
                "the stored node credentials need review",
                None,
            )
        })
}

fn live(invitations: &[Invitation], now: i64) -> Vec<Invitation> {
    invitations
        .iter()
        .filter(|i| parse_iso_ms(&i.expires_at).is_some_and(|at| at > now))
        .cloned()
        .collect()
}

/// One read-modify-write of the links and their credentials. The credentials are written first,
/// so a crash leaves no link without its token.
fn update<T>(
    store: &StateStore,
    change: impl FnOnce(&mut Vec<Value>, &mut Secrets) -> Result<T>,
) -> Result<T> {
    let _guard = LOCK
        .lock()
        .map_err(|_| refuse(ErrorCode::ServiceUnavailable, "node link lock", None))?;
    let mut list = nodes(store)?;
    let mut secrets = read_secrets(store)?;
    let out = change(&mut list, &mut secrets)?;
    store.server_settings().write_json(SECRETS, &secrets)?;
    store
        .server_settings()
        .write_json_with_mode(PATH, &json!({ "nodes": list }), 0o640)?;
    Ok(out)
}

fn seal(token: &str, secret: &str) -> Api<String> {
    Ok(hex::encode(crate::session::seal_secret_blob(
        SEAL_PURPOSE,
        token.as_bytes(),
        secret,
    )?))
}

/// The token a linked node issued us, unsealed for one call.
pub fn token_of(store: &StateStore, server_secret: &str, id: &str) -> Api<String> {
    let missing = || {
        api(
            ErrorCode::PreconditionFailed,
            "the stored link credential no longer exists",
            Some("node_credential_missing"),
        )
    };
    let sealed = read_secrets(store)
        .map_err(ApiError::from_xpanel)?
        .tokens
        .get(id)
        .cloned()
        .ok_or_else(missing)?;
    let raw = hex::decode(sealed).map_err(|_| missing())?;
    let bytes = crate::session::unseal_secret_blob(
        SEAL_PURPOSE,
        &raw,
        server_secret,
        (
            "the stored link credential could not be unsealed; link the node again",
            ErrorCode::PreconditionFailed,
        ),
    )?;
    String::from_utf8(bytes)
        .ok()
        .filter(|t| is_token(t))
        .ok_or_else(missing)
}

/// The node a peer call came from: only the token this server issued to it identifies it.
pub fn peer_of(store: &StateStore, caller: &CallerContext) -> Result<Value> {
    let forbidden = || {
        refuse(
            ErrorCode::Forbidden,
            "this call needs a linked node credential",
            Some("node_not_linked"),
        )
    };
    let token = caller.api_token_id.as_deref().ok_or_else(forbidden)?;
    nodes(store)?
        .into_iter()
        .find(|n| n["inboundTokenId"] == token)
        .ok_or_else(forbidden)
}

/// `GET /api/server/nodes`. No token and no token id leaves the server.
pub fn view(store: &StateStore, self_id: &str, origin: bool) -> Result<Value> {
    let (raw, list) = read(store)?;
    let grants = crate::migration_grants::view(store)?;
    let received = crate::migration_grants::received_view(store)?;
    let public: Vec<Value> = list
        .iter()
        .flatten()
        .map(|n| {
            let mut n = n.clone();
            let id = n["id"].as_str().unwrap_or_default().to_owned();
            if let Some(o) = n.as_object_mut() {
                o.remove("inboundTokenId");
                // What this server granted the node, and what the node granted this server.
                o.insert("migrationGrant".to_owned(), json!(grants.get(&id)));
                o.insert("migrationReceived".to_owned(), json!(received.get(&id)));
            }
            n
        })
        .collect();
    let hostname = store
        .get_server_settings()?
        .map(|s| s.settings.hostname)
        .filter(|h| !h.is_empty());
    let waiting = read_secrets(store)
        .map(|s| live(&s.invitations, now_ms()))
        .unwrap_or_default();
    Ok(json!({
        "config": { "nodes": public },
        "savedRevision": revision(raw.as_ref()),
        "invalid": list.is_none(),
        "thisServer": { "hostname": hostname, "id": self_id },
        "singleNode": public.is_empty(),
        "channel": if origin {
            json!({ "verification": "available", "reason": null })
        } else {
            json!({ "verification": "unavailable", "reason": "public_origin_required" })
        },
        "invitations": {
            "active": waiting.len(),
            "expiresAt": waiting.iter().map(|i| i.expires_at.clone()).max(),
        },
    }))
}

pub(crate) fn exact(body: &Value, required: &[&str], optional: &[&str]) -> Result<()> {
    let o = body
        .as_object()
        .ok_or_else(|| invalid("a JSON object is required"))?;
    if let Some(k) = required.iter().find(|k| !o.contains_key(**k)) {
        return Err(refuse(
            ErrorCode::Validation,
            &format!("{k} is required"),
            None,
        ));
    }
    if o.keys()
        .any(|k| !required.contains(&k.as_str()) && !optional.contains(&k.as_str()))
    {
        return Err(invalid("unsupported fields"));
    }
    Ok(())
}

/// The caller's observed revision still matches the saved links.
fn expect_revision(store: &StateStore, body: &Value) -> Result<()> {
    let expected = body["expectedSavedRevision"].as_str().unwrap_or("");
    if !is_hex64(expected) {
        return Err(invalid("the observed saved revision is required"));
    }
    let (raw, list) = read(store)?;
    if revision(raw.as_ref()) != expected {
        return Err(refuse(
            ErrorCode::Conflict,
            "the node links changed since they were read; reload before saving",
            None,
        ));
    }
    list.map(|_| ()).ok_or_else(needs_review)
}

// ---- The pinned peer channel -------------------------------------------------------------------

/// Where a call goes and the certificate it must present.
#[derive(Debug, Clone)]
pub struct Target {
    pub hostname: String,
    pub port: u16,
    pub fingerprint: String,
}

impl Target {
    pub fn of(node: &Value) -> Self {
        Self {
            hostname: node["hostname"].as_str().unwrap_or_default().to_owned(),
            port: is_port(&node["port"]).unwrap_or(2087),
            fingerprint: node["fingerprint"].as_str().unwrap_or_default().to_owned(),
        }
    }
}

fn peer_reason(body: &Value, fallback: &str) -> String {
    body["details"]["reason"]
        .as_str()
        .filter(|r| {
            (1..=64).contains(&r.len()) && r.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
        })
        .unwrap_or(fallback)
        .to_owned()
}

/// What the agent's pinned call reported, as this server's answer: nothing is sent on a pin
/// mismatch; a refusal keeps the peer's stable reason and a bounded message.
pub fn read_outcome(reply: &Value) -> Api<Value> {
    match reply["outcome"].as_str() {
        Some("answered") => {}
        Some("fingerprint_mismatch") => {
            return Err(api(
                ErrorCode::PreconditionFailed,
                "the node certificate does not match the pinned fingerprint",
                Some("fingerprint_mismatch"),
            ));
        }
        _ => {
            return Err(api(
                ErrorCode::PreconditionFailed,
                "the node could not be reached",
                Some("node_unreachable"),
            ));
        }
    }
    let status = reply["status"].as_u64().unwrap_or(0);
    let body = &reply["body"];
    let words = body["message"].as_str().map(|message| {
        let plain = message.chars().filter(|c| !c.is_control());
        plain.take(200).collect::<String>()
    });
    if matches!(status, 401 | 403) {
        let message = words.map_or_else(
            || "the node refused this server".to_owned(),
            |why| format!("the node refused this server: {why}"),
        );
        return Err(api(
            ErrorCode::PreconditionFailed,
            &message,
            Some(&peer_reason(body, "auth_refused")),
        ));
    }
    if !(200..300).contains(&status) {
        let message = words.unwrap_or_else(|| "the node refused the request".to_owned());
        let reason = peer_reason(body, "peer_refused");
        let code = if status == 409 {
            ErrorCode::Conflict
        } else {
            ErrorCode::PreconditionFailed
        };
        return Err(api(code, &message, Some(&reason)));
    }
    if body.is_object() {
        Ok(body.clone())
    } else {
        Err(api(
            ErrorCode::PreconditionFailed,
            "the node returned an invalid reply",
            Some("peer_refused"),
        ))
    }
}

/// One call to a peer route over the pinned channel, under `token`.
pub async fn call(
    state: &AppState,
    target: &Target,
    token: &str,
    method: &str,
    path: &str,
    payload: Option<Value>,
) -> Api<Value> {
    let reply = state
        .forward_agent_json(
            None,
            Method::POST,
            "/host/nodes/call",
            Some(json!({
                "url": format!("https://{}:{}", target.hostname, target.port),
                "token": token,
                "tlsFingerprint": colon_fingerprint(&target.fingerprint),
                "method": method,
                "path": path,
                "payload": payload,
            })),
        )
        .await
        .map_err(|_| {
            api(
                ErrorCode::PreconditionFailed,
                "the node could not be reached",
                Some("node_unreachable"),
            )
        })?;
    read_outcome(&reply)
}

/// A call to a linked node under the token it issued us.
pub async fn call_node(
    state: &AppState,
    node: &Value,
    method: &str,
    path: &str,
    payload: Option<Value>,
) -> Api<Value> {
    let id = node["id"].as_str().unwrap_or_default();
    let token = token_of(&state.store, state.server_secret(), id)?;
    call(state, &Target::of(node), &token, method, path, payload).await
}

/// This server as a peer reaches and pins it. A server without a public xWHM address or a
/// readable management certificate cannot be linked.
pub async fn identity(state: &AppState) -> Api<Identity> {
    let origin = state
        .public_origin()
        .and_then(|o| url::Url::parse(o).ok())
        .ok_or_else(|| {
            api(
                ErrorCode::PreconditionFailed,
                "linking needs the public xWHM address of this server",
                Some("public_origin_required"),
            )
        })?;
    let hostname = origin.host_str().unwrap_or_default().to_owned();
    let port = origin.port_or_known_default().unwrap_or(443);
    let unreadable = || {
        api(
            ErrorCode::PreconditionFailed,
            "the management certificate of this server could not be read",
            Some("management_tls_unavailable"),
        )
    };
    let read = state
        .forward_agent_json(None, Method::GET, "/host/nodes/certificate", None)
        .await
        .map_err(|_| unreadable())?;
    let fingerprint = read["fingerprint"]
        .as_str()
        .filter(|f| is_hex64(f))
        .ok_or_else(unreadable)?
        .to_owned();
    Ok(Identity {
        id: self_id(&state.store, state.server_secret()).map_err(ApiError::from_xpanel)?,
        hostname,
        port,
        fingerprint,
        version: xpanel_os::panel_release::version(),
    })
}

/// Mints a token the way the API tokens page does: only its SHA-256 is saved.
pub(crate) async fn mint(
    state: &AppState,
    principal_id: &str,
    kind: &str,
    scopes: &[&str],
    ttl_ms: i64,
) -> Api<(String, String)> {
    let secret = format!("xp_{}", crate::auth::random_token_b64url(32));
    let record = xpanel_db::repos::api_tokens::NewApiToken {
        principal_id: principal_id.to_owned(),
        name: format!(
            "node-{kind}-{}",
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        ),
        token_hash: crate::session::sha256_hex(&secret),
        scopes: scopes.iter().map(|s| (*s).to_owned()).collect(),
        allowed_ips: Vec::new(),
        accounts: Vec::new(),
        domains: Vec::new(),
        subject: xpanel_db::repos::api_tokens::TokenSubject::Principal { reseller: false },
        expires_at: format_ms_iso(now_ms() + ttl_ms),
    };
    let db = state.require_db()?;
    let created = tokio::task::spawn_blocking(move || {
        // No server accepts a credential of an issuer that still has the installer's password.
        if xpanel_db::repos::principals::get_principal(&db, &record.principal_id)?
            .is_some_and(|p| p.force_password_change)
        {
            return Err(refuse(
                ErrorCode::PreconditionFailed,
                &format!(
                    "another server can use a code of this one only after root has a new password; set one in xWHM, or on this server with this command: {}",
                    xpanel_core::protocol::ROOT_PASSWORD_COMMAND
                ),
                Some("password_change_required"),
            ));
        }
        xpanel_db::repos::api_tokens::create_api_token(&db, &record)
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "token creation failed"))?
    .map_err(ApiError::from_xpanel)?;
    Ok((created.id, secret))
}

/// Revokes a token this server issued; one that no longer exists cannot be used either.
pub async fn revoke(state: &AppState, token_id: &str) -> Api<()> {
    let db = state.require_db()?;
    let id = token_id.to_owned();
    tokio::task::spawn_blocking(move || {
        match xpanel_db::repos::api_tokens::revoke_api_token(&db, &id, None) {
            Err(e) if e.code == ErrorCode::NotFound => Ok(()),
            other => other,
        }
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "token revoke failed"))?
    .map_err(ApiError::from_xpanel)
}

pub async fn audit(
    state: &AppState,
    caller: Option<&CallerContext>,
    action: &str,
    target: String,
    detail: Value,
    ok: bool,
) {
    let _ = state
        .emit_audit(
            xpanel_db::NewAuditEntry {
                actor: caller
                    .map_or("system:nodes", CallerContext::username)
                    .to_owned(),
                action: action.to_owned(),
                target,
                detail: detail
                    .as_object()
                    .map(|o| o.clone().into_iter().collect())
                    .unwrap_or_default(),
                outcome: if ok {
                    AuditOutcome::Ok
                } else {
                    AuditOutcome::Failed
                },
                principal_id: caller.map(|c| c.principal_id().to_owned()),
                ip: None,
            },
            None,
        )
        .await;
}

pub(crate) fn host_of(node: &Value) -> String {
    format!("node:{}", node["hostname"].as_str().unwrap_or_default())
}

pub(crate) fn interactive(caller: &CallerContext) -> Api<()> {
    if !caller.in_person() {
        return Err(api(
            ErrorCode::Forbidden,
            "linking requires a signed-in root session or the server's command line",
            None,
        ));
    }
    Ok(())
}

/// `GET /api/server/nodes`.
pub fn read_view(state: &AppState) -> Api<Value> {
    view(
        &state.store,
        &self_id(&state.store, state.server_secret()).map_err(ApiError::from_xpanel)?,
        state.public_origin().is_some(),
    )
    .map_err(ApiError::from_xpanel)
}

// ---- Root's page -------------------------------------------------------------------------------

/// `POST /api/server/nodes/invitations`: a link code for the server that will link to this one.
pub async fn invite(state: &AppState, caller: &CallerContext, body: &Value) -> Api<Value> {
    interactive(caller)?;
    exact(body, &[], &[]).map_err(ApiError::from_xpanel)?;
    let own = identity(state).await?;
    let store = &state.store;
    let waiting = live(
        &read_secrets(store)
            .map_err(ApiError::from_xpanel)?
            .invitations,
        now_ms(),
    );
    if waiting.len() >= MAX_INVITATIONS {
        return Err(api(
            ErrorCode::Conflict,
            "too many link codes are waiting; let one expire first",
            Some("too_many_invitations"),
        ));
    }
    let (token_id, secret) = mint(
        state,
        caller.principal_id(),
        "invite",
        &SCOPES,
        INVITATION_MS,
    )
    .await?;
    let expires_at = format_ms_iso(now_ms() + INVITATION_MS);
    let saved = update(store, |_, s| {
        s.invitations = live(&s.invitations, now_ms());
        s.invitations.push(Invitation {
            token_id: token_id.clone(),
            expires_at: expires_at.clone(),
        });
        Ok(())
    });
    if let Err(e) = saved {
        let _ = revoke(state, &token_id).await;
        return Err(ApiError::from_xpanel(e));
    }
    audit(
        state,
        Some(caller),
        "server.nodes.invited",
        format!("node-invitation:{token_id}"),
        json!({ "expiresAt": expires_at }),
        true,
    )
    .await;
    let code = encode_code(&LinkCode {
        hostname: own.hostname,
        port: own.port,
        fingerprint: own.fingerprint,
        token: secret,
    });
    Ok(json!({ "code": code, "expiresAt": expires_at }))
}

/// `POST /api/server/nodes/link`: links to the server that showed `code`. Both directions are
/// proved before anything is saved; a failure revokes what was issued and tells the peer.
pub async fn link(state: &AppState, caller: &CallerContext, body: &Value) -> Api<Value> {
    interactive(caller)?;
    exact(body, &["code", "label", "role"], &[]).map_err(ApiError::from_xpanel)?;
    let invite = parse_code(&body["code"]).map_err(ApiError::from_xpanel)?;
    let label = body["label"].as_str().filter(|l| is_label(l));
    let role = body["role"].as_str().filter(|r| ROLES.contains(r));
    let (Some(label), Some(role)) = (label, role) else {
        return Err(ApiError::from_xpanel(invalid(
            "a label and a role are required",
        )));
    };
    let store = &state.store;
    let own = identity(state).await?;
    let saved = nodes(store).map_err(ApiError::from_xpanel)?;
    if invite.hostname == own.hostname {
        return Err(api(
            ErrorCode::Conflict,
            "a server cannot link to itself",
            Some("self_link"),
        ));
    }
    if saved.iter().any(|n| n["hostname"] == invite.hostname) {
        return Err(api(
            ErrorCode::Conflict,
            "this hostname is already linked",
            Some("node_already_linked"),
        ));
    }
    if saved.len() >= MAX_NODES {
        return Err(api(
            ErrorCode::LimitExceeded,
            "at most 64 nodes can be linked",
            None,
        ));
    }
    let (issued_id, issued) =
        mint(state, caller.principal_id(), "link", &SCOPES, LINK_TOKEN_MS).await?;
    let target = Target {
        hostname: invite.hostname.clone(),
        port: invite.port,
        fingerprint: invite.fingerprint.clone(),
    };
    let mut joined: Option<String> = None;
    let outcome: Api<Value> = async {
        let reply = call(
            state,
            &target,
            &invite.token,
            "POST",
            JOIN_PATH,
            Some(json!({ "node": own.to_json(), "token": issued })),
        )
        .await?;
        let token = reply["token"]
            .as_str()
            .filter(|t| is_token(t))
            .ok_or_else(|| {
                api(
                    ErrorCode::PreconditionFailed,
                    "the node did not return its credential",
                    Some("identity_mismatch"),
                )
            })?
            .to_owned();
        joined = Some(token.clone());
        let peer = parse_identity(&reply["node"]).map_err(ApiError::from_xpanel)?;
        // The pin from the code answers with the identity the node claimed, under its credential.
        let seen = parse_identity(&call(state, &target, &token, "GET", IDENTITY_PATH, None).await?)
            .map_err(ApiError::from_xpanel)?;
        if seen.id != peer.id || seen.id == own.id || peer.hostname != invite.hostname {
            return Err(api(
                ErrorCode::PreconditionFailed,
                "the node identity did not match",
                Some("identity_mismatch"),
            ));
        }
        same_major(&own.version, &peer.version).map_err(ApiError::from_xpanel)?;
        let sealed = seal(&token, state.server_secret())?;
        let added = json!({
            "id": peer.id, "label": label, "hostname": invite.hostname, "port": invite.port,
            "fingerprint": invite.fingerprint, "role": role, "version": peer.version,
            "linkedAt": format_ms_iso(now_ms()), "inboundTokenId": issued_id,
        });
        update(store, |list, s| {
            if list
                .iter()
                .any(|n| n["id"] == added["id"] || n["hostname"] == added["hostname"])
            {
                return Err(refuse(
                    ErrorCode::Conflict,
                    "this hostname is already linked",
                    Some("node_already_linked"),
                ));
            }
            list.push(added.clone());
            s.tokens.insert(peer.id.clone(), sealed);
            Ok(())
        })
        .map_err(ApiError::from_xpanel)?;
        Ok(added)
    }
    .await;
    match outcome {
        Ok(added) => {
            audit(
                state,
                Some(caller),
                "server.nodes.linked",
                host_of(&added),
                json!({ "id": added["id"], "role": role, "port": added["port"], "version": added["version"] }),
                true,
            )
            .await;
            read_view(state)
        }
        Err(e) => {
            let _ = revoke(state, &issued_id).await;
            if let Some(token) = joined {
                let _ = call(state, &target, &token, "POST", UNLINK_PATH, Some(json!({}))).await;
            }
            audit(
                state,
                Some(caller),
                "server.nodes.link_failed",
                format!("node:{}", invite.hostname),
                json!({ "reason": reason_of(&e) }),
                false,
            )
            .await;
            Err(e)
        }
    }
}

/// `POST /api/server/nodes/verify`: the node answers on its pin with its own identity.
pub async fn verify(state: &AppState, caller: &CallerContext, body: &Value) -> Api<Value> {
    exact(body, &["id"], &[]).map_err(ApiError::from_xpanel)?;
    let id = body["id"]
        .as_str()
        .filter(|i| is_node_id(i))
        .ok_or_else(|| ApiError::from_xpanel(invalid("a node id is required")))?;
    let node = node(&state.store, id).map_err(ApiError::from_xpanel)?;
    let (enrollment, reason) = match call_node(state, &node, "GET", IDENTITY_PATH, None).await {
        Ok(v) => match parse_identity(&v) {
            Ok(seen) if seen.id == id => ("verified", None),
            _ => ("unreachable", Some("identity_mismatch".to_owned())),
        },
        Err(e) => ("unreachable", Some(reason_of(&e))),
    };
    let observed = if reason.as_deref() == Some("fingerprint_mismatch") {
        observe(state, &Target::of(&node)).await
    } else {
        None
    };
    audit(
        state,
        Some(caller),
        "server.nodes.verified",
        host_of(&node),
        json!({ "enrollment": enrollment, "reason": reason }),
        enrollment == "verified",
    )
    .await;
    if enrollment == "verified" {
        announce_pin(state).await;
    }
    Ok(
        json!({ "id": id, "enrollment": enrollment, "reason": reason, "observedFingerprint": observed }),
    )
}

/// The certificate a node presents now, for root to compare with the node's own copy.
async fn observe(state: &AppState, target: &Target) -> Option<String> {
    state
        .forward_agent_json(
            None,
            Method::POST,
            "/host/nodes/observe",
            Some(json!({ "url": format!("https://{}:{}", target.hostname, target.port) })),
        )
        .await
        .ok()?["fingerprint"]
        .as_str()
        .filter(|f| is_hex64(f))
        .map(str::to_owned)
}

/// `PATCH /api/server/nodes/{id}`: a label, a role, or a new pin, which is trusted only once the
/// node answers on it with its own identity under the credential it issued.
pub async fn patch(state: &AppState, caller: &CallerContext, id: &str, body: &Value) -> Api<Value> {
    let store = &state.store;
    exact(
        body,
        &["expectedSavedRevision"],
        &["label", "role", "fingerprint"],
    )
    .map_err(ApiError::from_xpanel)?;
    let label = body
        .get("label")
        .map(|v| v.as_str().filter(|l| is_label(l)));
    let role = body
        .get("role")
        .map(|v| v.as_str().filter(|r| ROLES.contains(r)));
    let pin = body
        .get("fingerprint")
        .map(|v| v.as_str().filter(|f| is_hex64(f)));
    if matches!(label, Some(None)) || matches!(role, Some(None)) || matches!(pin, Some(None)) {
        return Err(ApiError::from_xpanel(invalid(
            "a valid label, role or SHA-256 fingerprint is required",
        )));
    }
    expect_revision(store, body).map_err(ApiError::from_xpanel)?;
    let node = node(store, id).map_err(ApiError::from_xpanel)?;
    if let Some(Some(fp)) = pin {
        let mut repinned = node.clone();
        repinned["fingerprint"] = json!(fp);
        let seen = parse_identity(&call_node(state, &repinned, "GET", IDENTITY_PATH, None).await?)
            .map_err(ApiError::from_xpanel)?;
        if seen.id != id {
            return Err(api(
                ErrorCode::PreconditionFailed,
                "the node identity did not match",
                Some("identity_mismatch"),
            ));
        }
    }
    update(store, |list, _| {
        let entry = list
            .iter_mut()
            .find(|n| n["id"] == id)
            .ok_or_else(|| refuse(ErrorCode::NotFound, "the node is not linked", None))?;
        if let Some(Some(l)) = label {
            entry["label"] = json!(l);
        }
        if let Some(Some(r)) = role {
            entry["role"] = json!(r);
        }
        if let Some(Some(fp)) = pin {
            entry["fingerprint"] = json!(fp);
        }
        Ok(())
    })
    .map_err(ApiError::from_xpanel)?;
    let action = if pin.is_some() {
        "server.nodes.repinned"
    } else {
        "server.nodes.updated"
    };
    audit(
        state,
        Some(caller),
        action,
        host_of(&node),
        json!({ "id": id }),
        true,
    )
    .await;
    read_view(state)
}

/// Removes a link and revokes the token this server issued to the peer.
async fn remove_link(state: &AppState, node: &Value) -> Api<()> {
    let id = node["id"].as_str().unwrap_or_default().to_owned();
    update(&state.store, |list, s| {
        list.retain(|n| n["id"] != id.as_str());
        s.tokens.remove(&id);
        Ok(())
    })
    .map_err(ApiError::from_xpanel)?;
    crate::migration_grants::forget(state, &id).await?;
    revoke(state, node["inboundTokenId"].as_str().unwrap_or_default()).await
}

/// `DELETE /api/server/nodes/{id}`: the peer is told first; `force` unlinks when it cannot be.
pub async fn unlink(
    state: &AppState,
    caller: &CallerContext,
    id: &str,
    body: &Value,
) -> Api<Value> {
    let store = &state.store;
    exact(body, &["expectedSavedRevision"], &["force"]).map_err(ApiError::from_xpanel)?;
    if body.get("force").is_some_and(|f| f != true) {
        return Err(ApiError::from_xpanel(invalid(
            "force must be true when present",
        )));
    }
    let forced = body.get("force").is_some();
    expect_revision(store, body).map_err(ApiError::from_xpanel)?;
    let node = node(store, id).map_err(ApiError::from_xpanel)?;
    let peer_notified = match call_node(state, &node, "POST", UNLINK_PATH, Some(json!({}))).await {
        Ok(_) => true,
        Err(e) if !forced => return Err(e),
        Err(_) => false,
    };
    remove_link(state, &node).await?;
    audit(
        state,
        Some(caller),
        "server.nodes.unlinked",
        host_of(&node),
        json!({ "id": id, "peerNotified": peer_notified, "forced": forced }),
        true,
    )
    .await;
    let mut v = read_view(state)?;
    v["peerNotified"] = json!(peer_notified);
    Ok(v)
}

/// A renewed management certificate breaks every peer's pin, so it is announced over each
/// peer's own pinned channel, which still holds. A peer that cannot be told keeps refusing
/// until root re-pins it there; the next watch tries again.
pub async fn announce_pin(state: &AppState) {
    let Ok(list) = nodes(&state.store) else {
        return;
    };
    if list.is_empty() {
        return;
    }
    let Ok(own) = identity(state).await else {
        return;
    };
    if read_secrets(&state.store)
        .ok()
        .and_then(|s| s.announced)
        .as_deref()
        == Some(own.fingerprint.as_str())
    {
        return;
    }
    let mut missed = Vec::new();
    for n in &list {
        let body = json!({ "fingerprint": own.fingerprint });
        if call_node(state, n, "POST", PIN_PATH, Some(body))
            .await
            .is_err()
        {
            missed.push(n["hostname"].clone());
        }
    }
    audit(
        state,
        None,
        "server.nodes.pin_announced",
        "server:nodes".to_owned(),
        json!({ "nodes": list.len(), "missed": missed }),
        missed.is_empty(),
    )
    .await;
    if missed.is_empty() {
        let fp = own.fingerprint.clone();
        let _ = update(&state.store, |_, s| {
            s.announced = Some(fp);
            Ok(())
        });
    }
}

/// The pin watch: one look at the management certificate every 6 hours while the API runs,
/// under the xWHM listener whose address the peers pinned. No daemon and no listener.
pub fn spawn_pin_watch(state: AppState, mut shutdown: tokio::sync::watch::Receiver<bool>) {
    tokio::spawn(async move {
        let period = std::time::Duration::from_secs(PIN_WATCH_SECS);
        let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = ticker.tick() => {}
                _ = shutdown.changed() => {
                    if *shutdown.borrow() {
                        return;
                    }
                    continue;
                }
            }
            crate::LISTENER_ENTRY_POINT
                .scope(xpanel_core::EntryPoint::Xwhm, announce_pin(&state))
                .await;
        }
    });
}

// ---- Peer routes -------------------------------------------------------------------------------

/// `/api/server/nodes/peer/*`: calls from a linked node (or, for `join`, from the holder of a
/// link code), authenticated by the API token alone.
pub async fn peer(
    state: &AppState,
    caller: &CallerContext,
    route: &str,
    method: &Method,
    body: &Value,
) -> Api<Value> {
    if caller.api_token_id.is_none() {
        return Err(api(
            ErrorCode::Forbidden,
            "peer routes accept a node credential only",
            Some("node_not_linked"),
        ));
    }
    let store = &state.store;
    match (method.as_str(), route) {
        ("GET", "identity") => Ok(identity(state).await?.to_json()),
        ("POST", "join") => join(state, caller, body).await,
        ("POST", "pin") => {
            exact(body, &["fingerprint"], &[]).map_err(ApiError::from_xpanel)?;
            let fp = body["fingerprint"]
                .as_str()
                .filter(|f| is_hex64(f))
                .ok_or_else(|| ApiError::from_xpanel(invalid("a SHA-256 fingerprint is required")))?
                .to_owned();
            let from = peer_of(store, caller).map_err(ApiError::from_xpanel)?;
            update(store, |list, _| {
                if let Some(entry) = list.iter_mut().find(|n| n["id"] == from["id"]) {
                    entry["fingerprint"] = json!(fp);
                }
                Ok(())
            })
            .map_err(ApiError::from_xpanel)?;
            audit(
                state,
                Some(caller),
                "server.nodes.repinned",
                host_of(&from),
                json!({ "id": from["id"], "announced": true }),
                true,
            )
            .await;
            Ok(json!({ "repinned": true }))
        }
        ("POST", "unlink") => {
            exact(body, &[], &[]).map_err(ApiError::from_xpanel)?;
            let from = peer_of(store, caller).map_err(ApiError::from_xpanel)?;
            remove_link(state, &from).await?;
            audit(
                state,
                Some(caller),
                "server.nodes.unlinked",
                host_of(&from),
                json!({ "id": from["id"], "byPeer": true }),
                true,
            )
            .await;
            Ok(json!({ "unlinked": true }))
        }
        ("GET", "bans") => {
            peer_of(store, caller).map_err(ApiError::from_xpanel)?;
            crate::shared_bans::own(state).await
        }
        ("POST", "config/apply") => {
            let from = peer_of(store, caller).map_err(ApiError::from_xpanel)?;
            crate::config_cluster::apply(state, caller, &from, body).await
        }
        ("GET", "config/export") => {
            let from = peer_of(store, caller).map_err(ApiError::from_xpanel)?;
            crate::config_cluster::export(store, &from)
        }
        ("POST", "config/rollback") => {
            let from = peer_of(store, caller).map_err(ApiError::from_xpanel)?;
            crate::config_cluster::rollback(state, caller, &from, body).await
        }
        ("POST", "migration-grant") => {
            let from = peer_of(store, caller).map_err(ApiError::from_xpanel)?;
            let out = crate::migration_grants::receive(state, &from, body)?;
            audit(
                state,
                Some(caller),
                "server.nodes.migration_received",
                host_of(&from),
                json!({ "id": from["id"], "expiresAt": body["expiresAt"] }),
                true,
            )
            .await;
            Ok(out)
        }
        ("POST", "migration-grant/revoke") => {
            exact(body, &[], &[]).map_err(ApiError::from_xpanel)?;
            let from = peer_of(store, caller).map_err(ApiError::from_xpanel)?;
            let out = crate::migration_grants::received_revoked(state, &from)?;
            audit(
                state,
                Some(caller),
                "server.nodes.migration_dropped",
                host_of(&from),
                json!({ "id": from["id"], "byPeer": true }),
                true,
            )
            .await;
            Ok(out)
        }
        (_, live) if live.starts_with("live/") => {
            let from = peer_of(store, caller).map_err(ApiError::from_xpanel)?;
            crate::live_transfer::peer(state, caller, &from, live, method, body).await
        }
        _ => Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "unknown node peer route",
        )),
    }
}

/// The invited side: the link code's token, the requester proved on the pin it claims under the
/// token it handed over, then a token of our own in return.
async fn join(state: &AppState, caller: &CallerContext, body: &Value) -> Api<Value> {
    let store = &state.store;
    let token_id = caller.api_token_id.clone().unwrap_or_default();
    let secrets = read_secrets(store).map_err(ApiError::from_xpanel)?;
    if !live(&secrets.invitations, now_ms())
        .iter()
        .any(|i| i.token_id == token_id)
    {
        return Err(api(
            ErrorCode::Forbidden,
            "this link code is not valid here",
            Some("invitation_required"),
        ));
    }
    exact(body, &["node", "token"], &[]).map_err(ApiError::from_xpanel)?;
    let token = body["token"]
        .as_str()
        .filter(|t| is_token(t))
        .ok_or_else(|| ApiError::from_xpanel(invalid("a node credential is required")))?;
    let requester = parse_identity(&body["node"]).map_err(ApiError::from_xpanel)?;
    let own = identity(state).await?;
    same_major(&own.version, &requester.version).map_err(ApiError::from_xpanel)?;
    if requester.id == own.id {
        return Err(api(
            ErrorCode::Conflict,
            "a server cannot link to itself",
            Some("self_link"),
        ));
    }
    let saved = nodes(store).map_err(ApiError::from_xpanel)?;
    if saved
        .iter()
        .any(|n| n["id"] == requester.id || n["hostname"] == requester.hostname)
    {
        return Err(api(
            ErrorCode::Conflict,
            "this hostname is already linked",
            Some("node_already_linked"),
        ));
    }
    if saved.len() >= MAX_NODES {
        return Err(api(
            ErrorCode::LimitExceeded,
            "at most 64 nodes can be linked",
            None,
        ));
    }
    let target = Target {
        hostname: requester.hostname.clone(),
        port: requester.port,
        fingerprint: requester.fingerprint.clone(),
    };
    let seen = parse_identity(&call(state, &target, token, "GET", IDENTITY_PATH, None).await?)
        .map_err(ApiError::from_xpanel)?;
    if seen != requester {
        return Err(api(
            ErrorCode::PreconditionFailed,
            "the requesting server did not prove its identity",
            Some("identity_mismatch"),
        ));
    }
    let (issued_id, issued) =
        mint(state, caller.principal_id(), "link", &SCOPES, LINK_TOKEN_MS).await?;
    let sealed = seal(token, state.server_secret())?;
    let label: String = requester.hostname.chars().take(64).collect();
    let added = json!({
        "id": requester.id, "label": label, "hostname": requester.hostname,
        "port": requester.port, "fingerprint": requester.fingerprint, "role": "all",
        "version": requester.version, "linkedAt": format_ms_iso(now_ms()), "inboundTokenId": issued_id,
    });
    let saved = update(store, |list, s| {
        list.push(added.clone());
        s.tokens.insert(requester.id.clone(), sealed);
        s.invitations.retain(|i| i.token_id != token_id);
        Ok(())
    });
    if let Err(e) = saved {
        let _ = revoke(state, &issued_id).await;
        return Err(ApiError::from_xpanel(e));
    }
    revoke(state, &token_id).await?;
    audit(
        state,
        Some(caller),
        "server.nodes.joined",
        host_of(&added),
        json!({ "id": requester.id, "port": requester.port, "version": requester.version }),
        true,
    )
    .await;
    Ok(json!({ "node": own.to_json(), "token": issued }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, host: &str) -> Value {
        json!({
            "id": id, "label": "Edge 1", "hostname": host, "port": 2087,
            "fingerprint": "a".repeat(64), "role": "web", "version": "1.2.3",
            "linkedAt": "2026-12-01T10:00:00.000Z",
            "inboundTokenId": "0f8fad5b-d9cb-469f-a165-70867728950e",
        })
    }

    #[test]
    fn saved_links_are_checked_strictly() {
        let good = json!({ "nodes": [node("node_0123456789abcdef", "edge.example.com")] });
        assert_eq!(parse(&good).unwrap().len(), 1);
        let dup = json!({ "nodes": [node("node_0123456789abcdef", "a.example.com"), node("node_0123456789abcdef", "b.example.com")] });
        assert!(parse(&dup).is_none());
        let mut extra = node("node_0123456789abcdef", "edge.example.com");
        extra["token"] = json!("secret");
        assert!(parse(&json!({ "nodes": [extra] })).is_none());
        assert!(!is_node_id("node_0123456789ABCDEF"));
    }

    #[test]
    fn a_link_code_round_trips_and_refuses_anything_else() {
        let code = LinkCode {
            hostname: "edge.example.com".into(),
            port: 2087,
            fingerprint: "b".repeat(64),
            token: format!("xp_{}", "A".repeat(43)),
        };
        let text = encode_code(&code);
        assert!(text.starts_with("xpn1.") && !text.contains('='));
        assert_eq!(parse_code(&json!(text)).unwrap(), code);
        for bad in [
            json!("xpn1.e30"),
            json!(text.replace("xpn1.", "xpn2.")),
            json!(format!("{text}x")),
            json!(42),
        ] {
            let e = parse_code(&bad).unwrap_err();
            assert_eq!(e.detail["reason"], "link_code_invalid", "{bad}");
        }
    }

    #[test]
    fn a_peer_identity_must_be_exactly_its_five_fields() {
        let good = json!({ "id": "node_0123456789abcdef", "hostname": "edge.example.com", "port": 2087, "fingerprint": "c".repeat(64), "version": "1.4.0" });
        assert_eq!(parse_identity(&good).unwrap().port, 2087);
        let mut extra = good.clone();
        extra["token"] = json!("x");
        let mut upper = good.clone();
        upper["fingerprint"] = json!("C".repeat(64));
        let mut port = good.clone();
        port["port"] = json!(70000);
        for bad in [extra, upper, port, json!(null)] {
            assert_eq!(
                parse_identity(&bad).unwrap_err().detail["reason"],
                "identity_mismatch"
            );
        }
        assert!(same_major("1.4.0", "1.9.2").is_ok());
        assert_eq!(
            same_major("1.4.0", "2.0.0").unwrap_err().detail["reason"],
            "version_mismatch"
        );
    }

    #[test]
    fn the_channel_outcome_is_reported_truthfully() {
        let pin = read_outcome(&json!({ "outcome": "fingerprint_mismatch" })).unwrap_err();
        assert_eq!(pin.detail["reason"], "fingerprint_mismatch");
        let gone = read_outcome(&json!({ "outcome": "node_unreachable" })).unwrap_err();
        assert_eq!(gone.detail["reason"], "node_unreachable");
        let refused = read_outcome(&json!({ "outcome": "answered", "status": 403, "body": { "details": { "reason": "invitation_required" } } })).unwrap_err();
        assert_eq!(refused.detail["reason"], "invitation_required");
        assert_eq!(refused.message, "the node refused this server");
        let why = read_outcome(&json!({ "outcome": "answered", "status": 401, "body": { "message": "a login is required" } })).unwrap_err();
        assert_eq!(
            why.message,
            "the node refused this server: a login is required"
        );
        let conflict = read_outcome(&json!({ "outcome": "answered", "status": 409, "body": { "message": "changed\u{1b}[2J", "details": { "reason": "local_changes" } } })).unwrap_err();
        assert_eq!(conflict.status.as_u16(), 409);
        assert!(!conflict.message.contains('\u{1b}'));
        let html = read_outcome(&json!({ "outcome": "answered", "status": 200, "body": null }))
            .unwrap_err();
        assert_eq!(html.detail["reason"], "peer_refused");
        assert_eq!(
            read_outcome(&json!({ "outcome": "answered", "status": 200, "body": { "ok": true } }))
                .unwrap(),
            json!({ "ok": true })
        );
    }

    #[test]
    fn the_node_id_comes_from_the_server_secret() {
        let a = derived_id("secret-a");
        assert!(is_node_id(&a));
        assert_eq!(a, derived_id("secret-a"));
        assert_ne!(a, derived_id("secret-b"));
        assert_eq!(colon_fingerprint("ab01"), "AB:01");
    }

    #[test]
    fn credentials_are_sealed_and_strictly_shaped() {
        let sealed = seal(&format!("xp_{}", "B".repeat(43)), "s3cret").unwrap();
        assert!(!sealed.contains("xp_"));
        let s: Secrets = serde_json::from_value(json!({ "version": 1, "tokens": { "node_0123456789abcdef": sealed }, "invitations": [], "announced": null })).unwrap();
        assert_eq!(s.tokens.len(), 1);
        assert!(serde_json::from_value::<Secrets>(json!({ "version": 1, "tokens": {}, "invitations": [], "announced": null, "plain": "x" })).is_err());
        let now = now_ms();
        let waiting = [
            Invitation {
                token_id: "a".into(),
                expires_at: format_ms_iso(now + 1000),
            },
            Invitation {
                token_id: "b".into(),
                expires_at: format_ms_iso(now - 1000),
            },
        ];
        assert_eq!(live(&waiting, now).len(), 1);
    }
}
