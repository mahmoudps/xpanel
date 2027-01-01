//! Files the panel's publisher signs: the index of releases and the index of applications. Each is an
//! envelope `{keyId,payload,signature}`, an Ed25519 signature over a domain and the payload, so a
//! file signed for one purpose never passes for another. The stored envelope is verified again on
//! every read, and the highest accepted sequence is kept, so an older file is refused.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use ed25519_dalek::pkcs8::DecodePublicKey;
use ed25519_dalek::{Signature, VerifyingKey};
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::db_services::exact;
use crate::error::xpanel_err_detail;

const CATALOG_DIR: &str = "/var/lib/xpanel-agent/catalog";
pub const RELEASE_KEYS: &str = "/etc/xpanel/release-keys.json";
const ENVELOPE_MAX_BYTES: usize = 1024 * 1024;

/// Where the signed files and their sequence floors live, and which keyring is trusted.
#[derive(Clone, Debug)]
pub struct CatalogPaths {
    pub dir: PathBuf,
    pub keys: PathBuf,
}

impl Default for CatalogPaths {
    fn default() -> Self {
        Self {
            dir: PathBuf::from(CATALOG_DIR),
            keys: PathBuf::from(RELEASE_KEYS),
        }
    }
}

fn unchanged(code: ErrorCode, message: &str, reason: Option<&str>) -> XpanelError {
    let mut pairs = vec![("stateChanged", json!(false))];
    if let Some(r) = reason {
        pairs.push(("reason", json!(r)));
    }
    xpanel_err_detail(code, message, &pairs)
}

pub(crate) fn is_digest(v: &str) -> bool {
    v.len() == 64 && v.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A plain path below a folder: no way out of it, and no folder that holds secrets.
pub(crate) fn is_plain_path(p: &str) -> bool {
    (1..=240).contains(&p.len())
        && p.split('/').all(|part| {
            (1..=64).contains(&part.len())
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
                && ![".", "..", ".git", ".ssh", ".secrets"]
                    .contains(&part.to_ascii_lowercase().as_str())
        })
}

/// One trusted release signing key.
pub struct TrustKey {
    pub key_id: String,
    pub key: VerifyingKey,
}

/// `trust` of the view: `configured`, `missing` or `invalid`, with the usable Ed25519 keys.
pub struct Trust {
    pub state: &'static str,
    pub reason: Option<&'static str>,
    pub keys: Vec<TrustKey>,
}

/// The usable keys of a keyring; `None` when any of it is not an Ed25519 public key.
pub(crate) fn trusted_keys(bytes: &[u8]) -> Option<Vec<TrustKey>> {
    let ring: xpanel_lifecycle::release::TrustedPublisherKeyring =
        serde_json::from_slice(bytes).ok()?;
    if ring.schema_version != 1 || ring.keys.len() > 8 {
        return None;
    }
    let mut keys: Vec<TrustKey> = Vec::new();
    for entry in ring.keys {
        if entry.algorithm != "ed25519" || keys.iter().any(|k| k.key_id == entry.key_id) {
            return None;
        }
        keys.push(TrustKey {
            key: VerifyingKey::from_public_key_pem(&entry.public_key).ok()?,
            key_id: entry.key_id,
        });
    }
    Some(keys)
}

/// Reads the release keyring. A keyring another user could write is refused, as is any
/// key that is not an Ed25519 public key.
pub fn read_trust(path: &Path) -> Trust {
    let none = |state, reason| Trust {
        state,
        reason: Some(reason),
        keys: Vec::new(),
    };
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return none("missing", "release_keys_unavailable");
        }
        Err(_) => return none("invalid", "release_keys_unreadable"),
    };
    // SAFETY: geteuid has no preconditions.
    let euid = unsafe { libc::geteuid() };
    if !meta.is_file() || meta.uid() != euid || meta.mode() & 0o022 != 0 || meta.len() > 64 * 1024 {
        return none("invalid", "release_keys_unsafe");
    }
    let keys = fs::read(path).ok().and_then(|bytes| trusted_keys(&bytes));
    match keys.filter(|keys| !keys.is_empty()) {
        Some(keys) => Trust {
            state: "configured",
            reason: None,
            keys,
        },
        None => none("invalid", "release_keys_invalid"),
    }
}

/// The highest accepted sequence kept at `path`; a missing record is 0.
pub(crate) fn read_floor_at(path: &Path) -> Result<u64> {
    match fs::read_to_string(path) {
        Ok(text) => {
            let t = text.strip_suffix('\n').unwrap_or(&text);
            if t.is_empty()
                || t.len() > 15
                || !t.bytes().all(|b| b.is_ascii_digit())
                || (t.len() > 1 && t.starts_with('0'))
            {
                return Err(unchanged(
                    ErrorCode::PreconditionFailed,
                    "the record of the last accepted file is invalid",
                    None,
                ));
            }
            Ok(t.parse().unwrap_or(0))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(0),
        Err(e) => Err(XpanelError::new(
            ErrorCode::ServiceUnavailable,
            format!("the record of the last accepted file could not be read: {e}"),
        )),
    }
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let io = |e: std::io::Error| {
        XpanelError::new(
            ErrorCode::ServiceUnavailable,
            format!("a signed file could not be saved: {e}"),
        )
    };
    let dir = path.parent().unwrap_or(Path::new("/"));
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(io)?;
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&tmp)
        .map_err(io)?;
    f.write_all(bytes).map_err(io)?;
    f.sync_all().map_err(io)?;
    fs::rename(&tmp, path).map_err(io)
}

/// Checks an envelope `{keyId,payload,signature}`: its shape, a trusted signer and an Ed25519
/// signature over `domain` + payload. Returns the signer and the payload.
pub(crate) fn verified_payload(
    text: &str,
    trust: &Trust,
    domain: &str,
    max_payload: usize,
    untrusted: &str,
    invalid: fn() -> XpanelError,
) -> Result<(String, String)> {
    if trust.state != "configured" || trust.keys.is_empty() {
        return Err(unchanged(
            ErrorCode::PreconditionFailed,
            "no trusted release signing key is configured",
            Some("release_keys_unavailable"),
        ));
    }
    let env: Value = (text.len() <= ENVELOPE_MAX_BYTES)
        .then(|| serde_json::from_str(text).ok())
        .flatten()
        .ok_or_else(invalid)?;
    let o = exact(&env, &["keyId", "payload", "signature"]).map_err(|_| invalid())?;
    let key_id = o["keyId"]
        .as_str()
        .filter(|k| {
            (1..=64).contains(&k.len())
                && k.as_bytes()[0].is_ascii_lowercase()
                && k.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
                })
        })
        .ok_or_else(invalid)?;
    let payload = o["payload"]
        .as_str()
        .filter(|p| p.len() <= max_payload)
        .ok_or_else(invalid)?;
    let signature = o["signature"]
        .as_str()
        .filter(|s| s.len() == 128 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .and_then(|s| hex::decode(s).ok())
        .and_then(|b| <[u8; 64]>::try_from(b).ok())
        .ok_or_else(invalid)?;
    let trusted = trust
        .keys
        .iter()
        .find(|k| k.key_id == key_id)
        .ok_or_else(|| unchanged(ErrorCode::Forbidden, untrusted, Some("signer_untrusted")))?;
    let mut signed = domain.as_bytes().to_vec();
    signed.extend_from_slice(payload.as_bytes());
    trusted
        .key
        .verify_strict(&signed, &Signature::from_bytes(&signature))
        .map_err(|_| invalid())?;
    Ok((key_id.to_owned(), payload.to_owned()))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;
    use ed25519_dalek::pkcs8::EncodePublicKey;
    use std::os::unix::fs::PermissionsExt;

    pub(crate) fn signer() -> SigningKey {
        SigningKey::from_bytes(&[7u8; 32])
    }

    /// A keyring holding `signer()` as `rel-1`, mode 0644.
    pub(crate) fn sandbox() -> (crate::test_dir::TestDir, CatalogPaths) {
        let dir = crate::test_dir::TestDir::new("xpanel-sw");
        let keys = dir.join("release-keys.json");
        let pem = signer()
            .verifying_key()
            .to_public_key_pem(Default::default())
            .unwrap();
        fs::write(
            &keys,
            json!({ "schemaVersion": 1, "keys": [{ "keyId": "rel-1", "algorithm": "ed25519", "publicKey": pem }] })
                .to_string(),
        )
        .unwrap();
        fs::set_permissions(&keys, fs::Permissions::from_mode(0o644)).unwrap();
        let paths = CatalogPaths {
            dir: dir.join("catalog"),
            keys,
        };
        (dir, paths)
    }

    #[test]
    fn missing_or_writable_keyring_is_not_trusted() {
        let (_d, paths) = sandbox();
        assert_eq!(read_trust(&paths.keys).state, "configured");
        fs::set_permissions(&paths.keys, fs::Permissions::from_mode(0o664)).unwrap();
        let t = read_trust(&paths.keys);
        assert_eq!(
            (t.state, t.reason),
            ("invalid", Some("release_keys_unsafe"))
        );
        fs::remove_file(&paths.keys).unwrap();
        assert_eq!(read_trust(&paths.keys).state, "missing");
    }

    #[test]
    fn a_plain_path_never_leads_out() {
        assert!(is_plain_path("wp-content/uploads/a.png"));
        for bad in ["", "/etc", "a//b", "a/../b", "a/.git/b", "a b", "a/"] {
            assert!(!is_plain_path(bad), "{bad}");
        }
    }
}
