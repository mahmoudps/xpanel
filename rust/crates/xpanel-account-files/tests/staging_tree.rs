//! Real host effects of the operations a staging copy uses (`digest-tree`, `copy`, `trash`,
//! `put-bytes`, `restore`), run in-process against a temporary home owned by the test user.

use std::fs;
use std::os::fd::AsFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use xpanel_account_files::execute_dispatched_op;
use xpanel_core::ErrorCode;
use xpanel_core::protocol::{
    AccountFileRequest, MAX_DIR_MODE, MAX_EDIT_BYTES_CEILING, MAX_FILE_MODE,
    MAX_LIST_ENTRIES_CEILING,
};

struct Home {
    root: PathBuf,
    fd: fs::File,
    uid: u32,
}

impl Home {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("xp-staging-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&root).expect("create home");
        let fd = fs::File::open(&root).expect("open home");
        let uid = fs::metadata(&root).expect("home metadata").uid();
        Self { root, fd, uid }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn write(&self, rel: &str, content: &[u8], mode: u32) {
        let p = self.path(rel);
        fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        fs::write(&p, content).expect("write");
        fs::set_permissions(&p, fs::Permissions::from_mode(mode)).expect("chmod");
    }

    fn run(&self, request: AccountFileRequest) -> Result<Value, ErrorCode> {
        let req = serde_json::to_value(&request).expect("request json");
        let op = req["op"].as_str().expect("op").to_owned();
        execute_dispatched_op(
            &op,
            self.fd.as_fd(),
            self.uid,
            &req,
            MAX_EDIT_BYTES_CEILING,
            i64::from(MAX_FILE_MODE),
            i64::from(MAX_DIR_MODE),
            MAX_LIST_ENTRIES_CEILING,
            0,
        )
        .map_err(|e| {
            serde_json::from_value(Value::String(e.into_payload().code)).expect("known error code")
        })
    }

    fn digest(&self, path: &str) -> Result<Value, ErrorCode> {
        self.run(AccountFileRequest::DigestTree {
            path: path.to_owned(),
            max_files: 500,
            max_directories: 200,
            max_bytes: 64 * 1024 * 1024,
        })
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn sha(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn file<'a>(tree: &'a Value, path: &str) -> Option<&'a Value> {
    tree["files"]
        .as_array()
        .expect("files")
        .iter()
        .find(|f| f["path"] == path)
}

#[test]
fn a_checked_replacement_keeps_the_mode_of_the_file_and_a_new_file_gets_the_asked_one() {
    let home = Home::new();
    let write = |path: &str, before: Option<(&str, String)>| {
        home.run(AccountFileRequest::WriteChecked {
            path: path.to_owned(),
            content: "ErrorDocument 404 /404.shtml\n".to_owned(),
            remove: false,
            expected_exists: before.is_some(),
            expected_content: before
                .as_ref()
                .map(|(text, _)| (*text).to_owned())
                .unwrap_or_default(),
            expected_mtime: before.map(|(_, mtime)| mtime).unwrap_or_default(),
            mode: MAX_FILE_MODE,
        })
    };
    let mode = |path: &str| fs::metadata(home.path(path)).unwrap().permissions().mode() & 0o7777;
    for had in [0o644, 0o600] {
        home.write("site/.htaccess", b"Options -Indexes\n", had);
        let read = home
            .run(AccountFileRequest::Read {
                path: "site/.htaccess".to_owned(),
            })
            .expect("read");
        let mtime = read["mtime"].as_str().expect("mtime").to_owned();
        let saved = write("site/.htaccess", Some(("Options -Indexes\n", mtime))).expect("write");
        assert_eq!(mode("site/.htaccess"), had);
        assert_eq!(saved["mode"], had);
    }
    write("site/new.txt", None).expect("new file");
    assert_eq!(mode("site/new.txt"), 0o640);
}

#[test]
fn digest_reports_files_folders_and_counts_links_without_following_them() {
    let home = Home::new();
    let outside = Home::new();
    outside.write("secret.txt", b"not the account's file", 0o600);
    home.write("public_html/index.html", b"<h1>live</h1>", 0o644);
    home.write("public_html/assets/app.js", b"console.log(1)", 0o600);
    home.write("public_html/.xpanel-tmp-1-abc", b"half written", 0o600);
    symlink(
        outside.path("secret.txt"),
        home.path("public_html/leak.txt"),
    )
    .expect("symlink");
    symlink(outside.root.as_path(), home.path("public_html/outside")).expect("dir symlink");

    let tree = home.digest("public_html").expect("digest");
    assert_eq!(tree["links"], 2);
    assert_eq!(tree["directories"], json!(["assets"]));
    let paths: Vec<&str> = tree["files"]
        .as_array()
        .expect("files")
        .iter()
        .map(|f| f["path"].as_str().expect("path"))
        .collect();
    assert_eq!(paths, ["assets/app.js", "index.html"]);
    let index = file(&tree, "index.html").expect("index");
    assert_eq!(index["sha256"], sha(b"<h1>live</h1>"));
    assert_eq!(index["bytes"], 13);
    assert_eq!(index["mode"], 0o640, "mode is bounded to 0640 like a copy");
    assert_eq!(file(&tree, "assets/app.js").expect("js")["mode"], 0o600);

    // A link as the walked folder itself is refused, never followed.
    symlink(home.path("public_html"), home.path("site")).expect("root symlink");
    assert_eq!(home.digest("site"), Err(ErrorCode::Forbidden));
    assert_eq!(
        home.digest("staging/example.test"),
        Err(ErrorCode::NotFound)
    );
}

#[test]
fn digest_refuses_trees_over_the_bounds() {
    let home = Home::new();
    home.write("site/a.txt", b"a", 0o600);
    home.write("site/b.txt", b"b", 0o600);
    let over = home.run(AccountFileRequest::DigestTree {
        path: "site".to_owned(),
        max_files: 1,
        max_directories: 200,
        max_bytes: 1024,
    });
    assert_eq!(over, Err(ErrorCode::LimitExceeded));
    let bytes = home.run(AccountFileRequest::DigestTree {
        path: "site".to_owned(),
        max_files: 10,
        max_directories: 200,
        max_bytes: 1,
    });
    assert_eq!(bytes, Err(ErrorCode::LimitExceeded));
    let invalid = home.run(AccountFileRequest::DigestTree {
        path: "../site".to_owned(),
        max_files: 10,
        max_directories: 200,
        max_bytes: 1024,
    });
    assert_eq!(
        invalid,
        Err(ErrorCode::Forbidden),
        "a path leaving the home is refused"
    );
}

#[test]
fn staging_copy_and_promote_change_only_account_files() {
    let home = Home::new();
    home.write("public_html/index.html", b"<h1>live</h1>", 0o644);
    home.write("public_html/assets/app.js", b"console.log(1)", 0o600);
    symlink("/etc/passwd", home.path("public_html/passwd")).expect("symlink");

    // A tree copy refuses a link instead of copying its target.
    fs::create_dir(home.path("staging")).expect("staging root");
    let refused = home.run(AccountFileRequest::Copy {
        path: "public_html".to_owned(),
        destination: "staging/example.test".to_owned(),
    });
    assert_eq!(refused, Err(ErrorCode::Forbidden));
    assert!(!home.path("staging/example.test").exists());
    fs::remove_file(home.path("public_html/passwd")).expect("drop link");

    home.run(AccountFileRequest::Copy {
        path: "public_html".to_owned(),
        destination: "staging/example.test".to_owned(),
    })
    .expect("copy");
    let live = home.digest("public_html").expect("live digest");
    let staged = home.digest("staging/example.test").expect("staging digest");
    assert_eq!(
        live["files"], staged["files"],
        "the copy matches file for file"
    );
    assert_eq!(live["directories"], staged["directories"]);
    let copied = fs::metadata(home.path("staging/example.test/index.html")).expect("copied");
    assert_eq!(copied.uid(), home.uid);
    assert_eq!(copied.mode() & 0o7777, 0o640);

    // Promote one changed file: the live file goes to the trash, the staged bytes replace it.
    home.write("staging/example.test/index.html", b"<h1>new</h1>", 0o640);
    let trashed = home
        .run(AccountFileRequest::Trash {
            path: "public_html/index.html".to_owned(),
        })
        .expect("trash");
    let bytes = fs::read(home.path("staging/example.test/index.html")).expect("staged");
    home.run(AccountFileRequest::PutBytes {
        path: "public_html/index.html".to_owned(),
        content_base64: BASE64_STANDARD.encode(&bytes),
        overwrite: false,
        mode: 0o640,
    })
    .expect("put");
    let promoted = home.digest("public_html").expect("promoted digest");
    assert_eq!(
        file(&promoted, "index.html").expect("index")["sha256"],
        sha(b"<h1>new</h1>")
    );

    // The previous live file stays recoverable from the account trash.
    fs::remove_file(home.path("public_html/index.html")).expect("drop new");
    home.run(AccountFileRequest::Restore {
        trash_id: trashed["id"].as_str().expect("trash id").to_owned(),
        overwrite: false,
    })
    .expect("restore");
    assert_eq!(
        fs::read(home.path("public_html/index.html")).expect("restored"),
        b"<h1>live</h1>"
    );
    assert!(Path::new(&home.path("staging/example.test/assets/app.js")).exists());
}
