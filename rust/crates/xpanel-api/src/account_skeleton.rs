//! WHM Skeleton Directory: files root (or a reseller, for its own accounts) keeps in
//! `server/accounts/skeletons/<scope>.json` and that a new account receives at creation, written
//! as the account through the confined account file helper.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_state::StateStore;
use xpanel_state::validate::panel_config_revision;

use crate::mail_filters::{invalid, is_revision};

const MAX_FILES: usize = 100;
const MAX_FILE_BYTES: usize = 1024 * 1024;
const MAX_TOTAL_BYTES: usize = 4 * 1024 * 1024;
const MAX_PATH_BYTES: usize = 240;

fn rel(scope: &str) -> String {
    format!("accounts/skeletons/{scope}.json")
}

fn scope(reseller_id: Option<&str>) -> &str {
    reseller_id.unwrap_or("root")
}

fn unchanged(code: ErrorCode, message: &str, reason: Option<&str>) -> XpanelError {
    let mut e = XpanelError::new(code, message);
    if let Some(r) = reason {
        e.detail.insert("reason".to_owned(), json!(r));
    }
    e
}

/// `public_html` or `public_ftp`, then plain segments: nothing leaves the folder or hides as a
/// dot file.
fn assert_path(value: Option<&Value>) -> Result<String> {
    let bad = || {
        unchanged(
            ErrorCode::Validation,
            "the path must be inside public_html or public_ftp",
            Some("skeleton_path"),
        )
    };
    let path = value.and_then(Value::as_str).ok_or_else(bad)?;
    let parts: Vec<&str> = path.split('/').collect();
    let segment = |s: &&str| {
        !s.is_empty()
            && s.len() <= 128
            && s.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    };
    if !(2..=8).contains(&parts.len())
        || !matches!(parts[0], "public_html" | "public_ftp")
        || path.len() > MAX_PATH_BYTES
        || !parts[1..].iter().all(segment)
    {
        return Err(bad());
    }
    Ok(path.to_owned())
}

/// The saved files, keeping only well-formed entries.
fn files(store: &StateStore, scope: &str) -> Result<Vec<Value>> {
    let doc = store
        .server_settings()
        .read_or_default(&rel(scope), json!({ "files": [] }))?;
    Ok(doc["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|f| f["path"].is_string() && f["contentBase64"].is_string() && f["bytes"].is_u64())
        .take(MAX_FILES)
        .cloned()
        .collect())
}

fn revision(files: &[Value]) -> String {
    panel_config_revision("skeleton", &json!(files))
}

fn view_of(files: &[Value], scope: &str) -> Value {
    json!({
        "scope": scope,
        "revision": revision(files),
        "files": files.iter().map(|f| json!({ "path": f["path"], "bytes": f["bytes"] })).collect::<Vec<_>>(),
        "limits": { "files": MAX_FILES, "fileBytes": MAX_FILE_BYTES, "totalBytes": MAX_TOTAL_BYTES, "pathBytes": MAX_PATH_BYTES },
    })
}

/// `GET /api/accounts/skeleton`: the caller's files, without their content.
pub(crate) fn view(store: &StateStore, reseller_id: Option<&str>) -> Result<Value> {
    let scope = scope(reseller_id);
    Ok(view_of(&files(store, scope)?, scope))
}

/// `PUT` (with `contentBase64`) or `DELETE .../file`: one file, under the observed revision.
pub(crate) fn change(
    store: &StateStore,
    reseller_id: Option<&str>,
    body: &Map<String, Value>,
    put: bool,
) -> Result<Value> {
    let allowed: &[&str] = if put {
        &["path", "contentBase64", "expectedRevision"]
    } else {
        &["path", "expectedRevision"]
    };
    if body.keys().any(|k| !allowed.contains(&k.as_str())) {
        return Err(invalid("unsupported skeleton field"));
    }
    let path = assert_path(body.get("path"))?;
    let expected = body
        .get("expectedRevision")
        .and_then(Value::as_str)
        .filter(|r| is_revision(r))
        .ok_or_else(|| invalid("the observed skeleton revision is required"))?;
    let content = if put {
        let encoded = body
            .get("contentBase64")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("the file content must be base64"))?;
        let bytes = STANDARD
            .decode(encoded)
            .map_err(|_| invalid("the file content must be base64"))?;
        if bytes.len() > MAX_FILE_BYTES {
            return Err(unchanged(
                ErrorCode::LimitExceeded,
                "one skeleton file is at most 1 MiB",
                Some("skeleton_file_size"),
            ));
        }
        Some((encoded.to_owned(), bytes.len()))
    } else {
        None
    };
    let scope = scope(reseller_id);
    let current = files(store, scope)?;
    if revision(&current) != expected {
        return Err(XpanelError::new(
            ErrorCode::Conflict,
            "the skeleton changed since it was read; reload before saving",
        ));
    }
    let mut next: Vec<Value> = current
        .iter()
        .filter(|f| f["path"] != path.as_str())
        .cloned()
        .collect();
    match content {
        None if next.len() == current.len() => {
            return Err(XpanelError::new(
                ErrorCode::NotFound,
                "this file is not in the skeleton",
            ));
        }
        None => {}
        Some((encoded, bytes)) => {
            let total: usize =
                next.iter().filter_map(|f| f["bytes"].as_u64()).sum::<u64>() as usize + bytes;
            if next.len() >= MAX_FILES || total > MAX_TOTAL_BYTES {
                return Err(unchanged(
                    ErrorCode::LimitExceeded,
                    "the skeleton holds at most 100 files and 4 MiB",
                    Some("skeleton_full"),
                ));
            }
            if next.iter().filter_map(|f| f["path"].as_str()).any(|other| {
                other.starts_with(&format!("{path}/")) || path.starts_with(&format!("{other}/"))
            }) {
                return Err(XpanelError::new(
                    ErrorCode::Conflict,
                    "a file and a folder cannot share this name",
                ));
            }
            next.push(json!({ "path": path, "contentBase64": encoded, "bytes": bytes }));
            next.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
        }
    }
    store
        .server_settings()
        .write_json(&rel(scope), &json!({ "files": next }))?;
    Ok(view_of(&next, scope))
}

/// The account file operations that copy the skeleton of `owner` (a reseller id, or root) into a
/// new account: its folders shallowest first, then each file, never overwriting.
pub(crate) fn copy_ops(store: &StateStore, owner: Option<&str>) -> Result<Vec<Value>> {
    let files = files(store, scope(owner))?;
    let mut folders: Vec<String> = Vec::new();
    for f in &files {
        let path = f["path"].as_str().unwrap_or_default();
        let parts: Vec<&str> = path.split('/').collect();
        for depth in 1..parts.len() {
            let folder = parts[..depth].join("/");
            if folder != "public_html" && !folders.contains(&folder) {
                folders.push(folder);
            }
        }
    }
    folders.sort_by_key(|f| f.matches('/').count());
    let mut ops: Vec<Value> = folders
        .into_iter()
        .map(|path| json!({ "op": "mkdir", "path": path, "mode": 0o750 }))
        .collect();
    ops.extend(files.iter().map(|f| {
        json!({ "op": "put-bytes", "path": f["path"], "contentBase64": f["contentBase64"], "overwrite": false, "mode": 0o640 })
    }));
    Ok(ops)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_stay_inside_the_web_folders() {
        for ok in [
            "public_html/index.html",
            "public_ftp/a/b.txt",
            "public_html/_x-1.y",
        ] {
            assert_eq!(assert_path(Some(&json!(ok))).unwrap(), ok);
        }
        for bad in [
            "index.html",
            "public_html",
            "public_html/../etc/passwd",
            "public_html/.htaccess",
            "/public_html/a",
            "public_html//a",
            "mail/a",
            "public_html/a/b/c/d/e/f/g/h",
        ] {
            assert!(assert_path(Some(&json!(bad))).is_err(), "{bad}");
        }
    }
}
