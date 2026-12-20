//! The portable server settings: what one server can take from another. Nothing here names an
//! address, a certificate or a credential of one server.
//!
//! A file section is the raw saved file; `null` is a file on its defaults. A joined section is a
//! view over saved state: it always has a value, and taking it joins what this server holds.

use std::collections::BTreeSet;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Map, Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_os::mail_policy as policy;
use xpanel_state::types::{
    BackupSchedule, BrandingAssetKind, FeatureListPatch, NewFeatureList, NewPlan,
    PanelBrandingFields, PlanPatch, ServerSettings,
};
use xpanel_state::{MutationOptions, StateStore};

use crate::panel_branding as branding;

pub struct Section {
    pub id: &'static str,
    pub valid: fn(&Value) -> bool,
    source: Source,
}

enum Source {
    File {
        path: &'static str,
        mode: u32,
    },
    Joined {
        read: fn(&StateStore) -> Result<Value>,
        /// What this server holds (first) once the other server's value is taken.
        join: fn(&Value, &Value) -> Value,
        /// Makes the saved state exactly the value.
        write: fn(&StateStore, &Value) -> Result<()>,
        /// The host renders it, so a change is applied before it counts.
        host: bool,
    },
}

fn bad(message: &str) -> XpanelError {
    XpanelError::new(ErrorCode::Validation, message)
}

/// Feature lists come before the plans that name them.
pub const SECTIONS: [Section; 11] = [
    Section {
        id: "tweak-settings",
        valid: crate::tweak_settings::is_valid_file,
        source: Source::File {
            path: crate::tweak_settings::FILE,
            mode: 0o640,
        },
    },
    Section {
        id: "update-preferences",
        valid: |v| {
            crate::config_cluster::update_preferences(v).is_ok()
                && v.as_object().is_some_and(|o| o.len() == 3)
        },
        source: Source::File {
            path: xpanel_state::update_policy::PREFERENCES_FILE,
            mode: 0o600,
        },
    },
    Section {
        id: "maintenance-schedule",
        valid: crate::server_network::is_valid_maintenance_file,
        source: Source::File {
            path: crate::server_network::MAINTENANCE,
            mode: 0o600,
        },
    },
    Section {
        id: "sign-in-policy",
        valid: valid_sign_in_policy,
        source: Source::File {
            path: "panel/sign-in-policy.json",
            mode: 0o600,
        },
    },
    Section {
        id: "feature-lists",
        valid: |v| named_rows(v).is_some(),
        source: Source::Joined {
            read: read_feature_lists,
            join: join_by_name,
            write: write_feature_lists,
            host: false,
        },
    },
    Section {
        id: "plans",
        valid: |v| {
            named_rows(v).is_some_and(|rows| {
                rows.iter()
                    .all(|r| r["featureList"].is_string() && new_plan(r, "list").is_ok())
            })
        },
        source: Source::Joined {
            read: read_plans,
            join: join_by_name,
            write: write_plans,
            host: true,
        },
    },
    Section {
        id: "php-defaults",
        valid: |v| has_keys(v, &PHP_KEYS),
        source: Source::Joined {
            read: |s| read_server(s, &PHP_KEYS),
            join: |_, there| there.clone(),
            write: write_server,
            host: true,
        },
    },
    Section {
        id: "web-defaults",
        valid: |v| has_keys(v, &WEB_KEYS),
        source: Source::Joined {
            read: |s| read_server(s, &WEB_KEYS),
            join: |_, there| there.clone(),
            write: write_server,
            host: true,
        },
    },
    Section {
        id: "mail-policy",
        valid: |v| {
            has_keys(v, &MAIL_SECTIONS)
                && MAIL_SECTIONS.iter().all(|s| {
                    policy::parse(s, &v[*s]).is_ok_and(|p| p == portable_mail(s, p.clone()))
                })
        },
        source: Source::Joined {
            read: read_mail,
            join: |_, there| there.clone(),
            write: write_mail,
            host: true,
        },
    },
    Section {
        id: "backup-schedule",
        valid: |v| {
            let Some(mut whole) = v.as_object().cloned() else {
                return false;
            };
            let portable = LOCAL_BACKUP_KEYS.iter().all(|k| !whole.contains_key(*k));
            whole.insert("selectedAccountIds".to_owned(), json!([]));
            whole.insert("destinationIds".to_owned(), json!([]));
            whole.insert("updatedAt".to_owned(), json!(""));
            portable && serde_json::from_value::<BackupSchedule>(Value::Object(whole)).is_ok()
        },
        source: Source::Joined {
            read: read_backup_schedule,
            join: |_, there| there.clone(),
            write: write_backup_schedule,
            host: false,
        },
    },
    Section {
        id: "branding",
        valid: |v| {
            serde_json::from_value::<PanelBrandingFields>(v["fields"].clone())
                .is_ok_and(|f| xpanel_state::validate::validate_panel_branding_fields(&f).is_ok())
                && IMAGES
                    .iter()
                    .all(|(_, k)| v[*k].is_null() || v[*k]["data"].is_string())
        },
        source: Source::Joined {
            read: read_branding,
            join: |_, there| there.clone(),
            write: write_branding,
            host: false,
        },
    },
];

pub fn section(id: &str) -> Option<&'static Section> {
    SECTIONS.iter().find(|s| s.id == id)
}

impl Section {
    pub fn host(&self) -> bool {
        matches!(self.source, Source::Joined { host: true, .. })
    }

    pub fn read(&self, store: &StateStore) -> Result<Option<Value>> {
        match &self.source {
            Source::File { path, .. } => store.server_settings().read_value_if_exists(path),
            Source::Joined { read, .. } => read(store).map(Some),
        }
    }

    /// What is saved here after taking `there`.
    pub fn taken(&self, here: Option<&Value>, there: Option<&Value>) -> Option<Value> {
        match (&self.source, here, there) {
            (Source::File { .. }, _, there) => there.cloned(),
            (Source::Joined { join, .. }, Some(here), Some(there)) => Some(join(here, there)),
            (Source::Joined { .. }, here, _) => here.cloned(),
        }
    }

    /// Saves `next`, or removes the file so its defaults hold again.
    pub fn write(&self, store: &StateStore, next: Option<&Value>) -> Result<()> {
        match (&self.source, next) {
            (Source::File { path, mode }, Some(v)) => {
                store.server_settings().write_json_with_mode(path, v, *mode)
            }
            (Source::File { path, .. }, None) => store.server_settings().remove(path),
            (Source::Joined { write, .. }, Some(v)) => write(store, v),
            (Source::Joined { .. }, None) => Ok(()),
        }
    }
}

fn valid_sign_in_policy(v: &Value) -> bool {
    serde_json::from_value::<xpanel_state::types::SignInPolicyRecord>(v.clone()).is_ok_and(|r| {
        r.version == 1
            && xpanel_state::atomic::parse_iso_utc(&r.updated_at, "updatedAt").is_ok()
            && xpanel_state::validate::validate_sign_in_policy(&xpanel_state::types::SignInPolicy {
                lockout: r.lockout,
                password_strength: r.password_strength,
                session: r.session,
            })
            .is_ok()
    })
}

fn has_keys(v: &Value, keys: &[&str]) -> bool {
    v.as_object()
        .is_some_and(|o| o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k)))
}

// ---- Root's feature lists and plans, matched by name --------------------------------------------

const MAX_ROWS: usize = 500;

fn name_of(row: &Value) -> String {
    row["name"].as_str().unwrap_or_default().to_lowercase()
}

/// Rows with distinct names.
fn named_rows(v: &Value) -> Option<&Vec<Value>> {
    let rows = v.as_array().filter(|r| r.len() <= MAX_ROWS)?;
    let names: BTreeSet<String> = rows.iter().map(name_of).collect();
    (names.len() == rows.len() && !names.contains("")).then_some(rows)
}

/// The other server's rows replace this server's of the same name; the rest stay.
fn join_by_name(here: &Value, there: &Value) -> Value {
    let rows = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let mut out = rows(here);
    for mut row in rows(there) {
        match out.iter_mut().find(|r| name_of(r) == name_of(&row)) {
            Some(r) => {
                // The name keeps this server's letter case, which plans and accounts show.
                row["name"] = r["name"].clone();
                *r = row;
            }
            None => out.push(row),
        }
    }
    sorted(out)
}

fn sorted(mut rows: Vec<Value>) -> Value {
    rows.sort_by_key(name_of);
    Value::Array(rows)
}

fn read_feature_lists(store: &StateStore) -> Result<Value> {
    Ok(sorted(
        store
            .list_feature_lists(Some(None))?
            .iter()
            .map(|f| json!({ "name": f.name, "disabled": f.disabled }))
            .collect(),
    ))
}

fn write_feature_lists(store: &StateStore, v: &Value) -> Result<()> {
    let opts = MutationOptions::default();
    let rows = named_rows(v).ok_or_else(|| bad("the feature lists are not valid"))?;
    let here = store.list_feature_lists(Some(None))?;
    for row in rows {
        let disabled: Vec<String> = serde_json::from_value(row["disabled"].clone())
            .map_err(|_| bad("a feature list is not valid"))?;
        match here.iter().find(|f| f.name.to_lowercase() == name_of(row)) {
            Some(f) if f.disabled == disabled => {}
            Some(f) => {
                let patch = FeatureListPatch {
                    name: None,
                    disabled: Some(disabled),
                };
                store.update_feature_list(&f.id, &patch, &opts)?;
            }
            None => {
                let new = NewFeatureList {
                    name: row["name"].as_str().unwrap_or_default().to_owned(),
                    owner_id: None,
                    disabled,
                };
                store.create_feature_list(&new, &opts)?;
            }
        }
    }
    for f in here {
        if !rows.iter().any(|r| name_of(r) == f.name.to_lowercase()) {
            store.delete_feature_list(&f.id, &opts)?;
        }
    }
    Ok(())
}

fn read_plans(store: &StateStore) -> Result<Value> {
    let lists = store.list_feature_lists(None)?;
    let rows = store
        .list_plans(Some(None))?
        .iter()
        .map(|p| {
            let mut row = serde_json::to_value(p).unwrap_or_default();
            if let Some(o) = row.as_object_mut() {
                for k in ["id", "ownerId", "featureListId", "updatedAt", "updatedBy"] {
                    o.remove(k);
                }
            }
            row["featureList"] = json!(
                lists
                    .iter()
                    .find(|f| f.id == p.feature_list_id)
                    .map(|f| &f.name)
            );
            row
        })
        .collect();
    Ok(sorted(rows))
}

fn new_plan(row: &Value, feature_list_id: &str) -> Result<NewPlan> {
    let mut plan = row.clone();
    if let Some(o) = plan.as_object_mut() {
        o.remove("featureList");
        o.insert("featureListId".to_owned(), json!(feature_list_id));
        o.insert("ownerId".to_owned(), Value::Null);
    }
    serde_json::from_value(plan).map_err(|_| bad("a plan is not valid"))
}

fn write_plans(store: &StateStore, v: &Value) -> Result<()> {
    let opts = MutationOptions::default();
    let rows = named_rows(v).ok_or_else(|| bad("the plans are not valid"))?;
    let before = read_plans(store)?;
    let here = store.list_plans(Some(None))?;
    let lists = store.list_feature_lists(Some(None))?;
    for row in rows {
        let saved = before
            .as_array()
            .into_iter()
            .flatten()
            .find(|r| name_of(r) == name_of(row));
        if saved == Some(row) {
            continue;
        }
        let wanted = row["featureList"].as_str().unwrap_or_default();
        let list = lists
            .iter()
            .find(|f| f.name.eq_ignore_ascii_case(wanted))
            .ok_or_else(|| {
                XpanelError::new(
                    ErrorCode::PreconditionFailed,
                    format!("a plan uses the feature list \"{wanted}\", which is not here; take the feature lists too"),
                )
            })?;
        let plan = new_plan(row, &list.id)?;
        match here.iter().find(|p| p.name.to_lowercase() == name_of(row)) {
            Some(p) => {
                let patch: PlanPatch = serde_json::to_value(&plan)
                    .and_then(serde_json::from_value)
                    .map_err(|_| bad("a plan is not valid"))?;
                store.update_plan(&p.id, &patch, &opts)?;
            }
            None => {
                store.create_plan(&plan, &opts)?;
            }
        }
    }
    for p in here {
        if !rows.iter().any(|r| name_of(r) == p.name.to_lowercase()) {
            store.delete_plan(&p.id, &opts)?;
        }
    }
    Ok(())
}

// ---- Parts of the server settings ---------------------------------------------------------------

const PHP_KEYS: [&str; 3] = ["defaultPhpVersion", "phpIni", "phpPoolDefaults"];
const WEB_KEYS: [&str; 2] = ["web", "defaultTtl"];

fn read_server(store: &StateStore, keys: &[&str]) -> Result<Value> {
    let saved = match store.get_server_settings()? {
        Some(s) => serde_json::to_value(&s.settings).unwrap_or_default(),
        None => Value::Null,
    };
    Ok(Value::Object(
        keys.iter()
            .map(|k| ((*k).to_owned(), saved[*k].clone()))
            .collect(),
    ))
}

fn write_server(store: &StateStore, v: &Value) -> Result<()> {
    let saved = store.get_server_settings()?.ok_or_else(|| {
        XpanelError::new(
            ErrorCode::PreconditionFailed,
            "server settings have not been set up",
        )
    })?;
    let mut next = serde_json::to_value(&saved.settings).unwrap_or_default();
    for (k, value) in v.as_object().into_iter().flatten() {
        next[k] = value.clone();
    }
    let next: ServerSettings =
        serde_json::from_value(next).map_err(|_| bad("a server setting is not valid here"))?;
    if next != saved.settings {
        store.save_server_settings(&next, None, &MutationOptions::default())?;
    }
    Ok(())
}

// ---- Mail ---------------------------------------------------------------------------------------

/// The relay holds a password; routing, greylisting and sender limits name hosted domains.
const MAIL_SECTIONS: [&str; 7] = [
    "spam",
    "bcc",
    "marketing",
    "server",
    "spamd",
    "country",
    "advanced",
];

/// A mail section without the certificates of one server.
fn portable_mail(section: &str, mut p: Value) -> Value {
    if section == "server" {
        p["certificates"] = policy::defaults("server")["certificates"].clone();
    }
    p
}

fn read_mail(store: &StateStore) -> Result<Value> {
    let mut out = Map::new();
    for s in MAIL_SECTIONS {
        let p = crate::mail_policy::stored(store, s)?
            .map_or_else(|| policy::defaults(s), |v| v["policy"].clone());
        // A saved score is normalised; reading defaults the same way keeps equal policies equal.
        let p = policy::parse(s, &p).unwrap_or(p);
        out.insert(s.to_owned(), portable_mail(s, p));
    }
    Ok(Value::Object(out))
}

fn write_mail(store: &StateStore, v: &Value) -> Result<()> {
    let before = read_mail(store)?;
    for s in MAIL_SECTIONS {
        if v[s] == before[s] {
            continue;
        }
        let mut p = v[s].clone();
        if s == "server"
            && let Some(saved) = crate::mail_policy::stored(store, s)?
        {
            p["certificates"] = saved["policy"]["certificates"].clone();
        }
        crate::mail_policy::save(store, s, &p)?;
    }
    Ok(())
}

// ---- Backup schedule ----------------------------------------------------------------------------

/// Destinations hold credentials and accounts have their own ids on each server.
const LOCAL_BACKUP_KEYS: [&str; 3] = ["selectedAccountIds", "destinationIds", "updatedAt"];

fn read_backup_schedule(store: &StateStore) -> Result<Value> {
    let mut v =
        serde_json::to_value(store.server_settings().get_backup_schedule()?).unwrap_or_default();
    if let Some(o) = v.as_object_mut() {
        for k in LOCAL_BACKUP_KEYS {
            o.remove(k);
        }
    }
    Ok(v)
}

fn write_backup_schedule(store: &StateStore, v: &Value) -> Result<()> {
    let body = crate::workspace_views::backup_schedule_body(store, v)?;
    crate::workspace_views::save_backup_schedule(store, &body).map(|_| ())
}

// ---- Branding -----------------------------------------------------------------------------------

const IMAGES: [(BrandingAssetKind, &str); 2] = [
    (BrandingAssetKind::Logo, "logo"),
    (BrandingAssetKind::Favicon, "favicon"),
];

fn read_branding(store: &StateStore) -> Result<Value> {
    let saved = store.get_panel_branding()?.branding.unwrap_or_default();
    let fields: PanelBrandingFields =
        serde_json::from_value(serde_json::to_value(&saved).unwrap_or_default())
            .map_err(|_| bad("the saved branding is not valid"))?;
    let mut out = json!({ "fields": fields, "logo": null, "favicon": null });
    for (kind, key) in IMAGES {
        let asset = match kind {
            BrandingAssetKind::Logo => &saved.logo,
            BrandingAssetKind::Favicon => &saved.favicon,
        };
        if let Some(a) = asset
            && let Some(bytes) =
                store.read_branding_asset(kind, &a.sha256, branding::extension(&a.content_type))?
        {
            out[key] = json!({ "contentType": a.content_type, "data": STANDARD.encode(bytes) });
        }
    }
    Ok(out)
}

fn write_branding(store: &StateStore, v: &Value) -> Result<()> {
    let fields: PanelBrandingFields = serde_json::from_value(v["fields"].clone())
        .map_err(|_| bad("the branding is not valid"))?;
    let before = read_branding(store)?;
    let saved = store.get_panel_branding()?.branding.unwrap_or_default();
    let mut images = [saved.logo, saved.favicon];
    for ((kind, key), slot) in IMAGES.into_iter().zip(&mut images) {
        if v[key] == before[key] {
            continue;
        }
        // Images are kept under their digest, so the replaced one stays for a rollback.
        *slot = match v[key]["data"].as_str() {
            None => None,
            Some(data) => {
                let bytes = STANDARD
                    .decode(data)
                    .map_err(|_| bad("a branding image is not valid"))?;
                let declared = v[key]["contentType"].as_str().unwrap_or_default();
                Some(branding::save_image(store, kind, &bytes, declared)?)
            }
        };
    }
    let [logo, favicon] = images;
    store.save_panel_branding(&fields, logo, favicon)?;
    Ok(())
}
