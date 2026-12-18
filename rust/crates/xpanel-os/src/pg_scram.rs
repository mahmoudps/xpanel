//! PostgreSQL SCRAM-SHA-256 password verifiers (RFC 5802 / RFC 7677), as `pg_authid` stores
//! them. Only the verifier is saved and sent to the server; the password itself never is.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use hmac::{Hmac, KeyInit, Mac};
use rand::RngExt;
use sha2::{Digest, Sha256};

const ITERATIONS: u32 = 4096;

fn hmac(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("hmac accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().into()
}

/// PBKDF2-HMAC-SHA-256 with one 32-byte output block.
fn salted_password(password: &[u8], salt: &[u8]) -> [u8; 32] {
    let mut block = salt.to_vec();
    block.extend_from_slice(&1u32.to_be_bytes());
    let mut u = hmac(password, &block);
    let mut out = u;
    for _ in 1..ITERATIONS {
        u = hmac(password, &u);
        for (o, b) in out.iter_mut().zip(u) {
            *o ^= b;
        }
    }
    out
}

fn verifier_with_salt(password: &str, salt: &[u8]) -> String {
    let salted = salted_password(password.as_bytes(), salt);
    let stored_key = Sha256::digest(hmac(&salted, b"Client Key"));
    let server_key = hmac(&salted, b"Server Key");
    format!(
        "SCRAM-SHA-256${ITERATIONS}:{}${}:{}",
        B64.encode(salt),
        B64.encode(stored_key),
        B64.encode(server_key)
    )
}

/// A new verifier with a random 16-byte salt.
// shortcut: no SASLprep normalisation; passwords are limited to printable ASCII by the caller,
// where SASLprep is the identity. Add SASLprep if non-ASCII passwords are allowed.
pub fn scram_verifier(password: &str) -> String {
    let mut salt = [0u8; 16];
    rand::rng().fill(&mut salt);
    verifier_with_salt(password, &salt)
}

/// The verifier of a PostgreSQL password: 8 to 256 printable ASCII characters without spaces.
pub fn checked_verifier(password: &str) -> xpanel_core::Result<String> {
    if !(8..=256).contains(&password.len()) || !password.bytes().all(|b| (0x21..=0x7e).contains(&b))
    {
        return Err(xpanel_core::XpanelError::new(
            xpanel_core::ErrorCode::Validation,
            "password must be 8 to 256 printable ASCII characters without spaces",
        ));
    }
    Ok(scram_verifier(password))
}

#[cfg(test)]
mod tests {
    use super::{checked_verifier, verifier_with_salt};

    #[test]
    fn passwords_are_printable_ascii_without_spaces() {
        assert!(
            checked_verifier("pencil12")
                .unwrap()
                .starts_with("SCRAM-SHA-256$4096:")
        );
        for bad in ["short", "has space1", "caf\u{e9}latte"] {
            assert!(checked_verifier(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn verifier_matches_an_independent_pbkdf2_hmac_sha256() {
        // Reference from Python hashlib.pbkdf2_hmac + hmac; PostgreSQL 16 accepted a login
        // with a verifier built the same way on Stage.
        assert_eq!(
            verifier_with_salt("pencil", b"0123456789abcdef"),
            "SCRAM-SHA-256$4096:MDEyMzQ1Njc4OWFiY2RlZg==$nQpbZ77WudtqufPwikHXGRt6g2QJ4zns8bZLw273DRM=:jn2amWP1q1h+jgjy0YTO14S6/F02SV7taipOeB7ef20="
        );
    }
}
