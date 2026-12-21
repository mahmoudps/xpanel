//! The engine on a fixture server: a folder as its root, a stand-in for systemd and the package
//! tools that records every command, and stand-in parts.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use super::cli;
use super::journal::Journal;
use super::live::Live;
use super::machine::{Applied, ApplyRequest, apply};
use super::model::Pass;
use super::model::*;
use super::parts::{Adoption, AdoptionJob, AdoptionList, Parts, RunCtx};
use super::system::{QUARANTINE_BASE, SNAPSHOT_BASE, expand};
use crate::error::{EXIT_LOCK_BUSY, Result};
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
    /// Masked units: `masked` or `masked-runtime`.
    masks: RefCell<BTreeMap<String, &'static str>>,
    installed: RefCell<BTreeMap<String, String>>,
    /// The change whose first run by the adoption program stops the process.
    adoption_stops_at: RefCell<Option<String>>,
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
            masks: RefCell::new(BTreeMap::new()),
            installed: RefCell::new(BTreeMap::new()),
            adoption_stops_at: RefCell::new(None),
        };
        fs::create_dir_all(f.root.join("usr/sbin")).unwrap();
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
        ] {
            f.write(path, body);
        }
        fs::set_permissions(f.root.join("etc/shadow"), fs::Permissions::from_mode(0o640)).unwrap();
        for dir in [
            "opt",
            "usr/local/bin",
            "home/bob/mail/a.test",
            "run",
            "var/backups",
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
        f.write(
            "etc/sysctl.d/10-network-security.conf",
            "net.ipv4.tcp_syncookies=1\n",
        );
        fs::set_permissions(f.root.join("home"), fs::Permissions::from_mode(0o755)).unwrap();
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
            ["systemctl", "daemon-reload"] => ok(""),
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
                for n in names {
                    self.installed.borrow_mut().insert((*n).into(), "1".into());
                }
                ok("")
            }
            ["systemctl", verb, unit] => {
                let mut units = self.units.borrow_mut();
                let u = units.entry((*unit).to_owned()).or_insert(Unit {
                    loaded: false,
                    active: false,
                    enabled: false,
                });
                match *verb {
                    "stop" => u.active = false,
                    "start" | "restart" if u.loaded => u.active = true,
                    "enable" => {
                        u.loaded = true;
                        u.enabled = true;
                    }
                    "disable" => u.enabled = false,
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
            ["dpkg-query", "-W", "-f=${db:Status-Abbrev}\t${Package}\n"] => ok(self
                .installed
                .borrow()
                .keys()
                .map(|n| format!("ii \t{n}\n"))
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
            ["env", "-C", dir, "apt-get", "-q", "download", specs @ ..] => {
                for spec in specs {
                    let (n, v) = spec.split_once('=').unwrap();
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
                "apt-get",
                "-y",
                "-q",
                "remove" | "purge",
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
                    self.installed.borrow_mut().insert(n.into(), v.into());
                }
                ok("")
            }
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
                    format!("file {mode:o} {}", fs::read_to_string(e.path()).unwrap())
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
    monitor_units: &["tailwatchd.service"],
    units: &["cpanel.service"],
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
    unmount: None,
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
            php: None,
            dkim_selector: None,
        }],
        mailboxes: vec![Mailbox {
            address: "info@a.test".into(),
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
            path: "/var/cpanel/ssl/installed/certs/a_test.crt".into(),
            not_after: None,
        }],
        cron_jobs: Vec::new(),
        ftp_users: Vec::new(),
        password: Some(HashScheme::Sha512Crypt),
        disk_bytes: 64,
        xpanel_user: None,
        home_base: None,
        backups: Vec::new(),
        logs: Vec::new(),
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
            units: vec!["cpanel.service".into()],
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
    }
}

struct Fake {
    plan: Plan,
    log: RefCell<Vec<String>>,
    /// The site's answer after the cutover.
    after: Cell<&'static str>,
    /// The change whose first adoption stops the process.
    crash_at: RefCell<Option<String>>,
    /// More changes for bob's adoption.
    extra: RefCell<Vec<Adoption>>,
}

impl Fake {
    fn new(plan: Plan) -> Fake {
        Fake {
            plan,
            log: RefCell::new(Vec::new()),
            after: Cell::new("200"),
            crash_at: RefCell::new(None),
            extra: RefCell::new(Vec::new()),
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
    fn stage(&self, _: &dyn Host, run: &RunCtx, _: &Plan, _: &[String]) -> Result<Vec<Notice>> {
        // The adoption program refuses a run id that is not a UUID, a dry run's too.
        assert!(uuid::Uuid::parse_str(&run.id).is_ok(), "run id {}", run.id);
        self.log
            .borrow_mut()
            .push(format!("stage dry-run={}", run.dry_run));
        Ok(Vec::new())
    }
    fn probe(&self, _: &dyn Host, _: &Plan, pass: Pass) -> Result<Vec<Check>> {
        self.log
            .borrow_mut()
            .push(format!("probe {}", pass.as_str()));
        let answer = if pass == Pass::After {
            self.after.get()
        } else {
            "200"
        };
        Ok(site(pass, answer))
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
        ])
    }
    fn install(&self, host: &dyn Host, _: &RunCtx, _: &Plan, args: &[String]) -> Result<()> {
        self.log
            .borrow_mut()
            .push(format!("install {}", args.join(" ")));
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
        w("etc/xpanel/server.secret", "secret");
        w("var/lib/xpanel/state/accounts/bob.json", "{}");
        w("etc/systemd/system/xpanel-api.service", "[Service]\n");
        w(
            "etc/systemd/system/xpanel-php-fpm-bob-8.3.service",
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
        w(
            "etc/sysctl.d/99-xpanel-symlink-protection.conf",
            "fs.protected_symlinks=1\n",
        );
        w("etc/aliases.db", "postfix\n");
        w(
            "etc/apt/sources.list.d/ondrej-ubuntu-php-jammy.list",
            "deb http://ppa\n",
        );
        fs::set_permissions(root.join("home"), fs::Permissions::from_mode(0o711)).unwrap();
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
        Ok(())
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
    fn unadopt(&self, _: &dyn Host, _: &RunCtx, account: &str, change: &str) -> Result<()> {
        self.log
            .borrow_mut()
            .push(format!("unadopt {account} {change}"));
        Ok(())
    }
    fn state(&self, _: &dyn Host, _: &RunCtx, _: &Plan, account: &Account) -> Result<Vec<Mapping>> {
        self.log
            .borrow_mut()
            .push(format!("state {}", account.user));
        Ok(imported_rows())
    }
    fn unstate(&self, _: &dyn Host, _: &RunCtx, account: &str) -> Result<()> {
        self.log.borrow_mut().push(format!("unstate {account}"));
        Ok(())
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
    fn stage(&self, h: &dyn Host, run: &RunCtx, plan: &Plan, a: &[String]) -> Result<Vec<Notice>> {
        self.fake.stage(h, run, plan, a)
    }
    fn probe(&self, host: &dyn Host, plan: &Plan, pass: Pass) -> Result<Vec<Check>> {
        self.fake.probe(host, plan, pass)
    }
    fn mapping(&self, host: &dyn Host, plan: &Plan) -> Result<Vec<Mapping>> {
        self.fake.mapping(host, plan)
    }
    fn install(&self, h: &dyn Host, run: &RunCtx, plan: &Plan, a: &[String]) -> Result<()> {
        self.fake.install(h, run, plan, a)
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
    fn unadopt(&self, host: &dyn Host, run: &RunCtx, account: &str, change: &str) -> Result<()> {
        self.live.unadopt(host, run, account, change)
    }
    fn state(&self, h: &dyn Host, run: &RunCtx, plan: &Plan, a: &Account) -> Result<Vec<Mapping>> {
        self.fake.state(h, run, plan, a)
    }
    fn unstate(&self, host: &dyn Host, run: &RunCtx, account: &str) -> Result<()> {
        self.fake.unstate(host, run, account)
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
            ["systemctl", "show", ..] | ["dpkg-query", ..] | ["apt-get", "-s", ..]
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
    assert!(at("verify") < at("remove"));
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

#[test]
fn a_run_ends_verified_with_its_commands_in_order() {
    let host = Fixture::new();
    let parts = Fake::new(plan());
    let id = run_id(apply(&host, &parts, &request()).unwrap());
    assert_eq!(state(&host, &id), RunState::Verified);

    let download = format!("{SNAPSHOT_BASE}/{id}/packages");
    let order: [&[&str]; 21] = [
        &[
            "env",
            "-C",
            &download,
            "apt-get",
            "-q",
            "download",
            "cpanel-perl=5.36-1",
            "bsd-mailx=8.1.2-2",
        ],
        &["systemctl", "stop", "tailwatchd.service"],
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
            "apt-get",
            "-y",
            "-q",
            "remove",
            "cpanel-perl",
        ],
        &["systemctl", "enable", "xpanel-api.service"],
        &["systemctl", "daemon-reload"],
        &["systemctl", "start", "pdns.service"],
        &["systemctl", "start", "opendkim.service"],
        &["systemctl", "start", "postfix.service"],
        &["systemctl", "start", "dovecot.service"],
        &["systemctl", "start", "xpanel-php-fpm-bob-8.3.service"],
        &["systemctl", "start", "nginx.service"],
        &["systemctl", "start", "cron.service"],
        &["systemctl", "start", "xpanel-lifecycle.socket"],
        &["systemctl", "start", "xpanel-api.service"],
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
    assert!(host.exists("home/bob/mail/a.test/info/cur/1.msg"));
    assert_eq!(host.unit("tailwatchd.service"), (false, false));
    assert_eq!(host.unit("php8.1-fpm.service"), (false, false));
    assert_eq!(parts.logged("install --with-mail"), 1);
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
        "modes.tsv",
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
        "run", "options", "plan", "steps", "checks", "mapping", "cleanup", "rollback",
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
}

#[test]
fn a_run_that_stops_mid_cutover_goes_on_without_repeating_a_done_step() {
    let host = Fixture::new();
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

    let req = ApplyRequest {
        run_id: Some(id.clone()),
        ..ApplyRequest::default()
    };
    run_id(apply(&host, &parts, &req).unwrap());
    assert_eq!(state(&host, &id), RunState::Verified);
    assert_eq!(parts.logged("adopt owner"), 1);
    assert_eq!(parts.logged("adopt maildir info@a.test"), 2);
    assert_eq!(parts.logged("adopt database bob_wp"), 1);
    assert_eq!(parts.logged("install --with-mail"), 1);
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
    let reads = host
        .calls()
        .iter()
        .filter(|c| c.get(1).map(String::as_str) == Some("inplace-read"))
        .count();
    assert_eq!(reads, 1);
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
    assert!(at("unstate bob") < at("unadopt bob wp-config path"));
    assert_eq!(parts.logged("probe before-again"), 1);
    assert_eq!(
        host.installed
            .borrow()
            .get("cpanel-perl")
            .map(String::as_str),
        Some("5.36-1")
    );
    // The install's own package goes with its settings files before the old panel's comes back;
    // the database server's stays.
    let purge = host.index(&[
        "env",
        "DEBIAN_FRONTEND=noninteractive",
        "apt-get",
        "-y",
        "-q",
        "purge",
        "postfix",
    ]);
    assert!(
        purge
            < host.index(&[
                "env",
                "DEBIAN_FRONTEND=noninteractive",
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
        super::snapshot::record_units(&host, dir, &names(n))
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
fn without_auto_rollback_a_failed_run_waits_for_the_rollback_command() {
    let host = Fixture::new();
    let parts = Fake::new(plan());
    parts.after.set("500");
    let before = host.tree();
    let req = ApplyRequest {
        no_auto_rollback: true,
        ..request()
    };
    let id = run_id(apply(&host, &parts, &req).unwrap());
    assert_eq!(state(&host, &id), RunState::Running);
    assert!(!host.exists("usr/local/cpanel"));
    assert_eq!(parts.logged("probe before-again"), 0);

    let (out, _) = cli::run(&strings(&["rollback", &id, "--json"]), &host, &parts).unwrap();
    assert_eq!(out.code, "INPLACE_ROLLED_BACK");
    assert_eq!(out.details["run"]["state"], "rolled-back");
    assert_eq!(state(&host, &id), RunState::RolledBack);
    assert_eq!(host.tree(), before);
    assert!(cli::run(&strings(&["rollback", &id]), &host, &parts).is_err());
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
    let tab = fs::read_to_string(host.root.join("var/spool/cron/crontabs/root")).unwrap();
    assert_eq!(tab, "15 2 * * * /root/backup.sh\n");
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

type PlanChange = fn(&mut Plan);

#[test]
fn cleanup_refuses_what_the_migration_keeps_and_removes_nothing() {
    let cases: [(&str, PlanChange); 3] = [
        ("INPLACE_PROTECTED_PATH", |p| {
            p.retired
                .package_sources
                .push("/home/bob/public_html/cpanel.list".into())
        }),
        ("INPLACE_PROTECTED_SOURCE", |p| {
            p.retired
                .package_sources
                .push("/etc/apt/sources.list.d/mariadb.list".into())
        }),
        ("INPLACE_PROTECTED_DATABASE", |p| {
            p.retired.databases.push("bob_wp".into())
        }),
    ];
    for (code, change) in cases {
        let host = Fixture::new();
        host.write("home/bob/public_html/cpanel.list", "deb x\n");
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
            "cron-lines /var/spool/cron/crontabs/root".to_owned(),
            "package-source /etc/apt/sources.list.d/cpanel.list".to_owned(),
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
            "it still holds mail",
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
    let held = super::lock::acquire(&host).unwrap();
    let err = match apply(&host, &parts, &request()) {
        Err(e) => e,
        Ok(_) => panic!("ran beside the lock"),
    };
    assert_eq!(err.exit_code(), EXIT_LOCK_BUSY);
    assert!(parts.log.borrow().is_empty());
    drop(held);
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
    let step = Journal::open(&host)
        .unwrap()
        .step(&id, "adoption bob")
        .unwrap()
        .unwrap();
    assert!(step.error.unwrap().contains("invalid change"));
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
    drop(journal);
    parts.after.set("200");
    let resumed = ApplyRequest {
        run_id: Some(id.clone()),
        ..ApplyRequest::default()
    };
    run_id(apply(&host, &parts, &resumed).unwrap());
    assert_eq!(state(&host, &id), RunState::Verified);
    assert_eq!(parts.logged("state bob"), 1);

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
        eprintln!("the runner belongs to one group only: nothing to change the group to");
        return;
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
    super::snapshot::restore_owners(&host, dir, bin, bin).unwrap();

    let meta = fs::metadata(&file).unwrap();
    assert_eq!((meta.uid(), meta.gid()), (uid, gid));
    assert_eq!(meta.mode() & 0o7777, 0o4755);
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
