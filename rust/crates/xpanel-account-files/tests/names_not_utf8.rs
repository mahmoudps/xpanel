//! Files whose names are not UTF-8 or hold a line break: every operation reaches them, and the
//! bytes of a name on the disk change only when its owner renames it.

use std::ffi::OsStr;
use std::fs;
use std::os::fd::AsFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use xpanel_account_files::run_operation;
use xpanel_core::file_names::text;

/// "صورة.jpg" in Windows-1256, a Mac folder icon, and a line break.
const ODD: [&[u8]; 3] = [b"\xd5\xe6\xd1\xc9.jpg", b"Icon\r", b"two\nlines"];

struct Home(PathBuf);

impl Home {
    /// `box/` with one file per odd name, and a folder with an odd name that holds one more.
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("xp-names-{}", uuid::Uuid::new_v4()));
        let folder = root.join("box").join(OsStr::from_bytes(b"\xe3\xe1\xdd"));
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join(OsStr::from_bytes(ODD[0])), ODD[0]).unwrap();
        for name in ODD {
            fs::write(root.join("box").join(OsStr::from_bytes(name)), name).unwrap();
        }
        Self(root)
    }

    fn run(&self, req: Value) -> Result<Value, String> {
        let home = fs::File::open(&self.0).unwrap();
        let uid = home.metadata().unwrap().uid();
        let op = req["op"].as_str().unwrap();
        run_operation(op, home.as_fd(), uid, &req, 4096, 0o640, 0o750, 100, 0)
            .map_err(|e| e.into_payload().code)
    }

    /// Every path below `dir`, as the bytes on the disk.
    fn tree(&self, dir: &str) -> Vec<Vec<u8>> {
        fn walk(at: &Path, top: &Path, out: &mut Vec<Vec<u8>>) {
            for entry in fs::read_dir(at).unwrap() {
                let path = entry.unwrap().path();
                let rel = path.strip_prefix(top).unwrap();
                out.push(rel.as_os_str().to_owned().into_vec());
                if path.is_dir() {
                    walk(&path, top, out);
                }
            }
        }
        let (top, mut out) = (self.0.join(dir), Vec::new());
        walk(&top, &top, &mut out);
        out.sort();
        out
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_listing_shows_every_name_and_each_opens_by_the_path_it_gave() {
    let home = Home::new();
    let list = home
        .run(json!({ "op": "list", "path": "box", "showHidden": true }))
        .unwrap();
    let browse = home
        .run(json!({
            "op": "browse", "path": "box", "showHidden": true, "search": "", "page": 1, "pageSize": 50
        }))
        .unwrap();
    assert_eq!(browse["total"], 4);
    let mut listed: Vec<&str> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    listed.sort_unstable();
    let mut expected: Vec<String> = ODD.iter().map(|n| text(n)).collect();
    expected.push(text(b"\xe3\xe1\xdd"));
    expected.sort_unstable();
    assert_eq!(listed, expected);

    for entry in list.as_array().unwrap() {
        if entry["kind"] == "directory" {
            let inner = home
                .run(json!({ "op": "list", "path": entry["path"], "showHidden": true }))
                .unwrap();
            assert_eq!(inner[0]["name"], text(ODD[0]));
            continue;
        }
        let bytes = home
            .run(json!({ "op": "get-bytes", "path": entry["path"] }))
            .unwrap();
        assert_eq!(bytes["sizeBytes"], entry["sizeBytes"]);
        assert_eq!(bytes["path"], entry["path"]);
    }
    // An editor save keeps the name on the disk.
    let icon = format!("box/{}", text(b"Icon\r"));
    home.run(json!({
        "op": "write", "path": icon, "content": "new", "overwrite": true, "mode": 0o640
    }))
    .unwrap();
    assert_eq!(fs::read(home.0.join("box/Icon\r")).unwrap(), b"new");
}

#[test]
fn rename_copy_trash_restore_and_delete_reach_the_name_on_the_disk() {
    let home = Home::new();
    let photo = format!("box/{}", text(ODD[0]));
    let renamed = home
        .run(json!({ "op": "move", "path": photo, "destination": "box/صورة.jpg" }))
        .unwrap();
    assert_eq!(renamed["name"], "صورة.jpg");
    assert_eq!(fs::read(home.0.join("box/صورة.jpg")).unwrap(), ODD[0]);
    assert!(!home.tree("box").contains(&ODD[0].to_vec()));

    home.run(json!({ "op": "copy", "path": "box", "destination": "copy" }))
        .unwrap();
    assert_eq!(home.tree("copy"), home.tree("box"));

    let before = home.tree("copy");
    let gone = home.run(json!({ "op": "trash", "path": "copy" })).unwrap();
    home.run(json!({ "op": "restore", "trashId": gone["id"], "overwrite": false }))
        .unwrap();
    assert_eq!(home.tree("copy"), before);

    let icon = format!("copy/{}", text(b"Icon\r"));
    let gone = home.run(json!({ "op": "trash", "path": icon })).unwrap();
    assert_eq!(gone["originalPath"], icon.as_str());
    assert_eq!(home.run(json!({ "op": "list-trash" })).unwrap()[0], gone);
    home.run(json!({
        "op": "purge-trash", "trashId": gone["id"], "originalPath": icon, "deletedAt": gone["deletedAt"]
    }))
    .unwrap();
    home.run(json!({ "op": "trash", "path": "copy" })).unwrap();
    assert_eq!(home.run(json!({ "op": "empty-trash" })), Ok(json!(1)));
    assert!(home.tree(".trash").is_empty());
}

#[test]
fn an_archive_of_every_kind_brings_the_same_bytes_back() {
    let home = Home::new();
    let before = home.tree("box");
    for archive in ["box.tar.gz", "box.zip"] {
        home.run(json!({ "op": "compress", "paths": ["box"], "destination": archive }))
            .unwrap();
        home.run(json!({ "op": "extract", "path": archive, "destination": "out" }))
            .unwrap();
        assert_eq!(home.tree("out/box"), before, "{archive}");
        fs::remove_dir_all(home.0.join("out")).unwrap();
    }
    // Other programs find the names in a tar as they were.
    home.run(json!({ "op": "compress", "paths": ["box"], "destination": "box.tar" }))
        .unwrap();
    let mut tar = tar::Archive::new(fs::File::open(home.0.join("box.tar")).unwrap());
    let raw: Vec<Vec<u8>> = tar
        .entries()
        .unwrap()
        .map(|e| e.unwrap().path_bytes().into_owned())
        .collect();
    assert!(raw.contains(&[b"box/", ODD[0]].concat()));
    // A name without a suffix ends inside a letter where a suffix is looked for.
    assert!(
        home.run(json!({ "op": "compress", "paths": ["box"], "destination": "صورةا" }))
            .is_err()
    );
}

#[test]
fn a_digest_names_the_same_files() {
    let home = Home::new();
    let digest = home
        .run(json!({
            "op": "digest-tree", "path": "box", "maxFiles": 50, "maxDirectories": 50, "maxBytes": 4096
        }))
        .unwrap();
    assert_eq!(digest["files"].as_array().unwrap().len(), 4);
    assert_eq!(digest["directories"], json!([text(b"\xe3\xe1\xdd")]));
}

#[test]
fn a_name_is_measured_on_the_disk_and_has_one_spelling() {
    let home = Home::new();
    let make = |name: &[u8]| {
        home.run(json!({ "op": "mkdir", "path": text(name), "mode": 0o750 }))
            .map(|entry| entry["name"].clone())
    };
    // 255 bytes on the disk are 1020 bytes of text.
    let longest = [0xe3; 255];
    assert_eq!(make(&longest), Ok(json!(text(&longest))));
    let gone = home
        .run(json!({ "op": "trash", "path": text(&longest) }))
        .unwrap();
    assert_eq!(home.run(json!({ "op": "list-trash" })).unwrap()[0], gone);
    assert_eq!(make(&[0xe3; 256]), Err("VALIDATION".to_owned()));
    // Long folders fill the record of a trashed item more than their bytes on the disk say.
    let deep = [[0xe3u8; 250]; 5].join(&b'/');
    fs::create_dir_all(home.0.join(OsStr::from_bytes(&deep))).unwrap();
    home.run(json!({ "op": "trash", "path": text(&deep) }))
        .unwrap();
    assert_eq!(
        home.run(json!({ "op": "list-trash" }))
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // The two bytes of "ة" spelled one by one would name the same file twice.
    let twice: String = [0xd8u32, 0xa9]
        .iter()
        .map(|b| char::from_u32(0x10_FF00 + b).unwrap())
        .collect();
    for path in [twice.as_str(), "a\nb", "box/../box", "/box", "box//a"] {
        assert!(
            home.run(json!({ "op": "mkdir", "path": path, "mode": 0o750 }))
                .is_err(),
            "{path:?}"
        );
    }
}
