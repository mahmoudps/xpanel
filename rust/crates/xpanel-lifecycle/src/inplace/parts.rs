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

    /// Installs xPanel with the operator's installer options and the roles the plan names.
    fn install(
        &self,
        host: &dyn Host,
        run: &RunCtx,
        plan: &Plan,
        installer_args: &[String],
    ) -> Result<()>;

    /// The changes adopting `account` makes, in order, changing nothing. Called once per account;
    /// the journal keeps the list.
    fn adoption(
        &self,
        host: &dyn Host,
        run: &RunCtx,
        plan: &Plan,
        account: &Account,
    ) -> Result<Vec<Adoption>>;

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
}

/// The parts this release is built with.
pub fn live_parts() -> Result<Box<dyn Parts>> {
    Ok(Box::new(super::live::Live::of_running_program()?))
}
