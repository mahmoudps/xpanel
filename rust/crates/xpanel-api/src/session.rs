//! Session cookies, bearer API tokens, TOTP/mailbox AES-256-GCM sealing,
//! team-member role enforcement, and per-request caller authentication.

use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;

use aes_gcm::aead::Aead;
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use axum::http::{HeaderMap, Method};
use rand::RngExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use xpanel_core::{
    Account, AccountStatus, EntryPoint, ErrorCode, Principal, TeamPrincipal, TeamRole,
};

use crate::cli_socket::CliPeer;
use crate::config::{
    entry_point_admits_principal, entry_point_name, is_mailbox_principal_username,
};
use crate::csrf::{read_csrf_header, verify_csrf_token};
use crate::routes::{ApiError, CallerContext, ImpersonatorInfo, MailboxContext};

pub const SESSION_COOKIE_NAME: &str = "xpanel_session";
pub const HOST_SESSION_COOKIE_NAME: &str = "__Host-xpanel_session";
pub const SESSION_IDLE_TIMEOUT_MS: i64 = 30 * 60_000;
pub const SESSION_ABSOLUTE_TIMEOUT_MS: i64 = 24 * 60 * 60_000;
pub const HANDOFF_SESSION_TTL_MS: i64 = 4 * 60 * 60_000;

#[derive(Debug, Clone, Default)]
pub struct RequestMeta {
    pub remote_addr: Option<IpAddr>,
    pub trusted_ingress: bool,
    pub is_tls: bool,
    pub cli_peer: Option<CliPeer>,
    pub method: Option<String>,
    pub path: Option<String>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct AuthCheckOptions {
    pub touch_session: bool,
    pub allow_unverified_mfa: bool,
    pub allow_invalid_csrf: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CookieIpMode {
    #[default]
    Disabled,
    Loose,
    Strict,
}

impl CookieIpMode {
    pub fn from_str_opt(raw: Option<&str>) -> Self {
        match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("strict") => Self::Strict,
            Some("loose") => Self::Loose,
            _ => Self::Disabled,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct SessionLimits {
    pub idle_ms: i64,
    pub absolute_ms: i64,
    pub ip_mode: CookieIpMode,
}

impl Default for SessionLimits {
    fn default() -> Self {
        Self {
            idle_ms: SESSION_IDLE_TIMEOUT_MS,
            absolute_ms: SESSION_ABSOLUTE_TIMEOUT_MS,
            ip_mode: CookieIpMode::Disabled,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TeamMemberResolved {
    pub username: String,
    pub roles: Vec<TeamRole>,
}

pub fn now_ms() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp_nanos() as i64 / 1_000_000
}

/// `YYYY-MM-DDTHH:MM:SS.sssZ`, the one stored form; RFC 3339 formatting would drop trailing
/// fraction zeros, which saved files then refuse.
pub fn format_ms_iso(ms: i64) -> String {
    xpanel_state::format_iso_utc(
        OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
            .unwrap_or_else(|_| OffsetDateTime::now_utc()),
    )
}

pub fn now_iso_utc() -> String {
    format_ms_iso(now_ms())
}

pub fn parse_iso_ms(raw: &str) -> Option<i64> {
    OffsetDateTime::parse(raw.trim(), &Rfc3339)
        .ok()
        .map(|dt| (dt.unix_timestamp_nanos() / 1_000_000) as i64)
}

pub fn sha256_hex(input: &str) -> String {
    hex::encode(Sha256::digest(input.as_bytes()))
}

pub fn parse_cookies(cookie_header: Option<&str>) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Some(header) = cookie_header else {
        return out;
    };
    if header.is_empty() {
        return out;
    }
    for part in header.split(';') {
        let Some(eq) = part.find('=') else {
            continue;
        };
        let name = part[..eq].trim();
        if name.is_empty() || name == "__proto__" || name == "constructor" || name == "prototype" {
            continue;
        }
        let mut raw = part[eq + 1..].trim();
        if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
            raw = &raw[1..raw.len() - 1];
        }
        let decoded = urlencoding_decode(raw);
        out.insert(name.to_owned(), decoded);
    }
    out
}

pub fn urlencoding_decode(raw: &str) -> String {
    url::form_urlencoded::parse(format!("v={raw}").as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or_else(|| raw.to_owned())
}

pub fn urlencoding_encode(raw: &str) -> String {
    url::form_urlencoded::byte_serialize(raw.as_bytes()).collect()
}

pub fn session_cookie_name(entry_point: Option<EntryPoint>, secure: bool) -> String {
    match entry_point {
        Some(ep) => {
            let name = entry_point_name(ep);
            if secure {
                format!("__Host-{name}_session")
            } else {
                format!("{name}_session")
            }
        }
        None => {
            if secure {
                HOST_SESSION_COOKIE_NAME.to_owned()
            } else {
                SESSION_COOKIE_NAME.to_owned()
            }
        }
    }
}

pub fn format_session_cookie(
    token: &str,
    entry_point: Option<EntryPoint>,
    secure: bool,
    max_age_sec: u64,
) -> String {
    let name = session_cookie_name(entry_point, secure);
    let encoded = urlencoding_encode(token);
    if secure {
        format!(
            "{name}={encoded}; HttpOnly; SameSite=Strict; Path=/; Max-Age={max_age_sec}; Secure"
        )
    } else {
        format!("{name}={encoded}; HttpOnly; SameSite=Strict; Path=/; Max-Age={max_age_sec}")
    }
}

pub fn clear_session_cookie(entry_point: Option<EntryPoint>, secure: bool) -> String {
    let name = session_cookie_name(entry_point, secure);
    if secure {
        format!("{name}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0; Secure")
    } else {
        format!("{name}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0")
    }
}

pub fn session_token_hash(raw_token: &str, entry_point: Option<EntryPoint>) -> String {
    match entry_point {
        Some(ep) => {
            let input = format!("xpanel-session:v1:{}\0{}", entry_point_name(ep), raw_token);
            sha256_hex(&input)
        }
        None => sha256_hex(raw_token),
    }
}

pub fn extract_session_token_from_headers_with_secure(
    headers: &HeaderMap,
    entry_point: Option<EntryPoint>,
    secure: bool,
) -> Option<String> {
    let cookie_header = headers.get("cookie").and_then(|v| v.to_str().ok());
    let cookies = parse_cookies(cookie_header);
    match entry_point {
        Some(ep) => {
            if secure {
                cookies.get(&session_cookie_name(Some(ep), true)).cloned()
            } else {
                cookies
                    .get(&session_cookie_name(Some(ep), true))
                    .or_else(|| cookies.get(&session_cookie_name(Some(ep), false)))
                    .cloned()
            }
        }
        None => cookies
            .get(HOST_SESSION_COOKIE_NAME)
            .or_else(|| cookies.get(SESSION_COOKIE_NAME))
            .cloned(),
    }
}

pub fn extract_session_token_from_headers(
    headers: &HeaderMap,
    entry_point: Option<EntryPoint>,
) -> Option<String> {
    extract_session_token_from_headers_with_secure(headers, entry_point, true)
}

fn aes_gcm_key(purpose_prefix: &str, server_secret: &str) -> Result<[u8; 32], ApiError> {
    if server_secret.is_empty() {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "serverSecret is required for secret sealing",
        ));
    }
    let material = format!("{purpose_prefix}:{server_secret}");
    let digest = Sha256::digest(material.as_bytes());
    let mut key = [0u8; 32];
    key.copy_from_slice(&digest);
    Ok(key)
}

pub fn seal_secret_blob(
    purpose_prefix: &str,
    plaintext: &[u8],
    server_secret: &str,
) -> Result<Vec<u8>, ApiError> {
    let key = aes_gcm_key(purpose_prefix, server_secret)?;
    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "invalid AES key"))?;
    let mut iv = [0u8; 12];
    rand::rng().fill(&mut iv);
    let nonce = Nonce::from(iv);
    let ct_and_tag = cipher
        .encrypt(&nonce, plaintext)
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "secret seal failed"))?;
    if ct_and_tag.len() < 16 {
        return Err(ApiError::unchanged(
            ErrorCode::ServiceUnavailable,
            "secret seal produced truncated tag",
        ));
    }
    let split = ct_and_tag.len() - 16;
    let (ciphertext, tag) = ct_and_tag.split_at(split);
    // Canonical Node/TS wire layout: [12-byte IV || 16-byte GCM tag || ciphertext].
    let mut out = Vec::with_capacity(12 + 16 + ciphertext.len());
    out.extend_from_slice(&iv);
    out.extend_from_slice(tag);
    out.extend_from_slice(ciphertext);
    Ok(out)
}

pub fn unseal_secret_blob(
    purpose_prefix: &str,
    sealed: &[u8],
    server_secret: &str,
    corrupt_error: (&str, ErrorCode),
) -> Result<Vec<u8>, ApiError> {
    if sealed.len() < 29 {
        return Err(ApiError::unchanged(
            ErrorCode::Validation,
            "invalid sealed secret payload",
        ));
    }
    let key = aes_gcm_key(purpose_prefix, server_secret)?;
    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|_| ApiError::unchanged(ErrorCode::ServiceUnavailable, "invalid AES key"))?;
    let mut iv = [0u8; 12];
    iv.copy_from_slice(&sealed[..12]);
    let tag = &sealed[12..28];
    let ciphertext = &sealed[28..];
    let mut combined = Vec::with_capacity(ciphertext.len() + 16);
    combined.extend_from_slice(ciphertext);
    combined.extend_from_slice(tag);
    let nonce = Nonce::from(iv);
    cipher
        .decrypt(&nonce, combined.as_slice())
        .map_err(|_| ApiError::unchanged(corrupt_error.1, corrupt_error.0))
}

pub fn seal_mailbox_password(password: &str, server_secret: &str) -> Result<Vec<u8>, ApiError> {
    seal_secret_blob("mailbox-seal", password.as_bytes(), server_secret)
}

/// The source API token of a saved transfer credential, sealed by `transfers_credentials_create`.
pub fn unseal_transfer_token(sealed: &[u8], server_secret: &str) -> Result<String, ApiError> {
    let corrupt = (
        "the stored source credential could not be unsealed; save it again",
        ErrorCode::PreconditionFailed,
    );
    let bytes = unseal_secret_blob("transfer-credential-seal", sealed, server_secret, corrupt)?;
    String::from_utf8(bytes).map_err(|_| ApiError::unchanged(corrupt.1, corrupt.0))
}

pub fn unseal_mailbox_password(sealed: &[u8], server_secret: &str) -> Result<String, ApiError> {
    let bytes = unseal_secret_blob(
        "mailbox-seal",
        sealed,
        server_secret,
        (
            "mailbox session credential could not be unsealed",
            ErrorCode::Unauthenticated,
        ),
    )?;
    String::from_utf8(bytes).map_err(|_| {
        ApiError::unchanged(
            ErrorCode::Unauthenticated,
            "mailbox session credential was corrupted",
        )
    })
}

pub fn cidr_contains(entry: &str, ip: IpAddr) -> bool {
    let trimmed = entry.trim();
    if trimmed.is_empty() {
        return false;
    }
    let (net_str, prefix_opt) = match trimmed.split_once('/') {
        Some((n, p)) => (n.trim(), Some(p.trim())),
        None => (trimmed, None),
    };
    let Ok(net_ip) = net_str.parse::<IpAddr>() else {
        return false;
    };
    match (net_ip, ip) {
        (IpAddr::V4(a), IpAddr::V4(b)) => {
            let prefix: u32 = match prefix_opt {
                None => 32,
                Some(p) => match p.parse::<u32>() {
                    Ok(v) if v <= 32 => v,
                    _ => return false,
                },
            };
            if prefix == 0 {
                return true;
            }
            let mask = u32::MAX << (32 - prefix);
            (u32::from(a) & mask) == (u32::from(b) & mask)
        }
        (IpAddr::V6(a), IpAddr::V6(b)) => {
            let prefix: u32 = match prefix_opt {
                None => 128,
                Some(p) => match p.parse::<u32>() {
                    Ok(v) if v <= 128 => v,
                    _ => return false,
                },
            };
            if prefix == 0 {
                return true;
            }
            let mask = u128::MAX << (128 - prefix);
            (u128::from(a) & mask) == (u128::from(b) & mask)
        }
        _ => false,
    }
}

pub fn is_client_ip_allowed(allowed_ips: &[String], client_ip: Option<&str>) -> bool {
    if allowed_ips.is_empty() {
        return true;
    }
    let Some(ip_str) = client_ip else {
        return false;
    };
    let Ok(ip) = ip_str.trim().parse::<IpAddr>() else {
        return false;
    };
    allowed_ips.iter().any(|entry| cidr_contains(entry, ip))
}

pub fn session_address_admitted(
    mode: CookieIpMode,
    saved: Option<&str>,
    client: Option<&str>,
) -> bool {
    if mode == CookieIpMode::Disabled {
        return true;
    }
    let (Some(saved_s), Some(client_s)) = (saved, client) else {
        return true;
    };
    let (Ok(left), Ok(right)) = (
        saved_s.trim().parse::<IpAddr>(),
        client_s.trim().parse::<IpAddr>(),
    ) else {
        return true;
    };
    match (left, right) {
        (IpAddr::V4(a), IpAddr::V4(b)) => {
            let prefix = if mode == CookieIpMode::Strict { 32 } else { 24 };
            let mask = u32::MAX << (32 - prefix);
            (u32::from(a) & mask) == (u32::from(b) & mask)
        }
        (IpAddr::V6(a), IpAddr::V6(b)) => {
            let prefix = if mode == CookieIpMode::Strict {
                128
            } else {
                64
            };
            let mask = u128::MAX << (128 - prefix);
            (u128::from(a) & mask) == (u128::from(b) & mask)
        }
        _ => false,
    }
}

pub fn session_expired(
    created_at_ms: i64,
    last_seen_at_ms: i64,
    now_ms: i64,
    limits: Option<&SessionLimits>,
) -> bool {
    let abs_cap = limits
        .map(|l| l.absolute_ms.min(SESSION_ABSOLUTE_TIMEOUT_MS))
        .unwrap_or(SESSION_ABSOLUTE_TIMEOUT_MS);
    let idle_cap = limits
        .map(|l| l.idle_ms.min(SESSION_IDLE_TIMEOUT_MS))
        .unwrap_or(SESSION_IDLE_TIMEOUT_MS);
    now_ms.saturating_sub(created_at_ms) >= abs_cap
        || now_ms.saturating_sub(last_seen_at_ms) >= idle_cap
}

pub fn is_mailbox_route_allowed(pathname: &str, method: &str) -> bool {
    if pathname == "/api/webmail" || pathname.starts_with("/api/webmail/") {
        return true;
    }
    if pathname == "/api/mail/filters" || pathname.starts_with("/api/mail/filters/") {
        return true;
    }
    if method == "GET" && (pathname == "/api/auth/me" || pathname == "/api/ws") {
        return true;
    }
    if matches!(
        pathname,
        "/api/auth/ui-preferences" | "/api/auth/personal-preferences"
    ) && matches!(method, "GET" | "PUT")
    {
        return true;
    }
    if method == "GET" && is_ui_theme_stylesheet(pathname) {
        return true;
    }
    if method == "POST"
        && matches!(
            pathname,
            "/api/auth/logout" | "/api/auth/change-password" | "/api/auth/password"
        )
    {
        return true;
    }
    false
}

pub fn impersonation_forbids_route(caller: &CallerContext, method: &Method, path: &str) -> bool {
    if caller.impersonator.is_none() {
        return false;
    }
    if method == Method::POST
        && matches!(
            path,
            "/api/auth/change-password"
                | "/api/auth/password"
                | "/api/auth/2fa/setup"
                | "/api/auth/2fa/enable"
                | "/api/auth/2fa/disable"
                | "/api/auth/mfa/setup"
                | "/api/auth/mfa/enable"
                | "/api/auth/mfa/disable"
                | "/api/handoff/xpanel"
        )
    {
        return true;
    }
    if path.starts_with("/api/auth/api-tokens")
        || path.starts_with("/api/auth/security-questions")
        || path.starts_with("/api/auth/external-identities")
        || path.starts_with("/api/account/team")
    {
        return true;
    }
    if path == "/api/terminal/ws" || path == "/api/account/terminal" {
        return true;
    }
    false
}

const ADMINISTRATOR_EXCLUDED_TOOLS: &[&str] = &[
    "team-audit-log",
    "user-manager",
    "calendars-contacts-management",
    "calendars-contacts-sharing",
    "calendars-contacts-config",
];

const OWNER_ONLY_TOOLS: &[&str] = &["api-tokens", "two-factor-auth", "domain-htaccess"];

pub fn team_roles_allow_tool(roles: &[TeamRole], tool_id: &str, group_id: Option<&str>) -> bool {
    if OWNER_ONLY_TOOLS.contains(&tool_id) || group_id == Some("preferences") {
        return false;
    }
    if roles.contains(&TeamRole::Administrator) && !ADMINISTRATOR_EXCLUDED_TOOLS.contains(&tool_id)
    {
        return true;
    }
    let Some(group) = group_id else {
        return false;
    };
    roles.iter().any(|role| match role {
        TeamRole::Administrator => false,
        TeamRole::Database => group == "databases",
        TeamRole::Email => group == "email",
        TeamRole::Web => matches!(group, "files" | "domains" | "software"),
    })
}

/// `/api/auth/ui-themes/{id}/tokens.css`: the stylesheet of the theme a principal chose, open to
/// every principal that may read its own interface preferences.
pub fn is_ui_theme_stylesheet(pathname: &str) -> bool {
    pathname
        .strip_prefix("/api/auth/ui-themes/")
        .and_then(|rest| rest.strip_suffix("/tokens.css"))
        .is_some_and(|id| !id.is_empty() && !id.contains('/'))
}

pub fn assert_team_request_allowed(
    team: &TeamPrincipal,
    pathname: &str,
    method: &str,
) -> Result<(), ApiError> {
    if method == "GET" && is_ui_theme_stylesheet(pathname) {
        return Ok(());
    }
    let key = format!("{method} {pathname}");
    if matches!(
        key.as_str(),
        "GET /api/auth/me"
            | "POST /api/auth/logout"
            | "GET /api/catalog"
            | "GET /api/auth/ui-preferences"
            | "PUT /api/auth/ui-preferences"
            | "GET /api/auth/personal-preferences"
            | "PUT /api/auth/personal-preferences"
    ) {
        return Ok(());
    }
    let deny = || {
        let mut detail = BTreeMap::new();
        detail.insert("stateChanged".to_owned(), serde_json::Value::Bool(false));
        detail.insert("team".to_owned(), serde_json::Value::Bool(true));
        ApiError::with_detail(
            ErrorCode::Forbidden,
            "the team member roles do not include this operation",
            detail,
        )
    };
    if !pathname.starts_with("/api/") || pathname.starts_with("/api/auth/") {
        return Err(deny());
    }
    if team.roles.is_empty() {
        return Err(deny());
    }
    if pathname.starts_with("/api/server/")
        || pathname.starts_with("/api/setup")
        || pathname.starts_with("/api/resellers")
        || pathname.starts_with("/api/plans")
        || pathname.starts_with("/api/feature-lists")
        || pathname.starts_with("/api/jobs")
        || pathname.starts_with("/api/firewall")
        || pathname.starts_with("/api/generations")
        || pathname.starts_with("/api/reconcile")
        || pathname.starts_with("/api/lifecycle")
        || pathname.starts_with("/api/transfers")
        || pathname.starts_with("/api/security")
        || pathname.starts_with("/api/account/team")
        || pathname.starts_with("/api/ips")
        || pathname == "/api/metrics"
    {
        return Err(deny());
    }

    if team.roles.contains(&TeamRole::Administrator) {
        if pathname == "/api/account/team-audit"
            || pathname.starts_with("/api/account/collaboration")
            || pathname == "/api/account/calendars-contacts/connection"
            || pathname.starts_with("/api/account/mailx/collections")
            || pathname.contains("/htaccess")
        {
            return Err(deny());
        }
        return Ok(());
    }

    if pathname == "/api/service-users" || pathname.starts_with("/api/service-users/") {
        if team.roles.contains(&TeamRole::Email) || team.roles.contains(&TeamRole::Web) {
            return Ok(());
        }
        return Err(deny());
    }

    let route_group = if pathname.starts_with("/api/databases")
        || pathname.starts_with("/api/account/database")
    {
        Some(("mysql-databases", "databases"))
    } else if pathname.starts_with("/api/mail")
        || pathname.starts_with("/api/account/mailx")
        || pathname.starts_with("/api/account/email")
        || pathname.starts_with("/api/account/pgp")
        || pathname == "/api/handoff/xmail"
    {
        Some(("email-accounts", "email"))
    } else if pathname.starts_with("/api/domains")
        || pathname.starts_with("/api/accounts/")
        || pathname.starts_with("/api/account/domains")
        || pathname.starts_with("/api/account/proxy-projects")
        || pathname.starts_with("/api/account/php")
        || pathname.starts_with("/api/account/runtime")
        || pathname.starts_with("/api/account/applications")
        || pathname.starts_with("/api/account/git")
        || pathname.starts_with("/api/account/staging")
        || pathname.starts_with("/api/account/ftp")
        || pathname.starts_with("/api/account/web-disk")
        || pathname.starts_with("/api/web-features")
        || pathname.starts_with("/api/dns")
    {
        if pathname.contains("/htaccess") {
            return Err(deny());
        }
        Some(("domains", "files"))
    } else {
        None
    };

    if let Some((tool_id, group_id)) = route_group {
        if team_roles_allow_tool(&team.roles, tool_id, Some(group_id)) {
            return Ok(());
        }
        // Web role also owns domains & software groups.
        if team.roles.contains(&TeamRole::Web)
            && matches!(group_id, "files" | "domains" | "software")
        {
            return Ok(());
        }
    }

    Err(deny())
}

pub fn principal_from_parts(
    kind: &str,
    id: &str,
    username: &str,
    account_id: Option<&str>,
) -> Result<Principal, ApiError> {
    match kind {
        "root" => Ok(Principal::Root {
            id: id.to_owned(),
            username: username.to_owned(),
        }),
        "reseller" => Ok(Principal::Reseller {
            id: id.to_owned(),
            username: username.to_owned(),
        }),
        "user" => {
            let aid = account_id.ok_or_else(|| {
                ApiError::unchanged(
                    ErrorCode::Validation,
                    format!("user principal {username} is missing accountId"),
                )
            })?;
            Ok(Principal::User {
                id: id.to_owned(),
                username: username.to_owned(),
                account_id: aid.to_owned(),
            })
        }
        other => Err(ApiError::unchanged(
            ErrorCode::Validation,
            format!("unknown principal kind {other}"),
        )),
    }
}

pub fn validate_csrf_if_needed(
    method: &Method,
    session_token: Option<&str>,
    headers: &HeaderMap,
    server_secret: &str,
    entry_point: Option<EntryPoint>,
    opts: AuthCheckOptions,
) -> Result<(), ApiError> {
    if opts.allow_invalid_csrf || !crate::csrf::is_mutating_method(method) {
        return Ok(());
    }
    let Some(token) = session_token else {
        return Ok(());
    };
    let csrf_header = read_csrf_header(headers);
    if !verify_csrf_token(token, csrf_header, server_secret, entry_point) {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "CSRF token missing or invalid",
        ));
    }
    Ok(())
}

pub fn build_mailbox_context(
    mailbox: String,
    service_user_id: String,
    account: Account,
) -> Result<MailboxContext, ApiError> {
    if account.status != AccountStatus::Active {
        return Err(ApiError::unchanged(
            ErrorCode::Forbidden,
            "hosting account is suspended or terminating",
        ));
    }
    Ok(MailboxContext {
        mailbox,
        account_id: account.id.clone(),
        service_user_id,
        account,
    })
}

pub fn entry_point_permits_caller(entry_point: Option<EntryPoint>, caller: &CallerContext) -> bool {
    let Some(ep) = entry_point else {
        return true;
    };
    let kind = caller.kind_str();
    let username = caller.username();
    if !entry_point_admits_principal(ep, kind, username) {
        return false;
    }
    if ep == EntryPoint::Xmail {
        caller.is_mailbox || is_mailbox_principal_username(username)
    } else {
        !caller.is_mailbox && !is_mailbox_principal_username(username)
    }
}

pub fn build_impersonator_info(login: String, target: Option<String>) -> ImpersonatorInfo {
    ImpersonatorInfo { login, target }
}

pub fn mfa_gate_blocks_route(caller: &CallerContext, method: &Method, path: &str) -> bool {
    if caller.mfa_verified {
        return false;
    }
    let allowed_while_unverified = (method == Method::GET && path == "/api/auth/me")
        || (method == Method::POST
            && matches!(
                path,
                "/api/auth/logout"
                    | "/api/auth/2fa/verify"
                    | "/api/auth/mfa/verify"
                    | "/api/auth/mfa/recovery"
            ));
    !allowed_while_unverified
}

pub fn force_password_change_blocks_route(
    caller: &CallerContext,
    method: &Method,
    path: &str,
) -> bool {
    if !caller.force_password_change {
        return false;
    }
    let allowed = (method == Method::GET && path == "/api/auth/me")
        || (method == Method::POST
            && matches!(
                path,
                "/api/auth/logout" | "/api/auth/change-password" | "/api/auth/password"
            ));
    !allowed
}

#[cfg(test)]
mod tests {
    #[test]
    fn timestamps_always_carry_three_fraction_digits() {
        assert_eq!(
            super::format_ms_iso(1_765_879_200_000),
            "2025-12-16T10:00:00.000Z"
        );
        assert_eq!(
            super::format_ms_iso(1_765_879_200_120),
            "2025-12-16T10:00:00.120Z"
        );
        assert_eq!(
            super::format_ms_iso(1_765_879_200_007),
            "2025-12-16T10:00:00.007Z"
        );
    }
}
