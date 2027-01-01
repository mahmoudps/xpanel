//! Lifecycle & operations control CLI (`xpanel-ctl`).
//!
//! Pure-Rust replacement for `scripts/xpanel-ctl.mjs` supporting all §10.2.3
//! subcommands, exit codes (`0, 2, 3, 4, 5, 6, 7`), `--plan`, `--apply --yes`,
//! `--check`, and `--json`.

use std::io::{Write, stderr, stdout};
use std::path::{Path, PathBuf};

use nix::sys::signal::{SigHandler, Signal, signal};
use nix::sys::stat::{Mode, umask};
use nix::unistd::geteuid;
use xpanel_core::ApacheMpm;
use xpanel_core::completion::Typed;
use xpanel_lifecycle::error::{EXIT_OK, LifecycleError, Result};
use xpanel_lifecycle::inplace;
use xpanel_lifecycle::kernel_quota;
use xpanel_lifecycle::keys;
use xpanel_lifecycle::release;
use xpanel_lifecycle::tls;
use xpanel_lifecycle::transition::{
    self, ArtifactInput, InstallCommandOptions, LifecycleMode, LifecycleOutcome, LifecyclePaths,
    is_lower_hex_64, is_valid_semver,
};

const HELP: &str = "\
Usage: xpanel-ctl <command> [options]

Commands:
  help, version              Show usage or runtime versions
  status, doctor             Read lifecycle state and prerequisites
  install                    Plan or finalize a pure-Rust installation
  adopt                      Adopt an existing populated host preserving data
  update                     Check or apply updates within the current major version
  upgrade                    Plan or apply an explicit major-version upgrade
  rollback-release           Roll back to a specific installed release (--release VER)
  recover                    Plan or recover an interrupted lifecycle operation
  uninstall                  Plan or remove managed units/ingress preserving data
  verify-install-source      Verify authenticated release source and tree
  verify-install-ready       Verify full host runtime readiness
  releases prune             Remove old releases outside retention rules [--dry-run|--apply]
  tls <subcommand...>        Management TLS lifecycle (plan|apply|renew|status|verify|access)
  release <subcommand...>    Release packaging & verification (package|verify|extract|prune)
  kernel-package <args...>   Ubuntu kernel quota package helper (verify-deb|plan|apply-plan)
  quota-setup [path]         Verify and enable user disk quota on /home
  db migrate [--check]       Verify or apply SQLite operational migrations
  keys change                Replace the keys the panel's own programs share
  inplace <command...>       Turn this server and its panel into xPanel in place (inplace help)

Options:
  --plan                     Dry-run plan without mutating host state (default for change commands)
  --apply --yes              Apply changes on Linux root host
  --check                    Check update/migration state without mutating
  --json                     Emit structured JSON output
  --artifact FILE --sha256 HEX --signing-key FILE --key-id ID
  --artifact-dir DIR
  --release VER
  --db FILE
";

#[derive(Debug, Clone, Default)]
struct ParsedFlags {
    json: bool,
    plan: bool,
    apply: bool,
    yes: bool,
    check: bool,
    dry_run: bool,
    artifact: Option<String>,
    sha256: Option<String>,
    signing_key: Option<String>,
    key_id: Option<String>,
    artifact_dir: Option<String>,
    release: Option<String>,
    db_path: Option<String>,
    os_config_dir: Option<String>,
    os_release: Option<String>,
    render_unit: Option<String>,
    program_root: Option<String>,
    apache_mpm: Option<String>,
    php: Option<String>,
    with_mail: bool,
    with_dns: bool,
    with_ftp: bool,
    with_mariadb: bool,
    with_modsecurity: bool,
    quota_setup: bool,
}

fn take_val(args: &[String], idx: &mut usize, inline: Option<&str>, name: &str) -> Result<String> {
    let val = if let Some(v) = inline {
        v.to_string()
    } else {
        *idx += 1;
        args.get(*idx).cloned().ok_or_else(|| {
            LifecycleError::usage("MISSING_OPTION_VALUE", format!("{name} requires a value"))
        })?
    };
    if val.is_empty() || val.len() > 4096 || val.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(LifecycleError::usage(
            "INVALID_ARGUMENT",
            format!("invalid value for {name}"),
        ));
    }
    Ok(val)
}

fn parse_flags(args: &[String]) -> Result<(Vec<String>, ParsedFlags)> {
    let mut positionals = Vec::new();
    let mut flags = ParsedFlags::default();
    let mut i = 0usize;
    while i < args.len() {
        let arg = &args[i];
        if !arg.starts_with('-') {
            positionals.push(arg.clone());
            i += 1;
            continue;
        }
        let normalized = match arg.as_str() {
            "-h" => "--help",
            "-v" => "--version",
            other => other,
        };
        if !normalized.starts_with("--") || normalized == "--" {
            return Err(LifecycleError::usage(
                "UNKNOWN_OPTION",
                format!("unknown option '{arg}'"),
            ));
        }
        let (name, inline) = match normalized[2..].split_once('=') {
            Some((k, v)) => (k, Some(v)),
            None => (&normalized[2..], None),
        };
        match name {
            "help" => positionals.insert(0, "help".to_string()),
            "version" => positionals.insert(0, "version".to_string()),
            "json" => flags.json = true,
            "plan" => flags.plan = true,
            "apply" => flags.apply = true,
            "yes" => flags.yes = true,
            "check" => flags.check = true,
            "dry-run" => flags.dry_run = true,
            "with-mail" => flags.with_mail = true,
            "without-mail" => flags.with_mail = false,
            "with-dns" => flags.with_dns = true,
            "without-dns" => flags.with_dns = false,
            "with-ftp" => flags.with_ftp = true,
            "without-ftp" => flags.with_ftp = false,
            "with-mariadb" => flags.with_mariadb = true,
            "without-mariadb" => flags.with_mariadb = false,
            "with-modsecurity" => flags.with_modsecurity = true,
            "quota-setup" => flags.quota_setup = true,
            "artifact" => flags.artifact = Some(take_val(args, &mut i, inline, "--artifact")?),
            "sha256" => flags.sha256 = Some(take_val(args, &mut i, inline, "--sha256")?),
            "signing-key" => {
                flags.signing_key = Some(take_val(args, &mut i, inline, "--signing-key")?)
            }
            "key-id" => flags.key_id = Some(take_val(args, &mut i, inline, "--key-id")?),
            "artifact-dir" => {
                flags.artifact_dir = Some(take_val(args, &mut i, inline, "--artifact-dir")?)
            }
            "release" => flags.release = Some(take_val(args, &mut i, inline, "--release")?),
            "db" => flags.db_path = Some(take_val(args, &mut i, inline, "--db")?),
            "os-config" => {
                flags.os_config_dir = Some(take_val(args, &mut i, inline, "--os-config")?)
            }
            "os-release" => {
                flags.os_release = Some(take_val(args, &mut i, inline, "--os-release")?)
            }
            "render-unit" => {
                flags.render_unit = Some(take_val(args, &mut i, inline, "--render-unit")?)
            }
            "program-root" => {
                flags.program_root = Some(take_val(args, &mut i, inline, "--program-root")?)
            }
            "apache-mpm" => {
                flags.apache_mpm = Some(take_val(args, &mut i, inline, "--apache-mpm")?)
            }
            "php" => flags.php = Some(take_val(args, &mut i, inline, "--php")?),
            other => {
                return Err(LifecycleError::usage(
                    "UNKNOWN_OPTION",
                    format!("unknown option '--{other}'"),
                ));
            }
        }
        i += 1;
    }
    Ok((positionals, flags))
}

fn parse_artifact_opt(flags: &ParsedFlags, required: bool) -> Result<Option<ArtifactInput>> {
    let present = [
        flags.artifact.is_some(),
        flags.sha256.is_some(),
        flags.signing_key.is_some(),
        flags.key_id.is_some(),
    ];
    let count = present.iter().filter(|&&b| b).count();
    if count == 0 {
        if required {
            return Err(LifecycleError::usage(
                "ARTIFACT_PROOF_REQUIRED",
                "requires --artifact, --sha256, --signing-key, and --key-id",
            ));
        }
        return Ok(None);
    }
    if count != 4 {
        return Err(LifecycleError::usage(
            "INCOMPLETE_ARTIFACT_PROOF",
            "--artifact, --sha256, --signing-key, and --key-id must all be provided together",
        ));
    }
    let sha = flags.sha256.as_ref().unwrap().to_ascii_lowercase();
    if !is_lower_hex_64(&sha) {
        return Err(LifecycleError::usage(
            "INVALID_ARCHIVE_SHA256",
            "--sha256 must be 64 hex characters",
        ));
    }
    let key_id = flags.key_id.as_ref().unwrap();
    if key_id.is_empty()
        || key_id.len() > 64
        || !key_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(LifecycleError::usage("INVALID_KEY_ID", "invalid --key-id"));
    }
    Ok(Some(ArtifactInput {
        path: PathBuf::from(flags.artifact.as_ref().unwrap()),
        expected_archive_sha256: sha,
        signing_key_path: PathBuf::from(flags.signing_key.as_ref().unwrap()),
        key_id: key_id.clone(),
    }))
}

fn resolve_change_mode(flags: &ParsedFlags, allow_check: bool) -> Result<LifecycleMode> {
    let count = [flags.plan, flags.apply, flags.check]
        .iter()
        .filter(|&&b| b)
        .count();
    if count > 1 {
        return Err(LifecycleError::usage(
            "CONFLICTING_MODES",
            "choose at most one of --plan, --apply, --check",
        ));
    }
    if flags.check && !allow_check {
        return Err(LifecycleError::usage(
            "CHECK_NOT_SUPPORTED",
            "--check is only supported for update and db migrate",
        ));
    }
    if flags.yes && !flags.apply {
        return Err(LifecycleError::usage(
            "YES_REQUIRES_APPLY",
            "--yes requires --apply",
        ));
    }
    if flags.apply && !flags.yes {
        return Err(LifecycleError::usage(
            "APPLY_REQUIRES_YES",
            "--apply requires --yes",
        ));
    }
    if flags.apply {
        if !cfg!(target_os = "linux") || !geteuid().is_root() {
            return Err(LifecycleError::prerequisite(
                "ROOT_LINUX_REQUIRED",
                "--apply requires root on Linux",
            ));
        }
        Ok(LifecycleMode::Apply)
    } else if flags.check {
        Ok(LifecycleMode::Check)
    } else {
        Ok(LifecycleMode::Plan)
    }
}

fn wrap_subcommand_value(
    default_code: &str,
    default_outcome: &str,
    val: serde_json::Value,
) -> LifecycleOutcome {
    if let Some(obj) = val.as_object()
        && let (Some(code), Some(outcome), Some(details)) = (
            obj.get("code").and_then(|v| v.as_str()),
            obj.get("outcome").and_then(|v| v.as_str()),
            obj.get("details"),
        )
    {
        return LifecycleOutcome::ok(code, outcome, details.clone());
    }
    LifecycleOutcome::ok(default_code, default_outcome, val)
}

pub fn dispatch(
    raw_args: &[String],
) -> std::result::Result<(LifecycleOutcome, bool, bool), (LifecycleError, bool)> {
    let want_json = raw_args.iter().any(|a| a == "--json");
    if raw_args.is_empty() {
        return Ok((
            LifecycleOutcome::ok("HELP", "read", serde_json::json!({ "usage": HELP })),
            want_json,
            true,
        ));
    }

    // Delegated sub-CLIs pass through raw trailing arguments directly.
    match raw_args[0].as_str() {
        "tls" => {
            let outcome_kind = match raw_args.get(1).map(String::as_str) {
                Some("plan") => "planned",
                Some("status" | "verify") => "read",
                _ => "committed",
            };
            return tls::run_tls_command(&raw_args[1..])
                .map(|v| {
                    (
                        wrap_subcommand_value("TLS_COMMAND_OK", outcome_kind, v),
                        want_json,
                        false,
                    )
                })
                .map_err(|e| (e, want_json));
        }
        "release" => {
            let outcome_kind = match raw_args.get(1).map(String::as_str) {
                Some("verify") => "read",
                _ => "committed",
            };
            return release::run_release_command(&raw_args[1..])
                .map(|v| {
                    (
                        wrap_subcommand_value("RELEASE_COMMAND_OK", outcome_kind, v),
                        want_json,
                        false,
                    )
                })
                .map_err(|e| (e, want_json));
        }
        "kernel-package" => {
            return kernel_quota::run_kernel_package(&raw_args[1..])
                .map(|v| {
                    (
                        wrap_subcommand_value("KERNEL_PACKAGE_OK", "committed", v),
                        want_json,
                        false,
                    )
                })
                .map_err(|e| (e, want_json));
        }
        "quota-setup" => {
            let outcome_kind = if raw_args.iter().any(|a| a == "--apply") {
                "committed"
            } else if raw_args.iter().any(|a| a == "--check") {
                "read"
            } else {
                "planned"
            };
            return kernel_quota::run_quota_setup(&raw_args[1..])
                .map(|v| {
                    (
                        wrap_subcommand_value("QUOTA_SETUP_OK", outcome_kind, v),
                        want_json,
                        false,
                    )
                })
                .map_err(|e| (e, want_json));
        }
        _ => {}
    }

    let (pos, flags) = parse_flags(raw_args).map_err(|e| (e, want_json))?;
    let json = flags.json;
    let cmd = pos.first().map(String::as_str).unwrap_or("help");

    let mut paths = LifecyclePaths::default();
    if let Some(os_rel) = &flags.os_release {
        paths.os_release_path = PathBuf::from(os_rel);
    }

    let outcome = match cmd {
        "help" => {
            return Ok((
                LifecycleOutcome::ok("HELP", "read", serde_json::json!({ "usage": HELP })),
                json,
                true,
            ));
        }
        "version" => LifecycleOutcome::ok(
            "CLI_VERSION",
            "read",
            serde_json::json!({
                "version": env!("CARGO_PKG_VERSION"),
                "runtimeMode": transition::RUNTIME_MODE_RUST,
                "target": transition::TARGET_LINUX_X64,
            }),
        ),
        "status" => transition::status(&paths).map_err(|e| (e, json))?,
        "doctor" => transition::doctor(&paths).map_err(|e| (e, json))?,
        "verify-install-source" => {
            let art = parse_artifact_opt(&flags, true)
                .map_err(|e| (e, json))?
                .unwrap();
            let dir = flags.artifact_dir.as_ref().ok_or_else(|| {
                (
                    LifecycleError::usage(
                        "ARTIFACT_DIRECTORY_REQUIRED",
                        "verify-install-source requires --artifact-dir",
                    ),
                    json,
                )
            })?;
            transition::verify_install_source(&paths, &art, Path::new(dir))
                .map_err(|e| (e, json))?
        }
        "verify-install-ready" => {
            let art = parse_artifact_opt(&flags, true)
                .map_err(|e| (e, json))?
                .unwrap();
            let dir = flags.artifact_dir.as_ref().ok_or_else(|| {
                (
                    LifecycleError::usage(
                        "ARTIFACT_DIRECTORY_REQUIRED",
                        "verify-install-ready requires --artifact-dir",
                    ),
                    json,
                )
            })?;
            transition::verify_install_ready(&paths, &art, Path::new(dir)).map_err(|e| (e, json))?
        }
        "install" => {
            if flags.render_unit.is_some() || flags.os_config_dir.is_some() || flags.quota_setup {
                let mpm = match flags.apache_mpm.as_deref() {
                    Some("prefork") => ApacheMpm::Prefork,
                    _ => ApacheMpm::Itk,
                };
                let opts = InstallCommandOptions {
                    mode: LifecycleMode::Apply,
                    artifact: None,
                    program_root: flags.program_root.clone(),
                    os_config_dir: flags.os_config_dir.clone().map(PathBuf::from),
                    apache_mpm: mpm,
                    php_version: flags.php.clone().unwrap_or_else(|| "8.3".to_string()),
                    with_mail: flags.with_mail,
                    with_dns: flags.with_dns,
                    with_ftp: flags.with_ftp,
                    with_mariadb: flags.with_mariadb,
                    with_modsecurity: flags.with_modsecurity,
                    render_unit: flags.render_unit.clone(),
                    run_quota_setup: flags.quota_setup,
                };
                let res = transition::install(&paths, &opts).map_err(|e| (e, json))?;
                if !json {
                    if let Some(content) = res.details.get("content").and_then(|v| v.as_str()) {
                        print!("{content}");
                        return Ok((res, json, false));
                    }
                    if let Some(steps) = res.details.get("steps").and_then(|v| v.as_str()) {
                        print!("{steps}");
                        return Ok((res, json, false));
                    }
                }
                res
            } else {
                let mode = resolve_change_mode(&flags, false).map_err(|e| (e, json))?;
                let art = parse_artifact_opt(&flags, mode == LifecycleMode::Apply)
                    .map_err(|e| (e, json))?;
                let opts = InstallCommandOptions {
                    mode,
                    artifact: art,
                    program_root: flags.program_root.clone(),
                    ..Default::default()
                };
                transition::install(&paths, &opts).map_err(|e| (e, json))?
            }
        }
        "adopt" => {
            let mode = resolve_change_mode(&flags, false).map_err(|e| (e, json))?;
            let art = parse_artifact_opt(&flags, true)
                .map_err(|e| (e, json))?
                .unwrap();
            transition::adopt(&paths, &art, mode == LifecycleMode::Apply).map_err(|e| (e, json))?
        }
        "update" | "upgrade" => {
            let mode = resolve_change_mode(&flags, cmd == "update").map_err(|e| (e, json))?;
            let art = parse_artifact_opt(&flags, false).map_err(|e| (e, json))?;
            if mode == LifecycleMode::Apply && art.is_none() && flags.release.is_none() {
                return Err((
                    LifecycleError::usage(
                        "ARTIFACT_PROOF_REQUIRED",
                        "applying update/upgrade requires --artifact proof or --release",
                    ),
                    json,
                ));
            }
            if mode == LifecycleMode::Check {
                transition::status(&paths).map_err(|e| (e, json))?
            } else {
                transition::upgrade(
                    &paths,
                    art.as_ref(),
                    flags.release.as_deref(),
                    None,
                    mode == LifecycleMode::Apply,
                )
                .map_err(|e| (e, json))?
            }
        }
        "rollback-release" => {
            let mode = resolve_change_mode(&flags, false).map_err(|e| (e, json))?;
            let ver = flags.release.as_deref().ok_or_else(|| {
                (
                    LifecycleError::usage(
                        "RELEASE_REQUIRED",
                        "rollback-release requires --release VERSION",
                    ),
                    json,
                )
            })?;
            if !is_valid_semver(ver) {
                return Err((
                    LifecycleError::usage("INVALID_RELEASE", "invalid semver for --release"),
                    json,
                ));
            }
            transition::rollback(&paths, ver, mode == LifecycleMode::Apply)
                .map_err(|e| (e, json))?
        }
        "recover" => {
            let mode = resolve_change_mode(&flags, false).map_err(|e| (e, json))?;
            transition::recover(&paths, mode == LifecycleMode::Apply).map_err(|e| (e, json))?
        }
        "uninstall" => {
            let mode = resolve_change_mode(&flags, false).map_err(|e| (e, json))?;
            transition::uninstall(&paths, mode == LifecycleMode::Apply).map_err(|e| (e, json))?
        }
        "releases" => {
            let sub = pos.get(1).map(String::as_str).unwrap_or("");
            if sub != "prune" {
                return Err((
                    LifecycleError::usage(
                        "RELEASES_ACTION_REQUIRED",
                        "releases requires 'prune' subcommand",
                    ),
                    json,
                ));
            }
            let dry_run = flags.dry_run || !flags.apply;
            if !dry_run && (!cfg!(target_os = "linux") || !geteuid().is_root()) {
                return Err((
                    LifecycleError::prerequisite(
                        "ROOT_LINUX_REQUIRED",
                        "releases prune --apply requires root on Linux",
                    ),
                    json,
                ));
            }
            let val = release::prune_releases(dry_run).map_err(|e| (e, json))?;
            wrap_subcommand_value(
                "RELEASE_RETENTION_OK",
                if dry_run { "planned" } else { "committed" },
                val,
            )
        }
        "keys" => {
            if pos.get(1).map(String::as_str) != Some("change") {
                return Err((
                    LifecycleError::usage("KEYS_ACTION_REQUIRED", "keys requires 'change'"),
                    json,
                ));
            }
            let mode = resolve_change_mode(&flags, false).map_err(|e| (e, json))?;
            keys::change(&paths, mode == LifecycleMode::Apply).map_err(|e| (e, json))?
        }
        "db" => {
            let sub = pos.get(1).map(String::as_str).unwrap_or("");
            if sub != "migrate" {
                return Err((
                    LifecycleError::usage("DB_ACTION_REQUIRED", "db requires 'migrate' subcommand"),
                    json,
                ));
            }
            let db_path = flags
                .db_path
                .as_deref()
                .map(PathBuf::from)
                .unwrap_or(paths.control_db);
            transition::db_migrate(&db_path, flags.check).map_err(|e| (e, json))?
        }
        other => {
            return Err((
                LifecycleError::usage("UNKNOWN_COMMAND", format!("unknown command '{other}'")),
                json,
            ));
        }
    };

    Ok((outcome, json, false))
}

/// `xpanel-ctl inplace ...`: every command but `help` needs root on Linux.
fn inplace_command(args: &[String]) -> Result<(LifecycleOutcome, String)> {
    // What a run makes for others to read must not depend on its caller: a hardened root shell has 077.
    umask(Mode::from_bits_truncate(0o022));
    if inplace::cli::needs_root(args) && (!cfg!(target_os = "linux") || !geteuid().is_root()) {
        return Err(LifecycleError::prerequisite(
            "ROOT_LINUX_REQUIRED",
            "xpanel-ctl inplace requires root on Linux",
        ));
    }
    // A connection that drops must not end a run: its terminal is gone then, not the server.
    // SAFETY: ignoring a signal installs no handler.
    unsafe { signal(Signal::SIGHUP, SigHandler::SigIgn) }.map_err(|e| {
        LifecycleError::io("ignore the end of the terminal", std::io::Error::from(e))
    })?;
    let trial = std::env::var(inplace::cli::TRIAL_ENV).ok();
    let (host, parts) = (inplace::system::SystemHost, inplace::parts::live_parts()?);
    inplace::cli::trial_only(args, trial.as_deref(), &host, parts.as_ref())?;
    inplace::cli::run(args, &host, parts.as_ref())
}

/// What Tab offers at `typed`: the commands and options the help names. bash offers file names where
/// these have none.
fn offers(typed: &Typed) -> Vec<String> {
    let mut before: Vec<&str> = (typed.before.iter().map(String::as_str))
        .take_while(|word| *word != "--")
        .filter(|word| !word.starts_with('-'))
        .collect();
    let mut help = HELP;
    if before.first() == Some(&"inplace") {
        before.remove(0);
        help = inplace::cli::USAGE;
    }
    let (commands, common) = help.split_once("\nOptions:").unwrap_or((help, "--json"));
    // A command's line: its names, what follows them, and after two spaces what it does.
    let lines = (commands.lines())
        .filter_map(|line| line.strip_prefix("  "))
        .map(|line| line.split_once("  ").unwrap_or((line, "")));
    let lines = lines.filter(|(usage, _)| usage.starts_with(|c: char| c.is_ascii_lowercase()));
    let names = |usage: &str| -> Vec<String> {
        let names = usage.split(", ").filter_map(|name| name.split(' ').next());
        names.map(str::to_owned).collect()
    };
    let Some(command) = before
        .first()
        .filter(|_| before.len() == 1 || typed.word.starts_with('-'))
    else {
        let all = lines.flat_map(|(usage, _)| names(usage));
        let first = all.filter(|_| before.is_empty() && !typed.word.starts_with('-'));
        return first.map(|name| format!("{name} ")).collect();
    };
    let of_command: String = (lines.filter(|(usage, _)| names(usage).iter().any(|n| n == command)))
        .map(|(usage, what)| format!("{usage} {what}\n"))
        .collect();
    let words = |text: &str, option: bool| -> Vec<String> {
        text.split(|c: char| !c.is_ascii_lowercase() && c != '-')
            .filter(|word| word.starts_with("--") == option && word.len() > 2)
            .map(|word| format!("{word} "))
            .collect()
    };
    if typed.word.starts_with('-') {
        return [words(&of_command, true), words(common, true)].concat();
    }
    // Its second word: `releases prune`, or one of `(plan|apply)`.
    let choices = of_command.rsplit_once('(').map(|(_, rest)| rest);
    match choices.filter(|rest| rest.contains('|')) {
        Some(rest) => words(rest, false),
        None => (of_command.split(' ').nth(1).into_iter())
            .filter(|word| !word.is_empty() && word.bytes().all(|b| b.is_ascii_lowercase()))
            .map(|word| format!("{word} "))
            .collect(),
    }
}

/// Prints an in-place command's answer and ends with its exit code.
fn inplace_main(args: &[String]) -> ! {
    let json = args
        .iter()
        .take_while(|a| *a != "--")
        .any(|a| a == "--json");
    let (outcome, text) = match inplace_command(args) {
        Ok(answer) => answer,
        Err(err) => {
            let outcome = LifecycleOutcome::from_error(&err);
            let text = format!("{}: {}\n", outcome.code, outcome.message);
            (outcome, text)
        }
    };
    // The answer can go to a file on a disk that is full: the exit code still says how it ended.
    let _ = if json {
        writeln!(stdout(), "{}", serde_json::json!(outcome))
    } else if outcome.exit_code == EXIT_OK {
        write!(stdout(), "{text}")
    } else {
        write!(stderr(), "{text}")
    };
    std::process::exit(outcome.exit_code);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(typed) = Typed::from_env(&args) {
        print!("{}", typed.answer(offers(&typed)));
        return;
    }
    if args.first().is_some_and(|a| a == "inplace") {
        inplace_main(&args[1..]);
    }
    match dispatch(&args) {
        Ok((outcome, json, is_help)) => {
            if is_help {
                if json {
                    println!("{}", serde_json::to_string(&outcome).unwrap_or_default());
                } else {
                    print!("{HELP}");
                }
            } else if json {
                println!("{}", serde_json::to_string(&outcome).unwrap_or_default());
            } else {
                // Note: --render-unit / --os-config already printed raw output when non-json
                if !args
                    .iter()
                    .any(|a| a.starts_with("--render-unit") || a.starts_with("--os-config"))
                {
                    println!("{}: {}", outcome.code, outcome.message);
                    if !outcome.details.is_null() {
                        println!("{}", outcome.details);
                    }
                }
            }
            std::process::exit(EXIT_OK);
        }
        Err((err, json)) => {
            let outcome = LifecycleOutcome::from_error(&err);
            if json {
                println!("{}", serde_json::to_string(&outcome).unwrap_or_default());
            } else {
                eprintln!("{}: {}", outcome.code, outcome.message);
            }
            std::process::exit(err.exit_code());
        }
    }
}

#[cfg(test)]
#[path = "../test_dir.rs"]
mod test_dir;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_usage_and_exit_codes_match_contract() {
        let err = dispatch(&["unknown-cmd".to_string()]).unwrap_err().0;
        assert_eq!(err.exit_code(), 2);

        let err_apply = dispatch(&["upgrade".to_string(), "--apply".to_string()])
            .unwrap_err()
            .0;
        assert_eq!(err_apply.exit_code(), 2);
        assert_eq!(err_apply.code(), "APPLY_REQUIRES_YES");

        let (ver, json, _) = dispatch(&["version".to_string(), "--json".to_string()]).unwrap();
        assert_eq!(ver.exit_code, 0);
        assert!(json);
        assert_eq!(ver.details["runtimeMode"], "rust-native");
    }

    #[test]
    fn tab_offers_what_the_help_names() {
        let tab = |line: &str| {
            let word = line.rsplit(' ').next().unwrap();
            let typed = Typed::read(line, line.len(), "xpanel-ctl", word);
            let answer = typed.answer(offers(&typed));
            answer.lines().map(str::to_owned).collect::<Vec<_>>()
        };
        for command in ["help ", "version ", "tls ", "inplace ", "releases "] {
            assert!(
                tab("xpanel-ctl ").contains(&command.to_owned()),
                "{command}"
            );
        }
        assert_eq!(tab("xpanel-ctl up"), ["update ", "upgrade "]);
        let tls = ["plan ", "apply ", "renew ", "status ", "verify ", "access "];
        assert_eq!(tab("xpanel-ctl tls "), tls);
        assert_eq!(tab("xpanel-ctl releases "), ["prune "]);
        assert_eq!(tab("xpanel-ctl db migrate --ch")[0], "--check ");
        assert!(tab("xpanel-ctl status x").is_empty());
        assert_eq!(tab("xpanel-ctl inplace r"), ["rollback "]);
        assert_eq!(tab("xpanel-ctl inplace apply --d"), ["--dry-run "]);
        assert!(tab("xpanel-ctl inplace apply --run-id ").is_empty());
    }

    #[test]
    fn inplace_help_needs_no_root_and_a_wrong_command_is_a_usage_error() {
        let (help, text) = inplace_command(&["help".to_string()]).unwrap();
        assert_eq!(help.code, "HELP");
        assert!(text.contains("inplace <command>"));
        let err = inplace_command(&["remove".to_string()]).unwrap_err();
        assert_eq!(err.exit_code(), 2);
        let own = std::fs::read_to_string("/proc/self/status").unwrap();
        assert!(own.contains("\nUmask:\t0022\n"));
    }

    #[test]
    fn cli_db_migrate_works_on_temp_db() {
        let dir = test_dir::TestDir::new("xpanel-ctl-db");
        let db_path = dir.join("control.db");
        let (out, _, _) = dispatch(&[
            "db".to_string(),
            "migrate".to_string(),
            "--db".to_string(),
            db_path.to_string_lossy().to_string(),
            "--json".to_string(),
        ])
        .unwrap();
        assert_eq!(out.exit_code, 0);
        assert_eq!(out.code, "DB_MIGRATED");

        let (chk, _, _) = dispatch(&[
            "db".to_string(),
            "migrate".to_string(),
            "--check".to_string(),
            "--db".to_string(),
            db_path.to_string_lossy().to_string(),
        ])
        .unwrap();
        assert_eq!(chk.code, "DB_MIGRATE_CURRENT");
    }
}
