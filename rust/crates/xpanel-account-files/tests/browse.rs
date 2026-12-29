//! A folder of any size opens: whole while it fits one answer, by page when it does not.

use std::ffi::OsStr;
use std::fs;
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, symlink};

use serde_json::{Value, json};
use xpanel_account_files::run_operation;

/// Runs one operation in `home` with a limit of `max` entries for a list.
fn run(home: &fs::File, max: usize, req: &Value) -> Result<Value, String> {
    let uid = home.metadata().unwrap().uid();
    let op = req["op"].as_str().unwrap();
    run_operation(op, home.as_fd(), uid, req, 1024, 0o777, 0o777, max, 0)
        .map_err(|e| e.into_payload().code)
}

fn browse(search: &str, page: u64, page_size: u64) -> Value {
    json!({ "op": "browse", "path": "box", "showHidden": true, "search": search, "page": page, "pageSize": page_size })
}

fn names(view: &Value) -> Vec<&str> {
    let entries = view["entries"].as_array().unwrap();
    entries
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect()
}

#[test]
fn a_folder_over_the_limit_opens_by_page_and_a_search_covers_all_of_it() {
    let root = std::env::temp_dir().join(format!("xp-browse-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(root.join("box/zeta")).unwrap();
    for n in 0..11 {
        fs::write(root.join(format!("box/msg-{n:02}")), b"mail").unwrap();
    }
    symlink("msg-00", root.join("box/link")).unwrap();
    let home = fs::File::open(&root).unwrap();

    // 13 entries: all of them within the limit, folders first and then by name.
    let whole = run(&home, 13, &browse("", 1, 5)).unwrap();
    assert_eq!(
        (&whole["paged"], &whole["total"]),
        (&json!(false), &json!(13))
    );
    assert_eq!(names(&whole)[..3], ["zeta", "link", "msg-00"]);
    assert_eq!(whole["entries"][1]["kind"], "symlink");
    assert_eq!(whole["entries"][2]["path"], "box/msg-00");

    // A name that grows in the answer counts as what it becomes there.
    fs::create_dir(root.join("odd")).unwrap();
    let mut odd = browse("", 1, 5);
    odd["path"] = json!("odd");
    for n in 0..2200 {
        fs::write(root.join(format!("odd/{n:04}{}", "\u{1}".repeat(240))), b"").unwrap();
    }
    assert_eq!(run(&home, 20_000, &odd).unwrap()["paged"], true);

    // One more than the limit: a list refuses, a page is shown.
    let list = json!({ "op": "list", "path": "box", "showHidden": true });
    assert_eq!(run(&home, 12, &list), Err("LIMIT_EXCEEDED".to_owned()));
    let first = run(&home, 12, &browse("", 1, 5)).unwrap();
    assert_eq!(
        (&first["paged"], &first["total"]),
        (&json!(true), &json!(13))
    );
    assert_eq!(
        names(&first),
        ["zeta", "link", "msg-00", "msg-01", "msg-02"]
    );
    // Every entry is on exactly one page, also far past the limit; the last page stands in for one that is gone.
    for limit in [1, 12] {
        let pages: Vec<Value> = (1..=3)
            .map(|page| run(&home, limit, &browse("", page, 5)).unwrap())
            .collect();
        let all: Vec<&str> = pages.iter().flat_map(names).collect();
        assert_eq!(all, names(&whole));
        assert_eq!(run(&home, limit, &browse("", 9, 5)).unwrap(), pages[2]);
        assert_eq!(
            run(&home, limit, &browse("", u64::MAX, 5)).unwrap(),
            pages[2]
        );
    }

    let found = run(&home, 12, &browse("MSG-1", 1, 5)).unwrap();
    assert_eq!(names(&found), ["msg-10"]);
    assert_eq!(
        (&found["paged"], &found["total"]),
        (&json!(true), &json!(1))
    );
    // Also in a folder that fits: clearing the search brings it back whole.
    let few = run(&home, 13, &browse("msg", 1, 5)).unwrap();
    assert_eq!((&few["paged"], &few["total"]), (&json!(true), &json!(11)));
    let none = run(&home, 12, &browse("nothing", 3, 5)).unwrap();
    assert_eq!((names(&none).len(), &none["total"]), (0, &json!(0)));

    for (page, size) in [(0, 5), (1, 0), (1, 101)] {
        assert_eq!(
            run(&home, 12, &browse("", page, size)),
            Err("VALIDATION".to_owned())
        );
    }
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_folder_says_how_many_names_it_cannot_show() {
    let root = std::env::temp_dir().join(format!("xp-browse-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(root.join("box")).unwrap();
    // Names as old Arabic sites wrote them, in Windows-1256.
    for name in [&b"shown"[..], b"\xd5\xe6\xd1\xc9.jpg", b".\xe3\xce\xdd\xed"] {
        fs::write(root.join("box").join(OsStr::from_bytes(name)), b"").unwrap();
    }
    let home = fs::File::open(&root).unwrap();
    let mut ask = browse("", 1, 5);
    for (hidden, unlisted) in [(true, 2), (false, 1)] {
        ask["showHidden"] = json!(hidden);
        let view = run(&home, 10, &ask).unwrap();
        assert_eq!(names(&view), ["shown"]);
        assert_eq!(
            (&view["total"], &view["unlisted"]),
            (&json!(1), &json!(unlisted))
        );
    }
    fs::remove_dir_all(&root).unwrap();
}
