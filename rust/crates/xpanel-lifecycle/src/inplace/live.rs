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
use xpanel_state::validate::{MAX_ACCOUNT_UID, MIN_ACCOUNT_UID};

use super::built::SERVER_PROGRAM;
use super::model::{
    Account, Check, Detection, Host, Mapping, Notice, Panel, PanelFacts, Pass, Plan, ServerFacts,
};
use super::panels::{self, notice, stack};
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
}

/// The packages of the PHP versions the sites run on and of the extensions they had, by the names
/// this system would give them. `php-pear` waits for the install: its programs have the names of
/// the old panel's.
fn php_ahead(host: &dyn Host, plan: &Plan) -> Result<Vec<String>> {
    let file = Path::new("/etc/os-release");
    let release = fs::read_to_string(host.path(file))
        .map_err(|e| LifecycleError::io(format!("read {}", file.display()), e))?;
    let profile = profiles::profile_for_raw(&release)
        .map_err(|e| LifecycleError::prerequisite("INPLACE_UNKNOWN_SYSTEM", e.message))?;
    let mut names = BTreeSet::new();
    for a in &plan.inventory.accounts {
        for version in a.domains.iter().filter_map(|d| d.php.as_deref()) {
            // One that is not built here is named by the plan, and its sites get the nearest.
            let Ok(packages) = profile.php_packages(version) else {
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
    Ok(names.into_iter().collect())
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
    panels::run_reader(
        host,
        panel,
        &reader_id(panel, account)?,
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
    // A dry run takes no snapshot, so it has no owner list to name the trees from.
    let trees = match snapshot::account_users(host, &[&account.user])?.first() {
        Some(own) if !run.dry_run => snapshot::owned_by(host, &run.snapshot, own.ids.0)?,
        _ => Vec::new(),
    };
    Ok(AdoptionJob {
        plan: answer,
        run: run.id.clone(),
        panel,
        account: account.user.clone(),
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
fn read_job(host: &dyn Host, run: &RunCtx, account: &str) -> Result<Option<AdoptionJob>> {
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
        let kept: Vec<&String> = taken.iter().filter(|p| stack::kept(p)).collect();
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
        database_admin(host, plan)?;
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
        check_api_config(host, &String::from_utf8_lossy(&out.stdout))?;
        Ok(notices)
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
    ) -> Result<()> {
        let list = format!("--packages-ahead={}", php_ahead(host, plan)?.join(","));
        let installer = self.installer();
        let mut argv = self.installer_argv(&installer, false, installer_args);
        argv.push(&list);
        run_ok(host, &argv).map(|_| ())
    }

    fn install(
        &self,
        host: &dyn Host,
        _run: &RunCtx,
        plan: &Plan,
        installer_args: &[String],
    ) -> Result<Vec<Notice>> {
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
        let mut argv = self.installer_argv(&installer, false, installer_args);
        // `packages_ahead` read the package sources and fetched the packages.
        if plan.detection.panel == Panel::Aapanel {
            argv.push("--packages-fetched");
        }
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
    fn state(
        &self,
        host: &dyn Host,
        run: &RunCtx,
        _plan: &Plan,
        account: &Account,
    ) -> Result<Vec<Mapping>> {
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
        let data = xwhmapi(host, &argv, Some(&read))?.map_err(|why| {
            LifecycleError::attention(
                "INPLACE_STATE_REFUSED",
                format!("xPanel refused to put {} into its state: {why}", job.user),
            )
        })?;
        import_rows(&data, &account.user)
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
            .map_err(|why| {
                LifecycleError::attention(
                    "INPLACE_STATE_REFUSED",
                    format!(
                        "xPanel refused to take {} out of its state: {why}",
                        job.user
                    ),
                )
            })
    }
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

/// What the import of `account` starts from: its job, its home here and its plan file.
fn state_input(
    host: &dyn Host,
    run: &RunCtx,
    account: &Account,
) -> Result<(AdoptionJob, String, Value)> {
    let job = read_job(host, run, &account.user)?.ok_or_else(|| {
        LifecycleError::prerequisite(
            "INPLACE_NO_JOB",
            format!("the stage wrote no adoption job for {}", account.user),
        )
    })?;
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
    keep_database_defaults(host, s)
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
        let mut check = vec![SERVER_PROGRAM, "--no-defaults"];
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
/// unreachable or fails, the call is made again until [`API_WAIT`]: both state calls give the same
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
            .filter(|l| !l.starts_with("socket="))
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
    use crate::inplace::model::{MappingState, Output, Retired};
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
        live.packages_ahead(&fx, &plan, &args).unwrap();
        live.install(&fx, &ctx(), &plan, &args).unwrap();
        let calls = fx.calls();
        let list = calls[0]
            .last()
            .unwrap()
            .strip_prefix("--packages-ahead=")
            .unwrap();
        let names: Vec<&str> = list.split(',').collect();
        assert!(
            names.contains(&"php5.6-fpm") && names.contains(&"php5.6-mcrypt"),
            "{list}"
        );
        assert!(names.iter().all(|n| n.starts_with("php5.6-")), "{list}");
        assert!(calls[0].contains(&"--with-mail".to_owned()));
        assert_eq!(calls[1].last().unwrap(), "--packages-fetched");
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
        .answer(
            &["bash"],
            "Package List ...\n--- Runtime Environment (/etc/xpanel/runtime.env) ---\n\
             XPANEL_ENV=production\nMALLOC_ARENA_MAX=2\n--- API Environment ---\n\
             XPANEL_PANEL_PUBLIC_ORIGIN=https://panel.example.test:2083\n\
             --- Kernel Symlink ---\nXPANEL_NOT_ONE=1\n",
        )
        .answer(&["env"], "");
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
                    "--in-place-run",
                    "--with-mail"
                ],
                vec![
                    "env",
                    "-i",
                    "XPANEL_ENV=production",
                    "XPANEL_PANEL_PUBLIC_ORIGIN=https://panel.example.test:2083",
                    fx.calls()[2][4].as_str(),
                    "--check-config"
                ],
            ]
        );
        assert!(fx.calls()[2][4].ends_with("/xpanel-api"));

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
                "state": "imported",
                "result": { "mapping": [{
                    "account": "bob2", "kind": "database", "subject": "bob_wp",
                    "source": "bob_wp", "xpanel": "bob2_wp", "state": "converted",
                    "note": "database-renamed: the old name could not be kept here",
                }] },
            } } });
            reply(0, &answer.to_string(), "")
        });
        let mut run = ctx();
        run.dry_run = false;
        let p = plan("ubuntu", &[]);
        let bob = crate::inplace::panels::fixture::account("bob");
        let rows = Live::new("/r".into())
            .state(&fx, &run, &p, &bob)
            .expect("in state");
        assert_eq!(rows.len(), 1);
        assert_eq!(
            (rows[0].account.as_str(), rows[0].kind.as_str()),
            ("bob", "database")
        );
        assert_eq!(rows[0].state, MappingState::Converted);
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
        let p = plan("ubuntu", &[]);
        let live = Live::new("/r".into());
        let bob = crate::inplace::panels::fixture::account("bob");
        let err = live.state(&fx, &run, &p, &bob).expect_err("refused");
        assert_eq!(err.code(), "INPLACE_STATE_REFUSED");
        assert!(err.to_string().contains("belongs to the system user carol"));
        // An account without a job never reaches xPanel.
        let calls = fx.calls().len();
        let al = crate::inplace::panels::fixture::account("al");
        assert_eq!(
            live.state(&fx, &run, &p, &al).expect_err("no job").code(),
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
