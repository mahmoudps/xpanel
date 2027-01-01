//! Sending backup archives to destinations: S3-compatible object storage, signed here with AWS
//! Signature Version 4 and moved by curl(1); SFTP through OpenSSH sftp(1) batch mode; rsync(1)
//! over SSH; FTP over TLS through curl(1); and a separate local disk of this server.
//!
//! Secrets stay in one root-only credential file. An S3 secret key only ever feeds the HMAC chain
//! in this process; curl reads the signed headers, or the FTP login, from its standard input, so
//! no secret or signature shows in a process list. SFTP and rsync log in with a key pair generated
//! on this server and accept only the host keys pinned for the destination's target digest
//! (`StrictHostKeyChecking=yes`). FTP never sends a login without TLS and connects only to the
//! public address it resolved first. A destination is used only while the proof its last probe
//! wrote still matches its saved target, its credential and the recovery key.
//!
//! What leaves the server is encrypted: every kind but FTP holds a [`crate::restic`] repository,
//! and FTP, which restic cannot use, whole archives encrypted with the recovery key. A destination
//! verified before the server had a recovery key goes on receiving plain archives until it is
//! tested again, so that an update never stops the backups outside the server.

use std::fs::File;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use xpanel_core::{ErrorCode, Result, msgid};
use xpanel_state::backup_target::{
    DestinationProof, LOCAL_DISK_REF, PROOF_DIR, Transport, is_credential_ref, proof_current,
    target_digest, transport,
};
use xpanel_state::types::BackupDestination;

use crate::cpanel_fetch::Removed;
use crate::error::{xpanel_err, xpanel_err_detail};
use crate::executor::{CommandResult, LinuxHostExecutor, TIMED_OUT};
use crate::job_progress;
use crate::ports::now_iso_utc;
use crate::recovery_key::{KeyStore, RecoveryKey, SUFFIX};
use crate::restic::{self, Repository};
use crate::state_store::{atomic_write_json, read_json_if_exists};

const CURL: &str = "/usr/bin/curl";
const SFTP: &str = "/usr/bin/sftp";
const SSH: &str = "/usr/bin/ssh";
const RSYNC: &str = "/usr/bin/rsync";
const SSH_KEYGEN: &str = "/usr/bin/ssh-keygen";
const SSH_KEYSCAN: &str = "/usr/bin/ssh-keyscan";
const PROBE_BYTES: usize = 256;
/// ListObjectsV2 answers at most 1000 keys a page; a listing of more pages is refused, since
/// retention must never decide on a part of the archives.
const MAX_LIST_PAGES: usize = 1000;
const MAX_PROFILES: usize = 50;
/// S3 storages take at most 5 GiB in one `PUT`, so a larger archive goes in parts of this size.
/// They take 10,000 parts, which is more than the largest archive the panel makes.
const S3_PART_BYTES: u64 = 128 * 1024 * 1024;
/// How often one part is sent before the whole upload is given up.
const S3_PART_TRIES: u32 = 3;
/// One upload may take as long as a large archive needs on a slow link.
const TRANSFER_TIMEOUT_SECS: u32 = 12 * 60 * 60;
const PROBE_TIMEOUT_SECS: u32 = 30;
/// A transfer gives up when its connection stays silent this long, so a dead destination does not
/// keep the backup lock for [`TRANSFER_TIMEOUT_SECS`]. ssh asks three times before it gives up.
const SILENCE_SECS: u32 = 300;
/// Owner of every local destination folder: the agent runs as root.
const ROOT_UID: u32 = 0;
const LOCAL_DISK_LABEL: &str = "This server (separate disk)";
const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// Root-only places the transports use; tests point them at a temporary directory.
#[derive(Debug, Clone)]
pub struct TransportPaths {
    pub credentials: PathBuf,
    pub key_dir: PathBuf,
    pub known_hosts_dir: PathBuf,
    pub work_dir: PathBuf,
    /// The local archive store; a local destination must be on another filesystem.
    pub archive_root: PathBuf,
    pub keys: KeyStore,
    /// Where the pinned restic is kept, and what it remembers of the repositories.
    pub tool_dir: PathBuf,
    pub cache_dir: PathBuf,
}

impl TransportPaths {
    pub fn host() -> Self {
        Self {
            credentials: "/etc/xpanel/backup-credentials.json".into(),
            key_dir: "/etc/xpanel/backup-keys".into(),
            known_hosts_dir: "/var/lib/xpanel/backup-known-hosts".into(),
            work_dir: "/var/lib/xpanel/backup-transfer".into(),
            archive_root: crate::backups::default_backup_root(),
            keys: KeyStore::host(),
            tool_dir: restic::BIN_DIR.into(),
            cache_dir: "/var/lib/xpanel/backup-cache".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StoredCredential {
    #[serde(rename_all = "camelCase")]
    S3 {
        r#ref: String,
        label: String,
        kinds: Vec<String>,
        access_key_id: String,
        secret_access_key: String,
    },
    /// An SSH key pair for SFTP, rsync or both.
    #[serde(rename_all = "camelCase")]
    Sftp {
        r#ref: String,
        label: String,
        kinds: Vec<String>,
        private_key_path: String,
    },
    /// The key of an Azure storage account.
    #[serde(rename_all = "camelCase")]
    Azure {
        r#ref: String,
        label: String,
        kinds: Vec<String>,
        account_key: String,
    },
    /// A Google service account: its key file as Google gives it, in the key folder.
    #[serde(rename_all = "camelCase")]
    Google {
        r#ref: String,
        label: String,
        kinds: Vec<String>,
        service_account_path: String,
        project_id: String,
    },
    /// The password of an FTP or REST server login.
    #[serde(rename_all = "camelCase")]
    Password {
        r#ref: String,
        label: String,
        kinds: Vec<String>,
        password: String,
    },
}

impl StoredCredential {
    fn parts(&self) -> (&str, &str, &[String]) {
        match self {
            Self::S3 {
                r#ref,
                label,
                kinds,
                ..
            }
            | Self::Sftp {
                r#ref,
                label,
                kinds,
                ..
            }
            | Self::Azure {
                r#ref,
                label,
                kinds,
                ..
            }
            | Self::Google {
                r#ref,
                label,
                kinds,
                ..
            }
            | Self::Password {
                r#ref,
                label,
                kinds,
                ..
            } => (r#ref, label, kinds),
        }
    }
    fn r#ref(&self) -> &str {
        self.parts().0
    }
    fn label(&self) -> &str {
        self.parts().1
    }
    fn kinds(&self) -> &[String] {
        self.parts().2
    }
    /// The file of the key folder that holds the secret, for a kind whose program reads a file.
    fn key_file(&self) -> Option<&str> {
        match self {
            Self::Sftp {
                private_key_path, ..
            } => Some(private_key_path),
            Self::Google {
                service_account_path,
                ..
            } => Some(service_account_path),
            _ => None,
        }
    }
}

/// The built-in local-disk profile has no secret, so its revision never changes.
fn local_disk_revision() -> String {
    hex(&Sha256::digest(b"xpanel-local-disk"))
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CredentialFile {
    version: u32,
    profiles: Vec<StoredCredential>,
}

fn unavailable(message: &str) -> xpanel_core::XpanelError {
    xpanel_err_detail(
        ErrorCode::PreconditionFailed,
        message,
        &[("stateChanged", json!(false))],
    )
}

fn is_label(s: &str) -> bool {
    let t = s.trim();
    (1..=120).contains(&t.chars().count()) && !t.chars().any(char::is_control)
}

fn valid(c: &StoredCredential, key_dir: &Path) -> bool {
    if !is_credential_ref(c.r#ref())
        || c.r#ref() == LOCAL_DISK_REF
        || c.kinds().is_empty()
        || !is_label(c.label())
    {
        return false;
    }
    match c {
        StoredCredential::S3 {
            kinds,
            access_key_id,
            secret_access_key,
            ..
        } => {
            // Stores people run themselves take shorter keys than Amazon's, with these marks in them.
            let token = |s: &str, least: usize, extra: &[u8]| {
                (least..=128).contains(&s.len())
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || extra.contains(&b))
            };
            kinds.iter().all(|k| k == "s3" || k == "backblaze")
                && token(access_key_id, 3, b"-_.")
                && token(secret_access_key, 8, b"/+=-_.")
        }
        StoredCredential::Sftp {
            r#ref,
            kinds,
            private_key_path,
            ..
        } => {
            matches!(
                kinds.iter().map(String::as_str).collect::<Vec<_>>()[..],
                ["sftp"] | ["rsync"] | ["sftp", "rsync"]
            ) && Path::new(private_key_path) == key_dir.join(r#ref)
        }
        StoredCredential::Azure {
            kinds, account_key, ..
        } => {
            kinds == &["azure"]
                && (16..=256).contains(&account_key.len())
                && account_key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"/+=".contains(&b))
        }
        StoredCredential::Google {
            r#ref,
            kinds,
            service_account_path,
            project_id,
            ..
        } => {
            kinds == &["google"]
                && Path::new(service_account_path) == key_dir.join(r#ref)
                && (1..=128).contains(&project_id.len())
                && !project_id.chars().any(char::is_control)
        }
        StoredCredential::Password {
            kinds, password, ..
        } => {
            (kinds == &["ftp"] || kinds == &["rest"])
                && (1..=256).contains(&password.chars().count())
                && !password.chars().any(char::is_control)
        }
    }
}

/// The root-only credential file: mode 0600, no link. A missing file has no profiles.
fn read_file(paths: &TransportPaths) -> Result<CredentialFile> {
    use std::os::unix::fs::MetadataExt;
    let meta = match std::fs::symlink_metadata(&paths.credentials) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(CredentialFile {
                version: 1,
                profiles: Vec::new(),
            });
        }
        Err(_) => return Err(unavailable("the backup credential file cannot be read")),
    };
    let file: Option<CredentialFile> = if meta.is_file() && meta.mode() & 0o077 == 0 {
        read_json_if_exists(&paths.credentials).ok().flatten()
    } else {
        None
    };
    match file {
        Some(f)
            if f.version == 1
                && f.profiles.len() <= MAX_PROFILES
                && f.profiles.iter().all(|c| valid(c, &paths.key_dir)) =>
        {
            Ok(f)
        }
        _ => Err(unavailable(
            "the backup credential file needs review: it must be mode 0600 and hold valid profiles",
        )),
    }
}

/// Adds the credential profiles, keys and pinned host keys of another server, whose files lie under
/// `lost` as under its root. What is here already stays: a destination may be in use with it.
pub fn take_credentials(paths: &TransportPaths, lost: &Path) -> Result<()> {
    let from = |here: &Path| lost.join(here.strip_prefix("/").unwrap_or(here));
    let copy = |from: &Path, to: &Path| {
        std::fs::copy(from, to)
            .map(drop)
            .map_err(|_| unavailable("the credentials of the lost server cannot be put in place"))
    };
    let pinned = std::fs::read_dir(from(&paths.known_hosts_dir));
    for host in pinned.into_iter().flatten().flatten() {
        ensure_dir(&paths.known_hosts_dir)?;
        let to = paths.known_hosts_dir.join(host.file_name());
        if !to.exists() {
            copy(&host.path(), &to)?;
        }
    }
    let theirs: Option<CredentialFile> = read_json_if_exists(&from(&paths.credentials))?;
    let mut file = read_file(paths)?;
    for profile in theirs.map(|f| f.profiles).unwrap_or_default() {
        let known = file.profiles.iter().any(|p| p.r#ref() == profile.r#ref());
        if known || file.profiles.len() >= MAX_PROFILES || !valid(&profile, &paths.key_dir) {
            continue;
        }
        if let Some(key) = profile.key_file() {
            ensure_dir(&paths.key_dir)?;
            for key in [key.to_owned(), format!("{key}.pub")] {
                let lies = from(Path::new(&key));
                if lies.is_file() {
                    copy(&lies, Path::new(&key))?;
                }
            }
        }
        file.profiles.push(profile);
    }
    atomic_write_json(&paths.credentials, &file, 0o600)
}

/// Changes whenever a key is rotated: S3 keys are hashed in, an SFTP key file by its content.
fn revision(c: &StoredCredential) -> String {
    let material = match c {
        StoredCredential::S3 {
            r#ref,
            kinds,
            access_key_id,
            secret_access_key,
            ..
        } => json!([r#ref, kinds, access_key_id, secret_access_key]).to_string(),
        StoredCredential::Password {
            r#ref,
            kinds,
            password,
            ..
        } => json!([r#ref, kinds, password]).to_string(),
        StoredCredential::Azure {
            r#ref,
            kinds,
            account_key,
            ..
        } => json!([r#ref, kinds, account_key]).to_string(),
        StoredCredential::Sftp {
            r#ref,
            kinds,
            private_key_path: path,
            ..
        }
        | StoredCredential::Google {
            r#ref,
            kinds,
            service_account_path: path,
            ..
        } => {
            let key = std::fs::read(path).unwrap_or_default();
            json!([r#ref, kinds, path, hex(&Sha256::digest(&key))]).to_string()
        }
    };
    hex(&Sha256::digest(material.as_bytes()))
}

fn hex(bytes: &[u8]) -> String {
    crate::crypto_util::hex_encode(bytes)
}

fn public_key(c: &StoredCredential) -> Option<String> {
    let StoredCredential::Sftp {
        private_key_path, ..
    } = c
    else {
        return None;
    };
    let text = std::fs::read_to_string(format!("{private_key_path}.pub")).ok()?;
    let text = text.trim();
    (text.starts_with("ssh-ed25519 ") && text.len() <= 256 && !text.contains('\n'))
        .then(|| text.to_owned())
}

/// Profiles as the panel sees them: never a secret; an SSH key profile shows its public key. The
/// built-in local-disk profile comes first.
pub fn profiles_view(paths: &TransportPaths) -> Result<Value> {
    let file = read_file(paths)?;
    let mut profiles = vec![json!({
        "ref": LOCAL_DISK_REF,
        "label": LOCAL_DISK_LABEL,
        "kinds": ["local"],
        "revision": local_disk_revision(),
        "publicKey": Value::Null,
        "secretSet": false,
    })];
    profiles.extend(file.profiles.iter().map(|c| {
        json!({
            "ref": c.r#ref(),
            "label": c.label(),
            "kinds": c.kinds(),
            "revision": revision(c),
            "publicKey": public_key(c),
            "secretSet": !matches!(c, StoredCredential::Sftp { .. }),
        })
    }));
    Ok(json!({ "profiles": profiles }))
}

pub(crate) fn ensure_dir(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(path)
        .and_then(|()| std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)))
        .map_err(|_| unavailable("a root-only backup directory could not be created"))
}

/// `{ref, label[, kinds]}` creates an ed25519 key pair on this server for SFTP and rsync (or the
/// `kinds` named); `{ref, label, kind, accessKeyId, secretAccessKey}` saves an S3 key pair;
/// `{ref, label, kind, password}` saves an FTP or REST server login; `{ref, label, accountKey}` the
/// key of an Azure storage account; `{ref, label, serviceAccountKey}` the key file of a Google service
/// account. Answers the profile without its secret.
pub async fn create_profile(
    executor: &LinuxHostExecutor,
    paths: &TransportPaths,
    body: &Value,
) -> Result<Value> {
    let obj = body.as_object().ok_or_else(|| {
        xpanel_err(
            ErrorCode::Validation,
            "a profile name and label are required",
        )
    })?;
    let text = |k: &str| obj.get(k).and_then(Value::as_str).unwrap_or_default();
    let (r, label) = (text("ref"), text("label").trim().to_owned());
    if !is_credential_ref(r) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "the profile name must be 1 to 64 lowercase letters, digits, dots, dashes or underscores",
        ));
    }
    if !is_label(&label) {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "the profile label must be 1 to 120 printable characters",
        ));
    }
    let mut file = read_file(paths)?;
    if r == LOCAL_DISK_REF || file.profiles.iter().any(|c| c.r#ref() == r) {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            "a backup credential profile with this name exists",
            &[("stateChanged", json!(false))],
        ));
    }
    if file.profiles.len() >= MAX_PROFILES {
        return Err(xpanel_err(
            ErrorCode::LimitExceeded,
            "the profile limit is reached",
        ));
    }
    let only = |keys: &[&str]| obj.len() == keys.len() && keys.iter().all(|k| obj.contains_key(*k));
    let created = if only(&["ref", "label"]) || only(&["ref", "label", "kinds"]) {
        let kinds: Vec<String> = match obj.get("kinds") {
            None => vec!["sftp".to_owned(), "rsync".to_owned()],
            Some(v) => serde_json::from_value(v.clone()).unwrap_or_default(),
        };
        let candidate = StoredCredential::Sftp {
            r#ref: r.to_owned(),
            label: label.clone(),
            kinds,
            private_key_path: paths.key_dir.join(r).to_string_lossy().into_owned(),
        };
        if !valid(&candidate, &paths.key_dir) {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "a key profile serves sftp, rsync or both",
            ));
        }
        ensure_dir(&paths.key_dir)?;
        let key = paths.key_dir.join(r);
        let key_s = key.to_string_lossy().into_owned();
        // A key file left by an earlier failed attempt is never reused or overwritten.
        if key.exists() || Path::new(&format!("{key_s}.pub")).exists() {
            return Err(unavailable(
                "a key file with this name exists; remove it first",
            ));
        }
        let argv: Vec<String> = [
            SSH_KEYGEN,
            "-q",
            "-t",
            "ed25519",
            "-N",
            "",
            "-C",
            &format!("xpanel-backup-{r}"),
            "-f",
            &key_s,
        ]
        .map(str::to_owned)
        .to_vec();
        let out = executor.run_command(&argv).await?;
        if !out.ok {
            return Err(xpanel_err_detail(
                ErrorCode::ConfigTestFailed,
                "the key pair could not be created",
                &[("stateChanged", json!(false))],
            ));
        }
        candidate
    } else if only(&["ref", "label", "kind", "password"]) {
        let created = StoredCredential::Password {
            r#ref: r.to_owned(),
            label,
            kinds: vec![text("kind").to_owned()],
            password: text("password").to_owned(),
        };
        if !valid(&created, &paths.key_dir) {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "a password profile is for ftp or rest and holds 1 to 256 printable characters",
            ));
        }
        created
    } else if only(&["ref", "label", "accountKey"]) {
        let created = StoredCredential::Azure {
            r#ref: r.to_owned(),
            label,
            kinds: vec!["azure".to_owned()],
            account_key: text("accountKey").trim().to_owned(),
        };
        if !valid(&created, &paths.key_dir) {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "the account key is not in the form Azure gives it",
            ));
        }
        created
    } else if only(&["ref", "label", "serviceAccountKey"]) {
        let key = text("serviceAccountKey").trim();
        let parsed: Value = serde_json::from_str(key).unwrap_or_default();
        let of = |k: &str| parsed[k].as_str().unwrap_or_default();
        let created = StoredCredential::Google {
            r#ref: r.to_owned(),
            label,
            kinds: vec!["google".to_owned()],
            service_account_path: paths.key_dir.join(r).to_string_lossy().into_owned(),
            project_id: of("project_id").to_owned(),
        };
        // Only a service account's own key: other forms name a program or an address to ask.
        if key.len() > 16 * 1024
            || of("type") != "service_account"
            || !of("private_key").starts_with("-----BEGIN ")
            || !of("client_email").contains('@')
            || !valid(&created, &paths.key_dir)
        {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "paste the whole JSON key file of a Google service account",
            ));
        }
        ensure_dir(&paths.key_dir)?;
        if paths.key_dir.join(r).exists() {
            return Err(unavailable(
                "a key file with this name exists; remove it first",
            ));
        }
        crate::state_store::atomic_write_root_only(&paths.key_dir.join(r), key.as_bytes())?;
        created
    } else if only(&["ref", "label", "kind", "accessKeyId", "secretAccessKey"]) {
        let created = StoredCredential::S3 {
            r#ref: r.to_owned(),
            label,
            // Backblaze B2 is reached over the same S3 interface with the same kind of key.
            kinds: match text("kind") {
                "s3" => vec!["s3".to_owned(), "backblaze".to_owned()],
                other => vec![other.to_owned()],
            },
            access_key_id: text("accessKeyId").to_owned(),
            secret_access_key: text("secretAccessKey").to_owned(),
        };
        if !valid(&created, &paths.key_dir) {
            return Err(xpanel_err(
                ErrorCode::Validation,
                "the access key or secret key is not in a valid S3 form",
            ));
        }
        created
    } else {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "invalid credential profile",
        ));
    };
    file.profiles.push(created);
    if let Some(dir) = paths.credentials.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|_| unavailable("the credential folder is missing"))?;
    }
    atomic_write_json(&paths.credentials, &file, 0o600)?;
    let view = profiles_view(paths)?;
    let profile = view["profiles"]
        .as_array()
        .and_then(|a| a.iter().find(|p| p["ref"] == r))
        .cloned()
        .ok_or_else(|| unavailable("the new credential profile needs review"))?;
    Ok(json!({ "profile": profile }))
}

/// Removes the profile `r` when no destination names it (`used_by` lists those that do); an SSH
/// key profile's key pair is deleted with it, so no unused secret stays on the server.
pub fn delete_profile(paths: &TransportPaths, r: &str, used_by: &[String]) -> Result<Value> {
    if !is_credential_ref(r) || r == LOCAL_DISK_REF {
        return Err(xpanel_err(
            ErrorCode::Validation,
            "this credential profile cannot be removed",
        ));
    }
    let mut file = read_file(paths)?;
    let at = file
        .profiles
        .iter()
        .position(|c| c.r#ref() == r)
        .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "backup credential profile not found"))?;
    if !used_by.is_empty() {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            "a backup destination uses this profile; change or delete the destination first",
            &[
                ("stateChanged", json!(false)),
                ("destinations", json!(used_by)),
            ],
        ));
    }
    let removed = file.profiles.remove(at);
    atomic_write_json(&paths.credentials, &file, 0o600)?;
    if let Some(file) = removed.key_file() {
        for key in [file.to_owned(), format!("{file}.pub")] {
            match std::fs::remove_file(&key) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(xpanel_err_detail(
                        ErrorCode::PreconditionFailed,
                        "the profile is removed, but its key file could not be deleted",
                        &[("stateChanged", json!(true)), ("path", json!(key))],
                    ));
                }
                _ => {}
            }
        }
    }
    Ok(json!({ "ref": r, "removed": true }))
}

// ---------------------------------------------------------------- SigV4

/// AWS Signature Version 4 headers for one S3 request (path-style, `path` already canonical).
/// `host` is signed but left out of the answer, since curl sends it from the URL.
#[allow(clippy::too_many_arguments)]
pub fn sign_s3(
    method: &str,
    host: &str,
    path: &str,
    region: &str,
    access_key_id: &str,
    secret_access_key: &str,
    payload_sha256: &str,
    amz_date: &str,
    extra: &[(&str, &str)],
    query: &str,
) -> Vec<(String, String)> {
    let day = &amz_date[..8];
    let mut headers: Vec<(String, String)> = vec![
        ("host".into(), host.into()),
        ("x-amz-content-sha256".into(), payload_sha256.into()),
        ("x-amz-date".into(), amz_date.into()),
    ];
    headers.extend(
        extra
            .iter()
            .map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_owned())),
    );
    headers.sort();
    let signed: Vec<&str> = headers.iter().map(|(k, _)| k.as_str()).collect();
    let signed = signed.join(";");
    let canonical_headers: String = headers.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let canonical =
        format!("{method}\n{path}\n{query}\n{canonical_headers}\n{signed}\n{payload_sha256}");
    let scope = format!("{day}/{region}/s3/aws4_request");
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        hex(&Sha256::digest(canonical.as_bytes()))
    );
    let mac = |key: &[u8], data: &str| -> Vec<u8> {
        let mut m = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("hmac accepts any key");
        m.update(data.as_bytes());
        m.finalize().into_bytes().to_vec()
    };
    let mut key = mac(format!("AWS4{secret_access_key}").as_bytes(), day);
    for part in [region, "s3", "aws4_request"] {
        key = mac(&key, part);
    }
    let signature = hex(&mac(&key, &to_sign));
    headers.retain(|(k, _)| k != "host");
    headers.push((
        "authorization".into(),
        format!(
            "AWS4-HMAC-SHA256 Credential={access_key_id}/{scope}, SignedHeaders={signed}, Signature={signature}"
        ),
    ));
    headers
}

fn amz_now() -> String {
    let now = time::OffsetDateTime::now_utc();
    format!(
        "{:04}{:02}{:02}T{:02}{:02}{:02}Z",
        now.year(),
        u8::from(now.month()),
        now.day(),
        now.hour(),
        now.minute(),
        now.second()
    )
}

/// The file that carries an archive's sha256 beside it at a destination, as `sha256sum` prints
/// it. It is no archive name, so no listing shows it.
pub fn checksum_name(file: &str) -> String {
    format!("{file}.sha256")
}

/// Copies the next `limit` bytes of `from` over the file `to`; answers how many there were and
/// their sha256.
fn cut_part(from: &mut File, limit: u64, to: &Path) -> std::io::Result<(u64, String)> {
    use std::io::{Read, Write};
    use std::os::unix::fs::OpenOptionsExt;
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(to)?;
    let mut from = from.take(limit);
    let (mut sum, mut bytes, mut buf) = (Sha256::new(), 0, vec![0u8; 1 << 16]);
    loop {
        let n = from.read(&mut buf)?;
        if n == 0 {
            return Ok((bytes, hex(&sum.finalize())));
        }
        out.write_all(&buf[..n])?;
        sum.update(&buf[..n]);
        bytes += n as u64;
    }
}

/// What a signed request carries.
pub enum Body<'a> {
    None,
    Upload(&'a Path, String),
    /// The answer goes to this file.
    Output(&'a Path),
    /// An upload whose answer is wanted with its headers, where a part's `ETag` is.
    Part(&'a Path, String),
}

/// The curl argv for one signed request; headers go on its standard input (`--header @-`).
pub fn curl_argv(method: &str, url: &str, body: &Body<'_>, timeout: u32) -> Vec<String> {
    let mut argv: Vec<String> = [
        CURL,
        "--silent",
        "--show-error",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--max-redirs",
        "0",
        "--max-time",
        &timeout.to_string(),
        "--speed-limit",
        "1",
        "--speed-time",
        &SILENCE_SECS.to_string(),
        "--request",
        method,
        "--header",
        "@-",
        "--write-out",
        "\n%{http_code}",
    ]
    .map(str::to_owned)
    .to_vec();
    if let Body::Part(..) = body {
        argv.extend(["--dump-header", "-"].map(str::to_owned));
    }
    let file = match body {
        Body::None => None,
        Body::Upload(p, _) | Body::Part(p, _) => Some(("--upload-file", p)),
        Body::Output(p) => Some(("--output", p)),
    };
    if let Some((option, path)) = file {
        argv.push(option.into());
        argv.push(path.to_string_lossy().into_owned());
    }
    argv.push("--".into());
    argv.push(url.to_owned());
    argv
}

struct S3<'a> {
    authority: &'a str,
    bucket: &'a str,
    region: &'a str,
    prefix: &'a str,
    access: &'a str,
    secret: &'a str,
}

impl S3<'_> {
    /// Sends one request for an object key under the prefix; answers the HTTP status and body.
    async fn request(
        &self,
        executor: &LinuxHostExecutor,
        method: &str,
        key: &str,
        body: Body<'_>,
        timeout: u32,
    ) -> Result<(u16, Vec<u8>)> {
        let path = format!("/{}/{}/{key}", self.bucket, self.prefix);
        self.send(executor, method, &path, "", body, timeout).await
    }

    /// Sends one signed request; `query` is already in canonical (sorted, encoded) form.
    async fn send(
        &self,
        executor: &LinuxHostExecutor,
        method: &str,
        path: &str,
        query: &str,
        body: Body<'_>,
        timeout: u32,
    ) -> Result<(u16, Vec<u8>)> {
        let payload = match &body {
            Body::Upload(_, sha) | Body::Part(_, sha) => sha,
            Body::None | Body::Output(_) => EMPTY_SHA256,
        };
        let headers = sign_s3(
            method,
            self.authority,
            path,
            self.region,
            self.access,
            self.secret,
            payload,
            &amz_now(),
            &[],
            query,
        );
        let mut input: String = headers.iter().map(|(k, v)| format!("{k}: {v}\n")).collect();
        if method == "POST" && matches!(body, Body::None) {
            input.push_str("content-length: 0\n");
        }
        let url = if query.is_empty() {
            format!("https://{}{path}", self.authority)
        } else {
            format!("https://{}{path}?{query}", self.authority)
        };
        let argv = curl_argv(method, &url, &body, timeout);
        let out = executor
            .run_command_input(&argv, None, Some(input.as_bytes()))
            .await?;
        let body = out.stdout.as_bytes();
        let split = body.iter().rposition(|b| *b == b'\n').unwrap_or(0);
        let code = std::str::from_utf8(&body[split..])
            .ok()
            .and_then(|s| s.trim().parse::<u16>().ok())
            .unwrap_or(0);
        // curl may end before the whole answer; a refusal it did receive says more than that.
        if !out.ok && code < 300 {
            return Err(unavailable(&curl_failure(&out)));
        }
        Ok((code, body[..split].to_vec()))
    }

    /// The archives under the prefix, page by page (ListObjectsV2).
    async fn list(&self, executor: &LinuxHostExecutor) -> Result<Vec<RemoteArchive>> {
        let mut out = Vec::new();
        let mut token: Option<String> = None;
        for _ in 0..MAX_LIST_PAGES {
            let mut query = token
                .as_deref()
                .map(|t| format!("continuation-token={}&", uri_encode(t)))
                .unwrap_or_default();
            query.push_str(&format!(
                "list-type=2&prefix={}",
                uri_encode(&format!("{}/", self.prefix))
            ));
            let path = format!("/{}", self.bucket);
            let (code, body) = self
                .send(
                    executor,
                    "GET",
                    &path,
                    &query,
                    Body::None,
                    PROBE_TIMEOUT_SECS,
                )
                .await?;
            if code != 200 {
                return Err(unavailable(&format!(
                    "the storage answered HTTP {code} to the listing"
                )));
            }
            let body = String::from_utf8_lossy(&body);
            for item in body.split("<Contents>").skip(1) {
                let (Some(key), Some(bytes)) = (xml_text(item, "Key"), xml_text(item, "Size"))
                else {
                    continue;
                };
                let Some((folder, file)) = key
                    .strip_prefix(self.prefix)
                    .and_then(|k| k.strip_prefix('/'))
                    .and_then(|k| k.split_once('/'))
                else {
                    continue;
                };
                out.extend(archive_in(folder, file, bytes.parse().unwrap_or(0)));
            }
            token = xml_text(&body, "NextContinuationToken")
                .filter(|_| xml_text(&body, "IsTruncated") == Some("true"))
                .map(str::to_owned);
            if token.is_none() {
                return Ok(out);
            }
        }
        Err(unavailable("the destination holds too many files to list"))
    }
}

/// One object of an S3 storage, which takes signed requests: the method, the query and the body.
trait S3Object: Sync {
    fn send(
        &self,
        method: &str,
        query: &str,
        body: Body<'_>,
    ) -> impl Future<Output = Result<(u16, Vec<u8>)>> + Send;
}

struct StoredObject<'a> {
    s3: S3<'a>,
    executor: &'a LinuxHostExecutor,
    path: String,
}

impl S3Object for StoredObject<'_> {
    async fn send(&self, method: &str, query: &str, body: Body<'_>) -> Result<(u16, Vec<u8>)> {
        let (executor, path) = (self.executor, &self.path);
        self.s3
            .send(executor, method, path, query, body, TRANSFER_TIMEOUT_SECS)
            .await
    }
}

/// Sends `local` as an S3 multipart upload of parts of `part` bytes. An upload that does not end
/// whole is removed at the storage, which would keep and bill its parts otherwise.
async fn send_in_parts(
    object: &impl S3Object,
    local: &Path,
    work_dir: &Path,
    part: u64,
) -> Result<()> {
    let refused =
        |code: u16| unavailable(&format!("the storage answered HTTP {code} to the upload"));
    let (code, answer) = object.send("POST", "uploads=", Body::None).await?;
    let id = xml_text(&String::from_utf8_lossy(&answer), "UploadId")
        .filter(|_| code == 200)
        .map(uri_encode)
        .ok_or_else(|| refused(code))?;
    let upload = format!("uploadId={id}");
    let cut = crate::cpanel_fetch::Removed(
        work_dir.join(format!("part-{}", uuid::Uuid::new_v4().simple())),
    );
    let parts = async {
        let unread = || unavailable("the archive to send cannot be read");
        let mut from = File::open(local).map_err(|_| unread())?;
        let total = from.metadata().map_err(|_| unread())?.len();
        let (mut sent, mut list) = (0, String::new());
        for number in 1.. {
            crate::backups::stop_point("the upload was stopped")?;
            let to = cut.0.clone();
            let (bytes, sha, back) = job_progress::blocking(move || {
                cut_part(&mut from, part, &to).map(|(bytes, sha)| (bytes, sha, from))
            })
            .await
            .map_err(|_| unread())?
            .map_err(|_| unavailable("a part of the archive could not be prepared"))?;
            from = back;
            if bytes == 0 {
                break;
            }
            let query = format!("partNumber={number}&{upload}");
            let mut tries = 1;
            let tag = loop {
                let answer = object
                    .send("PUT", &query, Body::Part(&cut.0, sha.clone()))
                    .await;
                match answer {
                    Ok((200, headers)) => break etag(&headers).ok_or_else(|| refused(200))?,
                    _ if tries < S3_PART_TRIES && !job_progress::cancel_requested() => tries += 1,
                    Ok((code, _)) => return Err(refused(code)),
                    Err(e) => return Err(e),
                }
            };
            list.push_str(&format!(
                "<Part><PartNumber>{number}</PartNumber><ETag>{tag}</ETag></Part>"
            ));
            sent += bytes;
            job_progress::bytes(sent, Some(total));
        }
        let list = format!("<CompleteMultipartUpload>{list}</CompleteMultipartUpload>");
        crate::state_store::atomic_write_bytes(&cut.0, list.as_bytes(), 0o600)?;
        let sum = hex(&Sha256::digest(list.as_bytes()));
        let (code, answer) = object
            .send("POST", &upload, Body::Upload(&cut.0, sum))
            .await?;
        // The storage may answer 200 first and name an error in the body after it.
        if code == 200
            && String::from_utf8_lossy(&answer).contains("<CompleteMultipartUploadResult")
        {
            Ok(())
        } else {
            Err(refused(code))
        }
    }
    .await;
    let Err(e) = parts else { return Ok(()) };
    match object.send("DELETE", &upload, Body::None).await {
        Ok((200..300 | 404, _)) => Err(e),
        _ => Err(unavailable(&format!(
            "{}; its unfinished upload could not be removed from the storage",
            e.message
        ))),
    }
}

/// The `ETag` among the response headers curl printed; the last one, after any interim answer.
fn etag(headers: &[u8]) -> Option<String> {
    String::from_utf8_lossy(headers)
        .lines()
        .filter_map(|line| line.split_once(':'))
        .filter(|(name, _)| name.eq_ignore_ascii_case("etag"))
        .map(|(_, tag)| tag.trim().to_owned())
        .rfind(|tag| !tag.is_empty() && !tag.contains(['<', '>', '&']))
}

/// AWS URI encoding of a query value: unreserved characters stay, every other byte is `%XX`.
fn uri_encode(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The text of the first `<tag>` element; archive keys never need entity decoding.
fn xml_text<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let start = xml.find(&format!("<{tag}>"))? + tag.len() + 2;
    let len = xml[start..].find(&format!("</{tag}>"))?;
    Some(&xml[start..start + len])
}

// ---------------------------------------------------------------- SFTP

/// sftp(1) in batch mode reading commands from its standard input; only pinned host keys pass.
pub fn sftp_argv(host: &str, port: u16, user: &str, key: &str, known_hosts: &str) -> Vec<String> {
    let mut argv: Vec<String> = vec![
        SFTP.into(),
        "-F".into(),
        "none".into(),
        "-b".into(),
        "-".into(),
    ];
    for o in [
        "BatchMode=yes".to_owned(),
        "IdentitiesOnly=yes".to_owned(),
        format!("IdentityFile={key}"),
        "StrictHostKeyChecking=yes".to_owned(),
        format!("UserKnownHostsFile={known_hosts}"),
        "GlobalKnownHostsFile=none".to_owned(),
        "ConnectTimeout=15".to_owned(),
        format!("ServerAliveInterval={}", SILENCE_SECS / 3),
    ] {
        argv.push("-o".into());
        argv.push(o);
    }
    argv.extend([
        "-P".into(),
        port.to_string(),
        "--".into(),
        format!("{user}@{host}"),
    ]);
    argv
}

/// The name an SFTP or FTP upload has until it is whole. One that broke off is written over by
/// the next upload to its folder.
const UPLOAD_PART: &str = ".xpanel-part";

/// Batch lines of a binary upload; a `-` line may fail: the folder exists, or no file of that
/// name does. The file takes its name once it is whole.
pub fn sftp_upload_batch(base: &str, folder: &str, local: &str, file: &str) -> String {
    let (mut lines, dir) = sftp_make_folders(base, folder);
    let dir = dir.trim_end_matches('/');
    lines.push(format!("put \"{local}\" \"{dir}/{UPLOAD_PART}\""));
    lines.push(format!("-rm \"{dir}/{file}\""));
    lines.push(format!("rename \"{dir}/{UPLOAD_PART}\" \"{dir}/{file}\""));
    lines.join("\n") + "\n"
}

/// The sftp commands that create `base/folder` part by part, and that folder. A part that exists
/// already is no error (`-`).
fn sftp_make_folders(base: &str, folder: &str) -> (Vec<String>, String) {
    let mut lines = Vec::new();
    let mut dir = String::new();
    for part in base.split('/').chain(std::iter::once(folder)) {
        if part.is_empty() {
            dir.push('/');
            continue;
        }
        if !dir.is_empty() && !dir.ends_with('/') {
            dir.push('/');
        }
        dir.push_str(part);
        lines.push(format!("-mkdir \"{dir}\""));
    }
    (lines, dir)
}

/// Creates the remote folder an rsync transfer writes to. A refusal shows in the transfer itself.
async fn make_remote_folders(
    executor: &LinuxHostExecutor,
    sftp: &[String],
    base: &str,
    folder: &str,
) -> Result<()> {
    let (lines, _) = sftp_make_folders(base, folder);
    let batch = lines.join("\n") + "\n";
    executor
        .run_command_input(sftp, None, Some(batch.as_bytes()))
        .await?;
    Ok(())
}

fn known_hosts_path(paths: &TransportPaths, digest: &str) -> PathBuf {
    paths.known_hosts_dir.join(digest)
}

/// Pins the host keys the server offers now, the first time this target is probed; later
/// transfers accept only them. Answers the SHA-256 fingerprints for the operator to compare.
async fn pin_host_keys(
    executor: &LinuxHostExecutor,
    paths: &TransportPaths,
    digest: &str,
    host: &str,
    port: u16,
) -> Result<Vec<String>> {
    let file = known_hosts_path(paths, digest);
    if !file.exists() {
        ensure_dir(&paths.known_hosts_dir)?;
        let argv: Vec<String> = [
            SSH_KEYSCAN,
            "-T",
            "10",
            "-t",
            "ed25519,ecdsa,rsa",
            "-p",
            &port.to_string(),
            "--",
            host,
        ]
        .map(str::to_owned)
        .to_vec();
        let out = executor.run_command(&argv).await?;
        let lines: String = out
            .stdout
            .lines()
            .filter(|l| !l.starts_with('#') && l.split(' ').count() == 3)
            .map(|l| format!("{l}\n"))
            .collect();
        if !out.ok || lines.is_empty() {
            return Err(unavailable(
                "the SFTP server did not offer a host key; check the host name and port",
            ));
        }
        crate::state_store::atomic_write_bytes(&file, lines.as_bytes(), 0o600)?;
    }
    let out = executor
        .run_command(&[
            SSH_KEYGEN.to_owned(),
            "-l".to_owned(),
            "-f".to_owned(),
            file.to_string_lossy().into_owned(),
        ])
        .await?;
    Ok(out
        .stdout
        .lines()
        .filter_map(|l| {
            let mut words = l.split_whitespace();
            let fp = words.nth(1)?;
            let kind = words.last()?;
            Some(format!("{fp} {kind}"))
        })
        .collect())
}

// ---------------------------------------------------------------- rsync

/// The options of ssh(1) for a program that runs it: the key profile, only the pinned host keys.
fn ssh_options(key: &str, known_hosts: &str) -> String {
    format!(
        "-F none -i {key} -o IdentitiesOnly=yes -o BatchMode=yes \
         -o StrictHostKeyChecking=yes -o UserKnownHostsFile={known_hosts} \
         -o GlobalKnownHostsFile=none -o ConnectTimeout=15 \
         -o ServerAliveInterval={}",
        SILENCE_SECS / 3
    )
}

/// rsync(1) over ssh(1) with the key profile and only the pinned host keys; `--protect-args`
/// keeps the remote path away from the remote shell, and nothing is ever deleted remotely.
/// The remote folder has to exist: [`sftp_make_folders`] creates it, as `--mkpath` needs rsync 3.2.3
/// on both ends.
pub fn rsync_argv(port: u16, key: &str, known_hosts: &str, from: &str, to: &str) -> Vec<String> {
    let ssh = format!("{SSH} {} -p {port}", ssh_options(key, known_hosts));
    [
        RSYNC,
        "--protect-args",
        &format!("--timeout={SILENCE_SECS}"),
        "-e",
        &ssh,
        "--",
        from,
        to,
    ]
    .map(str::to_owned)
    .to_vec()
}

/// The last non-empty stderr line of a failed command, bounded, as the operator's hint.
/// The line that says why a program failed. sftp ends with "Connection closed" after its reason.
fn last_error_line(stderr: &str, fallback: &str) -> String {
    let mut lines = stderr.lines().map(str::trim).filter(|l| !l.is_empty());
    let last = lines.next_back().unwrap_or(fallback);
    Some(last)
        .filter(|l| l.trim_end_matches('.') != "Connection closed")
        .or_else(|| lines.next_back())
        .unwrap_or(last)
        .chars()
        .take(300)
        .collect()
}

// ---------------------------------------------------------------- FTP

/// What one curl run does at an FTP path.
pub enum FtpAction<'a> {
    /// Under a passing name first; the file takes its own once it is whole.
    Upload(&'a Path),
    Download(&'a Path),
    Delete,
    /// The long listing (LIST) of the folder at the path, on standard output.
    List,
}

/// A quoted curl config value: backslash and double quote escaped, nothing on a new line.
fn config_value(v: &str) -> String {
    let mut out = String::with_capacity(v.len() + 2);
    out.push('"');
    for c in v.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// One FTP login, pinned to the public address resolved when the transfer started.
pub struct Ftp<'a> {
    pub implicit_tls: bool,
    pub host: &'a str,
    pub port: u16,
    pub address: std::net::IpAddr,
    pub user: &'a str,
    pub password: &'a str,
}

impl Ftp<'_> {
    /// The curl config for one action at `path` (absolute or relative to the login directory).
    /// It carries the login, so it only ever goes to curl's standard input. TLS is required
    /// either way (`ftps://` implicit, `ftp://` with AUTH TLS), the certificate is verified for
    /// the host name, and the data connection goes to the pinned address, never one the
    /// server names in its PASV answer.
    pub fn config(&self, path: &str, action: &FtpAction<'_>, timeout: u32) -> String {
        let scheme = if self.implicit_tls { "ftps" } else { "ftp" };
        let url_path = |p: &str| match p.strip_prefix('/') {
            Some(abs) => format!("%2F{abs}"),
            None => p.to_owned(),
        };
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        let target = match action {
            FtpAction::Upload(_) => format!("{}/{UPLOAD_PART}", url_path(dir)),
            // The listing of the folder is the request the DELE command rides on.
            FtpAction::Delete => format!("{}/", url_path(dir)),
            FtpAction::List => format!("{}/", url_path(path)),
            _ => url_path(path),
        };
        let pinned = match self.address {
            std::net::IpAddr::V6(a) => format!("[{a}]"),
            std::net::IpAddr::V4(a) => a.to_string(),
        };
        let mut lines = vec![
            format!(
                "url = {}",
                config_value(&format!("{scheme}://{}:{}/{target}", self.host, self.port))
            ),
            format!(
                "resolve = {}",
                config_value(&format!("{}:{}:{pinned}", self.host, self.port))
            ),
            format!("proto = \"={scheme}\""),
            "ssl-reqd".to_owned(),
            // With TLS 1.3 some servers (vsftpd 3.0.5) lose the end of a large upload.
            "tls-max = 1.2".to_owned(),
            "ftp-skip-pasv-ip".to_owned(),
            format!(
                "user = {}",
                config_value(&format!("{}:{}", self.user, self.password))
            ),
            format!("max-time = {timeout}"),
            "connect-timeout = 15".to_owned(),
            "speed-limit = 1".to_owned(),
            format!("speed-time = {SILENCE_SECS}"),
            "silent".to_owned(),
            "show-error".to_owned(),
        ];
        match action {
            FtpAction::Upload(local) => {
                lines.push("ftp-create-dirs".to_owned());
                lines.push(format!(
                    "upload-file = {}",
                    config_value(&local.to_string_lossy())
                ));
                // After the transfer, in its folder; `*` lets a command fail.
                for command in [
                    format!("*DELE {name}"),
                    format!("RNFR {UPLOAD_PART}"),
                    format!("RNTO {name}"),
                ] {
                    lines.push(format!("quote = {}", config_value(&format!("-{command}"))));
                }
            }
            FtpAction::Download(local) => {
                lines.push(format!(
                    "output = {}",
                    config_value(&local.to_string_lossy())
                ));
            }
            FtpAction::Delete => {
                lines.push("list-only".to_owned());
                lines.push(format!("quote = {}", config_value(&format!("DELE {path}"))));
            }
            FtpAction::List => {}
        }
        lines.join("\n") + "\n"
    }

    async fn run(
        &self,
        executor: &LinuxHostExecutor,
        path: &str,
        action: FtpAction<'_>,
        timeout: u32,
    ) -> Result<CommandResult> {
        let config = self.config(path, &action, timeout);
        executor
            .run_command_input(&ftp_argv(), None, Some(config.as_bytes()))
            .await
    }
}

/// curl reads everything, the login included, from the config on its standard input.
pub fn ftp_argv() -> Vec<String> {
    [CURL, "-q", "--config", "-"].map(str::to_owned).to_vec()
}

/// Why a transfer failed, from how curl ended; curl's own text is not shown, since it is not
/// needed and could echo server replies.
fn curl_failure(out: &CommandResult) -> String {
    let code = out.code;
    let why = match code {
        -1 if out.stderr == TIMED_OUT => {
            return "the transfer was stopped at its time limit".to_owned();
        }
        6 => "the name of the remote server was not found",
        7 => "the remote server refused the connection or could not be reached",
        9 | 78 => "the remote folder or file could not be reached",
        18 | 52 | 55 | 56 => "the connection to the remote server broke",
        21 => "the remote server refused to rename or remove the file",
        23 => "the file could not be written on this server; its disk may be full",
        25 => "the remote server refused the upload",
        26 => "the file to send could not be read on this server",
        28 => "the remote server did not answer in time",
        35 | 60 | 64 => "the remote server did not complete a verified TLS session",
        67 => "the remote server refused the login",
        _ => "the transfer failed",
    };
    format!("{why} (curl exit {code})")
}

async fn ftp_address(host: &str, port: u16) -> Result<std::net::IpAddr> {
    crate::alerts::public_address(host, port)
        .await
        .map_err(|_| unavailable("the FTP server does not resolve to a public address"))
}

// ---------------------------------------------------------------- local disk

/// Opens a directory without following a final link. It must be owned by `owner` and writable
/// by no one else, so no other user can swap what lies under it; every later step goes through
/// the open descriptor, never the saved path again.
fn open_owned_dir(path: &Path, owner: u32) -> std::result::Result<File, &'static str> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let dir = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(path)
        .map_err(|_| "the local folder must exist and be a real directory, not a link")?;
    let meta = dir
        .metadata()
        .map_err(|_| "the local folder cannot be read")?;
    if !meta.is_dir() || meta.uid() != owner || meta.mode() & 0o022 != 0 {
        return Err("the local folder must be owned by root and writable by root only");
    }
    Ok(dir)
}

const STORE_UNREADABLE: &str = "the local archive store cannot be read";
/// What a test says before the first backup of the server, which makes the store.
const STORE_NOT_MADE: &str = msgid(
    "The first backup of this server makes the local archive store. Run a backup, then test this destination again",
);

/// The destination folder, also on another filesystem than the local archive store, so one
/// failed disk never takes both copies.
fn open_local_target(
    directory: &Path,
    archive_root: &Path,
    owner: u32,
) -> std::result::Result<File, &'static str> {
    use std::os::unix::fs::MetadataExt;
    let dir = open_owned_dir(directory, owner)?;
    let store = std::fs::metadata(archive_root).map_err(|_| STORE_UNREADABLE)?;
    if dir.metadata().map(|m| m.dev()).ok() != Some(store.dev()) {
        return Ok(dir);
    }
    Err("the local folder is on the same disk as the local archives; choose a separate disk")
}

/// `name` inside an open directory, reached through its descriptor.
fn in_dir(dir: &File, name: &str) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}/{name}", dir.as_raw_fd()))
}

/// A subfolder of `dir`, created mode 0700 when missing and checked like its parent.
fn local_subfolder(dir: &File, name: &str, owner: u32) -> std::result::Result<File, &'static str> {
    use std::os::unix::fs::DirBuilderExt;
    match std::fs::DirBuilder::new()
        .mode(0o700)
        .create(in_dir(dir, name))
    {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(_) => return Err("the archive folder could not be created"),
    }
    open_owned_dir(&in_dir(dir, name), owner)
}

/// Copies `src` to `name` in `dir` through a new `.part-<uuid>` file (mode 0600, never a link),
/// synced before it is renamed into place.
fn write_local(dir: &File, name: &str, src: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let part = in_dir(dir, &format!(".part-{}", uuid::Uuid::new_v4()));
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&part)?;
    let written = File::open(src)
        .and_then(|mut from| std::io::copy(&mut from, &mut out))
        .and_then(|_| out.sync_all())
        .and_then(|()| std::fs::rename(&part, in_dir(dir, name)));
    if written.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    written
}

/// Copies the regular file `name` in `dir` over the file `into`, until the job is asked to stop.
fn read_local(dir: &File, name: &str, into: &Path) -> std::io::Result<()> {
    use std::io::{Error, Read};
    let mut from = crate::peer_auth::open_nofollow_readonly(&in_dir(dir, name))
        .map_err(|e| Error::other(e.message))?;
    let mut out = std::fs::OpenOptions::new().write(true).open(into)?;
    while std::io::copy(&mut Read::take(&mut from, 1 << 23), &mut out)? > 0 {
        if job_progress::cancel_requested() {
            return Err(Error::other("stopped as asked"));
        }
    }
    Ok(())
}

/// Why the local folder cannot take archives. `backed_up` says that the archive store was there
/// once, so that its absence is a failure.
fn local_refusal(
    directory: &str,
    archive_root: &Path,
    backed_up: bool,
    owner: u32,
) -> Option<&'static str> {
    let why = open_local_target(Path::new(directory), archive_root, owner).err()?;
    let not_made = why == STORE_UNREADABLE
        && !backed_up
        && std::fs::symlink_metadata(archive_root)
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
    Some(if not_made { STORE_NOT_MADE } else { why })
}

// ---------------------------------------------------------------- destinations

/// The destination's stored credential and its revision; a local destination has none (its
/// built-in profile is checked by `transport`).
fn credential_for(
    paths: &TransportPaths,
    dest: &BackupDestination,
) -> Result<(Option<StoredCredential>, String)> {
    if dest.protocol == "local" {
        return Ok((None, local_disk_revision()));
    }
    let file = read_file(paths)?;
    let r = dest.credential_ref.as_deref().unwrap_or_default();
    let c = file
        .profiles
        .into_iter()
        .find(|c| c.r#ref() == r && c.kinds().contains(&dest.protocol))
        .ok_or_else(|| {
            unavailable("the destination's credential profile is missing on this server")
        })?;
    let rev = revision(&c);
    Ok((Some(c), rev))
}

pub fn proof_path(state_root: &Path, id: &str) -> PathBuf {
    state_root
        .join(xpanel_state::paths::SERVER_DIR)
        .join(PROOF_DIR)
        .join(format!("{id}.json"))
}

pub fn read_destination(state_root: &Path, id: &str) -> Result<Option<BackupDestination>> {
    if !is_destination_id(id) {
        return Err(xpanel_err(ErrorCode::Validation, "invalid destination id"));
    }
    read_json_if_exists(
        &state_root
            .join("server/backups/destinations")
            .join(format!("{id}.json")),
    )
}

/// The names of the destinations whose profile is `r`. A destination file that cannot be read
/// counts as using it, so a profile is never removed under a destination nobody can check.
pub fn destinations_using(state_root: &Path, r: &str) -> Result<Vec<String>> {
    let dir = state_root.join("server/backups/destinations");
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(_) => return Err(unavailable("the backup destinations cannot be read")),
    };
    let mut names = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        match read_json_if_exists::<BackupDestination>(&path) {
            Ok(Some(d)) if d.credential_ref.as_deref() != Some(r) => {}
            Ok(Some(d)) => names.push(d.name),
            _ => names.push(
                path.file_stem()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
            ),
        }
    }
    Ok(names)
}

fn is_destination_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// Random text, not raw bytes: an S3 read-back comes through the command output, which is text.
fn probe_bytes() -> Vec<u8> {
    (0..PROBE_BYTES / 32)
        .map(|_| uuid::Uuid::new_v4().simple().to_string())
        .collect::<String>()
        .into_bytes()
}

/// What a probe that did not pass comes to.
fn probe_outcome(cleaned: bool, error: Option<&str>) -> &'static str {
    match (cleaned, error) {
        (_, Some(STORE_NOT_MADE)) => "no-backup-yet",
        (true, _) => "failed",
        (false, _) => "unknown",
    }
}

/// A trial restore: keeps random bytes at the destination as an archive is kept, brings them back,
/// compares and removes them. It needs the recovery sheet to be saved. On success the proof binds
/// the saved target, the credential revision, the recovery key and the pinned host keys.
/// `backed_up` says that a backup of this server made an archive before.
pub async fn probe(
    executor: &LinuxHostExecutor,
    paths: &TransportPaths,
    state_root: &Path,
    id: &str,
    body: &Value,
    backed_up: bool,
) -> Result<Value> {
    let expected = body
        .get("expectedTargetDigest")
        .and_then(Value::as_str)
        .ok_or_else(|| xpanel_err(ErrorCode::Validation, "the read target digest is required"))?;
    let dest = read_destination(state_root, id)?
        .ok_or_else(|| xpanel_err(ErrorCode::NotFound, "backup destination no longer exists"))?;
    let digest = target_digest(&dest);
    if digest != expected {
        return Err(xpanel_err_detail(
            ErrorCode::Conflict,
            "backup destination changed; read it again",
            &[("stateChanged", json!(false))],
        ));
    }
    let recovery = paths.keys.saved()?;
    let target = transport(&dest).map_err(unavailable)?;
    let (cred, cred_rev) = credential_for(paths, &dest)?;
    ensure_dir(&paths.work_dir)?;
    let key = format!(".xpanel-probe-{}", uuid::Uuid::new_v4());
    let payload = probe_bytes();
    let back = Removed(paths.work_dir.join(format!("{key}.back")));
    crate::state_store::atomic_write_bytes(&back.0, b"", 0o600)?;
    let mut host_keys = Vec::new();
    if let Transport::Sftp { host, port, .. } | Transport::Rsync { host, port, .. } = &target {
        host_keys = pin_host_keys(executor, paths, &digest, host, *port).await?;
    }
    let refused = match &target {
        // A destination that passed a test before was compared with the store.
        Transport::Local { directory } => local_refusal(
            directory,
            &paths.archive_root,
            backed_up || proof_path(state_root, id).exists(),
            ROOT_UID,
        ),
        _ => None,
    };
    let quick = executor.for_unit_job();
    let (matched, cleaned, error) = match (&target, cred.as_ref()) {
        _ if refused.is_some() => (false, true, refused.map(str::to_owned)),
        (
            Transport::Ftp {
                implicit_tls,
                host,
                port,
                user,
                base,
            },
            Some(StoredCredential::Password { password, .. }),
        ) => {
            let ftp = Ftp {
                implicit_tls: *implicit_tls,
                host,
                port: *port,
                address: ftp_address(host, *port).await?,
                user,
                password,
            };
            let sealed = Removed(paths.work_dir.join(&key));
            let plain = Removed(paths.work_dir.join(format!("{key}.plain")));
            crate::state_store::atomic_write_bytes(&plain.0, &payload, 0o600)?;
            crate::state_store::atomic_write_bytes(&sealed.0, b"", 0o600)?;
            let encrypted = recovery.encrypt(&plain.0, &sealed.0);
            encrypted.map_err(|_| unavailable("the probe file could not be encrypted"))?;
            let remote = format!("{base}/{key}");
            let put = ftp
                .run(
                    executor,
                    &remote,
                    FtpAction::Upload(&sealed.0),
                    PROBE_TIMEOUT_SECS,
                )
                .await?;
            let got = ftp
                .run(
                    executor,
                    &remote,
                    FtpAction::Download(&back.0),
                    PROBE_TIMEOUT_SECS,
                )
                .await?;
            let matched = put.ok
                && got.ok
                && std::fs::File::open(&back.0)
                    .is_ok_and(|file| recovery.decrypt(file, &plain.0).is_ok())
                && std::fs::read(&plain.0).ok().as_deref() == Some(payload.as_slice());
            let del = ftp
                .run(executor, &remote, FtpAction::Delete, PROBE_TIMEOUT_SECS)
                .await?;
            // The read after the delete must fail as "file not found" (curl exit 78).
            let gone = ftp
                .run(
                    executor,
                    &remote,
                    FtpAction::Download(&back.0),
                    PROBE_TIMEOUT_SECS,
                )
                .await?;
            let error = (!matched).then(|| curl_failure(if put.ok { &got } else { &put }));
            (matched, del.ok && gone.code == 78, error)
        }
        _ => {
            let Some(repository) =
                repository(&quick, paths, &digest, &target, cred.as_ref()).await?
            else {
                return Err(unavailable(
                    "the credential profile does not fit this destination",
                ));
            };
            let trial = repository.trial(&payload, &back.0).await;
            (trial.is_ok(), true, trial.err().map(|e| e.message))
        }
    };
    let verified = matched && cleaned;
    if verified {
        let proof = DestinationProof {
            target_digest: digest.clone(),
            credential_ref: dest.credential_ref.clone().unwrap_or_default(),
            credential_revision: cred_rev,
            verified_at: now_iso_utc(),
            host_keys: host_keys.clone(),
            recovery_key: Some(recovery.fingerprint),
        };
        atomic_write_json(&proof_path(state_root, id), &proof, 0o600)?;
    }
    Ok(json!({
        "destinationId": id,
        "targetDigest": digest,
        "outcome": if verified { "verified" } else { probe_outcome(cleaned, error.as_deref()) },
        "cleanupVerified": cleaned,
        "verificationRequired": !cleaned,
        "hostKeys": host_keys,
        "error": error,
    }))
}

/// The repository at a destination, or `None` when its kind or its credential has none.
/// `digest` is the target digest its host keys are pinned for.
async fn repository(
    executor: &LinuxHostExecutor,
    paths: &TransportPaths,
    digest: &str,
    target: &Transport,
    cred: Option<&StoredCredential>,
) -> Result<Option<Repository>> {
    let folder = restic::FOLDER;
    let mut env = restic::bounded_environment();
    let mut options = Vec::new();
    let location = match (target, cred) {
        (
            Transport::S3 {
                authority,
                bucket,
                region,
                prefix,
            },
            Some(StoredCredential::S3 {
                access_key_id,
                secret_access_key,
                ..
            }),
        ) => {
            env.push(("AWS_ACCESS_KEY_ID", access_key_id.clone()));
            env.push(("AWS_SECRET_ACCESS_KEY", secret_access_key.clone()));
            options.push(format!("s3.region={region}"));
            options.push("s3.bucket-lookup=path".to_owned());
            options.push("s3.connections=2".to_owned());
            format!("s3:https://{authority}/{bucket}/{prefix}/{folder}")
        }
        (
            Transport::Sftp {
                host,
                port,
                user,
                base,
            }
            | Transport::Rsync {
                host,
                port,
                user,
                base,
            },
            Some(StoredCredential::Sftp {
                private_key_path, ..
            }),
        ) => {
            let known = known_hosts_path(paths, digest);
            options.push(format!(
                "sftp.args={}",
                ssh_options(private_key_path, &known.to_string_lossy())
            ));
            options.push("sftp.connections=2".to_owned());
            // An absolute folder has two slashes after the port, one of the login's home has one.
            format!("sftp://{user}@{host}:{port}/{base}/{folder}")
        }
        (Transport::Local { directory }, None) => format!("{directory}/{folder}"),
        (
            Transport::Azure {
                account,
                container,
                prefix,
            },
            Some(StoredCredential::Azure { account_key, .. }),
        ) => {
            env.push(("AZURE_ACCOUNT_NAME", account.clone()));
            env.push(("AZURE_ACCOUNT_KEY", account_key.clone()));
            options.push("azure.connections=2".to_owned());
            format!("azure:{container}:/{prefix}/{folder}")
        }
        (
            Transport::Google { bucket, prefix },
            Some(StoredCredential::Google {
                service_account_path,
                project_id,
                ..
            }),
        ) => {
            env.push((
                "GOOGLE_APPLICATION_CREDENTIALS",
                service_account_path.clone(),
            ));
            env.push(("GOOGLE_PROJECT_ID", project_id.clone()));
            options.push("gs.connections=2".to_owned());
            format!("gs:{bucket}:/{prefix}/{folder}")
        }
        (
            Transport::Rest {
                authority,
                user,
                prefix,
            },
            Some(StoredCredential::Password { password, .. }),
        ) => {
            env.push(("RESTIC_REST_USERNAME", user.clone()));
            env.push(("RESTIC_REST_PASSWORD", password.clone()));
            options.push("rest.connections=2".to_owned());
            format!("rest:https://{authority}/{prefix}/{folder}/")
        }
        _ => return Ok(None),
    };
    ensure_dir(&paths.cache_dir)?;
    Ok(Some(Repository {
        program: restic::program(&paths.tool_dir).await?,
        location,
        options,
        executor: executor.with_env(env),
        key_file: paths.keys.file.clone(),
        cache: paths.cache_dir.clone(),
    }))
}

/// How a verified destination is reached.
struct Access {
    target: Transport,
    cred: Option<StoredCredential>,
    /// `None` for one verified before the server had a recovery key: it takes plain archives.
    key: Option<RecoveryKey>,
}

/// How the destination is reached, refused unless the proof of its last probe still matches its
/// saved settings, its credential and the recovery key.
fn verified(paths: &TransportPaths, state_root: &Path, dest: &BackupDestination) -> Result<Access> {
    let target = transport(dest).map_err(unavailable)?;
    let proof: Option<DestinationProof> = read_json_if_exists(&proof_path(state_root, &dest.id))?;
    let (cred, cred_rev) = credential_for(paths, dest)?;
    if !proof_current(dest, proof.as_ref())
        || proof
            .as_ref()
            .is_some_and(|p| p.credential_revision != cred_rev)
    {
        return Err(unavailable(
            "the destination is not verified for its saved settings and key; test it again",
        ));
    }
    let key = match proof.and_then(|p| p.recovery_key) {
        Some(proven) => {
            let key = paths.keys.saved()?;
            if key.fingerprint != proven {
                return Err(unavailable(
                    "the destination was tested with another recovery key; test it again",
                ));
            }
            Some(key)
        }
        None => None,
    };
    Ok(Access { target, cred, key })
}

/// Sends one archive to the destination: into its repository, or as the file
/// `<prefix>/<folder>/<file>` with its checksum beside it, which proves the archive when it is
/// fetched back. Refuses a destination whose proof is stale.
pub async fn upload(
    executor: &LinuxHostExecutor,
    paths: &TransportPaths,
    state_root: &Path,
    dest: &BackupDestination,
    folder: &str,
    local: &Path,
) -> Result<()> {
    let executor = &executor.for_account_data();
    let access = verified(paths, state_root, dest)?;
    let mut file = local
        .file_name()
        .and_then(|f| f.to_str())
        .filter(|f| {
            f.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
        .ok_or_else(|| unavailable("the archive name is not a plain file name"))?
        .to_owned();
    if folder.is_empty()
        || !folder
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(unavailable("the archive folder is not a plain name"));
    }
    let mut sealed = None;
    if let Some(key) = access.key.clone() {
        let digest = target_digest(dest);
        let cred = access.cred.as_ref();
        if let Some(repository) = repository(executor, paths, &digest, &access.target, cred).await?
        {
            if let Transport::Local { directory } = &access.target {
                open_local_target(Path::new(directory), &paths.archive_root, ROOT_UID)
                    .map_err(unavailable)?;
            }
            return repository.keep(folder, local).await;
        }
        let dir = local.parent().unwrap_or(&paths.archive_root);
        let part = crate::backups::encrypted_copy(&key, local, dir).await?;
        file.push_str(SUFFIX);
        sealed = Some(part);
    }
    let local = sealed.as_ref().map_or(local, |part| part.0.as_path());
    let sha = crate::backups::sha256_of(executor, local).await?;
    let line = format!("{sha}  {file}\n");
    put(executor, paths, dest, &access, (folder, &file), local, sha).await?;
    ensure_dir(&paths.work_dir)?;
    let name = checksum_name(&file);
    let beside = Removed(paths.work_dir.join(&name));
    crate::state_store::atomic_write_bytes(&beside.0, line.as_bytes(), 0o600)?;
    let sum = hex(&Sha256::digest(line.as_bytes()));
    put(
        executor,
        paths,
        dest,
        &access,
        (folder, &name),
        &beside.0,
        sum,
    )
    .await
    .map_err(|e| {
        unavailable(&format!(
            "the archive was sent without its checksum: {}",
            e.message
        ))
    })
}

/// Sends the file `local`, whose sha256 is `sha`, to `<prefix>/<folder>/<file>`.
async fn put(
    executor: &LinuxHostExecutor,
    paths: &TransportPaths,
    dest: &BackupDestination,
    access: &Access,
    (folder, file): (&str, &str),
    local: &Path,
    sha: String,
) -> Result<()> {
    match (&access.target, access.cred.as_ref()) {
        (
            Transport::S3 {
                authority,
                bucket,
                region,
                prefix,
            },
            Some(StoredCredential::S3 {
                access_key_id,
                secret_access_key,
                ..
            }),
        ) => {
            let s3 = S3 {
                authority,
                bucket,
                region,
                prefix,
                access: access_key_id,
                secret: secret_access_key,
            };
            let key = format!("{folder}/{file}");
            let size = std::fs::metadata(local).map_or(0, |m| m.len());
            if size > S3_PART_BYTES {
                ensure_dir(&paths.work_dir)?;
                let object = StoredObject {
                    path: format!("/{bucket}/{prefix}/{key}"),
                    s3,
                    executor,
                };
                return send_in_parts(&object, local, &paths.work_dir, S3_PART_BYTES).await;
            }
            let (code, _) = s3
                .request(
                    executor,
                    "PUT",
                    &key,
                    Body::Upload(local, sha),
                    TRANSFER_TIMEOUT_SECS,
                )
                .await?;
            if code != 200 {
                return Err(unavailable(&format!(
                    "the storage answered HTTP {code} to the upload"
                )));
            }
        }
        (
            Transport::Sftp {
                host,
                port,
                user,
                base,
            },
            Some(StoredCredential::Sftp {
                private_key_path, ..
            }),
        ) => {
            let argv = sftp_argv(
                host,
                *port,
                user,
                private_key_path,
                &known_hosts_path(paths, &target_digest(dest)).to_string_lossy(),
            );
            let batch = sftp_upload_batch(base, folder, &local.to_string_lossy(), file);
            let out = executor
                .run_command_input(&argv, None, Some(batch.as_bytes()))
                .await?;
            if !out.ok {
                return Err(unavailable(&format!(
                    "the SFTP upload failed: {}",
                    last_error_line(&out.stderr, "no detail")
                )));
            }
        }
        (
            Transport::Rsync {
                host,
                port,
                user,
                base,
            },
            Some(StoredCredential::Sftp {
                private_key_path, ..
            }),
        ) => {
            let known = known_hosts_path(paths, &target_digest(dest))
                .to_string_lossy()
                .into_owned();
            let sftp = sftp_argv(host, *port, user, private_key_path, &known);
            make_remote_folders(executor, &sftp, base, folder).await?;
            let out = executor
                .run_command(&rsync_argv(
                    *port,
                    private_key_path,
                    &known,
                    &local.to_string_lossy(),
                    &format!("{user}@{host}:{base}/{folder}/{file}"),
                ))
                .await?;
            if !out.ok {
                return Err(unavailable(&format!(
                    "the rsync upload failed: {}",
                    last_error_line(&out.stderr, "no detail")
                )));
            }
        }
        (
            Transport::Ftp {
                implicit_tls,
                host,
                port,
                user,
                base,
            },
            Some(StoredCredential::Password { password, .. }),
        ) => {
            let ftp = Ftp {
                implicit_tls: *implicit_tls,
                host,
                port: *port,
                address: ftp_address(host, *port).await?,
                user,
                password,
            };
            let out = ftp
                .run(
                    executor,
                    &format!("{base}/{folder}/{file}"),
                    FtpAction::Upload(local),
                    TRANSFER_TIMEOUT_SECS,
                )
                .await?;
            if !out.ok {
                return Err(unavailable(&curl_failure(&out)));
            }
        }
        (Transport::Local { directory }, None) => {
            let (directory, root, folder, file, local) = (
                PathBuf::from(directory),
                paths.archive_root.clone(),
                folder.to_owned(),
                file.to_owned(),
                local.to_path_buf(),
            );
            tokio::task::spawn_blocking(move || {
                let dir = open_local_target(&directory, &root, ROOT_UID)?;
                let sub = local_subfolder(&dir, &folder, ROOT_UID)?;
                write_local(&sub, &file, &local).map_err(|e| match e.kind() {
                    std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded => {
                        "the local folder has no space left for the archive"
                    }
                    _ => "the archive could not be written to the local folder",
                })
            })
            .await
            .map_err(|_| unavailable("the local copy stopped unexpectedly"))?
            .map_err(unavailable)?;
        }
        _ => {
            return Err(unavailable(
                "the credential profile does not fit this destination",
            ));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- archives at a destination

/// One archive stored at a destination, `<folder>/<file>` under its base folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteArchive {
    pub folder: String,
    /// Its own name, as the archive has here once it is fetched.
    pub file: String,
    pub bytes: u64,
    pub stored: Stored,
}

/// The form an archive has at the destination.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Stored {
    /// The file itself, as every archive was stored before the server had a recovery key.
    #[default]
    Plain,
    /// The file encrypted with the recovery key, `<file>.age`.
    Encrypted,
    /// A snapshot of the repository, by its id.
    Snapshot(String),
}

impl RemoteArchive {
    /// The name of its file at the destination.
    fn stored_file(&self) -> String {
        match self.stored {
            Stored::Encrypted => format!("{}{SUFFIX}", self.file),
            _ => self.file.clone(),
        }
    }

    /// Whether only a holder of the recovery key can have made what is stored.
    pub(crate) fn is_encrypted(&self) -> bool {
        self.stored != Stored::Plain
    }

    /// The time in its name, which sorts.
    pub(crate) fn stamp(&self) -> &str {
        let prefix = if self.folder == crate::backups::PANEL_BACKUP_SUBDIR {
            "xpanel-control-".len()
        } else {
            "xpanel-backup--".len() + self.folder.len()
        };
        self.file.get(prefix..prefix + 16).unwrap_or_default()
    }
}

/// Free and total bytes where a destination stores archives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageSpace {
    pub free_bytes: u64,
    pub total_bytes: u64,
}

/// Whether a folder name is one archives are sent to: an account username or `_control`.
fn is_archive_folder(name: &str) -> bool {
    name == crate::backups::PANEL_BACKUP_SUBDIR || crate::ports::is_valid_username(name)
}

/// The archive `file` in `folder`, when its name is an archive name of that folder. Any other
/// file is never listed, so retention never touches it.
pub(crate) fn archive_in(folder: &str, file: &str, bytes: u64) -> Option<RemoteArchive> {
    let (file, stored) = match file.strip_suffix(SUFFIX) {
        Some(plain) => (plain, Stored::Encrypted),
        None => (file, Stored::Plain),
    };
    let fits = if folder == crate::backups::PANEL_BACKUP_SUBDIR {
        crate::backups::is_valid_control_snapshot_name(file)
    } else {
        crate::ports::is_valid_username(folder)
            && crate::backups::is_valid_account_backup_name(folder, file)
    };
    fits.then(|| RemoteArchive {
        folder: folder.to_owned(),
        file: file.to_owned(),
        bytes,
        stored,
    })
}

/// The folder an archive name belongs in: its account's username, or `_control`.
fn folder_of(file: &str) -> Option<&str> {
    let file = file.strip_suffix(SUFFIX).unwrap_or(file);
    if crate::backups::is_valid_control_snapshot_name(file) {
        return Some(crate::backups::PANEL_BACKUP_SUBDIR);
    }
    file.strip_prefix("xpanel-backup-")?.split('-').next()
}

/// The (is a directory, size, base name) entries of a Unix long listing, as `ls -ln` in sftp(1)
/// and most FTP servers' LIST print it; other lines (the sftp command echo) are skipped.
fn long_listing(text: &str) -> Vec<(bool, u64, &str)> {
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            let kind = f.first()?.as_bytes();
            if f.len() < 9 || kind.len() != 10 || !matches!(kind[0], b'd' | b'-') {
                return None;
            }
            let name = f[f.len() - 1].rsplit('/').next()?;
            Some((kind[0] == b'd', f[4].parse().ok()?, name))
        })
        .collect()
}

/// A verified destination, opened to list, delete and measure its archives.
pub enum Remote {
    /// A repository, and the archives the same destination received before it had one.
    Repository {
        repository: Repository,
        before: Option<Box<Remote>>,
    },
    S3 {
        authority: String,
        bucket: String,
        region: String,
        prefix: String,
        access: String,
        secret: String,
    },
    /// SFTP; an rsync destination is reached the same way with its key.
    Ssh { argv: Vec<String>, base: String },
    Ftp {
        implicit_tls: bool,
        host: String,
        port: u16,
        address: std::net::IpAddr,
        user: String,
        password: String,
        base: String,
        key: Option<RecoveryKey>,
    },
    Local {
        directory: PathBuf,
        archive_root: PathBuf,
        owner: u32,
    },
}

impl Remote {
    /// Whether the archives stay on this server, where only its administrator writes.
    pub(crate) fn is_local(&self) -> bool {
        matches!(self, Self::Local { .. })
    }

    /// Opens a destination whose last probe still matches its saved settings and key.
    pub async fn open(
        paths: &TransportPaths,
        state_root: &Path,
        dest: &BackupDestination,
    ) -> Result<Self> {
        let access = verified(paths, state_root, dest)?;
        if access.key.is_some() {
            let digest = target_digest(dest);
            let cred = access.cred.as_ref();
            let executor = LinuxHostExecutor::default().for_account_data();
            if let Some(repository) =
                repository(&executor, paths, &digest, &access.target, cred).await?
            {
                let files = Self::files(paths, dest, access).await?;
                return Ok(Self::Repository {
                    repository,
                    before: files.map(Box::new),
                });
            }
        }
        Self::files(paths, dest, access)
            .await?
            .ok_or_else(|| unavailable("the credential profile does not fit this destination"))
    }

    /// The destination as folders of files, or `None` for a kind that only holds a repository.
    async fn files(
        paths: &TransportPaths,
        dest: &BackupDestination,
        access: Access,
    ) -> Result<Option<Self>> {
        let Access { target, cred, key } = access;
        Ok(Some(match (target, cred) {
            (
                Transport::S3 {
                    authority,
                    bucket,
                    region,
                    prefix,
                },
                Some(StoredCredential::S3 {
                    access_key_id,
                    secret_access_key,
                    ..
                }),
            ) => Self::S3 {
                authority,
                bucket,
                region,
                prefix,
                access: access_key_id,
                secret: secret_access_key,
            },
            (
                Transport::Sftp {
                    host,
                    port,
                    user,
                    base,
                }
                | Transport::Rsync {
                    host,
                    port,
                    user,
                    base,
                },
                Some(StoredCredential::Sftp {
                    private_key_path, ..
                }),
            ) => Self::Ssh {
                argv: sftp_argv(
                    &host,
                    port,
                    &user,
                    &private_key_path,
                    &known_hosts_path(paths, &target_digest(dest)).to_string_lossy(),
                ),
                base,
            },
            (
                Transport::Ftp {
                    implicit_tls,
                    host,
                    port,
                    user,
                    base,
                },
                Some(StoredCredential::Password { password, .. }),
            ) => Self::Ftp {
                implicit_tls,
                address: ftp_address(&host, port).await?,
                host,
                port,
                user,
                password,
                base,
                key,
            },
            (Transport::Local { directory }, None) => Self::Local {
                directory: directory.into(),
                archive_root: paths.archive_root.clone(),
                owner: ROOT_UID,
            },
            _ => return Ok(None),
        }))
    }

    /// Every archive stored at the destination.
    pub async fn list(&self, executor: &LinuxHostExecutor) -> Result<Vec<RemoteArchive>> {
        match self {
            Self::Repository { repository, before } => {
                let mut out = repository.list().await?;
                if let Some(before) = before {
                    out.extend(Box::pin(before.list(executor)).await?);
                }
                Ok(out)
            }
            Self::S3 {
                authority,
                bucket,
                region,
                prefix,
                access,
                secret,
            } => {
                S3 {
                    authority,
                    bucket,
                    region,
                    prefix,
                    access,
                    secret,
                }
                .list(executor)
                .await
            }
            Self::Ftp {
                implicit_tls,
                host,
                port,
                address,
                user,
                password,
                base,
                ..
            } => {
                let ftp = Ftp {
                    implicit_tls: *implicit_tls,
                    host,
                    port: *port,
                    address: *address,
                    user,
                    password,
                };
                let listing = |dir: String| {
                    let ftp = &ftp;
                    async move {
                        let out = ftp
                            .run(executor, &dir, FtpAction::List, PROBE_TIMEOUT_SECS)
                            .await?;
                        if !out.ok {
                            return Err(unavailable(&curl_failure(&out)));
                        }
                        Ok(out.stdout)
                    }
                };
                let mut out = Vec::new();
                let top = listing(base.to_owned()).await?;
                for (_, _, folder) in long_listing(&top)
                    .into_iter()
                    .filter(|(dir, _, name)| *dir && is_archive_folder(name))
                {
                    let files = listing(format!("{base}/{folder}")).await?;
                    out.extend(
                        long_listing(&files)
                            .into_iter()
                            .filter(|(dir, _, _)| !dir)
                            .filter_map(|(_, bytes, file)| archive_in(folder, file, bytes)),
                    );
                }
                Ok(out)
            }
            Self::Ssh { argv, base } => {
                let top = run_sftp(executor, argv, &format!("ls -ln \"{base}\"\n")).await?;
                if !top.ok {
                    return Err(unavailable(&last_error_line(
                        &top.stderr,
                        "the remote folder could not be listed",
                    )));
                }
                let batch: String = long_listing(&top.stdout)
                    .into_iter()
                    .filter(|(dir, _, name)| *dir && is_archive_folder(name))
                    .map(|(_, _, folder)| format!("-ls -ln \"{base}/{folder}\"\n"))
                    .collect();
                if batch.is_empty() {
                    return Ok(Vec::new());
                }
                let files = run_sftp(executor, argv, &batch).await?;
                if !files.ok {
                    return Err(unavailable(&last_error_line(
                        &files.stderr,
                        "the remote archive folders could not be listed",
                    )));
                }
                // One batch lists every folder; an archive's name says which folder it is in.
                Ok(long_listing(&files.stdout)
                    .into_iter()
                    .filter(|(dir, _, _)| !dir)
                    .filter_map(|(_, bytes, file)| archive_in(folder_of(file)?, file, bytes))
                    .collect())
            }
            Self::Local {
                directory,
                archive_root,
                owner,
            } => {
                let (directory, root, owner) = (directory.clone(), archive_root.clone(), *owner);
                tokio::task::spawn_blocking(move || list_local(&directory, &root, owner))
                    .await
                    .map_err(|_| unavailable("the local listing stopped unexpectedly"))?
                    .map_err(unavailable)
            }
        }
    }

    /// Deletes every archive named; answers whether each one went. The snapshots go in one step,
    /// since the repository then looks once for what no other archive needs.
    pub async fn delete(&self, executor: &LinuxHostExecutor, archives: &[&RemoteArchive]) -> bool {
        let mut whole = true;
        let (files, repository) = match self {
            Self::Repository { repository, before } => (before.as_deref(), Some(repository)),
            _ => (Some(self), None),
        };
        let mut snapshots = Vec::new();
        for archive in archives {
            match (&archive.stored, files) {
                (Stored::Snapshot(id), _) => snapshots.push(id.as_str()),
                (_, Some(files)) => whole &= files.delete_file(executor, archive).await.is_ok(),
                (_, None) => whole = false,
            }
        }
        if let Some(repository) = repository.filter(|_| !snapshots.is_empty()) {
            whole &= repository.forget(&snapshots).await.is_ok();
        }
        whole
    }

    /// Deletes one file, then the checksum beside it, which an older archive does not have.
    async fn delete_file(
        &self,
        executor: &LinuxHostExecutor,
        archive: &RemoteArchive,
    ) -> Result<()> {
        let (folder, file) = (&archive.folder, archive.stored_file());
        let refused = |why: &str| Err(unavailable(why));
        match self {
            Self::Repository { .. } => refused("an archive of a repository is not a file"),
            Self::S3 {
                authority,
                bucket,
                region,
                prefix,
                access,
                secret,
            } => {
                let s3 = S3 {
                    authority,
                    bucket,
                    region,
                    prefix,
                    access,
                    secret,
                };
                let key = format!("{folder}/{file}");
                let (code, _) = s3
                    .request(executor, "DELETE", &key, Body::None, PROBE_TIMEOUT_SECS)
                    .await?;
                if !(200..300).contains(&code) {
                    return refused(&format!("the storage answered HTTP {code} to the delete"));
                }
                let key = checksum_name(&key);
                let _ = s3
                    .request(executor, "DELETE", &key, Body::None, PROBE_TIMEOUT_SECS)
                    .await;
                Ok(())
            }
            Self::Ftp {
                implicit_tls,
                host,
                port,
                address,
                user,
                password,
                base,
                ..
            } => {
                let ftp = Ftp {
                    implicit_tls: *implicit_tls,
                    host,
                    port: *port,
                    address: *address,
                    user,
                    password,
                };
                let path = format!("{base}/{folder}/{file}");
                let out = ftp
                    .run(executor, &path, FtpAction::Delete, PROBE_TIMEOUT_SECS)
                    .await?;
                if !out.ok {
                    return refused(&curl_failure(&out));
                }
                let path = checksum_name(&path);
                let _ = ftp
                    .run(executor, &path, FtpAction::Delete, PROBE_TIMEOUT_SECS)
                    .await;
                Ok(())
            }
            Self::Ssh { argv, base } => {
                let path = format!("{base}/{folder}/{file}");
                let batch = format!("rm \"{path}\"\n-rm \"{}\"\n", checksum_name(&path));
                let out = run_sftp(executor, argv, &batch).await?;
                if out.ok {
                    Ok(())
                } else {
                    refused(&last_error_line(&out.stderr, "the remote delete failed"))
                }
            }
            Self::Local {
                directory,
                archive_root,
                owner,
            } => {
                let (directory, root, owner) = (directory.clone(), archive_root.clone(), *owner);
                let (folder, file) = (folder.clone(), file.clone());
                tokio::task::spawn_blocking(move || {
                    let dir = open_local_target(&directory, &root, owner)?;
                    let sub = open_owned_dir(&in_dir(&dir, &folder), owner)?;
                    std::fs::remove_file(in_dir(&sub, &file))
                        .map_err(|_| "the archive could not be removed from the local folder")?;
                    let _ = std::fs::remove_file(in_dir(&sub, &checksum_name(&file)));
                    Ok(())
                })
                .await
                .map_err(|_| unavailable("the local delete stopped unexpectedly"))?
                .map_err(unavailable)
            }
        }
    }

    /// Brings an archive, decrypted, over the empty private file `into`. Answers whether the way it
    /// was stored proves that it is whole and the one that was sent.
    pub async fn bring(
        &self,
        executor: &LinuxHostExecutor,
        archive: &RemoteArchive,
        into: &Path,
    ) -> Result<bool> {
        let RemoteArchive { folder, file, .. } = archive;
        match (self, &archive.stored) {
            (Self::Repository { repository, .. }, Stored::Snapshot(id)) => {
                let name = format!("/{folder}/{file}");
                repository.dump(id, &name, into).await?;
                Ok(true)
            }
            (Self::Ftp { key: Some(key), .. }, Stored::Encrypted) => {
                let dir = into.parent().unwrap_or(Path::new("/"));
                let sealed = crate::backups::new_part(dir)?;
                self.fetch(executor, folder, &archive.stored_file(), &sealed.0)
                    .await?;
                let (key, into) = (key.clone(), into.to_path_buf());
                job_progress::blocking(move || key.decrypt(std::fs::File::open(&sealed.0)?, &into))
                    .await
                    .map_err(|_| unavailable("the archive could not be decrypted"))?
                    .map_err(|_| {
                        unavailable(
                            "the archive at the destination is damaged, or it was encrypted with another recovery key",
                        )
                    })?;
                Ok(true)
            }
            (_, Stored::Plain) => {
                self.fetch(executor, folder, file, into).await?;
                Ok(false)
            }
            _ => Err(unavailable(
                "the archive is encrypted; test the destination with the recovery key first",
            )),
        }
    }

    /// Copies the file `folder/file` of the destination over the empty private file `into`.
    pub async fn fetch(
        &self,
        executor: &LinuxHostExecutor,
        folder: &str,
        file: &str,
        into: &Path,
    ) -> Result<()> {
        let executor = &executor.for_account_data();
        match self {
            Self::Repository { before, .. } => match before {
                Some(before) => Box::pin(before.fetch(executor, folder, file, into)).await,
                None => Err(unavailable("the destination holds a repository only")),
            },
            Self::S3 {
                authority,
                bucket,
                region,
                prefix,
                access,
                secret,
            } => {
                let (code, _) = S3 {
                    authority,
                    bucket,
                    region,
                    prefix,
                    access,
                    secret,
                }
                .request(
                    executor,
                    "GET",
                    &format!("{folder}/{file}"),
                    Body::Output(into),
                    TRANSFER_TIMEOUT_SECS,
                )
                .await?;
                if code == 200 {
                    Ok(())
                } else {
                    Err(unavailable(&format!(
                        "the storage answered HTTP {code} to the download"
                    )))
                }
            }
            Self::Ftp {
                implicit_tls,
                host,
                port,
                address,
                user,
                password,
                base,
                ..
            } => {
                let ftp = Ftp {
                    implicit_tls: *implicit_tls,
                    host,
                    port: *port,
                    address: *address,
                    user,
                    password,
                };
                let out = ftp
                    .run(
                        executor,
                        &format!("{base}/{folder}/{file}"),
                        FtpAction::Download(into),
                        TRANSFER_TIMEOUT_SECS,
                    )
                    .await?;
                if out.ok {
                    Ok(())
                } else {
                    Err(unavailable(&curl_failure(&out)))
                }
            }
            Self::Ssh { argv, base } => {
                let batch = format!(
                    "get \"{base}/{folder}/{file}\" \"{}\"\n",
                    into.to_string_lossy()
                );
                let out = run_sftp(executor, argv, &batch).await?;
                if out.ok {
                    Ok(())
                } else {
                    Err(unavailable(&last_error_line(
                        &out.stderr,
                        "the remote file could not be read",
                    )))
                }
            }
            Self::Local {
                directory,
                archive_root,
                owner,
            } => {
                let (directory, root, owner) = (directory.clone(), archive_root.clone(), *owner);
                let (folder, file, into) = (folder.to_owned(), file.to_owned(), into.to_path_buf());
                job_progress::blocking(move || {
                    let dir = open_local_target(&directory, &root, owner)?;
                    let sub = open_owned_dir(&in_dir(&dir, &folder), owner)?;
                    read_local(&sub, &file, &into)
                        .map_err(|_| "the file could not be read from the local folder")
                })
                .await
                .map_err(|_| unavailable("the local copy stopped unexpectedly"))?
                .map_err(unavailable)
            }
        }
    }

    /// Free and total space where the archives are stored, when the transport can tell: a local
    /// disk, or an SFTP/rsync server with the statvfs extension. S3 and FTP have no such read.
    pub async fn space(&self, executor: &LinuxHostExecutor) -> Result<Option<StorageSpace>> {
        match self {
            Self::Repository { before, .. } => match before {
                Some(before) => Box::pin(before.space(executor)).await,
                None => Ok(None),
            },
            Self::Ssh { argv, base } => {
                let out = run_sftp(executor, argv, &format!("df \"{base}\"\n")).await?;
                Ok(out.ok.then(|| sftp_df(&out.stdout)).flatten())
            }
            Self::Local {
                directory,
                archive_root,
                owner,
            } => {
                let (directory, root, owner) = (directory.clone(), archive_root.clone(), *owner);
                tokio::task::spawn_blocking(move || {
                    let dir = open_local_target(&directory, &root, owner)?;
                    // SAFETY: fstatvfs only writes the zeroed struct it is given.
                    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
                    if unsafe { libc::fstatvfs(dir.as_raw_fd(), &mut st) } != 0 {
                        return Err("the local folder's disk cannot be measured");
                    }
                    let unit = st.f_frsize as u64;
                    Ok(Some(StorageSpace {
                        free_bytes: st.f_bavail as u64 * unit,
                        total_bytes: st.f_blocks as u64 * unit,
                    }))
                })
                .await
                .map_err(|_| unavailable("the local measurement stopped unexpectedly"))?
                .map_err(unavailable)
            }
            Self::S3 { .. } | Self::Ftp { .. } => Ok(None),
        }
    }
}

/// One sftp(1) batch on the destination's pinned connection: a listing of every account's folder
/// takes some round trips for each and prints a line a file.
async fn run_sftp(
    executor: &LinuxHostExecutor,
    argv: &[String],
    batch: &str,
) -> Result<CommandResult> {
    executor
        .for_file_listing()
        .run_command_input(argv, None, Some(batch.as_bytes()))
        .await
}

/// The sizes sftp(1) `df` prints in KiB under its `Size Used Avail (root) %Capacity` header.
fn sftp_df(text: &str) -> Option<StorageSpace> {
    let mut lines = text.lines().skip_while(|l| !l.contains("Avail"));
    let f: Vec<u64> = lines
        .nth(1)?
        .split_whitespace()
        .take(3)
        .map(str::parse)
        .collect::<std::result::Result<_, _>>()
        .ok()?;
    let (total, free) = (*f.first()? * 1024, *f.get(2)? * 1024);
    (f.len() == 3 && free <= total).then_some(StorageSpace {
        free_bytes: free,
        total_bytes: total,
    })
}

/// The archives of a local destination: its archive folders, through their descriptors.
fn list_local(
    directory: &Path,
    archive_root: &Path,
    owner: u32,
) -> std::result::Result<Vec<RemoteArchive>, &'static str> {
    let unreadable = |_| "the local folder cannot be read";
    let dir = open_local_target(directory, archive_root, owner)?;
    let mut out = Vec::new();
    for entry in std::fs::read_dir(in_dir(&dir, ".")).map_err(unreadable)? {
        let name = entry.map_err(unreadable)?.file_name();
        let Some(folder) = name.to_str().filter(|n| is_archive_folder(n)) else {
            continue;
        };
        let Ok(sub) = open_owned_dir(&in_dir(&dir, folder), owner) else {
            continue;
        };
        for item in std::fs::read_dir(in_dir(&sub, ".")).map_err(unreadable)? {
            let item = item.map_err(unreadable)?;
            let meta = item.metadata().map_err(unreadable)?;
            if let (true, Some(file)) = (meta.is_file(), item.file_name().to_str()) {
                out.extend(archive_in(folder, file, meta.len()));
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The GET Object example of the AWS SigV4 documentation (header-based auth).
    #[test]
    fn a_failure_is_told_by_its_reason_not_by_the_closed_connection() {
        let timed_out = "ssh: connect to host 192.0.2.9 port 22: Connection timed out";
        for (stderr, told) in [
            (
                format!("{timed_out}\r\nConnection closed.  \r\n"),
                timed_out,
            ),
            (format!("{timed_out}\nConnection closed\n"), timed_out),
            ("Connection closed\n".to_owned(), "Connection closed"),
            ("\n".to_owned(), "no detail"),
        ] {
            assert_eq!(last_error_line(&stderr, "no detail"), told);
        }
    }

    #[test]
    fn signature_matches_the_aws_example() {
        let headers = sign_s3(
            "GET",
            "examplebucket.s3.amazonaws.com",
            "/test.txt",
            "us-east-1",
            "AKIAIOSFODNN7EXAMPLE",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            EMPTY_SHA256,
            "20130524T000000Z",
            &[("Range", "bytes=0-9")],
            "",
        );
        let auth = &headers
            .iter()
            .find(|(k, _)| k == "authorization")
            .unwrap()
            .1;
        assert_eq!(
            auth,
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
        assert!(!headers.iter().any(|(k, _)| k == "host"));
    }

    #[test]
    fn a_probe_survives_the_text_a_command_answers_with() {
        let payload = probe_bytes();
        assert_eq!(payload.len(), PROBE_BYTES);
        assert_eq!(
            String::from_utf8_lossy(&payload).as_bytes(),
            payload.as_slice()
        );
        assert_ne!(payload, probe_bytes());
    }

    /// A transfer curl ends without an answer names the cause, and the reader has it in Arabic.
    #[tokio::test]
    async fn an_s3_request_without_an_answer_says_why() {
        let listen = || std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        // The first takes connections and never answers; the second is gone at once.
        let waiting = listen();
        let closed = listen().local_addr().unwrap();
        for (authority, limit, said) in [
            (closed.to_string(), 20_000, "refused the connection"),
            ("storage.invalid".to_owned(), 20_000, "was not found"),
            (
                waiting.local_addr().unwrap().to_string(),
                700,
                "stopped at its time limit",
            ),
        ] {
            let s3 = S3 {
                authority: &authority,
                bucket: "b",
                region: "r",
                prefix: "p",
                access: "a",
                secret: "s",
            };
            let executor = LinuxHostExecutor::with_limits(limit, 4096);
            let err = s3
                .request(&executor, "GET", "k", Body::None, 15)
                .await
                .unwrap_err();
            assert!(err.message.contains(said), "{}", err.message);
        }
    }

    #[test]
    fn no_secret_or_signature_reaches_argv() {
        let argv = curl_argv(
            "PUT",
            "https://s3.example.test/b/p/alice/a.tar.gz",
            &Body::Part(
                Path::new("/var/lib/xpanel/backups/alice/a.tar.gz"),
                EMPTY_SHA256.to_owned(),
            ),
            60,
        );
        assert!(argv.windows(2).any(|w| w == ["--header", "@-"]));
        // A part's ETag is only in the answer's headers.
        assert!(argv.windows(2).any(|w| w == ["--dump-header", "-"]));
        assert!(argv.windows(2).any(|w| w == ["--proto", "=https"]));
        assert!(
            !argv
                .iter()
                .any(|a| a.contains("AWS4") || a.contains("Signature"))
        );
        assert_eq!(
            argv.last().unwrap(),
            "https://s3.example.test/b/p/alice/a.tar.gz"
        );
    }

    #[test]
    fn sftp_accepts_only_pinned_host_keys() {
        let argv = sftp_argv(
            "backup.example.test",
            2222,
            "bk",
            "/etc/xpanel/backup-keys/k",
            "/var/lib/xpanel/backup-known-hosts/d",
        );
        for o in [
            "StrictHostKeyChecking=yes",
            "UserKnownHostsFile=/var/lib/xpanel/backup-known-hosts/d",
            "IdentityFile=/etc/xpanel/backup-keys/k",
            "BatchMode=yes",
            "GlobalKnownHostsFile=none",
            "ServerAliveInterval=100",
        ] {
            assert!(argv.windows(2).any(|w| w[0] == "-o" && w[1] == o), "{o}");
        }
        assert!(!argv.iter().any(|a| a == "/dev/null"));
        assert_eq!(&argv[argv.len() - 2..], ["--", "bk@backup.example.test"]);
        assert_eq!(
            sftp_upload_batch(
                "/srv/backups",
                "alice",
                "/var/lib/xpanel/backups/alice/a.tar.gz",
                "a.tar.gz"
            ),
            "-mkdir \"/srv\"\n-mkdir \"/srv/backups\"\n-mkdir \"/srv/backups/alice\"\nput \"/var/lib/xpanel/backups/alice/a.tar.gz\" \"/srv/backups/alice/.xpanel-part\"\n\
             -rm \"/srv/backups/alice/a.tar.gz\"\nrename \"/srv/backups/alice/.xpanel-part\" \"/srv/backups/alice/a.tar.gz\"\n"
        );
        // The probe goes to the folder of the destination itself, and makes it.
        let probe = sftp_upload_batch("backups", "", "/p", "x");
        assert!(probe.starts_with("-mkdir \"backups\"\nput \"/p\" \"backups/.xpanel-part\"\n"));
    }

    #[test]
    fn credential_file_is_root_only_and_never_shows_secrets() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::test_dir::TestDir::new("xpanel-cred");
        let paths = TransportPaths {
            credentials: dir.join("backup-credentials.json"),
            key_dir: dir.join("keys"),
            known_hosts_dir: dir.join("known"),
            work_dir: dir.join("work"),
            archive_root: dir.join("archives"),
            keys: KeyStore::at(&dir.join("etc")),
            tool_dir: restic::tests::test_tools(),
            cache_dir: dir.join("cache"),
        };
        let file = CredentialFile {
            version: 1,
            profiles: vec![StoredCredential::S3 {
                r#ref: "offsite".into(),
                label: "Offsite".into(),
                kinds: vec!["s3".into()],
                access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
                secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
            }],
        };
        atomic_write_json(&paths.credentials, &file, 0o600).unwrap();
        let view = profiles_view(&paths).unwrap().to_string();
        assert!(view.contains("\"secretSet\":true"));
        assert!(!view.contains("EXAMPLEKEY") && !view.contains("AKIA"));
        std::fs::set_permissions(&paths.credentials, std::fs::Permissions::from_mode(0o644))
            .unwrap();
        assert!(profiles_view(&paths).is_err(), "a readable file is refused");
    }

    #[test]
    fn the_credentials_of_a_lost_server_come_beside_those_that_are_here() {
        let dir = crate::test_dir::TestDir::new("xpanel-cred");
        let paths = TransportPaths {
            credentials: dir.join("backup-credentials.json"),
            key_dir: dir.join("keys"),
            known_hosts_dir: dir.join("known"),
            work_dir: dir.join("work"),
            archive_root: dir.join("archives"),
            keys: KeyStore::at(&dir.join("etc")),
            tool_dir: restic::tests::test_tools(),
            cache_dir: dir.join("cache"),
        };
        let password = |name: &str, password: &str| StoredCredential::Password {
            r#ref: name.into(),
            label: name.into(),
            kinds: vec!["ftp".into()],
            password: password.into(),
        };
        let ssh = StoredCredential::Sftp {
            r#ref: "ssh".into(),
            label: "Ssh".into(),
            kinds: vec!["sftp".into()],
            private_key_path: paths.key_dir.join("ssh").to_string_lossy().into(),
        };
        let of = |profiles| CredentialFile {
            version: 1,
            profiles,
        };
        let here = of(vec![password("same", "of this server")]);
        atomic_write_json(&paths.credentials, &here, 0o600).unwrap();
        let lost = dir.join("lost");
        let there = |path: &Path| lost.join(path.strip_prefix("/").unwrap());
        for folder in [&paths.key_dir, &paths.known_hosts_dir] {
            std::fs::create_dir_all(there(folder)).unwrap();
        }
        std::fs::write(there(&paths.key_dir.join("ssh")), "a key").unwrap();
        std::fs::write(there(&paths.known_hosts_dir.join("pin")), "a host").unwrap();
        let theirs = of(vec![password("same", "of the lost one"), ssh]);
        atomic_write_json(&there(&paths.credentials), &theirs, 0o600).unwrap();

        for _ in 0..2 {
            take_credentials(&paths, &lost).unwrap();
            let file = read_file(&paths).unwrap();
            let refs: Vec<&str> = file.profiles.iter().map(StoredCredential::r#ref).collect();
            assert_eq!(refs, ["same", "ssh"]);
            assert_eq!(revision(&file.profiles[0]), revision(&here.profiles[0]));
        }
        let read = |path: PathBuf| std::fs::read_to_string(path).unwrap();
        assert_eq!(read(paths.key_dir.join("ssh")), "a key");
        assert_eq!(read(paths.known_hosts_dir.join("pin")), "a host");
    }

    #[test]
    fn rsync_runs_with_the_pinned_key_and_never_deletes() {
        let argv = rsync_argv(
            2200,
            "/etc/xpanel/backup-keys/k",
            "/var/lib/xpanel/backup-known-hosts/d",
            "/var/lib/xpanel/backups/alice/a.tar.gz",
            "bk@backup.example.test:/srv/backups/alice/a.tar.gz",
        );
        assert_eq!(
            argv,
            [
                "/usr/bin/rsync",
                "--protect-args",
                "--timeout=300",
                "-e",
                "/usr/bin/ssh -F none -i /etc/xpanel/backup-keys/k -o IdentitiesOnly=yes \
                 -o BatchMode=yes -o StrictHostKeyChecking=yes \
                 -o UserKnownHostsFile=/var/lib/xpanel/backup-known-hosts/d \
                 -o GlobalKnownHostsFile=none -o ConnectTimeout=15 \
                 -o ServerAliveInterval=100 -p 2200",
                "--",
                "/var/lib/xpanel/backups/alice/a.tar.gz",
                "bk@backup.example.test:/srv/backups/alice/a.tar.gz",
            ]
        );
        assert!(
            !argv
                .iter()
                .any(|a| a.contains("delete") || a == "/dev/null")
        );
    }

    #[test]
    fn the_ftp_login_goes_to_curl_on_stdin_only_and_over_tls() {
        assert_eq!(ftp_argv(), ["/usr/bin/curl", "-q", "--config", "-"]);
        let ftp = Ftp {
            implicit_tls: false,
            host: "ftp.example.test",
            port: 21,
            address: "203.0.113.7".parse().unwrap(),
            user: "backup",
            password: "p\"w\\x:y",
        };
        let up = ftp.config(
            "/srv/backups/alice/a.tar.gz",
            &FtpAction::Upload(Path::new("/var/lib/xpanel/backups/alice/a.tar.gz")),
            60,
        );
        assert_eq!(
            up,
            "url = \"ftp://ftp.example.test:21/%2Fsrv/backups/alice/.xpanel-part\"\n\
             resolve = \"ftp.example.test:21:203.0.113.7\"\n\
             proto = \"=ftp\"\n\
             ssl-reqd\n\
             tls-max = 1.2\n\
             ftp-skip-pasv-ip\n\
             user = \"backup:p\\\"w\\\\x:y\"\n\
             max-time = 60\n\
             connect-timeout = 15\n\
             speed-limit = 1\n\
             speed-time = 300\n\
             silent\n\
             show-error\n\
             ftp-create-dirs\n\
             upload-file = \"/var/lib/xpanel/backups/alice/a.tar.gz\"\n\
             quote = \"-*DELE a.tar.gz\"\n\
             quote = \"-RNFR .xpanel-part\"\n\
             quote = \"-RNTO a.tar.gz\"\n"
        );
        let implicit = Ftp {
            implicit_tls: true,
            port: 990,
            address: "2001:db8::7".parse().unwrap(),
            ..ftp
        };
        let del = implicit.config("backups/.xpanel-probe-1", &FtpAction::Delete, 30);
        assert!(del.starts_with(
            "url = \"ftps://ftp.example.test:990/backups/\"\n\
             resolve = \"ftp.example.test:990:[2001:db8::7]\"\n\
             proto = \"=ftps\"\nssl-reqd\n"
        ));
        assert!(del.ends_with("list-only\nquote = \"DELE backups/.xpanel-probe-1\"\n"));
        let get = implicit.config(
            "backups/x",
            &FtpAction::Download(Path::new("/var/lib/xpanel/backup-transfer/x.back")),
            30,
        );
        assert!(get.contains("url = \"ftps://ftp.example.test:990/backups/x\"\n"));
        assert!(get.ends_with("output = \"/var/lib/xpanel/backup-transfer/x.back\"\n"));
        let arabic = xpanel_core::i18n::translator(xpanel_core::i18n::Locale::Ar);
        for code in [-1, 6, 7, 9, 18, 21, 23, 25, 26, 28, 35, 67, 99] {
            for stderr in ["", TIMED_OUT] {
                let why = curl_failure(&CommandResult {
                    ok: false,
                    code,
                    stdout: String::new(),
                    stderr: stderr.to_owned(),
                });
                assert!(arabic.translation(&why).is_some(), "{why}");
            }
        }
    }

    fn temp_paths() -> (crate::test_dir::TestDir, TransportPaths) {
        let dir = crate::test_dir::TestDir::new("xpanel-cred");
        let paths = TransportPaths {
            credentials: dir.join("backup-credentials.json"),
            key_dir: dir.join("keys"),
            known_hosts_dir: dir.join("known"),
            work_dir: dir.join("work"),
            archive_root: dir.join("archives"),
            keys: KeyStore::at(&dir.join("etc")),
            tool_dir: restic::tests::test_tools(),
            cache_dir: dir.join("cache"),
        };
        (dir, paths)
    }

    #[test]
    fn a_profile_no_destination_uses_is_removed_with_its_key_pair() {
        let (dir, paths) = temp_paths();
        std::fs::create_dir_all(&paths.key_dir).unwrap();
        let key = paths.key_dir.join("ssh-offsite");
        std::fs::write(&key, "private").unwrap();
        std::fs::write(paths.key_dir.join("ssh-offsite.pub"), "ssh-ed25519 AAAA x").unwrap();
        let file = CredentialFile {
            version: 1,
            profiles: vec![StoredCredential::Sftp {
                r#ref: "ssh-offsite".into(),
                label: "SSH offsite".into(),
                kinds: vec!["sftp".into()],
                private_key_path: key.to_string_lossy().into(),
            }],
        };
        atomic_write_json(&paths.credentials, &file, 0o600).unwrap();

        let used = delete_profile(&paths, "ssh-offsite", &["d1".into()]).unwrap_err();
        assert_eq!(used.code, ErrorCode::Conflict);
        assert!(key.exists(), "a profile in use stays with its key");
        assert_eq!(
            delete_profile(&paths, LOCAL_DISK_REF, &[])
                .unwrap_err()
                .code,
            ErrorCode::Validation
        );
        assert_eq!(
            delete_profile(&paths, "missing", &[]).unwrap_err().code,
            ErrorCode::NotFound
        );

        delete_profile(&paths, "ssh-offsite", &[]).unwrap();
        assert!(!key.exists() && !paths.key_dir.join("ssh-offsite.pub").exists());
        let rows = profiles_view(&paths).unwrap()["profiles"]
            .as_array()
            .unwrap()
            .len();
        assert_eq!(rows, 1, "only the built-in local-disk profile is left");

        // A destination file nobody can read keeps every profile in use.
        assert!(destinations_using(&dir, "ssh-offsite").unwrap().is_empty());
        let dests = dir.join("server/backups/destinations");
        std::fs::create_dir_all(&dests).unwrap();
        std::fs::write(dests.join("broken.json"), "{}").unwrap();
        assert_eq!(destinations_using(&dir, "ssh-offsite").unwrap(), ["broken"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn password_and_ssh_profiles_are_checked_and_local_disk_is_built_in() {
        let (_dir, paths) = temp_paths();
        let ftp = StoredCredential::Password {
            r#ref: "ftp-offsite".into(),
            label: "FTP offsite".into(),
            kinds: vec!["ftp".into()],
            password: "s3cret-Password!".into(),
        };
        let ssh = StoredCredential::Sftp {
            r#ref: "ssh-offsite".into(),
            label: "SSH offsite".into(),
            kinds: vec!["sftp".into(), "rsync".into()],
            private_key_path: paths.key_dir.join("ssh-offsite").to_string_lossy().into(),
        };
        let file = CredentialFile {
            version: 1,
            profiles: vec![ftp.clone(), ssh.clone()],
        };
        atomic_write_json(&paths.credentials, &file, 0o600).unwrap();
        let view = profiles_view(&paths).unwrap();
        let text = view.to_string();
        assert!(
            !text.contains("s3cret"),
            "a password never leaves the agent"
        );
        let rows = view["profiles"].as_array().unwrap();
        assert_eq!(rows[0]["ref"], LOCAL_DISK_REF);
        assert_eq!(rows[0]["kinds"], json!(["local"]));
        assert_eq!(rows[0]["revision"], json!(local_disk_revision()));
        assert_eq!(rows[1]["secretSet"], json!(true));
        assert_eq!(rows[2]["kinds"], json!(["sftp", "rsync"]));

        // A local destination needs no credential file; an FTP one gets its password profile.
        let mut dest = BackupDestination {
            id: "d1".into(),
            name: "Disk".into(),
            protocol: "local".into(),
            host: String::new(),
            bucket_or_path: String::new(),
            enabled: false,
            retention_days: 30,
            updated_at: String::new(),
            region: None,
            path_prefix: "/mnt/backup".into(),
            username: None,
            credential_ref: Some(LOCAL_DISK_REF.into()),
            created_at: String::new(),
        };
        assert_eq!(
            credential_for(&paths, &dest).unwrap(),
            (None, local_disk_revision())
        );
        dest.protocol = "ftp".into();
        dest.credential_ref = Some("ftp-offsite".into());
        assert_eq!(credential_for(&paths, &dest).unwrap().0, Some(ftp.clone()));
        dest.protocol = "rsync".into();
        assert!(
            credential_for(&paths, &dest).is_err(),
            "a password is not an SSH key"
        );
        dest.credential_ref = Some("ssh-offsite".into());
        assert_eq!(credential_for(&paths, &dest).unwrap().0, Some(ssh));

        for bad in [
            StoredCredential::Password {
                r#ref: "f".into(),
                label: "F".into(),
                kinds: vec!["sftp".into()],
                password: "pw".into(),
            },
            StoredCredential::Password {
                r#ref: "f".into(),
                label: "F".into(),
                kinds: vec!["ftp".into()],
                password: "line\nbreak".into(),
            },
            StoredCredential::Password {
                r#ref: "f".into(),
                label: "F".into(),
                kinds: vec!["ftp".into()],
                password: "x".repeat(257),
            },
            StoredCredential::Password {
                r#ref: LOCAL_DISK_REF.into(),
                label: "F".into(),
                kinds: vec!["ftp".into()],
                password: "pw".into(),
            },
            StoredCredential::Sftp {
                r#ref: "k".into(),
                label: "K".into(),
                kinds: vec!["rsync".into(), "rsync".into()],
                private_key_path: paths.key_dir.join("k").to_string_lossy().into(),
            },
            StoredCredential::Sftp {
                r#ref: "k".into(),
                label: "K".into(),
                kinds: vec!["ftp".into()],
                private_key_path: paths.key_dir.join("k").to_string_lossy().into(),
            },
        ] {
            assert!(!valid(&bad, &paths.key_dir), "{bad:?}");
        }
    }

    #[test]
    fn a_local_folder_must_be_a_private_real_directory_on_another_disk() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let (dir, paths) = temp_paths();
        let target = dir.join("target");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::create_dir_all(&paths.archive_root).unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700)).unwrap();
        let me = std::fs::metadata(&target).unwrap().uid();

        // Same filesystem as the archive store.
        let err = open_local_target(&target, &paths.archive_root, me).unwrap_err();
        assert!(err.contains("same disk"), "{err}");
        let src = dir.join("probe");
        std::fs::write(&src, b"probe").unwrap();
        let refused = local_refusal(&target.to_string_lossy(), &paths.archive_root, true, me);
        assert!(refused.unwrap().contains("same disk"));
        // Another owner (root, for the agent), a link, a missing folder, a shared folder.
        assert!(open_owned_dir(&target, me.wrapping_add(1)).is_err());
        let link = dir.join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(open_owned_dir(&link, me).is_err());
        assert!(open_owned_dir(&dir.join("missing"), me).is_err());
        let shared = dir.join("shared");
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(open_owned_dir(&shared, me).is_err());

        // Writes: a private subfolder, a 0600 file renamed into place, links never followed.
        let opened = open_owned_dir(&target, me).unwrap();
        let sub = local_subfolder(&opened, "alice", me).unwrap();
        assert_eq!(
            std::fs::metadata(target.join("alice")).unwrap().mode() & 0o777,
            0o700
        );
        let outside = dir.join("outside");
        std::fs::write(&outside, b"keep").unwrap();
        std::os::unix::fs::symlink(&outside, target.join("alice/a.tar.gz")).unwrap();
        write_local(&sub, "a.tar.gz", &src).unwrap();
        let written = target.join("alice/a.tar.gz");
        let meta = std::fs::symlink_metadata(&written).unwrap();
        assert!(meta.is_file() && meta.mode() & 0o777 == 0o600);
        assert_eq!(std::fs::read(&written).unwrap(), b"probe");
        assert_eq!(std::fs::read(&outside).unwrap(), b"keep");
        let names: Vec<String> = std::fs::read_dir(target.join("alice"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["a.tar.gz"], "no part file is left");
        std::os::unix::fs::symlink(&dir, target.join("bob")).unwrap();
        assert!(local_subfolder(&opened, "bob", me).is_err());
    }

    #[test]
    fn a_local_test_before_the_first_backup_waits_and_does_not_fail() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let (dir, paths) = temp_paths();
        let target = dir.join("target");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o700)).unwrap();
        let me = std::fs::metadata(&target).unwrap().uid();
        let probe = |target: &Path, backed_up| {
            let (target, store) = (target.to_string_lossy(), &paths.archive_root);
            let error = local_refusal(&target, store, backed_up, me).unwrap();
            (probe_outcome(true, Some(error)), error.to_owned())
        };
        let unreadable = ("failed", STORE_UNREADABLE.to_owned());
        assert_eq!(
            probe(&target, false),
            ("no-backup-yet", STORE_NOT_MADE.to_owned())
        );
        // Gone after a backup made it, or there and not readable: a failure.
        assert_eq!(probe(&target, true), unreadable);
        std::os::unix::fs::symlink(dir.join("nowhere"), &paths.archive_root).unwrap();
        assert_eq!(probe(&target, false), unreadable);
        // A fault of the destination's own folder is told first.
        assert_eq!(probe(&dir.join("missing"), false).0, "failed");
    }

    /// The GET Bucket (List Objects) example of the AWS SigV4 documentation: a signed query.
    #[test]
    fn a_listing_signs_its_canonical_query() {
        let headers = sign_s3(
            "GET",
            "examplebucket.s3.amazonaws.com",
            "/",
            "us-east-1",
            "AKIAIOSFODNN7EXAMPLE",
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            EMPTY_SHA256,
            "20130524T000000Z",
            &[],
            "max-keys=2&prefix=J",
        );
        let auth = &headers
            .iter()
            .find(|(k, _)| k == "authorization")
            .unwrap()
            .1;
        assert!(
            auth.ends_with(
                "Signature=34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7"
            ),
            "{auth}"
        );
        assert_eq!(uri_encode("backups/x+y="), "backups%2Fx%2By%3D");
        let xml = "<ListBucketResult><IsTruncated>true</IsTruncated><Contents><Key>p/alice/xpanel-backup-alice-20261216T020000Z.tar.gz</Key><Size>42</Size></Contents><NextContinuationToken>t/1</NextContinuationToken></ListBucketResult>";
        assert_eq!(xml_text(xml, "IsTruncated"), Some("true"));
        assert_eq!(xml_text(xml, "NextContinuationToken"), Some("t/1"));
        assert_eq!(xml_text(xml, "Size"), Some("42"));
    }

    #[test]
    fn listings_keep_only_archive_names_of_their_folder() {
        let text = "sftp> ls -ln \"/srv/b\"\n\
            drwx------    2 1000     1000         4096 Dec 16 02:00 /srv/b/alice\n\
            drwx------    2 1000     1000         4096 Dec 16 02:00 /srv/b/_control\n\
            drwx------    2 1000     1000         4096 Dec 16 02:00 /srv/b/.hidden\n\
            -rw-------    1 1000     1000          256 Dec 16 02:00 /srv/b/notes.txt\n";
        let rows = long_listing(text);
        let folders: Vec<&str> = rows
            .iter()
            .filter(|(dir, _, name)| *dir && is_archive_folder(name))
            .map(|(_, _, name)| *name)
            .collect();
        assert_eq!(folders, ["alice", "_control"]);
        assert_eq!(rows[3], (false, 256, "notes.txt"));
        let a = "xpanel-backup-alice-20261216T020000Z.tar.gz";
        assert_eq!(folder_of(a), Some("alice"));
        assert!(archive_in("alice", a, 1).is_some());
        assert!(archive_in("bob", a, 1).is_none());
        assert!(archive_in("_control", "xpanel-control-20261216T020000Z.tar.zst", 1).is_some());
        assert!(archive_in("alice", "../x", 1).is_none());
        let df = "sftp> df \"/srv/b\"\n        Size         Used        Avail       (root)    %Capacity\n    10485760      2097152      8388608      8388608          20%\n";
        assert_eq!(
            sftp_df(df),
            Some(StorageSpace {
                free_bytes: 8_388_608 * 1024,
                total_bytes: 10_485_760 * 1024
            })
        );
        assert_eq!(sftp_df("Couldn't statvfs: Operation unsupported"), None);
        let ftp = Ftp {
            implicit_tls: true,
            host: "ftp.example.test",
            port: 990,
            address: "192.0.2.7".parse().unwrap(),
            user: "bk",
            password: "pw",
        };
        let config = ftp.config("backups/alice", &FtpAction::List, 30);
        assert!(config.contains("url = \"ftps://ftp.example.test:990/backups/alice/\""));
        assert!(!config.contains("list-only") && !config.contains("quote"));
    }

    #[tokio::test]
    async fn a_saved_access_key_serves_s3_and_backblaze_and_shows_no_secret() {
        let (_dir, paths) = temp_paths();
        let body = json!({ "ref": "offsite", "label": "Offsite", "kind": "s3",
            "accessKeyId": "AKIAIOSFODNN7EXAMPLE",
            "secretAccessKey": "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY" });
        let made = create_profile(&LinuxHostExecutor::default(), &paths, &body)
            .await
            .unwrap();
        assert_eq!(made["profile"]["kinds"], json!(["s3", "backblaze"]));
        assert!(!made.to_string().contains("wJalrXUtnFEMI"));
        for (at, (id, secret, taken)) in [
            ("minio-admin", "minio-secret_1", true),
            ("ab", "minio-secret_1", false),
            ("admin", "with \"quote", false),
        ]
        .into_iter()
        .enumerate()
        {
            let own = json!({ "ref": format!("own{at}"), "label": "Own", "kind": "s3",
                "accessKeyId": id, "secretAccessKey": secret });
            let made = create_profile(&LinuxHostExecutor::default(), &paths, &own).await;
            assert_eq!(made.is_ok(), taken, "{id}");
        }
    }

    /// A server slower than the limit of an ordinary command must not cut a transfer: an archive
    /// takes as long as the link needs.
    #[tokio::test]
    async fn a_transfer_outlives_the_limit_of_an_ordinary_command() {
        let hold = std::time::Duration::from_millis(600);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for peer in listener.incoming() {
                std::thread::sleep(hold);
                drop(peer);
            }
        });
        let (dir, paths) = temp_paths();
        let credential = StoredCredential::S3 {
            r#ref: "offsite".into(),
            label: "Offsite".into(),
            kinds: vec!["s3".into()],
            access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
        };
        let file = CredentialFile {
            version: 1,
            profiles: vec![credential.clone()],
        };
        atomic_write_json(&paths.credentials, &file, 0o600).unwrap();
        let dest = BackupDestination {
            id: "00000000-0000-4000-8000-000000000001".into(),
            name: "Offsite".into(),
            protocol: "s3".into(),
            host: format!("https://127.0.0.1:{port}"),
            bucket_or_path: "my-bucket".into(),
            enabled: true,
            retention_days: 30,
            updated_at: String::new(),
            region: Some("us-east-1".into()),
            path_prefix: "backups".into(),
            username: None,
            credential_ref: Some("offsite".into()),
            created_at: String::new(),
        };
        let proof = DestinationProof {
            target_digest: target_digest(&dest),
            credential_ref: "offsite".into(),
            credential_revision: revision(&credential),
            verified_at: now_iso_utc(),
            host_keys: Vec::new(),
            recovery_key: None,
        };
        let proof_file = proof_path(&dir, &dest.id);
        std::fs::create_dir_all(proof_file.parent().unwrap()).unwrap();
        atomic_write_json(&proof_file, &proof, 0o600).unwrap();
        let archive = dir.join("a.tar.gz");
        std::fs::write(&archive, b"archive").unwrap();

        let executor = LinuxHostExecutor::with_limits(100, 65_536);
        let started = std::time::Instant::now();
        let err = upload(&executor, &paths, &dir, &dest, "alice", &archive)
            .await
            .unwrap_err();
        assert!(err.message.contains("TLS session"), "{}", err.message);
        assert!(started.elapsed() >= hold, "{:?}", started.elapsed());

        let known = dir.join("known").to_string_lossy().into_owned();
        let remote = Remote::Ssh {
            argv: sftp_argv("127.0.0.1", port, "bk", "/nonexistent", &known),
            base: "/srv/backups".into(),
        };
        let started = std::time::Instant::now();
        remote.list(&executor).await.unwrap_err();
        assert!(started.elapsed() >= hold, "{:?}", started.elapsed());
    }

    /// A storage that takes no `PUT` over 1000 bytes and answers 503 to the first try of part 2.
    #[derive(Default)]
    struct SmallPuts {
        parts: std::collections::BTreeMap<u32, Vec<u8>>,
        open: bool,
        whole: Option<Vec<u8>>,
        puts: u32,
        broken: bool,
    }

    impl SmallPuts {
        fn answer(&mut self, method: &str, query: &str, body: &Body<'_>) -> (u16, Vec<u8>) {
            let carried = match body {
                Body::Upload(p, sha) | Body::Part(p, sha) => {
                    let bytes = std::fs::read(p).unwrap();
                    assert_eq!(*sha, hex(&Sha256::digest(&bytes)));
                    bytes
                }
                Body::None | Body::Output(_) => Vec::new(),
            };
            match (method, query) {
                ("POST", "uploads=") => {
                    self.open = true;
                    (200, b"<R><UploadId>a/b+c</UploadId></R>".to_vec())
                }
                ("PUT", query) => {
                    self.puts += 1;
                    let number = query
                        .strip_prefix("partNumber=")
                        .and_then(|q| q.strip_suffix("&uploadId=a%2Fb%2Bc"))
                        .unwrap();
                    if carried.len() > 1000 {
                        return (400, Vec::new());
                    }
                    if self.broken || self.puts == 2 {
                        return (503, Vec::new());
                    }
                    self.parts.insert(number.parse().unwrap(), carried);
                    let headers = format!(
                        "HTTP/1.1 100 Continue\r\n\r\nHTTP/2 200\r\nETag: \"t{number}\"\r\n\r\n"
                    );
                    (200, headers.into_bytes())
                }
                ("POST", "uploadId=a%2Fb%2Bc") => {
                    let list: String = self
                        .parts
                        .keys()
                        .map(|n| {
                            format!(
                                "<Part><PartNumber>{n}</PartNumber><ETag>\"t{n}\"</ETag></Part>"
                            )
                        })
                        .collect();
                    assert_eq!(
                        String::from_utf8(carried).unwrap(),
                        format!("<CompleteMultipartUpload>{list}</CompleteMultipartUpload>")
                    );
                    self.open = false;
                    self.whole = Some(self.parts.values().flatten().copied().collect());
                    (200, b"<CompleteMultipartUploadResult/>".to_vec())
                }
                ("DELETE", "uploadId=a%2Fb%2Bc") => {
                    self.open = false;
                    (204, Vec::new())
                }
                other => panic!("{other:?}"),
            }
        }
    }

    impl S3Object for std::sync::Mutex<SmallPuts> {
        async fn send(&self, method: &str, query: &str, body: Body<'_>) -> Result<(u16, Vec<u8>)> {
            Ok(self.lock().unwrap().answer(method, query, &body))
        }
    }

    #[tokio::test]
    async fn a_large_archive_reaches_s3_in_parts_or_leaves_nothing_there() {
        let (dir, _) = temp_paths();
        let archive = dir.join("a.tar.gz");
        let work = dir.join("work");
        std::fs::create_dir(&work).unwrap();
        // The second length ends on a part's edge: no empty part follows.
        for (length, puts) in [(2500_usize, 4), (3000, 4)] {
            let whole: Vec<u8> = (0..length).map(|i| (i % 251) as u8).collect();
            std::fs::write(&archive, &whole).unwrap();
            let storage = std::sync::Mutex::new(SmallPuts::default());
            send_in_parts(&storage, &archive, &work, 1000)
                .await
                .unwrap();
            let storage = storage.into_inner().unwrap();
            assert_eq!(storage.whole, Some(whole));
            assert_eq!((storage.puts, storage.open), (puts, false));
        }
        let storage = std::sync::Mutex::new(SmallPuts {
            broken: true,
            ..SmallPuts::default()
        });
        let err = send_in_parts(&storage, &archive, &work, 1000)
            .await
            .unwrap_err();
        assert!(err.message.contains("HTTP 503"), "{}", err.message);
        let storage = storage.into_inner().unwrap();
        assert_eq!((storage.puts, storage.open), (S3_PART_TRIES, false));
        assert!(storage.whole.is_none());
        assert_eq!(
            std::fs::read_dir(&work).unwrap().count(),
            0,
            "no part stays here"
        );
        // The largest archive the panel makes fits in the 10,000 parts an upload may have.
        const { assert!(S3_PART_BYTES * 10_000 > crate::backups::MAX_BACKUP_BYTES) };
    }

    /// Retention at a local destination deletes only that destination's expired archives.
    #[tokio::test]
    async fn retention_deletes_only_the_expired_archives_of_its_destination() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let (dir, _) = temp_paths();
        let private = |p: &Path| {
            std::fs::create_dir_all(p).unwrap();
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700)).unwrap();
        };
        let (a, b) = (dir.join("dest-a"), dir.join("dest-b"));
        let me = {
            private(&a);
            std::fs::metadata(&a).unwrap().uid()
        };
        let days = ["20261001", "20261201", "20261215", "20261216"];
        for root in [&a, &b] {
            private(&root.join("alice"));
            private(&root.join("_control"));
            for d in days {
                std::fs::write(
                    root.join(format!("alice/xpanel-backup-alice-{d}T020000Z.tar.gz")),
                    b"x",
                )
                .unwrap();
            }
            std::fs::write(root.join("alice/notes.txt"), b"keep").unwrap();
            std::fs::write(
                root.join("_control/xpanel-control-20261001T020000Z.tar.gz"),
                b"x",
            )
            .unwrap();
        }
        // /proc is another filesystem than the temporary folder, as a separate disk would be.
        let remote = Remote::Local {
            directory: a.clone(),
            archive_root: PathBuf::from("/proc"),
            owner: me,
        };
        let executor = LinuxHostExecutor::default();
        let mut listed = remote.list(&executor).await.unwrap();
        listed.sort_by(|x, y| (&x.folder, &x.file).cmp(&(&y.folder, &y.file)));
        assert_eq!(listed.len(), 5, "{listed:?}");
        let now = time::OffsetDateTime::parse(
            "2026-12-16T03:00:00Z",
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap();
        let keep = crate::backups::Retention {
            daily: 1,
            weekly: 0,
            monthly: 0,
        };
        let (rows, _) = crate::backups::plan_retention(
            &listed,
            30,
            keep,
            &Default::default(),
            &Default::default(),
            now,
        );
        for archive in listed.iter().filter(|x| {
            rows.iter()
                .any(|r| r.action == "delete" && r.name == format!("{}/{}", x.folder, x.file))
        }) {
            assert!(remote.delete(&executor, &[archive]).await);
        }
        let names = |root: &Path, folder: &str| {
            let mut n: Vec<String> = std::fs::read_dir(root.join(folder))
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            n.sort();
            n
        };
        assert_eq!(
            names(&a, "alice"),
            [
                "notes.txt",
                "xpanel-backup-alice-20261201T020000Z.tar.gz",
                "xpanel-backup-alice-20261215T020000Z.tar.gz",
                "xpanel-backup-alice-20261216T020000Z.tar.gz",
            ]
        );
        // The only control snapshot is its folder's newest, so it stays.
        assert_eq!(names(&a, "_control").len(), 1);
        assert_eq!(
            names(&b, "alice").len(),
            5,
            "the other destination is untouched"
        );
        let space = remote.space(&executor).await.unwrap().unwrap();
        assert!(space.total_bytes > 0 && space.free_bytes <= space.total_bytes);
    }
}
