//! WHM Theme Manager (`/api/server/themes`) and the interface's theme loader
//! (`/api/auth/ui-themes/{id}/tokens.css`). A theme package carries only colors and corner radii
//! over the built-in theme, with a light and a dark token set and a 4.5:1 contrast check; it holds
//! no CSS, markup, script or file, so nothing can leak between themes or move a control. Root
//! installs, clones, downloads and deletes packages; each is one file,
//! `server/panel/themes/<id>.json`, holding the validated package and its SHA-256. Any signed-in
//! principal may choose an installed package as its interface theme; the interface then loads the
//! package's token stylesheet, scoped to `data-ui-theme="<id>"`, so the built-in theme's output
//! never changes. A file that was altered, is not a regular file or no longer validates is listed
//! as invalid and never served.

use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;

use serde::Serialize;
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_state::StateStore;

/// The interface theme every release ships; it is the default, the base of every package and
/// never a package.
pub(crate) const BUILT_IN: &str = "default";
/// Every theme the release ships, the default first. `tools-grid` changes the layout and takes no
/// package. Matches `BUILT_IN_UI_THEMES` in `apps/ui/src/themes/registry.ts`.
pub(crate) const BUILT_INS: [&str; 2] = [BUILT_IN, "tools-grid"];

fn is_built_in(id: &str) -> bool {
    BUILT_INS.contains(&id)
}
const FORMAT: &str = "xpanel-theme-package-v1";
pub(crate) const MAX_BYTES: usize = 64 * 1024;
const MAX_PACKAGES: usize = 16;
const NAME_MAX: usize = 40;
const DIR: &str = "panel/themes";

/// The built-in theme's package contract: which tokens a package must and may set.
const REQUIRED: [&str; 4] = ["--accent", "--bg", "--surface", "--text"];
const OPTIONAL: [&str; 20] = [
    "--subtle",
    "--sunken",
    "--line",
    "--line-strong",
    "--text-2",
    "--muted",
    "--focus",
    "--accent-fill",
    "--accent-fill-hover",
    "--accent-soft",
    "--accent-line",
    "--on-accent",
    "--nav",
    "--nav-2",
    "--nav-line",
    "--nav-text",
    "--nav-muted",
    "--nav-strong",
    "--radius-card-val",
    "--radius-control-val",
];
const RADII: [&str; 2] = ["--radius-card-val", "--radius-control-val"];
const CONTRAST: [(&str, &str); 2] = [("--text", "--surface"), ("--text", "--bg")];
/// The built-in theme's shipped values (`apps/ui/src/tokens/tokens.css`), used to clone it.
const DEFAULT_LIGHT: [(&str, &str); 4] = [
    ("--accent", "#0a6a5f"),
    ("--bg", "#f4f6fa"),
    ("--surface", "#ffffff"),
    ("--text", "#0b1220"),
];
const DEFAULT_DARK: [(&str, &str); 4] = [
    ("--accent", "#4fe0c2"),
    ("--bg", "#090d16"),
    ("--surface", "#111827"),
    ("--text", "#f1f5f9"),
];

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct Tokens {
    light: BTreeMap<String, String>,
    dark: BTreeMap<String, String>,
}

/// A validated package; its field order is the digest's canonical JSON.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct ThemePackage {
    format: &'static str,
    id: String,
    name: String,
    version: String,
    base: String,
    tokens: Tokens,
}

struct Record {
    package: ThemePackage,
    sha256: String,
    installed_at: String,
    installed_by: String,
}

fn refuse(reason: &str, message: &str) -> XpanelError {
    XpanelError::with_detail(
        ErrorCode::Validation,
        message,
        [("reason".to_owned(), json!(reason))].into(),
    )
}

fn reason_error(code: ErrorCode, reason: &str, message: &str) -> XpanelError {
    XpanelError::with_detail(code, message, [("reason".to_owned(), json!(reason))].into())
}

fn not_found() -> XpanelError {
    XpanelError::new(ErrorCode::NotFound, "theme package not found")
}

/// 2 to 32 lowercase letters, digits and dashes, starting with a letter: never a path.
fn is_id(s: &str) -> bool {
    (2..=32).contains(&s.len())
        && s.as_bytes()[0].is_ascii_lowercase()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn is_version(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|p| {
            (1..=6).contains(&p.len())
                && p.bytes().all(|b| b.is_ascii_digit())
                && (p.len() == 1 || !p.starts_with('0'))
        })
}

fn is_color(s: &str) -> bool {
    s.len() == 7
        && s.starts_with('#')
        && s[1..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_radius(s: &str) -> bool {
    s.strip_suffix("px")
        .filter(|n| (1..=2).contains(&n.len()) && (n.len() == 1 || !n.starts_with('0')))
        .and_then(|n| n.parse::<u8>().ok())
        .is_some_and(|n| n <= 32)
}

fn is_plain_name(s: &str) -> bool {
    s.chars().count() <= NAME_MAX
        && !s.trim().is_empty()
        && !s
            .chars()
            .any(|c| c.is_control() || matches!(c, '<' | '>' | '&' | '"'))
}

fn channel(hex: &str, at: usize) -> f64 {
    let v = f64::from(u8::from_str_radix(&hex[at..at + 2], 16).unwrap_or(0)) / 255.0;
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn luminance(hex: &str) -> f64 {
    0.2126 * channel(hex, 1) + 0.7152 * channel(hex, 3) + 0.0722 * channel(hex, 5)
}

/// WCAG 2.2 contrast ratio of two opaque `#rrggbb` colors.
fn contrast_ratio(a: &str, b: &str) -> f64 {
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

fn has_exact_keys(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> bool {
    obj.len() == keys.len() && keys.iter().all(|k| obj.contains_key(*k))
}

/// Strict package grammar with a stable reason for every refusal.
pub(crate) fn parse(raw: &Value) -> Result<ThemePackage> {
    let obj = raw
        .as_object()
        .filter(|o| has_exact_keys(o, &["format", "id", "name", "version", "base", "tokens"]))
        .filter(|o| o["format"] == FORMAT)
        .ok_or_else(|| {
            refuse(
                "package_format",
                "the package is not an xpanel-theme-package-v1 manifest with exactly format, id, \
                 name, version, base and tokens",
            )
        })?;
    let id = obj["id"].as_str().filter(|s| is_id(s)).ok_or_else(|| {
        refuse(
            "package_id",
            "the theme id is 2 to 32 lowercase letters, digits and dashes, starting with a letter",
        )
    })?;
    if is_built_in(id) {
        return Err(refuse(
            "theme_id_reserved",
            "a built-in theme already uses this id",
        ));
    }
    let name = obj["name"]
        .as_str()
        .filter(|s| is_plain_name(s))
        .ok_or_else(|| {
            refuse(
                "package_name",
                "the theme name is plain text of up to 40 characters",
            )
        })?;
    let version = obj["version"]
        .as_str()
        .filter(|s| is_version(s))
        .ok_or_else(|| refuse("package_version", "the version is MAJOR.MINOR.PATCH"))?;
    if obj["base"] != BUILT_IN {
        return Err(refuse(
            "package_base",
            "the base must be a built-in theme that accepts packages",
        ));
    }
    let schemes = obj["tokens"]
        .as_object()
        .filter(|o| has_exact_keys(o, &["light", "dark"]))
        .ok_or_else(|| {
            refuse(
                "package_tokens",
                "tokens has exactly a light and a dark scheme",
            )
        })?;
    let light = parse_scheme("light", &schemes["light"])?;
    let dark = parse_scheme("dark", &schemes["dark"])?;
    Ok(ThemePackage {
        format: FORMAT,
        id: id.to_owned(),
        name: name.to_owned(),
        version: version.to_owned(),
        base: BUILT_IN.to_owned(),
        tokens: Tokens { light, dark },
    })
}

fn parse_scheme(scheme: &str, raw: &Value) -> Result<BTreeMap<String, String>> {
    let values = raw
        .as_object()
        .filter(|o| o.len() <= REQUIRED.len() + OPTIONAL.len())
        .ok_or_else(|| {
            refuse(
                "package_tokens",
                "each scheme is an object of design token values",
            )
        })?;
    let mut out = BTreeMap::new();
    for (name, value) in values {
        if !REQUIRED.contains(&name.as_str()) && !OPTIONAL.contains(&name.as_str()) {
            let mut err = refuse(
                "token_not_allowed",
                "the base theme does not allow this token to change",
            );
            let short: String = name.chars().take(64).collect();
            err.detail.insert("token".to_owned(), json!(short));
            return Err(err);
        }
        let radius = RADII.contains(&name.as_str());
        let valid = value
            .as_str()
            .is_some_and(|v| if radius { is_radius(v) } else { is_color(v) });
        if !valid {
            let mut err = refuse(
                "token_value_invalid",
                if radius {
                    "a radius is 0px to 32px"
                } else {
                    "a color is #rrggbb in lowercase"
                },
            );
            err.detail.insert("token".to_owned(), json!(name));
            return Err(err);
        }
        out.insert(name.clone(), value.as_str().unwrap_or_default().to_owned());
    }
    if let Some(missing) = REQUIRED.iter().find(|n| !out.contains_key(**n)) {
        let mut err = refuse(
            "missing_required_token",
            "every required token must have a value in both schemes",
        );
        err.detail.insert("token".to_owned(), json!(missing));
        err.detail.insert("scheme".to_owned(), json!(scheme));
        return Err(err);
    }
    for (text, background) in CONTRAST {
        if contrast_ratio(&out[text], &out[background]) < 4.5 {
            let mut err = refuse(
                "insufficient_contrast",
                "text and its background need a contrast ratio of at least 4.5:1",
            );
            err.detail.insert("token".to_owned(), json!(text));
            err.detail
                .insert("background".to_owned(), json!(background));
            err.detail.insert("scheme".to_owned(), json!(scheme));
            return Err(err);
        }
    }
    Ok(out)
}

/// An uploaded package body: at most 64 KiB of JSON.
pub(crate) fn parse_upload(bytes: &[u8]) -> Result<Value> {
    if bytes.len() > MAX_BYTES {
        return Err(refuse("package_size", "a theme package is at most 64 KiB"));
    }
    serde_json::from_slice(bytes)
        .map_err(|_| refuse("package_format", "the theme package is not valid JSON"))
}

fn digest(pkg: &ThemePackage) -> String {
    crate::sha256_hex_bytes(serde_json::to_string(pkg).unwrap_or_default().as_bytes())
}

/// The package's token stylesheet. Every rule needs `data-ui-theme="<id>"` on the document
/// element, so it can never change a page that has not loaded this theme.
pub(crate) fn stylesheet_css(pkg: &ThemePackage) -> String {
    [("light", &pkg.tokens.light), ("dark", &pkg.tokens.dark)]
        .iter()
        .map(|(scheme, tokens)| {
            let decls: Vec<String> = tokens.iter().map(|(k, v)| format!("{k}:{v}")).collect();
            format!(
                ":root[data-theme=\"{scheme}\"][data-ui-theme=\"{}\"]{{{}}}\n",
                pkg.id,
                decls.join(";")
            )
        })
        .collect()
}

fn rel_of(id: &str) -> String {
    format!("{DIR}/{id}.json")
}

/// Reads one installed record; `None` when it is not a regular file, is too large, was altered
/// or no longer validates.
fn read_record(store: &StateStore, id: &str) -> Option<Record> {
    // The state path check refuses a symbolic link on the way; the file itself opens with
    // O_NOFOLLOW and must be a regular file of bounded size.
    let path = store.server_settings().resolve_rel(&rel_of(id)).ok()?;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > (MAX_BYTES * 2) as u64 {
        return None;
    }
    let mut raw = String::new();
    file.take((MAX_BYTES * 2) as u64)
        .read_to_string(&mut raw)
        .ok()?;
    let value: Value = serde_json::from_str(&raw).ok()?;
    let obj = value.as_object().filter(|o| {
        has_exact_keys(
            o,
            &["version", "package", "sha256", "installedAt", "installedBy"],
        ) && o["version"] == 1
    })?;
    let package = parse(&obj["package"]).ok()?;
    let sha256 = obj["sha256"].as_str().unwrap_or_default();
    let installed_at = obj["installedAt"].as_str().unwrap_or_default();
    let installed_by = obj["installedBy"].as_str().unwrap_or_default();
    if package.id != id || sha256 != digest(&package) || installed_at.is_empty() {
        return None;
    }
    Some(Record {
        sha256: sha256.to_owned(),
        installed_at: installed_at.to_owned(),
        installed_by: installed_by.to_owned(),
        package,
    })
}

/// Every package file by id, valid or not, in id order.
fn read_records(store: &StateStore) -> Result<Vec<(String, Option<Record>)>> {
    let dir = store.server_settings().resolve_rel(DIR)?;
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => {
            return Err(XpanelError::new(
                ErrorCode::PreconditionFailed,
                "the installed theme packages cannot be read",
            ));
        }
    };
    let mut ids: Vec<String> = entries
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter_map(|n| n.strip_suffix(".json").map(str::to_owned))
        .filter(|id| is_id(id))
        .collect();
    ids.sort();
    ids.truncate(MAX_PACKAGES * 2);
    Ok(ids
        .into_iter()
        .map(|id| {
            let record = read_record(store, &id);
            (id, record)
        })
        .collect())
}

/// `GET /api/server/themes`.
pub(crate) fn view(store: &StateStore) -> Result<Value> {
    let mut themes: Vec<Value> = BUILT_INS
        .iter()
        .map(|id| {
            json!({
                "id": id, "name": null, "version": null, "base": null, "builtIn": true,
                "state": "installed", "sha256": null, "installedAt": null, "installedBy": null,
            })
        })
        .collect();
    for (id, record) in read_records(store)? {
        themes.push(match record {
            Some(r) => json!({
                "id": id, "name": r.package.name, "version": r.package.version,
                "base": r.package.base, "builtIn": false, "state": "installed",
                "sha256": r.sha256, "installedAt": r.installed_at, "installedBy": r.installed_by,
            }),
            None => json!({
                "id": id, "name": null, "version": null, "base": null, "builtIn": false,
                "state": "invalid", "sha256": null, "installedAt": null, "installedBy": null,
            }),
        });
    }
    Ok(json!({
        "themes": themes,
        "limits": { "bytes": MAX_BYTES, "packages": MAX_PACKAGES, "name": NAME_MAX },
    }))
}

/// `GET /api/server/themes/{id}/package`: the package as it was validated.
pub(crate) fn package(store: &StateStore, id: &str) -> Result<Value> {
    if is_built_in(id) {
        return Err(reason_error(
            ErrorCode::NotFound,
            "built_in_theme",
            "built-in themes are part of the release and are not downloadable packages",
        ));
    }
    if !is_id(id) {
        return Err(not_found());
    }
    let record = read_record(store, id).ok_or_else(not_found)?;
    Ok(serde_json::to_value(&record.package).unwrap_or(Value::Null))
}

fn save(store: &StateStore, pkg: ThemePackage, installer: &str) -> Result<()> {
    let existing = read_records(store)?;
    if existing.iter().any(|(id, _)| *id == pkg.id) {
        return Err(reason_error(
            ErrorCode::Conflict,
            "theme_exists",
            "a theme package with this id is installed; delete it first",
        ));
    }
    if existing.len() >= MAX_PACKAGES {
        return Err(reason_error(
            ErrorCode::Conflict,
            "theme_limit",
            "at most 16 theme packages can be installed",
        ));
    }
    let record = json!({
        "version": 1,
        "sha256": digest(&pkg),
        "installedAt": xpanel_state::now_iso_utc(),
        "installedBy": installer,
        "package": pkg,
    });
    store
        .server_settings()
        .write_json_with_mode(&rel_of(&pkg.id), &record, 0o640)
}

/// `POST /api/server/themes`.
pub(crate) fn install(store: &StateStore, raw: &Value, installer: &str) -> Result<Value> {
    save(store, parse(raw)?, installer)?;
    view(store)
}

/// `POST /api/server/themes/{id}/clone`: a copy under a new id and name; the built-in theme
/// becomes a package with its shipped values.
pub(crate) fn clone(
    store: &StateStore,
    source: &str,
    body: &Value,
    installer: &str,
) -> Result<Value> {
    let fields = body
        .as_object()
        .filter(|o| has_exact_keys(o, &["id", "name"]))
        .ok_or_else(|| {
            XpanelError::new(ErrorCode::Validation, "exactly id and name are required")
        })?;
    if source != BUILT_IN && is_built_in(source) {
        return Err(refuse(
            "package_base",
            "this built-in theme sets the layout, not colours; clone the default theme",
        ));
    }
    let (version, tokens) = if source == BUILT_IN {
        let scheme = |pairs: [(&str, &str); 4]| -> Value {
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), json!(v)))
                .collect::<serde_json::Map<_, _>>()
                .into()
        };
        (
            "1.0.0".to_owned(),
            json!({ "light": scheme(DEFAULT_LIGHT), "dark": scheme(DEFAULT_DARK) }),
        )
    } else {
        let record = is_id(source)
            .then(|| read_record(store, source))
            .flatten()
            .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "theme not found"))?;
        (
            record.package.version,
            serde_json::to_value(&record.package.tokens).unwrap_or(Value::Null),
        )
    };
    let pkg = parse(&json!({
        "format": FORMAT, "id": fields["id"], "name": fields["name"],
        "version": version, "base": BUILT_IN, "tokens": tokens,
    }))?;
    save(store, pkg, installer)?;
    view(store)
}

/// `DELETE /api/server/themes/{id}`: removes the file, valid or not.
pub(crate) fn delete(store: &StateStore, id: &str) -> Result<Value> {
    if is_built_in(id) {
        return Err(reason_error(
            ErrorCode::Forbidden,
            "built_in_theme",
            "built-in themes cannot be deleted",
        ));
    }
    if !is_id(id) || !read_records(store)?.iter().any(|(i, _)| i == id) {
        return Err(not_found());
    }
    store.server_settings().remove(&rel_of(id))?;
    view(store)
}

/// The installed, valid package a principal may choose, with its stylesheet address.
pub(crate) struct Choice {
    pub(crate) id: String,
    pub(crate) label: Option<String>,
    pub(crate) stylesheet: Option<String>,
}

/// The built-in themes first, the default leading, then every valid installed package.
pub(crate) fn choices(store: &StateStore) -> Result<Vec<Choice>> {
    let mut out: Vec<Choice> = BUILT_INS
        .iter()
        .map(|id| Choice {
            id: (*id).to_owned(),
            label: None,
            stylesheet: None,
        })
        .collect();
    for (id, record) in read_records(store)? {
        if let Some(r) = record {
            out.push(Choice {
                stylesheet: Some(format!(
                    "/api/auth/ui-themes/{id}/tokens.css?v={}",
                    &r.sha256[..16]
                )),
                label: Some(r.package.name),
                id,
            });
        }
    }
    Ok(out)
}

/// `GET /api/auth/ui-themes/{id}/tokens.css`: the stylesheet of an installed, valid package.
pub(crate) fn stylesheet(store: &StateStore, id: &str) -> Result<Value> {
    if !is_id(id) || is_built_in(id) {
        return Err(not_found());
    }
    let record = read_record(store, id).ok_or_else(not_found)?;
    Ok(json!({ "css": stylesheet_css(&record.package) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkg() -> Value {
        json!({
            "format": FORMAT, "id": "acme", "name": "Acme", "version": "1.0.0", "base": "default",
            "tokens": {
                "light": { "--accent": "#0f766e", "--bg": "#f6f7f7", "--surface": "#ffffff", "--text": "#111827" },
                "dark": { "--accent": "#5eead4", "--bg": "#0b1414", "--surface": "#132020", "--text": "#e5f2f0", "--radius-card-val": "4px" },
            },
        })
    }

    /// A fresh state root, removed when the guard drops.
    struct Root(std::path::PathBuf);

    impl Drop for Root {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn store() -> (Root, StateStore) {
        let dir = std::env::temp_dir().join(format!("xpanel-themes-{}", uuid::Uuid::new_v4()));
        let store = StateStore::new(xpanel_state::StateStoreConfig {
            root: dir.clone(),
            state_gid: None,
        });
        (Root(dir), store)
    }

    fn reason(err: XpanelError) -> String {
        err.detail["reason"].as_str().unwrap_or_default().to_owned()
    }

    #[test]
    fn a_valid_package_parses_with_sorted_tokens() {
        let parsed = parse(&pkg()).unwrap();
        assert_eq!(parsed.id, "acme");
        let keys: Vec<&String> = parsed.tokens.dark.keys().collect();
        assert_eq!(
            keys,
            [
                "--accent",
                "--bg",
                "--radius-card-val",
                "--surface",
                "--text"
            ]
        );
    }

    #[test]
    fn a_bad_manifest_is_refused_with_its_reason() {
        let mut extra = pkg();
        extra["script"] = json!("alert(1)");
        assert_eq!(reason(parse(&extra).unwrap_err()), "package_format");
        let mut format = pkg();
        format["format"] = json!("xpanel-theme");
        assert_eq!(reason(parse(&format).unwrap_err()), "package_format");
        let mut version = pkg();
        version["version"] = json!("1.0");
        assert_eq!(reason(parse(&version).unwrap_err()), "package_version");
        let mut name = pkg();
        name["name"] = json!("<b>Acme</b>");
        assert_eq!(reason(parse(&name).unwrap_err()), "package_name");
        let mut base = pkg();
        base["base"] = json!("other");
        assert_eq!(reason(parse(&base).unwrap_err()), "package_base");
        let mut reserved = pkg();
        reserved["id"] = json!("default");
        assert_eq!(reason(parse(&reserved).unwrap_err()), "theme_id_reserved");
        let mut missing = pkg();
        missing["tokens"]["dark"] = json!({ "--accent": "#5eead4" });
        assert_eq!(
            reason(parse(&missing).unwrap_err()),
            "missing_required_token"
        );
        let mut dim = pkg();
        dim["tokens"]["light"]["--text"] = json!("#eeeeee");
        assert_eq!(reason(parse(&dim).unwrap_err()), "insufficient_contrast");
        assert_eq!(reason(parse_upload(b"{").unwrap_err()), "package_format");
    }

    #[test]
    fn a_path_in_the_id_is_refused_and_never_reaches_the_disk() {
        for id in ["../etc", "acme/x", "a", "Acme", "1acme", "acme.json"] {
            let mut bad = pkg();
            bad["id"] = json!(id);
            assert_eq!(reason(parse(&bad).unwrap_err()), "package_id", "{id}");
        }
        let (_dir, store) = store();
        for id in ["../../etc/passwd", "..", "a/b"] {
            assert_eq!(
                stylesheet(&store, id).unwrap_err().code,
                ErrorCode::NotFound
            );
            assert_eq!(package(&store, id).unwrap_err().code, ErrorCode::NotFound);
            assert_eq!(delete(&store, id).unwrap_err().code, ErrorCode::NotFound);
        }
    }

    #[test]
    fn only_colors_and_radii_of_allowed_tokens_are_accepted() {
        for (token, value, want) in [
            ("--font-sans-stack", "#000000", "token_not_allowed"),
            ("background", "#000000", "token_not_allowed"),
            (
                "--accent",
                "url(https://evil.test/x)",
                "token_value_invalid",
            ),
            ("--accent", "#0F766E", "token_value_invalid"),
            ("--accent", "red;}body{display:none", "token_value_invalid"),
            ("--radius-card-val", "33px", "token_value_invalid"),
            ("--radius-card-val", "#000000", "token_value_invalid"),
        ] {
            let mut bad = pkg();
            bad["tokens"]["light"][token] = json!(value);
            assert_eq!(reason(parse(&bad).unwrap_err()), want, "{token} {value}");
        }
        let mut number = pkg();
        number["tokens"]["light"]["--accent"] = json!(15);
        assert_eq!(reason(parse(&number).unwrap_err()), "token_value_invalid");
    }

    #[test]
    fn an_oversized_upload_is_refused_before_parsing() {
        let mut big = pkg();
        big["name"] = json!("x".repeat(70 * 1024));
        let bytes = serde_json::to_vec(&big).unwrap();
        assert_eq!(reason(parse_upload(&bytes).unwrap_err()), "package_size");
        let ok = serde_json::to_vec(&pkg()).unwrap();
        assert_eq!(parse_upload(&ok).unwrap(), pkg());
    }

    #[test]
    fn a_symlinked_or_altered_file_is_listed_invalid_and_never_served() {
        let (dir, store) = store();
        install(&store, &pkg(), "root").unwrap();
        let path = store
            .server_settings()
            .resolve_rel("panel/themes/acme.json")
            .unwrap();
        let outside = dir.0.join("outside.json");
        std::fs::rename(&path, &outside).unwrap();
        std::os::unix::fs::symlink(&outside, &path).unwrap();
        assert_eq!(view(&store).unwrap()["themes"][2]["state"], "invalid");
        assert_eq!(
            stylesheet(&store, "acme").unwrap_err().code,
            ErrorCode::NotFound
        );
        assert_eq!(choices(&store).unwrap().len(), 2);

        std::fs::remove_file(&path).unwrap();
        let mut record: Value =
            serde_json::from_str(&std::fs::read_to_string(&outside).unwrap()).unwrap();
        record["package"]["tokens"]["light"]["--accent"] = json!("#ff0000");
        std::fs::write(&path, record.to_string()).unwrap();
        assert_eq!(view(&store).unwrap()["themes"][2]["state"], "invalid");
        assert_eq!(
            package(&store, "acme").unwrap_err().code,
            ErrorCode::NotFound
        );
        delete(&store, "acme").unwrap();
        assert!(!path.exists());
    }

    #[test]
    fn the_stylesheet_only_applies_to_a_document_that_loaded_the_theme() {
        let css = stylesheet_css(&parse(&pkg()).unwrap());
        assert_eq!(
            css,
            ":root[data-theme=\"light\"][data-ui-theme=\"acme\"]{--accent:#0f766e;--bg:#f6f7f7;\
             --surface:#ffffff;--text:#111827}\n\
             :root[data-theme=\"dark\"][data-ui-theme=\"acme\"]{--accent:#5eead4;--bg:#0b1414;\
             --radius-card-val:4px;--surface:#132020;--text:#e5f2f0}\n"
        );
    }

    #[test]
    fn the_built_in_theme_has_no_package_and_its_clone_keeps_its_values() {
        let (_dir, store) = store();
        assert_eq!(
            reason(package(&store, BUILT_IN).unwrap_err()),
            "built_in_theme"
        );
        assert_eq!(
            reason(delete(&store, BUILT_IN).unwrap_err()),
            "built_in_theme"
        );
        assert_eq!(
            stylesheet(&store, BUILT_IN).unwrap_err().code,
            ErrorCode::NotFound
        );
        let only = choices(&store).unwrap();
        assert_eq!(
            only.iter()
                .map(|c| (c.id.as_str(), c.stylesheet.is_none()))
                .collect::<Vec<_>>(),
            [("default", true), ("tools-grid", true)]
        );
        let id = "tools-grid";
        assert_eq!(reason(package(&store, id).unwrap_err()), "built_in_theme");
        assert_eq!(reason(delete(&store, id).unwrap_err()), "built_in_theme");
        let named = json!({ "format": FORMAT, "id": id, "name": "X", "version": "1.0.0", "base": "default", "tokens": {} });
        assert_eq!(reason(parse(&named).unwrap_err()), "theme_id_reserved");
        let copy = json!({ "id": "copy", "name": "Copy" });
        assert_eq!(
            reason(clone(&store, id, &copy, "root").unwrap_err()),
            "package_base"
        );
        clone(
            &store,
            BUILT_IN,
            &json!({ "id": "mine", "name": "Mine" }),
            "root",
        )
        .unwrap();
        let cloned = package(&store, "mine").unwrap();
        assert_eq!(cloned["tokens"]["light"]["--bg"], "#f4f6fa");
        assert_eq!(cloned["tokens"]["dark"]["--text"], "#f1f5f9");
    }
}
