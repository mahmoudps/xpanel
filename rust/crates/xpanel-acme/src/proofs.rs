//! The proofs that this server controls the names of an order.

use std::future::Future;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use instant_acme::ChallengeType;

/// What the authority looks for to accept one name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proof {
    /// The name as it was asked for, a wildcard with its `*.`.
    pub name: String,
    pub token: String,
    /// The content of the file `/.well-known/acme-challenge/<token>`.
    pub answer: String,
    /// The text of the TXT record `_acme-challenge.<name>`.
    pub dns_value: String,
}

/// Places the proofs of one order, and takes away all it placed.
pub trait Proofs: Send {
    fn kind(&self) -> ChallengeType;
    /// Returns once the authority can see every proof, or with the reason why it cannot.
    fn place(&mut self, proofs: &[Proof]) -> impl Future<Output = Result<(), String>> + Send;
    fn remove(&mut self) -> impl Future<Output = ()> + Send;
}

/// HTTP-01: files in the folder the web server answers `/.well-known/acme-challenge/` from.
pub struct WebRoot {
    folder: PathBuf,
    placed: Vec<PathBuf>,
}

impl WebRoot {
    pub fn new(folder: impl Into<PathBuf>) -> Self {
        Self {
            folder: folder.into(),
            placed: Vec::new(),
        }
    }
}

impl Proofs for WebRoot {
    fn kind(&self) -> ChallengeType {
        ChallengeType::Http01
    }

    async fn place(&mut self, proofs: &[Proof]) -> Result<(), String> {
        for proof in proofs {
            // The authority chooses it, and it becomes a file name.
            let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_');
            if proof.token.is_empty() || !proof.token.bytes().all(plain) {
                return Err("the certificate authority sent a token that is no file name".into());
            }
            let file = self.folder.join(&proof.token);
            self.placed.push(file.clone());
            // The web server reads it as its own user.
            std::fs::write(&file, &proof.answer)
                .and_then(|()| {
                    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644))
                })
                .map_err(|e| format!("write {}: {e}", file.display()))?;
        }
        Ok(())
    }

    async fn remove(&mut self) {
        for file in self.placed.drain(..) {
            let _ = std::fs::remove_file(file);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_web_proof_is_readable_while_it_is_needed_and_stays_in_its_folder() {
        let folder = std::env::temp_dir().join(format!("xpanel-acme-web-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let proof = |token: &str| Proof {
            name: "example.com".into(),
            token: token.into(),
            answer: "token.thumb".into(),
            dns_value: String::new(),
        };
        let mut web = WebRoot::new(&folder);
        web.place(&[proof("a-Token_1")]).await.unwrap();
        let file = folder.join("a-Token_1");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "token.thumb");
        assert!(web.place(&[proof("../outside")]).await.is_err());
        assert!(web.place(&[proof("")]).await.is_err());
        web.remove().await;
        assert!(!file.exists());
        std::fs::remove_dir(&folder).unwrap();
    }
}
