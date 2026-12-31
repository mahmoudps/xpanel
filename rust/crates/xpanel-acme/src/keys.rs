//! The key of a certificate and the request signed with it.

use rcgen::{CertificateParams, DistinguishedName, KeyPair, PKCS_ECDSA_P256_SHA256};

use crate::Error;

fn failed(e: impl std::fmt::Display) -> Error {
    Error::Host(format!("the certificate request could not be made: {e}"))
}

/// A new ECDSA P-256 key as PKCS #8 PEM.
pub fn new_key() -> Result<String, Error> {
    let made = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256);
    Ok(made.map_err(failed)?.serialize_pem())
}

/// The signing request (DER) for `names`. The subject stays empty: the names are in the extension
/// alone, and an address has no place in a subject.
pub(crate) fn signing_request(names: &[String], key_pem: &str) -> Result<Vec<u8>, Error> {
    let key = KeyPair::from_pem(key_pem).map_err(failed)?;
    let mut request = CertificateParams::new(names).map_err(failed)?;
    request.distinguished_name = DistinguishedName::new();
    let signed = request.serialize_request(&key).map_err(failed)?;
    Ok(signed.der().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn openssl(args: &[&str]) -> String {
        let done = std::process::Command::new("openssl").args(args).output();
        let done = done.unwrap();
        assert!(done.status.success(), "{args:?}: {done:?}");
        String::from_utf8_lossy(&done.stdout).into_owned()
    }

    #[test]
    fn a_request_holds_every_name_and_address_and_is_signed_with_the_key() {
        let names = [
            "example.com",
            "*.example.com",
            "203.0.113.10",
            "2001:db8::10",
        ];
        let names = names.map(str::to_owned);
        let file = std::env::temp_dir().join(format!("xpanel-acme-csr-{}", std::process::id()));
        // Certbot 1 made RSA keys, and the panel keeps the key it has.
        let rsa = openssl(&[
            "genpkey",
            "-algorithm",
            "RSA",
            "-pkeyopt",
            "rsa_keygen_bits:2048",
        ]);
        for (key, algorithm) in [
            (new_key().unwrap(), "ecdsa-with-SHA256"),
            (rsa, "sha256WithRSAEncryption"),
        ] {
            std::fs::write(&file, signing_request(&names, &key).unwrap()).unwrap();
            let path = file.to_str().unwrap();
            let text = openssl(&[
                "req", "-inform", "DER", "-noout", "-text", "-verify", "-in", path,
            ]);
            for part in [
                "DNS:example.com",
                "DNS:*.example.com",
                "IP Address:203.0.113.10",
                "IP Address:2001:DB8:0:0:0:0:0:10",
                algorithm,
            ] {
                assert!(text.contains(part), "{part} is not in {text}");
            }
        }
        std::fs::remove_file(&file).unwrap();
        assert!(signing_request(&names, "no key").is_err());
    }
}
