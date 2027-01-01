//! The names of the settings this release may save and of its newer rules for their values, packed
//! into it, so a rollback can name what the older release does not know: its next save of such a file
//! drops the setting, and it refuses a record with such a value.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Serialize;
use serde_json::Value;
use xpanel_core::Result;
use xpanel_os::db::{TWEAK_DEFAULT_COLLATION, TWEAK_DEFAULT_MODE};

use crate::domain_forwards::DOMAIN_FORWARDS_FILE;
use crate::paths;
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

/// A rule for the text of a saved value that takes more than the release before it did, by its name
/// in the list. A release that lacks the name refuses the record, and every list that holds it.
struct ValueRule {
    name: &'static str,
    /// Whether the text saved under `key` in the file `rel` is one that only this rule takes.
    newer: fn(rel: &str, key: &str, text: &str) -> bool,
}

const VALUE_RULES: [ValueRule; 4] = [
    ValueRule {
        name: "value:alert-channel-ntfy-or-browser",
        newer: |rel, key, text| {
            is_alert_channels(rel) && key == "type" && matches!(text, "ntfy" | "browser")
        },
    },
    ValueRule {
        name: "value:database-name-with-hyphen-or-dot",
        newer: |rel, key, text| {
            key == "name" && rel.contains("/databases/mariadb/") && text.contains(['-', '.'])
        },
    },
    ValueRule {
        name: "value:default-charset-empty",
        newer: |_, key, text| key == "default_charset" && text.is_empty(),
    },
    ValueRule {
        name: "value:punycode-with-hyphen",
        newer: |_, key, text| DOMAIN_KEYS.contains(&key) && has_hyphen_in_punycode(text),
    },
];

fn is_alert_channels(rel: &str) -> bool {
    rel.ends_with("/alerting/channels.json")
}

/// The flood limits. The record of a release that lacks [`FLOOD_LEVEL`] takes no field it does not
/// know, so a rollback leaves out for it what came with the levels.
pub const FLOOD_FILE: &str = "server/sec-flood.json";
const FLOOD_LEVEL: &str = "server/sec-flood.json:level";

/// Settings whose names other records had before, by `<file>:<name>`.
const NEW_IN_FILE: [&str; 3] = [
    FLOOD_LEVEL,
    "server/sec-waf-sites.json:adaptive",
    "server/sec-waf-sites.json:level",
];

/// The certificate settings of the panel without an email address. They lie outside the state root,
/// and a rollback puts the address back for a release that lacks this name.
const CERTIFICATE_WITHOUT_EMAIL: &str = "value:certificate-without-email";

/// The three panels on one name. The API of a release that lacks this name starts only with three
/// different ones, and a rollback gives them back to it.
const PANELS_ON_ONE_NAME: &str = "value:panels-on-one-name";

/// A field of the SSH guard's policy, whose type is the agent's. A release that lacks this name
/// refuses the whole policy and bans nobody until it is saved again.
const GUARD_COUNTS_MAIL: &str = "mailSignIns";

/// What a record holds as a domain or an address and is read through `validate_domain_name`.
const DOMAIN_KEYS: [&str; 17] = [
    "address",
    "adminEmail",
    "contactEmail",
    "defaultHelo",
    "domain",
    "domainName",
    "heloHostname",
    "hostname",
    "mailbox",
    "name",
    "names",
    "nameservers",
    "peer",
    "primaryDomain",
    "ptrHostname",
    "sourceAddress",
    "sourceDomain",
];

/// `xn--my-shop-abc`: the basic characters before the last hyphen hold one of their own.
fn has_hyphen_in_punycode(name: &str) -> bool {
    let host = name.rsplit('@').next().unwrap_or(name);
    host.split('.').any(|label| {
        label
            .strip_prefix("xn--")
            .and_then(|code| code.rsplit_once('-'))
            .is_some_and(|(basic, _)| basic.contains('-'))
    })
}

/// The names in the list that are no field of a saved type: the rules for values, the settings of
/// one file, the certificate settings of the panel, a field of the guard's policy, and the keys of
/// Tweak Settings that came after the first release with this list.
pub fn names_beside_fields() -> impl Iterator<Item = &'static str> {
    let rules = VALUE_RULES.iter().map(|rule| rule.name);
    rules.chain(NEW_IN_FILE).chain([
        CERTIFICATE_WITHOUT_EMAIL,
        PANELS_ON_ONE_NAME,
        GUARD_COUNTS_MAIL,
        TWEAK_DEFAULT_COLLATION,
        TWEAK_DEFAULT_MODE,
    ])
}

fn names(list: &str) -> BTreeSet<&str> {
    list.lines()
        .filter_map(|line| line.split_whitespace().next())
        .collect()
}

/// The names in the list of this release that another lacks. `known` is the list packed in that
/// release, `None` for a release that has none.
fn unknown_to(known: Option<&str>) -> BTreeSet<&str> {
    match known {
        Some(list) => &names(STATE_KEYS) - &names(list),
        None => STATE_KEYS
            .lines()
            .filter_map(|line| line.strip_suffix(" +"))
            .collect(),
    }
}

/// Whether a release reads the certificate settings of the panel without an email address, `known`
/// as in [`unknown_to`].
pub fn reads_certificate_without_email(known: Option<&str>) -> bool {
    !unknown_to(known).contains(CERTIFICATE_WITHOUT_EMAIL)
}

/// Whether the panels of a release may share one name, `known` as in [`unknown_to`].
pub fn takes_panels_on_one_name(known: Option<&str>) -> bool {
    !unknown_to(known).contains(PANELS_ON_ONE_NAME)
}

/// Whether a release reads the flood limits with their level, `known` as in [`unknown_to`].
pub fn reads_flood_level(known: Option<&str>) -> bool {
    !unknown_to(known).contains(FLOOD_LEVEL)
}

/// The branding of the panel, and the switch that a release before 0.1.284 must find in it: without
/// it the page Branding and the support contact answer 503 there.
pub const BRANDING_FILE: &str = "server/panel/branding.json";
pub const BRANDING_SWITCH: &str = "hidePoweredBy";

/// Whether a release reads the branding without that switch, `known` as in [`unknown_to`].
pub fn reads_branding_without_switch(known: Option<&str>) -> bool {
    known.is_some_and(|list| !names(list).contains(BRANDING_SWITCH))
}

/// Every saved record under `root`, by its path there.
fn each_record(root: &Path, mut each: impl FnMut(String, Value)) -> Result<()> {
    if !root.is_dir() {
        return Ok(());
    }
    let mut rels = Vec::new();
    collect_rel_files_in_dir(root, root, &mut rels)?;
    for rel in rels {
        if rel.starts_with("generations/") || !rel.ends_with(".json") {
            continue;
        }
        if let Some(saved) = std::fs::read(root.join(&rel))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        {
            each(rel, saved);
        }
    }
    Ok(())
}

/// The settings saved under `root` that a release does not know, `known` as in [`unknown_to`].
// shortcut: a name is known wherever it stands; one that comes to a record that did not have it
// goes to `NEW_IN_FILE`.
pub fn settings_unknown_to(root: &Path, known: Option<&str>) -> Result<Vec<UnknownSetting>> {
    let unknown = unknown_to(known);
    let mut found: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    if unknown.is_empty() {
        return Ok(Vec::new());
    }
    let in_files: Vec<(&str, &str)> = unknown
        .iter()
        .filter(|name| NEW_IN_FILE.contains(name))
        .filter_map(|name| name.split_once(':'))
        .collect();
    each_record(root, |rel, saved| {
        let mut held = BTreeSet::new();
        collect_names(&saved, &unknown, &mut held);
        let here = in_files.iter().filter(|(file, _)| *file == rel);
        collect_names(&saved, &here.map(|(_, name)| *name).collect(), &mut held);
        for name in held {
            found.entry(name).or_default().push(rel.clone());
        }
    })?;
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

/// The values saved under `root` that a release refuses, `known` as in [`unknown_to`], each as
/// `<file>: <setting> "<value>"`. Only the records that release checks as it reads them are looked
/// at: a history may name any domain, and nobody can change it there.
pub fn values_refused_by(root: &Path, known: Option<&str>) -> Result<Vec<String>> {
    let unknown = unknown_to(known);
    let rules: Vec<&ValueRule> = VALUE_RULES
        .iter()
        .filter(|rule| unknown.contains(rule.name))
        .collect();
    let mut found = Vec::new();
    if rules.is_empty() {
        return Ok(found);
    }
    let forwards = paths::server_file(DOMAIN_FORWARDS_FILE);
    each_record(root, |rel, saved| {
        if rel == forwards
            || is_alert_channels(&rel)
            || paths::is_generation_managed_server_file(&rel)
            || paths::is_generation_managed_reseller_file(&rel)
            || paths::is_generation_managed_account_file(&rel)
        {
            collect_values(&rel, "", &saved, &rules, &mut found);
        }
    })?;
    Ok(found)
}

/// A list's items stand under the name of the list.
fn collect_values(
    rel: &str,
    key: &str,
    value: &Value,
    rules: &[&ValueRule],
    found: &mut Vec<String>,
) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                collect_values(rel, key, value, rules, found);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_values(rel, key, item, rules, found);
            }
        }
        Value::String(text) if rules.iter().any(|rule| (rule.newer)(rel, key, text)) => {
            found.push(format!("{rel}: {key} \"{text}\""));
        }
        _ => {}
    }
}
