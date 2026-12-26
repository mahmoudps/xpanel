//! For the tests of every crate.

use std::io::Write;

/// Ends a test this machine cannot run. It says so on the process's own standard error, since the
/// harness hides what a passing test prints, and it fails where `CI` is set: a check never passes
/// there without having run.
pub fn skip(why: &str) {
    assert!(
        std::env::var_os("CI").is_none(),
        "this test cannot run here, and CI runs every test: {why}"
    );
    let test = std::thread::current();
    let test = test.name().unwrap_or("a test");
    let _ = writeln!(std::io::stderr(), "skipped {test}: {why}");
}
