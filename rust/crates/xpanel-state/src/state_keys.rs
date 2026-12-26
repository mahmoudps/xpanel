//! The names of the settings this release may save, packed into it, so a rollback can name what
//! the older release does not know: its next save of such a file drops the setting.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Serialize;
use serde_json::Value;
use xpanel_core::Result;

use crate::store::collect_rel_files_in_dir;

/// One name a line; ` +` marks a name that came after the last release without this list.
/// `XPANEL_WRITE_STATE_KEYS=1 cargo test -p xpanel-state --test state_keys` writes it.
pub const STATE_KEYS: &str = include_str!("../state-keys.txt");
/// Its place in a release.
pub const RELEASE_FILE: &str = "rust/state-keys.txt";

const EXAMPLES: usize = 20;

/// A saved setting an older release does not know.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnknownSetting {
    pub setting: String,
    pub files: usize,
    /// The first of them, by their path under the state root.
    pub examples: Vec<String>,
}

fn names(list: &str) -> BTreeSet<&str> {
    list.lines()
        .filter_map(|line| line.split_whitespace().next())
        .collect()
}

/// The settings saved under `root` that a release does not know. `known` is the list packed in
/// that release, `None` for a release that has none.
// shortcut: a name is known wherever it stands; split the list by record when a known name moves
// to a record that did not have it.
pub fn settings_unknown_to(root: &Path, known: Option<&str>) -> Result<Vec<UnknownSetting>> {
    let unknown: BTreeSet<&str> = match known {
        Some(list) => &names(STATE_KEYS) - &names(list),
        None => STATE_KEYS
            .lines()
            .filter_map(|line| line.strip_suffix(" +"))
            .collect(),
    };
    let mut found: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    if unknown.is_empty() || !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut rels = Vec::new();
    collect_rel_files_in_dir(root, root, &mut rels)?;
    for rel in rels {
        if rel.starts_with("generations/") || !rel.ends_with(".json") {
            continue;
        }
        let Some(saved) = std::fs::read(root.join(&rel))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        else {
            continue;
        };
        let mut held = BTreeSet::new();
        collect_names(&saved, &unknown, &mut held);
        for name in held {
            found.entry(name).or_default().push(rel.clone());
        }
    }
    Ok(found
        .into_iter()
        .map(|(setting, mut files)| UnknownSetting {
            setting: setting.to_owned(),
            files: files.len(),
            examples: {
                files.truncate(EXAMPLES);
                files
            },
        })
        .collect())
}

fn collect_names<'a>(value: &Value, unknown: &BTreeSet<&'a str>, held: &mut BTreeSet<&'a str>) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                if let Some(name) = unknown.get(key.as_str())
                    && !value.is_null()
                {
                    held.insert(name);
                }
                collect_names(value, unknown, held);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_names(item, unknown, held);
            }
        }
        _ => {}
    }
}
