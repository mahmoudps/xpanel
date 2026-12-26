//! cPanel Leech Protection for Directory Privacy folders. A user who signs in to a protected folder
//! from more addresses than allowed within two hours is redirected, optionally disabled, and an
//! optional alert mail goes out. Apache logs every signed-in request to the root-only auth log;
//! the scheduler reads it each minute, so the redirect starts with the next tick after the limit is
//! passed. Settings are desired state (`AccountSetting::EdgeLeech`); while a user is over
//! the limit the folder `.htaccess` carries a redirect block, written as the account.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{AccountStatus, ErrorCode, Result, XpanelError};

use crate::directory_privacy::{
    PrivacyFiles, Text, assert_folder, is_htpasswd_username, parse_htpasswd, passwd_path,
};
use crate::htaccess_blocks::Htaccess;

pub const LEECH_INTERVAL_SECS: u64 = 60;
pub const WINDOW_SECS: i64 = 2 * 60 * 60;
pub const MAX_FOLDERS: usize = 100;
const MAX_READ: u64 = 4 * 1024 * 1024;
const ROTATE_AT: u64 = 16 * 1024 * 1024;
const BLOCK: &str = "leech-protection";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Folder {
    pub path: String,
    pub max_logins: u32,
    pub redirect_url: String,
    pub alert_email: Option<String>,
    pub disable_users: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Record {
    pub version: u8,
    pub folders: Vec<Folder>,
    pub updated_at: String,
}

fn fail(code: ErrorCode, message: &str) -> XpanelError {
    let mut e = XpanelError::new(code, message);
    e.detail.insert("stateChanged".to_owned(), json!(false));
    e
}

/// A header-safe RFC 5321 mailbox: no spaces, quotes, angle brackets or line breaks.
pub fn is_email(v: &str) -> bool {
    let Some((local, domain)) = v.split_once('@') else {
        return false;
    };
    v.len() <= 254
        && (1..=64).contains(&local.len())
        && local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".!#$%&'*+/=?^_`{|}~-".contains(&b))
        && domain.contains('.')
        && domain.split('.').all(|l| {
            (1..=63).contains(&l.len())
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

/// One folder's settings; field issues name the request position for the form.
pub fn parse_folder(raw: &Value) -> Result<Folder> {
    let keys = [
        "path",
        "maxLogins",
        "redirectUrl",
        "alertEmail",
        "disableUsers",
    ];
    if !raw
        .as_object()
        .is_some_and(|o| o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k)))
    {
        return Err(fail(
            ErrorCode::Validation,
            "leech protection takes path, maxLogins, redirectUrl, alertEmail and disableUsers",
        ));
    }
    let mut fields = Vec::new();
    let path = raw["path"].as_str().and_then(|p| assert_folder(p).ok());
    if path.is_none() {
        fields.push(json!({ "field": "path", "code": "path" }));
    }
    let max = raw["maxLogins"].as_u64().filter(|m| (1..=1000).contains(m));
    if max.is_none() {
        fields.push(json!({ "field": "maxLogins", "code": "range" }));
    }
    let redirect = crate::web_directives::absolute_url(&raw["redirectUrl"], true);
    if redirect.is_none() {
        fields.push(json!({ "field": "redirectUrl", "code": "url" }));
    }
    let email = match &raw["alertEmail"] {
        Value::Null => Some(None),
        Value::String(e) if is_email(e) => Some(Some(e.clone())),
        _ => None,
    };
    if email.is_none() {
        fields.push(json!({ "field": "alertEmail", "code": "email" }));
    }
    let disable = raw["disableUsers"].as_bool();
    if disable.is_none() {
        fields.push(json!({ "field": "disableUsers", "code": "type" }));
    }
    match (path, max, redirect, email, disable) {
        (Some(p), Some(m), Some(r), Some(e), Some(d)) => Ok(Folder {
            path: p.to_owned(),
            max_logins: m as u32,
            redirect_url: r,
            alert_email: e,
            disable_users: d,
        }),
        _ => {
            let mut e = fail(ErrorCode::Validation, "leech protection fields are invalid");
            e.detail.insert("fields".to_owned(), Value::Array(fields));
            Err(e)
        }
    }
}

/// A saved record only when every folder is still canonical, unique and within the limit.
pub fn read_record(raw: &Value) -> Option<Record> {
    let record: Record = serde_json::from_value(raw.clone()).ok()?;
    let mut paths: Vec<&str> = record.folders.iter().map(|f| f.path.as_str()).collect();
    paths.sort_unstable();
    paths.dedup();
    let canonical = record.folders.iter().all(|f| {
        parse_folder(&serde_json::to_value(f).unwrap_or_default())
            .ok()
            .as_ref()
            == Some(f)
    });
    (record.version == 1
        && record.folders.len() <= MAX_FOLDERS
        && paths.len() == record.folders.len()
        && canonical
        && time::OffsetDateTime::parse(
            &record.updated_at,
            &time::format_description::well_known::Rfc3339,
        )
        .is_ok())
    .then_some(record)
}

/// The folder's block: every request of a flagged user is redirected; no offender, no block.
pub fn render_block(redirect_url: &str, flagged: &[String]) -> Vec<String> {
    if flagged.is_empty() {
        return Vec::new();
    }
    let users: Vec<String> = flagged.iter().map(|u| u.replace('.', "\\.")).collect();
    // Per-directory rewriting runs after authentication, so REMOTE_USER is the signed-in user.
    vec![
        "RewriteEngine On".into(),
        format!("RewriteCond %{{REMOTE_USER}} ^(?:{})$", users.join("|")),
        format!("RewriteRule ^ {redirect_url} [R=302,L]"),
    ]
}

/// One auth log line, as `xpanel_auth` writes it: seconds, site, address, status, user, path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    pub at: i64,
    pub vhost: String,
    pub ip: String,
    pub status: u16,
    pub user: String,
    pub path: String,
}

pub fn parse_log_line(line: &str) -> Option<LogLine> {
    let p: Vec<&str> = line.split('\t').collect();
    let [at, vhost, ip, status, user, path] = p.as_slice() else {
        return None;
    };
    // A wildcard with a folder of its own logs under its site's name in Apache.
    let (vhost, wildcard) = match vhost.strip_prefix(xpanel_os::web_backend::WILDCARD_SITE) {
        Some(base) => (base, true),
        None => (*vhost, false),
    };
    let ok = (9..=11).contains(&at.len())
        && at.bytes().all(|b| b.is_ascii_digit())
        && (1..=253).contains(&vhost.len())
        && vhost
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-')
        && (2..=45).contains(&ip.len())
        && ip
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase() || b == b'.' || b == b':')
        && status.len() == 3
        && (b'1'..=b'5').contains(&status.as_bytes()[0])
        && is_htpasswd_username(user)
        && path.starts_with('/')
        && path.len() <= 4096;
    ok.then(|| LogLine {
        at: at.parse().unwrap_or(0),
        vhost: format!("{}{vhost}", if wildcard { "*." } else { "" }),
        ip: (*ip).to_owned(),
        status: status.parse().unwrap_or(0),
        user: (*user).to_owned(),
        path: (*path).to_owned(),
    })
}

/// A watched account: its folders and its served roots as (domain, home-relative path).
pub struct Watched {
    pub account_id: String,
    pub folders: Vec<Folder>,
    pub roots: Vec<(String, String)>,
}

/// What a folder change needs from the host: alert mail and the audit record.
pub(crate) trait Notify {
    async fn alert(&self, to: &str, subject: &str, text: &str) -> Result<()>;
    async fn audit(&self, path: &str, users: &[String], disabled: bool, alert: &str);
}

type Key = (String, String);

/// Sliding two-hour windows per folder and user, fed from the auth log.
#[derive(Default)]
pub struct Monitor {
    offset: Option<u64>,
    ino: u64,
    seen: HashMap<Key, BTreeMap<String, BTreeMap<String, i64>>>,
    applied: HashMap<Key, String>,
    status: HashMap<Key, Value>,
}

impl Monitor {
    /// Users over the limit now: more distinct addresses inside the window than the folder allows.
    pub fn flagged(&mut self, account_id: &str, folder: &Folder, now: i64) -> Vec<String> {
        let Some(users) = self
            .seen
            .get_mut(&(account_id.to_owned(), folder.path.clone()))
        else {
            return Vec::new();
        };
        let cutoff = now - WINDOW_SECS;
        users.retain(|_, addresses| {
            addresses.retain(|_, at| *at >= cutoff);
            !addresses.is_empty()
        });
        users
            .iter()
            .filter(|(_, a)| a.len() > folder.max_logins as usize)
            .map(|(u, _)| u.clone())
            .collect()
    }

    pub fn consume(&mut self, text: &str, watched: &[Watched], skip_first: bool, now: i64) {
        let Some(end) = text.rfind('\n') else { return };
        if let Some(o) = self.offset.as_mut() {
            *o += end as u64 + 1;
        }
        let cutoff = now - WINDOW_SECS;
        for raw in text[..end].split('\n').skip(usize::from(skip_first)) {
            // 401 is a refused sign-in; any other status after a valid sign-in counts as a login.
            let Some(line) = parse_log_line(raw).filter(|l| l.status != 401 && l.at >= cutoff)
            else {
                continue;
            };
            for w in watched {
                let Some((_, root)) = w.roots.iter().find(|(d, _)| *d == line.vhost) else {
                    continue;
                };
                for folder in &w.folders {
                    let url = if folder.path == *root {
                        "/".to_owned()
                    } else if let Some(rest) = folder.path.strip_prefix(&format!("{root}/")) {
                        format!("/{rest}/")
                    } else {
                        continue;
                    };
                    if !format!("{}/", line.path).starts_with(&url) {
                        continue;
                    }
                    let users = self
                        .seen
                        .entry((w.account_id.clone(), folder.path.clone()))
                        .or_default();
                    if !users.contains_key(&line.user)
                        && users.len() >= crate::directory_privacy::MAX_USERS
                    {
                        continue;
                    }
                    let addresses = users.entry(line.user.clone()).or_default();
                    // Bounded per user: once over the limit the exact count above it does not matter.
                    if addresses.contains_key(&line.ip)
                        || addresses.len() <= folder.max_logins as usize + 16
                    {
                        let at = addresses.entry(line.ip.clone()).or_insert(line.at);
                        *at = (*at).max(line.at);
                    }
                }
            }
        }
    }

    /// Whether a folder's block would change from what was last written.
    pub fn changed(&mut self, w: &Watched, now: i64) -> bool {
        w.folders.iter().any(|f| {
            let body =
                render_block(&f.redirect_url, &self.flagged(&w.account_id, f, now)).join("\n");
            self.applied.get(&(w.account_id.clone(), f.path.clone())) != Some(&body)
        })
    }

    /// Writes one folder's block and disables newly flagged users. `folder` None clears it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn apply_folder<F: PrivacyFiles, N: Notify>(
        &mut self,
        account_id: &str,
        username: &str,
        folder: Option<&Folder>,
        path: &str,
        roots: &[(String, String)],
        files: &F,
        notify: &N,
        now: i64,
    ) -> Result<Option<Value>> {
        let key = (account_id.to_owned(), path.to_owned());
        let htaccess_path = format!("{path}/.htaccess");
        let passwd_file = passwd_path(path);
        let htaccess = files.read(&htaccess_path).await?;
        let doc = Htaccess::parse(htaccess.as_ref().map_or("", |t| t.content.as_str()));
        let passwd = files.read(&passwd_file).await?;
        let mut entries = passwd.as_ref().and_then(|t| parse_htpasswd(&t.content));
        let disabled = |e: &Option<Vec<(String, String)>>| -> Vec<String> {
            e.iter()
                .flatten()
                .filter(|(_, h)| h.starts_with('!'))
                .map(|(u, _)| u.clone())
                .collect()
        };
        let Some(folder) = folder else {
            self.status.remove(&key);
            self.seen.remove(&key);
            if doc.conflict.is_none() && doc.block_lines(BLOCK).is_some() {
                write_block(files, &htaccess_path, htaccess.as_ref(), &doc, &[]).await?;
            }
            self.applied.remove(&key);
            return Ok(None);
        };
        let report = |state: &str,
                      flagged: Vec<String>,
                      disabled: Vec<String>,
                      status: &mut HashMap<Key, Value>| {
            let mut v = serde_json::to_value(folder).unwrap_or_default();
            v["state"] = json!(state);
            v["flagged"] = json!(flagged);
            v["disabled"] = json!(disabled);
            status.insert(key.clone(), v.clone());
            Some(v)
        };
        // RewriteEngine off in the folder would silently void the redirect.
        if doc.conflict.is_some() || doc.rewrite_disabled > 0 {
            return Ok(report(
                "conflict",
                Vec::new(),
                disabled(&entries),
                &mut self.status,
            ));
        }
        if doc.block_lines("directory-privacy").is_none() || entries.is_none() {
            return Ok(report(
                "not_protected",
                Vec::new(),
                disabled(&entries),
                &mut self.status,
            ));
        }
        if !roots
            .iter()
            .any(|(_, r)| path == r || path.starts_with(&format!("{r}/")))
        {
            return Ok(report(
                "outside_document_root",
                Vec::new(),
                disabled(&entries),
                &mut self.status,
            ));
        }
        let flagged = self.flagged(account_id, folder, now);
        let body = render_block(&folder.redirect_url, &flagged);
        let merged = doc.with_block(BLOCK, &body);
        if merged.len() > crate::htaccess_policy::MAX_BYTES {
            return Ok(report(
                "conflict",
                flagged,
                disabled(&entries),
                &mut self.status,
            ));
        }
        if merged != htaccess.as_ref().map_or("", |t| t.content.as_str()) {
            write_block(files, &htaccess_path, htaccess.as_ref(), &doc, &body).await?;
        }
        self.applied.insert(key.clone(), body.join("\n"));
        let previous: Vec<String> = self
            .status
            .get(&key)
            .and_then(|s| serde_json::from_value(s["flagged"].clone()).ok())
            .unwrap_or_default();
        let fresh: Vec<String> = flagged
            .iter()
            .filter(|u| !previous.contains(u))
            .cloned()
            .collect();
        if !fresh.is_empty() {
            let list = entries.as_mut().map(std::mem::take).unwrap_or_default();
            let mut changed = false;
            let next: Vec<(String, String)> = list
                .into_iter()
                .map(|(u, h)| {
                    if folder.disable_users && fresh.contains(&u) && !h.starts_with('!') {
                        changed = true;
                        (u, format!("!{h}"))
                    } else {
                        (u, h)
                    }
                })
                .collect();
            if changed {
                let text = crate::directory_privacy::render_passwd(&next);
                files
                    .write(&passwd_file, Some(&text), passwd.as_ref(), 0o640)
                    .await?;
            }
            entries = Some(next);
            let mut alert = "none";
            if let Some(to) = &folder.alert_email {
                for user in &fresh {
                    let count = self
                        .seen
                        .get(&key)
                        .and_then(|s| s.get(user))
                        .map_or(0, BTreeMap::len);
                    let text = format!(
                        "The user {user} of the protected folder {path} signed in from {count} addresses within two hours; the limit is {}.\nRequests of this user are redirected to {}.{}\n",
                        folder.max_logins,
                        folder.redirect_url,
                        if folder.disable_users {
                            "\nThe user is disabled until a new password is set in Directory Privacy."
                        } else {
                            ""
                        }
                    );
                    match notify
                        .alert(
                            to,
                            &format!("Leech protection: {user} on {username}"),
                            &text,
                        )
                        .await
                    {
                        Ok(()) if alert == "none" => alert = "sent",
                        Ok(()) => {}
                        Err(_) => alert = "failed",
                    }
                }
            }
            notify
                .audit(path, &fresh, folder.disable_users, alert)
                .await;
        }
        Ok(report(
            "applied",
            flagged,
            disabled(&entries),
            &mut self.status,
        ))
    }

    /// Live status without writing: what the last tick or apply observed.
    pub fn view(&mut self, account_id: &str, folders: &[Folder], now: i64) -> Vec<Value> {
        folders
            .iter()
            .map(
                |f| match self.status.get(&(account_id.to_owned(), f.path.clone())) {
                    Some(s) => s.clone(),
                    None => {
                        let mut v = serde_json::to_value(f).unwrap_or_default();
                        v["state"] = json!("pending");
                        v["flagged"] = json!(self.flagged(account_id, f, now));
                        v["disabled"] = json!([]);
                        v
                    }
                },
            )
            .collect()
    }
}

async fn write_block<F: PrivacyFiles>(
    files: &F,
    path: &str,
    before: Option<&Text>,
    doc: &Htaccess,
    body: &[String],
) -> Result<()> {
    let merged = doc.with_block(BLOCK, body);
    files
        .write(
            path,
            (!merged.is_empty()).then_some(merged.as_str()),
            before,
            0o644,
        )
        .await
}

// --- Host side ----------------------------------------------------------------------------------

static MONITOR: std::sync::LazyLock<tokio::sync::Mutex<Monitor>> =
    std::sync::LazyLock::new(Default::default);

fn now() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}

/// The saved settings of one account: `Ok(None)` when none are saved.
pub fn saved(root: &Path, username: &str) -> Result<Option<Record>> {
    let path = root.join(xpanel_state::paths::account_setting(
        username,
        xpanel_state::paths::AccountSetting::EdgeLeech,
    ));
    match crate::state_store::read_json_if_exists::<Value>(&path) {
        Ok(None) => Ok(None),
        Ok(Some(raw)) => read_record(&raw).map(Some).ok_or_else(|| {
            fail(
                ErrorCode::PreconditionFailed,
                "saved leech protection settings require review",
            )
        }),
        Err(_) => Err(fail(
            ErrorCode::PreconditionFailed,
            "saved leech protection settings require review",
        )),
    }
}

struct HostNotify<'a> {
    st: &'a crate::routes::AgentAppState,
    username: &'a str,
}

impl Notify for HostNotify<'_> {
    async fn alert(&self, to: &str, subject: &str, text: &str) -> Result<()> {
        let sender = format!("xpanel@{}", crate::alerts::server_name(self.st));
        let (subject, text) = crate::alerts::in_panel_language(
            &self
                .st
                .store
                .root_dir()
                .join(xpanel_state::paths::SERVER_DIR),
            subject,
            text,
        );
        crate::schedulers::send_alert(&self.st.executor, &sender, to, &subject, &text).await
    }
    async fn audit(&self, path: &str, users: &[String], disabled: bool, alert: &str) {
        let detail = [
            ("path", json!(path)),
            ("users", json!(users)),
            ("disabled", json!(disabled)),
            ("alert", json!(alert)),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        let _ = self
            .st
            .db
            .append_audit(xpanel_db::NewAuditEntry {
                actor: "system".into(),
                action: "account.leech_protection.triggered".into(),
                target: format!("account:{}", self.username),
                detail,
                outcome: xpanel_core::AuditOutcome::Ok,
                principal_id: None,
                ip: None,
            })
            .await;
    }
}

fn confined<'a>(
    st: &'a crate::routes::AgentAppState,
    acc: &'a crate::ports::AccountRecord,
) -> Result<crate::directory_privacy::ConfinedFiles<'a>> {
    let runner = st.file_runner.as_deref().ok_or_else(|| {
        fail(
            ErrorCode::PreconditionFailed,
            "Confined account file helper is unavailable on this host",
        )
    })?;
    Ok(crate::directory_privacy::ConfinedFiles {
        runner,
        executor: &st.executor,
        account: acc,
        disk_quota_mb: st
            .store
            .get_plan(&acc.account.plan_id)
            .ok()
            .flatten()
            .map(|p| acc.effective_resources(&p).disk_mb)
            .unwrap_or(xpanel_core::Limit::Unlimited),
    })
}

fn roots(
    st: &crate::routes::AgentAppState,
    acc: &crate::ports::AccountRecord,
) -> Result<Vec<(String, String)>> {
    let domains = st.store.list_domains(Some(&acc.account.id))?;
    let ctx = crate::directory_privacy::Context {
        account_id: &acc.account.id,
        username: &acc.account.username,
        home: &acc.account.home,
        status: acc.account.status,
        engine: None,
        domains: &domains,
    };
    Ok(crate::directory_privacy::document_roots(&ctx))
}

/// Re-renders an account's folders; `path` alone also clears a folder that was just turned off.
pub async fn apply_account(
    st: &crate::routes::AgentAppState,
    acc: &crate::ports::AccountRecord,
    path: Option<&str>,
) -> Result<Vec<Value>> {
    let mut monitor = MONITOR.lock().await;
    apply_locked(&mut monitor, st, acc, path).await
}

async fn apply_locked(
    monitor: &mut Monitor,
    st: &crate::routes::AgentAppState,
    acc: &crate::ports::AccountRecord,
    path: Option<&str>,
) -> Result<Vec<Value>> {
    if acc.account.status != AccountStatus::Active {
        return Ok(Vec::new());
    }
    let folders = saved(st.store.root_dir(), &acc.account.username)?
        .map(|r| r.folders)
        .unwrap_or_default();
    let files = confined(st, acc)?;
    let roots = roots(st, acc)?;
    let notify = HostNotify {
        st,
        username: &acc.account.username,
    };
    let at = now();
    if let Some(p) = path.filter(|p| !folders.iter().any(|f| f.path == *p)) {
        monitor
            .apply_folder(
                &acc.account.id,
                &acc.account.username,
                None,
                p,
                &roots,
                &files,
                &notify,
                at,
            )
            .await?;
    }
    let mut out = Vec::new();
    for f in &folders {
        if let Some(v) = monitor
            .apply_folder(
                &acc.account.id,
                &acc.account.username,
                Some(f),
                &f.path,
                &roots,
                &files,
                &notify,
                at,
            )
            .await?
        {
            out.push(v);
        }
    }
    Ok(out)
}

pub async fn status(account_id: &str, folders: &[Folder]) -> Vec<Value> {
    MONITOR.lock().await.view(account_id, folders, now())
}

/// The fixed root-only auth log: a single-link regular file Apache created, never a symlink.
fn open_log(write: bool) -> std::io::Result<Option<(std::fs::File, std::fs::Metadata)>> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let file = match std::fs::OpenOptions::new()
        .read(!write)
        .write(write)
        .custom_flags(libc::O_NOFOLLOW)
        .open(xpanel_os::web_backend::APACHE_AUTH_LOG)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.uid() != 0 || meta.nlink() != 1 {
        return Err(std::io::Error::other(
            "the Apache auth log is not a protected file",
        ));
    }
    Ok(Some((file, meta)))
}

/// (inode, size, text) from `offset`, at most `max` bytes.
fn read_log(offset: u64, max: u64) -> std::io::Result<Option<(u64, u64, String)>> {
    use std::io::{Read, Seek};
    use std::os::unix::fs::MetadataExt;
    let Some((mut file, meta)) = open_log(false)? else {
        return Ok(None);
    };
    let len = max.min(meta.len().saturating_sub(offset));
    file.seek(std::io::SeekFrom::Start(offset))?;
    let mut buf = Vec::with_capacity(len as usize);
    file.take(len).read_to_end(&mut buf)?;
    Ok(Some((
        meta.ino(),
        meta.len(),
        String::from_utf8_lossy(&buf).into_owned(),
    )))
}

/// The minute tick: read new auth log lines, update windows, apply folders whose offenders changed.
pub async fn tick(st: &crate::routes::AgentAppState) -> Result<String> {
    let io = |e: std::io::Error| fail(ErrorCode::ServiceUnavailable, &format!("auth log: {e}"));
    let mut monitor = MONITOR.lock().await;
    let mut watched = Vec::new();
    let mut accounts = Vec::new();
    for acc in st.store.list_account_records().unwrap_or_default() {
        let Ok(Some(record)) = saved(st.store.root_dir(), &acc.account.username) else {
            continue;
        };
        if acc.account.status != AccountStatus::Active || record.folders.is_empty() {
            continue;
        }
        watched.push(Watched {
            account_id: acc.account.id.clone(),
            folders: record.folders,
            roots: roots(st, &acc)?,
        });
        accounts.push(acc);
    }
    let Some((ino, size, text)) = read_log(monitor.offset.unwrap_or(0), MAX_READ).map_err(io)?
    else {
        return Ok("no auth log".into());
    };
    if watched.is_empty() {
        // Nothing reads the log now; it still stays bounded, and the next watcher starts near the end.
        monitor.offset = None;
        if size >= ROTATE_AT
            && let Some((f, _)) = open_log(true).map_err(io)?
        {
            f.set_len(0).map_err(io)?;
        }
        return Ok("no folders".into());
    }
    let at = now();
    // First read after start or a rotated log: begin at most one read size before the end.
    if monitor
        .offset
        .is_none_or(|o| ino != monitor.ino || size < o)
    {
        monitor.ino = ino;
        let start = size.saturating_sub(MAX_READ);
        let text = if start == monitor.offset.unwrap_or(0) {
            text
        } else {
            read_log(start, MAX_READ)
                .map_err(io)?
                .map(|c| c.2)
                .unwrap_or_default()
        };
        monitor.offset = Some(start);
        monitor.consume(&text, &watched, start > 0, at);
    } else {
        monitor.consume(&text, &watched, false, at);
    }
    let mut applied = 0;
    for (w, acc) in watched.iter().zip(&accounts) {
        if monitor.changed(w, at) && apply_locked(&mut monitor, st, acc, None).await.is_ok() {
            applied += 1;
        }
    }
    if let Some(o) = monitor.offset.filter(|o| *o >= ROTATE_AT)
        && read_log(o, 1).map_err(io)?.is_some_and(|c| c.1 == o)
        && let Some((f, _)) = open_log(true).map_err(io)?
    {
        f.set_len(0).map_err(io)?;
        monitor.offset = Some(0);
    }
    Ok(format!(
        "{} accounts watched, {applied} updated",
        watched.len()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct Mem {
        files: RefCell<BTreeMap<String, String>>,
        alerts: RefCell<Vec<String>>,
        audits: RefCell<Vec<String>>,
    }

    impl PrivacyFiles for Mem {
        async fn relabel_passwords(&self) -> Result<()> {
            Ok(())
        }
        async fn read(&self, path: &str) -> Result<Option<Text>> {
            Ok(self.files.borrow().get(path).map(|c| Text {
                content: c.clone(),
                mtime: "m".into(),
            }))
        }
        async fn list(&self, _: &str) -> Result<Option<Vec<(String, bool)>>> {
            Ok(None)
        }
        async fn mkdir(&self, _: &str) -> Result<()> {
            Ok(())
        }
        async fn write(
            &self,
            path: &str,
            content: Option<&str>,
            _: Option<&Text>,
            _: u32,
        ) -> Result<()> {
            match content {
                Some(c) => self
                    .files
                    .borrow_mut()
                    .insert(path.to_owned(), c.to_owned()),
                None => self.files.borrow_mut().remove(path),
            };
            Ok(())
        }
    }

    impl Notify for Mem {
        async fn alert(&self, to: &str, subject: &str, _: &str) -> Result<()> {
            self.alerts.borrow_mut().push(format!("{to} {subject}"));
            Ok(())
        }
        async fn audit(&self, path: &str, users: &[String], disabled: bool, alert: &str) {
            self.audits
                .borrow_mut()
                .push(format!("{path} {users:?} {disabled} {alert}"));
        }
    }

    const HASH: &str = "$6$abcdefghijklmnop$aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn a_user_over_the_limit_in_two_hours_is_redirected_disabled_and_reported() {
        let folder = parse_folder(&json!({ "path": "public_html/members", "maxLogins": 2, "redirectUrl": "https://example.com/stop", "alertEmail": "ops@example.com", "disableUsers": true })).unwrap();
        let files = Mem::default();
        files.files.borrow_mut().insert(
            "public_html/members/.htaccess".into(),
            "# BEGIN xPanel directory-privacy\nAuthType Basic\n# END xPanel directory-privacy\n"
                .into(),
        );
        files.files.borrow_mut().insert(
            ".htpasswds/public_html/members/passwd".into(),
            format!("carol:{HASH}\ndave:{HASH}\n"),
        );
        let watched = [Watched {
            account_id: "a".into(),
            folders: vec![folder.clone()],
            roots: vec![("example.com".into(), "public_html".into())],
        }];
        let now = 1_800_000_000;
        let line = |at: i64, ip: &str, status: u16, user: &str| {
            format!("{at}\texample.com\t{ip}\t{status}\t{user}\t/members/x.html\n")
        };
        let mut log = String::new();
        for (i, ip) in ["10.0.0.1", "10.0.0.2", "10.0.0.3"].iter().enumerate() {
            log.push_str(&line(now - 60 * i as i64, ip, 200, "carol"));
        }
        log.push_str(&line(now - WINDOW_SECS - 10, "10.0.0.9", 200, "dave"));
        log.push_str(&line(now, "10.0.0.8", 401, "dave"));
        log.push_str(&line(now, "10.0.0.7", 200, "dave"));
        let mut m = Monitor::default();
        m.consume(&log, &watched, false, now);
        assert_eq!(m.flagged("a", &folder, now), ["carol"]);
        assert!(m.changed(&watched[0], now));
        fn block_on<T: std::future::Future>(f: T) -> T::Output {
            tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap()
                .block_on(f)
        }
        let v = block_on(m.apply_folder(
            "a",
            "alice",
            Some(&folder),
            &folder.path,
            &watched[0].roots,
            &files,
            &files,
            now,
        ))
        .unwrap()
        .unwrap();
        assert_eq!(
            (
                v["state"].as_str(),
                v["flagged"].clone(),
                v["disabled"].clone()
            ),
            (Some("applied"), json!(["carol"]), json!(["carol"]))
        );
        let htaccess = files.files.borrow()["public_html/members/.htaccess"].clone();
        assert!(htaccess.starts_with("# BEGIN xPanel leech-protection\nRewriteEngine On\nRewriteCond %{REMOTE_USER} ^(?:carol)$\nRewriteRule ^ https://example.com/stop [R=302,L]\n# END xPanel leech-protection\n"), "{htaccess}");
        assert!(crate::htaccess_policy::inspect(&htaccess).unwrap().valid);
        assert!(
            files.files.borrow()[".htpasswds/public_html/members/passwd"].starts_with("carol:!$6$")
        );
        assert_eq!(
            *files.alerts.borrow(),
            ["ops@example.com Leech protection: carol on alice"]
        );
        assert_eq!(
            *files.audits.borrow(),
            [r#"public_html/members ["carol"] true sent"#]
        );
        // Two hours later the window is empty: the block goes, the user stays disabled.
        assert!(!m.changed(&watched[0], now));
        block_on(m.apply_folder(
            "a",
            "alice",
            Some(&folder),
            &folder.path,
            &watched[0].roots,
            &files,
            &files,
            now + WINDOW_SECS + 1,
        ))
        .unwrap();
        assert!(!files.files.borrow()["public_html/members/.htaccess"].contains("leech"));
        assert_eq!(files.alerts.borrow().len(), 1);
    }

    #[test]
    fn settings_and_log_lines_are_strict() {
        let bad = parse_folder(&json!({ "path": "../x", "maxLogins": 0, "redirectUrl": "ftp://x", "alertEmail": "a b@c", "disableUsers": 1 })).unwrap_err();
        assert_eq!(bad.detail["fields"].as_array().unwrap().len(), 5);
        assert!(parse_log_line("1800000000\texample.com\t10.0.0.1\t200\tcarol\t/x").is_some());
        // The site of a wildcard with a folder of its own, as directory privacy names it.
        let wild = parse_log_line("1800000000\t_wildcard_.example.com\t10.0.0.1\t200\tcarol\t/x");
        assert_eq!(wild.unwrap().vhost, "*.example.com");
        assert!(parse_log_line("1800000000\t_x_.example.com\t10.0.0.1\t200\tcarol\t/x").is_none());
        assert!(parse_log_line("1800000000\tEXAMPLE.com\t10.0.0.1\t200\tcarol\t/x").is_none());
        assert!(parse_log_line("1800000000\texample.com\t10.0.0.1\t200\tca rol\t/x").is_none());
        assert!(
            read_record(
                &json!({ "version": 1, "folders": [], "updatedAt": "2026-12-16T00:00:00Z" })
            )
            .is_some()
        );
        assert!(read_record(&json!({ "version": 1, "folders": [], "updatedAt": "x" })).is_none());
    }
}
