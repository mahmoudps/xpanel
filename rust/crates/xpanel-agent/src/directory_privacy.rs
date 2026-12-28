//! Directory Privacy, laid out as cPanel does: the folder's `.htaccess` carries the Basic auth
//! block and `~/.htpasswds/<folder>/passwd` the users, outside every document root. Every read
//! and write goes through the confined account file helper, which runs as the account, resolves
//! paths beneath the home without following symlinks and leaves the files owned by the account.

use serde_json::{Value, json};
use xpanel_core::{AccountStatus, DomainKind, Engine, ErrorCode, Result, SiteType, XpanelError};

use crate::htaccess_blocks::{Htaccess, SITE_RULES};
use crate::ports::DomainRecord as Domain;

pub const HTPASSWDS_DIR: &str = ".htpasswds";
pub const MAX_USERS: usize = 100;
pub const MAX_DIRECTORIES: usize = 100;
const MAX_WALK: usize = 256;
const HTACCESS_MAX_BYTES: usize = 64 * 1024;
pub(crate) const BLOCK: &str = "directory-privacy";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Text {
    pub content: String,
    pub mtime: String,
}

/// The account file operations this tool needs; the host runs them through the confined helper.
pub(crate) trait PrivacyFiles {
    /// `None` when the file does not exist.
    async fn read(&self, path: &str) -> Result<Option<Text>>;
    /// Entries as (name, is_directory); `None` when the folder does not exist.
    async fn list(&self, path: &str) -> Result<Option<Vec<(String, bool)>>>;
    /// Creates one folder; an existing folder is fine.
    async fn mkdir(&self, path: &str) -> Result<()>;
    /// Replaces (or removes, with `None`) a file only while it still matches `before`.
    async fn write(
        &self,
        path: &str,
        content: Option<&str>,
        before: Option<&Text>,
        mode: u32,
    ) -> Result<()>;
    /// Gives `~/.htpasswds` and its tree the type Apache may read, where SELinux labels files.
    async fn relabel_passwords(&self) -> Result<()>;
}

trait Detail {
    fn detail(self, key: &str, value: Value) -> Self;
}

impl Detail for XpanelError {
    fn detail(mut self, key: &str, value: Value) -> Self {
        self.detail.insert(key.to_owned(), value);
        self
    }
}

fn fail(code: ErrorCode, message: &str) -> XpanelError {
    XpanelError::new(code, message).detail("stateChanged", json!(false))
}

fn field(message: &str, name: &str, code: &str) -> XpanelError {
    fail(ErrorCode::Validation, message).detail("fields", json!([{ "field": name, "code": code }]))
}

fn crypt64(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'.' || b == b'/'
}

fn crypt64_len(s: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&s.len()) && s.bytes().all(crypt64)
}

/// Hashes Apache verifies: bcrypt and apr1 natively, SHA-256/512-crypt, MD5-crypt and DES through
/// crypt(3) on Linux, and `{SHA}`. A leading `!` is a disabled user: no password matches it.
pub fn is_htpasswd_hash(value: &str) -> bool {
    let v = value.strip_prefix('!').unwrap_or(value);
    if let Some(rest) = v
        .strip_prefix("$2a$")
        .or_else(|| v.strip_prefix("$2b$"))
        .or_else(|| v.strip_prefix("$2y$"))
    {
        return rest.len() == 56
            && rest.as_bytes()[..2].iter().all(u8::is_ascii_digit)
            && rest.as_bytes()[2] == b'$'
            && crypt64_len(&rest[3..], 53, 53);
    }
    if let Some(rest) = v.strip_prefix("$5$").or_else(|| v.strip_prefix("$6$")) {
        let rest = match rest.strip_prefix("rounds=") {
            Some(r) => match r.split_once('$') {
                Some((n, tail))
                    if (1..=9).contains(&n.len()) && n.bytes().all(|b| b.is_ascii_digit()) =>
                {
                    tail
                }
                _ => return false,
            },
            None => rest,
        };
        return matches!(rest.split_once('$'), Some((salt, hash)) if crypt64_len(salt, 1, 16) && crypt64_len(hash, 43, 86));
    }
    if let Some(rest) = v.strip_prefix("$apr1$").or_else(|| v.strip_prefix("$1$")) {
        return matches!(rest.split_once('$'), Some((salt, hash)) if crypt64_len(salt, 1, 8) && crypt64_len(hash, 22, 22));
    }
    if let Some(rest) = v.strip_prefix("{SHA}") {
        return rest.len() == 28
            && rest.ends_with('=')
            && rest[..27]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/');
    }
    is_des_hash(v)
}

/// The DES form of crypt(3): 13 characters, and 11 more for each further 8 of a password that it
/// took as a whole.
pub(crate) fn is_des_hash(value: &str) -> bool {
    crypt64_len(value, 13, 178) && value.len() % 11 == 2
}

pub fn is_htpasswd_username(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// A new password arrives from the API as a SHA-512-crypt hash; plaintext never reaches the agent.
fn is_new_password_hash(value: &str) -> bool {
    matches!(value.strip_prefix("$6$").and_then(|r| r.split_once('$')),
        Some((salt, hash)) if crypt64_len(salt, 16, 16) && crypt64_len(hash, 86, 86))
}

/// Strict `user:hash` lines; any other line makes the file unmanageable rather than reinterpreted.
pub fn parse_htpasswd(content: &str) -> Option<Vec<(String, String)>> {
    let mut entries: Vec<(String, String)> = Vec::new();
    let body = content.strip_suffix('\n').unwrap_or(content);
    if body.is_empty() {
        return Some(entries);
    }
    for line in body.split('\n') {
        let (user, hash) = line.split_once(':')?;
        if !is_htpasswd_username(user)
            || !is_htpasswd_hash(hash)
            || entries.iter().any(|(u, _)| u == user)
        {
            return None;
        }
        entries.push((user.to_owned(), hash.to_owned()));
    }
    Some(entries)
}

/// Account-relative folder: canonical segments, never hidden at the top (keeps `.htpasswds` out).
pub fn assert_folder(value: &str) -> Result<&str> {
    let ok = !value.is_empty()
        && value.len() <= 512
        && !value.starts_with('.')
        && value.split('/').all(|seg| {
            !seg.is_empty()
                && seg != "."
                && seg != ".."
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        });
    if ok {
        Ok(value)
    } else {
        Err(field(
            "the folder must be a canonical path inside the account home",
            "path",
            "path",
        ))
    }
}

fn assert_auth_name(value: &str, enabled: bool) -> Result<()> {
    if value.len() > 128
        || value
            .chars()
            .any(|c| c.is_control() || c == '"' || c == '\\')
        || value.trim() != value
        || (enabled && value.is_empty())
    {
        return Err(field(
            "the protected area name is 1 to 128 characters without quotes or backslashes",
            "authName",
            "invalid",
        ));
    }
    Ok(())
}

pub fn passwd_path(folder: &str) -> String {
    format!("{HTPASSWDS_DIR}/{folder}/passwd")
}

/// The `.htaccess` block body. Apache reads an `<If>` section after every other one, those of the
/// folders below included: no `Require` there lets a visitor in without the password, and what they
/// refuse stays refused. A `Satisfy Any` still would: with `satisfy_all` the password counts instead
/// of every Order, Allow, Deny and Satisfy line.
pub fn render_block(home: &str, folder: &str, auth_name: &str, satisfy_all: bool) -> Vec<String> {
    let mut lines = vec!["<If \"true\">".to_owned()];
    lines.extend(password_lines(home, folder, auth_name));
    lines.push("AuthMerging And".to_owned());
    if satisfy_all {
        lines.extend(SATISFY_ALL.map(str::to_owned));
    }
    lines.push("</If>".to_owned());
    lines
}

const SATISFY_ALL: [&str; 3] = [
    "<IfModule mod_access_compat.c>",
    "Satisfy All",
    "</IfModule>",
];

fn password_lines(home: &str, folder: &str, auth_name: &str) -> [String; 4] {
    [
        "AuthType Basic".to_owned(),
        format!("AuthName \"{auth_name}\""),
        format!("AuthUserFile \"{home}/{}\"", passwd_path(folder)),
        "Require valid-user".to_owned(),
    ]
}

/// Whether the policy of a hand-edited `.htaccess` lets `line` stand in the block.
pub fn is_section_line(line: &str) -> bool {
    ["<If \"true\">", "AuthMerging And", "</If>"].contains(&line) || SATISFY_ALL.contains(&line)
}

/// A block of this panel as it stands in a file.
struct Block<'a> {
    auth_name: &'a str,
    /// Blocks written before the section existed are the four lines alone: an access rule beside
    /// one opens the folder.
    section: bool,
    satisfy_all: bool,
}

impl<'a> Block<'a> {
    /// `None` for a block edited by hand, which is reported and never reinterpreted.
    fn read(home: &str, folder: &str, lines: &[&'a str]) -> Option<Self> {
        let auth_name = lines
            .iter()
            .find_map(|l| l.strip_prefix("AuthName \"")?.strip_suffix('"'))
            .filter(|n| assert_auth_name(n, true).is_ok())?;
        let is = |body: &[String]| body.iter().map(String::as_str).eq(lines.iter().copied());
        let satisfy_all = is(&render_block(home, folder, auth_name, true));
        let section = satisfy_all || is(&render_block(home, folder, auth_name, false));
        (section || is(&password_lines(home, folder, auth_name))).then_some(Self {
            auth_name,
            section,
            satisfy_all,
        })
    }
}

pub fn render_passwd(users: &[(String, String)]) -> String {
    users.iter().map(|(u, h)| format!("{u}:{h}\n")).collect()
}

pub struct Context<'a> {
    pub account_id: &'a str,
    pub username: &'a str,
    pub home: &'a str,
    pub status: AccountStatus,
    pub engine: Option<Engine>,
    pub domains: &'a [Domain],
}

/// Account-relative document roots of the active file-backed sites, longest first. A wildcard's own
/// folder is one of them, under the wildcard's name.
pub fn document_roots(ctx: &Context<'_>) -> Vec<(String, String)> {
    let prefix = format!("{}/", ctx.home);
    let mut roots: Vec<(String, String)> = ctx
        .domains
        .iter()
        .filter(|d| {
            d.account_id == ctx.account_id
                && !d.suspended
                && matches!(d.site_type, SiteType::Php | SiteType::Static)
        })
        .flat_map(|d| {
            let own = (d.kind != DomainKind::Alias).then(|| (d.name.clone(), d.served_folder()));
            let wildcard = d.wildcard_doc_root.clone();
            own.into_iter()
                .chain(wildcard.map(|root| (format!("*.{}", d.name), root)))
        })
        .filter_map(|(name, served)| {
            let rel = served.strip_prefix(&prefix)?.trim_end_matches('/');
            (!rel.is_empty() && !rel.split('/').any(|s| s == ".." || s.is_empty()))
                .then(|| (name, rel.to_owned()))
        })
        .collect();
    roots.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
    roots
}

fn served_at(roots: &[(String, String)], folder: &str) -> Option<Value> {
    roots
        .iter()
        .find(|(_, root)| folder == root || folder.starts_with(&format!("{root}/")))
        .map(|(domain, root)| {
            let path = if folder == root {
                "/".to_owned()
            } else {
                format!("/{}/", &folder[root.len() + 1..])
            };
            json!({ "domain": domain, "path": path })
        })
}

struct FolderState {
    htaccess: Option<Text>,
    passwd: Option<Text>,
}

async fn folder_state<F: PrivacyFiles>(files: &F, folder: &str) -> Result<FolderState> {
    Ok(FolderState {
        htaccess: files.read(&format!("{folder}/.htaccess")).await?,
        passwd: files.read(&passwd_path(folder)).await?,
    })
}

fn revision(account_id: &str, folder: &str, state: &FolderState) -> String {
    let text = |t: &Option<Text>| {
        t.as_ref()
            .map(|t| json!({ "content": t.content, "mtime": t.mtime }))
    };
    let doc = json!({
        "accountId": account_id,
        "path": folder,
        "htaccess": text(&state.htaccess),
        "passwd": text(&state.passwd),
    });
    xpanel_os::crypto::sha256_hex(doc.to_string().as_bytes())
}

fn project(
    ctx: &Context<'_>,
    roots: &[(String, String)],
    folder: &str,
    state: &FolderState,
) -> Value {
    let doc = Htaccess::parse(state.htaccess.as_ref().map_or("", |t| t.content.as_str()));
    let mut conflict = doc
        .conflict
        .map(|(code, line)| json!({ "code": code, "line": line }));
    let (mut enabled, mut auth_name, mut directives) = (false, String::new(), Vec::new());
    let mut lets_in = doc.access_rules;
    if conflict.is_none()
        && let Some(lines) = doc.block_lines(BLOCK)
    {
        if let Some(block) = Block::read(ctx.home, folder, &lines) {
            enabled = true;
            auth_name = block.auth_name.to_owned();
            if block.section {
                lets_in = match doc.satisfy {
                    line @ 1.. if !block.satisfy_all => line,
                    _ => doc.conditional_access,
                };
            }
            directives = lines.iter().map(|l| (*l).to_owned()).collect();
        } else {
            let line = doc.block_line(BLOCK).unwrap_or(0);
            conflict = Some(json!({ "code": "block_modified", "line": line }));
        }
    }
    if conflict.is_none()
        && let Some(line) = doc.block_line(SITE_RULES)
        && doc
            .site_rules(enabled)
            .is_none_or(|own| own != doc.block_lines(SITE_RULES).unwrap_or_default())
    {
        conflict = Some(json!({ "code": "block_modified", "line": line }));
    }
    if conflict.is_none() && lets_in > 0 {
        conflict = Some(json!({ "code": "access_rules_present", "line": lets_in }));
    }
    let entries = match &state.passwd {
        Some(t) => parse_htpasswd(&t.content),
        None => Some(Vec::new()),
    };
    if conflict.is_none() && entries.is_none() {
        conflict = Some(json!({ "code": "passwd_unrecognized" }));
    }
    let url = served_at(roots, folder);
    if conflict.is_none() && url.is_none() {
        conflict = Some(json!({ "code": "outside_document_root" }));
    }
    let users: Vec<String> = entries
        .unwrap_or_default()
        .into_iter()
        .map(|(u, _)| u)
        .collect();
    json!({
        "path": folder,
        "enabled": enabled,
        "authName": auth_name,
        "users": users,
        "revision": revision(ctx.account_id, folder, state),
        "conflict": conflict,
        "directives": directives,
        "url": url,
    })
}

/// Folders that have a password file under `~/.htpasswds`, by a bounded walk of that tree only.
async fn protected_folders<F: PrivacyFiles>(files: &F) -> Result<Vec<String>> {
    let mut found = Vec::new();
    let mut queue = std::collections::VecDeque::from([HTPASSWDS_DIR.to_owned()]);
    let mut visited = 0;
    while let Some(dir) = queue.pop_front() {
        visited += 1;
        if visited > MAX_WALK {
            return Err(fail(
                ErrorCode::LimitExceeded,
                "the .htpasswds tree has too many folders",
            ));
        }
        let Some(entries) = files.list(&dir).await? else {
            continue;
        };
        for (name, is_dir) in entries {
            if is_dir {
                queue.push_back(format!("{dir}/{name}"));
            } else if name == "passwd" && dir != HTPASSWDS_DIR {
                let folder = &dir[HTPASSWDS_DIR.len() + 1..];
                if assert_folder(folder).is_ok() {
                    found.push(folder.to_owned());
                }
            }
        }
    }
    if found.len() > MAX_DIRECTORIES {
        return Err(fail(
            ErrorCode::LimitExceeded,
            "more than 100 protected folders",
        ));
    }
    found.sort();
    Ok(found)
}

/// Points the password files of every protected folder at the home the account moved to.
pub(crate) async fn move_home_paths<F: PrivacyFiles>(
    files: &F,
    from: &str,
    to: &str,
) -> Result<()> {
    let (old, new) = (
        format!("AuthUserFile \"{from}/"),
        format!("AuthUserFile \"{to}/"),
    );
    for folder in protected_folders(files).await? {
        let path = format!("{folder}/.htaccess");
        if let Some(text) = files.read(&path).await?
            && text.content.contains(&old)
        {
            let next = text.content.replace(&old, &new);
            let mode = xpanel_core::protocol::MAX_FILE_MODE;
            files.write(&path, Some(&next), Some(&text), mode).await?;
        }
    }
    Ok(())
}

fn exact_keys(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> bool {
    obj.len() == keys.len() && keys.iter().all(|k| obj.contains_key(*k))
}

/// Reads or saves one folder. The API already hashed every new password.
pub(crate) async fn run<F: PrivacyFiles>(
    ctx: &Context<'_>,
    files: &F,
    body: &Value,
) -> Result<Value> {
    let roots = document_roots(ctx);
    let reason = if ctx.engine != Some(Engine::Apache) {
        Some("engine")
    } else if ctx.status != AccountStatus::Active {
        Some("inactive")
    } else {
        None
    };
    let view = |directories: Vec<Value>, application: Value| {
        json!({
            "context": { "accountId": ctx.account_id, "username": ctx.username },
            "roots": roots.iter().map(|(d, p)| json!({ "domain": d, "path": p })).collect::<Vec<_>>(),
            "capabilities": { "canSave": reason.is_none(), "reason": reason },
            "directories": directories,
            "application": application,
        })
    };
    let obj = body.as_object().ok_or_else(|| {
        fail(
            ErrorCode::Validation,
            "directory privacy request must be an object",
        )
    })?;
    if obj.get("op") == Some(&json!("read")) && exact_keys(obj, &["op", "path"]) {
        let folders = match obj.get("path") {
            Some(Value::String(p)) => vec![assert_folder(p)?.to_owned()],
            Some(Value::Null) => protected_folders(files).await?,
            _ => return Err(field("path must be a folder or null", "path", "path")),
        };
        let mut directories = Vec::with_capacity(folders.len());
        for folder in &folders {
            directories.push(project(
                ctx,
                &roots,
                folder,
                &folder_state(files, folder).await?,
            ));
        }
        let read = json!({ "status": "read", "httpStatus": null, "protectionVerified": null, "nativeQualified": false });
        return Ok(view(directories, read));
    }
    if obj.get("op") != Some(&json!("save"))
        || !exact_keys(
            obj,
            &[
                "op",
                "path",
                "expectedRevision",
                "enabled",
                "authName",
                "users",
            ],
        )
    {
        return Err(fail(
            ErrorCode::Validation,
            "unsupported directory privacy request",
        ));
    }
    let folder = assert_folder(obj["path"].as_str().unwrap_or_default())?;
    let expected = obj["expectedRevision"].as_str().unwrap_or_default();
    if expected.len() != 64
        || !expected
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(field(
            "a current folder revision is required",
            "expectedRevision",
            "revision",
        ));
    }
    let enabled = obj["enabled"]
        .as_bool()
        .ok_or_else(|| field("enabled must be true or false", "enabled", "type"))?;
    let auth_name = obj["authName"]
        .as_str()
        .ok_or_else(|| field("the protected area name must be text", "authName", "type"))?;
    assert_auth_name(auth_name, enabled)?;
    let raw_users = obj["users"]
        .as_array()
        .filter(|u| u.len() <= MAX_USERS)
        .ok_or_else(|| field("a folder holds at most 100 users", "users", "too_many"))?;
    let mut requested: Vec<(String, Option<String>)> = Vec::with_capacity(raw_users.len());
    for (i, user) in raw_users.iter().enumerate() {
        let name = user
            .as_object()
            .filter(|u| exact_keys(u, &["username", "passwordHash"]))
            .and_then(|u| u["username"].as_str())
            .filter(|n| is_htpasswd_username(n) && !requested.iter().any(|(r, _)| r == n))
            .ok_or_else(|| {
                field(
                    "each user needs a unique name of letters, digits, dot, dash or underscore",
                    &format!("users.{i}.username"),
                    "username",
                )
            })?;
        let hash = match &user["passwordHash"] {
            Value::Null => None,
            Value::String(h) if is_new_password_hash(h) => Some(h.clone()),
            _ => {
                return Err(field(
                    "new passwords arrive as SHA-512-crypt hashes",
                    &format!("users.{i}.passwordHash"),
                    "hash",
                ));
            }
        };
        requested.push((name.to_owned(), hash));
    }

    let state = folder_state(files, folder).await?;
    let current = project(ctx, &roots, folder, &state);
    if current["revision"] != json!(expected) {
        return Err(fail(
            ErrorCode::Conflict,
            "the folder changed; read it before saving",
        ));
    }
    if let Some(reason) = reason {
        return Err(fail(
            ErrorCode::PreconditionFailed,
            "directory privacy cannot be saved now",
        )
        .detail("reason", json!(reason)));
    }
    if !current["conflict"].is_null() {
        return Err(fail(
            ErrorCode::PreconditionFailed,
            "this folder needs review before its protection can change",
        )
        .detail("conflict", current["conflict"].clone()));
    }
    if files.list(folder).await?.is_none() {
        return Err(fail(ErrorCode::NotFound, "the folder does not exist"));
    }
    let existing = state
        .passwd
        .as_ref()
        .and_then(|t| parse_htpasswd(&t.content))
        .unwrap_or_default();
    let mut users = Vec::with_capacity(requested.len());
    for (i, (name, hash)) in requested.into_iter().enumerate() {
        let hash = hash
            .or_else(|| {
                existing
                    .iter()
                    .find(|(u, _)| *u == name)
                    .map(|(_, h)| h.clone())
            })
            .ok_or_else(|| {
                field(
                    "a password is required for a new user",
                    &format!("users.{i}.password"),
                    "required",
                )
            })?;
        users.push((name, hash));
    }

    let htaccess_path = format!("{folder}/.htaccess");
    let before = state.htaccess.as_ref().map(|t| t.content.as_str());
    let doc = Htaccess::parse(before.unwrap_or(""));
    let satisfy_all = doc.satisfy > 0
        || (doc.block_lines(BLOCK))
            .and_then(|lines| Block::read(ctx.home, folder, &lines))
            .is_some_and(|block| block.satisfy_all);
    let body_lines = match enabled {
        true => render_block(ctx.home, folder, auth_name, satisfy_all),
        false => Vec::new(),
    };
    let merged = Htaccess::parse(&doc.with_block(BLOCK, &body_lines));
    let merged = merged.with_block(SITE_RULES, &merged.site_rules(enabled).unwrap_or_default());
    let htaccess_after = (!merged.is_empty()).then_some(merged);
    if htaccess_after
        .as_ref()
        .is_some_and(|c| c.len() > HTACCESS_MAX_BYTES)
    {
        return Err(fail(
            ErrorCode::LimitExceeded,
            "the .htaccess file would exceed 64 KiB",
        ));
    }
    // The password file stays while the folder is protected or still lists users (as cPanel does).
    let passwd_after = (enabled || !users.is_empty()).then(|| render_passwd(&users));
    let passwd_file = passwd_path(folder);

    let write_passwd = async || -> Result<()> {
        if passwd_after.as_deref() == state.passwd.as_ref().map(|t| t.content.as_str()) {
            return Ok(());
        }
        if passwd_after.is_some() {
            let mut dir = String::new();
            for seg in passwd_file
                .split('/')
                .collect::<Vec<_>>()
                .split_last()
                .map_or(&[][..], |(_, d)| d)
            {
                if !dir.is_empty() {
                    dir.push('/');
                }
                dir.push_str(seg);
                files.mkdir(&dir).await?;
            }
        }
        files
            .write(
                &passwd_file,
                passwd_after.as_deref(),
                state.passwd.as_ref(),
                0o640,
            )
            .await
    };
    let write_passwd = async || -> Result<()> {
        let created = passwd_after.is_some() && state.passwd.is_none();
        write_passwd().await?;
        if created {
            files.relabel_passwords().await?;
        }
        Ok(())
    };
    let write_htaccess = async || -> Result<()> {
        if htaccess_after.as_deref() == before {
            return Ok(());
        }
        files
            .write(
                &htaccess_path,
                htaccess_after.as_deref(),
                state.htaccess.as_ref(),
                xpanel_core::protocol::MAX_FILE_MODE,
            )
            .await
    };
    // Apache must never see a block whose password file is missing: the file goes first when
    // protecting, last when not.
    let outcome = if body_lines.is_empty() {
        match write_htaccess().await {
            Ok(()) => write_passwd().await,
            Err(e) => Err(e),
        }
    } else {
        match write_passwd().await {
            Ok(()) => write_htaccess().await,
            Err(e) => Err(e),
        }
    };
    let unknown = || {
        XpanelError::new(
            ErrorCode::ServiceUnavailable,
            "the protected folder outcome requires inspection; no retry was sent",
        )
        .detail("stateChanged", json!(true))
        .detail("verificationRequired", json!(true))
    };
    outcome.map_err(|e| {
        tracing::warn!(folder, error = %e, "directory privacy write failed");
        unknown()
    })?;
    let saved = folder_state(files, folder).await.map_err(|_| unknown())?;
    if saved.htaccess.as_ref().map(|t| &t.content) != htaccess_after.as_ref()
        || saved.passwd.as_ref().map(|t| &t.content) != passwd_after.as_ref()
    {
        return Err(unknown());
    }
    let application = json!({ "status": "saved", "httpStatus": null, "protectionVerified": null, "nativeQualified": false });
    Ok(view(
        vec![project(ctx, &roots, folder, &saved)],
        application,
    ))
}

/// The host side: each operation runs in the account's confined file helper.
pub(crate) struct ConfinedFiles<'a> {
    pub runner: &'a crate::account_files::AccountFileRunner,
    pub executor: &'a crate::executor::LinuxHostExecutor,
    pub account: &'a crate::ports::AccountRecord,
    pub disk_quota_mb: xpanel_core::Limit,
}

impl ConfinedFiles<'_> {
    async fn exec(
        &self,
        request: xpanel_core::protocol::AccountFileRequest,
    ) -> Result<Option<Value>> {
        match self
            .runner
            .execute_request(
                self.account,
                &self.account.account.home,
                self.disk_quota_mb,
                request,
            )
            .await
        {
            Ok(v) => Ok(Some(v)),
            Err(e) if e.code == ErrorCode::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
}

impl PrivacyFiles for ConfinedFiles<'_> {
    async fn read(&self, path: &str) -> Result<Option<Text>> {
        let request = xpanel_core::protocol::AccountFileRequest::Read {
            path: path.to_owned(),
        };
        Ok(self.exec(request).await?.map(|v| Text {
            content: v["content"].as_str().unwrap_or_default().to_owned(),
            mtime: v["mtime"].as_str().unwrap_or_default().to_owned(),
        }))
    }
    async fn list(&self, path: &str) -> Result<Option<Vec<(String, bool)>>> {
        let request = xpanel_core::protocol::AccountFileRequest::List {
            path: path.to_owned(),
            show_hidden: true,
        };
        Ok(self.exec(request).await?.map(|v| {
            v.as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter(|e| e["kind"] == "file" || e["kind"] == "directory")
                        .map(|e| {
                            let name = e["name"].as_str().unwrap_or_default().to_owned();
                            (name, e["kind"] == "directory")
                        })
                        .collect()
                })
                .unwrap_or_default()
        }))
    }
    async fn mkdir(&self, path: &str) -> Result<()> {
        let request = xpanel_core::protocol::AccountFileRequest::Mkdir {
            path: path.to_owned(),
            mode: 0o750,
        };
        match self.exec(request).await {
            Err(e) if e.code == ErrorCode::Conflict => Ok(()),
            other => other.map(|_| ()),
        }
    }
    async fn write(
        &self,
        path: &str,
        content: Option<&str>,
        before: Option<&Text>,
        mode: u32,
    ) -> Result<()> {
        let request = xpanel_core::protocol::AccountFileRequest::WriteChecked {
            path: path.to_owned(),
            content: content.unwrap_or_default().to_owned(),
            remove: content.is_none(),
            expected_exists: before.is_some(),
            expected_content: before.map(|t| t.content.clone()).unwrap_or_default(),
            expected_mtime: before.map(|t| t.mtime.clone()).unwrap_or_default(),
            mode,
        };
        self.exec(request)
            .await?
            .map(|_| ())
            .ok_or_else(|| fail(ErrorCode::NotFound, "the folder does not exist"))
    }
    async fn relabel_passwords(&self) -> Result<()> {
        // The helper creates the tree as the agent's domain, so it inherits the home's type, which
        // Apache may not read (AH01620).
        crate::selinux::relabel(
            self.executor,
            &self.account.account.username,
            &format!("{}/{HTPASSWDS_DIR}", self.account.account.home),
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::htaccess_blocks::site_rules;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    const HASH: &str = "$6$abcdefghijklmnop$aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    /// Home-relative files and folders, as the confined helper sees them.
    #[derive(Default)]
    struct MemFiles {
        files: RefCell<BTreeMap<String, (String, u32)>>,
        dirs: RefCell<Vec<String>>,
        /// The files, with their content, when each relabel ran.
        relabels: RefCell<Vec<BTreeMap<String, String>>>,
    }

    #[test]
    fn a_des_hash_is_kept_whatever_the_length_of_its_password() {
        for (length, kept) in [(12, false), (13, true), (23, false), (24, true), (35, true)] {
            assert_eq!(is_htpasswd_hash(&"a".repeat(length)), kept, "{length}");
        }
        assert!(is_htpasswd_hash(&"a".repeat(178)));
        assert!(!is_htpasswd_hash(&"a".repeat(189)));
        assert!(!is_htpasswd_hash(&"$".repeat(24)));
    }

    #[test]
    fn a_wildcards_folder_is_a_document_root_of_its_own() {
        let domain = |name: &str, kind: &str, wildcard: Option<&str>| -> Domain {
            let mut d = crate::staging::tests::domain(name, name, kind, "/home/alice/public_html");
            d.wildcard = true;
            d.wildcard_doc_root = wildcard.map(str::to_owned);
            d
        };
        let domains = [
            domain("a.example", "primary", Some("/home/alice/wild")),
            domain("b.example", "alias", Some("/home/alice/wild/b")),
            domain("c.example", "alias", None),
        ];
        let ctx = Context {
            account_id: &domains[0].account_id,
            username: "alice",
            home: "/home/alice",
            status: AccountStatus::Active,
            engine: None,
            domains: &domains,
        };
        let roots = document_roots(&ctx);
        let seen: Vec<(&str, &str)> = roots.iter().map(|(n, r)| (&**n, &**r)).collect();
        assert_eq!(
            seen,
            [
                ("a.example", "public_html"),
                ("*.b.example", "wild/b"),
                ("*.a.example", "wild"),
            ]
        );
    }

    #[tokio::test]
    async fn protected_folders_follow_the_home() {
        let files = MemFiles::default();
        for dir in [".htpasswds", ".htpasswds/public_html", "public_html"] {
            files.mkdir(dir).await.unwrap();
        }
        let block = |home: &str| render_block(home, "public_html", "Area", false).join("\n");
        let put = |path: &str, text: String| {
            files
                .files
                .borrow_mut()
                .insert(path.to_owned(), (text, 0o640));
        };
        put(".htpasswds/public_html/passwd", String::new());
        put("public_html/.htaccess", block("/home/alice"));
        move_home_paths(&files, "/home/alice", "/home2/alice")
            .await
            .unwrap();
        let saved = files.read("public_html/.htaccess").await.unwrap().unwrap();
        assert_eq!(saved.content, block("/home2/alice"));
    }

    impl PrivacyFiles for MemFiles {
        async fn read(&self, path: &str) -> Result<Option<Text>> {
            Ok(self.files.borrow().get(path).map(|(c, _)| Text {
                content: c.clone(),
                mtime: format!("m{}", c.len()),
            }))
        }
        async fn list(&self, path: &str) -> Result<Option<Vec<(String, bool)>>> {
            if !self.dirs.borrow().iter().any(|d| d == path) {
                return Ok(None);
            }
            let prefix = format!("{path}/");
            let mut out: Vec<(String, bool)> = Vec::new();
            for d in self.dirs.borrow().iter() {
                if let Some(rest) = d.strip_prefix(&prefix).filter(|r| !r.contains('/')) {
                    out.push((rest.to_owned(), true));
                }
            }
            for f in self.files.borrow().keys() {
                if let Some(rest) = f.strip_prefix(&prefix).filter(|r| !r.contains('/')) {
                    out.push((rest.to_owned(), false));
                }
            }
            Ok(Some(out))
        }
        async fn mkdir(&self, path: &str) -> Result<()> {
            let mut dirs = self.dirs.borrow_mut();
            if !dirs.iter().any(|d| d == path) {
                dirs.push(path.to_owned());
            }
            Ok(())
        }
        async fn write(
            &self,
            path: &str,
            content: Option<&str>,
            before: Option<&Text>,
            mode: u32,
        ) -> Result<()> {
            assert_eq!(
                self.read(path).await?,
                before.cloned(),
                "checked write preimage"
            );
            // The confined helper refuses any mode bit outside its ceiling.
            assert_eq!(
                mode & !xpanel_core::protocol::MAX_FILE_MODE,
                0,
                "mode {mode:o} for {path}"
            );
            match content {
                Some(c) => self
                    .files
                    .borrow_mut()
                    .insert(path.to_owned(), (c.to_owned(), mode)),
                None => self.files.borrow_mut().remove(path),
            };
            Ok(())
        }
        async fn relabel_passwords(&self) -> Result<()> {
            let present = self
                .files
                .borrow()
                .iter()
                .map(|(k, (c, _))| (k.clone(), c.clone()))
                .collect();
            self.relabels.borrow_mut().push(present);
            Ok(())
        }
    }

    fn domain(name: &str, doc_root: &str) -> Domain {
        serde_json::from_value(json!({
            "id": "d1", "accountId": "a1", "name": name, "kind": "primary",
            "docRoot": doc_root, "siteType": "php", "suspended": false
        }))
        .expect("domain fixture")
    }

    fn save(
        files: &MemFiles,
        ctx: &Context<'_>,
        revision: &str,
        enabled: bool,
        users: Value,
    ) -> Result<Value> {
        let body = json!({ "op": "save", "path": "public_html/private", "expectedRevision": revision,
            "enabled": enabled, "authName": "Staff only", "users": users });
        futures_executor(run(ctx, files, &body))
    }

    fn futures_executor<T>(f: impl std::future::Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime")
            .block_on(f)
    }

    #[test]
    fn protecting_a_folder_writes_the_password_file_outside_the_docroot_then_the_block() {
        let domains = vec![domain("example.com", "/home/alice/public_html")];
        let ctx = Context {
            account_id: "a1",
            username: "alice",
            home: "/home/alice",
            status: AccountStatus::Active,
            engine: Some(Engine::Apache),
            domains: &domains,
        };
        let files = MemFiles::default();
        files
            .dirs
            .borrow_mut()
            .push("public_html/private".to_owned());
        files.files.borrow_mut().insert(
            "public_html/private/.htaccess".to_owned(),
            ("Options -Indexes\r\n".to_owned(), 0o644),
        );
        let read = futures_executor(run(
            &ctx,
            &files,
            &json!({ "op": "read", "path": "public_html/private" }),
        ))
        .expect("read");
        let dir = &read["directories"][0];
        assert_eq!(
            dir["url"],
            json!({ "domain": "example.com", "path": "/private/" })
        );
        assert!(dir["conflict"].is_null(), "{dir}");
        let rev = dir["revision"].as_str().unwrap().to_owned();

        // A new user without a password is refused before any write.
        let err = save(
            &files,
            &ctx,
            &rev,
            true,
            json!([{ "username": "bob", "passwordHash": null }]),
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Validation);

        let saved = save(
            &files,
            &ctx,
            &rev,
            true,
            json!([{ "username": "bob", "passwordHash": HASH }]),
        )
        .expect("save");
        assert_eq!(saved["directories"][0]["enabled"], json!(true));
        assert_eq!(saved["directories"][0]["users"], json!(["bob"]));
        let stored = files.files.borrow().clone();
        assert_eq!(
            stored[".htpasswds/public_html/private/passwd"],
            (format!("bob:{HASH}\n"), 0o640)
        );
        // Apache reads the new password file before the block that names it exists.
        let relabels = files.relabels.borrow();
        assert_eq!(relabels.len(), 1);
        assert!(relabels[0].contains_key(".htpasswds/public_html/private/passwd"));
        assert!(
            !relabels[0]
                .get("public_html/private/.htaccess")
                .is_some_and(|c| c.contains("AuthUserFile"))
        );
        assert_eq!(
            stored["public_html/private/.htaccess"].0,
            "# BEGIN xPanel directory-privacy\r\n<If \"true\">\r\nAuthType Basic\r\nAuthName \"Staff only\"\r\n\
AuthUserFile \"/home/alice/.htpasswds/public_html/private/passwd\"\r\nRequire valid-user\r\n\
AuthMerging And\r\n</If>\r\n# END xPanel directory-privacy\r\nOptions -Indexes\r\n"
        );
        assert!(
            files
                .dirs
                .borrow()
                .iter()
                .any(|d| d == ".htpasswds/public_html/private")
        );

        // A stale revision is refused; turning protection off keeps the users and drops the block.
        assert_eq!(
            save(&files, &ctx, &rev, false, json!([])).unwrap_err().code,
            ErrorCode::Conflict
        );
        let rev = saved["directories"][0]["revision"]
            .as_str()
            .unwrap()
            .to_owned();
        let off = save(
            &files,
            &ctx,
            &rev,
            false,
            json!([{ "username": "bob", "passwordHash": null }]),
        )
        .expect("off");
        assert_eq!(off["directories"][0]["enabled"], json!(false));
        assert_eq!(
            files.files.borrow()["public_html/private/.htaccess"].0,
            "Options -Indexes\r\n"
        );
        assert!(
            files
                .files
                .borrow()
                .contains_key(".htpasswds/public_html/private/passwd")
        );

        let listed = futures_executor(run(&ctx, &files, &json!({ "op": "read", "path": null })))
            .expect("list");
        assert_eq!(
            listed["directories"][0]["path"],
            json!("public_html/private")
        );
    }

    #[test]
    fn the_line_that_opens_a_site_below_another_waits_while_its_own_folder_is_protected() {
        let domains = vec![domain("example.com", "/home/alice/public_html")];
        let ctx = Context {
            account_id: "a1",
            username: "alice",
            home: "/home/alice",
            status: AccountStatus::Active,
            engine: Some(Engine::Apache),
            domains: &domains,
        };
        let files = MemFiles::default();
        let folder = "public_html/private";
        files.dirs.borrow_mut().push(folder.to_owned());
        let path = format!("{folder}/.htaccess");
        let place = |text: &str| {
            let file = (text.to_owned(), 0o644);
            files.files.borrow_mut().insert(path.clone(), file);
        };
        let read = || {
            let op = json!({ "op": "read", "path": folder });
            futures_executor(run(&ctx, &files, &op)).unwrap()["directories"][0].clone()
        };
        let opened = Htaccess::parse("Options -Indexes\n")
            .with_block(SITE_RULES, &site_rules(true, true, false));
        place(&opened);
        let now = read();
        assert!(now["conflict"].is_null(), "{now}");
        let users = json!([{ "username": "bob", "passwordHash": HASH }]);
        save(
            &files,
            &ctx,
            now["revision"].as_str().unwrap(),
            true,
            users.clone(),
        )
        .unwrap();
        // One `Require` that lets everyone in would open the folder.
        let on = files.files.borrow()[&path].0.clone();
        let requires: Vec<&str> = on.lines().filter(|l| l.starts_with("Require")).collect();
        assert_eq!(requires, ["Require valid-user"]);
        let now = read();
        assert!(now["enabled"] == true && now["conflict"].is_null(), "{now}");
        save(
            &files,
            &ctx,
            now["revision"].as_str().unwrap(),
            false,
            users,
        )
        .unwrap();
        assert_eq!(files.files.borrow()[&path].0, opened);
        // The line beside a protection, and a line of someone's own in the block.
        place(&on.replace("# Require all granted", "Require all granted"));
        assert_eq!(read()["conflict"]["code"], "block_modified");
        place(&opened.replace("Require all granted", "Require ip 192.0.2.5"));
        assert_eq!(read()["conflict"]["code"], "block_modified");
    }

    #[test]
    fn hand_edits_access_rules_and_unsafe_input_are_refused() {
        let domains = vec![domain("example.com", "/home/alice/public_html")];
        let ctx = Context {
            account_id: "a1",
            username: "alice",
            home: "/home/alice",
            status: AccountStatus::Active,
            engine: Some(Engine::Apache),
            domains: &domains,
        };
        for bad in [
            "../etc",
            ".htpasswds/x",
            "/abs",
            "a//b",
            "a/./b",
            "public_html/a b",
        ] {
            assert!(assert_folder(bad).is_err(), "{bad}");
        }
        let files = MemFiles::default();
        files
            .dirs
            .borrow_mut()
            .push("public_html/private".to_owned());
        let place = |content: &str| {
            files.files.borrow_mut().insert(
                "public_html/private/.htaccess".to_owned(),
                (content.to_owned(), 0o644),
            );
            let read = futures_executor(run(
                &ctx,
                &files,
                &json!({ "op": "read", "path": "public_html/private" }),
            ))
            .unwrap();
            read["directories"][0]["conflict"]["code"].clone()
        };
        assert_eq!(
            place("Require all granted\n"),
            json!("access_rules_present")
        );
        assert_eq!(
            place(
                "# BEGIN xPanel directory-privacy\nAuthType Basic\nRequire all granted\n# END xPanel directory-privacy\n"
            ),
            json!("block_modified")
        );
        assert_eq!(
            place("# BEGIN xPanel directory-privacy\n"),
            json!("marker_unbalanced")
        );
        assert_eq!(
            place("# begin xpanel whatever\n"),
            json!("marker_malformed")
        );
        assert_eq!(
            place("<Files x>\nRequire all denied\n</Files>\n"),
            Value::Null
        );
        // Beside the four lines of an earlier release an access rule opens the folder; beside the
        // section only what Apache reads after it does.
        let block = |lines: &[String]| {
            let lines = lines.join("\n");
            format!("# BEGIN xPanel directory-privacy\n{lines}\n# END xPanel directory-privacy\n")
        };
        let four = block(&password_lines(
            "/home/alice",
            "public_html/private",
            "Area",
        ));
        let section = |all| {
            block(&render_block(
                "/home/alice",
                "public_html/private",
                "Area",
                all,
            ))
        };
        let (grant, either) = ("Require all granted\n", "Allow from all\nSatisfy Any\n");
        let later = "<If \"true\">\nRequire all granted\n</If>\n";
        for (text, open) in [
            (four.clone(), false),
            (four + grant, true),
            (section(false) + grant, false),
            (section(false) + either, true),
            (section(true) + either, false),
            (section(true) + later, true),
        ] {
            let said = place(&text);
            assert_eq!(said == json!("access_rules_present"), open, "{text}");
            assert_eq!(said.is_null(), !open, "{text}");
        }
        place("<Files x>\nRequire all denied\n</Files>\n");

        let rev = futures_executor(run(
            &ctx,
            &files,
            &json!({ "op": "read", "path": "public_html/private" }),
        ))
        .unwrap()["directories"][0]["revision"]
            .as_str()
            .unwrap()
            .to_owned();
        let quote = json!({ "op": "save", "path": "public_html/private", "expectedRevision": rev,
            "enabled": true, "authName": "a\"b", "users": [] });
        assert_eq!(
            futures_executor(run(&ctx, &files, &quote))
                .unwrap_err()
                .code,
            ErrorCode::Validation
        );
        let plain = json!({ "op": "save", "path": "public_html/private", "expectedRevision": rev,
            "enabled": true, "authName": "x", "users": [{ "username": "bob", "passwordHash": "secret" }] });
        assert_eq!(
            futures_executor(run(&ctx, &files, &plain))
                .unwrap_err()
                .code,
            ErrorCode::Validation
        );

        assert_eq!(
            parse_htpasswd("bob:$apr1$abc$aaaaaaaaaaaaaaaaaaaaaa\n").map(|e| e.len()),
            Some(1)
        );
        // MD5-crypt, which Plesk writes.
        assert_eq!(
            parse_htpasswd("bob:$1$abc$aaaaaaaaaaaaaaaaaaaaaa\n").map(|e| e.len()),
            Some(1)
        );
        assert!(parse_htpasswd("bob:$1$abc$aaaa\n").is_none());
        assert!(parse_htpasswd("bob:plaintext\n").is_none());
        assert!(parse_htpasswd("bob:x:y\n").is_none());
    }
}
