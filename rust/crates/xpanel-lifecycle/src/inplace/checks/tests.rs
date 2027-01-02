use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::*;
use crate::inplace::model::{
    Certificate, Database, DatabaseUser, Detection, Domain, Feature, Forwarder, FtpUser, Grant,
    Inventory, Limit, Mailbox, OsFacts, Output, Panel, Retired, ServerFacts, Stack,
};
use crate::inplace::panels::fixture::{Fixture, account};

fn ok(stdout: impl Into<String>) -> Output {
    Output {
        status: 0,
        stdout: stdout.into().into_bytes(),
        stderr: Vec::new(),
    }
}

fn failed() -> Output {
    Output {
        status: 1,
        stdout: Vec::new(),
        stderr: b"refused\n".to_vec(),
    }
}

fn arg_after<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

const INFO_ID: &str = "0b4c9e0e-6a5f-4f57-9c43-2b1b8f0d1a01";
const SALES_ID: &str = "7d1f2a3b-4c5d-4e6f-8a9b-0c1d2e3f4a5b";

/// An address book and a calendar of a principal in Radicale's store, as xPanel keeps them.
fn address_book(fx: &Fixture, principal: &str, cards: usize) {
    let root = format!("/home/bob/.caldav/collection-root/{principal}");
    fx.file(
        &format!("{root}/addressbook/.Radicale.props"),
        "{\"tag\": \"VADDRESSBOOK\"}",
    )
    .file(
        &format!("{root}/calendar/.Radicale.props"),
        "{\"tag\": \"VCALENDAR\"}",
    )
    .file(&format!("{root}/calendar/event.ics"), "");
    for n in 0..cards {
        fx.file(&format!("{root}/addressbook/{n}.vcf"), "");
    }
}

/// Roundcube's count of contacts for each user, in the database HestiaCP names `roundcube`.
fn roundcube(statement: &str, rows: &[(&str, u64)]) -> Option<Output> {
    if !statement.starts_with("SELECT HEX(u.username)") {
        return None;
    }
    if !statement.contains("FROM `roundcube`.users") {
        return Some(failed());
    }
    let text: String = rows
        .iter()
        .map(|(u, n)| format!("{}\t{n}\n", hex::encode_upper(u)))
        .collect();
    Some(ok(text))
}

fn plan_of(accounts: Vec<Account>, notices: Vec<Notice>) -> Plan {
    Plan {
        detection: Detection {
            panel: Panel::Cpanel,
            panel_version: None,
            also_present: Vec::new(),
            os: OsFacts {
                id: "almalinux".to_owned(),
                version_id: "9.4".to_owned(),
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
            accounts,
            packages: Vec::new(),
            settings_files: Vec::new(),
        },
        adopted: Vec::new(),
        converted: Vec::new(),
        retired: Retired::default(),
        notices,
        refusals: Vec::new(),
        needed_bytes: 0,
        mail_roots: Vec::new(),
        backups: Vec::new(),
        services: Vec::new(),
        server: ServerFacts::default(),
        addresses: Vec::new(),
    }
}

fn domain(name: &str, kind: &str, parent: Option<&str>, root: Option<&str>) -> Domain {
    Domain {
        name: name.to_owned(),
        kind: kind.to_owned(),
        parent: parent.map(str::to_owned),
        doc_root: root.map(PathBuf::from),
        wildcard: false,
        wildcard_doc_root: None,
        suspended: false,
        without_site: false,
        php: None,
        dkim_selector: None,
    }
}

fn mailbox(
    address: &str,
    maildir: &str,
    quota_mb: Option<u64>,
    messages: Option<u64>,
    responder: bool,
) -> Mailbox {
    Mailbox {
        address: address.to_owned(),
        own_inbox: false,
        maildir: PathBuf::from(maildir),
        password: None,
        quota_bytes: quota_mb.map(|q| q << 20),
        messages,
        autoresponder: responder,
    }
}

fn db_user(
    name: &str,
    xpanel: Option<&str>,
    host: &str,
    plugin: &str,
    grants: &[(&str, &[&str])],
) -> DatabaseUser {
    DatabaseUser {
        name: name.to_owned(),
        xpanel_name: xpanel.map(str::to_owned),
        host: host.to_owned(),
        xpanel_host: None,
        plugin: plugin.to_owned(),
        grants: grants
            .iter()
            .map(|(db, p)| Grant {
                database: (*db).to_owned(),
                privileges: p.iter().map(|s| (*s).to_owned()).collect(),
            })
            .collect(),
    }
}

fn limit(name: &str, value: &str, xpanel: Option<&str>) -> Limit {
    Limit {
        source_name: name.to_owned(),
        source_value: value.to_owned(),
        xpanel_name: xpanel.map(str::to_owned),
    }
}

fn task(line: &str, held: Option<&str>) -> CronJob {
    CronJob {
        line: line.to_owned(),
        held: held.map(str::to_owned),
    }
}

/// The source accounts: one with an item of every kind in every state it can take, one that xPanel
/// named again, and one xPanel does not hold.
fn mapped_plan() -> Plan {
    let mut bob = account("bob");
    bob.owner = Some("resel".to_owned());
    bob.shell = "full".to_owned();
    bob.limits = vec![
        limit("MAXADDON", "5", Some("addonDomains")),
        limit("QUOTA", "1024", Some("diskMb")),
        limit("MAXLST", "2", None),
        limit("MAXSQL", "unlimited", Some("databases")),
        limit("MAXFTP", "3", Some("ftpAccounts")),
    ];
    bob.features = vec![
        Feature {
            source_name: "cron".to_owned(),
            enabled: true,
            xpanel_name: Some("cron-jobs".to_owned()),
        },
        Feature {
            source_name: "ssh".to_owned(),
            enabled: true,
            xpanel_name: Some("terminal".to_owned()),
        },
        Feature {
            source_name: "lists".to_owned(),
            enabled: false,
            xpanel_name: None,
        },
    ];
    bob.domains = vec![
        domain(
            "example.test",
            "primary",
            None,
            Some("/home/bob/public_html"),
        ),
        domain(
            "shop.test",
            "addon",
            Some("example.test"),
            Some("/home/bob/public_html/shop"),
        ),
        domain("old.test", "redirect", Some("example.test"), None),
        domain(
            "gone.test",
            "addon",
            Some("example.test"),
            Some("/home/bob/gone"),
        ),
    ];
    bob.domains[0].php = Some("8.2".to_owned());
    bob.domains[1].php = Some("5.6".to_owned());
    bob.mailboxes = vec![
        mailbox(
            "info@example.test",
            "/home/bob/mail/example.test/info",
            Some(250),
            Some(3),
            true,
        ),
        mailbox(
            "sales@example.test",
            "/home/bob/mail/example.test/sales",
            None,
            Some(5),
            true,
        ),
        mailbox(
            "lost@example.test",
            "/home/bob/mail/example.test/lost",
            Some(10),
            Some(0),
            false,
        ),
    ];
    bob.forwarders = vec![
        Forwarder {
            address: "team@example.test".to_owned(),
            to: vec!["a@x.test".to_owned()],
        },
        Forwarder {
            address: "info2@example.test".to_owned(),
            to: vec!["b@x.test".to_owned()],
        },
        Forwarder {
            address: "missing@example.test".to_owned(),
            to: vec!["d@x.test".to_owned()],
        },
    ];
    bob.databases = vec![
        Database {
            name: "bob_wp".to_owned(),
            xpanel_name: None,
            engine: "mariadb".to_owned(),
        },
        Database {
            name: "bob-shop".to_owned(),
            xpanel_name: Some("bob_shop".to_owned()),
            engine: "mariadb".to_owned(),
        },
        Database {
            name: "bob_old".to_owned(),
            xpanel_name: None,
            engine: "mariadb".to_owned(),
        },
    ];
    bob.database_users = vec![
        db_user(
            "bob_wp",
            None,
            "localhost",
            "mysql_native_password",
            &[("bob_wp", &["ALL"]), ("bob-shop", &["SELECT"])],
        ),
        db_user(
            "bob-ro",
            Some("bob_ro"),
            "localhost",
            "ed25519",
            &[("bob_old", &["SELECT"])],
        ),
        db_user("bob_gone", None, "%", "mysql_native_password", &[]),
        // The plan does not open this address, so the user signs in at `localhost` alone.
        DatabaseUser {
            xpanel_host: Some("localhost".to_owned()),
            ..db_user(
                "bob-ro",
                Some("bob_ro"),
                "192.0.2.9",
                "ed25519",
                &[("bob-shop", &["SELECT"])],
            )
        },
        // Two hosts of one user, as CyberPanel makes them: here both sign in at `localhost`.
        db_user(
            "bob_wp",
            None,
            "127.0.0.1",
            "mysql_native_password",
            &[("bob_wp", &["ALL"])],
        ),
    ];
    bob.ftp_users = vec![
        FtpUser {
            name: "bob_ftp".to_owned(),
            xpanel_name: None,
            home: PathBuf::from("/home/bob/public_html/shop"),
            password: None,
        },
        FtpUser {
            name: "bob_up".to_owned(),
            xpanel_name: None,
            home: PathBuf::from("/home/bob/uploads"),
            password: None,
        },
        FtpUser {
            name: "bob_docs".to_owned(),
            xpanel_name: Some("docs@example.test".to_owned()),
            home: PathBuf::from("/home/bob/docs"),
            password: None,
        },
        FtpUser {
            name: "bob_kept".to_owned(),
            xpanel_name: Some("kept@example.test".to_owned()),
            home: PathBuf::from("/home/bob/kept"),
            password: None,
        },
        FtpUser {
            name: "bob_x".to_owned(),
            xpanel_name: None,
            home: PathBuf::from("/home/bob"),
            password: None,
        },
    ];
    bob.cron_jobs = vec![
        task("*/5 * * * * php cron.php", None),
        task("0 3 * * * php nightly.php", None),
        task("0 4 * * * php gone.php", None),
    ];
    bob.zones = vec!["example.test".to_owned(), "shop.test".to_owned()];
    bob.backups = vec![
        PathBuf::from("/backup/bob.2026-12-01.tar"),
        PathBuf::from("/home/bob/backup-12.1.2026_10-00-00_bob.tar.gz"),
        PathBuf::from("/backup/bob.2026-11-01.tar"),
    ];
    bob.certificates = vec![
        Certificate {
            domain: "example.test".to_owned(),
            path: None,
            not_after: Some("2027-03-01T12:00:00Z".to_owned()),
        },
        Certificate {
            domain: "blog.example.test".to_owned(),
            path: None,
            not_after: Some("2026-12-30T00:00:00Z".to_owned()),
        },
        Certificate {
            domain: "gone.test".to_owned(),
            path: None,
            not_after: None,
        },
    ];
    let mut web = account("web-user");
    web.xpanel_user = Some("webuser".to_owned());
    let mut gone = account("gone");
    gone.domains = vec![domain("gone-site.test", "primary", None, None)];
    plan_of(
        vec![bob, web, gone],
        vec![Notice {
            code: "mailbox-skipped".to_owned(),
            message: "the mailbox lost@example.test has a name xPanel cannot keep".to_owned(),
            subject: Some("bob".to_owned()),
        }],
    )
}

fn data(v: Value) -> String {
    json!({ "status": 200, "data": v }).to_string()
}

/// xPanel's saved state after the cutover, as `xwhmapi` and `xuapi` give it, and the database and
/// mail servers' own answers.
fn xpanel_server() -> Fixture {
    let mut fx = Fixture::new();
    fx.file(
        &format!("{STATE_ROOT}/{}", account_cron("bob")),
        &json!([
            {"schedule": "*/5 * * * *", "command": "php cron.php", "enabled": true},
            {"schedule": "0 3 * * *", "command": "php nightly.php", "enabled": false}])
        .to_string(),
    );
    fx.answer(&["xwhmapi", "GET", "/api/plans"], &data(json!({"plans": [{
            "id": "p1", "featureListId": "f1",
            "resources": {"diskMb": 2048, "bandwidthMbMonth": "unlimited"},
            "caps": {"addonDomains": 5, "databases": "unlimited"}}]})))
        .answer(&["xwhmapi", "GET", "/api/feature-lists"], &data(json!({"featureLists": [{"id": "f1", "disabled": ["terminal"]}]})))
        .answer(&["xwhmapi", "GET", "/api/resellers"], &data(json!({"resellers": [{"id": "r1", "username": "resel"}]})))
        .answer(&["xwhmapi", "GET", "/api/dns/zones"], &data(json!({"zones": [
            {"accountId": "a1", "name": "example.test"}, {"accountId": "a9", "name": "shop.test"}]})))
        .answer(&["xwhmapi", "GET", "/api/mail/forwarders"], &data(json!({"forwarders": [
            {"accountId": "a1", "sourceAddress": "team@example.test", "destinations": ["A@x.test"]},
            {"accountId": "a1", "sourceAddress": "info2@example.test", "destinations": ["c@x.test"]},
            {"accountId": "a2", "sourceAddress": "missing@example.test", "destinations": ["d@x.test"]}]})))
        .answer(&["xwhmapi", "GET", "/api/accounts/bob"], &data(json!({
            "account": {"id": "a1", "username": "bob", "ownerId": "r1", "shell": "jailed", "planId": "p1"},
            "domains": [
                {"id": "d1", "name": "example.test", "kind": "primary", "parentId": null, "docRoot": "public_html", "redirect": null, "php": {"version": "8.2"}},
                {"id": "d2", "name": "shop.test", "kind": "addon", "parentId": "d1", "docRoot": "/home/bob/shop", "redirect": null, "php": {"version": "8.1"}},
                {"id": "d3", "name": "old.test", "kind": "addon", "parentId": "d1", "docRoot": null, "redirect": {"to": "https://example.test/"}}]})))
        .answer(&["xwhmapi", "GET", "/api/accounts/webuser"], &data(json!({
            "account": {"id": "a2", "username": "webuser", "ownerId": "r1", "shell": "none", "planId": null}, "domains": []})))
        .answer_with(&["xwhmapi", "GET", "/api/accounts/gone"], |_, _| Output {
            status: 3,
            stdout: json!({"status": 404, "error": {"code": "not_found", "message": "no such account"}}).to_string().into_bytes(),
            stderr: Vec::new(),
        })
        .answer(&["xwhmapi", "GET", "/api/accounts/bob/certificates"], &data(json!({"certificates": [
            {"names": ["example.test", "www.example.test"], "notAfter": "2027-03-01T12:00:00Z"},
            {"names": ["*.example.test"], "notAfter": "2027-06-01T00:00:00Z"}]})))
        .answer(&["xwhmapi", "GET", "/api/service-users", "accountId=a1"], &data(json!({"serviceUsers": [
            {"id": INFO_ID, "login": "info@example.test", "services": {"email": true, "ftp": false}, "mailboxQuotaMb": 250},
            {"id": SALES_ID, "login": "sales@example.test", "services": {"email": true}, "mailboxQuotaMb": 100},
            {"login": "bob_ftp", "services": {"ftp": true}, "ftpDir": "public_html/shop/"},
            {"login": "docs@example.test", "services": {"ftp": true}, "ftpDir": "docs"},
            {"login": "kept@example.test", "ftpLogin": "bob_kept", "services": {"ftp": true}, "ftpDir": "kept"},
            {"login": "bob_up", "services": {"ftp": true}, "ftpDir": "/up"}]})))
        .answer(&["xwhmapi", "GET", "/api/databases", "accountId=a1"], &data(json!({
            "databases": [{"name": "bob_wp"}, {"name": "bob_shop"}],
            "databaseUsers": [{"name": "bob_wp"}, {"name": "bob_ro"}]})))
        .answer(&["xwhmapi", "GET", "/api/mail/autoresponders", "accountId=a1"], &data(json!({"autoresponders": [{"address": "INFO@example.test"}]})))
        .answer(&["xwhmapi"], &data(json!({})))
        .answer(&["xuapi"], &data(json!({})))
        .answer_with(&["mariadb"], |args, _| {
            assert!(args.iter().any(|a| a == XPANEL_DB_SIGN_IN), "xPanel's own sign-in");
            let statement = arg_after(args, "-e").unwrap_or("");
            let row = |u: &str, h: &str, p: &str| format!("{}\t{}\t{p}\n", hex::encode_upper(u), hex::encode_upper(h));
            if let Some(answer) = roundcube(statement, &[("info@example.test", 4), ("sales@example.test", 2)]) {
                return answer;
            }
            match statement {
                "SELECT @@skip_name_resolve" => ok("0\n"),
                s if s.contains("FROM mysql.user") => ok(row("bob_wp", "localhost", "mysql_native_password") + &row("bob_ro", "localhost", "mysql_native_password")),
                "SHOW GRANTS FOR 'bob_wp'@'localhost'" => ok("GRANT USAGE ON *.* TO `bob_wp`@`localhost`\nGRANT ALL PRIVILEGES ON `bob\\_wp`.* TO `bob_wp`@`localhost`\nGRANT SELECT, INSERT ON `bob\\_shop`.* TO `bob_wp`@`localhost`\n"),
                "SHOW GRANTS FOR 'bob_ro'@'localhost'" => ok("GRANT USAGE ON *.* TO `bob_ro`@`localhost`\nGRANT SELECT ON `bob\\_shop`.* TO `bob_ro`@`localhost`\n"),
                _ => failed(),
            }
        })
        .answer_with(&["doveadm", "-f", "flow", "mailbox", "status", "-u"], |args, _| match args[6].as_str() {
            "info@example.test" => ok("mailbox=INBOX messages=2\nmailbox=Sent messages=1\n"),
            "sales@example.test" => ok("mailbox=INBOX messages=2\n"),
            _ => failed(),
        });
    fx
}

#[test]
fn the_tasks_that_ran_before_run_again_and_the_others_stay_paused() {
    let mut bob = account("bob");
    bob.cron_jobs = vec![
        task("*/5 * * * * php cron.php", None),
        task("0 3 * * * sudo service php reload", Some("cron-needs-sudo")),
        task("0 4 * * * php refused.php", None),
    ];
    let mut eve = account("eve");
    eve.suspended = true;
    eve.cron_jobs = vec![task("@daily php x.php", None)];
    let mut fx = Fixture::new();
    fx.answer(&["xuapi", "--user=bob", "GET", "/api/account/cron"], &data(json!({"jobs": [
        {"id": "j1", "schedule": "*/5 * * * *", "command": "php cron.php", "enabled": false},
        {"id": "j2", "schedule": "0 3 * * *", "command": "sudo service php reload", "enabled": false},
        {"id": "j3", "schedule": "0 4 * * *", "command": "php refused.php", "enabled": false},
        {"id": "j4", "schedule": "0 5 * * *", "command": "php of-the-owner.php", "enabled": false}]})))
        .answer_with(&["xuapi", "--no-wait", "--user=bob", "PATCH"], |call, _| {
            assert_eq!(call[5], "enabled:=true");
            match call[4].as_str() {
                "/api/account/cron/j1" => ok(data(json!({"job": {}}))),
                "/api/account/cron/j3" => Output {
                    status: 1,
                    ..ok(json!({"status": 422, "error": {"message": "no such program"}}).to_string())
                },
                other => panic!("switched on {other}"),
            }
        })
        .answer(&["xwhmapi", "POST", "/api/server/reconcile"], &data(json!({})));
    let (resumed, refused) = resume_tasks(&fx, &plan_of(vec![bob, eve], Vec::new())).unwrap();
    assert_eq!(resumed, 1);
    assert_eq!(refused, ["bob: 0 4 * * * php refused.php: no such program"]);
}

#[test]
fn the_mapping_report_shows_every_item_of_every_account_as_xpanel_holds_it() {
    let fx = xpanel_server();
    address_book(&fx, INFO_ID, 4);
    address_book(&fx, SALES_ID, 1);
    fx.file("/home/bob/backups/cpanel/bob.2026-12-01.tar", "")
        .file("/home/bob/backup-12.1.2026_10-00-00_bob.tar.gz", "");
    let rows = mapping(&fx, &mapped_plan()).expect("mapping");
    let by: BTreeMap<(String, String, String), &Mapping> = rows
        .iter()
        .map(|r| ((r.account.clone(), r.kind.clone(), r.subject.clone()), r))
        .collect();
    assert_eq!(by.len(), rows.len(), "one row per item");
    let state = |account: &str, kind: &str, subject: &str| {
        by.get(&(account.to_owned(), kind.to_owned(), subject.to_owned()))
            .map(|r| r.state)
            .unwrap_or_else(|| panic!("no row {account} {kind} {subject}"))
    };
    use MappingState::{Converted as C, NotCarried as N, Same as S};
    for (account, kind, subject, want) in [
        ("bob", "account", "bob", S),
        ("web-user", "account", "web-user", C),
        ("gone", "account", "gone", N),
        ("bob", "owner", "bob", S),
        ("web-user", "owner", "web-user", C),
        ("bob", "shell", "bob", C),
        ("web-user", "shell", "web-user", S),
        ("bob", "limit", "MAXADDON", S),
        ("bob", "limit", "QUOTA", C),
        ("bob", "limit", "MAXLST", N),
        ("bob", "limit", "MAXSQL", S),
        ("bob", "limit", "MAXFTP", N),
        ("bob", "feature", "cron", S),
        ("bob", "feature", "ssh", N),
        ("bob", "feature", "lists", N),
        ("bob", "domain", "example.test", S),
        ("bob", "domain", "shop.test", C),
        ("bob", "domain", "old.test", S),
        ("bob", "domain", "gone.test", N),
        ("bob", "php", "example.test", S),
        ("bob", "php", "shop.test", C),
        ("gone", "domain", "gone-site.test", N),
        ("bob", "mailbox", "info@example.test", S),
        ("bob", "mailbox", "sales@example.test", N),
        ("bob", "mailbox", "lost@example.test", N),
        ("bob", "quota", "info@example.test", S),
        ("bob", "quota", "sales@example.test", C),
        ("bob", "autoresponder", "info@example.test", S),
        ("bob", "autoresponder", "sales@example.test", N),
        ("bob", "forwarder", "team@example.test", S),
        ("bob", "forwarder", "info2@example.test", C),
        ("bob", "forwarder", "missing@example.test", N),
        ("bob", "database", "bob_wp", S),
        ("bob", "database", "bob-shop", C),
        ("bob", "database", "bob_old", N),
        ("bob", "database-user", "bob_wp@localhost", S),
        ("bob", "database-user", "bob-ro@localhost", C),
        ("bob", "database-user", "bob_gone@%", N),
        ("bob", "database-user", "bob-ro@192.0.2.9", C),
        ("bob", "grant", "bob-ro@192.0.2.9 on bob-shop", S),
        ("bob", "database-user", "bob_wp@127.0.0.1", C),
        ("bob", "grant", "bob_wp@127.0.0.1 on bob_wp", S),
        ("bob", "grant", "bob_wp@localhost on bob_wp", S),
        ("bob", "grant", "bob_wp@localhost on bob-shop", C),
        ("bob", "grant", "bob-ro@localhost on bob_old", N),
        ("bob", "ftp", "bob_ftp", S),
        ("bob", "ftp", "bob_up", C),
        ("bob", "ftp", "bob_docs", C),
        ("bob", "ftp", "bob_kept", S),
        ("bob", "ftp", "bob_x", N),
        ("bob", "cron", "*/5 * * * * php cron.php", S),
        ("bob", "cron", "0 3 * * * php nightly.php", C),
        ("bob", "cron", "0 4 * * * php gone.php", N),
        ("bob", "zone", "example.test", S),
        ("bob", "zone", "shop.test", N),
        ("bob", "certificate", "example.test", S),
        ("bob", "certificate", "blog.example.test", C),
        ("bob", "certificate", "gone.test", N),
        (
            "bob",
            "webmail",
            "info@example.test in roundcube.contacts",
            S,
        ),
        (
            "bob",
            "webmail",
            "sales@example.test in roundcube.contacts",
            N,
        ),
        ("bob", "backup", "/backup/bob.2026-12-01.tar", C),
        (
            "bob",
            "backup",
            "/home/bob/backup-12.1.2026_10-00-00_bob.tar.gz",
            S,
        ),
        ("bob", "backup", "/backup/bob.2026-11-01.tar", N),
    ] {
        assert_eq!(
            state(account, kind, subject),
            want,
            "{account} {kind} {subject}"
        );
    }
    let row = |account: &str, kind: &str, subject: &str| {
        by[&(account.to_owned(), kind.to_owned(), subject.to_owned())]
    };
    let lost = row("bob", "mailbox", "lost@example.test");
    assert!(
        lost.note
            .as_deref()
            .is_some_and(|n| n.starts_with("mailbox-skipped: ")),
        "the review's code is the note"
    );
    let sales = row("bob", "mailbox", "sales@example.test");
    assert_eq!(
        (sales.source.as_deref(), sales.xpanel.as_deref()),
        (Some("5 messages"), Some("2 messages"))
    );
    let php = row("bob", "php", "shop.test");
    assert_eq!(
        php.note.as_deref(),
        Some("PHP 5.6 is not installed here; the site runs on PHP 8.1")
    );
    let renamed = row("bob", "database", "bob-shop");
    assert_eq!(renamed.xpanel.as_deref(), Some("bob_shop"));
    let grant = row("bob", "grant", "bob_wp@localhost on bob_wp");
    assert_eq!(grant.source, grant.xpanel, "ALL is ALL PRIVILEGES");
    let plugin = row("bob", "database-user", "bob-ro@localhost");
    assert_eq!(
        plugin.xpanel.as_deref(),
        Some("bob_ro@localhost mysql_native_password")
    );
    let renamed = row("bob", "ftp", "bob_docs");
    assert_eq!(
        (renamed.xpanel.as_deref(), renamed.note.as_deref()),
        (
            Some("docs@example.test ~/docs"),
            Some("it signs in as docs@example.test here")
        )
    );
    let contacts = row("bob", "webmail", "sales@example.test in roundcube.contacts");
    assert_eq!(
        (contacts.source.as_deref(), contacts.xpanel.as_deref()),
        (Some("roundcube.contacts: 2 contacts"), Some("1 contacts")),
        "the source names the table, which the cleanup reads"
    );
    assert_eq!(
        contacts.note.as_deref(),
        Some("1 of 2 contacts are not in its address book")
    );
    let archive = row("bob", "backup", "/backup/bob.2026-12-01.tar");
    assert_eq!(
        archive.xpanel.as_deref(),
        Some("/home/bob/backups/cpanel/bob.2026-12-01.tar")
    );
    assert!(
        !rows
            .iter()
            .any(|r| r.kind == "webmail" && r.subject.starts_with("lost@example.test")),
        "no webmail user, no row"
    );
    let shop = row("bob", "domain", "shop.test");
    assert_eq!(
        shop.source.as_deref(),
        Some("addon, parent example.test, root /home/bob/public_html/shop")
    );
    assert_eq!(
        shop.xpanel.as_deref(),
        Some("addon, parent example.test, root /home/bob/shop")
    );

    let critical: Vec<(&str, &str)> = rows
        .iter()
        .filter(|r| is_critical(r))
        .map(|r| (r.kind.as_str(), r.subject.as_str()))
        .collect();
    for kind in [
        "limit",
        "feature",
        "forwarder",
        "ftp",
        "cron",
        "zone",
        "certificate",
        "autoresponder",
    ] {
        assert!(
            !critical.iter().any(|(k, _)| *k == kind),
            "{kind} is reviewed, not failed"
        );
    }
    for kind in [
        "account",
        "domain",
        "mailbox",
        "database",
        "database-user",
        "grant",
        "webmail",
        "backup",
    ] {
        assert!(
            critical.iter().any(|(k, _)| *k == kind),
            "{kind} not carried fails"
        );
    }
    for call in fx.calls() {
        let reads = match call[0].as_str() {
            "xwhmapi" => call[1] == "GET",
            "xuapi" => call[2] == "GET",
            "mariadb" => arg_after(&call, "-e")
                .is_some_and(|s| s.starts_with("SELECT ") || s.starts_with("SHOW GRANTS ")),
            "doveadm" => call[3] == "mailbox" && call[4] == "status",
            "hostname" => call[1] == "-I",
            _ => false,
        };
        assert!(reads, "the mapping only reads: {call:?}");
    }
}

/// The server's tools as the probes call them: curl for sites, portals and mail banners,
/// openssl for certificates, dig for zones, doveadm and the database client.
fn probed_server(fx: &mut Fixture, xpanel: bool) {
    fx.answer(&["hostname", "-I"], "192.0.2.10 2001:db8::10\n")
        .answer_with(&["curl"], |args, _| {
            let url = args.last().map(String::as_str).unwrap_or("");
            let resolve_tls = args.iter().find(|a| a.contains(":443:")).cloned().unwrap_or_default();
            let resolve = args.iter().filter(|a| a.contains(":80:")).cloned().collect::<Vec<_>>().join(" ");
            match url {
                "http://example.test/" if resolve.ends_with("127.0.0.1") => ok("301 after 1 redirects"),
                "http://example.test/" => ok("000 after 0 redirects"),
                "https://example.test/" if resolve_tls.ends_with("127.0.0.1") => ok("200 after 0 redirects"),
                "http://blog.example.test/" => ok("200 after 0 redirects"),
                "http://127.0.0.1:12087/api/health" => ok("{\"ok\":false}\n503"),
                u if u.starts_with("http://127.0.0.1:12") => ok("{\"ok\":true}\n200"),
                u if u.starts_with("https://192.0.2.10:2083/") => ok("{\"ok\": true}\n200"),
                u if u.starts_with("https://") => ok("\n000"),
                "smtp://192.0.2.10:25/" => Output { status: 0, stdout: Vec::new(), stderr: b"* Connected\n< 220 host ESMTP ready\n".to_vec() },
                _ => Output { status: 7, stdout: Vec::new(), stderr: b"* Failed to connect\n".to_vec() },
            }
        })
        .answer_with(&["openssl", "s_client"], |args, _| match arg_after(args, "-servername") {
            // other.test is served on the loopback address only, and its certificate expired.
            Some("other.test") if args.iter().any(|a| a == "192.0.2.10:443") => failed(),
            Some("other.test") => ok("-----BEGIN CERTIFICATE-----\nan expired one\n-----END CERTIFICATE-----\n"),
            Some("unknown.invalid") => ok("session 1\n-----BEGIN CERTIFICATE-----\nthe panel's own\n-----END CERTIFICATE-----\n"),
            _ => ok("-----BEGIN CERTIFICATE-----\nnot a real one\n-----END CERTIFICATE-----\n"),
        })
        .answer_with(&["openssl", "x509"], |args, input| {
            let given = input.unwrap_or_default();
            assert!(given.starts_with(b"-----BEGIN"), "the certificate s_client gave is read");
            let given = String::from_utf8_lossy(given);
            if args.iter().any(|a| a == "-fingerprint") {
                let (print, year) = match &given {
                    g if g.contains("expired") => ("EE:01", 2020),
                    g if g.contains("another") => ("CD:34", 2099),
                    _ => ("AB:12", 2099),
                };
                let name = if given.contains("neighbour") { "neighbour.test" } else { "example.test" };
                return ok(format!("sha256 Fingerprint={print}\nnotAfter=Mar  1 12:00:00 {year} GMT\nX509v3 Subject Alternative Name: \n    DNS:{name}\n"));
            }
            ok("X509v3 Subject Alternative Name: \n    DNS:*.example.test, DNS:example.test\nnotAfter=Mar  1 12:00:00 2099 GMT\n")
        })
        .answer_with(&["dig", "+short", "SOA"], |args, _| {
            if args[3] == "example.test" { ok("ns1.example.test. hostmaster.example.test. 2026122101 3600 600 1209600 300\n") } else { ok("") }
        })
        .answer_with(&["doveadm", "user"], |args, _| if args[2] == "info@example.test" { ok("field\tvalue\n") } else { failed() })
        .answer_with(&["mariadb"], move |args, input| {
            assert_eq!(args.iter().any(|a| a == XPANEL_DB_SIGN_IN), xpanel, "the server's sign-in of the pass");
            let statement = arg_after(args, "-e").unwrap_or("");
            if let Some(answer) = roundcube(statement, &[("info@example.test", 3), ("none@example.test", 0)]) {
                return answer;
            }
            let h = |s: &str| hex::encode_upper(s);
            if statement.starts_with("SELECT HEX(s.schema_name)") {
                let wanted = if xpanel { "bob_shop" } else { "bob-shop" };
                assert!(statement.contains(&format!("X'{}'", hex::encode(wanted))), "names go as hex: {statement}");
                return ok(format!("{}\t{}\n{}\t{}\n{}\t\n", h("bob_wp"), h("posts"), h("bob_wp"), h("we`ird"), h(wanted)));
            }
            if statement.starts_with("SHOW GRANTS FOR 'bob_wp'@'localhost'") {
                return ok("GRANT ALL PRIVILEGES ON `bob\\_wp`.* TO `bob_wp`@`localhost`\n");
            }
            if args.iter().any(|a| a == "--force") {
                let script = String::from_utf8_lossy(input.unwrap_or_default()).into_owned();
                assert!(script.contains("`bob_wp`.`we``ird`"), "backticks doubled: {script}");
                let rows: Vec<String> = script
                    .lines()
                    .map(|l| {
                        let schema = l.split('\'').nth(1).unwrap_or("");
                        format!("{schema}\t{}", if l.contains("posts") { 7 } else { 2 })
                    })
                    .collect();
                return ok(rows.join("\n") + "\n");
            }
            failed()
        });
}

fn probed_plan() -> Plan {
    let mut bob = account("bob");
    bob.domains = vec![
        domain("example.test", "primary", None, None),
        domain("blog.example.test", "subdomain", Some("example.test"), None),
        domain("*.example.test", "subdomain", Some("example.test"), None),
        domain("down.test", "addon", Some("example.test"), None),
    ];
    bob.mailboxes = vec![
        mailbox("info@example.test", "/var/mail/old/info", None, None, false),
        mailbox("none@example.test", "/var/mail/old/none", None, None, false),
    ];
    bob.backups = vec![
        PathBuf::from("/backup/bob.2026-12-01.tar"),
        PathBuf::from("/backup/bob.2026-11-01.tar"),
    ];
    bob.databases = vec![
        Database {
            name: "bob_wp".to_owned(),
            xpanel_name: None,
            engine: "mariadb".to_owned(),
        },
        Database {
            name: "bob-shop".to_owned(),
            xpanel_name: Some("bob_shop".to_owned()),
            engine: "mariadb".to_owned(),
        },
        Database {
            name: "bob_pg".to_owned(),
            xpanel_name: None,
            engine: "postgresql".to_owned(),
        },
    ];
    bob.database_users = vec![db_user(
        "bob_wp",
        None,
        "localhost",
        "",
        &[("bob_wp", &["ALL"]), ("bob-shop", &["SELECT"])],
    )];
    bob.zones = vec!["example.test".to_owned(), "nozone.test".to_owned()];
    bob.certificates = vec![
        Certificate {
            domain: "example.test".to_owned(),
            path: None,
            not_after: None,
        },
        Certificate {
            domain: "other.test".to_owned(),
            path: None,
            not_after: None,
        },
    ];
    plan_of(vec![bob], Vec::new())
}

fn find<'a>(checks: &'a [Check], kind: &str, subject: &str) -> &'a Check {
    checks
        .iter()
        .find(|c| c.kind == kind && c.subject == subject)
        .unwrap_or_else(|| panic!("no {kind} check of {subject}: {checks:?}"))
}

#[test]
fn after_a_rollback_the_old_server_is_probed_again_into_after() {
    let mut fx = Fixture::new();
    fx.file("/usr/bin/mariadb", "")
        .file("/var/mail/old/info/cur/1", "")
        .file("/var/mail/old/info/new/2", "");
    probed_server(&mut fx, false);
    let again = probe(&fx, &probed_plan(), Pass::BeforeAgain).expect("probe");
    let mailbox = find(&again, "mailbox", "info@example.test");
    assert_eq!(
        (mailbox.before.as_deref(), mailbox.after.as_deref()),
        (None, Some("2 messages")),
        "the old Maildir is read and the answer is compared with before"
    );
    assert_eq!(
        find(&again, "site", "down.test").state,
        CheckState::Failed,
        "a site that answered before must answer again"
    );
    assert!(
        !again.iter().any(|c| c.kind == "portal"),
        "xPanel's portals are not asked once the old panel is back"
    );
}

/// The old panel may answer a suspended site with a page and status 200, as CyberPanel does. What
/// counts afterwards is that xPanel shows its own suspended page, which answers 503.
#[test]
fn a_suspended_site_is_judged_by_whether_it_stays_closed() {
    let answers = |status: &'static str| {
        let mut fx = Fixture::new();
        fx.answer(&["hostname", "-I"], "192.0.2.10\n")
            .answer_with(&["curl"], move |_, _| {
                ok(format!("{status} after 0 redirects"))
            })
            .answer_with(&["openssl"], |_, _| failed());
        fx
    };
    let mut site = domain("example.test", "primary", None, None);
    site.suspended = true;
    let mut bob = account("bob");
    bob.domains = vec![
        site,
        domain("alias.test", "alias", Some("example.test"), None),
    ];
    let plan = plan_of(vec![bob], Vec::new());
    for (was, is, state) in [
        ("200", "503", CheckState::Passed),
        ("503", "503", CheckState::Passed),
        ("200", "200", CheckState::Failed),
    ] {
        let before = probe(&answers(was), &plan, Pass::Before).expect("probe");
        let now = probe(&answers(is), &plan, Pass::After).expect("probe");
        let out = compare(Pass::After, &before, now);
        for kind in ["site", "https"] {
            for name in ["example.test", "alias.test"] {
                let site = find(&out, kind, name);
                assert_eq!(site.state, state, "{kind} {was} {is}: {site:?}");
                assert_eq!(site.before, Some(format!("{was} after 0 redirects")));
            }
        }
    }
}

#[test]
fn a_site_its_old_server_failed_to_serve_is_better_off_here() {
    use super::{Change, change};
    for failed in ["500", "502", "521", "526"] {
        let was = format!("{failed} after 0 redirects");
        let now = change("site", &was, "200 after 0 redirects", false);
        assert!(matches!(now, Change::Fine), "{was}");
        let now = change("site", "200 after 0 redirects", &was, false);
        assert!(matches!(now, Change::Differs), "{was}");
    }
}

#[test]
fn before_the_cutover_each_site_mailbox_and_database_is_probed_as_the_old_panel_serves_it() {
    let mut fx = Fixture::new();
    fx.file("/usr/bin/mariadb", "")
        .file("/var/mail/old/info/cur/1", "")
        .file("/var/mail/old/info/new/2", "")
        .file("/backup/bob.2026-12-01.tar", "")
        .file("/backup/bob.2026-11-01.tar", "");
    probed_server(&mut fx, false);
    let mut plan = probed_plan();
    let mut mail = domain("mail.test", "addon", None, None);
    mail.without_site = true;
    plan.inventory.accounts[0].domains.push(mail);
    let before = probe(&fx, &plan, Pass::Before).expect("probe");
    assert!(
        !before.iter().any(|c| c.subject == "mail.test"),
        "a name without a website is no site to compare"
    );
    let site = find(&before, "site", "example.test");
    assert_eq!(
        (site.state, site.before.as_deref(), site.critical),
        (CheckState::Passed, Some("301 after 1 redirects"), true)
    );
    assert_eq!(
        find(&before, "site", "blog.example.test").before.as_deref(),
        Some("200 after 0 redirects")
    );
    assert_eq!(
        find(&before, "site", "down.test").state,
        CheckState::NotProbed,
        "no answer before is not a failure"
    );
    assert!(
        !before.iter().any(|c| c.subject.starts_with("*.")),
        "a wildcard has no address to ask"
    );
    assert_eq!(
        find(&before, "mailbox", "info@example.test")
            .before
            .as_deref(),
        Some("2 messages")
    );
    assert_eq!(
        find(&before, "webmail", "info@example.test")
            .before
            .as_deref(),
        Some("3 contacts")
    );
    assert_eq!(
        find(&before, "webmail", "none@example.test")
            .before
            .as_deref(),
        Some("0 contacts")
    );
    assert_eq!(
        find(&before, "backup", "bob").before.as_deref(),
        Some("2 archives")
    );
    assert_eq!(
        find(&before, "database", "bob_wp").before.as_deref(),
        Some("2 tables, 9 rows")
    );
    assert_eq!(
        find(&before, "database", "bob-shop").before.as_deref(),
        Some("0 tables, 0 rows")
    );
    assert!(
        !before.iter().any(|c| c.subject == "bob_pg"),
        "PostgreSQL is not counted through MariaDB"
    );
    let served = find(&before, "certificate", "example.test");
    assert_eq!(
        (served.before.as_deref(), served.critical),
        (Some("sha256 AB:12 until Mar  1 12:00:00 2099 GMT"), true)
    );
    let expired = find(&before, "certificate", "other.test");
    assert_eq!(
        (expired.before.as_deref(), expired.critical),
        (Some("sha256 EE:01 until Mar  1 12:00:00 2020 GMT"), false),
        "asked on each address in turn; one that had expired served no site"
    );
    assert!(!before.iter().any(|c| matches!(
        c.kind.as_str(),
        "portal" | "tls" | "grant" | "dns" | "smtp" | "imap" | "mail-user"
    )));
}

#[test]
fn the_certificate_each_site_served_is_compared_by_its_fingerprint() {
    let mut fx = Fixture::new();
    fx.file("/usr/bin/mariadb", "");
    probed_server(&mut fx, false);
    let before = probe(&fx, &probed_plan(), Pass::Before).expect("probe");
    let served = |answer: Option<&str>| -> Vec<Check> {
        before
            .iter()
            .map(|c| Check {
                before: None,
                after: match (c.kind.as_str(), answer) {
                    ("certificate", Some(a)) => Some(a.to_owned()),
                    _ => c.before.clone(),
                },
                ..c.clone()
            })
            .collect()
    };
    let same = compare(Pass::After, &before, served(None));
    let kept = find(&same, "certificate", "example.test");
    assert_eq!((kept.state, kept.critical), (CheckState::Passed, true));
    let other = compare(
        Pass::After,
        &before,
        served(Some("sha256 CD:34 until Mar  1 12:00:00 2099 GMT")),
    );
    let changed = find(&other, "certificate", "example.test");
    assert_eq!(
        (changed.state, changed.critical),
        (CheckState::Failed, true),
        "another certificate than the site served fails the run"
    );
    let expired = find(&other, "certificate", "other.test");
    assert_eq!(
        (expired.state, expired.critical),
        (CheckState::Failed, false),
        "one that had expired is named, not failed"
    );
    // Once the run has passed, another one stands when the site's `tls` check passes with it.
    let state = |tls: CheckState| {
        let mut checks = other.clone();
        checks.push(Check {
            kind: "tls".into(),
            state: tls,
            ..changed.clone()
        });
        accept_renewed(&mut checks);
        find(&checks, "certificate", "example.test").state
    };
    assert_eq!(state(CheckState::Passed), CheckState::Passed);
    assert_eq!(state(CheckState::Failed), CheckState::Failed);
}

#[test]
fn a_certificate_browsers_refused_before_does_not_undo_the_conversion() {
    let served = |given: &'static str, pass: Pass| {
        let mut fx = Fixture::new();
        fx.file("/usr/bin/mariadb", "");
        fx.answer_with(&["openssl", "s_client"], move |_, _| {
            ok(format!("-----BEGIN CERTIFICATE-----\n{given}\n"))
        });
        probed_server(&mut fx, pass == Pass::After);
        probe(&fx, &probed_plan(), pass).expect("probe")
    };
    for (was, is, critical) in [
        ("an expired one", "another one", false),
        (
            "one of a private authority\nVerify return code: 18 (self-signed certificate)",
            "another one",
            true,
        ),
        ("a neighbour's", "another one", false),
        (
            "a good one\nVerify return code: 0 (ok)",
            "another one",
            true,
        ),
        ("a good one", "an expired one", true),
    ] {
        let checks = compare(
            Pass::After,
            &served(was, Pass::Before),
            served(is, Pass::After),
        );
        let c = find(&checks, "certificate", "example.test");
        assert_eq!(
            (c.state, c.critical),
            (CheckState::Failed, critical),
            "{was} before, {is} now"
        );
    }
}

#[test]
fn the_panel_s_default_certificate_is_no_site_s_own_though_it_names_one() {
    for (default, own) in [("not a real one", false), ("the panel's own", true)] {
        let mut fx = Fixture::new();
        fx.file("/usr/bin/mariadb", "");
        fx.answer_with(
            &[
                "openssl",
                "s_client",
                "-connect",
                "192.0.2.10:443",
                "-servername",
                "unknown.invalid",
            ],
            move |_, _| {
                ok(format!(
                    "session 2\n-----BEGIN CERTIFICATE-----\n{default}\n-----END CERTIFICATE-----\n"
                ))
            },
        );
        probed_server(&mut fx, false);
        let before = probe(&fx, &probed_plan(), Pass::Before).expect("probe");
        // No certificate of the account is blog.example.test's; example.test has its own.
        assert_eq!(
            find(&before, "https", "blog.example.test").critical,
            own,
            "{default}"
        );
        assert!(find(&before, "https", "example.test").critical);
    }
}

#[test]
fn a_notice_is_a_missing_item_s_only_when_it_names_the_item_itself() {
    let expired = "web/a.test/hestia/a.test.crt has expired; AutoSSL issues one";
    for (text, subject, named) in [
        (
            "the autoresponder of info@a.test is not imported",
            "a.test",
            false,
        ),
        (
            "the autoresponder of info@a.test is not imported",
            "info@a.test",
            true,
        ),
        ("blog.a.test, b.test get a new DKIM key", "a.test", false),
        ("blog.a.test, b.test get a new DKIM key", "B.test", true),
        ("no certificate names a.test: HTTPS answers", "a.test", true),
        ("a.test.example is the main domain", "a.test", false),
        ("the main domain is a.test.", "a.test", true),
        (expired, "a.test", true),
    ] {
        assert_eq!(names(text, subject), named, "{subject} in {text}");
    }
}

#[test]
fn a_worse_https_answer_fails_only_where_a_certificate_named_the_site() {
    let mut fx = Fixture::new();
    fx.file("/usr/bin/mariadb", "");
    probed_server(&mut fx, false);
    let before = probe(&fx, &probed_plan(), Pass::Before).expect("probe");
    let own = find(&before, "https", "example.test");
    assert_eq!(
        (own.before.as_deref(), own.critical),
        (Some("200 after 0 redirects"), true)
    );

    let https = |subject: &str, critical: bool, before: Option<&str>, after: Option<&str>| Check {
        kind: "https".to_owned(),
        subject: subject.to_owned(),
        state: CheckState::Passed,
        critical,
        before: before.map(str::to_owned),
        after: after.map(str::to_owned),
        detail: None,
    };
    let was = Some("301 after 0 redirects");
    let before = vec![
        https("own.test", true, was, None),
        https("moved.test", true, was, None),
        https("default.test", false, was, None),
    ];
    let now = vec![
        https("own.test", false, None, Some("404 after 0 redirects")),
        https("moved.test", false, None, Some("200 after 0 redirects")),
        https("default.test", false, None, Some("404 after 0 redirects")),
    ];
    let again = compare(Pass::BeforeAgain, &before, now.clone());
    for (site, state) in [
        ("own.test", CheckState::Failed),
        ("moved.test", CheckState::Passed),
        ("default.test", CheckState::Failed),
    ] {
        let c = find(&again, "https", site);
        assert_eq!(
            (c.state, c.critical),
            (state, true),
            "{site} after a rollback"
        );
    }
    let compared = compare(Pass::After, &before, now);
    let own = find(&compared, "https", "own.test");
    assert_eq!((own.state, own.critical), (CheckState::Failed, true));
    assert_eq!(
        find(&compared, "https", "moved.test").state,
        CheckState::Passed
    );
    let default = find(&compared, "https", "default.test");
    assert_eq!(
        (default.state, default.critical),
        (CheckState::Passed, false)
    );
    assert_eq!(
        default.detail.as_deref(),
        Some(
            "301 after 0 redirects before, 404 after 0 redirects now: no certificate names this domain until AutoSSL issues one"
        )
    );
}

#[test]
fn after_the_cutover_xpanel_answers_for_what_it_serves_and_compare_names_each_difference() {
    let mut fx = Fixture::new();
    fx.file("/usr/bin/mariadb", "")
        .file("/home/bob/mail/example.test/info/cur/1", "")
        .file("/home/bob/backups/cpanel/bob.2026-12-01.tar", "");
    address_book(&fx, INFO_ID, 3);
    fx.file(
        "/home/bob/etc/book/.Radicale.props",
        "{\"tag\": \"VADDRESSBOOK\"}",
    )
    .file("/home/bob/etc/book/1.vcf", "");
    fx.answer(
        &["xwhmapi", "GET", "/api/accounts/bob"],
        &data(json!({"account": {"id": "a1"}})),
    )
    .answer(
        &["xwhmapi", "GET", "/api/service-users", "accountId=a1"],
        &data(json!({"serviceUsers": [
            {"id": INFO_ID, "login": "info@example.test", "services": {"email": true}},
            {"id": "../../etc", "login": "none@example.test", "services": {"email": true}}]})),
    );
    probed_server(&mut fx, true);
    let plan = probed_plan();
    let after = probe(&fx, &plan, Pass::After).expect("probe");
    assert_eq!(
        find(&after, "mailbox", "info@example.test")
            .after
            .as_deref(),
        Some("1 messages"),
        "counted in its new folder"
    );
    assert_eq!(
        find(&after, "database", "bob-shop").after.as_deref(),
        Some("0 tables, 0 rows"),
        "found by its new name"
    );
    assert_eq!(
        find(&after, "webmail", "info@example.test")
            .after
            .as_deref(),
        Some("3 contacts"),
        "the vCards of its address book"
    );
    let none = find(&after, "webmail", "none@example.test");
    assert_eq!(
        (none.state, none.after.as_deref()),
        (CheckState::Passed, Some("0 contacts")),
        "a principal that is not an id is never made a path: the book there is not counted"
    );
    let backups = find(&after, "backup", "bob");
    assert_eq!(
        (backups.after.as_deref(), backups.critical),
        (Some("1 archives"), true),
        "one archive is gone"
    );
    assert_eq!(find(&after, "site", "down.test").state, CheckState::Failed);
    let portal = find(&after, "portal", "xPanel on 2083");
    assert_eq!((portal.state, portal.critical), (CheckState::Passed, true));
    assert_eq!(portal.detail, None);
    let refused = find(&after, "portal", "xWHM on 2087");
    assert_eq!(
        (refused.state, refused.detail.as_deref()),
        (
            CheckState::Failed,
            Some("http://127.0.0.1:12087/api/health answered 503")
        )
    );
    // No management certificate yet: the portal runs, and the row names its closed port.
    let closed = find(&after, "portal", "xMail on 2096");
    assert_eq!(closed.state, CheckState::Passed);
    assert!(
        closed
            .detail
            .as_deref()
            .unwrap()
            .contains("public port 2096 opens once the management certificate is set")
    );
    let tls = find(&after, "tls", "example.test");
    assert_eq!((tls.state, tls.critical), (CheckState::Passed, false));
    assert_eq!(
        find(&after, "tls", "other.test").state,
        CheckState::Failed,
        "the names do not cover it"
    );
    let grant = find(&after, "grant", "bob_wp@localhost");
    assert_eq!(grant.state, CheckState::Failed);
    assert_eq!(grant.detail.as_deref(), Some("no grant on bob_shop"));
    assert_eq!(
        find(&after, "dns", "example.test").state,
        CheckState::Passed
    );
    assert_eq!(find(&after, "dns", "nozone.test").state, CheckState::Failed);
    assert_eq!(
        find(&after, "mail-user", "info@example.test").state,
        CheckState::Passed
    );
    assert!(!after.iter().any(|c| c.kind == "mail-user" && c.critical));
    let user = |name: &str| {
        check(
            "mail-user",
            name,
            CheckState::Failed,
            false,
            None,
            None,
            None,
        )
    };
    let mut none = [user("a@example.test"), user("b@example.test")];
    none_found_is_critical(&mut none);
    assert!(none.iter().all(|c| c.critical), "no mailbox is served");
    assert_eq!(
        find(&after, "smtp", "192.0.2.10").after.as_deref(),
        Some("220 host ESMTP ready")
    );
    assert_eq!(find(&after, "imap", "192.0.2.10").state, CheckState::Failed);
    let closed = find(&after, "submission", "192.0.2.10");
    assert_eq!((closed.state, closed.critical), (CheckState::Failed, false));
    assert_eq!(
        closed.detail.as_deref(),
        Some("smtps://192.0.2.10:465/ gave no greeting")
    );
    assert_eq!(
        probe(&fx, &plan, Pass::Final).expect("final").len(),
        after.len(),
        "the final pass checks the same"
    );

    let before = vec![
        Check {
            kind: "site".to_owned(),
            subject: "example.test".to_owned(),
            state: CheckState::Passed,
            critical: true,
            before: Some("301 after 1 redirects".to_owned()),
            after: None,
            detail: None,
        },
        Check {
            kind: "site".to_owned(),
            subject: "down.test".to_owned(),
            state: CheckState::NotProbed,
            critical: true,
            before: None,
            after: None,
            detail: None,
        },
        Check {
            kind: "mailbox".to_owned(),
            subject: "info@example.test".to_owned(),
            state: CheckState::Passed,
            critical: true,
            before: Some("2 messages".to_owned()),
            after: None,
            detail: None,
        },
        Check {
            kind: "database".to_owned(),
            subject: "bob_wp".to_owned(),
            state: CheckState::Passed,
            critical: true,
            before: Some("2 tables, 9 rows".to_owned()),
            after: None,
            detail: None,
        },
        Check {
            kind: "database".to_owned(),
            subject: "bob_gone".to_owned(),
            state: CheckState::Passed,
            critical: true,
            before: Some("1 tables, 1 rows".to_owned()),
            after: None,
            detail: None,
        },
        Check {
            kind: "webmail".to_owned(),
            subject: "info@example.test".to_owned(),
            state: CheckState::Passed,
            critical: true,
            before: Some("3 contacts".to_owned()),
            after: None,
            detail: None,
        },
        Check {
            kind: "backup".to_owned(),
            subject: "bob".to_owned(),
            state: CheckState::Passed,
            critical: true,
            before: Some("2 archives".to_owned()),
            after: None,
            detail: None,
        },
    ];
    let compared = compare(Pass::After, &before, after);
    assert_eq!(
        find(&compared, "site", "example.test").state,
        CheckState::Passed
    );
    assert_eq!(
        find(&compared, "site", "down.test").state,
        CheckState::NotProbed,
        "never counted as passed"
    );
    let mail = find(&compared, "mailbox", "info@example.test");
    assert_eq!(
        (mail.state, mail.detail.as_deref()),
        (
            CheckState::Failed,
            Some("2 messages before, 1 messages now")
        )
    );
    assert_eq!(
        find(&compared, "database", "bob_wp").state,
        CheckState::Passed
    );
    assert_eq!(
        find(&compared, "webmail", "info@example.test").state,
        CheckState::Passed
    );
    let lost = find(&compared, "backup", "bob");
    assert_eq!(
        (lost.state, lost.detail.as_deref()),
        (
            CheckState::Failed,
            Some("2 archives before, 1 archives now")
        )
    );
    let gone = find(&compared, "database", "bob_gone");
    assert_eq!((gone.state, gone.critical), (CheckState::Failed, true));
    assert_eq!(gone.detail.as_deref(), Some("no answer after the cutover"));
    assert_eq!(
        find(&compared, "portal", "xPanel on 2083").state,
        CheckState::Passed,
        "checks of xPanel alone are kept"
    );
}

#[test]
fn an_address_is_a_name_of_its_own_where_the_database_server_looks_none_up() {
    assert_eq!(host_here("127.0.0.1", true), "localhost");
    assert_eq!(host_here("127.0.0.1", false), "127.0.0.1");
    assert_eq!(host_here("192.0.2.7", true), "192.0.2.7");
}

#[test]
fn what_visitors_write_during_a_run_fails_nothing_and_what_is_lost_does() {
    use CheckState::{Failed, Passed};
    // Kind, before, now, then the state and whether it is critical: after the cutover, and after
    // a rollback.
    for (kind, was, is, after, again) in [
        // A site stores a cache entry, a letter arrives.
        (
            "database",
            "12 tables, 233 rows",
            "12 tables, 235 rows",
            (Passed, true),
            (Passed, true),
        ),
        (
            "mailbox",
            "2 messages",
            "3 messages",
            (Passed, true),
            (Passed, true),
        ),
        // A cache entry expires, a mail program takes a letter away.
        (
            "database",
            "12 tables, 233 rows",
            "12 tables, 231 rows",
            (Failed, false),
            (Failed, false),
        ),
        (
            "mailbox",
            "3 messages",
            "2 messages",
            (Failed, false),
            (Failed, false),
        ),
        (
            "database",
            "12 tables, 233 rows",
            "11 tables, 240 rows",
            (Failed, true),
            (Failed, true),
        ),
        (
            "database",
            "12 tables, 233 rows",
            "12 tables, 0 rows",
            (Failed, true),
            (Failed, true),
        ),
        (
            "mailbox",
            "2 messages",
            "0 messages",
            (Failed, true),
            (Failed, true),
        ),
        // No certificate yet, so no redirect to HTTPS.
        (
            "site",
            "200 after 1 redirects",
            "200 after 0 redirects",
            (Failed, false),
            (Failed, true),
        ),
        (
            "site",
            "200 after 0 redirects",
            "404 after 0 redirects",
            (Failed, true),
            (Failed, true),
        ),
        // The old web server refused its own HTTPS.
        (
            "site",
            "421 after 1 redirects",
            "200 after 1 redirects",
            (Passed, true),
            (Failed, true),
        ),
        (
            "site",
            "403 after 0 redirects",
            "200 after 0 redirects",
            (Failed, true),
            (Failed, true),
        ),
        (
            "backup",
            "1 archives",
            "2 archives",
            (Failed, true),
            (Failed, true),
        ),
    ] {
        let one = |before: Option<&str>, after: Option<&str>| {
            check(
                kind,
                "it",
                Passed,
                true,
                before.map(str::to_owned),
                after.map(str::to_owned),
                None,
            )
        };
        for (pass, want) in [(Pass::After, after), (Pass::BeforeAgain, again)] {
            let got = compare(pass, &[one(Some(was), None)], vec![one(None, Some(is))]);
            assert_eq!(
                (got[0].state, got[0].critical),
                want,
                "{kind}: {was} then {is}, {pass:?}"
            );
            let said = format!("{was} before, {is} now");
            assert_eq!(got[0].detail.as_deref(), Some(said.as_str()));
        }
    }
}

#[test]
fn certificate_names_and_dates_are_read_as_openssl_prints_them() {
    assert!(covers("*.example.test", "www.example.test"));
    assert!(!covers("*.example.test", "example.test"));
    assert!(!covers("*.example.test", "a.b.example.test"));
    assert!(covers("example.test", "EXAMPLE.test"));
    assert_eq!(
        not_after("Mar  1 12:00:00 2027 GMT"),
        Some((2027, 3, 1, 12, 0, 0))
    );
    assert_eq!(not_after("garbage"), None);
    assert!(not_after("Jan  1 00:00:00 2000 GMT") < Some(now()));
    assert_eq!(
        parse_grant("GRANT SELECT, INSERT ON `we``ird\\_db`.* TO `u`@`localhost`"),
        Some((
            "we`ird_db".to_owned(),
            vec!["SELECT".to_owned(), "INSERT".to_owned()]
        ))
    );
    let single = "GRANT SELECT ON `bob_db`.`t` TO `u`@`localhost`";
    assert_eq!(parse_grant(single), None, "no right on the database");
    assert_eq!(
        privileges(&["select".to_owned(), "ALL".to_owned(), "SELECT".to_owned()]),
        "ALL PRIVILEGES, SELECT"
    );
}

/// A cPanel mailbox's own Roundcube file, with deleted contacts that do not count.
fn rcube_file(fx: &Fixture, path: &str, live: usize, deleted: usize) {
    let real = fx.root_path().join(path.trim_start_matches('/'));
    std::fs::create_dir_all(real.parent().expect("folder")).expect("folders");
    std::fs::create_dir_all(fx.root_path().join("var/lib/xpanel-inplace")).expect("private folder");
    let db = rusqlite::Connection::open(&real).expect("open");
    db.execute_batch(
        "CREATE TABLE contacts (contact_id INTEGER PRIMARY KEY, del INTEGER NOT NULL DEFAULT 0, name, email, firstname, surname, vcard);
         CREATE TABLE contactgroups (contactgroup_id, del, name);
         CREATE TABLE contactgroupmembers (contactgroup_id, contact_id);
         CREATE TABLE identities (identity_id, del, standard, name, organization, email, \"reply-to\", bcc, signature, html_signature);",
    )
    .expect("table");
    for n in 0..live + deleted {
        db.execute(
            "INSERT INTO contacts (del) VALUES (?1)",
            [i64::from(n >= live)],
        )
        .expect("row");
    }
}

/// CyberPanel's webmail table: a count, its text columns and each column's values.
fn wm_contacts(statement: &str, rows: u64, columns: &[(&str, &[(&str, u64)])]) -> Option<Output> {
    if statement == "SELECT COUNT(*) FROM cyberpanel.wm_contacts" {
        return Some(ok(format!("{rows}\n")));
    }
    if statement.contains("information_schema.COLUMNS") {
        let names: String = columns.iter().map(|(c, _)| format!("{c}\n")).collect();
        return Some(ok(names));
    }
    let (_, values) = columns.iter().find(|(c, _)| {
        statement
            == format!("SELECT HEX(`{c}`), COUNT(*) FROM cyberpanel.wm_contacts GROUP BY `{c}`")
    })?;
    Some(ok(values
        .iter()
        .map(|(v, n)| format!("{}\t{n}\n", hex::encode_upper(v)))
        .collect::<String>()))
}

fn webmail_account() -> Account {
    let mut bob = account("bob");
    bob.mailboxes = vec![
        mailbox(
            "info@example.test",
            "/home/bob/mail/example.test/info",
            None,
            None,
            false,
        ),
        mailbox(
            "sales@example.test",
            "/home/bob/mail/example.test/sales",
            None,
            None,
            false,
        ),
    ];
    bob
}

/// cPanel's default inbox (`~/mail`) holds the other mailboxes' folders beside its own.
#[test]
fn a_mailbox_counts_its_own_messages_and_folders_only() {
    let fx = Fixture::new();
    fx.file("/home/bob/mail/new/1", "")
        .file("/home/bob/mail/.Sent/cur/2", "")
        .file("/home/bob/mail/.Sent/tmp/3", "")
        .file("/home/bob/mail/example.test/info/cur/4", "");
    let count = |dir: &str| count_messages(&fx.path(Path::new(dir)));
    assert_eq!(count("/home/bob/mail"), Some(2));
    assert_eq!(count("/home/bob/mail/example.test/info"), Some(1));
    assert_eq!(count("/home/bob/mail/gone"), None);
}

#[test]
fn calendars_that_hold_nothing_are_not_compared() {
    let fx = Fixture::new();
    fx.file("/home/bob/.caldav/bob/.metadata", "");
    let plan = plan_of(vec![webmail_account()], Vec::new());
    let before = probe(&fx, &plan, Pass::Before).expect("probe");
    assert!(!before.iter().any(|c| c.kind == "dav"), "{before:?}");
}

/// A module that went with the old panel's packages refuses every login that needs it.
/// Once the panel has its certificate, nginx leads every other name and the bare address to the
/// panel's own: asked by address, a conversion with a certificate failed its own check and went back.
#[test]
fn a_portal_is_asked_by_the_name_and_the_port_the_panel_has() {
    let config = json!({"schemaVersion": 1, "hostname": "panel.example.com",
        "addresses": ["192.0.2.10"], "acceptAcmeTerms": true});
    let access = json!({"schemaVersion": 1, "ports": {"xpanel": 2083, "xwhm": 3087, "xmail": 2096},
        "hosts": {"xpanel": null, "xwhm": null, "xmail": "mail.example.net"}});
    for broken in [false, true] {
        let mut fx = Fixture::new();
        fx.file("/etc/xpanel/management-tls.json", &config.to_string())
            .file("/etc/xpanel/management-access.json", &access.to_string());
        fx.answer(&["hostname", "-I"], "192.0.2.10\n");
        fx.answer_with(&["curl"], move |args, _| {
            let url = args.last().map(String::as_str).unwrap_or_default();
            if url.starts_with("http://127.0.0.1:12") {
                return ok("{\"ok\":true}\n200");
            }
            let known = [
                ("panel.example.com", 2083),
                ("panel.example.com", 3087),
                ("mail.example.net", 2096),
            ];
            let asked = known.iter().any(|(name, port)| {
                url == format!("https://{name}:{port}/api/health")
                    && arg_after(args, "--resolve") == Some(&format!("{name}:{port}:192.0.2.10"))
            });
            match (asked, broken) {
                (true, false) => ok("{\"ok\":true}\n200"),
                (true, true) => ok("\n502"),
                _ => ok("\n307"),
            }
        });
        let plan = plan_of(Vec::new(), Vec::new());
        let after = probe(&fx, &plan, Pass::After).expect("probe");
        for subject in ["xPanel on 2083", "xWHM on 3087", "xMail on 2096"] {
            let portal = find(&after, "portal", subject);
            let (state, detail) = (portal.state, portal.detail.as_deref());
            if broken {
                assert_eq!(state, CheckState::Failed);
                assert!(detail.is_some_and(|d| d.ends_with("answered 502")));
            } else {
                assert_eq!((state, detail), (CheckState::Passed, None), "{subject}");
            }
        }
    }
}

/// The run was verified, and at the next sign-in no command was found.
#[test]
fn a_shell_that_finds_no_program_after_the_conversion_is_named() {
    for (finds, state) in [(true, CheckState::Passed), (false, CheckState::Failed)] {
        let mut fx = Fixture::new();
        fx.file("/etc/profile", "");
        fx.answer(&["timeout"], "");
        let plan = plan_of(Vec::new(), Vec::new());
        let before = probe(&fx, &plan, Pass::Before).expect("probe");
        assert_eq!(
            find(&before, "shell", "/etc/profile").state,
            CheckState::Passed
        );
        assert!(!before.iter().any(|c| c.subject == "/etc/bashrc"));
        if !finds {
            fx.first(&["timeout"], failed());
        }
        let now = probe(&fx, &plan, Pass::After).expect("probe");
        let after = compare(Pass::After, &before, now);
        let shell = find(&after, "shell", "/etc/profile");
        assert_eq!((shell.state, shell.critical), (state, false));
    }
}

/// The question itself, asked of the shell that is here.
#[test]
fn a_shell_whose_settings_empty_the_path_finds_no_program() {
    let dir = crate::test_dir::TestDir::new("xpanel-shell");
    for (settings, finds) in [("PATH=$PATH:/x\n", true), ("PATH=$(false)\n", false)] {
        let file = dir.join("profile");
        std::fs::write(&file, settings).expect("write");
        let argv = shell_question(file.to_str().expect("a path"));
        let out = std::process::Command::new(argv[0])
            .args(&argv[1..])
            .status()
            .expect("bash");
        assert_eq!(out.success(), finds, "{settings}");
    }
}

#[test]
fn a_login_module_that_is_missing_fails_the_verification() {
    let fx = Fixture::new();
    fx.file("/usr/lib64/security/pam_unix.so", "").file(
        "/etc/pam.d/system-auth",
        "# auth required pam_old.so\nauth required pam_unix.so\n-auth required pam_print.so\nauth sufficient pam_sss.so\n",
    );
    assert_eq!(login(&fx).state, CheckState::Passed);
    fx.file("/etc/pam.d/sshd", "auth\trequired\tpam_hulk.so\n");
    let check = login(&fx);
    assert_eq!((check.state, check.critical), (CheckState::Failed, true));
    let detail = check.detail.unwrap_or_default();
    assert!(
        detail.contains("pam_hulk.so of /etc/pam.d/sshd"),
        "{detail}"
    );
}

/// The first page of a site can be a static one that its rules set before every PHP page.
#[test]
fn a_site_s_php_that_does_not_run_is_named_by_the_verification() {
    let mut fx = Fixture::new();
    let unit = "xpanel-php-fpm-bob-5.6.service";
    fx.file(&format!("/etc/systemd/system/{unit}"), "");
    fx.answer_with(&["systemctl", "show"], move |args, _| {
        let is = match args.last() == Some(&unit.to_owned()) {
            true => "LoadState=loaded\nActiveState=failed\nUnitFileState=enabled\n",
            false => "LoadState=not-found\nActiveState=inactive\nUnitFileState=\n",
        };
        ok(is)
    });
    let after = after_checks(&fx, &plan_of(Vec::new(), Vec::new()), &[], &[]);
    let services: Vec<&Check> = after.iter().filter(|c| c.kind == "service").collect();
    assert_eq!(services.len(), 1, "{services:?}");
    assert_eq!(services[0].subject, unit);
    assert_eq!(services[0].state, CheckState::Failed);
}

/// A home over its disk limit still shows its pages, and takes no session and no letter.
#[test]
fn an_account_that_cannot_write_fails_the_verification() {
    let mut fx = Fixture::new();
    let unit = "xpanel-php-fpm-bob-5.6.service";
    for name in [unit, "xpanel-php-fpm-bob-b-8.3.service"] {
        fx.file(&format!("/etc/systemd/system/{name}"), "");
    }
    fx.answer(&["systemctl", "show", "--property=MainPID"], "412\n")
        .answer(&["setpriv", "--reuid", "bob", "--regid", "bob"], "")
        .answer_with(&["nsenter", "--mount", "--target", "412"], |args, _| {
            assert_eq!(args[args.len() - 2..], ["/home/bob", "/home/bob/tmp"]);
            Output {
                status: 1,
                stdout: Vec::new(),
                stderr: b"sh: 5: printf: printf: I/O error: Disk quota exceeded\n".to_vec(),
            }
        });
    let php = xpanel_php_units(&fx);
    let checks = writes(&fx, &account("bob"), &php);
    let said: Vec<(&str, CheckState, bool)> = checks
        .iter()
        .map(|c| (c.subject.as_str(), c.state, c.critical))
        .collect();
    assert_eq!(
        said,
        [
            ("bob", CheckState::Passed, true),
            (unit, CheckState::Failed, true)
        ]
    );
    let detail = checks[1].detail.as_deref().unwrap();
    assert!(detail.ends_with("Disk quota exceeded"), "{detail}");
}

/// Settings the old panel left in Postfix refuse every message with a passing error (451).
#[test]
fn a_mail_domain_whose_mail_is_refused_fails_the_verification() {
    let mut fx = Fixture::new();
    fx.answer_with(&["curl"], |argv, _| {
        let code = match argv[5].as_str() {
            "info@a.test" => return Output::default(),
            "info@b.test" => 451,
            _ => 502,
        };
        Output {
            status: 56,
            stdout: Vec::new(),
            stderr: format!("curl: (56) Command failed: {code}\n").into_bytes(),
        }
    });
    assert_eq!(
        receives(&fx, "info@a.test").unwrap().state,
        CheckState::Passed
    );
    let refused = receives(&fx, "info@b.test").unwrap();
    assert_eq!(
        (refused.state, refused.critical),
        (CheckState::Failed, true)
    );
    assert!(refused.detail.unwrap().ends_with("451"));
    assert!(receives(&fx, "info@c.test").is_none(), "not asked");
}

const CARD: &str = "BEGIN:VCARD\r\nFN:Ann\r\nEND:VCARD\r\n";
const TASK: &str = "BEGIN:VCALENDAR\r\nBEGIN:VTODO\r\nUID:1\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";

/// Before the cutover a mailbox's contacts are those of every store the old panel keeps them
/// in, and the account's calendars and contacts those of its `~/.caldav` and its webmail.
#[test]
fn before_the_cutover_webmail_and_dav_count_every_store_the_old_panel_keeps() {
    let mut fx = Fixture::new();
    fx.file("/usr/bin/mariadb", "")
        .file(
            "/home/bob/.caldav/info@example.test/addressbook/a.vcf",
            CARD,
        )
        .file("/home/bob/.caldav/info@example.test/calendar/e.ics", TASK)
        .file(
            "/home/bob/.caldav/info@example.test/calendar/refused.ics",
            "",
        )
        .file(
            "/home/bob/.caldav/bob/calendar/f.ics",
            &TASK.replace("UID:1", "UID:2"),
        )
        .file("/home/bob/.caldav/gone@example.test/calendar/g.ics", TASK)
        .file("/home/other/1.vcf", "")
        .file("/home/other/2.vcf", "");
    std::os::unix::fs::symlink(
        fx.root_path().join("home/other"),
        fx.root_path().join("home/bob/.caldav/link"),
    )
    .expect("link");
    rcube_file(&fx, "/home/bob/etc/example.test/info.rcube.db", 3, 1);
    rcube_file(&fx, "/home/bob/etc/bob.rcube.db", 2, 0);
    fx.answer(&["hostname", "-I"], "192.0.2.10\n")
        .answer_with(&["mariadb"], |args, _| {
            let statement = arg_after(args, "-e").unwrap_or("");
            roundcube(statement, &[("info@example.test", 2)])
                .or_else(|| {
                    wm_contacts(
                        statement,
                        3,
                        &[
                            (
                                "owner",
                                &[("info@example.test", 1), ("SALES@example.test", 2)],
                            ),
                            ("name", &[("Ann", 3)]),
                            ("bad-name", &[]),
                        ],
                    )
                })
                .unwrap_or_else(failed)
        });
    let mut bob = webmail_account();
    bob.mailboxes[0].own_inbox = true;
    let plan = plan_of(vec![bob], Vec::new());
    let before = probe(&fx, &plan, Pass::Before).expect("probe");
    let again = probe(&fx, &plan, Pass::BeforeAgain).expect("probe");
    let again = compare(Pass::BeforeAgain, &before, again);
    assert!(
        again.iter().all(|c| c.state != CheckState::Failed),
        "a rollback finds every store again: {again:?}"
    );
    let answer = |kind, subject| find(&before, kind, subject).before.as_deref();
    assert_eq!(
        answer("webmail", "info@example.test"),
        Some("9 contacts"),
        "2 in Roundcube, 1 in CyberPanel's table, 3 in its file, 2 in that of the login and 1 in its address book"
    );
    assert_eq!(answer("webmail", "sales@example.test"), Some("2 contacts"));
    assert_eq!(
        answer("dav", "bob"),
        Some("2 events, 11 cards"),
        "a user without a mailbox does not count, and a link in ~/.caldav is not followed"
    );
    assert!(
        !before
            .iter()
            .any(|c| c.state == CheckState::NotProbed && c.kind == "webmail"),
        "{before:?}"
    );
    let unsafe_statement = fx
        .calls()
        .into_iter()
        .any(|c| arg_after(&c, "-e").is_some_and(|s| s.contains("bad-name")));
    assert!(
        !unsafe_statement,
        "a column name that is not a plain name is never queried"
    );
}

#[test]
fn cyberpanel_contacts_are_counted_only_by_the_one_column_that_names_their_mailbox() {
    let addresses: BTreeSet<String> = ["info@example.test", "sales@example.test"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let read = |columns: &'static [(&'static str, &'static [(&'static str, u64)])], rows| {
        let mut fx = Fixture::new();
        fx.answer_with(&["mariadb"], move |args, _| {
            wm_contacts(arg_after(args, "-e").unwrap_or(""), rows, columns).unwrap_or_else(failed)
        });
        cyberpanel_contacts(&fx, &["mariadb".to_owned()], &addresses)
    };
    assert_eq!(
        read(&[], 0),
        Ok(BTreeMap::new()),
        "no rows, nothing to carry"
    );
    assert_eq!(
        read(
            &[("email", &[("info@example.test", 2), ("x@other.test", 1)])],
            3
        ),
        Err("3 contacts, but no column of the table names their mailbox".to_owned())
    );
    assert_eq!(
        read(
            &[
                ("owner", &[("info@example.test", 2)]),
                ("email", &[("sales@example.test", 2)])
            ],
            2
        ),
        Err("2 contacts, and more than one column names a mailbox".to_owned())
    );

    let mut fx = Fixture::new();
    fx.answer_with(&["mariadb"], |args, _| {
        wm_contacts(
            arg_after(args, "-e").unwrap_or(""),
            1,
            &[("email", &[("x@other.test", 1)])],
        )
        .unwrap_or_else(failed)
    });
    let plan = plan_of(vec![webmail_account()], Vec::new());
    let contacts = Contacts::read(&fx, &plan, &["mariadb".to_owned()], Pass::Before).unwrap();
    assert_eq!(
        contacts.unread,
        [(
            "cyberpanel.wm_contacts".to_owned(),
            "1 contacts, but no column of the table names their mailbox".to_owned()
        )],
        "named as not probed, never guessed"
    );
}

/// The store in the fixture is one that Radicale 3.9.4 wrote and then read once: two cards and an event, and in its
/// cache two more files named like each of them.
#[test]
fn the_calendar_servers_own_files_count_for_no_entry() {
    let written = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/inplace/calendar-store"
    );
    let fx = Fixture::new();
    fx.file("/home/bob/index.html", "");
    std::os::unix::fs::symlink(written, fx.path(Path::new("/home/bob/.caldav"))).unwrap();
    let store = Path::new("/home/bob").join(account_calendars::STORE);
    let of = "0b6f0c1e-0000-4000-8000-000000000001/addressbook/.Radicale.cache";
    for cached in ["item/one.vcf", "history/one.vcf"] {
        assert!(fx.path(&store.join(of).join(cached)).is_file(), "{cached}");
    }
    assert_eq!(dav_items(&fx, &store), Some((1, 2)));
}

/// After the cutover the account's calendars and contacts are what Radicale holds, and the
/// mapping has one webmail row per store, its source naming the store as the cleanup reads it.
#[test]
fn after_the_cutover_dav_counts_radicale_and_the_mapping_names_each_store() {
    let fx = Fixture::new();
    address_book(&fx, INFO_ID, 3);
    let bob = webmail_account();
    assert_eq!(
        dav_items(&fx, &xpanel_home(&bob).join(".caldav/collection-root")),
        Some((1, 3))
    );
    assert_eq!(dav_items(&fx, Path::new("/home/carol/.caldav")), None);

    let mut zero = bob.clone();
    zero.mailboxes.push(mailbox(
        "zero@example.test",
        "/home/bob/mail/example.test/zero",
        None,
        None,
        false,
    ));
    let store = |s: &str, n| (s.to_owned(), n);
    let contacts = Contacts {
        stores: BTreeMap::from([
            (
                "info@example.test".to_owned(),
                vec![
                    store("roundcube.contacts", 2),
                    store("/home/bob/etc/example.test/info.rcube.db", 1),
                ],
            ),
            (
                "sales@example.test".to_owned(),
                vec![store("cyberpanel.wm_contacts", 2)],
            ),
            (
                "zero@example.test".to_owned(),
                vec![store("roundcube.contacts", 0)],
            ),
        ]),
        entries: BTreeMap::new(),
        unread: Vec::new(),
    };
    let held = Held {
        service_users: vec![
            json!({"id": INFO_ID, "login": "info@example.test", "services": {"email": true}}),
        ],
        ..Held::default()
    };
    let rows = map_files(&fx, &zero, &held, "cpanel", &contacts, &[]);
    let got: Vec<(&str, Option<&str>, Option<&str>, MappingState)> = rows
        .iter()
        .map(|r| {
            (
                r.subject.as_str(),
                r.source.as_deref(),
                r.xpanel.as_deref(),
                r.state,
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            (
                "info@example.test in roundcube.contacts",
                Some("roundcube.contacts: 2 contacts"),
                Some("3 contacts"),
                MappingState::Same
            ),
            (
                "info@example.test in /home/bob/etc/example.test/info.rcube.db",
                Some("/home/bob/etc/example.test/info.rcube.db: 1 contacts"),
                Some("3 contacts"),
                MappingState::Same
            ),
            (
                "sales@example.test in cyberpanel.wm_contacts",
                Some("cyberpanel.wm_contacts: 2 contacts"),
                None,
                MappingState::NotCarried
            ),
            (
                "zero@example.test in roundcube.contacts",
                Some("roundcube.contacts: 0 contacts"),
                Some("0 contacts"),
                MappingState::Same
            ),
        ],
        "no address book loses nothing when there were no contacts"
    );
}

#[test]
fn an_api_that_refuses_every_change_is_not_healthy() {
    let read = |answer: &'static str| {
        let mut host = Fixture::new();
        host.answer_with(&["curl"], move |_, _| ok(answer));
        health(&host, "http://127.0.0.1:12083/api/health", None)
    };
    assert_eq!(read("{\"ok\":true}\n200"), Some(("200".to_owned(), true)));
    let quarantined = "{\"ok\":true,\"lifecycle\":\"quarantined\",\"writable\":false}\n200";
    assert_eq!(
        read(quarantined),
        Some(("200, quarantined".to_owned(), false))
    );
}

/// A mailbox with one contact in the old webmail: the conversion passes with it here and fails without it.
#[test]
fn one_contact_of_the_old_webmail_must_be_here() {
    let run = |here: Option<usize>, host_of_mail: &'static str| {
        let mut fx = Fixture::new();
        fx.answer_with(&["mariadb"], move |args, _| {
            let statement = arg_after(args, "-e").unwrap_or("");
            if !statement.contains("FROM `roundcube`.users") {
                return failed();
            }
            let row = |h: &str| hex::encode_upper(h);
            ok(format!(
                "{}\t1\t{}\n",
                row("info@example.test"),
                row(host_of_mail)
            ))
        });
        if let Some(cards) = here {
            address_book(&fx, INFO_ID, cards);
        }
        let mut bob = webmail_account();
        bob.domains = vec![domain("example.test", "primary", None, None)];
        let plan = plan_of(vec![bob.clone()], Vec::new());
        let contacts = Contacts::read(&fx, &plan, &["mariadb".to_owned()], Pass::After).unwrap();
        let held = Held {
            service_users: vec![
                json!({"id": INFO_ID, "login": "info@example.test", "services": {"email": true}}),
            ],
            ..Held::default()
        };
        let rows = map_files(&fx, &bob, &held, "hestia", &contacts, &[]);
        let of_mailbox = |r: &&Mapping| r.subject.starts_with("info@example.test");
        rows.iter()
            .filter(of_mailbox)
            .map(is_critical)
            .collect::<Vec<_>>()
    };
    assert_eq!(run(Some(1), "localhost"), [false]);
    assert_eq!(run(Some(0), "localhost"), [true]);
    assert_eq!(run(None, "ssl://mail.example.test"), [true]);
    // The user of another mail server has the same name and no mailbox here.
    assert!(run(None, "mail.elsewhere.example").is_empty());
}

/// Plesk's Horde and HestiaCP's SnappyMail hold contacts of the same mailbox beside Roundcube's.
#[test]
fn the_contacts_of_a_panels_second_webmail_count_too() {
    let run = |panel: Panel, database: &'static str, answers: bool| {
        let mut fx = Fixture::new();
        fx.answer_with(&["mariadb"], move |args, _| {
            let statement = arg_after(args, "-e").unwrap_or("");
            let row = |h: &str| hex::encode_upper(h);
            if statement.contains("information_schema.TABLES") {
                return ok(u8::from(statement.contains(database)).to_string() + "\n");
            }
            if statement.contains("FROM `roundcube`.users") {
                let (user, at) = (row("info@example.test"), row("localhost"));
                return ok(format!("{user}\t1\t{at}\n"));
            }
            if answers && statement.contains(&format!("FROM {database}.")) {
                return ok(format!("{}\t4\n", row("Info@example.test")));
            }
            failed()
        });
        let mut plan = plan_of(vec![webmail_account()], Vec::new());
        plan.detection.panel = panel;
        let found = Contacts::read(&fx, &plan, &["mariadb".to_owned()], Pass::Before).unwrap();
        (found.total("info@example.test"), found.unread.len())
    };
    assert_eq!(run(Panel::Plesk, "horde", true), (Some(5), 0));
    assert_eq!(run(Panel::Hestia, "snappymail", true), (Some(5), 0));
    // A panel's former webmail is not asked by the import either.
    assert_eq!(run(Panel::Cpanel, "horde", true), (Some(1), 0));
    // One that is there and gives no number is named.
    assert_eq!(run(Panel::Plesk, "horde", false), (Some(1), 1));
}

/// The webmail checks of a mailbox whose file is as `source` leaves it before the cutover and `later` after it, with
/// `here` contacts in xPanel's address book, and whether the run fails.
fn webmail_run(
    source: impl Fn(&Fixture),
    later: impl Fn(&Fixture),
    here: Option<usize>,
) -> (Vec<Check>, bool) {
    let mut fx = Fixture::new();
    fx.answer(&["mariadb"], "");
    std::fs::create_dir_all(fx.root_path().join("home/bob/etc/example.test")).unwrap();
    std::fs::create_dir_all(fx.root_path().join("var/lib/xpanel-inplace")).unwrap();
    let mut bob = webmail_account();
    bob.mailboxes.truncate(1);
    let plan = plan_of(vec![bob], Vec::new());
    let only = |checks: Vec<Check>| -> Vec<Check> {
        checks.into_iter().filter(|c| c.kind == "webmail").collect()
    };
    source(&fx);
    let before = only(probe(&fx, &plan, Pass::Before).expect("probe"));
    later(&fx);
    if let Some(cards) = here {
        address_book(&fx, INFO_ID, cards);
        fx.answer(
            &["xwhmapi", "GET", "/api/accounts/bob"],
            &data(json!({"account": {"id": "a1"}})),
        )
        .answer(
            &["xwhmapi", "GET", "/api/service-users"],
            &data(json!({"serviceUsers": [
                {"id": INFO_ID, "login": "info@example.test", "services": {"email": true}}]})),
        );
    }
    let now = only(probe(&fx, &plan, Pass::After).expect("probe"));
    let checks = compare(Pass::After, &before, now);
    let checked = (checks.iter()).any(|c| c.critical && c.state == CheckState::Failed);
    let mapped = mapping(&fx, &plan).expect("mapping");
    let mapped = (mapped.iter()).any(|m| m.kind == "webmail" && is_critical(m));
    (checks, checked || mapped)
}

const INFO_FILE: &str = "/home/bob/etc/example.test/info.rcube.db";

#[test]
fn a_webmail_file_that_its_owner_damaged_or_planted_is_named_and_fails_no_run() {
    let pipe = |fx: &Fixture| {
        let at = fx.root_path().join(INFO_FILE.trim_start_matches('/'));
        nix::unistd::mkfifo(&at, nix::sys::stat::Mode::from_bits_truncate(0o600)).unwrap();
    };
    let text = |fx: &Fixture| {
        fx.file(INFO_FILE, "no database");
    };
    let endless = |fx: &Fixture| {
        let at = fx.root_path().join(INFO_FILE.trim_start_matches('/'));
        let db = rusqlite::Connection::open(at).unwrap();
        db.execute_batch("CREATE VIEW contacts AS WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n) SELECT 0 AS del FROM n;")
            .unwrap();
    };
    let sources: [&dyn Fn(&Fixture); 3] = [&pipe, &text, &endless];
    for source in sources {
        let (checks, fails) = webmail_run(source, |_| {}, None);
        assert!(!fails, "{checks:?}");
        let [named] = &checks[..] else {
            panic!("{checks:?}")
        };
        assert_eq!(
            named.subject,
            "info@example.test in etc/example.test/info.rcube.db"
        );
        assert_eq!(named.state, CheckState::NotProbed);
        assert!(named.detail.as_deref().unwrap().contains("is damaged"));
    }
}

#[test]
fn contacts_that_were_counted_and_are_not_here_fail_the_run() {
    let three = |fx: &Fixture| rcube_file(fx, INFO_FILE, 3, 1);
    let spoiled = |fx: &Fixture| {
        fx.file(INFO_FILE, "no database");
    };
    assert!(!webmail_run(three, |_| {}, Some(3)).1);
    assert!(webmail_run(three, |_| {}, Some(0)).1);
    assert!(webmail_run(three, |_| {}, None).1);
    // The number of the time before the cutover counts, whatever became of the file since.
    assert!(webmail_run(three, spoiled, None).1);
    assert!(!webmail_run(three, spoiled, Some(3)).1);
}

/// The run counts what the calendar server holds, and fails when one of the entries is not here.
#[test]
fn calendar_entries_that_were_counted_and_are_not_here_fail_the_run() {
    let run = |held: usize, damaged: bool| {
        let mut fx = Fixture::new();
        fx.answer(&["mariadb"], "");
        let old = "/home/bob/.caldav/info@example.test/calendar";
        for n in 1..=2 {
            let text = TASK.replace("UID:1", &format!("UID:{n}"));
            fx.file(&format!("{old}/{n}.ics"), &text);
        }
        if damaged {
            fx.file(&format!("{old}/3.ics"), "BEGIN:VCALENDAR");
        }
        let plan = plan_of(vec![webmail_account()], Vec::new());
        let before = probe(&fx, &plan, Pass::Before).unwrap();
        for n in 0..held {
            let root = "/home/bob/.caldav/collection-root";
            fx.file(&format!("{root}/{INFO_ID}/calendar/{n}.ics"), TASK);
        }
        let now = probe(&fx, &plan, Pass::After).unwrap();
        let checks = compare(Pass::After, &before, now);
        let dav = find(&checks, "dav", "bob").clone();
        let named = checks.iter().any(|c| {
            c.state == CheckState::NotProbed
                && c.subject == "info@example.test in .caldav/info@example.test"
        });
        (dav.state, dav.critical, named)
    };
    assert_eq!(run(2, false), (CheckState::Passed, true, false));
    assert_eq!(
        run(3, false).0,
        CheckState::Passed,
        "a device added one here"
    );
    assert_eq!(run(1, false), (CheckState::Failed, true, false));
    assert_eq!(run(0, false).0, CheckState::Failed);
    assert_eq!(run(2, true), (CheckState::Passed, true, true));
}

/// The disk of this server is full, say: that is no fault of the file, and nothing may be taken for carried.
#[test]
fn a_count_that_this_server_cannot_make_fails_the_run() {
    let mut fx = Fixture::new();
    fx.answer(&["mariadb"], "");
    rcube_file(&fx, INFO_FILE, 3, 0);
    let plan = plan_of(vec![webmail_account()], Vec::new());
    let before = probe(&fx, &plan, Pass::Before).unwrap();
    std::fs::remove_dir(fx.root_path().join("var/lib/xpanel-inplace")).unwrap();
    for pass in [Pass::Before, Pass::After] {
        let said = probe(&fx, &plan, pass).unwrap_err().to_string();
        assert!(said.contains("info@example.test"), "{said}");
    }
    assert!(mapping(&fx, &plan).is_err());
    // A return is at its end by then, so it says which mailbox gave no answer.
    let again = probe(&fx, &plan, Pass::BeforeAgain).unwrap();
    let again = compare(Pass::BeforeAgain, &before, again);
    let contacts = find(&again, "webmail", "info@example.test");
    assert_eq!(
        (contacts.state, contacts.critical),
        (CheckState::Failed, true)
    );
}

/// A database of the old webmail that is there and gives no number is named; one that is not there is not.
#[test]
fn a_webmail_database_that_gives_no_number_is_named() {
    let mut fx = Fixture::new();
    fx.answer_with(&["mariadb"], |args, _| {
        let statement = arg_after(args, "-e").unwrap_or("");
        if !statement.contains("information_schema.TABLES") {
            return failed();
        }
        let there = statement.contains("'roundcube'") || statement.contains("'cyberpanel'");
        ok(format!("{}\n", u8::from(there)))
    });
    let plan = plan_of(vec![webmail_account()], Vec::new());
    let read = Contacts::read(&fx, &plan, &["mariadb".to_owned()], Pass::Before).unwrap();
    let named: Vec<&str> = read
        .unread
        .iter()
        .map(|(store, _)| store.as_str())
        .collect();
    assert_eq!(named, ["roundcube.contacts", "cyberpanel.wm_contacts"]);
}

#[test]
fn a_first_page_names_the_inner_pages_and_files_to_ask() {
    let page = r##"<html><head><LINK rel="stylesheet" href="/theme/a.css?v=3"><link rel="icon" href="/favicon.ico">
        <script src='js/site.js'></script><script>if (a<b) go()</script></head><body>
        <a href="/">home</a> <a href="#top">top</a> <a class=x href=forum/index.php>forum</a>
        <a href="https://example.test/news/one?id=1&amp;page=2#c4">news</a> <a href="/news/two">news</a>
        <a href="//example.test/about.html">about</a> <a href="?lang=ar">Arabic</a> <a href="/contact">contact</a>
        <a href="https://elsewhere.test/x">out</a> <a href="mailto:a@example.test">mail</a>
        <a href="/shop?add-to-cart=5">buy</a> <a href="/user.php?do=logout">out</a> <a href="/files/big.zip">file</a>
        <img data-src="/late.png" src="/img/logo.png"><img src="/img/two.png"></body></html>"##;
    assert_eq!(
        inner_links("https://example.test/", page),
        [
            "https://example.test/forum/index.php",
            "https://example.test/news/one?id=1&page=2",
            "https://example.test/about.html",
            "https://example.test/?lang=ar",
            "https://example.test/theme/a.css?v=3",
            "https://example.test/js/site.js",
        ]
    );
    // A page below a folder names its neighbours without that folder.
    assert_eq!(
        inner_links(
            "http://www.example.test/blog/index.php?x=/y",
            "<a href='post.php'>"
        ),
        ["http://www.example.test/blog/post.php"]
    );
}

#[test]
fn inner_pages_that_answered_before_the_cutover_are_asked_again_after_it() {
    // What each inner page answers, by the last letter of its address.
    let server = |said: &'static [(char, &'static str)]| {
        let mut fx = Fixture::new();
        fx.answer(&["hostname", "-I"], "192.0.2.10\n")
            .answer_with(&["curl"], |args, _| {
                let page = "<a href=/a><a href=/b><a href=/c><a href=/d>";
                let url = args.last().expect("the address");
                match args.iter().any(|a| a == "-") {
                    true => ok(format!("{page}\n{url}\n200 after 0 redirects")),
                    false => ok("200 after 0 redirects"),
                }
            })
            .answer_with(&["openssl"], |_, _| failed())
            .answer_with(&["xargs"], move |args, input| {
                assert_eq!(args.last().map(String::as_str), Some("127.0.0.1"));
                let asked = String::from_utf8(input.expect("the addresses").to_vec()).unwrap();
                let line = |url: &str| {
                    let page = said.iter().find(|(page, _)| url.ends_with(*page));
                    page.map(|(_, status)| format!("{status} {url}\n"))
                };
                ok(asked.lines().filter_map(line).collect::<String>())
            });
        fx
    };
    let mut bob = account("bob");
    bob.domains = vec![
        domain("example.test", "primary", None, None),
        domain("alias.test", "alias", Some("example.test"), None),
    ];
    let plan = plan_of(vec![bob], Vec::new());
    // One is missing already, and one leads to a sign-in: that is an answer.
    let old = server(&[('a', "200"), ('b', "302"), ('c', "200"), ('d', "404")]);
    let before = probe(&old, &plan, Pass::Before).expect("probe");
    let pages: Vec<&Check> = before.iter().filter(|c| c.kind == "pages").collect();
    assert_eq!(pages.len(), 1, "an alias shows the pages of its site");
    assert_eq!(pages[0].before.as_deref(), Some("3 answer"));
    let urls = "https://example.test/a https://example.test/b https://example.test/c";
    assert_eq!(pages[0].detail.as_deref(), Some(urls));

    let judged = |now: &'static [(char, &'static str)]| {
        let now = inner_pages_again(&server(now), Pass::After, &before);
        let c = find(&compare(Pass::After, &before, now), "pages", "example.test").clone();
        (c.state, c.critical, c.detail.unwrap_or_default())
    };
    let same = judged(&[('a', "200"), ('b', "302"), ('c', "200")]);
    assert_eq!(same, (CheckState::Passed, true, String::new()));
    let one_lost = judged(&[('a', "200"), ('b', "302"), ('c', "500")]);
    let detail = "3 answer before, 2 answer now: https://example.test/c 500";
    assert_eq!(one_lost, (CheckState::Failed, false, detail.to_owned()));
    let (state, critical, detail) = judged(&[('a', "500"), ('b', "302")]);
    assert_eq!(
        (state, critical),
        (CheckState::Failed, true),
        "most of them"
    );
    assert!(
        detail.ends_with("/a 500, https://example.test/c no answer"),
        "{detail}"
    );
    // A server without a list to ask is not asked.
    assert!(inner_pages_again(&Fixture::new(), Pass::After, &[]).is_empty());
}

#[test]
fn a_closed_submission_port_gives_the_reason_xpanel_gives() {
    let said = |open: &[&str]| {
        let mut fx = Fixture::new();
        let open: Vec<String> = open.iter().map(|u| (*u).to_owned()).collect();
        fx.answer_with(&["curl"], move |args, _| Output {
            status: 0,
            stdout: Vec::new(),
            stderr: if args.last().is_some_and(|u| open.contains(u)) {
                b"< 220 host ESMTP ready\n".to_vec()
            } else {
                b"* Failed to connect\n".to_vec()
            },
        })
        .answer(
            &["xwhmapi", "GET", "/api/server/services/certificates"],
            r#"{"status":200,"data":{"mailClosed":"no certificate; get one"}}"#,
        );
        let check = submission(&fx, "192.0.2.10");
        (check.state, check.detail)
    };
    let (clear, tls) = ("smtp://192.0.2.10:587/", "smtps://192.0.2.10:465/");
    assert_eq!(said(&[clear, tls]), (CheckState::Passed, None));
    for open in [&[][..], &[clear], &[tls]] {
        assert_eq!(
            said(open),
            (
                CheckState::Failed,
                Some("no certificate; get one".to_owned())
            )
        );
    }
}
