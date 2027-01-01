//! Web Push: one message encrypted for one browser (RFC 8291 over the `aes128gcm` coding of
//! RFC 8188), sent to the address its browser gave, and signed with the server's own key pair
//! (VAPID, RFC 8292). The key pair is made when a browser is first added and stays root-only.

use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
use ring::{aead, agreement, hkdf};
use serde::{Deserialize, Serialize};
use serde_json::json;
use time::OffsetDateTime;
use xpanel_core::{ErrorCode, Result};
use xpanel_state::monitoring_alerts::PushSubscription;
use xpanel_state::paths::AlertingFile;

use super::model::Owner;
use crate::error::xpanel_err;
use crate::server_health::iso_millis;
use crate::state_store::{atomic_write_root_only, read_json_if_exists};

/// The one record of a message; push services take at most 4096 bytes.
const RECORD_SIZE: u32 = 4096;
/// What that leaves for the text beside the header, the delimiter and the tag (RFC 8291, 4).
const MAX_PLAINTEXT: usize = 3993;
/// How long a push service accepts one signature; RFC 8292 allows a day.
const TOKEN_SECS: i64 = 12 * 3600;
/// How long a push service holds a message for a browser that is not running.
const KEPT_SECS: u32 = 24 * 3600;

/// The key pair the server signs its pushes with.
pub struct PushKey(EcdsaKeyPair);

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PushKeyFile {
    pkcs8: String,
    created_at: String,
}

impl PushKey {
    fn from_pkcs8(der: &[u8]) -> Option<Self> {
        let rng = SystemRandom::new();
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, der, &rng)
            .ok()
            .map(Self)
    }

    fn generate() -> Option<(Self, String)> {
        let der =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
                .ok()?;
        Some((
            Self::from_pkcs8(der.as_ref())?,
            URL_SAFE_NO_PAD.encode(der.as_ref()),
        ))
    }

    /// The saved key pair, `None` before a browser was first added.
    pub fn read(root: &Path) -> Result<Option<Self>> {
        let path = Owner::Server.path(root, AlertingFile::PushKey);
        let Some(file) = read_json_if_exists::<PushKeyFile>(&path)? else {
            return Ok(None);
        };
        URL_SAFE_NO_PAD
            .decode(&file.pkcs8)
            .ok()
            .and_then(|der| Self::from_pkcs8(&der))
            .map(Some)
            .ok_or_else(|| {
                xpanel_err(
                    ErrorCode::PreconditionFailed,
                    "the saved key of browser notifications cannot be read",
                )
            })
    }

    /// The saved key pair, made now when there is none; called under the alerting lock.
    pub fn read_or_make(root: &Path, now: OffsetDateTime) -> Result<Self> {
        if let Some(key) = Self::read(root)? {
            return Ok(key);
        }
        let (key, pkcs8) = Self::generate().ok_or_else(|| {
            xpanel_err(
                ErrorCode::ServiceUnavailable,
                "the key of browser notifications could not be made",
            )
        })?;
        let file = PushKeyFile {
            pkcs8,
            created_at: iso_millis(now),
        };
        let mut body = serde_json::to_vec_pretty(&file).unwrap_or_default();
        body.push(b'\n');
        atomic_write_root_only(&Owner::Server.path(root, AlertingFile::PushKey), &body)?;
        Ok(key)
    }

    /// The public key, as `applicationServerKey` and the `k` parameter carry it.
    pub fn public(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.0.public_key().as_ref())
    }

    /// `vapid t=<token>, k=<public key>` for one push service. `server` is the contact it carries
    /// when it is a full host name.
    fn authorization(&self, endpoint: &str, server: &str, now: OffsetDateTime) -> Option<String> {
        let audience = url::Url::parse(endpoint)
            .ok()?
            .origin()
            .ascii_serialization();
        let mut claims = json!({ "aud": audience, "exp": now.unix_timestamp() + TOKEN_SECS });
        if server.contains('.') {
            claims["sub"] = json!(format!("https://{server}"));
        }
        let part = |v: &serde_json::Value| URL_SAFE_NO_PAD.encode(v.to_string());
        let signed = format!(
            "{}.{}",
            part(&json!({ "typ": "JWT", "alg": "ES256" })),
            part(&claims)
        );
        let signature = self.0.sign(&SystemRandom::new(), signed.as_bytes()).ok()?;
        Some(format!(
            "vapid t={signed}.{}, k={}",
            URL_SAFE_NO_PAD.encode(signature.as_ref()),
            self.public()
        ))
    }

    /// The headers of one push.
    pub fn headers(
        &self,
        endpoint: &str,
        server: &str,
        urgency: &str,
        now: OffsetDateTime,
    ) -> Option<Vec<(String, String)>> {
        Some(vec![
            ("content-type".into(), "application/octet-stream".into()),
            ("content-encoding".into(), "aes128gcm".into()),
            ("ttl".into(), KEPT_SECS.to_string()),
            ("urgency".into(), urgency.to_owned()),
            (
                "authorization".into(),
                self.authorization(endpoint, server, now)?,
            ),
        ])
    }
}

struct Length(usize);

impl hkdf::KeyType for Length {
    fn len(&self) -> usize {
        self.0
    }
}

/// HKDF-SHA-256, extract and expand.
fn derive<const N: usize>(salt: &[u8], secret: &[u8], info: &[&[u8]]) -> Option<[u8; N]> {
    let prk = hkdf::Salt::new(hkdf::HKDF_SHA256, salt).extract(secret);
    let mut out = [0u8; N];
    prk.expand(info, Length(N)).ok()?.fill(&mut out).ok()?;
    Some(out)
}

/// `text` for one browser: `None` when its keys are not a P-256 point and a secret of 16 bytes, or
/// the text is too long.
pub fn encrypt(to: &PushSubscription, text: &[u8]) -> Option<Vec<u8>> {
    let theirs = URL_SAFE_NO_PAD.decode(&to.p256dh).ok()?;
    let auth = URL_SAFE_NO_PAD
        .decode(&to.auth)
        .ok()
        .filter(|a| a.len() == 16)?;
    let rng = SystemRandom::new();
    let mut salt = [0u8; 16];
    rng.fill(&mut salt).ok()?;
    let private = agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng).ok()?;
    let ours = private.compute_public_key().ok()?;
    let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, &theirs);
    agreement::agree_ephemeral(private, &peer, |shared| {
        seal(shared, &theirs, ours.as_ref(), &auth, &salt, text)
    })
    .ok()?
}

/// One `aes128gcm` body: its header, then the only record.
fn seal(
    shared: &[u8],
    theirs: &[u8],
    ours: &[u8],
    auth: &[u8],
    salt: &[u8; 16],
    text: &[u8],
) -> Option<Vec<u8>> {
    if text.len() > MAX_PLAINTEXT {
        return None;
    }
    let secret: [u8; 32] = derive(auth, shared, &[b"WebPush: info\0", theirs, ours])?;
    let key: [u8; 16] = derive(salt, &secret, &[b"Content-Encoding: aes128gcm\0"])?;
    let nonce: [u8; 12] = derive(salt, &secret, &[b"Content-Encoding: nonce\0"])?;
    let mut record = text.to_vec();
    // The delimiter of the last record.
    record.push(2);
    aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_128_GCM, &key).ok()?)
        .seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::empty(),
            &mut record,
        )
        .ok()?;
    let mut body = Vec::with_capacity(21 + ours.len() + record.len());
    body.extend_from_slice(salt);
    body.extend_from_slice(&RECORD_SIZE.to_be_bytes());
    body.push(u8::try_from(ours.len()).ok()?);
    body.extend_from_slice(ours);
    body.extend_from_slice(&record);
    Some(body)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use time::macros::datetime;

    fn bytes(text: &str) -> Vec<u8> {
        URL_SAFE_NO_PAD.decode(text).unwrap()
    }

    /// A browser with the keys of RFC 8291, appendix A.
    pub(crate) fn subscription(endpoint: &str) -> PushSubscription {
        PushSubscription {
            endpoint: endpoint.into(),
            p256dh: "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4".into(),
            auth: "BTBZMqHH6r4Tts7J_aSIgg".into(),
        }
    }

    pub(crate) fn push_key() -> PushKey {
        PushKey::generate().unwrap().0
    }

    #[test]
    fn a_message_is_the_one_of_rfc_8291_appendix_a() {
        let to = subscription("https://push.example.net/");
        let body = seal(
            &bytes("kyrL1jIIOHEzg3sM2ZWRHDRB62YACZhhSlknJ672kSs"),
            &bytes(&to.p256dh),
            &bytes(
                "BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8",
            ),
            &bytes(&to.auth),
            &bytes("DGv6ra1nlYgDCS1FRnbzlw").try_into().unwrap(),
            b"When I grow up, I want to be a watermelon",
        )
        .unwrap();
        assert_eq!(
            URL_SAFE_NO_PAD.encode(body),
            "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPTpK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN"
        );
    }

    #[test]
    fn only_the_browser_it_is_for_opens_a_message() {
        let rng = SystemRandom::new();
        let private =
            agreement::EphemeralPrivateKey::generate(&agreement::ECDH_P256, &rng).unwrap();
        let public = private.compute_public_key().unwrap();
        let to = PushSubscription {
            p256dh: URL_SAFE_NO_PAD.encode(public.as_ref()),
            ..subscription("https://push.example.net/")
        };
        let auth = bytes(&to.auth);
        let body = encrypt(&to, b"disk is full").unwrap();
        assert_ne!(body, encrypt(&to, b"disk is full").unwrap());
        let (salt, ours) = (&body[..16], &body[21..86]);
        assert_eq!(body[16..21], [0, 0, 16, 0, 65]);
        let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P256, ours);
        let secret: [u8; 32] = agreement::agree_ephemeral(private, &peer, |shared| {
            derive(&auth, shared, &[b"WebPush: info\0", public.as_ref(), ours])
        })
        .unwrap()
        .unwrap();
        let key: [u8; 16] = derive(salt, &secret, &[b"Content-Encoding: aes128gcm\0"]).unwrap();
        let nonce: [u8; 12] = derive(salt, &secret, &[b"Content-Encoding: nonce\0"]).unwrap();
        let key = aead::LessSafeKey::new(aead::UnboundKey::new(&aead::AES_128_GCM, &key).unwrap());
        let mut record = body[86..].to_vec();
        let text = key
            .open_in_place(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::empty(),
                &mut record,
            )
            .unwrap();
        assert_eq!(text, b"disk is full\x02");

        let longest = encrypt(&to, &[b'x'; MAX_PLAINTEXT]).unwrap();
        assert_eq!(longest.len(), RECORD_SIZE as usize);
        assert!(encrypt(&to, &[b'x'; MAX_PLAINTEXT + 1]).is_none());
        let off_the_curve = PushSubscription {
            p256dh: format!("B{}", "a".repeat(86)),
            ..to
        };
        assert!(encrypt(&off_the_curve, b"").is_none());
    }

    #[test]
    fn a_push_is_signed_for_its_service_by_the_key_it_names() {
        let key = push_key();
        let now = datetime!(2026-12-31 10:00 UTC);
        let endpoint = "https://push.example.net:8443/w/secret-part?x=1";
        let headers = key
            .headers(endpoint, "host.example.test", "high", now)
            .unwrap();
        let of = |name: &str| headers.iter().find(|(k, _)| k == name).unwrap().1.as_str();
        assert_eq!(of("content-encoding"), "aes128gcm");
        assert_eq!((of("ttl"), of("urgency")), ("86400", "high"));
        let (token, public) = of("authorization")
            .strip_prefix("vapid t=")
            .and_then(|rest| rest.split_once(", k="))
            .unwrap();
        assert_eq!(public, key.public());
        let (signed, signature) = token.rsplit_once('.').unwrap();
        ring::signature::UnparsedPublicKey::new(
            &ring::signature::ECDSA_P256_SHA256_FIXED,
            bytes(public),
        )
        .verify(signed.as_bytes(), &bytes(signature))
        .unwrap();
        let (header, claims) = signed.split_once('.').unwrap();
        let read = |part: &str| serde_json::from_slice::<serde_json::Value>(&bytes(part)).unwrap();
        assert_eq!(read(header), json!({ "typ": "JWT", "alg": "ES256" }));
        assert_eq!(
            read(claims),
            json!({ "aud": "https://push.example.net:8443", "exp": now.unix_timestamp() + 43_200,
                    "sub": "https://host.example.test" })
        );
        let unnamed = key.headers(endpoint, "localhost", "normal", now).unwrap();
        let claims = unnamed[4].1.split('.').nth(1).unwrap().to_owned();
        assert!(read(&claims).get("sub").is_none());
    }

    #[test]
    fn the_key_is_made_once_and_only_root_reads_it() {
        use std::os::unix::fs::PermissionsExt;
        let root = crate::test_dir::TestDir::new("xpanel-push-key");
        let now = datetime!(2026-12-31 10:00 UTC);
        assert!(PushKey::read(&root).unwrap().is_none());
        let made = PushKey::read_or_make(&root, now).unwrap().public();
        assert_eq!(PushKey::read_or_make(&root, now).unwrap().public(), made);
        let path = Owner::Server.path(&root, AlertingFile::PushKey);
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        std::fs::write(&path, r#"{"pkcs8":"AAAA","createdAt":"t"}"#).unwrap();
        assert!(
            PushKey::read_or_make(&root, now).is_err(),
            "a key that cannot be read is not replaced"
        );
    }
}
