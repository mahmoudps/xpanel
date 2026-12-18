//! Account Git repositories (cPanel Git Version Control). Every git command runs as the account
//! through `runuser`, with a fixed argv and a pinned safety configuration: no hooks, credential
//! helpers or transports other than HTTPS to a public address of another server. `.cpanel.yml`
//! deployment tasks run
//! as the account in its systemd slice with a runtime limit. Nothing here runs account content as
//! root, and every change is confirmed by reading the repository back.

use crate::error::{host_gated, xpanel_err, xpanel_err_detail};
use crate::executor::{CommandResult, LinuxHostExecutor};
use crate::ports::AccountRecord;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use xpanel_core::{ErrorCode, Result, ShellAccess};
use xpanel_os::git::{https_host, is_commit_hash, is_git_branch, is_git_path};

pub const GIT_BIN: &str = "/usr/bin/git";
pub const DEPLOY_FILE: &str = ".cpanel.yml";
const DEPLOY_SECONDS: u64 = 240;
const GIT_TIMEOUT_MS: u64 = 120_000;
const OUTPUT_BYTES: usize = 256 * 1024;
const BLOB_BYTES: u64 = 200 * 1024;
const MAX_BRANCHES: usize = 100;
const MAX_MATCHES: usize = 200;
const DEPLOY_FILE_BYTES: usize = 8192;
const MAX_TASKS: usize = 64;

/// Set on every command, so repository or user configuration cannot run programs or reach other
/// transports.
const SAFE_CONFIG: [&str; 17] = [
    "core.hooksPath=/dev/null",
    "core.fsmonitor=false",
    "core.pager=cat",
    "core.attributesFile=/dev/null",
    "credential.helper=",
    "credential.interactive=false",
    "protocol.allow=never",
    "protocol.https.allow=always",
    "protocol.file.allow=never",
    "protocol.ext.allow=never",
    "http.followRedirects=false",
    "http.sslVerify=true",
    "http.proxy=",
    "http.extraHeader=",
    "submodule.recurse=false",
    "gc.auto=0",
    "maintenance.auto=false",
];

/// One git command of this module; every value is checked when its argv is built.
pub enum GitCommand<'a> {
    Config,
    Branches,
    Head,
    Status,
    History,
    Init { branch: &'a str },
    Checkout { branch: &'a str },
    Clone { url: &'a str, address: IpAddr },
    Pull { url: &'a str, address: IpAddr },
    Blob { rev: &'a str, file: &'a str },
    Tree { rev: &'a str, dir: &'a str },
    Grep { rev: &'a str, text: &'a str },
}

fn invalid(msg: &str) -> xpanel_core::XpanelError {
    xpanel_err(ErrorCode::Validation, msg)
}

fn precondition(msg: impl Into<String>) -> xpanel_core::XpanelError {
    xpanel_err(ErrorCode::PreconditionFailed, msg)
}

fn is_view_rev(v: &str) -> bool {
    v == "HEAD" || is_git_branch(v) || is_commit_hash(v)
}

fn is_view_file(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 512
        && !v.starts_with([':', '/', '-'])
        && !v.chars().any(char::is_control)
        && v.split('/').all(|p| !p.is_empty() && p != "." && p != "..")
}

fn is_search_text(v: &str) -> bool {
    !v.trim().is_empty() && v.chars().count() <= 200 && !v.chars().any(char::is_control)
}

fn repo_dir(acc: &AccountRecord, path: &str) -> String {
    format!("{}/{path}", acc.account.home.trim_end_matches('/'))
}

/// The whole argv of `cmd` for the repository at `path` in the account home. It runs as the
/// account (through `runuser`), with a cleared environment and the safety configuration first.
pub fn git_argv(acc: &AccountRecord, path: &str, cmd: &GitCommand<'_>) -> Result<Vec<String>> {
    if !is_git_path(path) {
        return Err(invalid("invalid repository path"));
    }
    let home = xpanel_core::validation::validate_home(&acc.account.home, None)?;
    let dir = repo_dir(acc, path);
    let tail: Vec<String>;
    let mut pin = None;
    // Commands on an existing repository name its metadata, so git never finds a parent one.
    let mut bind_repository = true;
    let words = |w: &[&str]| w.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    match cmd {
        GitCommand::Config => {
            tail = words(&["config", "--local", "--no-includes", "--null", "--list"])
        }
        GitCommand::Branches => {
            tail = words(&[
                "for-each-ref",
                "--count=101",
                "--format=%(refname:short)%09%(objectname)%09%(HEAD)",
                "refs/heads/",
            ])
        }
        GitCommand::Head => tail = words(&["symbolic-ref", "--quiet", "--short", "HEAD"]),
        GitCommand::Status => {
            tail = words(&[
                "status",
                "--porcelain=v1",
                "--untracked-files=normal",
                "--ignore-submodules=all",
            ])
        }
        GitCommand::History => {
            tail = words(&[
                "log",
                "--max-count=20",
                "--no-decorate",
                "--no-show-signature",
                "--format=%H%x09%aI%x09%s",
            ])
        }
        GitCommand::Init { branch } => {
            if !is_git_branch(branch) {
                return Err(invalid("invalid branch name"));
            }
            bind_repository = false;
            tail = vec![
                "init".into(),
                "--template=".into(),
                format!("--initial-branch={branch}"),
                ".".into(),
            ];
        }
        GitCommand::Checkout { branch } => {
            if !is_git_branch(branch) {
                return Err(invalid("invalid branch name"));
            }
            tail = words(&["checkout", "--no-recurse-submodules", branch, "--"]);
        }
        GitCommand::Clone { url, address } | GitCommand::Pull { url, address } => {
            let host = https_host(url).ok_or_else(|| {
                invalid("use a public HTTPS repository URL without credentials, port, query or fragment")
            })?;
            if !xpanel_os::validate::is_public_address(address) {
                return Err(xpanel_err(
                    ErrorCode::Forbidden,
                    "the repository host does not resolve to a public address",
                ));
            }
            let ip = match address {
                IpAddr::V4(v4) => v4.to_string(),
                IpAddr::V6(v6) => format!("[{v6}]"),
            };
            // curl connects to the address checked here, never to a second DNS answer.
            pin = Some(format!("http.curloptResolve={host}:443:{ip}"));
            if matches!(cmd, GitCommand::Clone { .. }) {
                bind_repository = false;
                tail = words(&[
                    "clone",
                    "--no-local",
                    "--no-hardlinks",
                    "--no-recurse-submodules",
                    "--template=",
                    "--",
                    url,
                    ".",
                ]);
            } else {
                tail = words(&[
                    "pull",
                    "--ff-only",
                    "--no-rebase",
                    "--no-recurse-submodules",
                    "origin",
                ]);
            }
        }
        GitCommand::Blob { rev, file } => {
            if !is_view_rev(rev) || !is_view_file(file) {
                return Err(invalid("invalid revision or file"));
            }
            tail = vec!["cat-file".into(), "blob".into(), format!("{rev}:{file}")];
        }
        GitCommand::Tree { rev, dir } => {
            if !is_view_rev(rev) || !(dir.is_empty() || is_view_file(dir)) {
                return Err(invalid("invalid revision or directory"));
            }
            let spec = if dir.is_empty() {
                (*rev).to_owned()
            } else {
                format!("{rev}:{dir}")
            };
            tail = vec!["ls-tree".into(), "-z".into(), "--long".into(), spec];
        }
        GitCommand::Grep { rev, text } => {
            if !is_view_rev(rev) || !is_search_text(text) {
                return Err(invalid("invalid revision or search text"));
            }
            tail = words(&[
                "grep",
                "--line-number",
                "--null",
                "-I",
                "--fixed-strings",
                "--ignore-case",
                "-e",
                text,
                rev,
            ]);
        }
    }
    let mut argv = words(&[
        "/usr/bin/env",
        "-i",
        "PATH=/usr/bin:/bin",
        "LC_ALL=C",
        "GIT_TERMINAL_PROMPT=0",
        "GIT_CONFIG_NOSYSTEM=1",
        "GIT_CONFIG_GLOBAL=/dev/null",
        "GIT_LFS_SKIP_SMUDGE=1",
    ]);
    argv.push(format!("HOME={home}"));
    if bind_repository {
        argv.push(format!("GIT_DIR={dir}/.git"));
        argv.push(format!("GIT_WORK_TREE={dir}"));
    }
    argv.extend(words(&[GIT_BIN, "-C", &dir, "--no-pager"]));
    for c in SAFE_CONFIG.iter().map(|s| (*s).to_owned()).chain(pin) {
        argv.push("-c".into());
        argv.push(c);
    }
    argv.extend(tail);
    Ok(argv)
}

fn require_git() -> Result<()> {
    if std::path::Path::new(GIT_BIN).exists() {
        Ok(())
    } else {
        Err(host_gated(format!(
            "Git is not installed on this server ({GIT_BIN} is missing)"
        )))
    }
}

async fn run_git(acc: &AccountRecord, path: &str, cmd: &GitCommand<'_>) -> Result<CommandResult> {
    require_git()?;
    let argv = git_argv(acc, path, cmd)?;
    LinuxHostExecutor::with_limits(GIT_TIMEOUT_MS, OUTPUT_BYTES)
        .run_command_as(&argv, Some(&acc.account.username))
        .await
}

fn first_line(stderr: &str) -> String {
    stderr
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("no message")
        .chars()
        .take(300)
        .collect()
}

async fn git_ok(
    acc: &AccountRecord,
    path: &str,
    cmd: &GitCommand<'_>,
    what: &str,
) -> Result<String> {
    let res = run_git(acc, path, cmd).await?;
    if !res.ok {
        return Err(precondition(format!(
            "git could not {what}: {}",
            first_line(&res.stderr)
        )));
    }
    Ok(res.stdout)
}

/// This server's own addresses: its IP pool and every account's addresses.
pub fn own_addresses(snapshot: &crate::ports::StateSnapshot) -> BTreeSet<IpAddr> {
    let pool = snapshot.ip_pool.iter().map(|ip| ip.address.as_str());
    let accounts = snapshot
        .accounts
        .iter()
        .flat_map(|a| std::iter::once(a.account.ipv4.as_str()).chain(a.account.ipv6.as_deref()));
    pool.chain(accounts)
        .filter_map(|a| a.parse().ok())
        .collect()
}

/// The address to pin among a host's addresses: the first, when every one is a public address
/// of another server, as for a proxy project target.
pub fn pinnable(found: &[IpAddr], own: &BTreeSet<IpAddr>) -> Option<IpAddr> {
    let allowed = |ip: &IpAddr| xpanel_os::validate::is_public_address(ip) && !own.contains(ip);
    found.first().copied().filter(|_| found.iter().all(allowed))
}

/// Resolves the remote's host and checks that every address is public and not this server's.
async fn public_address(url: &str, own: &BTreeSet<IpAddr>) -> Result<IpAddr> {
    let host = https_host(url).ok_or_else(|| invalid("unsupported repository URL"))?;
    let found: Vec<IpAddr> = match tokio::net::lookup_host((host.as_str(), 443)).await {
        Ok(addrs) => addrs.map(|a| a.ip()).collect(),
        Err(_) => Vec::new(),
    };
    pinnable(&found, own).ok_or_else(|| {
        xpanel_err(
            ErrorCode::Forbidden,
            "the repository host does not resolve to a public address of another server",
        )
    })
}

/// Only git's own basic repository, remote and branch settings; includes, filters and
/// executable settings are refused. Returns the origin URL.
pub fn safe_config(text: &str) -> Result<Option<String>> {
    let unsupported = || {
        precondition(
            "repository contains unsupported configuration; hooks, filters and custom commands are disabled",
        )
    };
    if text.len() > 16384 {
        return Err(unsupported());
    }
    let mut seen = BTreeSet::new();
    let mut remote = None;
    for entry in text.split('\0').filter(|e| !e.is_empty()) {
        let (key, value) = entry.split_once('\n').ok_or_else(unsupported)?;
        let key = key.to_ascii_lowercase();
        if !seen.insert(key.clone()) {
            return Err(unsupported());
        }
        let ok = match key.as_str() {
            "core.repositoryformatversion" => value == "0",
            "core.bare" => value == "false",
            "core.filemode"
            | "core.logallrefupdates"
            | "core.ignorecase"
            | "core.precomposeunicode"
            | "core.symlinks" => matches!(value, "true" | "false"),
            "remote.origin.url" if https_host(value).is_some() => {
                remote = Some(value.to_owned());
                true
            }
            "remote.origin.fetch" => value == "+refs/heads/*:refs/remotes/origin/*",
            _ => match key.strip_prefix("branch.").and_then(|k| k.rsplit_once('.')) {
                Some((b, "remote")) => is_git_branch(b) && value == "origin",
                Some((b, "merge")) => {
                    is_git_branch(b) && value.strip_prefix("refs/heads/").is_some_and(is_git_branch)
                }
                _ => false,
            },
        };
        if !ok {
            return Err(unsupported());
        }
    }
    Ok(remote)
}

fn malformed() -> xpanel_core::XpanelError {
    precondition("Git returned output this panel cannot read")
}

fn parse_branches(text: &str) -> Result<Vec<Value>> {
    let mut seen = BTreeSet::new();
    let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
    if lines.len() > MAX_BRANCHES {
        return Err(precondition("repository exceeds the branch limit"));
    }
    lines
        .into_iter()
        .map(|line| {
            let f: Vec<&str> = line.split('\t').collect();
            match f.as_slice() {
                [name, hash, mark]
                    if is_git_branch(name)
                        && is_commit_hash(hash)
                        && matches!(*mark, "*" | " ")
                        && seen.insert(name.to_string()) =>
                {
                    Ok(json!({ "name": name, "hash": hash, "current": *mark == "*" }))
                }
                _ => Err(malformed()),
            }
        })
        .collect()
}

fn parse_history(text: &str) -> Result<Vec<Value>> {
    text.lines()
        .filter(|l| !l.is_empty())
        .map(|line| {
            let mut f = line.splitn(3, '\t');
            let (hash, at, subject) = (f.next().unwrap_or(""), f.next().unwrap_or(""), f.next());
            let subject = subject.ok_or_else(malformed)?;
            let at_ok =
                time::OffsetDateTime::parse(at, &time::format_description::well_known::Rfc3339)
                    .is_ok();
            if !is_commit_hash(hash) || !at_ok || subject.chars().count() > 500 {
                return Err(malformed());
            }
            let subject: String = subject
                .chars()
                .map(|c| {
                    if c.is_control()
                        || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                    {
                        '?'
                    } else {
                        c
                    }
                })
                .collect();
            Ok(json!({ "hash": hash, "at": at, "subject": subject }))
        })
        .collect()
}

/// The repository as the panel shows it: branch, HEAD commit, working tree state, local branches,
/// recent history and the HTTPS origin.
pub async fn inspect(acc: &AccountRecord, path: &str) -> Result<Value> {
    let remote =
        safe_config(&git_ok(acc, path, &GitCommand::Config, "read this repository").await?)?;
    let branches =
        parse_branches(&git_ok(acc, path, &GitCommand::Branches, "list branches").await?)?;
    let head = run_git(acc, path, &GitCommand::Head).await?;
    let branch = head.stdout.trim();
    if !head.ok || !is_git_branch(branch) {
        return Err(precondition("detached HEAD repositories are unsupported"));
    }
    let current = branches.iter().find(|b| b["current"] == true);
    if current.is_some_and(|c| c["name"] != branch) || (current.is_none() && !branches.is_empty()) {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            "repository changed during observation; read it again",
        ));
    }
    let status = git_ok(acc, path, &GitCommand::Status, "read the working tree").await?;
    let changed = status.lines().filter(|l| !l.is_empty()).count();
    let commits = match current {
        Some(_) => parse_history(&git_ok(acc, path, &GitCommand::History, "read history").await?)?,
        None => Vec::new(),
    };
    Ok(json!({
        "path": path,
        "branch": branch,
        "head": current.map(|c| c["hash"].clone()).unwrap_or(Value::Null),
        "dirty": changed > 0,
        "changedFiles": changed,
        "branches": branches,
        "commits": commits,
        "remote": remote,
    }))
}

/// The `deployment.tasks` list of `.cpanel.yml`: one shell line per item, nothing else of YAML.
pub fn deploy_tasks(text: &str) -> Result<Vec<String>> {
    let unsupported =
        || precondition("the deployment file needs a deployment: section with a tasks: list");
    if text.len() > DEPLOY_FILE_BYTES || text.contains('\0') {
        return Err(unsupported());
    }
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.is_empty() && *l != "---" && !l.trim_start().starts_with('#'))
        .collect();
    let indented = |l: &str, rest: &str| l.starts_with([' ', '\t']) && l.trim_start() == rest;
    if lines.first() != Some(&"deployment:") || !lines.get(1).is_some_and(|l| indented(l, "tasks:"))
    {
        return Err(unsupported());
    }
    let tasks = lines[2..]
        .iter()
        .map(|l| {
            l.starts_with([' ', '\t'])
                .then(|| l.trim_start().strip_prefix("- "))
                .flatten()
                .filter(|t| !t.trim().is_empty())
                .map(str::to_owned)
                .ok_or_else(unsupported)
        })
        .collect::<Result<Vec<_>>>()?;
    if tasks.is_empty() || tasks.len() > MAX_TASKS {
        return Err(unsupported());
    }
    Ok(tasks)
}

/// The deployment shell script. A rollback checks out the release commit for its tasks and
/// returns to the branch afterwards, whatever the tasks did.
pub fn deploy_script(branch: &str, head: &str, commit: &str, tasks: &[String]) -> String {
    let mut lines = vec![
        format!("export XPANEL_DEPLOY_COMMIT={commit}"),
        "export GIT_TERMINAL_PROMPT=0 GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null".to_owned(),
    ];
    let git = "/usr/bin/git -c core.hooksPath=/dev/null -c core.fsmonitor=false -c submodule.recurse=false";
    if head != commit {
        lines.push(format!(
            "trap '{git} checkout --quiet --no-recurse-submodules {branch} -- >/dev/null 2>&1' EXIT"
        ));
        lines.push(format!(
            "{git} checkout --quiet --detach --no-recurse-submodules {commit} --"
        ));
    }
    lines.extend(tasks.iter().cloned());
    lines.join("\n")
}

/// Runs the `.cpanel.yml` tasks of HEAD, or of `target` for a rollback, then reads the
/// repository back: it must be on its branch and commit again.
async fn deploy(acc: &AccountRecord, path: &str, target: Option<&str>) -> Result<Value> {
    if acc.account.shell == ShellAccess::None {
        return Err(xpanel_err(
            ErrorCode::Forbidden,
            "deployment tasks need shell access on the account",
        ));
    }
    let before = inspect(acc, path).await?;
    if before["dirty"] == true {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            "commit or discard the working tree changes before deploying",
        ));
    }
    let head = before["head"]
        .as_str()
        .ok_or_else(|| precondition("deployment needs a branch with at least one commit"))?
        .to_owned();
    let branch = before["branch"].as_str().unwrap_or_default().to_owned();
    let commit = target.unwrap_or(&head).to_owned();
    let blob = GitCommand::Blob {
        rev: &commit,
        file: DEPLOY_FILE,
    };
    let res = run_git(acc, path, &blob).await?;
    if !res.ok {
        return Err(precondition(format!(
            "commit {commit} has no {DEPLOY_FILE} deployment file"
        )));
    }
    let script = deploy_script(&branch, &head, &commit, &deploy_tasks(&res.stdout)?);
    let options = [
        format!("--working-directory={}", repo_dir(acc, path)),
        format!("--property=RuntimeMaxSec={DEPLOY_SECONDS}s"),
    ];
    let argv =
        crate::log_rotation::jailed(acc, &options, &["/bin/sh".into(), "-ec".into(), script])?;
    let run = LinuxHostExecutor::with_limits((DEPLOY_SECONDS + 20) * 1000, OUTPUT_BYTES)
        .run_command(&argv)
        .await?;
    if !run.ok {
        return Err(xpanel_err_detail(
            ErrorCode::ServiceUnavailable,
            format!(
                "a deployment task failed or did not finish in {DEPLOY_SECONDS} s; review the site before retrying: {}",
                first_line(&run.stderr)
            ),
            &[
                ("stateChanged", json!(true)),
                ("verificationRequired", json!(true)),
            ],
        ));
    }
    let after = inspect(acc, path).await?;
    if after["head"] != before["head"] || after["branch"] != before["branch"] {
        return Err(xpanel_err_detail(
            ErrorCode::ServiceUnavailable,
            "the deployment tasks left the repository on another commit; review it before retrying",
            &[
                ("stateChanged", json!(true)),
                ("verificationRequired", json!(true)),
            ],
        ));
    }
    let op = if target.is_some() {
        "rollback"
    } else {
        "deploy"
    };
    Ok(json!({ "selected": after, "deployed": { "commit": commit, "op": op } }))
}

fn field<'a>(body: &'a Value, key: &str) -> &'a str {
    body.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// Creates the repository directory as the account; it must not exist yet.
async fn create_directory(acc: &AccountRecord, path: &str) -> Result<()> {
    let argv = [
        "/usr/bin/mkdir".to_owned(),
        "-m".into(),
        "0750".into(),
        "--".into(),
        repo_dir(acc, path),
    ];
    let res = LinuxHostExecutor::default()
        .run_command_as(&argv, Some(&acc.account.username))
        .await?;
    if !res.ok {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            "choose a directory that does not exist yet, inside an existing folder",
        ));
    }
    Ok(())
}

fn left_for_review(path: &str, what: &str, stderr: &str) -> xpanel_core::XpanelError {
    xpanel_err_detail(
        ErrorCode::PreconditionFailed,
        format!(
            "git could not {what}: {}; the directory {path} was left for review",
            first_line(stderr)
        ),
        &[("stateChanged", json!(true))],
    )
}

/// One repository operation of the account: `inspect`, `init`, `clone`, `checkout`, `pull` or
/// `deploy`. Every change answers with the repository read back after it.
pub async fn operate(acc: &AccountRecord, own: &BTreeSet<IpAddr>, body: &Value) -> Result<Value> {
    let path = field(body, "path");
    if !is_git_path(path) {
        return Err(invalid("invalid repository path"));
    }
    require_git()?;
    let readback_mismatch = || {
        xpanel_err_detail(
            ErrorCode::ServiceUnavailable,
            "the repository did not read back as expected; review it before retrying",
            &[
                ("stateChanged", json!(true)),
                ("verificationRequired", json!(true)),
            ],
        )
    };
    match field(body, "op") {
        "inspect" => Ok(json!({ "selected": inspect(acc, path).await? })),
        "init" => {
            let branch = field(body, "branch");
            if !is_git_branch(branch) {
                return Err(invalid("invalid branch name"));
            }
            create_directory(acc, path).await?;
            let res = run_git(acc, path, &GitCommand::Init { branch }).await?;
            if !res.ok {
                return Err(left_for_review(path, "create the repository", &res.stderr));
            }
            let selected = inspect(acc, path).await?;
            if selected["branch"] != branch || selected["dirty"] == true {
                return Err(readback_mismatch());
            }
            Ok(json!({ "selected": selected }))
        }
        "clone" => {
            let url = field(body, "url");
            if https_host(url).is_none() {
                return Err(invalid(
                    "use a public HTTPS repository URL without credentials, port, query or fragment",
                ));
            }
            let address = public_address(url, own).await?;
            create_directory(acc, path).await?;
            let res = run_git(acc, path, &GitCommand::Clone { url, address }).await?;
            if !res.ok {
                return Err(left_for_review(path, "clone the repository", &res.stderr));
            }
            let selected = inspect(acc, path).await?;
            if selected["remote"] != url || selected["dirty"] == true {
                return Err(readback_mismatch());
            }
            Ok(json!({ "selected": selected }))
        }
        op @ ("checkout" | "pull") => {
            let expected = field(body, "expectedHead");
            if !is_commit_hash(expected) {
                return Err(invalid("a current commit is required"));
            }
            let before = inspect(acc, path).await?;
            if before["dirty"] == true || before["head"] != expected {
                return Err(xpanel_err(
                    ErrorCode::Conflict,
                    "repository changed or contains uncommitted changes; read it again",
                ));
            }
            let branch = field(body, "branch");
            let res = if op == "checkout" {
                let known = before["branches"]
                    .as_array()
                    .is_some_and(|b| b.iter().any(|b| b["name"] == branch));
                if !is_git_branch(branch) || !known {
                    return Err(invalid("choose an existing local branch"));
                }
                run_git(acc, path, &GitCommand::Checkout { branch }).await?
            } else {
                let url = before["remote"]
                    .as_str()
                    .ok_or_else(|| precondition("this repository has no supported HTTPS origin"))?;
                let address = public_address(url, own).await?;
                run_git(acc, path, &GitCommand::Pull { url, address }).await?
            };
            if !res.ok {
                return Err(precondition(format!(
                    "git could not {op}: {}",
                    first_line(&res.stderr)
                )));
            }
            let selected = inspect(acc, path).await?;
            let wrong_branch = op == "checkout" && selected["branch"] != branch;
            if wrong_branch || selected["dirty"] == true {
                return Err(readback_mismatch());
            }
            Ok(json!({ "selected": selected }))
        }
        "deploy" => {
            let target = body.get("targetCommit").and_then(Value::as_str);
            if target.is_some_and(|t| !is_commit_hash(t)) {
                return Err(invalid("a recorded target commit is required"));
            }
            deploy(acc, path, target).await
        }
        _ => Err(invalid("unsupported Git operation")),
    }
}

fn clean(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() && c != '\n' && c != '\t' {
                '?'
            } else {
                c
            }
        })
        .collect()
}

fn parse_tree(text: &str) -> Result<Vec<Value>> {
    let mut entries = text
        .split('\0')
        .filter(|e| !e.is_empty())
        .map(|entry| {
            let (meta, name) = entry.split_once('\t').ok_or_else(malformed)?;
            let f: Vec<&str> = meta.split_whitespace().collect();
            let [mode, kind, _hash, size] = f.as_slice() else {
                return Err(malformed());
            };
            if !matches!(*kind, "blob" | "tree" | "commit") {
                return Err(malformed());
            }
            let size = size.parse::<u64>().ok();
            Ok(json!({ "name": clean(name), "kind": kind, "mode": mode, "sizeBytes": size }))
        })
        .collect::<Result<Vec<_>>>()?;
    entries.sort_by_key(|e| {
        (
            e["kind"] != "tree",
            e["name"].as_str().unwrap_or_default().to_owned(),
        )
    });
    Ok(entries)
}

/// The read-only repository viewer: `tree`, `blob` and `grep` of a revision.
pub async fn view(acc: &AccountRecord, q: &BTreeMap<String, String>) -> Result<Value> {
    let get = |k: &str| q.get(k).map(String::as_str);
    let path = get("path").unwrap_or_default();
    let rev = get("rev").unwrap_or("HEAD");
    safe_config(&git_ok(acc, path, &GitCommand::Config, "read this repository").await?)?;
    match get("view").unwrap_or_default() {
        "tree" => {
            let dir = get("dir").unwrap_or_default();
            let out = git_ok(acc, path, &GitCommand::Tree { rev, dir }, "list files").await?;
            Ok(json!({ "view": "tree", "rev": rev, "dir": dir, "entries": parse_tree(&out)? }))
        }
        "blob" => {
            let file = get("file").unwrap_or_default();
            let (parent, name) = file.rsplit_once('/').unwrap_or(("", file));
            let listing = git_ok(
                acc,
                path,
                &GitCommand::Tree { rev, dir: parent },
                "list files",
            )
            .await?;
            let entry = parse_tree(&listing)?
                .into_iter()
                .find(|e| e["name"] == name && e["kind"] == "blob")
                .ok_or_else(|| {
                    xpanel_err(ErrorCode::NotFound, "file not found in this revision")
                })?;
            let size = entry["sizeBytes"].as_u64().unwrap_or(u64::MAX);
            let (state, text) = if size > BLOB_BYTES {
                ("too-large", None)
            } else {
                let text =
                    git_ok(acc, path, &GitCommand::Blob { rev, file }, "read the file").await?;
                if text.contains('\0') {
                    ("binary", None)
                } else {
                    ("text", Some(text))
                }
            };
            Ok(
                json!({ "view": "blob", "rev": rev, "file": file, "sizeBytes": size, "state": state, "text": text }),
            )
        }
        "grep" => {
            let text = get("text").unwrap_or_default();
            let res = run_git(acc, path, &GitCommand::Grep { rev, text }).await?;
            // git-grep(1) exits 1 when nothing matches: an answer, not a failure.
            if !res.ok && res.code != 1 {
                return Err(precondition(format!(
                    "git could not search: {}",
                    first_line(&res.stderr)
                )));
            }
            let matches: Vec<Value> = res
                .stdout
                .lines()
                .filter_map(|line| {
                    let (spec, rest) = line.split_once('\0')?;
                    let file = spec.split_once(':')?.1;
                    let (number, text) = rest.split_once(':')?;
                    Some(json!({ "file": clean(file), "line": number.parse::<u64>().ok()?, "text": clean(text) }))
                })
                .take(MAX_MATCHES)
                .collect();
            Ok(json!({ "view": "grep", "rev": rev, "matches": matches }))
        }
        _ => Err(invalid("unsupported Git viewer selector")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account() -> AccountRecord {
        serde_json::from_value(json!({
            "id": "a1", "username": "alice", "uid": 2001, "gid": 2001, "home": "/home/alice",
            "primaryDomain": "alice.example.test", "planId": "p1", "ownerId": null,
            "status": "active", "suspendReason": null, "contactEmail": "alice@example.test",
            "shell": "jailed", "ipv4": "203.0.113.10", "createdAt": "2026-01-01T00:00:00Z"
        }))
        .expect("account record")
    }

    const PUBLIC: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(140, 82, 112, 3));

    #[test]
    fn clone_argv_is_fixed_pinned_and_runs_without_hooks_or_prompts() {
        let argv = git_argv(
            &account(),
            "repositories/app",
            &GitCommand::Clone {
                url: "https://github.com/example/app.git",
                address: PUBLIC,
            },
        )
        .unwrap();
        assert_eq!(&argv[..3], ["/usr/bin/env", "-i", "PATH=/usr/bin:/bin"]);
        for needed in [
            "GIT_TERMINAL_PROMPT=0",
            "HOME=/home/alice",
            "core.hooksPath=/dev/null",
            "protocol.file.allow=never",
            "http.curloptResolve=github.com:443:140.82.112.3",
        ] {
            assert!(argv.iter().any(|a| a == needed), "{needed}: {argv:?}");
        }
        assert!(!argv.iter().any(|a| a.starts_with("GIT_DIR=")), "{argv:?}");
        let git = argv.iter().position(|a| a == GIT_BIN).unwrap();
        assert_eq!(
            &argv[git + 1..git + 3],
            ["-C", "/home/alice/repositories/app"]
        );
        assert_eq!(
            &argv[argv.len() - 8..],
            [
                "clone",
                "--no-local",
                "--no-hardlinks",
                "--no-recurse-submodules",
                "--template=",
                "--",
                "https://github.com/example/app.git",
                "."
            ]
        );
    }

    #[test]
    fn a_remote_pins_only_public_addresses_of_another_server() {
        let own: BTreeSet<IpAddr> = ["203.0.113.10".parse().unwrap()].into();
        let ips =
            |list: &[&str]| -> Vec<IpAddr> { list.iter().map(|a| a.parse().unwrap()).collect() };
        assert_eq!(
            pinnable(&ips(&["140.82.112.3", "2606:50c0:8000::153"]), &own),
            Some(PUBLIC)
        );
        for refused in [
            &["203.0.113.10"][..],
            &["140.82.112.3", "203.0.113.10"],
            &["140.82.112.3", "100.64.1.1"],
            &["198.18.0.9"],
            &["2002:cb00:710a::1"],
            &["64:ff9b::cb00:710a"],
            &[],
        ] {
            assert_eq!(pinnable(&ips(refused), &own), None, "{refused:?}");
        }
    }

    #[test]
    fn existing_repository_commands_name_their_metadata() {
        let argv = git_argv(&account(), "app", &GitCommand::Checkout { branch: "main" }).unwrap();
        assert!(argv.contains(&"GIT_DIR=/home/alice/app/.git".to_owned()));
        assert!(argv.contains(&"GIT_WORK_TREE=/home/alice/app".to_owned()));
        assert_eq!(
            &argv[argv.len() - 4..],
            ["checkout", "--no-recurse-submodules", "main", "--"]
        );
    }

    #[test]
    fn unsafe_remotes_addresses_options_and_paths_are_refused() {
        let acc = account();
        let clone = |url| {
            git_argv(
                &acc,
                "app",
                &GitCommand::Clone {
                    url,
                    address: PUBLIC,
                },
            )
        };
        for url in [
            "file:///etc/passwd",
            "/srv/repo.git",
            "ssh://git@github.com/example/app.git",
            "--upload-pack=touch /tmp/pwned",
            "https://github.com/example/app.git --upload-pack=x",
            "https://user:pw@github.com/example/app.git",
            "https://github.com:8443/example/app.git",
            "https://localhost/app.git",
            "https://10.0.0.5/app.git",
            "https://github.com/example/../app.git",
        ] {
            assert!(clone(url).is_err(), "{url}");
        }
        for private in [
            "10.0.0.5",
            "127.0.0.1",
            "169.254.169.254",
            "192.168.1.1",
            "::1",
            "fd00::1",
            "100.64.0.1",
            "198.18.0.1",
            "198.19.255.1",
            "64:ff9b::a00:5",
            "2002:a00:5::1",
            "::ffff:140.82.112.3",
        ] {
            let address: IpAddr = private.parse().unwrap();
            let err = git_argv(
                &acc,
                "app",
                &GitCommand::Clone {
                    url: "https://github.com/example/app.git",
                    address,
                },
            )
            .unwrap_err();
            assert_eq!(err.code, ErrorCode::Forbidden, "{private}");
        }
        for branch in [
            "-b",
            "--orphan=x",
            "-",
            "a..b",
            "HEAD",
            "x.lock",
            ".hidden",
            "a b",
        ] {
            assert!(
                git_argv(&acc, "app", &GitCommand::Checkout { branch }).is_err(),
                "{branch}"
            );
            assert!(
                git_argv(&acc, "app", &GitCommand::Init { branch }).is_err(),
                "{branch}"
            );
        }
        for path in [
            "", "-x", "../etc", "a/../b", ".git", "a/.ssh", "/abs", "a//b",
        ] {
            assert!(git_argv(&acc, path, &GitCommand::Status).is_err(), "{path}");
        }
        assert!(
            git_argv(
                &acc,
                "app",
                &GitCommand::Blob {
                    rev: "--output=/x",
                    file: "a"
                }
            )
            .is_err()
        );
        assert!(
            git_argv(
                &acc,
                "app",
                &GitCommand::Blob {
                    rev: "HEAD",
                    file: "-a"
                }
            )
            .is_err()
        );
        assert!(
            git_argv(
                &acc,
                "app",
                &GitCommand::Grep {
                    rev: "-O",
                    text: "x"
                }
            )
            .is_err()
        );
        // Search text always follows -e, so a leading dash is data.
        let grep = git_argv(
            &acc,
            "app",
            &GitCommand::Grep {
                rev: "main",
                text: "--open",
            },
        )
        .unwrap();
        assert_eq!(&grep[grep.len() - 3..], ["-e", "--open", "main"]);
    }

    #[test]
    fn repository_configuration_allows_only_basic_settings() {
        let ok = "core.repositoryformatversion\n0\0core.bare\nfalse\0remote.origin.url\nhttps://github.com/example/app.git\0remote.origin.fetch\n+refs/heads/*:refs/remotes/origin/*\0branch.main.remote\norigin\0branch.main.merge\nrefs/heads/main\0";
        assert_eq!(
            safe_config(ok).unwrap().as_deref(),
            Some("https://github.com/example/app.git")
        );
        for bad in [
            "core.fsmonitor\ntouch /tmp/x\0",
            "include.path\n/etc/gitconfig\0",
            "filter.x.smudge\nsh\0",
            "remote.origin.url\nfile:///srv/repo\0",
            "core.sshcommand\nsh\0",
            "core.bare\nfalse\0core.bare\nfalse\0",
        ] {
            assert!(safe_config(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn deployment_file_tasks_and_rollback_script() {
        let tasks = deploy_tasks(
            "---\ndeployment:\n  tasks:\n    - export DEPLOYPATH=/home/alice/public_html/\n    # copy\n    - /bin/cp -R site $DEPLOYPATH\n",
        )
        .unwrap();
        assert_eq!(
            tasks,
            [
                "export DEPLOYPATH=/home/alice/public_html/",
                "/bin/cp -R site $DEPLOYPATH"
            ]
        );
        assert!(deploy_tasks("deployment:\n  tasks:\n").is_err());
        assert!(deploy_tasks("tasks:\n  - x\n").is_err());
        assert!(deploy_tasks("deployment:\n  tasks:\n    - a\n  other: 1\n").is_err());
        let head = "a".repeat(40);
        let target = "b".repeat(40);
        let plain = deploy_script("main", &head, &head, &tasks);
        assert!(!plain.contains("checkout"), "{plain}");
        let rollback = deploy_script("main", &head, &target, &tasks);
        assert!(rollback.contains(&format!(
            "checkout --quiet --detach --no-recurse-submodules {target} --"
        )));
        assert!(rollback.contains("trap '/usr/bin/git -c core.hooksPath=/dev/null"));
        assert!(rollback.ends_with("/bin/cp -R site $DEPLOYPATH"));
    }

    #[test]
    fn deployment_runs_as_the_account_in_its_slice_with_a_runtime_limit() {
        let argv = crate::log_rotation::jailed(
            &account(),
            &["--property=RuntimeMaxSec=240s".to_owned()],
            &["/bin/sh".into(), "-ec".into(), "true".into()],
        )
        .unwrap();
        assert!(argv.contains(&"--uid=alice".to_owned()));
        assert!(argv.contains(&"--property=Slice=xpanel-2001.slice".to_owned()));
        let limit = argv
            .iter()
            .position(|a| a == "--property=RuntimeMaxSec=240s")
            .unwrap();
        assert!(limit < argv.iter().position(|a| a == "--").unwrap());
    }

    #[test]
    fn porcelain_parsers_refuse_malformed_output() {
        let hash = "0123456789abcdef0123456789abcdef01234567";
        let branches = parse_branches(&format!("main\t{hash}\t*\ndev\t{hash}\t \n")).unwrap();
        assert_eq!(
            branches[0],
            json!({ "name": "main", "hash": hash, "current": true })
        );
        assert!(parse_branches(&format!("-x\t{hash}\t*\n")).is_err());
        let history =
            parse_history(&format!("{hash}\t2026-12-16T10:00:00+00:00\tFix\x1b[31m\n")).unwrap();
        assert_eq!(history[0]["subject"], "Fix?[31m");
        assert!(parse_history("nothash\t2026\tx\n").is_err());
        let tree = parse_tree(&format!(
            "100644 blob {hash}      12\tREADME.md\0040000 tree {hash}       -\tsrc\0"
        ))
        .unwrap();
        assert_eq!(tree[0]["name"], "src");
        assert_eq!(tree[1]["sizeBytes"], 12);
    }
}
