//! CSRF HMAC derivation & validation, `Origin`/`Sec-Fetch-Site` checks,
//! `X-XPanel-Ingress-Secret` enforcement, and trusted proxy IP extraction.

use axum::http::{HeaderMap, Method, Uri};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use std::collections::HashSet;
use std::net::IpAddr;
use url::Url;
use xpanel_core::{EntryPoint, ErrorCode, Result, XpanelError};

use crate::config::entry_point_name;

type HmacSha256 = Hmac<Sha256>;

pub const INGRESS_SECRET_HEADER: &str = "x-xpanel-ingress-secret";
pub const CSRF_HEADER_NAME: &str = "x-csrf-token";
pub const CSRF_ALT_HEADER_NAME: &str = "x-xpanel-csrf";
pub const XSRF_HEADER_NAME: &str = "x-xsrf-token";

/// Constant-time byte-slice equality.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Derives the per-session audience-bound CSRF token:
/// `HMAC-SHA256(serverSecret, "csrf:v1:<entryPoint>\0<sessionToken>")` (hex lowercase).
pub fn derive_csrf_token(
    session_token: &str,
    server_secret: &str,
    entry_point: Option<EntryPoint>,
) -> Result<String> {
    if session_token.is_empty() {
        return Err(XpanelError::new(
            ErrorCode::Validation,
            "sessionToken is required to derive CSRF token",
        ));
    }
    if server_secret.is_empty() {
        return Err(XpanelError::new(
            ErrorCode::Validation,
            "serverSecret is required to derive CSRF token",
        ));
    }
    let mut mac = HmacSha256::new_from_slice(server_secret.as_bytes())
        .map_err(|_| XpanelError::new(ErrorCode::Validation, "invalid serverSecret for HMAC"))?;
    match entry_point {
        Some(ep) => {
            let payload = format!("csrf:v1:{}\0{session_token}", entry_point_name(ep));
            mac.update(payload.as_bytes());
        }
        None => {
            let payload = format!("csrf:{session_token}");
            mac.update(payload.as_bytes());
        }
    }
    Ok(hex::encode(mac.finalize().into_bytes()))
}

pub fn verify_csrf_token(
    session_token: &str,
    csrf_header: Option<&str>,
    server_secret: &str,
    entry_point: Option<EntryPoint>,
) -> bool {
    let Some(raw) = csrf_header else {
        return false;
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Ok(expected) = derive_csrf_token(session_token, server_secret, entry_point) else {
        return false;
    };
    constant_time_eq(expected.as_bytes(), trimmed.as_bytes())
}

/// Reads the CSRF header (`x-csrf-token`, `x-xpanel-csrf`, or `x-xsrf-token`).
pub fn read_csrf_header(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(CSRF_HEADER_NAME)
        .or_else(|| headers.get(CSRF_ALT_HEADER_NAME))
        .or_else(|| headers.get(XSRF_HEADER_NAME))
        .and_then(|v| v.to_str().ok())
}

/// Verifies `X-XPanel-Ingress-Secret` with constant-time comparison.
pub fn has_valid_ingress_secret(headers: &HeaderMap, expected: Option<&str>) -> bool {
    let Some(secret) = expected else {
        return false;
    };
    if secret.is_empty() {
        return false;
    }
    let Some(supplied) = headers
        .get(INGRESS_SECRET_HEADER)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    constant_time_eq(secret.as_bytes(), supplied.as_bytes())
}

pub fn is_mutating_method(method: &Method) -> bool {
    matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    )
}

pub fn is_local_proxy_address(ip: IpAddr) -> bool {
    ip.is_unspecified() || ip.is_loopback()
}

pub fn normalize_ip(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                mapped.to_string()
            } else {
                v6.to_string()
            }
        }
    }
}

pub fn is_trusted_proxy_source(
    headers: &HeaderMap,
    ingress_secret: Option<&str>,
    trusted_ingress: bool,
    remote_addr: Option<IpAddr>,
    trusted_proxies: &HashSet<String>,
) -> Result<bool> {
    let supplied = headers
        .get(INGRESS_SECRET_HEADER)
        .and_then(|v| v.to_str().ok());
    if let Some(expected) = ingress_secret {
        if let Some(val) = supplied {
            if !constant_time_eq(expected.as_bytes(), val.as_bytes()) {
                return Err(XpanelError::new(
                    ErrorCode::Unauthenticated,
                    "invalid ingress authentication credential",
                ));
            }
            return Ok(true);
        }
        if trusted_ingress {
            return Err(XpanelError::new(
                ErrorCode::Unauthenticated,
                "missing ingress authentication credential",
            ));
        }
    } else if trusted_ingress {
        return Ok(true);
    }

    let Some(ip) = remote_addr else {
        return Ok(false);
    };
    let norm = normalize_ip(ip);
    Ok(!(!trusted_proxies.contains(&norm) || is_local_proxy_address(ip)))
}

pub fn extract_client_ip(
    headers: &HeaderMap,
    ingress_secret: Option<&str>,
    trusted_ingress: bool,
    remote_addr: Option<IpAddr>,
    trusted_proxies: &HashSet<String>,
) -> Result<Option<String>> {
    let fallback = remote_addr.map(normalize_ip);
    if !is_trusted_proxy_source(
        headers,
        ingress_secret,
        trusted_ingress,
        remote_addr,
        trusted_proxies,
    )? {
        return Ok(fallback);
    }
    if let Some(proto) = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
    {
        let p = proto.trim().to_ascii_lowercase();
        if !p.is_empty() && p != "https" && p != "http" {
            return Err(XpanelError::new(
                ErrorCode::Unauthenticated,
                "invalid forwarded protocol",
            ));
        }
    }
    if let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
        let parts: Vec<&str> = xff.split(',').map(str::trim).collect();
        if parts.len() > 1 {
            return Err(XpanelError::new(
                ErrorCode::Unauthenticated,
                "invalid forwarded client identity",
            ));
        }
        if let Some(first) = parts.first()
            && !first.is_empty()
        {
            let ip: IpAddr = first.parse().map_err(|_| {
                XpanelError::new(
                    ErrorCode::Unauthenticated,
                    "invalid forwarded client identity",
                )
            })?;
            return Ok(Some(normalize_ip(ip)));
        }
    }
    let real_ip = headers
        .get("x-real-ip")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            XpanelError::new(
                ErrorCode::Unauthenticated,
                "trusted proxy must supply a valid client identity",
            )
        })?;
    let parsed: IpAddr = real_ip.parse().map_err(|_| {
        XpanelError::new(
            ErrorCode::Unauthenticated,
            "trusted proxy must supply a valid client identity",
        )
    })?;
    Ok(Some(normalize_ip(parsed)))
}

pub fn is_verified_https(
    headers: &HeaderMap,
    ingress_secret: Option<&str>,
    trusted_ingress: bool,
    remote_addr: Option<IpAddr>,
    trusted_proxies: &HashSet<String>,
    is_tls: bool,
    is_cli: bool,
) -> Result<bool> {
    if is_tls || is_cli {
        return Ok(true);
    }
    if !is_trusted_proxy_source(
        headers,
        ingress_secret,
        trusted_ingress,
        remote_addr,
        trusted_proxies,
    )? {
        return Ok(false);
    }
    Ok(headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().eq_ignore_ascii_case("https"))
        .unwrap_or(false))
}

pub fn is_origin_permitted(
    origin: &str,
    allowed_origins: &[String],
    uri: &Uri,
    headers: &HeaderMap,
    secure: bool,
) -> bool {
    if !allowed_origins.is_empty() {
        return allowed_origins.iter().any(|allowed| allowed == origin);
    }
    let host = headers
        .get("host")
        .and_then(|v| v.to_str().ok())
        .or_else(|| uri.authority().map(|a| a.as_str()));
    let Some(host) = host else {
        return false;
    };
    if let Ok(parsed) = Url::parse(origin) {
        let origin_serial = parsed.origin().ascii_serialization();
        if origin_serial != origin {
            return false;
        }
        if !secure && origin == format!("http://{host}") {
            return true;
        }
        if secure && origin == format!("https://{host}") {
            return true;
        }
    }
    false
}

pub fn validate_origin_and_sec_fetch_site(
    headers: &HeaderMap,
    uri: &Uri,
    allowed_origins: &[String],
    require_origin_header: bool,
    blank_origin_refused: bool,
    secure: bool,
) -> std::result::Result<(), (Option<String>, Option<String>)> {
    let origin = headers
        .get("origin")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string());
    let sec_fetch_site = headers
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_ascii_lowercase());

    match origin.as_deref() {
        Some(orig) => {
            if !is_origin_permitted(orig, allowed_origins, uri, headers, secure) {
                return Err((origin, sec_fetch_site));
            }
        }
        None => {
            if sec_fetch_site.as_deref() == Some("cross-site")
                || require_origin_header
                || blank_origin_refused
            {
                return Err((origin, sec_fetch_site));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn secure_origin_check_rejects_plaintext_http_when_allowlist_is_empty() {
        let mut headers = HeaderMap::new();
        headers.insert("host", HeaderValue::from_static("panel.example.com:2083"));
        let uri: Uri = "/api/auth/login".parse().unwrap();
        assert!(is_origin_permitted(
            "https://panel.example.com:2083",
            &[],
            &uri,
            &headers,
            true
        ));
        assert!(!is_origin_permitted(
            "http://panel.example.com:2083",
            &[],
            &uri,
            &headers,
            true
        ));
        assert!(is_origin_permitted(
            "http://panel.example.com:2083",
            &[],
            &uri,
            &headers,
            false
        ));
    }
}
