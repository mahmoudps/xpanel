//! WHM Tweak Settings: `server/tweak-settings.json`, one object of key to value holding only the
//! values that differ from their default. Only keys with a consumer in this release are defined;
//! a key outside the registry is refused, never kept.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_os::db::{
    TWEAK_AUTOTUNE_LIMITS, TWEAK_DEFAULT_COLLATION, TWEAK_DEFAULT_MODE, TWEAK_INNODB_BY_RAM,
};
use xpanel_state::StateStore;
use xpanel_state::validate::panel_config_revision;

pub(crate) const FILE: &str = "tweak-settings.json";
const NAMESPACE: &str = "tweak-settings";

enum Kind {
    Boolean(bool),
    Integer {
        default: i64,
        min: i64,
        max: i64,
    },
    /// Empty when unset; the check sees every other text.
    Text(fn(&str) -> bool),
}

struct Tweak {
    key: &'static str,
    label: &'static str,
    description: &'static str,
    kind: Kind,
}

/// Each key is read by the code named beside it.
const TWEAKS: &[Tweak] = &[
    // The MariaDB drop-in rendered by the agent compiler.
    Tweak {
        key: TWEAK_AUTOTUNE_LIMITS.0,
        label: "Set open_files_limit and max_allowed_packet",
        description: "Writes the server values for open files and the largest packet to the xPanel MariaDB configuration file.",
        kind: Kind::Boolean(TWEAK_AUTOTUNE_LIMITS.1),
    },
    Tweak {
        key: TWEAK_INNODB_BY_RAM.0,
        label: "Size the InnoDB buffer pool from server memory",
        description: "Sets innodb_buffer_pool_size to a quarter of server memory, at least 128 MiB. Off keeps the MariaDB default.",
        kind: Kind::Boolean(TWEAK_INNODB_BY_RAM.1),
    },
    Tweak {
        key: TWEAK_DEFAULT_COLLATION,
        label: "Default collation",
        description: "The collation, and with it the character set, of every connection that names none, as PHP's mysqli does. For old sites that write in another character set; new sites want utf8mb4, which every database made in xPanel has. Empty keeps the MariaDB default.",
        kind: Kind::Text(is_collation),
    },
    Tweak {
        key: TWEAK_DEFAULT_MODE,
        label: "Default SQL mode",
        description: "The SQL mode of every connection that names none, as MariaDB writes it: names with commas between them, or 0 for no mode. For old sites; new sites want the MariaDB default and utf8mb4. Empty keeps that default.",
        kind: Kind::Text(is_sql_mode),
    },
    Tweak {
        key: "sql.slowQueryLog",
        label: "Record slow queries",
        description: "Writes statements that run past the threshold to the MariaDB slow query log.",
        kind: Kind::Boolean(false),
    },
    Tweak {
        key: "sql.longQueryTime",
        label: "Slow query threshold (seconds)",
        description: "A statement that runs at least this long is recorded while slow query recording is on.",
        kind: Kind::Integer {
            default: 2,
            min: 1,
            max: 600,
        },
    },
    // The API explorer (api_shell.rs).
    Tweak {
        key: "security.apiShell",
        label: "API explorer",
        description: "Off refuses the API explorer for root and for every account owner.",
        kind: Kind::Boolean(true),
    },
];

fn words(text: &str, longest: usize) -> bool {
    text.len() <= longest
        && text
            .split('_')
            .all(|w| !w.is_empty() && w.bytes().all(|b| b.is_ascii_alphanumeric()))
}

/// A collation, not the name of a character set: MariaDB does not start with the latter.
fn is_collation(text: &str) -> bool {
    text == "binary" || (text.contains('_') && words(text, 64))
}

fn is_sql_mode(text: &str) -> bool {
    text == "0" || text.split(',').all(|mode| words(mode, 64))
}

impl Tweak {
    fn default_value(&self) -> Value {
        match self.kind {
            Kind::Boolean(b) => json!(b),
            Kind::Integer { default, .. } => json!(default),
            Kind::Text(_) => json!(""),
        }
    }

    fn accepts(&self, v: &Value) -> bool {
        match self.kind {
            Kind::Boolean(_) => v.is_boolean(),
            Kind::Integer { min, max, .. } => v.as_i64().is_some_and(|n| (min..=max).contains(&n)),
            Kind::Text(check) => v.as_str().is_some_and(|t| t.is_empty() || check(t)),
        }
    }

    fn definition(&self) -> Value {
        let mut def = json!({ "key": self.key, "label": self.label, "description": self.description, "default": self.default_value() });
        match self.kind {
            Kind::Boolean(_) => def["type"] = json!("boolean"),
            Kind::Integer { min, max, .. } => {
                def["type"] = json!("integer");
                def["min"] = json!(min);
                def["max"] = json!(max);
            }
            Kind::Text(_) => def["type"] = json!("text"),
        }
        def
    }
}

fn invalid(message: &str, key: &str) -> XpanelError {
    XpanelError::with_detail(
        ErrorCode::Validation,
        message,
        BTreeMap::from([(
            "key".to_owned(),
            Value::String(key.chars().take(64).collect()),
        )]),
    )
}

/// Every defined key with its saved value or its default; an unknown key or a value outside its
/// definition is refused.
fn parse_values(raw: &Value) -> Result<Map<String, Value>> {
    let saved = match raw {
        Value::Null => Map::new(),
        Value::Object(map) => map.clone(),
        _ => {
            return Err(XpanelError::new(
                ErrorCode::Validation,
                "tweak settings must be an object of key to value",
            ));
        }
    };
    if let Some(unknown) = saved.keys().find(|k| !TWEAKS.iter().any(|t| t.key == *k)) {
        return Err(invalid("unknown tweak setting", unknown));
    }
    let mut values = Map::new();
    for t in TWEAKS {
        let v = saved
            .get(t.key)
            .cloned()
            .unwrap_or_else(|| t.default_value());
        if !t.accepts(&v) {
            return Err(invalid(
                "tweak setting value is outside its definition",
                t.key,
            ));
        }
        values.insert(t.key.to_owned(), v);
    }
    Ok(values)
}

/// A saved file as the configuration cluster carries it: an object every value of which is
/// defined.
pub(crate) fn is_valid_file(raw: &Value) -> bool {
    raw.is_object() && parse_values(raw).is_ok()
}

fn read_raw(store: &StateStore) -> Result<Value> {
    Ok(store
        .server_settings()
        .read_value_if_exists(FILE)?
        .unwrap_or(Value::Null))
}

/// The saved file as the page shows it: a saved value that fails its definition shows the
/// default, and the state says the file needs saving again.
fn view_of(raw: &Value) -> Value {
    let valid = parse_values(raw).is_ok();
    let values: Map<String, Value> = TWEAKS
        .iter()
        .map(|t| {
            let saved = raw.get(t.key).filter(|v| t.accepts(v));
            (
                t.key.to_owned(),
                saved.cloned().unwrap_or_else(|| t.default_value()),
            )
        })
        .collect();
    json!({
        "state": if raw.is_null() { "default" } else if valid { "saved" } else { "invalid" },
        "revision": panel_config_revision(NAMESPACE, raw),
        "values": values,
        "definitions": TWEAKS.iter().map(Tweak::definition).collect::<Vec<_>>(),
    })
}

/// `GET /api/server/tweak-settings`.
pub(crate) fn view(store: &StateStore) -> Result<Value> {
    Ok(view_of(&read_raw(store)?))
}

/// `PUT /api/server/tweak-settings`: exactly `{values, expectedRevision}`.
pub(crate) fn put(store: &StateStore, body: &Value) -> Result<Value> {
    let obj = body
        .as_object()
        .filter(|o| o.len() == 2 && o.contains_key("values") && o.contains_key("expectedRevision"))
        .ok_or_else(|| {
            XpanelError::new(
                ErrorCode::Validation,
                "exactly values and expectedRevision are required",
            )
        })?;
    let values = parse_values(&obj["values"])?;
    let raw = read_raw(store)?;
    if obj["expectedRevision"].as_str() != Some(panel_config_revision(NAMESPACE, &raw).as_str()) {
        return Err(XpanelError::new(
            ErrorCode::Conflict,
            "the settings changed since they were loaded; reload and try again",
        ));
    }
    let changed: Map<String, Value> = TWEAKS
        .iter()
        .filter(|t| values[t.key] != t.default_value())
        .map(|t| (t.key.to_owned(), values[t.key].clone()))
        .collect();
    let saved = Value::Object(changed);
    store
        .server_settings()
        .write_json_with_mode(FILE, &saved, 0o640)?;
    Ok(view_of(&saved))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_outside_the_registry_or_their_bounds_are_refused() {
        assert_eq!(
            parse_values(&Value::Null).unwrap()["sql.longQueryTime"],
            json!(2)
        );
        assert!(parse_values(&json!({ "sql.longQueryTime": 0 })).is_err());
        assert!(parse_values(&json!({ "security.apiShell": "no" })).is_err());
        assert!(parse_values(&json!({ "made.up": true })).is_err());
        // A rollback names a saved key the older release does not know, by the packed list. These are
        // older than that list.
        let older = [
            TWEAK_AUTOTUNE_LIMITS.0,
            TWEAK_INNODB_BY_RAM.0,
            "sql.slowQueryLog",
            "sql.longQueryTime",
            "security.apiShell",
        ];
        let listed: Vec<&str> = xpanel_state::state_keys::names_beside_fields().collect();
        for t in TWEAKS {
            assert!(
                older.contains(&t.key) || listed.contains(&t.key),
                "{}",
                t.key
            );
        }
        for (key, value, taken) in [
            (TWEAK_DEFAULT_COLLATION, "latin1_swedish_ci", true),
            (TWEAK_DEFAULT_COLLATION, "binary", true),
            (TWEAK_DEFAULT_COLLATION, "", true),
            (TWEAK_DEFAULT_COLLATION, "latin1", false),
            (TWEAK_DEFAULT_COLLATION, "latin1_a\nport=1", false),
            (TWEAK_DEFAULT_MODE, "STRICT_TRANS_TABLES,ANSI", true),
            (TWEAK_DEFAULT_MODE, "0", true),
            (TWEAK_DEFAULT_MODE, "ANSI, ANSI", false),
        ] {
            assert_eq!(
                parse_values(&json!({ key: value })).is_ok(),
                taken,
                "{key} {value:?}"
            );
        }
    }
}
