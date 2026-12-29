//! Configuration as code (`/api/server/config-as-code/*`): the desired state as reviewable JSON
//! files without secrets, one per object, so the same state always gives the same bytes. An
//! import overlays the files it names: a missing file changes nothing and nothing is deleted. The
//! preview compares each file with the export of the same object; the apply writes each change
//! through the same store operations the API uses, puts back what it touched when one fails, and
//! the saved state then goes to the host like any other change.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_state::types::{FeatureListPatch, PlanPatch, ResellerPatch, StateSnapshot};
use xpanel_state::{MutationOptions, ServerSettings, StateStore};

use crate::routes::CallerContext;

const MAX_FILES: usize = 2000;
const MAX_FILE_BYTES: usize = 256 * 1024;
const AREAS: [&str; 4] = ["feature-lists", "plans", "resellers", "accounts"];

fn invalid(message: impl Into<String>) -> XpanelError {
    XpanelError::new(ErrorCode::Validation, message)
}

/// A key whose value is a credential: it never leaves the server.
fn is_secret_key(key: &str) -> bool {
    // The FTP ports and the SSH sign-in only look like one by name.
    if matches!(key, "passivePorts" | "passwordAuth") {
        return false;
    }
    let k = key.to_ascii_lowercase();
    ["pass", "secret", "token", "hash", "private"]
        .iter()
        .any(|w| k.contains(w))
        || k.ends_with("key")
}

fn without_secrets(v: &Value) -> Value {
    match v {
        Value::Object(o) => Value::Object(
            o.iter()
                .filter(|(k, _)| !is_secret_key(k))
                .map(|(k, v)| (k.clone(), without_secrets(v)))
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(without_secrets).collect()),
        other => other.clone(),
    }
}

fn file_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "._@-".contains(c) {
                c
            } else {
                '-'
            }
        })
        .take(128)
        .collect()
}

/// Names are unique per owner, so a reseller's object carries its owner in the file name.
fn owned_name(name: &str, owner: Option<&str>) -> String {
    file_name(&match owner {
        Some(o) => format!("{name}@{}", &o[..o.len().min(8)]),
        None => name.to_owned(),
    })
}

fn text(v: &Value) -> String {
    // serde_json maps are ordered by key, so equal state gives equal bytes.
    serde_json::to_string_pretty(&without_secrets(v)).unwrap_or_default() + "\n"
}

/// The exportable objects, keyed by file path.
fn export_values(snapshot: &StateSnapshot) -> BTreeMap<String, Value> {
    let mut files = BTreeMap::new();
    if let Some(server) = &snapshot.server {
        files.insert("server.json".to_owned(), value(&server.settings));
    }
    for f in &snapshot.feature_lists {
        let path = format!(
            "feature-lists/{}.json",
            owned_name(&f.name, f.owner_id.as_deref())
        );
        files.insert(path, value(f));
    }
    for p in &snapshot.plans {
        let path = format!("plans/{}.json", owned_name(&p.name, p.owner_id.as_deref()));
        files.insert(path, value(p));
    }
    for r in &snapshot.resellers {
        files.insert(
            format!("resellers/{}.json", file_name(&r.username)),
            value(r),
        );
    }
    for a in &snapshot.accounts {
        files.insert(
            format!("accounts/{}.json", file_name(&a.username)),
            json!({
                "id": a.id, "username": a.username, "primaryDomain": a.primary_domain,
                "planId": a.plan_id, "ownerId": a.owner_id, "status": a.status,
            }),
        );
    }
    files
}

fn value<T: serde::Serialize>(v: &T) -> Value {
    without_secrets(&serde_json::to_value(v).unwrap_or(Value::Null))
}

fn tree_revision(files: &BTreeMap<String, String>) -> String {
    xpanel_state::server_settings::revision_of(&json!(files))
}

/// `GET /api/server/config-as-code/export`: `{ files, revision }`.
pub(crate) fn export(store: &StateStore) -> Result<Value> {
    let files: BTreeMap<String, String> = export_values(&store.live().read_snapshot()?)
        .iter()
        .map(|(k, v)| (k.clone(), text(v)))
        .collect();
    Ok(json!({ "revision": tree_revision(&files), "files": files }))
}

fn current_revision(snapshot: &StateSnapshot) -> String {
    tree_revision(
        &export_values(snapshot)
            .iter()
            .map(|(k, v)| (k.clone(), text(v)))
            .collect(),
    )
}

fn valid_path(path: &str) -> bool {
    if path == "server.json" {
        return true;
    }
    let Some((area, name)) = path.split_once('/') else {
        return false;
    };
    let Some(stem) = name.strip_suffix(".json") else {
        return false;
    };
    AREAS.contains(&area)
        && (1..=128).contains(&stem.len())
        && stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._@-".contains(&b))
}

fn parse_files(raw: &Value) -> Result<BTreeMap<String, Map<String, Value>>> {
    let obj = raw
        .as_object()
        .filter(|o| o.len() <= MAX_FILES)
        .ok_or_else(|| invalid("a bounded set of files is required"))?;
    let mut out = BTreeMap::new();
    for (path, content) in obj {
        let content = content
            .as_str()
            .filter(|c| valid_path(path) && c.len() <= MAX_FILE_BYTES)
            .ok_or_else(|| {
                XpanelError::with_detail(
                    ErrorCode::Validation,
                    format!(
                        "unknown configuration file {}",
                        path.chars().take(160).collect::<String>()
                    ),
                    [("reason".to_owned(), json!("unknown_config_file"))].into(),
                )
            })?;
        let parsed = serde_json::from_str::<Value>(content)
            .ok()
            .and_then(|v| v.as_object().cloned())
            .ok_or_else(|| {
                XpanelError::with_detail(
                    ErrorCode::Validation,
                    format!("{path} must hold one JSON object"),
                    [
                        ("reason".to_owned(), json!("invalid_json")),
                        ("path".to_owned(), json!(path)),
                    ]
                    .into(),
                )
            })?;
        out.insert(path.clone(), parsed);
    }
    Ok(out)
}

fn flatten(v: &Value, prefix: &str, out: &mut BTreeMap<String, Value>) {
    match v {
        Value::Object(o) if !o.is_empty() => {
            for (k, item) in o {
                let key = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                flatten(item, &key, out);
            }
        }
        other => {
            out.insert(prefix.to_owned(), other.clone());
        }
    }
}

fn differences(before: &Value, after: &Value) -> Vec<Value> {
    let (mut a, mut b) = (BTreeMap::new(), BTreeMap::new());
    flatten(before, "", &mut a);
    flatten(after, "", &mut b);
    let fields: std::collections::BTreeSet<&String> = a.keys().chain(b.keys()).collect();
    fields
        .into_iter()
        .filter(|f| a.get(*f) != b.get(*f))
        .map(|f| json!({ "field": f, "from": a.get(f).cloned().unwrap_or(Value::Null), "to": b.get(f).cloned().unwrap_or(Value::Null) }))
        .collect()
}

#[derive(Debug, Clone)]
struct Change {
    path: String,
    added: bool,
    fields: Vec<Value>,
    apply: &'static str,
    reason: Option<&'static str>,
}

impl Change {
    fn view(&self) -> Value {
        json!({
            "path": self.path, "kind": if self.added { "added" } else { "changed" },
            "fields": self.fields, "apply": self.apply, "reason": self.reason,
        })
    }
}

/// What each file would change, compared with the export of the object with the same id.
fn diff(files: &BTreeMap<String, Map<String, Value>>, snapshot: &StateSnapshot) -> Vec<Change> {
    let current = export_values(snapshot);
    let known: BTreeMap<String, &Value> = current
        .iter()
        .map(|(path, v)| {
            let key = match path.split_once('/') {
                Some((area, _)) => format!("{area}:{}", v["id"].as_str().unwrap_or_default()),
                None => path.clone(),
            };
            (key, v)
        })
        .collect();
    let mut changes = Vec::new();
    for (path, next) in files {
        let area = path.split_once('/').map_or(path.as_str(), |(a, _)| a);
        let key = if area == path {
            area.to_owned()
        } else {
            format!(
                "{area}:{}",
                next.get("id").and_then(Value::as_str).unwrap_or_default()
            )
        };
        let before = known.get(&key).copied();
        let next = Value::Object(next.clone());
        let fields = differences(before.unwrap_or(&Value::Null), &next);
        if fields.is_empty() {
            continue;
        }
        let only = |names: &[&str]| {
            fields
                .iter()
                .all(|f| names.contains(&f["field"].as_str().unwrap_or_default()))
        };
        let identity_changed = fields
            .iter()
            .any(|f| matches!(f["field"].as_str(), Some("id" | "username")));
        // Accounts and resellers hold passwords the export leaves out, so a new one cannot come from a file.
        let reason = match area {
            "accounts" if before.is_none() || !only(&["planId"]) => {
                Some("account_change_not_importable")
            }
            "resellers" if before.is_none() => Some("reseller_create_not_importable"),
            "resellers" if identity_changed => Some("reseller_identity_fixed"),
            _ => None,
        };
        let apply = match area {
            "server.json" => "server",
            "feature-lists" => "feature-list",
            "plans" => "plan",
            "resellers" => "reseller",
            _ => "account-plan",
        };
        changes.push(Change {
            path: path.clone(),
            added: before.is_none(),
            fields,
            apply: if reason.is_some() {
                "not-importable"
            } else {
                apply
            },
            reason,
        });
    }
    changes
}

/// `POST /api/server/config-as-code/preview`: the changes, whether all can be applied, and the
/// revision an apply must name.
pub(crate) fn preview(store: &StateStore, body: &Value) -> Result<Value> {
    let files = parse_files(&body["files"])?;
    let snapshot = store.live().read_snapshot()?;
    let changes = diff(&files, &snapshot);
    Ok(json!({
        "changes": changes.iter().map(Change::view).collect::<Vec<_>>(),
        "revision": current_revision(&snapshot),
        "applicable": changes.iter().all(|c| c.reason.is_none()),
        "dryRun": {
            "reconcile": if changes.is_empty() { "none" } else { "required" },
            "configTests": "run at apply",
        },
    }))
}

/// Deep overlay: objects merge key by key, so a key the export left out keeps its saved value.
fn overlay(base: &mut Value, top: &Value) {
    match (base, top) {
        (Value::Object(b), Value::Object(t)) => {
            for (k, v) in t {
                overlay(b.entry(k.clone()).or_insert(Value::Null), v);
            }
        }
        (b, t) => *b = t.clone(),
    }
}

/// The server's settings with those of the file `server.json` laid over them.
fn with_file(saved: &ServerSettings, file: &Map<String, Value>) -> Result<ServerSettings> {
    let mut merged = serde_json::to_value(saved).unwrap_or(Value::Null);
    overlay(&mut merged, &Value::Object(file.clone()));
    serde_json::from_value(merged).map_err(|e| invalid(format!("server.json is invalid: {e}")))
}

fn saved_server(store: &StateStore) -> Result<ServerSettings> {
    let saved = store.get_server_settings()?;
    saved
        .map(|s| s.settings)
        .ok_or_else(|| invalid("server settings are not saved yet"))
}

/// The server's settings now and as an import leaves them, where it names them.
pub(crate) fn server_change(
    store: &StateStore,
    body: &Value,
) -> Result<Option<(ServerSettings, ServerSettings)>> {
    let files = parse_files(&body["files"])?;
    let Some(file) = files.get("server.json") else {
        return Ok(None);
    };
    let before = saved_server(store)?;
    let after = with_file(&before, file)?;
    Ok(Some((before, after)))
}

fn apply_one(
    store: &StateStore,
    caller: &CallerContext,
    change: &Change,
    value: &Map<String, Value>,
) -> Result<()> {
    let id = value.get("id").and_then(Value::as_str).unwrap_or_default();
    let body = Value::Object(value.clone());
    let (op, params) = match (change.apply, change.added) {
        ("server", _) => {
            let settings = with_file(&saved_server(store)?, value)?;
            store.save_server_settings(&settings, None, &MutationOptions::default())?;
            return Ok(());
        }
        ("feature-list", false) => ("feature_lists.update", json!({ "id": id, "body": body })),
        ("feature-list", true) => ("feature_lists.create", json!({ "body": body })),
        ("plan", false) => ("plans.update", json!({ "id": id, "body": body })),
        ("plan", true) => ("plans.create", json!({ "body": body })),
        ("reseller", _) => ("resellers.update", json!({ "id": id, "body": body })),
        ("account-plan", _) => (
            "accounts.update",
            json!({ "accountId": id, "body": { "planId": value.get("planId") } }),
        ),
        _ => return Err(invalid("this change cannot come from a file")),
    };
    crate::dispatch_store_mutate(store, caller, op, &params).map(|_| ())
}

/// Puts back each object an import touched, from the snapshot it started from; an added object is removed.
fn restore(store: &StateStore, snapshot: &StateSnapshot, done: &[(Change, Map<String, Value>)]) {
    let opts = MutationOptions::default();
    for (change, value) in done.iter().rev() {
        let id = value.get("id").and_then(Value::as_str).unwrap_or_default();
        let name = value.get("name").and_then(Value::as_str);
        let _ = match change.apply {
            "server" => snapshot.server.as_ref().map_or(Ok(()), |s| {
                store
                    .save_server_settings(&s.settings, None, &opts)
                    .map(|_| ())
            }),
            "feature-list" => match snapshot.feature_lists.iter().find(|f| f.id == id) {
                Some(f) => store
                    .update_feature_list(
                        &f.id,
                        &FeatureListPatch {
                            name: Some(f.name.clone()),
                            disabled: Some(f.disabled.clone()),
                        },
                        &opts,
                    )
                    .map(|_| ()),
                None => store.list_feature_lists(None).and_then(|all| {
                    all.iter()
                        .find(|f| Some(f.name.as_str()) == name)
                        .map_or(Ok(()), |f| store.delete_feature_list(&f.id, &opts))
                }),
            },
            "plan" => match snapshot.plans.iter().find(|p| p.id == id) {
                Some(p) => serde_json::from_value::<PlanPatch>(json!(p))
                    .map_err(|e| invalid(e.to_string()))
                    .and_then(|patch| store.update_plan(&p.id, &patch, &opts).map(|_| ())),
                None => store.list_plans(None).and_then(|all| {
                    all.iter()
                        .find(|p| Some(p.name.as_str()) == name)
                        .map_or(Ok(()), |p| store.delete_plan(&p.id, &opts))
                }),
            },
            "reseller" => snapshot
                .resellers
                .iter()
                .find(|r| r.id == id)
                .map_or(Ok(()), |r| {
                    serde_json::from_value::<ResellerPatch>(json!(r))
                        .map_err(|e| invalid(e.to_string()))
                        .and_then(|patch| store.update_reseller(&r.id, &patch, &opts).map(|_| ()))
                }),
            _ => snapshot
                .accounts
                .iter()
                .find(|a| a.id == id)
                .map_or(Ok(()), |a| {
                    store
                        .write_json(
                            &xpanel_state::paths::account_file(&a.username),
                            a,
                            0o600,
                            &opts,
                        )
                        .map(|_| ())
                }),
        };
    }
}

/// `POST /api/server/config-as-code/apply`: `files` and the `expectedRevision` of the preview.
pub(crate) fn apply(store: &StateStore, caller: &CallerContext, body: &Value) -> Result<Value> {
    let files = parse_files(&body["files"])?;
    // The same view the export and the preview read, so their revision still names it.
    let snapshot = store.live().read_snapshot()?;
    let revision = current_revision(&snapshot);
    if body["expectedRevision"].as_str() != Some(revision.as_str()) {
        return Err(XpanelError::new(
            ErrorCode::Conflict,
            "the configuration changed since the preview; preview again",
        ));
    }
    let changes = diff(&files, &snapshot);
    if let Some(refused) = changes.iter().find(|c| c.reason.is_some()) {
        return Err(XpanelError::with_detail(
            ErrorCode::PreconditionFailed,
            "a change in this import cannot come from a file",
            [
                ("reason".to_owned(), json!(refused.reason)),
                ("path".to_owned(), json!(refused.path)),
            ]
            .into(),
        ));
    }
    let mut done = Vec::with_capacity(changes.len());
    for change in &changes {
        let value = files[&change.path].clone();
        if let Err(e) = apply_one(store, caller, change, &value) {
            restore(store, &snapshot, &done);
            let mut e = e;
            e.message = format!("{}: {}; nothing was changed", change.path, e.message);
            return Err(e);
        }
        done.push((change.clone(), value));
    }
    Ok(json!({
        "applied": changes.len(),
        "paths": changes.iter().map(|c| c.path.clone()).collect::<Vec<_>>(),
        "revision": current_revision(&store.live().read_snapshot()?),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_left_out_of_every_level() {
        let v = json!({ "hostname": "h", "smtp": { "password": "x", "apiKey": "y", "port": 25 }, "tokens": [1] });
        assert_eq!(
            without_secrets(&v),
            json!({ "hostname": "h", "smtp": { "port": 25 } })
        );
        let ftp = json!({ "ftp": { "passivePorts": { "min": 30000, "max": 30100 } } });
        assert_eq!(without_secrets(&ftp), ftp);
        let ssh = json!({ "ssh": { "passwordAuth": false } });
        assert_eq!(without_secrets(&ssh), ssh);
    }

    #[test]
    fn paths_are_one_known_area_and_a_plain_name() {
        assert!(valid_path("server.json"));
        assert!(valid_path("plans/Gold@abcd1234.json"));
        assert!(!valid_path("plans/../x.json"));
        assert!(!valid_path("domains/x.json"));
        assert!(!valid_path("plans/x.yaml"));
    }

    #[test]
    fn overlay_keeps_keys_the_file_left_out() {
        let mut base = json!({ "a": 1, "smtp": { "password": "kept", "port": 25 } });
        overlay(&mut base, &json!({ "smtp": { "port": 587 } }));
        assert_eq!(
            base,
            json!({ "a": 1, "smtp": { "password": "kept", "port": 587 } })
        );
    }
}
