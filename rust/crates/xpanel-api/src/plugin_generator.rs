//! WHM User Panel Plugin Generator (`POST /api/server/plugin-generator`): builds one
//! `xpanel-plugin-package-v1` document of link items from root's fields and returns it to
//! download. Nothing is installed, unpacked, executed or fetched. Every item is checked: a plain
//! name and group, a priority, a panel path or https address, a feature that is an xPanel tool id
//! or a new `plugin:` key, and a 48 by 48 PNG or plain-SVG icon of at most 16 KiB.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value, json};
use xpanel_core::catalog::{Catalog, Surface};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_state::StateStore;

pub(crate) const FORMAT: &str = "xpanel-plugin-package-v1";
const MAX_PACKAGES: usize = 16;
const MAX_ITEMS: usize = 16;
const ICON_BYTES: usize = 16 * 1024;
const ICON_PIXELS: f64 = 48.0;
const INSTALLED_FILE: &str = "plugins/installed.json";

fn refuse(reason: &str, message: &str) -> XpanelError {
    XpanelError::with_detail(
        ErrorCode::Validation,
        message,
        [("reason".to_owned(), json!(reason))].into(),
    )
}

pub(crate) fn is_name(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// Plain text: not blank, no control character and none of `< > & "`.
pub(crate) fn is_plain(s: &str, max: usize) -> bool {
    s.chars().count() <= max
        && !s.trim().is_empty()
        && !s
            .chars()
            .any(|c| c.is_control() || matches!(c, '<' | '>' | '&' | '"'))
}

/// A panel page of this server or an https address; never a script, data or protocol-relative link.
fn is_item_uri(s: &str) -> bool {
    if s.len() > 512 {
        return false;
    }
    if s.starts_with("https://") {
        return xpanel_state::integrations::https_host(s).is_some();
    }
    let path = s.strip_suffix('/').unwrap_or(s);
    path.starts_with('/')
        && path[1..].split('/').all(|seg| {
            !seg.is_empty()
                && seg.as_bytes()[0].is_ascii_alphanumeric()
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._~-".contains(&b))
        })
}

fn is_feature(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => {
            s.strip_prefix("plugin:").is_some_and(|key| {
                (1..=57).contains(&key.len())
                    && key
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            }) || Catalog::embedded()
                .tool_by_id(s)
                .is_some_and(|t| t.surface == Surface::Xpanel)
        }
        _ => false,
    }
}

fn installed_packages(store: &StateStore) -> Result<Vec<Value>> {
    Ok(store
        .server_settings()
        .read_value_if_exists(INSTALLED_FILE)?
        .and_then(|v| v["plugins"].as_array().cloned())
        .unwrap_or_default())
}

/// Every installed item with the plugin it belongs to.
fn installed_items(store: &StateStore) -> Result<Vec<Value>> {
    let mut items = Vec::new();
    for package in installed_packages(store)? {
        for item in package["items"].as_array().into_iter().flatten() {
            let mut item = item.clone();
            item["plugin"] = package["name"].clone();
            items.push(item);
        }
    }
    Ok(items)
}

fn not_found() -> XpanelError {
    XpanelError::new(ErrorCode::NotFound, "this plugin is not installed")
}

/// An installed plugin as the package file that installs it on another server.
pub(crate) fn package(store: &StateStore, name: &str) -> Result<Value> {
    installed_packages(store)?
        .into_iter()
        .find(|p| p["name"] == name)
        .map(|p| json!({ "format": FORMAT, "name": p["name"], "items": p["items"] }))
        .ok_or_else(not_found)
}

pub(crate) fn remove(store: &StateStore, name: &str) -> Result<Value> {
    let mut plugins = installed_packages(store)?;
    let before = plugins.len();
    plugins.retain(|p| p["name"] != name);
    if plugins.len() == before {
        return Err(not_found());
    }
    let left = json!({ "plugins": plugins });
    store.server_settings().write_json(INSTALLED_FILE, &left)?;
    Ok(left)
}

/// Only the feature and its display name belong in a reseller's plan editor.
pub(crate) fn plan_features(store: &StateStore) -> Result<Value> {
    let mut features = std::collections::BTreeMap::new();
    for item in installed_items(store)? {
        if let Some(key) = item["feature"]
            .as_str()
            .filter(|s| s.starts_with("plugin:"))
        {
            features
                .entry(key.to_owned())
                .or_insert_with(|| item["name"].clone());
        }
    }
    let rows = features
        .into_iter()
        .map(|(key, label)| json!({ "key": key, "label": label }))
        .collect::<Vec<_>>();
    Ok(json!({ "pluginFeatures": rows }))
}

fn visible_items(store: &StateStore, disabled: &[String]) -> Result<Vec<Value>> {
    let mut items = installed_items(store)?;
    items.retain(|item| {
        let Some(id) = item["feature"].as_str() else {
            return item["feature"].is_null();
        };
        let key = Catalog::embedded()
            .tool_by_id(id)
            .and_then(|tool| tool.feature_key.as_deref())
            .unwrap_or(id);
        !disabled.iter().any(|d| d == key)
    });
    Ok(items)
}

/// The plugin links an account sees, by group and priority. The icon has its own address.
pub(crate) fn account_items(store: &StateStore, disabled: &[String]) -> Result<Value> {
    let mut items = visible_items(store, disabled)?;
    for item in &mut items {
        if let Some(fields) = item.as_object_mut() {
            fields.remove("icon");
        }
    }
    items.sort_by_key(|item| {
        (
            item["group"].as_str().unwrap_or_default().to_owned(),
            item["priority"].as_u64().unwrap_or(99),
            item["name"].as_str().unwrap_or_default().to_owned(),
        )
    });
    Ok(json!({ "items": items }))
}

/// The icon of one link the account may see.
pub(crate) fn account_icon(
    store: &StateStore,
    disabled: &[String],
    plugin: &str,
    id: &str,
) -> Result<Value> {
    visible_items(store, disabled)?
        .into_iter()
        .find(|item| item["plugin"] == plugin && item["id"] == id)
        .map(|item| item["icon"].clone())
        .ok_or_else(not_found)
}

fn png_size(bytes: &[u8]) -> Option<(f64, f64)> {
    const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let be =
        |at: usize| u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    (bytes.len() > 24 && bytes[..8] == SIGNATURE && be(8) == 13 && &bytes[12..16] == b"IHDR")
        .then(|| (f64::from(be(16)), f64::from(be(20))))
}

const SVG_ELEMENTS: [&str; 9] = [
    "svg", "g", "path", "circle", "ellipse", "rect", "line", "polyline", "polygon",
];
const SVG_ATTRIBUTES: [&str; 29] = [
    "xmlns",
    "width",
    "height",
    "viewBox",
    "fill",
    "fill-opacity",
    "fill-rule",
    "clip-rule",
    "stroke",
    "stroke-width",
    "stroke-opacity",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-miterlimit",
    "opacity",
    "transform",
    "d",
    "cx",
    "cy",
    "r",
    "rx",
    "ry",
    "x",
    "y",
    "x1",
    "x2",
    "y1",
    "y2",
    "points",
];

/// Allow-list scan of an SVG: only drawing elements and attributes with plain values. Scripts,
/// styles, links, entities, comments and text are refused, never cleaned. Returns the root size.
fn svg_size(text: &str) -> Option<(f64, f64)> {
    let mut rest = text.trim();
    let (mut depth, mut size) = (0usize, None);
    while !rest.is_empty() {
        if size.is_some() && depth == 0 {
            return None;
        }
        let tag = rest.strip_prefix('<')?;
        let end = tag.find('>')?;
        let (inner, after) = (&tag[..end], &tag[end + 1..]);
        rest = after.trim_start();
        if let Some(name) = inner.strip_prefix('/') {
            if !SVG_ELEMENTS.contains(&name.trim_end()) || depth == 0 {
                return None;
            }
            depth -= 1;
            continue;
        }
        let self_closing = inner.ends_with('/');
        let inner = inner.strip_suffix('/').unwrap_or(inner).trim_end();
        let (name, mut attrs) = inner.split_once(char::is_whitespace).unwrap_or((inner, ""));
        if !SVG_ELEMENTS.contains(&name) || (name == "svg") != size.is_none() {
            return None;
        }
        let (mut xmlns, mut width, mut height) = (false, None, None);
        loop {
            attrs = attrs.trim_start();
            if attrs.is_empty() {
                break;
            }
            let (key, tail) = attrs.split_once("=\"")?;
            let (value, tail) = tail.split_once('"')?;
            attrs = tail;
            if !SVG_ATTRIBUTES.contains(&key) {
                return None;
            }
            if key == "xmlns" {
                xmlns = value == "http://www.w3.org/2000/svg";
                if !xmlns {
                    return None;
                }
            } else if !value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b" #.,%()+-".contains(&b))
                || value.to_ascii_lowercase().contains("url")
            {
                return None;
            }
            match key {
                "width" => width = value.parse::<f64>().ok(),
                "height" => height = value.parse::<f64>().ok(),
                _ => {}
            }
        }
        if size.is_none() {
            if !xmlns {
                return None;
            }
            size = Some((width?, height?));
        }
        if !self_closing {
            depth += 1;
        }
    }
    (depth == 0).then_some(size).flatten()
}

fn parse_icon(raw: &Value) -> Result<Value> {
    let format = || {
        refuse(
            "plugin_icon_format",
            "an icon is a base64 PNG or plain SVG image of up to 16384 bytes",
        )
    };
    let obj = raw
        .as_object()
        .filter(|o| o.len() == 2)
        .ok_or_else(format)?;
    let kind = obj.get("type").and_then(Value::as_str).ok_or_else(format)?;
    let data = obj.get("data").and_then(Value::as_str).ok_or_else(format)?;
    let bytes = STANDARD
        .decode(data)
        .ok()
        .filter(|b| !b.is_empty() && b.len() <= ICON_BYTES && STANDARD.encode(b) == data)
        .ok_or_else(format)?;
    let size = match kind {
        "image/png" => png_size(&bytes),
        "image/svg+xml" => std::str::from_utf8(&bytes).ok().and_then(svg_size),
        _ => None,
    }
    .ok_or_else(|| {
        refuse(
            "plugin_icon_format",
            "an icon is a PNG or a plain SVG with only drawing elements",
        )
    })?;
    if size != (ICON_PIXELS, ICON_PIXELS) {
        return Err(refuse(
            "plugin_icon_size",
            "an icon is exactly 48 by 48 pixels",
        ));
    }
    Ok(json!({ "type": kind, "data": data }))
}

fn parse_item(raw: &Value) -> Result<Value> {
    const KEYS: [&str; 7] = ["id", "name", "group", "priority", "uri", "feature", "icon"];
    let obj = raw
        .as_object()
        .filter(|o| o.len() == KEYS.len() && KEYS.iter().all(|k| o.contains_key(*k)))
        .ok_or_else(|| {
            refuse(
                "plugin_item_format",
                "an item has exactly id, name, group, priority, uri, feature and icon",
            )
        })?;
    let text = |k: &str| obj[k].as_str().unwrap_or_default();
    if !is_name(text("id")) {
        return Err(refuse(
            "plugin_item_id",
            "an item id is 1 to 64 lowercase letters, digits, hyphens and underscores",
        ));
    }
    if !is_plain(text("name"), 80) {
        return Err(refuse(
            "plugin_item_name",
            "an item name is plain text of up to 80 characters",
        ));
    }
    if !is_plain(text("group"), 40) {
        return Err(refuse(
            "plugin_item_group",
            "a group is plain text of up to 40 characters",
        ));
    }
    if !obj["priority"]
        .as_u64()
        .is_some_and(|p| (1..=99).contains(&p))
    {
        return Err(refuse("plugin_item_priority", "a priority is 1 to 99"));
    }
    if !is_item_uri(text("uri")) {
        return Err(refuse(
            "plugin_item_uri",
            "an address is a panel path or an https URL",
        ));
    }
    if !is_feature(&obj["feature"]) {
        return Err(refuse(
            "plugin_item_feature",
            "a feature is null, an xPanel tool id or plugin: and a new key",
        ));
    }
    Ok(json!({
        "id": obj["id"], "name": obj["name"], "group": obj["group"], "priority": obj["priority"],
        "uri": obj["uri"], "feature": obj["feature"], "icon": parse_icon(&obj["icon"])?,
    }))
}

fn conflict(reason: &str, message: &str) -> XpanelError {
    XpanelError::with_detail(
        ErrorCode::Conflict,
        message,
        [("reason".to_owned(), json!(reason))].into(),
    )
}

/// The package for `name` and `items`, checked against the installed plugins: a plugin of the same
/// name needs `overwrite`, and an item id another plugin holds never moves silently.
pub(crate) fn generate(store: &StateStore, body: &Map<String, Value>) -> Result<Value> {
    if body.len() != 3
        || !["name", "items", "overwrite"]
            .iter()
            .all(|k| body.contains_key(*k))
    {
        return Err(invalid_fields());
    }
    let name = body["name"]
        .as_str()
        .filter(|n| is_name(n))
        .ok_or_else(|| {
            refuse(
                "plugin_name",
                "a plugin name is 1 to 64 lowercase letters, digits, hyphens and underscores",
            )
        })?;
    let overwrite = body["overwrite"]
        .as_bool()
        .ok_or_else(|| refuse("plugin_overwrite", "overwrite is true or false"))?;
    let raw_items = body["items"]
        .as_array()
        .filter(|l| (1..=MAX_ITEMS).contains(&l.len()))
        .ok_or_else(|| refuse("plugin_items", "a plugin has 1 to 16 items"))?;
    let items: Vec<Value> = raw_items.iter().map(parse_item).collect::<Result<_>>()?;
    let mut ids: Vec<&str> = items.iter().filter_map(|i| i["id"].as_str()).collect();
    ids.sort_unstable();
    ids.dedup();
    if ids.len() != items.len() {
        return Err(refuse(
            "plugin_item_duplicate",
            "item ids must be unique in a plugin",
        ));
    }
    let installed = installed_packages(store)?;
    let same = |p: &Value| p["name"].as_str() == Some(name);
    if installed.iter().any(same) && !overwrite {
        return Err(conflict(
            "plugin_exists",
            "a plugin with this name is installed; overwrite it explicitly",
        ));
    }
    let taken = installed.iter().filter(|p| !same(p)).any(|p| {
        p["items"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|i| i["id"].as_str().is_some_and(|id| ids.contains(&id)))
    });
    if taken {
        return Err(conflict(
            "plugin_item_exists",
            "another plugin uses one of these item ids",
        ));
    }
    if !installed.iter().any(same) && installed.len() >= MAX_PACKAGES {
        return Err(conflict(
            "plugin_limit",
            "at most 16 plugins can be installed",
        ));
    }
    Ok(json!({ "format": FORMAT, "name": name, "items": items }))
}

/// The installed record for a `{ package, overwrite }` import: the package passes the same item,
/// name and conflict checks as a generated one, and is stored with its digest and installer.
pub(crate) fn install_record(store: &StateStore, body: &Value, installer: &str) -> Result<Value> {
    let fields = body
        .as_object()
        .filter(|o| o.len() == 2 && o.contains_key("package") && o.contains_key("overwrite"));
    let Some(fields) = fields else {
        return Err(XpanelError::new(
            ErrorCode::Validation,
            "exactly package and overwrite are required",
        ));
    };
    let pkg = fields["package"]
        .as_object()
        .filter(|p| p.len() == 3 && p.get("format").and_then(Value::as_str) == Some(FORMAT))
        .filter(|p| p.contains_key("name") && p.contains_key("items"))
        .ok_or_else(|| {
            refuse(
                "plugin_package_format",
                "the package is not an xpanel-plugin-package-v1 document",
            )
        })?;
    let mut checked = Map::new();
    checked.insert("name".to_owned(), pkg["name"].clone());
    checked.insert("items".to_owned(), pkg["items"].clone());
    checked.insert("overwrite".to_owned(), fields["overwrite"].clone());
    let mut record = generate(store, &checked)?;
    let digest = crate::sha256_hex_bytes(record.to_string().as_bytes());
    record["sha256"] = json!(digest);
    record["installedAt"] = json!(xpanel_state::now_iso_utc());
    record["installedBy"] = json!(installer);
    Ok(record)
}

fn invalid_fields() -> XpanelError {
    XpanelError::new(
        ErrorCode::Validation,
        "exactly name, items and overwrite are required",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svg_icons_hold_only_drawing_elements() {
        let ok = r##"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48" viewBox="0 0 48 48"><rect x="0" y="0" width="48" height="48" fill="#123"/><g><path d="M0 0L48 48"/></g></svg>"##;
        assert_eq!(svg_size(ok), Some((48.0, 48.0)));
        for bad in [
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48"><script>x</script></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48" onload="x()"></svg>"#,
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48"><rect fill="url(#a)"/></svg>"##,
            r#"<svg width="48" height="48"></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48"></svg><svg></svg>"#,
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="48" height="48">text</svg>"#,
        ] {
            assert!(svg_size(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn png_size_reads_the_header() {
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13];
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&48u32.to_be_bytes());
        png.extend_from_slice(&48u32.to_be_bytes());
        png.push(8);
        assert_eq!(png_size(&png), Some((48.0, 48.0)));
        assert!(png_size(b"GIF89a").is_none());
    }

    #[test]
    fn item_addresses_are_panel_paths_or_https() {
        assert!(is_item_uri("/frontend/tools"));
        assert!(is_item_uri("https://docs.example.com/x"));
        for bad in [
            "javascript:alert(1)",
            "//evil.example",
            "/a/../b",
            "data:x",
            "http://x.example",
        ] {
            assert!(!is_item_uri(bad), "{bad}");
        }
        assert!(is_feature(&json!("plugin:my_key")));
        assert!(!is_feature(&json!("plugin:")));
    }
}
