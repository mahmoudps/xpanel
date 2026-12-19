//! The fast lane skips tests tagged `slow` (`#[ignore = "slow"]`); the full lane runs them with
//! `--include-ignored`. This test keeps that count at its recorded budget (docs/TESTING.md).

use std::fs;
use std::path::{Path, PathBuf};

/// Tests tagged `slow` today. Raising it needs the owner; rebuild a slow test one layer down
/// first. When a slow test becomes fast, lower it in the same change.
const SLOW_BUDGET: usize = 4;

/// Built from parts so this file does not count itself.
const SLOW_TAG: &str = concat!("#[ignore = ", "\"slow\"]");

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

fn slow_tests(crates: &Path) -> Vec<String> {
    let mut files = Vec::new();
    for entry in fs::read_dir(crates).unwrap() {
        let krate = entry.unwrap().path();
        for part in ["src", "tests"] {
            if krate.join(part).is_dir() {
                rust_sources(&krate.join(part), &mut files);
            }
        }
    }
    assert!(files.len() > 100, "the crate sources were found");
    let mut tagged = Vec::new();
    for file in files {
        let source = fs::read_to_string(&file).unwrap();
        for (no, line) in source.lines().enumerate() {
            let line = line.trim();
            if line.starts_with("#[ignore") && line != SLOW_TAG {
                panic!(
                    "{}:{}: the only ignore is {SLOW_TAG}, run by the full lane",
                    file.display(),
                    no + 1
                );
            }
            if line == SLOW_TAG {
                tagged.push(format!("{}:{}", file.display(), no + 1));
            }
        }
    }
    tagged
}

#[test]
fn slow_tests_stay_within_the_recorded_budget() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let tagged = slow_tests(crates);
    assert!(
        tagged.len() <= SLOW_BUDGET,
        "{} slow tests, budget {SLOW_BUDGET}: rebuild them one layer down; raising the budget \
         needs the owner\n{}",
        tagged.len(),
        tagged.join("\n")
    );
    assert_eq!(
        tagged.len(),
        SLOW_BUDGET,
        "fewer slow tests than the budget: lower SLOW_BUDGET to {}",
        tagged.len()
    );
}
