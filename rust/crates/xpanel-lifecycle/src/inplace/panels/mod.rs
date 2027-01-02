//! Phase 0 of an in-place migration (section 18.3): what the server runs, every account it hosts
//! and the plan of the run, read without changing anything. Each panel's module holds what that
//! panel installs and owns and how it lists its accounts; an account's details come from the
//! release's live reader, `xpanel-agent inplace-read`, so no panel record is parsed twice.

pub mod aapanel;
pub mod cloudpanel;
pub mod cpanel;
pub mod cyberpanel;
pub mod directadmin;
pub mod generic;
pub mod hestia;
pub mod plesk;
mod settings;
pub mod stack;

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Component, Path, PathBuf};

use serde_json::Value;
use xpanel_core::validation::is_account_home;
use xpanel_os::db::PANEL_SIGN_IN;
use xpanel_os::profiles;
use xpanel_os::validate::{PHP_FROM_SOURCE, php_other_choice};

use crate::error::{LifecycleError, Result};
use crate::inplace::model::{
    Account, AccountService, Application, BuiltDatabase, Certificate, CronJob, Database,
    DatabaseServer, DatabaseUser, Deferred, Detection, Domain, Feature, Forwarder, FreeSpace,
    FtpUser, Grant, HashScheme, Host, Inventory, Limit, Mailbox, Notice, OsFacts, Output, Panel,
    PanelFacts, Plan, PlanItem, PortUse, Retired,
};
use crate::inplace::system::{
    INSTALL_BYTES, INSTALL_FILES, JOURNAL_DIR, MYSQL_DATA, Packager, SETTINGS, SSHD_CONFIG,
    WORK_BYTES, database_sign_in, is_trigger_unit, private_dir, queued_letters, run_ok,
    same_filesystem, unit_state, valid_unit, write_private,
};
use crate::inplace::{addresses, built, checks};

/// The ports xPanel takes, and what listens on them is named in the plan.
pub const PORTS: [u16; 14] = [
    80, 443, 25, 465, 587, 993, 995, 53, 2083, 2087, 2096, 12083, 12087, 12096,
];

/// Those a program may keep only if xPanel's web server or API could not start: the sites', the
/// portals' and the API's own.
const WEB_PORTS: [u16; 8] = [80, 443, 2083, 2087, 2096, 12083, 12087, 12096];

/// The filesystems the migration writes to: free space is read for each.
const SPACE_PATHS: [&str; 3] = ["/", "/home", "/var"];

/// Where packages and the run add and rename.
const SYSTEM_FOLDERS: [&str; 10] = [
    "/usr/bin",
    "/usr/sbin",
    "/usr/lib",
    "/usr/lib/systemd/system",
    "/usr/share",
    "/usr/local/bin",
    "/opt",
    "/var/lib",
    "/var/log",
    "/var/spool/cron",
];

/// The panels told by their marker files, in the order they are named when several are present.
const MARKED: [Panel; 7] = [
    Panel::Cpanel,
    Panel::Directadmin,
    Panel::Plesk,
    Panel::Hestia,
    Panel::Cyberpanel,
    Panel::Aapanel,
    Panel::Cloudpanel,
];

/// Folders of the system itself: never moved, whatever a panel's lists say.
const SYSTEM_PATHS: &[&str] = &[
    "/",
    "/bin",
    "/boot",
    "/dev",
    "/etc",
    "/home",
    "/lib",
    "/lib64",
    "/media",
    "/mnt",
    "/opt",
    "/proc",
    "/root",
    "/run",
    "/sbin",
    "/snap",
    "/srv",
    "/sys",
    "/tmp",
    "/usr",
    "/usr/bin",
    "/usr/lib",
    "/usr/lib64",
    "/usr/local",
    "/usr/sbin",
    "/usr/share",
    "/var",
    "/var/cache",
    "/var/lib",
    "/var/log",
    "/var/mail",
    "/var/spool",
    "/var/www",
];

/// Units whose running state names the stack beside its packages.
const STACK_UNITS: &[&str] = &[
    "apache2",
    "httpd",
    "nginx",
    "lshttpd",
    "lsws",
    "openlitespeed",
    "exim",
    "exim4",
    "postfix",
    "dovecot",
    "courier-imap",
    "named",
    "bind9",
    "pdns",
    "firewalld",
    "csf",
    "lfd",
    "ufw",
    "nftables",
    "iptables",
    "netfilter-persistent",
    "hestia-iptables",
];

const UNIT_DIRS: [&str; 4] = [
    "/etc/systemd/system",
    "/run/systemd/system",
    "/usr/lib/systemd/system",
    "/lib/systemd/system",
];

/// What `panel` installs and owns.
pub fn facts(panel: Panel) -> &'static PanelFacts {
    match panel {
        Panel::Cpanel => &cpanel::FACTS,
        Panel::Directadmin => &directadmin::FACTS,
        Panel::Plesk => &plesk::FACTS,
        Panel::Hestia => &hestia::FACTS,
        Panel::Cyberpanel => &cyberpanel::FACTS,
        Panel::Aapanel => &aapanel::FACTS,
        Panel::Cloudpanel => &cloudpanel::FACTS,
        Panel::Generic => &generic::FACTS,
    }
}

/// The panel, the system and the servers, read without changing anything.
pub fn detect(host: &dyn Host) -> Result<Detection> {
    let os = os_facts(host);
    let found: Vec<Panel> = MARKED
        .into_iter()
        .filter(|p| facts(*p).markers.iter().any(|m| exists(host, m)))
        .collect();
    let panel = found.first().copied().unwrap_or(Panel::Generic);
    let panel_version = match panel {
        Panel::Cpanel => cpanel::version(host),
        Panel::Directadmin => directadmin::version(host),
        Panel::Plesk => plesk::version(host),
        Panel::Hestia => hestia::version(host),
        Panel::Cyberpanel => cyberpanel::version(host),
        Panel::Aapanel => aapanel::version(host),
        Panel::Cloudpanel => cloudpanel::version(host),
        Panel::Generic => None,
    };
    let debian = debian_family(host);
    let installed = installed(host, debian)?;
    let active = active_units(host, STACK_UNITS)?;
    let mut php: Vec<String> = run_quiet(host, &["php", "-v"])
        .filter(Output::ok)
        .and_then(|o| stack::php_cli_version(&String::from_utf8_lossy(&o.stdout)))
        .into_iter()
        .collect();
    php.extend(plesk::php_versions(host));
    php.extend(directadmin::php_versions(host));
    let database = stack::database_server(&installed).map(|(engine, p)| DatabaseServer {
        engine: engine.to_owned(),
        version: stack::upstream_version(&p.version),
        package: p.name.clone(),
        source: database_source(host, debian, engine),
    });
    let built_database = match (&database, panel) {
        (None, Panel::Aapanel | Panel::Directadmin) => built_database(host, panel),
        _ => None,
    };
    Ok(Detection {
        panel,
        panel_version,
        also_present: found.into_iter().skip(1).collect(),
        os,
        stack: stack::read(&installed, &active, &php),
        free_bytes: free_space(host)?,
        ports: ports(host)?,
        database,
        built_database,
    })
}

/// The running database server that no package installed, as it describes itself. None when it
/// does not answer.
fn built_database(host: &dyn Host, panel: Panel) -> Option<BuiltDatabase> {
    let client = db_client(host, panel);
    let rows = sql(
        host,
        &client,
        "SELECT @@version, @@basedir, @@datadir, @@socket",
    )?;
    let [version, base, data, socket] = &rows.first()?[..] else {
        return None;
    };
    let folder = |p: &str| Some(PathBuf::from(p.trim_end_matches('/'))).filter(|p| safe_path(p));
    let rows = sql(host, &client, &built::settings_query())?;
    let memory = read_text(host, "/proc/meminfo").and_then(|text| {
        let line = text.lines().find_map(|l| l.strip_prefix("MemTotal:"))?;
        line.split_whitespace().next()?.parse::<u64>().ok()
    });
    let (settings, limited, left) = built::settings(&rows, memory.unwrap_or(0) * 1024);
    let data = folder(data)?;
    Some(BuiltDatabase {
        version: version.clone(),
        base: folder(base)?,
        own_disk: same_filesystem(host, &data, Path::new(MYSQL_DATA)).is_ok_and(|same| !same),
        data,
        socket: folder(socket)?,
        settings,
        limited,
        left,
    })
}

/// The package source file that offers the database server: one named after its engine, or one
/// whose addresses are the engine's own repository. None when it is the system's own.
fn database_source(host: &dyn Host, debian: bool, engine: &str) -> Option<PathBuf> {
    let dir = if debian {
        "/etc/apt/sources.list.d"
    } else {
        "/etc/yum.repos.d"
    };
    let site = if engine == "mariadb" {
        "mariadb."
    } else {
        "repo.mysql.com"
    };
    list_dir(host, dir)
        .ok()?
        .into_iter()
        .filter(|(_, is_dir)| !is_dir)
        .map(|(name, _)| format!("{dir}/{name}"))
        .find(|path| {
            let name = path.rsplit('/').next().unwrap_or("").to_ascii_lowercase();
            name.contains(engine)
                || read_text(host, path).is_some_and(|t| t.to_ascii_lowercase().contains(site))
        })
        .map(PathBuf::from)
}

/// The notice of a user of the old panel who gets no account here, its subject.
pub const WITHOUT_DOMAIN: &str = "account-without-domain";

/// The whole plan: every account as the live reader gives it, what is adopted, converted and
/// retired, each notice and each refusal. `installer` holds the options the run gives xPanel's
/// installer (`--engine=openlitespeed` keeps OpenLiteSpeed). Reads only; the reader writes its
/// answer into a private folder below the journal's own, removed before this returns.
pub fn plan(
    host: &dyn Host,
    detection: &Detection,
    installer: &[String],
    incoming: &[String],
) -> Result<Plan> {
    let panel = detection.panel;
    let f = facts(panel);
    let mut notices = Vec::new();
    let mut refusals = Vec::new();
    refuse_system(host, detection, f, &mut refusals);
    if let Err(why) = crate::tls::check_in_place_management(installer) {
        refusals.push(notice("management-options", why.to_string(), None));
    }

    // Beside the other refusals: the system may be the reason that ends it all.
    let listed = match panel {
        Panel::Cpanel => cpanel::accounts(host).map(|ids| (ids, Vec::new())),
        Panel::Directadmin => directadmin::accounts(host),
        Panel::Plesk => plesk::accounts(host).map(|ids| (ids, Vec::new())),
        Panel::Hestia => hestia::accounts(host),
        Panel::Cyberpanel => cyberpanel::accounts(host).map(|ids| (ids, Vec::new())),
        Panel::Aapanel => self::listed(host, panel).map(|ids| (ids, Vec::new())),
        Panel::Cloudpanel => cloudpanel::accounts(host).map(|ids| (ids, Vec::new())),
        Panel::Generic => generic::accounts(host).map(|ids| (ids, Vec::new())),
    };
    let (ids, without_domain) = listed.unwrap_or_else(|why| {
        refusals.push(notice("accounts-unlisted", why.to_string(), None));
        (Vec::new(), Vec::new())
    });
    for user in &without_domain {
        notices.push(notice(
            WITHOUT_DOMAIN,
            format!(
                "{user} has no domain, so xPanel makes no account of it: its login, files, databases and tasks stay as they are"
            ),
            Some(user),
        ));
    }
    if panel == Panel::Generic {
        for root in generic::left(host)? {
            notices.push(notice(
                "site-without-user",
                format!(
                    "the site in {} lies in no user's home and no user owns it: it is not taken over and its files stay there",
                    root.display()
                ),
                None,
            ));
        }
    }
    let passwd = passwd(host);
    let database = LiveDatabase::read(host, panel);
    let mounts = mounts(host);
    let mut accounts: Vec<Account> = Vec::new();
    let mut zones = Vec::new();
    for id in &ids {
        let mut read = read_account(host, panel, id, None, &passwd, &database, &mut zones);
        if let Ok((account, ..)) = &read
            && account.shared_login.is_some()
            && let Some(free) = other_name(host, &mounts, account, &accounts)
        {
            let user = Some(free.as_str());
            read = read_account(host, panel, id, user, &passwd, &database, &mut zones);
            notices.push(notice(
                "account-renamed",
                format!("the site {id} becomes the account {free}: a shorter name is taken here"),
                Some(id),
            ));
        }
        match read {
            Ok((mut account, mut found, mut refused)) => {
                account.home_base = home_base(&mounts, &account.home);
                account.backups = backups_of(host, f, &account);
                account.logs = logs_of(host, f, &account);
                // What no account has is the same for each of them.
                for n in found
                    .iter_mut()
                    .filter(|n| n.code == "databases-unassigned")
                {
                    n.subject = None;
                }
                found.retain(|n| n.subject.is_some() || !notices.contains(n));
                notices.append(&mut found);
                refusals.append(&mut refused);
                accounts.push(account);
            }
            Err(why) => refusals.push(notice(
                "account-unreadable",
                format!("the account {id} could not be read: {why}"),
                Some(id),
            )),
        }
    }
    let packages = match panel {
        _ if refusals.iter().any(|r| r.code == "accounts-unlisted") => Vec::new(),
        Panel::Cpanel => cpanel::packages(host)?,
        Panel::Directadmin => directadmin::packages(host)?,
        Panel::Plesk => plesk::packages(host)?,
        Panel::Hestia => hestia::packages(host)?,
        Panel::Cyberpanel => cyberpanel::packages(host)?,
        // None of them has packages of limits.
        Panel::Aapanel | Panel::Cloudpanel | Panel::Generic => Vec::new(),
    };

    // A log on another filesystem than xPanel's logs stays where it lies.
    let logs_target = mount_of(&mounts, Path::new(XPANEL_LOGS));
    let mut logs_kept = Vec::new();
    for a in &mut accounts {
        let (here, elsewhere): (Vec<PathBuf>, Vec<PathBuf>) = std::mem::take(&mut a.logs)
            .into_iter()
            .partition(|l| mount_of(&mounts, l) == logs_target);
        a.logs = here;
        logs_kept.extend(elsewhere.into_iter().map(|l| (a.user.clone(), l)));
    }
    let webmail = existing(host, f.webmail.iter());

    let debian = debian_family(host);
    let installed = installed(host, debian)?;
    // One that is no package gets no update once the panel that built it is gone.
    let openlitespeed =
        engine(installer) == "openlitespeed" && installed.iter().any(|p| p.name == "openlitespeed");
    let mut kept = kept_paths(f, &accounts, &database);
    kept.extend(logs_kept.iter().map(|(_, l)| l.clone()));
    kept.extend(webmail.iter().cloned());
    let keep = Keep {
        paths: kept,
        logs: accounts
            .iter()
            .flat_map(|a| a.logs.iter().cloned())
            .collect(),
        webmail,
        database_source: detection
            .database
            .as_ref()
            .and_then(|d| d.source.as_deref()),
        openlitespeed,
    };
    let mut retired = retired(host, f, debian, &installed, &database, &keep, &mut refusals)?;
    if !debian {
        match rivals(host, incoming) {
            Ok(names) => retired.packages.extend(names),
            Err(why) => refusals.push(notice(
                "package-sources-unread",
                format!("the packages xPanel installs could not be read: {why}"),
                None,
            )),
        }
        retired.packages.sort();
        retired.packages.dedup();
    }
    retired.system_users.extend(extra_logins(host, &accounts));
    if panel == Panel::Aapanel {
        aapanel::retire(host, &mut retired)?;
    }
    if panel == Panel::Cloudpanel {
        cloudpanel::retire(host, &accounts, &mut retired)?;
    }
    if panel == Panel::Directadmin {
        let packager = if debian { Packager::Apt } else { Packager::Dnf };
        let database = detection.built_database.as_ref();
        directadmin::built(host, packager, database, &mut retired, &mut notices)?;
        refusals.extend(directadmin::unsupported(host, detection, installer));
    }
    let leaving = leaving_logins(&accounts, &retired);
    retire_rotations(host, &leaving, &mut retired, &mut notices)?;
    server_task_notices(host, &leaving, &retired, &mut notices)?;
    let named = match panel {
        Panel::Cpanel => cpanel::addresses(host),
        Panel::Directadmin => directadmin::addresses(host)?,
        _ => Vec::new(),
    };
    let addresses = addresses::held(host, &named)?;
    if !addresses.is_empty() {
        let list: Vec<String> = addresses.iter().map(|a| a.address.to_string()).collect();
        notices.push(notice(
            "addresses-kept",
            format!(
                "only the old panel adds these addresses to the server at each start: {}; a service of the server's own, xpanel-addresses, adds them from the conversion on",
                list.join(", ")
            ),
            None,
        ));
    }
    let adopted = adopted(
        host,
        &mounts,
        f,
        &accounts,
        &logs_kept,
        &keep.webmail,
        &database,
        &mut notices,
    )?;
    let mail_roots: Vec<PathBuf> = f
        .mail_roots
        .iter()
        .filter(|r| exists(host, r))
        .map(PathBuf::from)
        .collect();
    let mut backups: Vec<PathBuf> = f
        .backups
        .iter()
        .filter(|r| exists(host, r))
        .map(PathBuf::from)
        .collect();
    for a in &accounts {
        backups.extend(
            a.backups
                .iter()
                .filter(|b| !b.starts_with(&a.home))
                .cloned(),
        );
    }
    let converted = converted(&accounts);
    let server = settings::read(host, panel, installer, &zones, &mut notices);
    pair_refusals(&mounts, f, &accounts, &retired, &mut refusals);
    account_notices_of_plan(host, panel, &accounts, &mut notices);
    let services = account_services(host, &accounts, &retired, &mut notices)?;
    notices.extend(php_command_notice(host, &retired));
    mail_notices(host, installer, &mut notices)?;
    refusals.extend(options_missing(installer, &accounts));
    notices.extend(submission_notice(
        installer,
        server.hostname.as_deref(),
        &accounts,
    ));
    if panel == Panel::Hestia {
        hestia::ending_notices(host, &retired, &mut notices);
    }
    if panel == Panel::Cpanel {
        notices.extend(cpanel::front_notice(host, &retired));
    }
    if panel == Panel::Cloudpanel {
        cloudpanel::ending_notices(&accounts, &mut notices);
        refusals.extend(cloudpanel::unsupported(
            host,
            detection.panel_version.as_deref(),
        )?);
    }
    let refused = checks::refused_certificates(host, &accounts);
    if !refused.is_empty() {
        notices.push(notice(
            "certificate-not-trusted",
            format!(
                "browsers already refuse the certificate this server gives for {}: a change of it does not undo the conversion, and AutoSSL issues a trusted one afterwards where the name points to this server",
                refused.join(", ")
            ),
            None,
        ));
    }
    if panel == Panel::Aapanel {
        let unsupported = aapanel::unsupported(host, detection, installer, &accounts, &notices)?;
        refusals.extend(unsupported);
        notices.extend(aapanel::left(host, detection, &accounts, &retired));
        notices.extend(aapanel::firewall_notices(host, detection));
    }
    database_notices(
        host,
        detection,
        &database,
        &accounts,
        &mut retired.packages,
        &mut notices,
        &mut refusals,
    )?;
    let kept = notices.iter().any(|n| n.code == "database-server-kept");
    if kept && keeps_mysql(detection) && installer.iter().any(|o| o == WITH_MARIADB) {
        notices.push(notice(
            "mariadb-option-left-out",
            format!(
                "{WITH_MARIADB} is left out: this server keeps its MySQL, and the installer would start a MariaDB beside it"
            ),
            None,
        ));
    }
    let waiting = existing(host, stack::WAITING_MAIL.iter()).len();
    if waiting > 0 {
        notices.push(notice(
            "mail-waits",
            format!(
                "{waiting} messages wait in Exim's queue, which is moved aside with it, and the new mail server does not send them: have Exim deliver them first (exim -qff)"
            ),
            None,
        ));
    }

    let settings_files = existing(host, f.settings.iter());
    let snapshot: Vec<PathBuf> = settings_files
        .iter()
        .cloned()
        .chain(existing(host, SETTINGS.iter()))
        .chain(
            accounts
                .iter()
                .flat_map(|a| a.certificates.iter().filter_map(|c| c.path.clone())),
        )
        .collect();
    let snapshot_refs: Vec<&Path> = snapshot.iter().map(PathBuf::as_path).collect();
    let package_bytes: u64 = installed
        .iter()
        .filter(|p| retired.packages.contains(&p.name))
        .map(|p| p.bytes)
        .sum();
    if asks_itself(host, &detection.ports) {
        refusals.push(notice(
            "resolver-own",
            "this server asks only its own name server for the names of other servers, and xPanel's name server answers for the zones here alone: afterwards no mail would leave and no site could reach another server. Name a resolver of your provider in /etc/resolv.conf, or where your system keeps it, and start again".to_owned(),
            Some("/etc/resolv.conf"),
        ));
    }
    let locked = write_protected(host, &retired.paths);
    if !locked.is_empty() {
        let locked = locked.join(" ");
        refusals.push(notice(
            "write-protected",
            format!("these are write-protected (`chattr +i` or `+a`), often by a security plugin, and neither a package nor the conversion could change them: {locked}. Switch the plugin off, or run `chattr -i -a {locked}`, and start again; protect them again afterwards"),
            None,
        ));
    }
    for (mount, free) in files_left(host) {
        if free < INSTALL_FILES {
            refusals.push(notice(
                "files-short",
                format!("the filesystem at {mount} has room for {free} more files, whatever their size, and the conversion needs {INSTALL_FILES}: remove old sessions, caches or mail there (`du --inodes -x {mount} | sort -n | tail` shows where they lie)"),
                Some(&mount),
            ));
        }
    }
    let held = du(host, &snapshot_refs)?.unwrap_or(0) + package_bytes + WORK_BYTES;
    let mount = |path: &str| {
        let at = |s: &&FreeSpace| s.path == Path::new(path);
        detection.free_bytes.iter().find(at)
    };
    let one = mount("/")
        .zip(mount("/var"))
        .is_none_or(|(a, b)| a.mount == b.mount);
    let needed_bytes = held + if one { INSTALL_BYTES } else { 0 };
    for (path, needed) in [
        ("/var", needed_bytes),
        ("/", if one { 0 } else { INSTALL_BYTES }),
    ] {
        let Some(free) = mount(path).map(|s| s.free_bytes).filter(|f| *f < needed) else {
            continue;
        };
        refusals.push(notice(
            "space-short",
            format!(
                "xPanel's packages, the snapshot, the package files and the temporary folder of the run need {} MiB in {path} and {} MiB are free",
                needed.div_ceil(1 << 20),
                free >> 20
            ),
            Some(path),
        ));
    }

    Ok(Plan {
        detection: detection.clone(),
        inventory: Inventory {
            accounts,
            packages,
            settings_files,
        },
        adopted,
        converted,
        retired,
        notices,
        refusals,
        needed_bytes,
        mail_roots,
        backups,
        services,
        server,
        addresses,
    })
}

/// The services the administrator wrote for the accounts' own programs.
fn account_services(
    host: &dyn Host,
    accounts: &[Account],
    retired: &Retired,
    notices: &mut Vec<Notice>,
) -> Result<Vec<AccountService>> {
    let mut out = Vec::new();
    for (unit, _) in list_dir(host, UNIT_DIRS[0])? {
        let Some(name) = unit.strip_suffix(".service") else {
            continue;
        };
        let shared = stack::XPANEL_UNITS.iter().any(|g| glob_match(g, name));
        if shared
            || name.contains('@')
            || retired.units.contains(&unit)
            || valid_unit(&unit).is_err()
        {
            continue;
        }
        let file = format!("{}/{unit}", UNIT_DIRS[0]);
        let mut apps = accounts
            .iter()
            .flat_map(|a| a.applications.iter().map(move |x| (a, x)));
        if let Some((a, app)) = apps.find(|(_, x)| x.unit.as_deref() == Some(&unit)) {
            let message = format!(
                "the program of the service {unit} becomes an application of {}, for {}: the conversion stops the service and switches it off, and the application starts the program from then on; where the account's report says that the application was not added, the program stays off until that is done",
                a.user, app.site
            );
            notices.push(notice(
                "account-service-application",
                message,
                Some(&a.user),
            ));
            out.push(AccountService {
                unit,
                outdated: true,
            });
            continue;
        }
        let text = read_text(host, &file).unwrap_or_default();
        let runs_as = |a: &Account| {
            text.lines()
                .filter_map(|l| l.trim().strip_prefix("User="))
                .any(|u| u.trim() == a.source_login())
        };
        let names_home = |a: &Account| {
            text.split(|c: char| c.is_whitespace() || "=\"':".contains(c))
                .any(|w| Path::new(w.trim_start_matches(['-', '@', '+', '!'])).starts_with(&a.home))
        };
        let named = accounts.iter().find(|a| names_home(a));
        let Some(a) = named.or_else(|| accounts.iter().find(|a| runs_as(a))) else {
            continue;
        };
        let login = a.xpanel_user.as_deref().unwrap_or(&a.user);
        let files = xpanel_files(a);
        let renamed = a.shared_login.is_none() && login != a.user;
        let outdated = (runs_as(a) && renamed) || (names_home(a) && files != a.home);
        if outdated {
            let message = format!(
                "the service {unit} of {} runs from its old login or folder, so the conversion stops it and switches it off: name {login} and {} in {file}, then enable it",
                a.user,
                files.display()
            );
            notices.push(notice("account-service-stopped", message, Some(&a.user)));
        } else if ["pm2", "supervisord"].iter().any(|p| text.contains(p))
            && a.applications.iter().any(|x| x.running && x.unit.is_none())
        {
            let own = a
                .applications
                .iter()
                .filter(|x| x.running && x.unit.is_none());
            let sites: Vec<&str> = own.map(|x| x.site.as_str()).collect();
            let message = format!(
                "the service {unit} of {} goes on and starts programs that are applications of the account from then on, for {}: take them out of its list, or they run twice",
                a.user,
                sites.join(", ")
            );
            notices.push(notice(
                "account-service-application",
                message,
                Some(&a.user),
            ));
        } else if let (Some(www), None) = (&a.shared_login, named) {
            // The one login of all sites says nothing about whose program this is.
            let message = format!(
                "the service {unit} runs as {www}, which owns no site here any more, and it names no site's folder: it goes on, and if it works on the files of a site, name the login and the folder of that site in {file}"
            );
            notices.push(notice("account-service-login", message, None));
        }
        out.push(AccountService { unit, outdated });
    }
    Ok(out)
}

/// The folder a home stays below: `/home` (None) when the home is on its filesystem, otherwise
/// the home's own folder (a Plesk `/var/www/vhosts`), so the rename never crosses filesystems.
fn home_base(mounts: &[PathBuf], home: &Path) -> Option<PathBuf> {
    if mount_of(mounts, home) == mount_of(mounts, Path::new("/home")) {
        return None;
    }
    home.parent()
        .filter(|p| *p != Path::new("/"))
        .map(Path::to_path_buf)
}

/// Where an account lives once xPanel holds it.
pub(crate) fn xpanel_home(a: &Account) -> PathBuf {
    a.home_base
        .as_deref()
        .unwrap_or(Path::new("/home"))
        .join(a.xpanel_user.as_deref().unwrap_or(&a.user))
}

/// What the account's old home becomes: the new one, or a folder of it.
pub(crate) fn xpanel_files(a: &Account) -> PathBuf {
    let home = xpanel_home(a);
    match &a.home_place {
        Some(place) => home.join(place),
        None => home,
    }
}

/// Where `path`, in the account's old home, lies once xPanel holds it.
pub(crate) fn moved(a: &Account, path: &Path) -> PathBuf {
    match path.strip_prefix(&a.home) {
        Ok(rest) if rest.as_os_str().is_empty() => xpanel_files(a),
        Ok(rest) => xpanel_files(a).join(rest),
        Err(_) => path.to_path_buf(),
    }
}

/// Another name for an account that gets a login of its own, where its name or its home is taken
/// here; None where both are free.
fn other_name(
    host: &dyn Host,
    mounts: &[PathBuf],
    a: &Account,
    accounts: &[Account],
) -> Option<String> {
    let names: BTreeSet<String> = ["/etc/passwd", "/etc/group"]
        .iter()
        .filter_map(|f| read_text(host, f))
        .flat_map(|t| {
            t.lines()
                .filter_map(|l| l.split(':').next().map(str::to_owned))
                .collect::<Vec<_>>()
        })
        .chain(accounts.iter().map(|a| a.user.clone()))
        .collect();
    let base = home_base(mounts, &a.home).unwrap_or_else(|| PathBuf::from("/home"));
    let taken =
        |name: &str| names.contains(name) || exists(host, &base.join(name).to_string_lossy());
    if !taken(&a.user) {
        return None;
    }
    (2..1000)
        .map(|n| n.to_string())
        .map(|n| {
            let kept = a.user.len().min(xpanel_core::rules::USERNAME_MAX - n.len());
            format!("{}{n}", &a.user[..kept])
        })
        .find(|name| !taken(name))
}

const ARCHIVES: [&str; 8] = [
    ".tar", ".tar.gz", ".tgz", ".tar.zst", ".tzst", ".tar.bz2", ".zst", ".zip",
];

/// Folders a backup walk goes below, and the entries it reads at most.
const BACKUP_DEPTH: usize = 4;
const BACKUP_ENTRIES: usize = 20_000;

fn is_archive(name: &str) -> bool {
    ARCHIVES.iter().any(|e| name.ends_with(e))
}

/// Whether a file or folder name names the account, by each panel's naming only, so another
/// account's archive is never taken: its login or one of its domains (cPanel's
/// `accounts/<u>.tar.gz`, Plesk's `domains/<d>/`), HestiaCP's `<u>.<date>.tar`, DirectAdmin's
/// `user.<reseller>.<u>.tar.gz` and cPanel's `backup-<date>_<u>.tar.gz`.
fn names_account(name: &str, login: &str, domains: &[&str]) -> bool {
    let stem = ARCHIVES
        .iter()
        .find_map(|e| name.strip_suffix(e))
        .unwrap_or(name);
    let date =
        |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit() || "-_.".contains(c));
    stem == login
        || domains.contains(&stem)
        || stem
            .strip_prefix(login)
            .and_then(|r| r.strip_prefix('.'))
            .is_some_and(date)
        || stem
            .strip_prefix("user.")
            .and_then(|r| r.split_once('.'))
            .is_some_and(|(reseller, user)| valid_user(reseller) && user == login)
        || stem
            .strip_prefix("backup-")
            .and_then(|r| r.strip_suffix(login))
            .and_then(|r| r.strip_suffix('_'))
            .is_some_and(date)
}

/// Archive files below `dir`, links not followed, at most `depth` folders down.
pub(crate) fn archives_below(host: &dyn Host, dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let mut budget = BACKUP_ENTRIES;
    walk_archives(host, dir, depth, &mut budget, out);
}

fn walk_archives(
    host: &dyn Host,
    dir: &Path,
    depth: usize,
    budget: &mut usize,
    out: &mut Vec<PathBuf>,
) {
    let Ok(entries) = list_dir(host, &dir.to_string_lossy()) else {
        return;
    };
    for (name, is_dir) in entries {
        if *budget == 0 {
            return;
        }
        *budget -= 1;
        let path = dir.join(&name);
        if is_dir && depth > 0 {
            walk_archives(host, &path, depth - 1, budget, out);
        } else if !is_dir && is_archive(&name) && plain(host, &path, false) {
            out.push(path);
        }
    }
}

/// Whether `path` is a folder (or a file) itself, not a link to one.
fn plain(host: &dyn Host, path: &Path, folder: bool) -> bool {
    std::fs::symlink_metadata(host.path(path))
        .is_ok_and(|m| if folder { m.is_dir() } else { m.is_file() })
}

/// The account's backup archives: in its home (at its top and in its `backup` and `backups`
/// folders) and, where a part of the path names the account, in the panel's backup folders.
fn backups_of(host: &dyn Host, f: &PanelFacts, a: &Account) -> Vec<PathBuf> {
    let domains: Vec<&str> = a.domains.iter().map(|d| d.name.as_str()).collect();
    let mut out = Vec::new();
    for dir in f.backups {
        let mut found = Vec::new();
        archives_below(host, Path::new(dir), BACKUP_DEPTH, &mut found);
        out.extend(found.into_iter().filter(|p| {
            p.strip_prefix(dir).is_ok_and(|rel| {
                rel.iter()
                    .any(|part| names_account(&part.to_string_lossy(), &a.user, &domains))
            })
        }));
    }
    let mut found = Vec::new();
    archives_below(host, &a.home, 0, &mut found);
    for sub in ["backup", "backups"].map(|s| a.home.join(s)) {
        // The account owns its home: a link there is never followed.
        if plain(host, &sub, true) {
            archives_below(host, &sub, 2, &mut found);
        }
    }
    out.extend(found);
    out.sort();
    out.dedup();
    out
}

/// Where xPanel keeps the accounts' web logs.
const XPANEL_LOGS: &str = xpanel_os::account_logs::ACCOUNTS_ROOT;

/// xPanel gives the name `php` to its default version. A program someone else put in its place in
/// `/usr/local/bin` stays, and one of the panel's own leaves with it.
fn php_command_notice(host: &dyn Host, retired: &Retired) -> Option<Notice> {
    const NEW: &str = "/usr/local/bin/php";
    let leaves = |at: &str| (retired.paths.iter()).any(|p| Path::new(at).starts_with(p));
    if exists(host, NEW) && !leaves(NEW) {
        return None;
    }
    let mut now = PathBuf::from(
        [NEW, "/usr/bin/php"]
            .into_iter()
            .find(|p| exists(host, p))?,
    );
    // A chain of alternatives has two links.
    for _ in 0..8 {
        let Ok(target) = std::fs::read_link(host.path(&now)) else {
            break;
        };
        now = aapanel::resolved(&now, &target);
    }
    Some(notice(
        "php-command",
        format!(
            "the command `php` runs {} now; after the conversion it is {NEW}, this server's default PHP version, also in the shells and tasks of root, and PHP packages of the system can get newer versions with it",
            now.display()
        ),
        None,
    ))
}

/// What the accounts have and the installer is not told to serve. Without its mail service the run
/// fails at its last check and goes back; zones and FTP logins would stop answering.
fn options_missing(installer: &[String], accounts: &[Account]) -> Vec<Notice> {
    let has = |o: &str| installer.iter().any(|i| i == o);
    let mut out = Vec::new();
    let mut missing = |code: &str, what: &str, names: Vec<&str>, add: &str| {
        if let Some(first) = names.first() {
            let count = names.len();
            out.push(notice(
                code,
                format!("this server has {what} ({count}), such as {first}: {add}"),
                None,
            ));
        }
    };
    if !has("--with-mail") {
        let mailboxes = accounts.iter().flat_map(|a| &a.mailboxes);
        missing(
            "mail-option-missing",
            "mailboxes",
            mailboxes.map(|m| m.address.as_str()).collect(),
            "add --with-mail to the options of the installer, or no mail service would open them",
        );
    }
    if !has("--without-dns") && !has("--with-dns") {
        let zones = accounts.iter().flat_map(|a| &a.zones);
        missing(
            "dns-option-missing",
            "DNS zones",
            zones.map(String::as_str).collect(),
            "add --with-dns and --dns-address=<public address of this server> to the options of the installer, or --without-dns where other name servers answer for all of them",
        );
    }
    if !has("--without-ftp") && !has("--with-ftp") {
        let logins = accounts.iter().flat_map(|a| &a.ftp_users);
        missing(
            "ftp-option-missing",
            "FTP logins",
            logins.map(|f| f.name.as_str()).collect(),
            "add --with-ftp to the options of the installer, or --without-ftp where nobody uses them any more",
        );
    }
    // Its dry run does not ask for it.
    if has("--with-dns") && option(installer, "--dns-address=").is_none() {
        out.push(notice(
            "dns-address-missing",
            "--with-dns also needs --dns-address=<public address of this server>, or the installer ends once the old panel has stopped".to_owned(),
            None,
        ));
    }
    out
}

/// What the server's mail does after the conversion that it did not do before.
fn mail_notices(host: &dyn Host, installer: &[String], notices: &mut Vec<Notice>) -> Result<()> {
    let letters = queued_letters(host)?;
    if letters > 0 && !unit_state(host, "postfix.service")?.running() {
        notices.push(notice(
            "old-mail-waits",
            format!(
                "{letters} letters wait in the queue of this server's mail service, Postfix, which is off; the conversion keeps them aside and sends none, and its report names the folder with the commands that send or delete them"
            ),
            None,
        ));
    }
    if installer.iter().any(|o| o == "--with-mail") && !exists(host, "/usr/sbin/sendmail") {
        let name = read_text(host, "/etc/hostname").unwrap_or_default();
        let name = name.trim();
        notices.push(notice(
            "sites-begin-to-send",
            format!(
                "this server has no mail service, so what its sites send with mail() is lost today; the conversion installs one, and from then on those letters go out. They arrive only when the domain of each site has an SPF record with this server's address and the DKIM record that Email Deliverability shows, the server's host name ({name} now) is a full name with an address record of this server that the reverse DNS of its address gives too, and the provider leaves port 25 open. Check these four, the conversion does not ask them"
            ),
            None,
        ));
    }
    Ok(())
}

/// Said when no certificate the conversion brings covers the server's host name: mail programs then
/// refuse that name, and none can send while no mail name of a customer has a certificate either.
fn submission_notice(
    installer: &[String],
    hostname: Option<&str>,
    accounts: &[Account],
) -> Option<Notice> {
    let hostname = hostname?;
    let name = option(installer, "--management-hostname=")?;
    // The name alone asks for no certificate, and `whm.` and `mail.` of it join only where they
    // point here, which the plan does not know.
    let covered = crate::tls::management_options(installer).len() > 1 && name == hostname;
    let carried = |account: &Account, name: &str| {
        let mut certificates = account.certificates.iter();
        certificates.any(|c| super::checks::covers(&c.domain, name))
    };
    if !installer.iter().any(|o| o == "--with-mail")
        || accounts.iter().all(|a| a.mailboxes.is_empty())
        || covered
        || accounts.iter().any(|a| carried(a, hostname))
    {
        return None;
    }
    let served = accounts.iter().find_map(|account| {
        let domains = account.mailboxes.iter();
        let domains = domains.filter_map(|m| Some(m.address.split_once('@')?.1));
        let mut names = domains.flat_map(xpanel_os::mail::mail_names);
        names.find(|name| carried(account, name))
    });
    let state = match served {
        Some(served) => format!(
            "after the conversion mail programs work with the mail names that have a trusted certificate, such as {served}, and refuse the server's host name, {hostname}: this conversion is not sure to get a certificate for it"
        ),
        None => format!(
            "after the conversion mail programs outside this server can read mail but not send: ports 587 and 465 open to them only with a trusted certificate for mail.<domain> of a domain with mailboxes, which AutoSSL orders later where that name points to this server, or for the server's host name, {hostname}, for which this conversion is not sure to get one"
        ),
    };
    let message = format!(
        "{state}. Point {hostname} to this server and give the conversion these options: --management-hostname={hostname} --management-address=<public address> --accept-acme-terms"
    );
    Some(notice("mail-programs-cannot-send", message, Some(hostname)))
}

/// The web server xPanel's installer is given (`--engine=`, `apache` when none).
fn engine(installer: &[String]) -> &str {
    option(installer, "--engine=").unwrap_or("apache")
}

/// The last value `installer` gives the option `flag` (`--name=`).
fn option<'a>(installer: &'a [String], flag: &str) -> Option<&'a str> {
    installer.iter().rev().find_map(|a| a.strip_prefix(flag))
}

/// The web logs of the account's sites that the panel keeps outside the home, by its
/// `{domain}` patterns. Links are never taken.
fn logs_of(host: &dyn Host, f: &PanelFacts, a: &Account) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = a
        .domains
        .iter()
        .filter(|d| !d.name.starts_with("*."))
        .flat_map(|d| {
            f.logs
                .iter()
                .map(|t| PathBuf::from(t.replace("{domain}", &d.name)))
        })
        .filter(|p| !p.starts_with(&a.home))
        .filter(|p| {
            std::fs::symlink_metadata(host.path(p)).is_ok_and(|m| m.is_dir() || m.is_file())
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// What stays where it is whatever a panel's lists say: homes, mail, backups and the
/// database server's data.
fn kept_paths(f: &PanelFacts, accounts: &[Account], database: &LiveDatabase) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = f
        .mail_roots
        .iter()
        .chain(f.backups)
        .map(PathBuf::from)
        .chain(std::iter::once(PathBuf::from("/var/lib/mysql")))
        .chain(database.datadir.clone())
        .collect();
    for a in accounts {
        out.push(a.home.clone());
        out.extend(a.mailboxes.iter().map(|m| m.maildir.clone()));
        out.extend(a.backups.iter().cloned());
    }
    out.sort();
    out.dedup();
    out
}

/// `path` without what must stay: nothing when it lies inside a kept path; each of its entries,
/// treated the same, when it holds one; itself otherwise.
fn without_kept(host: &dyn Host, path: &Path, kept: &[PathBuf]) -> Vec<PathBuf> {
    if kept.iter().any(|k| path.starts_with(k)) {
        return Vec::new();
    }
    if !kept.iter().any(|k| k.starts_with(path)) {
        return vec![path.to_path_buf()];
    }
    list_dir(host, &path.to_string_lossy())
        .unwrap_or_default()
        .into_iter()
        .flat_map(|(name, _)| without_kept(host, &path.join(name), kept))
        .collect()
}

/// What stays and is taken over as it lies, each with its size: homes, mail outside them, the
/// panel's mail roots, the backups and the web logs (renamed into the account on the same
/// filesystem, kept where they lie on another, each of those named), the panel's webmail until
/// its data is carried, and the database server's data folder.
#[allow(clippy::too_many_arguments)]
fn adopted(
    host: &dyn Host,
    mounts: &[PathBuf],
    f: &PanelFacts,
    accounts: &[Account],
    logs_kept: &[(String, PathBuf)],
    webmail: &[PathBuf],
    database: &LiveDatabase,
    notices: &mut Vec<Notice>,
) -> Result<Vec<PlanItem>> {
    let mut out = Vec::new();
    let item = |what: String, path: Option<&Path>, bytes| PlanItem {
        what,
        path: path.map(Path::to_path_buf),
        bytes,
    };
    for a in accounts {
        out.push(item(
            format!("home of {}", a.user),
            Some(&a.home),
            Some(a.disk_bytes),
        ));
        for m in a
            .mailboxes
            .iter()
            .filter(|m| !m.maildir.starts_with(&a.home))
        {
            let bytes = du(host, &[m.maildir.as_path()])?;
            out.push(item(
                format!("mail of {}", m.address),
                Some(&m.maildir),
                bytes,
            ));
        }
        let home = mount_of(mounts, &xpanel_home(a));
        let (renamed, stay): (Vec<&Path>, Vec<&Path>) = a
            .backups
            .iter()
            .filter(|b| !b.starts_with(&a.home))
            .map(PathBuf::as_path)
            .partition(|b| mount_of(mounts, b) == home);
        if !renamed.is_empty() {
            let what = format!(
                "backup archives of {}, renamed into its home: {}",
                a.user,
                renamed.len()
            );
            out.push(item(what, None, du(host, &renamed)?));
        }
        let mut folders: BTreeMap<&Path, Vec<&Path>> = BTreeMap::new();
        for b in stay {
            folders.entry(b.parent().unwrap_or(b)).or_default().push(b);
        }
        for (folder, archives) in folders {
            let what = format!(
                "backup archives of {}, kept where they are: {}",
                a.user,
                archives.len()
            );
            out.push(item(what, Some(folder), du(host, &archives)?));
            notices.push(notice(
                "backup-kept-in-place",
                format!(
                    "the backups of {} in {} are on another filesystem than its home, so they stay where they are",
                    a.user,
                    folder.display()
                ),
                Some(&folder.to_string_lossy()),
            ));
        }
        for log in &a.logs {
            let what = format!(
                "web logs of {}, renamed into its logs before their folder is retired",
                a.user
            );
            out.push(item(what, Some(log), du(host, &[log.as_path()])?));
        }
    }
    for (user, log) in logs_kept {
        out.push(item(
            format!("web logs of {user}, kept where they are"),
            Some(log),
            du(host, &[log.as_path()])?,
        ));
        notices.push(notice(
            "log-kept-in-place",
            format!(
                "the web logs {} of {user} are on another filesystem than {XPANEL_LOGS}, so they stay where they are",
                log.display()
            ),
            Some(&log.to_string_lossy()),
        ));
    }
    for root in f.mail_roots.iter().filter(|r| exists(host, r)) {
        let what = "mail root, renamed into the homes mailbox by mailbox".to_owned();
        out.push(item(
            what,
            Some(Path::new(root)),
            du(host, &[Path::new(root)])?,
        ));
    }
    for dir in f.backups.iter().filter(|r| exists(host, r)) {
        let what = "backup folder, kept where it is".to_owned();
        out.push(item(
            what,
            Some(Path::new(dir)),
            du(host, &[Path::new(dir)])?,
        ));
    }
    for w in webmail {
        let what = "webmail of the old panel, kept until its data is carried".to_owned();
        out.push(item(what, Some(w), du(host, &[w.as_path()])?));
    }
    if let Some(dir) = &database.datadir {
        out.push(item(
            "database data folder".to_owned(),
            Some(dir),
            du(host, &[dir.as_path()])?,
        ));
    }
    Ok(out)
}

/// A home and its place here, and mail outside a home and that home, must lie on one
/// filesystem, since a rename across filesystems is a copy. Backups and logs on another
/// filesystem stay where they lie instead (`adopted`). A mount point among the folders that move
/// is refused too.
fn pair_refusals(
    mounts: &[PathBuf],
    f: &PanelFacts,
    accounts: &[Account],
    retired: &Retired,
    out: &mut Vec<Notice>,
) {
    let mut moving: Vec<&Path> = retired
        .paths
        .iter()
        .chain(retired.deferred.iter().map(|d| &d.path))
        .map(PathBuf::as_path)
        .collect();
    let (mut named, mut outside) = (BTreeSet::new(), BTreeSet::new());
    for a in accounts {
        let (here, name) = (xpanel_home(a), a.xpanel_user.as_deref().unwrap_or(&a.user));
        let target = mount_of(mounts, &here);
        if mount_of(mounts, &a.home) != target {
            out.push(notice(
                "home-other-filesystem",
                format!(
                    "the home of {} ({}) has no place on its own filesystem: a home is renamed into place, never copied",
                    a.user,
                    a.home.display()
                ),
                Some(&a.user),
            ));
        } else if !here.to_str().is_some_and(|h| is_account_home(h, name))
            && outside.insert(target.clone())
        {
            out.push(notice(
                "home-disk-unsupported",
                format!(
                    "the home of {} ({}) lies on the filesystem mounted at {}, and /home does not: a home is renamed, never copied, and xPanel keeps its accounts below /home, or /home1 to /home99, only. Move the accounts of this server to another xPanel server from xWHM (Transfers)",
                    a.user,
                    a.home.display(),
                    target.display()
                ),
                Some(&target.to_string_lossy()),
            ));
        }
        if a.home != here {
            moving.push(&a.home);
        }
        for m in a
            .mailboxes
            .iter()
            .filter(|m| !m.maildir.starts_with(&a.home))
        {
            moving.push(&m.maildir);
            if mount_of(mounts, &m.maildir) != target {
                out.push(notice(
                    "mail-other-filesystem",
                    format!(
                        "the mail of {} ({}) is on another filesystem than the home of {}: mail is renamed into its home, never copied",
                        m.address,
                        m.maildir.display(),
                        a.user
                    ),
                    Some(&m.address),
                ));
            }
        }
    }
    let excused = f.unmount.map(Path::new);
    for path in moving {
        for m in mounts {
            if !m.starts_with(path) || excused.is_some_and(|e| m.starts_with(e) && m != e) {
                continue;
            }
            if named.insert(m.clone()) {
                out.push(notice(
                    "mount-point-moves",
                    format!(
                        "{} is a mount point at or below {}, which the migration renames: unmount it first",
                        m.display(),
                        path.display()
                    ),
                    Some(&m.to_string_lossy()),
                ));
            }
        }
    }
}

/// The sites whose PHP this server would have to build itself, which takes minutes to an hour: a
/// conversion never does so while they are stopped, so the plan names the version each gets. That
/// of aaPanel builds it before the stop.
fn php_not_built(host: &dyn Host, a: &Account) -> Option<Notice> {
    let release = read_text(host, "/etc/os-release")?;
    let here = profiles::profile_for_raw(&release)
        .ok()?
        .installable_php_versions();
    let instead = |d: &Domain| php_other_choice(d.php.as_deref()?, here.iter().copied());
    let sites: Vec<&Domain> = (a.domains.iter())
        .filter(|d| instead(d).is_some())
        .collect();
    let other = instead(sites.first()?)?;
    let sites: Vec<&str> = sites.iter().map(|d| d.name.as_str()).collect();
    let (sites, version) = (sites.join(", "), PHP_FROM_SOURCE);
    Some(notice(
        "php-version-installable",
        format!(
            "PHP {other} will run {sites}, whose PHP is {version} or older: this server builds PHP {version} itself, which takes minutes to an hour, so no conversion does it while the sites are stopped; after the conversion you can choose it for a site that needs it, once this command has built it: xwhmapi php install {version}"
        ),
        Some(&a.user),
    ))
}

/// What each account loses or keeps in another form: PHP 5.4, a full shell, a home kept below
/// another folder, and Plesk's mailbox and protected-folder passwords.
fn account_notices_of_plan(
    host: &dyn Host,
    panel: Panel,
    accounts: &[Account],
    out: &mut Vec<Notice>,
) {
    for a in accounts {
        if panel != Panel::Aapanel {
            out.extend(php_not_built(host, a));
        }
        if a.shell == "full" {
            out.push(notice(
                "shell-jailed",
                format!(
                    "{} signs in with a full shell; xPanel gives it a jailed one, so a tool outside the jail stops working for it",
                    a.user
                ),
                Some(&a.user),
            ));
        }
        if let Some(base) = &a.home_base {
            out.push(notice(
                "home-base",
                format!(
                    "the home of {} stays on its own filesystem, below {}",
                    a.user,
                    base.display()
                ),
                Some(&a.user),
            ));
        }
        if panel != Panel::Plesk {
            continue;
        }
        let unhashed = a
            .mailboxes
            .iter()
            .filter(|m| !m.password.is_some_and(HashScheme::kept_for_mail))
            .count();
        if unhashed > 0 {
            out.push(notice(
                "mailbox-password-encrypted",
                format!(
                    "Plesk keeps the passwords of {unhashed} mailboxes of {} encrypted with its own key and no hash: each gets a new password",
                    a.user
                ),
                Some(&a.user),
            ));
        }
        for d in &a.domains {
            let pd = format!("/var/www/vhosts/system/{}/pd", d.name);
            if list_dir(host, &pd).is_ok_and(|e| !e.is_empty()) {
                out.push(notice(
                    "protected-directory-md5",
                    format!(
                        "the protected folders of {} have users with MD5-crypt passwords, which are set again",
                        d.name
                    ),
                    Some(&d.name),
                ));
            }
        }
    }
}

/// The refusal of a MariaDB xPanel does not run on: 10.5 is the oldest one of the systems it installs
/// on, and the locked users a conversion makes came with 10.4. `running` is what the server says of
/// itself, which names the program; the package is asked where it does not answer.
fn mariadb_too_old(running: Option<&str>, package: Option<&DatabaseServer>) -> Option<Notice> {
    let version = match (running, package) {
        (Some(v), _) => v.to_ascii_lowercase().contains("mariadb").then_some(v)?,
        (None, Some(p)) if p.engine == "mariadb" => &p.version,
        _ => return None,
    };
    let version = version.split('-').next()?;
    let mut parts = version.split('.').map_while(|p| p.parse::<u32>().ok());
    if (parts.next()?, parts.next()?) >= (10, 5) {
        return None;
    }
    Some(notice(
        "database-too-old",
        format!(
            "this server runs MariaDB {version}, and xPanel needs 10.5 or newer. The conversion does not upgrade it, because no return undoes that. First make a dump of every database or a snapshot of the server: the upgrade has no way back. Then upgrade MariaDB under the old panel and plan again; on Enterprise Linux 8: systemctl stop mariadb && dnf module switch-to -y mariadb:10.11 && systemctl start mariadb && mariadb-upgrade. Without the upgrade, the accounts can still move to an xPanel server from xWHM (Transfers, server to server)"
        ),
        Some(version),
    ))
}

pub(super) const WITH_MARIADB: &str = "--with-mariadb";

/// Whether the database server that stays is MySQL, not MariaDB.
pub(super) fn keeps_mysql(d: &Detection) -> bool {
    d.database.as_ref().is_some_and(|s| s.engine == "mysql")
}

/// The database server's notices: an engine MariaDB cannot open, the server kept as it is, and
/// PostgreSQL databases.
fn database_notices(
    host: &dyn Host,
    d: &Detection,
    database: &LiveDatabase,
    accounts: &[Account],
    leaving: &mut Vec<String>,
    notices: &mut Vec<Notice>,
    refusals: &mut Vec<Notice>,
) -> Result<()> {
    let major = |v: &str| v.split('.').next()?.parse::<u32>().ok();
    let mysql8 = database
        .version
        .as_deref()
        .filter(|v| !v.to_ascii_lowercase().contains("mariadb"))
        .and_then(major)
        .is_some_and(|m| m >= 8)
        || d.database
            .as_ref()
            .is_some_and(|s| s.engine == "mysql" && major(&s.version).is_some_and(|m| m >= 8));
    if mysql8 {
        refusals.push(notice(
            "database-mysql8",
            "this server runs MySQL 8, whose data folder MariaDB cannot open: move the accounts to an xPanel server from xWHM (Transfers, server to server), which needs no room here",
            database.version.as_deref(),
        ));
    } else if let Some(s) = &d.database {
        let source = s.source.as_ref().map_or_else(
            || "the system's own source".to_owned(),
            |p| p.display().to_string(),
        );
        notices.push(notice(
            "database-server-kept",
            format!(
                "the database server ({} {}, package {} from {source}) stays as it is, with its package source, and keeps serving the databases where they lie",
                s.engine, s.version, s.package
            ),
            Some(&s.package),
        ));
    }
    refusals.extend(mariadb_too_old(
        database.version.as_deref(),
        d.database.as_ref(),
    ));
    if let Some(built) = &d.built_database {
        built_database_plan(host, &d.os, built, leaving, notices, refusals)?;
    }
    if database.users_shut {
        refusals.push(notice(
            "database-users-unreadable",
            "the database server cannot read its own list of users, mysql.user, most likely because its owner mariadb.sys was deleted: run mariadb-upgrade --force as root, then plan again",
            database.version.as_deref(),
        ));
    }
    let postgres = d
        .stack
        .databases
        .iter()
        .any(|e| e.starts_with("postgresql "));
    for a in accounts {
        for db in a.databases.iter().filter(|db| db.engine == "postgresql") {
            notices.push(notice(
                "postgresql-database",
                format!("{} is a PostgreSQL database of {}; it is kept in its server and named for review", db.name, a.user),
                Some(&db.name),
            ));
        }
    }
    if postgres
        && !accounts
            .iter()
            .any(|a| a.databases.iter().any(|db| db.engine == "postgresql"))
    {
        notices.push(notice(
            "postgresql-database",
            "a PostgreSQL server runs here; no account names a database of it",
            None,
        ));
    }
    Ok(())
}

/// The system's MariaDB takes the data of a server the panel built, and gives them back on a
/// return, so both must be of one series: a newer one changes its tables for good. `leaving` gets
/// the packages that keep it out.
fn built_database_plan(
    host: &dyn Host,
    os: &OsFacts,
    built: &BuiltDatabase,
    leaving: &mut Vec<String>,
    notices: &mut Vec<Notice>,
    refusals: &mut Vec<Notice>,
) -> Result<()> {
    // A system whose package tool is not known is refused already.
    let Ok(packager) = Packager::of(&os.id) else {
        return Ok(());
    };
    let settings = built::settings_file(packager);
    if exists(host, settings) {
        refusals.push(notice(
            "panel-shape-unsupported",
            format!("{settings} already exists: the replacement database server needs this name for its settings"),
            Some(settings),
        ));
    }
    // `dnf` reads the lists itself.
    if packager == Packager::Apt && packager.offered(host, "mariadb-server")?.is_none() {
        refusals.push(notice(
            "package-lists-missing",
            "the package lists of this server name no MariaDB: run `apt-get update`, then ask for the plan again",
            None,
        ));
        return Ok(());
    }
    let series = built::series(&built.version);
    let by = match built::source(host, os, built)? {
        Some(built::Source::System) => "the system's own packages",
        Some(built::Source::Vendor) => {
            leaving.extend(built::in_the_way(host, packager)?);
            leaving.sort();
            leaving.dedup();
            "MariaDB's own package repository, which stays for its updates"
        }
        None => {
            refusals.push(notice(
                "database-series-differs",
                format!(
                    "this server runs {}, and neither the system nor MariaDB's own repository offers a MariaDB {series} for it: only one of the same series can take its data and give them back",
                    built.version
                ),
                Some(&built.version),
            ));
            return Ok(());
        }
    };
    let place = if built.data == Path::new(MYSQL_DATA) {
        "its data stay where they are".to_owned()
    } else if built.own_disk {
        format!(
            "its data stay on their disk in {}, which {MYSQL_DATA} shows from then on, also after a restart",
            built.data.display()
        )
    } else {
        format!(
            "its data folder {} is renamed to {MYSQL_DATA}, never copied",
            built.data.display()
        )
    };
    notices.push(notice(
        "database-server-replaced",
        format!(
            "a MariaDB {series} of {by} takes the place of {} below {}: {place}, and no database answers meanwhile",
            built.version,
            built.base.display()
        ),
        Some(&built.version),
    ));
    notices.push(notice(
        "database-settings",
        built::settings_kept(built),
        Some(&built.version),
    ));
    let listens = run_quiet(host, &["ss", "-ltnp"]).unwrap_or_default();
    let outside = String::from_utf8_lossy(&listens.stdout)
        .lines()
        .filter_map(|l| l.split_whitespace().nth(3))
        .any(|at| at.ends_with(":3306") && !at.starts_with("127.") && !at.starts_with("[::1]"));
    if outside {
        notices.push(notice(
            "database-shut-outside",
            "the old database server listens on every address of this server, and here its port is closed to other machines: a program on another machine that uses a database here no longer reaches it",
            Some(&built.version),
        ));
    }
    // Ubuntu 26.04's package starts anew in another folder beside data that name no version.
    let named = ["mariadb_upgrade_info", "mysql_upgrade_info"]
        .iter()
        .filter_map(|f| read_text(host, &built.data.join(f).to_string_lossy()))
        .any(|t| t.contains("MariaDB"));
    if os.version_id == "26.04" && !named {
        refusals.push(notice(
            "database-version-unnamed",
            format!(
                "the data in {} do not name their version, and this system's MariaDB would start with empty ones: run mariadb-upgrade once and plan again",
                built.data.display()
            ),
            Some(&built.version),
        ));
    }
    Ok(())
}

/// What is written again for xPanel: each site's web and PHP settings, each zone and each
/// certificate's binding.
fn converted(accounts: &[Account]) -> Vec<PlanItem> {
    let mut out = Vec::new();
    for a in accounts {
        for d in &a.domains {
            out.push(PlanItem {
                what: format!("web and PHP settings of {}", d.name),
                path: d.doc_root.clone(),
                bytes: None,
            });
        }
        for z in &a.zones {
            out.push(PlanItem {
                what: format!("DNS zone {z}"),
                path: None,
                bytes: None,
            });
        }
        for c in &a.certificates {
            out.push(PlanItem {
                what: format!("certificate of {}", c.domain),
                path: c.path.clone(),
                bytes: None,
            });
        }
    }
    out
}

/// The other `/etc/passwd` rows with an account's user id: its FTP logins at the old panel, which
/// xPanel keeps as Pure-FTPd's own.
fn extra_logins(host: &dyn Host, accounts: &[Account]) -> Vec<String> {
    let users = passwd(host);
    let ids: Vec<u32> = accounts
        .iter()
        .filter_map(|a| users.get(a.source_login()))
        .map(|e| e.uid)
        .filter(|uid| *uid != 0)
        .collect();
    users
        .iter()
        .filter(|(name, e)| {
            ids.contains(&e.uid) && !accounts.iter().any(|a| a.source_login() == *name)
        })
        .map(|(name, _)| name.clone())
        .collect()
}

/// The logins that are gone or have another name after the conversion.
fn leaving_logins(accounts: &[Account], retired: &Retired) -> BTreeSet<String> {
    accounts
        .iter()
        .filter(|a| a.xpanel_user.as_ref().is_some_and(|u| *u != a.user))
        .map(|a| a.user.clone())
        .chain(retired.system_users.iter().cloned())
        .collect()
}

/// Sets the log rotation files aside that name a login of `leaving`: with one such file every
/// rotation of the server's logs ends as failed.
fn retire_rotations(
    host: &dyn Host,
    leaving: &BTreeSet<String>,
    retired: &mut Retired,
    notices: &mut Vec<Notice>,
) -> Result<()> {
    const DIR: &str = "/etc/logrotate.d";
    let mut aside = Vec::new();
    for (name, _) in list_dir(host, DIR)? {
        let path = PathBuf::from(format!("{DIR}/{name}"));
        let text = read_text(host, &format!("{DIR}/{name}")).unwrap_or_default();
        let names_one = text.lines().any(|line| {
            let mut words = line.split_whitespace();
            matches!(words.next(), Some("su" | "create" | "createolddir"))
                && words.any(|w| leaving.contains(w))
        });
        if names_one && !retired.paths.iter().any(|p| path.starts_with(p)) {
            aside.push(path.display().to_string());
            retired.paths.push(path);
        }
    }
    if !aside.is_empty() {
        notices.push(notice(
            "log-rotation-set-aside",
            format!(
                "the log rotation of {} names a login that is gone after the conversion, so it is set aside: write it again with a login of the server for a log you still keep",
                aside.join(", ")
            ),
            None,
        ));
    }
    Ok(())
}

/// Names the tasks of the server's own files that run as a login of `leaving`: cron skips the
/// whole file for one it cannot find. A file that leaves with the panel has none to name.
fn server_task_notices(
    host: &dyn Host,
    leaving: &BTreeSet<String>,
    retired: &Retired,
    notices: &mut Vec<Notice>,
) -> Result<()> {
    let own = list_dir(host, "/etc/cron.d")?;
    let own = own.iter().map(|(name, _)| format!("/etc/cron.d/{name}"));
    for file in std::iter::once("/etc/crontab".to_owned()).chain(own) {
        if retired.paths.iter().any(|p| p == Path::new(&file)) {
            continue;
        }
        let text = read_text(host, &file).unwrap_or_default();
        let login = text.lines().find_map(|line| {
            let line = line.trim();
            let at = if line.starts_with('@') { 1 } else { 5 };
            let word = line.split_whitespace().nth(at)?;
            (!line.starts_with('#') && leaving.contains(word)).then_some(word)
        });
        if let Some(login) = login {
            notices.push(notice(
                "server-task-login",
                format!(
                    "{file} runs a task as {login}, which is gone after the conversion, and cron then skips the whole file: name another login there",
                ),
                None,
            ));
        }
    }
    Ok(())
}

/// What `retired` leaves in place.
struct Keep<'a> {
    /// Homes, mail, backups, the logs that stay where they lie, the webmail and the database
    /// server's data.
    paths: Vec<PathBuf>,
    /// The web logs renamed into the accounts: a folder that holds one is retired after that.
    logs: Vec<PathBuf>,
    /// The panel's webmail, retired once its data is carried.
    webmail: Vec<PathBuf>,
    database_source: Option<&'a Path>,
    /// xPanel runs OpenLiteSpeed (`--engine=openlitespeed`): its packages, units, user and
    /// folders stay.
    openlitespeed: bool,
}

/// What the cutover stops and quarantines and `cleanup` removes: the panel's own units,
/// packages, sources, folders, users and databases, and the servers xPanel replaces (Exim,
/// BIND, vsftpd, ProFTPD, qmail). Never the database server's packages or source, a home, mail,
/// a backup or the database server's data. A folder that holds web logs waits until they are
/// renamed, and the webmail until its data is carried (`deferred`).
fn retired(
    host: &dyn Host,
    f: &PanelFacts,
    debian: bool,
    installed: &[Installed],
    database: &LiveDatabase,
    keep: &Keep,
    refusals: &mut Vec<Notice>,
) -> Result<Retired> {
    let ols = |patterns: &[&str], name: &str| {
        keep.openlitespeed && patterns.iter().any(|g| glob_match(g, name))
    };
    let mut kept = keep.paths.clone();
    if keep.openlitespeed {
        kept.extend(stack::OPENLITESPEED_PATHS.iter().map(PathBuf::from));
    }
    let unit_patterns: Vec<&str> = f
        .monitor_units
        .iter()
        .chain(f.units)
        .chain(stack::REPLACED_UNITS)
        .copied()
        .collect();
    let mut units: Vec<String> = unit_files(host, &unit_patterns)?
        .into_iter()
        .filter(|u| !ols(stack::OPENLITESPEED_UNITS, u.trim_end_matches(".service")))
        .collect();
    if let Some(root) = f.unmount {
        units.extend(mount_units(host, Path::new(root))?);
    }
    let replaced = if debian {
        stack::REPLACED_PACKAGES_DEBIAN
    } else {
        stack::REPLACED_PACKAGES_RHEL
    };
    let mut packages: Vec<String> = installed
        .iter()
        .filter(|p| {
            !stack::kept(&p.name)
                && !ols(stack::OPENLITESPEED_PACKAGES, &p.name)
                && (own_package(f, &p.name, &p.version)
                    || replaced.iter().any(|g| glob_match(g, &p.name)))
        })
        .map(|p| p.name.clone())
        .collect();
    packages.sort();
    packages.dedup();
    let mut paths = Vec::new();
    let mut deferred: Vec<Deferred> = Vec::new();
    for p in existing(
        host,
        f.paths
            .iter()
            .chain(stack::REPLACED_CONFIG)
            .chain(stack::REPLACED_STATE),
    ) {
        // The system's package of that name owns the folder where it is installed.
        if p.ends_with("phpmyadmin") && installed.iter().any(|i| i.name == "phpmyadmin") {
            continue;
        }
        if SYSTEM_PATHS.contains(&p.to_string_lossy().as_ref()) {
            refusals.push(notice(
                "system-folder-moves",
                format!(
                    "{} would be moved with the old panel, and it is a folder of the system itself",
                    p.display()
                ),
                Some(&p.to_string_lossy()),
            ));
            continue;
        }
        for p in without_kept(host, &p, &kept) {
            if keep.logs.iter().any(|l| l.starts_with(&p)) {
                if !deferred.iter().any(|d| d.path == p) {
                    deferred.push(Deferred {
                        path: p,
                        after: "log".to_owned(),
                    });
                }
            } else if !paths.contains(&p) {
                paths.push(p);
            }
        }
    }
    if debian {
        for p in settings_of(host, &packages)? {
            let source = |g: &&str| glob_match(g, &p.to_string_lossy());
            if !paths.iter().any(|q| p.starts_with(q)) && !f.package_sources.iter().any(source) {
                paths.push(p);
            }
        }
    }
    deferred.extend(keep.webmail.iter().map(|w| Deferred {
        path: w.clone(),
        after: "webmail".to_owned(),
    }));
    let users = passwd(host);
    let system_users = f
        .system_users
        .iter()
        .filter(|u| users.get(**u).is_some_and(|e| e.uid != 0))
        .filter(|u| !ols(stack::OPENLITESPEED_USERS, u))
        .map(|u| (*u).to_owned())
        .collect();
    let databases: Vec<String> = f
        .databases
        .iter()
        .filter(|db| {
            database
                .datadir
                .as_ref()
                .is_some_and(|dir| host.path(&dir.join(db)).is_dir())
        })
        .map(|db| (*db).to_owned())
        .collect();
    let package_sources = existing(host, f.package_sources.iter())
        .into_iter()
        .filter(|p| Some(p.as_path()) != keep.database_source)
        .filter(|p| !kept.contains(p))
        .collect();
    Ok(Retired {
        units,
        packages,
        package_sources,
        paths,
        system_users,
        customer_databases: databases
            .iter()
            .filter(|d| {
                stack::WEBMAIL_DATABASES.contains(&d.as_str())
                    || d.as_str() == stack::CYBERPANEL_DATABASE
            })
            .cloned()
            .collect(),
        databases,
        cron_marks: f.cron_marks.iter().map(|m| (*m).to_owned()).collect(),
        deferred,
    })
}

/// Whether an installed package is the panel's own, which no source may give back.
pub(crate) fn own_package(f: &PanelFacts, name: &str, version: &str) -> bool {
    f.packages.iter().any(|g| glob_match(g, name))
        || f.panel == Panel::Cloudpanel && cloudpanel::built(version)
}

/// The way out where no conversion is open.
pub const MOVE_INSTEAD: &str = "The accounts can still move: install xPanel on a new server and take them from there (xWHM, Transfers, or xwhmapi import server <this server> --all)";

/// The refusals the system itself gives: its version, a container, several panels, xPanel
/// already here, and the sign-in left when the old panel's users go.
fn refuse_system(host: &dyn Host, d: &Detection, f: &PanelFacts, out: &mut Vec<Notice>) {
    if !d.os.supported {
        out.push(notice(
            "os-unsupported",
            format!(
                "xPanel installs on Ubuntu 22.04, 24.04 and 26.04, Debian 12 and 13, AlmaLinux and Rocky Linux 8, 9 and 10, and CentOS Stream 9 and 10, not on {} {}. {MOVE_INSTEAD}",
                d.os.id, d.os.version_id
            ),
            None,
        ));
    }
    if let Some(kind) = &d.os.container {
        out.push(notice(
            "container",
            format!("this is a container ({kind}): xPanel needs a machine or a virtual machine with its own kernel"),
            None,
        ));
    }
    if !d.also_present.is_empty() {
        let names: Vec<&str> = std::iter::once(d.panel)
            .chain(d.also_present.iter().copied())
            .map(Panel::label)
            .collect();
        out.push(notice(
            "panels-several",
            format!(
                "more than one control panel is installed ({}): remove the one that is not in use first",
                names.join(", ")
            ),
            None,
        ));
    }
    if exists(host, "/opt/xpanel/current") {
        out.push(notice(
            "xpanel-installed",
            "xPanel is already installed on this server",
            None,
        ));
    }
    if d.panel == Panel::Plesk {
        let moved = plesk::moved_folders(host);
        if !moved.is_empty() {
            out.push(notice(
                "panel-folders-moved",
                format!(
                    "Plesk keeps its data in other folders here than it is installed with ({}): move the accounts to an xPanel server from xWHM (Transfers, server to server)",
                    moved.join(", ")
                ),
                Some("/etc/psa/psa.conf"),
            ));
        }
    }
    if d.panel == Panel::Generic {
        return;
    }
    let me = std::env::var("SUDO_USER")
        .ok()
        .filter(|u| !u.is_empty() && u != "root");
    if let Some(me) = me {
        if f.system_users.contains(&me.as_str()) {
            out.push(notice(
                "sign-in-lost",
                format!("you are signed in as {me}, a user of the old panel that the migration removes: sign in as root with a key"),
                Some(&me),
            ));
        }
        return;
    }
    let keyed = read_text(host, "/root/.ssh/authorized_keys").is_some_and(|t| {
        t.lines()
            .any(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
    });
    if !keyed {
        out.push(notice(
            "sign-in-lost",
            "root has no key to sign in with (/root/.ssh/authorized_keys): put your key there first",
            Some("/root/.ssh/authorized_keys"),
        ));
    }
    if permit_root_login(host).as_deref() == Some("no") {
        out.push(notice(
            "sign-in-lost",
            "root may not sign in over SSH here (PermitRootLogin no): allow it with a key for the migration",
            Some(SSHD_CONFIG),
        ));
    }
}

/// The first `PermitRootLogin` sshd reads outside a `Match` block: its drop-in folder comes first
/// where the main file includes it there, as the stock files of every supported system do.
fn permit_root_login(host: &dyn Host) -> Option<String> {
    let mut files: Vec<String> = list_dir(host, "/etc/ssh/sshd_config.d")
        .unwrap_or_default()
        .into_iter()
        .filter(|(n, dir)| !dir && n.ends_with(".conf"))
        .map(|(n, _)| format!("/etc/ssh/sshd_config.d/{n}"))
        .collect();
    files.sort();
    files.push(SSHD_CONFIG.to_owned());
    for file in files {
        let Some(text) = read_text(host, &file) else {
            continue;
        };
        for line in text.lines() {
            let mut words = line.split_whitespace();
            match words.next().map(str::to_ascii_lowercase).as_deref() {
                Some("match") => break,
                Some("permitrootlogin") => return words.next().map(str::to_ascii_lowercase),
                _ => {}
            }
        }
    }
    None
}

// --- One account, as the live reader gives it ----------------------------------------------------

/// Reads `id` with the release's live reader and maps its answer onto the account, with its
/// notices and its refusals. The name servers of each of its zones join `zones`.
fn read_account(
    host: &dyn Host,
    panel: Panel,
    id: &str,
    user: Option<&str>,
    passwd: &BTreeMap<String, PasswdEntry>,
    database: &LiveDatabase,
    zones: &mut Vec<Vec<String>>,
) -> Result<(Account, Vec<Notice>, Vec<Notice>)> {
    let dir = host
        .path(&Path::new("/var/lib/xpanel-inplace/read").join(uuid::Uuid::new_v4().to_string()));
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .map_err(LifecycleError::io_with(format!("create {}", dir.display())))?;
    let out = dir.join("plan.json");
    let answer = run_reader(host, panel, id, user, None, &out);
    let text = answer.and_then(|()| {
        std::fs::read(&out).map_err(LifecycleError::io_with("read the account's plan"))
    });
    // The answer holds password hashes: its folder goes whether it was read or not.
    let _ = std::fs::remove_dir_all(&dir);
    let read: Value = serde_json::from_slice(&text?)
        .map_err(LifecycleError::json_with("the account's plan is not JSON"))?;
    let mut account = account_of(panel, id, &read, passwd, database)?;
    zones.extend(list(&read["plan"]["dnsZones"]).map(|z| {
        list(&z["records"])
            .filter(|r| r["type"] == "NS" && r["name"] == "@")
            .filter_map(|r| r["content"].as_str().map(str::to_owned))
            .collect()
    }));
    account.disk_bytes = du(host, &[account.home.as_path()])?.unwrap_or(0);
    for m in &mut account.mailboxes {
        m.messages = checks::count_messages(&host.path(&m.maildir));
    }
    let notices = account_notices(&account, &read);
    let mut refusals = unmapped_databases(&account, &read);
    refusals.extend(dbox_mailboxes(host, &account));
    Ok((account, notices, refusals))
}

/// Each mailbox cPanel keeps in Dovecot's `mdbox` or `sdbox` format (a `mailboxes` folder, no
/// message a file of its own): xPanel serves Maildir and would show it empty.
fn dbox_mailboxes(host: &dyn Host, a: &Account) -> Vec<Notice> {
    let dbox = a.mailboxes.iter().filter(|m| {
        std::fs::symlink_metadata(host.path(&m.maildir.join("mailboxes"))).is_ok_and(|t| t.is_dir())
    });
    dbox.map(|m| {
        notice(
            "mailbox-format",
            format!(
                "the mailbox {} is stored in the mdbox format, which xPanel would show empty; convert it to Maildir in WHM (Mailbox Conversion) and run again",
                m.address
            ),
            Some(&a.user),
        )
    })
    .collect()
}

/// A database the plan imports under another name than its old one, whose adoption does not
/// rename it to that name: the import would find the new name empty.
fn unmapped_databases(a: &Account, read: &Value) -> Vec<Notice> {
    a.databases
        .iter()
        .filter_map(|d| {
            let new = d.xpanel_name.as_deref()?;
            let mapped = list(&read["adopt"]["databases"])
                .any(|m| text(&m["name"]).as_deref() == Some(&d.name) && text(&m["newName"]).as_deref() == Some(new));
            (!mapped).then(|| {
                notice(
                    "database-unmapped",
                    format!(
                        "the plan imports the database {} of {} as {new}, but its adoption keeps the old name, so the import would find {new} empty",
                        d.name, a.user
                    ),
                    Some(&a.user),
                )
            })
        })
        .collect()
}

/// The accounts the release's live reader finds, each as [`run_reader`] takes it.
pub(super) fn listed(host: &dyn Host, panel: Panel) -> Result<Vec<String>> {
    let agent = release_program("xpanel-agent");
    let agent = agent.to_string_lossy();
    let argv = [
        &agent,
        "inplace-read",
        "--panel",
        panel_name(panel),
        "--list",
    ];
    let o = run(host, &argv)?;
    if !o.ok() {
        return Err(unread(&o));
    }
    Ok(String::from_utf8_lossy(&o.stdout)
        .lines()
        .map(str::to_owned)
        .collect())
}

/// The programs that answer visitors now, as the release's live reader tells them.
pub(super) fn waiting_programs(host: &dyn Host) -> Result<Vec<u8>> {
    let agent = release_program("xpanel-agent");
    let o = run(
        host,
        &[&agent.to_string_lossy(), "inplace-read", "--list-programs"],
    )?;
    if o.ok() {
        Ok(o.stdout)
    } else {
        Err(unread(&o))
    }
}

/// Runs the release's live reader on the account `id` names, called `user` here where the engine
/// chose that, its answer written to `out` (a path as this program reaches it). `programs` is the
/// file of [`waiting_programs`] once the server's programs are stopped.
pub(crate) fn run_reader(
    host: &dyn Host,
    panel: Panel,
    id: &str,
    user: Option<&str>,
    programs: Option<&Path>,
    out: &Path,
) -> Result<()> {
    let agent = release_program("xpanel-agent");
    let (agent, out) = (agent.to_string_lossy(), out.to_string_lossy());
    let root = host.root().to_string_lossy().into_owned();
    let mut argv = vec![
        agent.as_ref(),
        "inplace-read",
        "--panel",
        panel_name(panel),
        "--account",
        id,
    ];
    let programs = programs.map(|p| p.to_string_lossy().into_owned());
    if let Some(programs) = &programs {
        argv.extend(["--programs", programs.as_str()]);
    }
    argv.extend(["--out", out.as_ref()]);
    if let Some(user) = user {
        argv.extend(["--user", user]);
    }
    if root != "/" {
        argv.extend(["--root", root.as_str()]);
    }
    let o = run(host, &argv)?;
    if o.ok() { Ok(()) } else { Err(unread(&o)) }
}

fn unread(o: &Output) -> LifecycleError {
    let why = String::from_utf8_lossy(&o.stderr);
    LifecycleError::prerequisite(
        "INPLACE_ACCOUNT_UNREADABLE",
        why.lines()
            .next()
            .filter(|l| !l.trim().is_empty())
            .unwrap_or("the reader failed")
            .chars()
            .take(300)
            .collect::<String>(),
    )
}

/// A program of the release this program runs from: `<release>/rust/bin/<name>`.
pub(crate) fn release_program(name: &str) -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.join(name)))
        .unwrap_or_else(|| PathBuf::from(name))
}

/// The panel's name as the reader takes it.
pub fn panel_name(panel: Panel) -> &'static str {
    match panel {
        Panel::Cpanel => "cpanel",
        Panel::Directadmin => "directadmin",
        Panel::Plesk => "plesk",
        Panel::Hestia => "hestia",
        Panel::Cyberpanel => "cyberpanel",
        Panel::Aapanel => "aapanel",
        Panel::Cloudpanel => "cloudpanel",
        Panel::Generic => "generic",
    }
}

/// The account a reader answer describes. Every name and path in it came from the panel's files
/// and is checked again here; an item that fails is left out and named.
fn account_of(
    panel: Panel,
    id: &str,
    read: &Value,
    passwd: &BTreeMap<String, PasswdEntry>,
    database: &LiveDatabase,
) -> Result<Account> {
    let plan = &read["plan"];
    let acc = &plan["account"];
    let adopt = &read["adopt"];
    let named_by_domain = matches!(panel, Panel::Plesk | Panel::Cyberpanel | Panel::Aapanel);
    let user = text(&plan["sourceUsername"])
        .or_else(|| (!named_by_domain).then(|| id.to_owned()))
        .filter(|u| valid_user(u))
        .ok_or_else(|| {
            LifecycleError::prerequisite(
                "INPLACE_ACCOUNT_USER",
                format!("the reader named no valid system user for {id}"),
            )
        })?;
    let named = text(&acc["username"]).filter(|u| valid_user(u) && *u != user);
    let entry = passwd.get(&user);
    let home = text(&adopt["home"])
        .map(PathBuf::from)
        .or_else(|| entry.map(|e| e.home.clone()))
        .unwrap_or_else(|| Path::new("/home").join(&user));
    if !safe_path(&home) {
        return Err(LifecycleError::prerequisite(
            "INPLACE_ACCOUNT_HOME",
            format!("the home of {user} is not a plain absolute path"),
        ));
    }
    // Every site of aaPanel belongs to its one login, so each account gets a login of its own.
    let (user, shared_login, xpanel_user) = match named {
        Some(own) if panel == Panel::Aapanel => (own, Some(user), None),
        named => (user, None, named),
    };
    let home_place = text(&adopt["place"])
        .map(PathBuf::from)
        .filter(|p| p.is_relative() && safe_path(&Path::new("/").join(p)));
    let new_home = text(&adopt["homeTarget"]).map_or_else(|| home.clone(), PathBuf::from);
    // The plan names each folder in the new home; this is where it lies in the old one.
    let lies = |folder: &Path| match &home_place {
        None => home.join(folder),
        Some(place) => match folder.strip_prefix(place) {
            Ok(rest) if rest.as_os_str().is_empty() => home.clone(),
            Ok(rest) => home.join(rest),
            Err(_) => new_home.join(folder),
        },
    };
    let shell = text(&acc["shell"])
        .filter(|s| matches!(s.as_str(), "none" | "jailed" | "full"))
        .unwrap_or_else(|| shell_of(entry.map(|e| e.shell.as_str()).unwrap_or("")).to_owned());
    let zones: Vec<Value> = list(&plan["dnsZones"]).cloned().collect();
    let dkim_kept: Vec<String> = list(&plan["dkimKept"])
        .filter_map(text)
        .map(|d| d.to_ascii_lowercase())
        .collect();
    let domains = list(&plan["domains"])
        .filter_map(|d| domain_of(d, &lies, &zones, &dkim_kept))
        .collect();
    let maildirs: BTreeMap<String, PathBuf> = list(&adopt["maildirs"])
        .filter_map(|m| {
            let path = PathBuf::from(text(&m["path"])?);
            safe_path(&path).then_some(())?;
            Some((text(&m["address"])?.to_ascii_lowercase(), path))
        })
        .collect();
    let responders: BTreeSet<String> = list(&plan["autoresponders"])
        .filter(|r| r["enabled"] != Value::Bool(false))
        .filter_map(|r| text(&r["address"]))
        .map(|a| a.to_ascii_lowercase())
        .collect();
    let mailboxes = list(&plan["mailboxes"])
        .filter_map(|m| {
            let address = text(&m["address"])
                .filter(|a| valid_address(a))?
                .to_ascii_lowercase();
            let maildir = maildirs.get(&address).cloned().or_else(|| {
                let rel = PathBuf::from(text(&m["maildir"])?);
                (rel.is_relative() && safe_path(&Path::new("/").join(&rel))).then(|| lies(&rel))
            })?;
            Some(Mailbox {
                autoresponder: responders.contains(&address),
                own_inbox: m["mainInbox"] == Value::Bool(true),
                address,
                maildir,
                password: scheme(m),
                quota_bytes: megabytes(&m["quotaMb"]),
                messages: None,
            })
        })
        .collect();
    let forwarders = list(&plan["mail"])
        .flat_map(|group| {
            let domain = text(&group["domain"]).unwrap_or_default();
            list(&group["forwarders"])
                .filter_map(|f| {
                    let local = text(&f["local"])?;
                    let address = if local.contains('@') {
                        local
                    } else {
                        format!("{local}@{domain}")
                    };
                    let to: Vec<String> = list(&f["to"])
                        .filter_map(text)
                        .filter(|t| valid_address(t))
                        .collect();
                    valid_address(&address).then(|| Forwarder {
                        address: address.to_ascii_lowercase(),
                        to,
                    })
                })
                .collect::<Vec<_>>()
        })
        .collect();
    let applications = list(&plan["applications"])
        .filter_map(|a| {
            Some(Application {
                site: text(&a["site"])?,
                folder: lies(Path::new(&text(&a["root"])?)),
                running: a["running"] == true,
                unit: text(&a["unit"]).filter(|u| valid_unit(u).is_ok()),
            })
        })
        .collect();
    let engines: BTreeMap<String, String> = list(&adopt["databases"])
        .filter_map(|d| match d {
            Value::String(name) => Some((name.clone(), "mariadb".to_owned())),
            _ => Some((
                text(&d["name"])?,
                text(&d["engine"]).unwrap_or_else(|| "mariadb".to_owned()),
            )),
        })
        .collect();
    let databases: Vec<Database> = list(&plan["databases"])
        .filter_map(|d| {
            let here = text(&d["name"]).filter(|n| valid_database(n))?;
            let name = text(&d["sourceName"])
                .filter(|n| valid_database(n))
                .unwrap_or_else(|| here.clone());
            Some(Database {
                engine: engines
                    .get(&name)
                    .or_else(|| engines.get(&here))
                    .cloned()
                    .unwrap_or_else(|| "mariadb".to_owned()),
                xpanel_name: (here != name).then_some(here),
                name,
            })
        })
        .collect();
    let source_of = |name: &str| {
        databases
            .iter()
            .find(|d| d.xpanel_name.as_deref() == Some(name))
            .map_or_else(|| name.to_owned(), |d| d.name.clone())
    };
    let listed: Vec<String> = list(&plan["remoteDbHosts"]).filter_map(text).collect();
    // xPanel lets the users of an account in from this server and from the addresses on its
    // Remote Database Access list, never one user from an address of its own.
    let kept = |host: &str| {
        matches!(host, "localhost" | "127.0.0.1" | "::1") || listed.iter().any(|l| l == host)
    };
    let database_users = list(&plan["dbUsers"])
        .flat_map(|u| {
            let here = text(&u["name"]).filter(|n| valid_database(n));
            let name = text(&u["sourceName"])
                .filter(|n| valid_database(n))
                .or_else(|| here.clone());
            let hosts: Vec<String> = list(&u["hosts"])
                .filter_map(text)
                .filter(|h| valid_db_host(h))
                .collect();
            let hosts = if hosts.is_empty() {
                vec!["localhost".to_owned()]
            } else {
                hosts
            };
            let grants: Vec<Grant> = list(&u["grants"])
                .filter_map(|g| {
                    Some(Grant {
                        database: source_of(&text(&g["database"])?),
                        privileges: list(&g["privileges"]).filter_map(text).collect(),
                    })
                })
                .collect();
            let plugin = text(&u["authPlugin"]);
            hosts
                .into_iter()
                .filter_map(|host| {
                    let name = name.clone()?;
                    Some(DatabaseUser {
                        plugin: plugin
                            .clone()
                            .or_else(|| {
                                database.plugins.get(&(name.clone(), host.clone())).cloned()
                            })
                            .unwrap_or_default(),
                        xpanel_name: here.clone().filter(|h| *h != name),
                        xpanel_host: (!kept(&host)).then(|| "localhost".to_owned()),
                        name,
                        host,
                        grants: grants.clone(),
                    })
                })
                .collect::<Vec<_>>()
        })
        .collect();
    let certificate_paths: Vec<PathBuf> = list(&adopt["certificates"])
        .filter_map(text)
        .map(PathBuf::from)
        .filter(|p| safe_path(p))
        .collect();
    let certificates = list(&plan["certificates"])
        .filter_map(|c| {
            let domain = text(&c["domain"])
                .or_else(|| list(&c["names"]).find_map(text))?
                .to_ascii_lowercase();
            let path = certificate_paths
                .iter()
                .find(|p| {
                    p.iter().any(|part| {
                        let part = part.to_string_lossy();
                        [".crt", ".cert", ".pem"]
                            .iter()
                            .find_map(|end| part.strip_suffix(end))
                            .unwrap_or(&part)
                            == domain
                    })
                })
                .cloned();
            Some(Certificate {
                domain,
                path,
                not_after: text(&c["notAfter"]),
            })
        })
        .collect();
    let ftp_users = list(&plan["ftpAccounts"])
        .filter_map(|f| {
            let login = |key: &str| {
                text(&f[key]).filter(|n| {
                    !n.is_empty() && !n.chars().any(|c| c.is_control() || c.is_whitespace())
                })
            };
            let here = login("login")?;
            let name = login("sourceLogin").unwrap_or_else(|| here.clone());
            let dir = text(&f["ftpDir"]).unwrap_or_default();
            let dir = Path::new(dir.trim_start_matches('/'));
            (dir.as_os_str().is_empty() || safe_path(&Path::new("/").join(dir))).then(|| FtpUser {
                password: scheme(f),
                home: lies(dir),
                xpanel_name: (here != name).then_some(here),
                name,
            })
        })
        .collect();
    Ok(Account {
        shared_login,
        home_place,
        xpanel_user,
        package: text(&acc["sourcePlan"]),
        owner: text(&acc["owner"]).filter(|o| valid_user(o) && o != "root"),
        suspended: acc["suspended"] == Value::Bool(true),
        shell,
        limits: limits_of(acc),
        features: list(&acc["features"])
            .filter_map(|f| serde_json::from_value::<Feature>(f.clone()).ok())
            .collect(),
        domains,
        mailboxes,
        forwarders,
        databases,
        database_users,
        zones: zones
            .iter()
            .filter_map(|z| text(&z["zone"]))
            .filter(|z| xpanel_os::validate::is_domain_name(z))
            .collect(),
        certificates,
        cron_jobs: list(&plan["cronJobs"])
            .filter_map(|j| {
                let (at, command) = (text(&j["schedule"])?, text(&j["command"])?);
                Some(CronJob {
                    line: format!("{at} {command}"),
                    held: text(&j["held"]),
                })
            })
            .collect(),
        php_extensions: serde_json::from_value(plan["phpExtensions"].clone()).unwrap_or_default(),
        ftp_users,
        password: scheme(acc),
        disk_bytes: 0,
        backups: Vec::new(),
        logs: Vec::new(),
        applications,
        home_base: None,
        user,
        home,
    })
}

/// The limits with the panel's own names where the reader gives them; otherwise the plan's
/// limits under the plan's own keys.
fn limits_of(acc: &Value) -> Vec<Limit> {
    let named: Vec<Limit> = list(&acc["limits"])
        .filter_map(|l| serde_json::from_value(l.clone()).ok())
        .collect();
    if !named.is_empty() {
        return named;
    }
    let value = |v: &Value| match v {
        Value::Number(n) => Some(n.to_string()),
        Value::String(s) => Some(s.clone()),
        _ => None,
    };
    let mut out = Vec::new();
    for (key, xpanel) in [
        ("diskQuotaMb", "diskMb"),
        ("bandwidthMbMonth", "bandwidthMbMonth"),
    ] {
        if let Some(v) = value(&acc[key]) {
            out.push(Limit {
                source_name: key.to_owned(),
                source_value: v,
                xpanel_name: Some(xpanel.to_owned()),
            });
        }
    }
    if let Some(caps) = acc["caps"].as_object() {
        for (cap, v) in caps {
            if let Some(v) = value(v) {
                out.push(Limit {
                    source_name: format!("caps.{cap}"),
                    source_value: v,
                    xpanel_name: Some(cap.clone()),
                });
            }
        }
    }
    out
}

fn domain_of(
    d: &Value,
    lies: &dyn Fn(&Path) -> PathBuf,
    zones: &[Value],
    dkim_kept: &[String],
) -> Option<Domain> {
    let name = text(&d["name"])?.to_ascii_lowercase();
    let wildcard_name = name.strip_prefix("*.").unwrap_or(&name);
    if !xpanel_os::validate::is_domain_name(wildcard_name) {
        return None;
    }
    let kind = text(&d["kind"])
        .filter(|k| matches!(k.as_str(), "primary" | "addon" | "subdomain" | "alias"))?;
    let kind = if kind != "primary" && d["redirect"].is_object() {
        "redirect".to_owned()
    } else {
        kind
    };
    let folder = |field: &str| {
        let r = PathBuf::from(text(&d[field])?);
        let r = if r.is_absolute() { r } else { lies(&r) };
        safe_path(&r).then_some(r)
    };
    let dkim_selector = if dkim_kept.contains(&name) {
        dkim_selector(zones, &name)
    } else {
        None
    };
    Some(Domain {
        parent: text(&d["parent"]).map(|p| p.to_ascii_lowercase()),
        doc_root: folder("docRoot"),
        wildcard: d["wildcard"] == Value::Bool(true),
        wildcard_doc_root: folder("wildcardDocRoot"),
        suspended: d["suspended"] == Value::Bool(true),
        without_site: d["withoutSite"] == Value::Bool(true),
        php: text(&d["phpVersion"]),
        dkim_selector,
        kind,
        name,
    })
}

/// The selector of the domain's DKIM key: the `<selector>._domainkey.<domain>` TXT record of a
/// zone, its name written in full, with a final dot, or relative to the zone.
fn dkim_selector(zones: &[Value], domain: &str) -> Option<String> {
    let suffix = format!("._domainkey.{domain}");
    zones.iter().find_map(|z| {
        let zone = text(&z["zone"])?.to_ascii_lowercase();
        list(&z["records"]).find_map(|r| {
            if !text(&r["type"]).is_some_and(|t| t.eq_ignore_ascii_case("TXT")) {
                return None;
            }
            let rname = text(&r["name"])?.to_ascii_lowercase();
            let full = match rname.strip_suffix('.') {
                Some(full) => full.to_owned(),
                None if rname == zone || rname.ends_with(&format!(".{zone}")) => rname,
                None => format!("{rname}.{zone}"),
            };
            let selector = full.strip_suffix(&suffix)?;
            (!selector.is_empty() && !selector.contains('.')).then(|| selector.to_owned())
        })
    })
}

/// The scheme of the hash a plan item carries; a password the reader could not keep is set again.
fn scheme(item: &Value) -> Option<HashScheme> {
    match text(&item["authString"]) {
        Some(hash) => HashScheme::of(&hash),
        None if item["passwordResetRequired"] == Value::Bool(true) => Some(HashScheme::Other),
        None => None,
    }
}

/// Which of the account's scheduled tasks run again once the conversion was verified.
fn task_notices(a: &Account) -> Vec<Notice> {
    let (held, back): (Vec<&CronJob>, Vec<&CronJob>) =
        a.cron_jobs.iter().partition(|j| j.held.is_some());
    let mut out = Vec::new();
    if a.suspended && !a.cron_jobs.is_empty() {
        out.push(notice(
            "tasks-stay-paused",
            format!(
                "the account is suspended, so its {} scheduled tasks stay paused",
                a.cron_jobs.len()
            ),
            Some(&a.user),
        ));
    } else if !back.is_empty() {
        out.push(notice(
            "tasks-run-again",
            format!(
                "{} scheduled tasks run again once the conversion was verified; {} stay paused",
                back.len(),
                held.len()
            ),
            Some(&a.user),
        ));
    }
    let own: Vec<&str> = held
        .iter()
        .filter(|j| j.held.as_deref() == Some("cron-in-crontab"))
        .map(|j| j.line.as_str())
        .collect();
    if !own.is_empty() {
        out.push(notice(
            "cron-in-crontab",
            format!(
                "a crontab of the server itself holds these tasks and goes on running them, so they stay paused in xPanel: {}",
                own.join("; ")
            ),
            Some(&a.user),
        ));
    }
    out
}

/// The reader's review of the account and each password set again.
fn account_notices(a: &Account, read: &Value) -> Vec<Notice> {
    let mut out: Vec<Notice> = list(&read["unmapped"])
        .filter_map(|u| {
            Some(Notice {
                // An import leaves the tasks paused; `task_notices` says what a conversion does.
                code: text(&u["code"]).filter(|c| !c.is_empty() && c != "cron-paused")?,
                message: [&u["message"], &u["snippet"]]
                    .into_iter()
                    .filter_map(text)
                    .collect::<Vec<_>>()
                    .join("\n"),
                subject: Some(a.user.clone()),
            })
        })
        .collect();
    out.extend(task_notices(a));
    // One without its key does not move.
    let named: Vec<String> = list(&read["plan"]["certificates"])
        .filter(|c| c["hasKey"] != Value::Bool(false))
        .flat_map(|c| list(&c["names"]).filter_map(text))
        .map(|n| n.to_ascii_lowercase())
        .collect();
    let bare: Vec<&str> = a
        .domains
        .iter()
        .map(|d| d.name.as_str())
        .filter(|d| !d.starts_with("*.") && !named.iter().any(|n| checks::covers(n, d)))
        .collect();
    if !bare.is_empty() {
        out.push(notice(
            "https-without-certificate",
            format!(
                "no certificate names {}: HTTPS answers there with the server's own certificate, which browsers warn about, and HTTP does not redirect to it, until AutoSSL issues one",
                bare.join(", ")
            ),
            Some(&a.user),
        ));
    }
    let unnamed: Vec<&str> = a
        .domains
        .iter()
        .filter(|d| d.php.is_none() && d.doc_root.is_some() && !d.without_site)
        .filter(|d| !matches!(d.kind.as_str(), "alias" | "redirect"))
        .map(|d| d.name.as_str())
        .collect();
    if !unnamed.is_empty() {
        out.push(notice(
            "php-version-unknown",
            format!(
                "the panel names no PHP version for {}: each runs on this server's default version",
                unnamed.join(", ")
            ),
            Some(&a.user),
        ));
    }
    let lost = |p: Option<HashScheme>| p.is_some_and(|s| !s.kept());
    let mut reset: Vec<&str> = Vec::new();
    if lost(a.password) {
        reset.push(&a.user);
    }
    reset.extend(
        a.mailboxes
            .iter()
            .filter(|m| m.password.is_some_and(|s| !s.kept_for_mail()))
            .map(|m| m.address.as_str()),
    );
    reset.extend(
        a.ftp_users
            .iter()
            .filter(|f| lost(f.password))
            .map(|f| f.name.as_str()),
    );
    for who in reset {
        out.push(Notice {
            code: "password-set-again".to_owned(),
            message: format!("the password of {who} is stored in a form this server cannot check and is set again"),
            subject: Some(who.to_owned()),
        });
    }
    out
}

// --- The database server ----------------------------------------------------------------------

/// What the plan reads of the running database server: its version, data folder and the plugin
/// of each user. Nothing is read when no server answers.
#[derive(Debug, Default)]
pub(crate) struct LiveDatabase {
    pub version: Option<String>,
    pub datadir: Option<PathBuf>,
    pub plugins: BTreeMap<(String, String), String>,
    /// The accounts are there, but their view `mysql.user` cannot be read.
    pub users_shut: bool,
}

impl LiveDatabase {
    fn read(host: &dyn Host, panel: Panel) -> Self {
        let client = db_client(host, panel);
        let rows = sql(host, &client, "SELECT VERSION(), @@datadir").unwrap_or_default();
        let Some(first) = rows.first() else {
            let datadir = exists(host, "/var/lib/mysql").then(|| PathBuf::from("/var/lib/mysql"));
            return Self {
                datadir,
                ..Self::default()
            };
        };
        let datadir = first
            .get(1)
            .map(|d| PathBuf::from(d.trim_end_matches('/')))
            .filter(|d| safe_path(d));
        let users = sql(
            host,
            &client,
            "SELECT HEX(User), HEX(Host), plugin FROM mysql.user",
        );
        let users_shut = users.is_none()
            && sql(host, &client, "SELECT 1 FROM mysql.global_priv LIMIT 1").is_some();
        let plugins = users
            .unwrap_or_default()
            .into_iter()
            .filter_map(|r| Some(((unhex(r.first()?)?, unhex(r.get(1)?)?), r.get(2)?.clone())))
            .collect();
        Self {
            version: first.first().cloned(),
            datadir,
            plugins,
            users_shut,
        }
    }
}

/// Writes the root sign-in to a database server the panel built, or whose root only the panel can
/// sign in ([`database_sign_in`]), while the panel is there to give it.
pub(crate) fn write_database_sign_in(host: &dyn Host) -> Result<()> {
    let there = |panel: Panel| facts(panel).markers.iter().any(|m| exists(host, m));
    let text = if there(Panel::Aapanel) {
        aapanel::sign_in(host)?
    } else if there(Panel::Directadmin) {
        directadmin::sign_in(host)
    } else if there(Panel::Cloudpanel) {
        cloudpanel::sign_in(host)
    } else {
        None
    };
    if let Some(text) = text
        // A command that works meanwhile never finds it half written.
        && read_text(host, PANEL_SIGN_IN).as_ref() != Some(&text)
    {
        let file = Path::new(PANEL_SIGN_IN);
        private_dir(host, Path::new(JOURNAL_DIR))?;
        write_private(&host.path(file), text.as_bytes())?;
    }
    Ok(())
}

/// The database client of the server as the panel signs in to it, before the cutover.
pub(crate) fn db_client(host: &dyn Host, panel: Panel) -> Vec<String> {
    if panel == Panel::Plesk {
        return vec!["/usr/sbin/plesk".to_owned(), "db".to_owned()];
    }
    let mut argv = vec![mysql_program(host)];
    if let Some(sign_in) = database_sign_in(host) {
        argv.push(sign_in);
        return argv;
    }
    let defaults = if panel == Panel::Directadmin {
        "/usr/local/directadmin/conf/my.cnf"
    } else {
        "/root/.my.cnf"
    };
    if exists(host, defaults) {
        argv.push(format!("--defaults-extra-file={defaults}"));
    }
    argv
}

/// The MariaDB or MySQL client this server has.
pub fn mysql_program(host: &dyn Host) -> String {
    [
        "/usr/bin/mariadb",
        "/usr/bin/mysql",
        "/usr/local/bin/mysql",
        "/usr/local/mysql/bin/mysql",
    ]
    .into_iter()
    .find(|p| exists(host, p))
    .unwrap_or("mariadb")
    .to_owned()
}

/// Rows of a statement that only reads, each split on tabs. None when the server did not answer.
/// Raw output: a backslash in a value (`bob\_wp` of a grant) is printed as it is.
pub(crate) fn sql(host: &dyn Host, client: &[String], statement: &str) -> Option<Vec<Vec<String>>> {
    let mut argv: Vec<&str> = client.iter().map(String::as_str).collect();
    argv.extend(["-N", "-B", "-r", "-e", statement]);
    let o = run_quiet(host, &argv).filter(Output::ok)?;
    Some(
        String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter(|l| !l.is_empty())
            .map(|l| l.split('\t').map(str::to_owned).collect())
            .collect(),
    )
}

pub(crate) fn unhex(h: &str) -> Option<String> {
    String::from_utf8(hex::decode(h).ok()?).ok()
}

// --- The system ---------------------------------------------------------------------------------

fn os_facts(host: &dyn Host) -> OsFacts {
    let text = read_text(host, "/etc/os-release").unwrap_or_default();
    let field = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
            .map(|v| v.trim().trim_matches('"').trim_matches('\'').to_owned())
            .unwrap_or_default()
    };
    let (id, version_id) = (field("ID"), field("VERSION_ID"));
    let major = version_id.split('.').next().unwrap_or("");
    let supported = match id.as_str() {
        "ubuntu" => matches!(version_id.as_str(), "22.04" | "24.04" | "26.04"),
        "debian" => matches!(version_id.as_str(), "12" | "13"),
        "almalinux" | "rocky" => matches!(major, "8" | "9" | "10"),
        "centos" => matches!(major, "9" | "10"),
        _ => false,
    };
    OsFacts {
        id,
        version_id,
        supported,
        container: container(host),
    }
}

/// A container the system runs in, as systemd, Docker or OpenVZ say it.
fn container(host: &dyn Host) -> Option<String> {
    if let Some(kind) = read_text(host, "/run/systemd/container")
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
    {
        return Some(kind);
    }
    if let Ok(env) = std::fs::read(host.path(Path::new("/proc/1/environ")))
        && let Some(kind) = env
            .split(|b| *b == 0)
            .find_map(|v| v.strip_prefix(b"container="))
            .filter(|v| !v.is_empty())
    {
        return Some(String::from_utf8_lossy(kind).into_owned());
    }
    if exists(host, "/.dockerenv") {
        return Some("docker".to_owned());
    }
    (exists(host, "/proc/vz") && !exists(host, "/proc/bc")).then(|| "openvz".to_owned())
}

fn debian_family(host: &dyn Host) -> bool {
    let id = os_facts(host).id;
    match id.as_str() {
        "ubuntu" | "debian" => true,
        "almalinux" | "rocky" | "centos" | "rhel" | "cloudlinux" => false,
        _ => exists(host, "/etc/debian_version"),
    }
}

/// An installed package: its name, version and the bytes it holds installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Installed {
    pub name: String,
    pub version: String,
    pub bytes: u64,
}

/// Every installed package, as the package database lists it.
fn installed(host: &dyn Host, debian: bool) -> Result<Vec<Installed>> {
    let argv: &[&str] = if debian {
        &[
            "dpkg-query",
            "-W",
            "-f=${db:Status-Abbrev}\t${Package}\t${Version}\t${Installed-Size}\n",
        ]
    } else {
        &["rpm", "-qa", "--qf", "%{NAME}\t%{VERSION}\t%{SIZE}\n"]
    };
    let Some(o) = run_quiet(host, argv) else {
        return Ok(Vec::new());
    };
    let text = String::from_utf8_lossy(&o.stdout);
    let mut out = Vec::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        let (name, version, size) = if debian {
            // The second letter of the status is the state: installed, half-installed, held ...
            let state = f.first().and_then(|s| s.chars().nth(1));
            if f.len() < 4 || matches!(state, None | Some('n' | 'c')) {
                continue;
            }
            (f[1], f[2], f[3].trim().parse::<u64>().unwrap_or(0) * 1024)
        } else {
            if f.len() < 3 {
                continue;
            }
            (f[0], f[1], f[2].trim().parse::<u64>().unwrap_or(0))
        };
        out.push(Installed {
            name: name.to_owned(),
            version: version.to_owned(),
            bytes: size,
        });
    }
    Ok(out)
}

/// The installed packages of other sources than the system's that hold a file of one of `incoming`,
/// the packages xPanel installs, and those of the same sources that need them: rpm lays no file
/// over that of another package, so `postfix3` goes before `postfix` comes.
fn rivals(host: &dyn Host, incoming: &[String]) -> Result<Vec<String>> {
    if incoming.is_empty() {
        return Ok(Vec::new());
    }
    let mut ask = vec!["-l"];
    ask.extend(incoming.iter().map(String::as_str));
    let theirs = Packager::newest(host, &ask)?.stdout;
    let theirs = String::from_utf8_lossy(&theirs);
    let theirs: BTreeSet<&str> = theirs.lines().collect();
    let list = "[%{=NAME}\t%{=VENDOR}\t%{FILEFLAGS:fflags}\t%{FILEMODES:perms}\t%{FILENAMES}\n]";
    let held = run_ok(host, &["rpm", "-qa", "--qf", list])?.stdout;
    let held = String::from_utf8_lossy(&held);
    let held: Vec<[&str; 5]> = held
        .lines()
        .filter_map(|l| l.splitn(5, '\t').collect::<Vec<_>>().try_into().ok())
        .collect();
    let system = held.iter().find(|h| h[4] == "/etc/redhat-release");
    let system = system.map(|h| h[1]);
    let mut sources = BTreeSet::new();
    let mut names = Vec::new();
    for [name, vendor, flags, mode, file] in &held {
        // Several packages may own a folder, a link to a build (`a`) and a file no package lays (`g`).
        let shared = mode.starts_with('d') || flags.contains(['a', 'g']);
        if !shared
            && Some(*vendor) != system
            && theirs.contains(file)
            && !stack::kept(name)
            && !incoming.iter().any(|i| i == name)
        {
            sources.insert(*vendor);
            names.push((*name).to_owned());
        }
    }
    names.sort();
    names.dedup();
    loop {
        let mut more = Packager::Dnf.removal_takes(host, &names)?;
        more.retain(|m| {
            held.iter()
                .any(|h| h[0] == m.as_str() && sources.contains(h[1]))
        });
        if more.is_empty() {
            return Ok(names);
        }
        names.extend(more);
    }
}

/// The installed packages that need one of those the plan retires. They go with them, and come back
/// with them on a return: rpm removes none by itself. The plan refuses where the server cannot do
/// without one: its database server, its way in and what dnf itself never removes.
pub(super) fn take_dependents(host: &dyn Host, packager: Packager, plan: &mut Plan) {
    let taken = match packager.removal_takes(host, &plan.retired.packages) {
        Ok(taken) if taken.is_empty() => return,
        Ok(taken) => taken,
        Err(why) => {
            plan.refusals.push(notice(
                "package-removal-untried",
                format!("the removal of the old panel's packages could not be tried: {why}"),
                None,
            ));
            return;
        }
    };
    let mut protected = vec!["openssh-server".to_owned()];
    for file in existing(host, [&"/etc/dnf/protected.d/*.conf"].into_iter()) {
        let text = read_text(host, &file.to_string_lossy()).unwrap_or_default();
        protected.extend(text.lines().map(|l| l.trim().to_owned()));
    }
    let needed = |p: &&String| stack::kept(p) || protected.iter().any(|g| glob_match(g, p));
    let kept: Vec<String> = taken.iter().filter(needed).cloned().collect();
    if !kept.is_empty() {
        plan.refusals.push(notice(
            "removal-takes-needed",
            format!(
                "removing the old panel's packages would also remove {}, which this server needs: install the system's own package of what they take from the old panel's, then plan again",
                kept.join(", ")
            ),
            None,
        ));
        return;
    }
    plan.notices.push(notice(
        "packages-removed-with-panel",
        format!(
            "these packages need one of the old panel's and go with them: {}. What xPanel needs of them comes back with it; install the others again afterwards where you use them",
            taken.join(", ")
        ),
        None,
    ));
    if packager == Packager::Dnf {
        plan.retired.packages.extend(taken);
        plan.retired.packages.sort();
    }
}

/// The settings files below `/etc` that Debian packages brought. apt leaves them when it removes the
/// package: its scheduled jobs would run on, and its settings of other programs would still count.
fn settings_of(host: &dyn Host, packages: &[String]) -> Result<Vec<PathBuf>> {
    if packages.is_empty() {
        return Ok(Vec::new());
    }
    let mut argv = vec!["dpkg-query", "-W", "-f=${Conffiles}\n"];
    argv.extend(packages.iter().map(String::as_str));
    let out = run_ok(host, &argv)?;
    // ` /etc/cron.daily/50plesk-daily <md5>`, with `obsolete` after it for one a later version left.
    let files = String::from_utf8_lossy(&out.stdout);
    Ok(files
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .filter(|p| p.starts_with("/etc/") && exists(host, p))
        .map(PathBuf::from)
        .collect())
}

/// The units among `names` that run now.
fn active_units(host: &dyn Host, names: &[&str]) -> Result<Vec<String>> {
    let mut argv = vec!["systemctl", "is-active"];
    argv.extend(names);
    let Some(o) = run_quiet(host, &argv) else {
        return Ok(Vec::new());
    };
    Ok(String::from_utf8_lossy(&o.stdout)
        .lines()
        .zip(names)
        .filter(|(state, _)| state.trim() == "active")
        .map(|(_, n)| (*n).to_owned())
        .collect())
}

/// The services present on the system whose names match the patterns (`.service` left out), and
/// what starts them under the same name, except the units xPanel runs under the same names.
fn unit_files(host: &dyn Host, patterns: &[&str]) -> Result<Vec<String>> {
    let mut out = BTreeSet::new();
    for dir in UNIT_DIRS {
        for (name, _) in list_dir(host, dir)? {
            let Some((unit, kind)) = name.rsplit_once('.') else {
                continue;
            };
            if kind != "service" && !is_trigger_unit(&name) {
                continue;
            }
            let shared = stack::XPANEL_UNITS.iter().any(|g| glob_match(g, unit));
            if !unit.contains('@') && !shared && patterns.iter().any(|g| glob_match(g, unit)) {
                out.insert(name);
            }
        }
    }
    Ok(out.into_iter().collect())
}

/// The administrator's mount units that mount something below `root`.
fn mount_units(host: &dyn Host, root: &Path) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for (name, _) in list_dir(host, UNIT_DIRS[0])? {
        let below = name.ends_with(".mount")
            && read_text(host, &format!("{}/{name}", UNIT_DIRS[0])).is_some_and(|t| {
                t.lines()
                    .filter_map(|l| l.strip_prefix("Where="))
                    .any(|w| Path::new(w.trim()).starts_with(root))
            });
        if below {
            out.push(name);
        }
    }
    out.sort();
    Ok(out)
}

fn free_space(host: &dyn Host) -> Result<Vec<FreeSpace>> {
    let paths: Vec<&str> = SPACE_PATHS
        .into_iter()
        .filter(|p| exists(host, p))
        .collect();
    let mut argv = vec!["df", "-P", "-B1"];
    argv.extend(&paths);
    let Some(o) = run_quiet(host, &argv) else {
        return Ok(Vec::new());
    };
    Ok(String::from_utf8_lossy(&o.stdout)
        .lines()
        .skip(1)
        .zip(paths)
        .filter_map(|(line, path)| {
            Some(FreeSpace {
                path: PathBuf::from(path),
                free_bytes: line.split_whitespace().nth(3)?.parse().ok()?,
                mount: PathBuf::from(line.split_whitespace().nth(5)?),
            })
        })
        .collect())
}

/// The files the filesystems of `/` and `/var` have room for (`df -i`), by mount point. One that sets no limit is left out.
fn files_left(host: &dyn Host) -> BTreeMap<String, u64> {
    let Some(o) = run_quiet(host, &["df", "-P", "-i", "/", "/var"]) else {
        return BTreeMap::new();
    };
    (String::from_utf8_lossy(&o.stdout).lines().skip(1))
        .filter_map(|line| {
            let w: Vec<&str> = line.split_whitespace().collect();
            let free = w.get(3)?.parse().ok()?;
            (*w.get(1)? != "0").then(|| Some((w.get(5)?.to_string(), free)))?
        })
        .collect()
}

/// What nobody can change below `/etc`, among the system's own folders and on the way to what leaves with the old panel.
/// xPanel leaves `/etc/resolv.conf` alone, which many administrators protect.
fn write_protected(host: &dyn Host, leaving: &[PathBuf]) -> Vec<String> {
    let mut single: BTreeSet<&str> = SYSTEM_FOLDERS.into_iter().collect();
    let ways = leaving.iter().flat_map(|p| p.ancestors());
    single.extend(ways.filter_map(Path::to_str));
    single.retain(|p| exists(host, p));
    let mut one = vec!["lsattr", "-d", "--"];
    one.extend(single);
    let shown = [one, vec!["lsattr", "-R", "--", "/etc"]]
        .into_iter()
        .filter_map(|argv| run_quiet(host, &argv))
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .collect::<String>();
    let protected = shown.lines().filter_map(|line| {
        // `----i---------e------- /etc/passwd`; `-R` names each folder in a line of its own.
        let (flags, path) = line.split_once(' ')?;
        let held = !flags.starts_with('/') && flags.contains(['i', 'a']);
        (held && path != "/etc/resolv.conf").then(|| path.to_owned())
    });
    protected.collect::<BTreeSet<_>>().into_iter().collect()
}

/// What listens on the ports xPanel takes, from `ss -ltnp`.
fn ports(host: &dyn Host) -> Result<Vec<PortUse>> {
    let Some(o) = run_quiet(host, &["ss", "-ltnp"]) else {
        return Ok(Vec::new());
    };
    Ok(parse_ports(&String::from_utf8_lossy(&o.stdout)))
}

/// True when every resolver of the server is its own authoritative name server, which the
/// conversion replaces. DirectAdmin's `unbound` gives the old list back when it stops.
fn asks_itself(host: &dyn Host, ports: &[PortUse]) -> bool {
    let listed = |path: &str| -> Vec<IpAddr> {
        read_text(host, path)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.trim().strip_prefix("nameserver")?.trim().parse().ok())
            .collect()
    };
    let mut asked = listed("/etc/resolv.conf");
    if asked.contains(&IpAddr::from([127, 0, 0, 53])) {
        asked = listed("/run/systemd/resolve/resolv.conf");
    }
    let serves = |name: &str| ports.iter().any(|p| p.port == 53 && p.program == name);
    let here = checks::server_addresses(host);
    !asked.is_empty()
        && (serves("named") || serves("pdns_server"))
        && !serves("unbound")
        && asked
            .iter()
            .all(|a| a.is_loopback() || here.contains(&a.to_string()))
}

/// What still listens on the web server's and the API's ports once every unit the cutover stops
/// is down.
pub(crate) fn held_ports(host: &dyn Host) -> Result<Vec<PortUse>> {
    let mut held = ports(host)?;
    held.retain(|u| WEB_PORTS.contains(&u.port));
    Ok(held)
}

pub(crate) fn parse_ports(text: &str) -> Vec<PortUse> {
    let mut out: Vec<PortUse> = Vec::new();
    for line in text.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        let Some(port) = cols
            .get(3)
            .and_then(|local| local.rsplit_once(':'))
            .and_then(|(_, p)| p.parse::<u16>().ok())
            .filter(|p| PORTS.contains(p))
        else {
            continue;
        };
        let users = cols.get(5..).map(|c| c.join(" ")).unwrap_or_default();
        // users:(("nginx",pid=1,fd=6),("nginx",pid=2,fd=6))
        let mut programs: Vec<String> = users
            .split("(\"")
            .skip(1)
            .filter_map(|s| s.split('"').next())
            // ss cuts a name at its first `)` (`cpsrvd (SSL) - ` prints as `cpsrvd (SSL`): the
            // program is the name's first word.
            .filter_map(|s| s.split_whitespace().next())
            .map(str::to_owned)
            .collect();
        programs.sort();
        programs.dedup();
        if programs.is_empty() {
            programs.push("unknown".to_owned());
        }
        for program in programs {
            let use_ = PortUse { port, program };
            if !out.contains(&use_) {
                out.push(use_);
            }
        }
    }
    out.sort_by(|a, b| (a.port, &a.program).cmp(&(b.port, &b.program)));
    out
}

/// Mount points, from the kernel's own list.
pub(crate) fn mounts(host: &dyn Host) -> Vec<PathBuf> {
    read_text(host, "/proc/mounts")
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_whitespace().nth(1))
        .map(|m| PathBuf::from(m.replace("\\040", " ")))
        .collect()
}

/// The mount point a path is on: the longest one it lies at or below.
fn mount_of(mounts: &[PathBuf], path: &Path) -> PathBuf {
    mounts
        .iter()
        .filter(|m| path.starts_with(m))
        .max_by_key(|m| m.as_os_str().len())
        .cloned()
        .unwrap_or_else(|| PathBuf::from("/"))
}

#[derive(Debug, Clone)]
pub(crate) struct PasswdEntry {
    pub uid: u32,
    pub home: PathBuf,
    pub shell: String,
}

pub(crate) fn passwd(host: &dyn Host) -> BTreeMap<String, PasswdEntry> {
    read_text(host, "/etc/passwd")
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split(':').collect();
            (f.len() >= 7).then(|| {
                (
                    f[0].to_owned(),
                    PasswdEntry {
                        uid: f[2].parse().unwrap_or(0),
                        home: PathBuf::from(f[5]),
                        shell: f[6].to_owned(),
                    },
                )
            })
        })
        .collect()
}

/// Shell access as a login shell grants it.
fn shell_of(shell: &str) -> &'static str {
    let name = shell.rsplit('/').next().unwrap_or("");
    match name {
        "" | "nologin" | "false" | "noshell" => "none",
        "jailshell" | "rbash" | "lshell" => "jailed",
        _ => "full",
    }
}

// --- Small tools --------------------------------------------------------------------------------

pub(super) fn notice(code: &str, message: impl Into<String>, subject: Option<&str>) -> Notice {
    Notice {
        code: code.to_owned(),
        message: message.into(),
        subject: subject.map(str::to_owned),
    }
}

/// Runs a program; a program that is not there is an error like any other.
pub(crate) fn run(host: &dyn Host, argv: &[&str]) -> Result<Output> {
    host.run(argv, None)
        .map_err(LifecycleError::io_with(format!(
            "run {}",
            argv.first().copied().unwrap_or("")
        )))
}

/// Runs a program that only reads; None when it is not there or could not start.
pub(crate) fn run_quiet(host: &dyn Host, argv: &[&str]) -> Option<Output> {
    host.run(argv, None).ok()
}

/// Bytes below the paths that exist, as `du` counts them; None when none exists.
fn du(host: &dyn Host, paths: &[&Path]) -> Result<Option<u64>> {
    let present: Vec<String> = paths
        .iter()
        .filter(|p| std::fs::symlink_metadata(host.path(p)).is_ok())
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    if present.is_empty() {
        return Ok(None);
    }
    let mut argv = vec!["du", "-s", "-b", "-c", "--"];
    argv.extend(present.iter().map(String::as_str));
    let Some(o) = run_quiet(host, &argv) else {
        return Ok(None);
    };
    Ok(String::from_utf8_lossy(&o.stdout)
        .lines()
        .last()
        .and_then(|l| l.split_whitespace().next()?.parse().ok()))
}

pub(crate) fn exists(host: &dyn Host, path: &str) -> bool {
    std::fs::symlink_metadata(host.path(Path::new(path))).is_ok()
}

pub(crate) fn read_text(host: &dyn Host, path: &str) -> Option<String> {
    std::fs::read(host.path(Path::new(path)))
        .ok()
        .map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// The names in a folder and whether each is a folder (links not followed); none when the
/// folder is not there.
pub(crate) fn list_dir(host: &dyn Host, dir: &str) -> Result<Vec<(String, bool)>> {
    let path = host.path(Path::new(dir));
    let entries = match std::fs::read_dir(&path) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(LifecycleError::io(format!("read {dir}"), e)),
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry.map_err(LifecycleError::io_with(format!("read {dir}")))?;
        let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
        if let Some(name) = entry.file_name().to_str() {
            out.push((name.to_owned(), is_dir));
        }
    }
    out.sort();
    Ok(out)
}

/// The paths that exist among patterns whose last part may hold `*`.
fn existing<'a>(host: &dyn Host, patterns: impl Iterator<Item = &'a &'a str>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for pattern in patterns {
        let mut found = vec![PathBuf::from("/")];
        for part in pattern.split('/').filter(|p| !p.is_empty()) {
            found = found
                .into_iter()
                .flat_map(|dir| {
                    let names = if part.contains(['*', '[']) {
                        list_dir(host, &dir.to_string_lossy())
                            .unwrap_or_default()
                            .into_iter()
                            .map(|(n, _)| n)
                            .filter(|n| glob_match(part, n))
                            .collect()
                    } else {
                        vec![part.to_owned()]
                    };
                    names.into_iter().map(move |n| dir.join(n))
                })
                .collect();
        }
        for p in found {
            if exists(host, &p.to_string_lossy()) && !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

/// A shell-style match of `*` (any run of characters) and `[a-z0-9]` (one of a set).
pub(crate) fn glob_match(pattern: &str, name: &str) -> bool {
    fn go(p: &[u8], n: &[u8]) -> bool {
        match p.first() {
            None => n.is_empty(),
            Some(b'*') => (0..=n.len()).any(|i| go(&p[1..], &n[i..])),
            Some(b'[') => {
                let Some(end) = p.iter().position(|c| *c == b']') else {
                    return n.first() == Some(&b'[') && go(&p[1..], &n[1..]);
                };
                let Some(c) = n.first() else { return false };
                let set = &p[1..end];
                let mut hit = false;
                let mut i = 0;
                while i < set.len() {
                    if i + 2 < set.len() && set[i + 1] == b'-' {
                        hit |= (set[i]..=set[i + 2]).contains(c);
                        i += 3;
                    } else {
                        hit |= set[i] == *c;
                        i += 1;
                    }
                }
                hit && go(&p[end + 1..], &n[1..])
            }
            Some(c) => n.first() == Some(c) && go(&p[1..], &n[1..]),
        }
    }
    go(pattern.as_bytes(), name.as_bytes())
}

/// `KEY=value` and `KEY='value'` lines, in order.
pub(crate) fn key_values(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|l| {
            let (k, v) = l.trim().split_once('=')?;
            let k = k.trim();
            (!k.is_empty()
                && !k.starts_with('#')
                && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
            .then(|| {
                (
                    k.to_owned(),
                    v.trim().trim_matches('\'').trim_matches('"').to_owned(),
                )
            })
        })
        .collect()
}

/// A login the panels allow: letters, digits, `-`, `_` and `.`, up to 32.
pub(crate) fn valid_user(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// A hosting package name: up to 64 letters, digits, spaces, `_`, `.` and `-`.
pub(crate) fn valid_package(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" _.-".contains(&b))
}

fn valid_address(address: &str) -> bool {
    address.rsplit_once('@').is_some_and(|(local, domain)| {
        !local.is_empty()
            && local.len() <= 64
            && !local
                .chars()
                .any(|c| c.is_control() || c.is_whitespace() || c == '/')
            && xpanel_os::validate::is_domain_name(&domain.to_ascii_lowercase())
    })
}

fn valid_database(name: &str) -> bool {
    (1..=64).contains(&name.chars().count()) && !name.chars().any(char::is_control)
}

fn valid_db_host(host: &str) -> bool {
    (1..=255).contains(&host.len())
        && !host
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '\'')
}

/// An absolute path with no `.` or `..` part and no control character.
pub(crate) fn safe_path(path: &Path) -> bool {
    let text = path.to_string_lossy();
    // `components` drops an inner `.`, so the text is checked too and every path kept is plain.
    path.is_absolute()
        && path
            .components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
        && !text.split('/').any(|part| part == ".")
        && !text.chars().any(char::is_control)
}

pub(crate) fn text(v: &Value) -> Option<String> {
    v.as_str().map(str::to_owned)
}

pub(crate) fn list(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

/// A plan's `quotaMb` in bytes; None for no limit.
fn megabytes(v: &Value) -> Option<u64> {
    v.as_u64().filter(|n| *n > 0).map(|n| n << 20)
}

#[cfg(test)]
pub(crate) mod fixture;

#[cfg(test)]
mod tests;
