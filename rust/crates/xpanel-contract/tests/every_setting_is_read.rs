//! A setting the panel saves is of use only when something reads it. Every field of a request is
//! looked for in the code that works on the host; one that only the API names is listed here with
//! what the API does with it.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::Path;

use serde_json::Value;

/// The programs that act on the host, and the renderers they share.
const HOST_CRATES: [&str; 7] = [
    "xpanel-account-files",
    "xpanel-agent",
    "xpanel-host-programs",
    "xpanel-lifecycle",
    "xpanel-os",
    "xpanel-state",
    "xpanel-terminal-pty",
];

/// Files that give a setting its shape, check it, save it or show it, and use it for nothing.
const NOT_A_READER: [&str; 5] = [
    "types.rs",
    "validate.rs",
    "state_keys.rs",
    "store.rs",
    "tests.rs",
];

const READ_BY_THE_API: &[(&str, &[&str])] = &[
    (
        "sign-in, sessions and the way to the panel",
        &[
            "absoluteHours",
            "clientId",
            "currentPassword",
            "durationMin",
            "entrance",
            "entryPoints",
            "expiryReason",
            "idleMin",
            "ipAllow",
            "ipDeny",
            "lifetimeMinutes",
            "passkey",
            "passwordStrength",
            "perService",
            "providers",
            "standing",
            "totpCode",
            "verifiedIpSignIn",
        ],
    ),
    (
        "the pages show it",
        &[
            "companyName",
            "defaultDensity",
            "defaultTheme",
            "footerText",
            "icon",
            "offered",
            "offlineMessage",
            "offlineMode",
            "productName",
            "ptrHostname",
            "supportEmail",
            "supportUrl",
        ],
    ),
    (
        "compared with what is saved or was reviewed",
        &["reviewDigest", "reviewedPartial", "secretPresent"],
    ),
    (
        "decides what the change saves or which records it touches",
        &[
            "adapt",
            "basicAuthPassword",
            "basicAuthUser",
            "blockAiCrawlers",
            "cpanelUsers",
            "currentDomain",
            "dkimTargets",
            "domainIds",
            "enhancement",
            "everyHours",
            "expiresHours",
            "goals",
            "importMailRouting",
            "includeResellerCustomers",
            "keepCopy",
            "keepOldAsAlias",
            "mappings",
            "markSetupComplete",
            "maxMessageBytes",
            "newDomain",
            "nodeId",
            "orderedIds",
            "importWith",
            "planFromSource",
            "rangeId",
            "ranges",
            "removeOtherFiles",
            "removePrevious",
            "replacement",
            "resellerIds",
            "safetyMarginPercent",
            "siteCount",
            "stoppedByOwner",
            "tokenId",
            "workload",
        ],
    ),
    (
        "allows or refuses a request",
        &[
            "acls",
            "developerMode",
            "maxAccounts",
            "oversell",
            "reverseProxyAllowedHosts",
            "totalBandwidthMb",
            "totalDiskMb",
        ],
    ),
    (
        "the mail report marks a domain past it",
        &["deferFailMinimum", "deferFailPercent", "domainHourlyLimit"],
    ),
    (
        "handed to the hooks of an account",
        &["accountAssignments", "planAssignments", "resellerLimits"],
    ),
    (
        "the billing connection",
        &["allowedAddresses", "planMap", "whmcsUrl"],
    ),
];

/// The code of every source file under `dir` that may read a setting, without its tests.
fn sources(dir: &Path, out: &mut String) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap();
        if path.is_dir() {
            sources(&path, out);
        } else if name.ends_with(".rs") && !NOT_A_READER.contains(&name) {
            let text = fs::read_to_string(&path).unwrap();
            let code = text.split("#[cfg(test)]\nmod tests").next().unwrap();
            let lines = code.lines().filter(|l| !l.trim_start().starts_with("//"));
            lines.for_each(|l| {
                out.push_str(l);
                out.push('\n');
            });
        }
    }
}

/// The names the code takes from a value: `.name`, `"name"` and `/path/name"`.
fn names_read(code: &str) -> HashSet<&str> {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut names = HashSet::new();
    let mut rest = code;
    while let Some(start) = rest.find(word) {
        let before = rest[..start].chars().next_back();
        let tail = &rest[start..];
        let end = tail.find(|c| !word(c)).unwrap_or(tail.len());
        let after = tail[end..].chars().next();
        let field = before == Some('.') && after != Some('(');
        let key = matches!(before, Some('"' | '/')) && after == Some('"');
        if field || key {
            names.insert(&tail[..end]);
        }
        rest = &tail[end..];
    }
    names
}

fn field_names(schema: &Value, out: &mut BTreeSet<String>) {
    match schema {
        Value::Object(parts) => {
            let fields = parts.get("properties").and_then(Value::as_object);
            out.extend(fields.into_iter().flat_map(|f| f.keys().cloned()));
            parts.values().for_each(|part| field_names(part, out));
        }
        Value::Array(parts) => parts.iter().for_each(|part| field_names(part, out)),
        _ => {}
    }
}

fn snake_case(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_uppercase() {
            out.push('_');
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}

#[test]
fn every_field_of_a_request_has_a_reader() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut code = String::new();
    for name in HOST_CRATES {
        sources(&crates.join(name).join("src"), &mut code);
    }
    let host = names_read(&code);
    let bodies = include_str!("../src/request_bodies.json");
    let mut fields = BTreeSet::new();
    field_names(&serde_json::from_str(bodies).unwrap(), &mut fields);
    let without: BTreeSet<&str> = fields
        .iter()
        .map(String::as_str)
        .filter(|f| !host.contains(*f) && !host.contains(snake_case(f).as_str()))
        // The state a change was made on, compared before it is saved.
        .filter(|f| !f.starts_with("expected"))
        .collect();
    let listed = READ_BY_THE_API.iter().flat_map(|(_, names)| *names);
    let listed: BTreeSet<&str> = listed.copied().collect();
    let unread: Vec<_> = without.difference(&listed).collect();
    assert!(
        unread.is_empty(),
        "nothing on the host reads {unread:?}: a setting that changes nothing is removed, and one the API itself acts on is listed with what it does"
    );
    let read: Vec<_> = listed.difference(&without).collect();
    assert!(
        read.is_empty(),
        "no longer in need of a place in the list: {read:?}"
    );
}
