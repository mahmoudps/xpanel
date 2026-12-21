//! The logs of each account are placed only by `xpanel_os::account_logs`: this test refuses a
//! hand-written account log path, or a path of the retired per-service log layout, in the source
//! of any crate.

use std::fs;
use std::path::{Path, PathBuf};

const ALLOWED: &str = "xpanel-os/src/account_logs.rs";
/// The in-place readers name where another panel keeps its sites' logs, never xPanel's.
const OTHER_PANELS: &str = "xpanel-lifecycle/src/inplace/panels/";

/// The account log tree, and the retired places of account logs.
const REFUSED: [&str; 7] = [
    "/var/log/xpanel/accounts",
    "xpanel/accounts/{",
    "/var/log/xpanel/php-fpm",
    "xpanel/php-fpm/{",
    "nginx/held",
    "}.access.log",
    "}.error.log",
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
        if REFUSED.iter().any(|p| line.contains(p)) {
            out.push(format!("{rel}:{}: {}", no + 1, line.trim()));
        }
    }
    out
}

#[test]
fn account_log_paths_come_only_from_the_path_module() {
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
        if rel != ALLOWED && !rel.starts_with(OTHER_PANELS) {
            found.extend(findings(&rel, &fs::read_to_string(&file).unwrap()));
        }
    }
    assert!(
        found.is_empty(),
        "build these paths with xpanel_os::account_logs:\n{}",
        found.join("\n")
    );
}

#[test]
fn the_check_catches_each_kind_of_hand_written_path() {
    for line in [
        r#"let p = format!("/var/log/xpanel/accounts/{user}/nginx/x.log");"#,
        r#"LogsDirectory=xpanel/accounts/{user}/php-fpm\n\"#,
        r#"const DIR: &str = "/var/log/xpanel/php-fpm";"#,
        r#"LogsDirectory=xpanel/php-fpm/{user}\n\"#,
        r#"pub const LOG_HELD_DIR: &str = "/var/log/xpanel/nginx/held";"#,
        r#"Ok(format!("{XP_NGINX_LOG_DIR}/{d}.access.log"))"#,
        r#"format!("{dir}/{version}.error.log")"#,
    ] {
        assert_eq!(findings("x.rs", line).len(), 1, "{line}");
    }
    for line in [
        "// /var/log/xpanel/accounts/<user>/nginx is built by account_logs",
        r#"pub const NGINX_ERROR_LOG: &str = "/var/log/xpanel/nginx/error.log";"#,
        r#".and_then(|n| n.strip_suffix(".access.log"))"#,
        r#"const DAV_ACCESS_LOG: &str = "/var/log/nginx/xpanel-dav.access.log";"#,
    ] {
        assert!(findings("x.rs", line).is_empty(), "{line}");
    }
}
