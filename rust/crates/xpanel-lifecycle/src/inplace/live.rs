//! The parts a release is built with: each panel's detector, plan and facts
//! ([`super::panels`]), the checks and the mapping report ([`super::checks`]), and the installer
//! of the release `xpanel-ctl` runs from.

use std::path::PathBuf;

use super::model::{
    Account, Check, Detection, Host, Mapping, Notice, Panel, PanelFacts, Pass, Plan,
};
use super::panels::{self, stack};
use super::parts::{Adoption, Parts, RunCtx};
use super::system::{Packager, last_line, run, run_ok};
use super::{checks, panels::glob_match};
use crate::error::{LifecycleError, Result};

/// The parts of the release at `release` (the folder holding `rust/bin/xpanel-ctl` and
/// `scripts/install.sh`).
pub struct Live {
    release: PathBuf,
}

impl Live {
    pub fn new(release: PathBuf) -> Self {
        Self { release }
    }

    /// The release the running `xpanel-ctl` belongs to: `<release>/rust/bin/xpanel-ctl`.
    pub fn of_running_program() -> Result<Self> {
        let exe = std::env::current_exe()
            .and_then(|p| p.canonicalize())
            .map_err(LifecycleError::io_with("find the running xpanel-ctl"))?;
        let release = exe.ancestors().nth(3).ok_or_else(|| {
            LifecycleError::prerequisite(
                "INPLACE_RELEASE_UNKNOWN",
                format!("{} is not inside a release", exe.display()),
            )
        })?;
        Ok(Self::new(release.to_owned()))
    }

    fn installer(&self) -> String {
        self.release
            .join("scripts/install.sh")
            .to_string_lossy()
            .into_owned()
    }

    fn installer_argv<'a>(
        &'a self,
        installer: &'a str,
        dry_run: bool,
        args: &'a [String],
    ) -> Vec<&'a str> {
        let mut argv = vec!["bash", installer];
        if dry_run {
            argv.push("--dry-run");
        }
        argv.push("--new-install");
        argv.extend(args.iter().map(String::as_str));
        argv
    }
}

/// A package the server keeps whatever the old panel brought (the database server).
fn kept(package: &str) -> bool {
    stack::KEPT_PACKAGES.iter().any(|k| glob_match(k, package))
}

fn not_built() -> LifecycleError {
    LifecycleError::prerequisite(
        "INPLACE_ADOPTION_NOT_BUILT",
        "the in-place adoption of accounts is not built into this release",
    )
}

impl Parts for Live {
    fn detect(&self, host: &dyn Host) -> Result<Detection> {
        panels::detect(host)
    }

    fn plan(
        &self,
        host: &dyn Host,
        detection: &Detection,
        installer_args: &[String],
    ) -> Result<Plan> {
        panels::plan(host, detection, installer_args)
    }

    fn facts(&self, panel: Panel) -> Result<&'static PanelFacts> {
        Ok(panels::facts(panel))
    }

    /// Simulates the removal of the old panel's packages and runs the installer's own dry run
    /// with the options the cutover gives it. xPanel's own apply checks every web, mail and DNS
    /// setting it renders (`nginx -t` and the rest) before it reloads a server, so a setting that
    /// fails stops the install, which rolls the run back.
    fn stage(
        &self,
        host: &dyn Host,
        _run: &RunCtx,
        plan: &Plan,
        installer_args: &[String],
    ) -> Result<Vec<Notice>> {
        let mut notices = Vec::new();
        let packager = Packager::of(&plan.detection.os.id)?;
        let taken = packager.removal_takes(host, &plan.retired.packages)?;
        let kept: Vec<&String> = taken.iter().filter(|p| kept(p)).collect();
        if !kept.is_empty() {
            return Err(LifecycleError::prerequisite(
                "INPLACE_REMOVAL_TAKES_KEPT",
                format!(
                    "removing the old panel's packages would also remove {}, which the server keeps",
                    kept.iter()
                        .map(|p| p.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ));
        }
        if packager == Packager::Dnf && !taken.is_empty() {
            // shortcut: rpm names dependents by full version only, so any dependent outside the
            // plan stops the run; name them per package once a qualification shows which recur.
            return Err(LifecycleError::prerequisite(
                "INPLACE_REMOVAL_TAKES_MORE",
                format!(
                    "removing the old panel's packages would also remove {}, which the plan does not retire",
                    taken.join(", ")
                ),
            ));
        }
        if !taken.is_empty() {
            notices.push(Notice {
                code: "packages-removed-with-panel".to_owned(),
                message: format!(
                    "removing the old panel's packages also removes {}",
                    taken.join(", ")
                ),
                subject: None,
            });
        }
        let installer = self.installer();
        let out = run(host, &self.installer_argv(&installer, true, installer_args))?;
        if !out.ok() {
            return Err(LifecycleError::prerequisite(
                "INPLACE_INSTALLER_REFUSED",
                format!(
                    "the installer's dry run refused the options: {}",
                    last_line(&out.stderr)
                ),
            ));
        }
        Ok(notices)
    }

    fn probe(&self, host: &dyn Host, plan: &Plan, pass: Pass) -> Result<Vec<Check>> {
        checks::probe(host, plan, pass)
    }

    fn mapping(&self, host: &dyn Host, plan: &Plan) -> Result<Vec<Mapping>> {
        checks::mapping(host, plan)
    }

    fn install(
        &self,
        host: &dyn Host,
        _run: &RunCtx,
        _plan: &Plan,
        installer_args: &[String],
    ) -> Result<()> {
        let installer = self.installer();
        run_ok(
            host,
            &self.installer_argv(&installer, false, installer_args),
        )
        .map(|_| ())
    }

    fn adoption(&self, _: &dyn Host, _: &RunCtx, _: &Plan, _: &Account) -> Result<Vec<Adoption>> {
        Err(not_built())
    }

    fn adopt(
        &self,
        _: &dyn Host,
        _: &RunCtx,
        _: &Plan,
        _: &Account,
        _: &Adoption,
    ) -> Result<Vec<Notice>> {
        Err(not_built())
    }

    fn unadopt(&self, _: &dyn Host, _: &RunCtx, _: &str, _: &str) -> Result<()> {
        Err(not_built())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inplace::model::{Output, Retired};
    use crate::inplace::panels::fixture::Fixture;
    use crate::inplace::parts::RunCtx;

    fn ctx() -> RunCtx {
        RunCtx {
            id: "r".into(),
            snapshot: "/s".into(),
            quarantine: "/q".into(),
            work: "/w".into(),
            dry_run: true,
        }
    }

    fn plan(os: &str, packages: &[&str]) -> Plan {
        let mut p: Plan = serde_json::from_value(serde_json::json!({
            "detection": {
                "panel": "cpanel", "panelVersion": null, "alsoPresent": [],
                "os": { "id": os, "versionId": "9", "supported": true, "container": null },
                "stack": { "web": [], "php": [], "mail": [], "databases": [], "dns": [], "firewall": [] },
                "freeBytes": [], "ports": [], "database": null
            },
            "inventory": { "accounts": [], "packages": [], "settingsFiles": [] },
            "adopted": [], "converted": [], "retired": {
                "units": [], "packages": [], "packageSources": [], "paths": [], "systemUsers": [],
                "databases": [], "cronMarks": [], "deferred": []
            },
            "notices": [], "refusals": [], "neededBytes": 0
        }))
        .expect("plan");
        p.retired = Retired {
            packages: packages.iter().map(|s| (*s).to_owned()).collect(),
            ..Retired::default()
        };
        p
    }

    fn reply(status: i32, stdout: &str, stderr: &str) -> Output {
        Output {
            status,
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    #[test]
    fn stage_simulates_the_removal_then_runs_the_installers_dry_run_with_the_options() {
        let mut fx = Fixture::new();
        fx.answer_with(&["apt-get", "-s"], |_, _| {
            reply(
                0,
                "Remv exim4 [4.97]\nRemv exim4-config [4.97]\nRemv mailutils [1:3.17]\n",
                "",
            )
        })
        .answer(&["bash"], "Package List ...\n");
        let live = Live::new("/opt/xpanel/releases/1.0.0".into());
        let args = vec!["--with-mail".to_owned()];
        let notices = live
            .stage(
                &fx,
                &ctx(),
                &plan("ubuntu", &["exim4", "exim4-config"]),
                &args,
            )
            .expect("stage");
        assert_eq!(notices.len(), 1);
        assert!(
            notices[0].message.ends_with("mailutils"),
            "{:?}",
            notices[0]
        );
        assert_eq!(
            fx.calls(),
            [
                vec!["apt-get", "-s", "-q", "remove", "exim4", "exim4-config"],
                vec![
                    "bash",
                    "/opt/xpanel/releases/1.0.0/scripts/install.sh",
                    "--dry-run",
                    "--new-install",
                    "--with-mail"
                ],
            ]
        );
    }

    #[test]
    fn stage_refuses_a_removal_that_takes_the_database_server_or_more_than_the_plan_on_rpm() {
        let mut fx = Fixture::new();
        fx.answer_with(&["apt-get", "-s"], |_, _| {
            reply(
                0,
                "Remv cpanel-perl [1]\nRemv mariadb-server [1:10.11]\n",
                "",
            )
        });
        let live = Live::new("/r".into());
        let err = live
            .stage(&fx, &ctx(), &plan("ubuntu", &["cpanel-perl"]), &[])
            .expect_err("the database server is kept");
        assert_eq!(err.code(), "INPLACE_REMOVAL_TAKES_KEPT");
        assert!(
            !fx.calls().iter().any(|c| c[0] == "bash"),
            "no installer run"
        );

        let mut fx = Fixture::new();
        fx.answer_with(&["rpm", "-e"], |_, _| {
            reply(
                1,
                "",
                "error: Failed dependencies:\n\tcpanel-perl is needed by (installed) cpanel-tools-1.0-1.x86_64\n",
            )
        });
        let err = live
            .stage(&fx, &ctx(), &plan("almalinux", &["cpanel-perl"]), &[])
            .expect_err("a dependent outside the plan");
        assert_eq!(err.code(), "INPLACE_REMOVAL_TAKES_MORE");
    }

    #[test]
    fn a_refused_dry_run_of_the_installer_stops_the_stage_with_its_words() {
        let mut fx = Fixture::new();
        fx.answer_with(&["bash"], |_, _| {
            reply(
                1,
                "",
                "ERROR: Explicit release trust and DNS address options require --new-install.\n",
            )
        });
        let err = Live::new("/r".into())
            .stage(&fx, &ctx(), &plan("ubuntu", &[]), &[])
            .expect_err("refused");
        assert_eq!(err.code(), "INPLACE_INSTALLER_REFUSED");
        assert!(err.to_string().contains("require --new-install"));
    }
}
