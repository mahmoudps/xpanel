//! Content-Security-Policy builders and HTTP status page copy helpers.

use crate::i18n::{Locale, translator};

pub const DOCUMENT_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'";

pub const CROSS_ORIGIN_FORM_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self' https:";

/// Canonical CSP for the decoupled SPA served by NGINX (`SPEC.md` §4.3).
pub const SPA_CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; font-src 'self'; img-src 'self' data: blob:; connect-src 'self' wss:; object-src 'none'; base-uri 'none'; frame-ancestors 'self'; form-action 'self' https:;";

const HANDOFF_MARKER: &str = "<script id=\"xpanel-handoff-client\" ";
const DB_SIGN_ON_MARKERS: [&str; 3] = [
    "data-db-engine=\"account-phpmyadmin\"",
    "data-db-engine=\"account-phppgadmin\"",
    "data-db-engine=\"whm-phpmyadmin\"",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DocumentSecurityHeaders {
    pub content_security_policy: &'static str,
    pub referrer_policy: &'static str,
}

/// Computes CSP and Referrer-Policy headers for a rendered HTML document (`content-security-policy.ts`).
pub fn document_security_headers(html: &str) -> DocumentSecurityHeaders {
    let handoff = html.contains(HANDOFF_MARKER);
    let db_sign_on = DB_SIGN_ON_MARKERS
        .iter()
        .any(|marker| html.contains(marker));
    DocumentSecurityHeaders {
        content_security_policy: if handoff || db_sign_on {
            CROSS_ORIGIN_FORM_CSP
        } else {
            DOCUMENT_CSP
        },
        referrer_policy: if handoff {
            "strict-origin-when-cross-origin"
        } else {
            "same-origin"
        },
    }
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

pub fn status_page_copy(status: StatusCode, locale: Locale) -> StatusPageCopy {
    let (title_key, explanation_key) = match status {
        StatusCode::BadRequest => (
            "Check the request details",
            "The request contains an invalid value. Correct the filters or date range and try again.",
        ),
        StatusCode::NotFound => (
            "This page is not here",
            "That address does not match a page on this panel.",
        ),
        StatusCode::Forbidden => (
            "You cannot open this page",
            "This panel is for a different role, or this account cannot view the page.",
        ),
        StatusCode::MisdirectedRequest => (
            "Check the panel address",
            "This address does not belong to this panel. Check the address and try again.",
        ),
        StatusCode::InternalServerError => (
            "Something went wrong",
            "The panel could not finish loading this page. Try again in a moment.",
        ),
        StatusCode::ServiceUnavailable => (
            "The panel is briefly unavailable",
            "Try again in a moment. Nothing was changed.",
        ),
    };
    let t = translator(locale);
    StatusPageCopy {
        title: t.t(title_key),
        explanation: t.t(explanation_key),
    }
}

pub fn request_prefers_html(accept_header: Option<&str>) -> bool {
    accept_header.unwrap_or("").contains("text/html")
}
