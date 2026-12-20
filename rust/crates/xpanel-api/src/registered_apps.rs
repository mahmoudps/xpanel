//! Registered applications: links to other administration tools. xWHM shows an entry to root and to
//! resellers who hold one of the privileges it names; nothing is fetched or run.

use serde_json::{Value, json};
use xpanel_core::authz::ResellerAcl;
use xpanel_core::{ErrorCode, XpanelError};
use xpanel_state::{Reseller, StateStore};

use crate::plugin_generator::{is_name, is_plain};

type Result<T> = xpanel_core::Result<T>;

const FILE: &str = "registered-apps.json";
const MAX_APPS: usize = 64;

fn apps(store: &StateStore) -> Result<Vec<Value>> {
    Ok(store
        .server_settings()
        .read_value_if_exists(FILE)?
        .and_then(|v| v["apps"].as_array().cloned())
        .unwrap_or_default())
}

fn write(store: &StateStore, apps: Vec<Value>) -> Result<Value> {
    let saved = json!({ "apps": apps });
    store.server_settings().write_json(FILE, &saved)?;
    Ok(saved)
}

fn refuse(field: &str, message: &str) -> XpanelError {
    XpanelError::with_detail(
        ErrorCode::Validation,
        message,
        [("field".to_owned(), json!(field))].into(),
    )
}

fn parse(body: &Value) -> Result<Value> {
    let fields = ["name", "displayName", "url", "acls"];
    if !body
        .as_object()
        .is_some_and(|o| o.len() == fields.len() && fields.iter().all(|f| o.contains_key(*f)))
    {
        return Err(refuse(
            "name",
            "an application has exactly name, displayName, url and acls",
        ));
    }
    let text = |f: &str| body[f].as_str().unwrap_or_default();
    if !is_name(text("name")) {
        return Err(refuse(
            "name",
            "an application name is 1 to 64 lowercase letters, digits, hyphens and underscores",
        ));
    }
    if !is_plain(text("displayName"), 80) {
        return Err(refuse(
            "displayName",
            "a display name is plain text of up to 80 characters",
        ));
    }
    if xpanel_state::integrations::https_host(text("url")).is_none() {
        return Err(refuse("url", "an application address is an https URL"));
    }
    let acls: Option<Vec<&str>> = body["acls"].as_array().and_then(|list| {
        list.iter()
            .map(|a| {
                a.as_str()
                    .and_then(ResellerAcl::parse)
                    .map(ResellerAcl::as_str)
            })
            .collect()
    });
    let mut acls = acls.ok_or_else(|| refuse("acls", "acls lists reseller privileges"))?;
    acls.sort_unstable();
    acls.dedup();
    Ok(json!({
        "name": text("name"), "displayName": text("displayName"), "url": text("url"), "acls": acls,
    }))
}

pub(crate) fn list(store: &StateStore) -> Result<Value> {
    Ok(json!({ "apps": apps(store)? }))
}

/// Registers an application, or replaces the one with the same name.
pub(crate) fn save(store: &StateStore, body: &Value) -> Result<Value> {
    let app = parse(body)?;
    let mut apps = apps(store)?;
    apps.retain(|a| a["name"] != app["name"]);
    if apps.len() >= MAX_APPS {
        return Err(XpanelError::new(
            ErrorCode::Conflict,
            "at most 64 applications can be registered",
        ));
    }
    apps.push(app);
    apps.sort_by_key(|a| a["displayName"].as_str().unwrap_or_default().to_lowercase());
    write(store, apps)
}

pub(crate) fn remove(store: &StateStore, name: &str) -> Result<Value> {
    let mut apps = apps(store)?;
    let before = apps.len();
    apps.retain(|a| a["name"] != name);
    if apps.len() == before {
        return Err(XpanelError::new(
            ErrorCode::NotFound,
            "this application is not registered",
        ));
    }
    write(store, apps)
}

/// The links one administrator sees; `None` is root.
pub(crate) fn visible(store: &StateStore, reseller: Option<&Reseller>) -> Result<Value> {
    let shown: Vec<Value> = apps(store)?
        .iter()
        .filter(|app| {
            reseller.is_none_or(|r| {
                app["acls"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .any(|acl| r.acl.iter().any(|held| held == acl))
            })
        })
        .map(|app| json!({ "name": app["name"], "label": app["displayName"], "url": app["url"] }))
        .collect();
    Ok(json!(shown))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_application_is_an_https_link_for_known_privileges() {
        let app = |url: &str, acls: Value| json!({ "name": "billing", "displayName": "Billing", "url": url, "acls": acls });
        let ok = parse(&app(
            "https://billing.example.test/admin",
            json!(["transfer", "edit-account", "transfer"]),
        ))
        .unwrap();
        assert_eq!(ok["acls"], json!(["edit-account", "transfer"]));
        for bad in [
            app("http://billing.example.test/", json!([])),
            app("javascript:alert(1)", json!([])),
            app("https://user@billing.example.test/", json!([])),
            app("https://billing.example.test/", json!(["everything"])),
            json!({ "name": "billing", "displayName": "Billing", "url": "https://a.example.test/" }),
        ] {
            assert!(parse(&bad).is_err(), "{bad}");
        }
    }
}
