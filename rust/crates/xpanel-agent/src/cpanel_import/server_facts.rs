//! Names what the source server said of the account and an import does not move: the review shows
//! it before the import starts.

use super::*;

/// Programs that serve the account as part of the old server: this one has its own of each.
const OF_THE_SERVER: &[&str] = &[
    "(sd-pam)",
    "-bash",
    "CROND",
    "apache2",
    "awk",
    "bash",
    "cagefsctl",
    "cpaneld",
    "cpanellogd",
    "cron",
    "crond",
    "curl",
    "gzip",
    "httpd",
    "litespeed",
    "lshttpd",
    "lveps",
    "nginx",
    "openlitespeed",
    "postdrop",
    "proftpd",
    "ps",
    "pure-ftpd",
    "rsync",
    "sh",
    "sleep",
    "sort",
    "sudo",
    "tar",
    "vsftpd",
    "wget",
];

/// The same, where the name goes on with a version or the part a program plays, such as `lsphp82`,
/// `imap-login` and `sshd-session`.
const FAMILIES: &[&str] = &[
    "cagefs",
    "cpsrvd",
    "dbus",
    "ea-php",
    "exim",
    "imap",
    "lmtp",
    "lsphp",
    "managesieve",
    "php",
    // Each program that pm2 keeps running is named itself.
    "PM2 v",
    "pop3",
    "sftp",
    "sshd",
    "systemd",
];

/// `<file>: <schedule> <user> <command>` with the command's program alone.
fn task_of(line: &str) -> String {
    let (file, task) = line.split_once(": ").unwrap_or(("", line));
    let words: Vec<&str> = task.split_whitespace().collect();
    // The time and the user.
    let head = if task.starts_with('@') { 2 } else { 6 };
    let (when, command) = words.split_at(head.min(words.len()));
    format!(
        "{file}: {} {}",
        when.join(" "),
        program_of(&command.join(" "))
    )
}

/// Adds the database users `users` of the source's server (`databaseUsers` of its facts) that have
/// rights on a database of the plan and are not in it: one made by SQL is in no record of cPanel.
/// A login with rights outside the account belongs to the server, so it is named and stays there.
pub(super) fn add_db_users(read: &mut ReadResult, users: &Value) {
    let Some(grants) = users["grants"].as_str() else {
        return;
    };
    let named = |list: &str| -> BTreeMap<String, String> {
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        let rows = read.plan[list].as_array().into_iter().flatten();
        rows.map(|r| (text(&r["sourceName"]), text(&r["name"])))
            .collect()
    };
    let (databases, planned) = (named("databases"), named("dbUsers"));
    let account = read.plan["sourceUsername"].as_str().unwrap_or_default();
    let short: String = account.chars().take(8).collect();
    let all = super::parse_grants(&grants.replace('\n', ";\n")).grants;
    let moves = |g: &super::ParsedGrant| {
        let database = g.database.as_ref();
        database.is_some_and(|d| databases.contains_key(d))
    };
    // cPanel heads the name of each database with the account's, or with the first eight letters of it.
    let of_the_account = |g: &super::ParsedGrant| {
        let name = g.pattern.replace('\\', "");
        let head = name.split_once('_').map(|(head, _)| head);
        moves(g) || head.is_some_and(|h| h == account || h == short)
    };
    let of_the_server: BTreeSet<&str> = all
        .iter()
        .filter(|g| g.privileges.iter().any(|p| p != "USAGE") && !of_the_account(g))
        .map(|g| g.user.as_str())
        .collect();
    let (left, wanted): (BTreeSet<String>, BTreeSet<String>) = all
        .iter()
        .filter(|g| moves(g))
        .map(|g| g.user.clone())
        // cPanel's own: the ones it makes for a session. The account's login is never planned.
        .filter(|u| !["cpses_", "cptmpdb_"].iter().any(|p| u.starts_with(p)))
        .filter(|u| !planned.contains_key(u) && u != account)
        .partition(|u| of_the_server.contains(u.as_str()));
    let of_wanted = |line: &&str| {
        let users = super::parse_grants(line).users;
        users.iter().any(|(user, _)| wanted.contains(user))
    };
    let texts = |v: &Value| -> Vec<String> {
        let all = v.as_array().into_iter().flatten();
        all.filter_map(|t| t.as_str().map(str::to_owned)).collect()
    };
    let mut s = super::ReadState {
        source_user: account.to_owned(),
        // An address of the server itself means localhost here.
        related_ips: [
            texts(&users["own"]),
            texts(&read.plan["account"]["sourceIps"]),
        ]
        .concat(),
        target: read.plan["account"]["username"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        grants: Some(
            grants
                .lines()
                .filter(of_wanted)
                .collect::<Vec<_>>()
                .join(";\n"),
        ),
        db_auth: Some(users["auth"].to_string()),
        ..Default::default()
    };
    let mut remote = formats::RemoteHosts::new();
    let found = super::granted_db_users(&mut s, &databases, &mut remote);
    if let Some(all) = read.plan["dbUsers"].as_array_mut() {
        all.extend(found);
    }
    // The list of remote addresses opens to every database user, so these count for it too.
    let list = |v: &Value| v.as_array().cloned().unwrap_or_default();
    for host in list(&read.plan["remoteDbHosts"]) {
        let held = remote.entry(host.as_str().unwrap_or_default().to_owned());
        held.or_default().extend(planned.keys().cloned());
    }
    let opened = |n: &Value| n["code"] == "remote-mysql-hosts-imported";
    read.unmapped.retain(|n| !opened(n));
    if let Some(warnings) = read.plan["warnings"].as_array_mut() {
        warnings.retain(|n| !opened(n));
    }
    let hosts = formats::remote_notice(&mut s, &remote, &list(&read.plan["dbUsers"]));
    read.plan["remoteDbHosts"] = json!(hosts);
    if !left.is_empty() {
        read.note(
            "review",
            "database-login-of-server",
            format!(
                "these database logins of the old server have rights outside this account, as the one of a backup or monitoring program has, so they do not become database users of the account; give each program that still needs one a login of its own here: {}",
                listed(&left.into_iter().collect::<Vec<_>>(), ", ", 1000)
            ),
        );
    }
    for said in s.warnings {
        let text = |key: &str| said[key].as_str().unwrap_or_default().to_owned();
        read.note("review", &text("code"), text("message"));
    }
}

/// SQL modes that refuse a statement a server without them takes.
const REFUSING: &[&str] = &[
    "ERROR_FOR_DIVISION_BY_ZERO",
    "NO_ZERO_DATE",
    "NO_ZERO_IN_DATE",
    "ONLY_FULL_GROUP_BY",
    "STRICT_ALL_TABLES",
    "STRICT_TRANS_TABLES",
];
/// SQL modes that give the same statement another meaning.
const READING: &[&str] = &["ANSI_QUOTES", "NO_BACKSLASH_ESCAPES", "PIPES_AS_CONCAT"];

/// Names an SQL mode of this database server, `here`, that can break a site of the old one. The
/// mode is the whole server's, so an account does not bring its own.
pub(super) fn database_mode(read: &mut ReadResult, facts: &Value, here: Option<&str>) {
    let (Some(there), Some(here)) = (facts["databaseMode"].as_str(), here) else {
        return;
    };
    let on = |list: &str, mode: &str| list.split(',').any(|m| m == mode);
    let differs: Vec<&str> = REFUSING
        .iter()
        .filter(|m| on(here, m) && !on(there, m))
        .chain(READING.iter().filter(|m| on(here, m) != on(there, m)))
        .copied()
        .collect();
    let none = read.plan["databases"].as_array().is_none_or(Vec::is_empty);
    let word = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | ',');
    if none || differs.is_empty() || !there.chars().all(word) {
        return;
    }
    read.note(
        "partial",
        "database-sql-mode",
        Notice::with(
            format!(
                "the two database servers differ in {}, so this one can refuse a statement of a site that the old one took; where a page shows a database error, have its code run this after it connects:",
                differs.join(", ")
            ),
            &[format!("SET SESSION sql_mode = '{there}';")],
            1000,
        ),
    );
}

/// Names what the account brings for a mail or FTP server this one was installed without: it
/// arrives, and nothing here serves it. `has` tells whether a program is on this server.
pub(super) fn unserved(read: &mut ReadResult, has: impl Fn(&str) -> bool) {
    let count = |read: &ReadResult, list: &str| read.plan[list].as_array().map_or(0, Vec::len);
    let mailboxes = count(read, "mailboxes");
    if mailboxes > 0 && !has("/usr/sbin/dovecot") {
        read.note(
            "review",
            "mail-server-missing",
            format!(
                "this server has no mail server: the {mailboxes} mailboxes of this account arrive with their mail, but they receive nothing and nobody can open them here; keep their mail on another server, or move the account to a server that was installed with one"
            ),
        );
    }
    let logins = count(read, "ftpAccounts");
    if logins > 0 && !has("/usr/sbin/pure-ftpd") {
        read.note(
            "review",
            "ftp-server-missing",
            format!(
                "this server has no FTP server: the {logins} FTP accounts of this account arrive, but nobody can sign in with them here; move the account to a server that was installed with one where they are still needed"
            ),
        );
    }
}

/// The limits CloudLinux held the account to, as the account's own here. It counts what a site reads
/// and writes together, and calls a limit that is off 0. A star marks a value of the account alone.
pub(super) fn cloudlinux(read: &mut ReadResult, lve: &Value) {
    let mut rows = lve["data"].as_array().into_iter().flatten();
    let Some(row) = rows.rfind(|r| r["ID"] != "0") else {
        return;
    };
    // Its name there, the limits it sets here, the size of its unit in theirs and the least and the
    // most they take.
    type Row<'a> = (&'a str, &'a [&'a str], f64, f64, f64);
    let kept: [Row<'_>; 6] = [
        ("SPEED", &["cpuPercent"], 1.0, 1.0, 409_600.0),
        ("PMEM", &["memoryMb"], 1.0 / 1_048_576.0, 64.0, 1e9),
        ("NPROC", &["maxProcesses"], 1.0, 10.0, 4_194_304.0),
        (
            "IO",
            &["ioReadBps", "ioWriteBps"],
            1024.0,
            1_048_576.0,
            1e15,
        ),
        ("IOPS", &["ioReadIops", "ioWriteIops"], 1.0, 10.0, 1e9),
        (
            "EP",
            &["phpWorkers"],
            1.0,
            1.0,
            xpanel_os::validate::FPM_MAX_CHILDREN as f64,
        ),
    ];
    let account = &mut read.plan["account"];
    for (name, here, unit, least, most) in kept {
        let said = row[name].as_str().map(|v| v.trim_start_matches('*'));
        let Some(n) = said.and_then(|v| v.parse::<u64>().ok()) else {
            continue;
        };
        let value = match n {
            0 => json!("unlimited"),
            n => json!((n as f64 * unit).ceil().clamp(least, most) as u64),
        };
        for key in here {
            let group = if *key == "phpWorkers" {
                "caps"
            } else {
                "resources"
            };
            account[group][*key] = value.clone();
            let row = json!(Limit {
                source_name: format!("LVE {name}"),
                source_value: if n == 0 {
                    "unlimited".to_owned()
                } else {
                    n.to_string()
                },
                xpanel_name: Some((*key).to_owned()),
            });
            match &mut account["limits"] {
                Value::Array(rows) => rows.push(row),
                none => *none = json!([row]),
            }
        }
    }
}

/// Names the programs of the source that were not asked for their settings.
pub(super) fn unstarted(read: &mut ReadResult, facts: &Value) {
    let programs = facts["unstarted"].as_array().into_iter().flatten();
    let programs: Vec<&str> = programs.filter_map(Value::as_str).collect();
    if programs.is_empty() {
        return;
    }
    read.note(
        "review",
        "source-programs-not-started",
        format!(
            "the settings of these programs of the old server were not read, because another user than root can change or runs them; compare the PHP or database settings that the sites need from them by hand: {}",
            listed(&programs, ", ", 1000)
        ),
    );
}

/// `facts` is the answer the fetch kept, or null for an archive alone. `carried` are the processes
/// of the applications that the import registers here.
pub(super) fn note(read: &mut ReadResult, facts: &Value, carried: &BTreeSet<String>) {
    unstarted(read, facts);
    let left = facts["left"].as_array().into_iter().flatten();
    let left: Vec<&str> = left.filter_map(Value::as_str).collect();
    if !left.is_empty() {
        read.note(
            "review",
            "source-settings-left",
            format!(
                "these settings of the old server were not read, because they are larger than a move reads or the server did not answer in time; look through them there: {}",
                listed(&left, ", ", 1000)
            ),
        );
    }
    if facts["programs"].is_object()
        && let Some(rows) = read.plan["services"].as_array_mut()
        && let Some(row) = rows.iter_mut().find(|r| r["service"] == "programs")
    {
        row["held"] = json!(Held::Read.word());
    }
    let named = |key: &str, keep: &dyn Fn(&str) -> bool| {
        let all: Vec<&str> = facts[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|x| keep(x))
            .collect();
        (!all.is_empty()).then(|| listed(&all, ", ", 1000))
    };
    let of_a_family = |p: &str| {
        let rest = FAMILIES.iter().find_map(|f| p.strip_prefix(f));
        rest.is_some_and(|rest| !rest.starts_with(|c: char| c.is_ascii_alphabetic()))
    };
    let programs = facts["programs"].as_object().into_iter().flatten();
    let programs: BTreeSet<&str> = programs
        .filter(|(pid, _)| !carried.contains(*pid))
        .filter_map(|(_, name)| name.as_str())
        .filter(|p| !OF_THE_SERVER.contains(p) && !of_a_family(p))
        .collect();
    if !programs.is_empty() {
        let names = listed(&programs.into_iter().collect::<Vec<_>>(), ", ", 1000);
        read.note(
            "skipped",
            "programs-not-carried",
            format!("these programs run under the account on the old server and do not move; set up here the ones its sites need: {names}"),
        );
    }
    if let Some(files) = named("caches", &|_| true) {
        read.note(
            "skipped",
            "programs-not-carried",
            format!("the old server runs Redis or Memcached and these settings files use it; its data does not move, so set the same service up here before the sites open: {files}"),
        );
    }
    if let Some(files) = named("postgresql", &|_| true) {
        read.note(
            "skipped",
            "programs-not-carried",
            format!("the old server runs PostgreSQL beside its panel and these settings files use it; its databases do not move with the account, so bring each one before the sites open, as the manual shows: {files}"),
        );
    }
    if let Some(names) = named("containers", &|_| true) {
        read.note(
            "skipped",
            "programs-not-carried",
            format!("these containers of the old server keep their data in the account's home; the files move and the containers do not, so make each one again under Containers: {names}"),
        );
    }
    if let Some(folders) = named("disks", &|_| true) {
        read.note(
            "skipped",
            "files-on-other-disk",
            format!("these folders of the account lie on a disk of their own and are not copied; copy each one after the import: {folders}"),
        );
    }
    // The words after a program can hold a secret.
    let tasks: Vec<String> = facts["cron"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| Some(task_of(l.as_str()?)))
        .collect();
    if !tasks.is_empty() {
        read.note(
            "skipped",
            "system-cron-not-carried",
            Notice::with(
                "the old server's administrator runs these tasks for the account from the system's own cron files; add the ones it needs under Cron Jobs:",
                &tasks,
                1000,
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_limits_of_cloudlinux_become_those_of_the_account() {
        let mut read = ReadResult {
            plan: json!({ "account": { "caps": { "databases": 3 }, "limits": [] } }),
            unmapped: Vec::new(),
            certificates: Vec::new(),
            dkim: BTreeMap::new(),
            user_ini: Vec::new(),
        };
        cloudlinux(&mut read, &Value::Null);
        assert_eq!(read.plan["account"]["resources"], Value::Null);
        let of = |id: &str, ep: &str, io: &str| {
            json!({ "ID": id, "SPEED": "400", "PMEM": "4294967296", "VMEM": "0", "EP": ep,
                "NPROC": "*150", "IO": io, "IOPS": "4096" })
        };
        cloudlinux(
            &mut read,
            &json!({ "data": [of("0", "20", "1024"), of("1001", "*60", "0")] }),
        );
        let account = &read.plan["account"];
        assert_eq!(
            account["resources"],
            json!({ "cpuPercent": 400, "memoryMb": 4096, "maxProcesses": 150,
                "ioReadBps": "unlimited", "ioWriteBps": "unlimited",
                "ioReadIops": 4096, "ioWriteIops": 4096 })
        );
        assert_eq!(account["caps"], json!({ "databases": 3, "phpWorkers": 60 }));
        assert_eq!(account["limits"].as_array().unwrap().len(), 8);
        cloudlinux(&mut read, &json!({ "data": [of("7", "60", "512")] }));
        assert_eq!(read.plan["account"]["resources"]["ioReadBps"], 1_048_576);
    }

    #[test]
    fn a_database_user_made_beside_cpanel_moves_with_its_rights_and_password() {
        let mut read = ReadResult {
            plan: json!({
                "warnings": [{ "code": "remote-mysql-hosts-imported", "message": "x" }],
                "remoteDbHosts": ["192.0.2.9"],
                "sourceUsername": "bob", "account": { "username": "bobby" },
                "databases": [{ "sourceName": "bob_wp", "name": "bob_wp" }],
                "dbUsers": [{ "sourceName": "bob_wp", "name": "bob_wp" }],
            }),
            unmapped: Vec::new(),
            certificates: Vec::new(),
            dkim: BTreeMap::new(),
            user_ini: Vec::new(),
        };
        let hash = format!("*{:040X}", 7);
        let native =
            json!({ "localhost": { "auth_plugin": "mysql_native_password", "pass_hash": hash } });
        let grants = "GRANT USAGE ON *.* TO `report`@`localhost` IDENTIFIED BY PASSWORD '*0'\n\
            GRANT SELECT ON `bob\\_wp`.* TO `report`@`localhost`\n\
            GRANT ALL PRIVILEGES ON `bob\\_wp`.* TO `bob_wp`@`localhost`\n\
            GRANT ALL PRIVILEGES ON `bob\\_wp`.* TO `cpses_bo1`@`localhost`\n\
            GRANT ALL PRIVILEGES ON `bob\\_wp`.* TO `bob`@`localhost`\n\
            GRANT SELECT ON `bob2\\_wp`.* TO `other`@`localhost`\n";
        add_db_users(
            &mut read,
            &json!({ "grants": grants, "auth": { "report": native, "other": native } }),
        );
        let users = read.plan["dbUsers"].as_array().unwrap();
        assert_eq!(users.len(), 2);
        assert_eq!(
            users[1],
            json!({
                "sourceName": "report", "name": "report", "hosts": ["localhost"],
                "grants": [{ "database": "bob_wp", "privileges": ["SELECT"] }],
                "authPlugin": "mysql_native_password", "authString": hash, "passwordResetRequired": false,
            })
        );
        // An address only the recorded user could sign in from would open to this one too.
        assert_eq!(read.plan["remoteDbHosts"], json!([]));
        let said = read.plan["warnings"].as_array().unwrap();
        assert_eq!(said.len(), 1);
        assert_eq!(said[0]["code"], "remote-mysql-hosts");
        assert!(
            said[0].to_string().contains("192.0.2.9 (bob_wp)"),
            "{said:?}"
        );
        add_db_users(&mut read, &Value::Null);
        assert_eq!(read.plan["dbUsers"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn a_login_of_the_whole_server_is_named_and_the_servers_own_name_means_localhost() {
        let mut read = ReadResult {
            plan: json!({
                "warnings": [], "remoteDbHosts": [], "sourceUsername": "bobmarket",
                "account": { "username": "bobmarket", "sourceIps": ["203.0.113.7"] },
                "databases": [{ "sourceName": "bobmarke_wp", "name": "bobmarke_wp" }], "dbUsers": [],
            }),
            unmapped: Vec::new(),
            certificates: Vec::new(),
            dkim: BTreeMap::new(),
            user_ini: Vec::new(),
        };
        let mut grants = String::new();
        for (user, host) in [
            ("report", "Old.example"),
            ("report", "192.0.2.5"),
            ("report", "203.0.113.7"),
            ("backup", "localhost"),
            ("monitor", "localhost"),
        ] {
            grants += &format!(
                "GRANT USAGE ON *.* TO `{user}`@`{host}`\nGRANT SELECT ON `bobmarke\\_wp`.* TO `{user}`@`{host}`\n"
            );
        }
        // A database of the account that is gone is no other account's.
        grants += "GRANT SELECT ON `bobmarke\\_gone`.* TO `report`@`localhost`\n\
            GRANT SELECT ON `alice\\_shop`.* TO `backup`@`localhost`\n\
            GRANT SELECT, PROCESS ON *.* TO `monitor`@`192.0.2.77`\n";
        add_db_users(
            &mut read,
            &json!({ "grants": grants, "auth": {}, "own": ["old.example", "192.0.2.5"] }),
        );
        let users = read.plan["dbUsers"].as_array().unwrap();
        assert_eq!(users.len(), 1, "{users:?}");
        assert_eq!(users[0]["name"], "report");
        assert_eq!(users[0]["hosts"], json!(["localhost"]));
        assert_eq!(read.plan["remoteDbHosts"], json!([]));
        let named = (read.unmapped.iter())
            .find(|n| n["code"] == "database-login-of-server")
            .unwrap();
        assert!(named.to_string().contains(": backup, monitor\""), "{named}");
    }

    #[test]
    fn an_sql_mode_that_refuses_what_the_old_server_took_is_named() {
        let said = |there: Value, here: Option<&str>, databases: Value| {
            let mut read = ReadResult {
                plan: json!({ "warnings": [], "databases": databases }),
                unmapped: Vec::new(),
                certificates: Vec::new(),
                dkim: BTreeMap::new(),
                user_ini: Vec::new(),
            };
            database_mode(&mut read, &json!({ "databaseMode": there }), here);
            read.unmapped.first().map(whole)
        };
        let strict = "STRICT_TRANS_TABLES,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION";
        let here = Some(strict);
        let one = json!([{ "name": "shop" }]);
        let line = said(json!(""), here, one.clone()).unwrap();
        assert!(
            line.contains("differ in ERROR_FOR_DIVISION_BY_ZERO, STRICT_TRANS_TABLES,")
                && line.ends_with("\nSET SESSION sql_mode = '';"),
            "{line}"
        );
        // Quotes that mean a name on one side only are named whichever side it is.
        assert!(
            said(json!("ANSI_QUOTES"), Some(""), one.clone())
                .unwrap()
                .contains("ANSI_QUOTES")
        );
        // A stricter old server, an unread one, and an account without a database.
        assert!(said(json!(strict), Some(""), one.clone()).is_none());
        assert!(said(Value::Null, here, one.clone()).is_none());
        assert!(said(json!(""), None, one).is_none());
        assert!(said(json!(""), here, json!([])).is_none());
    }

    #[test]
    fn mail_and_ftp_accounts_are_named_where_no_server_here_serves_them() {
        let codes = |mailboxes: Value, here: &[&str]| {
            let mut read = ReadResult {
                plan: json!({ "warnings": [], "mailboxes": mailboxes, "ftpAccounts": [{}] }),
                unmapped: Vec::new(),
                certificates: Vec::new(),
                dkim: BTreeMap::new(),
                user_ini: Vec::new(),
            };
            unserved(&mut read, |program| here.contains(&program));
            read.unmapped
                .iter()
                .map(|n| n["code"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            codes(json!([{}, {}]), &[]),
            ["mail-server-missing", "ftp-server-missing"]
        );
        assert_eq!(
            codes(json!([]), &["/usr/sbin/dovecot"]),
            ["ftp-server-missing"]
        );
        assert!(codes(json!([]), &["/usr/sbin/pure-ftpd"]).is_empty());
        let both = ["/usr/sbin/dovecot", "/usr/sbin/pure-ftpd"];
        assert!(codes(json!([{}]), &both).is_empty());
    }

    #[test]
    fn a_program_of_the_account_is_named_and_one_of_the_server_is_not() {
        let mut read = ReadResult {
            plan: json!({ "warnings": [] }),
            unmapped: Vec::new(),
            certificates: Vec::new(),
            dkim: BTreeMap::new(),
            user_ini: Vec::new(),
        };
        let programs = |names: &[&str]| -> Value {
            let all = names.iter().enumerate();
            json!(
                all.map(|(at, name)| ((at + 1).to_string(), *name))
                    .collect::<BTreeMap<_, _>>()
            )
        };
        let note = |read: &mut ReadResult, facts: &Value| {
            note(read, facts, &BTreeSet::from(["2".to_owned()]));
        };
        note(&mut read, &Value::Null);
        let of_the_server = programs(&[
            "bash",
            "node",
            "crond",
            "php-fpm",
            "php8.2",
            "lsphp82",
            "ea-php74",
            "exim4",
            "imap-login",
            "sshd",
            "sshd-session",
            "sftp-server",
            "cpsrvd (SSL) - w",
            "(sd-pam)",
            "PM2 v7.1.4: God",
        ]);
        note(
            &mut read,
            &json!({ "programs": of_the_server, "cron": [], "disks": [] }),
        );
        assert!(read.unmapped.is_empty());
        note(
            &mut read,
            &json!({ "programs": programs(&["lsphp", "ruby", "node", "redis-server", "shiny-server", "imapsync"]), "cron": [], "disks": ["/home/bob/media"],
                "caches": ["public_html/wp-config.php"], "postgresql": ["shop/.env"], "containers": ["bob-shop"] }),
        );
        let said = read.plan["warnings"].to_string();
        assert_eq!(read.unmapped.len(), 5);
        assert!(said.contains("PostgreSQL") && said.contains("shop/.env"));
        assert!(said.contains("public_html/wp-config.php") && said.contains("bob-shop"));
        assert!(
            said.contains("imapsync, node, redis-server, shiny-server")
                && said.contains("/home/bob/media")
        );
        assert!(!said.contains("lsphp") && !said.contains("ruby"));
        note(
            &mut read,
            &json!({ "cron": ["/etc/cron.d/bob: 5 4 * * * bob KEY=word1 /bin/send --token word2 x", "/etc/crontab: @daily root sh /home/bob/job.sh"] }),
        );
        note(
            &mut read,
            &json!({ "unstarted": ["/home/bob/php-fpm", "/srv/db/mysqld"], "left": vec!["/etc/long.conf"; 100] }),
        );
        let left = read.unmapped.pop().unwrap();
        assert_eq!(left["code"], "source-settings-left");
        assert!(left.to_string().contains("/etc/long.conf (+38)"), "{left}");
        let last = read.unmapped.last().unwrap();
        assert_eq!(last["code"], "source-programs-not-started");
        assert!(
            last.to_string()
                .contains("/home/bob/php-fpm, /srv/db/mysqld")
        );
        let said = read.plan["warnings"].to_string();
        let tasks = "/etc/cron.d/bob: 5 4 * * * bob /bin/send …\\n/etc/crontab: @daily root sh /home/bob/job.sh";
        assert!(said.contains(tasks), "{said}");
    }
}
