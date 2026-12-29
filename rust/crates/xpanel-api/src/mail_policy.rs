//! Server mail policy (WHM mail pages): one saved file per section under
//! `server/mailx/<section>.json`, written under its sha256 revision, then applied to the host
//! by the generation the compiler renders from those files.

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_os::mail_policy::{self as policy, MailPolicy};
use xpanel_state::paths::AccountSetting;
use xpanel_state::{CertificateSource, MutationOptions, StateStore, now_iso_utc};

use crate::routes::CallerContext;

pub(crate) fn invalid(field: &str) -> XpanelError {
    field_err(field, format!("invalid mail policy field: {field}"))
}

pub(crate) fn field_err(field: &str, message: impl Into<String>) -> XpanelError {
    XpanelError::with_detail(
        ErrorCode::Validation,
        message,
        [("field".to_string(), json!(field))].into(),
    )
}

fn section_of(params: &Value) -> Result<&str> {
    params["section"]
        .as_str()
        .filter(|s| policy::is_section(s))
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "unknown mail policy section"))
}

pub(crate) fn stored(store: &StateStore, section: &str) -> Result<Option<Value>> {
    store
        .server_settings()
        .read_value_if_exists(&policy::section_path(section))
}

/// Revisions never hash a password: a secret change rotates its random version instead.
pub fn revision(namespace: &str, stored: Option<&Value>) -> String {
    let mut safe = stored.cloned().unwrap_or(Value::Null);
    if let Some(version) = safe["secret"].get("version").cloned() {
        safe["secret"] = json!({ "version": version });
    }
    let mut bytes = format!("xpanel-mailx:{namespace}\0").into_bytes();
    bytes.extend(serde_json::to_vec(&safe).unwrap_or_default());
    xpanel_os::crypto::sha256_hex(&bytes)
}

/// One value for the whole saved policy, so an apply runs exactly what the page last read.
pub fn composite_revision(store: &StateStore) -> Result<String> {
    let mut parts = serde_json::Map::new();
    for s in policy::SECTIONS {
        parts.insert(
            s.to_string(),
            json!(revision(s, stored(store, s)?.as_ref())),
        );
    }
    let mut archives = Vec::new();
    for (id, saved) in store.account_settings(AccountSetting::MailArchive)? {
        archives.push(json!([id, revision("archive", Some(&saved))]));
    }
    archives.sort_by(|a, b| a[0].as_str().cmp(&b[0].as_str()));
    Ok(revision(
        "composite",
        Some(&json!({ "sections": parts, "archives": archives })),
    ))
}

pub(crate) fn saved_policy(store: &StateStore) -> Result<MailPolicy> {
    let mut out = MailPolicy::default();
    for s in policy::SECTIONS {
        if let Some(v) = stored(store, s)? {
            out.sections.insert(s.to_string(), v["policy"].clone());
        }
    }
    Ok(out)
}

fn public_policy(section: &str, saved: Option<&Value>) -> Value {
    let mut p = saved
        .map(|v| v["policy"].clone())
        .unwrap_or_else(|| policy::defaults(section));
    if section == "relay" {
        p["passwordSet"] = json!(saved.is_some_and(|v| v["secret"].is_object()));
    }
    p
}

fn certificate_choices(store: &StateStore) -> Result<Vec<Value>> {
    let now = now_iso_utc();
    Ok(store
        .live()
        .list_certificates(None)?
        .into_iter()
        .filter(|c| c.source != CertificateSource::SelfSigned && c.not_after > now)
        .take(500)
        .map(|c| json!({ "id": c.id, "names": c.names.iter().take(20).collect::<Vec<_>>(), "notAfter": c.not_after }))
        .collect())
}

/// `MailxSectionResponse`: the saved section, without host observation (`host` is filled by
/// [`with_host`] from the agent).
pub fn view(store: &StateStore, params: &Value) -> Result<Value> {
    let section = section_of(params)?;
    let saved = stored(store, section)?;
    let mut out = json!({
        "section": section,
        "saved": saved.is_some(),
        "revision": revision(section, saved.as_ref()),
        "compositeRevision": composite_revision(store)?,
        "policy": public_policy(section, saved.as_ref()),
        "defaults": public_policy(section, None),
        "updatedAt": saved.as_ref().map_or(Value::Null, |v| v["updatedAt"].clone()),
        "updatedBy": saved.as_ref().map_or(Value::Null, |v| v["updatedBy"].clone()),
        "host": "not-connected",
        "observedAt": null,
        "state": if saved.is_some() { "unavailable" } else { "not-saved" },
        "engine": null,
        "application": null,
    });
    if section == "country" {
        let geoip = xpanel_os::geoip::installed_status();
        out["geoip"] = json!({ "installed": geoip.is_some(), "month": geoip.map(|g| g.month) });
    }
    if section == "server" {
        out["choices"] = json!({ "certificates": certificate_choices(store)? });
    }
    Ok(out)
}

/// Adds the agent's observation (`/host/mailx/state`) to a section view; an unreadable
/// observation leaves the host unverified instead of guessing a state.
pub fn with_host(mut view: Value, observed: std::result::Result<Value, ()>) -> Value {
    let section = view["section"].as_str().unwrap_or("").to_string();
    let Ok(o) = observed else {
        view["host"] = json!("unverified");
        return view;
    };
    let state = o["sections"][&section]
        .as_str()
        .filter(|s| ["not-saved", "applied", "pending", "unavailable"].contains(s));
    let Some(state) = state else {
        view["host"] = json!("unverified");
        return view;
    };
    view["host"] = json!("connected");
    view["observedAt"] = o["observedAt"].clone();
    view["state"] = json!(state);
    if ["spam", "spamd", "greylist"].contains(&section.as_str()) {
        view["engine"] = o["engine"].clone();
    }
    if section == "country" {
        view["geoip"] = o["geoip"].clone();
    }
    view
}

pub(crate) fn check_revision(body: &Value, current: &str) -> Result<()> {
    match body["expectedRevision"].as_str() {
        Some(r) if r.len() == 64 && r.bytes().all(|b| b.is_ascii_hexdigit()) => {
            if r == current {
                Ok(())
            } else {
                Err(XpanelError::new(
                    ErrorCode::Conflict,
                    "mail policy changed; reload before saving",
                ))
            }
        }
        _ => Err(XpanelError::new(
            ErrorCode::Validation,
            "expectedRevision must be the captured revision",
        )),
    }
}

/// Certificates must be saved, issued or uploaded and unexpired; routed and greylisted domains
/// must be hosted here; blocking countries needs the installed GeoIP country database.
fn admit(store: &StateStore, section: &str, p: &Value) -> Result<()> {
    let hosted = || -> Result<Vec<String>> {
        Ok(store
            .list_domains(None)?
            .into_iter()
            .map(|d| d.name.to_ascii_lowercase())
            .collect())
    };
    match section {
        "country"
            if p["blocked"].as_array().is_some_and(|b| !b.is_empty())
                && xpanel_os::geoip::installed_status().is_none() =>
        {
            Err(XpanelError::with_detail(
                ErrorCode::EngineUnavailable,
                "the country database (DB-IP IP to Country Lite) is not installed on this server yet, \
                 so no country can be blocked; the agent downloads it from download.db-ip.com every month",
                [("reason".to_string(), json!("host_gated"))].into(),
            ))
        }
        "greylist" | "routing" => {
            let hosted = hosted()?;
            let rows = p["domains"].as_array().cloned().unwrap_or_default();
            let names = rows
                .iter()
                .map(|r| r.as_str().or_else(|| r["domain"].as_str()).unwrap_or(""));
            if names.into_iter().any(|d| !hosted.iter().any(|h| h == d)) {
                return Err(field_err(
                    "domains",
                    format!("{section} can only be set for domains hosted on this server"),
                ));
            }
            Ok(())
        }
        "server" => {
            let choices = certificate_choices(store)?;
            for (name, id) in p["certificates"].as_object().into_iter().flatten() {
                if let Some(id) = id.as_str()
                    && !choices.iter().any(|c| c["id"] == id)
                {
                    return Err(field_err(
                        &format!("certificates.{name}"),
                        "choose an issued or uploaded certificate that has not expired",
                    ));
                }
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Saves a section whose policy came from another server; the caller applies the generation.
pub(crate) fn save(store: &StateStore, section: &str, p: &Value) -> Result<()> {
    let parsed = policy::parse(section, p).map_err(|f| invalid(&f))?;
    admit(store, section, &parsed)?;
    let next = json!({
        "section": section,
        "policy": parsed,
        "updatedAt": now_iso_utc(),
        "updatedBy": null,
    });
    store
        .server_settings()
        .write_json_with_mode(&policy::section_path(section), &next, 0o640)
}

/// `PUT /api/server/mailx/{section}`: validates, checks the revision and saves the section.
/// The caller applies the generation afterwards.
pub fn put(
    store: &StateStore,
    caller: &CallerContext,
    params: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    let section = section_of(params)?;
    let body = &params["body"];
    let allowed: &[&str] = if section == "relay" {
        &["policy", "expectedRevision", "password"]
    } else {
        &["policy", "expectedRevision"]
    };
    let keys = body
        .as_object()
        .map(|o| o.keys().map(String::as_str).collect::<Vec<_>>())
        .unwrap_or_default();
    if keys.len() != allowed.len() || keys.iter().any(|k| !allowed.contains(k)) {
        return Err(XpanelError::new(
            ErrorCode::Validation,
            "mail policy request requires only supported fields",
        ));
    }
    let parsed = policy::parse(section, &body["policy"]).map_err(|f| invalid(&f))?;
    admit(store, section, &parsed)?;
    let before = stored(store, section)?;
    check_revision(body, &revision(section, before.as_ref()))?;
    let mut next = json!({
        "section": section,
        "policy": parsed,
        "updatedAt": now_iso_utc(),
        "updatedBy": caller.username(),
    });
    if section == "relay" {
        let password = match &body["password"] {
            Value::Null => None,
            Value::String(p) if policy::is_relay_password(p) => Some(p.clone()),
            _ => {
                return Err(field_err(
                    "password",
                    "the relay password must be 1 to 256 printable characters without edge spaces",
                ));
            }
        };
        // null keeps the saved password; a username without any password cannot sign in
        let secret = match (&next["policy"]["username"], password) {
            (Value::Null, _) => Value::Null,
            (_, Some(p)) => json!({ "password": p, "version": uuid::Uuid::new_v4().to_string() }),
            (_, None) => before.as_ref().map_or(Value::Null, |b| b["secret"].clone()),
        };
        if next["policy"]["username"].is_string() && secret.is_null() {
            return Err(field_err(
                "password",
                "a relay username requires a password",
            ));
        }
        next["secret"] = secret;
    }
    let same = before.as_ref().is_some_and(|b| {
        b["policy"] == next["policy"] && (section != "relay" || body["password"].is_null())
    });
    if !same {
        let mode = if section == "relay" { 0o600 } else { 0o640 };
        store.write_json(
            &format!("server/{}", policy::section_path(section)),
            &next,
            mode,
            opts,
        )?;
    }
    let mut out = view(store, &json!({ "section": section }))?;
    out["stateChanged"] = json!(!same);
    Ok(out)
}

/// `POST /api/server/mailx/{section}/preview`: what saving the policy would change in the
/// rendered configuration. Only the server and routing sections have a preview.
pub fn preview(store: &StateStore, params: &Value) -> Result<Value> {
    let section = section_of(params)?;
    if section != "server" && section != "routing" {
        return Err(XpanelError::new(
            ErrorCode::NotFound,
            "this section has no preview",
        ));
    }
    let body = &params["body"];
    let parsed = policy::parse(section, &body["policy"]).map_err(|f| invalid(&f))?;
    admit(store, section, &parsed)?;
    check_revision(body, &revision(section, stored(store, section)?.as_ref()))?;
    let before = saved_policy(store)?;
    let mut after = before.clone();
    after.sections.insert(section.to_string(), parsed);
    let empty = Default::default();
    let render =
        |p: &MailPolicy| policy::render(p, "/etc/postfix/xpanel/mailx", None, None, &empty);
    let routing = |p: &MailPolicy| p.sections.get("routing").cloned().unwrap_or(Value::Null);
    let changes = policy::preview(
        &render(&before),
        &render(&after),
        (&routing(&before), &routing(&after)),
    );
    Ok(json!({ "section": section, "changes": changes }))
}

/// `POST /api/server/mailx/apply`: the saved policy must still be the one the page read.
pub fn apply(store: &StateStore, params: &Value) -> Result<Value> {
    check_revision(&params["body"], &composite_revision(store)?)?;
    Ok(json!({}))
}

/// The application result after the generation applied (a rolled-back apply is an error).
pub fn applied(section: Option<&str>) -> Value {
    let spam = match section {
        Some("spam") | None => "applied",
        _ => "not-saved",
    };
    json!({ "outcome": "applied", "verificationRequired": false, "spam": spam, "mailboxes": null, "reconcile": "applied", "failedCheck": null })
}

/// Configuration backups of the saved policy (WHM "Mail Configuration Manager"): root-only copies
/// under `server/mailx/backups/`, 0600 because a relay section carries its password.
const BACKUPS: &str = "mailx/backups";
pub const BACKUPS_MAX: usize = 20;

/// Every section as saved now; `null` for a section that is not saved.
fn saved_sections(store: &StateStore) -> Result<serde_json::Map<String, Value>> {
    let mut out = serde_json::Map::new();
    for s in policy::SECTIONS {
        out.insert(s.to_string(), stored(store, s)?.unwrap_or(Value::Null));
    }
    Ok(out)
}

/// What the sections configure; a relay password counts by its version only.
fn fingerprint(sections: &serde_json::Map<String, Value>) -> String {
    let safe: serde_json::Map<String, Value> = sections
        .iter()
        .map(|(s, v)| {
            let version = v["secret"].get("version").cloned().unwrap_or(Value::Null);
            (
                s.clone(),
                json!({ "policy": v.get("policy"), "secret": version }),
            )
        })
        .collect();
    revision("fingerprint", Some(&Value::Object(safe)))
}

fn backup_items(store: &StateStore) -> Result<Vec<Value>> {
    let mut names = store.server_settings().list_json_names(BACKUPS)?;
    names.sort();
    names.reverse();
    let mut out = Vec::new();
    for name in names {
        // a damaged copy cannot be restored and stays on disk for inspection
        if let Some(b) = store
            .server_settings()
            .read_value_if_exists(&format!("{BACKUPS}/{name}.json"))?
            .filter(|b| b["id"].is_string() && b["sections"].is_object())
        {
            out.push(b);
        }
    }
    Ok(out)
}

fn without_sections(mut backup: Value) -> Value {
    if let Some(o) = backup.as_object_mut() {
        o.remove("sections");
    }
    backup
}

/// `GET /api/server/mailx-config/backups`.
pub fn backups_list(store: &StateStore) -> Result<Value> {
    Ok(json!({
        "backups": backup_items(store)?.into_iter().map(without_sections).collect::<Vec<_>>(),
        "compositeRevision": composite_revision(store)?,
        "fingerprint": fingerprint(&saved_sections(store)?),
        "limit": BACKUPS_MAX,
    }))
}

/// `GET /api/server/mailx-config/backups/{id}`: a download never carries the relay password.
pub fn backup_get(store: &StateStore, params: &Value) -> Result<Value> {
    let id = params["id"].as_str().unwrap_or_default();
    let mut backup = backup_items(store)?
        .into_iter()
        .find(|b| b["id"] == id)
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "backup not found"))?;
    if backup["sections"]["relay"].is_object() {
        backup["sections"]["relay"]["secret"] = Value::Null;
    }
    Ok(backup)
}

fn write_backup(
    store: &StateStore,
    caller: &CallerContext,
    sections: serde_json::Map<String, Value>,
    reason: &str,
    opts: &MutationOptions,
) -> Result<Value> {
    let at = now_iso_utc();
    let id = uuid::Uuid::new_v4().to_string();
    let backup = json!({
        "id": id,
        "createdAt": at,
        "createdBy": caller.username(),
        "reason": reason,
        "fingerprint": fingerprint(&sections),
        "sections": sections,
    });
    let stamp: String = at
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    store.write_json(
        &format!("server/{BACKUPS}/{stamp}-{id}.json"),
        &backup,
        0o600,
        opts,
    )?;
    let mut names = store.server_settings().list_json_names(BACKUPS)?;
    names.sort();
    let excess = names.len().saturating_sub(BACKUPS_MAX);
    for name in &names[..excess] {
        store.remove_path(&format!("server/{BACKUPS}/{name}.json"), opts)?;
    }
    Ok(without_sections(backup))
}

/// `POST /api/server/mailx-config/backups`.
pub fn backup_create(
    store: &StateStore,
    caller: &CallerContext,
    opts: &MutationOptions,
) -> Result<Value> {
    let backup = write_backup(store, caller, saved_sections(store)?, "manual", opts)?;
    Ok(json!({ "backup": backup }))
}

fn exact_keys(body: &Value, keys: &[&str]) -> Result<()> {
    let o = body.as_object();
    if o.is_none_or(|o| o.len() != keys.len() || keys.iter().any(|k| !o.contains_key(*k))) {
        return Err(XpanelError::new(
            ErrorCode::Validation,
            "mail configuration request requires only supported fields",
        ));
    }
    Ok(())
}

/// A backup's sections, each checked by the section parser before anything is written.
fn parse_sections(raw: &Value) -> Result<serde_json::Map<String, Value>> {
    let bad = || {
        XpanelError::new(
            ErrorCode::Validation,
            "the backup is not a valid mail configuration backup",
        )
    };
    let o = raw.as_object().ok_or_else(bad)?;
    if o.keys().any(|k| !policy::is_section(k)) {
        return Err(bad());
    }
    let mut out = serde_json::Map::new();
    for s in policy::SECTIONS {
        let v = match o.get(s) {
            None | Some(Value::Null) => Value::Null,
            Some(Value::Object(v)) => {
                let text = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
                let mut clean = json!({
                    "section": s,
                    "policy": policy::parse(s, v.get("policy").unwrap_or(&Value::Null)).map_err(|_| bad())?,
                    "updatedAt": text("updatedAt").unwrap_or_else(now_iso_utc),
                    "updatedBy": text("updatedBy"),
                });
                if s == "relay" {
                    let secret = v.get("secret").filter(|x| {
                        x["password"]
                            .as_str()
                            .is_some_and(policy::is_relay_password)
                            && x["version"].is_string()
                    });
                    if clean["policy"]["username"].is_string() && secret.is_none() {
                        return Err(bad());
                    }
                    clean["secret"] = secret.cloned().unwrap_or(Value::Null);
                }
                clean
            }
            Some(_) => return Err(bad()),
        };
        out.insert(s.to_string(), v);
    }
    Ok(out)
}

/// Saves `next` after a safety backup of the current policy; the caller applies the generation.
fn replace(
    store: &StateStore,
    caller: &CallerContext,
    reason: &str,
    next: serde_json::Map<String, Value>,
    opts: &MutationOptions,
) -> Result<Value> {
    let before = saved_sections(store)?;
    let safety = write_backup(store, caller, before.clone(), reason, opts)?;
    for s in policy::SECTIONS {
        let rel = format!("server/{}", policy::section_path(s));
        match next.get(s).filter(|v| !v.is_null()) {
            Some(v) => {
                let mode = if s == "relay" { 0o600 } else { 0o640 };
                store.write_json(&rel, v, mode, opts)?;
            }
            None if !before[s].is_null() => {
                store.remove_path(&rel, opts)?;
            }
            None => {}
        }
    }
    Ok(json!({
        "safetyBackup": safety["id"],
        "compositeRevision": composite_revision(store)?,
        "fingerprint": fingerprint(&next),
    }))
}

/// `POST /api/server/mailx-config/restore`: a stored backup by id, or an uploaded copy, which
/// carries no relay password and so keeps the saved one for the same relay user.
pub fn restore(
    store: &StateStore,
    caller: &CallerContext,
    body: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    exact_keys(body, &["backup", "expectedRevision"])?;
    check_revision(body, &composite_revision(store)?)?;
    let sections = match &body["backup"] {
        Value::String(id) => {
            let stored = backup_items(store)?
                .into_iter()
                .find(|b| b["id"] == id.as_str())
                .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "backup not found"))?;
            parse_sections(&stored["sections"])?
        }
        Value::Object(uploaded) => {
            let mut raw = uploaded.get("sections").cloned().unwrap_or(Value::Null);
            // an upload never brings a password of its own
            if raw["relay"].is_object() {
                raw["relay"]["secret"] = Value::Null;
            }
            if let Some(user) = raw["relay"]["policy"]["username"].as_str() {
                let current = stored(store, "relay")?;
                let secret = current
                    .filter(|c| c["policy"]["username"] == user)
                    .map(|c| c["secret"].clone())
                    .filter(Value::is_object)
                    .ok_or_else(|| {
                        XpanelError::with_detail(
                            ErrorCode::PreconditionFailed,
                            "the uploaded backup names a relay user whose password is not saved here, so nothing was changed",
                            [("reason".to_string(), json!("relay_password_required"))].into(),
                        )
                    })?;
                raw["relay"]["secret"] = secret;
            }
            parse_sections(&raw)?
        }
        _ => {
            return Err(XpanelError::new(
                ErrorCode::Validation,
                "a stored backup id or an uploaded backup is required",
            ));
        }
    };
    replace(store, caller, "before-restore", sections, opts)
}

/// `POST /api/server/mailx-config/reset`: `advanced` drops the raw Postfix settings; `full`
/// rewrites every saved section with its defaults, so its files stay managed.
pub fn reset(
    store: &StateStore,
    caller: &CallerContext,
    body: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    exact_keys(body, &["type", "expectedRevision"])?;
    let kind = body["type"]
        .as_str()
        .filter(|t| *t == "advanced" || *t == "full")
        .ok_or_else(|| {
            XpanelError::new(ErrorCode::Validation, "reset type must be advanced or full")
        })?;
    check_revision(body, &composite_revision(store)?)?;
    let mut next = saved_sections(store)?;
    if kind == "advanced" {
        next.insert("advanced".to_string(), Value::Null);
    } else {
        let at = now_iso_utc();
        for (s, v) in next.iter_mut().filter(|(_, v)| !v.is_null()) {
            *v = json!({ "section": s, "policy": policy::defaults(s), "updatedAt": at, "updatedBy": "reset" });
            if s == "relay" {
                v["secret"] = Value::Null;
            }
        }
    }
    replace(store, caller, "before-reset", next, opts)
}

const SEND_LIMITS: &str = "mailx/send-limits.json";

fn send_limits_of(v: &Value) -> Option<Value> {
    let o = v.as_object().filter(|o| o.len() == 3)?;
    let n = |k: &str, max: u64| o.get(k)?.as_u64().filter(|n| *n <= max);
    Some(json!({
        "domainHourlyLimit": n("domainHourlyLimit", 1_000_000)?,
        "deferFailPercent": n("deferFailPercent", 100)?,
        "deferFailMinimum": n("deferFailMinimum", 1_000_000)?,
    }))
}

/// Thresholds the sent-mail report flags domains against; read by the report only.
pub fn send_limits_get(store: &StateStore) -> Result<Value> {
    Ok(store
        .server_settings()
        .read_value_if_exists(SEND_LIMITS)?
        .as_ref()
        .and_then(send_limits_of)
        .unwrap_or_else(
            || json!({ "domainHourlyLimit": 0, "deferFailPercent": 0, "deferFailMinimum": 5 }),
        ))
}

pub fn send_limits_put(store: &StateStore, body: &Value, opts: &MutationOptions) -> Result<Value> {
    let limits = send_limits_of(body).ok_or_else(|| {
        XpanelError::new(
            ErrorCode::Validation,
            "an hourly limit, a percentage from 0 through 100 and a minimum message count are required",
        )
    })?;
    store.write_json(&format!("server/{SEND_LIMITS}"), &limits, 0o640, opts)?;
    Ok(limits)
}

const SYSTEM_MAIL: &str = "system-mail.json";

fn system_mail_view(saved: Option<&Value>) -> Value {
    json!({ "revision": revision("system-mail", saved), "forwards": saved.cloned().unwrap_or(Value::Null) })
}

/// Where mail to root, nobody and the panel user goes (`/etc/aliases`); null keeps the host's own.
pub fn system_mail_get(store: &StateStore) -> Result<Value> {
    Ok(system_mail_view(
        store
            .server_settings()
            .read_value_if_exists(SYSTEM_MAIL)?
            .as_ref(),
    ))
}

pub fn system_mail_put(store: &StateStore, body: &Value, opts: &MutationOptions) -> Result<Value> {
    if body
        .as_object()
        .is_none_or(|o| o.len() != 2 || !o.contains_key("forwards"))
    {
        return Err(XpanelError::new(
            ErrorCode::Validation,
            "exactly forwards and expectedRevision are required",
        ));
    }
    let forwards = xpanel_os::mail::system_mail_forwards(&body["forwards"]).map_err(|user| {
        field_err(
            &user,
            "each forward must be an email address or a hosting username",
        )
    })?;
    let accounts = store.list_stored_accounts(None)?;
    for target in forwards
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(_, t)| t.as_str())
    {
        if !target.contains('@')
            && target != "root"
            && !accounts.iter().any(|a| a.username == target)
        {
            return Err(field_err(
                "forwards",
                "a local forward must name a hosting account or root",
            ));
        }
    }
    let saved = store.server_settings().read_value_if_exists(SYSTEM_MAIL)?;
    check_revision(body, &revision("system-mail", saved.as_ref()))?;
    store.write_json(&format!("server/{SYSTEM_MAIL}"), &forwards, 0o640, opts)?;
    Ok(system_mail_view(Some(&forwards)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revision_hides_the_relay_password() {
        let a = json!({ "policy": {}, "secret": { "password": "one", "version": "v1" } });
        let b = json!({ "policy": {}, "secret": { "password": "two", "version": "v1" } });
        assert_eq!(revision("relay", Some(&a)), revision("relay", Some(&b)));
        assert_ne!(revision("relay", Some(&a)), revision("relay", None));
    }

    #[test]
    fn restored_sections_keep_only_checked_fields_and_need_a_relay_password() {
        let relay =
            json!({ "enabled": true, "host": "smtp.example.net", "port": 587, "username": "u" });
        let no_secret = json!({ "relay": { "policy": relay } });
        assert!(parse_sections(&no_secret).is_err());
        let ok = json!({ "relay": { "policy": relay, "secret": { "password": "p1", "version": "v" }, "extra": 1 } });
        let parsed = parse_sections(&ok).unwrap();
        assert_eq!(parsed["relay"]["secret"]["password"], "p1");
        assert!(parsed["relay"].get("extra").is_none());
        assert_eq!(parsed["spam"], Value::Null);
        assert!(parse_sections(&json!({ "unknown": {} })).is_err());
        assert!(parse_sections(&json!({ "spam": "x" })).is_err());
        assert!(parse_sections(&json!({ "spam": {} })).is_err());
    }

    #[test]
    fn host_observation_fills_the_view() {
        let base = json!({ "section": "spam", "state": "unavailable", "host": "not-connected" });
        let observed = json!({ "observedAt": "2026-01-01T00:00:00Z", "sections": { "spam": "applied" }, "engine": { "engine": "rspamd" } });
        let v = with_host(base.clone(), Ok(observed));
        assert_eq!(
            (v["host"].as_str(), v["state"].as_str()),
            (Some("connected"), Some("applied"))
        );
        assert_eq!(v["engine"]["engine"], "rspamd");
        assert_eq!(with_host(base, Err(()))["host"], "unverified");
    }
}
