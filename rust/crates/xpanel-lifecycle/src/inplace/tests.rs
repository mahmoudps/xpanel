//! The engine on a fixture server: a folder as its root, a stand-in for systemd and the package
//! tools that records every command, and stand-in parts.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs::{self, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use xpanel_os::web::{CONVERTING_FILE, CONVERTING_SITES};

use super::cleanup;
use super::cli;
use super::journal::Journal;
use super::live::Live;
use super::machine::{Applied, ApplyRequest, apply};
use super::model::Pass;
use super::model::*;
use super::parts::{Adoption, AdoptionJob, AdoptionList, Parts, RunCtx};
use super::restart;
use super::snapshot;
use super::system::{QUARANTINE_BASE, SNAPSHOT_BASE, expand};
use crate::error::{EXIT_LOCK_BUSY, LifecycleError, Result};
use crate::test_dir::TestDir;

#[derive(Clone)]
struct Unit {
    loaded: bool,
    active: bool,
    enabled: bool,
}

struct Fixture {
    root: TestDir,
    /// Every command with its standard input.
    calls: RefCell<Vec<(Vec<String>, String)>>,
    units: RefCell<BTreeMap<String, Unit>>,
    /// Units whose next starts end with success and leave nothing running, and how many of them.
    slips: RefCell<BTreeMap<String, u8>>,
    /// Masked units: `masked` or `masked-runtime`.
    masks: RefCell<BTreeMap<String, &'static str>>,
    installed: RefCell<BTreeMap<String, String>>,
    /// The command lines of CyberPanel's watchdogs.
    watchdogs: RefCell<Vec<String>>,
    /// Packages whose version of before no source offers any more, with the one they offer now.
    withdrawn: RefCell<BTreeMap<String, Option<&'static str>>>,
    /// The database server's users: name, host and the statements that make each.
    database_users: RefCell<Vec<(String, String, Vec<String>)>>,
    /// The change whose first run by the adoption program stops the process.
    adoption_stops_at: RefCell<Option<String>>,
    /// What nginx had to say "later" with, each time systemd loaded, started or stopped it.
    later: RefCell<Vec<(String, Later)>>,
}

/// Whether the default site's mark lay there, and a site's certificate with its key.
type Later = (bool, bool);

fn later(host: &dyn Host) -> Later {
    let there = |path: &str| host.path(Path::new(path)).exists();
    let key = format!("{CONVERTING_SITES}/0.key");
    (there(CONVERTING_FILE), there(&key))
}

fn ok(stdout: impl Into<Vec<u8>>) -> Output {
    Output {
        status: 0,
        stdout: stdout.into(),
        stderr: Vec::new(),
    }
}

impl Host for Fixture {
    fn root(&self) -> &Path {
        &self.root
    }

    fn run(&self, argv: &[&str], input: Option<&[u8]>) -> std::io::Result<Output> {
        let root = self.root.to_string_lossy().into_owned();
        let argv: Vec<String> = argv.iter().map(|a| a.replace(&root, "")).collect();
        let input = String::from_utf8_lossy(input.unwrap_or_default()).into_owned();
        self.calls.borrow_mut().push((argv.clone(), input.clone()));
        if let [program, verb, unit] = argv.as_slice()
            && (program.as_str(), unit.as_str()) == ("systemctl", "nginx.service")
        {
            self.later.borrow_mut().push((verb.clone(), later(self)));
        }
        Ok(self.simulate(&argv, &input))
    }
}

impl Fixture {
    /// Debian's package scripts must find a `policy-rc.d` while the engine changes packages.
    fn assert_no_service_changes(&self) {
        let policy = fs::read_to_string(self.root.join("usr/sbin/policy-rc.d")).unwrap_or_default();
        assert!(policy.ends_with("exit 101\n"), "no policy-rc.d: {policy:?}");
    }

    fn new() -> Fixture {
        let f = Fixture {
            root: TestDir::new("xpanel-inplace"),
            calls: RefCell::new(Vec::new()),
            units: RefCell::new(BTreeMap::new()),
            slips: RefCell::new(BTreeMap::new()),
            masks: RefCell::new(BTreeMap::new()),
            installed: RefCell::new(BTreeMap::new()),
            withdrawn: RefCell::new(BTreeMap::new()),
            watchdogs: RefCell::new(Vec::new()),
            database_users: RefCell::new(Vec::new()),
            adoption_stops_at: RefCell::new(None),
            later: RefCell::new(Vec::new()),
        };
        fs::create_dir_all(f.root.join("usr/sbin")).unwrap();
        // As on every current system.
        fs::create_dir_all(f.root.join("usr/lib")).unwrap();
        std::os::unix::fs::symlink("usr/lib", f.root.join("lib")).unwrap();
        f.write("proc/mounts", "/dev/md2 / ext4 rw 0 0\n");
        // bob is the user that runs the tests, so the files of the fixture are his.
        let uid = fs::metadata(&*f.root).unwrap().uid();
        f.write(
            "etc/passwd",
            &format!("root:x:0:0::/root:/bin/bash\nbob:x:{uid}:{uid}::/home/bob:/bin/bash\n"),
        );
        for (path, body) in [
            (
                "proc/self/mounts",
                "/dev/md2 / ext4 rw 0 0\nproc /proc proc rw 0 0\n",
            ),
            ("etc/group", "root:x:0:\nbob:x:1001:\n"),
            (
                "etc/shadow",
                "root:*:20000:0:99999:7:::\nbob:!:20000:0:99999:7:::\n",
            ),
            ("etc/gshadow", "root:*::\nbob:!::\n"),
            ("etc/nginx/nginx.conf", "events {}\n"),
            (
                "etc/nginx/conf.d/a.test.conf",
                "server { server_name a.test; }\n",
            ),
            ("etc/cpanelsync.exclude", "keep\n"),
            (
                "etc/apt/sources.list.d/cpanel.list",
                "deb http://cpanel.invalid stable main\n",
            ),
            ("etc/systemd/system/cpanel.service", "[Service]\n"),
            (
                "var/spool/cron/crontabs/root",
                "0 1 * * * /usr/local/cpanel/scripts/upcp\n15 2 * * * /root/backup.sh\n",
            ),
            (
                "root/.bashrc",
                "if true; then\n  . \"/usr/local/cpanel/shell.env\"\nfi\n. /etc/nginx/nginx.conf\n",
            ),
            ("usr/local/cpanel/shell.env", "PATH=/x\n"),
            ("usr/local/cpanel/cpanel", "binary\n"),
            ("usr/local/cpanel/bin/whmapi1", "binary\n"),
            ("var/cpanel/users/bob", "DNS=a.test\n"),
            ("var/cpanel/ssl/installed/certs/a_test.crt", "certificate\n"),
            ("home/bob/public_html/index.html", "<h1>bob</h1>\n"),
            ("var/vmail/a.test/info/Maildir/cur/1.msg", "Subject: one\n"),
            (
                "var/mailleft/b.test/sales/Maildir/new/2.msg",
                "Subject: two\n",
            ),
            ("backup/bob.2026-12-20.tar", "archive\n"),
            (
                "var/spool/cron/crontabs/bob",
                "5 * * * * php /home/bob/cron.php\n",
            ),
            ("var/mail/bob", "From root\n"),
            ("lib/systemd/system/php8.1-fpm.service", "[Service]\n"),
            (
                "etc/apt/sources.list.d/mariadb.list",
                "deb https://dlm.mariadb.com/repo/mariadb-server/11.4/repo/ubuntu noble main\n",
            ),
            ("var/lib/mysql/bob_wp/t.ibd", "rows\n"),
            ("var/lib/apache2/module/enabled_by_maint/mpm_event", ""),
        ] {
            f.write(path, body);
        }
        fs::set_permissions(f.root.join("etc/shadow"), fs::Permissions::from_mode(0o640)).unwrap();
        for dir in [
            "opt",
            "usr/local/bin",
            "home/bob/mail/a.test",
            "run",
            "root",
            "usr/bin",
            "usr/local/sbin",
            "usr/share",
            "var/backups",
            "var/cache",
            "var/log/nginx",
        ] {
            fs::create_dir_all(f.root.join(dir)).unwrap();
        }
        for unit in [
            "tailwatchd.service",
            "cpanel.service",
            "nginx.service",
            "exim4.service",
            "dovecot.service",
            "cron.service",
            "mariadb.service",
            "php8.1-fpm.service",
            "apt-daily.timer",
        ] {
            f.units.borrow_mut().insert(
                unit.into(),
                Unit {
                    loaded: true,
                    active: true,
                    enabled: true,
                },
            );
        }
        f.units.borrow_mut().insert(
            "nftables.service".into(),
            Unit {
                loaded: true,
                active: false,
                enabled: false,
            },
        );
        f.write("etc/fstab", "/dev/md2 / ext4 defaults 0 1\n");
        f.write("etc/shells", "/bin/sh\n/bin/bash\n");
        // The administrator's own copy, older than any run: a rollback keeps it.
        f.write(
            "etc/fstab.bak.20250101T000000Z",
            "/dev/md2 / ext4 defaults 0 1\n",
        );
        fs::create_dir_all(f.root.join("etc/tmpfiles.d")).unwrap();
        f.write(
            "etc/sysctl.d/10-network-security.conf",
            "net.ipv4.tcp_syncookies=1\n",
        );
        f.write(
            "etc/cloud/templates/hosts.debian.tmpl",
            "127.0.0.1 localhost\n",
        );
        for (dir, mode) in [
            ("home", 0o755),
            ("home/bob", 0o751),
            ("home/bob/mail", 0o751),
        ] {
            fs::set_permissions(f.root.join(dir), fs::Permissions::from_mode(mode)).unwrap();
        }
        f.installed.borrow_mut().extend([
            ("cpanel-perl".to_owned(), "5.36-1".to_owned()),
            ("bsd-mailx".to_owned(), "8.1.2-2".to_owned()),
            ("MariaDB-server".to_owned(), "11.4.4-1".to_owned()),
        ]);
        f
    }

    fn write(&self, rel: &str, body: &str) {
        let path = self.root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    fn simulate(&self, argv: &[String], input: &str) -> Output {
        let args: Vec<&str> = argv.iter().map(String::as_str).collect();
        match args.as_slice() {
            // A write-protected folder stands in for `chattr +i`, which only root can set.
            ["chattr", "-R", "-f", "-i", "-a", path] => {
                fs::set_permissions(self.path(Path::new(path)), Permissions::from_mode(0o755))
                    .unwrap();
                ok(String::new())
            }
            // The moved database's tables lie in its new name until the rollback renames them.
            [_, _, "--batch", "--skip-column-names"]
                if input.starts_with("SELECT 'schema', SCHEMA_NAME") =>
            {
                let back = self
                    .calls
                    .borrow()
                    .iter()
                    .any(|(_, i)| i.starts_with("RENAME TABLE `bob_site`"));
                let at = if back { "bob_wp" } else { "bob_site" };
                ok(format!(
                    "schema\tbob_wp\nschema\tbob_site\ntable\t{at}\twp_posts\ntable\t{at}\twp_users\n"
                ))
            }
            [_, _, "--batch", "--skip-column-names"]
                if input.starts_with("SELECT User, Host FROM mysql.user") =>
            {
                ok(self
                    .database_users
                    .borrow()
                    .iter()
                    .map(|(name, from, _)| format!("{name}\t{from}\n"))
                    .collect::<String>())
            }
            [_, _, "--batch", "--skip-column-names"]
                if input.starts_with("SELECT TABLE_SCHEMA, TABLE_NAME") =>
            {
                ok("bob_site\twp.posts\nbob_site\tcount_up\n".to_owned())
            }
            [_, _, "--batch", "--skip-column-names"]
                if input.starts_with("SELECT Host FROM mysql.user WHERE User = 'root'") =>
            {
                let users = self.database_users.borrow();
                let there = users
                    .iter()
                    .any(|(n, h, _)| n == "root" && h == "localhost");
                ok(if there { "localhost\n" } else { "" })
            }
            // The client's batch mode writes a backslash twice.
            [_, _, "--batch", "--skip-column-names"] if input.contains("SHOW CREATE USER") => {
                ok(self
                    .database_users
                    .borrow()
                    .iter()
                    .flat_map(|(_, _, made)| made)
                    .map(|s| format!("{}\n", s.replace('\\', "\\\\")))
                    .collect::<String>())
            }
            // systemd refuses a template's name: only its instances are units.
            ["systemctl", "show", _, unit] if unit.contains("@.") => Output {
                status: 1,
                stdout: Vec::new(),
                stderr: format!("Unit name {unit} is neither a valid invocation ID nor unit name.")
                    .into_bytes(),
            },
            ["systemctl", "list-units", .., "xpanel*"] => ok(self
                .units
                .borrow()
                .iter()
                .filter(|(n, u)| n.starts_with("xpanel") && u.active)
                .map(|(n, _)| format!("{n} loaded active running xPanel\n"))
                .collect::<String>()),
            ["systemctl", "show", _, unit] => {
                let units = self.units.borrow();
                let u = units.get(*unit);
                if let Some(mask) = self.masks.borrow().get(*unit) {
                    return ok(format!(
                        "LoadState=masked\nActiveState=inactive\nUnitFileState={mask}\n"
                    ));
                }
                ok(format!(
                    "LoadState={}\nActiveState={}\nUnitFileState={}\n",
                    if u.is_some_and(|u| u.loaded) {
                        "loaded"
                    } else {
                        "not-found"
                    },
                    if u.is_some_and(|u| u.active) {
                        "active"
                    } else {
                        "inactive"
                    },
                    match u {
                        Some(u) if u.enabled => "enabled",
                        Some(_) => "disabled",
                        None => "",
                    }
                ))
            }
            // The release's reader and adoption program, as `Live` runs them.
            [agent, "inplace-read", "--list-programs"] if agent.ends_with("/xpanel-agent") => {
                ok("[]")
            }
            [agent, "inplace-read", .., "--out", out, "--root", _]
                if agent.ends_with("/xpanel-agent") =>
            {
                self.write(out.trim_start_matches('/'), "{}");
                ok("")
            }
            [agent, "inplace-adopt", command, "--job", job, rest @ ..]
                if agent.ends_with("/xpanel-agent") =>
            {
                self.adoption_program(command, job, rest)
            }
            ["pgrep", "-a", "-f", _] => ok(self
                .watchdogs
                .borrow()
                .iter()
                .map(|w| format!("7 {w}\n"))
                .collect::<String>()),
            ["pkill", "-f", _] => {
                self.watchdogs.borrow_mut().clear();
                ok("")
            }
            ["kill", "-TERM", pid] => {
                fs::remove_dir_all(self.root.join("proc").join(pid)).unwrap();
                ok("")
            }
            ["systemd-run", "-q", "--collect", command @ ..] => {
                assert!(self.exists("etc/cyberpanel/watchdog.sh"));
                self.watchdogs.borrow_mut().push(command.join(" "));
                ok("")
            }
            ["systemctl", "daemon-reload"] => ok(""),
            // The server still starts its services when it is asked for the first time.
            ["systemctl", "is-system-running"] => {
                let calls = self.calls.borrow();
                let asked = calls.iter().filter(|(a, _)| a == argv).count();
                ok(if asked == 1 {
                    "starting\n"
                } else {
                    "degraded\n"
                })
            }
            ["ss", "-ltnp"] => {
                ok(fs::read_to_string(self.root.join("run/listening")).unwrap_or_default())
            }
            // Removing cpanel-perl takes bsd-mailx with it.
            ["apt-get", "-s", "-q", "remove", names @ ..] => ok(names
                .iter()
                .chain(&["bsd-mailx"])
                .map(|n| format!("Remv {n} [1]\n"))
                .collect::<String>()),
            ["systemctl", "mask", rest @ ..] | ["systemctl", "unmask", rest @ ..] => {
                let (kind, unit) = match rest {
                    ["--runtime", unit] => ("masked-runtime", *unit),
                    [unit] => ("masked", *unit),
                    _ => panic!("systemctl {args:?}"),
                };
                let mut masks = self.masks.borrow_mut();
                if args[1] == "mask" {
                    masks.insert(unit.to_owned(), kind);
                } else if masks.get(unit) == Some(&kind) {
                    masks.remove(unit);
                }
                ok("")
            }
            ["systemctl", "enable" | "start" | "restart", unit]
                if self.masks.borrow().contains_key(*unit) =>
            {
                Output {
                    status: 1,
                    stdout: Vec::new(),
                    stderr: format!("Unit file {unit} is masked.").into_bytes(),
                }
            }
            ["apt-get", "-y", "-q", "install", names @ ..] => {
                let mut installed = self.installed.borrow_mut();
                for n in names {
                    installed.insert((*n).into(), "1".into());
                }
                // xPanel's PHP source brings a newer one of a package that is there, with one the
                // older cannot be beside and one only the newer needs.
                if let Some(version) = installed.get_mut("php-common") {
                    *version = "101".into();
                    installed.insert("php8.0-common".into(), "1".into());
                    installed.insert("libnewer".into(), "1".into());
                }
                ok("")
            }
            ["systemctl", "try-reload-or-restart", "ssh.service"] => ok(""),
            ["systemctl", verb, unit] => {
                let mut units = self.units.borrow_mut();
                let u = units.entry((*unit).to_owned()).or_insert(Unit {
                    loaded: false,
                    active: false,
                    enabled: false,
                });
                match *verb {
                    "stop" => u.active = false,
                    "start" | "restart" if u.loaded => {
                        let mut slips = self.slips.borrow_mut();
                        let left = slips.get_mut(*unit).filter(|n| **n > 0);
                        u.active = left.is_none();
                        if let Some(n) = left {
                            *n -= 1;
                        }
                    }
                    "enable" => {
                        u.loaded = true;
                        u.enabled = true;
                    }
                    "disable" => {
                        u.enabled = false;
                        // The links that give the unit other names go with it.
                        let folder = self.root.join("etc/systemd/system");
                        for link in fs::read_dir(folder).into_iter().flatten().flatten() {
                            if fs::read_link(link.path()).is_ok_and(|to| to.ends_with(unit)) {
                                fs::remove_file(link.path()).unwrap();
                            }
                        }
                    }
                    _ => {
                        return Output {
                            status: 5,
                            stdout: Vec::new(),
                            stderr: b"Unit not loaded.".to_vec(),
                        };
                    }
                }
                ok("")
            }
            ["env", _, "apt-cache", "-o", _, "policy", name] => {
                // The source the install added offers its own, newer one.
                let added = "etc/apt/sources.list.d/ondrej-ubuntu-php-jammy.list";
                let offered = match self.withdrawn.borrow().get(*name) {
                    Some(_) if self.root.join(added).exists() => "101",
                    Some(Some(version)) => version,
                    _ => "(none)",
                };
                ok(format!("{name}:\n  Candidate: {offered}\n"))
            }
            ["apt-mark", "showhold"] => ok("cpanel-perl\n"),
            // As util-linux 2.39 on Ubuntu 24.04 answers.
            ["mount", "-o", "remount,usrjquota=", _] => Output {
                status: 32,
                ..Output::default()
            },
            ["rpm", "-qa", "--qf", format] if format.starts_with("ii ") => {
                let mut out = "ii \tbash\t5.1.8-9.el9\n".to_owned();
                if let Some(version) = self.installed.borrow().get("nginx") {
                    let needs = if format.contains("\t\t") { "\t" } else { "" };
                    out.push_str(&format!("ii \tnginx\t{needs}{version}\n"));
                }
                ok(out)
            }
            ["dnf", "-y", "upgrade", "nginx"] => {
                (self.installed.borrow_mut()).insert("nginx".into(), "1.30".into());
                ok("")
            }
            // Only the server's own sources offer the older one, and the newer owns the default site.
            ["dnf", .., "downgrade", "nginx-1.14"] => {
                if self.exists("etc/yum.repos.d/epel.repo") {
                    return Output {
                        status: 1,
                        ..Output::default()
                    };
                }
                if !argv.iter().any(|a| a == "--downloadonly") {
                    (self.installed.borrow_mut()).insert("nginx".into(), "1.14".into());
                    let site = self.root.join("etc/nginx/conf.d/default.conf");
                    fs::rename(&site, site.with_extension("conf.rpmsave")).unwrap();
                }
                ok("")
            }
            ["dpkg-query", "-W", "-f=${db:Status-Abbrev}\t${Package}\n"] => ok(self
                .installed
                .borrow()
                .iter()
                // The version `settings`: only the settings files are left.
                .map(|(n, v)| format!("{} \t{n}\n", if v == "settings" { "pc" } else { "ii" }))
                .collect::<String>()),
            ["dpkg-query", "-W", format] if format.contains("${Depends}") => ok(self
                .installed
                .borrow()
                .iter()
                .map(|(n, v)| {
                    let needs = if v == "101" { "libnewer" } else { "" };
                    format!("ii \t{n}\t, {needs}\t{v}\n")
                })
                .collect::<String>()),
            // `bind9.service` is an alias of `named.service`, as BIND's package makes it.
            ["systemctl", "show", "--property=Id", "--value", unit] => ok(format!(
                "{}\n",
                if *unit == "bind9.service" {
                    "named.service"
                } else {
                    unit
                }
            )),
            ["dpkg-query", "-W", _, names @ ..] => {
                let installed = self.installed.borrow();
                let mut out = String::new();
                for n in names {
                    if let Some(v) = installed.get(*n) {
                        out.push_str(&format!("{n}\t{v}\tinstalled\n"));
                    }
                }
                ok(out)
            }
            [
                "env",
                "-C",
                dir,
                "timeout",
                "-k",
                "10",
                _,
                "apt-get",
                "-q",
                "download",
                specs @ ..,
            ] => {
                for spec in specs {
                    let (n, v) = spec.split_once('=').unwrap();
                    if self
                        .withdrawn
                        .borrow()
                        .get(n)
                        .is_some_and(|o| *o != Some(v))
                    {
                        return Output {
                            status: 100,
                            stdout: Vec::new(),
                            stderr: format!("E: Version '{v}' for '{n}' was not found").into(),
                        };
                    }
                    self.write(
                        &format!("{}/{n}_{v}_amd64.deb", dir.trim_start_matches('/')),
                        "deb",
                    );
                }
                ok("")
            }
            [
                "env",
                _,
                _,
                "apt-get",
                "-y",
                "-q",
                "--allow-change-held-packages",
                "--no-download",
                "-o",
                "Dir::Cache::archives=/var/cache/apt/xpanel-install",
                "remove",
                names @ ..,
            ]
            | [
                "env",
                _,
                _,
                "dpkg",
                "--force-depends",
                "--force-remove-reinstreq",
                "--purge" | "--remove",
                names @ ..,
            ] => {
                self.assert_no_service_changes();
                for n in names {
                    self.installed.borrow_mut().remove(*n);
                }
                ok("")
            }
            [
                "env",
                _,
                _,
                "dpkg",
                "-i",
                "--force-confold",
                "--force-confmiss",
                files @ ..,
            ] => {
                self.assert_no_service_changes();
                for f in files {
                    let name = Path::new(f)
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned();
                    let mut parts = name.split('_');
                    let (n, v) = (parts.next().unwrap(), parts.next().unwrap());
                    let mut installed = self.installed.borrow_mut();
                    if n == "php-common" && installed.contains_key("php8.0-common") {
                        return Output {
                            status: 1,
                            stdout: Vec::new(),
                            stderr: b"installing php-common would break php8.0-common".to_vec(),
                        };
                    }
                    let newer = installed
                        .get("mariadb-client")
                        .is_some_and(|v| v == "10.11");
                    if n == "mariadb-client-10.6" && newer {
                        return Output {
                            status: 1,
                            stdout: Vec::new(),
                            stderr: b"mariadb-client conflicts with mariadb-client-10.6".to_vec(),
                        };
                    }
                    installed.insert(n.into(), v.into());
                }
                ok("")
            }
            ["/usr/local/bin/xwhmapi", "PUT", "/api/server/settings", ..] => {
                ok(r#"{"status":200,"data":{"setupComplete":true}}"#)
            }
            [
                "/usr/local/bin/xwhmapi",
                _,
                "/api/server/tweak-settings",
                ..,
            ] => {
                ok(r#"{"status":200,"data":{"revision":"r1","values":{"sql.slowQueryLog":true}}}"#)
            }
            ["umount", path] => {
                let text = fs::read_to_string(self.root.join("proc/mounts")).unwrap();
                let left = text.lines().filter(|l| l.split(' ').nth(1) != Some(*path));
                self.write(
                    "proc/mounts",
                    &left.map(|l| format!("{l}\n")).collect::<String>(),
                );
                ok("")
            }
            ["/opt/xpanel/bin/xpanel-ctl", "tls", "apply", name, ..] => Output {
                status: if name.contains("elsewhere") { 3 } else { 0 },
                stdout: Vec::new(),
                stderr: b"ACME_FAILED: the name does not point here\n".to_vec(),
            },
            ["dpkg-statoverride", "--list"] => ok("root mailnull 2755 /usr/sbin/exim\n"),
            ["sysctl", "-a"] => ok("fs.protected_symlinks = 0\nvm.swappiness = 60\n"),
            _ => ok(""),
        }
    }

    /// The adoption program: lists two changes of the account its job names, makes and undoes
    /// them by name.
    fn adoption_program(&self, command: &str, job: &str, rest: &[&str]) -> Output {
        let job: AdoptionJob =
            serde_json::from_slice(&fs::read(self.root.join(job.trim_start_matches('/'))).unwrap())
                .unwrap();
        let answer = match (command, rest) {
            ("list", []) => serde_json::json!({
                "changes": [
                    {
                        "name": "identity",
                        "undo": { "kind": "adoption", "account": job.account, "change": "identity" },
                    },
                    { "name": "home", "undo": { "kind": "owners", "paths": [job.home] } },
                ],
                "notices": [{ "code": "uid-changed", "message": "bob's files change owner" }],
            }),
            ("run", ["--change", change]) => {
                let stop = self.adoption_stops_at.borrow().as_deref() == Some(*change);
                if stop {
                    self.adoption_stops_at.borrow_mut().take();
                    panic!("the process stops here");
                }
                serde_json::json!({ "change": change, "notices": [] })
            }
            ("undo", ["--change", change]) => {
                serde_json::json!({ "change": change, "undone": true })
            }
            _ => panic!("the adoption program does not take {command} {rest:?}"),
        };
        ok(answer.to_string())
    }

    fn calls(&self) -> Vec<Vec<String>> {
        self.calls
            .borrow()
            .iter()
            .map(|(argv, _)| argv.clone())
            .collect()
    }

    /// What each run of the database client read on its standard input.
    fn statements(&self) -> Vec<String> {
        self.calls
            .borrow()
            .iter()
            .filter(|(argv, _)| argv[0] == "mysql")
            .map(|(_, input)| input.clone())
            .collect()
    }

    fn index(&self, argv: &[&str]) -> usize {
        self.calls()
            .iter()
            .position(|c| c.iter().map(String::as_str).eq(argv.iter().copied()))
            .unwrap_or_else(|| panic!("{argv:?} was not run"))
    }

    fn count(&self, argv: &[&str]) -> usize {
        self.calls()
            .iter()
            .filter(|c| c.iter().map(String::as_str).eq(argv.iter().copied()))
            .count()
    }

    fn unit(&self, name: &str) -> (bool, bool) {
        let units = self.units.borrow();
        let u = units.get(name).cloned().unwrap();
        (u.active, u.enabled)
    }

    fn exists(&self, rel: &str) -> bool {
        fs::symlink_metadata(self.root.join(rel)).is_ok()
    }

    fn mode(&self, rel: &str) -> u32 {
        fs::metadata(self.root.join(rel))
            .unwrap()
            .permissions()
            .mode()
            & 0o7777
    }

    /// Every entry of the server's tree with its kind, mode and contents, outside the engine's
    /// own folders.
    fn tree(&self) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        let skip = [
            "var/lib/xpanel-inplace",
            "var/backups/xpanel-inplace",
            "run",
            "proc",
        ];
        let mut stack = vec![PathBuf::new()];
        while let Some(rel) = stack.pop() {
            for e in fs::read_dir(self.root.join(&rel)).unwrap() {
                let e = e.unwrap();
                let child = rel.join(e.file_name());
                if skip.iter().any(|s| child.starts_with(s)) {
                    continue;
                }
                let meta = fs::symlink_metadata(e.path()).unwrap();
                let mode = meta.permissions().mode() & 0o7777;
                let what = if meta.file_type().is_symlink() {
                    format!("link {}", fs::read_link(e.path()).unwrap().display())
                } else if meta.is_dir() {
                    stack.push(child.clone());
                    format!("dir {mode:o}")
                } else {
                    let body = fs::read(e.path()).unwrap();
                    format!("file {mode:o} {}", String::from_utf8_lossy(&body))
                };
                out.insert(child.to_string_lossy().into_owned(), what);
            }
        }
        out
    }
}

static FACTS: PanelFacts = PanelFacts {
    panel: Panel::Cpanel,
    markers: &["/usr/local/cpanel/cpanel"],
    version_file: None,
    monitor_units: &["tailwatchd"],
    units: &["cpanel.service", "ea-php*-php-fpm"],
    packages: &[],
    package_sources: &[],
    paths: &[],
    system_users: &[],
    databases: &[],
    settings: &["/etc/cpanel*"],
    cron_marks: &["/usr/local/cpanel/"],
    measured: None,
    mail_roots: &[],
    backups: &[],
    logs: &[],
    webmail: &[],
    unmount: Some("/home/virtfs"),
};

fn plan() -> Plan {
    let bob = Account {
        user: "bob".into(),
        home: "/home/bob".into(),
        package: Some("default".into()),
        owner: None,
        suspended: false,
        shell: "none".into(),
        limits: Vec::new(),
        features: Vec::new(),
        domains: vec![Domain {
            name: "a.test".into(),
            kind: "primary".into(),
            parent: None,
            doc_root: Some("/home/bob/public_html".into()),
            wildcard: false,
            wildcard_doc_root: None,
            suspended: false,
            without_site: false,
            php: None,
            dkim_selector: None,
        }],
        mailboxes: vec![Mailbox {
            address: "info@a.test".into(),
            own_inbox: false,
            maildir: "/var/vmail/a.test/info/Maildir".into(),
            password: Some(HashScheme::Sha512Crypt),
            quota_bytes: None,
            messages: Some(1),
            autoresponder: false,
        }],
        forwarders: Vec::new(),
        databases: vec![Database {
            name: "bob_wp".into(),
            engine: "mariadb".into(),
            xpanel_name: None,
        }],
        database_users: Vec::new(),
        zones: vec!["a.test".into()],
        certificates: vec![Certificate {
            domain: "a.test".into(),
            path: Some("/var/cpanel/ssl/installed/certs/a_test.crt".into()),
            not_after: None,
        }],
        cron_jobs: Vec::new(),
        php_extensions: Default::default(),
        ftp_users: Vec::new(),
        password: Some(HashScheme::Sha512Crypt),
        disk_bytes: 64,
        shared_login: None,
        xpanel_user: None,
        home_base: None,
        home_place: None,
        backups: Vec::new(),
        logs: Vec::new(),
        applications: Vec::new(),
    };
    Plan {
        detection: Detection {
            panel: Panel::Cpanel,
            panel_version: Some("130.0.5".into()),
            also_present: Vec::new(),
            os: OsFacts {
                id: "ubuntu".into(),
                version_id: "24.04".into(),
                supported: true,
                container: None,
            },
            stack: Stack::default(),
            free_bytes: Vec::new(),
            ports: Vec::new(),
            database: None,
            built_database: None,
        },
        inventory: Inventory {
            accounts: vec![bob],
            packages: Vec::new(),
            settings_files: Vec::new(),
        },
        adopted: vec![
            PlanItem {
                what: "home of bob".into(),
                path: Some("/home/bob".into()),
                bytes: Some(64),
            },
            PlanItem {
                what: "database data".into(),
                path: Some("/var/lib/mysql".into()),
                bytes: Some(5),
            },
        ],
        converted: Vec::new(),
        retired: Retired {
            units: vec!["cpanel.service".into(), "tailwatchd.service".into()],
            packages: vec!["cpanel-perl".into()],
            package_sources: vec!["/etc/apt/sources.list.d/cpanel.list".into()],
            paths: vec!["/usr/local/cpanel".into(), "/var/cpanel".into()],
            system_users: Vec::new(),
            databases: vec!["cphulkd".into(), "roundcube".into(), "horde".into()],
            customer_databases: vec!["roundcube".into(), "horde".into()],
            cron_marks: vec!["/usr/local/cpanel/".into()],
            deferred: Vec::new(),
        },
        notices: Vec::new(),
        refusals: Vec::new(),
        needed_bytes: 1024,
        mail_roots: vec![
            "/var/vmail".into(),
            "/var/mailleft".into(),
            "/var/mail".into(),
        ],
        backups: vec!["/backup".into()],
        services: Vec::new(),
        server: ServerFacts {
            hostname: Some("host.example.test".into()),
            nameservers: Some(vec!["ns1.example.test".into(), "ns2.example.test".into()]),
            admin_email: Some("root@example.test".into()),
            upload_mb: Some(256),
            database_collation: Some("latin1_swedish_ci".into()),
            database_mode: Some(String::new()),
        },
        addresses: Vec::new(),
    }
}

/// An instance of the template unit the install writes, and the unit the run itself is in.
const APP_RESTART: &str = "xpanel-app-restart@bob.service";
const ROLLBACK_TERMINAL: &str = "xpanel-terminal-1.service";

struct Fake {
    plan: Plan,
    log: RefCell<Vec<String>>,
    /// The site's answer after the cutover.
    after: Cell<&'static str>,
    /// How often the site is slow after the cutover before it gives that answer.
    slow: Cell<usize>,
    /// Its answer after a rollback.
    again: Cell<&'static str>,
    /// Its answer after the cleanup.
    last: Cell<&'static str>,
    /// The site's certificate since the cutover; it had `old` before.
    certificate: Cell<Option<&'static str>>,
    /// The change whose first adoption stops the process.
    crash_at: RefCell<Option<String>>,
    /// More changes for bob's adoption.
    extra: RefCell<Vec<Adoption>>,
    /// The import of the account into xPanel's state fails.
    state_fails: Cell<bool>,
    serve_fails: Cell<bool>,
    /// The packages cannot come ahead: a source was added, then the download failed.
    ahead_fails: Cell<bool>,
    /// What the sites had to say "later" with as the return took them off the host.
    withdrawn: Cell<Later>,
}

impl Fake {
    fn new(plan: Plan) -> Fake {
        Fake {
            plan,
            log: RefCell::new(Vec::new()),
            after: Cell::new("200"),
            slow: Cell::new(0),
            again: Cell::new("200"),
            last: Cell::new("200"),
            certificate: Cell::new(None),
            crash_at: RefCell::new(None),
            extra: RefCell::new(Vec::new()),
            state_fails: Cell::new(false),
            serve_fails: Cell::new(false),
            ahead_fails: Cell::new(false),
            withdrawn: Cell::new((false, false)),
        }
    }

    fn logged(&self, what: &str) -> usize {
        self.log.borrow().iter().filter(|l| *l == what).count()
    }
}

fn site(pass: Pass, answer: &str) -> Vec<Check> {
    let (before, after) = match pass {
        Pass::Before => (Some(answer.to_owned()), None),
        _ => (None, Some(answer.to_owned())),
    };
    vec![Check {
        kind: "site".into(),
        subject: "a.test".into(),
        state: CheckState::Passed,
        critical: true,
        before,
        after,
        detail: None,
    }]
}

impl Parts for Fake {
    fn detect(&self, _: &dyn Host) -> Result<Detection> {
        Ok(self.plan.detection.clone())
    }
    fn plan(&self, _: &dyn Host, _: &Detection, _: &[String]) -> Result<Plan> {
        Ok(self.plan.clone())
    }
    fn facts(&self, _: Panel) -> Result<&'static PanelFacts> {
        Ok(&FACTS)
    }
    fn stage(&self, _: &dyn Host, run: &RunCtx, _: &Plan, _: &[String]) -> Result<()> {
        // The adoption program refuses a run id that is not a UUID, a dry run's too.
        assert!(uuid::Uuid::parse_str(&run.id).is_ok(), "run id {}", run.id);
        self.log
            .borrow_mut()
            .push(format!("stage dry-run={}", run.dry_run));
        Ok(())
    }
    fn probe(&self, _: &dyn Host, _: &Plan, pass: Pass) -> Result<Vec<Check>> {
        self.log
            .borrow_mut()
            .push(format!("probe {}", pass.as_str()));
        let answer = match pass {
            Pass::After if self.slow.get() > 0 => {
                self.slow.set(self.slow.get() - 1);
                "301"
            }
            Pass::After => self.after.get(),
            Pass::BeforeAgain => self.again.get(),
            Pass::Before => "200",
            Pass::Final => self.last.get(),
        };
        let mut checks = site(pass, answer);
        if let Some(now) = self.certificate.get() {
            let old = matches!(pass, Pass::Before | Pass::BeforeAgain);
            let kind = |kind: &str, answer| Check {
                kind: kind.into(),
                ..site(pass, answer).remove(0)
            };
            checks.push(kind("certificate", if old { "old" } else { now }));
            if !old {
                checks.push(kind("tls", "a.test"));
            }
        }
        Ok(checks)
    }
    fn mapping(&self, _: &dyn Host, _: &Plan) -> Result<Vec<Mapping>> {
        Ok(vec![
            Mapping {
                account: "bob".into(),
                kind: "mailbox".into(),
                subject: "info@a.test".into(),
                source: Some("/var/vmail/a.test/info/Maildir".into()),
                xpanel: Some("/home/bob/mail/a.test/info".into()),
                state: MappingState::Converted,
                note: Some("moved into the account's mail folder".into()),
            },
            Mapping {
                account: "bob".into(),
                kind: "webmail".into(),
                subject: "contacts of info@a.test".into(),
                source: Some("roundcube.contacts".into()),
                xpanel: Some("/home/bob/.caldav/collection-root/info@a.test/contacts".into()),
                state: MappingState::Converted,
                note: Some("2 contacts".into()),
            },
            // A limit that is not carried is named in the report and fails nothing.
            Mapping {
                account: "bob".into(),
                kind: "limit".into(),
                subject: "BACKUPS".into(),
                source: Some("3".into()),
                xpanel: None,
                state: MappingState::NotCarried,
                note: Some("the account's plan has no backups".into()),
            },
        ])
    }
    fn packages_ahead(&self, host: &dyn Host, p: &Plan, _: &[String], _: &[String]) -> Result<()> {
        self.log.borrow_mut().push("packages-ahead".to_owned());
        if p.detection.os.id == "almalinux" {
            host.run(&["dnf", "-y", "upgrade", "nginx"], None).unwrap();
            fs::write(host.root().join("etc/yum.repos.d/epel.repo"), "[epel]\n").unwrap();
        }
        if self.ahead_fails.get() {
            for (file, text) in [
                ("etc/yum.repos.d/crb.repo", "enabled=1\n"),
                ("etc/yum.repos.d/epel.repo", "[epel]\n"),
                ("etc/apt/sources.list.d/own.sources", "Enabled: no\n"),
                ("etc/apt/sources.list.d/added.sources", "Enabled: yes\n"),
            ] {
                let file = host.root().join(file);
                if file.parent().unwrap().exists() {
                    fs::write(file, text).unwrap();
                }
            }
            return Err(LifecycleError::prerequisite(
                "INPLACE_COMMAND_FAILED",
                "a mirror did not answer",
            ));
        }
        Ok(())
    }
    fn install(
        &self,
        host: &dyn Host,
        _: &RunCtx,
        _: &Plan,
        args: &[String],
    ) -> Result<Vec<Notice>> {
        self.log
            .borrow_mut()
            .push(format!("install {}", args.join(" ")));
        if self.crash_at.borrow().as_deref() == Some("install") {
            self.crash_at.borrow_mut().take();
            panic!("the process stops here");
        }
        let root = host.root();
        let w = |rel: &str, body: &str| {
            let p = root.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, body).unwrap();
        };
        w("opt/xpanel/releases/1/bin/xpanel-ctl", "binary");
        symlink("releases/1", root.join("opt/xpanel/current")).unwrap();
        symlink(
            "/opt/xpanel/current/bin/xpanel-ctl",
            root.join("usr/local/bin/xpanel-ctl"),
        )
        .unwrap();
        w(
            "usr/local/bin/php",
            "#!/bin/sh\n# Managed by xPanel: the server's default PHP version\n",
        );
        w("etc/xpanel/server.secret", "secret");
        w("var/lib/xpanel/state/accounts/bob.json", "{}");
        w("etc/systemd/system/xpanel-api.service", "[Service]\n");
        w(
            "etc/systemd/system/xpanel-php-fpm-bob-8.3.service",
            "[Service]\n",
        );
        w(
            "etc/systemd/system/xpanel-app-restart@.service",
            "[Service]\n",
        );
        w("etc/nginx/conf.d/xpanel.conf", "server { listen 2083; }\n");
        w("etc/nginx/nginx.conf", "events {} # xpanel\n");
        // What the installer and the agent change beyond their own folders.
        w(
            "etc/fstab",
            "/dev/md2 / ext4 defaults,usrjquota=aquota.user,jqfmt=vfsv1 0 1\n",
        );
        w(
            "etc/shells",
            "/bin/sh\n/bin/bash\n/usr/local/bin/xpanel-jailshell\n",
        );
        // Its copies of the system files it changes, its own boot-time folders and a file left
        // in a folder the server lacked once its package goes.
        w(
            "etc/fstab.bak.20261222T201756Z",
            "/dev/md2 / ext4 defaults 0 1\n",
        );
        w(
            "etc/shells.bak.20261222T201349Z.97064",
            "/bin/sh\n/bin/bash\n",
        );
        w(
            "etc/tmpfiles.d/xpanel.conf",
            "d /run/xpanel 0755 root root -\n",
        );
        w("etc/powerdns/named.conf.xpanel-zones", "");
        w("etc/opendkim/signing.json", "{}");
        w("var/lib/redis/dump.rdb", "");
        w("usr/bin/webalizer", "binary");
        w("etc/opendkim.conf.bak.1797986162", "Syslog yes\n");
        w(
            "etc/sysctl.d/99-xpanel-symlink-protection.conf",
            "fs.protected_symlinks=1\n",
        );
        w("etc/aliases.db", "postfix\n");
        // What the installer, the agent and the packages put outside the settings.
        for own in [
            "aquota.user",
            "root/xpanel-root-password",
            "usr/local/libexec/xpanel/hooks/after",
            "usr/local/sbin/xpanel-host-task",
            "usr/share/xpanel/default/index.html",
            "var/cache/xpanel/nginx/a",
            "var/lib/powerdns/zones/a.test.zone",
            "var/lib/xpanel-stats/geoip/country.db",
            "var/log/nginx/xpanel-dav.access.log",
            "var/spool/powerdns/queue",
        ] {
            w(own, "xpanel");
        }
        fs::rename(
            root.join("var/lib/apache2/module/enabled_by_maint/mpm_event"),
            root.join("var/lib/apache2/module/enabled_by_maint/mpm_prefork"),
        )
        .unwrap();
        w(
            "etc/apt/sources.list.d/ondrej-ubuntu-php-jammy.list",
            "deb http://ppa\n",
        );
        // Settings no server's folder holds: a package's schedule, the web server's drop-in and a
        // system file it rewrites.
        w("etc/cron.d/awstats", "*/10 * * * * www-data true\n");
        w(
            "etc/systemd/system/nginx.service.d/90-xpanel-limits.conf",
            "[Service]\nLimitNOFILE=65535\n",
        );
        w("etc/cloud/templates/hosts.debian.tmpl", "127.0.1.1 host\n");
        // The folders the agent makes in a home, and the modes it sets.
        for dir in ["home/bob/logs", "home/bob/tmp", "home/bob/.xpanel-probe"] {
            fs::create_dir(root.join(dir)).unwrap();
        }
        for (dir, mode) in [
            ("home", 0o711),
            ("home/bob", 0o750),
            ("home/bob/mail", 0o700),
        ] {
            fs::set_permissions(root.join(dir), fs::Permissions::from_mode(mode)).unwrap();
        }
        host.run(&["systemctl", "enable", "nftables.service"], None)
            .unwrap();
        host.run(&["systemctl", "start", "nftables.service"], None)
            .unwrap();
        crate::inplace::system::run_ok(host, &["apt-get", "-y", "-q", "install", "postfix"])?;
        let passwd = fs::read_to_string(root.join("etc/passwd")).unwrap();
        w(
            "etc/passwd",
            &format!("{passwd}xpanel:x:990:990::/var/lib/xpanel:/usr/sbin/nologin\n"),
        );
        for unit in [
            "pdns.service",
            "opendkim.service",
            "postfix.service",
            "dovecot.service",
            "xpanel-php-fpm-bob-8.3.service",
            "nginx.service",
            "xpanel-lifecycle.socket",
            "xpanel-agent.service",
            "xpanel-api.service",
        ] {
            host.run(&["systemctl", "enable", unit], None).unwrap();
        }
        for unit in [APP_RESTART, ROLLBACK_TERMINAL] {
            host.run(&["systemctl", "enable", unit], None).unwrap();
            host.run(&["systemctl", "start", unit], None).unwrap();
        }
        w(
            "proc/self/cgroup",
            &format!("0::/system.slice/{ROLLBACK_TERMINAL}\n"),
        );
        Ok(vec![Notice {
            code: "installer-warning".into(),
            message: "Webalizer statistics could not be built".into(),
            subject: None,
        }])
    }
    fn closing_note(&self, _: &dyn Host, a: &[String], certificate: &str) -> Result<String> {
        Ok(format!("closing words: {certificate} {}\n", a.join(" ")))
    }
    fn adoption(&self, _: &dyn Host, _: &RunCtx, _: &Plan, a: &Account) -> Result<AdoptionList> {
        let mut changes = vec![
            Adoption {
                name: "owner".into(),
                undo: Undo::Owners {
                    paths: vec![a.home.clone(), "/var/mail".into()],
                },
            },
            Adoption {
                name: "maildir info@a.test".into(),
                undo: Undo::Rename {
                    from: "/var/vmail/a.test/info/Maildir".into(),
                    to: "/home/bob/mail/a.test/info".into(),
                },
            },
            Adoption {
                name: "database bob_wp".into(),
                undo: Undo::Database(moved_database()),
            },
            Adoption {
                name: "wp-config path".into(),
                undo: Undo::Adoption {
                    account: a.user.clone(),
                    change: "wp-config path".into(),
                },
            },
        ];
        changes.extend(self.extra.borrow().iter().cloned());
        Ok(AdoptionList {
            changes,
            notices: Vec::new(),
        })
    }
    fn adopt(
        &self,
        host: &dyn Host,
        _: &RunCtx,
        _: &Plan,
        _: &Account,
        change: &Adoption,
    ) -> Result<Vec<Notice>> {
        self.log.borrow_mut().push(format!("adopt {}", change.name));
        let crash = self.crash_at.borrow().as_deref() == Some(change.name.as_str());
        if crash {
            self.crash_at.borrow_mut().take();
            panic!("the process stops here");
        }
        if let Undo::Rename { from, to } = &change.undo
            && host.path(from).exists()
        {
            fs::rename(host.path(from), host.path(to)).unwrap();
        }
        Ok(Vec::new())
    }
    fn rehearse(&self, _: &dyn Host, _: &RunCtx, _: &Plan) -> Result<()> {
        self.log.borrow_mut().push("rehearse".to_owned());
        Ok(())
    }
    fn unadopt(&self, _: &dyn Host, _: &RunCtx, account: &str, change: &str) -> Result<()> {
        self.log
            .borrow_mut()
            .push(format!("unadopt {account} {change}"));
        Ok(())
    }
    fn state(&self, _: &dyn Host, _: &RunCtx, account: &Account) -> Result<()> {
        self.log
            .borrow_mut()
            .push(format!("state {}", account.user));
        if self.state_fails.get() {
            return Err(LifecycleError::attention(
                "INPLACE_IMPORT_FAILED",
                "the import refused the account",
            ));
        }
        Ok(())
    }
    fn serve(&self, _: &dyn Host, _: &RunCtx, accounts: &[&Account]) -> Result<Vec<Mapping>> {
        let users: Vec<&str> = accounts.iter().map(|a| a.user.as_str()).collect();
        self.log
            .borrow_mut()
            .push(format!("serve {}", users.join(" ")));
        if self.serve_fails.get() {
            return Err(LifecycleError::attention(
                "INPLACE_STATE_REFUSED",
                "xPanel refused to apply the accounts to the host: bob: no PHP",
            ));
        }
        Ok(imported_rows())
    }
    fn unstate(&self, _: &dyn Host, _: &RunCtx, account: &str) -> Result<()> {
        self.log.borrow_mut().push(format!("unstate {account}"));
        Ok(())
    }
    fn withdraw(&self, host: &dyn Host, _: &RunCtx) -> Result<()> {
        self.withdrawn.set(later(host));
        self.log.borrow_mut().push("withdraw".to_owned());
        Ok(())
    }
    /// Marks its place among the host's commands, where the live parts call `xwhmapi`.
    fn compile(&self, host: &dyn Host) -> Result<()> {
        super::system::run_ok(host, &["xwhmapi", "POST", "/api/server/reconcile"]).map(|_| ())
    }
    fn settings(&self, host: &dyn Host, plan: &Plan, args: &[String]) -> Result<Vec<Notice>> {
        super::live::save_settings(host, plan, args)
    }
}

/// The rows bob's import gives: one the report holds already, one only the import knows.
fn imported_rows() -> Vec<Mapping> {
    vec![
        Mapping {
            account: "bob".into(),
            kind: "mailbox".into(),
            subject: "info@a.test".into(),
            source: Some("info@a.test".into()),
            xpanel: Some("info@a.test".into()),
            state: MappingState::Same,
            note: None,
        },
        Mapping {
            account: "bob".into(),
            kind: "owner".into(),
            subject: "root".into(),
            source: Some("root".into()),
            xpanel: Some("root".into()),
            state: MappingState::Same,
            note: None,
        },
    ]
}

/// The stand-in parts with the release's own adoption: the reader and the adoption program run
/// as `Live` runs them.
struct Program {
    fake: Fake,
    live: Live,
}

impl Parts for Program {
    fn detect(&self, host: &dyn Host) -> Result<Detection> {
        self.fake.detect(host)
    }
    fn plan(&self, host: &dyn Host, detection: &Detection, args: &[String]) -> Result<Plan> {
        self.fake.plan(host, detection, args)
    }
    fn facts(&self, panel: Panel) -> Result<&'static PanelFacts> {
        self.fake.facts(panel)
    }
    fn stage(&self, h: &dyn Host, run: &RunCtx, plan: &Plan, a: &[String]) -> Result<()> {
        self.fake.stage(h, run, plan, a)
    }
    fn probe(&self, host: &dyn Host, plan: &Plan, pass: Pass) -> Result<Vec<Check>> {
        self.fake.probe(host, plan, pass)
    }
    fn mapping(&self, host: &dyn Host, plan: &Plan) -> Result<Vec<Mapping>> {
        self.fake.mapping(host, plan)
    }
    fn packages_ahead(&self, h: &dyn Host, p: &Plan, a: &[String], g: &[String]) -> Result<()> {
        self.fake.packages_ahead(h, p, a, g)
    }
    fn install(
        &self,
        h: &dyn Host,
        run: &RunCtx,
        plan: &Plan,
        a: &[String],
    ) -> Result<Vec<Notice>> {
        self.fake.install(h, run, plan, a)
    }
    fn closing_note(&self, h: &dyn Host, a: &[String], certificate: &str) -> Result<String> {
        self.fake.closing_note(h, a, certificate)
    }
    fn adoption(&self, h: &dyn Host, run: &RunCtx, p: &Plan, a: &Account) -> Result<AdoptionList> {
        self.live.adoption(h, run, p, a)
    }
    fn adopt(
        &self,
        host: &dyn Host,
        run: &RunCtx,
        plan: &Plan,
        account: &Account,
        change: &Adoption,
    ) -> Result<Vec<Notice>> {
        self.live.adopt(host, run, plan, account, change)
    }
    fn rehearse(&self, host: &dyn Host, run: &RunCtx, plan: &Plan) -> Result<()> {
        self.fake.rehearse(host, run, plan)
    }
    fn unadopt(&self, host: &dyn Host, run: &RunCtx, account: &str, change: &str) -> Result<()> {
        self.live.unadopt(host, run, account, change)
    }
    fn state(&self, host: &dyn Host, run: &RunCtx, account: &Account) -> Result<()> {
        self.fake.state(host, run, account)
    }
    fn serve(&self, host: &dyn Host, run: &RunCtx, list: &[&Account]) -> Result<Vec<Mapping>> {
        self.fake.serve(host, run, list)
    }
    fn unstate(&self, host: &dyn Host, run: &RunCtx, account: &str) -> Result<()> {
        self.fake.unstate(host, run, account)
    }
    fn withdraw(&self, host: &dyn Host, run: &RunCtx) -> Result<()> {
        self.fake.withdraw(host, run)
    }
    fn compile(&self, host: &dyn Host) -> Result<()> {
        self.fake.compile(host)
    }
    fn settings(&self, host: &dyn Host, plan: &Plan, args: &[String]) -> Result<Vec<Notice>> {
        self.fake.settings(host, plan, args)
    }
}

fn request() -> ApplyRequest {
    ApplyRequest {
        installer_args: vec!["--with-mail".into()],
        ..ApplyRequest::default()
    }
}

fn run_id(applied: Applied) -> String {
    match applied {
        Applied::Run(id) => id,
        Applied::DryRun(_) => panic!("a dry run"),
    }
}

fn state(host: &Fixture, id: &str) -> RunState {
    Journal::open(host).unwrap().run(id).unwrap().state
}

fn strings(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

fn quarantine(id: &str, rel: &str) -> String {
    format!("{}/{id}/{rel}", &QUARANTINE_BASE[1..])
}

fn snapshot(id: &str, rel: &str) -> String {
    format!("{}/{id}/{rel}", &SNAPSHOT_BASE[1..])
}

#[test]
fn a_dry_run_changes_nothing_and_lists_every_step_in_order() {
    let host = Fixture::new();
    let parts = Fake::new(plan());
    let before = host.tree();
    let req = ApplyRequest {
        dry_run: true,
        cleanup_after_verify: true,
        ..request()
    };
    let Applied::DryRun(out) = apply(&host, &parts, &req).unwrap() else {
        panic!("not a dry run");
    };
    assert_eq!(host.tree(), before);
    for call in host.calls() {
        let read = matches!(
            call.iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .as_slice(),
            ["systemctl", "show", ..]
                | ["dpkg-query", ..]
                | ["dpkg-statoverride", "--list"]
                | ["apt-get", "-s", ..]
        );
        assert!(read, "a dry run ran {call:?}");
    }
    assert!(!host.exists("var/lib/xpanel-inplace/journal.sqlite"));
    assert_eq!(parts.logged("stage dry-run=true"), 1);
    let actions = out["actions"].as_array().unwrap();
    let steps: Vec<&str> = actions
        .iter()
        .map(|a| a["step"].as_str().unwrap())
        .collect();
    let at = |s: &str| steps.iter().position(|x| *x == s).unwrap();
    assert!(at("snapshot-archive") < at("stage"));
    assert!(at("stage") < at("probe-before"));
    assert!(at("stop-units") < at("quarantine /var/spool/cron/crontabs/bob"));
    assert!(at("quarantine /var/spool/cron/crontabs/bob") < at("quarantine /usr/local/cpanel"));
    assert!(at("quarantine /var/cpanel") < at("remove-packages"));
    assert!(at("remove-packages") < at("install"));
    assert!(at("install") < at("adopt bob owner"));
    assert!(at("adopt bob database bob_wp") < at("start-units"));
    assert!(at("start-units") < at("state bob"));
    assert_eq!(
        actions[at("state bob")]["undo"],
        serde_json::json!({ "kind": "state", "account": "bob" })
    );
    assert!(at("state bob") < at("verify"));
    assert!(at("verify") < at("tasks") && at("tasks") < at("remove"));
    assert!(at("remove") < at("keep"));
    assert!(at("keep") < at("verify-final"));
    assert_eq!(
        actions[at("snapshot-packages")]["packages"]["cached"],
        serde_json::json!(["cpanel-perl=5.36-1", "bsd-mailx=8.1.2-2"])
    );
    // The monitor first, then the scheduler, the panel, mail, the web and PHP; the database
    // server keeps running.
    assert_eq!(
        actions[at("stop-units")]["stop"],
        serde_json::json!([
            "tailwatchd.service",
            "cron.service",
            "cpanel.service",
            "exim4.service",
            "dovecot.service",
            "nginx.service",
            "php8.1-fpm.service"
        ])
    );
    assert_eq!(
        actions[at("stop-units")]["pause"],
        serde_json::json!(["cron.service"])
    );
}

pub(super) fn built_database() -> BuiltDatabase {
    BuiltDatabase {
        version: "10.11.10-MariaDB".into(),
        base: "/www/server/mysql".into(),
        data: "/www/server/data".into(),
        own_disk: false,
        socket: "/tmp/mysql.sock".into(),
        settings: BTreeMap::new(),
        limited: BTreeMap::new(),
        left: Vec::new(),
    }
}

/// While the new database server still runs, its data cannot go back: no server starts without
/// them, no package goes that could take them along, and the same command goes on later. The
/// database server of a container is another one.
#[test]
fn a_return_waits_for_the_data_of_the_old_database_server() {
    let host = Fixture::new();
    fs::rename(
        host.root.join("var/lib/mysql"),
        host.root.join("var/lib/mysql-of-the-system"),
    )
    .unwrap();
    host.write("www/server/data/mysql/db.frm", "rows");
    (host.withdrawn.borrow_mut()).insert("mariadb-server".into(), Some("1:10.11.14"));
    let runs = |pid: u32, root: &Path| {
        let folder = host.root.join(format!("proc/{pid}"));
        fs::create_dir_all(&folder).unwrap();
        symlink("/usr/sbin/mariadbd", folder.join("exe")).unwrap();
        symlink(root, folder.join("root")).unwrap();
    };
    let mut old = plan();
    old.detection.built_database = Some(built_database());
    let parts = Fake::new(old);
    let id = run_id(apply(&host, &parts, &request()).unwrap());
    assert_eq!(state(&host, &id), RunState::Verified);
    host.installed
        .borrow_mut()
        .insert("mariadb-server".into(), "10.11.14".into());
    runs(77, &host.root);
    runs(78, &host.root.join("var/log"));

    let seen = host.calls().len();
    let back = strings(&["rollback", &id]);
    cli::run(&back, &host, &parts).unwrap();
    assert_eq!(state(&host, &id), RunState::RollbackFailed);
    assert!(host.exists("var/lib/mysql/mysql/db.frm"));
    let calls = host.calls()[seen..].to_vec();
    assert!(
        !(calls.iter()).any(|c| c.iter().any(|a| a == "--purge")
            || (c[0] == "systemctl" && c[1] == "start" && c[2] != "apt-daily.timer")),
        "{calls:?}"
    );

    fs::remove_dir_all(host.root.join("proc/77")).unwrap();
    // As a purge that was cut off leaves a package of the run.
    (host.installed.borrow_mut()).insert("apache2".into(), "settings".into());
    cli::run(&back, &host, &parts).unwrap();
    assert_eq!(state(&host, &id), RunState::RolledBack);
    assert!(!host.installed.borrow().contains_key("apache2"));
    assert!(host.exists("www/server/data/mysql/db.frm"));
    let calls = host.calls.borrow();
    let at = |word: &str| calls.iter().position(|c| c.0.iter().any(|a| a == word));
    let answer = at("debconf-set-selections").unwrap();
    assert_eq!(
        calls[answer].1,
        "mariadb-server mariadb-server/postrm_remove_databases boolean false\n"
    );
    assert!(answer < at("--purge").unwrap());
}

/// MariaDB's own source names the client programs otherwise than Ubuntu 22.04, and no package of
/// the one goes in beside those of the other.
#[test]
fn a_return_gives_the_system_its_own_client_programs_of_the_database_back() {
    let host = Fixture::new();
    fs::remove_dir_all(host.root.join("var/lib/mysql")).unwrap();
    host.write("www/server/data/mysql/db.frm", "rows");
    (host.withdrawn.borrow_mut()).insert("mariadb-server".into(), Some("1:10.11.14"));
    let has = |name: &str, version: &str| {
        (host.installed.borrow_mut()).insert(name.into(), version.into());
    };
    has("mariadb-client-10.6", "10.6");
    has("mariadb-client", "10.6");
    has("mysql-libs", "8.0");
    let before = host.installed.borrow().clone();
    let mut old = plan();
    old.detection.built_database = Some(built_database());
    // What needs the system's own files of the database would keep the new server out.
    old.retired.packages.push("mysql-libs".into());
    let parts = Fake::new(old);
    let id = run_id(apply(&host, &parts, &request()).unwrap());
    assert_eq!(state(&host, &id), RunState::Verified);
    assert!(!host.installed.borrow().contains_key("mysql-libs"));
    host.installed.borrow_mut().remove("mariadb-client-10.6");
    has("mariadb-client", "10.11");
    has("mariadb-client-core", "10.11");
    cli::run(&strings(&["rollback", &id]), &host, &parts).unwrap();
    assert_eq!(state(&host, &id), RunState::RolledBack);
    assert_eq!(*host.installed.borrow(), before);
}

/// The unit's own stop, once xPanel's drop-in for it is gone, would empty the tables of ufw and of
/// every other program.
#[test]
fn a_return_turns_xpanels_firewall_off_before_its_files_go() {
    let host = Fixture::new();
    let parts = Fake::new(plan());
    let id = run_id(apply(&host, &parts, &request()).unwrap());
    assert_eq!(host.unit("nftables.service"), (true, true));
    let seen = host.calls().len();
    cli::run(&strings(&["rollback", &id]), &host, &parts).unwrap();
    assert_eq!(host.unit("nftables.service"), (false, false));
    let calls = host.calls()[seen..].to_vec();
    let at = |argv: &[&str]| {
        let found: Vec<usize> = (calls.iter().enumerate())
            .filter(|(_, c)| c.iter().map(String::as_str).eq(argv.iter().copied()))
            .map(|(i, _)| i)
            .collect();
        found
    };
    let stop = at(&["systemctl", "stop", "nftables.service"]);
    assert_eq!(stop.len(), 1, "{stop:?}");
    assert!(stop[0] < at(&["systemctl", "daemon-reload"])[0]);
}

/// What the scripts of packages wrote last is lost when the power goes, and the package database
/// holds them for installed: such a run only goes back.
#[test]
fn a_run_the_server_restarted_under_while_packages_came_only_goes_back() {
    let host = Fixture::new();
    let parts = Fake::new(plan());
    *parts.crash_at.borrow_mut() = Some("install".into());
    let crash = std::panic::AssertUnwindSafe(|| apply(&host, &parts, &request()));
    assert!(std::panic::catch_unwind(crash).is_err());
    let journal = Journal::open(&host).unwrap();
    let id = journal.runs().unwrap()[0].id.clone();
    let status = || cli::run(&strings(&["status"]), &host, &parts).unwrap().1;
    host.write("proc/stat", "cpu 1\nbtime 1000000000\n");
    assert!(status().contains("apply --run-id="));

    host.write("proc/stat", "cpu 1\nbtime 9000000000\n");
    let said = status();
    assert!(!said.contains("apply --run-id="), "{said}");
    assert!(said.contains("may be empty") && said.contains(&format!("rollback {id}")));
    let on = strings(&["apply", &format!("--run-id={id}")]);
    let refused = cli::run(&on, &host, &parts).unwrap_err();
    assert!(refused.to_string().contains("rollback"), "{refused}");
    // The start of the server knows which of the two it is.
    cli::run(&strings(&["after-restart", &id]), &host, &parts).unwrap();
    assert_eq!(state(&host, &id), RunState::RolledBack);
}

/// Nobody is at the server when it restarts, and its sites are down.
#[test]
fn a_run_a_restart_cut_goes_on_by_itself_three_times_at_most() {
    let host = Fixture::new();
    let wants = Path::new(restart::WANTED).parent().unwrap();
    fs::create_dir_all(host.path(wants)).unwrap();
    let parts = Fake::new(plan());
    let cut_at = |change: &str| *parts.crash_at.borrow_mut() = Some(change.into());
    let laid =
        || host.exists(&restart::UNIT[1..]) && host.path(Path::new(restart::WANTED)).is_symlink();
    cut_at("maildir info@a.test");
    let crash = std::panic::AssertUnwindSafe(|| apply(&host, &parts, &request()));
    assert!(std::panic::catch_unwind(crash).is_err());
    let id = Journal::open(&host).unwrap().runs().unwrap()[0].id.clone();
    assert!(laid());
    assert!(
        fs::read_to_string(host.path(Path::new(restart::UNIT)))
            .unwrap()
            .contains(&format!("inplace after-restart {id}"))
    );
    let start = || cli::run(&strings(&["after-restart", &id]), &host, &parts);
    let before = host.calls.borrow().len();
    for _ in 0..2 {
        cut_at("maildir info@a.test");
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(start)).is_err());
        assert!(laid());
    }
    // Nothing is looked at while the server still starts its services.
    let asks = strings(&["systemctl", "is-system-running"]);
    assert!(
        host.calls.borrow()[before..][..2]
            .iter()
            .all(|(a, _)| *a == asks)
    );
    start().unwrap();
    assert_eq!(state(&host, &id), RunState::Verified);
    assert!(!laid());

    for _ in 0..3 {
        restart::goes_back(&host, &id).unwrap();
    }
    restart::keep(&host, &id);
    let tired = start().unwrap_err().to_string();
    assert!(tired.contains("apply --run-id") && !laid(), "{tired}");
}

/// aaPanel's records, with one address it blocks.
fn aapanel_records(host: &Fixture) {
    host.write("www/server/panel/data/default.db", "");
    let file = host.root.join("www/server/panel/data/default.db");
    let made = rusqlite::Connection::open(file).unwrap().execute_batch(
        "CREATE TABLE black_white (ip TEXT, add_type TEXT, timeout INTEGER);
         INSERT INTO black_white VALUES ('192.0.2.9', 'black', 0);",
    );
    made.unwrap();
}

/// The quarantine takes the panel's records away, and a continued run no longer asks them.
#[test]
fn a_run_goes_on_without_the_records_of_the_panel() {
    let host = Fixture::new();
    aapanel_records(&host);
    let mut old = plan();
    old.detection.panel = Panel::Aapanel;
    old.detection.stack.firewall = vec!["ufw".into()];
    old.retired.paths.push("/www/server/panel".into());
    let parts = Fake::new(old);
    *parts.crash_at.borrow_mut() = Some("install".into());
    let crash = std::panic::AssertUnwindSafe(|| apply(&host, &parts, &request()));
    assert!(std::panic::catch_unwind(crash).is_err());
    assert!(!host.exists("www/server/panel/data/default.db"));
    let id = Journal::open(&host).unwrap().runs().unwrap()[0].id.clone();
    let on = strings(&["apply", &format!("--run-id={id}")]);
    cli::run(&on, &host, &parts).unwrap();
    assert_eq!(state(&host, &id), RunState::Verified);
    let asked = |c: &&Vec<String>| c[..] == ["ufw", "prepend", "deny", "from", "192.0.2.9"];
    assert_eq!(host.calls().iter().filter(asked).count(), 1);
}

/// The data of a server the panel built move between its stop and the install, and what asks the
/// database on the way back waits until the new server has them.
#[test]
fn a_server_the_panel_built_hands_its_data_over_before_the_install() {
    let host = Fixture::new();
    aapanel_records(&host);
    let mut old = plan();
    old.detection.panel = Panel::Aapanel;
    old.detection.stack.firewall = vec!["ufw".into()];
    old.detection.built_database = Some(built_database());
    let req = ApplyRequest {
        dry_run: true,
        ..request()
    };
    let Applied::DryRun(out) = apply(&host, &Fake::new(old), &req).unwrap() else {
        panic!("not a dry run");
    };
    let actions = out["actions"].as_array().unwrap();
    let mut at = 0;
    for step in [
        "packages-ahead",
        "blocked-addresses",
        "stop-units",
        "database-data",
        "quarantine /usr/local/cpanel",
        "remove-packages",
        "install",
        "package-files",
        "firewall",
        "database-users",
        "adopt bob owner",
        "start-units",
    ] {
        let found = actions[at..].iter().position(|a| a["step"] == step);
        at += found.unwrap_or_else(|| panic!("{step} comes too early or not at all")) + 1;
    }
    let data = actions.iter().find(|a| a["step"] == "database-data");
    assert_eq!(
        data.unwrap()["undo"],
        serde_json::json!({ "kind": "databaseData", "from": "/www/server/data", "to": "/var/lib/mysql" })
    );
}

/// firewalld stays beside a panel that does not bring it, and keeps shut what it does not know.
#[test]
fn a_firewalld_that_stays_lets_xpanel_s_ports_in() {
    for (goes, steps) in [(false, 1), (true, 0)] {
        let host = Fixture::new();
        let mut old = plan();
        old.detection.stack.firewall = vec!["firewalld".into()];
        if goes {
            old.retired.packages.push("firewalld".into());
        }
        let req = ApplyRequest {
            dry_run: true,
            ..request()
        };
        let Applied::DryRun(out) = apply(&host, &Fake::new(old), &req).unwrap() else {
            panic!("not a dry run");
        };
        let actions = out["actions"].as_array().unwrap();
        let found = actions.iter().filter(|a| a["step"] == "firewall").count();
        assert_eq!(found, steps, "goes: {goes}");
    }
}

/// The web server says "later" while the other packages come, and after a restart meanwhile.
#[test]
fn nginx_comes_before_the_other_packages_where_the_panel_built_its_own() {
    let host = Fixture::new();
    aapanel_records(&host);
    let mut old = plan();
    old.detection.panel = Panel::Aapanel;
    let id = run_id(apply(&host, &Fake::new(old), &request()).unwrap());
    assert_eq!(state(&host, &id), RunState::Verified);
    let calls = host.calls.borrow();
    let at = |first: &str, last: &str| {
        let found = calls
            .iter()
            .position(|c| c.0.iter().any(|a| a == first) && c.0.last().is_some_and(|a| a == last));
        found.unwrap_or_else(|| panic!("no {first} of {last}"))
    };
    let nginx = at("--no-install-recommends", "nginx");
    assert!(nginx < at("--now", "nginx.service"));
    assert!(at("--now", "nginx.service") < at("install", "postfix"));
}

/// The old panel serves on, with the package sources it had.
#[test]
fn packages_that_cannot_come_ahead_change_nothing_on_enterprise_linux() {
    let host = Fixture::new();
    host.write("etc/yum.repos.d/crb.repo", "enabled=0\n");
    let mut old = plan();
    old.detection.panel = Panel::Directadmin;
    old.detection.os.id = "almalinux".into();
    old.detection.os.version_id = "9.4".into();
    let parts = Fake::new(old);
    parts.ahead_fails.set(true);
    let id = run_id(apply(&host, &parts, &request()).unwrap());
    assert_eq!(state(&host, &id), RunState::RolledBack);
    let source = fs::read_to_string(host.root.join("etc/yum.repos.d/crb.repo")).unwrap();
    assert_eq!(source, "enabled=0\n");
    assert!(!host.exists("etc/yum.repos.d/epel.repo"));
    let calls = host.calls.borrow();
    let stop = strings(&["systemctl", "stop", "cpanel.service"]);
    assert!(!calls.iter().any(|c| c.0 == stop));
}

/// rpm takes a settings file away with the package that owns it, one the server had without that
/// package too: the server came back without its default site, which nginx missed at its next start.
#[test]
fn a_settings_file_only_the_newer_package_owns_is_there_when_its_server_starts_again() {
    for ahead_fails in [true, false] {
        let host = Fixture::new();
        host.write("etc/yum.repos.d/crb.repo", "enabled=0\n");
        let site = "etc/nginx/conf.d/default.conf";
        host.write(site, "server { listen 80; }\n");
        (host.installed.borrow_mut()).insert("nginx".into(), "1.14".into());
        let mut old = plan();
        old.detection.os.id = "almalinux".into();
        old.detection.os.version_id = "8.10".into();
        let parts = Fake::new(old);
        parts.ahead_fails.set(ahead_fails);
        parts.after.set("500");
        let id = run_id(apply(&host, &parts, &request()).unwrap());
        assert_eq!(state(&host, &id), RunState::RolledBack, "{ahead_fails}");
        assert_eq!(host.installed.borrow()["nginx"], "1.14", "{ahead_fails}");
        let text = fs::read_to_string(host.root.join(site)).unwrap_or_default();
        assert_eq!(text, "server { listen 80; }\n", "{ahead_fails}");
        let calls = host.calls.borrow();
        let back = |c: &(Vec<String>, String)| c.0.iter().any(|a| a == "downgrade");
        let start = strings(&["systemctl", "restart", "nginx.service"]);
        assert!(
            calls.iter().rposition(back) < calls.iter().rposition(|c| c.0 == start),
            "{ahead_fails}"
        );
    }
}

#[test]
fn every_panel_has_its_packages_fetched_before_it_stops_and_a_failure_there_changes_nothing() {
    for panel in [
        Panel::Cpanel,
        Panel::Plesk,
        Panel::Hestia,
        Panel::Cyberpanel,
        Panel::Directadmin,
        Panel::Generic,
    ] {
        let host = Fixture::new();
        let own = "etc/apt/sources.list.d/own.sources";
        host.write(own, "Enabled: yes\n");
        let mut old = plan();
        old.detection.panel = panel;
        let parts = Fake::new(old);
        parts.ahead_fails.set(true);
        let id = run_id(apply(&host, &parts, &request()).unwrap());
        assert_eq!(state(&host, &id), RunState::RolledBack, "{panel:?}");
        let text = fs::read_to_string(host.root.join(own)).unwrap();
        assert_eq!(text, "Enabled: yes\n", "{panel:?}");
        assert!(!host.exists("etc/apt/sources.list.d/added.sources"));
        let calls = host.calls.borrow();
        let stop = strings(&["systemctl", "stop", "cpanel.service"]);
        assert!(!calls.iter().any(|c| c.0 == stop), "{panel:?}");
    }
}

#[test]
fn a_return_lists_the_old_panels_libraries_before_its_servers_start_and_names_the_server() {
    let host = Fixture::new();
    let file = "etc/ld.so.conf.d/mysql.conf";
    host.write(file, "/www/server/mysql/lib\n");
    host.write("etc/hostname", "old\n");
    let mut old = plan();
    old.retired.paths.push(Path::new("/").join(file));
    let parts = Fake::new(old);
    parts.after.set("500");
    let id = run_id(apply(&host, &parts, &request()).unwrap());
    assert_eq!(state(&host, &id), RunState::RolledBack);
    assert!(host.exists(file));
    let calls = host.calls.borrow();
    let last = |argv: &[&str]| calls.iter().rposition(|c| c.0 == argv).unwrap();
    assert!(last(&["ldconfig"]) < last(&["systemctl", "restart", "nginx.service"]));
    // The name the server had runs again without a restart.
    assert!(
        calls
            .iter()
            .any(|c| c.0 == ["hostname", "-F", "/etc/hostname"])
    );
}

#[test]
fn a_run_ends_verified_with_its_commands_in_order() {
    let host = Fixture::new();
    let parts = Fake::new(plan());
    let id = run_id(apply(&host, &parts, &request()).unwrap());
    assert_eq!(state(&host, &id), RunState::Verified);

    let download = format!("{SNAPSHOT_BASE}/{id}/packages");
    let order: [&[&str]; 29] = [
        // The system's own updates pause for the whole run, the snapshot included.
        &["systemctl", "stop", "apt-daily.timer"],
        &[
            "env",
            "-C",
            &download,
            "timeout",
            "-k",
            "10",
            super::system::DOWNLOAD_TIME,
            "apt-get",
            "-q",
            "download",
            "cpanel-perl=5.36-1",
            "bsd-mailx=8.1.2-2",
        ],
        &["systemctl", "kill", "--signal=KILL", "tailwatchd.service"],
        &["systemctl", "stop", "tailwatchd.service"],
        &["systemctl", "reset-failed", "tailwatchd.service"],
        &["systemctl", "disable", "tailwatchd.service"],
        &["systemctl", "stop", "cron.service"],
        &["systemctl", "stop", "cpanel.service"],
        &["systemctl", "stop", "exim4.service"],
        &["systemctl", "stop", "dovecot.service"],
        &["systemctl", "stop", "nginx.service"],
        &["systemctl", "stop", "php8.1-fpm.service"],
        &[
            "env",
            "DEBIAN_FRONTEND=noninteractive",
            "LC_ALL=C",
            "apt-get",
            "-y",
            "-q",
            "--allow-change-held-packages",
            "--no-download",
            "-o",
            "Dir::Cache::archives=/var/cache/apt/xpanel-install",
            "remove",
            "cpanel-perl",
        ],
        &["systemctl", "enable", "xpanel-api.service"],
        &["systemctl", "daemon-reload"],
        &["systemctl", "start", "pdns.service"],
        &["systemctl", "start", "postfix.service"],
        &["systemctl", "start", "dovecot.service"],
        &["systemctl", "start", "xpanel-lifecycle.socket"],
        &["systemctl", "start", "xpanel-api.service"],
        // The web servers start after xPanel's agent wrote their base files from the settings.
        &[
            "/usr/local/bin/xwhmapi",
            "PUT",
            "/api/server/settings",
            "hostname=host.example.test",
            r#"nameservers:=["ns1.example.test","ns2.example.test"]"#,
            "adminEmail=@-",
            r#"web:={"clientMaxBodyMb":256}"#,
        ],
        // No site ever writes in another character set than the old server's.
        &[
            "/usr/sbin/mariadbd",
            "--no-defaults",
            "--character_set_server=latin1",
            "--collation_server=latin1_swedish_ci",
            "--help",
        ],
        &[
            "/usr/local/bin/xwhmapi",
            "PUT",
            "/api/server/tweak-settings",
            r#"values:={"sql.defaultCollation":"latin1_swedish_ci","sql.defaultMode":"0","sql.slowQueryLog":true}"#,
            "expectedRevision=r1",
        ],
        &["xwhmapi", "POST", "/api/server/reconcile"],
        &["systemctl", "start", "xpanel-php-fpm-bob-8.3.service"],
        &["systemctl", "start", "opendkim.service"],
        &["systemctl", "start", "nginx.service"],
        &["systemctl", "start", "cron.service"],
        &["systemctl", "start", "apt-daily.timer"],
    ];
    let at: Vec<usize> = order.iter().map(|argv| host.index(argv)).collect();
    assert!(at.windows(2).all(|w| w[0] < w[1]), "{at:?}");
    assert!(!host.root.join("usr/sbin/policy-rc.d").exists());
    assert_eq!(host.count(&["systemctl", "disable", "cron.service"]), 0);
    for verb in ["stop", "start", "restart"] {
        assert_eq!(
            host.count(&["systemctl", verb, "mariadb.service"]),
            0,
            "{verb}"
        );
    }
    assert!(host.installed.borrow().contains_key("MariaDB-server"));
    assert!(!host.exists("usr/local/cpanel"));
    assert!(host.exists(&quarantine(&id, "usr/local/cpanel/cpanel")));
    assert!(host.exists(&quarantine(&id, "var/cpanel/users/bob")));
    assert!(host.exists(&quarantine(&id, "var/spool/cron/crontabs/bob")));
    assert!(!host.exists("var/spool/cron/crontabs/bob"));
    // Root's schedule keeps its own jobs and calls the old panel no more.
    let tab = fs::read_to_string(host.root.join("var/spool/cron/crontabs/root")).unwrap();
    assert_eq!(tab, "15 2 * * * /root/backup.sh\n");
    // So do its shells, whose files read none of the old panel's.
    let shell = fs::read_to_string(host.root.join("root/.bashrc")).unwrap();
    assert_eq!(
        shell,
        "if true; then\n  : # . \"/usr/local/cpanel/shell.env\"\nfi\n. /etc/nginx/nginx.conf\n"
    );
    assert!(host.exists("home/bob/mail/a.test/info/cur/1.msg"));
    assert_eq!(host.unit("tailwatchd.service"), (false, false));
    assert_eq!(host.unit("php8.1-fpm.service"), (false, false));
    assert_eq!(parts.logged("install --with-mail --packages-fetched"), 1);
    assert_eq!(parts.logged("probe after"), 1);

    // The journal and the snapshot are root's alone.
    assert_eq!(host.mode("var/lib/xpanel-inplace"), 0o700);
    assert_eq!(host.mode("var/lib/xpanel-inplace/journal.sqlite"), 0o600);
    assert_eq!(host.mode(&snapshot(&id, "")), 0o700);
    for f in [
        "config.tar.zst",
        "units.json",
        "owners.tsv",
        "manifest.sha256",
        "packages/cpanel-perl_5.36-1_amd64.deb",
        "packages/bsd-mailx_8.1.2-2_amd64.deb",
        "folders.tsv",
        "database-users.json",
        "installed.tsv",
    ] {
        assert_eq!(host.mode(&snapshot(&id, f)), 0o600, "{f}");
    }

    // The owner list holds the adopted trees and every other file of bob's uid (G14), never the
    // engine's own folders.
    let owners = fs::read_to_string(host.root.join(snapshot(&id, "owners.tsv"))).unwrap();
    let uid = fs::metadata(&*host.root).unwrap().uid();
    assert!(owners.contains(&format!("T\t{uid}\t{uid}\t/home/bob\n")));
    for file in [
        "/var/mail/bob",
        "/var/spool/cron/crontabs/bob",
        "/backup/bob.2026-12-20.tar",
    ] {
        assert!(
            owners.contains(&format!("U\t{uid}\t{uid}\t{file}\n")),
            "{file}"
        );
    }
    let outside: Vec<&str> = owners.lines().filter(|l| l.starts_with("U\t")).collect();
    assert!(outside.iter().all(|l| !l.contains("/home/bob")
        && !l.contains("/var/lib/xpanel-inplace")
        && !l.contains("/var/backups/xpanel-inplace")));

    // The status keeps the shapes the xWHM view reads.
    let (list, _) = cli::run(&strings(&["status", "--json"]), &host, &parts).unwrap();
    let summary = &list.details["runs"][0];
    for key in [
        "id",
        "panel",
        "panelVersion",
        "createdAt",
        "updatedAt",
        "phase",
        "state",
        "checks",
        "accounts",
    ] {
        assert!(summary.get(key).is_some(), "{key}");
    }
    assert_eq!(summary["state"], "verified");
    assert_eq!(summary["checks"]["passed"], 1);
    let (one, text) = cli::run(&strings(&["status", &id]), &host, &parts).unwrap();
    for key in [
        "run", "options", "plan", "warnings", "steps", "checks", "mapping", "cleanup", "rollback",
    ] {
        assert!(one.details.get(key).is_some(), "{key}");
    }
    assert_eq!(one.details["mapping"][0]["kind"], "mailbox");
    assert_eq!(one.details["checks"][0]["pass"], "before");
    assert_eq!(one.details["steps"][0]["name"], "preflight");
    assert!(one.details["steps"][0]["startedAt"].is_string());
    assert_eq!(one.details["cleanup"]["possible"], true);
    assert_eq!(one.details["rollback"]["possible"], true);
    assert!(text.contains("quarantine /usr/local/cpanel"));
    // What a step went on without stands with the run's warnings, not in the step.
    assert_eq!(one.details["warnings"][0]["code"], "installer-warning");
    let steps = one.details["steps"].as_array().unwrap();
    let listed = |s: &serde_json::Value| s["detail"].as_str().is_some_and(|d| d.starts_with('['));
    assert!(!steps.iter().any(listed));
    let (_, warnings) = text.split_once("Warnings (they stop nothing):").unwrap();
    assert!(warnings.contains("installer-warning  Webalizer statistics could not be built"));
    assert!(warnings.contains("limit BACKUPS of bob  the account's plan has no backups"));
}

#[test]
fn a_run_that_stops_mid_cutover_goes_on_without_repeating_a_done_step() {
    let host = Fixture::new();
    host.write("etc/profile.d/own.sh", "true\n");
    let parts = Fake::new(plan());
    *parts.crash_at.borrow_mut() = Some("maildir info@a.test".into());
    let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        apply(&host, &parts, &request())
    }));
    assert!(stopped.is_err());
    let journal = Journal::open(&host).unwrap();
    let id = journal.runs().unwrap()[0].id.clone();
    let step = journal
        .step(&id, "adopt bob maildir info@a.test")
        .unwrap()
        .unwrap();
    assert_eq!(step.state, StepState::Started);
    drop(journal);
    let note = "etc/profile.d/xpanel-conversion.sh";
    assert!(host.exists(note));

    let req = ApplyRequest {
        run_id: Some(id.clone()),
        ..ApplyRequest::default()
    };
    run_id(apply(&host, &parts, &req).unwrap());
    assert_eq!(state(&host, &id), RunState::Verified);
    assert!(!host.exists(note));
    assert_eq!(parts.logged("adopt owner"), 1);
    assert_eq!(parts.logged("adopt maildir info@a.test"), 2);
    assert_eq!(parts.logged("adopt database bob_wp"), 1);
    assert_eq!(parts.logged("install --with-mail --packages-fetched"), 1);
    assert_eq!(parts.logged("probe before"), 1);
    assert_eq!(host.count(&["systemctl", "stop", "tailwatchd.service"]), 1);
    assert!(host.exists("home/bob/mail/a.test/info/cur/1.msg"));
}

#[test]
fn the_stage_lists_an_account_through_the_adoption_program_and_its_job_serves_resume_and_rollback()
{
    let host = Fixture::new();
    let parts = Program {
        fake: Fake::new(plan()),
        live: Live::new("/opt/xpanel/releases/1".into()),
    };
    parts.fake.after.set("500");
    *host.adoption_stops_at.borrow_mut() = Some("home".into());
    let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        apply(&host, &parts, &request())
    }));
    assert!(stopped.is_err());
    let journal = Journal::open(&host).unwrap();
    let id = journal.runs().unwrap()[0].id.clone();
    let listed = journal.step(&id, "adoption bob").unwrap().unwrap();
    let listed: AdoptionList = serde_json::from_str(listed.detail.as_deref().unwrap()).unwrap();
    assert_eq!(listed.changes.len(), 2);
    assert_eq!(listed.notices[0].code, "uid-changed");
    drop(journal);

    // The job lies where the run and the account name it, with the lowest free number.
    let work = format!("var/lib/xpanel-inplace/work/{id}/accounts/bob");
    assert_eq!(host.mode(&format!("{work}/job.json")), 0o600);
    assert_eq!(host.mode(&format!("{work}/read")), 0o700);
    let job: AdoptionJob =
        serde_json::from_slice(&fs::read(host.root.join(format!("{work}/job.json"))).unwrap())
            .unwrap();
    assert_eq!(
        (job.user.as_str(), job.uid, job.gid),
        ("bob", 20_000, 20_000)
    );
    assert_eq!(job.home, Path::new("/home/bob"));
    assert_eq!(job.plan, Path::new(&format!("/{work}/read/plan.json")));
    assert_eq!(job.work, Path::new(&format!("/{work}")));
    assert_eq!(
        job.snapshot,
        Path::new(&format!("{SNAPSHOT_BASE}/{id}/accounts/bob"))
    );
    assert!(host.exists(&format!("{work}/read/plan.json")));

    // Resumed, the run makes the change it stopped in again and fails its check; the rollback
    // asks the program to undo the change it undoes, by the same job.
    let req = ApplyRequest {
        run_id: Some(id.clone()),
        ..ApplyRequest::default()
    };
    run_id(apply(&host, &parts, &req).unwrap());
    assert_eq!(state(&host, &id), RunState::RolledBack);
    let program = |args: &[&str]| {
        host.calls()
            .iter()
            .filter(|c| {
                c[0].ends_with("/xpanel-agent")
                    && c[1..].iter().map(String::as_str).eq(args.iter().copied())
            })
            .count()
    };
    let job_path = format!("/{work}/job.json");
    let at = |command: &str, change: &str| {
        program(&[
            "inplace-adopt",
            command,
            "--job",
            &job_path,
            "--change",
            change,
        ])
    };
    assert_eq!(program(&["inplace-adopt", "list", "--job", &job_path]), 1);
    assert_eq!((at("run", "identity"), at("run", "home")), (1, 2));
    assert_eq!((at("undo", "identity"), at("undo", "home")), (1, 0));
    let reads = |what: &str| {
        let calls = host.calls();
        let of_it = calls
            .iter()
            .filter(|c| c[1..].starts_with(&["inplace-read".into(), what.into()]));
        of_it.count()
    };
    assert_eq!((reads("--list-programs"), reads("--panel")), (1, 1));
}

#[test]
fn a_failed_critical_check_rolls_the_server_back_by_itself() {
    let host = Fixture::new();
    let parts = Fake::new(plan());
    parts.after.set("500");
    let before = host.tree();
    let id = run_id(apply(&host, &parts, &request()).unwrap());
    assert_eq!(state(&host, &id), RunState::RolledBack);
    assert_eq!(host.tree(), before);
    let journal = Journal::open(&host).unwrap();
    let steps = journal.steps(&id).unwrap();
    assert!(
        steps
            .iter()
            .filter(|s| s.undo != Undo::None)
            .all(|s| s.state == StepState::Undone)
    );
    let verify = journal.step(&id, "verify").unwrap().unwrap();
    assert_eq!(verify.state, StepState::Failed);
    assert!(verify.error.unwrap().contains("site a.test"));
    // The package the panel's removal took with it comes back too.
    let deb = |n: &str| format!("{SNAPSHOT_BASE}/{id}/packages/{n}_amd64.deb");
    host.index(&[
        "env",
        "DEBIAN_FRONTEND=noninteractive",
        "LC_ALL=C",
        "dpkg",
        "-i",
        "--force-confold",
        "--force-confmiss",
        &deb("bsd-mailx_8.1.2-2"),
        &deb("cpanel-perl_5.36-1"),
    ]);
    for unit in [
        "tailwatchd.service",
        "cpanel.service",
        "nginx.service",
        "exim4.service",
        "cron.service",
        "php8.1-fpm.service",
        "mariadb.service",
        "apt-daily.timer",
    ] {
        assert_eq!(host.unit(unit), (true, true), "{unit}");
    }
    for unit in [
        "pdns.service",
        "postfix.service",
        "opendkim.service",
        "xpanel-api.service",
        "xpanel-php-fpm-bob-8.3.service",
        "nftables.service",
    ] {
        assert_eq!(host.unit(unit), (false, false), "{unit}");
    }
    assert!(
        host.index(&["systemctl", "restart", "cpanel.service"])
            < host.index(&["systemctl", "restart", "tailwatchd.service"])
    );
    // The database server ran through it all and is never restarted.
    assert_eq!(host.count(&["systemctl", "restart", "mariadb.service"]), 0);
    assert_eq!(parts.logged("unadopt bob wp-config path"), 1);
    // The account leaves xPanel's state before any change of its adoption is put back.
    let log = parts.log.borrow().clone();
    let at = |what: &str| log.iter().position(|l| l == what).unwrap();
    assert_eq!(parts.logged("unstate bob"), 1);
    assert!(at("unstate bob") < at("withdraw"));
    assert!(at("withdraw") < at("unadopt bob wp-config path"));
    assert_eq!(parts.logged("probe before-again"), 1);
    assert_eq!(
        host.installed
            .borrow()
            .get("cpanel-perl")
            .map(String::as_str),
        Some("5.36-1")
    );
    assert_eq!(host.count(&["apt-mark", "hold", "cpanel-perl"]), 1);
    // The install's own package goes with its settings files before the old panel's comes back;
    // the database server's stays.
    let purge = host.index(&[
        "env",
        "DEBIAN_FRONTEND=noninteractive",
        "LC_ALL=C",
        // apt would refuse it after an install that stopped half-way.
        "dpkg",
        "--force-depends",
        "--force-remove-reinstreq",
        "--purge",
        "postfix",
    ]);
    assert!(
        purge
            < host.index(&[
                "env",
                "DEBIAN_FRONTEND=noninteractive",
                "LC_ALL=C",
                "dpkg",
                "-i",
                "--force-confold",
                "--force-confmiss",
                &deb("bsd-mailx_8.1.2-2"),
                &deb("cpanel-perl_5.36-1"),
            ])
    );
    assert!(!host.installed.borrow().contains_key("postfix"));
    assert!(host.installed.borrow().contains_key("MariaDB-server"));
    // A server the install added stops before the purge takes its unit file: one its package's
    // scripts leave running would hold its ports against the old panel's.
    assert!(host.index(&["systemctl", "stop", "pdns.service"]) < purge);

    // The moved database is put back under its old name as the adoption's own put-back does it
    // (G5): its character set, each definition under its SQL mode, the grants off the new name.
    let statements = host.statements();
    let from = statements
        .iter()
        .position(|s| s.starts_with("CREATE DATABASE"))
        .unwrap();
    let m = moved_database();
    let now = super::database::Tables {
        from: Some(Vec::new()),
        to: Some(m.tables.clone()),
    };
    let mut expected = super::database::put_back(&m, &now).unwrap();
    expected.push(super::database::tables_query(&m).unwrap());
    expected.push(
        super::database::drop_moved(
            &m,
            &super::database::Tables {
                from: Some(m.tables.clone()),
                to: Some(Vec::new()),
            },
        )
        .unwrap(),
    );
    assert_eq!(statements[from..from + expected.len()], expected[..]);
    assert!(
        statements
            .iter()
            .all(|s| !s.contains("CREATE OR REPLACE DEFINER"))
    );
}

/// The move of `bob_wp` to `bob_site` as the adoption reads it.
fn moved_database() -> DatabaseMove {
    DatabaseMove {
        from: "bob_wp".into(),
        to: "bob_site".into(),
        charset: "utf8mb4".into(),
        collation: "utf8mb4_unicode_ci".into(),
        tables: vec!["wp_posts".into(), "wp_users".into()],
        definitions: vec![
            Definition {
                kind: DefinitionKind::View,
                name: "recent".into(),
                sql_mode: None,
                time_zone: None,
                text: "CREATE ALGORITHM=UNDEFINED VIEW `recent` AS select 1".into(),
            },
            Definition {
                kind: DefinitionKind::Trigger,
                name: "t1".into(),
                sql_mode: Some("STRICT_TRANS_TABLES".into()),
                time_zone: None,
                text: "CREATE DEFINER=`bob`@`localhost` TRIGGER `t1` BEFORE INSERT ON \
                       `wp_posts` FOR EACH ROW SET NEW.id = NEW.id"
                    .into(),
            },
        ],
        grants: vec!["GRANT ALL PRIVILEGES ON `bob_wp`.* TO `bob`@`localhost`".into()],
        grantees: vec![Grantee {
            user: "bob".into(),
            host: "localhost".into(),
        }],
    }
}

#[test]
fn an_alias_is_recorded_only_where_its_unit_is_not() {
    let host = Fixture::new();
    let dir = Path::new("/var/backups/xpanel-inplace/units");
    super::system::private_dir(&host, dir).unwrap();
    let names = |n: &[&str]| n.iter().map(|u| (*u).to_owned()).collect::<Vec<_>>();
    let recorded = |n: &[&str]| -> Vec<String> {
        super::snapshot::record_units(&host, dir, &names(n), &[])
            .unwrap()
            .into_iter()
            .map(|s| s.unit)
            .collect()
    };
    assert_eq!(
        recorded(&["bind9.service", "named.service", "exim4.service"]),
        ["named.service", "exim4.service"]
    );
    assert_eq!(recorded(&["bind9.service"]), ["bind9.service"]);
}

#[test]
fn the_package_list_never_reads_as_empty() {
    let host = Fixture::new();
    host.installed.borrow_mut().clear();
    let err = super::system::Packager::Apt.records(&host).unwrap_err();
    assert!(err.to_string().contains("INPLACE_PACKAGES_UNREAD"), "{err}");
    host.installed
        .borrow_mut()
        .insert("postfix".into(), "1".into());
    assert_eq!(
        super::system::Packager::Apt.records(&host).unwrap(),
        [("postfix".to_owned(), true)]
    );
}

#[test]
fn each_signing_key_rpm_imported_is_a_package_of_its_own() {
    struct Rpm;
    impl Host for Rpm {
        fn root(&self) -> &Path {
            Path::new("/")
        }
        fn run(&self, argv: &[&str], _: Option<&[u8]>) -> std::io::Result<Output> {
            assert_eq!(argv[..2], ["rpm", "-qa"]);
            Ok(Output {
                stdout: b"ii \tgpg-pubkey\t3228467c-613798eb\nii \tbash\t5.1.8-9.el9\n\
                          ii \tgpg-pubkey\t478f8947-5ff329c5\n"
                    .to_vec(),
                ..Output::default()
            })
        }
    }
    assert_eq!(
        super::system::Packager::Dnf.records(&Rpm).unwrap(),
        [
            ("bash".to_owned(), true),
            ("gpg-pubkey-3228467c-613798eb".to_owned(), true),
            ("gpg-pubkey-478f8947-5ff329c5".to_owned(), true),
        ]
    );
}

#[test]
fn a_port_xpanel_needs_that_stays_held_ends_the_cutover_before_the_install() {
    let host = Fixture::new();
    let parts = Fake::new(plan());
    host.write(
        "run/listening",
        "State Recv-Q Send-Q Local Address:Port Peer Address:Port Process\n\
         LISTEN 0 511 0.0.0.0:2087 0.0.0.0:* users:((\"node\",pid=7,fd=9))\n\
         LISTEN 0 511 127.0.0.53:53 0.0.0.0:* users:((\"systemd-resolve\",pid=8,fd=9))\n",
    );
    let before = host.tree();
    let id = run_id(apply(&host, &parts, &request()).unwrap());
    assert_eq!(state(&host, &id), RunState::RolledBack);
    let journal = Journal::open(&host).unwrap();
    let failed = journal
        .steps(&id)
        .unwrap()
        .into_iter()
        .find_map(|s| s.error)
        .unwrap();
    assert!(failed.contains("2087 by node;"), "{failed}");
    assert!(journal.step(&id, "install").unwrap().is_none());
    assert_eq!(host.tree(), before);
    assert_eq!(host.unit("nginx.service"), (true, true));
}

#[test]
fn the_sign_in_to_a_built_database_server_lies_there_only_while_a_run_is_open() {
    let host = Fixture::new();
    let parts = Fake::new(plan());
    host.write(
        "www/server/panel/class/common.py",
        "        g.version = '8.0.2'\n",
    );
    host.write("www/server/panel/data/note", "");
    rusqlite::Connection::open(host.root.join("www/server/panel/data/default.db"))
        .and_then(|db| {
            db.execute_batch(
                "CREATE TABLE config (mysql_root TEXT); INSERT INTO config VALUES ('secret');",
            )
        })
        .unwrap();
    let file = "var/lib/xpanel-inplace/database.cnf";
    cli::run(&strings(&["status"]), &host, &parts).unwrap();
    assert!(!host.exists(file));

    parts.after.set("500");
    let req = ApplyRequest {
        no_auto_rollback: true,
        ..request()
    };
    let id = run_id(apply(&host, &parts, &req).unwrap());
    cli::run(&strings(&["status"]), &host, &parts).unwrap();
    assert_eq!(host.mode(file), 0o600);
    let said = xpanel_os::db::panel_sign_in(&host.root).unwrap();
    assert_eq!(said, format!("--defaults-file=/{file}"));
    host.write("etc/xpanel/mariadb-admin.cnf", "[client]\n");
    let said = xpanel_os::db::panel_sign_in(&host.root).unwrap();
    assert_eq!(said, "--defaults-file=/etc/xpanel/mariadb-admin.cnf");
    fs::remove_file(host.root.join("etc/xpanel/mariadb-admin.cnf")).unwrap();

    cli::run(&strings(&["rollback", &id]), &host, &parts).unwrap();
    assert!(!host.exists(file));
}

#[test]
fn a_site_that_answers_late_is_asked_again_before_the_run_counts_as_failed() {
    let host = Fixture::new();
    let parts = Fake::new(plan());
    parts.slow.set(2);
    let id = run_id(apply(&host, &parts, &request()).unwrap());
    assert_eq!(state(&host, &id), RunState::Verified);
    assert_eq!(parts.logged("probe after"), 3);
    assert_eq!(parts.logged("probe before-again"), 0);
}

#[test]
fn without_auto_rollback_a_failed_run_waits_for_the_rollback_command() {
    let host = Fixture::new();
    let parts = Fake::new(plan());
    parts.after.set("500");
    host.write("etc/profile.d/own.sh", "true\n");
    let before = host.tree();
    let req = ApplyRequest {
        no_auto_rollback: true,
        ..request()
    };
    let id = run_id(apply(&host, &parts, &req).unwrap());
    assert_eq!(state(&host, &id), RunState::Running);
    // Root's next sign-in says so, and the rollback below leaves no such file.
    let note = fs::read_to_string(host.root.join("etc/profile.d/xpanel-conversion.sh")).unwrap();
    assert!(note.contains(" inplace status'"), "{note}");
    assert!(!host.exists("usr/local/cpanel"));
    assert_eq!(parts.logged("probe before-again"), 0);
    // The status names both ways on as whole commands, unless a command is at work.
    let ways = [
        format!(" inplace apply --run-id={id}\n"),
        format!(" inplace rollback {id}\n"),
    ];
    for command in [&["status"][..], &["status", &id]] {
        let (_, text) = cli::run(&strings(command), &host, &parts).unwrap();
        assert!(ways.iter().all(|w| text.contains(w)), "{text}");
        let held = super::lock::acquire(&host).unwrap();
        let (_, text) = cli::run(&strings(command), &host, &parts).unwrap();
        assert!(!ways.iter().any(|w| text.contains(w)), "{text}");
        assert!(text.contains("wait until it has ended"));
        drop(held);
    }

    let (out, _) = cli::run(&strings(&["rollback", &id, "--json"]), &host, &parts).unwrap();
    assert_eq!(out.code, "INPLACE_ROLLED_BACK");
    assert_eq!(out.details["run"]["state"], "rolled-back");
    assert_eq!(state(&host, &id), RunState::RolledBack);
    assert_eq!(host.tree(), before);
    assert!(cli::run(&strings(&["rollback", &id]), &host, &parts).is_err());
}

#[test]
fn a_real_conversion_is_open_where_one_has_passed_and_on_a_test_machine_elsewhere() {
    let host = Fixture::new();
    aapanel_records(&host);
    let other = Fake::new(plan());
    let mut of_aapanel = plan();
    of_aapanel.detection.panel = Panel::Aapanel;
    let aapanel = Fake::new(of_aapanel);
    let gate = |command: &[&str], trial: Option<&str>, parts: &Fake| {
        cli::trial_only(&strings(command), trial, &host, parts).map_err(|e| e.code().to_owned())
    };
    let shut = Err("INPLACE_TRIAL_ONLY".to_owned());
    for trial in [None, Some(""), Some("0"), Some("yes")] {
        assert_eq!(gate(&["apply", "--", "--with-mail"], trial, &other), shut);
        assert_eq!(
            gate(&["apply", "--", "--with-mail"], trial, &aapanel),
            Ok(())
        );
    }
    assert_eq!(gate(&["apply"], Some("1"), &other), Ok(()));
    let on = |panel: Panel, id: &str, version: &str| {
        let mut of = plan();
        of.detection.panel = panel;
        (of.detection.os.id, of.detection.os.version_id) = (id.into(), version.into());
        gate(&["apply"], None, &Fake::new(of))
    };
    assert_eq!(on(Panel::Hestia, "ubuntu", "24.04"), Ok(()));
    assert_eq!(on(Panel::Cyberpanel, "almalinux", "8.10"), Ok(()));
    assert_eq!(on(Panel::Cyberpanel, "almalinux", "9.8"), Ok(()));
    assert_eq!(on(Panel::Cyberpanel, "rocky", "8.10"), Ok(()));
    assert_eq!(on(Panel::Cyberpanel, "rocky", "9.8"), shut);
    assert_eq!(on(Panel::Directadmin, "almalinux", "9.9"), Ok(()));
    assert_eq!(on(Panel::Directadmin, "almalinux", "8.10"), shut);
    assert_eq!(on(Panel::Cloudpanel, "ubuntu", "24.04"), Ok(()));
    assert_eq!(on(Panel::Cloudpanel, "debian", "12"), shut);
    assert_eq!(on(Panel::Hestia, "ubuntu", "24.10"), shut);
    assert_eq!(on(Panel::Cyberpanel, "debian", "12"), shut);
    assert_eq!(on(Panel::Cpanel, "almalinux", "9.8"), shut);
    // The accounts have a way that is open today.
    let shut = cli::trial_only(&strings(&["apply"]), None, &host, &other).unwrap_err();
    assert!(shut.to_string().contains("xwhmapi import server"));
    let id = "0b9e0d3c-2f57-4c7e-9d4e-6f2f1c1b1a10";
    for open in [
        &["plan"][..],
        &["apply", "--dry-run"],
        &["status"],
        &["verify", id],
        &["rollback", id],
        &["cleanup", id],
    ] {
        assert_eq!(gate(open, None, &other), Ok(()), "{open:?}");
    }
    // The panel lies aside once a run was cut: whoever repeats the command learns of that run.
    *aapanel.crash_at.borrow_mut() = Some("install".into());
    let cut = std::panic::AssertUnwindSafe(|| apply(&host, &aapanel, &request()));
    assert!(std::panic::catch_unwind(cut).is_err());
    assert_eq!(gate(&["apply", "--run-id", id], None, &other), Ok(()));
    assert_eq!(gate(&["apply"], None, &other), Ok(()));
    let again = cli::run(&strings(&["apply"]), &host, &other).unwrap_err();
    assert_eq!(again.code(), "INPLACE_RUN_OPEN");
}

/// What a mail service that is off had kept would all go out with xPanel's; what waits in the queue
/// of one that runs goes on as before.
#[test]
fn letters_that_a_stopped_mail_service_kept_are_set_aside_and_come_back() {
    for ran in [false, true] {
        let host = Fixture::new();
        let parts = Fake::new(plan());
        host.write("var/spool/postfix/maildrop/A1", "letter of a year ago");
        host.write(
            "var/spool/postfix/deferred/B/B2",
            "letter to a full mailbox",
        );
        host.write("var/spool/postfix/defer/B/B2", "why it waits");
        host.write("var/spool/postfix/pid/master.pid", "1");
        if ran {
            let unit = Unit {
                loaded: true,
                active: true,
                enabled: true,
            };
            host.units
                .borrow_mut()
                .insert("postfix.service".into(), unit);
        }
        let before = host.tree();

        let id = run_id(apply(&host, &parts, &request()).unwrap());

        assert_eq!(state(&host, &id), RunState::Verified);
        let kept = format!("{}/{id}.mail/", &super::system::QUARANTINE_BASE[1..]);
        for file in ["maildrop/A1", "deferred/B/B2", "defer/B/B2"] {
            let file = format!("var/spool/postfix/{file}");
            assert_eq!(host.exists(&file), ran, "{file}");
            assert_eq!(host.exists(&format!("{kept}{file}")), !ran, "{file}");
        }
        assert!(host.exists("var/spool/postfix/pid/master.pid"));
        let (_, text) = cli::run(&strings(&["status", &id]), &host, &parts).unwrap();
        let send =
            format!("cp -a /{kept}var/spool/postfix/maildrop/. /var/spool/postfix/maildrop/");
        assert_eq!(text.contains(&send), !ran, "{text}");

        // Postfix made its folder again meanwhile.
        fs::create_dir_all(host.root.join("var/spool/postfix/maildrop")).unwrap();
        cli::run(&strings(&["rollback", &id]), &host, &parts).unwrap();
        assert_eq!(state(&host, &id), RunState::RolledBack);
        assert_eq!(host.tree(), before);
    }
}

/// The disk quotas the quota setup turned on and the kernel settings xPanel's files name would
/// last until the next restart; the quotas and settings the server had are its own.
#[test]
fn a_rollback_sets_back_the_quotas_settings_and_data_the_run_added_and_no_others() {
    for had in [false, true] {
        let host = Fixture::new();
        let parts = Fake::new(plan());
        parts.after.set("500");
        if had {
            host.write("aquota.user", "the server's own");
            host.write("var/lib/redis/dump.rdb", "the server's own");
        }
        let id = run_id(apply(&host, &parts, &request()).unwrap());
        assert_eq!(state(&host, &id), RunState::RolledBack);
        let off: [&[&str]; 2] = [
            &["quotaoff", "--user", "/"],
            &["mount", "-o", "remount,usrjquota=", "/"],
        ];
        for call in off {
            assert_eq!(host.count(call), usize::from(!had), "{call:?}");
        }
        assert_eq!(host.exists("aquota.user"), had);
        assert_eq!(host.exists("var/lib/redis/dump.rdb"), had);
        assert!(!host.exists("usr/bin/webalizer"), "built by the install");
        // The command's own temporary folder is no part of xPanel: its programs use it to the end.
        let aside = format!("{}/{id}.replaced", &super::system::QUARANTINE_BASE[1..]);
        assert!(host.exists(&format!("{aside}/usr/bin/webalizer")));
        assert!(!host.exists(&format!("{aside}{}", super::system::TEMP_DIR)));
        let set = ["sysctl", "-q", "-w", "fs.protected_symlinks=0"];
        assert_eq!(host.count(&set), 1);
        assert_eq!(host.count(&["sysctl", "-q", "-w", "vm.swappiness=60"]), 0);
    }
}

/// A rollback that could not finish still sets every other unit back and starts the system's own
/// updates again.
#[test]
fn a_failed_rollback_leaves_no_other_unit_down_and_no_update_paused() {
    let host = Fixture::new();
    let parts = Fake::new(plan());
    parts.after.set("500");
    let req = ApplyRequest {
        no_auto_rollback: true,
        ..request()
    };
    let id = run_id(apply(&host, &parts, &req).unwrap());
    assert_eq!(state(&host, &id), RunState::Running);
    assert_eq!(host.unit("apt-daily.timer"), (true, true));
    // Its package did not come back: systemd knows no such unit.
    host.units
        .borrow_mut()
        .get_mut("nginx.service")
        .unwrap()
        .loaded = false;
    cli::run(&strings(&["rollback", &id]), &host, &parts).unwrap();
    assert_eq!(state(&host, &id), RunState::RollbackFailed);
    let pause = ["systemctl", "stop", "apt-daily.timer"];
    assert_eq!(host.count(&pause), 2);
    for unit in [
        "php8.1-fpm.service",
        "cpanel.service",
        "tailwatchd.service",
        "apt-daily.timer",
    ] {
        assert_eq!(host.unit(unit), (true, true), "{unit}");
    }
}

/// After a power cut the first start of an old program can end with success and run nothing.
#[test]
fn a_rollback_starts_a_service_again_that_does_not_stay_and_fails_when_it_never_does() {
    for (slips, end) in [(1, RunState::RolledBack), (2, RunState::RollbackFailed)] {
        let host = Fixture::new();
        let parts = Fake::new(plan());
        parts.after.set("500");
        host.slips
            .borrow_mut()
            .insert("cpanel.service".into(), slips);
        let id = run_id(apply(&host, &parts, &request()).unwrap());
        assert_eq!(state(&host, &id), end, "{slips}");
        assert_eq!(host.unit("cpanel.service").0, slips == 1);
        // It keeps none of the others down.
        assert_eq!(host.unit("tailwatchd.service"), (true, true));
        let step = Journal::open(&host).unwrap().step(&id, "stop-units");
        let error = step.unwrap().unwrap().error.unwrap_or_default();
        assert_eq!(error.contains("cpanel.service ran before"), slips == 2);
    }
}

/// The older version of a package cannot be beside one the install brought, and what only the
/// newer one needs stays until it is gone.
#[test]
fn a_rollback_leaves_the_packages_and_the_versions_the_server_had() {
    let host = Fixture::new();
    host.installed
        .borrow_mut()
        .insert("php-common".into(), "92".into());
    let before = host.installed.borrow().clone();
    let parts = Fake::new(plan());
    parts.after.set("500");
    let id = run_id(apply(&host, &parts, &request()).unwrap());
    assert_eq!(state(&host, &id), RunState::RolledBack);
    assert_eq!(*host.installed.borrow(), before);
}

/// The server's own source replaced the version a package had: the rollback takes the one it
/// offers now, not the newer one of the source the install added. It names a package that is not
/// back at its version, and that is no failure.
#[test]
fn a_rollback_takes_the_version_the_servers_own_source_offers_now() {
    for (withdrawn, stays) in [
        (Some(Some("93")), Some("93")),
        (Some(None), Some("101")),
        (None, None),
    ] {
        let host = Fixture::new();
        (host.installed.borrow_mut()).insert("php-common".into(), "92".into());
        let mut wanted = host.installed.borrow().clone();
        if let Some(offered) = withdrawn {
            (host.withdrawn.borrow_mut()).insert("php-common".into(), offered);
        }
        let parts = Fake::new(plan());
        parts.after.set("500");
        let req = ApplyRequest {
            no_auto_rollback: true,
            ..request()
        };
        let id = run_id(apply(&host, &parts, &req).unwrap());
        let (out, text) = cli::run(&strings(&["rollback", &id]), &host, &parts).unwrap();
        assert_eq!(
            (out.code.as_str(), out.exit_code),
            ("INPLACE_ROLLED_BACK", 5)
        );
        let end = "the run was rolled back and the server is as it was";
        let named =
            "these packages are not at the version they had before the run: php-common (92 -> ";
        match stays {
            Some(version) => {
                wanted.insert("php-common".into(), version.into());
                let end = format!("{end}, except for the packages named above");
                assert_eq!(out.message, end);
                assert!(text.contains(&format!("{named}{version})\n")), "{text}");
            }
            None => {
                assert_eq!(out.message, end);
                assert!(!text.contains(named), "{text}");
            }
        }
        // What only the newest one needs stays with it.
        if stays == Some("101") {
            assert!(host.installed.borrow_mut().remove("libnewer").is_some());
        }
        assert_eq!(*host.installed.borrow(), wanted);
    }
}

/// CyberPanel's watchdogs start the old servers again, so they stop first. A rollback starts those
/// that ran; the cleanup takes the panel's lines out of `/etc/rc.local` and root's shell settings and
/// leaves the others.
#[test]
fn the_watchdogs_of_cyberpanel_stop_with_its_services_and_leave_the_boot_file() {
    let rc = "#!/bin/bash\necho 1048576 > /proc/sys/kernel/pid_max\n\
              nohup watchdog lsws > /dev/null 2>&1 &\nnohup watchdog mariadb > /dev/null 2>&1 &\n\
              /opt/own/watchdog lsws";
    let ran = [
        "/bin/bash /etc/cyberpanel/watchdog.sh lsws",
        "/bin/bash /usr/local/bin/watchdog mariadb",
    ];
    for after in ["500", "200"] {
        let host = Fixture::new();
        host.write("etc/rc.local", rc);
        let shell = "alias ll='ls -l'\n. \"/root/.acme.sh/acme.sh.env\"\nexport A=1\n";
        host.write("root/.bashrc", shell);
        host.write("etc/cyberpanel/watchdog.sh", "");
        host.write("usr/local/bin/own", "");
        let link = host.root().join("usr/local/bin/watchdog");
        std::os::unix::fs::symlink("/etc/cyberpanel/watchdog.sh", &link).unwrap();
        *host.watchdogs.borrow_mut() = vec![format!("{} --ols-lock-v1", ran[0]), ran[1].into()];
        // Its unit's stop leaves the web server counting down.
        fs::create_dir_all(host.root().join("proc/90")).unwrap();
        let web = host.root().join("proc/90/exe");
        symlink("/usr/local/lsws/bin/openlitespeed", web).unwrap();
        let mut p = plan();
        p.detection.panel = Panel::Cyberpanel;
        p.retired.paths.push("/etc/cyberpanel".into());
        let parts = Fake::new(p);
        parts.after.set(after);
        let id = run_id(apply(&host, &parts, &request()).unwrap());
        let stopped = host.calls().iter().position(|c| c[0] == "pkill");
        let service = host.index(&["systemctl", "stop", "tailwatchd.service"]);
        assert!(stopped.unwrap() < service);
        assert!(service < host.index(&["kill", "-TERM", "90"]) && !host.exists("proc/90"));
        assert_eq!(
            fs::read_to_string(host.root().join("etc/rc.local")).unwrap(),
            rc
        );
        if after == "500" {
            assert_eq!(state(&host, &id), RunState::RolledBack);
            assert_eq!(*host.watchdogs.borrow(), ran);
            assert!(fs::symlink_metadata(&link).is_ok());
            continue;
        }
        assert_eq!(state(&host, &id), RunState::Verified);
        assert!(host.watchdogs.borrow().is_empty());
        cli::run(&strings(&["cleanup", &id]), &host, &parts).unwrap();
        assert_eq!(
            fs::read_to_string(host.root().join("etc/rc.local")).unwrap(),
            "#!/bin/bash\necho 1048576 > /proc/sys/kernel/pid_max\n/opt/own/watchdog lsws"
        );
        assert_eq!(
            fs::read_to_string(host.root().join("root/.bashrc")).unwrap(),
            "alias ll='ls -l'\nexport A=1\n"
        );
        assert!(fs::symlink_metadata(&link).is_err());
        assert!(host.exists("usr/local/bin/own"));
    }
}

/// CyberPanel makes `/etc/rc.local` where a server has none; one it made alone goes with it.
#[test]
fn a_boot_file_that_holds_the_old_panels_lines_only_goes_with_it() {
    let own = "#!/bin/bash\necho 1000000 > /proc/sys/kernel/pid_max\n    \
               echo 1 > /sys/kernel/mm/ksm/run\n";
    let watchdogs =
        "nohup watchdog lsws > /dev/null 2>&1 &\nnohup watchdog mariadb > /dev/null 2>&1 &\n";
    for (rc, left) in [
        (format!("{own}{watchdogs}"), None),
        // Installed without its watchdogs.
        (own.to_owned(), None),
        (
            format!("{own}{watchdogs}# mine\n"),
            Some(format!("{own}# mine\n")),
        ),
        ("#!/bin/bash\n".into(), Some("#!/bin/bash\n".into())),
    ] {
        let host = Fixture::new();
        host.write("etc/rc.local", &rc);
        // Another program's, of the same name.
        host.write("usr/local/bin/watchdog", "");
        let mut p = plan();
        p.detection.panel = Panel::Cyberpanel;
        let parts = Fake::new(p);
        let id = run_id(apply(&host, &parts, &request()).unwrap());
        cli::run(&strings(&["cleanup", &id]), &host, &parts).unwrap();
        assert_eq!(state(&host, &id), RunState::Cleaned);
        let now = fs::read_to_string(host.root().join("etc/rc.local")).ok();
        assert_eq!(now, left, "{rc}");
        assert!(host.exists("usr/local/bin/watchdog"));
    }
}

/// Installing a server takes away one it conflicts with. Where the snapshot does not hold that
/// package, the rollback names it.
#[test]
fn a_rollback_names_each_package_it_could_not_bring_back() {
    let host = Fixture::new();
    let installed = |name: &str| host.installed.borrow_mut().insert(name.into(), "1".into());
    installed("old-module");
    (host.withdrawn.borrow_mut()).insert("old-module".into(), None);
    let parts = Fake::new(plan());
    parts.after.set("500");
    let req = ApplyRequest {
        no_auto_rollback: true,
        ..request()
    };
    let id = run_id(apply(&host, &parts, &req).unwrap());
    host.installed.borrow_mut().remove("old-module");
    cli::run(&strings(&["rollback", &id]), &host, &parts).unwrap();
    assert_eq!(state(&host, &id), RunState::RollbackFailed);
    let steps = Journal::open(&host).unwrap().steps(&id).unwrap();
    let errors: Vec<String> = steps.into_iter().filter_map(|s| s.error).collect();
    let named = "INPLACE_PACKAGES_LOST: not installed again: old-module";
    assert!(errors.iter().any(|e| e.ends_with(named)), "{errors:?}");
}

/// The system's own update removes old kernels once the conversion is over. One a source still
/// offers comes back; another the server does not run is no reason to call the rollback failed.
#[test]
fn a_rollback_brings_back_the_kernels_a_source_still_offers() {
    let host = Fixture::new();
    host.write("proc/sys/kernel/osrelease", "6.8.0-155-generic\n");
    let (offered, withdrawn) = (
        "linux-image-6.8.0-147-generic",
        "linux-image-6.8.0-140-generic",
    );
    for name in [offered, withdrawn] {
        host.installed.borrow_mut().insert(name.into(), "1".into());
    }
    host.withdrawn.borrow_mut().insert(withdrawn.into(), None);
    let mut before = host.installed.borrow().clone();
    let parts = Fake::new(plan());
    let req = ApplyRequest {
        no_auto_rollback: true,
        ..request()
    };
    parts.after.set("500");
    let id = run_id(apply(&host, &parts, &req).unwrap());
    for name in [offered, withdrawn] {
        host.installed.borrow_mut().remove(name).unwrap();
    }
    cli::run(&strings(&["rollback", &id]), &host, &parts).unwrap();
    assert_eq!(state(&host, &id), RunState::RolledBack);
    before.remove(withdrawn);
    assert_eq!(*host.installed.borrow(), before);
}

/// A rollback begins after the servers start, after the accounts are in xPanel's state or after
/// the verification passed: each puts the server back as it was, and what was made meanwhile where
/// an original goes back is set aside and named.
#[test]
fn a_rollback_puts_the_server_back_from_each_state_after_the_cutover() {
    for from in ["start-units", "certificate", "site-certificates"] {
        let host = Fixture::new();
        // Ubuntu's own folder, where the agent puts the FTP server's certificate.
        host.write("etc/ssl/private/ssl-cert-snakeoil.key", "the system's\n");
        // Another name of the old panel's unit, which goes when that is disabled.
        let alias = "/etc/systemd/system/whm.service";
        symlink(
            "/etc/systemd/system/cpanel.service",
            host.root.join(&alias[1..]),
        )
        .unwrap();
        let mut old = plan();
        old.retired.paths.push(alias.into());
        let parts = Fake::new(old);
        parts.state_fails.set(from == "start-units");
        parts
            .after
            .set(if from == "certificate" { "500" } else { "200" });
        let before = host.tree();
        let req = ApplyRequest {
            no_auto_rollback: true,
            ..request()
        };
        let id = run_id(apply(&host, &parts, &req).unwrap());
        let journal = Journal::open(&host).unwrap();
        let last_done = journal
            .steps(&id)
            .unwrap()
            .into_iter()
            .rfind(|s| s.state == StepState::Done)
            .unwrap();
        assert!(
            last_done.name.starts_with(from),
            "{from}: {}",
            last_done.name
        );
        drop(journal);
        // Dovecot makes its folder again where the old Maildir lay.
        let remade = "var/vmail/a.test/info/Maildir";
        host.write(&format!("{remade}/dovecot.index.log"), "new\n");
        host.write("etc/ssl/private/pure-ftpd.pem", "pair\n");
        // A unit that runs on, enabled, though its file went.
        let orphan = "xpanel-phpmyadmin-fpm.service";
        host.units.borrow_mut().insert(
            orphan.to_owned(),
            Unit {
                loaded: false,
                active: true,
                enabled: false,
            },
        );
        let wants = host.root.join("etc/systemd/system/multi-user.target.wants");
        fs::create_dir_all(&wants).unwrap();
        symlink(format!("/etc/systemd/system/{orphan}"), wants.join(orphan)).unwrap();

        let (out, text) = cli::run(&strings(&["rollback", &id]), &host, &parts).unwrap();

        assert_eq!(out.code, "INPLACE_ROLLED_BACK", "{from}: {text}");
        assert_eq!(host.tree(), before, "{from}");
        assert!(!host.unit(orphan).0, "{from}");
        assert_eq!(host.unit(APP_RESTART), (false, false), "{from}");
        assert_eq!(host.unit(ROLLBACK_TERMINAL), (true, true), "{from}");
        let aside = out.details["setAside"].as_array().unwrap();
        assert!(aside.contains(&format!("/{remade}").into()), "{aside:?}");
        assert!(text.contains(&format!("  /{remade}\n")), "{text}");
        assert!(host.exists(&quarantine(
            &format!("{id}.replaced"),
            &format!("{remade}/dovecot.index.log")
        )));
    }
}

#[test]
fn cleanup_after_verify_removes_the_old_panel_and_keeps_every_adopted_path() {
    let host = Fixture::new();
    let parts = Fake::new(plan());
    let req = ApplyRequest {
        cleanup_after_verify: true,
        ..request()
    };
    let id = run_id(apply(&host, &parts, &req).unwrap());
    assert_eq!(state(&host, &id), RunState::Cleaned);
    assert!(!host.exists(&quarantine(&id, "")));
    assert!(!host.exists(&snapshot(&id, "packages")));
    assert!(host.exists(&snapshot(&id, "config.tar.zst")));
    assert!(!host.exists("etc/apt/sources.list.d/cpanel.list"));
    assert!(!host.exists("etc/systemd/system/cpanel.service"));
    // The mail store the adoption emptied goes; the one that still holds mail stays (G1).
    assert!(!host.exists("var/vmail"));
    for kept in [
        "home/bob/public_html/index.html",
        "home/bob/mail/a.test/info/cur/1.msg",
        "var/lib/mysql/bob_wp/t.ibd",
        "var/mailleft/b.test/sales/Maildir/new/2.msg",
        "backup/bob.2026-12-20.tar",
        "etc/apt/sources.list.d/mariadb.list",
        "opt/xpanel/current",
        "etc/systemd/system/xpanel-api.service",
    ] {
        assert!(host.exists(kept), "{kept}");
    }
    // Panel databases go; a webmail one only with its rows carried.
    let statements = host.statements();
    for db in ["cphulkd", "roundcube"] {
        let drop = format!("DROP DATABASE IF EXISTS `{db}`;\n");
        assert!(statements.contains(&drop), "{db}");
    }
    assert!(!statements.iter().any(|s| s.contains("`horde`")));
    assert_eq!(parts.logged("probe final"), 1);
    let (out, _) = cli::run(&strings(&["status", &id, "--json"]), &host, &parts).unwrap();
    assert_eq!(out.details["rollback"]["possible"], false);
    assert_eq!(out.details["run"]["state"], "cleaned");
    assert!(cli::run(&strings(&["rollback", &id]), &host, &parts).is_err());
}

#[test]
fn a_folder_retired_after_its_logs_or_webmail_goes_only_once_they_moved() {
    let host = Fixture::new();
    host.write("etc/roundcube/config.inc.php", "<?php\n");
    host.write("var/www/vhosts/system/a.test/logs/access_log", "GET /\n");
    host.write(
        "var/www/vhosts/system/a.test/conf/nginx.conf",
        "server {}\n",
    );
    let mut p = plan();
    p.inventory.accounts[0].logs = vec!["/var/www/vhosts/system/a.test/logs/access_log".into()];
    p.adopted.push(PlanItem {
        what: "webmail of the old panel, kept until its data is carried".into(),
        path: Some("/etc/roundcube".into()),
        bytes: None,
    });
    p.retired.deferred = vec![
        Deferred {
            path: "/etc/roundcube".into(),
            after: "webmail".into(),
        },
        Deferred {
            path: "/var/www/vhosts/system".into(),
            after: "log".into(),
        },
    ];
    let parts = Fake::new(p);
    let id = run_id(apply(&host, &parts, &request()).unwrap());
    let (dry, _) = cli::run(
        &strings(&["cleanup", &id, "--dry-run", "--json"]),
        &host,
        &parts,
    )
    .unwrap();
    let listed = |key: &str| -> Vec<String> {
        dry.details[key]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["kind"] == "deferred")
            .map(|r| {
                format!(
                    "{} {}",
                    r["path"].as_str().unwrap(),
                    r["reason"].as_str().unwrap_or("")
                )
            })
            .collect()
    };
    assert_eq!(listed("removals"), ["/etc/roundcube ".to_owned()]);
    assert_eq!(
        listed("kept"),
        ["/var/www/vhosts/system it still holds sites' logs".to_owned()]
    );

    fs::remove_file(
        host.root
            .join("var/www/vhosts/system/a.test/logs/access_log"),
    )
    .unwrap();
    cli::run(&strings(&["cleanup", &id]), &host, &parts).unwrap();
    assert_eq!(state(&host, &id), RunState::Cleaned);
    assert!(!host.exists("etc/roundcube"));
    assert!(!host.exists("var/www/vhosts/system"));
}

/// A unit file is one file below both `/lib` and `/usr/lib`; a user goes without its home, which
/// is an account's folder, and stays while dpkg's file settings name it.
#[test]
fn cleanup_removes_a_packaged_unit_and_the_old_panels_users() {
    let host = Fixture::new();
    host.write("usr/lib/systemd/system/cpanel.service", "[Service]\n");
    let link = "etc/systemd/system/local-fs.target.requires/cpanel.service";
    host.write(link, "");
    let mut passwd = fs::read_to_string(host.root.join("etc/passwd")).unwrap();
    passwd.push_str("bob_docs:x:1001:1001::/home/bob/public_html:/usr/sbin/nologin\n");
    passwd.push_str("mailnull:x:47:47::/var/spool/mqueue:/usr/sbin/nologin\n");
    passwd.push_str("_imunify:x:975:975::/home/_imunify:/bin/false\n");
    host.write("etc/passwd", &passwd);
    let mut p = plan();
    p.retired.system_users = strings(&["bob_docs", "gone", "mailnull", "_imunify"]);
    let parts = Fake::new(p);
    let id = run_id(apply(&host, &parts, &request()).unwrap());
    let (out, _) = cli::run(&strings(&["cleanup", &id, "--dry-run"]), &host, &parts).unwrap();
    let users = |key: &str| -> Vec<String> {
        out.details[key]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|r| r["user"].as_str().map(String::from))
            .collect()
    };
    assert_eq!(users("removals"), ["bob_docs", "_imunify"]);
    assert_eq!(users("kept"), ["mailnull"]);
    cli::run(&strings(&["cleanup", &id]), &host, &parts).unwrap();
    assert_eq!(state(&host, &id), RunState::Cleaned);
    assert!(!host.exists("usr/lib/systemd/system/cpanel.service"));
    assert!(!host.exists(link));
    let removed: Vec<_> = host
        .calls()
        .into_iter()
        .filter(|c| c[0] == "userdel")
        .collect();
    assert_eq!(removed, [["userdel", "bob_docs"], ["userdel", "_imunify"]]);
}

/// Plesk's mail store is adopted as a whole, and a mailbox whose mail moved leaves its folder in
/// it. A mailbox's filter script is the customer's: the store with one goes only once the last
/// verification shows every filter of that mailbox carried.
#[test]
fn cleanup_removes_an_adopted_mail_store_only_without_mail_and_filters() {
    use MappingState::{Converted, NotCarried};
    for (filter, rows, stays) in [
        (false, vec![], false),
        (true, vec![], true),
        (true, vec![("info@a.test Work", Converted)], false),
        (true, vec![("other@a.test Work", Converted)], true),
        (
            true,
            vec![
                ("info@a.test Work", Converted),
                ("info@a.test Odd", NotCarried),
            ],
            true,
        ),
    ] {
        let host = Fixture::new();
        let mapping: Vec<Mapping> = rows
            .into_iter()
            .map(|(subject, state)| Mapping {
                account: "bob".into(),
                kind: "mail-filter".into(),
                subject: subject.into(),
                source: None,
                xpanel: None,
                state,
                note: None,
            })
            .collect();
        let mut p = plan();
        let mut store = p.adopted[0].clone();
        store.path = Some("/var/vmail".into());
        p.adopted.push(store);
        let parts = Fake::new(p);
        let id = run_id(apply(&host, &parts, &request()).unwrap());
        // The mail has moved; its empty folders and the script are left.
        fs::create_dir_all(host.root.join("var/vmail/a.test/info/Maildir/cur")).unwrap();
        if filter {
            host.write("var/vmail/a.test/info/sieve/rules.sieve", "keep;\n");
        }
        let held = cleanup::holds_mail(&host, Path::new("/var/vmail"), &mapping).unwrap();
        assert_eq!(held, stays);
        cli::run(&strings(&["cleanup", &id]), &host, &parts).unwrap();
        assert_eq!(state(&host, &id), RunState::Cleaned);
        // The fake's own verification names no filter.
        assert_eq!(host.exists("var/vmail"), filter);
    }
}

/// cPanel sets `chattr +a` on its logs, and root cannot remove such a file either.
#[test]
fn cleanup_removes_what_the_old_panel_protected() {
    let host = Fixture::new();
    let parts = Fake::new(plan());
    let id = run_id(apply(&host, &parts, &request()).unwrap());
    let folder = host.root.join(quarantine(&id, "usr/local/cpanel"));
    let run_folder = host.root.join(format!("{}/{id}", &QUARANTINE_BASE[1..]));
    let file = run_folder.join("protected.log");
    assert!(folder.exists());
    fs::write(&file, "line\n").unwrap();
    fs::set_permissions(&run_folder, Permissions::from_mode(0o555)).unwrap();
    cli::run(&strings(&["cleanup", &id]), &host, &parts).unwrap();
    assert_eq!(state(&host, &id), RunState::Cleaned);
    assert!(!run_folder.exists());
}

/// The log of a conversion says how the panel gets its certificate and where to sign in, as an
/// installation does, and a check says its result last.
#[test]
fn a_conversion_ends_with_the_installers_words_and_a_check_with_its_result() {
    let name = "--management-hostname=panel.example.com";
    let all = [
        name,
        "--management-address=192.0.2.5",
        "--accept-acme-terms",
    ];
    for panel in Panel::ALL {
        let convert = |options: &[&str], issued: bool| {
            let host = Fixture::new();
            aapanel_records(&host);
            let mut plan = plan();
            plan.detection.panel = panel;
            let parts = Fake::new(plan);
            if issued {
                let status = host.root.join(&crate::tls::PATH_STATUS[1..]);
                fs::create_dir_all(status.parent().unwrap()).unwrap();
                fs::write(status, "{}").unwrap();
            }
            let argv = [&["apply", "--"], options].concat();
            let (said, text) = cli::run(&strings(&argv), &host, &parts).unwrap();
            assert_eq!(said.code, "INPLACE_VERIFIED", "{panel:?}");
            (host, parts, text)
        };
        let (host, parts, text) = convert(&["--dns-address=192.0.2.5", name], false);
        let end = format!("\n\nclosing words: later --dns-address=192.0.2.5 {name}\n");
        assert!(text.ends_with(&end), "{panel:?}: {text}");
        for (issued, state) in [(true, "issued"), (false, "refused")] {
            let (_, _, text) = convert(&all, issued);
            let end = format!("\n\nclosing words: {state} {}\n", all.join(" "));
            assert!(text.ends_with(&end), "{panel:?}: {text}");
        }

        let id = Journal::open(&host).unwrap().runs().unwrap()[0].id.clone();
        let verify = || cli::run(&strings(&["verify", &id]), &host, &parts).unwrap();
        let (said, text) = verify();
        assert_eq!(said.message, "every critical check passed");
        assert!(
            text.ends_with("\n\nevery critical check passed\n"),
            "{text}"
        );
        parts.after.set("500");
        let (said, text) = verify();
        assert_eq!(said.message, "critical checks failed: site a.test");
        assert!(text.ends_with(&format!("\n\n{}\n", said.message)), "{text}");
        let (_, text) = cli::run(&strings(&["rollback", &id]), &host, &parts).unwrap();
        assert!(!text.contains("closing words"), "{text}");
    }
}

/// During the run a site keeps its certificate; once the run has passed AutoSSL renews it.
#[test]
fn a_renewed_certificate_fails_a_run_and_no_check_after_it() {
    let host = Fixture::new();
    let parts = Fake::new(plan());
    parts.certificate.set(Some("new"));
    let id = run_id(apply(&host, &parts, &request()).unwrap());
    assert_eq!(state(&host, &id), RunState::RolledBack);

    let host = Fixture::new();
    parts.certificate.set(Some("old"));
    let id = run_id(apply(&host, &parts, &request()).unwrap());
    assert_eq!(state(&host, &id), RunState::Verified);
    parts.certificate.set(Some("new"));
    let (said, _) = cli::run(&strings(&["verify", &id]), &host, &parts).unwrap();
    assert_eq!(said.code, "INPLACE_VERIFY_PASSED");
    let (said, _) = cli::run(&strings(&["cleanup", &id]), &host, &parts).unwrap();
    assert_eq!(said.code, "INPLACE_CLEANED");
}

#[test]
fn a_cleanup_whose_last_check_fails_says_what_and_the_next_one_closes_the_run() {
    let host = Fixture::new();
    let parts = Fake::new(plan());
    let id = run_id(apply(&host, &parts, &request()).unwrap());
    parts.last.set("500");
    let (said, text) = cli::run(&strings(&["cleanup", &id]), &host, &parts).unwrap();
    assert_eq!(said.code, "INPLACE_VERIFY_FAILED");
    let end = "the old panel is removed, but these do not pass: site a.test; put them right, then run the cleanup again to close the run";
    assert!(text.contains(end), "{text}");
    assert!(text.contains("Finish the clean-up:"), "{text}");
    assert!(!text.contains("every critical check passed"), "{text}");
    parts.last.set("200");
    let (said, text) = cli::run(&strings(&["cleanup", &id]), &host, &parts).unwrap();
    assert_eq!(said.code, "INPLACE_CLEANED");
    assert!(
        text.ends_with("the old panel is removed and the final checks passed\n"),
        "{text}"
    );
}

/// What a return set aside is named with the command that removes it, and the clean-up of a later
/// run takes it, unless letters that were never sent are in it.
#[test]
fn a_cleanup_removes_what_earlier_returns_set_aside_but_nothing_that_may_be_a_customer_s() {
    let others = [
        None,
        Some("/home/bob/public_html/new.html"),
        Some("/var/lib/xpanel/backups/bob/a.tar.gz"),
        Some("/var/spool/cron/crontabs/bob"),
        Some("/var/spool/postfix/deferred/A/A1"),
    ];
    for other in others {
        let host = Fixture::new();
        let parts = Fake::new(plan());
        parts.after.set("500");
        let first = run_id(apply(&host, &parts, &request()).unwrap());
        assert_eq!(state(&host, &first), RunState::RolledBack);
        let aside = format!("{QUARANTINE_BASE}/{first}.replaced");
        let redis = format!("{}/var/lib/redis", &aside[1..]);
        fs::remove_dir_all(host.root.join(redis)).unwrap();
        if let Some(path) = other {
            host.write(&format!("{}{path}", &aside[1..]), "a customer's");
        }
        let (_, text) = cli::run(&strings(&["status", &first]), &host, &parts).unwrap();
        let last = text.lines().last().unwrap();
        assert!(last.contains(&format!(" in '{aside}' (")), "{last}");
        let command = format!("rm -rf '{aside}' '{aside}.list'");
        assert_eq!(last.ends_with(&command), other.is_none(), "{last}");
        let names = |text: &str| other.is_some_and(|path| text.contains(&format!("{path:?}")));
        assert_eq!(names(last), other.is_some(), "{last}");
        assert_eq!(last.contains("xPanel's own: files: 1 ("), other.is_some());
        let backups = format!("backups made after the conversion are in \"{aside}/var/lib/xpanel");
        let made = other.is_some_and(|path| path.contains("/backups/"));
        assert_eq!(last.contains(&backups), made, "{last}");

        parts.after.set("200");
        host.write("var/spool/postfix/maildrop/A1", "letter of a year ago");
        let id = run_id(apply(&host, &parts, &request()).unwrap());
        assert_eq!(state(&host, &id), RunState::Verified);
        let (dry, text) =
            cli::run(&strings(&["cleanup", &id, "--dry-run"]), &host, &parts).unwrap();
        let listed = |key: &str, path: &str| {
            let list = dry.details[key].as_array().unwrap();
            list.iter().any(|r| r["path"] == path)
        };
        assert_eq!(listed("removals", &aside), other.is_none());
        assert_eq!(listed("kept", &aside), other.is_some());
        let line = text.lines().find(|l| l.contains(&aside)).unwrap();
        assert_eq!(names(line), other.is_some(), "{line}");
        let mail = format!("{QUARANTINE_BASE}/{id}.mail");
        assert!(listed("kept", &mail) && !listed("removals", &mail));

        cli::run(&strings(&["cleanup", &id]), &host, &parts).unwrap();
        assert_eq!(state(&host, &id), RunState::Cleaned);
        for path in [aside.clone(), format!("{aside}.list")] {
            assert_eq!(host.exists(&path[1..]), other.is_some(), "{path}");
        }
        let letter = format!("{}/var/spool/postfix/maildrop/A1", &mail[1..]);
        assert!(host.exists(&letter));
    }
}

/// A bind mount shows the home's own files on the home's own filesystem: removing the folder it
/// lies in would remove them.
#[test]
fn a_home_mounted_below_the_old_panel_is_unmounted_and_never_removed_with_it() {
    let host = Fixture::new();
    host.write(
        "proc/mounts",
        "/dev/md2 / ext4 rw 0 0\n/dev/md2 /home/virtfs/bob ext4 rw 0 0\n/dev/md2 /home/virtfs/bob/home/bob ext4 rw 0 0\n",
    );
    let parts = Fake::new(plan());
    let id = run_id(apply(&host, &parts, &request()).unwrap());
    let unmounted: Vec<_> = host
        .calls()
        .into_iter()
        .filter(|c| c[0] == "umount")
        .map(|c| c[1].clone())
        .collect();
    assert_eq!(unmounted, ["/home/virtfs/bob/home/bob", "/home/virtfs/bob"]);

    let below = quarantine(&id, "usr/local/cpanel/jail");
    host.write(&format!("{below}/index.html"), "bob's own");
    for (mounts, code) in [
        (
            format!("/dev/md2 / ext4 rw 0 0\n/dev/md2 /{below} ext4 rw 0 0\n"),
            "INPLACE_MOUNT_BELOW",
        ),
        (String::new(), "INPLACE_MOUNTS_UNKNOWN"),
    ] {
        host.write("proc/mounts", &mounts);
        let refused = cli::run(&strings(&["cleanup", &id]), &host, &parts).unwrap_err();
        assert_eq!(refused.code(), code);
        assert!(host.exists(&format!("{below}/index.html")));
    }
}

#[test]
fn hestias_sftp_jail_leaves_the_ssh_settings_and_a_rollback_returns_it() {
    let jailed = "PasswordAuthentication no\n\n# Hestia SFTP Chroot\nMatch User bob\n    ChrootDirectory /srv/jail/%u\n";
    let free = "PasswordAuthentication no\n\n";
    for (after, end, left) in [
        ("200", RunState::Verified, free),
        ("500", RunState::RolledBack, jailed),
    ] {
        let host = Fixture::new();
        host.write("etc/ssh/sshd_config", jailed);
        let mut p = plan();
        p.detection.panel = Panel::Hestia;
        let parts = Fake::new(p);
        parts.after.set(after);
        let id = run_id(apply(&host, &parts, &request()).unwrap());
        assert_eq!(state(&host, &id), end);
        let text = fs::read_to_string(host.root.join("etc/ssh/sshd_config")).unwrap();
        assert_eq!(text, left);
        let reload = ["systemctl", "try-reload-or-restart", "ssh.service"];
        assert_eq!(host.count(&reload), 1);
    }
}

#[test]
fn a_user_without_an_account_loses_only_the_panels_tasks_and_a_rollback_returns_them() {
    let tab = "var/spool/cron/crontabs/admin";
    let own = "5 * * * * php /home/admin/report.php\n";
    let all = format!("*/2 * * * * sudo /usr/local/cpanel/bin/queue\n{own}");
    for (after, end, left) in [
        ("200", RunState::Verified, own),
        ("500", RunState::RolledBack, all.as_str()),
    ] {
        let host = Fixture::new();
        host.write(tab, &all);
        let mut p = plan();
        p.notices.push(Notice {
            code: super::panels::WITHOUT_DOMAIN.into(),
            message: "admin has no domain".into(),
            subject: Some("admin".into()),
        });
        let parts = Fake::new(p);
        parts.after.set(after);
        let id = run_id(apply(&host, &parts, &request()).unwrap());
        assert_eq!(state(&host, &id), end);
        assert_eq!(fs::read_to_string(host.root.join(tab)).unwrap(), left);
    }
}

#[test]
fn what_keeps_xpanels_packages_out_leaves_and_a_rollback_returns_it() {
    let settings = "[main]\nexclude=dovecot* php*\nbest=True\n";
    let login =
        "auth required pam_env.so\nauth\trequired\tpam_hulk.so\nauth sufficient pam_unix.so\n";
    let source = "etc/apt/sources.list.d/cpanel.list";
    for (panel, after, end) in [
        (Panel::Cpanel, "200", RunState::Verified),
        (Panel::Cpanel, "500", RunState::RolledBack),
        (Panel::Aapanel, "200", RunState::Verified),
    ] {
        let host = Fixture::new();
        host.write("etc/dnf/dnf.conf", settings);
        host.write("etc/pam.d/system-auth", login);
        if panel == Panel::Aapanel {
            aapanel_records(&host);
        }
        let mut p = plan();
        p.detection.panel = panel;
        let parts = Fake::new(p);
        parts.after.set(after);
        let id = run_id(apply(&host, &parts, &request()).unwrap());
        assert_eq!(state(&host, &id), end);
        let back = end == RunState::RolledBack;
        assert_eq!(host.exists(source), back);
        let text = fs::read_to_string(host.root.join("etc/dnf/dnf.conf")).unwrap();
        assert_eq!(text == settings, back, "{text}");
        let text = fs::read_to_string(host.root.join("etc/pam.d/system-auth")).unwrap();
        let without = "auth required pam_env.so\nauth sufficient pam_unix.so\n";
        assert_eq!(text, if back { login } else { without });
    }
}

/// cPanel's blocks set `PATH` from its own perl, and without it no shell finds a program.
#[test]
fn cpanels_blocks_leave_the_files_every_shell_reads_and_a_rollback_returns_them() {
    let own = "pathmunge /usr/sbin\n";
    let settings = format!(
        "{own}#cPanel Added User Commands -- BEGIN\nPATH=$(/usr/local/cpanel/3rdparty/bin/perl -e 1)\n\
         #cPanel Added User Commands -- END\nunset i\n\n#cPanel Added local::lib -- BEGIN\n\
         eval $(perl)\n#cPanel Added local::lib -- END\n"
    );
    let cut = format!("{own}#cPanel Added User Commands -- BEGIN\nPATH=/x\n");
    let job = "* * * * * root /etc/nginx/utilities/https_vhosts.sh\n";
    for (after, end) in [("200", RunState::Verified), ("500", RunState::RolledBack)] {
        let host = Fixture::new();
        host.write("etc/bashrc", &settings);
        host.write("etc/profile", &settings);
        host.write("etc/bash.bashrc", &cut);
        host.write("etc/crontab", &format!("{own}{job}"));
        let mut p = plan();
        p.retired.cron_marks.push("/etc/nginx/utilities/".into());
        let parts = Fake::new(p);
        parts.after.set(after);
        let id = run_id(apply(&host, &parts, &request()).unwrap());
        assert_eq!(state(&host, &id), end);
        let back = end == RunState::RolledBack;
        let read = |file: &str| fs::read_to_string(host.root.join(file)).unwrap();
        for file in ["etc/bashrc", "etc/profile"] {
            let without = format!("{own}unset i\n\n");
            assert_eq!(read(file), if back { settings.clone() } else { without });
        }
        // One without its end may hold the administrator's own lines.
        assert_eq!(read("etc/bash.bashrc"), cut);
        let tasks = format!("{own}{job}");
        assert_eq!(read("etc/crontab"), if back { &*tasks } else { own });
    }
}

#[test]
fn a_package_source_the_server_keeps_stops_the_run_before_it_changes_anything() {
    for (code, source) in [
        (
            "INPLACE_PROTECTED_PATH",
            "/home/bob/public_html/cpanel.list",
        ),
        (
            "INPLACE_PROTECTED_SOURCE",
            "/etc/apt/sources.list.d/mariadb.list",
        ),
    ] {
        let host = Fixture::new();
        host.write("home/bob/public_html/cpanel.list", "deb x\n");
        let mut p = plan();
        p.retired.package_sources.push(source.into());
        let parts = Fake::new(p);
        let id = run_id(apply(&host, &parts, &request()).unwrap());
        assert_eq!(state(&host, &id), RunState::Failed);
        let (_, text) = cli::run(&strings(&["status", &id]), &host, &parts).unwrap();
        assert!(text.contains(code), "{text}");
        assert!(host.exists(source.trim_start_matches('/')));
    }
}

/// systemd starts a stopped service again through its socket, and refuses to restart a socket
/// whose service runs.
#[test]
fn a_socket_stops_before_the_services_and_comes_back_before_them() {
    let host = Fixture::new();
    let on = |name: &str| {
        (
            name.to_owned(),
            Unit {
                loaded: true,
                active: true,
                enabled: true,
            },
        )
    };
    host.units.borrow_mut().extend([on("cpanel.socket")]);
    let mut p = plan();
    p.retired.units.push("cpanel.socket".into());
    let parts = Fake::new(p);
    parts.after.set("500");
    let id = run_id(apply(&host, &parts, &request()).unwrap());
    assert_eq!(state(&host, &id), RunState::RolledBack);
    let calls = host.calls();
    let at = |verb: &str, unit: &str| {
        calls
            .iter()
            .position(|c| *c == strings(&["systemctl", verb, unit]))
    };
    let order = |verbs: [&str; 2]| {
        let (socket, service) = (
            at(verbs[0], "cpanel.socket"),
            at(verbs[1], "cpanel.service"),
        );
        assert!(
            socket.is_some() && socket < service,
            "{verbs:?} {socket:?} {service:?}"
        );
    };
    order(["stop", "stop"]);
    order(["start", "restart"]);
    assert_eq!(at("restart", "cpanel.socket"), None);
}

/// The panel's certificate comes after the accounts, from the options that ask for one; without
/// it the conversion stands and says why.
#[test]
fn a_refused_panel_certificate_is_named_and_does_not_undo_the_run() {
    for (name, asked, refused) in [
        ("panel.example.test", true, false),
        ("elsewhere.example.test", true, true),
        ("elsewhere.example.test", false, false),
    ] {
        let host = Fixture::new();
        let parts = Fake::new(plan());
        let mut req = request();
        req.installer_args
            .push(format!("--management-hostname={name}"));
        if asked {
            req.installer_args.extend(strings(&[
                "--management-address=203.0.113.7",
                "--accept-acme-terms",
            ]));
        }
        let id = run_id(apply(&host, &parts, &req).unwrap());
        assert_eq!(state(&host, &id), RunState::Verified);
        let calls = host.calls();
        let tls: Vec<_> = calls
            .iter()
            .filter(|c| c[1..].starts_with(&strings(&["tls"])))
            .collect();
        assert_eq!(tls.len(), usize::from(asked));
        // Mail takes the panel's certificate before the checks ask its ports.
        let applied = calls
            .iter()
            .filter(|c| c.ends_with(&strings(&["POST", "/api/server/reconcile"])));
        assert_eq!(applied.count(), 1 + usize::from(asked && !refused));
        // The other installer options are not for it.
        assert!(tls.iter().all(|c| c.len() == 6), "{tls:?}");
        let (_, text) = cli::run(&strings(&["status", &id]), &host, &parts).unwrap();
        assert_eq!(text.contains("ACME_FAILED"), refused, "{text}");
        // The sites' own certificates are asked for once every check has passed.
        let autossl = strings(&["--no-wait", "POST", "/api/server/ssl/autossl/run"]);
        assert_eq!(calls.iter().filter(|c| c[1..] == autossl).count(), 1);
    }
}

type PlanChange = fn(&mut Plan);

#[test]
fn cleanup_refuses_what_the_migration_keeps_and_removes_nothing() {
    let cases: [(&str, PlanChange); 2] = [
        ("INPLACE_PROTECTED_USER", |p| {
            p.retired.system_users.push("bob".into())
        }),
        ("INPLACE_PROTECTED_DATABASE", |p| {
            p.retired.databases.push("bob_wp".into())
        }),
    ];
    for (code, change) in cases {
        let host = Fixture::new();
        let mut p = plan();
        change(&mut p);
        let parts = Fake::new(p);
        let id = run_id(apply(&host, &parts, &request()).unwrap());
        assert_eq!(state(&host, &id), RunState::Verified);
        let before = host.tree();
        for args in [vec!["cleanup", &id, "--dry-run"], vec!["cleanup", &id]] {
            let refused = cli::run(&strings(&args), &host, &parts).unwrap_err();
            assert_eq!(refused.code(), code);
        }
        assert_eq!(host.tree(), before, "{code}");
        assert!(host.exists(&quarantine(&id, "usr/local/cpanel")));
        assert!(!host.statements().iter().any(|s| s.starts_with("DROP")));
        assert_eq!(state(&host, &id), RunState::Verified);
    }
}

#[test]
fn a_cleanup_dry_run_lists_its_removals_and_what_it_keeps() {
    let host = Fixture::new();
    let parts = Fake::new(plan());
    let id = run_id(apply(&host, &parts, &request()).unwrap());
    let before = host.tree();
    let (dry, text) = cli::run(
        &strings(&["cleanup", &id, "--dry-run", "--json"]),
        &host,
        &parts,
    )
    .unwrap();
    assert_eq!(dry.code, "INPLACE_CLEANUP_PLANNED");
    let names = |key: &str| -> Vec<String> {
        dry.details[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                let target = ["path", "unit", "database"]
                    .iter()
                    .find_map(|k| r[*k].as_str())
                    .unwrap();
                format!("{} {target}", r["kind"].as_str().unwrap())
            })
            .collect()
    };
    assert_eq!(
        names("removals"),
        [
            "unit cpanel.service".to_owned(),
            "database cphulkd".to_owned(),
            "database roundcube".to_owned(),
            format!("package-cache {SNAPSHOT_BASE}/{id}/packages"),
            format!("stage-files /var/lib/xpanel-inplace/work/{id}"),
            format!("quarantine {QUARANTINE_BASE}/{id}"),
            "mail-root /var/vmail".to_owned(),
        ]
    );
    assert_eq!(
        names("kept"),
        [
            "database horde",
            "mail-root /var/mailleft",
            "mail-root /var/mail",
            "backup /backup"
        ]
    );
    let reasons: Vec<&str> = dry.details["kept"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["reason"].as_str().unwrap())
        .collect();
    assert_eq!(
        reasons,
        [
            "its customers' rows are not shown carried",
            "it still holds mail or mail filters",
            "it is a folder of the system",
            "a backup archive is never removed"
        ]
    );
    assert!(text.contains("It keeps:"));
    assert_eq!(host.tree(), before);
}

#[test]
fn a_second_command_refuses_while_one_holds_the_lock() {
    let host = Fixture::new();
    let parts = Fake::new(plan());
    // What a killed command left in the temporary folder goes, and the folder goes with the lock.
    let temp = host.root().join("var/lib/xpanel-inplace-tmp");
    fs::create_dir_all(temp.join("left")).unwrap();
    let held = super::lock::acquire(&host).unwrap();
    assert_eq!(fs::read_dir(&temp).unwrap().count(), 0);
    assert_eq!(
        fs::metadata(&temp).unwrap().permissions().mode() & 0o7777,
        0o1777
    );
    let err = match apply(&host, &parts, &request()) {
        Err(e) => e,
        Ok(_) => panic!("ran beside the lock"),
    };
    assert_eq!(err.exit_code(), EXIT_LOCK_BUSY);
    assert!(parts.log.borrow().is_empty());
    drop(held);
    assert!(!temp.exists());
    assert!(super::lock::acquire(&host).is_ok());
}

#[test]
fn a_refused_plan_ends_the_run_before_anything_changes() {
    let refusal = |p: &mut Plan| {
        p.refusals.push(Notice {
            code: "home-on-another-filesystem".into(),
            message: "/home/bob and /var/www/vhosts are on different filesystems".into(),
            subject: Some("bob".into()),
        })
    };
    let database_server = |p: &mut Plan| p.retired.packages.push("MariaDB-server".into());
    for (change, said) in [
        (&refusal as &dyn Fn(&mut Plan), "home-on-another-filesystem"),
        (&database_server, "MariaDB-server is the database server's"),
    ] {
        let host = Fixture::new();
        let mut p = plan();
        change(&mut p);
        let parts = Fake::new(p);
        let before = host.tree();
        let id = run_id(apply(&host, &parts, &request()).unwrap());
        assert_eq!(state(&host, &id), RunState::Failed);
        assert_eq!(host.tree(), before);
        assert!(!host.exists(&snapshot(&id, "")));
        let step = Journal::open(&host)
            .unwrap()
            .step(&id, "preflight")
            .unwrap()
            .unwrap();
        assert!(step.error.unwrap().contains(said), "{said}");
        let (out, _) = cli::run(&strings(&["status", &id, "--json"]), &host, &parts).unwrap();
        assert_eq!(out.details["rollback"]["possible"], false);
    }
    let host = Fixture::new();
    let mut p = plan();
    refusal(&mut p);
    let (out, text) = cli::run(&strings(&["apply"]), &host, &Fake::new(p)).unwrap();
    assert_ne!(out.exit_code, 0);
    assert!(text.contains(
        "home-on-another-filesystem  /home/bob and /var/www/vhosts are on different filesystems\n"
    ));
}

#[test]
fn an_adoption_change_that_would_leak_a_hash_ends_the_run_before_the_cutover() {
    let host = Fixture::new();
    let parts = Fake::new(plan());
    parts.extra.borrow_mut().push(Adoption {
        name: "database grants".into(),
        undo: Undo::Database(DatabaseMove {
            from: "bob_old".into(),
            to: "bob_new".into(),
            tables: Vec::new(),
            definitions: Vec::new(),
            grants: vec![
                "GRANT USAGE ON *.* TO `bob`@`localhost` IDENTIFIED BY PASSWORD 'x'".into(),
            ],
            ..moved_database()
        }),
    });
    let before = host.tree();
    let id = run_id(apply(&host, &parts, &request()).unwrap());
    assert_eq!(state(&host, &id), RunState::Failed);
    assert_eq!(host.tree(), before);
    assert_eq!(parts.logged("probe before"), 0);
    let step = Journal::open(&host)
        .unwrap()
        .step(&id, "adoption bob")
        .unwrap()
        .unwrap();
    assert!(step.error.unwrap().contains("invalid change"));
}

#[test]
fn an_adoption_change_cannot_name_the_state_step_s_undo() {
    let host = Fixture::new();
    let parts = Fake::new(plan());
    parts.extra.borrow_mut().push(Adoption {
        name: "state".into(),
        undo: Undo::State {
            account: "bob".into(),
        },
    });
    let id = run_id(apply(&host, &parts, &request()).unwrap());
    assert_eq!(state(&host, &id), RunState::Failed);
    assert_eq!(parts.logged("state bob"), 0);
    // The stage read the sites' keys, and the server keeps no copy of them.
    assert!(!host.exists(&format!("var/lib/xpanel-inplace/work/{id}")));
    let step = Journal::open(&host)
        .unwrap()
        .step(&id, "adoption bob")
        .unwrap()
        .unwrap();
    assert!(step.error.unwrap().contains("invalid change"));
}

/// The sites of every panel are asked for again later from the moment the return takes them off
/// the host until its own web server answers, and no copy of a key outlasts xPanel's nginx.
#[test]
fn the_sites_say_later_on_the_way_back_until_the_web_server_stops() {
    for (panel, had_nginx) in Panel::ALL.iter().flat_map(|p| [(*p, true), (*p, false)]) {
        let case = format!("{panel:?}, nginx before: {had_nginx}");
        let host = Fixture::new();
        if !had_nginx {
            host.units.borrow_mut().remove("nginx.service");
            fs::remove_dir_all(host.root.join("etc/nginx")).unwrap();
        }
        if panel == Panel::Aapanel {
            aapanel_records(&host);
        }
        let mut old = plan();
        old.detection.panel = panel;
        let parts = Fake::new(old);
        let before = host.tree();
        let id = run_id(apply(&host, &parts, &request()).unwrap());
        assert_eq!(state(&host, &id), RunState::Verified, "{case}");
        assert_eq!(later(&host), (false, false), "{case}");
        // As the stage leaves them.
        let work = format!("var/lib/xpanel-inplace/work/{id}/accounts/bob");
        let job = serde_json::json!({
            "plan": format!("/{work}/read/plan.json"), "run": id, "panel": "cpanel",
            "account": "bob", "user": "bob", "uid": 1001, "gid": 1001, "home": "/home/bob",
            "snapshot": "/s", "work": format!("/{work}"),
        });
        host.write(&format!("{work}/job.json"), &job.to_string());
        let read = serde_json::json!({ "certificatePairs": [
            { "domain": "a.test", "fullchainPem": "CERT", "privateKeyPem": "THE KEY" },
        ] });
        host.write(&format!("{work}/read/plan.json"), &read.to_string());
        host.later.borrow_mut().clear();

        let (out, text) = cli::run(&strings(&["rollback", &id]), &host, &parts).unwrap();

        assert_eq!(out.code, "INPLACE_ROLLED_BACK", "{case}: {text}");
        assert_eq!(parts.withdrawn.get(), (true, true), "{case}");
        let nginx = host.later.borrow().clone();
        assert_eq!(nginx[0], ("reload".into(), (true, true)), "{case}");
        // The old panel's own nginx reads no key of the run; the other one stops with them.
        let end = if had_nginx {
            ("restart".into(), (true, false))
        } else {
            ("stop".into(), (true, true))
        };
        assert_eq!(nginx[1], end, "{case}: {nginx:?}");
        assert_eq!(host.tree(), before, "{case}");
        let kept = std::process::Command::new("grep")
            .args(["-rl", "THE KEY", "."])
            .current_dir(&*host.root)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&kept.stdout), "", "{case}");
    }
}

/// A run that ends before its accounts are served still says "later": its marks stay until the
/// web server stops, and go with it.
#[test]
fn a_run_that_ends_before_the_sites_come_leaves_no_mark() {
    let host = Fixture::new();
    let parts = Fake::new(plan());
    parts.state_fails.set(true);
    let before = host.tree();
    let id = run_id(apply(&host, &parts, &request()).unwrap());
    assert_eq!(state(&host, &id), RunState::RolledBack);
    let nginx = host.later.borrow().clone();
    assert_eq!(nginx.last().unwrap(), &("restart".into(), (true, false)));
    assert_eq!(host.tree(), before);
}

#[test]
fn a_run_holds_room_for_its_return_until_it_is_over() {
    let held = |host: &Fixture| {
        fs::metadata(host.path(Path::new(snapshot::RESERVE))).map(|m| m.blocks() * 512)
    };
    let host = Fixture::new();
    let parts = Fake::new(plan());
    parts.state_fails.set(true);
    let mut stays = request();
    stays.no_auto_rollback = true;
    let id = run_id(apply(&host, &parts, &stays).unwrap());
    assert_eq!(state(&host, &id), RunState::Running);
    assert!(held(&host).unwrap() >= snapshot::RESERVE_BYTES);
    cli::run(&strings(&["rollback", &id]), &host, &parts).unwrap();
    assert!(held(&host).is_err());

    let host = Fixture::new();
    let id = run_id(apply(&host, &Fake::new(plan()), &request()).unwrap());
    assert_eq!(state(&host, &id), RunState::Verified);
    assert!(held(&host).is_err());
}

#[test]
fn accounts_go_into_state_one_by_one_and_to_the_host_together() {
    let host = Fixture::new();
    let mut p = plan();
    let bob = p.inventory.accounts[0].clone();
    for n in 1..=100 {
        let mut other = bob.clone();
        other.user = format!("u{n}");
        other.databases.clear();
        p.inventory.accounts.push(other);
    }
    let parts = Fake::new(p);
    parts.serve_fails.set(true);
    let id = run_id(apply(&host, &parts, &request()).unwrap());
    // What the host does not take ends the run in its words, and nothing after it runs.
    assert_eq!(state(&host, &id), RunState::RolledBack);
    let steps = Journal::open(&host).unwrap().steps(&id).unwrap();
    let step = |name: &str| steps.iter().find(|s| s.name == name);
    let why = step("serve-accounts 1").unwrap().error.clone().unwrap();
    assert!(why.contains("bob: no PHP"), "{why}");
    assert!(step("state u99").is_some());
    assert!(step("state u100").is_none(), "it belongs to the next group");
    // The return takes each out of the state, the first one last, and applies that once.
    let log = parts.log.borrow().clone();
    let from = log.iter().position(|l| l == "unstate u99").unwrap();
    let to = log.iter().position(|l| l == "withdraw").unwrap();
    assert_eq!(to - from, 100);
    assert_eq!(log[to - 1], "unstate bob");
    assert_eq!(parts.logged("withdraw"), 1);

    // An account the state refuses never reached the host: there is nothing to apply.
    let host = Fixture::new();
    let parts = Fake::new(plan());
    parts.state_fails.set(true);
    let id = run_id(apply(&host, &parts, &request()).unwrap());
    assert_eq!(state(&host, &id), RunState::RolledBack);
    assert_eq!(parts.logged("unstate bob"), 1);
    assert_eq!(parts.logged("withdraw"), 0);
}

#[test]
fn a_pattern_names_each_entry_that_starts_with_it() {
    let host = Fixture::new();
    host.write("etc/cpanel_lang", "x");
    assert_eq!(
        expand(&host, Path::new("/etc/cpanel*")).unwrap(),
        vec![
            PathBuf::from("/etc/cpanel_lang"),
            PathBuf::from("/etc/cpanelsync.exclude")
        ]
    );
    assert!(expand(&host, Path::new("/etc/missing")).unwrap().is_empty());
    assert!(expand(&host, Path::new("/etc/a*b*")).is_err());
}

#[test]
fn the_account_goes_into_state_once_after_its_services_start_and_its_rows_join_the_report() {
    let host = Fixture::new();
    let parts = Fake::new(plan());
    // The first verification fails and waits; the resumed run puts nothing into state again.
    parts.after.set("500");
    let req = ApplyRequest {
        no_auto_rollback: true,
        ..request()
    };
    let id = run_id(apply(&host, &parts, &req).unwrap());
    assert_eq!(state(&host, &id), RunState::Running);
    let journal = Journal::open(&host).unwrap();
    let steps = journal.steps(&id).unwrap();
    let at = |name: &str| steps.iter().position(|s| s.name == name).unwrap();
    assert!(at("start-units") < at("state bob"));
    assert_eq!(
        steps[at("state bob")].undo,
        Undo::State {
            account: "bob".into()
        }
    );
    assert_eq!(steps[at("state bob")].state, StepState::Done);
    assert!(at("state bob") < at("serve-accounts 1"));
    drop(journal);
    parts.after.set("200");
    let resumed = ApplyRequest {
        run_id: Some(id.clone()),
        ..ApplyRequest::default()
    };
    run_id(apply(&host, &parts, &resumed).unwrap());
    assert_eq!(state(&host, &id), RunState::Verified);
    assert_eq!(parts.logged("state bob"), 1);
    assert_eq!(parts.logged("serve bob"), 1);

    // The import's row of the mailbox is the report's own row; its owner row joins the report.
    let rows = Journal::open(&host).unwrap().mapping(&id).unwrap();
    let of = |kind: &str, subject: &str| {
        rows.iter()
            .filter(|m| m.kind == kind && m.subject == subject)
            .collect::<Vec<_>>()
    };
    let mailbox = of("mailbox", "info@a.test");
    assert_eq!(mailbox.len(), 1, "{rows:?}");
    assert_eq!(mailbox[0].state, MappingState::Converted);
    assert_eq!(
        mailbox[0].note.as_deref(),
        Some("moved into the account's mail folder")
    );
    let owner = of("owner", "root");
    assert_eq!(owner.len(), 1, "{rows:?}");
    assert_eq!(owner[0].state, MappingState::Same);
}

#[test]
fn a_source_user_the_old_panel_allows_but_xpanel_names_otherwise_passes_the_checks() {
    // HestiaCP lets an account be `hEdge-Long_Login-0123456789-Zz`; xPanel gives it another name,
    // and the run still moves the source user's own paths.
    let host = Fixture::new();
    let mut p = plan();
    p.inventory.accounts[0].user = "hEdge-Long_Login-0123456789-Zz".into();
    let parts = Fake::new(p);
    let req = ApplyRequest {
        dry_run: true,
        ..request()
    };
    assert!(matches!(apply(&host, &parts, &req), Ok(Applied::DryRun(_))));
    for bad in ["../etc", "a/b", "-x", ""] {
        let mut p = plan();
        p.inventory.accounts[0].user = bad.into();
        let Err(err) = apply(&host, &Fake::new(p), &req) else {
            panic!("{bad:?} passed");
        };
        assert_eq!(err.code(), "INPLACE_INVALID_USER", "{bad}");
    }
}

#[test]
fn an_administrator_s_own_policy_rc_d_stays_as_it_is() {
    let host = Fixture::new();
    let own = "#!/bin/sh\n# The administrator's.\nexit 101\n";
    host.write("usr/sbin/policy-rc.d", own);
    let parts = Fake::new(plan());
    parts.after.set("500");
    let id = run_id(apply(&host, &parts, &request()).unwrap());
    assert_eq!(state(&host, &id), RunState::RolledBack);
    let left = fs::read_to_string(host.root.join("usr/sbin/policy-rc.d")).unwrap();
    assert_eq!(left, own);
}

#[test]
fn a_file_given_back_to_its_owner_keeps_its_set_user_id_bit() {
    let host = Fixture::new();
    let gid = nix::unistd::getgid().as_raw();
    // An unprivileged chown changes only the group, to one of the runner's own groups.
    let Some(other) = nix::unistd::getgroups()
        .unwrap()
        .into_iter()
        .map(|g| g.as_raw())
        .find(|g| *g != gid)
    else {
        return xpanel_core::testing::skip(
            "the runner belongs to one group only: nothing to change the group to",
        );
    };
    let uid = nix::unistd::getuid().as_raw();
    host.write("home/bob/bin/run.sh", "#!/bin/sh\n");
    let file = host.root.join("home/bob/bin/run.sh");
    std::os::unix::fs::lchown(&file, None, Some(other)).unwrap();
    // As the rollback leaves it: the mode put back, the owner not yet.
    fs::set_permissions(&file, fs::Permissions::from_mode(0o4755)).unwrap();
    let dir = Path::new("/var/backups/xpanel-inplace/run");
    host.write(
        "var/backups/xpanel-inplace/run/owners.tsv",
        &format!("U\t{uid}\t{gid}\t/home/bob/bin/run.sh\n"),
    );

    let bin = Path::new("/home/bob/bin");
    super::snapshot::restore_owners(&host, dir, &[(bin.into(), bin.into())]).unwrap();

    let meta = fs::metadata(&file).unwrap();
    assert_eq!((meta.uid(), meta.gid()), (uid, gid));
    assert_eq!(meta.mode() & 0o7777, 0o4755);
}

/// HestiaCP's homes are root's, for its SFTP jails; the folders in them are the account's.
#[test]
fn a_home_that_is_not_the_account_s_gives_nobody_a_set_user_id_file_of_the_account() {
    let host = Fixture::new();
    let gid = nix::unistd::getgid().as_raw();
    // An unprivileged chown changes only the group, to one of the runner's own groups.
    let Some(other) = nix::unistd::getgroups()
        .unwrap()
        .into_iter()
        .map(|g| g.as_raw())
        .find(|g| *g != gid)
    else {
        return xpanel_core::testing::skip(
            "the runner belongs to one group only: nothing to change the group to",
        );
    };
    let uid = nix::unistd::getuid().as_raw();
    let (dir, home) = (
        Path::new("/var/backups/xpanel-inplace/run"),
        Path::new("/home/bob"),
    );
    let of_group = |rel: &str, group: u32| {
        std::os::unix::fs::lchown(host.root.join(rel), None, Some(group)).unwrap();
    };
    host.write("home/bob/web/run.sh", "#!/bin/sh\n");
    of_group("home/bob", other);
    fs::create_dir_all(host.path(dir)).unwrap();
    let account = super::snapshot::AccountUser {
        ids: (uid, gid),
        home: home.to_path_buf(),
    };
    let trees = [home.to_path_buf()];
    super::snapshot::record_owners(&host, dir, &trees, &[account], &[home.to_path_buf()]).unwrap();

    // The run gives everything to one owner; the account puts a file of its own in its home.
    host.write("home/bob/shell", "the account's\n");
    for (rel, group) in [
        ("home/bob", gid),
        ("home/bob/shell", gid),
        ("home/bob/web/run.sh", other),
    ] {
        of_group(rel, group);
    }
    for rel in ["home/bob/shell", "home/bob/web/run.sh"] {
        fs::set_permissions(host.root.join(rel), fs::Permissions::from_mode(0o4755)).unwrap();
    }
    super::snapshot::restore_owners(&host, dir, &[(home.into(), home.into())]).unwrap();

    for (rel, group, mode) in [
        ("home/bob/web/run.sh", gid, 0o4755),
        ("home/bob/shell", other, 0o755),
    ] {
        let meta = fs::metadata(host.root.join(rel)).unwrap();
        assert_eq!((meta.gid(), meta.mode() & 0o7777), (group, mode), "{rel}");
    }
}

#[test]
fn a_log_below_a_folder_of_the_source_gets_its_owner_back_with_the_folder() {
    let host = Fixture::new();
    let gid = nix::unistd::getgid().as_raw();
    let Some(other) = nix::unistd::getgroups()
        .unwrap()
        .into_iter()
        .map(|g| g.as_raw())
        .find(|g| *g != gid)
    else {
        return xpanel_core::testing::skip(
            "the runner belongs to one group only: nothing to change the group to",
        );
    };
    let uid = nix::unistd::getuid().as_raw();
    let (dir, logs) = (
        Path::new("/var/backups/xpanel-inplace/run"),
        Path::new("/www/wwwlogs"),
    );
    host.write("www/wwwlogs/a.test-access_log", "a line\n");
    // The log is the account's, listed as a tree; the folder is only its uid's. A tree the run
    // renamed out of the folder is not there.
    host.write(
        "var/backups/xpanel-inplace/run/owners.tsv",
        &format!(
            "T\t{uid}\t{other}\t/www/wwwlogs/a.test-access_log\nT\t{uid}\t{other}\t/www/wwwlogs/gone\n\
             U\t{uid}\t{gid}\t/www/wwwlogs\n"
        ),
    );
    super::snapshot::restore_owners(&host, dir, &[(logs.into(), logs.into())]).unwrap();
    let log = fs::metadata(host.root.join("www/wwwlogs/a.test-access_log")).unwrap();
    assert_eq!(log.gid(), other);
}

/// The files and the login of an account change under its programs: its own services stop first.
/// One that still fits runs again after the conversion, and a rollback starts both.
#[test]
fn the_accounts_own_services_stop_for_the_change_and_come_back() {
    let host = Fixture::new();
    let (fits, outdated, ftp) = ("queue.service", "app.service", "pure-ftpd-mysql.service");
    let up = Unit {
        loaded: true,
        active: true,
        enabled: true,
    };
    for unit in [fits, outdated, ftp] {
        host.units.borrow_mut().insert(unit.into(), up.clone());
    }
    let mut plan = plan();
    plan.services = vec![
        AccountService {
            unit: fits.into(),
            outdated: false,
        },
        AccountService {
            unit: outdated.into(),
            outdated: true,
        },
    ];
    let parts = Fake::new(plan);
    let id = run_id(apply(&host, &parts, &request()).unwrap());
    assert_eq!(state(&host, &id), RunState::Verified);
    assert_eq!(host.count(&["systemctl", "stop", fits]), 1);
    assert_eq!(host.unit(fits), (true, true));
    assert_eq!(host.unit(outdated), (false, false));
    assert_eq!(
        host.unit(ftp),
        (false, false),
        "it keeps the port of the new one"
    );

    cli::run(&strings(&["rollback", &id]), &host, &parts).unwrap();

    assert_eq!(state(&host, &id), RunState::RolledBack);
    for unit in [fits, outdated, ftp] {
        assert_eq!(host.unit(unit), (true, true), "{unit}");
    }
}

#[test]
fn a_rollback_after_which_a_site_answers_worse_has_failed() {
    let host = Fixture::new();
    let parts = Fake::new(plan());
    parts.after.set("500");
    parts.again.set("403");
    let id = run_id(apply(&host, &parts, &request()).unwrap());
    assert_eq!(state(&host, &id), RunState::RollbackFailed);
    let steps = Journal::open(&host).unwrap().steps(&id).unwrap();
    assert!(
        steps
            .iter()
            .filter(|s| s.undo != Undo::None)
            .all(|s| s.state == StepState::Undone),
        "every step was undone: the site's answer alone fails it"
    );
    let again = || {
        cli::run(&strings(&["rollback", &id]), &host, &parts)
            .unwrap()
            .0
    };
    let said = again();
    assert_eq!(said.code, "INPLACE_ROLLBACK_FAILED");
    assert!(
        said.message.contains("before: site a.test; put"),
        "{}",
        said.message
    );
    parts.again.set("200");
    assert_eq!(again().code, "INPLACE_ROLLED_BACK");
}

#[test]
fn an_entry_made_after_the_snapshot_goes_to_its_folder_s_owner() {
    let host = Fixture::new();
    let gid = nix::unistd::getgid().as_raw();
    let Some(other) = nix::unistd::getgroups()
        .unwrap()
        .into_iter()
        .map(|g| g.as_raw())
        .find(|g| *g != gid)
    else {
        return xpanel_core::testing::skip(
            "the runner belongs to one group only: nothing to change the group to",
        );
    };
    let group = |rel: &str, group: u32| {
        std::os::unix::fs::lchown(host.root.join(rel), None, Some(group)).unwrap();
    };
    host.write("home/bob/mail/a.test/panel.conf", "the panel's\n");
    host.write("home/bob/mail/a.test/1.msg", "Subject: one\n");
    for rel in ["home/bob/mail/a.test", "home/bob/mail/a.test/1.msg"] {
        group(rel, other);
    }
    let (dir, home) = (
        Path::new("/var/backups/xpanel-inplace/run"),
        Path::new("/home/bob"),
    );
    fs::create_dir_all(host.path(dir)).unwrap();
    super::snapshot::record_owners(&host, dir, &[home.to_path_buf()], &[], &[]).unwrap();

    for rel in ["home/bob/mail/a.test", "home/bob/mail/a.test/1.msg"] {
        group(rel, gid);
    }
    host.write("home/bob/mail/a.test/new/2.msg", "Subject: two\n");
    host.write("home/bob/public_html/new.html", "new\n");
    super::snapshot::restore_owners(&host, dir, &[(home.into(), home.into())]).unwrap();

    for (rel, want) in [
        ("home/bob/mail/a.test", other),
        ("home/bob/mail/a.test/1.msg", other),
        ("home/bob/mail/a.test/panel.conf", gid),
        ("home/bob/mail/a.test/new", other),
        ("home/bob/mail/a.test/new/2.msg", other),
        ("home/bob/public_html/new.html", gid),
    ] {
        assert_eq!(
            fs::metadata(host.root.join(rel)).unwrap().gid(),
            want,
            "{rel}"
        );
    }
}

#[test]
fn a_restore_touches_only_what_differs_from_the_archive() {
    let host = Fixture::new();
    host.write("etc/app/same.conf", "same\n");
    host.write("etc/app/mode.conf", "mode\n");
    host.write("etc/app/changed.conf", "old\n");
    host.write("etc/app/became-a-folder", "file\n");
    host.write("etc/ld.so.cache", "old\n");
    symlink("same.conf", host.root.join("etc/app/link")).unwrap();
    fs::create_dir(host.root.join("etc/app/empty")).unwrap();
    let (dir, etc) = (
        Path::new("/var/backups/xpanel-inplace/run"),
        PathBuf::from("/etc"),
    );
    fs::create_dir_all(host.path(dir)).unwrap();
    let before = host.tree();
    super::snapshot::archive(&host, dir, std::slice::from_ref(&etc)).unwrap();
    let made = fs::metadata(host.root.join("etc/app/same.conf")).unwrap();

    let app = host.root.join("etc/app");
    fs::set_permissions(app.join("mode.conf"), fs::Permissions::from_mode(0o600)).unwrap();
    host.write("etc/app/changed.conf", "new\n");
    fs::remove_file(app.join("became-a-folder")).unwrap();
    host.write("etc/app/became-a-folder/inside", "new\n");
    fs::remove_file(app.join("link")).unwrap();
    symlink("changed.conf", app.join("link")).unwrap();
    fs::remove_dir(app.join("empty")).unwrap();
    host.write("etc/added/one.conf", "new\n");
    host.write("etc/ld.so.cache", "new\n");
    super::snapshot::restore(&host, dir, "run", &[etc]).unwrap();

    let mut after = host.tree();
    // The system makes it from the libraries it has.
    let cache = after.insert("etc/ld.so.cache".into(), before["etc/ld.so.cache"].clone());
    assert!(cache.unwrap().ends_with("new\n"));
    assert_eq!(after, before);
    let kept = fs::metadata(host.root.join("etc/app/same.conf")).unwrap();
    assert_eq!(
        (kept.ino(), kept.ctime_nsec()),
        (made.ino(), made.ctime_nsec())
    );
    assert_eq!(
        super::system::set_aside_paths(&host, "run"),
        [
            "/etc/app/became-a-folder",
            "/etc/app/changed.conf",
            "/etc/app/link",
            "/etc/added",
        ]
    );
    let aside = quarantine("run.replaced", "etc/app/changed.conf");
    assert_eq!(fs::read_to_string(host.root.join(aside)).unwrap(), "new\n");
}

#[test]
fn a_folder_the_run_made_in_a_home_goes_only_when_it_is_empty() {
    let host = Fixture::new();
    let mut accounts = plan().inventory.accounts;
    accounts[0].domains.push(Domain {
        name: "b.test".into(),
        kind: "addon".into(),
        parent: None,
        doc_root: Some("/home/bob/web/b.test/public_html".into()),
        wildcard: false,
        wildcard_doc_root: None,
        suspended: false,
        without_site: false,
        php: None,
        dkim_selector: None,
    });
    let dir = Path::new("/var/backups/xpanel-inplace/run");
    fs::create_dir_all(host.path(dir)).unwrap();
    // DirectAdmin's link to the main site: the agent sets the mode of the folder behind it.
    let home = host.root.join("home/bob");
    let site = home.join("domains/a.test/public_html");
    fs::create_dir_all(site.parent().unwrap()).unwrap();
    fs::rename(home.join("public_html"), &site).unwrap();
    symlink("./domains/a.test/public_html", home.join("public_html")).unwrap();
    fs::set_permissions(&site, fs::Permissions::from_mode(0o755)).unwrap();
    super::snapshot::record_folders(&host, dir, &accounts).unwrap();

    host.write("home/bob/logs/a.test.log", "a visit\n");
    for made in ["tmp", ".xpanel-probe", "web/b.test/public_html", "uploads"] {
        fs::create_dir_all(home.join(made)).unwrap();
    }
    // The account put a link where its mail folder was: what it points to keeps its mode.
    fs::set_permissions(&site, fs::Permissions::from_mode(0o750)).unwrap();
    fs::rename(home.join("mail"), home.join("mail.old")).unwrap();
    symlink("/etc", home.join("mail")).unwrap();
    let etc = host.mode("etc");
    super::snapshot::restore_folders(&host, dir).unwrap();

    for gone in ["tmp", ".xpanel-probe", "web"] {
        assert!(!home.join(gone).exists(), "{gone}");
    }
    assert!(host.exists("home/bob/logs/a.test.log"));
    assert!(host.exists("home/bob/uploads"), "the account's own stays");
    assert_eq!(host.mode("home/bob/domains/a.test/public_html"), 0o755);
    assert_eq!(host.mode("etc"), etc);
}

/// The package step makes folders below an application the old panel ran without; those that were
/// there are the customer's.
#[test]
fn the_snapshot_tells_an_applications_new_packages_from_those_that_were_there() {
    let host = Fixture::new();
    let mut accounts = plan().inventory.accounts;
    let app = |name: &str| Application {
        site: format!("{name}.test"),
        folder: format!("/home/bob/{name}").into(),
        running: true,
        unit: None,
    };
    accounts[0].applications = vec![app("py"), app("shop")];
    let dir = Path::new("/var/backups/xpanel-inplace/run");
    for there in ["py", "shop/node_modules", ".npm"] {
        fs::create_dir_all(host.root.join("home/bob").join(there)).unwrap();
    }
    fs::create_dir_all(host.path(dir)).unwrap();
    super::snapshot::record_folders(&host, dir, &accounts).unwrap();

    let lacked = |path: &str| {
        let path = Path::new("/home/bob").join(path);
        let leaf = super::snapshot::application_leaves(&accounts[0]).any(|l| l == path);
        leaf && super::snapshot::lacked(&host, dir, &path).unwrap()
    };
    assert!(lacked("py/.venv") && lacked("python-envs") && lacked(".npm/_logs"));
    assert!(!lacked("shop/node_modules") && !lacked(".npm"));
    // An account without an application gets none of these.
    accounts[0].applications.clear();
    assert_eq!(super::snapshot::application_leaves(&accounts[0]).count(), 0);
}

/// xPanel drops the hosts it does not know of an account's database user, changes its grants and
/// makes a user under its xPanel name.
#[test]
fn the_accounts_database_users_are_set_back_as_the_snapshot_recorded_them() {
    let host = Fixture::new();
    let made = |name: &str, from: &str, rights: &str| {
        let who = format!("`{name}`@`{from}`");
        (
            name.to_owned(),
            from.to_owned(),
            vec![
                format!("CREATE USER {who} IDENTIFIED BY PASSWORD '*AB'"),
                format!("GRANT USAGE ON *.* TO {who} IDENTIFIED BY PASSWORD '*AB'"),
                format!("GRANT {rights} ON `bob\\_wp`.* TO {who}"),
            ],
        )
    };
    let mut plan = plan();
    plan.inventory.accounts[0]
        .database_users
        .push(DatabaseUser {
            name: "Bob-app".into(),
            xpanel_name: Some("bob_app".into()),
            host: "localhost".into(),
            xpanel_host: None,
            plugin: "mysql_native_password".into(),
            grants: Vec::new(),
        });
    let dir = Path::new("/var/backups/xpanel-inplace/run");
    fs::create_dir_all(host.path(dir)).unwrap();
    *host.database_users.borrow_mut() = vec![
        made("Bob-app", "%", "ALL PRIVILEGES"),
        made("Bob-app", "10.0.0.5", "SELECT"),
        made("Bob-app", "localhost", "ALL PRIVILEGES"),
    ];
    let count = super::snapshot::record_database_users(&host, dir, &plan).unwrap();
    assert_eq!(count, 3);
    assert_eq!(
        host.mode("var/backups/xpanel-inplace/run/database-users.json"),
        0o600
    );
    assert!(
        host.statements()[0].contains("WHERE User IN ('Bob-app', 'bob_app')"),
        "{:?}",
        host.statements()
    );

    *host.database_users.borrow_mut() = vec![
        made("Bob-app", "10.0.0.5", "SELECT"),
        made("Bob-app", "localhost", "INSERT"),
        made("bob_app", "localhost", "ALL PRIVILEGES"),
    ];
    let read = host.statements().len() + 2;
    super::snapshot::restore_database_users(&host, dir).unwrap();
    let who = "`Bob-app`@`%`";
    let here = "`Bob-app`@`localhost`";
    assert_eq!(
        host.statements()[read..],
        [
            "DROP USER 'bob_app'@'localhost';\n".to_owned(),
            format!(
                "CREATE USER {who} IDENTIFIED BY PASSWORD '*AB';\n\
                 GRANT USAGE ON *.* TO {who} IDENTIFIED BY PASSWORD '*AB';\n\
                 GRANT ALL PRIVILEGES ON `bob\\_wp`.* TO {who};\n"
            ),
            format!(
                "ALTER USER {here} IDENTIFIED BY PASSWORD '*AB';\n\
                 REVOKE ALL PRIVILEGES, GRANT OPTION FROM 'Bob-app'@'localhost';\n\
                 GRANT USAGE ON *.* TO {here} IDENTIFIED BY PASSWORD '*AB';\n\
                 GRANT ALL PRIVILEGES ON `bob\\_wp`.* TO {here};\n"
            ),
        ]
    );
}

/// xPanel gives rights on whole databases: those on one table come from the snapshot.
#[test]
fn a_right_on_one_table_or_routine_stays_with_its_user() {
    let host = Fixture::new();
    let mut plan = plan();
    let bob = &mut plan.inventory.accounts[0];
    bob.databases = vec![Database {
        name: "bob_wp".into(),
        xpanel_name: Some("bob_site".into()),
        ..bob.databases[0].clone()
    }];
    bob.database_users = vec![DatabaseUser {
        name: "Bob-app".into(),
        xpanel_name: Some("bob_app".into()),
        host: "127.0.0.1".into(),
        xpanel_host: Some("localhost".into()),
        plugin: "mysql_native_password".into(),
        grants: Vec::new(),
    }];
    let dir = Path::new("/var/backups/xpanel-inplace/run");
    fs::create_dir_all(host.path(dir)).unwrap();
    let who = "`Bob-app`@`127.0.0.1`";
    *host.database_users.borrow_mut() = vec![(
        "Bob-app".to_owned(),
        "127.0.0.1".to_owned(),
        vec![
            format!("CREATE USER {who} IDENTIFIED BY PASSWORD '*AB'"),
            format!("GRANT USAGE ON *.* TO {who} IDENTIFIED BY PASSWORD '*AB'"),
            format!("GRANT INSERT ON `bob\\_wp`.* TO {who}"),
            format!(
                "GRANT SELECT (`a ON b`), DELETE ON `bob_wp`.`wp.posts` TO {who} WITH GRANT OPTION"
            ),
            format!("GRANT SELECT ON `bob_wp`.`gone` TO {who}"),
            format!("GRANT SELECT ON `al_wp`.`wp.posts` TO {who}"),
            format!("GRANT EXECUTE ON PROCEDURE `bob_wp`.`count_up` TO {who}"),
        ],
    )];
    super::snapshot::record_database_users(&host, dir, &plan).unwrap();
    *host.database_users.borrow_mut() =
        vec![("bob_app".to_owned(), "localhost".to_owned(), Vec::new())];
    let accounts: Vec<&Account> = plan.inventory.accounts.iter().collect();
    super::snapshot::keep_table_rights(&host, dir, &accounts).unwrap();
    assert_eq!(
        host.statements().last().unwrap(),
        "GRANT SELECT (`a ON b`), DELETE ON `bob_site`.`wp.posts` TO 'bob_app'@'localhost';\n\
         GRANT EXECUTE ON PROCEDURE `bob_site`.`count_up` TO 'bob_app'@'localhost';\n"
    );
}

/// CloudPanel's root has no login at the socket: the install makes one, and the way back drops it.
#[test]
fn the_root_a_cloudpanel_run_makes_at_the_socket_goes_with_it() {
    use super::panels::cloudpanel::open_socket;
    let host = Fixture::new();
    let root = |from: &str| {
        let made = format!("CREATE USER `root`@`{from}`");
        ("root".to_owned(), from.to_owned(), vec![made])
    };
    let mut plan = plan();
    plan.detection.panel = Panel::Cloudpanel;
    plan.detection.database = Some(DatabaseServer {
        engine: "mariadb".into(),
        package: "mariadb-server".into(),
        version: "10.11.14".into(),
        source: None,
    });
    let dir = Path::new("/var/backups/xpanel-inplace/run");
    fs::create_dir_all(host.path(dir)).unwrap();
    *host.database_users.borrow_mut() = vec![root("127.0.0.1")];
    super::snapshot::record_database_users(&host, dir, &plan).unwrap();
    assert!(host.statements()[0].contains("'root'"));

    open_socket(&host).unwrap();
    let made = host.statements().pop().unwrap();
    assert!(
        made.contains("'CREATE USER root@localhost IDENTIFIED VIA unix_socket OR '"),
        "{made}"
    );
    *host.database_users.borrow_mut() = vec![root("127.0.0.1"), root("localhost")];
    let asked = host.statements().len();
    open_socket(&host).unwrap();
    assert_eq!(host.statements().len(), asked + 1, "it is there");

    super::snapshot::restore_database_users(&host, dir).unwrap();
    assert_eq!(
        host.statements().last().unwrap(),
        "DROP USER 'root'@'localhost';\n"
    );
}

#[test]
fn a_mask_the_run_left_is_lifted_before_the_unit_is_set_back() {
    let host = Fixture::new();
    let parts = Fake::new(plan());
    parts.after.set("500");
    let req = ApplyRequest {
        no_auto_rollback: true,
        ..request()
    };
    let exim = host.unit("exim4.service");
    let id = run_id(apply(&host, &parts, &req).unwrap());
    // An install that stopped while the installer held nginx masked through the package install,
    // and a removed package whose script masked its unit.
    host.run(&["systemctl", "mask", "--runtime", "nginx.service"], None)
        .unwrap();
    host.run(&["systemctl", "mask", "exim4.service"], None)
        .unwrap();

    let (out, _) = cli::run(&strings(&["rollback", &id, "--json"]), &host, &parts).unwrap();

    assert_eq!(out.code, "INPLACE_ROLLED_BACK");
    assert!(host.masks.borrow().is_empty());
    assert_eq!(host.unit("nginx.service"), (true, true));
    assert_eq!(host.unit("exim4.service"), exim);
}
