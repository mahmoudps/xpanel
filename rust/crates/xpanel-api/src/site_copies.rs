//! Copies of sites (`/api/account/site-copies`): one site of an account copied to another of the
//! same account, with its files and its databases. The agent copies (`/accounts/<user>/site-copies`)
//! and answers a job. The databases of a copy are desired state, so they are created here before it
//! starts, reached by the same database users. What was made is on record until the job has ended:
//! when it says nothing was copied, the databases are purged and the site gets its settings back.
//!
//! A staging copy is remembered (`paths::AccountSetting::Staging`) with its live site and the pairs
//! of databases, so that it can be refreshed from the live site and pushed back to it.

use std::collections::BTreeSet;
use std::sync::{Mutex, MutexGuard, PoisonError};

use axum::http::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{Account, DomainKind, ErrorCode, Result, SiteType, XpanelError};
use xpanel_db::repos::jobs::{JobRecord, JobStatus};
use xpanel_state::paths::AccountSetting;
use xpanel_state::site_applications::DATA_ROOT;
use xpanel_state::{
    DatabaseGrant, Domain, DomainPatch, MutationOptions, PhpSettings, SiteOptions, StateStore,
    now_iso_utc,
};

use crate::AppState;
use crate::applications::{drop_made, taken_back};
use crate::routes::{ApiError, CallerContext};

const MAX_COPIES: usize = 100;

fn unchanged(code: ErrorCode, message: &str, reason: &str) -> XpanelError {
    let mut err = XpanelError::new(code, message);
    err.detail.insert("stateChanged".to_owned(), json!(false));
    err.detail.insert("reason".to_owned(), json!(reason));
    err
}

/// A database of one site and the other site's in its place.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Pair {
    pub from: String,
    pub to: String,
}

/// How a site is served.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Served {
    site_type: SiteType,
    php: PhpSettings,
    index_files: Option<Vec<String>>,
    site: Option<SiteOptions>,
}

impl Served {
    fn of(domain: &Domain) -> Self {
        Self {
            site_type: domain.site_type,
            php: domain.php.clone(),
            index_files: domain.index_files.clone(),
            site: domain.site.clone(),
        }
    }

    fn patch(self) -> DomainPatch {
        DomainPatch {
            site_type: Some(self.site_type),
            php: Some(self.php),
            index_files: Some(self.index_files),
            site: Some(self.site),
            ..DomainPatch::default()
        }
    }
}

/// A copy whose end is not known yet, and what to take back when it says nothing was copied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Pending {
    job_id: Option<String>,
    /// From the staging copy to its live site.
    push: bool,
    /// The databases made for it.
    created: Vec<String>,
    /// How the site was served before its first copy.
    was: Option<Served>,
}

/// A copy: `source` is the live site and `target` the copy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Copy {
    pub target_id: String,
    pub source_id: String,
    pub databases: Vec<Pair>,
    pub created_at: String,
    pub created_by: String,
    /// The last copy between the two, in either direction.
    pub job_id: Option<String>,
    pub pushed_at: Option<String>,
    /// Refreshed and pushed later on; any other copy is on record only while `pending`.
    pub staging: bool,
    pub pending: Option<Pending>,
}

/// The copies whose two sites still exist.
fn load(store: &StateStore, aid: &str) -> Result<Vec<Copy>> {
    let saved: Vec<Value> = store
        .read_account_setting(aid, AccountSetting::Staging)?
        .unwrap_or_default();
    let ids: BTreeSet<String> = store
        .list_domains(Some(aid))?
        .into_iter()
        .map(|d| d.id)
        .collect();
    Ok(saved
        .into_iter()
        .filter_map(|copy| serde_json::from_value::<Copy>(copy).ok())
        .filter(|c| ids.contains(&c.target_id) && ids.contains(&c.source_id))
        .collect())
}

/// Each change reads the whole list and writes it back: two at once would undo one of them.
fn one_at_a_time() -> MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

fn save(store: &StateStore, aid: &str, copies: &[Copy]) -> Result<()> {
    store.write_account_setting(aid, AccountSetting::Staging, &copies)
}

/// Sites that can be copied: owned, served, and made of files. An application behind a port also has
/// a program that runs, which a copy of its files would not start.
fn sites(store: &StateStore, aid: &str) -> Result<Vec<Domain>> {
    let mut sites: Vec<Domain> = store
        .list_domains(Some(aid))?
        .into_iter()
        .filter(|d| {
            d.kind != DomainKind::Alias
                && d.redirect.is_none()
                && !d.suspended
                && matches!(d.site_type, SiteType::Php | SiteType::Static)
        })
        .collect();
    sites.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(sites)
}

/// The sites of the account and its copies.
pub(crate) fn list(store: &StateStore, aid: &str) -> Result<Value> {
    let sites: Vec<Value> = sites(store, aid)?
        .iter()
        .map(|d| json!({ "id": d.id, "name": d.name, "kind": d.kind }))
        .collect();
    Ok(json!({ "sites": sites, "copies": load(store, aid)? }))
}

fn text<'a>(params: &'a Value, key: &str) -> Result<&'a str> {
    params[key]
        .as_str()
        .ok_or_else(|| XpanelError::new(ErrorCode::Validation, format!("{key} is required")))
}

/// A name for the copy's database that no database of the account has: `ann_stagingshopexample`.
fn database_name(username: &str, site: &str, taken: &BTreeSet<String>) -> String {
    let word: String = site
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(24)
        .collect();
    let first = format!("{username}_{word}");
    std::iter::once(first.clone())
        .chain((2..).map(|n| format!("{first}{n}")))
        .find(|name| !taken.contains(name))
        .unwrap_or(first)
}

/// `databases.site_copy`: a database for each one named in `names` that the copy has none for yet,
/// open to the same users with the same rights. All of them are created, or none. The copy is on
/// record from here on.
pub(crate) fn prepare(
    store: &StateStore,
    actor: &str,
    params: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    let _one = one_at_a_time();
    let aid = text(params, "accountId")?;
    let (source, target) = (text(params, "sourceId")?, text(params, "targetId")?);
    let names: Vec<String> = serde_json::from_value(params["names"].clone())
        .map_err(|_| XpanelError::new(ErrorCode::Validation, "names is required"))?;
    let account = store
        .get_account_by_id(aid)?
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
    let sites = sites(store, aid)?;
    let site = |id: &str| sites.iter().find(|d| d.id == id);
    let (Some(live), Some(copy)) = (site(source), site(target)) else {
        return Err(unchanged(
            ErrorCode::NotFound,
            "the domain is not an active site of this account",
            "site_not_found",
        ));
    };
    let mut copies = load(store, aid)?;
    let first = params["first"] == true;
    let known = copies.iter().find(|c| c.target_id == target).cloned();
    if first && known.as_ref().is_some_and(|c| c.staging) {
        return Err(unchanged(
            ErrorCode::Conflict,
            "this site is a staging copy already; refresh it instead",
            "copy_exists",
        ));
    }
    if first && copies.len() >= MAX_COPIES {
        return Err(unchanged(
            ErrorCode::LimitExceeded,
            "the account has too many staging copies",
            "too_many_copies",
        ));
    }
    let all = store.list_databases(Some(aid))?;
    let mut pairs: Vec<Pair> = known
        .as_ref()
        .map(|c| c.databases.clone())
        .unwrap_or_default();
    pairs.retain(|p| names.contains(&p.from) && all.iter().any(|d| d.name == p.to));
    let mut taken: BTreeSet<String> = all.iter().map(|d| d.name.clone()).collect();
    let mut created: Vec<(String, String)> = Vec::new();
    let missing: Vec<&String> = names
        .iter()
        .filter(|n| !pairs.iter().any(|p| p.from == **n))
        .collect();
    let mut create = |name: &str| -> Result<()> {
        let from = all
            .iter()
            .find(|d| d.name == name && d.trashed_at.is_none())
            .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "database not found"))?;
        let to = database_name(&account.username, &copy.name, &taken);
        let new = store.create_database(aid, &to, opts)?;
        taken.insert(to.clone());
        created.push((new.id.clone(), to.clone()));
        for user in store.list_stored_database_users(Some(aid))? {
            let Some(right) = user.grants.iter().find(|g| g.database_id == from.id) else {
                continue;
            };
            let mut grants = user.grants.clone();
            grants.push(DatabaseGrant {
                database_id: new.id.clone(),
                privileges: right.privileges.clone(),
            });
            store.set_database_user_grants(&user.id, grants, opts)?;
        }
        pairs.push(Pair {
            from: name.to_owned(),
            to,
        });
        Ok(())
    };
    let mut done = missing.into_iter().try_for_each(|name| create(name));
    if first && done.is_ok() {
        // The copy runs as its source does: the same PHP, first pages and public folder.
        done = store
            .update_domain(target, &Served::of(live).patch(), opts)
            .map(|_| ());
    }
    if let Err(e) = done {
        for (id, _) in &created {
            store.delete_database(id, opts)?;
        }
        return Err(e);
    }
    let pending = Pending {
        job_id: None,
        push: false,
        created: created.into_iter().map(|(_, name)| name).collect(),
        was: first.then(|| Served::of(copy)),
    };
    copies.retain(|c| c.target_id != target);
    copies.push(Copy {
        databases: pairs.clone(),
        pending: Some(pending),
        ..known.filter(|c| c.staging).unwrap_or_else(|| Copy {
            target_id: target.to_owned(),
            source_id: source.to_owned(),
            databases: Vec::new(),
            created_at: now_iso_utc(),
            created_by: actor.to_owned(),
            job_id: None,
            pushed_at: None,
            staging: params["staging"] == true,
            pending: None,
        })
    });
    save(store, aid, &copies)?;
    Ok(json!({ "databases": pairs }))
}

/// `site_copies.record`: the job of a copy that started.
pub(crate) fn record(store: &StateStore, params: &Value) -> Result<Value> {
    let _one = one_at_a_time();
    let (aid, target) = (text(params, "accountId")?, text(params, "targetId")?);
    let job_id = Some(text(params, "jobId")?.to_owned());
    let mut copies = load(store, aid)?;
    if let Some(copy) = copies.iter_mut().find(|c| c.target_id == target) {
        copy.job_id.clone_from(&job_id);
        copy.pending = if params["push"] == true {
            Some(Pending {
                job_id,
                push: true,
                created: Vec::new(),
                was: None,
            })
        } else {
            copy.pending.take().map(|p| Pending { job_id, ..p })
        };
    }
    save(store, aid, &copies)?;
    Ok(json!({ "saved": true }))
}

/// `databases.site_copy_settle`: how the copy with `jobId` ended, or that it never started. When
/// nothing was copied, what was made for it goes.
pub(crate) fn settled(store: &StateStore, params: &Value, opts: &MutationOptions) -> Result<Value> {
    let _one = one_at_a_time();
    let (aid, target) = (text(params, "accountId")?, text(params, "targetId")?);
    let mut copies = load(store, aid)?;
    let ended = |p: &Pending| p.job_id.as_deref() == params["jobId"].as_str();
    let Some(at) = copies
        .iter()
        .position(|c| c.target_id == target && c.pending.as_ref().is_some_and(ended))
    else {
        return Ok(json!({ "settled": false }));
    };
    let mut keep = copies[at].staging;
    if let Some(pending) = copies[at].pending.take() {
        if params["succeeded"] == true && pending.push {
            copies[at].pushed_at = Some(now_iso_utc());
        }
        if params["unchanged"] == true {
            for db in store.list_databases(Some(aid))? {
                if pending.created.contains(&db.name) {
                    store.delete_database(&db.id, opts)?;
                }
            }
            if let Some(was) = pending.was {
                store.update_domain(target, &was.patch(), opts)?;
                keep = false;
            }
        }
    }
    if !keep {
        copies.remove(at);
    }
    save(store, aid, &copies)?;
    Ok(json!({ "settled": true }))
}

/// `databases.site_copy_delete`: removes a staging copy: its domain, and its databases to the
/// trash. Answers the folder of its files, unless another site has files in it.
pub(crate) fn delete(store: &StateStore, params: &Value, opts: &MutationOptions) -> Result<Value> {
    let _one = one_at_a_time();
    let (aid, target) = (text(params, "accountId")?, text(params, "targetId")?);
    let mut copies = load(store, aid)?;
    let Some(at) = (copies.iter()).position(|c| c.target_id == target && c.staging) else {
        return Err(unchanged(
            ErrorCode::NotFound,
            "staging copy not found",
            "copy_not_found",
        ));
    };
    let copy = copies.remove(at);
    let account = store
        .get_account_by_id(aid)?
        .ok_or_else(|| XpanelError::new(ErrorCode::NotFound, "account not found"))?;
    let domains = store.list_domains(Some(aid))?;
    let root = domains
        .iter()
        .find(|d| d.id == target)
        .map(|d| (d.name.clone(), d.doc_root.trim_end_matches('/').to_owned()));
    let (name, root) = root.unwrap_or_default();
    // First, since it is refused while other names depend on this one.
    store.delete_domain(target, opts)?;
    for db in store.list_databases(Some(aid))? {
        // A database another site was pointed to by hand is not seen here; the trash gives it back.
        if copy.databases.iter().any(|p| p.to == db.name) && db.trashed_at.is_none() {
            store.set_database_trashed(&db.id, Some(now_iso_utc()), opts)?;
        }
    }
    save(store, aid, &copies)?;
    let shared = domains
        .iter()
        .filter(|d| d.id != target && d.kind != DomainKind::Alias)
        .any(|d| {
            let other = d.doc_root.trim_end_matches('/');
            other == root || other.starts_with(&format!("{root}/"))
        });
    let folder = root
        .strip_prefix(&format!("{}/", account.home))
        .filter(|f| !f.is_empty() && !shared);
    Ok(json!({ "name": name, "folder": folder }))
}

type Answer<T> = std::result::Result<T, ApiError>;

/// What is copied where.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Task {
    /// To an empty site; `staging` remembers it as a copy of its source.
    New { staging: bool },
    /// The live site over its staging copy.
    Refresh,
    /// The staging copy over its live site.
    Push { databases: bool, clean: bool },
}

/// What a copy of the site takes with it, as the agent finds it.
pub(crate) async fn look(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
    id: &str,
) -> Answer<Value> {
    let path = format!("/accounts/{}/site-copies/{id}", account.username);
    state
        .forward_agent_json(Some(caller), Method::GET, &path, None)
        .await
}

/// The staging copy `target` of the account.
pub(crate) async fn find(state: &AppState, account: &Account, target: &str) -> Answer<Copy> {
    let saved = state
        .store_read("site_copies.list", json!({ "accountId": account.id }))
        .await?;
    let copies: Vec<Copy> = serde_json::from_value(saved["copies"].clone()).unwrap_or_default();
    copies
        .into_iter()
        .find(|c| c.target_id == target && c.staging)
        .ok_or_else(|| {
            ApiError::from_xpanel(unchanged(
                ErrorCode::NotFound,
                "staging copy not found",
                "copy_not_found",
            ))
        })
}

/// Refuses while a copy to or from the staging site `target` is running.
async fn check_free(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
    target: &str,
) -> Answer<()> {
    for copy in settle_ended(state, caller, account).await? {
        if copy.target_id == target
            && let Some(job) = copy.pending.and_then(|p| p.job_id)
            && let Some(row) = crate::applications::read_job(state, &job).await
            && matches!(row.status, JobStatus::Queued | JobStatus::Running)
        {
            return Err(ApiError::from_xpanel(unchanged(
                ErrorCode::Conflict,
                "a copy of this site is running; wait until it ends",
                "copy_running",
            )));
        }
    }
    Ok(())
}

/// What `databases.site_copy_settle` gets for a copy that did not start.
fn never(account: &Account, target: &str) -> Value {
    json!({ "accountId": account.id, "targetId": target, "jobId": null, "succeeded": false,
        "unchanged": true })
}

/// Drops the databases made for a copy that did not happen. Its record must still wait for `job`:
/// `databases.site_copy_settle` leaves any other alone too.
async fn drop_created(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
    (target, job): (&str, Option<&str>),
) {
    let of = json!({ "accountId": account.id });
    let Ok(saved) = state.store_read("site_copies.list", of).await else {
        return;
    };
    let copies: Vec<Copy> = serde_json::from_value(saved["copies"].clone()).unwrap_or_default();
    let waits = (copies.into_iter().filter(|c| c.target_id == target))
        .filter_map(|c| c.pending)
        .find(|p| p.job_id.as_deref() == job);
    if let Some(pending) = waits {
        drop_made(state, caller, account, &pending.created, &[]).await;
    }
}

/// Starts a copy and answers its job. `source` is always the live site and `target` the copy.
pub(crate) async fn start(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
    (source, target): (&str, &str),
    task: Task,
) -> Answer<Value> {
    check_free(state, caller, account, target).await?;
    let first = matches!(task, Task::New { .. });
    let pairs: Vec<Pair> = if let Task::Push { .. } = task {
        find(state, account, target).await?.databases
    } else {
        let found = look(state, caller, account, source).await?;
        let used = found["databases"].as_array().cloned().unwrap_or_default();
        if used.iter().any(|d| d["engine"] != "mariadb") {
            return Err(ApiError::from_xpanel(unchanged(
                ErrorCode::PreconditionFailed,
                "this site uses a PostgreSQL database, and only MariaDB databases can be copied",
                "copy_engine",
            )));
        }
        let names: Vec<&Value> = used.iter().map(|d| &d["name"]).collect();
        let made = state
            .store_mutate(
                caller,
                "databases.site_copy",
                json!({
                    "accountId": account.id, "sourceId": source, "targetId": target,
                    "names": names, "first": first,
                    "staging": task == (Task::New { staging: true }),
                }),
            )
            .await;
        let made = match made {
            Ok(made) => made,
            Err(e) => {
                let op = "databases.site_copy_settle";
                drop_created(state, caller, account, (target, None)).await;
                return Err(taken_back(state, caller, op, never(account, target), e).await);
            }
        };
        serde_json::from_value(made["databases"].clone()).unwrap_or_default()
    };

    let (from, to, databases, with_databases, clean) = match task {
        Task::Push { databases, clean } => {
            let back = |p: &Pair| Pair {
                from: p.to.clone(),
                to: p.from.clone(),
            };
            let back: Vec<Pair> = pairs.iter().map(back).collect();
            (target, source, back, databases, clean)
        }
        _ => (source, target, pairs, true, !first),
    };
    let request = json!({
        "sourceId": from,
        "targetId": to,
        "databases": databases,
        "withDatabases": with_databases,
        "replace": !first,
        "clean": clean,
        "staging": matches!(task, Task::New { staging: true } | Task::Refresh),
    });
    let path = format!("/accounts/{}/site-copies", account.username);
    let reply = match state
        .forward_agent_json(Some(caller), Method::POST, &path, Some(request))
        .await
    {
        Ok(reply) => reply,
        Err(e) => {
            // An answer that never came may still have started the copy: what was made for it stays.
            if e.detail.get("stateChanged") == Some(&json!(false)) {
                let (op, never) = ("databases.site_copy_settle", never(account, target));
                drop_created(state, caller, account, (target, None)).await;
                if let Err(e) = state.store_mutate(caller, op, never).await {
                    tracing::warn!(target, error = %e.message, "a site copy that did not start was not taken back");
                }
            }
            return Err(e);
        }
    };
    let job = reply["job"]["id"].as_str().unwrap_or_default().to_owned();
    let push = matches!(task, Task::Push { .. });
    let started = json!({ "accountId": account.id, "targetId": target, "jobId": job,
        "push": push });
    state
        .store_mutate(caller, "site_copies.record", started)
        .await?;
    let (state, caller) = (state.clone(), caller.clone());
    let (account, target) = (account.clone(), target.to_owned());
    tokio::spawn(async move {
        if let Some(row) = crate::applications::ended_job(&state, &job).await {
            settle(&state, &caller, &account, &target, &row).await;
        }
    });
    Ok(reply)
}

/// Finishes a copy whose job has ended.
async fn settle(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
    target: &str,
    row: &JobRecord,
) {
    let succeeded = row.status == JobStatus::Succeeded;
    let unchanged =
        (row.detail.get("failure")).is_some_and(|f| f["detail"]["stateChanged"] == false);
    let unchanged = !succeeded && unchanged;
    if unchanged {
        drop_created(state, caller, account, (target, Some(&row.id))).await;
    }
    let params = json!({ "accountId": account.id, "targetId": target, "jobId": row.id,
        "succeeded": succeeded, "unchanged": unchanged });
    if let Err(e) = state
        .store_mutate(caller, "databases.site_copy_settle", params)
        .await
    {
        tracing::warn!(job = %row.id, error = %e.message, "a site copy was not settled");
    }
}

/// The copies on record, once those that ended while nobody waited, such as over a restart of the
/// panel, are finished.
async fn settle_ended(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
) -> Answer<Vec<Copy>> {
    let read = async || {
        state
            .store_read("site_copies.list", json!({ "accountId": account.id }))
            .await
            .map(|saved| serde_json::from_value(saved["copies"].clone()).unwrap_or_default())
    };
    let copies: Vec<Copy> = read().await?;
    let mut late = false;
    for copy in &copies {
        let Some(job) = copy.pending.as_ref().and_then(|p| p.job_id.as_deref()) else {
            continue;
        };
        if let Some(row) = crate::applications::read_job(state, job).await
            && !matches!(row.status, JobStatus::Queued | JobStatus::Running)
        {
            settle(state, caller, account, &copy.target_id, &row).await;
            late = true;
        }
    }
    if late { read().await } else { Ok(copies) }
}

/// The account's sites and staging copies, each with how its last copy stands.
pub(crate) async fn view(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
) -> Answer<Value> {
    settle_ended(state, caller, account).await?;
    let mut saved = state
        .store_read("site_copies.list", json!({ "accountId": account.id }))
        .await?;
    if let Some(copies) = saved["copies"].as_array_mut() {
        copies.retain(|c| c["staging"] == true);
        for copy in copies {
            let row = match copy["jobId"].as_str() {
                Some(job) => crate::applications::read_job(state, job).await,
                None => None,
            };
            copy["jobStatus"] = json!(row.map(|row| row.status.as_str()));
            if let Some(copy) = copy.as_object_mut() {
                copy.remove("staging");
                copy.remove("pending");
            }
        }
    }
    Ok(saved)
}

/// The folders of a deleted copy that go with it: that of the site, and of what lies outside it
/// only those that have the copy's own name, for a folder both sites use stays.
fn own_folders(home: &str, name: &str, site: Option<&str>, data: &[Value]) -> Vec<String> {
    let of_applications = format!("{DATA_ROOT}/{name}");
    let data = data.iter().filter_map(|folder| {
        let folder = folder.as_str()?.strip_prefix(&format!("{home}/"))?;
        if folder.starts_with(&format!("{of_applications}/")) {
            Some(of_applications.clone())
        } else {
            let own = folder.ends_with(&format!("-{name}"));
            own.then(|| folder.to_owned())
        }
    });
    let mut all: Vec<String> = site.map(str::to_owned).into_iter().chain(data).collect();
    all.sort();
    all.dedup();
    all
}

/// Removes a staging copy: its domain, its databases and its files, the last two to the trash.
pub(crate) async fn remove(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
    target: &str,
) -> Answer<Value> {
    check_free(state, caller, account, target).await?;
    // While the site still names them. Without an answer the folders stay where they are.
    let found = look(state, caller, account, target).await.ok();
    let done = state
        .store_mutate(
            caller,
            "databases.site_copy_delete",
            json!({ "accountId": account.id, "targetId": target }),
        )
        .await?;
    let data = found.map_or(Value::Null, |mut f| f["dataFolders"].take());
    let folders = own_folders(
        &account.home,
        done["name"].as_str().unwrap_or_default(),
        done["folder"].as_str(),
        data.as_array().map_or(&[], Vec::as_slice),
    );
    // Folders that stayed are named in the answer, so that nobody takes them for removed.
    let mut kept = Vec::new();
    for folder in folders {
        let trashed = state
            .forward_agent_json(
                Some(caller),
                Method::POST,
                &format!("/accounts/{}/files", account.username),
                Some(json!({ "op": "trash", "path": folder })),
            )
            .await;
        if trashed.is_err() {
            kept.push(folder);
        }
    }
    Ok(json!({ "deleted": true, "keptFolders": kept }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_deleted_copy_takes_only_folders_of_its_own() {
        let data = [
            "/home/ann/application-data/copy.example/a1/data",
            "/home/ann/application-data/copy.example/a2/data",
            "/home/ann/moodledata-copy.example",
            "/home/ann/application-data/a1/data",
            "/home/ann/shared",
            "/home/bob/moodledata-copy.example",
        ]
        .map(Value::from);
        assert_eq!(
            own_folders("/home/ann", "copy.example", Some("copy.example"), &data),
            [
                "application-data/copy.example",
                "copy.example",
                "moodledata-copy.example"
            ]
        );
        assert!(own_folders("/home/ann", "copy.example", None, &[]).is_empty());
    }

    #[test]
    fn a_new_database_is_named_after_the_copy_and_never_after_another() {
        let mut taken = BTreeSet::new();
        let first = database_name("ann", "staging.shop-1.example", &taken);
        assert_eq!(first, "ann_stagingshop1example");
        taken.insert(first);
        assert_eq!(
            database_name("ann", "staging.shop-1.example", &taken),
            "ann_stagingshop1example2"
        );
        let long = database_name(&"a".repeat(16), &"b".repeat(200), &taken);
        assert!(xpanel_state::validate::assert_db_name_owned(&"a".repeat(16), &long).is_ok());
    }
}
