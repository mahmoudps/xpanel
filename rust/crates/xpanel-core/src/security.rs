//! Content-Security-Policy builders and HTTP status page copy helpers.

pub const DOCUMENT_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'";

pub const CROSS_ORIGIN_FORM_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self' https:";

/// Canonical CSP for the decoupled SPA served by NGINX (`SPEC.md` §4.3).
pub const SPA_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; font-src 'self'; img-src 'self' data: blob:; connect-src 'self' wss:; object-src 'none'; base-uri 'none'; frame-ancestors 'self'; form-action 'self' https:;";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DocumentSecurityHeaders {
    pub content_security_policy: &'static str,
    pub referrer_policy: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u16)]
pub enum StatusCode {
    BadRequest = 400,
    Forbidden = 403,
    NotFound = 404,
    MisdirectedRequest = 421,
    InternalServerError = 500,
    ServiceUnavailable = 503,
}

impl StatusCode {
    pub const fn from_u16(code: u16) -> Option<Self> {
        match code {
            400 => Some(Self::BadRequest),
            403 => Some(Self::Forbidden),
            404 => Some(Self::NotFound),
            421 => Some(Self::MisdirectedRequest),
            500 => Some(Self::InternalServerError),
            503 => Some(Self::ServiceUnavailable),
            _ => None,
        }
    }

    pub const fn as_u16(self) -> u16 {
        self as u16
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusPageCopy {
    pub title: String,
    pub explanation: String,
}
