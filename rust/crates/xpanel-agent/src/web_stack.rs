//! Web stack builder: reviewed stack profiles (engine, Apache modules, PHP versions and
//! extensions, edge packages) turned into a plan of distribution packages for this OS.
//!
//! The view reads the installed packages and PHP versions from the host. A plan installs only
//! names derived from the OS profile and the fixed tables here, never caller input, with the
//! package manager's fixed argv, after its own simulation. The install runs as a host job; the
//! selection is recorded once the job verified the packages and the PHP extensions. The web
//! engine itself stays the saved server setting: switching it is the Engine tab's change, which
//! renders the engine's configuration, tests it and hands the backend port over.
//! Apache mpm_itk per-account isolation is the only MPM accepted.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{Engine, ErrorCode, OsFamily, Result, StoredMessage};
use xpanel_os::validate::SUPPORTED_PHP_VERSIONS;
use xpanel_os::{PackageRole, RenderedFile, XpanelOsProfile, profile_for_supported_os};

use crate::crypto_util::sha256_hex;
use crate::error::{host_gated, xpanel_err, xpanel_err_detail};
use crate::executor::LinuxHostExecutor;
use crate::host_jobs::{JobPlan, JobStep, PACKAGE_ENV};
use crate::host_packages::{
    family_name, install_argv, installed_packages, installed_php_versions, packages_revision,
    simulate, valid_package_name, verify_packages,
};
use crate::ports::now_iso_millis_utc;
use crate::routes::AgentAppState;
use crate::state_store::{atomic_write_json, read_json_if_exists};

/// The recorded selection, under the state root.
const STATE_REL: &str = "server/web-stack.json";

pub const MODULES: [&str; 9] = [
    "mod_rewrite",
    "mod_ssl",
    "mod_headers",
    "mod_proxy_fcgi",
    "mod_remoteip",
    "mod_expires",
    "mod_deflate",
    "mod_security2",
    "mod_evasive",
];
pub const PHP_EXTENSIONS: [&str; 10] = [
    "mbstring",
    "intl",
    "gd",
    "curl",
    "xml",
    "zip",
    "pdo_mysql",
    "opcache",
    "bcmath",
    "imagick",
];
pub const EXTRA_PACKAGES: [&str; 3] = ["nginx-edge", "modsecurity", "openlitespeed"];

pub struct Profile {
    pub id: &'static str,
    pub name: &'static str,
    pub engine: &'static str,
    pub modules: &'static [&'static str],
    pub php_versions: &'static [&'static str],
    pub php_extensions: &'static [&'static str],
    pub extra_packages: &'static [&'static str],
    pub summary: &'static str,
}

const BASE_EXTENSIONS: &[&str] = &[
    "mbstring",
    "intl",
    "gd",
    "curl",
    "xml",
    "zip",
    "pdo_mysql",
    "opcache",
];

pub const PROFILES: [Profile; 3] = [
    Profile {
        id: "apache-itk-fpm",
        name: "Nginx Edge + Apache mpm_itk + PHP-FPM",
        engine: "apache",
        modules: &[
            "mod_rewrite",
            "mod_ssl",
            "mod_headers",
            "mod_proxy_fcgi",
            "mod_remoteip",
        ],
        php_versions: &["8.3"],
        php_extensions: BASE_EXTENSIONS,
        extra_packages: &["nginx-edge"],
        summary: "Per-account Apache process isolation via mpm_itk behind Nginx reverse proxy.",
    },
    Profile {
        id: "apache-itk-hardened",
        name: "Nginx Edge + Hardened Apache mpm_itk + PHP-FPM",
        engine: "apache",
        modules: &[
            "mod_rewrite",
            "mod_ssl",
            "mod_headers",
            "mod_proxy_fcgi",
            "mod_remoteip",
            "mod_security2",
            "mod_evasive",
        ],
        php_versions: &["8.3", "8.4"],
        php_extensions: &[
            "mbstring",
            "intl",
            "gd",
            "curl",
            "xml",
            "zip",
            "pdo_mysql",
            "opcache",
            "bcmath",
        ],
        extra_packages: &["nginx-edge", "modsecurity"],
        summary: "Isolated mpm_itk stack with ModSecurity and evasive rate-limiting modules.",
    },
    Profile {
        id: "openlitespeed-lsphp",
        name: "Nginx Edge + OpenLiteSpeed + LSPHP",
        engine: "openlitespeed",
        modules: &["mod_rewrite", "mod_ssl", "mod_headers"],
        php_versions: &["8.3"],
        php_extensions: BASE_EXTENSIONS,
        extra_packages: &["nginx-edge", "openlitespeed"],
        summary: "Event-driven OpenLiteSpeed backend with per-account lsphp external processors.",
    },
];

/// Those of `versions` this system has a build of; its newest one when it has none of them.
fn php_built_here(versions: &[impl AsRef<str>], os: &XpanelOsProfile) -> Vec<String> {
    let built = os.php_versions();
    let mut here: Vec<&str> = versions.iter().map(AsRef::as_ref).collect();
    here.retain(|v| built.contains(v));
    if here.is_empty() {
        here.extend(built.last());
    }
    here.into_iter().map(str::to_owned).collect()
}

fn profile_view(p: &Profile, os: &XpanelOsProfile) -> Value {
    json!({
        "id": p.id, "name": p.name, "engine": p.engine, "mpm": "itk", "edge": "nginx",
        "modules": p.modules, "phpVersions": php_built_here(p.php_versions, os), "phpExtensions": p.php_extensions,
        "extraPackages": p.extra_packages, "summary": p.summary,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Selection {
    pub profile_id: String,
    pub engine: String,
    pub mpm: String,
    pub modules: Vec<String>,
    pub php_versions: Vec<String>,
    pub php_extensions: Vec<String>,
    pub extra_packages: Vec<String>,
}

impl Selection {
    fn of(p: &Profile) -> Self {
        let owned = |l: &[&str]| l.iter().map(|s| (*s).to_owned()).collect();
        Self {
            profile_id: p.id.to_owned(),
            engine: p.engine.to_owned(),
            mpm: "itk".to_owned(),
            modules: owned(p.modules),
            php_versions: owned(p.php_versions),
            php_extensions: owned(p.php_extensions),
            extra_packages: owned(p.extra_packages),
        }
    }
}

fn invalid(message: impl Into<String>, reason: &str) -> xpanel_core::XpanelError {
    xpanel_err_detail(
        ErrorCode::Validation,
        message,
        &[("reason", json!(reason)), ("stateChanged", json!(false))],
    )
}

/// A list of known names, without duplicates; absent takes the profile's.
fn list(raw: &Value, field: &str, allowed: &[&str], default: &[&str]) -> Result<Vec<String>> {
    let Some(v) = raw.get(field) else {
        return Ok(default.iter().map(|s| (*s).to_owned()).collect());
    };
    let items = v.as_array().filter(|a| a.len() <= 64).ok_or_else(|| {
        invalid(
            format!("{field} must be a list"),
            &format!("invalid_{field}"),
        )
    })?;
    let mut out: Vec<String> = Vec::new();
    for item in items {
        let name = item
            .as_str()
            .filter(|s| allowed.contains(s))
            .ok_or_else(|| {
                invalid(
                    format!("{field} contains an unsupported entry"),
                    &format!("invalid_{field}"),
                )
            })?;
        if !out.iter().any(|o| o == name) {
            out.push(name.to_owned());
        }
    }
    Ok(out)
}

fn mpm_token(raw: &str) -> Option<&'static str> {
    let t = raw.trim().to_ascii_lowercase();
    let t = t
        .strip_prefix("mpm_")
        .or_else(|| t.strip_prefix("mpm-"))
        .unwrap_or(&t);
    ["itk", "prefork", "event", "worker"]
        .into_iter()
        .find(|m| *m == t)
}

/// Checks a stack selection and keeps Apache on mpm_itk per-account isolation: two MPMs at
/// once conflict, and any other MPM is refused.
pub fn parse_selection(raw: &Value, fallback_profile: &str) -> Result<Selection> {
    if !raw.is_object() {
        return Err(invalid(
            "the web stack selection must be an object",
            "invalid_web_stack_payload",
        ));
    }
    let profile_id = raw
        .get("profileId")
        .map_or(Some(fallback_profile), Value::as_str)
        .ok_or_else(|| invalid("invalid web stack profile", "unknown_web_stack_profile"))?;
    let preset = PROFILES.iter().find(|p| p.id == profile_id);
    if preset.is_none() && profile_id != "custom" {
        return Err(invalid(
            format!("unknown web stack profile: {profile_id}"),
            "unknown_web_stack_profile",
        ));
    }
    let engine = raw
        .get("engine")
        .map_or(Some(preset.map_or("apache", |p| p.engine)), Value::as_str)
        .filter(|e| matches!(*e, "apache" | "openlitespeed"))
        .ok_or_else(|| {
            invalid(
                "engine must be apache or openlitespeed",
                "unsupported_engine",
            )
        })?;

    let mut mpms: Vec<Option<&'static str>> = Vec::new();
    for key in ["mpm", "apacheMpm"] {
        if let Some(v) = raw.get(key) {
            mpms.push(v.as_str().and_then(mpm_token));
        }
    }
    if let Some(v) = raw.get("mpms") {
        let arr = v
            .as_array()
            .filter(|a| a.len() <= 8)
            .ok_or_else(|| invalid("mpms must be a list of Apache MPMs", "invalid_mpm"))?;
        if arr.is_empty() && engine == "apache" {
            return Err(invalid(
                "Apache requires mpm_itk per-account process isolation",
                "mpm_isolation_required",
            ));
        }
        mpms.extend(arr.iter().map(|m| m.as_str().and_then(mpm_token)));
    }
    let mut modules_raw = raw.clone();
    if let Some(mods) = raw.get("modules").and_then(Value::as_array) {
        let (mpm_mods, rest): (Vec<&Value>, Vec<&Value>) = mods
            .iter()
            .partition(|m| m.as_str().and_then(mpm_token).is_some());
        mpms.extend(mpm_mods.iter().map(|m| m.as_str().and_then(mpm_token)));
        modules_raw["modules"] = json!(rest);
    }
    if mpms.iter().any(Option::is_none) {
        return Err(invalid("unsupported Apache MPM", "invalid_mpm"));
    }
    let distinct: BTreeSet<&str> = mpms.into_iter().flatten().collect();
    if distinct.len() > 1 {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            "Multiple Apache MPMs cannot be selected at once.",
            &[
                ("reason", json!("multiple_mpms_selected")),
                ("mpms", json!(distinct)),
                ("stateChanged", json!(false)),
            ],
        ));
    }
    if distinct.iter().any(|m| *m != "itk") {
        return Err(invalid(
            "Apache requires mpm_itk per-account process isolation; other MPMs are refused.",
            "mpm_isolation_required",
        ));
    }
    let fallback = |f: fn(&Profile) -> &'static [&'static str]| preset.map_or(&[][..], f);
    Ok(Selection {
        profile_id: profile_id.to_owned(),
        engine: engine.to_owned(),
        mpm: "itk".to_owned(),
        modules: list(&modules_raw, "modules", &MODULES, fallback(|p| p.modules))?,
        php_versions: list(
            raw,
            "phpVersions",
            SUPPORTED_PHP_VERSIONS,
            preset.map_or(&["8.3"][..], |p| p.php_versions),
        )?,
        php_extensions: list(
            raw,
            "phpExtensions",
            &PHP_EXTENSIONS,
            fallback(|p| p.php_extensions),
        )?,
        extra_packages: list(
            raw,
            "extraPackages",
            &EXTRA_PACKAGES,
            preset.map_or(&["nginx-edge"][..], |p| p.extra_packages),
        )?,
    })
}

/// The distribution packages a selection needs, what this OS has no reviewed package for, and
/// notes about what the plan leaves to other places.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub packages: Vec<String>,
    pub blockers: Vec<String>,
    pub notes: Vec<String>,
}

/// The PHP-FPM package suffix of an extension; `None` when this OS has no reviewed package.
fn fpm_extension_package(family: OsFamily, ext: &str) -> Option<&'static str> {
    Some(match (family, ext) {
        (OsFamily::Debian, "pdo_mysql") => "mysql",
        (OsFamily::Rhel, "pdo_mysql") => "mysqlnd",
        (OsFamily::Rhel, "curl") => "common",
        (OsFamily::Rhel, "zip") => "pecl-zip",
        (OsFamily::Rhel, "imagick") => return None,
        (_, other) => PHP_EXTENSIONS.into_iter().find(|e| *e == other)?,
    })
}

pub fn plan(sel: &Selection, profile: &XpanelOsProfile) -> Result<Plan> {
    let family = profile.family;
    let mut names = BTreeSet::new();
    let mut out = Plan::default();
    let role = |r: PackageRole, names: &mut BTreeSet<String>| {
        names.extend(profile.role_packages(r).iter().cloned());
    };
    let apache = sel.engine == "apache";
    if apache {
        role(PackageRole::Apache, &mut names);
        role(PackageRole::ApacheFcgi, &mut names);
        if family == OsFamily::Debian {
            role(PackageRole::ApacheItk, &mut names);
        } else {
            out.notes.push("mpm_itk is built from its pinned source by the installer on this OS; the plan does not rebuild it".to_owned());
        }
    } else {
        role(PackageRole::Openlitespeed, &mut names);
        out.notes.push(
            "OpenLiteSpeed and LSPHP come from the LiteSpeed package repository, which this host must have configured; the distribution repositories do not ship them"
                .to_owned(),
        );
    }
    for v in &sel.php_versions {
        if apache {
            names.extend(profile.php_packages(v)?);
            let compact = v.replace('.', "");
            for ext in &sel.php_extensions {
                // Built into this version: nothing to install.
                if xpanel_os::validate::php_module_built_in(v, ext) {
                    continue;
                }
                let package = fpm_extension_package(family, ext).map(|s| match s {
                    "pecl-zip" => xpanel_os::validate::remi_zip_module(v),
                    other => other,
                });
                match (package, family) {
                    (Some(s), OsFamily::Debian) => {
                        names.insert(format!("php{v}-{s}"));
                    }
                    (Some(s), OsFamily::Rhel) => {
                        names.insert(format!("php{compact}-php-{s}"));
                    }
                    (None, _) => out
                        .blockers
                        .push(format!("PHP {v} {ext} has no reviewed package on this OS")),
                }
            }
        } else {
            names.extend(profile.lsphp_packages(v)?);
            if sel.php_extensions.iter().any(|e| e == "imagick") {
                let name = match family {
                    OsFamily::Debian => "imagick",
                    OsFamily::Rhel => "pecl-imagick",
                };
                names.insert(format!("lsphp{}-{name}", v.replace('.', "")));
            }
        }
    }
    if !apache && !sel.php_extensions.is_empty() {
        out.notes.push(
            "LSPHP extensions come with the LSPHP packages; the job checks each one after the install"
                .to_owned(),
        );
    }
    for m in &sel.modules {
        match m.as_str() {
            "mod_security2" if apache => names.extend(
                match family {
                    OsFamily::Debian => ["libapache2-mod-security2", "modsecurity-crs"],
                    OsFamily::Rhel => ["mod_security", "mod_security_crs"],
                }
                .map(str::to_owned),
            ),
            "mod_evasive" if apache => {
                names.insert(
                    match family {
                        OsFamily::Debian => "libapache2-mod-evasive",
                        OsFamily::Rhel => "mod_evasive",
                    }
                    .to_owned(),
                );
            }
            _ if !apache => {
                out.notes.push(format!(
                    "{m} is an Apache module; OpenLiteSpeed does not use it"
                ));
            }
            _ => {}
        }
    }
    for extra in &sel.extra_packages {
        match extra.as_str() {
            "nginx-edge" => role(PackageRole::Nginx, &mut names),
            "modsecurity" => {
                xpanel_os::assert_modsecurity_packaged(profile)?;
                role(PackageRole::Modsecurity, &mut names);
            }
            _ => role(PackageRole::Openlitespeed, &mut names),
        }
    }
    if let Some(bad) = names.iter().find(|n| !valid_package_name(family, n)) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            format!("the OS profile names an invalid package: {bad}"),
        ));
    }
    out.packages = names.into_iter().collect();
    Ok(out)
}

/// The PHP binary of each selected version and the extensions it must load.
fn runtime_binaries(sel: &Selection, profile: &XpanelOsProfile) -> Result<Vec<(String, String)>> {
    sel.php_versions
        .iter()
        .map(|v| {
            let bin = if sel.engine == "apache" {
                profile.php_binary(v)?
            } else {
                profile.lsphp_cli(v)?
            };
            Ok((v.clone(), bin))
        })
        .collect()
}

/// `php -m` names, lowercased; `Zend OPcache` counts as `opcache`.
pub fn loaded_extensions(stdout: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for line in stdout.lines().map(|l| l.trim().to_ascii_lowercase()) {
        if line.is_empty() || line.starts_with('[') {
            continue;
        }
        if line == "zend opcache" {
            out.insert("opcache".to_owned());
        }
        out.insert(line);
    }
    out
}

fn state_path(state: &AgentAppState) -> PathBuf {
    state.store.root_dir().join(STATE_REL)
}

fn recorded(state: &AgentAppState) -> Option<Selection> {
    read_json_if_exists::<Value>(&state_path(state))
        .ok()
        .flatten()
        .and_then(|v| v.get("selection").cloned())
        .and_then(|s| parse_selection(&s, "custom").ok())
}

fn saved_engine(state: &AgentAppState) -> Result<String> {
    Ok(match state.store.get_server_settings()?.map(|s| s.engine) {
        Some(Engine::Openlitespeed) => "openlitespeed",
        _ => "apache",
    }
    .to_owned())
}

fn revision(packages_rev: &str, current: &Selection) -> String {
    sha256_hex(format!("web-stack:{packages_rev}:{}", json!(current)).as_bytes())
}

/// The recorded selection, or the engine's profile with the PHP versions installed here.
fn current_selection(
    state: &AgentAppState,
    engine: &str,
    installed: &BTreeMap<String, String>,
    os: &XpanelOsProfile,
) -> Selection {
    let mut current = recorded(state).unwrap_or_else(|| {
        let base = if engine == "openlitespeed" {
            &PROFILES[2]
        } else {
            &PROFILES[0]
        };
        let mut sel = Selection::of(base);
        let php = installed_php_versions(installed, state.os.family);
        if !php.is_empty() {
            sel.php_versions = php;
        }
        sel
    });
    current.php_versions = php_built_here(&current.php_versions, os);
    current
}

/// `GET /host/web-stack`.
pub async fn view(state: &AgentAppState) -> Result<Value> {
    let family = state.os.family;
    let profile = profile_for_supported_os(&state.os)?;
    let engine = saved_engine(state)?;
    let base = json!({
        "observedAt": now_iso_millis_utc(), "family": family_name(family), "engine": engine,
        "isolationPolicy": "mpm_itk",
        "profiles": PROFILES.iter().map(|p| profile_view(p, &profile)).collect::<Vec<_>>(),
        "availableModules": MODULES, "availablePhpVersions": profile.php_versions(),
        "availablePhpExtensions": PHP_EXTENSIONS,
    });
    let installed = match installed_packages(&state.executor, family).await {
        Ok(i) => i,
        Err(e) => {
            let mut out = base;
            out["hostConnected"] = json!(false);
            out["reason"] = json!(e.message);
            out["current"] = Value::Null;
            out["revision"] = Value::Null;
            return Ok(out);
        }
    };
    let current = current_selection(state, &engine, &installed, &profile);
    let missing: Vec<String> = plan(&current, &profile)?
        .packages
        .into_iter()
        .filter(|p| !installed.contains_key(p))
        .collect();
    let mut out = base;
    out["hostConnected"] = json!(true);
    out["reason"] = Value::Null;
    out["installed"] = json!({
        "phpVersions": installed_php_versions(&installed, family),
        "missingPackages": missing,
    });
    out["revision"] = json!(revision(&packages_revision(family, &installed), &current));
    out["current"] = json!(current);
    Ok(out)
}

struct Preview {
    view: Value,
    selection: Selection,
    install: Vec<String>,
}

async fn preview_inner(state: &AgentAppState, body: &Value) -> Result<Preview> {
    let family = state.os.family;
    let profile = profile_for_supported_os(&state.os)?;
    let engine = saved_engine(state)?;
    let installed = installed_packages(&state.executor, family).await?;
    let current = current_selection(state, &engine, &installed, &profile);
    let rev = revision(&packages_revision(family, &installed), &current);
    if let Some(expected) = body.get("expectedRevision")
        && expected.as_str() != Some(rev.as_str())
    {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            "the web stack or the installed packages changed since they were reviewed",
            &[
                ("currentRevision", json!(rev)),
                ("stateChanged", json!(false)),
            ],
        ));
    }
    let mut selection = parse_selection(body, &current.profile_id)?;
    if body.get("phpVersions").is_none() {
        selection.php_versions = php_built_here(&selection.php_versions, &profile);
    }
    let mut planned = plan(&selection, &profile)?;
    let install: Vec<String> = planned
        .packages
        .iter()
        .filter(|p| !installed.contains_key(*p))
        .cloned()
        .collect();
    if selection.engine != engine {
        planned.notes.push(format!(
            "the server keeps serving sites with {engine} until the engine is switched on the Engine tab"
        ));
    }
    let (sim, reason) = if !planned.blockers.is_empty() {
        (Default::default(), Some("host_gated".to_owned()))
    } else if install.is_empty() {
        (Default::default(), None)
    } else {
        match simulate(&state.executor, family, true, &install).await {
            Ok(sim) => (sim, None),
            Err(why) => {
                planned
                    .blockers
                    .push(format!("the package manager cannot install them: {why}"));
                (Default::default(), Some("host_gated".to_owned()))
            }
        }
    };
    let crate::host_packages::Simulation {
        install: sim_install,
        upgrade,
        ..
    } = sim;
    let rows = |l: Vec<(String, Option<String>)>| {
        l.into_iter()
            .map(|(n, to)| json!({ "name": n, "from": installed.get(&n), "to": to }))
            .collect::<Vec<_>>()
    };
    let summary = if install.is_empty() {
        "Everything this stack needs is installed.".to_owned()
    } else {
        format!(
            "Installs {} package(s): {}",
            install.len(),
            install.join(" ")
        )
    };
    let valid = reason.is_none();
    let view = json!({
        "valid": valid, "state": if valid { "ready" } else { "refused" }, "reason": reason,
        "blockers": planned.blockers,
        "warnings": planned.notes.iter().chain(&planned.blockers).collect::<Vec<_>>(),
        "packages": install, "summary": summary, "selection": selection, "revision": rev,
        "plan": { "install": rows(sim_install), "upgrade": rows(upgrade) },
        "stateChanged": false,
    });
    Ok(Preview {
        view,
        selection,
        install,
    })
}

/// `POST /host/web-stack/preview`.
pub async fn preview(state: &AgentAppState, body: &Value) -> Result<Value> {
    Ok(preview_inner(state, body).await?.view)
}

/// Checks every package is installed and each PHP runtime loads the selected extensions, then
/// records the selection.
async fn verify_and_record(
    executor: Arc<LinuxHostExecutor>,
    family: OsFamily,
    packages: Vec<String>,
    runtimes: Vec<(String, String)>,
    selection: Selection,
    path: PathBuf,
) -> std::result::Result<Value, String> {
    verify_packages(&executor, family, &packages, true).await?;
    for (version, bin) in &runtimes {
        let res = executor
            .run_command(&[bin.clone(), "-m".to_owned()])
            .await
            .map_err(|e| e.message)?;
        if !res.ok {
            return Err(format!(
                "PHP {version} did not start: {}",
                res.stderr.trim()
            ));
        }
        let loaded = loaded_extensions(&res.stdout);
        let missing: Vec<&String> = selection
            .php_extensions
            .iter()
            .filter(|e| !loaded.contains(*e))
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "PHP {version} does not load {}",
                missing
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    let record = json!({ "version": 1, "selection": selection, "updatedAt": now_iso_millis_utc() });
    atomic_write_json(&path, &record, 0o600).map_err(|e| e.message)?;
    Ok(json!({ "packages": packages, "selection": selection }))
}

/// What the packaged unit of the engine lacks. It leaves its processes running when it stops, and
/// they keep the port of the sites. The engine's own script signals the process whose number its
/// folder in `/tmp` holds, even when another program has that number after a restart of the server.
/// Each update of the package enables and starts the engine, so the condition keeps it off while a
/// file of the saved configuration says that Apache serves the sites.
pub(crate) fn engine_dropin(profile: &XpanelOsProfile) -> RenderedFile {
    RenderedFile {
        path: "/etc/systemd/system/lshttpd.service.d/90-xpanel.conf".to_owned(),
        content: format!(
            "# Managed by xPanel. Changes are overwritten on the next config generation.
[Unit]
ConditionPathExists=!{}

[Service]
KillMode=mixed
TimeoutStopSec=15
SuccessExitStatus=255
ExecStartPre=/bin/rm -rf /tmp/lshttpd
ExecStop=
ExecStop=/usr/local/lsws/bin/lswsctrl stop
ExecStopPost=/bin/rm -rf /tmp/lshttpd
",
            crate::web_status::apache_include(profile)
        ),
        mode: 0o644,
    }
}

/// Stops the engine its package starts with a sample site: ours starts with the switch of the
/// engine.
///
/// On Debian the package brings only a script of the old kind, under the name `lsws`, and clears
/// every folder of systemd but `/usr/local/lib` when it is updated. The unit it ships stands there,
/// under both names.
const STOP_ENGINE: &str = r#"set -e
umask 022
packaged=/usr/local/lsws/admin/misc/lshttpd.service
[ -f "$packaged" ] || exit 0
mkdir -p /etc/systemd/system/lshttpd.service.d
cat > @DROPIN@ <<'EOF'
@SETTINGS@EOF
if [ -f /etc/init.d/lsws ]; then
    systemctl daemon-reload
    systemctl kill --signal=KILL lsws.service || :
    systemctl stop lsws.service
    mkdir -p /usr/local/lib/systemd/system
    cp "$packaged" /usr/local/lib/systemd/system/lshttpd.service
    ln -sfn lshttpd.service /usr/local/lib/systemd/system/lsws.service
    rm -f /etc/init.d/lsws
    update-rc.d lsws remove
fi
systemctl daemon-reload
systemctl disable --now -- lshttpd.service
systemctl reset-failed -- lshttpd.service || :"#;

fn stop_engine(profile: &XpanelOsProfile) -> JobStep {
    let dropin = engine_dropin(profile);
    let script = STOP_ENGINE
        .replace("@DROPIN@", &dropin.path)
        .replace("@SETTINGS@", &dropin.content);
    JobStep::new(
        "stop-engine",
        StoredMessage::new("Stop the engine until the server switches to it", json!({})),
        ["/bin/sh".to_owned(), "-c".to_owned(), script].to_vec(),
        120,
    )
}

/// `POST /host/web-stack/apply`: queues the reviewed install as a host job.
pub async fn apply(state: &AgentAppState, body: &Value, actor: &str) -> Result<Value> {
    let preview = preview_inner(state, body).await?;
    if preview.view["valid"] != json!(true) {
        let blockers: Vec<String> = preview.view["blockers"]
            .as_array()
            .map(|b| {
                b.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        return Err(host_gated(format!(
            "this server cannot build the selected stack: {}",
            blockers.join("; ")
        )));
    }
    let family = state.os.family;
    let profile = profile_for_supported_os(&state.os)?;
    let runtimes = runtime_binaries(&preview.selection, &profile)?;
    let packages = plan(&preview.selection, &profile)?.packages;
    let verify = {
        let (executor, selection, path) = (
            state.executor.clone(),
            preview.selection.clone(),
            state_path(state),
        );
        let packages = packages.clone();
        let engine = preview
            .selection
            .extra_packages
            .iter()
            .any(|extra| extra == "modsecurity");
        let edge = engine.then(|| (state.clone(), actor.to_owned()));
        move || -> futures::future::BoxFuture<'static, std::result::Result<Value, String>> {
            Box::pin(async move {
                let seen = verify_and_record(executor, family, packages, runtimes, selection, path)
                    .await?;
                if let Some((state, actor)) = edge {
                    crate::waf_vendors::start_engine(&state, &actor).await?;
                }
                Ok(seen)
            })
        }
    };
    let mut steps = Vec::new();
    if !preview.install.is_empty() {
        steps.push(
            JobStep::new(
                "install-packages",
                StoredMessage::new("Install the stack packages", json!({})),
                install_argv(family, &preview.install),
                1800,
            )
            .with_env(PACKAGE_ENV),
        );
    }
    let mut on_failure = Vec::new();
    if saved_engine(state)? == "apache" && packages.iter().any(|p| p == "openlitespeed") {
        steps.push(stop_engine(&profile));
        on_failure.push(stop_engine(&profile));
    }
    let plan = JobPlan {
        kind: "web_stack.apply".to_owned(),
        summary: StoredMessage::new(
            "Build the web stack {profile}",
            json!({ "profile": preview.selection.profile_id }),
        ),
        account_id: None,
        detail: json!({ "family": family_name(family), "packages": preview.install, "selection": preview.selection }),
        steps,
        on_failure,
        verify: Some(Box::new(verify)),
    };
    let job = state.jobs.submit(plan, actor).await?;
    Ok(json!({ "job": job, "preview": preview.view }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use xpanel_os::{SupportedOs, SupportedOsId};

    fn os(id: SupportedOsId, version: &str) -> XpanelOsProfile {
        let family = if id == SupportedOsId::Ubuntu {
            OsFamily::Debian
        } else {
            OsFamily::Rhel
        };
        profile_for_supported_os(&SupportedOs {
            id,
            family,
            version_id: version.to_owned(),
            major: version.split('.').next().unwrap().parse().unwrap(),
            codename: String::new(),
        })
        .unwrap()
    }

    #[test]
    fn a_profile_offers_the_php_versions_its_system_has() {
        for (id, version, wanted) in [
            (SupportedOsId::Ubuntu, "26.04", ["8.5"].as_slice()),
            (SupportedOsId::Ubuntu, "24.04", &["8.3", "8.4"]),
            (SupportedOsId::Almalinux, "9.6", &["8.3", "8.4"]),
        ] {
            let os = os(id, version);
            assert_eq!(
                profile_view(&PROFILES[1], &os)["phpVersions"],
                json!(wanted)
            );
            for profile in PROFILES.iter().filter(|p| p.engine == "apache") {
                let mut selection = Selection::of(profile);
                selection.php_versions = php_built_here(profile.php_versions, &os);
                plan(&selection, &os).unwrap();
            }
        }
    }

    #[test]
    fn only_mpm_itk_isolation_is_accepted() {
        let sel = parse_selection(
            &json!({ "profileId": "apache-itk-fpm", "mpm": "mpm_itk" }),
            "x",
        )
        .unwrap();
        assert_eq!(sel, Selection::of(&PROFILES[0]));
        let prefork = parse_selection(&json!({ "mpm": "prefork" }), "apache-itk-fpm").unwrap_err();
        assert_eq!(prefork.detail["reason"], "mpm_isolation_required");
        let two = parse_selection(
            &json!({ "modules": ["mpm_event", "mod_ssl"], "mpm": "itk" }),
            "apache-itk-fpm",
        )
        .unwrap_err();
        assert_eq!(
            (two.code, two.detail["reason"].clone()),
            (ErrorCode::Conflict, json!("multiple_mpms_selected"))
        );
        let none = parse_selection(&json!({ "mpms": [] }), "apache-itk-fpm").unwrap_err();
        assert_eq!(none.detail["reason"], "mpm_isolation_required");
        let bad = parse_selection(
            &json!({ "phpExtensions": ["sodium; rm -rf /"] }),
            "apache-itk-fpm",
        )
        .unwrap_err();
        assert_eq!(bad.detail["reason"], "invalid_phpExtensions");
        assert!(parse_selection(&json!({ "profileId": "unknown" }), "x").is_err());
    }

    #[test]
    fn a_debian_plan_installs_fixed_package_names_with_the_package_manager_argv() {
        let ubuntu = os(SupportedOsId::Ubuntu, "24.04");
        let sel = parse_selection(
            &json!({ "profileId": "apache-itk-hardened", "phpVersions": ["8.4"], "phpExtensions": ["imagick", "pdo_mysql"] }),
            "x",
        )
        .unwrap();
        let p = plan(&sel, &ubuntu).unwrap();
        assert!(p.blockers.is_empty(), "{:?}", p.blockers);
        for name in [
            "apache2",
            "libapache2-mpm-itk",
            "php8.4-fpm",
            "php8.4-imagick",
            "php8.4-mysql",
            "libapache2-mod-security2",
            "libapache2-mod-evasive",
            "nginx",
        ] {
            assert!(
                p.packages.contains(&name.to_owned()),
                "{name} in {:?}",
                p.packages
            );
        }
        let argv = install_argv(OsFamily::Debian, &["php8.4-imagick".to_owned()]);
        assert_eq!(
            argv,
            [
                "/usr/bin/apt-get",
                "install",
                "-y",
                "-q",
                "--no-install-recommends",
                "-o",
                "Dpkg::Options::=--force-confdef",
                "-o",
                "Dpkg::Options::=--force-confold",
                "--",
                "php8.4-imagick"
            ]
        );
        assert_eq!(
            runtime_binaries(&sel, &ubuntu).unwrap(),
            [("8.4".to_owned(), "/usr/bin/php8.4".to_owned())]
        );
    }

    #[test]
    fn jammy_refuses_the_modsecurity_stack_its_archive_does_not_build() {
        let jammy = os(SupportedOsId::Ubuntu, "22.04");
        let hardened = parse_selection(&json!({}), "apache-itk-hardened").unwrap();
        let refusal = plan(&hardened, &jammy).unwrap_err();
        assert_eq!(refusal.code, ErrorCode::EngineUnavailable);
        assert_eq!(
            refusal.message,
            "ModSecurity for nginx is not packaged for Ubuntu 22.04"
        );
        let plain = parse_selection(&json!({}), "apache-itk-fpm").unwrap();
        assert!(plan(&plain, &jammy).is_ok());
    }

    #[test]
    fn an_extension_without_a_reviewed_package_is_host_gated_and_lsphp_is_checked() {
        let alma = os(SupportedOsId::Almalinux, "9");
        let sel = parse_selection(
            &json!({ "phpExtensions": ["imagick", "zip"] }),
            "apache-itk-fpm",
        )
        .unwrap();
        let p = plan(&sel, &alma).unwrap();
        assert_eq!(
            p.blockers,
            ["PHP 8.3 imagick has no reviewed package on this OS"]
        );
        assert!(p.packages.contains(&"php83-php-pecl-zip".to_owned()));
        let ols = parse_selection(&json!({ "profileId": "openlitespeed-lsphp" }), "x").unwrap();
        let p = plan(&ols, &alma).unwrap();
        assert!(
            p.packages.contains(&"openlitespeed".to_owned())
                && p.packages.contains(&"lsphp83".to_owned())
        );
        assert!(!p.packages.iter().any(|n| n.starts_with("httpd")));
        // Every module the job then looks for has its package.
        let needs = |id, version, wanted: &[&str]| {
            let mut sel = ols.clone();
            sel.php_extensions.push("imagick".to_owned());
            let packages = plan(&sel, &os(id, version)).unwrap().packages;
            for name in wanted {
                assert!(
                    packages.contains(&(*name).to_owned()),
                    "{name}: {packages:?}"
                );
            }
        };
        needs(
            SupportedOsId::Ubuntu,
            "24.04",
            &[
                "lsphp83-curl",
                "lsphp83-intl",
                "lsphp83-opcache",
                "lsphp83-imagick",
            ],
        );
        needs(
            SupportedOsId::Almalinux,
            "9",
            &[
                "lsphp83-mbstring",
                "lsphp83-gd",
                "lsphp83-zip",
                "lsphp83-pecl-imagick",
            ],
        );
        assert_eq!(
            runtime_binaries(&ols, &alma).unwrap()[0].1,
            "/usr/local/lsws/lsphp83/bin/php"
        );
    }

    #[test]
    fn the_installed_engine_stays_off_beside_apache_and_starts_without_an_old_process_number() {
        for (id, version) in [
            (SupportedOsId::Debian, "12"),
            (SupportedOsId::Almalinux, "9.5"),
        ] {
            let profile = os(id, version);
            let script = stop_engine(&profile).argv.pop().unwrap();
            let line = format!(
                "\nConditionPathExists=!{}\n",
                crate::web_status::apache_include(&profile)
            );
            assert!(script.contains(&line), "{script}");
            for step in ["ExecStartPre", "ExecStopPost"] {
                let gone = format!("\n{step}=/bin/rm -rf /tmp/lshttpd\n");
                assert!(script.contains(&gone), "{script}");
            }
            assert!(script.contains("lswsctrl stop\nExecStopPost"), "{script}");
            assert!(script.contains("\nEOF\nif [ -f"), "{script}");
        }
    }

    #[test]
    fn php_module_listing_is_parsed() {
        let loaded = loaded_extensions(
            "[PHP Modules]\nCore\nmbstring\nPDO\npdo_mysql\n\n[Zend Modules]\nZend OPcache\n",
        );
        assert!(
            loaded.contains("opcache") && loaded.contains("pdo_mysql") && loaded.contains("pdo")
        );
    }
}
