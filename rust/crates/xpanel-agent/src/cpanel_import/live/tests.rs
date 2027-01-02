use std::collections::BTreeMap;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{PermissionsExt, symlink};

use super::*;
use crate::cpanel_import::formats::tests::{Item, NOW, gz, plan_of, staged, tar_of};
use crate::cpanel_import::{Rehomed, rehome_file};
use crate::test_dir::TestDir;

/// What the stream script writes for the settings: the records on its output, and each file of
/// its folder with its text.
type Stream = (Vec<u8>, Vec<(&'static str, String)>);

/// A server's files below a test folder, its database server's answers and, for the panels
/// whose records the stream script reads, what that script writes.
struct Server {
    dir: TestDir,
    answers: Vec<(&'static str, String)>,
    stream: Option<Stream>,
    /// The time the reader reads at: NOW, or the clock's for a certificate made by the test.
    now: String,
}

impl Server {
    /// A server with the folder the detector gives the reader already made.
    fn new() -> Self {
        let server = Self {
            dir: TestDir::new("xp-inplace-read"),
            answers: Vec::new(),
            stream: None,
            now: NOW.to_owned(),
        };
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(server.path(Path::new(READER)))
            .unwrap();
        server
    }

    fn file(&self, path: &str, bytes: &[u8]) -> &Self {
        let p = self.path(Path::new(path));
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, bytes).unwrap();
        self
    }

    fn link(&self, path: &str, target: &str) -> &Self {
        let p = self.path(Path::new(path));
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        symlink(target, p).unwrap();
        self
    }

    fn fifo(&self, path: &str) -> &Self {
        nix::unistd::mkfifo(&self.path(Path::new(path)), Mode::from_bits_truncate(0o600)).unwrap();
        self
    }

    /// Reads `account` into a plan file below `/var/lib/xpanel-inplace`.
    fn read(&self, panel: Panel, account: &str) -> (Value, Value) {
        let out = self.path(Path::new(READER)).join("plan.json");
        let summary = read(
            self,
            &Request {
                panel,
                account: account.into(),
                user: None,
                out: out.clone(),
                programs: None,
            },
            &self.now,
            // Without a server that answers, nothing is asked of a real one.
            &|_| Vec::new(),
        )
        .unwrap();
        assert_eq!(mode_of(&out), 0o600, "the plan file is private");
        let bytes = std::fs::read(&out).unwrap();
        // The adoption program reads the same file.
        let file: Value = serde_json::from_slice(&bytes).unwrap();
        let adopt: crate::inplace_adopt::Adopt = serde_json::from_value(file["adopt"].clone())
            .unwrap_or_else(|e| panic!("the adoption reads the plan: {e}"));
        assert!(crate::inplace_adopt::plan_adopt(&bytes).is_ok());
        assert_eq!(
            adopt.text_rewrites.len(),
            file["adopt"]["textRewrites"].as_array().map_or(0, Vec::len)
        );
        (summary, file)
    }
}

fn mode_of(p: &Path) -> u32 {
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

fn ok(stdout: impl Into<Vec<u8>>) -> Output {
    Output {
        status: 0,
        stdout: stdout.into(),
        stderr: Vec::new(),
    }
}

impl Host for Server {
    fn root(&self) -> &Path {
        &self.dir
    }

    fn path(&self, rel: &Path) -> PathBuf {
        host_path(&self.dir, rel)
    }

    fn run(&self, argv: &[&str], input: Option<&[u8]>) -> io::Result<Output> {
        if argv.get(3) == Some(&"whole") {
            use crate::cpanel_import::generic::tests::{facts, recorded_facts};
            let answers = self.answers.iter().map(|(key, rows)| (*key, rows.as_str()));
            let answers: Vec<_> = answers.collect();
            let sent = String::from_utf8_lossy(input.unwrap());
            return Ok(ok(match sent.contains("cloudpanel \"$@\"") {
                true => recorded_facts("cloudpanel", &self.dir, argv[3], &answers, ""),
                false => facts(&self.dir, argv[3], &answers),
            }));
        }
        if argv.get(3) == Some(&"linux") {
            let said = self.answers.iter().find(|(key, _)| *key == "facts");
            return Ok(ok(said.map_or("read\n", |(_, facts)| facts)));
        }
        if argv.get(3) == Some(&"phtml") {
            return Ok(ok("phtml\tno\n"));
        }
        if argv.get(3) == Some(&"webmail") {
            // One contact of `info` in the panel's webmail, as `69...` says in hexadecimal.
            let login = hex::encode("info@shop.example");
            let row = format!("store\tcyberpanel\nuser\t1\t{login}\t1\t0\t0\t0\t1\nread\n");
            return Ok(ok(if argv[4] == "cyberpanel" {
                &row
            } else {
                "read\n"
            }));
        }
        // The script itself, over the files of this server.
        if argv.get(3) == Some(&"directadmin") {
            let dir = self.path(Path::new(argv[5]));
            let ran = crate::cpanel_fetch::export::tests::directadmin_stream(
                &self.dir,
                &self.answers,
                [argv[4], dir.to_str().unwrap(), argv[6]],
            );
            // The paths it names are this server's.
            if let Ok(mail) = std::fs::read_to_string(dir.join("mail")) {
                let own = mail.replace(self.dir.to_str().unwrap(), "");
                std::fs::write(dir.join("mail"), own).unwrap();
            }
            let status = ran.status.code().unwrap();
            assert_eq!(
                status,
                0,
                "{}",
                std::fs::read_to_string(dir.join("log")).unwrap()
            );
            return Ok(ok(ran.stdout));
        }
        if argv.first() == Some(&"/bin/bash") {
            let (records, files) = self.stream.as_ref().expect("a stream panel");
            let dir = self.path(Path::new(argv[5]));
            assert_eq!(argv[6], "settings", "the records only");
            for (name, text) in files {
                std::fs::write(dir.join(name), text).unwrap();
            }
            return Ok(ok(records.clone()));
        }
        if argv.get(1) == Some(&"inplace-read") {
            let flag = |f: &str| {
                argv.iter()
                    .position(|a| *a == f)
                    .and_then(|i| argv.get(i + 1))
                    .copied()
            };
            let req = Request {
                panel: panel_of(flag("--panel").unwrap()).unwrap(),
                account: flag("--account").unwrap().into(),
                user: flag("--user").map(str::to_owned),
                out: PathBuf::from(flag("--out").unwrap()),
                programs: flag("--programs").map(PathBuf::from),
            };
            return Ok(match read(self, &req, NOW, &|_| Vec::new()) {
                Ok(_) => ok(""),
                Err(e) => Output {
                    status: 1,
                    stdout: Vec::new(),
                    stderr: e.message.into_bytes(),
                },
            });
        }
        let statement = argv.last().copied().unwrap_or_default();
        Ok(ok(self
            .answers
            .iter()
            .find(|(key, _)| statement.contains(key))
            .map(|(_, out)| out.clone())
            .unwrap_or_default()))
    }
}

/// The folder the reader writes in, as the detector makes it.
const READER: &str = "/var/lib/xpanel-inplace/read/1";

/// Every entry below `root` as lstat sees it, with each file's bytes and each link's target;
/// the reader's own folder left out.
fn snapshot(root: &Path) -> BTreeMap<String, (u32, i64, Vec<u8>)> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir).unwrap() {
            let path = e.unwrap().path();
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            if rel.starts_with("var/lib/xpanel-inplace") {
                continue;
            }
            let m = std::fs::symlink_metadata(&path).unwrap();
            let bytes = if m.is_symlink() {
                std::fs::read_link(&path)
                    .unwrap()
                    .into_os_string()
                    .into_vec()
            } else if m.is_file() {
                std::fs::read(&path).unwrap()
            } else {
                Vec::new()
            };
            if m.is_dir() {
                stack.push(path);
            }
            out.insert(rel, (m.mode(), m.mtime(), bytes));
        }
    }
    out
}

/// The regular files of the live home, below the home, with `adopt` applied as the in-place
/// apply applies it: rewrites, renames, the trash, what stays out, the folder renames and the
/// quarantine.
fn adopted(root: &Path, adopt: &Value) -> BTreeMap<String, Vec<u8>> {
    let home = PathBuf::from(adopt["home"].as_str().unwrap());
    let rel = |p: &str| {
        Path::new(p)
            .strip_prefix(&home)
            .unwrap()
            .to_string_lossy()
            .into_owned()
    };
    let mut files: BTreeMap<String, Vec<u8>> = snapshot(&host_path(root, &home))
        .into_iter()
        .filter(|(_, (mode, _, _))| mode & 0o170000 == 0o100000)
        .map(|(p, (_, _, b))| (p, b))
        .collect();
    let under = |key: &str, top: &str| key == top || key.starts_with(&format!("{top}/"));
    let moved = |files: &mut BTreeMap<String, Vec<u8>>, from: &str, to: &str| {
        let keys: Vec<String> = files.keys().filter(|k| under(k, from)).cloned().collect();
        for k in keys {
            let b = files.remove(&k).unwrap();
            files.insert(format!("{to}{}", &k[from.len()..]), b);
        }
    };
    let old_home = [home.to_string_lossy().into_owned()];
    let here = |bytes: Vec<u8>| match rehome_file(
        &bytes,
        &old_home,
        adopt["homeTarget"].as_str().unwrap(),
    ) {
        Rehomed::New(new) => new,
        _ => bytes,
    };
    for path in adopt["textRewrites"].as_array().unwrap() {
        if let Some(text) = files.get_mut(&rel(path.as_str().unwrap())) {
            *text = here(std::mem::take(text));
        }
    }
    for e in adopt["edits"].as_array().unwrap() {
        let path = rel(e["path"].as_str().unwrap());
        match e["action"].as_str().unwrap() {
            "rewrite" if e["sidecar"].is_string() => {
                let sidecar = Path::new(e["sidecar"].as_str().unwrap());
                assert_eq!(mode_of(sidecar), 0o600, "a sidecar is private");
                files.insert(path, here(std::fs::read(sidecar).unwrap()));
            }
            "rename" => moved(&mut files, &path, &rel(e["to"].as_str().unwrap())),
            "trash" | "skip" => files.retain(|k, _| !under(k, &path)),
            _ => {}
        }
    }
    for f in adopt["utf8Folders"].as_array().unwrap() {
        moved(
            &mut files,
            &rel(f["path"].as_str().unwrap()),
            &rel(f["to"].as_str().unwrap()),
        );
    }
    for q in adopt["dovecotFiles"].as_array().unwrap() {
        files.remove(&rel(q.as_str().unwrap()));
    }
    files
}

/// The files the copy writes into the new home, less what the in-place move does otherwise:
/// the old panel's leftovers it trashes (a copy keeps those the operator did not pick) and
/// Dovecot's files it rebuilds.
fn copied(home: BTreeMap<String, Vec<u8>>, plan: &Value) -> BTreeMap<String, Vec<u8>> {
    let cleanup: Vec<String> = plan["cleanup"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["kind"] == "file")
        .filter_map(|c| c["target"].as_str().map(str::to_owned))
        .collect();
    home.into_iter()
        .filter(|(k, b)| {
            !b.is_empty()
                && !cleanup
                    .iter()
                    .any(|c| k == c || k.starts_with(&format!("{c}/")))
                && !rebuilt_by_dovecot(last(k))
        })
        .collect()
}

fn actions(adopt: &Value, action: &str) -> Vec<(String, String)> {
    adopt["edits"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["action"] == action)
        .map(|e| {
            (
                e["path"].as_str().unwrap().to_owned(),
                e["reason"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

fn names(list: &Value, keys: &[&str]) -> Vec<Value> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|d| Value::Array(keys.iter().map(|k| d[*k].clone()).collect()))
        .collect()
}

const PASSWD: &str = "root:x:0:0:root:/root:/bin/bash\nbob:x:1001:1001::/home/bob:/bin/bash\n";

/// `/etc/passwd` with bob as the user the tests run as, who owns the files a fixture writes.
fn passwd_of_runner() -> String {
    let m = std::fs::metadata("/proc/self").unwrap();
    format!(
        "root:x:0:0:root:/root:/bin/bash\nbob:x:{}:{}::/home/bob:/bin/bash\n",
        m.uid(),
        m.gid()
    )
}
const CP: &str = "USER=bob\nDNS=bob.example\nDNS1=shop.example\nPLAN=basic\nOWNER=resel\nMAXSQL=5\nMAXPOP=unlimited\nMAXADDON=2\nBWLIMIT=1073741824\nHASCGI=1\nHASSHELL=1\nMAX_EMAIL_PER_HOUR=200\n";
const MAIN: &str = "---\naddon_domains:\n  shop.example: shop.bob.example\nmain_domain: bob.example\nparked_domains:\n  - bob.net\nsub_domains:\n  - shop.bob.example\n  - blog.bob.example\n";
const UD: &str = "---\ndocumentroot: /home/bob/public_html\nhomedir: /home/bob\nphpversion: ea-php82\nserveralias: www.bob.example\nservername: bob.example\n";
const SHOP: &str = "---\ndocumentroot: /home/bob/shop.example\nphpversion: ea-php81\nservername: shop.bob.example\n";
const BLOG: &str = "---\ndocumentroot: /home/bob/blog.bob.example\nservername: blog.bob.example\n";
const ZONE: &str = "$TTL 3600\nbob.example. IN SOA ns1.bob.example. admin.bob.example. 1 3600 600 86400 300\nbob.example. IN A 192.0.2.5\nwww IN CNAME bob.example.\n";
const DKIM: &str = "-----BEGIN RSA PRIVATE KEY-----\nMIIEtest\n-----END RSA PRIVATE KEY-----\n";
const CRON: &str = "MAILTO=alerts@bob.example\n*/5 * * * * php /home/bob/public_html/cron.php\n";
const FTP: &str = "bob:$6$ftp:1001:1001:bob:/home/bob:/bin/ftpsh\nftpuser@bob.example:$6$ftp2:1001:1001:bob:/home/bob/public_html/uploads:/bin/ftpsh\n";
const GRANTS: &str = "GRANT USAGE ON *.* TO 'bob_wpuser'@'localhost';\nGRANT ALL PRIVILEGES ON `bob\\_wp`.* TO 'bob_wpuser'@'localhost';\n";
const HTACCESS: &[u8] = b"php_value upload_max_filesize 64M\nRewriteEngine on\n";
const ARCHIVE: &str = "mail/bob.example/info/.\u{623}\u{631}\u{634}\u{64a}\u{641}";

/// The home of bob, as it lies on the server and as pkgacct packs it.
fn home() -> Vec<(String, &'static [u8])> {
    [
        ("public_html/index.php", &b"<?php echo 1;"[..]),
        ("public_html/.htaccess", HTACCESS),
        ("public_html/uploads/a.txt", b"upload"),
        ("shop.example/index.html", b"shop"),
        (
            "etc/bob.example/passwd",
            b"info:x:1001:1001::/home/bob/mail/bob.example/info:/home/bob\n",
        ),
        (".caldav/info@bob.example/.metadata", b"{}"),
        (
            ".caldav/info@bob.example/calendar/one.ics",
            b"BEGIN:VCALENDAR\n",
        ),
        (
            ".caldav/info@bob.example/addressbook/two.vcf",
            b"BEGIN:VCARD\n",
        ),
        (
            ".caldav/gone@bob.example/calendar/one.ics",
            b"BEGIN:VCALENDAR\n",
        ),
        (
            ".caldav/info@bob.example/calendar/one.cpd/attachment-1-x/plan.ics",
            b"attached",
        ),
        (
            ".caldav/.sharing",
            b"[info@bob.example calendar]\ngone@bob.example r\n",
        ),
        (".caldav/collection.ics", b"BEGIN:VCALENDAR\n"),
        ("etc/bob.example/quota", b"info:52428800\n"),
        ("mail/bob.example/info/cur/1", b"Subject: hi\n"),
        ("mail/bob.example/info/dovecot.index.cache", b"cache"),
        (".cpanel/caches/x", b"panel cache"),
    ]
    .into_iter()
    .map(|(p, b)| (p.to_owned(), b))
    .chain([(format!("{ARCHIVE}/cur/2"), &b"Subject: kept\n"[..])])
    .collect()
}

fn auth() -> String {
    json!({ "bob_wpuser": { "localhost": { "auth_plugin": "mysql_native_password", "pass_hash": format!("*{}", "A".repeat(40)) } } }).to_string()
}

/// cPanel's records of bob, a suspended account a reseller owns, as cPanel keeps them.
fn cpanel_server() -> Server {
    let mut server = Server::new();
    server
        .file("/etc/passwd", passwd_of_runner().as_bytes())
        .file("/etc/shadow", b"bob:$6$secret:20000::::::\n")
        .file("/etc/hostname", b"host.example.test\n")
        .file(
            "/etc/userdomains",
            b"bob.example: bob\nshop.example: bob\nbob.net: bob\nann.example: ann\n",
        )
        .file("/var/cpanel/users/bob", CP.as_bytes())
        .file("/var/cpanel/suspended/bob", b"")
        .file("/var/cpanel/packages/basic", b"QUOTA=1024\nMAXPOP=10\n")
        .file("/var/cpanel/userdata/bob/main", MAIN.as_bytes())
        .file("/var/cpanel/userdata/bob/bob.example", UD.as_bytes())
        .file("/var/cpanel/userdata/bob/shop.bob.example", SHOP.as_bytes())
        .file("/var/cpanel/userdata/bob/blog.bob.example", BLOG.as_bytes())
        .file("/var/cpanel/userdata/bob/cache", b"not a record")
        .file("/var/cpanel/userdata/bob/main.cache", b"\x04\x0b")
        .file("/var/cpanel/userdata/bob/bob.example.cache", b"\x04\x0b")
        .file(
            "/var/cpanel/databases/bob.json",
            br#"{"MYSQL":{"dbs":{"bob_wp":"bob"}}}"#,
        )
        .file(
            "/etc/valiases/bob.example",
            b"sales@bob.example: info@bob.example\n",
        )
        .file("/var/named/bob.example.db", ZONE.as_bytes())
        .file(
            "/var/cpanel/domain_keys/private/bob.example",
            DKIM.as_bytes(),
        )
        .file("/var/spool/cron/bob", CRON.as_bytes())
        .file("/etc/proftpd/bob", FTP.as_bytes())
        .file("/backup/2026-12-01/accounts/bob.tar.gz", b"backup")
        .file("/backup/2026-12-01/accounts/ann.tar.gz", b"other")
        .file("/var/log/apache2/domlogs/bob.example", b"log");
    for (rel, bytes) in home() {
        server.file(&format!("/home/bob/{rel}"), bytes);
    }
    server
        .link("/usr/local/apache", "../../etc/apache2")
        .link("/etc/apache2/logs", "../../var/log/apache2")
        .link("/home/bob/www", "public_html")
        .link("/home/bob/public_html/config", "/etc")
        .fifo("/home/bob/public_html/pipe");
    server.answers = vec![
        (
            "FROM mysql.user",
            format!("bob_wpuser\tlocalhost\tmysql_native_password\t*{}\n", "A".repeat(40)),
        ),
        // `mysql --batch` doubles each backslash of what it prints.
        (
            "SHOW GRANTS FOR 'bob_wpuser'@'localhost'",
            GRANTS.replace(";\n", "\n").replace('\\', "\\\\"),
        ),
        (
            "SCHEMA_NAME = 'bob_wp'",
            "schema\tbob_wp\tutf8mb4\tutf8mb4_uca1400_ai_ci\t\ntable\tposts\t10\t16384\tutf8mb4_general_ci\nview\trecent\tbob_wpuser@localhost\t\t\n".into(),
        ),
    ];
    server
}

/// The same account as pkgacct packs it.
fn cpanel_archive() -> Vec<u8> {
    let cp = format!("{CP}\nSUSPENDED=1\n");
    let auth = auth();
    let home: Vec<(String, &[u8])> = home()
        .into_iter()
        .map(|(rel, b)| (format!("cpmove-bob/homedir/{rel}"), b))
        .collect();
    let mut items = vec![
        Item::Dir("cpmove-bob"),
        Item::File("cpmove-bob/cp/bob", cp.as_bytes()),
        Item::File("cpmove-bob/quota", b"1024"),
        Item::File("cpmove-bob/userdata/main", MAIN.as_bytes()),
        Item::File("cpmove-bob/userdata/bob.example", UD.as_bytes()),
        Item::File("cpmove-bob/userdata/shop.bob.example", SHOP.as_bytes()),
        Item::File("cpmove-bob/userdata/blog.bob.example", BLOG.as_bytes()),
        Item::File(
            "cpmove-bob/va/bob.example",
            b"sales@bob.example: info@bob.example\n",
        ),
        Item::File("cpmove-bob/dnszones/bob.example.db", ZONE.as_bytes()),
        Item::File("cpmove-bob/domainkeys/private/bob.example", DKIM.as_bytes()),
        Item::File("cpmove-bob/shadow", b"$6$secret"),
        Item::File("cpmove-bob/shell", b"/bin/bash"),
        Item::File("cpmove-bob/cron/bob", CRON.as_bytes()),
        Item::File("cpmove-bob/proftpdpasswd", FTP.as_bytes()),
        Item::File("cpmove-bob/meta/hostname", b"host.example.test\n"),
        Item::File("cpmove-bob/mysql.sql", GRANTS.as_bytes()),
        Item::File("cpmove-bob/mysql.sql-auth.json", auth.as_bytes()),
        Item::File(
            "cpmove-bob/mysql/bob_wp.sql",
            b"CREATE TABLE posts (id int);\n",
        ),
        Item::Dir("cpmove-bob/homedir"),
        Item::Symlink("cpmove-bob/homedir/www", "public_html"),
    ];
    items.extend(home.iter().map(|(p, b)| Item::File(p, b)));
    gz(&tar_of(&items))
}

/// cPanel keeps the record of `*.<domain>` under that very name on the server.
#[test]
fn a_live_cpanel_wildcard_keeps_a_folder_of_its_own() {
    for record in ["*.bob.example", "_wildcard_.bob.example"] {
        let read = |root: &str| {
            let server = cpanel_server();
            let main = format!("{MAIN}  - '*.bob.example'\n");
            let own = format!(
                "---\ndocumentroot: {root}\nphpversion: ea-php74\nservername: '*.bob.example'\n"
            );
            server
                .file("/var/cpanel/userdata/bob/main", main.as_bytes())
                .file(
                    &format!("/var/cpanel/userdata/bob/{record}"),
                    own.as_bytes(),
                );
            let (_, file) = server.read(Panel::Cpanel, "bob");
            let said: Vec<String> = file["plan"]["warnings"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|w| w["code"].as_str().unwrap().starts_with("wildcard-"))
                .map(|w| w["code"].as_str().unwrap().to_owned())
                .collect();
            let site = file["plan"]["domains"][0].clone();
            assert_eq!(
                (&site["name"], &site["wildcard"]),
                (&json!("bob.example"), &json!(true))
            );
            (site["wildcardDocRoot"].clone(), said)
        };
        assert_eq!(
            read("/home/bob/public_html/wildcard"),
            (
                json!("public_html/wildcard"),
                vec!["wildcard-php-version".to_owned()]
            ),
            "{record}"
        );
        assert_eq!(
            read("/srv/wildcard").0,
            Value::Null,
            "a folder outside the home is not kept"
        );
        assert!(
            read("/srv/wildcard")
                .1
                .contains(&"wildcard-docroot".to_owned())
        );
    }
}

/// phpMyAdmin or a program can drop a database, and cPanel goes on listing it.
#[test]
fn a_database_the_panel_lists_and_the_server_lacks_is_named_and_the_others_come() {
    let server = cpanel_server();
    server.file(
        "/var/cpanel/databases/bob.json",
        br#"{"MYSQL":{"dbs":{"bob_gone":"h","bob_old":"h","bob_wp":"h"}}}"#,
    );
    let (_, file) = server.read(Panel::Cpanel, "bob");
    let plan = &file["plan"];
    assert_eq!(
        names(&plan["databases"], &["sourceName"]),
        [json!(["bob_wp"])]
    );
    let said: Vec<&str> = (plan["warnings"].as_array().unwrap().iter())
        .filter(|w| w["code"] == "database-skipped")
        .filter_map(|w| w["message"].as_str())
        .collect();
    assert_eq!(said.len(), 1);
    assert!(said[0].ends_with("does not have them: bob_gone, bob_old"));
}

#[test]
fn a_live_cpanel_account_takes_what_only_the_server_says() {
    let mut server = cpanel_server();
    let cp = format!("{CP}\nDISK_BLOCK_LIMIT=2097152\n");
    server
        .file("/var/cpanel/users/bob", cp.as_bytes())
        .file(
            "/var/cpanel/databases/bob.json",
            br#"{"MYSQL":{"dbs":{"bob_wp":"h"},"dbusers":{"shopkeeper":{}}},"PGSQL":{"dbs":{"bob_stats":"h"}}}"#,
        )
        .file("/etc/vdomainaliases/bob.net", b"bob.net: bob.example\n")
        .file("/etc/remotedomains", b"ann.example\nbob.example\n")
        .file("/etc/cpanel/ea4/php.conf", b"---\ndefault: ea-php81\n")
        .file(
            "/etc/apache2/conf.d/userdata/std/2_4/bob/bob.example/proxy.conf",
            b"ProxyPass / http://127.0.0.1:3000/\n",
        )
        .file("/usr/local/cpanel/3rdparty/mailman/lists/news_bob.example/config.pck", b"x")
        .file(
            "/usr/local/cpanel/3rdparty/mailman/suspended.lists/team_bob.example/config.pck",
            include_bytes!("../../../tests/fixtures/mailman/python3.pck"),
        )
        .file("/usr/local/cpanel/3rdparty/mailman/lists/news_ann.example/config.pck", b"x");
    server.answers[0] = (
        "User IN ('bob', 'shopkeeper')",
        format!(
            "shopkeeper\tlocalhost\tmysql_native_password\t*{}\n",
            "A".repeat(40)
        ),
    );
    server.answers[1] = (
        "SHOW GRANTS FOR 'shopkeeper'@'localhost'",
        "GRANT ALL PRIVILEGES ON `bob\\\\_wp`.* TO `shopkeeper`@`localhost`\n".into(),
    );
    let (_, file) = server.read(Panel::Cpanel, "bob");
    let plan = &file["plan"];
    assert_eq!(plan["account"]["diskQuotaMb"], 2048);
    assert_eq!(plan["dbUsers"][0]["sourceName"], "shopkeeper");
    assert_eq!(
        plan["mailRoutes"],
        serde_json::json!([{ "domain": "bob.example", "mode": "remote" }])
    );
    let said = plan["warnings"].to_string();
    for named in ["bob_stats", "news_bob.example"] {
        assert!(said.contains(named), "{named} in {said}");
    }
    assert!(!said.contains("news_ann.example"));
    assert_eq!(plan["mailingLists"][0]["address"], "team@bob.example");
    assert!(
        plan["mail"]
            .to_string()
            .contains("\"forwardDomain\":\"bob.example\"")
    );
    let versions: Vec<&Value> = plan["domains"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| &d["phpVersion"])
        .collect();
    assert!(versions.iter().all(|v| v.is_string()), "{versions:?}");
}

#[test]
fn the_administrators_apache_lines_come_before_a_live_sites_htaccess() {
    let server = cpanel_server();
    let own = "/etc/apache2/conf.d/userdata/std/2_4/bob";
    server
        .file(
            &format!("{own}/bob.example/own.conf"),
            b"Header set X-Shop \"lab\"\n",
        )
        .file(
            &format!("{own}/shop.bob.example/own.conf"),
            b"DirectoryIndex shop.php\n",
        )
        .file(
            &format!("{own}/bob.example/wp-toolkit.conf"),
            b"Header set X-Kit x\n",
        );
    let before = snapshot(server.root());
    let (_, file) = server.read(Panel::Cpanel, "bob");
    assert_eq!(snapshot(server.root()), before, "the read changes nothing");
    let text = |line: &str| {
        let edits = file["adopt"]["edits"].as_array().unwrap().iter();
        let written: Vec<(String, String)> = edits
            .filter(|e| e["path"].as_str().unwrap().ends_with("/.htaccess"))
            .filter_map(|e| {
                let text = std::fs::read_to_string(e["sidecar"].as_str()?).unwrap();
                Some((e["path"].as_str()?.to_owned(), text))
            })
            .filter(|(_, text)| text.contains(line))
            .collect();
        assert_eq!(written.len(), 1, "{line}: {written:?}");
        written[0].clone()
    };
    let (path, bob) = text("X-Shop");
    assert_eq!(path, "/home/bob/public_html/.htaccess");
    let old = std::fs::read_to_string(server.path(Path::new(&path))).unwrap();
    let last = old.lines().last().unwrap();
    assert!(bob.find("X-Shop") < bob.find(last), "{bob}");
    assert!(!bob.contains("X-Kit"), "{bob}");
    text("DirectoryIndex shop.php");
}

#[test]
fn a_live_cpanel_account_reads_as_its_archive_and_the_server_stays_as_it_was() {
    let server = cpanel_server();
    let before = snapshot(server.root());
    let (summary, file) = server.read(Panel::Cpanel, "bob");
    assert_eq!(snapshot(server.root()), before, "the read changes nothing");
    let (plan, adopt) = (&file["plan"], &file["adopt"]);
    assert_eq!(plan["webmailFrom"]["kind"], "home");
    let (from_archive, copy) = staged(&cpanel_archive());
    let expected = &from_archive.plan;
    for part in [
        "sourceUsername",
        "domains",
        "mailboxes",
        "mail",
        "cronJobs",
        "cronMailto",
        "ftpAccounts",
        "dnsZones",
        "dkimKept",
        "autoresponders",
        "cleanup",
    ] {
        assert_eq!(plan[part], expected[part], "{part}");
    }
    // The archive's plan as it is read; the live one is settled, so only what does not come is left in it.
    assert_eq!(
        expected["webmailCalendars"],
        json!([
            { "user": "gone@bob.example", "entries": 1 },
            { "user": "info@bob.example", "entries": 2 },
            { "left": "attachments", "entries": 1 },
            { "left": "shares" },
        ])
    );
    assert_eq!(
        plan["webmailCalendars"],
        json!([
            { "user": "gone@bob.example", "entries": 1 },
            { "left": "attachments", "entries": 1 },
            { "left": "shares" },
        ])
    );
    let said = plan["warnings"].to_string();
    assert!(said.contains("webmail-calendars-not-imported"), "{said}");
    // cPanel's caches beside each record are not read as records.
    let codes: Vec<&str> = plan["warnings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| w["code"].as_str())
        .collect();
    assert!(!codes.contains(&"userdata-unreadable"), "{codes:?}");
    for key in [
        "username",
        "suspended",
        "sourcePlan",
        "caps",
        "limits",
        "features",
        "shell",
        "owner",
        "diskQuotaMb",
        "bandwidthMbMonth",
    ] {
        assert_eq!(
            plan["account"][key], expected["account"][key],
            "account.{key}"
        );
    }
    assert_eq!(
        names(&plan["dbUsers"], &["name", "hosts", "grants"]),
        names(&expected["dbUsers"], &["name", "hosts", "grants"])
    );
    assert_eq!(
        names(&plan["databases"], &["name", "sourceName", "engine"]),
        names(&expected["databases"], &["name", "sourceName", "engine"])
    );

    // The account as the source keeps it.
    let account = &plan["account"];
    assert_eq!(account["suspended"], true);
    assert_eq!(account["owner"], "resel");
    assert_eq!(account["shell"], "/bin/bash");
    let limit = |name: &str| {
        account["limits"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["sourceName"] == name)
            .cloned()
            .unwrap_or(Value::Null)
    };
    assert_eq!(
        limit("MAXADDON"),
        json!({ "sourceName": "MAXADDON", "sourceValue": "2", "xpanelName": "addonDomains" })
    );
    assert_eq!(limit("MAX_EMAIL_PER_HOUR")["xpanelName"], Value::Null);
    assert!(
        account["features"]
            .as_array()
            .unwrap()
            .contains(&json!({ "sourceName": "HASCGI", "enabled": true, "xpanelName": null }))
    );
    assert_eq!(plan["cronMailto"], json!(["alerts@bob.example"]));

    // The databases as the running server describes them, never dumped.
    let db = &plan["databases"][0];
    assert_eq!(db["sql"], Value::Null);
    assert_eq!(db["live"]["tables"], 1);
    assert_eq!(db["live"]["bytes"], 16384);
    assert_eq!(db["live"]["views"][0]["name"], "recent");
    let warnings = plan["warnings"].to_string();
    assert!(warnings.contains("database-definers"), "{warnings}");
    assert!(warnings.contains("database-collations"), "{warnings}");

    // What stays in place and what the apply changes.
    assert_eq!(adopt["home"], "/home/bob");
    assert_eq!(adopt["homeTarget"], "/home/bob");
    assert_eq!(
        adopt["databases"],
        json!([{ "name": "bob_wp", "engine": "mariadb" }])
    );
    assert_eq!(adopt["textRewrites"], json!([]));
    assert_eq!(
        adopt["maildirs"],
        json!([{ "address": "info@bob.example", "path": "/home/bob/mail/bob.example/info", "target": "/home/bob/mail/bob.example/info" }])
    );
    assert_eq!(
        adopt["utf8Folders"],
        json!([{ "path": format!("/home/bob/{ARCHIVE}"), "to": "/home/bob/mail/bob.example/info/.&BiMGMQY0BkoGQQ-" }])
    );
    assert_eq!(
        adopt["dovecotFiles"],
        json!(["/home/bob/mail/bob.example/info/dovecot.index.cache"])
    );
    let skipped = actions(adopt, "skip");
    assert!(
        skipped.contains(&("/home/bob/public_html/pipe".into(), "special-file".into())),
        "{skipped:?}"
    );
    assert!(
        skipped.contains(&(
            "/home/bob/public_html/config".into(),
            "symlink-escape".into()
        )),
        "{skipped:?}"
    );
    let trashed = actions(adopt, "trash");
    assert!(
        trashed.iter().any(|(p, _)| p == "/home/bob/.cpanel"),
        "{trashed:?}"
    );
    let rewritten = actions(adopt, "rewrite");
    assert!(
        rewritten.contains(&("/home/bob/public_html/.htaccess".into(), "htaccess".into())),
        "{rewritten:?}"
    );
    assert!(
        rewritten.contains(&("/home/bob/public_html/.user.ini".into(), "created".into())),
        "{rewritten:?}"
    );
    assert!(adopt["owners"]["others"].as_array().unwrap().is_empty());
    assert_eq!(
        adopt["backups"],
        json!(["/backup/2026-12-01/accounts/bob.tar.gz"])
    );
    assert_eq!(
        adopt["logs"],
        json!(["/var/log/apache2/domlogs/bob.example"])
    );
    assert!(
        adopt["filesystems"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f["device"].is_u64())
    );
    let edits = server.path(Path::new(READER)).join("edits");
    assert_eq!(mode_of(&edits), 0o700);

    // The edits are every change: the live home with them applied holds what a copy writes.
    assert_eq!(adopted(server.root(), adopt), copied(copy, expected));

    // What may be shown names counts only, never a hash.
    let shown = summary.to_string();
    assert!(!shown.contains("$6$") && !shown.contains("AAAA"), "{shown}");
    assert_eq!(
        summary["domains"],
        plan["domains"].as_array().unwrap().len()
    );
}

#[test]
fn the_detector_maps_the_live_read_of_a_cpanel_account() {
    let server = cpanel_server();
    server
        .file(
            "/etc/os-release",
            b"NAME=\"AlmaLinux\"\nID=\"almalinux\"\nVERSION_ID=\"9.4\"\n",
        )
        .file("/usr/local/cpanel/cpanel", b"")
        .file("/usr/local/cpanel/version", b"11.138.0.5\n")
        .file("/usr/bin/mariadb", b"")
        .file("/proc/mounts", b"/dev/md2 / ext4 rw 0 0\n");
    let detection = xpanel_lifecycle::inplace::panels::detect(&server).unwrap();
    let plan = xpanel_lifecycle::inplace::panels::plan(&server, &detection, &[], &[]).unwrap();
    let account = plan
        .inventory
        .accounts
        .iter()
        .find(|a| a.user == "bob")
        .unwrap_or_else(|| panic!("bob is mapped: {:?}", plan.refusals));
    assert_eq!(account.owner.as_deref(), Some("resel"));
    assert!(account.suspended);
    assert_eq!(account.shell, "full");
    assert!(account.limits.iter().any(|l| l.source_name == "MAXADDON"
        && l.source_value == "2"
        && l.xpanel_name.as_deref() == Some("addonDomains")));
    assert!(
        account
            .features
            .iter()
            .any(|f| f.source_name == "HASCGI" && f.enabled)
    );
    assert_eq!(account.mailboxes[0].address, "info@bob.example");
    assert_eq!(
        account.mailboxes[0].maildir,
        Path::new("/home/bob/mail/bob.example/info")
    );
    assert_eq!(account.databases[0].name, "bob_wp");
}

#[test]
fn a_hestia_account_reads_live_as_its_stream_and_leaves_its_panel_folders() {
    // The home belongs to whoever runs the test, so the login's ids are ones no such user has.
    let passwd = PASSWD.replace(":1001:1001:", ":40917:40917:");
    assert_ne!(passwd, PASSWD);
    let (key, cert) = crate::ssl_store::test_pair(&["bob.example", "www.bob.example"]);
    let records = [
        Item::Dir("./"),
        Item::File("./pam/passwd", b"bob:x:40917:40917::/home/bob:/bin/bash\n"),
        Item::File("./hestia/user.conf", b"NAME='Bob'\nPACKAGE='default'\nCONTACT='bob@bob.example'\nSUSPENDED='no'\nWEB_DOMAINS='3'\nDISK_QUOTA='2048'\n"),
        Item::File("./web/bob.example/hestia/web.conf", b"DOMAIN='bob.example' IP='192.0.2.7' ALIAS='www.bob.example' CUSTOM_DOCROOT='' BACKEND='PHP-8_2' SUSPENDED='no'\n"),
        Item::File("./web/bob.example/hestia/bob.example.crt", cert.as_bytes()),
        Item::File("./web/bob.example/hestia/bob.example.key", key.as_bytes()),
        Item::File("./mail/bob.example/hestia/mail.conf", b"DOMAIN='bob.example' DKIM='no' CATCHALL=''\n"),
        Item::File("./mail/bob.example/hestia/bob.example.conf", b"ACCOUNT='info' ALIAS='' FWD='' FWD_ONLY='' MD5='{SHA512-CRYPT}$6$x$y' QUOTA='100' SUSPENDED='no'\n"),
        Item::File("./db/bob_wp/hestia/db.conf", b"DB='bob_wp' DBUSER='bob_wp' MD5='*6BB4837EB74329105EE4568DDA7DC67ED2CA2AD9' HOST='localhost' TYPE='mysql' CHARSET='utf8mb4' SUSPENDED='no'\n"),
        Item::File("./hestia/error-pages", b"0a  usr/local/hestia/data/templates/web/skel/document_errors/50x.html\n0b  home/bob/web/bob.example/document_errors/404.html\n0a  home/bob/web/bob.example/document_errors/50x.html\n"),
    ];
    let home: [(&str, &[u8]); 6] = [
        ("web/bob.example/document_errors/404.html", b"our own page"),
        (
            "web/bob.example/document_errors/50x.html",
            b"the panel's page",
        ),
        ("web/bob.example/document_errors/img/logo.svg", b"<svg/>"),
        (".bashrc", b"export EDITOR=vi\n"),
        ("web/bob.example/public_html/index.php", b"<?php echo 1;"),
        ("mail/bob.example/info/cur/1", b"Subject: hi\n"),
    ];
    let dump = gz(b"CREATE TABLE t (id int);\n");
    let paths: Vec<String> = home.iter().map(|(rel, _)| format!("home/{rel}")).collect();
    let mut stream = records.to_vec();
    stream.push(Item::File("./db/bob_wp/bob_wp.mysql.sql.gz", &dump));
    stream.extend(home.iter().zip(&paths).map(|((_, b), p)| Item::File(p, b)));
    let mut server = Server::new();
    // The test's certificate is valid from the moment it was made.
    server.now = crate::cpanel_import::now_iso();
    server.file("/etc/passwd", passwd.as_bytes());
    for (rel, bytes) in home {
        server.file(&format!("/home/bob/{rel}"), bytes);
    }
    server
        .file("/home/bob/conf/web/bob.example/nginx.conf", b"server {}")
        .file("/home/bob/tmp/sess_1", b"session")
        .file("/home/bob/web/bob.example/logs/access.log", b"log")
        .file("/backup/bob.2026-12-01_05-00-00.tar", b"archive")
        .file("/backup/bob.log", b"backup log")
        .file("/backup/bobby.2026-12-01_05-00-00.tar", b"another account");
    server.stream = Some((
        gz(&tar_of(&records)),
        vec![("databases", "bob_wp\n".into())],
    ));
    server.answers = vec![(
        "SCHEMA_NAME = 'bob_wp'",
        "schema\tbob_wp\tutf8mb4\tutf8mb4_general_ci\t\n".into(),
    )];
    let before = snapshot(server.root());
    let (_, file) = server.read(Panel::Hestia, "bob");
    assert_eq!(snapshot(server.root()), before);
    let (plan, adopt) = (&file["plan"], &file["adopt"]);
    // The pair the in-place import installs lies beside the plan, never in it.
    let pairs = file["certificatePairs"].as_array().unwrap();
    assert_eq!(pairs.len(), 1, "{}", plan["warnings"]);
    assert_eq!(pairs[0]["domain"], "bob.example");
    let pem = |k: &str| pairs[0][k].as_str().unwrap_or_default().to_owned();
    assert!(pem("fullchainPem").contains(cert.trim()));
    assert!(pem("privateKeyPem").contains(key.trim()));
    assert_eq!(plan["certificates"][0]["hasKey"], true);
    assert!(!plan.to_string().contains("PRIVATE KEY"));
    let expected = plan_of(&gz(&tar_of(&stream))).unwrap().plan;
    for part in ["domains", "dbUsers", "mailboxes", "mail"] {
        assert_eq!(plan[part], expected[part], "{part}");
    }
    assert_eq!(plan["account"]["username"], expected["account"]["username"]);
    assert_eq!(plan["account"]["limits"], expected["account"]["limits"]);
    assert_eq!(plan["account"]["shell"], "/bin/bash");
    assert_eq!(plan["databases"][0]["sourceName"], "bob_wp");
    assert!(plan["account"]["limits"].as_array().unwrap().contains(
        &json!({ "sourceName": "WEB_DOMAINS", "sourceValue": "3", "xpanelName": "addonDomains" })
    ));
    let trashed = actions(adopt, "trash");
    assert!(
        trashed.contains(&("/home/bob/conf".into(), "panel-configuration".into())),
        "{trashed:?}"
    );
    assert!(
        trashed.contains(&("/home/bob/tmp".into(), "scratch-folder".into())),
        "{trashed:?}"
    );
    assert!(actions(adopt, "skip").contains(&(
        "/home/bob/web/bob.example/logs/access.log".into(),
        "web-log".into()
    )));
    assert_eq!(
        adopt["maildirs"][0]["path"],
        "/home/bob/mail/bob.example/info"
    );
    assert_eq!(
        adopt["backups"],
        json!(["/backup/bob.2026-12-01_05-00-00.tar"])
    );
    // The site's own error page, and what lies beside it, keep their address; the panel's go.
    let site = adopted(server.root(), adopt);
    let below = "web/bob.example/public_html";
    assert_eq!(
        site[&format!("{below}/error/404.html")],
        b"our own page",
        "{adopt}"
    );
    assert_eq!(site[&format!("{below}/error/img/logo.svg")], b"<svg/>");
    let shown = String::from_utf8_lossy(&site[&format!("{below}/.htaccess")]).into_owned();
    assert!(
        shown.contains("ErrorDocument 404 /error/404.html"),
        "{shown}"
    );
    assert!(!site.keys().any(|f| f.contains("50x.html")), "{site:?}");
    // HestiaCP's home is root's: the account's ids are its login's, and the home's owner is
    // another owner, whose entries stay theirs.
    assert_eq!(adopt["owners"]["uid"], 40917);
    assert_eq!(adopt["owners"]["gid"], 40917);
    assert!(!adopt["owners"]["others"].as_array().unwrap().is_empty());
    // The stream script's scratch folder goes with the read.
    let folder = server.path(Path::new(READER));
    let left: Vec<String> = std::fs::read_dir(folder)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(!left.iter().any(|n| n.starts_with("stream-")), "{left:?}");
}

#[test]
fn an_account_whose_owner_would_be_root_is_refused() {
    let server = Server::new();
    server
        .file("/etc/passwd", b"site:x:0:0::/srv/site:/bin/bash\n")
        .file(
            "/etc/nginx/sites-enabled/site.conf",
            b"server {\n  listen 80;\n  server_name site.example;\n  root /srv/site/public;\n}\n",
        )
        .file("/srv/site/public/index.html", b"site");
    let out = server.path(Path::new(READER)).join("plan.json");
    let err = read(
        &server,
        &Request {
            panel: Panel::Generic,
            account: "site".into(),
            user: None,
            out: out.clone(),
            programs: None,
        },
        NOW,
        &|_| Vec::new(),
    )
    .unwrap_err();
    assert!(err.message.contains("belongs to root"), "{}", err.message);
    assert!(!out.exists(), "no plan file is written");
}

#[test]
fn a_server_with_no_panel_reads_its_sites_and_names_the_databases_it_cannot_assign() {
    let mut server = Server::new();
    server
        .file("/etc/passwd", b"site:x:1005:1005::/srv/site:/bin/bash\n")
        .file(
            "/etc/nginx/nginx.conf",
            b"http {\n  include /etc/nginx/sites-enabled/*;\n}\n",
        )
        .file(
            "/etc/apache2/apache2.conf",
            b"IncludeOptional sites-enabled/*.conf\n",
        )
        .file(
            "/etc/nginx/sites-enabled/site.conf",
            b"server {\n  listen 80;\n  server_name site.example www.site.example;\n  root /srv/site/public;\n  include snippets/staff.conf;\n  location ~ \\.php$ { fastcgi_pass unix:/run/php/php8.2-fpm.sock; }\n}\nserver { server_name other.example; root /var/www/other; }\n",
        )
        .file(
            "/etc/apache2/sites-enabled/blog.conf",
            b"<VirtualHost *:80>\n  ServerName blog.example\n  ServerAlias www.blog.example\n  DocumentRoot /srv/site/blog\n  <FilesMatch \\.php$>\n    SetHandler \"proxy:unix:/run/php/php8.1-fpm.sock|fcgi://localhost\"\n  </FilesMatch>\n</VirtualHost>\n",
        )
        .file(
            "/etc/nginx/snippets/staff.conf",
            b"auth_basic Staff; auth_basic_user_file /etc/nginx/staff; location / { try_files $uri /index.php; }",
        )
        .file("/srv/site/public/index.php", b"<?php require '/srv/site/config.php';")
        .file("/srv/site/config.php", b"<?php $db = 'shop';")
        .file("/srv/site/blog/index.html", b"blog");
    server.answers = vec![(
        "SCHEMA_NAME NOT IN",
        "schema\tshop\t10\nschema\twp\t10\n".into(),
    )];
    let before = snapshot(server.root());
    let (_, file) = server.read(Panel::Generic, "site");
    assert_eq!(snapshot(server.root()), before);
    let (plan, adopt) = (&file["plan"], &file["adopt"]);
    assert_eq!(
        names(&plan["domains"], &["name", "kind", "docRoot", "phpVersion"]),
        vec![
            json!(["blog.example", "primary", "blog", "8.1"]),
            json!(["site.example", "addon", "public", "8.2"]),
        ]
    );
    assert_eq!(plan["databases"], json!([]));
    let warnings = plan["warnings"].to_string();
    assert!(
        warnings.contains("databases-unassigned") && warnings.contains("shop, wp"),
        "{warnings}"
    );
    // Its files are read where they lie: what its web server adds is named, not written.
    assert!(
        warnings.contains("/ of site.example asks for a password")
            && warnings.contains("RewriteRule ^ /index.php [END]"),
        "{warnings}"
    );
    assert_eq!(adopt["home"], "/srv/site");
    assert_eq!(adopt["homeTarget"], "/home/site");
    assert_eq!(adopt["textRewrites"], json!(["/srv/site/public/index.php"]));
}

#[test]
fn a_cloudpanel_site_reads_live_by_the_panels_records_and_its_home_stays() {
    use crate::cpanel_import::cloudpanel::tests::{ANSWERS, server};
    let mut server = Server {
        dir: server(),
        answers: ANSWERS.map(|(key, rows)| (key, rows.to_owned())).into(),
        ..Server::new()
    };
    server.answers.push((
        "SCHEMA_NAME = 'shop_live'",
        "schema\tshop_live\tutf8mb4\tutf8mb4_unicode_ci\t\n".into(),
    ));
    let out = server.path(Path::new(READER));
    (std::fs::DirBuilder::new().recursive(true).mode(0o700))
        .create(out)
        .unwrap();
    // What nginx alone knows of the site: an address handed to the site's code, and a folder behind a
    // password.
    let config = "/etc/nginx/sites-enabled/shop.example.conf";
    let text = std::fs::read_to_string(server.path(Path::new(config))).unwrap();
    let at = text.rfind("  location ~ ").unwrap();
    let rules = "  location / { try_files $uri $uri/ /index.php?$args; }\n  \
         location /private/ { auth_basic Staff; auth_basic_user_file /etc/nginx/staff.pass; }\n";
    let text = format!("{}{rules}{}", &text[..at], &text[at..]);
    server
        .file(config, text.as_bytes())
        .file("/etc/nginx/staff.pass", b"ann:abJnggxhB/yWI\n")
        .file(
            "/home/shop/htdocs/shop.example/public/private/a.html",
            b"staff",
        );
    // The site is put out release by release: a link names the current one.
    let home = server.path(Path::new("/home/shop"));
    std::fs::create_dir(home.join("releases")).unwrap();
    std::fs::rename(home.join("htdocs/shop.example"), home.join("releases/r1")).unwrap();
    std::os::unix::fs::symlink("../releases/r1", home.join("htdocs/shop.example")).unwrap();
    let before = snapshot(server.root());
    let (_, file) = server.read(Panel::Cloudpanel, "shop");
    assert_eq!(snapshot(server.root()), before);
    let (plan, adopt) = (&file["plan"], &file["adopt"]);
    assert_eq!(
        names(&plan["domains"], &["name", "kind", "docRoot", "phpVersion"]),
        vec![json!([
            "shop.example",
            "primary",
            "htdocs/shop.example/public",
            "8.2"
        ])]
    );
    assert_eq!(
        names(&plan["databases"], &["name"]),
        vec![json!(["shop_live"])]
    );
    assert_eq!(adopt["home"], "/home/shop");
    assert_eq!(adopt["homeTarget"], "/home/shop");
    let said = file.to_string();
    assert!(!said.contains("-word"), "no plain password is read: {said}");
    for code in [
        "protected-directory-open",
        "password-file-missing",
        "php-settings-above-site",
    ] {
        assert!(!said.contains(code), "{said}");
    }
    let made = actions(adopt, "rewrite");
    let root = "/home/shop/releases/r1/public";
    for path in [
        format!("{root}/.htaccess"),
        format!("{root}/private/.htaccess"),
    ] {
        assert!(made.iter().any(|(at, _)| *at == path), "{path}: {made:?}");
    }
}

#[test]
fn a_site_outside_the_home_of_its_owner_is_named_and_is_not_the_main_one() {
    let server = Server::new();
    server
        .file("/etc/passwd", b"site:x:1005:1005::/srv/site:/bin/bash\n")
        .file("/etc/owners", b"/srv/site 1005\n/var/www/extra 1005\n")
        .file(
            "/etc/nginx/nginx.conf",
            b"http {\n  include conf.d/*.conf;\n}\n",
        )
        .file(
            "/etc/nginx/conf.d/all.conf",
            b"server { server_name site.example; root /srv/site/www; }\nserver { server_name extra.example; root /var/www/extra; }\nserver { server_name lost.example; root /var/www/gone; }\n",
        )
        .file("/srv/site/www/index.html", b"site")
        .file("/var/www/extra/index.html", b"extra");
    let (_, file) = server.read(Panel::Generic, "site");
    let plan = &file["plan"];
    let warnings = plan["warnings"].to_string();
    assert!(
        warnings.contains("docroot-outside-home") && warnings.contains("/var/www/extra"),
        "{warnings}"
    );
    assert!(
        warnings.contains("lost.example (/var/www/gone)"),
        "{warnings}"
    );
    assert_eq!(plan["domains"][0]["name"], "site.example");
    assert_eq!(plan["domains"][0]["docRoot"], "www");
}

#[test]
fn a_query_and_an_account_name_take_only_plain_names() {
    assert_eq!(literal("bob_wp").unwrap(), "'bob_wp'");
    assert_eq!(prefix_pattern("bob").unwrap(), "'bob\\_%'");
    assert!(prefix_pattern("b'ob").is_err());
    for bad in ["", "a'b", "a b", "a\\b", &"x".repeat(65)] {
        assert!(literal(bad).is_err(), "{bad}");
    }
    for bad in ["../x", "-x", ".x", "a/b", "a b"] {
        assert!(check_account(bad).is_err(), "{bad}");
    }
    assert!(check_account("bob.example").is_ok());
}

/// A plan's files as the in-place move leaves them below the home, and as a copy writes them,
/// mail left out: the mail stores outside the home move by `adopt.maildirs`.
fn compare_home(server: &Server, adopt: &Value, copy: BTreeMap<String, Vec<u8>>, plan: &Value) {
    let copy: BTreeMap<String, Vec<u8>> = copied(copy, plan)
        .into_iter()
        .filter(|(k, _)| !k.starts_with("mail/"))
        .collect();
    let live: BTreeMap<String, Vec<u8>> = adopted(server.root(), adopt)
        .into_iter()
        .filter(|(k, _)| !k.starts_with("mail/"))
        .collect();
    assert_eq!(live, copy);
}

#[test]
fn a_plesk_subscription_reads_live_where_its_folders_lie_and_its_home_moves_beside_home() {
    use crate::cpanel_import::plesk::tests::{described, passwords};
    let pd = passwords();
    let bare = described(false);
    let records = [
        Item::Dir("./"),
        Item::File("./backup_pd_1.tzst", &pd),
        Item::File("./backup_info_1.xml", bare.as_bytes()),
        Item::File("./dump-header", b"x"),
    ];
    let config: &[u8] = b"<?php define('ROOT', '/var/www/vhosts/shop.example/httpdocs');";
    let home: [(&str, &[u8]); 5] = [
        ("httpdocs/index.php", b"<?php echo 1;"),
        ("httpdocs/feed.xml", b"<rss/>"),
        ("httpdocs/private/.htaccess", b"Options -Indexes\n"),
        ("httpdocs/config.php", config),
        ("blog.shop.example/index.html", b"blog"),
    ];
    let sql = gz(b"CREATE TABLE t (id int);\n");
    let paths: Vec<String> = home.iter().map(|(rel, _)| format!("home/{rel}")).collect();
    let mut stream = records.to_vec();
    stream.push(Item::File("./databases/shop_db.sql.gz", &sql));
    stream.extend(home.iter().zip(&paths).map(|((_, b), p)| Item::File(p, b)));
    stream.extend([
        Item::File("mail/shop.example/info/.qmail", b"| true"),
        Item::File("mail/shop.example/info/Maildir/cur/1", b"Subject: one\n"),
        Item::File(
            "mail/shop.example/info/Maildir/subscriptions",
            "مرحبا\n".as_bytes(),
        ),
    ]);
    let mut server = Server::new();
    for (rel, bytes) in home {
        server.file(&format!("/var/www/vhosts/shop.example/{rel}"), bytes);
    }
    server
        .file(
            "/etc/passwd",
            b"uploads:x:10001:1003::/var/www/vhosts/shop.example/httpdocs:/bin/false\nshopuser:x:10001:1003::/var/www/vhosts/shop.example:/bin/false\n",
        )
        .file("/var/www/vhosts/shop.example/logs/access_log", b"x")
        .file("/var/www/vhosts/shop.example/conf/httpd.conf", b"panel")
        .file("/var/qmail/mailnames/shop.example/info/.qmail", b"| true")
        .file(
            "/var/qmail/mailnames/shop.example/info/Maildir/cur/1",
            b"Subject: one\n",
        )
        .file(
            "/var/qmail/mailnames/shop.example/info/Maildir/subscriptions",
            "مرحبا\n".as_bytes(),
        );
    let members = "var/www/vhosts/shop.example/httpdocs\0var/www/vhosts/shop.example/blog.shop.example\0var/www/vhosts/shop.example/logs\0var/qmail/mailnames/shop.example\0";
    server.stream = Some((
        gz(&tar_of(&records)),
        vec![
            ("databases", "shop_db\n".into()),
            ("members", members.into()),
        ],
    ));
    server.answers = vec![(
        "SCHEMA_NAME = 'shop_db'",
        "schema\tshop_db\tutf8mb4\tutf8mb4_general_ci\t\n".into(),
    )];
    let before = snapshot(server.root());
    let (_, file) = server.read(Panel::Plesk, "shop.example");
    assert_eq!(snapshot(server.root()), before);
    let (plan, adopt) = (&file["plan"], &file["adopt"]);
    let (from_stream, copy) = staged(&gz(&tar_of(&stream)));
    let expected = &from_stream.plan;
    for part in ["domains", "dbUsers", "mailboxes", "mail"] {
        assert_eq!(plan[part], expected[part], "{part}");
    }
    assert_eq!(
        names(&plan["databases"], &["name", "sourceName"]),
        names(&expected["databases"], &["name", "sourceName"])
    );
    let user = plan["account"]["username"].as_str().unwrap();
    assert_eq!(adopt["home"], "/var/www/vhosts/shop.example");
    // The login's own ids, not those of the folder, which has the web server's group on Plesk.
    assert_eq!(adopt["owners"]["uid"], 10001);
    assert_eq!(adopt["owners"]["gid"], 1003);
    assert_eq!(adopt["homeTarget"], format!("/home/{user}"));
    assert_eq!(
        adopt["maildirs"],
        json!([{ "address": "info@shop.example", "path": "/var/qmail/mailnames/shop.example/info/Maildir", "target": format!("/home/{user}/mail/shop.example/info") }])
    );
    assert_eq!(
        adopt["textRewrites"],
        json!(["/var/www/vhosts/shop.example/httpdocs/config.php"])
    );
    assert!(actions(adopt, "trash").contains(&(
        "/var/www/vhosts/shop.example/conf".into(),
        "not-the-subscription-user".into()
    )));
    assert!(
        actions(adopt, "skip")
            .contains(&("/var/www/vhosts/shop.example/logs".into(), "web-log".into()))
    );
    compare_home(&server, adopt, copy, expected);
}

#[test]
fn a_plesk_subscription_behind_a_link_reads_live_where_psa_conf_puts_it() {
    use crate::cpanel_import::plesk::tests::{described, passwords};
    let xml = described(false).replacen(
        "<client",
        r#"<dump-info><cp-description><directories vhosts="/srv/sites"/></cp-description></dump-info><client"#,
        1,
    );
    let (pd, folders) = (
        passwords(),
        "/srv/sites/shop.example\n/disk2/shop.example\n",
    );
    let mut server = Server::new();
    server
        .file(
            "/etc/psa/psa.conf",
            b"# paths\nHTTPD_VHOSTS_D /srv/sites\nDUMP_D /srv/dumps\n",
        )
        .file(
            "/etc/passwd",
            b"shopuser:x:10001:1003::/srv/sites/shop.example:/bin/false\n",
        )
        .file("/disk2/shop.example/httpdocs/index.php", b"<?php echo 1;")
        .file("/srv/dumps/domains/shop.example/x.xml", b"x")
        .file("/srv/sites/system/shop.example/logs/access_log", b"x")
        .file(
            "/srv/mail/shop.example/info/Maildir/cur/1",
            b"Subject: one\n",
        );
    let real = server.path(Path::new("/disk2/shop.example"));
    server.link("/srv/sites/shop.example", real.to_str().unwrap());
    server.stream = Some((
        gz(&tar_of(&[
            Item::File("./vhost", folders.as_bytes()),
            Item::File("./backup_pd_1.tzst", &pd),
            Item::File("./backup_info_1.xml", xml.as_bytes()),
        ])),
        vec![
            ("vhost", folders.into()),
            (
                "members",
                "disk2/shop.example/httpdocs\0srv/mail/shop.example\0".into(),
            ),
        ],
    ));
    let (_, file) = server.read(Panel::Plesk, "shop.example");
    let adopt = &file["adopt"];
    assert_eq!(adopt["home"], "/disk2/shop.example");
    assert_eq!(adopt["owners"]["uid"], 10001);
    assert_eq!(
        adopt["maildirs"][0]["path"],
        "/srv/mail/shop.example/info/Maildir"
    );
    assert_eq!(adopt["backups"], json!(["/srv/dumps/domains/shop.example"]));
    assert_eq!(
        adopt["logs"],
        json!(["/srv/sites/system/shop.example/logs/access_log"])
    );
}

#[test]
fn a_live_plesk_site_keeps_the_php_settings_its_neighbour_does_not_have() {
    use crate::cpanel_import::plesk::tests::{described, passwords};
    let php = |values: &str| {
        format!(
            r#"<limits-and-permissions><scripting php="true" php_handler_id="plesk-php83-fpm" php_version="8.3"/></limits-and-permissions><php-settings>{values}</php-settings>"#
        )
    };
    let set = |name: &str, value: &str| {
        format!("<setting><name>{name}</name><value>{value}</value></setting>")
    };
    let both = set("display_errors", "off");
    let blog = r#"<phosting www-root="blog.shop.example"/>"#;
    let main = [
        &both,
        &set("memory_limit", "300M"),
        &set("post_max_size", "64M"),
    ];
    let xml = described(false)
        .replacen(
            "<content>",
            &format!("{}<content>", php(&main.map(String::as_str).concat())),
            1,
        )
        .replacen(
            blog,
            &blog.replace("/>", &format!(">{}</phosting>", php(&both))),
            1,
        );
    let mut server = Server::new();
    server
        .file(
            "/etc/passwd",
            b"shopuser:x:10001:1003::/var/www/vhosts/shop.example:/bin/false\n",
        )
        .file("/var/www/vhosts/shop.example/httpdocs/index.php", b"<?php")
        .file(
            "/var/www/vhosts/shop.example/httpdocs/.user.ini",
            b"post_max_size = 8M\n",
        )
        .file(
            "/var/www/vhosts/shop.example/blog.shop.example/index.php",
            b"<?php",
        );
    server.stream = Some((
        gz(&tar_of(&[
            Item::File("./backup_pd_1.tzst", &passwords()),
            Item::File("./backup_info_1.xml", xml.as_bytes()),
        ])),
        vec![(
            "members",
            "var/www/vhosts/shop.example/httpdocs\0var/www/vhosts/shop.example/blog.shop.example\0"
                .into(),
        )],
    ));
    let (_, file) = server.read(Panel::Plesk, "shop.example");
    let files = adopted(server.root(), &file["adopt"]);
    let ini = String::from_utf8_lossy(&files["httpdocs/.user.ini"]);
    assert!(ini.contains("\nmemory_limit = 300M\n"), "{ini}");
    // The folder's own value stays, and what both sites have is their pool's.
    assert!(ini.starts_with("post_max_size = 8M\n"), "{ini}");
    assert!(
        !ini.contains("64M") && !ini.contains("display_errors"),
        "{ini}"
    );
    assert!(!files.contains_key("blog.shop.example/.user.ini"));
}

#[test]
fn a_cyberpanel_site_reads_live_from_its_home_and_its_mail_store() {
    use crate::cpanel_import::cyberpanel::tests::META;
    let grants = json!({
        "left_out": [["backup", 7], ["logs", 1]],
        "grants": "GRANT USAGE ON *.* TO `shope_wp`@`localhost` IDENTIFIED BY PASSWORD '*2470C0C06DEE42FD1618BB99005ADCA2EC9D1E19';\nGRANT ALL PRIVILEGES ON `shope\\_wp`.* TO `shope_wp`@`localhost`;\n",
    })
    .to_string();
    let records = [
        Item::Dir("./"),
        Item::File("./blog.shop.example.vhost.conf", b"x"),
        Item::File("./stream.json", grants.as_bytes()),
        Item::File("./vhost.conf", b"x"),
        Item::File("./meta.xml", META.as_bytes()),
    ];
    let config: &[u8] = b"<?php define('ABSPATH', '/home/shop.example/public_html/');";
    let home: [(&str, &[u8]); 5] = [
        ("backup/old site.zip", b"the customer's own"),
        ("logs/notes.txt", b"the customer's own"),
        ("public_html/index.php", b"<?php echo 1;"),
        ("public_html/wp-config.php", config),
        ("blog/index.html", b"blog"),
    ];
    let sql = gz(b"CREATE TABLE t (id int);\n");
    let paths: Vec<String> = home
        .iter()
        .map(|(rel, _)| format!("public_html/{rel}"))
        .collect();
    let mut stream = records.to_vec();
    stream.push(Item::File("./shope_wp.sql.gz", &sql));
    stream.extend(home.iter().zip(&paths).map(|((_, b), p)| Item::File(p, b)));
    stream.push(Item::File("vmail/info/Maildir/cur/1", b"Subject: hi\n"));
    let archive = "backup-shop.example-12.27.2026_10-20-30.tar.gz";
    let mut server = Server::new();
    for (rel, bytes) in home {
        server.file(&format!("/home/shop.example/{rel}"), bytes);
    }
    server
        .file(
            "/etc/passwd",
            b"shope1234:x:5001:5001::/home/shop.example:/bin/bash\n",
        )
        .file("/home/shop.example/logs/shop.example.access_log", b"x")
        .file("/home/shop.example/backup/status", b"Completed")
        .file(&format!("/home/shop.example/backup/{archive}"), b"archive")
        .file(
            "/home/vmail/shop.example/info/Maildir/cur/1",
            b"Subject: hi\n",
        );
    server.stream = Some((
        gz(&tar_of(&records)),
        vec![
            ("databases", "shope_wp\n".into()),
            (
                "excluded",
                format!("logs/shop.example.access_log\nbackup/status\nbackup/{archive}\n"),
            ),
            (
                "certificates",
                "/etc/letsencrypt/live/blog.shop.example/fullchain.pem\n".into(),
            ),
        ],
    ));
    server.answers = vec![(
        "SCHEMA_NAME = 'shope_wp'",
        "schema\tshope_wp\tutf8mb4\tutf8mb4_general_ci\t\n".into(),
    )];
    let before = snapshot(server.root());
    let (_, file) = server.read(Panel::Cyberpanel, "shop.example");
    assert_eq!(snapshot(server.root()), before);
    let (plan, adopt) = (&file["plan"], &file["adopt"]);
    let (from_stream, mut copy) = staged(&gz(&tar_of(&stream)));
    let expected = &from_stream.plan;
    for part in ["domains", "dbUsers", "mailboxes", "mail"] {
        assert_eq!(plan[part], expected[part], "{part}");
    }
    assert_eq!(
        plan["webmail"],
        json!([{ "mailbox": "info@shop.example", "contacts": 1, "groups": 0, "identities": 0 }])
    );
    let place = &plan["webmailFrom"];
    assert_eq!(place["kind"], "server");
    assert_eq!(place["panel"], "cyberpanel");
    assert_eq!(place["domains"], json!(["shop.example"]));
    let user = plan["account"]["username"].as_str().unwrap();
    assert_eq!(adopt["home"], "/home/shop.example");
    assert_eq!(adopt["owners"]["uid"], 5001);
    assert_eq!(adopt["owners"]["gid"], 5001);
    assert_eq!(adopt["homeTarget"], format!("/home/{user}"));
    assert_eq!(
        adopt["maildirs"][0]["path"],
        "/home/vmail/shop.example/info/Maildir"
    );
    assert_eq!(
        adopt["certificates"],
        json!(["/etc/letsencrypt/live/blog.shop.example/fullchain.pem"])
    );
    assert_eq!(
        adopt["textRewrites"][0],
        "/home/shop.example/public_html/wp-config.php"
    );
    // The panel's own files leave the folders the customer has files in too.
    let log = "/home/shop.example/logs/shop.example.access_log";
    assert!(actions(adopt, "skip").contains(&(log.into(), "web-log".into())));
    assert_eq!(adopt["logs"], json!([log]));
    let status = (
        "/home/shop.example/backup/status".into(),
        "source-excluded".into(),
    );
    assert_eq!(actions(adopt, "trash"), [status]);
    assert_eq!(
        adopt["backups"],
        json!([format!("/home/shop.example/backup/{archive}")])
    );
    // The adoption moves the archive to the account's backups by another step than the edits.
    copy.insert(format!("backup/{archive}"), b"archive".to_vec());
    compare_home(&server, adopt, copy, expected);
}

#[test]
fn an_aapanel_site_reads_live_and_its_folder_becomes_the_home() {
    let mut described = crate::cpanel_import::aapanel::tests::site();
    for list in [
        "bindings",
        "children",
        "ftp",
        "mailboxes",
        "forwards",
        "replies",
    ] {
        described[list] = json!([]);
    }
    let described = described.to_string();
    let mut server = Server::new();
    let site = "/data/web/bob";
    // Bytes of an old character set beside the socket the code names.
    let code = b"<?php mysql_connect('localhost:/tmp/mysql.sock'); // \xe3\xd1";
    server
        .file(&format!("{site}/public/db.php"), code)
        .file(&format!("{site}/public/plain.php"), b"<?php // \xe3\xd1")
        .file(
            &format!("{site}/public/.user.ini"),
            b"open_basedir=/data/web/bob/:/tmp/",
        )
        .file(&format!("{site}/backup_2012/old.sql"), b"rows")
        .file(
            &format!("{site}/public/staff/.htaccess"),
            b"AuthType Basic\nAuthUserFile \"/home/bob/.htpasswds/staff/passwd\"\nrequire valid-user\n",
        )
        .file(
            &format!("{site}/public/team/.htaccess"),
            b"AuthType Basic\nAuthUserFile /www/server/pass/team.pass\nrequire valid-user\n",
        )
        .file("/www/server/pass/team.pass", b"")
        .file("/www/wwwlogs/bob.example-access_log", b"GET /")
        .file("/www/wwwlogs/bob.example.org.log", b"another site's")
        .file("/www/backup/site/bob.example/old.tar.gz", b"archive")
        .file(
            "/www/server/panel/vhost/cert/bob.example/fullchain.pem",
            b"x",
        )
        .file("/etc/passwd", passwd_of_runner().as_bytes());
    server.stream = Some((
        gz(&tar_of(&[
            Item::Dir("./"),
            Item::File("./aapanel.json", described.as_bytes()),
        ])),
        vec![
            ("databases", "bob-site.db\n".into()),
            ("folder", site[1..].to_owned()),
        ],
    ));
    let mut facts = String::from("command\t/usr/bin/php\t8.2\n");
    for value in ["memory_limit=300M", "default_charset="] {
        facts.push_str(&format!(
            "php\t/www/server/php/82/sbin/php-fpm\t8.2\t{value}\n"
        ));
    }
    server.answers = vec![
        ("facts", facts + "read\n"),
        (
            "SCHEMA_NAME = 'bob-site.db'",
            "schema\tbob-site.db\tutf8mb4\tutf8mb4_general_ci\t\n".into(),
        ),
    ];
    for name in [b"\xe3\xd1.gif".to_vec(), b"\xd1.gif".to_vec()] {
        let folder = server.path(Path::new(&format!("{site}/public")));
        std::fs::write(folder.join(std::ffi::OsString::from_vec(name)), b"GIF").unwrap();
    }
    let before = snapshot(server.root());
    let (_, file) = server.read(Panel::Aapanel, "bob.example");
    assert_eq!(snapshot(server.root()), before);
    let (plan, adopt) = (&file["plan"], &file["adopt"]);
    assert_eq!(plan["sourceUsername"], "bob", "who owns the folder");
    assert_eq!(plan["domains"][0]["docRoot"], "public");
    assert_eq!(adopt["home"], site);
    let user = plan["account"]["username"].as_str().unwrap();
    assert_eq!(adopt["homeTarget"], format!("/home/{user}"));
    assert_eq!(
        adopt["textRewrites"],
        json!([
            format!("{site}/public/.user.ini"),
            format!("{site}/public/db.php")
        ]),
        "only the files that name the folder or the socket"
    );
    assert_eq!(
        adopt["logs"],
        json!(["/www/wwwlogs/bob.example-access_log"])
    );
    assert_eq!(
        adopt["backups"],
        json!(["/www/backup/site/bob.example"]),
        "{adopt}"
    );
    let warned = |code: &str| -> Vec<&str> {
        let all = plan["warnings"].as_array().unwrap().iter();
        let all = all.filter(|w| w["code"] == code);
        all.filter_map(|w| w["message"].as_str()).collect()
    };
    let lost = warned("password-file-missing");
    assert_eq!(lost.len(), 1, "{lost:?}");
    assert!(lost[0].starts_with("public/staff asks"), "{lost:?}");
    // One notice for all names that are no text, however many a site has.
    let names = warned("control-chars");
    assert_eq!(names.len(), 1, "{names:?}");
    assert!(names[0].ends_with(" (entries: 2)"), "{names:?}");
    let ini = &plan["domains"][0]["phpIni"];
    assert_eq!(ini["memory_limit"], "300M", "{ini}");
    assert_eq!(ini["default_charset"], "", "{ini}");
}

/// Most sites of aaPanel: visitors reach the whole folder, so it becomes `public_html` and what the
/// account has beside it is made in its new home.
#[test]
fn an_aapanel_site_served_whole_becomes_the_public_html_of_its_home() {
    let mut described = crate::cpanel_import::aapanel::tests::site();
    let served = described["config"].as_str().unwrap();
    described["config"] =
        json!(served.replace("root /data/web/bob/public;", "root /data/web/bob;"));
    described["children"] = json!([]);
    // Another site has this database in the panel's records, and one user signs in to both.
    described["shared_databases"] = json!(["ann_db"]);
    let grants = described["grants"].as_str().unwrap();
    described["grants"] = json!(format!(
        "{grants}\nGRANT ALL PRIVILEGES ON `ann\\_db`.* TO `bob_u`@`localhost`;\n\
         GRANT SELECT ON `bob-site.db`.`orders` TO `bob_u`@`localhost`;\n\
         GRANT SELECT ON `bob-site.db`.`orders` TO `bob_r`@`localhost`;"
    ));
    let described = described.to_string();
    let site = "/data/web/bob";
    let mut server = Server::new();
    server
        .file(&format!("{site}/index.php"), b"<?php // /data/web/bob/up")
        .file(&format!("{site}/public/up/a.txt"), b"a")
        .file(&format!("{site}/forum/index.php"), b"forum")
        .file(&format!("{site}/admin/index.php"), b"staff")
        .file("/www/vmail/bob.example/info/cur/1", b"Subject: hi\n")
        .file("/etc/passwd", passwd_of_runner().as_bytes());
    server.stream = Some((
        gz(&tar_of(&[
            Item::Dir("./"),
            Item::File("./aapanel.json", described.as_bytes()),
        ])),
        vec![
            ("databases", "bob-site.db\nann_db\n".into()),
            ("folder", site[1..].to_owned()),
            ("mail", "bob.example\twww/vmail/bob.example\n".into()),
        ],
    ));
    let schema = |db: &str| format!("schema\t{db}\tutf8mb4\tutf8mb4_general_ci\t\n");
    server.answers = vec![
        ("SCHEMA_NAME = 'bob-site.db'", schema("bob-site.db")),
        ("SCHEMA_NAME = 'ann_db'", schema("ann_db")),
    ];
    let (_, file) = server.read(Panel::Aapanel, "bob.example");
    let (plan, adopt) = (&file["plan"], &file["adopt"]);
    let user = plan["account"]["username"].as_str().unwrap();
    assert_eq!(adopt["home"], site);
    assert_eq!(adopt["homeTarget"], format!("/home/{user}"));
    assert_eq!(adopt["place"], "public_html");
    let roots: BTreeMap<&str, &str> = (plan["domains"].as_array().unwrap().iter())
        .filter_map(|d| Some((d["name"].as_str()?, d["docRoot"].as_str()?)))
        .collect();
    assert_eq!(roots["bob.example"], "public_html");
    assert_eq!(roots["forum.example"], "public_html/forum");
    let folder = |login: &str| {
        let all = plan["ftpAccounts"].as_array().unwrap();
        let one = all.iter().find(|f| f["sourceLogin"] == login);
        one.unwrap_or_else(|| panic!("{login}: {all:?}"))["ftpDir"].clone()
    };
    assert_eq!(folder("uploads"), "public_html/public/up");
    let store = &adopt["maildirs"][0];
    assert_eq!(store["path"], "/www/vmail/bob.example/info");
    assert_eq!(
        store["target"],
        format!("/home/{user}/mail/bob.example/info")
    );
    assert_eq!(
        adopt["textRewrites"],
        json!([format!("{site}/index.php")]),
        "where the file lies until its folder is renamed"
    );
    // What the reader makes beside the folder has its place in the new home already.
    let made: Vec<(String, String)> = actions(adopt, "rewrite");
    let beside = format!("/home/{user}/.htpasswds/");
    assert!(
        made.iter().any(|(path, _)| path.starts_with(&beside)),
        "{made:?}"
    );
    for (path, _) in &made {
        assert!(
            path.starts_with(&beside) || path.starts_with(&format!("{site}/")),
            "{path}"
        );
    }
    let codes = names(&plan["warnings"], &["code"]);
    assert!(
        !codes.contains(&json!(["password-file-missing"])),
        "the reader makes that file: {codes:?}"
    );
    // One database has one account where it lies; its user keeps what is the account's.
    let databases = names(&plan["databases"], &["sourceName"]);
    assert_eq!(databases, [json!(["bob-site.db"])]);
    let grants = plan["dbUsers"][0]["grants"].as_array().unwrap();
    assert_eq!(grants.len(), 1, "{grants:?}");
    // The conversion gives the rights on one table again, to a user with no others too.
    let reader = plan["dbUsers"].as_array().unwrap();
    let reader = reader.iter().find(|u| u["sourceName"] == "bob_r").unwrap();
    assert_eq!(reader["grants"], json!([]));
    assert!(!plan["warnings"].to_string().contains("table-level grant"));
    let shared: Vec<&str> = (plan["warnings"].as_array().unwrap().iter())
        .filter(|w| w["code"] == "database-shared")
        .filter_map(|w| w["message"].as_str())
        .collect();
    assert!(
        shared.len() == 1 && shared[0].ends_with("ann_db"),
        "{shared:?}"
    );

    // The engine gives a name where the usual one is taken on the server.
    let folder = server.path(Path::new(READER)).with_file_name("named");
    std::fs::create_dir(&folder).unwrap();
    let out = folder.join("plan.json");
    let named = |panel: Panel, user: &str| {
        let request = Request {
            panel,
            account: "bob.example".into(),
            user: Some(user.into()),
            out: out.clone(),
            programs: None,
        };
        read(&server, &request, NOW, &|_| Vec::new())
    };
    named(Panel::Aapanel, "bob2").unwrap();
    let file: Value = serde_json::from_slice(&std::fs::read(&out).unwrap()).unwrap();
    assert_eq!(file["plan"]["account"]["username"], "bob2");
    assert_eq!(file["adopt"]["homeTarget"], "/home/bob2");
    assert!(named(Panel::Aapanel, "../bob").is_err());
}

#[test]
fn the_mail_folder_of_an_aapanel_domain_without_a_site_goes_into_a_home_with_an_empty_site() {
    let store = "/www/vmail/bob.example";
    let mut described = crate::cpanel_import::aapanel::tests::site();
    for none in [
        "children",
        "bindings",
        "ports",
        "ftp",
        "names",
        "cron_own",
        "tasks_left",
    ] {
        described[none] = json!([]);
    }
    for none in ["config", "ends", "cron"] {
        described[none] = json!("");
    }
    for folder in ["folder", "real", "served"] {
        described[folder] = json!(store);
    }
    described["mail_only"] = json!(true);
    let mut server = Server::new();
    server
        .file(&format!("{store}/info/cur/1"), b"Subject: hi\n")
        .file("/etc/passwd", passwd_of_runner().as_bytes());
    server.stream = Some((
        gz(&tar_of(&[
            Item::Dir("./"),
            Item::File("./aapanel.json", described.to_string().as_bytes()),
        ])),
        vec![
            ("databases", String::new()),
            ("folder", store[1..].to_owned()),
            ("mail", format!("bob.example\t{}\n", &store[1..])),
        ],
    ));
    let (_, file) = server.read(Panel::Aapanel, "bob.example");
    let (plan, adopt) = (&file["plan"], &file["adopt"]);
    let user = plan["account"]["username"].as_str().unwrap();
    assert_eq!(adopt["home"], store);
    assert_eq!(adopt["homeTarget"], format!("/home/{user}"));
    assert_eq!(adopt["place"], "mail/bob.example");
    assert_eq!(plan["domains"][0]["docRoot"], "public_html");
    assert_eq!(plan["domains"][0]["withoutSite"], true);
    let store_of = &adopt["maildirs"][0];
    assert_eq!(store_of["path"], format!("{store}/info"));
    assert_eq!(
        store_of["target"],
        format!("/home/{user}/mail/bob.example/info")
    );
}

#[test]
fn a_cyberpanel_home_and_its_mail_are_read_on_the_disk_they_were_moved_to() {
    use crate::cpanel_import::cyberpanel::tests::META;
    let mut server = Server::new();
    server
        .file(
            "/etc/passwd",
            b"shope1234:x:5001:5001::/home/shop.example:/bin/bash\n",
        )
        .file("/data/shop.example/public_html/index.php", b"<?php echo 1;")
        .file("/data/shop.example/logs/x.log", b"x")
        .link("/home/shop.example", "/data/shop.example")
        .file(
            "/data/mail/shop.example/info/Maildir/cur/1",
            b"Subject: hi\n",
        );
    server.stream = Some((
        gz(&tar_of(&[
            Item::Dir("./"),
            Item::File("./stream.json", b"{}"),
            Item::File("./meta.xml", META.as_bytes()),
        ])),
        vec![
            ("databases", String::new()),
            ("excluded", "logs\n".into()),
            (
                "childmail",
                "shop.example\t/data/mail/shop.example\n".into(),
            ),
        ],
    ));
    let (_, file) = server.read(Panel::Cyberpanel, "shop.example");
    let adopt = &file["adopt"];
    assert_eq!(adopt["home"], "/data/shop.example");
    assert_eq!(
        adopt["maildirs"][0]["path"],
        "/data/mail/shop.example/info/Maildir"
    );
    assert!(actions(adopt, "skip").contains(&("/data/shop.example/logs".into(), "web-log".into())));
}

/// DirectAdmin's records as DirectAdmin 1.718 places them.
#[test]
fn a_directadmin_account_reads_live_from_its_records() {
    let ftp = "fred:$6$salt$hash:1010:1010:system:/home/fred:/bin/false\ndeploy@fred.example:$6$salt$hash:1010:1010:custom:/home/fred/domains/fred.example/public_html/dev:/bin/false\ndeploy@other.example:$6$salt$hash:1011:1011:custom:/home/other:/bin/false\n";
    let passwd = "info:$6$salt$hash:500:12::/home/fred/imap/fred.example/info:/bin/false\n";
    let user_conf = "username=fred\ndomain=fred.example\nemail=fred@fred.example\npackage=bronze\nquota=1000\nbandwidth=unlimited\nnemails=20\nmysql=3\nssh=ON\nssl=OFF\ncreator=resel\n";
    let mut server = Server::new();
    server
        .file("/etc/passwd", b"fred:x:1010:1010::/home/fred:/bin/bash\n")
        .file("/etc/shadow", b"fred:$6$salt$hash:20000:0:99999:7:::\n")
        .file(
            "/usr/local/directadmin/conf/mysql.conf",
            b"user=da_admin\npasswd=pass'word\nhost=localhost\n",
        )
        .file(
            "/usr/local/directadmin/data/users/fred/user.conf",
            user_conf.as_bytes(),
        )
        .file(
            "/usr/local/directadmin/data/users/fred/domains.list",
            b"fred.example\n",
        )
        .file(
            "/usr/local/directadmin/custombuild/options.conf",
            b"php1_release=8.3\nphp1_mode=php-fpm\n",
        )
        .file(
            "/usr/local/directadmin/data/users/fred/php/php-fpm83.conf",
            b"[fred]\npm.max_children = 25\n",
        )
        .file(
            "/usr/local/directadmin/data/users/fred/domains/fred.example.conf",
            b"domain=fred.example\ndefaultdomain=yes\n",
        )
        .file(
            "/usr/local/directadmin/data/users/fred/domains/fred.example.subdomains",
            b"blog\n",
        )
        .file(
            "/usr/local/directadmin/data/users/fred/domains/fred.example.pointers",
            b"fred.net=type=alias\n",
        )
        .file("/etc/proftpd.passwd", ftp.as_bytes())
        .file("/etc/virtual/fred.example/autoresponder.conf", b"info:\n")
        .file("/etc/virtual/fred.example/reply/info.msg", b"Thank you.")
        .file("/etc/virtual/fred.example/reply/info.log", b"x")
        .file(
            "/var/named/fred.net.db",
            b"$TTL 300\n@ IN SOA ns1.fred.net. root.fred.net. 1 7200 3600 1209600 3600\n@ IN NS ns1.fred.net.\n@ IN A 192.0.2.21\n",
        )
        .file("/etc/virtual/fred.example/passwd", passwd.as_bytes())
        .file(
            "/etc/virtual/fred.example/aliases",
            b"sales: info@fred.example\n",
        )
        .file("/etc/virtual/fred.example/quota", b"info:104857600\n")
        .file(
            "/etc/httpd/conf/extra/httpd-multilang-errordoc.conf",
            b"ErrorDocument 404 /404.shtml\n",
        )
        .file("/home/fred/.bashrc", b"x")
        .file(
            "/home/fred/domains/fred.example/public_html/index.php",
            b"<?php echo 1;",
        )
        .file(
            "/home/fred/domains/fred.example/public_html/404.shtml",
            b"lost",
        )
        .file(
            "/home/fred/domains/fred.example/public_html/500.shtml",
            b"broken",
        )
        .file(
            "/home/fred/imap/fred.example/info/Maildir/cur/1",
            b"Subject: hi\n",
        );
    server.answers = vec![
        ("LEFT(SCHEMA_NAME", "fred_wp\n".into()),
        (
            "SELECT DISTINCT CONCAT('SHOW GRANTS",
            "SHOW GRANTS FOR 'fred_wpu'@'localhost';\n".into(),
        ),
        (
            "SHOW GRANTS FOR 'fred_wpu'",
            "GRANT ALL PRIVILEGES ON `fred_wp`.* TO `fred_wpu`@`localhost`\n".into(),
        ),
        (
            "SELECT u.User, u.Host",
            format!(
                "fred_wpu\tlocalhost\tmysql_native_password\t*{}\n",
                "B".repeat(40)
            ),
        ),
        (
            "SCHEMA_NAME = 'fred_wp'",
            "schema\tfred_wp\tutf8mb4\tutf8mb4_general_ci\t\n".into(),
        ),
    ];
    let before = snapshot(server.root());
    let (_, file) = server.read(Panel::Directadmin, "fred");
    assert_eq!(snapshot(server.root()), before);
    let (plan, adopt) = (&file["plan"], &file["adopt"]);
    assert_eq!(plan["format"], "directadmin");
    assert_eq!(plan["domains"][0]["phpWorkers"], 25);
    assert_eq!(
        names(&plan["domains"], &["name", "kind", "docRoot"]),
        vec![
            json!([
                "fred.example",
                "primary",
                "domains/fred.example/public_html"
            ]),
            json!([
                "blog.fred.example",
                "subdomain",
                "domains/fred.example/public_html/blog"
            ]),
            json!(["fred.net", "alias", "domains/fred.example/public_html"]),
        ]
    );
    assert_eq!(plan["mailboxes"][0]["address"], "info@fred.example");
    assert_eq!(plan["ftpAccounts"].as_array().unwrap().len(), 1);
    assert_eq!(plan["ftpAccounts"][0]["login"], "deploy@fred.example");
    assert_eq!(
        plan["ftpAccounts"][0]["ftpDir"],
        "domains/fred.example/public_html/dev"
    );
    assert_eq!(plan["autoresponders"][0]["address"], "info@fred.example");
    assert_eq!(plan["dnsZones"][0]["zone"], "fred.net");
    assert_eq!(plan["databases"][0]["sourceName"], "fred_wp");
    assert_eq!(plan["dbUsers"][0]["sourceName"], "fred_wpu");
    assert_eq!(plan["account"]["owner"], "resel");
    assert_eq!(plan["account"]["shell"], "/bin/bash");
    assert!(
        plan["account"]["features"].as_array().unwrap().contains(
            &json!({ "sourceName": "ssl", "enabled": false, "xpanelName": "ssl-install" })
        )
    );
    assert_eq!(
        adopt["maildirs"],
        json!([{ "address": "info@fred.example", "path": "/home/fred/imap/fred.example/info/Maildir", "target": "/home/fred/mail/fred.example/info" }])
    );
    // The sites and the rest of the home stay where DirectAdmin put them.
    assert_eq!(actions(adopt, "rename"), []);
    // The page DirectAdmin's Apache shows for every site is named in the site itself.
    let home = adopted(server.root(), adopt);
    let shown = String::from_utf8_lossy(&home["domains/fred.example/public_html/.htaccess"]);
    assert!(shown.contains("ErrorDocument 404 /404.shtml"), "{shown}");
    assert!(!shown.contains("500"), "{shown}");
    assert_eq!(plan["errorPages"], json!([]), "no step is left for them");
}

/// Every folder DirectAdmin's settings name is read there, and what its web server serves.
#[test]
fn a_directadmin_account_reads_live_from_the_folders_its_settings_name() {
    let mut server = Server::new();
    let vhost = "<VirtualHost 192.0.2.20:80 >\nServerName www.fred.example\nServerAlias www.fred.example fred.example\nDocumentRoot \"/srv/fred/domains/fred.example/app\"\n</VirtualHost>\n";
    server
        .file("/etc/passwd", b"boss:x:1000:1000::/srv/boss:/bin/bash\nfred:x:1010:1010::/srv/fred:/bin/bash\n")
        .file("/etc/shadow", b"fred:!!$6$salt$hash:20000:0:99999:7:::\n")
        .file(
            "/usr/local/directadmin/conf/directadmin.conf",
            b"usersdir=/opt/da/users\nnameddir=/etc/bind\nemailvirtual=/srv/virtual/\ndkim_selector=mine\nadmindir=./data/admin\n",
        )
        .file("/usr/local/directadmin/conf/my.cnf", b"[client]\n")
        .file("/usr/local/directadmin/custombuild/options.conf", b"php1_release=8.3\nphp2_release=8.1\n")
        .file("/usr/local/directadmin/data/admin/admin.list", b"boss\n")
        .file(
            "/usr/local/directadmin/data/admin/backup_crons.list",
            b"1=action=backup&local%5Fpath=%2Fmnt%2Fnightly%2F&minute=5\n",
        )
        .file("/opt/da/users/fred/user.conf", b"username=fred\ndomain=fred.example\ncreator=boss")
        .file("/opt/da/users/fred/domains.list", b"fred.example\noff.example\n")
        .file("/opt/da/users/fred/httpd.conf", vhost.as_bytes())
        .file("/opt/da/users/fred/domains/fred.example.conf", b"domain=fred.example\nphp1_select=2\n")
        .file("/opt/da/users/fred/domains/off.example.conf", b"domain=off.example\n")
        .file("/etc/bind/fred.example.db", b"$TTL 300\n@ IN SOA ns1.fred.example. root.fred.example. 1 7200 3600 1209600 3600\n@ IN NS ns1.fred.example.\n@ IN A 192.0.2.20\n")
        .file("/srv/virtual/domains", b"fred.example\n")
        .file("/srv/virtual/fred.example_off/passwd", b"info:$6$salt$hash:500:12::/srv/fred/imap/fred.example/info:/bin/false\n")
        .file("/srv/virtual/fred.example_off/filter.conf", b"1=type=word&value=casino\n")
        .file("/srv/virtual/fred.example_off/majordomo/lists/news", b"ann@other.example\n")
        .file("/srv/virtual/fred.example_off/majordomo/lists/news.config", b"moderate = no\n")
        .file("/srv/fred/domains/fred.example/app/index.php", b"<?php")
        .file("/srv/fred/domains/off.example/public_html/index.php", b"<?php")
        .file("/mnt/nightly/user.boss.fred.tar.zst", b"a")
        .file("/srv/boss/admin_backups/user.boss.fred.tar.gz", b"a")
        .file("/srv/boss/admin_backups/user.boss.frederic.tar.gz", b"a")
        .file("/opt/da/users/fred/crontab.conf", b"1=5 4 * * * /usr/local/bin/php /srv/fred/x.php\n");
    let facts = [
        ("81", "8.1", "disable_functions=exec,show_source"),
        ("81", "8.1", "allow_url_fopen=Off"),
        ("83", "8.3", "memory_limit=512M"),
        ("83", "8.3", "max_execution_time=30"),
    ]
    .map(|(at, version, set)| {
        format!("php\t/usr/local/php{at}/sbin/php-fpm{at}\t{version}\t{set}\n")
    });
    server.file("/usr/local/bin/mysql", b"");
    let compiled = super::client(&server, Panel::Directadmin);
    assert_eq!(compiled[0], "/usr/local/bin/mysql");
    server.answers = vec![
        ("SELECT DISTINCT REPLACE(Db", "fred_wp\nshared\n".into()),
        (
            "facts",
            facts.concat()
                + "modules\t/usr/local/php83/sbin/php-fpm83\tcore imagick\ncommand\t/usr/local/bin/php\t8.3\nread\n",
        ),
    ];
    let (_, file) = server.read(Panel::Directadmin, "fred");
    let (plan, adopt) = (&file["plan"], &file["adopt"]);
    // `boss` is an administrator there, which root is here.
    assert_eq!(plan["account"]["owner"], Value::Null);
    assert_eq!(
        names(&plan["domains"], &["name", "docRoot", "phpVersion"]),
        vec![
            json!(["fred.example", "domains/fred.example/app", "8.1"]),
            json!(["off.example", "domains/off.example/public_html", "8.3"]),
        ]
    );
    // What the server set for every site of a version, asked while its programs still run.
    let (first, second) = (&plan["domains"][0], &plan["domains"][1]);
    assert_eq!(
        first["phpIni"],
        json!({ "disable_functions": "exec,show_source", "allow_url_fopen": "Off" })
    );
    assert_eq!(second["phpIni"], json!({ "memory_limit": "512M" }));
    assert_eq!(plan["phpExtensions"], json!({ "8.3": ["imagick"] }));
    let os = xpanel_os::profiles::detect_os().ok();
    let php = os.and_then(|os| os.php_binary("8.3").ok());
    let php = php.unwrap_or_else(|| crate::compiler::PHP_COMMAND.to_owned());
    let task = plan["cronJobs"][0]["command"].as_str().unwrap();
    assert!(task.starts_with(&format!("{php} ")), "{task}");
    assert_eq!(plan["dnsZones"][0]["zone"], "fred.example");
    assert_eq!(plan["mailboxes"][0]["address"], "info@fred.example");
    assert_eq!(plan["mailFilters"][0]["name"], "DirectAdmin filters");
    assert_eq!(plan["mailingLists"][0]["address"], "news@fred.example");
    assert_eq!(
        plan["mailRoutes"],
        json!([{ "domain": "off.example", "mode": "remote" }])
    );
    let backups = adopt["backups"].to_string();
    for path in [
        "/mnt/nightly/user.boss.fred.tar.zst",
        "/srv/boss/admin_backups/user.boss.fred.tar.gz",
    ] {
        assert!(backups.contains(path), "{path} in {backups}");
    }
    assert!(!backups.contains("frederic"), "{backups}");
    let said = file.to_string();
    assert!(said.contains("whose names are not the account's; move each one that belongs to its sites by hand: shared"), "{said}");
    let folder = server.path(Path::new(READER));
    let layout = super::streamed(&server, Panel::Directadmin, "fred", &folder);
    let client = layout.unwrap().client;
    assert_eq!(
        client[1],
        "--defaults-extra-file=/usr/local/directadmin/conf/my.cnf"
    );
}

#[test]
fn hestia_and_vesta_are_found_where_their_profile_puts_them() {
    let server = Server::new();
    assert_eq!(hestia_base(&server).unwrap(), "/usr/local/hestia");
    server.file("/usr/local/vesta/data/users/bob/user.conf", b"");
    assert_eq!(hestia_base(&server).unwrap(), "/usr/local/vesta");
    server
        .file("/etc/profile.d/hestia.sh", b"export HESTIA='/opt/hestia'\n")
        .file("/opt/hestia/data/users/bob/user.conf", b"");
    assert_eq!(hestia_base(&server).unwrap(), "/opt/hestia");
    assert_eq!(hestia_backups(&server, "/opt/hestia").unwrap(), "/backup");
    server.file(
        "/opt/hestia/conf/hestia.conf",
        b"WEB_SYSTEM='nginx'\nBACKUP='/mnt/backup/'\n",
    );
    assert_eq!(
        hestia_backups(&server, "/opt/hestia").unwrap(),
        "/mnt/backup"
    );
}

#[test]
fn a_batch_field_is_read_back_as_the_server_holds_it() {
    assert_eq!(unbatch("bob\\\\_wp"), "bob\\_wp");
    assert_eq!(unbatch("a\\tb\\nc\\0d"), "a\tb\nc\0d");
    assert_eq!(unbatch("plain"), "plain");
    assert_eq!(unbatch("end\\"), "end\\");
}

#[test]
fn a_database_whose_name_the_plan_settled_is_adopted_under_the_settled_name() {
    let plan = json!({ "databases": [
        { "sourceName": "hEdge-Long_Login-0123456789-Zz_db", "name": "hedgelonglogin01_db" },
        { "sourceName": "bob_wp", "name": "bob_wp" },
    ] });
    let names = [
        "bob_wp".to_owned(),
        "hEdge-Long_Login-0123456789-Zz_db".to_owned(),
        "bob_unplanned".to_owned(),
    ];
    assert_eq!(
        super::adopted_databases(&names, &plan),
        json!([
            { "name": "bob_wp", "engine": "mariadb" },
            { "name": "hEdge-Long_Login-0123456789-Zz_db", "engine": "mariadb", "newName": "hedgelonglogin01_db" },
            { "name": "bob_unplanned", "engine": "mariadb" },
        ])
    );
}

#[test]
fn a_folder_that_is_a_link_out_of_the_home_holds_no_file_of_the_account() {
    let server = Server::new();
    let home = server.path(Path::new("/home/bob"));
    std::fs::create_dir_all(home.join("kept")).unwrap();
    std::fs::write(home.join("kept/access_log"), "GET /\n").unwrap();
    std::os::unix::fs::symlink("kept", home.join("logs")).unwrap();
    std::os::unix::fs::symlink("/etc", home.join("backup")).unwrap();
    let any: super::NameTest = Box::new(|_| true);
    let found = |dir: &str| super::found(&server, dir, &any);
    assert_eq!(
        found("/home/bob/logs"),
        [serde_json::json!("/home/bob/kept/access_log")]
    );
    assert!(found("/home/bob/backup").is_empty());
    // On a real server, whose root holds what the link names.
    let whole = super::LocalHost { root: "/".into() };
    let found = |name: &str| super::found(&whole, &home.join(name).to_string_lossy(), &any);
    assert_eq!(found("logs").len(), 1);
    assert!(found("backup").is_empty());
}
