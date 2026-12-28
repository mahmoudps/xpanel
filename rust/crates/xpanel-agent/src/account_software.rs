//! Account software tools that run as the account: PHP PEAR packages into `~/php`, Perl
//! modules from CPAN into `~/perl5`, and the Images tools (Pillow) on files in the home.
//!
//! Every command is a fixed argv run through `systemd-run` as the account's numeric uid and gid,
//! in its `xpanel-<uid>.slice`, with the system read-only, only the home writable, a private
//! `/tmp` and a hard time limit. Names and paths are checked against strict grammars before any
//! argv exists, and nothing passes through a shell.

use std::path::Path;
use std::sync::OnceLock;

use axum::http::StatusCode;
use regex::Regex;
use serde_json::{Value, json};
use xpanel_core::protocol::AccountFileRequest;
use xpanel_core::{AccountStatus, ErrorCode, Limit, OsFamily, Result, XpanelError};

use crate::crypto_util::sha256_hex;
use crate::error::{host_gated, xpanel_err, xpanel_err_detail};
use crate::executor::LinuxHostExecutor;
use crate::ports::AccountRecord;
use crate::routes::AgentAppState;

const SYSTEMD_RUN: &str = "/usr/bin/systemd-run";
const SYSTEMCTL: &str = "/usr/bin/systemctl";
const MIN_ACCOUNT_ID: u32 = 1000;

fn unchanged(code: ErrorCode, message: &str) -> XpanelError {
    xpanel_err_detail(code, message, &[("stateChanged", json!(false))])
}

fn is_match(re: &'static OnceLock<Regex>, pattern: &str, value: &str) -> bool {
    re.get_or_init(|| Regex::new(pattern).expect("static regex"))
        .is_match(value)
}

/// How one account command runs.
pub(crate) struct AccountRun<'a> {
    /// A named unit runs in the background (`--no-block`) and keeps a failed state for the next
    /// read; without a name the call waits and returns the command's output.
    pub unit: Option<String>,
    /// Absolute working directory inside the home; the home when absent.
    pub cwd: Option<&'a str>,
    pub env: Vec<(&'static str, String)>,
    pub max_secs: u32,
    pub properties: &'static [&'static str],
    /// Whether the command may write in the home; without it the whole system, the home
    /// included, is read-only.
    pub writable_home: bool,
}

/// The `systemd-run` argv that runs `command` as the account in its slice and sandbox.
pub(crate) fn account_command(
    acc: &AccountRecord,
    run: &AccountRun<'_>,
    command: &[String],
) -> Result<Vec<String>> {
    let a = &acc.account;
    let user = xpanel_core::validation::validate_username(&a.username)?;
    let home = xpanel_core::validation::validate_home(&a.home, Some(&user))?;
    if a.uid < MIN_ACCOUNT_ID || a.gid < MIN_ACCOUNT_ID {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "the account has no confined uid and gid",
        ));
    }
    let cwd = run.cwd.unwrap_or(&home);
    if (cwd != home && !cwd.starts_with(&format!("{home}/"))) || cwd.contains("/../") {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "the working directory is outside the account home",
        ));
    }
    let mut argv = vec![SYSTEMD_RUN.to_owned(), "--quiet".to_owned()];
    match &run.unit {
        // Collected when it ends, so a failed run never stays a failed unit of the host; its
        // outcome is read back from the journal (`unit_state`).
        Some(unit) => argv.extend([
            format!("--unit={unit}"),
            "--no-block".to_owned(),
            "--collect".to_owned(),
            "--property=Type=oneshot".to_owned(),
            format!("--property=TimeoutStartSec={}s", run.max_secs),
        ]),
        None => argv.extend([
            "--wait".to_owned(),
            "--pipe".to_owned(),
            "--collect".to_owned(),
            format!("--property=RuntimeMaxSec={}s", run.max_secs),
        ]),
    }
    argv.extend([
        format!("--uid={}", a.uid),
        format!("--gid={}", a.gid),
        format!("--property=Slice=xpanel-{}.slice", a.uid),
        "--property=NoNewPrivileges=yes".to_owned(),
        "--property=PrivateTmp=yes".to_owned(),
        "--property=ProtectSystem=strict".to_owned(),
        "--property=ProtectHome=read-only".to_owned(),
        "--property=UMask=0022".to_owned(),
    ]);
    if run.writable_home {
        argv.push(format!("--property=ReadWritePaths={home}"));
    }
    argv.extend(run.properties.iter().map(|p| format!("--property={p}")));
    argv.extend(crate::compiler::sendmail_bind_property().map(|p| format!("--property={p}")));
    argv.push(format!("--working-directory={cwd}"));
    argv.extend(run.env.iter().map(|(k, v)| format!("--setenv={k}={v}")));
    argv.push("--".to_owned());
    argv.extend_from_slice(command);
    Ok(argv)
}

/// One confined file operation as the account; `None` when the path does not exist.
pub(crate) async fn account_file(
    state: &AgentAppState,
    acc: &AccountRecord,
    request: AccountFileRequest,
) -> Result<Option<Value>> {
    let runner = state.file_runner.as_ref().ok_or_else(|| {
        host_gated("the confined account file helper is not available on this host")
    })?;
    match runner
        .execute_request(acc, &acc.account.home, Limit::Unlimited, request)
        .await
    {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.code == ErrorCode::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// `(name, is_directory)` of the files and directories in a home-relative folder.
pub(crate) async fn list_dir(
    state: &AgentAppState,
    acc: &AccountRecord,
    path: &str,
) -> Result<Vec<(String, bool)>> {
    let listed = account_file(
        state,
        acc,
        AccountFileRequest::List {
            path: path.to_owned(),
            show_hidden: true,
        },
    )
    .await?;
    Ok(listed
        .as_ref()
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter(|e| e["kind"] == "file" || e["kind"] == "directory")
                .filter_map(|e| Some((e["name"].as_str()?.to_owned(), e["kind"] == "directory")))
                .collect()
        })
        .unwrap_or_default())
}

pub(crate) async fn read_text(
    state: &AgentAppState,
    acc: &AccountRecord,
    path: &str,
) -> Result<Option<String>> {
    let read = account_file(
        state,
        acc,
        AccountFileRequest::Read {
            path: path.to_owned(),
        },
    )
    .await?;
    Ok(read.and_then(|v| v["content"].as_str().map(str::to_owned)))
}

fn require_active(acc: &AccountRecord) -> Result<()> {
    if acc.account.status == AccountStatus::Active {
        Ok(())
    } else {
        Err(unchanged(ErrorCode::Forbidden, "the account is not active"))
    }
}

/// systemd's journal message ids for a unit that ended in failure and one that ended cleanly.
const UNIT_FAILED_MESSAGE: &str = "d9b373ed55a64feb8242e02dbe79a49c";
const UNIT_DEACTIVATED_MESSAGE: &str = "7ad2d189f7e94e70a38c781354912448";

/// `failed` when the latest run of a collected unit ended in failure, from its journal lines
/// in `--output=json`; `none` when it ended cleanly or never ran.
fn last_run_result(journal: &str) -> &'static str {
    journal
        .lines()
        .rev()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find_map(|entry| match entry["MESSAGE_ID"].as_str() {
            Some(UNIT_FAILED_MESSAGE) => Some("failed"),
            Some(UNIT_DEACTIVATED_MESSAGE) => Some("none"),
            _ => None,
        })
        .unwrap_or("none")
}

/// `running`, `failed` or `none` of one unit; `None` when systemd cannot be read.
async fn unit_state(state: &AgentAppState, unit: &str) -> Option<&'static str> {
    if !Path::new(SYSTEMCTL).exists() {
        return None;
    }
    let argv = [
        SYSTEMCTL,
        "show",
        "-p",
        "LoadState",
        "-p",
        "ActiveState",
        "--",
        unit,
    ]
    .map(str::to_owned);
    let out = state.executor.run_command(&argv).await.ok()?;
    let value = |key: &str| {
        out.stdout
            .lines()
            .find_map(|l| l.strip_prefix(key))
            .unwrap_or_default()
            .trim()
            .to_owned()
    };
    Some(if value("LoadState=") != "loaded" {
        let argv = [
            "/usr/bin/journalctl".to_owned(),
            format!("--unit={unit}"),
            "--lines=50".to_owned(),
            "--output=json".to_owned(),
            "--output-fields=MESSAGE_ID".to_owned(),
            "--no-pager".to_owned(),
            "--quiet".to_owned(),
        ];
        let journal = state.executor.run_command(&argv).await.ok()?;
        if !journal.ok {
            return None;
        }
        last_run_result(&journal.stdout)
    } else {
        match value("ActiveState=").as_str() {
            "activating" => "running",
            "failed" => "failed",
            _ => "none",
        }
    })
}

async fn reset_failed(state: &AgentAppState, unit: &str) {
    let argv = [SYSTEMCTL, "reset-failed", "--", unit].map(str::to_owned);
    let _ = state.executor.run_command(&argv).await;
}

fn last_lines(text: &str, n: usize) -> Vec<String> {
    let lines: Vec<String> = text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.chars().take(300).collect())
        .collect();
    lines[lines.len().saturating_sub(n)..].to_vec()
}

// ---------------------------------------------------------------- PHP PEAR packages

/// The account's own PEAR library, under its home.
const PEAR_LIBRARY: &str = "php";
const PEAR_STATE: &str = ".pear";
/// The packages PHP's own PEAR installer ships; a private library never removes them.
const SYSTEM_PEAR_PACKAGES: [&str; 5] = [
    "PEAR",
    "Archive_Tar",
    "Console_Getopt",
    "Structures_Graph",
    "XML_Util",
];
const PEAR_SECS: u32 = 170;

pub fn is_pear_package_name(name: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    is_match(&RE, r"^[A-Za-z][A-Za-z0-9_]{0,63}$", name)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PearOp {
    Search,
    Install,
    Update,
    Reinstall,
    Remove,
}

impl PearOp {
    fn verbs(self) -> &'static [&'static str] {
        match self {
            Self::Search => &["search"],
            Self::Install => &["install"],
            Self::Update => &["upgrade"],
            Self::Reinstall => &["install", "--force"],
            Self::Remove => &["uninstall"],
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct PearRequest {
    pub op: PearOp,
    pub name: String,
    pub expected_revision: Option<String>,
}

fn is_revision(v: &str) -> bool {
    v.len() == 64
        && v.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `{op:"search",query}` or `{op,name,expectedRevision}`, exactly.
pub fn parse_pear_request(body: &Value) -> Result<PearRequest> {
    let invalid = || unchanged(ErrorCode::Validation, "invalid PEAR package request");
    let obj = body.as_object().ok_or_else(invalid)?;
    let op = match obj.get("op").and_then(Value::as_str) {
        Some("search") => PearOp::Search,
        Some("install") => PearOp::Install,
        Some("update") => PearOp::Update,
        Some("reinstall") => PearOp::Reinstall,
        Some("remove") => PearOp::Remove,
        _ => return Err(invalid()),
    };
    if op == PearOp::Search {
        let query = obj.get("query").and_then(Value::as_str);
        return match query {
            Some(q) if obj.len() == 2 && is_pear_package_name(q) => Ok(PearRequest {
                op,
                name: q.to_owned(),
                expected_revision: None,
            }),
            _ => Err(invalid()),
        };
    }
    let name = obj.get("name").and_then(Value::as_str);
    let rev = obj.get("expectedRevision").and_then(Value::as_str);
    match (name, rev) {
        (Some(n), Some(r)) if obj.len() == 3 && is_pear_package_name(n) && is_revision(r) => {
            Ok(PearRequest {
                op,
                name: n.to_owned(),
                expected_revision: Some(r.to_owned()),
            })
        }
        _ => Err(invalid()),
    }
}

fn pear_command_path(family: OsFamily, version: &str) -> String {
    match family {
        OsFamily::Debian => "/usr/share/php/pearcmd.php".to_owned(),
        OsFamily::Rhel => format!(
            "/opt/remi/php{}/root/usr/share/pear/pearcmd.php",
            version.replace('.', "")
        ),
    }
}

fn pear_package(family: OsFamily, version: &str) -> String {
    match family {
        OsFamily::Debian => "php-pear".to_owned(),
        OsFamily::Rhel => format!("php{}-php-pear", version.replace('.', "")),
    }
}

/// `php pearcmd.php -d <dirs> <verb> <name>` as the account, every PEAR directory in its home.
pub fn pear_argv(
    acc: &AccountRecord,
    family: OsFamily,
    php_version: &str,
    op: PearOp,
    name: &str,
) -> Result<Vec<String>> {
    let version = xpanel_os::validate::assert_php_version(php_version)?;
    if !is_pear_package_name(name) {
        return Err(unchanged(
            ErrorCode::Validation,
            "invalid PEAR package name",
        ));
    }
    let home = &acc.account.home;
    let php = match family {
        OsFamily::Debian => format!("/usr/bin/php{version}"),
        OsFamily::Rhel => format!("/opt/remi/php{}/root/usr/bin/php", version.replace('.', "")),
    };
    let mut command = vec![php, pear_command_path(family, version)];
    let mut dirs = vec![
        "preferred_state=beta".to_owned(),
        format!("php_dir={home}/{PEAR_LIBRARY}"),
    ];
    for key in [
        "data", "doc", "test", "www", "cfg", "bin", "cache", "download", "temp",
    ] {
        dirs.push(format!("{key}_dir={home}/{PEAR_STATE}/{key}"));
    }
    for d in dirs {
        command.push("-d".to_owned());
        command.push(d);
    }
    command.extend(op.verbs().iter().map(|v| (*v).to_owned()));
    command.push(name.to_owned());
    account_command(
        acc,
        &AccountRun {
            unit: None,
            cwd: None,
            env: vec![("HOME", home.clone())],
            max_secs: PEAR_SECS,
            properties: &["TasksMax=64"],
            writable_home: true,
        },
        &command,
    )
}

/// pear's serialized registry records carry `"name"` and the `"release"` version.
pub fn parse_pear_registry(text: &str) -> Option<(String, String)> {
    static NAME: OnceLock<Regex> = OnceLock::new();
    static RELEASE: OnceLock<Regex> = OnceLock::new();
    static PLAIN: OnceLock<Regex> = OnceLock::new();
    let re = |cell: &'static OnceLock<Regex>, p: &str| -> &'static Regex {
        cell.get_or_init(|| Regex::new(p).expect("static regex"))
    };
    let name = re(
        &NAME,
        r#"s:4:"name";s:[0-9]+:"([A-Za-z][A-Za-z0-9_]{0,63})";"#,
    )
    .captures(text)?[1]
        .to_owned();
    let version = re(
        &RELEASE,
        r#"s:7:"version";a:2:\{s:7:"release";s:[0-9]+:"([0-9A-Za-z.]{1,32})";"#,
    )
    .captures(text)
    .or_else(|| re(&PLAIN, r#"s:7:"version";s:[0-9]+:"([0-9A-Za-z.]{1,32})";"#).captures(text))?[1]
        .to_owned();
    Some((name, version))
}

/// `pear search` rows `Name  1.2.3 (stable)  summary`; versionless retired packages are left out.
pub fn parse_pear_search(stdout: &str) -> Vec<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"^([A-Za-z][A-Za-z0-9_]{0,63})\s+([0-9][0-9A-Za-z.]{0,31}) \((?:stable|beta|alpha|devel|snapshot)\)\s*(.{0,200})$")
            .expect("static regex")
    });
    stdout
        .lines()
        .filter_map(|l| re.captures(l))
        .take(100)
        .map(|c| {
            let summary: String = c[3]
                .chars()
                .map(|ch| if ch.is_control() { ' ' } else { ch })
                .collect();
            json!({ "name": &c[1], "version": &c[2], "summary": summary.trim() })
        })
        .collect()
}

async fn pear_inventory(state: &AgentAppState, acc: &AccountRecord) -> Result<Vec<Value>> {
    let dir = format!("{PEAR_LIBRARY}/.registry");
    let mut rows = Vec::new();
    for (name, is_dir) in list_dir(state, acc, &dir).await?.into_iter().take(256) {
        if is_dir || !name.ends_with(".reg") {
            continue;
        }
        if let Some(text) = read_text(state, acc, &format!("{dir}/{name}")).await?
            && let Some((n, v)) = parse_pear_registry(&text)
        {
            rows.push(json!({ "name": n, "version": v }));
        }
    }
    rows.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Ok(rows)
}

struct PearHost {
    family: OsFamily,
    php_version: Option<String>,
    engine: bool,
}

fn pear_host(state: &AgentAppState, acc: &AccountRecord) -> Result<PearHost> {
    let family = state.os.family;
    let php_version = state
        .store
        .list_domains(Some(&acc.account.id))?
        .into_iter()
        .find(|d| d.name == acc.account.primary_domain)
        .and_then(|d| d.php)
        .map(|p| p.version)
        .filter(|v| xpanel_os::validate::is_php_version(v));
    let engine = php_version.as_deref().is_some_and(|v| {
        let php = xpanel_os::profiles::profile_for_supported_os(&state.os)
            .and_then(|p| p.php_binary(v))
            .ok();
        php.is_some_and(|p| Path::new(&p).exists())
            && Path::new(&pear_command_path(family, v)).exists()
    });
    Ok(PearHost {
        family,
        php_version,
        engine,
    })
}

async fn pear_view(
    state: &AgentAppState,
    acc: &AccountRecord,
    host: &PearHost,
    results: Vec<Value>,
) -> Result<Value> {
    let packages = pear_inventory(state, acc).await?;
    let base = format!("{}/{PEAR_LIBRARY}", acc.account.home);
    Ok(json!({
        "context": { "accountId": acc.account.id, "username": acc.account.username },
        "ecosystem": "pear",
        "library": base,
        "includeSnippet": format!("ini_set('include_path', '{base}' . PATH_SEPARATOR . ini_get('include_path'));"),
        "phpVersion": host.php_version,
        "engine": host.engine,
        "requiredPackage": host.php_version.as_deref().map(|v| pear_package(host.family, v)),
        "revision": sha256_hex(serde_json::to_string(&packages).unwrap_or_default().as_bytes()),
        "packages": packages,
        "system": SYSTEM_PEAR_PACKAGES.map(|n| json!({ "name": n, "version": null })),
        "results": results,
    }))
}

/// `GET|POST /accounts/{username}/packages`: the account's PEAR library, a channel search, or one
/// change that is reported done only when the library read afterwards shows it.
pub async fn pear_packages(
    state: &AgentAppState,
    acc: &AccountRecord,
    body: Option<&Value>,
) -> Result<Value> {
    let host = pear_host(state, acc)?;
    let Some(body) = body else {
        return pear_view(state, acc, &host, vec![]).await;
    };
    let req = parse_pear_request(body)?;
    require_active(acc)?;
    let Some(version) = host.php_version.clone() else {
        return Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "PEAR needs a PHP version on the primary domain",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("pear_unavailable")),
            ],
        ));
    };
    if !host.engine {
        let mut e = host_gated(format!(
            "PEAR is not installed for PHP {version}; install the {} package",
            pear_package(host.family, &version)
        ));
        e.detail.insert(
            "requiredPackage".to_owned(),
            json!(pear_package(host.family, &version)),
        );
        return Err(e);
    }
    let runner = LinuxHostExecutor::with_limits(u64::from(PEAR_SECS + 10) * 1000, 1024 * 1024);
    let argv = pear_argv(acc, host.family, &version, req.op, &req.name)?;
    if req.op == PearOp::Search {
        let out = runner.run_command(&argv).await?;
        if !out.ok {
            return Err(xpanel_err_detail(
                ErrorCode::ServiceUnavailable,
                "the PEAR channel could not be searched",
                &[
                    ("stateChanged", json!(false)),
                    ("reason", json!("pear_search_failed")),
                ],
            ));
        }
        return pear_view(state, acc, &host, parse_pear_search(&out.stdout)).await;
    }
    if req.op == PearOp::Remove && SYSTEM_PEAR_PACKAGES.contains(&req.name.as_str()) {
        return Err(xpanel_err_detail(
            ErrorCode::Forbidden,
            "this package belongs to the server PHP installation",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("system_package")),
            ],
        ));
    }
    let before = pear_view(state, acc, &host, vec![]).await?;
    if req.expected_revision.as_deref() != before["revision"].as_str() {
        return Err(unchanged(
            ErrorCode::Conflict,
            "the PEAR library changed; read it again",
        ));
    }
    let installed = |view: &Value| {
        view["packages"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|r| r["name"] == json!(req.name)))
    };
    if req.op == PearOp::Install && installed(&before) {
        return Err(unchanged(ErrorCode::Conflict, "this package is installed"));
    }
    if req.op != PearOp::Install && !installed(&before) {
        return Err(unchanged(
            ErrorCode::NotFound,
            "this package is not installed",
        ));
    }
    let out = runner.run_command(&argv).await;
    let after = pear_view(state, acc, &host, vec![]).await?;
    let present = installed(&after);
    let ran = out.as_ref().is_ok_and(|o| o.ok);
    if ran && present != (req.op == PearOp::Remove) {
        return Ok(after);
    }
    let log = out
        .map(|o| last_lines(&format!("{}\n{}", o.stdout, o.stderr), 5))
        .unwrap_or_else(|e| vec![e.message]);
    Err(xpanel_err_detail(
        ErrorCode::PreconditionFailed,
        "the pear installer did not finish this change",
        &[
            (
                "stateChanged",
                json!(after["revision"] != before["revision"]),
            ),
            ("reason", json!("pear_failed")),
            ("log", json!(log)),
        ],
    ))
}

// ---------------------------------------------------------------- Perl modules

pub const CPANM: &str = "/usr/bin/cpanm";
/// cpanm builds every distribution with make, so a module needs both.
const MAKE: &str = "/usr/bin/make";
const PERL_LIBRARY: &str = "perl5";
const PERL_SECS: u32 = 900;

pub fn is_perl_module(name: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    is_match(
        &RE,
        r"^[A-Za-z_][A-Za-z0-9_]{0,63}(?:::[A-Za-z_][A-Za-z0-9_]{0,63}){0,8}$",
        name,
    )
}

pub fn perl_unit(username: &str) -> String {
    format!("xpanel-perl-{username}.service")
}

/// `cpanm --local-lib ~/perl5 <module>` as the account, in the background as its perl unit.
pub fn perl_argv(acc: &AccountRecord, action: &str, module: &str) -> Result<Vec<String>> {
    let verbs: &[&str] = match action {
        "install" => &["--notest"],
        "reinstall" => &["--reinstall", "--notest"],
        "uninstall" => &["--uninstall", "--force"],
        _ => {
            return Err(unchanged(
                ErrorCode::Validation,
                "choose install, reinstall or uninstall",
            ));
        }
    };
    if !is_perl_module(module) {
        return Err(xpanel_err_detail(
            ErrorCode::Validation,
            "give an exact module name such as JSON::Tiny",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("invalid_module")),
            ],
        ));
    }
    let home = &acc.account.home;
    let mut command = vec![CPANM.to_owned()];
    command.extend(verbs.iter().map(|v| (*v).to_owned()));
    command.extend([
        "--local-lib".to_owned(),
        format!("{home}/{PERL_LIBRARY}"),
        module.to_owned(),
    ]);
    account_command(
        acc,
        &AccountRun {
            unit: Some(perl_unit(&xpanel_core::validation::validate_username(
                &acc.account.username,
            )?)),
            cwd: None,
            env: vec![("HOME", home.clone())],
            max_secs: PERL_SECS,
            properties: &["TasksMax=256"],
            writable_home: true,
        },
        &command,
    )
}

/// cpanm records every distribution it installs under `<lib>/<arch>/.meta/<dist>/install.json`.
async fn perl_inventory(state: &AgentAppState, acc: &AccountRecord) -> Result<Vec<Value>> {
    let base = format!("{PERL_LIBRARY}/lib/perl5");
    let mut out = Vec::new();
    for (arch, is_dir) in list_dir(state, acc, &base).await? {
        if !is_dir {
            continue;
        }
        let meta = format!("{base}/{arch}/.meta");
        for (dist, is_dir) in list_dir(state, acc, &meta).await?.into_iter().take(500) {
            if !is_dir {
                continue;
            }
            let Some(text) = read_text(state, acc, &format!("{meta}/{dist}/install.json")).await?
            else {
                continue;
            };
            // A distribution without readable metadata is not listed as installed.
            let Ok(info) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let Some(name) = info["target"].as_str().or(info["name"].as_str()) else {
                continue;
            };
            let version = match &info["version"] {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                _ => String::new(),
            };
            out.push(json!({
                "name": name.chars().take(128).collect::<String>(),
                "version": version.chars().take(32).collect::<String>(),
            }));
        }
    }
    out.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Ok(out)
}

/// `GET|POST /accounts/{username}/perl-modules`. A change starts the account's perl unit and
/// answers 202 with the job running; the next read shows the job state and the installed list.
pub async fn perl_modules(
    state: &AgentAppState,
    acc: &AccountRecord,
    body: Option<&Value>,
) -> Result<(StatusCode, Value)> {
    let unit = perl_unit(&acc.account.username);
    let engine = Path::new(CPANM).exists() && Path::new(MAKE).exists();
    let Some(body) = body else {
        let home = &acc.account.home;
        return Ok((
            StatusCode::OK,
            json!({
                "context": { "accountId": acc.account.id },
                "library": format!("{home}/{PERL_LIBRARY}/lib/perl5"),
                "useLine": format!("use lib '{home}/{PERL_LIBRARY}/lib/perl5';"),
                "engine": engine,
                "job": unit_state(state, &unit).await,
                "modules": perl_inventory(state, acc).await?,
            }),
        ));
    };
    let action = body.get("action").and_then(Value::as_str).unwrap_or("");
    let module = body.get("module").and_then(Value::as_str).unwrap_or("");
    let argv = perl_argv(acc, action, module)?;
    require_active(acc)?;
    if !engine {
        return Err(host_gated(format!(
            "the CPAN client {CPANM} or {MAKE} is not installed on this server"
        )));
    }
    if action == "uninstall"
        && !perl_inventory(state, acc)
            .await?
            .iter()
            .any(|m| m["name"].as_str() == Some(module))
    {
        return Err(xpanel_err_detail(
            ErrorCode::NotFound,
            "the module is not installed in this account's Perl library",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("module_not_installed")),
            ],
        ));
    }
    if unit_state(state, &unit).await == Some("running") {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            "another module operation is running",
            &[
                ("stateChanged", json!(false)),
                ("reason", json!("OPERATION_IN_PROGRESS")),
            ],
        ));
    }
    reset_failed(state, &unit).await;
    let started = state.executor.run_command(&argv).await?;
    if !started.ok {
        return Err(unchanged(
            ErrorCode::PreconditionFailed,
            "the module operation could not be started",
        ));
    }
    Ok((
        StatusCode::ACCEPTED,
        json!({ "accepted": true, "job": "running", "unit": unit }),
    ))
}

/// `GET /accounts/{username}/perl-modules/log`: the last journal lines of the perl unit.
pub async fn perl_log(state: &AgentAppState, acc: &AccountRecord) -> Result<Value> {
    let unit = perl_unit(&acc.account.username);
    let argv = [
        "/usr/bin/journalctl".to_owned(),
        format!("--unit={unit}"),
        "--lines=200".to_owned(),
        "--no-pager".to_owned(),
        "--output=short-iso".to_owned(),
        "--utc".to_owned(),
        "--quiet".to_owned(),
    ];
    let out = state.executor.run_command(&argv).await?;
    if !out.ok {
        return Err(unchanged(
            ErrorCode::PreconditionFailed,
            "the log could not be read",
        ));
    }
    let lines: Vec<String> = out
        .stdout
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| l.chars().take(2000).collect())
        .collect();
    let start = lines.len().saturating_sub(200);
    Ok(json!({ "unit": unit, "lines": &lines[start..] }))
}

const CPAN_SEARCH_URL: &str = "https://fastapi.metacpan.org/v1/search/web";
const CPAN_SEARCH_BYTES: u64 = 2 * 1024 * 1024;
const CPAN_SEARCH_ROWS: usize = 20;

/// One row per distribution, its documented module first. The answer is untrusted: every field is
/// checked and nothing from it reaches a command.
fn cpan_results(text: &str) -> Option<Vec<Value>> {
    let answer: Value = serde_json::from_str(text).ok()?;
    let mut found = Vec::new();
    for result in answer["results"].as_array()?.iter().take(CPAN_SEARCH_ROWS) {
        let hits = result["hits"].as_array()?;
        let Some((hit, name)) = hits.iter().find_map(|h| {
            let name = h["documentation"].as_str().filter(|n| is_perl_module(n))?;
            Some((h, name))
        }) else {
            continue;
        };
        let version = hit["module"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|m| m["name"] == name)
            .and_then(|m| m["version"].as_str())
            .filter(|v| {
                v.len() <= 32
                    && v.chars()
                        .all(|c| c.is_ascii_digit() || matches!(c, '.' | '_' | 'v'))
            });
        let description: String = hit["abstract"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(300)
            .collect();
        found.push(json!({
            "name": name, "version": version, "description": description.trim(),
        }));
    }
    Some(found)
}

/// `GET /accounts/{username}/perl-modules/search?q=<words>`: CPAN modules by keyword.
pub async fn perl_search(query: &str) -> Result<Value> {
    static RE: OnceLock<Regex> = OnceLock::new();
    if !is_match(&RE, r"^[A-Za-z0-9_:. +-]{2,100}$", query) {
        return Err(unchanged(
            ErrorCode::Validation,
            "search for 2 to 100 letters, digits or module name characters",
        ));
    }
    let words = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("q", query)
        .append_pair("size", &CPAN_SEARCH_ROWS.to_string())
        .finish();
    let address = format!("{CPAN_SEARCH_URL}?{words}");
    let executor = LinuxHostExecutor::with_limits(10_000, CPAN_SEARCH_BYTES as usize);
    let answer = crate::alerts::https_get_bounded(&executor, &address, 8, CPAN_SEARCH_BYTES).await;
    let modules = match answer {
        Ok((200, text)) => cpan_results(&text),
        _ => None,
    };
    modules
        .map(|m| json!({ "query": query, "modules": m }))
        .ok_or_else(|| {
            xpanel_err_detail(
                ErrorCode::ServiceUnavailable,
                "the CPAN search is unavailable right now",
                &[
                    ("stateChanged", json!(false)),
                    ("reason", json!("cpan_search_unavailable")),
                ],
            )
        })
}

// ---------------------------------------------------------------- Images

pub const PYTHON: &str = "/usr/bin/python3";
const IMAGE_SECS: u32 = 60;

/// Size, pixel and time bounds live here and in the unit properties, so a hostile image cannot
/// outgrow the account's memory.
pub const IMAGE_SCRIPT: &str = r#"import json, os, sys
from PIL import Image
Image.MAX_IMAGE_PIXELS = 40000000
KINDS = {'png': 'PNG', 'jpg': 'JPEG', 'jpeg': 'JPEG', 'gif': 'GIF', 'bmp': 'BMP', 'webp': 'WEBP'}
def kind(name):
    return KINDS.get(os.path.splitext(name)[1][1:].lower())
def listing(folder):
    return [n for n in sorted(os.listdir(folder)) if kind(n) and os.path.isfile(os.path.join(folder, n)) and not os.path.islink(os.path.join(folder, n))][:200]
def opened(path):
    if os.path.getsize(path) > 52428800:
        raise ValueError('too large')
    return Image.open(path)
def write(image, path, fmt):
    image = image.convert('RGB') if fmt == 'JPEG' and image.mode not in ('RGB', 'L') else image
    temp = path + '.xpanel-tmp'
    image.save(temp, fmt)
    os.replace(temp, path)
    return {'path': path, 'width': image.width, 'height': image.height}
op, args = sys.argv[1], sys.argv[2:]
results = []
if op == 'read':
    with opened(args[0]) as image:
        results.append({'path': args[0], 'width': image.width, 'height': image.height})
elif op == 'thumbnail':
    folder, wide, high = args[0], int(args[1]), int(args[2])
    target = os.path.join(folder, 'thumbnails')
    os.makedirs(target, exist_ok=True)
    for name in listing(folder):
        with opened(os.path.join(folder, name)) as image:
            results.append(write(image.resize((max(1, image.width * wide // 100), max(1, image.height * high // 100))), os.path.join(target, 'tn_' + name), kind(name)))
elif op == 'scale':
    path, wide, high, keep = args[0], int(args[1]), int(args[2]), args[3]
    with opened(path) as image:
        resized = image.resize((wide, high))
        if keep:
            write(image, keep, kind(keep))
        results.append(write(resized, path, kind(path)))
elif op == 'convert':
    origin, extension = args[0], args[1]
    for path in ([os.path.join(origin, n) for n in listing(origin)] if os.path.isdir(origin) else [origin]):
        with opened(path) as image:
            results.append(write(image, os.path.splitext(path)[0] + '.' + extension, KINDS[extension]))
print(json.dumps({'results': results}))
"#;

/// A home-relative path of at most 16 segments, named in any language; no segment is `.`, `..`,
/// starts with `-`, or holds a control character or the `$` that `systemd-run` expands.
pub fn is_home_path(v: &str) -> bool {
    v.len() <= 1024
        && v.split('/').count() <= 16
        && v.split('/').all(|s| {
            !matches!(s, "" | "." | "..")
                && !s.starts_with('-')
                && s.len() <= 255
                && !s.contains(|c: char| c == '$' || c.is_control())
        })
}

/// The strict operation grammar; percent and pixel bounds stop a request from asking for a huge
/// output.
pub fn image_arguments(body: &Value) -> Result<Vec<String>> {
    let invalid = |m: &str| unchanged(ErrorCode::Validation, m);
    let path = |key: &str| -> Result<String> {
        body.get(key)
            .and_then(Value::as_str)
            .filter(|p| is_home_path(p))
            .map(str::to_owned)
            .ok_or_else(|| invalid("choose a path inside your home directory"))
    };
    let image = |key: &str| -> Result<String> {
        static RE: OnceLock<Regex> = OnceLock::new();
        let p = path(key)?;
        if is_match(&RE, r"(?i)\.(?:png|jpe?g|gif|bmp|webp)$", &p) {
            Ok(p)
        } else {
            Err(invalid("choose a PNG, JPG, GIF, BMP or WEBP image"))
        }
    };
    let whole = |key: &str, max: u64| -> Result<String> {
        body.get(key)
            .and_then(Value::as_u64)
            .filter(|n| (1..=max).contains(n))
            .map(|n| n.to_string())
            .ok_or_else(|| invalid("a size is out of range"))
    };
    Ok(match body.get("op").and_then(Value::as_str) {
        Some("read") => vec!["read".to_owned(), image("path")?],
        Some("thumbnail") => vec![
            "thumbnail".to_owned(),
            path("path")?,
            whole("widthPercent", 100)?,
            whole("heightPercent", 100)?,
        ],
        Some("scale") => vec![
            "scale".to_owned(),
            image("path")?,
            whole("width", 10_000)?,
            whole("height", 10_000)?,
            match body.get("keepAs") {
                None | Some(Value::Null) => String::new(),
                Some(_) => image("keepAs")?,
            },
        ],
        Some("convert") => {
            let format = body.get("format").and_then(Value::as_str);
            match format {
                Some(f @ ("png" | "jpg" | "gif" | "bmp" | "webp")) => {
                    vec!["convert".to_owned(), path("path")?, f.to_owned()]
                }
                _ => return Err(invalid("format must be png, jpg, gif, bmp or webp")),
            }
        }
        _ => return Err(invalid("unknown image operation")),
    })
}

pub fn image_argv(acc: &AccountRecord, args: &[String]) -> Result<Vec<String>> {
    let mut command = vec![
        PYTHON.to_owned(),
        "-I".to_owned(),
        "-c".to_owned(),
        IMAGE_SCRIPT.to_owned(),
    ];
    command.extend_from_slice(args);
    account_command(
        acc,
        &AccountRun {
            unit: None,
            cwd: None,
            env: vec![("HOME", acc.account.home.clone())],
            max_secs: IMAGE_SECS,
            properties: &["MemoryMax=256M", "TasksMax=8"],
            writable_home: true,
        },
        &command,
    )
}

/// `GET|POST /accounts/{username}/images`: Thumbnailer, Scaler and Converter as the account.
pub async fn images(
    state: &AgentAppState,
    acc: &AccountRecord,
    body: Option<&Value>,
) -> Result<Value> {
    let check = [PYTHON, "-I", "-c", "import PIL"].map(str::to_owned);
    let engine =
        Path::new(PYTHON).exists() && state.executor.run_command(&check).await.is_ok_and(|r| r.ok);
    let Some(body) = body else {
        return Ok(json!({ "context": { "accountId": acc.account.id }, "engine": engine }));
    };
    let args = image_arguments(body)?;
    require_active(acc)?;
    if !engine {
        return Err(host_gated(
            "image processing needs Python 3 with Pillow (python3-pil) on this server",
        ));
    }
    let writes = args[0] != "read";
    let runner = LinuxHostExecutor::with_limits(u64::from(IMAGE_SECS + 10) * 1000, 1024 * 1024);
    let out = runner.run_command(&image_argv(acc, &args)?).await?;
    if !out.ok {
        return Err(xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            "the image could not be processed; it may be too large or damaged",
            &[
                ("stateChanged", json!(writes)),
                ("reason", json!("image_failed")),
            ],
        ));
    }
    out.stdout
        .trim()
        .lines()
        .last()
        .and_then(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v["results"].is_array())
        .ok_or_else(|| {
            xpanel_err_detail(
                ErrorCode::ServiceUnavailable,
                "the image result could not be verified",
                &[
                    ("stateChanged", json!(writes)),
                    ("verificationRequired", json!(true)),
                ],
            )
        })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn account() -> AccountRecord {
        AccountRecord {
            account: xpanel_core::Account {
                id: "acc-1".to_owned(),
                username: "alice".to_owned(),
                uid: 2001,
                gid: 2001,
                home: "/home/alice".to_owned(),
                primary_domain: "alice.example.test".to_owned(),
                plan_id: "p1".to_owned(),
                owner_id: None,
                status: AccountStatus::Active,
                suspend_reason: None,
                contact_email: "alice@example.test".to_owned(),
                ipv4: "192.0.2.10".to_owned(),
                ipv6: None,
                shell: xpanel_core::ShellAccess::None,
                created_at: "2026-01-01T00:00:00Z".to_owned(),
            },
            extra: crate::ports::ExtendedAccountFields::default(),
        }
    }

    fn tail(argv: &[String]) -> &[String] {
        let at = argv.iter().position(|a| a == "--").expect("separator");
        &argv[at + 1..]
    }

    fn assert_confined(argv: &[String]) {
        assert_eq!(argv[0], SYSTEMD_RUN);
        for want in [
            "--uid=2001",
            "--gid=2001",
            "--property=Slice=xpanel-2001.slice",
            "--property=NoNewPrivileges=yes",
            "--property=ProtectSystem=strict",
            "--property=ReadWritePaths=/home/alice",
            "--working-directory=/home/alice",
            "--setenv=HOME=/home/alice",
        ] {
            assert!(argv.iter().any(|a| a == want), "{want} missing in {argv:?}");
        }
    }

    #[test]
    fn pear_runs_as_the_account_into_its_home() {
        let argv = pear_argv(
            &account(),
            OsFamily::Debian,
            "8.3",
            PearOp::Reinstall,
            "Mail_Mime",
        )
        .unwrap();
        assert_confined(&argv);
        assert!(argv.contains(&"--wait".to_owned()));
        assert!(argv.contains(&"--property=RuntimeMaxSec=170s".to_owned()));
        let t = tail(&argv);
        assert_eq!(t[0], "/usr/bin/php8.3");
        assert_eq!(t[1], "/usr/share/php/pearcmd.php");
        assert!(t.contains(&"php_dir=/home/alice/php".to_owned()));
        assert!(t.contains(&"temp_dir=/home/alice/.pear/temp".to_owned()));
        assert_eq!(&t[t.len() - 3..], ["install", "--force", "Mail_Mime"]);
        let rhel = pear_argv(&account(), OsFamily::Rhel, "8.2", PearOp::Remove, "Log").unwrap();
        assert_eq!(tail(&rhel)[0], "/opt/remi/php82/root/usr/bin/php");
        assert_eq!(tail(&rhel).last().unwrap(), "Log");
    }

    #[test]
    fn pear_refuses_option_injection_and_bad_requests() {
        for name in ["--force", "-d", "a b", "Mail/Mime", "", "Mail;rm", "1abc"] {
            assert!(!is_pear_package_name(name), "{name}");
            assert!(pear_argv(&account(), OsFamily::Debian, "8.3", PearOp::Install, name).is_err());
        }
        assert!(pear_argv(&account(), OsFamily::Debian, "-8.3", PearOp::Install, "Log").is_err());
        let rev = "a".repeat(64);
        for body in [
            json!({ "op": "install", "name": "--", "expectedRevision": rev }),
            json!({ "op": "install", "name": "Log", "expectedRevision": "x" }),
            json!({ "op": "install", "name": "Log", "expectedRevision": rev, "extra": 1 }),
            json!({ "op": "search", "query": "-x" }),
            json!({ "op": "run", "name": "Log", "expectedRevision": rev }),
            json!([]),
        ] {
            assert!(parse_pear_request(&body).is_err(), "{body}");
        }
        assert_eq!(
            parse_pear_request(&json!({ "op": "update", "name": "Log", "expectedRevision": rev }))
                .unwrap(),
            PearRequest {
                op: PearOp::Update,
                name: "Log".into(),
                expected_revision: Some(rev)
            }
        );
    }

    #[test]
    fn pear_registry_and_search_output_are_read() {
        let reg = r#"a:20:{s:7:"attribs";a:0:{}s:4:"name";s:9:"Mail_Mime";s:7:"version";a:2:{s:7:"release";s:6:"1.10.2";s:3:"api";s:5:"1.4.0";}}"#;
        assert_eq!(
            parse_pear_registry(reg),
            Some(("Mail_Mime".into(), "1.10.2".into()))
        );
        assert_eq!(parse_pear_registry("garbage"), None);
        let rows = parse_pear_search(
            "Retrieving data...0%\nMatched packages, channel pear.php.net:\n=======================================\nPackage Stable/(Latest) Local\nMail_Mime 1.10.12 (stable)        Mail_Mime provides classes\nMail_Old                         retired\n",
        );
        assert_eq!(
            rows,
            vec![
                json!({ "name": "Mail_Mime", "version": "1.10.12", "summary": "Mail_Mime provides classes" })
            ]
        );
    }

    #[test]
    fn perl_starts_cpanm_as_the_account_unit_into_perl5() {
        let argv = perl_argv(&account(), "uninstall", "JSON::Tiny").unwrap();
        assert_confined(&argv);
        assert_eq!(argv[2], "--unit=xpanel-perl-alice.service");
        assert!(argv.contains(&"--no-block".to_owned()));
        assert!(argv.contains(&"--collect".to_owned()));
        assert!(argv.contains(&"--property=Type=oneshot".to_owned()));
        assert!(argv.contains(&"--property=TimeoutStartSec=900s".to_owned()));
        assert_eq!(
            tail(&argv),
            [
                CPANM,
                "--uninstall",
                "--force",
                "--local-lib",
                "/home/alice/perl5",
                "JSON::Tiny"
            ]
        );
    }

    #[test]
    fn a_collected_unit_reports_the_result_of_its_latest_run() {
        let failed = format!(r#"{{"MESSAGE_ID":"{UNIT_FAILED_MESSAGE}"}}"#);
        let clean = format!(r#"{{"MESSAGE_ID":"{UNIT_DEACTIVATED_MESSAGE}"}}"#);
        let output = r#"{"MESSAGE":"cpanm output"}"#;
        assert_eq!(
            last_run_result(&format!("{clean}\n{output}\n{failed}\n{output}")),
            "failed"
        );
        assert_eq!(
            last_run_result(&format!("{failed}\n{output}\n{clean}")),
            "none"
        );
        assert_eq!(last_run_result(&format!("{output}\nnot json")), "none");
        assert_eq!(last_run_result(""), "none");
    }

    #[test]
    fn a_cpan_answer_lists_only_checked_module_names_and_versions() {
        let answer = json!({ "results": [
            { "hits": [{ "documentation": "JSON::Tiny", "abstract": "Minimal\nJSON",
                "module": [{ "name": "JSON::Tiny", "version": "0.58" }] }] },
            { "hits": [{ "documentation": "--help; rm", "module": [] }] },
            { "hits": [{ "documentation": "JSON::PP", "module": [{ "name": "JSON::PP", "version": "<b>" }] }] },
        ] });
        assert_eq!(
            cpan_results(&answer.to_string()).unwrap(),
            [
                json!({ "name": "JSON::Tiny", "version": "0.58", "description": "Minimal JSON" }),
                json!({ "name": "JSON::PP", "version": null, "description": "" }),
            ]
        );
        assert!(cpan_results("{}").is_none());
    }

    #[test]
    fn perl_refuses_option_injection_and_unknown_actions() {
        for module in [
            "--self-upgrade",
            "-n",
            "JSON:Tiny",
            "JSON::",
            "a b",
            "http://x/y.tar.gz",
            "",
        ] {
            assert!(!is_perl_module(module), "{module}");
            assert!(
                perl_argv(&account(), "install", module).is_err(),
                "{module}"
            );
        }
        assert!(perl_argv(&account(), "--mirror", "JSON::Tiny").is_err());
        assert!(perl_argv(&account(), "install", "Moose").is_ok());
    }

    #[test]
    fn images_run_pillow_as_the_account_with_memory_and_time_bounds() {
        let args = image_arguments(
            &json!({ "op": "scale", "path": "public_html/a.png", "width": 10, "height": 20, "keepAs": "public_html/a-orig.png" }),
        )
        .unwrap();
        assert_eq!(
            args,
            [
                "scale",
                "public_html/a.png",
                "10",
                "20",
                "public_html/a-orig.png"
            ]
        );
        let argv = image_argv(&account(), &args).unwrap();
        assert_confined(&argv);
        assert!(argv.contains(&"--property=MemoryMax=256M".to_owned()));
        assert!(argv.contains(&"--property=RuntimeMaxSec=60s".to_owned()));
        let t = tail(&argv);
        assert_eq!(&t[..3], [PYTHON, "-I", "-c"]);
        assert_eq!(&t[4..], args.as_slice());
    }

    #[test]
    fn images_refuse_paths_outside_the_home_and_option_injection() {
        for body in [
            json!({ "op": "read", "path": "../etc/a.png" }),
            json!({ "op": "read", "path": "/etc/a.png" }),
            json!({ "op": "read", "path": "--help.png" }),
            json!({ "op": "read", "path": "dir/-x.png" }),
            json!({ "op": "read", "path": "a.txt" }),
            json!({ "op": "read", "path": "$HOME.png" }),
            json!({ "op": "read", "path": "a\nb.png" }),
            json!({ "op": "thumbnail", "path": "img", "widthPercent": 0, "heightPercent": 50 }),
            json!({ "op": "scale", "path": "a.png", "width": 10001, "height": 1 }),
            json!({ "op": "convert", "path": "img", "format": "tiff" }),
            json!({ "op": "exec" }),
        ] {
            assert!(image_arguments(&body).is_err(), "{body}");
        }
        assert_eq!(
            image_arguments(&json!({ "op": "convert", "path": "img", "format": "webp" })).unwrap(),
            ["convert", "img", "webp"]
        );
        let named = "public_html/صور العيد/my photo (1).JPG";
        assert_eq!(
            image_arguments(&json!({ "op": "read", "path": named })).unwrap(),
            ["read", named]
        );
    }

    #[test]
    fn a_command_never_runs_as_a_system_user_or_outside_the_home() {
        let mut root = account();
        root.account.uid = 0;
        assert!(image_argv(&root, &["read".into(), "a.png".into()]).is_err());
        let run = AccountRun {
            unit: None,
            cwd: Some("/etc"),
            env: vec![],
            max_secs: 1,
            properties: &[],
            writable_home: true,
        };
        assert!(account_command(&account(), &run, &["/usr/bin/id".into()]).is_err());
    }
}
