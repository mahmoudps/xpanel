//! Account Git repositories (cPanel Git Version Control). The saved state is the account's list of
//! repositories with their deployment releases and webhook (`AccountSetting::Git`);
//! the repositories themselves live in the account home and every host step runs in the agent,
//! as the account. A deployment webhook carries a per-repository token whose SHA-256 alone is
//! saved and compared in constant time; `server/git-webhooks/<id>.json` names the account of
//! each webhook id, so a call reads one account's list only.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use axum::http::Method;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use xpanel_core::{Account, AccountStatus, ErrorCode, Result, ShellAccess, XpanelError};
use xpanel_os::git::{https_host, is_commit_hash, is_git_branch, is_git_path};
use xpanel_state::paths::AccountSetting;
use xpanel_state::server_settings::revision_of;
use xpanel_state::{MutationOptions, StateStore, now_iso_utc};

use crate::AppState;
use crate::routes::{ApiError, CallerContext};

pub const FEATURE: &str = "git-version-control";
const MAX_REPOSITORIES: usize = 20;
const MAX_RELEASES: usize = 20;
const WEBHOOK_URL: &str = "/api/account/git/webhook/";
const WEBHOOK_INDEX: &str = "git-webhooks";
const WEBHOOK_TOKEN_HEADER: &str = "x-xpanel-token";
const WEBHOOK_WINDOW: Duration = Duration::from_secs(60);
/// Calls a minute of one webhook id, and of one client address.
const WEBHOOK_CALLS: usize = 30;
/// Calls a minute of all callers together; it also bounds the keys a window can hold.
const WEBHOOK_ALL_CALLS: usize = 300;
const WEBHOOK_KEYS: usize = 2 * WEBHOOK_ALL_CALLS + 1;

type CallTable = HashMap<String, Vec<Instant>>;

static WEBHOOK_CALLS_SEEN: LazyLock<Mutex<CallTable>> = LazyLock::new(Default::default);

type RunTable = HashMap<String, Arc<tokio::sync::Mutex<()>>>;

static WEBHOOK_RUNS: LazyLock<Mutex<RunTable>> = LazyLock::new(Default::default);

fn index_rel(webhook_id: &str) -> String {
    format!("{WEBHOOK_INDEX}/{webhook_id}.json")
}

fn err(code: ErrorCode, msg: impl Into<String>) -> XpanelError {
    XpanelError::new(code, msg)
}

fn sha256_hex(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

/// The account's saved repositories: `{"repositories": [{path, releases, webhook}]}`.
pub fn saved(store: &StateStore, account_id: &str) -> Result<Value> {
    Ok(store
        .read_account_setting::<Value>(account_id, AccountSetting::Git)?
        .filter(|v| v["repositories"].is_array())
        .unwrap_or_else(|| json!({ "repositories": [] })))
}

fn repositories(doc: &Value) -> &[Value] {
    doc["repositories"].as_array().map_or(&[], Vec::as_slice)
}

fn repository<'a>(doc: &'a Value, path: &str) -> Option<&'a Value> {
    repositories(doc).iter().find(|r| r["path"] == path)
}

/// Saves one change to the account's repositories: `register`, `remove`, `release` or
/// `webhook`, checked against `expectedRevision` when the body names one.
pub fn change(
    store: &StateStore,
    account_id: &str,
    op: &str,
    body: &Value,
    opts: &MutationOptions,
) -> Result<Value> {
    let mut doc = saved(store, account_id)?;
    if let Some(expected) = body.get("expectedRevision").and_then(Value::as_str)
        && expected != revision_of(&doc)
    {
        return Err(err(
            ErrorCode::Conflict,
            "repository list changed; read it again",
        ));
    }
    let path = body["path"].as_str().unwrap_or_default();
    if !is_git_path(path) {
        return Err(err(ErrorCode::Validation, "invalid repository path"));
    }
    let list = doc["repositories"].as_array_mut().ok_or_else(|| {
        err(
            ErrorCode::PreconditionFailed,
            "repository list is malformed",
        )
    })?;
    let index = list.iter().position(|r| r["path"] == path);
    let mut stale_hook = None;
    match (op, index) {
        ("register", None) if list.len() < MAX_REPOSITORIES => {
            list.push(json!({ "path": path, "releases": [], "webhook": null }));
        }
        ("register", None) => {
            return Err(err(
                ErrorCode::LimitExceeded,
                format!("at most {MAX_REPOSITORIES} repositories can be registered"),
            ));
        }
        ("register", Some(_)) => {
            return Err(err(ErrorCode::Conflict, "repository is already registered"));
        }
        ("remove", Some(i)) => {
            stale_hook = list.remove(i)["webhook"]["id"].as_str().map(str::to_owned);
        }
        ("release", Some(i)) => {
            let commit = body["commit"].as_str().unwrap_or_default();
            let kind = body["op"].as_str().unwrap_or_default();
            if !is_commit_hash(commit) || !matches!(kind, "deploy" | "rollback") {
                return Err(err(ErrorCode::Validation, "invalid release"));
            }
            let releases = list[i]["releases"].as_array().cloned().unwrap_or_default();
            let release = json!({ "commit": commit, "at": now_iso_utc(), "op": kind });
            list[i]["releases"] = std::iter::once(release)
                .chain(releases)
                .take(MAX_RELEASES)
                .collect();
        }
        ("webhook", Some(i)) => {
            let id = body["id"].as_str().unwrap_or_default();
            let hash = body["tokenHash"].as_str().unwrap_or_default();
            if id.len() != 16
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                || hash.len() != 64
            {
                return Err(err(ErrorCode::Validation, "invalid webhook"));
            }
            store
                .server_settings()
                .write_json(&index_rel(id), &json!({ "accountId": account_id }))?;
            stale_hook = list[i]["webhook"]["id"].as_str().map(str::to_owned);
            list[i]["webhook"] = json!({ "id": id, "tokenHash": hash, "updatedAt": now_iso_utc() });
        }
        (_, None) => return Err(err(ErrorCode::NotFound, "repository is not registered")),
        _ => return Err(err(ErrorCode::Validation, "unsupported repository change")),
    }
    let rel = store
        .account_setting_path(account_id, AccountSetting::Git)?
        .ok_or_else(|| err(ErrorCode::NotFound, "account not found"))?;
    store.write_json(&rel, &doc, 0o600, opts)?;
    if let Some(id) = stale_hook {
        store.server_settings().remove(&index_rel(&id))?;
    }
    saved(store, account_id)
}

/// The page view. `token` is set once, right after a webhook rotation.
fn view(doc: &Value, selected: Option<&Value>, native: bool, token: Option<&str>) -> Value {
    let paths: Vec<&Value> = repositories(doc).iter().map(|r| &r["path"]).collect();
    let mut out = json!({
        "revision": revision_of(doc),
        "repositories": paths,
        "selected": selected,
        "deployed": null,
        "nativeAvailable": native,
    });
    if let Some(repo) = selected
        .and_then(|s| s["path"].as_str())
        .and_then(|p| repository(doc, p))
    {
        let releases = repo["releases"].clone();
        out["deployed"] = releases.get(0).cloned().unwrap_or(Value::Null);
        out["releases"] = releases;
        let hook = &repo["webhook"];
        out["webhook"] = match hook["id"].as_str() {
            Some(id) => json!({
                "configured": true,
                "url": match token {
                    Some(t) => format!("{WEBHOOK_URL}{id}?token={t}"),
                    None => format!("{WEBHOOK_URL}{id}"),
                },
                "updatedAt": hook["updatedAt"],
            }),
            None => json!({ "configured": false, "url": null, "updatedAt": null }),
        };
    }
    out
}

fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::RngExt::fill(&mut rand::rng(), buf.as_mut_slice());
    hex::encode(buf)
}

/// `GET /api/account/git`: the saved repositories and whether git is installed.
pub async fn list(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
) -> std::result::Result<Value, ApiError> {
    let doc = saved(&state.store, &account.id).map_err(ApiError::from_xpanel)?;
    Ok(view(
        &doc,
        None,
        available(state, caller, account).await?,
        None,
    ))
}

/// Whether the host has git, as the agent sees it.
async fn available(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
) -> std::result::Result<bool, ApiError> {
    let host = state
        .forward_agent_json(
            Some(caller),
            Method::GET,
            &format!("/accounts/{}/git", account.username),
            None,
        )
        .await?;
    Ok(host["available"] == true)
}

/// The viewer reads only a registered repository: the query is decoded once, as the agent decodes
/// it, its `path` must be registered, and the agent gets the query re-encoded from the decoded
/// values, so both read the same fields. A field given twice is refused.
pub fn registered_view_query(
    state: &AppState,
    account: &Account,
    query: &str,
) -> std::result::Result<String, ApiError> {
    let doc = saved(&state.store, &account.id).map_err(ApiError::from_xpanel)?;
    let mut fields = std::collections::BTreeMap::new();
    for (k, v) in url::form_urlencoded::parse(query.as_bytes()) {
        if fields.insert(k, v).is_some() {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "a viewer field is given twice",
            ));
        }
    }
    if !fields
        .get("path")
        .is_some_and(|p| repository(&doc, p).is_some())
    {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "repository is not registered",
        ));
    }
    Ok(url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(&fields)
        .finish())
}

/// The exact fields of each operation of `POST /api/account/git`.
fn fields(op: &str) -> Option<&'static [&'static str]> {
    Some(match op {
        "inspect" => &["op", "path"],
        "init" => &["op", "path", "branch", "expectedRevision"],
        "clone" => &["op", "path", "url", "expectedRevision"],
        "remove" | "deploy" | "webhook-rotate" => &["op", "path", "expectedRevision"],
        "rollback" => &["op", "path", "targetCommit", "expectedRevision"],
        "checkout" => &["op", "path", "branch", "expectedHead", "expectedRevision"],
        "pull" => &["op", "path", "expectedHead", "expectedRevision"],
        _ => return None,
    })
}

/// `POST /api/account/git`: one repository operation. Host steps run in the agent and answer
/// with the repository read back; the saved list changes through `store_mutate`.
pub async fn operate(
    state: &AppState,
    caller: &CallerContext,
    account: &Account,
    body: Map<String, Value>,
) -> std::result::Result<Value, ApiError> {
    let bad = |msg: &str| ApiError::unchanged(ErrorCode::Validation, msg);
    let op = body.get("op").and_then(Value::as_str).unwrap_or_default();
    let keys = fields(op).ok_or_else(|| bad("unsupported Git operation"))?;
    let text = |k: &str| body.get(k).and_then(Value::as_str).unwrap_or_default();
    let path = text("path");
    if body.len() != keys.len() || keys.iter().any(|k| !body.contains_key(*k)) || !is_git_path(path)
    {
        return Err(bad("invalid Git request fields or repository path"));
    }
    let doc = saved(&state.store, &account.id).map_err(ApiError::from_xpanel)?;
    if op != "inspect" && text("expectedRevision") != revision_of(&doc) {
        return Err(ApiError::unchanged(
            ErrorCode::Conflict,
            "repository list changed; read it again",
        ));
    }
    let registered = repository(&doc, path);
    let creating = matches!(op, "init" | "clone");
    if creating && registered.is_some() {
        return Err(ApiError::unchanged(
            ErrorCode::Conflict,
            "choose a directory that is not registered",
        ));
    }
    if creating && repositories(&doc).len() >= MAX_REPOSITORIES {
        return Err(ApiError::unchanged(
            ErrorCode::LimitExceeded,
            format!("at most {MAX_REPOSITORIES} repositories can be registered"),
        ));
    }
    if !creating && registered.is_none() {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "repository is not registered",
        ));
    }
    let (branch, head, target) = (text("branch"), text("expectedHead"), text("targetCommit"));
    if matches!(op, "init" | "checkout") && !is_git_branch(branch) {
        return Err(bad("invalid branch name"));
    }
    if op == "clone" && https_host(text("url")).is_none() {
        return Err(bad(
            "use a public HTTPS repository URL without credentials, port, query or fragment",
        ));
    }
    if matches!(op, "checkout" | "pull") && !is_commit_hash(head) {
        return Err(bad("a current commit is required"));
    }
    if op == "rollback"
        && !registered.is_some_and(|r| {
            r["releases"]
                .as_array()
                .is_some_and(|l| l.iter().any(|x| x["commit"] == target))
        })
    {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "the selected deployment release was not recorded for this repository",
        ));
    }

    let mutate = |change: &'static str, mut fields: Value| {
        fields["path"] = json!(path);
        let params = json!({ "accountId": account.id, "body": fields });
        async move {
            let op = format!("account.git.{change}");
            state.store_mutate(caller, &op, params).await
        }
    };
    let expected = json!({ "expectedRevision": text("expectedRevision") });
    if op == "remove" {
        let doc = mutate("remove", expected).await?;
        return Ok(view(
            &doc,
            None,
            available(state, caller, account).await?,
            None,
        ));
    }
    let host_request = match op {
        "init" => json!({ "op": op, "path": path, "branch": branch }),
        "clone" => json!({ "op": op, "path": path, "url": text("url") }),
        "checkout" => json!({ "op": op, "path": path, "branch": branch, "expectedHead": head }),
        "pull" => json!({ "op": op, "path": path, "expectedHead": head }),
        "deploy" => json!({ "op": "deploy", "path": path }),
        "rollback" => json!({ "op": "deploy", "path": path, "targetCommit": target }),
        _ => json!({ "op": "inspect", "path": path }),
    };
    let host = state
        .forward_agent_json(
            Some(caller),
            Method::POST,
            &format!("/accounts/{}/git", account.username),
            Some(host_request),
        )
        .await?;
    let selected = host
        .get("selected")
        .filter(|s| s["path"] == path)
        .ok_or_else(|| {
            ApiError::unchanged(
                ErrorCode::ServiceUnavailable,
                "the repository was not read back; review it before retrying",
            )
        })?;
    let (doc, token) = match op {
        "init" | "clone" => (mutate("register", expected).await?, None),
        "deploy" | "rollback" => {
            let commit = host["deployed"]["commit"].clone();
            if op == "rollback" && commit != target {
                return Err(ApiError::unchanged(
                    ErrorCode::ServiceUnavailable,
                    "the rollback did not report the selected release; review the site",
                ));
            }
            let fields = json!({ "commit": commit, "op": op });
            (mutate("release", fields).await?, None)
        }
        "webhook-rotate" => {
            let token = random_hex(24);
            let fields = json!({
                "expectedRevision": text("expectedRevision"),
                "id": random_hex(8),
                "tokenHash": sha256_hex(&token),
            });
            (mutate("webhook", fields).await?, Some(token))
        }
        _ => (doc, None),
    };
    Ok(view(&doc, Some(selected), true, token.as_deref()))
}

/// Admits one webhook call before any lookup: at most 300 a minute from all callers together, 30
/// from one client address and 30 for one webhook id. The table keeps only the last minute's
/// keys, which the overall limit bounds; a full table refuses.
fn admit(seen: &mut CallTable, now: Instant, webhook_id: &str, client: Option<&str>) -> bool {
    let keys = [
        Some(("*".to_owned(), WEBHOOK_ALL_CALLS)),
        client.map(|ip| (format!("ip:{ip}"), WEBHOOK_CALLS)),
        Some((format!("id:{webhook_id}"), WEBHOOK_CALLS)),
    ];
    let keys: Vec<(String, usize)> = keys.into_iter().flatten().collect();
    seen.retain(|_, calls| {
        calls.retain(|t| now.duration_since(*t) < WEBHOOK_WINDOW);
        !calls.is_empty()
    });
    let fresh = keys.iter().filter(|(k, _)| !seen.contains_key(k)).count();
    if seen.len() + fresh > WEBHOOK_KEYS
        || keys
            .iter()
            .any(|(k, limit)| seen.get(k).is_some_and(|c| c.len() >= *limit))
    {
        return false;
    }
    for (key, _) in keys {
        seen.entry(key).or_default().push(now);
    }
    true
}

/// The account and repository whose webhook is `webhook_id` with `token`, when the account may
/// still deploy. The index names the account; its saved list must still hold the id.
fn webhook_target(
    store: &StateStore,
    webhook_id: &str,
    token: &str,
) -> Result<Option<(Account, String)>> {
    let Some(account_id) = store
        .server_settings()
        .read_value_if_exists(&index_rel(webhook_id))?
        .and_then(|v| v["accountId"].as_str().map(str::to_owned))
    else {
        return Ok(None);
    };
    let doc = saved(store, &account_id)?;
    let Some(repo) = repositories(&doc)
        .iter()
        .find(|r| r["webhook"]["id"] == webhook_id)
    else {
        return Ok(None);
    };
    let expected = repo["webhook"]["tokenHash"].as_str().unwrap_or_default();
    if !crate::csrf::constant_time_eq(sha256_hex(token).as_bytes(), expected.as_bytes()) {
        return Ok(None);
    }
    let Some(account) = store.get_account_by_id(&account_id)? else {
        return Ok(None);
    };
    let account: Account = account.into();
    let enabled = store
        .get_plan(&account.plan_id)?
        .map(|p| store.get_feature_list(&p.feature_list_id))
        .transpose()?
        .flatten()
        .is_some_and(|f| !f.disabled.iter().any(|d| d == FEATURE));
    if account.status != AccountStatus::Active || account.shell == ShellAccess::None || !enabled {
        return Ok(None);
    }
    Ok(Some((
        account,
        repo["path"].as_str().unwrap_or_default().to_owned(),
    )))
}

/// The webhook token: the `X-Xpanel-Token` header, or the `token` of the URL the panel shows (the
/// panel's nginx keeps no access log of webhook calls).
fn webhook_token(headers: &axum::http::HeaderMap, query: &str) -> Option<String> {
    let header = headers
        .get(WEBHOOK_TOKEN_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let query = || {
        url::form_urlencoded::parse(query.as_bytes())
            .find(|(k, _)| k == "token")
            .map(|(_, v)| v.into_owned())
    };
    header
        .or_else(query)
        .filter(|t| t.len() == 48 && t.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The turn of one more run of `webhook_id`: a pull never moves the files under running deployment
/// tasks. `None` when a run already waits, which pulls after this call and so takes its push too.
fn turn(runs: &mut RunTable, webhook_id: &str) -> Option<Arc<tokio::sync::Mutex<()>>> {
    runs.retain(|_, run| Arc::strong_count(run) > 1);
    let run = runs.entry(webhook_id.to_owned()).or_default();
    // The table's own reference, the run in its turn and the one that waits.
    (Arc::strong_count(run) < 3).then(|| run.clone())
}

async fn find_target(
    state: &AppState,
    webhook_id: &str,
    token: &str,
) -> std::result::Result<Option<(Account, String)>, ApiError> {
    let (store, id, token) = (state.store.clone(), webhook_id.to_owned(), token.to_owned());
    tokio::task::spawn_blocking(move || webhook_target(&store, &id, &token))
        .await
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "webhook lookup failed"))?
        .map_err(ApiError::from_xpanel)
}

fn forbidden() -> ApiError {
    ApiError::unchanged(ErrorCode::Forbidden, "forbidden")
}

/// `POST /api/account/git/webhook/<id>` with the token in `X-Xpanel-Token` or `?token=`: pulls the
/// repository's branch as the Pull button does, deploys it as the account and records the outcome.
pub async fn webhook(
    state: &AppState,
    webhook_id: &str,
    headers: &axum::http::HeaderMap,
    query: &str,
) -> std::result::Result<Value, ApiError> {
    let client = state.extract_client_ip(headers);
    let admitted = {
        let mut seen = WEBHOOK_CALLS_SEEN.lock().unwrap_or_else(|p| p.into_inner());
        admit(&mut seen, Instant::now(), webhook_id, client.as_deref())
    };
    if !admitted {
        return Err(ApiError::unchanged(
            ErrorCode::LimitExceeded,
            "too many webhook calls; try again in a minute",
        ));
    }
    let token = webhook_token(headers, query).ok_or_else(forbidden)?;
    let Some((_, path)) = find_target(state, webhook_id, &token).await? else {
        let denied = xpanel_core::AuditOutcome::Denied;
        audit(state, "anonymous", webhook_id, BTreeMap::new(), denied).await;
        return Err(forbidden());
    };
    let turn = {
        let mut runs = WEBHOOK_RUNS.lock().unwrap_or_else(|p| p.into_inner());
        turn(&mut runs, webhook_id)
    };
    let Some(turn) = turn else {
        return Ok(json!({ "ok": true, "path": path, "deployed": null, "waiting": true }));
    };
    // A sender hangs up after seconds (GitHub after ten): the run goes on to its end and its record.
    let (state, id) = (state.clone(), webhook_id.to_owned());
    tokio::spawn(async move {
        let _turn = turn.lock_owned().await;
        run_webhook(&state, &id, &token).await
    })
    .await
    .map_err(|_| ApiError::new(ErrorCode::ServiceUnavailable, "webhook worker failed"))?
}

/// One run of a webhook in its turn. The target is read again: the account may have been suspended
/// or the token rotated while the run waited.
async fn run_webhook(
    state: &AppState,
    webhook_id: &str,
    token: &str,
) -> std::result::Result<Value, ApiError> {
    let (account, path) = find_target(state, webhook_id, token)
        .await?
        .ok_or_else(forbidden)?;
    let mut detail = BTreeMap::from([("path".to_owned(), json!(path))]);
    let res = pull_and_deploy(state, &account, &path, &mut detail).await;
    let outcome = crate::audit_outcome(&res, &mut detail);
    audit(state, &account.username, webhook_id, detail, outcome).await;
    let commit = res?;
    Ok(json!({ "ok": true, "path": path, "deployed": { "commit": commit, "op": "deploy" } }))
}

/// Brings the repository to its remote's branch, runs its deployment tasks and saves the release.
/// `detail` keeps the commit the repository was brought to, also when its deployment fails.
async fn pull_and_deploy(
    state: &AppState,
    account: &Account,
    path: &str,
    detail: &mut BTreeMap<String, Value>,
) -> std::result::Result<Value, ApiError> {
    let host = format!("/accounts/{}/git", account.username);
    let ask = |body: Value| state.forward_agent_json(None, Method::POST, &host, Some(body));
    let before = ask(json!({ "op": "inspect", "path": path })).await?;
    // A repository made here has no remote to pull from: its own HEAD is deployed.
    if before["selected"]["remote"].is_string() {
        let head = &before["selected"]["head"];
        let pulled = ask(json!({ "op": "pull", "path": path, "expectedHead": head })).await?;
        detail.insert("commit".to_owned(), pulled["selected"]["head"].clone());
    }
    let done = ask(json!({ "op": "deploy", "path": path })).await?;
    let commit = done["deployed"]["commit"].clone();
    detail.insert("commit".to_owned(), commit.clone());
    let (store, aid) = (state.store.clone(), account.id.clone());
    let fields = json!({ "path": path, "commit": commit, "op": "deploy" });
    tokio::task::spawn_blocking(move || {
        change(
            &store,
            &aid,
            "release",
            &fields,
            &MutationOptions::default(),
        )
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "release record failed"))?
    .map_err(ApiError::from_xpanel)?;
    Ok(commit)
}

async fn audit(
    state: &AppState,
    actor: &str,
    webhook_id: &str,
    detail: BTreeMap<String, Value>,
    outcome: xpanel_core::AuditOutcome,
) {
    let _ = state
        .emit_audit(
            xpanel_db::NewAuditEntry {
                actor: actor.to_owned(),
                action: "git.repo.deployed".to_owned(),
                target: format!("git-webhook:{webhook_id}"),
                detail,
                outcome,
                principal_id: None,
                ip: None,
            },
            None,
        )
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn webhook_calls_are_limited_before_any_lookup_and_the_table_stays_bounded() {
        let mut seen = CallTable::new();
        let now = Instant::now();
        // One id: 30 a minute, whatever the address.
        for i in 0..WEBHOOK_CALLS {
            assert!(admit(&mut seen, now, "a", Some(&format!("198.51.100.{i}"))));
        }
        assert!(!admit(&mut seen, now, "a", Some("203.0.113.1")));
        // One address: 30 a minute, whatever the id.
        for i in 0..WEBHOOK_CALLS {
            assert!(admit(&mut seen, now, &format!("r{i}"), Some("192.0.2.1")));
        }
        assert!(!admit(&mut seen, now, "fresh", Some("192.0.2.1")));
        // Random ids from random addresses stop at the overall limit.
        let mut admitted = 2 * WEBHOOK_CALLS;
        for i in 0..2 * WEBHOOK_ALL_CALLS {
            if admit(
                &mut seen,
                now,
                &format!("x{i}"),
                Some(&format!("10.0.{}.{}", i / 256, i % 256)),
            ) {
                admitted += 1;
            }
        }
        assert_eq!(admitted, WEBHOOK_ALL_CALLS);
        assert!(seen.len() <= WEBHOOK_KEYS);
        // A minute later the window is empty again and the old keys are gone.
        let later = now + WEBHOOK_WINDOW;
        assert!(admit(&mut seen, later, "a", None));
        assert_eq!(seen.len(), 2);
    }

    #[test]
    fn a_webhook_has_one_run_in_its_turn_and_one_that_waits() {
        let mut runs = RunTable::new();
        let running = turn(&mut runs, "a").unwrap();
        let waiting = turn(&mut runs, "a").unwrap();
        assert!(Arc::ptr_eq(&running, &waiting));
        assert!(turn(&mut runs, "a").is_none());
        // Another webhook has its own turn.
        let other = turn(&mut runs, "b").unwrap();
        assert!(!Arc::ptr_eq(&running, &other));
        drop(running);
        assert!(turn(&mut runs, "a").is_some());
        drop((waiting, other));
        assert!(turn(&mut runs, "c").is_some());
        assert_eq!(runs.len(), 1, "a webhook without a run is forgotten");
    }

    #[test]
    fn the_token_comes_from_the_header_or_the_shown_url() {
        let token = "ab".repeat(24);
        let mut headers = axum::http::HeaderMap::new();
        assert_eq!(
            webhook_token(&headers, &format!("token={token}")),
            Some(token.clone())
        );
        assert_eq!(webhook_token(&headers, "token=short"), None);
        headers.insert(WEBHOOK_TOKEN_HEADER, token.parse().unwrap());
        assert_eq!(webhook_token(&headers, ""), Some(token));
    }
}
