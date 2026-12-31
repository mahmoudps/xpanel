//! OpenDKIM signing material: one 2048-bit RSA key per mail domain, the KeyTable and
//! SigningTable that name them, and the managed block of `/etc/opendkim.conf`. Postfix hands
//! every message (SMTP and local submission, webmail included) to the OpenDKIM milter, which
//! signs with these keys. `signing.json` holds only the public half; private keys are 0600 and
//! owned by opendkim, and never leave the host.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result};

use crate::crypto_util::sha256_hex;
use crate::error::xpanel_err;
use crate::executor::{HostAction, LinuxHostExecutor};
use crate::ports::is_valid_domain_name;

pub const SIGNING_PATH: &str = "/etc/opendkim/signing.json";
const DIR: &str = "/etc/opendkim";
const KEYS: &str = "/etc/opendkim/keys";
const CONF: &str = "/etc/opendkim.conf";
const SOCKET_DIR: &str = "/var/spool/postfix/opendkim";
const OPENDKIM: &str = "/usr/sbin/opendkim";
const OPENSSL: &str = "/usr/bin/openssl";
const UNIT: &str = "opendkim.service";

/// Selector of a newly signed domain; a domain with a key keeps its own selector.
pub fn selector_for(now: time::OffsetDateTime) -> String {
    format!("xp{}{:02}", now.year(), u8::from(now.month()))
}

fn valid_selector(s: &str) -> bool {
    (1..=63).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub fn key_path(domain: &str, selector: &str) -> String {
    format!("{KEYS}/{domain}/{selector}.private")
}

/// The smallest RSA key mail is signed with here; receivers may refuse a shorter one.
const MIN_KEY_BITS: u32 = 2048;

/// Whether `private` is an RSA key too short to sign with, which [`offer_moved_key`] leaves out.
pub fn is_short_key(private: &str) -> bool {
    crate::ssl_store::parse_key(private).is_ok_and(|key| key.rsa && key.bits < MIN_KEY_BITS)
}

/// A key moved from another server waits here until [`ensure_signing`], the only writer of the
/// signing tables, takes it in place of the domain's current key.
fn moved_path(domain: &str) -> String {
    format!("{KEYS}/{domain}/moved.json")
}

/// Leaves `private` for `domain` to sign under `selector` once OpenDKIM next reconciles. Returns
/// false, and leaves nothing, when OpenDKIM is not installed or the key is not an RSA key of at
/// least 2048 bits.
pub async fn offer_moved_key(
    executor: &LinuxHostExecutor,
    domain: &str,
    selector: &str,
    private: &str,
) -> Result<bool> {
    let domain = is_valid_domain_name(domain)?;
    if !Path::new(OPENDKIM).exists()
        || !valid_selector(selector)
        || public_pem(executor, private).await.is_none()
    {
        return Ok(false);
    }
    // the same folders, modes and groups as ensure_signing
    for (path, mode, group) in [
        (DIR.to_owned(), 0o755, "root"),
        (KEYS.to_owned(), 0o750, "opendkim"),
        (format!("{KEYS}/{domain}"), 0o750, "opendkim"),
    ] {
        executor
            .run_action(&HostAction::EnsureDir {
                path,
                mode,
                owner: "root".to_string(),
                group: group.to_string(),
            })
            .await?;
    }
    let body = json!({ "selector": selector, "privateKeyPem": private }).to_string();
    executor
        .write_file(&moved_path(&domain), &body, 0o600, "root", "root")
        .await?;
    Ok(true)
}

/// The DKIM TXT value of a public key PEM.
pub fn dns_txt(public_pem: &str) -> String {
    let body: String = public_pem
        .lines()
        .filter(|l| !l.starts_with("-----"))
        .collect();
    format!("v=DKIM1; k=rsa; p={body}")
}

/// The public half of a private key PEM, when it is an RSA key of at least 2048 bits.
async fn public_pem(executor: &LinuxHostExecutor, private: &str) -> Option<String> {
    let argv: Vec<String> = [OPENSSL, "pkey", "-pubout", "-text_pub"]
        .map(str::to_owned)
        .to_vec();
    let out = executor
        .run_command_input(&argv, None, Some(private.as_bytes()))
        .await
        .ok()
        .filter(|r| r.ok)?;
    parse_public(&out.stdout)
}

/// `openssl pkey -pubout -text_pub` output: the PEM, then `Public-Key: (N bit)` and the RSA
/// modulus.
fn parse_public(stdout: &str) -> Option<String> {
    let end = "-----END PUBLIC KEY-----";
    let block = &stdout[stdout.find("-----BEGIN PUBLIC KEY-----")?..];
    let block = &block[..block.find(end)? + end.len()];
    (crate::ssl_store::key_bits(stdout)? >= MIN_KEY_BITS && stdout.contains("\nModulus:"))
        .then(|| format!("{block}\n"))
}

async fn generate_key(executor: &LinuxHostExecutor) -> Result<String> {
    let argv: Vec<String> = [
        OPENSSL,
        "genpkey",
        "-algorithm",
        "RSA",
        "-pkeyopt",
        "rsa_keygen_bits:2048",
    ]
    .map(str::to_owned)
    .to_vec();
    match executor.run_command(&argv).await {
        Ok(r) if r.ok && r.stdout.contains("BEGIN PRIVATE KEY") => Ok(r.stdout),
        _ => Err(xpanel_err(
            ErrorCode::PreconditionFailed,
            "openssl did not produce a DKIM key",
        )),
    }
}

pub(crate) fn parse_signing(raw: Option<&str>) -> BTreeMap<String, Value> {
    raw.and_then(|r| serde_json::from_str::<Value>(r).ok())
        .and_then(|v| v["domains"].as_object().cloned())
        .map(|m| m.into_iter().collect())
        .unwrap_or_default()
}

/// The managed tables, by path, for the signed domains.
pub fn tables(signing: &BTreeMap<String, Value>) -> Vec<(String, String)> {
    let mut keys = vec!["# Managed by xPanel: OpenDKIM KeyTable".to_string()];
    let mut signs = vec!["# Managed by xPanel: OpenDKIM SigningTable".to_string()];
    for (domain, row) in signing {
        let selector = row["selector"].as_str().unwrap_or_default();
        let name = format!("{selector}._domainkey.{domain}");
        keys.push(format!(
            "{name} {domain}:{selector}:{}",
            key_path(domain, selector)
        ));
        signs.push(format!("*@{domain} {name}"));
    }
    let trusted = [
        "# Managed by xPanel: OpenDKIM TrustedHosts",
        "127.0.0.1",
        "::1",
        "localhost",
    ];
    vec![
        (format!("{DIR}/KeyTable"), format!("{}\n", keys.join("\n"))),
        (
            format!("{DIR}/SigningTable"),
            format!("{}\n", signs.join("\n")),
        ),
        (
            format!("{DIR}/TrustedHosts"),
            format!("{}\n", trusted.join("\n")),
        ),
    ]
}

/// The managed block of `/etc/opendkim.conf`: sign and verify on the Postfix chroot socket.
pub fn conf_block() -> String {
    [
        "Mode sv".to_string(),
        "Canonicalization relaxed/relaxed".to_string(),
        "UMask 002".to_string(),
        "UserID opendkim:opendkim".to_string(),
        format!("Socket local:{}", crate::host_info::OPENDKIM_SOCKET_PATH),
        format!("KeyTable refile:{DIR}/KeyTable"),
        format!("SigningTable refile:{DIR}/SigningTable"),
        format!("ExternalIgnoreList refile:{DIR}/TrustedHosts"),
        format!("InternalHosts refile:{DIR}/TrustedHosts"),
    ]
    .join("\n")
}

/// The last `Socket` the configuration names outside comments.
fn socket_of(conf: &str) -> Option<&str> {
    conf.lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.strip_prefix("Socket"))
        .filter(|rest| rest.starts_with(char::is_whitespace))
        .map(str::trim)
        .next_back()
}

async fn write_if_changed(
    executor: &LinuxHostExecutor,
    path: &str,
    content: &str,
    mode: u32,
    group: &str,
) -> Result<bool> {
    if executor.read_file(path).await?.as_deref() == Some(content) {
        return Ok(false);
    }
    executor
        .write_file(path, content, mode, "root", group)
        .await?;
    Ok(true)
}

/// Whether this host has what signs a message.
pub fn can_sign() -> bool {
    Path::new(OPENDKIM).exists() && Path::new(OPENSSL).exists()
}

/// Gives every mail domain a signing key and the tables and configuration OpenDKIM reads.
/// A host without OpenDKIM or openssl has nothing to sign with and is left alone.
pub async fn ensure_signing(executor: &LinuxHostExecutor, domains: &[String]) -> Result<()> {
    if !can_sign() {
        return Ok(());
    }
    let previous = parse_signing(executor.read_file(SIGNING_PATH).await?.as_deref());
    let mut wanted: Vec<String> = domains
        .iter()
        .filter_map(|d| is_valid_domain_name(d).ok())
        .collect();
    wanted.sort();
    wanted.dedup();
    let dir = |path: &str, mode: u32, owner: &str, group: &str| HostAction::EnsureDir {
        path: path.to_string(),
        mode,
        owner: owner.to_string(),
        group: group.to_string(),
    };
    let mut dirs = vec![
        dir(DIR, 0o755, "root", "root"),
        dir(KEYS, 0o750, "root", "opendkim"),
        dir(SOCKET_DIR, 0o750, "opendkim", "postfix"),
    ];
    dirs.extend(
        wanted
            .iter()
            .map(|d| dir(&format!("{KEYS}/{d}"), 0o750, "root", "opendkim")),
    );
    for action in &dirs {
        executor.run_action(action).await?;
    }

    let mut changed = false;
    let mut signing = BTreeMap::new();
    let mut adopted: BTreeMap<String, Value> = BTreeMap::new();
    for domain in &wanted {
        let mut kept = previous.get(domain);
        let moved = moved_path(domain);
        if let Some(m) = executor
            .read_file(&moved)
            .await?
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        {
            let selector = m["selector"].as_str().filter(|s| valid_selector(s));
            let private = m["privateKeyPem"].as_str();
            if let (Some(selector), Some(private)) = (selector, private)
                && public_pem(executor, private).await.is_some()
            {
                executor
                    .write_file(
                        &key_path(domain, selector),
                        private,
                        0o600,
                        "opendkim",
                        "opendkim",
                    )
                    .await?;
                adopted.insert(domain.clone(), json!({ "selector": selector }));
                kept = adopted.get(domain);
                changed = true;
            }
            executor
                .run_action(&HostAction::RemovePath { path: moved })
                .await?;
        }
        let selector = kept
            .and_then(|k| k["selector"].as_str())
            .filter(|s| valid_selector(s))
            .map(str::to_owned)
            .unwrap_or_else(|| selector_for(time::OffsetDateTime::now_utc()));
        let path = key_path(domain, &selector);
        let on_disk = executor.read_file(&path).await?;
        let mut key_sha = on_disk.as_deref().map(|k| sha256_hex(k.as_bytes()));
        // an unchanged key keeps its public half without another openssl run
        let public = match (&on_disk, kept) {
            (Some(_), Some(k)) if k["keySha256"].as_str() == key_sha.as_deref() => {
                k["publicKeyPem"].as_str().map(str::to_owned)
            }
            (Some(private), _) => public_pem(executor, private).await,
            (None, _) => None,
        };
        let public = match public {
            Some(p) => p,
            None => {
                let private = generate_key(executor).await?;
                let p = public_pem(executor, &private).await.ok_or_else(|| {
                    xpanel_err(
                        ErrorCode::PreconditionFailed,
                        "openssl could not read the new DKIM key",
                    )
                })?;
                executor
                    .write_file(&path, &private, 0o600, "opendkim", "opendkim")
                    .await?;
                key_sha = Some(sha256_hex(private.as_bytes()));
                changed = true;
                p
            }
        };
        signing.insert(
            domain.clone(),
            json!({ "selector": selector, "publicKeyPem": public, "dnsTxt": dns_txt(&public), "keySha256": key_sha }),
        );
    }
    let signing_text = format!(
        "{}\n",
        serde_json::to_string_pretty(&json!({ "domains": signing })).unwrap_or_default()
    );
    changed |= write_if_changed(executor, SIGNING_PATH, &signing_text, 0o644, "root").await?;
    for (path, content) in tables(&signing) {
        changed |= write_if_changed(executor, &path, &content, 0o640, "opendkim").await?;
    }
    let existing = executor.read_file(CONF).await?.unwrap_or_default();
    let next = xpanel_os::mail::replace_managed_block(&existing, &conf_block());
    let socket_changed =
        socket_of(&existing) != Some(&format!("local:{}", crate::host_info::OPENDKIM_SOCKET_PATH));
    let conf_written = next != existing;
    if conf_written {
        if !existing.is_empty() {
            let stamp = time::OffsetDateTime::now_utc().unix_timestamp();
            executor
                .write_file(
                    &format!("{CONF}.bak.{stamp}"),
                    &existing,
                    0o644,
                    "root",
                    "root",
                )
                .await?;
        }
        executor
            .write_file(CONF, &next, 0o644, "root", "root")
            .await?;
    }
    // the postfix account is absent on a host that has not installed mail
    let _ = executor
        .run_command(&[
            "/usr/sbin/usermod".into(),
            "-a".into(),
            "-G".into(),
            "opendkim".into(),
            "postfix".into(),
        ])
        .await;
    let verb = if conf_written && socket_changed {
        Some("restart")
    } else if changed || conf_written {
        // One that is stopped cannot be reloaded, and would sign nothing.
        Some("reload-or-restart")
    } else {
        None
    };
    if let Some(verb) = verb {
        // milter_default_action stays accept, so an OpenDKIM that does not start delays nothing
        let _ = executor
            .run_action(&HostAction::Systemd {
                verb: verb.to_string(),
                unit: UNIT.to_string(),
            })
            .await;
    }
    Ok(())
}

/// Removes the keys of `gone`, the domains of a removed account, but those `held` still sends mail
/// for. The tables stop naming them first: OpenDKIM reads every key they name.
pub async fn forget_domains(
    executor: &LinuxHostExecutor,
    gone: &[&str],
    held: &[String],
) -> Result<()> {
    let folders = left_keys(Path::new(KEYS), gone, held);
    if folders.is_empty() {
        return Ok(());
    }
    ensure_signing(executor, held).await?;
    for folder in folders {
        executor.remove_path(&folder).await?;
    }
    Ok(())
}

/// The folders below `keys` that `gone` has and `held` does not name.
fn left_keys(keys: &Path, gone: &[&str], held: &[String]) -> Vec<String> {
    gone.iter()
        .filter_map(|d| is_valid_domain_name(d).ok())
        .filter(|d| !held.contains(d))
        .map(|d| keys.join(d))
        .filter(|folder| folder.is_dir())
        .map(|folder| folder.to_string_lossy().into_owned())
        .collect()
}

/// The public key and selector of a domain, only when the private key on disk still matches it.
pub async fn read_public_material(
    executor: &LinuxHostExecutor,
    raw_domain: &str,
) -> Result<Option<Value>> {
    let domain = is_valid_domain_name(raw_domain)?;
    let signing = parse_signing(executor.read_file(SIGNING_PATH).await?.as_deref());
    let Some(row) = signing.get(&domain) else {
        return Ok(None);
    };
    let (Some(selector), Some(stored)) = (row["selector"].as_str(), row["publicKeyPem"].as_str())
    else {
        return Ok(None);
    };
    if !valid_selector(selector) || stored.contains("PRIVATE KEY") {
        return Ok(None);
    }
    let Some(private) = executor.read_file(&key_path(&domain, selector)).await? else {
        return Ok(None);
    };
    match public_pem(executor, &private).await {
        Some(actual) if actual.trim() == stored.trim() => Ok(Some(json!({
            "selector": selector,
            "publicKeyPem": actual,
        }))),
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_removed_account_leaves_no_key_but_those_of_a_domain_still_held() {
        let keys = crate::test_dir::TestDir::new("xpanel-dkim");
        for domain in ["gone.test", "held.test", "other.test"] {
            std::fs::create_dir(keys.join(domain)).unwrap();
        }
        let gone = [
            "gone.test",
            "held.test",
            "never-signed.test",
            "..",
            "*.gone.test",
        ];
        let held = ["held.test".to_owned(), "other.test".to_owned()];
        assert_eq!(
            left_keys(&keys, &gone, &held),
            [keys.join("gone.test").to_string_lossy()]
        );
    }

    #[test]
    fn selectors_follow_the_month_and_reject_other_text() {
        let at = time::macros::datetime!(2026-03-05 10:00 UTC);
        assert_eq!(selector_for(at), "xp202603");
        assert!(valid_selector("xp202603"));
        assert!(!valid_selector("../x"));
        assert!(!valid_selector(""));
    }

    #[test]
    fn tables_name_each_domain_key_and_signer() {
        let signing = BTreeMap::from([(
            "example.test".to_string(),
            json!({ "selector": "xp202603", "publicKeyPem": "", "dnsTxt": "" }),
        )]);
        let t = tables(&signing);
        assert_eq!(t[0].0, "/etc/opendkim/KeyTable");
        assert!(t[0].1.contains(
            "xp202603._domainkey.example.test example.test:xp202603:/etc/opendkim/keys/example.test/xp202603.private\n"
        ));
        assert!(
            t[1].1
                .contains("*@example.test xp202603._domainkey.example.test\n")
        );
        assert!(t[2].1.contains("127.0.0.1\n"));
        assert!(conf_block().contains(
            "Socket local:/var/spool/postfix/opendkim/opendkim.sock\nKeyTable refile:/etc/opendkim/KeyTable"
        ));
    }

    #[test]
    fn the_configured_socket_is_read_outside_comments() {
        let conf = "# Socket inet:8891\nSocket\tlocal:/run/opendkim/opendkim.sock\n";
        assert_eq!(socket_of(conf), Some("local:/run/opendkim/opendkim.sock"));
        assert_eq!(socket_of("SocketX y\n"), None);
    }

    #[tokio::test]
    async fn generated_keys_are_rsa_2048_and_their_public_half_is_published() {
        if !Path::new(OPENSSL).exists() {
            return xpanel_core::testing::skip("openssl is not installed");
        }
        let executor = LinuxHostExecutor::default();
        let private = generate_key(&executor).await.unwrap();
        let public = public_pem(&executor, &private).await.unwrap();
        assert!(public.starts_with("-----BEGIN PUBLIC KEY-----\n"));
        assert!(!public.contains("PRIVATE"));
        let txt = dns_txt(&public);
        assert!(
            txt.starts_with("v=DKIM1; k=rsa; p=MII") && txt.len() > 380,
            "{txt}"
        );
        assert!(public_pem(&executor, "not a key").await.is_none());
        let small = executor
            .run_command(&[
                OPENSSL.into(),
                "genpkey".into(),
                "-algorithm".into(),
                "RSA".into(),
                "-pkeyopt".into(),
                "rsa_keygen_bits:1024".into(),
            ])
            .await
            .unwrap();
        assert!(public_pem(&executor, &small.stdout).await.is_none());
        assert!(is_short_key(&small.stdout));
        assert!(!is_short_key(&private) && !is_short_key("not a key"));
    }
}
