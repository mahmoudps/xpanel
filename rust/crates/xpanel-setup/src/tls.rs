//! The page's own certificate. A new server has no name a public authority would vouch for yet, so
//! this one is made here and the terminal shows its fingerprint to compare.

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

use rustls::ServerConfig;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use sha2::{Digest, Sha256};

pub struct Identity {
    pub config: Arc<ServerConfig>,
    /// SHA-256 of the certificate, as browsers show it.
    pub fingerprint: String,
}

/// Makes a key and a certificate in `dir`, which only root can read, and removes both files again.
pub fn identity(dir: &Path, addresses: &[String]) -> Result<Identity, String> {
    let (key, cert) = (dir.join("key.pem"), dir.join("cert.pem"));
    let names = addresses
        .iter()
        .map(|a| format!("IP:{a}"))
        .chain(["DNS:localhost".to_owned(), "IP:127.0.0.1".to_owned()])
        .collect::<Vec<_>>()
        .join(",");
    let made = Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:prime256v1",
            "-nodes",
        ])
        .args(["-days", "3", "-subj", "/CN=xPanel setup", "-addext"])
        .arg(format!("subjectAltName={names}"))
        .arg("-keyout")
        .arg(&key)
        .arg("-out")
        .arg(&cert)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("openssl: {e}"))?;
    if !made.status.success() {
        return Err(format!(
            "openssl: {}",
            String::from_utf8_lossy(&made.stderr).trim()
        ));
    }
    let read = || -> Result<Identity, String> {
        let chain = CertificateDer::from_pem_file(&cert).map_err(|e| e.to_string())?;
        let private = PrivateKeyDer::from_pem_file(&key).map_err(|e| e.to_string())?;
        let fingerprint = Sha256::digest(chain.as_ref())
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(":");
        // ring has no post-quantum exchange. This page lives minutes and sends no secret worth keeping for years.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .with_no_client_auth()
            .with_single_cert(vec![chain], private)
            .map_err(|e| e.to_string())?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Identity {
            config: Arc::new(config),
            fingerprint,
        })
    };
    let identity = read();
    let _ = fs::remove_file(&key);
    let _ = fs::remove_file(&cert);
    identity
}
