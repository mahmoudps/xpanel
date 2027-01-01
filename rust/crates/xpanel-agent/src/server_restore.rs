//! A lost server, back on another machine. The check reads the newest panel snapshot of a backup
//! destination and what the destination holds of each account, and changes nothing. The restore runs
//! the plan of that check: the settings and sign-ins first, then each account's files, databases
//! and mail, and it ends with a comparison of every archive with what is here.
//!
//! The run is kept in one record, so a run that stopped goes on with the accounts that are left.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{AccountStatus, AuditOutcome, ErrorCode, Result, XpanelError};
use xpanel_db::NewAuditEntry;
use xpanel_state::{IpOwnerKind, IpRole, MutationOptions, ServerIpEntry, StateStore, paths};

use crate::backup_restore as restore;
use crate::backup_transport::{Remote, RemoteArchive, Stored, TransportPaths};
use crate::backups::PANEL_BACKUP_SUBDIR;
use crate::crypto_util::sha256_hex;
use crate::error::xpanel_err_detail;
use crate::host_call::{self as call, HostCall};
use crate::job_progress::{self, JobSpec};
use crate::panel_snapshots::{Scope, ServerFiles, unpack};
use crate::ports::{AccountRecord, now_iso_utc};
use crate::recovery_key::KeyStore;
use crate::routes::AgentAppState;
use crate::state_store::{atomic_write_json, read_json_if_exists};

const RECORD: &str = "/var/lib/xpanel/server-restore.json";
const POLL: Duration = Duration::from_secs(2);

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    Router::new()
        .route(
            "/host/server-restore",
            call::get(|_: HostCall| async { view(Path::new(RECORD)) }).merge(call::post(start)),
        )
        .route("/host/server-restore/check", call::post(check))
}

fn refused(code: ErrorCode, reason: &str, message: &str) -> XpanelError {
    xpanel_err_detail(
        code,
        message,
        &[("reason", json!(reason)), ("stateChanged", json!(false))],
    )
}

/// One account of the lost server, and its newest archive at the destination.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlannedAccount {
    username: String,
    /// `None` when the destination holds nothing of it: it comes back without its files.
    archive: Option<String>,
    /// The user name it had when the archive was made, which names the folder there.
    folder: String,
    encrypted: bool,
    bytes: u64,
}

/// How much of each kind the panel has.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Counts {
    accounts: usize,
    domains: usize,
    databases: usize,
    mail_and_ftp_users: usize,
    zones: usize,
}

impl Counts {
    fn of(store: &StateStore) -> Result<Self> {
        let there = store.list_stored_accounts(None)?;
        let accounts: BTreeSet<String> = there
            .into_iter()
            .filter(|a| a.trash.is_none())
            .map(|a| a.id)
            .collect();
        let of = |ids: Vec<String>| ids.iter().filter(|id| accounts.contains(*id)).count();
        let domains = store.list_domains(None)?;
        let users = store.list_service_users(None)?;
        let mut databases = store.list_databases(None)?;
        databases.extend(store.list_postgresql_databases(None)?);
        Ok(Self {
            domains: of(domains.into_iter().map(|d| d.account_id).collect()),
            databases: of(databases.into_iter().map(|d| d.account_id).collect()),
            mail_and_ftp_users: of(users.into_iter().map(|u| u.account_id).collect()),
            zones: store.list_zones(None)?.len(),
            accounts: accounts.len(),
        })
    }
}

/// What a restore will do, as the check found it. Its digest is what the start names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Plan {
    destination_id: String,
    destination: String,
    snapshot: String,
    made_at: Option<String>,
    release: Option<String>,
    accounts: Vec<PlannedAccount>,
    counts: Counts,
    /// Usernames in the Trash of the lost server, which stay out.
    trashed: Vec<String>,
    /// PHP versions of its sites that are not installed here; the restore installs them.
    php: Vec<String>,
    /// Its shared address and the one of this server that takes its place, when they differ.
    address: Option<(String, String)>,
    /// What the archives take at the destination, and what is free here for homes.
    bytes: u64,
    free_bytes: Option<u64>,
    /// The accounts whose archive nothing proves: it was stored without encryption where others
    /// can write.
    unproven: Vec<String>,
    /// Why the restore cannot start.
    problems: Vec<String>,
}

impl Plan {
    fn digest(&self) -> String {
        // The free room changes by the minute.
        let fixed = Self {
            free_bytes: None,
            ..self.clone()
        };
        sha256_hex(json!(fixed).to_string().as_bytes())
    }
}

/// One account after its restore, against its archive.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Row {
    /// `waiting`, `whole`, `partial`, `no_archive` or `failed`.
    state: String,
    error: Option<String>,
    files: u64,
    files_missing: u64,
    databases: usize,
    databases_missing: Vec<String>,
    messages: u64,
    messages_missing: u64,
    /// Set while a suspended account is open for its restore.
    suspended: Option<Suspension>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Suspension {
    reason: Option<String>,
    at: Option<String>,
    locked: Option<bool>,
}

impl Row {
    fn is_done(&self) -> bool {
        matches!(self.state.as_str(), "whole" | "no_archive")
    }

    /// The state the comparison gives.
    fn compared(mut self) -> Self {
        let whole = self.files_missing == 0
            && self.databases_missing.is_empty()
            && self.messages_missing == 0;
        self.state = if whole { "whole" } else { "partial" }.to_owned();
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    plan: Plan,
    checked_at: String,
    started_at: Option<String>,
    /// The snapshot of this server as it was before; its restore is the way back.
    before: Option<String>,
    settings_at: Option<String>,
    finished_at: Option<String>,
    /// What an administrator should know, as codes with their facts.
    notes: Vec<Value>,
    accounts: BTreeMap<String, Row>,
    /// What is here after the restore, against `plan.counts`.
    counts: Option<Counts>,
}

impl Record {
    fn of(plan: Plan) -> Self {
        let waiting = |a: &PlannedAccount| {
            let row = Row {
                state: "waiting".to_owned(),
                ..Row::default()
            };
            (a.username.clone(), row)
        };
        Self {
            accounts: plan.accounts.iter().map(waiting).collect(),
            plan,
            checked_at: now_iso_utc(),
            started_at: None,
            before: None,
            settings_at: None,
            finished_at: None,
            notes: Vec::new(),
            counts: None,
        }
    }

    /// Whether a run began and has accounts left.
    fn is_open(&self) -> bool {
        self.started_at.is_some()
            && (self.settings_at.is_none() || !self.accounts.values().all(Row::is_done))
    }

    fn save(&self, path: &Path) -> Result<()> {
        atomic_write_json(path, self, 0o600)
    }
}

fn view(path: &Path) -> Result<Value> {
    let Some(record) = read_json_if_exists::<Record>(path)? else {
        return Ok(json!({ "restore": null }));
    };
    let mut view = json!(record);
    view["digest"] = json!(record.plan.digest());
    view["canContinue"] = json!(record.is_open());
    Ok(json!({ "restore": view }))
}

/// The one of `archives` made last. Once a destination takes encrypted ones, a plain one with a
/// later name is no archive of this server.
fn newest<'a>(archives: impl Iterator<Item = &'a RemoteArchive>) -> Option<&'a RemoteArchive> {
    archives.max_by_key(|a| (a.is_encrypted(), a.stamp()))
}

/// Each account of `accounts`, by its id, with the newest archive that is its own: one from before
/// it was made belongs to whoever had its user name then.
fn own_archives<'a>(
    listed: &'a [RemoteArchive],
    accounts: &[xpanel_state::StoredAccount],
    renames: &crate::account_rename::Journal,
) -> BTreeMap<String, &'a RemoteArchive> {
    let known: Vec<(&str, &str, &str)> = accounts
        .iter()
        .map(|a| (&*a.id, &*a.username, &*a.created_at))
        .collect();
    let mut own: BTreeMap<String, Vec<&RemoteArchive>> = BTreeMap::new();
    for archive in listed.iter().filter(|a| a.folder != PANEL_BACKUP_SUBDIR) {
        if let Some(id) = renames.owner_at(&archive.folder, archive.stamp(), &known) {
            own.entry(id.to_owned()).or_default().push(archive);
        }
    }
    own.into_iter()
        .filter_map(|(id, archives)| Some((id, newest(archives.into_iter())?)))
        .collect()
}

/// `POST /host/server-restore/check` `{destination}`: starts the `restore.check` job, which
/// answers the plan.
async fn check(op: HostCall) -> Result<Value> {
    let destination = op.body["destination"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    // An unfinished run keeps its plan: its way on is to go on.
    if read_json_if_exists::<Record>(Path::new(RECORD))?.is_some_and(|r| r.is_open()) {
        return Err(refused(
            ErrorCode::Conflict,
            "restore_unfinished",
            "a restore of a lost server is unfinished here; start it again to go on with it",
        ));
    }
    KeyStore::host().saved()?;
    let spec = JobSpec {
        kind: "restore.check",
        account_id: None,
        actor: op.caller.actor.clone(),
        summary: "Check the restore of a lost server".to_owned(),
        steps: &["fetch", "verify"],
        cancellable: false,
    };
    let state = op.state.clone();
    let work = async move {
        let _lease = state.backups.wait_for_lock().await;
        let plan = plan(&state, &destination).await?;
        let record = Record::of(plan);
        record.save(Path::new(RECORD))?;
        view(Path::new(RECORD))
    };
    let job = op.state.backups.tracked().start(spec, work).await?;
    Ok(json!({ "job": job }))
}

async fn plan(state: &AgentAppState, destination: &str) -> Result<Plan> {
    job_progress::phase("fetch");
    let (dest, remote) = state.backups.open_destination(destination, false).await?;
    let listed = remote.list(&state.executor).await?;
    let snapshots = listed.iter().filter(|a| a.folder == PANEL_BACKUP_SUBDIR);
    let snapshot = newest(snapshots).ok_or_else(|| {
        refused(
            ErrorCode::NotFound,
            "snapshot_missing",
            "the destination holds no panel snapshot; a restore needs one that a scheduled backup with the panel's data sent there",
        )
    })?;
    bring(state, &remote, snapshot, PANEL_BACKUP_SUBDIR).await?;
    job_progress::phase("verify");
    let unpacked = unpack(&state.executor, &state.backup_root, &snapshot.file).await?;
    let lost = unpacked.store();

    let mut problems = Vec::new();
    let mut renames = crate::account_rename::Journal::default();
    if unpacked.holds_server_files() {
        let keys = KeyStore::host();
        let made = unpacked.check_server_files(&state.executor, &keys).await?;
        if let Some(bytes) = made {
            renames = serde_json::from_slice(&bytes).unwrap_or_default();
        }
    } else {
        problems.push("server_files_missing");
    }
    if !state.store.live().list_account_records()?.is_empty() {
        problems.push("accounts_here");
    }
    let all = lost.list_stored_accounts(None)?;
    let own = own_archives(&listed, &all, &renames);
    let (trashed, kept): (Vec<_>, Vec<_>) = all.into_iter().partition(|a| a.trash.is_some());
    let accounts: Vec<PlannedAccount> = kept
        .iter()
        .map(|a| {
            let archive = own.get(&a.id);
            PlannedAccount {
                username: a.username.clone(),
                archive: archive.map(|a| a.file.clone()),
                folder: archive.map_or(&a.username, |a| &a.folder).clone(),
                encrypted: archive.is_some_and(|a| a.is_encrypted()),
                bytes: archive.map_or(0, |a| a.bytes),
            }
        })
        .collect();
    let plain = |a: &&PlannedAccount| a.archive.is_some() && !a.encrypted && !remote.is_local();
    let unproven = accounts.iter().filter(plain);
    let unproven = unproven.map(|a| a.username.clone()).collect();
    let bytes = accounts.iter().map(|a| a.bytes).sum();
    let free_bytes = crate::website_backups::free_bytes(Path::new("/home"));
    if free_bytes.is_some_and(|free| free < bytes) {
        problems.push("room");
    }
    let postgresql = !lost.list_postgresql_databases(None)?.is_empty();
    if postgresql && !Path::new("/usr/bin/psql").exists() {
        problems.push("postgresql_missing");
    }
    let wanted: BTreeSet<String> = lost
        .list_domains(None)?
        .into_iter()
        .map(|d| d.php.version)
        .filter(|v| !v.is_empty())
        .collect();
    let observed = crate::host_packages::php_manage_view(state).await?;
    let here = |version: &String| {
        let rows = observed["versions"].as_array().into_iter().flatten();
        rows.into_iter()
            .any(|r| r["version"] == json!(version) && r["fpmInstalled"] == true)
    };
    Ok(Plan {
        destination_id: dest.id,
        destination: dest.name,
        snapshot: snapshot.file.clone(),
        made_at: unpacked.created_at.clone(),
        release: unpacked.release.clone(),
        accounts,
        counts: Counts::of(&lost)?,
        trashed: trashed.into_iter().map(|a| a.username).collect(),
        php: wanted.into_iter().filter(|v| !here(v)).collect(),
        address: address_change(
            &lost.get_ip_pool()?,
            &addresses_here(state).await,
            crate::host_info::read_default_ipv4(&state.executor).await,
        ),
        bytes,
        free_bytes,
        unproven,
        problems: problems.into_iter().map(str::to_owned).collect(),
    })
}

/// Fetches an archive of `owner`, unless it is here already. Answers its name here and whether
/// this brought it.
async fn bring(
    state: &AgentAppState,
    remote: &Remote,
    archive: &RemoteArchive,
    owner: &str,
) -> Result<(String, bool)> {
    let file = crate::account_rename::renamed_archive(&archive.file, &archive.folder, owner)
        .unwrap_or_else(|| archive.file.clone());
    if state.backup_root.join(owner).join(&file).is_file() {
        return Ok((file, false));
    }
    state.backups.fetch(remote, archive, owner).await?;
    Ok((file, true))
}

async fn addresses_here(state: &AgentAppState) -> Vec<String> {
    let all = crate::host_info::read_interface_addresses(&state.executor).await;
    all.into_iter().map(|a| a.address).collect()
}

/// The lost server's shared IPv4 address and the one that takes its place here. Nothing when the
/// machine has the old address, or no address of its own is known.
fn address_change(
    pool: &[ServerIpEntry],
    here: &[String],
    default: Option<String>,
) -> Option<(String, String)> {
    let old = pool.iter().find(|e| e.version == 4 && e.is_primary)?;
    if here.contains(&old.address) {
        return None;
    }
    Some((old.address.clone(), default?)).filter(|(old, new)| old != new)
}

/// `POST /host/server-restore` `{plan}`: starts the `restore.server` job for the plan of that
/// digest, or goes on with it.
async fn start(op: HostCall) -> Result<Value> {
    let path = Path::new(RECORD);
    let record = read_json_if_exists::<Record>(path)?
        .filter(|r| Some(r.plan.digest().as_str()) == op.body["plan"].as_str())
        .ok_or_else(|| {
            refused(
                ErrorCode::Conflict,
                "plan_changed",
                "this is not the plan of the last check; check the restore again and read its plan",
            )
        })?;
    if !record.plan.problems.is_empty() {
        return Err(refused(
            ErrorCode::PreconditionFailed,
            "restore_blocked",
            "the check found something that stops the restore; solve it and check again",
        ));
    }
    if record.started_at.is_some() && !record.is_open() {
        return Err(refused(
            ErrorCode::Conflict,
            "restore_finished",
            "this restore is finished",
        ));
    }
    // Accounts that came since the check would be written over.
    let known = |name: &str| record.settings_at.is_some() && record.accounts.contains_key(name);
    let here = op.state.store.live().list_account_records()?;
    if (record.started_at.is_none() || record.settings_at.is_some())
        && here.iter().any(|a| !known(&a.account.username))
    {
        return Err(refused(
            ErrorCode::Conflict,
            "accounts_here",
            "this server has accounts of its own; a lost server comes back on an empty one only",
        ));
    }
    let spec = JobSpec {
        kind: "restore.server",
        account_id: None,
        actor: op.caller.actor.clone(),
        summary: format!("Restore a lost server from {}", record.plan.destination),
        steps: &["settings", "software", "accounts", "verify"],
        cancellable: true,
    };
    let (state, actor) = (op.state.clone(), op.caller.actor.clone());
    let work = async move {
        let _lease = state.backups.wait_for_lock().await;
        let mut run = Run {
            state: state.clone(),
            actor: actor.clone(),
            path: RECORD.into(),
            record,
        };
        let done = run.all().await;
        let _ = state
            .db
            .append_audit(NewAuditEntry {
                actor,
                action: "server.restore.ran".to_owned(),
                target: "server:restore".to_owned(),
                detail: [
                    ("snapshot".to_owned(), json!(run.record.plan.snapshot)),
                    ("accounts".to_owned(), json!(run.record.accounts.len())),
                ]
                .into(),
                outcome: match done {
                    Ok(()) => AuditOutcome::Ok,
                    Err(_) => AuditOutcome::Failed,
                },
                principal_id: None,
                ip: None,
            })
            .await;
        done?;
        view(&run.path)
    };
    let job = op.state.backups.tracked().start(spec, work).await?;
    Ok(json!({ "job": job }))
}

struct Run {
    state: Arc<AgentAppState>,
    actor: String,
    path: PathBuf,
    record: Record,
}

impl Run {
    fn save(&self) -> Result<()> {
        self.record.save(&self.path)
    }

    fn store(&self) -> StateStore {
        StateStore::from_root(self.state.store.root_dir())
    }

    /// Applies the saved state to the host. A part that failed is no reason to stop: the accounts
    /// are independent, and the note says what the host answered.
    async fn apply(&mut self) -> Result<()> {
        let done = self
            .state
            .reconciler
            .reconcile_async(false, &self.actor, Default::default())
            .await?;
        if done.status != "applied" && done.status != "unchanged" {
            self.note(json!({ "code": "apply", "status": done.status }));
        }
        Ok(())
    }

    fn note(&mut self, note: Value) {
        if !self.record.notes.contains(&note) {
            self.record.notes.push(note);
        }
    }

    async fn all(&mut self) -> Result<()> {
        self.record.started_at.get_or_insert_with(now_iso_utc);
        self.save()?;
        let id = self.record.plan.destination_id.clone();
        let (_, remote) = self.state.backups.open_destination(&id, false).await?;
        if self.record.settings_at.is_none() {
            job_progress::phase("settings");
            self.settings().await?;
            job_progress::phase("software");
            self.php().await;
            self.apply().await?;
            self.record.settings_at = Some(now_iso_utc());
            self.save()?;
        }
        job_progress::phase("accounts");
        let total = self.record.plan.accounts.len() as u64;
        for (done, planned) in self.record.plan.accounts.clone().iter().enumerate() {
            crate::backups::stop_point(
                "stopped as asked; start the restore again to go on with the accounts that are left",
            )?;
            job_progress::units(done as u64, Some(total), "accounts");
            job_progress::item(Some(&planned.username));
            if !self.record.accounts[&planned.username].is_done() {
                self.account(&remote, planned).await?;
            }
        }
        job_progress::finished_before_stop();
        job_progress::units(total, Some(total), "accounts");
        job_progress::item(None);
        job_progress::phase("verify");
        self.record.counts = Some(Counts::of(&self.store())?);
        self.record.finished_at = Some(now_iso_utc());
        self.save()?;
        let left = self
            .record
            .accounts
            .values()
            .filter(|r| !r.is_done())
            .count();
        if left > 0 {
            job_progress::fail_with(format!(
                "{left} accounts did not come back whole; read the report, and start the restore again to try them once more"
            ));
        }
        // The interface keeps the secret of this server in memory; it starts with the lost one's.
        let argv = [
            "/usr/bin/systemctl",
            "--no-block",
            "restart",
            "xpanel-api.service",
        ];
        let _ = self
            .state
            .executor
            .run_command(&argv.map(str::to_owned))
            .await;
        Ok(())
    }

    /// The state files, the sign-ins and the server files of the lost server.
    async fn settings(&mut self) -> Result<()> {
        let state = self.state.clone();
        let files = ServerFiles::host();
        let root = &state.backup_root;
        if self.record.before.is_none() {
            let before = crate::panel_snapshots::create_panel_backup(
                &state.executor,
                &*state.db,
                root,
                state.store.root_dir(),
                &files,
            )
            .await?;
            self.record.before = Some(before.file);
            self.save()?;
        }
        let snapshot = self.record.plan.snapshot.clone();
        let unpacked = unpack(&state.executor, root, &snapshot).await?;
        // The certificates come before the sites that name them.
        let lost = unpacked.put_server_files(&state.executor, &files).await?;
        crate::backup_transport::take_credentials(&TransportPaths::host(), &lost)?;
        if Path::new("/usr/sbin/restorecon").exists() {
            let argv = [
                "/usr/sbin/restorecon",
                "-RF",
                "/etc/xpanel",
                "/etc/opendkim",
            ];
            let _ = state.executor.run_command(&argv.map(str::to_owned)).await;
        }
        state.db.take_sign_ins(unpacked.database()).await?;
        drop(unpacked);
        let done = crate::panel_snapshots::restore_panel_snapshot(
            &state.executor,
            state.store.root_dir(),
            &state.reconciler,
            root,
            &snapshot,
            Scope::Server,
            &self.actor,
        )
        .await?;
        if done["backupScheduleOff"] == true {
            self.note(json!({ "code": "schedule_off" }));
        }
        self.addresses().await
    }

    /// Gives the accounts addresses this machine has.
    async fn addresses(&mut self) -> Result<()> {
        let Some((old, new)) = self.record.plan.address.clone() else {
            return Ok(());
        };
        let (store, admin) = (self.store(), MutationOptions::by_administrator());
        let mut pool = store.get_ip_pool()?;
        let Some(entry) = pool.iter().find(|e| e.address == old).cloned() else {
            return Ok(()); // An earlier run moved it.
        };
        if !pool.iter().any(|e| e.address == new) {
            let all = crate::host_info::read_interface_addresses(&self.state.executor).await;
            let here = all.into_iter().find(|a| a.address == new);
            let (prefix_length, interface_name) = here
                .map(|a| (a.prefix_length, a.interface_name))
                .unwrap_or((entry.prefix_length, entry.interface_name.clone()));
            pool.push(ServerIpEntry {
                prefix_length,
                interface_name,
                id: uuid::Uuid::new_v4().to_string(),
                address: new.clone(),
                role: IpRole::Shared,
                owner_kind: IpOwnerKind::Root,
                owner_id: None,
                ptr_hostname: None,
                is_primary: false,
                notes: String::new(),
                reserved: None,
                public_address: None,
                releasing: None,
                ..entry
            });
            store.save_ip_pool(&pool, &admin)?;
        }
        store.migrate_ips(&[(old.clone(), new.clone())], &admin)?;
        self.note(json!({ "code": "address", "from": old, "to": new }));
        // A dedicated address stayed with the lost machine.
        let here = addresses_here(&self.state).await;
        let away = store.list_stored_accounts(None)?.into_iter();
        for account in away.filter(|a| a.ipv4 != new && !here.contains(&a.ipv4)) {
            let change = xpanel_state::account_moves::IpChange {
                account_id: account.id,
                ipv4: Some(new.clone()),
                ipv6: None,
            };
            let note = match store.change_account_ips(&[change], &admin) {
                Ok(_) => "dedicated_address",
                Err(_) => "address_left",
            };
            self.note(json!({ "code": note, "account": account.username, "from": account.ipv4 }));
        }
        Ok(())
    }

    /// Installs the PHP versions of the sites. A site whose version does not arrive runs on the
    /// nearest one, and the note names it.
    async fn php(&mut self) {
        for version in self.record.plan.php.clone() {
            if let Err(e) = install_php(&self.state, &version, &self.actor).await {
                self.note(json!({ "code": "php", "version": version, "why": e.message }));
            }
        }
    }

    async fn account(&mut self, remote: &Remote, planned: &PlannedAccount) -> Result<()> {
        let name = &planned.username;
        self.open_account(name).await?;
        let state = self.state.clone();
        let suspended = self.record.accounts[name].suspended.clone();
        let mut row = match &planned.archive {
            None => {
                self.store().release_tasks(name)?;
                Row {
                    state: "no_archive".to_owned(),
                    ..Row::default()
                }
            }
            Some(file) => match one_account(state, remote, planned, file).await {
                Ok(row) => row,
                Err(e) => Row {
                    state: "failed".to_owned(),
                    error: Some(e.message),
                    ..Row::default()
                },
            },
        };
        row.suspended = suspended;
        self.record.accounts.insert(name.clone(), row);
        self.close_account(name)?;
        self.save()?;
        // Its scheduled tasks start now, and a suspended account closes again.
        self.apply().await
    }

    fn write_account(&self, account: &xpanel_state::StoredAccount) -> Result<()> {
        let rel = paths::account_file(&account.username);
        let admin = MutationOptions::by_administrator();
        self.store()
            .write_json(&rel, account, 0o600, &admin)
            .map(drop)
    }

    fn stored_account(&self, name: &str) -> Result<xpanel_state::StoredAccount> {
        self.store().get_account(name)?.ok_or_else(|| {
            refused(
                ErrorCode::NotFound,
                "account_missing",
                "the account did not come back with the settings",
            )
        })
    }

    /// Opens a suspended account: its files are written as the account, which a suspended one
    /// cannot do. The record says so first, so that it closes again whatever happens.
    async fn open_account(&mut self, name: &str) -> Result<()> {
        let mut account = self.stored_account(name)?;
        if account.status != AccountStatus::Suspended {
            return Ok(());
        }
        let row = self.record.accounts.entry(name.to_owned()).or_default();
        row.suspended = Some(Suspension {
            reason: account.suspend_reason.take(),
            at: account.suspended_at.take(),
            locked: account.suspend_locked.take(),
        });
        self.save()?;
        account.status = AccountStatus::Active;
        self.write_account(&account)?;
        self.apply().await
    }

    fn close_account(&mut self, name: &str) -> Result<()> {
        let row = self.record.accounts.entry(name.to_owned()).or_default();
        let Some(was) = row.suspended.take() else {
            return Ok(());
        };
        let mut account = self.stored_account(name)?;
        account.status = AccountStatus::Suspended;
        account.suspend_reason = was.reason;
        account.suspended_at = was.at;
        account.suspend_locked = was.locked;
        self.write_account(&account)
    }
}

async fn install_php(state: &AgentAppState, version: &str, actor: &str) -> Result<()> {
    let observed = crate::host_packages::php_manage_view(state).await?;
    let change = json!({
        "expectedRevision": observed["revision"],
        "version": version,
        "operation": "install-version",
    });
    let started = crate::host_packages::php_apply(state, &change, actor).await?;
    let id = started["job"]["id"].as_str().unwrap_or_default().to_owned();
    loop {
        match state.db.get_durable_job(&id).await? {
            Some(job) if matches!(job.status.as_str(), "queued" | "running") => {
                tokio::time::sleep(POLL).await;
            }
            Some(job) if job.status == "succeeded" => return Ok(()),
            job => {
                let why = job.and_then(|j| j.error);
                return Err(refused(
                    ErrorCode::PreconditionFailed,
                    "php_not_installed",
                    why.as_deref().unwrap_or("the installation did not finish"),
                ));
            }
        }
    }
}

fn account_record(state: &AgentAppState, name: &str) -> Result<AccountRecord> {
    let all = state.store.live().list_account_records()?;
    all.into_iter()
        .find(|a| a.account.username == name)
        .ok_or_else(|| {
            refused(
                ErrorCode::NotFound,
                "account_missing",
                "the account did not come back with the settings",
            )
        })
}

/// Brings the archive `file` of the account here, restores all of it and compares. The archive goes
/// again when this brought it: the destination keeps it, and a disk seldom holds every home twice.
async fn one_account(
    state: Arc<AgentAppState>,
    remote: &Remote,
    planned: &PlannedAccount,
    file: &str,
) -> Result<Row> {
    let name = &planned.username;
    let there = crate::backup_transport::archive_in(&planned.folder, file, 0);
    let mut archive = there.ok_or_else(|| {
        refused(
            ErrorCode::NotFound,
            "archive_missing",
            "backup archive not found",
        )
    })?;
    if planned.encrypted {
        archive.stored = Stored::Encrypted;
    }
    let account = account_record(&state, name)?;
    let (file, brought) = bring(&state, remote, &archive, name).await?;
    let here = state.backup_root.join(name).join(&file);
    let run = {
        let state = state.clone();
        // Outside this job's progress, which counts accounts: a restore reports steps of its own.
        tokio::spawn(async move { restore_parts(&state, &account, &file).await })
    };
    let done = run.await.unwrap_or_else(|_| {
        Err(refused(
            ErrorCode::ServiceUnavailable,
            "restore_stopped",
            "the restore of the account stopped unexpectedly",
        ))
    });
    if brought && done.as_ref().is_ok_and(|row| row.state == "whole") {
        let _ = std::fs::remove_file(here);
    }
    done
}

async fn restore_parts(state: &AgentAppState, account: &AccountRecord, file: &str) -> Result<Row> {
    let (executor, root) = (&state.executor, &state.backup_root);
    let store = state.store.live();
    let databases = store.list_databases(&account.account.id)?;
    let users = store.list_service_users(&account.account.id)?;
    let former = crate::account_rename::former_names(&account.account.id).databases;
    let now = restore::ComponentContext {
        databases: &databases,
        former: &former,
        users: &users,
        zones: &[],
        disk_limit: crate::routes::account_disk_limit(state, account),
    };
    let components = |action: &'static str, body: Value| {
        let now = &now;
        async move { restore::components(executor, root, account, now, action, &body).await }
    };
    let inventory = components("inventory", json!({ "file": file })).await?;
    let mut row = Row::default();

    let review = restore::home_preview(executor, root, account, file).await?;
    row.files = review.archived();
    if review.written().next().is_some() {
        let limit = now.disk_limit;
        let revision = review.revision().to_owned();
        drop(review);
        let done = restore::restore_home(executor, root, account, limit, file, &revision).await?;
        // A copy of a home that was empty a moment ago is nobody's way back.
        if let Some(empty) = done["recovery"]["file"].as_str() {
            let _ = std::fs::remove_file(root.join(&account.account.username).join(empty));
        }
        let after = restore::home_preview(executor, root, account, file).await?;
        row.files_missing = after.absent();
    }
    StateStore::from_root(state.store.root_dir()).release_tasks(&account.account.username)?;

    let names = |rows: &Value, key: &str| -> Vec<String> {
        let rows = rows.as_array().into_iter().flatten();
        rows.filter_map(|r| r[key].as_str().map(str::to_owned))
            .collect()
    };
    let archived = &inventory["components"]["databases"]["databases"];
    row.databases = names(archived, "name").len();
    row.databases_missing = names(archived, "name");
    let present = |name: &String| databases.iter().any(|d| d.name == *name);
    let wanted: Vec<String> = names(archived, "name")
        .into_iter()
        .filter(present)
        .collect();
    if !wanted.is_empty() {
        let body = json!({
            "file": file,
            "expectedArchiveSha256": inventory["archive"]["sha256"],
            "databases": wanted,
        });
        let done = components("parts", body).await?;
        let restored = done["restored"]["databases"].clone();
        let restored: Vec<String> = serde_json::from_value(restored).unwrap_or_default();
        row.databases_missing
            .retain(|name| !restored.contains(name));
    }

    let boxes = &inventory["components"]["mail"]["mailboxes"];
    let messages = |only_here: bool| -> u64 {
        let rows = boxes.as_array().into_iter().flatten();
        rows.filter(|r| !only_here || r["current"] == "exists")
            .filter_map(|r| r["messages"].as_u64())
            .sum()
    };
    row.messages = messages(false);
    row.messages_missing = row.messages - messages(true);
    let rows = boxes.as_array().into_iter().flatten();
    let here: Vec<&str> = rows
        .filter(|r| r["current"] == "exists")
        .filter_map(|r| r["address"].as_str())
        .collect();
    for chunk in here.chunks(MAILBOXES_AT_ONCE) {
        row.messages_missing += mail(&components, file, chunk).await?;
    }
    Ok(row.compared())
}

/// How many mailboxes one part of a mail restore names.
const MAILBOXES_AT_ONCE: usize = 50;

/// Restores the messages of these mailboxes, part by part, and answers how many are missing after.
async fn mail<F>(
    components: &impl Fn(&'static str, Value) -> F,
    file: &str,
    mailboxes: &[&str],
) -> Result<u64>
where
    F: Future<Output = Result<Value>>,
{
    let body = json!({ "file": file, "mailboxes": mailboxes });
    let mut before = None;
    loop {
        let review = components("preview", body.clone()).await?;
        let count = |key: &str| review["counts"][key].as_u64().unwrap_or(0);
        let left = count("batch") + count("remaining");
        // A part that brought nothing would come again for ever.
        if left == 0 || before == Some(left) {
            return Ok(left);
        }
        before = Some(left);
        let mut body = body.clone();
        body["expectedRevision"] = review["revision"].clone();
        components("restore", body).await?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn archive(folder: &str, file: &str) -> RemoteArchive {
        crate::backup_transport::archive_in(folder, file, 7).unwrap()
    }

    fn planned() -> Plan {
        Plan {
            destination_id: "d".into(),
            destination: "Offsite".into(),
            snapshot: "xpanel-control-20261216T020000Z.tar.gz".into(),
            made_at: None,
            release: None,
            accounts: vec![PlannedAccount {
                username: "alice".into(),
                archive: None,
                folder: "alice".into(),
                encrypted: false,
                bytes: 0,
            }],
            counts: Counts::default(),
            trashed: Vec::new(),
            php: Vec::new(),
            address: None,
            bytes: 0,
            free_bytes: Some(1),
            unproven: Vec::new(),
            problems: Vec::new(),
        }
    }

    fn account(id: &str, username: &str, created_at: &str) -> xpanel_state::StoredAccount {
        let record = crate::staging::tests::account().account;
        let mut record = serde_json::to_value(&record).unwrap();
        record["id"] = id.into();
        record["username"] = username.into();
        record["createdAt"] = created_at.into();
        serde_json::from_value(record).unwrap()
    }

    #[test]
    fn the_newest_archive_of_an_account_is_the_one_made_last() {
        let listed = [
            archive("al", "xpanel-backup-al-20261220T020000Z.tar.gz"),
            archive("alice", "xpanel-backup-alice-20261216T020000Z-full.tar.zst"),
            archive("alice", "xpanel-backup-alice-20261218T020000Z.tar.gz"),
            archive(
                "alice",
                "xpanel-backup-alice-20261217T020000Z-diff-20261216T020000Z.tar.zst",
            ),
            archive(
                PANEL_BACKUP_SUBDIR,
                "xpanel-control-20261215T020000Z.tar.gz",
            ),
            archive(
                PANEL_BACKUP_SUBDIR,
                "xpanel-control-20261216T020000Z.tar.gz",
            ),
        ];
        let none = crate::account_rename::Journal::default();
        let made = "2026-12-01T00:00:00.000Z";
        let accounts = [account("1", "alice", made), account("2", "bob", made)];
        let own = own_archives(&listed, &accounts, &none);
        assert_eq!(own["1"].file, "xpanel-backup-alice-20261218T020000Z.tar.gz");
        assert!(!own.contains_key("2"));
        let snapshots = listed.iter().filter(|a| a.folder == PANEL_BACKUP_SUBDIR);
        let last = newest(snapshots).unwrap();
        assert_eq!(last.file, "xpanel-control-20261216T020000Z.tar.gz");

        // An account of the same name that was made later has none of these.
        let later = [account("3", "alice", "2026-12-19T00:00:00.000Z")];
        assert!(own_archives(&listed, &later, &none).is_empty());

        // A plain file that was put beside the encrypted ones is not taken for a newer one.
        let night = "xpanel-backup-alice-20261216T020000Z.tar.gz";
        let planted = "xpanel-backup-alice-20261230T020000Z.tar.gz";
        let listed = [
            archive("alice", &format!("{night}.age")),
            archive("alice", planted),
        ];
        let own = own_archives(&listed, &accounts, &none);
        assert_eq!((&*own["1"].file, own["1"].is_encrypted()), (night, true));
    }

    #[test]
    fn the_address_changes_only_when_the_machine_lacks_the_old_one() {
        let entry = |address: &str, is_primary| -> ServerIpEntry {
            serde_json::from_value(json!({
                "id": "11111111-1111-4111-8111-111111111111", "address": address, "version": 4,
                "prefixLength": 24, "interfaceName": "eth0", "role": "shared",
                "ownerKind": "root", "ownerId": null, "ptrHostname": null,
                "isPrimary": is_primary, "notes": "",
            }))
            .unwrap()
        };
        let pool = [entry("192.0.2.9", false), entry("192.0.2.1", true)];
        let here = |list: &[&str]| list.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>();
        let new = Some("198.51.100.1".to_owned());
        assert_eq!(
            address_change(&pool, &here(&["198.51.100.1"]), new.clone()),
            Some(("192.0.2.1".to_owned(), "198.51.100.1".to_owned()))
        );
        assert_eq!(address_change(&pool, &here(&["192.0.2.1"]), new), None);
        assert_eq!(address_change(&pool, &[], None), None);
    }

    #[test]
    fn a_plan_is_the_same_while_only_the_free_room_changes() {
        let plan = planned();
        let later = Plan {
            free_bytes: Some(2),
            ..plan.clone()
        };
        assert_eq!(plan.digest(), later.digest());
        let other = Plan {
            php: vec!["8.4".into()],
            ..plan.clone()
        };
        assert_ne!(plan.digest(), other.digest());
    }

    #[test]
    fn a_stopped_run_goes_on_and_a_whole_one_is_finished() {
        let dir = crate::test_dir::TestDir::new("xpanel-server-restore");
        let path = dir.join("record.json");
        assert_eq!(view(&path).unwrap(), json!({ "restore": null }));
        let mut record = Record::of(planned());
        assert!(!record.is_open(), "only checked");
        record.started_at = Some(now_iso_utc());
        assert!(record.is_open(), "the settings are not here");
        record.settings_at = Some(now_iso_utc());
        assert!(record.is_open(), "alice waits");
        let row = Row {
            files: 3,
            files_missing: 1,
            ..Row::default()
        };
        assert_eq!(row.clone().compared().state, "partial");
        record.accounts.insert("alice".into(), row.compared());
        assert!(record.is_open(), "a partial account is tried again");
        let whole = Row {
            files: 3,
            ..Row::default()
        };
        record.accounts.insert("alice".into(), whole.compared());
        assert!(!record.is_open());
        record.save(&path).unwrap();
        let shown = view(&path).unwrap();
        assert_eq!(shown["restore"]["canContinue"], false);
        assert_eq!(shown["restore"]["accounts"]["alice"]["state"], "whole");
        assert_eq!(shown["restore"]["digest"], record.plan.digest());
    }

    #[tokio::test]
    async fn mail_comes_part_by_part_and_never_for_ever() {
        use std::cell::Cell;
        // 5 messages, 2 at a time; the last one never arrives.
        let left = Cell::new(5_u64);
        let components = |action: &'static str, _: Value| {
            let batch = left.get().min(2);
            if action == "restore" {
                left.set((left.get() - batch).max(1));
            }
            let counts = json!({ "batch": batch, "remaining": left.get().saturating_sub(batch) });
            async move { Ok(json!({ "counts": counts, "revision": "r" })) }
        };
        assert_eq!(mail(&components, "f", &["a@b.test"]).await.unwrap(), 1);
    }
}
