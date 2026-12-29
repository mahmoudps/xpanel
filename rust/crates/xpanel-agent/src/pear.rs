//! Server PEAR for each PHP version. Every version keeps its own library, passed to every `pear`
//! run, so a package never crosses versions and never touches the distribution's files.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use axum::Router;
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, OsFamily, Result, i18n::StoredMessage};
use xpanel_os::profiles::profile_for_supported_os;
use xpanel_os::validate::SUPPORTED_PHP_VERSIONS;
use xpanel_os::web_backend::pear_library;

use crate::host_call::{self as call, HostCall, invalid, refused};
use crate::host_jobs::{JobPlan, JobStep};
use crate::host_packages::install_argv;
use crate::routes::AgentAppState;

const ROOT: &str = "/usr/share/xpanel/pear";
const SEARCH_MAX: usize = 100;

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    Router::new()
        .route("/host/services/pear", call::get(view))
        .route("/host/services/pear/search", call::post(search))
        .route("/host/services/pear/change", call::post(change))
}

/// The PHP versions whose sites read server PEAR packages.
pub(crate) fn versions_with_packages() -> BTreeSet<String> {
    SUPPORTED_PHP_VERSIONS
        .iter()
        .filter(|version| Path::new(&pear_library(version)).is_dir())
        .map(|version| (*version).to_owned())
        .collect()
}

/// One PHP version with the paths its `pear` uses.
struct Pear {
    version: String,
    php: String,
    command: String,
    package: String,
}

impl Pear {
    fn of(op: &HostCall, version: &str) -> Result<Self> {
        let profile = profile_for_supported_os(&op.state.os)?;
        // The version a server builds itself comes without PEAR.
        if !profile.php_versions().contains(&version) {
            return Err(invalid(
                "php_version",
                "a supported PHP version is required",
            ));
        }
        let compact = version.replace('.', "");
        let (command, package) = match op.state.os.family {
            OsFamily::Debian => (
                "/usr/share/php/pearcmd.php".to_owned(),
                "php-pear".to_owned(),
            ),
            OsFamily::Rhel => (
                format!("/opt/remi/php{compact}/root/usr/share/pear/pearcmd.php"),
                format!("php{compact}-php-pear"),
            ),
        };
        Ok(Self {
            php: profile.php_binary(version)?,
            version: version.to_owned(),
            command,
            package,
        })
    }

    fn installed(&self) -> bool {
        Path::new(&self.command).is_file() && Path::new(&self.php).is_file()
    }

    fn argv(&self, operation: &str, name: Option<&str>) -> Vec<String> {
        let mut argv = vec![self.php.clone(), self.command.clone()];
        for key in [
            "php_dir",
            "data_dir",
            "doc_dir",
            "test_dir",
            "www_dir",
            "cfg_dir",
            "bin_dir",
            "cache_dir",
            "download_dir",
            "temp_dir",
        ] {
            let name = key.trim_end_matches("_dir");
            argv.push("-d".to_owned());
            argv.push(format!("{key}={ROOT}/{}/{name}", self.version));
        }
        argv.push(operation.to_owned());
        argv.extend(name.map(str::to_owned));
        argv
    }
}

fn is_package(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn is_version(word: &str) -> bool {
    word.len() <= 32
        && word.starts_with(|c: char| c.is_ascii_digit())
        && word.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.')
}

fn is_stability(word: &str) -> bool {
    matches!(word, "stable" | "beta" | "alpha" | "devel" | "snapshot")
}

/// `pear list`: "Package Version State" rows below the channel header.
fn parse_list(text: &str) -> Vec<Value> {
    text.lines()
        .filter_map(|line| {
            let words: Vec<&str> = line.split_whitespace().collect();
            let [name, version, state] = words[..] else {
                return None;
            };
            (is_package(name) && is_version(version) && is_stability(state))
                .then(|| json!({ "name": name, "version": version, "state": state }))
        })
        .collect()
}

/// `pear search`: "Name 1.2.3 (stable) summary". A retired package has no version and cannot be
/// installed, so it is left out.
fn parse_search(text: &str) -> Vec<Value> {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let (name, version) = (words.next()?, words.next()?);
            let state = words.next()?.strip_prefix('(')?.strip_suffix(')')?;
            let summary: Vec<&str> = words.collect();
            (is_package(name) && is_version(version) && is_stability(state)).then(|| {
                json!({
                    "name": name,
                    "version": version,
                    "state": state,
                    "summary": summary.join(" ").chars().take(200).collect::<String>(),
                })
            })
        })
        .take(SEARCH_MAX)
        .collect()
}

async fn view(op: HostCall) -> Result<Value> {
    let profile = profile_for_supported_os(&op.state.os)?;
    let versions: Vec<&str> = profile
        .php_versions()
        .iter()
        .copied()
        .filter(|v| {
            let php = profile.php_binary(v);
            php.is_ok_and(|php| Path::new(&php).is_file())
        })
        .collect();
    let asked = op.query.get("version").map(String::as_str);
    let Some(version) = asked.or_else(|| versions.first().copied()) else {
        return Ok(json!({
            "version": null, "versions": versions, "state": "not_installed",
            "reason": "php_not_installed", "packages": [],
        }));
    };
    let pear = Pear::of(&op, version)?;
    let (state, reason, packages) = if pear.installed() {
        let list = pear.argv("list", None);
        match op.state.executor.run_command(&list).await {
            Ok(done) if done.ok => ("read", None, parse_list(&done.stdout)),
            _ => ("unavailable", Some("pear_list_failed"), Vec::new()),
        }
    } else {
        ("not_installed", Some("pear_not_installed"), Vec::new())
    };
    Ok(json!({
        "version": version,
        "versions": versions,
        "state": state,
        "reason": reason,
        "library": pear_library(version),
        "requiredPackage": pear.package,
        "packages": packages,
    }))
}

fn not_installed() -> xpanel_core::XpanelError {
    refused(
        ErrorCode::PreconditionFailed,
        "pear_not_installed",
        "PEAR is not installed for this PHP version",
    )
}

fn package_of(op: &HostCall) -> Result<String> {
    let name = op.body["name"].as_str().unwrap_or("").trim();
    if !is_package(name) {
        return Err(invalid(
            "pear_package",
            "a PEAR package name of letters, digits and underscores is required",
        ));
    }
    Ok(name.to_owned())
}

async fn search(op: HostCall) -> Result<Value> {
    let pear = Pear::of(&op, op.body["version"].as_str().unwrap_or(""))?;
    let name = package_of(&op)?;
    if !pear.installed() {
        return Err(not_installed());
    }
    let asked = pear.argv("search", Some(&name));
    let found = op.state.executor.run_command(&asked).await?;
    if !found.ok {
        return Err(refused(
            ErrorCode::ServiceUnavailable,
            "pear_search",
            "the PEAR channel could not be searched",
        ));
    }
    Ok(json!({ "version": pear.version, "results": parse_search(&found.stdout) }))
}

async fn change(op: HostCall) -> Result<Value> {
    let pear = Pear::of(&op, op.body["version"].as_str().unwrap_or(""))?;
    let operation = op.body["operation"].as_str().unwrap_or("");
    if !matches!(operation, "setup" | "install" | "upgrade" | "uninstall") {
        return Err(invalid(
            "pear_operation",
            "the operation is setup, install, upgrade or uninstall",
        ));
    }
    let (name, summary, step, argv, secs) = if operation == "setup" {
        let names = [pear.package.clone()];
        (
            pear.package.clone(),
            "Install PEAR for PHP {version}",
            "Install PEAR for this PHP version",
            install_argv(op.state.os.family, &names),
            600,
        )
    } else {
        let name = package_of(&op)?;
        if !pear.installed() {
            return Err(not_installed());
        }
        // The sites read what root installs: the agent's own umask would keep it from them.
        let mut argv: Vec<String> = ["/bin/sh", "-c", "umask 022; exec \"$@\"", "sh"]
            .map(str::to_owned)
            .into();
        argv.extend(pear.argv(operation, Some(&name)));
        let summary = match operation {
            "install" => "Install the PEAR package {name} for PHP {version}",
            "upgrade" => "Upgrade the PEAR package {name} for PHP {version}",
            _ => "Remove the PEAR package {name} for PHP {version}",
        };
        let step = "Change the PEAR package for this PHP version";
        (name, summary, step, argv, 300)
    };
    let detail = json!({ "version": pear.version, "operation": operation, "name": name });
    let host = HostCall::internal(op.state.clone());
    let plan = JobPlan {
        kind: "php.pear".to_owned(),
        summary: StoredMessage::new(summary, detail.clone()),
        account_id: None,
        detail,
        steps: vec![JobStep::new(
            "pear",
            StoredMessage::new(step, json!({})),
            argv,
            secs,
        )],
        on_failure: vec![],
        verify: Some(Box::new(move || {
            Box::pin(async move {
                if !pear.installed() {
                    return Err("PEAR is not installed for this PHP version".to_owned());
                }
                // The first package makes the library, which then enters the sites' include path.
                host.apply().await.map_err(|e| e.message)?;
                Ok(json!({ "command": pear.command }))
            })
        })),
    };
    let job = op.state.jobs.submit(plan, &op.caller.actor).await?;
    Ok(json!({ "job": job }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pear_answers_become_rows_and_headers_stay_out() {
        let listed = "Installed packages, channel pear.php.net:\n====\nPackage Version State\nMail    2.0.0   stable\n(no packages)\n";
        assert_eq!(
            parse_list(listed),
            [json!({ "name": "Mail", "version": "2.0.0", "state": "stable" })]
        );
        let found = "Matched packages, channel pear.php.net:\nMail 2.0.0 (stable)  Sends mail  now\nOld  Retired package\n";
        let rows = parse_search(found);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["summary"], "Sends mail now");
    }
}
