//! Applications of the signed index in the sites of an account: installed, updated and removed as
//! the account itself, inside its limits. What an application needs is in its description
//! ([`crate::app_index`]); nothing here knows one of them by name.
//!
//! The records of what is installed, its database, its scheduled job and the folder a site serves
//! are desired state, which the API saves. An installation goes only into an empty folder and
//! leaves it empty when it fails; an update starts from a copy of the files and the database and
//! puts it back when the application does not answer afterwards; a removal moves the files to the
//! account's trash.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};
use xpanel_core::protocol::AccountFileRequest;
use xpanel_core::{AccountStatus, AuditOutcome, ErrorCode, Limit, Result, SiteType, XpanelError};
use xpanel_db::NewAuditEntry;
use xpanel_state::paths::{AccountSetting, account_setting};
use xpanel_state::site_applications::SiteApplication;

use crate::account_software::{AccountRun, account_command};
use crate::app_index::{
    self, Application, Kind, SiteApp, SiteRelease, archive_ending, php_number, version_number,
    version_pattern,
};
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::LinuxHostExecutor;
use crate::host_composer::php_binary;
use crate::job_progress;
use crate::peer_auth::AgentCallerIdentity;
use crate::ports::{AccountRecord, DatabaseRecord, DomainRecord};
use crate::recovery::{self, SiteFiles};
use crate::routes::AgentAppState;
use crate::site_copy::HOUSEKEEPING;
use crate::state_store::read_json_if_exists;
use crate::website_backups::{bytes_of, hold, inner_sites, remaining};

/// The program that runs one step; the account reads it here and passes it to its PHP.
const STEP_FILE: &str = "/usr/share/xpanel/application-step.php";
const STEP_PHP: &str = include_str!("application_step.php");
/// PHP looks at a file again two seconds after it last did; until then it may run the old one.
const OLD_CODE: std::time::Duration = std::time::Duration::from_secs(3);
/// Where a new release waits, in the application's own folder outside the site.
const WORK: &str = "work";
const DATA: &str = "data";
const FETCH_SECS: u32 = 1800;
const STEP_SECS: u32 = 3600;
const SHORT_SECS: u32 = 30;
const MAX_PRINTED: usize = 1024 * 1024;
const VERSION_FILE_BYTES: u64 = 512 * 1024;
const PAGE_BYTES: usize = 8 * 1024 * 1024;
/// An archive and what comes out of it, against its own size.
const ROOM_FACTOR: u64 = 6;

fn unchanged(code: ErrorCode, message: impl Into<String>, reason: &str) -> XpanelError {
    xpanel_err_detail(
        code,
        message,
        &[("stateChanged", json!(false)), ("reason", json!(reason))],
    )
}

#[derive(Debug, Clone, Deserialize)]
#[serde(
    tag = "action",
    rename_all = "lowercase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Request {
    Install {
        id: String,
        title: String,
        admin_name: String,
        admin_email: String,
        admin_password: String,
        #[serde(default)]
        database_password: String,
    },
    Update {
        id: String,
    },
    Remove {
        id: String,
    },
}

impl Request {
    fn id(&self) -> &str {
        match self {
            Self::Install { id, .. } | Self::Update { id } | Self::Remove { id } => id,
        }
    }
}

/// The applications of the account, as the API saved them.
pub fn records(state_root: &Path, acc: &AccountRecord) -> Result<Vec<SiteApplication>> {
    let file = state_root.join(account_setting(
        &acc.account.username,
        AccountSetting::WebApps,
    ));
    Ok(read_json_if_exists(&file)?.unwrap_or_default())
}

/// The folders outside the site that the applications of `domain_id` keep data in, below the home.
pub fn data_folders(state_root: &Path, acc: &AccountRecord, domain_id: &str) -> Vec<String> {
    let home = Path::new(&acc.account.home);
    let of_site = records(state_root, acc).unwrap_or_default();
    (of_site.iter())
        .filter(|r| r.domain_id == domain_id)
        .map(|r| format!("{}/{DATA}", r.data_folder()))
        .filter(|folder| home.join(folder).is_dir())
        .collect()
}

/// Whether the site can hold an application: its own, with PHP, and not suspended.
fn runs_php(acc: &AccountRecord, domain: &DomainRecord) -> bool {
    crate::wordpress::runs_php(acc, domain) && domain.site_type == SiteType::Php
}

fn below_home(acc: &AccountRecord, folder: &str) -> Option<String> {
    let inside = folder.strip_prefix(&format!("{}/", acc.account.home))?;
    let inside = inside.trim_end_matches('/');
    let plain = |part: &str| !matches!(part, "" | "." | "..");
    inside.split('/').all(plain).then(|| inside.to_owned())
}

/// The folder an application belongs in: one whose public part is a folder of its own takes the
/// whole site; the others lie where the site serves from, or in a folder there.
fn folder_for(
    acc: &AccountRecord,
    domain: &DomainRecord,
    app: &SiteApp,
    path: &str,
) -> Option<String> {
    if app.served_folder.is_some() {
        return below_home(acc, &domain.doc_root).filter(|_| path.is_empty());
    }
    let served = below_home(acc, &domain.served_folder())?;
    Some(if path.is_empty() {
        served
    } else {
        format!("{served}/{path}")
    })
}

/// An application at its place in the account.
struct Place {
    acc: AccountRecord,
    domain: DomainRecord,
    record: SiteApplication,
    php: String,
    php_version: String,
    /// Below the home: other sites, other applications and the panel's own files in this folder.
    spared: Vec<String>,
    owned: Vec<DatabaseRecord>,
}

fn server_address(domain: &DomainRecord) -> String {
    let scheme = if domain.certificate_id.is_some() {
        "https"
    } else {
        "http"
    };
    format!("{scheme}://{}", domain.name)
}

fn address(domain: &DomainRecord, path: &str) -> String {
    let server = server_address(domain);
    if path.is_empty() {
        server
    } else {
        format!("{server}/{path}")
    }
}

/// What stays when the application goes. It stands in the site's own folder alone: below it, files of
/// these names are the application's.
fn files_of_the_site(folder: &str, path: &str) -> Vec<String> {
    if !path.is_empty() {
        return Vec::new();
    }
    HOUSEKEEPING.map(|name| format!("{folder}/{name}")).to_vec()
}

fn place(state: &AgentAppState, acc: AccountRecord, id: &str) -> Result<Place> {
    if acc.account.status != AccountStatus::Active {
        return Err(unchanged(
            ErrorCode::Forbidden,
            "the account is not active",
            "account_inactive",
        ));
    }
    let missing = || {
        unchanged(
            ErrorCode::NotFound,
            "this application is not in the sites of the account",
            "application_not_found",
        )
    };
    let all = records(state.store.root_dir(), &acc)?;
    let record = all.iter().find(|r| r.id == id).ok_or_else(missing)?.clone();
    let domains = state.store.list_domains(Some(&acc.account.id))?;
    let domain = (domains.iter())
        .find(|d| d.id == record.domain_id && runs_php(&acc, d))
        .ok_or_else(missing)?
        .clone();
    let php_version = domain
        .php
        .as_ref()
        .map(|php| php.version.clone())
        .ok_or_else(missing)?;
    let folder = [record.folder.clone()];
    let mut spared = inner_sites(&acc, &domain.id, &folder, &domains);
    let below = format!("{}/", record.folder);
    spared.extend(
        (all.iter())
            .filter(|r| r.folder.starts_with(&below))
            .map(|r| r.folder.clone()),
    );
    spared.extend(files_of_the_site(&record.folder, &record.path));
    Ok(Place {
        php: php_binary(state.os.family, &php_version)?,
        php_version,
        spared,
        owned: state.store.list_databases(&acc.account.id)?,
        domain,
        record,
        acc,
    })
}

/// The version that stands in a folder of the account, by the file its description names. The file
/// is opened below the home and never followed out of it.
fn version_in(acc: &AccountRecord, folder: &str, app: &SiteApp) -> Option<String> {
    use nix::fcntl::{OFlag, OpenHow, ResolveFlag, openat2};
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;
    let home = std::fs::File::open(&acc.account.home).ok()?;
    let how = OpenHow::new()
        .flags(OFlag::O_RDONLY | OFlag::O_NONBLOCK | OFlag::O_CLOEXEC)
        .resolve(ResolveFlag::RESOLVE_BENEATH | ResolveFlag::RESOLVE_NO_MAGICLINKS);
    let path = format!("{folder}/{}", app.version.file);
    let file = std::fs::File::from(openat2(&home, path.as_str(), how).ok()?);
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.uid() != acc.account.uid {
        return None;
    }
    let mut text = Vec::new();
    file.take(VERSION_FILE_BYTES).read_to_end(&mut text).ok()?;
    let text = String::from_utf8_lossy(&text);
    let found = version_pattern(&app.version.pattern)?.captures(&text)?;
    // Makers that keep the version in several numbers give a group for each.
    let parts: Vec<&str> = (found.iter().skip(1).flatten())
        .map(|part| part.as_str())
        .collect();
    let version = parts.join(".");
    (!version.is_empty() && version.len() <= 40).then_some(version)
}

/// The release an installed version goes to next: the newest its makers update from it in one go.
fn next_release<'a>(app: &'a SiteApp, installed: &str) -> Option<&'a SiteRelease> {
    let now = version_number(installed);
    app.releases.iter().find(|r| {
        version_number(&r.version) > now
            && (r.updates_from.as_deref()).is_none_or(|from| version_number(from) <= now)
    })
}

fn runs_on(app: &SiteApp, php: &str) -> bool {
    let range = (php_number(&app.php.minimum), php_number(&app.php.maximum));
    php_number(php)
        .is_some_and(|v| range.0.is_none_or(|m| m <= v) && range.1.is_none_or(|m| v <= m))
}

/// `GET /accounts/{u}/applications`: what the index offers, the sites that can hold it, and what is
/// installed.
pub async fn list(state: &AgentAppState, acc: &AccountRecord) -> Result<Value> {
    let index = app_index::read().await;
    let domains = state.store.list_domains(Some(&acc.account.id))?;
    let all = records(state.store.root_dir(), acc)?;
    let acc = acc.clone();
    let work = move || {
        let known = |id: &str| -> Option<&Application> {
            let index = index.as_ref()?;
            index.applications.iter().find(|a| a.about.id == id)
        };
        let sites: Vec<Value> = (domains.iter())
            .filter(|d| runs_php(&acc, d))
            .filter_map(|d| {
                let php = d.php.as_ref()?;
                let served = below_home(&acc, &d.served_folder())?;
                Some(
                    json!({ "id": d.id, "name": d.name, "php": php.version, "folder": served,
                    "address": server_address(d) }),
                )
            })
            .collect();
        let installed: Vec<Value> = (all.iter())
            .filter_map(|r| {
                let domain = domains.iter().find(|d| d.id == r.domain_id)?;
                let app = known(&r.application);
                let site = app.and_then(|a| match &a.kind {
                    Kind::Site(site) => Some(site),
                    Kind::Container(_) => None,
                });
                let version = site.and_then(|s| version_in(&acc, &r.folder, s));
                let next = site
                    .filter(|s| s.managed_by.is_none())
                    .zip(version.as_deref())
                    .and_then(|(s, now)| next_release(s, now));
                let at = address(domain, &r.path);
                let admin = site.map(|s| {
                    let path = s.admin_path.replace("{secretShort}", short(&r.secret));
                    format!("{at}/{path}")
                });
                Some(json!({
                    "id": r.id, "application": r.application,
                    "name": app.map_or(&r.application, |a| &a.about.name),
                    "domainId": r.domain_id, "domain": domain.name, "path": r.path,
                    "folder": r.folder, "database": r.database.as_ref().map(|d| &d.name),
                    "address": at, "adminAddress": admin,
                    "version": version, "nextVersion": next.map(|r| &r.version),
                    "managedBy": site.and_then(|s| s.managed_by.clone()),
                    "createdAt": r.created_at, "jobId": r.job_id,
                }))
            })
            .collect();
        json!({
            "indexRead": index.is_some(),
            "issuedAt": index.as_ref().map(|i| &i.issued_at),
            "applications": index.iter()
                .flat_map(|i| i.applications.iter().map(Application::view))
                .collect::<Vec<_>>(),
            "sites": sites,
            "installed": installed,
        })
    };
    tokio::task::spawn_blocking(work).await.map_err(|_| {
        xpanel_err(
            ErrorCode::ServiceUnavailable,
            "the applications could not be read",
        )
    })
}

/// What is installed in every account, as saved: nothing in a home is read.
pub fn everywhere(state: &AgentAppState) -> Result<Value> {
    let store = state.store.live();
    let domains = store.list_domains(None)?;
    let mut installed = Vec::new();
    for acc in store.list_account_records()? {
        for r in records(state.store.root_dir(), &acc)? {
            let domain = domains.iter().find(|d| d.id == r.domain_id);
            installed.push(json!({
                "id": r.id, "application": r.application, "username": acc.account.username,
                "address": domain.map(|d| address(d, &r.path)), "createdAt": r.created_at,
            }));
        }
    }
    Ok(json!(installed))
}

fn is_email(text: &str) -> bool {
    text.len() <= 100
        && text.split_once('@').is_some_and(|(local, domain)| {
            xpanel_core::validation::validate_email_local_part(local).is_ok()
                && xpanel_core::validation::validate_domain_name(domain).is_ok()
        })
}

/// A word of a shell line as it is.
fn quoted(word: &str) -> String {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"/._-=:".contains(&b);
    if word.bytes().all(plain) {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

/// What a failed installation says, with whether its files are gone again.
fn not_installed(name: &str, failed: &XpanelError, emptied: bool, folder: &str) -> XpanelError {
    let said = format!("{name} was not installed: {}", failed.message);
    if emptied {
        let reason = failed.detail.get("reason").and_then(Value::as_str);
        return unchanged(failed.code, said, reason.unwrap_or("application_failed"));
    }
    xpanel_err_detail(
        failed.code,
        format!("{said}; files of it are left in {folder}"),
        &[
            ("stateChanged", json!(true)),
            ("reason", json!("application_left_files")),
        ],
    )
}

/// Whether a person's words can go into an application as they are.
fn check_person(title: &str, name: &str, email: &str, password: &str) -> Result<()> {
    let wrong = if title.trim().is_empty() || title.chars().count() > 120 {
        "the name of the site needs 1 to 120 characters"
    } else if !(3..=30).contains(&name.len())
        || !name.bytes().all(|b| b.is_ascii_alphanumeric())
        || !name.starts_with(|c: char| c.is_ascii_alphabetic())
    {
        "the administrator's name needs 3 to 30 English letters and digits, a letter first"
    } else if !is_email(email) {
        "enter a valid email address of the administrator"
    } else if !(12..=64).contains(&password.chars().count()) {
        "the administrator's password needs 12 to 64 characters"
    } else if [title, password]
        .iter()
        .any(|text| text.chars().any(char::is_control))
    {
        "the name and the password of an installation cannot hold control characters"
    } else {
        return Ok(());
    };
    Err(unchanged(
        ErrorCode::Validation,
        wrong,
        "application_person",
    ))
}

/// The part of an application's secret that may stand in a name others see.
fn short(secret: &str) -> &str {
    secret.get(..12).unwrap_or(secret)
}

/// The last thing a step said, without the secrets it was given.
fn said(printed: &str, secrets: &[&str]) -> String {
    let mut text = (printed.lines().rev())
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("it gave no reason")
        .to_owned();
    for secret in secrets.iter().filter(|s| !s.is_empty()) {
        text = text.replace(*secret, "***");
    }
    text.chars().filter(|c| !c.is_control()).take(300).collect()
}

impl Place {
    fn root(&self) -> String {
        format!("{}/{}", self.acc.account.home, self.record.folder)
    }

    /// A path in the application's folder outside the site.
    fn outside(&self, part: &str) -> String {
        format!(
            "{}/{}/{part}",
            self.acc.account.home,
            self.record.data_folder()
        )
    }

    /// Runs a program as the account and gives what it printed.
    async fn run(
        &self,
        argv: &[&str],
        secs: u32,
        input: &[u8],
    ) -> Result<crate::executor::CommandResult> {
        let home = &self.acc.account.home;
        let run = AccountRun {
            unit: None,
            cwd: None,
            env: vec![("HOME", home.clone())],
            max_secs: secs,
            properties: &["CapabilityBoundingSet="],
            writable_home: true,
        };
        let command: Vec<String> = argv.iter().map(|w| (*w).to_owned()).collect();
        LinuxHostExecutor::with_limits((u64::from(secs) + 5) * 1000, MAX_PRINTED)
            .run_command_input(
                &account_command(&self.acc, &run, &command)?,
                None,
                Some(input),
            )
            .await
    }

    async fn did(&self, argv: &[&str], secs: u32, wrong: &str, reason: &str) -> Result<()> {
        if self.run(argv, secs, b"").await?.ok {
            return Ok(());
        }
        Err(unchanged(ErrorCode::PreconditionFailed, wrong, reason))
    }

    /// Everything a description may name.
    fn words(&self, more: Value) -> Value {
        let r = &self.record;
        let database = r.database.as_ref();
        let below = format!("{}/", r.folder);
        let others: Vec<&str> = (self.spared.iter())
            .filter_map(|s| s.strip_prefix(&below))
            .collect();
        let mut words = json!({
            "folder": self.root(),
            "new": self.outside(&format!("{WORK}/new")),
            "data": self.outside(DATA),
            "url": address(&self.domain, &r.path),
            "server": server_address(&self.domain),
            "path": if r.path.is_empty() { String::new() } else { format!("/{}", r.path) },
            "domain": self.domain.name,
            "secret": r.secret,
            "secretShort": short(&r.secret),
            "php": self.php,
            "others": others,
            "database": {
                "name": database.map(|d| &d.name), "user": database.map(|d| &d.user),
                "password": "", "host": "localhost",
            },
        });
        if let (Some(words), Value::Object(more)) = (words.as_object_mut(), more) {
            words.extend(more);
        }
        words
    }

    /// Runs one step of a description, or one of the runner's own.
    async fn step(&self, step: &Value, words: &Value) -> Result<()> {
        let prepend = format!("auto_prepend_file={STEP_FILE}");
        let script = step["script"]
            .as_str()
            .map(|script| format!("{}/{script}", self.root()));
        let mut argv = vec![
            self.php.as_str(),
            "-d",
            "memory_limit=512M",
            "-d",
            "max_input_vars=5000",
            "-d",
            "display_errors=stderr",
        ];
        match &script {
            Some(script) => argv.extend(["-d", &prepend, script]),
            None => argv.push(STEP_FILE),
        }
        let input = json!({ "step": step, "app": words }).to_string();
        let done = self.run(&argv, STEP_SECS, input.as_bytes()).await?;
        if done.ok {
            return Ok(());
        }
        let secret = |at: &str| words.pointer(at).and_then(Value::as_str).unwrap_or("");
        let secrets = [
            secret("/adminPassword"),
            secret("/database/password"),
            secret("/secret"),
        ];
        let printed = if done.stderr.trim().is_empty() {
            &done.stdout
        } else {
            &done.stderr
        };
        Err(unchanged(
            ErrorCode::PreconditionFailed,
            format!("the application refused: {}", said(printed, &secrets)),
            "application_step_failed",
        ))
    }

    /// The PHP of the site must be one the application runs on, with its extensions.
    async fn check_php(&self, app: &SiteApp) -> Result<()> {
        if !runs_on(app, &self.php_version) {
            return Err(unchanged(
                ErrorCode::PreconditionFailed,
                format!(
                    "this application needs PHP {} to {}, and the site runs PHP {}",
                    app.php.minimum, app.php.maximum, self.php_version
                ),
                "application_php_version",
            ));
        }
        let modules = self.run(&[&self.php, "-m"], SHORT_SECS, b"").await?;
        if !modules.ok {
            return Err(unchanged(
                ErrorCode::PreconditionFailed,
                "the PHP of this site does not run",
                "application_php_silent",
            ));
        }
        let has: Vec<String> = modules
            .stdout
            .lines()
            .map(|l| l.trim().to_lowercase())
            .collect();
        let missing: Vec<&str> = (app.php.extensions.iter())
            .filter(|e| !has.contains(&e.to_lowercase()))
            .map(String::as_str)
            .collect();
        if missing.is_empty() {
            return Ok(());
        }
        Err(unchanged(
            ErrorCode::PreconditionFailed,
            format!(
                "PHP {} of this site has no {}, which the application needs",
                self.php_version,
                missing.join(", ")
            ),
            "application_php_extensions",
        ))
    }

    async fn check_room(&self, release: &SiteRelease, disk: Limit) -> Result<()> {
        let archives: u64 = release.archives.iter().map(|a| a.bytes).sum();
        let need = i64::try_from(archives.saturating_mul(ROOM_FACTOR)).unwrap_or(i64::MAX);
        let executor = LinuxHostExecutor::default();
        match remaining(&executor, &self.acc, disk).await {
            Some(left) if left < need => Err(unchanged(
                ErrorCode::LimitExceeded,
                "the account has no room left for this application",
                "application_no_room",
            )),
            _ => Ok(()),
        }
    }

    /// An installation goes into an empty folder of the site, or one that is not there yet.
    async fn check_empty(&self) -> Result<()> {
        let there = Path::new(&self.root()).symlink_metadata().is_ok();
        let folders = [self.record.folder.clone()];
        let executor = LinuxHostExecutor::default();
        if !there || self.files(&folders).hold_nothing(&executor).await? {
            return Ok(());
        }
        Err(unchanged(
            ErrorCode::Conflict,
            "the folder is not empty; choose another folder or an empty site",
            "application_folder_not_empty",
        ))
    }

    /// Brings a release to `work/new`, each archive proved by its digest before it is opened.
    async fn bring(
        &self,
        state: &AgentAppState,
        release: &SiteRelease,
        words: &Value,
    ) -> Result<()> {
        let work = self.outside(WORK);
        let new = format!("{work}/new");
        self.did(
            &["/usr/bin/rm", "-rf", "--", &work],
            STEP_SECS,
            "the account's folder for applications cannot be written",
            "application_folder",
        )
        .await?;
        self.did(
            &["/usr/bin/mkdir", "-m", "700", "-p", "--", &new],
            SHORT_SECS,
            "the account's folder for applications cannot be written",
            "application_folder",
        )
        .await?;
        // What is made here moves into the site with its SELinux type, and a folder made in a home
        // is born with one that the web server may not read.
        let executor = LinuxHostExecutor::with_limits(u64::from(SHORT_SECS) * 1000, 64 * 1024);
        crate::selinux::relabel(&executor, &self.acc.account.username, &work).await?;
        let mut parts = Vec::new();
        for (at, archive) in release.archives.iter().enumerate() {
            let ending = archive_ending(&archive.url).unwrap_or(".zip");
            job_progress::phase("app-download");
            job_progress::item(Some(archive.url.rsplit('/').next().unwrap_or_default()));
            let file = format!("{work}/{at}{ending}");
            self.did(
                &[
                    crate::transfer_source::CURL,
                    "-q",
                    "--silent",
                    "--fail",
                    "--location",
                    "--max-redirs",
                    "5",
                    "--proto",
                    "=https",
                    "--retry",
                    "2",
                    "--max-filesize",
                    &archive.bytes.to_string(),
                    "--output",
                    &file,
                    "--",
                    &archive.url,
                ],
                FETCH_SECS,
                "the application could not be fetched from its makers",
                "application_fetch",
            )
            .await?;
            let digest = self
                .run(&["/usr/bin/sha256sum", "--", &file], FETCH_SECS, b"")
                .await?;
            if digest.stdout.split(' ').next() != Some(archive.sha256.as_str()) {
                return Err(unchanged(
                    ErrorCode::PreconditionFailed,
                    "what the makers send is not the file the index names; nothing of it was opened",
                    "application_digest",
                ));
            }
            job_progress::phase("unpack");
            let folder = format!("{WORK}/{at}");
            self.unpack(state, &format!("{WORK}/{at}{ending}"), &folder)
                .await?;
            let mut from = folder;
            if let Some(inner) = &archive.inner {
                let opened = format!("{WORK}/{at}-inner");
                self.unpack(state, &format!("{from}/{inner}"), &opened)
                    .await?;
                from = opened;
            }
            let from = format!("{}/{}", self.outside(&from), archive.folder);
            parts.push(json!({ "from": from.trim_end_matches('/'), "to": archive.to }));
        }
        job_progress::item(None);
        self.step(&json!({ "arrange": parts }), words).await
    }

    /// Opens an archive of the application's own folder with the file worker, which holds every
    /// entry inside the folder it is opened to.
    async fn unpack(&self, state: &AgentAppState, file: &str, to: &str) -> Result<()> {
        let worker = state.file_runner.as_ref().ok_or_else(|| {
            unchanged(
                ErrorCode::PreconditionFailed,
                "a program that unpacks archives is not installed on this server",
                "application_unavailable",
            )
        })?;
        let own = self.record.data_folder();
        let request = AccountFileRequest::Extract {
            path: format!("{own}/{file}"),
            destination: format!("{own}/{to}"),
        };
        let home = &self.acc.account.home;
        worker
            .execute_request(&self.acc, home, Limit::Unlimited, request)
            .await
            .map(drop)
    }

    /// Asks the site for the page that shows the application works, as a visitor's browser would,
    /// but on this server: the address may not lead here yet.
    async fn check_page(&self, state: &AgentAppState, about: &app_index::About) -> Result<()> {
        let refuse = |why: String| {
            unchanged(
                ErrorCode::PreconditionFailed,
                format!("the application does not answer: {why}"),
                "application_silent",
            )
        };
        let snapshot = state.store.read_snapshot()?;
        let port = crate::site_health::port(&snapshot, &self.acc, &self.domain)
            .ok_or_else(|| refuse("this server cannot ask the site".to_owned()))?;
        let server = format!("http://{}", self.domain.name);
        // As nginx asks for a visitor of its address: one that is told another way sends them round.
        let asked_as = format!(
            "X-Forwarded-Proto: {}",
            server_address(&self.domain)
                .split(':')
                .next()
                .unwrap_or_default()
        );
        let folder = if self.record.path.is_empty() {
            String::new()
        } else {
            format!("/{}", self.record.path)
        };
        let mut at = format!("{folder}{}", about.check.path);
        let to = format!("::127.0.0.1:{port}");
        for _ in 0..6 {
            let argv = [
                crate::transfer_source::CURL,
                "-q",
                "--silent",
                "--globoff",
                "--max-time",
                "60",
                "--connect-to",
                &to,
                "--header",
                &asked_as,
                "--write-out",
                "\n%{http_code} %{redirect_url}",
                "--",
                &format!("{server}{at}"),
            ]
            .map(str::to_owned);
            let done = LinuxHostExecutor::with_limits(65_000, PAGE_BYTES)
                .run_command(&argv)
                .await?;
            let (page, end) = done.stdout.rsplit_once('\n').unwrap_or(("", ""));
            let (status, next) = end.split_once(' ').unwrap_or((end, ""));
            match status {
                "200" if page.contains(&about.check.contains) => return Ok(()),
                "200" => return Err(refuse("its page does not show it".to_owned())),
                "301" | "302" | "303" | "307" | "308" => {
                    let same = next
                        .split_once("://")
                        .and_then(|(_, rest)| rest.strip_prefix(self.domain.name.as_str()));
                    match same {
                        Some(path) if path.starts_with('/') => path.clone_into(&mut at),
                        _ => return Err(refuse("it sends visitors to another address".to_owned())),
                    }
                }
                "000" | "" => return Err(refuse("the site is silent".to_owned())),
                other => return Err(refuse(format!("the site answers with the error {other}"))),
            }
        }
        Err(refuse("it sends visitors in a circle".to_owned()))
    }

    fn files<'a>(&'a self, folders: &'a [String]) -> SiteFiles<'a> {
        SiteFiles {
            home: &self.acc.account.home,
            user: Some(&self.acc.account.username),
            uid: self.acc.account.uid,
            folders,
            spared: &self.spared,
        }
    }

    async fn drop_work(&self, part: &str) {
        let folder = self.outside(part);
        let argv = ["/usr/bin/rm", "-rf", "--", folder.trim_end_matches('/')];
        if !matches!(self.run(&argv, STEP_SECS, b"").await, Ok(done) if done.ok) {
            tracing::warn!(folder, "the work folder of an application was not removed");
        }
    }

    /// The scheduled job the application needs, for the API to save.
    fn cron(&self, app: &SiteApp) -> Option<Value> {
        let cron = app.cron.as_ref()?;
        let words = self.words(json!({}));
        let put = |text: &String| {
            let mut text = text.clone();
            for key in ["folder", "data", "url", "domain"] {
                text = text.replace(&format!("{{{key}}}"), words[key].as_str().unwrap_or(""));
            }
            text
        };
        let script = format!("{}/{}", self.root(), cron.script);
        let command = std::iter::once(self.php.clone())
            .chain([script])
            .chain(cron.arguments.iter().map(put))
            .map(|word| quoted(&word))
            .collect::<Vec<_>>()
            .join(" ");
        Some(json!({ "schedule": cron.schedule, "command": command }))
    }

    async fn install(
        &self,
        state: &AgentAppState,
        app: &SiteApp,
        about: &app_index::About,
        release: &SiteRelease,
        words: Value,
    ) -> Result<Value> {
        let made = async {
            self.bring(state, release, &words).await?;
            job_progress::phase("app-setup");
            let mut folders = vec![self.root()];
            if app.data_folder {
                folders.push(self.outside(DATA));
            }
            for (at, folder) in folders.iter().enumerate() {
                let mode = if at == 0 { "755" } else { "700" };
                self.did(
                    &["/usr/bin/mkdir", "-m", mode, "-p", "--", folder],
                    SHORT_SECS,
                    "the folder of the application could not be made",
                    "application_folder",
                )
                .await?;
            }
            self.step(&json!({ "lay": { "except": HOUSEKEEPING } }), &words)
                .await?;
            for step in &app.install {
                self.step(&Value::Object(step.clone()), &words).await?;
            }
            job_progress::phase("site-check");
            self.check_version(app, release)?;
            self.check_page(state, about).await
        }
        .await;
        if let Err(failed) = made {
            let executor = LinuxHostExecutor::default();
            let folders = [self.record.folder.clone()];
            let emptied = self.files(&folders).empty(&executor).await;
            self.drop_work("").await;
            let folder = &self.record.folder;
            return Err(not_installed(&about.name, &failed, emptied.is_ok(), folder));
        }
        self.drop_work(if app.data_folder { WORK } else { "" })
            .await;
        Ok(json!({ "version": release.version, "cron": self.cron(app) }))
    }

    fn check_version(&self, app: &SiteApp, release: &SiteRelease) -> Result<()> {
        let found = version_in(&self.acc, &self.record.folder, app);
        if found.as_deref() == Some(release.version.as_str()) {
            return Ok(());
        }
        Err(unchanged(
            ErrorCode::PreconditionFailed,
            format!(
                "its files say version {} instead of {}",
                found.as_deref().unwrap_or("none"),
                release.version
            ),
            "application_version",
        ))
    }

    async fn update(
        &self,
        state: &AgentAppState,
        app: &SiteApp,
        about: &app_index::About,
        release: &SiteRelease,
        words: Value,
    ) -> Result<Value> {
        self.bring(state, release, &words).await?;
        job_progress::phase("recovery");
        let executor = state.executor.as_ref();
        let mut folders = vec![self.record.folder.clone()];
        if app.data_folder {
            folders.push(format!("{}/{DATA}", self.record.data_folder()));
        }
        let (home, user) = (&self.acc.account.home, self.acc.account.username.as_str());
        let bytes = bytes_of(executor, home, Some(user), &folders)
            .await
            .ok_or_else(|| {
                unchanged(
                    ErrorCode::PreconditionFailed,
                    "the size of the application could not be measured, so nothing was changed",
                    "size_unmeasured",
                )
            })?;
        let databases: Vec<(String, String)> = (self.record.database.iter())
            .map(|d| (d.name.clone(), "mariadb".to_owned()))
            .collect();
        let (dir, copy) = recovery::make(
            executor,
            &state.backup_root,
            &self.acc,
            Some((self.files(&folders), bytes)),
            &databases,
        )
        .await?;
        let done = async {
            job_progress::phase("apply");
            for step in &app.update {
                self.step(&Value::Object(step.clone()), &words).await?;
            }
            job_progress::phase("site-check");
            self.check_version(app, release)?;
            tokio::time::sleep(OLD_CODE).await;
            self.check_page(state, about).await
        }
        .await;
        self.drop_work(WORK).await;
        let Err(failed) = done else {
            recovery::discard(&dir);
            return Ok(json!({ "version": release.version }));
        };
        let id = copy.id.clone();
        let back =
            recovery::recover(executor, &self.acc, Some(user), &self.owned, &dir, copy).await;
        Err(match back {
            Ok(_) => unchanged(
                failed.code,
                format!(
                    "{} was not updated: {}; it is as it was before",
                    about.name, failed.message
                ),
                "application_put_back",
            ),
            Err(worse) => xpanel_err_detail(
                failed.code,
                format!(
                    "{} was not updated: {}; it could not be put back whole: {}",
                    about.name, failed.message, worse.message
                ),
                &[
                    ("stateChanged", json!(true)),
                    ("reason", json!("application_not_put_back")),
                    ("recoveryId", json!(id)),
                ],
            ),
        })
    }

    /// Moves the files, and the data outside the site, to the account's trash in one piece.
    async fn remove(&self, state: &AgentAppState) -> Result<Value> {
        job_progress::phase("removal");
        let r = &self.record;
        let place = format!("{}-{}", self.domain.name, r.path.replace('/', "-"));
        let name = format!("{}-{}", r.application, place.trim_end_matches('-'));
        let own = r.data_folder();
        let gone = format!("{own}/{name}");
        let to = format!("{}/{gone}/files", self.acc.account.home);
        let below = format!("{}/", r.folder);
        let others: Vec<&str> = (self.spared.iter())
            .filter_map(|s| s.strip_prefix(&below))
            .collect();
        self.did(
            &["/usr/bin/mkdir", "-m", "700", "-p", "--", &to],
            SHORT_SECS,
            "the account's folder for applications cannot be written",
            "application_folder",
        )
        .await?;
        if Path::new(&self.root()).is_dir() {
            let gather = json!({ "gather": { "to": to, "others": others } });
            self.step(&gather, &self.words(json!({}))).await?;
        }
        let data = self.outside(DATA);
        if Path::new(&data).is_dir() {
            let beside = format!("{}/{gone}/data", self.acc.account.home);
            let argv = ["/usr/bin/mv", "-T", "--", &data, &beside];
            if !self.run(&argv, STEP_SECS, b"").await?.ok {
                return Err(xpanel_err_detail(
                    ErrorCode::PreconditionFailed,
                    format!(
                        "the data of the application could not be moved; its files are in {gone}"
                    ),
                    &[
                        ("stateChanged", json!(true)),
                        ("reason", json!("application_data_not_moved")),
                    ],
                ));
            }
        }
        let worker = state.file_runner.as_ref();
        let trash = AccountFileRequest::Trash { path: gone.clone() };
        let home = &self.acc.account.home;
        let trashed = match worker {
            Some(worker) => worker
                .execute_request(&self.acc, home, Limit::Unlimited, trash)
                .await
                .is_ok(),
            None => false,
        };
        if trashed {
            self.drop_work("").await;
        }
        // An application in a folder of its own leaves none behind; a site keeps its folder.
        if !r.path.is_empty() {
            let _ = self
                .run(&["/usr/bin/rmdir", "--", &self.root()], SHORT_SECS, b"")
                .await;
        }
        Ok(json!({ "removed": true, "filesTrashed": trashed, "files": (!trashed).then_some(gone) }))
    }
}

/// What a request asks for, once everything that can be known before was checked.
enum Task {
    Install(Box<(SiteApp, app_index::About, SiteRelease, Value)>),
    Update(Box<(SiteApp, app_index::About, SiteRelease, Value)>),
    Remove,
}

async fn prepare(place: &Place, request: &Request, disk: Limit) -> Result<Task> {
    if matches!(request, Request::Remove { .. }) {
        return Ok(Task::Remove);
    }
    let Application { about, kind } = app_index::find(&place.record.application).await?;
    let Kind::Site(app) = kind else {
        return Err(unchanged(
            ErrorCode::Validation,
            "this application runs in containers, not in a site",
            "application_kind",
        ));
    };
    if !Path::new(crate::account_files::DEFAULT_FILE_HELPER_BINARY).is_file() {
        return Err(unchanged(
            ErrorCode::PreconditionFailed,
            "a program that unpacks archives is not installed on this server",
            "application_unavailable",
        ));
    }
    crate::state_store::atomic_write_bytes(Path::new(STEP_FILE), STEP_PHP.as_bytes(), 0o644)?;
    place.check_php(&app).await?;
    let r = &place.record;
    if let Request::Install {
        title,
        admin_name,
        admin_email,
        admin_password,
        database_password,
        ..
    } = request
    {
        check_person(title, admin_name, admin_email, admin_password)?;
        let expected = folder_for(&place.acc, &place.domain, &app, &r.path);
        if expected.as_deref() != Some(r.folder.as_str())
            || app.database != r.database.is_some()
            || app.database == database_password.is_empty()
        {
            return Err(unchanged(
                ErrorCode::Validation,
                "the installation does not match the application",
                "application_request",
            ));
        }
        let release = app
            .releases
            .iter()
            .find(|release| release.version == r.version)
            .ok_or_else(|| {
                unchanged(
                    ErrorCode::NotFound,
                    "this version is not in the index of this server",
                    "application_version_unknown",
                )
            })?
            .clone();
        place.check_empty().await?;
        place.check_room(&release, disk).await?;
        let mut words = place.words(json!({
            "title": title, "adminName": admin_name, "adminEmail": admin_email,
            "adminPassword": admin_password, "version": release.version,
        }));
        words["database"]["password"] = json!(database_password);
        return Ok(Task::Install(Box::new((*app, about, release, words))));
    }
    if app.managed_by.is_some() {
        return Err(unchanged(
            ErrorCode::Validation,
            "this application is updated on its own page",
            "application_own_page",
        ));
    }
    let installed = version_in(&place.acc, &r.folder, &app).ok_or_else(|| {
        unchanged(
            ErrorCode::PreconditionFailed,
            "the installed version cannot be read from its files",
            "application_version",
        )
    })?;
    let release = next_release(&app, &installed)
        .ok_or_else(|| {
            unchanged(
                ErrorCode::Conflict,
                "there is no newer version to update to",
                "application_current",
            )
        })?
        .clone();
    place.check_room(&release, disk).await?;
    let words = place.words(json!({ "version": release.version, "fromVersion": installed }));
    Ok(Task::Update(Box::new((*app, about, release, words))))
}

/// `POST /accounts/{u}/applications/jobs`: checks a change and answers its job.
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
            "the request for the application is not valid",
            "application_request",
        )
    })?;
    let place = place(&state, acc, request.id())?;
    // One at a time with the account's backups and copies, which read and write the same folders.
    let slot = hold(&place.acc.account.username)?;
    let task = prepare(&place, &request, disk).await?;
    let at = address(&place.domain, &place.record.path);
    let name = &place.record.application;
    let (kind, summary, steps): (_, _, &'static [&'static str]) = match &task {
        Task::Install(_) => (
            "application.install",
            format!("Install {name} at {at}"),
            &["app-download", "unpack", "app-setup", "site-check"],
        ),
        Task::Update(_) => (
            "application.update",
            format!("Update {name} at {at}"),
            &["app-download", "unpack", "recovery", "apply", "site-check"],
        ),
        Task::Remove => (
            "application.remove",
            format!("Remove {name} at {at}"),
            &["removal"],
        ),
    };
    let spec = job_progress::JobSpec {
        kind,
        account_id: Some(place.acc.account.id.clone()),
        actor: caller.actor.clone(),
        summary,
        steps,
        cancellable: false,
    };
    let target = format!("account:{}", place.acc.account.username);
    let mut detail = BTreeMap::from([
        ("application".to_owned(), json!(name)),
        ("address".to_owned(), json!(at)),
    ]);
    let on = state.clone();
    let work = async move {
        let _slot = slot;
        let result = match task {
            Task::Install(task) => {
                let (app, about, release, words) = *task;
                place.install(&on, &app, &about, &release, words).await
            }
            Task::Update(task) => {
                let (app, about, release, words) = *task;
                place.update(&on, &app, &about, &release, words).await
            }
            Task::Remove => place.remove(&on).await,
        };
        crate::page_cache::drop_all(&on.store, &place.acc.account.id).await;
        match &result {
            Ok(done) => detail.insert("version".to_owned(), done["version"].clone()),
            Err(e) => detail.insert("reason".to_owned(), json!(e.detail.get("reason"))),
        };
        let entry = NewAuditEntry {
            actor: caller.actor,
            action: format!("account.{kind}"),
            target,
            detail,
            outcome: if result.is_ok() {
                AuditOutcome::Ok
            } else {
                AuditOutcome::Failed
            },
            principal_id: Some(caller.principal_id),
            ip: None,
        };
        if let Err(e) = on.db.append_audit(entry).await {
            tracing::warn!(error = %e.message, "an audit entry was not written");
        }
        result
    };
    let job = state.backups.tracked().start(spec, work).await?;
    Ok(json!({ "job": job }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_application_in_a_folder_of_its_own_leaves_nothing_there() {
        assert!(files_of_the_site("site", "").contains(&"site/.user.ini".to_owned()));
        assert!(files_of_the_site("site/cloud", "cloud").is_empty());
    }

    #[test]
    fn a_failed_installation_says_why_even_when_the_failure_names_no_reason() {
        let failed = xpanel_err(ErrorCode::PreconditionFailed, "no memory");
        let said = not_installed("Drupal", &failed, true, "site");
        assert_eq!(said.message, "Drupal was not installed: no memory");
        assert_eq!(said.detail["reason"], json!("application_failed"));
        let left = not_installed("Drupal", &failed, false, "site");
        assert_eq!(left.detail["stateChanged"], json!(true));
    }
}
