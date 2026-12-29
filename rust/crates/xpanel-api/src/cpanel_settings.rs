//! A cPanel server's own settings mapped onto this server, reviewed before anything changes.
//! The agent reads the source's files over the pinned SSH connection
//! (`cpanel_fetch::server_settings`); each setting that has an equivalent here becomes one item
//! with this server's value beside the source's. Root takes chosen items, and only while neither
//! side changed since the review. A setting without an equivalent here is listed as not mapped
//! with its reason and never becomes a guessed value.
//!
//! Packages become plans through `cpanel_imports::import_packages`; a plan made there uses the
//! feature list of the package's name once it is taken here.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use xpanel_core::catalog::ACCOUNT_FEATURES;
use xpanel_core::{ErrorCode, Result, XpanelError, msgid};
use xpanel_os::db::{TWEAK_DEFAULT_COLLATION, TWEAK_DEFAULT_MODE};
use xpanel_state::{FeatureListPatch, MutationOptions, NewFeatureList, ServerSettings, StateStore};

/// The basic setup keys that name the source server itself; this server keeps its own.
const OWN_SERVER_KEYS: &[&str] = &["ADDR", "ADDR6", "ETHDEV", "HOST", "NSTTL"];

/// Tweak Settings with an equivalent here: the tweak key and the cPanel keys it is read from.
const TWEAKS: &[(&str, &[&str])] = &[
    (
        "sql.autotuneLimits",
        &[
            "mycnf_auto_adjust_maxallowedpacket",
            "mycnf_auto_adjust_openfiles_limit",
        ],
    ),
    (
        "sql.innodbBufferPoolByRam",
        &["mycnf_auto_adjust_innodb_buffer_pool"],
    ),
];

/// Tweak Settings whose nearest setting here does something else, with what that is.
const NEAR_TWEAKS: &[(&str, &str)] = &[
    (
        "api_shell",
        msgid("here the API explorer setting covers root as well as account owners"),
    ),
    (
        "maxemailsperhour",
        msgid(
            "here the hourly limit only flags domains in the sent-mail report; it does not hold mail back",
        ),
    ),
];

/// The defaults of the source's database server that are Tweak Settings here.
const DATABASE_TWEAKS: &[(&str, &str)] = &[
    (TWEAK_DEFAULT_COLLATION, "collation_server"),
    (TWEAK_DEFAULT_MODE, "sql_mode"),
];

const NO_EQUIVALENT: &str = msgid("this server has no equivalent");
const MAX_CHOSEN: usize = 500;

fn bad(code: ErrorCode, message: &str) -> XpanelError {
    XpanelError::new(code, message)
}

fn item(
    id: &str,
    group: &str,
    source: &[&str],
    source_value: Value,
    here: Value,
    value: Value,
) -> Value {
    let state = if here == value { "same" } else { "change" };
    json!({
        "id": id,
        "group": group,
        "source": source,
        "sourceValue": source_value,
        "here": here,
        "value": value,
        "state": state,
        "reason": Value::Null,
    })
}

fn blocked(mut row: Value, reason: &str) -> Value {
    row["state"] = json!("blocked");
    row["reason"] = json!(reason);
    row
}

fn not_mapped(id: &str, group: &str, source_value: Value, reason: &str) -> Value {
    json!({
        "id": id,
        "group": group,
        "source": [id.split_once(':').map_or(id, |(_, k)| k)],
        "sourceValue": source_value,
        "here": Value::Null,
        "value": Value::Null,
        "state": "not-mapped",
        "reason": reason,
    })
}

fn text<'a>(map: &'a Value, key: &str) -> Option<&'a str> {
    map[key].as_str().map(str::trim).filter(|v| !v.is_empty())
}

/// `ea-php81` as `8.1`; another naming is not a version this server can run.
fn php_version(package: &str) -> Option<String> {
    let digits = package.strip_prefix("ea-php")?;
    let (major, minor) = digits.split_at_checked(1)?;
    (major.bytes().all(|b| b.is_ascii_digit())
        && (1..=2).contains(&minor.len())
        && minor.bytes().all(|b| b.is_ascii_digit()))
    .then(|| format!("{major}.{minor}"))
}

/// The source's `php.ini` of each PHP version over the one here: a site written for short tags or
/// a longer time limit had them from the server, not from its account. A value this server does
/// not take is left out.
fn php_ini_items(here: &Value, source: &Value) -> Vec<Value> {
    let taken = |directives: &Value| -> BTreeMap<String, String> {
        directives
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
            .filter_map(|(k, v)| {
                xpanel_os::validate::sanitize_php_ini(&BTreeMap::from([(k, v)]), None).ok()
            })
            .flatten()
            .collect()
    };
    source
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(version, directives)| {
            let from_source = taken(directives);
            let mut next: BTreeMap<String, String> =
                serde_json::from_value(here[version].clone()).unwrap_or_default();
            next.extend(from_source);
            (!next.is_empty()).then(|| {
                item(
                    &format!("{PHP_INI_ITEM}{version}"),
                    "php",
                    &[&format!("PHP {version} php.ini")],
                    directives.clone(),
                    here[version].clone(),
                    json!(next),
                )
            })
        })
        .collect()
}

const PHP_INI_ITEM: &str = "phpIni:";

/// Puts a taken item where the server settings keep it.
fn place(settings: &mut Value, row: &Value) {
    let id = row["id"].as_str().unwrap_or_default();
    match id.strip_prefix(PHP_INI_ITEM) {
        Some(version) => {
            if !settings["phpIni"].is_object() {
                settings["phpIni"] = json!({});
            }
            settings["phpIni"][version] = row["value"].clone();
        }
        None => settings[id] = row["value"].clone(),
    }
}

/// The basic setup and the PHP version, checked against this server's own validators.
fn server_items(
    settings: Option<&ServerSettings>,
    basic: &Value,
    php: Option<&str>,
    php_ini: &Value,
    observed: &Value,
) -> Vec<Value> {
    let mut rows = Vec::new();
    let here = settings.map(|s| serde_json::to_value(s).unwrap_or_default());
    let field = |key: &str| here.as_ref().map_or(Value::Null, |h| h[key].clone());
    let ns_keys = ["NS", "NS2", "NS3", "NS4"];
    let nameservers: Vec<String> = ns_keys
        .iter()
        .filter_map(|k| text(basic, k))
        .map(|v| v.trim_end_matches('.').to_ascii_lowercase())
        .collect();
    if !nameservers.is_empty() {
        rows.push(item(
            "nameservers",
            "server",
            &ns_keys,
            json!(nameservers),
            field("nameservers"),
            json!(nameservers),
        ));
    }
    if let Some(email) = text(basic, "CONTACTEMAIL") {
        rows.push(item(
            "adminEmail",
            "server",
            &["CONTACTEMAIL"],
            json!(email),
            field("adminEmail"),
            json!(email.to_ascii_lowercase()),
        ));
    }
    if let Some(ttl) = text(basic, "TTL") {
        let row = item(
            "defaultTtl",
            "server",
            &["TTL"],
            json!(ttl),
            field("defaultTtl"),
            ttl.parse::<u64>()
                .ok()
                .filter(|t| (1..=2_147_483_647).contains(t))
                .map_or(Value::Null, |t| json!(t)),
        );
        rows.push(if row["value"].is_null() {
            blocked(row, msgid("the source's value is not valid here"))
        } else {
            row
        });
    }
    if let Some(package) = php {
        let version = php_version(package);
        let here = settings.map(|s| json!(crate::server_php::default_version(Some(s))));
        let row = item(
            "defaultPhpVersion",
            "php",
            &["php_get_system_default_version"],
            json!(package),
            here.unwrap_or(Value::Null),
            version.as_deref().map_or(Value::Null, |v| json!(v)),
        );
        rows.push(match version {
            None => blocked(row, msgid("the source's value is not valid here")),
            Some(_) if observed["state"] != "read" => {
                blocked(row, msgid("this server's PHP versions could not be read"))
            }
            Some(v) if v == xpanel_os::validate::PHP_FROM_SOURCE => blocked(
                row,
                msgid("the makers of that PHP version ended all fixes for it, so it cannot be a server's default; the default here stays"),
            ),
            Some(v) if row["state"] == "change" && !crate::server_php::fpm_installed(observed, &v) => {
                blocked(
                    row,
                    if crate::server_php::installable(observed, &v) {
                        msgid("this server has no PHP-FPM for that version; install it under Software, PHP first")
                    } else {
                        msgid("that PHP version is not built for this system; the default here stays")
                    },
                )
            }
            Some(_) => row,
        });
    }
    rows.extend(php_ini_items(&field("phpIni"), php_ini));
    let Some(current) = settings else {
        return rows
            .into_iter()
            .map(|r| blocked(r, msgid("this server's basic setup is not done yet")))
            .collect();
    };
    // A value the validators here refuse is shown, never taken.
    rows.into_iter()
        .map(|r| {
            if r["state"] != "change" {
                return r;
            }
            let mut next = serde_json::to_value(current).unwrap_or_default();
            place(&mut next, &r);
            let valid = serde_json::from_value::<ServerSettings>(next)
                .ok()
                .is_some_and(|s| {
                    xpanel_state::validate::validate_server_settings(&s, false).is_ok()
                });
            if valid {
                r
            } else {
                blocked(r, msgid("the source's value is not valid here"))
            }
        })
        .collect()
}

/// Every basic setup key without an item above, as not mapped.
fn unmapped_basic(basic: &Value) -> Vec<Value> {
    let mapped = ["NS", "NS2", "NS3", "NS4", "CONTACTEMAIL", "TTL"];
    basic
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(k, _)| !mapped.contains(&k.as_str()))
        .map(|(k, v)| {
            let reason = if OWN_SERVER_KEYS.contains(&k.as_str()) {
                msgid("it names the source server itself; this server keeps its own")
            } else {
                NO_EQUIVALENT
            };
            not_mapped(&format!("basic:{k}"), "server", v.clone(), reason)
        })
        .collect()
}

fn tweak_items(store: &StateStore, tweak: &Value) -> Result<Vec<Value>> {
    let here = crate::tweak_settings::view(store)?;
    let mut rows = Vec::new();
    for (key, sources) in TWEAKS {
        let present: Vec<(&str, &str)> = sources
            .iter()
            .filter_map(|s| text(tweak, s).map(|v| (*s, v)))
            .collect();
        if present.is_empty() {
            continue;
        }
        let source_value: Map<String, Value> = present
            .iter()
            .map(|(k, v)| ((*k).to_owned(), json!(v)))
            .collect();
        let on: BTreeSet<Option<bool>> = present
            .iter()
            .map(|(_, v)| match *v {
                "1" => Some(true),
                "0" => Some(false),
                _ => None,
            })
            .collect();
        let row = item(
            key,
            "tweak",
            sources,
            Value::Object(source_value),
            here["values"][key].clone(),
            match on.iter().next() {
                Some(Some(b)) if on.len() == 1 => json!(b),
                _ => Value::Null,
            },
        );
        rows.push(match (on.len(), on.contains(&None)) {
            (_, true) => blocked(row, msgid("the source's value is not valid here")),
            (1, false) => row,
            _ => blocked(
                row,
                msgid("the cPanel settings differ; this server sets both values together"),
            ),
        });
    }
    let mapped: BTreeSet<&str> = TWEAKS.iter().flat_map(|(_, s)| s.iter().copied()).collect();
    for (k, v) in tweak.as_object().into_iter().flatten() {
        if mapped.contains(k.as_str()) {
            continue;
        }
        let reason = NEAR_TWEAKS
            .iter()
            .find(|(near, _)| *near == k)
            .map_or(NO_EQUIVALENT, |(_, r)| r);
        rows.push(not_mapped(
            &format!("tweak:{k}"),
            "tweak",
            v.clone(),
            reason,
        ));
    }
    Ok(rows)
}

/// The default collation and SQL mode of the source's database server, for its sites that name
/// none. They are the whole server's, so they are taken only while no site here has a database.
fn database_items(store: &StateStore, defaults: &Value) -> Result<Vec<Value>> {
    let saved = crate::tweak_settings::view(store)?;
    // An empty mode is a mode, which the setting writes as 0; its own empty text is "not set".
    let mode = |v: &str| if v.is_empty() { "0" } else { v }.to_owned();
    let mut rows = Vec::new();
    for (key, name) in DATABASE_TWEAKS {
        let read = &defaults[name];
        let (Some(there), Some(ours)) = (read["there"].as_str(), read["here"].as_str()) else {
            continue;
        };
        let here = text(&saved["values"], key).unwrap_or(ours);
        let value = json!(mode(there));
        let row = item(
            key,
            "tweak",
            &[name],
            json!(there),
            json!(mode(here)),
            value.clone(),
        );
        rows.push(if row["state"] != "change" {
            row
        } else if read["known"] != true || !crate::tweak_settings::is_valid_file(&json!({ (*key): value })) {
            blocked(row, msgid("the database server here does not know it and keeps its own"))
        } else if !store.list_databases(None)?.is_empty() {
            blocked(
                row,
                msgid("this server has databases already, whose sites rely on its own default; change it under System tweak settings"),
            )
        } else {
            row
        });
    }
    Ok(rows)
}

/// The tools a cPanel list turns off: each tool every one of whose features the list turns off.
fn tools_off(disabled: &BTreeSet<&str>) -> BTreeSet<&'static str> {
    ACCOUNT_FEATURES
        .iter()
        .filter(|f| {
            !f.cpanel.is_empty() && f.cpanel.iter().all(|id| disabled.contains(id.as_str()))
        })
        .map(|f| f.key.as_str())
        .collect()
}

fn feature_list_items(store: &StateStore, lists: &Value) -> Result<Vec<Value>> {
    let here = store.list_feature_lists(Some(None))?;
    let all_mapped: BTreeSet<&str> = ACCOUNT_FEATURES
        .iter()
        .filter(|f| !f.cpanel.is_empty())
        .map(|f| f.key.as_str())
        .collect();
    let known: BTreeSet<&str> = ACCOUNT_FEATURES
        .iter()
        .flat_map(|f| f.cpanel.iter().map(String::as_str))
        .collect();
    let mut rows = Vec::new();
    for list in lists.as_array().into_iter().flatten() {
        let Some(name) = list["name"].as_str() else {
            continue;
        };
        let disabled: BTreeSet<&str> = list["disabled"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let id = format!("featureList:{name}");
        if name == "disabled" {
            rows.push(not_mapped(
                &id,
                "feature-list",
                json!(disabled),
                msgid("cPanel turns these features off for every account; here each plan's feature list does that"),
            ));
            continue;
        }
        let existing = here.iter().find(|f| f.name.eq_ignore_ascii_case(name));
        let kept = existing.map_or_else(BTreeSet::new, |f| {
            f.disabled
                .iter()
                .map(String::as_str)
                .filter(|t| !all_mapped.contains(t))
                .collect::<BTreeSet<_>>()
        });
        let next: BTreeSet<&str> = kept.into_iter().chain(tools_off(&disabled)).collect();
        let mut row = item(
            &id,
            "feature-list",
            &[name],
            json!(disabled),
            existing.map_or(Value::Null, |f| {
                json!(f.disabled.iter().collect::<BTreeSet<_>>())
            }),
            json!(next),
        );
        row["notMapped"] = json!(
            disabled
                .iter()
                .filter(|f| !known.contains(*f))
                .collect::<Vec<_>>()
        );
        rows.push(
            if xpanel_state::validate::assert_name(name, "name").is_err() {
                blocked(row, msgid("the list's name is not valid here"))
            } else {
                row
            },
        );
    }
    Ok(rows)
}

/// The review: every setting read from the source, mapped or not, and a digest of it all that
/// the apply must present.
pub(crate) fn review(store: &StateStore, source: &Value, observed: &Value) -> Result<Value> {
    let settings = store.get_server_settings()?.map(|s| s.settings);
    let mut items = server_items(
        settings.as_ref(),
        &source["basicSetup"],
        source["phpDefault"].as_str(),
        &source["phpIni"],
        observed,
    );
    items.extend(feature_list_items(store, &source["featureLists"])?);
    items.extend(tweak_items(store, &source["tweakSettings"])?);
    items.extend(database_items(store, &source["databaseDefaults"])?);
    items.extend(unmapped_basic(&source["basicSetup"]));
    let digest = crate::session::sha256_hex(&serde_json::to_string(&items).unwrap_or_default());
    Ok(json!({ "digest": digest, "items": items }))
}

/// Takes the chosen items of a review whose digest is unchanged: feature lists first, then Tweak
/// Settings, then the server settings in one save.
pub(crate) fn apply(store: &StateStore, params: &Value, opts: &MutationOptions) -> Result<Value> {
    let chosen: Vec<String> = serde_json::from_value(params["items"].clone())
        .ok()
        .filter(|c: &Vec<String>| (1..=MAX_CHOSEN).contains(&c.len()))
        .filter(|c| c.iter().collect::<BTreeSet<_>>().len() == c.len())
        .ok_or_else(|| {
            bad(
                ErrorCode::Validation,
                "items must list 1 to 500 distinct setting ids",
            )
        })?;
    let current = review(store, &params["settings"], &params["_observedPhp"])?;
    if params["digest"] != current["digest"] {
        return Err(bad(
            ErrorCode::Conflict,
            "the source or this server changed since the review; read the settings again",
        ));
    }
    let rows = current["items"].as_array().cloned().unwrap_or_default();
    let picked: Vec<&Value> = chosen
        .iter()
        .map(|id| {
            rows.iter()
                .find(|r| r["id"] == json!(id) && r["state"] == "change")
                .ok_or_else(|| {
                    bad(
                        ErrorCode::PreconditionFailed,
                        "only a setting that maps here and changes something can be taken",
                    )
                })
        })
        .collect::<Result<_>>()?;
    for row in picked.iter().filter(|r| r["group"] == "feature-list") {
        let name = row["source"][0].as_str().unwrap_or_default();
        let disabled: Vec<String> =
            serde_json::from_value(row["value"].clone()).unwrap_or_default();
        match store
            .list_feature_lists(Some(None))?
            .into_iter()
            .find(|f| f.name.eq_ignore_ascii_case(name))
        {
            Some(f) => {
                store.update_feature_list(
                    &f.id,
                    &FeatureListPatch {
                        name: None,
                        disabled: Some(disabled),
                    },
                    opts,
                )?;
            }
            None => {
                store.create_feature_list(
                    &NewFeatureList {
                        name: name.to_owned(),
                        owner_id: None,
                        disabled,
                    },
                    opts,
                )?;
            }
        }
    }
    let tweaks: Vec<&&Value> = picked.iter().filter(|r| r["group"] == "tweak").collect();
    if !tweaks.is_empty() {
        let view = crate::tweak_settings::view(store)?;
        let mut values = view["values"].clone();
        for row in tweaks {
            values[row["id"].as_str().unwrap_or_default()] = row["value"].clone();
        }
        crate::tweak_settings::put(
            store,
            &json!({ "values": values, "expectedRevision": view["revision"] }),
        )?;
    }
    let server: Vec<&&Value> = picked
        .iter()
        .filter(|r| r["group"] == "server" || r["group"] == "php")
        .collect();
    if !server.is_empty() {
        let saved = store.get_server_settings()?.ok_or_else(|| {
            bad(
                ErrorCode::PreconditionFailed,
                "server settings have not been set up",
            )
        })?;
        let mut next = serde_json::to_value(&saved.settings).unwrap_or_default();
        for row in server {
            place(&mut next, row);
        }
        let next: ServerSettings = serde_json::from_value(next).map_err(|_| {
            bad(
                ErrorCode::Validation,
                "the source's value is not valid here",
            )
        })?;
        store.save_server_settings(&next, None, opts)?;
    }
    Ok(json!({ "applied": chosen, "stateChanged": true }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpanel_keys_map_to_enforced_capabilities_only() {
        let off = tools_off(&BTreeSet::from([
            "mysql",
            "popaccts",
            "ssh",
            "zoneedit",
            "filemanager",
        ]));
        assert_eq!(
            off,
            BTreeSet::from([
                "mysql-databases",
                "email-accounts",
                "ssh-access",
                "terminal",
                "zone-editor",
                "dns-zone-manager",
                "file-manager",
            ])
        );
    }

    #[test]
    fn a_tool_is_off_only_when_every_feature_it_comes_from_is_off() {
        let off = tools_off(&BTreeSet::from(["spamassassin", "filemanager"]));
        assert_eq!(off, BTreeSet::from(["file-manager"]));
        assert!(!off.contains("spam-filters"), "spambox is still on");
        let off = tools_off(&BTreeSet::from(["spamassassin", "spambox"]));
        assert!(off.contains("spam-filters"));
    }

    #[test]
    fn the_defaults_of_the_source_database_server_are_offered_where_they_can_be_kept() {
        let dir = crate::test_dir::TestDir::new("xpanel-source-defaults");
        let store = StateStore::new(xpanel_state::StateStoreConfig {
            root: dir.to_path_buf(),
            state_gid: None,
        });
        let read = |there: [&str; 2], known: bool| {
            let one =
                |there: &str, here: &str| json!({ "there": there, "here": here, "known": known });
            let defaults = json!({
                "collation_server": one(there[0], "utf8mb4_general_ci"),
                "sql_mode": one(there[1], "STRICT_TRANS_TABLES"),
            });
            database_items(&store, &defaults).unwrap()
        };
        let rows = read(["latin1_swedish_ci", ""], true);
        for (row, id, value) in [
            (&rows[0], "sql.defaultCollation", "latin1_swedish_ci"),
            // No mode at all is a setting of its own.
            (&rows[1], "sql.defaultMode", "0"),
        ] {
            assert_eq!((&row["id"], &row["value"]), (&json!(id), &json!(value)));
            assert_eq!(row["state"], json!("change"), "{row}");
        }
        for row in read(["utf8mb4_general_ci", "STRICT_TRANS_TABLES"], true) {
            assert_eq!(row["state"], json!("same"), "{row}");
        }
        for row in read(["utf8mb4_0900_ai_ci", "OTHER_MODE"], false) {
            assert_eq!(row["state"], json!("blocked"), "{row}");
        }
        assert!(database_items(&store, &Value::Null).unwrap().is_empty());
    }

    #[test]
    fn only_an_ea_php_package_names_a_php_version() {
        assert_eq!(php_version("ea-php81").as_deref(), Some("8.1"));
        assert_eq!(php_version("ea-php74").as_deref(), Some("7.4"));
        assert_eq!(php_version("alt-php81"), None);
        assert_eq!(php_version("ea-php8"), None);
    }
}
