//! Encryption (GnuPG keys): one OpenPGP keyring per account in `~/.gnupg`. Every gpg run is the
//! account's own process (`runuser -u <account>`) with `--homedir ~/.gnupg --batch`; passphrases
//! and key blocks go on stdin, never in argv, and only gpg's machine status lines are read from
//! its diagnostics. A key's identities must be the account's own mailboxes. Every change is
//! checked against the keyring revision first and verified by reading the keyring back.

use std::future::Future;

use serde::Serialize;
use serde_json::{Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::crypto_util::sha256_hex;
use crate::error::xpanel_err;

pub const GPG: &str = "/usr/bin/gpg";
pub const MAX_KEYS: usize = 100;
pub const MAX_ARMOR_BYTES: usize = 256 * 1024;
pub const MAX_OUTPUT_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Version,
    Public,
    Secret,
    /// Lists the keys of a key block on stdin without importing them.
    Inspect,
    Import,
    Generate {
        uid: String,
        algorithm: String,
        days: u32,
    },
    Subkey {
        fingerprint: String,
        algorithm: String,
        days: u32,
    },
    Export {
        fingerprint: String,
    },
    Delete {
        fingerprint: String,
    },
}

/// One gpg run: whether it exited 0, its stdout and the retained `[GNUPG:]` status lines.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Output {
    pub ok: bool,
    pub stdout: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Key {
    pub fingerprint: String,
    pub uids: Vec<String>,
    pub algorithm: String,
    pub bits: u32,
    pub created: String,
    pub expires: Option<String>,
    pub has_secret: bool,
    pub encryption: bool,
}

fn unchanged(code: ErrorCode, message: &str) -> XpanelError {
    let mut e = xpanel_err(code, message);
    e.detail.insert("stateChanged".to_owned(), json!(false));
    e
}

fn invalid() -> XpanelError {
    unchanged(ErrorCode::Validation, "invalid OpenPGP request")
}

fn unreadable() -> XpanelError {
    unchanged(
        ErrorCode::PreconditionFailed,
        "the OpenPGP keyring could not be read completely",
    )
}

fn uncertain() -> XpanelError {
    let mut e = xpanel_err(
        ErrorCode::ServiceUnavailable,
        "the OpenPGP change could not be verified; read the keyring before retrying",
    );
    e.detail.insert("stateChanged".to_owned(), json!(true));
    e.detail
        .insert("verificationRequired".to_owned(), json!(true));
    e
}

pub fn is_fingerprint(s: &str) -> bool {
    matches!(s.len(), 40 | 64)
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b))
}

fn is_hex_64(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `Name <local@domain>` with a lowercase address and no control or bidi characters.
pub fn is_uid(s: &str) -> bool {
    let Some((name, rest)) = s.split_once(" <") else {
        return false;
    };
    let Some(address) = rest.strip_suffix('>') else {
        return false;
    };
    let Some((local, domain)) = address.split_once('@') else {
        return false;
    };
    let name_ok = (1..=100).contains(&name.chars().count())
        && !name.chars().any(|c| {
            c.is_control()
                || matches!(c, '<' | '>' | '\u{7f}'..='\u{9f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        });
    let local_ok = (1..=64).contains(&local.len())
        && local.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || b".!#$%&'*+/=?^_`{|}~-".contains(&b)
        });
    let domain_ok = (1..=253).contains(&domain.len())
        && domain
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b".-".contains(&b));
    s.len() <= 320 && name_ok && local_ok && domain_ok
}

/// An ASCII-armored key block; returns it normalized and whether it holds a private key.
pub fn validate_armor(input: &str, public_only: bool) -> Result<(String, bool)> {
    if input.len() > MAX_ARMOR_BYTES
        || input
            .bytes()
            .any(|b| !(b == b'\t' || b == b'\n' || b == b'\r' || (0x20..0x7f).contains(&b)))
    {
        return Err(invalid());
    }
    let armor = format!("{}\n", input.replace("\r\n", "\n").trim());
    let lines: Vec<&str> = armor.lines().collect();
    let kind = match lines.first() {
        Some(&"-----BEGIN PGP PUBLIC KEY BLOCK-----") => "PUBLIC",
        Some(&"-----BEGIN PGP PRIVATE KEY BLOCK-----") => "PRIVATE",
        _ => return Err(invalid()),
    };
    if lines.last() != Some(&format!("-----END PGP {kind} KEY BLOCK-----").as_str())
        || (public_only && kind != "PUBLIC")
    {
        return Err(invalid());
    }
    let inner = &lines[1..lines.len() - 1];
    let headers = inner
        .iter()
        .take_while(|l| l.starts_with("Version: ") || l.starts_with("Comment: "))
        .count();
    let base64 = |l: &str| {
        let body = l.trim_end_matches('=');
        (1..=76).contains(&l.len())
            && l.len() - body.len() <= 2
            && !body.is_empty()
            && body
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
    };
    let body = &inner[headers..];
    let checksum = body.last().is_some_and(|l| {
        l.len() == 5
            && l.starts_with('=')
            && l[1..]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
    });
    let data = &body[..body.len().saturating_sub(usize::from(checksum))];
    let ok = inner[..headers].iter().all(|l| l.len() <= 209)
        && body.first() == Some(&"")
        && data.len() > 1
        && data[1..].iter().all(|l| base64(l));
    if !ok {
        return Err(invalid());
    }
    Ok((armor, kind == "PRIVATE"))
}

/// gpg(1) argv for one keyring operation. `--no-options` comes first; the passphrase of a
/// generate or subkey run is the single line gpg reads from stdin (`--passphrase-fd 0`).
pub fn argv(home: &str, command: &Command) -> Result<Vec<String>> {
    let mut v: Vec<String> = [
        GPG,
        "--no-options",
        "--homedir",
        &format!("{home}/.gnupg"),
        "--batch",
        "--no-tty",
        "--no-auto-key-retrieve",
        "--no-auto-check-trustdb",
    ]
    .map(str::to_owned)
    .to_vec();
    let add = |v: &mut Vec<String>, items: &[&str]| v.extend(items.iter().map(|s| (*s).to_owned()));
    let listing = [
        "--with-colons",
        "--fixed-list-mode",
        "--with-fingerprint",
        "--with-fingerprint",
    ];
    let secret = [
        "--status-fd",
        "2",
        "--pinentry-mode",
        "loopback",
        "--passphrase-fd",
        "0",
    ];
    let checked = |fpr: &str| {
        if is_fingerprint(fpr) {
            Ok(fpr.to_owned())
        } else {
            Err(invalid())
        }
    };
    let algorithm = |a: &str, days: u32| {
        if matches!(a, "ed25519" | "rsa3072") && (1..=3650).contains(&days) {
            Ok(format!("{days}d"))
        } else {
            Err(invalid())
        }
    };
    match command {
        Command::Version => add(&mut v, &["--version"]),
        Command::Public => {
            add(&mut v, &listing);
            add(&mut v, &["--list-keys"]);
        }
        Command::Secret => {
            add(&mut v, &listing);
            add(&mut v, &["--list-secret-keys"]);
        }
        Command::Inspect => add(
            &mut v,
            &[
                "--with-colons",
                "--with-fingerprint",
                "--with-fingerprint",
                "--import-options",
                "show-only",
                "--dry-run",
                "--import",
            ],
        ),
        Command::Import => add(&mut v, &["--status-fd", "2", "--import"]),
        Command::Export { fingerprint } => {
            let f = checked(fingerprint)?;
            add(&mut v, &["--armor", "--export", &f]);
        }
        Command::Delete { fingerprint } => {
            let f = checked(fingerprint)?;
            add(
                &mut v,
                &[
                    "--status-fd",
                    "2",
                    "--yes",
                    "--delete-secret-and-public-key",
                    &f,
                ],
            );
        }
        Command::Generate {
            uid,
            algorithm: a,
            days,
        } => {
            let expiry = algorithm(a, *days)?;
            if !is_uid(uid) {
                return Err(invalid());
            }
            add(&mut v, &secret);
            add(
                &mut v,
                &["--quick-generate-key", uid, a, "cert,sign", &expiry],
            );
        }
        Command::Subkey {
            fingerprint,
            algorithm: a,
            days,
        } => {
            let expiry = algorithm(a, *days)?;
            let f = checked(fingerprint)?;
            let sub = if a == "ed25519" { "cv25519" } else { "rsa3072" };
            add(&mut v, &secret);
            add(&mut v, &["--quick-add-key", &f, sub, "encr", &expiry]);
        }
    }
    Ok(v)
}

/// Only these status records are kept from gpg's diagnostics; nothing else (key material,
/// passphrase prompts, paths) ever leaves the run.
pub fn status_lines(stderr: &str) -> String {
    stderr
        .lines()
        .filter(|l| {
            let Some(rest) = l.strip_prefix("[GNUPG:] ") else {
                return false;
            };
            let words: Vec<&str> = rest.split(' ').collect();
            match words.as_slice() {
                ["KEY_CREATED", kind, fpr] => {
                    matches!(*kind, "B" | "P" | "S") && is_fingerprint(fpr)
                }
                ["IMPORT_OK", n, fpr] => {
                    n.bytes().all(|b| b.is_ascii_digit()) && is_fingerprint(fpr)
                }
                _ => false,
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn timestamp(raw: &str, optional: bool) -> Result<Option<String>> {
    if optional && (raw.is_empty() || raw == "0") {
        return Ok(None);
    }
    let secs: i64 = raw
        .parse()
        .ok()
        .filter(|s| *s > 0 && *s <= 253_402_300_799 && !raw.starts_with('0'))
        .ok_or_else(unreadable)?;
    let at = time::OffsetDateTime::from_unix_timestamp(secs).map_err(|_| unreadable())?;
    at.format(&time::format_description::well_known::Rfc3339)
        .map(Some)
        .map_err(|_| unreadable())
}

/// A colon-listing user id: `\xHH` escapes decoded, then UTF-8 without control or bidi characters.
fn uid_text(raw: &str) -> Result<String> {
    let mut bytes = Vec::with_capacity(raw.len());
    let raw = raw.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'\\' {
            let hex = raw
                .get(i + 1..i + 4)
                .filter(|h| h[0] == b'x')
                .and_then(|h| std::str::from_utf8(&h[1..]).ok())
                .and_then(|h| u8::from_str_radix(h, 16).ok())
                .ok_or_else(unreadable)?;
            bytes.push(hex);
            i += 4;
        } else {
            bytes.push(raw[i]);
            i += 1;
        }
    }
    let text = String::from_utf8(bytes).map_err(|_| unreadable())?;
    let bad = text.chars().any(|c| {
        c.is_control()
            || matches!(c, '\u{7f}'..='\u{9f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    });
    if text.is_empty() || text.chars().count() > 512 || bad {
        return Err(unreadable());
    }
    Ok(text)
}

fn algorithm_name(code: &str) -> Option<&'static str> {
    Some(match code {
        "1" | "2" | "3" => "RSA",
        "16" => "ElGamal",
        "17" => "DSA",
        "18" => "ECDH",
        "19" => "ECDSA",
        "22" | "27" => "Ed25519",
        "25" => "X25519",
        _ => return None,
    })
}

fn key_id(s: &str) -> bool {
    s.len() == 16
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b))
}

fn small_number(s: &str, max_len: usize) -> bool {
    (1..=max_len).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
}

/// GnuPG `doc/DETAILS` colon records: type, validity, bits, algorithm, key id, creation,
/// expiry, ..., user id or fingerprint in field 10, capabilities in field 12, the secret-key
/// token in field 15. Any unexpected record makes the whole listing unreadable.
pub fn parse_keys(stdout: &str) -> Result<Vec<Key>> {
    if stdout.len() > MAX_OUTPUT_BYTES || (!stdout.is_empty() && !stdout.ends_with('\n')) {
        return Err(unreadable());
    }
    #[derive(PartialEq)]
    enum Pending {
        None,
        Primary,
        Subkey,
    }
    let mut keys: Vec<Key> = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut pending = Pending::None;
    let mut pending_id = String::new();
    for line in stdout.lines().filter(|l| !l.is_empty()) {
        if line.len() > 8192 || line.bytes().any(|b| (b < 0x20 && b != b'\t') || b == 0x7f) {
            return Err(unreadable());
        }
        let f: Vec<&str> = line.split(':').collect();
        let field = |i: usize| f.get(i).copied().unwrap_or("");
        match f[0] {
            "tru" => continue,
            _ if f.len() < 10 => return Err(unreadable()),
            "pub" | "sec" => {
                let previous_incomplete = keys
                    .last()
                    .is_some_and(|k| k.fingerprint.is_empty() || k.uids.is_empty());
                if pending != Pending::None
                    || previous_incomplete
                    || keys.len() >= MAX_KEYS
                    || !small_number(field(2), 5)
                    || !small_number(field(3), 3)
                    || !key_id(field(4))
                {
                    return Err(unreadable());
                }
                let algorithm = algorithm_name(field(3)).ok_or_else(unreadable)?;
                let bits: u32 = field(2).parse().map_err(|_| unreadable())?;
                if bits == 0 || bits > 65_536 {
                    return Err(unreadable());
                }
                keys.push(Key {
                    fingerprint: String::new(),
                    uids: Vec::new(),
                    algorithm: algorithm.to_owned(),
                    bits,
                    created: timestamp(field(5), false)?.unwrap_or_default(),
                    expires: timestamp(field(6), true)?,
                    has_secret: f[0] == "sec" && matches!(field(14), "" | "+"),
                    encryption: field(11).to_ascii_lowercase().contains('e'),
                });
                pending = Pending::Primary;
                pending_id = field(4).to_owned();
            }
            "fpr" => {
                let fpr = field(9);
                let key = keys.last_mut().ok_or_else(unreadable)?;
                if pending == Pending::None
                    || !is_fingerprint(fpr)
                    || !fpr.ends_with(&pending_id)
                    || !seen.insert(fpr.to_owned())
                {
                    return Err(unreadable());
                }
                if pending == Pending::Primary {
                    key.fingerprint = fpr.to_owned();
                }
                pending = Pending::None;
            }
            "uid" => {
                let key = keys.last_mut().ok_or_else(unreadable)?;
                if pending != Pending::None || key.uids.len() >= 32 {
                    return Err(unreadable());
                }
                let uid = uid_text(field(9))?;
                if key.uids.contains(&uid) {
                    return Err(unreadable());
                }
                key.uids.push(uid);
            }
            "sub" | "ssb" => {
                let key = keys.last_mut().ok_or_else(unreadable)?;
                if pending != Pending::None
                    || !key_id(field(4))
                    || !small_number(field(2), 5)
                    || !small_number(field(3), 3)
                {
                    return Err(unreadable());
                }
                timestamp(field(5), false)?;
                timestamp(field(6), true)?;
                if f[0] == "ssb" && matches!(field(14), "" | "+") {
                    key.has_secret = true;
                }
                if field(11).to_ascii_lowercase().contains('e') {
                    key.encryption = true;
                }
                pending = Pending::Subkey;
                pending_id = field(4).to_owned();
            }
            "grp" | "rvk" => {}
            _ => return Err(unreadable()),
        }
    }
    if pending != Pending::None
        || keys
            .iter()
            .any(|k| k.fingerprint.is_empty() || k.uids.is_empty())
    {
        return Err(unreadable());
    }
    Ok(keys)
}

/// The address of a user id: the part in angle brackets, or the whole id.
fn uid_address(uid: &str) -> String {
    uid.rsplit_once('<')
        .and_then(|(_, rest)| rest.strip_suffix('>'))
        .unwrap_or(uid)
        .to_ascii_lowercase()
}

pub fn revision(account_id: &str, keys: &[Key]) -> String {
    sha256_hex(
        json!({ "accountId": account_id, "keys": keys })
            .to_string()
            .as_bytes(),
    )
}

/// A request from the Encryption page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    Read,
    Export {
        fingerprint: String,
    },
    Generate {
        expected: String,
        name: String,
        address: String,
        algorithm: String,
        days: u32,
        passphrase: String,
    },
    Import {
        expected: String,
        armor: String,
    },
    Delete {
        expected: String,
        fingerprint: String,
    },
}

/// Parses a write body strictly: exactly the fields of its `op`, under the method it belongs to.
pub fn parse_request(method: &str, body: &Value) -> Result<Request> {
    let o = body.as_object().ok_or_else(invalid)?;
    let has = |keys: &[&str]| o.len() == keys.len() && keys.iter().all(|k| o.contains_key(*k));
    let text = |k: &str| o.get(k).and_then(Value::as_str);
    let expected = text("expectedRevision")
        .filter(|r| is_hex_64(r))
        .map(str::to_owned);
    match (method, text("op")) {
        ("POST", Some("generate"))
            if has(&[
                "op",
                "expectedRevision",
                "name",
                "address",
                "algorithm",
                "days",
                "passphrase",
            ]) =>
        {
            let name = text("name").ok_or_else(invalid)?;
            let address = text("address").ok_or_else(invalid)?;
            let algorithm = text("algorithm").ok_or_else(invalid)?;
            let days = o["days"]
                .as_u64()
                .filter(|d| (1..=3650).contains(d))
                .ok_or_else(invalid)?;
            let passphrase = text("passphrase").ok_or_else(invalid)?;
            let ok = name == name.trim()
                && address == address.to_ascii_lowercase()
                && is_uid(&format!("{name} <{address}>"))
                && matches!(algorithm, "ed25519" | "rsa3072")
                && (12..=1024).contains(&passphrase.chars().count())
                && !passphrase.contains(['\r', '\n', '\0']);
            if !ok {
                return Err(invalid());
            }
            Ok(Request::Generate {
                expected: expected.ok_or_else(invalid)?,
                name: name.to_owned(),
                address: address.to_owned(),
                algorithm: algorithm.to_owned(),
                days: days as u32,
                passphrase: passphrase.to_owned(),
            })
        }
        ("POST", Some("import")) if has(&["op", "expectedRevision", "armor"]) => {
            Ok(Request::Import {
                expected: expected.ok_or_else(invalid)?,
                armor: validate_armor(text("armor").ok_or_else(invalid)?, false)?.0,
            })
        }
        ("DELETE", Some("delete"))
            if has(&["op", "expectedRevision", "fingerprint", "confirmation"]) =>
        {
            let fingerprint = text("fingerprint")
                .filter(|f| is_fingerprint(f))
                .ok_or_else(invalid)?;
            if text("confirmation") != Some(fingerprint) {
                return Err(invalid());
            }
            Ok(Request::Delete {
                expected: expected.ok_or_else(invalid)?,
                fingerprint: fingerprint.to_owned(),
            })
        }
        _ => Err(invalid()),
    }
}

/// The keyring as gpg lists it: public keys, each marked when its secret key is present.
async fn read_keys<R, F>(run: &R) -> Result<Vec<Key>>
where
    R: Fn(Command, Option<String>) -> F,
    F: Future<Output = Result<Output>>,
{
    let public = run(Command::Public, None).await?;
    let secret = run(Command::Secret, None).await?;
    if !public.ok || !secret.ok {
        return Err(unreadable());
    }
    let mut keys = parse_keys(&public.stdout)?;
    let secrets = parse_keys(&secret.stdout)?;
    if secrets
        .iter()
        .any(|s| !keys.iter().any(|k| k.fingerprint == s.fingerprint))
    {
        return Err(unreadable());
    }
    for key in &mut keys {
        key.has_secret = secrets
            .iter()
            .any(|s| s.fingerprint == key.fingerprint && s.has_secret);
    }
    Ok(keys)
}

/// What the account owns: its id, user name and current mailbox addresses.
pub struct Owner<'a> {
    pub account_id: &'a str,
    pub username: &'a str,
    pub mailboxes: &'a [String],
}

fn view(owner: &Owner<'_>, keys: &[Key], status: &str, fingerprint: Option<&str>) -> Value {
    let room = keys.len() < MAX_KEYS && !owner.mailboxes.is_empty();
    json!({
        "context": { "accountId": owner.account_id, "username": owner.username },
        "revision": revision(owner.account_id, keys),
        "keys": keys,
        "mailboxes": owner.mailboxes,
        "application": { "status": status, "fingerprint": fingerprint },
        "capabilities": { "generate": room, "import": room, "export": !keys.is_empty(), "delete": !keys.is_empty() },
        "scope": "account-keyring",
        "messageEncryption": false,
    })
}

/// Runs one request against the account keyring. `present` says whether `~/.gnupg` exists;
/// `create_home` makes it (mode 0700, as the account) before the first change.
pub async fn handle<R, F, C, CF>(
    run: &R,
    present: bool,
    create_home: C,
    owner: &Owner<'_>,
    request: Request,
) -> Result<Value>
where
    R: Fn(Command, Option<String>) -> F,
    F: Future<Output = Result<Output>>,
    C: FnOnce() -> CF,
    CF: Future<Output = Result<()>>,
{
    let keys = if present {
        read_keys(run).await?
    } else {
        Vec::new()
    };
    match &request {
        Request::Read => return Ok(view(owner, &keys, "read", None)),
        Request::Export { fingerprint } => {
            if !keys.iter().any(|k| &k.fingerprint == fingerprint) {
                return Err(unchanged(ErrorCode::NotFound, "OpenPGP key not found"));
            }
            let out = run(
                Command::Export {
                    fingerprint: fingerprint.clone(),
                },
                None,
            )
            .await?;
            let armor = out
                .ok
                .then(|| validate_armor(&out.stdout, true).ok())
                .flatten()
                .ok_or_else(unreadable)?
                .0;
            let shown = run(Command::Inspect, Some(armor.clone())).await?;
            let exported = if shown.ok {
                parse_keys(&shown.stdout)?
            } else {
                Vec::new()
            };
            if exported.len() != 1
                || &exported[0].fingerprint != fingerprint
                || exported[0].has_secret
            {
                return Err(unreadable());
            }
            return Ok(json!(armor));
        }
        Request::Generate { expected, .. }
        | Request::Import { expected, .. }
        | Request::Delete { expected, .. } => {
            if *expected != revision(owner.account_id, &keys) {
                return Err(unchanged(
                    ErrorCode::Conflict,
                    "the OpenPGP keyring changed; read it before retrying",
                ));
            }
            match &request {
                Request::Delete { fingerprint, .. } => {
                    if !keys.iter().any(|k| &k.fingerprint == fingerprint) {
                        return Err(unchanged(ErrorCode::NotFound, "OpenPGP key not found"));
                    }
                }
                _ => {
                    if keys.len() >= MAX_KEYS || owner.mailboxes.is_empty() {
                        return Err(unchanged(
                            ErrorCode::LimitExceeded,
                            "the keyring is full or the account has no mailbox",
                        ));
                    }
                }
            }
        }
    }
    if let Request::Generate { address, .. } = &request
        && !owner.mailboxes.contains(address)
    {
        return Err(unchanged(
            ErrorCode::Forbidden,
            "the address must be a current mailbox of this account",
        ));
    }
    let probe_ok = |out: &Output| {
        out.ok
            && out.stdout.lines().next().is_some_and(|l| {
                l.strip_prefix("gpg (GnuPG) 2.")
                    .and_then(|r| r.split('.').next())
                    .and_then(|m| m.parse::<u32>().ok())
                    .is_some_and(|m| m >= 2)
            })
    };
    if !probe_ok(&run(Command::Version, None).await?) {
        return Err(unchanged(
            ErrorCode::PreconditionFailed,
            "GnuPG 2.2 or newer is required on this server",
        ));
    }
    // gpg needs its home folder even to inspect a key block.
    if !present {
        create_home().await?;
    }
    let mut status = "deleted";
    let fingerprint = match request {
        Request::Import { armor, .. } => {
            let shown = run(Command::Inspect, Some(armor.clone())).await?;
            if !shown.ok {
                return Err(unchanged(
                    ErrorCode::Validation,
                    "the OpenPGP key could not be inspected",
                ));
            }
            let found = parse_keys(&shown.stdout)?;
            let own = |k: &Key| {
                k.uids
                    .iter()
                    .all(|u| owner.mailboxes.contains(&uid_address(u)))
            };
            if found.len() != 1 || !own(&found[0]) {
                return Err(unchanged(
                    ErrorCode::Forbidden,
                    "import one key whose identities all belong to this account's mailboxes",
                ));
            }
            let fpr = found[0].fingerprint.clone();
            if keys.iter().any(|k| k.fingerprint == fpr) {
                return Err(unchanged(
                    ErrorCode::Conflict,
                    "the OpenPGP key is already present",
                ));
            }
            let secret = validate_armor(&armor, false)?.1;
            let out = run(Command::Import, Some(armor))
                .await
                .map_err(|_| uncertain())?;
            let imported = out
                .status
                .lines()
                .any(|l| l.starts_with("[GNUPG:] IMPORT_OK ") && l.ends_with(&format!(" {fpr}")));
            if !out.ok || !imported {
                return Err(uncertain());
            }
            status = "imported";
            verify(run, &keys, &fpr, |k| !secret || k.has_secret).await?;
            fpr
        }
        Request::Generate {
            name,
            address,
            algorithm,
            days,
            passphrase,
            ..
        } => {
            let uid = format!("{name} <{address}>");
            let secret = format!("{passphrase}\n");
            let out = run(
                Command::Generate {
                    uid: uid.clone(),
                    algorithm: algorithm.clone(),
                    days,
                },
                Some(secret.clone()),
            )
            .await
            .map_err(|_| uncertain())?;
            let created = out.status.lines().find_map(|l| {
                let rest = l.strip_prefix("[GNUPG:] KEY_CREATED ")?;
                let (kind, fpr) = rest.split_once(' ')?;
                matches!(kind, "B" | "P").then(|| fpr.to_owned())
            });
            let fpr = match created {
                Some(f)
                    if out.ok && is_fingerprint(&f) && !keys.iter().any(|k| k.fingerprint == f) =>
                {
                    f
                }
                _ => return Err(uncertain()),
            };
            let sub = run(
                Command::Subkey {
                    fingerprint: fpr.clone(),
                    algorithm,
                    days,
                },
                Some(secret),
            )
            .await
            .map_err(|_| uncertain())?;
            if !sub.ok {
                return Err(uncertain());
            }
            status = "generated";
            verify(run, &keys, &fpr, |k| {
                k.has_secret && k.encryption && k.uids.contains(&uid)
            })
            .await?;
            fpr
        }
        Request::Delete { fingerprint, .. } => {
            let out = run(
                Command::Delete {
                    fingerprint: fingerprint.clone(),
                },
                None,
            )
            .await
            .map_err(|_| uncertain())?;
            if !out.ok {
                return Err(uncertain());
            }
            fingerprint
        }
        Request::Read | Request::Export { .. } => unreachable!("handled above"),
    };
    let after = read_keys(run).await.map_err(|_| uncertain())?;
    let found = after.iter().any(|k| k.fingerprint == fingerprint);
    let others = |set: &[Key]| -> Vec<Key> {
        set.iter()
            .filter(|k| k.fingerprint != fingerprint)
            .cloned()
            .collect()
    };
    if (status == "deleted") == found || others(&after) != others(&keys) {
        return Err(uncertain());
    }
    Ok(view(owner, &after, status, Some(&fingerprint)))
}

/// Reads the keyring back after an import or generation: the new key is there, as `check` wants.
async fn verify<R, F>(
    run: &R,
    before: &[Key],
    fingerprint: &str,
    check: impl Fn(&Key) -> bool,
) -> Result<()>
where
    R: Fn(Command, Option<String>) -> F,
    F: Future<Output = Result<Output>>,
{
    let after = read_keys(run).await.map_err(|_| uncertain())?;
    let ok = after
        .iter()
        .any(|k| k.fingerprint == fingerprint && check(k))
        && !before.iter().any(|k| k.fingerprint == fingerprint);
    if ok { Ok(()) } else { Err(uncertain()) }
}

/// Runs one request for the account on this host: gpg as the account, `~/.gnupg` made through
/// the confined file helper. A missing gpg or helper is a host-gated refusal.
pub async fn run_for_account(
    state: &crate::routes::AgentAppState,
    acc: &crate::ports::AccountRecord,
    request: Request,
) -> Result<Value> {
    use xpanel_core::Limit;
    use xpanel_core::protocol::AccountFileRequest;

    if !std::path::Path::new(GPG).exists() {
        return Err(crate::error::host_gated(
            "GnuPG (/usr/bin/gpg) is not installed on this server",
        ));
    }
    let helper = state.file_runner.as_ref().ok_or_else(|| {
        crate::error::host_gated("the confined account file helper is not installed on this server")
    })?;
    let a = &acc.account;
    let listing = helper
        .execute_request(
            acc,
            &a.home,
            Limit::Unlimited,
            AccountFileRequest::List {
                path: String::new(),
                show_hidden: true,
            },
        )
        .await?;
    let entry = listing
        .as_array()
        .and_then(|items| items.iter().find(|e| e["name"] == json!(".gnupg")));
    if entry.is_some_and(|e| {
        e["kind"] != json!("directory") || e["mode"].as_u64().map(|m| m & 0o7777) != Some(0o700)
    }) {
        return Err(unchanged(
            ErrorCode::PreconditionFailed,
            "~/.gnupg must be a private directory (mode 0700)",
        ));
    }
    let mailboxes: Vec<String> = {
        let mut list: Vec<String> = state
            .store
            .list_service_users(&a.id)?
            .into_iter()
            .filter(|u| u.services.email)
            .map(|u| u.login.to_ascii_lowercase())
            .filter(|m| is_uid(&format!("Account <{m}>")))
            .collect();
        list.sort();
        list.dedup();
        list
    };
    let run = |command: Command, stdin: Option<String>| {
        let (home, user) = (a.home.clone(), a.username.clone());
        async move {
            let slow = matches!(command, Command::Generate { .. } | Command::Subkey { .. });
            let executor = crate::executor::LinuxHostExecutor::with_limits(
                if slow { 120_000 } else { 20_000 },
                MAX_OUTPUT_BYTES,
            );
            let out = executor
                .run_command_input(
                    &argv(&home, &command)?,
                    Some(&user),
                    stdin.as_deref().map(str::as_bytes),
                )
                .await?;
            Ok(Output {
                ok: out.ok,
                stdout: out.stdout,
                status: status_lines(&out.stderr),
            })
        }
    };
    let create_home = || async {
        helper
            .execute_request(
                acc,
                &a.home,
                Limit::Unlimited,
                AccountFileRequest::Mkdir {
                    path: ".gnupg".to_owned(),
                    mode: 0o700,
                },
            )
            .await
            .map(|_| ())
    };
    let owner = Owner {
        account_id: &a.id,
        username: &a.username,
        mailboxes: &mailboxes,
    };
    handle(&run, entry.is_some(), create_home, &owner, request).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const FPR_A: &str = "0123456789ABCDEF0123456789ABCDEF01234567";
    const FPR_S: &str = "89ABCDEF0123456789ABCDEF0123456789ABCDEF";
    const FPR_B: &str = "FEDCBA9876543210FEDCBA9876543210FEDCBA98";

    fn listing(fpr: &str, uid: &str, secret: bool) -> String {
        let (p, s) = if secret {
            ("sec", "ssb")
        } else {
            ("pub", "sub")
        };
        format!(
            "{p}:u:255:22:{}:1765843200:1797379200::u:::scESC:::+:::23::0:\n\
             fpr:::::::::{fpr}:\n\
             uid:u::::1765843200::HASH::{uid}::::::::::0:\n\
             {s}:u:255:18:{}:1765843200:1797379200:::::e:::+:::23:\n\
             fpr:::::::::{FPR_S}:\n",
            &fpr[24..],
            &FPR_S[24..],
        )
    }

    #[test]
    fn colon_listings_are_read_strictly() {
        let keys = parse_keys(&listing(
            FPR_A,
            r"Alice \x3cA\x3e <info@alice.example.test>",
            true,
        ))
        .unwrap();
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0].fingerprint, FPR_A);
        assert_eq!(keys[0].uids, ["Alice <A> <info@alice.example.test>"]);
        assert_eq!(keys[0].algorithm, "Ed25519");
        assert_eq!(keys[0].created, "2025-12-16T00:00:00Z");
        assert!(keys[0].has_secret && keys[0].encryption);
        assert!(parse_keys("pub:u:255:22:0123456789ABCDEF:1:\n").is_err());
        assert!(parse_keys(&listing(FPR_A, r"bad \x0a uid", false)).is_err());
        assert!(parse_keys(&listing(FPR_A, "x", false).replace(FPR_A, FPR_B)).is_err());
        assert!(parse_keys("uat:u::::1::H::1 2::::\n").is_err());
        assert_eq!(parse_keys("").unwrap(), []);
    }

    #[test]
    fn fingerprints_uids_and_armor_are_validated() {
        assert!(is_fingerprint(FPR_A) && is_fingerprint(&"A".repeat(64)));
        assert!(!is_fingerprint(&FPR_A.to_lowercase()) && !is_fingerprint(&FPR_A[1..]));
        assert!(is_uid("Alice <info@alice.example.test>"));
        assert!(!is_uid("Alice <Info@alice.example.test>"));
        assert!(!is_uid("Al\u{202e}ice <info@alice.example.test>"));
        let block = "-----BEGIN PGP PUBLIC KEY BLOCK-----\n\nmDMEZ1234ABCD\n=abcd\n-----END PGP PUBLIC KEY BLOCK-----";
        assert_eq!(
            validate_armor(block, true).unwrap(),
            (format!("{block}\n"), false)
        );
        let private = block.replace("PUBLIC", "PRIVATE");
        assert!(validate_armor(&private, false).unwrap().1);
        assert!(validate_armor(&private, true).is_err());
        assert!(validate_armor(&block.replace("mDMEZ", "m$MEZ"), false).is_err());
        assert!(validate_armor("hello", false).is_err());
    }

    #[test]
    fn argv_is_fixed_and_secrets_never_reach_it() {
        let base = [
            "/usr/bin/gpg",
            "--no-options",
            "--homedir",
            "/home/alice/.gnupg",
            "--batch",
            "--no-tty",
            "--no-auto-key-retrieve",
            "--no-auto-check-trustdb",
        ];
        let generate = argv(
            "/home/alice",
            &Command::Generate {
                uid: "Alice <info@alice.example.test>".into(),
                algorithm: "ed25519".into(),
                days: 365,
            },
        )
        .unwrap();
        assert_eq!(generate[..8], base);
        assert_eq!(
            generate[8..],
            [
                "--status-fd",
                "2",
                "--pinentry-mode",
                "loopback",
                "--passphrase-fd",
                "0",
                "--quick-generate-key",
                "Alice <info@alice.example.test>",
                "ed25519",
                "cert,sign",
                "365d",
            ]
        );
        let sub = argv(
            "/home/alice",
            &Command::Subkey {
                fingerprint: FPR_A.into(),
                algorithm: "ed25519".into(),
                days: 30,
            },
        )
        .unwrap();
        assert_eq!(
            sub[14..],
            ["--quick-add-key", FPR_A, "cv25519", "encr", "30d"]
        );
        let delete = argv(
            "/home/alice",
            &Command::Delete {
                fingerprint: FPR_A.into(),
            },
        )
        .unwrap();
        assert_eq!(
            delete[8..],
            [
                "--status-fd",
                "2",
                "--yes",
                "--delete-secret-and-public-key",
                FPR_A
            ]
        );
        assert!(
            argv(
                "/home/alice",
                &Command::Export {
                    fingerprint: "-a".into()
                }
            )
            .is_err()
        );
        assert!(
            argv(
                "/home/alice",
                &Command::Generate {
                    uid: "x".into(),
                    algorithm: "ed25519".into(),
                    days: 1
                }
            )
            .is_err()
        );
        assert!(
            argv(
                "/home/alice",
                &Command::Subkey {
                    fingerprint: FPR_A.into(),
                    algorithm: "dsa".into(),
                    days: 1
                }
            )
            .is_err()
        );
        assert_eq!(
            status_lines(
                "gpg: key created\n[GNUPG:] KEY_CREATED P ABCD\n[GNUPG:] IMPORT_OK 1 0123456789ABCDEF0123456789ABCDEF01234567\n[GNUPG:] NEED_PASSPHRASE x"
            ),
            "[GNUPG:] IMPORT_OK 1 0123456789ABCDEF0123456789ABCDEF01234567"
        );
    }

    #[test]
    fn requests_take_exactly_their_fields() {
        let rev = "a".repeat(64);
        let generate = json!({ "op": "generate", "expectedRevision": rev, "name": "Alice",
            "address": "info@alice.example.test", "algorithm": "ed25519", "days": 365, "passphrase": "correct horse battery" });
        assert!(matches!(
            parse_request("POST", &generate),
            Ok(Request::Generate { days: 365, .. })
        ));
        let mut extra = generate.clone();
        extra["homedir"] = json!("/root");
        assert!(parse_request("POST", &extra).is_err());
        let mut short = generate.clone();
        short["passphrase"] = json!("short");
        assert!(parse_request("POST", &short).is_err());
        assert!(parse_request("DELETE", &generate).is_err());
        let delete = json!({ "op": "delete", "expectedRevision": rev, "fingerprint": FPR_A, "confirmation": FPR_B });
        assert!(parse_request("DELETE", &delete).is_err());
    }

    /// A keyring that answers gpg runs from memory and records them with their stdin.
    struct Keyring {
        public: RefCell<String>,
        secret: RefCell<String>,
        calls: RefCell<Vec<(Command, Option<String>)>>,
    }

    impl Keyring {
        fn new(public: &str, secret: &str) -> Self {
            Self {
                public: RefCell::new(public.to_owned()),
                secret: RefCell::new(secret.to_owned()),
                calls: RefCell::default(),
            }
        }
        fn run(&self, c: Command, stdin: Option<String>) -> std::future::Ready<Result<Output>> {
            self.calls.borrow_mut().push((c.clone(), stdin));
            let ok = |stdout: String, status: &str| {
                Ok(Output {
                    ok: true,
                    stdout,
                    status: status.to_owned(),
                })
            };
            std::future::ready(match c {
                Command::Version => ok("gpg (GnuPG) 2.4.7\nlibgcrypt 1.11\n".into(), ""),
                Command::Public => ok(self.public.borrow().clone(), ""),
                Command::Secret => ok(self.secret.borrow().clone(), ""),
                Command::Generate { .. } => {
                    *self.public.borrow_mut() =
                        listing(FPR_B, "Alice <info@alice.example.test>", false);
                    *self.secret.borrow_mut() =
                        listing(FPR_B, "Alice <info@alice.example.test>", true);
                    ok(String::new(), &format!("[GNUPG:] KEY_CREATED P {FPR_B}"))
                }
                Command::Subkey { .. } => ok(String::new(), ""),
                Command::Delete { .. } => {
                    self.public.borrow_mut().clear();
                    self.secret.borrow_mut().clear();
                    ok(String::new(), "")
                }
                Command::Inspect => ok(listing(FPR_B, "Bob <bob@foreign.example.test>", false), ""),
                _ => ok(String::new(), ""),
            })
        }
    }

    fn owner(mailboxes: &[String]) -> Owner<'_> {
        Owner {
            account_id: "a1",
            username: "alice",
            mailboxes,
        }
    }

    #[tokio::test]
    async fn generate_creates_the_home_sends_the_passphrase_on_stdin_and_reads_back() {
        let ring = Keyring::new("", "");
        let run = |c, s| ring.run(c, s);
        let boxes = ["info@alice.example.test".to_owned()];
        let created = RefCell::new(false);
        let request = Request::Generate {
            expected: revision("a1", &[]),
            name: "Alice".into(),
            address: "info@alice.example.test".into(),
            algorithm: "ed25519".into(),
            days: 365,
            passphrase: "correct horse battery".into(),
        };
        let out = handle(
            &run,
            false,
            || async {
                *created.borrow_mut() = true;
                Ok(())
            },
            &owner(&boxes),
            request,
        )
        .await
        .unwrap();
        assert!(*created.borrow());
        assert_eq!(
            out["application"],
            json!({ "status": "generated", "fingerprint": FPR_B })
        );
        assert_eq!(out["keys"][0]["hasSecret"], json!(true));
        let calls = ring.calls.borrow();
        let generate = calls
            .iter()
            .find(|(c, _)| matches!(c, Command::Generate { .. }))
            .unwrap();
        assert_eq!(generate.1.as_deref(), Some("correct horse battery\n"));
        assert!(!format!("{:?}", argv("/home/alice", &generate.0).unwrap()).contains("horse"));
    }

    #[tokio::test]
    async fn stale_revisions_foreign_identities_and_deletes_are_checked() {
        let boxes = ["info@alice.example.test".to_owned()];
        let ring = Keyring::new(
            &listing(FPR_A, "Alice <info@alice.example.test>", false),
            &listing(FPR_A, "Alice <info@alice.example.test>", true),
        );
        let run = |c, s| ring.run(c, s);
        let none = || async { Ok(()) };
        let read = handle(&run, true, none, &owner(&boxes), Request::Read)
            .await
            .unwrap();
        let rev = read["revision"].as_str().unwrap().to_owned();
        let stale = Request::Delete {
            expected: "b".repeat(64),
            fingerprint: FPR_A.into(),
        };
        assert_eq!(
            handle(&run, true, none, &owner(&boxes), stale)
                .await
                .unwrap_err()
                .code,
            ErrorCode::Conflict
        );
        let block = "-----BEGIN PGP PUBLIC KEY BLOCK-----\n\nmDMEZ1234ABCD\n-----END PGP PUBLIC KEY BLOCK-----\n";
        let import = Request::Import {
            expected: rev.clone(),
            armor: block.into(),
        };
        let err = handle(&run, true, none, &owner(&boxes), import)
            .await
            .unwrap_err();
        assert_eq!(
            err.code,
            ErrorCode::Forbidden,
            "bob's identity is not alice's mailbox"
        );
        assert!(
            !ring
                .calls
                .borrow()
                .iter()
                .any(|(c, _)| *c == Command::Import)
        );
        let delete = Request::Delete {
            expected: rev,
            fingerprint: FPR_A.into(),
        };
        let out = handle(&run, true, none, &owner(&boxes), delete)
            .await
            .unwrap();
        assert_eq!(out["application"]["status"], json!("deleted"));
        assert_eq!(out["keys"], json!([]));
    }
}
