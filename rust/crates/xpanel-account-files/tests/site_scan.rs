//! `scan-tree` and `check-originals` against a real folder: what they report, what they leave
//! out, and that a scan goes on where the slice before it stopped.

use std::collections::BTreeMap;
use std::fs;
use std::os::fd::AsFd;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::{Path, PathBuf};

use md5::Md5;
use serde_json::{Value, json};
use sha2::Digest;
use xpanel_account_files::ops_scan::{op_check_originals, op_digest, op_scan_files, op_scan_tree};

struct Site(PathBuf);

impl Site {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("xp-scan-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(root.join("www")).unwrap();
        Self(root)
    }

    fn write(&self, path: &str, content: &str) {
        let path = self.0.join("www").join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn scan(&self, after: &str, since: i64) -> Value {
        let home = fs::File::open(&self.0).unwrap();
        let uid = home.metadata().unwrap().uid();
        let also = ["b/logo.png"];
        let req = json!({ "path": "www", "after": after, "since": since, "also": also });
        op_scan_tree(home.as_fd(), uid, &req).unwrap_or_else(|_| panic!("scan"))
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn paths(found: &Value) -> Vec<&str> {
    let list = found.as_array().unwrap();
    list.iter().map(|f| f["path"].as_str().unwrap()).collect()
}

#[test]
fn a_scan_reports_in_order_and_goes_on_after_a_path() {
    let site = Site::new();
    site.write("a/b/index.php", "<?php eval($_POST['marker']);");
    site.write("a/b.php", "<?php eval($_POST['marker']);");
    site.write("a.php", "<?php eval($_POST['marker']);");
    site.write("b/logo.png", "<?php echo 1;");
    site.write("ok.php", "<?php echo 1;");
    site.write("wp-includes/version.php", "<?php\n$wp_version = '6.8';\n");
    symlink(Path::new("/etc"), site.0.join("www/link")).unwrap();
    let all = site.scan("", 0);
    let expected = ["a/b/index.php", "a/b.php", "a.php", "b/logo.png"];
    assert_eq!(paths(&all["found"]), expected);
    assert_eq!((&all["files"], &all["next"]), (&json!(6), &Value::Null));
    assert_eq!(all["wordpress"][0]["version"], "6.8");
    assert_eq!(all["found"][0]["reason"], "hidden-code");
    for (at, last) in expected.iter().enumerate() {
        let rest = site.scan(last, 0);
        assert_eq!(paths(&rest["found"]), expected[at + 1..], "after {last}");
    }
    // Nothing changed since; what was found before is looked at again.
    let later = site.scan("", i64::MAX);
    assert_eq!(paths(&later["found"]), ["b/logo.png"]);
    assert_eq!((&later["files"], &later["read"]), (&json!(6), &json!(1)));
}

#[test]
fn named_files_are_judged_as_a_scan_judges_them() {
    let site = Site::new();
    site.write("new.php", "<?php eval($_POST['marker']);");
    site.write("ok.php", "<?php echo 1;");
    site.write("style.css", "eval($_POST['marker']);");
    symlink("new.php", site.0.join("www/link.php")).unwrap();
    symlink(site.0.join("www"), site.0.join("www/again")).unwrap();
    let home = fs::File::open(&site.0).unwrap();
    let uid = home.metadata().unwrap().uid();
    let ask = |files: &[&str], uid| {
        op_scan_files(home.as_fd(), uid, &json!({ "path": "www", "files": files }))
    };
    let files = [
        "../www/new.php",
        "bad\\name.php",
        "again/new.php",
        "gone.php",
        "link.php",
        "new.php",
        "ok.php",
        "style.css",
    ];
    let got = ask(&files, uid).unwrap_or_else(|_| panic!("scan"));
    assert_eq!(
        (paths(&got["found"]), &got["read"]),
        (vec!["new.php"], &json!(8))
    );
    assert_eq!(got["found"][0], site.scan("", 0)["found"][0]);
}

#[test]
fn originals_tell_a_changed_file_from_an_unknown_one() {
    let site = Site::new();
    site.write("wp-admin/a.php", "<?php echo 1;");
    site.write("wp-admin/b.php", "<?php echo 2; changed();");
    site.write("wp-admin/new.php", "<?php echo 3;");
    site.write("wp-admin/error_log", "text");
    site.write("own.php", "<?php echo 4;");
    let sum = |text: &str| vec![hex::encode(Md5::digest(text.as_bytes()))];
    let sums: BTreeMap<&str, Vec<String>> = BTreeMap::from([
        ("wp-admin/a.php", sum("<?php echo 1;")),
        ("wp-admin/b.php", sum("<?php echo 2;")),
    ]);
    let home = fs::File::open(&site.0).unwrap();
    let uid = home.metadata().unwrap().uid();
    let req = json!({ "path": "www", "after": "", "since": 0, "also": [],
        "sums": sums, "folders": ["wp-admin"] });
    let got = op_check_originals(home.as_fd(), uid, &req).unwrap_or_else(|_| panic!("check"));
    assert_eq!(paths(&got["changed"]), ["wp-admin/b.php"]);
    assert_eq!(paths(&got["unknown"]), ["wp-admin/new.php"]);
    assert_eq!(got["next"], Value::Null);
}

#[test]
fn a_digest_is_given_for_the_accounts_own_regular_files_only() {
    let site = Site::new();
    site.write("a.php", "abc");
    symlink("a.php", site.0.join("www/link.php")).unwrap();
    let home = fs::File::open(&site.0).unwrap();
    let uid = home.metadata().unwrap().uid();
    let ask = |path: &str, uid| op_digest(home.as_fd(), uid, &json!({ "path": path }));
    let got = ask("www/a.php", uid).unwrap_or_else(|_| panic!("digest"));
    let whole = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    assert_eq!(
        (got["sha256"].as_str(), got["bytes"].as_u64()),
        (Some(whole), Some(3))
    );
    for (path, uid) in [
        ("www/a.php", uid + 1),
        ("www/link.php", uid),
        ("www", uid),
        ("www/no", uid),
    ] {
        assert!(ask(path, uid).is_err(), "{path}");
    }
}
