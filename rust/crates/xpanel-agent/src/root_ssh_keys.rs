//! Root's SSH authorized keys (`/root/.ssh/authorized_keys`). The panel adds keys and removes only
//! the keys it added, recorded in a managed index beside the desired state. Keys it did not add,
//! duplicated keys and the last remaining key are never removed, so a change cannot leave root
//! without a way in. Every write keeps a `.bak.<timestamp>` copy, is atomic (root-owned, mode
//! 0600) and is read back; a readback that differs restores the previous file.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};
use xpanel_os::crypto::{base64_decode, base64_encode, sha256, sha256_hex};

use crate::error::xpanel_err;
use crate::journal::{End, Journal};
use crate::ports::now_iso_utc;

pub const ROOT_AUTHORIZED_KEYS: &str = "/root/.ssh/authorized_keys";
const MAX_KEYS: usize = 500;
const MAX_BYTES: usize = 512 * 1024;
const KEY_TYPES: [&str; 7] = [
    "ssh-ed25519",
    "ssh-rsa",
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
    "sk-ssh-ed25519@openssh.com",
    "sk-ecdsa-sha2-nistp256@openssh.com",
];

/// Where the keys live; tests point it at a sandbox.
#[derive(Debug, Clone)]
pub struct RootKeyPaths {
    pub keys: PathBuf,
    pub index: PathBuf,
}

impl RootKeyPaths {
    pub fn for_state_root(state_root: &Path) -> Self {
        Self {
            keys: PathBuf::from(ROOT_AUTHORIZED_KEYS),
            index: state_root.join("security").join("root-managed-keys.json"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ManagedKey {
    fingerprint: String,
    public_key: String,
    added_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicKey {
    pub key_type: String,
    pub comment: String,
    pub canonical_line: String,
    pub fingerprint: String,
    pub bits: u32,
}

fn invalid(msg: &str) -> xpanel_core::XpanelError {
    xpanel_err(ErrorCode::Validation, msg)
}

/// Reads the length-prefixed fields of the SSH wire encoding.
struct Wire<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Wire<'a> {
    fn field(&mut self) -> Result<&'a [u8]> {
        let head = self
            .data
            .get(self.at..self.at + 4)
            .ok_or_else(|| invalid("SSH public key fields are incomplete"))?;
        let size = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        self.at += 4;
        let out = self
            .data
            .get(self.at..self.at + size)
            .ok_or_else(|| invalid("SSH public key field is truncated"))?;
        self.at += size;
        Ok(out)
    }
}

/// `SHA256:<unpadded base64 of the wire blob>`, as `ssh-keygen -l` prints it.
fn fingerprint(blob: &[u8]) -> String {
    format!(
        "SHA256:{}",
        base64_encode(&sha256(blob)).trim_end_matches('=')
    )
}

/// Validates one `type base64 [comment]` line and its wire fields (no options prefix).
pub fn parse_public_key(raw: &str) -> Result<PublicKey> {
    let line = raw.trim();
    if line.is_empty() || line.len() > 16 * 1024 || line.chars().any(char::is_control) {
        return Err(invalid("SSH public key must be one printable line"));
    }
    let mut parts = line.splitn(3, ' ');
    let key_type = parts.next().unwrap_or_default();
    let b64 = parts.next().unwrap_or_default();
    let comment = parts.next().unwrap_or_default().trim();
    if !KEY_TYPES.contains(&key_type) {
        return Err(invalid("SSH public key format is invalid"));
    }
    if comment.len() > 256 || comment.chars().any(|c| c.is_control() || c == '\u{feff}') {
        return Err(invalid("SSH key comment contains unsupported characters"));
    }
    let blob = base64_decode(b64).ok_or_else(|| invalid("SSH public key format is invalid"))?;
    if base64_encode(&blob) != b64 {
        return Err(invalid("SSH public key encoding must be canonical"));
    }
    let mut wire = Wire { data: &blob, at: 0 };
    if wire.field()? != key_type.as_bytes() {
        return Err(invalid("SSH public key type differs from its wire value"));
    }
    let bits = match key_type {
        "ssh-ed25519" | "sk-ssh-ed25519@openssh.com" => {
            if wire.field()?.len() != 32 {
                return Err(invalid("SSH ed25519 key must contain 32 public bytes"));
            }
            256
        }
        "ssh-rsa" => {
            let exponent = wire.field()?;
            let modulus = wire.field()?;
            let n = modulus.strip_prefix(&[0]).unwrap_or(modulus);
            let bits = n
                .first()
                .map(|b| (n.len() - 1) * 8 + (8 - b.leading_zeros() as usize))
                .unwrap_or(0);
            let odd_exponent = exponent.last().is_some_and(|b| b % 2 == 1);
            if exponent.is_empty()
                || exponent.len() > 8
                || exponent[0] >= 128
                || modulus.first().is_none_or(|b| *b >= 128)
                || !odd_exponent
                || !(2048..=16384).contains(&bits)
            {
                return Err(invalid(
                    "SSH RSA key must use a safe exponent and 2048 through 16384 bits",
                ));
            }
            bits as u32
        }
        _ => {
            let curve = wire.field()?;
            let point = wire.field()?;
            let (name, size, bits) = if key_type.contains("nistp384") {
                ("nistp384", 97, 384)
            } else if key_type.contains("nistp521") {
                ("nistp521", 133, 521)
            } else {
                ("nistp256", 65, 256)
            };
            if curve != name.as_bytes() || point.len() != size || point[0] != 4 {
                return Err(invalid("SSH elliptic-curve key is malformed"));
            }
            bits
        }
    };
    if key_type.starts_with("sk-") {
        wire.field()?;
    }
    let canonical_line = if comment.is_empty() {
        format!("{key_type} {b64}")
    } else {
        format!("{key_type} {b64} {comment}")
    };
    Ok(PublicKey {
        key_type: key_type.to_owned(),
        comment: comment.to_owned(),
        canonical_line,
        fingerprint: fingerprint(&blob),
        bits,
    })
}

struct KeyState {
    content: Option<String>,
    index_content: Option<String>,
    managed: Vec<ManagedKey>,
    revision: String,
}

fn read_bounded(path: &Path) -> Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(xpanel_err(
                ErrorCode::ServiceUnavailable,
                format!("cannot read {}: {e}", path.display()),
            ));
        }
        Ok(meta) if !meta.file_type().is_file() || meta.len() as usize > MAX_BYTES => {
            return Err(xpanel_err(
                ErrorCode::PreconditionFailed,
                format!("{} is not a regular file within bounds", path.display()),
            ));
        }
        Ok(_) => {}
    }
    fs::read_to_string(path).map(Some).map_err(|e| {
        xpanel_err(
            ErrorCode::ServiceUnavailable,
            format!("cannot read {}: {e}", path.display()),
        )
    })
}

fn key_state(paths: &RootKeyPaths) -> Result<KeyState> {
    let content = read_bounded(&paths.keys)?;
    let index_content = read_bounded(&paths.index)?;
    let managed: Vec<ManagedKey> = match &index_content {
        None => Vec::new(),
        Some(raw) => serde_json::from_str(raw).map_err(|_| {
            xpanel_err(
                ErrorCode::PreconditionFailed,
                "managed SSH key index needs review",
            )
        })?,
    };
    let revision = sha256_hex(
        serde_json::to_string(&json!([content, index_content]))
            .unwrap_or_default()
            .as_bytes(),
    );
    Ok(KeyState {
        content,
        index_content,
        managed,
        revision,
    })
}

fn project(state: &KeyState) -> Value {
    let mut items: Vec<Value> = Vec::new();
    let mut opaque = 0usize;
    for line in state.content.as_deref().unwrap_or_default().lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Ok(key) = parse_public_key(line) else {
            opaque += 1;
            continue;
        };
        let managed = state
            .managed
            .iter()
            .find(|m| m.fingerprint == key.fingerprint && m.public_key == line);
        items.push(json!({
            "fingerprint": key.fingerprint,
            "keyType": key.key_type,
            "comment": key.comment,
            "managed": managed.is_some(),
            "protected": managed.is_none(),
            "addedAt": managed.map(|m| m.added_at.clone()),
            "lastUsedAt": null,
        }));
    }
    // A key listed twice is never removed: one copy could be what keeps root reachable.
    for i in 0..items.len() {
        let fp = items[i]["fingerprint"].clone();
        if items.iter().filter(|k| k["fingerprint"] == fp).count() > 1 {
            items[i]["protected"] = json!(true);
        }
    }
    json!({
        "state": if opaque > 0 { "partial" } else { "read" },
        "revision": state.revision,
        "items": items,
        "opaqueEntries": opaque,
    })
}

/// The `ssh.keys` observation of the SSH workspace.
pub fn observe(paths: &RootKeyPaths) -> Value {
    match key_state(paths) {
        Ok(state) => project(&state),
        Err(e) => json!({
            "state": "unavailable", "revision": null, "items": [], "opaqueEntries": 0,
            "reason": e.message,
        }),
    }
}

/// Atomic root-owned write: a temp file in the same directory, then rename.
fn write_root_file(path: &Path, content: &str) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid("key path needs a parent directory"))?;
    let tmp = parent.join(format!(".xpanel-{}.tmp", uuid::Uuid::new_v4()));
    let fail = |e: std::io::Error| {
        xpanel_err(
            ErrorCode::ServiceUnavailable,
            format!("cannot write {}: {e}", path.display()),
        )
    };
    let result = (|| {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(libc::O_NOFOLLOW)
            .mode(0o600)
            .open(&tmp)?;
        f.set_permissions(fs::Permissions::from_mode(0o600))?;
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
        fs::rename(&tmp, path)?;
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result.map_err(fail)
}

fn ensure_private_dir(dir: &Path) -> Result<()> {
    match fs::symlink_metadata(dir) {
        Ok(meta) if meta.file_type().is_dir() => Ok(()),
        Ok(_) => Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            format!("{} is not a directory", dir.display()),
        )),
        Err(_) => fs::create_dir_all(dir)
            .and_then(|_| fs::set_permissions(dir, fs::Permissions::from_mode(0o700)))
            .map_err(|e| {
                xpanel_err(
                    ErrorCode::ServiceUnavailable,
                    format!("cannot create {}: {e}", dir.display()),
                )
            }),
    }
}

fn publish(
    paths: &RootKeyPaths,
    before: &KeyState,
    content: &str,
    managed: &[ManagedKey],
) -> Result<Value> {
    let index = format!(
        "{}\n",
        serde_json::to_string_pretty(managed).unwrap_or_else(|_| "[]".to_owned())
    );
    for p in [&paths.keys, &paths.index] {
        if let Some(dir) = p.parent() {
            ensure_private_dir(dir)?;
        }
    }
    let stamp = now_iso_utc().replace([':', '-'], "");
    if let Some(old) = &before.content {
        let backup = PathBuf::from(format!("{}.bak.{stamp}", paths.keys.display()));
        write_root_file(&backup, old)?;
    }
    write_root_file(&paths.keys, content)?;
    write_root_file(&paths.index, &index)?;
    let after = key_state(paths)?;
    if after.content.as_deref() != Some(content) || after.index_content.as_deref() != Some(&index) {
        match &before.content {
            Some(old) => write_root_file(&paths.keys, old)?,
            None => fs::remove_file(&paths.keys).map_err(|e| {
                xpanel_err(
                    ErrorCode::ServiceUnavailable,
                    format!("restore failed: {e}"),
                )
            })?,
        }
        if let Some(old) = &before.index_content {
            write_root_file(&paths.index, old)?;
        }
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "SSH key readback differs from the requested state; the previous keys were restored",
        ));
    }
    Ok(project(&after))
}

fn check_revision(state: &KeyState, body: &Value) -> Result<()> {
    let expected = body
        .get("expectedRevision")
        .and_then(Value::as_str)
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| invalid("saved SSH key revision is required"))?;
    if expected != state.revision {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            "SSH keys changed; read them before retrying",
        ));
    }
    Ok(())
}

/// Appends one validated key; refuses duplicates and lines the panel cannot read.
pub fn add_key(paths: &RootKeyPaths, body: &Value) -> Result<Value> {
    let key = parse_public_key(body.get("publicKey").and_then(Value::as_str).unwrap_or(""))?;
    let before = key_state(paths)?;
    check_revision(&before, body)?;
    let current = project(&before);
    if current["opaqueEntries"].as_u64().unwrap_or(0) > 0 {
        return Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "unrecognized existing SSH entries require operator review before a key is added",
        ));
    }
    let items = current["items"].as_array().cloned().unwrap_or_default();
    if items
        .iter()
        .any(|i| i["fingerprint"] == json!(key.fingerprint))
    {
        return Err(xpanel_err(
            ErrorCode::Conflict,
            "this SSH key already exists; no access restrictions were changed",
        ));
    }
    if items.len() >= MAX_KEYS {
        return Err(xpanel_err(
            ErrorCode::LimitExceeded,
            "SSH authorized keys reached their capacity",
        ));
    }
    let old = before.content.clone().unwrap_or_default();
    let sep = if old.is_empty() || old.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    let content = format!("{old}{sep}{}\n", key.canonical_line);
    let mut managed = before.managed.clone();
    managed.push(ManagedKey {
        fingerprint: key.fingerprint,
        public_key: key.canonical_line,
        added_at: now_iso_utc(),
    });
    Ok(json!({ "applied": true, "keys": publish(paths, &before, &content, &managed)? }))
}

/// The keys the root SSH sessions still open signed in with, and how they were found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionKeys {
    /// `journal` or `auth-log`.
    pub method: &'static str,
    pub fingerprints: Vec<String>,
}

/// Fingerprints of `Accepted publickey for root` lines whose sshd session process is still
/// alive. sshd logs the line from the session's privileged process (`sshd`, or `sshd-session`
/// from OpenSSH 9.8), which lives as long as the session.
pub fn accepted_root_keys<'a>(
    lines: impl Iterator<Item = (u32, &'a str)>,
    alive: impl Fn(u32) -> bool,
) -> Vec<String> {
    let mut out: Vec<String> = lines
        .filter(|(_, m)| m.starts_with("Accepted publickey for root from "))
        .filter(|(pid, _)| alive(*pid))
        .filter_map(|(_, m)| {
            m.split_whitespace()
                .find(|w| w.starts_with("SHA256:") && w.len() == 50)
                .map(str::to_owned)
        })
        .collect();
    out.sort();
    out.dedup();
    out
}

/// An `sshd`/`sshd-session` process still running under `pid`.
fn sshd_alive(pid: u32) -> bool {
    fs::read_to_string(format!("/proc/{pid}/comm"))
        .is_ok_and(|c| matches!(c.trim(), "sshd" | "sshd-session"))
}

/// The pid and message of an auth log line `... sshd[123]: Accepted ...`.
fn auth_log_line(line: &str) -> Option<(u32, &str)> {
    let at = line
        .find(" sshd[")
        .map(|i| i + 6)
        .or_else(|| line.find(" sshd-session[").map(|i| i + 14))?;
    let rest = &line[at..];
    let close = rest.find("]: ")?;
    Some((rest[..close].parse().ok()?, &rest[close + 3..]))
}

/// `accepted_root_keys` over the journal of this boot.
async fn journal_root_keys(
    journal: &Journal<'_>,
    alive: impl Fn(u32) -> bool + Sync,
) -> Option<Vec<String>> {
    let mut args = vec!["--no-pager", "-b", "-o", "json"];
    args.push("--output-fields=MESSAGE,_PID");
    args.push("--grep=^Accepted publickey for root from ");
    args.extend(crate::ssh_autoban::SSHD_LINES);
    let args = args.into_iter().map(str::to_owned).collect();
    let (mut keys, mut any) = (Vec::new(), false);
    let mut take = |line: &str| {
        any = true;
        if let Ok(entry) = serde_json::from_str::<Value>(line)
            && let Some(pid) = entry["_PID"].as_str().and_then(|p| p.parse().ok())
            && let Some(message) = entry["MESSAGE"].as_str()
        {
            keys.extend(accepted_root_keys([(pid, message)].into_iter(), &alive));
        }
        true
    };
    let end = journal.each(args, &mut take).await;
    // journalctl exits 1 when --grep matched nothing.
    (end == End::All || (end == End::Failed(1) && !any)).then(|| {
        keys.sort();
        keys.dedup();
        keys
    })
}

/// Finds the keys of the root sessions in use: the journal of this boot first, then the auth
/// log. `None` when neither can be read, so the guard cannot tell which key a session uses.
pub async fn detect_session_keys(
    executor: &crate::executor::LinuxHostExecutor,
) -> Option<SessionKeys> {
    if Path::new("/usr/bin/journalctl").exists() {
        let journal = Journal::new(executor);
        if let Some(fingerprints) = journal_root_keys(&journal, sshd_alive).await {
            return Some(SessionKeys {
                method: "journal",
                fingerprints,
            });
        }
    }
    for log in ["/var/log/auth.log", "/var/log/secure"] {
        let Ok(text) = fs::read(log) else { continue };
        let tail = &text[text.len().saturating_sub(4 * 1024 * 1024)..];
        let text = String::from_utf8_lossy(tail);
        return Some(SessionKeys {
            method: "auth-log",
            fingerprints: accepted_root_keys(text.lines().filter_map(auth_log_line), sshd_alive),
        });
    }
    None
}

/// Removes a key the panel added; never an unmanaged, duplicated or the last key, nor the key an
/// open root session signed in with (`sessions`). Without session detection the other guards
/// still apply.
pub fn remove_key(
    paths: &RootKeyPaths,
    body: &Value,
    sessions: Option<&SessionKeys>,
) -> Result<Value> {
    let fp = body
        .get("fingerprint")
        .and_then(Value::as_str)
        .filter(|f| f.starts_with("SHA256:") && f.len() == 50)
        .ok_or_else(|| invalid("saved SSH key fingerprint and revision are required"))?;
    let before = key_state(paths)?;
    check_revision(&before, body)?;
    let current = project(&before);
    let items = current["items"].as_array().cloned().unwrap_or_default();
    let target = items.iter().find(|i| i["fingerprint"] == json!(fp));
    if !target.is_some_and(|t| t["managed"] == json!(true) && t["protected"] == json!(false)) {
        return Err(xpanel_err(
            ErrorCode::Forbidden,
            "existing, fleet and protected SSH keys cannot be removed",
        ));
    }
    if items.len() + current["opaqueEntries"].as_u64().unwrap_or(0) as usize <= 1 {
        return Err(xpanel_err(
            ErrorCode::SelfLockout,
            "the last known SSH key cannot be removed",
        ));
    }
    if let Some(found) = sessions.filter(|k| k.fingerprints.iter().any(|f| f == fp)) {
        let mut err = xpanel_err(
            ErrorCode::SelfLockout,
            "an open root SSH session signed in with this key; sign in with another key first",
        );
        err.detail
            .insert("sessionDetection".to_owned(), json!(found.method));
        return Err(err);
    }
    let record = before
        .managed
        .iter()
        .find(|m| m.fingerprint == fp)
        .cloned()
        .ok_or_else(|| xpanel_err(ErrorCode::Conflict, "the managed SSH key changed"))?;
    let old = before.content.clone().unwrap_or_default();
    let mut content: String = old
        .lines()
        .filter(|l| *l != record.public_key)
        .collect::<Vec<_>>()
        .join("\n");
    if !content.is_empty() {
        content.push('\n');
    }
    let managed: Vec<ManagedKey> = before
        .managed
        .iter()
        .filter(|m| m.fingerprint != fp)
        .cloned()
        .collect();
    Ok(json!({
        "applied": true,
        "keys": publish(paths, &before, &content, &managed)?,
        "sessionDetection": sessions.map_or("unavailable", |k| k.method),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ed25519(seed: u8, comment: &str) -> String {
        let mut blob = Vec::new();
        for field in [b"ssh-ed25519".as_slice(), &[seed; 32]] {
            blob.extend((field.len() as u32).to_be_bytes());
            blob.extend(field);
        }
        format!("ssh-ed25519 {} {comment}", base64_encode(&blob))
    }

    fn sandbox() -> (crate::test_dir::TestDir, RootKeyPaths) {
        let dir = crate::test_dir::TestDir::new("xpanel-rootkeys");
        let paths = RootKeyPaths {
            keys: dir.join("ssh").join("authorized_keys"),
            index: dir.join("state").join("root-managed-keys.json"),
        };
        (dir, paths)
    }

    #[test]
    fn keys_are_added_backed_up_and_never_left_empty() {
        let (_dir, paths) = sandbox();
        fs::create_dir_all(paths.keys.parent().unwrap()).unwrap();
        let fleet = ed25519(1, "fleet");
        fs::write(&paths.keys, format!("{fleet}\n")).unwrap();

        let rev = observe(&paths)["revision"].as_str().unwrap().to_owned();
        assert!(
            add_key(
                &paths,
                &json!({ "publicKey": "ssh-ed25519 AAAA", "expectedRevision": rev })
            )
            .is_err()
        );
        let added = add_key(
            &paths,
            &json!({ "publicKey": ed25519(2, "ops laptop"), "expectedRevision": rev }),
        )
        .unwrap();
        let keys = &added["keys"];
        assert_eq!(keys["items"].as_array().unwrap().len(), 2);
        assert_eq!(
            keys["items"][0]["protected"],
            json!(true),
            "keys the panel did not add stay protected"
        );
        assert_eq!(keys["items"][1]["managed"], json!(true));
        let written = fs::read_to_string(&paths.keys).unwrap();
        assert_eq!(written, format!("{fleet}\n{}\n", ed25519(2, "ops laptop")));
        let meta = fs::metadata(&paths.keys).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        let backups = fs::read_dir(paths.keys.parent().unwrap())
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with("authorized_keys.bak.")
            })
            .count();
        assert_eq!(backups, 1, "the previous file is kept");

        // A stale revision and a duplicate are refused.
        assert_eq!(
            add_key(
                &paths,
                &json!({ "publicKey": ed25519(3, ""), "expectedRevision": rev })
            )
            .unwrap_err()
            .code,
            ErrorCode::Conflict
        );
        let rev = keys["revision"].as_str().unwrap().to_owned();
        assert_eq!(
            add_key(
                &paths,
                &json!({ "publicKey": ed25519(2, "again"), "expectedRevision": rev })
            )
            .unwrap_err()
            .code,
            ErrorCode::Conflict
        );

        // The fleet key cannot be removed; the managed one can, leaving the fleet key.
        let fleet_fp = keys["items"][0]["fingerprint"].as_str().unwrap().to_owned();
        let managed_fp = keys["items"][1]["fingerprint"].as_str().unwrap().to_owned();
        assert_eq!(
            remove_key(
                &paths,
                &json!({ "fingerprint": fleet_fp, "expectedRevision": rev }),
                None,
            )
            .unwrap_err()
            .code,
            ErrorCode::Forbidden
        );
        // A key an open root session signed in with is refused, and the refusal says how the
        // session was found.
        let open = SessionKeys {
            method: "journal",
            fingerprints: vec![managed_fp.clone()],
        };
        let err = remove_key(
            &paths,
            &json!({ "fingerprint": managed_fp, "expectedRevision": rev }),
            Some(&open),
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::SelfLockout);
        assert_eq!(err.detail["sessionDetection"], json!("journal"));
        let removed = remove_key(
            &paths,
            &json!({ "fingerprint": managed_fp, "expectedRevision": rev }),
            None,
        )
        .unwrap();
        assert_eq!(removed["sessionDetection"], json!("unavailable"));
        assert_eq!(
            fs::read_to_string(&paths.keys).unwrap(),
            format!("{fleet}\n")
        );
        assert_eq!(removed["keys"]["items"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn the_last_key_is_never_removed() {
        let (_dir, paths) = sandbox();
        let rev = observe(&paths)["revision"].as_str().unwrap().to_owned();
        let added = add_key(
            &paths,
            &json!({ "publicKey": ed25519(4, "only"), "expectedRevision": rev }),
        )
        .unwrap();
        let fp = added["keys"]["items"][0]["fingerprint"]
            .as_str()
            .unwrap()
            .to_owned();
        let rev = added["keys"]["revision"].as_str().unwrap().to_owned();
        let err = remove_key(
            &paths,
            &json!({ "fingerprint": fp, "expectedRevision": rev }),
            None,
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::SelfLockout);
        assert!(fs::read_to_string(&paths.keys).unwrap().contains("only"));
    }

    #[test]
    fn only_live_root_publickey_sessions_count() {
        let fp = format!("SHA256:{}", "A".repeat(43));
        let other = format!("SHA256:{}", "B".repeat(43));
        let log = format!(
            "Dec 16 05:00:01 host sshd[100]: Accepted publickey for root from 192.0.2.1 port 5000 ssh2: ED25519 {fp}\n\
             Dec 16 05:00:02 host sshd-session[200]: Accepted publickey for root from 192.0.2.2 port 5001 ssh2: RSA {other}\n\
             Dec 16 05:00:03 host sshd[300]: Accepted publickey for admin from 192.0.2.3 port 5002 ssh2: ED25519 {other}\n\
             Dec 16 05:00:04 host sshd[400]: Accepted password for root from 192.0.2.4 port 5003 ssh2\n"
        );
        let alive = |pid: u32| pid == 100 || pid == 300 || pid == 400;
        assert_eq!(
            accepted_root_keys(log.lines().filter_map(auth_log_line), alive),
            vec![fp]
        );
    }

    #[tokio::test]
    async fn the_key_of_an_open_session_is_found_behind_any_number_of_ended_ones() {
        let dir = crate::test_dir::TestDir::new("xpanel-root-sessions");
        let executor = crate::executor::LinuxHostExecutor::default();
        let file = dir.join("journal");
        let fp = format!("SHA256:{}", "A".repeat(43));
        let entry = |pid: u32| {
            let message =
                format!("Accepted publickey for root from 192.0.2.1 port 5000 ssh2: ED25519 {fp}");
            json!({ "_PID": pid.to_string(), "MESSAGE": message }).to_string() + "\n"
        };
        let log: String = (1..=15_000).map(entry).collect();
        assert!(log.len() > crate::executor::DEFAULT_MAX_OUTPUT_BYTES);
        fs::write(&file, log).unwrap();
        let journal = Journal::of_file(&executor, &file);
        let keys = journal_root_keys(&journal, |pid| pid == 15_000).await;
        assert_eq!(keys, Some(vec![fp]));
        // The exit code of a search that matched nothing, and of a file that cannot be read.
        let missing = Journal::of_file(&executor, &dir.join("missing"));
        assert_eq!(journal_root_keys(&missing, |_| true).await, Some(vec![]));
    }
}
