//! The WordPress sites of an account: which there are, what each holds, and changes to its core,
//! plugins, themes and people.
//!
//! Everything runs as the account, with the PHP version of its site, through WP-CLI: the maker's own
//! program, fetched on first use from its release and used only when its digest is the pinned one.
//! What WordPress answers is what the account's code chose to print, so it is checked like any other
//! input. Values a person gave, passwords among them, reach WordPress on standard input only.
//!
//! An update keeps a copy of the files it replaces and of the database first. When WordPress does not
//! load afterwards, or its front page fails that did not fail before, the copy is put back.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use base64::Engine as _;
use serde::Deserialize;
use serde_json::{Value, json};
use xpanel_core::{
    AccountStatus, AuditOutcome, DomainKind, ErrorCode, Limit, Result, SiteType, XpanelError,
};
use xpanel_db::NewAuditEntry;

use crate::account_files::DEFAULT_FILE_HELPER_BINARY as HELPER;
use crate::account_runtime::{CacheService, cache_socket, mutate, read_registry, revision};
use crate::account_software::{AccountRun, account_command};
use crate::crypto_util::sha256_hex;
use crate::error::xpanel_err_detail;
use crate::executor::LinuxHostExecutor;
use crate::host_composer::php_binary;
use crate::job_progress;
use crate::peer_auth::AgentCallerIdentity;
use crate::ports::{AccountRecord, DomainRecord};
use crate::recovery::{self, SiteFiles};
use crate::routes::AgentAppState;
use crate::signed_files::is_plain_path;
use crate::website_backups::{bytes_of, hold, inner_sites, own_databases, remaining};

pub const FEATURE: &str = "application-manager";
const WP_CLI: &str = "/usr/share/xpanel/wp-cli-3.0.1.phar";
/// The object cache's plugin, which its makers publish at WordPress.org under the GPL.
const REDIS_PLUGIN: &str = "/usr/share/xpanel/redis-cache-3.1.2.zip";
/// Programs of others that run as the account: where each lies here, where its makers publish it,
/// and what it is.
const FETCHED: [(&str, &str, &str); 2] = [
    (
        WP_CLI,
        "https://github.com/wp-cli/wp-cli/releases/download/v3.0.1/wp-cli-3.0.1.phar",
        "9fa301a5a49818abc77f5a0c70656978487cefc53150c1abc3ac2562d733a161",
    ),
    (
        REDIS_PLUGIN,
        "https://downloads.wordpress.org/plugin/redis-cache.3.1.2.zip",
        "3bb0655d810ade7d9f09bc5c59ba790ad9bc16619a042b5b97036d7747a9d26b",
    ),
];
const FETCHED_MAX_BYTES: usize = 32 * 1024 * 1024;
const INSIDE: &str = include_str!("wordpress.php");
const PAGE_CACHE_PLUGIN: &str = include_str!("wordpress_page_cache.php");
/// What WordPress calls the object cache of [`REDIS_PLUGIN`].
const REDIS_DROP_IN: &str = "Redis Object Cache Drop-In";
/// A reply on which a page waits.
const SHORT_SECS: u32 = 60;
const LONG_SECS: u32 = 1800;
const MAX_ANSWER_BYTES: usize = 4 * 1024 * 1024;
const MAX_NAMED: usize = 100;

fn unchanged(code: ErrorCode, message: impl Into<String>, reason: &str) -> XpanelError {
    xpanel_err_detail(
        code,
        message,
        &[("stateChanged", json!(false)), ("reason", json!(reason))],
    )
}

/// The folder name of a plugin or a theme, never a path or an option.
fn is_slug(s: &str) -> bool {
    (1..=100).contains(&s.len())
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Part {
    Plugin,
    Theme,
}

impl Part {
    const fn word(self) -> &'static str {
        match self {
            Self::Plugin => "plugin",
            Self::Theme => "theme",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(
    tag = "action",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Change {
    /// Brings WordPress itself to its newest version.
    UpdateCore,
    Update {
        part: Part,
        slugs: Vec<String>,
    },
    /// Installs one from the directory of WordPress.org.
    Install {
        part: Part,
        slug: String,
        activate: bool,
    },
    Activate {
        part: Part,
        slug: String,
    },
    Deactivate {
        slug: String,
    },
    Delete {
        part: Part,
        slug: String,
    },
    AutoUpdate {
        part: Part,
        slug: String,
        enabled: bool,
    },
    /// Compares the files of WordPress and its plugins with those their makers published.
    CheckFiles,
    CreateUser {
        login: String,
        email: String,
        password: String,
        role: String,
    },
    SetPassword {
        id: u64,
        password: String,
    },
    SetRole {
        id: u64,
        role: String,
    },
    /// Tells the panel which pages changed, so that nginx's page cache lets go of them.
    PageCache {
        enabled: bool,
    },
    /// Keeps the site's objects in the account's own Redis.
    ObjectCache {
        enabled: bool,
    },
    /// `content_to` receives what the person wrote.
    DeleteUser {
        id: u64,
        content_to: u64,
    },
}

impl Change {
    const fn action(&self) -> &'static str {
        match self {
            Self::UpdateCore => "update-core",
            Self::Update { .. } => "update",
            Self::Install { .. } => "install",
            Self::Activate { .. } => "activate",
            Self::Deactivate { .. } => "deactivate",
            Self::Delete { .. } => "delete",
            Self::AutoUpdate { .. } => "auto-update",
            Self::CheckFiles => "check-files",
            Self::PageCache { .. } => "page-cache",
            Self::ObjectCache { .. } => "object-cache",
            Self::CreateUser { .. } => "create-user",
            Self::SetPassword { .. } => "set-password",
            Self::SetRole { .. } => "set-role",
            Self::DeleteUser { .. } => "delete-user",
        }
    }

    /// Whether the work replaces code of the site: a job with a way back.
    const fn replaces_code(&self) -> bool {
        matches!(self, Self::UpdateCore | Self::Update { .. })
    }

    /// What the audit log names; never a password.
    fn subject(&self) -> Option<String> {
        match self {
            Self::Update { slugs, .. } => Some(slugs.join(", ")),
            Self::Install { slug, .. }
            | Self::Activate { slug, .. }
            | Self::Deactivate { slug }
            | Self::Delete { slug, .. }
            | Self::AutoUpdate { slug, .. } => Some(slug.clone()),
            Self::CreateUser { login, .. } => Some(login.clone()),
            Self::SetPassword { id, .. }
            | Self::SetRole { id, .. }
            | Self::DeleteUser { id, .. } => Some(id.to_string()),
            Self::PageCache { enabled } | Self::ObjectCache { enabled } => {
                Some(if *enabled { "on" } else { "off" }.to_owned())
            }
            Self::UpdateCore | Self::CheckFiles => None,
        }
    }

    fn check(&self) -> Result<()> {
        let refuse = |message: &str| {
            Err(unchanged(
                ErrorCode::Validation,
                message,
                "wordpress_request",
            ))
        };
        let plain = |s: &str, max: usize| {
            (1..=max).contains(&s.chars().count()) && !s.chars().any(char::is_control)
        };
        match self {
            Self::Update { slugs, .. } => {
                if slugs.is_empty() || slugs.len() > MAX_NAMED || !slugs.iter().all(|s| is_slug(s))
                {
                    return refuse("choose plugins or themes of this site");
                }
            }
            Self::Install { slug, .. }
            | Self::Activate { slug, .. }
            | Self::Deactivate { slug }
            | Self::Delete { slug, .. }
            | Self::AutoUpdate { slug, .. } => {
                if !is_slug(slug) {
                    return refuse("choose a plugin or a theme by the name of its folder");
                }
            }
            Self::CreateUser {
                login,
                email,
                password,
                role,
            } => {
                if !plain(login, 60) || !plain(email, 100) || !email.contains('@') || !is_slug(role)
                {
                    return refuse("a new user needs a name, an e-mail address and a role");
                }
                check_password(password)?;
            }
            Self::SetPassword { password, .. } => check_password(password)?,
            Self::SetRole { role, .. } => {
                if !is_slug(role) {
                    return refuse("choose a role of this site");
                }
            }
            Self::UpdateCore
            | Self::CheckFiles
            | Self::PageCache { .. }
            | Self::ObjectCache { .. }
            | Self::DeleteUser { .. } => {}
        }
        Ok(())
    }
}

fn check_password(password: &str) -> Result<()> {
    // WordPress cuts spaces off the ends, and the person could not sign in with what they typed.
    if (12..=200).contains(&password.chars().count())
        && password.trim() == password
        && !password.chars().any(char::is_control)
        // WordPress stores it with slashes where one stands.
        && !password.contains('\\')
    {
        return Ok(());
    }
    Err(unchanged(
        ErrorCode::Validation,
        "the password needs 12 to 200 characters, without a backslash and without spaces at its ends",
        "wordpress_password",
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// The folder of WordPress below the site's; empty when it is the site's own.
    pub path: String,
    pub change: Change,
}

/// One WordPress of the account and how to run its code.
struct Place {
    acc: AccountRecord,
    domain: DomainRecord,
    /// Relative to the home.
    folder: String,
    php: String,
    spared: Vec<String>,
}

fn folder_of(acc: &AccountRecord, domain: &DomainRecord) -> Option<String> {
    domain
        .doc_root
        .strip_prefix(&format!("{}/", acc.account.home))
        .map(|f| f.trim_end_matches('/').to_owned())
        .filter(|f| !f.is_empty() && !f.split('/').any(|part| matches!(part, "" | "." | "..")))
}

/// Whether a domain has a site of its own that runs PHP.
pub(crate) fn runs_php(acc: &AccountRecord, domain: &DomainRecord) -> bool {
    domain.account_id == acc.account.id
        && domain.kind != DomainKind::Alias
        && domain.redirect.is_none()
        && !domain.suspended
        && domain.site_type == SiteType::Php
}

fn place(state: &AgentAppState, acc: AccountRecord, id: &str, path: &str) -> Result<Place> {
    let missing = || {
        unchanged(
            ErrorCode::NotFound,
            "there is no WordPress at this address in the account",
            "wordpress_not_found",
        )
    };
    if acc.account.status != AccountStatus::Active {
        return Err(unchanged(
            ErrorCode::Forbidden,
            "the account is not active",
            "account_inactive",
        ));
    }
    if !path.is_empty() && !is_plain_path(path) {
        return Err(missing());
    }
    let domains = state.store.list_domains(Some(&acc.account.id))?;
    let domain = (domains.iter())
        .find(|d| d.id == id && runs_php(&acc, d))
        .ok_or_else(missing)?;
    let root = folder_of(&acc, domain).ok_or_else(missing)?;
    let version = domain
        .php
        .as_ref()
        .map(|php| php.version.as_str())
        .ok_or_else(missing)?;
    let folders = [root];
    let spared = inner_sites(&acc, id, &folders, &domains);
    let [root] = folders;
    let folder = if path.is_empty() {
        root
    } else {
        format!("{root}/{path}")
    };
    let php = php_binary(state.os.family, version)?;
    Ok(Place {
        domain: domain.clone(),
        php,
        spared,
        folder,
        acc,
    })
}

/// Whether plugins and the theme take part. Without them a site they broke still answers.
#[derive(Clone, Copy, PartialEq, Eq)]
enum With {
    Plugins,
    CoreOnly,
}

impl Place {
    fn root(&self) -> String {
        format!("{}/{}", self.acc.account.home, self.folder)
    }

    fn argv(&self, with: With, secs: u32, words: &[&str]) -> Result<Vec<String>> {
        let home = &self.acc.account.home;
        let run = AccountRun {
            unit: None,
            cwd: Some(home),
            env: vec![
                ("HOME", home.clone()),
                ("WP_CLI_CACHE_DIR", format!("{home}/.wp-cli/cache")),
                // Neither settings nor packages of the account's own WP-CLI change what runs here.
                ("WP_CLI_CONFIG_PATH", "/dev/null".to_owned()),
                ("WP_CLI_PACKAGES_DIR", "/nonexistent".to_owned()),
                ("WP_CLI_DISABLE_AUTO_CHECK_UPDATE", "1".to_owned()),
            ],
            max_secs: secs,
            properties: &["CapabilityBoundingSet="],
            writable_home: true,
        };
        let mut command: Vec<String> = [
            &self.php,
            "-d",
            "memory_limit=512M",
            "-d",
            "display_errors=stderr",
            WP_CLI,
            &format!("--path={}", self.root()),
            "--no-color",
        ]
        .map(str::to_owned)
        .to_vec();
        if with == With::CoreOnly {
            command.extend(["--skip-plugins", "--skip-themes"].map(str::to_owned));
        }
        command.extend(words.iter().map(|w| (*w).to_owned()));
        account_command(&self.acc, &run, &command)
    }

    /// Runs a command of WP-CLI and gives what it printed.
    async fn wp(&self, with: With, secs: u32, words: &[&str], input: &[u8]) -> Result<String> {
        let executor =
            LinuxHostExecutor::with_limits((u64::from(secs) + 5) * 1000, MAX_ANSWER_BYTES);
        let done = executor
            .run_command_input(&self.argv(with, secs, words)?, None, Some(input))
            .await?;
        if done.ok {
            return Ok(done.stdout);
        }
        Err(refused(&done.stderr))
    }

    /// Runs a part of `wordpress.php` inside WordPress and gives its answer.
    async fn ask(&self, with: With, request: &Value) -> Result<Value> {
        let mark = uuid::Uuid::new_v4().simple().to_string();
        let code = inside(&mark, request);
        let printed = self
            .wp(with, SHORT_SECS, &["eval-file", "-"], code.as_bytes())
            .await?;
        let answer = printed
            .split_once(&format!("@@{mark}"))
            .and_then(|(_, rest)| rest.split_once(&format!("@@{mark}")))
            .and_then(|(answer, _)| serde_json::from_str::<Value>(answer).ok())
            .ok_or_else(|| {
                unchanged(
                    ErrorCode::PreconditionFailed,
                    "WordPress did not answer: a plugin, the theme or its settings stop it",
                    "wordpress_silent",
                )
            })?;
        let (code, message) = match (answer["refused"].as_str(), answer["said"].as_str()) {
            (None, None) => return Ok(web_addresses(answer)),
            (None, Some(said)) => {
                let said: String = said.chars().filter(|c| !c.is_control()).take(300).collect();
                return Err(unchanged(
                    ErrorCode::Validation,
                    format!("WordPress refused: {said}"),
                    "wordpress_refused",
                ));
            }
            (Some("no_user"), _) => (ErrorCode::NotFound, "this user is not in WordPress"),
            (Some("no_role"), _) => (ErrorCode::Validation, "choose a role of this site"),
            (Some("last_administrator"), _) => (
                ErrorCode::Conflict,
                "this is the only administrator of the site; make another one first",
            ),
            _ => (
                ErrorCode::PreconditionFailed,
                "WordPress did not make the change",
            ),
        };
        Err(unchanged(code, message, "wordpress_refused"))
    }
}

/// An answer whose addresses the panel may open: the account's own code names them, and one that is
/// no web address is left empty.
fn web_addresses(mut answer: Value) -> Value {
    for key in ["homeUrl", "adminUrl", "to"] {
        if let Some(address) = answer.get_mut(key)
            && !(address.as_str())
                .and_then(|a| url::Url::parse(a).ok())
                .is_some_and(|a| matches!(a.scheme(), "http" | "https"))
        {
            *address = json!("");
        }
    }
    answer
}

/// `wordpress.php` with its request, which no word of the command line shows.
fn inside(mark: &str, request: &Value) -> String {
    let request = base64::engine::general_purpose::STANDARD.encode(request.to_string());
    let code = INSIDE.trim_start_matches("<?php");
    format!("<?php $mark = '{mark}'; $in = json_decode(base64_decode('{request}'), true);{code}")
}

/// The reason in what WP-CLI wrote: its last `Error:` line, or PHP's own.
fn refused(stderr: &str) -> XpanelError {
    let lines: Vec<&str> = (stderr.lines().map(str::trim))
        .filter(|l| !l.is_empty())
        .collect();
    let line = |start: &str| {
        let at = lines.iter().rposition(|l| l.starts_with(start))?;
        let mut said = lines[at][start.len()..].to_owned();
        // WordPress says only that something is wrong, and PHP's own words below it.
        if said.ends_with("critical error on this website.") && at + 1 < lines.len() {
            said = lines[at + 1].to_owned();
        }
        Some(
            said.chars()
                .filter(|c| !c.is_control())
                .take(300)
                .collect::<String>(),
        )
    };
    let said = line("Error: ")
        .or_else(|| line("PHP Fatal error: "))
        .unwrap_or_else(|| "no reason was given".to_owned());
    unchanged(
        ErrorCode::PreconditionFailed,
        format!("WordPress refused: {}", said.trim()),
        "wordpress_refused",
    )
}

async fn ready() -> Result<()> {
    fetched(WP_CLI).await
}

/// One of [`FETCHED`] in its place, fetched the first time and whenever the file there is not the
/// pinned one.
async fn fetched(place: &str) -> Result<()> {
    let (_, from, digest) = FETCHED
        .into_iter()
        .find(|(file, ..)| *file == place)
        .expect("a file of the list");
    static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one = ONE.lock().await;
    let is_pinned = |bytes: &[u8]| sha256_hex(bytes) == digest;
    if std::fs::read(place).is_ok_and(|bytes| is_pinned(&bytes)) {
        return Ok(());
    }
    let missing = || {
        unchanged(
            ErrorCode::ServiceUnavailable,
            "a program for WordPress could not be fetched from its makers; try again when the server reaches github.com and wordpress.org",
            "wordpress_program_unavailable",
        )
    };
    let argv = [
        crate::transfer_source::CURL,
        "-q",
        "--silent",
        "--fail",
        "--location",
        "--max-redirs",
        "3",
        "--proto",
        "=https",
        "--max-time",
        "90",
        "--max-filesize",
        &FETCHED_MAX_BYTES.to_string(),
        "--",
        from,
    ]
    .map(str::to_owned);
    let bytes = LinuxHostExecutor::with_limits(95_000, FETCHED_MAX_BYTES)
        .run_command_bytes(&argv, None)
        .await?
        .filter(|bytes| is_pinned(bytes))
        .ok_or_else(missing)?;
    crate::state_store::atomic_write_bytes(Path::new(place), &bytes, 0o644)
}

/// `GET /accounts/{u}/wordpress`: the WordPress sites in the folders of the account's sites.
pub async fn list(state: &AgentAppState, acc: &AccountRecord) -> Result<Value> {
    let domains = state.store.list_domains(Some(&acc.account.id))?;
    let home = &acc.account.home;
    let sites: Vec<Value> = (domains.iter())
        .filter(|d| runs_php(acc, d))
        .filter_map(|d| {
            let folders = [folder_of(acc, d)?];
            let spared: Vec<String> = inner_sites(acc, &d.id, &folders, &domains)
                .iter()
                .map(|s| format!("{home}/{s}"))
                .collect();
            Some(
                json!({ "id": d.id, "folder": format!("{home}/{}", folders[0]), "spared": spared }),
            )
        })
        .collect();
    let run = AccountRun {
        unit: None,
        cwd: None,
        env: Vec::new(),
        max_secs: 60,
        properties: &["PrivateNetwork=yes", "CapabilityBoundingSet="],
        writable_home: false,
    };
    let argv = account_command(acc, &run, &[HELPER.to_owned(), "wordpress-find".to_owned()])?;
    let done = LinuxHostExecutor::with_limits(65_000, 1024 * 1024)
        .run_command_input(&argv, None, Some(json!(sites).to_string().as_bytes()))
        .await?;
    let found: Option<Vec<Value>> = done
        .ok
        .then(|| serde_json::from_str(&done.stdout).ok())
        .flatten();
    let found = found.ok_or_else(|| {
        unchanged(
            ErrorCode::PreconditionFailed,
            "the folders of the sites could not be read",
            "wordpress_unread",
        )
    })?;
    let rows: Vec<Value> = (found.iter())
        .filter_map(|f| {
            let domain = domains.iter().find(|d| f["id"] == d.id.as_str())?;
            Some(json!({
                "domainId": domain.id,
                "domain": domain.name,
                "path": f["path"],
                "version": f["version"],
                "configured": f["configured"],
            }))
        })
        .collect();
    Ok(json!({ "sites": rows }))
}

/// `GET /accounts/{u}/wordpress/{domain}`: what one WordPress holds. `refresh` asks WordPress.org
/// for newer versions first.
pub async fn look(
    state: &AgentAppState,
    acc: AccountRecord,
    id: &str,
    path: &str,
    refresh: bool,
) -> Result<Value> {
    let place = place(state, acc, id, path)?;
    ready().await?;
    let mut found = place
        .ask(With::CoreOnly, &json!({ "op": "look", "refresh": refresh }))
        .await?;
    let own = found["database"].as_str().is_some_and(|name| {
        state
            .store
            .list_databases(&place.acc.account.id)
            .is_ok_and(|all| {
                own_databases(&all, &place.acc)
                    .iter()
                    .any(|(n, _)| n == name)
            })
    });
    if let Some(found) = found.as_object_mut() {
        found.insert("domainId".to_owned(), json!(id));
        found.insert("domain".to_owned(), json!(place.domain.name));
        found.insert("path".to_owned(), json!(path));
        // An update copies a database of the account first; one elsewhere it cannot put back.
        found.insert("ownDatabase".to_owned(), json!(own));
    }
    Ok(found)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Person {
    pub path: String,
    /// The first administrator when absent.
    pub login: Option<String>,
}

/// `POST /accounts/{u}/wordpress/{domain}/person`: whom a sign-in would open for, and where.
pub async fn person(
    state: &AgentAppState,
    acc: AccountRecord,
    id: &str,
    asked: &Person,
) -> Result<Value> {
    let place = place(state, acc, id, &asked.path)?;
    ready().await?;
    let found = place
        .ask_loaded(&json!({ "op": "person", "login": asked.login }))
        .await?;
    // The account's code names the address, and the person is sent there.
    let host = (found["to"].as_str())
        .and_then(|to| url::Url::parse(to).ok())
        .and_then(|to| to.host_str().map(str::to_owned));
    let all = state.store.list_domains(Some(&place.acc.account.id))?;
    let names = crate::site_copy::names(&place.acc, &all, &place.domain.id)?;
    if !host.is_some_and(|host| names.contains(&host)) {
        return Err(unchanged(
            ErrorCode::PreconditionFailed,
            "the address in the settings of WordPress is not a name of this site",
            "wordpress_address",
        ));
    }
    Ok(found)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignIn {
    pub path: String,
    pub login: String,
    pub address: String,
    pub browser: String,
    pub secure: bool,
}

/// `POST /accounts/{u}/wordpress/{domain}/session`: the cookies of a new session of one person.
pub async fn session(
    state: &AgentAppState,
    acc: AccountRecord,
    id: &str,
    asked: &SignIn,
) -> Result<Value> {
    let place = place(state, acc, id, &asked.path)?;
    ready().await?;
    place
        .ask_loaded(&json!({
            "op": "session",
            "login": asked.login,
            "address": asked.address,
            "browser": asked.browser,
            "secure": asked.secure,
        }))
        .await
}

impl Place {
    /// Asks with the plugins, which may name another address or cookie; without them when they
    /// stop WordPress, so that a person can still sign in and repair it.
    async fn ask_loaded(&self, request: &Value) -> Result<Value> {
        match self.ask(With::Plugins, request).await {
            Err(e) if e.code == ErrorCode::PreconditionFailed => {
                self.ask(With::CoreOnly, request).await
            }
            answered => answered,
        }
    }

    /// Whether WordPress loads with its plugins and theme, for visitors and for its dashboard.
    async fn loads(&self) -> Result<()> {
        for context in ["cli", "admin"] {
            let context = format!("--context={context}");
            let words = ["eval", "echo 'loaded';", &context];
            let printed = self.wp(With::Plugins, SHORT_SECS, &words, b"").await?;
            if !printed.ends_with("loaded") {
                return Err(unchanged(
                    ErrorCode::PreconditionFailed,
                    "WordPress did not answer: a plugin, the theme or its settings stop it",
                    "wordpress_silent",
                ));
            }
        }
        Ok(())
    }

    /// The status of the front page as this server serves it; `None` when it cannot be asked.
    async fn front_page(&self, home_url: &str) -> Option<u16> {
        let url = url::Url::parse(home_url).ok()?;
        if !matches!(url.scheme(), "http" | "https") || url.port().is_some() {
            return None;
        }
        let argv = [
            crate::transfer_source::CURL,
            "-q",
            "--silent",
            "--globoff",
            "--insecure",
            "--noproxy",
            "*",
            "--proto",
            "=http,https",
            "--connect-to",
            "::127.0.0.1:",
            "--max-time",
            "30",
            "--output",
            "/dev/null",
            "--write-out",
            "%{http_code}",
            "--",
            // Past the page cache, which would still show the page of before.
            &format!("{url}?xpanel-check={}", uuid::Uuid::new_v4().simple()),
        ]
        .map(str::to_owned);
        let done = LinuxHostExecutor::with_limits(35_000, 4096)
            .run_command(&argv)
            .await
            .ok()?;
        done.stdout.trim().parse().ok().filter(|status| *status > 0)
    }

    /// The part of the site an update replaces, and what of it stays.
    fn replaced(&self, change: &Change, found: &Value) -> Result<(Vec<String>, Vec<String>)> {
        let home = format!("{}/", self.acc.account.home);
        let elsewhere = || {
            unchanged(
                ErrorCode::PreconditionFailed,
                "the plugins or themes of this site lie outside the account, so they cannot be updated here",
                "wordpress_outside",
            )
        };
        let inside = |folder: &Value| -> Result<String> {
            folder
                .as_str()
                .and_then(|f| f.strip_prefix(&home))
                .filter(|f| !f.is_empty() && !f.split('/').any(|p| matches!(p, "" | "." | "..")))
                .map(str::to_owned)
                .ok_or_else(elsewhere)
        };
        let content = inside(&found["contentFolder"])?;
        match change {
            Change::Update { part, slugs } => {
                let folder = match part {
                    Part::Plugin => inside(&found["pluginFolder"])?,
                    Part::Theme => format!("{content}/themes"),
                };
                // A plugin of one file lies beside the folders: then the whole folder is kept.
                let whole = slugs
                    .iter()
                    .any(|s| !Path::new(&format!("{home}{folder}/{s}")).is_dir());
                Ok(if whole {
                    (vec![folder], Vec::new())
                } else {
                    (
                        slugs.iter().map(|s| format!("{folder}/{s}")).collect(),
                        Vec::new(),
                    )
                })
            }
            _ => {
                let mut spared = self.spared.clone();
                spared.push(content);
                Ok((vec![self.folder.clone()], spared))
            }
        }
    }

    async fn apply(&self, change: &Change) -> Result<Value> {
        use With::CoreOnly;
        let short = |words: Vec<&str>| {
            let words: Vec<String> = words.into_iter().map(str::to_owned).collect();
            async move {
                let words: Vec<&str> = words.iter().map(String::as_str).collect();
                self.wp(CoreOnly, SHORT_SECS, &words, b"")
                    .await
                    .map(|_| json!({}))
            }
        };
        match change {
            Change::UpdateCore => {
                self.wp(CoreOnly, LONG_SECS, &["core", "update"], b"")
                    .await?;
                self.wp(CoreOnly, LONG_SECS, &["core", "update-db"], b"")
                    .await?;
            }
            Change::Update { part, slugs } => {
                let mut words = vec![part.word(), "update"];
                words.extend(slugs.iter().map(String::as_str));
                self.wp(CoreOnly, LONG_SECS, &words, b"").await?;
            }
            Change::Install {
                part,
                slug,
                activate,
            } => {
                let mut words = vec![part.word(), "install", slug];
                if *activate {
                    words.push("--activate");
                }
                // With the others loaded, so that one that does not go with them says so now.
                self.wp(With::Plugins, SHORT_SECS, &words, b"").await?;
            }
            Change::Activate { part, slug } => {
                let words = [part.word(), "activate", slug.as_str()];
                self.wp(With::Plugins, SHORT_SECS, &words, b"").await?;
                if let Err(e) = self.loads().await {
                    if *part == Part::Plugin {
                        short(vec!["plugin", "deactivate", slug]).await?;
                    }
                    return Err(e);
                }
            }
            Change::Deactivate { slug } => {
                return short(vec!["plugin", "deactivate", slug]).await;
            }
            Change::Delete { part, slug } => {
                return short(vec![part.word(), "delete", slug]).await;
            }
            Change::AutoUpdate {
                part,
                slug,
                enabled,
            } => {
                // WP-CLI refuses to switch what stands as asked already.
                let asked = ["auto-updates", "status", slug, "--field=status"];
                let words = [&[part.word()][..], &asked].concat();
                let stands = self.wp(CoreOnly, SHORT_SECS, &words, b"").await?;
                if (stands.trim() == "enabled") == *enabled {
                    return Ok(json!({}));
                }
                let switch = if *enabled { "enable" } else { "disable" };
                return short(vec![part.word(), "auto-updates", switch, slug]).await;
            }
            Change::CheckFiles => return self.check_files().await,
            Change::PageCache { enabled } => {
                let code = enabled.then_some(PAGE_CACHE_PLUGIN);
                return self
                    .ask(CoreOnly, &json!({ "op": "page-cache", "code": code }))
                    .await;
            }
            Change::ObjectCache { enabled: true } => self.keep_objects().await?,
            Change::ObjectCache { enabled: false } => self.drop_objects().await?,
            Change::CreateUser {
                login,
                email,
                password,
                role,
            } => {
                let request = json!({ "op": "user-create", "login": login, "email": email, "password": password, "role": role });
                return self.ask(CoreOnly, &request).await;
            }
            Change::SetPassword { id, password } => {
                let request = json!({ "op": "user-password", "id": id, "password": password });
                return self.ask(CoreOnly, &request).await;
            }
            Change::SetRole { id, role } => {
                let request = json!({ "op": "user-role", "id": id, "role": role });
                return self.ask(CoreOnly, &request).await;
            }
            Change::DeleteUser { id, content_to } => {
                let request = json!({ "op": "user-delete", "id": id, "contentTo": content_to });
                return self.ask(CoreOnly, &request).await;
            }
        }
        Ok(json!({}))
    }

    /// Connects the site to the account's own Redis, and takes the connection away again when the
    /// site does not load with it.
    async fn keep_objects(&self) -> Result<()> {
        let found = self
            .ask(With::CoreOnly, &json!({ "op": "look", "refresh": false }))
            .await?;
        match found["objectCache"].as_str() {
            Some(REDIS_DROP_IN) | None => {}
            Some(_) => {
                return Err(unchanged(
                    ErrorCode::Conflict,
                    "another plugin keeps the object cache of this site; switch it off there first",
                    "object_cache_taken",
                ));
            }
        }
        fetched(REDIS_PLUGIN).await?;
        let connected = async {
            let socket = cache_socket(&self.acc.account.home, CacheService::Redis);
            // The name of the database and the start of its tables are the site's own: a copy of
            // the site, which has another database, never reads what this one keeps.
            for (name, value, raw) in [
                ("WP_REDIS_SCHEME", "unix", false),
                ("WP_REDIS_PATH", socket.as_str(), false),
                ("WP_REDIS_PREFIX", "DB_NAME . $table_prefix", true),
                ("WP_REDIS_SELECTIVE_FLUSH", "true", true),
            ] {
                let mut words = vec!["config", "set", name, value, "--type=constant"];
                words.extend(raw.then_some("--raw"));
                self.wp(With::CoreOnly, SHORT_SECS, &words, b"").await?;
            }
            // One the site has already stays in its version; WP-CLI refuses to install it twice.
            let there = ["plugin", "is-installed", "redis-cache"];
            if (self.wp(With::CoreOnly, SHORT_SECS, &there, b"").await).is_err() {
                let install = ["plugin", "install", REDIS_PLUGIN];
                self.wp(With::CoreOnly, SHORT_SECS, &install, b"").await?;
            }
            let activate = ["plugin", "activate", "redis-cache"];
            self.wp(With::CoreOnly, SHORT_SECS, &activate, b"").await?;
            self.wp(With::Plugins, SHORT_SECS, &["redis", "enable"], b"")
                .await?;
            self.loads().await
        }
        .await;
        if let Err(failed) = connected {
            self.drop_objects().await?;
            return Err(failed);
        }
        Ok(())
    }

    /// The site keeps its objects in its database alone again.
    async fn drop_objects(&self) -> Result<()> {
        let done = self
            .ask(
                With::CoreOnly,
                &json!({ "op": "object-cache-off", "name": REDIS_DROP_IN }),
            )
            .await?;
        if done["installed"] == true {
            let words = ["plugin", "deactivate", "redis-cache"];
            self.wp(With::CoreOnly, SHORT_SECS, &words, b"").await?;
        }
        for name in [
            "WP_REDIS_SCHEME",
            "WP_REDIS_PATH",
            "WP_REDIS_PREFIX",
            "WP_REDIS_SELECTIVE_FLUSH",
        ] {
            // One that is not there is as good as taken away.
            let words = ["config", "delete", name, "--type=constant"];
            let _ = self.wp(With::CoreOnly, SHORT_SECS, &words, b"").await;
        }
        Ok(())
    }

    /// Files that differ from what the makers published, or that are not theirs.
    async fn check_files(&self) -> Result<Value> {
        let executor =
            LinuxHostExecutor::with_limits((u64::from(SHORT_SECS) + 5) * 1000, MAX_ANSWER_BYTES);
        let mut files: Vec<String> = Vec::new();
        let mut unknown: Vec<String> = Vec::new();
        for words in [
            &["core", "verify-checksums"][..],
            &["plugin", "verify-checksums", "--all", "--format=json"][..],
        ] {
            // It ends with an error when a file differs; what differs is in its warnings.
            let argv = self.argv(With::CoreOnly, SHORT_SECS, words)?;
            let done = executor.run_command_input(&argv, None, Some(b"")).await?;
            let (differ, none) = read_checks(&done.stdout, &done.stderr);
            if !done.ok && differ.is_empty() && none.is_empty() {
                return Err(refused(&done.stderr));
            }
            files.extend(differ);
            unknown.extend(none);
        }
        files.sort();
        files.dedup();
        let count = files.len();
        files.truncate(MAX_NAMED);
        Ok(json!({ "differ": files, "differCount": count, "unchecked": unknown }))
    }
}

/// The files WP-CLI's checks name, and the plugins their makers published no digests of.
fn read_checks(stdout: &str, stderr: &str) -> (Vec<String>, Vec<String>) {
    let (mut files, mut unknown) = (Vec::new(), Vec::new());
    for line in stderr.lines() {
        let Some(line) = line.trim().strip_prefix("Warning: ") else {
            continue;
        };
        if let Some(rest) = line.strip_prefix("Could not retrieve the checksums for ") {
            let name = rest.split_once("plugin ").map_or(rest, |(_, name)| name);
            let name: String = name.split([',', ' ']).next().unwrap_or(name).to_owned();
            unknown.push(name);
        } else if let Some((_, file)) = line.strip_prefix("File ").and_then(|l| l.split_once(": "))
        {
            files.push(file.chars().filter(|c| !c.is_control()).take(300).collect());
        }
    }
    // The check of plugins answers with a list; that of WordPress itself prints nothing.
    let listed: Vec<Value> = serde_json::from_str(stdout.trim()).unwrap_or_default();
    files.extend(listed.iter().filter_map(|one| {
        let (plugin, file) = (one["plugin_name"].as_str()?, one["file"].as_str()?);
        Some(format!("wp-content/plugins/{plugin}/{file}"))
    }));
    (files, unknown)
}

/// An update with its way back.
async fn update(
    state: &AgentAppState,
    place: &Place,
    disk: Limit,
    change: &Change,
) -> Result<Value> {
    job_progress::phase("verifying");
    ready().await?;
    let found = place
        .ask(With::CoreOnly, &json!({ "op": "look", "refresh": true }))
        .await?;
    let acc = &place.acc;
    let user = Some(acc.account.username.as_str());
    let executor = LinuxHostExecutor::with_limits(u64::from(LONG_SECS) * 1000, 1024 * 1024);
    // A site that does not load is updated all the same: that may be its repair.
    let loaded = place.loads().await.is_ok();
    let home_url = found["homeUrl"].as_str().unwrap_or_default();
    let before = place.front_page(home_url).await;

    job_progress::phase("recovery");
    let (folders, spared) = place.replaced(change, &found)?;
    let site = SiteFiles {
        home: &acc.account.home,
        user,
        uid: acc.account.uid,
        folders: &folders,
        spared: &spared,
    };
    site.check_can_empty(&executor).await?;
    let unmeasured = || {
        unchanged(
            ErrorCode::PreconditionFailed,
            "the size of the files to replace could not be measured, so nothing was changed",
            "size_unmeasured",
        )
    };
    let all = bytes_of(&executor, &acc.account.home, user, &folders)
        .await
        .ok_or_else(unmeasured)?;
    let stays = bytes_of(&executor, &acc.account.home, user, &spared)
        .await
        .ok_or_else(unmeasured)?;
    let bytes = all.saturating_sub(stays);
    let left = remaining(&executor, acc, disk).await;
    if left.is_some_and(|left| left < i64::try_from(bytes).unwrap_or(i64::MAX)) {
        return Err(unchanged(
            ErrorCode::LimitExceeded,
            "the update needs more room than the account plan has left",
            "quota_exceeded",
        ));
    }
    let owned = state.store.list_databases(&acc.account.id)?;
    let databases: Vec<(String, String)> = own_databases(&owned, acc)
        .into_iter()
        .filter(|(name, _)| found["database"] == name.as_str())
        .collect();
    let (dir, copy) = recovery::make(
        &executor,
        &state.backup_root,
        acc,
        Some((site, bytes)),
        &databases,
    )
    .await?;

    job_progress::phase("updating");
    let done = async {
        place.apply(change).await?;
        job_progress::phase("site-check");
        if loaded {
            place.loads().await?;
        }
        let after = place.front_page(home_url).await;
        if before.is_some_and(|status| status < 500) && after.is_none_or(|status| status >= 500) {
            return Err(unchanged(
                ErrorCode::PreconditionFailed,
                "the front page of the site stopped answering",
                "wordpress_page_failed",
            ));
        }
        Ok(())
    }
    .await;
    let Err(failed) = done else {
        recovery::discard(&dir);
        return Ok(json!({ "updated": change.subject(), "databaseKept": !databases.is_empty() }));
    };
    let id = copy.id.clone();
    let back = recovery::recover(&executor, acc, user, &owned, &dir, copy).await;
    if back.is_ok() {
        // The object cache still holds what the update wrote into the database that is gone.
        let _ = (place.ask(With::CoreOnly, &json!({ "op": "copied", "shown": null }))).await;
    }
    let (message, changed) = match back {
        Ok(_) => (
            format!("the update was taken back: {}", failed.message),
            json!(false),
        ),
        Err(worse) => (
            format!(
                "the update failed: {}; the site could not be put back whole: {}",
                failed.message, worse.message
            ),
            json!(true),
        ),
    };
    Err(xpanel_err_detail(
        ErrorCode::PreconditionFailed,
        message,
        &[
            ("stateChanged", changed.clone()),
            ("reason", json!("wordpress_update_failed")),
            (
                "recoveryId",
                if changed == json!(true) {
                    json!(id)
                } else {
                    Value::Null
                },
            ),
        ],
    ))
}

/// Switches the account's own Redis on when it is off, with the memory it had or 64 MB.
async fn own_redis(state: &AgentAppState, acc: &AccountRecord, actor: &str) -> Result<()> {
    let registry = read_registry(state.store.root_dir(), &acc.account.username)?;
    let had = registry.cache.get(&CacheService::Redis);
    if had.is_none_or(|redis| !redis.enabled) {
        let body = json!({
            "op": "cache.save",
            "expectedRevision": revision(&registry),
            "service": "redis",
            "enabled": true,
            "memoryMb": had.map_or(64, |redis| redis.memory_mb),
        });
        mutate(state, acc, actor, &body, false).await?;
    }
    let socket = cache_socket(&acc.account.home, CacheService::Redis);
    for _ in 0..50 {
        if Path::new(&socket).exists() {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    Err(xpanel_err_detail(
        ErrorCode::ServiceUnavailable,
        "the Redis of the account did not start; look at it under Caches",
        &[("reason", json!("redis_not_started"))],
    ))
}

/// The WordPress sites in the folder of the site `id` that were set up, each ready to be asked.
async fn set_up(state: &AgentAppState, acc: &AccountRecord, id: &str) -> Result<Vec<Place>> {
    let found = list(state, acc).await?;
    let sites = found["sites"].as_array().into_iter().flatten();
    let places: Vec<Place> = sites
        .filter(|s| s["domainId"] == id && s["configured"] == true)
        .map(|s| {
            place(
                state,
                acc.clone(),
                id,
                s["path"].as_str().unwrap_or_default(),
            )
        })
        .collect::<Result<_>>()?;
    if !places.is_empty() {
        ready().await?;
    }
    Ok(places)
}

/// Whether each WordPress of the site is shown to search engines, by its folder.
pub async fn shown_to_search(
    state: &AgentAppState,
    acc: &AccountRecord,
    id: &str,
) -> Result<BTreeMap<String, Value>> {
    let mut shown = BTreeMap::new();
    for place in set_up(state, acc, id).await? {
        let answer = place.ask(With::CoreOnly, &json!({ "op": "shown" })).await?;
        shown.insert(place.folder, answer["shown"].clone());
    }
    Ok(shown)
}

/// What a site needs whose database came from another one, before anyone opens it: what the object
/// cache held of the old database goes, and search engines pass by a staging copy. A live site
/// that takes its copy's database stays shown as it was (`shown`).
pub async fn after_copy(
    state: &AgentAppState,
    acc: &AccountRecord,
    id: &str,
    staging: bool,
    shown: &BTreeMap<String, Value>,
) -> Result<()> {
    for place in set_up(state, acc, id).await? {
        let shown = if staging {
            Some(json!("0"))
        } else {
            shown.get(&place.folder).cloned()
        };
        let request = json!({ "op": "copied", "shown": shown });
        place.ask(With::CoreOnly, &request).await?;
    }
    Ok(())
}

async fn audit(
    state: &AgentAppState,
    caller: &AgentCallerIdentity,
    place: &Place,
    change: &Change,
    result: &Result<Value>,
) {
    let mut detail = BTreeMap::from([
        ("site".to_owned(), json!(place.domain.name)),
        ("change".to_owned(), json!(change.action())),
        ("subject".to_owned(), json!(change.subject())),
    ]);
    if let Err(e) = result {
        detail.insert("code".to_owned(), json!(e.code));
        detail.insert("reason".to_owned(), json!(e.detail.get("reason")));
    }
    let _ = state
        .db
        .append_audit(NewAuditEntry {
            actor: caller.actor.clone(),
            action: "account.wordpress".to_owned(),
            target: format!("account:{}", place.acc.account.username),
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
}

/// `POST /accounts/{u}/wordpress/{domain}`: makes a change and answers it, or the job of an update.
pub async fn change(
    state: Arc<AgentAppState>,
    acc: AccountRecord,
    caller: AgentCallerIdentity,
    disk: Limit,
    id: &str,
    request: Request,
) -> Result<Value> {
    let Request { path, change } = request;
    change.check()?;
    let place = place(&state, acc, id, &path)?;
    if !change.replaces_code() {
        ready().await?;
        let result = async {
            if change == (Change::ObjectCache { enabled: true }) {
                own_redis(&state, &place.acc, &caller.actor).await?;
            }
            place.apply(&change).await
        }
        .await;
        if change == (Change::PageCache { enabled: false }) {
            crate::page_cache::drop_all(&state.store, &place.acc.account.id).await;
        }
        if change != Change::CheckFiles {
            audit(&state, &caller, &place, &change, &result).await;
        }
        return result;
    }
    // One at a time with the account's backups and restores, which read and write the same folders.
    let slot = hold(&place.acc.account.username)?;
    let site = if path.is_empty() {
        place.domain.name.clone()
    } else {
        format!("{}/{path}", place.domain.name)
    };
    let spec = job_progress::JobSpec {
        kind: "application.wordpress",
        account_id: Some(place.acc.account.id.clone()),
        actor: caller.actor.clone(),
        summary: format!("Update WordPress of {site}"),
        steps: &["verifying", "recovery", "updating", "site-check"],
        cancellable: false,
    };
    let tracked = state.backups.tracked();
    let work = async move {
        let _slot = slot;
        let result = update(&state, &place, disk, &change).await;
        crate::page_cache::drop_all(&state.store, &place.acc.account.id).await;
        audit(&state, &caller, &place, &change, &result).await;
        result
    };
    let job = tracked.start(spec, work).await?;
    Ok(json!({ "job": job }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(change: Value) -> Result<Change> {
        let change: Change = serde_json::from_value(change)
            .map_err(|e| unchanged(ErrorCode::Validation, e.to_string(), "shape"))?;
        change.check().map(|()| change)
    }

    #[test]
    fn a_change_takes_only_what_it_needs() {
        for good in [
            json!({ "action": "update-core" }),
            json!({ "action": "update", "part": "plugin", "slugs": ["akismet", "woo_Commerce.2"] }),
            json!({ "action": "install", "part": "theme", "slug": "twentytwentysix", "activate": true }),
            json!({ "action": "delete-user", "id": 3, "contentTo": 1 }),
            json!({ "action": "set-password", "id": 3, "password": "twelve chars or more" }),
        ] {
            assert!(read(good.clone()).is_ok(), "{good}");
        }
        for bad in [
            json!({ "action": "update", "part": "plugin", "slugs": [] }),
            json!({ "action": "install", "part": "plugin", "slug": "--exec=x", "activate": false }),
            json!({ "action": "install", "part": "plugin", "slug": "https://a.example/x.zip", "activate": false }),
            json!({ "action": "delete", "part": "plugin", "slug": "../themes" }),
            json!({ "action": "deactivate", "slug": "akismet", "extra": 1 }),
            json!({ "action": "set-password", "id": 3, "password": "short" }),
            json!({ "action": "set-password", "id": 3, "password": " twelve chars or more" }),
            json!({ "action": "create-user", "login": "a\nb", "email": "a@b.example", "password": "twelve chars or more", "role": "editor" }),
            json!({ "action": "eval" }),
        ] {
            assert!(read(bad.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_web_addresses_of_the_site_reach_the_panel() {
        let answer = web_addresses(json!({
            "homeUrl": "javascript:alert(1)", "adminUrl": "https://a.example/wp-admin/", "title": "x:y",
        }));
        assert_eq!(
            answer,
            json!({ "homeUrl": "", "adminUrl": "https://a.example/wp-admin/", "title": "x:y" })
        );
        for (given, kept) in [
            (json!("http://a.example/"), "http://a.example/"),
            (json!("data:text/html,x"), ""),
            (json!("/wp-admin/"), ""),
            (json!(["https://a.example/"]), ""),
        ] {
            assert_eq!(web_addresses(json!({ "to": given }))["to"], kept);
        }
    }

    #[test]
    fn a_password_stays_out_of_the_code_and_of_the_audit_log() {
        let request = json!({ "password": "it's '; a <?php secret" });
        let code = inside("m", &request);
        assert!(!code.contains("secret"));
        assert_eq!(code.matches("<?php").count(), 1);
        let change =
            read(json!({ "action": "set-password", "id": 3, "password": "twelve chars or more" }));
        assert_eq!(change.unwrap().subject().as_deref(), Some("3"));
    }

    #[test]
    fn says_why_wordpress_refused() {
        let said = refused("Warning: slow\nError: Could not create directory.\n");
        assert_eq!(
            said.message,
            "WordPress refused: Could not create directory."
        );
        let said = refused(
            "Error: There has been a critical error on this website.\n\nsyntax error, unexpected end of file\n\nThis error may\n",
        );
        assert_eq!(
            said.message,
            "WordPress refused: syntax error, unexpected end of file"
        );
        let said = refused("PHP Fatal error:  Uncaught Error: x in /home/a/y.php:3\n");
        assert_eq!(
            said.message,
            "WordPress refused: Uncaught Error: x in /home/a/y.php:3"
        );
    }

    #[test]
    fn reads_which_files_differ_from_those_published() {
        let (files, unknown) = read_checks(
            r#"[{"plugin_name":"akismet","file":"class.php","message":"Checksum does not match"}]"#,
            "Warning: File doesn't verify against checksum: wp-login.php\n\
             Warning: File should not exist: wp-includes/x.php\n\
             Warning: Could not retrieve the checksums for version 1.0 of plugin own-shop, skipping.\n\
             Error: WordPress installation doesn't verify against checksums.\n",
        );
        assert_eq!(
            files,
            [
                "wp-login.php",
                "wp-includes/x.php",
                "wp-content/plugins/akismet/class.php"
            ]
        );
        assert_eq!(unknown, ["own-shop"]);
    }
}
