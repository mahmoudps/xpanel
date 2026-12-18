//! The generated configuration of each account is placed only by `xpanel_os::account_config`:
//! this test refuses a hand-written account tree path, or a path of the retired per-service
//! layout, in the source of any crate.

use std::fs;
use std::path::{Path, PathBuf};

const ALLOWED: &str = "xpanel-os/src/account_config.rs";

/// The account tree, and the retired per-service places of account files.
const REFUSED: [&str; 8] = [
    "/etc/xpanel/accounts",
    "/etc/xpanel/php-fpm",
    "/etc/xpanel/runtime/{",
    "xpanel-dav-{",
    "/xpanel-{user}.conf",
    "/xpanel-{}.conf",
    "xpanel-site-",
    "xpanel-wild-",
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
fn account_config_paths_come_only_from_the_path_module() {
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
        if rel != ALLOWED {
            found.extend(findings(&rel, &fs::read_to_string(&file).unwrap()));
        }
    }
    assert!(
        found.is_empty(),
        "build these paths with xpanel_os::account_config:\n{}",
        found.join("\n")
    );
}

#[test]
fn the_check_catches_each_kind_of_hand_written_path() {
    for line in [
        r#"let p = format!("/etc/xpanel/accounts/{user}/nginx/site.conf");"#,
        r#"const DIR: &str = "/etc/xpanel/php-fpm";"#,
        r#"format!("/etc/xpanel/runtime/{user}/caldav.conf")"#,
        r#"format!("{dir}/xpanel-dav-{user}.conf")"#,
        r#"format!("{dir}/xpanel-{user}.conf")"#,
        r#"format!("xpanel-site-{}.conf", name)"#,
    ] {
        assert_eq!(findings("x.rs", line).len(), 1, "{line}");
    }
    for line in [
        "// /etc/xpanel/accounts/<user>/nginx/site.conf is built by account_config",
        r#"const LAUNCHER: &str = "/etc/xpanel/runtime/dav-radicale.py";"#,
        r#"("x-xpanel-dav-user", &su.login),"#,
        r#"format!("{dir}/xpanel-accounts.conf")"#,
    ] {
        assert!(findings("x.rs", line).is_empty(), "{line}");
    }
}
