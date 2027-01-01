//! The server-wide container trust policy.
//!
//! The policy (`server/containers/policy.json`, root only) names the registries images may come
//! from, their pull mirrors, the stack templates and whether a stack may publish a port on every
//! address. Mirrors reach every rootless store through one containers-registries.conf(5) drop-in
//! the compiler renders.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::account_runtime::{
    CONTAINER_REGISTRIES, container_image_host, is_image_segment, is_name, is_registry_host,
};
use crate::ctr_compose::{MAX_NOTES, check_compose_syntax, parse_stack_env};
use crate::error::xpanel_err_detail;
use crate::reconciler::RenderedConfigFile;
use crate::state_store::read_json_if_exists;

pub const STATE_DIR: &str = "server/containers";
pub const REGISTRIES_CONF: &str = "/etc/containers/registries.conf.d/90-xpanel.conf";
/// Podman reads it as the account, so every level of it is open to all.
pub const CONTAINERS_CONF_DIR: &str = "/etc/containers/containers.conf.d";
pub const STORAGE_CONF: &str = "/etc/containers/storage.conf";
const MAX_REGISTRIES: usize = 32;
const MAX_TEMPLATES: usize = 50;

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
#[serde(rename_all = "camelCase")]
pub struct CtrPolicy {
    pub registries: Vec<CtrRegistry>,
    pub templates: Vec<CtrTemplate>,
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
            exact(o, &["registries", "templates"])
                || exact(o, &["registries", "templates", "publicPorts"])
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
    if p.registries.len() > MAX_REGISTRIES || p.templates.len() > MAX_TEMPLATES {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_parse_keeps_public_ports_and_refuses_bad_registries() {
        let base = json!({ "registries": [{ "host": "registry.example.com:5000", "namespace": "team/apps", "mirror": "mirror.example.net/cache" }], "templates": [] });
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
            json!({ "registries": [{ "host": "Bad_Host", "namespace": null, "mirror": null }], "templates": [] }),
            json!({ "registries": [{ "host": "a.example.com", "namespace": null, "mirror": "x\"y" }], "templates": [] }),
            json!({ "registries": [], "templates": [{ "name": "t", "description": "", "yaml": "nope", "env": "" }] }),
            json!({ "registries": [], "templates": [], "extra": 1 }),
        ] {
            assert!(parse_policy(&bad, false).is_err(), "{bad}");
        }
    }
}
