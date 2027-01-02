use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use super::fixture::{Fixture, account, assert_reads};
use super::*;
use crate::inplace::model::{HashScheme, Output, ServerFacts};

const CPANEL_READ: &str = include_str!("../../../tests/fixtures/inplace/cpanel/bob.json");

fn ok(stdout: impl Into<String>) -> Output {
    Output {
        status: 0,
        stdout: stdout.into().into_bytes(),
        stderr: Vec::new(),
    }
}

fn arg_after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

/// Answers the live reader with the answer of each account, written where `--out` names, and
/// checks the folder it writes into is private.
fn reader(fx: &mut Fixture, answers: Vec<(&'static str, String)>) {
    fx.answer_with(&["xpanel-agent", "inplace-read"], move |args, _| {
        let account = arg_after(args, "--account").unwrap_or("");
        let Some((_, answer)) = answers.iter().find(|(a, _)| *a == account) else {
            return Output {
                status: 3,
                stdout: Vec::new(),
                stderr: b"no such account\n".to_vec(),
            };
        };
        let out = Path::new(arg_after(args, "--out").expect("--out is given"));
        let mode = std::fs::metadata(out.parent().expect("a folder"))
            .expect("folder")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700, "the reader's folder is private");
        std::fs::write(out, answer).expect("write the answer");
        ok("")
    });
}

/// The server's files and tools as an AlmaLinux 9 cPanel server has them.
fn cpanel_server() -> Fixture {
    cpanel_server_reading(CPANEL_READ.to_owned())
}

/// [`cpanel_server`], its reader answering `bob` with `answer`.
fn cpanel_server_reading(answer: String) -> Fixture {
    let mut fx = Fixture::new();
    fx.file("/etc/os-release", "NAME=\"AlmaLinux\"\nID=\"almalinux\"\nVERSION_ID=\"9.4\"\n")
        .file("/usr/local/cpanel/cpanel", "")
        .file("/usr/local/cpanel/version", "11.138.0.5\n")
        .file("/var/cpanel/users/bob", "USER=bob\n")
        .file("/var/cpanel/users/system", "")
        .file("/var/cpanel/users/Bad Name", "")
        .file("/var/cpanel/packages/Gold", "QUOTA=1024\nMAXADDON=5\nMAXPOP='10'\n")
        .file("/var/cpanel/packages/bad|name", "QUOTA=1\n")
        .file("/etc/yum.repos.d/EA4.repo", "")
        .file("/etc/yum.repos.d/almalinux.repo", "")
        .file(
            "/etc/yum.repos.d/MariaDB1011.repo",
            "[mariadb]\nbaseurl = https://dlm.mariadb.com/repo/mariadb-server/10.11/yum/rhel/9/x86_64\n",
        )
        .file("/usr/lib/systemd/system/cpanel.service", "")
        .file("/usr/lib/systemd/system/tailwatchd.service", "")
        .file("/usr/lib/systemd/system/ea-php82-php-fpm.service", "")
        .file("/usr/lib/systemd/system/httpd.service", "")
        .file("/usr/lib/systemd/system/exim.service", "")
        .file("/usr/lib/systemd/system/imunify-notifier.socket", "")
        .file("/etc/systemd/system/initialize_seo_plugin.timer", "")
        .file("/usr/lib/systemd/system/dovecot.socket", "")
        .file("/usr/lib/systemd/system/imunify.slice", "")
        .file("/usr/lib/systemd/system/dovecot.service", "")
        .file("/usr/lib/systemd/system/sshd.service", "")
        .file("/usr/lib/systemd/system/getty@.service", "")
        .file(
            "/etc/passwd",
            "root:x:0:0:root:/root:/bin/bash\nbob:x:1001:1001::/home/bob:/bin/bash\nresel:x:1002:1002::/home/resel:/bin/bash\ncpanelphpmyadmin:x:990:990::/var/cpanel/userhomes/cpanelphpmyadmin:/usr/local/cpanel/bin/noshell\nmailnull:x:47:47::/var/spool/mqueue:/sbin/nologin\nbob_docs:x:1001:1001::/home/bob/public_html/docs:/sbin/nologin\n",
        )
        .file("/root/.ssh/authorized_keys", "ssh-ed25519 placeholder operator\n")
        .file("/etc/ssh/sshd_config", "PermitRootLogin without-password\n")
        .file(
            "/proc/mounts",
            "/dev/md2 / ext4 rw 0 0\nproc /proc proc rw 0 0\n/dev/md2 /home/virtfs/bob/home/bob ext4 rw 0 0\n",
        )
        .file("/usr/bin/mariadb", "")
        .file("/root/.my.cnf", "[client]\n")
        .file("/home/bob/public_html/index.html", "hello")
        .file("/etc/apache2/logs/domlogs/example.test", "GET /\n")
        .file("/etc/apache2/logs/domlogs/shop.test-ssl_log", "GET /\n")
        .file("/home/bob/backup-12.1.2026_10-00-00_bob.tar.gz", "")
        .file("/backup/2026-12-01/accounts/bob.tar.gz", "")
        .file("/backup/2026-12-01/accounts/carol.tar.gz", "")
        .file("/home/bob/mail/example.test/info/cur/1.mail", "a")
        .file("/home/bob/mail/example.test/info/new/2.mail", "b")
        .file("/home/bob/mail/example.test/info/.Sent/cur/3.mail", "c")
        .file("/home/bob/mail/example.test/info/dovecot.index", "")
        .dir("/home/bob/mail/.sales@example_test/cur")
        .dir("/var/lib/mysql/cphulkd")
        .dir("/var/lib/mysql/bob_wp")
        .file("/etc/exim.conf", "")
        .file("/etc/cron.d/cpanel_upcp", "")
        .file("/etc/hostname", "host.example.test\n")
        .file(
            "/etc/wwwacct.conf",
            "HOST whm.example.test\nNS ns1.example.test\nNS2 ns2.example.test\nNS3\nCONTACTEMAIL root@example.test\n",
        )
        .file("/etc/apache2/conf/httpd.conf", "LimitRequestBody 2147483648\n")
        .file("/opt/cpanel/ea-php82/root/etc/php.ini", "upload_max_filesize = 64M\npost_max_size = 128M\n")
        .dir("/home/virtfs");
    fx.answer(
        &["rpm", "-qa"],
        "cpanel-perl-536\t5.36.0\t4096\nea-apache24\t2.4.62\t8192\nea-php82-php-fpm\t8.2.20\t4096\nMariaDB-server\t10.11.8\t65536\nexim\t4.98\t2048\ndovecot\t2.3.21\t2048\nopenssh-server\t8.7p1\t1024\n",
    )
    .answer_with(&["systemctl", "is-active"], |args, _| {
        let lines: Vec<&str> = args[2..]
            .iter()
            .map(|u| {
                if matches!(u.as_str(), "httpd" | "exim" | "dovecot" | "lfd") {
                    "active"
                } else {
                    "inactive"
                }
            })
            .collect();
        Output { status: 3, stdout: format!("{}\n", lines.join("\n")).into_bytes(), stderr: Vec::new() }
    })
    .answer(&["php", "-v"], "PHP 8.1.30 (cli) (built: Jun  4 2026)\n")
    .answer_with(&["df", "-P", "-B1"], |args, _| {
        let mut out = String::from("Filesystem 1-blocks Used Available Capacity Mounted on\n");
        for p in &args[3..] {
            let free: u64 = if p == "/var" { 50_000_000_000 } else { 60_000_000_000 };
            out.push_str(&format!("/dev/md2 100000000000 1000 {free} 1% {p}\n"));
        }
        ok(out)
    })
    .answer(
        &["ss", "-ltnp"],
        "State Recv-Q Send-Q Local Address:Port Peer Address:Port Process\nLISTEN 0 511 0.0.0.0:80 0.0.0.0:* users:((\"httpd\",pid=10,fd=4),(\"httpd\",pid=11,fd=4))\nLISTEN 0 100 [::]:25 [::]:* users:((\"exim\",pid=20,fd=3))\nLISTEN 0 128 0.0.0.0:22 0.0.0.0:* users:((\"sshd\",pid=1,fd=3))\nLISTEN 0 50 127.0.0.1:2087 0.0.0.0:* users:((\"cpsrvd\",pid=30,fd=5))\n",
    )
    .answer_with(&["mariadb"], |args, _| {
        let statement = arg_after(args, "-e").unwrap_or("");
        if statement.starts_with("SELECT VERSION()") {
            ok("10.11.8-MariaDB-log\t/var/lib/mysql/\n")
        } else if statement.starts_with("SELECT @@GLOBAL.collation_server") {
            ok("latin1_swedish_ci\t\t10.11.8-MariaDB-log\n")
        } else if statement.contains("FROM mysql.user") {
            let row = |u: &str, h: &str, p: &str| {
                format!("{}\t{}\t{p}\n", hex::encode_upper(u), hex::encode_upper(h))
            };
            ok(row("bob_wp", "localhost", "mysql_native_password") + &row("bob_wp", "10.0.0.%", "ed25519"))
        } else {
            Output { status: 1, stdout: Vec::new(), stderr: b"unexpected\n".to_vec() }
        }
    })
    .answer_with(&["du", "-s", "-b", "-c", "--"], |args, _| {
        ok(format!("{}\ttotal\n", 1000 * (args.len() - 5)))
    });
    reader(&mut fx, vec![("bob", answer)]);
    fx
}

#[test]
fn a_cpanel_server_is_detected_from_its_files_and_tools_alone() {
    let fx = cpanel_server();
    let d = detect(&fx).expect("detect");
    assert_eq!(d.panel, Panel::Cpanel);
    assert_eq!(d.panel_version.as_deref(), Some("11.138.0.5"));
    assert!(d.also_present.is_empty());
    assert_eq!(
        (d.os.id.as_str(), d.os.version_id.as_str(), d.os.supported),
        ("almalinux", "9.4", true)
    );
    assert_eq!(d.os.container, None);
    assert_eq!(d.stack.web, ["apache"]);
    assert_eq!(d.stack.php, ["8.1", "8.2"]);
    assert_eq!(d.stack.mail, ["exim", "dovecot"]);
    assert_eq!(d.stack.databases, ["mariadb 10.11.8"]);
    assert_eq!(d.stack.firewall, ["csf"]);
    assert_eq!(
        d.database,
        Some(DatabaseServer {
            engine: "mariadb".to_owned(),
            version: "10.11.8".to_owned(),
            package: "MariaDB-server".to_owned(),
            source: Some(PathBuf::from("/etc/yum.repos.d/MariaDB1011.repo")),
        }),
        "the database server and the source it came from are recorded"
    );
    let free: Vec<(PathBuf, u64)> = d
        .free_bytes
        .iter()
        .map(|f| (f.path.clone(), f.free_bytes))
        .collect();
    assert_eq!(
        free,
        [
            (PathBuf::from("/"), 60_000_000_000),
            (PathBuf::from("/home"), 60_000_000_000),
            (PathBuf::from("/var"), 50_000_000_000)
        ]
    );
    let ports: Vec<(u16, &str)> = d
        .ports
        .iter()
        .map(|p| (p.port, p.program.as_str()))
        .collect();
    assert_eq!(ports, [(25, "exim"), (80, "httpd"), (2087, "cpsrvd")]);
    assert_reads(&fx.calls());
}

/// The installer options of a run that names its panel, serves all the accounts have and asks for no
/// certificate.
fn named() -> Vec<String> {
    [
        "--management-hostname=panel.example.com",
        "--with-mail",
        "--with-dns",
        "--dns-address=192.0.2.5",
        "--with-ftp",
    ]
    .map(str::to_owned)
    .into()
}

/// Without its service, what an account has would stop answering once the old panel is gone.
#[test]
fn a_plan_refuses_the_options_that_leave_mail_zones_or_ftp_logins_without_a_server() {
    let fx = cpanel_server();
    let d = detect(&fx).expect("detect");
    let refused = |without: &[&str], more: &[&str]| -> Vec<(String, String)> {
        let mut args = named();
        args.retain(|a| !without.contains(&a.as_str()));
        args.extend(more.iter().map(|a| (*a).to_owned()));
        let plan = plan(&fx, &d, &args, &[]).expect("plan");
        let said = plan.refusals.into_iter();
        said.map(|n| (n.code, n.message)).collect()
    };
    assert!(refused(&[], &[]).is_empty());
    let address = "--dns-address=192.0.2.5";
    for (without, code, add) in [
        (&["--with-mail"][..], "mail-option-missing", "--with-mail"),
        (&["--with-dns", address], "dns-option-missing", "--with-dns"),
        (&[address], "dns-address-missing", "--dns-address="),
        (&["--with-ftp"], "ftp-option-missing", "--with-ftp"),
    ] {
        let said = refused(without, &[]);
        assert_eq!(said.len(), 1, "{without:?}: {said:?}");
        assert_eq!(said[0].0, code);
        assert!(said[0].1.contains(add), "{said:?}");
    }
    // Who serves them elsewhere says so.
    let elsewhere = refused(
        &["--with-dns", address, "--with-ftp"],
        &["--without-dns", "--without-ftp"],
    );
    assert!(elsewhere.is_empty(), "{elsewhere:?}");
}

/// The installer would start a MariaDB that is not there, once the old panel had stopped.
#[test]
fn a_plan_that_keeps_mysql_says_that_the_option_for_mariadb_is_left_out() {
    let fx = cpanel_server();
    for (engine, version, said) in [
        ("mysql", "5.7.44", 1),
        ("mysql", "8.0.36", 0),
        ("mariadb", "10.11.6", 0),
    ] {
        let mut d = detect(&fx).expect("detect");
        let server = d.database.as_mut().expect("a database server");
        (server.engine, server.version) = (engine.to_owned(), version.to_owned());
        let plan = plan(&fx, &d, &with_mariadb(), &[]).expect("plan");
        let left = plan
            .notices
            .iter()
            .filter(|n| n.code == "mariadb-option-left-out");
        assert_eq!(left.count(), said, "{engine} {version}");
    }
}

/// WP Toolkit's own packages go with cPanel, and so do those of the system that took a library from
/// one of cPanel's. The run stopped at each, once it had begun.
#[test]
fn what_needs_a_package_of_cpanels_goes_with_it_and_the_plan_says_so() {
    let ours = [
        "libaps",
        "plesk-rdbmspp",
        "nginx-all-modules",
        "nginx-mod-stream",
    ];
    for package in ours {
        let of = |list: &[&str]| list.iter().any(|g| glob_match(g, package));
        assert!(
            of(facts(Panel::Cpanel).packages) || of(stack::REPLACED_PACKAGES_RHEL),
            "{package}"
        );
    }
    let planned = |needs: &'static [&'static str]| {
        let mut fx = cpanel_server();
        fx.file("/etc/dnf/protected.d/sudo.conf", "sudo\n");
        fx.first(
            &["rpm", "-q", "--qf"],
            ok(needs.iter().map(|n| format!("{n}\n")).collect::<String>()),
        );
        fx.answer_with(&["rpm", "-e", "--test"], move |call, _| Output {
            status: 1,
            stdout: Vec::new(),
            stderr: (needs.iter())
                .filter(|n| !call.iter().any(|c| c == *n))
                .map(|n| {
                    format!("\tlibapr-1.so.0 is needed by (installed) {n}-1.6.1-9.el9.x86_64\n")
                })
                .collect::<String>()
                .into_bytes(),
        });
        let d = detect(&fx).expect("detect");
        let mut plan = plan(&fx, &d, &named(), &[]).expect("plan");
        take_dependents(&fx, Packager::Dnf, &mut plan);
        assert_reads(&fx.calls());
        plan
    };
    let harmless = planned(&["apr-util", "net-snmp"]);
    assert!(harmless.refusals.is_empty(), "{:?}", harmless.refusals);
    let said = (harmless.notices.iter()).find(|n| n.code == "packages-removed-with-panel");
    assert!(said.is_some_and(|n| n.message.contains("apr-util, net-snmp")));
    for package in ["apr-util", "net-snmp"] {
        assert!(harmless.retired.packages.iter().any(|p| p == package));
    }
    for needed in [
        &["apr-util", "sudo"][..],
        &["MariaDB-server"],
        &["openssh-server"],
    ] {
        let stopped = planned(needed);
        let last = needed[needed.len() - 1];
        let codes: Vec<&str> = stopped.refusals.iter().map(|n| n.code.as_str()).collect();
        assert_eq!(codes, ["removal-takes-needed"]);
        assert!(stopped.refusals[0].message.contains(last));
        assert!(!stopped.retired.packages.iter().any(|p| p == last));
    }
}

/// xPanel's nginx reads every file of `/etc/nginx/conf.d`: the servers of the nginx in front of
/// cPanel's Apache would hold its ports.
#[test]
fn the_nginx_in_front_of_apache_leaves_with_cpanel_and_the_plan_names_its_settings() {
    let fx = cpanel_server();
    let front = |fx: &Fixture| {
        let d = detect(fx).expect("detect");
        let plan = plan(fx, &d, &named(), &[]).expect("plan");
        let said = plan.notices.into_iter();
        let said = said.filter(|n| n.code == "front-server-leaves");
        (plan.retired, said.map(|n| n.message).collect::<Vec<_>>())
    };
    assert_eq!(front(&fx).1, [""; 0]);
    fx.file(
        "/etc/nginx/conf.d/default.conf",
        "server { listen 80 default_server; }\n",
    )
    .file("/etc/nginx/custom_rules", "")
    .file("/etc/nginx/utilities/https_vhosts.sh", "")
    .file("/opt/engintron/engintron.sh", "");
    let (retired, said) = front(&fx);
    for path in [
        "/etc/nginx/conf.d/default.conf",
        "/etc/nginx/utilities",
        "/opt/engintron",
    ] {
        assert!(retired.paths.contains(&PathBuf::from(path)), "{path}");
    }
    assert!(
        retired.panel_cron("* * * * * root /etc/nginx/utilities/https_vhosts.sh > /dev/null 2>&1")
    );
    assert_eq!(said.len(), 1);
    for named in [
        "Engintron",
        "/etc/nginx/conf.d/default.conf",
        "/etc/nginx/custom_rules",
    ] {
        assert!(said[0].contains(named), "{said:?}");
    }
}

#[test]
fn an_in_place_plan_needs_the_panel_name_and_all_four_options_once_one_asks_for_a_certificate() {
    let fx = cpanel_server();
    let d = detect(&fx).expect("detect");
    let refused = |args: &[&str]| -> Vec<String> {
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        plan(&fx, &d, &args, &[])
            .expect("plan")
            .refusals
            .into_iter()
            .filter(|n| n.code == "management-options")
            .map(|n| n.message)
            .collect()
    };
    let unnamed = refused(&["--with-mail"]);
    assert!(
        unnamed.len() == 1 && unnamed[0].contains("--management-hostname=NAME"),
        "{unnamed:?}"
    );
    // The name alone, a lab's name too: the API gets its origins and no certificate is asked for.
    assert!(refused(&["--management-hostname=panel.example.test"]).is_empty());
    assert!(
        refused(&[
            "--management-hostname=panel.example.com",
            "--management-address=203.0.113.10",
            "--accept-acme-terms",
        ])
        .is_empty()
    );
    for args in [
        &["--management-hostname=Panel.example.com"][..],
        &["--management-hostname=panel.example.com:2083"],
        &["--management-address=203.0.113.10"],
        &[
            "--management-hostname=panel.example.com",
            "--accept-acme-terms",
        ],
        &[
            "--management-hostname=panel.example.com",
            "--management-address=203.0.113.10",
        ],
        // With a certificate asked for, `tls plan`'s refusal of a lab name and a private address holds.
        &[
            "--management-hostname=panel.example.test",
            "--management-address=192.0.2.11",
            "--accept-acme-terms",
        ],
    ] {
        assert_eq!(refused(args).len(), 1, "{args:?}");
    }
}

/// cPanel can keep a mailbox in Dovecot's own format, without a file for each message.
#[test]
fn a_mailbox_that_is_not_a_maildir_is_refused() {
    let fx = Fixture::new();
    let mut bob = account("bob");
    bob.mailboxes = ["info", "sales"]
        .map(|local| Mailbox {
            address: format!("{local}@example.test"),
            own_inbox: false,
            maildir: format!("/home/bob/mail/example.test/{local}").into(),
            password: None,
            quota_bytes: None,
            messages: None,
            autoresponder: false,
        })
        .into();
    fx.file("/home/bob/mail/example.test/info/cur/1", "").file(
        "/home/bob/mail/example.test/sales/mailboxes/INBOX/dbox-Mails/dovecot.index",
        "",
    );
    let refused = dbox_mailboxes(&fx, &bob);
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert!(refused[0].message.contains("sales@example.test"));
}

/// A warning that ends in a colon says nothing without the lines the reader gave with it.
#[test]
fn a_warning_of_the_reader_keeps_the_lines_it_names() {
    let read = serde_json::json!({ "unmapped": [
        { "code": "web-config-not-imported", "message": "set these up here:", "snippet": "ProxyPass /api/ http://127.0.0.1:3911/" },
        { "code": "mail-moved", "message": "1 mailbox moved" },
    ] });
    let said: Vec<String> = account_notices(&account("bob"), &read)
        .into_iter()
        .take(2)
        .map(|n| n.message)
        .collect();
    assert_eq!(
        said,
        [
            "set these up here:\nProxyPass /api/ http://127.0.0.1:3911/",
            "1 mailbox moved"
        ]
    );
}

#[test]
fn a_database_the_plan_renames_without_its_adoption_renaming_it_is_refused() {
    let mut read: Value = serde_json::from_str(CPANEL_READ).expect("fixture");
    for d in read["adopt"]["databases"]
        .as_array_mut()
        .expect("databases")
    {
        d.as_object_mut().expect("database").remove("newName");
    }
    let fx = cpanel_server_reading(read.to_string());
    let d = detect(&fx).expect("detect");
    let plan = plan(&fx, &d, &named(), &[]).expect("plan");
    let refused: Vec<(&str, Option<&str>)> = plan
        .refusals
        .iter()
        .map(|r| (r.code.as_str(), r.subject.as_deref()))
        .collect();
    assert_eq!(refused, [("database-unmapped", Some("bob"))]);
    assert!(
        plan.refusals[0].message.contains("bob-shop")
            && plan.refusals[0].message.contains("bob_shop"),
        "{}",
        plan.refusals[0].message
    );
}

#[test]
fn the_plan_maps_every_hosted_item_of_a_cpanel_account() {
    let fx = cpanel_server();
    let d = detect(&fx).expect("detect");
    let plan = plan(&fx, &d, &named(), &[]).expect("plan");
    assert_reads(&fx.calls());
    assert!(plan.refusals.is_empty(), "{:?}", plan.refusals);
    assert_eq!(
        plan.server,
        ServerFacts {
            hostname: Some("whm.example.test".into()),
            nameservers: Some(vec!["ns1.example.test".into(), "ns2.example.test".into()]),
            admin_email: Some("root@example.test".into()),
            upload_mb: Some(2048),
            database_collation: Some("latin1_swedish_ci".into()),
            database_mode: Some(String::new()),
        }
    );
    let [a] = plan.inventory.accounts.as_slice() else {
        panic!("one account: {:?}", plan.inventory.accounts)
    };
    assert_eq!((a.user.as_str(), a.xpanel_user.as_deref()), ("bob", None));
    assert_eq!(a.home, Path::new("/home/bob"));
    assert_eq!(
        (
            a.package.as_deref(),
            a.owner.as_deref(),
            a.shell.as_str(),
            a.suspended
        ),
        (Some("Gold"), Some("resel"), "full", false)
    );
    assert_eq!(a.password, Some(HashScheme::Sha512Crypt));
    assert_eq!(a.disk_bytes, 1000);
    assert_eq!(a.home_base, None, "the home is on the filesystem of /home");
    assert_eq!(
        a.backups,
        [
            PathBuf::from("/backup/2026-12-01/accounts/bob.tar.gz"),
            PathBuf::from("/home/bob/backup-12.1.2026_10-00-00_bob.tar.gz")
        ],
        "its archives in the home and in the panel's backup folder, not another account's"
    );
    let limits: Vec<(&str, &str, Option<&str>)> = a
        .limits
        .iter()
        .map(|l| {
            (
                l.source_name.as_str(),
                l.source_value.as_str(),
                l.xpanel_name.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        limits,
        [
            ("MAXADDON", "5", Some("addonDomains")),
            ("QUOTA", "1024", Some("diskMb")),
            ("MAXLST", "2", None)
        ]
    );
    let features: Vec<(&str, bool)> = a
        .features
        .iter()
        .map(|f| (f.source_name.as_str(), f.enabled))
        .collect();
    assert_eq!(features, [("cron", true), ("lists", false)]);

    let domains: Vec<(&str, &str, Option<&str>, Option<&Path>)> = a
        .domains
        .iter()
        .map(|d| {
            (
                d.name.as_str(),
                d.kind.as_str(),
                d.parent.as_deref(),
                d.doc_root.as_deref(),
            )
        })
        .collect();
    let bob = |p: &'static str| Some(Path::new(p));
    assert_eq!(
        domains,
        [
            (
                "example.test",
                "primary",
                None,
                bob("/home/bob/public_html")
            ),
            (
                "shop.test",
                "addon",
                Some("example.test"),
                bob("/home/bob/public_html/shop")
            ),
            (
                "blog.example.test",
                "subdomain",
                Some("example.test"),
                bob("/home/bob/public_html/blog")
            ),
            ("alias.test", "alias", Some("example.test"), None),
            (
                "old.test",
                "redirect",
                Some("example.test"),
                bob("/home/bob/public_html/old")
            ),
            ("bad-root.test", "addon", Some("example.test"), None),
        ],
        "a name that is not a domain is left out, a root out of the home is dropped"
    );
    assert_eq!(a.domains[0].php.as_deref(), Some("8.2"));
    assert_eq!(a.domains[0].dkim_selector.as_deref(), Some("default"));
    assert_eq!(
        a.domains[1].dkim_selector, None,
        "the key of shop.test was not kept"
    );

    let boxes: Vec<_> = a
        .mailboxes
        .iter()
        .map(|m| {
            (
                m.address.as_str(),
                m.maildir.as_path(),
                m.password,
                m.quota_bytes,
                m.messages,
                m.autoresponder,
            )
        })
        .collect();
    assert_eq!(
        boxes,
        [
            (
                "info@example.test",
                Path::new("/home/bob/mail/example.test/info"),
                Some(HashScheme::Md5Crypt),
                Some(250 << 20),
                Some(3),
                true
            ),
            (
                "sales@example.test",
                Path::new("/home/bob/mail/.sales@example_test"),
                Some(HashScheme::Other),
                None,
                Some(0),
                false
            ),
        ]
    );
    assert_eq!(a.forwarders.len(), 1);
    assert_eq!(a.forwarders[0].address, "team@example.test");
    assert_eq!(
        a.forwarders[0].to,
        ["owner@other.test"],
        "a destination that is not an address is left out"
    );

    let dbs: Vec<(&str, Option<&str>, &str)> = a
        .databases
        .iter()
        .map(|d| (d.name.as_str(), d.xpanel_name.as_deref(), d.engine.as_str()))
        .collect();
    assert_eq!(
        dbs,
        [
            ("bob_wp", None, "mariadb"),
            ("bob-shop", Some("bob_shop"), "mariadb")
        ]
    );
    let users: Vec<(&str, &str, &str, Option<&str>)> = a
        .database_users
        .iter()
        .map(|u| {
            let here = u.xpanel_host.as_deref();
            (u.name.as_str(), u.host.as_str(), u.plugin.as_str(), here)
        })
        .collect();
    assert_eq!(
        users,
        [
            ("bob_wp", "localhost", "mysql_native_password", None),
            ("bob_wp", "10.0.0.%", "ed25519", None),
            ("bob_wp", "192.0.2.9", "", Some("localhost"))
        ],
        "one user per host, each with the plugin the server names; an address the plan does not open is not one it signs in from here"
    );
    let grants: Vec<(&str, Vec<&str>)> = a.database_users[0]
        .grants
        .iter()
        .map(|g| {
            (
                g.database.as_str(),
                g.privileges.iter().map(String::as_str).collect(),
            )
        })
        .collect();
    assert_eq!(
        grants,
        [
            ("bob_wp", vec!["ALL PRIVILEGES"]),
            ("bob-shop", vec!["SELECT"])
        ],
        "grants name the source database"
    );

    assert_eq!(a.zones, ["example.test", "shop.test"]);
    assert_eq!(a.certificates.len(), 1);
    assert_eq!(a.certificates[0].domain, "example.test");
    assert_eq!(
        a.certificates[0].path.as_deref(),
        Some(Path::new(
            "/var/cpanel/ssl/apache_tls/example.test/combined"
        ))
    );
    assert_eq!(
        a.cron_jobs[0].line,
        "*/5 * * * * php /home/bob/public_html/cron.php"
    );
    let ftp: Vec<(&str, Option<&str>, &Path, Option<HashScheme>)> = a
        .ftp_users
        .iter()
        .map(|f| {
            let here = f.xpanel_name.as_deref();
            (f.name.as_str(), here, f.home.as_path(), f.password)
        })
        .collect();
    assert_eq!(
        ftp,
        [
            (
                "bob_ftp",
                None,
                Path::new("/home/bob/public_html/shop"),
                Some(HashScheme::Sha512Crypt)
            ),
            (
                "bob_docs",
                Some("docs@example.test"),
                Path::new("/home/bob/docs"),
                Some(HashScheme::Sha512Crypt)
            )
        ],
        "a folder out of the home is left out"
    );

    let codes: Vec<(&str, Option<&str>)> = plan
        .notices
        .iter()
        .map(|n| (n.code.as_str(), n.subject.as_deref()))
        .collect();
    assert!(codes.contains(&("mailing-list-skipped", Some("bob"))));
    assert!(
        !codes.contains(&("password-set-again", Some("info@example.test"))),
        "a mailbox keeps its md5-crypt password"
    );
    assert!(
        codes.contains(&("password-set-again", Some("sales@example.test"))),
        "a password the reader could not keep"
    );
    assert!(codes.contains(&("database-server-kept", Some("MariaDB-server"))));
    assert!(
        codes.contains(&("shell-jailed", Some("bob"))),
        "bash becomes a jailed shell"
    );
    let bare = plan
        .notices
        .iter()
        .find(|n| n.code == "https-without-certificate")
        .expect("sites no certificate names are listed");
    assert_eq!(
        bare.message,
        "no certificate names shop.test, blog.example.test, alias.test, old.test, bad-root.test: HTTPS answers there with the server's own certificate, which browsers warn about, and HTTP does not redirect to it, until AutoSSL issues one"
    );
    let unnamed = plan
        .notices
        .iter()
        .find(|n| n.code == "php-version-unknown")
        .expect("sites with no PHP version are named");
    assert_eq!(
        unnamed.message,
        "the panel names no PHP version for shop.test, blog.example.test: each runs on this server's default version"
    );
    let text = serde_json::to_string(&plan).expect("json");
    assert!(
        !text.contains("placeholder$"),
        "no password hash is kept in the plan"
    );

    let adopted: Vec<(&str, Option<&Path>)> = plan
        .adopted
        .iter()
        .map(|i| (i.what.as_str(), i.path.as_deref()))
        .collect();
    assert_eq!(
        adopted,
        [
            ("home of bob", Some(Path::new("/home/bob"))),
            ("backup archives of bob, renamed into its home: 1", None),
            (
                "web logs of bob, renamed into its logs before their folder is retired",
                Some(Path::new("/etc/apache2/logs/domlogs/example.test"))
            ),
            (
                "web logs of bob, renamed into its logs before their folder is retired",
                Some(Path::new("/etc/apache2/logs/domlogs/shop.test-ssl_log"))
            ),
            (
                "backup folder, kept where it is",
                Some(Path::new("/backup"))
            ),
            ("database data folder", Some(Path::new("/var/lib/mysql")))
        ]
    );
    assert!(
        plan.converted
            .iter()
            .any(|i| i.what == "DNS zone shop.test")
    );
    assert!(
        plan.converted
            .iter()
            .any(|i| i.what == "certificate of example.test")
    );

    let r = &plan.retired;
    assert_eq!(
        r.units,
        [
            "cpanel.service",
            "ea-php82-php-fpm.service",
            "exim.service",
            "imunify-notifier.socket",
            "initialize_seo_plugin.timer",
            "tailwatchd.service"
        ],
        "Exim is replaced, what starts a service goes with it; httpd and dovecot are names xPanel runs too"
    );
    assert_eq!(
        r.packages,
        ["cpanel-perl-536", "ea-apache24", "ea-php82-php-fpm", "exim"],
        "the database server stays, and so does the system's Dovecot"
    );
    assert_eq!(
        r.package_sources,
        [PathBuf::from("/etc/yum.repos.d/EA4.repo")],
        "MariaDB's source stays"
    );
    for p in [
        "/usr/local/cpanel",
        "/var/cpanel",
        "/etc/exim.conf",
        "/etc/cron.d/cpanel_upcp",
        "/home/virtfs",
    ] {
        assert!(r.paths.contains(&PathBuf::from(p)), "{p} is retired");
    }
    assert!(!r.paths.iter().any(|p| p.starts_with("/home/bob")
        || p.starts_with("/backup")
        || p == Path::new("/var/lib/mysql")));
    assert_eq!(
        r.system_users,
        ["cpanelphpmyadmin", "mailnull", "bob_docs"],
        "and the login that shares an account's user id"
    );
    assert_eq!(r.databases, ["cphulkd"]);
    assert!(r.customer_databases.is_empty());
    // What the cleanup must keep: the server's backup folder and bob's archive in it.
    assert_eq!(
        plan.backups,
        [
            PathBuf::from("/backup"),
            PathBuf::from("/backup/2026-12-01/accounts/bob.tar.gz")
        ]
    );
    assert!(plan.mail_roots.is_empty());
    assert_eq!(
        r.cron_marks,
        [
            "/usr/local/cpanel/",
            "/scripts/",
            "/var/cpanel/",
            "/etc/nginx/utilities/"
        ]
    );
    assert_eq!(
        a.logs,
        [
            PathBuf::from("/etc/apache2/logs/domlogs/example.test"),
            PathBuf::from("/etc/apache2/logs/domlogs/shop.test-ssl_log")
        ],
        "each site's log by the panel's patterns, none of a domain without one"
    );
    assert!(
        r.deferred.is_empty(),
        "cPanel's log folder is not one it retires"
    );
    assert_eq!(plan.inventory.packages.len(), 1);
    assert_eq!(
        plan.inventory.packages[0].limits,
        [
            ("QUOTA".to_owned(), "1024".to_owned()),
            ("MAXADDON".to_owned(), "5".to_owned()),
            ("MAXPOP".to_owned(), "10".to_owned())
        ]
    );
    assert!(
        plan.inventory
            .settings_files
            .contains(&PathBuf::from("/var/cpanel/packages"))
    );
    assert!(plan.needed_bytes > 0);
    assert!(
        fx.calls().iter().any(|c| c[0] == "du"
            && c.iter().any(|p| p == "/etc")
            && c.iter().any(|p| p == "/var/cpanel/packages")),
        "the space of everything the snapshot archives is counted"
    );

    let read_dir = fx.root_path().join("var/lib/xpanel-inplace/read");
    assert_eq!(
        std::fs::read_dir(read_dir).expect("read folder").count(),
        0,
        "the reader's answer, which holds hashes, is removed"
    );
}

#[test]
fn every_refusal_is_named_before_anything_changes() {
    let mut fx = Fixture::new();
    fx.file("/etc/os-release", "ID=ubuntu\nVERSION_ID=\"20.04\"\n")
        .file("/proc/1/environ", "PATH=/bin\0container=lxc\0")
        .file("/usr/local/cpanel/cpanel", "")
        .file("/usr/local/psa/version", "18.0.83 Ubuntu 24.04\n")
        .file("/opt/xpanel/current/VERSION", "")
        .file("/var/cpanel/users/bob", "")
        .file("/var/cpanel/users/gone", "")
        .file("/etc/passwd", "bob:x:1001:1001::/home/bob:/bin/bash\n")
        .file("/root/.ssh/authorized_keys", "# none yet\n")
        .file("/etc/ssh/sshd_config.d/10-root.conf", "PermitRootLogin no\n")
        .file("/etc/ssh/sshd_config", "PermitRootLogin yes\n")
        .file(
            "/proc/mounts",
            "/dev/sda1 / ext4 rw 0 0\n/dev/sdb1 /srv/homes/bob ext4 rw 0 0\n/dev/sdc1 /usr/local/cpanel/3rdparty ext4 rw 0 0\nproc /home/virtfs/bob/proc proc rw 0 0\n/dev/sdd1 /backup ext4 rw 0 0\n/dev/sde1 /etc/apache2/logs/domlogs ext4 rw 0 0\n",
        )
        .file("/backup/bob.tar.gz", "")
        .file("/etc/apache2/logs/domlogs/bob.test", "")
        .file("/usr/local/cpanel/3rdparty/x", "")
        .file("/srv/homes/bob/x", "")
        .file("/var/mail/bob/cur/1", "")
        .dir("/home/virtfs")
        .file("/usr/bin/mysql", "");
    fx.answer(
        &["dpkg-query", "-W"],
        "ii \tmysql-server-8.0\t8.0.36-0ubuntu0.20.04.1\t100000\n",
    )
    .answer_with(&["df", "-P", "-B1"], |args, _| {
        let mut out = String::from("Filesystem 1-blocks Used Available Capacity Mounted on\n");
        for p in &args[3..] {
            // `/var` lies on a disk of its own.
            let mount = if p == "/var" { "/var" } else { "/" };
            out.push_str(&format!("/dev/sda1 1000 1 10 1% {mount}\n"));
        }
        ok(out)
    })
    .answer(
        &["df", "-P", "-i"],
        "Filesystem Inodes IUsed IFree IUse% Mounted on\n/dev/sda1 0 0 0 - /\n/dev/sdb1 200000 199000 1000 99% /var\n",
    )
    .answer(
        &["lsattr", "-R", "--", "/etc"],
        "--------------e------- /etc/hosts\n----i---------e------- /etc/passwd\n----i---------e------- /etc/resolv.conf\n\n/etc/cron.d:\n-----a--------e------- /etc/cron.d/own\n",
    )
    .answer(
        &["lsattr", "-d", "--"],
        "----i---------e------- /usr/local/cpanel\n--------------e------- /usr/bin\n",
    )
    .answer_with(&["mysql"], |args, _| {
        if arg_after(args, "-e").is_some_and(|s| s.starts_with("SELECT VERSION()")) {
            ok("8.0.36-0ubuntu0.20.04.1\t/var/lib/mysql\n")
        } else if arg_after(args, "-e").is_some_and(|s| s.contains("FROM mysql.user")) {
            Output {
                status: 1,
                stdout: Vec::new(),
                stderr: b"ERROR 1449 (HY000)\n".to_vec(),
            }
        } else {
            ok("")
        }
    })
    .answer(&["du", "-s", "-b", "-c", "--"], "5000\ttotal\n");
    let answer = serde_json::json!({
        "plan": {"sourceUsername": "bob", "account": {"username": "bob2"},
                 "domains": [{"name": "bob.test", "kind": "primary"}],
                 "mailboxes": [{"address": "a@bob.test", "maildir": "mail/bob.test/a"}]},
        "unmapped": [],
        "adopt": {"home": "/srv/homes/bob", "maildirs": [{"address": "a@bob.test", "path": "/var/mail/bob"}]}
    });
    reader(&mut fx, vec![("bob", answer.to_string())]);
    let d = detect(&fx).expect("detect");
    assert_eq!(
        (d.panel, d.also_present.as_slice()),
        (Panel::Cpanel, &[Panel::Plesk][..])
    );
    assert_eq!(d.os.container.as_deref(), Some("lxc"));
    assert!(!d.os.supported);
    let plan = plan(&fx, &d, &[], &[]).expect("plan");
    assert_reads(&fx.calls());
    let codes: Vec<(&str, Option<&str>)> = plan
        .refusals
        .iter()
        .map(|n| (n.code.as_str(), n.subject.as_deref()))
        .collect();
    let system = plan.refusals.iter().find(|n| n.code == "os-unsupported");
    assert!(system.is_some_and(|n| n.message.contains("xwhmapi import server")));
    for want in [
        ("os-unsupported", None),
        ("container", None),
        ("panels-several", None),
        ("xpanel-installed", None),
        ("sign-in-lost", Some("/root/.ssh/authorized_keys")),
        ("sign-in-lost", Some("/etc/ssh/sshd_config")),
        ("account-unreadable", Some("gone")),
        ("home-other-filesystem", Some("bob")),
        ("mount-point-moves", Some("/srv/homes/bob")),
        ("mount-point-moves", Some("/usr/local/cpanel/3rdparty")),
        ("database-mysql8", Some("8.0.36-0ubuntu0.20.04.1")),
        ("database-users-unreadable", Some("8.0.36-0ubuntu0.20.04.1")),
        ("space-short", Some("/var")),
        ("space-short", Some("/")),
        ("files-short", Some("/var")),
        ("write-protected", None),
        ("management-options", None),
    ] {
        assert!(codes.contains(&want), "{want:?} in {codes:?}");
    }
    // A filesystem without a limit of files says 0, and xPanel leaves the resolver's file alone.
    assert!(!codes.contains(&("files-short", Some("/"))));
    let protected = plan.refusals.iter().find(|n| n.code == "write-protected");
    let unlock = "`chattr -i -a /etc/cron.d/own /etc/passwd /usr/local/cpanel`";
    assert!(protected.is_some_and(|n| n.message.contains(unlock)));
    let system = plan.refusals.iter().find(|n| n.code == "os-unsupported");
    assert!(system.is_some_and(|n| n.message.contains("AlmaLinux and Rocky Linux 8, 9 and 10")));
    assert!(
        !codes
            .iter()
            .any(|(_, s)| s.is_some_and(|s| s.starts_with("/home/virtfs"))),
        "cPanel's own jail mounts are unmounted, not refused"
    );
    for code in ["backup-other-filesystem", "log-other-filesystem"] {
        assert!(
            !codes.iter().any(|(c, _)| *c == code),
            "{code} is not a refusal"
        );
    }
    let notices: Vec<(&str, Option<&str>)> = plan
        .notices
        .iter()
        .map(|n| (n.code.as_str(), n.subject.as_deref()))
        .collect();
    assert!(notices.contains(&("backup-kept-in-place", Some("/backup"))));
    assert!(notices.contains(&(
        "log-kept-in-place",
        Some("/etc/apache2/logs/domlogs/bob.test")
    )));
    assert!(plan.adopted.iter().any(|i| i.what
        == "backup archives of bob, kept where they are: 1"
        && i.path.as_deref() == Some(Path::new("/backup"))));
    assert!(
        plan.adopted
            .iter()
            .any(|i| i.what == "web logs of bob, kept where they are"
                && i.path.as_deref() == Some(Path::new("/etc/apache2/logs/domlogs/bob.test")))
    );
    assert!(
        plan.inventory.accounts[0].logs.is_empty(),
        "a log on another filesystem is not renamed"
    );
    assert!(
        !codes.iter().any(|(c, _)| *c == "mail-other-filesystem"),
        "/var/mail is on the root filesystem, as the home's place below /srv/homes is"
    );
    let a = &plan.inventory.accounts[0];
    assert_eq!(a.xpanel_user.as_deref(), Some("bob2"));
    assert_eq!(
        a.home_base.as_deref(),
        Some(Path::new("/srv/homes")),
        "kept below its own folder"
    );
    assert_eq!(xpanel_home(a), Path::new("/srv/homes/bob2"));
    assert!(
        plan.adopted.iter().any(|i| i.what == "mail of a@bob.test"
            && i.path.as_deref() == Some(Path::new("/var/mail/bob")))
    );
}

#[test]
fn root_login_is_read_as_sshd_reads_it() {
    let fx = Fixture::new();
    fx.file("/etc/ssh/sshd_config", "Match User x\nPermitRootLogin no\n");
    assert_eq!(
        permit_root_login(&fx),
        None,
        "a Match block's setting is not the global one"
    );
    fx.file(
        "/etc/ssh/sshd_config.d/50-cloud.conf",
        "permitrootlogin prohibit-password\n",
    );
    assert_eq!(permit_root_login(&fx).as_deref(), Some("prohibit-password"));
}

#[test]
fn each_panel_lists_its_accounts_and_packages_from_its_own_records() {
    let fx = Fixture::new();
    fx.file(
        "/usr/local/directadmin/data/users/alice/user.conf",
        "domain=alice.example\n",
    )
    .file(
        "/usr/local/directadmin/data/users/bob/user.conf",
        "domain=\n",
    )
    .file(
        "/usr/local/directadmin/data/users/bob/domains.list",
        "bob.example\n",
    )
    .file(
        "/usr/local/directadmin/data/users/admin/user.conf",
        "domain=\n",
    )
    .file("/usr/local/directadmin/data/users/admin/domains.list", "\n")
    .file(
        "/usr/local/directadmin/data/users/admin/packages/basic.pkg",
        "quota=1000\nvdomains=unlimited\n",
    )
    .dir("/usr/local/directadmin/data/users/nouser")
    .dir("/usr/local/directadmin/data/users/bad$name");
    assert_eq!(
        directadmin::accounts(&fx).expect("accounts"),
        (
            vec!["alice".to_owned(), "bob".to_owned()],
            vec!["admin".to_owned()]
        ),
        "the administrator has no domain"
    );
    let packages = directadmin::packages(&fx).expect("packages");
    assert_eq!(packages.len(), 1);
    assert_eq!(packages[0].name, "admin/basic");
    assert_eq!(
        packages[0].limits[1],
        ("vdomains".to_owned(), "unlimited".to_owned())
    );
    assert_eq!(directadmin::version(&fx), None);

    let fx = Fixture::new();
    fx.file("/usr/local/vesta/conf/vesta.conf", "VERSION='0.9.8'\n")
        .file(
            "/usr/local/vesta/data/users/carol/user.conf",
            "PACKAGE='default'\n",
        )
        .file(
            "/usr/local/vesta/data/users/carol/web.conf",
            "DOMAIN='carol.example' IP='192.0.2.5'\n",
        )
        .file("/usr/local/vesta/data/users/dave/user.conf", "")
        .file("/usr/local/vesta/data/users/dave/web.conf", "")
        .file(
            "/usr/local/vesta/data/users/dave/mail.conf",
            "DOMAIN='dave.example' DKIM='yes'\n",
        )
        .file("/usr/local/vesta/data/users/erin/user.conf", "")
        .dir("/usr/local/vesta/data/users/erin/dns.conf")
        .file("/usr/local/vesta/data/users/admin/user.conf", "")
        .file("/usr/local/vesta/data/users/admin/web.conf", "\n")
        .file(
            "/usr/local/vesta/data/packages/default.pkg",
            "WEB_DOMAINS='10'\nBANDWIDTH='unlimited'\n",
        );
    assert_eq!(hestia::version(&fx).as_deref(), Some("0.9.8"));
    assert_eq!(
        hestia::accounts(&fx).expect("accounts"),
        (
            ["carol", "dave", "erin"].map(str::to_owned).to_vec(),
            vec!["admin".to_owned()]
        ),
        "mail alone names a domain too, and a list that cannot be read is not an empty one"
    );
    assert_eq!(
        hestia::packages(&fx).expect("packages")[0].limits[0],
        ("WEB_DOMAINS".to_owned(), "10".to_owned())
    );
    fx.file("/usr/local/hestia/conf/hestia.conf", "VERSION='1.10.11'\n");
    assert_eq!(
        hestia::version(&fx).as_deref(),
        Some("1.10.11"),
        "HestiaCP wins where both are"
    );

    let mut fx = Fixture::new();
    fx.answer_with(&["plesk", "db"], |args, _| {
        if arg_after(args, "-e").unwrap_or("").contains("Subscriptions") {
            ok("Shop.TEST\nexample.test\n../x\n")
        } else {
            ok("Basic\tmax_db\t5\nBasic\tdisk_space\t-1\nPremium\tmax_db\t20\nbad|name\tmax_db\t1\n")
        }
    });
    fx.file(
        "/usr/local/psa/version",
        "18.0.83 Ubuntu 24.04 1800260212.12\n",
    );
    assert_eq!(plesk::version(&fx).as_deref(), Some("18.0.83"));
    assert_eq!(
        plesk::accounts(&fx).expect("accounts"),
        ["shop.test", "example.test"]
    );
    let packages = plesk::packages(&fx).expect("packages");
    assert_eq!(
        packages.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
        ["Basic", "Premium"]
    );
    assert_eq!(packages[0].limits.len(), 2);
    assert_reads(&fx.calls());

    let mut fx = Fixture::new();
    fx.file(
        "/usr/local/CyberCP/version.txt",
        "{\"version\": \"3.0\", \"build\": 22}",
    )
    .file("/usr/bin/mysql", "");
    fx.answer_with(&["mysql"], |args, _| {
        assert!(args.iter().any(|a| a == "--database=cyberpanel"));
        if arg_after(args, "-e")
            .unwrap_or("")
            .contains("websiteFunctions_websites")
        {
            ok("site.test\n")
        } else {
            // MariaDB reserves DATABASES: the column is named only in backticks (lab CyberPanel 3.0).
            let statement = arg_after(args, "-e").unwrap_or("");
            assert!(statement.contains("`dataBases`"), "{statement}");
            ok("Default\t1000\t10000\t10\t5\t2\t1\n")
        }
    });
    assert_eq!(cyberpanel::version(&fx).as_deref(), Some("3.0 build 22"));
    assert_eq!(cyberpanel::accounts(&fx).expect("accounts"), ["site.test"]);
    assert_eq!(
        cyberpanel::packages(&fx).expect("packages")[0].limits[3],
        ("dataBases".to_owned(), "5".to_owned())
    );
    assert_reads(&fx.calls());

    let fx = Fixture::new();
    fx.file("/var/cpanel/users/dan", "")
        .file("/var/cpanel/users/system", "")
        .dir("/var/cpanel/users/folder");
    assert_eq!(cpanel::accounts(&fx).expect("accounts"), ["dan"]);

    let fx = Fixture::new();
    assert!(
        plesk::accounts(&fx).is_err(),
        "a database that does not answer is an error, not no accounts"
    );
}

#[test]
fn a_server_with_no_panel_hosts_the_users_its_web_server_serves() {
    let fx = Fixture::new();
    let me = std::fs::metadata(fx.root_path()).expect("root").uid();
    let other = if me == 64000 { 64001 } else { 64000 };
    fx.file("/etc/nginx/sites-enabled/site.conf", "server {\n  root /home/site/public_html;\n}\n")
        .file(
            "/etc/apache2/sites-enabled/shop.conf",
            "<VirtualHost *:80>\n  DocumentRoot \"/var/www/shop\"\n</VirtualHost>\n",
        )
        .file("/etc/nginx/conf.d/bad.conf", "root ../../etc;\n")
        .dir("/var/www/shop")
        .file(
            "/etc/passwd",
            &format!(
                "root:x:0:0::/root:/bin/bash\nsite:x:{other}:{other}::/home/site:/bin/bash\nidle:x:{}:1::/home/idle:/bin/bash\nowner:x:{me}:{me}::/srv/owner:/bin/bash\nnobody:x:65534:65534::/:/usr/sbin/nologin\n",
                other + 1
            ),
        );
    let roots = generic::document_roots(&fx).expect("roots");
    assert_eq!(
        roots,
        [
            PathBuf::from("/home/site/public_html"),
            PathBuf::from("/var/www/shop")
        ]
    );
    let accounts = generic::accounts(&fx).expect("accounts");
    let mut want = vec!["site"];
    if (1000..65534).contains(&me) {
        want.insert(0, "owner");
    }
    assert_eq!(
        accounts, want,
        "the user who owns a site's folder, and the one whose home holds one"
    );
    assert!(facts(Panel::Generic).units.is_empty() && facts(Panel::Generic).paths.is_empty());
}

#[test]
fn a_server_with_no_panel_is_read_by_what_its_web_servers_run_with() {
    let mut fx = Fixture::new();
    fx.file("/etc/nginx/conf.d/off.conf.bak", "server { root /home/gone/www; }\n")
        .file("/etc/httpd/conf.d/old.conf", "DocumentRoot /home/gone/old\n")
        .file("/etc/httpd/vhosts/blog.conf", "DocumentRoot \"/home/blog/www\"\n")
        .file(
            "/etc/passwd",
            "blog:x:64000:64000::/home/blog:/bin/bash\ndeep:x:64001:64001::/srv/deep:/bin/bash\ngone:x:64002:64002::/home/gone:/bin/bash\n",
        );
    fx.answer(
        &["nginx", "-T"],
        "# configuration file /etc/nginx/vhosts/deep/site.conf:\nserver { server_name deep.example; root /srv/deep/a/www; }\nserver { root /var/www/nobody; }\nserver {\n  # root /home/gone/www;\n  location / { root /usr/share/nginx/html; }\n}\n",
    )
    .answer(
        &["httpd", "-t", "-D", "DUMP_INCLUDES"],
        "Included configuration files:\n  (*) /etc/httpd/conf/httpd.conf\n    (61) /etc/httpd/vhosts/blog.conf\n",
    );
    assert_eq!(generic::accounts(&fx).expect("accounts"), ["blog", "deep"]);
    // Only a folder that is there is a site nobody gets.
    assert_eq!(generic::left(&fx).expect("left"), Vec::<PathBuf>::new());
    fx.file("/var/www/nobody/index.html", "x");
    assert_eq!(
        generic::left(&fx).expect("left"),
        [PathBuf::from("/var/www/nobody")]
    );
    assert_reads(&fx.calls());
}

#[test]
fn a_web_server_whose_test_fails_is_read_from_its_folders() {
    let mut fx = Fixture::new();
    fx.file(
        "/etc/nginx/conf.d/shop.conf",
        "server { root /home/shop/www; }\n",
    )
    .file(
        "/etc/httpd/conf.d/old.conf",
        "DocumentRoot /home/gone/old\n",
    )
    .file(
        "/etc/httpd/vhosts/blog.conf",
        "DocumentRoot /home/blog/www\n",
    );
    fx.answer(
        &["httpd", "-t", "-D", "DUMP_INCLUDES"],
        "    (61) /etc/httpd/vhosts/blog.conf\n",
    );
    assert_eq!(
        generic::document_roots(&fx).expect("roots"),
        [
            PathBuf::from("/home/shop/www"),
            PathBuf::from("/home/blog/www")
        ]
    );
}

#[test]
fn every_panel_has_its_facts_and_each_was_read_on_a_server_of_it() {
    for panel in Panel::ALL {
        let f = facts(panel);
        assert_eq!(f.panel, panel);
        assert_eq!(f.measured.is_none(), panel == Panel::Generic, "{panel:?}");
        for p in f
            .paths
            .iter()
            .chain(f.settings)
            .chain(f.package_sources)
            .chain(f.markers)
        {
            assert!(p.starts_with('/') && !p.contains(".."), "{p}");
            assert!(!SYSTEM_PATHS.contains(p), "{p} is a folder of the system");
        }
        for kept in f.mail_roots.iter().chain(f.backups) {
            assert!(!f.paths.contains(kept), "{kept} stays");
        }
        assert!(
            !f.paths.contains(&"/backup") && !f.paths.contains(&"/home/vmail"),
            "backups and mail stay"
        );
        assert!(
            !f.databases.iter().any(|db| db.contains("roundcube")),
            "webmail data stays"
        );
        for w in f.webmail {
            assert!(!f.paths.contains(w), "{w} waits until its data is carried");
        }
        for l in f.logs {
            assert!(l.contains("{domain}"), "{l} names one site's logs");
        }
        assert_eq!(
            f.cron_marks.is_empty(),
            panel == Panel::Generic,
            "{panel:?}"
        );
        for p in f.packages.iter().chain(f.package_sources) {
            assert!(
                !p.to_ascii_lowercase().contains("mariadb"),
                "{p}: the database server stays"
            );
        }
    }
    assert_eq!(facts(Panel::Cpanel).unmount, Some("/home/virtfs"));
    assert_eq!(facts(Panel::Plesk).mail_roots, ["/var/qmail/mailnames"]);
    assert_eq!(facts(Panel::Cyberpanel).mail_roots, ["/home/vmail"]);
    assert_eq!(facts(Panel::Plesk).backups, ["/var/lib/psa/dumps"]);
    assert_eq!(facts(Panel::Hestia).backups, ["/backup"]);
    assert_eq!(
        facts(Panel::Directadmin).backups,
        ["/home/admin/admin_backups"]
    );
}

/// A DirectAdmin server on AlmaLinux 9 whose servers CustomBuild compiled into the system's
/// folders, with a package's files among them, one account, an address of the panel's and a
/// MariaDB of a series the system does not offer.
fn directadmin_server() -> Fixture {
    let mut fx = Fixture::new();
    fx.file("/etc/os-release", "ID=almalinux\nVERSION_ID=9.4\n")
        .file("/usr/local/directadmin/directadmin", "")
        .file(
            "/usr/local/directadmin/conf/directadmin.conf",
            "servername=da.example.test\nns1=ns1.example.test\nns2=ns2.example.test\nadmindir=./data/admin\nusersdir=/srv/da/users/\n",
        )
        .file("/usr/local/directadmin/data/admin/admin.list", "admin\n")
        .file(
            "/usr/local/directadmin/data/admin/ip.list",
            "192.0.2.5\n192.0.2.6\n192.0.2.7\n",
        )
        .file(
            "/usr/local/directadmin/data/admin/ips/192.0.2.5",
            "netmask=255.255.255.0\nstatus=server\n",
        )
        .file(
            "/usr/local/directadmin/data/admin/ips/192.0.2.7",
            "add_to_device=no\nstatus=free\n",
        )
        .file("/etc/sysconfig/network-scripts/ifcfg-eth0", "IPADDR=192.0.2.5\nPREFIX=24\n")
        .file("/srv/da/users/admin/user.conf", "domain=example.test\nemail=admin@example.test\n")
        .file("/srv/da/users/helper/user.conf", "domain=\n")
        .file("/usr/local/php82/lib/php.ini", "upload_max_filesize = 32M\n")
        .file("/usr/local/php82/bin/php", "")
        .file("/root/.ssh/authorized_keys", "ssh-ed25519 placeholder\n")
        .file("/etc/passwd", "admin:x:1000:1000::/home/admin:/bin/bash\n")
        .file("/usr/sbin/httpd", "")
        .file("/usr/bin/apr-1-config", "")
        .file("/usr/sbin/exim-4.98-1", "")
        .file("/usr/sbin/nologin", "")
        .file("/usr/bin/rsync", "")
        .file("/usr/local/bin/composer", "")
        .file("/usr/local/installatron/etc/settings.ini", "")
        .file("/usr/local/mariadb-10.11.20-Ab12/bin/mariadb", "")
        .file("/usr/local/mariadb-10.11.20-Ab12/bin/mariadbd", "")
        .file("/etc/my.cnf.d/directadmin-infile.cnf", "[mysqld]\n")
        .file("/etc/systemd/system/mysqld.service", "")
        .file("/usr/local/directadmin/conf/my.cnf", "[client]\nuser=\"da_admin\"\n")
        .file("/var/spool/exim/input/1vAbCd-0000-H", "")
        .file("/var/spool/exim/input/a/1vAbCe-0000-H", "")
        .file("/var/spool/exim/input/a/1vAbCe-0000-D", "")
        .file("/etc/httpd/conf/httpd.conf", "")
        .file("/etc/httpd/conf.d/tool.conf", "")
        .file("/etc/exim.easy_spam_fighter/variables.conf", "")
        .file("/etc/systemd/system/directadmin.service", "")
        .file("/etc/systemd/system/httpd.service", "")
        .file("/etc/systemd/system/httpd.service.d/limits.conf", "")
        .file("/etc/systemd/system/php-fpm82.service", "")
        .file("/etc/systemd/system/php-isolated-fpm82@.socket", "")
        .file("/etc/systemd/system/redis@.service", "")
        .file(
            "/etc/systemd/system/queue.service",
            "[Service]\nExecStart=-/usr/local/php82/bin/php /srv/queue.php\n",
        )
        .file(
            "/etc/systemd/system/backup.service",
            "[Service]\nExecStart=/usr/bin/rsync -a /srv /mnt\n",
        )
        .dir("/home/admin");
    for (link, to) in [
        ("/usr/sbin/sendmail", "exim"),
        ("/usr/local/bin/php82", "../php82/bin/php"),
        ("/usr/bin/php", "/usr/local/bin/php82"),
        ("/usr/local/mysql", "mariadb-10.11.20-Ab12"),
        ("/usr/local/bin/mysql", "/usr/local/mysql/bin/mariadb"),
        ("/usr/bin/ld", "/etc/alternatives/ld"),
        ("/etc/systemd/system/lsws.service", "openlitespeed.service"),
    ] {
        std::os::unix::fs::symlink(to, fx.path(Path::new(link))).expect("link");
    }
    fx.answer(
        &["rpm", "-qa", "--qf", "[%{FILENAMES}\n]"],
        "/usr/local/bin\n/usr/sbin/nologin\n/usr/bin/rsync\n/etc/httpd/conf.d/tool.conf\n",
    )
    .answer(&["rpm", "-qa"], "da-exim\t4.98.1\t4096\n")
    .answer_with(&["systemctl", "list-units"], |args, _| {
        ok(match args.last().map(String::as_str) {
            Some("php-isolated-fpm82@*.socket") => {
                "php-isolated-fpm82@1000.socket loaded active listening PHP\n"
            }
            Some("redis@*.service") => "redis@admin.service loaded active running Redis\n",
            _ => "",
        })
    })
    .answer_with(&["mysql"], |args, _| {
        let statement = arg_after(args, "-e").unwrap_or("");
        if statement.starts_with("SELECT @@version") {
            ok("10.11.20-MariaDB\t/usr/local/mariadb-10.11.20-Ab12/\t/var/lib/mysql/\t/run/mysql/mysql.sock\n")
        } else if statement.contains("SYSTEM_VARIABLES") {
            ok("LOCAL_INFILE\tCONFIG\tOFF\nSQL_MODE\tCOMPILE-TIME\tSTRICT_TRANS_TABLES\n")
        } else {
            ok("")
        }
    })
    .answer(&["dnf", "-q"], "10.5.29\n").answer(&["rpm", "-qf"], "AlmaLinux\n")
    .answer(&["rpm", "-e", "--test"], "")
    .answer(&["curl"], "")
    .answer(&["directadmin", "version"], "DirectAdmin 1.718 0a1b2c\n")
    .answer(
        &["ip", "-j", "address", "show"],
        r#"[{"ifname":"eth0","addr_info":[{"local":"192.0.2.5","prefixlen":24},{"local":"192.0.2.6","prefixlen":24},{"local":"192.0.2.7","prefixlen":24}]}]"#,
    );
    let admin = serde_json::json!({
        "plan": {"sourceUsername": "admin", "account": {"username": "admin"}, "domains": []},
        "unmapped": [],
        "adopt": {"home": "/home/admin"}
    });
    reader(&mut fx, vec![("admin", admin.to_string())]);
    fx
}

#[test]
fn a_directadmin_plan_moves_what_was_compiled_and_nothing_a_package_brought() {
    let fx = directadmin_server();
    let d = detect(&fx).expect("detect");
    assert_eq!(
        (d.panel, d.panel_version.as_deref(), &d.stack.php[..]),
        (Panel::Directadmin, Some("1.718"), &["8.2".to_owned()][..])
    );
    let plan = plan(&fx, &d, &with_mariadb(), &[]).expect("plan");
    assert!(plan.refusals.is_empty(), "{:?}", plan.refusals);
    let mut paths: Vec<&str> = plan
        .retired
        .paths
        .iter()
        .filter_map(|p| p.to_str())
        .collect();
    paths.sort_unstable();
    assert_eq!(
        paths,
        [
            "/etc/exim.easy_spam_fighter",
            "/etc/httpd/conf",
            "/etc/my.cnf.d/directadmin-infile.cnf",
            "/etc/systemd/system/directadmin.service",
            "/etc/systemd/system/httpd.service",
            "/etc/systemd/system/httpd.service.d",
            "/etc/systemd/system/mysqld.service",
            "/etc/systemd/system/php-fpm82.service",
            "/etc/systemd/system/php-isolated-fpm82@.socket",
            "/etc/systemd/system/redis@.service",
            "/usr/bin/apr-1-config",
            "/usr/bin/php",
            "/usr/local/bin/mysql",
            "/usr/local/bin/php82",
            "/usr/local/directadmin",
            "/usr/local/mariadb-10.11.20-Ab12",
            "/usr/local/mysql",
            "/usr/local/php82",
            "/usr/sbin/exim-4.98-1",
            "/usr/sbin/httpd",
            "/usr/sbin/sendmail",
            "/var/spool/exim",
        ],
        "a package's file in /etc/httpd stays, and so do the administrator's program and services"
    );
    assert_eq!(
        plan.retired.units,
        [
            "directadmin.service",
            "php-fpm82.service",
            "php-isolated-fpm82@1000.socket",
            "redis@admin.service"
        ],
        "the web and database servers' units stop as every panel's do; an account's by its instance"
    );
    assert!(
        plan.retired.packages.iter().any(|p| p == "da-exim"),
        "the way back brings DirectAdmin's own mail server: {:?}",
        plan.retired.packages
    );
    let said = |code: &str| {
        plan.notices
            .iter()
            .find(|n| n.code == code)
            .map(|n| n.message.as_str())
            .unwrap_or_else(|| panic!("{code} in {:?}", plan.notices))
    };
    assert!(
        said("programs-without-package")
            .ends_with(": /usr/local/bin/composer, /usr/local/installatron")
    );
    assert!(said("account-without-domain").starts_with("helper has no domain"));
    assert!(said("service-loses-program").contains("queue.service"));
    assert!(said("account-redis-ends").contains("of 1 accounts"));
    assert!(said("addresses-kept").contains(": 192.0.2.6;"));
    assert!(said("mail-waits").starts_with("2 messages"));
    let replaced = said("database-server-replaced");
    assert!(
        replaced.contains("MariaDB's own package repository") && replaced.contains("stay where"),
        "{replaced}"
    );
    assert_eq!(plan.addresses.len(), 1, "{:?}", plan.addresses);
    assert_eq!(
        (
            plan.server.hostname.as_deref(),
            plan.server.admin_email.as_deref(),
            plan.server.upload_mb
        ),
        (
            Some("da.example.test"),
            Some("admin@example.test"),
            Some(32)
        )
    );
    assert_reads(&fx.calls());
}

#[test]
fn directadmin_database_overrides_leave_distribution_and_local_settings_in_place() {
    let mut fx = directadmin_server();
    let socket = "/etc/mysql/conf.d/directadmin-socket.cnf";
    let infile = "/etc/mysql/mariadb.conf.d/directadmin-infile.cnf";
    let owned = "/etc/mysql/conf.d/directadmin-package.cnf";
    let local = "/etc/mysql/conf.d/local.cnf";
    let dir = "/etc/mysql/conf.d/directadmin-folder.cnf";
    let link = "/etc/mysql/conf.d/directadmin-link.cnf";
    fx.file("/etc/os-release", "ID=ubuntu\nVERSION_ID=24.04\n")
        .file(socket, "[client]\nsocket=/var/lib/mysql/mysql.sock\n")
        .file(infile, "[mysqld]\nlocal-infile=0\n")
        .file(owned, "[client]\n")
        .file(local, "[mysqld]\n")
        .dir(dir);
    std::os::unix::fs::symlink("local.cnf", fx.path(Path::new(link))).unwrap();
    fx.answer(
        &["dpkg-query", "-W", "-f=${db-fsys:Files}"],
        &format!("{owned}\n/usr/bin/rsync\n"),
    );
    let detection = detect(&fx).unwrap();
    let packager = Packager::of(&detection.os.id).unwrap();
    assert_eq!(packager, Packager::Apt);
    let built = detection.built_database.as_ref().unwrap();
    for (db, replaced) in [(Some(built), true), (None, false)] {
        let mut retired = Retired::default();
        directadmin::built(&fx, packager, db, &mut retired, &mut Vec::new()).unwrap();
        for path in [socket, infile, owned, local, dir, link] {
            assert_eq!(
                retired.paths.contains(&PathBuf::from(path)),
                replaced && [socket, infile].contains(&path),
                "{path}"
            );
        }
    }
    assert_reads(&fx.calls());
}

#[test]
fn directadmin_refuses_to_replace_an_existing_database_settings_file() {
    let fx = directadmin_server();
    let settings = built::settings_file(Packager::Dnf);
    fx.file(settings, "[mysqld]\n");
    let d = detect(&fx).unwrap();
    let plan = plan(&fx, &d, &with_mariadb(), &[]).unwrap();
    assert!(
        plan.refusals
            .iter()
            .any(|r| r.subject.as_deref() == Some(settings) && r.code == "panel-shape-unsupported")
    );
    assert_reads(&fx.calls());
}

#[test]
fn directadmin_never_collects_database_settings_through_a_linked_folder() {
    let fx = directadmin_server();
    fx.file("/srv/mysql/conf.d/directadmin-socket.cnf", "[client]\n");
    std::os::unix::fs::symlink("../srv/mysql", fx.path(Path::new("/etc/mysql"))).unwrap();
    let d = detect(&fx).unwrap();
    let plan = plan(&fx, &d, &with_mariadb(), &[]).unwrap();
    assert!(plan.refusals.iter().any(|r| r.code == "panel-shape-unsupported" && r.message.contains("/etc/mysql/conf.d")));
    assert!(
        !plan
            .retired
            .paths
            .iter()
            .any(|path| path.starts_with("/etc/mysql"))
    );
    assert_reads(&fx.calls());
}

#[test]
fn the_servers_own_address_is_kept_when_only_directadmin_gives_it() {
    let fx = directadmin_server();
    let kept = || {
        let all = super::directadmin::addresses(&fx).expect("addresses");
        all.iter().map(ToString::to_string).collect::<Vec<_>>()
    };
    assert_eq!(kept(), ["192.0.2.6"]);
    let settings = Path::new("/etc/sysconfig/network-scripts/ifcfg-eth0");
    std::fs::remove_file(fx.path(settings)).expect("remove the settings");
    assert_eq!(kept(), ["192.0.2.5", "192.0.2.6"]);
}

/// The options of a run on a server whose database server goes with the panel.
fn with_mariadb() -> Vec<String> {
    let mut args = named();
    args.push("--with-mariadb".to_owned());
    args
}

#[test]
fn a_database_directadmin_compiled_is_refused_where_no_package_can_take_it() {
    let refused = |change: &dyn Fn(&mut Fixture), args: &[String]| -> Vec<(String, String)> {
        let mut fx = directadmin_server();
        change(&mut fx);
        let d = detect(&fx).expect("detect");
        let refusals = plan(&fx, &d, args, &[]).expect("plan").refusals;
        refusals.into_iter().map(|n| (n.code, n.message)).collect()
    };
    let one = |found: Vec<(String, String)>, code: &str, words: &str| {
        assert!(
            found.len() == 1 && found[0].0 == code && found[0].1.contains(words),
            "{code}: {found:?}"
        );
    };
    let same = |_: &mut Fixture| {};
    one(
        refused(&same, &named()),
        "panel-shape-unsupported",
        "--with-mariadb",
    );
    let args = with_mariadb();
    let silent = |fx: &mut Fixture| {
        fx.first(
            &["mysql"],
            Output {
                status: 1,
                ..Output::default()
            },
        )
    };
    one(
        refused(&silent, &args),
        "panel-shape-unsupported",
        "did not answer",
    );
    let linked = |fx: &mut Fixture| {
        let link = fx.dir("/data/mysql").path(Path::new("/var/lib/mysql"));
        std::fs::create_dir_all(link.parent().expect("a folder")).expect("make /var/lib");
        std::os::unix::fs::symlink("/data/mysql", link).expect("link");
    };
    one(
        refused(&linked, &args),
        "panel-shape-unsupported",
        "/var/lib/mysql itself",
    );
    let nowhere = |fx: &mut Fixture| {
        fx.first(
            &["curl"],
            Output {
                status: 22,
                ..Output::default()
            },
        )
    };
    one(
        refused(&nowhere, &args),
        "database-series-differs",
        "MariaDB 10.11",
    );
}

#[test]
fn an_openlitespeed_that_is_no_package_goes_whatever_engine_xpanel_runs() {
    let fx = directadmin_server();
    fx.file("/usr/local/lsws/bin/lswsctrl", "")
        .file("/etc/systemd/system/openlitespeed.service", "");
    let d = detect(&fx).expect("detect");
    let mut installer = with_mariadb();
    installer.push("--engine=openlitespeed".to_owned());
    let retired = plan(&fx, &d, &installer, &[]).expect("plan").retired;
    for path in [
        "/usr/local/lsws",
        "/etc/systemd/system/openlitespeed.service",
    ] {
        assert!(retired.paths.contains(&path.into()), "{path}");
    }
    assert!(retired.units.contains(&"openlitespeed.service".to_owned()));
}

#[test]
fn a_cpanel_plan_keeps_the_addresses_cpanel_adds_at_each_start() {
    let mut fx = cpanel_server();
    fx.file("/etc/ips", "192.0.2.6:255.255.255.0:192.0.2.255\n");
    fx.answer(
        &["ip", "-j", "address", "show"],
        r#"[{"ifname":"eth0","addr_info":[{"local":"192.0.2.5","prefixlen":24},{"local":"192.0.2.6","prefixlen":24}]}]"#,
    );
    let d = detect(&fx).expect("detect");
    let kept = plan(&fx, &d, &named(), &[]).expect("plan").addresses;
    assert_eq!(kept.len(), 1, "not the server's own: {kept:?}");
    assert_eq!(kept[0].address.to_string(), "192.0.2.6");
}

#[test]
fn the_server_settings_come_from_the_old_panel_and_a_value_it_did_not_give_gets_a_default() {
    let fx = Fixture::new();
    fx.file("/usr/local/hestia/conf/hestia.conf", "ROOT_USER='hadmin'\n")
        .file(
            "/usr/local/hestia/data/users/hadmin/user.conf",
            "NS='ns1.example.test,ns2.example.test'\nCONTACT='admin@example.test'\n",
        )
        .file("/etc/hostname", "panel.example.test\n")
        .file(
            "/etc/nginx/nginx.conf",
            "http {\n\tclient_max_body_size            1024m;\n}\n",
        )
        .file(
            "/etc/nginx/conf.d/domains/a.test.conf",
            "# client_max_body_size 9g;\n",
        )
        .file(
            "/etc/php/8.5/fpm/php.ini",
            "upload_max_filesize = 100M\npost_max_size = 100M\n",
        )
        .file(
            "/etc/php/8.5/fpm/pool.d/a.test.conf",
            "php_admin_value[upload_max_filesize] = 512M\n",
        );
    let mut notices = Vec::new();
    let read = settings::read(&fx, Panel::Hestia, &[], &[], &mut notices);
    assert!(notices.is_empty(), "{notices:?}");
    // The largest anywhere: nginx's 1024 MiB over PHP's 100 MiB and a pool's 512 MiB.
    assert_eq!(
        read,
        ServerFacts {
            hostname: Some("panel.example.test".into()),
            nameservers: Some(vec!["ns1.example.test".into(), "ns2.example.test".into()]),
            admin_email: Some("admin@example.test".into()),
            upload_mb: Some(1024),
            ..ServerFacts::default()
        }
    );

    // A limit that is off gives xPanel's largest, and says so.
    fx.file("/etc/nginx/conf.d/upload.conf", "client_max_body_size 0;\n");
    let mut notices = Vec::new();
    let read = settings::read(&fx, Panel::Hestia, &[], &[], &mut notices);
    assert_eq!(read.upload_mb, Some(xpanel_core::validation::MAX_UPLOAD_MB));
    assert_eq!(notices[0].code, "upload-limit-off");
    assert_eq!(
        notices[0].subject.as_deref(),
        Some("/etc/nginx/conf.d/upload.conf")
    );

    // A Plesk that does not answer gives none of the three, and the host name here is no domain
    // name: the run's own name stands in, and the name servers most zones here name.
    fx.file("/etc/hostname", "bad host\n");
    let given = ["--management-hostname=panel.example.test".to_owned()];
    let zone = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
    let zones = [
        zone(&["ns1.old.test."]),
        zone(&["ns1.example.test.", "ns2.example.test."]),
        zone(&["not a name", "ns2.example.test."]),
        zone(&["ns1.example.test.", "ns2.example.test."]),
    ];
    let mut notices = Vec::new();
    let read = settings::read(&fx, Panel::Plesk, &given, &zones, &mut notices);
    let said: Vec<(&str, Option<&str>)> = notices
        .iter()
        .map(|n| (n.message.as_str(), n.subject.as_deref()))
        .collect();
    let on = "which you can change in xPanel's server settings";
    let expected = [
        (
            format!(
                "the host name Plesk gave is not one xPanel takes: the run goes on with panel.example.test, {on}"
            ),
            "host name",
        ),
        (
            format!(
                "Plesk gave no nameservers: the run goes on with ns1.example.test / ns2.example.test, {on}"
            ),
            "nameservers",
        ),
        (
            format!(
                "Plesk gave no administrator's email: the run goes on with root@panel.example.test, {on}"
            ),
            "administrator's email",
        ),
    ];
    let expected: Vec<(&str, Option<&str>)> = expected
        .iter()
        .map(|(m, s)| (m.as_str(), Some(*s)))
        .collect();
    assert_eq!(said[..3], expected[..]);
    assert_eq!(read.hostname.as_deref(), Some("panel.example.test"));
    assert_eq!(read.admin_email.as_deref(), Some("root@panel.example.test"));

    // With no zone here either, the names are the server's own.
    let read = settings::read(&fx, Panel::Plesk, &given, &[], &mut Vec::new());
    assert_eq!(
        (read.nameservers, read.admin_email),
        (
            Some(zone(&["ns1.panel.example.test", "ns2.panel.example.test"])),
            Some("root@panel.example.test".to_owned())
        )
    );
}

#[test]
fn the_largest_upload_of_directadmin_may_be_one_an_account_was_given() {
    let fx = Fixture::new();
    fx.file(
        "/usr/local/directadmin/conf/directadmin.conf",
        "usersdir=/srv/da/users\n",
    )
    .file(
        "/usr/local/php83/lib/php.ini",
        "upload_max_filesize = 64M\n",
    )
    .file(
        "/srv/da/users/fred/php/php-fpm83.conf",
        "[fred]\nphp_admin_value[upload_max_filesize] = 77M\n",
    );
    let read = |fx: &Fixture, panel| settings::read(fx, panel, &[], &[], &mut Vec::new()).upload_mb;
    assert_eq!(read(&fx, Panel::Directadmin), Some(77));
    fx.file(
        "/srv/da/users/fred/domains/fred.test.php.ini",
        "upload_max_filesize=90M\n",
    );
    assert_eq!(read(&fx, Panel::Directadmin), Some(90));
    assert_eq!(
        read(&fx, Panel::Generic),
        Some(64),
        "another panel's records"
    );
    fx.file(
        "/opt/plesk/php/8.4/etc/php.ini",
        "upload_max_filesize = 70M\n",
    );
    assert_eq!(read(&fx, Panel::Plesk), Some(70));
}

#[test]
fn plesk_and_cyberpanel_give_their_host_name_nameservers_and_administrator() {
    let mut fx = Fixture::new();
    fx.file("/etc/hostname", "server.example.test\n")
        .file("/etc/php/8.3/fpm/php.ini", "upload_max_filesize = 32M\n");
    let names = std::rc::Rc::new(std::cell::RefCell::new("ns1.<domain>.\nns2.<domain>.\n"));
    let template = names.clone();
    fx.answer_with(&["plesk", "db"], move |call, _| {
        let statement = call.last().map_or("", String::as_str);
        let rows = if statement.contains("FullHostName") {
            "plesk.example.test\n"
        } else if statement.contains("dns_recs_t") {
            *template.borrow()
        } else {
            "admin@example.test\n"
        };
        Output {
            stdout: rows.as_bytes().to_vec(),
            ..Output::default()
        }
    })
    .answer(&["mariadb"], "root@example.test\n");
    let read = |fx: &Fixture, panel| {
        let mut notices = Vec::new();
        let facts = settings::read(fx, panel, &[], &[], &mut notices);
        let left: Vec<String> = notices.into_iter().filter_map(|n| n.subject).collect();
        (facts, left)
    };
    // The template as Plesk sets it names no server.
    let (facts, left) = read(&fx, Panel::Plesk);
    assert_eq!(facts.hostname.as_deref(), Some("plesk.example.test"));
    assert_eq!(facts.admin_email.as_deref(), Some("admin@example.test"));
    assert_eq!(left, ["nameservers"]);
    *names.borrow_mut() = "ns1.example.test.\nns2.example.test.\n";
    let given = Some(vec![
        "ns1.example.test".to_owned(),
        "ns2.example.test".to_owned(),
    ]);
    let (facts, left) = read(&fx, Panel::Plesk);
    assert_eq!((facts.nameservers, left), (given.clone(), Vec::new()));

    assert_eq!(read(&fx, Panel::Cyberpanel).1, ["nameservers"]);
    fx.file(
        "/home/cyberpanel/defaultNameservers",
        "ns1.example.test\nns2.example.test",
    );
    let (facts, left) = read(&fx, Panel::Cyberpanel);
    assert_eq!((facts.nameservers, left), (given, Vec::new()));
    assert_eq!(facts.hostname.as_deref(), Some("server.example.test"));
    assert_eq!(facts.admin_email.as_deref(), Some("root@example.test"));
    assert_reads(&fx.calls());
}

#[test]
fn every_panel_names_units_the_run_can_stop() {
    for panel in [
        Panel::Hestia,
        Panel::Cpanel,
        Panel::Plesk,
        Panel::Cyberpanel,
        Panel::Directadmin,
    ] {
        let f = facts(panel);
        for unit in f.monitor_units.iter().copied().chain(f.named_units()) {
            assert!(
                crate::inplace::system::valid_unit(unit).is_ok(),
                "{panel:?} {unit}"
            );
        }
    }
    let cpanel: Vec<&str> = facts(Panel::Cpanel).named_units().collect();
    assert!(cpanel.contains(&"cpanel") && !cpanel.contains(&"ea-php*-php-fpm"));
}

#[test]
fn the_panels_exclusions_leave_dnfs_settings_and_the_administrators_stay() {
    let left = |line: &str| cpanel::without_exclusions(&format!("[main]\n{line}\nbest=True\n"));
    assert_eq!(
        left("exclude=bind-chroot dovecot* exim* filesystem p0f php* proftpd* pure-ftpd*")
            .as_deref(),
        Some("[main]\nbest=True\n")
    );
    assert_eq!(
        left("excludepkgs = php*, kernel*,dovecot*").as_deref(),
        Some("[main]\nexcludepkgs=kernel*\nbest=True\n")
    );
    assert_eq!(
        left("exclude=MariaDB-server* apache* bind-chroot* dovecot* exim* httpd* mariadb-server* mod_* mysql-community-server* mysql-server* nginx* php* proftpd* pure-ftpd* sendmail* vsftpd")
            .as_deref(),
        Some("[main]\nbest=True\n"),
        "DirectAdmin's"
    );
    assert_eq!(
        left("exclude=httpd nginx php mysql mairadb python-psutil python2-psutil kernel")
            .as_deref(),
        Some("[main]\nexclude=kernel\nbest=True\n"),
        "aaPanel's"
    );
    assert_eq!(left("exclude=kernel*"), None);
    assert_eq!(left("gpgcheck=1"), None);
}

#[test]
fn shell_patterns_match_as_the_package_tools_do() {
    assert!(glob_match("php[0-9]*", "php82-fpm"));
    assert!(!glob_match("php[0-9]*", "php-fpm"));
    assert!(glob_match("ea-*", "ea-apache24"));
    assert!(glob_match("*", ""));
    assert!(glob_match("initialize_*_plugin", "initialize_wp_plugin"));
    assert!(!glob_match("cpanel", "cpanel-x"));
    assert!(glob_match("[a-c]x", "bx") && !glob_match("[a-c]x", "dx"));
}

#[test]
fn untrusted_names_and_paths_are_checked() {
    assert!(valid_user("bob") && valid_user("web.user-1"));
    assert!(
        !valid_user("") && !valid_user("-x") && !valid_user("a/b") && !valid_user(&"a".repeat(33))
    );
    assert!(valid_package("Gold Plan") && !valid_package("a|b"));
    assert!(safe_path(Path::new("/home/bob")));
    assert!(!safe_path(Path::new("home/bob")));
    assert!(!safe_path(Path::new("/home/../etc")) && !safe_path(Path::new("/home/./x")));
    assert!(!safe_path(Path::new("/home/a\nb")));
    assert!(valid_address("a@b.test") && !valid_address("a b@c.test") && !valid_address("a@../x"));
    assert_eq!(
        key_values("A='1'\n# c=2\nb = \"3\"\nbad key=4\n"),
        [
            ("A".to_owned(), "1".to_owned()),
            ("b".to_owned(), "3".to_owned())
        ]
    );
    assert_eq!(shell_of("/bin/bash"), "full");
    assert_eq!(shell_of("/usr/local/cpanel/bin/jailshell"), "jailed");
    assert_eq!(shell_of("/sbin/nologin"), "none");
}

#[test]
fn listening_programs_are_read_from_ss() {
    let found = parse_ports(
        "State Recv-Q Send-Q Local Address:Port Peer Address:Port Process\nLISTEN 0 4096 *:443 *:* users:((\"nginx\",pid=1,fd=6),(\"nginx\",pid=2,fd=6))\nLISTEN 0 10 [::1]:53 [::]:*\nLISTEN 0 10 0.0.0.0:8080 0.0.0.0:* users:((\"x\",pid=3,fd=1))\nLISTEN 0      45       0.0.0.0:2083  0.0.0.0:* users:((\"cpsrvd (SSL\",pid=1196,fd=5))\n",
    );
    let found: Vec<(u16, &str)> = found.iter().map(|p| (p.port, p.program.as_str())).collect();
    assert_eq!(
        found,
        [(53, "unknown"), (443, "nginx"), (2083, "cpsrvd")],
        "cPanel's daemon names itself `cpsrvd (SSL) - `, which ss prints as `cpsrvd (SSL`"
    );
}

/// A panel whose lists name everything still loses no mail, backup, database server or source.
#[test]
fn what_is_retired_never_holds_mail_backups_or_the_database_server() {
    const ALL: PanelFacts = PanelFacts {
        panel: Panel::Plesk,
        markers: &[],
        version_file: None,
        monitor_units: &[],
        units: &["*"],
        packages: &["*"],
        package_sources: &["/etc/apt/sources.list.d/*"],
        paths: &["/var/qmail", "/var/lib/psa"],
        system_users: &[],
        databases: &[],
        mail_roots: &["/var/qmail/mailnames"],
        backups: &["/var/lib/psa/dumps"],
        logs: &[],
        webmail: &[],
        unmount: None,
        settings: &[],
        cron_marks: &[],
        measured: None,
    };
    let mut fx = Fixture::new();
    fx.answer(&["dpkg-query"], " /etc/exim4/exim4.conf 0\n /etc/cron.daily/50plesk-daily 0\n /etc/apt/sources.list.d/plesk.list 0 obsolete\n /etc/gone 0\n /usr/share/psa/x 0\n");
    fx.file("/etc/exim4/exim4.conf", "")
        .file("/etc/cron.daily/50plesk-daily", "")
        .file("/etc/postfix/main.cf", "")
        .file("/etc/postfix/sasl/x", "");
    fx.file("/var/qmail/control/me", "")
        .file("/var/qmail/bin/qmail-send", "")
        .file("/var/qmail/mailnames/shop.test/info/Maildir/cur/1", "")
        .file("/var/lib/psa/dumps/clients/a/backup.tar", "")
        .file("/var/lib/psa/tmp/x", "")
        .file("/etc/apt/sources.list.d/plesk.list", "")
        .file(
            "/etc/apt/sources.list.d/mariadb.sources",
            "URIs: https://deb.mariadb.org/10.11/ubuntu\n",
        )
        .file("/lib/systemd/system/psa.service", "")
        .file("/lib/systemd/system/dovecot.service", "")
        .file("/lib/systemd/system/mariadb.service", "")
        .file("/lib/systemd/system/plesk-php83-fpm.service", "");
    let installed: Vec<Installed> = [
        "mariadb-server",
        "MariaDB-client",
        "galera-4",
        "plesk-dovecot",
        "postfix",
        "psa",
        "exim4",
    ]
    .into_iter()
    .map(|n| Installed {
        name: n.to_owned(),
        version: "1".to_owned(),
        bytes: 0,
    })
    .collect();
    let database = LiveDatabase {
        version: None,
        datadir: None,
        plugins: BTreeMap::new(),
        users_shut: false,
    };
    let keep = Keep {
        paths: kept_paths(&ALL, &[], &database),
        logs: Vec::new(),
        webmail: Vec::new(),
        database_source: Some(Path::new("/etc/apt/sources.list.d/mariadb.sources")),
        openlitespeed: false,
    };
    let mut refusals = Vec::new();
    let r = retired(&fx, &ALL, true, &installed, &database, &keep, &mut refusals).expect("retired");
    assert!(refusals.is_empty(), "{refusals:?}");
    assert_eq!(
        r.packages,
        ["exim4", "plesk-dovecot", "postfix", "psa"],
        "MariaDB stays"
    );
    assert_eq!(
        r.package_sources,
        [PathBuf::from("/etc/apt/sources.list.d/plesk.list")]
    );
    assert_eq!(
        r.units,
        ["plesk-php83-fpm.service", "psa.service"],
        "names xPanel runs stay"
    );
    let mut paths = r.paths.clone();
    paths.sort();
    assert_eq!(
        paths,
        [
            "/etc/cron.daily/50plesk-daily",
            "/etc/exim4",
            "/etc/postfix/main.cf",
            "/var/lib/psa/tmp",
            "/var/qmail/bin",
            "/var/qmail/control"
        ]
        .map(PathBuf::from),
        "the folders around the mail root and the backups go, never they, and the packages' own settings with them"
    );
}

#[test]
fn a_disk_of_homes_that_xpanel_keeps_no_account_on_is_refused_once_by_name() {
    let mounts = ["/", "/www", "/home2"].map(PathBuf::from);
    let on = |homes: &[&str]| {
        let accounts: Vec<Account> = (homes.iter())
            .map(|home| {
                let mut a = account("bob");
                a.home = PathBuf::from(home);
                a.home_base = home_base(&mounts, Path::new(home));
                a
            })
            .collect();
        let mut out = Vec::new();
        let retired = Retired::default();
        pair_refusals(
            &mounts,
            facts(Panel::Aapanel),
            &accounts,
            &retired,
            &mut out,
        );
        out
    };
    let said = on(&["/www/wwwroot/shop.test", "/www/wwwroot/post.test"]);
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(said[0].code, "home-disk-unsupported");
    assert_eq!(said[0].subject.as_deref(), Some("/www"));
    assert!(
        said[0]
            .message
            .contains("mounted at /www, and /home does not")
    );
    assert!(on(&["/home/bob", "/home2/bob"]).is_empty());
}

#[test]
fn a_home_stays_on_its_own_filesystem_and_backups_are_named_by_their_account() {
    let mounts = [PathBuf::from("/"), PathBuf::from("/var/www")];
    assert_eq!(
        home_base(&mounts, Path::new("/var/www/vhosts/shop.test")),
        Some(PathBuf::from("/var/www/vhosts"))
    );
    assert_eq!(home_base(&mounts, Path::new("/home/shop.test")), None);
    assert_eq!(
        home_base(
            &[PathBuf::from("/")],
            Path::new("/var/www/vhosts/shop.test")
        ),
        None
    );
    for (name, named) in [
        ("bob.2026-12-01_05-10-32.tar", true),
        ("bob.tar.gz", true),
        ("user.admin.bob.tar.zst", true),
        ("backup-12.1.2026_10-00-00_bob.tar.gz", true),
        ("shop.test", true),
        ("bobby.tar", false),
        ("carol.tar", false),
        ("carol_bob.tar", false),
        ("bob.notes.tar", false),
        ("user.admin.carol.bob.tar.gz", false),
        ("notes.txt", false),
    ] {
        assert_eq!(names_account(name, "bob", &["shop.test"]), named, "{name}");
    }
    assert!(is_archive("x.tar.zst") && !is_archive("x.txt"));

    let fx = Fixture::new();
    fx.file("/home/bob/backups/site.tar.gz", "")
        .file("/srv/other/carol.tar", "")
        .file("/home/bob/backup-1.1.2026_00-00-00_bob.tar.gz", "");
    let root = fx.root_path();
    std::os::unix::fs::symlink(root.join("srv/other"), root.join("home/bob/backup")).expect("link");
    std::os::unix::fs::symlink(
        root.join("srv/other/carol.tar"),
        root.join("home/bob/old.tar"),
    )
    .expect("link");
    let bob = account("bob");
    assert_eq!(
        backups_of(&fx, facts(Panel::Generic), &bob),
        [
            PathBuf::from("/home/bob/backup-1.1.2026_00-00-00_bob.tar.gz"),
            PathBuf::from("/home/bob/backups/site.tar.gz")
        ],
        "a link in the home is never followed nor taken for an archive"
    );
}

/// Plesk's web logs lie in `system/<domain>/logs` outside the home: they are renamed into the
/// account first, and only then is the folder retired, as the webmail is once its data is carried.
#[test]
fn hestia_s_own_web_server_files_are_retired_and_the_web_servers_folders_stay() {
    let f = facts(Panel::Hestia);
    let fx = Fixture::new();
    fx.file("/usr/local/hestia/conf/hestia.conf", "VERSION='1.10.11'\n")
        .file(
            "/etc/nginx/conf.d/192.0.2.11.conf",
            "ssl_certificate /usr/local/hestia/ssl/certificate.crt;\n",
        )
        .file("/etc/nginx/conf.d/domains/a.test.conf", "")
        .file("/etc/nginx/conf.d/main/status.conf", "")
        .file("/etc/nginx/nginx.conf", "")
        .file("/etc/apache2/conf.d/hestia-event.conf", "")
        .file("/etc/apache2/mods-available/hestia-status.load", "")
        .file("/etc/apache2/mods-enabled/hestia-status.load", "")
        .file("/etc/apache2/mods-available/ssl.load", "")
        .file("/etc/apache2/apache2.conf", "")
        .file("/var/spool/cron/crontabs/hestiaweb", "")
        .file("/var/spool/cron/crontabs/root", "")
        .file("/usr/share/phpmyadmin/index.php", "")
        .file("/etc/php/8.3/fpm/pool.d/www.conf", "user = hestiamail\n")
        .file("/etc/php/8.5/fpm/pool.d/a.test.conf", "user = a-b\n")
        .file("/etc/php/8.5/fpm/php-fpm.conf", "")
        .file("/var/lib/hestiamail/sessions/s", "")
        .file(
            r"/etc/systemd/system/srv-jail-a\x2db-home-a\x2db.mount",
            "[Mount]\nWhat=/home/a-b\nWhere=/srv/jail/a-b/home/a-b\n",
        )
        .file(
            "/etc/systemd/system/srv-data.mount",
            "[Mount]\nWhat=/dev/sdb1\nWhere=/srv/data\n",
        )
        .dir("/srv/jail/a-b/home/a-b");
    let database = LiveDatabase {
        version: None,
        datadir: None,
        plugins: BTreeMap::new(),
        users_shut: false,
    };
    let keep = Keep {
        paths: Vec::new(),
        logs: Vec::new(),
        webmail: Vec::new(),
        database_source: None,
        openlitespeed: false,
    };
    let mut refusals = Vec::new();
    let r = retired(&fx, f, true, &[], &database, &keep, &mut refusals).expect("retired");
    assert!(refusals.is_empty(), "{refusals:?}");
    for p in [
        "/etc/nginx/conf.d/192.0.2.11.conf",
        "/etc/nginx/conf.d/domains",
        "/etc/nginx/conf.d/main",
        "/etc/apache2/conf.d",
        "/etc/apache2/mods-available/hestia-status.load",
        "/etc/apache2/mods-enabled/hestia-status.load",
        "/var/spool/cron/crontabs/hestiaweb",
        "/srv/jail",
        "/usr/share/phpmyadmin",
        "/etc/php/8.3/fpm/pool.d/www.conf",
        "/etc/php/8.5/fpm/pool.d/a.test.conf",
        "/var/lib/hestiamail",
    ] {
        assert!(r.paths.contains(&PathBuf::from(p)), "{p} is retired");
    }
    assert_eq!(r.units, [r"srv-jail-a\x2db-home-a\x2db.mount"]);
    let packaged = [Installed {
        name: "phpmyadmin".to_owned(),
        version: "4:5.1.1".to_owned(),
        bytes: 0,
    }];
    let r = retired(&fx, f, true, &packaged, &database, &keep, &mut refusals).expect("retired");
    let own = PathBuf::from("/usr/share/phpmyadmin");
    assert!(!r.paths.contains(&own), "the system's package owns it");
    // xPanel writes its own into these, and the web servers' own files stay.
    for p in [
        "/etc/nginx",
        "/etc/nginx/conf.d",
        "/etc/nginx/nginx.conf",
        "/etc/apache2/apache2.conf",
        "/etc/apache2/mods-available/ssl.load",
        "/etc/php/8.5/fpm/pool.d",
        "/etc/php/8.5/fpm/php-fpm.conf",
        "/var/spool/cron/crontabs/root",
    ] {
        assert!(!r.paths.contains(&PathBuf::from(p)), "{p} stays");
    }
}

/// What lies below the block without a `Match` of its own applied to the jailed accounts alone.
#[test]
fn hestias_sftp_block_ends_at_the_next_match() {
    let settings = "Port 22\n# Hestia SFTP Chroot\nMatch User sftp_dummy99,bob\n    ChrootDirectory /srv/jail/%u\n    ForceCommand internal-sftp -d /home/%u\nPasswordAuthentication yes\n# operators\nmatch Group ops\n    X11Forwarding no\n";
    assert_eq!(
        hestia::without_sftp_jail(settings).as_deref(),
        Some("Port 22\n# operators\nmatch Group ops\n    X11Forwarding no\n")
    );
    for none in ["Port 22\n", "# Hestia SFTP Chroot\n", ""] {
        assert_eq!(hestia::without_sftp_jail(none), None);
    }
}

/// logrotate fails for every log of the server, and cron skips a whole file, for one unknown login.
#[test]
fn files_of_the_server_that_name_a_login_that_leaves_are_set_aside_or_named() {
    let fx = Fixture::new();
    fx.file(
        "/etc/logrotate.d/weblogs",
        "/www/wwwlogs/*_log {\n  daily\n  su www www\n}\n",
    )
    .file(
        "/etc/logrotate.d/nginx",
        "/var/log/nginx/*.log {\n  create 0640 www-data adm\n}\n",
    )
    .file(
        "/etc/crontab",
        "SHELL=/bin/sh\n17 * * * * root run-parts /etc/cron.hourly\n",
    )
    .file(
        "/etc/cron.d/shop",
        "# 1 1 * * * www no\n@daily www /srv/shop/daily\n",
    )
    .file("/etc/cron.d/own", "5 5 * * * root echo www\n")
    .file("/etc/cron.d/panel", "* * * * * www /opt/panel/run\n");
    let leaving = BTreeSet::from(["www".to_owned()]);
    let (mut retired, mut notices) = (Retired::default(), Vec::new());
    retire_rotations(&fx, &leaving, &mut retired, &mut notices).expect("rotations");
    assert_eq!(retired.paths, [PathBuf::from("/etc/logrotate.d/weblogs")]);
    // The panel's own file goes with it, so it needs no other login.
    retired.paths.push("/etc/cron.d/panel".into());
    server_task_notices(&fx, &leaving, &retired, &mut notices).expect("tasks");
    let said: Vec<_> = notices
        .iter()
        .map(|n| (n.code.as_str(), &n.message))
        .collect();
    assert_eq!(said.len(), 2, "{said:?}");
    assert!(
        said[0].0 == "log-rotation-set-aside" && said[0].1.contains("/etc/logrotate.d/weblogs")
    );
    assert!(said[1].0 == "server-task-login" && said[1].1.starts_with("/etc/cron.d/shop "));
}

#[test]
fn a_folder_that_holds_web_logs_or_webmail_is_retired_after_them() {
    let f = facts(Panel::Plesk);
    let fx = Fixture::new();
    fx.file(
        "/var/www/vhosts/system/shop.test/logs/access_ssl_log",
        "GET /\n",
    )
    .file("/var/www/vhosts/system/shop.test/conf/nginx.conf", "")
    .file("/srv/elsewhere/logs/access_log", "")
    .dir("/var/www/vhosts/system/evil.test")
    .file("/usr/share/psa-roundcube/config/config.inc.php", "")
    .file("/usr/local/psa/version", "18.0.83\n")
    .file("/opt/psa/admin/x", "");
    std::os::unix::fs::symlink(
        fx.root_path().join("srv/elsewhere/logs"),
        fx.root_path().join("var/www/vhosts/system/evil.test/logs"),
    )
    .expect("link");
    let mut a = account("shop");
    a.home = PathBuf::from("/var/www/vhosts/shop.test");
    for name in ["shop.test", "evil.test", "none.test"] {
        a.domains.push(Domain {
            name: name.to_owned(),
            kind: "addon".to_owned(),
            parent: None,
            doc_root: None,
            wildcard: false,
            wildcard_doc_root: None,
            suspended: false,
            without_site: false,
            php: None,
            dkim_selector: None,
        });
    }
    let logs = logs_of(&fx, f, &a);
    assert_eq!(
        logs,
        [PathBuf::from("/var/www/vhosts/system/shop.test/logs")],
        "a link is never taken, and a site without logs has none"
    );
    let database = LiveDatabase {
        version: None,
        datadir: None,
        plugins: BTreeMap::new(),
        users_shut: false,
    };
    let webmail = existing(&fx, f.webmail.iter());
    let keep = Keep {
        paths: webmail.clone(),
        logs,
        webmail,
        database_source: None,
        openlitespeed: false,
    };
    let mut refusals = Vec::new();
    let r = retired(&fx, f, true, &[], &database, &keep, &mut refusals).expect("retired");
    assert!(refusals.is_empty(), "{refusals:?}");
    let deferred: Vec<(&Path, &str)> = r
        .deferred
        .iter()
        .map(|d| (d.path.as_path(), d.after.as_str()))
        .collect();
    assert_eq!(
        deferred,
        [
            (Path::new("/var/www/vhosts/system"), "log"),
            (Path::new("/usr/share/psa-roundcube"), "webmail")
        ]
    );
    for p in ["/usr/local/psa", "/opt/psa"] {
        assert!(
            r.paths.contains(&PathBuf::from(p)),
            "{p} is retired at once"
        );
    }
    assert!(
        !r.paths
            .iter()
            .any(|p| p.starts_with("/var/www/vhosts/system")
                || p.starts_with("/usr/share/psa-roundcube")),
        "{:?}",
        r.paths
    );

    let mut notices = Vec::new();
    let mounts = [PathBuf::from("/")];
    a.logs = keep.logs.clone();
    let adopted = adopted(
        &fx,
        &mounts,
        f,
        &[a],
        &[],
        &keep.webmail,
        &database,
        &mut notices,
    )
    .expect("adopted");
    let named: Vec<(&str, Option<&Path>)> = adopted
        .iter()
        .map(|i| (i.what.as_str(), i.path.as_deref()))
        .collect();
    for want in [
        (
            "web logs of shop, renamed into its logs before their folder is retired",
            Some(Path::new("/var/www/vhosts/system/shop.test/logs")),
        ),
        (
            "webmail of the old panel, kept until its data is carried",
            Some(Path::new("/usr/share/psa-roundcube")),
        ),
    ] {
        assert!(named.contains(&want), "{want:?} in {named:?}");
    }
    assert!(notices.is_empty(), "nothing stays where it is: {notices:?}");
}

/// With `--engine=openlitespeed` xPanel runs CyberPanel's web server, so it stays; the rest of
/// CyberPanel goes.
#[test]
fn openlitespeed_stays_when_xpanel_is_installed_to_run_it() {
    let installer = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<String>>();
    assert_eq!(engine(&installer(&[])), "apache");
    assert_eq!(
        engine(&installer(&[
            "--with-mail",
            "--engine=nginx",
            "--engine=openlitespeed"
        ])),
        "openlitespeed",
        "the last one counts, as the installer reads it"
    );
    let f = facts(Panel::Cyberpanel);
    let fx = Fixture::new();
    fx.file("/usr/local/lsws/conf/httpd_config.conf", "")
        .file("/usr/local/CyberCP/version.txt", "")
        .file("/etc/systemd/system/lsws.service", "")
        .file("/etc/systemd/system/lscpd.service", "")
        .file("/etc/yum.repos.d/litespeed.repo", "")
        .file(
            "/etc/passwd",
            "lsadm:x:998:998::/:/sbin/nologin\ncyberpanel:x:997:997::/home/cyberpanel:/bin/bash\n",
        );
    let installed: Vec<Installed> = ["openlitespeed", "lsphp81", "lsphp81-common", "firewalld"]
        .into_iter()
        .map(|n| Installed {
            name: n.to_owned(),
            version: "1".to_owned(),
            bytes: 0,
        })
        .collect();
    fx.dir("/var/lib/mysql/cyberpanel");
    let database = LiveDatabase {
        version: None,
        datadir: Some(PathBuf::from("/var/lib/mysql")),
        plugins: BTreeMap::new(),
        users_shut: false,
    };
    let run = |openlitespeed| {
        let keep = Keep {
            paths: Vec::new(),
            logs: Vec::new(),
            webmail: Vec::new(),
            database_source: None,
            openlitespeed,
        };
        let mut refusals = Vec::new();
        let r =
            retired(&fx, f, false, &installed, &database, &keep, &mut refusals).expect("retired");
        assert!(refusals.is_empty(), "{refusals:?}");
        r
    };
    let all = run(false);
    assert_eq!(
        all.packages,
        ["firewalld", "lsphp81", "lsphp81-common", "openlitespeed"]
    );
    assert_eq!(all.units, ["lscpd.service", "lsws.service"]);
    assert_eq!(
        (all.databases.as_slice(), all.customer_databases.as_slice()),
        (
            &["cyberpanel".to_owned()][..],
            &["cyberpanel".to_owned()][..]
        ),
        "its webmail's contacts are in it, so it waits for them to be carried"
    );
    assert!(all.paths.contains(&PathBuf::from("/usr/local/lsws")));
    assert_eq!(all.system_users, ["cyberpanel", "lsadm"]);
    assert_eq!(
        all.package_sources,
        [PathBuf::from("/etc/yum.repos.d/litespeed.repo")]
    );

    let kept = run(true);
    assert_eq!(kept.packages, ["firewalld"]);
    assert_eq!(
        kept.units,
        ["lscpd.service"],
        "CyberPanel's own daemon goes"
    );
    for p in ["/usr/local/lsws", "/etc/systemd/system/lsws.service"] {
        assert!(!kept.paths.contains(&PathBuf::from(p)), "{p} stays");
    }
    assert!(kept.paths.contains(&PathBuf::from("/usr/local/CyberCP")));
    assert!(
        kept.paths
            .contains(&PathBuf::from("/etc/systemd/system/lscpd.service"))
    );
    assert_eq!(kept.system_users, ["cyberpanel"]);
    assert!(kept.package_sources.is_empty());
}

/// The marks match as the converter's patterns did: `/scripts/` only as a whole path, never as
/// the end of one in a home.
#[test]
fn a_line_of_roots_schedule_is_the_panels_when_it_calls_the_panel() {
    let marks = |p| Retired {
        cron_marks: facts(p)
            .cron_marks
            .iter()
            .map(|m| (*m).to_owned())
            .collect(),
        ..Retired::default()
    };
    let cpanel = marks(Panel::Cpanel);
    for line in [
        "0 6 * * * /usr/local/cpanel/scripts/upcp --cron",
        "30 2 * * * /scripts/fix-cartdata",
        "0 1 * * * (/scripts/backup) >/dev/null 2>&1",
        "*/5 * * * * test -x /var/cpanel/x && /var/cpanel/x",
    ] {
        assert!(cpanel.panel_cron(line), "{line}");
    }
    for line in [
        "5 * * * * /home/bob/scripts/run.sh",
        "5 * * * * php ./scripts/x.php",
        "5 * * * * my_scripts/x",
    ] {
        assert!(!cpanel.panel_cron(line), "{line}");
    }
    let cyberpanel = marks(Panel::Cyberpanel);
    assert!(cyberpanel.panel_cron(
        "7 0 * * * \"/root/.acme.sh\"/acme.sh --cron --home \"/root/.acme.sh\" > /dev/null"
    ));
    assert!(cyberpanel.panel_cron(
        "0 * * * * /usr/local/CyberCP/bin/python /usr/local/CyberCP/plogical/upgrade.py"
    ));
    assert!(cyberpanel.panel_cron("*/3 * * * * if ! find /home/*/public_html/ -maxdepth 2 -type f -newer /usr/local/lsws/cgid -name '.htaccess' -exec false {} +; then systemctl restart lsws; fi"));
    assert!(!cyberpanel.panel_cron("0 4 * * * /usr/local/lsws/lsphp83/bin/php /root/report.php"));
    assert!(marks(Panel::Plesk).panel_cron("10 * * * * /usr/bin/imunify360-agent update"));
    assert!(!marks(Panel::Generic).panel_cron("* * * * * /usr/local/cpanel/x"));
}

#[test]
fn the_folders_plesk_was_moved_to_are_named() {
    let fx = Fixture::new();
    fx.file(
        "/etc/psa/psa.conf",
        "# Plesk\nHTTPD_VHOSTS_D /var/www/vhosts\nPLESK_MAILNAMES_D /data/mail/\n",
    );
    assert_eq!(super::plesk::moved_folders(&fx), ["/data/mail/"]);
    assert!(super::plesk::moved_folders(&Fixture::new()).is_empty());
}

/// Plesk installs PHP below `/opt/plesk/php/<version>/`, with no `php` on the path and packages
/// named `plesk-php83`.
#[test]
fn plesk_php_versions_are_read_from_its_own_folders() {
    let mut fx = Fixture::new();
    fx.file("/etc/os-release", "ID=ubuntu\nVERSION_ID=\"24.04\"\n")
        .file(
            "/usr/local/psa/version",
            "18.0.83 Ubuntu 24.04 1804251021.07\n",
        )
        .file("/root/.ssh/authorized_keys", "ssh-ed25519 placeholder\n")
        .file("/opt/plesk/php/8.3/bin/php", "")
        .file("/opt/plesk/php/8.4/bin/php", "")
        .file("/opt/plesk/php/8.4/sbin/php-fpm", "")
        .file("/opt/plesk/php/x.y/bin/php", "")
        .file("/opt/plesk/php/8.5", "")
        .dir("/opt/plesk/php/8.2/etc");
    fx.answer(
        &["dpkg-query", "-W"],
        "ii \tplesk-php83-fpm\t8.3.30-v.ubuntu.24.04+p18.0.83.0+t260109.1046\t100\nii \tplesk-php70-release\t1\t1\n",
    );
    let d = detect(&fx).expect("detect");
    assert_eq!(d.panel, Panel::Plesk);
    assert_eq!(
        d.stack.php,
        ["8.3", "8.4"],
        "a folder with its php program, never a removed version, a file or another name"
    );
}

/// aaPanel's sites share one login, so it does not make a service the program of a site.
#[test]
fn a_service_with_the_login_of_every_aapanel_site_goes_on_beside_them() {
    let fx = Fixture::new();
    for (name, line) in [
        ("feed", "ExecStart=/opt/feed/run"),
        ("app", "WorkingDirectory=/www/wwwroot/bob.example/app"),
    ] {
        fx.file(
            &format!("/etc/systemd/system/{name}.service"),
            &format!("[Service]\nUser=www\n{line}\n"),
        );
    }
    let mut bob = account("bobexample");
    bob.shared_login = Some("www".into());
    bob.home = "/www/wwwroot/bob.example".into();
    bob.home_place = Some("public_html".into());
    let mut notices = Vec::new();
    let retired = Retired::default();

    let found = account_services(&fx, &[bob], &retired, &mut notices).unwrap();

    // The login stays, and the folder of the site does not.
    let outdated: Vec<(&str, bool)> = found.iter().map(|s| (&*s.unit, s.outdated)).collect();
    assert_eq!(outdated, [("app.service", true), ("feed.service", false)]);
    let said = |unit: &str| {
        let mut all = notices.iter().map(|n| n.message.as_str());
        all.find(|m| m.contains(unit))
            .expect("the service is named")
    };
    assert!(said("app.service").contains("name bobexample and /home/bobexample/public_html in"));
    let other = said("feed.service");
    assert!(other.contains("names no site's folder") && !other.contains("name bobexample"));
}

/// A site's own program runs in a service the administrator wrote: one that names the old login or
/// home cannot start again, one that names neither can.
#[test]
fn the_accounts_own_services_are_read_from_the_administrators_unit_files() {
    let fx = Fixture::new();
    let unit = |name: &str, text: &str| {
        fx.file(&format!("/etc/systemd/system/{name}"), text);
    };
    unit(
        "app.service",
        "[Service]\nUser=shop\nExecStart=/usr/bin/node /home/shop.test/app.js\n",
    );
    unit(
        "queue.service",
        "[Service]\nUser=bob\nWorkingDirectory=-/home/bob/app\n",
    );
    unit(
        "root-job.service",
        "[Service]\nExecStart=/bin/sh -c \"cd '/home/shop.test' && ./job\"\n",
    );
    unit(
        "other.service",
        "[Service]\nUser=postgres\nExecStart=/opt/x /home/shop.test.bak\n",
    );
    unit("nginx.service", "[Service]\nUser=bob\n");
    unit("panel.service", "[Service]\nUser=bob\n");
    unit("queue@.service", "[Service]\nUser=bob\n");
    unit("queue.timer", "[Timer]\n");
    let mut shop = account("shop");
    shop.home = "/home/shop.test".into();
    let retired = Retired {
        units: vec!["panel.service".into()],
        ..Retired::default()
    };
    let mut notices = Vec::new();

    let found = account_services(&fx, &[account("bob"), shop], &retired, &mut notices).unwrap();

    let mut found: Vec<(&str, bool)> = found
        .iter()
        .map(|s| (s.unit.as_str(), s.outdated))
        .collect();
    found.sort_unstable();
    assert_eq!(
        found,
        [
            ("app.service", true),
            ("queue.service", false),
            ("root-job.service", true)
        ]
    );
    assert_eq!(notices.len(), 2);
    let app = notices.iter().find(|n| n.message.contains("app.service"));
    assert_eq!(
        app.expect("the service is named").message,
        "the service app.service of shop runs from its old login or folder, so the conversion stops it and switches it off: name shop and /home/shop in /etc/systemd/system/app.service, then enable it"
    );
}

/// The panel starts the program of an application itself, so its old service must not run beside it.
#[test]
fn the_service_of_an_application_is_switched_off_and_one_that_starts_several_is_named() {
    let fx = Fixture::new();
    for (name, line) in [
        ("shop", "ExecStart=/usr/bin/node /home/bob/shop/app.js"),
        (
            "pm2-bob",
            "ExecStart=/usr/lib/node_modules/pm2/bin/pm2 resurrect",
        ),
        ("queue", "ExecStart=/usr/bin/php /home/bob/queue.php"),
    ] {
        fx.file(
            &format!("/etc/systemd/system/{name}.service"),
            &format!("[Service]\nUser=bob\n{line}\n"),
        );
    }
    let mut bob = account("bob");
    bob.applications = [
        ("shop.example", Some("shop.service")),
        ("chat.example", None),
    ]
    .map(|(site, unit)| Application {
        site: site.into(),
        folder: "/home/bob/shop".into(),
        running: true,
        unit: unit.map(str::to_owned),
    })
    .into();
    let mut notices = Vec::new();

    let found = account_services(&fx, &[bob], &Retired::default(), &mut notices).unwrap();

    let mut found: Vec<(&str, bool)> = found.iter().map(|s| (&*s.unit, s.outdated)).collect();
    found.sort_unstable();
    assert_eq!(
        found,
        [
            ("pm2-bob.service", false),
            ("queue.service", false),
            ("shop.service", true)
        ]
    );
    let mut said: Vec<&str> = notices.iter().map(|n| n.message.as_str()).collect();
    said.sort_unstable();
    assert_eq!(said.len(), 2, "{said:?}");
    assert!(said[0].contains("shop.service becomes an application of bob, for shop.example"));
    assert!(said[1].contains("pm2-bob.service") && said[1].contains("for chat.example"));
}

#[test]
fn a_server_without_mail_is_told_that_its_sites_begin_to_send() {
    let codes = |fx: &Fixture, options: &[&str]| {
        let options: Vec<String> = options.iter().map(|o| (*o).to_owned()).collect();
        let mut said = Vec::new();
        mail_notices(fx, &options, &mut said).expect("notices");
        said
    };
    let fx = Fixture::new();
    fx.file("/etc/hostname", "server\n");
    assert!(codes(&fx, &["--with-dns"]).is_empty());
    let said = codes(&fx, &["--with-dns", "--with-mail"]);
    assert_eq!(said.len(), 1);
    assert_eq!(said[0].code, "sites-begin-to-send");
    assert!(said[0].message.contains("(server now)"));
    fx.file("/usr/sbin/sendmail", "");
    assert!(codes(&fx, &["--with-mail"]).is_empty());
}

#[test]
fn the_plan_names_the_certificates_browsers_already_refuse() {
    let mut fx = cpanel_server();
    fx.answer(
        &["openssl", "s_client"],
        "-----BEGIN CERTIFICATE-----\nits own\n",
    )
    .answer(
        &["openssl", "x509"],
        "sha256 Fingerprint=AB:12\nnotAfter=Mar  1 12:00:00 2020 GMT\n    DNS:example.test\n",
    );
    let d = detect(&fx).expect("detect");
    let plan = plan(&fx, &d, &named(), &[]).expect("plan");
    let said = (plan.notices.iter()).find(|n| n.code == "certificate-not-trusted");
    assert!(
        said.is_some_and(|n| n.message.contains("gives for example.test: ")),
        "{:?}",
        plan.notices
    );
}

#[test]
fn a_plan_says_when_mail_programs_outside_will_not_be_able_to_send() {
    let fx = cpanel_server();
    let d = detect(&fx).expect("detect");
    // The old panel names this server whm.example.test.
    let said = |name: &str, more: &[&str]| -> Vec<String> {
        let mut args = vec![format!("--management-hostname={name}")];
        args.extend(more.iter().map(|a| (*a).to_owned()));
        let plan = plan(&fx, &d, &args, &[]).expect("plan");
        let said = plan.notices.into_iter();
        said.filter(|n| n.code == "mail-programs-cannot-send")
            .map(|n| n.message)
            .collect()
    };
    let ordered = [
        "--with-mail",
        "--management-address=203.0.113.7",
        "--accept-acme-terms",
    ];
    for (name, options) in [
        ("whm.example.test", &ordered[..1]),
        ("panel.example.test", &ordered[..]),
        // `whm.` of the panel's name is in the certificate only where it points here.
        ("example.test", &ordered[..]),
    ] {
        let said = said(name, options);
        assert!(
            said.len() == 1
                && said[0].contains(
                    "--management-hostname=whm.example.test --management-address=<public address>"
                ),
            "{said:?}"
        );
    }
    assert_eq!(said("whm.example.test", &ordered), [""; 0]);
    assert_eq!(
        said("panel.example.test", &[]),
        [""; 0],
        "no mail is asked for"
    );
    // A certificate of the old panel opens the ports for its own name.
    let mut accounts = plan(&fx, &d, &["--management-hostname=x.test".to_owned()], &[])
        .expect("plan")
        .inventory
        .accounts;
    let options = ["--with-mail", "--management-hostname=panel.test"].map(str::to_owned);
    let state = |accounts: &[Account]| {
        submission_notice(&options, Some("srv.test"), accounts)
            .expect("notice")
            .message
    };
    assert!(state(&accounts).contains("such as example.test, and refuse the server's host name"));
    accounts.iter_mut().for_each(|a| a.certificates.clear());
    assert!(state(&accounts).contains("can read mail but not send"));
}

/// rpm lays no file over that of another package, so `postfix3` of GhettoForge, which CyberPanel
/// installs on Enterprise Linux 8 and 9, leaves before `postfix` comes.
#[test]
fn a_package_of_another_source_that_holds_a_file_xpanel_installs_leaves_with_what_needs_it() {
    let mut fx = Fixture::new();
    fx.file(
        "/etc/yum.repos.d/almalinux-baseos.repo",
        "[baseos]\nenabled=1\n[baseos-debuginfo]\nenabled=0\n",
    );
    fx.file("/etc/yum.repos.d/gone-panel.repo", "[gone-panel]\n");
    fx.answer_with(&["rpm", "-qf"], |call, _| {
        ok(match call.last().map(String::as_str) {
            Some("/etc/yum.repos.d/gone-panel.repo") => "file is not owned by any package\n",
            _ => "AlmaLinux\n",
        })
    });
    fx.answer(
        &[
            "dnf",
            "-q",
            "--disableexcludes=all",
            "repoquery",
            "--latest-limit=1",
            "-l",
            "postfix",
            "pdns",
            // A dead source of the old panel stops nothing, and one of the system's own does.
            "--setopt=*.skip_if_unavailable=1",
            "--setopt=baseos.skip_if_unavailable=0",
            "--setopt=baseos-debuginfo.skip_if_unavailable=0",
        ],
        "/usr/sbin/postfix\n/usr/sbin/pdns_server\n/usr/sbin/sendmail\n/etc/postfix\n/etc/my.cnf\n\
         /usr/bin/openssl\n/usr/lib/.build-id/01\n",
    );
    fx.answer(
        &["rpm", "-qa"],
        "almalinux-release\tAlmaLinux\t\t-rw-r--r--\t/etc/redhat-release\n\
         openssl\tAlmaLinux\t\t-rwxr-xr-x\t/usr/bin/openssl\n\
         pdns\tFedora Project\t\t-rwxr-xr-x\t/usr/sbin/pdns_server\n\
         esmtp\tFedora Project\tg\tlrwxrwxrwx\t/usr/sbin/sendmail\n\
         MariaDB-common\tMariaDB Foundation\tcn\t-rw-r--r--\t/etc/my.cnf\n\
         libtlsrpt\tGhettoForge\ta\tlrwxrwxrwx\t/usr/lib/.build-id/01\n\
         libtlsrpt\tGhettoForge\t\tdrwxr-xr-x\t/etc/postfix\n\
         postfix3\tGhettoForge\t\t-rwxr-xr-x\t/usr/sbin/postfix\n\
         postfix3-mysql\tGhettoForge\t\t-rwxr-xr-x\t/usr/lib64/postfix/mysql.so\n\
         clamav-milter\tFedora Project\t\t-rwxr-xr-x\t/usr/sbin/clamav-milter\n",
    );
    fx.answer_with(&["rpm", "-e", "--test"], |call, _| Output {
        status: 1,
        stdout: Vec::new(),
        stderr: (["postfix3-mysql", "clamav-milter"].iter())
            .filter(|n| !call.iter().any(|c| c == *n))
            .map(|n| format!("\tpostfix3 is needed by (installed) {n}-2:3.11.8-1.el9.x86_64\n"))
            .collect::<String>()
            .into_bytes(),
    });
    fx.answer_with(&["rpm", "-q", "--qf"], |call, _| {
        ok(call[4..]
            .iter()
            .map(|n| format!("{}\n", n.split("-2:").next().unwrap()))
            .collect::<String>())
    });
    let incoming = ["postfix", "pdns"].map(str::to_owned);
    // Another source's package that needs it stays in the way: the stage names it and stops.
    let leaves = rivals(&fx, &incoming).expect("compared");
    assert_eq!(leaves, ["postfix3", "postfix3-mysql"]);
    assert!(rivals(&fx, &[]).expect("nothing to ask").is_empty());
}

#[test]
fn a_mariadb_older_than_any_xpanel_installs_on_is_refused_and_a_mysql_is_not_taken_for_one() {
    let package = |engine: &str, version: &str| DatabaseServer {
        engine: engine.to_owned(),
        version: version.to_owned(),
        package: format!("{engine}-server"),
        source: None,
    };
    let el8 = package("mariadb", "10.3.39");
    for (running, package, found) in [
        (Some("10.3.39-MariaDB"), Some(&el8), "10.3.39"),
        (Some("10.4.34-MariaDB-log"), None, "10.4.34"),
        (Some("5.5.68-MariaDB"), None, "5.5.68"),
        (None, Some(&el8), "10.3.39"),
    ] {
        let refusal = mariadb_too_old(running, package).expect(found);
        assert!(refusal.message.contains(&format!("runs MariaDB {found},")));
        // The dump comes before the commands, and the other way stays open.
        let at = |text: &str| refusal.message.find(text).expect(text);
        assert!(at("dump") < at("switch-to") && at("switch-to") < at("Transfers"));
    }
    let mysql = package("mysql", "8.0.36");
    for (running, package) in [
        (Some("10.5.27-MariaDB"), None),
        (Some("10.11.14-MariaDB-ubu2204"), Some(&el8)),
        (Some("11.4.2-MariaDB"), None),
        (Some("8.0.36"), Some(&mysql)),
        (Some("5.7.44-log"), None),
        (None, Some(&mysql)),
        (None, None),
    ] {
        assert!(mariadb_too_old(running, package).is_none(), "{running:?}");
    }
}

/// CyberPanel 2.0 writes no sign-in of root to its database, and runs on systems older than any
/// xPanel installs on: the system is named beside the accounts that cannot be listed.
#[test]
fn accounts_that_cannot_be_listed_are_refused_beside_every_other_reason() {
    let mut fx = Fixture::new();
    fx.file("/etc/os-release", "ID=ubuntu\nVERSION_ID=\"20.04\"\n")
        .file(
            "/usr/local/CyberCP/version.txt",
            r#"{"version": "2.0", "build": 3}"#,
        )
        .file("/root/.ssh/authorized_keys", "ssh-ed25519 placeholder\n");
    fx.answer(&["dpkg-query", "-W"], "")
        .answer(&["du", "-s", "-b", "-c", "--"], "5000\ttotal\n");
    let d = detect(&fx).expect("detect");
    assert_eq!(d.panel, Panel::Cyberpanel);
    let plan = plan(&fx, &d, &named(), &[]).expect("plan");
    let codes: Vec<&str> = plan.refusals.iter().map(|n| n.code.as_str()).collect();
    assert_eq!(codes, ["os-unsupported", "accounts-unlisted"]);
    assert!(plan.refusals[1].message.contains("/root/.my.cnf"));
}

#[test]
fn the_plan_names_what_the_command_php_runs_before_and_after() {
    let fx = Fixture::new();
    let mut gone = Retired::default();
    assert_eq!(php_command_notice(&fx, &gone), None, "a server without it");
    fx.dir("/usr/bin")
        .dir("/etc/alternatives")
        .file("/usr/bin/php8.3", "");
    for (target, at) in [
        ("/etc/alternatives/php", "/usr/bin/php"),
        ("/usr/bin/php8.3", "/etc/alternatives/php"),
    ] {
        std::os::unix::fs::symlink(target, fx.path(Path::new(at))).expect("link");
    }
    let said = |gone: &Retired| php_command_notice(&fx, gone).map(|n| n.message);
    assert!(said(&gone).is_some_and(|m| m.contains("runs /usr/bin/php8.3 now;")));
    fx.file("/usr/local/bin/php", "");
    assert_eq!(said(&gone), None, "someone else's program stays");
    gone.paths = vec!["/usr/local/bin/php".into()];
    assert!(said(&gone).is_some_and(|m| m.contains("runs /usr/local/bin/php now;")));
}

#[test]
fn the_plan_names_the_sites_whose_php_no_conversion_builds() {
    let named = |panel: Panel, system: &str| {
        let fx = Fixture::new();
        fx.file("/etc/os-release", system);
        let mut bob = crate::inplace::panels::fixture::account("bob");
        bob.domains = [
            ("old.example", "5.4"),
            ("older.example", "5.2"),
            ("new.example", "7.4"),
        ]
        .map(|(name, php)| {
            serde_json::from_value(serde_json::json!({
                "name": name, "kind": "addon", "parent": null, "docRoot": null,
                "wildcard": false, "php": php, "dkimSelector": null
            }))
            .expect("domain")
        })
        .into();
        let mut out = Vec::new();
        account_notices_of_plan(&fx, panel, &[bob], &mut out);
        out.into_iter()
            .find(|n| n.code == "php-version-installable")
            .map(|n| n.message)
    };
    let ubuntu = "ID=ubuntu\nVERSION_ID=\"24.04\"\n";
    let said = named(Panel::Hestia, ubuntu).expect("the sites are named");
    assert!(
        said.starts_with("PHP 5.6 will run old.example, older.example, whose PHP is 5.4 or older:")
            && said.ends_with("once this command has built it: xwhmapi php install 5.4"),
        "{said}"
    );
    let said = named(Panel::Plesk, "ID=almalinux\nVERSION_ID=\"9.4\"\n").expect("named");
    assert!(said.starts_with("PHP 7.4 will run old.example"), "{said}");
    // Its conversion builds PHP 5.4 before the stop.
    assert_eq!(named(Panel::Aapanel, ubuntu), None);
}

#[test]
fn a_server_that_asks_only_itself_for_names_is_refused() {
    let named = [PortUse {
        port: 53,
        program: "named".to_owned(),
    }];
    let asks = |resolv: &str, behind: &str, ports: &[PortUse]| {
        let mut fx = Fixture::new();
        fx.answer(&["hostname", "-I"], "192.0.2.7 2001:db8::7\n");
        fx.file("/etc/resolv.conf", resolv)
            .file("/run/systemd/resolve/resolv.conf", behind);
        asks_itself(&fx, ports)
    };
    assert!(asks(
        "search a.test\nnameserver 127.0.0.1\nnameserver 192.0.2.7\n",
        "",
        &named
    ));
    assert!(asks("nameserver 127.0.0.53\n", "nameserver ::1\n", &named));
    // A second resolver answers when the first refuses.
    assert!(!asks(
        "nameserver 127.0.0.1\nnameserver 192.0.2.53\n",
        "",
        &named
    ));
    assert!(!asks(
        "nameserver 127.0.0.53\n",
        "nameserver 192.0.2.53\n",
        &named
    ));
    // Something else answers there, and it stays.
    assert!(!asks("nameserver 127.0.0.1\n", "", &[]));
}
