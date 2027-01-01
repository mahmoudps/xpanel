//! The Composer workspace, root's for every site (`/host/composer`) and an account's for its own
//! (`/accounts/{username}/composer`): the saved PHP sites, the Composer binary, one project's
//! manifest, lock and installed packages, and reviewed `install`/`update` jobs.
//!
//! Composer runs as the site's account, in its slice and sandbox, like the account's own shell
//! would: root never runs it, project scripts and plugins stay off unless the request asks for
//! them, and the job log is the live output. Every file is read through the confined account file helper. A job is done only when
//! `vendor/` and `composer.lock` exist afterwards.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use axum::http::StatusCode;
use regex::Regex;
use serde_json::{Value, json};
use xpanel_core::protocol::AccountFileRequest;
use xpanel_core::{
    AccountStatus, ErrorCode, Limit, OsFamily, Result, SiteType, StoredMessage, XpanelError,
};

use crate::account_software::{AccountRun, account_command, list_dir, read_text};
use crate::crypto_util::sha256_hex;
use crate::error::{host_gated, xpanel_err_detail};
use crate::host_jobs::{JobPlan, JobStep};
use crate::ports::{AccountRecord, DomainRecord, now_iso_millis_utc};
use crate::routes::AgentAppState;

const COMPOSER: &str = "/usr/bin/composer";
const RUN_SECS: u32 = 600;
const MIRROR_SECS: u32 = 60;
const MAX_DOCUMENT: usize = 1024 * 1024;

fn unchanged(code: ErrorCode, message: &str) -> XpanelError {
    xpanel_err_detail(code, message, &[("stateChanged", json!(false))])
}

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("static regex"))
}

fn is_uuid(v: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    re(
        &RE,
        r"^[0-9a-f]{8}-[0-9a-f]{4}-[1-8][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$",
    )
    .is_match(v)
}

fn is_hash(v: &str) -> bool {
    v.len() == 64
        && v.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn is_mirror(v: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    re(
        &RE,
        r"^https://[A-Za-z0-9.-]{1,253}(?::[0-9]{1,5})?(?:/[A-Za-z0-9._~/-]{0,200})?$",
    )
    .is_match(v)
}

fn is_package_name(v: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    v.len() <= 200
        && re(
            &RE,
            r"^[a-z0-9](?:[a-z0-9_.-]*[a-z0-9])?/[a-z0-9](?:[a-z0-9_.-]*[a-z0-9])?$",
        )
        .is_match(v)
}

fn is_safe_version(v: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    re(&RE, r"^[A-Za-z0-9.+_~^*<>=!|, /:-]{1,128}$").is_match(v) && !v.contains("://")
}

fn is_platform_requirement(v: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    re(
        &RE,
        r"^(?:php(?:-64bit|-ipv6|-zts|-debug)?|(?:ext|lib)-[a-z0-9_.-]+|composer(?:-plugin-api|-runtime-api)?)$",
    )
    .is_match(v)
}

// ---------------------------------------------------------------- documents

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PackageRow {
    pub requirement: Option<String>,
    pub locked: Option<String>,
    pub installed: Option<String>,
    pub development: bool,
}

/// Composer documents are data only: no config, repositories, URLs, scripts or credentials are
/// returned. `None` means the documents are not valid Composer data.
pub fn parse_documents(
    manifest: &str,
    lock: Option<&str>,
    installed: Option<&str>,
) -> Option<BTreeMap<String, PackageRow>> {
    let decode = |text: &str| -> Option<Value> {
        (text.len() <= MAX_DOCUMENT)
            .then(|| serde_json::from_str(text).ok())
            .flatten()
    };
    let manifest = decode(manifest)?;
    let manifest = manifest.as_object()?;
    let mut rows: BTreeMap<String, PackageRow> = BTreeMap::new();
    let mut required = std::collections::BTreeSet::new();
    for key in ["require", "require-dev"] {
        let Some(deps) = manifest.get(key) else {
            continue;
        };
        let deps = deps.as_object().filter(|d| d.len() <= 1000)?;
        for (name, requirement) in deps {
            let requirement = requirement.as_str().filter(|r| is_safe_version(r))?;
            if !required.insert(name.clone()) {
                return None;
            }
            if !is_package_name(name) {
                if is_platform_requirement(name) {
                    continue;
                }
                return None;
            }
            let row = rows.entry(name.clone()).or_default();
            row.requirement = Some(requirement.to_owned());
            row.development = key == "require-dev";
        }
    }
    let mut packages = |items: &Value,
                        installed_list: bool,
                        dev: bool,
                        seen: &mut std::collections::BTreeSet<String>|
     -> Option<()> {
        let items = items.as_array().filter(|l| l.len() <= 1000)?;
        for raw in items {
            let name = raw["name"].as_str().filter(|n| is_package_name(n))?;
            let version = raw["version"].as_str().filter(|v| is_safe_version(v))?;
            if !seen.insert(name.to_owned()) {
                return None;
            }
            let row = rows.entry(name.to_owned()).or_default();
            if installed_list {
                row.installed = Some(version.to_owned());
            } else {
                row.locked = Some(version.to_owned());
            }
            row.development |= dev;
        }
        Some(())
    };
    if let Some(lock) = lock {
        let lock = decode(lock)?;
        let obj = lock.as_object()?;
        let mut seen = std::collections::BTreeSet::new();
        packages(obj.get("packages")?, false, false, &mut seen)?;
        packages(obj.get("packages-dev")?, false, true, &mut seen)?;
    }
    // installed.json: the Composer 1 list or the Composer 2 `{ packages: [...] }` form.
    if let Some(installed) = installed {
        let installed = decode(installed)?;
        let list = if installed.is_array() {
            installed
        } else {
            installed.get("packages")?.clone()
        };
        packages(&list, true, false, &mut std::collections::BTreeSet::new())?;
    }
    (rows.len() <= 1000).then_some(rows)
}

fn package_rows(rows: &BTreeMap<String, PackageRow>) -> Vec<Value> {
    rows.iter()
        .map(|(name, r)| {
            json!({
                "name": name,
                "requirement": r.requirement,
                "locked": r.locked,
                "installed": r.installed,
                "development": r.development,
            })
        })
        .collect()
}

// ---------------------------------------------------------------- targets

/// The project directory of an active PHP site, relative to its account home.
fn project_dir(acc: &AccountRecord, domain: &DomainRecord) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let home =
        xpanel_core::validation::validate_home(&acc.account.home, Some(&acc.account.username))
            .ok()?;
    let ok = acc.account.status == AccountStatus::Active
        && domain.account_id == acc.account.id
        && !domain.suspended
        && domain.site_type == SiteType::Php
        && domain.php.is_some()
        && re(
            &RE,
            r"^/home[1-9]?[0-9]?/[a-z][a-z0-9]{0,15}/(?:[A-Za-z0-9._-]+/)*[A-Za-z0-9._-]+$",
        )
        .is_match(&domain.doc_root)
        && !domain.doc_root.split('/').any(|p| p == "." || p == "..");
    let rel = domain.doc_root.strip_prefix(&format!("{home}/"))?;
    ok.then(|| rel.to_owned())
}

struct Target {
    acc: AccountRecord,
    domain: DomainRecord,
    dir: String,
}

/// The sites of `owner`, or of every account.
fn targets(state: &AgentAppState, owner: Option<&str>) -> Result<Vec<Target>> {
    let store = state.store.live();
    let accounts: BTreeMap<String, AccountRecord> = store
        .list_account_records()?
        .into_iter()
        .filter(|a| owner.is_none_or(|o| a.account.username == o))
        .map(|a| (a.account.id.clone(), a))
        .collect();
    let mut out = Vec::new();
    for domain in store.list_domains(None)?.into_iter().take(1000) {
        let Some(acc) = accounts.get(&domain.account_id) else {
            continue;
        };
        if let Some(dir) = project_dir(acc, &domain) {
            out.push(Target {
                acc: acc.clone(),
                domain,
                dir,
            });
        }
    }
    Ok(out)
}

fn php_version(t: &Target) -> String {
    t.domain
        .php
        .as_ref()
        .map(|p| p.version.clone())
        .unwrap_or_default()
}

// ---------------------------------------------------------------- the workspace

/// Composer needs `phar`, `iconv`, `mbstring` and `openssl`, which are shared modules that `php.ini`
/// loads on some systems, so it is read here; as `nobody`, so that nothing in it runs as root.
fn version_argv() -> Vec<String> {
    [
        "/usr/sbin/runuser",
        "-u",
        "nobody",
        "--",
        "/usr/bin/php",
        COMPOSER,
        "--no-plugins",
        "--no-scripts",
        "--no-interaction",
        "--no-ansi",
        "--version",
    ]
    .map(str::to_owned)
    .to_vec()
}

async fn composer_version(state: &AgentAppState) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    if !Path::new(COMPOSER).exists() || !Path::new("/usr/bin/php").exists() {
        return None;
    }
    let out = state.executor.run_command(&version_argv()).await.ok()?;
    if !out.ok || out.stdout.len() > 1024 {
        return None;
    }
    re(&RE, r"^Composer (?:version )?([0-9]+\.[0-9]+\.[0-9]+(?:[-+][A-Za-z0-9.-]+)?)(?: [0-9]{4}-[0-9]{2}-[0-9]{2} [0-9]{2}:[0-9]{2}:[0-9]{2})?\r?\n?$")
        .captures(&out.stdout)
        .map(|c| c[1].to_owned())
}

fn project_view(selector: &str, state: &str, reason: Option<&str>) -> Value {
    json!({
        "selector": selector, "state": state, "reason": reason,
        "manifest": false, "lock": false, "vendor": false, "lockMatch": false,
        "lockFreshness": "not-verified", "packages": [],
    })
}

/// Frameworks serve a folder below the project (`public`): without a `composer.json` in the
/// document root, the project is the folder above that has one.
fn folder_above(dir: &str) -> Option<&str> {
    dir.rsplit_once('/').map(|(above, _)| above)
}

/// The project folder of the site and its manifest.
async fn project(state: &AgentAppState, t: &Target) -> Result<(String, Option<String>)> {
    for dir in [Some(t.dir.as_str()), folder_above(&t.dir)]
        .into_iter()
        .flatten()
    {
        if let Some(manifest) = read_text(state, &t.acc, &format!("{dir}/composer.json")).await? {
            return Ok((dir.to_owned(), Some(manifest)));
        }
    }
    Ok((t.dir.clone(), None))
}

/// One project's documents, read as the account. Flags are booleans, as the workspace page reads
/// them; `state` and `reason` say why a flag is false.
async fn inspect(state: &AgentAppState, t: &Target) -> Value {
    let selector = t.domain.id.as_str();
    let read = |name: String| async move { read_text(state, &t.acc, &name).await };
    let (dir, manifest) = match project(state, t).await {
        Ok((dir, Some(m))) => (dir, m),
        Ok((_, None)) => {
            return project_view(selector, "missing", Some("composer-json-missing"));
        }
        Err(_) => return project_view(selector, "unavailable", Some("project-read-unavailable")),
    };
    let documents = async {
        let lock = read(format!("{dir}/composer.lock")).await?;
        let installed = read(format!("{dir}/vendor/composer/installed.json")).await?;
        let vendor = list_dir(state, &t.acc, &dir)
            .await?
            .iter()
            .any(|(n, d)| n == "vendor" && *d);
        Ok::<_, XpanelError>((lock, installed, vendor))
    };
    let Ok((lock, installed, vendor)) = documents.await else {
        return project_view(selector, "unavailable", Some("project-read-unavailable"));
    };
    let Some(rows) = parse_documents(&manifest, lock.as_deref(), installed.as_deref()) else {
        return project_view(selector, "unavailable", Some("invalid-project-data"));
    };
    let locked: Vec<_> = rows.values().filter(|r| r.locked.is_some()).collect();
    let present = rows.values().filter(|r| r.installed.is_some()).count();
    let matches = lock.is_some()
        && installed.is_some()
        && locked.len() == present
        && locked.iter().all(|r| r.locked == r.installed);
    json!({
        "selector": selector, "state": "read", "reason": null,
        "directory": format!("{}/{dir}", t.acc.account.home),
        "manifest": true, "lock": lock.is_some(), "vendor": vendor && installed.is_some(),
        "lockMatch": matches, "lockFreshness": "not-verified", "packages": package_rows(&rows),
    })
}

/// `GET /host/composer[?domainId=<id>]`, and the same of one account.
pub async fn workspace(
    state: &AgentAppState,
    owner: Option<&str>,
    query: Option<&str>,
) -> Result<Value> {
    static SELECTOR: OnceLock<Regex> = OnceLock::new();
    let selector = match query.filter(|q| !q.is_empty()) {
        None => None,
        Some(q) => Some(
            q.strip_prefix("domainId=")
                .filter(|s| re(&SELECTOR, r"^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$").is_match(s))
                .ok_or_else(|| {
                    unchanged(
                        ErrorCode::Validation,
                        "select one saved site; paths, commands, URLs and additional selectors are not accepted",
                    )
                })?,
        ),
    };
    let mut all = targets(state, owner)?;
    all.sort_by(|a, b| a.domain.name.cmp(&b.domain.name));
    let selected = match selector {
        None => Value::Null,
        Some(id) => {
            let t = all.iter().find(|t| t.domain.id == id).ok_or_else(|| {
                unchanged(
                    ErrorCode::NotFound,
                    "the selected active PHP site is unavailable",
                )
            })?;
            inspect(state, t).await
        }
    };
    let version = composer_version(state).await;
    let runnable = version.is_some() && state.file_runner.is_some();
    let projects: Vec<Value> = all
        .iter()
        .map(|t| {
            json!({
                "selector": t.domain.id, "domain": t.domain.name, "account": t.acc.account.username,
                "directory": t.domain.doc_root, "phpVersion": php_version(t),
            })
        })
        .collect();
    Ok(json!({
        "scope": "saved-site-document-roots",
        "observedAt": now_iso_millis_utc(),
        "binary": {
            "state": if version.is_some() { "read" } else { "unavailable" },
            "executable": COMPOSER,
            "version": version,
        },
        "projects": projects,
        "selected": selected,
        "actions": {
            "install": runnable, "update": runnable, "mirror": runnable,
            "reason": if runnable { Value::Null } else { json!("isolated-composer-runner-unavailable") },
        },
    }))
}

// ---------------------------------------------------------------- jobs

#[derive(Debug, PartialEq, Eq)]
pub struct JobRequest {
    pub action: String,
    pub domain_id: String,
    pub php_version: Option<String>,
    pub mirror: Option<String>,
    pub scripts: bool,
    pub expected_revision: Option<String>,
    pub review_fingerprint: Option<String>,
}

/// Exactly `action`, `domainId`, `phpVersion`, `mirror` (and on apply the reviewed revision and
/// fingerprint); `scripts` lets the project's own scripts and plugins run.
pub fn parse_job_request(body: &Value, apply: bool) -> Result<JobRequest> {
    static VERSION: OnceLock<Regex> = OnceLock::new();
    let invalid = || {
        unchanged(
            ErrorCode::Validation,
            "choose install or update and a saved site",
        )
    };
    let obj = body.as_object().ok_or_else(invalid)?;
    let mut keys = vec!["action", "domainId", "mirror", "phpVersion"];
    if apply {
        keys.extend(["expectedRevision", "reviewFingerprint"]);
    }
    let scripts = match obj.get("scripts") {
        None => false,
        Some(asked) => {
            keys.push("scripts");
            asked.as_bool().ok_or_else(invalid)?
        }
    };
    if obj.len() != keys.len() || keys.iter().any(|k| !obj.contains_key(*k)) {
        return Err(invalid());
    }
    let action = obj["action"]
        .as_str()
        .filter(|a| matches!(*a, "install" | "update"))
        .ok_or_else(invalid)?;
    let domain_id = obj["domainId"]
        .as_str()
        .filter(|d| is_uuid(d))
        .ok_or_else(invalid)?;
    let optional = |v: &Value, ok: &dyn Fn(&str) -> bool| -> Result<Option<String>> {
        match v {
            Value::Null => Ok(None),
            Value::String(s) if ok(s) => Ok(Some(s.clone())),
            _ => Err(invalid()),
        }
    };
    let php_version = optional(&obj["phpVersion"], &|s| {
        re(&VERSION, r"^[5-9]\.[0-9]{1,2}$").is_match(s)
    })?;
    let mirror = optional(&obj["mirror"], &is_mirror)?;
    let hash = |k: &str| -> Result<Option<String>> {
        if !apply {
            return Ok(None);
        }
        obj[k]
            .as_str()
            .filter(|h| is_hash(h))
            .map(|h| Some(h.to_owned()))
            .ok_or_else(invalid)
    };
    Ok(JobRequest {
        action: action.to_owned(),
        domain_id: domain_id.to_owned(),
        php_version,
        mirror,
        scripts,
        expected_revision: hash("expectedRevision")?,
        review_fingerprint: hash("reviewFingerprint")?,
    })
}

pub(crate) fn php_binary(family: OsFamily, version: &str) -> Result<String> {
    let v = xpanel_os::validate::assert_php_version(version)?;
    Ok(match family {
        OsFamily::Debian => format!("/usr/bin/php{v}"),
        OsFamily::Rhel => format!("/opt/remi/php{}/root/usr/bin/php", v.replace('.', "")),
    })
}

/// The Composer commands of one job: the account's global mirror setting (cleared without a
/// mirror, so a job never inherits an old one), then `install` or `update`, with the project's
/// plugins and scripts off unless `scripts`. Both run as the account in the project directory.
pub fn job_argvs(
    acc: &AccountRecord,
    doc_root: &str,
    family: OsFamily,
    php_version: &str,
    action: &str,
    mirror: Option<&str>,
    scripts: bool,
) -> Result<[Vec<String>; 2]> {
    if !matches!(action, "install" | "update") || mirror.is_some_and(|m| !is_mirror(m)) {
        return Err(unchanged(
            ErrorCode::Validation,
            "unsupported Composer command",
        ));
    }
    let php = php_binary(family, php_version)?;
    let home = &acc.account.home;
    let env = vec![
        ("HOME", home.clone()),
        ("COMPOSER_HOME", format!("{home}/.composer")),
        ("COMPOSER_CACHE_DIR", format!("{home}/.composer/cache")),
        ("COMPOSER_ALLOW_SUPERUSER", "0".to_owned()),
    ];
    let run = |max_secs: u32| AccountRun {
        unit: None,
        cwd: Some(doc_root),
        env: env.clone(),
        max_secs,
        properties: &["TasksMax=256"],
        writable_home: true,
    };
    let mut config = vec![
        php.clone(),
        COMPOSER.to_owned(),
        "config".to_owned(),
        "--global".to_owned(),
        "--no-interaction".to_owned(),
        "--no-plugins".to_owned(),
    ];
    match mirror {
        None => config.extend(["--unset".to_owned(), "repos.packagist".to_owned()]),
        Some(m) => config.extend([
            "repos.packagist".to_owned(),
            "composer".to_owned(),
            m.to_owned(),
        ]),
    }
    let mut command = [
        php.as_str(),
        COMPOSER,
        action,
        "--no-interaction",
        "--no-ansi",
        "--prefer-dist",
        "--no-progress",
    ]
    .map(str::to_owned)
    .to_vec();
    if !scripts {
        command.extend(["--no-plugins", "--no-scripts"].map(str::to_owned));
    }
    Ok([
        account_command(acc, &run(MIRROR_SECS), &config)?,
        account_command(acc, &run(RUN_SECS), &command)?,
    ])
}

fn sha_json(v: &Value) -> String {
    sha256_hex(serde_json::to_string(v).unwrap_or_default().as_bytes())
}

/// `POST /host/composer/jobs/{preview|apply}`: preview answers the review; apply checks it is still
/// the reviewed project and queues the job (202). An account runs its own project at once (`run`).
pub async fn job(
    state: &AgentAppState,
    owner: Option<&str>,
    action: &str,
    body: &Value,
    actor: &str,
) -> Result<(StatusCode, Value)> {
    let apply = match (action, owner) {
        ("preview", None) => false,
        ("apply", None) | ("run", Some(_)) => true,
        _ => return Err(unchanged(ErrorCode::NotFound, "action not found")),
    };
    let reviewed = action == "apply";
    let req = parse_job_request(body, reviewed)?;
    let family = state.os.family;
    let t = targets(state, owner)?
        .into_iter()
        .find(|t| t.domain.id == req.domain_id)
        .ok_or_else(|| {
            unchanged(
                ErrorCode::NotFound,
                "the selected Composer site is unavailable",
            )
        })?;
    let version = req.php_version.clone().unwrap_or_else(|| php_version(&t));
    let php = php_binary(family, &version)?;
    if !Path::new(&php).exists() {
        return Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "this PHP version is not installed",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("php_not_installed")),
            ],
        ));
    }
    if !Path::new(COMPOSER).exists() {
        return Err(host_gated(format!(
            "Composer is not installed at {COMPOSER}"
        )));
    }
    let (dir, manifest) = project(state, &t).await?;
    let manifest = manifest.ok_or_else(|| {
        xpanel_err_detail(
            ErrorCode::Validation,
            "COMPOSER_JSON_MISSING",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("COMPOSER_JSON_MISSING")),
            ],
        )
    })?;
    let lock = read_text(state, &t.acc, &format!("{dir}/composer.lock")).await?;
    let rows = parse_documents(&manifest, lock.as_deref(), None).ok_or_else(|| {
        xpanel_err_detail(
            ErrorCode::Validation,
            "composer.json is not valid",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("composer_json_invalid")),
            ],
        )
    })?;
    let expected_revision = sha_json(&json!([manifest, lock]));
    let review_fingerprint = sha_json(&json!([
        t.domain.id,
        dir,
        req.action,
        version,
        req.mirror,
        req.scripts,
        expected_revision
    ]));
    let packages: Vec<Value> = rows
        .iter()
        .filter_map(|(name, r)| {
            r.locked
                .as_ref()
                .map(|v| json!({ "name": name, "version": v, "development": r.development }))
        })
        .collect();
    let review = json!({
        "state": "ready", "action": req.action, "domainId": t.domain.id, "domain": t.domain.name,
        "account": t.acc.account.username, "phpVersion": version,
        "expectedRevision": expected_revision, "reviewFingerprint": review_fingerprint,
        "graphDigest": sha256_hex(lock.as_deref().unwrap_or(&manifest).as_bytes()),
        "lockDigest": sha256_hex(lock.as_deref().unwrap_or("").as_bytes()),
        "packages": packages,
    });
    if !apply {
        return Ok((StatusCode::OK, json!({ "review": review })));
    }
    if reviewed
        && (req.expected_revision.as_deref() != Some(expected_revision.as_str())
            || req.review_fingerprint.as_deref() != Some(review_fingerprint.as_str()))
    {
        return Err(unchanged(
            ErrorCode::Conflict,
            "the Composer project changed; preview again",
        ));
    }
    let runner = state.file_runner.clone().ok_or_else(|| {
        host_gated("the confined account file helper is not available on this host")
    })?;
    let [mirror_argv, run_argv] = job_argvs(
        &t.acc,
        &format!("{}/{dir}", t.acc.account.home),
        family,
        &version,
        &req.action,
        req.mirror.as_deref(),
        req.scripts,
    )?;
    let mut steps = vec![JobStep::new(
        "composer-run",
        StoredMessage::new("Run Composer as the account", json!({})),
        run_argv,
        u64::from(RUN_SECS + 10),
    )];
    // An account that names no mirror keeps the one it set for itself.
    if owner.is_none() || req.mirror.is_some() {
        steps.insert(
            0,
            JobStep::new(
                "composer-mirror",
                StoredMessage::new("Set the package mirror", json!({})),
                mirror_argv,
                u64::from(MIRROR_SECS + 10),
            ),
        );
    }
    let acc = t.acc.clone();
    let plan = JobPlan {
        kind: format!("composer.dependencies.{}", req.action),
        summary: StoredMessage::new(
            "{action, select, install {Install the Composer dependencies of {domain}} other {Update the Composer dependencies of {domain}}}",
            json!({ "action": req.action, "domain": t.domain.name }),
        ),
        account_id: Some(t.acc.account.id.clone()),
        detail: json!({
            "domain": t.domain.name, "account": t.acc.account.username, "action": req.action,
            "phpVersion": version, "mirror": req.mirror, "scripts": req.scripts, "plugins": req.scripts,
            "reviewFingerprint": review_fingerprint,
        }),
        steps,
        on_failure: vec![],
        verify: Some(Box::new(move || {
            Box::pin(async move {
                let exists = |path: String| {
                    let (runner, acc) = (runner.clone(), acc.clone());
                    async move {
                        runner
                            .execute_request(
                                &acc,
                                &acc.account.home,
                                Limit::Unlimited,
                                AccountFileRequest::List {
                                    path,
                                    show_hidden: true,
                                },
                            )
                            .await
                    }
                };
                let listed = exists(dir.clone()).await.map_err(|e| e.message)?;
                let has = |name: &str, kind: &str| {
                    listed.as_array().is_some_and(|items| {
                        items.iter().any(|e| e["name"] == name && e["kind"] == kind)
                    })
                };
                let (vendor, lock) = (has("vendor", "directory"), has("composer.lock", "file"));
                if vendor && lock {
                    Ok(json!({ "vendor": true, "lock": true }))
                } else {
                    Err(format!(
                        "Composer finished but vendor/ ({vendor}) or composer.lock ({lock}) is missing"
                    ))
                }
            })
        })),
    };
    let job = match owner {
        Some(_) => state.jobs.submit_own(plan, actor).await?,
        None => state.jobs.submit(plan, actor).await?,
    };
    Ok((StatusCode::ACCEPTED, json!({ "job": job })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account_software::tests::account;

    const DOMAIN: &str = "11111111-1111-4111-8111-111111111111";

    fn tail(argv: &[String]) -> &[String] {
        &argv[argv.iter().position(|a| a == "--").unwrap() + 1..]
    }

    #[test]
    fn the_version_is_asked_with_the_extensions_of_php_ini_and_never_as_root() {
        let argv = version_argv();
        assert_eq!(argv[..4], ["/usr/sbin/runuser", "-u", "nobody", "--"]);
        assert_eq!(argv[4..6], ["/usr/bin/php", COMPOSER]);
        assert!(!argv.iter().any(|a| a == "-n"), "{argv:?}");
    }

    #[test]
    fn composer_runs_as_the_account_in_the_project_with_plugins_and_scripts_off() {
        let [mirror, run] = job_argvs(
            &account(),
            "/home/alice/public_html",
            OsFamily::Debian,
            "8.3",
            "install",
            Some("https://mirror.example.test/packagist"),
            false,
        )
        .unwrap();
        for argv in [&mirror, &run] {
            assert_eq!(argv[0], "/usr/bin/systemd-run");
            for want in [
                "--uid=2001",
                "--gid=2001",
                "--property=Slice=xpanel-2001.slice",
                "--property=ReadWritePaths=/home/alice",
                "--working-directory=/home/alice/public_html",
                "--setenv=COMPOSER_HOME=/home/alice/.composer",
                "--setenv=COMPOSER_ALLOW_SUPERUSER=0",
                "--wait",
            ] {
                assert!(argv.iter().any(|a| a == want), "{want} missing in {argv:?}");
            }
        }
        assert!(run.contains(&"--property=RuntimeMaxSec=600s".to_owned()));
        assert_eq!(
            tail(&run),
            [
                "/usr/bin/php8.3",
                COMPOSER,
                "install",
                "--no-interaction",
                "--no-ansi",
                "--prefer-dist",
                "--no-progress",
                "--no-plugins",
                "--no-scripts"
            ]
        );
        assert_eq!(
            &tail(&mirror)[2..],
            [
                "config",
                "--global",
                "--no-interaction",
                "--no-plugins",
                "repos.packagist",
                "composer",
                "https://mirror.example.test/packagist"
            ]
        );
        let [cleared, with_scripts] = job_argvs(
            &account(),
            "/home/alice/public_html",
            OsFamily::Rhel,
            "8.2",
            "update",
            None,
            true,
        )
        .unwrap();
        assert!(tail(&with_scripts).ends_with(&["--no-progress".to_owned()]));
        assert_eq!(tail(&cleared)[0], "/opt/remi/php82/root/usr/bin/php");
        assert_eq!(&tail(&cleared)[6..], ["--unset", "repos.packagist"]);
    }

    #[test]
    fn job_requests_refuse_option_injection_and_extra_keys() {
        let ok =
            json!({ "action": "install", "domainId": DOMAIN, "phpVersion": null, "mirror": null });
        assert!(!parse_job_request(&ok, false).unwrap().scripts);
        let mut scripts = ok.clone();
        scripts["scripts"] = json!(true);
        assert!(parse_job_request(&scripts, false).unwrap().scripts);
        scripts["scripts"] = json!("yes");
        assert!(parse_job_request(&scripts, false).is_err());
        for body in [
            json!({ "action": "--working-dir=/", "domainId": DOMAIN, "phpVersion": null, "mirror": null }),
            json!({ "action": "require", "domainId": DOMAIN, "phpVersion": null, "mirror": null }),
            json!({ "action": "install", "domainId": "-x", "phpVersion": null, "mirror": null }),
            json!({ "action": "install", "domainId": DOMAIN, "phpVersion": "--8.3", "mirror": null }),
            json!({ "action": "install", "domainId": DOMAIN, "phpVersion": null, "mirror": "--repository=x" }),
            json!({ "action": "install", "domainId": DOMAIN, "phpVersion": null, "mirror": "http://insecure.test" }),
            json!({ "action": "install", "domainId": DOMAIN, "phpVersion": null, "mirror": "https://a.test/ x" }),
            json!({ "action": "install", "domainId": DOMAIN, "phpVersion": null, "mirror": null, "args": ["--"] }),
            json!({ "action": "install", "domainId": DOMAIN }),
        ] {
            assert!(parse_job_request(&body, false).is_err(), "{body}");
        }
        assert!(
            parse_job_request(&ok, true).is_err(),
            "apply needs the review"
        );
        let mut apply = ok.clone();
        apply["expectedRevision"] = json!("a".repeat(64));
        apply["reviewFingerprint"] = json!("b".repeat(64));
        assert!(parse_job_request(&apply, true).is_ok());
        assert!(
            job_argvs(
                &account(),
                "/home/alice/public_html",
                OsFamily::Debian,
                "8.3",
                "--version",
                None,
                false
            )
            .is_err()
        );
        assert!(
            job_argvs(
                &account(),
                "/etc",
                OsFamily::Debian,
                "8.3",
                "install",
                None,
                false
            )
            .is_err(),
            "the project directory stays in the home"
        );
    }

    #[test]
    fn the_folder_above_a_public_folder_can_hold_the_project_but_never_the_home() {
        assert_eq!(folder_above("shop/public"), Some("shop"));
        assert_eq!(folder_above("public_html"), None);
    }

    #[test]
    fn documents_are_read_as_data_only() {
        let manifest = r#"{"require":{"php":">=8.1","ext-json":"*","monolog/monolog":"^3.0"},"require-dev":{"phpunit/phpunit":"^11"},"scripts":{"post-install-cmd":"rm -rf /"}}"#;
        let lock = r#"{"packages":[{"name":"monolog/monolog","version":"3.5.0","source":{"url":"https://x"}}],"packages-dev":[{"name":"phpunit/phpunit","version":"11.0.1"}]}"#;
        let installed = r#"{"packages":[{"name":"monolog/monolog","version":"3.5.0"}]}"#;
        let rows = parse_documents(manifest, Some(lock), Some(installed)).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows["monolog/monolog"].installed.as_deref(), Some("3.5.0"));
        assert!(rows["phpunit/phpunit"].development);
        assert!(parse_documents(r#"{"require":{"x":"1"}}"#, None, None).is_none());
        assert!(
            parse_documents(r#"{"require":{"a/b":"https://evil/x.zip"}}"#, None, None).is_none()
        );
        assert!(parse_documents(manifest, Some(r#"{"packages":[]}"#), None).is_none());
        assert!(parse_documents("[]", None, None).is_none());
    }
}
