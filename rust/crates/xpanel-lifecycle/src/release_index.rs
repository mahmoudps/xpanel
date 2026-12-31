//! The signed release index: one static file that names every published release with its publisher
//! manifest, its date, its address and whether it fixes a security problem.
//!
//! The envelope is `{keyId,payload,signature}`, an Ed25519 signature over [`SIGNING_DOMAIN`] and the
//! payload with a key of `/etc/xpanel/release-keys.json`. The sequence only grows, so a server that
//! accepted an index refuses every older one. A field this version does not know is ignored, because
//! a running server has to read the index of every later release.

use std::collections::BTreeSet;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use ed25519_dalek::Signer;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use time::macros::format_description;

use crate::error::{LifecycleError, Result};
use crate::release::{
    PublisherManifest, check_publisher_manifest, compare_semver, is_valid_semver_strict,
    read_publisher_key, take_opt_val, verify_publisher_manifest, verify_publisher_payload,
};

pub const SIGNING_DOMAIN: &str = "xpanel-release-index-v1\n";
/// The publisher drops the oldest release past this, so the file stays far below the readers' limit.
pub const MAX_RELEASES: usize = 200;
const MAX_URL_BYTES: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseIndex {
    pub schema_version: u32,
    pub sequence: u64,
    pub issued_at: String,
    /// Newest first.
    pub releases: Vec<IndexedRelease>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexedRelease {
    /// `YYYY-MM-DD`.
    pub date: String,
    /// This release itself fixes a security problem. A later one carries the fix without the mark.
    pub security: bool,
    /// Where the archive is.
    pub url: String,
    pub manifest: PublisherManifest,
}

impl IndexedRelease {
    pub fn version(&self) -> &str {
        &self.manifest.version
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Envelope {
    key_id: String,
    payload: String,
    signature: String,
}

fn is_date(text: &str) -> bool {
    time::Date::parse(text, format_description!("[year]-[month]-[day]")).is_ok()
}

/// An HTTPS address of plain characters: it is handed to the download program as it stands.
fn is_archive_url(url: &str) -> bool {
    let host = url
        .strip_prefix("https://")
        .and_then(|rest| rest.split('/').next())
        .unwrap_or_default();
    url.len() <= MAX_URL_BYTES
        && host.contains('.')
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':'))
        && url.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'/' | b':' | b'.' | b'-' | b'_' | b'~' | b'%')
        })
}

fn malformed(why: &str) -> LifecycleError {
    LifecycleError::prerequisite(
        "RELEASE_INDEX_INVALID",
        format!("the release index is malformed: {why}"),
    )
}

fn check(index: &ReleaseIndex) -> Result<()> {
    if index.schema_version != 1 {
        return Err(malformed("unknown schemaVersion"));
    }
    if index.sequence == 0 || index.sequence >= 1_000_000_000_000_000 {
        return Err(malformed("the sequence is out of range"));
    }
    if OffsetDateTime::parse(&index.issued_at, &Rfc3339).is_err() {
        return Err(malformed("issuedAt is not a time"));
    }
    if index.releases.len() > MAX_RELEASES {
        return Err(malformed("too many releases"));
    }
    let mut versions = BTreeSet::new();
    for release in &index.releases {
        check_publisher_manifest(&release.manifest)?;
        if !is_date(&release.date) || !is_archive_url(&release.url) {
            return Err(malformed("a release has no valid date or address"));
        }
        if !versions.insert(release.version()) {
            return Err(malformed("a version is there twice"));
        }
    }
    Ok(())
}

/// Reads a payload whose signature was verified, newest release first.
pub fn parse(payload: &str) -> Result<ReleaseIndex> {
    let mut index: ReleaseIndex =
        serde_json::from_str(payload).map_err(|e| LifecycleError::json("parse index", e))?;
    check(&index)?;
    index
        .releases
        .sort_by(|a, b| compare_semver(b.version(), a.version()));
    Ok(index)
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let bytes = std::fs::read(path)
        .map_err(|e| LifecycleError::io(format!("read {}", path.display()), e))?;
    serde_json::from_slice(&bytes)
        .map_err(|e| LifecycleError::json(format!("parse {}", path.display()), e))
}

fn signed_bytes(payload: &str) -> Vec<u8> {
    [SIGNING_DOMAIN.as_bytes(), payload.as_bytes()].concat()
}

fn open(path: &Path, keys_file: &Path) -> Result<ReleaseIndex> {
    let envelope: Envelope = read_json(path)?;
    verify_publisher_payload(
        keys_file,
        &envelope.key_id,
        &signed_bytes(&envelope.payload),
        &envelope.signature,
    )?;
    parse(&envelope.payload)
}

/// `xpanel-ctl release index`: writes the next index from the previous one. The previous index, the
/// release named in it and the key that signs are all checked against the trusted keyring first, so
/// nothing is written that a server would refuse.
pub fn run(args: &[String]) -> Result<Value> {
    let usage = |code: &str, message: String| LifecycleError::usage(code, message);
    let (mut previous, mut out, mut keys_file, mut key_file, mut manifest) =
        (None, None, None, None, None::<PathBuf>);
    let (mut key_id, mut url, mut date, mut withdraw) = (None, None, None, None);
    let (mut first, mut security) = (false, false);
    let mut i = 0;
    while i < args.len() {
        let key = args[i].split('=').next().unwrap_or_default().to_owned();
        let mut value = || take_opt_val(args, &mut i, &key);
        match key.as_str() {
            "--previous" => previous = Some(PathBuf::from(value()?)),
            "--out" => out = Some(PathBuf::from(value()?)),
            "--keys-file" => keys_file = Some(PathBuf::from(value()?)),
            "--publisher-key-file" => key_file = Some(PathBuf::from(value()?)),
            "--publisher-key-id" => key_id = Some(value()?),
            "--manifest" => manifest = Some(PathBuf::from(value()?)),
            "--url" => url = Some(value()?),
            "--date" => date = Some(value()?),
            "--withdraw" => withdraw = Some(value()?),
            "--first" => first = true,
            "--security" => security = true,
            other => {
                return Err(usage(
                    "UNKNOWN_OPTION",
                    format!("unknown release index option: {other}"),
                ));
            }
        }
        i += 1;
    }
    let missing = |name: &str| usage("MISSING_OPTION_VALUE", format!("{name} is required"));
    let out = out.ok_or_else(|| missing("--out"))?;
    let keys_file = keys_file.ok_or_else(|| missing("--keys-file"))?;
    let key_file = key_file.ok_or_else(|| missing("--publisher-key-file"))?;
    let key_id = key_id.ok_or_else(|| missing("--publisher-key-id"))?;
    if first == previous.is_some() {
        return Err(usage(
            "USAGE_INVALID",
            "give the index this one replaces with --previous, or --first when there is none: \
             servers refuse a sequence below the last one they accepted"
                .to_owned(),
        ));
    }
    if manifest.is_some() == withdraw.is_some() {
        return Err(usage(
            "USAGE_INVALID",
            "give either --manifest with --url to add a release, or --withdraw".to_owned(),
        ));
    }

    let now = OffsetDateTime::now_utc();
    let (sequence, mut releases) = match previous {
        Some(path) => {
            let index = open(&path, &keys_file)?;
            (index.sequence + 1, index.releases)
        }
        None => (1, Vec::new()),
    };
    if let Some(version) = withdraw {
        let before = releases.len();
        releases.retain(|r| r.version() != version);
        if !is_valid_semver_strict(&version) || releases.len() == before {
            return Err(usage(
                "RELEASE_NOT_INDEXED",
                format!("the previous index does not name release {version}"),
            ));
        }
    }
    if let Some(path) = manifest {
        let manifest: PublisherManifest = read_json(&path)?;
        verify_publisher_manifest(&manifest, &keys_file)?;
        // Added again, a release takes its new mark, date and address.
        releases.retain(|r| r.version() != manifest.version);
        releases.push(IndexedRelease {
            date: date.unwrap_or_else(|| now.date().to_string()),
            security,
            url: url.ok_or_else(|| missing("--url"))?,
            manifest,
        });
    }
    releases.sort_by(|a, b| compare_semver(b.version(), a.version()));
    releases.truncate(MAX_RELEASES);
    let index = ReleaseIndex {
        schema_version: 1,
        sequence,
        issued_at: now
            .replace_nanosecond(0)
            .ok()
            .and_then(|t| t.format(&Rfc3339).ok())
            .ok_or_else(|| malformed("issuedAt could not be written"))?,
        releases,
    };
    check(&index)?;

    let payload =
        serde_json::to_string(&index).map_err(|e| LifecycleError::json("serialize index", e))?;
    let signed = signed_bytes(&payload);
    let signature = hex::encode(
        read_publisher_key(&key_file, &key_id)?
            .sign(&signed)
            .to_bytes(),
    );
    verify_publisher_payload(&keys_file, &key_id, &signed, &signature)?;
    let mut text = serde_json::to_string(&Envelope {
        key_id,
        payload,
        signature,
    })
    .map_err(|e| LifecycleError::json("serialize envelope", e))?;
    text.push('\n');
    let failed = |e| LifecycleError::io(format!("write {}", out.display()), e);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o644)
        .open(&out)
        .map_err(failed)?;
    file.write_all(text.as_bytes()).map_err(failed)?;
    file.sync_all().map_err(failed)?;
    Ok(json!({
        "ok": true,
        "index": out,
        "sequence": index.sequence,
        "issuedAt": index.issued_at,
        "releases": index.releases.iter().map(IndexedRelease::version).collect::<Vec<_>>(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_dir::TestDir;
    use ed25519_dalek::SigningKey;
    use pkcs8::{EncodePrivateKey, EncodePublicKey};
    use std::fs;

    struct Publisher {
        dir: TestDir,
        key: SigningKey,
    }

    impl Publisher {
        fn new() -> Self {
            let dir = TestDir::new("xpanel-index");
            let key = SigningKey::from_bytes(&[7; 32]);
            let pem = |k: &SigningKey| k.verifying_key().to_public_key_pem(Default::default());
            fs::write(
                dir.join("keys.json"),
                json!({ "schemaVersion": 1, "keys": [
                    { "keyId": "rel-1", "algorithm": "ed25519", "publicKey": pem(&key).unwrap() },
                ] })
                .to_string(),
            )
            .unwrap();
            let own = Self { dir, key };
            own.write_key("own.pem", &own.key);
            own.write_key("other.pem", &SigningKey::from_bytes(&[8; 32]));
            own
        }

        fn write_key(&self, name: &str, key: &SigningKey) {
            let pem = key.to_pkcs8_pem(Default::default()).unwrap();
            fs::write(self.dir.join(name), pem.as_bytes()).unwrap();
        }

        /// A manifest as `release package` signs it.
        fn manifest(&self, version: &str) -> String {
            let sha256 = "ab".repeat(32);
            let wire = format!("xpanel-release-v1:{version}:2:{sha256}:1000");
            let path = self.dir.join(format!("{version}.manifest.json"));
            fs::write(
                &path,
                json!({ "version": version, "schemaVersion": 2, "sha256": sha256, "bytes": 1000,
                    "keyId": "rel-1", "signature": hex::encode(self.key.sign(wire.as_bytes()).to_bytes()) })
                .to_string(),
            )
            .unwrap();
            path.display().to_string()
        }

        fn run(&self, key: &str, out: &str, rest: &[&str]) -> Result<Value> {
            let at = |name: &str| self.dir.join(name).display().to_string();
            let mut args: Vec<String> = [
                ("--keys-file", "keys.json"),
                ("--publisher-key-file", key),
                ("--out", out),
            ]
            .iter()
            .map(|(flag, name)| format!("{flag}={}", at(name)))
            .collect();
            args.extend(["--publisher-key-id".to_owned(), "rel-1".to_owned()]);
            args.extend(rest.iter().map(|a| match a.strip_prefix("--previous=") {
                Some(name) => format!("--previous={}", at(name)),
                None => (*a).to_owned(),
            }));
            run(&args)
        }

        fn read(&self, name: &str) -> ReleaseIndex {
            open(&self.dir.join(name), &self.dir.join("keys.json")).unwrap()
        }
    }

    const URL: &str = "--url=https://example.com/xpanel-release.tar.gz";

    #[test]
    fn each_index_follows_the_one_before_it() {
        let p = Publisher::new();
        let (old, new) = (p.manifest("0.9.0"), p.manifest("0.10.0"));
        p.run("own.pem", "1.json", &["--first", "--manifest", &old, URL])
            .unwrap();
        let added = [
            "--previous=1.json",
            "--manifest",
            &new,
            URL,
            "--date=2027-01-05",
            "--security",
        ];
        let out = p.run("own.pem", "2.json", &added).unwrap();
        assert_eq!(out["releases"], json!(["0.10.0", "0.9.0"]), "newest first");
        let index = p.read("2.json");
        assert_eq!(index.sequence, 2);
        assert_eq!(index.releases[0].date, "2027-01-05");
        assert!(index.releases[0].security && !index.releases[1].security);

        // The same release again takes its new mark; a withdrawn one leaves.
        p.run(
            "own.pem",
            "3.json",
            &["--previous=2.json", "--manifest", &new, URL],
        )
        .unwrap();
        let again = p.read("3.json");
        assert_eq!(again.releases.len(), 2);
        assert!(!again.releases[0].security);
        p.run(
            "own.pem",
            "4.json",
            &["--previous=3.json", "--withdraw=0.10.0"],
        )
        .unwrap();
        assert_eq!(p.read("4.json").releases[0].version(), "0.9.0");
        let gone = p.run(
            "own.pem",
            "5.json",
            &["--previous=4.json", "--withdraw=0.10.0"],
        );
        assert_eq!(gone.unwrap_err().code(), "RELEASE_NOT_INDEXED");
    }

    #[test]
    fn nothing_is_written_that_a_server_would_refuse() {
        let p = Publisher::new();
        let new = p.manifest("0.2.0");
        let code = |key: &str, args: &[&str]| {
            let err = p.run(key, "x.json", args).unwrap_err();
            assert!(!p.dir.join("x.json").exists());
            err.code().to_owned()
        };
        // Another key under a trusted name, an address that is not HTTPS, a changed manifest.
        let add = ["--first", "--manifest", &new, URL];
        assert_eq!(
            code("other.pem", &add),
            "INSTALL_PUBLISHER_SIGNATURE_INVALID"
        );
        for url in [
            "http://example.com/a",
            "https://example.com/a b",
            "-o/etc/x",
        ] {
            let url = format!("--url={url}");
            let args = ["--first", "--manifest", &new, &url];
            assert_eq!(code("own.pem", &args), "RELEASE_INDEX_INVALID");
        }
        let text = fs::read_to_string(&new).unwrap();
        fs::write(&new, text.replace("1000", "1001")).unwrap();
        assert_eq!(code("own.pem", &add), "INSTALL_PUBLISHER_SIGNATURE_INVALID");
        // Without the index before it, the sequence would start again.
        assert_eq!(code("own.pem", &["--manifest", &new, URL]), "USAGE_INVALID");

        fs::write(&new, text).unwrap();
        p.run("own.pem", "1.json", &add).unwrap();
        let signed = fs::read_to_string(p.dir.join("1.json")).unwrap();
        let changed = signed.replace("0.2.0", "0.3.0");
        fs::write(p.dir.join("1.json"), changed).unwrap();
        assert_eq!(
            code("own.pem", &["--previous=1.json", "--manifest", &new, URL]),
            "INSTALL_PUBLISHER_SIGNATURE_INVALID"
        );
    }

    #[test]
    fn a_later_index_with_new_fields_is_still_read() {
        let p = Publisher::new();
        let add = ["--first", "--manifest", &p.manifest("0.2.0"), URL];
        p.run("own.pem", "1.json", &add).unwrap();
        let mut index = serde_json::to_value(p.read("1.json")).unwrap();
        index["channel"] = json!("beta");
        index["releases"][0]["notes"] = json!("later");
        assert_eq!(
            parse(&index.to_string()).unwrap().releases[0].version(),
            "0.2.0"
        );
        let twice = index["releases"][0].clone();
        index["releases"].as_array_mut().unwrap().push(twice);
        assert!(parse(&index.to_string()).is_err());
    }
}
