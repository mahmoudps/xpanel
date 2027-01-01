//! The server's recovery key: one age identity that opens the encrypted archives and, as their
//! password, the backup repositories. Whoever loses it loses every encrypted backup, so nothing is
//! encrypted before the administrator proved that the recovery sheet is saved elsewhere.
//!
//! The key file holds the identity alone, on one line: the stock `age -d -i` and
//! `restic --password-file` read the same file, so a backup opens without the panel.

use std::fs::File;
use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use age::secrecy::ExposeSecret;
use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};

use crate::crypto_util::sha256_hex;
use crate::error::xpanel_err_detail;
use crate::host_call::{self as call, HostCall};
use crate::ports::now_iso_utc;
use crate::routes::AgentAppState;
use crate::state_store::{atomic_write_json, atomic_write_root_only, read_json_if_exists};

pub(crate) fn routes() -> Router<Arc<AgentAppState>> {
    Router::new()
        .route(
            "/host/backup-recovery",
            call::get(|_: HostCall| async { KeyStore::host().view() }),
        )
        .route(
            "/host/backup-recovery/sheet",
            call::post(|_: HostCall| async { KeyStore::host().sheet() }),
        )
        .route(
            "/host/backup-recovery/confirm",
            call::post(|op: HostCall| async move {
                KeyStore::host().confirm(op.body["checkCode"].as_str().unwrap_or_default())
            }),
        )
        .route(
            "/host/backup-recovery/import",
            call::post(|op: HostCall| async move {
                KeyStore::host().import(op.body["recoveryKey"].as_str().unwrap_or_default())
            }),
        )
}

/// The name an encrypted file has: the name of the plain one and this.
pub const SUFFIX: &str = ".age";

fn refused(code: ErrorCode, reason: &str, message: &str) -> xpanel_core::XpanelError {
    xpanel_err_detail(
        code,
        message,
        &[("reason", json!(reason)), ("stateChanged", json!(false))],
    )
}

/// What the panel remembers of the key: nothing that opens a backup.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Record {
    fingerprint: String,
    created_at: String,
    /// When the administrator proved that the sheet is saved.
    saved_at: Option<String>,
}

/// Where the key is kept; `file` is what restic reads as its password.
#[derive(Debug, Clone)]
pub struct KeyStore {
    pub file: PathBuf,
    record: PathBuf,
}

/// The key, read for one piece of work. Its `Debug` names the fingerprint only.
#[derive(Clone)]
pub struct RecoveryKey {
    identity: age::pq::Identity,
    pub fingerprint: String,
}

impl std::fmt::Debug for RecoveryKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RecoveryKey({})", self.fingerprint)
    }
}

impl RecoveryKey {
    fn of(identity: age::pq::Identity) -> Self {
        let public = identity.to_public().to_string();
        Self {
            identity,
            fingerprint: sha256_hex(public.as_bytes())[..16].to_owned(),
        }
    }

    /// The key as the sheet shows it.
    fn text(&self) -> String {
        self.identity.to_string().expose_secret().to_owned()
    }

    /// Eight characters that only the sheet shows. They prove that it was read, and tell nothing of
    /// the key.
    fn check_code(&self) -> String {
        let sum = sha256_hex(format!("xpanel recovery sheet {}", self.text()).as_bytes());
        format!("{}-{}", &sum[..4], &sum[4..8]).to_uppercase()
    }

    /// Encrypts the file `from` over the empty private file `into`.
    pub fn encrypt(&self, from: &Path, into: &Path) -> std::io::Result<()> {
        let out = std::fs::OpenOptions::new().write(true).open(into)?;
        let mut out = self.encrypt_to(&mut File::open(from)?, BufWriter::new(out))?;
        out.flush()?;
        out.get_ref().sync_all()
    }

    /// Encrypts all that `from` gives into `out`, and gives `out` back.
    pub fn encrypt_to<W: Write>(&self, from: &mut dyn std::io::Read, out: W) -> std::io::Result<W> {
        let public = self.identity.to_public();
        let to = age::Encryptor::with_recipients(std::iter::once(&public as &dyn age::Recipient))
            .map_err(std::io::Error::other)?;
        let mut out = to.wrap_output(out)?;
        copy_until_stopped(from, &mut out)?;
        out.finish()
    }

    /// Decrypts the file `from` over the empty private file `into`. It succeeds only for a whole
    /// file that nobody changed.
    pub fn decrypt(&self, from: File, into: &Path) -> std::io::Result<()> {
        let from = age::Decryptor::new_buffered(BufReader::new(from))
            .and_then(|d| d.decrypt(std::iter::once(&self.identity as &dyn age::Identity)))
            .map_err(std::io::Error::other)?;
        let mut out = std::fs::OpenOptions::new().write(true).open(into)?;
        copy_until_stopped(&mut { from }, &mut out)
    }
}

/// Copies `from` to `out` until the job is asked to stop.
pub(crate) fn copy_until_stopped(
    from: &mut dyn std::io::Read,
    out: &mut dyn Write,
) -> std::io::Result<()> {
    use std::io::Read;
    while std::io::copy(&mut Read::take(&mut *from, 1 << 23), out)? > 0 {
        if crate::job_progress::cancel_requested() {
            return Err(std::io::Error::other("stopped as asked"));
        }
    }
    Ok(())
}

impl KeyStore {
    pub fn host() -> Self {
        Self::at(Path::new("/etc/xpanel"))
    }

    pub fn at(dir: &Path) -> Self {
        Self {
            file: dir.join("backup-recovery.key"),
            record: dir.join("backup-recovery.json"),
        }
    }

    fn unreadable() -> xpanel_core::XpanelError {
        refused(
            ErrorCode::PreconditionFailed,
            "recovery_key_unreadable",
            "the recovery key of this server cannot be read; put it back from the recovery sheet",
        )
    }

    fn record(&self) -> Result<Option<Record>> {
        read_json_if_exists(&self.record).map_err(|_| Self::unreadable())
    }

    /// The key of this server, or `None` before one is made. A key file that is there and cannot be
    /// read is an error, so that no second key ever takes its place.
    pub fn read(&self) -> Result<Option<RecoveryKey>> {
        let text = match crate::peer_auth::open_nofollow_readonly(&self.file) {
            Ok(file) => {
                use std::io::Read;
                let mut text = String::new();
                file.take(4096)
                    .read_to_string(&mut text)
                    .map_err(|_| Self::unreadable())?;
                text
            }
            Err(_) if !std::fs::symlink_metadata(&self.file).is_ok() => {
                // The record outlives a key that was removed by hand: backups still need that key.
                return match self.record()? {
                    Some(_) => Err(Self::unreadable()),
                    None => Ok(None),
                };
            }
            Err(_) => return Err(Self::unreadable()),
        };
        let identity = text.trim().parse().map_err(|_| Self::unreadable())?;
        Ok(Some(RecoveryKey::of(identity)))
    }

    /// The key once its sheet is saved; before that nothing may be encrypted with it.
    pub fn saved(&self) -> Result<RecoveryKey> {
        let key = self.read()?;
        let record = self.record()?;
        key.filter(|key| {
            record.is_some_and(|r| r.saved_at.is_some() && r.fingerprint == key.fingerprint)
        })
        .ok_or_else(|| {
            refused(
                ErrorCode::PreconditionFailed,
                "recovery_sheet_unsaved",
                "save the recovery sheet first: without its key nobody can open the backups",
            )
        })
    }

    fn keep(&self, key: &RecoveryKey, saved_at: Option<String>) -> Result<()> {
        // The key first: a record without its key stops everything, as it must.
        atomic_write_root_only(&self.file, format!("{}\n", key.text()).as_bytes())?;
        let record = Record {
            fingerprint: key.fingerprint.clone(),
            created_at: now_iso_utc(),
            saved_at,
        };
        atomic_write_json(&self.record, &record, 0o600)
    }

    /// What everyone who manages backups may see.
    pub fn view(&self) -> Result<Value> {
        let key = self.read()?;
        let record = self.record()?.unwrap_or_default();
        Ok(json!({
            "fingerprint": key.map(|k| k.fingerprint),
            "createdAt": Some(record.created_at).filter(|at| !at.is_empty()),
            "savedAt": record.saved_at,
        }))
    }

    /// The secret part of the recovery sheet; makes the key the first time.
    pub fn sheet(&self) -> Result<Value> {
        let key = match self.read()? {
            Some(key) => key,
            None => {
                let key = RecoveryKey::of(age::pq::Identity::generate());
                self.keep(&key, None)?;
                key
            }
        };
        Ok(json!({
            "key": key.text(),
            "checkCode": key.check_code(),
            "fingerprint": key.fingerprint,
            "resticVersion": crate::restic::VERSION,
        }))
    }

    /// Takes the check code of the saved sheet as proof that it was saved.
    pub fn confirm(&self, code: &str) -> Result<Value> {
        let key = self.read()?.ok_or_else(|| {
            refused(
                ErrorCode::PreconditionFailed,
                "recovery_key_missing",
                "this server has no recovery key yet; make the recovery sheet first",
            )
        })?;
        let plain = |code: &str| code.replace(['-', ' '], "").to_uppercase();
        if plain(code) != plain(&key.check_code()) {
            return Err(refused(
                ErrorCode::Validation,
                "recovery_check_code",
                "this is not the check code of the recovery sheet; read it from the copy you saved",
            ));
        }
        let mut record = self.record()?.unwrap_or_default();
        record.fingerprint = key.fingerprint;
        record.saved_at = Some(now_iso_utc());
        atomic_write_json(&self.record, &record, 0o600)?;
        self.view()
    }

    /// Takes the key of a saved sheet on a server that has none, so that it opens the backups of the
    /// server the sheet is of. Whoever holds the key holds the sheet.
    pub fn import(&self, text: &str) -> Result<Value> {
        let identity = text.trim().parse().map_err(|_| {
            refused(
                ErrorCode::Validation,
                "recovery_key_form",
                "this is not a recovery key; copy the whole line that starts with AGE-SECRET-KEY-PQ-1",
            )
        })?;
        let key = RecoveryKey::of(identity);
        if self
            .read()?
            .is_some_and(|now| now.fingerprint != key.fingerprint)
        {
            return Err(refused(
                ErrorCode::Conflict,
                "recovery_key_exists",
                "this server has a recovery key of its own, and its backups need it",
            ));
        }
        self.keep(&key, Some(now_iso_utc()))?;
        self.view()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn store(dir: &Path) -> KeyStore {
        KeyStore::at(dir)
    }

    /// A store whose sheet is saved.
    pub(crate) fn saved_store(dir: &Path) -> KeyStore {
        let store = store(dir);
        let sheet = store.sheet().unwrap();
        store.confirm(sheet["checkCode"].as_str().unwrap()).unwrap();
        store
    }

    #[test]
    fn nothing_is_encrypted_before_the_sheet_is_saved() {
        let dir = crate::test_dir::TestDir::new("xpanel-recovery-key");
        let store = store(&dir);
        assert!(store.read().unwrap().is_none());
        assert!(store.saved().is_err());
        assert!(store.confirm("0000-0000").is_err());

        let sheet = store.sheet().unwrap();
        assert!(store.saved().is_err(), "a sheet that is only shown");
        assert_eq!(store.sheet().unwrap(), sheet, "one key for ever");
        assert!(store.confirm("0000-0000").is_err());
        assert!(store.saved().is_err());

        let code = sheet["checkCode"].as_str().unwrap();
        store
            .confirm(&code.to_lowercase().replace('-', " "))
            .unwrap();
        let key = store.saved().unwrap();
        assert_eq!(key.fingerprint, sheet["fingerprint"]);

        let secret = sheet["key"].as_str().unwrap();
        assert!(secret.starts_with("AGE-SECRET-KEY-PQ-1"));
        let shown = format!("{key:?} {}", store.view().unwrap());
        assert!(!shown.contains(secret) && !shown.contains(code), "{shown}");
        use std::os::unix::fs::MetadataExt;
        let mode = std::fs::metadata(&store.file).unwrap().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(
            std::fs::read_to_string(&store.file).unwrap(),
            format!("{secret}\n")
        );
    }

    #[test]
    fn a_lost_key_file_never_makes_a_second_key() {
        let dir = crate::test_dir::TestDir::new("xpanel-recovery-key");
        let store = saved_store(&dir);
        std::fs::remove_file(&store.file).unwrap();
        assert!(store.sheet().is_err());
        assert!(store.saved().is_err());
        std::fs::write(&store.file, "not a key").unwrap();
        assert!(store.sheet().is_err());
    }

    #[test]
    fn a_new_server_takes_the_key_of_the_sheet_and_keeps_its_own() {
        let (old, new) = (
            crate::test_dir::TestDir::new("xpanel-recovery-key"),
            crate::test_dir::TestDir::new("xpanel-recovery-key"),
        );
        let sheet = saved_store(&old).sheet().unwrap();
        let secret = sheet["key"].as_str().unwrap();
        let store = store(&new);
        assert!(store.import("AGE-SECRET-KEY-PQ-1WRONG").is_err());
        store.import(&format!(" {secret}\n")).unwrap();
        assert_eq!(store.saved().unwrap().fingerprint, sheet["fingerprint"]);
        store.import(secret).unwrap();
        let other = crate::test_dir::TestDir::new("xpanel-recovery-key");
        let theirs = saved_store(&other).sheet().unwrap();
        assert!(store.import(theirs["key"].as_str().unwrap()).is_err());
    }

    #[test]
    fn an_encrypted_file_opens_whole_or_not_at_all() {
        let dir = crate::test_dir::TestDir::new("xpanel-recovery-key");
        let key = saved_store(&dir).saved().unwrap();
        let at = |name: &str| dir.join(name);
        let payload: Vec<u8> = (0..200_000u32).flat_map(u32::to_le_bytes).collect();
        std::fs::write(at("plain"), &payload).unwrap();
        for name in ["sealed", "back"] {
            std::fs::write(at(name), "").unwrap();
        }
        key.encrypt(&at("plain"), &at("sealed")).unwrap();
        key.decrypt(File::open(at("sealed")).unwrap(), &at("back"))
            .unwrap();
        assert!(std::fs::read(at("back")).unwrap() == payload);

        let sealed = std::fs::read(at("sealed")).unwrap();
        assert!(!sealed.windows(64).any(|w| w == &payload[..64]));
        std::fs::write(at("sealed"), &sealed[..sealed.len() - 70_000]).unwrap();
        assert!(
            key.decrypt(File::open(at("sealed")).unwrap(), &at("back"))
                .is_err(),
            "cut"
        );
        let mut changed = sealed;
        let middle = changed.len() / 2;
        changed[middle] ^= 1;
        std::fs::write(at("sealed"), &changed).unwrap();
        assert!(
            key.decrypt(File::open(at("sealed")).unwrap(), &at("back"))
                .is_err(),
            "changed"
        );
    }
}
