use std::collections::BTreeMap;
use xpanel_core::{ErrorCode, XpanelError, no_room};

const PREFIX_CODES: &[(&str, ErrorCode)] = &[
    ("FORBIDDEN:", ErrorCode::Forbidden),
    ("VALIDATION:", ErrorCode::Validation),
    ("CONFLICT:", ErrorCode::Conflict),
    ("NOT_FOUND:", ErrorCode::NotFound),
    ("PRECONDITION_FAILED:", ErrorCode::PreconditionFailed),
    ("LIMIT_EXCEEDED:", ErrorCode::LimitExceeded),
];

/// Converts a `rusqlite::Error` into an `XpanelError` without leaking bound secrets.
pub fn to_xpanel_error(err: rusqlite::Error) -> XpanelError {
    match &err {
        rusqlite::Error::QueryReturnedNoRows => {
            XpanelError::new(ErrorCode::NotFound, "requested row does not exist")
        }
        rusqlite::Error::SqliteFailure(ffi_err, msg_opt) => {
            let msg = msg_opt.as_deref().unwrap_or("");
            for &(prefix, code) in PREFIX_CODES {
                if let Some(rest) = msg.strip_prefix(prefix) {
                    let clean = rest.trim();
                    let final_msg = if clean.is_empty() {
                        code.as_str().to_lowercase()
                    } else {
                        clean.to_string()
                    };
                    let mut detail = BTreeMap::new();
                    detail.insert(
                        "sqliteCode".to_string(),
                        serde_json::json!(ffi_err.extended_code),
                    );
                    return XpanelError::with_detail(code, final_msg, detail);
                }
            }

            let lower = msg.to_ascii_lowercase();
            if lower.contains("unique constraint failed") {
                let target = msg
                    .split_once(':')
                    .map(|(_, rhs)| rhs.trim())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("unique constraint");
                let mut detail = BTreeMap::new();
                detail.insert(
                    "sqliteCode".to_string(),
                    serde_json::json!(ffi_err.extended_code),
                );
                detail.insert("constraint".to_string(), serde_json::json!(target));
                return XpanelError::with_detail(
                    ErrorCode::Conflict,
                    format!("already exists ({target})"),
                    detail,
                );
            }

            if lower.contains("foreign key constraint failed") {
                let mut detail = BTreeMap::new();
                detail.insert(
                    "sqliteCode".to_string(),
                    serde_json::json!(ffi_err.extended_code),
                );
                detail.insert("constraint".to_string(), serde_json::json!("foreign_key"));
                return XpanelError::with_detail(
                    ErrorCode::NotFound,
                    "referenced row does not exist (foreign key)",
                    detail,
                );
            }

            if lower.contains("not null constraint failed")
                || lower.contains("check constraint failed")
                || lower.contains("datatype mismatch")
            {
                let target = msg
                    .split_once(':')
                    .map(|(_, rhs)| rhs.trim())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("constraint");
                let mut detail = BTreeMap::new();
                detail.insert(
                    "sqliteCode".to_string(),
                    serde_json::json!(ffi_err.extended_code),
                );
                detail.insert("constraint".to_string(), serde_json::json!(target));
                return XpanelError::with_detail(
                    ErrorCode::Validation,
                    format!("invalid value ({target})"),
                    detail,
                );
            }

            if lower.contains("database is locked")
                || lower.contains("database table is locked")
                || lower.contains("sqlite_busy")
                || ffi_err.code == rusqlite::ErrorCode::DatabaseBusy
                || ffi_err.code == rusqlite::ErrorCode::DatabaseLocked
            {
                let mut detail = BTreeMap::new();
                detail.insert(
                    "sqliteCode".to_string(),
                    serde_json::json!(ffi_err.extended_code),
                );
                return XpanelError::with_detail(
                    ErrorCode::Conflict,
                    "concurrent change, retry (sqlite_busy)",
                    detail,
                );
            }

            if ffi_err.code == rusqlite::ErrorCode::DiskFull
                && let Some(full) = no_room(&std::io::ErrorKind::StorageFull.into())
            {
                return full;
            }

            let mut detail = BTreeMap::new();
            detail.insert(
                "sqliteCode".to_string(),
                serde_json::json!(ffi_err.extended_code),
            );
            XpanelError::with_detail(
                ErrorCode::EngineUnavailable,
                format!("database error: {msg}"),
                detail,
            )
        }
        _ => XpanelError::new(
            ErrorCode::EngineUnavailable,
            format!("database error: {err}"),
        ),
    }
}

pub fn fail_validation(message: impl Into<String>) -> XpanelError {
    XpanelError::new(ErrorCode::Validation, message)
}

pub fn fail_not_found(what: &str, id: &str) -> XpanelError {
    let mut detail = BTreeMap::new();
    detail.insert("what".to_string(), serde_json::json!(what));
    let truncated: String = id.chars().take(128).collect();
    detail.insert("id".to_string(), serde_json::json!(truncated));
    XpanelError::with_detail(ErrorCode::NotFound, format!("{what} not found"), detail)
}

pub fn fail_conflict(message: impl Into<String>) -> XpanelError {
    XpanelError::new(ErrorCode::Conflict, message)
}

pub fn fail_precondition(message: impl Into<String>) -> XpanelError {
    XpanelError::new(ErrorCode::PreconditionFailed, message)
}

pub fn fail_limit(message: impl Into<String>) -> XpanelError {
    XpanelError::new(ErrorCode::LimitExceeded, message)
}

pub fn fail_service_unavailable(message: impl Into<String>) -> XpanelError {
    XpanelError::new(ErrorCode::ServiceUnavailable, message)
}

pub trait SqliteResultExt<T> {
    fn map_db(self) -> xpanel_core::Result<T>;
}

impl<T> SqliteResultExt<T> for std::result::Result<T, rusqlite::Error> {
    fn map_db(self) -> xpanel_core::Result<T> {
        self.map_err(to_xpanel_error)
    }
}
