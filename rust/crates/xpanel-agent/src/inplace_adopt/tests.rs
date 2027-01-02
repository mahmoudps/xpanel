use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs;
use std::io;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};
use xpanel_lifecycle::inplace::model::{Host, Output, Undo};
use xpanel_lifecycle::inplace::parts::Adoption;

use super::*;
use crate::cpanel_import::{modified_utf7, subscribed_on_disk};
use crate::test_dir::TestDir;

const RUN: &str = "6f1c2a52-8f8e-4d55-9a57-0d7c1a0f4b11";
/// Who owns a file of the fake server unless a change gave it to another.
const SOURCE: (u32, u32) = (1001, 1001);
const QUARANTINE: &str = "var/lib/xpanel-inplace/quarantine";

/// A server below a temporary folder: real files, owners kept beside them, programs answered from
/// a script, filesystems overridden by path.
struct Fake {
    dir: TestDir,
    calls: RefCell<Vec<(Vec<String>, String)>>,
    answers: RefCell<Vec<(String, VecDeque<Output>)>>,
    /// By inode, so an owner follows its file through a rename.
    owners: RefCell<HashMap<u64, (u32, u32)>>,
    /// Attribute flags by inode; a file with the immutable flag refuses to move.
    flags: RefCell<HashMap<u64, u32>>,
    devices: Vec<(PathBuf, u64)>,
}

impl Fake {
    fn new() -> Self {
        let fake = Fake {
            dir: TestDir::new("inplace-adopt"),
            calls: RefCell::default(),
            answers: RefCell::default(),
            owners: RefCell::default(),
            flags: RefCell::default(),
            devices: Vec::new(),
        };
        fake.write(
            "etc/passwd",
            "root:x:0:0:root:/root:/bin/bash\nbob:x:1001:1001::/home/bob:/bin/bash\nother:x:1002:1002::/home/other:/bin/bash\n",
        );
        fake.write("etc/group", "root:x:0:\nbob:x:1001:\nother:x:1002:\n");
        fake
    }

    fn at(&self, rel: &str) -> PathBuf {
        self.dir.join(rel.trim_start_matches('/'))
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.at(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.at(rel)).unwrap()
    }

    /// Answers each run whose program and input hold `needle` with `outputs` in turn, the last
    /// one again and again.
    fn answer(&self, needle: &str, outputs: &[(i32, &str)]) {
        self.answers.borrow_mut().push((
            needle.to_owned(),
            outputs
                .iter()
                .map(|(status, text)| Output {
                    status: *status,
                    stdout: if *status == 0 {
                        text.as_bytes().to_vec()
                    } else {
                        Vec::new()
                    },
                    stderr: if *status == 0 {
                        Vec::new()
                    } else {
                        text.as_bytes().to_vec()
                    },
                })
                .collect(),
        ));
    }

    fn inputs(&self) -> Vec<String> {
        self.calls
            .borrow()
            .iter()
            .map(|(_, input)| input.clone())
            .collect()
    }

    fn owner(&self, rel: &str) -> (u32, u32) {
        let m = self.stat(&self.at(rel)).unwrap();
        (m.uid, m.gid)
    }

    fn table(&self, file: &str, edit: impl Fn(&mut Vec<Vec<String>>)) {
        let text = self.read(file);
        let mut rows: Vec<Vec<String>> = text
            .lines()
            .map(|l| l.split(':').map(str::to_owned).collect())
            .collect();
        edit(&mut rows);
        let out: String = rows.iter().map(|r| format!("{}\n", r.join(":"))).collect();
        self.write(file, &out);
    }
}

impl Host for Fake {
    fn root(&self) -> &Path {
        &self.dir
    }

    fn run(&self, argv: &[&str], input: Option<&[u8]>) -> io::Result<Output> {
        let input = String::from_utf8_lossy(input.unwrap_or_default()).into_owned();
        self.calls.borrow_mut().push((
            argv.iter().map(|a| (*a).to_owned()).collect(),
            input.clone(),
        ));
        let rename = |rows: &mut Vec<Vec<String>>, from: &str, to: &str| {
            for row in rows.iter_mut().filter(|r| r[0] == from) {
                row[0] = to.to_owned();
            }
        };
        match argv {
            ["/usr/sbin/usermod", "-l", new, old] => {
                self.table("etc/passwd", |rows| rename(rows, old, new));
            }
            ["/usr/sbin/groupmod", "-n", new, old] => {
                self.table("etc/group", |rows| rename(rows, old, new));
            }
            ["/usr/sbin/groupadd", "-g", gid, name] => self.table("etc/group", |rows| {
                rows.push(vec![
                    (*name).to_owned(),
                    "x".into(),
                    (*gid).to_owned(),
                    String::new(),
                ]);
            }),
            [
                "/usr/sbin/useradd",
                "-u",
                uid,
                "-g",
                gid,
                "-d",
                home,
                "-s",
                shell,
                "-M",
                "-N",
                name,
            ] => {
                self.table("etc/passwd", |rows| {
                    let row = [name, "x", uid, gid, "", home, shell];
                    rows.push(row.map(str::to_owned).to_vec());
                });
                self.write(&format!("var/spool/mail/{name}"), "");
            }
            ["/usr/bin/pkill", ..] => {
                return Ok(Output {
                    status: 1,
                    ..Output::default()
                });
            }
            _ => {}
        }
        let said = format!("{}\n{input}", argv.join(" "));
        let mut answers = self.answers.borrow_mut();
        Ok(answers
            .iter_mut()
            .find(|(needle, _)| said.contains(needle.as_str()))
            .and_then(|(_, outputs)| {
                if outputs.len() > 1 {
                    outputs.pop_front()
                } else {
                    outputs.front().cloned()
                }
            })
            .unwrap_or_default())
    }
}

impl Ops for Fake {
    fn stat(&self, path: &Path) -> io::Result<Meta> {
        let m = fs::symlink_metadata(path)?;
        // The real place of an entry named by its opened folder.
        let path = match (path.parent(), path.file_name()) {
            (Some(dir), Some(name)) => fs::canonicalize(dir)?.join(name),
            _ => path.to_owned(),
        };
        let (uid, gid) = self
            .owners
            .borrow()
            .get(&m.ino())
            .copied()
            .unwrap_or(SOURCE);
        let dev = self
            .devices
            .iter()
            .filter(|(p, _)| path.starts_with(p))
            .max_by_key(|(p, _)| p.as_os_str().len())
            .map_or(m.dev(), |(_, dev)| *dev);
        Ok(Meta {
            uid,
            gid,
            mode: m.mode(),
            dev,
            nlink: m.nlink(),
            size: m.size(),
        })
    }

    fn lchown(&self, path: &Path, uid: u32, gid: u32) -> io::Result<()> {
        let ino = fs::symlink_metadata(path)?.ino();
        self.owners.borrow_mut().insert(ino, (uid, gid));
        Ok(())
    }

    fn flags(&self, path: &Path) -> io::Result<u32> {
        let ino = fs::symlink_metadata(path)?.ino();
        Ok(self.flags.borrow().get(&ino).copied().unwrap_or(0))
    }

    fn set_flags(&self, path: &Path, flags: u32) -> io::Result<()> {
        let ino = fs::symlink_metadata(path)?.ino();
        self.flags.borrow_mut().insert(ino, flags);
        Ok(())
    }
}

impl Fake {
    fn flags_of(&self, rel: &str) -> u32 {
        Ops::flags(self, &self.at(rel)).unwrap()
    }
}

fn work() -> String {
    format!("/var/lib/xpanel-inplace/work/{RUN}/bob")
}

/// The job of account `bob`, adopted as `user` with `home`, and its plan with `adopt`.
fn job(fake: &Fake, panel: &str, user: &str, home: &str, adopt: Value) -> AdoptionJob {
    let plan = format!("{}/plan/plan.json", work());
    fake.write(&plan, &json!({ "adopt": adopt }).to_string());
    let job = json!({
        "plan": plan,
        "run": RUN,
        "panel": panel,
        "account": "bob",
        "user": user,
        "uid": 20001,
        "gid": 20001,
        "home": home,
        "snapshot": format!("/var/backups/xpanel-inplace/{RUN}/accounts/bob"),
        "work": work(),
    });
    fake.write("job.json", &job.to_string());
    load_job(fake, Path::new("/job.json")).unwrap()
}

fn changes(fake: &Fake, job: &AdoptionJob) -> Vec<Adoption> {
    serde_json::from_value(list(fake, job).unwrap()["changes"].clone()).unwrap()
}

fn run_all(fake: &Fake, job: &AdoptionJob) -> Vec<Adoption> {
    let changes = changes(fake, job);
    for change in &changes {
        run_change(fake, job, &change.name).unwrap();
    }
    changes
}

/// What the engine and this program do to put a run's changes back, newest first: the renames
/// back and the adoption's own undo. Identity files and owners come from the snapshot.
fn undo_all(fake: &Fake, job: &AdoptionJob, changes: &[Adoption]) {
    for change in changes.iter().rev() {
        match &change.undo {
            Undo::Rename { from, to } if fake.path(to).exists() => {
                fs::rename(fake.path(to), fake.path(from)).unwrap();
            }
            Undo::Adoption { .. } => {
                undo_change(fake, job, &change.name).unwrap();
            }
            _ => {}
        }
    }
}

/// Every entry below `dir`, relative to it: folders, files with their bytes, links with their
/// targets.
fn tree(dir: &Path) -> BTreeMap<String, String> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
        for entry in fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            let rel = path
                .strip_prefix(base)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let m = fs::symlink_metadata(&path).unwrap();
            if m.file_type().is_symlink() {
                out.insert(
                    rel,
                    format!("link {}", fs::read_link(&path).unwrap().display()),
                );
            } else if m.is_dir() {
                out.insert(rel, "folder".into());
                walk(base, &path, out);
            } else {
                out.insert(
                    rel,
                    format!(
                        "file {}",
                        String::from_utf8_lossy(&fs::read(&path).unwrap())
                    ),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, &mut out);
    out
}

fn home_world(fake: &Fake) {
    fake.write("home/bob/public_html/index.php", "<?php echo 1;");
    fake.write(
        "home/bob/public_html/wp-config.php",
        "define('DB_NAME', 'bob_wp');",
    );
    fake.write("home/bob/.cpanel/datastore/cache", "old panel cache");
    fake.write("home/bob/old-name.txt", "renamed by the reader");
    fake.write(
        "home/bob/etc/php.ini",
        "include_path=/home/bob/php:/home/bobby/php\n",
    );
    fake.write("home/bob/theirs.txt", "another user's file");
    fake.write(
        "home/bob/shared.txt",
        "another user's file in the account's group",
    );
    fake.write("srv/outside/secret.txt", "outside the home");
    symlink(
        fake.at("srv/outside"),
        fake.at("home/bob/public_html/outside"),
    )
    .unwrap();
    fake.write(
        &format!("{}/plan/wp-config.php", work()),
        "define('DB_NAME', 'bob2_wp'); // in /home/bob/public_html",
    );
    fake.lchown(&fake.at("home/bob/theirs.txt"), 1002, 1002)
        .unwrap();
    fake.lchown(&fake.at("home/bob/shared.txt"), 1002, 1001)
        .unwrap();
}

fn home_adopt() -> Value {
    json!({
        "home": "/home/bob",
        "homeTarget": "/home/bob2",
        "owners": { "uid": 1001, "gid": 1001 },
        "edits": [
            { "action": "rewrite", "path": "/home/bob/public_html/wp-config.php",
              "sidecar": format!("{}/plan/wp-config.php", work()) },
            { "action": "trash", "path": "/home/bob/.cpanel" },
            { "action": "rename", "path": "/home/bob/old-name.txt", "to": "/home/bob/new-name.txt" },
            { "action": "skip", "path": "/home/bob/.cagefs" }
        ],
        // The reader names a file it gave new bytes for here too, when it names the old home.
        "textRewrites": ["/home/bob/etc/php.ini", "/home/bob/public_html/wp-config.php"]
    })
}

#[test]
fn an_account_is_renamed_renumbered_and_edited_with_every_other_byte_kept() {
    let fake = Fake::new();
    home_world(&fake);
    let config = fake.at("home/bob/public_html/wp-config.php");
    let written = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    fs::File::options()
        .write(true)
        .open(&config)
        .unwrap()
        .set_modified(written)
        .unwrap();
    let before = tree(&fake.at("home/bob"));
    let job = job(&fake, "cpanel", "bob2", "/home/bob2", home_adopt());

    let changes = run_all(&fake, &job);

    let undos: Vec<&Undo> = changes.iter().map(|c| &c.undo).collect();
    assert_eq!(undos[0], &Undo::None);
    assert_eq!(
        undos[1],
        &Undo::Rename {
            from: "/home/bob".into(),
            to: "/home/bob2".into()
        }
    );
    assert_eq!(
        undos[2],
        &Undo::Owners {
            paths: vec!["/home/bob2".into()]
        }
    );
    assert!(
        fake.read("etc/passwd")
            .contains("\nbob2:x:20001:20001::/home/bob2:/bin/bash\n")
    );
    assert!(fake.read("etc/group").contains("\nbob2:x:20001:\n"));
    let argv: Vec<String> = fake
        .calls
        .borrow()
        .iter()
        .map(|(a, _)| a.join(" "))
        .collect();
    assert!(argv.contains(&"/usr/sbin/usermod -l bob2 bob".to_owned()));
    assert!(argv.contains(&"/usr/sbin/groupmod -n bob2 bob".to_owned()));
    assert!(!argv.iter().any(|a| a.contains("usermod -u")));

    // Every byte stays but the edits: the rewrite, the home path, the rename and the Trash.
    let mut expected = before.clone();
    expected.insert(
        "public_html/wp-config.php".into(),
        "file define('DB_NAME', 'bob2_wp'); // in /home/bob2/public_html".into(),
    );
    expected.insert(
        "etc/php.ini".into(),
        "file include_path=/home/bob2/php:/home/bobby/php\n".into(),
    );
    let moved = expected.remove("old-name.txt").unwrap();
    expected.insert("new-name.txt".into(), moved);
    let trash = fs::read_dir(fake.at("home/bob2/.trash"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned());
    let (mut item, mut meta) = (String::new(), String::new());
    for name in trash {
        if name.ends_with(".item") {
            item = name
        } else {
            meta = name
        }
    }
    for (rel, kind) in before.iter().filter(|(rel, _)| rel.starts_with(".cpanel")) {
        expected.remove(rel);
        expected.insert(
            rel.replacen(".cpanel", &format!(".trash/{item}"), 1),
            kind.clone(),
        );
    }
    expected.insert(".trash".into(), "folder".into());
    let mut after = tree(&fake.at("home/bob2"));
    let meta_text = after.remove(&format!(".trash/{meta}")).unwrap();
    assert!(meta_text.contains("\"originalPath\":\".cpanel\""));
    assert_eq!(after, expected);
    assert!(!fake.at("home/bob").exists());

    // The rewrite kept its mtime; its old bytes are in the snapshot, readable by root only.
    let config = fake.at("home/bob2/public_html/wp-config.php");
    assert_eq!(fs::metadata(&config).unwrap().modified().unwrap(), written);
    let saved = fake.at(&format!(
        "var/backups/xpanel-inplace/{RUN}/accounts/bob/files/home/bob2/public_html/wp-config.php"
    ));
    assert_eq!(
        fs::read_to_string(&saved).unwrap(),
        "define('DB_NAME', 'bob_wp');"
    );
    assert_eq!(
        fs::metadata(&saved).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // The old uid is the new one everywhere below the home; another user's file stays theirs,
    // and the account's own group follows it; nothing behind the link out of the home changed.
    assert_eq!(
        fake.owner("home/bob2/public_html/index.php"),
        (20001, 20001)
    );
    assert_eq!(fake.owner("home/bob2"), (20001, 20001));
    assert_eq!(fake.owner("home/bob2/theirs.txt"), (1002, 1002));
    assert_eq!(fake.owner("home/bob2/shared.txt"), (1002, 20001));
    assert_eq!(fake.owner("srv/outside/secret.txt"), SOURCE);
    assert_eq!(fake.read("srv/outside/secret.txt"), "outside the home");

    // A resumed run makes every change again and changes nothing more.
    let calls = fake.calls.borrow().len();
    for change in &changes {
        run_change(&fake, &job, &change.name).unwrap();
    }
    assert_eq!(tree(&fake.at("home/bob2")).len(), after.len() + 1);
    assert_eq!(
        fs::read_to_string(&config).unwrap(),
        "define('DB_NAME', 'bob2_wp'); // in /home/bob2/public_html"
    );
    assert!(
        fake.calls.borrow()[calls..]
            .iter()
            .all(|(a, _)| !a[0].contains("usermod"))
    );
    // The list is decided once.
    assert_eq!(list(&fake, &job).unwrap(), list(&fake, &job).unwrap());
}

#[test]
fn a_link_root_made_to_a_file_of_the_account_becomes_the_account_s() {
    let fake = Fake::new();
    home_world(&fake);
    for (link, to) in [
        ("by-root", "index.php"),
        ("absolute", "/home/bob/public_html/index.php"),
        ("to-theirs", "../theirs.txt"),
    ] {
        let rel = format!("home/bob/public_html/{link}");
        symlink(to, fake.at(&rel)).unwrap();
        fake.lchown(&fake.at(&rel), 0, 0).unwrap();
    }
    let job = job(&fake, "cpanel", "bob2", "/home/bob2", home_adopt());
    run_all(&fake, &job);
    let owner = |link: &str| fake.owner(&format!("home/bob2/public_html/{link}"));
    assert_eq!(owner("by-root"), (20001, 20001));
    assert_eq!(owner("absolute"), (20001, 20001));
    assert_eq!(owner("to-theirs"), (0, 0));
}

#[test]
fn a_login_of_a_shared_group_gets_a_group_of_its_own_on_every_file_it_owns() {
    let fake = Fake::new();
    home_world(&fake);
    // Plesk: the login's group holds every site's login, and the web server's group is on the
    // home and the document roots.
    fake.write("etc/group", "root:x:0:\npsacln:x:1001:\npsaserv:x:1002:\n");
    for rel in ["home/bob", "home/bob/public_html"] {
        fake.lchown(&fake.at(rel), 1001, 1002).unwrap();
    }
    let job = job(&fake, "plesk", "bob2", "/home/bob2", home_adopt());
    run_all(&fake, &job);
    assert_eq!(
        fake.read("etc/group"),
        "root:x:0:\npsacln:x:1001:\npsaserv:x:1002:\nbob2:x:20001:\n"
    );
    for rel in ["", "/public_html", "/public_html/index.php"] {
        assert_eq!(
            fake.owner(&format!("home/bob2{rel}")),
            (20001, 20001),
            "{rel}"
        );
    }
    // Another login's file stays theirs, in the shared group too.
    assert_eq!(fake.owner("home/bob2/theirs.txt"), (1002, 1002));
    assert_eq!(fake.owner("home/bob2/shared.txt"), (1002, 1001));
}

/// aaPanel: every site belongs to one login and the web server serves the whole folder, which
/// becomes one folder of a home of the account's own.
#[test]
fn a_site_of_a_shared_login_gets_a_login_and_a_home_around_its_folder() {
    let fake = Fake::new();
    let passwd = "root:x:0:0:root:/root:/bin/bash\nwww:x:1001:1001::/home/www:/sbin/nologin\n";
    fake.write("etc/passwd", passwd);
    fake.write("etc/group", "root:x:0:\nwww:x:1001:\n");
    fs::create_dir(fake.at("home")).unwrap();
    let site = "www/wwwroot/bob.example";
    fake.write(
        &format!("{site}/index.php"),
        "<?php // /www/wwwroot/bob.example/up",
    );
    fake.write(&format!("{site}/up/a.txt"), "a");
    fake.write(
        "www/wwwroot/ann.example/index.php",
        "another site of the login",
    );
    let sidecar = format!("{}/plan/files/1", work());
    fake.write(&sidecar, "ann:hash\n");
    let before = tree(&fake.at("www"));
    let adopt = json!({
        "home": format!("/{site}"),
        "owners": { "uid": 1001, "gid": 1001 },
        "homeTarget": "/home/bobexample",
        "place": "public_html",
        "textRewrites": [format!("/{site}/index.php")],
        "edits": [{
            "path": "/home/bobexample/.htpasswds/passwd", "action": "rewrite",
            "sidecar": sidecar, "mode": 0o640, "reason": "created",
        }],
    });
    let mut job = job(&fake, "aapanel", "bobexample", "/home/bobexample", adopt);
    job.shared_login = Some("www".into());
    let changes = run_all(&fake, &job);

    let own = "bobexample:x:20001:20001::/home/bobexample:/sbin/nologin\n";
    assert_eq!(fake.read("etc/passwd"), format!("{passwd}{own}"));
    assert_eq!(
        fake.read("etc/group"),
        "root:x:0:\nwww:x:1001:\nbobexample:x:20001:\n"
    );
    assert!(!fake.at("var/spool/mail/bobexample").exists());
    let stopped = |c: &(Vec<String>, String)| c.0[0].ends_with("pkill");
    assert!(
        !fake.calls.borrow().iter().any(stopped),
        "the programs of the login are those of every site"
    );
    let home = "home/bobexample";
    assert_eq!(
        fake.read(&format!("{home}/public_html/index.php")),
        "<?php // /home/bobexample/public_html/up"
    );
    assert_eq!(
        fake.read(&format!("{home}/.htpasswds/passwd")),
        "ann:hash\n"
    );
    for path in ["", "/public_html", "/public_html/up/a.txt", "/.htpasswds"] {
        let owner = fake.owner(&format!("{home}{path}"));
        assert_eq!(owner, (20001, 20001), "{path}");
    }
    assert!(!fake.at(site).exists());
    assert_eq!(fake.owner("www/wwwroot/ann.example/index.php"), SOURCE);

    undo_all(&fake, &job, &changes);
    assert_eq!(tree(&fake.at("www")), before);
    assert!(!fake.at(home).exists(), "{:?}", tree(&fake.at("home")));

    // A folder that has the home's name already is somebody's.
    fake.write("etc/passwd", passwd);
    fake.write("etc/group", "root:x:0:\nwww:x:1001:\n");
    fake.write(&format!("{home}/notes.txt"), "the operator's");
    fs::remove_file(fake.at(&format!("{}/changes.json", work()))).unwrap();
    let refused = list(&fake, &job).unwrap_err();
    assert!(
        refused.message.contains("already exists"),
        "{}",
        refused.message
    );
}

/// aaPanel: a mail domain without a site has no folder but that of its mail, which no visitor may
/// ever get to.
#[test]
fn the_folder_of_a_mail_domain_becomes_that_of_the_mail_in_a_new_home() {
    let fake = Fake::new();
    let passwd = "root:x:0:0:root:/root:/bin/bash\nvmail:x:150:8::/www/vmail:/sbin/nologin\n";
    fake.write("etc/passwd", passwd);
    fake.write("etc/group", "root:x:0:\nmail:x:8:\n");
    fs::create_dir(fake.at("home")).unwrap();
    let store = "www/vmail/post.example";
    fake.write(&format!("{store}/info/cur/1"), "Subject: hi\n");
    fake.write(&format!("{store}/info/dovecot-uidlist"), "3 V1 N2\n");
    fake.write("www/vmail/shop.example/info/cur/1", "of another domain");
    for path in [
        "",
        "/info",
        "/info/cur",
        "/info/cur/1",
        "/info/dovecot-uidlist",
    ] {
        fake.lchown(&fake.at(&format!("{store}{path}")), 150, 8)
            .unwrap();
    }
    let before = tree(&fake.at("www"));
    let mut adopt = json!({
        "home": format!("/{store}"),
        "owners": { "uid": 150, "gid": 8 },
        "homeTarget": "/home/postexample",
        "place": "mail/post.example",
        "maildirs": [{ "address": "info@post.example", "path": format!("/{store}/info") }],
    });
    let mut own = job(
        &fake,
        "aapanel",
        "postexample",
        "/home/postexample",
        adopt.clone(),
    );
    own.shared_login = Some("vmail".into());
    let changes = run_all(&fake, &own);
    let home = "home/postexample";
    assert_eq!(
        fake.read(&format!("{home}/mail/post.example/info/cur/1")),
        "Subject: hi\n"
    );
    for path in [
        "",
        "/mail",
        "/mail/post.example",
        "/mail/post.example/info/cur/1",
    ] {
        let owner = fake.owner(&format!("{home}{path}"));
        assert_eq!(owner, (20001, 20001), "{path}");
    }
    assert!(!fake.at(&format!("{home}/public_html")).exists());
    assert!(!fake.at(store).exists());

    undo_all(&fake, &own, &changes);
    assert_eq!(tree(&fake.at("www")), before);
    assert!(!fake.at(home).exists(), "{:?}", tree(&fake.at("home")));

    // The files of any other user of the system are nobody's to take.
    for outside in ["../mail", "/mail", "mail/../../x", "", "public_html"] {
        adopt["place"] = json!(outside);
        fs::remove_file(fake.at(&format!("{}/changes.json", work()))).ok();
        let mut own = job(
            &fake,
            "aapanel",
            "postexample",
            "/home/postexample",
            adopt.clone(),
        );
        own.shared_login = Some("vmail".into());
        assert!(list(&fake, &own).is_err(), "{outside}");
    }
}

#[test]
fn the_adoption_s_own_undo_puts_every_edit_back() {
    let fake = Fake::new();
    home_world(&fake);
    let before = tree(&fake.at("home/bob"));
    let job = job(&fake, "cpanel", "bob2", "/home/bob2", home_adopt());
    let changes = run_all(&fake, &job);
    undo_all(&fake, &job, &changes);
    assert_eq!(tree(&fake.at("home/bob")), before);
    let identity = changes.iter().find(|c| c.name == "identity").unwrap();
    assert_eq!(
        undo_change(&fake, &job, &identity.name).unwrap_err().code,
        ErrorCode::Validation
    );
}

#[test]
fn a_page_leaves_its_folder_before_that_goes_to_the_trash_and_comes_back() {
    let fake = Fake::new();
    home_world(&fake);
    let pages = "home/bob/pages";
    fake.write(&format!("{pages}/404.html"), "see /home/bob/docs");
    fake.write(&format!("{pages}/50x.html"), "the old panel's");
    let before = tree(&fake.at("home/bob"));
    let mut adopt = home_adopt();
    let edits = adopt["edits"].as_array_mut().unwrap();
    edits.insert(
        0,
        json!({ "action": "rename", "path": "/home/bob/pages/404.html", "to": "/home/bob/public_html/error/404.html" }),
    );
    edits.push(json!({ "action": "trash", "path": "/home/bob/pages" }));
    let rewrites = adopt["textRewrites"].as_array_mut().unwrap();
    rewrites.push(json!("/home/bob/pages/404.html"));
    let job = job(&fake, "hestia", "bob2", "/home/bob2", adopt);
    let changes = run_all(&fake, &job);
    let page = "home/bob2/public_html/error/404.html";
    assert_eq!(fake.read(page), "see /home/bob2/docs");
    for made in [page, "home/bob2/public_html/error"] {
        assert_eq!(fake.owner(made), (20001, 20001), "{made}");
    }
    assert!(!fake.at("home/bob2/pages").exists());
    undo_all(&fake, &job, &changes);
    assert_eq!(tree(&fake.at("home/bob")), before);
}

#[test]
fn a_home_on_another_filesystem_than_its_target_is_refused_before_any_change() {
    let mut fake = Fake::new();
    fake.write("var/www/vhosts/bob/httpdocs/index.php", "<?php echo 1;");
    fake.devices.push((fake.at("var/www"), 7));
    let before = tree(&fake.dir);
    let job = job(
        &fake,
        "plesk",
        "bob2",
        "/home/bob2",
        json!({ "home": "/var/www/vhosts/bob", "owners": { "uid": 1001, "gid": 1001 } }),
    );
    let before = {
        let mut b = before;
        b.extend(
            tree(&fake.dir)
                .into_iter()
                .filter(|(k, _)| k.starts_with("var/lib") || k == "job.json"),
        );
        b
    };
    let err = list(&fake, &job).unwrap_err();
    assert_eq!(err.code, ErrorCode::PreconditionFailed);
    assert!(
        err.message.contains("different filesystems"),
        "{}",
        err.message
    );
    assert_eq!(tree(&fake.dir), before);
    assert!(fake.calls.borrow().is_empty());
}

#[test]
fn a_maildir_moves_home_with_its_arabic_folder_in_modified_utf7_and_its_uids_kept() {
    let fake = Fake::new();
    fake.write("home/bob/public_html/index.php", "<?php echo 1;");
    let maildir = "var/qmail/mailnames/a.test/info/Maildir";
    let files = [
        ("cur/1:2,S", "message one"),
        ("new/2", "message two"),
        (".مرحبا/cur/3:2,S", "message three"),
        (".مرحبا/dovecot.index.cache", "cache"),
        (".Sent/cur/4:2,S", "message four"),
        ("dovecot-uidlist", "3 V1700000000 N5\n"),
        ("dovecot-uidvalidity.6553f100", ""),
        ("dovecot-keywords", "0 $Forwarded\n"),
        ("dovecot.index", "index"),
        ("dovecot.index.log", "log"),
        ("maildirsize", "0S\n"),
        ("subscriptions", "Sent\nمرحبا\n"),
    ];
    for (rel, text) in files {
        fake.write(&format!("{maildir}/{rel}"), text);
    }
    fs::create_dir_all(fake.at(&format!("{maildir}/tmp"))).unwrap();
    fs::set_permissions(
        fake.at(&format!("{maildir}/cur")),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    fake.write(&format!("{maildir}/sieve/ten.sieve"), "keep;");
    let filter = "home/bob/mail/a.test/info/.dovecot.sieve";
    std::os::unix::fs::symlink(
        "sieve/ten.sieve",
        fake.at(&format!("{maildir}/.dovecot.sieve")),
    )
    .unwrap();
    // The mail is that of a user all mailboxes share.
    for path in ["", "/new", "/.Sent", "/.Sent/cur"] {
        fake.lchown(&fake.at(&format!("{maildir}{path}")), 30, 31)
            .unwrap();
    }
    let before = tree(&fake.at(maildir));
    let job = job(
        &fake,
        "plesk",
        "bob",
        "/home/bob",
        json!({
            "home": "/home/bob",
            "owners": { "uid": 1001, "gid": 1001 },
            "maildirs": [{ "address": "info@a.test", "path": format!("/{maildir}") }]
        }),
    );

    let changes = run_all(&fake, &job);

    let target = fake.at("home/bob/mail/a.test/info");
    let arabic = format!(".{}", modified_utf7("مرحبا"));
    assert_eq!(arabic, ".&BkUGMQYtBigGJw-");
    assert_eq!(
        fs::read_to_string(target.join(&arabic).join("cur/3:2,S")).unwrap(),
        "message three"
    );
    assert!(!target.join(".مرحبا").exists());
    assert_eq!(
        fs::read_to_string(target.join("subscriptions")).unwrap(),
        subscribed_on_disk("Sent\nمرحبا\n")
    );
    assert_eq!(
        fs::read_to_string(target.join("subscriptions")).unwrap(),
        format!("Sent\n{}\n", &arabic[1..])
    );
    assert_eq!(
        fs::read_to_string(target.join("dovecot-uidlist")).unwrap(),
        "3 V1700000000 N5\n"
    );
    assert!(target.join("dovecot-uidvalidity.6553f100").exists());
    assert!(target.join("dovecot-keywords").exists());
    for rebuilt in ["dovecot.index", "dovecot.index.log", "maildirsize"] {
        assert!(!target.join(rebuilt).exists(), "{rebuilt}");
        assert!(
            fake.at(&format!(
                "{QUARANTINE}/{RUN}/home/bob/mail/a.test/info/{rebuilt}"
            ))
            .exists()
        );
    }
    assert!(
        fake.at(&format!(
            "{QUARANTINE}/{RUN}/home/bob/mail/a.test/info/.مرحبا/dovecot.index.cache"
        ))
        .exists()
    );
    assert!(!fake.at(maildir).exists());
    assert_eq!(
        fs::metadata(target.join("cur"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        fake.owner("home/bob/mail/a.test/info/cur/1:2,S"),
        (20001, 20001)
    );
    assert_eq!(fake.owner("home/bob/mail"), (20001, 20001));
    assert!(changes.iter().any(|c| matches!(&c.undo, Undo::Rename { from, to }
        if from == Path::new(&format!("/{maildir}")) && to == Path::new("/home/bob/mail/a.test/info"))));

    // The filter runs on until xPanel writes its own in its place, and that one goes again.
    assert_eq!(fake.read(filter), "keep;");
    fs::remove_file(fake.at(filter)).unwrap();

    // Put back: the Maildir lies where it was, with its UTF-8 folder, indexes and modes. The
    // indexes Dovecot made since are set aside, those it had none of too.
    fake.write("home/bob/mail/a.test/info/dovecot.index.log", "new log");
    fake.write("home/bob/mail/a.test/info/dovecot.list.index.log", "new");
    fake.write("home/bob/mail/a.test/info/xapian-indexes/db", "new");
    fake.write("home/bob/mail/a.test/info/.Sent/dovecot.index.cache", "new");
    // So does the mail that came since, and the old mail server can read it.
    let came = ["new/9", ".New/cur/1", ".Sent/cur/5"];
    for rel in ["new/9", ".New/cur/1", ".New/cur", ".New", ".Sent/cur/5"] {
        let path = format!("home/bob/mail/a.test/info/{rel}");
        if came.contains(&rel) {
            fake.write(&path, "came since");
        }
        fake.lchown(&fake.at(&path), 20001, 20001).unwrap();
    }
    undo_all(&fake, &job, &changes);
    for rel in ["new/9", ".New", ".New/cur", ".New/cur/1", ".Sent/cur/5"] {
        assert_eq!(fake.owner(&format!("{maildir}/{rel}")), (30, 31), "{rel}");
    }
    fs::remove_dir_all(fake.at(&format!("{maildir}/.New"))).unwrap();
    for rel in ["new/9", ".Sent/cur/5"] {
        assert_eq!(fake.read(&format!("{maildir}/{rel}")), "came since");
        fs::remove_file(fake.at(&format!("{maildir}/{rel}"))).unwrap();
    }
    assert_eq!(
        fake.read(&format!(
            "{QUARANTINE}/{RUN}.replaced/home/bob/mail/a.test/info/dovecot.index.log"
        )),
        "new log"
    );
    assert_eq!(tree(&fake.at(maildir)), before);
    assert_eq!(
        fs::metadata(fake.at(&format!("{maildir}/cur")))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o755
    );
    assert!(!fake.at("home/bob/mail").exists());
}

/// One database `bob_wp` with two tables, one named with a backtick, a view, a procedure, a
/// trigger and a grant, moved to `bob2_wp`.
fn database_world(fake: &Fake) -> AdoptionJob {
    fake.write("usr/bin/mariadb", "");
    fake.write("home/bob/public_html/index.php", "<?php echo 1;");
    fake.answer(
        "DEFAULT_CHARACTER_SET_NAME",
        &[(
            0,
            "schema\tutf8mb4\tutf8mb4_unicode_ci\n\
                table\twp_posts\tBASE TABLE\t16384\t3\n\
                table\twe`ird\tBASE TABLE\t100\t1\n\
                table\tv_posts\tVIEW\t0\t0\n\
                routine\tPROCEDURE\tcount_posts\n\
                trigger\tbump\n\
                grantee\tbob_wp\tlocalhost\n",
        )],
    );
    fake.answer(
        "SHOW CREATE",
        &[(0, "v_posts\tCREATE ALGORITHM=UNDEFINED DEFINER=`bob`@`localhost` SQL SECURITY DEFINER VIEW `v_posts` AS select `bob_wp`.`wp_posts`.`ID` AS `ID` from `bob_wp`.`wp_posts`\tutf8mb4\tutf8mb4_unicode_ci\n\
                count_posts\tSTRICT_TRANS_TABLES\tCREATE DEFINER=`bob`@`localhost` PROCEDURE `count_posts`()\\nBEGIN\\n  SELECT COUNT(*) FROM wp_posts;\\nEND\tutf8mb4\tutf8mb4_unicode_ci\tutf8mb4_unicode_ci\n\
                bump\tSTRICT_TRANS_TABLES\tCREATE DEFINER=`bob`@`localhost` TRIGGER `bump` BEFORE INSERT ON `wp_posts` FOR EACH ROW SET NEW.ID = NEW.ID\tutf8mb4\tutf8mb4_unicode_ci\tutf8mb4_unicode_ci\t2026-01-01\n")],
    );
    fake.answer(
        "SHOW GRANTS",
        &[(0, "GRANT USAGE ON *.* TO `bob_wp`@`localhost`\nGRANT ALL PRIVILEGES ON `bob\\\\_wp`.* TO `bob_wp`@`localhost`\n")],
    );
    fake.answer("SELECT COUNT(*) FROM `bob_wp`.", &[(0, "3\n1\n")]);
    fake.answer(
        "TABLE_SCHEMA = 'bob2_wp' AND TABLE_TYPE <> 'VIEW';",
        &[(0, "2\n3\n1\n")],
    );
    job(
        fake,
        "cpanel",
        "bob",
        "/home/bob",
        json!({
            "home": "/home/bob",
            "owners": { "uid": 1001, "gid": 1001 },
            "databases": [{ "name": "bob_wp", "engine": "mariadb", "newName": "bob2_wp" }]
        }),
    )
}

const FRESH: &str = "schema\tbob_wp\ntable\tbob_wp\twe`ird\ntable\tbob_wp\twp_posts\n";
const MOVED: &str =
    "schema\tbob_wp\nschema\tbob2_wp\ntable\tbob2_wp\twe`ird\ntable\tbob2_wp\twp_posts\n";
const BACK: &str =
    "schema\tbob_wp\nschema\tbob2_wp\ntable\tbob_wp\twe`ird\ntable\tbob_wp\twp_posts\n";
const STATE: &str = "TABLE_TYPE <> 'VIEW' ORDER BY TABLE_NAME";

/// The index of the first client input after `from` that holds `needle`.
fn after(inputs: &[String], from: usize, needle: &str) -> usize {
    inputs[from..]
        .iter()
        .position(|i| i.contains(needle))
        .map(|at| at + from)
        .unwrap_or_else(|| panic!("no input holds {needle:?} after {from}: {inputs:#?}"))
}

#[test]
fn a_database_moves_by_rename_table_in_order_and_its_undo_is_journaled() {
    let fake = Fake::new();
    let job = database_world(&fake);
    fake.answer(STATE, &[(0, FRESH), (0, MOVED)]);
    let changes = changes(&fake, &job);
    let database = changes
        .iter()
        .find(|c| c.name == "database bob_wp")
        .unwrap();
    let Undo::Database(moved) = &database.undo else {
        panic!("{:?}", database.undo);
    };
    assert_eq!(
        (moved.from.as_str(), moved.to.as_str()),
        ("bob_wp", "bob2_wp")
    );
    assert_eq!(
        (moved.charset.as_str(), moved.collation.as_str()),
        ("utf8mb4", "utf8mb4_unicode_ci")
    );
    assert_eq!(moved.tables, ["wp_posts", "we`ird"]);
    let definitions = &moved.definitions;
    assert_eq!(definitions.len(), 3);
    assert!(
        definitions[0]
            .text
            .starts_with("CREATE DEFINER=`bob`@`localhost` PROCEDURE `count_posts`()\nBEGIN")
    );
    assert_eq!(
        definitions[0].sql_mode.as_deref(),
        Some("STRICT_TRANS_TABLES")
    );
    assert!(
        definitions[1]
            .text
            .starts_with("CREATE ALGORITHM=UNDEFINED DEFINER=`bob`@`localhost`")
    );
    assert!(definitions[2].text.contains("TRIGGER `bump`"));
    assert_eq!(
        moved.grants,
        ["GRANT ALL PRIVILEGES ON `bob\\_wp`.* TO `bob_wp`@`localhost`"]
    );
    assert_eq!(moved.grantees.len(), 1);
    let listed = fake.calls.borrow().len();

    run_change(&fake, &job, &database.name).unwrap();

    let inputs = fake.inputs();
    let mut at = after(&inputs, listed, "DEFAULT_CHARACTER_SET_NAME");
    for needle in [
        "SELECT COUNT(*) FROM `bob_wp`.`wp_posts`;\nSELECT COUNT(*) FROM `bob_wp`.`we``ird`;",
        "CREATE DATABASE IF NOT EXISTS `bob2_wp` CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;",
        "CREATE USER IF NOT EXISTS 'bob2_wp.definer'@'localhost'",
        "DROP TRIGGER IF EXISTS `bob_wp`.`bump`;",
        "RENAME TABLE `bob_wp`.`we``ird` TO `bob2_wp`.`we``ird`, `bob_wp`.`wp_posts` TO `bob2_wp`.`wp_posts`;",
        "USE `bob2_wp`;\nDELIMITER $xpanel_move$\nDROP PROCEDURE IF EXISTS `count_posts`$xpanel_move$\nCREATE DEFINER=`bob2_wp.definer`@`localhost` PROCEDURE",
        "CREATE OR REPLACE ALGORITHM=UNDEFINED DEFINER=`bob2_wp.definer`@`localhost` SQL SECURITY DEFINER VIEW `v_posts` AS select `bob2_wp`.`wp_posts`.`ID` AS `ID` from `bob2_wp`.`wp_posts`",
        "CREATE DEFINER=`bob2_wp.definer`@`localhost` TRIGGER `bump`",
        "GRANT ALL PRIVILEGES ON `bob2\\_wp`.* TO `bob_wp`@`localhost`;\nDELETE FROM mysql.db WHERE Db IN ('bob_wp', 'bob\\\\_wp') AND User = 'bob_wp' AND Host = 'localhost';",
        "SELECT COUNT(*) FROM `bob2_wp`.`wp_posts`;",
        "DROP DATABASE IF EXISTS `bob_wp`;",
    ] {
        at = after(&inputs, at, needle);
    }
    assert!(
        inputs
            .iter()
            .all(|i| !i.contains("mysqldump") && !i.contains("DROP DATABASE IF EXISTS `bob2_wp`"))
    );

    // Run again once the old database is gone, it changes nothing.
    fake.answers
        .borrow_mut()
        .retain(|(needle, _)| needle != STATE);
    fake.answer(STATE, &[(0, "schema\tbob2_wp\ntable\tbob2_wp\twe`ird\n")]);
    let done = fake.calls.borrow().len();
    run_change(&fake, &job, &database.name).unwrap();
    assert_eq!(fake.calls.borrow().len(), done + 1);
}

#[test]
fn a_failed_database_move_is_put_back_in_reverse_order() {
    let fake = Fake::new();
    let job = database_world(&fake);
    fake.answer(STATE, &[(0, FRESH), (0, MOVED), (0, BACK)]);
    fake.answer(
        "CREATE OR REPLACE ALGORITHM=UNDEFINED DEFINER=`bob2_wp.definer`",
        &[(1, "ERROR 1146 (42S02): Table doesn't exist")],
    );
    let listed = {
        changes(&fake, &job);
        fake.calls.borrow().len()
    };

    let err = run_change(&fake, &job, "database bob_wp").unwrap_err();
    assert!(err.message.contains("ERROR 1146"), "{}", err.message);

    let inputs = fake.inputs();
    let failed = after(
        &inputs,
        listed,
        "CREATE OR REPLACE ALGORITHM=UNDEFINED DEFINER=`bob2_wp.definer`",
    );
    let mut at = failed;
    for needle in [
        "CREATE DATABASE IF NOT EXISTS `bob_wp` CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;",
        "DROP TRIGGER IF EXISTS `bob2_wp`.`bump`;",
        "RENAME TABLE `bob2_wp`.`wp_posts` TO `bob_wp`.`wp_posts`, `bob2_wp`.`we``ird` TO `bob_wp`.`we``ird`;",
        "USE `bob_wp`;\nDELIMITER $xpanel_move$\nDROP PROCEDURE IF EXISTS `count_posts`$xpanel_move$\nCREATE DEFINER=`bob`@`localhost` PROCEDURE",
        "CREATE OR REPLACE ALGORITHM=UNDEFINED DEFINER=`bob`@`localhost`",
        "CREATE DEFINER=`bob`@`localhost` TRIGGER `bump`",
        "GRANT ALL PRIVILEGES ON `bob\\_wp`.* TO `bob_wp`@`localhost`;\nDELETE FROM mysql.db WHERE Db IN ('bob2_wp', 'bob2\\\\_wp') AND User = 'bob_wp' AND Host = 'localhost';",
        "DROP DATABASE IF EXISTS `bob2_wp`;\nDROP USER IF EXISTS 'bob2_wp.definer'@'localhost';",
    ] {
        at = after(&inputs, at, needle);
    }
    assert!(
        inputs
            .iter()
            .all(|i| !i.contains("DROP DATABASE IF EXISTS `bob_wp`"))
    );
    // The user's grant had not moved yet; only the new database's definer was granted.
    assert!(
        inputs[..failed]
            .iter()
            .all(|i| !i.contains("ON `bob2\\_wp`.* TO `bob_wp`"))
    );
}

#[test]
fn a_database_in_use_moves_under_one_lock_that_begins_before_its_triggers_go() {
    let fake = Fake::new();
    database_world(&fake);
    fake.answers
        .borrow_mut()
        .retain(|(needle, _)| !needle.starts_with("TABLE_SCHEMA = 'bob2_wp'"));
    fake.answer(
        "TABLE_SCHEMA = 'bob2_wp' AND TABLE_TYPE <> 'VIEW';",
        &[(0, "2\n")],
    );
    fake.answer(STATE, &[(0, FRESH), (0, MOVED)]);
    db::rename(&fake, "bob_wp", "bob2_wp").unwrap();
    let inputs = fake.inputs();
    let moved = after(
        &inputs,
        0,
        "LOCK TABLES `bob_wp`.`we``ird` WRITE, `bob_wp`.`wp_posts` WRITE;\n\
         DROP TRIGGER IF EXISTS `bob_wp`.`bump`;\n\
         ALTER TABLE `bob_wp`.`we``ird` RENAME TO `bob2_wp`.`we``ird`;\n\
         ALTER TABLE `bob_wp`.`wp_posts` RENAME TO `bob2_wp`.`wp_posts`;\n\
         UNLOCK TABLES;",
    );
    let at = after(&inputs, moved, "TRIGGER `bump` BEFORE INSERT");
    after(&inputs, at, "DROP USER IF EXISTS 'bob_wp.definer'");
    assert!(
        fake.calls
            .borrow()
            .iter()
            .all(|(argv, _)| argv.iter().any(|a| a.contains("lock_wait_timeout=30")))
    );
    // Nothing is left to go on with, and the same rename asked again finds it made.
    assert!(
        !fake
            .at("var/lib/xpanel/database-renames/bob_wp.json")
            .exists()
    );
    let asked = fake.inputs().len();
    fake.answer("SCHEMA_NAME IN ('bob_wp', 'bob2_wp')", &[(0, "bob2_wp\n")]);
    db::rename(&fake, "bob_wp", "bob2_wp").unwrap();
    assert_eq!(fake.inputs().len(), asked + 1);
}

#[test]
fn the_opposite_of_a_rename_that_was_cut_off_puts_the_database_back() {
    let record = "var/lib/xpanel/database-renames/bob_wp.json";
    let fake = Fake::new();
    database_world(&fake);
    db::cut_off(&fake, "bob_wp", "bob2_wp");
    fake.answer(STATE, &[(0, MOVED), (0, MOVED), (0, MOVED), (0, BACK)]);
    let begun = fake.inputs().len();
    db::rename(&fake, "bob2_wp", "bob_wp").unwrap();
    let inputs = fake.inputs();
    let moved = after(
        &inputs,
        begun,
        "`bob2_wp`.`wp_posts` TO `bob_wp`.`wp_posts`",
    );
    after(&inputs, moved, "DROP DATABASE IF EXISTS `bob2_wp`;");
    let old_goes = |i: &String| i.contains("DROP DATABASE IF EXISTS `bob_wp`");
    assert!(!inputs[begun..].iter().any(old_goes));
    assert!(!fake.at(record).exists());

    // Cut off after its last step, only its record is left: the opposite is a move of its own.
    let fake = Fake::new();
    database_world(&fake);
    db::cut_off(&fake, "bob_wp", "bob2_wp");
    fake.answer(STATE, &[(0, "schema\tbob2_wp\ntable\tbob2_wp\twp_posts\n")]);
    fake.answer("SCHEMA_NAME IN ('bob2_wp', 'bob_wp')", &[(0, "bob_wp\n")]);
    db::rename(&fake, "bob2_wp", "bob_wp").unwrap();
    assert!(!fake.at(record).exists());
}

#[test]
fn a_rename_that_cannot_have_the_tables_leaves_the_old_database_alone() {
    let fake = Fake::new();
    database_world(&fake);
    fake.answer(STATE, &[(0, FRESH), (0, BACK)]);
    fake.answer(
        "LOCK TABLES",
        &[(1, "ERROR 1205 (HY000): Lock wait timeout exceeded")],
    );
    let refused = db::rename(&fake, "bob_wp", "bob2_wp").unwrap_err();
    assert!(refused.message.contains("Lock wait"), "{}", refused.message);
    let inputs = fake.inputs();
    let failed = after(&inputs, 0, "LOCK TABLES");
    after(&inputs, failed, "DROP DATABASE IF EXISTS `bob2_wp`;");
    // Its trigger is not made again while sites write.
    assert!(
        inputs[failed + 1..]
            .iter()
            .all(|i| !i.contains("CREATE DEFINER") && !i.contains("DROP TRIGGER"))
    );
    assert!(
        !fake
            .at("var/lib/xpanel/database-renames/bob_wp.json")
            .exists()
    );
}

/// A real MariaDB or MySQL server in the container `XPANEL_TEST_DATABASE` names (docs/TESTING.md).
struct Server {
    files: Fake,
    container: String,
}

impl Host for Server {
    fn root(&self) -> &Path {
        self.files.root()
    }

    fn run(&self, argv: &[&str], input: Option<&[u8]>) -> io::Result<Output> {
        let inside = [&["/usr/bin/docker", "exec", "-i", &self.container], argv].concat();
        SystemHost.run(&inside, input)
    }
}

impl Ops for Server {
    fn stat(&self, path: &Path) -> io::Result<Meta> {
        self.files.stat(path)
    }

    fn lchown(&self, path: &Path, uid: u32, gid: u32) -> io::Result<()> {
        self.files.lchown(path, uid, gid)
    }

    fn flags(&self, path: &Path) -> io::Result<u32> {
        Ops::flags(&self.files, path)
    }

    fn set_flags(&self, path: &Path, flags: u32) -> io::Result<()> {
        self.files.set_flags(path, flags)
    }
}

impl Server {
    fn sql(&self, sql: &str) -> String {
        let out = self
            .run(&[self.client(), "-N", "--batch"], Some(sql.as_bytes()))
            .unwrap();
        assert!(out.ok(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    fn client(&self) -> &'static str {
        if self.files.at("usr/bin/mariadb").exists() {
            "/usr/bin/mariadb"
        } else {
            "/usr/bin/mysql"
        }
    }

    /// Writes rows 1, 2, 3 ... with `insert` as the site's own user until the server refuses one:
    /// the last number it acknowledged.
    fn write(&self, insert: &str) -> std::thread::JoinHandle<u64> {
        use std::io::{BufRead as _, Write as _};
        let mut site = std::process::Command::new("/usr/bin/docker")
            .args(["exec", "-i", &self.container, self.client()])
            .args(["-ubob_wp", "-pthrowaway", "-N", "--unbuffered", "bob_wp"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = site.stdin.take().unwrap();
        let insert = insert.to_owned();
        std::thread::spawn(move || {
            for n in 1.. {
                let row = insert.replace('?', &n.to_string());
                if writeln!(stdin, "{row}; SELECT {n};").is_err() {
                    break;
                }
            }
        });
        std::thread::spawn(move || {
            let read = io::BufReader::new(site.stdout.take().unwrap()).lines();
            let last = read.map(|l| l.unwrap().parse().unwrap()).last();
            site.wait().unwrap();
            last.unwrap_or(0)
        })
    }
}

/// The property a rename exists for, on a real server: every row it acknowledged is in the new
/// database, and so is what each row's trigger wrote. Not tried without a server.
#[test]
fn a_rename_keeps_every_row_a_server_in_use_acknowledged() {
    let Ok(container) = std::env::var("XPANEL_TEST_DATABASE") else {
        return;
    };
    let server = Server {
        files: Fake::new(),
        container,
    };
    let mariadb = server
        .run(&["test", "-x", "/usr/bin/mariadb"], None)
        .unwrap()
        .ok();
    let client = if mariadb {
        "usr/bin/mariadb"
    } else {
        "usr/bin/mysql"
    };
    server.files.write(client, "");
    let sequence = if mariadb {
        "CREATE SEQUENCE numbers;"
    } else {
        ""
    };
    server.sql(&format!(
        "SET GLOBAL log_bin_trust_function_creators = 1;
         DROP DATABASE IF EXISTS bob_wp; DROP DATABASE IF EXISTS bob2_wp;
         DROP USER IF EXISTS bob_wp@localhost; DROP USER IF EXISTS reader@localhost;
         CREATE DATABASE bob_wp CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci; USE bob_wp;
         CREATE TABLE orders (n INT PRIMARY KEY) ENGINE=InnoDB;
         CREATE TABLE items (n INT PRIMARY KEY, parent INT, FOREIGN KEY (parent) REFERENCES orders (n)) ENGINE=InnoDB;
         CREATE TABLE `we``ird` (n INT PRIMARY KEY) ENGINE=MyISAM;
         CREATE TABLE log (n INT) ENGINE=InnoDB; {sequence}
         CREATE TRIGGER noted AFTER INSERT ON orders FOR EACH ROW INSERT INTO log VALUES (NEW.n);
         CREATE FUNCTION twice(n INT) RETURNS INT DETERMINISTIC RETURN n * 2;
         CREATE PROCEDURE total() SELECT COUNT(*) FROM orders;
         CREATE VIEW doubled AS SELECT twice(n) AS n FROM orders;
         CREATE EVENT tidy ON SCHEDULE EVERY 1 DAY STARTS '2037-01-01 00:00:00' DO DELETE FROM log;
         CREATE USER bob_wp@localhost IDENTIFIED BY 'throwaway';
         GRANT ALL PRIVILEGES ON `bob\\_wp`.* TO bob_wp@localhost;
         CREATE USER reader@localhost IDENTIFIED BY 'throwaway';
         GRANT SELECT ON bob_wp.orders TO reader@localhost;"
    ));
    let whole = |db: &str| {
        let gone = if db == "bob_wp" { "bob2_wp" } else { "bob_wp" };
        assert_eq!(server.sql(&format!("SHOW DATABASES LIKE '{gone}';")), "");
        assert_eq!(
            server.sql(&format!(
                "SELECT GROUP_CONCAT(ROUTINE_NAME ORDER BY ROUTINE_NAME) FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = '{db}';
                 SELECT TRIGGER_NAME FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = '{db}';
                 SELECT EVENT_NAME FROM information_schema.EVENTS WHERE EVENT_SCHEMA = '{db}';
                 SELECT User FROM mysql.user WHERE User LIKE 'bob%.definer';
                 SELECT User FROM mysql.tables_priv WHERE Db = '{db}' AND Table_name = 'orders';"
            )),
            format!("total,twice\nnoted\ntidy\n{db}.definer\nreader")
        );
        let rows = server.sql(&format!(
            "SELECT COUNT(*) FROM {db}.orders; SELECT COUNT(*) FROM {db}.log;
             SELECT COUNT(*) FROM {db}.doubled; CALL {db}.total();"
        ));
        let rows: Vec<&str> = rows.lines().collect();
        assert!(rows.iter().all(|n| *n == rows[0]), "{rows:?}");
        let refused = format!("INSERT INTO {db}.items VALUES (1, 0);");
        let refused = server
            .run(&[server.client()], Some(refused.as_bytes()))
            .unwrap();
        assert!(String::from_utf8_lossy(&refused.stderr).contains("foreign key"));
    };

    let writers = [
        ("orders", server.write("INSERT INTO orders VALUES (?)")),
        (
            "`we``ird`",
            server.write("INSERT INTO `we``ird` VALUES (?)"),
        ),
    ];
    std::thread::sleep(Duration::from_secs(1));
    db::rename(&server, "bob_wp", "bob2_wp").unwrap();
    for (table, writer) in writers {
        let acknowledged = writer.join().unwrap();
        assert!(acknowledged > 10, "{table}: {acknowledged}");
        let kept = server.sql(&format!(
            "SELECT COUNT(*) FROM bob2_wp.{table} WHERE n <= {acknowledged};"
        ));
        assert_eq!(kept, acknowledged.to_string(), "{table}");
    }
    whole("bob2_wp");

    // One that was cut off after the triggers went and a table moved goes on.
    server.sql("CREATE DATABASE bob_wp CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;");
    let record = db::rename(&server, "bob2_wp", "bob_wp").unwrap_err();
    assert_eq!(record.code, ErrorCode::Conflict, "{}", record.message);
    server.sql("DROP DATABASE bob_wp;");
    db::cut_off(&server, "bob2_wp", "bob_wp");
    server.sql(
        "CREATE DATABASE bob_wp CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
         DROP TRIGGER bob2_wp.noted; ALTER TABLE bob2_wp.items RENAME TO bob_wp.items;",
    );
    let other = db::rename(&server, "bob2_wp", "bob3_wp").unwrap_err();
    assert!(
        other.message.contains("rename it to bob_wp first"),
        "{}",
        other.message
    );
    db::rename(&server, "bob2_wp", "bob_wp").unwrap();
    whole("bob_wp");

    // The opposite of one that was cut off there puts the database back.
    db::cut_off(&server, "bob_wp", "bob2_wp");
    server.sql(
        "CREATE DATABASE bob2_wp CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci;
         DROP TRIGGER bob_wp.noted; ALTER TABLE bob_wp.items RENAME TO bob2_wp.items;",
    );
    db::rename(&server, "bob2_wp", "bob_wp").unwrap();
    whole("bob_wp");

    // A query that keeps a table longer than the wait: nothing of the database changes.
    let mut long = std::process::Command::new("/usr/bin/docker")
        .args(["exec", &server.container, server.client()])
        .args(["-e", "SELECT SLEEP(45) FROM bob_wp.orders LIMIT 1"])
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_secs(1));
    let kept = db::rename(&server, "bob_wp", "bob2_wp").unwrap_err();
    assert!(
        kept.message.contains("Lock wait timeout"),
        "{}",
        kept.message
    );
    long.wait().unwrap();
    whole("bob_wp");
    server.sql("DROP DATABASE bob_wp; DROP USER bob_wp@localhost, reader@localhost, 'bob_wp.definer'@localhost;");
}

#[test]
fn a_database_that_changed_since_the_plan_is_not_moved() {
    let fake = Fake::new();
    let job = database_world(&fake);
    fake.answer(STATE, &[(0, FRESH)]);
    changes(&fake, &job);
    fake.answers
        .borrow_mut()
        .retain(|(n, _)| n != "DEFAULT_CHARACTER_SET_NAME");
    fake.answer(
        "DEFAULT_CHARACTER_SET_NAME",
        &[(0, "schema\tutf8mb4\tutf8mb4_unicode_ci\ntable\twp_posts\tBASE TABLE\t16384\t3\ntable\twe`ird\tBASE TABLE\t100\t1\ntable\tnew_table\tBASE TABLE\t0\t0\ntable\tv_posts\tVIEW\t0\t0\nroutine\tPROCEDURE\tcount_posts\ntrigger\tbump\ngrantee\tbob_wp\tlocalhost\n")],
    );
    let err = run_change(&fake, &job, "database bob_wp").unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict);
    assert!(
        fake.inputs()
            .iter()
            .all(|i| !i.contains("CREATE DATABASE") && !i.contains("RENAME TABLE"))
    );
}

#[test]
fn the_reader_s_new_file_link_and_mode_edits_are_made_and_put_back() {
    let fake = Fake::new();
    home_world(&fake);
    symlink("/home/bob/etc", fake.at("home/bob/public_html/conf")).unwrap();
    fake.write("home/bob/bin/tool", "#!/bin/sh\n");
    fs::set_permissions(
        fake.at("home/bob/bin/tool"),
        fs::Permissions::from_mode(0o4755),
    )
    .unwrap();
    fake.write(
        &format!("{}/plan/user.ini", work()),
        "memory_limit = 256M\n",
    );
    let before = tree(&fake.at("home/bob"));
    for (folder, users) in [("httpdocs/private", "ann:x\n"), ("httpdocs", "bea:x\n")] {
        fake.write(&format!("{}/plan/{folder}/passwd", work()), users);
    }
    let mut adopt = home_adopt();
    adopt["edits"] = json!([
        { "action": "rewrite", "path": "/home/bob/.htpasswds/httpdocs/private/passwd",
          "sidecar": format!("{}/plan/httpdocs/private/passwd", work()), "mode": 0o640 },
        { "action": "rewrite", "path": "/home/bob/.htpasswds/httpdocs/passwd",
          "sidecar": format!("{}/plan/httpdocs/passwd", work()), "mode": 0o640 },
        { "action": "rewrite", "path": "/home/bob/public_html/.user.ini",
          "sidecar": format!("{}/plan/user.ini", work()), "mode": 0o644, "reason": "created" },
        { "action": "rewrite", "path": "/home/bob/public_html/conf", "link": "/home/bob2/etc",
          "reason": "symlink-into-home" },
        { "action": "chmod", "path": "/home/bob/bin/tool", "mode": 0o755, "reason": "special-mode-bits" }
    ]);
    let job = job(&fake, "cpanel", "bob2", "/home/bob2", adopt);
    let changes = run_all(&fake, &job);
    let names: Vec<&str> = changes.iter().map(|c| c.name.as_str()).collect();
    for name in ["create /home/bob2/public_html/.user.ini", "edits 3"] {
        assert!(names.contains(&name), "{name} in {names:?}");
    }
    let ini = fake.at("home/bob2/public_html/.user.ini");
    assert_eq!(fs::read_to_string(&ini).unwrap(), "memory_limit = 256M\n");
    assert_eq!(
        fs::metadata(&ini).unwrap().permissions().mode() & 0o7777,
        0o644
    );
    assert_eq!(
        fake.owner("home/bob2/public_html/.user.ini"),
        (20001, 20001)
    );
    assert_eq!(
        fs::read_link(fake.at("home/bob2/public_html/conf")).unwrap(),
        Path::new("/home/bob2/etc")
    );
    // The folders of a new file are made with it, the account's own.
    let private = "home/bob2/.htpasswds/httpdocs/private";
    assert_eq!(fake.read(&format!("{private}/passwd")), "ann:x\n");
    assert_eq!(fake.owner(private), (20001, 20001));
    assert_eq!(fake.read("home/bob2/.htpasswds/httpdocs/passwd"), "bea:x\n");
    let tool = fake.at("home/bob2/bin/tool");
    assert_eq!(
        fs::metadata(&tool).unwrap().permissions().mode() & 0o7777,
        0o755
    );

    // A resumed run changes nothing more; the undo puts every byte, link and mode back.
    for change in &changes {
        run_change(&fake, &job, &change.name).unwrap();
    }
    undo_all(&fake, &job, &changes);
    assert_eq!(tree(&fake.at("home/bob")), before);
    let tool = fake.at("home/bob/bin/tool");
    assert_eq!(
        fs::metadata(&tool).unwrap().permissions().mode() & 0o7777,
        0o4755
    );

    // A mode that changed since the plan is not changed.
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o700)).unwrap();
    fs::rename(fake.at("home/bob"), fake.at("home/bob2")).unwrap();
    assert_eq!(
        run_change(&fake, &job, "edits 3").unwrap_err().code,
        ErrorCode::Conflict
    );
    // Its undo says so too, and still puts back the link beside it.
    let conf = fake.at("home/bob2/public_html/conf");
    assert_eq!(fs::read_link(&conf).unwrap(), Path::new("/home/bob2/etc"));
    let refused = undo_change(&fake, &job, "edits 3").unwrap_err();
    assert!(refused.message.contains("bin/tool"), "{}", refused.message);
    assert_eq!(fs::read_link(&conf).unwrap(), Path::new("/home/bob/etc"));
}

#[test]
fn edits_that_follow_each_other_are_one_step_of_a_bounded_size() {
    let mode = |n: usize| Action::Chmod {
        path: format!("/home/bob/{n}").into(),
        from: 0o2770,
        to: 0o770,
    };
    let folder = Action::MakeDir {
        path: "/home/bob/new".into(),
    };
    let mut actions: Vec<Action> = (0..EDITS_IN_A_STEP + 1).map(mode).collect();
    actions.push(folder.clone());
    actions.push(mode(0));

    let steps = together(actions.clone());

    let sizes: Vec<usize> = (steps.iter())
        .map(|a| match a {
            Action::Edits { edits } => edits.len(),
            _ => 0,
        })
        .collect();
    assert_eq!(sizes, [EDITS_IN_A_STEP, 1, 0, 1]);
    let same: Vec<Action> = (steps.into_iter())
        .flat_map(|a| match a {
            Action::Edits { edits } => edits,
            other => vec![other],
        })
        .collect();
    assert_eq!(same, actions);
}

#[test]
fn an_immutable_folder_goes_to_the_trash_and_comes_back_immutable() {
    // HestiaCP sets `chattr +i` on each account's `~/conf`.
    let fake = Fake::new();
    fake.write("home/bob/conf/web/site.conf", "server {}\n");
    let conf = fake.at("home/bob/conf");
    Ops::set_flags(&fake, &conf, 0x10 | 0x80000).unwrap();
    let adopt = json!({
        "home": "/home/bob",
        "homeTarget": "/home/bob",
        "owners": { "uid": 1001, "gid": 1001 },
        "edits": [{ "action": "trash", "path": "/home/bob/conf" }],
    });
    let job = job(&fake, "hestia", "bob", "/home/bob", adopt);

    let changes = run_all(&fake, &job);

    assert!(!conf.exists());
    let item = fs::read_dir(fake.at("home/bob/.trash"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .find(|n| n.ends_with(".item"))
        .unwrap();
    // The account can delete its Trash: the flag that kept it in place is gone, the rest stay.
    assert_eq!(fake.flags_of(&format!("home/bob/.trash/{item}")), 0x80000);

    // A folder made at its place meanwhile (xPanel gives each home its own) is set aside.
    fake.write("home/bob/conf/made-since", "new\n");
    undo_all(&fake, &job, &changes);

    assert!(conf.join("web/site.conf").exists());
    assert!(!conf.join("made-since").exists());
    assert!(
        fake.at(&format!(
            "{QUARANTINE}/{RUN}.replaced/home/bob/conf/made-since"
        ))
        .exists()
    );
    assert_eq!(
        xpanel_lifecycle::inplace::system::set_aside_paths(&fake, RUN),
        ["/home/bob/conf"]
    );
    assert_eq!(fake.flags_of("home/bob/conf"), 0x10 | 0x80000);
    assert!(!fake.at("home/bob/.trash").exists());
}

/// cPanel keeps its own Trash at `~/.trash` too. It goes to the new one whole, with the other
/// leftovers beside it, and the way back finds every byte where it was.
#[test]
fn the_old_panels_trash_goes_to_the_new_one_and_comes_back() {
    for link in [false, true] {
        let fake = Fake::new();
        fake.write("home/bob/.cpanel/datastore/cache", "old panel cache");
        fake.write("home/bob/old-trash", "a file of the customer");
        fake.write("home/bob/kept/deleted.txt", "thrown away in cPanel");
        let trash = fake.at("home/bob/.trash");
        if link {
            symlink("kept", &trash).unwrap();
        } else {
            fs::rename(fake.at("home/bob/kept"), &trash).unwrap();
        }
        let before = tree(&fake.at("home/bob"));
        let adopt = json!({
            "home": "/home/bob",
            "homeTarget": "/home/bob",
            "owners": { "uid": 1001, "gid": 1001 },
            "edits": [
                { "action": "trash", "path": "/home/bob/.cpanel" },
                { "action": "trash", "path": "/home/bob/.trash" },
            ],
        });
        let job = job(&fake, "cpanel", "bob", "/home/bob", adopt);

        let changes = changes(&fake, &job);
        for change in &changes {
            // A run that stopped before it wrote the change down makes it again.
            for _ in 0..2 {
                run_change(&fake, &job, &change.name).unwrap();
            }
        }

        assert!(fs::symlink_metadata(&trash).unwrap().is_dir());
        let after = tree(&trash);
        let bytes = |end: &str| {
            let found = after.iter().find(|(path, _)| path.ends_with(end));
            found.map(|(path, bytes)| (path.matches('/').count(), bytes.as_str()))
        };
        assert_eq!(
            bytes(".item/datastore/cache"),
            Some((2, "file old panel cache"))
        );
        if link {
            assert_eq!(
                fs::read_link(fake.at("home/bob/old-trash-2")).unwrap(),
                Path::new("kept")
            );
        } else {
            assert_eq!(
                bytes(".item/deleted.txt"),
                Some((1, "file thrown away in cPanel"))
            );
            assert!(
                after
                    .values()
                    .any(|v| v.contains("\"name\":\"old-trash-2\""))
            );
        }

        undo_all(&fake, &job, &changes);
        assert_eq!(tree(&fake.at("home/bob")), before);
    }
}

/// The calendars and contacts of the home are xPanel's own: the way back sets them aside with what
/// came into them, beside cPanel's, which stay, and an earlier conversion's are kept.
#[test]
fn the_calendars_made_since_are_set_aside_and_older_ones_are_kept() {
    const CARD: &str = "addressbook/one.vcf";
    let (theirs, earlier) = (
        ".caldav/info@bob.example/calendar/a.ics",
        "old/calendar/b.ics",
    );
    let store = format!(".caldav/collection-root/{earlier}");
    for (there, aside) in [
        (vec![], vec![".caldav"]),
        (
            vec![theirs],
            vec![".caldav/.Radicale.lock", ".caldav/collection-root"],
        ),
        (
            vec![theirs, &store],
            vec![".caldav/.Radicale.lock", ".caldav/collection-root"],
        ),
    ] {
        let fake = Fake::new();
        home_world(&fake);
        for file in &there {
            fake.write(&format!("home/bob/{file}"), "BEGIN:VCALENDAR\n");
        }
        let before = tree(&fake.at("home/bob"));
        let job = job(&fake, "cpanel", "bob2", "/home/bob2", home_adopt());

        let changes = run_all(&fake, &job);

        let new = "home/bob2/.caldav/collection-root";
        assert!(!fake.at(new).exists());
        let kept = tree(&fake.at("home/bob2/.trash"));
        assert_eq!(
            kept.keys().any(|path| path.ends_with(earlier)),
            there.len() == 2,
            "{kept:?}"
        );
        let notices = list(&fake, &job).unwrap()["notices"].to_string();
        assert_eq!(notices.contains("calendars-in-trash"), there.len() == 2);

        fake.write(&format!("{new}/id/{CARD}"), "BEGIN:VCARD\n");
        fake.write("home/bob2/.caldav/.Radicale.lock", "");
        undo_all(&fake, &job, &changes);

        assert_eq!(tree(&fake.at("home/bob")), before);
        assert_eq!(
            xpanel_lifecycle::inplace::system::set_aside_paths(&fake, RUN),
            aside
                .iter()
                .map(|path| format!("/home/bob2/{path}"))
                .collect::<Vec<_>>()
        );
        assert!(
            fake.at(&format!("{QUARANTINE}/{RUN}.replaced/{new}/id/{CARD}"))
                .exists()
        );
    }
}

#[test]
fn the_folders_on_the_way_to_a_site_become_the_accounts_and_are_given_back() {
    let fake = Fake::new();
    home_world(&fake);
    // HestiaCP's `web/` is root's, 0751; a mail-only domain has no folder in it yet.
    fake.write(
        "home/bob/web/bob.example/public_html/index.php",
        "<?php echo 1;",
    );
    fake.lchown(&fake.at("home/bob/web"), 0, 0).unwrap();
    fs::set_permissions(fake.at("home/bob/web"), fs::Permissions::from_mode(0o751)).unwrap();
    let adopted = job(&fake, "hestia", "bob2", "/home/bob2", home_adopt());
    let plan = json!({
        "plan": { "domains": [
            { "name": "bob.example", "docRoot": "web/bob.example/public_html" },
            { "name": "mail.example", "docRoot": "web/mail.example/public_html" },
        ] },
        "adopt": home_adopt(),
    });
    fake.write(&adopted.plan.to_string_lossy(), &plan.to_string());
    let changes = run_all(&fake, &adopted);
    let give = changes
        .iter()
        .find(|c| c.name.starts_with("give "))
        .expect("a give");
    assert_eq!(give.name, "give /home/bob2/web");
    assert_eq!(fake.owner("home/bob2/web"), (20001, 20001));
    assert_eq!(
        fs::symlink_metadata(fake.at("home/bob2/web"))
            .unwrap()
            .mode()
            & 0o7777,
        0o751,
        "the mode stays"
    );
    undo_all(&fake, &adopted, &changes);
    assert_eq!(fake.owner("home/bob/web"), (0, 0));
    assert_eq!(
        fs::symlink_metadata(fake.at("home/bob/web"))
            .unwrap()
            .mode()
            & 0o7777,
        0o751
    );

    // A document root that leaves the home, a site's or its wildcard's, is refused before any change.
    let fresh = Fake::new();
    home_world(&fresh);
    let fresh_job = job(&fresh, "hestia", "bob2", "/home/bob2", home_adopt());
    for domain in [
        json!({ "name": "x.example", "docRoot": "web/../../etc" }),
        json!({ "name": "x.example", "docRoot": "web/x", "wildcardDocRoot": "web/../../etc" }),
    ] {
        let outside = json!({ "plan": { "domains": [domain] }, "adopt": home_adopt() });
        fresh.write(&fresh_job.plan.to_string_lossy(), &outside.to_string());
        assert_eq!(
            list(&fresh, &fresh_job).unwrap_err().code,
            ErrorCode::Validation
        );
    }
}

/// CyberPanel keeps a site's archives in `~/backup`, which the plan sends to the Trash, and its web
/// logs in `~/logs`; the home itself is renamed.
#[test]
fn the_archives_and_logs_inside_a_home_move_out_before_their_folder_goes_to_the_trash() {
    let fake = Fake::new();
    home_world(&fake);
    fake.write("home/bob/backup/backup-bob.example-1.tar.gz", "an archive");
    fake.write("home/bob/backup/status", "Completed");
    fake.write("home/bob/logs/bob.example.access_log", "GET /\n");
    let before = tree(&fake.at("home/bob"));
    let mut adopt = home_adopt();
    adopt["edits"] = json!([{ "action": "trash", "path": "/home/bob/backup" }]);
    adopt["backups"] = json!(["/home/bob/backup/backup-bob.example-1.tar.gz"]);
    adopt["logs"] = json!(["/home/bob/logs/bob.example.access_log"]);
    let job = job(&fake, "cyberpanel", "bob2", "/home/bob2", adopt);
    let changes = run_all(&fake, &job);
    let archive = "home/bob2/backups/cyberpanel/backup-bob.example-1.tar.gz";
    assert_eq!(fake.read(archive), "an archive");
    assert_eq!(fake.owner(archive), (20001, 20001));
    let log = "home/bob/logs/bob.example.access_log";
    let moved = format!("var/log/xpanel/accounts/bob2/nginx/previous/{log}");
    assert_eq!(fake.read(&moved), "GET /\n");
    assert!(!fake.at("home/bob2/backup").exists());
    undo_all(&fake, &job, &changes);
    assert_eq!(tree(&fake.at("home/bob")), before);
}

#[test]
fn the_web_logs_of_an_account_move_with_its_new_numbers_and_come_back_with_their_own() {
    let fake = Fake::new();
    home_world(&fake);
    let log = "var/log/apache2/domains/bob.example.log";
    fake.write(log, "GET /\n");
    fake.lchown(&fake.at(log), 0, SOURCE.1).unwrap();
    let mut adopt = home_adopt();
    adopt["logs"] = json!([format!("/{log}")]);
    let job = job(&fake, "hestia", "bob2", "/home/bob2", adopt);
    let changes = run_all(&fake, &job);
    let moved = format!("var/log/xpanel/accounts/bob2/nginx/previous/{log}");
    assert_eq!(fake.read(&moved), "GET /\n");
    assert_eq!(fake.owner(&moved), (20001, 20001));
    undo_all(&fake, &job, &changes);
    assert_eq!(fake.read(log), "GET /\n");
    assert_eq!(fake.owner(log), (0, SOURCE.1));
}

#[test]
fn a_locked_file_and_the_name_of_the_old_socket_change_and_come_back() {
    let fake = Fake::new();
    home_world(&fake);
    let (ini, code) = (
        "home/bob/public_html/.user.ini",
        "home/bob/public_html/db.php",
    );
    fake.write(ini, "open_basedir=/home/bob/:/tmp/\n");
    fake.lchown(&fake.at(ini), 0, 0).unwrap();
    fake.write(
        code,
        "mysql_connect(':/tmp/mysql.sock'); // /tmp/mysql.sock.old",
    );
    fake.write("home/bob/locked.txt", "the account's own");
    Ops::set_flags(&fake, &fake.at(ini), 0x10 | 0x80000).unwrap();
    Ops::set_flags(&fake, &fake.at("home/bob/locked.txt"), 0x20).unwrap();
    let before = tree(&fake.at("home/bob"));
    let mut adopt = home_adopt();
    adopt["textRewrites"] = json!([format!("/{ini}"), format!("/{code}")]);
    let job = job(&fake, "aapanel", "bob2", "/home/bob2", adopt);
    let changes = run_all(&fake, &job);
    let new = |path: &str| path.replace("home/bob/", "home/bob2/");
    assert_eq!(fake.read(&new(ini)), "open_basedir=/home/bob2/:/tmp/\n");
    assert_eq!(fake.owner(&new(ini)), (20001, 20001));
    assert_eq!(fake.flags_of(&new(ini)), 0x80000);
    assert_eq!(fake.flags_of("home/bob2/locked.txt"), 0);
    assert_eq!(
        fake.read(&new(code)),
        "mysql_connect(':/run/mysqld/mysqld.sock'); // /tmp/mysql.sock.old"
    );
    undo_all(&fake, &job, &changes);
    assert_eq!(tree(&fake.at("home/bob")), before);
    assert_eq!(fake.owner(ini), (0, 0));
    assert_eq!(fake.flags_of(ini), 0x10 | 0x80000);
    assert_eq!(fake.flags_of("home/bob/locked.txt"), 0x20);
}

/// Tasks and the file manager of aaPanel wrote these as root; here both work as the account.
#[test]
fn what_root_wrote_in_a_site_of_aapanel_becomes_the_accounts_and_comes_back() {
    let fake = Fake::new();
    home_world(&fake);
    let (map, kept) = ("home/bob/public_html/map.xml", "home/bob/kept.txt");
    for path in [map, kept] {
        fake.write(path, "written by root");
        fake.lchown(&fake.at(path), 0, 0).unwrap();
    }
    Ops::set_flags(&fake, &fake.at(kept), 0x10).unwrap();
    let job = job(&fake, "aapanel", "bob2", "/home/bob2", home_adopt());
    let changes = run_all(&fake, &job);
    assert_eq!(fake.owner("home/bob2/public_html/map.xml"), (20001, 20001));
    assert_eq!(
        fake.owner("home/bob2/kept.txt"),
        (0, 0),
        "locked on purpose"
    );
    undo_all(&fake, &job, &changes);
    assert_eq!(fake.owner(map), (0, 0));
}

/// A new path changes the length a serialized value begins with.
#[test]
fn a_file_whose_serialized_values_cannot_be_measured_keeps_the_old_home_and_is_named() {
    let fake = Fake::new();
    home_world(&fake);
    fake.write("home/bob/cache.txt", "s:11:\"/home/bob/a\";");
    fake.write("home/bob/dump.sql", "('s:11:\\\"/home/bob/a\\\";')");
    fake.write(
        &format!("{}/plan/wp-config.php", work()),
        "define('A', 's:99:\"/home/bob\";');",
    );
    let mut adopt = home_adopt();
    adopt["textRewrites"] = json!([
        "/home/bob/cache.txt",
        "/home/bob/dump.sql",
        "/home/bob/public_html/wp-config.php"
    ]);
    let job = job(&fake, "hestia", "bob2", "/home/bob2", adopt);
    let ctx = Ctx::load(&fake, &job).unwrap();
    let mut notes = Notes::default();
    let steps = edits(&ctx, &mut notes).unwrap();

    let named: Vec<_> = (notes.0.iter())
        .filter(|n| n.code == "text-rewrite-skipped")
        .map(|n| n.subject.as_deref().unwrap())
        .collect();
    assert_eq!(
        named,
        [
            "/home/bob2/dump.sql",
            "/home/bob2/public_html/wp-config.php"
        ]
    );
    let homes: Vec<_> = (steps.iter())
        .filter_map(|a| match a {
            Action::Rewrite {
                path,
                with: Content::HomePath,
                ..
            } => Some(path.as_path()),
            _ => None,
        })
        .collect();
    assert_eq!(homes, [Path::new("/home/bob2/cache.txt")]);
    let cache = Path::new("/home/bob/cache.txt");
    rewrite(&ctx, cache, Path::new("/var/lib/kept"), &Content::HomePath).unwrap();
    assert_eq!(fake.read("home/bob/cache.txt"), "s:12:\"/home/bob2/a\";");
}

/// The account may be at work while the run changes its home: a folder of the list can be a link by
/// the time its step comes.
#[test]
fn no_step_works_through_a_link_that_leaves_the_home() {
    let fake = Fake::new();
    home_world(&fake);
    let job = job(&fake, "hestia", "bob2", "/home/bob2", home_adopt());
    let ctx = Ctx::load(&fake, &job).unwrap();
    symlink("/etc", fake.at("home/bob/out")).unwrap();
    symlink("public_html", fake.at("home/bob/www")).unwrap();
    let out = Path::new("/home/bob/out");
    let (inside, saved) = (out.join("hosts"), Path::new("/var/lib/saved"));
    fake.write("var/lib/saved", "other bytes");
    let owners = fake.owners.borrow().clone();

    assert!(
        give(
            &ctx,
            Path::new("/var/lib/list"),
            std::slice::from_ref(&inside),
            &[],
            true
        )
        .is_err()
    );
    fake.write("var/lib/owners", "0:0:4755:/home/bob/out/hosts\0");
    owners_back(&ctx, Path::new("/var/lib/owners")).unwrap();
    assert!(make_dir(&ctx, out).is_err());
    assert!(make_dir(&ctx, &out.join("new")).is_err());
    assert!(rename_once(&ctx, &inside, Path::new("/home/bob/taken")).is_err());
    assert!(rename_once(&ctx, Path::new("/home/bob/theirs.txt"), &out.join("new")).is_err());
    assert!(restore(&ctx, &inside, saved).is_err());
    assert!(
        rewrite(
            &ctx,
            &inside,
            Path::new("/var/lib/kept"),
            &Content::HomePath
        )
        .is_err()
    );
    assert!(create(&ctx, &out.join("new"), saved, 0o600).is_err());
    assert_eq!(*fake.owners.borrow(), owners);
    assert!(!fake.at("var/lib/kept").exists());

    // A link to another folder of the account still leads.
    make_dir(&ctx, Path::new("/home/bob/www/new")).unwrap();
    assert!(fake.at("home/bob/public_html/new").is_dir());
}
