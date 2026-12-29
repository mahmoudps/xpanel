//! The server-wide container trust policy and the container app catalog.
//!
//! The policy (`server/containers/policy.json`, root only) names the registries images may come
//! from, their pull mirrors, the stack templates, the catalog feed and whether a stack may publish
//! a port on every address. Mirrors reach every rootless store through one
//! containers-registries.conf(5) drop-in the compiler renders. The app catalog ships with the
//! agent and may be overlaid by a feed signed with the release keys, under its own signing domain
//! and sequence floor, so a rolled back or expired feed is refused and the shipped apps remain.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::account_runtime::{
    CONTAINER_REGISTRIES, container_image_host, is_image_segment, is_name, is_registry_host,
};
use crate::ctr_compose::{
    MAX_NOTES, check_compose_syntax, parse_compose_services, parse_stack_env,
};
use crate::error::xpanel_err_detail;
use crate::reconciler::RenderedConfigFile;
use crate::site_software::{CatalogPaths, instant_ms, read_floor_at, read_trust, verified_payload};
use crate::state_store::read_json_if_exists;

pub const STATE_DIR: &str = "server/containers";
pub const REGISTRIES_CONF: &str = "/etc/containers/registries.conf.d/90-xpanel.conf";
/// Podman reads it as the account, so every level of it is open to all.
pub const CONTAINERS_CONF_DIR: &str = "/etc/containers/containers.conf.d";
pub const STORAGE_CONF: &str = "/etc/containers/storage.conf";
const MAX_REGISTRIES: usize = 32;
const MAX_TEMPLATES: usize = 50;
const CATALOG_MAX_BYTES: usize = 1024 * 1024;
const MAX_APPS: usize = 64;
const LIFETIME_MS: i128 = 90 * 86_400_000;
const FUTURE_SKEW_MS: i128 = 300_000;
const SIGNING_DOMAIN: &str = "xpanel-container-apps-v1\n";

fn unchanged(code: ErrorCode, message: impl Into<String>, reason: Option<&str>) -> XpanelError {
    let mut pairs = vec![("stateChanged", json!(false))];
    if let Some(r) = reason {
        pairs.push(("reason", json!(r)));
    }
    xpanel_err_detail(code, message, &pairs)
}

fn has_control(s: &str) -> bool {
    s.chars().any(|c| c.is_control() || c == '\u{7f}')
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CtrRegistry {
    pub host: String,
    /// Images must sit under this path of the registry.
    pub namespace: Option<String>,
    /// Pull mirror host, with an optional path.
    pub mirror: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CtrTemplate {
    pub name: String,
    pub description: String,
    pub yaml: String,
    pub env: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CtrPolicy {
    pub registries: Vec<CtrRegistry>,
    pub templates: Vec<CtrTemplate>,
    pub feed_url: Option<String>,
    /// A stack may publish a port on 0.0.0.0; otherwise only on 127.0.0.1.
    #[serde(default)]
    pub public_ports: bool,
}

impl Default for CtrPolicy {
    fn default() -> Self {
        Self {
            registries: CONTAINER_REGISTRIES
                .iter()
                .map(|h| CtrRegistry {
                    host: (*h).to_owned(),
                    namespace: None,
                    mirror: None,
                })
                .collect(),
            templates: Vec::new(),
            feed_url: None,
            public_ports: false,
        }
    }
}

fn is_namespace(s: &str) -> bool {
    s.len() <= 255 && (1..=4).contains(&s.split('/').count()) && s.split('/').all(is_image_segment)
}

fn is_mirror(s: &str) -> bool {
    let (host, path) = s.split_once('/').unwrap_or((s, ""));
    is_registry_host(host)
        && s.len() <= 255
        && (path.is_empty()
            || path.split('/').count() <= 4
                && path.split('/').all(|seg| {
                    !seg.is_empty()
                        && seg
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
                }))
}

fn is_feed_url(s: &str) -> bool {
    s.len() <= 512
        && s.starts_with("https://")
        && !s.chars().any(|c| c.is_control() || c.is_whitespace())
}

fn exact(o: &Map<String, Value>, keys: &[&str]) -> bool {
    o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k))
}

/// The policy an operator submits. Without `publicPorts` the saved choice is kept, so an editor
/// that does not show it cannot change it.
pub fn parse_policy(raw: &Value, current_public: bool) -> Result<CtrPolicy> {
    let bad = |m: &str| unchanged(ErrorCode::Validation, m, None);
    let o = raw
        .as_object()
        .filter(|o| {
            exact(o, &["registries", "templates", "feedUrl"])
                || exact(o, &["registries", "templates", "feedUrl", "publicPorts"])
        })
        .ok_or_else(|| bad("the container policy is invalid"))?;
    let mut policy: CtrPolicy = serde_json::from_value(Value::Object(o.clone()))
        .map_err(|_| bad("the container policy is invalid"))?;
    if !o.contains_key("publicPorts") {
        policy.public_ports = current_public;
    }
    check_policy(&policy)?;
    Ok(policy)
}

fn check_policy(p: &CtrPolicy) -> Result<()> {
    let bad = |m: &str| unchanged(ErrorCode::Validation, m, None);
    if p.registries.len() > MAX_REGISTRIES
        || p.templates.len() > MAX_TEMPLATES
        || p.feed_url.as_deref().is_some_and(|u| !is_feed_url(u))
    {
        return Err(bad("the container policy is invalid"));
    }
    let mut seen = BTreeSet::new();
    for r in &p.registries {
        if !is_registry_host(&r.host)
            || r.namespace.as_deref().is_some_and(|n| !is_namespace(n))
            || r.mirror.as_deref().is_some_and(|m| !is_mirror(m))
        {
            return Err(bad(
                "a registry needs a host, an optional namespace and an optional mirror host",
            ));
        }
        if !seen.insert((r.host.as_str(), r.namespace.as_deref().unwrap_or(""))) {
            return Err(bad("a registry is listed twice"));
        }
    }
    let mut names = BTreeSet::new();
    for t in &p.templates {
        if !is_name(&t.name) || t.description.len() > MAX_NOTES || has_control(&t.description) {
            return Err(bad(
                "a template needs a name, a description, a compose file and env content",
            ));
        }
        check_compose_syntax(&t.yaml)?;
        parse_stack_env(&t.env)?;
        if !names.insert(t.name.as_str()) {
            return Err(bad("a template name is listed twice"));
        }
    }
    Ok(())
}

pub fn policy_path(root: &Path) -> PathBuf {
    root.join(STATE_DIR).join("policy.json")
}

/// The saved policy, or the default one when none was saved; an unreadable or invalid file fails.
pub fn read_policy(root: &Path) -> Result<CtrPolicy> {
    let saved = read_json_if_exists::<CtrPolicy>(&policy_path(root)).map_err(|_| {
        unchanged(
            ErrorCode::PreconditionFailed,
            "the saved container policy is unreadable",
            None,
        )
    })?;
    let policy = saved.unwrap_or_default();
    check_policy(&policy).map_err(|_| {
        unchanged(
            ErrorCode::PreconditionFailed,
            "the saved container policy is invalid",
            None,
        )
    })?;
    Ok(policy)
}

pub fn write_policy(root: &Path, policy: &CtrPolicy) -> Result<()> {
    check_policy(policy)?;
    crate::state_store::write_state_setting(
        root,
        &format!("{STATE_DIR}/policy.json"),
        policy,
        0o600,
    )
}

pub fn policy_revision(policy: &CtrPolicy) -> String {
    crate::crypto_util::sha256_hex(serde_json::to_string(policy).unwrap_or_default().as_bytes())
}

pub fn is_trusted_image(policy: &CtrPolicy, image: &str) -> bool {
    container_image_host(image).is_some_and(|host| {
        policy.registries.iter().any(|r| {
            r.host == host
                && r.namespace
                    .as_deref()
                    .is_none_or(|n| image.starts_with(&format!("{host}/{n}/")))
        })
    })
}

pub fn assert_trusted_image(policy: &CtrPolicy, image: &str) -> Result<()> {
    if is_trusted_image(policy, image) {
        return Ok(());
    }
    Err(xpanel_err_detail(
        ErrorCode::PreconditionFailed,
        "the container trust policy does not admit this registry",
        &[
            ("stateChanged", json!(false)),
            ("reason", json!("untrusted_registry")),
            ("image", json!(image)),
        ],
    ))
}

/// The network program of rootless containers where Podman asks for `pasta`: AppArmor on Debian 13
/// and Ubuntu 26.04 keeps `pasta` out of the network folder of an account, and `slirp4netns` is
/// installed with Podman. `None` where the distribution's own choice works.
pub fn render_network_conf(os: &xpanel_os::SupportedOs) -> Option<RenderedConfigFile> {
    use xpanel_os::SupportedOsId::{Debian, Ubuntu};
    matches!((os.id, os.major), (Debian, 13..) | (Ubuntu, 26..)).then(|| RenderedConfigFile {
        path: format!("{CONTAINERS_CONF_DIR}/90-xpanel.conf"),
        content:
            "# Managed by xPanel.\n[network]\ndefault_rootless_network_cmd = \"slirp4netns\"\n"
                .to_owned(),
        mode: 0o644,
        owner: "root".to_owned(),
        group: "root".to_owned(),
    })
}

const STORAGE_HEAD: &str = "# Managed by xPanel.\n";

/// The storage settings on the server; an unreadable file counts as one written by hand.
pub fn live_storage_conf() -> Option<String> {
    match std::fs::read_to_string(STORAGE_CONF) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        text => Some(text.unwrap_or_default()),
    }
}

/// Whether the administrator wrote the storage settings that are on the server.
pub fn storage_conf_by_hand(live: Option<&str>) -> bool {
    live.is_some_and(|text| !text.starts_with(STORAGE_HEAD))
}

/// The kernel's overlay for the image store of each account. Podman 3.4 and 4.3 choose `vfs`, a full
/// copy of every layer, before they enter the account's user namespace, where overlay works. Podman
/// needs all three lines, and a store keeps the driver it began with. `live` is the file on the
/// server: one the administrator wrote stays, also in the place of an earlier one of xPanel's.
pub fn render_storage_conf(
    os: &xpanel_os::SupportedOs,
    live: Option<&str>,
) -> Option<RenderedConfigFile> {
    use xpanel_os::SupportedOsId::{Debian, Ubuntu};
    let wanted = matches!((os.id, os.major), (Debian, 12) | (Ubuntu, 22));
    (wanted && !storage_conf_by_hand(live)).then(|| RenderedConfigFile {
        path: STORAGE_CONF.to_owned(),
        content: format!(
            "{STORAGE_HEAD}[storage]\ndriver = \"overlay\"\nrunroot = \"/run/containers/storage\"\n\
             graphroot = \"/var/lib/containers/storage\"\n"
        ),
        mode: 0o644,
        owner: "root".to_owned(),
        group: "root".to_owned(),
    })
}

/// Pull mirrors for every rootless store; `None` without a mirror, so the drop-in is removed.
pub fn render_registries_conf(policy: &CtrPolicy) -> Option<RenderedConfigFile> {
    let mut mirrors: Vec<(&str, &str)> = Vec::new();
    for r in &policy.registries {
        if let Some(m) = r.mirror.as_deref()
            && !mirrors.iter().any(|(h, _)| *h == r.host)
        {
            mirrors.push((&r.host, m));
        }
    }
    if mirrors.is_empty() {
        return None;
    }
    let mut content =
        String::from("# Managed by xPanel. Change pull mirrors on the Container engine page.\n");
    for (host, mirror) in mirrors {
        content.push_str(&format!(
            "\n[[registry]]\nprefix = \"{host}\"\nlocation = \"{host}\"\n\n[[registry.mirror]]\nlocation = \"{mirror}\"\n"
        ));
    }
    Some(RenderedConfigFile {
        path: REGISTRIES_CONF.to_owned(),
        content,
        mode: 0o644,
        owner: "root".to_owned(),
        group: "root".to_owned(),
    })
}

// ---------------------------------------------------------------- app catalog

/// One-click container app: a compose template with reviewed images, installed as a stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CtrApp {
    pub id: String,
    pub name: String,
    pub description: String,
    pub version: String,
    pub port: u16,
    pub secrets: Vec<String>,
    pub yaml: String,
}

fn single(image: &str, port: u16, target: &str) -> String {
    format!(
        "services:\n  app:\n    image: {image}:${{VERSION}}\n    restart: always\n    ports:\n      - \"${{BIND}}:${{HOST_PORT}}:{port}\"\n    volumes:\n      - ./data:{target}\n"
    )
}

const WORDPRESS: &str = "services:\n  db:\n    image: docker.io/library/mariadb:11\n    restart: always\n    environment:\n      MARIADB_DATABASE: wordpress\n      MARIADB_USER: wordpress\n      MARIADB_PASSWORD: ${DB_PASSWORD}\n      MARIADB_ROOT_PASSWORD: ${DB_ROOT_PASSWORD}\n    volumes:\n      - ./database:/var/lib/mysql\n  app:\n    image: docker.io/library/wordpress:${VERSION}\n    restart: always\n    depends_on: [db]\n    environment:\n      WORDPRESS_DB_HOST: 127.0.0.1\n      WORDPRESS_DB_NAME: wordpress\n      WORDPRESS_DB_USER: wordpress\n      WORDPRESS_DB_PASSWORD: ${DB_PASSWORD}\n    ports:\n      - \"${BIND}:${HOST_PORT}:80\"\n    volumes:\n      - ./html:/var/www/html\n";
const ADMINER: &str = "services:\n  app:\n    image: docker.io/library/adminer:${VERSION}\n    restart: always\n    ports:\n      - \"${BIND}:${HOST_PORT}:8080\"\n";

/// The apps that ship with the panel.
pub fn bundled_apps() -> Vec<CtrApp> {
    let app =
        |id: &str, name: &str, description: &str, version: &str, port, secrets: &[&str], yaml| {
            CtrApp {
                id: id.to_owned(),
                name: name.to_owned(),
                description: description.to_owned(),
                version: version.to_owned(),
                port,
                secrets: secrets.iter().map(|s| (*s).to_owned()).collect(),
                yaml,
            }
        };
    vec![
        app(
            "uptime-kuma",
            "Uptime Kuma",
            "Self-hosted uptime monitor with status pages.",
            "1",
            3001,
            &[],
            single("docker.io/louislam/uptime-kuma", 3001, "/app/data"),
        ),
        app(
            "vaultwarden",
            "Vaultwarden",
            "Password manager server compatible with Bitwarden clients.",
            "1.32.7",
            80,
            &[],
            single("docker.io/vaultwarden/server", 80, "/data"),
        ),
        app(
            "gitea",
            "Gitea",
            "Lightweight Git service with issues and pull requests.",
            "1.22",
            3000,
            &[],
            single("docker.io/gitea/gitea", 3000, "/data"),
        ),
        app(
            "n8n",
            "n8n",
            "Workflow automation with a visual editor.",
            "1.76.1",
            5678,
            &[],
            single("docker.io/n8nio/n8n", 5678, "/home/node/.n8n"),
        ),
        app(
            "adminer",
            "Adminer",
            "Database manager in a single page.",
            "4",
            8080,
            &[],
            ADMINER.to_owned(),
        ),
        app(
            "wordpress",
            "WordPress",
            "Blog and website platform with its own MariaDB.",
            "6",
            80,
            &["DB_PASSWORD", "DB_ROOT_PASSWORD"],
            WORDPRESS.to_owned(),
        ),
    ]
}

fn is_app_version(v: &str) -> bool {
    let b = v.as_bytes();
    (1..=64).contains(&b.len())
        && (b[0].is_ascii_alphanumeric() || b[0] == b'_')
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
}

fn is_secret_key(k: &str) -> bool {
    let b = k.as_bytes();
    (1..=64).contains(&b.len())
        && b[0].is_ascii_uppercase()
        && b.iter()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == b'_')
}

/// The env text of an install: the version, the bind address, the host port and the secrets.
pub fn install_env(version: &str, bind: &str, port: u16, secrets: &[(String, String)]) -> String {
    let mut env = format!("VERSION={version}\nBIND={bind}\nHOST_PORT={port}\n");
    for (k, v) in secrets {
        env.push_str(&format!("{k}={v}\n"));
    }
    env
}

fn parse_app(raw: &Value) -> Option<CtrApp> {
    let o = raw.as_object().filter(|o| {
        exact(
            o,
            &[
                "id",
                "name",
                "description",
                "version",
                "port",
                "secrets",
                "yaml",
            ],
        )
    })?;
    let line = |k: &str, max: usize| {
        o[k].as_str()
            .filter(|v| !v.is_empty() && v.chars().count() <= max && !has_control(v))
            .map(str::to_owned)
    };
    let app = CtrApp {
        id: o["id"].as_str().filter(|v| is_name(v))?.to_owned(),
        name: line("name", 64)?,
        description: line("description", 240)?,
        version: o["version"]
            .as_str()
            .filter(|v| is_app_version(v))?
            .to_owned(),
        port: o["port"]
            .as_u64()
            .and_then(|p| u16::try_from(p).ok())
            .filter(|p| *p > 0)?,
        secrets: o["secrets"]
            .as_array()
            .filter(|a| a.len() <= 8)?
            .iter()
            .map(|s| s.as_str().filter(|k| is_secret_key(k)).map(str::to_owned))
            .collect::<Option<_>>()?,
        yaml: o["yaml"].as_str()?.to_owned(),
    };
    // An app must compile with its install variables before it can reach an operator.
    let secrets: Vec<(String, String)> = app
        .secrets
        .iter()
        .map(|k| (k.clone(), "x".to_owned()))
        .collect();
    parse_compose_services(
        &app.id,
        &app.yaml,
        &install_env(&app.version, "127.0.0.1", 8080, &secrets),
    )
    .ok()?;
    Some(app)
}

fn invalid_feed() -> XpanelError {
    unchanged(
        ErrorCode::Validation,
        "the signed container catalog is malformed or not current",
        Some("catalog_invalid"),
    )
}

/// A verified feed: (sequence, expiresAt, apps).
pub fn verify_catalog(
    text: &str,
    paths: &CatalogPaths,
    now_ms: i128,
) -> Result<(u64, String, Vec<CtrApp>)> {
    if text.len() > CATALOG_MAX_BYTES {
        return Err(invalid_feed());
    }
    let trust = read_trust(&paths.keys);
    let (_, payload) = verified_payload(
        text,
        &trust,
        SIGNING_DOMAIN,
        CATALOG_MAX_BYTES,
        "the container catalog signer is not trusted",
        invalid_feed,
    )?;
    let raw: Value = serde_json::from_str(&payload).map_err(|_| invalid_feed())?;
    let o = raw
        .as_object()
        .filter(|o| {
            exact(
                o,
                &["schemaVersion", "sequence", "issuedAt", "expiresAt", "apps"],
            )
        })
        .filter(|o| o["schemaVersion"] == json!(1))
        .ok_or_else(invalid_feed)?;
    let sequence = o["sequence"]
        .as_u64()
        .filter(|s| *s >= 1)
        .ok_or_else(invalid_feed)?;
    let issued = instant_ms(&o["issuedAt"]).ok_or_else(invalid_feed)?;
    let expires = instant_ms(&o["expiresAt"]).ok_or_else(invalid_feed)?;
    let list = o["apps"]
        .as_array()
        .filter(|a| a.len() <= MAX_APPS)
        .ok_or_else(invalid_feed)?;
    if issued > now_ms + FUTURE_SKEW_MS
        || expires <= now_ms
        || expires - issued > LIFETIME_MS
        || sequence < read_floor_at(&feed_floor(paths))?
    {
        return Err(unchanged(
            ErrorCode::Validation,
            "the signed container catalog is expired or older than the stored one",
            Some("catalog_stale"),
        ));
    }
    let apps = list
        .iter()
        .map(parse_app)
        .collect::<Option<Vec<_>>>()
        .ok_or_else(invalid_feed)?;
    if apps.iter().map(|a| &a.id).collect::<BTreeSet<_>>().len() != apps.len() {
        return Err(invalid_feed());
    }
    let expires_at = o["expiresAt"].as_str().unwrap_or_default().to_owned();
    Ok((sequence, expires_at, apps))
}

fn feed_envelope(paths: &CatalogPaths) -> PathBuf {
    paths.dir.join("containers.signed.json")
}

fn feed_floor(paths: &CatalogPaths) -> PathBuf {
    paths.dir.join("containers.sequence")
}

/// The catalog in force: the signed feed over the shipped apps, or the shipped apps alone with
/// the reason the stored feed is not used.
#[derive(Debug)]
pub struct CatalogRead {
    pub source: &'static str,
    pub sequence: Option<u64>,
    pub expires_at: Option<String>,
    pub reason: Option<String>,
    pub apps: Vec<CtrApp>,
}

impl CatalogRead {
    pub fn facts(&self) -> Value {
        json!({ "source": self.source, "sequence": self.sequence, "expiresAt": self.expires_at, "reason": self.reason })
    }
}

fn overlay(signed: Vec<CtrApp>) -> Vec<CtrApp> {
    let mut apps = signed;
    for app in bundled_apps() {
        if !apps.iter().any(|a| a.id == app.id) {
            apps.push(app);
        }
    }
    apps
}

pub fn read_catalog(paths: &CatalogPaths, now_ms: i128) -> CatalogRead {
    let bundled = |reason: Option<String>| CatalogRead {
        source: "bundled",
        sequence: None,
        expires_at: None,
        reason,
        apps: bundled_apps(),
    };
    let text = match std::fs::read_to_string(feed_envelope(paths)) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return bundled(None),
        Err(_) => return bundled(Some("catalog_unreadable".to_owned())),
    };
    // The shipped apps stay installable when the stored feed lapses; the view says which is used.
    match verify_catalog(&text, paths, now_ms) {
        Ok((sequence, expires_at, apps)) => CatalogRead {
            source: "signed",
            sequence: Some(sequence),
            expires_at: Some(expires_at),
            reason: None,
            apps: overlay(apps),
        },
        Err(e) => bundled(Some(
            e.detail
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("catalog_invalid")
                .to_owned(),
        )),
    }
}

/// Verifies a feed, stores it, then raises the sequence floor.
pub fn import_catalog(paths: &CatalogPaths, text: &str, now_ms: i128) -> Result<CatalogRead> {
    let (sequence, expires_at, apps) = verify_catalog(text, paths, now_ms)?;
    crate::site_software::write_atomic(&feed_envelope(paths), text.as_bytes())?;
    if sequence > read_floor_at(&feed_floor(paths))? {
        crate::site_software::write_atomic(&feed_floor(paths), format!("{sequence}\n").as_bytes())?;
    }
    Ok(CatalogRead {
        source: "signed",
        sequence: Some(sequence),
        expires_at: Some(expires_at),
        reason: None,
        apps: overlay(apps),
    })
}

/// A feed address: https on a public host name, no credentials.
pub fn check_feed_url(url: &str) -> Result<()> {
    let bad = || {
        unchanged(
            ErrorCode::Validation,
            "the feed must be an https URL on a public host name",
            None,
        )
    };
    let rest = url.strip_prefix("https://").ok_or_else(bad)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.split(':').next().unwrap_or("");
    if !is_feed_url(url) || authority.contains('@') || !is_registry_host(host) {
        return Err(bad());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::site_software::tests::{sandbox, signer};
    use ed25519_dalek::Signer;

    fn envelope(sequence: u64, apps: Value, lifetime_days: i64) -> String {
        let now = time::OffsetDateTime::now_utc();
        let fmt = |t: time::OffsetDateTime| {
            format!(
                "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.000Z",
                t.year(),
                u8::from(t.month()),
                t.day(),
                t.hour(),
                t.minute(),
                t.second()
            )
        };
        let payload = json!({ "schemaVersion": 1, "sequence": sequence,
            "issuedAt": fmt(now - time::Duration::minutes(1)),
            "expiresAt": fmt(now + time::Duration::days(lifetime_days)), "apps": apps })
        .to_string();
        let mut signed = SIGNING_DOMAIN.as_bytes().to_vec();
        signed.extend_from_slice(payload.as_bytes());
        let signature = hex::encode(signer().sign(&signed).to_bytes());
        json!({ "keyId": "rel-1", "payload": payload, "signature": signature }).to_string()
    }

    #[test]
    fn policy_parse_keeps_public_ports_and_refuses_bad_registries() {
        let base = json!({ "registries": [{ "host": "registry.example.com:5000", "namespace": "team/apps", "mirror": "mirror.example.net/cache" }], "templates": [], "feedUrl": null });
        let p = parse_policy(&base, true).unwrap();
        assert!(
            p.public_ports,
            "an editor without the field keeps the saved choice"
        );
        assert!(is_trusted_image(
            &p,
            "registry.example.com:5000/team/apps/web:1"
        ));
        assert!(!is_trusted_image(
            &p,
            "registry.example.com:5000/other/web:1"
        ));
        assert!(!is_trusted_image(&p, "docker.io/library/nginx:1"));
        let conf = render_registries_conf(&p).unwrap();
        assert_eq!(conf.path, REGISTRIES_CONF);
        assert!(
            conf.content
                .contains("prefix = \"registry.example.com:5000\"\n")
        );
        assert!(
            conf.content
                .contains("location = \"mirror.example.net/cache\"\n")
        );
        assert!(render_registries_conf(&CtrPolicy::default()).is_none());
        let system = |id, major: u16| xpanel_os::SupportedOs {
            family: xpanel_core::OsFamily::Debian,
            id,
            version_id: major.to_string(),
            major,
            codename: String::new(),
        };
        let network = |id, major| render_network_conf(&system(id, major));
        use xpanel_os::SupportedOsId::{Debian, Ubuntu};
        assert!(network(Debian, 12).is_none() && network(Ubuntu, 24).is_none());
        assert_eq!(network(Debian, 13), network(Ubuntu, 26));
        assert!(
            network(Debian, 13)
                .unwrap()
                .content
                .contains("= \"slirp4netns\"")
        );
        let storage = |id, major, live| render_storage_conf(&system(id, major), live);
        let written = storage(Ubuntu, 22, None).unwrap();
        let again = storage(Debian, 12, Some(&written.content));
        assert_eq!(again.as_ref(), Some(&written));
        let by_hand = Some("[storage]\ndriver = \"btrfs\"\n");
        assert!(storage(Ubuntu, 22, by_hand).is_none());
        assert!(storage_conf_by_hand(by_hand) && storage_conf_by_hand(Some("")));
        assert!(!storage_conf_by_hand(Some(&written.content)) && !storage_conf_by_hand(None));
        for (id, major) in [(Ubuntu, 24), (Ubuntu, 26), (Debian, 13)] {
            assert!(storage(id, major, None).is_none());
        }
        for bad in [
            json!({ "registries": [{ "host": "Bad_Host", "namespace": null, "mirror": null }], "templates": [], "feedUrl": null }),
            json!({ "registries": [{ "host": "a.example.com", "namespace": null, "mirror": "x\"y" }], "templates": [], "feedUrl": null }),
            json!({ "registries": [], "templates": [], "feedUrl": "http://feed.example.com/x" }),
            json!({ "registries": [], "templates": [{ "name": "t", "description": "", "yaml": "nope", "env": "" }], "feedUrl": null }),
            json!({ "registries": [], "templates": [], "feedUrl": null, "extra": 1 }),
        ] {
            assert!(parse_policy(&bad, false).is_err(), "{bad}");
        }
    }

    #[test]
    fn signed_catalog_overlays_the_shipped_apps_and_refuses_rollback() {
        let (_dir, paths) = sandbox();
        let now = crate::site_software::now_ms();
        let app = json!({ "id": "whoami", "name": "Whoami", "description": "Echo server.", "version": "1.10",
            "port": 80, "secrets": [], "yaml": "services:\n  app:\n    image: docker.io/traefik/whoami:v${VERSION}\n    ports:\n      - \"${BIND}:${HOST_PORT}:80\"\n" });
        assert_eq!(read_catalog(&paths, now).source, "bundled");
        let read = import_catalog(&paths, &envelope(5, json!([app.clone()]), 30), now).unwrap();
        assert_eq!((read.source, read.sequence), ("signed", Some(5)));
        assert_eq!(read.apps[0].id, "whoami");
        assert_eq!(read.apps.len(), bundled_apps().len() + 1);
        assert_eq!(read_catalog(&paths, now).source, "signed");
        let older =
            import_catalog(&paths, &envelope(4, json!([app.clone()]), 30), now).unwrap_err();
        assert_eq!(older.detail["reason"], "catalog_stale");
        let long = import_catalog(&paths, &envelope(6, json!([app]), 120), now).unwrap_err();
        assert_eq!(long.detail["reason"], "catalog_stale");
        let host_path = json!({ "id": "evil", "name": "Evil", "description": "x", "version": "1", "port": 80, "secrets": [],
            "yaml": "services:\n  app:\n    image: docker.io/library/alpine:3\n    volumes:\n      - /etc:/host\n" });
        assert!(import_catalog(&paths, &envelope(7, json!([host_path]), 30), now).is_err());
        let mut forged: Value = serde_json::from_str(&envelope(8, json!([]), 30)).unwrap();
        forged["signature"] = json!("0".repeat(128));
        assert!(import_catalog(&paths, &forged.to_string(), now).is_err());
        assert!(check_feed_url("https://feed.example.com/apps.json").is_ok());
        for bad in [
            "http://feed.example.com/a",
            "https://user@feed.example.com/a",
            "https://127.0.0.1/a",
        ] {
            assert!(check_feed_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn bundled_apps_compile_with_their_install_values() {
        for app in bundled_apps() {
            assert!(parse_app(&json!({ "id": app.id, "name": app.name, "description": app.description,
                "version": app.version, "port": app.port, "secrets": app.secrets, "yaml": app.yaml })).is_some(), "{}", app.id);
        }
    }
}
