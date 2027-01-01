//! Where a backup destination sends archives, checked once for the panel and the host agent.
//!
//! The target digest binds every saved field a transfer depends on; a verification proof
//! (written by the agent after a probe) is current only while the digest matches, so an edited
//! destination is never used before it is verified again.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::types::BackupDestination;

/// Kinds an archive can be sent to.
pub const TRANSFER_KINDS: [&str; 9] = [
    "s3",
    "backblaze",
    "azure",
    "google",
    "rest",
    "sftp",
    "rsync",
    "ftp",
    "local",
];
/// The built-in credential of a `local` destination: a separate disk on this server, no secret.
pub const LOCAL_DISK_REF: &str = "local-disk";
/// System and panel trees a `local` destination may never be inside.
const FORBIDDEN_LOCAL_TREES: [&str; 17] = [
    "/proc",
    "/sys",
    "/dev",
    "/run",
    "/etc",
    "/home",
    "/root",
    "/usr",
    "/bin",
    "/sbin",
    "/lib",
    "/lib64",
    "/boot",
    "/var/lib/xpanel",
    "/var/lib/mysql",
    "/var/lib/powerdns",
    "/tmp",
];
/// Verification proofs, relative to the server scope.
pub const PROOF_DIR: &str = "backups/proofs";

/// The parsed, validated transfer target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transport {
    S3 {
        /// `host` or `host:port`, the value signed as the `host` header.
        authority: String,
        bucket: String,
        region: String,
        prefix: String,
    },
    Sftp {
        host: String,
        port: u16,
        user: String,
        /// Remote directory, absolute or relative to the login's home.
        base: String,
    },
    /// rsync over SSH with the same key profiles and host-key pinning as SFTP.
    Rsync {
        host: String,
        port: u16,
        user: String,
        /// Remote directory, absolute or relative to the login's home.
        base: String,
    },
    /// FTP over TLS: implicit for `ftps://`, explicit (required) for `ftp://`.
    Ftp {
        implicit_tls: bool,
        host: String,
        port: u16,
        user: String,
        /// Remote directory, absolute or relative to the login directory.
        base: String,
    },
    /// A container of an Azure storage account.
    Azure {
        account: String,
        container: String,
        prefix: String,
    },
    /// A Google Cloud Storage bucket.
    Google { bucket: String, prefix: String },
    /// A restic REST server, reached over TLS.
    Rest {
        /// `host` or `host:port`.
        authority: String,
        user: String,
        prefix: String,
    },
    /// An existing directory on a separate disk of this server.
    Local { directory: String },
}

/// A probe's evidence that the server reached and wrote the destination.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DestinationProof {
    pub target_digest: String,
    pub credential_ref: String,
    pub credential_revision: String,
    pub verified_at: String,
    /// SHA-256 fingerprints of the pinned SSH host keys; empty for S3.
    #[serde(default)]
    pub host_keys: Vec<String>,
    /// The fingerprint of the recovery key the trial restore used. `None` for a destination that was
    /// tested before servers had one: it takes plain archives until it is tested again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_key: Option<String>,
}

pub fn is_credential_ref(s: &str) -> bool {
    let b = s.as_bytes();
    (1..=64).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b.iter().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'.' | b'-')
        })
}

fn is_host(s: &str) -> bool {
    (1..=253).contains(&s.len())
        && s.split('.').all(|label| {
            let b = label.as_bytes();
            (1..=63).contains(&b.len())
                && b[0].is_ascii_alphanumeric()
                && b[b.len() - 1].is_ascii_alphanumeric()
                && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'-')
        })
}

fn split_port(s: &str, default: u16) -> Option<(String, u16)> {
    match s.rsplit_once(':') {
        Some((host, port)) => {
            let port: u16 = port.parse().ok().filter(|p| *p > 0)?;
            Some((host.to_ascii_lowercase(), port))
        }
        None => Some((s.to_ascii_lowercase(), default)),
    }
}

/// Path segments of a prefix: plain names only, never `.`, `..` or empty.
fn segments(s: &str) -> Option<Vec<&str>> {
    let parts: Vec<&str> = s.split('/').filter(|p| !p.is_empty()).collect();
    let ok = !parts.is_empty()
        && parts.len() <= 16
        && parts.iter().all(|p| {
            p.len() <= 128
                && *p != "."
                && *p != ".."
                && p.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
        });
    ok.then_some(parts)
}

/// An SSH login name: lowercase, digits, `_`, `.` or `-`, starting with a letter or `_`.
fn ssh_user(dest: &BackupDestination) -> Result<String, &'static str> {
    dest.username
        .as_deref()
        .filter(|u| {
            let b = u.as_bytes();
            (1..=32).contains(&b.len())
                && (b[0].is_ascii_lowercase() || b[0] == b'_')
                && b.iter().all(|c| {
                    c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'.' | b'-')
                })
        })
        .map(str::to_owned)
        .ok_or("the SSH user name is invalid")
}

/// `host` or `host:port` of an `https://` endpoint without a path.
fn https_authority(dest: &BackupDestination) -> Result<String, &'static str> {
    let rest = dest
        .host
        .strip_prefix("https://")
        .map(|r| r.strip_suffix('/').unwrap_or(r))
        .ok_or("the endpoint must be an https:// address")?;
    let (host, port) = split_port(rest, 443).ok_or("the endpoint port is invalid")?;
    if !is_host(&host) {
        return Err("the endpoint must be https://host[:port] without a path");
    }
    Ok(if port == 443 {
        host
    } else {
        format!("{host}:{port}")
    })
}

/// A login name of an FTP or REST server.
fn login_user(dest: &BackupDestination) -> Option<String> {
    let user = dest.username.as_deref().filter(|u| {
        let b = u.as_bytes();
        (1..=128).contains(&b.len())
            && b[0].is_ascii_alphanumeric()
            && b.iter()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-' | b'@' | b'+'))
    });
    user.map(str::to_owned)
}

/// The remote base folder: absolute when the saved prefix starts with `/`.
fn remote_base(dest: &BackupDestination, prefix: &[&str]) -> String {
    let lead = if dest.path_prefix.starts_with('/') {
        "/"
    } else {
        ""
    };
    format!("{lead}{}", prefix.join("/"))
}

/// The transfer target, or the reason this record cannot be sent to.
pub fn transport(dest: &BackupDestination) -> Result<Transport, &'static str> {
    if dest
        .credential_ref
        .as_deref()
        .is_none_or(|r| !is_credential_ref(r))
    {
        return Err("choose a credential profile");
    }
    let prefix = segments(&dest.path_prefix).ok_or(
        "the folder must be 1 to 16 names of letters, digits, dots, dashes or underscores",
    )?;
    match dest.protocol.as_str() {
        "s3" | "backblaze" => {
            let authority = https_authority(dest)?;
            let bucket = dest.bucket_or_path.as_str();
            let b = bucket.as_bytes();
            if !(3..=63).contains(&b.len())
                || !b[0].is_ascii_alphanumeric()
                || !b[b.len() - 1].is_ascii_alphanumeric()
                || bucket.contains("..")
                || !b.iter().all(|c| {
                    c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'-')
                })
            {
                return Err("the bucket name is invalid");
            }
            let region = dest
                .region
                .as_deref()
                .filter(|r| {
                    (1..=32).contains(&r.len())
                        && r.bytes()
                            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
                })
                .ok_or("the region is invalid")?;
            Ok(Transport::S3 {
                authority,
                bucket: bucket.to_owned(),
                region: region.to_owned(),
                prefix: prefix.join("/"),
            })
        }
        "sftp" | "rsync" => {
            let scheme = if dest.protocol == "sftp" {
                "sftp://"
            } else {
                "ssh://"
            };
            let rest = dest.host.strip_prefix(scheme).unwrap_or(&dest.host);
            let (host, port) = split_port(rest, 22).ok_or("the endpoint port is invalid")?;
            if !is_host(&host) {
                return Err("the endpoint must be a host name or host[:port] with its scheme");
            }
            let user = ssh_user(dest)?;
            let base = remote_base(dest, &prefix);
            Ok(if dest.protocol == "sftp" {
                Transport::Sftp {
                    host,
                    port,
                    user,
                    base,
                }
            } else {
                Transport::Rsync {
                    host,
                    port,
                    user,
                    base,
                }
            })
        }
        "ftp" => {
            let (implicit_tls, rest) = match dest.host.strip_prefix("ftps://") {
                Some(rest) => (true, rest),
                None => (
                    false,
                    dest.host
                        .strip_prefix("ftp://")
                        .ok_or("the endpoint must be an ftps:// or ftp:// address")?,
                ),
            };
            let rest = rest.strip_suffix('/').unwrap_or(rest);
            let (host, port) = split_port(rest, if implicit_tls { 990 } else { 21 })
                .ok_or("the endpoint port is invalid")?;
            if !is_host(&host) {
                return Err("the endpoint must be ftps://host[:port] or ftp://host[:port]");
            }
            let user = login_user(dest).ok_or("the FTP user name is invalid")?;
            Ok(Transport::Ftp {
                implicit_tls,
                host,
                port,
                user,
                base: remote_base(dest, &prefix),
            })
        }
        "azure" => {
            if !dest.host.is_empty() {
                return Err("an Azure destination has no endpoint, only its storage account");
            }
            let account = dest.username.as_deref().filter(|a| {
                (3..=24).contains(&a.len())
                    && a.bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            });
            let container = dest.bucket_or_path.as_str();
            let b = container.as_bytes();
            if !(3..=63).contains(&b.len())
                || b[0] == b'-'
                || b[b.len() - 1] == b'-'
                || container.contains("--")
                || !b
                    .iter()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
            {
                return Err("the container name is invalid");
            }
            Ok(Transport::Azure {
                account: account
                    .ok_or("the storage account name is invalid")?
                    .to_owned(),
                container: container.to_owned(),
                prefix: prefix.join("/"),
            })
        }
        "google" => {
            if !dest.host.is_empty() {
                return Err("a Google Cloud destination has no endpoint, only its bucket");
            }
            let bucket = dest.bucket_or_path.as_str();
            let b = bucket.as_bytes();
            if !(3..=222).contains(&b.len())
                || !b[0].is_ascii_alphanumeric()
                || !b[b.len() - 1].is_ascii_alphanumeric()
                || bucket.contains("..")
                || !b.iter().all(|c| {
                    c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'.' | b'-' | b'_')
                })
            {
                return Err("the bucket name is invalid");
            }
            Ok(Transport::Google {
                bucket: bucket.to_owned(),
                prefix: prefix.join("/"),
            })
        }
        "rest" => Ok(Transport::Rest {
            authority: https_authority(dest)?,
            user: login_user(dest).ok_or("the REST server user name is invalid")?,
            prefix: prefix.join("/"),
        }),
        "local" => {
            if dest.credential_ref.as_deref() != Some(LOCAL_DISK_REF) || !dest.host.is_empty() {
                return Err(
                    "a local destination uses the built-in local-disk profile and no endpoint",
                );
            }
            let directory = format!("/{}", prefix.join("/"));
            if !dest.path_prefix.starts_with('/')
                || FORBIDDEN_LOCAL_TREES
                    .iter()
                    .any(|t| directory == *t || directory.starts_with(&format!("{t}/")))
            {
                return Err(
                    "the local directory must be absolute and outside system and panel folders",
                );
            }
            Ok(Transport::Local { directory })
        }
        _ => Err(
            "the destination kind must be s3, backblaze, azure, google, rest, sftp, rsync, ftp or local",
        ),
    }
}

/// Binds every field a transfer reads; any edit changes it.
pub fn target_digest(dest: &BackupDestination) -> String {
    let fields = serde_json::json!([
        dest.id,
        dest.protocol,
        dest.host,
        dest.bucket_or_path,
        dest.region,
        dest.path_prefix,
        dest.username,
        dest.credential_ref,
    ]);
    hex::encode(Sha256::digest(fields.to_string().as_bytes()))
}

/// Whether the proof still describes this destination as saved.
pub fn proof_current(dest: &BackupDestination, proof: Option<&DestinationProof>) -> bool {
    proof.is_some_and(|p| {
        p.target_digest == target_digest(dest)
            && dest.credential_ref.as_deref() == Some(p.credential_ref.as_str())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dest(protocol: &str, host: &str) -> BackupDestination {
        BackupDestination {
            id: "d1".into(),
            name: "Offsite".into(),
            protocol: protocol.into(),
            host: host.into(),
            bucket_or_path: "my-bucket".into(),
            enabled: true,
            retention_days: 30,
            updated_at: String::new(),
            region: Some("eu-central-1".into()),
            path_prefix: "/backups/daily/".into(),
            username: Some("backup".into()),
            credential_ref: Some("offsite".into()),
            created_at: String::new(),
        }
    }

    #[test]
    fn targets_are_parsed_strictly() {
        assert_eq!(
            transport(&dest("s3", "https://s3.eu-central-1.amazonaws.com")).unwrap(),
            Transport::S3 {
                authority: "s3.eu-central-1.amazonaws.com".into(),
                bucket: "my-bucket".into(),
                region: "eu-central-1".into(),
                prefix: "backups/daily".into(),
            }
        );
        assert_eq!(
            transport(&dest("sftp", "sftp://Backup.Example.test:2222")).unwrap(),
            Transport::Sftp {
                host: "backup.example.test".into(),
                port: 2222,
                user: "backup".into(),
                base: "/backups/daily".into(),
            }
        );
        for (protocol, host) in [
            ("s3", "http://s3.example.test"),
            ("s3", "https://s3.example.test/path"),
            ("s3", "https://user@s3.example.test"),
            ("sftp", "-oProxyCommand=x"),
            ("sftp", "host;rm"),
            ("ftp", "ftp.example.test"),
        ] {
            assert!(
                transport(&dest(protocol, host)).is_err(),
                "{protocol} {host}"
            );
        }
        let mut azure = dest("azure", "");
        assert_eq!(
            transport(&azure).unwrap(),
            Transport::Azure {
                account: "backup".into(),
                container: "my-bucket".into(),
                prefix: "backups/daily".into(),
            }
        );
        azure.username = Some("Not-An-Account".into());
        assert!(transport(&azure).is_err());
        azure.host = "https://example.test".into();
        assert!(transport(&azure).is_err());
        assert_eq!(
            transport(&dest("google", "")).unwrap(),
            Transport::Google {
                bucket: "my-bucket".into(),
                prefix: "backups/daily".into(),
            }
        );
        assert_eq!(
            transport(&dest("rest", "https://Backup.example.test:8000/")).unwrap(),
            Transport::Rest {
                authority: "backup.example.test:8000".into(),
                user: "backup".into(),
                prefix: "backups/daily".into(),
            }
        );
        // A login never travels without TLS.
        assert!(transport(&dest("rest", "http://backup.example.test:8000")).is_err());
        let mut bad = dest("sftp", "backup.example.test");
        bad.path_prefix = "/backups/../etc".into();
        assert!(transport(&bad).is_err());
        bad.path_prefix = "x\"y".into();
        assert!(transport(&bad).is_err());
    }

    #[test]
    fn rsync_ftp_and_local_targets_are_parsed_strictly() {
        assert_eq!(
            transport(&dest("rsync", "ssh://Backup.Example.test:2200")).unwrap(),
            Transport::Rsync {
                host: "backup.example.test".into(),
                port: 2200,
                user: "backup".into(),
                base: "/backups/daily".into(),
            }
        );
        let mut relative = dest("rsync", "backup.example.test");
        relative.path_prefix = "srv/archives".into();
        assert_eq!(
            transport(&relative).unwrap(),
            Transport::Rsync {
                host: "backup.example.test".into(),
                port: 22,
                user: "backup".into(),
                base: "srv/archives".into(),
            }
        );
        assert_eq!(
            transport(&dest("ftp", "ftps://ftp.example.test")).unwrap(),
            Transport::Ftp {
                implicit_tls: true,
                host: "ftp.example.test".into(),
                port: 990,
                user: "backup".into(),
                base: "/backups/daily".into(),
            }
        );
        assert_eq!(
            transport(&dest("ftp", "ftp://ftp.example.test:2121/")).unwrap(),
            Transport::Ftp {
                implicit_tls: false,
                host: "ftp.example.test".into(),
                port: 2121,
                user: "backup".into(),
                base: "/backups/daily".into(),
            }
        );
        let mut local = dest("local", "");
        local.credential_ref = Some(LOCAL_DISK_REF.into());
        local.path_prefix = "/mnt/backup-disk/xpanel".into();
        assert_eq!(
            transport(&local).unwrap(),
            Transport::Local {
                directory: "/mnt/backup-disk/xpanel".into()
            }
        );
        for (protocol, host) in [
            ("rsync", "rsync://backup.example.test"),
            ("rsync", "sftp://backup.example.test"),
            ("rsync", "-oProxyCommand=x"),
            ("rsync", "ssh://user@backup.example.test"),
            ("ftp", "ftp.example.test"),
            ("ftp", "https://ftp.example.test"),
            ("ftp", "ftp://user:pw@ftp.example.test"),
            ("ftp", "ftps://ftp.example.test/path"),
            ("ftp", "ftps://ftp.example.test:0"),
        ] {
            assert!(
                transport(&dest(protocol, host)).is_err(),
                "{protocol} {host}"
            );
        }
        let mut bad_user = dest("ftp", "ftps://ftp.example.test");
        for user in ["", "a:b", "-x", "a b", "a\"b"] {
            bad_user.username = Some(user.into());
            assert!(transport(&bad_user).is_err(), "{user}");
        }
        bad_user.username = None;
        assert!(transport(&bad_user).is_err());
        let mut bad_ssh = dest("rsync", "backup.example.test");
        bad_ssh.username = Some("Root".into());
        assert!(transport(&bad_ssh).is_err());
        // Local: the built-in profile only, no endpoint, an absolute directory outside
        // system and panel trees.
        for (prefix, credential, host) in [
            ("mnt/backup-disk", LOCAL_DISK_REF, ""),
            ("/mnt/../etc", LOCAL_DISK_REF, ""),
            ("/etc", LOCAL_DISK_REF, ""),
            ("/var/lib/xpanel/backups", LOCAL_DISK_REF, ""),
            ("/home/alice", LOCAL_DISK_REF, ""),
            ("/tmp/x", LOCAL_DISK_REF, ""),
            ("/proc", LOCAL_DISK_REF, ""),
            ("/mnt/backup-disk", "offsite", ""),
            ("/mnt/backup-disk", LOCAL_DISK_REF, "/mnt/backup-disk"),
        ] {
            let mut d = dest("local", host);
            d.path_prefix = prefix.into();
            d.credential_ref = Some(credential.into());
            assert!(transport(&d).is_err(), "{prefix} {credential} {host}");
        }
        // A tree name is matched as a whole path, not as a string prefix.
        let mut d = dest("local", "");
        d.credential_ref = Some(LOCAL_DISK_REF.into());
        d.path_prefix = "/homebackup".into();
        assert!(transport(&d).is_ok());
    }

    #[test]
    fn an_edit_makes_the_proof_stale() {
        let d = dest("s3", "https://s3.example.test");
        let proof = DestinationProof {
            target_digest: target_digest(&d),
            credential_ref: "offsite".into(),
            credential_revision: "r".into(),
            verified_at: String::new(),
            host_keys: vec![],
            recovery_key: None,
        };
        assert!(proof_current(&d, Some(&proof)));
        let mut edited = d.clone();
        edited.path_prefix = "other".into();
        assert!(!proof_current(&edited, Some(&proof)));
        // Enabling or renaming is not a target change.
        let mut renamed = d;
        renamed.name = "New name".into();
        renamed.enabled = false;
        assert!(proof_current(&renamed, Some(&proof)));
    }
}
