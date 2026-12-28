//! `/api/server/settings` and `/api/server/hostname`: the server-wide settings in `server.json`.
//! The page sends the whole settings object it read; a key it leaves out keeps its saved value.
//! Settings other workspaces own (default site, FTP, SSH) and the ports that would lock the owner
//! out (panel, SSH) are refused here unless unchanged.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_state::{
    DefaultSitePolicy, DefaultSiteResponse, MutationOptions, PassivePorts, ServerFtpSettings,
    ServerSettings, StateStore, StoredServerSettings,
};

/// Keys this route never changes, with the workspace that does.
const GUARDED: &[(&str, &str)] = &[
    ("defaultSite", "the default site workspace"),
    ("ftp", "the FTP server workspace"),
    ("ssh", "the SSH workspace"),
    ("sshPort", "the SSH workspace"),
    ("panelPort", "the panel access workspace"),
];

fn refused(key: &str, workspace: &str) -> XpanelError {
    XpanelError::with_detail(
        ErrorCode::Validation,
        format!("use {workspace} to change {key}"),
        BTreeMap::from([
            ("field".to_owned(), Value::String(key.to_owned())),
            (
                "reason".to_owned(),
                Value::String("guarded_setting".to_owned()),
            ),
        ]),
    )
}

/// `GET /api/server/settings`: `{settings, setupComplete}`; `settings` is null before setup.
pub(crate) fn get(store: &StateStore) -> Result<Value> {
    let stored = store.get_server_settings()?;
    Ok(json!({
        "setupComplete": stored.as_ref().is_some_and(|s| s.setup_completed_at.is_some()),
        "settings": stored.map(|s| s.settings),
    }))
}

/// The largest upload to a site, in MiB, as every layer applies it: the web server's
/// `clientMaxBodyMb`. Pages that only show it read it here.
pub(crate) fn largest_upload_mb(store: &StateStore) -> Result<u64> {
    let web = store.get_server_settings()?.and_then(|s| s.settings.web);
    Ok(web.map_or_else(
        || xpanel_os::ServerWebSettings::default().client_max_body_mb,
        |w| w.client_max_body_mb,
    ))
}

/// `PUT /api/server/settings`: the settings object, plus `markSetupComplete` (default true).
pub(crate) fn put(store: &StateStore, body: &Value, opts: &MutationOptions) -> Result<Value> {
    let mut input: Map<String, Value> = body.as_object().cloned().ok_or_else(|| {
        XpanelError::new(ErrorCode::Validation, "server settings must be an object")
    })?;
    let mark_complete = match input.remove("markSetupComplete") {
        None => true,
        Some(Value::Bool(b)) => b,
        Some(_) => {
            return Err(XpanelError::new(
                ErrorCode::Validation,
                "markSetupComplete must be true or false",
            ));
        }
    };
    // The host's PHP-FPM versions, put here by the API, never by the caller.
    let installed: Vec<String> = input
        .remove("_installedPhp")
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let current = store.get_server_settings()?;
    let mut merged = match &current {
        Some(s) => object_of(&s.settings),
        // The first save takes xPanel's own tuning for what it leaves out, never a host name,
        // nameservers, contact or PHP version: those the caller gives or the host has.
        None => {
            let mut base = object_of(&crate::default_server_settings());
            for key in ["hostname", "nameservers", "adminEmail", "defaultPhpVersion"] {
                base.remove(key);
            }
            base
        }
    };
    if current.is_some() {
        for (key, workspace) in GUARDED {
            if let Some(given) = input.get(*key)
                && merged.get(*key).unwrap_or(&Value::Null) != given
            {
                return Err(refused(key, workspace));
            }
        }
    } else if input.contains_key("defaultSite")
        || input.contains_key("ftp")
        || input.contains_key("ssh")
    {
        return Err(refused("defaultSite, ftp and ssh", "their own workspaces"));
    }
    // A `web` given in part keeps the saved values, or xPanel's defaults, of the keys it leaves out.
    if let Some(Value::Object(given)) = input.remove("web") {
        let mut web = match merged.remove("web") {
            Some(Value::Object(saved)) => saved,
            _ => object_of(&xpanel_os::ServerWebSettings::default()),
        };
        web.extend(given);
        input.insert("web".to_owned(), Value::Object(web));
    }
    merged.extend(input);
    let mut next: ServerSettings = serde_json::from_value(Value::Object(merged)).map_err(|e| {
        XpanelError::new(
            ErrorCode::Validation,
            format!("invalid server settings: {e}"),
        )
    })?;
    if next.default_php_version.is_none() {
        next.default_php_version = crate::server_php::host_default_version(&installed);
    }
    let mut saved = store.save_server_settings(&next, None, opts)?;
    if mark_complete {
        saved = store.mark_setup_completed(opts)?;
    }
    Ok(json!({
        "settings": saved.settings,
        "setupComplete": saved.setup_completed_at.is_some(),
    }))
}

fn object_of(value: &impl serde::Serialize) -> Map<String, Value> {
    match serde_json::to_value(value) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

/// The saved settings before a change, put back when the host refuses to apply it: a refused
/// engine switch must not stay saved, or every later apply would fail on it again.
pub(crate) struct Undo {
    before: Option<StoredServerSettings>,
    after: Option<StoredServerSettings>,
}

impl Undo {
    pub(crate) fn before(store: &StateStore) -> Result<Self> {
        Ok(Self {
            before: store.get_server_settings()?,
            after: None,
        })
    }

    pub(crate) fn saved(mut self, store: &StateStore) -> Result<Self> {
        self.after = store.get_server_settings()?;
        Ok(self)
    }

    /// True when the previous settings are saved again; false when there were none or another
    /// change saved over this one since.
    pub(crate) fn restore(&self, store: &StateStore) -> Result<bool> {
        let Some(before) = &self.before else {
            return Ok(false);
        };
        if store.get_server_settings()? != self.after {
            return Ok(false);
        }
        store.save_server_settings(
            &before.settings,
            before.setup_completed_at.clone(),
            &MutationOptions::default(),
        )?;
        Ok(true)
    }
}

/// `POST /api/server/hostname`: `{hostname}`; the answer names the previous one.
pub(crate) fn set_hostname(
    store: &StateStore,
    body: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    let hostname = body
        .get("hostname")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .ok_or_else(|| XpanelError::new(ErrorCode::Validation, "hostname is required"))?;
    let current = store.get_server_settings()?.map(|s| s.settings);
    let previous = current.as_ref().map(|s| s.hostname.clone());
    let mut next = current.unwrap_or_else(crate::default_server_settings);
    hostname.clone_into(&mut next.hostname);
    let saved = store.save_server_settings(&next, None, opts)?;
    Ok(json!({
        "hostname": saved.settings.hostname,
        "previousHostname": previous,
        "settings": saved.settings,
    }))
}

/// What the host reports as its running host name, for the answer to a hostname change.
pub(crate) fn kernel_hostname() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// Pure-FTPd's values while nothing is saved; the agent renders the same ones.
fn default_ftp() -> ServerFtpSettings {
    ServerFtpSettings {
        enabled: true,
        tls: "required".to_owned(),
        tls_cipher_suite: "HIGH".to_owned(),
        anonymous: false,
        anonymous_uploads: false,
        max_idle_minutes: 15,
        max_connections: 150,
        max_connections_per_ip: 8,
        passive_ports: PassivePorts {
            min: 30000,
            max: 35000,
        },
        broken_clients: false,
        listing_limit: 10000,
    }
}

/// `GET /api/server/ftp/settings`: `{settings, saved}`.
pub(crate) fn ftp_get(store: &StateStore) -> Result<Value> {
    let saved = store.get_server_settings()?.and_then(|s| s.settings.ftp);
    Ok(json!({ "saved": saved.is_some(), "settings": saved.unwrap_or_else(default_ftp) }))
}

fn invalid(message: &str) -> XpanelError {
    XpanelError::new(ErrorCode::Validation, message)
}

/// Cleartext-only FTP is not offered: TLS is required or optional. Every value lands in the
/// Pure-FTPd configuration, so each is bounded here.
fn parse_ftp(v: &Value) -> Result<ServerFtpSettings> {
    const KEYS: usize = 11;
    if v.as_object().map(Map::len) != Some(KEYS) {
        return Err(invalid(
            "settings must hold exactly the eleven FTP settings",
        ));
    }
    let f: ServerFtpSettings = serde_json::from_value(v.clone())
        .map_err(|e| invalid(&format!("invalid FTP settings: {e}")))?;
    if !matches!(f.tls.as_str(), "required" | "optional") {
        return Err(invalid(
            "tls must be required or optional; plaintext-only FTP is forbidden",
        ));
    }
    if f.tls_cipher_suite.is_empty()
        || f.tls_cipher_suite.len() > 256
        || !f
            .tls_cipher_suite
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b":+!@=_-".contains(&b))
    {
        return Err(invalid("tlsCipherSuite must be an OpenSSL cipher list"));
    }
    let within = |n: u64, min: u64, max: u64| (min..=max).contains(&n);
    if f.passive_ports.min < 1024 || f.passive_ports.min >= f.passive_ports.max {
        return Err(invalid(
            "passivePorts must run from 1024 upward, min below max",
        ));
    }
    if f.anonymous_uploads && !f.anonymous {
        return Err(invalid("anonymous uploads need anonymous logins"));
    }
    if !within(f.max_idle_minutes, 1, 1440)
        || !within(f.max_connections, 1, 10000)
        || !within(f.max_connections_per_ip, 1, 1000)
        || !within(f.listing_limit, 100, 100_000)
    {
        return Err(invalid(
            "maxIdleMinutes 1-1440, maxConnections 1-10000, maxConnectionsPerIp 1-1000 and listingLimit 100-100000 are the allowed ranges",
        ));
    }
    Ok(f)
}

/// `PUT /api/server/ftp/settings`: exactly `{settings}`.
pub(crate) fn ftp_put(store: &StateStore, body: &Value, opts: &MutationOptions) -> Result<Value> {
    let settings = body
        .as_object()
        .filter(|o| o.len() == 1)
        .and_then(|o| o.get("settings"))
        .ok_or_else(|| invalid("exactly settings is required"))?;
    let ftp = parse_ftp(settings)?;
    let mut srv = store
        .get_server_settings()?
        .map(|s| s.settings)
        .ok_or_else(|| {
            XpanelError::new(
                ErrorCode::PreconditionFailed,
                "server settings are not set up yet",
            )
        })?;
    srv.ftp = Some(ftp);
    let saved = store.save_server_settings(&srv, None, opts)?;
    Ok(json!({ "saved": true, "settings": saved.settings.ftp }))
}

/// `PUT /api/server/default-site`: exactly `{policy, expectedRevision}`, the revision the page read.
pub(crate) fn default_site_put(
    store: &StateStore,
    body: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    let obj = body
        .as_object()
        .filter(|o| o.len() == 2 && o.contains_key("policy"))
        .ok_or_else(|| invalid("default-site policy and saved revision are required"))?;
    let current = crate::workspace_views::build_server_default_site(store)?;
    if obj.get("expectedRevision") != current["configuration"].get("revision") {
        return Err(XpanelError::new(
            ErrorCode::Conflict,
            "default-site configuration changed; reload before retrying",
        ));
    }
    let mut policy: DefaultSitePolicy = serde_json::from_value(obj["policy"].clone())
        .map_err(|e| invalid(&format!("invalid default site policy: {e}")))?;
    if policy.response != DefaultSiteResponse::Redirect {
        policy.redirect_to = None;
    }
    if policy.response != DefaultSiteResponse::Site {
        policy.site = None;
    }
    let rendered: xpanel_os::types::DefaultSitePolicy =
        serde_json::from_value(serde_json::to_value(&policy).unwrap_or(Value::Null))
            .map_err(|e| invalid(&format!("invalid default site policy: {e}")))?;
    xpanel_os::web::validate_default_site_policy(&rendered)?;
    if let Some(site) = policy.site.as_deref()
        && store.get_domain(site)?.is_none()
    {
        return Err(invalid("the default site must be a hosted domain"));
    }
    let mut srv = store
        .get_server_settings()?
        .map(|s| s.settings)
        .ok_or_else(|| {
            XpanelError::new(
                ErrorCode::PreconditionFailed,
                "server settings are not set up yet",
            )
        })?;
    srv.default_site = Some(policy);
    store.save_server_settings(&srv, None, opts)?;
    crate::workspace_views::build_server_default_site(store)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_without_a_default_php_take_the_version_the_host_runs() {
        let dir = crate::test_dir::TestDir::new("xpanel-settings-php");
        let store = StateStore::new(xpanel_state::StateStoreConfig {
            root: dir.to_path_buf(),
            state_gid: None,
        });
        let opts = MutationOptions::default();
        let mut body = serde_json::to_value(crate::default_server_settings()).unwrap();
        for key in ["defaultPhpVersion", "defaultSite", "ftp", "ssh"] {
            body.as_object_mut().unwrap().remove(key);
        }
        body["hostname"] = json!("host.example.net");
        body["nameservers"] = json!(["ns1.example.net", "ns2.example.net"]);
        body["adminEmail"] = json!("admin@example.net");
        let put_with = |installed: Value| {
            let mut b = body.clone();
            b["_installedPhp"] = installed;
            put(&store, &b, &opts).unwrap()["settings"]["defaultPhpVersion"].clone()
        };
        // A server installed with `--php=8.5` runs only that; the release default where the host has it.
        assert_eq!(put_with(json!(["8.5"])), json!("8.5"));
        let mut cleared = store.get_server_settings().unwrap().unwrap().settings;
        cleared.default_php_version = None;
        store.save_server_settings(&cleared, None, &opts).unwrap();
        assert_eq!(put_with(json!(["7.4", "8.3", "8.4"])), json!("8.3"));
        // A saved default stays; an unread host leaves it unset.
        assert_eq!(put_with(json!(["8.5"])), json!("8.3"));
        cleared.default_php_version = None;
        store.save_server_settings(&cleared, None, &opts).unwrap();
        assert_eq!(put_with(Value::Null), Value::Null);
    }

    #[test]
    fn a_first_save_takes_xpanels_tuning_but_never_a_name_or_contact_of_its_own() {
        let dir = crate::test_dir::TestDir::new("xpanel-settings-first");
        let store = StateStore::new(xpanel_state::StateStoreConfig {
            root: dir.to_path_buf(),
            state_gid: None,
        });
        let opts = MutationOptions::default();
        let identity = json!({
            "hostname": "host.example.net",
            "nameservers": ["ns1.example.net", "ns2.example.net"],
            "adminEmail": "admin@example.net",
            "web": { "clientMaxBodyMb": 1024 },
            "_installedPhp": ["8.5"],
        });
        for missing in ["hostname", "nameservers", "adminEmail"] {
            let mut body = identity.clone();
            body.as_object_mut().unwrap().remove(missing);
            let e = put(&store, &body, &opts).unwrap_err();
            assert!(e.message.contains(missing), "{missing}: {}", e.message);
            assert!(store.get_server_settings().unwrap().is_none());
        }
        let saved = put(&store, &identity, &opts).unwrap();
        assert_eq!(saved["setupComplete"], json!(true));
        let mut want = serde_json::to_value(crate::default_server_settings()).unwrap();
        want["hostname"] = json!("host.example.net");
        want["nameservers"] = json!(["ns1.example.net", "ns2.example.net"]);
        want["adminEmail"] = json!("admin@example.net");
        want["defaultPhpVersion"] = json!("8.5");
        let mut web = serde_json::to_value(xpanel_os::ServerWebSettings::default()).unwrap();
        web["clientMaxBodyMb"] = json!(1024);
        want["web"] = web;
        assert_eq!(saved["settings"], want);
        // The site backend's ports are never the ones the panel's own API answers on.
        assert_eq!(
            [&want["backendPort"], &want["backendTlsPort"]],
            [&json!(8080), &json!(8443)]
        );
        // A later `web` given in part keeps the saved values of the keys it leaves out.
        let later = put(&store, &json!({ "web": { "timeoutSec": 60 } }), &opts).unwrap();
        assert_eq!(later["settings"]["web"]["clientMaxBodyMb"], json!(1024));
        assert_eq!(later["settings"]["web"]["timeoutSec"], json!(60));
    }
}
