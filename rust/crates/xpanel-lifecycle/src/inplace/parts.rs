//! What the engine asks of the other parts of an in-place migration: the detector, planner and
//! facts of each panel, the checks, the mapping report and the adoption import. The engine reaches
//! them only through [`Parts`]; its tests give a stand-in.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::model::{
    Account, Check, Detection, Host, Mapping, Notice, Panel, PanelFacts, Pass, Plan, Undo,
};
use crate::error::Result;

/// The run a part works for. Folders are server paths (resolve them with [`Host::path`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunCtx {
    pub id: String,
    /// The run's snapshot: settings archive, unit states, package files, owner lists.
    pub snapshot: PathBuf,
    /// Where the cutover moves the old panel's folders.
    pub quarantine: PathBuf,
    /// The run's own folder (0700) for files a part stages, such as rendered settings checked
    /// before they are used. A dry run gets a folder of its own, removed when it ends.
    pub work: PathBuf,
    /// A dry run: the parts read and check, and change nothing outside `work`.
    pub dry_run: bool,
}

/// What the adoption program (`xpanel-agent inplace-adopt`) is given for one account: the plan
/// `inplace-read` wrote and the account as xPanel allocated it. Every path is a server path. The
/// stage writes it once, where [`AdoptionJob::path`] names it, so a resumed run and a rollback find
/// it again from the run and the account alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AdoptionJob {
    /// The plan file of `xpanel-agent inplace-read`; its sidecar files lie in the same folder.
    pub plan: PathBuf,
    /// The run's id: names the quarantine folder.
    pub run: String,
    pub panel: Panel,
    /// The account's Linux user as the old panel made it (the engine's `Account::user`).
    pub account: String,
    /// The login the old panel runs the sites of several accounts as (the engine's
    /// `Account::shared_login`): it stays, and `user` is made beside it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shared_login: Option<String>,
    /// The account's user, uid, gid and home here.
    pub user: String,
    pub uid: u32,
    pub gid: u32,
    pub home: PathBuf,
    /// This account's folder in the run's snapshot: the old bytes of rewritten files and the
    /// owner lists of the changes the adoption program puts back itself.
    pub snapshot: PathBuf,
    /// This account's folder in the run's work folder: the change list.
    pub work: PathBuf,
    /// Trees outside the home whose files of the old uid change owner, as the snapshot's owner
    /// list records them (cron spools, `/var/mail`, or whole local filesystems), each walked
    /// without crossing into another filesystem.
    #[serde(default)]
    pub trees: Vec<PathBuf>,
}

impl AdoptionJob {
    /// The account's folder in the run's work folder: the reader's answer (`read/`), the job and
    /// the change list. Removed with the work folder by the run's cleanup.
    pub fn folder(run: &RunCtx, account: &str) -> PathBuf {
        run.work.join("accounts").join(account)
    }

    /// The job of the account named `account` on the old panel.
    pub fn path(run: &RunCtx, account: &str) -> PathBuf {
        Self::folder(run, account).join("job.json")
    }
}

/// The changes adopting an account makes, in order, and what deciding them found.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdoptionList {
    pub changes: Vec<Adoption>,
    pub notices: Vec<Notice>,
}

/// One change the adoption of an account makes, with what undoes it, decided before any change is
/// made. `undo` is `Rename` (the engine renames back), `Owners` (the engine gives the tree back to
/// the owners the snapshot recorded: name a plan's adopted path, and change a tree's owner before
/// moving it), `Adoption` (the adoption undoes it, [`Parts::unadopt`]) or `None`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Adoption {
    /// Unique within the account, stable across calls: the journal's step is named after it.
    pub name: String,
    pub undo: Undo,
}

/// The other parts of the engine.
///
/// Every method that changes the server is idempotent: a resumed run calls it again for a step
/// the journal holds as started. Package and unit names in a plan are exact (patterns resolved),
/// and paths are absolute server paths.
pub trait Parts {
    /// Reads what the server is, changing nothing.
    fn detect(&self, host: &dyn Host) -> Result<Detection>;

    /// The whole plan, changing nothing; a refusal in it ends the run before the snapshot.
    /// `installer_args` are the options the installer will get (`--engine=` decides what stays).
    fn plan(
        &self,
        host: &dyn Host,
        detection: &Detection,
        installer_args: &[String],
    ) -> Result<Plan>;

    fn facts(&self, panel: Panel) -> Result<&'static PanelFacts>;

    /// While the old panel serves: reads every account as an import would, simulates the package
    /// transaction and runs the installer's own dry run. A refusal is an error.
    fn stage(
        &self,
        host: &dyn Host,
        run: &RunCtx,
        plan: &Plan,
        installer_args: &[String],
    ) -> Result<Vec<Notice>>;

    /// Probes every site, mailbox, database, zone and portal. A probe fills `before` in the
    /// `Before` pass and `after` in the others; the engine compares the passes.
    fn probe(&self, host: &dyn Host, plan: &Plan, pass: Pass) -> Result<Vec<Check>>;

    /// The mapping report, read from xPanel's saved state and the servers after the cutover.
    fn mapping(&self, host: &dyn Host, plan: &Plan) -> Result<Vec<Mapping>>;

    /// Fetches the packages [`Parts::install`] needs once the packages of the names `gone` have left
    /// the server, and installs those the old panel, which still serves, does not notice.
    fn packages_ahead(
        &self,
        host: &dyn Host,
        plan: &Plan,
        installer_args: &[String],
        gone: &[String],
    ) -> Result<()>;

    /// Installs xPanel with the operator's installer options and the roles the plan names. Returns
    /// what the installer went on without.
    fn install(
        &self,
        host: &dyn Host,
        run: &RunCtx,
        plan: &Plan,
        installer_args: &[String],
    ) -> Result<Vec<Notice>>;

    /// The installer's last words, for the state the panel's certificate has now: `issued`,
    /// `refused` or `later`.
    fn closing_note(
        &self,
        host: &dyn Host,
        installer_args: &[String],
        certificate: &str,
    ) -> Result<String>;

    /// The changes adopting `account` makes, in order, changing nothing outside the run's work
    /// folder. Called once per account; the journal keeps the list.
    fn adoption(
        &self,
        host: &dyn Host,
        run: &RunCtx,
        plan: &Plan,
        account: &Account,
    ) -> Result<AdoptionList>;

    /// Puts every account of the plan, its adoption decided, into a throw-away xPanel state
    /// through the import [`Parts::state`] makes. A refusal is an error, while the old panel
    /// still serves.
    fn rehearse(&self, host: &dyn Host, run: &RunCtx, plan: &Plan) -> Result<()>;

    /// Makes one of the changes [`Parts::adoption`] listed.
    fn adopt(
        &self,
        host: &dyn Host,
        run: &RunCtx,
        plan: &Plan,
        account: &Account,
        change: &Adoption,
    ) -> Result<Vec<Notice>>;

    /// Puts back a change whose undo is `Undo::Adoption`, as far as it was made.
    fn unadopt(&self, host: &dyn Host, run: &RunCtx, account: &str, change: &str) -> Result<()>;

    /// Compiles xPanel's configuration from its state and applies it, once xPanel's units run
    /// (section 10, O14): the web servers get their base files, and the agent starts each server
    /// it configured. A refusal is an error.
    fn compile(&self, host: &dyn Host) -> Result<()>;

    /// Saves xPanel's server settings from what the plan read of the old panel, with the engine
    /// the installer options name, once xPanel's API runs and before the first compile: the web
    /// servers' base files come from them. A refusal is an error.
    fn settings(
        &self,
        host: &dyn Host,
        plan: &Plan,
        installer_args: &[String],
    ) -> Result<Vec<Notice>>;

    /// Saves the adopted `account` in xPanel's state through the import, with the uid and home
    /// its adoption gave it and without restoring anything. The host serves it with the next
    /// [`Parts::serve`]. Once the account is in state, it changes nothing.
    fn state(&self, host: &dyn Host, run: &RunCtx, account: &Account) -> Result<()>;

    /// Applies the accounts [`Parts::state`] saved to the host in one go and ends their imports.
    /// Returns the imports' mapping rows, named by the plan's accounts. A refusal names the
    /// account. Made again, it goes on with what is left.
    fn serve(&self, host: &dyn Host, run: &RunCtx, accounts: &[&Account]) -> Result<Vec<Mapping>>;

    /// Takes the account [`Parts::state`] put into xPanel's state out of it again (`Undo::State`),
    /// leaving its files, mail and databases where they are. The host stops serving it with the
    /// next [`Parts::withdraw`].
    fn unstate(&self, host: &dyn Host, run: &RunCtx, account: &str) -> Result<()>;

    /// Applies xPanel's state to the host without the accounts [`Parts::unstate`] took out of it.
    fn withdraw(&self, host: &dyn Host, run: &RunCtx) -> Result<()>;
}

/// The parts this release is built with.
pub fn live_parts() -> Result<Box<dyn Parts>> {
    Ok(Box::new(super::live::Live::of_running_program()?))
}
