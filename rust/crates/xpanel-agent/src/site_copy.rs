//! One copy engine for sites: from one site of an account to another of the same account, with its
//! files, its settings and its MariaDB databases, of any size. Cloning a site, making or refreshing
//! a staging copy and pushing that copy to its live site are all this one copy.
//!
//! Everything that reads or writes in the home runs as the account. Databases pass from one to the
//! other as a stream, with the site's address changed on the way (`xpanel-account-files`), and are
//! loaded by a sign-in that reaches the new database only. What a copy replaces is kept first, and
//! put back when the copy fails.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use xpanel_core::{AccountStatus, AuditOutcome, DomainKind, ErrorCode, Limit, Result, XpanelError};
use xpanel_db::NewAuditEntry;

use crate::account_files::DEFAULT_FILE_HELPER_BINARY as HELPER;
use crate::account_software::{AccountRun, account_command};
use crate::error::xpanel_err_detail;
use crate::executor::{DEFAULT_MAX_OUTPUT_BYTES, LinuxHostExecutor};
use crate::job_progress;
use crate::peer_auth::AgentCallerIdentity;
use crate::ports::{AccountRecord, DatabaseRecord, DomainRecord};
use crate::recovery::{self, RecoveryCopy, SiteFiles};
use crate::routes::AgentAppState;
use crate::website_backups::{
    STORE_MARGIN_BYTES, TAR, bytes_of, free_bytes, hold, inner_sites, own_databases, remaining,
};
use xpanel_state::site_applications::DATA_ROOT;

pub const FEATURE: &str = "site-staging";
const TIMEOUT: Duration = Duration::from_secs(12 * 3600);
const HELPER_SECS: u32 = 1800;
const MAX_DATABASES: usize = 20;
/// The panel writes these into a new document root, so they do not make it occupied.
pub(crate) const HOUSEKEEPING: [&str; 3] = [".well-known", "cgi-bin", ".user.ini"];
/// Written again by the site from its settings and its database, whose old names they hold.
const CACHES: [&str; 5] = [
    "wp-content/cache",
    "var/cache",
    "storage/cache",
    "storage/framework/cache",
    "bootstrap/cache",
];

fn unchanged(code: ErrorCode, message: impl Into<String>, reason: &str) -> XpanelError {
    xpanel_err_detail(
        code,
        message,
        &[("stateChanged", json!(false)), ("reason", json!(reason))],
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pair {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Request {
    pub source_id: String,
    pub target_id: String,
    /// The databases the source's settings name, and what the target's name in their place.
    pub databases: Vec<Pair>,
    /// Whether what the databases hold is copied too.
    pub with_databases: bool,
    /// Whether the target holds a site already, which this copy replaces.
    pub replace: bool,
    /// Whether files of the target that the source does not have are removed.
    pub clean: bool,
    /// Whether the target is a staging copy, which search engines are asked to pass by.
    pub staging: bool,
}

/// One site of the copy.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Site {
    id: String,
    name: String,
    /// The document root, relative to the home.
    folder: String,
    /// Every name the site answers on.
    hosts: Vec<String>,
    https: bool,
    /// Folders of other sites inside this one.
    spared: Vec<String>,
}

/// Use nginx's ownership of aliases and www names, including separately configured sites.
pub(crate) fn names(
    acc: &AccountRecord,
    domains: &[DomainRecord],
    id: &str,
) -> Result<Vec<String>> {
    let domains: Vec<_> = domains.iter().map(crate::compiler::to_os_domain).collect();
    let groups = xpanel_os::web::group_sites(&acc.account, &domains)?;
    groups
        .into_iter()
        .find(|group| {
            group.main.id == id
                && group.main.kind != DomainKind::Alias
                && group.main.redirect.is_none()
                && !xpanel_os::web::is_site_suspended(&acc.account, &group.main, None)
        })
        .map(|group| group.names)
        .ok_or_else(|| {
            unchanged(
                ErrorCode::NotFound,
                "the domain is not an active site of this account",
                "site_not_found",
            )
        })
}

fn site(acc: &AccountRecord, domains: &[DomainRecord], id: &str) -> Result<Site> {
    let missing = || {
        unchanged(
            ErrorCode::NotFound,
            "the domain is not an active site of this account",
            "site_not_found",
        )
    };
    let domain = domains
        .iter()
        .find(|d| d.id == id && d.account_id == acc.account.id)
        .ok_or_else(missing)?;
    let folder = domain
        .doc_root
        .strip_prefix(&format!("{}/", acc.account.home))
        .map(|f| f.trim_end_matches('/').to_owned())
        .filter(|f| !f.is_empty() && !f.split('/').any(|part| matches!(part, "" | "." | "..")))
        .ok_or_else(missing)?;
    let hosts = names(acc, domains, id)?;
    let folders = [folder];
    let spared = inner_sites(acc, id, &folders, domains);
    let [folder] = folders;
    Ok(Site {
        id: domain.id.clone(),
        name: domain.name.clone(),
        folder,
        hosts,
        https: domain.certificate_id.is_some(),
        spared,
    })
}

impl Site {
    fn files<'a>(&'a self, acc: &'a AccountRecord) -> SiteFiles<'a> {
        SiteFiles {
            home: &acc.account.home,
            user: Some(&acc.account.username),
            uid: acc.account.uid,
            folders: std::slice::from_ref(&self.folder),
            spared: &self.spared,
        }
    }

    async fn bytes(&self, executor: &LinuxHostExecutor, acc: &AccountRecord) -> Option<u64> {
        let (home, user) = (&acc.account.home, Some(acc.account.username.as_str()));
        let all = bytes_of(executor, home, user, std::slice::from_ref(&self.folder)).await?;
        Some(all.saturating_sub(bytes_of(executor, home, user, &self.spared).await?))
    }
}

/// GNU tar ends with 1 when a file of a live site changed while it was read, and so does
/// `systemd-run` for a program that was killed: only the first is no failure.
const CHANGED_WHILE_READ: &str = r#""$@"; code=$?; [ "$code" = 1 ] || exit "$code""#;

/// `command` as the account, in its slice and with nothing but its files, for one end of a stream.
fn stream_argv(acc: &AccountRecord, writes: bool, command: &[String]) -> Result<Vec<String>> {
    let run = AccountRun {
        unit: None,
        cwd: None,
        env: Vec::new(),
        max_secs: TIMEOUT.as_secs() as u32,
        properties: &[
            "BindsTo=xpanel-agent.service",
            "PrivateNetwork=yes",
            "CapabilityBoundingSet=",
            // A reader whose writer stopped ends quietly, so that the writer's error is the one told.
            "IgnoreSIGPIPE=no",
        ],
        writable_home: writes,
    };
    // systemd puts variables in place of names after a `$`.
    let command: Vec<String> = command.iter().map(|a| a.replace('$', "$$")).collect();
    account_command(acc, &run, &command)
}

/// `tar` reading the source's files, as the account, without other sites and without caches.
fn read_argv(home: &str, folder: &str, spared: &[String]) -> Vec<String> {
    let mut argv = vec![
        "/bin/sh".to_owned(),
        "-c".to_owned(),
        CHANGED_WHILE_READ.to_owned(),
        "sh".to_owned(),
        TAR.to_owned(),
        "--create".to_owned(),
        "--file=-".to_owned(),
        format!("--directory={home}/{folder}"),
        "--anchored".to_owned(),
        "--no-wildcards".to_owned(),
    ];
    let inside = |s: &String| s.strip_prefix(&format!("{folder}/")).map(str::to_owned);
    argv.extend(
        spared
            .iter()
            .filter_map(inside)
            .map(|s| format!("--exclude=./{s}")),
    );
    argv.push("--wildcards".to_owned());
    for cache in CACHES {
        argv.push(format!("--exclude=./{cache}/?*"));
        argv.push(format!("--exclude=./*/{cache}/?*"));
    }
    argv.push(".".to_owned());
    argv
}

/// `tar` writing them into the target, whose own folder keeps its mode and group.
fn write_argv(home: &str, folder: &str) -> Vec<String> {
    [
        TAR,
        "--extract",
        "--file=-",
        &format!("--directory={home}/{folder}"),
        "--no-same-owner",
        "--preserve-permissions",
        "--no-overwrite-dir",
    ]
    .map(str::to_owned)
    .to_vec()
}

/// Runs a part of the helper as the account and reads its answer.
async fn helper(
    executor: &LinuxHostExecutor,
    acc: &AccountRecord,
    part: &str,
    writes: bool,
    request: &Value,
) -> Result<Value> {
    let run = AccountRun {
        unit: None,
        cwd: None,
        env: Vec::new(),
        max_secs: HELPER_SECS,
        properties: &["PrivateNetwork=yes", "CapabilityBoundingSet="],
        writable_home: writes,
    };
    let argv = account_command(acc, &run, &[HELPER.to_owned(), part.to_owned()])?;
    let input = request.to_string();
    let done = executor
        .run_command_input(&argv, None, Some(input.as_bytes()))
        .await?;
    let answer = done.ok.then(|| serde_json::from_str(&done.stdout).ok());
    answer.flatten().ok_or_else(|| {
        let said = done.stderr.trim().lines().last().unwrap_or("no answer");
        unchanged(
            ErrorCode::PreconditionFailed,
            format!("the settings of the site could not be read or written: {said}"),
            "site_settings_failed",
        )
    })
}

/// What the settings of a site name: its databases, by engine, and its folders outside its root.
struct Named {
    databases: Vec<(String, String)>,
    data_folders: Vec<String>,
}

async fn named(
    executor: &LinuxHostExecutor,
    state_root: &Path,
    acc: &AccountRecord,
    owned: &[DatabaseRecord],
    site: &Site,
) -> Result<Named> {
    let own = own_databases(owned, acc);
    let home = &acc.account.home;
    let request = json!({
        "home": home,
        "folder": format!("{home}/{}", site.folder),
        "spared": site.spared.iter().map(|s| format!("{home}/{s}")).collect::<Vec<_>>(),
        "databases": own.iter().map(|(name, _)| name).collect::<Vec<_>>(),
    });
    let found = helper(executor, acc, "site-look", false, &request).await?;
    let texts = |key: &str| -> Vec<String> {
        serde_json::from_value(found[key].clone()).unwrap_or_default()
    };
    let used = texts("databases");
    let mut folders = texts("dataFolders");
    let of_applications = crate::site_applications::data_folders(state_root, acc, &site.id);
    folders.extend(of_applications.iter().map(|f| format!("{home}/{f}")));
    Ok(Named {
        databases: own.into_iter().filter(|(n, _)| used.contains(n)).collect(),
        data_folders: outermost(folders),
    })
}

/// The folders without those that lie inside another one.
fn outermost(mut folders: Vec<String>) -> Vec<String> {
    folders.sort();
    let mut kept: Vec<String> = Vec::new();
    for folder in folders {
        if !kept.iter().any(|k| Path::new(&folder).starts_with(k)) {
            kept.push(folder);
        }
    }
    kept
}

/// `GET /accounts/{u}/site-copies/{domain}`: what a copy of the site takes with it.
pub async fn look(
    state: &AgentAppState,
    acc: &AccountRecord,
    disk: Limit,
    id: &str,
) -> Result<Value> {
    let executor = LinuxHostExecutor::with_limits(280_000, DEFAULT_MAX_OUTPUT_BYTES);
    let site = site(acc, &state.store.list_domains(Some(&acc.account.id))?, id)?;
    let owned = state.store.list_databases(&acc.account.id)?;
    let named = named(&executor, state.store.root_dir(), acc, &owned, &site).await?;
    let mut bytes = site.bytes(&executor, acc).await;
    let mut databases = Vec::new();
    for (name, engine) in &named.databases {
        let size = recovery::database_bytes(&executor, name, engine).await;
        bytes = bytes.zip(size).map(|(all, one)| all + one);
        databases.push(json!({ "name": name, "engine": engine, "bytes": size }));
    }
    Ok(json!({
        "domainId": id,
        "name": site.name,
        "bytes": bytes,
        "remainingBytes": remaining(&executor, acc, disk).await,
        "databases": databases,
        "dataFolders": named.data_folders,
    }))
}

/// The place of a folder outside the document root in the copy `target`. That of an application
/// does not lie in the application's own folder, which goes when the application is removed.
fn data_folder_of(home: &str, folder: &str, target: &str) -> String {
    let own = format!("{home}/{DATA_ROOT}/");
    match folder.strip_prefix(&own) {
        Some(rest) => format!("{own}{target}/{rest}"),
        None => format!("{folder}-{target}"),
    }
}

/// Where each folder in `found`, those of `source`, goes in `target`. A copy that is pushed gives
/// its folders back to those of its live site (`live`) they came from.
fn data_pairs(
    home: &str,
    found: Vec<String>,
    (source, target): (&str, &str),
    live: Option<&[String]>,
) -> Vec<Pair> {
    let live = live.unwrap_or_default();
    found
        .into_iter()
        // One the copy shares with its live site is there already.
        .filter(|folder| !live.contains(folder))
        .map(|from| {
            let back = live
                .iter()
                .find(|l| data_folder_of(home, l, source) == from);
            let to = back.map_or_else(|| data_folder_of(home, &from, target), Clone::clone);
            Pair { from, to }
        })
        .collect()
}

/// Refuses a target that is not empty, unless the copy is to replace what is there.
async fn check_empty(
    executor: &LinuxHostExecutor,
    acc: &AccountRecord,
    target: &Site,
) -> Result<()> {
    let folders = [target.folder.clone()];
    let mut spared = target.spared.clone();
    spared.extend(HOUSEKEEPING.map(|name| format!("{}/{name}", target.folder)));
    let files = SiteFiles {
        home: &acc.account.home,
        user: Some(&acc.account.username),
        uid: acc.account.uid,
        folders: &folders,
        spared: &spared,
    };
    if files.hold_nothing(executor).await? {
        return Ok(());
    }
    Err(unchanged(
        ErrorCode::Conflict,
        "the folder of the copy is not empty; choose a site without files",
        "copy_target_not_empty",
    ))
}

struct Plan {
    acc: AccountRecord,
    source: Site,
    target: Site,
    owned: Vec<DatabaseRecord>,
    hosts: Vec<Pair>,
    /// Pairs of absolute folders: the document roots, then data outside them.
    folders: Vec<Pair>,
    /// The target's folders that this copy writes over, relative to the home.
    replaced: Vec<String>,
    /// Absolute folders this copy makes.
    made: Vec<String>,
    request: Request,
}

/// A staging copy must have a one-to-one mapping in both directions. An independent
/// clone has no return path and can fold every alias into its new primary name.
fn host_pairs(source: &Site, target: &Site, staging: bool, replace: bool) -> Result<Vec<Pair>> {
    let push = replace && !staging;
    let (live, copy) = if push {
        (target, source)
    } else {
        (source, target)
    };
    let prefix = copy.name.strip_suffix(&format!(".{}", live.name));
    let mut remaining: std::collections::BTreeSet<_> =
        copy.hosts.iter().map(String::as_str).collect();
    let mismatch = || {
        unchanged(
            ErrorCode::PreconditionFailed,
            "give each live alias a matching staging alias with the same prefix as the staging site",
            "copy_alias_mismatch",
        )
    };
    let mut pairs = Vec::new();
    for host in &live.hosts {
        let (www, name) = match host.strip_prefix("www.") {
            Some(name) if host != &live.name => ("www.", name),
            _ => ("", host.as_str()),
        };
        let mapped = if !staging && !replace {
            let www = format!("www.{}", copy.name);
            if host.starts_with("www.") && remaining.contains(www.as_str()) {
                www
            } else {
                copy.name.clone()
            }
        } else {
            let paired = if name == live.name {
                format!("{www}{}", copy.name)
            } else {
                format!("{www}{}.{name}", prefix.ok_or_else(mismatch)?)
            };
            if !remaining.remove(paired.as_str()) {
                return Err(mismatch());
            }
            paired
        };
        pairs.push(if push {
            Pair {
                from: mapped,
                to: host.clone(),
            }
        } else {
            Pair {
                from: host.clone(),
                to: mapped,
            }
        });
    }
    if (staging || replace) && !remaining.is_empty() {
        return Err(mismatch());
    }
    Ok(pairs)
}

impl Plan {
    /// What `xpanel-account-files` calls a move.
    fn change(&self) -> Value {
        let folders = self.folders.iter();
        json!({
            "hosts": self.hosts.iter().map(|pair| json!({"from": pair.from, "to": pair.to})).collect::<Vec<_>>(),
            // A new site has no certificate yet, and gets one as its live site did.
            "toHttps": self.source.https || self.target.https,
            "folders": folders
                .map(|f| json!({ "from": f.from, "to": f.to }))
                .collect::<Vec<_>>(),
        })
    }

    fn data_folders(&self) -> &[Pair] {
        &self.folders[1..]
    }

    /// Everything of the target that this copy writes over.
    fn target_files(&self) -> SiteFiles<'_> {
        SiteFiles {
            folders: &self.replaced,
            ..self.target.files(&self.acc)
        }
    }
}

/// Checks everything that can be known before the first change.
async fn check(
    state: &AgentAppState,
    executor: &LinuxHostExecutor,
    acc: AccountRecord,
    disk: Limit,
    request: Request,
) -> Result<Plan> {
    let refuse = |message: &str, reason| Err(unchanged(ErrorCode::Validation, message, reason));
    if request.source_id == request.target_id {
        return refuse("choose another site for the copy", "copy_onto_itself");
    }
    if request.databases.len() > MAX_DATABASES {
        return refuse("the site uses too many databases", "copy_databases");
    }
    let domains = state.store.list_domains(Some(&acc.account.id))?;
    let source = site(&acc, &domains, &request.source_id)?;
    let target = site(&acc, &domains, &request.target_id)?;
    if source.folder == target.folder {
        return refuse("both sites are served from one folder", "copy_one_folder");
    }
    let hosts = host_pairs(&source, &target, request.staging, request.replace)?;
    let owned = state.store.list_databases(&acc.account.id)?;
    let own = own_databases(&owned, &acc);
    let mariadb = |name: &String| own.iter().any(|(n, e)| n == name && e == "mariadb");
    let distinct = request.databases.iter().all(|p| p.from != p.to);
    if !distinct || !(request.databases.iter()).all(|p| mariadb(&p.from) && mariadb(&p.to)) {
        return refuse("choose databases of this account", "foreign_database");
    }
    let state_root = state.store.root_dir();
    let named = named(executor, state_root, &acc, &owned, &source).await?;
    // A copy that still named a database of its live site would write into it.
    for (name, _) in &named.databases {
        if !request.databases.iter().any(|p| p.from == *name) {
            return Err(xpanel_err_detail(
                ErrorCode::PreconditionFailed,
                format!("the site uses the database {name}, which this copy leaves out"),
                &[
                    ("stateChanged", json!(false)),
                    ("reason", json!("copy_database_left_out")),
                    ("database", json!(name)),
                ],
            ));
        }
    }
    if !request.replace {
        check_empty(executor, &acc, &target).await?;
    }
    let home = &acc.account.home;
    let below = |folder: &str| folder.trim_start_matches(&format!("{home}/")).to_owned();
    let mut found = named.data_folders;
    let live = if request.replace && !request.staging {
        let live = self::named(executor, state_root, &acc, &owned, &target).await?;
        // The settings of the copy may name a folder in a way that is not read, but its place is known.
        let copies = (live.data_folders.iter()).map(|l| data_folder_of(home, l, &source.name));
        found.extend(copies.filter(|f| Path::new(f).is_dir()));
        found = outermost(found);
        Some(live.data_folders)
    } else {
        None
    };
    let names = (source.name.as_str(), target.name.as_str());
    let mut folders = vec![Pair {
        from: format!("{home}/{}", source.folder),
        to: format!("{home}/{}", target.folder),
    }];
    let mut data_bytes = Some(0);
    let (mut replaced, mut made) = (vec![target.folder.clone()], Vec::new());
    for pair in data_pairs(home, found, names, live.as_deref()) {
        let user = Some(acc.account.username.as_str());
        let size = bytes_of(executor, home, user, &[below(&pair.from)]).await;
        data_bytes = data_bytes.zip(size).map(|(all, one)| all + one);
        if Path::new(&pair.to).symlink_metadata().is_err() {
            made.push(pair.to.clone());
        } else if request.replace {
            replaced.push(below(&pair.to));
        } else {
            return Err(unchanged(
                ErrorCode::Conflict,
                format!(
                    "the folder {} for the data of the copy exists already; move or delete it first",
                    below(&pair.to)
                ),
                "copy_data_folder_exists",
            ));
        }
        folders.push(pair);
    }
    let writes = SiteFiles {
        folders: &replaced,
        ..target.files(&acc)
    };
    writes.check_can_empty(executor).await?;
    let mut need = source.bytes(executor, &acc).await.zip(data_bytes);
    let mut databases = 0;
    if request.with_databases {
        for pair in &request.databases {
            let size = recovery::database_bytes(executor, &pair.from, "mariadb").await;
            need = need.filter(|_| size.is_some());
            databases += size.unwrap_or(0);
        }
    }
    let Some(files) = need.map(|(site, data)| site + data) else {
        return Err(unchanged(
            ErrorCode::PreconditionFailed,
            "the size of the site could not be measured, so nothing was copied",
            "size_unmeasured",
        ));
    };
    let short = |message: &str, reason| {
        Err(xpanel_err_detail(
            ErrorCode::LimitExceeded,
            message,
            &[
                ("stateChanged", json!(false)),
                ("reason", json!(reason)),
                ("neededBytes", json!(files + databases)),
            ],
        ))
    };
    let gives_back = if request.clean {
        target.bytes(executor, &acc).await.unwrap_or(0)
    } else {
        0
    };
    let left = remaining(executor, &acc, disk).await;
    if left.is_some_and(|left| {
        i64::try_from(files.saturating_sub(gives_back)).unwrap_or(i64::MAX) > left
    }) {
        return short(
            "the copy would exceed the account plan disk quota",
            "quota_exceeded",
        );
    }
    if free_bytes(Path::new(home))
        .is_none_or(|free| free < (files + databases).saturating_add(STORE_MARGIN_BYTES))
    {
        return short(
            "the server does not have enough free disk space for the copy",
            "disk_space_short",
        );
    }
    Ok(Plan {
        acc,
        source,
        target,
        owned,
        hosts,
        folders,
        replaced,
        made,
        request,
    })
}

/// Copies one folder's files into another, as the account.
async fn copy_files(
    executor: &LinuxHostExecutor,
    acc: &AccountRecord,
    (from, spared): (&str, &[String]),
    to: &str,
    total: Option<u64>,
) -> Result<()> {
    let home = &acc.account.home;
    let read = stream_argv(acc, false, &read_argv(home, from, spared))?;
    let write = stream_argv(acc, true, &write_argv(home, to))?;
    let into = format!("--directory={home}/{to}");
    job_progress::watch_bytes(
        || job_progress::written_by(&["--extract", &into]),
        total,
        executor.run_pipeline(&read, None, &write, None, TIMEOUT),
    )
    .await
}

/// Everything that changes the target. An error leaves it to the caller to put things back.
async fn fill(executor: &LinuxHostExecutor, plan: &Plan) -> Result<Value> {
    let (acc, request) = (&plan.acc, &plan.request);
    let home = format!("{}/", acc.account.home);
    let user = Some(acc.account.username.as_str());
    job_progress::phase("site-files");
    if request.clean {
        plan.target.files(acc).empty(executor).await?;
    }
    let bytes = plan.source.bytes(executor, acc).await;
    copy_files(
        executor,
        acc,
        (&plan.source.folder, &plan.source.spared),
        &plan.target.folder,
        bytes,
    )
    .await?;
    for folder in plan.data_folders() {
        let relative = |path: &str| path.strip_prefix(&home).unwrap_or(path).to_owned();
        let make = ["/usr/bin/mkdir", "-p", "-m", "0700", "--", &folder.to].map(str::to_owned);
        executor.run_command_as(&make, user).await?;
        let (from, to) = (relative(&folder.from), relative(&folder.to));
        copy_files(executor, acc, (&from, &[]), &to, None).await?;
    }

    job_progress::phase("site-settings");
    let pairs = request.databases.iter();
    let settled = helper(
        executor,
        acc,
        "site-settle",
        true,
        &json!({
            "move": plan.change(),
            "spared": plan.target.spared.iter().map(|s| format!("{home}{s}")).collect::<Vec<_>>(),
            "databases": pairs
                .map(|p| json!({ "from": p.from, "to": p.to }))
                .collect::<Vec<_>>(),
        }),
    )
    .await?;
    if let Some(name) = settled["unnamed"][0].as_str() {
        return Err(unchanged(
            ErrorCode::PreconditionFailed,
            format!("no settings file of the copy names its database {name}"),
            "copy_settings_unnamed",
        ));
    }

    let mut cut = Vec::new();
    if request.with_databases {
        job_progress::phase("database-copy");
        let change = plan.change().to_string();
        let readdress = [HELPER, "readdress-sql", &change].map(str::to_owned);
        let through = stream_argv(acc, false, &readdress)?;
        let total = request.databases.len() as u64;
        for (done, pair) in request.databases.iter().enumerate() {
            job_progress::units(done as u64, Some(total), "databases");
            job_progress::item(Some(&pair.from));
            let size = recovery::database_bytes(executor, &pair.from, "mariadb").await;
            let copied = job_progress::watch_bytes(
                || job_progress::written_by(&["readdress-sql", &change]),
                size,
                crate::mariadb_ops::copy_database(
                    executor,
                    acc,
                    &plan.owned,
                    (&pair.from, &pair.to),
                    &through,
                ),
            )
            .await?;
            cut.extend(copied);
        }
        job_progress::item(None);
    }
    Ok(json!({
        "settings": settled["settings"],
        "sharedLinks": settled["shared"],
        "dataFolders": plan.data_folders().iter().map(|f| &f.to).collect::<Vec<_>>(),
        "cutValues": cut,
    }))
}

/// Puts the target back as it was: from its copy, or empty as it was found.
async fn put_back(
    executor: &LinuxHostExecutor,
    plan: &Plan,
    kept: Option<(std::path::PathBuf, RecoveryCopy)>,
) -> Result<()> {
    let acc = &plan.acc;
    let user = Some(acc.account.username.as_str());
    for folder in &plan.made {
        let argv = ["/usr/bin/rm", "-rf", "--one-file-system", "--", folder].map(str::to_owned);
        executor.run_command_as(&argv, user).await?;
    }
    if let Some((dir, copy)) = kept {
        recovery::recover(executor, acc, user, &plan.owned, &dir, copy).await?;
        return Ok(());
    }
    plan.target.files(acc).empty(executor).await?;
    // A copy that left the databases alone has nothing in them to take back.
    let written = plan.request.with_databases;
    for pair in plan.request.databases.iter().filter(|_| written) {
        crate::mariadb_ops::empty(executor, acc, &plan.owned, &pair.to).await?;
    }
    Ok(())
}

async fn run(
    state: &AgentAppState,
    executor: &LinuxHostExecutor,
    acc: AccountRecord,
    disk: Limit,
    request: Request,
) -> Result<Value> {
    job_progress::phase("verifying");
    let plan = check(state, executor, acc, disk, request).await?;
    let kept =
        if plan.request.replace {
            job_progress::phase("recovery");
            let (home, user) = (&plan.acc.account.home, &plan.acc.account.username);
            let site = plan.target.bytes(executor, &plan.acc).await;
            // Nothing beside the document root means nothing to measure.
            let data = match &plan.replaced[1..] {
                [] => Some(0),
                data => bytes_of(executor, home, Some(user), data).await,
            };
            let bytes = site.zip(data).map(|(site, data)| site + data).ok_or_else(|| {
                unchanged(
                    ErrorCode::PreconditionFailed,
                    "the size of the site to replace could not be measured, so nothing was copied",
                    "size_unmeasured",
                )
            })?;
            let databases: Vec<(String, String)> = plan
                .request
                .databases
                .iter()
                .filter(|_| plan.request.with_databases)
                .map(|p| (p.to.clone(), "mariadb".to_owned()))
                .collect();
            let files = Some((plan.target_files(), bytes));
            Some(recovery::make(executor, &state.backup_root, &plan.acc, files, &databases).await?)
        } else {
            None
        };
    // The staging copy asks search engines to pass by; its database must not make the live site
    // ask the same. A copy that cannot tell does not start.
    let (id, staging) = (&plan.request.target_id, plan.request.staging);
    let shown = if plan.request.replace && plan.request.with_databases && !staging {
        match crate::wordpress::shown_to_search(state, &plan.acc, id).await {
            Ok(shown) => shown,
            Err(e) => {
                if let Some((dir, _)) = &kept {
                    recovery::discard(dir);
                }
                return Err(e);
            }
        }
    } else {
        BTreeMap::new()
    };
    match fill(executor, &plan).await {
        Ok(mut done) => {
            if let Some((dir, _)) = &kept {
                recovery::discard(dir);
            }
            if plan.request.with_databases {
                let settled =
                    crate::wordpress::after_copy(state, &plan.acc, id, staging, &shown).await;
                done["wordpressSettled"] = json!(settled.is_ok());
            }
            Ok(done)
        }
        Err(failed) => {
            let recovery = kept.as_ref().map(|(_, copy)| copy.id.clone());
            let back = put_back(executor, &plan, kept).await;
            if back.is_ok() && plan.request.replace && plan.request.with_databases {
                // What the object cache took from the database that did not stay goes as well.
                let none = BTreeMap::new();
                let _ = crate::wordpress::after_copy(state, &plan.acc, id, false, &none).await;
            }
            let mut e = match back {
                Ok(()) => unchanged(
                    failed.code,
                    format!(
                        "the site was not copied: {}; {} is as it was before",
                        failed.message, plan.target.name
                    ),
                    "copy_put_back",
                ),
                Err(worse) => xpanel_err_detail(
                    failed.code,
                    format!(
                        "the site was not copied: {}; {} could not be put back whole: {}",
                        failed.message, plan.target.name, worse.message
                    ),
                    &[
                        ("stateChanged", json!(true)),
                        ("reason", json!("copy_not_put_back")),
                        ("recoveryId", json!(recovery)),
                    ],
                ),
            };
            if let Some(reason) = failed.detail.get("reason") {
                e.detail.insert("cause".to_owned(), reason.clone());
            }
            Err(e)
        }
    }
}

/// `POST /accounts/{u}/site-copies`: starts the copy and answers its job.
pub async fn start(
    state: Arc<AgentAppState>,
    acc: AccountRecord,
    caller: AgentCallerIdentity,
    disk: Limit,
    body: &Value,
) -> Result<Value> {
    let request: Request = serde_json::from_value(body.clone()).map_err(|_| {
        unchanged(
            ErrorCode::Validation,
            "the request of the copy is not valid",
            "copy_request",
        )
    })?;
    if acc.account.status != AccountStatus::Active {
        return Err(unchanged(
            ErrorCode::Forbidden,
            "the account is not active",
            "account_inactive",
        ));
    }
    if !Path::new(TAR).is_file() || !Path::new(HELPER).is_file() {
        return Err(unchanged(
            ErrorCode::PreconditionFailed,
            "a program that copies sites is not installed on this server",
            "copy_unavailable",
        ));
    }
    let domains = state.store.list_domains(Some(&acc.account.id))?;
    let (source, target) = (
        site(&acc, &domains, &request.source_id)?.name,
        site(&acc, &domains, &request.target_id)?.name,
    );
    // One at a time with the account's backups and restores, which read and write the same folders.
    let slot = hold(&acc.account.username)?;
    let spec = job_progress::JobSpec {
        kind: if request.replace {
            "restore.site-copy"
        } else {
            "application.site-copy"
        },
        account_id: Some(acc.account.id.clone()),
        actor: caller.actor.clone(),
        summary: format!("Copy the site {source} to {target}"),
        steps: if request.replace {
            &[
                "verifying",
                "recovery",
                "site-files",
                "site-settings",
                "database-copy",
            ]
        } else {
            &["verifying", "site-files", "site-settings", "database-copy"]
        },
        cancellable: false,
    };
    let tracked = state.backups.tracked();
    let work = async move {
        let _slot = slot;
        let executor =
            LinuxHostExecutor::with_limits(TIMEOUT.as_millis() as u64, DEFAULT_MAX_OUTPUT_BYTES);
        let user = acc.account.username.clone();
        let account_id = acc.account.id.clone();
        let mut detail = BTreeMap::from([
            ("source".to_owned(), json!(source)),
            ("target".to_owned(), json!(target)),
            ("withDatabases".to_owned(), json!(request.with_databases)),
        ]);
        let result = run(&state, &executor, acc, disk, request).await;
        crate::page_cache::drop_all(&state.store, &account_id).await;
        if let Err(e) = &result {
            detail.insert("code".to_owned(), json!(e.code));
            detail.insert("reason".to_owned(), json!(e.detail.get("reason")));
        }
        let _ = state
            .db
            .append_audit(NewAuditEntry {
                actor: caller.actor.clone(),
                action: "account.site-copy".to_owned(),
                target: format!("account:{user}"),
                detail,
                outcome: if result.is_ok() {
                    AuditOutcome::Ok
                } else {
                    AuditOutcome::Failed
                },
                principal_id: Some(caller.principal_id.clone()),
                ip: None,
            })
            .await;
        result
    };
    let job = tracked.start(spec, work).await?;
    Ok(json!({ "job": job }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::staging::tests::{account, domain};

    #[test]
    fn a_site_is_an_active_domain_with_a_folder_of_its_own() {
        let acc = account();
        let mut shop = domain("d1", "shop.example", "primary", "/home/alice/public_html");
        let inner = domain(
            "d2",
            "new.shop.example",
            "subdomain",
            "/home/alice/public_html/new",
        );
        let mut alias = domain("d3", "shop.test", "alias", "/home/alice/public_html");
        alias.parent_id = Some("d1".to_owned());
        let all = [shop.clone(), inner, alias.clone()];
        let found = site(&acc, &all, "d1").unwrap();
        assert_eq!(found.folder, "public_html");
        assert_eq!(found.spared, ["public_html/new"]);
        assert_eq!(
            found.hosts,
            [
                "shop.example",
                "www.shop.example",
                "shop.test",
                "www.shop.test"
            ]
        );
        assert!(site(&acc, &all, "d3").is_err(), "an alias has no files");
        assert!(site(&acc, &all, "d9").is_err());
        for folder in ["/home/alice", "/home/bob/public_html", "/home/alice/../bob"] {
            shop.doc_root = folder.to_owned();
            assert!(site(&acc, &[shop.clone()], "d1").is_err(), "{folder}");
        }
        shop.doc_root = "/home/alice/public_html".to_owned();
        shop.suspended = true;
        assert!(site(&acc, &[shop], "d1").is_err());
    }

    #[test]
    fn staging_aliases_round_trip_by_name_and_never_by_position() {
        let acc = account();
        let live = domain("live", "shop.example", "primary", "/home/alice/public_html");
        let copy = domain(
            "copy",
            "stage.shop.example",
            "subdomain",
            "/home/alice/stage",
        );
        let alias = |name: &str, parent: &DomainRecord| {
            let mut d = domain(name, name, "alias", &parent.doc_root);
            d.parent_id = Some(parent.id.clone());
            d
        };
        let mut all = vec![
            live.clone(),
            copy.clone(),
            alias("one.test", &live),
            alias("two.test", &live),
            alias("stage.two.test", &copy),
            alias("stage.one.test", &copy),
        ];
        let live = site(&acc, &all, "live").unwrap();
        let copy = site(&acc, &all, "copy").unwrap();
        let new = host_pairs(&live, &copy, true, false).unwrap();
        assert_eq!(new.len(), 6);
        assert_eq!(new, host_pairs(&live, &copy, true, true).unwrap());
        let push = host_pairs(&copy, &live, false, true).unwrap();
        for pair in &new {
            assert!(push.iter().any(|p| p.from == pair.to && p.to == pair.from));
        }
        assert!(
            push.iter()
                .any(|p| p.from == "www.stage.two.test" && p.to == "www.two.test")
        );
        all[4].suspended = true;
        all[5].expires_at = Some("2020-01-01T00:00:00.000Z".into());
        let limited = site(&acc, &all, "copy").unwrap();
        assert_eq!(
            limited.hosts,
            ["stage.shop.example", "www.stage.shop.example"]
        );
        assert!(host_pairs(&live, &limited, true, false).is_err());
        assert!(host_pairs(&limited, &live, false, true).is_err());
        assert_eq!(host_pairs(&live, &limited, false, false).unwrap().len(), 6);
    }

    /// The two tars, run for real: other sites and caches stay behind, everything else arrives.
    #[test]
    fn files_pass_without_other_sites_and_caches() {
        use std::os::unix::fs::PermissionsExt;
        use std::process::{Command, Stdio};
        let home = std::env::temp_dir().join(format!("site-copy-{}", uuid::Uuid::new_v4()));
        let write = |path: &str| {
            let path = home.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "x").unwrap();
        };
        for path in [
            "live/index.php",
            "live/.htaccess",
            "live/other/index.php",
            "live/another/index.php",
            "live/wp-content/cache/page.html",
            "live/blog/wp-content/cache/page.html",
            "live/wp-content/cached.php",
        ] {
            write(path);
        }
        std::fs::create_dir_all(home.join("copy")).unwrap();
        std::fs::set_permissions(home.join("copy"), std::fs::Permissions::from_mode(0o750))
            .unwrap();
        let text = home.to_string_lossy().into_owned();
        let read = read_argv(&text, "live", &["live/other".to_owned()]);
        let write = write_argv(&text, "copy");
        let mut first = Command::new(&read[0])
            .args(&read[1..])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let second = Command::new(&write[0])
            .args(&write[1..])
            .stdin(first.stdout.take().unwrap())
            .status()
            .unwrap();
        assert!(first.wait().unwrap().success() && second.success());
        let there = |path: &str| home.join("copy").join(path).exists();
        for path in [
            "index.php",
            ".htaccess",
            "another/index.php",
            "wp-content/cache",
            "wp-content/cached.php",
            "blog/wp-content/cache",
        ] {
            assert!(there(path), "{path}");
        }
        for path in [
            "other",
            "wp-content/cache/page.html",
            "blog/wp-content/cache/page.html",
        ] {
            assert!(!there(path), "{path}");
        }
        let mode = std::fs::metadata(home.join("copy")).unwrap().permissions();
        assert_eq!(mode.mode() & 0o777, 0o750);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn both_ends_of_a_copy_run_as_the_account_in_its_slice() {
        let (acc, home) = (account(), "/home/alice");
        let read = stream_argv(&acc, false, &read_argv(home, "a$HOME", &[])).unwrap();
        let write = stream_argv(&acc, true, &write_argv(home, "copy")).unwrap();
        for argv in [&read, &write] {
            let end = argv.iter().position(|a| a == "--").unwrap();
            for option in [
                "--wait",
                "--pipe",
                "--uid=1001",
                "--property=Slice=xpanel-1001.slice",
                "--property=BindsTo=xpanel-agent.service",
            ] {
                assert!(argv[..end].iter().any(|a| a == option), "{option}");
            }
        }
        let writable = "--property=ReadWritePaths=/home/alice".to_owned();
        assert!(!read.contains(&writable) && write.contains(&writable));
        assert!(read.contains(&"--directory=/home/alice/a$$HOME".to_owned()));
        // What the progress of the copy is found by.
        assert!(write.ends_with(&write_argv(home, "copy")));
    }

    #[test]
    fn only_a_file_that_changed_is_no_failure_of_the_reader() {
        for (ended, told) in [(0, 0), (1, 0), (2, 2), (141, 141)] {
            let status = std::process::Command::new("/bin/sh")
                .args(["-c", CHANGED_WHILE_READ, "sh", "/bin/sh", "-c"])
                .arg(format!("exit {ended}"))
                .status()
                .unwrap();
            assert_eq!(status.code(), Some(told), "{ended}");
        }
    }

    #[test]
    fn data_outside_the_site_has_a_place_of_its_own_and_finds_back() {
        let home = "/home/ann";
        let all = |folders: &[&str]| -> Vec<String> {
            folders.iter().map(|f| format!("{home}/{f}")).collect()
        };
        let live = all(&["application-data/a1/data", "moodledata"]);
        let to = |pairs: &[Pair]| pairs.iter().map(|p| p.to.clone()).collect::<Vec<_>>();
        let there = data_pairs(home, live.clone(), ("shop.example", "new.example"), None);
        let copies = all(&[
            "application-data/new.example/a1/data",
            "moodledata-new.example",
        ]);
        assert_eq!(to(&there), copies);
        let back = data_pairs(
            home,
            copies.clone(),
            ("new.example", "shop.example"),
            Some(&live),
        );
        assert_eq!(to(&back), live);
        // The copy of a copy has its own place, also when the first copy is refreshed from it.
        let next = data_pairs(home, copies, ("new.example", "test.example"), None);
        assert!(to(&next).iter().all(|f| f.contains("test.example")));
        // A folder that both name is not copied onto itself.
        let names = ("new.example", "shop.example");
        assert_eq!(data_pairs(home, live.clone(), names, Some(&live)), []);
        assert_eq!(
            outermost(all(&["a/data/private", "a/data", "a/data", "a/data-2"])),
            all(&["a/data", "a/data-2"])
        );
    }

    #[test]
    fn a_request_names_every_choice() {
        let mut body = json!({
            "sourceId": "a", "targetId": "b", "databases": [{ "from": "x", "to": "y" }],
            "withDatabases": true, "replace": false, "clean": false, "staging": false,
        });
        assert!(serde_json::from_value::<Request>(body.clone()).is_ok());
        body["force"] = json!(true);
        assert!(serde_json::from_value::<Request>(body.clone()).is_err());
        assert!(serde_json::from_value::<Request>(json!({ "sourceId": "a" })).is_err());
    }
}
