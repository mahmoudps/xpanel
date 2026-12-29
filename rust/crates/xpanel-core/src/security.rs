//! Content-Security-Policy builders and HTTP status page copy helpers.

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
