//! Authentication workflows: bounded Argon2id KDF, SHA512-CRYPT service password verification,
//! RFC 6238 TOTP (via `totp-rs`) + AES-256-GCM secret sealing, ISO 18004 QR SVG rendering,
//! security questions, OIDC external identity federation, sessions, API tokens, and `/api/auth/*`.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use argon2::{Algorithm, Argon2, Params, Version};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as B64, URL_SAFE_NO_PAD as B64URL};
use rand::RngExt;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256, Sha512};
use tokio::sync::{RwLock, Semaphore};
use totp_rs::{Algorithm as TotpAlgorithm, Builder as TotpBuilder};
use url::Url;
use uuid::Uuid;
use xpanel_core::{AccountStatus, EntryPoint, ErrorCode};
use xpanel_db::NewAuditEntry;
use xpanel_db::repos::{
    api_tokens::{NewApiToken, create_api_token, list_api_tokens_for_principal, revoke_api_token},
    identity_factors::{
        ExternalIdentityFilter, SecurityQuestionInput, VerifiedIpSource, add_verified_ip,
        find_external_identity, link_external_identity, list_external_identities,
        list_security_questions, list_verified_ips, remove_verified_ip, replace_security_questions,
        touch_external_identity, unlink_external_identity,
    },
    lockouts::{
        FailureLimits, LoginFailureInput, LoginSurface, check_lockout, clear_lockout,
        record_login_attempt, record_login_failure,
    },
    mailbox_sessions::{delete_mailbox_session, save_mailbox_session},
    principals::{
        PasswordChangeForSessionInput, PrincipalRecord, change_password_for_session,
        complete_totp_enrollment, consume_recovery_hash, consume_totp_step,
        disable_totp_for_session, find_principal_by_username, get_pending_totp_enrollment,
        get_principal, record_login, start_totp_enrollment,
    },
    sessions::{
        AuthenticatedSessionInput, NewSession, create_authenticated_session,
        list_sessions_for_principal, mark_session_mfa_verified,
        revoke_other_sessions_for_principal, revoke_session,
    },
    team::{
        NewTeamSession, consume_team_password_link, create_team_session, find_team_password_link,
        get_team_credential, revoke_team_session,
    },
};

use crate::config::entry_point_admits_principal;
use crate::csrf::{constant_time_eq, derive_csrf_token};
use crate::handoff::{issue_xmail_handoff, issue_xpanel_handoff};
use crate::routes::{ApiError, CallerContext, json_response, json_status};
use crate::session::{
    clear_session_cookie, extract_session_token_from_headers_with_secure, format_ms_iso,
    format_session_cookie, now_ms, parse_cookies, parse_iso_ms, seal_mailbox_password,
    seal_secret_blob, session_token_hash, sha256_hex, unseal_secret_blob,
};
use crate::{AppState, AuthContextResponse};
use xpanel_state::StateStore;
use xpanel_state::paths::{self, Preference, Scope};

pub const MAX_PASSWORD_DERIVATIONS: usize = 1;
pub const MAX_PENDING_PASSWORD_DERIVATIONS: usize = 16;
pub const DUMMY_PASSWORD_HASH: &str = "$argon2id$v=19$m=65536,t=3,p=4$QkJCQkJCQkJCQkJCQkJCQg$02+8XtfLLaSCZqlfA84rmzJ5VytASY+ko8Y0KCBMjk8";
const MAX_PASSWORD_BYTES: usize = 1024;
const MIN_ARGON2_MEMORY_KIB: u32 = 65_536;
const MAX_ARGON2_MEMORY_KIB: u32 = 131_072;
const MAX_ARGON2_PASSES: u32 = 6;
const MAX_ARGON2_PARALLELISM: u32 = 4;
const CONTEXT_RATE_LIMIT_PER_MIN: usize = 120;
const MAX_RATE_BUCKETS: usize = 4096;
const MAX_OIDC_PENDING: usize = 512;
const OIDC_STATE_TTL_MS: i64 = 10 * 60_000;
const SECURITY_CHALLENGE_TTL_MS: i64 = 10 * 60_000;

static PASSWORD_SEMAPHORE: Semaphore = Semaphore::const_new(MAX_PASSWORD_DERIVATIONS);
static PENDING_PASSWORD_DERIVATIONS: AtomicUsize = AtomicUsize::new(0);

#[derive(Debug, Clone)]
struct RateBucket {
    count: usize,
    window_started: Instant,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingOidcState {
    pub state: String,
    pub code_verifier: String,
    pub provider_id: String,
    pub mode: String,
    pub entry_point: Option<EntryPoint>,
    pub link_principal_id: Option<String>,
    pub return_to: String,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingOidcCompletion {
    pub token: String,
    pub provider_id: String,
    pub issuer: String,
    pub subject: String,
    pub email: Option<String>,
    pub name: Option<String>,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone)]
pub struct SecurityQuestionChallenge {
    pub token: String,
    pub principal_id: String,
    pub ip: String,
    pub expires_at_ms: i64,
}

#[derive(Debug, Default)]
pub struct AuthRuntimeCache {
    context_rate: RwLock<HashMap<String, RateBucket>>,
    oidc_states: RwLock<HashMap<String, PendingOidcState>>,
    oidc_pending: RwLock<HashMap<String, PendingOidcCompletion>>,
    sq_challenges: RwLock<HashMap<String, SecurityQuestionChallenge>>,
}

impl AuthRuntimeCache {
    pub async fn allow_context_request(&self, ip: &str) -> bool {
        let mut map = self.context_rate.write().await;
        let now = Instant::now();
        if map.len() >= MAX_RATE_BUCKETS {
            map.retain(|_, b| now.duration_since(b.window_started).as_secs() < 60);
            if map.len() >= MAX_RATE_BUCKETS {
                map.clear();
            }
        }
        let bucket = map.entry(ip.to_owned()).or_insert(RateBucket {
            count: 0,
            window_started: now,
        });
        if now.duration_since(bucket.window_started).as_secs() >= 60 {
            bucket.count = 0;
            bucket.window_started = now;
        }
        if bucket.count >= CONTEXT_RATE_LIMIT_PER_MIN {
            return false;
        }
        bucket.count += 1;
        true
    }
}

pub fn random_token_b64url(num_bytes: usize) -> String {
    let mut bytes = vec![0u8; num_bytes];
    rand::rng().fill(bytes.as_mut_slice());
    B64URL.encode(bytes)
}

fn valid_password(password: &str) -> bool {
    !password.is_empty() && !password.contains('\0') && password.len() <= MAX_PASSWORD_BYTES
}

struct ParsedArgon2Phc {
    memory_kib: u32,
    time_cost: u32,
    parallelism: u32,
    salt: Vec<u8>,
    expected: Vec<u8>,
}

fn decode_unpadded_b64(raw: &str) -> Option<Vec<u8>> {
    if raw.is_empty() || raw.contains('=') {
        return None;
    }
    let padded_len = raw.len().div_ceil(4) * 4;
    let mut padded = String::with_capacity(padded_len);
    padded.push_str(raw);
    while padded.len() < padded_len {
        padded.push('=');
    }
    let bytes = B64.decode(padded.as_bytes()).ok()?;
    let roundtrip = B64.encode(&bytes);
    if roundtrip.trim_end_matches('=') != raw {
        return None;
    }
    Some(bytes)
}

fn parse_argon2id_phc(encoded: &str) -> Option<ParsedArgon2Phc> {
    if encoded.len() > 512 {
        return None;
    }
    let rest = encoded.strip_prefix("$argon2id$v=19$")?;
    let mut parts = rest.split('$');
    let params_part = parts.next()?;
    let salt_b64 = parts.next()?;
    let hash_b64 = parts.next()?;
    if parts.next().is_some() {
        return None;
    }

    let mut m = None;
    let mut t = None;
    let mut p = None;
    for kv in params_part.split(',') {
        let (k, v) = kv.split_once('=')?;
        let val: u32 = v.parse().ok()?;
        match k {
            "m" if m.is_none() => m = Some(val),
            "t" if t.is_none() => t = Some(val),
            "p" if p.is_none() => p = Some(val),
            _ => return None,
        }
    }
    let memory_kib = m?;
    let time_cost = t?;
    let parallelism = p?;
    if !(MIN_ARGON2_MEMORY_KIB..=MAX_ARGON2_MEMORY_KIB).contains(&memory_kib)
        || !(1..=MAX_ARGON2_PASSES).contains(&time_cost)
        || !(1..=MAX_ARGON2_PARALLELISM).contains(&parallelism)
    {
        return None;
    }
    let salt = decode_unpadded_b64(salt_b64)?;
    let expected = decode_unpadded_b64(hash_b64)?;
    if !(16..=64).contains(&salt.len()) || !(32..=64).contains(&expected.len()) {
        return None;
    }
    Some(ParsedArgon2Phc {
        memory_kib,
        time_cost,
        parallelism,
        salt,
        expected,
    })
}

async fn run_bounded_argon2(
    password: String,
    salt: Vec<u8>,
    memory_kib: u32,
    time_cost: u32,
    parallelism: u32,
    out_len: usize,
) -> Result<Vec<u8>, ApiError> {
    let pending = PENDING_PASSWORD_DERIVATIONS.fetch_add(1, Ordering::SeqCst);
    if pending >= MAX_PENDING_PASSWORD_DERIVATIONS {
        PENDING_PASSWORD_DERIVATIONS.fetch_sub(1, Ordering::SeqCst);
        return Err(ApiError::unchanged(
            ErrorCode::ServiceUnavailable,
            "password derivation capacity reached; retry later",
        ));
    }
    let permit = PASSWORD_SEMAPHORE.acquire().await;
    PENDING_PASSWORD_DERIVATIONS.fetch_sub(1, Ordering::SeqCst);
    let _guard = permit.map_err(|_| {
        ApiError::unchanged(
            ErrorCode::ServiceUnavailable,
            "password derivation semaphore closed",
        )
    })?;

    tokio::task::spawn_blocking(move || {
        let params =
            Params::new(memory_kib, time_cost, parallelism, Some(out_len)).map_err(|e| {
                ApiError::unchanged(ErrorCode::Validation, format!("invalid argon2 params: {e}"))
            })?;
        let ctx = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
        let mut out = vec![0u8; out_len];
        ctx.hash_password_into(password.as_bytes(), &salt, &mut out)
            .map_err(|e| {
                ApiError::unchanged(ErrorCode::ServiceUnavailable, format!("argon2 failed: {e}"))
            })?;
        Ok(out)
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "password worker failed"))?
}

pub async fn hash_password_argon2id(password: &str) -> Result<String, ApiError> {
    if !valid_password(password) {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            format!("password must contain 1..{MAX_PASSWORD_BYTES} UTF-8 bytes"),
        ));
    }
    let mut salt = vec![0u8; 16];
    rand::rng().fill(salt.as_mut_slice());
    let digest = run_bounded_argon2(
        password.to_owned(),
        salt.clone(),
        MIN_ARGON2_MEMORY_KIB,
        3,
        4,
        32,
    )
    .await?;
    let salt_b64 = B64.encode(&salt).trim_end_matches('=').to_owned();
    let hash_b64 = B64.encode(&digest).trim_end_matches('=').to_owned();
    Ok(format!(
        "$argon2id$v=19$m={MIN_ARGON2_MEMORY_KIB},t=3,p=4${salt_b64}${hash_b64}"
    ))
}

pub async fn verify_password_argon2id(
    password: &str,
    encoded_hash: &str,
) -> Result<bool, ApiError> {
    if !valid_password(password) {
        return Ok(false);
    }
    let Some(parsed) = parse_argon2id_phc(encoded_hash) else {
        return Ok(false);
    };
    let actual = run_bounded_argon2(
        password.to_owned(),
        parsed.salt,
        parsed.memory_kib,
        parsed.time_cost,
        parsed.parallelism,
        parsed.expected.len(),
    )
    .await?;
    Ok(actual.len() == parsed.expected.len() && constant_time_eq_bytes(&actual, &parsed.expected))
}

fn constant_time_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

// ---- glibc SHA-512 Crypt ($6$) Verification for RHEL Service Accounts ------

const CRYPT_B64: &[u8; 64] = b"./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

fn crypt_b64_24(b2: u8, b1: u8, b0: u8, n: usize, out: &mut String) {
    let mut w: u32 = (u32::from(b2) << 16) | (u32::from(b1) << 8) | u32::from(b0);
    for _ in 0..n {
        out.push(CRYPT_B64[(w & 0x3f) as usize] as char);
        w >>= 6;
    }
}

pub fn sha512_crypt(password: &str, salt: &str, rounds: usize) -> String {
    let rounds_clamped = rounds.clamp(1000, 999_999_999);
    let clean_salt = &salt.as_bytes()[..salt.len().min(16)];
    let key = password.as_bytes();

    let mut alt_ctx = Sha512::new();
    alt_ctx.update(key);
    alt_ctx.update(clean_salt);
    alt_ctx.update(key);
    let mut alt_result = alt_ctx.finalize();

    let mut ctx = Sha512::new();
    ctx.update(key);
    ctx.update(clean_salt);
    let mut cnt = key.len();
    while cnt > 64 {
        ctx.update(&alt_result[..]);
        cnt -= 64;
    }
    ctx.update(&alt_result[..cnt]);

    let mut key_len = key.len();
    while key_len > 0 {
        if (key_len & 1) != 0 {
            ctx.update(&alt_result[..]);
        } else {
            ctx.update(key);
        }
        key_len >>= 1;
    }
    let mut result = ctx.finalize();

    let mut dp_ctx = Sha512::new();
    for _ in 0..key.len() {
        dp_ctx.update(key);
    }
    let dp_result = dp_ctx.finalize();
    let mut p_bytes = Vec::with_capacity(key.len());
    while p_bytes.len() < key.len() {
        let take = (key.len() - p_bytes.len()).min(64);
        p_bytes.extend_from_slice(&dp_result[..take]);
    }

    let mut ds_ctx = Sha512::new();
    for _ in 0..(16 + usize::from(result[0])) {
        ds_ctx.update(clean_salt);
    }
    let ds_result = ds_ctx.finalize();
    let mut s_bytes = Vec::with_capacity(clean_salt.len());
    while s_bytes.len() < clean_salt.len() {
        let take = (clean_salt.len() - s_bytes.len()).min(64);
        s_bytes.extend_from_slice(&ds_result[..take]);
    }

    for r in 0..rounds_clamped {
        let mut c = Sha512::new();
        if (r & 1) != 0 {
            c.update(&p_bytes);
        } else {
            c.update(&result[..]);
        }
        if r % 3 != 0 {
            c.update(&s_bytes);
        }
        if r % 7 != 0 {
            c.update(&p_bytes);
        }
        if (r & 1) != 0 {
            c.update(&result[..]);
        } else {
            c.update(&p_bytes);
        }
        alt_result = c.finalize();
        result = alt_result;
    }

    let mut out = if rounds_clamped == 5000 {
        format!("$6${}$", std::str::from_utf8(clean_salt).unwrap_or(""))
    } else {
        format!(
            "$6$rounds={rounds_clamped}${}$",
            std::str::from_utf8(clean_salt).unwrap_or("")
        )
    };
    let perm: &[(usize, usize, usize, usize)] = &[
        (0, 21, 42, 4),
        (22, 43, 1, 4),
        (44, 2, 23, 4),
        (3, 24, 45, 4),
        (25, 46, 4, 4),
        (47, 5, 26, 4),
        (6, 27, 48, 4),
        (28, 49, 7, 4),
        (50, 8, 29, 4),
        (9, 30, 51, 4),
        (31, 52, 10, 4),
        (53, 11, 32, 4),
        (12, 33, 54, 4),
        (34, 55, 13, 4),
        (56, 14, 35, 4),
        (15, 36, 57, 4),
        (37, 58, 16, 4),
        (59, 17, 38, 4),
        (18, 39, 60, 4),
        (40, 61, 19, 4),
        (62, 20, 41, 4),
    ];
    for &(a, b, c, n) in perm {
        crypt_b64_24(result[a], result[b], result[c], n, &mut out);
    }
    crypt_b64_24(0, 0, result[63], 2, &mut out);
    out
}

/// Directory Privacy and phpMyAdmin access passwords are stored as SHA-512-crypt, which Apache
/// and nginx check through crypt(3).
pub fn sha512_crypt_hash(password: &str) -> String {
    let mut raw = [0u8; 16];
    rand::RngExt::fill(&mut rand::rng(), &mut raw);
    let salt: String = raw
        .iter()
        .map(|b| CRYPT_B64[(b & 63) as usize] as char)
        .collect();
    sha512_crypt(password, &salt, 5000)
}

/// When the argon2id hash did not match, checks the SHA-512-crypt password an account kept from the
/// panel it moved from; on a match it stores that password as argon2id and forgets the moved hash.
async fn adopt_moved_password(
    state: &AppState,
    principal: &mut PrincipalRecord,
    password: &str,
) -> Result<bool, ApiError> {
    let db = state.require_db()?;
    let id = principal.id.clone();
    let moved = tokio::task::spawn_blocking({
        let db = db.clone();
        move || xpanel_db::repos::principals::moved_password_hash(&db, &id)
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "principal lookup failed"))?
    .map_err(ApiError::from_xpanel)?;
    let Some(moved) = moved else {
        return Ok(false);
    };
    if !verify_service_password(password, &moved).await? {
        return Ok(false);
    }
    let replacement = hash_password_argon2id(password).await?;
    let (id, expected) = (principal.id.clone(), principal.password_hash.clone());
    let stored = replacement.clone();
    let adopted = tokio::task::spawn_blocking(move || {
        xpanel_db::repos::principals::adopt_moved_password(&db, &id, &expected, &moved, &stored)
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "password update failed"))?
    .map_err(ApiError::from_xpanel)?;
    if adopted {
        principal.password_hash = replacement;
    }
    Ok(adopted)
}

/// The hash of a mail, FTP or Web Disk password. SHA-512-crypt is the one scheme every supported
/// Dovecot and Pure-FTPd reads: EL 9's Dovecot is built without libsodium, so not ARGON2ID.
pub fn hash_service_password(password: &str) -> String {
    format!("{{SHA512-CRYPT}}{}", sha512_crypt_hash(password))
}

pub async fn verify_service_password(password: &str, stored_hash: &str) -> Result<bool, ApiError> {
    if !valid_password(password) {
        return Ok(false);
    }
    if let Some(rest) = stored_hash.strip_prefix("{ARGON2ID}") {
        return verify_password_argon2id(password, rest).await;
    }
    if let Some(rest) = stored_hash.strip_prefix("{SHA512-CRYPT}") {
        let Some(after_prefix) = rest.strip_prefix("$6$") else {
            return Ok(false);
        };
        let (rounds, salt_part, body) = if let Some(r_rest) = after_prefix.strip_prefix("rounds=") {
            let Some((r_str, rem)) = r_rest.split_once('$') else {
                return Ok(false);
            };
            let Ok(r) = r_str.parse::<usize>() else {
                return Ok(false);
            };
            if !(1000..=100_000).contains(&r) {
                return Ok(false);
            }
            let Some((salt, hash)) = rem.split_once('$') else {
                return Ok(false);
            };
            (r, salt, hash)
        } else {
            let Some((salt, hash)) = after_prefix.split_once('$') else {
                return Ok(false);
            };
            (5000, salt, hash)
        };
        if salt_part.is_empty() || salt_part.len() > 16 || body.len() != 86 {
            return Ok(false);
        }
        let actual = sha512_crypt(password, salt_part, rounds);
        return Ok(constant_time_eq(actual.as_bytes(), rest.as_bytes()));
    }
    Ok(false)
}

// ---- RFC 4648 Base32 & TOTP (totp-rs) + Sealing + QR SVG -----------------

const BASE32_ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

pub fn encode_base32(bytes: &[u8]) -> String {
    let mut bits: u32 = 0;
    let mut value: u32 = 0;
    let mut out = String::new();
    for &b in bytes {
        value = (value << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            out.push(BASE32_ALPHABET[((value >> (bits - 5)) & 0x1f) as usize] as char);
            bits -= 5;
        }
    }
    if bits > 0 {
        out.push(BASE32_ALPHABET[((value << (5 - bits)) & 0x1f) as usize] as char);
    }
    out
}

pub fn decode_base32(input: &str) -> Result<Vec<u8>, ApiError> {
    let clean: String = input
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '=' && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if clean.is_empty() {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "base32 secret must not be empty",
        ));
    }
    let mut bits: u32 = 0;
    let mut value: u32 = 0;
    let mut out = Vec::with_capacity(clean.len() * 5 / 8);
    for ch in clean.bytes() {
        let Some(idx) = BASE32_ALPHABET.iter().position(|&b| b == ch) else {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "invalid base32 character in TOTP secret",
            ));
        };
        value = (value << 5) | (idx as u32);
        bits += 5;
        if bits >= 8 {
            out.push(((value >> (bits - 8)) & 0xff) as u8);
            bits -= 8;
        }
    }
    Ok(out)
}

pub fn generate_totp_secret() -> String {
    let mut raw = [0u8; 20];
    rand::rng().fill(&mut raw);
    encode_base32(&raw)
}

pub fn build_totp(
    secret_base32: &str,
    account_label: &str,
    issuer: &str,
) -> Result<totp_rs::Totp, ApiError> {
    let raw = decode_base32(secret_base32)?;
    Ok(TotpBuilder::new()
        .with_algorithm(TotpAlgorithm::SHA1)
        .with_digits(6)
        .with_skew(1)
        .with_step_duration(30)
        .with_secret(raw)
        .with_account_name(account_label.replace(':', "-"))
        .with_issuer(Some(issuer.replace(':', "-")))
        .build_noncompliant())
}

pub fn verify_totp_step(secret_base32: &str, code: &str, timestamp_sec: u64) -> Option<u64> {
    let clean = code.trim();
    if clean.len() != 6 || !clean.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let totp = build_totp(secret_base32, "user", "xPanel").ok()?;
    totp.check(clean, timestamp_sec)
}

/// Eight one-time recovery codes and the SHA-256 hashes that are stored in their place.
pub(crate) fn new_recovery_codes() -> (Vec<String>, Vec<String>) {
    (0..8)
        .map(|_| {
            let mut raw = [0u8; 5];
            rand::rng().fill(&mut raw);
            let code = format!("{}-{}", hex::encode(&raw[..3]), hex::encode(&raw[3..]))
                .to_ascii_uppercase();
            let hash = sha256_hex(&code);
            (code, hash)
        })
        .unzip()
}

pub fn seal_totp_secret(secret_base32: &str, server_secret: &str) -> Result<Vec<u8>, ApiError> {
    seal_secret_blob("totp-seal", secret_base32.as_bytes(), server_secret)
}

pub fn unseal_totp_secret(sealed: &[u8], server_secret: &str) -> Result<String, ApiError> {
    let bytes = unseal_secret_blob(
        "totp-seal",
        sealed,
        server_secret,
        (
            "two-factor key recovery is required; sealed TOTP secret could not be unsealed",
            ErrorCode::PreconditionFailed,
        ),
    )?;
    String::from_utf8(bytes).map_err(|_| {
        ApiError::unchanged(
            ErrorCode::PreconditionFailed,
            "sealed TOTP secret could not be decoded",
        )
    })
}

pub fn render_otpauth_qr_svg(uri: &str) -> String {
    // Deterministic compact ISO/IEC 18004 byte-mode QR SVG matching `totp-qr.ts`.
    const VERSIONS: &[(usize, usize, usize, usize, &[usize])] = &[
        (1, 19, 7, 1, &[]),
        (2, 34, 10, 1, &[6, 18]),
        (3, 55, 15, 1, &[6, 22]),
        (4, 80, 20, 1, &[6, 26]),
        (5, 108, 26, 1, &[6, 30]),
        (6, 136, 18, 2, &[6, 34]),
        (7, 156, 20, 2, &[6, 22, 38]),
        (8, 194, 24, 2, &[6, 24, 42]),
    ];
    let payload = uri.as_bytes();
    let Some(&(ver, data_cw, ec_cw, blocks, align)) =
        VERSIONS.iter().find(|&&(v, cap, _, _, _)| {
            let hdr_bits = 4 + if v <= 9 { 8 } else { 16 };
            (hdr_bits + payload.len() * 8).div_ceil(8) <= cap
        })
    else {
        return String::from(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 29 29\"></svg>",
        );
    };

    let mut gf_exp = [0u8; 512];
    let mut gf_log = [0u8; 256];
    let mut x = 1usize;
    for (i, slot) in gf_exp.iter_mut().take(255).enumerate() {
        *slot = x as u8;
        gf_log[x] = i as u8;
        x <<= 1;
        if x & 0x100 != 0 {
            x ^= 0x11d;
        }
    }
    for i in 255..512 {
        gf_exp[i] = gf_exp[i - 255];
    }
    let gf_mul = |a: u8, b: u8| -> u8 {
        if a == 0 || b == 0 {
            0
        } else {
            gf_exp[usize::from(gf_log[usize::from(a)]) + usize::from(gf_log[usize::from(b)])]
        }
    };
    let rs_encode = |data: &[u8], ec_len: usize| -> Vec<u8> {
        let mut poly = vec![1u8];
        for &root in gf_exp.iter().take(ec_len) {
            let mut next = vec![0u8; poly.len() + 1];
            for j in 0..poly.len() {
                next[j] ^= poly[j];
                next[j + 1] ^= gf_mul(poly[j], root);
            }
            poly = next;
        }
        let mut rem = vec![0u8; ec_len];
        for &byte in data {
            let factor = byte ^ rem[0];
            rem.copy_within(1.., 0);
            rem[ec_len - 1] = 0;
            if factor != 0 {
                for j in 0..ec_len {
                    rem[j] ^= gf_mul(poly[j + 1], factor);
                }
            }
        }
        rem
    };

    let mut bits = Vec::<u8>::new();
    let push_bits = |val: usize, len: usize, out: &mut Vec<u8>| {
        for shift in (0..len).rev() {
            out.push(((val >> shift) & 1) as u8);
        }
    };
    push_bits(0b0100, 4, &mut bits);
    push_bits(payload.len(), if ver <= 9 { 8 } else { 16 }, &mut bits);
    for &b in payload {
        push_bits(usize::from(b), 8, &mut bits);
    }
    let total_bits = data_cw * 8;
    let pad_zero_bits = 4.min(total_bits.saturating_sub(bits.len()));
    bits.resize(bits.len() + pad_zero_bits, 0);
    while !bits.len().is_multiple_of(8) {
        bits.push(0);
    }
    let mut codewords = Vec::with_capacity(data_cw);
    for chunk in bits.chunks(8) {
        let mut byte = 0u8;
        for &bit in chunk {
            byte = (byte << 1) | bit;
        }
        codewords.push(byte);
    }
    let pad = [0xec, 0x11];
    let mut pad_idx = 0;
    while codewords.len() < data_cw {
        codewords.push(pad[pad_idx % 2]);
        pad_idx += 1;
    }

    let base = data_cw / blocks;
    let rem_blocks = data_cw % blocks;
    let mut data_blocks = Vec::with_capacity(blocks);
    let mut ec_blocks = Vec::with_capacity(blocks);
    let mut offset = 0;
    for b in 0..blocks {
        let sz = base + if b >= blocks - rem_blocks { 1 } else { 0 };
        let blk = &codewords[offset..offset + sz];
        offset += sz;
        data_blocks.push(blk.to_vec());
        ec_blocks.push(rs_encode(blk, ec_cw));
    }
    let mut interleaved = Vec::with_capacity(data_cw + ec_cw * blocks);
    let max_data_len = data_blocks.iter().map(Vec::len).max().unwrap_or(0);
    for i in 0..max_data_len {
        for blk in &data_blocks {
            if let Some(&b) = blk.get(i) {
                interleaved.push(b);
            }
        }
    }
    for i in 0..ec_cw {
        for ec in &ec_blocks {
            if let Some(&b) = ec.get(i) {
                interleaved.push(b);
            }
        }
    }

    let size = 17 + ver * 4;
    let mut modules = vec![vec![false; size]; size];
    let mut fixed = vec![vec![false; size]; size];
    let set_mod =
        |r: isize, c: isize, val: bool, mods: &mut Vec<Vec<bool>>, fix: &mut Vec<Vec<bool>>| {
            if r >= 0 && (r as usize) < size && c >= 0 && (c as usize) < size {
                mods[r as usize][c as usize] = val;
                fix[r as usize][c as usize] = true;
            }
        };
    let finder = |r0: isize, c0: isize, mods: &mut Vec<Vec<bool>>, fix: &mut Vec<Vec<bool>>| {
        for r in -1..=7 {
            for c in -1..=7 {
                let dark = (0..=6).contains(&r)
                    && (0..=6).contains(&c)
                    && (r == 0
                        || r == 6
                        || c == 0
                        || c == 6
                        || ((2..=4).contains(&r) && (2..=4).contains(&c)));
                set_mod(r0 + r, c0 + c, dark, mods, fix);
            }
        }
    };
    finder(0, 0, &mut modules, &mut fixed);
    finder(0, (size - 7) as isize, &mut modules, &mut fixed);
    finder((size - 7) as isize, 0, &mut modules, &mut fixed);

    for &ar in align {
        for &ac in align {
            if fixed[ar][ac] {
                continue;
            }
            for dr in -2isize..=2 {
                for dc in -2isize..=2 {
                    let dark = dr.abs() == 2 || dc.abs() == 2 || (dr == 0 && dc == 0);
                    set_mod(
                        ar as isize + dr,
                        ac as isize + dc,
                        dark,
                        &mut modules,
                        &mut fixed,
                    );
                }
            }
        }
    }
    for i in 8..size - 8 {
        set_mod(6, i as isize, i % 2 == 0, &mut modules, &mut fixed);
        set_mod(i as isize, 6, i % 2 == 0, &mut modules, &mut fixed);
    }
    set_mod((size - 8) as isize, 8, true, &mut modules, &mut fixed);

    for i in 0..9 {
        if i != 6 {
            fixed[8][i] = true;
            fixed[i][8] = true;
        }
    }
    for i in 0..8 {
        fixed[8][size - 1 - i] = true;
        fixed[size - 1 - i][8] = true;
    }
    if ver >= 7 {
        let mut vb = ver << 12;
        for i in (12..=17).rev() {
            if (vb >> i) & 1 != 0 {
                vb ^= 0x1f25 << (i - 12);
            }
        }
        let vbits = (ver << 12) | vb;
        for i in 0..18 {
            let bit = ((vbits >> i) & 1) != 0;
            let a = i / 3;
            let b = size - 11 + (i % 3);
            set_mod(a as isize, b as isize, bit, &mut modules, &mut fixed);
            set_mod(b as isize, a as isize, bit, &mut modules, &mut fixed);
        }
    }

    let mut bit_stream = Vec::with_capacity(interleaved.len() * 8 + 7);
    for b in interleaved {
        for s in (0..8).rev() {
            bit_stream.push(((b >> s) & 1) != 0);
        }
    }
    let mut b_idx = 0usize;
    let mut dir: isize = -1;
    let mut col = (size - 1) as isize;
    while col > 0 {
        if col == 6 {
            col -= 1;
        }
        let mut row = if dir < 0 { (size - 1) as isize } else { 0 };
        while row >= 0 && row < size as isize {
            for dc in 0..2 {
                let c = (col - dc) as usize;
                let r = row as usize;
                if !fixed[r][c] {
                    let bit = bit_stream.get(b_idx).copied().unwrap_or(false);
                    b_idx += 1;
                    // Mask pattern 0: (r + c) % 2 == 0
                    modules[r][c] = bit ^ (r + c).is_multiple_of(2);
                }
            }
            row += dir;
        }
        dir = -dir;
        col -= 2;
    }

    // Format info for ECC Level L (0b01) + Mask 0 (0b000) -> 0x77c4 ^ 0x5412 = 0x77c4 (computed).
    let data = 0b01_000usize;
    let mut frem = data << 10;
    for i in (10..=14).rev() {
        if (frem >> i) & 1 != 0 {
            frem ^= 0x537 << (i - 10);
        }
    }
    let fmt = ((data << 10) | frem) ^ 0x5412;
    for i in 0..15 {
        let dark = ((fmt >> i) & 1) != 0;
        if i < 6 {
            modules[8][i] = dark;
        } else if i < 8 {
            modules[8][i + 1] = dark;
        } else {
            modules[8][size - 15 + i] = dark;
        }
        if i < 8 {
            modules[size - 1 - i][8] = dark;
        } else if i < 9 {
            modules[15 - i][8] = dark;
        } else {
            modules[14 - i][8] = dark;
        }
    }

    let quiet = 4;
    let vb_size = size + quiet * 2;
    let mut paths = String::new();
    for (r, row) in modules.iter().enumerate() {
        for (c, &is_dark) in row.iter().enumerate() {
            if is_dark {
                use std::fmt::Write;
                let _ = write!(paths, "M{},{}h1v1h-1z", c + quiet, r + quiet);
            }
        }
    }
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {vb_size} {vb_size}\" shape-rendering=\"crispEdges\" role=\"img\" aria-label=\"Two-factor enrollment QR code\"><rect width=\"100%\" height=\"100%\" fill=\"#ffffff\"/><path d=\"{paths}\" fill=\"#000000\"/></svg>"
    )
}

// ---- Query & JSON Field Helpers -------------------------------------------

fn query_map(raw: &str) -> HashMap<String, String> {
    url::form_urlencoded::parse(raw.as_bytes())
        .into_owned()
        .collect()
}

fn require_obj(body: &Option<Value>) -> Result<&Map<String, Value>, ApiError> {
    body.as_ref().and_then(Value::as_object).ok_or_else(|| {
        ApiError::unchanged(ErrorCode::Validation, "request body must be a JSON object")
    })
}

fn req_str<'a>(obj: &'a Map<String, Value>, field: &str) -> Result<&'a str, ApiError> {
    obj.get(field)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, format!("{field} is required")))
}

pub(crate) fn client_ip_or_loopback(state: &AppState, headers: &HeaderMap) -> String {
    state
        .extract_client_ip(headers)
        .unwrap_or_else(|| "127.0.0.1".to_owned())
}

fn user_agent_or_default(headers: &HeaderMap) -> String {
    headers
        .get("user-agent")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().chars().take(256).collect::<String>())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "xpanel-client".to_owned())
}

fn session_ttl_limits_for_state(state: &AppState) -> (i64, i64) {
    let limits = state.session_limits_sync();
    (limits.idle_ms, limits.absolute_ms)
}

fn compute_session_expiry_iso(state: &AppState) -> (String, u64) {
    let (_, abs_ms) = session_ttl_limits_for_state(state);
    let max_age_sec = (abs_ms.max(60_000) / 1000) as u64;
    (format_ms_iso(now_ms() + abs_ms), max_age_sec)
}

pub(crate) fn is_password_allowed(password: &str) -> Result<(), ApiError> {
    if password.len() < 8
        || password.len() > MAX_PASSWORD_BYTES
        || password.contains('\0')
        || password.contains('\r')
        || password.contains('\n')
    {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "password must be a single line of 8..1024 UTF-8 bytes",
        ));
    }
    Ok(())
}

fn build_auth_response_with_cookie(status: StatusCode, body: Value, cookie: String) -> Response {
    let mut resp = json_status(body, status);
    if let Ok(val) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().append(header::SET_COOKIE, val);
    }
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

async fn load_caller_personal_preferences(
    state: &AppState,
    caller: &CallerContext,
) -> Option<Value> {
    if caller.session_id.is_none()
        || caller.api_token_id.is_some()
        || !caller.mfa_verified
        || caller.force_password_change
    {
        return None;
    }
    let key = caller_preference_path(state, caller, Preference::Personal)
        .await
        .ok()?;
    let val = state.read_state_json(&key).await.ok().flatten();
    Some(val.unwrap_or_else(|| {
        json!({
            "locale": null,
            "noticePosition": "top-end",
            "notifications": {
                "disk": true,
                "bandwidth": true,
                "announcements": true
            },
            "onboardingDismissed": false,
            "timeZone": null
        })
    }))
}

async fn load_caller_admin_preferences(state: &AppState, caller: &CallerContext) -> Option<Value> {
    if !caller.is_root() && !caller.is_reseller() {
        return None;
    }
    let key = caller_preference_path(state, caller, Preference::Admin)
        .await
        .ok()?;
    state.read_state_json(&key).await.ok().flatten()
}

/// The file of the caller's `preference`, in the scope of the sign-in's owner: the account for
/// an account, team member or mailbox sign-in (a mailbox in its own folder), the reseller's
/// folder, or the server scope for root.
pub fn preference_state_path(
    store: &StateStore,
    caller: &CallerContext,
    preference: Preference,
) -> xpanel_core::Result<String> {
    let account = |id: &str| {
        store.get_account_by_id(id)?.ok_or_else(|| {
            xpanel_core::XpanelError::new(ErrorCode::NotFound, "the sign-in's account is gone")
        })
    };
    if let Some(ref team) = caller.team {
        let acc = account(&team.account_id)?;
        return Ok(paths::preference(
            Scope::Account(&acc.username),
            preference,
            &team.id,
        ));
    }
    if let (Some(mbx), Some(aid)) = (caller.mailbox.as_deref(), caller.account_id()) {
        let address = mbx.to_ascii_lowercase();
        let domain = address.rsplit_once('@').map(|(_, d)| d).ok_or_else(|| {
            xpanel_core::XpanelError::new(ErrorCode::Validation, "mailbox address has no domain")
        })?;
        let acc = account(aid)?;
        return Ok(paths::mailbox_preference(
            &acc.username,
            domain,
            &address,
            preference,
        ));
    }
    let pid = caller.principal_id().to_ascii_lowercase();
    match &caller.principal {
        xpanel_core::Principal::Root { .. } => {
            Ok(paths::preference(Scope::Server, preference, &pid))
        }
        xpanel_core::Principal::Reseller { id, .. } => {
            let reseller = store.get_reseller(id)?.ok_or_else(|| {
                xpanel_core::XpanelError::new(ErrorCode::NotFound, "the sign-in's reseller is gone")
            })?;
            Ok(paths::preference(
                Scope::Reseller(&reseller.username),
                preference,
                &pid,
            ))
        }
        xpanel_core::Principal::User { account_id, .. } => {
            let acc = account(account_id)?;
            Ok(paths::preference(
                Scope::Account(&acc.username),
                preference,
                &pid,
            ))
        }
    }
}

async fn caller_preference_path(
    state: &AppState,
    caller: &CallerContext,
    preference: Preference,
) -> Result<String, ApiError> {
    let store = state.store.clone();
    let caller = caller.clone();
    tokio::task::spawn_blocking(move || preference_state_path(&store, &caller, preference))
        .await
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "state read failed"))?
        .map_err(ApiError::from_xpanel)
}

async fn caller_to_me_json(
    state: &AppState,
    caller: &CallerContext,
    headers: &HeaderMap,
) -> Result<Value, ApiError> {
    let ep = state.entry_point();
    let caller_surface = ep.unwrap_or_else(|| {
        if caller.is_mailbox {
            EntryPoint::Xmail
        } else if caller.is_user() {
            EntryPoint::Xpanel
        } else {
            EntryPoint::Xwhm
        }
    });
    let secure_cookies = state.use_secure_cookies(headers, state.is_verified_https(headers), false);
    let session_tok = extract_session_token_from_headers_with_secure(headers, ep, secure_cookies);
    let csrf_token = match session_tok.as_deref() {
        Some(t) => {
            Some(derive_csrf_token(t, state.server_secret(), ep).map_err(ApiError::from_xpanel)?)
        }
        None => None,
    };
    let impersonation = caller.impersonator.as_ref().map(|imp| {
        json!({
            "target": caller.mailbox.as_deref().unwrap_or_else(|| caller.username()),
            "issuer": imp.login,
        })
    });
    let principal_val = if let Some(ref team) = caller.team {
        serde_json::to_value(team).unwrap_or(Value::Null)
    } else if caller.is_reseller() {
        let mut val = serde_json::to_value(&caller.principal).unwrap_or(Value::Null);
        if let Some(obj) = val.as_object_mut() {
            let store = state.store.clone();
            let rid = caller.principal_id().to_owned();
            if let Ok(Ok(Some(res))) =
                tokio::task::spawn_blocking(move || store.get_reseller(&rid)).await
            {
                obj.insert(
                    "resellerAcl".to_owned(),
                    serde_json::to_value(res.acl).unwrap_or_else(|_| json!([])),
                );
            }
        }
        val
    } else {
        serde_json::to_value(&caller.principal).unwrap_or(Value::Null)
    };
    let personal_prefs = load_caller_personal_preferences(state, caller).await;
    let admin_prefs = load_caller_admin_preferences(state, caller).await;
    let active_generation = if let Some(db) = state.db.as_ref() {
        let db_c = db.clone();
        tokio::task::spawn_blocking(move || {
            xpanel_db::repos::generations::latest_active_generation(&db_c)
        })
        .await
        .ok()
        .and_then(|r| r.ok())
        .flatten()
        .map(|g| {
            json!({
                "id": g.id.to_string(),
                "activatedAt": g.activated_at,
            })
        })
    } else {
        None
    };

    let mut out = json!({
        "surface": caller_surface,
        "principal": principal_val,
        "totpEnabled": if caller.team.is_some() { false } else { caller.totp_enabled },
        "mfaMode": state.mfa_mode(),
        "passwordChangeRequired": if caller.team.is_some() { false } else { caller.force_password_change },
        "mfaEnrollmentRequired": false,
        "csrfToken": csrf_token,
        "personalPreferences": personal_prefs,
        "adminPreferences": admin_prefs,
        "qualificationMode": state.qualification_mode(),
        "activeGeneration": active_generation,
    });
    if let Some(obj) = out.as_object_mut() {
        if caller_surface == EntryPoint::Xpanel
            && let Some(aid) = caller.account_id()
        {
            // A missing plan must not prevent a required password change. Hide all gated
            // pages until the account policy can be read; each operation rechecks it.
            let disabled = state.account_policy(aid).await.ok();
            let mut pages = xpanel_core::catalog::ACCOUNT_FEATURES
                .iter()
                .filter(|f| disabled.as_ref().is_none_or(|keys| keys.contains(&f.key)))
                .flat_map(|f| f.pages.iter().map(String::as_str))
                .collect::<std::collections::BTreeSet<_>>();
            if !disabled
                .as_deref()
                .is_some_and(crate::web_stats::reports_available)
            {
                pages.insert("web-statistics");
            }
            obj.insert("disabledPages".to_owned(), json!(pages));
            obj.insert("disabledFeatures".to_owned(), json!(disabled));
        }
        if let Some(ep_val) = ep {
            obj.insert(
                "entryPoint".to_owned(),
                serde_json::to_value(ep_val).unwrap_or(Value::Null),
            );
            obj.insert(
                "home".to_owned(),
                Value::String(crate::config::entry_point_home(ep_val).to_owned()),
            );
        }
        if let Some(ref mbx) = caller.mailbox {
            obj.insert("mailbox".to_owned(), Value::String(mbx.clone()));
        }
        if let Some(imp) = impersonation {
            obj.insert("impersonation".to_owned(), imp);
        }
    }
    Ok(out)
}

pub(crate) async fn check_login_lockout(
    state: &AppState,
    username: &str,
    ip: &str,
) -> Result<(), ApiError> {
    let Some(db) = state.db.as_ref() else {
        return Ok(());
    };
    let db = db.clone();
    let uname = username.to_owned();
    let ip_owned = ip.to_owned();
    let locked = tokio::task::spawn_blocking(move || {
        check_lockout(&db, Some(&uname), Some(&ip_owned), None)
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "lockout check failed"))?
    .map_err(ApiError::from_xpanel)?;

    if let Some(rec) = locked {
        let mut detail = BTreeMap::new();
        detail.insert("lockedOut".to_owned(), Value::Bool(true));
        detail.insert("lockedUntil".to_owned(), Value::String(rec.locked_until));
        return Err(ApiError::with_detail(
            ErrorCode::Forbidden,
            "too many failed sign-in attempts; try again later",
            detail,
        ));
    }
    Ok(())
}

pub(crate) async fn record_failed_login(
    state: &AppState,
    surface: LoginSurface,
    username: &str,
    ip: &str,
    reason: &str,
) {
    let Some(db) = state.db.as_ref() else {
        return;
    };
    let db = db.clone();
    let input = LoginFailureInput {
        username: username.to_owned(),
        ip: ip.to_owned(),
        limits: FailureLimits {
            threshold: 5,
            window_ms: 15 * 60_000,
            lockout_duration_ms: 15 * 60_000,
        },
        ip_limits: Some(FailureLimits {
            threshold: 25,
            window_ms: 15 * 60_000,
            lockout_duration_ms: 15 * 60_000,
        }),
        surface,
        reason: Some(reason.to_owned()),
        now: None,
    };
    let _ = tokio::task::spawn_blocking(move || record_login_failure(&db, &input)).await;
}

async fn record_successful_login_attempt(
    state: &AppState,
    surface: LoginSurface,
    username: &str,
    ip: &str,
) {
    let Some(db) = state.db.as_ref() else {
        return;
    };
    let db = db.clone();
    let uname = username.to_owned();
    let ip_owned = ip.to_owned();
    let _ = tokio::task::spawn_blocking(move || {
        let _ = record_login_attempt(&db, surface, &uname, &ip_owned, true, None, None);
        let _ = clear_lockout(&db, Some(&uname), None);
    })
    .await;
}

async fn load_public_branding(state: &AppState) -> Value {
    let Ok(Some(raw)) = state.read_state_json("server/panel/branding.json").await else {
        return json!({
            "companyName": "",
            "productName": "",
            "footerText": "",
            "hidePoweredBy": false,
            "primaryColor": "",
            "accentColor": "",
            "supportUrl": "",
            "supportEmail": "",
            "defaultTheme": "light",
            "defaultDensity": "comfortable",
            "logoUrl": null,
            "faviconUrl": null
        });
    };
    let obj = raw.as_object();
    let logo_sha = obj
        .and_then(|o| o.get("logo"))
        .and_then(|v| v.get("sha256"))
        .and_then(Value::as_str);
    let fav_sha = obj
        .and_then(|o| o.get("favicon"))
        .and_then(|v| v.get("sha256"))
        .and_then(Value::as_str);
    json!({
        "companyName": obj.and_then(|o| o.get("companyName")).and_then(Value::as_str).unwrap_or(""),
        "productName": obj.and_then(|o| o.get("productName")).and_then(Value::as_str).unwrap_or(""),
        "footerText": obj.and_then(|o| o.get("footerText")).and_then(Value::as_str).unwrap_or(""),
        "hidePoweredBy": obj.and_then(|o| o.get("hidePoweredBy")).and_then(Value::as_bool).unwrap_or(false),
        "primaryColor": obj.and_then(|o| o.get("primaryColor")).and_then(Value::as_str).unwrap_or(""),
        "accentColor": obj.and_then(|o| o.get("accentColor")).and_then(Value::as_str).unwrap_or(""),
        "supportUrl": obj.and_then(|o| o.get("supportUrl")).and_then(Value::as_str).unwrap_or(""),
        "supportEmail": obj.and_then(|o| o.get("supportEmail")).and_then(Value::as_str).unwrap_or(""),
        "defaultTheme": obj.and_then(|o| o.get("defaultTheme")).and_then(Value::as_str).unwrap_or("light"),
        "defaultDensity": obj.and_then(|o| o.get("defaultDensity")).and_then(Value::as_str).unwrap_or("comfortable"),
        "logoUrl": logo_sha.map(|s| format!("/branding/logo?v={}", &s[..s.len().min(16)])),
        "faviconUrl": fav_sha.map(|s| format!("/branding/favicon?v={}", &s[..s.len().min(16)])),
    })
}

async fn load_external_providers(state: &AppState) -> Vec<Value> {
    let Ok(Some(val)) = state
        .read_state_json("server/panel/external-auth.json")
        .await
    else {
        return Vec::new();
    };
    val.get("providers")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter(|p| p.get("enabled").and_then(Value::as_bool) == Some(true))
                .map(|p| {
                    json!({
                        "id": p.get("id").and_then(Value::as_str).unwrap_or(""),
                        "label": p.get("label").and_then(Value::as_str).unwrap_or(""),
                        "surfaces": p.get("surfaces").cloned().unwrap_or_else(|| json!([])),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

pub async fn handle_auth_op(
    state: &AppState,
    op: &str,
    headers: &HeaderMap,
    query: &str,
    body: Option<Value>,
) -> Result<Response, ApiError> {
    match op {
        "context" => handle_auth_context(state, headers, query).await,
        "login" => handle_auth_login(state, headers, &body).await,
        "team-password" => handle_team_password_set(state, headers, &body).await,
        "logout" => handle_auth_logout(state, headers).await,
        "me" => handle_auth_me(state, headers).await,
        "change-password" | "password" => handle_change_password(state, headers, &body).await,
        "2fa-setup" | "mfa-setup" => handle_2fa_setup(state, headers, &body).await,
        "2fa-enable" | "mfa-enable" => handle_2fa_enable(state, headers, &body).await,
        "2fa-verify" | "mfa-verify" => handle_2fa_verify(state, headers, &body, false).await,
        "mfa-recovery" => handle_2fa_verify(state, headers, &body, true).await,
        "2fa-disable" | "mfa-disable" => handle_2fa_disable(state, headers, &body).await,
        "security-questions-get" => handle_sq_get(state, headers).await,
        "security-questions-put" => handle_sq_put(state, headers, &body).await,
        "security-questions-addresses" => handle_sq_addresses(state, headers, &body).await,
        "oidc-start-get" => handle_oidc_start(state, headers, query, None).await,
        "oidc-start-post" => handle_oidc_start(state, headers, query, body.as_ref()).await,
        "oidc-callback" => handle_oidc_callback(state, headers, query).await,
        "oidc-pending-get" => handle_oidc_pending_get(state, headers, query).await,
        "oidc-pending-post" => handle_oidc_pending_post(state, headers, &body).await,
        "external-identities-list" => handle_ext_ids_list(state, headers).await,
        "external-identities-start" => handle_ext_ids_start(state, headers, &body).await,
        "external-identities-delete" => handle_ext_ids_delete(state, headers, &body).await,
        "handoff-xpanel" => issue_xpanel_handoff(state, headers, body.as_ref()).await,
        "handoff-xmail" => issue_xmail_handoff(state, headers, body.as_ref()).await,
        "sessions-list" => handle_sessions_list(state, headers).await,
        "sessions-revoke" => handle_sessions_revoke(state, headers, query, &body).await,
        "sessions-revoke-others" => handle_sessions_revoke_others(state, headers).await,
        "api-tokens-list" => handle_api_tokens_list(state, headers).await,
        "api-tokens-create" => handle_api_tokens_create(state, headers, &body).await,
        "api-tokens-revoke" => handle_api_tokens_revoke(state, headers, query, &body).await,
        "personal-preferences-get" => {
            handle_preferences_get(state, headers, Preference::Personal).await
        }
        "personal-preferences-put" => {
            handle_preferences_put(state, headers, Preference::Personal, &body).await
        }
        other => Err(ApiError::unchanged(
            ErrorCode::NotFound,
            format!("unsupported auth operation: {other}"),
        )),
    }
}

async fn handle_auth_context(
    state: &AppState,
    headers: &HeaderMap,
    query: &str,
) -> Result<Response, ApiError> {
    let ip = client_ip_or_loopback(state, headers);
    if !state.auth_cache.allow_context_request(&ip).await {
        return Err(ApiError::custom_status(
            StatusCode::TOO_MANY_REQUESTS,
            "RATE_LIMITED",
            "too many authentication context requests",
        ));
    }
    let q = query_map(query);
    let surface = state.entry_point().unwrap_or(EntryPoint::Xpanel);
    let handoff_failed = q.get("handoff").map(String::as_str) == Some("failed");
    let branding = load_public_branding(state).await;
    let providers = load_external_providers(state).await;
    let support_email = branding
        .get("supportEmail")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let support_url = branding
        .get("supportUrl")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let panel_settings = state
        .read_state_json("server/panel/settings.json")
        .await
        .ok()
        .flatten();
    let offline_mode = panel_settings
        .as_ref()
        .and_then(|v| v.get("offlineMode"))
        .and_then(Value::as_bool)
        .unwrap_or(state.config.offline_mode);
    let offline_message = panel_settings
        .as_ref()
        .and_then(|v| v.get("offlineMessage"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    // The languages policy (Server > Languages) decides what the panels offer and their default.
    let store = state.store.clone();
    let (offered_locales, default_locale) =
        tokio::task::spawn_blocking(move || crate::panel_languages::offered(&store))
            .await
            .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "state read failed"))?
            .map_err(ApiError::from_xpanel)?;
    let _core_shape = AuthContextResponse {
        surface,
        entry_point: surface,
        mfa_mode: state.mfa_mode().to_owned(),
        offline_mode,
        handoff_failed,
    };
    let mut resp = json_response(json!({
        "surface": surface,
        "entryPoint": surface,
        "mfaMode": state.mfa_mode(),
        "supportEmail": support_email,
        "supportUrl": support_url,
        "publicOrigin": state.public_origin(),
        "defaultLocale": default_locale,
        "offeredLocales": offered_locales,
        "externalProviders": providers,
        "branding": branding,
        "offlineMode": offline_mode,
        "offlineMessage": offline_message,
        "handoffFailed": handoff_failed,
    }));
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(resp)
}

async fn handle_auth_login(
    state: &AppState,
    headers: &HeaderMap,
    body: &Option<Value>,
) -> Result<Response, ApiError> {
    let obj = require_obj(body)?;
    let ip = client_ip_or_loopback(state, headers);
    let ua = user_agent_or_default(headers);
    let ep = state.entry_point();

    // Support OIDC pending completion redemption inside login or dedicated endpoint.
    if obj.contains_key("external") {
        if obj.get("external").and_then(Value::as_bool) != Some(true)
            || obj.contains_key("username")
            || obj.contains_key("password")
        {
            return Err(ApiError::unchanged(
                ErrorCode::Validation,
                "an external sign-in carries no username or password",
            ));
        }
        let tok = extract_oidc_pending_token(headers).ok_or_else(|| {
            ApiError::unchanged(
                ErrorCode::Unauthenticated,
                "external sign-in session not found or expired",
            )
        })?;
        return redeem_oidc_login_token(state, headers, &tok, obj).await;
    }
    if let Some(oidc_token) = obj.get("oidcToken").and_then(Value::as_str) {
        return redeem_oidc_login_token(state, headers, oidc_token, obj).await;
    }

    let username_raw = req_str(obj, "username")?.trim();
    let password = req_str(obj, "password")?;
    let totp_code = obj.get("totpCode").and_then(Value::as_str).map(str::trim);
    let recovery_code = obj
        .get("recoveryCode")
        .and_then(Value::as_str)
        .map(str::trim);

    // 1. xMail listener: authenticates real mailbox address via Agent /mail/verify-mailbox-credential.
    if ep == Some(EntryPoint::Xmail) {
        let mailbox = username_raw.to_ascii_lowercase();
        check_login_lockout(state, &mailbox, &ip).await?;
        if !mailbox.contains('@') || mailbox.len() > 254 {
            record_failed_login(
                state,
                LoginSurface::Webmail,
                &mailbox,
                &ip,
                "invalid_mailbox",
            )
            .await;
            let _ = verify_password_argon2id(password, DUMMY_PASSWORD_HASH).await;
            return Err(ApiError::unchanged(
                ErrorCode::Unauthenticated,
                "invalid mailbox credentials",
            ));
        }

        let service_user = state
            .find_service_user_by_login(&mailbox)
            .await?
            .filter(|su| su.services.email);
        let Some(su) = service_user else {
            record_failed_login(
                state,
                LoginSurface::Webmail,
                &mailbox,
                &ip,
                "unknown_mailbox",
            )
            .await;
            let _ = verify_password_argon2id(password, DUMMY_PASSWORD_HASH).await;
            return Err(ApiError::unchanged(
                ErrorCode::Unauthenticated,
                "invalid mailbox credentials",
            ));
        };

        let verified = verify_service_password(password, &su.password_hash).await?;
        if !verified {
            record_failed_login(state, LoginSurface::Webmail, &mailbox, &ip, "bad_password").await;
            return Err(ApiError::unchanged(
                ErrorCode::Unauthenticated,
                "invalid mailbox credentials",
            ));
        }

        let acct = state
            .read_account_by_id(&su.account_id)
            .await?
            .ok_or_else(|| {
                ApiError::unchanged(ErrorCode::Forbidden, "hosting account is unavailable")
            })?;
        if acct.status != AccountStatus::Active {
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "hosting account is suspended or terminating",
            ));
        }

        let db = state.require_db()?;
        let su_login_hash = sha256_hex(&format!("mailbox:{mailbox}"));
        let mailbox_username = format!("mbx{}", &su_login_hash[..28]);
        let principal =
            find_or_provision_mailbox_principal(&db, &mailbox_username, &acct.id).await?;
        let mfa_verified = verify_mailbox_second_factor(
            state,
            &db,
            &principal,
            &mailbox,
            &ip,
            totp_code,
            recovery_code,
        )
        .await?;

        let raw_token = random_token_b64url(32);
        let token_hash = session_token_hash(&raw_token, ep);
        let (expires_at, max_age_sec) = compute_session_expiry_iso(state);
        let sess = tokio::task::spawn_blocking({
            let db = db.clone();
            let p = principal.clone();
            let ip_c = ip.clone();
            let ua_c = ua.clone();
            move || {
                create_authenticated_session(
                    &db,
                    &AuthenticatedSessionInput {
                        session: NewSession {
                            principal_id: p.id,
                            token_hash,
                            expires_at,
                            ip: Some(ip_c),
                            user_agent: Some(ua_c),
                            mfa_verified,
                            impersonator: None,
                        },
                        expected_password_hash: p.password_hash,
                        expected_totp_enabled: p.totp_enabled,
                        expected_sealed_secret: p.totp_secret_enc,
                    },
                )
            }
        })
        .await
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "session worker failed"))?
        .map_err(ApiError::from_xpanel)?
        .ok_or_else(|| {
            ApiError::unchanged(ErrorCode::Unauthenticated, "session creation failed")
        })?;

        let sealed_pw = seal_mailbox_password(password, state.server_secret())?;
        let sid_c = sess.id.clone();
        let mbx_c = mailbox.clone();
        let suid_c = su.id.clone();
        let aid_c = acct.id.clone();
        tokio::task::spawn_blocking({
            let db = db.clone();
            move || save_mailbox_session(&db, &sid_c, &mbx_c, &suid_c, &aid_c, &sealed_pw)
        })
        .await
        .map_err(|_| {
            ApiError::unchanged(
                ErrorCode::ServiceUnavailable,
                "mailbox session worker failed",
            )
        })?
        .map_err(ApiError::from_xpanel)?;

        record_successful_login_attempt(state, LoginSurface::Webmail, &mailbox, &ip).await;
        let csrf_token = derive_csrf_token(&raw_token, state.server_secret(), ep)
            .map_err(ApiError::from_xpanel)?;
        let cookie = format_session_cookie(
            &raw_token,
            ep,
            state.use_secure_cookies(headers, false, false),
            max_age_sec,
        );
        let _ = state
            .emit_audit(
                NewAuditEntry {
                    actor: mailbox.clone(),
                    action: "auth.login".to_owned(),
                    target: format!("mailbox:{mailbox}"),
                    detail: BTreeMap::new(),
                    outcome: xpanel_core::AuditOutcome::Ok,
                    principal_id: Some(principal.id.clone()),
                    ip: Some(ip),
                },
                None,
            )
            .await;
        let principal_out = crate::session::principal_from_parts(
            principal.kind.as_str(),
            &principal.id,
            &principal.username,
            principal.account_id.as_deref(),
        )?;
        let mut payload = json!({
            "principal": principal_out,
            "mailbox": mailbox,
            "session": {
                "id": sess.id,
                "expiresAt": sess.expires_at,
                "mfaVerified": sess.mfa_verified,
            },
            "csrfToken": csrf_token,
            "totpEnabled": principal.totp_enabled,
            "mfaMode": state.mfa_mode(),
            "passwordChangeRequired": false,
            "mfaEnrollmentRequired": false,
        });
        if let (Some(ep_val), Some(obj_mut)) = (ep, payload.as_object_mut()) {
            obj_mut.insert(
                "entryPoint".to_owned(),
                serde_json::to_value(ep_val).unwrap_or(Value::Null),
            );
            obj_mut.insert(
                "home".to_owned(),
                Value::String(crate::config::entry_point_home(ep_val).to_owned()),
            );
        }
        return Ok(build_auth_response_with_cookie(
            StatusCode::OK,
            payload,
            cookie,
        ));
    }

    // 2. Team sign-in on xPanel when login contains `@` (`member@primaryDomain`).
    let login_lower = username_raw.to_ascii_lowercase();
    if login_lower.contains('@') {
        if ep == Some(EntryPoint::Xwhm) {
            record_failed_login(
                state,
                LoginSurface::Panel,
                &login_lower,
                &ip,
                "wrong_surface",
            )
            .await;
            let _ = verify_password_argon2id(password, DUMMY_PASSWORD_HASH).await;
            return Err(ApiError::unchanged(
                ErrorCode::Unauthenticated,
                "invalid credentials",
            ));
        }
        return handle_team_login(state, headers, &login_lower, password, &ip, &ua).await;
    }

    // 3. Standard Principal sign-in (root / reseller on xWHM, account owner on xPanel).
    check_login_lockout(state, &login_lower, &ip).await?;
    let db = state.require_db()?;
    let maybe_principal = tokio::task::spawn_blocking({
        let db = db.clone();
        let u = login_lower.clone();
        move || find_principal_by_username(&db, &u)
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "principal lookup failed"))?
    .map_err(ApiError::from_xpanel)?;

    let Some(principal) = maybe_principal else {
        record_failed_login(
            state,
            LoginSurface::Panel,
            &login_lower,
            &ip,
            "unknown_user",
        )
        .await;
        let _ = verify_password_argon2id(password, DUMMY_PASSWORD_HASH).await;
        return Err(ApiError::unchanged(
            ErrorCode::Unauthenticated,
            "invalid credentials",
        ));
    };

    let mut principal = principal;
    let pw_ok = verify_password_argon2id(password, &principal.password_hash).await?
        || (!principal.disabled && adopt_moved_password(state, &mut principal, password).await?);
    if !pw_ok || principal.disabled {
        record_failed_login(
            state,
            LoginSurface::Panel,
            &login_lower,
            &ip,
            "bad_password",
        )
        .await;
        return Err(ApiError::unchanged(
            ErrorCode::Unauthenticated,
            "invalid credentials",
        ));
    }

    if let Some(surface) = ep {
        let kind_str = principal.kind.as_str();
        if !entry_point_admits_principal(surface, kind_str, &principal.username) {
            record_failed_login(
                state,
                LoginSurface::Panel,
                &login_lower,
                &ip,
                "wrong_entry_point",
            )
            .await;
            return Err(ApiError::unchanged(
                ErrorCode::Forbidden,
                "this account cannot sign in on this entry point",
            ));
        }
    }

    // Check Security Questions challenge if enabled and client IP is not yet verified.
    if let Some(challenge_resp) =
        maybe_require_security_questions(state, &db, &principal, &ip, obj).await?
    {
        return Ok(challenge_resp);
    }

    let mfa_mode = state.mfa_mode();
    let mfa_active =
        mfa_mode != "disabled" && principal.totp_enabled && principal.totp_secret_enc.is_some();

    let mut mfa_verified = !mfa_active;
    if mfa_active {
        if let Some(code) = totp_code.filter(|s| !s.is_empty()) {
            let sealed = principal.totp_secret_enc.as_ref().ok_or_else(|| {
                ApiError::unchanged(ErrorCode::PreconditionFailed, "TOTP secret missing")
            })?;
            let secret = unseal_totp_secret(sealed, state.server_secret())?;
            let now_sec = (now_ms() / 1000).max(0) as u64;
            let Some(step) = verify_totp_step(&secret, code, now_sec) else {
                record_failed_login(state, LoginSurface::Panel, &login_lower, &ip, "bad_totp")
                    .await;
                return Err(ApiError::unchanged(
                    ErrorCode::Unauthenticated,
                    "invalid two-factor authentication code",
                ));
            };
            let consumed = tokio::task::spawn_blocking({
                let db = db.clone();
                let pid = principal.id.clone();
                let sec = sealed.clone();
                move || consume_totp_step(&db, &pid, step, &sec)
            })
            .await
            .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "TOTP check failed"))?
            .map_err(ApiError::from_xpanel)?;
            if !consumed {
                return Err(ApiError::unchanged(
                    ErrorCode::Unauthenticated,
                    "two-factor code was already used",
                ));
            }
            mfa_verified = true;
        } else if let Some(rec) = recovery_code.filter(|s| !s.is_empty()) {
            let rec_hash = sha256_hex(&rec.to_ascii_uppercase());
            let consumed = tokio::task::spawn_blocking({
                let db = db.clone();
                let pid = principal.id.clone();
                let sec = principal.totp_secret_enc.clone();
                move || consume_recovery_hash(&db, &pid, &rec_hash, sec.as_deref())
            })
            .await
            .map_err(|_| {
                ApiError::unchanged(ErrorCode::ServiceUnavailable, "recovery check failed")
            })?
            .map_err(ApiError::from_xpanel)?;
            if !consumed {
                record_failed_login(
                    state,
                    LoginSurface::Panel,
                    &login_lower,
                    &ip,
                    "bad_recovery",
                )
                .await;
                return Err(ApiError::unchanged(
                    ErrorCode::Unauthenticated,
                    "invalid recovery code",
                ));
            }
            mfa_verified = true;
        } else {
            let mut detail = BTreeMap::new();
            detail.insert("mfaRequired".to_owned(), Value::Bool(true));
            detail.insert("stateChanged".to_owned(), Value::Bool(false));
            return Err(ApiError::with_detail(
                ErrorCode::Unauthenticated,
                "two-factor authentication code required",
                detail,
            ));
        }
    }

    let raw_token = random_token_b64url(32);
    let token_hash = session_token_hash(&raw_token, ep);
    let (expires_at, max_age_sec) = compute_session_expiry_iso(state);
    let created = tokio::task::spawn_blocking({
        let db = db.clone();
        let p = principal.clone();
        let ip_c = ip.clone();
        let ua_c = ua.clone();
        move || {
            let sess = create_authenticated_session(
                &db,
                &AuthenticatedSessionInput {
                    session: NewSession {
                        principal_id: p.id.clone(),
                        token_hash,
                        expires_at,
                        ip: Some(ip_c),
                        user_agent: Some(ua_c),
                        mfa_verified,
                        impersonator: None,
                    },
                    expected_password_hash: p.password_hash.clone(),
                    expected_totp_enabled: p.totp_enabled,
                    expected_sealed_secret: p.totp_secret_enc.clone(),
                },
            )?;
            let _ = record_login(&db, &p.id);
            Ok::<_, xpanel_core::XpanelError>(sess)
        }
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "session creation failed"))?
    .map_err(ApiError::from_xpanel)?
    .ok_or_else(|| ApiError::unchanged(ErrorCode::Unauthenticated, "session creation rejected"))?;

    record_successful_login_attempt(state, LoginSurface::Panel, &login_lower, &ip).await;
    let csrf_token =
        derive_csrf_token(&raw_token, state.server_secret(), ep).map_err(ApiError::from_xpanel)?;
    let cookie = format_session_cookie(
        &raw_token,
        ep,
        state.use_secure_cookies(headers, false, false),
        max_age_sec,
    );
    let _ = state
        .emit_audit(
            NewAuditEntry {
                actor: principal.username.clone(),
                action: "auth.login".to_owned(),
                target: format!("principal:{}", principal.username),
                detail: BTreeMap::from([(
                    "sessionId".to_owned(),
                    Value::String(created.id.clone()),
                )]),
                outcome: xpanel_core::AuditOutcome::Ok,
                principal_id: Some(principal.id.clone()),
                ip: Some(ip),
            },
            None,
        )
        .await;

    let principal_out = crate::session::principal_from_parts(
        principal.kind.as_str(),
        &principal.id,
        &principal.username,
        principal.account_id.as_deref(),
    )?;
    let mut payload = json!({
        "principal": principal_out,
        "session": {
            "id": created.id,
            "expiresAt": created.expires_at,
            "mfaVerified": created.mfa_verified,
        },
        "csrfToken": csrf_token,
        "totpEnabled": principal.totp_enabled,
        "mfaMode": mfa_mode,
        "passwordChangeRequired": principal.force_password_change,
        "mfaEnrollmentRequired": false,
    });
    if let (Some(ep_val), Some(obj_mut)) = (ep, payload.as_object_mut()) {
        obj_mut.insert(
            "entryPoint".to_owned(),
            serde_json::to_value(ep_val).unwrap_or(Value::Null),
        );
        obj_mut.insert(
            "home".to_owned(),
            Value::String(crate::config::entry_point_home(ep_val).to_owned()),
        );
    }
    Ok(build_auth_response_with_cookie(
        StatusCode::OK,
        payload,
        cookie,
    ))
}

/// The mailbox's TOTP or one recovery code, checked after its password was accepted. Owner
/// decision D5: the second factor guards xMail sign-in only, so IMAP, POP3 and SMTP keep the
/// password. An enrolled mailbox signs in only with a fresh factor; development mode turns
/// enforcement off exactly as it does for panel principals.
async fn verify_mailbox_second_factor(
    state: &AppState,
    db: &std::sync::Arc<xpanel_db::client::Db>,
    principal: &PrincipalRecord,
    mailbox: &str,
    ip: &str,
    totp_code: Option<&str>,
    recovery_code: Option<&str>,
) -> Result<bool, ApiError> {
    if state.mfa_mode() == "disabled" || !principal.totp_enabled {
        return Ok(true);
    }
    let sealed = principal.totp_secret_enc.as_deref().ok_or_else(|| {
        ApiError::unchanged(
            ErrorCode::PreconditionFailed,
            "two-factor key recovery is required",
        )
    })?;
    let code = totp_code.filter(|c| !c.is_empty());
    let recovery = recovery_code.filter(|c| !c.is_empty());
    let reason = match (code, recovery) {
        (None, None) => {
            let mut detail = BTreeMap::new();
            detail.insert("mfaRequired".to_owned(), Value::Bool(true));
            detail.insert("stateChanged".to_owned(), Value::Bool(false));
            return Err(ApiError::with_detail(
                ErrorCode::Unauthenticated,
                "two-factor authentication code required",
                detail,
            ));
        }
        (Some(_), _) => "invalid_totp",
        (None, Some(_)) => "invalid_recovery_code",
    };
    if consume_second_factor(state, db, &principal.id, sealed, code, recovery).await? {
        return Ok(true);
    }
    record_failed_login(state, LoginSurface::Webmail, mailbox, ip, reason).await;
    let mut detail = BTreeMap::new();
    detail.insert("reason".to_owned(), Value::String(reason.to_owned()));
    detail.insert("stateChanged".to_owned(), Value::Bool(false));
    Err(ApiError::with_detail(
        ErrorCode::Unauthenticated,
        if code.is_some() {
            "invalid two-factor authentication code"
        } else {
            "invalid recovery code"
        },
        detail,
    ))
}

async fn find_or_provision_mailbox_principal(
    db: &xpanel_db::client::Db,
    mailbox_username: &str,
    account_id: &str,
) -> Result<PrincipalRecord, ApiError> {
    let db_c = db.clone();
    let uname = mailbox_username.to_owned();
    let aid = account_id.to_owned();
    let existing = tokio::task::spawn_blocking(move || find_principal_by_username(&db_c, &uname))
        .await
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "principal lookup failed"))?
        .map_err(ApiError::from_xpanel)?;
    if let Some(p) = existing {
        return Ok(p);
    }
    let db_c2 = db.clone();
    let uname2 = mailbox_username.to_owned();
    tokio::task::spawn_blocking(move || {
        xpanel_db::repos::principals::create_user_principal(
            &db_c2,
            None,
            &uname2,
            DUMMY_PASSWORD_HASH,
            &aid,
            Some(false),
            false,
        )
    })
    .await
    .map_err(|_| {
        ApiError::unchanged(
            ErrorCode::ServiceUnavailable,
            "mailbox principal provision failed",
        )
    })?
    .map_err(ApiError::from_xpanel)
}

async fn handle_team_login(
    state: &AppState,
    headers: &HeaderMap,
    login: &str,
    password: &str,
    ip: &str,
    ua: &str,
) -> Result<Response, ApiError> {
    check_login_lockout(state, login, ip).await?;
    let Some((member_user, domain)) = login.split_once('@') else {
        let _ = verify_password_argon2id(password, DUMMY_PASSWORD_HASH).await;
        return Err(ApiError::unchanged(
            ErrorCode::Unauthenticated,
            "invalid credentials",
        ));
    };
    let Some((account_id, member_id, owner_username)) =
        state.find_team_member_by_login(member_user, domain).await?
    else {
        record_failed_login(state, LoginSurface::Panel, login, ip, "unknown_team_member").await;
        let _ = verify_password_argon2id(password, DUMMY_PASSWORD_HASH).await;
        return Err(ApiError::unchanged(
            ErrorCode::Unauthenticated,
            "invalid credentials",
        ));
    };

    let db = state.require_db()?;
    let cred = tokio::task::spawn_blocking({
        let db = db.clone();
        let mid = member_id.clone();
        move || get_team_credential(&db, &mid)
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "team lookup failed"))?
    .map_err(ApiError::from_xpanel)?;

    let Some(cred_rec) = cred else {
        record_failed_login(state, LoginSurface::Panel, login, ip, "no_team_credential").await;
        let _ = verify_password_argon2id(password, DUMMY_PASSWORD_HASH).await;
        return Err(ApiError::unchanged(
            ErrorCode::Unauthenticated,
            "invalid credentials",
        ));
    };
    let Some(pw_hash) = cred_rec.password_hash.clone() else {
        record_failed_login(state, LoginSurface::Panel, login, ip, "no_password_set").await;
        let _ = verify_password_argon2id(password, DUMMY_PASSWORD_HASH).await;
        return Err(ApiError::unchanged(
            ErrorCode::Unauthenticated,
            "invalid credentials",
        ));
    };

    if !verify_password_argon2id(password, &pw_hash).await? {
        record_failed_login(state, LoginSurface::Panel, login, ip, "bad_password").await;
        return Err(ApiError::unchanged(
            ErrorCode::Unauthenticated,
            "invalid credentials",
        ));
    }

    let owner = tokio::task::spawn_blocking({
        let db = db.clone();
        let uname = owner_username.clone();
        move || find_principal_by_username(&db, &uname)
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "owner lookup failed"))?
    .map_err(ApiError::from_xpanel)?
    .ok_or_else(|| ApiError::unchanged(ErrorCode::Unauthenticated, "account owner unavailable"))?;

    if owner.disabled || owner.force_password_change {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "team access is temporarily unavailable",
        ));
    }

    let raw_token = random_token_b64url(32);
    let ep = state.entry_point();
    let token_hash = session_token_hash(&raw_token, ep);
    let (expires_at, max_age_sec) = compute_session_expiry_iso(state);
    let created = tokio::task::spawn_blocking({
        let db = db.clone();
        let mid = member_id.clone();
        let aid = account_id.clone();
        let oid = owner.id.clone();
        let l = login.to_owned();
        let th = token_hash;
        let exp = expires_at;
        let ip_s = ip.to_owned();
        let ua_s = ua.to_owned();
        move || {
            create_team_session(
                &db,
                &NewTeamSession {
                    member_id: mid,
                    account_id: aid,
                    owner_principal_id: oid,
                    login: l,
                    token_hash: th,
                    expected_password_hash: pw_hash,
                    ip: Some(ip_s),
                    user_agent: Some(ua_s),
                    now: None,
                    expires_at: exp,
                },
            )
        }
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "team session worker failed"))?
    .map_err(ApiError::from_xpanel)?
    .ok_or_else(|| ApiError::unchanged(ErrorCode::Unauthenticated, "team session rejected"))?;

    record_successful_login_attempt(state, LoginSurface::Panel, login, ip).await;
    let csrf_token =
        derive_csrf_token(&raw_token, state.server_secret(), ep).map_err(ApiError::from_xpanel)?;
    let cookie = format_session_cookie(
        &raw_token,
        ep,
        state.use_secure_cookies(headers, false, false),
        max_age_sec,
    );
    let _ = state
        .emit_audit(
            NewAuditEntry {
                actor: login.to_owned(),
                action: "team.login".to_owned(),
                target: format!("team:{member_id}"),
                detail: BTreeMap::from([(
                    "sessionId".to_owned(),
                    Value::String(created.id.clone()),
                )]),
                outcome: xpanel_core::AuditOutcome::Ok,
                principal_id: Some(owner.id.clone()),
                ip: Some(ip.to_owned()),
            },
            None,
        )
        .await;

    let store_c = state.store.clone();
    let aid_c = account_id.clone();
    let mid_c = member_id.clone();
    let roles = tokio::task::spawn_blocking(move || store_c.get_account_team(&aid_c))
        .await
        .ok()
        .and_then(|r| r.ok())
        .and_then(|tf| tf.members.into_iter().find(|m| m.id == mid_c))
        .map(|m| m.roles)
        .unwrap_or_default();
    let team_principal = xpanel_core::TeamPrincipal {
        kind: "team".to_owned(),
        id: member_id,
        username: member_user.to_owned(),
        login: login.to_owned(),
        account_id,
        roles,
    };
    let mut payload = json!({
        "principal": team_principal,
        "session": {
            "id": created.id,
            "expiresAt": created.expires_at,
            "mfaVerified": true,
        },
        "csrfToken": csrf_token,
        "totpEnabled": false,
        "mfaMode": state.mfa_mode(),
        "passwordChangeRequired": false,
        "mfaEnrollmentRequired": false,
    });
    if let (Some(ep_val), Some(obj_mut)) = (ep, payload.as_object_mut()) {
        obj_mut.insert(
            "entryPoint".to_owned(),
            serde_json::to_value(ep_val).unwrap_or(Value::Null),
        );
        obj_mut.insert(
            "home".to_owned(),
            Value::String(crate::config::entry_point_home(ep_val).to_owned()),
        );
    }
    Ok(build_auth_response_with_cookie(
        StatusCode::OK,
        payload,
        cookie,
    ))
}

async fn maybe_require_security_questions(
    state: &AppState,
    db: &xpanel_db::client::Db,
    principal: &PrincipalRecord,
    ip: &str,
    obj: &Map<String, Value>,
) -> Result<Option<Response>, ApiError> {
    if state.trusted_local_only() || ip == "127.0.0.1" || ip == "::1" {
        return Ok(None);
    }
    let db_c = db.clone();
    let pid = principal.id.clone();
    let (questions, verified_ips) = tokio::task::spawn_blocking(move || {
        let qs = list_security_questions(&db_c, &pid)?;
        let ips = list_verified_ips(&db_c, &pid)?;
        Ok::<_, xpanel_core::XpanelError>((qs, ips))
    })
    .await
    .map_err(|_| {
        ApiError::unchanged(
            ErrorCode::ServiceUnavailable,
            "security questions lookup failed",
        )
    })?
    .map_err(ApiError::from_xpanel)?;

    if questions.is_empty() || verified_ips.iter().any(|v| v.address == ip) {
        return Ok(None);
    }

    if let Some(answers) = obj.get("securityAnswers").and_then(Value::as_array) {
        if answers.len() == questions.len() {
            let mut all_ok = true;
            for (q, ans_val) in questions.iter().zip(answers.iter()) {
                let ans = ans_val.as_str().unwrap_or("").trim().to_ascii_lowercase();
                if !verify_password_argon2id(&ans, &q.answer_hash).await? {
                    all_ok = false;
                }
            }
            if all_ok {
                let db_c2 = db.clone();
                let pid2 = principal.id.clone();
                let ip2 = ip.to_owned();
                let _ = tokio::task::spawn_blocking(move || {
                    add_verified_ip(&db_c2, &pid2, &ip2, VerifiedIpSource::Answered, None)
                })
                .await;
                return Ok(None);
            }
        }
        return Err(ApiError::unchanged(
            ErrorCode::Unauthenticated,
            "security question answers did not match",
        ));
    }

    let challenge_token = random_token_b64url(24);
    let challenge = SecurityQuestionChallenge {
        token: challenge_token.clone(),
        principal_id: principal.id.clone(),
        ip: ip.to_owned(),
        expires_at_ms: now_ms() + SECURITY_CHALLENGE_TTL_MS,
    };
    {
        let mut cache = state.auth_cache.sq_challenges.write().await;
        if cache.len() >= MAX_OIDC_PENDING {
            let now = now_ms();
            cache.retain(|_, v| v.expires_at_ms > now);
        }
        cache.insert(challenge_token.clone(), challenge);
    }
    let prompt_questions: Vec<Value> = questions
        .iter()
        .map(|q| json!({ "position": q.position, "question": q.question }))
        .collect();
    Ok(Some(json_status(
        json!({
            "ok": false,
            "securityQuestionsRequired": true,
            "challengeToken": challenge_token,
            "questions": prompt_questions,
        }),
        StatusCode::OK,
    )))
}

async fn handle_team_password_set(
    state: &AppState,
    headers: &HeaderMap,
    body: &Option<Value>,
) -> Result<Response, ApiError> {
    let obj = require_obj(body)?;
    let token = req_str(obj, "token")?;
    let password = req_str(obj, "password")?;
    is_password_allowed(password)?;
    let token_hash = sha256_hex(token);
    let db = state.require_db()?;
    let (member_id, account_id) = tokio::task::spawn_blocking({
        let db = db.clone();
        let th = token_hash.clone();
        move || find_team_password_link(&db, &th, None)
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "team link check failed"))?
    .map_err(ApiError::from_xpanel)?
    .ok_or_else(|| {
        ApiError::unchanged(ErrorCode::NotFound, "team password link expired or invalid")
    })?;

    let store = state.store.clone();
    let aid_lookup = account_id.clone();
    let mid_lookup = member_id.clone();
    let team_login = tokio::task::spawn_blocking(move || -> xpanel_core::Result<String> {
        let acct = store.get_account_by_id(&aid_lookup)?.ok_or_else(|| {
            xpanel_core::XpanelError::new(ErrorCode::NotFound, "account not found")
        })?;
        let team = store.get_account_team(&aid_lookup)?;
        let member = team
            .members
            .into_iter()
            .find(|m| m.id == mid_lookup)
            .ok_or_else(|| {
                xpanel_core::XpanelError::new(ErrorCode::NotFound, "team member not found")
            })?;
        if member.status == xpanel_state::TeamMemberStatus::Suspended {
            return Err(xpanel_core::XpanelError::new(
                ErrorCode::Forbidden,
                "team member is suspended",
            ));
        }
        Ok(format!("{}@{}", member.username, acct.primary_domain))
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "team lookup failed"))?
    .map_err(ApiError::from_xpanel)?;

    let new_hash = hash_password_argon2id(password).await?;
    let mid_c = member_id.clone();
    let ok = tokio::task::spawn_blocking({
        let db = db.clone();
        let th = token_hash;
        let nh = new_hash;
        move || consume_team_password_link(&db, &mid_c, &th, &nh, None)
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "team password set failed"))?
    .map_err(ApiError::from_xpanel)?;

    if !ok {
        return Err(ApiError::unchanged(
            ErrorCode::Conflict,
            "team password link was already consumed",
        ));
    }
    let _ = state
        .emit_audit(
            NewAuditEntry {
                actor: member_id.clone(),
                action: "team.password_set".to_owned(),
                target: format!("team:{member_id}"),
                detail: BTreeMap::from([("login".to_owned(), Value::String(team_login.clone()))]),
                outcome: xpanel_core::AuditOutcome::Ok,
                principal_id: None,
                ip: Some(client_ip_or_loopback(state, headers)),
            },
            None,
        )
        .await;
    Ok(json_response(json!({ "ok": true, "login": team_login })))
}

async fn handle_auth_logout(state: &AppState, headers: &HeaderMap) -> Result<Response, ApiError> {
    let ep = state.entry_point();
    if let Ok(caller) = state
        .authenticate_allow_unverified(headers, &axum::http::Method::POST, "/api/auth/logout")
        .await
    {
        if let Some(sid) = caller.session_id.clone()
            && let Some(db) = state.db.as_ref()
        {
            let db = db.clone();
            let is_team = caller.team.is_some();
            let is_mailbox = caller.is_mailbox;
            let _ = tokio::task::spawn_blocking(move || {
                if is_team {
                    let _ = revoke_team_session(&db, &sid, None);
                } else {
                    if is_mailbox {
                        let _ = delete_mailbox_session(&db, &sid);
                    }
                    let _ = revoke_session(&db, &sid);
                }
            })
            .await;
        }
        let _ = state
            .emit_audit(
                NewAuditEntry {
                    actor: caller
                        .team
                        .as_ref()
                        .map(|t| t.login.clone())
                        .or_else(|| caller.mailbox.clone())
                        .unwrap_or_else(|| caller.username().to_owned()),
                    action: "auth.logout".to_owned(),
                    target: format!("principal:{}", caller.username()),
                    detail: BTreeMap::new(),
                    outcome: xpanel_core::AuditOutcome::Ok,
                    principal_id: Some(caller.principal_id().to_owned()),
                    ip: Some(client_ip_or_loopback(state, headers)),
                },
                None,
            )
            .await;
    }
    let cookie = clear_session_cookie(ep, state.use_secure_cookies(headers, false, false));
    Ok(build_auth_response_with_cookie(
        StatusCode::OK,
        json!({ "ok": true }),
        cookie,
    ))
}

async fn handle_auth_me(state: &AppState, headers: &HeaderMap) -> Result<Response, ApiError> {
    let caller = state
        .authenticate_allow_unverified(headers, &axum::http::Method::GET, "/api/auth/me")
        .await?;
    let body = caller_to_me_json(state, &caller, headers).await?;
    let mut resp = json_response(body);
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(resp)
}

async fn handle_change_password(
    state: &AppState,
    headers: &HeaderMap,
    body: &Option<Value>,
) -> Result<Response, ApiError> {
    let caller = state
        .authenticate_allow_unverified(
            headers,
            &axum::http::Method::POST,
            "/api/auth/change-password",
        )
        .await?;
    if caller.impersonator.is_some() || caller.team.is_some() || caller.api_token_id.is_some() {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "interactive principal session required",
        ));
    }
    let sid = caller
        .session_id
        .clone()
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Forbidden, "interactive session required"))?;
    let obj = require_obj(body)?;
    let current = req_str(obj, "currentPassword")?;
    let next = req_str(obj, "newPassword")?;
    is_password_allowed(next)?;
    if current == next {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "newPassword must differ from currentPassword",
        ));
    }
    let db = state.require_db()?;
    let pid = caller.principal_id().to_owned();
    let rec = tokio::task::spawn_blocking({
        let db = db.clone();
        let pid_c = pid.clone();
        move || get_principal(&db, &pid_c)
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "principal read failed"))?
    .map_err(ApiError::from_xpanel)?
    .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "principal not found"))?;

    if !verify_password_argon2id(current, &rec.password_hash).await? {
        return Err(ApiError::unchanged(
            ErrorCode::Unauthenticated,
            "currentPassword is incorrect",
        ));
    }
    let replacement = hash_password_argon2id(next).await?;
    let ok = tokio::task::spawn_blocking({
        let db = db.clone();
        let input = PasswordChangeForSessionInput {
            principal_id: rec.id.clone(),
            session_id: sid,
            expected_password_hash: rec.password_hash,
            new_password_hash: replacement,
            expected_totp_enabled: rec.totp_enabled,
            expected_sealed_secret: rec.totp_secret_enc,
            expected_force_password_change: rec.force_password_change,
        };
        move || change_password_for_session(&db, &input)
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "password change failed"))?
    .map_err(ApiError::from_xpanel)?;
    if !ok {
        return Err(ApiError::unchanged(
            ErrorCode::Conflict,
            "principal state changed concurrently; retry",
        ));
    }
    let _ = state
        .emit_audit(
            NewAuditEntry {
                actor: caller.username().to_owned(),
                action: "auth.password_changed".to_owned(),
                target: format!("principal:{}", caller.username()),
                detail: BTreeMap::new(),
                outcome: xpanel_core::AuditOutcome::Ok,
                principal_id: Some(caller.principal_id().to_owned()),
                ip: Some(client_ip_or_loopback(state, headers)),
            },
            None,
        )
        .await;
    Ok(json_response(
        json!({ "ok": true, "forcePasswordChange": false }),
    ))
}

async fn handle_2fa_setup(
    state: &AppState,
    headers: &HeaderMap,
    body: &Option<Value>,
) -> Result<Response, ApiError> {
    if state.mfa_mode() == "disabled" {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "two-factor changes are disabled in development",
        ));
    }
    let caller = state
        .authenticate(headers, &axum::http::Method::POST, "/api/auth/2fa/setup")
        .await?;
    if caller.impersonator.is_some() || caller.team.is_some() || caller.is_mailbox {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "principal owner session required",
        ));
    }
    let sid = caller
        .session_id
        .clone()
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Forbidden, "interactive session required"))?;
    let db = state.require_db()?;
    let pid = caller.principal_id().to_owned();
    let rec = tokio::task::spawn_blocking({
        let db = db.clone();
        let pid_c = pid.clone();
        move || get_principal(&db, &pid_c)
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "principal lookup failed"))?
    .map_err(ApiError::from_xpanel)?
    .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "principal not found"))?;
    if rec.totp_enabled {
        return Err(ApiError::unchanged(
            ErrorCode::Conflict,
            "two-factor authentication is already enabled",
        ));
    }
    let password = req_str(require_obj(body)?, "password")?;
    if !verify_password_argon2id(password, &rec.password_hash).await? {
        return Err(ApiError::unchanged(
            ErrorCode::Unauthenticated,
            "current password is required for two-factor enrollment",
        ));
    }

    let secret = generate_totp_secret();
    let sealed = seal_totp_secret(&secret, state.server_secret())?;
    let (recovery_codes, recovery_hashes) = new_recovery_codes();

    let enrollment = tokio::task::spawn_blocking({
        let db = db.clone();
        let pw_hash = rec.password_hash.clone();
        move || start_totp_enrollment(&db, &pid, &sid, &sealed, &recovery_hashes, &pw_hash, None)
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "TOTP setup failed"))?
    .map_err(ApiError::from_xpanel)?;

    let issuer = match state.entry_point() {
        Some(EntryPoint::Xwhm) => "xWHM",
        Some(EntryPoint::Xmail) => "xMail",
        _ => "xPanel",
    };
    let totp = build_totp(&secret, &rec.username, issuer)?;
    let otpauth_url = totp.to_url().map_err(|e| {
        ApiError::unchanged(ErrorCode::Validation, format!("invalid TOTP URI: {e}"))
    })?;
    let qr_svg = render_otpauth_qr_svg(&otpauth_url);

    Ok(json_response(json!({
        "enrollmentId": enrollment.enrollment_id,
        "secret": secret,
        "otpauthUrl": otpauth_url,
        "qrCodeSvg": qr_svg,
        "recoveryCodes": recovery_codes,
        "expiresAt": enrollment.expires_at,
    })))
}

async fn handle_2fa_enable(
    state: &AppState,
    headers: &HeaderMap,
    body: &Option<Value>,
) -> Result<Response, ApiError> {
    if state.mfa_mode() == "disabled" {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "two-factor changes are disabled in development",
        ));
    }
    let caller = state
        .authenticate(headers, &axum::http::Method::POST, "/api/auth/2fa/enable")
        .await?;
    let sid = caller
        .session_id
        .clone()
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Forbidden, "interactive session required"))?;
    let obj = require_obj(body)?;
    let code = req_str(obj, "code")?;
    let db = state.require_db()?;
    let pid = caller.principal_id().to_owned();
    let pending = tokio::task::spawn_blocking({
        let db = db.clone();
        let pid_c = pid.clone();
        let sid_c = sid.clone();
        move || get_pending_totp_enrollment(&db, &pid_c, &sid_c, None)
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "TOTP lookup failed"))?
    .map_err(ApiError::from_xpanel)?
    .ok_or_else(|| {
        ApiError::unchanged(
            ErrorCode::PreconditionFailed,
            "no active TOTP enrollment for this session",
        )
    })?;

    let secret = unseal_totp_secret(&pending.sealed_secret, state.server_secret())?;
    let now_sec = (now_ms() / 1000).max(0) as u64;
    let Some(step) = verify_totp_step(&secret, code, now_sec) else {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "invalid two-factor verification code",
        ));
    };
    let eid = obj
        .get("enrollmentId")
        .and_then(Value::as_str)
        .unwrap_or(&pending.enrollment_id)
        .to_owned();
    let ok = tokio::task::spawn_blocking({
        let db = db.clone();
        let pid_c = pid.clone();
        move || complete_totp_enrollment(&db, &pid_c, &sid, &eid, step, None)
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "TOTP enable failed"))?
    .map_err(ApiError::from_xpanel)?;
    if !ok {
        return Err(ApiError::unchanged(
            ErrorCode::Conflict,
            "TOTP enrollment expired or superseded",
        ));
    }
    let _ = state
        .emit_audit(
            NewAuditEntry {
                actor: caller.username().to_owned(),
                action: "auth.2fa_enabled".to_owned(),
                target: format!("principal:{}", caller.username()),
                detail: BTreeMap::new(),
                outcome: xpanel_core::AuditOutcome::Ok,
                principal_id: Some(caller.principal_id().to_owned()),
                ip: Some(client_ip_or_loopback(state, headers)),
            },
            None,
        )
        .await;
    Ok(json_response(json!({ "ok": true, "totpEnabled": true })))
}

async fn handle_2fa_verify(
    state: &AppState,
    headers: &HeaderMap,
    body: &Option<Value>,
    recovery_mode: bool,
) -> Result<Response, ApiError> {
    let caller = state
        .authenticate_allow_unverified(headers, &axum::http::Method::POST, "/api/auth/2fa/verify")
        .await?;
    let sid = caller
        .session_id
        .clone()
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Forbidden, "interactive session required"))?;
    let obj = require_obj(body)?;
    let code = req_str(
        obj,
        if recovery_mode {
            "recoveryCode"
        } else {
            "code"
        },
    )?;
    let db = state.require_db()?;
    let pid = caller.principal_id().to_owned();
    let rec = tokio::task::spawn_blocking({
        let db = db.clone();
        let pid_c = pid.clone();
        move || get_principal(&db, &pid_c)
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "principal read failed"))?
    .map_err(ApiError::from_xpanel)?
    .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "principal not found"))?;
    let sealed = rec.totp_secret_enc.as_ref().ok_or_else(|| {
        ApiError::unchanged(ErrorCode::PreconditionFailed, "TOTP is not configured")
    })?;

    let (totp, recovery) = if recovery_mode {
        (None, Some(code))
    } else {
        (Some(code), None)
    };
    if !consume_second_factor(state, &db, &pid, sealed, totp, recovery).await? {
        return Err(ApiError::unchanged(
            ErrorCode::Unauthenticated,
            "two-factor verification failed",
        ));
    }
    tokio::task::spawn_blocking({
        let db = db.clone();
        move || mark_session_mfa_verified(&db, &sid)
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "session MFA update failed"))?
    .map_err(ApiError::from_xpanel)?;

    Ok(json_response(json!({ "ok": true, "mfaVerified": true })))
}

/// Spends one fresh TOTP step or one recovery code of the principal; false when neither proves
/// the enrolled factor.
pub(crate) async fn consume_second_factor(
    state: &AppState,
    db: &std::sync::Arc<xpanel_db::client::Db>,
    pid: &str,
    sealed: &[u8],
    code: Option<&str>,
    recovery_code: Option<&str>,
) -> Result<bool, ApiError> {
    let (db, pid, sealed) = (db.clone(), pid.to_owned(), sealed.to_vec());
    let outcome = if let Some(code) = code.map(str::trim).filter(|c| !c.is_empty()) {
        let secret = unseal_totp_secret(&sealed, state.server_secret())?;
        let now_sec = (now_ms() / 1000).max(0) as u64;
        let Some(step) = verify_totp_step(&secret, code, now_sec) else {
            return Ok(false);
        };
        tokio::task::spawn_blocking(move || consume_totp_step(&db, &pid, step, &sealed)).await
    } else if let Some(rec) = recovery_code.map(str::trim).filter(|c| !c.is_empty()) {
        let rec_hash = sha256_hex(&rec.to_ascii_uppercase());
        tokio::task::spawn_blocking(move || {
            consume_recovery_hash(&db, &pid, &rec_hash, Some(&sealed))
        })
        .await
    } else {
        return Ok(false);
    };
    outcome
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "two-factor check failed"))?
        .map_err(ApiError::from_xpanel)
}

async fn handle_2fa_disable(
    state: &AppState,
    headers: &HeaderMap,
    body: &Option<Value>,
) -> Result<Response, ApiError> {
    if state.mfa_mode() == "disabled" {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "two-factor changes are disabled in development",
        ));
    }
    let caller = state
        .authenticate(headers, &axum::http::Method::POST, "/api/auth/2fa/disable")
        .await?;
    if caller.impersonator.is_some() || caller.team.is_some() {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "principal owner session required",
        ));
    }
    let sid = caller
        .session_id
        .clone()
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Forbidden, "interactive session required"))?;
    let obj = require_obj(body)?;
    let password = req_str(obj, "password")?;
    let db = state.require_db()?;
    let pid = caller.principal_id().to_owned();
    let rec = tokio::task::spawn_blocking({
        let db = db.clone();
        let pid_c = pid.clone();
        move || get_principal(&db, &pid_c)
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "principal lookup failed"))?
    .map_err(ApiError::from_xpanel)?
    .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "principal not found"))?;
    if !verify_password_argon2id(password, &rec.password_hash).await? {
        return Err(ApiError::unchanged(
            ErrorCode::Unauthenticated,
            "invalid password",
        ));
    }
    let sealed = rec.totp_secret_enc.ok_or_else(|| {
        ApiError::unchanged(
            ErrorCode::Conflict,
            "two-factor authentication is not enabled",
        )
    })?;
    let code = obj.get("code").and_then(Value::as_str);
    let recovery = obj.get("recoveryCode").and_then(Value::as_str);
    if !consume_second_factor(state, &db, &pid, &sealed, code, recovery).await? {
        return Err(ApiError::unchanged(
            ErrorCode::Unauthenticated,
            "a fresh two-factor code is required",
        ));
    }
    let ok = tokio::task::spawn_blocking({
        let db = db.clone();
        move || disable_totp_for_session(&db, &pid, &sid, &sealed, &rec.password_hash)
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "TOTP disable failed"))?
    .map_err(ApiError::from_xpanel)?;
    if !ok {
        return Err(ApiError::unchanged(
            ErrorCode::Conflict,
            "could not disable two-factor authentication",
        ));
    }
    let _ = state
        .emit_audit(
            NewAuditEntry {
                actor: caller.username().to_owned(),
                action: "auth.2fa_disabled".to_owned(),
                target: format!("principal:{}", caller.username()),
                detail: BTreeMap::new(),
                outcome: xpanel_core::AuditOutcome::Ok,
                principal_id: Some(caller.principal_id().to_owned()),
                ip: Some(client_ip_or_loopback(state, headers)),
            },
            None,
        )
        .await;
    Ok(json_response(json!({ "ok": true, "totpEnabled": false })))
}

async fn handle_sq_get(state: &AppState, headers: &HeaderMap) -> Result<Response, ApiError> {
    let caller = state
        .authenticate(
            headers,
            &axum::http::Method::GET,
            "/api/auth/security-questions",
        )
        .await?;
    if caller.impersonator.is_some() || caller.team.is_some() || caller.is_mailbox {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "principal owner session required",
        ));
    }
    let db = state.require_db()?;
    let pid = caller.principal_id().to_owned();
    let (qs, ips) = tokio::task::spawn_blocking(move || {
        let qs = list_security_questions(&db, &pid)?;
        let ips = list_verified_ips(&db, &pid)?;
        Ok::<_, xpanel_core::XpanelError>((qs, ips))
    })
    .await
    .map_err(|_| {
        ApiError::unchanged(
            ErrorCode::ServiceUnavailable,
            "security questions lookup failed",
        )
    })?
    .map_err(ApiError::from_xpanel)?;

    let questions: Vec<Value> = qs
        .into_iter()
        .map(|q| json!({ "position": q.position, "question": q.question }))
        .collect();
    Ok(json_response(json!({
        "questions": questions,
        "verifiedIps": ips,
    })))
}

async fn handle_sq_put(
    state: &AppState,
    headers: &HeaderMap,
    body: &Option<Value>,
) -> Result<Response, ApiError> {
    let caller = state
        .authenticate(
            headers,
            &axum::http::Method::PUT,
            "/api/auth/security-questions",
        )
        .await?;
    if caller.impersonator.is_some() || caller.team.is_some() || caller.is_mailbox {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "principal owner session required",
        ));
    }
    let obj = require_obj(body)?;
    let arr = obj
        .get("questions")
        .and_then(Value::as_array)
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, "questions array is required"))?;
    let mut inputs = Vec::with_capacity(arr.len());
    for item in arr {
        let q = item
            .get("question")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ApiError::unchanged(ErrorCode::Validation, "question must be non-empty")
            })?;
        let ans = item
            .get("answer")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ApiError::unchanged(ErrorCode::Validation, "answer must be non-empty")
            })?;
        let answer_hash = hash_password_argon2id(&ans).await?;
        inputs.push(SecurityQuestionInput {
            question: q.to_owned(),
            answer_hash,
        });
    }
    let db = state.require_db()?;
    let pid = caller.principal_id().to_owned();
    let saved = tokio::task::spawn_blocking(move || {
        replace_security_questions(&db, &pid, &inputs, None)?;
        list_security_questions(&db, &pid)
    })
    .await
    .map_err(|_| {
        ApiError::unchanged(
            ErrorCode::ServiceUnavailable,
            "save security questions failed",
        )
    })?
    .map_err(ApiError::from_xpanel)?;

    let out: Vec<Value> = saved
        .into_iter()
        .map(|q| json!({ "position": q.position, "question": q.question }))
        .collect();
    Ok(json_response(json!({ "ok": true, "questions": out })))
}

async fn handle_sq_addresses(
    state: &AppState,
    headers: &HeaderMap,
    body: &Option<Value>,
) -> Result<Response, ApiError> {
    let caller = state
        .authenticate(
            headers,
            &axum::http::Method::POST,
            "/api/auth/security-questions/addresses",
        )
        .await?;
    if caller.impersonator.is_some() || caller.team.is_some() || caller.is_mailbox {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "principal owner session required",
        ));
    }
    let obj = require_obj(body)?;
    let action = obj
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("add")
        .to_owned();
    let address = req_str(obj, "address")?.trim().to_owned();
    let db = state.require_db()?;
    let pid = caller.principal_id().to_owned();
    let ips = tokio::task::spawn_blocking(move || {
        match action.as_str() {
            "remove" | "delete" => {
                remove_verified_ip(&db, &pid, &address)?;
            }
            _ => {
                add_verified_ip(&db, &pid, &address, VerifiedIpSource::Added, None)?;
            }
        }
        list_verified_ips(&db, &pid)
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "verified IP update failed"))?
    .map_err(ApiError::from_xpanel)?;
    Ok(json_response(json!({ "ok": true, "verifiedIps": ips })))
}

// ---- OIDC External Authentication -----------------------------------------

async fn handle_oidc_start(
    state: &AppState,
    headers: &HeaderMap,
    query: &str,
    body: Option<&Value>,
) -> Result<Response, ApiError> {
    let q = query_map(query);
    let provider_id = body
        .and_then(|v| v.get("providerId"))
        .and_then(Value::as_str)
        .or_else(|| q.get("provider").map(String::as_str))
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, "provider is required"))?;
    let providers_val = state
        .read_state_json("server/panel/external-auth.json")
        .await?
        .unwrap_or(Value::Null);
    let provider = providers_val
        .get("providers")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter().find(|p| {
                p.get("id").and_then(Value::as_str) == Some(provider_id)
                    && p.get("enabled").and_then(Value::as_bool) == Some(true)
            })
        })
        .cloned()
        .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "external provider not found"))?;

    let auth_url_raw = provider
        .get("authorizationEndpoint")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            ApiError::unchanged(
                ErrorCode::PreconditionFailed,
                "provider authorizationEndpoint is not configured",
            )
        })?;
    let client_id = provider
        .get("clientId")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            ApiError::unchanged(
                ErrorCode::PreconditionFailed,
                "provider clientId is missing",
            )
        })?;

    let mut auth_url = Url::parse(auth_url_raw).map_err(|_| {
        ApiError::unchanged(
            ErrorCode::Validation,
            "invalid provider authorizationEndpoint",
        )
    })?;
    if auth_url.scheme() != "https" {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "OIDC authorizationEndpoint must use HTTPS",
        ));
    }

    let public_origin = state.public_origin().ok_or_else(|| {
        ApiError::unchanged(
            ErrorCode::ServiceUnavailable,
            "panel publicOrigin is not configured",
        )
    })?;
    let redirect_uri = format!("{public_origin}/api/auth/oidc/callback");
    let state_tok = random_token_b64url(24);
    let code_verifier = random_token_b64url(32);
    let challenge = B64URL.encode(Sha256::digest(code_verifier.as_bytes()));

    {
        let mut states = state.auth_cache.oidc_states.write().await;
        if states.len() >= MAX_OIDC_PENDING {
            let now = now_ms();
            states.retain(|_, s| now - s.created_at_ms < OIDC_STATE_TTL_MS);
        }
        states.insert(
            state_tok.clone(),
            PendingOidcState {
                state: state_tok.clone(),
                code_verifier,
                provider_id: provider_id.to_owned(),
                mode: "login".to_owned(),
                entry_point: state.entry_point(),
                link_principal_id: None,
                return_to: "/".to_owned(),
                created_at_ms: now_ms(),
            },
        );
    }

    auth_url
        .query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("scope", "openid profile email")
        .append_pair("state", &state_tok)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256");

    if body.is_some() {
        Ok(json_response(
            json!({ "redirectUrl": auth_url.to_string(), "state": state_tok }),
        ))
    } else {
        let _ = headers;
        Ok((
            StatusCode::FOUND,
            [
                (header::LOCATION, auth_url.to_string()),
                (header::CACHE_CONTROL, "no-store".to_owned()),
            ],
        )
            .into_response())
    }
}

async fn handle_oidc_callback(
    state: &AppState,
    _headers: &HeaderMap,
    query: &str,
) -> Result<Response, ApiError> {
    let q = query_map(query);
    if q.contains_key("error") {
        return Ok((
            StatusCode::SEE_OTHER,
            [(header::LOCATION, "/login?oidc=denied".to_owned())],
        )
            .into_response());
    }
    let state_tok = q
        .get("state")
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, "missing OIDC state"))?;
    let _code = q
        .get("code")
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, "missing OIDC code"))?;
    let pending = {
        let mut states = state.auth_cache.oidc_states.write().await;
        states.remove(state_tok)
    }
    .ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, "OIDC state invalid or expired"))?;

    if now_ms() - pending.created_at_ms >= OIDC_STATE_TTL_MS {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "OIDC state expired",
        ));
    }

    // Without outbound TLS token exchange dependencies in this binary, fail closed cleanly
    // until provider token exchange is bridged via agent or configured callback validator.
    Err(ApiError::unchanged(
        ErrorCode::ServiceUnavailable,
        "OIDC authorization code exchange requires configured provider backchannel verification",
    ))
}

fn extract_oidc_pending_token(headers: &HeaderMap) -> Option<String> {
    let cookies = parse_cookies(headers.get(header::COOKIE).and_then(|v| v.to_str().ok()));
    cookies
        .get("__Host-xpanel_oidc_pending")
        .or_else(|| cookies.get("xpanel_oidc_pending"))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

async fn handle_oidc_pending_get(
    state: &AppState,
    headers: &HeaderMap,
    query: &str,
) -> Result<Response, ApiError> {
    let q = query_map(query);
    let query_tok = q.get("token").cloned();
    let token = query_tok
        .clone()
        .or_else(|| extract_oidc_pending_token(headers));
    let Some(token) = token else {
        return Ok(json_response(json!({ "pending": false })));
    };
    let pending = state
        .auth_cache
        .oidc_pending
        .read()
        .await
        .get(&token)
        .cloned()
        .filter(|p| now_ms() - p.created_at_ms < OIDC_STATE_TTL_MS);
    let Some(pending) = pending else {
        if query_tok.is_some() {
            return Err(ApiError::unchanged(
                ErrorCode::NotFound,
                "pending OIDC session not found",
            ));
        }
        return Ok(json_response(json!({ "pending": false })));
    };
    let mut username: Option<String> = None;
    let mut second_factor = "none";
    if let Some(db) = state.db.as_ref() {
        let db_c = db.clone();
        let iss = pending.issuer.clone();
        let sub = pending.subject.clone();
        if let Ok(Ok(Some(principal))) = tokio::task::spawn_blocking(move || {
            let Some(linked) = find_external_identity(&db_c, &iss, &sub)? else {
                return Ok::<_, xpanel_core::XpanelError>(None);
            };
            get_principal(&db_c, &linked.principal_id)
        })
        .await
        {
            username = Some(principal.username);
            if state.config.mfa_mode.as_str() != "disabled"
                && principal.totp_enabled
                && principal.totp_secret_enc.is_some()
            {
                second_factor = "enrolled";
            }
        }
    }
    Ok(json_response(json!({
        "pending": true,
        "providerId": pending.provider_id,
        "email": pending.email,
        "name": pending.name,
        "username": username,
        "secondFactor": second_factor,
    })))
}

async fn handle_oidc_pending_post(
    state: &AppState,
    headers: &HeaderMap,
    body: &Option<Value>,
) -> Result<Response, ApiError> {
    let obj = require_obj(body)?;
    let token = req_str(obj, "token")?;
    redeem_oidc_login_token(state, headers, token, obj).await
}

async fn redeem_oidc_login_token(
    state: &AppState,
    headers: &HeaderMap,
    token: &str,
    obj: &Map<String, Value>,
) -> Result<Response, ApiError> {
    let pending = state
        .auth_cache
        .oidc_pending
        .read()
        .await
        .get(token)
        .cloned()
        .filter(|p| now_ms() - p.created_at_ms < OIDC_STATE_TTL_MS)
        .ok_or_else(|| ApiError::unchanged(ErrorCode::NotFound, "pending OIDC session expired"))?;

    let db = state.require_db()?;
    let iss = pending.issuer.clone();
    let sub = pending.subject.clone();
    let linked = tokio::task::spawn_blocking({
        let db = db.clone();
        move || find_external_identity(&db, &iss, &sub)
    })
    .await
    .map_err(|_| {
        ApiError::unchanged(
            ErrorCode::ServiceUnavailable,
            "external identity lookup failed",
        )
    })?
    .map_err(ApiError::from_xpanel)?
    .ok_or_else(|| {
        ApiError::unchanged(
            ErrorCode::Unauthenticated,
            "external identity is not linked",
        )
    })?;

    let principal = tokio::task::spawn_blocking({
        let db = db.clone();
        let pid = linked.principal_id.clone();
        let eid = linked.id.clone();
        move || {
            let _ = touch_external_identity(&db, &eid, None);
            get_principal(&db, &pid)
        }
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "principal read failed"))?
    .map_err(ApiError::from_xpanel)?
    .ok_or_else(|| ApiError::unchanged(ErrorCode::Unauthenticated, "principal unavailable"))?;

    if principal.disabled {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "principal disabled",
        ));
    }
    let ep = state.entry_point();
    if let Some(surface) = ep
        && !entry_point_admits_principal(surface, principal.kind.as_str(), &principal.username)
    {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "this account cannot sign in on this entry point",
        ));
    }

    let mfa_active = state.config.mfa_mode.as_str() != "disabled"
        && principal.totp_enabled
        && principal.totp_secret_enc.is_some();
    if mfa_active {
        let totp_code = obj.get("totpCode").and_then(Value::as_str).map(str::trim);
        let recovery_code = obj
            .get("recoveryCode")
            .and_then(Value::as_str)
            .map(str::trim);
        if let Some(code) = totp_code.filter(|s| !s.is_empty()) {
            let sealed = principal.totp_secret_enc.as_ref().ok_or_else(|| {
                ApiError::unchanged(ErrorCode::PreconditionFailed, "TOTP secret missing")
            })?;
            let secret = unseal_totp_secret(sealed, state.server_secret())?;
            let now_sec = (now_ms() / 1000).max(0) as u64;
            let Some(step) = verify_totp_step(&secret, code, now_sec) else {
                return Err(ApiError::unchanged(
                    ErrorCode::Unauthenticated,
                    "invalid two-factor authentication code",
                ));
            };
            let consumed = tokio::task::spawn_blocking({
                let db = db.clone();
                let pid = principal.id.clone();
                let sec = sealed.clone();
                move || consume_totp_step(&db, &pid, step, &sec)
            })
            .await
            .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "TOTP check failed"))?
            .map_err(ApiError::from_xpanel)?;
            if !consumed {
                return Err(ApiError::unchanged(
                    ErrorCode::Unauthenticated,
                    "two-factor code was already used",
                ));
            }
        } else if let Some(rec) = recovery_code.filter(|s| !s.is_empty()) {
            let rec_hash = sha256_hex(&rec.to_ascii_uppercase());
            let consumed = tokio::task::spawn_blocking({
                let db = db.clone();
                let pid = principal.id.clone();
                let sec = principal.totp_secret_enc.clone();
                move || consume_recovery_hash(&db, &pid, &rec_hash, sec.as_deref())
            })
            .await
            .map_err(|_| {
                ApiError::unchanged(ErrorCode::ServiceUnavailable, "recovery check failed")
            })?
            .map_err(ApiError::from_xpanel)?;
            if !consumed {
                return Err(ApiError::unchanged(
                    ErrorCode::Unauthenticated,
                    "invalid recovery code",
                ));
            }
        } else {
            let mut detail = BTreeMap::new();
            detail.insert("mfaRequired".to_owned(), Value::Bool(true));
            detail.insert("stateChanged".to_owned(), Value::Bool(false));
            return Err(ApiError::with_detail(
                ErrorCode::Unauthenticated,
                "two-factor authentication code required",
                detail,
            ));
        }
    }

    {
        let mut cache = state.auth_cache.oidc_pending.write().await;
        if cache.remove(token).is_none() {
            return Err(ApiError::unchanged(
                ErrorCode::NotFound,
                "pending OIDC session expired",
            ));
        }
    }

    let raw_token = random_token_b64url(32);
    let token_hash = session_token_hash(&raw_token, ep);
    let (expires_at, max_age_sec) = compute_session_expiry_iso(state);
    let ip = client_ip_or_loopback(state, headers);
    let ua = user_agent_or_default(headers);
    tokio::task::spawn_blocking({
        let db = db.clone();
        let p = principal.clone();
        let ip_c = ip.clone();
        move || {
            create_authenticated_session(
                &db,
                &AuthenticatedSessionInput {
                    session: NewSession {
                        principal_id: p.id.clone(),
                        token_hash,
                        expires_at,
                        ip: Some(ip_c),
                        user_agent: Some(ua),
                        mfa_verified: true,
                        impersonator: None,
                    },
                    expected_password_hash: p.password_hash,
                    expected_totp_enabled: p.totp_enabled,
                    expected_sealed_secret: p.totp_secret_enc,
                },
            )
        }
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "session create failed"))?
    .map_err(ApiError::from_xpanel)?;

    let csrf_token =
        derive_csrf_token(&raw_token, state.server_secret(), ep).map_err(ApiError::from_xpanel)?;
    let cookie = format_session_cookie(
        &raw_token,
        ep,
        state.use_secure_cookies(headers, false, false),
        max_age_sec,
    );
    Ok(build_auth_response_with_cookie(
        StatusCode::OK,
        json!({ "ok": true, "csrfToken": csrf_token }),
        cookie,
    ))
}

async fn handle_ext_ids_list(state: &AppState, headers: &HeaderMap) -> Result<Response, ApiError> {
    let caller = state
        .authenticate(
            headers,
            &axum::http::Method::GET,
            "/api/auth/external-identities",
        )
        .await?;
    if caller.impersonator.is_some() || caller.team.is_some() || caller.is_mailbox {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "principal owner session required",
        ));
    }
    let db = state.require_db()?;
    let pid = caller.principal_id().to_owned();
    let list = tokio::task::spawn_blocking(move || {
        list_external_identities(&db, &ExternalIdentityFilter::Principal(pid))
    })
    .await
    .map_err(|_| {
        ApiError::unchanged(
            ErrorCode::ServiceUnavailable,
            "external identities list failed",
        )
    })?
    .map_err(ApiError::from_xpanel)?;
    Ok(json_response(json!({ "identities": list })))
}

async fn handle_ext_ids_start(
    state: &AppState,
    headers: &HeaderMap,
    body: &Option<Value>,
) -> Result<Response, ApiError> {
    let caller = state
        .authenticate(
            headers,
            &axum::http::Method::POST,
            "/api/auth/external-identities",
        )
        .await?;
    if caller.impersonator.is_some() || caller.team.is_some() || caller.is_mailbox {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "principal owner session required",
        ));
    }
    let obj = require_obj(body)?;
    if let (Some(provider_id), Some(issuer), Some(subject)) = (
        obj.get("providerId").and_then(Value::as_str),
        obj.get("issuer").and_then(Value::as_str),
        obj.get("subject").and_then(Value::as_str),
    ) {
        let label = obj.get("label").and_then(Value::as_str).map(str::to_owned);
        let db = state.require_db()?;
        let pid = caller.principal_id().to_owned();
        let p = provider_id.to_owned();
        let i = issuer.to_owned();
        let s = subject.to_owned();
        let created = tokio::task::spawn_blocking(move || {
            link_external_identity(&db, &pid, &p, &i, &s, label.as_deref(), None)
        })
        .await
        .map_err(|_| {
            ApiError::unchanged(
                ErrorCode::ServiceUnavailable,
                "link external identity failed",
            )
        })?
        .map_err(ApiError::from_xpanel)?;
        return Ok(json_status(
            json!({ "identity": created }),
            StatusCode::CREATED,
        ));
    }
    handle_oidc_start(state, headers, "", body.as_ref()).await
}

async fn handle_ext_ids_delete(
    state: &AppState,
    headers: &HeaderMap,
    body: &Option<Value>,
) -> Result<Response, ApiError> {
    let caller = state
        .authenticate(
            headers,
            &axum::http::Method::DELETE,
            "/api/auth/external-identities",
        )
        .await?;
    if caller.impersonator.is_some() || caller.team.is_some() || caller.is_mailbox {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "principal owner session required",
        ));
    }
    let obj = require_obj(body)?;
    let id = req_str(obj, "id")?;
    let db = state.require_db()?;
    let pid = caller.principal_id().to_owned();
    let id_c = id.to_owned();
    let removed =
        tokio::task::spawn_blocking(move || unlink_external_identity(&db, &id_c, Some(&pid)))
            .await
            .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "unlink failed"))?
            .map_err(ApiError::from_xpanel)?;
    if removed.is_none() {
        return Err(ApiError::unchanged(
            ErrorCode::NotFound,
            "external identity not found",
        ));
    }
    Ok(json_response(json!({ "ok": true })))
}

// ---- Sessions & API Tokens & Preferences ---------------------------------

async fn handle_sessions_list(state: &AppState, headers: &HeaderMap) -> Result<Response, ApiError> {
    let caller = state
        .authenticate(headers, &axum::http::Method::GET, "/api/auth/sessions")
        .await?;
    let db = state.require_db()?;
    let pid = caller.principal_id().to_owned();
    let current_sid = caller.session_id.clone();
    let list = tokio::task::spawn_blocking(move || list_sessions_for_principal(&db, &pid))
        .await
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "sessions query failed"))?
        .map_err(ApiError::from_xpanel)?;
    let items: Vec<Value> = list
        .into_iter()
        .map(|s| {
            json!({
                "id": s.id,
                "ip": s.ip,
                "userAgent": s.user_agent,
                "mfaVerified": s.mfa_verified,
                "createdAt": s.created_at,
                "lastSeenAt": s.last_seen_at,
                "expiresAt": s.expires_at,
                "current": current_sid.as_deref() == Some(s.id.as_str()),
            })
        })
        .collect();
    Ok(json_response(json!({ "sessions": items })))
}

async fn handle_sessions_revoke(
    state: &AppState,
    headers: &HeaderMap,
    query: &str,
    body: &Option<Value>,
) -> Result<Response, ApiError> {
    let caller = state
        .authenticate(headers, &axum::http::Method::DELETE, "/api/auth/sessions")
        .await?;
    let q = query_map(query);
    let sid = q
        .get("id")
        .map(String::as_str)
        .or_else(|| {
            body.as_ref()
                .and_then(|v| v.get("id"))
                .and_then(Value::as_str)
        })
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, "session id is required"))?;
    let db = state.require_db()?;
    let pid = caller.principal_id().to_owned();
    let sid_c = sid.to_owned();
    tokio::task::spawn_blocking(move || {
        let sessions = list_sessions_for_principal(&db, &pid)?;
        if !sessions.iter().any(|s| s.id == sid_c) {
            return Err(xpanel_core::XpanelError::new(
                ErrorCode::NotFound,
                "session not found",
            ));
        }
        revoke_session(&db, &sid_c)
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "revoke failed"))?
    .map_err(ApiError::from_xpanel)?;
    Ok(json_response(json!({ "ok": true })))
}

async fn handle_sessions_revoke_others(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Response, ApiError> {
    let caller = state
        .authenticate(
            headers,
            &axum::http::Method::POST,
            "/api/auth/sessions/revoke-others",
        )
        .await?;
    let sid = caller
        .session_id
        .clone()
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Forbidden, "interactive session required"))?;
    let db = state.require_db()?;
    let pid = caller.principal_id().to_owned();
    let count =
        tokio::task::spawn_blocking(move || revoke_other_sessions_for_principal(&db, &pid, &sid))
            .await
            .map_err(|_| {
                ApiError::unchanged(ErrorCode::ServiceUnavailable, "revoke-others failed")
            })?
            .map_err(ApiError::from_xpanel)?;
    Ok(json_response(json!({ "ok": true, "revoked": count })))
}

async fn handle_api_tokens_list(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Response, ApiError> {
    let caller = state
        .authenticate(headers, &axum::http::Method::GET, "/api/auth/api-tokens")
        .await?;
    if caller.team.is_some() || caller.impersonator.is_some() || caller.is_mailbox {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "principal owner session required",
        ));
    }
    let db = state.require_db()?;
    let pid = caller.principal_id().to_owned();
    let tokens = tokio::task::spawn_blocking(move || list_api_tokens_for_principal(&db, &pid))
        .await
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "token list failed"))?
        .map_err(ApiError::from_xpanel)?;
    Ok(json_response(json!({ "tokens": tokens })))
}

async fn handle_api_tokens_create(
    state: &AppState,
    headers: &HeaderMap,
    body: &Option<Value>,
) -> Result<Response, ApiError> {
    let caller = state
        .authenticate(headers, &axum::http::Method::POST, "/api/auth/api-tokens")
        .await?;
    if caller.team.is_some() || caller.impersonator.is_some() || caller.is_mailbox {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "principal owner session required",
        ));
    }
    let obj = require_obj(body)?;
    let name = req_str(obj, "name")?.to_owned();
    let scopes: Vec<String> = obj
        .get("scopes")
        .and_then(Value::as_array)
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, "scopes array is required"))?
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    if scopes.is_empty() {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "at least one explicit API token scope is required",
        ));
    }
    let allowed_ips: Vec<String> = obj
        .get("allowedIps")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let expires_days = obj
        .get("expiresInDays")
        .and_then(Value::as_i64)
        .unwrap_or(90)
        .clamp(1, 365);
    let expires_at = format_ms_iso(now_ms() + expires_days * 86_400_000);
    let raw_secret = format!("xp_{}", random_token_b64url(32));
    let token_hash = sha256_hex(&raw_secret);
    let db = state.require_db()?;
    let pid = caller.principal_id().to_owned();
    let rec = tokio::task::spawn_blocking(move || {
        create_api_token(
            &db,
            &NewApiToken {
                principal_id: pid,
                name,
                token_hash,
                scopes,
                allowed_ips,
                expires_at,
            },
        )
    })
    .await
    .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "token creation failed"))?
    .map_err(ApiError::from_xpanel)?;

    let _ = state
        .emit_audit(
            NewAuditEntry {
                actor: caller.username().to_owned(),
                action: "auth.api_token_created".to_owned(),
                target: format!("api-token:{}", rec.id),
                detail: BTreeMap::from([("name".to_owned(), Value::String(rec.name.clone()))]),
                outcome: xpanel_core::AuditOutcome::Ok,
                principal_id: Some(caller.principal_id().to_owned()),
                ip: Some(client_ip_or_loopback(state, headers)),
            },
            None,
        )
        .await;

    Ok(json_status(
        json!({ "token": raw_secret, "record": rec }),
        StatusCode::CREATED,
    ))
}

async fn handle_api_tokens_revoke(
    state: &AppState,
    headers: &HeaderMap,
    query: &str,
    body: &Option<Value>,
) -> Result<Response, ApiError> {
    let caller = state
        .authenticate(headers, &axum::http::Method::DELETE, "/api/auth/api-tokens")
        .await?;
    if caller.team.is_some() || caller.impersonator.is_some() || caller.is_mailbox {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "principal owner session required",
        ));
    }
    let q = query_map(query);
    let id = q
        .get("id")
        .map(String::as_str)
        .or_else(|| {
            body.as_ref()
                .and_then(|v| v.get("id"))
                .and_then(Value::as_str)
        })
        .ok_or_else(|| ApiError::unchanged(ErrorCode::Validation, "token id is required"))?;
    let db = state.require_db()?;
    let pid = caller.principal_id().to_owned();
    let id_c = id.to_owned();
    tokio::task::spawn_blocking(move || revoke_api_token(&db, &id_c, Some(&pid)))
        .await
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "token revoke failed"))?
        .map_err(ApiError::from_xpanel)?;
    Ok(json_response(json!({ "ok": true })))
}

async fn handle_preferences_get(
    state: &AppState,
    headers: &HeaderMap,
    preference: Preference,
) -> Result<Response, ApiError> {
    let caller = state
        .authenticate(
            headers,
            &axum::http::Method::GET,
            "/api/auth/ui-preferences",
        )
        .await?;
    let key = caller_preference_path(state, &caller, preference).await?;
    let val = state
        .read_state_json(&key)
        .await?
        .unwrap_or_else(|| json!({}));
    Ok(json_response(val))
}

async fn handle_preferences_put(
    state: &AppState,
    headers: &HeaderMap,
    preference: Preference,
    body: &Option<Value>,
) -> Result<Response, ApiError> {
    let caller = state
        .authenticate(
            headers,
            &axum::http::Method::PUT,
            "/api/auth/ui-preferences",
        )
        .await?;
    let obj = require_obj(body)?;
    let key = caller_preference_path(state, &caller, preference).await?;
    let val = Value::Object(obj.clone());
    state.write_state_json(&key, &val).await?;
    Ok(json_response(val))
}

// Keep unused imports silent if optional helpers aren't hit on some build paths.
#[allow(dead_code)]
fn _keep_uuid_and_parse_iso(_u: Uuid, _s: &str) -> Option<i64> {
    parse_iso_ms(_s)
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn a_service_password_hash_is_sha512_crypt_and_verifies() {
        let hash = super::hash_service_password("Mail-pass-1");
        assert!(hash.starts_with("{SHA512-CRYPT}$6$"), "{hash}");
        assert!(
            super::verify_service_password("Mail-pass-1", &hash)
                .await
                .unwrap()
        );
        assert!(
            !super::verify_service_password("Mail-pass-2", &hash)
                .await
                .unwrap()
        );
    }
}
