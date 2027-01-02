//! CloudPanel 2.5, read on a lab server: what it installs and owns, and its sites from its own
//! SQLite records. Each site has a Linux login of its own, so each is an account. It runs the
//! server's MariaDB, and its own builds of nginx, PHP, Varnish and ProFTPD under the names of the
//! system's packages. It has no mail server and no name server.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::aapanel::{Row, rows_of, value};
use super::{exists, notice, passwd, read_text, run_quiet, stack, valid_user};
use crate::error::{LifecycleError, Result};
use crate::inplace::model::{
    Account, Host, Notice, Output, Panel, PanelFacts, Retired, ServerFacts,
};
use crate::inplace::system;

const DATABASE: &str = "/home/clp/htdocs/app/data/db.sq3";

pub const FACTS: PanelFacts = PanelFacts {
    panel: Panel::Cloudpanel,
    markers: &[DATABASE],
    version_file: None,
    monitor_units: &[],
    units: &[
        "clp-agent",
        "clp-nginx",
        "clp-php-fpm",
        "varnish",
        "varnishncsa",
    ],
    // Its other builds are known by their version ([`built`]). The script of its own package deletes
    // every site when the package is removed, and the databases' folder when it is purged.
    packages: &["cloudpanel"],
    package_sources: &["/etc/apt/sources.list.d/packages.cloudpanel.io.list"],
    paths: &[
        "/home/clp",
        "/etc/cron.d/clp",
        // Its tasks at a cloud provider: snapshots of the machine.
        "/etc/cron.d/clp-*",
        "/etc/sudoers.d/cloudpanel",
        "/etc/apt/preferences.d/00packages.cloudpanel.io.pref",
        "/etc/apt/trusted.gpg.d/cloudpanel-keyring.gpg",
        "/etc/update-motd.d/10-cloudpanel",
        "/usr/lib/systemd/system/clp-*.service",
        "/usr/sbin/clp-agent",
        // Its sites, their certificates and passwords, and settings that name modules of its build.
        "/etc/nginx",
        // The pools name logins that change, and what is switched on modules its builds alone have.
        "/etc/php",
        "/var/lib/php/modules",
        "/etc/varnish",
        "/var/lib/varnish",
        "/var/log/varnish",
    ],
    system_users: &["clp"],
    databases: &[],
    mail_roots: &[],
    // Each site's are in its home.
    backups: &[],
    logs: &[],
    webmail: &[],
    unmount: None,
    // Its database server is the system's, set up by it.
    settings: &["/etc/mysql", "/var/lib/ucf"],
    cron_marks: &["/home/clp/", "clpctl"],
    measured: Some("CloudPanel 2.5.4 on Ubuntu 24.04"),
};

/// Whether a package of this version is a build of CloudPanel's own (`8.4.28-1+clp-noble`). The
/// system's package of the same name takes its place: CloudPanel's would get no update once its
/// source is gone, and that source offers the newest version alone, so the way back needs it held.
pub(super) fn built(version: &str) -> bool {
    version.contains("+clp-")
}

fn rows(host: &dyn Host, table: &str) -> Result<Vec<Row>> {
    let unread = |why: String| {
        LifecycleError::prerequisite(
            "INPLACE_CLOUDPANEL_RECORDS",
            format!("CloudPanel's records in {DATABASE} cannot be read: {why}"),
        )
    };
    rows_of(&host.path(Path::new(DATABASE)), table)
        .map_err(|e| unread(e.to_string()))?
        .ok_or_else(|| unread(format!("they have no table {table}")))
}

/// `2.5.4` of the package's `2.5.4-3+clp-noble`.
pub(super) fn version(host: &dyn Host) -> Option<String> {
    let said = run_quiet(host, &["dpkg-query", "-W", "-f=${Version}", "cloudpanel"])?;
    let version = stack::upstream_version(String::from_utf8_lossy(&said.stdout).trim());
    (said.ok() && !version.is_empty()).then_some(version)
}

/// The email of the panel's first administrator. It keeps no name servers.
pub(super) fn identity(host: &dyn Host) -> ServerFacts {
    let users = rows(host, "user").unwrap_or_default();
    let admin = users.iter().find(|u| value(u, "role") == "ROLE_ADMIN");
    ServerFacts {
        admin_email: admin
            .map(|u| value(u, "email").to_owned())
            .filter(|email| !email.is_empty()),
        ..ServerFacts::default()
    }
}

/// The login of every site the system has one for. The reader names the sites it has none for.
pub(super) fn accounts(host: &dyn Host) -> Result<Vec<String>> {
    let users = passwd(host);
    let sites = rows(host, "site")?;
    let logins: BTreeSet<&str> = sites.iter().map(|s| value(s, "user")).collect();
    Ok(logins
        .into_iter()
        .filter(|login| valid_user(login) && users.contains_key(*login))
        .map(str::to_owned)
        .collect())
}

/// Adds the files the panel wrote for each site outside its home: its tasks, which the account gets
/// from the panel's records, and the rotation of its logs. One of the same name that an administrator
/// wrote stays.
pub(super) fn retire(host: &dyn Host, accounts: &[Account], retired: &mut Retired) -> Result<()> {
    let (sites, tasks) = (rows(host, "site")?, rows(host, "cron_job")?);
    for account in accounts {
        let login = account.source_login();
        let site = sites.iter().find(|s| value(s, "user") == login);
        let has_tasks = site.is_some_and(|s| {
            let of_site = |t: &&Row| value(t, "site_id") == value(s, "id");
            tasks.iter().any(|t| of_site(&t))
        });
        let cron = format!("/etc/cron.d/{login}");
        if has_tasks && exists(host, &cron) {
            retired.paths.push(PathBuf::from(cron));
        }
        let rotation = format!("/etc/logrotate.d/{login}");
        let logs = format!("{}/logs/*/*.log", account.home.display());
        if read_text(host, &rotation).is_some_and(|text| text.contains(&logs)) {
            retired.paths.push(PathBuf::from(rotation));
        }
    }
    Ok(())
}

/// What the sites used at CloudPanel and xPanel does not give them.
pub(super) fn ending_notices(accounts: &[Account], out: &mut Vec<Notice>) {
    if !accounts.is_empty() {
        out.push(notice(
            "web-settings-leave",
            "/etc/nginx leaves with the old panel. What its site files say comes along as far as each account's report names it; files an administrator keeps there beside them do not: look through them first",
            Some("/etc/nginx"),
        ));
    }
}

/// Root's sign-in to the database server, from the panel, which keeps its password encrypted. None
/// where root signs in through the socket, or where the panel's server is another machine.
pub(super) fn sign_in(host: &dyn Host) -> Option<String> {
    let client = super::mysql_program(host);
    let asks = [
        &client,
        "--no-defaults",
        "--protocol=SOCKET",
        "-e",
        "SELECT 1",
    ];
    if run_quiet(host, &asks).is_some_and(|o| o.ok()) {
        return None;
    }
    let said = run_quiet(host, &["clpctl", "db:show:master-credentials"]).filter(Output::ok)?;
    sign_in_of(&String::from_utf8_lossy(&said.stdout))
}

/// Whether the database server has no root at the socket, as CloudPanel leaves it.
pub fn lacks_socket(host: &dyn Host) -> Result<bool> {
    let found = system::sql(
        host,
        "SELECT Host FROM mysql.user WHERE User = 'root' AND Host = 'localhost';\n",
    )?;
    Ok(found.is_empty())
}

/// Makes root at the socket, where xPanel's installer and programs sign in. It takes the password of
/// the root that signs in now too: the server reads 127.0.0.1 as `localhost`, so that root's own
/// sign-in reaches this one from here on. The undo of the database users, which root is recorded
/// with, takes it away.
pub fn open_socket(host: &dyn Host) -> Result<()> {
    if lacks_socket(host)? {
        system::sql(
            host,
            "SELECT CONCAT('CREATE USER root@localhost IDENTIFIED VIA unix_socket OR ', \
             IF(plugin = '', 'mysql_native_password', plugin), ' USING ', \
             QUOTE(authentication_string)) INTO @made FROM mysql.user \
             WHERE CONCAT(User, '@', Host) = CURRENT_USER();\n\
             EXECUTE IMMEDIATE @made;\n\
             GRANT ALL PRIVILEGES ON *.* TO root@localhost WITH GRANT OPTION;\n",
        )?;
    }
    Ok(())
}

/// Starts again what pm2 ran for the accounts, by the task each has for a restart of the server: the
/// programs of a login end when it changes. pm2 passes by what runs already. Outside the rollback's
/// own unit, whose end would take them along.
pub fn start_applications(host: &dyn Host, accounts: &[Account]) -> Result<()> {
    let by_pm2 = |a: &&Account| a.applications.iter().any(|x| x.running && x.unit.is_none());
    for login in accounts.iter().filter(by_pm2).map(Account::source_login) {
        let tasks = read_text(host, &format!("/var/spool/cron/crontabs/{login}"));
        let mut settings = Vec::new();
        for line in tasks.unwrap_or_default().lines().map(str::trim) {
            if let Some(task) = line.strip_prefix("@reboot") {
                if task.contains("pm2") && task.contains("resurrect") {
                    let uid = format!("--uid={login}");
                    let mut argv = vec!["systemd-run", "-q", "--collect", "-p", "Type=oneshot"];
                    argv.extend(["-p", "RemainAfterExit=yes", &uid]);
                    argv.extend(settings.iter().map(String::as_str));
                    argv.extend(["/bin/sh", "-c", task.trim()]);
                    system::run_ok(host, &argv)?;
                }
            } else if let Some((name, value)) = line.split_once('=')
                && name
                    .trim()
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                let value = value.trim().trim_matches(['"', '\'']);
                settings.push(format!("--setenv={}={value}", name.trim()));
            }
        }
    }
    Ok(())
}

/// What of this server the conversion does not know how to take over: each is a refusal, given before
/// anything changes.
pub(super) fn unsupported(host: &dyn Host, version: Option<&str>) -> Result<Vec<Notice>> {
    let mut out = Vec::new();
    let mut say = |why: String| out.push(notice("panel-shape-unsupported", why, None));
    let version = version.unwrap_or("of an unknown version");
    if !version.starts_with("2.5.") {
        say(format!(
            "CloudPanel {version} is on this server, and the conversion knows the records of CloudPanel 2.5 only: update the panel first"
        ));
    }
    let sites = rows(host, "site")?;
    let of = |kind: &str| -> String {
        let those = sites.iter().filter(|s| value(s, "type") == kind);
        let names: Vec<&str> = those.map(|s| value(s, "domain_name")).collect();
        names.join(", ")
    };
    for (kind, what) in [
        ("reverse-proxy", "pass their visitors on to another address"),
        ("python", "run on Python"),
    ] {
        let names = of(kind);
        if !names.is_empty() {
            say(format!(
                "these sites {what}, which the conversion does not take over yet, and nobody would answer for them afterwards: {names}. Move each to another server, or delete it in CloudPanel and set it up again after the conversion"
            ));
        }
    }
    Ok(out)
}

/// The client's settings of the table `| Password | ... |` the panel prints.
fn sign_in_of(table: &str) -> Option<String> {
    let cell = |name: &str| {
        table.lines().find_map(|line| {
            let (key, value) = line
                .trim()
                .strip_prefix('|')?
                .strip_suffix('|')?
                .split_once('|')?;
            (key.trim() == name).then(|| value.trim().to_owned())
        })
    };
    let (at, port, password) = (cell("Host")?, cell("Port")?, cell("Password")?);
    let here = matches!(at.as_str(), "127.0.0.1" | "localhost") && cell("User Name")? == "root";
    if !here
        || port.parse::<u16>().is_err()
        || password.is_empty()
        || password.contains(char::is_control)
    {
        return None;
    }
    let quoted = password.replace('\\', "\\\\").replace('"', "\\\"");
    // By the address: on its own servers root has no login at the socket.
    Some(format!(
        "[client]\nuser=root\npassword=\"{quoted}\"\nprotocol=TCP\nhost=127.0.0.1\nport={port}\nloose-ssl-verify-server-cert=0\n"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inplace::model::Application;
    use crate::inplace::panels::fixture::{Fixture, account};

    /// The tables and columns are those of a CloudPanel 2.5.4.
    fn server() -> Fixture {
        let fx = Fixture::new();
        fx.file(DATABASE, "").file(
            "/etc/passwd",
            "root:x:0:0::/root:/bin/bash\nclp:x:1000:1000::/home/clp:/usr/sbin/nologin\n\
             shop-web:x:1001:1001::/home/shop-web:/bin/bash\nblog:x:1002:1002::/home/blog:/bin/bash\n",
        );
        rusqlite::Connection::open(fx.path(Path::new(DATABASE)))
            .and_then(|db| {
                db.execute_batch(
                    "CREATE TABLE site (id INTEGER PRIMARY KEY, type TEXT, domain_name TEXT, user TEXT);
                     INSERT INTO site (type, domain_name, user) VALUES ('php', 'shop.example', 'shop-web'),
                       ('static', 'blog.example', 'blog'), ('php', 'gone.example', 'gone');
                     CREATE TABLE cron_job (id INTEGER PRIMARY KEY, site_id INTEGER, command TEXT);
                     INSERT INTO cron_job (site_id, command) VALUES (1, 'true');
                     CREATE TABLE user (id INTEGER PRIMARY KEY, email TEXT, role TEXT);
                     INSERT INTO user (email, role) VALUES ('one@example.test', 'ROLE_USER'),
                       ('admin@example.test', 'ROLE_ADMIN');",
                )
            })
            .expect("records");
        fx
    }

    #[test]
    fn its_records_name_each_site_with_a_login_and_the_administrator() {
        let mut fx = server();
        fx.answer(&["dpkg-query"], "2.5.4-3+clp-noble");
        assert_eq!(accounts(&fx).expect("accounts"), ["blog", "shop-web"]);
        assert_eq!(version(&fx).as_deref(), Some("2.5.4"));
        let said = identity(&fx);
        assert_eq!(said.admin_email.as_deref(), Some("admin@example.test"));
        assert!(said.hostname.is_none() && said.nameservers.is_none());
        let why = accounts(&Fixture::new()).expect_err("no records");
        assert_eq!(why.code(), "INPLACE_CLOUDPANEL_RECORDS");
    }

    #[test]
    fn a_return_starts_what_pm2_ran_by_the_logins_own_task() {
        let mut fx = server();
        fx.answer(&["systemd-run"], "");
        fx.file(
            "/var/spool/cron/crontabs/app",
            "# A=b\nPATH=/home/app/bin:/usr/bin\n0 3 * * * X=1 night\n@reboot other\n@reboot pm2 resurrect &> /dev/null\n",
        )
        .file("/var/spool/cron/crontabs/shop-web", "@reboot pm2 resurrect\n");
        let mut app = account("app");
        app.applications = vec![Application {
            site: "app.example".into(),
            folder: "/home/app/htdocs/app.example".into(),
            running: true,
            unit: None,
        }];
        start_applications(&fx, &[app, account("shop-web")]).expect("start");
        assert_eq!(
            fx.calls(),
            [[
                "systemd-run",
                "-q",
                "--collect",
                "-p",
                "Type=oneshot",
                "-p",
                "RemainAfterExit=yes",
                "--uid=app",
                "--setenv=PATH=/home/app/bin:/usr/bin",
                "/bin/sh",
                "-c",
                "pm2 resurrect &> /dev/null"
            ]]
        );
    }

    #[test]
    fn a_site_nothing_would_answer_for_and_another_version_are_refused() {
        let fx = server();
        let refused = |version: &str| -> Vec<String> {
            let said = unsupported(&fx, Some(version)).expect("records");
            said.into_iter().map(|n| n.message).collect()
        };
        assert!(refused("2.5.4").is_empty(), "PHP and static sites");
        assert!(refused("2.4.2")[0].starts_with("CloudPanel 2.4.2 "));
        rusqlite::Connection::open(fx.path(Path::new(DATABASE)))
            .and_then(|db| {
                db.execute_batch(
                    "INSERT INTO site (type, domain_name, user) VALUES
                       ('reverse-proxy', 'gate.example', 'gate'), ('nodejs', 'app.example', 'app')",
                )
            })
            .expect("records");
        let said = refused("2.5.4");
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(said[0].contains("gate.example") && !said[0].contains("app.example"));
    }

    /// Its tasks would run twice and logrotate would stop at a login that is gone; what an
    /// administrator wrote under the same name goes on.
    #[test]
    fn the_files_it_wrote_for_a_site_leave_and_an_administrators_of_the_same_name_stay() {
        let fx = server();
        fx.file("/etc/cron.d/shop-web", "* * * * * shop-web true\n")
            .file("/etc/cron.d/blog", "* * * * * blog own\n")
            .file(
                "/etc/logrotate.d/shop-web",
                "/home/shop-web/logs/*/*.log {\n  su root root\n}\n",
            )
            .file("/etc/logrotate.d/blog", "/srv/blog/own.log {\n}\n");
        let mut retired = Retired::default();
        retire(&fx, &[account("shop-web"), account("blog")], &mut retired).expect("retire");
        assert_eq!(
            retired.paths,
            [
                PathBuf::from("/etc/cron.d/shop-web"),
                PathBuf::from("/etc/logrotate.d/shop-web")
            ]
        );
    }

    #[test]
    fn its_builds_are_told_from_the_systems_packages_by_their_version() {
        for own in [
            "1.30.9+clp-noble",
            "8.4.28-1+clp-noble",
            "7.5.0-1+clp-noble",
        ] {
            assert!(built(own), "{own}");
        }
        for other in ["1.24.0-2ubuntu7.5", "1:10.11.14-0ubuntu0.24.04.1"] {
            assert!(!built(other), "{other}");
        }
    }

    #[test]
    fn root_signs_in_by_the_panels_password_only_where_the_socket_refuses_and_the_server_is_here() {
        let table = |host: &str, password: &str| {
            format!(
                "+-----------+-----------+\n| Host      | {host} |\n| Port      | 3306      |\n\
                 | User Name | root      |\n| Password  | {password} |\n+-----------+-----------+\n"
            )
        };
        assert_eq!(
            sign_in_of(&table("127.0.0.1", r#"a|"b\c"#)).as_deref(),
            Some(
                "[client]\nuser=root\npassword=\"a|\\\"b\\\\c\"\nprotocol=TCP\nhost=127.0.0.1\nport=3306\nloose-ssl-verify-server-cert=0\n"
            )
        );
        assert_eq!(sign_in_of(&table("db.example.test", "a")), None);
        assert_eq!(sign_in_of("No active database server."), None);

        let mut fx = server();
        fx.answer(
            &["clpctl", "db:show:master-credentials"],
            &table("127.0.0.1", "a"),
        );
        assert!(sign_in(&fx).is_some(), "the socket refuses root");
        fx.answer(&["mysql", "--no-defaults", "--protocol=SOCKET"], "1\n");
        fx.answer(&["mariadb", "--no-defaults", "--protocol=SOCKET"], "1\n");
        assert!(sign_in(&fx).is_none(), "the socket lets root in");
    }
}
