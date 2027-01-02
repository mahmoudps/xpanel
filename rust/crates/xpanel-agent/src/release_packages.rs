//! Release packages (`/host/upgrade/packages`): the packages and source builds each feature of
//! the installed release declares, which of them are missing, and the operator retry that
//! installs only the missing ones as one host job. The job kind carries the release, so its
//! finished jobs are the record of the release; there is no second state file.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, OsFamily, Result, StoredMessage};
use xpanel_os::web::CONVERTING_FILE;
use xpanel_os::{
    PHP_REPOSITORY_BUILD, ReleaseFeature, XpanelOsProfile, profile_for_supported_os,
    release_features,
};

use crate::crypto_util::sha256_hex;
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::LinuxHostExecutor;
use crate::host_jobs::{INTERRUPTED, JobPlan, JobStep, PACKAGE_ENV};
use crate::host_packages::{install_argv, installed_packages};
use crate::ports::{AgentDbPort, DurableJobRecord, now_iso_millis_utc};
use crate::routes::AgentAppState;

pub const JOB_KIND: &str = "system.packages.release";
pub(crate) const INSTALLER: &str = "/opt/xpanel/current/scripts/install.sh";
/// A failed install must not cost the features after it: each step only tries, and the
/// package re-read of the verification decides the outcome.
const DEBIAN_TRY: &[i32] = &[0, 100];
const RHEL_TRY: &[i32] = &[0, 1];
const INSTALLER_TRY: &[i32] = &[0, 1];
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
            let (title, option) = if b.id == PHP_REPOSITORY_BUILD {
                (
                    StoredMessage::new("Add the PHP package repository", json!({})),
                    "--add-php-repository".to_owned(),
                )
            } else {
                (
                    StoredMessage::new(
                        "Build {name} from its pinned source",
                        json!({ "name": b.id }),
                    ),
                    format!("--el-source-build={}", b.id),
                )
            };
            steps.push(
                JobStep::new(
                    &format!("build-{}", b.id),
                    title,
                    vec!["/bin/bash".into(), INSTALLER.into(), option],
                    1800,
                )
                .with_ok_codes(INSTALLER_TRY),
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

/// The newest package job of the running release.
async fn newest_job(db: &dyn AgentDbPort, kind: &str) -> Result<Option<DurableJobRecord>> {
    let jobs = db.list_durable_jobs(Some(kind), None, 20).await?;
    Ok(jobs.into_iter().find(|j| j.kind == kind))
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
    let job = newest_job(state.db.as_ref(), &kind(state)).await?;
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

/// Spacing of [`tick`]; the first run is at agent start, once the units of the release are in place.
pub const INTERVAL_SECS: u64 = 3600;

/// No job of the release came to an end of its own yet. One that a restart cut off says nothing
/// about the packages, so it is not left for the operator as a failed one is.
fn never_ended(newest: Option<&DurableJobRecord>) -> bool {
    newest.is_none_or(|j| j.status == "failed" && j.error.as_deref() == Some(INTERRUPTED))
}

/// Queues the install job of the running release when it declares packages the host lacks and
/// no job of this release ran to its end yet. A failed job is left for the operator's retry. An
/// agent that is not root cannot install packages, so it queues nothing, and a conversion in place
/// has the server's packages and processor for itself.
pub async fn tick(state: &AgentAppState) -> Result<String> {
    if Path::new(CONVERTING_FILE).exists() {
        return Ok("waiting for the end of the conversion".to_owned());
    }
    if !nix::unistd::geteuid().is_root() {
        return Ok("agent is not root".to_owned());
    }
    let view = read_view(state).await?;
    let newest = newest_job(state.db.as_ref(), &kind(state)).await?;
    if view["summary"] != "missing" || !never_ended(newest.as_ref()) {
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
    use crate::host_jobs::{HostJobRunner, HostStepRunner, RUNNER_MARK};
    use crate::ports::now_iso_utc;
    use crate::state_store::LocalAgentDb;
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

    #[tokio::test]
    async fn a_job_cut_off_by_a_restart_is_queued_again_and_a_failed_one_is_not() {
        let dir = crate::test_dir::TestDir::new("xpanel-release-packages");
        let db: Arc<dyn AgentDbPort> = Arc::new(LocalAgentDb::new(Path::new(":memory:"), &dir));
        let kind = format!("{JOB_KIND}:0.1.9");
        assert!(never_ended(
            newest_job(db.as_ref(), &kind).await.unwrap().as_ref()
        ));

        let job: DurableJobRecord = serde_json::from_value(json!({
            "id": uuid::Uuid::new_v4().to_string(), "kind": kind, "status": "running", "actor": "root",
            "detail": { "runner": RUNNER_MARK }, "createdAt": now_iso_utc(), "updatedAt": now_iso_utc(),
        }))
        .unwrap();
        db.enqueue_durable_job(job).await.unwrap();
        let running = newest_job(db.as_ref(), &kind).await.unwrap().unwrap();
        assert!(!never_ended(Some(&running)));

        // The next start of the agent finds the job its restart cut off.
        let next = HostJobRunner::start(db.clone(), Arc::new(HostStepRunner), Arc::new(|| false));
        assert_eq!(next.recover().await.unwrap(), 1);
        let cut = newest_job(db.as_ref(), &kind).await.unwrap().unwrap();
        assert!(never_ended(Some(&cut)));

        for (status, error) in [
            ("failed", Some("still missing: jq")),
            ("cancelled", None),
            ("succeeded", None),
        ] {
            let ended = DurableJobRecord {
                status: status.into(),
                error: error.map(str::to_owned),
                ..cut.clone()
            };
            assert!(!never_ended(Some(&ended)), "{status}");
        }
    }

    #[test]
    fn a_server_installed_without_its_php_repository_gets_it_from_the_installer() {
        let profile = profile_for_supported_os(&xpanel_os::SupportedOs {
            family: OsFamily::Debian,
            id: xpanel_os::SupportedOsId::Ubuntu,
            version_id: "26.04".into(),
            major: 26,
            codename: "resolute".into(),
        })
        .unwrap();
        let features = release_features(&profile).unwrap();
        let packages = features.iter().flat_map(|f| f.packages.iter().cloned());
        let installed: BTreeMap<String, String> = packages.map(|p| (p, "1".into())).collect();
        let rows = feature_rows(&features, &installed, |_| false);
        assert_eq!(missing_names(&rows), [PHP_REPOSITORY_BUILD]);
        let steps = retry_steps(&profile, &features, &rows);
        assert_eq!(steps.len(), 2);
        assert_eq!(
            steps[1].argv,
            ["/bin/bash", INSTALLER, "--add-php-repository"]
        );
        assert!(missing_names(&feature_rows(&features, &installed, |_| true)).is_empty());
    }

    #[test]
    fn an_updated_server_gets_the_old_names_of_time_zones_where_they_are_a_package() {
        let missing = |release: &str| {
            let os = xpanel_os::parse_os_release(release)
                .and_then(|r| xpanel_os::classify_release(&r))
                .unwrap();
            let profile = profile_for_supported_os(&os).unwrap();
            let features = release_features(&profile).unwrap();
            let packages = features.iter().flat_map(|f| f.packages.iter().cloned());
            let installed = packages
                .filter(|p| p != "tzdata-legacy")
                .map(|p| (p, "1".into()))
                .collect();
            let rows = feature_rows(&features, &installed, |_| true);
            let steps = retry_steps(&profile, &features, &rows);
            let last = steps.last().and_then(|s| s.argv.last().cloned());
            (missing_names(&rows), last)
        };
        for release in [
            "ID=ubuntu\nVERSION_ID=\"24.04\"\nVERSION_CODENAME=noble\n",
            "ID=ubuntu\nVERSION_ID=\"26.04\"\nVERSION_CODENAME=resolute\n",
            "ID=debian\nVERSION_ID=\"13\"\nVERSION_CODENAME=trixie\n",
        ] {
            let (names, installs) = missing(release);
            assert_eq!(names, ["tzdata-legacy"], "{release}");
            assert_eq!(installs.as_deref(), Some("tzdata-legacy"));
        }
        for release in [
            "ID=ubuntu\nVERSION_ID=\"22.04\"\nVERSION_CODENAME=jammy\n",
            "ID=debian\nVERSION_ID=\"12\"\nVERSION_CODENAME=bookworm\n",
        ] {
            assert!(missing(release).0.is_empty(), "{release}");
        }
        let installer = include_str!("../../../../scripts/install.sh");
        assert!(
            installer.contains(
                r"=~ ^(ubuntu22\.04|debian12)$ ]] || BOOTSTRAP_PACKAGES+=(tzdata-legacy)"
            )
        );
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
