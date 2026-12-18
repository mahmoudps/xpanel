//! Server languages: which locales the panels offer and the default one, PO catalogs uploaded over
//! the shipped messages, and locale copies saved under a new tag. Every change is bound to one
//! revision over all three, so a stale page never overwrites a newer change.
//!
//! State (server scope): `panel/languages.json` (policy), `panel/languages/<tag>.json` (an uploaded
//! catalog with its PO text) and `panel/language-copies/<tag>.json` (a copy with its PO text).

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};
use xpanel_core::i18n::{
    self, LOCALES, Locale, MAX_CATALOG_BYTES, PoCatalog, SOURCE_LOCALE, format_po, parse_po,
};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_state::validate::panel_config_revision;
use xpanel_state::{StateStore, now_iso_utc, sha256_hex};

const POLICY: &str = "panel/languages.json";
const OVERRIDES: &str = "panel/languages";
const COPIES: &str = "panel/language-copies";
const MAX_COPIES: usize = 8;

fn err(code: ErrorCode, message: &str) -> XpanelError {
    XpanelError::new(code, message)
}

fn with_reason(code: ErrorCode, message: &str, reason: &str) -> XpanelError {
    XpanelError::with_detail(
        code,
        message,
        BTreeMap::from([("reason".to_owned(), Value::String(reason.to_owned()))]),
    )
}

/// A BCP 47 tag such as `fr` or `pt-BR`.
pub(crate) fn valid_tag(tag: &str) -> bool {
    let mut parts = tag.split('-');
    let lang = parts.next().unwrap_or("");
    let rest: Vec<&str> = parts.collect();
    (2..=3).contains(&lang.len())
        && lang.bytes().all(|b| b.is_ascii_lowercase())
        && rest.len() <= 2
        && rest
            .iter()
            .all(|p| (2..=8).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric()))
}

fn built_in(tag: &str) -> Option<Locale> {
    match tag {
        "en" => Some(Locale::En),
        "ar" => Some(Locale::Ar),
        _ => None,
    }
}

fn override_rel(tag: &str) -> String {
    format!("{OVERRIDES}/{tag}.json")
}

fn copy_rel(tag: &str) -> String {
    format!("{COPIES}/{tag}.json")
}

struct Saved {
    policy: Option<Value>,
    overrides: BTreeMap<String, Value>,
    copies: BTreeMap<String, Value>,
}

fn read_saved(store: &StateStore) -> Result<Saved> {
    let ext = store.server_settings();
    let mut copies = BTreeMap::new();
    for tag in ext.list_json_names(COPIES)? {
        if let Some(v) = ext.read_value_if_exists(&copy_rel(&tag))? {
            copies.insert(tag, v);
        }
    }
    let mut overrides = BTreeMap::new();
    for tag in ext.list_json_names(OVERRIDES)? {
        if let Some(v) = ext.read_value_if_exists(&override_rel(&tag))? {
            overrides.insert(tag, v);
        }
    }
    Ok(Saved {
        policy: ext.read_value_if_exists(POLICY)?,
        overrides,
        copies,
    })
}

fn revision(saved: &Saved) -> String {
    let stamp = |m: &BTreeMap<String, Value>| -> Value {
        m.iter()
            .map(|(k, v)| (k.clone(), v.get("sha256").cloned().unwrap_or(Value::Null)))
            .collect::<Map<_, _>>()
            .into()
    };
    panel_config_revision(
        "panel-languages",
        &json!({
            "policy": saved.policy,
            "overrides": stamp(&saved.overrides),
            "copies": stamp(&saved.copies),
        }),
    )
}

fn str_list(v: Option<&Value>) -> Option<Vec<String>> {
    v?.as_array()?
        .iter()
        .map(|x| x.as_str().map(str::to_owned))
        .collect()
}

/// The saved catalog record is whole: its PO text still matches its digest.
fn record_po<'a>(record: &'a Value, field: &str) -> Option<&'a str> {
    let po = record.get(field)?.as_str()?;
    (record.get("sha256").and_then(Value::as_str) == Some(sha256_hex(po.as_bytes()).as_str()))
        .then_some(po)
}

fn translated_count(po: &str) -> usize {
    parse_po(po)
        .map(|c| {
            c.entries
                .iter()
                .filter(|e| !e.translation.is_empty())
                .count()
        })
        .unwrap_or(0)
}

/// `GET /api/server/panel/languages`.
pub(crate) fn view(store: &StateStore) -> Result<Value> {
    let saved = read_saved(store)?;
    let all_tags: Vec<String> = LOCALES
        .iter()
        .map(|l| l.tag.to_owned())
        .chain(saved.copies.keys().cloned())
        .collect();
    let offered = saved
        .policy
        .as_ref()
        .and_then(|p| str_list(p.get("offered")))
        .unwrap_or_else(|| all_tags.clone());
    let default_locale = saved
        .policy
        .as_ref()
        .and_then(|p| p.get("defaultLocale"))
        .and_then(Value::as_str)
        .unwrap_or(SOURCE_LOCALE.as_str())
        .to_owned();
    let shipped = i18n::shipped_catalog(Locale::Ar).entries.len();
    let override_of = |tag: &str| match saved.overrides.get(tag) {
        None => (false, "none"),
        Some(rec) if record_po(rec, "catalog").is_some() => (true, "saved"),
        Some(_) => (false, "invalid"),
    };
    let mut locales: Vec<Value> = LOCALES
        .iter()
        .map(|l| {
            let (has, state) = override_of(l.tag);
            json!({
                "tag": l.tag, "name": l.name, "nativeName": l.native_name, "dir": l.dir,
                "source": "built-in", "offered": offered.iter().any(|t| t == l.tag),
                "messages": shipped, "override": has, "overrideState": state,
            })
        })
        .collect();
    let mut copies = Vec::new();
    for (tag, rec) in &saved.copies {
        let Some(po) = record_po(rec, "po") else {
            continue;
        };
        let (has, state) = override_of(tag);
        let messages = saved
            .overrides
            .get(tag)
            .and_then(|o| record_po(o, "catalog"))
            .map_or_else(|| translated_count(po), translated_count);
        let field = |k: &str| rec.get(k).cloned().unwrap_or(Value::Null);
        locales.push(json!({
            "tag": tag, "name": field("name"), "nativeName": field("nativeName"), "dir": field("dir"),
            "source": "copy", "offered": offered.iter().any(|t| t == tag),
            "messages": messages, "override": has, "overrideState": state,
        }));
        copies.push(json!({
            "tag": tag, "name": field("name"), "source": field("source"),
            "messages": messages, "active": offered.iter().any(|t| t == tag),
        }));
    }
    Ok(json!({
        "locales": locales,
        "defaultLocale": default_locale,
        "policyState": if saved.policy.is_some() { "saved" } else { "default" },
        "updatedAt": saved.policy.as_ref().and_then(|p| p.get("updatedAt")).cloned().unwrap_or(Value::Null),
        "revision": revision(&saved),
        "copies": copies,
    }))
}

fn check_revision(saved: &Saved, params: &Value, message: &str) -> Result<()> {
    let given = params
        .get("expectedRevision")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            err(
                ErrorCode::Validation,
                "the observed languages revision is required",
            )
        })?;
    if given != revision(saved) {
        return Err(err(ErrorCode::Conflict, message));
    }
    Ok(())
}

fn exact_keys(body: &Value, keys: &[&str]) -> Result<()> {
    let obj = body
        .as_object()
        .ok_or_else(|| err(ErrorCode::Validation, "a JSON object is required"))?;
    if obj.len() != keys.len() || !keys.iter().all(|k| obj.contains_key(*k)) {
        return Err(err(
            ErrorCode::Validation,
            &format!("exactly {} are required", keys.join(", ")),
        ));
    }
    Ok(())
}

fn known_tags(saved: &Saved) -> Vec<String> {
    LOCALES
        .iter()
        .map(|l| l.tag.to_owned())
        .chain(saved.copies.keys().cloned())
        .collect()
}

/// `PUT /api/server/panel/languages`: `{offered, defaultLocale, expectedRevision}`.
pub(crate) fn update(store: &StateStore, actor: &str, body: &Value) -> Result<Value> {
    exact_keys(body, &["offered", "defaultLocale", "expectedRevision"])?;
    let saved = read_saved(store)?;
    check_revision(
        &saved,
        body,
        "language settings changed; reload before saving",
    )?;
    let known = known_tags(&saved);
    let offered = str_list(body.get("offered"))
        .filter(|list| {
            !list.is_empty()
                && list.iter().all(|t| known.contains(t))
                && list.iter().collect::<std::collections::BTreeSet<_>>().len() == list.len()
        })
        .ok_or_else(|| {
            err(
                ErrorCode::Validation,
                "offered must list one or more of this panel's locales once each",
            )
        })?;
    let default_locale = body
        .get("defaultLocale")
        .and_then(Value::as_str)
        .filter(|d| offered.iter().any(|t| t == d))
        .ok_or_else(|| {
            err(
                ErrorCode::Validation,
                "the default language must be one of the offered languages",
            )
        })?;
    store.server_settings().write_json_with_mode(
        POLICY,
        &json!({
            "offered": offered, "defaultLocale": default_locale,
            "updatedAt": now_iso_utc(), "updatedBy": actor,
        }),
        0o640,
    )?;
    view(store)
}

/// The messages a catalog for `tag` may translate: the shipped ones.
fn shipped_for() -> PoCatalog {
    i18n::shipped_catalog(Locale::Ar)
}

/// `PUT /api/server/panel/languages/<tag>/catalog`: the raw PO text, bound to `expectedRevision`.
pub(crate) fn catalog_upload(store: &StateStore, actor: &str, params: &Value) -> Result<Value> {
    let tag = params.get("tag").and_then(Value::as_str).unwrap_or("");
    let text = params
        .get("catalog")
        .and_then(Value::as_str)
        .ok_or_else(|| err(ErrorCode::Validation, "the catalog must be UTF-8 text"))?;
    let saved = read_saved(store)?;
    if tag == SOURCE_LOCALE.as_str() {
        return Err(err(
            ErrorCode::Validation,
            "the source locale has no catalog to upload",
        ));
    }
    if built_in(tag).is_none() && !saved.copies.contains_key(tag) {
        return Err(err(ErrorCode::NotFound, "no such locale on this panel"));
    }
    check_revision(
        &saved,
        params,
        "language settings changed; reload before uploading",
    )?;
    let check = i18n::validate_locale_catalog(tag, text, &shipped_for());
    if check.problem_count > 0 {
        let mut detail = BTreeMap::new();
        detail.insert("problemCount".to_owned(), json!(check.problem_count));
        detail.insert("fields".to_owned(), json!(check.problems));
        return Err(XpanelError::with_detail(
            ErrorCode::Validation,
            format!(
                "the catalog was refused: {} problem(s)",
                check.problem_count
            ),
            detail,
        ));
    }
    let entries = check
        .entries
        .iter()
        .filter(|e| !e.translation.is_empty())
        .count();
    store.server_settings().write_json_with_mode(
        &override_rel(tag),
        &json!({
            "tag": tag, "catalog": text, "sha256": sha256_hex(text.as_bytes()),
            "entries": entries, "uploadedAt": now_iso_utc(), "uploadedBy": actor,
        }),
        0o640,
    )?;
    view(store)
}

fn default_locale(saved: &Saved) -> String {
    saved
        .policy
        .as_ref()
        .and_then(|p| p.get("defaultLocale"))
        .and_then(Value::as_str)
        .unwrap_or(SOURCE_LOCALE.as_str())
        .to_owned()
}

/// `DELETE /api/server/panel/languages/<tag>/catalog`: `{expectedRevision}`.
pub(crate) fn catalog_delete(store: &StateStore, params: &Value) -> Result<Value> {
    let tag = params.get("tag").and_then(Value::as_str).unwrap_or("");
    let body = params.get("body").unwrap_or(&Value::Null);
    exact_keys(body, &["expectedRevision"])?;
    let saved = read_saved(store)?;
    check_revision(
        &saved,
        body,
        "language settings changed; reload before removing",
    )?;
    if !saved.overrides.contains_key(tag) {
        return Err(err(
            ErrorCode::Validation,
            "this locale has no uploaded catalog",
        ));
    }
    store.server_settings().remove(&override_rel(tag))?;
    view(store)
}

/// The catalog in effect for `tag`: the shipped messages (or the copy's text), with the
/// translations of its uploaded catalog over them.
fn effective_catalog(saved: &Saved, tag: &str) -> Result<PoCatalog> {
    let broken = || {
        err(
            ErrorCode::PreconditionFailed,
            "the saved catalog is invalid",
        )
    };
    let mut catalog = match saved.copies.get(tag).and_then(|c| record_po(c, "po")) {
        Some(po) => parse_po(po).map_err(|_| broken())?,
        None => built_in(tag)
            .map(i18n::shipped_catalog)
            .ok_or_else(|| err(ErrorCode::NotFound, "no such locale on this panel"))?,
    };
    if let Some(po) = saved
        .overrides
        .get(tag)
        .and_then(|o| record_po(o, "catalog"))
    {
        let uploaded = parse_po(po).map_err(|_| broken())?;
        for entry in uploaded
            .entries
            .into_iter()
            .filter(|e| !e.translation.is_empty())
        {
            match catalog
                .entries
                .iter_mut()
                .find(|e| e.id == entry.id && e.context == entry.context)
            {
                Some(e) => e.translation = entry.translation,
                None => catalog.entries.push(entry),
            }
        }
    }
    Ok(catalog)
}

/// `GET /api/server/panel/languages/<tag>/catalog`: the catalog in effect for `tag` as PO text;
/// the source locale gives the template of its messages.
pub(crate) fn catalog_read(store: &StateStore, tag: &str) -> Result<Value> {
    let saved = read_saved(store)?;
    let mut catalog = effective_catalog(&saved, tag)?;
    let source = tag == SOURCE_LOCALE.as_str();
    if source {
        catalog
            .entries
            .iter_mut()
            .for_each(|e| e.translation.clear());
    }
    Ok(json!({
        "locale": tag,
        "filename": format!("{tag}.{}", if source { "pot" } else { "po" }),
        "catalog": format_po(&catalog),
    }))
}

/// Installs every valid uploaded catalog of a built-in locale in this process, and removes the
/// ones no longer saved, so server messages use them at once.
pub(crate) fn install_catalogs(store: &StateStore) -> Result<()> {
    let saved = read_saved(store)?;
    for info in LOCALES.iter().filter(|l| l.tag != SOURCE_LOCALE.as_str()) {
        let Some(locale) = built_in(info.tag) else {
            continue;
        };
        let uploaded = saved
            .overrides
            .get(info.tag)
            .and_then(|o| record_po(o, "catalog"))
            .and_then(|po| parse_po(po).ok())
            .map(|c| i18n::catalog_from_entries(&c.entries));
        i18n::install_catalog(locale, uploaded);
    }
    Ok(())
}

/// The locales the panels offer, in registry order, and the default one: the saved policy's, or
/// every locale with the source locale first. The interface ships its message catalogs for the
/// built-in locales only, so a locale copy (which translates server messages) is not offered
/// there.
pub(crate) fn offered(store: &StateStore) -> Result<(Vec<Value>, String)> {
    let policy = read_saved(store)?.policy;
    let wanted = policy.as_ref().and_then(|p| str_list(p.get("offered")));
    let list: Vec<&i18n::LocaleInfo> = LOCALES
        .iter()
        .filter(|l| wanted.as_ref().is_none_or(|w| w.iter().any(|t| t == l.tag)))
        .collect();
    let list = if list.is_empty() {
        LOCALES.iter().collect()
    } else {
        list
    };
    let default_locale = policy
        .as_ref()
        .and_then(|p| p.get("defaultLocale"))
        .and_then(Value::as_str)
        .filter(|d| list.iter().any(|l| l.tag == *d))
        .unwrap_or(list[0].tag)
        .to_owned();
    let entries = list
        .iter()
        .map(|l| json!({ "tag": l.tag, "name": l.name, "nativeName": l.native_name, "dir": l.dir, "script": l.script }))
        .collect();
    Ok((entries, default_locale))
}

fn locale_dir(saved: &Saved, source: &str) -> Value {
    match built_in(source) {
        Some(l) => json!(l.dir()),
        None => saved
            .copies
            .get(source)
            .and_then(|c| c.get("dir"))
            .cloned()
            .unwrap_or(json!("ltr")),
    }
}

/// `POST /api/server/panel/languages/copies`: `{tag, source, expectedRevision}` saves a new locale
/// whose catalog starts as a copy of `source`.
pub(crate) fn copy_create(store: &StateStore, actor: &str, body: &Value) -> Result<Value> {
    exact_keys(body, &["tag", "source", "expectedRevision"])?;
    let saved = read_saved(store)?;
    check_revision(
        &saved,
        body,
        "language settings changed; reload before saving",
    )?;
    let tag = body
        .get("tag")
        .and_then(Value::as_str)
        .filter(|t| valid_tag(t))
        .ok_or_else(|| {
            err(
                ErrorCode::Validation,
                "the new code must be a language tag such as fr or pt-BR",
            )
        })?;
    let source = body.get("source").and_then(Value::as_str).unwrap_or("");
    if built_in(tag).is_some() || saved.copies.contains_key(tag) {
        return Err(with_reason(
            ErrorCode::Conflict,
            "a locale with this code already exists",
            "locale_exists",
        ));
    }
    if saved.copies.len() >= MAX_COPIES {
        return Err(with_reason(
            ErrorCode::LimitExceeded,
            "at most 8 locale copies can be saved",
            "too_many_locales",
        ));
    }
    let mut catalog = effective_catalog(&saved, source).map_err(|e| {
        if e.code == ErrorCode::NotFound {
            err(
                ErrorCode::Validation,
                "the source must be a locale of this panel",
            )
        } else {
            e
        }
    })?;
    catalog.header.insert("Language".to_owned(), tag.to_owned());
    catalog.header.insert(
        "Content-Type".to_owned(),
        "text/plain; charset=UTF-8".to_owned(),
    );
    let po = format_po(&catalog);
    if po.len() > MAX_CATALOG_BYTES {
        return Err(err(
            ErrorCode::Validation,
            "the source catalog is too large",
        ));
    }
    store.server_settings().write_json_with_mode(
        &copy_rel(tag),
        &json!({
            "tag": tag, "name": tag, "nativeName": tag, "dir": locale_dir(&saved, source),
            "source": source, "po": po, "sha256": sha256_hex(po.as_bytes()),
            "createdAt": now_iso_utc(), "createdBy": actor,
        }),
        0o640,
    )?;
    view(store)
}

/// `DELETE /api/server/panel/languages/copies/<tag>`: `{expectedRevision}`; removes the copy, its
/// uploaded catalog and its place in the offered list.
pub(crate) fn copy_delete(store: &StateStore, params: &Value) -> Result<Value> {
    let tag = params.get("tag").and_then(Value::as_str).unwrap_or("");
    let body = params.get("body").unwrap_or(&Value::Null);
    exact_keys(body, &["expectedRevision"])?;
    let saved = read_saved(store)?;
    check_revision(
        &saved,
        body,
        "language settings changed; reload before removing",
    )?;
    if !saved.copies.contains_key(tag) {
        return Err(err(ErrorCode::NotFound, "no such locale copy"));
    }
    if default_locale(&saved) == tag {
        return Err(with_reason(
            ErrorCode::Conflict,
            "the default language cannot be deleted",
            "protected_locale",
        ));
    }
    if let Some(mut policy) = saved.policy.clone()
        && let Some(list) = str_list(policy.get("offered"))
        && list.iter().any(|t| t == tag)
    {
        policy["offered"] = json!(list.into_iter().filter(|t| t != tag).collect::<Vec<_>>());
        store
            .server_settings()
            .write_json_with_mode(POLICY, &policy, 0o640)?;
    }
    store.server_settings().remove(&override_rel(tag))?;
    store.server_settings().remove(&copy_rel(tag))?;
    view(store)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_tags_follow_bcp47_shape() {
        for ok in ["fr", "pt-BR", "zh-Hant-TW", "ast"] {
            assert!(valid_tag(ok), "{ok}");
        }
        for bad in ["", "F", "fr_FR", "fr-", "../x", "abcd", "fr-a-b-c"] {
            assert!(!valid_tag(bad), "{bad}");
        }
    }
}
