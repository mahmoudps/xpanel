//! The switch of an imported account from its old server to this one, and back. Two calls record
//! where the account runs and turn its scheduled tasks on or off with it. Everything on the old
//! server is a command somebody runs there: this server never changes the old one by itself.

use super::*;

const NOT_READY: &str = "only an imported account that is not running can be switched";
const NOT_COPIED: &str = "the last sync stopped and did not bring what is new on the old server; sync again before the switch";
/// Where the commands keep what they put aside, on both servers.
const ASIDE: &str = "/root/xpanel-switch";

/// `transfers.cpanel_imports.switch`: from here on the account runs on this server (`switch`) or on
/// its old one again (`switch-back`). A sync is refused while it runs here.
pub(crate) fn switch(
    store: &StateStore,
    params: &Value,
    opts: &MutationOptions,
) -> xpanel_core::Result<Value> {
    let id = params["id"].as_str().unwrap_or_default().to_owned();
    let body = &params["body"];
    only_keys(body, &["expectedRevision", "action"])?;
    let here = body["action"] == "switch";
    let _guard = DOC_LOCK.lock().map_err(|_| {
        XpanelError::new(ErrorCode::ServiceUnavailable, "the import records are busy")
    })?;
    let mut imports = read_all(store)?;
    let rec = imports
        .iter_mut()
        .find(|r| r["id"] == id.as_str())
        .ok_or_else(|| unchanged(ErrorCode::NotFound, "cPanel import not found"))?;
    check_revision(rec, body)?;
    ensure_available(store, rec)?;
    if rec["state"] != "imported" || running(&id) {
        return Err(unchanged(ErrorCode::Conflict, NOT_READY));
    }
    if here && rec["syncReviewRequired"] == true {
        return Err(unchanged(ErrorCode::PreconditionFailed, SYNC_REVIEW));
    }
    if here && rec["syncError"].is_string() {
        return Err(unchanged(ErrorCode::PreconditionFailed, NOT_COPIED));
    }
    if here == rec["switched"].is_object() {
        let message = if here {
            "the account was switched to this server before"
        } else {
            "the account is not switched to this server"
        };
        return Err(unchanged(ErrorCode::Conflict, message));
    }
    let aid = rec["createdAccountId"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let jobs = store.list_cron_jobs(Some(&aid))?;
    let tasks: Vec<String> = if here {
        let ran = source_tasks(&rec["plan"]);
        jobs.into_iter()
            .filter(|job| !job.enabled && job.comment == CRON_COMMENT)
            .filter(|job| ran.contains(&(job.schedule.as_str(), job.command.as_str())))
            .map(|job| job.id)
            .collect()
    } else {
        // One that was deleted here since is gone.
        let on = &rec["switched"]["tasks"];
        jobs.into_iter()
            .map(|job| job.id)
            .filter(|id| list_ref(on).any(|on| on == id.as_str()))
            .collect()
    };
    for task in &tasks {
        store.update_cron_job(task, None, None, None, Some(here), None, opts)?;
    }
    let now = crate::session::now_iso_utc();
    rec["updatedAt"] = json!(now);
    rec["switched"] = if here {
        json!({ "at": now, "tasks": tasks })
    } else {
        Value::Null
    };
    let out = project(rec);
    write_all(store, &imports)?;
    Ok(json!({ "cpanelImport": out, "tasks": tasks.len(), "_accountId": aid }))
}

/// The tasks that ran at the source: one it held does not start here either.
fn source_tasks(plan: &Value) -> BTreeSet<(&str, &str)> {
    list_ref(&plan["cronJobs"])
        .filter(|job| job["held"].is_null())
        .filter_map(|job| Some((job["schedule"].as_str()?, job["command"].as_str()?)))
        .collect()
}

/// What the steps need to know of the two servers.
struct Servers<'a> {
    /// The account's name there, its address there, and how this server signs in there as root.
    user: &'a str,
    old: String,
    ssh: Option<(String, u64)>,
    account: &'a str,
    home: &'a str,
    ipv4: &'a str,
}

impl Servers<'_> {
    /// The words before a command that runs on the old server from here; none without its root. The
    /// file holds the key that server showed the import: ssh asks nobody about it, and stops at
    /// another one.
    fn there(&self) -> Option<String> {
        let (host, port) = self.ssh.as_ref()?;
        Some(format!(
            "ssh -i /root/.ssh/xpanel_transfer_ed25519 -o IdentitiesOnly=yes -o UserKnownHostsFile=/var/lib/xpanel/transfer-known-hosts -o StrictHostKeyChecking=yes -p {port} root@{host}"
        ))
    }
}

/// Prints a certificate as `whmapi1 --input=json installssl` reads it: the first of the file is the
/// site's, the others are its issuer's. The key stands in no command line.
const FOR_CPANEL: &str = "python3 -c 'import json,sys; name,chain,key,end=sys.argv[1:]; own,end,issuer=open(chain).read().partition(end); print(json.dumps(dict(domain=name,crt=own+end,cab=issuer.strip(),key=open(key).read())))'";

fn step(id: &str, server: &str, text: String, commands: Vec<String>) -> Value {
    json!({ "id": id, "server": server, "text": text, "commands": commands })
}

/// The names whose DNS the source answered for: its subdomains follow their domain.
fn zone_names(plan: &Value) -> Vec<&str> {
    list_ref(&plan["domains"])
        .filter(|d| d["kind"] != "subdomain")
        .filter_map(|d| d["name"].as_str())
        .filter(|name| !name.starts_with('*'))
        .collect()
}

/// The names whose mail the source took in, but for those whose mail another server keeps: a
/// subdomain has mail of its own once it has an address.
fn mail_names(plan: &Value) -> Vec<&str> {
    let mut names = zone_names(plan);
    let boxes = list_ref(&plan["mailboxes"])
        .filter_map(|mailbox| Some(mailbox["address"].as_str()?.rsplit_once('@')?.1));
    let routes = list_ref(&plan["mail"])
        .filter(|routes| list_ref(&routes["forwarders"]).next().is_some())
        .filter_map(|routes| routes["domain"].as_str());
    for name in boxes.chain(routes) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names.retain(|name| !list_ref(&plan["mailRoutes"]).any(|row| row["domain"] == *name));
    names
}

/// Gives the zones the old server answers for another address; no command without its number.
fn swap(from: &str, to: &str, plan: &Value) -> Vec<String> {
    let number = |address: &str| address.parse::<std::net::IpAddr>().is_ok();
    if !number(from) || !number(to) {
        return Vec::new();
    }
    vec![format!(
        "/usr/local/cpanel/bin/swapip {from} {to} {to} {}",
        zone_names(plan).join(" ")
    )]
}

/// The way there, in order. Names and addresses were checked when they were read, and no command
/// has a character that JSON or a shell would change.
/// `served` are the files of the certificate each name has here.
fn steps(plan: &Value, on: &Servers<'_>, served: &[(String, String, String)]) -> Vec<Value> {
    let Servers {
        user,
        old,
        account,
        ipv4,
        ..
    } = on;
    let mail = mail_names(plan).into_iter().map(|name| {
        format!("uapi --user={user} Email set_manual_mx_redirects domain={name} mx_host={ipv4}")
    });
    let mut steps = vec![
        step(
            "mail",
            "old",
            "Pass new mail on to this server.".to_owned(),
            mail.collect(),
        ),
        step(
            "close",
            "old",
            "Put the scheduled tasks aside and close the account: from here to step 4 its sites show the page of a suspended account."
                .to_owned(),
            vec![
                format!("mkdir -p -m 700 {ASIDE}"),
                // Run a second time it keeps the tasks it put aside the first time.
                format!(
                    "crontab -u {user} -l > {ASIDE}/{user}.now && mv {ASIDE}/{user}.now {ASIDE}/{user}.cron && crontab -u {user} -r"
                ),
                format!("whmapi1 suspendacct user={user} reason=moving"),
            ],
        ),
        step(
            "sync",
            "here",
            "Bring over what changed since the last copy, and read what it says.".to_owned(),
            vec![format!("xwhmapi import sync {account}")],
        ),
        step(
            "hand-on",
            "old",
            "Pass visitors and mail programs on to this server, and open the account again so that mail programs that send through the old server still can."
                .to_owned(),
            vec![
                format!("whmapi1 set_service_proxy_backends username={user} general={ipv4}"),
                format!("whmapi1 unsuspendacct user={user} retain-service-proxies=1"),
            ],
        ),
        step(
            "switch",
            "here",
            "Record that the account runs here: its scheduled tasks start, and a sync cannot overwrite it any more."
                .to_owned(),
            vec![format!("xwhmapi import switch {account}")],
        ),
        step(
            "dns",
            "old",
            format!(
                "Give the zones that server answers for the new address. Whoever has the DNS elsewhere changes {old} to {ipv4} there; until then the old server passes the visitors on."
            ),
            swap(old, ipv4, plan),
        ),
        step(
            "check",
            "here",
            "Read the checks of this plan again. Then sign in to the site, send a message each way and read mail in a program."
                .to_owned(),
            vec![format!("xwhmapi import switch-plan {account}")],
        ),
    ];
    if let Some(there) = on.there().filter(|_| !served.is_empty()) {
        steps.push(step(
            "renew",
            "here",
            "While a name stays on the old address, visitors get the certificate of the old server, which may no longer be able to renew it. Copy the one of this server there after each renewal. An alert comes 14 days before the one there ends."
                .to_owned(),
            served
                .iter()
                .map(|(name, chain, key)| {
                    format!("{FOR_CPANEL} '{name}' {chain} {key} '-----END CERTIFICATE-----' | {there} whmapi1 --input=json installssl")
                })
                .collect(),
        ));
    }
    steps
}

/// The way back: what was written here since the last copy, `copied`, is carried to the old server
/// before it serves the account again.
fn way_back(plan: &Value, on: &Servers<'_>, copied: u64) -> Vec<Value> {
    let Servers {
        user,
        old,
        account,
        home,
        ipv4,
        ..
    } = on;
    let mut back = Vec::new();
    if let Some(there) = on.there() {
        let list = format!("{ASIDE}/{user}.files");
        // Its own user reads the home: a link in it leads root nowhere.
        let own = format!("runuser -u {account} --");
        // The name of a message holds the server it arrived at. Its date says less: mail was passed
        // on here before the last copy, and a message that was moved keeps the date it had.
        let mail = format!(
            "cd {home} && {own} find ./mail -type f -name '*.'$(hostname)'*' -not -path '*/tmp/*' -print0 > {list}"
        );
        // The account's own inbox lies in the folder of an address here.
        let inbox = list_ref(&plan["mailboxes"])
            .find(|mailbox| mailbox["mainInbox"] == true)
            .and_then(|mailbox| mailbox["address"].as_str()?.rsplit_once('@'))
            .map(|(local, domain)| {
                let path = format!("{domain}/{local}").replace('.', "[.]");
                format!(" --transform='flags=r;s,^[.]/mail/{path}/,./mail/,'")
            })
            .unwrap_or_default();
        let left_out = [
            "./mail/*",
            "./logs/*",
            "./tmp/*",
            "./.cache/*",
            "./.trash/*",
            "./.xpanel*",
            "./.caldav/*",
        ]
        .map(|path| format!("-not -path '{path}'"))
        .join(" ");
        let files = format!(
            "cd {home} && {own} find . -xdev -type f -newerct '@{copied}' {left_out} -not -name .htaccess -not -name .user.ini -print0 >> {list}"
        );
        let mut carry = vec![
            format!("mkdir -p -m 700 {ASIDE}"),
            mail,
            files,
            format!(
                "{own} tar -C {home}{inbox} --null --no-recursion -T - -cf - < {list} | {there} 'runuser -u {user} -- tar -xf - -C ~{user}'"
            ),
        ];
        carry.extend(list_ref(&plan["databases"]).filter_map(|db| {
            let (here, source) = (db["name"].as_str()?, db["sourceName"].as_str()?);
            // The old database stays as it is until the dump is whole. An older server does not
            // know the first line MariaDB writes into one.
            Some(format!(
                "mariadb-dump --single-transaction --routines --triggers --events {here} > {ASIDE}/{here}.sql && sed '1{{/sandbox/d}}' {ASIDE}/{here}.sql | {there} mysql {source} && rm {ASIDE}/{here}.sql"
            ))
        }));
        back.push(step(
            "carry",
            "here",
            format!(
                "Suspend {account} in xWHM, then carry its new files, messages and databases to the old server, where each database is replaced. Leave this out only when the account took no mail and no visitor wrote anything here. A changed .htaccess or .user.ini, calendars, new mailboxes, new passwords and what was deleted here are not carried: do these there by hand."
            ),
            carry,
        ));
    }
    let mut open = vec![format!(
        "whmapi1 unset_all_service_proxy_backends username={user}"
    )];
    open.extend(
        mail_names(plan).into_iter().map(|name| {
            format!("uapi --user={user} Email unset_manual_mx_redirects domain={name}")
        }),
    );
    open.push(format!(
        "[ ! -s {ASIDE}/{user}.cron ] || crontab -u {user} {ASIDE}/{user}.cron"
    ));
    back.push(step(
        "open",
        "old",
        "Serve the account there again, with its scheduled tasks. An account that is still closed opens with whmapi1 unsuspendacct first."
            .to_owned(),
        open,
    ));
    back.push(step(
        "dns-back",
        "old",
        format!("Give the zones the old address again; whoever has the DNS elsewhere changes {ipv4} to {old}."),
        swap(ipv4, old, plan),
    ));
    back.push(step(
        "switch-back",
        "here",
        "Record that the account runs on the old server again: its scheduled tasks stop here, and it can be synced again."
            .to_owned(),
        vec![format!("xwhmapi import switch-back {account}")],
    ));
    back
}

/// The names of the account no valid certificate here serves, and the files of the others: the old
/// server passes a visitor over HTTPS on only where this one shows a certificate for the name.
type Served = (Vec<String>, Vec<(String, String, String)>);

fn certificates(store: &StateStore, aid: &str, now: &str) -> xpanel_core::Result<Served> {
    let certificates = store.list_certificates(Some(aid))?;
    let (mut without, mut served) = (Vec::new(), Vec::new());
    for domain in store.list_domains(Some(aid))? {
        let zone = domain.name.split_once('.').map(|(_, zone)| zone);
        let covers = |of: &String| {
            of.eq_ignore_ascii_case(&domain.name)
                || of.strip_prefix("*.").is_some_and(|of| Some(of) == zone)
        };
        let of = certificates.iter().find(|c| {
            Some(&c.id) == domain.certificate_id.as_ref()
                && c.not_after.as_str() > now
                && c.names.iter().any(covers)
        });
        match of {
            Some(c) => served.push((domain.name, c.cert_path.clone(), c.key_path.clone())),
            None => without.push(domain.name),
        }
    }
    Ok((without, served))
}

/// What was written here after `since`: files, messages of each mailbox and database tables. What the
/// host could not count is unknown, never zero.
async fn written_since(
    state: &AppState,
    caller: &CallerContext,
    username: &str,
    since: u64,
) -> Value {
    let ask = |kind: &str| {
        let asked = json!({ "kind": kind, "username": username, "since": since });
        crate::transfer_runs::host_task(state, caller, asked)
    };
    let home = ask("home-changes").await.map(|(_, home)| home);
    let Some(mut written) = home.ok().filter(|home| home["files"].is_number()) else {
        return Value::Null;
    };
    let tables = ask("database-changes").await.map(|(_, read)| read);
    written["tables"] = json!(tables.ok().and_then(|read| read["tables"].as_u64()));
    written
}

/// One line of the review. `detail` says what to do about one that did not pass, and `subjects` are
/// the names or the address it is about.
fn check(id: &str, passed: Option<bool>, detail: &str, subjects: &[String]) -> Value {
    let state = match passed {
        Some(true) => "passed",
        Some(false) => "attention",
        None => "unverified",
    };
    let detail = if passed == Some(true) { "" } else { detail };
    json!({ "id": id, "state": state, "detail": detail, "subjects": subjects })
}

/// `GET /api/transfers/cpanel-imports/switch`: how the account of import `id` goes from its old
/// server to this one and back, and what stands in the way now. It changes nothing.
pub(crate) async fn plan(
    state: &AppState,
    caller: &CallerContext,
    id: &str,
) -> std::result::Result<Value, ApiError> {
    let rec = saved_record(state, id)?;
    let old = report::source_addresses(&rec).into_iter().next();
    let (Some(old), "imported" | "syncing") = (old, rec["state"].as_str().unwrap_or_default())
    else {
        return Err(ApiError::unchanged(
            ErrorCode::Conflict,
            "only an account that was imported from its running server can be switched",
        ));
    };
    let (store, aid) = (
        &state.store,
        rec["createdAccountId"].as_str().unwrap_or_default(),
    );
    let account = store
        .get_account_by_id(aid)
        .map_err(ApiError::from_xpanel)?
        .ok_or_else(|| {
            ApiError::unchanged(
                ErrorCode::NotFound,
                "the imported account is no longer here",
            )
        })?;
    let read = &rec["plan"];
    let user = rec["ssh"]["cpanelUser"]
        .as_str()
        .or(rec["account"]["cpanelUser"].as_str())
        .unwrap_or(&account.username);
    let servers = Servers {
        user,
        ssh: rec["ssh"]["host"]
            .as_str()
            .map(|host| (host.to_owned(), rec["ssh"]["port"].as_u64().unwrap_or(22))),
        account: &account.username,
        home: &account.home,
        ipv4: &account.ipv4,
        old,
    };
    let copied = rec["copiedAt"].as_u64();
    let switched = rec["switched"]["at"].as_str();
    let now = crate::session::now_iso_utc();
    let (bare, served) = certificates(store, aid, &now).map_err(ApiError::from_xpanel)?;
    // The commands are cPanel's; the checks hold for every panel.
    let cpanel = rec["ssh"]["panel"].is_null();
    let (there, back) = if cpanel {
        let since = copied.or(rec["sourceFetchedAt"].as_u64());
        (
            steps(read, &servers, &served),
            way_back(read, &servers, since.unwrap_or_default()),
        )
    } else {
        (Vec::new(), Vec::new())
    };

    let left = report::failed(&rec);
    let waiting = source_tasks(read).len();
    let mut checks = vec![
        check(
            "copy",
            Some(left == 0 && rec["syncReviewRequired"] != true && !rec["syncError"].is_string()),
            "the last copy is not whole; import report names what did not arrive, or why the sync stopped",
            &[],
        ),
        check(
            "certificates",
            Some(bare.is_empty()),
            "these names have no valid certificate here, and the old server passes visitors on only where this one shows one",
            &bare,
        ),
        check(
            "front-server",
            crate::server_network::trusts(state, caller, &servers.old).await,
            "add the old server's address to the trusted proxies, or all the visitors it passes on share one address and can be blocked together",
            std::slice::from_ref(&servers.old),
        ),
    ];
    // Opening a site here lets it write into its database, which would stop the next sync: until the
    // switch the checks of the last copy are shown.
    let sites = if switched.is_some() {
        report::sites(state, caller, &rec).await
    } else {
        report::checks(&rec)
            .iter()
            .filter(|row| row["kind"] == "site")
            .cloned()
            .collect()
    };
    checks.extend(sites.into_iter().map(|row| {
        let passed = match row["state"].as_str() {
            Some("passed") => Some(true),
            Some("failed" | "differs") => Some(false),
            _ => None,
        };
        let site = row["subject"].as_str().unwrap_or_default().to_owned();
        check(
            "site",
            passed,
            row["detail"].as_str().unwrap_or_default(),
            &[site],
        )
    }));
    let written = match (switched, copied) {
        (Some(_), Some(since)) => written_since(state, caller, &account.username, since).await,
        _ => Value::Null,
    };
    Ok(json!({
        "account": account.username,
        "source": servers.old,
        "here": account.ipv4,
        "copiedAt": copied,
        "switchedAt": switched,
        "tasks": waiting,
        "written": written,
        "checks": checks,
        "steps": there,
        "back": back,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read() -> Value {
        json!({
            "domains": [
                { "name": "shop.example", "kind": "primary" },
                { "name": "*.shop.example", "kind": "subdomain" },
                { "name": "blog.shop.example", "kind": "subdomain" },
                { "name": "other.example", "kind": "addon" },
            ],
            "mailRoutes": [{ "domain": "other.example", "mode": "remote" }],
            "mailboxes": [
                { "address": "bob@shop.example", "mainInbox": true },
                { "address": "info@blog.shop.example" },
            ],
            "mail": [{ "domain": "blog.shop.example", "forwarders": [{}] }],
            "databases": [{ "sourceName": "bob_wp", "name": "bobby_wp" }],
        })
    }

    fn servers<'a>() -> Servers<'a> {
        Servers {
            user: "bob",
            old: "198.51.100.4".to_owned(),
            ssh: Some(("old.example.net".to_owned(), 2222)),
            account: "bobby",
            home: "/home/bobby",
            ipv4: "203.0.113.9",
        }
    }

    fn commands<'a>(steps: &'a [Value], id: &str) -> Vec<&'a str> {
        let step = steps.iter().find(|s| s["id"] == id).expect("step");
        list_ref(&step["commands"])
            .filter_map(Value::as_str)
            .collect()
    }

    #[test]
    fn the_way_there_closes_the_account_before_the_last_copy_and_opens_it_after_it_is_handed_on() {
        let steps = steps(&read(), &servers(), &[]);
        let order: Vec<_> = steps.iter().map(|s| s["id"].as_str().unwrap()).collect();
        assert_eq!(
            order,
            ["mail", "close", "sync", "hand-on", "switch", "dns", "check"]
        );
        // Mail another server keeps is not passed on to this one.
        assert_eq!(
            commands(&steps, "mail"),
            [
                "uapi --user=bob Email set_manual_mx_redirects domain=shop.example mx_host=203.0.113.9",
                "uapi --user=bob Email set_manual_mx_redirects domain=blog.shop.example mx_host=203.0.113.9"
            ]
        );
        // cPanel ends the handing on when it opens an account, unless it is told not to.
        assert_eq!(
            commands(&steps, "hand-on"),
            [
                "whmapi1 set_service_proxy_backends username=bob general=203.0.113.9",
                "whmapi1 unsuspendacct user=bob retain-service-proxies=1"
            ]
        );
        assert_eq!(
            commands(&steps, "dns"),
            [
                "/usr/local/cpanel/bin/swapip 198.51.100.4 203.0.113.9 203.0.113.9 shop.example other.example"
            ]
        );
        assert_eq!(commands(&steps, "sync"), ["xwhmapi import sync bobby"]);
    }

    #[test]
    fn a_certificate_is_copied_to_the_old_server_without_its_key_in_a_command_line() {
        let dir = std::env::temp_dir().join(format!("xpanel-copy-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let file = |name: &str, text: &str| {
            let path = dir.join(name);
            std::fs::write(&path, text).unwrap();
            path.display().to_string()
        };
        let pem = |text: &str| {
            format!("-----BEGIN CERTIFICATE-----\n{text}\n-----END CERTIFICATE-----\n")
        };
        let served = [(
            "shop.example".to_owned(),
            file("chain", &(pem("own") + &pem("issuer"))),
            file("key", "secret"),
        )];
        let steps = steps(&read(), &servers(), &served);
        let command = commands(&steps, "renew")[0];
        assert!(!command.contains("secret"));
        let (here, there) = command.split_once(" | ").unwrap();
        assert!(there.ends_with("root@old.example.net whmapi1 --input=json installssl"));
        let said = std::process::Command::new("sh")
            .args(["-c", here])
            .output()
            .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let said: Value = serde_json::from_slice(&said.stdout).unwrap();
        assert_eq!(
            said,
            json!({ "domain": "shop.example", "crt": pem("own").trim_end(), "cab": pem("issuer").trim_end(), "key": "secret" })
        );
    }

    #[test]
    fn the_way_back_carries_what_is_new_and_needs_root_there_for_it() {
        let mut on = servers();
        let back = way_back(&read(), &on, 200);
        let carry = commands(&back, "carry");
        assert!(carry[1].contains("find ./mail -type f -name '*.'$(hostname)'*'"));
        assert!(carry[2].contains("-newerct '@200' -not -path './mail/*'"));
        assert!(carry[3].ends_with("root@old.example.net 'runuser -u bob -- tar -xf - -C ~bob'"));
        // Run by hand it must not stop at a question, nor go on to a server of another key.
        let known = "-o UserKnownHostsFile=/var/lib/xpanel/transfer-known-hosts -o StrictHostKeyChecking=yes";
        assert!(carry[3].contains(known), "{}", carry[3]);
        assert!(carry[4].contains(" bobby_wp > ") && carry[4].contains(" mysql bob_wp && rm "));
        assert_eq!(
            commands(&back, "dns-back"),
            [
                "/usr/local/cpanel/bin/swapip 203.0.113.9 198.51.100.4 198.51.100.4 shop.example other.example"
            ]
        );
        // A name is no address `swapip` could put into a zone.
        on.old = "old.example.net".to_owned();
        assert!(commands(&way_back(&read(), &on, 200), "dns-back").is_empty());
        on.ssh = None;
        assert_eq!(way_back(&read(), &on, 200)[0]["id"], "open");
    }

    /// The commands as a shell runs them: `runuser` and the way to the old server aside.
    #[test]
    fn mail_that_arrived_here_goes_back_to_where_the_old_server_keeps_it() {
        let dir = std::env::temp_dir().join(format!("xpanel-carry-{}", uuid::Uuid::new_v4()));
        let (home, there, aside) = (dir.join("home"), dir.join("there"), dir.join("aside"));
        let host = std::process::Command::new("hostname").output().unwrap();
        let host = String::from_utf8(host.stdout).unwrap().trim().to_owned();
        for (path, new) in [
            ("shop.example/bob/cur/1.M1P1.", true),
            ("shop.example/bob/.Sent Mail/cur/2.M2P2.", true),
            ("blog.shop.example/info/new/3.M3P3.", true),
            ("blog.shop.example/info/tmp/4.M4P4.", false),
            ("blog.shop.example/info/cur/5.M5P5.old-", false),
        ] {
            let host = if path.ends_with('-') { "server" } else { &host };
            let path = home.join(format!("mail/{path}{host},S=1:2,"));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, if new { "new" } else { "left" }).unwrap();
        }
        for folder in [&there, &aside] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let mut on = servers();
        let at = home.display().to_string();
        on.home = &at;
        let back = way_back(&read(), &on, 200);
        let carry = commands(&back, "carry");
        let to = format!(
            "{} 'runuser -u bob -- tar -xf - -C ~bob'",
            on.there().unwrap()
        );
        let script = [carry[1], carry[3]]
            .join("\n")
            .replace(&to, &format!("tar -xf - -C {}", there.display()))
            .replace("runuser -u bobby -- ", "")
            .replace(ASIDE, &aside.display().to_string());
        let ran = std::process::Command::new("sh")
            .args(["-ec", &script])
            .output()
            .unwrap();
        assert!(ran.status.success(), "{ran:?}");
        let mut arrived = Vec::new();
        let mut folders = vec![there.clone()];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    folders.push(path);
                } else {
                    let path = path.strip_prefix(&there).unwrap().display().to_string();
                    arrived.push(path.replace(&host, "HERE"));
                }
            }
        }
        arrived.sort();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            arrived,
            [
                "mail/.Sent Mail/cur/2.M2P2.HERE,S=1:2,",
                "mail/blog.shop.example/info/new/3.M3P3.HERE,S=1:2,",
                "mail/cur/1.M1P1.HERE,S=1:2,",
            ]
        );
    }

    #[test]
    fn a_command_can_be_copied_out_of_the_answer_as_it_stands() {
        let on = servers();
        let served = [["shop.example", "/a/chain.pem", "/a/key.pem"]
            .map(str::to_owned)
            .into()];
        let all = [steps(&read(), &on, &served), way_back(&read(), &on, 200)].concat();
        for command in all.iter().flat_map(|s| list_ref(&s["commands"])) {
            let command = command.as_str().unwrap();
            assert!(!command.contains(['"', '\\']), "{command}");
        }
    }
}
