//! Release packages (`/host/upgrade/packages`): the packages and source builds each feature of
//! the installed release declares, which of them are missing, and the operator retry that
//! installs only the missing ones as one host job. The job kind carries the release, so its
//! finished jobs are the record of the release; there is no second state file.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, OsFamily, Result, StoredMessage};
use xpanel_os::{ReleaseFeature, XpanelOsProfile, profile_for_supported_os, release_features};

use crate::crypto_util::sha256_hex;
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::LinuxHostExecutor;
use crate::host_jobs::{JobPlan, JobStep, PACKAGE_ENV};
use crate::host_packages::{install_argv, installed_packages};
use crate::ports::now_iso_millis_utc;
use crate::routes::AgentAppState;

pub const JOB_KIND: &str = "system.packages.release";
const INSTALLER: &str = "/opt/xpanel/current/scripts/install.sh";
/// A failed install must not cost the features after it: each step only tries, and the
/// package re-read of the verification decides the outcome.
const DEBIAN_TRY: &[i32] = &[0, 100];
const RHEL_TRY: &[i32] = &[0, 1];
/// systemctl exits 5 on a unit that is not loaded, which is what a failed install leaves.
const SYSTEMCTL_TRY: &[i32] = &[0, 1, 5];

/// One feature's state: `missing` lists absent packages and source build ids.
pub fn feature_rows(
    features: &[ReleaseFeature],
    installed: &BTreeMap<String, String>,
    exists: impl Fn(&str) -> bool,
) -> Vec<Value> {
    features
        .iter()
        .map(|f| {
            let present = |n: &String| installed.contains_key(n);
            if !f.selected_by.is_empty() && !f.selected_by.iter().any(present) {
                return json!({ "id": f.id, "state": "not-selected", "missing": [] });
            }
            let missing: Vec<String> = f
                .packages
                .iter()
                .filter(|n| !present(n))
                .cloned()
                .chain(
                    f.builds
                        .iter()
                        .filter(|b| !exists(&b.path))
                        .map(|b| b.id.clone()),
                )
                .collect();
            let state = if missing.is_empty() {
                "complete"
            } else {
                "missing"
            };
            json!({ "id": f.id, "state": state, "missing": missing })
        })
        .collect()
}

fn missing_names(rows: &[Value]) -> Vec<String> {
    let mut out: Vec<String> = rows
        .iter()
        .flat_map(|r| r["missing"].as_array().cloned().unwrap_or_default())
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    out.dedup();
    out
}

/// The steps that install what `rows` lists as missing: a list refresh on Debian, one
/// install per feature, its source builds, then the distribution daemons it keeps off.
pub fn retry_steps(
    profile: &XpanelOsProfile,
    features: &[ReleaseFeature],
    rows: &[Value],
) -> Vec<JobStep> {
    let family = profile.family;
    let try_codes = match family {
        OsFamily::Debian => DEBIAN_TRY,
        OsFamily::Rhel => RHEL_TRY,
    };
    let mut steps = Vec::new();
    if family == OsFamily::Debian {
        steps.push(
            JobStep::new(
                "refresh-lists",
                StoredMessage::new("Refresh the package lists", json!({})),
                crate::system_updates::refresh_argv(family),
                600,
            )
            .with_env(PACKAGE_ENV),
        );
    }
    let wanted: Vec<(&ReleaseFeature, Vec<String>)> = features
        .iter()
        .filter_map(|f| {
            let row = rows.iter().find(|r| r["id"] == f.id.as_str())?;
            let missing: Vec<String> = row["missing"]
                .as_array()?
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect();
            (!missing.is_empty()).then_some((f, missing))
        })
        .collect();
    for (f, missing) in &wanted {
        let packages: Vec<String> = f
            .packages
            .iter()
            .filter(|p| missing.contains(p))
            .cloned()
            .collect();
        if !packages.is_empty() {
            steps.push(
                JobStep::new(
                    &format!("install-{}", f.id.replace('.', "-")),
                    StoredMessage::new(
                        "Install the missing packages of {feature}",
                        json!({ "feature": f.id }),
                    ),
                    install_argv(family, &packages),
                    1800,
                )
                .with_env(PACKAGE_ENV)
                .with_ok_codes(try_codes),
            );
        }
    }
    for (f, missing) in &wanted {
        for b in f.builds.iter().filter(|b| missing.contains(&b.id)) {
            steps.push(
                JobStep::new(
                    &format!("build-{}", b.id),
                    StoredMessage::new(
                        "Build {name} from its pinned source",
                        json!({ "name": b.id }),
                    ),
                    vec![
                        "/bin/bash".into(),
                        INSTALLER.into(),
                        format!("--el-source-build={}", b.id),
                    ],
                    1800,
                )
                .with_ok_codes(RHEL_TRY),
            );
        }
    }
    for (f, missing) in &wanted {
        if !f.packages.iter().any(|p| missing.contains(p)) {
            continue;
        }
        for unit in &f.daemons_off {
            // A stock unit that crashed on install (its port is taken) stays failed until cleared.
            for (verb, word) in [
                ("stop", "stop"),
                ("disable", "disable"),
                ("reset-failed", "clear"),
            ] {
                steps.push(
                    JobStep::new(
                        &format!("{verb}-{unit}"),StoredMessage::new("{verb, select, stop {Stop the distribution service {unit}} clear {Clear the failed state of {unit}} other {Disable the distribution service {unit}}}", json!({ "verb": word, "unit": unit })),
                        vec![profile.bin.systemctl.clone(), verb.into(), unit.clone()],
                        60,
                    )
                    .with_ok_codes(SYSTEMCTL_TRY),
                );
            }
        }
    }
    steps
}

struct Observed {
    profile: XpanelOsProfile,
    features: Vec<ReleaseFeature>,
    rows: Vec<Value>,
}

async fn observe(executor: &LinuxHostExecutor, state: &AgentAppState) -> Result<Observed> {
    let profile = profile_for_supported_os(&state.os)?;
    let features = release_features(&profile)?;
    let installed = installed_packages(executor, profile.family).await?;
    let rows = feature_rows(&features, &installed, |p| Path::new(p).is_file());
    Ok(Observed {
        profile,
        features,
        rows,
    })
}

fn kind(state: &AgentAppState) -> String {
    format!("{JOB_KIND}:{}", state.lifecycle.current_version)
}

/// `GET /host/upgrade/packages`.
pub async fn read_view(state: &AgentAppState) -> Result<Value> {
    let release = state.lifecycle.current_version.clone();
    let mut view = json!({
        "state": "unavailable", "summary": "package-database-unavailable", "release": release,
        "observedAt": now_iso_millis_utc(), "revision": null, "features": [], "missing": [],
        "jobStatus": "none", "jobReference": "",
    });
    let Ok(seen) = observe(&state.executor, state).await else {
        return Ok(view);
    };
    let kind = kind(state);
    let job = state
        .db
        .list_durable_jobs(Some(&kind), None, 20)
        .await?
        .into_iter()
        .find(|j| j.kind == kind);
    let active = job
        .as_ref()
        .is_some_and(|j| j.status == "queued" || j.status == "running");
    let missing = missing_names(&seen.rows);
    view["state"] = json!("read");
    view["summary"] = json!(if active {
        "job-active"
    } else if missing.is_empty() {
        "complete"
    } else {
        "missing"
    });
    view["revision"] = json!(sha256_hex(
        json!({ "release": release, "features": seen.rows })
            .to_string()
            .as_bytes()
    ));
    view["features"] = json!(seen.rows);
    view["missing"] = json!(missing);
    if let Some(j) = job {
        view["jobStatus"] = json!(j.status);
        view["jobReference"] = json!(j.reference_code.unwrap_or_default());
    }
    Ok(view)
}

/// `POST /host/upgrade/packages/retry`: installs what is still missing of the revision the
/// operator reviewed.
pub async fn retry(state: &AgentAppState, body: &Value, actor: &str) -> Result<Value> {
    let expected = body
        .as_object()
        .filter(|o| o.len() == 1)
        .and_then(|o| o.get("expectedRevision"))
        .and_then(Value::as_str)
        .filter(|r| r.len() == 64 && r.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| {
            xpanel_err(
                ErrorCode::Validation,
                "the observed package revision is required",
            )
        })?;
    let view = read_view(state).await?;
    let refuse = |message: &str, reason: &Value| {
        xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            message,
            &[("reason", reason.clone()), ("stateChanged", json!(false))],
        )
    };
    if view["state"] != "read" {
        return Err(refuse(
            "the package database could not be observed",
            &view["summary"],
        ));
    }
    if view["revision"] != expected {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            "installed packages changed since they were reviewed",
            &[
                ("currentRevision", view["revision"].clone()),
                ("stateChanged", json!(false)),
            ],
        ));
    }
    match view["summary"].as_str() {
        Some("job-active") => {
            return Err(refuse(
                "a package job of this release is still running",
                &json!("job-active"),
            ));
        }
        Some("complete") => {
            return Err(refuse(
                "every declared package is already installed",
                &json!("nothing-missing"),
            ));
        }
        _ => {}
    }
    let safety = crate::system_updates::observe_safety(&state.executor, state.os.family).await;
    if safety["writers"].as_array().is_none_or(|w| !w.is_empty()) || safety["database"] != "clean" {
        return Err(refuse(
            "a package manager is at work or the package database needs repair",
            &json!("package-safety"),
        ));
    }
    let seen = observe(&state.executor, state).await?;
    let steps = retry_steps(&seen.profile, &seen.features, &seen.rows);
    let executor: Arc<LinuxHostExecutor> = state.executor.clone();
    let (features, family) = (seen.features.clone(), seen.profile.family);
    let plan = JobPlan {
        kind: kind(state),
        summary: StoredMessage::new(
            "Install the packages release {version} declares",
            json!({ "version": state.lifecycle.current_version }),
        ),
        account_id: None,
        detail: json!({ "release": state.lifecycle.current_version, "revision": expected, "missing": view["missing"] }),
        steps,
        on_failure: vec![],
        verify: Some(Box::new(move || {
            Box::pin(async move {
                let installed = installed_packages(&executor, family)
                    .await
                    .map_err(|e| e.message)?;
                let rows = feature_rows(&features, &installed, |p| Path::new(p).is_file());
                let missing = missing_names(&rows);
                if missing.is_empty() {
                    Ok(json!({ "missing": [] }))
                } else {
                    Err(format!("still missing: {}", missing.join(" ")))
                }
            })
        })),
    };
    let job = state.jobs.submit(plan, actor).await?;
    Ok(json!({ "job": { "id": job.id, "status": job.status } }))
}

/// Spacing of [`tick`]; the first run is at agent start, right after an upgrade.
pub const INTERVAL_SECS: u64 = 3600;

/// Queues the install job of the running release when it declares packages the host lacks and
/// no job of this release ran yet. A failed job is left for the operator's retry. An agent
/// that is not root cannot install packages, so it queues nothing.
pub async fn tick(state: &AgentAppState) -> Result<String> {
    if !nix::unistd::geteuid().is_root() {
        return Ok("agent is not root".to_owned());
    }
    let view = read_view(state).await?;
    if view["summary"] != "missing" || view["jobStatus"] != "none" {
        return Ok(format!(
            "{}, job {}",
            view["summary"].as_str().unwrap_or("unavailable"),
            view["jobStatus"].as_str().unwrap_or("none")
        ));
    }
    let revision = view["revision"].clone();
    retry(
        state,
        &json!({ "expectedRevision": revision }),
        "system:release-packages",
    )
    .await?;
    Ok(format!("queued {}", view["missing"]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use xpanel_os::ReleaseSourceBuild;

    fn feature(id: &str, packages: &[&str], selected_by: &[&str]) -> ReleaseFeature {
        ReleaseFeature {
            id: id.into(),
            packages: packages.iter().map(|s| s.to_string()).collect(),
            selected_by: selected_by.iter().map(|s| s.to_string()).collect(),
            builds: Vec::new(),
            daemons_off: Vec::new(),
        }
    }

    #[test]
    fn rows_list_missing_packages_and_builds_and_skip_unselected_features() {
        let mut web = feature("web-stats", &["awstats"], &[]);
        web.builds.push(ReleaseSourceBuild {
            id: "webalizer".into(),
            path: "/usr/bin/webalizer".into(),
        });
        let features = [
            feature("tools", &["curl", "jq"], &[]),
            web,
            feature("mariadb", &["mariadb-server"], &["mariadb-server"]),
        ];
        let installed = BTreeMap::from([("curl".to_string(), "8".to_string())]);
        let rows = feature_rows(&features, &installed, |_| false);
        assert_eq!(
            rows,
            [
                json!({ "id": "tools", "state": "missing", "missing": ["jq"] }),
                json!({ "id": "web-stats", "state": "missing", "missing": ["awstats", "webalizer"] }),
                json!({ "id": "mariadb", "state": "not-selected", "missing": [] }),
            ]
        );
        assert_eq!(missing_names(&rows), ["jq", "awstats", "webalizer"]);
    }

    #[test]
    fn retry_installs_only_the_missing_packages_with_fixed_argv() {
        let os = xpanel_os::SupportedOs {
            family: OsFamily::Debian,
            id: xpanel_os::SupportedOsId::Ubuntu,
            version_id: "24.04".into(),
            major: 24,
            codename: "noble".into(),
        };
        let profile = profile_for_supported_os(&os).unwrap();
        let mut dav = feature("web-disk", &["apache2", "libapache2-mod-dav"], &[]);
        dav.daemons_off = vec!["apache2.service".into()];
        let features = [feature("tools", &["curl", "jq"], &[]), dav];
        let rows = [
            json!({ "id": "tools", "state": "missing", "missing": ["jq"] }),
            json!({ "id": "web-disk", "state": "missing", "missing": ["libapache2-mod-dav"] }),
        ];
        let steps = retry_steps(&profile, &features, &rows);
        let argv: Vec<Vec<String>> = steps.iter().map(|s| s.argv.clone()).collect();
        assert_eq!(argv[0], ["/usr/bin/apt-get", "update", "-q"]);
        assert_eq!(argv[1].last().unwrap(), "jq");
        assert_eq!(argv[1][..2], ["/usr/bin/apt-get", "install"]);
        assert!(!argv[1].contains(&"curl".to_string()), "{argv:?}");
        assert_eq!(argv[2].last().unwrap(), "libapache2-mod-dav");
        assert_eq!(
            argv[3],
            [
                profile.bin.systemctl.clone(),
                "stop".into(),
                "apache2.service".into()
            ]
        );
        assert_eq!(
            argv[5],
            [
                profile.bin.systemctl.clone(),
                "reset-failed".into(),
                "apache2.service".into()
            ]
        );
        assert_eq!(steps[1].ok_codes, DEBIAN_TRY);
        assert_eq!(steps.len(), 6);
    }
}
