//! Another user name for an account. The plan names what the change takes with it and what it
//! leaves; the change itself is one list of steps, each of which brings one part of the server
//! from the old name to the new one and does nothing where that is done. So the way back is the
//! same steps with the names turned round, for a step that failed, for a server that stopped in
//! the middle and for an administrator who wants the old name again.
//!
//! The state's part is `xpanel_state::account_rename`. The journal says which step may have
//! begun; it is saved before the step runs.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::MutexGuard;
use xpanel_core::{AuditOutcome, ErrorCode, Result, XpanelError};
use xpanel_db::NewAuditEntry;
use xpanel_os::account_logs;
use xpanel_state::account_rename::{NameChange, Pairs};
use xpanel_state::types::DatabaseEngine;

use crate::account_cleanup::{account_leavings, timer_stamps, unit_prefixes};
use crate::autossl::open_store;
use crate::cpanel_import::{Rehomed, rewrite_file};
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::job_progress;
use crate::ports::{BoxFuture, LiveEventScope};
use crate::routes::AgentAppState;
use crate::state_store::{atomic_write_json, read_json_if_exists};

pub(crate) const JOURNAL_PATH: &str = "/var/lib/xpanel/account-renames.json";
pub(crate) const JOB_KIND: &str = "account.rename";
/// The steps the job shows. `return` runs only when a step fails.
pub(crate) const JOB_STEPS: &[&str] = &[
    "nameSearch",
    "nameClose",
    "nameIdentity",
    "nameHome",
    "nameFolders",
    "nameDatabases",
    "nameFiles",
    "nameState",
    "nameSignIn",
    "nameOpen",
    "nameVerify",
    "nameReturn",
];

/// How many settings files one change rewrites: each is read and written as the account.
const MAX_FILES: usize = 2000;
/// How long other work on the account's backups and databases may take before the change gives up.
const WAIT_FOR_ACCOUNT: Duration = Duration::from_secs(60);
/// How long a site may take to answer as it did before.
const WAIT_FOR_SITES: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Step {
    /// Stops the account: its sites, tasks, sessions and processes.
    Close,
    /// The system user, its group and its subordinate ids.
    Identity,
    Home,
    /// Backups, system mail, held log archives and the times of the tasks.
    Folders,
    Databases,
    /// The settings files and links of the sites that name the old home or a database.
    Files,
    /// The saved state, with the logs and what was counted of them.
    State,
    SignIn,
    /// Starts the account under its name, with every generated file and unit.
    Open,
}

impl Step {
    const ALL: [Step; 9] = [
        Step::Close,
        Step::Identity,
        Step::Home,
        Step::Folders,
        Step::Databases,
        Step::Files,
        Step::State,
        Step::SignIn,
        Step::Open,
    ];

    fn label(self) -> &'static str {
        JOB_STEPS[self as usize + 1]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Phase {
    Running,
    Returning,
    Done,
    Returned,
    /// The way back did not end either; the account stays stopped until it does.
    Attention,
}

impl Phase {
    fn is_open(self) -> bool {
        matches!(self, Phase::Running | Phase::Returning | Phase::Attention)
    }
}

/// What served before the change, to compare with after it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Before {
    /// Each site's answer to a request for its first page.
    sites: BTreeMap<String, u16>,
    /// The account's units, by what follows its name in theirs, and whether each had failed.
    units: BTreeMap<String, bool>,
}

/// One change in the journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rename {
    id: String,
    actor: String,
    change: NameChange,
    keep_databases: bool,
    /// The database names of the account that do not change.
    kept: BTreeSet<String>,
    /// The settings files that change, relative to the home.
    files: Vec<String>,
    before: Before,
    phase: Phase,
    /// While the change runs, the step that may have begun; on the way back, the last one that is
    /// not yet returned.
    step: Step,
    started_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ended_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct Journal {
    #[serde(default)]
    renames: Vec<Rename>,
}

impl Journal {
    fn load(path: &Path) -> Result<Journal> {
        Ok(read_json_if_exists(path)?.unwrap_or_default())
    }

    /// The changes that ended on this server.
    pub(crate) fn host() -> Journal {
        Self::load(Path::new(JOURNAL_PATH)).unwrap_or_default()
    }

    /// Which of `accounts`, by id, user name and the time each was made, was called `name` at
    /// `stamp`, the time in an archive's name. A name goes to another account once the first one
    /// changed its own.
    pub(crate) fn owner_at<'a>(
        &self,
        name: &str,
        stamp: &str,
        accounts: &[(&'a str, &str, &str)],
    ) -> Option<&'a str> {
        let compact = |iso: &str| -> String {
            let digits = iso.chars().filter(|c| c.is_ascii_alphanumeric());
            digits.take("20260101T000000".len()).collect()
        };
        let was_here = |id: &str| {
            let found = accounts.iter().find(|(a, ..)| *a == id);
            found.filter(|(.., made)| *compact(made) <= *stamp)
        };
        let left = |r: &&Rename| {
            r.phase == Phase::Done
                && r.change.from.username == name
                && *compact(&r.started_at) >= *stamp.trim_end_matches('Z')
                && was_here(&r.change.account_id).is_some()
        };
        let then = self.renames.iter().filter(left);
        let then = then.min_by(|a, b| a.started_at.cmp(&b.started_at));
        let now = || accounts.iter().find(|(_, username, _)| *username == name);
        then.map(|r| r.change.account_id.as_str())
            .or_else(|| now().map(|(id, ..)| *id))
            .and_then(was_here)
            .map(|(id, ..)| *id)
    }

    fn put(&mut self, rename: &Rename) {
        match self.renames.iter_mut().find(|r| r.id == rename.id) {
            Some(held) => held.clone_from(rename),
            None => self.renames.push(rename.clone()),
        }
    }

    fn last(&self, account_id: &str) -> Option<&Rename> {
        let of_account = |r: &&Rename| r.change.account_id == account_id;
        self.renames.iter().rev().find(of_account)
    }
}

/// One writer of the journal at a time.
static JOURNAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn save(path: &Path, rename: &Rename, known: &dyn Fn(&str) -> bool) -> Result<()> {
    let _one = JOURNAL.lock().expect("rename journal");
    let mut journal = Journal::load(path)?;
    journal
        .renames
        .retain(|r| r.phase.is_open() || known(&r.change.account_id));
    journal.put(rename);
    atomic_write_json(path, &journal, 0o600)
}

/// Both names of each account whose change has not ended: neither is without an owner.
pub(crate) fn changing_names() -> BTreeSet<String> {
    Journal::load(Path::new(JOURNAL_PATH))
        .unwrap_or_default()
        .renames
        .into_iter()
        .filter(|r| r.phase.is_open())
        .flat_map(|r| [r.change.from.username, r.change.to.username])
        .collect()
}

/// What an account and its databases were called before, for backups that were made then.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct FormerNames {
    pub usernames: BTreeSet<String>,
    /// The present name of each database, by its engine and an earlier name.
    pub databases: BTreeMap<(String, String), String>,
}

pub(crate) fn former_names(account_id: &str) -> FormerNames {
    let journal = Journal::load(Path::new(JOURNAL_PATH)).unwrap_or_default();
    former_names_in(&journal, account_id)
}

fn former_names_in(journal: &Journal, account_id: &str) -> FormerNames {
    let mut out = FormerNames::default();
    let done = |r: &&Rename| r.phase == Phase::Done && r.change.account_id == account_id;
    for r in journal.renames.iter().filter(done) {
        out.usernames.remove(&r.change.to.username);
        out.usernames.insert(r.change.from.username.clone());
        for d in r.change.databases.iter().filter(|d| !d.user) {
            let engine = engine_name(d.engine);
            for ((e, _), now) in &mut out.databases {
                if e == engine && *now == d.from {
                    now.clone_from(&d.to);
                }
            }
            let key = |name: &str| (engine.to_owned(), name.to_owned());
            out.databases.remove(&key(&d.to));
            out.databases.insert(key(&d.from), d.to.clone());
        }
    }
    out
}

fn engine_name(engine: DatabaseEngine) -> &'static str {
    match engine {
        DatabaseEngine::Mariadb => "mariadb",
        DatabaseEngine::Postgresql => "postgresql",
    }
}

// --- The engine ---------------------------------------------------------------------------------

/// What carries out the steps. The server does; a test counts them and fails where it wants.
trait Host: Sync {
    /// Brings `step` from the old name to the new one; done already, it changes nothing.
    fn run<'a>(
        &'a self,
        step: Step,
        change: &'a NameChange,
        rename: &'a Rename,
    ) -> BoxFuture<'a, Result<()>>;
    /// Proves the server serves the account under its new name as it did before.
    fn verify<'a>(&'a self, rename: &'a Rename) -> BoxFuture<'a, Result<()>>;
    fn save(&self, rename: &Rename) -> Result<()>;
}

/// Goes on with the change from the step it is at, and back when one fails.
async fn forward(host: &dyn Host, rename: &mut Rename) {
    let first = rename.step;
    let mut failure = None;
    for step in Step::ALL.into_iter().filter(|s| *s >= first) {
        rename.step = step;
        let done = async {
            host.save(rename)?;
            job_progress::phase(step.label());
            host.run(step, &rename.change, rename).await
        };
        if let Err(e) = done.await {
            failure = Some(e);
            break;
        }
    }
    if failure.is_none() {
        job_progress::phase("nameVerify");
        failure = host.verify(rename).await.err();
    }
    match failure {
        None => end(host, rename, Phase::Done),
        Some(e) => {
            tracing::warn!(account = %rename.change.from.username, step = rename.step.label(), error = %e.message, "a change of user name failed and is taken back");
            rename.error = Some(e.message);
            back(host, rename).await;
        }
    }
}

/// Returns every step that may have begun, the last one first, and starts the account under its
/// old name.
async fn back(host: &dyn Host, rename: &mut Rename) {
    job_progress::phase("nameReturn");
    rename.phase = Phase::Returning;
    let turned = rename.change.back();
    // A step that cannot be recorded is still returned: the record names one that is done already
    // at worst, which does nothing the second time.
    let note = |rename: &Rename| {
        if let Err(e) = host.save(rename) {
            tracing::error!(error = %e.message, "the journal of user name changes could not be saved");
        }
    };
    note(rename);
    let returned: Result<()> = async {
        if rename.step == Step::Open {
            host.run(Step::Close, &turned, rename).await?;
        }
        for step in Step::ALL.into_iter().rev() {
            if step > rename.step || matches!(step, Step::Open | Step::Close) {
                continue;
            }
            host.run(step, &turned, rename).await?;
            rename.step = Step::ALL[step as usize - 1];
            note(rename);
        }
        rename.step = Step::Close;
        host.run(Step::Open, &turned, rename).await
    }
    .await;
    match returned {
        Ok(()) => end(host, rename, Phase::Returned),
        Err(e) => {
            tracing::error!(account = %rename.change.from.username, step = rename.step.label(), error = %e.message, "a change of user name could not be taken back");
            let back = format!("taking it back failed: {}", e.message);
            rename.error = Some(match rename.error.take() {
                Some(first) => format!("{first}; {back}"),
                None => back,
            });
            end(host, rename, Phase::Attention);
        }
    }
}

fn end(host: &dyn Host, rename: &mut Rename, phase: Phase) {
    rename.phase = phase;
    rename.ended_at = Some(xpanel_state::now_iso_utc());
    if let Err(e) = host.save(rename) {
        tracing::error!(error = %e.message, "the journal of user name changes could not be saved");
    }
}

/// Ends a change that a stop of the agent cut: forward when only the start was left, otherwise
/// back.
async fn settle(host: &dyn Host, rename: &mut Rename) {
    if rename.phase == Phase::Running && rename.step == Step::Open {
        return forward(host, rename).await;
    }
    rename
        .error
        .get_or_insert_with(|| "the server stopped during the change".to_owned());
    back(host, rename).await;
}

// --- The server ---------------------------------------------------------------------------------

struct Server<'a> {
    state: &'a AgentAppState,
    held: &'a MutexGuard<'a, ()>,
}

fn failed(what: &str, why: &str) -> XpanelError {
    let why = why.trim();
    xpanel_err(ErrorCode::PreconditionFailed, format!("{what}: {why}"))
}

fn exists(path: &str) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

fn argv<const N: usize>(words: [&str; N]) -> Vec<String> {
    words.map(str::to_owned).to_vec()
}

/// Moves `from` to `to`, entry by entry into a folder that is there already.
fn carry(from: &Path, to: &Path) -> Result<()> {
    if std::fs::symlink_metadata(from).is_err() {
        return Ok(());
    }
    crate::removed_backups::merge(from, to)
        .map_err(|e| failed(&from.display().to_string(), &e.to_string()))
}

/// Moves the logs of the account `from` below `root` to `to`, and leaves an empty folder for
/// nginx: its settings name the old one until the new name is applied, and it refuses to start
/// without it, which would stop every site of the server.
fn carry_logs(root: &Path, from: &str, to: &str) -> Result<()> {
    use std::os::unix::fs::{MetadataExt, chown};
    carry(&root.join(from), &root.join(to))?;
    let part = |user: &str| account_logs::part_dir_in(root, user, account_logs::Part::Nginx);
    let same = |like: &Path, dir: &Path| {
        std::fs::create_dir_all(dir)?;
        let like = std::fs::metadata(like)?;
        chown(dir, Some(like.uid()), Some(like.gid()))?;
        std::fs::set_permissions(dir, like.permissions())
    };
    if part(to).is_dir() {
        same(&root.join(to), &root.join(from))
            .and_then(|()| same(&part(to), &part(from)))
            .map_err(|e| failed("the logs", &e.to_string()))?;
    }
    Ok(())
}

/// Ends the folder [`carry_logs`] left at `from`, with what nginx wrote there meanwhile.
fn end_left_logs(root: &Path, from: &str, to: &str) -> Result<()> {
    let left = root.join(from);
    carry(&left, &root.join(to))?;
    match std::fs::remove_dir_all(&left) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(failed("the logs", &e.to_string()))
        }
        _ => Ok(()),
    }
}

/// `line` of `/etc/subuid` or `/etc/subgid` for the user's new name.
fn renamed_ids(text: &str, from: &str, to: &str) -> Option<String> {
    let old = format!("{from}:");
    let line = |line: &str| match line.strip_prefix(&old) {
        Some(ids) => format!("{to}:{ids}"),
        None => line.to_owned(),
    };
    text.lines()
        .any(|l| l.starts_with(&old))
        .then(|| text.lines().map(|l| line(l) + "\n").collect())
}

/// The new name of a file or folder of the account's backups.
pub(crate) fn renamed_archive(name: &str, from: &str, to: &str) -> Option<String> {
    let rest = name.strip_prefix(&format!("xpanel-backup-{from}-"))?;
    Some(format!("xpanel-backup-{to}-{rest}"))
}

/// Gives the archives in the account's backup folder, and the dumps of its website backups and
/// recovery copies, their new names. An archive's records lie beside it under its name.
fn rename_backups(folder: &Path, change: &NameChange) -> std::io::Result<()> {
    let (from, to) = (&change.from.username, &change.to.username);
    if !folder.is_dir() {
        return Ok(());
    }
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(new) = name.to_str().and_then(|n| renamed_archive(n, from, to)) {
            std::fs::rename(entry.path(), folder.join(new))?;
        }
    }
    let mut dirs = vec![folder.join("website"), folder.join("recovery")];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                dirs.push(entry.path());
            } else if entry.file_name() == "manifest.json" {
                rename_dumps(&dir, change)?;
            }
        }
    }
    Ok(())
}

/// The dumps first and the list of them last, so a cut in between is finished by the next call.
fn rename_dumps(dir: &Path, change: &NameChange) -> std::io::Result<()> {
    let path = dir.join("manifest.json");
    let mut manifest: Value = serde_json::from_slice(&std::fs::read(&path)?)?;
    let mut changed = false;
    for dump in manifest["databases"].as_array_mut().into_iter().flatten() {
        let new = change.databases.iter().find(|d| {
            !d.user && dump["engine"] == engine_name(d.engine) && dump["name"] == d.from.as_str()
        });
        let Some(new) = new else { continue };
        let old = crate::recovery::dump_file(dir, &new.from);
        if old.exists() {
            std::fs::rename(old, crate::recovery::dump_file(dir, &new.to))?;
        }
        dump["name"] = json!(new.to);
        changed = true;
    }
    if changed {
        atomic_write_json(&path, &manifest, 0o600).map_err(|e| std::io::Error::other(e.message))?;
    }
    Ok(())
}

/// Searches the home for settings files that name `-e` patterns: each is printed with a letter
/// before it, `w` for one the account can replace and `r` for one it cannot.
const FIND_FILES: &str = r#"home=$1; shift
cd -- "$home" || exit 1
find . -xdev \( -path ./mail -o -path ./logs -o -path ./tmp -o -path ./.trash -o -name node_modules -o -name cache -o -path '*/.git/objects' -o -path '*/storage/framework/views' -o -path './.local/share/containers' \) -prune -o -type f -size -2048k \( -name '*.php' -o -name '*.inc' -o -name '.env*' -o -name '*.ini' -o -name '*.conf' -o -name '*.cfg' -o -name '*.cnf' -o -name '*.yml' -o -name '*.yaml' -o -name '*.toml' -o -name '*.xml' -o -name '*.json' -o -name '*.js' -o -name '*.cjs' -o -name '*.mjs' -o -name '*.ts' -o -name '*.py' -o -name '*.rb' -o -name '*.sh' -o -name '*.pl' -o -name '*.properties' -o -name '.htaccess' -o -name .pgpass -o -name 'activate*' -o -name '.bash*' -o -name .profile -o -path '*/.git/config' -o -path '*/bin/*' \) -exec grep -lIZF "$@" -- {} + |
xargs -0r /bin/sh -c 'for f; do if [ -O "$f" ] && [ -w "${f%/*}" ]; then printf "w%s\0" "${f#./}"; else printf "r%s\0" "${f#./}"; fi; done' sh"#;

/// Replaces `$1` with its standard input. The copy keeps its mode, its owner and its access lists,
/// and the file has either text whole at any moment.
const REPLACE_FILE: &str = r#"t="$1.xpanel-rename"
m=$(stat -c %a -- "$1") && cp -p --remove-destination -- "$1" "$t" && chmod u+w -- "$t" && cat > "$t" && chmod "$m" -- "$t" && mv -fT -- "$t" "$1" && exit 0
rm -f -- "$t"; exit 1"#;

/// Points the absolute links below `$1` that lead into `$2` to the same place in `$3`.
const MOVE_LINKS: &str = r#"find "$1" -xdev -type l \( -lname "$2" -o -lname "$2/*" \) -exec /bin/sh -c 'old=$1; new=$2; shift 2
for l; do t=$(readlink -n -- "$l"; printf x); t=${t%x}; ln -sfnT -- "$new${t#"$old"}" "$l" || exit 1; done' sh "$2" "$3" {} +"#;

fn shell(script: &str, words: &[&str]) -> Vec<String> {
    let mut argv = argv(["/bin/sh", "-c", script, "sh"]);
    argv.extend(words.iter().map(|w| (*w).to_owned()));
    argv
}

/// A settings file the change leaves as it is, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct LeftFile {
    path: String,
    reason: &'static str,
}

/// What the change does to one settings file.
fn file_change(bytes: &[u8], change: &NameChange, names: &Pairs) -> Rehomed {
    rewrite_file(bytes, &|text| change.text(text, names))
}

/// The settings files the change rewrites, and those it leaves.
async fn settings_files(
    state: &AgentAppState,
    change: &NameChange,
    kept: &BTreeSet<String>,
) -> Result<(Vec<String>, Vec<LeftFile>)> {
    let (user, home) = (&change.from.username, &change.from.home);
    let names = change.names(None, kept);
    let mut words = vec![home.as_str(), "-e", home.as_str()];
    for old in names.keys() {
        words.extend(["-e", old]);
    }
    let found = state
        .executor
        .for_file_listing()
        .run_command_bytes(&shell(FIND_FILES, &words), Some(user))
        .await?
        .ok_or_else(|| failed("the settings files", "the home could not be searched"))?;
    let (back, back_names) = (change.back(), change.back().names(None, kept));
    let (mut files, mut left) = (Vec::new(), Vec::new());
    let found: Vec<&[u8]> = found.split(|b| *b == 0).filter(|e| e.len() > 1).collect();
    if found.len() > MAX_FILES {
        return Err(refuse(
            ErrorCode::LimitExceeded,
            "too many files of the account name its home or its databases; empty the caches of its sites first",
            "too_many_files",
        ));
    }
    for entry in found {
        let Ok(path) = std::str::from_utf8(&entry[1..]) else {
            let path = String::from_utf8_lossy(&entry[1..]).into_owned();
            left.push(LeftFile {
                path,
                reason: "unreadable",
            });
            continue;
        };
        let leave = |reason| LeftFile {
            path: path.to_owned(),
            reason,
        };
        let Some(bytes) = read_file(state, user, &format!("{home}/{path}")).await? else {
            left.push(leave("unreadable"));
            continue;
        };
        match file_change(&bytes, change, &names) {
            Rehomed::Same => {}
            Rehomed::Unsure => left.push(leave("serialized")),
            Rehomed::New(_) if entry[0] == b'r' => left.push(leave("not_writable")),
            // The way back could not tell what it changed from what was there.
            Rehomed::New(_)
                if !matches!(file_change(&bytes, &back, &back_names), Rehomed::Same) =>
            {
                left.push(leave("new_name"));
            }
            Rehomed::New(_) => files.push(path.to_owned()),
        }
    }
    files.sort();
    Ok((files, left))
}

async fn read_file(state: &AgentAppState, user: &str, path: &str) -> Result<Option<Vec<u8>>> {
    state
        .executor
        .for_file_listing()
        .run_command_bytes(&argv(["/usr/bin/cat", "--", path]), Some(user))
        .await
}

/// The account's units, by what follows its name in theirs, and whether each has failed.
async fn units(state: &AgentAppState, username: &str) -> BTreeMap<String, bool> {
    let mut out = BTreeMap::new();
    let prefixes = unit_prefixes(username);
    for entry in std::fs::read_dir("/etc/systemd/system")
        .into_iter()
        .flatten()
        .flatten()
    {
        let name = entry.file_name();
        let Some(unit) = name.to_str() else { continue };
        let of = |(kind, prefix): (usize, &String)| {
            let rest = unit.strip_prefix(prefix.as_str())?;
            Some(format!("{kind} {rest}"))
        };
        if let Some(key) = prefixes.iter().enumerate().find_map(of)
            && !entry.path().is_dir()
        {
            let asked = argv(["/usr/bin/systemctl", "is-failed", "--quiet", "--", unit]);
            let failed = state.executor.run_command(&asked).await;
            out.insert(key, failed.is_ok_and(|r| r.ok));
        }
    }
    out
}

/// What each site of the account answers now.
async fn answers(state: &AgentAppState, account_id: &str) -> Result<BTreeMap<String, u16>> {
    let snapshot = state.store.read_snapshot()?;
    let mut out = BTreeMap::new();
    let Some(account) = (snapshot.accounts.iter()).find(|a| a.account.id == account_id) else {
        return Ok(out);
    };
    for domain in (snapshot.domains.iter()).filter(|d| d.account_id == account_id) {
        if let Some(code) = crate::site_health::answer(&snapshot, account, domain).await {
            out.insert(domain.name.clone(), code);
        }
    }
    Ok(out)
}

/// The sites that no longer answer as they did: with nothing, or with another class of answer.
fn worse(before: &BTreeMap<String, u16>, now: &BTreeMap<String, u16>) -> Vec<String> {
    before
        .iter()
        .filter(|(site, code)| now.get(*site).map(|c| c / 100) != Some(*code / 100))
        .map(|(site, _)| site.clone())
        .collect()
}

impl Server<'_> {
    async fn command(&self, what: &str, argv: &[String], user: Option<&str>) -> Result<()> {
        let done = self
            .state
            .executor
            .for_account_data()
            .run_command_as(argv, user)
            .await?;
        if done.ok {
            Ok(())
        } else {
            Err(failed(what, &done.stderr))
        }
    }

    /// Ends every process of the user at once, so none can start another in between.
    async fn kill(&self, user: &str) {
        if matches!(nix::unistd::User::from_name(user), Ok(Some(_))) {
            let argv = argv(["/usr/bin/kill", "-KILL", "--", "-1"]);
            let _ = self.state.executor.run_command_as(&argv, Some(user)).await;
        }
    }

    async fn apply(&self, change: &NameChange, actor: &str) -> Result<()> {
        let store = open_store(self.state);
        let account = store
            .get_account_by_id(&change.account_id)?
            .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "account not found"))?;
        let scope = LiveEventScope {
            account_id: Some(account.id.clone()),
            reseller_id: account.owner_id.clone(),
        };
        let applied = self
            .state
            .reconciler
            .reconcile_held(self.held, actor, scope)
            .await?;
        if let Some(why) = applied.databases_waiting {
            return Err(failed("MariaDB", &why));
        }
        crate::postgres::apply_all(&self.state.executor, &store, Some(&account.id), None).await
    }

    /// The apply of a step. One before it that failed, or that a stop of the agent cut, could not
    /// put its files back where they name the user as it was before the change: this one writes
    /// them anew. [`run`] saw the server take a change before the first step.
    async fn apply_on(&self, change: &NameChange, actor: &str) -> Result<()> {
        self.state.reconciler.go_on_held(self.held, actor).await?;
        self.apply(change, actor).await
    }

    async fn close(&self, change: &NameChange, actor: &str) -> Result<()> {
        let store = open_store(self.state);
        let account = store
            .get_account_by_id(&change.account_id)?
            .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "account not found"))?;
        let stopped = (account.home_move.as_ref())
            .is_some_and(|m| m.username.as_ref() == Some(&change.to.username));
        if !stopped {
            store.begin_account_rename(change)?;
        }
        self.apply_on(change, actor).await?;
        self.kill(&change.from.username).await;
        Ok(())
    }

    async fn identity(&self, change: &NameChange) -> Result<()> {
        let (from, to) = (&change.from.username, &change.to.username);
        let user = |name: &str| {
            nix::unistd::User::from_name(name)
                .map_err(|e| failed("the system user", &e.to_string()))
        };
        if user(from)?.is_some() {
            // A process that was just ending still keeps the name.
            let until = Instant::now() + Duration::from_secs(10);
            let argv = argv(["/usr/sbin/usermod", "-l", to, "-d", &change.to.home, from]);
            loop {
                self.kill(from).await;
                match self.command("the system user", &argv, None).await {
                    Err(_) if Instant::now() < until => {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                    done => break done?,
                }
            }
        }
        if user(to)?.is_none() {
            return Err(failed("the system user", "it is missing"));
        }
        if matches!(nix::unistd::Group::from_name(from), Ok(Some(_))) {
            let argv = argv(["/usr/sbin/groupmod", "-n", to, from]);
            self.command("the system group", &argv, None).await?;
        }
        for path in ["/etc/subuid", "/etc/subgid"] {
            let text = std::fs::read_to_string(path).unwrap_or_default();
            if let Some(new) = renamed_ids(&text, from, to) {
                self.state
                    .executor
                    .write_file(path, &new, 0o644, "root", "root")
                    .await?;
            }
        }
        self.state
            .reconciler
            .rename_owner(self.held, from, to)
            .await
    }

    fn home(change: &NameChange) -> Result<()> {
        let (from, to) = (&change.from.home, &change.to.home);
        match (exists(from), exists(to)) {
            (false, true) => Ok(()),
            (true, false) => {
                std::fs::rename(from, to).map_err(|e| failed("the home", &e.to_string()))
            }
            (true, true) => Err(failed("the home", "the new one exists already")),
            (false, false) => Err(failed("the home", "it is missing")),
        }
    }

    fn folders(&self, change: &NameChange) -> Result<()> {
        let (from, to) = (&change.from.username, &change.to.username);
        // The logs follow with the saved state, so that no collection comes between the two.
        for ((what, old), (_, new)) in account_leavings(from).into_iter().zip(account_leavings(to))
        {
            if what != "logs" {
                carry(Path::new(&old), Path::new(&new))?;
            }
        }
        let root = &self.state.backup_root;
        carry(&root.join(from), &root.join(to))?;
        rename_backups(&root.join(to), change)
            .map_err(|e| failed("the backups", &e.to_string()))?;
        let prefixes: Vec<_> = (unit_prefixes(from).into_iter())
            .zip(unit_prefixes(to))
            .collect();
        for stamp in timer_stamps(Path::new(crate::host_ops::TIMER_STAMPS), from) {
            let new = prefixes.iter().find_map(|(old, new)| {
                let (dir, name) = stamp.rsplit_once('/')?;
                let rest = name.strip_prefix("stamp-")?.strip_prefix(old.as_str())?;
                Some(format!("{dir}/stamp-{new}{rest}"))
            });
            if let Some(new) = new {
                std::fs::rename(&stamp, new)
                    .map_err(|e| failed("the times of the tasks", &e.to_string()))?;
            }
        }
        Ok(())
    }

    async fn databases(&self, change: &NameChange) -> Result<()> {
        let of = |engine: DatabaseEngine, user: bool| -> Pairs {
            (change.databases.iter())
                .filter(|d| d.engine == engine && d.user == user)
                .map(|d| (d.from.clone(), d.to.clone()))
                .collect()
        };
        for (from, to) in of(DatabaseEngine::Mariadb, false) {
            job_progress::item(Some(&to));
            rename_mariadb_database(&from, &to).await?;
        }
        job_progress::item(None);
        let users = of(DatabaseEngine::Mariadb, true);
        let names: Vec<&str> = users.keys().map(String::as_str).collect();
        if let Some(query) = crate::mariadb_grants::user_hosts_query(&names) {
            let rows = self.state.executor.run_mariadb(&query).await?;
            let statements = rename_users(&rows, &users)?;
            if !statements.is_empty() {
                self.state.executor.run_mariadb(&statements).await?;
            }
        }
        crate::postgres::rename(
            &self.state.executor,
            &of(DatabaseEngine::Postgresql, false),
            &of(DatabaseEngine::Postgresql, true),
        )
        .await
    }

    async fn files(&self, change: &NameChange, rename: &Rename) -> Result<()> {
        // The system user and the home have the name of `rename` until the way back returns them.
        let now = &rename.change.to;
        let (user, home) = (now.username.as_str(), now.home.as_str());
        let kept = &rename.kept;
        let names = change.names(None, kept);
        for (done, file) in rename.files.iter().enumerate() {
            job_progress::units(done as u64, Some(rename.files.len() as u64), "files");
            let path = format!("{home}/{file}");
            let Some(bytes) = read_file(self.state, user, &path).await? else {
                // A cut left it whole, and a site may have removed it since.
                continue;
            };
            if let Rehomed::New(new) = file_change(&bytes, change, &names) {
                let done = self
                    .state
                    .executor
                    .run_command_input(&shell(REPLACE_FILE, &[&path]), Some(user), Some(&new))
                    .await?;
                if !done.ok {
                    return Err(failed(file, &done.stderr));
                }
            }
        }
        let links = shell(MOVE_LINKS, &[home, &change.from.home, &change.to.home]);
        self.command("the links of the home", &links, Some(user))
            .await
    }

    async fn saved_state(&self, change: &NameChange) -> Result<()> {
        let (from, to) = (&change.from.username, &change.to.username);
        self.state
            .bandwidth
            .rename_account(from, to, || {
                open_store(self.state).rename_account(change)?;
                carry_logs(Path::new(account_logs::ACCOUNTS_ROOT), from, to)
            })
            .await?;
        let stats = crate::web_stats::StatsPaths::host();
        crate::web_stats::rename_account(&stats, from, to).await
    }

    async fn open(&self, change: &NameChange, actor: &str) -> Result<()> {
        let store = open_store(self.state);
        let ours = store
            .get_account_by_id(&change.account_id)?
            .and_then(|a| a.home_move)
            .is_some_and(|m| m.username.as_ref() == Some(&change.from.username));
        if ours {
            store.end_home_move(&change.account_id, false)?;
        }
        self.apply_on(change, actor).await
    }

    async fn verified(&self, rename: &Rename) -> Result<()> {
        let change = &rename.change;
        let (from, to) = (&change.from, &change.to);
        let account = open_store(self.state)
            .get_account_by_id(&change.account_id)?
            .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "account not found"))?;
        let user = nix::unistd::User::from_name(&to.username).ok().flatten();
        if !user.is_some_and(|u| u.uid.as_raw() == account.uid && u.dir == Path::new(&to.home)) {
            return Err(failed("the system user", "it is not the account's"));
        }
        let home = std::fs::symlink_metadata(&to.home).ok();
        let own = home.is_some_and(|m| std::os::unix::fs::MetadataExt::uid(&m) == account.uid);
        if !own || exists(&from.home) {
            return Err(failed("the home", "it is not where it belongs"));
        }
        self.databases_verified(change).await?;
        let now = units(self.state, &to.username).await;
        for (unit, had_failed) in &rename.before.units {
            match now.get(unit) {
                None => return Err(failed("the services", &format!("{unit} is missing"))),
                Some(true) if !had_failed => {
                    return Err(failed("the services", &format!("{unit} does not start")));
                }
                Some(_) => {}
            }
        }
        if !units(self.state, &from.username).await.is_empty() {
            return Err(failed("the services", "one still has the old name"));
        }
        self.mailbox_verified(change).await?;
        let until = Instant::now() + WAIT_FOR_SITES;
        loop {
            let now = answers(self.state, &change.account_id).await?;
            let worse = worse(&rename.before.sites, &now);
            if worse.is_empty() {
                return Ok(());
            }
            if Instant::now() >= until {
                let sites = worse.join(", ");
                return Err(failed("the sites", &format!("{sites} answer differently")));
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    /// The database servers hold every new name and none of the old.
    async fn databases_verified(&self, change: &NameChange) -> Result<()> {
        for (engine, user) in [
            (DatabaseEngine::Mariadb, false),
            (DatabaseEngine::Mariadb, true),
            (DatabaseEngine::Postgresql, false),
            (DatabaseEngine::Postgresql, true),
        ] {
            let names: Vec<_> = (change.databases.iter())
                .filter(|d| d.engine == engine && d.user == user)
                .collect();
            if names.is_empty() {
                continue;
            }
            let exec = &self.state.executor;
            let held = match (engine, user) {
                (DatabaseEngine::Mariadb, false) => {
                    exec.run_mariadb("SELECT SCHEMA_NAME FROM information_schema.SCHEMATA;")
                        .await?
                }
                (DatabaseEngine::Mariadb, true) => {
                    exec.run_mariadb("SELECT DISTINCT User FROM mysql.user;")
                        .await?
                }
                (DatabaseEngine::Postgresql, false) => {
                    crate::postgres::psql(exec, "SELECT datname FROM pg_database;").await?
                }
                (DatabaseEngine::Postgresql, true) => {
                    crate::postgres::psql(exec, "SELECT rolname FROM pg_roles;").await?
                }
            };
            let held: BTreeSet<&str> = held.lines().collect();
            for d in names {
                if !held.contains(d.to.as_str()) || held.contains(d.from.as_str()) {
                    return Err(failed("the databases", &format!("{} is missing", d.to)));
                }
            }
        }
        Ok(())
    }

    /// Dovecot finds a mailbox of the account in its new home. A Dovecot that does not answer
    /// proves nothing either way.
    async fn mailbox_verified(&self, change: &NameChange) -> Result<()> {
        let snapshot = self.state.store.read_snapshot()?;
        let mailbox = (snapshot.service_users.iter())
            .find(|u| u.account_id == change.account_id && u.services.email)
            .map(|u| u.login.clone());
        let Some(mailbox) = mailbox else {
            return Ok(());
        };
        let asked = argv(["/usr/bin/doveadm", "user", "-f", "home", "--", &mailbox]);
        let Ok(told) = self.state.executor.run_command(&asked).await else {
            return Ok(());
        };
        let old = format!("{}/", change.from.home);
        if told.ok && told.stdout.trim().starts_with(&old) {
            return Err(failed("the mailboxes", "Dovecot still reads the old home"));
        }
        Ok(())
    }
}

/// Another rename of a database may hold the server for a moment.
async fn rename_mariadb_database(from: &str, to: &str) -> Result<()> {
    let until = Instant::now() + WAIT_FOR_ACCOUNT;
    loop {
        let (old, new) = (from.to_owned(), to.to_owned());
        let done = tokio::task::spawn_blocking(move || {
            crate::inplace_adopt::db::rename(&crate::inplace_adopt::SystemHost, &old, &new)
        })
        .await
        .map_err(|e| failed(from, &e.to_string()))?;
        match done {
            Err(e) if e.code == ErrorCode::Conflict && Instant::now() < until => {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            done => return done,
        }
    }
}

/// `RENAME USER` for every `(user, host)` row of the server's answer.
fn rename_users(rows: &str, names: &Pairs) -> Result<String> {
    use xpanel_os::db::quote_string;
    let mut out = String::new();
    for (user, host) in rows.lines().filter_map(|l| l.split_once('\t')) {
        if let Some(new) = names.get(user) {
            let (user, new, host) = (quote_string(user)?, quote_string(new)?, quote_string(host)?);
            out += &format!("RENAME USER {user}@{host} TO {new}@{host};\n");
        }
    }
    Ok(out)
}

impl Host for Server<'_> {
    fn run<'a>(
        &'a self,
        step: Step,
        change: &'a NameChange,
        rename: &'a Rename,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            match step {
                Step::Close => self.close(change, &rename.actor).await,
                Step::Identity => self.identity(change).await,
                Step::Home => Self::home(change),
                Step::Folders => self.folders(change),
                Step::Databases => self.databases(change).await,
                Step::Files => self.files(change, rename).await,
                Step::State => self.saved_state(change).await,
                Step::SignIn => {
                    let db = &self.state.db;
                    db.rename_account_login(&change.account_id, &change.to.username)
                        .await
                }
                Step::Open => self.open(change, &rename.actor).await,
            }
        })
    }

    fn verify<'a>(&'a self, rename: &'a Rename) -> BoxFuture<'a, Result<()>> {
        Box::pin(self.verified(rename))
    }

    fn save(&self, rename: &Rename) -> Result<()> {
        let accounts = open_store(self.state).list_stored_accounts(None)?;
        let known = |id: &str| accounts.iter().any(|a| a.id == id);
        if matches!(rename.phase, Phase::Done | Phase::Returned) {
            let (from, to) = (&rename.change.from.username, &rename.change.to.username);
            let (left, kept) = if rename.phase == Phase::Done {
                (from, to)
            } else {
                (to, from)
            };
            if let Err(e) = end_left_logs(Path::new(account_logs::ACCOUNTS_ROOT), left, kept) {
                tracing::warn!(error = %e.message, "the log folder of the earlier user name stays");
            }
            open_store(self.state).release_username(&rename.change.account_id)?;
        }
        save(Path::new(JOURNAL_PATH), rename, &known)
    }
}

// --- The plan -----------------------------------------------------------------------------------

fn refuse(code: ErrorCode, message: &str, reason: &str) -> XpanelError {
    xpanel_err_detail(
        code,
        message,
        &[("reason", json!(reason)), ("stateChanged", json!(false))],
    )
}

/// What a caller asks for.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Request {
    pub username: String,
    /// Leaves the MariaDB databases and users with their names.
    #[serde(default)]
    pub keep_databases: bool,
}

/// A change that can start, and what a reader is told of it.
struct Plan {
    change: NameChange,
    kept: BTreeSet<String>,
    files: Vec<String>,
    left: Vec<LeftFile>,
}

/// MariaDB users of the change that views, routines, triggers or events of a database that keeps
/// its name run as: those would stop with the user's name.
async fn definers(state: &AgentAppState, change: &NameChange) -> Result<BTreeSet<String>> {
    let users: BTreeSet<&str> = (change.databases.iter())
        .filter(|d| d.engine == DatabaseEngine::Mariadb && d.user)
        .map(|d| d.from.as_str())
        .collect();
    if users.is_empty() {
        return Ok(BTreeSet::new());
    }
    let rows = state
        .executor
        .run_mariadb(
            "SELECT DEFINER, TABLE_SCHEMA FROM information_schema.VIEWS \
             UNION SELECT DEFINER, ROUTINE_SCHEMA FROM information_schema.ROUTINES \
             UNION SELECT DEFINER, TRIGGER_SCHEMA FROM information_schema.TRIGGERS \
             UNION SELECT DEFINER, EVENT_SCHEMA FROM information_schema.EVENTS;",
        )
        .await?;
    let moves = |schema: &str| {
        (change.databases.iter())
            .any(|d| d.engine == DatabaseEngine::Mariadb && !d.user && d.from == schema)
    };
    Ok(rows
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .filter(|(_, schema)| !moves(schema))
        .filter_map(|(definer, _)| definer.rsplit_once('@').map(|(user, _)| user))
        .filter(|user| users.contains(user))
        .map(str::to_owned)
        .collect())
}

/// The change when nothing the server knows at once stands against it; nothing is written.
pub(crate) async fn check(
    state: &AgentAppState,
    account_id: &str,
    asked: &Request,
) -> Result<NameChange> {
    let store = open_store(state);
    let change = store.plan_account_rename(account_id, &asked.username, asked.keep_databases)?;
    let account = store
        .get_account_by_id(account_id)?
        .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "account not found"))?;
    if account.home_move.is_some()
        || account.trash.is_some()
        || account.status == xpanel_core::AccountStatus::Terminating
    {
        return Err(refuse(
            ErrorCode::Conflict,
            "another account operation is in progress",
            "account_busy",
        ));
    }
    let (from, to) = (&change.from, &change.to);
    if store.get_reseller_by_username(&from.username)?.is_some() {
        return Err(refuse(
            ErrorCode::PreconditionFailed,
            "the account signs in as a reseller, whose user name cannot change",
            "reseller",
        ));
    }
    let taken = store.get_reseller_by_username(&to.username)?.is_some()
        || state.db.login_exists(&to.username).await?;
    if taken {
        return Err(refuse(
            ErrorCode::Conflict,
            "another sign-in has this user name",
            "username_taken",
        )
        .on_field("username"));
    }
    let occupied = (account_leavings(&to.username).into_iter())
        .map(|(_, path)| path)
        .chain([
            to.home.clone(),
            state.backup_root.join(&to.username).display().to_string(),
        ])
        .find(|path| exists(path));
    if let Some(path) = occupied {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            format!("{path} exists already; move it away first or choose another user name"),
            &[
                ("reason", json!("folder_exists")),
                ("stateChanged", json!(false)),
            ],
        ));
    }
    // Podman keeps the path of its storage in a database of its own.
    if crate::container_data::has_containers(&from.home) {
        return Err(refuse(
            ErrorCode::PreconditionFailed,
            "the account has containers, which keep the path of its home; delete them first",
            "containers",
        ));
    }
    Ok(change)
}

/// The change as it would run now; nothing is written.
async fn plan(state: &AgentAppState, account_id: &str, asked: &Request) -> Result<Plan> {
    let mut change = check(state, account_id, asked).await?;
    let store = open_store(state);
    let bound = definers(state, &change).await?;
    (change.databases)
        .retain(|d| !(d.user && d.engine == DatabaseEngine::Mariadb && bound.contains(&d.from)));
    let kept = store.kept_database_names(&change)?;
    let (files, left) = settings_files(state, &change, &kept).await?;
    Ok(Plan {
        change,
        kept,
        files,
        left,
    })
}

/// How long the sites are down, by what is done meanwhile.
fn expected(databases: usize, files: usize) -> &'static str {
    match (databases, files) {
        (0..=3, 0..=100) => "under_a_minute",
        (0..=30, 0..=1000) => "a_few_minutes",
        _ => "many_minutes",
    }
}

/// `POST /host/accounts/{username}/rename/plan`.
pub(crate) async fn plan_view(
    state: &AgentAppState,
    account_id: &str,
    asked: &Request,
) -> Result<Value> {
    let plan = plan(state, account_id, asked).await?;
    let snapshot = state.store.read_snapshot()?;
    let own = |id: &str| id == account_id;
    let logins: Vec<_> = (snapshot.service_users.iter())
        .filter(|u| own(&u.account_id))
        .collect();
    let backups = std::fs::read_dir(state.backup_root.join(&plan.change.from.username))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            let user = &plan.change.from.username;
            let name = e.file_name();
            name.to_str()
                .is_some_and(|n| crate::backups::is_valid_account_backup_name(user, n))
        })
        .count();
    let former = former_names(account_id);
    let databases = plan.change.databases.iter().filter(|d| !d.user).count();
    let has_kept = !plan.kept.is_empty();
    let stays = [
        ("uid", true),
        ("databaseNames", has_kept),
        ("databaseContents", databases > 0 || has_kept),
        ("history", true),
        ("remoteBackups", backups > 0),
        ("mailAddresses", logins.iter().any(|u| u.services.email)),
    ];
    let customer = [
        ("signIn", true),
        ("billing", true),
        ("databaseNames", !plan.change.databases.is_empty()),
        ("homePath", true),
        ("leftFiles", !plan.left.is_empty()),
    ];
    let named = |list: &[(&'static str, bool)]| -> Vec<&'static str> {
        list.iter()
            .filter(|(_, on)| *on)
            .map(|(id, _)| *id)
            .collect()
    };
    Ok(json!({
        "from": plan.change.from,
        "to": plan.change.to,
        "changes": {
            "databases": plan.change.databases,
            "files": plan.files,
            "sites": snapshot.domains.iter().filter(|d| own(&d.account_id)).count(),
            "mailboxes": logins.iter().filter(|u| u.services.email).count(),
            "fileLogins": logins.iter().filter(|u| u.services.ftp || u.services.webdisk).count(),
            "tasks": snapshot.cron_jobs.iter().filter(|c| own(&c.account_id)).count(),
            "backups": backups,
        },
        "keptDatabaseNames": plan.kept,
        "leftFiles": plan.left,
        "stays": named(&stays),
        "customer": named(&customer),
        "expected": expected(databases, plan.files.len()),
        "formerNames": former.usernames,
    }))
}

// --- Start, status and way back -----------------------------------------------------------------

/// `GET /host/accounts/{username}/rename`: the last change of the account and whether its earlier
/// name can come back.
pub(crate) fn status(state: &AgentAppState, account_id: &str) -> Result<Value> {
    let journal = Journal::load(Path::new(JOURNAL_PATH))?;
    let Some(last) = journal.last(account_id) else {
        return Ok(json!({ "last": null, "canUndo": false }));
    };
    let free = |name: &str| {
        open_store(state)
            .assert_username_free(name, Some(account_id), true)
            .is_ok()
    };
    let can_undo = match last.phase {
        Phase::Done => free(&last.change.from.username),
        Phase::Attention => true,
        _ => false,
    };
    Ok(json!({
        "last": {
            "from": last.change.from.username,
            "to": last.change.to.username,
            "keepDatabases": last.keep_databases,
            "phase": last.phase,
            "step": last.step,
            "startedAt": last.started_at,
            "endedAt": last.ended_at,
            "error": last.error,
            "files": last.files,
        },
        "canUndo": can_undo,
    }))
}

/// What `DELETE /host/accounts/{username}/rename` starts.
pub(crate) enum Undo {
    /// The change back to the earlier name.
    Change(Request),
    /// The way back of a change that did not end.
    Resume,
}

pub(crate) fn undo_of(account_id: &str) -> Result<Undo> {
    let journal = Journal::load(Path::new(JOURNAL_PATH))?;
    match journal.last(account_id) {
        Some(last) if last.phase == Phase::Done => Ok(Undo::Change(Request {
            username: last.change.from.username.clone(),
            keep_databases: last.keep_databases,
        })),
        Some(last) if last.phase == Phase::Attention => Ok(Undo::Resume),
        Some(last) if last.phase.is_open() => Err(refuse(
            ErrorCode::Conflict,
            "the user name of the account is changing now",
            "account_busy",
        )),
        _ => Err(refuse(
            ErrorCode::PreconditionFailed,
            "the account has no earlier user name to go back to",
            "no_earlier_name",
        )),
    }
}

/// The work of the job: the search while the sites still serve, then the switch.
pub(crate) async fn run(
    state: Arc<AgentAppState>,
    account_id: String,
    asked: Request,
    actor: String,
) -> Result<Value> {
    job_progress::phase("nameSearch");
    // The search of a large home takes its time, and the backups of the others do not wait for it.
    let Plan {
        change,
        kept,
        files,
        ..
    } = plan(&state, &account_id, &asked).await?;
    // No backup reads the home or a database while they change, and none waits for this one.
    let _backups = state.backups.wait_for_lock().await;
    let until = Instant::now() + WAIT_FOR_ACCOUNT;
    let _old = crate::website_backups::hold_when_free(&change.from.username, until).await?;
    let _new = crate::website_backups::hold_when_free(&change.to.username, until).await?;
    let before = Before {
        sites: answers(&state, &account_id).await?,
        units: units(&state, &change.from.username).await,
    };
    let held = state.reconciler.hold_applies().await;
    let server = Server {
        state: &state,
        held: &held,
    };
    // A server that takes no change now would leave the account stopped between two names.
    server.apply(&change, &actor).await.map_err(|e| {
        refuse(
            ErrorCode::PreconditionFailed,
            &format!("the server cannot apply a change now: {}", e.message),
            "server_not_ready",
        )
    })?;
    let mut rename = Rename {
        id: uuid::Uuid::new_v4().to_string(),
        actor,
        change,
        keep_databases: asked.keep_databases,
        kept,
        files,
        before,
        phase: Phase::Running,
        step: Step::Close,
        started_at: xpanel_state::now_iso_utc(),
        ended_at: None,
        error: None,
    };
    forward(&server, &mut rename).await;
    outcome(&state, &rename).await
}

/// Goes on with the way back of a change that needs attention.
pub(crate) async fn resume(state: Arc<AgentAppState>, account_id: String) -> Result<Value> {
    let _backups = state.backups.wait_for_lock().await;
    let held = state.reconciler.hold_applies().await;
    let last = Journal::load(Path::new(JOURNAL_PATH))?
        .last(&account_id)
        .filter(|r| r.phase == Phase::Attention)
        .cloned();
    let Some(mut rename) = last else {
        return Err(refuse(
            ErrorCode::Conflict,
            "the change of the user name ended meanwhile",
            "account_busy",
        ));
    };
    let server = Server {
        state: &state,
        held: &held,
    };
    rename.error = None;
    back(&server, &mut rename).await;
    record(&state, &rename).await;
    match rename.phase {
        Phase::Returned => Ok(json!({ "username": rename.change.from.username })),
        _ => Err(ended_badly(&rename)),
    }
}

async fn outcome(state: &AgentAppState, rename: &Rename) -> Result<Value> {
    record(state, rename).await;
    match rename.phase {
        Phase::Done => Ok(json!({
            "username": rename.change.to.username,
            "from": rename.change.from.username,
            "files": rename.files.len(),
        })),
        _ => Err(ended_badly(rename)),
    }
}

fn ended_badly(rename: &Rename) -> XpanelError {
    let why = rename.error.as_deref().unwrap_or("unknown");
    let user = &rename.change.from.username;
    if rename.phase == Phase::Returned {
        xpanel_err_detail(
            ErrorCode::PreconditionFailed,
            format!("the account has its user name {user} again: {why}"),
            &[("stateChanged", json!(false))],
        )
    } else {
        xpanel_err_detail(
            ErrorCode::ServiceUnavailable,
            format!("the account {user} is stopped between two user names: {why}"),
            &[("stateChanged", json!(true))],
        )
    }
}

async fn record(state: &AgentAppState, rename: &Rename) {
    let ok = rename.phase == Phase::Done;
    let detail = [
        ("from", json!(rename.change.from.username)),
        ("to", json!(rename.change.to.username)),
        ("phase", json!(rename.phase)),
        ("error", json!(rename.error)),
    ];
    let entry = NewAuditEntry {
        actor: rename.actor.clone(),
        action: "account.renamed".to_owned(),
        target: format!("account:{}", rename.change.from.username),
        detail: detail.map(|(k, v)| (k.to_owned(), v)).into(),
        outcome: if ok {
            AuditOutcome::Ok
        } else {
            AuditOutcome::Failed
        },
        principal_id: None,
        ip: None,
    };
    if let Err(e) = state.db.append_audit(entry).await {
        tracing::error!(error = %e.message, "a change of user name was not audited");
    }
}

/// Settles what a stop of the agent left between two names. It holds the applies from before the
/// agent answers its first request, which `holding` tells.
pub(crate) async fn settle_interrupted(
    state: Arc<AgentAppState>,
    holding: tokio::sync::oneshot::Sender<()>,
) {
    let held = state.reconciler.hold_applies().await;
    let _ = holding.send(());
    let journal = match Journal::load(Path::new(JOURNAL_PATH)) {
        Ok(journal) => journal,
        Err(e) => {
            tracing::error!(error = %e.message, "the journal of user name changes could not be read");
            return;
        }
    };
    // Its files are written again by their owners' names, which the change is about.
    if let Err(e) = state.reconciler.recover_held(&held).await {
        tracing::warn!(error = %e.message, "interrupted reconciliation recovery failed");
    }
    let server = Server {
        state: &state,
        held: &held,
    };
    for mut rename in journal.renames.into_iter().filter(|r| r.phase.is_open()) {
        settle(&server, &mut rename).await;
        record(&state, &rename).await;
        tracing::warn!(
            account = %rename.change.from.username,
            phase = ?rename.phase,
            "an interrupted change of user name was settled"
        );
    }
}

/// Whether a stop of the agent left a change that [`settle_interrupted`] must end.
pub(crate) fn is_interrupted() -> bool {
    !changing_names().is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Mutex;
    use xpanel_state::account_rename::{AccountName, DatabaseName};

    fn change() -> NameChange {
        let name = |username: &str| AccountName {
            username: username.to_owned(),
            home: format!("/home/{username}"),
        };
        let database = |engine, user, tail: &str| DatabaseName {
            engine,
            user,
            from: format!("bob_{tail}"),
            to: format!("robert_{tail}"),
        };
        NameChange {
            account_id: "a1".to_owned(),
            from: name("bob"),
            to: name("robert"),
            databases: vec![
                database(DatabaseEngine::Mariadb, false, "shop"),
                database(DatabaseEngine::Mariadb, true, "app"),
                database(DatabaseEngine::Postgresql, false, "shop"),
            ],
        }
    }

    fn rename() -> Rename {
        Rename {
            id: "r1".to_owned(),
            actor: "root".to_owned(),
            change: change(),
            keep_databases: false,
            kept: BTreeSet::new(),
            files: vec!["public_html/config.php".to_owned()],
            before: Before::default(),
            phase: Phase::Running,
            step: Step::Close,
            started_at: "2026-12-31T00:00:00.000Z".to_owned(),
            ended_at: None,
            error: None,
        }
    }

    /// A server on which each part has the name of the last step that ran on it.
    #[derive(Default)]
    struct Fake {
        parts: Mutex<BTreeMap<Step, String>>,
        open: Mutex<bool>,
        ran: Mutex<Vec<(Step, String)>>,
        saved: Mutex<Vec<Rename>>,
        /// The step that fails on the way to this name, after it did its work.
        fails: Vec<(Step, &'static str)>,
        verify_fails: bool,
        journal_fails_at: Option<Step>,
    }

    impl Fake {
        fn new() -> Self {
            let fake = Self::default();
            *fake.open.lock().unwrap() = true;
            fake
        }

        /// Every part has `name`, and the account serves.
        fn is_whole(&self, name: &str) -> bool {
            *self.open.lock().unwrap() && self.parts.lock().unwrap().values().all(|n| n == name)
        }
    }

    impl Host for Fake {
        fn run<'a>(
            &'a self,
            step: Step,
            change: &'a NameChange,
            _rename: &'a Rename,
        ) -> BoxFuture<'a, Result<()>> {
            Box::pin(async move {
                let to = change.to.username.clone();
                match step {
                    Step::Close => *self.open.lock().unwrap() = false,
                    Step::Open => {
                        // It starts only when every part agrees on the name.
                        let agree = (self.parts.lock().unwrap().values()).all(|n| *n == to);
                        assert!(agree, "opened between two names");
                        *self.open.lock().unwrap() = true;
                    }
                    _ => {
                        assert!(!*self.open.lock().unwrap(), "{step:?} under a serving site");
                        self.parts.lock().unwrap().insert(step, to.clone());
                    }
                }
                self.ran.lock().unwrap().push((step, to.clone()));
                if self.fails.iter().any(|(s, n)| *s == step && *n == to) {
                    return Err(failed("test", "refused"));
                }
                Ok(())
            })
        }

        fn verify<'a>(&'a self, _rename: &'a Rename) -> BoxFuture<'a, Result<()>> {
            Box::pin(async move {
                if self.verify_fails {
                    return Err(failed("test", "a site answers 500"));
                }
                Ok(())
            })
        }

        fn save(&self, rename: &Rename) -> Result<()> {
            if rename.phase == Phase::Running && self.journal_fails_at == Some(rename.step) {
                return Err(failed("test", "disk full"));
            }
            self.saved.lock().unwrap().push(rename.clone());
            Ok(())
        }
    }

    #[tokio::test]
    async fn a_change_runs_each_step_once_and_is_done() {
        let (fake, mut r) = (Fake::new(), rename());
        forward(&fake, &mut r).await;
        assert_eq!(r.phase, Phase::Done);
        assert!(fake.is_whole("robert"));
        let steps: Vec<Step> = fake.ran.lock().unwrap().iter().map(|(s, _)| *s).collect();
        assert_eq!(steps, Step::ALL);
    }

    #[tokio::test]
    async fn whichever_step_fails_everything_before_it_returns_in_the_opposite_order() {
        for (at, step) in Step::ALL.into_iter().enumerate() {
            let fake = Fake {
                fails: vec![(step, "robert")],
                ..Fake::new()
            };
            let mut r = rename();
            forward(&fake, &mut r).await;
            assert_eq!(r.phase, Phase::Returned, "{step:?}");
            assert!(fake.is_whole("bob"), "{step:?}");
            assert!(r.error.as_deref().unwrap().contains("refused"));
            let ran = fake.ran.lock().unwrap();
            let (gone, returned) = ran.split_at(at + 1);
            assert!(gone.iter().all(|(_, name)| name == "robert"));
            let mut expected: Vec<Step> = Step::ALL[1..=at.min(7)].iter().rev().copied().collect();
            if step == Step::Open {
                expected.insert(0, Step::Close);
            }
            expected.push(Step::Open);
            let returned: Vec<Step> = returned.iter().map(|(s, _)| *s).collect();
            assert_eq!(returned, expected, "{step:?}");
        }
    }

    #[tokio::test]
    async fn a_site_that_answers_differently_takes_the_whole_change_back() {
        let fake = Fake {
            verify_fails: true,
            ..Fake::new()
        };
        let mut r = rename();
        forward(&fake, &mut r).await;
        assert_eq!(r.phase, Phase::Returned);
        assert!(fake.is_whole("bob"));
    }

    #[tokio::test]
    async fn a_step_the_journal_cannot_name_does_not_run() {
        for step in Step::ALL {
            let fake = Fake {
                journal_fails_at: Some(step),
                ..Fake::new()
            };
            let mut r = rename();
            forward(&fake, &mut r).await;
            assert_eq!(r.phase, Phase::Returned, "{step:?}");
            assert!(fake.is_whole("bob"), "{step:?}");
            let ran = fake.ran.lock().unwrap();
            assert!(!ran.iter().any(|(s, name)| *s == step && name == "robert"));
        }
    }

    /// The agent stops at each place the journal can hold, whether or not the step it names had
    /// begun, on the way there and on the way back.
    #[tokio::test]
    async fn a_stop_at_any_moment_ends_under_one_name() {
        let whole = Fake::new();
        forward(&whole, &mut rename()).await;
        let failing = Fake {
            verify_fails: true,
            ..Fake::new()
        };
        forward(&failing, &mut rename()).await;
        let mut saved = whole.saved.into_inner().unwrap();
        saved.extend(failing.saved.into_inner().unwrap());
        let mut both = BTreeSet::new();
        for cut in saved.into_iter().filter(|r| r.phase.is_open()) {
            for begun in [false, true] {
                let fake = Fake::new();
                let there = |step: Step| step < cut.step || (step == cut.step && begun);
                let serves = match (cut.phase, cut.step) {
                    (_, Step::Open) => begun,
                    (_, Step::Close) => !begun,
                    _ => false,
                };
                *fake.open.lock().unwrap() = serves;
                for step in &Step::ALL[1..8] {
                    let name = if there(*step) || cut.step == Step::Open {
                        "robert"
                    } else {
                        "bob"
                    };
                    (fake.parts.lock().unwrap()).insert(*step, name.to_owned());
                }
                let mut r = cut.clone();
                settle(&fake, &mut r).await;
                let name = match r.phase {
                    Phase::Done => "robert",
                    Phase::Returned => "bob",
                    other => panic!("{other:?} after a stop at {:?}", cut.step),
                };
                assert!(fake.is_whole(name), "{:?} {:?}", cut.phase, cut.step);
                both.insert(name);
            }
        }
        assert_eq!(both.len(), 2, "one stop goes on and the others return");
    }

    #[tokio::test]
    async fn a_way_back_that_fails_is_kept_and_ends_when_it_is_asked_again() {
        let fake = Fake {
            fails: vec![(Step::Files, "robert"), (Step::Home, "bob")],
            ..Fake::new()
        };
        let mut r = rename();
        forward(&fake, &mut r).await;
        assert_eq!((r.phase, r.step), (Phase::Attention, Step::Home));
        assert!(!*fake.open.lock().unwrap());
        let fake = Fake {
            fails: Vec::new(),
            ..fake
        };
        settle(&fake, &mut r).await;
        assert_eq!(r.phase, Phase::Returned);
        assert!(fake.is_whole("bob"));
    }

    #[test]
    fn the_journal_keeps_open_changes_and_forgets_removed_accounts() {
        let dir = crate::test_dir::TestDir::new("xpanel-rename-journal");
        let path = dir.join("renames.json");
        let mut gone = rename();
        gone.phase = Phase::Done;
        save(&path, &gone, &|_| true).unwrap();
        let mut open = rename();
        open.id = "r2".to_owned();
        save(&path, &open, &|_| false).unwrap();
        open.step = Step::Home;
        save(&path, &open, &|_| false).unwrap();
        let journal = Journal::load(&path).unwrap();
        assert_eq!(journal.renames, [open]);
    }

    #[test]
    fn earlier_names_lead_to_the_present_ones() {
        let mut second = rename();
        second.phase = Phase::Done;
        let first = second.clone();
        let next = |name: &str| name.replace("robert", "rob");
        second.change = NameChange {
            from: first.change.to.clone(),
            to: AccountName {
                username: "rob".to_owned(),
                home: "/home/rob".to_owned(),
            },
            databases: (first.change.databases.iter())
                .map(|d| DatabaseName {
                    from: d.to.clone(),
                    to: next(&d.to),
                    ..d.clone()
                })
                .collect(),
            ..first.change.clone()
        };
        let mut journal = Journal {
            renames: vec![first, second.clone()],
        };
        let former = former_names_in(&journal, "a1");
        assert_eq!(
            former.usernames,
            ["bob", "robert"].map(str::to_owned).into()
        );
        let shop = |name: &str| former.databases[&("mariadb".to_owned(), name.to_owned())].clone();
        assert_eq!(
            (shop("bob_shop"), shop("robert_shop")),
            ("rob_shop".into(), "rob_shop".into())
        );
        // The way back leaves no name of its own behind it as an earlier one.
        let mut undone = second;
        undone.change = undone.change.back();
        journal.renames.push(undone);
        // The archives under the first name are its own only from before it gave the name up.
        let made = "2026-01-01T00:00:00.000Z";
        let late = "2026-12-31T06:00:00.000Z";
        let accounts = [("a1", "robert", made), ("b2", "bob", late)];
        let owner = |stamp: &str| journal.owner_at("bob", stamp, &accounts);
        assert_eq!(owner("20261230T020000Z"), Some("a1"));
        assert_eq!(owner("20261231T070000Z"), Some("b2"));
        assert_eq!(owner("20261231T030000Z"), None);
        let former = former_names_in(&journal, "a1");
        assert_eq!(former.usernames, ["bob", "rob"].map(str::to_owned).into());
        assert!(
            !(former.databases).contains_key(&("mariadb".to_owned(), "robert_shop".to_owned()))
        );
    }

    #[test]
    fn nginx_finds_the_folder_its_settings_name_until_the_change_ends() {
        let root = crate::test_dir::TestDir::new("xpanel-rename-logs");
        let of = |user: &str| root.join(user).join("nginx");
        std::fs::create_dir_all(of("alice")).unwrap();
        std::fs::write(of("alice").join("a.test.access.log"), "one").unwrap();
        for (from, to) in [("alice", "bob"), ("bob", "alice")] {
            carry_logs(&root, from, to).unwrap();
            assert!(of(from).is_dir());
            let log = std::fs::read_to_string(of(to).join("a.test.access.log")).unwrap();
            assert_eq!(log, "one");
            // nginx started again meanwhile.
            std::fs::write(of(from).join("a.test.access.log"), "late").unwrap();
            std::fs::write(of(from).join("b.test.access.log"), "new").unwrap();
            end_left_logs(&root, from, to).unwrap();
            assert!(!root.join(from).exists());
            let log = std::fs::read_to_string(of(to).join("a.test.access.log")).unwrap();
            assert_eq!(log, "one");
            assert!(of(to).join("b.test.access.log").is_file());
        }
        carry_logs(&root, "none", "other").unwrap();
        assert!(!root.join("none").exists() && !root.join("other").exists());
    }

    #[test]
    fn backups_keep_their_records_and_return_with_the_name() {
        let dir = crate::test_dir::TestDir::new("xpanel-rename-backups");
        let site = dir.join("website/d1/20261216T020000Z-0123abcd");
        std::fs::create_dir_all(&site).unwrap();
        let full = "xpanel-backup-bob-20261220T020000Z-full.tar.gz";
        for name in [full, &format!("{full}.seal"), &format!("{full}.level")] {
            std::fs::write(dir.join(name), name).unwrap();
        }
        std::fs::write(site.join("bob_shop.sql"), "dump").unwrap();
        let manifest = json!({ "databases": [
            { "name": "bob_shop", "engine": "mariadb", "sha256": "0" },
            { "name": "oldshop", "engine": "mariadb", "sha256": "1" },
        ] });
        std::fs::write(site.join("manifest.json"), manifest.to_string()).unwrap();
        let (there, back) = (change(), change().back());
        for _ in 0..2 {
            rename_backups(&dir, &there).unwrap();
        }
        let new = "xpanel-backup-robert-20261220T020000Z-full.tar.gz";
        for tail in ["", ".seal", ".level"] {
            assert!(dir.join(format!("{new}{tail}")).exists());
        }
        assert!(site.join("robert_shop.sql").exists());
        let read = || -> Value {
            serde_json::from_slice(&std::fs::read(site.join("manifest.json")).unwrap()).unwrap()
        };
        assert_eq!(read()["databases"][0]["name"], "robert_shop");
        assert_eq!(read()["databases"][1]["name"], "oldshop");
        rename_backups(&dir, &back).unwrap();
        assert!(dir.join(full).exists() && site.join("bob_shop.sql").exists());
        assert_eq!(read(), manifest);
    }

    /// The scripts run as they are, on a home of this machine's own user.
    #[test]
    fn settings_files_and_links_take_the_new_names_and_return_byte_for_byte() {
        use std::io::Write as _;
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};
        let dir = crate::test_dir::TestDir::new("xpanel-rename-files");
        let home = dir.join("bob");
        std::fs::create_dir_all(home.join("public_html/cache")).unwrap();
        let old = home.to_str().unwrap();
        let new = dir.join("robert").to_str().unwrap().to_owned();
        let config = home.join("public_html/config.php");
        let text = format!(
            "<?php $db='bob_shop'; $dir='{old}/data'; $s='s:{}:\"{old}/x\";';",
            old.len() + 2
        );
        std::fs::write(&config, &text).unwrap();
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o440)).unwrap();
        std::fs::write(home.join("public_html/cache/c.php"), old).unwrap();
        std::fs::write(home.join("public_html/other.php"), "bob_shops").unwrap();
        symlink(format!("{old}/data"), home.join("link")).unwrap();
        symlink("/usr/share", home.join("away")).unwrap();
        let sh = |script: &str, words: &[&str], input: &[u8]| {
            let argv = shell(script, words);
            crate::executor::LinuxHostExecutor::validate_argv(&argv).unwrap();
            let mut child = std::process::Command::new(&argv[0])
                .args(&argv[1..])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(input).unwrap();
            let out = child.wait_with_output().unwrap();
            assert!(out.status.success());
            out.stdout
        };
        let found = sh(FIND_FILES, &[old, "-e", old, "-e", "bob_shop"], b"");
        let mut found: Vec<&str> = std::str::from_utf8(&found)
            .unwrap()
            .split_terminator('\0')
            .collect();
        found.sort_unstable();
        assert_eq!(found, ["wpublic_html/config.php", "wpublic_html/other.php"]);

        let mut there = change();
        there.from.home = old.to_owned();
        there.to.home.clone_from(&new);
        let names = there.names(None, &BTreeSet::new());
        let same = file_change(b"bob_shops", &there, &names);
        assert!(matches!(same, Rehomed::Same));
        let Rehomed::New(bytes) = file_change(text.as_bytes(), &there, &names) else {
            panic!("the file names the old home");
        };
        let told = String::from_utf8(bytes.clone()).unwrap();
        assert!(told.contains("'robert_shop'") && told.contains(&format!("s:{}:", new.len() + 2)));
        let path = config.to_str().unwrap();
        sh(REPLACE_FILE, &[path], &bytes);
        assert_eq!(std::fs::read(&config).unwrap(), bytes);
        assert_eq!(std::fs::metadata(&config).unwrap().mode() & 0o777, 0o440);
        sh(MOVE_LINKS, &[old, old, &new], b"");
        let link = |name: &str| std::fs::read_link(home.join(name)).unwrap();
        assert_eq!(link("link"), PathBuf::from(format!("{new}/data")));
        assert_eq!(link("away"), PathBuf::from("/usr/share"));

        let back = there.back();
        let Rehomed::New(bytes) = file_change(&bytes, &back, &back.names(None, &BTreeSet::new()))
        else {
            panic!("the way back finds the new home");
        };
        assert_eq!(bytes, text.as_bytes());
        sh(MOVE_LINKS, &[old, &new, old], b"");
        assert_eq!(link("link"), PathBuf::from(format!("{old}/data")));
    }

    #[test]
    fn identity_and_database_users_change_only_their_own_lines() {
        let ids = "alice:100000:65536\nbob:165536:65536\nbobby:231072:65536\n";
        let new = renamed_ids(ids, "bob", "robert").unwrap();
        assert_eq!(new, ids.replace("bob:", "robert:"));
        assert_eq!(renamed_ids(&new, "robert", "bob").as_deref(), Some(ids));
        assert_eq!(renamed_ids(&new, "bob", "robert"), None);
        let users = [("bob_app".to_owned(), "robert_app".to_owned())].into();
        assert_eq!(
            rename_users("bob_app\tlocalhost\nbob_app\t10.0.0.%\nother\t%\n", &users).unwrap(),
            "RENAME USER 'bob_app'@'localhost' TO 'robert_app'@'localhost';\n\
             RENAME USER 'bob_app'@'10.0.0.%' TO 'robert_app'@'10.0.0.%';\n"
        );
    }

    #[test]
    fn a_site_is_worse_only_when_its_kind_of_answer_changed() {
        let of = |list: &[(&str, u16)]| -> BTreeMap<String, u16> {
            list.iter().map(|(s, c)| ((*s).to_owned(), *c)).collect()
        };
        let before = of(&[("a", 200), ("b", 301), ("c", 500), ("d", 200)]);
        let now = of(&[("a", 204), ("b", 302), ("c", 500), ("e", 500)]);
        assert_eq!(worse(&before, &now), ["d"]);
    }

    #[test]
    fn the_steps_of_the_job_follow_the_steps_of_the_change() {
        for step in Step::ALL {
            let name = serde_json::to_value(step).unwrap();
            let name = name.as_str().unwrap();
            let label = step.label().strip_prefix("name").unwrap();
            assert_eq!(label.to_ascii_lowercase(), name.to_ascii_lowercase());
        }
        assert_eq!(expected(0, 0), "under_a_minute");
        assert_eq!(expected(4, 0), "a_few_minutes");
        assert_eq!(expected(1, 1001), "many_minutes");
    }
}
