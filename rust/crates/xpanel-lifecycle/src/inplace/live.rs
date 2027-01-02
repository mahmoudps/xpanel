//! The parts a release is built with: each panel's detector, plan and facts
//! ([`super::panels`]), the checks and the mapping report ([`super::checks`]), and the installer
//! of the release `xpanel-ctl` runs from.

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use xpanel_os::db::{
    DATABASE_ADMIN, PANEL_SIGN_IN, TWEAK_DEFAULT_COLLATION, TWEAK_DEFAULT_MODE, default_options,
};
use xpanel_os::profiles;
use xpanel_os::validate::{PHP_EXCEPTION_FUNCTIONS, PHP_FROM_SOURCE};
use xpanel_state::validate::{MAX_ACCOUNT_UID, MIN_ACCOUNT_UID};

use super::built::server_program;
use super::model::{
    Account, Check, Detection, Host, Mapping, Notice, Panel, PanelFacts, Pass, Plan, ServerFacts,
};
use super::panels::{self, notice};
use super::parts::{Adoption, AdoptionJob, AdoptionList, Parts, RunCtx};
use super::system::{
    IDENTITY_FILES, Packager, exists, last_line, private_dir, run, run_ok, valid_package,
    write_private,
};
use super::{checks, snapshot};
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
        argv.extend(["--new-install", "--in-place-run"]);
        argv.extend(args.iter().map(String::as_str));
        argv
    }

    /// What the installer's dry run prints on this server, or why it refuses.
    fn dry_run(
        &self,
        host: &dyn Host,
        args: &[String],
    ) -> Result<std::result::Result<String, String>> {
        let installer = self.installer();
        let out = run(host, &self.installer_argv(&installer, true, args))?;
        if out.ok() {
            return Ok(Ok(String::from_utf8_lossy(&out.stdout).into_owned()));
        }
        let why = last_line(&out.stderr);
        Ok(Err(why.trim_start_matches("ERROR: ").to_owned()))
    }
}

/// The options the installer gets of those the run was given: a server that keeps its MySQL gets no
/// MariaDB beside it, whose service the installer would start.
fn options(detection: &Detection, given: &[String]) -> Vec<String> {
    let mysql = panels::keeps_mysql(detection);
    let left = given
        .iter()
        .filter(|o| !(mysql && *o == panels::WITH_MARIADB) && *o != KEEP_PHP_FUNCTIONS);
    left.cloned().collect()
}

/// The option of a conversion that turns on for the server the PHP functions xPanel turns off and
/// an administrator may allow. A site keeps off what the old panel forbade it.
const KEEP_PHP_FUNCTIONS: &str = "--keep-php-functions";

/// What a site loses without [`KEEP_PHP_FUNCTIONS`]: the checks see it only once the sites are down.
fn functions_off(plan: &Plan, given: &[String]) -> Option<Notice> {
    let php = (plan.inventory.accounts.iter()).any(|a| a.domains.iter().any(|d| d.php.is_some()));
    (php && !given.iter().any(|o| o == KEEP_PHP_FUNCTIONS)).then(|| {
        notice(
            "php-functions-off",
            format!(
                "xPanel turns off the PHP functions {} for every website: a site that calls one may answer with an error, and the conversion is then taken back. {KEEP_PHP_FUNCTIONS} leaves on those that the old panel allowed",
                PHP_EXCEPTION_FUNCTIONS.join(", ")
            ),
            None,
        )
    })
}

/// The packages of the PHP versions the sites run on and of the extensions they had, by the names
/// this system would give them. `php-pear` waits for the install: its programs have the names of
/// the old panel's.
fn sites_php(host: &dyn Host, plan: &Plan) -> Result<String> {
    let file = Path::new("/etc/os-release");
    let release = fs::read_to_string(host.path(file))
        .map_err(|e| LifecycleError::io(format!("read {}", file.display()), e))?;
    let profile = profiles::profile_for_raw(&release)
        .map_err(|e| LifecycleError::prerequisite("INPLACE_UNKNOWN_SYSTEM", e.message))?;
    let mut names = BTreeSet::new();
    for a in &plan.inventory.accounts {
        for version in a.domains.iter().filter_map(|d| d.php.as_deref()) {
            let packages = if version == PHP_FROM_SOURCE {
                if !plan.detection.panel.installs_ahead() {
                    continue; // it is built from packages that are installed before the stop
                }
                // The installer builds the package itself, which no source has, from the others.
                let mut needs = profile.php_source_build_packages();
                needs.push(profile.php_source_package().to_owned());
                needs
            } else if let Ok(packages) = profile.php_packages(version) {
                packages
            } else {
                // One that is not built here is named by the plan, and its sites get the nearest.
                continue;
            };
            names.extend(packages.into_iter().filter(|n| n != "php-pear"));
            for module in a.php_extensions.get(version).into_iter().flatten() {
                names.extend(profiles::extension_packages(
                    profile.family,
                    version,
                    module,
                ));
            }
        }
    }
    names.retain(|n| valid_package(n).is_ok());
    let names: Vec<_> = names.into_iter().collect();
    Ok(format!("--sites-php={}", names.join(",")))
}

/// The job of `account`: the reader run again into the account's work folder, the account's
/// name and home here, the lowest number free as both its uid and gid, and what of its old uid
/// lies outside the adopted trees.
fn new_job(host: &dyn Host, run: &RunCtx, plan: &Plan, account: &Account) -> Result<AdoptionJob> {
    let panel = plan.detection.panel;
    let folder = AdoptionJob::folder(run, &account.user);
    let read = folder.join("read");
    private_dir(host, &folder)?;
    private_dir(host, &read)?;
    let answer = read.join("plan.json");
    let programs = run.snapshot.join(snapshot::PROGRAMS);
    let programs = exists(host, &programs).then(|| host.path(&programs));
    panels::run_reader(
        host,
        panel,
        &reader_id(panel, account)?,
        // The plan settled a name that no other account has.
        account.shared_login.is_some().then_some(&account.user),
        programs.as_deref(),
        &host.path(&answer),
    )?;
    let user = account
        .xpanel_user
        .clone()
        .unwrap_or_else(|| account.user.clone());
    let home = account
        .home_base
        .as_deref()
        .unwrap_or(Path::new("/home"))
        .join(&user);
    let id = free_id(host, run, plan, account)?;
    // A dry run takes no snapshot, so it has no owner list to name the trees from. What a shared
    // login has outside the sites is no account's.
    let own_login = account.shared_login.is_none() && !run.dry_run;
    let trees = match snapshot::account_users(host, &[&account.user])?.first() {
        Some(own) if own_login => snapshot::owned_by(host, &run.snapshot, own.ids.0)?,
        _ => Vec::new(),
    };
    Ok(AdoptionJob {
        plan: answer,
        run: run.id.clone(),
        panel,
        account: account.user.clone(),
        shared_login: account.shared_login.clone(),
        user,
        uid: id,
        gid: id,
        home,
        snapshot: run.snapshot.join("accounts").join(&account.user),
        work: folder,
        trees,
    })
}

/// The name the reader knows `account` by: Plesk and CyberPanel name an account by its domain,
/// the folder its home is, and aaPanel by the domain itself.
fn reader_id(panel: Panel, account: &Account) -> Result<String> {
    if panel == Panel::Aapanel
        && let Some(main) = account.domains.iter().find(|d| d.kind == "primary")
    {
        return Ok(main.name.clone());
    }
    if !matches!(panel, Panel::Plesk | Panel::Cyberpanel) {
        return Ok(account.user.clone());
    }
    account
        .home
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|d| xpanel_os::validate::is_domain_name(d))
        .map(str::to_owned)
        .ok_or_else(|| {
            LifecycleError::prerequisite(
                "INPLACE_ACCOUNT_UNREADABLE",
                format!("the home of {} names no domain", account.user),
            )
        })
}

/// The lowest number of xPanel's account range that `/etc/passwd` holds as no uid and
/// `/etc/group` as no gid, and that no account before this one in the plan was given (their jobs
/// keep it). xPanel's state gives an account's group the account's own uid, so one number serves
/// both.
fn free_id(host: &dyn Host, run: &RunCtx, plan: &Plan, account: &Account) -> Result<u32> {
    let mut taken = BTreeSet::new();
    for file in &IDENTITY_FILES[..2] {
        let text = fs::read_to_string(host.path(Path::new(file)))
            .map_err(LifecycleError::io_with(format!("read {file}")))?;
        taken.extend(
            text.lines()
                .filter_map(|l| l.split(':').nth(2)?.parse::<u32>().ok()),
        );
    }
    for earlier in (plan.inventory.accounts.iter()).take_while(|a| a.user != account.user) {
        if let Some(job) = read_job(host, run, &earlier.user)? {
            taken.extend([job.uid, job.gid]);
        }
    }
    (MIN_ACCOUNT_UID..=MAX_ACCOUNT_UID)
        .find(|n| !taken.contains(n))
        .ok_or_else(|| {
            LifecycleError::prerequisite(
                "INPLACE_NO_FREE_UID",
                "no number of xPanel's account range is free as both a uid and a gid",
            )
        })
}

/// The job the stage wrote for `account`, when it wrote one.
pub(super) fn read_job(
    host: &dyn Host,
    run: &RunCtx,
    account: &str,
) -> Result<Option<AdoptionJob>> {
    let path = AdoptionJob::path(run, account);
    if !exists(host, &path) {
        return Ok(None);
    }
    let bytes = fs::read(host.path(&path))
        .map_err(LifecycleError::io_with(format!("read {}", path.display())))?;
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(LifecycleError::json_with("read the adoption's job"))
}

/// The job of `account`, a user name of the plan: it names a folder of the work folder.
fn job_of(run: &RunCtx, account: &str) -> Result<PathBuf> {
    if panels::valid_user(account) {
        Ok(AdoptionJob::path(run, account))
    } else {
        Err(LifecycleError::prerequisite(
            "INPLACE_INVALID_ADOPTION",
            format!("{account} is not a user name of the plan"),
        ))
    }
}

/// Runs `xpanel-agent inplace-adopt <command> --job <job> [--change <change>]` and returns its
/// answer; a refusal is the error, in the program's own words.
fn adopt_program(
    host: &dyn Host,
    command: &str,
    job: &Path,
    change: Option<&str>,
) -> Result<Value> {
    let agent = panels::release_program("xpanel-agent");
    let job = host.path(job);
    let (agent, job) = (agent.to_string_lossy(), job.to_string_lossy());
    let mut argv = vec![
        agent.as_ref(),
        "inplace-adopt",
        command,
        "--job",
        job.as_ref(),
    ];
    if let Some(change) = change {
        argv.extend(["--change", change]);
    }
    let o = run(host, &argv)?;
    let answer: Value = serde_json::from_slice(&o.stdout).unwrap_or(Value::Null);
    if o.ok() && answer.is_object() && answer.get("error").is_none() {
        return Ok(answer);
    }
    let why = answer["error"]["message"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| last_line(&o.stderr));
    Err(LifecycleError::attention(
        "INPLACE_ADOPTION_REFUSED",
        format!("the adoption refused {command}: {why}"),
    ))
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
        let given = installer_args;
        let installer_args = &options(detection, given);
        let (mut packages, mut refused) = (Vec::new(), None);
        // Another system is refused by its name.
        if detection.os.supported {
            match self.dry_run(host, installer_args)? {
                Ok(said) => {
                    let list = said.lines().find_map(|l| l.strip_prefix("Package List"));
                    let names = list.and_then(|l| l.split_once(": ")).unwrap_or_default().1;
                    packages.extend(names.split_whitespace().map(str::to_owned));
                }
                Err(why) => refused = Some(why),
            }
        }
        let mut plan = panels::plan(host, detection, installer_args, &packages)?;
        if detection.os.supported {
            panels::take_dependents(host, Packager::of(&detection.os.id)?, &mut plan);
        }
        plan.notices.extend(functions_off(&plan, given));
        // First, for it may ask for a restart.
        if let Some(why) = refused {
            let refusal = Notice {
                code: "installer-refuses".to_owned(),
                message: format!("xPanel cannot be installed here yet: {why}"),
                subject: None,
            };
            plan.refusals.insert(0, refusal);
        }
        Ok(plan)
    }

    fn facts(&self, panel: Panel) -> Result<&'static PanelFacts> {
        Ok(panels::facts(panel))
    }

    /// Runs the installer's own dry run with the options the cutover gives it. xPanel's own apply
    /// checks every web, mail and DNS setting it renders (`nginx -t` and the rest) before it reloads
    /// a server, so a setting that fails stops the install, which rolls the run back.
    fn stage(
        &self,
        host: &dyn Host,
        _run: &RunCtx,
        plan: &Plan,
        installer_args: &[String],
    ) -> Result<()> {
        database_admin(host, plan)?;
        let installer_args = options(&plan.detection, installer_args);
        let said = self.dry_run(host, &installer_args)?.map_err(|why| {
            LifecycleError::prerequisite(
                "INPLACE_INSTALLER_REFUSED",
                format!("the installer's dry run refused the options: {why}"),
            )
        })?;
        check_api_config(host, &said)
    }

    fn probe(&self, host: &dyn Host, plan: &Plan, pass: Pass) -> Result<Vec<Check>> {
        checks::probe(host, plan, pass)
    }

    fn mapping(&self, host: &dyn Host, plan: &Plan) -> Result<Vec<Mapping>> {
        checks::mapping(host, plan)
    }

    fn packages_ahead(
        &self,
        host: &dyn Host,
        plan: &Plan,
        installer_args: &[String],
        gone: &[String],
    ) -> Result<()> {
        let job = if plan.detection.panel.installs_ahead() {
            "--packages-ahead"
        } else {
            "--packages-download"
        };
        let php = sites_php(host, plan)?;
        // Ask apt to remove the same direct targets as the cutover. The snapshot also
        // covers the dependants the solver chose to remove with them.
        let direct: Vec<_> = plan
            .retired
            .packages
            .iter()
            .filter(|name| gone.contains(name))
            .cloned()
            .collect();
        let remove = format!("--packages-remove={}", direct.join(","));
        let packages = format!("--packages-gone={}", gone.join(","));
        let sources: Vec<_> = (plan.retired.package_sources.iter())
            .map(|p| p.to_string_lossy())
            .collect();
        let sources = format!("--sources-gone={}", sources.join(","));
        // Of the servers that stay, the settings in these folders go; their packages lay them back.
        let paths: Vec<_> = (plan.retired.paths.iter())
            .filter(|p| p.starts_with("/etc"))
            .map(|p| p.to_string_lossy())
            .collect();
        let paths = format!("--paths-gone={}", paths.join(","));
        let installer = self.installer();
        let installer_args = options(&plan.detection, installer_args);
        let mut argv = self.installer_argv(&installer, false, &installer_args);
        argv.extend([job, &php, &remove, &packages, &sources, &paths]);
        run_ok(host, &argv).map(|_| ())
    }

    fn install(
        &self,
        host: &dyn Host,
        _run: &RunCtx,
        plan: &Plan,
        installer_args: &[String],
    ) -> Result<Vec<Notice>> {
        if plan.detection.panel == Panel::Cloudpanel && plan.detection.database.is_some() {
            panels::cloudpanel::open_socket(host)?;
        }
        if let Some(sign_in) = database_admin(host, plan)?
            && !exists(host, Path::new(DATABASE_ADMIN))
        {
            let file = host.path(Path::new(DATABASE_ADMIN));
            let folder = file.parent().expect("the sign-in lies in a folder");
            fs::create_dir_all(folder)
                .and_then(|()| fs::set_permissions(folder, fs::Permissions::from_mode(0o755)))
                .map_err(|e| LifecycleError::io(format!("make {}", folder.display()), e))?;
            write_private(&file, &sign_in)?;
        }
        let installer = self.installer();
        let php = sites_php(host, plan)?;
        let installer_args = options(&plan.detection, installer_args);
        let mut argv = self.installer_argv(&installer, false, &installer_args);
        argv.push(&php);
        let done = run_ok(host, &argv)?;
        Ok(String::from_utf8_lossy(&done.stderr)
            .lines()
            .filter_map(|l| l.strip_prefix("WARNING: "))
            .map(|why| Notice {
                code: "installer-warning".to_owned(),
                message: why.to_owned(),
                subject: None,
            })
            .collect())
    }

    fn closing_note(
        &self,
        host: &dyn Host,
        installer_args: &[String],
        certificate: &str,
    ) -> Result<String> {
        let installer = self.installer();
        let option = format!("--closing-note={certificate}");
        // The installer takes this one with a conversion alone.
        let args: Vec<String> = installer_args
            .iter()
            .filter(|o| *o != KEEP_PHP_FUNCTIONS)
            .cloned()
            .collect();
        let mut argv = self.installer_argv(&installer, false, &args);
        argv.push(&option);
        let said = run_ok(host, &argv)?;
        Ok(String::from_utf8_lossy(&said.stdout).into_owned())
    }

    /// Writes the account's job once (a resumed stage finds it and keeps its numbers), then asks
    /// the adoption program for the change list.
    fn adoption(
        &self,
        host: &dyn Host,
        run: &RunCtx,
        plan: &Plan,
        account: &Account,
    ) -> Result<AdoptionList> {
        let job = job_of(run, &account.user)?;
        if read_job(host, run, &account.user)?.is_none() {
            let made = new_job(host, run, plan, account)?;
            let bytes = serde_json::to_vec_pretty(&made)
                .map_err(LifecycleError::json_with("write the adoption's job"))?;
            write_private(&host.path(&job), &bytes)?;
        }
        serde_json::from_value(adopt_program(host, "list", &job, None)?)
            .map_err(LifecycleError::json_with("read the adoption's change list"))
    }

    fn rehearse(&self, host: &dyn Host, run: &RunCtx, plan: &Plan) -> Result<()> {
        let requests = plan
            .inventory
            .accounts
            .iter()
            .map(|a| {
                let (job, home, file) = state_input(host, run, a)?;
                let read = json!({ "plan": file["plan"], "unmapped": file["unmapped"] });
                Ok(json!({
                    "run": run.id, "user": job.user,
                    "body": { "uid": job.uid, "home": home, "read": read },
                }))
            })
            .collect::<Result<Vec<_>>>()?;
        let input = serde_json::to_vec(&requests)
            .map_err(LifecycleError::json_with("write the accounts' plans"))?;
        let api = panels::release_program("xpanel-api");
        let (api, folder) = (api.to_string_lossy(), host.path(&run.work));
        let argv = [
            api.as_ref(),
            "--check-inplace-imports",
            &folder.to_string_lossy(),
        ];
        let o = host
            .run(&argv, Some(&input))
            .map_err(|e| LifecycleError::io(format!("run {api}"), e))?;
        let answer: Value = serde_json::from_slice(&o.stdout).unwrap_or(Value::Null);
        let why = match answer["refused"].as_array() {
            Some(refused) if o.ok() && refused.is_empty() => return Ok(()),
            Some(refused) if o.ok() => refused
                .iter()
                .map(|r| {
                    format!(
                        "{}: {}",
                        r["user"].as_str().unwrap_or_default(),
                        r["message"].as_str().unwrap_or_default()
                    )
                })
                .collect::<Vec<_>>()
                .join("; "),
            _ => last_line(&o.stderr),
        };
        Err(LifecycleError::prerequisite(
            "INPLACE_STATE_REFUSED",
            format!("xPanel would not take the accounts into its state: {why}"),
        ))
    }

    fn adopt(
        &self,
        host: &dyn Host,
        run: &RunCtx,
        _: &Plan,
        account: &Account,
        change: &Adoption,
    ) -> Result<Vec<Notice>> {
        let job = job_of(run, &account.user)?;
        let answer = adopt_program(host, "run", &job, Some(&change.name))?;
        serde_json::from_value(answer["notices"].clone())
            .map_err(LifecycleError::json_with("read the adoption's notices"))
    }

    fn unadopt(&self, host: &dyn Host, run: &RunCtx, account: &str, change: &str) -> Result<()> {
        adopt_program(host, "undo", &job_of(run, account)?, Some(change)).map(|_| ())
    }

    /// Asks xPanel's API, through `xwhmapi`, for a forced reconcile: the agent compiles every
    /// server's configuration and applies it, starting each server it configured.
    fn compile(&self, host: &dyn Host) -> Result<()> {
        let argv = [
            checks::XWHMAPI,
            "POST",
            "/api/server/reconcile",
            "force:=true",
        ];
        xwhmapi(host, &argv, None)?.map(|_| ()).map_err(|why| {
            LifecycleError::attention(
                "INPLACE_COMPILE_REFUSED",
                format!("xPanel did not compile and apply its configuration: {why}"),
            )
        })
    }

    fn settings(
        &self,
        host: &dyn Host,
        plan: &Plan,
        installer_args: &[String],
    ) -> Result<Vec<Notice>> {
        save_settings(host, plan, installer_args)
    }

    /// Sends the reader's plan file of the account's job, its uid and home to xPanel's in-place
    /// route through `xwhmapi`, the plan and the certificates with their keys on standard input,
    /// never in the arguments.
    fn state(&self, host: &dyn Host, run: &RunCtx, account: &Account) -> Result<()> {
        let (job, home, file) = state_input(host, run, account)?;
        let pairs = file["certificatePairs"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let read = serde_json::to_vec(&json!({
            "plan": file["plan"], "unmapped": file["unmapped"], "certificates": pairs,
        }))
        .map_err(LifecycleError::json_with("write the account's plan"))?;
        let route = state_route(run, &job.user);
        let (uid, home) = (format!("uid:={}", job.uid), format!("home={home}"));
        let argv = [checks::XWHMAPI, "PUT", &route, &uid, &home, "read:=@-"];
        xwhmapi(host, &argv, Some(&read))?
            .map(|_| ())
            .map_err(|why| state_refused(format!("put {} into its state", job.user), &why))
    }

    /// The accounts the old panel suspended end first and are applied again at once, so their
    /// sites answer no longer than that.
    fn serve(&self, host: &dyn Host, run: &RunCtx, accounts: &[&Account]) -> Result<Vec<Mapping>> {
        let mut named = Vec::new();
        for account in accounts {
            let job = read_job(host, run, &account.user)?.ok_or_else(|| no_job(&account.user))?;
            named.push((*account, job.user));
        }
        let users = |list: &[(&Account, String)]| -> Vec<String> {
            list.iter().map(|(_, user)| user.clone()).collect()
        };
        apply_accounts(host, run, &users(&named))?;
        snapshot::keep_table_rights(host, &run.snapshot, accounts)?;
        let (suspended, active): (Vec<_>, Vec<_>) = named
            .into_iter()
            .partition(|(account, _)| account.suspended);
        let mut rows = Vec::new();
        for list in [&suspended, &active] {
            for (account, user) in list {
                let route = state_route(run, user);
                let data = xwhmapi(host, &[checks::XWHMAPI, "POST", &route], None)?
                    .map_err(|why| state_refused(format!("end the import of {user}"), &why))?;
                rows.extend(import_rows(&data, &account.user)?);
            }
            if std::ptr::eq(list, &suspended) && !suspended.is_empty() {
                apply_accounts(host, run, &users(&suspended))?;
            }
        }
        Ok(rows)
    }

    /// Asks xPanel to take the account out of its state, when its state holds it.
    fn unstate(&self, host: &dyn Host, run: &RunCtx, account: &str) -> Result<()> {
        let Some(job) = read_job(host, run, account)? else {
            return Ok(());
        };
        let held = Path::new(xpanel_state::paths::STATE_ROOT)
            .join(xpanel_state::paths::account_file(&job.user));
        if !exists(host, &held) {
            return Ok(());
        }
        let route = state_route(run, &job.user);
        xwhmapi(host, &[checks::XWHMAPI, "DELETE", &route], None)?
            .map(|_| ())
            .map_err(|why| state_refused(format!("take {} out of its state", job.user), &why))
    }

    fn withdraw(&self, host: &dyn Host, run: &RunCtx) -> Result<()> {
        apply_accounts(host, run, &[])
    }
}

fn state_refused(what: String, why: &str) -> LifecycleError {
    LifecycleError::attention(
        "INPLACE_STATE_REFUSED",
        format!("xPanel refused to {what}: {why}"),
    )
}

/// Has xPanel apply its state to the host once, for the accounts `users` saved since.
fn apply_accounts(host: &dyn Host, run: &RunCtx, users: &[String]) -> Result<()> {
    let route = format!("/api/server/inplace/runs/{}/accounts", run.id);
    let users = format!("users:={}", json!(users));
    xwhmapi(host, &[checks::XWHMAPI, "POST", &route, &users], None)?
        .map(|_| ())
        .map_err(|why| state_refused("apply the accounts to the host".to_owned(), &why))
}

/// Loads the environment files the installer's dry run printed as xPanel's API will load them, so
/// a setting the API would refuse ends the run while the old panel serves.
fn check_api_config(host: &dyn Host, dry_run: &str) -> Result<()> {
    let settings: Vec<&str> = dry_run
        .lines()
        .skip_while(|l| !l.starts_with("--- Runtime Environment"))
        .take_while(|l| !l.starts_with("--- Kernel"))
        .filter(|l| l.starts_with("XPANEL_"))
        .collect();
    let api = panels::release_program("xpanel-api");
    let api = api.to_string_lossy();
    let mut argv = vec!["env", "-i"];
    argv.extend(settings);
    argv.extend([api.as_ref(), "--check-config"]);
    let o = run(host, &argv)?;
    if o.ok() {
        return Ok(());
    }
    Err(LifecycleError::prerequisite(
        "INPLACE_API_CONFIG_REFUSED",
        format!(
            "xPanel's API would not start with these options: {}",
            last_line(&o.stderr)
        ),
    ))
}

fn no_job(user: &str) -> LifecycleError {
    LifecycleError::prerequisite(
        "INPLACE_NO_JOB",
        format!("the stage wrote no adoption job for {user}"),
    )
}

/// What the import of `account` starts from: its job, its home here and its plan file.
fn state_input(
    host: &dyn Host,
    run: &RunCtx,
    account: &Account,
) -> Result<(AdoptionJob, String, Value)> {
    let job = read_job(host, run, &account.user)?.ok_or_else(|| no_job(&account.user))?;
    let bytes = fs::read(host.path(&job.plan)).map_err(LifecycleError::io_with(format!(
        "read {}",
        job.plan.display()
    )))?;
    let file: Value = serde_json::from_slice(&bytes)
        .map_err(LifecycleError::json_with("read the account's plan file"))?;
    let home = job.home.to_str().map(str::to_owned).ok_or_else(|| {
        LifecycleError::prerequisite(
            "INPLACE_HOME_NOT_UTF8",
            format!("the home of {} is not UTF-8", job.user),
        )
    })?;
    Ok((job, home, file))
}

/// Saves xPanel's server settings through `xwhmapi` from the old panel's values the plan holds,
/// the email on standard input, and marks the setup complete. xPanel's own tuning fills the rest.
pub(crate) fn save_settings(
    host: &dyn Host,
    plan: &Plan,
    installer_args: &[String],
) -> Result<Vec<Notice>> {
    let s = &plan.server;
    let (Some(hostname), Some(nameservers), Some(email)) =
        (&s.hostname, &s.nameservers, &s.admin_email)
    else {
        return Err(LifecycleError::prerequisite(
            "INPLACE_SETTINGS_UNREAD",
            "the plan holds no server settings of the old panel; plan the run again",
        ));
    };
    let mut argv = vec![
        checks::XWHMAPI.to_owned(),
        "PUT".to_owned(),
        "/api/server/settings".to_owned(),
        format!("hostname={hostname}"),
        format!("nameservers:={}", json!(nameservers)),
        "adminEmail=@-".to_owned(),
    ];
    if let Some(mb) = s.upload_mb {
        argv.push(format!("web:={}", json!({ "clientMaxBodyMb": mb })));
    }
    for (flag, key) in [("--engine=", "engine"), ("--apache-mpm=", "apacheMpm")] {
        if let Some(v) = installer_args
            .iter()
            .rev()
            .find_map(|a| a.strip_prefix(flag))
        {
            argv.push(format!("{key}={v}"));
        }
    }
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    xwhmapi(host, &argv, Some(email.as_bytes()))?
        .map(|_| ())
        .map_err(|why| {
            LifecycleError::attention(
                "INPLACE_SETTINGS_REFUSED",
                format!("xPanel refused the old panel's server settings: {why}"),
            )
        })?;
    if installer_args.iter().any(|o| o == KEEP_PHP_FUNCTIONS) {
        keep_php_functions(host)?;
    }
    keep_database_defaults(host, s)
}

/// Turns on for the server every PHP function an administrator may allow. The `disable_functions`
/// of each site at the old panel come with the site.
fn keep_php_functions(host: &dyn Host) -> Result<()> {
    const ROUTE: &str = "/api/server/sec/php-functions";
    let refused = |why: String| {
        LifecycleError::attention(
            "INPLACE_SETTINGS_REFUSED",
            format!("xPanel refused to leave PHP functions on: {why}"),
        )
    };
    let view = xwhmapi(host, &[checks::XWHMAPI, "GET", ROUTE], None)?.map_err(refused)?;
    let revision = format!(
        "expectedRevision={}",
        view["revision"].as_str().unwrap_or_default()
    );
    let argv = [checks::XWHMAPI, "PUT", ROUTE, "disabled:=[]", &revision];
    xwhmapi(host, &argv, None)?.map(|_| ()).map_err(refused)
}

/// Saves the old database server's defaults as xPanel's own setting before its first apply, so no
/// site ever writes in others. One that the MariaDB here does not know is named and left out: the
/// server would not start with it.
fn keep_database_defaults(host: &dyn Host, old: &ServerFacts) -> Result<Vec<Notice>> {
    const ROUTE: &str = "/api/server/tweak-settings";
    let refused = |why: String| {
        LifecycleError::attention(
            "INPLACE_SETTINGS_REFUSED",
            format!("xPanel refused the defaults of the old database server: {why}"),
        )
    };
    let (mut kept, mut unknown) = (Vec::new(), Vec::new());
    for (key, value) in [
        (TWEAK_DEFAULT_COLLATION, old.database_collation.as_deref()),
        (TWEAK_DEFAULT_MODE, old.database_mode.as_deref()),
    ] {
        let Some(value) = value.map(|v| if v.is_empty() { "0" } else { v }) else {
            continue;
        };
        let options = default_options(key, value);
        let options: Vec<String> = options.iter().map(|(o, v)| format!("--{o}={v}")).collect();
        // It reads the options, prints its help and ends. Where the program lies elsewhere, xPanel
        // writes none of its MariaDB settings.
        let mut check = vec![server_program(host), "--no-defaults"];
        check.extend(options.iter().map(String::as_str));
        check.push("--help");
        if host.run(&check, None).map_or(true, |o| o.ok()) {
            kept.push((key, value));
        } else {
            unknown.push(notice(
                "database-default-unknown",
                format!(
                    "the MariaDB of this server does not know the old server's default {value} and keeps its own; a site that names no character set or SQL mode may read or write otherwise than before"
                ),
                Some(value),
            ));
        }
    }
    if kept.is_empty() {
        return Ok(unknown);
    }
    let view = xwhmapi(host, &[checks::XWHMAPI, "GET", ROUTE], None)?.map_err(refused)?;
    let mut values = view["values"].clone();
    for (key, value) in kept {
        values[key] = json!(value);
    }
    let values = format!("values:={values}");
    let revision = format!(
        "expectedRevision={}",
        view["revision"].as_str().unwrap_or_default()
    );
    let argv = [checks::XWHMAPI, "PUT", ROUTE, &values, &revision];
    xwhmapi(host, &argv, None)?.map_err(refused)?;
    Ok(unknown)
}

/// The route that puts the adopted `user` of the run into xPanel's state and takes it out again.
fn state_route(run: &RunCtx, user: &str) -> String {
    format!("/api/server/inplace/runs/{}/accounts/{user}", run.id)
}

/// How long a state call waits for xPanel's API, whose unit `start-units` has only just started.
const API_WAIT: Duration = Duration::from_secs(90);
const API_POLL: Duration = Duration::from_millis(200);
/// `xwhmapi`'s status when the API is unreachable or failed, rather than refused.
const XWHMAPI_FAILED: i32 = 3;

/// Runs `xwhmapi`: the `data` it answered, or xPanel's words when it refused. While the API is
/// unreachable or fails, the call is made again until [`API_WAIT`]: each of the calls gives the same
/// answer when repeated.
fn xwhmapi(
    host: &dyn Host,
    argv: &[&str],
    input: Option<&[u8]>,
) -> Result<std::result::Result<Value, String>> {
    let started = Instant::now();
    loop {
        let o = host
            .run(argv, input)
            .map_err(|e| LifecycleError::io(format!("run {}", argv[0]), e))?;
        let answer: Value = serde_json::from_slice(&o.stdout).unwrap_or(Value::Null);
        if o.ok() && answer.get("data").is_some() {
            return Ok(Ok(answer["data"].clone()));
        }
        if o.status != XWHMAPI_FAILED || started.elapsed() >= API_WAIT {
            return Ok(Err(answer["error"]["message"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| last_line(&o.stderr))));
        }
        std::thread::sleep(API_POLL);
    }
}

/// The mapping rows of the import record xPanel answered, named by the plan's `account`. Only a
/// finished import answers them.
fn import_rows(data: &Value, account: &str) -> Result<Vec<Mapping>> {
    let rec = &data["cpanelImport"];
    if rec["state"] != "imported" {
        return Err(LifecycleError::attention(
            "INPLACE_STATE_UNFINISHED",
            format!("the import of {account} did not finish"),
        ));
    }
    let mut rows: Vec<Mapping> = match &rec["result"]["mapping"] {
        Value::Null => Vec::new(),
        rows => serde_json::from_value(rows.clone())
            .map_err(LifecycleError::json_with("read the import's mapping"))?,
    };
    for r in &mut rows {
        r.account = account.to_owned();
    }
    Ok(rows)
}

/// Client files that may sign root in to a kept database server: root's own, which cPanel,
/// CyberPanel and HestiaCP write, then DirectAdmin's.
const DATABASE_CLIENT_FILES: [&str; 2] = ["/root/.my.cnf", "/usr/local/directadmin/conf/my.cnf"];

/// What the installer needs to take the database server the plan keeps: None when no server is
/// kept or root signs in through the socket, as the installer then writes its own sign-in.
/// Otherwise the sign-in of the first client file that signs root in over the socket, which the
/// install writes as xPanel's before the installer runs. Nothing on the database server changes.
fn database_admin(host: &dyn Host, plan: &Plan) -> Result<Option<Vec<u8>>> {
    let socket = match Packager::of(&plan.detection.os.id)? {
        Packager::Apt => "/run/mysqld/mysqld.sock",
        Packager::Dnf => "/var/lib/mysql/mysql.sock",
    };
    // The data of a server the panel built keep its root user: the same sign-in at the new socket.
    if plan.detection.built_database.is_some() {
        let old = fs::read_to_string(host.path(Path::new(PANEL_SIGN_IN)))
            .map_err(LifecycleError::io_with(format!("read {PANEL_SIGN_IN}")))?;
        let mut text: String = (old.lines())
            .filter(|l| !l.starts_with("socket=") && !l.starts_with("loose-"))
            .map(|l| format!("{l}\n"))
            .collect();
        text.push_str(&format!("protocol=SOCKET\nsocket={socket}\n"));
        return Ok(Some(text.into_bytes()));
    }
    if plan.detection.database.is_none() {
        return Ok(None);
    }
    let client = if exists(host, Path::new("/usr/bin/mariadb")) {
        "mariadb"
    } else {
        "mysql"
    };
    let socket_arg = format!("--socket={socket}");
    let answers = |defaults: &str| {
        let argv = [
            client,
            defaults,
            "--protocol=SOCKET",
            &socket_arg,
            "--batch",
            "--skip-column-names",
            "--execute=SELECT @@socket",
        ];
        // Older settings name the folder by its other path, `/var/run`.
        run(host, &argv).is_ok_and(|o| {
            let told = String::from_utf8_lossy(&o.stdout);
            let told = told.trim();
            o.ok() && (told == socket || told.strip_prefix("/var") == Some(socket))
        })
    };
    if answers("--no-defaults") {
        return Ok(None);
    }
    // The install makes the one it lacks ([`panels::cloudpanel::open_socket`]).
    if plan.detection.panel == Panel::Cloudpanel && panels::cloudpanel::lacks_socket(host)? {
        return Ok(None);
    }
    for file in DATABASE_CLIENT_FILES {
        let Ok(text) = fs::read_to_string(host.path(Path::new(file))) else {
            continue;
        };
        if !answers(&format!("--defaults-extra-file={file}")) {
            continue;
        }
        let mut sign_in = String::from("[client]\n");
        let mut section = String::new();
        for line in text.lines().map(str::trim) {
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                section = name.trim().to_ascii_lowercase();
            } else if section == "client"
                && line
                    .split('=')
                    .next()
                    .map(|k| k.trim().to_ascii_lowercase())
                    .is_some_and(|k| matches!(k.as_str(), "user" | "password" | "pass"))
            {
                sign_in.push_str(line);
                sign_in.push('\n');
            }
        }
        sign_in.push_str(&format!("protocol=SOCKET\nsocket={socket}\n"));
        return Ok(Some(sign_in.into_bytes()));
    }
    Err(LifecycleError::prerequisite(
        "INPLACE_DATABASE_ADMIN",
        "xPanel cannot sign in to the database server it keeps: root does not sign in through its socket, and no client file of root or the panel signs it in",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inplace::model::{DatabaseServer, MappingState, Output, Retired};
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
            "notices": [], "refusals": [], "neededBytes": 0, "server": {}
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
    fn the_php_of_the_sites_comes_ahead_and_the_install_fetches_nothing_again() {
        let mut fx = Fixture::new();
        fx.answer(&["bash"], "");
        fx.file(
            "/etc/os-release",
            "ID=ubuntu\nVERSION_ID=\"24.04\"\nVERSION_CODENAME=noble\n",
        );
        let mut plan = plan("ubuntu", &[]);
        plan.detection.panel = Panel::Aapanel;
        let mut bob = crate::inplace::panels::fixture::account("bob");
        let on = |name: &str, php: Option<&str>| {
            serde_json::from_value(serde_json::json!({
                "name": name, "kind": "addon", "parent": null, "docRoot": null,
                "wildcard": false, "php": php, "dkimSelector": null
            }))
            .expect("domain")
        };
        bob.domains = vec![
            on("a.example", Some("5.6")),
            on("b.example", Some("4.4")),
            on("old.example", Some("5.4")),
            on("c.example", None),
        ];
        bob.php_extensions = [(
            "5.6".to_owned(),
            vec!["mcrypt".to_owned(), "pdo_mysql".to_owned()],
        )]
        .into();
        plan.inventory.accounts = vec![bob];
        let live = Live::new("/opt/xpanel/releases/1.0.0".into());
        let args = vec!["--with-mail".to_owned()];
        let gone = ["old-web".to_owned(), "old-mail".to_owned()];
        plan.retired.packages = vec!["old-web".into(), "not-installed".into()];
        plan.retired.package_sources = vec!["/etc/apt/sources.list.d/old.list".into()];
        plan.retired.paths = vec!["/etc/dovecot".into(), "/usr/local/old".into()];
        live.packages_ahead(&fx, &plan, &args, &gone).unwrap();
        live.install(&fx, &ctx(), &plan, &args).unwrap();
        let given = [args.clone(), vec![KEEP_PHP_FUNCTIONS.to_owned()]].concat();
        live.closing_note(&fx, &given, "later").unwrap();
        let calls = fx.calls();
        let after = [
            "--packages-remove=old-web",
            "--packages-gone=old-web,old-mail",
            "--sources-gone=/etc/apt/sources.list.d/old.list",
            "--paths-gone=/etc/dovecot",
        ];
        let at = calls[0].len() - after.len() - 1;
        assert_eq!(calls[0][at - 1], "--packages-ahead");
        assert_eq!(calls[0][at + 1..], after);
        let list = calls[0][at].strip_prefix("--sites-php=").unwrap();
        let names: Vec<&str> = list.split(',').collect();
        assert!(
            names.contains(&"php5.6-fpm") && names.contains(&"php5.6-mcrypt"),
            "{list}"
        );
        // PHP 5.4 is built from what its own packages need.
        assert!(
            names.contains(&"php5.4-fpm") && names.contains(&"build-essential"),
            "{list}"
        );
        assert!(!names.iter().any(|n| n.starts_with("php4.4")), "{list}");
        assert!(calls[0].contains(&"--with-mail".to_owned()));
        assert_eq!(
            calls[1][3..],
            ["--in-place-run", "--with-mail", calls[0][at].as_str()]
        );
        assert_eq!(
            calls[2][3..],
            ["--in-place-run", "--with-mail", "--closing-note=later"]
        );
        // Nothing is installed beside servers that hold the places of xPanel's, not even to build PHP 5.4;
        // the install lays down what came.
        plan.detection.panel = Panel::Hestia;
        live.packages_ahead(&fx, &plan, &args, &gone).unwrap();
        live.install(&fx, &ctx(), &plan, &args).unwrap();
        let calls = fx.calls();
        assert_eq!(calls[3][5], "--packages-download");
        assert!(calls[3][6].contains("php5.6-fpm") && !calls[3][6].contains("5.4"));
        assert_eq!(calls[3][7..], after);
        assert_eq!(calls[4][5], calls[3][6]);
    }

    #[test]
    fn stage_runs_the_installers_dry_run_with_the_options() {
        let mut fx = Fixture::new();
        fx.answer(
            &["bash"],
            "Package List ...\n--- Runtime Environment (/etc/xpanel/runtime.env) ---\n\
             XPANEL_ENV=production\nMALLOC_ARENA_MAX=2\n--- API Environment ---\n\
             XPANEL_PANEL_PUBLIC_ORIGIN=https://panel.example.test:2083\n\
             --- Kernel Symlink ---\nXPANEL_NOT_ONE=1\n",
        )
        .answer(&["env"], "");
        let live = Live::new("/opt/xpanel/releases/1.0.0".into());
        let args = vec!["--with-mail".to_owned()];
        live.stage(&fx, &ctx(), &plan("ubuntu", &["exim4"]), &args)
            .expect("stage");
        assert_eq!(
            fx.calls(),
            [
                vec![
                    "bash",
                    "/opt/xpanel/releases/1.0.0/scripts/install.sh",
                    "--dry-run",
                    "--new-install",
                    "--in-place-run",
                    "--with-mail"
                ],
                vec![
                    "env",
                    "-i",
                    "XPANEL_ENV=production",
                    "XPANEL_PANEL_PUBLIC_ORIGIN=https://panel.example.test:2083",
                    fx.calls()[1][4].as_str(),
                    "--check-config"
                ],
            ]
        );
        assert!(fx.calls()[1][4].ends_with("/xpanel-api"));

        // A setting the API refuses ends the stage in the API's words.
        let mut fx = Fixture::new();
        fx.answer(&["bash"], "");
        fx.answer_with(&["env"], |_, _| {
            reply(
                1,
                "",
                "XPANEL_PANEL_PUBLIC_ORIGIN must be an exact HTTPS origin\n",
            )
        });
        let err = live
            .stage(&fx, &ctx(), &plan("ubuntu", &[]), &args)
            .expect_err("refused");
        assert_eq!(err.code(), "INPLACE_API_CONFIG_REFUSED");
        assert!(err.to_string().contains("must be an exact HTTPS origin"));
    }

    /// The installer would start a MariaDB that does not come where the server keeps its MySQL.
    #[test]
    fn a_server_that_keeps_its_mysql_is_not_told_to_start_mariadb() {
        for (engine, handed) in [("mysql", false), ("mariadb", true)] {
            let mut fx = Fixture::new();
            fx.file("/etc/os-release", "ID=ubuntu\nVERSION_ID=\"24.04\"\n");
            fx.answer(&["bash"], "");
            let mut p = plan("ubuntu", &[]);
            p.detection.database = Some(DatabaseServer {
                engine: engine.to_owned(),
                version: "5.7.44".to_owned(),
                package: format!("{engine}-server"),
                source: None,
            });
            let args = ["--with-mail", "--with-mariadb", KEEP_PHP_FUNCTIONS].map(str::to_owned);
            let live = Live::new("/r".into());
            live.packages_ahead(&fx, &p, &args, &[]).expect("fetched");
            live.plan(&fx, &p.detection, &args).expect("plan");
            let calls = fx.calls();
            let runs: Vec<_> = calls.iter().filter(|c| c[0] == "bash").collect();
            assert_eq!(runs.len(), 2);
            for run in runs {
                assert!(run.iter().any(|a| a == "--with-mail"));
                assert_eq!(run.iter().any(|a| a == "--with-mariadb"), handed, "{run:?}");
                assert!(!run.iter().any(|a| a == KEEP_PHP_FUNCTIONS), "{run:?}");
            }
        }
    }

    #[test]
    fn the_php_functions_of_the_old_panel_stay_on_when_the_run_is_told_so() {
        let mut p = plan("ubuntu", &[]);
        p.server = serde_json::from_value(serde_json::json!({
            "hostname": "h.example.test", "nameservers": [], "adminEmail": "root@example.test"
        }))
        .expect("server");
        let given = [KEEP_PHP_FUNCTIONS.to_owned()];
        assert!(
            functions_off(&p, &[]).is_none(),
            "a server without a PHP site"
        );
        let mut bob = crate::inplace::panels::fixture::account("bob");
        bob.domains = vec![
            serde_json::from_value(serde_json::json!({
                "name": "a.example", "kind": "addon", "parent": null, "docRoot": null,
                "wildcard": false, "php": "8.3", "dkimSelector": null
            }))
            .expect("domain"),
        ];
        p.inventory.accounts = vec![bob];
        assert!(functions_off(&p, &given).is_none());
        let said = functions_off(&p, &[]).expect("a warning").message;
        assert!(
            said.contains("putenv") && said.contains(KEEP_PHP_FUNCTIONS),
            "{said}"
        );

        for (args, asked) in [(&given[..], 1), (&[], 0)] {
            let mut fx = Fixture::new();
            fx.answer_with(&["xwhmapi"], |_, _| {
                reply(0, r#"{"status":200,"data":{"revision":"r7"}}"#, "")
            });
            save_settings(&fx, &p, args).expect("settings");
            let put = [
                "PUT",
                "/api/server/sec/php-functions",
                "disabled:=[]",
                "expectedRevision=r7",
            ];
            let calls = fx.calls();
            assert_eq!(calls.iter().filter(|c| c[1..] == put).count(), asked);
        }
    }

    #[test]
    fn what_stops_the_installer_on_this_server_is_in_the_plan() {
        let mut fx = Fixture::new();
        fx.answer_with(&["bash"], |_, _| {
            reply(
                1,
                "",
                "ERROR: xPanel needs cgroup v2. Run this command: grubby\n",
            )
        });
        let mut detection = plan("almalinux", &[]).detection;
        detection.panel = Panel::Generic;
        let live = Live::new("/r".into());
        let refusals = |fx: &Fixture, detection: &Detection| {
            let plan = live.plan(fx, detection, &[]).expect("plan");
            let found = plan.refusals.into_iter();
            let found = found.filter(|n| n.code == "installer-refuses");
            found.map(|n| n.message).collect::<Vec<_>>()
        };
        assert_eq!(
            refusals(&fx, &detection),
            [
                "xPanel cannot be installed here yet: xPanel needs cgroup v2. Run this command: grubby"
            ]
        );
        // A system xPanel does not install on is refused by its name alone.
        detection.os.supported = false;
        assert!(refusals(&fx, &detection).is_empty());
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

    /// The value after `flag` in a call.
    fn after<'a>(call: &'a [String], flag: &str) -> &'a str {
        let at = call.iter().position(|a| a == flag).expect("the flag");
        &call[at + 1]
    }

    #[test]
    fn an_account_gets_the_lowest_number_free_in_passwd_group_and_the_earlier_jobs() {
        let mut fx = Fixture::new();
        fx.file(
            "/etc/passwd",
            "root:x:0:0::/root:/bin/bash\nbob:x:1001:1001::/home/bob:/bin/bash\n\
             x:x:20000:20000::/home/x:/bin/sh\ny:x:20002:1::/home/y:/bin/sh\n",
        )
        .file("/etc/group", "root:x:0:\nbob:x:1001:\nz:x:20001:\n")
        .file(
            "/s/owners.tsv",
            "T\t1001\t1001\t/home/bob\nU\t1001\t1001\t/var/spool/cron/crontabs/bob\n\
             U\t1001\t1001\t/tmp/bob\nU\t1001\t1001\t/tmp/bob/sess\nU\t1000\t1000\t/var/mail/al\n",
        );
        fx.file("/s/programs.json", "[]");
        let root = fx.root_path();
        fx.answer_with(&["xpanel-agent", "inplace-read"], |call, _| {
            std::fs::write(after(call, "--out"), "{}").expect("write the plan");
            reply(0, "", "")
        });
        fx.answer_with(&["xpanel-agent", "inplace-adopt"], |call, _| {
            let answer = match call[2].as_str() {
                "list" => serde_json::json!({ "changes": [], "notices": [] }),
                "run" => serde_json::json!({ "change": after(call, "--change"), "notices": [
                    { "code": "mail-moved", "message": "1 mailbox moved" }
                ] }),
                _ => serde_json::json!({ "error": {
                    "code": "conflict", "message": "uid 20004 is held by another user"
                } }),
            };
            reply(i32::from(call[2] == "undo"), &answer.to_string(), "")
        });
        let mut run = ctx();
        run.dry_run = false;
        let mut p = plan("ubuntu", &[]);
        let mut bob = crate::inplace::panels::fixture::account("bob");
        bob.xpanel_user = Some("bob2".into());
        bob.home_base = Some("/srv".into());
        p.inventory.accounts = vec![crate::inplace::panels::fixture::account("al"), bob.clone()];
        // An earlier account of the run was given 20003 already.
        let earlier = AdoptionJob {
            plan: "/w/accounts/al/read/plan.json".into(),
            run: "r".into(),
            panel: Panel::Cpanel,
            account: "al".into(),
            shared_login: None,
            user: "al".into(),
            uid: 20003,
            gid: 20003,
            home: "/home/al".into(),
            snapshot: "/s/accounts/al".into(),
            work: "/w/accounts/al".into(),
            trees: Vec::new(),
        };
        fx.file(
            "/w/accounts/al/job.json",
            &serde_json::to_string(&earlier).expect("a job"),
        );
        let live = Live::new("/r".into());
        let listed = live.adoption(&fx, &run, &p, &bob).expect("listed");
        assert_eq!(listed, AdoptionList::default());
        let job: AdoptionJob = serde_json::from_slice(
            &std::fs::read(root.join("w/accounts/bob/job.json")).expect("the job"),
        )
        .expect("a job");
        assert_eq!((job.uid, job.gid), (20004, 20004));
        assert_eq!(
            (job.user.as_str(), job.home.as_path()),
            ("bob2", Path::new("/srv/bob2"))
        );
        assert_eq!(
            job.trees,
            [
                PathBuf::from("/tmp/bob"),
                PathBuf::from("/var/spool/cron/crontabs/bob")
            ]
        );
        let reader = &fx.calls()[0];
        assert_eq!(after(reader, "--account"), "bob");
        assert_eq!(
            after(reader, "--programs"),
            root.join("s/programs.json").to_string_lossy()
        );
        assert_eq!(
            after(reader, "--out"),
            root.join("w/accounts/bob/read/plan.json").to_string_lossy()
        );

        // Listed again (a resumed stage), the job stays as it was: no second read, same number.
        fx.file(
            "/etc/passwd",
            "root:x:0:0::/root:/bin/bash\nbob2:x:20004:20004::/srv/bob2:/bin/sh\n",
        );
        live.adoption(&fx, &run, &p, &bob).expect("listed again");
        let reads = fx.calls().iter().filter(|c| c[1] == "inplace-read").count();
        assert_eq!(reads, 1);
        let again: AdoptionJob = serde_json::from_slice(
            &std::fs::read(root.join("w/accounts/bob/job.json")).expect("the job"),
        )
        .expect("a job");
        assert_eq!(again, job);

        let change = Adoption {
            name: "maildir info@a.test".into(),
            undo: crate::inplace::model::Undo::None,
        };
        let notices = live.adopt(&fx, &run, &p, &bob, &change).expect("made");
        assert_eq!(notices[0].code, "mail-moved");
        let made = fx.calls().last().cloned().expect("a call");
        assert_eq!(after(&made, "--change"), "maildir info@a.test");
        assert_eq!(
            after(&made, "--job"),
            root.join("w/accounts/bob/job.json").to_string_lossy()
        );
        // The program's refusal is the error, in its words; a name that is no user is refused
        // before any program runs.
        let err = live
            .unadopt(&fx, &run, "bob", "identity")
            .expect_err("refused");
        assert_eq!(err.code(), "INPLACE_ADOPTION_REFUSED");
        assert!(
            err.to_string()
                .contains("uid 20004 is held by another user")
        );
        let calls = fx.calls().len();
        assert!(live.unadopt(&fx, &run, "../al", "identity").is_err());
        assert_eq!(fx.calls().len(), calls);
    }

    /// bob's job as the stage wrote it: xPanel names him bob2, below `/srv`.
    fn state_job(fx: &Fixture) -> AdoptionJob {
        let job = AdoptionJob {
            plan: "/w/accounts/bob/read/plan.json".into(),
            run: "r".into(),
            panel: Panel::Cpanel,
            account: "bob".into(),
            shared_login: None,
            user: "bob2".into(),
            uid: 20004,
            gid: 20004,
            home: "/srv/bob2".into(),
            snapshot: "/s/accounts/bob".into(),
            work: "/w/accounts/bob".into(),
            trees: Vec::new(),
        };
        fx.file(
            "/w/accounts/bob/job.json",
            &serde_json::to_string(&job).expect("a job"),
        );
        fx.file(
            "/w/accounts/bob/read/plan.json",
            &serde_json::json!({
                "bytes": 0,
                "plan": { "account": { "username": "bob2", "authString": "$6$secret$hash" } },
                "unmapped": [{ "item": "x" }],
                "adopt": { "home": "/home/bob" },
                "certificatePairs": [{
                    "domain": "bob.example", "fullchainPem": "CERT", "privateKeyPem": "KEY-secret",
                }],
            })
            .to_string(),
        );
        job
    }

    #[test]
    fn the_account_goes_into_state_with_its_job_and_the_plan_only_on_standard_input() {
        let mut fx = Fixture::new();
        state_job(&fx);
        let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = sent.clone();
        // The API that start-units has just started is not listening yet at the first call.
        let up = std::cell::Cell::new(false);
        fx.answer_with(&["xwhmapi", "PUT"], move |_, input| {
            if !up.replace(true) {
                return reply(
                    3,
                    "",
                    "xwhmapi: the xPanel API service is unreachable: refused",
                );
            }
            *seen.borrow_mut() = input.unwrap_or_default().to_vec();
            let answer = serde_json::json!({ "status": "ok", "data": { "cpanelImport": {
                "state": "importing",
            } } });
            reply(0, &answer.to_string(), "")
        });
        let mut run = ctx();
        run.dry_run = false;
        let bob = crate::inplace::panels::fixture::account("bob");
        Live::new("/r".into())
            .state(&fx, &run, &bob)
            .expect("in state");
        assert_eq!(fx.calls().len(), 2);
        let call = fx.calls().last().cloned().expect("a call");
        assert_eq!(
            call,
            [
                "xwhmapi",
                "PUT",
                "/api/server/inplace/runs/r/accounts/bob2",
                "uid:=20004",
                "home=/srv/bob2",
                "read:=@-",
            ]
        );
        // The plan, with its hashes, goes on standard input; the adoption's part stays here.
        let input: Value = serde_json::from_slice(&sent.borrow()).expect("JSON on stdin");
        assert_eq!(input["plan"]["account"]["username"], "bob2");
        assert_eq!(input["unmapped"][0]["item"], "x");
        assert_eq!(input["certificates"][0]["domain"], "bob.example");
        assert!(input.get("adopt").is_none());
        assert!(!call.iter().any(|a| a.contains("secret")));
    }

    #[test]
    fn saved_accounts_are_applied_once_and_a_suspended_one_is_closed_before_the_others_end() {
        let mut fx = Fixture::new();
        let mut job = state_job(&fx);
        job.account = "al".into();
        job.user = "al".into();
        fx.file(
            "/w/accounts/al/job.json",
            &serde_json::to_string(&job).expect("a job"),
        );
        fx.answer_with(&["xwhmapi", "POST"], |call, _| {
            let user = call[2].rsplit('/').next().expect("a path");
            let row = json!({
                "account": user, "kind": "database", "subject": "bob_wp", "source": "bob_wp",
                "xpanel": "bob2_wp", "state": "converted", "note": "database-renamed: x",
            });
            let rec = json!({ "state": "imported", "result": { "mapping": [row] } });
            let answer = json!({ "status": "ok", "data": { "cpanelImport": rec } });
            reply(0, &answer.to_string(), "")
        });
        let mut run = ctx();
        run.dry_run = false;
        let users = run.snapshot.join(snapshot::DATABASE_USERS);
        fx.file(&users.to_string_lossy(), r#"{"names":[],"users":[]}"#);
        let bob = crate::inplace::panels::fixture::account("bob");
        let mut al = crate::inplace::panels::fixture::account("al");
        let live = Live::new("/r".into());
        let calls = |fx: &Fixture| -> Vec<String> {
            let asked = fx.calls().into_iter();
            asked.map(|c| c[2..].join(" ")).collect()
        };
        let all = "/api/server/inplace/runs/r/accounts";
        let rows = live.serve(&fx, &run, &[&bob, &al]).expect("served");
        assert_eq!(
            calls(&fx),
            [
                format!(r#"{all} users:=["bob2","al"]"#),
                format!("{all}/bob2"),
                format!("{all}/al"),
            ]
        );
        // Each row carries the name the plan gives the account.
        let of: Vec<&str> = rows.iter().map(|r| r.account.as_str()).collect();
        assert_eq!(of, ["bob", "al"]);
        assert_eq!(rows[0].state, MappingState::Converted);

        al.suspended = true;
        let before = fx.calls().len();
        live.serve(&fx, &run, &[&bob, &al]).expect("served");
        assert_eq!(
            calls(&fx)[before..],
            [
                format!(r#"{all} users:=["bob2","al"]"#),
                format!("{all}/al"),
                format!(r#"{all} users:=["al"]"#),
                format!("{all}/bob2"),
            ]
        );
        live.withdraw(&fx, &run).expect("applied");
        assert_eq!(
            calls(&fx).last().expect("a call"),
            &format!("{all} users:=[]")
        );
    }

    #[test]
    fn a_default_the_new_mariadb_does_not_know_is_named_and_not_saved() {
        let mut fx = Fixture::new();
        fx.answer_with(&["mariadbd", "--no-defaults"], |call, _| {
            let known = !call.iter().any(|a| a.contains("0900"));
            reply(i32::from(!known), "", "Unknown collation")
        })
        .answer_with(&["xwhmapi"], |_, _| {
            reply(0, r#"{"data":{"revision":"r1","values":{}}}"#, "")
        });
        let old = |collation: &str, mode: &str| ServerFacts {
            database_collation: Some(collation.to_owned()),
            database_mode: Some(mode.to_owned()),
            ..ServerFacts::default()
        };
        let said = keep_database_defaults(&fx, &old("utf8mb4_0900_ai_ci", "ANSI")).expect("saved");
        let codes: Vec<_> = said.iter().map(|n| n.code.as_str()).collect();
        assert_eq!(codes, ["database-default-unknown"]);
        assert_eq!(said[0].subject.as_deref(), Some("utf8mb4_0900_ai_ci"));
        let put = fx.calls().into_iter().find(|c| c.contains(&"PUT".into()));
        assert_eq!(
            put.expect("saved")[3],
            r#"values:={"sql.defaultMode":"ANSI"}"#
        );

        let said = keep_database_defaults(&fx, &old("latin1_swedish_ci", "")).expect("saved");
        assert!(said.is_empty(), "{said:?}");
        let none = keep_database_defaults(&Fixture::new(), &ServerFacts::default());
        assert!(none.expect("nothing to save").is_empty());
    }

    #[test]
    fn a_plan_the_import_would_refuse_stops_the_run_while_the_old_panel_serves() {
        let mut fx = Fixture::new();
        let job = state_job(&fx);
        let mut p = plan("ubuntu", &[]);
        p.inventory.accounts = vec![crate::inplace::panels::fixture::account("bob")];
        let live = Live::new("/r".into());
        let sent = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = sent.clone();
        fx.answer_with(
            &["xpanel-api", "--check-inplace-imports"],
            move |_, input| {
                // The second plan is refused.
                let first = seen.borrow().is_empty();
                *seen.borrow_mut() = input.unwrap_or_default().to_vec();
                let refused = if first {
                    json!([])
                } else {
                    json!([{ "user": "bob2", "message": "the domain is taken" }])
                };
                reply(0, &json!({ "refused": refused }).to_string(), "")
            },
        );
        live.rehearse(&fx, &ctx(), &p).expect("no refusal");
        let asked: Value = serde_json::from_slice(&sent.borrow()).expect("JSON");
        assert_eq!(asked[0]["user"], json!(job.user));
        assert_eq!(asked[0]["body"]["uid"], json!(job.uid));
        assert_eq!(asked[0]["body"]["read"].get("certificates"), None);

        let err = live.rehearse(&fx, &ctx(), &p).expect_err("refused");
        assert_eq!(err.code(), "INPLACE_STATE_REFUSED");
        assert!(err.to_string().contains("bob2: the domain is taken"));
    }

    #[test]
    fn a_refused_or_unfinished_state_step_fails_in_xpanels_words() {
        let mut fx = Fixture::new();
        state_job(&fx);
        fx.answer_with(&["xwhmapi", "PUT"], |call, _| {
            if call[2].ends_with("/bob2") {
                let refused = serde_json::json!({ "error": {
                    "code": "CONFLICT", "message": "uid 20004 belongs to the system user carol"
                } });
                reply(2, &refused.to_string(), "")
            } else {
                reply(0, "", "")
            }
        });
        let mut run = ctx();
        run.dry_run = false;
        let live = Live::new("/r".into());
        let bob = crate::inplace::panels::fixture::account("bob");
        let err = live.state(&fx, &run, &bob).expect_err("refused");
        assert_eq!(err.code(), "INPLACE_STATE_REFUSED");
        assert!(err.to_string().contains("belongs to the system user carol"));
        // An account without a job never reaches xPanel.
        let calls = fx.calls().len();
        let al = crate::inplace::panels::fixture::account("al");
        assert_eq!(
            live.state(&fx, &run, &al).expect_err("no job").code(),
            "INPLACE_NO_JOB"
        );
        assert_eq!(fx.calls().len(), calls);
        let unfinished = serde_json::json!({ "cpanelImport": { "state": "importing" } });
        assert_eq!(
            import_rows(&unfinished, "bob")
                .expect_err("unfinished")
                .code(),
            "INPLACE_STATE_UNFINISHED"
        );
    }

    #[test]
    fn the_rollback_takes_the_account_out_of_state_only_when_its_state_holds_it() {
        let mut fx = Fixture::new();
        fx.answer(
            &["xwhmapi", "DELETE"],
            r#"{"status":"ok","data":{"forgotten":true}}"#,
        );
        let mut run = ctx();
        run.dry_run = false;
        let live = Live::new("/r".into());
        // No job: the stage never reached the account.
        live.unstate(&fx, &run, "bob").expect("nothing to do");
        state_job(&fx);
        // A job, but xPanel's state holds no such account: nothing to ask.
        live.unstate(&fx, &run, "bob").expect("nothing to do");
        assert!(fx.calls().is_empty());
        fx.file("/var/lib/xpanel/state/accounts/bob2/account.json", "{}");
        live.unstate(&fx, &run, "bob").expect("out of state");
        assert_eq!(
            fx.calls(),
            [[
                "xwhmapi",
                "DELETE",
                "/api/server/inplace/runs/r/accounts/bob2"
            ]]
        );
    }

    #[test]
    fn no_number_is_left_when_the_range_is_taken() {
        let fx = Fixture::new();
        let passwd: String = (MIN_ACCOUNT_UID..=MAX_ACCOUNT_UID)
            .map(|n| format!("u{n}:x:{n}:{n}::/home/u{n}:/bin/sh\n"))
            .collect();
        fx.file("/etc/passwd", &passwd).file("/etc/group", "");
        let bob = crate::inplace::panels::fixture::account("bob");
        let err = free_id(&fx, &ctx(), &plan("ubuntu", &[]), &bob).expect_err("none free");
        assert_eq!(err.code(), "INPLACE_NO_FREE_UID");
    }

    fn kept_database(os: &str) -> Plan {
        let mut p = plan(os, &[]);
        p.detection.database = Some(crate::inplace::model::DatabaseServer {
            engine: "mariadb".into(),
            version: "12.3.4".into(),
            package: "mariadb-server".into(),
            source: Some("/etc/apt/sources.list.d/mariadb.list".into()),
        });
        p
    }

    /// Answers `mariadb ... SELECT @@socket` with the socket for the sign-ins in `signs_in`.
    fn database(fx: &mut Fixture, socket: &'static str, signs_in: &'static [&'static str]) {
        fx.file("/usr/bin/mariadb", "");
        fx.answer_with(&["mariadb"], move |args, _| {
            if signs_in.contains(&args[1].as_str()) {
                reply(0, &format!("{socket}\n"), "")
            } else {
                reply(
                    1,
                    "",
                    "ERROR 1045 (28000): Access denied for user 'root'@'localhost'",
                )
            }
        });
    }

    #[test]
    fn a_kept_database_server_root_signs_in_to_by_its_own_file_gets_that_sign_in_before_the_installer()
     {
        let mut fx = Fixture::new();
        database(
            &mut fx,
            "/run/mysqld/mysqld.sock",
            &["--defaults-extra-file=/root/.my.cnf"],
        );
        fx.file(
            "/root/.my.cnf",
            "[mysql]\nprompt=x\n[client]\nuser=root\npassword='s3cr=t'\nhost=localhost\n",
        );
        fx.answer(&["bash"], "");
        fx.file("/etc/os-release", "ID=ubuntu\nVERSION_ID=\"24.04\"\n");
        let live = Live::new("/r".into());
        let p = kept_database("ubuntu");
        live.install(&fx, &ctx(), &p, &[]).expect("install");
        let file = fx.path(Path::new(DATABASE_ADMIN));
        assert_eq!(
            fs::read_to_string(&file).expect("sign-in"),
            "[client]\nuser=root\npassword='s3cr=t'\nprotocol=SOCKET\nsocket=/run/mysqld/mysqld.sock\n"
        );
        assert_eq!(
            fs::metadata(&file).expect("mode").permissions().mode() & 0o777,
            0o600
        );
        let calls = fx.calls();
        assert_eq!(
            calls.last().expect("installer")[0],
            "bash",
            "the installer runs after"
        );
        assert!(
            calls.iter().all(|c| !c.iter().any(|a| a.contains("s3cr"))),
            "no password in a command"
        );
        // A second install finds the file and leaves it.
        fs::write(&file, "kept").expect("mark");
        live.install(&fx, &ctx(), &p, &[]).expect("again");
        assert_eq!(fs::read_to_string(&file).expect("kept"), "kept");
    }

    #[test]
    fn the_sign_in_of_a_server_the_panel_built_goes_on_at_the_new_socket() {
        let fx = Fixture::new();
        fx.file(
            PANEL_SIGN_IN,
            "[client]\nuser=root\npassword=\"a\"\nloose-ssl-verify-server-cert=0\nsocket=/tmp/db.sock\n",
        );
        let mut p = plan("rocky", &[]);
        p.detection.built_database = Some(crate::inplace::tests::built_database());
        let sign_in = database_admin(&fx, &p).expect("read").expect("a sign-in");
        assert_eq!(
            String::from_utf8(sign_in).unwrap(),
            "[client]\nuser=root\npassword=\"a\"\nprotocol=SOCKET\nsocket=/var/lib/mysql/mysql.sock\n"
        );
    }

    #[test]
    fn root_on_the_socket_or_no_kept_server_writes_no_sign_in_and_none_refuses_the_stage() {
        let mut fx = Fixture::new();
        database(&mut fx, "/var/lib/mysql/mysql.sock", &["--no-defaults"]);
        assert_eq!(
            database_admin(&fx, &kept_database("rocky")).expect("socket"),
            None
        );
        assert_eq!(
            database_admin(&fx, &plan("rocky", &[])).expect("no server"),
            None
        );
        let mut fx = Fixture::new();
        database(&mut fx, "/var/run/mysqld/mysqld.sock", &["--no-defaults"]);
        assert_eq!(
            database_admin(&fx, &kept_database("ubuntu")).expect("the other path of /run"),
            None
        );

        let mut fx = Fixture::new();
        database(&mut fx, "/run/mysqld/mysqld.sock", &[]);
        fx.file("/root/.my.cnf", "[client]\nuser=root\npassword=wrong\n");
        fx.answer(&["apt-get", "-s"], "");
        let err = Live::new("/r".into())
            .stage(&fx, &ctx(), &kept_database("ubuntu"), &[])
            .expect_err("no sign-in");
        assert_eq!(err.code(), "INPLACE_DATABASE_ADMIN");
        assert!(
            !fx.calls().iter().any(|c| c[0] == "bash"),
            "the installer's dry run does not run"
        );
        assert!(!fx.path(Path::new(DATABASE_ADMIN)).exists());
    }
}
