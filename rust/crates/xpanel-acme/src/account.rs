//! The account at the authority: kept, taken over from certbot, or registered.
//!
//! Certbot signed with an RSA key. The account passes to a new ECDSA key with the key change of
//! RFC 8555, 7.3.5, so its limits and its history at the authority stay. From then on certbot's key
//! opens nothing, and its account folder is set aside: a server that goes back to a release with
//! certbot registers anew by itself.

use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use base64::prelude::{BASE64_URL_SAFE_NO_PAD, Engine as _};
use http::Method;
use instant_acme::{Account, AccountCredentials, Key, NewAccount};
use ring::rand::SystemRandom;
use ring::rsa::{KeyPair, KeyPairComponents, PublicKeyComponents};
use ring::signature::{
    ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _, RSA_PKCS1_SHA256,
};
use serde_json::{Value, json};

use crate::http_client::{Curl, call};
use crate::{Engine, Error};

/// The name certbot's account folder gets once its account is taken over.
const SET_ASIDE: &str = "accounts-taken-over";

/// Whether the authority does not know the account that asked.
pub(crate) fn unknown(e: &instant_acme::Error) -> bool {
    matches!(e, instant_acme::Error::Api(problem)
        if problem.r#type.as_deref().is_some_and(is_unknown))
}

fn is_unknown(kind: &str) -> bool {
    kind == "urn:ietf:params:acme:error:accountDoesNotExist"
}

fn host_error(what: &str, path: &Path, e: impl std::fmt::Display) -> Error {
    Error::Host(format!("{what} {}: {e}", path.display()))
}

impl Engine {
    /// One file for each authority: a trial at another one leaves the real account alone.
    fn account_file(&self) -> PathBuf {
        let host = self.directory.trim_start_matches("https://");
        let host = host.split('/').next().unwrap_or(host);
        self.store.join(format!("{host}.json"))
    }

    /// The key an account is about to pass to.
    fn next_file(&self) -> PathBuf {
        self.account_file().with_extension("next")
    }

    pub(crate) async fn account(&self) -> Result<Account, Error> {
        if let Some(saved) = read_credentials(&self.account_file())? {
            return Ok(builder().from_credentials(saved).await?);
        }
        if let Some(account) = self.finish_take_over().await? {
            return Ok(account);
        }
        if let Some(certbot) = CertbotAccount::find(&self.certbot, &self.directory)
            && let Some(account) = self.take_over(&certbot).await?
        {
            return Ok(account);
        }
        let new = NewAccount {
            contact: &[],
            terms_of_service_agreed: true,
            only_return_existing: false,
        };
        let (account, credentials) = builder().create(&new, self.directory.clone(), None).await?;
        write_credentials(&self.account_file(), &credentials)?;
        Ok(account)
    }

    /// Sets an account aside that the authority no longer knows.
    pub(crate) fn forget_account(&self) -> Result<(), Error> {
        let file = self.account_file();
        std::fs::rename(&file, file.with_extension("unknown"))
            .map_err(|e| host_error("set aside", &file, e))
    }

    /// Passes certbot's account to a new key. `None` when the authority does not know it.
    async fn take_over(&self, certbot: &CertbotAccount) -> Result<Option<Account>, Error> {
        let (_, key) = Key::generate_pkcs8()?;
        let next = json!({
            "id": certbot.url,
            "key_pkcs8": BASE64_URL_SAFE_NO_PAD.encode(key.secret_pkcs8_der()),
            "directory": self.directory,
        });
        // Saved first: with the answer lost on the way, the new key may already be the only one.
        let credentials: AccountCredentials = serde_json::from_value(next)
            .map_err(|e| Error::Host(format!("the account could not be saved: {e}")))?;
        write_credentials(&self.next_file(), &credentials)?;

        let directory = answer(&Method::GET, &self.directory, &[]).await?;
        let address = |name: &str| -> Result<String, Error> {
            directory.1[name]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| {
                    Error::Authority(format!("the certificate authority names no {name} address"))
                })
        };
        let (change, new_nonce) = (address("keyChange")?, address("newNonce")?);
        for attempt in 0..3 {
            let nonce = call(&Method::HEAD, &new_nonce, &[])
                .await
                .map_err(Error::Authority)?;
            let nonce = nonce.headers().get("replay-nonce");
            let nonce = nonce.and_then(|n| n.to_str().ok()).ok_or_else(|| {
                Error::Authority("the certificate authority sent no nonce".to_owned())
            })?;
            let body = key_change(certbot, key.secret_pkcs8_der(), &change, nonce)?;
            let (status, said) =
                answer(&Method::POST, &change, body.to_string().as_bytes()).await?;
            if (200..300).contains(&status) {
                return self.finish_take_over().await;
            }
            match said["type"].as_str().unwrap_or_default() {
                "urn:ietf:params:acme:error:badNonce" if attempt < 2 => {}
                kind if is_unknown(kind) => {
                    remove(&self.next_file())?;
                    certbot.set_aside()?;
                    return Ok(None);
                }
                kind => {
                    let said = said["detail"].as_str().unwrap_or(kind);
                    return Err(Error::Authority(said.to_owned()));
                }
            }
        }
        Err(Error::Authority(
            "the certificate authority took none of its own nonces".to_owned(),
        ))
    }

    /// The account under its next key, when the authority has taken that key.
    async fn finish_take_over(&self) -> Result<Option<Account>, Error> {
        let file = self.next_file();
        let Some(next) = read_credentials(&file)? else {
            return Ok(None);
        };
        let der = next.private_key().clone_key();
        let key = Key::from_pkcs8_der(der.clone_key())?;
        let found = builder()
            .from_key((key, der.into()), self.directory.clone())
            .await;
        match found {
            Ok((account, credentials)) => {
                write_credentials(&self.account_file(), &credentials)?;
                remove(&file)?;
                if let Some(certbot) = CertbotAccount::find(&self.certbot, &self.directory) {
                    certbot.set_aside()?;
                }
                Ok(Some(account))
            }
            // The change never arrived: certbot's key is still the one that counts.
            Err(e) if unknown(&e) => {
                remove(&file)?;
                Ok(None)
            }
            Err(e) => Err(e.into()),
        }
    }
}

fn builder() -> instant_acme::AccountBuilder {
    Account::builder_with_http(Box::new(Curl))
}

/// The status and the JSON of one answer.
async fn answer(method: &Method, url: &str, body: &[u8]) -> Result<(u16, Value), Error> {
    let answer = call(method, url, body).await.map_err(Error::Authority)?;
    let read = serde_json::from_slice(answer.body()).unwrap_or(Value::Null);
    Ok((answer.status().as_u16(), read))
}

fn read_credentials(file: &Path) -> Result<Option<AccountCredentials>, Error> {
    match std::fs::read(file) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| host_error("read the account in", file, "it is damaged")),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(host_error("read", file, e)),
    }
}

fn write_credentials(file: &Path, credentials: &AccountCredentials) -> Result<(), Error> {
    let failed = |e: std::io::Error| host_error("write", file, e);
    let folder = file.parent().unwrap_or(file);
    // The folder above it too: `xpanel-ctl` keeps the panel's account there and trusts no other mode.
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)
        .map_err(failed)?;
    let bytes = serde_json::to_vec(credentials).map_err(|e| host_error("write", file, e))?;
    let beside = file.with_extension("writing");
    remove(&beside)?;
    let mut to = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&beside)
        .map_err(failed)?;
    std::io::Write::write_all(&mut to, &bytes)
        .and_then(|()| to.sync_all())
        .and_then(|()| std::fs::rename(&beside, file))
        .and_then(|()| std::fs::File::open(folder)?.sync_all())
        .map_err(failed)
}

fn remove(file: &Path) -> Result<(), Error> {
    match std::fs::remove_file(file) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(host_error("remove", file, e)),
        _ => Ok(()),
    }
}

/// An account certbot registered.
struct CertbotAccount {
    /// Certbot's folder of all its accounts.
    accounts: PathBuf,
    url: String,
    /// The public key as the authority knows it.
    public: Value,
    key: KeyPair,
}

impl CertbotAccount {
    /// The account at `directory` that certbot renews with, or the only one it has. None that can
    /// be read is the same as none at all: a new one is registered, and the certificates stay.
    fn find(certbot: &Path, directory: &str) -> Option<Self> {
        let accounts = certbot.join("accounts");
        let known = accounts.join(directory.trim_start_matches("https://"));
        let renews = std::fs::read_dir(certbot.join("renewal"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|file| std::fs::read_to_string(file.path()).ok())
            .filter_map(|text| account_in(&text).map(str::to_owned));
        let others = std::fs::read_dir(&known)
            .into_iter()
            .flatten()
            .flatten()
            .map(|folder| folder.file_name().to_string_lossy().into_owned());
        renews
            .chain(others)
            .find_map(|id| Self::read(&accounts, &known.join(id)))
    }

    fn read(accounts: &Path, folder: &Path) -> Option<Self> {
        let json = |name: &str| -> Option<Value> {
            serde_json::from_slice(&std::fs::read(folder.join(name)).ok()?).ok()
        };
        let (key, registration) = (json("private_key.json")?, json("regr.json")?);
        let part = |name: &str| BASE64_URL_SAFE_NO_PAD.decode(key[name].as_str()?).ok();
        let pair = KeyPair::from_components(&KeyPairComponents {
            public_key: PublicKeyComponents {
                n: part("n")?,
                e: part("e")?,
            },
            d: part("d")?,
            p: part("p")?,
            q: part("q")?,
            dP: part("dp")?,
            dQ: part("dq")?,
            qInv: part("qi")?,
        });
        Some(Self {
            accounts: accounts.to_owned(),
            url: registration["uri"].as_str()?.to_owned(),
            public: json!({ "e": key["e"], "kty": "RSA", "n": key["n"] }),
            key: pair.ok()?,
        })
    }

    fn set_aside(&self) -> Result<(), Error> {
        let aside = self.accounts.with_file_name(SET_ASIDE);
        // Left by a release with certbot that registered anew after a rollback.
        let _ = std::fs::remove_dir_all(&aside);
        std::fs::rename(&self.accounts, &aside)
            .map_err(|e| host_error("set aside", &self.accounts, e))
    }
}

/// The account a renewal file of certbot names.
fn account_in(renewal: &str) -> Option<&str> {
    let (_, id) = renewal
        .lines()
        .filter_map(|line| line.split_once('='))
        .find(|(key, _)| key.trim() == "account")?;
    let id = id.trim();
    (id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())).then_some(id)
}

/// The message that passes the account of `certbot` to the key `next`: signed by the next key
/// inside, and by certbot's outside.
fn key_change(
    certbot: &CertbotAccount,
    next: &[u8],
    url: &str,
    nonce: &str,
) -> Result<Value, Error> {
    let failed = |_| Error::Host("the account could not be passed to its new key".to_owned());
    let rng = SystemRandom::new();
    let next = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, next, &rng)
        .map_err(|_| failed(ring::error::Unspecified))?;
    // 0x04, then the two coordinates.
    let (x, y) = next.public_key().as_ref()[1..].split_at(32);
    let coordinate = |c: &[u8]| BASE64_URL_SAFE_NO_PAD.encode(c);
    let inner = signed(
        &json!({
            "alg": "ES256",
            "jwk": { "crv": "P-256", "kty": "EC", "x": coordinate(x), "y": coordinate(y) },
            "url": url,
        }),
        &json!({ "account": certbot.url, "oldKey": certbot.public }),
        |message| Ok(next.sign(&rng, message)?.as_ref().to_vec()),
    )
    .map_err(failed)?;
    signed(
        &json!({ "alg": "RS256", "kid": certbot.url, "nonce": nonce, "url": url }),
        &inner,
        |message| {
            let mut signature = vec![0; certbot.key.public().modulus_len()];
            certbot
                .key
                .sign(&RSA_PKCS1_SHA256, &rng, message, &mut signature)?;
            Ok(signature)
        },
    )
    .map_err(failed)
}

fn signed(
    header: &Value,
    payload: &Value,
    sign: impl FnOnce(&[u8]) -> Result<Vec<u8>, ring::error::Unspecified>,
) -> Result<Value, ring::error::Unspecified> {
    let protected = BASE64_URL_SAFE_NO_PAD.encode(header.to_string());
    let payload = BASE64_URL_SAFE_NO_PAD.encode(payload.to_string());
    let signature = sign(format!("{protected}.{payload}").as_bytes())?;
    Ok(json!({
        "protected": protected,
        "payload": payload,
        "signature": BASE64_URL_SAFE_NO_PAD.encode(signature),
    }))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::MetadataExt;

    use ring::signature::{ECDSA_P256_SHA256_FIXED, RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};

    use super::*;

    const DIRECTORY: &str = "https://ca.test/directory";

    fn text(bytes: &[u8]) -> String {
        BASE64_URL_SAFE_NO_PAD.encode(bytes)
    }

    fn decoded(value: &Value) -> Vec<u8> {
        BASE64_URL_SAFE_NO_PAD
            .decode(value.as_str().unwrap())
            .unwrap()
    }

    /// Certbot's files of one account, with an RSA key made for this test.
    fn certbot_store(root: &Path, id: &str, url: &str) {
        let made = std::process::Command::new("openssl")
            .args(["genrsa", "2048"])
            .output()
            .unwrap();
        let mut shown = std::process::Command::new("openssl")
            .args(["rsa", "-noout", "-text"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        std::io::Write::write_all(&mut shown.stdin.take().unwrap(), &made.stdout).unwrap();
        let shown = shown.wait_with_output().unwrap();
        let shown = String::from_utf8(shown.stdout).unwrap();
        let number = |label: &str| {
            let (_, after) = shown.split_once(&format!("\n{label}:")).unwrap();
            let digits: String = after
                .lines()
                .skip(1)
                .take_while(|line| line.starts_with(' '))
                .flat_map(str::chars)
                .filter(char::is_ascii_hexdigit)
                .collect();
            let bytes: Vec<u8> = (0..digits.len())
                .step_by(2)
                .map(|at| u8::from_str_radix(&digits[at..at + 2], 16).unwrap())
                .skip_while(|b| *b == 0)
                .collect();
            text(&bytes)
        };
        let folder = root.join("accounts/ca.test/directory").join(id);
        std::fs::create_dir_all(&folder).unwrap();
        let key = json!({
            "kty": "RSA", "e": text(&[1, 0, 1]), "n": number("modulus"),
            "d": number("privateExponent"), "p": number("prime1"), "q": number("prime2"),
            "dp": number("exponent1"), "dq": number("exponent2"), "qi": number("coefficient"),
        });
        std::fs::write(folder.join("private_key.json"), key.to_string()).unwrap();
        let registration = json!({ "body": {}, "uri": url });
        std::fs::write(folder.join("regr.json"), registration.to_string()).unwrap();
    }

    #[test]
    fn the_account_certbot_renews_with_passes_to_a_new_key_signed_by_both() {
        let root = std::env::temp_dir().join(format!("xpanel-acme-acct-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (used, spare) = ("b".repeat(32), "a".repeat(32));
        certbot_store(&root, &used, "https://ca.test/acct/2");
        certbot_store(&root, &spare, "https://ca.test/acct/1");
        std::fs::create_dir_all(root.join("renewal")).unwrap();
        let renewal = format!("[renewalparams]\naccount = {used}\n");
        std::fs::write(root.join("renewal/xpanel-management.conf"), renewal).unwrap();

        let certbot = CertbotAccount::find(&root, DIRECTORY).unwrap();
        assert_eq!(certbot.url, "https://ca.test/acct/2");
        assert!(CertbotAccount::find(&root, "https://other.test/directory").is_none());

        let (_, next) = Key::generate_pkcs8().unwrap();
        let url = "https://ca.test/key-change";
        let outer = key_change(&certbot, next.secret_pkcs8_der(), url, "n-1").unwrap();
        let message = |jws: &Value| {
            let part = |name: &str| jws[name].as_str().unwrap().to_owned();
            format!("{}.{}", part("protected"), part("payload"))
        };
        let read = |value: &Value| -> Value { serde_json::from_slice(&decoded(value)).unwrap() };
        assert_eq!(
            read(&outer["protected"]),
            json!({ "alg": "RS256", "kid": "https://ca.test/acct/2", "nonce": "n-1", "url": url })
        );
        ring::signature::RsaPublicKeyComponents {
            n: decoded(&certbot.public["n"]),
            e: decoded(&certbot.public["e"]),
        }
        .verify(
            &RSA_PKCS1_2048_8192_SHA256,
            message(&outer).as_bytes(),
            &decoded(&outer["signature"]),
        )
        .unwrap();
        let inner = read(&outer["payload"]);
        assert_eq!(
            read(&inner["payload"]),
            json!({ "account": "https://ca.test/acct/2", "oldKey": certbot.public })
        );
        let header = read(&inner["protected"]);
        assert!(header.get("nonce").is_none());
        let mut point = vec![4];
        point.extend(decoded(&header["jwk"]["x"]));
        point.extend(decoded(&header["jwk"]["y"]));
        UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, point)
            .verify(message(&inner).as_bytes(), &decoded(&inner["signature"]))
            .unwrap();

        certbot.set_aside().unwrap();
        assert!(CertbotAccount::find(&root, DIRECTORY).is_none());
        assert!(root.join(SET_ASIDE).is_dir());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn an_account_is_saved_for_root_alone_and_each_authority_has_its_own() {
        let root = std::env::temp_dir().join(format!("xpanel-acme-save-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let engine = |directory: &str| Engine {
            store: root.join("sites"),
            certbot: root.join("certbot"),
            directory: directory.to_owned(),
        };
        let (real, trial) = (engine(DIRECTORY), engine("https://staging.test/directory"));
        let (_, key) = Key::generate_pkcs8().unwrap();
        let credentials: AccountCredentials = serde_json::from_value(json!({
            "id": "https://ca.test/acct/1",
            "key_pkcs8": text(key.secret_pkcs8_der()),
            "directory": DIRECTORY,
        }))
        .unwrap();
        write_credentials(&real.account_file(), &credentials).unwrap();
        let mode = |of: &Path| std::fs::metadata(of).unwrap().mode() & 0o777;
        let modes = [&root, &real.store, &real.account_file()].map(|of| mode(of));
        assert_eq!(modes, [0o700, 0o700, 0o600]);
        assert!(read_credentials(&real.account_file()).unwrap().is_some());
        assert!(read_credentials(&trial.account_file()).unwrap().is_none());
        real.forget_account().unwrap();
        assert!(read_credentials(&real.account_file()).unwrap().is_none());
        std::fs::write(real.account_file(), "{").unwrap();
        assert!(read_credentials(&real.account_file()).is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
