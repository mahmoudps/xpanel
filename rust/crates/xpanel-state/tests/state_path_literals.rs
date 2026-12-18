//! Desired-state paths are built only in `xpanel_state::paths`: this test refuses a hand-written
//! state root, account path, type-first folder or retired old path in the source of any crate.
//! The one-time move (`layout_move`) is the only other place that may name the old paths it
//! retires.

use std::fs;
use std::path::{Path, PathBuf};

/// Code that may spell state paths: the path module and the move of the old layout.
const ALLOWED: [&str; 2] = [
    "xpanel-state/src/paths.rs",
    "xpanel-state/src/layout_move.rs",
];

/// The configuration export names its archive files after the record types
/// (`plans/<name>.json`, `server.json`); those are archive names, not state paths.
const EXPORT_ARCHIVE: &str = "xpanel-api/src/config_as_code.rs";

/// Type-first folders of the old layout: their records now sit in the scope of their owner.
const TYPE_FIRST_DIRS: [&str; 6] = [
    "plans",
    "feature-lists",
    "zones",
    "certificates",
    "resellers",
    "acl-lists",
];

/// Server records of the old layout, at the root; now `paths::server_record`.
const OLD_SERVER_RECORDS: [&str; 5] = [
    "\"server.json\"",
    "\"firewall.json\"",
    "\"ip-pool.json\"",
    "\"ip-ranges.json\"",
    "\"mail-ips.json\"",
];

/// Paths of the old layout, retired by the move; no code may read or write them again.
const RETIRED: [&str; 38] = [
    "mail/forwarders.json",
    "mail/domain-forwarders.json",
    "mail/default-addresses.json",
    "mail/filters.json",
    "mail/autoresponders.json",
    "mail/mailing-lists.json",
    "mail/spam-policies.json",
    "\"webmail/vacation",
    "extended/webmail/vacation",
    "join(\"vacation\")",
    "extended/runtime",
    "\"db-users\"",
    "join(\"postgresql\")",
    "\"edge/",
    "extended/edge",
    "web/extras",
    "extended/web-features",
    "extended/apps",
    "extended/git/",
    "accounts/team",
    "accounts/staging",
    "announcement-dismissals/",
    "\"mailx/archive",
    "extended/mailx/archive",
    "\"webmail/boxtrapper",
    "extended/webmail/boxtrapper",
    "join(\"boxtrapper\")",
    "\"extended/",
    "join(\"extended\")",
    "\"private/account-provisioning",
    "\"setup-wizard.json\"",
    "\"ui-preferences/",
    "\"panel/preferences",
    "\"server/preferences",
    "\"preferences/{",
    "\"admin/favorites/",
    "\"admin/notifications/",
    "\"plans/enhancements.json\"",
];

fn rust_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// `"accounts/{<name>}/`: an account path written by hand.
fn hand_written_account_path(line: &str) -> bool {
    line.match_indices("\"accounts/{").any(|(at, m)| {
        let rest = &line[at + m.len()..];
        let name_len = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(rest.len());
        rest[name_len..].starts_with("}/")
    })
}

/// `join("<folder>")` or a `"<folder>/{…}….json` file of a type-first folder.
fn type_first_path(line: &str) -> bool {
    TYPE_FIRST_DIRS.iter().any(|dir| {
        line.contains(&format!("join(\"{dir}\")"))
            || (line.contains(&format!("\"{dir}/{{")) && line.contains(".json"))
    }) || OLD_SERVER_RECORDS.iter().any(|old| line.contains(old))
}

fn findings(rel: &str, source: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (no, line) in source.lines().enumerate() {
        let code = line.trim_start();
        if code.starts_with("#[cfg(test)]") {
            break;
        }
        if code.starts_with("//") {
            continue;
        }
        let refused = line.contains("/var/lib/xpanel/state")
            || hand_written_account_path(line)
            || (rel != EXPORT_ARCHIVE && type_first_path(line))
            || RETIRED.iter().any(|old| line.contains(old));
        if refused {
            out.push(format!("{rel}:{}: {}", no + 1, line.trim()));
        }
    }
    out
}

#[test]
fn state_paths_come_only_from_the_path_module() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut files = Vec::new();
    for entry in fs::read_dir(crates).unwrap() {
        let src = entry.unwrap().path().join("src");
        if src.is_dir() {
            rust_sources(&src, &mut files);
        }
    }
    assert!(files.len() > 100, "the crate sources were found");
    let mut found = Vec::new();
    for file in files {
        let rel = file
            .strip_prefix(crates)
            .unwrap()
            .to_string_lossy()
            .to_string();
        if ALLOWED.contains(&rel.as_str()) {
            continue;
        }
        found.extend(findings(&rel, &fs::read_to_string(&file).unwrap()));
    }
    assert!(
        found.is_empty(),
        "build these state paths with xpanel_state::paths:\n{}",
        found.join("\n")
    );
}

#[test]
fn the_check_catches_each_kind_of_hand_written_path() {
    for line in [
        r#"let p = "/var/lib/xpanel/state/accounts";"#,
        r#"let rel = format!("accounts/{}/cron.json", acc.username);"#,
        r#"let rel = format!("accounts/{username}/domains/{d}.json");"#,
        r#"store.read("extended/mail/forwarders.json")"#,
        r#"dir.join("db-users")"#,
        r#"format!("edge/cache/{aid}.json")"#,
        r#"format!("accounts/staging/{aid}.json")"#,
        r#"root.join("extended").join("webmail").join("boxtrapper")"#,
        r#"let rel = format!("plans/{id}.json");"#,
        r#"let dir = root.join("zones");"#,
        r#"read_json(&root.join("server.json"))"#,
        r#"format!("extended/server/{FILE}")"#,
        r#"format!("panel/preferences/{kind}/root-{pid}.json")"#,
        r#"format!("admin/favorites/{pid}.json")"#,
    ] {
        assert_eq!(findings("x.rs", line).len(), 1, "{line}");
    }
    for line in [
        "// accounts/{}/cron.json is built by paths::account_cron",
        r#"format!("accounts/{}.json", name)"#,
        r#"let url = "/api/mail/filters";"#,
        r#"let url = "/api/account/mailx/archive/retention";"#,
        r#"let url = "/api/webmail/boxtrapper/queue";"#,
        r#"let url = "/api/admin/notifications/read";"#,
        r#"peer.command("GET", &format!("zones/{zone}"))"#,
    ] {
        assert!(findings("x.rs", line).is_empty(), "{line}");
    }
}
