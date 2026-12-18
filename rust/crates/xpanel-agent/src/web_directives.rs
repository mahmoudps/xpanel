//! The Web Directives pages (error pages, indexes, MIME types, handlers, hotlink, redirects):
//! each owns one marked block of the domain `.htaccess`, saved through the checked editor.

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::htaccess_blocks::Htaccess;
use crate::htaccess_policy::{
    HANDLERS, is_executable_type, is_handler_extension, is_system_extension,
};

pub const FEATURES: [&str; 6] = [
    "error-pages",
    "indexes",
    "mime-types",
    "handlers",
    "hotlink",
    "redirects",
];
pub const ERROR_PAGE_CODES: [u16; 7] = [400, 401, 403, 404, 500, 502, 503];
const MIME_TOP: [&str; 9] = [
    "application",
    "audio",
    "font",
    "image",
    "message",
    "model",
    "multipart",
    "text",
    "video",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Model {
    ErrorPages(Vec<(u16, String)>),
    Indexes(&'static str),
    MimeTypes(Vec<(String, Vec<String>)>),
    Handlers(Vec<(String, Vec<String>)>),
    Hotlink {
        enabled: bool,
        allowed_hosts: Vec<String>,
        extensions: Vec<String>,
        allow_empty_referrer: bool,
        redirect_url: Option<String>,
    },
    Redirects(Vec<(u16, String, String)>),
}

impl Model {
    pub fn to_json(&self) -> Value {
        match self {
            Model::ErrorPages(e) => {
                json!({ "entries": e.iter().map(|(c, p)| json!({ "code": c, "path": p })).collect::<Vec<_>>() })
            }
            Model::Indexes(l) => json!({ "listing": l }),
            Model::MimeTypes(e) => {
                json!({ "entries": e.iter().map(|(t, x)| json!({ "type": t, "extensions": x })).collect::<Vec<_>>() })
            }
            Model::Handlers(e) => {
                json!({ "entries": e.iter().map(|(h, x)| json!({ "handler": h, "extensions": x })).collect::<Vec<_>>() })
            }
            Model::Hotlink {
                enabled,
                allowed_hosts,
                extensions,
                allow_empty_referrer,
                redirect_url,
            } => json!({
                "enabled": enabled, "allowedHosts": allowed_hosts, "extensions": extensions,
                "allowEmptyReferrer": allow_empty_referrer, "redirectUrl": redirect_url,
            }),
            Model::Redirects(e) => {
                json!({ "entries": e.iter().map(|(s, p, t)| json!({ "status": s, "path": p, "target": t })).collect::<Vec<_>>() })
            }
        }
    }

    /// Whether the model maps a file to the CGI handler, which needs the per-account Apache identity.
    pub fn uses_cgi(&self) -> bool {
        matches!(self, Model::Handlers(e) if e.iter().any(|(h, _)| h == "cgi-script"))
    }
}

fn exact(v: &Value, keys: &[&str]) -> bool {
    v.as_object()
        .is_some_and(|o| o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k)))
}

fn pchar(c: char) -> bool {
    c.is_ascii_alphanumeric() || "._~!*+,;=:@-".contains(c)
}

/// `(/pchar+)+`, optionally with a trailing slash, never `.` or `..` segments.
fn url_path(v: &Value, prefix: bool) -> Option<String> {
    let p = v.as_str().filter(|p| p.len() <= 512)?;
    if prefix && p == "/" {
        return Some(p.to_owned());
    }
    let body = if prefix {
        p.strip_suffix('/').unwrap_or(p)
    } else {
        p
    };
    let segments: Vec<&str> = body.strip_prefix('/')?.split('/').collect();
    segments
        .iter()
        .all(|s| !s.is_empty() && *s != "." && *s != ".." && s.chars().all(pchar))
        .then(|| p.to_owned())
}

fn host(v: &Value) -> Option<String> {
    xpanel_core::validation::validate_domain_name(v.as_str()?).ok()
}

/// An `http(s)` URL without credentials whose host is a domain name; `rewrite` refuses `%`
/// (RewriteRule substitutions expand `%N`), otherwise only well-formed escapes are kept.
pub fn absolute_url(v: &Value, rewrite: bool) -> Option<String> {
    let allowed = |s: &str| {
        s.len() <= 2048
            && !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || "._~:/?#@!&*+,;=%-".contains(c))
    };
    let raw = v.as_str().filter(|s| allowed(s))?;
    let url = url::Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    host(&json!(url.host_str()?))?;
    let href = url.as_str();
    let escapes_ok = if rewrite {
        !href.contains('%')
    } else {
        href.match_indices('%').all(|(i, _)| {
            href.get(i + 1..i + 3)
                .is_some_and(|h| h.bytes().all(|b| b.is_ascii_hexdigit()))
        })
    };
    (allowed(href) && escapes_ok).then(|| href.to_owned())
}

fn extension(v: &Value, dotted: bool) -> Option<String> {
    let s = v.as_str()?;
    let s = s.strip_prefix('.').unwrap_or(s);
    let ok = if dotted {
        (1..=16).contains(&s.len())
            && s.as_bytes()[0].is_ascii_alphanumeric()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    } else {
        (1..=10).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric())
    };
    ok.then(|| {
        format!(
            "{}{}",
            if dotted { "." } else { "" },
            s.to_ascii_lowercase()
        )
    })
}

fn mime(t: &str) -> bool {
    let part = |p: &str| {
        (1..=127).contains(&p.len())
            && (p.as_bytes()[0].is_ascii_lowercase() || p.as_bytes()[0].is_ascii_digit())
            && p.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"!#$&^_.+-".contains(&b))
    };
    matches!(t.split_once('/'), Some((top, sub)) if part(top) && part(sub) && MIME_TOP.contains(&top))
}

fn executable_extension(ext: &str) -> bool {
    is_system_extension(ext)
        || matches!(
            ext,
            "cgi" | "fcgi" | "pl" | "py" | "rb" | "sh" | "shtml" | "asp" | "aspx" | "jsp"
        )
}

fn loops(target: &str, path: &str, domain: &str) -> bool {
    let Ok(url) = url::Url::parse(target) else {
        return false;
    };
    let d = domain.to_ascii_lowercase();
    let h = url.host_str().unwrap_or_default();
    if h != d && h != format!("www.{d}") {
        return false;
    }
    let prefix = if path.ends_with('/') {
        path.to_owned()
    } else {
        format!("{path}/")
    };
    path == "/" || url.path() == path || url.path().starts_with(&prefix)
}

fn field_error(issues: Vec<Value>) -> XpanelError {
    let mut e = XpanelError::new(ErrorCode::Validation, "web directive fields are invalid");
    e.detail.insert("stateChanged".to_owned(), json!(false));
    e.detail.insert(
        "fields".to_owned(),
        Value::Array(issues.into_iter().take(100).collect()),
    );
    e
}

/// The strict request grammar; field issues name the request position for the form.
pub fn parse(feature: &str, raw: &Value, domain: &str) -> Result<Model> {
    let mut issues: Vec<Value> = Vec::new();
    let mut issue = |f: String, c: &str| issues.push(json!({ "field": f, "code": c }));
    let list =
        |v: &Value, f: &str, max: usize, issue: &mut dyn FnMut(String, &str)| -> Vec<Value> {
            match v.as_array() {
                None => {
                    issue(f.to_owned(), "type");
                    Vec::new()
                }
                Some(a) if a.len() > max => {
                    issue(f.to_owned(), "too_many");
                    Vec::new()
                }
                Some(a) => a.clone(),
            }
        };
    let model = match feature {
        "indexes" => {
            let listing = raw
                .get("listing")
                .and_then(Value::as_str)
                .filter(|_| exact(raw, &["listing"]));
            match listing {
                Some("inherit") => Some(Model::Indexes("inherit")),
                Some("enabled") => Some(Model::Indexes("enabled")),
                Some("disabled") => Some(Model::Indexes("disabled")),
                _ => {
                    issue("listing".into(), "listing");
                    None
                }
            }
        }
        "hotlink"
            if !exact(
                raw,
                &[
                    "enabled",
                    "allowedHosts",
                    "extensions",
                    "allowEmptyReferrer",
                    "redirectUrl",
                ],
            ) =>
        {
            issue("model".into(), "type");
            None
        }
        "hotlink" => {
            let enabled = raw["enabled"].as_bool();
            let empty_ref = raw["allowEmptyReferrer"].as_bool();
            if enabled.is_none() {
                issue("enabled".into(), "type");
            }
            if empty_ref.is_none() {
                issue("allowEmptyReferrer".into(), "type");
            }
            let (mut hosts, mut exts) = (Vec::<String>::new(), Vec::<String>::new());
            for (i, v) in list(&raw["allowedHosts"], "allowedHosts", 32, &mut issue)
                .iter()
                .enumerate()
            {
                match host(v) {
                    None => issue(format!("allowedHosts.{i}"), "host"),
                    Some(h) if hosts.contains(&h) => {
                        issue(format!("allowedHosts.{i}"), "duplicate")
                    }
                    Some(h) => hosts.push(h),
                }
            }
            for (i, v) in list(&raw["extensions"], "extensions", 32, &mut issue)
                .iter()
                .enumerate()
            {
                match extension(v, false) {
                    None => issue(format!("extensions.{i}"), "extension"),
                    Some(e) if exts.contains(&e) => issue(format!("extensions.{i}"), "duplicate"),
                    Some(e) => exts.push(e),
                }
            }
            if enabled == Some(true) && raw["allowedHosts"].as_array().is_some_and(Vec::is_empty) {
                issue("allowedHosts".into(), "required");
            }
            if enabled == Some(true) && raw["extensions"].as_array().is_some_and(Vec::is_empty) {
                issue("extensions".into(), "required");
            }
            let redirect = if raw["redirectUrl"].is_null() {
                None
            } else {
                absolute_url(&raw["redirectUrl"], true)
            };
            if !raw["redirectUrl"].is_null() && redirect.is_none() {
                issue("redirectUrl".into(), "url");
            } else if let Some(r) = &redirect {
                // The browser fetches the redirect as the same embedded resource; a protected target loops.
                let path = url::Url::parse(r)
                    .map(|u| u.path().to_ascii_lowercase())
                    .unwrap_or_default();
                if exts.iter().any(|e| path.ends_with(&format!(".{e}"))) {
                    issue("redirectUrl".into(), "redirect_loop");
                }
            }
            Some(Model::Hotlink {
                enabled: enabled.unwrap_or(false),
                allowed_hosts: hosts,
                extensions: exts,
                allow_empty_referrer: empty_ref.unwrap_or(false),
                redirect_url: redirect,
            })
        }
        _ if !exact(raw, &["entries"]) => {
            issue("model".into(), "type");
            None
        }
        "error-pages" => {
            let mut entries: Vec<(u16, String)> = Vec::new();
            for (i, e) in list(
                &raw["entries"],
                "entries",
                ERROR_PAGE_CODES.len(),
                &mut issue,
            )
            .iter()
            .enumerate()
            {
                if !exact(e, &["code", "path"]) {
                    issue(format!("entries.{i}"), "type");
                    continue;
                }
                let code = e["code"].as_u64().and_then(|c| {
                    ERROR_PAGE_CODES
                        .iter()
                        .copied()
                        .find(|x| u64::from(*x) == c)
                });
                let path = url_path(&e["path"], false);
                match code {
                    None => issue(format!("entries.{i}.code"), "code"),
                    Some(c) if entries.iter().any(|x| x.0 == c) => {
                        issue(format!("entries.{i}.code"), "duplicate")
                    }
                    _ => {}
                }
                if path.is_none() {
                    issue(format!("entries.{i}.path"), "path");
                }
                if let (Some(c), Some(p)) = (code, path) {
                    entries.push((c, p));
                }
            }
            entries.sort();
            Some(Model::ErrorPages(entries))
        }
        "mime-types" | "handlers" => {
            let handlers = feature == "handlers";
            let (mut entries, mut seen): (Vec<(String, Vec<String>)>, Vec<String>) =
                (Vec::new(), Vec::new());
            let max = if handlers { 50 } else { 100 };
            for (i, e) in list(&raw["entries"], "entries", max, &mut issue)
                .iter()
                .enumerate()
            {
                let key = if handlers { "handler" } else { "type" };
                if !exact(e, &[key, "extensions"]) {
                    issue(format!("entries.{i}"), "type");
                    continue;
                }
                let at = format!("entries.{i}.{key}");
                let mut valid = true;
                let name = if handlers {
                    let h = e["handler"].as_str().unwrap_or_default();
                    if !HANDLERS.contains(&h) {
                        // server-info and server-status disclose every tenant; the other two modules are not loaded.
                        let code = match h {
                            "server-info" | "server-status" => "handler_not_permitted",
                            "send-as-is" | "imap-file" => "handler_unavailable",
                            _ => "handler",
                        };
                        issue(at, code);
                        valid = false;
                    } else if entries.iter().any(|x| x.0 == h) {
                        issue(at, "duplicate");
                        valid = false;
                    }
                    h.to_owned()
                } else {
                    let t = e["type"].as_str().unwrap_or_default().to_ascii_lowercase();
                    let code = if !mime(&t) {
                        Some("mime_type")
                    } else if is_executable_type(&t) {
                        Some("executable_type")
                    } else if entries.iter().any(|x| x.0 == t) {
                        Some("duplicate")
                    } else {
                        None
                    };
                    if let Some(c) = code {
                        issue(at, c);
                        valid = false;
                    }
                    t
                };
                let mut exts = Vec::new();
                if e["extensions"].as_array().is_some_and(Vec::is_empty) {
                    issue(format!("entries.{i}.extensions"), "required");
                    valid = false;
                }
                for (j, x) in list(
                    &e["extensions"],
                    &format!("entries.{i}.extensions"),
                    16,
                    &mut issue,
                )
                .iter()
                .enumerate()
                {
                    let f = format!("entries.{i}.extensions.{j}");
                    let Some(ext) = extension(x, true) else {
                        issue(f, "extension");
                        valid = false;
                        continue;
                    };
                    let bare = &ext[1..];
                    let code =
                        if handlers && (!is_handler_extension(bare) || is_system_extension(bare)) {
                            Some("system_extension")
                        } else if !handlers && executable_extension(bare) {
                            Some("executable_extension")
                        } else if seen.contains(&ext) || exts.contains(&ext) {
                            Some("duplicate")
                        } else {
                            None
                        };
                    match code {
                        Some(c) => {
                            issue(f, c);
                            valid = false;
                        }
                        None => exts.push(ext),
                    }
                }
                if valid {
                    seen.extend(exts.iter().cloned());
                    entries.push((name, exts));
                }
            }
            if handlers {
                entries.sort();
                Some(Model::Handlers(entries))
            } else {
                Some(Model::MimeTypes(entries))
            }
        }
        "redirects" => {
            let mut entries: Vec<(u16, String, String)> = Vec::new();
            for (i, e) in list(&raw["entries"], "entries", 200, &mut issue)
                .iter()
                .enumerate()
            {
                if !exact(e, &["status", "path", "target"]) {
                    issue(format!("entries.{i}"), "type");
                    continue;
                }
                let status = e["status"]
                    .as_u64()
                    .filter(|s| *s == 301 || *s == 302)
                    .map(|s| s as u16);
                let path = url_path(&e["path"], true);
                let target = absolute_url(&e["target"], false);
                if status.is_none() {
                    issue(format!("entries.{i}.status"), "status");
                }
                match &path {
                    None => issue(format!("entries.{i}.path"), "path"),
                    Some(p) if entries.iter().any(|x| &x.1 == p) => {
                        issue(format!("entries.{i}.path"), "duplicate")
                    }
                    _ => {}
                }
                match (&target, &path) {
                    (None, _) => issue(format!("entries.{i}.target"), "url"),
                    (Some(t), Some(p)) if loops(t, p, domain) => {
                        issue(format!("entries.{i}.target"), "redirect_loop")
                    }
                    _ => {}
                }
                if let (Some(s), Some(p), Some(t)) = (status, path, target)
                    && !entries.iter().any(|x| x.1 == p)
                {
                    entries.push((s, p, t));
                }
            }
            // Longest path first: an earlier shorter prefix would otherwise shadow a more specific redirect.
            entries.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.1.cmp(&b.1)));
            Some(Model::Redirects(entries))
        }
        _ => {
            issue("feature".into(), "feature");
            None
        }
    };
    match model {
        Some(m) if issues.is_empty() => Ok(m),
        _ => Err(field_error(issues)),
    }
}

pub fn default_model(feature: &str, domain: &str) -> Model {
    let d = domain.to_ascii_lowercase();
    match feature {
        "error-pages" => Model::ErrorPages(Vec::new()),
        "indexes" => Model::Indexes("inherit"),
        "mime-types" => Model::MimeTypes(Vec::new()),
        "handlers" => Model::Handlers(Vec::new()),
        "hotlink" => Model::Hotlink {
            enabled: false,
            allowed_hosts: if d.starts_with("www.") {
                vec![d]
            } else {
                vec![d.clone(), format!("www.{d}")]
            },
            extensions: ["jpg", "jpeg", "png", "gif", "webp"]
                .map(str::to_owned)
                .to_vec(),
            allow_empty_referrer: true,
            redirect_url: None,
        },
        _ => Model::Redirects(Vec::new()),
    }
}

/// Canonical block body; an empty result removes the block.
pub fn render(model: &Model) -> Vec<String> {
    match model {
        Model::ErrorPages(e) => e
            .iter()
            .map(|(c, p)| format!("ErrorDocument {c} {p}"))
            .collect(),
        Model::Indexes("enabled") => vec!["Options +Indexes".into()],
        Model::Indexes("disabled") => vec!["Options -Indexes".into()],
        Model::Indexes(_) => Vec::new(),
        Model::MimeTypes(e) => e
            .iter()
            .map(|(t, x)| format!("AddType {t} {}", x.join(" ")))
            .collect(),
        Model::Handlers(e) => {
            let uses = |n: &str| e.iter().any(|(h, _)| h == n);
            // mod_cgi runs a mapped file only with ExecCGI; IncludesNOEXEC keeps #exec off.
            let mut out = Vec::new();
            if uses("cgi-script") {
                out.push("Options +ExecCGI".to_owned());
            }
            if uses("server-parsed") {
                out.push("Options +IncludesNOEXEC".to_owned());
            }
            out.extend(
                e.iter()
                    .map(|(h, x)| format!("AddHandler {h} {}", x.join(" "))),
            );
            out
        }
        Model::Redirects(e) => e
            .iter()
            .map(|(s, p, t)| format!("Redirect {s} {p} {t}"))
            .collect(),
        Model::Hotlink { enabled: false, .. } => Vec::new(),
        Model::Hotlink {
            allowed_hosts,
            extensions,
            allow_empty_referrer,
            redirect_url,
            ..
        } => {
            let mut out = vec!["RewriteEngine On".to_owned()];
            if *allow_empty_referrer {
                out.push("RewriteCond %{HTTP_REFERER} !^$".into());
            }
            out.extend(allowed_hosts.iter().map(|h| {
                format!(
                    "RewriteCond %{{HTTP_REFERER}} !^https?://{}(?::[0-9]+)?(?:/|$) [NC]",
                    h.replace('.', "\\.")
                )
            }));
            out.push(match redirect_url {
                Some(u) => format!(
                    "RewriteRule \\.(?:{})$ {u} [R=302,NC,L]",
                    extensions.join("|")
                ),
                None => format!("RewriteRule \\.(?:{})$ - [F,NC]", extensions.join("|")),
            });
            out
        }
    }
}

/// A lenient reading of a block body; the canonical re-render then proves it exact.
fn body_to_raw(feature: &str, lines: &[&str]) -> Option<Value> {
    let split2 = |l: &str, p: &str| {
        l.strip_prefix(p)
            .and_then(|r| r.split_once(' '))
            .map(|(a, b)| (a.to_owned(), b.to_owned()))
    };
    let entries: Option<Vec<Value>> = match feature {
        "error-pages" => lines.iter().map(|l| split2(l, "ErrorDocument ").map(|(c, p)| json!({ "code": c.parse::<u64>().unwrap_or(0), "path": p }))).collect(),
        "mime-types" => lines.iter().map(|l| split2(l, "AddType ").map(|(t, x)| json!({ "type": t, "extensions": x.split(' ').collect::<Vec<_>>() }))).collect(),
        "handlers" => Some(
            lines
                .iter()
                .filter(|l| !l.starts_with("Options +"))
                .map(|l| split2(l, "AddHandler ").map(|(h, x)| json!({ "handler": h, "extensions": x.split(' ').collect::<Vec<_>>() })))
                .collect::<Option<Vec<_>>>()?,
        ),
        "redirects" => lines
            .iter()
            .map(|l| {
                let p: Vec<&str> = l.strip_prefix("Redirect ")?.split(' ').collect();
                (p.len() == 3).then(|| json!({ "status": p[0].parse::<u64>().unwrap_or(0), "path": p[1], "target": p[2] }))
            })
            .collect(),
        "indexes" => {
            return match lines {
                ["Options +Indexes"] => Some(json!({ "listing": "enabled" })),
                ["Options -Indexes"] => Some(json!({ "listing": "disabled" })),
                _ => None,
            };
        }
        _ => {
            let rule: Vec<&str> = lines.last()?.strip_prefix("RewriteRule \\.(?:")?.split(' ').collect();
            let exts = rule.first()?.strip_suffix(")$")?;
            let target = *rule.get(1)?;
            let hosts: Vec<String> = lines
                .iter()
                .filter_map(|l| {
                    l.strip_prefix("RewriteCond %{HTTP_REFERER} !^https?://")?
                        .strip_suffix("(?::[0-9]+)?(?:/|$) [NC]")
                        .map(|h| h.replace("\\.", "."))
                })
                .collect();
            return Some(json!({
                "enabled": true, "allowedHosts": hosts, "extensions": exts.split('|').collect::<Vec<_>>(),
                "allowEmptyReferrer": lines.contains(&"RewriteCond %{HTTP_REFERER} !^$"),
                "redirectUrl": if target == "-" { Value::Null } else { json!(target) },
            }));
        }
    };
    entries.map(|e| json!({ "entries": e }))
}

/// The feature's current model, whether the file holds its block, and the first problem a save must not touch.
pub fn read(
    doc: &Htaccess,
    feature: &str,
    domain: &str,
) -> (Model, bool, Option<(&'static str, usize)>) {
    let empty = default_model(feature, domain);
    let environment = doc.conflict.or_else(|| {
        (feature == "hotlink" && doc.rewrite_disabled > 0)
            .then_some(("rewrite_disabled", doc.rewrite_disabled))
    });
    let Some(lines) = doc
        .conflict
        .is_none()
        .then(|| doc.block_lines(feature))
        .flatten()
    else {
        return (empty, false, environment);
    };
    let exact_model = body_to_raw(feature, &lines)
        .and_then(|raw| parse(feature, &raw, domain).ok())
        .filter(|m| !lines.is_empty() && render(m) == lines);
    match exact_model {
        Some(m) => (m, true, environment),
        // A hand-edited block is reported, never reinterpreted.
        None => (
            empty,
            true,
            Some(("block_modified", doc.block_line(feature).unwrap_or(1))),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::htaccess_policy::inspect;

    fn sample(feature: &str) -> Value {
        match feature {
            "error-pages" => {
                json!({ "entries": [{ "code": 404, "path": "/404.html" }, { "code": 403, "path": "/e/403.html" }] })
            }
            "indexes" => json!({ "listing": "disabled" }),
            "mime-types" => {
                json!({ "entries": [{ "type": "Text/Markdown", "extensions": ["MD", ".markdown"] }] })
            }
            "handlers" => {
                json!({ "entries": [{ "handler": "server-parsed", "extensions": [".shtml"] }, { "handler": "cgi-script", "extensions": [".pl"] }] })
            }
            "hotlink" => {
                json!({ "enabled": true, "allowedHosts": ["example.com"], "extensions": ["png", "JPG"], "allowEmptyReferrer": true, "redirectUrl": "https://example.com/no" })
            }
            _ => {
                json!({ "entries": [{ "status": 301, "path": "/a", "target": "https://other.example/x" }, { "status": 302, "path": "/a/b/", "target": "https://other.example/" }] })
            }
        }
    }

    #[test]
    fn every_feature_renders_policy_clean_blocks_that_read_back_exactly() {
        for feature in FEATURES {
            let model = parse(feature, &sample(feature), "example.com").unwrap();
            let body = render(&model);
            let file = Htaccess::parse("Header set X 1\n").with_block(feature, &body);
            assert!(
                inspect(&file).unwrap().valid,
                "{feature}: {:?}",
                inspect(&file).unwrap().issues
            );
            let (back, managed, conflict) = read(&Htaccess::parse(&file), feature, "example.com");
            assert_eq!((back, managed, conflict), (model, true, None), "{feature}");
        }
        assert_eq!(
            render(&parse("hotlink", &sample("hotlink"), "example.com").unwrap()),
            vec![
                "RewriteEngine On",
                "RewriteCond %{HTTP_REFERER} !^$",
                "RewriteCond %{HTTP_REFERER} !^https?://example\\.com(?::[0-9]+)?(?:/|$) [NC]",
                "RewriteRule \\.(?:png|jpg)$ https://example.com/no [R=302,NC,L]",
            ]
        );
        assert_eq!(
            render(&parse("handlers", &sample("handlers"), "example.com").unwrap()),
            vec![
                "Options +ExecCGI",
                "Options +IncludesNOEXEC",
                "AddHandler cgi-script .pl",
                "AddHandler server-parsed .shtml"
            ]
        );
    }

    #[test]
    fn unsafe_models_are_refused_by_field() {
        let fields = |f: &str, v: Value| -> Vec<String> {
            parse(f, &v, "example.com").unwrap_err().detail["fields"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| {
                    format!(
                        "{}:{}",
                        i["field"].as_str().unwrap(),
                        i["code"].as_str().unwrap()
                    )
                })
                .collect()
        };
        assert_eq!(
            fields(
                "redirects",
                json!({ "entries": [{ "status": 301, "path": "/a", "target": "https://www.example.com/a/b" }] })
            ),
            ["entries.0.target:redirect_loop"]
        );
        assert_eq!(
            fields(
                "handlers",
                json!({ "entries": [{ "handler": "cgi-script", "extensions": [".php"] }] })
            ),
            ["entries.0.extensions.0:system_extension"]
        );
        assert_eq!(
            fields(
                "handlers",
                json!({ "entries": [{ "handler": "server-status", "extensions": [".x"] }] })
            ),
            ["entries.0.handler:handler_not_permitted"]
        );
        assert_eq!(
            fields(
                "mime-types",
                json!({ "entries": [{ "type": "application/x-httpd-php", "extensions": [".txt"] }] })
            ),
            ["entries.0.type:executable_type"]
        );
        assert_eq!(
            fields(
                "error-pages",
                json!({ "entries": [{ "code": 404, "path": "/../x" }] })
            ),
            ["entries.0.path:path"]
        );
        assert_eq!(
            fields(
                "hotlink",
                json!({ "enabled": true, "allowedHosts": [], "extensions": ["png"], "allowEmptyReferrer": true, "redirectUrl": "https://x.example/a.png" })
            ),
            ["allowedHosts:required", "redirectUrl:redirect_loop"]
        );
        assert!(absolute_url(&json!("https://u:p@example.com/"), false).is_none());
        assert!(absolute_url(&json!("https://example.com/%41"), true).is_none());
    }

    #[test]
    fn a_hand_edited_block_is_a_conflict() {
        let doc =
            Htaccess::parse("# BEGIN xPanel indexes\nOptions  +Indexes\n# END xPanel indexes\n");
        assert_eq!(
            read(&doc, "indexes", "example.com").2,
            Some(("block_modified", 1))
        );
        let off = Htaccess::parse("RewriteEngine off\n");
        assert_eq!(
            read(&off, "hotlink", "example.com").2,
            Some(("rewrite_disabled", 1))
        );
    }
}
