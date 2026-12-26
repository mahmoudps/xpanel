//! Staging copies of a domain's document root (`~/staging/<domain>`): copy the live site,
//! review what differs, promote the differences back, or discard the copy. Every file
//! operation runs as the account through the confined file helper; links are never followed.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::protocol::{AccountFileRequest, MAX_BINARY_BYTES, MAX_DIR_MODE};
use xpanel_core::{AuditOutcome, DomainKind, ErrorCode, Limit, Result, XpanelError};
use xpanel_db::NewAuditEntry;

use crate::account_files::AccountFileRunner;
use crate::crypto_util::{base64_decode, base64_encode, is_hex_64, sha256_hex};
use crate::peer_auth::AgentCallerIdentity;
use crate::ports::{AccountRecord, AgentDbPort, DomainRecord};

pub const FEATURE: &str = "site-staging";
pub const STAGING_ROOT: &str = "staging";
/// Same socket budget as file restore: no new file starts after 20 s.
pub const TIME_BUDGET: Duration = Duration::from_secs(20);
pub const LIMIT_FILES: u64 = 500;
pub const LIMIT_DIRECTORIES: u64 = 200;
pub const LIMIT_BYTES: u64 = 64 * 1024 * 1024;
const LIMIT_MESSAGE: &str =
    "a staging copy holds at most 500 files of up to 2 MiB each, 200 folders and 64 MiB in total";

/// One staging change at a time on this host, so two requests never interleave file moves.
static WRITER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn fail(code: ErrorCode, message: &str) -> XpanelError {
    let mut err = XpanelError::new(code, message);
    err.detail.insert("stateChanged".to_owned(), json!(false));
    err
}

fn inspect(message: &str) -> XpanelError {
    let mut err = XpanelError::new(ErrorCode::ServiceUnavailable, message);
    err.detail.insert("stateChanged".to_owned(), json!(true));
    err.detail
        .insert("verificationRequired".to_owned(), json!(true));
    err
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub path: String,
    pub bytes: u64,
    pub mode: u32,
    pub sha256: String,
}

/// A digested folder; `exists` is false when the folder is missing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tree {
    #[serde(default)]
    pub exists: bool,
    pub files: Vec<Entry>,
    pub directories: Vec<String>,
    pub links: u64,
}

impl Tree {
    fn bytes(&self) -> u64 {
        self.files.iter().map(|f| f.bytes).sum()
    }
}

/// Home-relative file operations, each run as the account.
pub(crate) trait StagingFiles {
    async fn digest(&self, path: &str) -> Result<Tree>;
    /// Copies a whole folder to a new destination, or publishes nothing.
    async fn copy_tree(&self, from: &str, to: &str) -> Result<()>;
    /// Creates one folder; an existing folder is fine.
    async fn mkdir(&self, path: &str) -> Result<()>;
    async fn read(&self, path: &str) -> Result<Vec<u8>>;
    /// Writes a new file; an existing file is never replaced.
    async fn put(&self, path: &str, bytes: &[u8], mode: u32) -> Result<()>;
    /// Moves a file or folder to the account trash and returns its trash id.
    async fn trash(&self, path: &str) -> Result<String>;
    async fn restore(&self, trash_id: &str) -> Result<()>;
    /// Entry names of a folder; `None` when it is missing.
    async fn names(&self, path: &str) -> Result<Option<Vec<String>>>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub live: String,
    pub staging: String,
}

/// The account, the staged domain and its home-relative live and staging folders.
pub struct Target<'a> {
    pub account: &'a AccountRecord,
    pub domain: DomainRecord,
    pub paths: Paths,
}

/// Resolves an owned, served domain with its own document root inside the account home.
pub fn target<'a>(
    account: &'a AccountRecord,
    domain_id: &str,
    domains: &[DomainRecord],
) -> Result<Target<'a>> {
    let acc = &account.account;
    let domain = domains
        .iter()
        .find(|d| d.id == domain_id && d.account_id == acc.id)
        .ok_or_else(|| fail(ErrorCode::NotFound, "domain not found"))?;
    if domain.kind == DomainKind::Alias || domain.redirect.is_some() || domain.suspended {
        return Err(fail(
            ErrorCode::PreconditionFailed,
            "only an active domain with its own document root can be staged",
        ));
    }
    let prefix = format!("{}/", acc.home);
    let relative = |root: &str| -> Option<String> {
        root.strip_prefix(&prefix)
            .filter(|rest| {
                rest.split('/')
                    .all(|part| !part.is_empty() && part != "." && part != "..")
            })
            .map(str::to_owned)
    };
    let live = relative(&domain.doc_root).ok_or_else(|| {
        fail(
            ErrorCode::PreconditionFailed,
            "the domain document root is not inside the account home",
        )
    })?;
    if domain.name.is_empty() || domain.name.contains('/') || domain.name.starts_with('.') {
        return Err(fail(
            ErrorCode::PreconditionFailed,
            "the domain name cannot name a staging folder",
        ));
    }
    let staging = format!("{STAGING_ROOT}/{}", domain.name);
    let overlaps = |a: &str, b: &str| {
        a == b || a.starts_with(&format!("{b}/")) || b.starts_with(&format!("{a}/"))
    };
    if domains
        .iter()
        .filter(|d| d.account_id == acc.id)
        .flat_map(DomainRecord::doc_roots)
        .filter_map(|root| relative(root))
        .any(|root| overlaps(&root, &staging))
    {
        return Err(fail(
            ErrorCode::Conflict,
            "a document root overlaps the staging folder; staging is unavailable for this domain",
        ));
    }
    Ok(Target {
        account,
        domain: domain.clone(),
        paths: Paths { live, staging },
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Row {
    pub path: String,
    pub change: &'static str,
    pub bytes: u64,
}

/// Added, changed and removed regular files between the live and staging trees, path-sorted.
pub fn diff(live: &[Entry], staging: &[Entry]) -> Vec<Row> {
    let current: BTreeMap<&str, &Entry> = live.iter().map(|f| (f.path.as_str(), f)).collect();
    let next: BTreeSet<&str> = staging.iter().map(|f| f.path.as_str()).collect();
    let mut rows: Vec<Row> = Vec::new();
    for file in staging {
        let change = match current.get(file.path.as_str()) {
            None => "add",
            Some(was) if was.sha256 != file.sha256 || was.mode != file.mode => "change",
            Some(_) => continue,
        };
        rows.push(Row {
            path: file.path.clone(),
            change,
            bytes: file.bytes,
        });
    }
    for file in live.iter().filter(|f| !next.contains(f.path.as_str())) {
        rows.push(Row {
            path: file.path.clone(),
            change: "remove",
            bytes: file.bytes,
        });
    }
    rows.sort_by(|a, b| a.path.cmp(&b.path));
    rows
}

struct Reviewed {
    live: Tree,
    staging: Tree,
    rows: Vec<Row>,
    revision: String,
}

async fn review<F: StagingFiles>(files: &F, target: &Target<'_>) -> Result<Reviewed> {
    let live = files.digest(&target.paths.live).await?;
    let staging = files.digest(&target.paths.staging).await?;
    let rows = if staging.exists {
        diff(&live.files, &staging.files)
    } else {
        Vec::new()
    };
    let revision = sha256_hex(
        json!({
            "domainId": target.domain.id,
            "live": target.paths.live,
            "staging": target.paths.staging,
            "a": live.files,
            "b": staging.exists.then_some(&staging.files),
        })
        .to_string()
        .as_bytes(),
    );
    Ok(Reviewed {
        live,
        staging,
        rows,
        revision,
    })
}

fn context(target: &Target<'_>) -> Value {
    json!({
        "accountId": target.account.account.id,
        "username": target.account.account.username,
        "domainId": target.domain.id,
        "domain": target.domain.name,
    })
}

/// Runs one action (`copy`, `review`, `promote` or `discard`) and returns its verified outcome.
pub(crate) async fn run<F: StagingFiles>(
    files: &F,
    target: &Target<'_>,
    action: &str,
    body: &Value,
    deadline: Instant,
) -> Result<Value> {
    let fields = body.as_object().ok_or_else(|| {
        fail(
            ErrorCode::Validation,
            "the staging request must be an object",
        )
    })?;
    let expected = if action == "promote" {
        fields
            .get("expectedRevision")
            .and_then(Value::as_str)
            .filter(|r| fields.len() == 1 && is_hex_64(r))
            .ok_or_else(|| {
                fail(
                    ErrorCode::Validation,
                    "promote takes only the reviewed expectedRevision",
                )
            })?
    } else if fields.is_empty() {
        ""
    } else {
        return Err(fail(
            ErrorCode::Validation,
            "this staging request takes no fields",
        ));
    };
    match action {
        "review" => {
            let r = review(files, target).await?;
            Ok(json!({
                "context": context(target),
                "live": { "path": target.paths.live, "files": r.live.files.len(), "bytes": r.live.bytes(), "links": r.live.links },
                "staging": { "path": target.paths.staging, "exists": r.staging.exists, "files": r.staging.files.len(), "bytes": r.staging.bytes(), "links": r.staging.links },
                "rows": r.rows,
                "revision": r.revision,
                "limits": { "files": LIMIT_FILES, "directories": LIMIT_DIRECTORIES, "bytes": LIMIT_BYTES, "fileBytes": MAX_BINARY_BYTES },
            }))
        }
        "copy" => copy(files, target, deadline).await,
        "promote" => promote(files, target, expected, deadline).await,
        "discard" => discard(files, target).await,
        _ => Err(fail(ErrorCode::NotFound, "staging action not found")),
    }
}

async fn discard<F: StagingFiles>(files: &F, target: &Target<'_>) -> Result<Value> {
    let exists = match files.digest(&target.paths.staging).await {
        Ok(tree) => tree.exists,
        Err(e) if e.code == ErrorCode::LimitExceeded => true,
        Err(e) => return Err(e),
    };
    if !exists {
        return Err(fail(
            ErrorCode::NotFound,
            "no staging copy exists for this domain",
        ));
    }
    let trash_id = match files.trash(&target.paths.staging).await {
        Ok(id) => id,
        Err(e)
            if matches!(
                e.code,
                ErrorCode::ServiceUnavailable | ErrorCode::ConfigTestFailed
            ) =>
        {
            return Err(inspect("the discard outcome requires inspection"));
        }
        Err(e) => return Err(e),
    };
    let verified = match files.names(STAGING_ROOT).await {
        Ok(Some(names)) => !names.contains(&target.domain.name),
        Ok(None) => true,
        Err(_) => false,
    };
    Ok(json!({
        "context": context(target),
        "outcome": if verified { "discarded" } else { "unknown" },
        "trashId": trash_id,
        "verificationRequired": !verified,
    }))
}

async fn copy<F: StagingFiles>(files: &F, target: &Target<'_>, deadline: Instant) -> Result<Value> {
    let paths = &target.paths;
    let live = files.digest(&paths.live).await?;
    if !live.exists {
        return Err(fail(
            ErrorCode::PreconditionFailed,
            "the domain document root does not exist",
        ));
    }
    if live.links > 0 {
        let mut err = fail(
            ErrorCode::PreconditionFailed,
            "the site contains links; a staging copy holds regular files and folders only",
        );
        err.detail.insert("links".to_owned(), json!(live.links));
        return Err(err);
    }
    if !matches!(files.digest(&paths.staging).await, Ok(ref t) if !t.exists) {
        return Err(fail(
            ErrorCode::Conflict,
            "a staging copy already exists for this domain; discard it first",
        ));
    }
    if Instant::now() > deadline {
        return Err(fail(
            ErrorCode::ServiceUnavailable,
            "the staging time budget ran out before the copy started; try again",
        ));
    }
    files.mkdir(STAGING_ROOT).await?;
    let copy_error = files.copy_tree(&paths.live, &paths.staging).await.err();
    let (staged, mut verification_required) = match (files.digest(&paths.staging).await, copy_error)
    {
        // The tree copy publishes all or nothing: no folder means nothing changed.
        (Ok(tree), Some(e)) if !tree.exists => return Err(e),
        (Ok(tree), error) => (tree, error.is_some()),
        (Err(_), _) => (Tree::default(), true),
    };
    let copied = live
        .files
        .iter()
        .filter(|f| staged.files.contains(f))
        .count();
    let total = live.files.len();
    verification_required |= staged.links > 0 || staged.files.len() != copied;
    let complete = copied == total && !verification_required;
    let outcome = if complete {
        "copied"
    } else if verification_required {
        "unknown"
    } else {
        "incomplete"
    };
    Ok(json!({
        "context": context(target),
        "outcome": outcome,
        "counts": { "files": total, "copied": copied, "failed": total - copied, "notAttempted": 0 },
        "verificationRequired": verification_required,
    }))
}

/// Writes one staged file over the live site; the replaced live file goes to the trash first.
async fn apply_row<F: StagingFiles>(
    files: &F,
    paths: &Paths,
    row: &Row,
    file: Option<&Entry>,
    known_dirs: &mut BTreeSet<String>,
    trash_id: &mut Option<String>,
) -> Result<bool> {
    let target = format!("{}/{}", paths.live, row.path);
    if row.change != "add" {
        *trash_id = Some(files.trash(&target).await?);
    }
    let Some(file) = file else {
        return if row.change == "remove" {
            Ok(true)
        } else {
            Err(fail(ErrorCode::Conflict, "the staging copy changed"))
        };
    };
    let raw = files
        .read(&format!("{}/{}", paths.staging, row.path))
        .await?;
    if sha256_hex(&raw) != file.sha256 {
        return Err(fail(ErrorCode::Conflict, "the staging copy changed"));
    }
    let parts: Vec<&str> = row.path.split('/').collect();
    for end in 1..parts.len() {
        let dir = parts[..end].join("/");
        if !known_dirs.contains(&dir) {
            files.mkdir(&format!("{}/{dir}", paths.live)).await?;
            known_dirs.insert(dir);
        }
    }
    files.put(&target, &raw, file.mode).await?;
    Ok(sha256_hex(&files.read(&target).await?) == file.sha256)
}

async fn promote<F: StagingFiles>(
    files: &F,
    target: &Target<'_>,
    expected: &str,
    deadline: Instant,
) -> Result<Value> {
    let reviewed = review(files, target).await?;
    if !reviewed.staging.exists {
        return Err(fail(
            ErrorCode::NotFound,
            "no staging copy exists for this domain",
        ));
    }
    if reviewed.revision != expected {
        return Err(fail(
            ErrorCode::Conflict,
            "the live site or the staging copy changed; review the changes again",
        ));
    }
    if reviewed.staging.links > 0 {
        return Err(fail(
            ErrorCode::PreconditionFailed,
            "the staging copy contains links; remove them before promoting",
        ));
    }
    if reviewed.rows.is_empty() {
        return Err(fail(
            ErrorCode::PreconditionFailed,
            "the staging copy matches the live site; nothing to promote",
        ));
    }
    let wanted: BTreeMap<&str, &Entry> = reviewed
        .staging
        .files
        .iter()
        .map(|f| (f.path.as_str(), f))
        .collect();
    let mut known_dirs: BTreeSet<String> = reviewed.live.directories.iter().cloned().collect();
    let mut results: Vec<Value> = Vec::with_capacity(reviewed.rows.len());
    let mut counts: BTreeMap<&str, u64> =
        BTreeMap::from([("applied", 0), ("failed", 0), ("not-attempted", 0)]);
    let mut verification_required = false;
    for row in &reviewed.rows {
        let mut push = |result: &'static str, trash_id: Option<String>, inspect: bool| {
            *counts.entry(result).or_default() += 1;
            verification_required |= inspect;
            results.push(json!({ "path": row.path, "change": row.change, "result": result, "trashId": trash_id, "verificationRequired": inspect }));
        };
        if Instant::now() > deadline {
            push("not-attempted", None, false);
            continue;
        }
        let file = (row.change != "remove")
            .then(|| wanted.get(row.path.as_str()).copied())
            .flatten();
        let mut trash_id = None;
        match apply_row(
            files,
            &target.paths,
            row,
            file,
            &mut known_dirs,
            &mut trash_id,
        )
        .await
        {
            Ok(true) => push("applied", trash_id, false),
            Ok(false) => push("failed", trash_id, true),
            Err(_) => {
                // Put the previous live file back when the new one could not be written.
                let restored = match &trash_id {
                    Some(id) => files.restore(id).await.is_ok(),
                    None => false,
                };
                let lost = trash_id.is_some() && !restored;
                push("failed", if restored { None } else { trash_id }, lost);
            }
        }
    }
    let applied = counts["applied"] as usize;
    let outcome = if applied == results.len() {
        "promoted"
    } else if verification_required {
        "unknown"
    } else {
        "incomplete"
    };
    Ok(json!({
        "context": context(target),
        "outcome": outcome,
        "results": results,
        "counts": counts,
        "revision": reviewed.revision,
        "verificationRequired": verification_required,
    }))
}

/// Runs a staging action for the signed-in owner and records copy, promote and discard in the
/// audit log. Only one staging change runs at a time.
pub(crate) async fn handle<F: StagingFiles>(
    db: &dyn AgentDbPort,
    caller: &AgentCallerIdentity,
    files: &F,
    target: &Target<'_>,
    action: &str,
    body: &Value,
) -> Result<Value> {
    let deadline = Instant::now() + TIME_BUDGET;
    if action == "review" {
        return run(files, target, action, body, deadline).await;
    }
    let _writer = WRITER.try_lock().map_err(|_| {
        fail(
            ErrorCode::Conflict,
            "another staging change is running; try again shortly",
        )
    })?;
    let view = run(files, target, action, body, deadline).await?;
    let outcome = view["outcome"].as_str().unwrap_or("unknown");
    let mut detail = BTreeMap::from([("outcome".to_owned(), json!(outcome))]);
    for key in ["counts", "trashId", "revision", "verificationRequired"] {
        if let Some(v) = view.get(key) {
            detail.insert(key.to_owned(), v.clone());
        }
    }
    let recorded = db
        .append_audit(NewAuditEntry {
            actor: caller.actor.clone(),
            action: format!("staging.{action}"),
            target: format!("domain:{}", target.domain.name),
            detail,
            outcome: if matches!(outcome, "copied" | "promoted" | "discarded") {
                AuditOutcome::Ok
            } else {
                AuditOutcome::Failed
            },
            principal_id: Some(caller.principal_id.clone()),
            ip: None,
        })
        .await;
    if recorded.is_err() {
        return Err(inspect(
            "the staging change and its audit require inspection",
        ));
    }
    Ok(view)
}

/// The host side: each operation runs in the account's confined file helper.
pub(crate) struct ConfinedStagingFiles<'a> {
    pub runner: &'a AccountFileRunner,
    pub account: &'a AccountRecord,
    pub disk_quota_mb: Limit,
}

impl ConfinedStagingFiles<'_> {
    async fn exec(&self, request: AccountFileRequest) -> Result<Value> {
        self.runner
            .execute_request(
                self.account,
                &self.account.account.home,
                self.disk_quota_mb,
                request,
            )
            .await
    }
}

fn unreadable() -> XpanelError {
    fail(
        ErrorCode::ServiceUnavailable,
        "the confined file helper reply could not be verified",
    )
}

impl StagingFiles for ConfinedStagingFiles<'_> {
    async fn digest(&self, path: &str) -> Result<Tree> {
        let request = AccountFileRequest::DigestTree {
            path: path.to_owned(),
            max_files: LIMIT_FILES,
            max_directories: LIMIT_DIRECTORIES,
            max_bytes: LIMIT_BYTES,
        };
        match self.exec(request).await {
            Ok(v) => {
                let mut tree: Tree = serde_json::from_value(v).map_err(|_| unreadable())?;
                tree.exists = true;
                Ok(tree)
            }
            Err(e) if e.code == ErrorCode::NotFound => Ok(Tree::default()),
            Err(e) if e.code == ErrorCode::LimitExceeded => {
                Err(fail(ErrorCode::LimitExceeded, LIMIT_MESSAGE))
            }
            Err(e) => Err(e),
        }
    }
    async fn copy_tree(&self, from: &str, to: &str) -> Result<()> {
        let request = AccountFileRequest::Copy {
            path: from.to_owned(),
            destination: to.to_owned(),
        };
        self.exec(request).await.map(|_| ())
    }
    async fn mkdir(&self, path: &str) -> Result<()> {
        let request = AccountFileRequest::Mkdir {
            path: path.to_owned(),
            mode: MAX_DIR_MODE,
        };
        match self.exec(request).await {
            Err(e) if e.code == ErrorCode::Conflict => Ok(()),
            other => other.map(|_| ()),
        }
    }
    async fn read(&self, path: &str) -> Result<Vec<u8>> {
        let v = self
            .exec(AccountFileRequest::GetBytes {
                path: path.to_owned(),
            })
            .await?;
        let raw = v["contentBase64"]
            .as_str()
            .and_then(base64_decode)
            .ok_or_else(unreadable)?;
        if v["sizeBytes"].as_u64() != Some(raw.len() as u64) {
            return Err(fail(
                ErrorCode::Conflict,
                "a file changed while it was read",
            ));
        }
        Ok(raw)
    }
    async fn put(&self, path: &str, bytes: &[u8], mode: u32) -> Result<()> {
        let request = AccountFileRequest::PutBytes {
            path: path.to_owned(),
            content_base64: base64_encode(bytes),
            overwrite: false,
            mode,
        };
        self.exec(request).await.map(|_| ())
    }
    async fn trash(&self, path: &str) -> Result<String> {
        let v = self
            .exec(AccountFileRequest::Trash {
                path: path.to_owned(),
            })
            .await?;
        v["id"].as_str().map(str::to_owned).ok_or_else(unreadable)
    }
    async fn restore(&self, trash_id: &str) -> Result<()> {
        let request = AccountFileRequest::Restore {
            trash_id: trash_id.to_owned(),
            overwrite: false,
        };
        self.exec(request).await.map(|_| ())
    }
    async fn names(&self, path: &str) -> Result<Option<Vec<String>>> {
        let request = AccountFileRequest::List {
            path: path.to_owned(),
            show_hidden: true,
        };
        match self.exec(request).await {
            Ok(v) => Ok(Some(
                v.as_array()
                    .ok_or_else(unreadable)?
                    .iter()
                    .filter_map(|e| e["name"].as_str().map(str::to_owned))
                    .collect(),
            )),
            Err(e) if e.code == ErrorCode::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::RefCell;
    use xpanel_core::{Account, AccountStatus, ShellAccess, SiteType};

    use crate::ports::ExtendedAccountFields;

    const ACC: &str = "11111111-1111-4111-8111-111111111111";
    const DOM: &str = "55555555-5555-4555-8555-555555555555";

    pub(crate) fn account() -> AccountRecord {
        AccountRecord {
            account: Account {
                id: ACC.to_owned(),
                username: "alice".to_owned(),
                uid: 1001,
                gid: 1001,
                home: "/home/alice".to_owned(),
                primary_domain: "alice.example.test".to_owned(),
                plan_id: "p1".to_owned(),
                owner_id: None,
                status: AccountStatus::Active,
                suspend_reason: None,
                contact_email: "alice@example.test".to_owned(),
                ipv4: "192.0.2.10".to_owned(),
                ipv6: None,
                shell: ShellAccess::None,
                created_at: "2026-01-01T00:00:00Z".to_owned(),
            },
            extra: ExtendedAccountFields::default(),
        }
    }

    pub(crate) fn domain(id: &str, name: &str, kind: &str, doc_root: &str) -> DomainRecord {
        serde_json::from_value(json!({
            "id": id, "accountId": ACC, "name": name, "kind": kind,
            "docRoot": doc_root, "siteType": SiteType::Php,
        }))
        .unwrap()
    }

    /// A trashed file: its path, content and mode.
    type Trashed = (String, Vec<u8>, u32);

    /// Home-relative folders, files (content, mode) and links, as the confined helper sees them.
    #[derive(Default)]
    pub(crate) struct MemFiles {
        dirs: RefCell<BTreeSet<String>>,
        files: RefCell<BTreeMap<String, (Vec<u8>, u32)>>,
        links: RefCell<BTreeSet<String>>,
        trash: RefCell<BTreeMap<String, Vec<Trashed>>>,
    }

    fn under(path: &str, root: &str) -> Option<String> {
        path.strip_prefix(&format!("{root}/")).map(str::to_owned)
    }

    fn missing() -> XpanelError {
        XpanelError::new(ErrorCode::NotFound, "missing")
    }

    impl MemFiles {
        pub(crate) fn with(files: &[(&str, &str)]) -> Self {
            let mem = Self::default();
            for (path, content) in files {
                mem.write(path, content);
            }
            mem
        }
        fn write(&self, path: &str, content: &str) {
            let parts: Vec<&str> = path.split('/').collect();
            for end in 1..parts.len() {
                self.dirs.borrow_mut().insert(parts[..end].join("/"));
            }
            self.files
                .borrow_mut()
                .insert(path.to_owned(), (content.as_bytes().to_vec(), 0o640));
        }
        pub(crate) fn content(&self, path: &str) -> Option<String> {
            self.files
                .borrow()
                .get(path)
                .map(|(c, _)| String::from_utf8(c.clone()).unwrap())
        }
    }

    impl StagingFiles for MemFiles {
        async fn digest(&self, path: &str) -> Result<Tree> {
            if !self.dirs.borrow().contains(path) {
                return Ok(Tree::default());
            }
            Ok(Tree {
                exists: true,
                files: self
                    .files
                    .borrow()
                    .iter()
                    .filter_map(|(p, (c, mode))| {
                        under(p, path).map(|rel| Entry {
                            path: rel,
                            bytes: c.len() as u64,
                            mode: *mode,
                            sha256: sha256_hex(c),
                        })
                    })
                    .collect(),
                directories: self
                    .dirs
                    .borrow()
                    .iter()
                    .filter_map(|d| under(d, path))
                    .collect(),
                links: self
                    .links
                    .borrow()
                    .iter()
                    .filter(|l| under(l, path).is_some())
                    .count() as u64,
            })
        }
        async fn copy_tree(&self, from: &str, to: &str) -> Result<()> {
            if self.dirs.borrow().contains(to) {
                return Err(XpanelError::new(ErrorCode::Conflict, "exists"));
            }
            if self.links.borrow().iter().any(|l| under(l, from).is_some()) {
                return Err(XpanelError::new(ErrorCode::Forbidden, "link"));
            }
            let dirs: Vec<String> = self
                .dirs
                .borrow()
                .iter()
                .filter_map(|d| under(d, from))
                .collect();
            let mut all = self.dirs.borrow_mut();
            all.insert(to.to_owned());
            all.extend(dirs.into_iter().map(|d| format!("{to}/{d}")));
            let files: Vec<(String, (Vec<u8>, u32))> = self
                .files
                .borrow()
                .iter()
                .filter_map(|(p, v)| under(p, from).map(|rel| (format!("{to}/{rel}"), v.clone())))
                .collect();
            self.files.borrow_mut().extend(files);
            Ok(())
        }
        async fn mkdir(&self, path: &str) -> Result<()> {
            self.dirs.borrow_mut().insert(path.to_owned());
            Ok(())
        }
        async fn read(&self, path: &str) -> Result<Vec<u8>> {
            self.files
                .borrow()
                .get(path)
                .map(|(c, _)| c.clone())
                .ok_or_else(missing)
        }
        async fn put(&self, path: &str, bytes: &[u8], mode: u32) -> Result<()> {
            let parent = path.rsplit_once('/').map_or("", |(p, _)| p);
            if !self.dirs.borrow().contains(parent) {
                return Err(missing());
            }
            if self.files.borrow().contains_key(path) {
                return Err(XpanelError::new(ErrorCode::Conflict, "exists"));
            }
            self.files
                .borrow_mut()
                .insert(path.to_owned(), (bytes.to_vec(), mode));
            Ok(())
        }
        async fn trash(&self, path: &str) -> Result<String> {
            let mut moved = Vec::new();
            if let Some((c, m)) = self.files.borrow_mut().remove(path) {
                moved.push((path.to_owned(), c, m));
            } else if self.dirs.borrow_mut().remove(path) {
                self.dirs.borrow_mut().retain(|d| under(d, path).is_none());
                let inside: Vec<String> = self
                    .files
                    .borrow()
                    .keys()
                    .filter(|p| under(p, path).is_some())
                    .cloned()
                    .collect();
                for p in inside {
                    let (c, m) = self.files.borrow_mut().remove(&p).unwrap();
                    moved.push((p, c, m));
                }
            } else {
                return Err(missing());
            }
            let id = format!("trash-{}", self.trash.borrow().len() + 1);
            self.trash.borrow_mut().insert(id.clone(), moved);
            Ok(id)
        }
        async fn restore(&self, trash_id: &str) -> Result<()> {
            let items = self
                .trash
                .borrow_mut()
                .remove(trash_id)
                .ok_or_else(missing)?;
            for (p, c, m) in items {
                self.files.borrow_mut().insert(p, (c, m));
            }
            Ok(())
        }
        async fn names(&self, path: &str) -> Result<Option<Vec<String>>> {
            if !self.dirs.borrow().contains(path) {
                return Ok(None);
            }
            let dirs = self.dirs.borrow();
            Ok(Some(
                dirs.iter()
                    .filter_map(|d| under(d, path))
                    .filter(|d| !d.contains('/'))
                    .collect(),
            ))
        }
    }

    fn later() -> Instant {
        Instant::now() + TIME_BUDGET
    }

    async fn act(files: &MemFiles, action: &str, body: Value) -> Result<Value> {
        let acc = account();
        let domains = vec![domain(
            DOM,
            "alice.example.test",
            "primary",
            "/home/alice/public_html",
        )];
        let target = target(&acc, DOM, &domains)?;
        run(files, &target, action, &body, later()).await
    }

    #[test]
    fn target_needs_an_owned_served_root_away_from_the_staging_folder() {
        let acc = account();
        let live = domain(
            DOM,
            "alice.example.test",
            "primary",
            "/home/alice/public_html",
        );
        let t = target(&acc, DOM, std::slice::from_ref(&live)).unwrap();
        assert_eq!(
            t.paths,
            Paths {
                live: "public_html".to_owned(),
                staging: "staging/alice.example.test".to_owned()
            }
        );
        let alias = domain(
            DOM,
            "alias.example.test",
            "alias",
            "/home/alice/public_html",
        );
        assert_eq!(
            target(&acc, DOM, &[alias]).err().unwrap().code,
            ErrorCode::PreconditionFailed
        );
        let outside = domain(
            DOM,
            "alice.example.test",
            "primary",
            "/home/alice/../bob/www",
        );
        assert_eq!(
            target(&acc, DOM, &[outside]).err().unwrap().code,
            ErrorCode::PreconditionFailed
        );
        let other = "66666666-6666-4666-8666-666666666666";
        let mut wild = live.clone();
        wild.wildcard_doc_root = Some("/home/alice/staging".to_owned());
        assert_eq!(
            target(&acc, DOM, &[wild]).err().unwrap().code,
            ErrorCode::Conflict
        );
        let overlap = domain(other, "x.example.test", "addon", "/home/alice/staging");
        assert_eq!(
            target(&acc, DOM, &[live.clone(), overlap])
                .err()
                .unwrap()
                .code,
            ErrorCode::Conflict
        );
        assert_eq!(
            target(&acc, other, &[live]).err().unwrap().code,
            ErrorCode::NotFound
        );
    }

    #[test]
    fn diff_lists_added_changed_and_removed_files_in_path_order() {
        let e = |path: &str, sha: &str, mode: u32| Entry {
            path: path.to_owned(),
            bytes: 3,
            mode,
            sha256: sha.to_owned(),
        };
        let live = [e("a", "1", 0o640), e("b", "2", 0o640), e("c", "3", 0o640)];
        let staging = [
            e("a", "1", 0o640),
            e("b", "9", 0o640),
            e("c", "3", 0o600),
            e("d", "4", 0o640),
        ];
        let rows: Vec<(String, &str)> = diff(&live, &staging)
            .into_iter()
            .map(|r| (r.path, r.change))
            .collect();
        assert_eq!(
            rows,
            [
                ("b".to_owned(), "change"),
                ("c".to_owned(), "change"),
                ("d".to_owned(), "add")
            ]
        );
        let removed = diff(&staging, &live);
        assert_eq!(removed.last().unwrap().change, "remove");
        assert_eq!(removed.last().unwrap().path, "d");
    }

    #[tokio::test]
    async fn copy_review_promote_and_discard_follow_the_staging_lifecycle() {
        let files = MemFiles::with(&[
            ("public_html/index.html", "live"),
            ("public_html/old.txt", "old"),
            ("public_html/css/site.css", "body{}"),
        ]);
        let copied = act(&files, "copy", json!({})).await.unwrap();
        assert_eq!(copied["outcome"], "copied");
        assert_eq!(
            copied["counts"],
            json!({ "files": 3, "copied": 3, "failed": 0, "notAttempted": 0 })
        );
        assert_eq!(copied["context"]["domainId"], DOM);
        assert_eq!(
            files
                .content("staging/alice.example.test/css/site.css")
                .as_deref(),
            Some("body{}")
        );
        let again = act(&files, "copy", json!({})).await.unwrap_err();
        assert_eq!(again.code, ErrorCode::Conflict);

        // Edit the staging copy: one change, one new file in a new folder, one removal.
        files
            .files
            .borrow_mut()
            .remove("staging/alice.example.test/index.html");
        files.write("staging/alice.example.test/index.html", "new");
        files.write("staging/alice.example.test/js/app.js", "app");
        files
            .files
            .borrow_mut()
            .remove("staging/alice.example.test/old.txt");

        let reviewed = act(&files, "review", json!({})).await.unwrap();
        assert_eq!(
            reviewed["rows"],
            json!([
                { "path": "index.html", "change": "change", "bytes": 3 },
                { "path": "js/app.js", "change": "add", "bytes": 3 },
                { "path": "old.txt", "change": "remove", "bytes": 3 },
            ])
        );
        assert_eq!(reviewed["live"]["files"], 3);
        assert_eq!(reviewed["staging"]["exists"], true);
        let revision = reviewed["revision"].as_str().unwrap().to_owned();

        let stale = act(
            &files,
            "promote",
            json!({ "expectedRevision": "0".repeat(64) }),
        )
        .await
        .unwrap_err();
        assert_eq!(stale.code, ErrorCode::Conflict);
        assert_eq!(
            files.content("public_html/index.html").as_deref(),
            Some("live")
        );

        let promoted = act(&files, "promote", json!({ "expectedRevision": revision }))
            .await
            .unwrap();
        assert_eq!(promoted["outcome"], "promoted", "{promoted}");
        assert_eq!(
            promoted["counts"],
            json!({ "applied": 3, "failed": 0, "not-attempted": 0 })
        );
        assert_eq!(
            files.content("public_html/index.html").as_deref(),
            Some("new")
        );
        assert_eq!(
            files.content("public_html/js/app.js").as_deref(),
            Some("app")
        );
        assert_eq!(files.content("public_html/old.txt"), None);
        // The replaced and removed live files stay recoverable from the account trash.
        let trashed: Vec<String> = files
            .trash
            .borrow()
            .values()
            .flatten()
            .map(|(p, _, _)| p.clone())
            .collect();
        assert_eq!(trashed, ["public_html/index.html", "public_html/old.txt"]);

        let discarded = act(&files, "discard", json!({})).await.unwrap();
        assert_eq!(discarded["outcome"], "discarded");
        assert_eq!(discarded["verificationRequired"], false);
        assert!(
            files
                .content("staging/alice.example.test/index.html")
                .is_none()
        );
        let none = act(&files, "discard", json!({})).await.unwrap_err();
        assert_eq!(none.code, ErrorCode::NotFound);
    }

    #[tokio::test]
    async fn links_are_refused_and_requests_take_only_their_fields() {
        let files = MemFiles::with(&[("public_html/index.html", "live")]);
        files
            .links
            .borrow_mut()
            .insert("public_html/etc".to_owned());
        let refused = act(&files, "copy", json!({})).await.unwrap_err();
        assert_eq!(refused.code, ErrorCode::PreconditionFailed);
        assert_eq!(refused.detail["links"], 1);
        assert!(!files.dirs.borrow().contains("staging/alice.example.test"));

        let extra = act(&files, "review", json!({ "path": "/etc" }))
            .await
            .unwrap_err();
        assert_eq!(extra.code, ErrorCode::Validation);
        let bad = act(&files, "promote", json!({ "expectedRevision": "xyz" }))
            .await
            .unwrap_err();
        assert_eq!(bad.code, ErrorCode::Validation);
        let missing = act(
            &files,
            "promote",
            json!({ "expectedRevision": "a".repeat(64) }),
        )
        .await
        .unwrap_err();
        assert_eq!(missing.code, ErrorCode::NotFound);
    }
}
